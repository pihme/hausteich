//! Registration and incremental sync orchestration for the IMAP Rinnsal.

use std::collections::{BTreeMap, HashMap};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use hausteich_client::{ClientError, FetchTask, PinnedClient, ProposedSource, RegistrationState};

use crate::cache::ContentCache;
use crate::config::{ConfigError, MailboxConfig, RinnsalConfig};
use crate::imap::{ImapClient, ImapError, ImapSession};
use crate::mail::{item_id_of, parse_message, MailError, ParsedMessage};
use crate::state::{RinnsalState, StateError, StoredSource};
use crate::tree::{AddressTree, ItemAddress};

/// Maximum original size the IMAP Rinnsal delivers, matching the server limit.
pub const MAX_ORIGINAL_BYTES: usize = 50 * 1024 * 1024;

/// Bound on the in-memory LRU cache of original bodies, in entries. The cache
/// holds content only; the address tree stays ID-only.
pub const CONTENT_CACHE_CAPACITY: usize = 64;

/// Bound on the total bytes the content cache holds, so memory stays bounded
/// regardless of how large individual bodies are.
pub const CONTENT_CACHE_MAX_BYTES: usize = 256 * 1024 * 1024;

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
    /// In-memory tree of item addresses (no content), shared across the sync
    /// and fetch tasks so an original can be located in O(1).
    tree: Arc<Mutex<AddressTree>>,
    /// Bounded LRU cache of original bodies, keyed by item id.
    cache: Arc<Mutex<ContentCache>>,
}

