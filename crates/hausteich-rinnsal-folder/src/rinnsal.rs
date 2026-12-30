//! Registration and incremental sync orchestration for the folder Rinnsal
//! (REQ-41, REQ-43, REQ-45, REQ-124).
//!
//! One process serves every configured root as one source of kind `file`. A
//! sync walks each root under the current rules and compares what it found with
//! the pond's item list: a file whose id the pond does not hold is delivered, a
//! file whose size or modification time differs from the stored `fields` is read
//! again, and every stored item the walk did not see is deleted. Because the
//! deletion is driven by the walk, a narrowed rule, a file removed from the
//! disk, and a root taken out of the config all take their items with them on
//! the next sync.
//!
//! What a qualifying file is decided in two places, and those are the seams
//! the later tickets extend: [`Rinnsal::read_qualifying`] reads a walked file
//! when its bytes could be an item (an archive file, a text file, or a PDF or
//! office file), and [`Rinnsal::deliver_file`] turns those bytes into one item
//! with no parent. A folder archive (#95) is claimed there before the
//! loose-file delivery and delivered by [`Rinnsal::deliver_archive`], so its
//! members land as its children rather than as loose files.
//!
//! Config-narrowing deletion (#96, REQ-124) is the reconcile at the end of
//! [`Rinnsal::sync_root`], held to one line: it deletes an item only when the
//! walk saw its path and the item still there is no item the current rules
//! deliver. An item whose file the sync could not read this time is kept,
//! because REQ-45 retries it on the next sync. A source whose root left the
//! config is still served from the state file, so its items are deleted with
//! the token the state holds until the owner revokes the source. An item no
//! walk can see, such as an archive member (#95), is left to the ancestor
//! whose deletion takes it along (REQ-23).

use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use hausteich_client::{
    ClientError, ClientResponse, FetchTask, ItemPayload, PinnedClient, ProposedSource,
    RegistrationState,
};
use hausteich_rinnsal::pond::{self, ListedPart, Match, Outcome, Pond, Verb};
use serde_json::{json, Map, Value};

use hausteich_rinnsal::conversion::{ConversionKind, ConversionRequest, Converter, NotConfigured};
use hausteich_rinnsal::docling::DoclingConverter;
use hausteich_rinnsal::hash::sha256_hex;
use hausteich_rinnsal::pagecount;

use crate::archive;
use crate::classify::{classify, FileKind};
use crate::config::{ConfigError, RinnsalConfig, RootConfig};
pub use crate::fetch::fetch_failure as loop_failure;
use crate::fetch::FolderDeliverer;
use crate::files::{
    components_of, home_dir, is_dot_name, is_root_or_parent_of_home, path_below, read_bounded,
    resolve_root, RootError,
};
use crate::state::{RinnsalState, StateError, StoredSource};
use crate::walk::{walk, walked_file, WalkRules, WalkedFile};

/// The source kind every root is registered as (REQ-41).
pub const SOURCE_KIND: &str = "file";

/// The role a member of a folder archive is delivered with (REQ-123).
pub const ATTACHMENT_ROLE: &str = "attachment";

/// Most bytes of an archive file that are read before it is opened: the 50 MB
/// Hausteich passes through as an original (REQ-69), and one byte to tell that
/// the file is above it.
pub const ARCHIVE_READ_BYTES: u64 = hausteich_rinnsal::fetch::MAX_ORIGINAL_BYTES as u64;

/// Outcome of ensuring the Rinnsal is registered.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RegistrationDecision {
    Approved(RinnsalState),
    Denied,
}

/// Result of one sync pass over all configured roots.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct SyncReport {
    pub roots: Vec<RootSyncReport>,
}

/// Result of one sync pass for one root.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RootSyncReport {
    pub root: String,
    pub source_id: String,
    /// Number of files the walk saw.
    pub files: usize,
    /// Number of items delivered in this pass.
    pub delivered: usize,
    /// Number of stored items whose `content_hash` was written by a patch.
    pub patched: usize,
    /// Number of files left unstored in this pass, because Docling did not
    /// convert one; it is tried again on the next sync (REQ-45).
    pub unstored: usize,
    /// Number of items removed from Hausteich in this pass.
    pub deleted: usize,
    /// Number of walked files that were already stored as they are.
    pub unchanged: usize,
    /// Number of walked files that are no item: an image, another type, an
    /// empty file, one over the cap, one that cannot be read, or a document
    /// Docling does not convert.
    pub skipped: usize,
}

