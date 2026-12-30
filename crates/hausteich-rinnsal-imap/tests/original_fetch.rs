mod common;

use std::collections::BTreeMap;
use std::time::Duration;

use common::TestHausteich;
use hausteich_mock_imap::{MockImapServer, MockMailbox, MockMessage};
use hausteich_rinnsal_imap::config::{MailboxConfig, RinnsalConfig};
use hausteich_rinnsal_imap::rinnsal::Rinnsal;
use hausteich_rinnsal_imap::state::{RinnsalState, StoredSource};
use hausteich_server::FetchConfig;
use serde_json::Value;

fn raw_message(subject: &str, message_id: &str, body: &str) -> Vec<u8> {
    format!(
        "From: Alice <alice@example.test>\r\n\
         To: bob@example.test\r\n\
         Date: Sat, 14 Mar 2026 10:26:53 +0100\r\n\
         Subject: {subject}\r\n\
         Message-ID: <{message_id}>\r\n\
         Content-Type: text/plain; charset=utf-8\r\n\
         \r\n\
         {body}\r\n"
    )
    .into_bytes()
}

fn mailbox(name: &str, port: u16, folders: &[&str]) -> MailboxConfig {
    MailboxConfig {
        name: name.to_string(),
        host: "127.0.0.1".to_string(),
        port,
        tls: false,
        username: "alice@example.test".to_string(),
        password: "synthetic-password".to_string(),
        folders: folders.iter().map(|folder| folder.to_string()).collect(),
    }
}

fn config(
    ts: &TestHausteich,
    state_file: std::path::PathBuf,
    mailboxes: Vec<MailboxConfig>,
) -> RinnsalConfig {
    RinnsalConfig {
        server_url: ts.base_url(),
        fingerprint: ts.fingerprint(),
        rinnsal_name: "imap-home".to_string(),
        state_file,
        poll_interval_ms: 10,
        sync_interval_secs: 300,
        mailboxes,
        docling: None,
    }
}

