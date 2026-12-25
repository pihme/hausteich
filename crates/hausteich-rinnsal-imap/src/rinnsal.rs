//! Registration and incremental sync orchestration for the IMAP Rinnsal.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::time::Duration;

use hausteich_client::{ClientError, FetchTask, PinnedClient, ProposedSource, RegistrationState};

use crate::config::{ConfigError, MailboxConfig, RinnsalConfig};
use crate::imap::{ImapClient, ImapError, ImapSession};
use crate::mail::{parse_message, MailError, ParsedMessage};
use crate::state::{RinnsalState, StateError, StoredSource};

/// Maximum original size the IMAP Rinnsal delivers, matching the server limit.
pub const MAX_ORIGINAL_BYTES: usize = 50 * 1024 * 1024;

/// Outcome of ensuring the Rinnsal is registered.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RegistrationDecision {
    Approved(RinnsalState),
    Denied,
}

/// Result of one sync pass over all configured mailboxes.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct SyncReport {
    pub mailboxes: Vec<MailboxSyncReport>,
}

/// Result of one sync pass for one mailbox.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MailboxSyncReport {
    pub mailbox: String,
    pub source_id: String,
    /// Number of messages currently present in the mailbox snapshot.
    pub messages: usize,
    /// Number of items delivered to Hausteich in this pass.
    pub delivered: usize,
    /// Number of items removed from Hausteich in this pass.
    pub deleted: usize,
    /// Number of items already present with the same version.
    pub unchanged: usize,
}

/// Errors surfaced by the Rinnsal.
#[derive(Debug, thiserror::Error)]
pub enum RinnsalError {
    #[error(transparent)]
    Config(#[from] ConfigError),
    #[error("Hausteich client error: {0}")]
    Client(#[source] Box<ClientError>),
    #[error("Hausteich registration failed: {0}")]
    Registration(String),
    #[error("polling registration {registration_id} failed: {source}")]
    Poll {
        registration_id: String,
        #[source]
        source: Box<ClientError>,
    },
    #[error(transparent)]
    State(#[from] StateError),
    #[error("approved registration returned {approved} sources for {proposed} proposed mailboxes")]
    SourceCountMismatch { proposed: usize, approved: usize },
    #[error(
        "mailbox {mailbox:?} has no approved source in {state_file}; remove the state file to register again"
    )]
    MissingSource {
        mailbox: String,
        state_file: PathBuf,
    },
    #[error("IMAP error for mailbox {mailbox:?}: {source}")]
    Imap {
        mailbox: String,
        #[source]
        source: ImapError,
    },
    #[error("could not decode message in folder {folder:?} of mailbox {mailbox:?}: {source}")]
    Mail {
        mailbox: String,
        folder: String,
        #[source]
        source: MailError,
    },
    #[error("could not deliver item {item_id} to source {source_name:?} ({source_id}): {source}")]
    DeliveryClient {
        source_name: String,
        source_id: String,
        item_id: String,
        #[source]
        source: Box<ClientError>,
    },
    #[error(
        "source {source_name:?} ({source_id}) rejected its token with HTTP {status}: {body}; the token may have been revoked"
    )]
    SourceTokenRejected {
        source_name: String,
        source_id: String,
        status: u16,
        body: String,
    },
    #[error(
        "delivery to source {source_name:?} ({source_id}) for item {item_id} failed with HTTP {status}: {body}"
    )]
    DeliveryRejected {
        source_name: String,
        source_id: String,
        item_id: String,
        status: u16,
        body: String,
    },
    #[error("could not list items for source {source_name:?} ({source_id}): {source}")]
    ListingClient {
        source_name: String,
        source_id: String,
        #[source]
        source: Box<ClientError>,
    },
    #[error(
        "listing items for source {source_name:?} ({source_id}) failed with HTTP {status}: {body}"
    )]
    ListingRejected {
        source_name: String,
        source_id: String,
        status: u16,
        body: String,
    },
    #[error("could not delete item {item_id} from source {source_name:?} ({source_id}): {source}")]
    DeletionClient {
        source_name: String,
        source_id: String,
        item_id: String,
        #[source]
        source: Box<ClientError>,
    },
    #[error(
        "deletion from source {source_name:?} ({source_id}) for item {item_id} failed with HTTP {status}: {body}"
    )]
    DeletionRejected {
        source_name: String,
        source_id: String,
        item_id: String,
        status: u16,
        body: String,
    },
    #[error(
        "could not hold the fetch long-poll for source {source_name:?} ({source_id}): {source}"
    )]
    FetchPollClient {
        source_name: String,
        source_id: String,
        #[source]
        source: Box<ClientError>,
    },
    #[error(
        "fetch long-poll for source {source_name:?} ({source_id}) failed with HTTP {status}: {body}"
    )]
    FetchPollRejected {
        source_name: String,
        source_id: String,
        status: u16,
        body: String,
    },
    #[error(
        "could not deliver fetch {fetch_id} for item {item_id} of source {source_name:?} ({source_id}): {source}"
    )]
    FetchDeliveryClient {
        source_name: String,
        source_id: String,
        fetch_id: String,
        item_id: String,
        #[source]
        source: Box<ClientError>,
    },
    #[error(
        "fetch delivery for item {item_id} of source {source_name:?} ({source_id}) failed with HTTP {status}: {body}"
    )]
    FetchDeliveryRejected {
        source_name: String,
        source_id: String,
        fetch_id: String,
        item_id: String,
        status: u16,
        body: String,
    },
    #[error("fetch service task failed: {0}")]
    FetchTask(String),
}

