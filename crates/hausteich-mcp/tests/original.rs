mod common;

use std::time::Duration;

use base64::Engine as _;
use common::{approved_source, deliver_item, McpProcess};
use hausteich_client::ItemPayload;
use hausteich_test_pond::FetchConfig;
use hausteich_test_pond::TestPond;
use serde_json::{json, Value};

// TC-75: get_original returns the exact original bytes base64-encoded together
// with media_type, title, extension, size, source and id when the Rinnsal hands
// the original out.
#[tokio::test]
async fn tc_75_get_original_returns_exact_base64_bytes_and_metadata() {
    let ts = TestPond::start_with_fetch_config(FetchConfig {
        timeout: Duration::from_secs(2),
        max_original_bytes: 1024,
    })
    .await;
    let source = approved_source(&ts, "Personal", "mail").await;
    deliver_item(
        &ts,
        &source,
        "msg-1",
        &ItemPayload {
            version: "v1".to_string(),
            format: "text/plain".to_string(),
            text: "stored fallback text must not be returned".to_string(),
            title: Some("Heat pump offer".to_string()),
            locator: Some("imap:message-id:offer-1@example.test".to_string()),
            ..Default::default()
        },
    )
    .await;

    let raw: Vec<u8> =
        b"From: Alice <alice@example.test>\r\nSubject: Heat pump offer\r\n\r\nraw\x00body\r\n"
            .to_vec();
    let long_poll = tokio::spawn({
        let client = ts.client.clone();
        let source_id = source.id.clone();
        let token = source.token.clone();
        async move { client.long_poll_fetch(&source_id, &token).await }
    });
    ts.wait_for_online(&source.id, true, Duration::from_secs(2))
        .await;

    let mut mcp = McpProcess::spawn_for_server(&ts).await;
    mcp.initialize().await;
    mcp.send(&json!({
        "jsonrpc": "2.0",
        "id": 7,
        "method": "tools/call",
        "params": {
            "name": "get_original",
            "arguments": {"source": source.id, "id": "msg-1"}
        }
    }))
    .await;

    let task = tokio::time::timeout(Duration::from_secs(2), long_poll)
        .await
        .expect("fetch task arrives")
        .expect("long-poll task succeeds")
        .expect("long-poll returns a fetch");
    assert_eq!(task.id, "msg-1");
    assert_eq!(
        task.locator.as_deref(),
        Some("imap:message-id:offer-1@example.test")
    );
    let put = ts
        .client
        .put_fetch_original(
            &source.id,
            &task.fetch_id,
            &source.token,
            "message/rfc822",
            &raw,
        )
        .await
        .expect("fetch PUT completes");
    assert_eq!(put.status, 204, "body: {}", put.text());

    let response = mcp.recv().await;
    assert_eq!(response["jsonrpc"], "2.0");
    assert_eq!(response["id"], 7);
    let result = &response["result"];
    assert_eq!(result["isError"], false);
    let structured = &result["structuredContent"];
    assert_eq!(
        structured["content_base64"],
        base64::engine::general_purpose::STANDARD.encode(&raw)
    );
    assert_eq!(
        base64::engine::general_purpose::STANDARD
            .decode(structured["content_base64"].as_str().expect("base64"))
            .expect("valid base64"),
        raw
    );
    assert_eq!(structured["media_type"], "message/rfc822");
    assert_eq!(structured["title"], "Heat pump offer");
    assert_eq!(structured["extension"], "eml");
    assert_eq!(structured["size"], raw.len());
    assert_eq!(structured["source"], source.id);
    assert_eq!(structured["id"], "msg-1");
    assert!(
        structured.get("text").is_none(),
        "original response must not carry stored text: {structured}"
    );
    let content_text: Value =
        serde_json::from_str(result["content"][0]["text"].as_str().expect("text content"))
            .expect("content JSON");
    assert_eq!(&content_text, structured);
    assert!(!response.to_string().contains("stored fallback text"));

    mcp.shutdown().await;
}