/// Errors surfaced by the Rinnsal.
#[derive(Debug, thiserror::Error)]
pub enum RinnsalError {
    #[error(transparent)]
    Config(#[from] ConfigError),
    #[error(transparent)]
    Root(#[from] RootError),
    #[error(transparent)]
    State(#[from] StateError),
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
    #[error("approved registration returned {approved} sources for {proposed} proposed roots")]
    SourceCountMismatch { proposed: usize, approved: usize },
    #[error(
        "root {root:?} has no approved source in {state_file}; remove the state file to register again"
    )]
    MissingSource { root: String, state_file: PathBuf },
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
}

impl From<ClientError> for RinnsalError {
    fn from(source: ClientError) -> Self {
        Self::Client(Box::new(source))
    }
}

/// One root as this process serves it: the configured root, its resolved
/// physical directory, and the home its symlink targets are checked against.
#[derive(Debug, Clone)]
pub(crate) struct Root {
    pub(crate) config: RootConfig,
    pub(crate) physical: PathBuf,
    pub(crate) home: PathBuf,
}

/// A configured folder Rinnsal.
#[derive(Clone)]
pub struct Rinnsal {
    pub(crate) config: RinnsalConfig,
    client: PinnedClient,
    roots: Arc<Vec<Root>>,
    rules: Arc<WalkRules>,
    converter: Arc<dyn Converter>,
}

impl Rinnsal {
    /// Checks the config and every root, and prepares the pinned Hausteich
    /// client. A refused root keeps the process from starting (REQ-41). When the
    /// config names a Docling process, a PDF or office file is sent there;
    /// without one such a file leaves no item (REQ-45).
    pub fn new(config: RinnsalConfig) -> Result<Self, RinnsalError> {
        let converter: Arc<dyn Converter> = match &config.docling {
            Some(docling) => Arc::new(DoclingConverter::new(docling).map_err(|error| {
                ConfigError::Validation(format!("could not configure docling: {error}"))
            })?),
            None => Arc::new(NotConfigured),
        };
        Self::with_converter(config, converter)
    }

    /// The same, with `converter` in place of the Docling process.
    pub fn with_converter(
        config: RinnsalConfig,
        converter: Arc<dyn Converter>,
    ) -> Result<Self, RinnsalError> {
        config.validate()?;
        let home = home_dir().unwrap_or_default();
        let mut roots = Vec::with_capacity(config.roots.len());
        for root in &config.roots {
            let physical = resolve_root(&root.path, &home)?;
            roots.push(Root {
                config: root.clone(),
                physical,
                home: home.clone(),
            });
        }
        let client = PinnedClient::new(&config.server_url, &config.fingerprint)?;
        let rules = Arc::new(WalkRules::new(&config.blacklist, &config.skip_names));
        Ok(Self {
            config,
            client,
            roots: Arc::new(roots),
            rules,
            converter,
        })
    }

    pub fn config(&self) -> &RinnsalConfig {
        &self.config
    }

    pub(crate) fn client(&self) -> PinnedClient {
        self.client.clone()
    }

    /// The root a stored source belongs to.
    pub(crate) fn root_of(&self, source: &StoredSource) -> Option<Root> {
        self.roots
            .iter()
            .find(|root| root.config.name == source.root)
            .cloned()
    }