impl From<ClientError> for RinnsalError {
    fn from(source: ClientError) -> Self {
        Self::Client(Box::new(source))
    }
}

/// A configured IMAP Rinnsal.
#[derive(Clone)]
pub struct Rinnsal {
    config: RinnsalConfig,
    client: PinnedClient,
}

impl Rinnsal {
    /// Validates the config and prepares the pinned Hausteich client.
    pub fn new(config: RinnsalConfig) -> Result<Self, RinnsalError> {
        config.validate()?;
        let client = PinnedClient::new(&config.server_url, &config.fingerprint)?;
        Ok(Self { config, client })
    }

    pub fn config(&self) -> &RinnsalConfig {
        &self.config
    }

    /// Loads stored approved sources, or registers and waits for the owner.
    pub async fn load_or_register(
        &self,
        poll_interval: Duration,
    ) -> Result<RegistrationDecision, RinnsalError> {
        if let Some(state) = RinnsalState::load(&self.config.state_file)? {
            return Ok(RegistrationDecision::Approved(state));
        }

        let proposed: Vec<ProposedSource> = self
            .config
            .mailboxes
            .iter()
            .map(|mailbox| ProposedSource {
                name: mailbox.name.clone(),
                kind: "mail".to_string(),
            })
            .collect();
        let registration = self
            .client
            .register(&self.config.rinnsal_name, &proposed)
            .await
            .map_err(|err| RinnsalError::Registration(err.to_string()))?;
        let state = self
            .client
            .wait_for_decision(&registration, poll_interval)
            .await
            .map_err(|source| RinnsalError::Poll {
                registration_id: registration.registration_id.clone(),
                source: Box::new(source),
            })?;

        match state {
            RegistrationState::Pending => Err(RinnsalError::Registration(
                "registration stayed pending".to_string(),
            )),
            RegistrationState::Denied => Ok(RegistrationDecision::Denied),
            RegistrationState::Approved { sources } => {
                if sources.len() != self.config.mailboxes.len() {
                    return Err(RinnsalError::SourceCountMismatch {
                        proposed: self.config.mailboxes.len(),
                        approved: sources.len(),
                    });
                }
                let stored: Vec<StoredSource> = self
                    .config
                    .mailboxes
                    .iter()
                    .zip(sources)
                    .map(|(mailbox, source)| StoredSource {
                        mailbox: mailbox.name.clone(),
                        id: source.id,
                        name: source.name,
                        kind: source.kind,
                        token: source.token,
                    })
                    .collect();
                let state = RinnsalState {
                    rinnsal_name: self.config.rinnsal_name.clone(),
                    sources: stored,
                };
                state.save(&self.config.state_file)?;
                Ok(RegistrationDecision::Approved(state))
            }
        }
    }

