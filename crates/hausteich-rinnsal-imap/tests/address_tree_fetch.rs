mod common;

use std::collections::BTreeMap;
use std::time::Duration;

use common::TestHausteich;
use hausteich_mock_imap::{MockImapServer, MockMailbox, MockMessage};
use hausteich_rinnsal_imap::config::{MailboxConfig, RinnsalConfig};
use hausteich_rinnsal_imap::rinnsal::Rinnsal;
use hausteich_rinnsal_imap::state::{RinnsalState, StoredSource};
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

async fn list_item_id(ts: &TestHausteich, source_id: &str, locator: &str) -> String {
    let list: Value = ts
        .client
        .get(&format!("/v1/sources/{source_id}/items"))
        .await
        .expect("list items")
        .json()
        .expect("list JSON");
    for item in list["items"].as_array().expect("items array") {
        let id = item["id"].as_str().expect("item id").to_string();
        let detail: Value = ts
            .client
            .get(&format!("/v1/sources/{source_id}/items/{id}"))
            .await
            .expect("get item")
            .json()
            .expect("item JSON");
        if detail["locator"] == locator {
            return id;
        }
    }
    panic!("no item with locator {locator}")
}

fn commands_since(imap: &MockImapServer, index: usize) -> Vec<String> {
    imap.commands().into_iter().skip(index).collect()
}