    /// The root a stored source is walked from: the configured one, or the path
    /// the state holds when its root left the config and that path still is a
    /// directory. A source outlives its root in the config until the owner
    /// revokes it (REQ-124).
    pub(crate) fn root_of_or_stored(&self, source: &StoredSource) -> Option<Root> {
        if let Some(root) = self.root_of(source) {
            return Some(root);
        }
        let home = home_dir().unwrap_or_default();
        let physical = resolve_root(&PathBuf::from(&source.root_path), &home).ok()?;
        Some(Root {
            config: RootConfig {
                name: source.root.clone(),
                path: physical.clone(),
            },
            physical,
            home,
        })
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
            .roots
            .iter()
            .map(|root| ProposedSource {
                name: self.config.source_name(root),
                kind: SOURCE_KIND.to_string(),
            })
            .collect();
        let registration = self
            .client
            .register(&self.rinnsal_name(), &proposed)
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
                if sources.len() != self.config.roots.len() {
                    return Err(RinnsalError::SourceCountMismatch {
                        proposed: self.config.roots.len(),
                        approved: sources.len(),
                    });
                }
                let stored: Vec<StoredSource> = self
                    .config
                    .roots
                    .iter()
                    .zip(sources)
                    .map(|(root, source)| StoredSource {
                        root: root.name.clone(),
                        root_path: root.path.to_string_lossy().into_owned(),
                        id: source.id,
                        name: source.name,
                        kind: source.kind,
                        token: source.token,
                    })
                    .collect();
                let state = RinnsalState {
                    rinnsal_name: self.rinnsal_name(),
                    sources: stored,
                };
                state.save(&self.config.state_file)?;
                Ok(RegistrationDecision::Approved(state))
            }
        }
    }

    /// The registration name of this process: one per computer (REQ-41).
    fn rinnsal_name(&self) -> String {
        format!("folder-{}", self.config.computer_name)
    }

    /// Holds the fetch long-poll for every approved source in `state` and
    /// serves original fetch requests until a fatal error occurs or the task
    /// is dropped, which closes the connections and goes offline.
    pub async fn serve_fetches(&self, state: &RinnsalState) -> Result<(), RinnsalError> {
        let mut tasks = tokio::task::JoinSet::new();
        for source in state.sources.clone() {
            let deliverer = FolderDeliverer::new(self.clone(), source)?;
            tasks.spawn(async move {
                hausteich_rinnsal::fetch::serve_source(&deliverer)
                    .await
                    .map_err(loop_failure)
            });
        }
        while let Some(result) = tasks.join_next().await {
            match result {
                Ok(Ok(())) => {}
                Ok(Err(err)) => return Err(err),
                Err(err) => {
                    return Err(RinnsalError::Client(Box::new(ClientError::Io(
                        std::io::Error::other(err.to_string()),
                    ))))
                }
            }
        }
        Ok(())
    }

    /// Runs one sync over every configured root and every stored source whose
    /// root left the config.
    ///
    /// A stored source outlives its root in the config: the owner revokes it,
    /// not the config file. Until then it is walked under the current rules and
    /// its items are deleted with the token the state holds (REQ-124). One whose
    /// directory is gone has no walk, so it is left alone.
    pub async fn sync_once(&self, state: &RinnsalState) -> Result<SyncReport, RinnsalError> {
        let mut roots = Vec::with_capacity(state.sources.len());
        for root in self.roots.iter() {
            let stored = state.source_for_root(&root.config.name).ok_or_else(|| {
                RinnsalError::MissingSource {
                    root: root.config.name.clone(),
                    state_file: self.config.state_file.clone(),
                }
            })?;
            roots.push(self.sync_root(root, stored).await?);
        }
        for stored in self.removed_sources(state) {
            roots.push(self.sync_stored_source(stored).await?);
        }
        Ok(SyncReport { roots })
    }

    /// The stored sources whose root the config no longer names, in state-file
    /// order.
    fn removed_sources<'a>(&self, state: &'a RinnsalState) -> Vec<&'a StoredSource> {
        state
            .sources
            .iter()
            .filter(|source| {
                !self
                    .roots
                    .iter()
                    .any(|root| root.config.name == source.root)
            })
            .collect()
    }

    /// Syncs one stored source whose root left the config. It still delivers what
    /// its directory holds and deletes what the rules no longer deliver, so a
    /// file removed from the disk goes from the pond as well (REQ-124).
    async fn sync_stored_source(
        &self,
        stored: &StoredSource,
    ) -> Result<RootSyncReport, RinnsalError> {
        let home = home_dir().unwrap_or_default();
        match resolve_root(&PathBuf::from(&stored.root_path), &home) {
            Ok(physical) => {
                let root = Root {
                    config: RootConfig {
                        name: stored.root.clone(),
                        path: physical.clone(),
                    },
                    physical,
                    home,
                };
                self.sync_root(&root, stored).await
            }
            // The root directory is gone, or no longer a directory this process
            // may read: there is nothing to walk, and nothing is deleted on a
            // guess.
            Err(_) => Ok(RootSyncReport {
                root: stored.root.clone(),
                source_id: stored.id.clone(),
                files: 0,
                delivered: 0,
                patched: 0,
                unstored: 0,
                deleted: 0,
                unchanged: 0,
                skipped: 0,
            }),
        }
    }

    async fn sync_root(
        &self,
        root: &Root,
        stored: &StoredSource,
    ) -> Result<RootSyncReport, RinnsalError> {
        // The pond's item list, once per root. It carries every stored
        // attribute except `text` and `format`, so the reconcile reads each
        // item's version, its content hash and its stored `size` and `modified`
        // here, without touching the file.
        let pond = self.pond_items(stored).await?;
        let walked = walk(&root.physical, &self.rules, &root.home);

        let mut report = RootSyncReport {
            root: root.config.name.clone(),
            source_id: stored.id.clone(),
            files: walked.len(),
            delivered: 0,
            patched: 0,
            unstored: 0,
            deleted: 0,
            unchanged: 0,
            skipped: 0,
        };
        let mut present: HashMap<String, Seen> = HashMap::with_capacity(walked.len());

        for file in walked {
            let stored_item = pond.get(&file.id);
            // The same size and modification time, and a stored hash to compare
            // against: the file is not read (REQ-43). A stored item without a
            // hash is patched with it, and that needs the bytes (REQ-120).
            // The comparison is the shared one (TC-126).
            if let Some(item) = stored_item {
                // The file's type is checked too: the same size and time cannot
                // say a file that no longer qualifies is the stored item
                // (REQ-44, REQ-124).
                if pond.fields_match(&metadata_part(&file)) == Match::Current
                    && item.content_hash.is_some()
                    && !self.is_no_item(&file)
                {
                    present.insert(file.id.clone(), Seen::Delivered);
                    report.unchanged += 1;
                    continue;
                }
            }
            let Some(qualifying) = self.read_qualifying(&file, &pond) else {
                // Not a file this Rinnsal delivers, empty, over the cap, or
                // unreadable: no item. A stored item for a file the read could
                // not hand over is kept, because REQ-45 reads it again on the
                // next sync; one the rules or the bytes keep out is deleted
                // below (REQ-124).
                present.insert(file.id.clone(), seen_without_bytes(&file));
                report.skipped += 1;
                continue;
            };
            present.insert(file.id.clone(), Seen::Delivered);
            let outcome = match qualifying {
                Qualifying::Loose(bytes) => self.deliver_file(stored, &file, &bytes, &pond).await?,
                Qualifying::Archive(bytes, members) => {
                    self.deliver_archive(stored, &file, &bytes, &members, &pond)
                        .await?
                }
                Qualifying::Unchanged => Delivered::Unchanged,
            };
            match outcome {
                Delivered::Item => report.delivered += 1,
                Delivered::HashPatched => report.patched += 1,
                Delivered::Unconverted => report.unstored += 1,
                Delivered::Skipped => report.skipped += 1,
                Delivered::Unchanged => report.unchanged += 1,
            }
        }

        // Every stored item the current rules would not deliver is gone
        // (REQ-124): the walk saw its path and the file is not one this sync
        // delivers, the path is a file that is not there at all, or no walk sees
        // the path because the root is gone. A file the walk did not see has left
        // the disk, moved, or been renamed (REQ-43). An item whose file could not
        // be read or converted this time is kept (REQ-45).
        //
        // An archive file's members are stored although no walked file has their
        // id, so every id below a walked file's id and `/` belongs to that file
        // and stays (REQ-123): deleting the archive item takes them with it
        // (REQ-23).
        let seen: BTreeMap<String, bool> = pond
            .items()
            .keys()
            .map(|item_id| {
                let kept = match present.get(item_id) {
                    // A file the walk saw: gone when the rules keep it out.
                    Some(Seen::Delivered | Seen::Unreadable) => true,
                    Some(Seen::Excluded) => false,
                    // A file the walk did not see is still there, but the rules
                    // keep it out, or it is not there at all.
                    None => {
                        is_under_rules(&root.physical, item_id, &self.rules, &self.config)
                            && !file_is_gone(&root.physical, item_id)
                    }
                };
                // A member of a walked file belongs to it and is kept with it
                // (REQ-123): no walk sees the member's id, so its `/`-prefix says
                // it belongs to a file the walk saw (TC-124).
                (
                    item_id.clone(),
                    kept || has_walked_prefix(item_id, &present),
                )
            })
            .collect();
        // The gone list is the shared one (TC-126). An item that was delivered
        // or patched in this pass is not deleted: its id is present, and a
        // delivery replaces the stored item.
        for item_id in pond::gone(&pond, &seen) {
            self.delete_item(stored, &item_id).await?;
            report.deleted += 1;
        }

        Ok(report)
    }

    /// Whether a file is one the rules keep out without reading it: empty, or
    /// over the cap. A file's type needs its bytes and is decided by
    /// [`Rinnsal::read_qualifying`].
    fn is_no_item(&self, file: &WalkedFile) -> bool {
        file.size == 0 || file.size > self.config.max_file_bytes
    }

    /// Reads a walked file when its bytes could be an item: an archive file
    /// (REQ-123), a text file, or a PDF or office file.
    ///
    /// A loose file's read is bounded by one byte past `max_file_bytes`, so it
    /// is never held above it; an empty file, a file over the cap, an image and
    /// any other file are `None` here (REQ-44, REQ-46). An archive file is an
    /// item at any size, so its read stops one byte past the 50 MB Hausteich
    /// passes through as an original (REQ-69): the members are then taken from
    /// what was read and the item is delivered. Opening uses the shared opener
    /// with this file's member limit (REQ-125).
    fn read_qualifying(&self, file: &WalkedFile, pond: &Pond) -> Option<Qualifying> {
        if let Some(kind) = archive::kind_of_name(&file.title) {
            // A stored archive whose size and modification time are unchanged
            // is not read again (REQ-43); there is nothing for a hash patch to
            // do, because an archive item's bytes are the file itself.
            // An unchanged archive is not opened again, and its members are
            // left as they are.
            // The comparison is the shared one (TC-126).
            if pond.get(&file.id).is_some()
                && pond.fields_match(&metadata_part(file)) == Match::Current
            {
                return Some(Qualifying::Unchanged);
            }
            // Unreadable archive bytes open as an empty listing, so the file
            // itself is still delivered (REQ-110, REQ-123).
            let bytes = read_bounded(&file.path, ARCHIVE_READ_BYTES)
                .map(|(bytes, _)| bytes)
                .unwrap_or_default();
            let members = archive::open(kind, &bytes, self.config.max_file_bytes);
            return Some(Qualifying::Archive(bytes, members));
        }
        if file.size == 0 || file.size > self.config.max_file_bytes {
            return None;
        }
        let (bytes, _) = read_bounded(&file.path, self.config.max_file_bytes).ok()?;
        if bytes.is_empty() || bytes.len() as u64 > self.config.max_file_bytes {
            return None;
        }
        match classify(&file.title, &bytes) {
            FileKind::Text(_) | FileKind::Document(_) => Some(Qualifying::Loose(bytes)),
            FileKind::Image | FileKind::Other => None,
        }
    }

    /// Puts an archive file's item and, after it, one item for each member that
    /// is delivered (REQ-123).
    ///
    /// The archive's text is its member paths, one per line, and its fields
    /// carry `fields.attachments`. A member's id is the archive path, `/`, and
    /// the member path; its parent is the archive, its role `attachment`, its
    /// title the member path, and its author, date, container, tags and privacy
    /// are the archive item's. An unchanged archive puts nothing.
    async fn deliver_archive(
        &self,
        stored: &StoredSource,
        file: &WalkedFile,
        bytes: &[u8],
        members: &[archive::OpenedMember],
        pond: &Pond,
    ) -> Result<Delivered, RinnsalError> {
        let hash = sha256_hex(bytes);
        let payload = ItemPayload {
            version: hash.clone(),
            format: "text/plain".to_string(),
            text: archive::listing_text(members),
            title: Some(file.title.clone()),
            author: None,
            date: Some(file.modified.to_string()),
            container: file.container.clone(),
            tags: Vec::new(),
            privacy: None,
            role: None,
            parent: None,
            locator: Some(locator(
                &self.config.computer_name,
                &root_name(&self.config, stored),
                &file.components,
            )),
            content_hash: Some(hash),
            fields: archive::archive_fields(file.size, file.modified, members, &file.id),
        };
        self.put_item(stored, &file.id, &payload).await?;
        for member in members {
            let Some(member_bytes) = &member.deliverable else {
                continue;
            };
            let Some(format) = member.format else {
                continue;
            };
            let member_payload = ItemPayload {
                version: sha256_hex(member_bytes),
                format: format.to_string(),
                text: String::from_utf8_lossy(member_bytes).into_owned(),
                title: Some(member.name.clone()),
                author: payload.author.clone(),
                date: payload.date.clone(),
                container: payload.container.clone(),
                tags: payload.tags.clone(),
                privacy: payload.privacy.clone(),
                role: Some(ATTACHMENT_ROLE.to_string()),
                parent: Some(file.id.clone()),
                locator: payload.locator.clone(),
                content_hash: Some(sha256_hex(member_bytes)),
                fields: Map::new(),
            };
            let member_id = archive::member_id(&file.id, &member.name);
            self.put_item(stored, &member_id, &member_payload).await?;
        }
        // A stored item below this archive that the new listing does not name
        // belongs to a member the archive no longer holds (REQ-124).
        let prefix = format!("{}/", file.id);
        let listed: Vec<String> = members
            .iter()
            .map(|member| archive::member_id(&file.id, &member.name))
            .collect();
        // The members are compared by the shared rule (TC-126).
        let members_only = Pond::from_listing(
            pond.items()
                .values()
                .filter(|item| item.id.starts_with(&prefix))
                .cloned()
                .collect(),
        );
        let kept: BTreeMap<String, bool> = members_only
            .items()
            .keys()
            .map(|item_id| (item_id.clone(), listed.contains(item_id)))
            .collect();
        for item_id in pond::gone(&members_only, &kept) {
            self.delete_item(stored, &item_id).await?;
        }
        Ok(Delivered::Item)
    }

    /// Turns one qualifying file into its item, or patches the one thing a
    /// stored item lacks.
    ///
    /// This is the loose-file delivery a folder archive (#95) extends: an
    /// archive is its own item with children, so its claim runs before this
    /// one and this one then only sees true loose files.
    async fn deliver_file(
        &self,
        stored: &StoredSource,
        file: &WalkedFile,
        bytes: &[u8],
        seen: &Pond,
    ) -> Result<Delivered, RinnsalError> {
        let hash = sha256_hex(bytes);
        let part = bytes_part(file, bytes);
        let (format, text) = match classify(&file.title, bytes) {
            FileKind::Text(format) => (
                format.to_string(),
                String::from_utf8_lossy(bytes).into_owned(),
            ),
            FileKind::Document(media_type) => {
                // The same bytes keep the same version, so a stored document is
                // not sent to Docling again (REQ-43, REQ-45).
                match seen.bytes_match(&part) {
                    Match::Current => return Ok(Delivered::Unchanged),
                    Match::HashMissing => {
                        self.patch_hash(stored, &file.id, &hash).await?;
                        return Ok(Delivered::HashPatched);
                    }
                    Match::Absent | Match::Changed => {}
                }
                let request = ConversionRequest {
                    kind: ConversionKind::Document,
                    name: &file.title,
                    media_type,
                    bytes,
                    budget_seconds: pagecount::budget_seconds(media_type, bytes),
                };
                let Some(converted) = self.converter.convert(request).await else {
                    return Ok(Delivered::Unconverted);
                };
                (converted.format, converted.text)
            }
            FileKind::Image | FileKind::Other => return Ok(Delivered::Skipped),
        };
        // The bytes are stored and only the hash is missing: the item already
        // exists, so the hash arrives by patch (REQ-120).
        match seen.bytes_match(&part) {
            Match::Current => return Ok(Delivered::Unchanged),
            Match::HashMissing => {
                self.patch_hash(stored, &file.id, &hash).await?;
                return Ok(Delivered::HashPatched);
            }
            Match::Absent | Match::Changed => {}
        }
        let payload = ItemPayload {
            version: hash.clone(),
            format,
            text,
            title: Some(file.title.clone()),
            author: None,
            date: Some(file.modified.to_string()),
            container: file.container.clone(),
            tags: Vec::new(),
            privacy: None,
            role: None,
            parent: None,
            locator: Some(locator(
                &self.config.computer_name,
                &root_name(&self.config, stored),
                &file.components,
            )),
            content_hash: Some(hash),
            fields: metadata_fields(file),
        };
        self.put_item(stored, &file.id, &payload).await?;
        Ok(Delivered::Item)
    }

    /// Writes a stored item's missing `content_hash`. The patch leaves the text
    /// and the chunks as they are (REQ-120).
    async fn patch_hash(
        &self,
        stored: &StoredSource,
        item_id: &str,
        hash: &str,
    ) -> Result<(), RinnsalError> {
        let patch = json!({ "content_hash": hash });
        self.patch_item(stored, item_id, &patch).await
    }

    async fn put_item(
        &self,
        stored: &StoredSource,
        item_id: &str,
        payload: &ItemPayload,
    ) -> Result<(), RinnsalError> {
        let answer = self
            .client
            .put_item(&stored.id, item_id, &stored.token, payload)
            .await;
        pond_result(stored, Verb::Deliver, Some(item_id), answer)
    }

    async fn patch_item(
        &self,
        stored: &StoredSource,
        item_id: &str,
        patch: &Value,
    ) -> Result<(), RinnsalError> {
        let answer = self
            .client
            .patch_item(&stored.id, item_id, &stored.token, patch)
            .await;
        pond_result(stored, Verb::Patch, Some(item_id), answer)
    }

    async fn delete_item(&self, stored: &StoredSource, item_id: &str) -> Result<(), RinnsalError> {
        let answer = self
            .client
            .delete_item(&stored.id, item_id, &stored.token)
            .await;
        pond_result(stored, Verb::Delete, Some(item_id), answer)
    }

    /// Lists a source's items from the pond and returns them by id. Every page
    /// carries the source's token, so a revoked token fails the sync here,
    /// naming the source, rather than reconciling against an empty page.
    ///
    /// A refused token is raised here first on every sync, so it names the
    /// source rather than surfacing as a bare client error.
    async fn pond_items(&self, stored: &StoredSource) -> Result<Pond, RinnsalError> {
        let items = self
            .client
            .list_items_with_token(&stored.id, &stored.token)
            .await
            .map_err(|source| list_failure(stored, source))?;
        Ok(Pond::from_listing(items))
    }

    /// Resolves one fetch to the original of the file its id names under this
    /// root: the walk from the root under the current rules (REQ-43).
    ///
    /// The id is the walked path, never the stored locator, and only the id's
    /// components are opened below the root.
    pub(crate) fn original_for_task(&self, root: &Root, task: &FetchTask) -> Option<Vec<u8>> {
        let id = task.id.as_str();
        let components = components_of(id)?;
        let path = path_below(&root.physical, &components);
        let file = walk_one(root, &components, &path, &self.rules)?;
        self.read_original(&file)
    }

    /// Reads a walked file's original. `None` is gone: empty, over the cap, out
    /// of the rules, or no longer the file it was.
    ///
    /// An archive file is an item at any size, so its original is read up to
    /// the 50 MB Hausteich passes through; above that the item exists and its
    /// original is gone (REQ-69, REQ-123).
    fn read_original(&self, file: &WalkedFile) -> Option<Vec<u8>> {
        if archive::kind_of_name(&file.title).is_some() {
            let (bytes, _) = read_bounded(&file.path, ARCHIVE_READ_BYTES).ok()?;
            return (bytes.len() as u64 <= ARCHIVE_READ_BYTES).then_some(bytes);
        }
        if file.size == 0 || file.size > self.config.max_file_bytes {
            return None;
        }
        let (bytes, _) = read_bounded(&file.path, self.config.max_file_bytes).ok()?;
        if bytes.is_empty() || bytes.len() as u64 > self.config.max_file_bytes {
            return None;
        }
        match classify(&file.title, &bytes) {
            // A document is handed out as the file itself; its item's text is
            // the Docling document.
            FileKind::Text(_) | FileKind::Document(_) => Some(bytes),
            FileKind::Image | FileKind::Other => None,
        }
    }
}

