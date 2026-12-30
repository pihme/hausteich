//! One write of a Rinnsal state file.
//!
//! A missing file is no stored state. A new directory is owner-only (`0700`)
//! and the file is owner-only (`0600`). The bytes are written to a temporary
//! file and renamed into place, so a crash leaves the previous file.

use std::fs::OpenOptions;
use std::io::Write;
use std::path::{Path, PathBuf};

/// Loads the state file, or returns `None` when it does not exist yet.
pub fn load<T>(path: &Path) -> Result<Option<T>, StateError>
where
    T: serde::de::DeserializeOwned,
{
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
    let state = serde_json::from_str(&text)?;
    Ok(Some(state))
}

/// Writes the state file with owner-only permissions.
///
/// The bytes go to a temporary file beside `path` and replace it by rename.
/// A crash before that rename leaves the previous file in place.
pub fn save<T>(state: &T, path: &Path) -> Result<(), StateError>
where
    T: serde::Serialize,
{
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
                std::fs::set_permissions(parent, std::fs::Permissions::from_mode(0o700)).map_err(
                    |source| StateError::Io {
                        path: parent.to_path_buf(),
                        source,
                    },
                )?;
            }
        }
    }

    let temp_path = temp_path_for(path);
    let json = serde_json::to_vec_pretty(state)?;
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
