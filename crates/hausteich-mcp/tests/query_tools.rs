mod common;

use common::{approved_source, deliver_item, McpProcess};
use hausteich_client::ItemPayload;
use hausteich_test_pond::TestPond;
use serde_json::{json, Value};

fn custom_fields(value: Value) -> serde_json::Map<String, Value> {
    value.as_object().expect("fields object").clone()
}

// TC-3, TC-72, TC-73, TC-74: an MCP client initializes the adapter, calls
// search and get_item, and receives the query interface's hits and full stored
// item unchanged through the separate process.
#[tokio::test]
async fn tc_3_tc_72_tc_73_tc_74_search_and_get_item_map_query_interface_results() {
    let ts = TestPond::start().await;
    let source = approved_source(&ts, "Personal", "mail").await;

    deliver_item(
        &ts,
        &source,
        "parent-1",
        &ItemPayload {
            version: "v1".to_string(),
            format: "text/plain".to_string(),
            text: "parent message body".to_string(),
            title: Some("Parent message".to_string()),
            ..Default::default()
        },
    )
    .await;
    let fields = custom_fields(json!({
        "recipients": ["bob@example.test", "carol@example.test"],
        "thread": "thread-1",
        "attachments": [{"name": "offer.pdf", "media_type": "application/pdf", "size": 42}],
        "nested": {"kept": true}
    }));
    deliver_item(
        &ts,
        &source,
        "msg-1",
        &ItemPayload {
            version: "v3".to_string(),
            format: "text/plain".to_string(),
            text: "the heatpumpkeyword appears in the stored body".to_string(),
            title: Some("Heat pump offer".to_string()),
            author: Some("Alice <alice@example.test>".to_string()),
            date: Some("2026-03-14T09:26:53Z".to_string()),
            container: Some("INBOX/Offers".to_string()),
            tags: vec!["\\Seen".to_string(), "offer".to_string()],
            privacy: Some("sensitive".to_string()),
            role: Some("attachment".to_string()),
            parent: Some("parent-1".to_string()),
            locator: Some("imap:message-id:offer-1@example.test".to_string()),
            content_hash: Some(
                "0a1b2c3d4e5f60718293a4b5c6d7e8f90a1b2c3d4e5f60718293a4b5c6d7e8f9".to_string(),
            ),
            fields: fields.clone(),
        },
    )
    .await;

    let mut mcp = McpProcess::spawn_for_server(&ts).await;
    mcp.initialize().await;

    let search_arguments = json!({
        "query": "heatpumpkeyword",
        "filters": {
            "sources": [source.id],
            "kinds": ["mail"]
        },
        "limit": 10
    });
    let search_response = mcp
        .call_tool(json!(10), "search", search_arguments.clone())
        .await;
    assert_eq!(search_response["jsonrpc"], "2.0");
    assert_eq!(search_response["id"], 10);
    let search_result = &search_response["result"];
    assert_eq!(search_result["isError"], false);
    let structured = &search_result["structuredContent"];
    let hits = structured["hits"].as_array().expect("hits array");
    let hit = hits
        .iter()
        .find(|hit| hit["id"] == "msg-1")
        .expect("matching item is searchable");
    assert_eq!(hit["source"], source.id);
    assert_eq!(hit["title"], "Heat pump offer");
    assert!(hit["text"]
        .as_str()
        .expect("hit text")
        .contains("heatpumpkeyword"));
    assert_eq!(hit["fields"], Value::Object(fields.clone()));
    assert_eq!(hit["privacy"], "sensitive");
    let content_text: Value = serde_json::from_str(
        search_result["content"][0]["text"]
            .as_str()
            .expect("text content"),
    )
    .expect("content JSON");
    assert_eq!(&content_text, structured);

    // The adapter returns the query interface's search response directly.
    let direct_search = ts
        .client
        .post_json("/v1/search", &search_arguments)
        .await
        .expect("direct search completes");
    assert_eq!(direct_search.status, 200);
    let direct_search_json: Value = direct_search.json().expect("search JSON");
    assert_eq!(structured, &direct_search_json);

    let item_response = mcp
        .call_tool(
            json!(11),
            "get_item",
            json!({"source": source.id, "id": "msg-1"}),
        )
        .await;
    assert_eq!(item_response["id"], 11);
    let item_result = &item_response["result"];
    assert_eq!(item_result["isError"], false);
    let item = &item_result["structuredContent"];
    assert_eq!(item["source"], source.id);
    assert_eq!(item["id"], "msg-1");
    assert_eq!(item["version"], "v3");
    assert_eq!(item["format"], "text/plain");
    assert_eq!(
        item["text"],
        "the heatpumpkeyword appears in the stored body"
    );
    assert_eq!(item["title"], "Heat pump offer");
    assert_eq!(item["author"], "Alice <alice@example.test>");
    assert_eq!(item["date"], "2026-03-14T09:26:53Z");
    assert_eq!(item["container"], "INBOX/Offers");
    assert_eq!(item["tags"], json!(["\\Seen", "offer"]));
    assert_eq!(item["privacy"], "sensitive");
    assert_eq!(item["role"], "attachment");
    assert_eq!(item["parent"], "parent-1");
    assert_eq!(item["locator"], "imap:message-id:offer-1@example.test");
    assert_eq!(
        item["content_hash"], "0a1b2c3d4e5f60718293a4b5c6d7e8f90a1b2c3d4e5f60718293a4b5c6d7e8f9",
        "the item carries its content hash"
    );
    assert_eq!(item["fields"], Value::Object(fields));
    let item_text: Value = serde_json::from_str(
        item_result["content"][0]["text"]
            .as_str()
            .expect("text content"),
    )
    .expect("content JSON");
    assert_eq!(&item_text, item);

    let direct_item = ts
        .client
        .get(&format!("/v1/sources/{}/items/msg-1", source.id))
        .await
        .expect("direct item read completes");
    assert_eq!(direct_item.status, 200);
    let direct_item_json: Value = direct_item.json().expect("item JSON");
    assert_eq!(item, &direct_item_json);

    mcp.shutdown().await;
}
