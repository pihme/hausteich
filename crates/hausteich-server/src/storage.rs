//! SQLite storage owned by Hausteich.

use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine;
use rusqlite::{params, Connection, OptionalExtension};
use serde_json::{Map, Value};
use sha2::{Digest, Sha256};

use crate::search::{
    CoreDocId, IndexDocument, SearchCore, SearchError, SearchRequest, SearchResults,
};

const DB_FILE: &str = "hausteich.sqlite3";

/// Default and maximum page size for `GET /v1/sources/{source}/items`.
pub(crate) const DEFAULT_ITEM_LIST_LIMIT: usize = 100;
pub(crate) const MAX_ITEM_LIST_LIMIT: usize = 1000;

const SCHEMA: &str = r#"
CREATE TABLE IF NOT EXISTS registrations (
    id TEXT PRIMARY KEY,
    name TEXT NOT NULL,
    status TEXT NOT NULL CHECK (status IN ('pending', 'approved', 'denied')),
    secret_hash TEXT NOT NULL UNIQUE,
    created_at INTEGER NOT NULL,
    decided_at INTEGER
);

CREATE TABLE IF NOT EXISTS registration_sources (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    registration_id TEXT NOT NULL REFERENCES registrations(id) ON DELETE CASCADE,
    position INTEGER NOT NULL,
    name TEXT NOT NULL,
    kind TEXT NOT NULL CHECK (kind IN ('mail', 'file', 'document')),
    UNIQUE (registration_id, position)
);

CREATE TABLE IF NOT EXISTS sources (
    id TEXT PRIMARY KEY,
    registration_id TEXT NOT NULL REFERENCES registrations(id) ON DELETE CASCADE,
    position INTEGER NOT NULL,
    name TEXT NOT NULL,
    kind TEXT NOT NULL CHECK (kind IN ('mail', 'file', 'document')),
    token TEXT NOT NULL UNIQUE,
    created_at INTEGER NOT NULL,
    online INTEGER NOT NULL DEFAULT 0,
    last_seen INTEGER
);

CREATE TABLE IF NOT EXISTS items (
    source_id TEXT NOT NULL REFERENCES sources(id) ON DELETE CASCADE,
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
    privacy TEXT NOT NULL CHECK (privacy IN ('default', 'sensitive')),
    role TEXT,
    parent TEXT,
    locator TEXT,
    fields_json TEXT NOT NULL,
    doc_id INTEGER UNIQUE,
    updated_at INTEGER NOT NULL,
    PRIMARY KEY (source_id, external_id)
);

CREATE INDEX IF NOT EXISTS items_doc_id ON items(doc_id);
CREATE INDEX IF NOT EXISTS items_parent ON items(source_id, parent);
"#;

/// SQLite-backed storage. Hausteich owns the single connection and all transactions.
pub struct Storage {
    conn: Mutex<Connection>,
    search: Arc<dyn SearchCore>,
}

/// A source proposed in a registration.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProposedSource {
    pub name: String,
    pub kind: String,
}

/// The result of creating a registration.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewRegistration {
    pub registration_id: String,
    pub secret: String,
}

/// Answer to a registration poll.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RegistrationAnswer {
    Pending,
    Approved(Vec<ApprovedSource>),
    Denied,
}

/// An approved source with its source token.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ApprovedSource {
    pub id: String,
    pub name: String,
    pub kind: String,
    pub token: String,
}

/// A proposed source row shown in the admin UI.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RegistrationSourceView {
    pub position: i64,
    pub name: String,
    pub kind: String,
}

/// A validated item delivered through the intake endpoint.
#[derive(Debug, Clone)]
pub struct ItemInput {
    pub version: String,
    pub format: String,
    pub text: String,
    pub title: Option<String>,
    pub author: Option<String>,
    pub date: Option<String>,
    pub container: Option<String>,
    pub tags: Vec<String>,
    pub privacy: String,
    pub role: Option<String>,
    pub parent: Option<String>,
    pub locator: Option<String>,
    pub fields: Map<String, Value>,
}

