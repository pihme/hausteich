mod common;

use std::sync::Arc;

use common::TestServer;
use hausteich_client::{ApprovedSource, ClientResponse, ProposedSource, RegistrationState};
use rusqlite::Connection;
use serde_json::{json, Value};
use tokio::sync::Barrier;

async fn approve_source(ts: &TestServer, name: &str, kind: &str) -> ApprovedSource {
    let registration = ts
        .client
        .register(
            "imap-concurrency",
            &[ProposedSource {
                name: name.to_string(),
                kind: kind.to_string(),
            }],
        )
        .await
        .expect("registration succeeds");
    let response = ts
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
    match ts
        .client
        .poll_registration(&registration.registration_id, &registration.secret)
        .await
        .expect("poll succeeds")
    {
        RegistrationState::Approved { sources } => sources.into_iter().next().unwrap(),
        other => panic!("expected approved, got {other:?}"),
    }
}

async fn put_item(
    ts: &TestServer,
    source: &ApprovedSource,
    id: &str,
    body: &Value,
) -> ClientResponse {
    let path = format!("/v1/sources/{}/items/{id}", source.id);
    let bytes = serde_json::to_vec(body).expect("JSON body serializes");
    ts.client
        .send(
            "PUT",
            &path,
            Some(&source.token),
            Some("application/json"),
            Some(&bytes),
        )
        .await
        .expect("PUT request completes")
}

async fn search(ts: &TestServer, body: &Value) -> ClientResponse {
    ts.client
        .post_json("/v1/search", body)
        .await
        .expect("search request completes")
}

fn hits(response: &ClientResponse) -> Vec<Value> {
    assert_eq!(response.status, 200, "body: {}", response.text());
    let body: Value = response.json().expect("search JSON");
    body["hits"].as_array().expect("hits array").clone()
}

// TC-30, TC-84, TC-95: a search issued while a host-owned SQLite write
// transaction is open returns only committed state, succeeds without waiting
// for the writer, never shows a half-updated item, and sees the new state after
// commit.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn tc_30_tc_84_tc_95_search_during_host_write_transaction_sees_committed_state() {
    let ts = TestServer::start().await;
    let source = approve_source(&ts, "INBOX", "mail").await;
    let v1 = json!({
        "version": "v1",
        "format": "text/plain",
        "title": "Old title",
        "text": "oldword in version one",
        "author": "Alice",
        "container": "INBOX/Offers"
    });
    assert_eq!(put_item(&ts, &source, "m1", &v1).await.status, 201);

    let db_path = ts.data_dir.join("hausteich.sqlite3");
    let raw = Connection::open(&db_path).expect("raw host connection");
    raw.busy_timeout(std::time::Duration::from_secs(5))
        .expect("busy timeout");
    let doc_id: i64 = raw
        .query_row(
            "SELECT doc_id FROM items WHERE source_id = ?1 AND external_id = 'm1'",
            [&source.id],
            |row| row.get(0),
        )
        .expect("doc id");
    raw.execute_batch("BEGIN IMMEDIATE")
        .expect("begin host write transaction");

    // Update the search tables first, then the item row: both are uncommitted
    // halves of one replacement until the host transaction commits.
    raw.execute(
        "UPDATE hausteich_documents SET text = 'newword in version two'
         WHERE doc_id = ?1",
        [doc_id],
    )
    .expect("update search document");
    raw.execute(
        "UPDATE hausteich_chunk_rows SET text = 'newword in version two',
                heading_path = '[\"New title\"]'
         WHERE doc_id = ?1",
        [doc_id],
    )
    .expect("update search chunks");
    raw.execute(
        "UPDATE items SET version = 'v2', text = 'newword in version two',
                title = 'New title', author = 'Bob', container = 'Archive',
                updated_at = updated_at + 1
         WHERE source_id = ?1 AND external_id = 'm1'",
        [&source.id],
    )
    .expect("update item");

    let old_hits = hits(&search(&ts, &json!({"query": "oldword", "limit": 10})).await);
    assert_eq!(old_hits.len(), 1);
    assert_eq!(old_hits[0]["version"], "v1");
    assert_eq!(old_hits[0]["title"], "Old title");
    assert_eq!(old_hits[0]["author"], "Alice");
    assert!(old_hits[0]["text"].as_str().unwrap().contains("oldword"));

    let new_hits = hits(&search(&ts, &json!({"query": "newword", "limit": 10})).await);
    for hit in &new_hits {
        for passage in hit["passages"].as_array().unwrap() {
            let text = passage["text"].as_str().unwrap();
            assert!(
                !text.contains("newword"),
                "uncommitted replacement must not be searchable: {text:?}"
            );
        }
    }

    let item = ts
        .client
        .get(&format!("/v1/sources/{}/items/m1", source.id))
        .await
        .expect("GET item completes");
    assert_eq!(item.status, 200);
    let item: Value = item.json().expect("item JSON");
    assert_eq!(item["version"], "v1");
    assert_eq!(item["title"], "Old title");

    raw.execute_batch("COMMIT")
        .expect("commit host write transaction");

    let old_hits = hits(&search(&ts, &json!({"query": "oldword", "limit": 10})).await);
    for hit in &old_hits {
        for passage in hit["passages"].as_array().unwrap() {
            let text = passage["text"].as_str().unwrap();
            assert!(
                !text.contains("oldword"),
                "old committed text is gone after commit: {text:?}"
            );
        }
    }
    let new_hits = hits(&search(&ts, &json!({"query": "newword", "limit": 10})).await);
    assert_eq!(new_hits.len(), 1);
    assert_eq!(new_hits[0]["id"], "m1");
    assert_eq!(new_hits[0]["version"], "v2");
    assert_eq!(new_hits[0]["title"], "New title");
    assert_eq!(new_hits[0]["author"], "Bob");
    assert_eq!(new_hits[0]["container"], "Archive");
    assert!(new_hits[0]["text"].as_str().unwrap().contains("newword"));

    let item = ts
        .client
        .get(&format!("/v1/sources/{}/items/m1", source.id))
        .await
        .expect("GET item completes");
    let item: Value = item.json().expect("item JSON");
    assert_eq!(item["version"], "v2");
    assert_eq!(item["text"], "newword in version two");
}

