//! The root check (REQ-41) and serving one walked file's bytes (REQ-43).
//!
//! A root is followed when it is a symlink, but not when it resolves to `/` or
//! a parent of the home directory. Home may be a root. The bytes a walked id is
//! served as are read through the walked path, so a symlink is followed there
//! too, and never through the locator, which is a name.

use std::path::{Component, Path, PathBuf};

/// Errors of the root check.
#[derive(Debug, thiserror::Error)]
pub enum RootError {
    #[error("root {path}: {reason}")]
    Invalid { path: PathBuf, reason: String },
}

impl RootError {
    fn new(path: &Path, reason: impl Into<String>) -> Self {
        Self::Invalid {
            path: path.to_path_buf(),
            reason: reason.into(),
        }
    }
}

/// The home directory this process runs as, as the walk checks symlink targets
/// against it (REQ-42). The variable is read once when the process starts.
pub fn home_dir() -> Option<PathBuf> {
    std::env::var_os("HOME").map(PathBuf::from)
}

/// Whether `path` is `/` or a parent of `home`; everything below home and home
/// itself are not (REQ-41, REQ-42).
pub fn is_root_or_parent_of_home(path: &Path, home: &Path) -> bool {
    home.strip_prefix(path).is_ok() && path.components().count() < home.components().count()
}

/// Resolves a configured root and refuses it when it is `/`, a parent of home,
/// missing, not a directory, or a symlink to one of the refused places.
///
/// The returned path is the physical directory the walk starts in.
pub fn resolve_root(path: &Path, home: &Path) -> Result<PathBuf, RootError> {
    let physical_home = std::fs::canonicalize(home).unwrap_or_else(|_| home.to_path_buf());
    let metadata = std::fs::metadata(path).map_err(|error| {
        RootError::new(path, format!("does not exist or is not readable: {error}"))
    })?;
    if !metadata.is_dir() {
        return Err(RootError::new(path, "is not a directory"));
    }
    let resolved = std::fs::canonicalize(path)
        .map_err(|error| RootError::new(path, format!("cannot be resolved: {error}")))?;
    if resolved.parent().is_none() {
        return Err(RootError::new(path, "a root of / is refused"));
    }
    if is_root_or_parent_of_home(&resolved, &physical_home) {
        return Err(RootError::new(
            path,
            "a root that is a parent of the home directory is refused",
        ));
    }
    // `/` reads as both `/` and a parent of home; the first check names it.
    if is_root_or_parent_of_home(path, &physical_home) && path != resolved {
        return Err(RootError::new(
            path,
            "a root that is a parent of the home directory is refused",
        ));
    }
    Ok(resolved)
}

/// Joins the walked components below a root. A component the walk produced is a
/// plain name, never `.`, `..` or an empty component.
pub fn path_below(root: &Path, components: &[String]) -> PathBuf {
    let mut path = root.to_path_buf();
    for component in components {
        path.push(component);
    }
    path
}

/// Splits a walked id into its components, or `None` when it is not a path
/// below a root: empty, absolute, or holding `.`, `..` or an empty component.
pub fn components_of(id: &str) -> Option<Vec<String>> {
    if id.is_empty() {
        return None;
    }
    let mut components = Vec::new();
    for part in id.split('/') {
        if part.is_empty() || part == "." || part == ".." {
            return None;
        }
        components.push(part.to_string());
    }
    Some(components)
}

/// Whether a path's last component is a plain file name this walk may serve.
pub fn is_plain_name(name: &str) -> bool {
    Path::new(name)
        .components()
        .all(|component| matches!(component, Component::Normal(_)))
        && !name.is_empty()
}

/// Whether a component's name starts with `.`, which skips it and everything
/// under it (REQ-42).
pub fn is_dot_name(name: &str) -> bool {
    name.starts_with('.')
}

/// Reads up to `limit` bytes of a walked file, and the file's metadata.
///
/// The read is bounded: a file that grew since it was walked is read only up to
/// one byte past `limit`, so the caller can tell it is now over the cap without
/// holding it. Symlinks are followed through the walked path.
pub fn read_bounded(path: &Path, limit: u64) -> std::io::Result<(Vec<u8>, std::fs::Metadata)> {
    use std::io::Read;
    let mut file = std::fs::File::open(path)?;
    let metadata = file.metadata()?;
    let mut bytes = Vec::new();
    file.by_ref()
        .take(limit.saturating_add(1))
        .read_to_end(&mut bytes)?;
    Ok((bytes, metadata))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_parent_of_home_is_recognised_and_home_itself_is_not() {
        let home = Path::new("/home/alice");
        assert!(is_root_or_parent_of_home(Path::new("/"), home));
        assert!(is_root_or_parent_of_home(Path::new("/home"), home));
        assert!(!is_root_or_parent_of_home(home, home));
        assert!(!is_root_or_parent_of_home(
            Path::new("/home/alice/docs"),
            home
        ));
        assert!(!is_root_or_parent_of_home(Path::new("/home/alicia"), home));
    }

    #[test]
    fn an_id_must_be_a_relative_plain_path() {
        assert_eq!(
            components_of("docs/report.pdf"),
            Some(vec!["docs".to_string(), "report.pdf".to_string()])
        );
        assert_eq!(
            components_of("report.pdf"),
            Some(vec!["report.pdf".to_string()])
        );
        assert_eq!(components_of(""), None);
        assert_eq!(components_of("/etc/passwd"), None);
        assert_eq!(components_of("../escape.txt"), None);
        assert_eq!(components_of("a//b"), None);
        assert_eq!(components_of("a/./b"), None);
        assert!(is_plain_name("notes.txt"));
        assert!(!is_plain_name(""));
        assert!(!is_plain_name("a/b"));
    }
}
