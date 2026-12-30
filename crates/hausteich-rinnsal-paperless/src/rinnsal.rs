//! Registration, sync and the pond comparison for the paperless-ngx Rinnsal.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use hausteich_client::content_hash::ContentHash;
use hausteich_client::{
    ClientError, ClientResponse, ItemPayload, ItemSummary, PinnedClient, ProposedSource,
    RegistrationState,
};
use hausteich_rinnsal::fetch::SourceTokenRejected as SharedTokenRejected;
use hausteich_rinnsal::pond::{self, Outcome, Verb};

use crate::client::{
    locator, tag_names, Archive, ArchiveDocument, ArchiveError, ArchiveFile, HttpArchive,
    DOCUMENT_TYPE_FIELD,
};
use crate::config::{ConfigError, RinnsalConfig};
use crate::document::{self, item_id};
pub use crate::fetch::fetch_failure as loop_failure;
use crate::state::{RinnsalState, StateError, StoredSource};
use crate::SOURCE_KIND;

/// Outcome of ensuring the Rinnsal is registered.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RegistrationDecision {
    Approved(RinnsalState),
    Denied,
}

/// Result of one sync pass over the archive.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct SyncReport {
    /// Number of documents in the archive's visible list on this pass.
    pub documents: usize,
    /// Number of items delivered to Hausteich in this pass.
    pub delivered: usize,
    /// Number of items removed from Hausteich in this pass.
    pub deleted: usize,
    /// Number of items already present with the same version, hash, names and locator.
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
    #[error(
        "approved registration returned {approved} sources for {proposed} proposed archive(s)"
    )]
    SourceCountMismatch { proposed: usize, approved: usize },
    #[error(
        "archive {paperless:?} has no approved source in {state_file}; remove the state file to register again"
    )]
    MissingSource {
        paperless: String,
        state_file: PathBuf,
    },
    #[error("could not read archive {paperless:?}: {source}")]
    Archive {
        paperless: String,
        #[source]
        source: ArchiveError,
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
    #[error("could not deliver item {item_id} to source {source_name:?} ({source_id}): {source}")]
    DeliveryClient {
        source_name: String,
        source_id: String,
        item_id: String,
        #[source]
        source: Box<ClientError>,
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
}

impl From<ClientError> for RinnsalError {
    fn from(source: ClientError) -> Self {
        Self::Client(Box::new(source))
    }
}

impl RinnsalError {
    /// The refusal with this source's name and id (REQ-47). Every answer from
    /// Hausteich with `401` or `403` on a source's token becomes this, so a
    /// revoked token reads as the source's refusal and not as a bare client
    /// error.
    fn refused(stored: &StoredSource, status: u16, body: String) -> Self {
        Self::SourceTokenRejected {
            source_name: stored.name.clone(),
            source_id: stored.id.clone(),
            status,
            body,
        }
    }

    /// The refusal a listing, a delivery or a deletion raised, with the shared
    /// crate's message: the one Hausteich's own fetch loop reports.
    fn token_rejection(&self) -> Option<String> {
        match self {
            Self::SourceTokenRejected {
                source_name,
                source_id,
                status,
                body,
            } => Some(format!(
                "source {source_name:?} ({source_id}) {}",
                SharedTokenRejected {
                    status: *status,
                    body: body.clone(),
                }
            )),
            _ => None,
        }
    }

    /// The refusal as the shared fetch loop reports it: the token refusal names
    /// its source, and the loop carries it back typed inside the client error.
    pub(crate) fn as_loop_failure(&self) -> ::std::io::Error {
        match self.token_rejection() {
            Some(message) => ::std::io::Error::other(message),
            None => ::std::io::Error::other(self.to_string()),
        }
    }
}

/// The pond listing: every page of a source's items, with the source's token.
/// Hausteich refuses a token it does not know, or one of another source, with
/// `401` or `403` at the first call of a sync.
async fn token_listing(
    client: &PinnedClient,
    source_id: &str,
    token: &str,
) -> Result<Vec<ItemSummary>, ClientError> {
    client.list_items_with_token(source_id, token).await
}

/// A configured paperless-ngx Rinnsal.
#[derive(Clone)]
pub struct Rinnsal {
    config: RinnsalConfig,
    client: PinnedClient,
    /// The archive this Rinnsal reads. The sync and the fetch task share it.
    archive: Arc<dyn Archive>,
}

impl Rinnsal {
    /// Validates the config and prepares the pinned Hausteich client and the
    /// archive reads.
    pub fn new(config: RinnsalConfig) -> Result<Self, RinnsalError> {
        config.validate()?;
        let archive = HttpArchive::new(&config.paperless.url, &config.paperless.token)
            .map_err(|source| ConfigError::Validation(source.to_string()))?;
        Self::with_archive(config, Arc::new(archive))
    }

    /// Validates the config and reads the archive through `archive`. A test
    /// stands an HTTP stand-in in for a live archive this way.
    pub fn with_archive(
        config: RinnsalConfig,
        archive: Arc<dyn Archive>,
    ) -> Result<Self, RinnsalError> {
        config.validate()?;
        let client = PinnedClient::new(&config.server_url, &config.fingerprint)?;
        Ok(Self {
            config,
            client,
            archive,
        })
    }

    /// The pinned Hausteich client this Rinnsal polls, delivers and answers
    /// with.
    pub(crate) fn client(&self) -> PinnedClient {
        self.client.clone()
    }

    pub fn config(&self) -> &RinnsalConfig {
        &self.config
    }

    /// Loads the approved source, or registers the archive and waits for the
    /// owner. One process proposes one source of kind `document`.
    pub async fn load_or_register(
        &self,
        poll_interval: Duration,
    ) -> Result<RegistrationDecision, RinnsalError> {
        if let Some(state) = RinnsalState::load(&self.config.state_file)? {
            return Ok(RegistrationDecision::Approved(state));
        }

        let proposed = [ProposedSource {
            name: self.config.rinnsal_name.clone(),
            kind: SOURCE_KIND.to_string(),
        }];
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
                if sources.len() != 1 {
                    return Err(RinnsalError::SourceCountMismatch {
                        proposed: 1,
                        approved: sources.len(),
                    });
                }
                let source = sources.into_iter().next().expect("one approved source");
                let state = RinnsalState {
                    rinnsal_name: self.config.rinnsal_name.clone(),
                    sources: vec![StoredSource {
                        paperless: self.config.rinnsal_name.clone(),
                        id: source.id,
                        name: source.name,
                        kind: source.kind,
                        token: source.token,
                    }],
                };
                state.save(&self.config.state_file)?;
                Ok(RegistrationDecision::Approved(state))
            }
        }
    }

    /// The stored source this process serves, or the error that names the state
    /// file it is missing from.
    pub(crate) fn stored_source<'a>(
        &self,
        state: &'a RinnsalState,
    ) -> Result<&'a StoredSource, RinnsalError> {
        state
            .source_for(&self.config.rinnsal_name)
            .ok_or_else(|| RinnsalError::MissingSource {
                paperless: self.config.rinnsal_name.clone(),
                state_file: self.config.state_file.clone(),
            })
    }

    /// Runs one sync over the archive, comparing it with the pond's item list.
    ///
    /// The pond listing comes first, with the source's token: a refused token
    /// ends the sync there, as the source's own refusal (REQ-47).
    pub async fn sync_once(&self, state: &RinnsalState) -> Result<SyncReport, RinnsalError> {
        let stored = self.stored_source(state)?.clone();
        let pond_items = self.pond_items(&stored).await?;
        let archive_documents = self.visible_documents().await?;

        let mut present: HashSet<String> = HashSet::new();
        let mut delivered = 0;
        let mut unchanged = 0;
        for listed in &archive_documents {
            let id = item_id(listed.id);
            present.insert(id.clone());

            // A document that left the visible list is deleted below, so a
            // second listing entry for the same id is delivered once: the last
            // one wins.
            if let Some(stored_item) = pond_items.get(&id) {
                if stored_item_is_current(stored_item, listed, &self.config.paperless.url) {
                    unchanged += 1;
                    continue;
                }
            }

            let Some(document) = self.archive_document(listed.id).await? else {
                // It left the visible list between the listing and the read:
                // the next sync sees the list without it and removes the item.
                continue;
            };
            let Some(file) = self.archive_original(document.id).await? else {
                // The uploaded file is gone; the item cannot carry its hash.
                continue;
            };
            // A PUT of the version the pond already stores changes nothing.
            // A correspondent, tag, storage path or document type can be
            // renamed or removed without `modified` changing, and so can the
            // locator when `paperless.url` changes. The item is removed and
            // the delivery below stores the current names and locator.
            if let Some(stored_item) = pond_items.get(&id) {
                let locator_matches = stored_item.locator.as_deref()
                    == Some(locator(&self.config.paperless.url, listed.id).as_str());
                if stored_item.version == listed.modified
                    && (!stored_names_match(stored_item, listed) || !locator_matches)
                {
                    self.delete_item(&stored, &id).await?;
                }
            }
            let payload = document::item(&self.config.paperless.url, &document, Some(&file));
            self.put_item(&stored, &id, &payload).await?;
            delivered += 1;
        }

        let mut deleted = 0;
        for id in disappeared_items(&pond_items, &present) {
            self.delete_item(&stored, &id).await?;
            deleted += 1;
        }

        Ok(SyncReport {
            documents: archive_documents.len(),
            delivered,
            deleted,
            unchanged,
        })
    }

    /// One document with its text, or `None` when it is not in the visible list.
    pub(crate) async fn archive_document(
        &self,
        id: u64,
    ) -> Result<Option<ArchiveDocument>, RinnsalError> {
        self.archive
            .document(id)
            .await
            .map_err(|source| RinnsalError::Archive {
                paperless: self.config.rinnsal_name.clone(),
                source,
            })
    }

    /// The uploaded file of one document, or `None` when the archive has none.
    pub(crate) async fn archive_original(
        &self,
        id: u64,
    ) -> Result<Option<ArchiveFile>, RinnsalError> {
        self.archive
            .original(id)
            .await
            .map_err(|source| RinnsalError::Archive {
                paperless: self.config.rinnsal_name.clone(),
                source,
            })
    }

    /// The archive's visible document list.
    async fn visible_documents(&self) -> Result<Vec<ArchiveDocument>, RinnsalError> {
        self.archive
            .documents()
            .await
            .map_err(|source| RinnsalError::Archive {
                paperless: self.config.rinnsal_name.clone(),
                source,
            })
    }

    /// Delivers one item to the pond and maps a rejection to the failure the
    /// sync reports. A refused token names the source.
    async fn put_item(
        &self,
        stored: &StoredSource,
        id: &str,
        payload: &ItemPayload,
    ) -> Result<(), RinnsalError> {
        let answer = self
            .client
            .put_item(&stored.id, id, &stored.token, payload)
            .await;
        delivery_failure(stored, id, answer)
    }

    /// Removes one item from the pond. Removing a parent takes its children, so
    /// a deleted document's items go with it.
    async fn delete_item(&self, stored: &StoredSource, id: &str) -> Result<(), RinnsalError> {
        let answer = self.client.delete_item(&stored.id, id, &stored.token).await;
        verb_result(stored, Verb::Delete, Some(id), answer)
    }

    /// Lists a source's items from the pond and returns them by id.
    ///
    /// The listing carries the source's token; Hausteich refuses a token it does
    /// not know, or one of another source, with `401` or `403`. That answer is
    /// the source's refusal and names it, never a bare listing error. The
    /// mapping lives in [`listing_failure`].
    async fn pond_items(
        &self,
        stored: &StoredSource,
    ) -> Result<BTreeMap<String, ItemSummary>, RinnsalError> {
        let pond_items = token_listing(&self.client, &stored.id, &stored.token)
            .await
            .map_err(|source| listing_failure(stored, source))?;
        Ok(pond_items
            .into_iter()
            .map(|item| (item.id.clone(), item))
            .collect())
    }
}

