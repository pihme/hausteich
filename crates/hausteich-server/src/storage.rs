//! SQLite storage owned by Hausteich.

use std::error::Error as StdError;
use std::ops::{Deref, DerefMut};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine;
use hausteich_client::content_hash::ContentHash;
use rusqlite::{
    params, Connection, Error as SqliteError, ErrorCode, OptionalExtension, TransactionBehavior,
};
use serde_json::{Map, Value};
use sha2::{Digest, Sha256};

use crate::search::{
    CoreDocId, IndexDocument, SearchCore, SearchError, SearchRequest, SearchResults,
};

const DB_FILE: &str = "hausteich.sqlite3";

const BUSY_TIMEOUT: Duration = Duration::from_secs(1);
const BUSY_ATTEMPTS: u32 = 5;
const BUSY_RETRY_BACKOFF: Duration = Duration::from_millis(25);
const MAX_IDLE_CONNECTIONS: usize = 8;

#[derive(Debug, Clone, Copy)]
struct RetryConfig {
    busy_timeout: Duration,
    max_attempts: u32,
    backoff: Duration,
}

impl Default for RetryConfig {
    fn default() -> Self {
        Self {
            busy_timeout: BUSY_TIMEOUT,
            max_attempts: BUSY_ATTEMPTS,
            backoff: BUSY_RETRY_BACKOFF,
        }
    }
}

/// A small pool of SQLite connections. Connections are checked out for the
/// duration of one operation and returned afterwards; new connections open on
/// demand so concurrent readers and writers each get their own connection.
struct ConnectionPool {
    path: PathBuf,
    read_only: bool,
    busy_timeout: Duration,
    idle: Mutex<Vec<Connection>>,
}

impl ConnectionPool {
    fn new(path: PathBuf, read_only: bool, busy_timeout: Duration) -> Self {
        Self {
            path,
            read_only,
            busy_timeout,
            idle: Mutex::new(Vec::new()),
        }
    }

    fn open_connection(&self) -> Result<Connection, StorageError> {
        // An existing database may still be world-readable. Tighten it before
        // this connection reads or writes source tokens.
        restrict_sqlite_files(&self.path)?;
        let conn = Connection::open(&self.path)?;
        conn.busy_timeout(self.busy_timeout)?;
        if self.read_only {
            conn.execute_batch(
                "PRAGMA foreign_keys = ON;
                 PRAGMA query_only = ON;",
            )?;
        } else {
            conn.execute_batch(
                "PRAGMA foreign_keys = ON;
                 PRAGMA synchronous = NORMAL;",
            )?;
        }
        restrict_sqlite_files(&self.path)?;
        Ok(conn)
    }

    fn checkout(&self) -> Result<PooledConnection<'_>, StorageError> {
        let conn = self
            .idle
            .lock()
            .expect("connection pool mutex poisoned")
            .pop();
        let conn = match conn {
            Some(conn) => conn,
            None => self.open_connection()?,
        };
        Ok(PooledConnection {
            pool: self,
            conn: Some(conn),
        })
    }

    fn release(&self, conn: Connection) {
        let mut idle = self.idle.lock().expect("connection pool mutex poisoned");
        if idle.len() < MAX_IDLE_CONNECTIONS {
            idle.push(conn);
        }
    }
}

struct PooledConnection<'a> {
    pool: &'a ConnectionPool,
    conn: Option<Connection>,
}

impl Deref for PooledConnection<'_> {
    type Target = Connection;

    fn deref(&self) -> &Self::Target {
        self.conn.as_ref().expect("connection is checked out")
    }
}

impl DerefMut for PooledConnection<'_> {
    fn deref_mut(&mut self) -> &mut Self::Target {
        self.conn.as_mut().expect("connection is checked out")
    }
}

impl Drop for PooledConnection<'_> {
    fn drop(&mut self) {
        if let Some(conn) = self.conn.take() {
            if conn.is_autocommit() {
                self.pool.release(conn);
            }
        }
    }
}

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
    last_seen INTEGER,
    last_item_change INTEGER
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
    content_hash TEXT,
    fields_json TEXT NOT NULL,
    doc_id INTEGER UNIQUE,
    updated_at INTEGER NOT NULL,
    PRIMARY KEY (source_id, external_id)
);

CREATE INDEX IF NOT EXISTS items_doc_id ON items(doc_id);
CREATE INDEX IF NOT EXISTS items_parent ON items(source_id, parent);

CREATE TABLE IF NOT EXISTS metrics (
    name TEXT PRIMARY KEY,
    value INTEGER NOT NULL
);
"#;

/// Aggregate metric deltas not yet persisted to SQLite. Search and auth
/// handlers add to this without blocking on an unrelated open write
/// transaction; the dashboard and later events flush it.
#[derive(Debug, Default, Clone, Copy)]
struct PendingMetrics {
    search_count: u64,
    search_latency_micros: u64,
    failed_auth_attempts: u64,
}

impl PendingMetrics {
    fn is_empty(&self) -> bool {
        self.search_count == 0 && self.search_latency_micros == 0 && self.failed_auth_attempts == 0
    }

    fn saturating_sub(&mut self, other: &Self) {
        self.search_count = self.search_count.saturating_sub(other.search_count);
        self.search_latency_micros = self
            .search_latency_micros
            .saturating_sub(other.search_latency_micros);
        self.failed_auth_attempts = self
            .failed_auth_attempts
            .saturating_sub(other.failed_auth_attempts);
    }
}

/// SQLite-backed storage. Hausteich owns the connection pools and all
/// transactions; readers use read-only snapshots in WAL mode while writers use
/// separate connections serialized by SQLite with busy retry.
pub struct Storage {
    db_path: PathBuf,
    read_pool: ConnectionPool,
    write_pool: ConnectionPool,
    retry: RetryConfig,
    search: Arc<dyn SearchCore>,
    pending_metrics: Mutex<PendingMetrics>,
    metric_flush_lock: Mutex<()>,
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
    /// The lowercase hex SHA-256 of the item's original bytes, stored as given.
    pub content_hash: Option<String>,
    pub fields: Map<String, Value>,
}

/// A partial update to one stored item. `None` means the attribute is absent
/// from the patch and keeps its stored value. A patch never clears an
/// attribute: a present `null` is refused before it becomes an [`ItemPatch`].
#[derive(Debug, Clone, Default)]
pub struct ItemPatch {
    pub version: Option<String>,
    pub format: Option<String>,
    pub text: Option<String>,
    pub title: Option<String>,
    pub author: Option<String>,
    pub date: Option<String>,
    pub container: Option<String>,
    pub tags: Option<Vec<String>>,
    pub privacy: Option<String>,
    pub role: Option<String>,
    pub parent: Option<String>,
    pub locator: Option<String>,
    pub content_hash: Option<String>,
    pub fields: Option<Map<String, Value>>,
}

impl ItemPatch {
    /// True when the patch carries no attribute at all.
    pub fn is_empty(&self) -> bool {
        self.version.is_none()
            && self.format.is_none()
            && self.text.is_none()
            && self.title.is_none()
            && self.author.is_none()
            && self.date.is_none()
            && self.container.is_none()
            && self.tags.is_none()
            && self.privacy.is_none()
            && self.role.is_none()
            && self.parent.is_none()
            && self.locator.is_none()
            && self.content_hash.is_none()
            && self.fields.is_none()
    }

    /// `text`, `format` and `title` are the attributes that rebuild chunks.
    pub fn rebuilds_chunks(&self) -> bool {
        self.text.is_some() || self.format.is_some() || self.title.is_some()
    }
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
    pub content_hash: Option<String>,
    pub fields: Map<String, Value>,
}

/// The result of delivering an item.
#[derive(Debug, Clone, PartialEq)]
pub enum PutItemOutcome {
    Created(StoredItem),
    Updated(StoredItem),
    /// The version was unchanged and the PUT's names, custom fields and
    /// locator were written.
    Refreshed(Box<StoredItem>),
    /// The version was unchanged and the PUT changed nothing.
    Unchanged(StoredItem),
}

/// What a PUT of the stored version did to the item in its transaction.
enum Refresh {
    Refreshed(Box<StoredItem>),
    Unchanged,
}

/// One entry in the paged item list: every stored attribute except `text` and
/// `format`.
#[derive(Debug, Clone, PartialEq)]
pub struct ItemSummary {
    pub id: String,
    pub version: String,
    pub title: Option<String>,
    pub author: Option<String>,
    pub date: Option<String>,
    pub container: Option<String>,
    pub tags: Vec<String>,
    pub privacy: String,
    pub role: Option<String>,
    pub parent: Option<String>,
    pub locator: Option<String>,
    pub content_hash: Option<String>,
    pub fields: Map<String, Value>,
}

/// One entry of the copies read: another item carrying the same original
/// bytes. It is a reference, not the item, so it carries no text and no hash.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ItemCopy {
    pub source: String,
    pub kind: String,
    pub id: String,
    pub title: Option<String>,
    pub locator: Option<String>,
    pub parent: Option<String>,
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
}

/// A pending registration shown in the admin UI.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PendingRegistration {
    pub id: String,
    pub name: String,
    pub sources: Vec<RegistrationSourceView>,
}

