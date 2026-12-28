//! Configuration for the IMAP Rinnsal.

use std::fmt;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

/// Configuration file for one IMAP Rinnsal process.
#[derive(Debug, Clone, Deserialize, Serialize)]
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
    #[serde(alias = "accounts")]
    pub mailboxes: Vec<MailboxConfig>,
    /// The Docling conversion process (4.4). Without it, a PDF or office part
    /// stays in its parent's attachment list and becomes no item.
    #[serde(default)]
    pub docling: Option<DoclingConfig>,
}

/// The Docling conversion process the Rinnsal calls (4.4).
///
/// The API key is a source credential like a mailbox password: it is read from
/// this config file, sent only to the Docling process as `X-Api-Key`, and never
/// written to a log or to Hausteich.
#[derive(Clone, Deserialize, Serialize)]
pub struct DoclingConfig {
    /// Base URL of docling-serve, for example `http://docling.local:5001`.
    pub url: String,
    /// Value of `DOCLING_SERVE_API_KEY` on the home server.
    pub api_key: String,
}

impl fmt::Debug for DoclingConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("DoclingConfig")
            .field("url", &self.url)
            .field("api_key", &"<redacted>")
            .finish()
    }
}

/// One mailbox account proposed as one source.
#[derive(Clone, Deserialize, Serialize)]
pub struct MailboxConfig {
    pub name: String,
    pub host: String,
    #[serde(default = "default_imap_port")]
    pub port: u16,
    #[serde(default = "default_true")]
    pub tls: bool,
    pub username: String,
    pub password: String,
    #[serde(
        default,
        alias = "mailbox_list",
        alias = "mailboxes",
        alias = "mailbox"
    )]
    pub folders: Vec<String>,
}

impl fmt::Debug for MailboxConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("MailboxConfig")
            .field("name", &self.name)
            .field("host", &self.host)
            .field("port", &self.port)
            .field("tls", &self.tls)
            .field("username", &self.username)
            .field("password", &"<redacted>")
            .field("folders", &self.folders)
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

    /// Parses a JSON config string.
    pub fn from_json_str(text: &str) -> Result<Self, ConfigError> {
        Ok(serde_json::from_str(text)?)
    }

    /// Checks required values before the process starts.
    pub fn validate(&self) -> Result<(), ConfigError> {
        if self.server_url.trim().is_empty() {
            return Err(ConfigError::Validation(
                "server_url must not be empty".to_string(),
            ));
        }
        if self.fingerprint.trim().is_empty() {
            return Err(ConfigError::Validation(
                "fingerprint must not be empty".to_string(),
            ));
        }
        if self.rinnsal_name.trim().is_empty() {
            return Err(ConfigError::Validation(
                "rinnsal_name must not be empty".to_string(),
            ));
        }
        if self.mailboxes.is_empty() {
            return Err(ConfigError::Validation(
                "at least one mailbox is required".to_string(),
            ));
        }
        if self.state_file.as_os_str().is_empty() {
            return Err(ConfigError::Validation(
                "state_file must not be empty".to_string(),
            ));
        }
        if self.poll_interval_ms == 0 {
            return Err(ConfigError::Validation(
                "poll_interval_ms must be greater than zero".to_string(),
            ));
        }
        if self.sync_interval_secs == 0 {
            return Err(ConfigError::Validation(
                "sync_interval_secs must be greater than zero".to_string(),
            ));
        }
        if let Some(docling) = &self.docling {
            let uri: hyper::Uri = docling.url.parse().map_err(|_| {
                ConfigError::Validation(format!("docling url is not a URL: {:?}", docling.url))
            })?;
            if !matches!(uri.scheme_str(), Some("http" | "https")) || uri.host().is_none() {
                return Err(ConfigError::Validation(format!(
                    "docling url must be an http or https URL with a host: {:?}",
                    docling.url
                )));
            }
            if docling.api_key.trim().is_empty() {
                return Err(ConfigError::Validation(
                    "docling api_key must not be empty".to_string(),
                ));
            }
        }
        let mut names = std::collections::HashSet::new();
        for mailbox in &self.mailboxes {
            if mailbox.name.trim().is_empty() {
                return Err(ConfigError::Validation(
                    "mailbox name must not be empty".to_string(),
                ));
            }
            if !names.insert(mailbox.name.trim()) {
                return Err(ConfigError::Validation(format!(
                    "duplicate mailbox name {:?}",
                    mailbox.name
                )));
            }
            if mailbox.host.trim().is_empty() {
                return Err(ConfigError::Validation(format!(
                    "mailbox {:?} has an empty host",
                    mailbox.name
                )));
            }
            if mailbox.port == 0 {
                return Err(ConfigError::Validation(format!(
                    "mailbox {:?} has port 0",
                    mailbox.name
                )));
            }
            if mailbox.username.trim().is_empty() {
                return Err(ConfigError::Validation(format!(
                    "mailbox {:?} has an empty username",
                    mailbox.name
                )));
            }
            if mailbox
                .folders
                .iter()
                .any(|folder| folder.trim().is_empty())
            {
                return Err(ConfigError::Validation(format!(
                    "mailbox {:?} has an empty folder name",
                    mailbox.name
                )));
            }
        }
        Ok(())
    }
}

fn default_state_file() -> PathBuf {
    PathBuf::from("hausteich-rinnsal-imap-state.json")
}

fn default_poll_interval_ms() -> u64 {
    500
}

fn default_sync_interval_secs() -> u64 {
    300
}

fn default_imap_port() -> u16 {
    993
}

fn default_true() -> bool {
    true
}