/// An item stored in Hausteich's own tables.
#[derive(Debug, Clone, PartialEq)]
pub struct StoredItem {
    pub source_id: String,
    pub external_id: String,
    pub version: String,
    pub format: String,
    pub text: String,
    pub title: Option<String>,
    pub author: Option<String>,
    pub date: Option<String>,
    pub container: Option<String>,
    pub tags: Vec<String>,
    pub privacy: String,
    pub role: Option<String>,
    pub parent: Option<String>,
    pub locator: Option<String>,
    pub fields: Map<String, Value>,
}

/// The result of delivering an item.
#[derive(Debug, Clone, PartialEq)]
pub enum PutItemOutcome {
    Created(StoredItem),
    Updated(StoredItem),
    Unchanged(StoredItem),
}

/// One entry in the paged item list: the external id and its current version.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ItemSummary {
    pub id: String,
    pub version: String,
}

/// One passage of a grouped search hit.
#[derive(Debug, Clone, PartialEq)]
pub struct SearchPassage {
    pub text: String,
    pub score: f64,
}

/// A grouped search hit with its hydrated item metadata.
#[derive(Debug, Clone, PartialEq)]
pub struct SearchHit {
    pub score: f64,
    pub passages: Vec<SearchPassage>,
    pub item: StoredItem,
}

/// An edit to a proposed source while a registration is pending.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SourceEdit {
    pub position: i64,
    pub name: String,
    pub kind: String,
}

/// A pending registration shown in the admin UI.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PendingRegistration {
    pub id: String,
    pub name: String,
    pub sources: Vec<RegistrationSourceView>,
}

/// Errors returned by the storage layer.
#[derive(Debug, thiserror::Error)]
pub enum StorageError {
    #[error("SQLite error: {0}")]
    Sqlite(#[from] rusqlite::Error),
    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),
    #[error("registration not found")]
    NotFound,
    #[error("source not found")]
    SourceNotFound,
    #[error("item not found")]
    ItemNotFound,
    #[error("invalid credentials")]
    Unauthorized,
    #[error("source token does not belong to this source")]
    Forbidden,
    #[error("fetch not found")]
    FetchNotFound,
    #[error("registration is not pending")]
    Conflict,
    #[error("validation failed: {0}")]
    Validation(String),
    #[error("search error: {0}")]
    Search(#[from] SearchError),
    #[error("could not generate random token: {0}")]
    Random(String),
}

impl Storage {
    /// Opens (or creates) the database in `data_dir` with WAL enabled, busy
    /// handling and the host-owned schema, then initializes the search core on
    /// that same connection.
    pub fn open(data_dir: &Path, search: Arc<dyn SearchCore>) -> Result<Self, StorageError> {
        std::fs::create_dir_all(data_dir)?;
        let mut conn = Connection::open(data_dir.join(DB_FILE))?;
        conn.busy_timeout(Duration::from_secs(5))?;
        conn.execute_batch(
            "PRAGMA journal_mode = WAL;
             PRAGMA foreign_keys = ON;
             PRAGMA synchronous = NORMAL;",
        )?;
        conn.execute_batch(SCHEMA)?;
        ensure_source_status_columns(&conn)?;
        // A restart loses every open long-poll, so no source is online until
        // its Rinnsal reconnects.
        conn.execute("UPDATE sources SET online = 0", [])?;
        let descriptor = search.model_descriptor();
        if descriptor.id.is_empty() || descriptor.dimension == 0 || descriptor.cosine_cutoff <= 0.0
        {
            return Err(StorageError::Search(SearchError::InvalidDocument(
                "search core returned an invalid model descriptor".to_string(),
            )));
        }
        {
            let tx = conn.transaction()?;
            search.initialize(&tx)?;
            tx.commit()?;
        }
        Ok(Self {
            conn: Mutex::new(conn),
            search,
        })
    }

