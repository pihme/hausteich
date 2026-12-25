mod common;

use std::collections::BTreeMap;

use common::{MockImapServer, MockMailbox, MockMessage};
use hausteich_rinnsal_imap::imap::ImapClient;

fn raw_message(subject: &str, message_id: &str, body: &str) -> Vec<u8> {
    format!(
        "From: Alice <alice@example.test>\r\n\
         To: bob@example.test\r\n\
         Date: Sat, 14 Mar 2026 10:26:53 +0000\r\n\
         Subject: {subject}\r\n\
         Message-ID: <{message_id}>\r\n\
         Content-Type: text/plain; charset=utf-8\r\n\
         \r\n\
         {body}\r\n"
    )
    .into_bytes()
}

// TC-33, TC-81, TC-35: the IMAP client opens configured folders read-only with
// EXAMINE, fetches bodies with BODY.PEEK[] and never issues mutating commands.
#[tokio::test]
async fn tc_33_tc_81_fetch_all_uses_only_read_only_commands() {
    let mut mailboxes = BTreeMap::new();
    mailboxes.insert(
        "INBOX".to_string(),
        MockMailbox::new(vec![
            MockMessage::new(
                7,
                &["\\Seen"],
                raw_message("First", "one@example.test", "hello one"),
            ),
            MockMessage::new(
                9,
                &[],
                raw_message("Second", "two@example.test", "hello two"),
            ),
        ]),
    );
    mailboxes.insert(
        "Archive".to_string(),
        MockMailbox::new(vec![MockMessage::new(
            22,
            &["\\Seen", "\\Answered"],
            raw_message("Archived", "three@example.test", "archived body"),
        )]),
    );
    mailboxes.insert(
        "Unlisted".to_string(),
        MockMailbox::new(vec![MockMessage::new(
            99,
            &[],
            raw_message("Hidden", "hidden@example.test", "not configured"),
        )]),
    );
    let server = MockImapServer::start(mailboxes).await;
    let client = ImapClient::new(
        "127.0.0.1",
        server.port(),
        false,
        "alice@example.test",
        "synthetic-password",
    );

    let fetched = client
        .fetch_all(&["INBOX".to_string(), "Archive".to_string()])
        .await
        .expect("fetch succeeds");
    assert_eq!(fetched.len(), 3);
    assert_eq!(fetched[0].folder, "INBOX");
    assert_eq!(fetched[0].flags, vec!["\\Seen"]);
    assert_eq!(
        fetched[0].raw,
        raw_message("First", "one@example.test", "hello one")
    );
    assert_eq!(fetched[1].folder, "INBOX");
    assert_eq!(fetched[2].folder, "Archive");
    assert_eq!(fetched[2].flags, vec!["\\Seen", "\\Answered"]);
    assert_eq!(
        fetched[2].raw,
        raw_message("Archived", "three@example.test", "archived body")
    );

    let commands = server.commands();
    let uppercase: Vec<String> = commands
        .iter()
        .map(|line| line.to_ascii_uppercase())
        .collect();
    assert!(uppercase
        .iter()
        .any(|line| line.contains(" EXAMINE \"INBOX\"")));
    assert!(uppercase
        .iter()
        .any(|line| line.contains(" EXAMINE \"ARCHIVE\"")));
    assert!(uppercase.iter().any(|line| line.contains("UID SEARCH ALL")));
    assert!(uppercase
        .iter()
        .any(|line| line.contains("UID FETCH 7 (UID FLAGS BODY.PEEK[])")));
    assert!(uppercase.iter().any(|line| line.contains(" LOGOUT")));

    for forbidden in [
        " SELECT ", " SELECT", " STORE ", " COPY ", " MOVE ", " DELETE ", " EXPUNGE", " APPEND ",
    ] {
        assert!(
            !uppercase.iter().any(|line| line.contains(forbidden)),
            "read-only IMAP client must not issue {forbidden:?}: {commands:?}"
        );
    }
    assert!(
        !uppercase.iter().any(|line| line.contains("UNLISTED")),
        "unconfigured folder is not selected"
    );
}

// TC-33: with no configured folder list the session enumerates selectable
// mailboxes with LIST and skips \Noselect entries.
#[tokio::test]
async fn tc_33_empty_folder_list_discovers_selectable_mailboxes() {
    let mut mailboxes = BTreeMap::new();
    mailboxes.insert(
        "INBOX".to_string(),
        MockMailbox::new(vec![MockMessage::new(
            1,
            &[],
            raw_message("Inbox", "inbox@example.test", "inbox body"),
        )]),
    );
    mailboxes.insert("[Gmail]".to_string(), MockMailbox::noselect());
    mailboxes.insert(
        "Sent".to_string(),
        MockMailbox::new(vec![MockMessage::new(
            2,
            &["\\Seen"],
            raw_message("Sent", "sent@example.test", "sent body"),
        )]),
    );
    let server = MockImapServer::start(mailboxes).await;
    let client = ImapClient::new(
        "127.0.0.1",
        server.port(),
        false,
        "alice@example.test",
        "synthetic-password",
    );

    let fetched = client.fetch_all(&[]).await.expect("discovery fetch");
    let folders: Vec<&str> = fetched
        .iter()
        .map(|message| message.folder.as_str())
        .collect();
    assert_eq!(folders, vec!["INBOX", "Sent"]);
    assert!(server
        .commands()
        .iter()
        .any(|line| line.to_ascii_uppercase().contains(" LIST ")));
    assert!(!server
        .commands()
        .iter()
        .any(|line| line.contains("[Gmail]")));
}
