//! The walk of one root under the current rules (REQ-42).
//!
//! A path component whose name starts with `.` is skipped with everything below
//! it. A blacklist entry matches a directory component, case-sensitively. A
//! skip name matches a file name without regard to case: an exact name, or a
//! name that ends with a suffix, which is why a suffix starts with `.`.
//! Devices, sockets and fifos are skipped. Symlinks are followed, also out of
//! the root, and a link's target is checked with these same rules. A cycle is
//! walked once: a directory already on the walk's own path is not entered
//! again. A symlink whose target is `/`, or a parent of home, is skipped.

use std::collections::HashSet;
use std::path::{Path, PathBuf};

use crate::files::{is_dot_name, is_root_or_parent_of_home};

/// The skip rules of one sync, taken from the config.
#[derive(Debug, Clone)]
pub struct WalkRules {
    blacklist: Vec<String>,
    exact_skip_names: HashSet<String>,
    skip_suffixes: Vec<String>,
}

impl WalkRules {
    /// The rules of one config: a skip name that starts with `.` is a suffix,
    /// any other one is an exact name. Both match without case.
    pub fn new(blacklist: &[String], skip_names: &[String]) -> Self {
        let mut exact = HashSet::new();
        let mut suffix = Vec::new();
        for skip in skip_names {
            if skip.starts_with('.') {
                suffix.push(skip.to_lowercase());
            } else {
                exact.insert(skip.to_lowercase());
            }
        }
        Self {
            blacklist: blacklist.to_vec(),
            exact_skip_names: exact,
            skip_suffixes: suffix,
        }
    }

    /// Whether a directory component's name is blacklisted. Case-sensitive.
    pub fn blacklisted(&self, name: &str) -> bool {
        self.blacklist.iter().any(|entry| entry == name)
    }

    /// Whether a file name is a skip name: exact, or a suffix, without case.
    pub fn skip_name(&self, name: &str) -> bool {
        let lower = name.to_lowercase();
        self.exact_skip_names.contains(&lower)
            || self
                .skip_suffixes
                .iter()
                .any(|suffix| lower.ends_with(suffix.as_str()))
    }
}

/// One file the walk saw. Its id is the path below the root with `/` between
/// components, and its physical path is where its bytes are read from.
#[derive(Debug, Clone)]
pub struct WalkedFile {
    /// The path below the root, as the walk saw it.
    pub id: String,
    /// The file name.
    pub title: String,
    /// The directory below the root, empty when the file sits in the root.
    pub container: Option<String>,
    /// The id's components below the root.
    pub components: Vec<String>,
    /// The physical path the bytes are read from, which follows a symlink.
    pub path: PathBuf,
    /// The file's size, from its target when a link was followed.
    pub size: u64,
    /// The modification time, from the target when a link was followed.
    pub modified: i64,
}

/// Walks one root and returns every file the rules let through. A directory is
/// a container. A root is the walk's start and is not entered through a link.
pub fn walk(root: &Path, rules: &WalkRules, home: &Path) -> Vec<WalkedFile> {
    let mut walked = Vec::new();
    let mut chain = Vec::new();
    match directory_key(root) {
        Some(key) => chain.push(key),
        None => return walked,
    }
    walk_dir(root, root, rules, home, &mut chain, &mut walked);
    walked
}

