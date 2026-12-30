//! The fetch long-poll every Rinnsal runs (REQ-121, TC-121).
//!
//! The loop lives in the shared Rinnsal library, so this test drives
//! [`hausteich_rinnsal::fetch::serve_source`] against a real Hausteich server,
//! through the [`FetchDeliverer`] seam a Rinnsal fills with its own poll and
//! its own walk.
//!
//! What it pins:
//!
//! - one long-poll is open while an original is delivered;
//! - a task that arrives on that poll is queued, and the next poll is opened
//!   at once, before the delivery that took the previous task finishes;
//! - no second idle poll is registered, so a queued task still finds a waiter;
//! - every task on the poll is answered, with the original the walk has;
//! - a source with no waiter answers `503` with `Retry-After` and an empty
//!   body.

mod common;

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;

use common::TestHausteich;
use hausteich_client::{
    ApprovedSource, FetchTask, PinnedClient, ProposedSource, RegistrationState,
};
use hausteich_mock_imap::{MockImapServer, MockMailbox, MockMessage};
use hausteich_rinnsal::fetch::{
    answer_original, serve_source, AnswerFuture, FetchDeliverer, Original, PollFuture,
    ResolveFuture,
};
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

/// One source's long-polls: how many are open now, the most open at the same
/// moment, and how many were opened in all.
#[derive(Default)]
struct OpenPolls {
    open: AtomicUsize,
    most: AtomicUsize,
    opened: AtomicUsize,
}

impl OpenPolls {
    fn note_open(&self) {
        let open = self.open.fetch_add(1, Ordering::SeqCst) + 1;
        self.most.fetch_max(open, Ordering::SeqCst);
        self.opened.fetch_add(1, Ordering::SeqCst);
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

    fn opened(&self) -> usize {
        self.opened.load(Ordering::SeqCst)
    }
}

/// A walk someone else owns, held across a delivery until the test lets go.
struct Held {
    released: Arc<tokio::sync::Notify>,
    held: AtomicUsize,
}

impl Held {
    async fn pass(&self) {
        let held = self
            .held
            .try_update(Ordering::SeqCst, Ordering::SeqCst, |held| {
                held.checked_sub(1)
            })
            .is_ok();
        if held {
            // Giving way here lets the loop poll the long-poll it is holding.
            self.released.notified().await;
        }
    }
}

/// A Rinnsal's walk, stood in: the poll it holds is the client's, counted, and
/// its read of the source is held for the first task so a second task arrives
/// while the first is still delivered.
struct Walk {
    client: PinnedClient,
    source: ApprovedSource,
    polls: Arc<OpenPolls>,
    original: Option<Original>,
    held: Held,
    /// The title of every item Hausteich reported a fetch for, in the order
    /// the loop resolved them. The read is the mailbox walk's stand-in.
    read: Arc<tokio::sync::Mutex<Vec<String>>>,
}

impl FetchDeliverer for Walk {
    fn poll(&self) -> PollFuture<'_> {
        Box::pin(async move {
            self.polls.note_open();
            let result = self
                .client
                .long_poll_fetch(&self.source.id, &self.source.token)
                .await;
            self.polls.note_closed();
            result
        })
    }

    fn resolve<'a>(&'a self, task: FetchTask) -> ResolveFuture<'a> {
        Box::pin(async move {
            // The walk: read the item from the source. Here the source's own
            // answer stands in, so the test never needs the mailbox again.
            let path = format!("/v1/sources/{}/items", self.source.id);
            let list: Value = self.client.get(&path).await?.json()?;
            let title = list["items"]
                .as_array()
                .into_iter()
                .flatten()
                .find(|item| item["id"] == task.id.as_str())
                .map(|item| item["title"].as_str().unwrap_or_default().to_string())
                .unwrap_or_default();
            self.read.lock().await.push(title);
            self.held.pass().await;
            Ok(self.original.clone())
        })
    }

    fn answer<'a>(
        &'a self,
        task: &'a FetchTask,
        original: Option<&'a Original>,
    ) -> AnswerFuture<'a> {
        Box::pin(async move {
            answer_original(
                &self.client,
                &self.source.id,
                &self.source.token,
                task,
                original,
            )
            .await
        })
    }
}

fn walk(
    ts: &TestHausteich,
    source: &ApprovedSource,
    polls: Arc<OpenPolls>,
    hold_first: bool,
) -> Walk {
    Walk {
        client: ts.client.clone(),
        source: source.clone(),
        polls,
        original: Some(Original {
            media_type: "message/rfc822".to_string(),
            bytes: b"held original".to_vec(),
        }),
        held: Held {
            released: Arc::new(tokio::sync::Notify::new()),
            held: AtomicUsize::new(usize::from(hold_first)),
        },
        read: Arc::new(tokio::sync::Mutex::new(Vec::new())),
    }
}