/// One registered source shown on the dashboard.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DashboardSource {
    pub id: String,
    pub name: String,
    pub kind: String,
    pub online: bool,
    pub last_seen: Option<i64>,
    pub item_count: u64,
    pub chunk_count: u64,
    pub last_item_change_ms: Option<i64>,
}

/// One registered Rinnsal and its sources shown on the dashboard.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DashboardRinnsal {
    pub registration_id: String,
    pub name: String,
    pub sources: Vec<DashboardSource>,
}

/// Dashboard data read from Hausteich-owned state and the search-core boundary.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DashboardData {
    pub rinnsale: Vec<DashboardRinnsal>,
    pub database_size_bytes: u64,
    pub search_count: u64,
    pub search_total_latency_micros: u64,
    pub failed_auth_attempts: u64,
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
    #[error("database is busy; retry later")]
    Busy,
    #[error("could not generate random token: {0}")]
    Random(String),
}

impl Storage {
    /// Opens (or creates) the database in `data_dir` with WAL enabled, busy
    /// handling and the host-owned schema, then initializes the search core on
    /// that connection. Reads and writes use separate connection pools.
    /// On Unix the directory is mode `0700` and the database, WAL and SHM
    /// files are mode `0600`, including when they already exist.
    pub fn open(data_dir: &Path, search: Arc<dyn SearchCore>) -> Result<Self, StorageError> {
        Self::open_with_retry(data_dir, search, RetryConfig::default())
    }

    fn open_with_retry(
        data_dir: &Path,
        search: Arc<dyn SearchCore>,
        retry: RetryConfig,
    ) -> Result<Self, StorageError> {
        std::fs::create_dir_all(data_dir)?;
        // Tighten the directory before the database file exists. Source tokens
        // are stored in that file in plaintext.
        restrict_data_dir(data_dir)?;
        let db_path = data_dir.join(DB_FILE);
        // SQLite creates WAL and SHM with the database file's mode. Set 0600
        // before the connection exists, and tighten sidecars already on disk.
        ensure_private_database_file(&db_path)?;
        restrict_sqlite_files(&db_path)?;
        {
            let mut conn = Connection::open(&db_path)?;
            conn.busy_timeout(retry.busy_timeout)?;
            conn.execute_batch(
                "PRAGMA journal_mode = WAL;
                 PRAGMA foreign_keys = ON;
                 PRAGMA synchronous = NORMAL;",
            )?;
            // The first write creates WAL and SHM. Restrict them before the
            // schema write and before any source token is stored.
            prepare_private_sidecars(&conn, &db_path)?;
            conn.execute_batch(SCHEMA)?;
            ensure_source_status_columns(&conn)?;
            ensure_item_content_hash(&conn)?;
            // A restart loses every open long-poll, so no source is online
            // until its Rinnsal reconnects.
            conn.execute("UPDATE sources SET online = 0", [])?;
            let descriptor = search.model_descriptor();
            if descriptor.id.is_empty()
                || descriptor.dimension == 0
                || descriptor.cosine_cutoff <= 0.0
            {
                return Err(StorageError::Search(SearchError::InvalidDocument(
                    "search core returned an invalid model descriptor".to_string(),
                )));
            }
            let tx = conn.transaction()?;
            search.initialize(&tx)?;
            tx.commit()?;
            restrict_sqlite_files(&db_path)?;
        }
        Ok(Self {
            db_path: db_path.clone(),
            read_pool: ConnectionPool::new(db_path.clone(), true, retry.busy_timeout),
            write_pool: ConnectionPool::new(db_path, false, retry.busy_timeout),
            retry,
            search,
            pending_metrics: Mutex::new(PendingMetrics::default()),
            metric_flush_lock: Mutex::new(()),
        })
    }

    /// Runs a read-only operation against a consistent WAL snapshot from a
    /// dedicated read connection. Busy errors are retried.
    fn with_read<T>(
        &self,
        mut op: impl FnMut(&Connection) -> Result<T, StorageError>,
    ) -> Result<T, StorageError> {
        let mut conn = self.read_pool.checkout()?;
        run_with_busy_retry(&mut conn, self.retry, |conn| {
            let result = {
                let tx = conn.transaction_with_behavior(TransactionBehavior::Deferred)?;
                op(&tx)
            };
            result
        })
    }

    /// Runs a write operation on a writer connection, retrying the whole
    /// operation when SQLite reports the database busy.
    fn with_write<T>(
        &self,
        mut op: impl FnMut(&mut Connection) -> Result<T, StorageError>,
    ) -> Result<T, StorageError> {
        let mut conn = self.write_pool.checkout()?;
        let db_path = self.db_path.clone();
        run_with_busy_retry(&mut conn, self.retry, |conn| {
            prepare_private_sidecars(conn, &db_path)?;
            op(conn)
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

        self.with_write(|conn| {
            let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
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
            Ok(())
        })?;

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
        self.with_read(|conn| {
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
                    let sources = load_approved_sources(conn, registration_id)?;
                    Ok(RegistrationAnswer::Approved(sources))
                }
                other => Err(StorageError::Validation(format!(
                    "unknown registration status {other}"
                ))),
            }
        })
    }

    /// Checks that `token` is a valid source token for exactly `source_id`.
    pub fn authorize_source(&self, source_id: &str, token: &str) -> Result<(), StorageError> {
        self.with_read(|conn| {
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
        })
    }

    /// The source that owns `token`, if any.
    ///
    /// Search names no source in its path, so its token check needs the owner
    /// rather than a pass/fail against one source (REQ-67).
    pub fn source_of_token(&self, token: &str) -> Result<Option<String>, StorageError> {
        self.with_read(|conn| {
            Ok(conn
                .query_row(
                    "SELECT id FROM sources WHERE token = ?1",
                    params![token],
                    |row| row.get(0),
                )
                .optional()?)
        })
    }

    /// Marks a source online and records the current time as last seen.
    pub fn mark_source_online(&self, source_id: &str) -> Result<(), StorageError> {
        self.with_write(|conn| {
            let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
            tx.execute(
                "UPDATE sources SET online = 1, last_seen = ?2 WHERE id = ?1",
                params![source_id, unix_now()],
            )?;
            tx.commit()?;
            Ok(())
        })
    }

    /// Marks a source offline and records the current time as last seen.
    pub fn mark_source_offline(&self, source_id: &str) -> Result<(), StorageError> {
        self.with_write(|conn| {
            let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
            tx.execute(
                "UPDATE sources SET online = 0, last_seen = ?2 WHERE id = ?1",
                params![source_id, unix_now()],
            )?;
            tx.commit()?;
            Ok(())
        })
    }

    /// Records source activity without changing its online state.
    pub fn touch_source(&self, source_id: &str) -> Result<(), StorageError> {
        self.with_write(|conn| {
            let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
            tx.execute(
                "UPDATE sources SET last_seen = ?2 WHERE id = ?1",
                params![source_id, unix_now()],
            )?;
            tx.commit()?;
            Ok(())
        })
    }

    /// Lists pending registrations with their proposed sources for the admin UI.
    pub fn pending_registrations(&self) -> Result<Vec<PendingRegistration>, StorageError> {
        self.with_read(|conn| {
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
        })
    }

    /// Approves a pending registration, optionally applying edits first, and creates
    /// one source with its own token per proposed source.
    pub fn approve_registration(
        &self,
        registration_id: &str,
        edits: &[SourceEdit],
    ) -> Result<Vec<ApprovedSource>, StorageError> {
        self.with_write(|conn| {
            let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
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
        })
    }

    /// Denies a pending registration, optionally applying edits first.
    pub fn deny_registration(
        &self,
        registration_id: &str,
        edits: &[SourceEdit],
    ) -> Result<(), StorageError> {
        self.with_write(|conn| {
            let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
            require_pending(&tx, registration_id)?;
            apply_edits(&tx, registration_id, edits)?;
            tx.execute(
                "UPDATE registrations SET status = 'denied', decided_at = ?2 WHERE id = ?1",
                params![registration_id, unix_now()],
            )?;
            tx.commit()?;
            Ok(())
        })
    }

    /// Revokes one approved Rinnsal: deletes all its sources, their items,
    /// indexed documents/chunks and tokens, and the registration itself, in one
    /// host transaction. Returns the revoked source ids. The Rinnsal may
    /// register again afterwards.
    pub fn revoke_registration(&self, registration_id: &str) -> Result<Vec<String>, StorageError> {
        self.with_write(|conn| {
            let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
            let status: Option<String> = tx
                .query_row(
                    "SELECT status FROM registrations WHERE id = ?1",
                    params![registration_id],
                    |row| row.get(0),
                )
                .optional()?;
            match status.as_deref() {
                None => return Err(StorageError::NotFound),
                Some("approved") => {}
                Some(_) => return Err(StorageError::Conflict),
            }

            let source_ids: Vec<String> = {
                let mut stmt = tx.prepare(
                    "SELECT id FROM sources WHERE registration_id = ?1 ORDER BY position, id",
                )?;
                let rows = stmt
                    .query_map(params![registration_id], |row| row.get(0))?
                    .collect::<Result<Vec<String>, _>>()?;
                rows
            };
            for source_id in &source_ids {
                self.search.delete_source(&tx, source_id)?;
                tx.execute("DELETE FROM items WHERE source_id = ?1", params![source_id])?;
                tx.execute("DELETE FROM sources WHERE id = ?1", params![source_id])?;
            }
            tx.execute(
                "DELETE FROM registrations WHERE id = ?1",
                params![registration_id],
            )?;
            tx.commit()?;
            Ok(source_ids)
        })
    }