    /// Stores a new pending registration with its proposed sources.
    pub fn register(
        &self,
        name: &str,
        sources: &[ProposedSource],
    ) -> Result<NewRegistration, StorageError> {
        let name = name.trim();
        if name.is_empty() {
            return Err(StorageError::Validation(
                "Rinnsal name must not be empty".to_string(),
            ));
        }
        if sources.is_empty() {
            return Err(StorageError::Validation(
                "at least one source is required".to_string(),
            ));
        }
        for source in sources {
            validate_source(&source.name, &source.kind)?;
        }

        let registration_id = format!("reg_{}", random_b64(16)?);
        let secret = format!("sec_{}", random_b64(32)?);
        let secret_hash = hash_secret(&secret);
        let now = unix_now();

        let mut conn = self.conn.lock().expect("storage mutex poisoned");
        let tx = conn.transaction()?;
        tx.execute(
            "INSERT INTO registrations (id, name, status, secret_hash, created_at)
             VALUES (?1, ?2, 'pending', ?3, ?4)",
            params![registration_id, name, secret_hash, now],
        )?;
        for (position, source) in sources.iter().enumerate() {
            tx.execute(
                "INSERT INTO registration_sources (registration_id, position, name, kind)
                 VALUES (?1, ?2, ?3, ?4)",
                params![
                    registration_id,
                    position as i64,
                    source.name.trim(),
                    source.kind
                ],
            )?;
        }
        tx.commit()?;

        Ok(NewRegistration {
            registration_id,
            secret,
        })
    }

    /// Polls a registration with its secret.
    pub fn poll(
        &self,
        registration_id: &str,
        secret: &str,
    ) -> Result<RegistrationAnswer, StorageError> {
        let conn = self.conn.lock().expect("storage mutex poisoned");
        let row: Option<(String, String)> = conn
            .query_row(
                "SELECT status, secret_hash FROM registrations WHERE id = ?1",
                params![registration_id],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .optional()?;
        let (status, secret_hash) = row.ok_or(StorageError::NotFound)?;
        if !constant_time_eq(secret_hash.as_bytes(), hash_secret(secret).as_bytes()) {
            return Err(StorageError::Unauthorized);
        }
        match status.as_str() {
            "pending" => Ok(RegistrationAnswer::Pending),
            "denied" => Ok(RegistrationAnswer::Denied),
            "approved" => {
                let sources = load_approved_sources(&conn, registration_id)?;
                Ok(RegistrationAnswer::Approved(sources))
            }
            other => Err(StorageError::Validation(format!(
                "unknown registration status {other}"
            ))),
        }
    }

    /// Checks that `token` is a valid source token for exactly `source_id`.
    pub fn authorize_source(&self, source_id: &str, token: &str) -> Result<(), StorageError> {
        let conn = self.conn.lock().expect("storage mutex poisoned");
        let owner: Option<String> = conn
            .query_row(
                "SELECT id FROM sources WHERE token = ?1",
                params![token],
                |row| row.get(0),
            )
            .optional()?;
        match owner {
            None => Err(StorageError::Unauthorized),
            Some(owner) if owner == source_id => Ok(()),
            Some(_) => Err(StorageError::Forbidden),
        }
    }

    /// Marks a source online and records the current time as last seen.
    pub fn mark_source_online(&self, source_id: &str) -> Result<(), StorageError> {
        let conn = self.conn.lock().expect("storage mutex poisoned");
        conn.execute(
            "UPDATE sources SET online = 1, last_seen = ?2 WHERE id = ?1",
            params![source_id, unix_now()],
        )?;
        Ok(())
    }

    /// Marks a source offline and records the current time as last seen.
    pub fn mark_source_offline(&self, source_id: &str) -> Result<(), StorageError> {
        let conn = self.conn.lock().expect("storage mutex poisoned");
        conn.execute(
            "UPDATE sources SET online = 0, last_seen = ?2 WHERE id = ?1",
            params![source_id, unix_now()],
        )?;
        Ok(())
    }

    /// Records source activity without changing its online state.
    pub fn touch_source(&self, source_id: &str) -> Result<(), StorageError> {
        let conn = self.conn.lock().expect("storage mutex poisoned");
        conn.execute(
            "UPDATE sources SET last_seen = ?2 WHERE id = ?1",
            params![source_id, unix_now()],
        )?;
        Ok(())
    }

    /// Lists pending registrations with their proposed sources for the admin UI.
    pub fn pending_registrations(&self) -> Result<Vec<PendingRegistration>, StorageError> {
        let conn = self.conn.lock().expect("storage mutex poisoned");
        let mut stmt = conn.prepare(
            "SELECT id, name FROM registrations WHERE status = 'pending' ORDER BY created_at, id",
        )?;
        let rows: Vec<(String, String)> = stmt
            .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))?
            .collect::<Result<Vec<_>, _>>()?;
        drop(stmt);

