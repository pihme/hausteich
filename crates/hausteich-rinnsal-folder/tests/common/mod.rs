//! A synthetic folder tree and a synthetic home directory for the folder
//! Rinnsal tests. Nothing here touches a real account or the network.
//! The pond is `hausteich_test_pond::TestPond`.

#![allow(dead_code)]

use std::path::{Path, PathBuf};
use tempfile::TempDir;

/// A temporary home directory and a temporary root inside it.
pub struct Fixture {
    dir: TempDir,
    home: PathBuf,
    root: PathBuf,
}

impl Fixture {
    pub fn new() -> Self {
        let dir = tempfile::tempdir().expect("tempdir");
        let base = std::fs::canonicalize(dir.path()).expect("canonical temp dir");
        let home = base.join("home");
        let root = home.join("docs");
        std::fs::create_dir_all(&root).expect("root");
        Self { dir, home, root }
    }

    pub fn home(&self) -> PathBuf {
        self.home.clone()
    }

    pub fn root(&self) -> PathBuf {
        self.root.clone()
    }

    pub fn base(&self) -> PathBuf {
        std::fs::canonicalize(self.dir.path()).expect("canonical temp dir")
    }

    /// Writes a file under the root, below `relative` (which may hold `/`).
    pub fn write(&self, relative: &str, content: impl AsRef<[u8]>) -> PathBuf {
        self.write_at(&self.root, relative, content)
    }

    pub fn write_at(&self, base: &Path, relative: &str, content: impl AsRef<[u8]>) -> PathBuf {
        let path = base.join(relative);
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).expect("parent directories");
        }
        std::fs::write(&path, content).expect("write file");
        path
    }

    pub fn mkdir(&self, relative: &str) -> PathBuf {
        let path = self.root.join(relative);
        std::fs::create_dir_all(&path).expect("directory");
        path
    }

    /// Creates a symlink at `relative` under the root that points at `target`.
    pub fn symlink(&self, relative: &str, target: impl AsRef<Path>) -> PathBuf {
        self.symlink_at(&self.root, relative, target)
    }

    pub fn symlink_at(&self, base: &Path, relative: &str, target: impl AsRef<Path>) -> PathBuf {
        let path = base.join(relative);
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).expect("parent directories");
        }
        std::os::unix::fs::symlink(target.as_ref(), &path).expect("symlink");
        path
    }

    /// Sets a file's modification time, in whole seconds since the epoch.
    pub fn set_modified(&self, path: &Path, seconds: i64) {
        set_modified(path, seconds);
    }
}

impl Default for Fixture {
    fn default() -> Self {
        Self::new()
    }
}

/// Sets a path's modification time, in whole seconds since the epoch.
pub fn set_modified(path: &Path, seconds: i64) {
    let file = std::fs::OpenOptions::new()
        .write(true)
        .open(path)
        .or_else(|_| std::fs::File::open(path))
        .expect("open for timing");
    let time = std::time::UNIX_EPOCH + std::time::Duration::from_secs(seconds as u64);
    file.set_modified(time).expect("set modification time");
}
