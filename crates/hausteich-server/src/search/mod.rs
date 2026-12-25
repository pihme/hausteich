//! Hausteich's internal search-core boundary.
//!
//! Domain types live here. The RAGite adapter implements [`SearchCore`].
//! HTTP and intake types stay outside this module so the backend can be
//! replaced without changing the API.

use std::collections::HashMap;

use rusqlite::Connection;

mod ragite;

pub(crate) use ragite::RagiteSearchCore;

/// Opaque document id owned by the search core.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub(crate) struct CoreDocId(pub(crate) i64);

/// The embedding model recorded for a search table.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct ModelDescriptor {
    pub(crate) id: String,
    pub(crate) dimension: usize,
    pub(crate) cosine_cutoff: f64,
}

/// The indexed content of one item, before chunking and embedding.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct IndexDocument {
    pub(crate) source: String,
    pub(crate) format: String,
    pub(crate) title: Option<String>,
    pub(crate) text: String,
    pub(crate) replace_doc_id: Option<CoreDocId>,
}

/// One prepared chunk. `heading_path` is the final heading path with the item
/// title as the outermost entry when the item has a non-empty title.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct PreparedChunk {
    pub(crate) text: String,
    pub(crate) start: usize,
    pub(crate) end: usize,
    pub(crate) heading_path: Vec<String>,
    pub(crate) meta_json: Option<String>,
    pub(crate) embedding: Vec<f32>,
}

/// A document prepared outside the write transaction (chunking and embedding
/// done on the CPU), ready to be stored in the host transaction.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct PreparedDocument {
    pub(crate) source: String,
    pub(crate) format: String,
    pub(crate) text: String,
    pub(crate) replace_doc_id: Option<CoreDocId>,
    pub(crate) chunks: Vec<PreparedChunk>,
}

/// Filters over Hausteich-owned item fields. `None` means the filter is absent;
/// `Some(empty)` is an empty `IN` list and matches nothing.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct SearchFilters {
    pub(crate) sources: Option<Vec<String>>,
    pub(crate) kinds: Option<Vec<String>>,
    pub(crate) author: Option<Vec<String>>,
    pub(crate) after: Option<String>,
    pub(crate) before: Option<String>,
    pub(crate) container: Option<Vec<String>>,
}

/// A grouped search request.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct SearchRequest {
    pub(crate) query: String,
    pub(crate) filters: SearchFilters,
    pub(crate) limit: usize,
}

/// One matching chunk in a grouped hit.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Passage {
    pub(crate) chunk_id: i64,
    pub(crate) text: String,
    pub(crate) score: f64,
    pub(crate) start: usize,
    pub(crate) end: usize,
    pub(crate) heading_path: Vec<String>,
    pub(crate) meta_json: Option<String>,
}

/// One grouped document hit: best chunk score and up to three best passages.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct DocumentHit {
    pub(crate) doc_id: CoreDocId,
    pub(crate) score: f64,
    pub(crate) passages: Vec<Passage>,
}

/// Grouped search result, best hit first.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct SearchResults {
    pub(crate) hits: Vec<DocumentHit>,
}

/// Errors returned by the search core.
#[derive(Debug, thiserror::Error)]
pub enum SearchError {
    #[error("unsupported format: {0}")]
    UnsupportedFormat(String),
    #[error("invalid document: {0}")]
    InvalidDocument(String),
    #[error("invalid filter: {0}")]
    InvalidFilter(String),
    #[error("document not found")]
    DocumentNotFound,
    #[error("embedding error: {0}")]
    Embedding(String),
    #[error("RAGite error: {0}")]
    Ragite(String),
    #[error("SQLite error: {0}")]
    Sqlite(#[from] rusqlite::Error),
}

/// The replaceable search and index core.
///
/// Every database method takes a host-owned connection or transaction and
/// never opens a database or commits. Preparation is separate from storage so
/// CPU work happens outside the SQLite write transaction.
pub(crate) trait SearchCore: Send + Sync {
    fn model_descriptor(&self) -> ModelDescriptor;
    fn initialize(&self, conn: &Connection) -> Result<(), SearchError>;
    fn prepare(&self, document: &IndexDocument) -> Result<PreparedDocument, SearchError>;
    fn store(
        &self,
        conn: &Connection,
        document: &PreparedDocument,
    ) -> Result<CoreDocId, SearchError>;
    /// Deletes one document's indexed state.
    fn delete(&self, conn: &Connection, doc_id: CoreDocId) -> Result<(), SearchError>;
    /// Returns the current number of chunks per source without exposing the
    /// backend's tables to callers.
    fn chunk_counts(&self, conn: &Connection) -> Result<HashMap<String, u64>, SearchError>;
    /// Deletes every indexed document and chunk belonging to one source in the
    /// host transaction.
    fn delete_source(&self, conn: &Connection, source: &str) -> Result<(), SearchError>;
    fn search(
        &self,
        conn: &Connection,
        request: &SearchRequest,
    ) -> Result<SearchResults, SearchError>;
}