        let mut pending = Vec::with_capacity(rows.len());
        for (id, name) in rows {
            let mut source_stmt = conn.prepare(
                "SELECT position, name, kind FROM registration_sources
                 WHERE registration_id = ?1 ORDER BY position",
            )?;
            let sources: Vec<RegistrationSourceView> = source_stmt
                .query_map(params![id], |row| {
                    Ok(RegistrationSourceView {
                        position: row.get(0)?,
                        name: row.get(1)?,
                        kind: row.get(2)?,
                    })
                })?
                .collect::<Result<Vec<_>, _>>()?;
            pending.push(PendingRegistration { id, name, sources });
        }
        Ok(pending)
    }

    /// Saves edited proposed source names and kinds without deciding the registration.
    pub fn update_proposed_sources(
        &self,
        registration_id: &str,
        edits: &[SourceEdit],
    ) -> Result<(), StorageError> {
        let mut conn = self.conn.lock().expect("storage mutex poisoned");
        let tx = conn.transaction()?;
        require_pending(&tx, registration_id)?;
        apply_edits(&tx, registration_id, edits)?;
        tx.commit()?;
        Ok(())
    }

    /// Approves a pending registration, optionally applying edits first, and creates
    /// one source with its own token per proposed source.
    pub fn approve_registration(
        &self,
        registration_id: &str,
        edits: &[SourceEdit],
    ) -> Result<Vec<ApprovedSource>, StorageError> {
        let mut conn = self.conn.lock().expect("storage mutex poisoned");
        let tx = conn.transaction()?;
        require_pending(&tx, registration_id)?;
        apply_edits(&tx, registration_id, edits)?;

        let mut stmt = tx.prepare(
            "SELECT position, name, kind FROM registration_sources
             WHERE registration_id = ?1 ORDER BY position",
        )?;
        let proposed: Vec<(i64, String, String)> = stmt
            .query_map(params![registration_id], |row| {
                Ok((row.get(0)?, row.get(1)?, row.get(2)?))
            })?
            .collect::<Result<Vec<_>, _>>()?;
        drop(stmt);
        if proposed.is_empty() {
            return Err(StorageError::Validation(
                "registration has no proposed sources".to_string(),
            ));
        }

        let now = unix_now();
        let mut approved = Vec::with_capacity(proposed.len());
        for (position, name, kind) in proposed {
            validate_source(&name, &kind)?;
            let id = format!("src_{}", random_b64(12)?);
            let token = format!("tok_{}", random_b64(32)?);
            tx.execute(
                "INSERT INTO sources (id, registration_id, position, name, kind, token, created_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
                params![id, registration_id, position, name, kind, token, now],
            )?;
            approved.push(ApprovedSource {
                id,
                name,
                kind,
                token,
            });
        }
        tx.execute(
            "UPDATE registrations SET status = 'approved', decided_at = ?2 WHERE id = ?1",
            params![registration_id, now],
        )?;
        tx.commit()?;
        Ok(approved)
    }

    /// Denies a pending registration, optionally applying edits first.
    pub fn deny_registration(
        &self,
        registration_id: &str,
        edits: &[SourceEdit],
    ) -> Result<(), StorageError> {
        let mut conn = self.conn.lock().expect("storage mutex poisoned");
        let tx = conn.transaction()?;
        require_pending(&tx, registration_id)?;
        apply_edits(&tx, registration_id, edits)?;
        tx.execute(
            "UPDATE registrations SET status = 'denied', decided_at = ?2 WHERE id = ?1",
            params![registration_id, unix_now()],
        )?;
        tx.commit()?;
        Ok(())
    }