// TC-30, TC-31, TC-95: concurrent IMAP-like writer updates and searches on
// the host's SQLite database all succeed, searches never fail while writes are
// in progress, and every hit shows one complete version of an item.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn tc_30_tc_31_tc_95_concurrent_imap_writers_and_searches() {
    let ts = TestServer::start().await;
    let source = approve_source(&ts, "INBOX", "mail").await;
    const ITEMS: usize = 4;
    const UPDATES: usize = 6;
    const SEARCHERS: usize = 3;
    const SEARCHES_PER_TASK: usize = 10;

    for index in 0..ITEMS {
        let body = json!({
            "version": "v1",
            "format": "text/plain",
            "title": format!("Old {index}"),
            "text": format!("sharedword oldword mail{index}")
        });
        assert_eq!(
            put_item(&ts, &source, &format!("mail-{index}"), &body)
                .await
                .status,
            201
        );
    }

    let barrier = Arc::new(Barrier::new(ITEMS + SEARCHERS + 1));
    let mut handles = Vec::new();
    for index in 0..ITEMS {
        let client = ts.client.clone();
        let source = source.clone();
        let barrier = Arc::clone(&barrier);
        handles.push(tokio::spawn(async move {
            barrier.wait().await;
            for update in 2..=(UPDATES + 1) {
                let body = json!({
                    "version": format!("v{update}"),
                    "format": "text/plain",
                    "title": format!("New {index} v{update}"),
                    "text": format!("sharedword newword mail{index} v{update}"),
                    "author": format!("Writer {index}"),
                    "container": format!("INBOX/Folder{index}")
                });
                let path = format!("/v1/sources/{}/items/mail-{index}", source.id);
                let bytes = serde_json::to_vec(&body).expect("JSON body serializes");
                let response = client
                    .send(
                        "PUT",
                        &path,
                        Some(&source.token),
                        Some("application/json"),
                        Some(&bytes),
                    )
                    .await
                    .expect("PUT request completes");
                assert_eq!(
                    response.status,
                    200,
                    "writer {index} update {update} failed: {}",
                    response.text()
                );
            }
        }));
    }
    for _ in 0..SEARCHERS {
        let client = ts.client.clone();
        let barrier = Arc::clone(&barrier);
        handles.push(tokio::spawn(async move {
            barrier.wait().await;
            for _ in 0..SEARCHES_PER_TASK {
                let response = client
                    .post_json("/v1/search", &json!({"query": "sharedword", "limit": 10}))
                    .await
                    .expect("search request completes");
                assert_eq!(
                    response.status,
                    200,
                    "search failed during writes: {}",
                    response.text()
                );
                let body: Value = response.json().expect("search JSON");
                let hits = body["hits"].as_array().expect("hits array");
                assert!(hits.len() <= ITEMS);
                for hit in hits {
                    let version = hit["version"].as_str().expect("version");
                    let title = hit["title"].as_str().expect("title");
                    let passages = hit["passages"].as_array().expect("passages");
                    assert!(!passages.is_empty());
                    let old_version = version == "v1";
                    if old_version {
                        assert!(title.starts_with("Old "), "mismatched title {title:?}");
                        for passage in passages {
                            let text = passage["text"].as_str().expect("passage text");
                            assert!(
                                !text.contains("newword"),
                                "old item metadata paired with new chunk: {text:?}"
                            );
                        }
                    } else {
                        assert!(
                            title.starts_with("New "),
                            "mismatched title {title:?} for {version}"
                        );
                        for passage in passages {
                            let text = passage["text"].as_str().expect("passage text");
                            assert!(
                                !text.contains("oldword"),
                                "new item metadata paired with old chunk: {text:?}"
                            );
                            assert!(text.contains("newword"));
                        }
                    }
                }
            }
        }));
    }

    // Release all tasks together after they have all started.
    barrier.wait().await;
    for handle in handles {
        handle.await.expect("task joins");
    }

    for index in 0..ITEMS {
        let response = ts
            .client
            .get(&format!("/v1/sources/{}/items/mail-{index}", source.id))
            .await
            .expect("GET item completes");
        assert_eq!(response.status, 200);
        let item: Value = response.json().expect("item JSON");
        assert_eq!(item["version"], format!("v{}", UPDATES + 1));
        assert_eq!(item["author"], format!("Writer {index}"));
    }
    let old_hits = hits(&search(&ts, &json!({"query": "oldword", "limit": 10})).await);
    for hit in &old_hits {
        for passage in hit["passages"].as_array().unwrap() {
            let text = passage["text"].as_str().unwrap();
            assert!(
                !text.contains("oldword"),
                "no old chunks remain after updates: {text:?}"
            );
        }
    }
    let new_hits = hits(&search(&ts, &json!({"query": "newword", "limit": 10})).await);
    assert_eq!(new_hits.len(), ITEMS);
}

