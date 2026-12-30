mod common;

use std::collections::BTreeMap;
use std::time::Duration;

use common::TestHausteich;
use hausteich_mock_imap::{MockImapServer, MockMailbox, MockMessage};
use hausteich_rinnsal_imap::config::{MailboxConfig, RinnsalConfig};
use hausteich_rinnsal_imap::rinnsal::{RegistrationDecision, Rinnsal, RinnsalError};
use hausteich_rinnsal_imap::state::StoredSource;
use serde_json::{json, Value};

fn raw_message(subject: &str, message_id: &str, body: &str) -> Vec<u8> {
    format!(
        "From: Alice <alice@example.test>\r\n\
         To: bob@example.test\r\n\
         Cc: carol@example.test\r\n\
         Date: Sat, 14 Mar 2026 10:26:53 +0100\r\n\
         Subject: {subject}\r\n\
         Message-ID: <{message_id}>\r\n\
         In-Reply-To: <parent@example.test>\r\n\
         References: <root@example.test> <parent@example.test>\r\n\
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

// TC-4, TC-33, TC-35: one process proposes two mailboxes as two sources, the
// owner approves, tokens are stored with protected permissions, and the initial
// sync delivers each mailbox's messages to its own source with all fields.
#[tokio::test]
async fn tc_04_tc_33_tc_35_register_approve_and_initial_sync() {
    let ts = TestHausteich::start().await;

    let mut personal_mail = BTreeMap::new();
    personal_mail.insert(
        "INBOX".to_string(),
        MockMailbox::new(vec![MockMessage::new(
            3,
            &["\\Seen"],
            raw_message(
                "Heat pump offer",
                "personal-1@example.test",
                "Quoted reply and signature stay here.\r\n> quoted\r\n-- \r\nSig",
            ),
        )]),
    );
    let personal_imap = MockImapServer::start(personal_mail).await;

    let mut work_mail = BTreeMap::new();
    work_mail.insert(
        "INBOX".to_string(),
        MockMailbox::new(vec![MockMessage::new(
            8,
            &["\\Answered"],
            raw_message("Work report", "work-1@example.test", "work body"),
        )]),
    );
    let work_imap = MockImapServer::start(work_mail).await;

    let state_file = ts.dir.path().join("state").join("imap.json");
    let config = config(
        &ts,
        state_file.clone(),
        vec![
            mailbox("Personal", personal_imap.port(), &["INBOX"]),
            mailbox("Work", work_imap.port(), &["INBOX"]),
        ],
    );
    let rinnsal = Rinnsal::new(config.clone()).expect("rinnsal config valid");

    let pending = tokio::spawn({
        let rinnsal_config = config.clone();
        async move {
            let rinnsal = Rinnsal::new(rinnsal_config).expect("rinnsal");
            rinnsal.load_or_register(Duration::from_millis(10)).await
        }
    });
    let registration_id = ts.wait_for_pending_registration().await;
    ts.decide_registration(
        &registration_id,
        "approve",
        &[("Personal mailbox", "mail"), ("Work mailbox", "mail")],
    )
    .await;

    let decision = tokio::time::timeout(Duration::from_secs(5), pending)
        .await
        .expect("registration finishes")
        .expect("task succeeds")
        .expect("registration approved");
    let state = match decision {
        RegistrationDecision::Approved(state) => state,
        RegistrationDecision::Denied => panic!("expected approval"),
    };
    assert_eq!(state.rinnsal_name, "imap-home");
    assert_eq!(state.sources.len(), 2);
    assert_eq!(state.sources[0].mailbox, "Personal");
    assert_eq!(state.sources[0].name, "Personal mailbox");
    assert_eq!(state.sources[0].kind, "mail");
    assert_eq!(state.sources[1].mailbox, "Work");
    assert_ne!(state.sources[0].id, state.sources[1].id);
    assert!(!state.sources[0].token.is_empty());
    assert!(!state.sources[1].token.is_empty());
    assert_ne!(state.sources[0].token, state.sources[1].token);
    assert!(!format!("{state:?}").contains(&state.sources[0].token));
    assert!(state_file.exists());
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(&state_file)
            .expect("state metadata")
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(mode, 0o600);
    }

    // Delivering uses the stored tokens for the matching sources.
    let report = rinnsal.sync_once(&state).await.expect("initial sync");
    assert_eq!(report.mailboxes.len(), 2);
    assert_eq!(report.mailboxes[0].messages, 1);
    assert_eq!(report.mailboxes[1].messages, 1);

    let personal_source = &state.sources[0];
    let work_source = &state.sources[1];
    let personal_list: Value = ts
        .client
        .get(&format!("/v1/sources/{}/items", personal_source.id))
        .await
        .expect("list personal")
        .json()
        .expect("list JSON");
    let personal_ids = personal_list["items"].as_array().expect("items array");
    assert_eq!(personal_ids.len(), 1);
    let item_id = personal_ids[0]["id"].as_str().expect("id");
    assert!(item_id.starts_with("msg-"));
    let item: Value = ts
        .client
        .get(&format!(
            "/v1/sources/{}/items/{}",
            personal_source.id, item_id
        ))
        .await
        .expect("get personal item")
        .json()
        .expect("item JSON");
    assert_eq!(item["format"], "text/plain");
    assert!(item["text"]
        .as_str()
        .unwrap()
        .contains("Quoted reply and signature stay here."));
    assert!(item["text"].as_str().unwrap().contains("> quoted"));
    assert!(item["text"].as_str().unwrap().contains("-- \r\nSig"));
    assert_eq!(item["title"], "Heat pump offer");
    assert_eq!(item["author"], "Alice <alice@example.test>");
    assert_eq!(item["date"], "2026-03-14T09:26:53Z");
    assert_eq!(item["container"], "INBOX");
    assert_eq!(item["locator"], "personal-1@example.test");
    assert_eq!(item["tags"], serde_json::json!([]), "mail tags stay empty");
    assert_eq!(
        item["fields"]["flags"],
        serde_json::json!(["\\Seen"]),
        "the IMAP flags are the custom field `flags`"
    );
    assert_eq!(
        item["fields"]["recipients"],
        serde_json::json!(["bob@example.test", "carol@example.test"])
    );
    assert_eq!(item["fields"]["thread"], "root@example.test");
    assert_eq!(item["fields"]["attachments"], serde_json::json!([]));

    let work_list: Value = ts
        .client
        .get(&format!("/v1/sources/{}/items", work_source.id))
        .await
        .expect("list work")
        .json()
        .expect("list JSON");
    assert_eq!(work_list["items"].as_array().unwrap().len(), 1);

    // The personal mock saw only read-only commands.
    let commands = personal_imap.commands();
    let uppercase: Vec<String> = commands
        .iter()
        .map(|line| line.to_ascii_uppercase())
        .collect();
    assert!(uppercase.iter().any(|line| line.contains("EXAMINE")));
    assert!(uppercase.iter().any(|line| line.contains("BODY.PEEK[]")));
    for forbidden in [" SELECT ", " STORE ", " MOVE ", " DELETE ", " EXPUNGE"] {
        assert!(!uppercase.iter().any(|line| line.contains(forbidden)));
    }

    // A second pass is idempotent: same stable id and version.
    let report_again = rinnsal.sync_once(&state).await.expect("second sync");
    assert_eq!(report_again.mailboxes[0].messages, 1);
    let personal_list_again: Value = ts
        .client
        .get(&format!("/v1/sources/{}/items", personal_source.id))
        .await
        .expect("list personal again")
        .json()
        .expect("list JSON");
    assert_eq!(
        personal_list_again["items"], personal_list["items"],
        "unchanged messages keep their version"
    );
}

// TC-9, TC-87: a denied registration exits cleanly and leaves no state file.
#[tokio::test]
async fn tc_09_tc_87_denied_registration_returns_denied_without_state() {
    let ts = TestHausteich::start().await;
    let mut mail = BTreeMap::new();
    mail.insert(
        "INBOX".to_string(),
        MockMailbox::new(vec![MockMessage::new(
            1,
            &[],
            raw_message("Denied", "denied@example.test", "never delivered"),
        )]),
    );
    let imap = MockImapServer::start(mail).await;
    let state_file = ts.dir.path().join("state").join("denied.json");
    let config = config(
        &ts,
        state_file.clone(),
        vec![mailbox("Personal", imap.port(), &["INBOX"])],
    );

    let pending = tokio::spawn(async move {
        let rinnsal = Rinnsal::new(config).expect("rinnsal");
        rinnsal.load_or_register(Duration::from_millis(10)).await
    });
    let registration_id = ts.wait_for_pending_registration().await;
    ts.decide_registration(&registration_id, "deny", &[("Personal", "mail")])
        .await;

    let decision = tokio::time::timeout(Duration::from_secs(5), pending)
        .await
        .expect("registration finishes")
        .expect("task succeeds")
        .expect("denied returns ok");
    assert!(matches!(decision, RegistrationDecision::Denied));
    assert!(!state_file.exists(), "denied registration stores no tokens");

    // The denied registration does not retry or re-register.
    tokio::time::sleep(Duration::from_millis(60)).await;
    let page = ts.client.get("/").await.expect("admin UI loads");
    assert!(!page.text().contains("imap-home"));
}

// TC-9, TC-87: the binary exits with success on denial and does not retry.
#[tokio::test]
async fn tc_09_tc_87_denied_binary_exits_cleanly() {
    let ts = TestHausteich::start().await;
    let mut mail = BTreeMap::new();
    mail.insert(
        "INBOX".to_string(),
        MockMailbox::new(vec![MockMessage::new(
            1,
            &[],
            raw_message(
                "Denied binary",
                "denied-bin@example.test",
                "never delivered",
            ),
        )]),
    );
    let imap = MockImapServer::start(mail).await;
    let state_file = ts.dir.path().join("state").join("binary-denied.json");
    let config = config(
        &ts,
        state_file.clone(),
        vec![mailbox("Personal", imap.port(), &["INBOX"])],
    );
    let config_path = ts.dir.path().join("rinnsal.json");
    std::fs::write(
        &config_path,
        serde_json::to_vec_pretty(&config).expect("config serializes"),
    )
    .expect("write config");

    let child = tokio::process::Command::new(env!("CARGO_BIN_EXE_hausteich-rinnsal-imap"))
        .arg("--config")
        .arg(&config_path)
        .arg("--poll-interval-ms")
        .arg("10")
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .expect("spawn rinnsal binary");
    let registration_id = ts.wait_for_pending_registration().await;
    ts.decide_registration(&registration_id, "deny", &[("Personal", "mail")])
        .await;

    let output =
        wait_for_output_within(child, Duration::from_secs(30), "binary exits after denial").await;
    assert!(
        output.status.success(),
        "denied Rinnsal exits cleanly: status={} stderr={}",
        output.status,
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(!state_file.exists());
}

// TC-9, TC-81: an invalid or revoked source token surfaces a clear error and is
// not echoed in the error message.
#[tokio::test]
async fn tc_09_revoked_source_token_surfaces_clear_error_without_token_leak() {
    let ts = TestHausteich::start().await;
    let mut mail = BTreeMap::new();
    mail.insert(
        "INBOX".to_string(),
        MockMailbox::new(vec![MockMessage::new(
            1,
            &[],
            raw_message("Revoked", "revoked@example.test", "body"),
        )]),
    );
    let imap = MockImapServer::start(mail).await;

    let registration = ts
        .client
        .register(
            "imap-home",
            &[hausteich_client::ProposedSource {
                name: "Personal".to_string(),
                kind: "mail".to_string(),
            }],
        )
        .await
        .expect("register");
    ts.decide_registration(
        &registration.registration_id,
        "approve",
        &[("Personal mailbox", "mail")],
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

    let state_file = ts.dir.path().join("state").join("revoked.json");
    let config = config(
        &ts,
        state_file,
        vec![mailbox("Personal", imap.port(), &["INBOX"])],
    );
    let rinnsal = Rinnsal::new(config).expect("rinnsal");
    let state = hausteich_rinnsal_imap::state::RinnsalState {
        rinnsal_name: "imap-home".to_string(),
        sources: vec![hausteich_rinnsal_imap::state::StoredSource {
            mailbox: "Personal".to_string(),
            id: sources[0].id.clone(),
            name: sources[0].name.clone(),
            kind: sources[0].kind.clone(),
            token: "tok_revoked_synthetic_value".to_string(),
        }],
    };
    let error = rinnsal
        .sync_once(&state)
        .await
        .expect_err("invalid token is rejected");
    let message = error.to_string();
    assert!(message.contains("Personal"), "names the source: {message}");
    assert!(message.contains("401"), "reports HTTP 401: {message}");
    assert!(
        message.contains("revoked") || message.contains("rejected"),
        "explains revocation or rejection: {message}"
    );
    assert!(
        !message.contains("tok_revoked_synthetic_value"),
        "token must not leak in errors: {message}"
    );
}

// TC-9, TC-81: a token revoked after registration is refused by the sync path
// as well: a delivered item's `401` names the source, reports the status and
// says the token was revoked, without ever echoing the token.
#[tokio::test]
async fn tc_09_revoked_source_token_names_the_source_on_the_sync_path() {
    let ts = TestHausteich::start().await;
    let mut mail = BTreeMap::new();
    mail.insert(
        "INBOX".to_string(),
        MockMailbox::new(vec![MockMessage::new(
            1,
            &[],
            raw_message("Revoked", "revoked@example.test", "body"),
        )]),
    );
    let imap = MockImapServer::start(mail).await;

    let registration = ts
        .client
        .register(
            "imap-home",
            &[hausteich_client::ProposedSource {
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
    let sources = match ts
        .client
        .poll_registration(&registration.registration_id, &registration.secret)
        .await
        .expect("poll")
    {
        hausteich_client::RegistrationState::Approved { sources } => sources,
        other => panic!("expected approved, got {other:?}"),
    };

    let state_file = ts.dir.path().join("state").join("sync-revoked.json");
    let config = config(
        &ts,
        state_file,
        vec![mailbox("Personal", imap.port(), &["INBOX"])],
    );
    let rinnsal = Rinnsal::new(config).expect("rinnsal");
    let state = hausteich_rinnsal_imap::state::RinnsalState {
        rinnsal_name: "imap-home".to_string(),
        sources: vec![hausteich_rinnsal_imap::state::StoredSource {
            mailbox: "Personal".to_string(),
            id: sources[0].id.clone(),
            name: sources[0].name.clone(),
            kind: sources[0].kind.clone(),
            token: "tok_sync_revoked_synthetic_value".to_string(),
        }],
    };
    let error = rinnsal
        .sync_once(&state)
        .await
        .expect_err("a revoked token is refused on the sync path");
    let message = error.to_string();
    assert!(message.contains("Personal"), "names the source: {message}");
    assert!(message.contains("401"), "reports HTTP 401: {message}");
    assert!(
        message.contains("revoked") || message.contains("rejected"),
        "explains revocation or rejection: {message}"
    );
    assert!(
        !message.contains("tok_sync_revoked_synthetic_value"),
        "token must not leak in errors: {message}"
    );
}

// TC-9, TC-81: a source whose stored token Hausteich does not know fails the
// sync at the listing, with the source's name and the refusal, rather than
// listing an empty page and reconciling against it. The listing is the first
// call a sync makes, and it carries the stored token, so the refusal arrives
// before any message is read or written.
#[tokio::test]
async fn tc_09_unknown_token_fails_the_sync_at_the_listing() {
    let ts = TestHausteich::start().await;
    let mut mail = BTreeMap::new();
    mail.insert(
        "INBOX".to_string(),
        MockMailbox::new(vec![MockMessage::new(
            1,
            &[],
            raw_message("Unknown", "unknown@example.test", "never delivered"),
        )]),
    );
    let imap = MockImapServer::start(mail).await;

    let registration = ts
        .client
        .register(
            "imap-home",
            &[hausteich_client::ProposedSource {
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
    let sources = match ts
        .client
        .poll_registration(&registration.registration_id, &registration.secret)
        .await
        .expect("poll")
    {
        hausteich_client::RegistrationState::Approved { sources } => sources,
        other => panic!("expected approved, got {other:?}"),
    };

    let state_file = ts.dir.path().join("state").join("unknown-listing.json");
    let config = config(
        &ts,
        state_file,
        vec![mailbox("Personal", imap.port(), &["INBOX"])],
    );
    let rinnsal = Rinnsal::new(config).expect("rinnsal");
    let state = hausteich_rinnsal_imap::state::RinnsalState {
        rinnsal_name: "imap-home".to_string(),
        sources: vec![hausteich_rinnsal_imap::state::StoredSource {
            mailbox: "Personal".to_string(),
            id: sources[0].id.clone(),
            name: sources[0].name.clone(),
            kind: sources[0].kind.clone(),
            token: "tok_unknown_at_listing_synthetic".to_string(),
        }],
    };
    let error = rinnsal
        .sync_once(&state)
        .await
        .expect_err("the listing refuses an unknown token");
    assert!(
        matches!(error, RinnsalError::SourceTokenRejected { status: 401, .. }),
        "the listing's refusal is the source's token refusal: {error:?}"
    );
    let message = error.to_string();
    assert!(message.contains("Personal"), "names the source: {message}");
    assert!(message.contains("401"), "reports HTTP 401: {message}");
    assert!(
        !message.contains("tok_unknown_at_listing_synthetic"),
        "token must not leak in errors: {message}"
    );

    // The listing came first and the sync ended there: no body was fetched
    // from the mailbox, so the 401 is the listing's and not a later delivery's.
    imap.wait_idle().await;
    assert_eq!(
        imap.body_fetch_count(),
        0,
        "the sync stops at the listing, before any message is read: {:?}",
        imap.commands()
    );

    // And nothing was delivered for the source.
    let listed: Value = ts
        .client
        .get(&format!("/v1/sources/{}/items", sources[0].id))
        .await
        .expect("list personal")
        .json()
        .expect("list JSON");
    assert_eq!(
        listed["items"].as_array().expect("items array").len(),
        0,
        "nothing is delivered once the listing is refused"
    );
}

// TC-33: a failed IMAP login reports a clear error without leaking the password.
#[tokio::test]
async fn tc_33_imap_login_failure_is_clear_and_redacts_password() {
    use hausteich_rinnsal_imap::imap::ImapClient;

    let mut mail = BTreeMap::new();
    mail.insert("INBOX".to_string(), MockMailbox::new(Vec::new()));
    let server =
        MockImapServer::start_with_login(mail, "alice@example.test", "right-password").await;
    let client = ImapClient::new(
        "127.0.0.1",
        server.port(),
        false,
        "alice@example.test",
        "wrong-synthetic-password",
    );
    let error = client
        .fetch_all(&["INBOX".to_string()])
        .await
        .expect_err("wrong password fails login");
    let message = error.to_string();
    assert!(message.contains("IMAP login failed"), "{message}");
    assert!(message.contains("alice@example.test"), "{message}");
    assert!(message.contains("invalid credentials"), "{message}");
    assert!(!message.contains("wrong-synthetic-password"), "{message}");
    assert!(!message.contains("right-password"), "{message}");
}

// Waits for a child with piped stdout and stderr. If it has not exited within
// `budget`, it is killed and its captured output goes into the failure message
// after `expectation`.
async fn wait_for_output_within(
    mut child: tokio::process::Child,
    budget: Duration,
    expectation: &str,
) -> std::process::Output {
    fn drain<R>(mut pipe: R) -> tokio::task::JoinHandle<Vec<u8>>
    where
        R: tokio::io::AsyncRead + Unpin + Send + 'static,
    {
        tokio::spawn(async move {
            use tokio::io::AsyncReadExt;
            let mut bytes = Vec::new();
            pipe.read_to_end(&mut bytes).await.expect("read pipe");
            bytes
        })
    }

    let stdout = drain(child.stdout.take().expect("piped stdout"));
    let stderr = drain(child.stderr.take().expect("piped stderr"));
    let exit = tokio::time::timeout(budget, child.wait()).await;
    if exit.is_err() {
        child.kill().await.expect("kill rinnsal binary");
    }
    let stdout = stdout.await.expect("stdout reader");
    let stderr = stderr.await.expect("stderr reader");
    match exit {
        Ok(status) => std::process::Output {
            status: status.expect("wait output"),
            stdout,
            stderr,
        },
        Err(_) => panic!(
            "{expectation} within {budget:?}\nstdout:\n{}\nstderr:\n{}",
            String::from_utf8_lossy(&stdout),
            String::from_utf8_lossy(&stderr)
        ),
    }
}

// TC-4, TC-33, TC-87: the binary registers, waits for approval, syncs once and
// exits with success; it never prints IMAP passwords.
#[tokio::test]
async fn tc_04_tc_33_tc_87_binary_approve_and_sync_once() {
    let ts = TestHausteich::start().await;
    let mut mail = BTreeMap::new();
    mail.insert(
        "INBOX".to_string(),
        MockMailbox::new(vec![MockMessage::new(
            4,
            &["\\Seen"],
            raw_message("Binary sync", "binary-1@example.test", "binary body"),
        )]),
    );
    let imap = MockImapServer::start(mail).await;
    let state_file = ts.dir.path().join("state").join("binary.json");
    let config = config(
        &ts,
        state_file.clone(),
        vec![mailbox("Personal", imap.port(), &["INBOX"])],
    );
    let config_path = ts.dir.path().join("rinnsal.json");
    std::fs::write(
        &config_path,
        serde_json::to_vec_pretty(&config).expect("config serializes"),
    )
    .expect("write config");

    let child = tokio::process::Command::new(env!("CARGO_BIN_EXE_hausteich-rinnsal-imap"))
        .arg("--config")
        .arg(&config_path)
        .arg("--poll-interval-ms")
        .arg("10")
        .arg("--once")
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .expect("spawn rinnsal binary");
    let registration_id = ts.wait_for_pending_registration().await;
    ts.decide_registration(&registration_id, "approve", &[("Personal mailbox", "mail")])
        .await;

    let output =
        wait_for_output_within(child, Duration::from_secs(30), "binary exits after --once").await;
    assert!(
        output.status.success(),
        "binary sync succeeds: status={} stderr={}",
        output.status,
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stdout.contains("Synced 1 message"), "stdout: {stdout}");
    assert!(!stdout.contains("synthetic-password"));
    assert!(!stderr.contains("synthetic-password"));
    assert!(state_file.exists());

    let state = hausteich_rinnsal_imap::state::RinnsalState::load(&state_file)
        .expect("load state")
        .expect("state exists");
    let source = &state.sources[0];
    let list: Value = ts
        .client
        .get(&format!("/v1/sources/{}/items", source.id))
        .await
        .expect("list items")
        .json()
        .expect("list JSON");
    assert_eq!(list["items"].as_array().unwrap().len(), 1);
    let item_id = list["items"][0]["id"].as_str().unwrap();
    let item: Value = ts
        .client
        .get(&format!("/v1/sources/{}/items/{item_id}", source.id))
        .await
        .expect("get item")
        .json()
        .expect("item JSON");
    assert_eq!(item["title"], "Binary sync");
    assert_eq!(item["container"], "INBOX");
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

fn single_mailbox_state(source: StoredSource) -> hausteich_rinnsal_imap::state::RinnsalState {
    hausteich_rinnsal_imap::state::RinnsalState {
        rinnsal_name: "imap-home".to_string(),
        sources: vec![source],
    }
}

// TC-89, TC-104: a second run compares the mailbox with the pond's item list
// and delivers only messages that are new or whose folder changed; a changed
// flag patches `fields.flags` without a new version or a body fetch, while
// unchanged messages are skipped.
#[tokio::test]
async fn tc_89_second_run_delivers_only_changed_messages() {
    let ts = TestHausteich::start().await;
    let mut mail = BTreeMap::new();
    mail.insert(
        "INBOX".to_string(),
        MockMailbox::new(vec![
            MockMessage::new(
                1,
                &["\\Seen"],
                raw_message("First", "first@example.test", "first incremental body"),
            ),
            MockMessage::new(
                2,
                &[],
                raw_message("Second", "second@example.test", "second unchanged body"),
            ),
        ]),
    );
    let imap = MockImapServer::start(mail).await;
    let source = approved_source(&ts, "Personal").await;
    let state = single_mailbox_state(source.clone());
    let config = config(
        &ts,
        ts.dir.path().join("state.json"),
        vec![mailbox("Personal", imap.port(), &["INBOX"])],
    );
    let rinnsal = Rinnsal::new(config).expect("rinnsal");

    let first = rinnsal.sync_once(&state).await.expect("initial sync");
    assert_eq!(first.mailboxes[0].messages, 2);
    assert_eq!(first.mailboxes[0].delivered, 2);
    assert_eq!(first.mailboxes[0].deleted, 0);
    assert_eq!(first.mailboxes[0].unchanged, 0);
    let before: Value = ts
        .client
        .get(&format!("/v1/sources/{}/items", source.id))
        .await
        .expect("list")
        .json()
        .expect("list JSON");
    let before_items = before["items"].as_array().expect("items").clone();
    assert_eq!(before_items.len(), 2);

    let second = rinnsal.sync_once(&state).await.expect("second sync");
    assert_eq!(second.mailboxes[0].messages, 2);
    assert_eq!(second.mailboxes[0].delivered, 0, "no unchanged delivery");
    assert_eq!(second.mailboxes[0].deleted, 0);
    assert_eq!(second.mailboxes[0].unchanged, 2);
    let after: Value = ts
        .client
        .get(&format!("/v1/sources/{}/items", source.id))
        .await
        .expect("list")
        .json()
        .expect("list JSON");
    assert_eq!(after["items"], before["items"], "versions stay unchanged");

    // Change only one message's flags. The next run patches that item's
    // `fields.flags` in place: nothing is delivered and no version changes.
    imap.set_messages(
        "INBOX",
        vec![
            MockMessage::new(
                1,
                &["\\Seen", "\\Flagged"],
                raw_message("First", "first@example.test", "first incremental body"),
            ),
            MockMessage::new(
                2,
                &[],
                raw_message("Second", "second@example.test", "second unchanged body"),
            ),
        ],
    );
    let third = rinnsal.sync_once(&state).await.expect("third sync");
    assert_eq!(third.mailboxes[0].delivered, 0, "a flag change is a patch");
    assert_eq!(third.mailboxes[0].patched, 1);
    assert_eq!(third.mailboxes[0].deleted, 0);
    assert_eq!(third.mailboxes[0].unchanged, 1);
    let changed: Value = ts
        .client
        .get(&format!("/v1/sources/{}/items", source.id))
        .await
        .expect("list")
        .json()
        .expect("list JSON");
    let changed_items = changed["items"].as_array().expect("items");
    assert_eq!(changed_items.len(), 2);
    let changed_versions = changed_items
        .iter()
        .filter(|item| {
            let id = item["id"].as_str().expect("id");
            let old = before_items
                .iter()
                .find(|old| old["id"].as_str() == Some(id))
                .expect("old item");
            item["version"] != old["version"]
        })
        .count();
    assert_eq!(changed_versions, 0, "a flag change keeps every version");
    let flagged = changed_items
        .iter()
        .find(|item| item["fields"]["flags"] == json!(["\\Seen", "\\Flagged"]))
        .expect("the flagged item carries its new flags");
    let unflagged = changed_items
        .iter()
        .find(|item| item["fields"]["flags"] == json!([]))
        .expect("the other item keeps its empty flags");
    assert_ne!(flagged["id"], unflagged["id"]);
}

// TC-89, TC-90, TC-92: a message that changes folder is a full delivery with
// the same external id, so its new text becomes searchable and its old text
// disappears after the next run. The mail version is the folder, so a folder
// move is the change that replaces the stored text.
#[tokio::test]
async fn tc_89_tc_90_tc_92_changed_message_replaces_text_and_search_finds_only_new_text() {
    let ts = TestHausteich::start().await;
    let mut mail = BTreeMap::new();
    mail.insert(
        "INBOX".to_string(),
        MockMailbox::new(vec![MockMessage::new(
            10,
            &["\\Seen"],
            raw_message(
                "Changing subject",
                "change-1@example.test",
                "obsoletealpha old body",
            ),
        )]),
    );
    mail.insert("Archive".to_string(), MockMailbox::new(Vec::new()));
    let imap = MockImapServer::start(mail).await;
    let source = approved_source(&ts, "Personal").await;
    let state = single_mailbox_state(source.clone());
    let config = config(
        &ts,
        ts.dir.path().join("state.json"),
        vec![mailbox("Personal", imap.port(), &["INBOX", "Archive"])],
    );
    let rinnsal = Rinnsal::new(config).expect("rinnsal");

    let first = rinnsal.sync_once(&state).await.expect("initial sync");
    assert_eq!(first.mailboxes[0].delivered, 1);
    let before: Value = ts
        .client
        .get(&format!("/v1/sources/{}/items", source.id))
        .await
        .expect("list")
        .json()
        .expect("list JSON");
    let before_item = &before["items"][0];
    let item_id = before_item["id"].as_str().expect("id").to_string();
    let old_version = before_item["version"]
        .as_str()
        .expect("version")
        .to_string();

    let old_search: Value = ts
        .client
        .post_json(
            "/v1/search",
            &json!({"query": "obsoletealpha", "limit": 10}),
        )
        .await
        .expect("search")
        .json()
        .expect("search JSON");
    assert_eq!(old_search["hits"].as_array().unwrap().len(), 1);

    // The message moves to Archive and arrives with a new body. The folder
    // change is the new version, so the whole item is delivered again.
    imap.set_messages("INBOX", Vec::new());
    imap.set_messages(
        "Archive",
        vec![MockMessage::new(
            10,
            &["\\Seen", "\\Answered"],
            raw_message(
                "Changing subject",
                "change-1@example.test",
                "replacementbeta new body",
            ),
        )],
    );
    let second = rinnsal.sync_once(&state).await.expect("update sync");
    assert_eq!(second.mailboxes[0].messages, 1);
    assert_eq!(second.mailboxes[0].delivered, 1);
    assert_eq!(second.mailboxes[0].deleted, 0);
    assert_eq!(second.mailboxes[0].unchanged, 0);

    let after: Value = ts
        .client
        .get(&format!("/v1/sources/{}/items", source.id))
        .await
        .expect("list")
        .json()
        .expect("list JSON");
    assert_eq!(after["items"].as_array().unwrap().len(), 1);
    assert_eq!(after["items"][0]["id"], item_id);
    assert_ne!(after["items"][0]["version"], old_version);

    let item: Value = ts
        .client
        .get(&format!("/v1/sources/{}/items/{item_id}", source.id))
        .await
        .expect("get")
        .json()
        .expect("item JSON");
    assert_eq!(item["text"], "replacementbeta new body\r\n");
    assert_eq!(
        item["fields"]["flags"],
        json!(["\\Seen", "\\Answered"]),
        "a full delivery carries the flags at that moment"
    );
    assert_eq!(item["tags"], json!([]), "the flags are not tags");

    let old_hits: Value = ts
        .client
        .post_json(
            "/v1/search",
            &json!({"query": "obsoletealpha", "limit": 10}),
        )
        .await
        .expect("search")
        .json()
        .expect("search JSON");
    for hit in old_hits["hits"].as_array().unwrap() {
        for passage in hit["passages"].as_array().unwrap() {
            let text = passage["text"].as_str().unwrap();
            assert!(
                !text.contains("obsoletealpha"),
                "old text disappears from search: {old_hits}"
            );
        }
    }
    let new_hits: Value = ts
        .client
        .post_json(
            "/v1/search",
            &json!({"query": "replacementbeta", "limit": 10}),
        )
        .await
        .expect("search")
        .json()
        .expect("search JSON");
    let new_hits = new_hits["hits"].as_array().unwrap();
    let hit = new_hits
        .iter()
        .find(|hit| hit["id"] == item_id)
        .expect("replaced item is searchable");
    assert!(hit["passages"]
        .as_array()
        .unwrap()
        .iter()
        .any(|passage| passage["text"]
            .as_str()
            .unwrap()
            .contains("replacementbeta")));

    let third = rinnsal.sync_once(&state).await.expect("noop sync");
    assert_eq!(third.mailboxes[0].delivered, 0);
    assert_eq!(third.mailboxes[0].unchanged, 1);
}

// TC-34, TC-90: a message moved between folders keeps its stable external id,
// updates its container and version, and is not deleted and re-created. The
// full sync reconciles across all configured folders.
#[tokio::test]
async fn tc_34_tc_90_moved_message_keeps_id_and_updates_container_and_version() {
    let ts = TestHausteich::start().await;
    let raw = raw_message(
        "Moved message",
        "move-1@example.test",
        "movedbody unique text",
    );
    let mut mail = BTreeMap::new();
    mail.insert(
        "INBOX".to_string(),
        MockMailbox::new(vec![MockMessage::new(5, &["\\Seen"], raw.clone())]),
    );
    mail.insert("Archive".to_string(), MockMailbox::new(Vec::new()));
    let imap = MockImapServer::start(mail).await;
    let source = approved_source(&ts, "Personal").await;
    let state = single_mailbox_state(source.clone());
    let config = config(
        &ts,
        ts.dir.path().join("state.json"),
        vec![mailbox("Personal", imap.port(), &["INBOX", "Archive"])],
    );
    let rinnsal = Rinnsal::new(config).expect("rinnsal");

    let first = rinnsal.sync_once(&state).await.expect("initial sync");
    assert_eq!(first.mailboxes[0].messages, 1);
    assert_eq!(first.mailboxes[0].delivered, 1);
    let before: Value = ts
        .client
        .get(&format!("/v1/sources/{}/items", source.id))
        .await
        .expect("list")
        .json()
        .expect("list JSON");
    let item_id = before["items"][0]["id"].as_str().expect("id").to_string();
    let old_version = before["items"][0]["version"]
        .as_str()
        .expect("version")
        .to_string();
    let old_item: Value = ts
        .client
        .get(&format!("/v1/sources/{}/items/{item_id}", source.id))
        .await
        .expect("get")
        .json()
        .expect("item JSON");
    assert_eq!(old_item["container"], "INBOX");

    // Move: remove from INBOX and insert into Archive with a new UID.
    imap.set_messages("INBOX", Vec::new());
    imap.set_messages("Archive", vec![MockMessage::new(77, &["\\Seen"], raw)]);
    let second = rinnsal.sync_once(&state).await.expect("move sync");
    assert_eq!(second.mailboxes[0].messages, 1);
    assert_eq!(second.mailboxes[0].delivered, 1);
    assert_eq!(second.mailboxes[0].deleted, 0, "move is not delete+create");
    assert_eq!(second.mailboxes[0].unchanged, 0);

    let after: Value = ts
        .client
        .get(&format!("/v1/sources/{}/items", source.id))
        .await
        .expect("list")
        .json()
        .expect("list JSON");
    assert_eq!(after["items"].as_array().unwrap().len(), 1);
    assert_eq!(after["items"][0]["id"], item_id);
    assert_ne!(after["items"][0]["version"], old_version);

    let moved: Value = ts
        .client
        .get(&format!("/v1/sources/{}/items/{item_id}", source.id))
        .await
        .expect("get")
        .json()
        .expect("item JSON");
    assert_eq!(moved["container"], "Archive");
    assert_eq!(moved["version"], after["items"][0]["version"]);

    let hits: Value = ts
        .client
        .post_json("/v1/search", &json!({"query": "movedbody", "limit": 10}))
        .await
        .expect("search")
        .json()
        .expect("search JSON");
    let hits = hits["hits"].as_array().unwrap();
    assert_eq!(hits.len(), 1);
    assert_eq!(hits[0]["id"], item_id);
    assert_eq!(hits[0]["container"], "Archive");

    let third = rinnsal.sync_once(&state).await.expect("noop sync");
    assert_eq!(third.mailboxes[0].delivered, 0);
    assert_eq!(third.mailboxes[0].unchanged, 1);
}

// TC-90: a message that disappeared from the mailbox is removed from the pond
// after the next run, while remaining messages stay.
#[tokio::test]
async fn tc_90_deleted_message_is_removed_from_pond_after_next_run() {
    let ts = TestHausteich::start().await;
    let keep = MockMessage::new(
        20,
        &["\\Seen"],
        raw_message("Kept", "keep-1@example.test", "keeptoken stays here"),
    );
    let gone = MockMessage::new(
        21,
        &[],
        raw_message("Gone", "gone-1@example.test", "gonetoken vanishes here"),
    );
    let mut mail = BTreeMap::new();
    mail.insert(
        "INBOX".to_string(),
        MockMailbox::new(vec![keep.clone(), gone]),
    );
    let imap = MockImapServer::start(mail).await;
    let source = approved_source(&ts, "Personal").await;
    let state = single_mailbox_state(source.clone());
    let config = config(
        &ts,
        ts.dir.path().join("state.json"),
        vec![mailbox("Personal", imap.port(), &["INBOX"])],
    );
    let rinnsal = Rinnsal::new(config).expect("rinnsal");

    let first = rinnsal.sync_once(&state).await.expect("initial sync");
    assert_eq!(first.mailboxes[0].messages, 2);
    assert_eq!(first.mailboxes[0].delivered, 2);

    let gone_hits: Value = ts
        .client
        .post_json("/v1/search", &json!({"query": "gonetoken", "limit": 10}))
        .await
        .expect("search")
        .json()
        .expect("search JSON");
    let gone_id = gone_hits["hits"][0]["id"].as_str().expect("id").to_string();
    let keep_hits: Value = ts
        .client
        .post_json("/v1/search", &json!({"query": "keeptoken", "limit": 10}))
        .await
        .expect("search")
        .json()
        .expect("search JSON");
    let keep_id = keep_hits["hits"][0]["id"].as_str().expect("id").to_string();

    imap.set_messages("INBOX", vec![keep]);
    let second = rinnsal.sync_once(&state).await.expect("delete sync");
    assert_eq!(second.mailboxes[0].messages, 1);
    assert_eq!(second.mailboxes[0].delivered, 0);
    assert_eq!(second.mailboxes[0].deleted, 1);
    assert_eq!(second.mailboxes[0].unchanged, 1);

    let list: Value = ts
        .client
        .get(&format!("/v1/sources/{}/items", source.id))
        .await
        .expect("list")
        .json()
        .expect("list JSON");
    let entries = list["items"].as_array().unwrap();
    assert_eq!(entries.len(), 1);
    assert_eq!(entries[0]["id"], keep_id);

    let gone_item = ts
        .client
        .get(&format!("/v1/sources/{}/items/{gone_id}", source.id))
        .await
        .expect("get deleted");
    assert_eq!(gone_item.status, 404);
    let kept_item = ts
        .client
        .get(&format!("/v1/sources/{}/items/{keep_id}", source.id))
        .await
        .expect("get kept");
    assert_eq!(kept_item.status, 200);

    let gone_search: Value = ts
        .client
        .post_json("/v1/search", &json!({"query": "gonetoken", "limit": 10}))
        .await
        .expect("search")
        .json()
        .expect("search JSON");
    for hit in gone_search["hits"].as_array().unwrap() {
        for passage in hit["passages"].as_array().unwrap() {
            let text = passage["text"].as_str().unwrap();
            assert!(
                !text.contains("gonetoken"),
                "deleted text is no longer searchable: {gone_search}"
            );
        }
    }
    let keep_search: Value = ts
        .client
        .post_json("/v1/search", &json!({"query": "keeptoken", "limit": 10}))
        .await
        .expect("search")
        .json()
        .expect("search JSON");
    assert!(keep_search["hits"]
        .as_array()
        .unwrap()
        .iter()
        .any(|hit| hit["id"] == keep_id
            && hit["passages"]
                .as_array()
                .unwrap()
                .iter()
                .any(|passage| passage["text"].as_str().unwrap().contains("keeptoken"))));

    let third = rinnsal.sync_once(&state).await.expect("noop sync");
    assert_eq!(third.mailboxes[0].deleted, 0);
    assert_eq!(third.mailboxes[0].delivered, 0);

    imap.set_messages("INBOX", Vec::new());
    let fourth = rinnsal.sync_once(&state).await.expect("delete all sync");
    assert_eq!(fourth.mailboxes[0].messages, 0);
    assert_eq!(fourth.mailboxes[0].deleted, 1);
    let empty: Value = ts
        .client
        .get(&format!("/v1/sources/{}/items", source.id))
        .await
        .expect("list")
        .json()
        .expect("list JSON");
    assert!(empty["items"].as_array().unwrap().is_empty());
}

// TC-24: the pinned client pages through the item list with after/limit to
// completion in id order, so incremental sync sees every stored item.
#[tokio::test]
async fn tc_24_client_pages_item_list_to_completion_in_id_order() {
    let ts = TestHausteich::start().await;
    let source = approved_source(&ts, "Personal").await;
    for index in 0..101 {
        let id = format!("item-{index:03}");
        let payload = hausteich_client::ItemPayload {
            version: "v1".to_string(),
            format: "text/plain".to_string(),
            text: format!("body {index}"),
            ..Default::default()
        };
        let response = ts
            .client
            .put_item(&source.id, &id, &source.token, &payload)
            .await
            .expect("put item");
        assert_eq!(response.status, 201, "body: {}", response.text());
    }

    let page_one = ts
        .client
        .list_items(&source.id, None, 2)
        .await
        .expect("first page");
    let page_one_ids: Vec<&str> = page_one.iter().map(|item| item.id.as_str()).collect();
    assert_eq!(page_one_ids, vec!["item-000", "item-001"]);

    let page_two = ts
        .client
        .list_items(&source.id, Some("item-001"), 2)
        .await
        .expect("second page");
    let page_two_ids: Vec<&str> = page_two.iter().map(|item| item.id.as_str()).collect();
    assert_eq!(page_two_ids, vec!["item-002", "item-003"]);

    let all = ts
        .client
        .list_all_items(&source.id)
        .await
        .expect("all items across pages");
    assert_eq!(all.len(), 101);
    for (index, item) in all.iter().enumerate() {
        assert_eq!(item.id, format!("item-{index:03}"));
        assert_eq!(item.version, "v1");
    }
}