    /// Revokes one source of an approved Rinnsal: deletes only that source's
    /// items, indexed documents/chunks and token in one host transaction.
    pub fn revoke_source(&self, source_id: &str) -> Result<(), StorageError> {
        self.with_write(|conn| {
            let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
            let exists: Option<i64> = tx
                .query_row(
                    "SELECT 1 FROM sources WHERE id = ?1",
                    params![source_id],
                    |row| row.get(0),
                )
                .optional()?;
            if exists.is_none() {
                return Err(StorageError::SourceNotFound);
            }
            self.search.delete_source(&tx, source_id)?;
            tx.execute("DELETE FROM items WHERE source_id = ?1", params![source_id])?;
            tx.execute("DELETE FROM sources WHERE id = ?1", params![source_id])?;
            tx.commit()?;
            Ok(())
        })
    }

    /// Delivers an item for one source in one transaction: creates a new item
    /// or rewrites the stored one. A PUT of the version the pond already stores
    /// is a refresh in place, never a removal first: the item's names, custom
    /// fields and locator are written and its text, format, title and stored
    /// `content_hash` stay as they are (REQ-17, REQ-120).
    pub fn put_item(
        &self,
        source_id: &str,
        external_id: &str,
        input: ItemInput,
    ) -> Result<PutItemOutcome, StorageError> {
        validate_item_input(&input)?;

        enum Attempt {
            Unchanged(Box<StoredItem>),
            Refreshed(Box<StoredItem>),
            Created,
            Updated,
        }

        let attempt = self.with_write(|conn| {
            let existing: Option<(String, Option<i64>)> = conn
                .query_row(
                    "SELECT version, doc_id FROM items WHERE source_id = ?1 AND external_id = ?2",
                    params![source_id, external_id],
                    |row| Ok((row.get(0)?, row.get(1)?)),
                )
                .optional()?;

            validate_parent(conn, source_id, external_id, &input)?;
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

            let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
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
                    // The version is repeated: the names and the locator are
                    // refreshed in this transaction, and the item is committed
                    // as it is when the PUT changed nothing, so neither the
                    // item nor its chunks are ever absent.
                    let stored = load_item(&tx, source_id, external_id)?
                        .ok_or(StorageError::ItemNotFound)?;
                    let refreshed = self.refresh_same_version(&tx, &stored, &input)?;
                    tx.commit()?;
                    return Ok(match refreshed {
                        Refresh::Refreshed(item) => Attempt::Refreshed(item),
                        Refresh::Unchanged => Attempt::Unchanged(Box::new(stored)),
                    });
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

            let mut document = prepared;
            document.replace_doc_id = existing_doc_id.map(CoreDocId);
            let doc_id = self.search.store(&tx, &document)?;
            let changed_at = unix_now_ms();

            if is_new {
                tx.execute(
                    "INSERT INTO items (
                        source_id, external_id, version, format, text, title, author, date,
                        date_key, container, tags_json, privacy, role, parent, locator,
                        content_hash, fields_json, doc_id, updated_at
                     ) VALUES (
                        ?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15,
                        ?16, ?17, ?18, ?19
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
                        input.content_hash,
                        fields_json,
                        doc_id.0,
                        unix_now(),
                    ],
                )?;
            } else {
                let updated = tx.execute(
                    "UPDATE items SET
                        version = ?3, format = ?4, text = ?5, title = ?6, author = ?7,
                        date = ?8, date_key = ?9, container = ?10, tags_json = ?11,
                        privacy = ?12, role = ?13, parent = ?14, locator = ?15,
                        content_hash = ?16, fields_json = ?17, doc_id = ?18, updated_at = ?19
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
                        input.content_hash,
                        fields_json,
                        doc_id.0,
                        unix_now()
                    ],
                )?;
                if updated == 0 {
                    return Err(StorageError::ItemNotFound);
                }
            }
            tx.execute(
                "UPDATE sources SET last_item_change = ?2 WHERE id = ?1",
                params![source_id, changed_at],
            )?;
            tx.commit()?;
            Ok(if is_new {
                Attempt::Created
            } else {
                Attempt::Updated
            })
        })?;

        if let Attempt::Unchanged(item) = attempt {
            return Ok(PutItemOutcome::Unchanged(*item));
        }
        if let Attempt::Refreshed(item) = attempt {
            return Ok(PutItemOutcome::Refreshed(item));
        }
        let is_new = matches!(attempt, Attempt::Created);
        let item = stored_item(source_id, external_id, input);
        Ok(if is_new {
            PutItemOutcome::Created(item)
        } else {
            PutItemOutcome::Updated(item)
        })
    }

    /// Refreshes a stored item whose version the PUT repeats, in the PUT's own
    /// transaction, so the item is never absent.
    ///
    /// The names and the locator are mutable at an unchanged version: a
    /// correspondent, tag, storage path or document type can be renamed or
    /// removed without the archive's `modified` moving, and the locator moves
    /// when the Rinnsal's base URL changes. A document type is a custom field
    /// (REQ-49), so the custom fields are names too. So `author`, `container`,
    /// `tags`, `locator` and `fields` take the PUT's values. `text`, `format`,
    /// `title`, `date`, `privacy`, `role` and `parent` keep their stored values,
    /// and so does a stored `content_hash`: a Rinnsal that re-delivers a whole
    /// item at an unchanged version must not undo the hash a patch stored
    /// (REQ-120). A PUT that changes none of these writes nothing, so
    /// `updated_at` and the source's change stamp do not move either.
    fn refresh_same_version(
        &self,
        tx: &rusqlite::Transaction<'_>,
        stored: &StoredItem,
        input: &ItemInput,
    ) -> Result<Refresh, StorageError> {
        let tags_json = serde_json::to_string(&input.tags)
            .map_err(|err| StorageError::Validation(err.to_string()))?;
        let fields_json = serde_json::to_string(&input.fields)
            .map_err(|err| StorageError::Validation(err.to_string()))?;
        let stored_tags_json = serde_json::to_string(&stored.tags)
            .map_err(|err| StorageError::Validation(err.to_string()))?;
        let stored_fields_json = serde_json::to_string(&stored.fields)
            .map_err(|err| StorageError::Validation(err.to_string()))?;
        let names_unchanged = stored.author == input.author
            && stored.container == input.container
            && stored_tags_json == tags_json
            && stored.locator == input.locator
            && stored_fields_json == fields_json;
        if names_unchanged {
            return Ok(Refresh::Unchanged);
        }
        tx.execute(
            "UPDATE items SET
                author = ?3, container = ?4, tags_json = ?5, locator = ?6,
                fields_json = ?7, updated_at = ?8
             WHERE source_id = ?1 AND external_id = ?2",
            params![
                stored.source_id,
                stored.external_id,
                input.author,
                input.container,
                tags_json,
                input.locator,
                fields_json,
                unix_now()
            ],
        )?;
        tx.execute(
            "UPDATE sources SET last_item_change = ?2 WHERE id = ?1",
            params![stored.source_id, unix_now_ms()],
        )?;
        let refreshed = load_item(tx, &stored.source_id, &stored.external_id)?
            .ok_or(StorageError::ItemNotFound)?;
        Ok(Refresh::Refreshed(Box::new(refreshed)))
    }

    /// Applies a partial update to one stored item. Absent attributes keep
    /// their stored value, `fields` merges one level, and an unknown item is
    /// never created. `text`, `format` and `title` rebuild the chunks; every
    /// other attribute leaves the text and the chunks as stored.
    pub fn patch_item(
        &self,
        source_id: &str,
        external_id: &str,
        patch: ItemPatch,
    ) -> Result<StoredItem, StorageError> {
        self.with_write(|conn| {
            let current =
                load_item(conn, source_id, external_id)?.ok_or(StorageError::ItemNotFound)?;
            if patch.is_empty() {
                return Ok(current);
            }
            let merged = merge_patch(&current, &patch);
            validate_patch(conn, source_id, external_id, &current, &merged)?;
            // Chunking and embedding happen outside the write transaction.
            let prepared = if patch.rebuilds_chunks() {
                let doc_id = load_item_doc_id(conn, source_id, external_id)?;
                Some((
                    rebuild_key(&merged),
                    self.search
                        .prepare(&index_document(source_id, &merged, doc_id))?,
                ))
            } else {
                None
            };

            let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
            let (current, current_doc_id) = load_item_with_doc(&tx, source_id, external_id)?
                .ok_or(StorageError::ItemNotFound)?;
            let merged = merge_patch(&current, &patch);
            validate_patch(&tx, source_id, external_id, &current, &merged)?;
            let doc_id = if patch.rebuilds_chunks() {
                let mut document = match prepared {
                    Some((ref key, ref document)) if *key == rebuild_key(&merged) => {
                        document.clone()
                    }
                    _ => {
                        self.search
                            .prepare(&index_document(source_id, &merged, current_doc_id))?
                    }
                };
                document.replace_doc_id = current_doc_id.map(CoreDocId);
                Some(self.search.store(&tx, &document)?.0)
            } else {
                current_doc_id
            };

            let tags_json = serde_json::to_string(&merged.tags)
                .map_err(|err| StorageError::Validation(err.to_string()))?;
            let fields_json = serde_json::to_string(&merged.fields)
                .map_err(|err| StorageError::Validation(err.to_string()))?;
            let date_key = merged
                .date
                .as_deref()
                .and_then(crate::date::normalize_iso8601_utc);
            let updated = tx.execute(
                "UPDATE items SET
                    version = ?3, format = ?4, text = ?5, title = ?6, author = ?7,
                    date = ?8, date_key = ?9, container = ?10, tags_json = ?11,
                    privacy = ?12, role = ?13, parent = ?14, locator = ?15,
                    content_hash = ?16, fields_json = ?17, doc_id = ?18, updated_at = ?19
                 WHERE source_id = ?1 AND external_id = ?2",
                params![
                    source_id,
                    external_id,
                    merged.version,
                    merged.format,
                    merged.text,
                    merged.title,
                    merged.author,
                    merged.date,
                    date_key,
                    merged.container,
                    tags_json,
                    merged.privacy,
                    merged.role,
                    merged.parent,
                    merged.locator,
                    merged.content_hash,
                    fields_json,
                    doc_id,
                    unix_now()
                ],
            )?;
            if updated == 0 {
                return Err(StorageError::ItemNotFound);
            }
            tx.execute(
                "UPDATE sources SET last_item_change = ?2 WHERE id = ?1",
                params![source_id, unix_now_ms()],
            )?;
            tx.commit()?;
            Ok(stored_item(source_id, external_id, merged))
        })
    }

    /// Reads one stored item by source and external id.
    pub fn get_item(&self, source_id: &str, external_id: &str) -> Result<StoredItem, StorageError> {
        self.with_read(|conn| {
            load_item(conn, source_id, external_id)?.ok_or(StorageError::ItemNotFound)
        })
    }

    /// Lists one source's items, without `text` or `format`, in id order,
    /// starting just after `after` when given and returning at most `limit`
    /// entries.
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
        self.with_read(|conn| {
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
                "SELECT external_id, version, title, author, date, container,
                        tags_json, privacy, role, parent, locator, content_hash, fields_json
                 FROM items
                 WHERE source_id = ?1 AND (?2 IS NULL OR external_id > ?2 COLLATE BINARY)
                 ORDER BY external_id COLLATE BINARY
                 LIMIT ?3",
            )?;
            let rows = stmt
                .query_map(params![source_id, after, limit as i64], |row| {
                    let tags_json: String = row.get(6)?;
                    let fields_json: String = row.get(12)?;
                    Ok(ItemSummary {
                        id: row.get(0)?,
                        version: row.get(1)?,
                        title: row.get(2)?,
                        author: row.get(3)?,
                        date: row.get(4)?,
                        container: row.get(5)?,
                        tags: serde_json::from_str(&tags_json).unwrap_or_default(),
                        privacy: row.get(7)?,
                        role: row.get(8)?,
                        parent: row.get(9)?,
                        locator: row.get(10)?,
                        content_hash: row.get(11)?,
                        fields: serde_json::from_str(&fields_json).unwrap_or_default(),
                    })
                })?
                .collect::<Result<Vec<_>, _>>()?;
            Ok(rows)
        })
    }

    /// Lists the items that carry the same content hash as one item, across
    /// every source, the queried item among them. [`ContentHash`] accepts 64
    /// hex characters and compares them in lowercase. A missing hash, or any
    /// other stored value, is not a copies key, so the read answers with the
    /// item alone. The list is computed for the request; nothing is written,
    /// and the stored value is not rewritten (REQ-122).
    pub fn item_copies(
        &self,
        source_id: &str,
        external_id: &str,
    ) -> Result<Vec<ItemCopy>, StorageError> {
        self.with_read(|conn| {
            let item =
                load_item(conn, source_id, external_id)?.ok_or(StorageError::ItemNotFound)?;
            let Some(key) = item
                .content_hash
                .as_deref()
                .and_then(ContentHash::recognize)
            else {
                // A missing hash, or a value that is not 64 hex characters,
                // is not a copies key.
                return Ok(vec![ItemCopy {
                    source: item.source_id,
                    kind: source_kind(conn, source_id)?,
                    id: item.external_id,
                    title: item.title,
                    locator: item.locator,
                    parent: item.parent,
                }]);
            };
            // Letter case and the hex check are the recognizer's decision, so
            // this cannot be the indexed equality on the stored text.
            let mut stmt = conn.prepare(
                "SELECT s.id, s.kind, i.external_id, i.title, i.locator, i.parent, i.content_hash
                 FROM items i
                 JOIN sources s ON s.id = i.source_id
                 ORDER BY s.id COLLATE BINARY, i.external_id COLLATE BINARY",
            )?;
            let rows = stmt.query_map([], |row| {
                Ok((
                    ItemCopy {
                        source: row.get(0)?,
                        kind: row.get(1)?,
                        id: row.get(2)?,
                        title: row.get(3)?,
                        locator: row.get(4)?,
                        parent: row.get(5)?,
                    },
                    row.get::<_, Option<String>>(6)?,
                ))
            })?;
            let mut copies = Vec::new();
            for row in rows {
                let (copy, hash) = row?;
                if hash.as_deref().and_then(ContentHash::recognize).as_ref() == Some(&key) {
                    copies.push(copy);
                }
            }
            Ok(copies)
        })
    }

    /// Removes one item and all descendants that name it as `parent`, together
    /// with their indexed chunks, in one host transaction. An unknown id is a
    /// no-op.
    pub fn delete_item(&self, source_id: &str, external_id: &str) -> Result<(), StorageError> {
        self.with_write(|conn| {
            let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;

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
            if !doomed.is_empty() {
                tx.execute(
                    "UPDATE sources SET last_item_change = ?2 WHERE id = ?1",
                    params![source_id, unix_now_ms()],
                )?;
            }
            tx.commit()?;
            Ok(())
        })
    }

    /// Runs a grouped search through the search core and hydrates each hit with
    /// the item's Hausteich-owned metadata.
    pub fn search(&self, request: &SearchRequest) -> Result<Vec<SearchHit>, StorageError> {
        self.with_read(|conn| {
            let SearchResults { hits } = self.search.search(conn, request)?;
            let mut result = Vec::with_capacity(hits.len());
            for hit in hits {
                let item: Option<StoredItem> = conn
                    .query_row(
                        &format!("SELECT {ITEM_COLUMNS} FROM items WHERE doc_id = ?1"),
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
        })
    }

    /// Records one completed search without persisting query text. The write
    /// uses a zero-wait attempt so a search never stalls behind an unrelated
    /// write transaction; unsaved deltas are flushed by the dashboard or a
    /// later write.
    pub fn record_search(&self, latency: Duration) -> Result<(), StorageError> {
        let micros = u64::try_from(latency.as_micros()).unwrap_or(u64::MAX);
        {
            let mut pending = self.pending_metrics.lock().expect("metrics mutex poisoned");
            pending.search_count = pending.search_count.saturating_add(1);
            pending.search_latency_micros = pending.search_latency_micros.saturating_add(micros);
        }
        self.try_flush_metrics()
    }

    /// Records one failed authentication attempt.
    pub fn record_failed_auth(&self) -> Result<(), StorageError> {
        {
            let mut pending = self.pending_metrics.lock().expect("metrics mutex poisoned");
            pending.failed_auth_attempts = pending.failed_auth_attempts.saturating_add(1);
        }
        self.try_flush_metrics()
    }

    fn pending_metrics_snapshot(&self) -> PendingMetrics {
        *self.pending_metrics.lock().expect("metrics mutex poisoned")
    }

    fn subtract_pending_metrics(&self, snapshot: &PendingMetrics) {
        let mut pending = self.pending_metrics.lock().expect("metrics mutex poisoned");
        pending.saturating_sub(snapshot);
    }

    fn try_flush_metrics(&self) -> Result<(), StorageError> {
        let Ok(_flush_guard) = self.metric_flush_lock.try_lock() else {
            return Ok(());
        };
        let snapshot = self.pending_metrics_snapshot();
        if snapshot.is_empty() {
            return Ok(());
        }
        let mut conn = self.write_pool.checkout()?;
        restrict_sqlite_files(&self.db_path)?;
        conn.busy_timeout(Duration::from_millis(1))?;
        let result = (|| -> Result<(), StorageError> {
            let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
            apply_metrics(&tx, &snapshot)?;
            tx.commit()?;
            Ok(())
        })();
        let restore = conn.busy_timeout(self.retry.busy_timeout);
        if let Err(err) = restore {
            return Err(err.into());
        }
        match result {
            Ok(()) => {
                self.subtract_pending_metrics(&snapshot);
                Ok(())
            }
            Err(err) if is_busy_error(&err) => Ok(()),
            Err(err) => Err(err),
        }
    }

    /// Persists any in-memory metric deltas before the dashboard reads SQLite.
    fn flush_pending_metrics(&self) -> Result<(), StorageError> {
        let _flush_guard = self
            .metric_flush_lock
            .lock()
            .expect("metrics mutex poisoned");
        let snapshot = self.pending_metrics_snapshot();
        if snapshot.is_empty() {
            return Ok(());
        }
        self.with_write(|conn| {
            let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
            apply_metrics(&tx, &snapshot)?;
            tx.commit()?;
            Ok(())
        })?;
        self.subtract_pending_metrics(&snapshot);
        Ok(())
    }

    /// Reads the data shown on the admin dashboard: registered Rinnsale with
    /// their sources, online/last-seen state, item/chunk counts, last item
    /// change, aggregate metrics and the total SQLite size (main file plus WAL).
    pub fn dashboard(&self) -> Result<DashboardData, StorageError> {
        self.flush_pending_metrics()?;
        let search = Arc::clone(&self.search);
        let (rinnsale, search_count, search_total_latency_micros, failed_auth_attempts) =
            self.with_read(|conn| {
                let chunk_counts = search.chunk_counts(conn)?;
                let mut registration_stmt = conn.prepare(
                    "SELECT id, name FROM registrations
                     WHERE status = 'approved' ORDER BY created_at, id",
                )?;
                let registrations: Vec<(String, String)> = registration_stmt
                    .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))?
                    .collect::<Result<Vec<_>, _>>()?;
                drop(registration_stmt);

                let mut rinnsale = Vec::with_capacity(registrations.len());
                for (registration_id, name) in registrations {
                    let mut source_stmt = conn.prepare(
                        "SELECT s.id, s.name, s.kind, s.online, s.last_seen,
                                (SELECT COUNT(*) FROM items i WHERE i.source_id = s.id),
                                COALESCE(
                                    s.last_item_change,
                                    (SELECT MAX(i.updated_at) * 1000 FROM items i WHERE i.source_id = s.id)
                                )
                         FROM sources s
                         WHERE s.registration_id = ?1
                         ORDER BY s.position, s.id",
                    )?;
                    let sources: Vec<DashboardSource> = source_stmt
                        .query_map(params![registration_id], |row| {
                            Ok(DashboardSource {
                                id: row.get(0)?,
                                name: row.get(1)?,
                                kind: row.get(2)?,
                                online: row.get::<_, i64>(3)? != 0,
                                last_seen: row.get(4)?,
                                item_count: row.get::<_, i64>(5)? as u64,
                                chunk_count: 0,
                                last_item_change_ms: row.get(6)?,
                            })
                        })?
                        .map(|row| {
                            let mut source = row?;
                            source.chunk_count =
                                chunk_counts.get(&source.id).copied().unwrap_or(0);
                            Ok(source)
                        })
                        .collect::<Result<Vec<_>, rusqlite::Error>>()?;
                    rinnsale.push(DashboardRinnsal {
                        registration_id,
                        name,
                        sources,
                    });
                }

                let metrics = load_metrics(conn)?;
                Ok((
                    rinnsale,
                    metrics.search_count,
                    metrics.search_latency_micros,
                    metrics.failed_auth_attempts,
                ))
            })?;
        let database_size_bytes = self.database_size_bytes()?;
        Ok(DashboardData {
            rinnsale,
            database_size_bytes,
            search_count,
            search_total_latency_micros,
            failed_auth_attempts,
        })
    }

    fn database_size_bytes(&self) -> Result<u64, StorageError> {
        let mut total = sqlite_file_size(&self.db_path)?;
        total = total.saturating_add(sqlite_file_size(&sqlite_sidecar(&self.db_path, "-wal"))?);
        Ok(total)
    }
}

