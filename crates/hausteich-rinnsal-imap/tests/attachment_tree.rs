mod common;

use std::collections::BTreeMap;
use std::io::Write;

use common::{MockImapServer, MockMailbox, MockMessage, TestHausteich};
use hausteich_client::ItemSummary;
use hausteich_rinnsal_imap::attachment::attachment_id;
use hausteich_rinnsal_imap::config::{MailboxConfig, RinnsalConfig};
use hausteich_rinnsal_imap::conversion::{
    ConversionFuture, ConversionKind, ConversionRequest, ConvertedPart, Converter, NotConfigured,
};
use hausteich_rinnsal_imap::rinnsal::Rinnsal;
use hausteich_rinnsal_imap::state::{RinnsalState, StoredSource};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};

fn hex(bytes: &[u8]) -> String {
    let mut output = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        use std::fmt::Write as _;
        let _ = write!(&mut output, "{byte:02x}");
    }
    output
}

fn sha256_hex(bytes: &[u8]) -> String {
    hex(&Sha256::digest(bytes))
}

/// One message the synthetic mailbox holds, built from its MIME parts.
struct Mail<'a> {
    subject: &'a str,
    message_id: &'a str,
    from: &'a str,
    date: &'a str,
    content_type: &'a str,
    body: &'a str,
}

impl Default for Mail<'_> {
    fn default() -> Self {
        Self {
            subject: "Report",
            message_id: "report@example.test",
            from: "Alice <alice@example.test>",
            date: "Sat, 14 Mar 2026 10:26:53 +0100",
            content_type: "text/plain; charset=utf-8",
            body: "See the attachments.\r\n",
        }
    }
}

impl Mail<'_> {
    fn raw(&self) -> Vec<u8> {
        format!(
            "From: {from}\r\n\
             To: bob@example.test\r\n\
             Date: {date}\r\n\
             Subject: {subject}\r\n\
             Message-ID: <{id}>\r\n\
             MIME-Version: 1.0\r\n\
             Content-Type: {content_type}\r\n\
             \r\n\
             {body}",
            from = self.from,
            date = self.date,
            subject = self.subject,
            id = self.message_id,
            content_type = self.content_type,
            body = self.body,
        )
        .into_bytes()
    }
}

