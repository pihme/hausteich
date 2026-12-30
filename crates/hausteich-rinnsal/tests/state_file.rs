//! One write of a Rinnsal state file.
//!
//! A missing file is no stored state. The directory and the file are
//! owner-only, and a write that does not finish leaves the previous file.

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use hausteich_rinnsal::state::{load, save};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct Record {
    name: String,
}

#[test]
fn a_missing_file_loads_as_no_state() {
    let dir = TempDir::new();
    let missing = dir.path().join("missing.json");
    let loaded: Option<Record> = load(&missing).expect("a missing file is not an error");
    assert!(loaded.is_none());
}

#[test]
fn the_directory_and_the_file_are_owner_only() {
    let dir = TempDir::new();
    let state_file = dir.path().join("state").join("rinnsal.json");
    let record = Record {
        name: "imap-home".to_string(),
    };
    save(&record, &state_file).expect("state saves");

    let loaded: Record = load(&state_file)
        .expect("state loads")
        .expect("state exists");
    assert_eq!(loaded, record);

    let file_mode = fs::metadata(&state_file)
        .expect("state metadata")
        .permissions()
        .mode()
        & 0o777;
    assert_eq!(file_mode, 0o600, "state file is only readable by the owner");
    let dir_mode = fs::metadata(state_file.parent().unwrap())
        .expect("state dir metadata")
        .permissions()
        .mode()
        & 0o777;
    assert_eq!(dir_mode, 0o700, "state dir is only accessible by the owner");
}

#[test]
fn a_crash_during_the_write_leaves_the_previous_file() {
    let dir = TempDir::new();
    let state_file = dir.path().join("state").join("rinnsal.json");
    let previous = Record {
        name: "previous".to_string(),
    };
    save(&previous, &state_file).expect("first save");
    let before = fs::read(&state_file).expect("previous bytes");

    // The directory stays, but a new file cannot be created in it. That is the
    // window before the replacement takes the previous file's place.
    let parent = state_file.parent().expect("parent");
    let mut perms = fs::metadata(parent).expect("dir metadata").permissions();
    perms.set_mode(0o500);
    fs::set_permissions(parent, perms).expect("drop write permission");
    let _restore = RestoreMode { path: parent };

    let next = Record {
        name: "replacement that must not land".to_string(),
    };
    let failed = save(&next, &state_file);
    assert!(failed.is_err(), "the write does not finish: {failed:?}");
    let after = fs::read(&state_file).expect("previous file still readable");
    assert_eq!(
        after, before,
        "a crash during the write leaves the previous file"
    );
    let loaded: Record = load(&state_file)
        .expect("previous state loads")
        .expect("previous state exists");
    assert_eq!(loaded, previous);
}

struct RestoreMode<'a> {
    path: &'a Path,
}

impl Drop for RestoreMode<'_> {
    fn drop(&mut self) {
        let mut perms = fs::metadata(self.path).expect("dir metadata").permissions();
        perms.set_mode(0o700);
        fs::set_permissions(self.path, perms).expect("restore directory mode");
    }
}

struct TempDir(PathBuf);

impl TempDir {
    fn new() -> Self {
        static N: AtomicU64 = AtomicU64::new(0);
        let n = N.fetch_add(1, Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!("hausteich-state-{}-{n}", std::process::id()));
        fs::create_dir_all(&path).expect("temp dir");
        Self(path)
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}
