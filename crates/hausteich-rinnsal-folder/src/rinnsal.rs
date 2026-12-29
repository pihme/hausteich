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
//! members land as its children rather than as loose files. Config-narrowing
//! deletion (#96) adds a record of the rules a sync ran under; until then a
//! narrowed rule already shows as an item the walk no longer sees, which the
//! reconcile at the end of [`Rinnsal::sync_root`] deletes.

use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use hausteich_client::{
    ClientError, FetchTask, ItemPayload, ItemSummary, PinnedClient, ProposedSource,
    RegistrationState,
};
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

    /// Runs one sync over all configured roots.
    pub async fn sync_once(&self, state: &RinnsalState) -> Result<SyncReport, RinnsalError> {
        let mut roots = Vec::with_capacity(self.roots.len());
        for root in self.roots.iter() {
            let stored = state.source_for_root(&root.config.name).ok_or_else(|| {
                RinnsalError::MissingSource {
                    root: root.config.name.clone(),
                    state_file: self.config.state_file.clone(),
                }
            })?;
            roots.push(self.sync_root(root, stored).await?);
        }
        Ok(SyncReport { roots })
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
            deleted: 0,
            unchanged: 0,
            skipped: 0,
        };
        let mut present: HashMap<String, ()> = HashMap::with_capacity(walked.len());

        for file in walked {
            present.insert(file.id.clone(), ());
            let stored_item = pond.get(&file.id);
            // The same size and modification time, and a stored hash to compare
            // against: the file is not read (REQ-43). A stored item without a
            // hash is patched with it, and that needs the bytes (REQ-120).
            if let Some(item) = stored_item {
                if same_metadata(item, &file) && item.content_hash.is_some() {
                    report.unchanged += 1;
                    continue;
                }
            }
            let Some(qualifying) = self.read_qualifying(&file, stored_item) else {
                // Not a file this Rinnsal delivers, empty, over the cap, or
                // unreadable: no item, and an item the pond holds for it is left
                // for the next sync to look at again (REQ-45).
                report.skipped += 1;
                continue;
            };
            let outcome = match qualifying {
                Qualifying::Loose(bytes) => {
                    self.deliver_file(stored, &file, &bytes, stored_item).await?
                }
                Qualifying::Archive(bytes, members) => {
                    self.deliver_archive(stored, &file, &bytes, &members, &pond)
                        .await?
                }
                Qualifying::Unchanged => Delivered::Unchanged,
            };
            match outcome {
                Delivered::Item => report.delivered += 1,
                Delivered::HashPatched => report.patched += 1,
                Delivered::Skipped => report.skipped += 1,
                Delivered::Unchanged => report.unchanged += 1,
            }
        }

        // Every stored item the walk did not see is gone: a file that moved or
        // was removed, a file a newly narrowed rule no longer lets through, and
        // an item a file no longer qualifies for (REQ-43, REQ-124). An archive
        // file's members are stored although no walked file has their id, so
        // every id below a walked file's id and `/` belongs to that file and
        // stays (REQ-123): deleting the archive item takes them with it
        // (REQ-23).
        let stored_ids: Vec<&String> = pond.keys().collect();
        let mut gone: Vec<&String> = stored_ids
            .into_iter()
            .filter(|item_id| {
                !present.contains_key(*item_id)
                    && !item_id
                        .split('/')
                        .scan(String::new(), |prefix, component| {
                            if !prefix.is_empty() {
                                prefix.push('/');
                            }
                            prefix.push_str(component);
                            Some(prefix.clone())
                        })
                        .take_while(|prefix| prefix != *item_id)
                        .any(|prefix| present.contains_key(&prefix))
            })
            .collect();
        gone.sort();
        // An item that was delivered or patched in this pass is not deleted:
        // its id is present, and a delivery replaces the stored item.
        for item_id in gone {
            self.delete_item(stored, item_id).await?;
            report.deleted += 1;
        }

        Ok(report)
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
    fn read_qualifying(
        &self,
        file: &WalkedFile,
        stored_item: Option<&ItemSummary>,
    ) -> Option<Qualifying> {
        if let Some(kind) = archive::kind_of_name(&file.title) {
            // A stored archive whose size and modification time are unchanged
            // is not read again (REQ-43); there is nothing for a hash patch to
            // do, because an archive item's bytes are the file itself.
            // An unchanged archive is not opened again, and its members are
            // left as they are.
            if let Some(item) = stored_item {
                if same_metadata(item, &file) {
                    return Some(Qualifying::Unchanged);
                }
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
        pond: &BTreeMap<String, ItemSummary>,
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
        for item_id in pond.keys().filter(|item_id| {
            item_id.starts_with(&prefix) && !listed.contains(item_id)
        }) {
            self.delete_item(stored, item_id).await?;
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
        stored_item: Option<&ItemSummary>,
    ) -> Result<Delivered, RinnsalError> {
        let hash = sha256_hex(bytes);
        let (format, text) = match classify(&file.title, bytes) {
            FileKind::Text(format) => (
                format.to_string(),
                String::from_utf8_lossy(bytes).into_owned(),
            ),
            FileKind::Document(media_type) => {
                // The same bytes keep the same version, so a stored document is
                // not sent to Docling again (REQ-43, REQ-45).
                match stored_item {
                    Some(item) if item.version == hash => {
                        if item.content_hash.is_some() {
                            return Ok(Delivered::Unchanged);
                        }
                        self.patch_hash(stored, &file.id, &hash).await?;
                        return Ok(Delivered::HashPatched);
                    }
                    _ => {}
                }
                let request = ConversionRequest {
                    kind: ConversionKind::Document,
                    name: &file.title,
                    media_type,
                    bytes,
                    budget_seconds: pagecount::budget_seconds(media_type, bytes),
                };
                let Some(converted) = self.converter.convert(request).await else {
                    // Docling did not convert it: no item, and the next sync
                    // tries again while the pond has none (REQ-45).
                    return Ok(Delivered::Skipped);
                };
                (converted.format, converted.text)
            }
            FileKind::Image | FileKind::Other => return Ok(Delivered::Skipped),
        };
        if let Some(item) = stored_item {
            if item.version == hash {
                // The bytes are stored and only the hash is missing: the item
                // already exists, so the hash arrives by patch (REQ-120).
                if item.content_hash.is_none() {
                    self.patch_hash(stored, &file.id, &hash).await?;
                    return Ok(Delivered::HashPatched);
                }
                return Ok(Delivered::Unchanged);
            }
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

    async fn patch_item(
        &self,
        stored: &StoredSource,
        item_id: &str,
        patch: &Value,
    ) -> Result<(), RinnsalError> {
        let response = self
            .client
            .patch_item(&stored.id, item_id, &stored.token, patch)
            .await
            .map_err(|source| RinnsalError::PatchClient {
                source_name: stored.name.clone(),
                source_id: stored.id.clone(),
                item_id: item_id.to_string(),
                source: Box::new(source),
            })?;
        match response.status {
            200 => Ok(()),
            401 | 403 => Err(RinnsalError::SourceTokenRejected {
                source_name: stored.name.clone(),
                source_id: stored.id.clone(),
                status: response.status,
                body: response.text(),
            }),
            status => Err(RinnsalError::PatchRejected {
                source_name: stored.name.clone(),
                source_id: stored.id.clone(),
                item_id: item_id.to_string(),
                status,
                body: response.text(),
            }),
        }
    }

    async fn delete_item(&self, stored: &StoredSource, item_id: &str) -> Result<(), RinnsalError> {
        let response = self
            .client
            .delete_item(&stored.id, item_id, &stored.token)
            .await
            .map_err(|source| RinnsalError::DeletionClient {
                source_name: stored.name.clone(),
                source_id: stored.id.clone(),
                item_id: item_id.to_string(),
                source: Box::new(source),
            })?;
        match response.status {
            204 => Ok(()),
            401 | 403 => Err(RinnsalError::SourceTokenRejected {
                source_name: stored.name.clone(),
                source_id: stored.id.clone(),
                status: response.status,
                body: response.text(),
            }),
            status => Err(RinnsalError::DeletionRejected {
                source_name: stored.name.clone(),
                source_id: stored.id.clone(),
                item_id: item_id.to_string(),
                status,
                body: response.text(),
            }),
        }
    }

    /// Lists a source's items from the pond and returns them by id. Every page
    /// carries the source's token, so a revoked token fails the sync here,
    /// naming the source, rather than reconciling against an empty page.
    ///
    /// A refused token is raised here first on every sync, so it names the
    /// source rather than surfacing as a bare client error.
    async fn pond_items(
        &self,
        stored: &StoredSource,
    ) -> Result<BTreeMap<String, ItemSummary>, RinnsalError> {
        let items = self
            .client
            .list_items_with_token(&stored.id, &stored.token)
            .await
            .map_err(|source| match source {
                ClientError::UnexpectedStatus { status, body } if matches!(status, 401 | 403) => {
                    RinnsalError::SourceTokenRejected {
                        source_name: stored.name.clone(),
                        source_id: stored.id.clone(),
                        status,
                        body,
                    }
                }
                ClientError::UnexpectedStatus { status, body } => RinnsalError::ListingRejected {
                    source_name: stored.name.clone(),
                    source_id: stored.id.clone(),
                    status,
                    body,
                },
                other => RinnsalError::ListingClient {
                    source_name: stored.name.clone(),
                    source_id: stored.id.clone(),
                    source: Box::new(other),
                },
            })?;
        Ok(items
            .into_iter()
            .map(|item| (item.id.clone(), item))
            .collect())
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

/// What one delivery did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Delivered {
    /// The file is new or changed, and its item was put.
    Item,
    /// The stored item's only missing part was its `content_hash`.
    HashPatched,
    /// The stored item is right as it is: the same version and hash.
    Unchanged,
    /// The file is not one this Rinnsal delivers: Docling did not convert it,
    /// or its type is no item.
    Skipped,
}

/// The stored `size` and `modified` a walked file is compared with.
fn same_metadata(item: &ItemSummary, file: &WalkedFile) -> bool {
    let size = item.fields.get("size").and_then(Value::as_u64);
    let modified = item.fields.get("modified").and_then(Value::as_i64);
    size == Some(file.size) && modified == Some(file.modified)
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
