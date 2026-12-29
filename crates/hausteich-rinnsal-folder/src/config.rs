//! Configuration for the folder Rinnsal (REQ-41).
//!
//! The roots, the directory blacklist, the skip names and the size cap are all
//! data here. The example config [`EXAMPLE_CONFIG`] holds the values the spec
//! names; the code contains none of them as a constant.

use std::fmt;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

/// The committed example config, which a start can be pointed at.
pub const EXAMPLE_CONFIG: &str = include_str!("../config.example.json");

/// Configuration file for the one folder Rinnsal process of a computer.
#[derive(Clone, Deserialize, Serialize)]
pub struct RinnsalConfig {
    /// The computer this process runs on. The source name is this name, a
    /// space and the root's name (REQ-41).
    pub computer_name: String,
    pub server_url: String,
    pub fingerprint: String,
    #[serde(default = "default_state_file")]
    pub state_file: PathBuf,
    #[serde(default = "default_poll_interval_ms")]
    pub poll_interval_ms: u64,
    #[serde(default = "default_sync_interval_secs")]
    pub sync_interval_secs: u64,
    /// Every root is one source of kind `file`.
    pub roots: Vec<RootConfig>,
    /// Directory components that are skipped, matched case-sensitively
    /// (REQ-42).
    pub blacklist: Vec<String>,
    /// The file-level skip rule: an exact name, or a suffix when it starts
    /// with `.`; matched without regard to case (REQ-42).
    pub skip_names: Vec<String>,
    /// A file above this many bytes is not delivered (REQ-44).
    pub max_file_bytes: u64,
    /// The Docling conversion process (4.4). Without it, a PDF or office file
    /// leaves no item.
    #[serde(default)]
    pub docling: Option<hausteich_rinnsal::DoclingConfig>,
}

/// One folder root, proposed as one source of kind `file`.
#[derive(Debug, Clone, Deserialize, Serialize, PartialEq, Eq)]
pub struct RootConfig {
    pub name: String,
    pub path: PathBuf,
}

impl fmt::Debug for RinnsalConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        // The Docling config redacts its own key.
        f.debug_struct("RinnsalConfig")
            .field("computer_name", &self.computer_name)
            .field("server_url", &self.server_url)
            .field("fingerprint", &self.fingerprint)
            .field("state_file", &self.state_file)
            .field("poll_interval_ms", &self.poll_interval_ms)
            .field("sync_interval_secs", &self.sync_interval_secs)
            .field("roots", &self.roots)
            .field("blacklist", &self.blacklist)
            .field("skip_names", &self.skip_names)
            .field("max_file_bytes", &self.max_file_bytes)
            .field("docling", &self.docling)
            .finish()
    }
}

impl RinnsalConfig {
    /// The source name proposed for one root (REQ-41).
    pub fn source_name(&self, root: &RootConfig) -> String {
        format!("{} {}", self.computer_name, root.name)
    }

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

    /// Checks the values a running process needs: a computer name, a server,
    /// a state file, at least one root, the Docling process when named.
    ///
    /// The roots themselves are checked against the filesystem when the
    /// Rinnsal starts (REQ-41).
    pub fn validate(&self) -> Result<(), ConfigError> {
        if self.computer_name.trim().is_empty() {
            return Err(ConfigError::Validation(
                "computer_name must not be empty".to_string(),
            ));
        }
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
        if self.roots.is_empty() {
            return Err(ConfigError::Validation(
                "at least one root is required".to_string(),
            ));
        }
        let mut names = std::collections::HashSet::new();
        for root in &self.roots {
            if root.name.trim().is_empty() {
                return Err(ConfigError::Validation(
                    "root name must not be empty".to_string(),
                ));
            }
            if !names.insert(root.name.trim()) {
                return Err(ConfigError::Validation(format!(
                    "duplicate root name {:?}",
                    root.name
                )));
            }
            if root.path.as_os_str().is_empty() {
                return Err(ConfigError::Validation(format!(
                    "root {:?} has an empty path",
                    root.name
                )));
            }
        }
        if self.skip_names.iter().any(|skip| skip.is_empty()) {
            return Err(ConfigError::Validation(
                "skip_names must not hold an empty name".to_string(),
            ));
        }
        if self.blacklist.iter().any(|entry| entry.is_empty()) {
            return Err(ConfigError::Validation(
                "blacklist must not hold an empty entry".to_string(),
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
        Ok(())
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

fn default_state_file() -> PathBuf {
    PathBuf::from("hausteich-rinnsal-folder-state.json")
}

fn default_poll_interval_ms() -> u64 {
    500
}

fn default_sync_interval_secs() -> u64 {
    300
}