fn sqlite_sidecar(db_path: &Path, suffix: &str) -> PathBuf {
    let mut name = db_path.as_os_str().to_os_string();
    name.push(suffix);
    PathBuf::from(name)
}

/// `create_dir_all` uses the process umask, so a new directory is `0755` under
/// umask `022`. The data directory contains plaintext source tokens.
fn restrict_data_dir(data_dir: &Path) -> Result<(), StorageError> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(data_dir, std::fs::Permissions::from_mode(0o700))?;
    }
    #[cfg(not(unix))]
    {
        let _ = data_dir;
    }
    Ok(())
}

/// Creates a new database as `0600`, or tightens an existing one before SQLite
/// copies that mode onto WAL and SHM files it creates later.
fn ensure_private_database_file(db_path: &Path) -> Result<(), StorageError> {
    #[cfg(unix)]
    {
        use std::io::ErrorKind;
        use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
        match std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(db_path)
        {
            Ok(_) => Ok(()),
            Err(err) if err.kind() == ErrorKind::AlreadyExists => {
                std::fs::set_permissions(db_path, std::fs::Permissions::from_mode(0o600))?;
                Ok(())
            }
            Err(err) => Err(err.into()),
        }
    }
    #[cfg(not(unix))]
    {
        let _ = db_path;
        Ok(())
    }
}