fn source_online(ts: &TestHausteich, source_id: &str) -> bool {
    let conn =
        rusqlite::Connection::open(ts.dir.path().join("hausteich.sqlite3")).expect("open database");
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

async fn approved_source(ts: &TestHausteich, mailbox_name: &str) -> StoredSource {
    let registration = ts
        .client
        .register(
            "imap-home",
            &[hausteich_client::ProposedSource {
                name: mailbox_name.to_string(),
                kind: "mail".to_string(),
            }],
        )
        .await
        .expect("register");
    ts.decide_registration(
        &registration.registration_id,
        "approve",
        &[(mailbox_name, "mail")],
    )
    .await;
    let sources = match ts
        .client
        .poll_registration(&registration.registration_id, &registration.secret)
        .await
        .expect("poll")
    {
        hausteich_client::RegistrationState::Approved { sources } => sources,
        other => panic!("expected approved, got {other:?}"),
    };
    let source = sources.into_iter().next().expect("one source");
    StoredSource {
        mailbox: mailbox_name.to_string(),
        id: source.id,
        name: source.name,
        kind: source.kind,
        token: source.token,
    }
}

fn state_for(source: StoredSource) -> RinnsalState {
    RinnsalState {
        rinnsal_name: "imap-home".to_string(),
        sources: vec![source],
    }
}

async fn list_item_id(ts: &TestHausteich, source_id: &str) -> String {
    let list: Value = ts
        .client
        .get(&format!("/v1/sources/{source_id}/items"))
        .await
        .expect("list items")
        .json()
        .expect("list JSON");
    list["items"][0]["id"]
        .as_str()
        .expect("item id")
        .to_string()
}

// TC-26, TC-27, TC-69, TC-94: while the IMAP Rinnsal runs it holds the fetch
// long-poll open, locates the message read-only in its configured mailbox and
// delivers the exact raw RFC 822 bytes as message/rfc822; stopping it makes
// the source offline and returns 503 while stored text stays available.
#[tokio::test]
async fn tc_26_tc_27_tc_69_tc_94_imap_rinnsal_fetches_original_and_goes_offline() {
    let ts = TestHausteich::start().await;
    let raw = raw_message(
        "Heat pump offer",
        "offer-1@example.test",
        "stored searchable offer body",
    );
    let mut mail = BTreeMap::new();
    mail.insert(
        "INBOX".to_string(),
        MockMailbox::new(vec![MockMessage::new(1, &["\\Seen"], raw.clone())]),
    );
    let imap = MockImapServer::start(mail).await;
    let source = approved_source(&ts, "Personal").await;
    let state = state_for(source.clone());
    let rinnsal = Rinnsal::new(config(
        &ts,
        ts.dir.path().join("state.json"),
        vec![mailbox("Personal", imap.port(), &["INBOX"])],
    ))
    .expect("rinnsal");

    rinnsal.sync_once(&state).await.expect("initial sync");
    let item_id = list_item_id(&ts, &source.id).await;

    let service = tokio::spawn({
        let rinnsal = rinnsal.clone();
        let state = state.clone();
        async move { rinnsal.serve_fetches(&state).await }
    });
    wait_until(Duration::from_secs(2), || source_online(&ts, &source.id)).await;

    let response = ts
        .client
        .get_original(&source.id, &item_id)
        .await
        .expect("original request completes");
    assert_eq!(response.status, 200, "body: {}", response.text());
    assert_eq!(response.body, raw, "exact raw message bytes");
    assert_eq!(response.content_type.as_deref(), Some("message/rfc822"));

    // The fetch used only read-only IMAP commands.
    let uppercase: Vec<String> = imap
        .commands()
        .iter()
        .map(|line| line.to_ascii_uppercase())
        .collect();
    assert!(uppercase.iter().any(|line| line.contains("BODY.PEEK[]")));
    for forbidden in [
        " SELECT ", " STORE ", " MOVE ", " DELETE ", " EXPUNGE", " APPEND ",
    ] {
        assert!(
            !uppercase.iter().any(|line| line.contains(forbidden)),
            "read-only fetch must not issue {forbidden:?}"
        );
    }

    // Stopping the Rinnsal ends its connection and makes the source offline.
    service.abort();
    wait_until(Duration::from_secs(2), || !source_online(&ts, &source.id)).await;
    let offline = ts
        .client
        .get_original(&source.id, &item_id)
        .await
        .expect("offline original request completes");
    assert_eq!(offline.status, 503);
    assert_eq!(offline.retry_after, Some(30));
    assert!(offline.body.is_empty());

    // Stored text remains readable and searchable.
    let item = ts
        .client
        .get(&format!("/v1/sources/{}/items/{item_id}", source.id))
        .await
        .expect("item read");
    assert_eq!(item.status, 200);
    assert!(item.text().contains("stored searchable offer body"));
    let search: Value = ts
        .client
        .post_json(
            "/v1/search",
            &serde_json::json!({"query": "searchable offer", "limit": 10}),
        )
        .await
        .expect("search")
        .json()
        .expect("search JSON");
    assert_eq!(search["hits"].as_array().unwrap().len(), 1);
}

// TC-27, TC-28, TC-70: a message missing from the Rinnsal's own folders is
// reported gone, and a forged locator on a different item id is not trusted.
#[tokio::test]
async fn tc_27_tc_28_tc_70_imap_rinnsal_reports_gone_and_does_not_trust_locator() {
    let ts = TestHausteich::start().await;
    let raw = raw_message(
        "Present message",
        "present-1@example.test",
        "stored present body",
    );
    let mut mail = BTreeMap::new();
    mail.insert(
        "INBOX".to_string(),
        MockMailbox::new(vec![MockMessage::new(1, &[], raw.clone())]),
    );
    let imap = MockImapServer::start(mail).await;
    let source = approved_source(&ts, "Personal").await;
    let state = state_for(source.clone());
    let rinnsal = Rinnsal::new(config(
        &ts,
        ts.dir.path().join("state.json"),
        vec![mailbox("Personal", imap.port(), &["INBOX"])],
    ))
    .expect("rinnsal");
    rinnsal.sync_once(&state).await.expect("initial sync");
    let real_id = list_item_id(&ts, &source.id).await;

    // Deliver a second item whose locator points at the present Message-ID
    // but whose external id does not belong to any message in the mailbox.
    let forged = hausteich_client::ItemPayload {
        version: "v1".to_string(),
        format: "text/plain".to_string(),
        text: "forged stored text".to_string(),
        locator: Some("present-1@example.test".to_string()),
        ..Default::default()
    };
    assert_eq!(
        ts.client
            .put_item(&source.id, "msg-not-in-mailbox", &source.token, &forged)
            .await
            .expect("put forged")
            .status,
        201
    );

    let service = tokio::spawn({
        let rinnsal = rinnsal.clone();
        let state = state.clone();
        async move { rinnsal.serve_fetches(&state).await }
    });
    wait_until(Duration::from_secs(2), || source_online(&ts, &source.id)).await;

    let real = ts
        .client
        .get_original(&source.id, &real_id)
        .await
        .expect("real fetch completes");
    assert_eq!(real.status, 200);
    assert_eq!(real.body, raw);

    // Serving one fetch ends that long-poll round trip; wait until the
    // Rinnsal has reopened it before issuing the next fetch.
    wait_until(Duration::from_secs(2), || source_online(&ts, &source.id)).await;

    let forged_response = ts
        .client
        .get_original(&source.id, "msg-not-in-mailbox")
        .await
        .expect("forged fetch completes");
    assert_eq!(forged_response.status, 410);
    assert!(forged_response.body.is_empty());

    // Stored text of both items remains readable.
    let forged_item = ts
        .client
        .get(&format!(
            "/v1/sources/{}/items/msg-not-in-mailbox",
            source.id
        ))
        .await
        .expect("forged item read");
    assert_eq!(forged_item.status, 200);
    let present_item = ts
        .client
        .get(&format!("/v1/sources/{}/items/{real_id}", source.id))
        .await
        .expect("present item read");
    assert_eq!(present_item.status, 200);

    service.abort();
}

// TC-69: the Rinnsal reads the raw original from its mailbox and the server
// enforces the configured size limit, returning 413 without breaking the
// fetch loop.
#[tokio::test]
async fn tc_69_imap_rinnsal_large_original_returns_clear_413_and_keeps_serving() {
    let ts = TestHausteich::start_with_fetch_config(FetchConfig {
        timeout: Duration::from_secs(2),
        max_original_bytes: 512,
    })
    .await;
    let small = raw_message("Small", "small-1@example.test", "small body");
    let large = raw_message("Large", "large-1@example.test", &"x".repeat(1024));
    let mut mail = BTreeMap::new();
    mail.insert(
        "INBOX".to_string(),
        MockMailbox::new(vec![
            MockMessage::new(1, &[], small.clone()),
            MockMessage::new(2, &[], large),
        ]),
    );
    let imap = MockImapServer::start(mail).await;
    let source = approved_source(&ts, "Personal").await;
    let state = state_for(source.clone());
    let rinnsal = Rinnsal::new(config(
        &ts,
        ts.dir.path().join("state.json"),
        vec![mailbox("Personal", imap.port(), &["INBOX"])],
    ))
    .expect("rinnsal");
    rinnsal.sync_once(&state).await.expect("initial sync");

    let list: Value = ts
        .client
        .get(&format!("/v1/sources/{}/items", source.id))
        .await
        .expect("list")
        .json()
        .expect("list JSON");
    let items = list["items"].as_array().unwrap();
    assert_eq!(items.len(), 2);
    let mut item_details = Vec::new();
    for item in items {
        let id = item["id"].as_str().unwrap();
        let body: Value = ts
            .client
            .get(&format!("/v1/sources/{}/items/{id}", source.id))
            .await
            .expect("item")
            .json()
            .expect("item JSON");
        item_details.push(body);
    }
    let small_id = item_details
        .iter()
        .find(|item| item["locator"] == "small-1@example.test")
        .expect("small item")["id"]
        .as_str()
        .unwrap()
        .to_string();
    let large_id = item_details
        .iter()
        .find(|item| item["locator"] == "large-1@example.test")
        .expect("large item")["id"]
        .as_str()
        .unwrap()
        .to_string();

    let service = tokio::spawn({
        let rinnsal = rinnsal.clone();
        let state = state.clone();
        async move { rinnsal.serve_fetches(&state).await }
    });
    wait_until(Duration::from_secs(2), || source_online(&ts, &source.id)).await;

    let too_large = ts
        .client
        .get_original(&source.id, &large_id)
        .await
        .expect("large request completes");
    assert_eq!(too_large.status, 413, "body: {}", too_large.text());
    assert!(too_large.text().contains("maximum"));

    // The fetch loop reconnects after the rejected original and still serves
    // the next item.
    wait_until(Duration::from_secs(2), || source_online(&ts, &source.id)).await;
    let small_response = ts
        .client
        .get_original(&source.id, &small_id)
        .await
        .expect("small request completes");
    assert_eq!(small_response.status, 200);
    assert_eq!(small_response.body, small);
    assert_eq!(
        small_response.content_type.as_deref(),
        Some("message/rfc822")
    );

    service.abort();
}

// TC-94: the running Rinnsal binary serves originals while its sync loop keeps
// running; killing the process ends its fetch connection and returns 503 while
// stored text remains available.
#[tokio::test]
async fn tc_94_running_binary_serves_original_and_killed_process_goes_offline() {
    let ts = TestHausteich::start().await;
    let raw = raw_message(
        "Binary original",
        "binary-original-1@example.test",
        "binary stored searchable text",
    );
    let mut mail = BTreeMap::new();
    mail.insert(
        "INBOX".to_string(),
        MockMailbox::new(vec![MockMessage::new(1, &["\\Seen"], raw.clone())]),
    );
    let imap = MockImapServer::start(mail).await;
    let state_path = ts.dir.path().join("binary-state.json");
    let config = config(
        &ts,
        state_path.clone(),
        vec![mailbox("Personal", imap.port(), &["INBOX"])],
    );
    let config_path = ts.dir.path().join("binary-config.json");
    std::fs::write(
        &config_path,
        serde_json::to_vec_pretty(&config).expect("config serializes"),
    )
    .expect("write config");

    let mut child = tokio::process::Command::new(env!("CARGO_BIN_EXE_hausteich-rinnsal-imap"))
        .arg("--config")
        .arg(&config_path)
        .arg("--poll-interval-ms")
        .arg("10")
        .arg("--sync-interval-secs")
        .arg("1")
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .expect("spawn rinnsal binary");
    let registration_id = ts.wait_for_pending_registration().await;
    ts.decide_registration(&registration_id, "approve", &[("Personal mailbox", "mail")])
        .await;

    let mut state = None;
    for _ in 0..200 {
        match hausteich_rinnsal_imap::state::RinnsalState::load(&state_path) {
            Ok(loaded) => {
                if loaded.is_some() {
                    state = loaded;
                    break;
                }
            }
            Err(err) => panic!("state load failed: {err}"),
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    let state = state.expect("state written after approval");
    let source = &state.sources[0];
    wait_until(Duration::from_secs(5), || {
        source_online(&ts, source.id.as_str())
    })
    .await;

    let mut item_id = String::new();
    let sync_deadline = tokio::time::Instant::now() + Duration::from_secs(30);
    while tokio::time::Instant::now() < sync_deadline {
        let list: Value = ts
            .client
            .get(&format!("/v1/sources/{}/items", source.id))
            .await
            .expect("list")
            .json()
            .expect("list JSON");
        if let Some(id) = list["items"].as_array().and_then(|items| items.first()) {
            item_id = id["id"].as_str().expect("id").to_string();
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert!(!item_id.is_empty(), "binary synced the message");

    wait_until(Duration::from_secs(2), || {
        source_online(&ts, source.id.as_str())
    })
    .await;
    let response = ts
        .client
        .get_original(&source.id, &item_id)
        .await
        .expect("original request completes");
    assert_eq!(response.status, 200, "body: {}", response.text());
    assert_eq!(response.body, raw);
    assert_eq!(response.content_type.as_deref(), Some("message/rfc822"));

    child.kill().await.expect("kill rinnsal binary");
    let _ = child.wait().await;
    wait_until(Duration::from_secs(2), || {
        !source_online(&ts, source.id.as_str())
    })
    .await;
    let offline = ts
        .client
        .get_original(&source.id, &item_id)
        .await
        .expect("offline request completes");
    assert_eq!(offline.status, 503);
    assert_eq!(offline.retry_after, Some(30));
    let stored = ts
        .client
        .get(&format!("/v1/sources/{}/items/{item_id}", source.id))
        .await
        .expect("stored item read");
    assert_eq!(stored.status, 200);
    assert!(stored.text().contains("binary stored searchable text"));
}

// A second original issued while the first delivery is still reading the
// mailbox waits for the next long-poll and answers 200. It must not be the
// empty 503 that means the source is offline.
#[tokio::test]
async fn original_fetch_during_delivery_waits_for_the_next_long_poll() {
    let ts = TestHausteich::start().await;
    let alpha = raw_message("Alpha", "alpha@example.test", "alpha body");
    let beta = raw_message("Beta", "beta@example.test", "beta body");
    let mut mail = BTreeMap::new();
    mail.insert(
        "INBOX".to_string(),
        MockMailbox::new(vec![
            MockMessage::new(1, &["\\Seen"], alpha.clone()),
            MockMessage::new(2, &["\\Seen"], beta.clone()),
        ]),
    );
    let imap = MockImapServer::start(mail).await;
    let source = approved_source(&ts, "Personal").await;
    let state = state_for(source.clone());
    let rinnsal = Rinnsal::new(config(
        &ts,
        ts.dir.path().join("state.json"),
        vec![mailbox("Personal", imap.port(), &["INBOX"])],
    ))
    .expect("rinnsal");
    rinnsal.sync_once(&state).await.expect("initial sync");

    let list: Value = ts
        .client
        .get(&format!("/v1/sources/{}/items", source.id))
        .await
        .expect("list items")
        .json()
        .expect("list JSON");
    let id_of = |title: &str| -> String {
        list["items"]
            .as_array()
            .expect("items")
            .iter()
            .find(|item| item["title"] == title)
            .unwrap_or_else(|| panic!("missing {title}"))["id"]
            .as_str()
            .expect("id")
            .to_string()
    };
    let alpha_id = id_of("Alpha");
    let beta_id = id_of("Beta");

    imap.hold_body_fetches();
    let service = tokio::spawn({
        let rinnsal = rinnsal.clone();
        let state = state.clone();
        async move { rinnsal.serve_fetches(&state).await }
    });
    wait_until(Duration::from_secs(2), || source_online(&ts, &source.id)).await;

    let first = tokio::spawn({
        let client = ts.client.clone();
        let source_id = source.id.clone();
        async move { client.get_original(&source_id, &alpha_id).await }
    });
    wait_until(Duration::from_secs(2), || imap.body_fetches_waiting() >= 1).await;
    // The first long-poll has handed out its task and dropped. The source is
    // online again only once the next long-poll is registered, which has to
    // happen before this held body read finishes.
    wait_until(Duration::from_secs(2), || source_online(&ts, &source.id)).await;

    let second = tokio::spawn({
        let client = ts.client.clone();
        let source_id = source.id.clone();
        async move { client.get_original(&source_id, &beta_id).await }
    });
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert!(
        !second.is_finished(),
        "the second original answered before the held delivery finished"
    );

    imap.release_body_fetches();
    let first = first.await.expect("first task").expect("first original");
    let second = second.await.expect("second task").expect("second original");
    assert_eq!(first.status, 200, "body: {}", first.text());
    assert_eq!(first.body, alpha);
    assert_eq!(second.status, 200, "body: {}", second.text());
    assert_eq!(second.body, beta);
    service.abort();
}

// A third original issued after the next long-poll has already taken a task,
// while the first delivery is still reading the mailbox, still waits. It must
// not be the empty 503 that means the source is offline.
#[tokio::test]
async fn a_third_original_during_one_delivery_waits_for_a_new_long_poll() {
    let ts = TestHausteich::start().await;
    let alpha = raw_message("Alpha", "alpha@example.test", "alpha body");
    let beta = raw_message("Beta", "beta@example.test", "beta body");
    let gamma = raw_message("Gamma", "gamma@example.test", "gamma body");
    let mut mail = BTreeMap::new();
    mail.insert(
        "INBOX".to_string(),
        MockMailbox::new(vec![
            MockMessage::new(1, &["\\Seen"], alpha.clone()),
            MockMessage::new(2, &["\\Seen"], beta.clone()),
            MockMessage::new(3, &["\\Seen"], gamma.clone()),
        ]),
    );
    let imap = MockImapServer::start(mail).await;
    let source = approved_source(&ts, "Personal").await;
    let state = state_for(source.clone());
    let rinnsal = Rinnsal::new(config(
        &ts,
        ts.dir.path().join("state.json"),
        vec![mailbox("Personal", imap.port(), &["INBOX"])],
    ))
    .expect("rinnsal");
    rinnsal.sync_once(&state).await.expect("initial sync");

    let list: Value = ts
        .client
        .get(&format!("/v1/sources/{}/items", source.id))
        .await
        .expect("list items")
        .json()
        .expect("list JSON");
    let id_of = |title: &str| -> String {
        list["items"]
            .as_array()
            .expect("items")
            .iter()
            .find(|item| item["title"] == title)
            .unwrap_or_else(|| panic!("missing {title}"))["id"]
            .as_str()
            .expect("id")
            .to_string()
    };
    let alpha_id = id_of("Alpha");
    let beta_id = id_of("Beta");
    let gamma_id = id_of("Gamma");

    imap.hold_body_fetches();
    let service = tokio::spawn({
        let rinnsal = rinnsal.clone();
        let state = state.clone();
        async move { rinnsal.serve_fetches(&state).await }
    });
    wait_until(Duration::from_secs(2), || source_online(&ts, &source.id)).await;

    let first = tokio::spawn({
        let client = ts.client.clone();
        let source_id = source.id.clone();
        async move { client.get_original(&source_id, &alpha_id).await }
    });
    wait_until(Duration::from_secs(2), || imap.body_fetches_waiting() >= 1).await;
    wait_until(Duration::from_secs(2), || source_online(&ts, &source.id)).await;

    let second = tokio::spawn({
        let client = ts.client.clone();
        let source_id = source.id.clone();
        async move { client.get_original(&source_id, &beta_id).await }
    });
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert!(
        !second.is_finished(),
        "the second original answered before the held delivery finished"
    );
    // The second request took the long-poll that was open during delivery.
    // The source is online again only once another long-poll is registered,
    // which has to happen before this held body read finishes.
    wait_until(Duration::from_secs(2), || source_online(&ts, &source.id)).await;

    let third = tokio::spawn({
        let client = ts.client.clone();
        let source_id = source.id.clone();
        async move { client.get_original(&source_id, &gamma_id).await }
    });
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert!(
        !third.is_finished(),
        "the third original answered before the held delivery finished"
    );

    imap.release_body_fetches();
    let first = first.await.expect("first task").expect("first original");
    let second = second.await.expect("second task").expect("second original");
    let third = third.await.expect("third task").expect("third original");
    assert_eq!(first.status, 200, "body: {}", first.text());
    assert_eq!(first.body, alpha);
    assert_eq!(second.status, 200, "body: {}", second.text());
    assert_eq!(second.body, beta);
    assert_eq!(third.status, 200, "body: {}", third.text());
    assert_eq!(third.body, gamma);
    service.abort();
}