/// What one walked file turned out to be when it was read (REQ-123).
enum Qualifying {
    /// A loose file's bytes, for [`Rinnsal::deliver_file`].
    Loose(Vec<u8>),
    /// An archive file's bytes and its members, for [`Rinnsal::deliver_archive`].
    Archive(Vec<u8>, Vec<archive::OpenedMember>),
    /// An archive file the pond holds as it is: it is not opened again
    /// (REQ-43).
    Unchanged,
}
/// What the walk left for the reconcile. Only a file the sync could not read is
/// kept despite its stored item; everything else the walk saw is either
/// delivered or excluded by the current rules (REQ-124, REQ-45).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Seen {
    /// The file is an item under the current rules: unchanged, delivered,
    /// patched, still to be converted, or no longer read because the type is
    /// not one this Rinnsal delivers.
    Delivered,
    /// The file could not be read this time: it is tried again on the next sync.
    Unreadable,
    /// The file is empty, over the cap, or of a type the bytes keep out: the
    /// rules do not deliver it.
    Excluded,
}

/// One classified pond answer, as this Rinnsal reports it.
fn pond_result(
    stored: &StoredSource,
    verb: Verb,
    item_id: Option<&str>,
    answer: Result<ClientResponse, ClientError>,
) -> Result<(), RinnsalError> {
    let source_name = stored.name.clone();
    let source_id = stored.id.clone();
    match hausteich_rinnsal::pond::classify(verb, answer) {
        Ok(Outcome::Success) => Ok(()),
        Ok(Outcome::TokenRefused(refused)) => Err(RinnsalError::SourceTokenRejected {
            source_name,
            source_id,
            status: refused.status,
            body: refused.body,
        }),
        Ok(Outcome::Rejected { status, body }) => Err(rejected(
            verb,
            source_name,
            source_id,
            item_id,
            status,
            body,
        )),
        Err(source) => Err(transport(verb, source_name, source_id, item_id, source)),
    }
}