    /// Holds the fetch long-poll for every approved source in `state` and
    /// serves original fetch requests until a fatal error occurs or the task
    /// is dropped/aborted (which closes the connections and goes offline).
    pub async fn serve_fetches(&self, state: &RinnsalState) -> Result<(), RinnsalError> {
        let mut tasks = tokio::task::JoinSet::new();
        for source in state.sources.clone() {
            let rinnsal = self.clone();
            tasks.spawn(async move { rinnsal.fetch_source_loop(source).await });
        }
        while let Some(result) = tasks.join_next().await {
            match result {
                Ok(Ok(())) => {}
                Ok(Err(err)) => return Err(err),
                Err(err) => return Err(RinnsalError::FetchTask(err.to_string())),
            }
        }
        Ok(())
    }

    async fn fetch_source_loop(&self, source: StoredSource) -> Result<(), RinnsalError> {
        let mailbox = self
            .config
            .mailboxes
            .iter()
            .find(|mailbox| mailbox.name == source.mailbox)
            .cloned()
            .ok_or_else(|| RinnsalError::MissingSource {
                mailbox: source.mailbox.clone(),
                state_file: self.config.state_file.clone(),
            })?;

        loop {
            match self.client.long_poll_fetch(&source.id, &source.token).await {
                Ok(task) => self.deliver_fetch(&source, &mailbox, task).await?,
                Err(ClientError::UnexpectedStatus { status, body })
                    if matches!(status, 401 | 403) =>
                {
                    return Err(RinnsalError::SourceTokenRejected {
                        source_name: source.name.clone(),
                        source_id: source.id.clone(),
                        status,
                        body,
                    });
                }
                Err(ClientError::UnexpectedStatus { status, body }) => {
                    return Err(RinnsalError::FetchPollRejected {
                        source_name: source.name.clone(),
                        source_id: source.id.clone(),
                        status,
                        body,
                    });
                }
                Err(_) => {
                    // The connection ended or Hausteich is temporarily
                    // unreachable; retry to stay online while the process runs.
                    tokio::time::sleep(Duration::from_millis(100)).await;
                }
            }
        }
    }

    async fn deliver_fetch(
        &self,
        source: &StoredSource,
        mailbox: &MailboxConfig,
        task: FetchTask,
    ) -> Result<(), RinnsalError> {
        let raw = self.locate_original(mailbox, &task.id).await?;
        let response = match raw {
            None => self
                .client
                .put_fetch_gone(&source.id, &task.fetch_id, &source.token)
                .await
                .map_err(|err| RinnsalError::FetchDeliveryClient {
                    source_name: source.name.clone(),
                    source_id: source.id.clone(),
                    fetch_id: task.fetch_id.clone(),
                    item_id: task.id.clone(),
                    source: Box::new(err),
                }),
            Some(bytes) if bytes.len() > MAX_ORIGINAL_BYTES => self
                .client
                .put_fetch_too_large(
                    &source.id,
                    &task.fetch_id,
                    &source.token,
                    Some(bytes.len() as u64),
                )
                .await
                .map_err(|err| RinnsalError::FetchDeliveryClient {
                    source_name: source.name.clone(),
                    source_id: source.id.clone(),
                    fetch_id: task.fetch_id.clone(),
                    item_id: task.id.clone(),
                    source: Box::new(err),
                }),
            Some(bytes) => self
                .client
                .put_fetch_original(
                    &source.id,
                    &task.fetch_id,
                    &source.token,
                    "message/rfc822",
                    &bytes,
                )
                .await
                .map_err(|err| RinnsalError::FetchDeliveryClient {
                    source_name: source.name.clone(),
                    source_id: source.id.clone(),
                    fetch_id: task.fetch_id.clone(),
                    item_id: task.id.clone(),
                    source: Box::new(err),
                }),
        }?;

        match response.status {
            200 | 204 | 404 | 413 => Ok(()),
            401 | 403 => Err(RinnsalError::SourceTokenRejected {
                source_name: source.name.clone(),
                source_id: source.id.clone(),
                status: response.status,
                body: response.text(),
            }),
            status => Err(RinnsalError::FetchDeliveryRejected {
                source_name: source.name.clone(),
                source_id: source.id.clone(),
                fetch_id: task.fetch_id,
                item_id: task.id,
                status,
                body: response.text(),
            }),
        }
    }