fn mailbox(name: &str, port: u16) -> MailboxConfig {
    MailboxConfig {
        name: name.to_string(),
        host: "127.0.0.1".to_string(),
        port,
        tls: false,
        username: "alice@example.test".to_string(),
        password: "synthetic-password".to_string(),
        folders: vec!["INBOX".to_string(), "Archive".to_string()],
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

/// One running IMAP Rinnsal against a synthetic mailbox holding one message,
/// with the real Hausteich server behind it.
struct Harness {
    ts: TestHausteich,
    imap: MockImapServer,
    rinnsal: Rinnsal,
    source: StoredSource,
    state: RinnsalState,
    message_id: String,
    raw: Vec<u8>,
}

async fn harness(raw: Vec<u8>, message_id: &str) -> Harness {
    harness_with_converter(raw, message_id, None).await
}

async fn harness_with_converter(
    raw: Vec<u8>,
    message_id: &str,
    converter: Option<std::sync::Arc<dyn Converter>>,
) -> Harness {
    let ts = TestHausteich::start().await;
    let mut mail = BTreeMap::new();
    mail.insert(
        "INBOX".to_string(),
        MockMailbox::new(vec![MockMessage::new(1, &["\\Seen"], raw.clone())]),
    );
    mail.insert("Archive".to_string(), MockMailbox::new(Vec::new()));
    let imap = MockImapServer::start(mail).await;
    let source = approved_source(&ts, "Personal").await;
    let state = state_for(source.clone());
    let converter = converter.unwrap_or_else(|| std::sync::Arc::new(NotConfigured));
    let rinnsal = Rinnsal::with_converter(
        config(
            &ts,
            ts.dir.path().join("state.json"),
            vec![mailbox("Personal", imap.port())],
        ),
        converter,
    )
    .expect("rinnsal");
    let message_id = format!(
        "msg-{}",
        hex(&Sha256::digest(
            message_id.trim_matches(['<', '>']).as_bytes()
        ))
    );
    Harness {
        ts,
        imap,
        rinnsal,
        source,
        state,
        message_id,
        raw,
    }
}

impl Harness {
    async fn sync(&self) -> hausteich_rinnsal_imap::rinnsal::MailboxSyncReport {
        let report = self.rinnsal.sync_once(&self.state).await.expect("sync");
        self.imap.wait_idle().await;
        report.mailboxes[0].clone()
    }

    async fn summaries(&self) -> Vec<ItemSummary> {
        self.ts
            .client
            .list_all_items(&self.source.id)
            .await
            .expect("list items")
    }

    async fn item(&self, id: &str) -> Value {
        self.ts
            .client
            .get(&format!("/v1/sources/{}/items/{id}", self.source.id))
            .await
            .expect("get item")
            .json()
            .expect("item JSON")
    }

    async fn message(&self) -> Value {
        self.item(&self.message_id).await
    }

    /// The raw bytes of the one message the mailbox holds.
    fn raw(&self) -> Vec<u8> {
        self.raw.clone()
    }

    /// Fetches one original. A `503` while the fetch long-poll reconnects is
    /// the documented "original unavailable" answer, so the request is retried
    /// for a bounded time before the test fails.
    async fn original(&self, item_id: &str) -> hausteich_client::ClientResponse {
        let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(5);
        loop {
            let response = self
                .ts
                .client
                .get_original(&self.source.id, item_id)
                .await
                .expect("original request completes");
            if response.status != 503 || tokio::time::Instant::now() >= deadline {
                return response;
            }
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
    }

    /// Every item of the source, by external id.
    async fn items(&self) -> BTreeMap<String, Value> {
        let mut items = BTreeMap::new();
        for summary in self.summaries().await {
            let detail = self.item(&summary.id).await;
            items.insert(summary.id, detail);
        }
        items
    }
}

fn base64(input: &[u8]) -> String {
    const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut output = String::new();
    for chunk in input.chunks(3) {
        let b = [
            chunk[0],
            chunk.get(1).copied().unwrap_or(0),
            chunk.get(2).copied().unwrap_or(0),
        ];
        let n = ((b[0] as u32) << 16) | ((b[1] as u32) << 8) | b[2] as u32;
        output.push(ALPHABET[(n >> 18) as usize & 63] as char);
        output.push(ALPHABET[(n >> 12) as usize & 63] as char);
        output.push(if chunk.len() > 1 {
            ALPHABET[(n >> 6) as usize & 63] as char
        } else {
            '='
        });
        output.push(if chunk.len() > 2 {
            ALPHABET[n as usize & 63] as char
        } else {
            '='
        });
    }
    output
}

/// One MIME part of a synthetic message.
struct Part {
    content_type: String,
    disposition: Option<String>,
    content_id: Option<String>,
    transfer_encoding: &'static str,
    body: String,
}

impl Part {
    fn text(content_type: &str, body: &str) -> Self {
        Self {
            content_type: content_type.to_string(),
            disposition: None,
            content_id: None,
            transfer_encoding: "8bit",
            body: body.to_string(),
        }
    }

    fn file(content_type: &str, filename: &str, bytes: &[u8]) -> Self {
        Self {
            content_type: format!("{content_type}; name=\"{filename}\""),
            disposition: Some(format!("attachment; filename=\"{filename}\"")),
            content_id: None,
            transfer_encoding: "base64",
            body: base64(bytes),
        }
    }

    fn inline(content_type: &str, filename: &str, content_id: &str, bytes: &[u8]) -> Self {
        Self {
            content_type: format!("{content_type}; name=\"{filename}\""),
            disposition: Some(format!("inline; filename=\"{filename}\"")),
            content_id: Some(content_id.to_string()),
            transfer_encoding: "base64",
            body: base64(bytes),
        }
    }

    fn anonymous(content_type: &str, body: &str) -> Self {
        Self {
            content_type: content_type.to_string(),
            disposition: Some("attachment".to_string()),
            content_id: None,
            transfer_encoding: "8bit",
            body: body.to_string(),
        }
    }

    fn with_content_id(mut self, content_id: &str) -> Self {
        self.content_id = Some(content_id.to_string());
        self
    }

    fn render(&self) -> String {
        let mut rendered = format!("Content-Type: {}\r\n", self.content_type);
        if let Some(disposition) = &self.disposition {
            rendered.push_str(&format!("Content-Disposition: {disposition}\r\n"));
        }
        if let Some(content_id) = &self.content_id {
            rendered.push_str(&format!("Content-ID: <{content_id}>\r\n"));
        }
        rendered.push_str(&format!(
            "Content-Transfer-Encoding: {}\r\n\r\n{}\r\n",
            self.transfer_encoding, self.body
        ));
        rendered
    }
}

/// A multipart message with the given subtype and parts.
fn multipart(subtype: &str, parts: &[Part]) -> Vec<u8> {
    let boundary = "synthetic-boundary";
    let mut body = String::new();
    for part in parts {
        body.push_str(&format!("--{boundary}\r\n"));
        body.push_str(&part.render());
    }
    body.push_str(&format!("--{boundary}--\r\n"));
    Mail {
        content_type: &format!("multipart/{subtype}; boundary=\"{boundary}\""),
        body: &body,
        ..Mail::default()
    }
    .raw()
}

// TC-101, TC-102, TC-103, TC-106: a text attachment becomes a child item under
// the message, its manifest entry names the id the item has, and a PDF or an
// unknown binary stays in the list because no conversion process exists.
#[tokio::test]
async fn text_attachment_becomes_an_item_and_unconverted_parts_stay_listed() {
    let log = b"log line one\nlog line two\n";
    let pdf = b"%PDF-1.4 not a real pdf";
    let binary = b"\x00\x01\x02binary";
    let raw = multipart(
        "mixed",
        &[
            Part::text("text/plain; charset=utf-8", "See the attachments.\r\n"),
            Part::file("text/plain", "notes.txt", log),
            Part::file("application/pdf", "offer.pdf", pdf),
            Part::file("application/octet-stream", "blob.bin", binary),
        ],
    );
    let h = harness(raw, "report@example.test").await;
    h.sync().await;

    let message = h.message().await;
    assert_eq!(
        message["content_hash"],
        sha256_hex(&h.raw()),
        "a mailbox message's content hash is the SHA-256 of the raw message"
    );
    let entries = message["fields"]["attachments"]
        .as_array()
        .expect("attachment list");
    assert_eq!(entries.len(), 3);
    assert_eq!(
        entries[0],
        json!({
            "name": "notes.txt",
            "media_type": "text/plain",
            "size": log.len(),
            "id": attachment_id(&h.message_id, "notes.txt"),
        })
    );
    assert_eq!(entries[1]["name"], "offer.pdf");
    assert_eq!(entries[1]["media_type"], "application/pdf");
    assert_eq!(entries[2]["name"], "blob.bin");
    assert_eq!(entries[2]["media_type"], "application/octet-stream");

    let items = h.items().await;
    assert_eq!(
        items.len(),
        2,
        "the message and its text attachment only: {:?}",
        items.keys().collect::<Vec<_>>()
    );

    let log_id = attachment_id(&h.message_id, "notes.txt");
    let log_item = h.item(&log_id).await;
    assert_eq!(log_item["role"], "attachment");
    assert_eq!(log_item["parent"], h.message_id);
    assert_eq!(log_item["title"], "notes.txt");
    assert_eq!(log_item["format"], "text/plain");
    assert_eq!(log_item["text"], "log line one\nlog line two\n");
    assert_eq!(log_item["author"], "Alice <alice@example.test>");
    assert_eq!(log_item["date"], "2026-03-14T09:26:53Z");
    assert_eq!(log_item["container"], "INBOX");
    assert_eq!(
        log_item["tags"],
        json!([]),
        "mail tags stay empty; the flags are the message's `fields.flags`"
    );
    assert_eq!(log_item["privacy"], "default");
    assert_eq!(log_item["version"], sha256_hex(log));
    assert_eq!(
        log_item["content_hash"], log_item["version"],
        "an attachment item's content hash is its version"
    );
    assert_eq!(log_item["locator"], h.message_id);
    assert_eq!(
        log_item["fields"],
        json!({}),
        "a file item carries no custom fields"
    );
}

// TC-106, TC-102: Markdown and HTML keep their format, another text type is
// delivered as plain text, an empty text part stays listed, and a part with no
// filename takes its Content-Id, else `attachment-N`.
#[tokio::test]
async fn text_types_keep_their_format_and_empty_text_stays_listed() {
    let raw = multipart(
        "mixed",
        &[
            Part::text("text/plain; charset=utf-8", "Body.\r\n"),
            Part::file("text/plain", "empty.txt", b""),
            Part::file("text/markdown", "notes.md", b"# Title\n\nBody.\n"),
            Part::file("text/html", "page.html", b"<p>Page</p>\n"),
            Part::file("text/csv", "data.csv", b"a,b\n1,2\n"),
            Part::anonymous("text/plain", "with a content id\r\n")
                .with_content_id("cid-1@example.test"),
            Part::anonymous("text/plain", "no name at all\r\n"),
        ],
    );
    let h = harness(raw, "report@example.test").await;
    h.sync().await;

    let message = h.message().await;
    let names: Vec<&str> = message["fields"]["attachments"]
        .as_array()
        .expect("attachment list")
        .iter()
        .map(|entry| entry["name"].as_str().expect("name"))
        .collect();
    assert_eq!(
        names,
        [
            "empty.txt",
            "notes.md",
            "page.html",
            "data.csv",
            "cid-1@example.test",
            "attachment-6",
        ]
    );

    let items = h.items().await;
    assert_eq!(
        items.len(),
        6,
        "the message, four text attachments and the content-id part: {:?}",
        items.keys().collect::<Vec<_>>()
    );
    assert!(
        !items.contains_key(&attachment_id(&h.message_id, "empty.txt")),
        "an empty text part stays in the list only"
    );

    let markdown = h.item(&attachment_id(&h.message_id, "notes.md")).await;
    assert_eq!(markdown["format"], "text/markdown");
    assert_eq!(markdown["text"], "# Title\n\nBody.\n");
    let html = h.item(&attachment_id(&h.message_id, "page.html")).await;
    assert_eq!(html["format"], "text/html");
    assert_eq!(html["text"], "<p>Page</p>\n");
    let csv = h.item(&attachment_id(&h.message_id, "data.csv")).await;
    assert_eq!(csv["format"], "text/plain");
    assert_eq!(csv["text"], "a,b\n1,2\n");
    assert_eq!(
        h.item(&attachment_id(&h.message_id, "cid-1@example.test"))
            .await["text"],
        "with a content id\r\n"
    );
    assert_eq!(
        h.item(&attachment_id(&h.message_id, "attachment-6")).await["text"],
        "no name at all\r\n"
    );
}

// TC-102: two sibling parts with the same name take `-2` and `-3` in MIME
// order, and each entry names the id its item has.
#[tokio::test]
async fn duplicate_sibling_names_take_a_counter_and_distinct_ids() {
    let raw = multipart(
        "mixed",
        &[
            Part::text("text/plain; charset=utf-8", "Body.\r\n"),
            Part::file("text/plain", "same.txt", b"first\n"),
            Part::file("text/plain", "same.txt", b"second\n"),
            Part::file("text/plain", "same.txt", b"third\n"),
        ],
    );
    let h = harness(raw, "report@example.test").await;
    h.sync().await;

    let message = h.message().await;
    let entries = message["fields"]["attachments"]
        .as_array()
        .expect("attachment list");
    assert_eq!(
        entries
            .iter()
            .map(|entry| entry["name"].as_str().expect("name"))
            .collect::<Vec<_>>(),
        ["same.txt", "same.txt-2", "same.txt-3"]
    );
    for (entry, text) in entries.iter().zip(["first\n", "second\n", "third\n"]) {
        let id = entry["id"].as_str().expect("id");
        assert_eq!(
            id,
            attachment_id(&h.message_id, entry["name"].as_str().unwrap())
        );
        let item = h.item(id).await;
        assert_eq!(item["title"], entry["name"]);
        assert_eq!(item["text"], text);
    }
}

/// A `message/rfc822` part carrying a nested message.
fn forwarded(filename: &str, nested: &[u8]) -> Part {
    Part {
        content_type: format!("message/rfc822; name=\"{filename}\""),
        disposition: Some(format!("attachment; filename=\"{filename}\"")),
        content_id: None,
        transfer_encoding: "8bit",
        body: String::from_utf8_lossy(nested).into_owned(),
    }
}

/// A nested message inside a forward.
fn nested(subject: Option<&str>, body: Option<&str>, parts: &[Part]) -> Vec<u8> {
    let mut headers = String::from(
        "From: Bob Forwarder <bob@example.test>\r\n\
         To: alice@example.test\r\n\
         Cc: carol@example.test\r\n\
         Date: Sun, 15 Mar 2026 08:00:00 +0000\r\n\
         Message-ID: <forwarded-1@example.test>\r\n\
         In-Reply-To: <thread-root@example.test>\r\n\
         MIME-Version: 1.0\r\n",
    );
    if let Some(subject) = subject {
        headers.push_str(&format!("Subject: {subject}\r\n"));
    }
    if parts.is_empty() {
        headers.push_str("Content-Type: text/plain; charset=utf-8\r\n\r\n");
        headers.push_str(body.unwrap_or(""));
        return headers.into_bytes();
    }
    let boundary = "nested-boundary";
    headers.push_str(&format!(
        "Content-Type: multipart/mixed; boundary=\"{boundary}\"\r\n\r\n"
    ));
    if let Some(body) = body {
        headers.push_str(&format!("--{boundary}\r\n"));
        headers.push_str("Content-Type: text/plain; charset=utf-8\r\n\r\n");
        headers.push_str(body);
        headers.push_str("\r\n");
    }
    for part in parts {
        headers.push_str(&format!("--{boundary}\r\n"));
        headers.push_str(&part.render());
    }
    headers.push_str(&format!("--{boundary}--\r\n"));
    headers.into_bytes()
}

// TC-101, TC-103, TC-107: a forwarded message is an item under the message that
// carried it, with its own headers, its own recipients and thread, and the
// files inside it as its children.
#[tokio::test]
async fn forwarded_message_becomes_an_item_with_its_own_headers_and_children() {
    let inner = b"forwarded log line\n";
    let nested = nested(
        Some("Forwarded report"),
        Some("forwarded body\r\n"),
        &[Part::file("text/plain", "inner.log", inner)],
    );
    let raw = multipart(
        "mixed",
        &[
            Part::text("text/plain; charset=utf-8", "See the forward.\r\n"),
            forwarded("forwarded.eml", &nested),
        ],
    );
    let h = harness(raw, "report@example.test").await;
    h.sync().await;

    let forward_id = attachment_id(&h.message_id, "forwarded.eml");
    let message = h.message().await;
    let entry = &message["fields"]["attachments"].as_array().unwrap()[0];
    assert_eq!(entry["name"], "forwarded.eml");
    assert_eq!(entry["media_type"], "message/rfc822");
    assert_eq!(entry["id"], forward_id);

    let forward = h.item(&forward_id).await;
    assert_eq!(forward["role"], "attachment");
    assert_eq!(forward["parent"], h.message_id);
    assert_eq!(forward["title"], "Forwarded report");
    assert_eq!(forward["author"], "Bob Forwarder <bob@example.test>");
    assert_eq!(forward["date"], "2026-03-15T08:00:00Z");
    assert_eq!(forward["container"], "INBOX");
    assert_eq!(
        forward["tags"],
        json!([]),
        "mail tags stay empty; the flags are the message's `fields.flags`"
    );
    assert_eq!(forward["format"], "text/plain");
    assert!(forward["text"].as_str().unwrap().contains("forwarded body"));
    assert_eq!(
        forward["fields"]["recipients"],
        json!(["alice@example.test", "carol@example.test"])
    );
    assert_eq!(
        forward["fields"]["thread"],
        json!("thread-root@example.test")
    );

    let inner_id = attachment_id(&forward_id, "inner.log");
    assert_eq!(
        forward["fields"]["attachments"],
        json!([{
            "name": "inner.log",
            "media_type": "text/plain",
            "size": inner.len(),
            "id": inner_id,
        }])
    );

    let child = h.item(&inner_id).await;
    assert_eq!(child["role"], "attachment");
    assert_eq!(child["parent"], forward_id);
    assert_eq!(child["text"], "forwarded log line\n");
    assert_eq!(
        child["container"], "INBOX",
        "the mailbox decides the folder"
    );
    assert_eq!(
        child["author"], "Bob Forwarder <bob@example.test>",
        "the file keeps the forward's author"
    );
    assert_eq!(child["date"], "2026-03-15T08:00:00Z");
    assert_eq!(child["fields"], json!({}));
    assert_eq!(child["locator"], h.message_id);
    assert!(
        !child["title"]
            .as_str()
            .unwrap()
            .contains("Forwarded report"),
        "the forwarded subject is not copied onto the file"
    );
}

// TC-107: a forward with no body is delivered so its attachments have a parent,
// and a forward with no subject takes the wrapper's list name as its title.
#[tokio::test]
async fn forward_without_body_or_subject_is_still_delivered() {
    let empty_nested = nested(Some("Bodyless forward"), None, &[]);
    let with_children = nested(
        None,
        None,
        &[Part::file("text/plain", "only-child.txt", b"child\n")],
    );
    let raw = multipart(
        "mixed",
        &[
            Part::text("text/plain; charset=utf-8", "Body.\r\n"),
            forwarded("bodyless.eml", &empty_nested),
            forwarded("subjectless.eml", &with_children),
        ],
    );
    let h = harness(raw, "report@example.test").await;
    h.sync().await;

    let bodyless_id = attachment_id(&h.message_id, "bodyless.eml");
    let bodyless = h.item(&bodyless_id).await;
    assert_eq!(bodyless["text"], "");
    assert_eq!(bodyless["format"], "text/plain");
    assert_eq!(bodyless["title"], "Bodyless forward");
    assert_eq!(bodyless["fields"]["attachments"], json!([]));

    let subjectless_id = attachment_id(&h.message_id, "subjectless.eml");
    let subjectless = h.item(&subjectless_id).await;
    assert_eq!(subjectless["title"], "subjectless.eml");
    assert_eq!(subjectless["text"], "");
    let child = h
        .item(&attachment_id(&subjectless_id, "only-child.txt"))
        .await;
    assert_eq!(child["parent"], subjectless_id);
    assert_eq!(child["text"], "child\n");
}

/// A message whose body is one base64 `message/rfc822` part carrying `nested`.
fn encoded_carrier(nested: &[u8]) -> Vec<u8> {
    let part = Part::file("message/rfc822", "nested.eml", nested);
    Mail {
        content_type: "multipart/mixed; boundary=\"carrier-boundary\"",
        body: &format!(
            "--carrier-boundary\r\n{}\r\n--carrier-boundary--\r\n",
            part.render()
        ),
        ..Mail::default()
    }
    .raw()
}

// TC-107: the walk of nested messages stops where the parser stops. The parser
// opens three transfer-encoded nested messages; the fourth wrapper is one list
// entry, is not delivered and is not walked.
#[tokio::test]
async fn the_walk_stops_where_the_parser_stops_at_the_encoded_nesting_limit() {
    let deepest = Mail {
        subject: "Deepest",
        message_id: "deepest@example.test",
        content_type: "multipart/mixed; boundary=\"deep-boundary\"",
        body: "--deep-boundary\r\nContent-Type: text/plain; name=\"deep.log\"\r\n\
               Content-Disposition: attachment; filename=\"deep.log\"\r\n\r\n\
               deep log line\r\n--deep-boundary--\r\n",
        ..Mail::default()
    }
    .raw();
    let level4 = encoded_carrier(&deepest);
    let level3 = encoded_carrier(&level4);
    let level2 = encoded_carrier(&level3);
    let level1 = encoded_carrier(&level2);

    let raw = multipart(
        "mixed",
        &[
            Part::text("text/plain; charset=utf-8", "Body.\r\n"),
            forwarded("level1.eml", &level1),
        ],
    );
    let h = harness(raw, "report@example.test").await;
    h.sync().await;

    let items = h.items().await;

    let mut carrier = h.message_id.clone();
    let mut name = "level1.eml";
    let mut forwards = 0;
    let unopened_id;
    loop {
        let id = attachment_id(&carrier, name);
        let Some(forward) = items.get(&id) else {
            unopened_id = id;
            break;
        };
        forwards += 1;
        assert_eq!(forward["title"], "Report");
        assert_eq!(forward["role"], "attachment");
        carrier = id;
        name = "nested.eml";
    }

    assert!(
        forwards >= 3,
        "the walk descends through the forwards before it stops"
    );
    assert!(
        !items.contains_key(&unopened_id),
        "an unopened wrapper becomes no item"
    );
    let outer = items.get(&carrier).expect("the last opened forward");
    assert!(
        outer["fields"]["attachments"]
            .as_array()
            .unwrap()
            .iter()
            .any(|entry| entry["id"] == unopened_id),
        "the unopened wrapper stays one list entry"
    );
    for item in items.values() {
        assert!(
            !item["text"].as_str().unwrap().contains("deep log line"),
            "the parts inside an unopened wrapper are not items"
        );
        assert_ne!(
            item["title"], "deep.log",
            "a part inside an unopened wrapper is not an item"
        );
        assert_ne!(
            item["title"], "Deepest",
            "the message inside an unopened wrapper is not an item"
        );
    }
}

fn zip_bytes(entries: &[(&str, &[u8])]) -> Vec<u8> {
    let mut writer = zip::ZipWriter::new(std::io::Cursor::new(Vec::new()));
    for (name, data) in entries {
        writer
            .start_file(
                *name,
                zip::write::SimpleFileOptions::default()
                    .compression_method(zip::CompressionMethod::Deflated),
            )
            .expect("zip entry");
        writer.write_all(data).expect("zip write");
    }
    writer.finish().expect("zip finish").into_inner()
}

// TC-101, TC-108, TC-109, TC-110: a zip of logs is an item whose text lists its
// member paths; its text members are its children; a PDF, a picture, a nested
// archive and a binary member stay listed.
#[tokio::test]
async fn archive_file_is_an_item_with_its_text_members_as_children() {
    let app_log = b"app started\napp stopped\n";
    let readme = b"no extension, no nul byte\n";
    let archive = zip_bytes(&[
        ("app.log", app_log),
        ("notes.md", b"# Notes\n"),
        ("data/info.csv", b"a,b\n"),
        ("picture.png", b"\x89PNG\r\n\x1a\nfake"),
        ("doc.pdf", b"%PDF-1.4 fake"),
        ("readme", readme),
        ("binary", b"\x00\x01\x02"),
        ("empty.log", b""),
        ("upper.MD", b"# Upper\n"),
        ("latin.log", b"caf\xe9\n"),
        ("nested.zip", b"PK\x03\x04 not opened"),
    ]);
    let raw = multipart(
        "mixed",
        &[
            Part::text("text/plain; charset=utf-8", "See the logs.\r\n"),
            Part::file("application/zip", "logs.zip", &archive),
        ],
    );
    let h = harness(raw, "report@example.test").await;
    h.sync().await;

    let archive_id = attachment_id(&h.message_id, "logs.zip");
    let message = h.message().await;
    let entry = &message["fields"]["attachments"].as_array().unwrap()[0];
    assert_eq!(entry["name"], "logs.zip");
    assert_eq!(entry["media_type"], "application/zip");
    assert_eq!(entry["size"], archive.len());
    assert_eq!(entry["id"], archive_id);

    let item = h.item(&archive_id).await;
    assert_eq!(item["role"], "attachment");
    assert_eq!(item["parent"], h.message_id);
    assert_eq!(item["title"], "logs.zip");
    assert_eq!(item["format"], "text/plain");
    assert_eq!(
        item["text"],
        "app.log\nnotes.md\ndata/info.csv\npicture.png\ndoc.pdf\nreadme\nbinary\n\
         empty.log\nupper.MD\nlatin.log\nnested.zip\n"
    );
    assert_eq!(item["author"], "Alice <alice@example.test>");
    assert_eq!(item["date"], "2026-03-14T09:26:53Z");
    assert_eq!(item["container"], "INBOX");
    assert_eq!(
        item["tags"],
        json!([]),
        "mail tags stay empty; the flags are the message's `fields.flags`"
    );
    assert_eq!(item["version"], sha256_hex(&archive));

    let entries = item["fields"]["attachments"].as_array().expect("members");
    let names: Vec<&str> = entries
        .iter()
        .map(|entry| entry["name"].as_str().expect("name"))
        .collect();
    assert_eq!(
        names,
        [
            "app.log",
            "notes.md",
            "data/info.csv",
            "picture.png",
            "doc.pdf",
            "readme",
            "binary",
            "empty.log",
            "upper.MD",
            "latin.log",
            "nested.zip"
        ]
    );
    assert_eq!(
        entries
            .iter()
            .map(|entry| entry["media_type"].as_str().unwrap())
            .collect::<Vec<_>>(),
        [
            "text/plain",
            "text/markdown",
            "text/plain",
            "image/png",
            "application/pdf",
            "text/plain",
            "application/octet-stream",
            "text/plain",
            "text/markdown",
            "text/plain",
            "application/zip"
        ]
    );
    assert_eq!(
        item["fields"]
            .as_object()
            .unwrap()
            .keys()
            .collect::<Vec<_>>(),
        ["attachments"],
        "an archive item carries no other custom fields"
    );

    for (name, data, format, text) in [
        (
            "app.log",
            app_log.as_slice(),
            "text/plain",
            "app started\napp stopped\n",
        ),
        (
            "notes.md",
            b"# Notes\n".as_slice(),
            "text/markdown",
            "# Notes\n",
        ),
        ("data/info.csv", b"a,b\n".as_slice(), "text/plain", "a,b\n"),
        (
            "readme",
            readme.as_slice(),
            "text/plain",
            "no extension, no nul byte\n",
        ),
    ] {
        let member_id = attachment_id(&archive_id, name);
        let member = h.item(&member_id).await;
        assert_eq!(member["role"], "attachment");
        assert_eq!(member["parent"], archive_id, "the member names the archive");
        assert_eq!(member["title"], name);
        assert_eq!(member["format"], format);
        assert_eq!(member["text"], text);
        assert_eq!(member["version"], sha256_hex(data));
        assert_eq!(member["container"], "INBOX");
        assert_eq!(member["author"], "Alice <alice@example.test>");
        assert_eq!(member["fields"], json!({}));
        assert_eq!(member["locator"], h.message_id);
    }

    // A Markdown extension is typed without regard to case, and bytes that are
    // not UTF-8 are delivered with the Unicode replacement character.
    let upper = h.item(&attachment_id(&archive_id, "upper.MD")).await;
    assert_eq!(upper["format"], "text/markdown");
    assert_eq!(upper["text"], "# Upper\n");
    let latin = h.item(&attachment_id(&archive_id, "latin.log")).await;
    assert_eq!(latin["text"], "caf\u{fffd}\n");

    for name in [
        "picture.png",
        "doc.pdf",
        "binary",
        "empty.log",
        "nested.zip",
    ] {
        assert!(
            !h.items()
                .await
                .contains_key(&attachment_id(&archive_id, name)),
            "{name} stays in the archive listing only"
        );
    }
}

/// The entries a synthetic tar holds.
enum TarEntry<'a> {
    File(&'a str, &'a [u8]),
    Directory(&'a str),
    Symlink(&'a str, &'a str),
}

fn tar_bytes(entries: &[TarEntry<'_>]) -> Vec<u8> {
    let mut builder = tar::Builder::new(Vec::new());
    for entry in entries {
        let mut header = tar::Header::new_gnu();
        header.set_mode(0o644);
        match entry {
            TarEntry::File(name, data) => {
                header.set_size(data.len() as u64);
                header.set_entry_type(tar::EntryType::Regular);
                header
                    .set_path(name.trim_start_matches('/'))
                    .expect("tar path");
                if name.starts_with('/') {
                    // `set_path` refuses an absolute name, but an archive may
                    // still hold one: shift the stored name right and put the
                    // slash in front of it.
                    let bytes = header.as_mut_bytes();
                    let end = bytes[..100]
                        .iter()
                        .position(|byte| *byte == 0)
                        .unwrap_or(100);
                    bytes.copy_within(0..end, 1);
                    bytes[0] = b'/';
                }
                header.set_cksum();
                builder.append(&header, *data).expect("tar file");
            }
            TarEntry::Directory(name) => {
                header.set_size(0);
                header.set_entry_type(tar::EntryType::Directory);
                header.set_mode(0o755);
                header.set_cksum();
                builder
                    .append_data(&mut header, *name, std::io::empty())
                    .expect("tar directory");
            }
            TarEntry::Symlink(name, target) => {
                header.set_size(0);
                header.set_entry_type(tar::EntryType::Symlink);
                header.set_mode(0o777);
                header.set_link_name(*target).expect("tar link name");
                header.set_cksum();
                builder
                    .append_data(&mut header, *name, std::io::empty())
                    .expect("tar symlink");
            }
        }
    }
    builder.into_inner().expect("tar bytes")
}

fn gzip(bytes: &[u8]) -> Vec<u8> {
    let mut encoder = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
    encoder.write_all(bytes).expect("gzip write");
    encoder.finish().expect("gzip finish")
}

fn bzip2(bytes: &[u8]) -> Vec<u8> {
    let mut encoder = bzip2::write::BzEncoder::new(Vec::new(), bzip2::Compression::default());
    encoder.write_all(bytes).expect("bzip2 write");
    encoder.finish().expect("bzip2 finish")
}

fn xz(bytes: &[u8]) -> Vec<u8> {
    let mut encoder = lzma_rust2::XzWriter::new(Vec::new(), lzma_rust2::XzOptions::with_preset(6))
        .expect("xz writer");
    encoder.write_all(bytes).expect("xz write");
    encoder.finish().expect("xz finish")
}

// TC-108: zip, tar, and tar compressed with gzip, bzip2 or xz are archive files,
// including `.tgz`, `.tbz2`, `.txz` and an upper-case suffix; a lone `.gz` and a
// 7z are not opened.
#[tokio::test]
async fn every_archive_suffix_becomes_an_archive_file_and_a_lone_gz_does_not() {
    let plain_tar = tar_bytes(&[TarEntry::File("plain.log", b"plain\n")]);
    let gz_tar = tar_bytes(&[TarEntry::File("gz.log", b"gzip\n")]);
    let bz_tar = tar_bytes(&[TarEntry::File("bz.log", b"bzip2\n")]);
    let xz_tar = tar_bytes(&[TarEntry::File("xz.log", b"xz\n")]);
    let upper_zip = zip_bytes(&[("upper.log", b"zip\n")]);

    let raw = multipart(
        "mixed",
        &[
            Part::text("text/plain; charset=utf-8", "Body.\r\n"),
            Part::file("application/x-tar", "plain.tar", &plain_tar),
            Part::file("application/gzip", "logs.tgz", &gzip(&gz_tar)),
            Part::file("application/x-bzip2", "logs.tbz2", &bzip2(&bz_tar)),
            Part::file("application/x-xz", "logs.txz", &xz(&xz_tar)),
            Part::file("application/zip", "UPPER.ZIP", &upper_zip),
            Part::file("application/gzip", "lone.gz", &gzip(&plain_tar)),
            Part::file("application/x-7z-compressed", "files.7z", b"7z bytes"),
        ],
    );
    let h = harness(raw, "report@example.test").await;
    h.sync().await;

    let cases = [
        ("plain.tar", &plain_tar, "plain.log", "plain\n"),
        ("logs.tgz", &gzip(&gz_tar), "gz.log", "gzip\n"),
        ("logs.tbz2", &bzip2(&bz_tar), "bz.log", "bzip2\n"),
        ("logs.txz", &xz(&xz_tar), "xz.log", "xz\n"),
        ("UPPER.ZIP", &upper_zip, "upper.log", "zip\n"),
    ];
    for (name, bytes, member, text) in cases {
        let id = attachment_id(&h.message_id, name);
        let item = h.item(&id).await;
        assert_eq!(item["role"], "attachment", "{name} is an archive item");
        assert_eq!(item["text"], format!("{member}\n"));
        assert_eq!(item["version"], sha256_hex(bytes));
        let child = h.item(&attachment_id(&id, member)).await;
        assert_eq!(child["parent"], id);
        assert_eq!(child["text"], text);
    }

    let items = h.items().await;
    assert!(
        !items.contains_key(&attachment_id(&h.message_id, "lone.gz")),
        "a lone .gz is not opened"
    );
    assert!(
        !items.contains_key(&attachment_id(&h.message_id, "files.7z")),
        "a 7z is not opened"
    );
    let message = h.message().await;
    let listed: Vec<&str> = message["fields"]["attachments"]
        .as_array()
        .unwrap()
        .iter()
        .map(|entry| entry["name"].as_str().unwrap())
        .collect();
    assert!(listed.contains(&"lone.gz"));
    assert!(listed.contains(&"files.7z"));
}

// TC-109, TC-109: member paths are names, backslashes become slashes, a leading
// slash is dropped, directories and links are omitted, duplicate paths take
// `-2`, and a nested archive or mail file stays listed.
#[tokio::test]
async fn member_paths_are_names_and_directories_links_and_duplicates_are_handled() {
    let archive = tar_bytes(&[
        TarEntry::File("logs\\app.log", b"backslash\n"),
        TarEntry::File("/absolute.txt", b"absolute\n"),
        TarEntry::Directory("dir/"),
        TarEntry::File("dir/inside.log", b"inside\n"),
        TarEntry::Symlink("link.log", "dir/inside.log"),
        TarEntry::File("dup.log", b"first\n"),
        TarEntry::File("dup.log", b"second\n"),
        TarEntry::File("inner.tar", b"not opened"),
        TarEntry::File("mail.eml", b"From: x@example.test\r\n\r\nnot walked"),
    ]);
    let raw = multipart(
        "mixed",
        &[
            Part::text("text/plain; charset=utf-8", "Body.\r\n"),
            Part::file("application/x-tar", "logs.tar", &archive),
        ],
    );
    let h = harness(raw, "report@example.test").await;
    h.sync().await;

    let archive_id = attachment_id(&h.message_id, "logs.tar");
    let item = h.item(&archive_id).await;
    let names: Vec<&str> = item["fields"]["attachments"]
        .as_array()
        .unwrap()
        .iter()
        .map(|entry| entry["name"].as_str().unwrap())
        .collect();
    assert_eq!(
        names,
        [
            "logs/app.log",
            "absolute.txt",
            "dir/inside.log",
            "dup.log",
            "dup.log-2",
            "inner.tar",
            "mail.eml",
        ],
        "backslashes are slashes, a leading slash is dropped, directories and links are omitted"
    );
    assert_eq!(
        item["text"],
        "logs/app.log\nabsolute.txt\ndir/inside.log\ndup.log\ndup.log-2\ninner.tar\nmail.eml\n"
    );

    for (name, text) in [
        ("logs/app.log", "backslash\n"),
        ("absolute.txt", "absolute\n"),
        ("dir/inside.log", "inside\n"),
        ("dup.log", "first\n"),
        ("dup.log-2", "second\n"),
    ] {
        let member = h.item(&attachment_id(&archive_id, name)).await;
        assert_eq!(member["parent"], archive_id);
        assert_eq!(member["text"], text);
    }

    let items = h.items().await;
    assert!(
        !items.contains_key(&attachment_id(&archive_id, "inner.tar")),
        "a nested archive is listed and not opened or delivered"
    );
    assert!(
        !items.contains_key(&attachment_id(&archive_id, "mail.eml")),
        "a mail file inside an archive is not walked"
    );
    assert!(
        !items.values().any(|item| item["title"] == "link.log"),
        "links are omitted"
    );
}

// TC-110: an archive that cannot be read is still delivered, with an empty
// listing, so the file itself can be fetched.
#[tokio::test]
async fn an_unreadable_archive_is_delivered_with_an_empty_listing() {
    let raw = multipart(
        "mixed",
        &[
            Part::text("text/plain; charset=utf-8", "Body.\r\n"),
            Part::file("application/zip", "broken.zip", b"not a zip file at all"),
        ],
    );
    let h = harness(raw, "report@example.test").await;
    h.sync().await;

    let id = attachment_id(&h.message_id, "broken.zip");
    let item = h.item(&id).await;
    assert_eq!(item["role"], "attachment");
    assert_eq!(item["text"], "");
    assert_eq!(item["fields"], json!({"attachments": []}));
}

// TC-108: an archive file inside a forwarded message follows the forward's
// author and date, and its members name the archive as their parent.
#[tokio::test]
async fn an_archive_inside_a_forward_follows_the_forward_context() {
    let archive = tar_bytes(&[TarEntry::File("forwarded.log", b"forwarded log\n")]);
    let nested = nested(
        Some("Forwarded archive"),
        Some("body\r\n"),
        &[Part::file("application/x-tar", "archive.tar", &archive)],
    );
    let raw = multipart(
        "mixed",
        &[
            Part::text("text/plain; charset=utf-8", "Body.\r\n"),
            forwarded("forwarded.eml", &nested),
        ],
    );
    let h = harness(raw, "report@example.test").await;
    h.sync().await;

    let forward_id = attachment_id(&h.message_id, "forwarded.eml");
    let archive_id = attachment_id(&forward_id, "archive.tar");
    let archive_item = h.item(&archive_id).await;
    assert_eq!(archive_item["parent"], forward_id);
    assert_eq!(archive_item["author"], "Bob Forwarder <bob@example.test>");
    assert_eq!(archive_item["date"], "2026-03-15T08:00:00Z");
    assert_eq!(archive_item["container"], "INBOX");

    let member = h.item(&attachment_id(&archive_id, "forwarded.log")).await;
    assert_eq!(member["parent"], archive_id);
    assert_eq!(member["author"], "Bob Forwarder <bob@example.test>");
}

/// A minimal Docling document the search core accepts, naming the part.
fn docling_document(name: &str) -> String {
    json!({
        "schema_name": "DoclingDocument",
        "version": "1.7.0",
        "name": "fixture",
        "body": {"self_ref": "#/body", "children": [{"$ref": "#/texts/0"}]},
        "texts": [
            {
                "self_ref": "#/texts/0",
                "label": "paragraph",
                "text": format!("{name} is a converted document."),
            }
        ],
        "pictures": [],
    })
    .to_string()
}

/// A conversion stand-in the test controls: it records every part it is asked
/// about and answers documents and readings only when told to.
#[derive(Default)]
struct StubConverter {
    calls: std::sync::Mutex<Vec<String>>,
    documents: std::sync::atomic::AtomicBool,
}

impl StubConverter {
    fn calls(&self) -> Vec<String> {
        self.calls.lock().expect("calls").clone()
    }

    fn answer_documents(&self, answer: bool) {
        self.documents
            .store(answer, std::sync::atomic::Ordering::SeqCst);
    }
}

impl Converter for StubConverter {
    fn convert<'a>(&'a self, request: ConversionRequest<'a>) -> ConversionFuture<'a> {
        self.calls
            .lock()
            .expect("calls")
            .push(request.name.to_string());
        let answer = match request.kind {
            ConversionKind::Document => self
                .documents
                .load(std::sync::atomic::Ordering::SeqCst)
                .then(|| ConvertedPart {
                    format: "application/vnd.docling.document+json".to_string(),
                    text: docling_document(request.name),
                }),
            ConversionKind::Picture => Some(ConvertedPart {
                format: "text/plain".to_string(),
                text: "one two three four five six seven eight nine ten eleven twelve thirteen \
                       fourteen fifteen"
                    .to_string(),
            }),
        };
        Box::pin(async move { answer })
    }
}

// TC-104, TC-105: a disappeared attachment is deleted when the parent's body is
// read again, the remaining attachment keeps its item and version, and removing
// the message removes its whole tree with one delete.
#[tokio::test]
async fn a_disappeared_attachment_is_deleted_and_a_message_delete_takes_the_tree() {
    let with_gone = multipart(
        "mixed",
        &[
            Part::text("text/plain; charset=utf-8", "Body.\r\n"),
            Part::file("text/plain", "keep.log", b"keep\n"),
            Part::file("text/plain", "gone.txt", b"gone\n"),
        ],
    );
    let without_gone = multipart(
        "mixed",
        &[
            Part::text("text/plain; charset=utf-8", "Body.\r\n"),
            Part::file("text/plain", "keep.log", b"keep\n"),
        ],
    );
    let h = harness(with_gone, "report@example.test").await;
    let first = h.sync().await;
    assert_eq!(first.delivered, 3, "the message and its two attachments");
    let keep_id = attachment_id(&h.message_id, "keep.log");
    let gone_id = attachment_id(&h.message_id, "gone.txt");
    let keep_version = h.item(&keep_id).await["version"].clone();

    // The message moves to Archive and no longer carries gone.txt. The folder
    // change makes the body be read again, and the attachment list reconcile.
    h.imap.set_messages("INBOX", Vec::new());
    h.imap.set_messages(
        "Archive",
        vec![MockMessage::new(7, &["\\Seen"], without_gone)],
    );
    let second = h.sync().await;
    assert_eq!(second.delivered, 1, "only the message is written again");
    assert_eq!(
        second.deleted, 1,
        "the attachment that disappeared is removed"
    );

    let gone =
        h.ts.client
            .get(&format!("/v1/sources/{}/items/{gone_id}", h.source.id))
            .await
            .expect("get gone")
            .status;
    assert_eq!(gone, 404);
    let keep = h.item(&keep_id).await;
    assert_eq!(keep["version"], keep_version, "the kept item is untouched");
    let message = h.message().await;
    assert_eq!(message["container"], "Archive");
    assert_eq!(
        message["fields"]["attachments"]
            .as_array()
            .unwrap()
            .iter()
            .map(|entry| entry["name"].as_str().unwrap())
            .collect::<Vec<_>>(),
        ["keep.log"]
    );

    // Removing the message removes the message and, through it, its items.
    h.imap.set_messages("Archive", Vec::new());
    let third = h.sync().await;
    assert_eq!(
        third.deleted, 1,
        "one delete: the message's descendants go with it"
    );
    assert!(h.summaries().await.is_empty());
}

// TC-104, TC-116: a converted PDF and a picture become items through the
// conversion seam; a flag change leaves the tree alone and starts no conversion.
#[tokio::test]
async fn a_flag_change_leaves_the_tree_alone_and_starts_no_conversion() {
    let pdf = b"%PDF-1.4 fake";
    let png = b"\x89PNG\r\n\x1a\nfake";
    let raw = multipart(
        "mixed",
        &[
            Part::text("text/plain; charset=utf-8", "Body.\r\n"),
            Part::file("application/pdf", "doc.pdf", pdf),
            Part::file("image/png", "photo.png", png),
        ],
    );
    let converter = std::sync::Arc::new(StubConverter::default());
    converter.answer_documents(true);
    let h = harness_with_converter(raw, "report@example.test", Some(converter.clone())).await;
    h.sync().await;

    let doc_id = attachment_id(&h.message_id, "doc.pdf");
    let photo_id = attachment_id(&h.message_id, "photo.png");
    let doc = h.item(&doc_id).await;
    assert_eq!(doc["format"], "application/vnd.docling.document+json");
    assert!(doc["text"]
        .as_str()
        .unwrap()
        .contains("doc.pdf is a converted document."));
    assert_eq!(doc["parent"], h.message_id);
    let photo = h.item(&photo_id).await;
    assert_eq!(photo["format"], "text/plain");
    assert!(photo["text"].as_str().unwrap().split_whitespace().count() >= 15);
    assert_eq!(converter.calls(), ["doc.pdf", "photo.png"]);

    // The message version is the folder, so the whole tree is the same after a
    // flag-only change: no delivery, no body read, no conversion, same ids.
    let before: BTreeMap<String, String> = h
        .summaries()
        .await
        .into_iter()
        .map(|item| (item.id, item.version))
        .collect();
    h.imap.set_messages(
        "INBOX",
        vec![MockMessage::new(
            1,
            &["\\Seen", "\\Flagged"],
            multipart(
                "mixed",
                &[
                    Part::text("text/plain; charset=utf-8", "Body.\r\n"),
                    Part::file("application/pdf", "doc.pdf", pdf),
                    Part::file("image/png", "photo.png", png),
                ],
            ),
        )],
    );
    let flagged = h.sync().await;
    assert_eq!(flagged.delivered, 0, "a flag change delivers nothing");
    assert_eq!(flagged.patched, 1, "the flag set is patched in place");
    assert_eq!(flagged.deleted, 0);
    assert_eq!(flagged.unchanged, 0);
    assert_eq!(
        converter.calls(),
        ["doc.pdf", "photo.png"],
        "a flag change reads no body and starts no conversion"
    );
    assert_eq!(h.item(&doc_id).await["version"], doc["version"]);
    assert_eq!(h.item(&photo_id).await["version"], photo["version"]);
    let after: BTreeMap<String, String> = h
        .summaries()
        .await
        .into_iter()
        .map(|item| (item.id, item.version))
        .collect();
    assert_eq!(
        after, before,
        "the message and every attachment item keep their ids and versions"
    );

    let message = h.message().await;
    assert_eq!(message["tags"], json!([]), "mail tags stay empty");
    let mut flags: Vec<String> = message["fields"]["flags"]
        .as_array()
        .expect("flags field")
        .iter()
        .map(|flag| flag.as_str().expect("flag").to_string())
        .collect();
    flags.sort();
    assert_eq!(
        flags,
        ["\\Flagged".to_string(), "\\Seen".to_string()],
        "the new flag set is in `fields.flags`, in any order"
    );
}

// TC-104: a part that has no item yet is retried the next time the parent's body
// is read, even when the part's own bytes did not change.
#[tokio::test]
async fn a_part_without_an_item_is_retried_when_the_body_is_read_again() {
    let pdf = b"%PDF-1.4 fake";
    let raw = multipart(
        "mixed",
        &[
            Part::text("text/plain; charset=utf-8", "Body.\r\n"),
            Part::file("application/pdf", "doc.pdf", pdf),
        ],
    );
    let converter = std::sync::Arc::new(StubConverter::default());
    let h = harness_with_converter(raw, "report@example.test", Some(converter.clone())).await;
    h.sync().await;

    let doc_id = attachment_id(&h.message_id, "doc.pdf");
    assert!(
        !h.summaries().await.iter().any(|item| item.id == doc_id),
        "a conversion that returns nothing leaves the part listed"
    );
    assert_eq!(
        h.message().await["fields"]["attachments"]
            .as_array()
            .unwrap()
            .len(),
        1,
        "the part stays in the list"
    );

    // The conversion process answers now, and a folder change reads the body
    // again; the part's bytes did not change.
    converter.answer_documents(true);
    h.imap.set_messages("INBOX", Vec::new());
    h.imap.set_messages(
        "Archive",
        vec![MockMessage::new(
            9,
            &["\\Seen"],
            multipart(
                "mixed",
                &[
                    Part::text("text/plain; charset=utf-8", "Body.\r\n"),
                    Part::file("application/pdf", "doc.pdf", pdf),
                ],
            ),
        )],
    );
    h.sync().await;

    let doc = h.item(&doc_id).await;
    assert_eq!(doc["format"], "application/vnd.docling.document+json");
    assert_eq!(doc["container"], "Archive");
    assert_eq!(converter.calls(), ["doc.pdf", "doc.pdf"]);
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
    let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(2);
    while tokio::time::Instant::now() < deadline {
        if source_online(ts, source_id) {
            return;
        }
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
    panic!("source did not come online");
}

// TC-111, TC-116, TC-117, TC-118: a search of kind `mail` returns the message,
// the forward, the archive and the attachment items with role and parent, and
// the original that comes back is the part itself.
#[tokio::test]
async fn a_mail_search_finds_the_tree_and_fetches_each_part_as_its_original() {
    let app_log = b"logwordalpha in the log\n";
    let inner_log = b"innerwordgamma in the forward\n";
    let member_log = b"memberworddelta in the archive\n";
    let archive = tar_bytes(&[TarEntry::File("member.log", member_log)]);
    let pdf = b"%PDF-1.4 fake";
    let nested_message = nested(
        Some("Forwarded report"),
        Some("forwardwordbeta body\r\n"),
        &[Part::file("text/plain", "inner.log", inner_log)],
    );
    let raw = multipart(
        "mixed",
        &[
            Part::text("text/plain; charset=utf-8", "Body.\r\n"),
            Part::file("text/plain", "app.log", app_log),
            forwarded("forwarded.eml", &nested_message),
            Part::file("application/x-tar", "logs.tar", &archive),
            Part::file("application/pdf", "doc.pdf", pdf),
        ],
    );
    let converter = std::sync::Arc::new(StubConverter::default());
    converter.answer_documents(true);
    let h = harness_with_converter(raw.clone(), "report@example.test", Some(converter)).await;
    h.sync().await;

    let service = tokio::spawn({
        let rinnsal = h.rinnsal.clone();
        let state = h.state.clone();
        async move { rinnsal.serve_fetches(&state).await }
    });
    wait_until_online(&h.ts, &h.source.id).await;

    let log_id = attachment_id(&h.message_id, "app.log");
    let response = h.original(&log_id).await;
    assert_eq!(response.status, 200, "{}", response.text());
    assert_eq!(response.content_type.as_deref(), Some("text/plain"));
    assert_eq!(response.body, app_log);

    let original = h.original(&h.message_id).await;
    assert_eq!(
        original.status,
        200,
        "message original status {}, content type {:?}, body {:?}",
        original.status,
        original.content_type,
        original.text()
    );
    assert_eq!(
        original.body, raw,
        "the message original stays the raw mail"
    );
    assert_eq!(original.content_type.as_deref(), Some("message/rfc822"));

    let forward_id = attachment_id(&h.message_id, "forwarded.eml");
    let forward = h.original(&forward_id).await;
    assert_eq!(forward.status, 200, "{}", forward.text());
    assert_eq!(
        forward.content_type.as_deref(),
        Some("message/rfc822"),
        "the forward's original is the nested message"
    );
    assert!(
        forward.body.starts_with(b"From: Bob Forwarder"),
        "the nested message bytes: {:?}",
        String::from_utf8_lossy(&forward.body)
    );
    assert_eq!(
        h.item(&forward_id).await["version"],
        sha256_hex(&forward.body),
        "the forward's version is the hash of its original"
    );

    let archive_id = attachment_id(&h.message_id, "logs.tar");
    let archive_original = h.original(&archive_id).await;
    assert_eq!(archive_original.body, archive, "the tarball as itself");
    assert_eq!(
        archive_original.content_type.as_deref(),
        Some("application/x-tar")
    );

    let member_id = attachment_id(&archive_id, "member.log");
    let member = h.original(&member_id).await;
    assert_eq!(member.body, member_log);
    assert_eq!(member.content_type.as_deref(), Some("text/plain"));

    let doc_id = attachment_id(&h.message_id, "doc.pdf");
    let doc = h.original(&doc_id).await;
    assert_eq!(doc.body, pdf);
    assert_eq!(doc.content_type.as_deref(), Some("application/pdf"));

    let inner_id = attachment_id(&forward_id, "inner.log");
    for (query, expected_id, expected_parent) in [
        ("logwordalpha", log_id.as_str(), h.message_id.as_str()),
        (
            "forwardwordbeta",
            forward_id.as_str(),
            h.message_id.as_str(),
        ),
        ("innerwordgamma", inner_id.as_str(), forward_id.as_str()),
        ("memberworddelta", member_id.as_str(), archive_id.as_str()),
        ("converted", doc_id.as_str(), h.message_id.as_str()),
    ] {
        let response: Value =
            h.ts.client
                .post_json(
                    "/v1/search",
                    &json!({
                        "query": query,
                        "filters": {"kinds": "mail"},
                        "limit": 10,
                    }),
                )
                .await
                .expect("search")
                .json()
                .expect("search JSON");
        let hit = response["hits"]
            .as_array()
            .expect("hits")
            .iter()
            .find(|hit| hit["id"] == expected_id)
            .unwrap_or_else(|| panic!("{query} finds {expected_id}: {response}"));
        assert_eq!(hit["role"], "attachment", "{query}");
        assert_eq!(hit["parent"], expected_parent, "{query}");
    }

    service.abort();
}

// TC-103, TC-106: a picture embedded in the body is listed, and becomes an item
// only when the conversion process reads at least 15 words.
#[tokio::test]
async fn an_embedded_picture_goes_through_the_conversion_seam() {
    let picture = b"\x89PNG\r\n\x1a\nfake";
    let raw = multipart(
        "related",
        &[
            Part::text("text/html; charset=utf-8", "<p>See the picture.</p>"),
            Part::inline("image/png", "photo.png", "photo@example.test", picture),
        ],
    );
    let converter = std::sync::Arc::new(StubConverter::default());
    let h = harness_with_converter(raw, "report@example.test", Some(converter.clone())).await;
    h.sync().await;

    let message = h.message().await;
    assert_eq!(
        message["fields"]["attachments"],
        json!([{
            "name": "photo.png",
            "media_type": "image/png",
            "size": picture.len(),
            "id": attachment_id(&h.message_id, "photo.png"),
        }])
    );
    let photo = h.item(&attachment_id(&h.message_id, "photo.png")).await;
    assert_eq!(photo["parent"], h.message_id);
    assert_eq!(photo["format"], "text/plain");
    assert_ne!(
        photo["text"].as_str().unwrap().split_whitespace().count(),
        0
    );

    // A reading below the threshold is the conversion process's answer; the
    // Rinnsal then leaves the part in the list. The stub counts its calls.
    assert_eq!(converter.calls(), ["photo.png"]);
}

fn full_body_fetches(lines: &[String]) -> Vec<String> {
    lines
        .iter()
        .filter(|line| line.to_ascii_uppercase().contains("BODY.PEEK[]"))
        .cloned()
        .collect()
}

fn spawn_fetches(
    rinnsal: &Rinnsal,
    state: &RinnsalState,
) -> tokio::task::JoinHandle<Result<(), hausteich_rinnsal_imap::rinnsal::RinnsalError>> {
    let rinnsal = rinnsal.clone();
    let state = state.clone();
    tokio::spawn(async move { rinnsal.serve_fetches(&state).await })
}

/// One archive file with two members, so a fetch that opens the whole archive
/// reads both members and a fetch that walks one path reads one.
fn two_member_tar(first: &[u8], second: &[u8]) -> Vec<u8> {
    tar_bytes(&[
        TarEntry::File("skip.log", first),
        TarEntry::File("wanted.log", second),
    ])
}

// A repeated fetch of one archive member is served from the content cache:
// the archive file is not opened again and the bytes match.
#[tokio::test]
async fn attachment_place_second_fetch_does_not_open_the_archive_again() {
    let wanted = b"wanted-member\n";
    let archive = two_member_tar(b"skip-me\n", wanted);
    let raw = multipart(
        "mixed",
        &[
            Part::text("text/plain; charset=utf-8", "Body.\r\n"),
            Part::file("application/x-tar", "logs.tar", &archive),
        ],
    );
    let h = harness(raw, "report@example.test").await;
    h.sync().await;
    let counts = hausteich_rinnsal_imap::archive::ArchiveCounts::new();
    let fetching = h.rinnsal.with_archive_counts(counts.clone());

    let service = spawn_fetches(&fetching, &h.state);
    wait_until_online(&h.ts, &h.source.id).await;

    let member_id = attachment_id(&attachment_id(&h.message_id, "logs.tar"), "wanted.log");
    let first = h.original(&member_id).await;
    assert_eq!(first.status, 200, "{}", first.text());
    assert_eq!(first.body, wanted);
    assert_eq!(first.content_type.as_deref(), Some("text/plain"));
    h.imap.wait_idle().await;
    assert_eq!(
        counts.opens(),
        1,
        "the first fetch opens the archive file once"
    );
    assert_eq!(
        counts.member_reads(),
        1,
        "only the requested member is read"
    );
    let peeks = full_body_fetches(&h.imap.commands());

    let second = h.original(&member_id).await;
    assert_eq!(second.status, 200, "{}", second.text());
    assert_eq!(second.body, wanted);
    h.imap.wait_idle().await;
    assert_eq!(
        counts.opens(),
        1,
        "a second fetch does not open the archive again"
    );
    assert_eq!(counts.member_reads(), 1);
    assert_eq!(
        full_body_fetches(&h.imap.commands()),
        peeks,
        "a second fetch does not read the mailbox message again"
    );
    service.abort();
}

// The archive file that is not on the requested path is not opened, and a
// member of the requested archive file that is not the requested item is not read.
#[tokio::test]
async fn attachment_place_a_sibling_archive_is_not_opened() {
    let wanted = b"wanted-member\n";
    let wanted_tar = two_member_tar(b"skip-me\n", wanted);
    let other_tar = tar_bytes(&[TarEntry::File("other.log", b"other-member\n")]);
    let raw = multipart(
        "mixed",
        &[
            Part::text("text/plain; charset=utf-8", "Body.\r\n"),
            Part::file("application/x-tar", "other.tar", &other_tar),
            Part::file("application/x-tar", "wanted.tar", &wanted_tar),
        ],
    );
    let h = harness(raw, "report@example.test").await;
    h.sync().await;
    let counts = hausteich_rinnsal_imap::archive::ArchiveCounts::new();
    let fetching = h.rinnsal.with_archive_counts(counts.clone());

    let service = spawn_fetches(&fetching, &h.state);
    wait_until_online(&h.ts, &h.source.id).await;

    let member_id = attachment_id(&attachment_id(&h.message_id, "wanted.tar"), "wanted.log");
    let response = h.original(&member_id).await;
    assert_eq!(response.status, 200, "{}", response.text());
    assert_eq!(response.body, wanted);
    h.imap.wait_idle().await;
    assert_eq!(counts.opens(), 1, "the sibling archive file is not opened");
    assert_eq!(
        counts.member_reads(),
        1,
        "the other member of the requested archive file is not read"
    );
    service.abort();
}

// The mailbox message moves to a new UID without a body read. The recorded
// path stays, and the bytes cached for the old UID are not served.
#[tokio::test]
async fn attachment_place_a_new_uid_does_not_serve_cached_bytes() {
    let wanted = b"wanted-member\n";
    let archive = tar_bytes(&[TarEntry::File("wanted.log", wanted)]);
    let raw = multipart(
        "mixed",
        &[
            Part::text("text/plain; charset=utf-8", "Body.\r\n"),
            Part::file("application/x-tar", "logs.tar", &archive),
        ],
    );
    let h = harness(raw.clone(), "report@example.test").await;
    h.sync().await;
    let counts = hausteich_rinnsal_imap::archive::ArchiveCounts::new();
    let fetching = h.rinnsal.with_archive_counts(counts.clone());

    let service = spawn_fetches(&fetching, &h.state);
    wait_until_online(&h.ts, &h.source.id).await;

    let member_id = attachment_id(&attachment_id(&h.message_id, "logs.tar"), "wanted.log");
    let first = h.original(&member_id).await;
    assert_eq!(first.status, 200, "{}", first.text());
    assert_eq!(first.body, wanted);
    h.imap.wait_idle().await;
    assert_eq!(counts.opens(), 1);

    // Same folder, new UID. The version is the folder, so the body is not read.
    h.imap
        .set_messages("INBOX", vec![MockMessage::new(2, &["\\Seen"], raw)]);
    let before_sync = h.imap.commands().len();
    let report = h.sync().await;
    assert_eq!(report.delivered, 0, "the body was not delivered again");
    assert_eq!(report.deleted, 0);
    assert_eq!(report.unchanged, 1);
    let sync_delta = h
        .imap
        .commands()
        .into_iter()
        .skip(before_sync)
        .map(|line| line.to_ascii_uppercase())
        .collect::<Vec<_>>();
    assert!(
        full_body_fetches(&sync_delta).is_empty(),
        "the sync does not re-read the body: {sync_delta:?}"
    );
    let before_fetch = h.imap.commands().len();

    let again = h.original(&member_id).await;
    assert_eq!(again.status, 200, "{}", again.text());
    assert_eq!(again.body, wanted, "the bytes still come from the new UID");
    h.imap.wait_idle().await;
    let fetch_delta = h
        .imap
        .commands()
        .into_iter()
        .skip(before_fetch)
        .map(|line| line.to_ascii_uppercase())
        .collect::<Vec<_>>();
    assert!(
        fetch_delta
            .iter()
            .any(|line| line.contains("UID FETCH 2 (BODY.PEEK[])")),
        "cached bytes for the old UID are not served: {fetch_delta:?}"
    );
    assert_eq!(counts.opens(), 2, "the miss walks the archive file again");
    service.abort();
}

// A restarted process has no recorded places. An attachment that is still in
// the mailbox is served by reading that message again.
#[tokio::test]
async fn attachment_original_after_restart_is_served_from_the_mailbox() {
    let wanted = b"wanted-member\n";
    let archive = tar_bytes(&[TarEntry::File("wanted.log", wanted)]);
    let raw = multipart(
        "mixed",
        &[
            Part::text("text/plain; charset=utf-8", "Body.\r\n"),
            Part::file("application/x-tar", "logs.tar", &archive),
        ],
    );
    let h = harness(raw, "report@example.test").await;
    h.sync().await;
    let member_id = attachment_id(&attachment_id(&h.message_id, "logs.tar"), "wanted.log");

    let restarted = Rinnsal::new(h.rinnsal.config().clone()).expect("restart");
    let before = h.imap.commands().len();
    let service = spawn_fetches(&restarted, &h.state);
    wait_until_online(&h.ts, &h.source.id).await;

    let response = h.original(&member_id).await;
    assert_eq!(response.status, 200, "{}", response.text());
    assert_eq!(response.body, wanted);
    h.imap.wait_idle().await;
    let delta = h
        .imap
        .commands()
        .into_iter()
        .skip(before)
        .map(|line| line.to_ascii_uppercase())
        .collect::<Vec<_>>();
    assert!(
        !full_body_fetches(&delta).is_empty(),
        "the mailbox message is read so the part can be planned again: {delta:?}"
    );
    service.abort();
}