impl Rinnsal {
    /// Validates the config and prepares the pinned Hausteich client.
    pub fn new(config: RinnsalConfig) -> Result<Self, RinnsalError> {
        config.validate()?;
        let client = PinnedClient::new(&config.server_url, &config.fingerprint)?;
        Ok(Self {
            config,
            client,
            tree: Arc::new(Mutex::new(AddressTree::new())),
            cache: Arc::new(Mutex::new(ContentCache::new(
                CONTENT_CACHE_CAPACITY,
                CONTENT_CACHE_MAX_BYTES,
            ))),
        })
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
        let raw = self
            .original_for(mailbox, &task.id, task.locator.as_deref())
            .await?;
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
                    bytes.as_slice(),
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

    /// Serves one original: from the LRU cache when the address tree still
    /// points at the same (folder, uid), otherwise from the mailbox, caching
    /// the freshly read body. Content lives only in the cache; the address tree
    /// stays ID-only.
    async fn original_for(
        &self,
        mailbox: &MailboxConfig,
        item_id: &str,
        locator: Option<&str>,
    ) -> Result<Option<Arc<Vec<u8>>>, RinnsalError> {
        // The address tree is the cache's validity token: a cached body is
        // served only while the item is still at the same address. If the item
        // left the tree or moved, the stale cache entry is dropped and the O(1)
        // fetch (with its UIDVALIDITY check and Message-ID fallback) runs.
        let address = self
            .tree
            .lock()
            .expect("address tree lock")
            .get(item_id)
            .cloned();
        {
            let mut cache = self.cache.lock().expect("content cache lock");
            let cached = cache.cached_address(item_id);
            let cache_valid = match (&address, &cached) {
                (Some(addr), Some((folder, uid))) => addr.folder == *folder && addr.uid == *uid,
                _ => false,
            };
            if cache_valid {
                if let Some(body) = cache.get(item_id) {
                    return Ok(Some(body));
                }
            } else if cached.is_some() {
                cache.invalidate(item_id);
            }
        }

        let fetched = self.locate_original(mailbox, item_id, locator).await?;
        Ok(fetched.map(|bytes| {
            let shared = Arc::new(bytes);
            // Only bodies that are actually served (within the size limit) are
            // cached, so an oversized original is never retained.
            if shared.len() <= MAX_ORIGINAL_BYTES {
                if let Some(address) = self
                    .tree
                    .lock()
                    .expect("address tree lock")
                    .get(item_id)
                    .cloned()
                {
                    self.cache.lock().expect("content cache lock").insert(
                        item_id.to_string(),
                        address.folder,
                        address.uid,
                        Arc::clone(&shared),
                    );
                }
            }
            shared
        }))
    }

    /// Locates one original with an O(1) UID fetch guided by the address tree,
    /// guarded by a UIDVALIDITY check and a Message-ID search fallback. The
    /// locator from Hausteich is never trusted: every fetched body is re-parsed
    /// and must derive the requested item id.
    async fn locate_original(
        &self,
        mailbox: &MailboxConfig,
        item_id: &str,
        locator: Option<&str>,
    ) -> Result<Option<Vec<u8>>, RinnsalError> {
        let imap = ImapClient::from_config(mailbox);
        let mut session = imap.connect().await.map_err(|source| RinnsalError::Imap {
            mailbox: mailbox.name.clone(),
            source,
        })?;
        let result = self
            .locate_in_session(&mut session, mailbox, item_id, locator)
            .await;
        let _ = session.logout().await;
        result.map_err(|source| RinnsalError::Imap {
            mailbox: mailbox.name.clone(),
            source,
        })
    }

    /// The in-session part of `locate_original`: reads the address from the
    /// tree, examines the folder (checking UIDVALIDITY), fetches the single UID
    /// and falls back to a Message-ID search when the UID fetch misses.
    async fn locate_in_session(
        &self,
        session: &mut ImapSession,
        mailbox: &MailboxConfig,
        item_id: &str,
        locator: Option<&str>,
    ) -> Result<Option<Vec<u8>>, ImapError> {
        let address = self
            .tree
            .lock()
            .expect("address tree lock")
            .get(item_id)
            .cloned();

        let Some(address) = address else {
            // Not synced into the tree yet: a Message-ID search is the only
            // bounded route, never a full body re-scan.
            return self
                .search_by_message_id(session, mailbox, item_id, locator)
                .await;
        };

        let uidvalidity = session.examine(&address.folder).await?;
        let stored = self
            .tree
            .lock()
            .expect("address tree lock")
            .uidvalidity(&address.folder)
            .map(str::to_string);
        let uidvalidity_changed = match (&uidvalidity, &stored) {
            (Some(now), Some(was)) => now != was,
            _ => false,
        };

        if uidvalidity_changed {
            self.rebuild_folder_subtree(session, &address.folder)
                .await?;
            let rebuilt = self
                .tree
                .lock()
                .expect("address tree lock")
                .get(item_id)
                .cloned();
            if let Some(rebuilt) = rebuilt {
                if let Some(raw) = session.uid_fetch_body(rebuilt.uid).await? {
                    if item_id_of(&raw).as_deref() == Some(item_id) {
                        return Ok(Some(raw));
                    }
                }
            }
            return self
                .search_by_message_id(session, mailbox, item_id, locator)
                .await;
        }

        if let Some(raw) = session.uid_fetch_body(address.uid).await? {
            if item_id_of(&raw).as_deref() == Some(item_id) {
                return Ok(Some(raw));
            }
        }

        // UID fetch missed (message moved or deleted between syncs): fall back
        // to a Message-ID search, which reads headers only, never every body.
        self.search_by_message_id(session, mailbox, item_id, locator)
            .await
    }

    /// Re-scans one folder after a UIDVALIDITY change and rebuilds its subtree
    /// in the address tree.
    async fn rebuild_folder_subtree(
        &self,
        session: &mut ImapSession,
        folder: &str,
    ) -> Result<(), ImapError> {
        let uidvalidity = session.examine(folder).await?;
        let uids = session.uid_search_all().await?;
        let mut items = Vec::new();
        for uid in uids {
            let Some(message) = session.uid_fetch(uid).await? else {
                continue;
            };
            let Ok(parsed) = parse_message(&message.raw, &message.folder, &message.flags) else {
                continue;
            };
            items.push((uid, parsed.item_id, parsed.flags));
        }
        self.tree
            .lock()
            .expect("address tree lock")
            .rebuild_folder(folder, uidvalidity, items);
        Ok(())
    }

    /// Finds an item by Message-ID across the configured folders, fetching only
    /// the matching body and verifying its item id. No full re-scan.
    async fn search_by_message_id(
        &self,
        session: &mut ImapSession,
        mailbox: &MailboxConfig,
        item_id: &str,
        locator: Option<&str>,
    ) -> Result<Option<Vec<u8>>, ImapError> {
        let Some(message_id) = locator else {
            return Ok(None);
        };
        let folders = configured_folders(session, mailbox).await?;
        for folder in folders {
            session.examine(&folder).await?;
            for uid in session.uid_search_message_id(message_id).await? {
                if let Some(raw) = session.uid_fetch_body(uid).await? {
                    if item_id_of(&raw).as_deref() == Some(item_id) {
                        return Ok(Some(raw));
                    }
                }
            }
        }
        Ok(None)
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
        let folders = configured_folders(session, mailbox)
            .await
            .map_err(|source| RinnsalError::Imap {
                mailbox: mailbox.name.clone(),
                source,
            })?;

        // Build the complete snapshot across all configured folders before
        // reconciling, so a move between folders keeps one stable item. Along
        // the way, record the address (folder, UID, flags) of each kept item so
        // the fetch path can locate originals in O(1).
        let mut snapshot: BTreeMap<String, ParsedMessage> = BTreeMap::new();
        let mut folder_uidvalidity: HashMap<String, Option<String>> = HashMap::new();
        let mut uid_by_item: BTreeMap<String, u64> = BTreeMap::new();
        for folder in folders {
            let uidvalidity =
                session
                    .examine(&folder)
                    .await
                    .map_err(|source| RinnsalError::Imap {
                        mailbox: mailbox.name.clone(),
                        source,
                    })?;
            folder_uidvalidity.insert(folder.clone(), uidvalidity);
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
                    uid_by_item.insert(parsed.item_id.clone(), uid);
                    snapshot.insert(parsed.item_id.clone(), parsed);
                }
            }
        }

        // Record addresses only (no content) for the O(1) original fetch path.
        // Cached bodies are validated against this tree at fetch time, so no
        // cache invalidation is needed here.
        {
            let items = snapshot.iter().map(|(item_id, parsed)| {
                let uid = uid_by_item
                    .get(item_id)
                    .expect("a snapshot entry has a UID");
                (
                    item_id.clone(),
                    ItemAddress {
                        folder: parsed.folder.clone(),
                        uid: *uid,
                        flags: parsed.flags.clone(),
                    },
                )
            });
            self.tree
                .lock()
                .expect("address tree lock")
                .replace_all(items, folder_uidvalidity);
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

/// The folders a mailbox reads: the configured list, or every selectable
/// mailbox from `LIST` when no folders are configured.
async fn configured_folders(
    session: &mut ImapSession,
    mailbox: &MailboxConfig,
) -> Result<Vec<String>, ImapError> {
    if mailbox.folders.is_empty() {
        session.list_folders().await
    } else {
        Ok(mailbox.folders.clone())
    }
}
