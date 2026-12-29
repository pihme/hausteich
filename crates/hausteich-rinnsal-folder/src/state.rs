//! Local state holding approved source tokens.
//!
//! Tokens are secrets: they are redacted from `Debug` output and the state file
//! is written with owner-only permissions.

use std::fmt;
use std::fs::OpenOptions;
use std::io::Write;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

/// One approved source and its token, linked to the configured root.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StoredSource {
    /// Configured root name this source was proposed for.
    pub root: String,
    /// The root's path as the config named it when the source was approved.
    /// Kept so a source whose root left the config can still be walked under the
    /// current rules, deleting what they no longer deliver (REQ-124).
    #[serde(default)]
    pub root_path: String,
    /// Source id returned by Hausteich.
    pub id: String,
    /// Approved source name (the owner may have edited it).
    pub name: String,
    /// Approved source kind.
    pub kind: String,
    /// Source token secret.
    pub token: String,
}

impl fmt::Debug for StoredSource {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("StoredSource")
            .field("root", &self.root)
            .field("root_path", &self.root_path)
            .field("id", &self.id)
            .field("name", &self.name)
            .field("kind", &self.kind)
            .field("token", &"<redacted>")
            .finish()
    }
}

/// Local state persisted after approval.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RinnsalState {
    pub rinnsal_name: String,
    pub sources: Vec<StoredSource>,
}

impl RinnsalState {
    /// Loads the state file, or returns `None` when it does not exist yet.
    pub fn load(path: &Path) -> Result<Option<Self>, StateError> {
        let text = match std::fs::read_to_string(path) {
            Ok(text) => text,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(source) => {
                return Err(StateError::Io {
                    path: path.to_path_buf(),
                    source,
                })
            }
        };
        let state: Self = serde_json::from_str(&text)?;
        Ok(Some(state))
    }

    /// Atomically writes the state file with owner-only permissions.
    pub fn save(&self, path: &Path) -> Result<(), StateError> {
        if let Some(parent) = path.parent() {
            if !parent.as_os_str().is_empty() {
                let existed = parent.exists();
                std::fs::create_dir_all(parent).map_err(|source| StateError::Io {
                    path: parent.to_path_buf(),
                    source,
                })?;
                #[cfg(unix)]
                if !existed {
                    use std::os::unix::fs::PermissionsExt;
                    std::fs::set_permissions(parent, std::fs::Permissions::from_mode(0o700))
                        .map_err(|source| StateError::Io {
                            path: parent.to_path_buf(),
                            source,
                        })?;
                }
            }
        }

        let temp_path = temp_path_for(path);
        let json = serde_json::to_vec_pretty(self)?;
        let mut options = OpenOptions::new();
        options.write(true).create(true).truncate(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let mut file = options.open(&temp_path).map_err(|source| StateError::Io {
            path: temp_path.clone(),
            source,
        })?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            file.set_permissions(std::fs::Permissions::from_mode(0o600))
                .map_err(|source| StateError::Io {
                    path: temp_path.clone(),
                    source,
                })?;
        }
        file.write_all(&json).map_err(|source| StateError::Io {
            path: temp_path.clone(),
            source,
        })?;
        file.sync_all().map_err(|source| StateError::Io {
            path: temp_path.clone(),
            source,
        })?;
        drop(file);
        std::fs::rename(&temp_path, path).map_err(|source| StateError::Io {
            path: path.to_path_buf(),
            source,
        })?;
        Ok(())
    }

    /// Finds the approved source proposed for a configured root.
    pub fn source_for_root(&self, root: &str) -> Option<&StoredSource> {
        self.sources.iter().find(|source| source.root == root)
    }
}

fn temp_path_for(path: &Path) -> PathBuf {
    let mut name = path
        .file_name()
        .map(|name| name.to_os_string())
        .unwrap_or_default();
    name.push(".tmp");
    path.with_file_name(name)
}

/// Errors reading or writing the state file.
#[derive(Debug, thiserror::Error)]
pub enum StateError {
    #[error("could not access state file {path}: {source}")]
    Io {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
    #[error("invalid state JSON: {0}")]
    Json(#[from] serde_json::Error),
}
