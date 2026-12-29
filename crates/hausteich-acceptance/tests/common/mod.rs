//! The acceptance suite's harness.
//!
//! The server harness here is a copy of
//! `crates/hausteich-rinnsal-folder/tests/common/mod.rs` and
//! `crates/hausteich-rinnsal-paperless/tests/common/mod.rs`. It stays a test
//! file here because a library copy would put `hausteich-server` into
//! `hausteich-acceptance`'s dependencies, which this crate's own library build
//! keeps out.

#![allow(dead_code)]

use std::time::Duration;

use hausteich_client::PinnedClient;
use hausteich_server::{start_server_with_fetch_config, FetchConfig, RunningServer, ServerConfig};
use serde_json::{json, Value};
use tempfile::TempDir;

pub struct TestHausteich {
    pub dir: TempDir,
    pub server: RunningServer,
    pub client: PinnedClient,
}

impl TestHausteich {
    pub async fn start() -> Self {
        Self::start_with_fetch_config(FetchConfig::default()).await
    }

    pub async fn start_with_fetch_config(fetch_config: FetchConfig) -> Self {
        let dir = tempfile::tempdir().expect("tempdir");
        let config = ServerConfig {
            data_dir: dir.path().to_path_buf(),
            listen_addr: "127.0.0.1:0".parse().expect("listen addr"),
        };
        let server = start_server_with_fetch_config(config, fetch_config)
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

    pub async fn dashboard(&self) -> String {
        let response = self.client.get("/").await.expect("admin UI loads");
        assert_eq!(response.status, 200);
        response.text()
    }

    /// Waits for a pending registration to appear in the admin UI and returns
    /// its id.
    pub async fn wait_for_pending_registration(&self) -> String {
        let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
        loop {
            let html = self.dashboard().await;
            let pending = pending_section(&html);
            if let Some(start) = pending.find("data-registration-id=\"") {
                let rest = &pending[start + "data-registration-id=\"".len()..];
                if let Some(end) = rest.find('"') {
                    return rest[..end].to_string();
                }
            }
            assert!(
                tokio::time::Instant::now() < deadline,
                "no pending registration appeared in admin UI:\n{html}"
            );
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }

    pub async fn decide_registration(&self, registration_id: &str, action: &str, names: &[&str]) {
        let fields = registration_form(action, names);
        let field_refs: Vec<(&str, &str)> = fields
            .iter()
            .map(|(key, value)| (key.as_str(), value.as_str()))
            .collect();
        let response = self
            .client
            .post_form(
                &format!("/admin/registrations/{registration_id}"),
                &field_refs,
            )
            .await
            .expect("admin form request completes");
        assert_eq!(response.status, 303, "admin form redirects");
    }

    pub async fn wait_for_source_online(&self, source_id: &str, expected: bool) {
        let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
        loop {
            let html = self.dashboard().await;
            let row = source_row(&html, source_id);
            if attr(row, "data-online=\"") == if expected { "true" } else { "false" } {
                return;
            }
            assert!(
                tokio::time::Instant::now() < deadline,
                "source {source_id} did not become online={expected} in dashboard:\n{html}"
            );
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }
}

pub fn registration_form(action: &str, names: &[&str]) -> Vec<(String, String)> {
    let mut fields: Vec<(String, String)> = vec![("action".to_string(), action.to_string())];
    for (index, name) in names.iter().enumerate() {
        fields.push((format!("source_{index}_name"), (*name).to_string()));
    }
    fields
}

pub fn pending_section(html: &str) -> &str {
    html.split("<section id=\"pending-registrations\">")
        .nth(1)
        .and_then(|rest| rest.split("</section>").next())
        .unwrap_or("")
}

pub fn element_for<'a>(html: &'a str, marker: &str) -> &'a str {
    let start = html
        .find(marker)
        .unwrap_or_else(|| panic!("missing {marker} in dashboard:\n{html}"));
    let element_start = html[..start].rfind('<').expect("element start");
    let tag_end = html[element_start..]
        .find('>')
        .map(|offset| element_start + offset + 1)
        .expect("tag end");
    let tag = &html[element_start + 1..tag_end - 1];
    let name = tag
        .split_whitespace()
        .next()
        .expect("tag name")
        .trim_end_matches('/');
    let close = format!("</{name}>");
    let end = html[tag_end..]
        .find(&close)
        .map(|offset| tag_end + offset + close.len())
        .unwrap_or(html.len());
    &html[element_start..end]
}

pub fn attr(html: &str, marker: &str) -> String {
    let start = html.find(marker).expect(marker) + marker.len();
    let rest = &html[start..];
    let end = rest.find('"').expect("closing quote");
    rest[..end].to_string()
}

pub fn source_row<'a>(html: &'a str, source_id: &str) -> &'a str {
    element_for(html, &format!("data-source-id=\"{source_id}\""))
}

pub struct McpHarness {
    client: PinnedClient,
    next_id: u64,
    pub search_calls: usize,
}

impl McpHarness {
    pub fn new(client: PinnedClient) -> Self {
        Self {
            client,
            next_id: 0,
            search_calls: 0,
        }
    }

    async fn request(&mut self, method: &str, params: Option<Value>) -> Value {
        self.next_id += 1;
        let mut message = json!({
            "jsonrpc": "2.0",
            "id": self.next_id,
            "method": method,
        });
        if let Some(params) = params {
            message["params"] = params;
        }
        let line = serde_json::to_string(&message).expect("serialize MCP request");
        hausteich_mcp::mcp::handle_line(&self.client, &line)
            .await
            .expect("MCP request returns a response")
    }

    pub async fn initialize(&mut self) -> Value {
        let response = self
            .request(
                "initialize",
                Some(json!({
                    "protocolVersion": "2025-06-18",
                    "capabilities": {},
                    "clientInfo": {"name": "hausteich-acceptance", "version": "0.1.0"}
                })),
            )
            .await;
        let notification = json!({
            "jsonrpc": "2.0",
            "method": "notifications/initialized"
        });
        assert!(hausteich_mcp::mcp::handle_line(
            &self.client,
            &serde_json::to_string(&notification).expect("serialize notification")
        )
        .await
        .is_none());
        response
    }

    pub async fn tools_list(&mut self) -> Vec<String> {
        let response = self.request("tools/list", None).await;
        response["result"]["tools"]
            .as_array()
            .expect("tools array")
            .iter()
            .map(|tool| tool["name"].as_str().expect("tool name").to_string())
            .collect()
    }

    pub async fn call_tool(&mut self, name: &str, arguments: Value) -> Value {
        self.request(
            "tools/call",
            Some(json!({"name": name, "arguments": arguments})),
        )
        .await
    }

    pub async fn search(&mut self, arguments: Value) -> Value {
        self.search_calls += 1;
        self.call_tool("search", arguments).await
    }
}

pub fn tool_result(response: &Value) -> &Value {
    let result = response.get("result").unwrap_or_else(|| {
        panic!("expected a tool result, got {response}");
    });
    result
}

pub fn tool_structured(response: &Value) -> &Value {
    tool_result(response)
        .get("structuredContent")
        .unwrap_or_else(|| panic!("expected structuredContent, got {response}"))
}