/// The failure one pond listing is reported as, with this source's name and id.
/// The status match is [`pond::classify`]. A `401` or `403` is the source's own
/// token refusal (REQ-47); any other rejected status and any transport error
/// are the listing errors.
fn listing_failure(stored: &StoredSource, source: ClientError) -> RinnsalError {
    match verb_result(stored, Verb::List, None, Err(source)) {
        Err(error) => error,
        // List 200 is the items, not an error status. The client does not
        // report that status as `UnexpectedStatus`.
        Ok(()) => unreachable!("list 200 is returned as items, not as an error status"),
    }
}

/// Deliver's pond answer, as this Rinnsal reports it.
fn delivery_failure(
    stored: &StoredSource,
    item_id: &str,
    answer: Result<ClientResponse, ClientError>,
) -> Result<(), RinnsalError> {
    verb_result(stored, Verb::Deliver, Some(item_id), answer)
}

/// One classified pond answer, as this Rinnsal reports it. Paperless has no patch.
fn verb_result(
    stored: &StoredSource,
    verb: Verb,
    item_id: Option<&str>,
    answer: Result<ClientResponse, ClientError>,
) -> Result<(), RinnsalError> {
    match pond::classify(verb, answer) {
        Ok(Outcome::Success) => Ok(()),
        Ok(Outcome::TokenRefused(refused)) => {
            Err(RinnsalError::refused(stored, refused.status, refused.body))
        }
        Ok(Outcome::Rejected { status, body }) => {
            Err(rejected(stored, verb, item_id, status, body))
        }
        Err(source) => Err(transport(stored, verb, item_id, source)),
    }
}