fn walk_dir(
    root: &Path,
    dir: &Path,
    rules: &WalkRules,
    home: &Path,
    chain: &mut Vec<(u64, u64)>,
    out: &mut Vec<WalkedFile>,
) {
    let Ok(read) = std::fs::read_dir(dir) else {
        return;
    };
    // A stable order makes the events of a sync repeatable; the walk itself
    // does not depend on it.
    let mut entries: Vec<_> = read.filter_map(Result::ok).collect();
    entries.sort_by_key(|entry| entry.file_name());
    for entry in entries {
        let Ok(name) = entry.file_name().into_string() else {
            // A name that is not UTF-8 cannot be an id.
            continue;
        };
        if is_dot_name(&name) {
            continue;
        }
        let path = entry.path();
        let Ok(metadata) = std::fs::metadata(&path) else {
            // A dangling link, or a target the walk may not read: skipped.
            continue;
        };
        if !is_regular_file(&metadata) && !metadata.is_dir() {
            // A device, a socket and a fifo are skipped (REQ-42).
            continue;
        }
        if metadata.is_dir() {
            let linked = entry
                .file_type()
                .map(|kind| kind.is_symlink())
                .unwrap_or(false);
            if linked && !is_reachable(&path, home) {
                continue;
            }
            // The blacklist is a directory rule; a linked directory's own
            // walked name is a directory component too.
            if rules.blacklisted(&name) {
                continue;
            }
            enter(root, &path, rules, home, chain, out);
        } else if !rules.skip_name(&name) {
            out.push(file_of(root, path.clone(), &name, &metadata));
        }
    }
}

/// Enters one directory, unless it is a cycle: a directory already on this
/// walk's path is walked once.
fn enter(
    root: &Path,
    path: &Path,
    rules: &WalkRules,
    home: &Path,
    chain: &mut Vec<(u64, u64)>,
    out: &mut Vec<WalkedFile>,
) {
    let Some(key) = directory_key(path) else {
        return;
    };
    if chain.contains(&key) {
        return;
    }
    chain.push(key);
    walk_dir(root, path, rules, home, chain, out);
    chain.pop();
}

fn is_regular_file(metadata: &std::fs::Metadata) -> bool {
    use std::os::unix::fs::FileTypeExt;
    let kind = metadata.file_type();
    metadata.is_file()
        && !kind.is_block_device()
        && !kind.is_char_device()
        && !kind.is_fifo()
        && !kind.is_socket()
}

/// Whether a symlink's target is reachable: the target, as it resolves, is not
/// `/` and not a parent of home (REQ-42).
fn is_reachable(path: &Path, home: &Path) -> bool {
    match std::fs::canonicalize(path) {
        Ok(target) => !is_root_or_parent_of_home(&target, home),
        Err(_) => false,
    }
}

/// The identity a directory is put in the walk's path with: device and inode.
fn directory_key(path: &Path) -> Option<(u64, u64)> {
    use std::os::unix::fs::MetadataExt;
    let metadata = std::fs::metadata(path).ok()?;
    Some((metadata.dev(), metadata.ino()))
}

fn file_of(root: &Path, path: PathBuf, name: &str, metadata: &std::fs::Metadata) -> WalkedFile {
    let relative = path.strip_prefix(root).unwrap_or(&path);
    let mut components: Vec<String> = relative
        .components()
        .filter_map(|component| match component {
            std::path::Component::Normal(name) => Some(name.to_string_lossy().into_owned()),
            _ => None,
        })
        .collect();
    if components.last().map(String::as_str) != Some(name) {
        components.push(name.to_string());
    }
    walked_file(root, path, &components, metadata)
}

/// One walked file from its components below the root. The original fetch
/// builds it the same way from the id it walks.
pub(crate) fn walked_file(
    _root: &Path,
    path: PathBuf,
    components: &[String],
    metadata: &std::fs::Metadata,
) -> WalkedFile {
    let id = components.join("/");
    let container = if components.len() > 1 {
        Some(components[..components.len() - 1].join("/"))
    } else {
        None
    };
    let title = components.last().cloned().unwrap_or_else(|| id.clone());
    WalkedFile {
        id,
        title,
        container,
        components: components.to_vec(),
        path,
        size: metadata.len(),
        modified: modified_seconds(metadata),
    }
}

/// A file's modification time in whole seconds since the epoch. A time before
/// the epoch is reported as `0`.
fn modified_seconds(metadata: &std::fs::Metadata) -> i64 {
    metadata
        .modified()
        .ok()
        .and_then(|time| time.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|elapsed| elapsed.as_secs() as i64)
        .unwrap_or(0)
}
