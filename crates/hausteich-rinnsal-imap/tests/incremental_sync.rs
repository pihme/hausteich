mod common;

use std::collections::BTreeMap;

use common::{MockImapServer, MockMailbox, MockMessage, TestHausteich};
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
    }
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

async fn item_detail(ts: &TestHausteich, source_id: &str, id: &str) -> Value {
    ts.client
        .get(&format!("/v1/sources/{source_id}/items/{id}"))
        .await
        .expect("get item")
        .json()
        .expect("item JSON")
}

async fn item_id_for_locator(ts: &TestHausteich, source_id: &str, locator: &str) -> String {
    let list: Value = ts
        .client
        .get(&format!("/v1/sources/{source_id}/items"))
        .await
        .expect("list items")
        .json()
        .expect("list JSON");
    for item in list["items"].as_array().expect("items array") {
        let id = item["id"].as_str().expect("id").to_string();
        let detail = item_detail(ts, source_id, &id).await;
        if detail["locator"] == locator {
            return id;
        }
    }
    panic!("no item with locator {locator}")
}

// A no-change sync reconciles from UID lists and flags only: it must not fetch
// any message body (BODY.PEEK[]) or header (BODY.PEEK[HEADER.FIELDS ...]), the
// thing that made the old full re-scan re-download the whole mailbox.
#[tokio::test]
async fn no_change_sync_fetches_no_bodies_or_headers() {
    let ts = TestHausteich::start().await;
    let raw = raw_message("Stable", "stable@example.test", "stable body");
    let mut mail = BTreeMap::new();
    mail.insert(
        "INBOX".to_string(),
        MockMailbox::new(vec![MockMessage::new(1, &["\\Seen"], raw)]),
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
    imap.wait_idle().await;
    let before = imap.commands().len();

    let second = rinnsal.sync_once(&state).await.expect("second sync");
    assert_eq!(second.mailboxes[0].delivered, 0);
    assert_eq!(second.mailboxes[0].unchanged, 1);
    assert_eq!(second.mailboxes[0].deleted, 0);
    imap.wait_idle().await;

    let delta: Vec<String> = imap
        .commands()
        .into_iter()
        .skip(before)
        .map(|line| line.to_ascii_uppercase())
        .collect();
    assert!(
        delta.iter().any(|line| line.contains("UID SEARCH ALL")),
        "reconcile reads the UID list: {delta:?}"
    );
    assert!(
        !delta.iter().any(|line| line.contains("BODY.PEEK[]")),
        "a no-change sync must not fetch any body: {delta:?}"
    );
    assert!(
        !delta
            .iter()
            .any(|line| line.contains("BODY.PEEK[HEADER.FIELDS")),
        "a no-change sync must not fetch any header: {delta:?}"
    );
}

// A message moved between folders is detected from its Message-ID header and
// delivered as an in-place PUT (same external id, new container), never
// delete+add, and without re-fetching the bodies of the messages that stayed.
#[tokio::test]
async fn move_is_detected_incrementally_as_an_in_place_put() {
    let ts = TestHausteich::start().await;
    let stayer = raw_message("Stayer", "stayer@example.test", "stayer body");
    let mover = raw_message("Mover", "mover@example.test", "mover body");
    let mut mail = BTreeMap::new();
    mail.insert(
        "INBOX".to_string(),
        MockMailbox::new(vec![
            MockMessage::new(1, &["\\Seen"], stayer.clone()),
            MockMessage::new(2, &[], mover.clone()),
        ]),
    );
    mail.insert("Archive".to_string(), MockMailbox::new(Vec::new()));
    let imap = MockImapServer::start(mail).await;
    let source = approved_source(&ts, "Personal").await;
    let state = state_for(source.clone());
    let rinnsal = Rinnsal::new(config(
        &ts,
        ts.dir.path().join("state.json"),
        vec![mailbox("Personal", imap.port(), &["INBOX", "Archive"])],
    ))
    .expect("rinnsal");

    let first = rinnsal.sync_once(&state).await.expect("initial sync");
    assert_eq!(first.mailboxes[0].delivered, 2);
    let mover_id = item_id_for_locator(&ts, &source.id, "mover@example.test").await;
    let stayer_id = item_id_for_locator(&ts, &source.id, "stayer@example.test").await;

    // Move: remove from INBOX, insert into Archive under a new UID.
    imap.set_messages("INBOX", vec![MockMessage::new(1, &["\\Seen"], stayer)]);
    imap.set_messages("Archive", vec![MockMessage::new(77, &[], mover)]);
    imap.wait_idle().await;
    let before = imap.commands().len();

    let second = rinnsal.sync_once(&state).await.expect("move sync");
    assert_eq!(
        second.mailboxes[0].delivered, 1,
        "only the moved item is re-delivered"
    );
    assert_eq!(second.mailboxes[0].deleted, 0, "a move is never delete+add");
    assert_eq!(second.mailboxes[0].unchanged, 1, "the stayer is untouched");
    imap.wait_idle().await;

    let moved = item_detail(&ts, &source.id, &mover_id).await;
    assert_eq!(moved["container"], "Archive", "container follows the move");
    let stayed = item_detail(&ts, &source.id, &stayer_id).await;
    assert_eq!(stayed["container"], "INBOX");

    let delta: Vec<String> = imap
        .commands()
        .into_iter()
        .skip(before)
        .map(|line| line.to_ascii_uppercase())
        .collect();
    let body_fetches = delta
        .iter()
        .filter(|line| line.contains("BODY.PEEK[]"))
        .count();
    assert_eq!(
        body_fetches, 1,
        "only the moved item's body is fetched, not a full re-scan: {delta:?}"
    );
    assert!(
        delta
            .iter()
            .any(|line| line.contains("BODY.PEEK[HEADER.FIELDS")),
        "the move is discovered from a header fetch: {delta:?}"
    );
    assert!(
        !delta
            .iter()
            .any(|line| line.contains("UID FETCH 1 (BODY.PEEK[])")),
        "the stayer's body is not re-fetched: {delta:?}"
    );
}

// A deleted message is detected from the UID-set diff and removed without
// re-fetching any message body.
#[tokio::test]
async fn delete_is_detected_incrementally_without_a_body_rescan() {
    let ts = TestHausteich::start().await;
    let keep = raw_message("Keep", "keep@example.test", "keep body");
    let gone = raw_message("Gone", "gone@example.test", "gone body");
    let mut mail = BTreeMap::new();
    mail.insert(
        "INBOX".to_string(),
        MockMailbox::new(vec![
            MockMessage::new(1, &[], keep.clone()),
            MockMessage::new(2, &[], gone),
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

    let first = rinnsal.sync_once(&state).await.expect("initial sync");
    assert_eq!(first.mailboxes[0].delivered, 2);
    let gone_id = item_id_for_locator(&ts, &source.id, "gone@example.test").await;

    imap.set_messages("INBOX", vec![MockMessage::new(1, &[], keep)]);
    imap.wait_idle().await;
    let before = imap.commands().len();

    let second = rinnsal.sync_once(&state).await.expect("delete sync");
    assert_eq!(second.mailboxes[0].delivered, 0);
    assert_eq!(second.mailboxes[0].deleted, 1);
    assert_eq!(second.mailboxes[0].unchanged, 1);
    imap.wait_idle().await;

    let deleted = ts
        .client
        .get(&format!("/v1/sources/{}/items/{gone_id}", source.id))
        .await
        .expect("get deleted");
    assert_eq!(deleted.status, 404);

    let delta: Vec<String> = imap
        .commands()
        .into_iter()
        .skip(before)
        .map(|line| line.to_ascii_uppercase())
        .collect();
    assert!(
        !delta.iter().any(|line| line.contains("BODY.PEEK[]")),
        "a delete sync must not fetch any body: {delta:?}"
    );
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

async fn wait_until_online(ts: &TestHausteich, source_id: &str) {
    let timeout = std::time::Duration::from_secs(2);
    let deadline = tokio::time::Instant::now() + timeout;
    while tokio::time::Instant::now() < deadline {
        if source_online(ts, source_id) {
            return;
        }
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
    panic!("source did not come online within {timeout:?}");
}

// A UIDVALIDITY change between two syncs voids the folder's stored
// uid -> item id index. The sync must treat every UID of that folder as new
// and re-derive the item ids from headers. Here the server renumbers INBOX and
// swaps the two messages' UIDs while keeping their flags, so the stale index
// would still find "known" UIDs whose version matches the pond and would map
// each item to the other message's UID. The rebuilt subtree is observed
// through the original fetch: it must read each item from its new UID without
// falling back to a Message-ID search.
#[tokio::test]
async fn uidvalidity_change_between_syncs_rebuilds_the_folder_subtree_from_headers() {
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

    let first = rinnsal.sync_once(&state).await.expect("initial sync");
    assert_eq!(first.mailboxes[0].delivered, 2);
    let alpha_id = item_id_for_locator(&ts, &source.id, "alpha@example.test").await;
    let beta_id = item_id_for_locator(&ts, &source.id, "beta@example.test").await;

    // The server renumbers INBOX: alpha moves from UID 1 to UID 2, beta from
    // UID 2 to UID 1.
    imap.set_uidvalidity("INBOX", 2);
    imap.set_messages(
        "INBOX",
        vec![
            MockMessage::new(1, &["\\Seen"], beta.clone()),
            MockMessage::new(2, &["\\Seen"], alpha.clone()),
        ],
    );
    imap.wait_idle().await;
    let before = imap.commands().len();

    let second = rinnsal.sync_once(&state).await.expect("renumber sync");
    assert_eq!(
        second.mailboxes[0].delivered, 0,
        "the same items are reconciled, nothing is re-added"
    );
    assert_eq!(
        second.mailboxes[0].deleted, 0,
        "the same items are reconciled, nothing is deleted"
    );
    assert_eq!(second.mailboxes[0].unchanged, 2);
    imap.wait_idle().await;

    let delta: Vec<String> = imap
        .commands()
        .into_iter()
        .skip(before)
        .map(|line| line.to_ascii_uppercase())
        .collect();
    assert!(
        delta
            .iter()
            .any(|line| line.contains("BODY.PEEK[HEADER.FIELDS")),
        "a UIDVALIDITY change re-derives the folder's item ids from headers: {delta:?}"
    );
    assert!(
        !delta.iter().any(|line| line.contains("BODY.PEEK[]")),
        "unchanged items are reconciled from headers, without body fetches: {delta:?}"
    );

    // The pond still holds exactly the same two items under the same ids.
    assert_eq!(
        item_id_for_locator(&ts, &source.id, "alpha@example.test").await,
        alpha_id
    );
    assert_eq!(
        item_id_for_locator(&ts, &source.id, "beta@example.test").await,
        beta_id
    );
    let list: Value = ts
        .client
        .get(&format!("/v1/sources/{}/items", source.id))
        .await
        .expect("list items")
        .json()
        .expect("list JSON");
    assert_eq!(list["items"].as_array().expect("items array").len(), 2);

    // The rebuilt subtree maps each item to its new UID. The sync stored the
    // new UIDVALIDITY, so the fetch trusts the tree and does not rebuild.
    let service = tokio::spawn({
        let rinnsal = rinnsal.clone();
        let state = state.clone();
        async move { rinnsal.serve_fetches(&state).await }
    });
    wait_until_online(&ts, &source.id).await;

    for (item_id, uid, raw) in [(&alpha_id, 2, &alpha), (&beta_id, 1, &beta)] {
        imap.wait_idle().await;
        let before = imap.commands().len();
        let response = ts
            .client
            .get_original(&source.id, item_id)
            .await
            .expect("original request completes");
        assert_eq!(response.status, 200, "body: {}", response.text());
        assert_eq!(&response.body, raw, "exact raw message bytes");
        imap.wait_idle().await;

        let delta: Vec<String> = imap
            .commands()
            .into_iter()
            .skip(before)
            .map(|line| line.to_ascii_uppercase())
            .collect();
        let body_fetches: Vec<&String> = delta
            .iter()
            .filter(|line| line.contains("BODY.PEEK[]"))
            .collect();
        assert_eq!(
            body_fetches.len(),
            1,
            "the item is read with a single UID fetch from the rebuilt subtree: {delta:?}"
        );
        assert!(
            body_fetches[0].contains(&format!("UID FETCH {uid} (BODY.PEEK[])")),
            "the item is fetched from its new UID {uid}: {delta:?}"
        );
        assert!(
            !delta
                .iter()
                .any(|line| line.contains("UID SEARCH HEADER MESSAGE-ID")),
            "the rebuilt subtree needs no Message-ID fallback: {delta:?}"
        );
    }

    service.abort();
}