    /// Delivers an item for one source: creates a new item, replaces it on a
    /// new version, or does nothing when the stored version is unchanged.
    pub fn put_item(
        &self,
        source_id: &str,
        external_id: &str,
        input: ItemInput,
    ) -> Result<PutItemOutcome, StorageError> {
        validate_item_input(&input)?;
        let mut conn = self.conn.lock().expect("storage mutex poisoned");

        let existing: Option<(String, Option<i64>)> = conn
            .query_row(
                "SELECT version, doc_id FROM items WHERE source_id = ?1 AND external_id = ?2",
                params![source_id, external_id],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .optional()?;
        if let Some((version, _)) = &existing {
            if version == &input.version {
                let item =
                    load_item(&conn, source_id, external_id)?.ok_or(StorageError::ItemNotFound)?;
                return Ok(PutItemOutcome::Unchanged(item));
            }
        }

        validate_parent(&conn, source_id, external_id, &input)?;
        let replace_doc_id = existing
            .as_ref()
            .and_then(|(_, doc_id)| *doc_id)
            .map(CoreDocId);
        let prepared = self.search.prepare(&IndexDocument {
            source: source_id.to_string(),
            format: input.format.clone(),
            title: input.title.clone(),
            text: input.text.clone(),
            replace_doc_id,
        })?;

        let tx = conn.transaction()?;
        // Re-check under the transaction in case another connection changed the item.
        let current: Option<(String, Option<i64>)> = tx
            .query_row(
                "SELECT version, doc_id FROM items WHERE source_id = ?1 AND external_id = ?2",
                params![source_id, external_id],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .optional()?;
        if let Some((version, _)) = &current {
            if version == &input.version {
                let item =
                    load_item(&tx, source_id, external_id)?.ok_or(StorageError::ItemNotFound)?;
                return Ok(PutItemOutcome::Unchanged(item));
            }
        }
        validate_parent(&tx, source_id, external_id, &input)?;

        let tags_json = serde_json::to_string(&input.tags)
            .map_err(|err| StorageError::Validation(err.to_string()))?;
        let fields_json = serde_json::to_string(&input.fields)
            .map_err(|err| StorageError::Validation(err.to_string()))?;
        let date_key = input
            .date
            .as_deref()
            .and_then(crate::date::normalize_iso8601_utc);
        let is_new = current.is_none();
        let existing_doc_id = current.and_then(|(_, doc_id)| doc_id);

        let document = if prepared.replace_doc_id == existing_doc_id.map(CoreDocId) {
            prepared
        } else {
            let mut adjusted = prepared;
            adjusted.replace_doc_id = existing_doc_id.map(CoreDocId);
            adjusted
        };
        let doc_id = self.search.store(&tx, &document)?;

        if is_new {
            tx.execute(
                "INSERT INTO items (
                    source_id, external_id, version, format, text, title, author, date,
                    date_key, container, tags_json, privacy, role, parent, locator,
                    fields_json, doc_id, updated_at
                 ) VALUES (
                    ?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15,
                    ?16, ?17, ?18
                 )",
                params![
                    source_id,
                    external_id,
                    input.version,
                    input.format,
                    input.text,
                    input.title,
                    input.author,
                    input.date,
                    date_key,
                    input.container,
                    tags_json,
                    input.privacy,
                    input.role,
                    input.parent,
                    input.locator,
                    fields_json,
                    doc_id.0,
                    unix_now()
                ],
            )?;
        } else {
            let updated = tx.execute(
                "UPDATE items SET
                    version = ?3, format = ?4, text = ?5, title = ?6, author = ?7,
                    date = ?8, date_key = ?9, container = ?10, tags_json = ?11,
                    privacy = ?12, role = ?13, parent = ?14, locator = ?15,
                    fields_json = ?16, doc_id = ?17, updated_at = ?18
                 WHERE source_id = ?1 AND external_id = ?2",
                params![
                    source_id,
                    external_id,
                    input.version,
                    input.format,
                    input.text,
                    input.title,
                    input.author,
                    input.date,
                    date_key,
                    input.container,
                    tags_json,
                    input.privacy,
                    input.role,
                    input.parent,
                    input.locator,
                    fields_json,
                    doc_id.0,
                    unix_now()
                ],
            )?;
            if updated == 0 {
                return Err(StorageError::ItemNotFound);
            }
        }
        tx.commit()?;

        let item = StoredItem {
            source_id: source_id.to_string(),
            external_id: external_id.to_string(),
            version: input.version,
            format: input.format,
            text: input.text,
            title: input.title,
            author: input.author,
            date: input.date,
            container: input.container,
            tags: input.tags,
            privacy: input.privacy,
            role: input.role,
            parent: input.parent,
            locator: input.locator,
            fields: input.fields,
        };
        Ok(if is_new {
            PutItemOutcome::Created(item)
        } else {
            PutItemOutcome::Updated(item)
        })
    }

    /// Reads one stored item by source and external id.
    pub fn get_item(&self, source_id: &str, external_id: &str) -> Result<StoredItem, StorageError> {
        let conn = self.conn.lock().expect("storage mutex poisoned");
        load_item(&conn, source_id, external_id)?.ok_or(StorageError::ItemNotFound)
    }

    /// Lists one source's item ids and versions in id order, starting just
    /// after `after` when given and returning at most `limit` entries.
    pub fn list_items(
        &self,
        source_id: &str,
        after: Option<&str>,
        limit: usize,
    ) -> Result<Vec<ItemSummary>, StorageError> {
        if limit == 0 || limit > MAX_ITEM_LIST_LIMIT {
            return Err(StorageError::Validation(format!(
                "limit must be between 1 and {MAX_ITEM_LIST_LIMIT}"
            )));
        }
        let conn = self.conn.lock().expect("storage mutex poisoned");
        let exists: Option<i64> = conn
            .query_row(
                "SELECT 1 FROM sources WHERE id = ?1",
                params![source_id],
                |row| row.get(0),
            )
            .optional()?;
        if exists.is_none() {
            return Err(StorageError::SourceNotFound);
        }
        let mut stmt = conn.prepare(
            "SELECT external_id, version FROM items
             WHERE source_id = ?1 AND (?2 IS NULL OR external_id > ?2 COLLATE BINARY)
             ORDER BY external_id COLLATE BINARY
             LIMIT ?3",
        )?;
        let rows = stmt
            .query_map(params![source_id, after, limit as i64], |row| {
                Ok(ItemSummary {
                    id: row.get(0)?,
                    version: row.get(1)?,
                })
            })?
            .collect::<Result<Vec<_>, _>>()?;
        Ok(rows)
    }

    /// Removes one item and all descendants that name it as `parent`, together
    /// with their indexed chunks, in one host transaction. An unknown id is a
    /// no-op.
    pub fn delete_item(&self, source_id: &str, external_id: &str) -> Result<(), StorageError> {
        let mut conn = self.conn.lock().expect("storage mutex poisoned");
        let tx = conn.transaction()?;

        // UNION deduplicates so a malformed parent cycle cannot loop forever.
        let doomed: Vec<(String, Option<i64>)> = {
            let mut stmt = tx.prepare(
                "WITH RECURSIVE doomed(external_id) AS (
                    SELECT external_id FROM items
                    WHERE source_id = ?1 AND external_id = ?2
                    UNION
                    SELECT i.external_id
                    FROM items i
                    JOIN doomed d ON i.parent = d.external_id
                    WHERE i.source_id = ?1
                 )
                 SELECT i.external_id, i.doc_id
                 FROM items i
                 JOIN doomed d ON d.external_id = i.external_id
                 WHERE i.source_id = ?1
                 ORDER BY i.external_id",
            )?;
            let rows = stmt
                .query_map(params![source_id, external_id], |row| {
                    Ok((row.get(0)?, row.get(1)?))
                })?
                .collect::<Result<Vec<_>, _>>()?;
            rows
        };

        for (_, doc_id) in &doomed {
            if let Some(doc_id) = doc_id {
                self.search.delete(&tx, CoreDocId(*doc_id))?;
            }
        }
        for (doomed_id, _) in &doomed {
            tx.execute(
                "DELETE FROM items WHERE source_id = ?1 AND external_id = ?2",
                params![source_id, doomed_id],
            )?;
        }
        tx.commit()?;
        Ok(())
    }