fn list_failure(stored: &StoredSource, source: ClientError) -> RinnsalError {
    match pond_result(stored, Verb::List, None, Err(source)) {
        Err(error) => error,
        Ok(()) => unreachable!("list 200 is returned as items, not as an error status"),
    }
}

fn rejected(
    verb: Verb,
    source_name: String,
    source_id: String,
    item_id: Option<&str>,
    status: u16,
    body: String,
) -> RinnsalError {
    let item_id = item_id.unwrap_or_default().to_string();
    match verb {
        Verb::Deliver => RinnsalError::DeliveryRejected {
            source_name,
            source_id,
            item_id,
            status,
            body,
        },
        Verb::Patch => RinnsalError::PatchRejected {
            source_name,
            source_id,
            item_id,
            status,
            body,
        },
        Verb::Delete => RinnsalError::DeletionRejected {
            source_name,
            source_id,
            item_id,
            status,
            body,
        },
        Verb::List => RinnsalError::ListingRejected {
            source_name,
            source_id,
            status,
            body,
        },
    }
}

fn transport(
    verb: Verb,
    source_name: String,
    source_id: String,
    item_id: Option<&str>,
    source: ClientError,
) -> RinnsalError {
    let source = Box::new(source);
    let item_id = item_id.unwrap_or_default().to_string();
    match verb {
        Verb::Deliver => RinnsalError::DeliveryClient {
            source_name,
            source_id,
            item_id,
            source,
        },
        Verb::Patch => RinnsalError::PatchClient {
            source_name,
            source_id,
            item_id,
            source,
        },
        Verb::Delete => RinnsalError::DeletionClient {
            source_name,
            source_id,
            item_id,
            source,
        },
        Verb::List => RinnsalError::ListingClient {
            source_name,
            source_id,
            source,
        },
    }
}

