mod common;

use std::collections::BTreeMap;

use common::{MockImapServer, MockMailbox, MockMessage, TestHausteich};
use hausteich_rinnsal_imap::config::{MailboxConfig, RinnsalConfig};
use hausteich_rinnsal_imap::rinnsal::Rinnsal;
use hausteich_rinnsal_imap::state::{RinnsalState, StoredSource};
use serde_json::{json, Value};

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

// TC-34, TC-104: a flag change is not a delivery. The version is a function of
// the folder only, so the sync compares the mailbox flags with `fields.flags`
// on the pond list and patches only that field: no message body is fetched,
// the stored text and its chunks stay, and `tags` stays empty for mail.
#[tokio::test]
async fn tc_34_tc_104_flag_change_patches_fields_flags_without_body_fetch() {
    let ts = TestHausteich::start().await;
    let raw = raw_message(
        "Read later",
        "flagpatch@example.test",
        "flagpatchstays stored body",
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

    let first = rinnsal.sync_once(&state).await.expect("initial sync");
    assert_eq!(first.mailboxes[0].delivered, 1);
    let item_id = item_id_for_locator(&ts, &source.id, "flagpatch@example.test").await;
    let before = item_detail(&ts, &source.id, &item_id).await;
    assert_eq!(before["tags"], json!([]), "mail tags stay empty");
    assert_eq!(before["fields"]["flags"], json!(["\\Seen"]));
    let version = before["version"].clone();

    // Only the flags change. The next run patches `fields.flags`.
    imap.set_messages(
        "INBOX",
        vec![MockMessage::new(1, &["\\Seen", "\\Flagged"], raw)],
    );
    imap.wait_idle().await;
    let before_commands = imap.commands().len();

    let second = rinnsal.sync_once(&state).await.expect("flag sync");
    assert_eq!(
        second.mailboxes[0].delivered, 0,
        "a flag change is not a delivery"
    );
    assert_eq!(
        second.mailboxes[0].patched, 1,
        "one item's flags are patched"
    );
    assert_eq!(second.mailboxes[0].deleted, 0);
    assert_eq!(second.mailboxes[0].messages, 1);
    imap.wait_idle().await;

    let delta: Vec<String> = imap
        .commands()
        .into_iter()
        .skip(before_commands)
        .map(|line| line.to_ascii_uppercase())
        .collect();
    assert!(
        !delta.iter().any(|line| line.contains("BODY.PEEK[]")),
        "a flag change must not fetch the body: {delta:?}"
    );
    assert!(
        !delta
            .iter()
            .any(|line| line.contains("BODY.PEEK[HEADER.FIELDS")),
        "a flag change must not fetch headers: {delta:?}"
    );

    let after = item_detail(&ts, &source.id, &item_id).await;
    assert_eq!(after["version"], version, "the folder did not change");
    assert_eq!(after["fields"]["flags"], json!(["\\Seen", "\\Flagged"]));
    assert_eq!(after["tags"], json!([]), "the patch leaves tags empty");
    assert_eq!(after["text"], before["text"], "the stored text stays");
    assert_eq!(
        after["fields"]["attachments"], before["fields"]["attachments"],
        "the patch leaves the other custom fields"
    );

    let list: Value = ts
        .client
        .get(&format!("/v1/sources/{}/items", source.id))
        .await
        .expect("list items")
        .json()
        .expect("list JSON");
    assert_eq!(
        list["items"][0]["fields"]["flags"],
        json!(["\\Seen", "\\Flagged"]),
        "the item list carries the patched flags"
    );

    // The stored text is still searchable: a patch does not rebuild the chunks.
    let hits: Value = ts
        .client
        .post_json(
            "/v1/search",
            &json!({"query": "flagpatchstays", "limit": 10}),
        )
        .await
        .expect("search")
        .json()
        .expect("search JSON");
    let hits = hits["hits"].as_array().expect("hits");
    assert_eq!(hits.len(), 1, "the patched item is still one hit");
    assert_eq!(hits[0]["id"], item_id);
    assert_eq!(hits[0]["fields"]["flags"], json!(["\\Seen", "\\Flagged"]));
    assert!(
        hits[0]["passages"][0]["text"]
            .as_str()
            .expect("passage text")
            .contains("flagpatchstays"),
        "the stored text is unchanged: {hits:?}"
    );
}

// TC-104, #62 story 5: an item stored without `fields.flags` is patched even
// when the mailbox reports no flags. "No flag list stored yet" and "stored with
// no flags" must not look the same, or an item stored before the field existed
// would never get its empty list written.
#[tokio::test]
async fn tc_104_item_without_a_stored_flag_list_is_patched_with_an_empty_list() {
    let ts = TestHausteich::start().await;
    let raw = raw_message("NoFlags", "noflags@example.test", "noflags stored body");
    let mut mail = BTreeMap::new();
    mail.insert(
        "INBOX".to_string(),
        MockMailbox::new(vec![MockMessage::new(1, &[], raw.clone())]),
    );
    let imap = MockImapServer::start(mail).await;
    let source = approved_source(&ts, "Personal").await;
    let state = state_for(source.clone());
    let item_id =
        hausteich_rinnsal_imap::mail::item_id_of(&raw).expect("the message has a Message-ID");

    // The item as an earlier build stored it: the current folder version, but no
    // `fields.flags` at all.
    let earlier = hausteich_client::ItemPayload {
        version: hausteich_rinnsal_imap::mail::version("INBOX"),
        format: "text/plain".to_string(),
        text: "noflags stored body\r\n".to_string(),
        title: Some("NoFlags".to_string()),
        container: Some("INBOX".to_string()),
        ..Default::default()
    };
    assert!(earlier.fields.is_empty(), "the earlier item has no fields");
    let put = ts
        .client
        .put_item(&source.id, &item_id, &source.token, &earlier)
        .await
        .expect("earlier delivery");
    assert_eq!(put.status, 201, "body: {}", put.text());
    let before = item_detail(&ts, &source.id, &item_id).await;
    assert_eq!(
        before["fields"].get("flags"),
        None,
        "the earlier item carries no flag list"
    );

    let rinnsal = Rinnsal::new(config(
        &ts,
        ts.dir.path().join("state.json"),
        vec![mailbox("Personal", imap.port(), &["INBOX"])],
    ))
    .expect("rinnsal");
    let sync = rinnsal.sync_once(&state).await.expect("flag reconcile");
    assert_eq!(
        sync.mailboxes[0].delivered, 0,
        "the version is unchanged, so nothing is delivered"
    );
    assert_eq!(
        sync.mailboxes[0].patched, 1,
        "the missing flag list is written even though the mailbox has none"
    );

    let after = item_detail(&ts, &source.id, &item_id).await;
    assert_eq!(after["version"], before["version"]);
    assert_eq!(
        after["fields"]["flags"],
        json!([]),
        "the item now carries an empty flag list"
    );

    // From here the same folder and the same flags compare equal.
    let second = rinnsal.sync_once(&state).await.expect("second sync");
    assert_eq!(second.mailboxes[0].patched, 0);
    assert_eq!(second.mailboxes[0].unchanged, 1);
}

// TC-104, TC-119: the mailbox flags are compared with `fields.flags` ignoring
// order. An equal set sends nothing, so the source's last-item-change marker
// stays where it was and the stored flag order stays as delivered.
#[tokio::test]
async fn tc_104_tc_119_same_flag_set_in_any_order_writes_nothing() {
    let ts = TestHausteich::start().await;
    let raw = raw_message("Order", "flagorder@example.test", "flagorder stored body");
    let mut mail = BTreeMap::new();
    mail.insert(
        "INBOX".to_string(),
        MockMailbox::new(vec![MockMessage::new(
            1,
            &["\\Seen", "\\Flagged"],
            raw.clone(),
        )]),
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
    assert_eq!(first.mailboxes[0].delivered, 1);
    let item_id = item_id_for_locator(&ts, &source.id, "flagorder@example.test").await;
    let written = ts.last_item_change(&source.id).await;
    assert!(!written.is_empty(), "the delivery recorded a change");

    // The same two flags in the other order. A set comparison sees no change.
    imap.set_messages(
        "INBOX",
        vec![MockMessage::new(1, &["\\Flagged", "\\Seen"], raw.clone())],
    );
    imap.wait_idle().await;
    let before_commands = imap.commands().len();
    // Leave the clock room so any write would land on a different millisecond.
    tokio::time::sleep(std::time::Duration::from_millis(20)).await;

    let second = rinnsal.sync_once(&state).await.expect("reordered sync");
    assert_eq!(second.mailboxes[0].delivered, 0);
    assert_eq!(
        second.mailboxes[0].patched, 0,
        "an equal flag set sends no patch"
    );
    assert_eq!(second.mailboxes[0].unchanged, 1);
    imap.wait_idle().await;

    let delta: Vec<String> = imap
        .commands()
        .into_iter()
        .skip(before_commands)
        .map(|line| line.to_ascii_uppercase())
        .collect();
    assert!(
        !delta.iter().any(|line| line.contains("BODY.PEEK[]")),
        "an equal flag set must not fetch the body: {delta:?}"
    );
    assert_eq!(
        ts.last_item_change(&source.id).await,
        written,
        "an equal flag set writes nothing"
    );

    let after = item_detail(&ts, &source.id, &item_id).await;
    assert_eq!(
        after["fields"]["flags"],
        json!(["\\Seen", "\\Flagged"]),
        "the stored flags keep their order because nothing was written"
    );
}

// TC-104: after a restart the address tree is empty, so every UID looks new and
// each item is identified from its headers. The flags are compared with the
// pond's item list: an equal set writes nothing, a different set is patched,
// and neither fetches a body.
#[tokio::test]
async fn tc_104_restart_compares_flags_with_the_item_list() {
    let ts = TestHausteich::start().await;
    let raw = raw_message("Restart", "restart@example.test", "restart stored body");
    let mut mail = BTreeMap::new();
    mail.insert(
        "INBOX".to_string(),
        MockMailbox::new(vec![MockMessage::new(1, &[], raw.clone())]),
    );
    let imap = MockImapServer::start(mail).await;
    let source = approved_source(&ts, "Personal").await;
    let state = state_for(source.clone());
    let state_file = ts.dir.path().join("state.json");
    let first_rinnsal = Rinnsal::new(config(
        &ts,
        state_file.clone(),
        vec![mailbox("Personal", imap.port(), &["INBOX"])],
    ))
    .expect("rinnsal");
    let first = first_rinnsal.sync_once(&state).await.expect("initial sync");
    assert_eq!(first.mailboxes[0].delivered, 1);
    let item_id = item_id_for_locator(&ts, &source.id, "restart@example.test").await;
    let written = ts.last_item_change(&source.id).await;

    // A restart: a fresh process has no address tree, only the state file.
    let rinnsal = Rinnsal::new(config(
        &ts,
        state_file,
        vec![mailbox("Personal", imap.port(), &["INBOX"])],
    ))
    .expect("restarted rinnsal");
    imap.wait_idle().await;
    let before_commands = imap.commands().len();
    tokio::time::sleep(std::time::Duration::from_millis(20)).await;

    let after_restart = rinnsal.sync_once(&state).await.expect("restart sync");
    assert_eq!(after_restart.mailboxes[0].delivered, 0);
    assert_eq!(after_restart.mailboxes[0].patched, 0);
    assert_eq!(after_restart.mailboxes[0].unchanged, 1);
    imap.wait_idle().await;
    let delta: Vec<String> = imap
        .commands()
        .into_iter()
        .skip(before_commands)
        .map(|line| line.to_ascii_uppercase())
        .collect();
    assert!(
        delta
            .iter()
            .any(|line| line.contains("BODY.PEEK[HEADER.FIELDS")),
        "a restart identifies items from headers: {delta:?}"
    );
    assert!(
        !delta.iter().any(|line| line.contains("BODY.PEEK[]")),
        "a restart with equal flags must not fetch the body: {delta:?}"
    );
    assert_eq!(
        ts.last_item_change(&source.id).await,
        written,
        "a restart with equal flags writes nothing"
    );

    // After the restart a changed flag set is still a patch, not a delivery.
    imap.set_messages("INBOX", vec![MockMessage::new(1, &["\\Answered"], raw)]);
    imap.wait_idle().await;
    let before_commands = imap.commands().len();
    let flag_change = rinnsal.sync_once(&state).await.expect("restart flag sync");
    assert_eq!(flag_change.mailboxes[0].delivered, 0);
    assert_eq!(flag_change.mailboxes[0].patched, 1);
    imap.wait_idle().await;
    let delta: Vec<String> = imap
        .commands()
        .into_iter()
        .skip(before_commands)
        .map(|line| line.to_ascii_uppercase())
        .collect();
    assert!(
        !delta.iter().any(|line| line.contains("BODY.PEEK[]")),
        "a restart still patches flags without a body fetch: {delta:?}"
    );
    let after = item_detail(&ts, &source.id, &item_id).await;
    assert_eq!(after["fields"]["flags"], json!(["\\Answered"]));
}

// TC-34, TC-35: a message stored under the old folder+flags version is
// delivered exactly once more. That delivery moves its flags out of `tags`
// into the custom field `fields.flags`, after which the same folder and flags
// compare equal and nothing is written.
#[tokio::test]
async fn tc_34_tc_35_item_stored_under_the_old_version_is_delivered_once() {
    let ts = TestHausteich::start().await;
    let raw = raw_message("Legacy", "legacy@example.test", "legacy re-delivered body");
    let mut mail = BTreeMap::new();
    mail.insert(
        "INBOX".to_string(),
        MockMailbox::new(vec![MockMessage::new(1, &["\\Seen"], raw.clone())]),
    );
    let imap = MockImapServer::start(mail).await;
    let source = approved_source(&ts, "Personal").await;
    let state = state_for(source.clone());
    let item_id =
        hausteich_rinnsal_imap::mail::item_id_of(&raw).expect("the message has a Message-ID");

    // The pond item as the earlier scheme stored it: folder+flags version and
    // the flags in `tags`.
    let legacy = hausteich_client::ItemPayload {
        version: "v1-0f1e2d3c4b5a69788796a5b4c3d2e1f00f1e2d3c4b5a69788796a5b4c3d2e1f0".to_string(),
        format: "text/plain".to_string(),
        text: "legacy re-delivered body\r\n".to_string(),
        title: Some("Legacy".to_string()),
        container: Some("INBOX".to_string()),
        tags: vec!["\\Seen".to_string()],
        ..Default::default()
    };
    let put = ts
        .client
        .put_item(&source.id, &item_id, &source.token, &legacy)
        .await
        .expect("legacy delivery");
    assert_eq!(put.status, 201, "body: {}", put.text());
    let legacy_list: Value = ts
        .client
        .get(&format!("/v1/sources/{}/items", source.id))
        .await
        .expect("list")
        .json()
        .expect("list JSON");
    assert_eq!(
        legacy_list["items"][0]["version"], legacy.version,
        "the pond holds the old version"
    );

    let config = config(
        &ts,
        ts.dir.path().join("state.json"),
        vec![mailbox("Personal", imap.port(), &["INBOX"])],
    );
    let rinnsal = Rinnsal::new(config).expect("rinnsal");
    let first = rinnsal.sync_once(&state).await.expect("migration sync");
    assert_eq!(
        first.mailboxes[0].delivered, 1,
        "a message under the old version is delivered once more"
    );
    assert_eq!(first.mailboxes[0].patched, 0);

    let migrated = item_detail(&ts, &source.id, &item_id).await;
    assert_ne!(migrated["version"], legacy.version);
    assert_eq!(migrated["tags"], json!([]), "the flags leave `tags`");
    assert_eq!(migrated["fields"]["flags"], json!(["\\Seen"]));

    let second = rinnsal.sync_once(&state).await.expect("second sync");
    assert_eq!(second.mailboxes[0].delivered, 0);
    assert_eq!(second.mailboxes[0].patched, 0);
    assert_eq!(second.mailboxes[0].unchanged, 1);
}

// TC-120: a mailbox message carries `content_hash`, the SHA-256 of the raw
// message. An item stored before the hash existed receives it by patch the next
// time its body is read; the sync that only changes flags reads no body and
// writes no hash, and a later body read patches the hash without a new version.
#[tokio::test]
async fn tc_120_message_content_hash_is_patched_on_the_next_body_read() {
    let ts = TestHausteich::start().await;
    let raw = raw_message(
        "Hash me",
        "contenthash@example.test",
        "contenthashbody stored body",
    );
    let hash = hausteich_rinnsal_imap::hash::sha256_hex(&raw);
    let mut mail = BTreeMap::new();
    mail.insert(
        "INBOX".to_string(),
        MockMailbox::new(vec![MockMessage::new(1, &[], raw.clone())]),
    );
    mail.insert("Archive".to_string(), MockMailbox::new(vec![]));
    let imap = MockImapServer::start(mail).await;
    let source = approved_source(&ts, "Personal").await;
    let state = state_for(source.clone());
    let item_id =
        hausteich_rinnsal_imap::mail::item_id_of(&raw).expect("the message has a Message-ID");

    // The pond item as an earlier release stored it: current folder version,
    // the stored flags, and no `content_hash`.
    let earlier = hausteich_client::ItemPayload {
        version: hausteich_rinnsal_imap::mail::version("INBOX"),
        format: "text/plain".to_string(),
        text: "contenthashbody stored body\r\n".to_string(),
        title: Some("Hash me".to_string()),
        container: Some("INBOX".to_string()),
        locator: Some("<contenthash@example.test>".to_string()),
        fields: serde_json::json!({"flags": []})
            .as_object()
            .cloned()
            .unwrap_or_default(),
        ..Default::default()
    };
    let put = ts
        .client
        .put_item(&source.id, &item_id, &source.token, &earlier)
        .await
        .expect("earlier delivery");
    assert_eq!(put.status, 201, "body: {}", put.text());
    let before = item_detail(&ts, &source.id, &item_id).await;
    assert!(
        before.get("content_hash").is_none(),
        "the earlier item carries no hash: {before}"
    );

    // The first sync sees an existing item without a hash. It patches the
    // missing hash and the flags in one call, and that patch reads the body:
    // the hash is the SHA-256 of the raw message.
    let rinnsal = Rinnsal::new(config(
        &ts,
        ts.dir.path().join("state.json"),
        vec![mailbox("Personal", imap.port(), &["INBOX", "Archive"])],
    ))
    .expect("rinnsal");
    imap.set_messages("INBOX", vec![MockMessage::new(1, &["\\Seen"], raw.clone())]);
    imap.wait_idle().await;
    let before_commands = imap.commands().len();
    let flag_sync = rinnsal.sync_once(&state).await.expect("flag sync");
    assert_eq!(flag_sync.mailboxes[0].delivered, 0, "no new version");
    assert_eq!(flag_sync.mailboxes[0].patched, 1, "the flags are patched");
    let delta: Vec<String> = imap
        .commands()
        .into_iter()
        .skip(before_commands)
        .map(|line| line.to_ascii_uppercase())
        .collect();
    assert!(
        delta.iter().any(|line| line.contains("BODY.PEEK[]")),
        "the missing hash reads the body: {delta:?}"
    );
    imap.wait_idle().await;
    let after_flags = item_detail(&ts, &source.id, &item_id).await;
    assert_eq!(after_flags["fields"]["flags"], json!(["\\Seen"]));
    assert_eq!(
        after_flags["content_hash"], hash,
        "the missing hash arrives by patch"
    );
    assert_eq!(after_flags["version"], before["version"], "no new version");
    assert_eq!(
        after_flags["text"], before["text"],
        "the hash patch keeps the stored text"
    );

    // A later flag change has no missing hash to patch: it is the flags alone
    // and reads no body.
    imap.set_messages(
        "INBOX",
        vec![MockMessage::new(1, &["\\Seen", "\\Flagged"], raw.clone())],
    );
    imap.wait_idle().await;
    let before_commands = imap.commands().len();
    let flag_sync = rinnsal.sync_once(&state).await.expect("second flag sync");
    assert_eq!(flag_sync.mailboxes[0].patched, 1);
    let delta: Vec<String> = imap
        .commands()
        .into_iter()
        .skip(before_commands)
        .map(|line| line.to_ascii_uppercase())
        .collect();
    assert!(
        !delta.iter().any(|line| line.contains("BODY.PEEK[]")),
        "a flag change alone must not fetch the body: {delta:?}"
    );
    imap.wait_idle().await;
    let after_flags = item_detail(&ts, &source.id, &item_id).await;
    assert_eq!(
        after_flags["fields"]["flags"],
        json!(["\\Seen", "\\Flagged"])
    );
    assert_eq!(
        after_flags["content_hash"], hash,
        "a flag change leaves the hash alone"
    );

    // The message changes folder: its version changes, so its body is read and
    // the hash arrives with the delivery.
    imap.set_messages("INBOX", vec![]);
    imap.set_messages(
        "Archive",
        vec![MockMessage::new(1, &["\\Seen"], raw.clone())],
    );
    imap.wait_idle().await;
    let move_sync = rinnsal.sync_once(&state).await.expect("move sync");
    assert_eq!(move_sync.mailboxes[0].delivered, 1);
    let moved = item_detail(&ts, &source.id, &item_id).await;
    assert_ne!(moved["version"], before["version"]);
    assert_eq!(
        moved["content_hash"], hash,
        "the hash is the SHA-256 of the raw message"
    );

    let list: Value = ts
        .client
        .get(&format!("/v1/sources/{}/items", source.id))
        .await
        .expect("list items")
        .json()
        .expect("list JSON");
    assert_eq!(list["items"][0]["content_hash"], hash);

    // A message that already carries its hash keeps it and writes nothing.
    let written = ts.last_item_change(&source.id).await;
    let steady = rinnsal.sync_once(&state).await.expect("steady sync");
    assert_eq!(steady.mailboxes[0].delivered, 0);
    assert_eq!(steady.mailboxes[0].patched, 0);
    assert_eq!(ts.last_item_change(&source.id).await, written);
}