    /// Runs a grouped search through the search core and hydrates each hit with
    /// the item's Hausteich-owned metadata.
    pub fn search(&self, request: &SearchRequest) -> Result<Vec<SearchHit>, StorageError> {
        let conn = self.conn.lock().expect("storage mutex poisoned");
        let SearchResults { hits } = self.search.search(&conn, request)?;
        let mut result = Vec::with_capacity(hits.len());
        for hit in hits {
            let item: Option<StoredItem> = conn
                .query_row(
                    "SELECT source_id, external_id, version, format, text, title, author,
                            date, container, tags_json, privacy, role, parent, locator,
                            fields_json
                     FROM items WHERE doc_id = ?1",
                    params![hit.doc_id.0],
                    row_to_item,
                )
                .optional()?;
            let Some(item) = item else {
                continue;
            };
            let passages = hit
                .passages
                .into_iter()
                .map(|passage| SearchPassage {
                    text: passage.text,
                    score: passage.score,
                })
                .collect();
            result.push(SearchHit {
                score: hit.score,
                passages,
                item,
            });
        }
        Ok(result)
    }
}

fn ensure_source_status_columns(conn: &Connection) -> Result<(), rusqlite::Error> {
    let mut stmt = conn.prepare("PRAGMA table_info(sources)")?;
    let columns: Vec<String> = stmt
        .query_map([], |row| row.get::<_, String>(1))?
        .collect::<Result<Vec<_>, _>>()?;
    drop(stmt);
    if !columns.iter().any(|column| column == "online") {
        conn.execute_batch("ALTER TABLE sources ADD COLUMN online INTEGER NOT NULL DEFAULT 0")?;
    }
    if !columns.iter().any(|column| column == "last_seen") {
        conn.execute_batch("ALTER TABLE sources ADD COLUMN last_seen INTEGER")?;
    }
    Ok(())
}