/// What a walked file without bytes is: a file the read failed on, which REQ-45
/// retries, or one the bytes keep out. A file that opens but yields no bytes is
/// empty. The read is bounded one byte past the cap and never above it, so the
/// probe only ever holds a byte.
fn seen_without_bytes(file: &WalkedFile) -> Seen {
    let mut probe = [0u8; 1];
    match std::fs::File::open(&file.path) {
        Ok(mut handle) => match std::io::Read::read(&mut handle, &mut probe) {
            Ok(_) => Seen::Excluded,
            Err(_) => Seen::Unreadable,
        },
        Err(_) => Seen::Unreadable,
    }
}

/// Whether no file is there at a stored id: only an id whose components are a
/// plain path is looked up, and only a regular file answers.
/// Whether an id has a `/`-separated prefix the walk saw, in this root's own
/// `present` map: an archive's member under its archive file (REQ-123).
fn has_walked_prefix(item_id: &str, present: &HashMap<String, Seen>) -> bool {
    item_id
        .split('/')
        .scan(String::new(), |prefix, component| {
            if !prefix.is_empty() {
                prefix.push('/');
            }
            prefix.push_str(component);
            Some(prefix.clone())
        })
        .take_while(|prefix| prefix != item_id)
        .any(|prefix| present.contains_key(&prefix))
}

