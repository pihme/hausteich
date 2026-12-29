//! Registration and incremental sync orchestration for the IMAP Rinnsal.

use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::future::Future;
use std::path::PathBuf;
use std::pin::Pin;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use hausteich_client::{
    ClientError, FetchTask, ItemPayload, ItemSummary, PinnedClient, ProposedSource,
    RegistrationState,
};
use serde_json::json;

use hausteich_rinnsal::conversion::{Converter, NotConfigured};
use hausteich_rinnsal::docling::DoclingConverter;
use hausteich_rinnsal::hash::sha256_hex;

use crate::attachment::{self, AttachmentLimits, PlannedItem};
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

/// One stored message the sync patches: its flag list, plus its `content_hash`
/// when the stored item has none and the body was read to compute it. The hash
/// goes into the same patch, so a flag change and a missing hash cost one call
/// (REQ-120).
struct FlagPatch {
    item_id: String,
    flags: Vec<String>,
    content_hash: Option<String>,
}

/// Attachment places recorded for one mailbox message whose body was read.
struct RecordedPlaces {
    root_id: String,
    folder: String,
    uid: u64,
    places: Vec<(String, Vec<String>)>,
}

/// One resolved original: its media type and its bytes.
#[derive(Debug, Clone)]
struct Original {
    media_type: String,
    bytes: Arc<Vec<u8>>,
}

/// The mailbox message an attachment item hangs from, taken from its locator.
/// A message item has no `~` in its id and is not an attachment.
fn attachment_root<'a>(item_id: &str, locator: Option<&'a str>) -> Option<&'a str> {
    item_id.contains('~').then_some(locator).flatten()
}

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
    /// The conversion processes the attachment tree asks about. Without one,
    /// every part that needs a conversion stays in the list.
    converter: Arc<dyn Converter>,
    /// Set by a test that wants to count archive opens on the fetch task.
    archive_counts: Option<hausteich_rinnsal::archive::ArchiveCounts>,
}

/// A long-poll result: a task to deliver, a transient failure to retry, or a
/// rejection that ends the loop.
fn take_poll_task(
    source: &StoredSource,
    result: Result<FetchTask, ClientError>,
) -> Result<Option<FetchTask>, RinnsalError> {
    match result {
        Ok(task) => Ok(Some(task)),
        Err(ClientError::UnexpectedStatus { status, body }) if matches!(status, 401 | 403) => {
            Err(RinnsalError::SourceTokenRejected {
                source_name: source.name.clone(),
                source_id: source.id.clone(),
                status,
                body,
            })
        }
        Err(ClientError::UnexpectedStatus { status, body }) => {
            Err(RinnsalError::FetchPollRejected {
                source_name: source.name.clone(),
                source_id: source.id.clone(),
                status,
                body,
            })
        }
        Err(_) => Ok(None),
    }
}

impl Rinnsal {
    /// Validates the config and prepares the pinned Hausteich client. When the
    /// config names a Docling conversion process, a part that needs it is sent
    /// there (4.4); otherwise every such part stays listed.
    pub fn new(config: RinnsalConfig) -> Result<Self, RinnsalError> {
        let converter: Arc<dyn Converter> = match &config.docling {
            Some(docling) => Arc::new(DoclingConverter::new(docling).map_err(|error| {
                ConfigError::Validation(format!("could not configure docling: {error}"))
            })?),
            None => Arc::new(NotConfigured),
        };
        Self::with_converter(config, converter)
    }

    /// Validates the config and uses `converter` for the parts that need the
    /// Docling conversion process or OCR (4.4, 4.5).
    pub fn with_converter(
        config: RinnsalConfig,
        converter: Arc<dyn Converter>,
    ) -> Result<Self, RinnsalError> {
        config.validate()?;
        let client = PinnedClient::new(&config.server_url, &config.fingerprint)?;
        let converter: Arc<dyn Converter> = converter;
        Ok(Self {
            config,
            client,
            trees: Arc::new(Mutex::new(HashMap::new())),
            caches: Arc::new(Mutex::new(HashMap::new())),
            converter,
            archive_counts: None,
        })
    }

    /// Counts archive opens and member reads on this Rinnsal's fetch task.
    ///
    /// The address tree, the content cache and the converter stay shared with
    /// `self`.
    #[doc(hidden)]
    pub fn with_archive_counts(&self, counts: hausteich_rinnsal::archive::ArchiveCounts) -> Self {
        let mut rinnsal = self.clone();
        rinnsal.archive_counts = Some(counts);
        rinnsal
    }