/// Sets mode `0600` on the database, WAL and SHM files when they exist.
/// Other files in the directory, including the TLS key, are left unchanged.
fn restrict_sqlite_files(db_path: &Path) -> Result<(), StorageError> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let wal = sqlite_sidecar(db_path, "-wal");
        let shm = sqlite_sidecar(db_path, "-shm");
        for path in [db_path, wal.as_path(), shm.as_path()] {
            match std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600)) {
                Ok(()) => {}
                Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
                Err(err) => return Err(err.into()),
            }
        }
    }
    #[cfg(not(unix))]
    {
        let _ = db_path;
    }
    Ok(())
}

#[cfg(unix)]
fn sqlite_sidecars_present(db_path: &Path) -> bool {
    sqlite_sidecar(db_path, "-wal").exists() && sqlite_sidecar(db_path, "-shm").exists()
}

/// Creates missing WAL and SHM files, then restricts every SQLite file.
/// Call this before storing a source token: SQLite creates the sidecars on
/// the first write, not when the connection is opened.
fn prepare_private_sidecars(conn: &Connection, db_path: &Path) -> Result<(), StorageError> {
    #[cfg(unix)]
    {
        if conn.is_autocommit() && !sqlite_sidecars_present(db_path) {
            conn.execute_batch("BEGIN IMMEDIATE; COMMIT;")?;
        }
        restrict_sqlite_files(db_path)?;
    }
    #[cfg(not(unix))]
    {
        let _ = (conn, db_path);
    }
    Ok(())
}

fn sqlite_file_size(path: &Path) -> Result<u64, StorageError> {
    match std::fs::metadata(path) {
        Ok(metadata) => Ok(metadata.len()),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(0),
        Err(err) => Err(err.into()),
    }
}

fn apply_metrics(conn: &Connection, snapshot: &PendingMetrics) -> Result<(), rusqlite::Error> {
    add_metric(conn, "search_count", snapshot.search_count)?;
    add_metric(
        conn,
        "search_latency_micros",
        snapshot.search_latency_micros,
    )?;
    add_metric(conn, "failed_auth_attempts", snapshot.failed_auth_attempts)?;
    Ok(())
}

fn add_metric(conn: &Connection, name: &str, value: u64) -> Result<(), rusqlite::Error> {
    if value == 0 {
        return Ok(());
    }
    let value = i64::try_from(value).unwrap_or(i64::MAX);
    conn.execute(
        "INSERT INTO metrics (name, value) VALUES (?1, ?2)
         ON CONFLICT(name) DO UPDATE SET value = value + excluded.value",
        params![name, value],
    )?;
    Ok(())
}

fn load_metrics(conn: &Connection) -> Result<PendingMetrics, StorageError> {
    let mut metrics = PendingMetrics::default();
    let mut stmt = conn.prepare("SELECT name, value FROM metrics")?;
    let rows = stmt.query_map([], |row| {
        Ok((row.get::<_, String>(0)?, row.get::<_, i64>(1)?))
    })?;
    for row in rows {
        let (name, value) = row?;
        let value = u64::try_from(value).unwrap_or(0);
        match name.as_str() {
            "search_count" => metrics.search_count = value,
            "search_latency_micros" => metrics.search_latency_micros = value,
            "failed_auth_attempts" => metrics.failed_auth_attempts = value,
            _ => {}
        }
    }
    Ok(metrics)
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
    if !columns.iter().any(|column| column == "last_item_change") {
        conn.execute_batch("ALTER TABLE sources ADD COLUMN last_item_change INTEGER")?;
    }
    Ok(())
}

/// Adds `content_hash` to a database written before it existed, and its index.
/// A mail attachment's version already is the SHA-256 of its decoded bytes, and
/// a folder file's is the SHA-256 of its bytes, so the migration fills in that
/// same value (REQ-104, REQ-43, REQ-120). A mailbox message's version is a
/// function of its folder, not of its bytes, so it keeps no hash here and receives
/// it by patch the next time its body is read.
fn ensure_item_content_hash(conn: &Connection) -> Result<(), rusqlite::Error> {
    let mut stmt = conn.prepare("PRAGMA table_info(items)")?;
    let columns: Vec<String> = stmt
        .query_map([], |row| row.get::<_, String>(1))?
        .collect::<Result<Vec<_>, _>>()?;
    drop(stmt);
    if !columns.iter().any(|column| column == "content_hash") {
        conn.execute_batch("ALTER TABLE items ADD COLUMN content_hash TEXT")?;
        conn.execute(
            "UPDATE items SET content_hash = version WHERE role = 'attachment'",
            [],
        )?;
    }
    // The schema batch runs before this column can be added to an older
    // database, so the index is created here, on every open.
    conn.execute_batch("CREATE INDEX IF NOT EXISTS items_content_hash ON items(content_hash)")?;
    Ok(())
}

const ITEM_COLUMNS: &str = "source_id, external_id, version, format, text, title, author, \
                            date, container, tags_json, privacy, role, parent, locator, \
                            content_hash, fields_json";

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