fn file_is_gone(root: &Path, item_id: &str) -> bool {
    let Some(components) = components_of(item_id) else {
        return false;
    };
    match std::fs::metadata(path_below(root, &components)) {
        Ok(metadata) => !metadata.is_file(),
        Err(_) => true,
    }
}

/// Whether every component of a stored id passes the current rules: no dot name,
/// no blacklisted directory, no skip name, and a size this Rinnsal delivers. The
/// file's type needs its bytes, which the read decides. A member no walk sees,
/// such as an archive member under its archive (#95), is left to its ancestor.
fn is_under_rules(root: &Path, item_id: &str, rules: &WalkRules, config: &RinnsalConfig) -> bool {
    let Some(components) = components_of(item_id) else {
        return false;
    };
    let last = components.len() - 1;
    for (index, component) in components.iter().enumerate() {
        if is_dot_name(component)
            || (index == last && rules.skip_name(component))
            || (index != last && rules.blacklisted(component))
        {
            return false;
        }
    }
    match std::fs::metadata(path_below(root, &components)) {
        Ok(metadata) => {
            metadata.is_file() && metadata.len() > 0 && metadata.len() <= config.max_file_bytes
        }
        Err(_) => false,
    }
}

/// What one delivery did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Delivered {
    /// The file is new or changed, and its item was put.
    Item,
    /// The stored item's only missing part was its `content_hash`.
    HashPatched,
    /// The stored item is right as it is: the same version and hash.
    Unchanged,
    /// Docling did not convert the file: no item, and it is tried again while
    /// the pond has none (REQ-45).
    Unconverted,
    /// The bytes are no item: an image, or another type (REQ-44, REQ-46).
    Skipped,
}