    /// The converter this Rinnsal delivers through. A clone shares it, and so
    /// does the fetch task, so one process keeps one Docling queue (REQ-112).
    #[cfg_attr(not(test), allow(dead_code))]
    fn conversion_queue(&self) -> Arc<dyn Converter> {
        Arc::clone(&self.converter)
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
        if let Some(counts) = self.archive_counts.clone() {
            return hausteich_rinnsal::archive::counting_scope(counts, self.drive_fetches(source))
                .await;
        }
        self.drive_fetches(source).await
    }

    async fn drive_fetches(&self, source: StoredSource) -> Result<(), RinnsalError> {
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

        let mut poll: Pin<Box<dyn Future<Output = Result<FetchTask, ClientError>> + Send>> =
            Box::pin(self.client.long_poll_fetch(&source.id, &source.token));
        // Tasks whose long-poll completed while an earlier delivery was still
        // running. Delivered in arrival order after that delivery finishes.
        let mut queued: VecDeque<FetchTask> = VecDeque::new();
        loop {
            let task = if let Some(task) = queued.pop_front() {
                task
            } else {
                match take_poll_task(&source, poll.await)? {
                    Some(task) => {
                        poll = Box::pin(self.client.long_poll_fetch(&source.id, &source.token));
                        task
                    }
                    None => {
                        // The connection ended or Hausteich is temporarily
                        // unreachable; retry to stay online while the process runs.
                        tokio::time::sleep(Duration::from_millis(100)).await;
                        poll = Box::pin(self.client.long_poll_fetch(&source.id, &source.token));
                        continue;
                    }
                }
            };

            // One long-poll stays open across the IMAP read and the original
            // PUT. When that poll takes a task, it is queued and another poll
            // is opened at once, so a later fetch still finds a waiter. The
            // delivery future stays pinned: dropping it would cancel the read.
            let delivery = self.deliver_fetch(&source, &mailbox, task);
            tokio::pin!(delivery);
            let mut fatal = None;
            let delivered = loop {
                let polled = tokio::select! {
                    biased;
                    result = delivery.as_mut() => break result,
                    result = poll.as_mut(), if fatal.is_none() => result,
                };
                match take_poll_task(&source, polled) {
                    Ok(Some(next_task)) => {
                        queued.push_back(next_task);
                        poll = Box::pin(self.client.long_poll_fetch(&source.id, &source.token));
                    }
                    Ok(None) => {
                        // Retry without abandoning the delivery that is in progress.
                        poll = Box::pin(async {
                            tokio::time::sleep(Duration::from_millis(100)).await;
                            self.client.long_poll_fetch(&source.id, &source.token).await
                        });
                    }
                    Err(err) => fatal = Some(err),
                }
            };
            delivered?;
            if let Some(err) = fatal {
                return Err(err);
            }
        }
    }