// TC-31: several writer connections attempt updates of the same item at the
// same time; SQLite serializes the transactions (retrying busy errors) and all
// requests complete, leaving one coherent final item and no stale chunks.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn tc_31_concurrent_http_writers_serialize_same_item() {
    let ts = TestServer::start().await;
    let source = approve_source(&ts, "INBOX", "mail").await;
    let initial = json!({
        "version": "v0",
        "format": "text/plain",
        "title": "Initial",
        "text": "word0 initial"
    });
    assert_eq!(put_item(&ts, &source, "m1", &initial).await.status, 201);

    const WRITERS: usize = 6;
    let barrier = Arc::new(Barrier::new(WRITERS + 1));
    let mut handles = Vec::new();
    for index in 1..=WRITERS {
        let client = ts.client.clone();
        let source = source.clone();
        let barrier = Arc::clone(&barrier);
        handles.push(tokio::spawn(async move {
            let body = json!({
                "version": format!("v{index}"),
                "format": "text/plain",
                "title": format!("Writer {index}"),
                "text": format!("word{index} version {index}")
            });
            let path = format!("/v1/sources/{}/items/m1", source.id);
            let bytes = serde_json::to_vec(&body).expect("JSON body serializes");
            barrier.wait().await;
            let response = client
                .send(
                    "PUT",
                    &path,
                    Some(&source.token),
                    Some("application/json"),
                    Some(&bytes),
                )
                .await
                .expect("PUT request completes");
            assert_eq!(
                response.status,
                200,
                "writer {index} failed: {}",
                response.text()
            );
        }));
    }
    barrier.wait().await;
    for handle in handles {
        handle.await.expect("writer task joins");
    }

    let response = ts
        .client
        .get(&format!("/v1/sources/{}/items/m1", source.id))
        .await
        .expect("GET item completes");
    let item: Value = response.json().expect("item JSON");
    let final_version = item["version"].as_str().expect("version");
    let final_index: usize = final_version
        .strip_prefix('v')
        .expect("version format")
        .parse()
        .expect("version number");
    assert!((1..=WRITERS).contains(&final_index));
    assert_eq!(item["title"], format!("Writer {final_index}"));

    let final_hits = hits(
        &search(
            &ts,
            &json!({"query": format!("word{final_index}"), "limit": 10}),
        )
        .await,
    );
    assert_eq!(final_hits.len(), 1);
    assert_eq!(final_hits[0]["version"], final_version);
    for index in 0..=WRITERS {
        if index == final_index {
            continue;
        }
        let stale =
            hits(&search(&ts, &json!({"query": format!("word{index}"), "limit": 10})).await);
        for hit in &stale {
            for passage in hit["passages"].as_array().unwrap() {
                let text = passage["text"].as_str().unwrap();
                assert!(
                    !text.contains(&format!("word{index}")),
                    "stale word{index} remains after concurrent updates: {text:?}"
                );
            }
        }
    }
}
