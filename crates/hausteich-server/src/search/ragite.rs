//! RAGite adapter for Hausteich's search-core boundary.
//!
//! This is the only module that imports RAGite crates. RAGite receives the
//! host-owned `rusqlite` connection through `ragite::Connection::from_raw` and
//! never opens a database or commits/rolls back: every write and schema change
//! runs inside the caller's transaction. Chunking uses RAGite's built-in
//! cutters, title context is added centrally by `ragite::Context::prepare`,
//! and embeddings come from the built-in `potion-multilingual-128M` model in
//! `ragite-models`.

use std::collections::HashMap;
use std::ffi::c_void;

use rusqlite::{params, Connection};

use super::{
    CoreDocId, DocumentHit, IndexDocument, ModelDescriptor, Passage, PreparedChunk,
    PreparedDocument, SearchCore, SearchError, SearchFilters, SearchRequest, SearchResults,
};

const TABLE_NAME: &str = "hausteich";

/// The format a Docling document is delivered as.
const DOCLING_FORMAT: &str = "application/vnd.docling.document+json";

/// Hausteich's calibrated maximum cosine distance for `potion-multilingual-128M`.
///
/// RAGite's built-in descriptor leaves the cutoff at the model default `1.0`,
/// which keeps every vector in a small index: an unrelated synthetic token can
/// sit at cosine distance ~0.95. Synthetic acceptance calibration measured
/// same-language paraphrases and cross-language semantic translations at
/// <= ~0.50 cosine distance, while the old-only token query
/// `xylophonequartz` against `New title\nnewword only in the second version`
/// was 0.9485. A cutoff of `0.75` rejects unrelated vectors while retaining
/// genuine semantic hits. The technical id and dimension still come from
/// `ragite-models`; only this model-specific cutoff is calibrated here.
const CALIBRATED_COSINE_CUTOFF: f64 = 0.75;

pub(crate) struct RagiteSearchCore {
    descriptor: ragite::ModelDescriptor,
}

impl RagiteSearchCore {
    /// Builds the core from the built-in model descriptor in `ragite-models`,
    /// replacing only its cutoff with Hausteich's calibrated value.
    pub(crate) fn new() -> Result<Self, SearchError> {
        let Some(builtin) = ragite_models::default_model() else {
            return Err(SearchError::Embedding(
                "RAGite build has no built-in model; enable ragite-models feature potion-multilingual-128M"
                    .to_string(),
            ));
        };
        let descriptor = ragite::ModelDescriptor::new(
            builtin.id(),
            builtin.dimension(),
            CALIBRATED_COSINE_CUTOFF,
        );
        Ok(Self { descriptor })
    }

    fn host_connection(conn: &Connection) -> ragite::Connection {
        // SAFETY: `conn` is the host's open rusqlite connection and outlives
        // the borrowed RAGite connection value. RAGite never closes it.
        unsafe { ragite::Connection::from_raw(conn.handle().cast::<c_void>()) }
    }

    fn open_table(&self, conn: &Connection) -> Result<ragite::Table, SearchError> {
        let connection = Self::host_connection(conn);
        let table = ragite::open_table(&connection, TABLE_NAME).map_err(map_ragite_error)?;
        if table.descriptor() != &self.descriptor {
            return Err(SearchError::InvalidDocument(
                "search table model descriptor does not match this build".to_string(),
            ));
        }
        Ok(table)
    }

    fn embedder(&self) -> Result<&'static dyn ragite::Embedder, SearchError> {
        match ragite_models::embedder_for(self.descriptor.id()) {
            Some(Ok(embedder)) => Ok(embedder),
            Some(Err(err)) => Err(SearchError::Embedding(err.message().to_string())),
            None => Err(SearchError::Embedding(format!(
                "built-in RAGite model {} is not available",
                self.descriptor.id()
            ))),
        }
    }

    /// Registers sqlite-vec's `vec0` module on `connection`.
    ///
    /// At the pinned RAGite revision, `replace_document` and `delete_document`
    /// prepare statements against the `vec0` table before any code path calls
    /// the crate's private `vec::ensure`. That is harmless on the connection
    /// that created the table, but pooled host connections each need the module
    /// registered. `search_documents` is the public RAGite call that registers
    /// it; a limit of zero keeps this a registration-only query.
    fn ensure_vec0(
        &self,
        connection: &ragite::Connection,
        table: &ragite::Table,
    ) -> Result<(), SearchError> {
        let vector = vec![1.0_f32; self.descriptor.dimension()];
        let query_embedding = ragite::QueryEmbedding {
            model_id: self.descriptor.id().to_string(),
            vector,
        };
        let request = ragite::SearchRequest {
            query_text: None,
            query_embedding: Some(&query_embedding),
            limit: Some(0),
            candidate_filter: None,
        };
        ragite::search_documents(connection, table, &request).map_err(map_ragite_error)?;
        Ok(())
    }
}

impl SearchCore for RagiteSearchCore {
    fn model_descriptor(&self) -> ModelDescriptor {
        ModelDescriptor {
            id: self.descriptor.id().to_string(),
            dimension: self.descriptor.dimension(),
            cosine_cutoff: self.descriptor.cosine_cutoff(),
        }
    }

    fn initialize(&self, conn: &Connection) -> Result<(), SearchError> {
        let connection = Self::host_connection(conn);
        match ragite::open_table(&connection, TABLE_NAME) {
            Ok(table) => {
                if table.descriptor() != &self.descriptor {
                    return Err(SearchError::InvalidDocument(
                        "search table model descriptor does not match this build".to_string(),
                    ));
                }
            }
            Err(ragite::Error::TableMissing(_)) => {
                ragite::create_table(&connection, TABLE_NAME, &self.descriptor)
                    .map_err(map_ragite_error)?;
            }
            Err(err) => return Err(map_ragite_error(err)),
        }
        Ok(())
    }