    /// Connects to the Rinnsal's own configured mailbox and scans only its
    /// configured folders, matching the item by recomputing its external id
    /// from the message. The locator from Hausteich is never followed.
    async fn locate_original(
        &self,
        mailbox: &MailboxConfig,
        item_id: &str,
    ) -> Result<Option<Vec<u8>>, RinnsalError> {
        let imap = ImapClient::from_config(mailbox);
        let mut session = imap.connect().await.map_err(|source| RinnsalError::Imap {
            mailbox: mailbox.name.clone(),
            source,
        })?;
        let result = locate_in_session(&mut session, mailbox, item_id).await;
        let _ = session.logout().await;
        result.map_err(|source| RinnsalError::Imap {
            mailbox: mailbox.name.clone(),
            source,
        })
    }

    /// Runs one sync over all configured mailboxes, comparing each mailbox
    /// with the pond's item list and delivering only new or changed items.
    pub async fn sync_once(&self, state: &RinnsalState) -> Result<SyncReport, RinnsalError> {
        let mut mailboxes = Vec::with_capacity(self.config.mailboxes.len());
        for mailbox in &self.config.mailboxes {
            let stored = state.source_for_mailbox(&mailbox.name).ok_or_else(|| {
                RinnsalError::MissingSource {
                    mailbox: mailbox.name.clone(),
                    state_file: self.config.state_file.clone(),
                }
            })?;
            let report = self.sync_mailbox(mailbox, stored).await?;
            mailboxes.push(report);
        }
        Ok(SyncReport { mailboxes })
    }

    async fn sync_mailbox(
        &self,
        mailbox: &MailboxConfig,
        stored: &StoredSource,
    ) -> Result<MailboxSyncReport, RinnsalError> {
        let imap = ImapClient::from_config(mailbox);
        let mut session = imap.connect().await.map_err(|source| RinnsalError::Imap {
            mailbox: mailbox.name.clone(),
            source,
        })?;
        let result = self.sync_session(mailbox, stored, &mut session).await;
        let _ = session.logout().await;
        result
    }