const ITEM_COLUMNS: &str = "source_id, external_id, version, format, text, title, author, \
                            date, container, tags_json, privacy, role, parent, locator, fields_json";

fn load_item(
    conn: &Connection,
    source_id: &str,
    external_id: &str,
) -> Result<Option<StoredItem>, StorageError> {
    let sql = format!("SELECT {ITEM_COLUMNS} FROM items WHERE source_id = ?1 AND external_id = ?2");
    Ok(conn
        .query_row(&sql, params![source_id, external_id], row_to_item)
        .optional()?)
}

fn row_to_item(row: &rusqlite::Row<'_>) -> rusqlite::Result<StoredItem> {
    let tags_json: String = row.get(9)?;
    let fields_json: String = row.get(14)?;
    let tags: Vec<String> = serde_json::from_str(&tags_json).unwrap_or_default();
    let fields: Map<String, Value> = serde_json::from_str(&fields_json).unwrap_or_default();
    Ok(StoredItem {
        source_id: row.get(0)?,
        external_id: row.get(1)?,
        version: row.get(2)?,
        format: row.get(3)?,
        text: row.get(4)?,
        title: row.get(5)?,
        author: row.get(6)?,
        date: row.get(7)?,
        container: row.get(8)?,
        tags,
        privacy: row.get(10)?,
        role: row.get(11)?,
        parent: row.get(12)?,
        locator: row.get(13)?,
        fields,
    })
}

fn validate_item_input(input: &ItemInput) -> Result<(), StorageError> {
    if input.version.trim().is_empty() {
        return Err(StorageError::Validation(
            "version must not be empty".to_string(),
        ));
    }
    if !matches!(
        input.format.as_str(),
        "text/plain" | "text/markdown" | "text/html" | "application/vnd.docling.document+json"
    ) {
        return Err(StorageError::Validation(format!(
            "unsupported format {:?}",
            input.format
        )));
    }
    match input.privacy.as_str() {
        "default" | "sensitive" => {}
        other => {
            return Err(StorageError::Validation(format!(
                "unknown privacy level {other:?}; expected default or sensitive"
            )));
        }
    }
    Ok(())
}

