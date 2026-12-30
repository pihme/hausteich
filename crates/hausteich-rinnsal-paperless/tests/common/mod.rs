//! What the paperless Rinnsal's tests import: the synthetic archive from
//! `hausteich_acceptance` and a Hausteich server.
//!
//! The archive is the acceptance crate's, the same way the IMAP Rinnsal's
//! tests use its `mock_imap`. The server harness below stays a copy of the one
//! in `crates/hausteich-acceptance/tests/common/mod.rs` and in
//! `crates/hausteich-rinnsal-folder/tests/common/mod.rs`: sharing it would need
//! `hausteich-server` as a dependency of `hausteich-acceptance`, and that builds
//! the server crate, model download included, for the acceptance library itself.

#![allow(dead_code)]

use std::time::Duration;

use hausteich_client::PinnedClient;
use hausteich_server::{start_server_with_fetch_config, FetchConfig, RunningServer, ServerConfig};
use tempfile::TempDir;

pub use hausteich_acceptance::mock_paperless::{MockDocument, MockPaperless, TOKEN};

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
    /// An unchanged marker means the sync wrote nothing.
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

    /// The admin page as it is served right now.
    pub async fn admin_page(&self) -> String {
        self.client.get("/").await.expect("admin UI loads").text()
    }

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
