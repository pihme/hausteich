#![allow(dead_code)]

use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;

use hausteich_client::{
    ApprovedSource, ItemPayload, PinnedClient, ProposedSource, RegistrationState,
};
use hausteich_server::{
    start_server, start_server_with_fetch_config, FetchConfig, RunningServer, ServerConfig,
};
use serde_json::{json, Value};
use tempfile::TempDir;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader, Lines};
use tokio::process::{Child, ChildStdin, ChildStdout, Command};

pub struct TestServer {
    pub dir: Option<TempDir>,
    pub data_dir: PathBuf,
    pub server: RunningServer,
    pub client: PinnedClient,
}

impl TestServer {
    pub async fn start() -> Self {
        Self::start_with_fetch_config(FetchConfig::default()).await
    }

    pub async fn start_with_fetch_config(fetch_config: FetchConfig) -> Self {
        let dir = tempfile::tempdir().expect("tempdir");
        let data_dir = dir.path().to_path_buf();
        let server = start_on_with_fetch_config(&data_dir, fetch_config).await;
        let client = PinnedClient::new(&server.base_url(), &server.fingerprint())
            .expect("valid pinned client configuration");
        Self {
            dir: Some(dir),
            data_dir,
            server,
            client,
        }
    }

    pub async fn approve_source(&self, name: &str, kind: &str) -> ApprovedSource {
        let registration = self
            .client
            .register(
                "mcp-test",
                &[ProposedSource {
                    name: name.to_string(),
                    kind: kind.to_string(),
                }],
            )
            .await
            .expect("registration succeeds");
        let response = self
            .client
            .post_form(
                &format!("/admin/registrations/{}", registration.registration_id),
                &[
                    ("action", "approve"),
                    ("source_0_name", name),
                    ("source_0_kind", kind),
                ],
            )
            .await
            .expect("approval request completes");
        assert_eq!(response.status, 303);
        match self
            .client
            .poll_registration(&registration.registration_id, &registration.secret)
            .await
            .expect("poll succeeds")
        {
            RegistrationState::Approved { sources } => sources.into_iter().next().unwrap(),
            other => panic!("expected approved, got {other:?}"),
        }
    }

    pub async fn deliver_item(&self, source: &ApprovedSource, id: &str, item: &ItemPayload) {
        let response = self
            .client
            .put_item(&source.id, id, &source.token, item)
            .await
            .expect("put item request completes");
        assert_eq!(response.status, 201, "body: {}", response.text());
    }

    pub fn source_online(&self, source_id: &str) -> bool {
        let conn = rusqlite::Connection::open(self.data_dir.join("hausteich.sqlite3"))
            .expect("open database");
        let online: i64 = conn
            .query_row(
                "SELECT online FROM sources WHERE id = ?1",
                [source_id],
                |row| row.get(0),
            )
            .expect("source status row");
        online != 0
    }
}

async fn start_on_with_fetch_config(data_dir: &Path, fetch_config: FetchConfig) -> RunningServer {
    let config = ServerConfig {
        data_dir: data_dir.to_path_buf(),
        listen_addr: "127.0.0.1:0".parse::<SocketAddr>().unwrap(),
    };
    start_server_with_fetch_config(config, fetch_config)
        .await
        .expect("server starts")
}

#[allow(dead_code)]
pub async fn start_server_default(data_dir: &Path) -> RunningServer {
    let config = ServerConfig {
        data_dir: data_dir.to_path_buf(),
        listen_addr: "127.0.0.1:0".parse::<SocketAddr>().unwrap(),
    };
    start_server(config).await.expect("server starts")
}

pub struct McpProcess {
    child: Child,
    stdin: ChildStdin,
    lines: Lines<BufReader<ChildStdout>>,
}

impl McpProcess {
    pub async fn spawn(args: &[&str], envs: &[(&str, &str)]) -> Self {
        let mut command = Command::new(env!("CARGO_BIN_EXE_hausteich-mcp"));
        command.args(args);
        command
            .env_remove("HAUSTEICH_SERVER_URL")
            .env_remove("HAUSTEICH_FINGERPRINT")
            .env_remove("HAUSTEICH_MCP_CONFIG");
        for (key, value) in envs {
            command.env(key, value);
        }
        let mut child = command
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit())
            .kill_on_drop(true)
            .spawn()
            .expect("spawn hausteich-mcp");
        let stdin = child.stdin.take().expect("child stdin");
        let stdout = child.stdout.take().expect("child stdout");
        Self {
            child,
            stdin,
            lines: BufReader::new(stdout).lines(),
        }
    }

    pub async fn spawn_for_server(ts: &TestServer) -> Self {
        let url = ts.server.base_url();
        let fingerprint = ts.server.fingerprint();
        Self::spawn(&["--server-url", &url, "--fingerprint", &fingerprint], &[]).await
    }

    pub async fn send_raw(&mut self, line: &str) {
        self.stdin
            .write_all(line.as_bytes())
            .await
            .expect("write stdin");
        self.stdin.write_all(b"\n").await.expect("write newline");
        self.stdin.flush().await.expect("flush stdin");
    }

    pub async fn send(&mut self, message: &Value) {
        self.send_raw(&serde_json::to_string(message).expect("serialize message"))
            .await;
    }

    pub async fn recv(&mut self) -> Value {
        let line = tokio::time::timeout(Duration::from_secs(10), self.lines.next_line())
            .await
            .expect("response arrives in time")
            .expect("read stdout")
            .expect("stdout line");
        serde_json::from_str(&line).expect("valid JSON-RPC response")
    }

    pub async fn request(&mut self, id: Value, method: &str, params: Option<Value>) -> Value {
        let mut message = json!({
            "jsonrpc": "2.0",
            "id": id,
            "method": method,
        });
        if let Some(params) = params {
            message["params"] = params;
        }
        self.send(&message).await;
        self.recv().await
    }

    pub async fn initialize(&mut self) -> Value {
        let response = self
            .request(
                json!(1),
                "initialize",
                Some(json!({
                    "protocolVersion": "2025-06-18",
                    "capabilities": {},
                    "clientInfo": {"name": "hausteich-test", "version": "0.1.0"}
                })),
            )
            .await;
        assert!(
            response.get("result").is_some(),
            "initialize result: {response}"
        );
        self.send(&json!({
            "jsonrpc": "2.0",
            "method": "notifications/initialized"
        }))
        .await;
        response
    }

    pub async fn call_tool(&mut self, id: Value, name: &str, arguments: Value) -> Value {
        self.request(
            id,
            "tools/call",
            Some(json!({"name": name, "arguments": arguments})),
        )
        .await
    }

    pub async fn shutdown(mut self) {
        drop(self.stdin);
        let status = tokio::time::timeout(Duration::from_secs(5), self.child.wait())
            .await
            .expect("adapter exits after EOF")
            .expect("wait adapter");
        assert!(status.success(), "adapter exits cleanly: {status}");
    }
}

pub async fn wait_until(timeout: Duration, mut condition: impl FnMut() -> bool) {
    let deadline = tokio::time::Instant::now() + timeout;
    while tokio::time::Instant::now() < deadline {
        if condition() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    panic!("condition was not met within {timeout:?}");
}