// The original fetch is O(1): after sync, serving one original examines the
// folder, fetches exactly that UID with BODY.PEEK[] and never re-scans the
// folder with UID SEARCH ALL.
#[tokio::test]
async fn original_fetch_is_o1_and_does_not_rescan_the_folder() {
    let ts = TestHausteich::start().await;
    let first = raw_message("First", "first@example.test", "first body");
    let second = raw_message("Second", "second@example.test", "second body");
    let third = raw_message("Third", "third@example.test", "third body");
    let mut mail = BTreeMap::new();
    mail.insert(
        "INBOX".to_string(),
        MockMailbox::new(vec![
            MockMessage::new(1, &[], first.clone()),
            MockMessage::new(2, &["\\Seen"], second.clone()),
            MockMessage::new(3, &[], third),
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
    let item_id = list_item_id(&ts, &source.id, "second@example.test").await;

    let service = tokio::spawn({
        let rinnsal = rinnsal.clone();
        let state = state.clone();
        async move { rinnsal.serve_fetches(&state).await }
    });
    wait_until(Duration::from_secs(2), || source_online(&ts, &source.id)).await;

    imap.wait_idle().await;
    let before = imap.commands().len();
    let response = ts
        .client
        .get_original(&source.id, &item_id)
        .await
        .expect("original request completes");
    assert_eq!(response.status, 200, "body: {}", response.text());
    assert_eq!(response.body, second, "exact raw message bytes");
    imap.wait_idle().await;

    let delta: Vec<String> = commands_since(&imap, before)
        .into_iter()
        .map(|line| line.to_ascii_uppercase())
        .collect();
    assert!(
        delta
            .iter()
            .any(|line| line.contains("UID FETCH 2 (BODY.PEEK[])")),
        "O(1) fetch uses UID FETCH for the target UID only: {delta:?}"
    );
    assert!(
        !delta.iter().any(|line| line.contains("UID SEARCH ALL")),
        "original fetch must not re-scan the folder: {delta:?}"
    );
    assert!(
        !delta.iter().any(|line| line.contains("UID FETCH 1 "))
            && !delta.iter().any(|line| line.contains("UID FETCH 3 ")),
        "original fetch fetches only the requested UID, not every message: {delta:?}"
    );

    service.abort();
}

// A repeated original is served from the bounded content cache without opening
// a new IMAP connection or re-fetching the body.
#[tokio::test]
async fn repeated_original_is_served_from_cache_without_refetch() {
    let ts = TestHausteich::start().await;
    let raw = raw_message("Cached", "cached@example.test", "cached body");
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
    let item_id = list_item_id(&ts, &source.id, "cached@example.test").await;

    let service = tokio::spawn({
        let rinnsal = rinnsal.clone();
        let state = state.clone();
        async move { rinnsal.serve_fetches(&state).await }
    });
    wait_until(Duration::from_secs(2), || source_online(&ts, &source.id)).await;

    let first = ts
        .client
        .get_original(&source.id, &item_id)
        .await
        .expect("first fetch");
    assert_eq!(first.status, 200);
    assert_eq!(first.body, raw);
    wait_until(Duration::from_secs(2), || source_online(&ts, &source.id)).await;
    imap.wait_idle().await;
    let fetches_after_first = imap
        .commands()
        .iter()
        .filter(|line| line.to_ascii_uppercase().contains("UID FETCH"))
        .count();

    let second = ts
        .client
        .get_original(&source.id, &item_id)
        .await
        .expect("second fetch");
    assert_eq!(second.status, 200);
    assert_eq!(second.body, raw);
    imap.wait_idle().await;

    let fetches_after_second = imap
        .commands()
        .iter()
        .filter(|line| line.to_ascii_uppercase().contains("UID FETCH"))
        .count();
    assert_eq!(
        fetches_after_second, fetches_after_first,
        "a repeated original is served from the cache without a new UID FETCH"
    );

    service.abort();
}

// A stale tree entry (message deleted between syncs) is answered by the
// Message-ID fallback, never a full re-scan: the fetch reports gone without
// issuing UID SEARCH ALL.
#[tokio::test]
async fn stale_tree_entry_uses_message_id_fallback_not_a_full_rescan() {
    let ts = TestHausteich::start().await;
    let present = raw_message("Present", "present@example.test", "present body");
    let doomed = raw_message("Doomed", "doomed@example.test", "doomed body");
    let mut mail = BTreeMap::new();
    mail.insert(
        "INBOX".to_string(),
        MockMailbox::new(vec![
            MockMessage::new(1, &[], present.clone()),
            MockMessage::new(2, &[], doomed),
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
    let item_id = list_item_id(&ts, &source.id, "doomed@example.test").await;

    // The message disappears from the mailbox without a sync in between.
    imap.set_messages("INBOX", vec![MockMessage::new(1, &[], present)]);

    let service = tokio::spawn({
        let rinnsal = rinnsal.clone();
        let state = state.clone();
        async move { rinnsal.serve_fetches(&state).await }
    });
    wait_until(Duration::from_secs(2), || source_online(&ts, &source.id)).await;

    imap.wait_idle().await;
    let before = imap.commands().len();
    let response = ts
        .client
        .get_original(&source.id, &item_id)
        .await
        .expect("stale fetch completes");
    assert_eq!(response.status, 410, "body: {}", response.text());
    imap.wait_idle().await;

    let delta: Vec<String> = commands_since(&imap, before)
        .into_iter()
        .map(|line| line.to_ascii_uppercase())
        .collect();
    assert!(
        !delta.iter().any(|line| line.contains("UID SEARCH ALL")),
        "a stale entry is handled by the Message-ID fallback, not a full re-scan: {delta:?}"
    );

    service.abort();
}

// A UIDVALIDITY change forces a re-scan of that one folder (never the whole
// mailbox) to rebuild its subtree, and the original is still served from the
// new UID.
#[tokio::test]
async fn uidvalidity_change_rebuilds_the_folder_subtree_and_still_serves() {
    let ts = TestHausteich::start().await;
    let raw = raw_message("Renumbered", "renumber@example.test", "renumber body");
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
    let item_id = list_item_id(&ts, &source.id, "renumber@example.test").await;

    // The server renumbers INBOX and moves the message to a new UID.
    imap.set_uidvalidity("INBOX", 2);
    imap.set_messages("INBOX", vec![MockMessage::new(100, &[], raw.clone())]);

    let service = tokio::spawn({
        let rinnsal = rinnsal.clone();
        let state = state.clone();
        async move { rinnsal.serve_fetches(&state).await }
    });
    wait_until(Duration::from_secs(2), || source_online(&ts, &source.id)).await;

    imap.wait_idle().await;
    let before = imap.commands().len();
    let response = ts
        .client
        .get_original(&source.id, &item_id)
        .await
        .expect("renumbered fetch completes");
    assert_eq!(response.status, 200, "body: {}", response.text());
    assert_eq!(response.body, raw);
    imap.wait_idle().await;

    let delta: Vec<String> = commands_since(&imap, before)
        .into_iter()
        .map(|line| line.to_ascii_uppercase())
        .collect();
    assert!(
        delta.iter().any(|line| line.contains("UID SEARCH ALL")),
        "a UIDVALIDITY change rebuilds the one folder: {delta:?}"
    );
    assert!(
        delta
            .iter()
            .any(|line| line.contains("UID FETCH 100 (BODY.PEEK[])")),
        "the original is fetched from its new UID: {delta:?}"
    );
    assert!(
        !delta
            .iter()
            .any(|line| line.contains("UID FETCH 1 (BODY.PEEK[])")),
        "the stale UID is not fetched: {delta:?}"
    );

    service.abort();
}

// A cached body is invalidated when the item's address changes: after a
// UIDVALIDITY rebuild moves the item to a new UID, the next fetch serves the
// fresh body instead of the stale cached one.
#[tokio::test]
async fn cached_body_is_invalidated_when_the_address_changes() {
    let ts = TestHausteich::start().await;
    let x_v1 = raw_message("X", "x@example.test", "v1 body");
    let x_v2 = raw_message("X", "x@example.test", "v2 body");
    let y = raw_message("Y", "y@example.test", "y body");
    let mut mail = BTreeMap::new();
    mail.insert(
        "INBOX".to_string(),
        MockMailbox::new(vec![
            MockMessage::new(1, &[], x_v1.clone()),
            MockMessage::new(2, &[], y.clone()),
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
    let x_id = list_item_id(&ts, &source.id, "x@example.test").await;
    let y_id = list_item_id(&ts, &source.id, "y@example.test").await;

    let service = tokio::spawn({
        let rinnsal = rinnsal.clone();
        let state = state.clone();
        async move { rinnsal.serve_fetches(&state).await }
    });
    wait_until(Duration::from_secs(2), || source_online(&ts, &source.id)).await;

    // The first fetch of X caches its v1 body.
    let first = ts
        .client
        .get_original(&source.id, &x_id)
        .await
        .expect("first x fetch");
    assert_eq!(first.status, 200);
    assert_eq!(first.body, x_v1);
    wait_until(Duration::from_secs(2), || source_online(&ts, &source.id)).await;

    // The folder is renumbered and both messages move to new UIDs; X changes.
    imap.set_uidvalidity("INBOX", 2);
    imap.set_messages(
        "INBOX",
        vec![
            MockMessage::new(100, &[], x_v2.clone()),
            MockMessage::new(200, &[], y),
        ],
    );

    // Fetching Y triggers the UIDVALIDITY rebuild, which updates X's tree node
    // to the new UID while X's cache entry still points at the old one.
    let y_fetch = ts
        .client
        .get_original(&source.id, &y_id)
        .await
        .expect("y fetch");
    assert_eq!(y_fetch.status, 200);
    wait_until(Duration::from_secs(2), || source_online(&ts, &source.id)).await;

    // Fetching X again must not serve the stale cached v1 body.
    let second = ts
        .client
        .get_original(&source.id, &x_id)
        .await
        .expect("second x fetch");
    assert_eq!(second.status, 200, "body: {}", second.text());
    assert_eq!(
        second.body, x_v2,
        "the fresh body is served, not the stale cached body"
    );

    service.abort();
}

fn state_for_mailboxes(sources: Vec<StoredSource>) -> RinnsalState {
    RinnsalState {
        rinnsal_name: "imap-home".to_string(),
        sources,
    }
}

async fn approved_mailboxes(ts: &TestHausteich, names: &[&str]) -> Vec<StoredSource> {
    let proposed: Vec<hausteich_client::ProposedSource> = names
        .iter()
        .map(|name| hausteich_client::ProposedSource {
            name: (*name).to_string(),
            kind: "mail".to_string(),
        })
        .collect();
    let registration = ts
        .client
        .register("imap-home", &proposed)
        .await
        .expect("register");
    let edits: Vec<(&str, &str)> = names.iter().map(|name| (*name, "mail")).collect();
    ts.decide_registration(&registration.registration_id, "approve", &edits)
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
    assert_eq!(sources.len(), names.len(), "one source per mailbox");
    names
        .iter()
        .zip(sources)
        .map(|(mailbox, source)| StoredSource {
            mailbox: (*mailbox).to_string(),
            id: source.id,
            name: source.name,
            kind: source.kind,
            token: source.token,
        })
        .collect()
}

struct ListedItem {
    id: String,
    locator: String,
    text: String,
}

async fn listed_items(ts: &TestHausteich, source_id: &str) -> Vec<ListedItem> {
    let list: Value = ts
        .client
        .get(&format!("/v1/sources/{source_id}/items"))
        .await
        .expect("list items")
        .json()
        .expect("list JSON");
    let mut items = Vec::new();
    for item in list["items"].as_array().expect("items array") {
        let id = item["id"].as_str().expect("item id").to_string();
        let detail: Value = ts
            .client
            .get(&format!("/v1/sources/{source_id}/items/{id}"))
            .await
            .expect("get item")
            .json()
            .expect("item JSON");
        items.push(ListedItem {
            id,
            locator: detail["locator"].as_str().unwrap_or_default().to_string(),
            text: detail["text"].as_str().unwrap_or_default().to_string(),
        });
    }
    items
}

// One process, two mailboxes, the same folder name and UID. Syncing the second
// mailbox must not replace the first mailbox's address tree, or the next sync
// of the first mailbox reuses the second mailbox's item id and deletes its own.
#[tokio::test]
async fn two_mailboxes_with_the_same_folder_and_uid_keep_separate_trees() {
    let ts = TestHausteich::start().await;
    let alpha = raw_message("Alpha", "alpha@example.test", "alpha body");
    let beta = raw_message("Beta", "beta@example.test", "beta body");
    let mut alpha_mail = BTreeMap::new();
    alpha_mail.insert(
        "INBOX".to_string(),
        MockMailbox::new(vec![MockMessage::new(1, &["\\Seen"], alpha)]),
    );
    let alpha_imap = MockImapServer::start(alpha_mail).await;
    let mut beta_mail = BTreeMap::new();
    beta_mail.insert(
        "INBOX".to_string(),
        MockMailbox::new(vec![MockMessage::new(1, &["\\Seen"], beta)]),
    );
    let beta_imap = MockImapServer::start(beta_mail).await;

    let sources = approved_mailboxes(&ts, &["Personal", "Work"]).await;
    let state = state_for_mailboxes(sources);
    let rinnsal = Rinnsal::new(config(
        &ts,
        ts.dir.path().join("separate-trees.json"),
        vec![
            mailbox("Personal", alpha_imap.port(), &["INBOX"]),
            mailbox("Work", beta_imap.port(), &["INBOX"]),
        ],
    ))
    .expect("rinnsal");

    rinnsal.sync_once(&state).await.expect("first sync");
    rinnsal.sync_once(&state).await.expect("second sync");

    let personal = listed_items(&ts, &state.sources[0].id).await;
    let work = listed_items(&ts, &state.sources[1].id).await;
    assert_eq!(personal.len(), 1, "personal mailbox keeps its own item");
    assert_eq!(work.len(), 1, "work mailbox keeps its own item");
    assert_eq!(personal[0].locator, "alpha@example.test");
    assert!(personal[0].text.contains("alpha body"));
    assert_eq!(work[0].locator, "beta@example.test");
    assert!(work[0].text.contains("beta body"));
    assert_ne!(personal[0].id, work[0].id);
}

// The same Message-ID in two mailboxes must not share a cached body.
#[tokio::test]
async fn two_mailboxes_do_not_share_a_cached_original() {
    let ts = TestHausteich::start().await;
    let alpha = raw_message("Shared", "shared@example.test", "alpha body");
    let beta = raw_message("Shared", "shared@example.test", "beta body");
    let mut alpha_mail = BTreeMap::new();
    alpha_mail.insert(
        "INBOX".to_string(),
        MockMailbox::new(vec![MockMessage::new(1, &[], alpha.clone())]),
    );
    let alpha_imap = MockImapServer::start(alpha_mail).await;
    let mut beta_mail = BTreeMap::new();
    beta_mail.insert(
        "INBOX".to_string(),
        MockMailbox::new(vec![MockMessage::new(1, &[], beta.clone())]),
    );
    let beta_imap = MockImapServer::start(beta_mail).await;

    let sources = approved_mailboxes(&ts, &["Personal", "Work"]).await;
    let state = state_for_mailboxes(sources);
    let rinnsal = Rinnsal::new(config(
        &ts,
        ts.dir.path().join("separate-caches.json"),
        vec![
            mailbox("Personal", alpha_imap.port(), &["INBOX"]),
            mailbox("Work", beta_imap.port(), &["INBOX"]),
        ],
    ))
    .expect("rinnsal");
    rinnsal.sync_once(&state).await.expect("sync");
    let personal_id = list_item_id(&ts, &state.sources[0].id, "shared@example.test").await;
    let work_id = list_item_id(&ts, &state.sources[1].id, "shared@example.test").await;

    let service = tokio::spawn({
        let rinnsal = rinnsal.clone();
        let state = state.clone();
        async move { rinnsal.serve_fetches(&state).await }
    });
    wait_until(Duration::from_secs(2), || {
        source_online(&ts, &state.sources[0].id) && source_online(&ts, &state.sources[1].id)
    })
    .await;

    let personal = ts
        .client
        .get_original(&state.sources[0].id, &personal_id)
        .await
        .expect("personal original");
    assert_eq!(personal.status, 200, "body: {}", personal.text());
    assert_eq!(personal.body, alpha);
    wait_until(Duration::from_secs(2), || {
        source_online(&ts, &state.sources[0].id) && source_online(&ts, &state.sources[1].id)
    })
    .await;

    let work = ts
        .client
        .get_original(&state.sources[1].id, &work_id)
        .await
        .expect("work original");
    assert_eq!(work.status, 200, "body: {}", work.text());
    assert_eq!(
        work.body, beta,
        "the second mailbox is not served the first mailbox's cached body"
    );

    service.abort();
}
