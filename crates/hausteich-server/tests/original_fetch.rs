mod common;

use std::time::Duration;

use common::TestServer;
use hausteich_client::{ApprovedSource, ProposedSource, RegistrationState};
use hausteich_server::FetchConfig;

async fn approve_source(ts: &TestServer, name: &str, kind: &str) -> ApprovedSource {
    let registration = ts
        .client
        .register(
            "imap-test",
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

async fn deliver_item(
    ts: &TestServer,
    source: &ApprovedSource,
    id: &str,
    text: &str,
    locator: &str,
) {
    let payload = hausteich_client::ItemPayload {
        version: "v1".to_string(),
        format: "text/plain".to_string(),
        text: text.to_string(),
        locator: Some(locator.to_string()),
        ..Default::default()
    };
    let response = ts
        .client
        .put_item(&source.id, id, &source.token, &payload)
        .await
        .expect("put item request completes");
    assert_eq!(response.status, 201, "body: {}", response.text());
}

fn source_online(ts: &TestServer, source_id: &str) -> bool {
    let conn =
        rusqlite::Connection::open(ts.data_dir.join("hausteich.sqlite3")).expect("open database");
    let online: i64 = conn
        .query_row(
            "SELECT online FROM sources WHERE id = ?1",
            [source_id],
            |row| row.get(0),
        )
        .expect("source status row");
    online != 0
}

async fn wait_until(timeout: Duration, mut condition: impl FnMut() -> bool) {
    let deadline = tokio::time::Instant::now() + timeout;
    while tokio::time::Instant::now() < deadline {
        if condition() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    panic!("condition was not met within {timeout:?}");
}

// TC-26, TC-27, TC-69: a source's long-poll stays open and marks the source
// online, the fetch PUT delivers exact raw bytes with their media type, and
// the open call ending marks the source offline.
#[tokio::test]
async fn tc_26_tc_27_tc_69_online_fetch_returns_raw_original_and_media_type() {
    let ts = TestServer::start().await;
    let source = approve_source(&ts, "Personal", "mail").await;
    deliver_item(
        &ts,
        &source,
        "msg-1",
        "stored text stays here",
        "imap:message-id:original-1@example.test",
    )
    .await;

    assert!(!source_online(&ts, &source.id), "source starts offline");

    let long_poll = tokio::spawn({
        let client = ts.client.clone();
        let source_id = source.id.clone();
        let token = source.token.clone();
        async move { client.long_poll_fetch(&source_id, &token).await }
    });
    wait_until(Duration::from_secs(2), || source_online(&ts, &source.id)).await;

    let original = tokio::spawn({
        let client = ts.client.clone();
        let source_id = source.id.clone();
        async move { client.get_original(&source_id, "msg-1").await }
    });

    let task = tokio::time::timeout(Duration::from_secs(2), long_poll)
        .await
        .expect("fetch task arrives")
        .expect("long-poll task succeeds")
        .expect("long-poll returns a fetch");
    assert_eq!(task.id, "msg-1");
    assert_eq!(
        task.locator.as_deref(),
        Some("imap:message-id:original-1@example.test")
    );
    assert!(!task.fetch_id.is_empty());

    let raw = b"From: Alice <alice@example.test>\r\nSubject: Raw\r\n\r\nbody\x00bytes\r\n";
    let put = ts
        .client
        .put_fetch_original(
            &source.id,
            &task.fetch_id,
            &source.token,
            "message/rfc822",
            raw,
        )
        .await
        .expect("fetch PUT completes");
    assert_eq!(put.status, 204, "body: {}", put.text());

    let response = tokio::time::timeout(Duration::from_secs(2), original)
        .await
        .expect("original request finishes")
        .expect("task succeeds")
        .expect("request completes");
    assert_eq!(response.status, 200, "body: {}", response.text());
    assert_eq!(response.body, raw, "exact raw original bytes");
    assert_eq!(response.content_type.as_deref(), Some("message/rfc822"));

    wait_until(Duration::from_secs(2), || !source_online(&ts, &source.id)).await;

    // Offline after the long-poll ends: original is unavailable while stored
    // text is still readable.
    let offline = ts
        .client
        .get_original(&source.id, "msg-1")
        .await
        .expect("original request completes");
    assert_eq!(offline.status, 503);
    let item = ts
        .client
        .get(&format!("/v1/sources/{}/items/msg-1", source.id))
        .await
        .expect("item read completes");
    assert_eq!(item.status, 200);
    assert!(item.text().contains("stored text stays here"));
}

async fn start_long_poll(
    ts: &TestServer,
    source: &ApprovedSource,
) -> tokio::task::JoinHandle<Result<hausteich_client::FetchTask, hausteich_client::ClientError>> {
    let handle = tokio::spawn({
        let client = ts.client.clone();
        let source_id = source.id.clone();
        let token = source.token.clone();
        async move { client.long_poll_fetch(&source_id, &token).await }
    });
    wait_until(Duration::from_secs(2), || source_online(ts, &source.id)).await;
    handle
}

// TC-29, TC-70, TC-94: offline or unanswered fetches return 503 with
// Retry-After: 30 and no content, gone returns 410 with no content, and stored
// text remains readable and searchable without being used as a fallback.
#[tokio::test]
async fn tc_29_tc_70_tc_94_offline_timeout_gone_and_no_stored_text_fallback() {
    let ts = TestServer::start_with_fetch_config(FetchConfig {
        timeout: Duration::from_millis(150),
        max_original_bytes: 1024,
    })
    .await;
    let source = approve_source(&ts, "Personal", "mail").await;
    deliver_item(
        &ts,
        &source,
        "msg-1",
        "fallbackword is only stored text",
        "locator-1",
    )
    .await;

    // Offline before any Rinnsal connects.
    let offline = ts
        .client
        .get_original(&source.id, "msg-1")
        .await
        .expect("original request completes");
    assert_eq!(offline.status, 503);
    assert_eq!(offline.retry_after, Some(30));
    assert!(
        offline.body.is_empty(),
        "503 must not carry stored text or any content: {:?}",
        offline.body
    );

    // Stored text stays readable and searchable while offline.
    let search = ts
        .client
        .post_json(
            "/v1/search",
            &serde_json::json!({"query": "fallbackword", "limit": 10}),
        )
        .await
        .expect("search completes");
    assert_eq!(search.status, 200);
    let hits: serde_json::Value = search.json().expect("search JSON");
    assert_eq!(hits["hits"].as_array().unwrap().len(), 1);
    let item = ts
        .client
        .get(&format!("/v1/sources/{}/items/msg-1", source.id))
        .await
        .expect("item read completes");
    assert_eq!(item.status, 200);
    assert!(item.text().contains("fallbackword is only stored text"));

    // A reported gone original returns 410 with no content.
    let long_poll = start_long_poll(&ts, &source).await;
    let original = tokio::spawn({
        let client = ts.client.clone();
        let source_id = source.id.clone();
        async move { client.get_original(&source_id, "msg-1").await }
    });
    let task = tokio::time::timeout(Duration::from_secs(2), long_poll)
        .await
        .expect("fetch task arrives")
        .expect("long-poll task succeeds")
        .expect("long-poll returns a fetch");
    let gone_put = ts
        .client
        .put_fetch_gone(&source.id, &task.fetch_id, &source.token)
        .await
        .expect("gone PUT completes");
    assert_eq!(gone_put.status, 204);
    let gone = tokio::time::timeout(Duration::from_secs(2), original)
        .await
        .expect("original request finishes")
        .expect("task succeeds")
        .expect("request completes");
    assert_eq!(gone.status, 410);
    assert!(gone.body.is_empty(), "410 must have no content");

    // No answer within the configured timeout: 503 + Retry-After: 30, empty.
    let long_poll = start_long_poll(&ts, &source).await;
    let original = tokio::spawn({
        let client = ts.client.clone();
        let source_id = source.id.clone();
        async move { client.get_original(&source_id, "msg-1").await }
    });
    let task = tokio::time::timeout(Duration::from_secs(2), long_poll)
        .await
        .expect("fetch task arrives")
        .expect("long-poll task succeeds")
        .expect("long-poll returns a fetch");
    let timeout_response = tokio::time::timeout(Duration::from_secs(2), original)
        .await
        .expect("timeout response arrives promptly")
        .expect("task succeeds")
        .expect("request completes");
    assert_eq!(timeout_response.status, 503);
    assert_eq!(timeout_response.retry_after, Some(30));
    assert!(timeout_response.body.is_empty());

    // A late answer for an expired fetch is rejected and does not deliver.
    let late = ts
        .client
        .put_fetch_gone(&source.id, &task.fetch_id, &source.token)
        .await
        .expect("late PUT completes");
    assert_eq!(late.status, 404);
}

// TC-26, TC-29: a long-poll that is dropped without a task ends the call and
// marks the source offline.
#[tokio::test]
async fn tc_26_tc_29_dropped_long_poll_marks_source_offline() {
    let ts = TestServer::start().await;
    let source = approve_source(&ts, "Personal", "mail").await;
    deliver_item(&ts, &source, "msg-1", "text", "locator").await;

    let long_poll = start_long_poll(&ts, &source).await;
    assert!(source_online(&ts, &source.id));
    long_poll.abort();
    wait_until(Duration::from_secs(2), || !source_online(&ts, &source.id)).await;

    let response = ts
        .client
        .get_original(&source.id, "msg-1")
        .await
        .expect("original request completes");
    assert_eq!(response.status, 503);
    assert_eq!(response.retry_after, Some(30));
}

// TC-69: originals up to the configured limit pass through with their media
// type, and larger ones return a clear 413 error.
#[tokio::test]
async fn tc_69_original_size_limit_passes_up_to_limit_and_rejects_above() {
    let ts = TestServer::start_with_fetch_config(FetchConfig {
        timeout: Duration::from_secs(2),
        max_original_bytes: 1024,
    })
    .await;
    let source = approve_source(&ts, "Personal", "mail").await;
    deliver_item(&ts, &source, "msg-1", "stored", "locator").await;

    let exact = vec![b'A'; 1024];
    let long_poll = start_long_poll(&ts, &source).await;
    let original = tokio::spawn({
        let client = ts.client.clone();
        let source_id = source.id.clone();
        async move { client.get_original(&source_id, "msg-1").await }
    });
    let task = tokio::time::timeout(Duration::from_secs(2), long_poll)
        .await
        .expect("fetch task arrives")
        .expect("task succeeds")
        .expect("fetch");
    let put = ts
        .client
        .put_fetch_original(
            &source.id,
            &task.fetch_id,
            &source.token,
            "application/octet-stream",
            &exact,
        )
        .await
        .expect("PUT completes");
    assert_eq!(put.status, 204, "body: {}", put.text());
    let response = tokio::time::timeout(Duration::from_secs(2), original)
        .await
        .expect("original response")
        .expect("task succeeds")
        .expect("request completes");
    assert_eq!(response.status, 200);
    assert_eq!(response.body, exact);
    assert_eq!(
        response.content_type.as_deref(),
        Some("application/octet-stream")
    );

    let too_big = vec![b'B'; 1025];
    let long_poll = start_long_poll(&ts, &source).await;
    let original = tokio::spawn({
        let client = ts.client.clone();
        let source_id = source.id.clone();
        async move { client.get_original(&source_id, "msg-1").await }
    });
    let task = tokio::time::timeout(Duration::from_secs(2), long_poll)
        .await
        .expect("fetch task arrives")
        .expect("task succeeds")
        .expect("fetch");
    let put = ts
        .client
        .put_fetch_original(
            &source.id,
            &task.fetch_id,
            &source.token,
            "application/octet-stream",
            &too_big,
        )
        .await
        .expect("PUT completes");
    assert_eq!(put.status, 413, "body: {}", put.text());
    assert!(
        put.text().contains("maximum"),
        "clear error: {}",
        put.text()
    );
    let response = tokio::time::timeout(Duration::from_secs(2), original)
        .await
        .expect("original response")
        .expect("task succeeds")
        .expect("request completes");
    assert_eq!(response.status, 413);
    assert!(
        response.text().contains("maximum"),
        "clear error: {}",
        response.text()
    );

    // A Rinnsal can also report too_large without transferring the bytes.
    let long_poll = start_long_poll(&ts, &source).await;
    let original = tokio::spawn({
        let client = ts.client.clone();
        let source_id = source.id.clone();
        async move { client.get_original(&source_id, "msg-1").await }
    });
    let task = tokio::time::timeout(Duration::from_secs(2), long_poll)
        .await
        .expect("fetch task arrives")
        .expect("task succeeds")
        .expect("fetch");
    let put = ts
        .client
        .put_fetch_too_large(&source.id, &task.fetch_id, &source.token, Some(60_000_000))
        .await
        .expect("PUT completes");
    assert_eq!(put.status, 204);
    let response = tokio::time::timeout(Duration::from_secs(2), original)
        .await
        .expect("original response")
        .expect("task succeeds")
        .expect("request completes");
    assert_eq!(response.status, 413);
}

// TC-71: Hausteich keeps no originals; every fetch goes to the Rinnsal again
// and an offline source never replays a previous original.
#[tokio::test]
async fn tc_71_every_fetch_goes_to_the_rinnsal_again() {
    let ts = TestServer::start().await;
    let source = approve_source(&ts, "Personal", "mail").await;
    deliver_item(&ts, &source, "msg-1", "stored", "locator").await;

    for bytes in [b"first-original".as_slice(), b"second-original".as_slice()] {
        let long_poll = start_long_poll(&ts, &source).await;
        let original = tokio::spawn({
            let client = ts.client.clone();
            let source_id = source.id.clone();
            async move { client.get_original(&source_id, "msg-1").await }
        });
        let task = tokio::time::timeout(Duration::from_secs(2), long_poll)
            .await
            .expect("fetch task arrives")
            .expect("task succeeds")
            .expect("fetch");
        let put = ts
            .client
            .put_fetch_original(
                &source.id,
                &task.fetch_id,
                &source.token,
                "message/rfc822",
                bytes,
            )
            .await
            .expect("PUT completes");
        assert_eq!(put.status, 204);
        let response = tokio::time::timeout(Duration::from_secs(2), original)
            .await
            .expect("original response")
            .expect("task succeeds")
            .expect("request completes");
        assert_eq!(response.status, 200);
        assert_eq!(response.body, bytes);
    }

    let offline = ts
        .client
        .get_original(&source.id, "msg-1")
        .await
        .expect("offline request completes");
    assert_eq!(offline.status, 503);
    assert!(offline.body.is_empty());
}

// TC-8, TC-26, TC-27, TC-28: fetch endpoints require the source's own token;
// one source cannot open a long-poll for another or answer another source's
// fetch id.
#[tokio::test]
async fn tc_08_tc_26_tc_27_tc_28_fetch_auth_and_source_isolation() {
    let ts = TestServer::start().await;
    let source_a = approve_source(&ts, "A", "mail").await;
    let source_b = approve_source(&ts, "B", "mail").await;
    deliver_item(&ts, &source_a, "msg-a", "text a", "locator-a").await;
    deliver_item(&ts, &source_b, "msg-b", "text b", "locator-b").await;

    let missing = ts
        .client
        .send(
            "GET",
            &format!("/v1/sources/{}/fetches", source_a.id),
            None,
            None,
            None,
        )
        .await
        .expect("request completes");
    assert_eq!(missing.status, 401);

    let wrong_source = ts
        .client
        .send(
            "GET",
            &format!("/v1/sources/{}/fetches", source_a.id),
            Some(&source_b.token),
            None,
            None,
        )
        .await
        .expect("request completes");
    assert_eq!(wrong_source.status, 403);

    let long_poll = start_long_poll(&ts, &source_a).await;
    let original = tokio::spawn({
        let client = ts.client.clone();
        let source_id = source_a.id.clone();
        async move { client.get_original(&source_id, "msg-a").await }
    });
    let task = tokio::time::timeout(Duration::from_secs(2), long_poll)
        .await
        .expect("fetch task arrives")
        .expect("task succeeds")
        .expect("fetch");

    let fetch_path_a = format!("/v1/sources/{}/fetches/{}", source_a.id, task.fetch_id);
    let fetch_path_b = format!("/v1/sources/{}/fetches/{}", source_b.id, task.fetch_id);

    let no_auth = ts
        .client
        .send(
            "PUT",
            &fetch_path_a,
            None,
            Some("message/rfc822"),
            Some(b"x"),
        )
        .await
        .expect("request completes");
    assert_eq!(no_auth.status, 401);

    let wrong_token = ts
        .client
        .send(
            "PUT",
            &fetch_path_a,
            Some(&source_b.token),
            Some("message/rfc822"),
            Some(b"x"),
        )
        .await
        .expect("request completes");
    assert_eq!(wrong_token.status, 403);

    // A valid token for B on B's path cannot answer A's fetch id.
    let cross_fetch = ts
        .client
        .put_fetch_original(
            &source_b.id,
            &task.fetch_id,
            &source_b.token,
            "message/rfc822",
            b"forged",
        )
        .await
        .expect("request completes");
    assert_eq!(cross_fetch.status, 404);
    assert!(
        ts.client
            .send(
                "PUT",
                &fetch_path_b,
                Some(&source_b.token),
                Some("message/rfc822"),
                Some(b"forged"),
            )
            .await
            .expect("request completes")
            .status
            == 404
    );

    // A wrong answer did not complete A's fetch; the right source still can.
    let delivered = ts
        .client
        .put_fetch_original(
            &source_a.id,
            &task.fetch_id,
            &source_a.token,
            "message/rfc822",
            b"correct",
        )
        .await
        .expect("request completes");
    assert_eq!(delivered.status, 204);
    let response = tokio::time::timeout(Duration::from_secs(2), original)
        .await
        .expect("original response")
        .expect("task succeeds")
        .expect("request completes");
    assert_eq!(response.status, 200);
    assert_eq!(response.body, b"correct");
}
