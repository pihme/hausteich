//! Test pond. Starts Hausteich for a test and reads the admin UI over HTTPS.
//!
//! Other crates may depend on this only from their tests. The acceptance
//! library does not depend on the server. The folder, paperless, IMAP,
//! acceptance, MCP and server tests start the pond here.

use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::time::Duration;

use hausteich_client::{ApprovedSource, PinnedClient, RegistrationState};
use hausteich_server::{start_server_with_fetch_config, RunningServer, ServerConfig};

pub use hausteich_server::FetchConfig;
use tempfile::TempDir;

/// A pond started for one test. Dashboard markers are read from the admin
/// page, not from the database file.
pub struct TestPond {
    /// Owns the data directory so it lives as long as the server.
    /// Absent when the test started the pond on a directory it already owns.
    #[allow(dead_code)]
    dir: Option<TempDir>,
    /// Directory the server was started with.
    pub data_dir: PathBuf,
    /// Dropping the server stops it.
    server: RunningServer,
    /// Pinned client for this pond. `client()` returns the same value.
    pub client: PinnedClient,
}

/// Data directory left after the server has stopped. Holding this value keeps
/// the directory, so [`TestPond::start_in`] can open the same files.
pub struct ParkedPond {
    pub data_dir: PathBuf,
    #[allow(dead_code)]
    dir: Option<TempDir>,
}

impl TestPond {
    /// Starts Hausteich on an ephemeral local port with a fresh data directory.
    pub async fn start() -> Self {
        Self::start_with_fetch_config(FetchConfig::default()).await
    }

    /// Starts Hausteich with explicit fetch-path limits and a fresh data directory.
    pub async fn start_with_fetch_config(fetch_config: FetchConfig) -> Self {
        let dir = tempfile::tempdir().expect("tempdir");
        let data_dir = dir.path().to_path_buf();
        Self::spawn(Some(dir), data_dir, fetch_config).await
    }

    /// Starts Hausteich on a data directory the caller already owns.
    ///
    /// The caller keeps that directory alive. Dropping this pond does not
    /// delete it.
    pub async fn start_in(data_dir: &Path) -> Self {
        Self::spawn(None, data_dir.to_path_buf(), FetchConfig::default()).await
    }

    /// Stops the server and starts it again on the same data directory.
    pub async fn restart(self) -> Self {
        let Self {
            dir,
            data_dir,
            server,
            ..
        } = self;
        server.shutdown().await;
        Self::spawn(dir, data_dir, FetchConfig::default()).await
    }

    /// Stops the server and returns the data directory still on disk.
    pub async fn shutdown(self) -> ParkedPond {
        let Self {
            dir,
            data_dir,
            server,
            ..
        } = self;
        server.shutdown().await;
        ParkedPond { data_dir, dir }
    }

    async fn spawn(dir: Option<TempDir>, data_dir: PathBuf, fetch_config: FetchConfig) -> Self {
        let config = ServerConfig {
            data_dir: data_dir.clone(),
            listen_addr: "127.0.0.1:0".parse::<SocketAddr>().expect("listen addr"),
        };
        let server = start_server_with_fetch_config(config, fetch_config)
            .await
            .expect("Hausteich server starts");
        let client =
            PinnedClient::new(&server.base_url(), &server.fingerprint()).expect("pinned client");
        Self {
            dir,
            data_dir,
            server,
            client,
        }
    }

    /// The pinned client for the pond this test started.
    pub fn client(&self) -> &PinnedClient {
        &self.client
    }

    /// Base URL of the pond, including `https://`.
    pub fn base_url(&self) -> String {
        self.server.base_url()
    }

    /// Lowercase hex SHA-256 fingerprint of the pond certificate.
    pub fn fingerprint(&self) -> String {
        self.server.fingerprint()
    }

    /// Bound local address.
    pub fn local_addr(&self) -> SocketAddr {
        self.server.local_addr()
    }

    /// The admin page as it is served right now.
    pub async fn dashboard(&self) -> String {
        let response = self.client.get("/").await.expect("admin UI loads");
        assert_eq!(response.status, 200, "body: {}", response.text());
        response.text()
    }