fn rejected(
    stored: &StoredSource,
    verb: Verb,
    item_id: Option<&str>,
    status: u16,
    body: String,
) -> RinnsalError {
    let name = stored.name.clone();
    let id = stored.id.clone();
    match verb {
        Verb::Deliver => RinnsalError::DeliveryRejected {
            source_name: name,
            source_id: id,
            item_id: item_id.expect("deliver names an item").to_string(),
            status,
            body,
        },
        Verb::Delete => RinnsalError::DeletionRejected {
            source_name: name,
            source_id: id,
            item_id: item_id.expect("delete names an item").to_string(),
            status,
            body,
        },
        Verb::List => RinnsalError::ListingRejected {
            source_name: name,
            source_id: id,
            status,
            body,
        },
        Verb::Patch => unreachable!("the paperless Rinnsal does not patch"),
    }
}

fn transport(
    stored: &StoredSource,
    verb: Verb,
    item_id: Option<&str>,
    source: ClientError,
) -> RinnsalError {
    let name = stored.name.clone();
    let id = stored.id.clone();
    let source = Box::new(source);
    match verb {
        Verb::Deliver => RinnsalError::DeliveryClient {
            source_name: name,
            source_id: id,
            item_id: item_id.expect("deliver names an item").to_string(),
            source,
        },
        Verb::Delete => RinnsalError::DeletionClient {
            source_name: name,
            source_id: id,
            item_id: item_id.expect("delete names an item").to_string(),
            source,
        },
        Verb::List => RinnsalError::ListingClient {
            source_name: name,
            source_id: id,
            source,
        },
        Verb::Patch => unreachable!("the paperless Rinnsal does not patch"),
    }
}

