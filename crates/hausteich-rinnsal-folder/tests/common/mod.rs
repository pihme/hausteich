//! A synthetic folder tree and a synthetic home directory for the folder
//! Rinnsal tests. Nothing here touches a real account or the network.
//!
//! `TestHausteich` below is a copy of the one in
//! `crates/hausteich-acceptance/tests/common/mod.rs` and
//! `crates/hausteich-rinnsal-paperless/tests/common/mod.rs`: sharing it would
//! need `hausteich-server` as a dependency of `hausteich-acceptance`.

#![allow(dead_code)]

use std::path::{Path, PathBuf};
use std::time::Duration;

use hausteich_client::PinnedClient;
use hausteich_server::{start_server_with_fetch_config, FetchConfig, RunningServer, ServerConfig};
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

/// A running Hausteich server with a pinned client.
pub struct TestHausteich {
    pub dir: TempDir,
    pub server: RunningServer,
    pub client: PinnedClient,
}

impl TestHausteich {
    pub async fn start() -> Self {
        let dir = tempfile::tempdir().expect("tempdir");
        let config = ServerConfig {
            data_dir: dir.path().to_path_buf(),
            listen_addr: "127.0.0.1:0".parse().expect("listen addr"),
        };
        let server = start_server_with_fetch_config(config, FetchConfig::default())
            .await
            .expect("Hausteich server starts");
        let client =
            PinnedClient::new(&server.base_url(), &server.fingerprint()).expect("pinned client");
        Self {
            dir,
            server,
            client,
        }
    }

    pub fn base_url(&self) -> String {
        self.server.base_url()
    }

    pub fn fingerprint(&self) -> String {
        self.server.fingerprint()
    }

    /// Reads one source's `data-last-item-change` marker from the dashboard.
    /// An empty string means the source has never recorded an item change, so
    /// an unchanged marker means the sync wrote nothing.
    pub async fn last_item_change(&self, source_id: &str) -> String {
        let page = self.client.get("/").await.expect("admin UI loads");
        let html = page.text();
        let marker = format!("data-source-id=\"{source_id}\"");
        let start = html
            .find(&marker)
            .unwrap_or_else(|| panic!("dashboard has a row for source {source_id}"));
        let row = &html[start..];
        let key = "data-last-item-change=\"";
        let value_start = row.find(key).expect("source row carries the marker") + key.len();
        let rest = &row[value_start..];
        let end = rest.find('"').expect("marker value is quoted");
        rest[..end].to_string()
    }

    /// Waits for the first pending registration and returns its id.
    pub async fn wait_for_pending_registration(&self) -> String {
        for _ in 0..200 {
            let page = self.client.get("/").await.expect("admin UI loads");
            let html = page.text();
            if let Some(start) = html.find("data-registration-id=\"") {
                let rest = &html[start + "data-registration-id=\"".len()..];
                if let Some(end) = rest.find('"') {
                    return rest[..end].to_string();
                }
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        panic!("no pending registration appeared");
    }

    /// Approves or denies a pending registration with the given source names
    /// and kinds.
    pub async fn decide_registration(
        &self,
        registration_id: &str,
        action: &str,
        names: &[(&str, &str)],
    ) {
        let mut form: Vec<(String, String)> = vec![("action".to_string(), action.to_string())];
        for (index, (name, kind)) in names.iter().enumerate() {
            form.push((format!("source_{index}_name"), name.to_string()));
            form.push((format!("source_{index}_kind"), kind.to_string()));
        }
        let fields: Vec<(&str, &str)> = form
            .iter()
            .map(|(key, value)| (key.as_str(), value.as_str()))
            .collect();
        let response = self
            .client
            .post_form(&format!("/admin/registrations/{registration_id}"), &fields)
            .await
            .expect("admin form request completes");
        assert_eq!(response.status, 303, "admin form redirects");
    }
}
