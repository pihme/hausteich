//! Registration and incremental sync orchestration for the IMAP Rinnsal.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use hausteich_client::{
    ClientError, FetchTask, ItemSummary, PinnedClient, ProposedSource, RegistrationState,
};
use serde_json::json;

use crate::cache::ContentCache;
use crate::config::{ConfigError, MailboxConfig, RinnsalConfig};
use crate::imap::{ImapClient, ImapError, ImapSession};
use crate::mail::{
    item_id_of, item_id_of_headers, parse_message, version, MailError, ParsedMessage,
};
use crate::state::{RinnsalState, StateError, StoredSource};
use crate::tree::{AddressTree, FolderMeta, ItemAddress};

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
    /// Number of items updated in place by a patch, without a new version. An
    /// IMAP flag change takes this path, so it is neither a delivery nor an
    /// unchanged item.
    pub patched: usize,
    /// Number of items already present with the same version and flags.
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
    #[error("could not patch item {item_id} of source {source_name:?} ({source_id}): {source}")]
    PatchClient {
        source_name: String,
        source_id: String,
        item_id: String,
        #[source]
        source: Box<ClientError>,
    },
    #[error(
        "patch of item {item_id} on source {source_name:?} ({source_id}) failed with HTTP {status}: {body}"
    )]
    PatchRejected {
        source_name: String,
        source_id: String,
        item_id: String,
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
    /// One address tree per mailbox. A process may serve several mailboxes, and
    /// a sync of one mailbox must not replace the addresses of another.
    trees: Arc<Mutex<HashMap<String, AddressTree>>>,
    /// One content cache per mailbox, keyed by item id inside that mailbox.
    /// The same item id in two mailboxes must not share a cached body.
    caches: Arc<Mutex<HashMap<String, ContentCache>>>,
}

impl Rinnsal {
    /// Validates the config and prepares the pinned Hausteich client.
    pub fn new(config: RinnsalConfig) -> Result<Self, RinnsalError> {
        config.validate()?;
        let client = PinnedClient::new(&config.server_url, &config.fingerprint)?;
        Ok(Self {
            config,
            client,
            trees: Arc::new(Mutex::new(HashMap::new())),
            caches: Arc::new(Mutex::new(HashMap::new())),
        })
    }

    /// Runs `f` against one mailbox's address tree, creating it on first use.
    fn with_tree<T>(&self, mailbox: &str, f: impl FnOnce(&AddressTree) -> T) -> T {
        let mut trees = self.trees.lock().expect("address tree lock");
        f(trees.entry(mailbox.to_string()).or_default())
    }

    /// Runs `f` against one mailbox's address tree, creating it on first use.
    fn with_tree_mut<T>(&self, mailbox: &str, f: impl FnOnce(&mut AddressTree) -> T) -> T {
        let mut trees = self.trees.lock().expect("address tree lock");
        f(trees.entry(mailbox.to_string()).or_default())
    }

