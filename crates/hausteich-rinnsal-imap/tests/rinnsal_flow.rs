mod common;

use std::collections::BTreeMap;
use std::time::Duration;

use common::{MockImapServer, MockMailbox, MockMessage, TestHausteich};
use hausteich_rinnsal_imap::config::{MailboxConfig, RinnsalConfig};
use hausteich_rinnsal_imap::rinnsal::{RegistrationDecision, Rinnsal};
use serde_json::Value;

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
    assert_eq!(item["tags"], serde_json::json!(["\\Seen"]));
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

    let output = tokio::time::timeout(Duration::from_secs(10), child.wait_with_output())
        .await
        .expect("binary exits after denial")
        .expect("wait output");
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

    let output = tokio::time::timeout(Duration::from_secs(10), child.wait_with_output())
        .await
        .expect("binary exits after --once")
        .expect("wait output");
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
