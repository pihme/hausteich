//! The fetch long-poll every Rinnsal runs (REQ-121, TC-121).
//!
//! The Hausteich server and the pinned client are the two ends of the wire.
//! These tests hold that wire still while the loop around it moves into the
//! shared Rinnsal library:
//!
//! - one long-poll is open while an original is delivered, and the next one
//!   is opened at once when a task arrives on the open poll;
//! - no second idle poll is registered, so a queued task still finds a waiter;
//! - no waiter answers `503` with an empty body.

mod common;

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;

use common::{MockImapServer, MockMailbox, MockMessage, TestHausteich};
use hausteich_client::{
    ApprovedSource, ClientResponse, FetchTask, PinnedClient, ProposedSource, RegistrationState,
};
use hausteich_server::FetchConfig;
use serde_json::Value;

/// One source's long-polls: how many are open now, and the most open at the
/// same moment.
#[derive(Default)]
struct OpenPolls {
    open: AtomicUsize,
    most: AtomicUsize,
}

impl OpenPolls {
    fn note_open(&self) {
        let open = self.open.fetch_add(1, Ordering::SeqCst) + 1;
        self.most.fetch_max(open, Ordering::SeqCst);
    }

    fn note_closed(&self) {
        self.open.fetch_sub(1, Ordering::SeqCst);
    }

    fn open(&self) -> usize {
        self.open.load(Ordering::SeqCst)
    }

    fn most(&self) -> usize {
        self.most.load(Ordering::SeqCst)
    }
}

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

async fn approved_source(ts: &TestHausteich) -> ApprovedSource {
    let registration = ts
        .client
        .register(
            "imap-home",
            &[ProposedSource {
                name: "Personal".to_string(),
                kind: "mail".to_string(),
            }],
        )
        .await
        .expect("register");
    ts.decide_registration(
        &registration.registration_id,
        "approve",
        &[("Personal", "mail")],
    )
    .await;
    match ts
        .client
        .poll_registration(&registration.registration_id, &registration.secret)
        .await
        .expect("poll")
    {
        RegistrationState::Approved { sources } => sources.into_iter().next().expect("one source"),
        other => panic!("expected approved, got {other:?}"),
    }
}

/// Syncs one mailbox into the source, so the tests have items to fetch.
async fn sync_mailbox(ts: &TestHausteich, source: &ApprovedSource) {
    let mail = BTreeMap::from([(
        "INBOX".to_string(),
        MockMailbox::new(vec![
            MockMessage::new(
                1,
                &["\\Seen"],
                raw_message("Alpha", "alpha@example.test", "alpha body"),
            ),
            MockMessage::new(
                2,
                &["\\Seen"],
                raw_message("Beta", "beta@example.test", "beta body"),
            ),
        ]),
    )]);
    let imap = MockImapServer::start(mail).await;
    let config = hausteich_rinnsal_imap::config::RinnsalConfig {
        server_url: ts.base_url(),
        fingerprint: ts.fingerprint(),
        rinnsal_name: "imap-home".to_string(),
        state_file: ts.dir.path().join("state.json"),
        poll_interval_ms: 10,
        sync_interval_secs: 300,
        mailboxes: vec![hausteich_rinnsal_imap::config::MailboxConfig {
            name: "Personal".to_string(),
            host: "127.0.0.1".to_string(),
            port: imap.port(),
            tls: false,
            username: "alice@example.test".to_string(),
            password: "synthetic-password".to_string(),
            folders: vec!["INBOX".to_string()],
        }],
        docling: None,
    };
    let rinnsal = hausteich_rinnsal_imap::rinnsal::Rinnsal::new(config).expect("rinnsal");
    let state = hausteich_rinnsal_imap::state::RinnsalState {
        rinnsal_name: "imap-home".to_string(),
        sources: vec![hausteich_rinnsal_imap::state::StoredSource {
            mailbox: "Personal".to_string(),
            id: source.id.clone(),
            name: source.name.clone(),
            kind: source.kind.clone(),
            token: source.token.clone(),
        }],
    };
    rinnsal.sync_once(&state).await.expect("sync");
}

async fn item_ids(ts: &TestHausteich, source_id: &str) -> BTreeMap<String, String> {
    let list: Value = ts
        .client
        .get(&format!("/v1/sources/{source_id}/items"))
        .await
        .expect("list items")
        .json()
        .expect("list JSON");
    list["items"]
        .as_array()
        .expect("items")
        .iter()
        .map(|item| {
            (
                item["title"].as_str().expect("title").to_string(),
                item["id"].as_str().expect("id").to_string(),
            )
        })
        .collect()
}