    /// Runs `f` against one mailbox's content cache, creating it on first use.
    fn with_cache_mut<T>(&self, mailbox: &str, f: impl FnOnce(&mut ContentCache) -> T) -> T {
        let mut caches = self.caches.lock().expect("content cache lock");
        let cache = caches
            .entry(mailbox.to_string())
            .or_insert_with(|| ContentCache::new(CONTENT_CACHE_CAPACITY, CONTENT_CACHE_MAX_BYTES));
        f(cache)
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
        let address = self.with_tree(&mailbox.name, |tree| tree.get(item_id).cloned());
        let cached_body = self.with_cache_mut(&mailbox.name, |cache| {
            let cached = cache.cached_address(item_id);
            let cache_valid = match (&address, &cached) {
                (Some(addr), Some((folder, uid))) => addr.folder == *folder && addr.uid == *uid,
                _ => false,
            };
            if cache_valid {
                cache.get(item_id)
            } else if cached.is_some() {
                cache.invalidate(item_id);
                None
            } else {
                None
            }
        });
        if let Some(body) = cached_body {
            return Ok(Some(body));
        }

        let fetched = self.locate_original(mailbox, item_id, locator).await?;
        Ok(fetched.map(|bytes| {
            let shared = Arc::new(bytes);
            // Only bodies that are actually served (within the size limit) are
            // cached, so an oversized original is never retained.
            if shared.len() <= MAX_ORIGINAL_BYTES {
                if let Some(address) =
                    self.with_tree(&mailbox.name, |tree| tree.get(item_id).cloned())
                {
                    self.with_cache_mut(&mailbox.name, |cache| {
                        cache.insert(
                            item_id.to_string(),
                            address.folder,
                            address.uid,
                            Arc::clone(&shared),
                        );
                    });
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
        let address = self.with_tree(&mailbox.name, |tree| tree.get(item_id).cloned());

        let Some(address) = address else {
            // Not synced into the tree yet: a Message-ID search is the only
            // bounded route, never a full body re-scan.
            return self
                .search_by_message_id(session, mailbox, item_id, locator)
                .await;
        };

        let uidvalidity = session.examine(&address.folder).await?.uidvalidity;
        let stored = self.with_tree(&mailbox.name, |tree| {
            tree.uidvalidity(&address.folder).map(str::to_string)
        });
        let uidvalidity_changed = match (&uidvalidity, &stored) {
            (Some(now), Some(was)) => now != was,
            _ => false,
        };

        if uidvalidity_changed {
            self.rebuild_folder_subtree(session, mailbox, &address.folder)
                .await?;
            let rebuilt = self.with_tree(&mailbox.name, |tree| tree.get(item_id).cloned());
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
        mailbox: &MailboxConfig,
        folder: &str,
    ) -> Result<(), ImapError> {
        let status = session.examine(folder).await?;
        let uids = session.uid_search_all().await?;
        let mut items = Vec::new();
        for uid in uids {
            let Some(message) = session.uid_fetch(uid).await? else {
                continue;
            };
            let Ok(parsed) = parse_message(&message.raw, &message.folder, &message.flags) else {
                continue;
            };
            items.push((uid, parsed.item_id));
        }
        self.with_tree_mut(&mailbox.name, |tree| {
            tree.rebuild_folder(
                folder,
                FolderMeta {
                    uidvalidity: status.uidvalidity,
                    uidnext: status.uidnext,
                },
                items,
            );
        });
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

        // The pond's item list, once per mailbox. It carries every stored
        // attribute except `text` and `format`, so the reconcile reads each
        // item's version and its stored flags from it.
        let pond_items = self.pond_items(stored).await?;

        // Reconcile each folder incrementally against the address tree. The
        // tree holds each item's (folder, UID), so a folder can be re-checked
        // with a UID list and a flags fetch, and only messages that are new or
        // whose folder changed get a body fetch. A move between folders keeps
        // one stable item: the same id is found in a different folder and
        // re-PUT with the new container, never deleted and re-added. A flag
        // change is a patch of `fields.flags`, never a delivery.
        let mut present: HashMap<String, ItemAddress> = HashMap::new();
        let mut folder_meta: HashMap<String, FolderMeta> = HashMap::new();
        let mut to_deliver: Vec<ParsedMessage> = Vec::new();
        let mut to_patch: Vec<(String, Vec<String>)> = Vec::new();
        let mut unchanged = 0usize;

        for folder in folders {
            let status = session
                .examine(&folder)
                .await
                .map_err(|source| RinnsalError::Imap {
                    mailbox: mailbox.name.clone(),
                    source,
                })?;

            // A UIDVALIDITY change voids the stored uid -> item mapping for this
            // folder: every UID is treated as new so its id is re-derived from
            // its headers rather than trusted from the stale index.
            let uidvalidity_changed = self.with_tree(&mailbox.name, |tree| {
                match (tree.uidvalidity(&folder), &status.uidvalidity) {
                    (Some(was), Some(now)) => was != now,
                    _ => false,
                }
            });

            let uids = session
                .uid_search_all()
                .await
                .map_err(|source| RinnsalError::Imap {
                    mailbox: mailbox.name.clone(),
                    source,
                })?;

            // Re-read flags for every current UID in one body-less fetch.
            let flags_by_uid: BTreeMap<u64, Vec<String>> = if let Some(&first) = uids.iter().min() {
                session
                    .uid_fetch_flags(first)
                    .await
                    .map_err(|source| RinnsalError::Imap {
                        mailbox: mailbox.name.clone(),
                        source,
                    })?
                    .into_iter()
                    .map(|entry| (entry.uid, entry.flags))
                    .collect()
            } else {
                BTreeMap::new()
            };

            let known_uids: HashSet<u64> = if uidvalidity_changed {
                HashSet::new()
            } else {
                self.with_tree(&mailbox.name, |tree| tree.folder_uids(&folder))
            };
            let new_uids: Vec<u64> = uids
                .iter()
                .copied()
                .filter(|uid| !known_uids.contains(uid))
                .collect();

            // Discover new UIDs from their headers (never bodies).
            let mut header_item_ids: HashMap<u64, String> = HashMap::new();
            if let Some(&first_new) = new_uids.iter().min() {
                let headers = session
                    .uid_fetch_headers(first_new)
                    .await
                    .map_err(|source| RinnsalError::Imap {
                        mailbox: mailbox.name.clone(),
                        source,
                    })?;
                for fetched in headers {
                    if !known_uids.contains(&fetched.uid) {
                        if let Some(item_id) = item_id_of_headers(&fetched.header) {
                            header_item_ids.insert(fetched.uid, item_id);
                        }
                    }
                }
            }

            // The version depends on the folder only: a flag change leaves it
            // alone and is reconciled through `fields.flags`.
            let folder_version = version(&folder);

            folder_meta.insert(
                folder.clone(),
                FolderMeta {
                    uidvalidity: status.uidvalidity,
                    uidnext: status.uidnext,
                },
            );

            for uid in uids {
                let flags = flags_by_uid.get(&uid).cloned().unwrap_or_default();

                // Resolve the stable id: from the tree for a known UID, from the
                // header for a new one, else from the full body hash.
                let known_id = if uidvalidity_changed {
                    None
                } else {
                    self.with_tree(&mailbox.name, |tree| {
                        tree.item_for_uid(&folder, uid).map(str::to_string)
                    })
                };
                let mut fetched_body: Option<Option<Vec<u8>>> = None;
                let item_id =
                    if let Some(id) = known_id {
                        id
                    } else if let Some(id) = header_item_ids.get(&uid).cloned() {
                        id
                    } else {
                        let raw = session.uid_fetch_body(uid).await.map_err(|source| {
                            RinnsalError::Imap {
                                mailbox: mailbox.name.clone(),
                                source,
                            }
                        })?;
                        fetched_body = Some(raw.clone());
                        match raw {
                            Some(raw) => match item_id_of(&raw) {
                                Some(id) => id,
                                None => continue,
                            },
                            None => continue,
                        }
                    };

                // The version is the folder, so a message that stayed in its
                // folder is recognised without reading its body. Its flags are
                // compared with the stored `fields.flags`, ignoring order: an
                // equal set writes nothing, a different set is patched.
                if let Some(stored_item) = pond_items
                    .get(&item_id)
                    .filter(|item| item.version == folder_version)
                {
                    if same_flags(&flags, &stored_flags(stored_item)) {
                        unchanged += 1;
                    } else {
                        to_patch.push((item_id.clone(), flags));
                    }
                    present.insert(
                        item_id,
                        ItemAddress {
                            folder: folder.clone(),
                            uid,
                        },
                    );
                    continue;
                }

                let raw =
                    match fetched_body.take() {
                        Some(already) => already,
                        None => session.uid_fetch_body(uid).await.map_err(|source| {
                            RinnsalError::Imap {
                                mailbox: mailbox.name.clone(),
                                source,
                            }
                        })?,
                    };
                let Some(raw) = raw else {
                    continue;
                };
                let parsed =
                    parse_message(&raw, &folder, &flags).map_err(|source| RinnsalError::Mail {
                        mailbox: mailbox.name.clone(),
                        folder: folder.clone(),
                        source,
                    })?;
                present.insert(
                    parsed.item_id.clone(),
                    ItemAddress {
                        folder: folder.clone(),
                        uid,
                    },
                );
                to_deliver.push(parsed);
            }
        }

        let messages = present.len();

        let mut delivered = 0;
        for parsed in to_deliver {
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

        let mut patched = 0;
        for (item_id, flags) in to_patch {
            let patch = json!({ "fields": { "flags": flags } });
            let response = self
                .client
                .patch_item(&stored.id, &item_id, &stored.token, &patch)
                .await
                .map_err(|source| RinnsalError::PatchClient {
                    source_name: stored.name.clone(),
                    source_id: stored.id.clone(),
                    item_id: item_id.clone(),
                    source: Box::new(source),
                })?;
            match response.status {
                200 => patched += 1,
                401 | 403 => {
                    return Err(RinnsalError::SourceTokenRejected {
                        source_name: stored.name.clone(),
                        source_id: stored.id.clone(),
                        status: response.status,
                        body: response.text(),
                    })
                }
                status => {
                    return Err(RinnsalError::PatchRejected {
                        source_name: stored.name.clone(),
                        source_id: stored.id.clone(),
                        item_id,
                        status,
                        body: response.text(),
                    })
                }
            }
        }

        let mut deleted = 0;
        for item_id in pond_items
            .keys()
            .filter(|item_id| !present.contains_key(*item_id))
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

        // Replace this mailbox's tree with the reconciled snapshot. Other
        // mailboxes keep their own trees, so a later sync of those mailboxes
        // still sees their own addresses.
        self.with_tree_mut(&mailbox.name, |tree| {
            tree.replace_all(present, folder_meta);
        });

        Ok(MailboxSyncReport {
            mailbox: mailbox.name.clone(),
            source_id: stored.id.clone(),
            messages,
            delivered,
            deleted,
            patched,
            unchanged,
        })
    }

    /// Lists a source's items from the pond and returns them by id. Each entry
    /// carries the stored version and the stored custom fields.
    async fn pond_items(
        &self,
        stored: &StoredSource,
    ) -> Result<BTreeMap<String, ItemSummary>, RinnsalError> {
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
        Ok(pond_items
            .into_iter()
            .map(|item| (item.id.clone(), item))
            .collect())
    }
}

/// The flags Hausteich stores for one item in `fields.flags`, empty when the
/// entry carries none. Hausteich stores a custom field as it is given, so a
/// value that is not a list of strings counts as no flags.
fn stored_flags(item: &ItemSummary) -> Vec<String> {
    item.fields
        .get("flags")
        .and_then(|value| value.as_array())
        .map(|values| {
            values
                .iter()
                .filter_map(|value| value.as_str().map(str::to_string))
                .collect()
        })
        .unwrap_or_default()
}

/// Whether two flag lists are the same set: the order and repeats do not
/// matter, so a mailbox that lists the same flags differently writes nothing.
fn same_flags(mailbox: &[String], stored: &[String]) -> bool {
    fn normalized(flags: &[String]) -> Vec<&str> {
        let mut flags: Vec<&str> = flags.iter().map(String::as_str).collect();
        flags.sort_unstable();
        flags.dedup();
        flags
    }
    normalized(mailbox) == normalized(stored)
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
