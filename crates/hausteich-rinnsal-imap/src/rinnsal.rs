//! Registration and initial sync orchestration for the IMAP Rinnsal.

use std::path::PathBuf;
use std::time::Duration;

use hausteich_client::{ClientError, PinnedClient, ProposedSource, RegistrationState};

use crate::config::{ConfigError, MailboxConfig, RinnsalConfig};
use crate::imap::{ImapClient, ImapError, ImapSession};
use crate::mail::{parse_message, MailError};
use crate::state::{RinnsalState, StateError, StoredSource};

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
    pub messages: usize,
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
}

impl From<ClientError> for RinnsalError {
    fn from(source: ClientError) -> Self {
        Self::Client(Box::new(source))
    }
}

/// A configured IMAP Rinnsal.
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

    /// Runs one initial sync over all configured mailboxes.
    pub async fn sync_once(&self, state: &RinnsalState) -> Result<SyncReport, RinnsalError> {
        let mut mailboxes = Vec::with_capacity(self.config.mailboxes.len());
        for mailbox in &self.config.mailboxes {
            let stored = state.source_for_mailbox(&mailbox.name).ok_or_else(|| {
                RinnsalError::MissingSource {
                    mailbox: mailbox.name.clone(),
                    state_file: self.config.state_file.clone(),
                }
            })?;
            let messages = self.sync_mailbox(mailbox, stored).await?;
            mailboxes.push(MailboxSyncReport {
                mailbox: mailbox.name.clone(),
                source_id: stored.id.clone(),
                messages,
            });
        }
        Ok(SyncReport { mailboxes })
    }

    async fn sync_mailbox(
        &self,
        mailbox: &MailboxConfig,
        stored: &StoredSource,
    ) -> Result<usize, RinnsalError> {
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
    ) -> Result<usize, RinnsalError> {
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
        let mut delivered = 0;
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
                            item_id: parsed.item_id,
                            status,
                            body: response.text(),
                        })
                    }
                }
            }
        }
        Ok(delivered)
    }
}
