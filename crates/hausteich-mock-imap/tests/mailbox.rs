//! The shared mailbox mock, spoken to as a read-only IMAP client.
//!
//! Expected responses are the literals the mock is specified to produce, not
//! values recomputed from its tables.

use std::collections::BTreeMap;
use std::time::Duration;

use hausteich_mock_imap::{MockImapServer, MockMailbox, MockMessage};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::TcpStream;

const HELD: &[u8] = b"\
From: Alice <alice@example.test>\r\n\
To: bob@example.test\r\n\
Subject: Held\r\n\
Message-ID: <held@example.test>\r\n\
\r\n\
held body\r\n";

async fn connect(port: u16) -> BufReader<TcpStream> {
    let stream = TcpStream::connect(("127.0.0.1", port))
        .await
        .expect("connect");
    let mut reader = BufReader::new(stream);
    let greeting = read_line(&mut reader).await;
    assert_eq!(greeting, "* OK [CAPABILITY IMAP4rev1] mock ready");
    reader
}

async fn read_line(reader: &mut BufReader<TcpStream>) -> String {
    let mut line = String::new();
    let read = reader.read_line(&mut line).await.expect("read");
    assert!(read > 0, "connection closed");
    line.trim_end_matches(['\r', '\n']).to_string()
}

async fn command(reader: &mut BufReader<TcpStream>, line: &str) -> Vec<String> {
    write_line(reader, line).await;
    let tag = line.split_once(' ').expect("tagged command").0;
    let mut lines = Vec::new();
    loop {
        let response = read_line(reader).await;
        let done = response.starts_with(tag);
        lines.push(response);
        if done {
            break;
        }
    }
    lines
}

async fn write_line(reader: &mut BufReader<TcpStream>, line: &str) {
    let mut bytes = Vec::with_capacity(line.len() + 2);
    bytes.extend_from_slice(line.as_bytes());
    bytes.extend_from_slice(b"\r\n");
    reader.get_mut().write_all(&bytes).await.expect("write");
}

async fn login_and_select(reader: &mut BufReader<TcpStream>) {
    let login = command(
        reader,
        "A1 LOGIN \"alice@example.test\" \"synthetic-password\"",
    )
    .await;
    assert_eq!(login, vec!["A1 OK LOGIN completed"]);
    let examine = command(reader, "A2 EXAMINE \"INBOX\"").await;
    assert!(
        examine
            .iter()
            .any(|line| line == "* OK [UIDVALIDITY 1] UIDVALIDITY for \"INBOX\""),
        "a new folder reports UIDVALIDITY 1: {examine:?}"
    );
}

async fn wait_until(timeout: Duration, mut condition: impl FnMut() -> bool) {
    let deadline = tokio::time::Instant::now() + timeout;
    while !condition() {
        assert!(
            tokio::time::Instant::now() < deadline,
            "timed out after {timeout:?}"
        );
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
}

fn one_message() -> BTreeMap<String, MockMailbox> {
    let mut mailboxes = BTreeMap::new();
    mailboxes.insert(
        "INBOX".to_string(),
        MockMailbox::new(vec![MockMessage::new(1, &["\\Seen"], HELD.to_vec())]),
    );
    mailboxes
}

#[tokio::test]
async fn a_held_body_fetch_waits_until_released_and_reports_how_many_are_waiting() {
    let server = MockImapServer::start(one_message()).await;
    let mut first = connect(server.port()).await;
    let mut second = connect(server.port()).await;
    login_and_select(&mut first).await;
    login_and_select(&mut second).await;

    server.hold_body_fetches();
    write_line(&mut first, "A3 UID FETCH 1 (UID FLAGS BODY.PEEK[])").await;
    write_line(&mut second, "B3 UID FETCH 1 (UID FLAGS BODY.PEEK[])").await;
    wait_until(Duration::from_secs(2), || {
        server.body_fetches_waiting() == 2
    })
    .await;

    let early_first = tokio::time::timeout(Duration::from_millis(50), read_line(&mut first)).await;
    let early_second =
        tokio::time::timeout(Duration::from_millis(50), read_line(&mut second)).await;
    assert!(
        early_first.is_err(),
        "the first body arrived while the fetch was held: {early_first:?}"
    );
    assert!(
        early_second.is_err(),
        "the second body arrived while the fetch was held: {early_second:?}"
    );

    server.release_body_fetches();
    let first_body = read_body(&mut first, "A3").await;
    let second_body = read_body(&mut second, "B3").await;
    assert_eq!(first_body, HELD);
    assert_eq!(second_body, HELD);
    assert_eq!(server.body_fetches_waiting(), 0);
    assert_eq!(server.body_fetch_count(), 2);
}

async fn read_body(reader: &mut BufReader<TcpStream>, tag: &str) -> Vec<u8> {
    let header = read_line(reader).await;
    assert!(
        header.starts_with("* 1 FETCH (UID 1 FLAGS (\\Seen) BODY[] {"),
        "{header}"
    );
    let size: usize = header
        .rsplit_once('{')
        .expect("literal size")
        .1
        .trim_end_matches('}')
        .parse()
        .expect("literal size is a number");
    let mut body = vec![0; size];
    reader.read_exact(&mut body).await.expect("body bytes");
    assert_eq!(read_line(reader).await, ")");
    assert_eq!(read_line(reader).await, format!("{tag} OK FETCH completed"));
    body
}

#[tokio::test]
async fn examine_reports_the_uidvalidity_set_for_the_folder() {
    let server = MockImapServer::start(one_message()).await;
    let mut reader = connect(server.port()).await;
    login_and_select(&mut reader).await;

    server.set_uidvalidity("INBOX", 42);
    let examine = command(&mut reader, "A3 EXAMINE \"INBOX\"").await;
    assert!(
        examine
            .iter()
            .any(|line| line == "* OK [UIDVALIDITY 42] UIDVALIDITY for \"INBOX\""),
        "EXAMINE reports the UIDVALIDITY the test set: {examine:?}"
    );
    assert!(
        !examine.iter().any(|line| line.contains("UIDVALIDITY 1")),
        "the previous UIDVALIDITY is gone: {examine:?}"
    );
}

#[tokio::test]
async fn open_connections_are_counted_and_idle_waits_for_the_last_one() {
    let server = MockImapServer::start(BTreeMap::new()).await;
    assert_eq!(server.connection_count(), 0);

    let first = connect(server.port()).await;
    assert_eq!(server.connection_count(), 1);
    let second = connect(server.port()).await;
    assert_eq!(server.connection_count(), 2);

    let two_open = tokio::time::timeout(Duration::from_millis(40), server.wait_idle()).await;
    assert!(
        two_open.is_err(),
        "idle returned while two connections were open"
    );

    drop(first);
    wait_until(Duration::from_secs(2), || server.connection_count() == 1).await;
    let one_open = tokio::time::timeout(Duration::from_millis(40), server.wait_idle()).await;
    assert!(
        one_open.is_err(),
        "idle returned while one connection was open"
    );

    drop(second);
    tokio::time::timeout(Duration::from_secs(2), server.wait_idle())
        .await
        .expect("idle once every connection has closed");
    assert_eq!(server.connection_count(), 0);
}