    fn prepare(&self, document: &IndexDocument) -> Result<PreparedDocument, SearchError> {
        let format = document.format.trim().to_ascii_lowercase();
        let title = document
            .title
            .as_deref()
            .map(str::trim)
            .filter(|title| !title.is_empty())
            .map(str::to_string);
        // RAGite's Context is not Send/Sync at the pinned revision, so the
        // host-side format registry lives for this CPU preparation only. It
        // registers the four built-in cutters and adds the title context.
        let context = ragite::Context::new();
        let chunk_context = ragite::ChunkContext {
            title,
            source: document.source.clone(),
            format: format.clone(),
            text: document.text.clone(),
        };
        if format == DOCLING_FORMAT {
            warn_unknown_docling_schema(document);
        }
        let chunks = context.prepare(&chunk_context).map_err(map_ragite_error)?;
        let embedder = self.embedder()?;
        let mut prepared_chunks = Vec::with_capacity(chunks.len());
        for chunk in chunks {
            let embedding = embedder
                .embed(&chunk.embedding_text(), ragite::Role::Passage)
                .map_err(|err| SearchError::Embedding(err.message().to_string()))?;
            prepared_chunks.push(PreparedChunk {
                text: chunk.text,
                start: chunk.start,
                end: chunk.end,
                heading_path: chunk.heading_path,
                meta_json: chunk.meta_json,
                embedding,
            });
        }
        Ok(PreparedDocument {
            source: document.source.clone(),
            format,
            text: document.text.clone(),
            replace_doc_id: document.replace_doc_id,
            chunks: prepared_chunks,
        })
    }

    fn store(
        &self,
        conn: &Connection,
        document: &PreparedDocument,
    ) -> Result<CoreDocId, SearchError> {
        let connection = Self::host_connection(conn);
        let table = self.open_table(conn)?;
        if document.replace_doc_id.is_some() {
            self.ensure_vec0(&connection, &table)?;
        }
        let ragite_document = ragite::Document {
            source: &document.source,
            text: &document.text,
            format: &document.format,
        };
        let model_id = self.descriptor.id();
        let inputs: Vec<ragite::ChunkInput<'_>> = document
            .chunks
            .iter()
            .map(|chunk| ragite::ChunkInput {
                text: &chunk.text,
                start: chunk.start,
                end: chunk.end,
                heading_path: &chunk.heading_path,
                meta_json: chunk.meta_json.as_deref(),
                model_id,
                embedding: &chunk.embedding,
            })
            .collect();
        match document.replace_doc_id {
            Some(doc_id) => {
                ragite::replace_document(&connection, &table, doc_id.0, &ragite_document, &inputs)
                    .map_err(map_store_error)?;
                Ok(doc_id)
            }
            None => ragite::insert_document(&connection, &table, &ragite_document, &inputs)
                .map(CoreDocId)
                .map_err(map_ragite_error),
        }
    }

    fn delete(&self, conn: &Connection, doc_id: CoreDocId) -> Result<(), SearchError> {
        let connection = Self::host_connection(conn);
        let table = self.open_table(conn)?;
        self.ensure_vec0(&connection, &table)?;
        ragite::delete_document(&connection, &table, doc_id.0).map_err(map_ragite_error)
    }

    fn chunk_counts(&self, conn: &Connection) -> Result<HashMap<String, u64>, SearchError> {
        let table = self.open_table(conn)?;
        let sql = format!(
            "SELECT d.source, COUNT(c.chunk_id)
             FROM {} d
             LEFT JOIN {} c ON c.doc_id = d.doc_id
             GROUP BY d.source",
            table.documents_table(),
            table.chunk_rows_table()
        );
        let mut stmt = conn.prepare(&sql)?;
        let rows = stmt
            .query_map([], |row| {
                Ok((row.get::<_, String>(0)?, row.get::<_, i64>(1)? as u64))
            })?
            .collect::<Result<HashMap<_, _>, _>>()?;
        Ok(rows)
    }

    fn delete_source(&self, conn: &Connection, source: &str) -> Result<(), SearchError> {
        let connection = Self::host_connection(conn);
        let table = self.open_table(conn)?;
        let document_ids: Vec<i64> = {
            let sql = format!(
                "SELECT doc_id FROM {} WHERE source = ?1 ORDER BY doc_id",
                table.documents_table()
            );
            let mut stmt = conn.prepare(&sql)?;
            let rows = stmt
                .query_map(params![source], |row| row.get(0))?
                .collect::<Result<Vec<i64>, _>>()?;
            rows
        };
        if document_ids.is_empty() {
            return Ok(());
        }
        self.ensure_vec0(&connection, &table)?;
        for doc_id in document_ids {
            ragite::delete_document(&connection, &table, doc_id).map_err(map_ragite_error)?;
        }
        Ok(())
    }