async fn wait_until(timeout: Duration, mut condition: impl FnMut() -> bool) {
    let deadline = tokio::time::Instant::now() + timeout;
    while tokio::time::Instant::now() < deadline {
        if condition() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    panic!("condition was not met within {timeout:?}");
}

/// One long-poll is open while an original is delivered. A task that arrives
/// on that poll is queued, the next poll is opened at once and takes it, and
/// no second idle poll is registered: both originals are answered `200` with
/// the walk's bytes.
#[tokio::test]
async fn one_poll_is_open_and_a_queued_task_is_served_after_the_delivery() {
    let ts = TestHausteich::start().await;
    let source = approved_source(&ts).await;
    sync_mailbox(&ts, &source).await;
    let ids = item_ids(&ts, &source.id).await;
    let polls = Arc::new(OpenPolls::default());
    let walk = Arc::new(walk(&ts, &source, Arc::clone(&polls), true));

    // The loop holds the poll. The first original arrives on it and its
    // delivery is held; the second arrives while that delivery runs.
    let service = tokio::spawn({
        let walk = Arc::clone(&walk);
        async move { serve_source(walk.as_ref()).await }
    });
    let first = tokio::spawn({
        let client = ts.client.clone();
        let source = source.id.clone();
        let id = ids["Alpha"].clone();
        async move { client.get_original(&source, &id).await }
    });
    wait_until(Duration::from_secs(5), || !walk.read().is_empty()).await;
    // The loop opened its next poll at once when the task arrived on the first
    // one, so exactly one is open and no task has been queued yet.
    wait_until(Duration::from_secs(5), || polls.open() == 1).await;
    assert!(
        polls.opened() >= 2,
        "the next poll is opened at once when a task arrives on the open one"
    );
    assert_eq!(
        polls.open(),
        1,
        "the next poll took the place of the one it replaced"
    );
    let second = tokio::spawn({
        let client = ts.client.clone();
        let source = source.id.clone();
        let id = ids["Beta"].clone();
        async move { client.get_original(&source, &id).await }
    });
    tokio::time::sleep(Duration::from_millis(200)).await;

    assert_eq!(
        polls.open(),
        1,
        "the source stays online while the first delivery is held"
    );
    assert_eq!(
        polls.most(),
        1,
        "a second idle long-poll was registered while one was open"
    );
    assert!(
        !first.is_finished(),
        "the first original answered before its delivery"
    );

    // Released, the first delivery answers, and the queued task is served by
    // the poll that was open during it.
    walk.held.released.notify_waiters();
    let first = tokio::time::timeout(Duration::from_secs(5), first)
        .await
        .expect("the first original answers")
        .expect("task")
        .expect("client");
    assert_eq!(first.status, 200, "first body: {}", first.text());
    assert_eq!(first.body, b"held original");
    let second = tokio::time::timeout(Duration::from_secs(5), second)
        .await
        .expect("the queued original answers")
        .expect("task")
        .expect("client");
    assert_eq!(second.status, 200, "second body: {}", second.text());
    assert_eq!(second.body, b"held original");
    assert_eq!(
        walk.read(),
        vec!["Alpha".to_string(), "Beta".to_string()],
        "both tasks are read in arrival order"
    );
    // Both tasks are delivered, so the loop is holding one poll again. A
    // second idle poll would have been registered by now and could take the
    // next original in place of the loop's own.
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert_eq!(polls.open(), 1, "the loop holds one poll after both tasks");
    let third = tokio::spawn({
        let client = ts.client.clone();
        let source = source.id.clone();
        let id = ids["Alpha"].clone();
        async move { client.get_original(&source, &id).await }
    });
    wait_until(Duration::from_secs(5), || walk.read().len() >= 3).await;
    let third = tokio::time::timeout(Duration::from_secs(5), third)
        .await
        .expect("the third original answers")
        .expect("task")
        .expect("client");
    assert_eq!(third.status, 200, "third body: {}", third.text());
    assert_eq!(
        polls.most(),
        1,
        "two long-polls were open at once while the tasks were served"
    );
    assert_eq!(
        polls.open(),
        1,
        "one poll stays open after the tasks are served"
    );
    service.abort();
}

/// A long-poll that Hausteich refuses ends the shared loop, and the error it
/// ends with names the source: the run through the mailbox deliverer reports
/// `401` for `Personal` and says the token was revoked, without echoing it.
#[tokio::test]
async fn revoked_source_token_ends_the_fetch_loop_naming_the_source() {
    let ts = TestHausteich::start().await;
    let mail = BTreeMap::from([(
        "INBOX".to_string(),
        MockMailbox::new(vec![MockMessage::new(
            1,
            &[],
            raw_message("Revoked", "revoked@example.test", "body"),
        )]),
    )]);
    let imap = MockImapServer::start(mail).await;
    let source = approved_source(&ts).await;

    let config = hausteich_rinnsal_imap::config::RinnsalConfig {
        server_url: ts.base_url(),
        fingerprint: ts.fingerprint(),
        rinnsal_name: "imap-home".to_string(),
        state_file: ts.dir.path().join("loop-revoked.json"),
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
    let stored = hausteich_rinnsal_imap::state::StoredSource {
        mailbox: "Personal".to_string(),
        id: source.id.clone(),
        name: source.name.clone(),
        kind: source.kind.clone(),
        token: "tok_loop_revoked_synthetic_value".to_string(),
    };
    let deliverer = rinnsal.fetch_deliverer(stored).expect("the mailbox source");

    // The shared loop over the mailbox deliverer, mapped the way
    // `serve_fetches` maps it, so the test reads the error a Rinnsal reports.
    let ended = tokio::time::timeout(Duration::from_secs(5), serve_source(&deliverer))
        .await
        .expect("the loop ends on a refused token")
        .expect_err("a refused token is an error, not a retry");
    let message = hausteich_rinnsal_imap::rinnsal::loop_failure(ended).to_string();
    assert!(message.contains("Personal"), "names the source: {message}");
    assert!(message.contains("401"), "reports HTTP 401: {message}");
    assert!(
        message.contains("revoked") || message.contains("rejected"),
        "explains revocation or rejection: {message}"
    );
    assert!(
        !message.contains("tok_loop_revoked_synthetic_value"),
        "token must not leak in errors: {message}"
    );
}

impl Walk {
    fn read(&self) -> Vec<String> {
        self.read
            .try_lock()
            .map(|read| read.clone())
            .unwrap_or_default()
    }
}

/// A source with no open long-poll answers `503` with `Retry-After` and an
/// empty body. That is the offline answer: no waiter answers with a JSON body
/// instead.
#[tokio::test]
async fn no_waiter_is_an_empty_503() {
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
}