/// The kind of one registered source: `mail`, `file` or `document`.
fn source_kind(conn: &Connection, source_id: &str) -> Result<String, StorageError> {
    conn.query_row(
        "SELECT kind FROM sources WHERE id = ?1",
        params![source_id],
        |row| row.get(0),
    )
    .optional()?
    .ok_or(StorageError::SourceNotFound)
}

fn load_item_doc_id(
    conn: &Connection,
    source_id: &str,
    external_id: &str,
) -> Result<Option<i64>, StorageError> {
    Ok(conn
        .query_row(
            "SELECT doc_id FROM items WHERE source_id = ?1 AND external_id = ?2",
            params![source_id, external_id],
            |row| row.get(0),
        )
        .optional()?
        .flatten())
}

fn load_item_with_doc(
    conn: &Connection,
    source_id: &str,
    external_id: &str,
) -> Result<Option<(StoredItem, Option<i64>)>, StorageError> {
    let Some(item) = load_item(conn, source_id, external_id)? else {
        return Ok(None);
    };
    let doc_id = load_item_doc_id(conn, source_id, external_id)?;
    Ok(Some((item, doc_id)))
}

/// The attributes whose patch rebuilds the chunks. Two merges with the same key
/// cut the same document, so a prepared document can be reused.
fn rebuild_key(input: &ItemInput) -> (String, Option<String>, String) {
    (
        input.format.clone(),
        input.title.clone(),
        input.text.clone(),
    )
}

fn index_document(
    source_id: &str,
    input: &ItemInput,
    replace_doc_id: Option<i64>,
) -> IndexDocument {
    IndexDocument {
        source: source_id.to_string(),
        format: input.format.clone(),
        title: input.title.clone(),
        text: input.text.clone(),
        replace_doc_id: replace_doc_id.map(CoreDocId),
    }
}