    fn search(
        &self,
        conn: &Connection,
        request: &SearchRequest,
    ) -> Result<SearchResults, SearchError> {
        let candidate = build_candidate_query(&request.filters)?;
        if request.limit == 0 || request.query.is_empty() {
            return Ok(SearchResults { hits: Vec::new() });
        }
        let embedder = self.embedder()?;
        let vector = embedder
            .embed(&request.query, ragite::Role::Query)
            .map_err(|err| SearchError::Embedding(err.message().to_string()))?;
        let query_embedding = ragite::QueryEmbedding {
            model_id: self.descriptor.id().to_string(),
            vector,
        };
        let params: Vec<ragite::SqlParam<'_>> = candidate
            .params
            .iter()
            .map(|value| ragite::SqlParam::Text(value.as_str()))
            .collect();
        let filter = ragite::CandidateFilter::query(&candidate.sql, &params);
        let ragite_request = ragite::SearchRequest {
            query_text: Some(&request.query),
            query_embedding: Some(&query_embedding),
            limit: Some(request.limit),
            candidate_filter: Some(&filter),
        };
        let connection = Self::host_connection(conn);
        let table = self.open_table(conn)?;
        let hits = ragite::search_documents(&connection, &table, &ragite_request)
            .map_err(map_ragite_error)?;
        let hits = hits
            .into_iter()
            .map(|hit| DocumentHit {
                doc_id: CoreDocId(hit.doc_id),
                score: hit.score,
                passages: hit
                    .passages
                    .into_iter()
                    .map(|passage| Passage {
                        chunk_id: passage.chunk_id,
                        text: passage.chunk,
                        score: passage.score,
                        start: passage.start.max(0) as usize,
                        end: passage.end.max(0) as usize,
                        heading_path: serde_json::from_str(&passage.heading_path)
                            .unwrap_or_default(),
                        meta_json: passage.meta_json,
                    })
                    .collect(),
            })
            .collect();
        Ok(SearchResults { hits })
    }
}

struct CandidateQuery {
    sql: String,
    params: Vec<String>,
}

fn build_candidate_query(filters: &SearchFilters) -> Result<CandidateQuery, SearchError> {
    let mut clauses = vec!["i.doc_id IS NOT NULL".to_string()];
    let mut params = Vec::new();

    if let Some(sources) = &filters.sources {
        if sources.is_empty() {
            clauses.push("0".to_string());
        } else {
            let placeholders = vec!["?"; sources.len()].join(", ");
            clauses.push(format!(
                "(i.source_id IN ({placeholders}) OR s.name IN ({placeholders}))"
            ));
            for source in sources {
                params.push(source.clone());
            }
            for source in sources {
                params.push(source.clone());
            }
        }
    }
    if let Some(kinds) = &filters.kinds {
        if kinds.is_empty() {
            clauses.push("0".to_string());
        } else {
            clauses.push(format!("s.kind IN ({})", vec!["?"; kinds.len()].join(", ")));
            params.extend(kinds.iter().cloned());
        }
    }
    if let Some(authors) = &filters.author {
        if authors.is_empty() {
            clauses.push("0".to_string());
        } else {
            clauses.push(format!(
                "i.author IN ({})",
                vec!["?"; authors.len()].join(", ")
            ));
            params.extend(authors.iter().cloned());
        }
    }
    if let Some(containers) = &filters.container {
        if containers.is_empty() {
            clauses.push("0".to_string());
        } else {
            clauses.push(format!(
                "i.container IN ({})",
                vec!["?"; containers.len()].join(", ")
            ));
            params.extend(containers.iter().cloned());
        }
    }
    if let Some(after) = &filters.after {
        let key = crate::date::normalize_iso8601_utc(after).ok_or_else(|| {
            SearchError::InvalidFilter(format!("invalid ISO-8601 UTC after date {after:?}"))
        })?;
        clauses.push("i.date_key IS NOT NULL AND i.date_key >= ?".to_string());
        params.push(key);
    }
    if let Some(before) = &filters.before {
        let key = crate::date::normalize_iso8601_utc(before).ok_or_else(|| {
            SearchError::InvalidFilter(format!("invalid ISO-8601 UTC before date {before:?}"))
        })?;
        clauses.push("i.date_key IS NOT NULL AND i.date_key < ?".to_string());
        params.push(key);
    }

    let sql = format!(
        "SELECT i.doc_id FROM items i JOIN sources s ON s.id = i.source_id
         WHERE {} ORDER BY i.doc_id",
        clauses.join(" AND ")
    );
    Ok(CandidateQuery { sql, params })
}

fn map_store_error(err: ragite::Error) -> SearchError {
    if let ragite::Error::Sql(message) = &err {
        if message.starts_with("document ") && message.ends_with(" does not exist") {
            return SearchError::DocumentNotFound;
        }
    }
    map_ragite_error(err)
}

fn map_ragite_error(err: ragite::Error) -> SearchError {
    match err {
        ragite::Error::UnsupportedFormat(format) => SearchError::UnsupportedFormat(format),
        ragite::Error::Chunking(message) => {
            SearchError::InvalidDocument(format!("chunking failed: {message}"))
        }
        ragite::Error::Embedding(message) => SearchError::Embedding(message),
        other => SearchError::Ragite(other.to_string()),
    }
}

/// The schema-version warnings a stored Docling document raises for this build
/// (REQ-50). RAGite cuts Docling documents and knows the schema versions it
/// reads, so it reads the `version` the document carries and reports an unknown
/// one as a warning. The document is still cut and stored, and its own JSON
/// keeps the version, so Hausteich records nothing extra. A text that is not a
/// Docling document yields no warning here: the cutter reports that error.
fn docling_schema_warnings(text: &str) -> Vec<String> {
    ragite::read_docling(text)
        .map(|document| document.warnings)
        .unwrap_or_default()
}

/// Logs one line per delivered Docling document whose schema version this build
/// does not know. Called from the place that cuts the document, so an item is
/// warned about once, when it is indexed, and never blocks the delivery.
fn warn_unknown_docling_schema(document: &IndexDocument) {
    for warning in docling_schema_warnings(&document.text) {
        eprintln!(
            "hausteich: Docling document {:?} from source {}: {warning}",
            document.title.as_deref().unwrap_or_default(),
            document.source
        );
    }
}