// TC-70, TC-75: get_original maps 503 (offline or timeout) to structured
// `status: 503` + `retry_after_seconds`, maps 410 to structured `status: 410`,
// and never falls back to stored text.
#[tokio::test]
async fn tc_70_tc_75_get_original_reports_503_and_410_without_stored_text_fallback() {
    let ts = TestPond::start_with_fetch_config(FetchConfig {
        timeout: Duration::from_millis(150),
        max_original_bytes: 1024,
    })
    .await;
    let source = approved_source(&ts, "Personal", "mail").await;
    deliver_item(
        &ts,
        &source,
        "msg-1",
        &ItemPayload {
            version: "v1".to_string(),
            format: "text/plain".to_string(),
            text: "fallbackword stored text only".to_string(),
            title: Some("Unavailable original".to_string()),
            locator: Some("locator-1".to_string()),
            ..Default::default()
        },
    )
    .await;

    let mut mcp = McpProcess::spawn_for_server(&ts).await;
    mcp.initialize().await;

    // Source offline before any Rinnsal long-poll: 503 with Retry-After: 30.
    let response = mcp
        .call_tool(
            json!(20),
            "get_original",
            json!({"source": source.id, "id": "msg-1"}),
        )
        .await;
    assert_eq!(response["id"], 20);
    let result = &response["result"];
    assert_eq!(result["isError"], true);
    let structured = &result["structuredContent"];
    assert_eq!(
        structured,
        &json!({"status": 503, "retry_after_seconds": 30})
    );
    let content_text: Value =
        serde_json::from_str(result["content"][0]["text"].as_str().expect("text content"))
            .expect("content JSON");
    assert_eq!(&content_text, structured);
    let serialized = response.to_string();
    assert!(!serialized.contains("fallbackword"));
    assert!(structured.get("text").is_none());
    assert!(structured.get("content_base64").is_none());

    // Gone original reported by the Rinnsal: structured status 410.
    let long_poll = tokio::spawn({
        let client = ts.client.clone();
        let source_id = source.id.clone();
        let token = source.token.clone();
        async move { client.long_poll_fetch(&source_id, &token).await }
    });
    ts.wait_for_online(&source.id, true, Duration::from_secs(2))
        .await;
    mcp.send(&json!({
        "jsonrpc": "2.0",
        "id": 21,
        "method": "tools/call",
        "params": {
            "name": "get_original",
            "arguments": {"source": source.id, "id": "msg-1"}
        }
    }))
    .await;
    let task = tokio::time::timeout(Duration::from_secs(2), long_poll)
        .await
        .expect("fetch task arrives")
        .expect("long-poll task succeeds")
        .expect("long-poll returns a fetch");
    let gone = ts
        .client
        .put_fetch_gone(&source.id, &task.fetch_id, &source.token)
        .await
        .expect("gone PUT completes");
    assert_eq!(gone.status, 204);
    let response = mcp.recv().await;
    assert_eq!(response["id"], 21);
    let result = &response["result"];
    assert_eq!(result["isError"], true);
    let structured = &result["structuredContent"];
    assert_eq!(structured, &json!({"status": 410}));
    assert!(!response.to_string().contains("fallbackword"));
    assert!(structured.get("text").is_none());
    assert!(structured.get("content_base64").is_none());

    // Online Rinnsal that does not answer within the server timeout: 503 again.
    let long_poll = tokio::spawn({
        let client = ts.client.clone();
        let source_id = source.id.clone();
        let token = source.token.clone();
        async move { client.long_poll_fetch(&source_id, &token).await }
    });
    ts.wait_for_online(&source.id, true, Duration::from_secs(2))
        .await;
    mcp.send(&json!({
        "jsonrpc": "2.0",
        "id": 22,
        "method": "tools/call",
        "params": {
            "name": "get_original",
            "arguments": {"source": source.id, "id": "msg-1"}
        }
    }))
    .await;
    let _task = tokio::time::timeout(Duration::from_secs(2), long_poll)
        .await
        .expect("fetch task arrives")
        .expect("long-poll task succeeds")
        .expect("long-poll returns a fetch");
    let response = mcp.recv().await;
    assert_eq!(response["id"], 22);
    let result = &response["result"];
    assert_eq!(result["isError"], true);
    let structured = &result["structuredContent"];
    assert_eq!(
        structured,
        &json!({"status": 503, "retry_after_seconds": 30})
    );
    assert!(!response.to_string().contains("fallbackword"));
    assert!(structured.get("text").is_none());
    assert!(structured.get("content_base64").is_none());

    mcp.shutdown().await;
}