    /// Waits until the admin UI shows a pending registration and returns its id.
    pub async fn wait_for_pending_registration(&self) -> String {
        let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
        loop {
            let html = self.dashboard().await;
            if let Some(id) = pending_registration_id(&html) {
                return id;
            }
            assert!(
                tokio::time::Instant::now() < deadline,
                "no pending registration appeared in the admin UI:\n{html}"
            );
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }

    /// Posts an approve or deny decision. Names are the edited source names.
    /// Kind stays the kind from the registration proposal: the admin form has
    /// no kind input, and a posted kind is not an edit.
    pub async fn decide(&self, registration_id: &str, action: &str, names: &[&str]) {
        let mut owned = vec![("action".to_string(), action.to_string())];
        for (index, name) in names.iter().enumerate() {
            owned.push((format!("source_{index}_name"), (*name).to_string()));
        }
        let fields: Vec<(&str, &str)> = owned
            .iter()
            .map(|(key, value)| (key.as_str(), value.as_str()))
            .collect();
        let response = self
            .client
            .post_form(&format!("/admin/registrations/{registration_id}"), &fields)
            .await
            .expect("admin decision request completes");
        assert_eq!(
            response.status,
            303,
            "admin form redirects, body: {}",
            response.text()
        );
    }

    /// Approves a pending registration with the given source names, then reads
    /// the approved sources back by polling with the registration secret.
    pub async fn approve(
        &self,
        registration_id: &str,
        secret: &str,
        names: &[&str],
    ) -> Vec<ApprovedSource> {
        self.decide(registration_id, "approve", names).await;
        match self
            .client
            .poll_registration(registration_id, secret)
            .await
            .expect("poll after approval")
        {
            RegistrationState::Approved { sources } => sources,
            other => panic!("expected the approved source, got {other:?}"),
        }
    }

    /// The `data-online` marker (`true` or `false`) on one source's dashboard row.
    pub async fn online_marker(&self, source_id: &str) -> String {
        attr(&self.source_row(source_id).await, "data-online=\"")
    }

    /// Waits until the dashboard online marker is `true` or `false`.
    pub async fn wait_for_online(&self, source_id: &str, expected: bool, timeout: Duration) {
        let want = if expected { "true" } else { "false" };
        let deadline = tokio::time::Instant::now() + timeout;
        loop {
            let marker = self.online_marker(source_id).await;
            if marker == want {
                return;
            }
            assert!(
                tokio::time::Instant::now() < deadline,
                "source {source_id} did not become online={expected}; dashboard marker is {marker:?}"
            );
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }

    /// The `data-last-item-change` marker on one source's dashboard row.
    /// Empty when the source has never recorded an item change.
    pub async fn last_item_change(&self, source_id: &str) -> String {
        attr(
            &self.source_row(source_id).await,
            "data-last-item-change=\"",
        )
    }

    async fn source_row(&self, source_id: &str) -> String {
        let html = self.dashboard().await;
        let marker = format!("data-source-id=\"{source_id}\"");
        let start = html
            .find(&marker)
            .unwrap_or_else(|| panic!("dashboard has no row for source {source_id}:\n{html}"));
        let row_start = html[..start].rfind("<tr").unwrap_or(start);
        let end = html[start..]
            .find("</tr>")
            .map(|offset| start + offset)
            .unwrap_or(html.len());
        html[row_start..end].to_string()
    }
}

fn pending_registration_id(html: &str) -> Option<String> {
    let pending = html
        .split("<section id=\"pending-registrations\">")
        .nth(1)
        .and_then(|rest| rest.split("</section>").next())
        .unwrap_or("");
    let marker = "data-registration-id=\"";
    let start = pending.find(marker)? + marker.len();
    let rest = &pending[start..];
    let end = rest.find('"')?;
    Some(rest[..end].to_string())
}

fn attr(html: &str, marker: &str) -> String {
    let start = html
        .find(marker)
        .unwrap_or_else(|| panic!("missing {marker} in {html}"))
        + marker.len();
    let rest = &html[start..];
    let end = rest
        .find('"')
        .unwrap_or_else(|| panic!("unclosed {marker} in {html}"));
    rest[..end].to_string()
}