#[cfg(test)]
mod tests {
    use super::{docling_schema_warnings, RagiteSearchCore, DOCLING_FORMAT};
    use crate::search::{IndexDocument, SearchCore, SearchError, SearchFilters, SearchRequest};
    use rusqlite::{params, Connection};
    use serde_json::json;

    fn test_conn() -> Connection {
        let conn = Connection::open_in_memory().expect("in-memory database");
        conn.execute_batch(
            "PRAGMA foreign_keys = ON;
             CREATE TABLE sources (
                id TEXT PRIMARY KEY,
                name TEXT NOT NULL,
                kind TEXT NOT NULL
             );
             CREATE TABLE items (
                source_id TEXT NOT NULL,
                external_id TEXT NOT NULL,
                version TEXT NOT NULL,
                format TEXT NOT NULL,
                text TEXT NOT NULL,
                title TEXT,
                author TEXT,
                date TEXT,
                date_key TEXT,
                container TEXT,
                tags_json TEXT NOT NULL,
                privacy TEXT NOT NULL,
                role TEXT,
                parent TEXT,
                locator TEXT,
                fields_json TEXT NOT NULL,
                doc_id INTEGER UNIQUE,
                updated_at INTEGER NOT NULL,
                PRIMARY KEY (source_id, external_id)
             );
             INSERT INTO sources (id, name, kind) VALUES ('src', 'Test source', 'mail');",
        )
        .expect("host schema");
        conn
    }