    async fn deliver_fetch(
        &self,
        source: &StoredSource,
        mailbox: &MailboxConfig,
        task: FetchTask,
    ) -> Result<(), RinnsalError> {
        let original = self.original_for_task(source, mailbox, &task).await?;
        let response = match original {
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
            Some(original) if original.bytes.len() > MAX_ORIGINAL_BYTES => self
                .client
                .put_fetch_too_large(
                    &source.id,
                    &task.fetch_id,
                    &source.token,
                    Some(original.bytes.len() as u64),
                )
                .await
                .map_err(|err| RinnsalError::FetchDeliveryClient {
                    source_name: source.name.clone(),
                    source_id: source.id.clone(),
                    fetch_id: task.fetch_id.clone(),
                    item_id: task.id.clone(),
                    source: Box::new(err),
                }),
            Some(original) => self
                .client
                .put_fetch_original(
                    &source.id,
                    &task.fetch_id,
                    &source.token,
                    &original.media_type,
                    original.bytes.as_slice(),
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

    /// Resolves one fetch: a message item is served its raw message, an
    /// attachment item the part its id names.
    async fn original_for_task(
        &self,
        source: &StoredSource,
        mailbox: &MailboxConfig,
        task: &FetchTask,
    ) -> Result<Option<Original>, RinnsalError> {
        if let Some(root_id) = attachment_root(&task.id, task.locator.as_deref()) {
            return self
                .attachment_original(source, mailbox, &task.id, root_id)
                .await;
        }
        Ok(self
            .original_for(mailbox, &task.id, task.locator.as_deref())
            .await?
            .map(|bytes| Original {
                media_type: "message/rfc822".to_string(),
                bytes,
            }))
    }

    /// Serves the original of one attachment item: the part's decoded bytes and
    /// media type.
    ///
    /// The part is the recorded path under its mailbox message. A cache hit is
    /// served only while that message is still at the cached folder and UID.
    /// On a miss the mailbox message is read and only that path is walked; the
    /// id is recomputed along the path and must match. When this process has no
    /// recorded place, the mailbox message is planned again and the part is
    /// taken from that plan. A part that is not in the message is gone. The
    /// locator is the mailbox message's id, not a path of its own.
    async fn attachment_original(
        &self,
        source: &StoredSource,
        mailbox: &MailboxConfig,
        item_id: &str,
        root_id: &str,
    ) -> Result<Option<Original>, RinnsalError> {
        let Some(place) = self.with_tree(&mailbox.name, |tree| {
            tree.attachment_place(item_id).cloned()
        }) else {
            return self
                .attachment_original_replanned(source, mailbox, item_id, root_id)
                .await;
        };
        let root_address = self.with_tree(&mailbox.name, |tree| tree.get(&place.root_id).cloned());
        if let Some(address) = &root_address {
            let cached = self.with_cache_mut(&mailbox.name, |cache| {
                cache.get_at(item_id, &address.folder, address.uid)
            });
            if let Some((bytes, Some(media_type))) = cached {
                return Ok(Some(Original { media_type, bytes }));
            }
        }

        let Some(raw) = self.root_message(source, mailbox, &place.root_id).await? else {
            return Ok(None);
        };
        if item_id_of(&raw).as_deref() != Some(place.root_id.as_str()) {
            return Ok(None);
        }
        let Some(walked) = attachment::original_at_path(
            &raw,
            &place.root_id,
            &place.path,
            &AttachmentLimits::default(),
        ) else {
            return Ok(None);
        };
        if walked.id != item_id {
            return Ok(None);
        }
        let address = self.with_tree(&mailbox.name, |tree| tree.get(&place.root_id).cloned());
        if let Some(address) = address {
            if walked.bytes.len() <= MAX_ORIGINAL_BYTES {
                self.with_cache_mut(&mailbox.name, |cache| {
                    cache.insert_with_media_type(
                        item_id.to_string(),
                        address.folder,
                        address.uid,
                        Arc::clone(&walked.bytes),
                        walked.media_type.clone(),
                    );
                });
            }
        }
        Ok(Some(Original {
            media_type: walked.media_type,
            bytes: walked.bytes,
        }))
    }

    /// Plans one mailbox message again and serves the attachment it still
    /// contains. Sync does not re-read an unchanged body, so a restarted
    /// process has no recorded place until this read.
    async fn attachment_original_replanned(
        &self,
        source: &StoredSource,
        mailbox: &MailboxConfig,
        item_id: &str,
        root_id: &str,
    ) -> Result<Option<Original>, RinnsalError> {
        let Some(raw) = self.root_message(source, mailbox, root_id).await? else {
            return Ok(None);
        };
        if item_id_of(&raw).as_deref() != Some(root_id) {
            return Ok(None);
        }
        let parsed =
            parse_message(raw.as_slice(), "", &[]).map_err(|error| RinnsalError::Mail {
                mailbox: mailbox.name.clone(),
                folder: String::new(),
                source: error,
            })?;
        let Some(item) = parsed
            .attachments
            .into_iter()
            .find(|item| item.id == item_id)
        else {
            return Ok(None);
        };
        Ok(Some(Original {
            media_type: item.original_media_type,
            bytes: item.original,
        }))
    }

    /// The raw bytes of a mailbox message: from the address tree or the content
    /// cache, else found again by the Message-ID the pond holds for it.
    async fn root_message(
        &self,
        source: &StoredSource,
        mailbox: &MailboxConfig,
        root_id: &str,
    ) -> Result<Option<Arc<Vec<u8>>>, RinnsalError> {
        if let Some(bytes) = self.original_for(mailbox, root_id, None).await? {
            return Ok(Some(bytes));
        }
        let locator = self.stored_locator(source, root_id).await?;
        self.original_for(mailbox, root_id, locator.as_deref())
            .await
    }

    /// The locator Hausteich holds for one item, which is the Message-ID of a
    /// mailbox message.
    async fn stored_locator(
        &self,
        source: &StoredSource,
        item_id: &str,
    ) -> Result<Option<String>, RinnsalError> {
        let response = self.client.get_item(&source.id, item_id).await?;
        if response.status != 200 {
            return Ok(None);
        }
        let item: serde_json::Value = response.json()?;
        Ok(item
            .get("locator")
            .and_then(serde_json::Value::as_str)
            .map(str::to_string))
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
        // item's version, its stored flags and its parent from it.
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
        let mut to_patch: Vec<FlagPatch> = Vec::new();
        let mut unchanged = 0usize;
        // Places for messages whose body was read in this pass. A message that
        // was not re-read keeps the places already recorded.
        let mut planned_places: Vec<RecordedPlaces> = Vec::new();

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
                // equal set writes nothing, a different set is patched. Only a
                // changed version reads the body, and only then are the
                // attachment children compared.
                if let Some(stored_item) = pond_items
                    .get(&item_id)
                    .filter(|item| item.version == folder_version)
                {
                    // An item that carries no `fields.flags` yet is patched even
                    // when the mailbox has no flags: "not written yet" and "no
                    // flags" must not look the same on the next sync.
                    let flags_changed = !matches!(stored_flags(stored_item), Some(stored) if same_flags(&flags, &stored));
                    // The version is the folder, so a stored item that predates
                    // `content_hash` is recognised without reading its body. Its
                    // hash is the SHA-256 of the raw message, so this is the body
                    // read: the hash is patched once, and a later flag change on a
                    // hashed item never reads one (REQ-120).
                    let content_hash = if stored_item.content_hash.is_some() {
                        None
                    } else {
                        let raw = session.uid_fetch_body(uid).await.map_err(|source| {
                            RinnsalError::Imap {
                                mailbox: mailbox.name.clone(),
                                source,
                            }
                        })?;
                        raw.map(|raw| sha256_hex(&raw))
                    };
                    if content_hash.is_none() && !flags_changed {
                        unchanged += 1;
                    } else {
                        to_patch.push(FlagPatch {
                            item_id: item_id.clone(),
                            flags,
                            content_hash,
                        });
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
                planned_places.push(RecordedPlaces {
                    root_id: parsed.item_id.clone(),
                    folder: folder.clone(),
                    uid,
                    places: parsed
                        .attachments
                        .iter()
                        .map(|item| (item.id.clone(), item.path.clone()))
                        .collect(),
                });
                to_deliver.push(parsed);
            }
        }

        let messages = present.len();

        let mut delivered = 0;
        // For every message whose body was read, the ids its current attachment
        // list names. An attachment item under that message that is not listed
        // has disappeared from its parent.
        let mut listed_children: HashMap<String, HashSet<String>> = HashMap::new();
        for parsed in &to_deliver {
            self.put_tree_item(stored, &parsed.item_id, &parsed.payload)
                .await?;
            delivered += 1;
            let mut listed = HashSet::new();
            for item in &parsed.attachments {
                listed.insert(item.id.clone());
                if self.deliver_attachment(stored, item, &pond_items).await? {
                    delivered += 1;
                }
            }
            listed_children.insert(parsed.item_id.clone(), listed);
        }

        let mut patched = 0;
        for FlagPatch {
            item_id,
            flags,
            content_hash,
        } in to_patch
        {
            let patch = match content_hash {
                Some(content_hash) => {
                    json!({ "content_hash": content_hash, "fields": { "flags": flags } })
                }
                None => json!({ "fields": { "flags": flags } }),
            };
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
        for item_id in &self.disappeared_items(&pond_items, &present, &listed_children) {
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
        // still sees their own addresses. Places for messages whose body was
        // read are recorded first; replace_all keeps the rest while their
        // mailbox message stays, and drops a place whose message left.
        self.with_tree_mut(&mailbox.name, |tree| {
            for recorded in planned_places {
                tree.record_attachment_places(
                    &recorded.root_id,
                    &recorded.folder,
                    recorded.uid,
                    recorded.places,
                );
            }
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

    /// Delivers one item to the pond and maps a rejection to the failure the
    /// sync reports.
    async fn put_tree_item(
        &self,
        stored: &StoredSource,
        item_id: &str,
        payload: &ItemPayload,
    ) -> Result<(), RinnsalError> {
        let response = self
            .client
            .put_item(&stored.id, item_id, &stored.token, payload)
            .await
            .map_err(|source| RinnsalError::DeliveryClient {
                source_name: stored.name.clone(),
                source_id: stored.id.clone(),
                item_id: item_id.to_string(),
                source: Box::new(source),
            })?;
        match response.status {
            200 | 201 => Ok(()),
            401 | 403 => Err(RinnsalError::SourceTokenRejected {
                source_name: stored.name.clone(),
                source_id: stored.id.clone(),
                status: response.status,
                body: response.text(),
            }),
            status => Err(RinnsalError::DeliveryRejected {
                source_name: stored.name.clone(),
                source_id: stored.id.clone(),
                item_id: item_id.to_string(),
                status,
                body: response.text(),
            }),
        }
    }

    /// Delivers one attachment item. `false` means the part stays in its
    /// parent's list only: its bytes are already stored, or no pond item was
    /// built.
    async fn deliver_attachment(
        &self,
        stored: &StoredSource,
        item: &PlannedItem,
        pond: &BTreeMap<String, ItemSummary>,
    ) -> Result<bool, RinnsalError> {
        if pond
            .get(&item.id)
            .map(|known| known.version == item.version)
            .unwrap_or(false)
        {
            // The same bytes are stored already: no delivery and no conversion.
            return Ok(false);
        }
        let Some(payload) = attachment::pond_item(item, self.converter.as_ref()).await else {
            return Ok(false);
        };
        self.put_tree_item(stored, &item.id, &payload).await?;
        Ok(true)
    }

    /// The stored items that are gone: a message that left the mailbox, and an
    /// attachment item that left its parent's list. Items under a message whose
    /// body was not read are untouched.
    fn disappeared_items(
        &self,
        pond: &BTreeMap<String, ItemSummary>,
        present: &HashMap<String, ItemAddress>,
        listed_children: &HashMap<String, HashSet<String>>,
    ) -> Vec<String> {
        let mut doomed = Vec::new();
        for (id, stored) in pond {
            let Some(_) = stored.parent else {
                if !present.contains_key(id) {
                    doomed.push(id.clone());
                }
                continue;
            };
            let root = root_of(id, pond);
            let kept = match listed_children.get(&root) {
                Some(listed) => listed.contains(id),
                None => present.contains_key(&root),
            };
            if !kept {
                doomed.push(id.clone());
            }
        }

        // Removing an item already removes every descendant to any depth, so a
        // descendant of a doomed item is not deleted again.
        let ancestors: HashSet<String> = doomed.iter().cloned().collect();
        doomed.retain(|id| !has_stored_ancestor_in(id, pond, &ancestors));
        doomed
    }

    /// Lists a source's items from the pond and returns them by id. Each entry
    /// carries the stored version, the stored custom fields and the parent, so
    /// the reconcile can compare a message and find its attachment children.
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

/// The flags Hausteich stores for one item in `fields.flags`, or `None` when the
/// item carries no usable flag list: the key is absent, so the item predates the
/// field, or its value is not a list of strings. Hausteich stores a custom field
/// as it is given and does not interpret it, so only a list of strings counts as
/// flags and anything else is written over.
fn stored_flags(item: &ItemSummary) -> Option<Vec<String>> {
    item.fields
        .get("flags")
        .and_then(|value| value.as_array())
        .map(|values| {
            values
                .iter()
                .filter_map(|value| value.as_str().map(str::to_string))
                .collect()
        })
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

/// The message an item hangs from, following `parent` up to the item that has
/// none.
fn root_of(item_id: &str, pond: &BTreeMap<String, ItemSummary>) -> String {
    let mut current = item_id;
    for _ in 0..=pond.len() {
        match pond.get(current).and_then(|item| item.parent.as_deref()) {
            Some(parent) => current = parent,
            None => break,
        }
    }
    current.to_string()
}

/// Whether one of the item's ancestors is in `ancestors`.
fn has_stored_ancestor_in(
    item_id: &str,
    pond: &BTreeMap<String, ItemSummary>,
    ancestors: &HashSet<String>,
) -> bool {
    let mut current = item_id;
    for _ in 0..=pond.len() {
        let Some(parent) = pond.get(current).and_then(|item| item.parent.as_deref()) else {
            return false;
        };
        if ancestors.contains(parent) {
            return true;
        }
        current = parent;
    }
    false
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

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::Arc;

    use hausteich_client::ItemSummary;
    use serde_json::Map;

    use super::*;
    use crate::attachment::{PlannedContent, PlannedItem};
    use crate::config::{MailboxConfig, RinnsalConfig};
    use crate::state::StoredSource;
    use hausteich_rinnsal::conversion::{
        ConversionFuture, ConversionKind, ConversionRequest, Converter,
    };

    /// Counts conversion calls and returns nothing, so a delivery never puts.
    struct CountingNone {
        calls: AtomicUsize,
    }

    impl Converter for CountingNone {
        fn convert<'a>(&'a self, _request: ConversionRequest<'a>) -> ConversionFuture<'a> {
            self.calls.fetch_add(1, Ordering::SeqCst);
            Box::pin(async { None })
        }
    }

    fn config() -> RinnsalConfig {
        RinnsalConfig {
            server_url: "https://hausteich.example.test:8443".to_string(),
            fingerprint: "ab".repeat(32),
            rinnsal_name: "imap-home".to_string(),
            state_file: PathBuf::from("hausteich-rinnsal-imap-state.json"),
            poll_interval_ms: 500,
            sync_interval_secs: 300,
            mailboxes: vec![MailboxConfig {
                name: "Personal".to_string(),
                host: "imap.example.test".to_string(),
                port: 993,
                tls: true,
                username: "alice@example.test".to_string(),
                password: "synthetic-password".to_string(),
                folders: vec!["INBOX".to_string()],
            }],
            docling: None,
        }
    }

    // REQ-112, TC-112: this process runs a converter on its sync task and
    // another on its fetch task. Both are one converter for the Docling queue,
    // so two parts never overlap on the wire.
    #[test]
    fn every_clone_and_the_fetch_task_share_one_conversion_queue() {
        let converter: Arc<dyn Converter> = Arc::new(
            DoclingConverter::new(&hausteich_rinnsal::DoclingConfig {
                url: "http://docling.example.test:5001".to_string(),
                api_key: "synthetic-docling-key".to_string(),
            })
            .expect("converter"),
        );
        let rinnsal = Rinnsal::with_converter(config(), Arc::clone(&converter)).expect("rinnsal");
        let sync = rinnsal.conversion_queue();
        assert!(
            Arc::ptr_eq(&sync, &converter),
            "a clone must hold the same converter as the Rinnsal it came from"
        );
        assert!(
            Arc::ptr_eq(&rinnsal.clone().conversion_queue(), &sync),
            "the fetch task must convert with the same converter as the sync"
        );
    }

    fn convert_item() -> PlannedItem {
        PlannedItem {
            id: "root~doc".to_string(),
            version: "version-a".to_string(),
            parent: "root".to_string(),
            locator: "root".to_string(),
            path: vec!["doc.pdf".to_string()],
            title: "doc.pdf".to_string(),
            author: None,
            date: None,
            container: Some("INBOX".to_string()),
            tags: Vec::new(),
            privacy: None,
            fields: Map::new(),
            content: PlannedContent::Convert(ConversionKind::Document),
            original: Arc::new(b"%PDF-1.4".to_vec()),
            original_media_type: "application/pdf".to_string(),
        }
    }

    fn summary(id: &str, version: &str) -> ItemSummary {
        ItemSummary {
            id: id.to_string(),
            version: version.to_string(),
            title: None,
            author: None,
            date: None,
            container: None,
            tags: Vec::new(),
            privacy: None,
            role: Some("attachment".to_string()),
            parent: Some("root".to_string()),
            locator: Some("root".to_string()),
            content_hash: Some(version.to_string()),
            fields: Map::new(),
        }
    }

    // The same stored version skips conversion. A part the pond does not hold
    // is offered, and a refusal puts nothing.
    #[tokio::test]
    async fn a_stored_attachment_version_does_not_build_a_pond_item() {
        let converter = Arc::new(CountingNone {
            calls: AtomicUsize::new(0),
        });
        let rinnsal = Rinnsal::with_converter(config(), converter.clone()).expect("rinnsal");
        let item = convert_item();
        let stored = StoredSource {
            mailbox: "Personal".to_string(),
            id: "src".to_string(),
            name: "Personal".to_string(),
            kind: "mail".to_string(),
            token: "synthetic-token".to_string(),
        };
        let mut pond = BTreeMap::new();
        pond.insert(item.id.clone(), summary(&item.id, &item.version));

        let delivered = rinnsal
            .deliver_attachment(&stored, &item, &pond)
            .await
            .expect("a matching version is not a delivery error");
        assert!(!delivered);
        assert_eq!(
            converter.calls.load(Ordering::SeqCst),
            0,
            "the same version is not converted"
        );

        let delivered = rinnsal
            .deliver_attachment(&stored, &item, &BTreeMap::new())
            .await
            .expect("a refusal is not a delivery error");
        assert!(!delivered);
        assert_eq!(converter.calls.load(Ordering::SeqCst), 1);
    }
}
