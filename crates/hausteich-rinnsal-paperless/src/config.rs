//! Configuration for the paperless-ngx Rinnsal (REQ-47).
//!
//! The file holds the archive's base URL and token, and the same Hausteich
//! connection, state file and sync interval as the IMAP Rinnsal. The token is a
//! source credential: it is part of the process environment like a mailbox
//! password, so it is never written to a log, and `Debug` redacts it.

use std::fmt;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use ConfigError::Validation;

/// Configuration file for one paperless-ngx Rinnsal process.
#[derive(Clone, Deserialize, Serialize)]
pub struct RinnsalConfig {
    pub server_url: String,
    pub fingerprint: String,
    pub rinnsal_name: String,
    #[serde(default = "default_state_file")]
    pub state_file: PathBuf,
    #[serde(default = "default_poll_interval_ms")]
    pub poll_interval_ms: u64,
    #[serde(default = "default_sync_interval_secs")]
    pub sync_interval_secs: u64,
    /// The archive this Rinnsal reads.
    pub paperless: PaperlessConfig,
}

/// The paperless-ngx archive: its base URL and the token the Rinnsal reads with.
#[derive(Clone, Deserialize, Serialize)]
pub struct PaperlessConfig {
    /// Base URL of the archive, for example `http://paperless.local:8000`.
    pub url: String,
    /// The archive's API token. The Rinnsal sends it as `Authorization: Token`
    /// on every read; it never writes to the archive.
    pub token: String,
}

impl fmt::Debug for PaperlessConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PaperlessConfig")
            .field("url", &self.url)
            .field("token", &"<redacted>")
            .finish()
    }
}

impl fmt::Debug for RinnsalConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("RinnsalConfig")
            .field("server_url", &self.server_url)
            .field("fingerprint", &self.fingerprint)
            .field("rinnsal_name", &self.rinnsal_name)
            .field("state_file", &self.state_file)
            .field("poll_interval_ms", &self.poll_interval_ms)
            .field("sync_interval_secs", &self.sync_interval_secs)
            .field("paperless", &self.paperless)
            .finish()
    }
}

/// Errors reading or validating configuration.
#[derive(Debug, thiserror::Error)]
pub enum ConfigError {
    #[error("could not read config file {path}: {source}")]
    Read {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
    #[error("invalid config JSON: {0}")]
    Json(#[from] serde_json::Error),
    #[error("invalid configuration: {0}")]
    Validation(String),
}

impl RinnsalConfig {
    /// Reads and parses a JSON config file.
    pub fn load(path: &Path) -> Result<Self, ConfigError> {
        let text = std::fs::read_to_string(path).map_err(|source| ConfigError::Read {
            path: path.to_path_buf(),
            source,
        })?;
        Self::from_json_str(&text)
    }

    /// Parses a JSON config string. A missing required key is an error, so the
    /// process does not start without it.
    pub fn from_json_str(text: &str) -> Result<Self, ConfigError> {
        Ok(serde_json::from_str(text)?)
    }

    /// Checks required values before the process starts.
    pub fn validate(&self) -> Result<(), ConfigError> {
        if self.server_url.trim().is_empty() {
            return Err(Validation("server_url must not be empty".to_string()));
        }
        if self.fingerprint.trim().is_empty() {
            return Err(Validation("fingerprint must not be empty".to_string()));
        }
        if self.rinnsal_name.trim().is_empty() {
            return Err(Validation("rinnsal_name must not be empty".to_string()));
        }
        if self.state_file.as_os_str().is_empty() {
            return Err(Validation("state_file must not be empty".to_string()));
        }
        if self.poll_interval_ms == 0 {
            return Err(Validation(
                "poll_interval_ms must be greater than zero".to_string(),
            ));
        }
        if self.sync_interval_secs == 0 {
            return Err(Validation(
                "sync_interval_secs must be greater than zero".to_string(),
            ));
        }
        let uri: hyper::Uri = self.paperless.url.parse().map_err(|_| {
            Validation(format!(
                "paperless url is not a URL: {:?}",
                self.paperless.url
            ))
        })?;
        if !matches!(uri.scheme_str(), Some("http" | "https")) || uri.host().is_none() {
            return Err(Validation(format!(
                "paperless url must be an http or https URL with a host: {:?}",
                self.paperless.url
            )));
        }
        if self.paperless.token.trim().is_empty() {
            return Err(Validation("paperless token must not be empty".to_string()));
        }
        Ok(())
    }
}

fn default_state_file() -> PathBuf {
    PathBuf::from("hausteich-rinnsal-paperless-state.json")
}

fn default_poll_interval_ms() -> u64 {
    500
}

fn default_sync_interval_secs() -> u64 {
    300
}