fn validate_parent(
    conn: &Connection,
    source_id: &str,
    external_id: &str,
    input: &ItemInput,
) -> Result<(), StorageError> {
    if input.role.as_deref() != Some("attachment") {
        return Ok(());
    }
    let Some(parent) = input.parent.as_deref().filter(|parent| !parent.is_empty()) else {
        return Err(StorageError::Validation(
            "an attachment requires a parent".to_string(),
        ));
    };
    if parent == external_id {
        return Err(StorageError::Validation(
            "an item cannot be its own parent".to_string(),
        ));
    }
    let held: Option<i64> = conn
        .query_row(
            "SELECT 1 FROM items WHERE source_id = ?1 AND external_id = ?2",
            params![source_id, parent],
            |row| row.get(0),
        )
        .optional()?;
    if held.is_none() {
        return Err(StorageError::Validation(format!(
            "attachment parent {parent:?} is not held for this source"
        )));
    }
    Ok(())
}

fn require_pending(
    tx: &rusqlite::Transaction<'_>,
    registration_id: &str,
) -> Result<(), StorageError> {
    let status: Option<String> = tx
        .query_row(
            "SELECT status FROM registrations WHERE id = ?1",
            params![registration_id],
            |row| row.get(0),
        )
        .optional()?;
    match status.as_deref() {
        Some("pending") => Ok(()),
        Some(_) => Err(StorageError::Conflict),
        None => Err(StorageError::NotFound),
    }
}

fn apply_edits(
    tx: &rusqlite::Transaction<'_>,
    registration_id: &str,
    edits: &[SourceEdit],
) -> Result<(), StorageError> {
    for edit in edits {
        validate_source(&edit.name, &edit.kind)?;
        let updated = tx.execute(
            "UPDATE registration_sources SET name = ?3, kind = ?4
             WHERE registration_id = ?1 AND position = ?2",
            params![registration_id, edit.position, edit.name.trim(), edit.kind],
        )?;
        if updated == 0 {
            return Err(StorageError::Validation(format!(
                "proposed source at position {} does not exist",
                edit.position
            )));
        }
    }
    Ok(())
}

fn load_approved_sources(
    conn: &Connection,
    registration_id: &str,
) -> Result<Vec<ApprovedSource>, StorageError> {
    let mut stmt = conn.prepare(
        "SELECT id, name, kind, token FROM sources
         WHERE registration_id = ?1 ORDER BY position",
    )?;
    let sources = stmt
        .query_map(params![registration_id], |row| {
            Ok(ApprovedSource {
                id: row.get(0)?,
                name: row.get(1)?,
                kind: row.get(2)?,
                token: row.get(3)?,
            })
        })?
        .collect::<Result<Vec<_>, _>>()?;
    Ok(sources)
}

fn validate_source(name: &str, kind: &str) -> Result<(), StorageError> {
    if name.trim().is_empty() {
        return Err(StorageError::Validation(
            "source name must not be empty".to_string(),
        ));
    }
    match kind {
        "mail" | "file" | "document" => Ok(()),
        other => Err(StorageError::Validation(format!(
            "unknown source kind {other:?}; expected mail, file or document"
        ))),
    }
}

fn random_b64(bytes: usize) -> Result<String, StorageError> {
    let mut buf = vec![0u8; bytes];
    getrandom::fill(&mut buf).map_err(|e| StorageError::Random(e.to_string()))?;
    Ok(URL_SAFE_NO_PAD.encode(buf))
}

fn hash_secret(secret: &str) -> String {
    crate::tls::hex(&Sha256::digest(secret.as_bytes()))
}

fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0u8;
    for (x, y) in a.iter().zip(b.iter()) {
        diff |= x ^ y;
    }
    diff == 0
}

fn unix_now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}