    fn insert_host_item(conn: &Connection, doc_id: crate::search::CoreDocId) {
        conn.execute(
            "INSERT INTO items (
                source_id, external_id, version, format, text, title, author, date,
                date_key, container, tags_json, privacy, role, parent, locator,
                fields_json, doc_id, updated_at
             ) VALUES (
                'src', ?1, 'v1', 'text/plain', '', '', NULL, NULL, NULL, NULL, '[]',
                'default', NULL, NULL, NULL, '{}', ?2, 0
             )",
            params![format!("item-{}", doc_id.0), doc_id.0],
        )
        .expect("insert host item");
    }

    fn index_document(format: &str, title: Option<&str>, text: &str) -> IndexDocument {
        IndexDocument {
            source: "src".to_string(),
            format: format.to_string(),
            title: title.map(str::to_string),
            text: text.to_string(),
            replace_doc_id: None,
        }
    }

    fn search_request(query: &str) -> SearchRequest {
        SearchRequest {
            query: query.to_string(),
            filters: SearchFilters::default(),
            limit: 10,
        }
    }

    fn docling_fixture() -> String {
        docling_fixture_with_version("1.7.0")
    }

    fn docling_fixture_with_version(version: &str) -> String {
        json!({
            "schema_name": "DoclingDocument",
            "version": version,
            "name": "fixture",
            "body": {
                "self_ref": "#/body",
                "children": [
                    {"$ref": "#/texts/0"},
                    {"$ref": "#/texts/1"},
                    {"$ref": "#/texts/2"}
                ]
            },
            "texts": [
                {"self_ref": "#/texts/0", "label": "title", "text": "Document Title"},
                {"self_ref": "#/texts/1", "label": "section_header", "level": 1, "text": "Section"},
                {"self_ref": "#/texts/2", "label": "paragraph", "text": "Body doclingword text."}
            ],
            "pictures": []
        })
        .to_string()
    }

    // TC-59: the adapter uses RAGite's built-in cutters for all four accepted
    // formats, preserving their chunk text, offsets, heading paths and metadata.
    #[test]
    fn tc_59_uses_ragite_builtin_cutters_for_all_formats() {
        let core = RagiteSearchCore::new().expect("RAGite core");
        let docling = docling_fixture();
        let cases = [
            (
                "text/plain",
                "First paragraph plainalpha.\n\nSecond paragraph plainbeta.",
            ),
            (
                "text/markdown",
                "# Heading One\n\nMarkdown body markdownalpha.\n\n## Sub\n\nMore text.",
            ),
            (
                "text/html",
                "<html><body><h1>HTML Heading</h1><p>HTML body htmlalpha.</p></body></html>",
            ),
            ("application/vnd.docling.document+json", docling.as_str()),
        ];
        for (format, text) in cases {
            let prepared = core
                .prepare(&index_document(format, None, text))
                .unwrap_or_else(|err| panic!("prepare {format}: {err}"));
            let expected = match format {
                "text/plain" => ragite::chunk_plain(text),
                "text/markdown" => ragite::chunk_markdown(text),
                "text/html" => ragite::chunk_html(text),
                "application/vnd.docling.document+json" => ragite::chunk_docling(text)
                    .expect("built-in docling cutter accepts the fixture"),
                _ => unreachable!(),
            };
            assert_eq!(prepared.chunks.len(), expected.len(), "{format}");
            for (actual, expected) in prepared.chunks.iter().zip(expected) {
                assert_eq!(actual.text, expected.text, "{format}");
                assert_eq!(actual.start, expected.start, "{format}");
                assert_eq!(actual.end, expected.end, "{format}");
                assert_eq!(actual.heading_path, expected.heading_path, "{format}");
                assert_eq!(actual.meta_json, expected.meta_json, "{format}");
                assert_eq!(actual.embedding.len(), 256, "{format}");
            }
        }

        // Format matching is case-insensitive and canonicalized lowercase.
        let upper = core
            .prepare(&index_document("TEXT/PLAIN", None, "Upper format body."))
            .expect("uppercase format is accepted");
        assert_eq!(upper.format, "text/plain");
        assert_eq!(upper.chunks[0].text, "Upper format body.");

        for bad in ["application/pdf", "text/plain; charset=utf-8", ""] {
            assert!(
                matches!(
                    core.prepare(&index_document(bad, None, "body")),
                    Err(SearchError::UnsupportedFormat(_))
                ),
                "{bad:?} must be rejected"
            );
        }
        assert!(matches!(
            core.prepare(&index_document(
                "application/vnd.docling.document+json",
                None,
                "not a Docling document"
            )),
            Err(SearchError::InvalidDocument(_))
        ));
    }

    // TC-50: the search core accepts any DoclingDocument and warns when its
    // schema version is one this build does not know. The document still goes
    // through: the warning never fails the delivery.
    #[test]
    fn tc_50_an_unknown_docling_schema_version_warns_and_still_indexes() {
        let known = docling_fixture_with_version("1.13.0");
        assert!(
            docling_schema_warnings(&known).is_empty(),
            "the newest schema this build reads raises no warning"
        );
        assert!(docling_schema_warnings(&docling_fixture()).is_empty());

        let unknown = docling_fixture_with_version("2.0.0");
        let warnings = docling_schema_warnings(&unknown);
        assert_eq!(warnings.len(), 1, "one warning per document: {warnings:?}");
        assert!(
            warnings[0].contains("unknown Docling schema version 2.0.0"),
            "the warning names the version: {warnings:?}"
        );

        let core = RagiteSearchCore::new().expect("RAGite core");
        let prepared = core
            .prepare(&index_document(DOCLING_FORMAT, Some("Fixture"), &unknown))
            .expect("an unknown schema version is not a failure");
        assert_eq!(prepared.chunks.len(), 3, "the document is still cut");

        // A text that is not a Docling document raises no version warning; the
        // cutter reports the error.
        assert!(docling_schema_warnings("not a Docling document").is_empty());
        assert!(matches!(
            core.prepare(&index_document(
                DOCLING_FORMAT,
                None,
                "not a Docling document"
            )),
            Err(SearchError::InvalidDocument(_))
        ));
    }

    // TC-60: the item title is the outermost heading-path entry of every chunk,
    // indexed and embedded with the chunk, but not part of stored/returned chunk
    // text or offsets. Missing or empty titles add no entry; a Docling title sits
    // above the document heading path.
    #[test]
    fn tc_60_title_context_heading_path_and_offsets() {
        let core = RagiteSearchCore::new().expect("RAGite core");
        let conn = test_conn();
        core.initialize(&conn).expect("initialize schema");

        let text = "Body only here.";
        let prepared = core
            .prepare(&index_document(
                "text/plain",
                Some("  Project Phoenix  "),
                text,
            ))
            .expect("prepare document");
        assert_eq!(prepared.chunks.len(), 1);
        let chunk = &prepared.chunks[0];
        assert_eq!(chunk.text, text);
        assert_eq!(chunk.start, 0);
        assert_eq!(chunk.end, text.chars().count());
        assert_eq!(chunk.heading_path, vec!["Project Phoenix".to_string()]);
        let embedder = ragite_models::embedder_for(core.descriptor.id())
            .expect("built-in model")
            .expect("built-in model loads");
        let embedding_text = ragite::embedding_text(&chunk.heading_path, &chunk.text);
        assert_eq!(embedding_text, "Project Phoenix\nBody only here.");
        assert_eq!(
            chunk.embedding,
            embedder
                .embed(&embedding_text, ragite::Role::Passage)
                .expect("embed")
        );

        let doc_id = core.store(&conn, &prepared).expect("store document");
        insert_host_item(&conn, doc_id);
        let (stored_text, heading_json, stored_start, stored_end, stored_meta): (
            String,
            String,
            i64,
            i64,
            Option<String>,
        ) = conn
            .query_row(
                "SELECT text, heading_path, start, end, meta_json
                 FROM hausteich_chunk_rows WHERE doc_id = ?1",
                params![doc_id.0],
                |row| {
                    Ok((
                        row.get(0)?,
                        row.get(1)?,
                        row.get(2)?,
                        row.get(3)?,
                        row.get(4)?,
                    ))
                },
            )
            .expect("stored chunk row");
        assert_eq!(stored_text, text);
        assert_eq!(
            serde_json::from_str::<Vec<String>>(&heading_json).unwrap(),
            vec!["Project Phoenix".to_string()]
        );
        assert_eq!(stored_start, 0);
        assert_eq!(stored_end, text.chars().count() as i64);
        assert_eq!(stored_meta, None);

        let result = core
            .search(&conn, &search_request("phoenix"))
            .expect("search by title word");
        assert_eq!(result.hits.len(), 1);
        let passage = &result.hits[0].passages[0];
        assert_eq!(passage.text, text);
        assert_eq!(passage.start, 0);
        assert_eq!(passage.end, text.chars().count());
        assert_eq!(passage.heading_path, vec!["Project Phoenix".to_string()]);

        // Missing, empty and whitespace-only titles add no heading-path entry.
        for title in [None, Some(""), Some("   ")] {
            let plain = core
                .prepare(&index_document("text/plain", title, "Other body"))
                .expect("prepare document");
            assert!(plain.chunks[0].heading_path.is_empty());
            let other_id = core.store(&conn, &plain).expect("store document");
            insert_host_item(&conn, other_id);
            let heading_json: String = conn
                .query_row(
                    "SELECT heading_path FROM hausteich_chunk_rows
                     WHERE doc_id = ?1 ORDER BY chunk_id LIMIT 1",
                    params![other_id.0],
                    |row| row.get(0),
                )
                .expect("stored heading path");
            assert_eq!(heading_json, "[]");
        }

        // A Docling document's own heading path sits below the item title.
        let docling = core
            .prepare(&index_document(
                "application/vnd.docling.document+json",
                Some("Mail Subject"),
                &docling_fixture(),
            ))
            .expect("prepare Docling document");
        let body = docling
            .chunks
            .iter()
            .find(|chunk| chunk.text.contains("doclingword"))
            .expect("Docling body chunk");
        assert_eq!(
            body.heading_path,
            vec![
                "Mail Subject".to_string(),
                "Document Title".to_string(),
                "Section".to_string()
            ]
        );
        assert_eq!(body.text, "Body doclingword text.");
        assert!(!body.text.contains("Document Title"));
        assert!(body.meta_json.is_some());
    }

    // TC-61: the table descriptor and metadata come from the built-in
    // potion-multilingual-128M model in ragite-models, and stored embeddings are
    // real 256-dimensional model outputs in RAGite's vector table.
    #[test]
    fn tc_61_builtin_model_descriptor_and_ragite_meta() {
        let core = RagiteSearchCore::new().expect("RAGite core");
        let descriptor = core.model_descriptor();
        let builtin = ragite_models::default_model().expect("built-in model");
        assert_eq!(descriptor.id, builtin.id());
        assert_eq!(descriptor.dimension, builtin.dimension());
        assert_eq!(
            descriptor.id,
            ragite_models::potion_multilingual_128m::TECHNICAL_ID
        );
        assert_eq!(descriptor.dimension, 256);
        assert_eq!(descriptor.cosine_cutoff, super::CALIBRATED_COSINE_CUTOFF);
        assert_eq!(descriptor.cosine_cutoff, 0.75);
        assert_ne!(descriptor.cosine_cutoff, builtin.cosine_cutoff());

        let conn = test_conn();
        core.initialize(&conn).expect("initialize schema");
        let (model_id, dimension, cutoff): (String, i64, f64) = conn
            .query_row(
                "SELECT model_id, dimension, cosine_cutoff FROM hausteich_meta",
                [],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
            )
            .expect("RAGite table meta row");
        assert_eq!(model_id, builtin.id());
        assert_eq!(dimension, 256);
        assert_eq!(cutoff, super::CALIBRATED_COSINE_CUTOFF);
        assert_eq!(cutoff, 0.75);

        let mut stmt = conn
            .prepare("SELECT name FROM sqlite_master WHERE type = 'table'")
            .expect("tables");
        let tables: Vec<String> = stmt
            .query_map([], |row| row.get(0))
            .expect("query tables")
            .collect::<Result<Vec<_>, _>>()
            .expect("table names");
        for expected in [
            "hausteich_documents",
            "hausteich_chunk_rows",
            "hausteich_meta",
            "hausteich_vec",
            "hausteich_fts",
        ] {
            assert!(
                tables.iter().any(|name| name == expected),
                "missing RAGite table {expected}: {tables:?}"
            );
        }

        let prepared = core
            .prepare(&index_document(
                "text/plain",
                Some("Boiler"),
                "Heat pump maintenance",
            ))
            .expect("prepare document");
        let chunk = &prepared.chunks[0];
        let embedder = ragite_models::embedder_for(builtin.id())
            .expect("built-in model id")
            .expect("built-in model loads");
        let expected = embedder
            .embed(
                &ragite::embedding_text(&chunk.heading_path, &chunk.text),
                ragite::Role::Passage,
            )
            .expect("embed");
        assert_eq!(chunk.embedding, expected);
        assert!(chunk.embedding.iter().any(|value| *value != 0.0));

        let doc_id = core.store(&conn, &prepared).expect("store document");
        insert_host_item(&conn, doc_id);
        let blob_len: i64 = conn
            .query_row(
                "SELECT length(embedding) FROM hausteich_vec
                 WHERE rowid = (SELECT chunk_id FROM hausteich_chunk_rows
                                WHERE doc_id = ?1 LIMIT 1)",
                params![doc_id.0],
                |row| row.get(0),
            )
            .expect("vector length");
        assert_eq!(blob_len, 256 * 4);

        // Reinitializing an existing table with the same build is accepted.
        core.initialize(&conn).expect("reinitialize existing table");
    }

    // TC-63: RAGite uses the host connection and transaction and never opens,
    // commits or rolls back; rollback leaves the previous state.
    #[test]
    fn tc_63_search_core_uses_host_transaction_and_never_commits() {
        let core = RagiteSearchCore::new().expect("RAGite core");
        let conn = test_conn();

        {
            let tx = conn.unchecked_transaction().expect("begin transaction");
            core.initialize(&tx).expect("initialize in rollback tx");
            // Dropping the transaction rolls it back.
        }
        let meta_tables: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM sqlite_master WHERE name = 'hausteich_meta'",
                [],
                |row| row.get(0),
            )
            .expect("count meta tables");
        assert_eq!(meta_tables, 0, "initialize must not commit the host tx");

        {
            let tx = conn.unchecked_transaction().expect("begin transaction");
            core.initialize(&tx).expect("initialize in tx");
            tx.commit().expect("commit host tx");
        }

        let document = index_document("text/plain", None, "transactional body");
        let prepared = core.prepare(&document).expect("prepare");

        {
            let tx = conn.unchecked_transaction().expect("begin transaction");
            let doc_id = core.store(&tx, &prepared).expect("store in rollback tx");
            insert_host_item(&tx, doc_id);
            // Dropping the transaction rolls it back.
        }
        let count: i64 = conn
            .query_row("SELECT COUNT(*) FROM hausteich_documents", [], |row| {
                row.get(0)
            })
            .expect("count documents");
        assert_eq!(count, 0, "store must not commit the host transaction");
        assert!(core
            .search(&conn, &search_request("transactional"))
            .expect("search")
            .hits
            .is_empty());

        let doc_id = {
            let tx = conn.unchecked_transaction().expect("begin transaction");
            let doc_id = core.store(&tx, &prepared).expect("store in tx");
            insert_host_item(&tx, doc_id);
            tx.commit().expect("commit host tx");
            doc_id
        };
        assert_eq!(
            core.search(&conn, &search_request("transactional"))
                .expect("search")
                .hits
                .len(),
            1
        );

        {
            let tx = conn.unchecked_transaction().expect("begin transaction");
            core.delete(&tx, doc_id).expect("delete in rollback tx");
        }
        assert_eq!(
            core.search(&conn, &search_request("transactional"))
                .expect("search")
                .hits
                .len(),
            1
        );

        {
            let tx = conn.unchecked_transaction().expect("begin transaction");
            core.delete(&tx, doc_id).expect("delete in tx");
            tx.commit().expect("commit host tx");
        }
        assert!(core
            .search(&conn, &search_request("transactional"))
            .expect("search")
            .hits
            .is_empty());
    }

    // TC-12, TC-17, TC-63, TC-92: replacing a document through the core
    // boundary keeps its doc id, replaces all chunks atomically, and rollback
    // leaves the previous chunks searchable.
    #[test]
    fn tc_12_tc_17_tc_63_tc_92_search_core_replaces_chunks_with_stable_doc_id() {
        let core = RagiteSearchCore::new().expect("RAGite core");
        let conn = test_conn();
        core.initialize(&conn).expect("initialize schema");

        let old_doc = core
            .prepare(&IndexDocument {
                source: "src".to_string(),
                format: "text/plain".to_string(),
                title: Some("Old title".to_string()),
                text: "oldcoreword in the first version".to_string(),
                replace_doc_id: None,
            })
            .expect("prepare old");
        let doc_id = core.store(&conn, &old_doc).expect("store old");
        insert_host_item(&conn, doc_id);
        let hits = core
            .search(&conn, &search_request("oldcoreword"))
            .expect("search old")
            .hits;
        assert_eq!(hits.len(), 1);
        assert!(hits[0]
            .passages
            .iter()
            .any(|passage| passage.text.contains("oldcoreword")));

        let new_doc = core
            .prepare(&IndexDocument {
                source: "src".to_string(),
                format: "text/plain".to_string(),
                title: Some("New title".to_string()),
                text: "newcoreword in the second version".to_string(),
                replace_doc_id: Some(doc_id),
            })
            .expect("prepare new");
        {
            let tx = conn.unchecked_transaction().expect("begin tx");
            let replaced = core.store(&tx, &new_doc).expect("replace in tx");
            assert_eq!(replaced, doc_id);
            // Dropping the transaction rolls the replacement back.
        }
        let hits = core
            .search(&conn, &search_request("oldcoreword"))
            .expect("search old after rollback")
            .hits;
        assert!(hits
            .iter()
            .flat_map(|hit| &hit.passages)
            .any(|passage| passage.text.contains("oldcoreword")));
        assert!(!core
            .search(&conn, &search_request("newcoreword"))
            .expect("search new after rollback")
            .hits
            .iter()
            .flat_map(|hit| &hit.passages)
            .any(|passage| passage.text.contains("newcoreword")));

        {
            let tx = conn.unchecked_transaction().expect("begin tx");
            let replaced = core.store(&tx, &new_doc).expect("replace in tx");
            assert_eq!(replaced, doc_id);
            tx.commit().expect("commit replacement");
        }
        assert!(!core
            .search(&conn, &search_request("oldcoreword"))
            .expect("search old after replace")
            .hits
            .iter()
            .flat_map(|hit| &hit.passages)
            .any(|passage| passage.text.contains("oldcoreword")));
        let hits = core
            .search(&conn, &search_request("newcoreword"))
            .expect("search new after replace")
            .hits;
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].doc_id, doc_id);
        assert!(hits[0]
            .passages
            .iter()
            .any(|passage| passage.text.contains("newcoreword")));
        let (documents, chunks, stale): (i64, i64, i64) = conn
            .query_row(
                "SELECT
                    (SELECT COUNT(*) FROM hausteich_documents),
                    (SELECT COUNT(*) FROM hausteich_chunk_rows WHERE doc_id = ?1),
                    (SELECT COUNT(*) FROM hausteich_chunk_rows
                     WHERE doc_id = ?1 AND text LIKE '%oldcoreword%')",
                params![doc_id.0],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
            )
            .expect("chunk counts");
        assert_eq!(documents, 1);
        assert_eq!(chunks, 1);
        assert_eq!(stale, 0);
    }

    // TC-17, TC-92: QA replacement regression. Replacing v1 with v2 removes
    // the old chunk and vector rows, and the calibrated cutoff rejects a query
    // for a token that existed only in the replaced text (its cosine distance
    // to the new passage is ~0.9485, above the 0.75 cutoff).
    #[test]
    fn tc_17_tc_92_replacement_drops_old_only_token_from_search() {
        let core = RagiteSearchCore::new().expect("RAGite core");
        let conn = test_conn();
        core.initialize(&conn).expect("initialize schema");

        let v1 = core
            .prepare(&IndexDocument {
                source: "src".to_string(),
                format: "text/plain".to_string(),
                title: Some("Old title".to_string()),
                text: "xylophonequartz only in the first version".to_string(),
                replace_doc_id: None,
            })
            .expect("prepare v1");
        let doc_id = core.store(&conn, &v1).expect("store v1");
        insert_host_item(&conn, doc_id);

        let old_chunk_id: i64 = conn
            .query_row(
                "SELECT chunk_id FROM hausteich_chunk_rows WHERE doc_id = ?1 LIMIT 1",
                params![doc_id.0],
                |row| row.get(0),
            )
            .expect("v1 chunk row");
        let old_vector_count: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM hausteich_vec WHERE rowid = ?1",
                params![old_chunk_id],
                |row| row.get(0),
            )
            .expect("v1 vector row");
        assert_eq!(old_vector_count, 1);

        let v2 = core
            .prepare(&IndexDocument {
                source: "src".to_string(),
                format: "text/plain".to_string(),
                title: Some("New title".to_string()),
                text: "newword only in the second version".to_string(),
                replace_doc_id: Some(doc_id),
            })
            .expect("prepare v2");
        let replaced = core.store(&conn, &v2).expect("store v2");
        assert_eq!(replaced, doc_id);

        let old_token_hits = core
            .search(&conn, &search_request("xylophonequartz"))
            .expect("search old-only token")
            .hits;
        assert!(
            old_token_hits.is_empty(),
            "replaced-only token must not hit via cosine cutoff: {old_token_hits:?}"
        );

        let new_hits = core
            .search(&conn, &search_request("newword"))
            .expect("search new-only token")
            .hits;
        assert_eq!(new_hits.len(), 1);
        assert_eq!(new_hits[0].doc_id, doc_id);
        assert!(new_hits[0]
            .passages
            .iter()
            .any(|passage| passage.text == "newword only in the second version"));

        let remaining_chunk_ids: Vec<i64> = conn
            .prepare("SELECT chunk_id FROM hausteich_chunk_rows WHERE doc_id = ?1")
            .expect("prepare chunk query")
            .query_map(params![doc_id.0], |row| row.get(0))
            .expect("query chunk ids")
            .collect::<Result<_, _>>()
            .expect("collect chunk ids");
        assert_eq!(remaining_chunk_ids.len(), 1);
        assert!(!remaining_chunk_ids.contains(&old_chunk_id));
        let chunk_rows: i64 = conn
            .query_row("SELECT COUNT(*) FROM hausteich_chunk_rows", [], |row| {
                row.get(0)
            })
            .expect("chunk row count");
        assert_eq!(chunk_rows, 1);
        let old_chunk_rows: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM hausteich_chunk_rows WHERE chunk_id = ?1",
                params![old_chunk_id],
                |row| row.get(0),
            )
            .expect("old chunk row count");
        assert_eq!(old_chunk_rows, 0);
        let vector_rows: i64 = conn
            .query_row("SELECT COUNT(*) FROM hausteich_vec", [], |row| row.get(0))
            .expect("vector row count");
        assert_eq!(vector_rows, 1);
        let old_vector_rows: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM hausteich_vec WHERE rowid = ?1",
                params![old_chunk_id],
                |row| row.get(0),
            )
            .expect("old vector row count");
        assert_eq!(old_vector_rows, 0);
        let new_vector_rows: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM hausteich_vec WHERE rowid = ?1",
                params![remaining_chunk_ids[0]],
                |row| row.get(0),
            )
            .expect("new vector row count");
        assert_eq!(new_vector_rows, 1);
    }

    // Replacing an item preserves its stable RAGite doc_id and atomically
    // replaces old chunks, vectors and full-text rows.
    #[test]
    fn replace_preserves_doc_id_and_replaces_chunks() {
        let core = RagiteSearchCore::new().expect("RAGite core");
        let conn = test_conn();
        core.initialize(&conn).expect("initialize schema");

        let first = core
            .prepare(&index_document("text/plain", None, "Old alpha content."))
            .expect("prepare first version");
        let doc_id = core.store(&conn, &first).expect("store first version");
        insert_host_item(&conn, doc_id);
        let old_chunk_ids: Vec<i64> = conn
            .prepare("SELECT chunk_id FROM hausteich_chunk_rows WHERE doc_id = ?1")
            .unwrap()
            .query_map(params![doc_id.0], |row| row.get(0))
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap();

        let mut replacement = index_document("text/plain", None, "New beta content.");
        replacement.replace_doc_id = Some(doc_id);
        let prepared = core.prepare(&replacement).expect("prepare replacement");
        let replaced_id = core.store(&conn, &prepared).expect("replace document");
        assert_eq!(replaced_id, doc_id);

        let docs: i64 = conn
            .query_row("SELECT COUNT(*) FROM hausteich_documents", [], |row| {
                row.get(0)
            })
            .unwrap();
        assert_eq!(docs, 1);
        let new_chunk_ids: Vec<i64> = conn
            .prepare("SELECT chunk_id FROM hausteich_chunk_rows WHERE doc_id = ?1")
            .unwrap()
            .query_map(params![doc_id.0], |row| row.get(0))
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap();
        assert_eq!(new_chunk_ids.len(), 1);
        assert_ne!(new_chunk_ids, old_chunk_ids);
        let texts: Vec<String> = conn
            .prepare("SELECT text FROM hausteich_chunk_rows WHERE doc_id = ?1")
            .unwrap()
            .query_map(params![doc_id.0], |row| row.get(0))
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap();
        assert_eq!(texts, vec!["New beta content.".to_string()]);

        let hits = core
            .search(&conn, &search_request("beta"))
            .expect("search new text")
            .hits;
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].doc_id, doc_id);
        for hit in core
            .search(&conn, &search_request("alpha"))
            .expect("search old text")
            .hits
        {
            for passage in hit.passages {
                assert!(!passage.text.contains("alpha"));
            }
        }

        // Replacing a missing document reports DocumentNotFound.
        let mut missing = index_document("text/plain", None, "missing");
        missing.replace_doc_id = Some(crate::search::CoreDocId(doc_id.0 + 100));
        let prepared_missing = core.prepare(&missing).expect("prepare missing");
        assert!(matches!(
            core.store(&conn, &prepared_missing),
            Err(SearchError::DocumentNotFound)
        ));
    }
}
