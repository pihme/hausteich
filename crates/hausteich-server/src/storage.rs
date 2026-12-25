//! SQLite storage owned by Hausteich.

use std::path::Path;
use std::sync::Mutex;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine;
use rusqlite::{params, Connection, OptionalExtension};
use sha2::{Digest, Sha256};

const DB_FILE: &str = "hausteich.sqlite3";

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
    created_at INTEGER NOT NULL
);
"#;

/// SQLite-backed storage. Hausteich owns the single connection and all transactions.
pub struct Storage {
    conn: Mutex<Connection>,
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
    #[error("invalid credentials")]
    Unauthorized,
    #[error("source token does not belong to this source")]
    Forbidden,
    #[error("registration is not pending")]
    Conflict,
    #[error("validation failed: {0}")]
    Validation(String),
    #[error("could not generate random token: {0}")]
    Random(String),
}

impl Storage {
    /// Opens (or creates) the database in `data_dir` with WAL enabled and applies the schema.
    pub fn open(data_dir: &Path) -> Result<Self, StorageError> {
        std::fs::create_dir_all(data_dir)?;
        let conn = Connection::open(data_dir.join(DB_FILE))?;
        conn.busy_timeout(Duration::from_secs(5))?;
        conn.execute_batch(
            "PRAGMA journal_mode = WAL;
             PRAGMA foreign_keys = ON;
             PRAGMA synchronous = NORMAL;",
        )?;
        conn.execute_batch(SCHEMA)?;
        Ok(Self {
            conn: Mutex::new(conn),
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