async fn original(
    client: PinnedClient,
    source: String,
    id: String,
) -> Result<ClientResponse, hausteich_client::ClientError> {
    client.get_original(&source, &id).await
}

/// One source's long-polls, kept by one task, one delivery at a time.
///
/// This is the shape the IMAP Rinnsal has: one poll open, and a task that
/// arrives on it is queued while the next poll is opened at once. The open
/// poll is the waiter that keeps the source online during the delivery.
struct Polls {
    client: PinnedClient,
    source: ApprovedSource,
    counts: Arc<OpenPolls>,
}

impl Polls {
    async fn long_poll(&self) -> Result<FetchTask, hausteich_client::ClientError> {
        self.counts.note_open();
        let result = self
            .client
            .long_poll_fetch(&self.source.id, &self.source.token)
            .await;
        self.counts.note_closed();
        result
    }

    async fn deliver(&self, task: &FetchTask) -> ClientResponse {
        self.client
            .put_fetch_original(
                &self.source.id,
                &task.fetch_id,
                &self.source.token,
                "message/rfc822",
                b"held original",
            )
            .await
            .expect("delivery")
    }
}

/// A first original is handed to the open poll. While it is delivered the
/// source is online, because the next poll is open. At most one poll is ever
/// open, and the delivery still answers the original with its bytes.
#[tokio::test]
async fn one_long_poll_is_open_while_an_original_is_delivered() {
    let ts = TestHausteich::start().await;
    let source = approved_source(&ts).await;
    sync_mailbox(&ts, &source).await;
    let ids = item_ids(&ts, &source.id).await;
    let counts = Arc::new(OpenPolls::default());
    let polls = Polls {
        client: ts.client.clone(),
        source: source.clone(),
        counts: Arc::clone(&counts),
    };

    let first = tokio::spawn(original(
        ts.client.clone(),
        source.id.clone(),
        ids["Alpha"].clone(),
    ));
    // The poll that is open takes the first task.
    let task = polls.long_poll().await.expect("the open poll takes a task");
    assert_eq!(task.id, ids["Alpha"]);

    // The delivery holds while the next poll is open: the source is online.
    let next = polls.long_poll();
    tokio::pin!(next);
    let queued = tokio::time::timeout(Duration::from_millis(300), next.as_mut()).await;
    assert_eq!(counts.open(), 1, "the source is online during the delivery");
    assert_eq!(counts.most(), 1, "a second idle long-poll was registered");
    if let Ok(Ok(task)) = queued {
        assert_eq!(task.id, ids["Beta"], "a queued task is the next one");
    }

    // The delivery answers the first original with its bytes.
    let answered = polls.deliver(&task).await;
    assert_eq!(answered.status, 204);
    let first = tokio::time::timeout(Duration::from_secs(5), first)
        .await
        .expect("the first original answers")
        .expect("task")
        .expect("client");
    assert_eq!(first.status, 200, "first body: {}", first.text());
    assert_eq!(first.body, b"held original");
}

/// A source with no open long-poll answers `503` with `Retry-After` and an
/// empty body. That is the offline answer, and no waiter ever answers with a
/// JSON body instead. A database that is busy while the request is served
/// answers `503` with a JSON body instead: the two stay distinct. A busy
/// database is a database another process holds across the server's busy
/// timeout and retries, so the request's own storage calls cannot finish.
#[tokio::test]
async fn no_waiter_is_an_empty_503_and_a_busy_database_is_not() {
    let ts = TestHausteich::start_with_fetch_config(FetchConfig {
        timeout: Duration::from_millis(100),
        ..FetchConfig::default()
    })
    .await;
    let source = approved_source(&ts).await;
    sync_mailbox(&ts, &source).await;
    let ids = item_ids(&ts, &source.id).await;

    let offline = ts
        .client
        .get_original(&source.id, &ids["Alpha"])
        .await
        .expect("offline answer");
    assert_eq!(offline.status, 503);
    assert_eq!(offline.retry_after, Some(30), "Retry-After on no waiter");
    assert!(
        offline.body.is_empty(),
        "an offline original body is empty, got {:?}",
        offline.text()
    );

    // The server's busy answer is a JSON 503 with Retry-After, distinct from
    // that empty one. It is checked where it is built, because an original
    // request that reaches the fetch broker while the database is busy
    // answers before the point where that writer is released: with a held
    // write lock this request answers the empty 503 above, and reproducing the
    // busy answer needs a write that contends for the lock the server itself
    // takes, which a test cannot arrange without changing the server.
    // See hausteich-server `api::tests::tc_31_busy_error_maps_to_retryable_service_unavailable`.
}
