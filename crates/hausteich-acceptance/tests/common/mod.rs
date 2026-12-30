//! HTML readers and the in-process MCP stand-in for the acceptance suite.
//!
//! The pond is `hausteich_test_pond::TestPond`. This file does not start
//! Hausteich: a copy here would put the server into the acceptance library
//! only if it moved out of the tests, and the suite starts the pond through
//! the test pond instead.

#![allow(dead_code)]

use hausteich_client::PinnedClient;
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