/// The part a walked file's `size` and `modified` are compared as, before its
/// bytes are read (REQ-43, TC-126).
fn metadata_part(file: &WalkedFile) -> ListedPart {
    ListedPart {
        id: file.id.clone(),
        version: String::new(),
        content_hash: None,
        fields: metadata_fields(file),
    }
}

/// The part a walked file's bytes are stored as: its version is the SHA-256 of
/// its bytes and its `content_hash` is that same value (REQ-43, REQ-120).
fn bytes_part(file: &WalkedFile, bytes: &[u8]) -> ListedPart {
    let hash = sha256_hex(bytes);
    ListedPart {
        id: file.id.clone(),
        content_hash: Some(hash.clone()),
        version: hash,
        fields: Map::new(),
    }
}

/// The custom fields of one folder item: `size` and `modified` (REQ-43).
fn metadata_fields(file: &WalkedFile) -> Map<String, Value> {
    let mut fields = Map::new();
    fields.insert("size".to_string(), json!(file.size));
    fields.insert("modified".to_string(), json!(file.modified));
    fields
}

/// The locator of one walked file: the computer name, `://` and the walked path
/// below the root (REQ-43), as in `laptop://docs/report.pdf`.
fn locator(computer: &str, root_name: &str, components: &[String]) -> String {
    format!("{computer}://{root_name}/{}", components.join("/"))
}

/// The configured root name a stored source belongs to.
fn root_name(config: &RinnsalConfig, stored: &StoredSource) -> String {
    config
        .roots
        .iter()
        .find(|root| root.name == stored.root)
        .map(|root| root.name.clone())
        .unwrap_or_else(|| stored.root.clone())
}

/// Applies the walk's rules to one id, as the original fetch does (REQ-43).
/// The id must be a plain relative path. Every component is checked for a dot,
/// every directory component for the blacklist, and the last for the skip
/// names. The path must be a regular file, or a symlink to one whose target is
/// not `/` or a parent of home.
fn walk_one(
    root: &Root,
    components: &[String],
    path: &Path,
    rules: &WalkRules,
) -> Option<WalkedFile> {
    for (index, component) in components.iter().enumerate() {
        if is_dot_name(component) {
            return None;
        }
        if index + 1 == components.len() {
            if rules.skip_name(component) {
                return None;
            }
        } else if rules.blacklisted(component) {
            return None;
        }
    }
    let link_metadata = std::fs::symlink_metadata(path).ok()?;
    let metadata = std::fs::metadata(path).ok()?;
    if link_metadata.file_type().is_symlink() {
        let target = std::fs::canonicalize(path).ok()?;
        if is_root_or_parent_of_home(&target, &root.home) {
            return None;
        }
    }
    if !metadata.is_file() {
        return None;
    }
    Some(walked_file(
        &root.physical,
        path.to_path_buf(),
        components,
        &metadata,
    ))
}