/// Whether the pond's item for one document still matches the archive's list
/// entry: the same version, the hash the archive's checksum already gives
/// when that checksum is usable (REQ-120), the author, tags, container and
/// document type [`document::item`] would store, and the locator for the
/// configured archive URL. A hash the archive cannot supply without the file
/// does not make the item stale here; the file is read only for a document
/// that needs delivering, so an unchanged one is recognised without it.
fn stored_item_is_current(item: &ItemSummary, listed: &ArchiveDocument, archive_url: &str) -> bool {
    if item.version != listed.modified {
        return false;
    }
    let checksum_matches = match listed
        .original_checksum
        .as_deref()
        .and_then(ContentHash::recognize)
    {
        Some(checksum) => {
            item.content_hash
                .as_deref()
                .and_then(ContentHash::recognize)
                == Some(checksum)
        }
        // A checksum the recognizer does not accept is not decided here. The
        // file, and the SHA-256 of its bytes, is read only when delivering.
        None => true,
    };
    checksum_matches
        && stored_names_match(item, listed)
        && item.locator.as_deref() == Some(locator(archive_url, listed.id).as_str())
}

/// Whether the stored author, tags, container and document type are the names
/// [`document::item`] would store from this list entry. The list already
/// carries those names.
fn stored_names_match(item: &ItemSummary, listed: &ArchiveDocument) -> bool {
    let author = listed
        .correspondent
        .as_ref()
        .and_then(ArchiveDocument::reference_name)
        .unwrap_or_default();
    let container = listed
        .storage_path
        .as_ref()
        .and_then(ArchiveDocument::reference_name)
        .unwrap_or_default();
    let document_type = listed
        .document_type
        .as_ref()
        .and_then(ArchiveDocument::reference_name);
    item.author.as_deref().unwrap_or("") == author
        && item.container.as_deref().unwrap_or("") == container
        && item.tags == tag_names(listed)
        && item
            .fields
            .get(DOCUMENT_TYPE_FIELD)
            .and_then(serde_json::Value::as_str)
            == document_type.as_deref()
}

