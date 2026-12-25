//! Pinned HTTPS connection configuration for the MCP adapter.

use std::path::{Path, PathBuf};

use serde::Deserialize;

use crate::cli::Cli;

pub const ENV_SERVER_URL: &str = "HAUSTEICH_SERVER_URL";
pub const ENV_FINGERPRINT: &str = "HAUSTEICH_FINGERPRINT";
pub const ENV_CONFIG: &str = "HAUSTEICH_MCP_CONFIG";

/// Resolved connection configuration.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct McpConfig {
    pub server_url: String,
    pub fingerprint: String,
}

#[derive(Debug, Default, Deserialize)]
struct ConfigFile {
    #[serde(default)]
    server_url: Option<String>,
    #[serde(default)]
    fingerprint: Option<String>,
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

impl McpConfig {
    /// Reads and validates a JSON config file containing `server_url` and
    /// `fingerprint`.
    pub fn load_file(path: &Path) -> Result<Self, ConfigError> {
        let file = load_config_file(path)?;
        let config = Self {
            server_url: file.server_url.unwrap_or_default(),
            fingerprint: file.fingerprint.unwrap_or_default(),
        };
        config.validate()?;
        Ok(config)
    }
}

/// Resolves configuration from the CLI, environment and optional JSON file.
/// Precedence is CLI over environment over file.
pub fn resolve_config(
    cli: &Cli,
    env: impl Fn(&str) -> Option<String>,
) -> Result<McpConfig, ConfigError> {
    let config_path = cli.config_path.clone().or_else(|| {
        env(ENV_CONFIG)
            .filter(|path| !path.trim().is_empty())
            .map(PathBuf::from)
    });
    let file = match config_path {
        Some(path) => load_config_file(&path)?,
        None => ConfigFile::default(),
    };

    let server_url = cli
        .server_url
        .clone()
        .or_else(|| env(ENV_SERVER_URL))
        .or(file.server_url)
        .unwrap_or_default();
    let fingerprint = cli
        .fingerprint
        .clone()
        .or_else(|| env(ENV_FINGERPRINT))
        .or(file.fingerprint)
        .unwrap_or_default();

    let config = McpConfig {
        server_url,
        fingerprint,
    };
    config.validate()?;
    Ok(config)
}

fn load_config_file(path: &Path) -> Result<ConfigFile, ConfigError> {
    let text = std::fs::read_to_string(path).map_err(|source| ConfigError::Read {
        path: path.to_path_buf(),
        source,
    })?;
    Ok(serde_json::from_str(&text)?)
}

impl McpConfig {
    /// Checks that both connection settings are present.
    pub fn validate(&self) -> Result<(), ConfigError> {
        if self.server_url.trim().is_empty() {
            return Err(ConfigError::Validation(
                "server_url must not be empty (use --server-url, HAUSTEICH_SERVER_URL or the config file)"
                    .to_string(),
            ));
        }
        if self.fingerprint.trim().is_empty() {
            return Err(ConfigError::Validation(
                "fingerprint must not be empty (use --fingerprint, HAUSTEICH_FINGERPRINT or the config file)"
                    .to_string(),
            ));
        }
        Ok(())
    }
}