    async fn sync_session(
        &self,
        mailbox: &MailboxConfig,
        stored: &StoredSource,
        session: &mut ImapSession,
    ) -> Result<MailboxSyncReport, RinnsalError> {
        let folders = if mailbox.folders.is_empty() {
            session
                .list_folders()
                .await
                .map_err(|source| RinnsalError::Imap {
                    mailbox: mailbox.name.clone(),
                    source,
                })?
        } else {
            mailbox.folders.clone()
        };

        // Build the complete snapshot across all configured folders before
        // reconciling, so a move between folders keeps one stable item.
        let mut snapshot: BTreeMap<String, ParsedMessage> = BTreeMap::new();
        for folder in folders {
            session
                .examine(&folder)
                .await
                .map_err(|source| RinnsalError::Imap {
                    mailbox: mailbox.name.clone(),
                    source,
                })?;
            let uids = session
                .uid_search_all()
                .await
                .map_err(|source| RinnsalError::Imap {
                    mailbox: mailbox.name.clone(),
                    source,
                })?;
            for uid in uids {
                let Some(message) =
                    session
                        .uid_fetch(uid)
                        .await
                        .map_err(|source| RinnsalError::Imap {
                            mailbox: mailbox.name.clone(),
                            source,
                        })?
                else {
                    continue;
                };
                let parsed = parse_message(&message.raw, &message.folder, &message.flags).map_err(
                    |source| RinnsalError::Mail {
                        mailbox: mailbox.name.clone(),
                        folder: message.folder.clone(),
                        source,
                    },
                )?;
                let replace = match snapshot.get(&parsed.item_id) {
                    None => true,
                    Some(existing) => {
                        (existing.folder.as_str(), existing.payload.version.as_str())
                            > (parsed.folder.as_str(), parsed.payload.version.as_str())
                    }
                };
                if replace {
                    snapshot.insert(parsed.item_id.clone(), parsed);
                }
            }
        }

        let pond_items =
            self.client
                .list_all_items(&stored.id)
                .await
                .map_err(|source| match source {
                    ClientError::UnexpectedStatus { status, body }
                        if matches!(status, 401 | 403) =>
                    {
                        RinnsalError::SourceTokenRejected {
                            source_name: stored.name.clone(),
                            source_id: stored.id.clone(),
                            status,
                            body,
                        }
                    }
                    ClientError::UnexpectedStatus { status, body } => {
                        RinnsalError::ListingRejected {
                            source_name: stored.name.clone(),
                            source_id: stored.id.clone(),
                            status,
                            body,
                        }
                    }
                    other => RinnsalError::ListingClient {
                        source_name: stored.name.clone(),
                        source_id: stored.id.clone(),
                        source: Box::new(other),
                    },
                })?;
        let pond_versions: BTreeMap<String, String> = pond_items
            .into_iter()
            .map(|item| (item.id, item.version))
            .collect();

        let mut delivered = 0;
        let mut unchanged = 0;
        for parsed in snapshot.values() {
            if pond_versions.get(&parsed.item_id).map(String::as_str)
                == Some(parsed.payload.version.as_str())
            {
                unchanged += 1;
                continue;
            }
            let response = self
                .client
                .put_item(&stored.id, &parsed.item_id, &stored.token, &parsed.payload)
                .await
                .map_err(|source| RinnsalError::DeliveryClient {
                    source_name: stored.name.clone(),
                    source_id: stored.id.clone(),
                    item_id: parsed.item_id.clone(),
                    source: Box::new(source),
                })?;
            match response.status {
                200 | 201 => delivered += 1,
                401 | 403 => {
                    return Err(RinnsalError::SourceTokenRejected {
                        source_name: stored.name.clone(),
                        source_id: stored.id.clone(),
                        status: response.status,
                        body: response.text(),
                    })
                }
                status => {
                    return Err(RinnsalError::DeliveryRejected {
                        source_name: stored.name.clone(),
                        source_id: stored.id.clone(),
                        item_id: parsed.item_id.clone(),
                        status,
                        body: response.text(),
                    })
                }
            }
        }

        let mut deleted = 0;
        for item_id in pond_versions
            .keys()
            .filter(|item_id| !snapshot.contains_key(*item_id))
        {
            let response = self
                .client
                .delete_item(&stored.id, item_id, &stored.token)
                .await
                .map_err(|source| RinnsalError::DeletionClient {
                    source_name: stored.name.clone(),
                    source_id: stored.id.clone(),
                    item_id: item_id.clone(),
                    source: Box::new(source),
                })?;
            match response.status {
                204 => deleted += 1,
                401 | 403 => {
                    return Err(RinnsalError::SourceTokenRejected {
                        source_name: stored.name.clone(),
                        source_id: stored.id.clone(),
                        status: response.status,
                        body: response.text(),
                    })
                }
                status => {
                    return Err(RinnsalError::DeletionRejected {
                        source_name: stored.name.clone(),
                        source_id: stored.id.clone(),
                        item_id: item_id.clone(),
                        status,
                        body: response.text(),
                    })
                }
            }
        }

        Ok(MailboxSyncReport {
            mailbox: mailbox.name.clone(),
            source_id: stored.id.clone(),
            messages: snapshot.len(),
            delivered,
            deleted,
            unchanged,
        })
    }
}

async fn locate_in_session(
    session: &mut ImapSession,
    mailbox: &MailboxConfig,
    item_id: &str,
) -> Result<Option<Vec<u8>>, ImapError> {
    let folders = if mailbox.folders.is_empty() {
        session.list_folders().await?
    } else {
        mailbox.folders.clone()
    };
    for folder in folders {
        session.examine(&folder).await?;
        let uids = session.uid_search_all().await?;
        for uid in uids {
            let Some(message) = session.uid_fetch(uid).await? else {
                continue;
            };
            let Ok(parsed) = parse_message(&message.raw, &message.folder, &message.flags) else {
                continue;
            };
            if parsed.item_id == item_id {
                return Ok(Some(message.raw));
            }
        }
    }
    Ok(None)
}