/// The stored items no longer in the archive's visible list. The items of a
/// document that is still visible are untouched.
fn disappeared_items(
    pond: &BTreeMap<String, ItemSummary>,
    present: &HashSet<String>,
) -> Vec<String> {
    let doomed: Vec<String> = pond
        .keys()
        .filter(|id| !present.contains(*id))
        .cloned()
        .collect();
    // Removing an item already removes every descendant to any depth, so a
    // descendant of a doomed item is not deleted again.
    let parents: HashMap<&str, Option<&str>> = pond
        .iter()
        .map(|(id, item)| (id.as_str(), item.parent.as_deref()))
        .collect();
    let doomed_ids: HashSet<String> = doomed.iter().cloned().collect();
    doomed
        .into_iter()
        .filter(|id| {
            let mut current = id.as_str();
            for _ in 0..=pond.len() {
                match parents.get(current).copied().flatten() {
                    Some(parent) if doomed_ids.contains(parent) => return false,
                    Some(parent) => current = parent,
                    None => return true,
                }
            }
            true
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn source() -> StoredSource {
        StoredSource {
            paperless: "paperless".to_string(),
            id: "src_paperless".to_string(),
            name: "paperless".to_string(),
            kind: "document".to_string(),
            token: "tok_synthetic_never_printed".to_string(),
        }
    }

    // TC-47: the listing is the first call the sync makes; a `401` or a `403`
    // there is the source's own token refusal, and it names the source.
    #[test]
    fn a_refused_listing_names_the_source() {
        for status in [401u16, 403] {
            let error = listing_failure(
                &source(),
                ClientError::UnexpectedStatus {
                    status,
                    body: "{\"error\":\"nope\"}".to_string(),
                },
            );
            assert!(
                matches!(
                    &error,
                    RinnsalError::SourceTokenRejected {
                        source_name,
                        source_id,
                        status: rejected,
                        ..
                    } if source_name == "paperless" && source_id == "src_paperless" && *rejected == status
                ),
                "a {status} on the listing is the source's token refusal: {error:?}"
            );
            let message = error.to_string();
            assert!(
                message.starts_with("source \"paperless\" (src_paperless)"),
                "the message names the source: {message}"
            );
            assert!(message.contains("rejected its token"));
            assert!(!message.contains("tok_synthetic_never_printed"));
        }
    }

    // A refused token on deliver is the same source refusal as on the list.
    // Deliver's status arrives on the response; the list's arrives as
    // `UnexpectedStatus`. Both name this source.
    #[test]
    fn a_refused_token_on_list_and_deliver_names_the_source() {
        for status in [401u16, 403] {
            let body = "{\"error\":\"nope\"}".to_string();
            let delivered = delivery_failure(
                &source(),
                "doc-1",
                Ok(hausteich_client::ClientResponse {
                    status,
                    body: body.as_bytes().to_vec(),
                    content_type: None,
                    retry_after: None,
                }),
            )
            .expect_err("a refused delivery");
            assert_token_refusal(&delivered, status);
            let listed = listing_failure(
                &source(),
                ClientError::UnexpectedStatus {
                    status,
                    body: body.clone(),
                },
            );
            assert_token_refusal(&listed, status);
            let delivered_as_error = delivery_failure(
                &source(),
                "doc-1",
                Err(ClientError::UnexpectedStatus { status, body }),
            )
            .expect_err("a refused delivery reported as a client error");
            assert_token_refusal(&delivered_as_error, status);
        }
    }

    fn assert_token_refusal(error: &RinnsalError, status: u16) {
        assert!(
            matches!(
                error,
                RinnsalError::SourceTokenRejected {
                    source_name,
                    source_id,
                    status: rejected,
                    ..
                } if source_name == "paperless"
                    && source_id == "src_paperless"
                    && *rejected == status
            ),
            "a {status} is the source's token refusal: {error:?}"
        );
        let message = error.to_string();
        assert!(
            message.starts_with("source \"paperless\" (src_paperless)"),
            "the message names the source: {message}"
        );
        assert!(message.contains("rejected its token"));
        assert!(!message.contains("tok_synthetic_never_printed"));
    }

    #[test]
    fn a_rejected_delivery_names_the_source_and_the_item() {
        let error = delivery_failure(
            &source(),
            "doc-1",
            Ok(hausteich_client::ClientResponse {
                status: 422,
                body: b"no".to_vec(),
                content_type: None,
                retry_after: None,
            }),
        )
        .expect_err("422 rejects the delivery");
        assert!(
            matches!(
                &error,
                RinnsalError::DeliveryRejected {
                    source_name,
                    source_id,
                    item_id,
                    status: 422,
                    body,
                } if source_name == "paperless"
                    && source_id == "src_paperless"
                    && item_id == "doc-1"
                    && body == "no"
            ),
            "{error:?}"
        );
    }

    // TC-47: a listing that fails for any other reason stays a listing error;
    // only the token refusal claims the source's token was rejected.
    #[test]
    fn a_listing_failure_that_is_not_a_refusal_stays_a_listing_error() {
        let rejected = listing_failure(
            &source(),
            ClientError::UnexpectedStatus {
                status: 500,
                body: "busy".to_string(),
            },
        );
        assert!(matches!(
            rejected,
            RinnsalError::ListingRejected { status: 500, .. }
        ));
        let transport = listing_failure(
            &source(),
            ClientError::Io(std::io::Error::other("connection reset")),
        );
        assert!(matches!(transport, RinnsalError::ListingClient { .. }));
    }

    // TC-47: the refusal the shared fetch loop carries is the source's, too.
    #[test]
    fn the_fetch_loop_refusal_names_the_source() {
        let error = crate::fetch::fetch_failure(ClientError::Io(std::io::Error::other(
            RinnsalError::SourceTokenRejected {
                source_name: "paperless".to_string(),
                source_id: "src_paperless".to_string(),
                status: 403,
                body: "{\"error\":\"source token does not belong to this source\"}".to_string(),
            },
        )));
        assert!(matches!(
            error,
            RinnsalError::SourceTokenRejected { status: 403, .. }
        ));
    }
}