fn row_to_item(row: &rusqlite::Row<'_>) -> rusqlite::Result<StoredItem> {
    let tags_json: String = row.get(9)?;
    let fields_json: String = row.get(15)?;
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
        content_hash: row.get(14)?,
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

fn validate_patch(
    conn: &Connection,
    source_id: &str,
    external_id: &str,
    current: &StoredItem,
    merged: &ItemInput,
) -> Result<(), StorageError> {
    validate_item_input(merged)?;
    if current.role.as_deref() == Some("attachment") && merged.role.as_deref() != Some("attachment")
    {
        return Err(StorageError::Validation(
            "an attachment item must keep the attachment role and a parent".to_string(),
        ));
    }
    validate_parent(conn, source_id, external_id, merged)
}

fn merge_patch(current: &StoredItem, patch: &ItemPatch) -> ItemInput {
    let mut fields = current.fields.clone();
    if let Some(patch_fields) = &patch.fields {
        for (key, value) in patch_fields {
            fields.insert(key.clone(), value.clone());
        }
    }
    ItemInput {
        version: patch
            .version
            .clone()
            .unwrap_or_else(|| current.version.clone()),
        format: patch
            .format
            .clone()
            .unwrap_or_else(|| current.format.clone()),
        text: patch.text.clone().unwrap_or_else(|| current.text.clone()),
        title: patch.title.clone().or_else(|| current.title.clone()),
        author: patch.author.clone().or_else(|| current.author.clone()),
        date: patch.date.clone().or_else(|| current.date.clone()),
        container: patch
            .container
            .clone()
            .or_else(|| current.container.clone()),
        tags: patch.tags.clone().unwrap_or_else(|| current.tags.clone()),
        privacy: patch
            .privacy
            .clone()
            .unwrap_or_else(|| current.privacy.clone()),
        role: patch.role.clone().or_else(|| current.role.clone()),
        parent: patch.parent.clone().or_else(|| current.parent.clone()),
        locator: patch.locator.clone().or_else(|| current.locator.clone()),
        content_hash: patch
            .content_hash
            .clone()
            .or_else(|| current.content_hash.clone()),
        fields,
    }
}

fn stored_item(source_id: &str, external_id: &str, input: ItemInput) -> StoredItem {
    StoredItem {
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
        content_hash: input.content_hash,
        fields: input.fields,
    }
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
        validate_source_name(&edit.name)?;
        let updated = tx.execute(
            "UPDATE registration_sources SET name = ?3
             WHERE registration_id = ?1 AND position = ?2",
            params![registration_id, edit.position, edit.name.trim()],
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
    validate_source_name(name)?;
    match kind {
        "mail" | "file" | "document" => Ok(()),
        other => Err(StorageError::Validation(format!(
            "unknown source kind {other:?}; expected mail, file or document"
        ))),
    }
}

fn validate_source_name(name: &str) -> Result<(), StorageError> {
    if name.trim().is_empty() {
        return Err(StorageError::Validation(
            "source name must not be empty".to_string(),
        ));
    }
    Ok(())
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

fn unix_now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

fn run_with_busy_retry<T>(
    conn: &mut Connection,
    config: RetryConfig,
    mut op: impl FnMut(&mut Connection) -> Result<T, StorageError>,
) -> Result<T, StorageError> {
    let attempts = config.max_attempts.max(1);
    for attempt in 1..=attempts {
        match op(conn) {
            Ok(value) => return Ok(value),
            Err(err) if is_busy_error(&err) => {
                rollback_if_needed(conn);
                if attempt == attempts {
                    return Err(StorageError::Busy);
                }
                std::thread::sleep(config.backoff.saturating_mul(attempt));
            }
            Err(err) => {
                rollback_if_needed(conn);
                return Err(err);
            }
        }
    }
    Err(StorageError::Busy)
}

fn rollback_if_needed(conn: &Connection) {
    if !conn.is_autocommit() {
        let _ = conn.execute_batch("ROLLBACK");
    }
}

fn is_busy_error(err: &StorageError) -> bool {
    let mut current: Option<&(dyn StdError + 'static)> = Some(err);
    while let Some(source) = current {
        if let Some(SqliteError::SqliteFailure(code, _)) = source.downcast_ref::<SqliteError>() {
            if matches!(
                code.code,
                ErrorCode::DatabaseBusy | ErrorCode::DatabaseLocked
            ) {
                return true;
            }
        }
        current = source.source();
    }
    false
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::{mpsc, Arc, Barrier};
    use std::thread;
    use std::time::{Duration, Instant};

    use serde_json::Map;

    use super::*;
    #[cfg(unix)]
    use crate::search::{
        CoreDocId, IndexDocument, ModelDescriptor, PreparedDocument, SearchCore, SearchError,
        SearchResults,
    };
    use crate::search::{RagiteSearchCore, SearchFilters, SearchRequest};
    #[cfg(unix)]
    use std::os::unix::fs::PermissionsExt;

    fn input(version: &str, text: &str, title: &str) -> ItemInput {
        ItemInput {
            version: version.to_string(),
            format: "text/plain".to_string(),
            text: text.to_string(),
            title: Some(title.to_string()),
            author: None,
            date: None,
            container: None,
            tags: Vec::new(),
            privacy: "default".to_string(),
            role: None,
            parent: None,
            locator: None,
            content_hash: None,
            fields: Map::new(),
        }
    }

    fn request(query: &str) -> SearchRequest {
        SearchRequest {
            query: query.to_string(),
            filters: SearchFilters::default(),
            limit: 10,
        }
    }

    fn open_storage() -> (tempfile::TempDir, Arc<Storage>) {
        let dir = tempfile::tempdir().expect("tempdir");
        let storage = Storage::open(
            dir.path(),
            Arc::new(RagiteSearchCore::new().expect("RAGite core")),
        )
        .expect("storage opens");
        (dir, Arc::new(storage))
    }

    fn approve_one_source(storage: &Storage) -> ApprovedSource {
        let registration = storage
            .register(
                "test-rinnsal",
                &[ProposedSource {
                    name: "INBOX".to_string(),
                    kind: "mail".to_string(),
                }],
            )
            .expect("register");
        storage
            .approve_registration(&registration.registration_id, &[])
            .expect("approve")
            .into_iter()
            .next()
            .expect("one source")
    }

    // TC-30, TC-84, TC-95: a search during an open write transaction sees
    // only committed state, returns without waiting for the write to commit,
    // and sees the new state after commit. Never a half-updated item.
    #[test]
    fn tc_30_tc_84_tc_95_search_during_open_write_transaction_sees_only_committed_state() {
        let (_dir, storage) = open_storage();
        let source = approve_one_source(&storage);
        storage
            .put_item(
                &source.id,
                "m1",
                input("v1", "oldword in version one", "Old title"),
            )
            .expect("put v1");

        let doc_id: i64 = {
            let guard = storage.write_pool.checkout().expect("writer connection");
            guard
                .query_row(
                    "SELECT doc_id FROM items WHERE source_id = ?1 AND external_id = 'm1'",
                    params![source.id],
                    |row| row.get(0),
                )
                .expect("doc id")
        };
        let prepared = storage
            .search
            .prepare(&IndexDocument {
                source: source.id.clone(),
                format: "text/plain".to_string(),
                title: Some("New title".to_string()),
                text: "newword in version two".to_string(),
                replace_doc_id: Some(CoreDocId(doc_id)),
            })
            .expect("prepare v2");

        let mut guard = storage.write_pool.checkout().expect("writer connection");
        let tx = guard
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .expect("begin write tx");
        storage
            .search
            .store(&tx, &prepared)
            .expect("store v2 search");
        tx.execute(
            "UPDATE items SET version = 'v2', text = 'newword in version two',
                    title = 'New title', updated_at = updated_at + 1
             WHERE source_id = ?1 AND external_id = 'm1'",
            params![source.id],
        )
        .expect("update item");

        let search_storage = Arc::clone(&storage);
        let source_id = source.id.clone();
        let (send, recv) = mpsc::channel();
        let handle = thread::spawn(move || {
            let old_hits = search_storage
                .search(&request("oldword"))
                .expect("search must succeed during a write");
            let new_hits = search_storage
                .search(&request("newword"))
                .expect("search for uncommitted text succeeds");
            let item = search_storage
                .get_item(&source_id, "m1")
                .expect("item read must succeed during a write");
            let old_has_oldword = old_hits
                .iter()
                .flat_map(|hit| &hit.passages)
                .any(|passage| passage.text.contains("oldword"));
            let new_has_newword = new_hits
                .iter()
                .flat_map(|hit| &hit.passages)
                .any(|passage| passage.text.contains("newword"));
            let _ = send.send((old_has_oldword, new_has_newword, item.version, item.title));
        });
        let (old_has_oldword, new_has_newword, item_version, item_title) = recv
            .recv_timeout(Duration::from_secs(2))
            .expect("search must not block on the open write transaction");
        assert!(old_has_oldword, "old committed search state stays visible");
        assert!(!new_has_newword, "uncommitted search state is not visible");
        assert_eq!(item_version, "v1", "uncommitted item update is not visible");
        assert_eq!(item_title.as_deref(), Some("Old title"));
        handle.join().expect("reader thread joins");

        tx.commit().expect("commit write tx");
        drop(guard);

        let old_hits = storage
            .search(&request("oldword"))
            .expect("search old after commit");
        assert!(!old_hits
            .iter()
            .flat_map(|hit| &hit.passages)
            .any(|passage| passage.text.contains("oldword")));
        let new_hits = storage
            .search(&request("newword"))
            .expect("search new after commit");
        assert_eq!(new_hits.len(), 1);
        assert_eq!(new_hits[0].item.version, "v2");
        assert_eq!(new_hits[0].item.title.as_deref(), Some("New title"));
        assert!(new_hits[0].passages[0].text.contains("newword"));
    }

    // TC-30, TC-31: a write that fails after updating the search tables in its
    // transaction rolls back both search and item rows, leaving the prior item
    // and its chunks intact and searchable.
    #[test]
    fn tc_30_tc_31_failed_write_rolls_back_previous_item_and_chunks() {
        let (dir, storage) = open_storage();
        let source = approve_one_source(&storage);
        storage
            .put_item(
                &source.id,
                "m1",
                input("v1", "oldword in version one", "Old title"),
            )
            .expect("put v1");

        let raw = Connection::open(dir.path().join(DB_FILE)).expect("raw host connection");
        raw.busy_timeout(Duration::from_secs(1))
            .expect("busy timeout");
        raw.execute_batch(
            "CREATE TRIGGER abort_item_update
             BEFORE UPDATE ON items
             WHEN OLD.external_id = 'm1'
             BEGIN
                 SELECT RAISE(ABORT, 'injected item update failure');
             END;",
        )
        .expect("inject failing trigger");

        let err = storage
            .put_item(
                &source.id,
                "m1",
                input("v2", "newword in version two", "New title"),
            )
            .expect_err("injected failure is reported");
        assert!(
            matches!(err, StorageError::Sqlite(_)),
            "unexpected error: {err}"
        );

        let item = storage
            .get_item(&source.id, "m1")
            .expect("previous item remains");
        assert_eq!(item.version, "v1");
        assert_eq!(item.text, "oldword in version one");
        let old_hits = storage
            .search(&request("oldword"))
            .expect("previous chunks remain searchable");
        assert_eq!(old_hits.len(), 1);
        assert_eq!(old_hits[0].item.version, "v1");
        assert!(old_hits[0]
            .passages
            .iter()
            .any(|passage| passage.text.contains("oldword")));
        let failed_hits = storage
            .search(&request("newword"))
            .expect("failed version is not searchable");
        assert!(!failed_hits
            .iter()
            .flat_map(|hit| &hit.passages)
            .any(|passage| passage.text.contains("newword")));

        raw.execute_batch("DROP TRIGGER abort_item_update;")
            .expect("remove failing trigger");
        storage
            .put_item(
                &source.id,
                "m1",
                input("v2", "newword in version two", "New title"),
            )
            .expect("later write succeeds");
        assert_eq!(
            storage
                .get_item(&source.id, "m1")
                .expect("updated item")
                .version,
            "v2"
        );
    }

    // TC-31: when SQLite reports busy, the writer rolls back, retries the
    // whole transaction, and succeeds once the lock is released.
    #[test]
    fn tc_31_write_retries_on_sqlite_busy_until_lock_releases() {
        let dir = tempfile::tempdir().expect("tempdir");
        let retry = RetryConfig {
            busy_timeout: Duration::from_millis(20),
            max_attempts: 100,
            backoff: Duration::from_millis(2),
        };
        let storage = Arc::new(
            Storage::open_with_retry(
                dir.path(),
                Arc::new(RagiteSearchCore::new().expect("RAGite core")),
                retry,
            )
            .expect("storage opens"),
        );
        let source = approve_one_source(&storage);
        storage
            .put_item(
                &source.id,
                "m1",
                input("v1", "oldword in version one", "Old title"),
            )
            .expect("put v1");

        let raw = Connection::open(dir.path().join(DB_FILE)).expect("raw host connection");
        raw.busy_timeout(Duration::from_secs(1))
            .expect("busy timeout");
        raw.execute_batch("BEGIN IMMEDIATE")
            .expect("hold write lock");

        let attempts = Arc::new(AtomicUsize::new(0));
        let writer_storage = Arc::clone(&storage);
        let writer_attempts = Arc::clone(&attempts);
        let source_id = source.id.clone();
        let handle = thread::spawn(move || {
            writer_storage.with_write(|conn| {
                writer_attempts.fetch_add(1, Ordering::SeqCst);
                let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
                tx.execute(
                    "UPDATE items SET version = 'v2', updated_at = updated_at + 1
                     WHERE source_id = ?1 AND external_id = 'm1'",
                    params![source_id],
                )?;
                tx.commit()?;
                Ok(())
            })
        });

        let deadline = Instant::now() + Duration::from_secs(5);
        while attempts.load(Ordering::SeqCst) < 2 {
            assert!(Instant::now() < deadline, "writer did not retry after busy");
            thread::yield_now();
        }
        raw.execute_batch("ROLLBACK").expect("release write lock");
        handle
            .join()
            .expect("writer thread joins")
            .expect("write succeeds after busy retry");
        assert!(attempts.load(Ordering::SeqCst) >= 2);
        assert_eq!(
            storage
                .get_item(&source.id, "m1")
                .expect("updated item")
                .version,
            "v2"
        );
    }

    // TC-31: a busy lock that outlasts all retries is reported as a retryable
    // busy error and leaves committed state unchanged.
    #[test]
    fn tc_31_busy_error_reported_after_retries_exhausted() {
        let dir = tempfile::tempdir().expect("tempdir");
        let retry = RetryConfig {
            busy_timeout: Duration::from_millis(15),
            max_attempts: 2,
            backoff: Duration::from_millis(2),
        };
        let storage = Storage::open_with_retry(
            dir.path(),
            Arc::new(RagiteSearchCore::new().expect("RAGite core")),
            retry,
        )
        .expect("storage opens");
        let source = approve_one_source(&storage);
        storage
            .put_item(
                &source.id,
                "m1",
                input("v1", "oldword in version one", "Old title"),
            )
            .expect("put v1");

        let raw = Connection::open(dir.path().join(DB_FILE)).expect("raw host connection");
        raw.busy_timeout(Duration::from_secs(1))
            .expect("busy timeout");
        raw.execute_batch("BEGIN IMMEDIATE")
            .expect("hold write lock");

        let err = storage
            .put_item(
                &source.id,
                "m1",
                input("v2", "newword in version two", "New title"),
            )
            .expect_err("busy is reported after retries");
        assert!(matches!(err, StorageError::Busy), "unexpected error: {err}");
        assert_eq!(
            storage
                .get_item(&source.id, "m1")
                .expect("previous item remains")
                .version,
            "v1"
        );

        raw.execute_batch("ROLLBACK").expect("release write lock");
        storage
            .put_item(
                &source.id,
                "m1",
                input("v2", "newword in version two", "New title"),
            )
            .expect("write succeeds after lock release");
    }

    // TC-31: several writer connections may attempt writes at the same time;
    // SQLite serializes them and all updates complete without busy failure or
    // stale chunks.
    #[test]
    fn tc_31_multiple_writer_connections_serialize_updates() {
        let (_dir, storage) = open_storage();
        let source = approve_one_source(&storage);
        storage
            .put_item(&source.id, "m1", input("v0", "word0 initial", "Initial"))
            .expect("put initial");

        const WRITERS: usize = 8;
        let barrier = Arc::new(Barrier::new(WRITERS));
        let mut handles = Vec::new();
        for index in 1..=WRITERS {
            let storage = Arc::clone(&storage);
            let barrier = Arc::clone(&barrier);
            let source_id = source.id.clone();
            handles.push(thread::spawn(move || {
                barrier.wait();
                storage
                    .put_item(
                        &source_id,
                        "m1",
                        input(
                            &format!("v{index}"),
                            &format!("word{index} version {index}"),
                            &format!("Title {index}"),
                        ),
                    )
                    .map(|_| ())
            }));
        }
        for handle in handles {
            handle
                .join()
                .expect("writer thread joins")
                .expect("concurrent writer succeeds");
        }

        let final_item = storage
            .get_item(&source.id, "m1")
            .expect("final item exists");
        let final_version = final_item.version.clone();
        let final_index: usize = final_version
            .strip_prefix('v')
            .expect("version format")
            .parse()
            .expect("version number");
        assert!((1..=WRITERS).contains(&final_index));
        assert_eq!(final_item.title, Some(format!("Title {final_index}")));

        let hits = storage
            .search(&request(&format!("word{final_index}")))
            .expect("search final word");
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].item.version, final_version);
        assert!(hits[0]
            .passages
            .iter()
            .any(|passage| passage.text.contains(&format!("word{final_index}"))));
        for index in 0..=WRITERS {
            if index == final_index {
                continue;
            }
            let stale_word = format!("word{index}");
            assert!(
                !storage
                    .search(&request(&stale_word))
                    .expect("search stale word")
                    .iter()
                    .flat_map(|hit| &hit.passages)
                    .any(|passage| passage.text.contains(&stale_word)),
                "stale {stale_word} remains after concurrent updates"
            );
        }
    }

    /// Search core that only satisfies `Storage::open`. The permission test
    /// must not create files besides the database and its sidecars.
    #[cfg(unix)]
    struct SchemaOnlySearch;

    #[cfg(unix)]
    impl SearchCore for SchemaOnlySearch {
        fn model_descriptor(&self) -> ModelDescriptor {
            ModelDescriptor {
                id: "permissions-test".to_string(),
                dimension: 1,
                cosine_cutoff: 0.5,
            }
        }

        fn initialize(&self, _conn: &Connection) -> Result<(), SearchError> {
            Ok(())
        }

        fn prepare(&self, _document: &IndexDocument) -> Result<PreparedDocument, SearchError> {
            Err(SearchError::InvalidDocument("unused".to_string()))
        }

        fn store(
            &self,
            _conn: &Connection,
            _document: &PreparedDocument,
        ) -> Result<CoreDocId, SearchError> {
            Err(SearchError::InvalidDocument("unused".to_string()))
        }

        fn delete(&self, _conn: &Connection, _doc_id: CoreDocId) -> Result<(), SearchError> {
            Ok(())
        }

        fn chunk_counts(
            &self,
            _conn: &Connection,
        ) -> Result<std::collections::HashMap<String, u64>, SearchError> {
            Ok(std::collections::HashMap::new())
        }

        fn delete_source(&self, _conn: &Connection, _source: &str) -> Result<(), SearchError> {
            Ok(())
        }

        fn search(
            &self,
            _conn: &Connection,
            _request: &SearchRequest,
        ) -> Result<SearchResults, SearchError> {
            Ok(SearchResults { hits: Vec::new() })
        }
    }

    #[cfg(any(target_os = "linux", target_os = "android"))]
    type UmaskMode = u32;
    #[cfg(all(unix, not(any(target_os = "linux", target_os = "android"))))]
    type UmaskMode = u16;

    #[cfg(unix)]
    unsafe extern "C" {
        fn umask(mask: UmaskMode) -> UmaskMode;
    }

    #[cfg(unix)]
    struct UmaskGuard(UmaskMode);

    #[cfg(unix)]
    impl UmaskGuard {
        fn set(mask: u32) -> Self {
            // SAFETY: `umask` is the POSIX process mask. Drop restores it
            // before this test returns, including on panic.
            Self(unsafe { umask(mask as UmaskMode) })
        }
    }

    #[cfg(unix)]
    impl Drop for UmaskGuard {
        fn drop(&mut self) {
            // SAFETY: restores the process umask captured when the guard was created.
            unsafe { umask(self.0) };
        }
    }

    #[cfg(unix)]
    fn unix_mode(path: &std::path::Path) -> u32 {
        std::fs::metadata(path)
            .unwrap_or_else(|err| panic!("metadata {}: {err}", path.display()))
            .permissions()
            .mode()
            & 0o777
    }

    #[cfg(unix)]
    fn open_permissions_storage(data_dir: &std::path::Path) -> Storage {
        Storage::open(data_dir, Arc::new(SchemaOnlySearch)).expect("storage opens")
    }

    #[cfg(unix)]
    fn assert_owner_only_database(dir: &std::path::Path) {
        assert_eq!(unix_mode(dir), 0o700, "data directory is owner-only");
        let db = dir.join(DB_FILE);
        let wal = dir.join(format!("{DB_FILE}-wal"));
        let shm = dir.join(format!("{DB_FILE}-shm"));
        assert_eq!(unix_mode(&db), 0o600, "database file is owner-only");
        assert!(wal.exists(), "WAL file exists");
        assert!(shm.exists(), "SHM file exists");
        assert_eq!(unix_mode(&wal), 0o600, "WAL file is owner-only");
        assert_eq!(unix_mode(&shm), 0o600, "SHM file is owner-only");
    }

    // The database stores plaintext source tokens. umask 022 must not leave
    // the data directory or the SQLite files readable by group or other.
    #[cfg(unix)]
    #[test]
    fn data_dir_and_sqlite_files_are_owner_only_under_umask_022() {
        let _umask = UmaskGuard::set(0o022);
        let parent = tempfile::tempdir().expect("tempdir");

        let new_dir = parent.path().join("new");
        let new_storage = open_permissions_storage(&new_dir);
        assert_eq!(unix_mode(&new_dir), 0o700, "new data directory");
        let new_db = new_dir.join(DB_FILE);
        assert_eq!(unix_mode(&new_db), 0o600, "new database file");
        let new_wal = new_dir.join(format!("{DB_FILE}-wal"));
        let new_shm = new_dir.join(format!("{DB_FILE}-shm"));
        if !new_wal.exists() || !new_shm.exists() {
            approve_one_source(&new_storage);
        }
        assert_owner_only_database(&new_dir);
        // A token write must keep the restrictive modes.
        approve_one_source(&new_storage);
        assert_owner_only_database(&new_dir);

        let existing = parent.path().join("existing");
        std::fs::create_dir(&existing).expect("existing dir");
        std::fs::set_permissions(&existing, std::fs::Permissions::from_mode(0o755))
            .expect("loosen directory");
        let existing_db = existing.join(DB_FILE);
        let hold = Connection::open(&existing_db).expect("seed database");
        hold.execute_batch(
            "PRAGMA journal_mode = WAL;
             CREATE TABLE keep(x INTEGER);
             INSERT INTO keep VALUES (1);",
        )
        .expect("seed wal files");
        let existing_wal = existing.join(format!("{DB_FILE}-wal"));
        let existing_shm = existing.join(format!("{DB_FILE}-shm"));
        assert!(
            existing_wal.exists() && existing_shm.exists(),
            "seed write creates WAL and SHM"
        );
        for path in [&existing_db, &existing_wal, &existing_shm] {
            std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o644))
                .expect("loosen sqlite file");
        }
        let unrelated = existing.join("notes.txt");
        std::fs::write(&unrelated, b"leave this file alone").expect("unrelated file");
        std::fs::set_permissions(&unrelated, std::fs::Permissions::from_mode(0o644))
            .expect("unrelated mode");
        // Stand-in for the TLS key: opening storage must not chmod it.
        let tls_key = existing.join("tls-key.pem");
        std::fs::write(&tls_key, b"not-a-real-key").expect("tls key stand-in");
        std::fs::set_permissions(&tls_key, std::fs::Permissions::from_mode(0o640))
            .expect("tls key mode");

        let existing_storage = open_permissions_storage(&existing);
        assert_owner_only_database(&existing);
        assert_eq!(unix_mode(&unrelated), 0o644, "unrelated file is unchanged");
        assert_eq!(unix_mode(&tls_key), 0o640, "TLS key mode is unchanged");
        approve_one_source(&existing_storage);
        assert_owner_only_database(&existing);
        assert_eq!(unix_mode(&unrelated), 0o644, "unrelated file is unchanged");
        assert_eq!(unix_mode(&tls_key), 0o640, "TLS key mode is unchanged");
        drop(hold);
        drop(existing_storage);

        // Sidecars disappear with the last connection. Re-opening an existing
        // directory must tighten them again before the next token write.
        let reopened = open_permissions_storage(&existing);
        assert_eq!(unix_mode(&existing), 0o700, "reopened data directory");
        assert_eq!(unix_mode(&existing_db), 0o600, "reopened database file");
        if !existing_wal.exists() || !existing_shm.exists() {
            approve_one_source(&reopened);
        }
        assert_owner_only_database(&existing);
        approve_one_source(&reopened);
        assert_owner_only_database(&existing);
        assert_eq!(unix_mode(&unrelated), 0o644, "unrelated file is unchanged");
        assert_eq!(unix_mode(&tls_key), 0o640, "TLS key mode is unchanged");
    }
}
