#![allow(dead_code)]

use std::process::Stdio;
use std::time::Duration;

use hausteich_client::{ApprovedSource, ItemPayload, ProposedSource};
use hausteich_test_pond::TestPond;
use serde_json::{json, Value};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader, Lines};
use tokio::process::{Child, ChildStdin, ChildStdout, Command};

/// Registers one source and approves it through the test pond.
/// The kind is the kind on the registration proposal.
pub async fn approved_source(ts: &TestPond, name: &str, kind: &str) -> ApprovedSource {
    let registration = ts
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
    ts.approve(&registration.registration_id, &registration.secret, &[name])
        .await
        .into_iter()
        .next()
        .expect("one approved source")
}

pub async fn deliver_item(ts: &TestPond, source: &ApprovedSource, id: &str, item: &ItemPayload) {
    let response = ts
        .client
        .put_item(&source.id, id, &source.token, item)
        .await
        .expect("put item request completes");
    assert_eq!(response.status, 201, "body: {}", response.text());
}

/// The stdio stand-in for the MCP adapter: a child process, its stdin and stdout,
/// and the tool calls the tests send.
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

    pub async fn spawn_for_server(ts: &TestPond) -> Self {
        let url = ts.base_url();
        let fingerprint = ts.fingerprint();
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
