mod common;

use common::McpProcess;
use serde_json::{json, Value};

// TC-72, TC-3: the separate MCP process speaks JSON-RPC 2.0 over stdio:
// initialize/initialized handshake, tools/list offers exactly the three
// read-only tools, notifications get no reply, and protocol errors are JSON-RPC
// errors.
#[tokio::test]
async fn tc_72_tc_3_mcp_stdio_protocol_and_three_tools() {
    // No server is contacted by protocol methods; pinned config is validated at
    // startup, so a valid-format unreachable endpoint is enough here.
    let mut mcp = McpProcess::spawn(
        &[
            "--server-url",
            "https://127.0.0.1:9",
            "--fingerprint",
            "0000000000000000000000000000000000000000000000000000000000000000",
        ],
        &[],
    )
    .await;

    let init = mcp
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
    assert_eq!(init["jsonrpc"], "2.0");
    assert_eq!(init["id"], 1);
    assert_eq!(init["result"]["protocolVersion"], "2025-06-18");
    assert!(init["result"]["capabilities"].get("tools").is_some());
    assert_eq!(init["result"]["serverInfo"]["name"], "hausteich-mcp");

    // The initialized notification produces no response; the next response is
    // for the tools/list request that follows it.
    mcp.send(&json!({
        "jsonrpc": "2.0",
        "method": "notifications/initialized"
    }))
    .await;
    let tools = mcp.request(json!(2), "tools/list", None).await;
    assert_eq!(tools["id"], 2);
    let tools = tools["result"]["tools"].as_array().expect("tools array");
    let names: Vec<&str> = tools
        .iter()
        .map(|tool| tool["name"].as_str().expect("tool name"))
        .collect();
    assert_eq!(names, vec!["search", "get_item", "get_original"]);
    for tool in tools {
        assert_eq!(tool["inputSchema"]["type"], "object");
        assert!(tool["description"].is_string());
    }

    // Parse error: id null, code -32700, and the process keeps serving.
    mcp.send_raw("{not valid json").await;
    let parse_error = mcp.recv().await;
    assert_eq!(parse_error["id"], Value::Null);
    assert_eq!(parse_error["error"]["code"], -32700);

    // Unknown method: -32601, preserving a string id.
    let unknown_method = mcp.request(json!("str-id"), "resources/list", None).await;
    assert_eq!(unknown_method["id"], "str-id");
    assert_eq!(unknown_method["error"]["code"], -32601);

    // Invalid request shape: -32600.
    mcp.send(&json!({"jsonrpc": "1.0", "id": 3, "method": "tools/list"}))
        .await;
    let invalid_request = mcp.recv().await;
    assert_eq!(invalid_request["error"]["code"], -32600);

    // Unknown tool: -32602.
    let unknown_tool = mcp
        .request(
            json!(4),
            "tools/call",
            Some(json!({"name": "send_mail", "arguments": {}})),
        )
        .await;
    assert_eq!(unknown_tool["error"]["code"], -32602);

    // Invalid tool arguments: -32602.
    let missing_args = mcp
        .request(
            json!(5),
            "tools/call",
            Some(json!({"name": "get_item", "arguments": {"source": "s"}})),
        )
        .await;
    assert_eq!(missing_args["error"]["code"], -32602);

    mcp.shutdown().await;
}

// TC-72: environment variables and a JSON config file configure the same
// pinned connection as CLI flags.
#[tokio::test]
async fn tc_72_config_via_environment_and_config_file() {
    let dir = tempfile::tempdir().expect("tempdir");
    let config_path = dir.path().join("mcp.json");
    std::fs::write(
        &config_path,
        json!({
            "server_url": "https://127.0.0.1:9",
            "fingerprint": "0000000000000000000000000000000000000000000000000000000000000000"
        })
        .to_string(),
    )
    .expect("write config");

    let mut mcp = McpProcess::spawn(&["--config", config_path.to_str().unwrap()], &[]).await;
    mcp.initialize().await;
    mcp.shutdown().await;

    let mut mcp = McpProcess::spawn(
        &[],
        &[
            ("HAUSTEICH_SERVER_URL", "https://127.0.0.1:9"),
            (
                "HAUSTEICH_FINGERPRINT",
                "0000000000000000000000000000000000000000000000000000000000000000",
            ),
        ],
    )
    .await;
    mcp.initialize().await;
    mcp.shutdown().await;
}
