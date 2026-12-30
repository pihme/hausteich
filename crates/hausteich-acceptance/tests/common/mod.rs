//! HTML readers and the in-process MCP stand-in for the acceptance suite.
//!
//! The pond is `hausteich_test_pond::TestPond`. This file does not start
//! Hausteich: a copy here would put the server into the acceptance library
//! only if it moved out of the tests, and the suite starts the pond through
//! the test pond instead.

#![allow(dead_code)]

use std::path::{Path, PathBuf};

use hausteich_client::PinnedClient;
use hausteich_rinnsal_folder::config::{RinnsalConfig as FolderConfig, RootConfig};
use hausteich_test_pond::TestPond;
use serde_json::{json, Value};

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

/// A folder of its own for one computer, with its own home directory so the
/// walk's symlink check sees an ordinary tree.
pub struct Computer {
    pub _dir: tempfile::TempDir,
    pub root: PathBuf,
}

impl Computer {
    pub fn new() -> Self {
        let dir = tempfile::tempdir().expect("tempdir");
        let root = std::fs::canonicalize(dir.path())
            .expect("canonical temp dir")
            .join("home")
            .join("docs");
        std::fs::create_dir_all(&root).expect("root");
        Self { _dir: dir, root }
    }

    /// Writes a file below the root, below `relative` (which may hold `/`).
    pub fn write(&self, relative: &str, content: impl AsRef<[u8]>) -> PathBuf {
        let path = self.root.join(relative);
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).expect("parent directories");
        }
        std::fs::write(&path, content).expect("write file");
        path
    }

    /// The path below the root, as the walk sees it.
    pub fn path(&self, relative: &str) -> PathBuf {
        self.root.join(relative)
    }
}

/// The one `docs` root of `root` that a folder Rinnsal on `computer` walks,
/// with `blacklist` as the first-cut list of excluded names.
pub fn folder_config(
    ts: &TestPond,
    computer: &str,
    root: &Path,
    blacklist: &[&str],
) -> FolderConfig {
    FolderConfig {
        computer_name: computer.to_string(),
        server_url: ts.base_url(),
        fingerprint: ts.fingerprint(),
        state_file: ts
            .data_dir
            .join("state")
            .join(format!("folder-{computer}.json")),
        poll_interval_ms: 10,
        sync_interval_secs: 300,
        roots: vec![RootConfig {
            name: "docs".to_string(),
            path: root.to_path_buf(),
        }],
        blacklist: blacklist.iter().map(|entry| entry.to_string()).collect(),
        skip_names: Vec::new(),
        max_file_bytes: 1024 * 1024,
        docling: None,
    }
}

/// The first ten hits of a search, best first (REQ-65).
pub async fn search_hits(ts: &TestPond, query: &str) -> Vec<Value> {
    let response = ts
        .client
        .post_json("/v1/search", &json!({"query": query, "limit": 10}))
        .await
        .expect("search request completes");
    assert_eq!(response.status, 200, "body: {}", response.text());
    let body: Value = response.json().expect("search JSON");
    let hits = body["hits"].as_array().expect("hits array").clone();
    assert!(hits.len() <= 10, "a search returns at most ten hits");
    hits
}

/// The one hit whose source and id are `source` and `id` within the first ten
/// hits.
pub fn hit_of<'a>(hits: &'a [Value], source: &str, id: &str) -> &'a Value {
    hits.iter()
        .find(|hit| hit["source"] == source && hit["id"] == id)
        .unwrap_or_else(|| panic!("expected {source}/{id} within the first ten hits: {hits:?}"))
}

pub fn passages_of(hit: &Value) -> String {
    hit["passages"]
        .as_array()
        .expect("passages")
        .iter()
        .filter_map(|passage| passage["text"].as_str())
        .collect::<Vec<_>>()
        .join("\n")
}

/// Every hit in the first ten that carries `needle` in one of its passages.
pub fn hits_containing<'a>(hits: &'a [Value], needle: &str) -> Vec<&'a Value> {
    hits.iter()
        .filter(|hit| passages_of(hit).contains(needle))
        .collect()
}
