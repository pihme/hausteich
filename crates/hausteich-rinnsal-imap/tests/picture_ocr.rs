//! A standalone picture goes to the OCR process (4.5, REQ-55, REQ-57).
//!
//! The tests run the whole IMAP sync against the synthetic mailbox and the
//! synthetic docling-serve the Docling tests use. They read what the process
//! was asked, what the pond stored and what the fetch hands back, never a
//! private helper.

mod common;

use std::collections::BTreeMap;
use std::io::Write;
use std::time::{Duration, Instant};

use common::{DoclingBehavior, MockDocling, TestHausteich};
use hausteich_client::ItemSummary;
use hausteich_mock_imap::{MockImapServer, MockMailbox, MockMessage};
use hausteich_rinnsal::conversion::{ConversionKind, ConversionRequest, ConvertedPart, Converter};
use hausteich_rinnsal::docling::DoclingConverter;
use hausteich_rinnsal::pagecount;
use hausteich_rinnsal::DoclingConfig;
use hausteich_rinnsal_imap::attachment::attachment_id;
use hausteich_rinnsal_imap::config::{MailboxConfig, RinnsalConfig};
use hausteich_rinnsal_imap::rinnsal::Rinnsal;
use hausteich_rinnsal_imap::state::{RinnsalState, StoredSource};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};

const KEY: &str = "synthetic-ocr-key";

/// Fifteen whitespace-separated words: the threshold the spec names.
const FIFTEEN: &str =
    "alpha beta gamma delta epsilon zeta eta theta iota kappa lambda mu nu xi omicron";
/// One word fewer than the threshold.
const FOURTEEN: &str = "alpha beta gamma delta epsilon zeta eta theta iota kappa lambda mu nu xi";

/// The picture bytes. The marker makes them findable in anything stored.
const PICTURE: &[u8] = b"\x89PNG\r\n\x1a\nSENTINELPIXELSDATA";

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
            subject: "Scans",
            message_id: "scans@example.test",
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

/// One MIME part of a synthetic message.
struct Part {
    content_type: String,
    disposition: Option<String>,
    transfer_encoding: &'static str,
    body: String,
}

impl Part {
    fn text(content_type: &str, body: &str) -> Self {
        Self {
            content_type: content_type.to_string(),
            disposition: None,
            transfer_encoding: "8bit",
            body: body.to_string(),
        }
    }

    fn file(content_type: &str, filename: &str, bytes: &[u8]) -> Self {
        Self {
            content_type: format!("{content_type}; name=\"{filename}\""),
            disposition: Some(format!("attachment; filename=\"{filename}\"")),
            transfer_encoding: "base64",
            body: base64(bytes),
        }
    }

    fn inline(content_type: &str, filename: &str, bytes: &[u8]) -> Self {
        Self {
            content_type: format!("{content_type}; name=\"{filename}\""),
            disposition: Some(format!("inline; filename=\"{filename}\"")),
            transfer_encoding: "base64",
            body: base64(bytes),
        }
    }

    fn render(&self) -> String {
        let mut rendered = format!("Content-Type: {}\r\n", self.content_type);
        if let Some(disposition) = &self.disposition {
            rendered.push_str(&format!("Content-Disposition: {disposition}\r\n"));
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

/// A `message/rfc822` part carrying a nested message.
fn forwarded(filename: &str, nested: &[u8]) -> Part {
    Part {
        content_type: format!("message/rfc822; name=\"{filename}\""),
        disposition: Some(format!("attachment; filename=\"{filename}\"")),
        transfer_encoding: "8bit",
        body: String::from_utf8_lossy(nested).into_owned(),
    }
}

/// A nested message inside a forward.
fn nested(parts: &[Part]) -> Vec<u8> {
    let boundary = "nested-boundary";
    let mut body = String::new();
    for part in parts {
        body.push_str(&format!("--{boundary}\r\n"));
        body.push_str(&part.render());
    }
    body.push_str(&format!("--{boundary}--\r\n"));
    format!(
        "From: Bob Forwarder <bob@example.test>\r\n\
         To: alice@example.test\r\n\
         Date: Sun, 15 Mar 2026 08:00:00 +0000\r\n\
         Subject: Forwarded scans\r\n\
         Message-ID: <forwarded-1@example.test>\r\n\
         MIME-Version: 1.0\r\n\
         Content-Type: multipart/mixed; boundary=\"{boundary}\"\r\n\
         \r\n\
         {body}"
    )
    .into_bytes()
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

fn zip_bytes(entries: &[(&str, &[u8])]) -> Vec<u8> {
    let mut writer = zip::ZipWriter::new(std::io::Cursor::new(Vec::new()));
    for (name, data) in entries {
        writer
            .start_file(
                *name,
                zip::write::SimpleFileOptions::default()
                    .compression_method(zip::CompressionMethod::Stored),
            )
            .expect("zip entry");
        writer.write_all(data).expect("zip write");
    }
    writer.finish().expect("zip finish").into_inner()
}

/// A minimal valid single-page PDF, for the document half of the queue test.
fn pdf_one_page() -> Vec<u8> {
    let objects = [
        "<< /Type /Catalog /Pages 2 0 R >>".to_string(),
        "<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_string(),
        "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 100 100] /Resources << >> >>".to_string(),
    ];
    let mut output = b"%PDF-1.4\n".to_vec();
    let mut offsets = Vec::new();
    for (index, object) in objects.iter().enumerate() {
        offsets.push(output.len());
        output.extend_from_slice(format!("{} 0 obj\n{object}\nendobj\n", index + 1).as_bytes());
    }
    let xref = output.len();
    output.extend_from_slice(format!("xref\n0 {}\n", objects.len() + 1).as_bytes());
    output.extend_from_slice(b"0000000000 65535 f \n");
    for offset in &offsets {
        output.extend_from_slice(format!("{offset:010} 00000 n \n").as_bytes());
    }
    output.extend_from_slice(
        format!(
            "trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{xref}\n%%EOF\n",
            objects.len() + 1
        )
        .as_bytes(),
    );
    output
}

fn mailbox(port: u16) -> MailboxConfig {
    MailboxConfig {
        name: "Personal".to_string(),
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
    port: u16,
    docling: Option<DoclingConfig>,
) -> RinnsalConfig {
    RinnsalConfig {
        server_url: ts.base_url(),
        fingerprint: ts.fingerprint(),
        rinnsal_name: "imap-home".to_string(),
        state_file,
        poll_interval_ms: 10,
        sync_interval_secs: 300,
        mailboxes: vec![mailbox(port)],
        docling,
    }
}

fn docling(mock: &MockDocling) -> DoclingConfig {
    DoclingConfig {
        url: mock.base_url(),
        api_key: KEY.to_string(),
    }
}

/// The synthetic process reading `reading` off any picture it is sent.
fn reading(reading: &str) -> DoclingBehavior {
    DoclingBehavior {
        text_content: reading.to_string(),
        ..DoclingBehavior::default()
    }
}

async fn approved_source(ts: &TestHausteich) -> StoredSource {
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
    let source = sources.into_iter().next().expect("one source");
    StoredSource {
        mailbox: "Personal".to_string(),
        id: source.id,
        name: source.name,
        kind: source.kind,
        token: source.token,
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

async fn wait_until_online(ts: &TestHausteich, source_id: &str) {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
    while tokio::time::Instant::now() < deadline {
        if source_online(ts, source_id) {
            return;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    panic!("source did not come online");
}

/// One running IMAP Rinnsal against a synthetic mailbox holding one message,
/// with the real Hausteich server and a synthetic docling-serve behind it.
struct Harness {
    ts: TestHausteich,
    imap: MockImapServer,
    rinnsal: Rinnsal,
    source: StoredSource,
    state: RinnsalState,
    message_id: String,
    raw: Vec<u8>,
}

async fn harness(raw: Vec<u8>, message_id: &str, docling_config: Option<DoclingConfig>) -> Harness {
    let ts = TestHausteich::start().await;
    let mut mail = BTreeMap::new();
    mail.insert(
        "INBOX".to_string(),
        MockMailbox::new(vec![MockMessage::new(1, &["\\Seen"], raw.clone())]),
    );
    mail.insert("Archive".to_string(), MockMailbox::new(Vec::new()));
    let imap = MockImapServer::start(mail).await;
    let source = approved_source(&ts).await;
    let state = RinnsalState {
        rinnsal_name: "imap-home".to_string(),
        sources: vec![source.clone()],
    };
    let rinnsal = Rinnsal::new(config(
        &ts,
        ts.dir.path().join("state.json"),
        imap.port(),
        docling_config,
    ))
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

    async fn items(&self) -> BTreeMap<String, Value> {
        let mut items = BTreeMap::new();
        for summary in self.summaries().await {
            let detail = self.item(&summary.id).await;
            items.insert(summary.id, detail);
        }
        items
    }

    /// Fetches one original. A `503` while the fetch long-poll reconnects is
    /// the documented "original unavailable" answer, so the request is retried
    /// for a bounded time before the test fails.
    async fn original(&self, item_id: &str) -> hausteich_client::ClientResponse {
        let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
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
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }

    /// Moves the one message to another folder, which changes its version and
    /// makes the next sync read its body again.
    fn move_to_archive(&self) {
        self.imap.set_messages("INBOX", Vec::new());
        self.imap.set_messages(
            "Archive",
            vec![MockMessage::new(1, &["\\Seen"], self.raw.clone())],
        );
    }

    fn listed(&self, message: &Value, name: &str) -> Value {
        message["fields"]["attachments"]
            .as_array()
            .expect("attachment list")
            .iter()
            .find(|entry| entry["name"] == name)
            .unwrap_or_else(|| panic!("{name} stays listed"))
            .clone()
    }
}

/// The options the picture request carries (REQ-55, REQ-115): the async file
/// call for text, the OCR settings and the one-page budget.
fn assert_ocr_request(request: &common::DoclingRequest) {
    assert_eq!(request.path, "/v1/convert/file/async");
    assert_eq!(
        request.headers.get("x-api-key").map(String::as_str),
        Some(KEY),
        "the key travels as for a document"
    );
    assert_eq!(request.field("to_formats"), Some("text"));
    assert_eq!(request.field("do_ocr"), Some("true"));
    assert_eq!(request.field("force_ocr"), Some("false"));
    assert_eq!(request.field("ocr_preset"), Some("easyocr"));
    assert_eq!(request.field_values("ocr_lang"), ["en", "de", "es", "pt"]);
    assert_eq!(
        request.field("document_timeout"),
        Some("60"),
        "an image is one page: 30 seconds raised to the one-minute floor"
    );
    assert!(
        request.field("callbacks").is_none(),
        "callbacks stay disabled"
    );
    assert_eq!(request.files.len(), 1);
}

// TC-38, TC-55, TC-115: a picture goes to the same async call asking for text
// with the OCR settings and the one-page budget, and a reading of 15 words
// becomes an item whose text is that reading.
#[tokio::test]
async fn a_picture_with_fifteen_words_is_delivered_as_plain_text() {
    let mock = MockDocling::start(KEY, reading(FIFTEEN)).await;
    let raw = multipart(
        "mixed",
        &[
            Part::text("text/plain; charset=utf-8", "See the scan.\r\n"),
            Part::file("image/png", "scan.png", PICTURE),
        ],
    );
    let h = harness(raw, "scans@example.test", Some(docling(&mock))).await;
    h.sync().await;

    let posts = mock.posts();
    assert_eq!(posts.len(), 1);
    assert_ocr_request(&posts[0]);
    assert_eq!(posts[0].files[0].filename, "scan.png");
    assert_eq!(posts[0].files[0].content_type, "image/png");
    assert_eq!(
        posts[0].files[0].bytes, PICTURE,
        "the picture itself is sent"
    );

    let id = attachment_id(&h.message_id, "scan.png");
    let item = h.item(&id).await;
    assert_eq!(item["format"], "text/plain");
    assert_eq!(item["text"], FIFTEEN, "the stored text is the reading");
    assert_eq!(item["version"], sha256_hex(PICTURE));
    assert_eq!(item["role"], "attachment");
    assert_eq!(item["parent"], h.message_id);
    assert_eq!(item["title"], "scan.png");
    assert_eq!(item["fields"], json!({}), "a picture item has no fields");

    // The Docling document and the picture bytes are discarded (REQ-22).
    let stored = item["text"].as_str().expect("stored text");
    assert!(!stored.contains("DoclingDocument"));
    assert!(!stored.contains("SENTINELPIXELSDATA"));
    assert!(!stored.contains(&base64(PICTURE)));
    let message = h.message().await;
    assert!(
        !message.to_string().contains("SENTINELPIXELSDATA"),
        "no picture bytes in the message item either"
    );
}

// TC-38, TC-57: a picture embedded in the body is a picture of its own.
#[tokio::test]
async fn an_embedded_picture_is_read_and_delivered_under_the_message() {
    let mock = MockDocling::start(KEY, reading(FIFTEEN)).await;
    let raw = multipart(
        "related",
        &[
            Part::text("text/html; charset=utf-8", "<p>See the scan.</p>"),
            Part::inline("image/png", "scan.png", PICTURE),
        ],
    );
    let h = harness(raw, "scans@example.test", Some(docling(&mock))).await;
    h.sync().await;

    assert_eq!(mock.posts().len(), 1, "an embedded picture is sent");
    let id = attachment_id(&h.message_id, "scan.png");
    let item = h.item(&id).await;
    assert_eq!(item["parent"], h.message_id);
    assert_eq!(item["text"], FIFTEEN);
}

// TC-54, TC-100, TC-116: the picture item copies the message's metadata, is
// found by the words read off it, and its original is the picture.
#[tokio::test]
async fn the_picture_is_found_by_its_words_and_comes_back_as_the_original() {
    let mock = MockDocling::start(KEY, reading(FIFTEEN)).await;
    let raw = multipart(
        "mixed",
        &[
            Part::text("text/plain; charset=utf-8", "See the scan.\r\n"),
            Part::file("image/png", "scan.png", PICTURE),
        ],
    );
    let h = harness(raw, "scans@example.test", Some(docling(&mock))).await;
    h.sync().await;

    let id = attachment_id(&h.message_id, "scan.png");
    let item = h.item(&id).await;
    assert_eq!(item["author"], "Alice <alice@example.test>");
    assert_eq!(item["date"], "2026-03-14T09:26:53Z");
    assert_eq!(item["container"], "INBOX");
    assert_eq!(item["tags"], json!([]), "mail tags stay empty");
    assert_eq!(item["privacy"], "default", "the copied privacy");

    let search: Value =
        h.ts.client
            .post_json(
                "/v1/search",
                &json!({"query": "omicron", "filters": {"kinds": "mail"}, "limit": 10}),
            )
            .await
            .expect("search")
            .json()
            .expect("search JSON");
    let hit = search["hits"]
        .as_array()
        .expect("hits")
        .iter()
        .find(|hit| hit["id"] == id)
        .unwrap_or_else(|| panic!("the reading finds the picture: {search}"));
    assert_eq!(hit["role"], "attachment");
    assert_eq!(hit["parent"], h.message_id);

    let service = tokio::spawn({
        let rinnsal = h.rinnsal.clone();
        let state = h.state.clone();
        async move { rinnsal.serve_fetches(&state).await }
    });
    wait_until_online(&h.ts, &h.source.id).await;
    let original = h.original(&id).await;
    assert_eq!(original.status, 200, "{}", original.text());
    assert_eq!(original.content_type.as_deref(), Some("image/png"));
    assert_eq!(original.body, PICTURE, "the original is the picture");
    service.abort();
}

// TC-38, TC-57: a reading of 14 words is below the threshold: the picture
// stays in the attachment list and becomes no item.
#[tokio::test]
async fn a_picture_with_fourteen_words_stays_listed() {
    let mock = MockDocling::start(KEY, reading(FOURTEEN)).await;
    let raw = multipart(
        "mixed",
        &[
            Part::text("text/plain; charset=utf-8", "See the scan.\r\n"),
            Part::file("image/png", "scan.png", PICTURE),
        ],
    );
    let h = harness(raw, "scans@example.test", Some(docling(&mock))).await;
    h.sync().await;

    assert_eq!(mock.posts().len(), 1, "the picture was sent and read");
    let entry = h.listed(&h.message().await, "scan.png");
    assert_eq!(entry["media_type"], "image/png");
    assert_eq!(entry["size"], PICTURE.len());
    assert_eq!(entry["id"], attachment_id(&h.message_id, "scan.png"));
    assert!(
        !h.items()
            .await
            .contains_key(&attachment_id(&h.message_id, "scan.png")),
        "below the threshold the picture becomes no item"
    );
}

// TC-57: an empty reading, an error and an unreachable process all leave the
// picture in the list.
#[tokio::test]
async fn an_empty_reading_error_and_unreachable_process_leave_the_picture_listed() {
    for behavior in [
        reading(""),
        reading("   \r\n  "),
        DoclingBehavior {
            result_status: "failure".to_string(),
            text_content: FIFTEEN.to_string(),
            ..DoclingBehavior::default()
        },
    ] {
        let mock = MockDocling::start(KEY, behavior).await;
        let raw = multipart(
            "mixed",
            &[
                Part::text("text/plain; charset=utf-8", "See the scan.\r\n"),
                Part::file("image/png", "scan.png", PICTURE),
            ],
        );
        let h = harness(raw, "scans@example.test", Some(docling(&mock))).await;
        h.sync().await;

        assert_eq!(mock.posts().len(), 1);
        h.listed(&h.message().await, "scan.png");
        assert!(
            !h.items()
                .await
                .contains_key(&attachment_id(&h.message_id, "scan.png")),
            "no reading, no item"
        );
    }

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind unused port");
    let port = listener.local_addr().expect("unused port").port();
    drop(listener);
    let raw = multipart(
        "mixed",
        &[
            Part::text("text/plain; charset=utf-8", "See the scan.\r\n"),
            Part::file("image/png", "scan.png", PICTURE),
        ],
    );
    let h = harness(
        raw,
        "scans@example.test",
        Some(DoclingConfig {
            url: format!("http://127.0.0.1:{port}"),
            api_key: KEY.to_string(),
        }),
    )
    .await;
    h.sync().await;
    h.listed(&h.message().await, "scan.png");
    assert!(
        !h.items()
            .await
            .contains_key(&attachment_id(&h.message_id, "scan.png")),
        "an unreachable process delivers nothing"
    );
}

// TC-57, TC-115: the client stops at the budget it sent, and a hung
// recognition creates no item.
#[tokio::test]
async fn a_picture_call_that_exceeds_the_one_page_budget_leaves_the_picture_listed() {
    let mock = MockDocling::start(
        KEY,
        DoclingBehavior {
            poll_never_finishes: true,
            ..DoclingBehavior::default()
        },
    )
    .await;
    let raw = multipart(
        "mixed",
        &[
            Part::text("text/plain; charset=utf-8", "See the scan.\r\n"),
            Part::file("image/png", "scan.png", PICTURE),
        ],
    );
    let h = harness(raw, "scans@example.test", Some(docling(&mock))).await;
    let started = Instant::now();
    h.sync().await;
    let waited = started.elapsed();
    assert!(
        waited >= Duration::from_secs(60),
        "the one-page floor is one minute, waited {waited:?}"
    );

    let posts = mock.posts();
    assert_eq!(posts.len(), 1);
    assert_eq!(posts[0].field("document_timeout"), Some("60"));
    h.listed(&h.message().await, "scan.png");
    assert!(!h
        .items()
        .await
        .contains_key(&attachment_id(&h.message_id, "scan.png")));
}

// TC-104, TC-57: the same bytes are not read twice, a flag change reads no
// body, and a picture with no item is tried again on the next body read.
#[tokio::test]
async fn a_stored_picture_is_not_read_again_and_an_unread_one_is_retried() {
    let mock = MockDocling::start(
        KEY,
        DoclingBehavior {
            result_status: "failure".to_string(),
            ..DoclingBehavior::default()
        },
    )
    .await;
    let raw = multipart(
        "mixed",
        &[
            Part::text("text/plain; charset=utf-8", "See the scan.\r\n"),
            Part::file("image/png", "scan.png", PICTURE),
        ],
    );
    let h = harness(raw.clone(), "scans@example.test", Some(docling(&mock))).await;
    h.sync().await;
    let id = attachment_id(&h.message_id, "scan.png");
    assert!(
        !h.items().await.contains_key(&id),
        "the failure left no item"
    );

    // A second sync reads no body: same folder, same flags.
    h.sync().await;
    assert_eq!(mock.posts().len(), 1, "a quiet mailbox calls nothing");

    // A flag change patches the message and reads no body either.
    h.imap.set_messages(
        "INBOX",
        vec![MockMessage::new(1, &["\\Seen", "\\Flagged"], raw.clone())],
    );
    h.imap.wait_idle().await;
    let patched = h.sync().await;
    assert_eq!(patched.patched, 1);
    assert_eq!(mock.posts().len(), 1, "a flag change calls nothing");
    assert_eq!(
        h.message().await["fields"]["flags"],
        json!(["\\Seen", "\\Flagged"])
    );

    // The later body read (the folder changed) tries the picture again.
    mock.set_behavior(reading(FIFTEEN));
    h.move_to_archive();
    h.imap.wait_idle().await;
    h.sync().await;
    assert_eq!(mock.posts().len(), 2, "the later body read tried again");
    let item = h.item(&id).await;
    assert_eq!(item["text"], FIFTEEN);
    assert_eq!(item["container"], "Archive");

    // The same bytes are stored now: no further read.
    h.sync().await;
    assert_eq!(mock.posts().len(), 2, "a stored picture is not read again");
}

// TC-104: changed picture bytes are delivered again under the same id.
#[tokio::test]
async fn changed_picture_bytes_are_delivered_again_under_the_same_id() {
    let mock = MockDocling::start(KEY, reading(FIFTEEN)).await;
    let raw = multipart(
        "mixed",
        &[
            Part::text("text/plain; charset=utf-8", "See the scan.\r\n"),
            Part::file("image/png", "scan.png", PICTURE),
        ],
    );
    let h = harness(raw, "scans@example.test", Some(docling(&mock))).await;
    h.sync().await;
    let id = attachment_id(&h.message_id, "scan.png");
    assert_eq!(h.item(&id).await["version"], sha256_hex(PICTURE));

    let replaced = b"\x89PNG\r\n\x1a\nREPLACEDPIXELSDATA";
    let replacement = multipart(
        "mixed",
        &[
            Part::text("text/plain; charset=utf-8", "See the scan.\r\n"),
            Part::file("image/png", "scan.png", replaced),
        ],
    );
    h.imap.set_messages("INBOX", Vec::new());
    h.imap.set_messages(
        "Archive",
        vec![MockMessage::new(1, &["\\Seen"], replacement)],
    );
    h.imap.wait_idle().await;
    h.sync().await;

    assert_eq!(mock.posts().len(), 2, "the changed bytes were read again");
    assert_eq!(mock.posts()[1].files[0].bytes, replaced);
    assert_eq!(
        h.item(&id).await["version"],
        sha256_hex(replaced),
        "the same id carries the new version"
    );
}

// TC-57, TC-117: a picture inside a forwarded message is delivered with the
// forward as its parent.
#[tokio::test]
async fn a_picture_inside_a_forward_is_delivered_with_the_forward_as_parent() {
    let mock = MockDocling::start(KEY, reading(FIFTEEN)).await;
    let nested_message = nested(&[
        Part::text("text/plain; charset=utf-8", "Forwarded body.\r\n"),
        Part::file("image/jpeg", "inner-scan.jpg", PICTURE),
    ]);
    let raw = multipart(
        "mixed",
        &[
            Part::text("text/plain; charset=utf-8", "See the forward.\r\n"),
            forwarded("forwarded.eml", &nested_message),
        ],
    );
    let h = harness(raw, "scans@example.test", Some(docling(&mock))).await;
    h.sync().await;

    let forward_id = attachment_id(&h.message_id, "forwarded.eml");
    let inner_id = attachment_id(&forward_id, "inner-scan.jpg");
    let item = h.item(&inner_id).await;
    assert_eq!(item["parent"], forward_id);
    assert_eq!(item["title"], "inner-scan.jpg");
    assert_eq!(item["text"], FIFTEEN);
    assert_eq!(item["format"], "text/plain");
    assert_eq!(item["version"], sha256_hex(PICTURE));
    assert_eq!(
        item["author"], "Bob Forwarder <bob@example.test>",
        "the forward's author is copied"
    );
    assert_eq!(item["container"], "INBOX");
    assert_eq!(mock.posts()[0].files[0].content_type, "image/jpeg");
}

// TC-57, TC-118: a picture member of an archive file is delivered with the
// archive file as its parent.
#[tokio::test]
async fn a_picture_member_of_an_archive_is_delivered_with_the_archive_as_parent() {
    let mock = MockDocling::start(KEY, reading(FIFTEEN)).await;
    let archive = zip_bytes(&[
        ("logs/app.log", b"app started\n"),
        ("screenshots/shot.png", PICTURE),
    ]);
    let raw = multipart(
        "mixed",
        &[
            Part::text("text/plain; charset=utf-8", "See the archive.\r\n"),
            Part::file("application/zip", "logs.zip", &archive),
        ],
    );
    let h = harness(raw, "scans@example.test", Some(docling(&mock))).await;
    h.sync().await;

    let archive_id = attachment_id(&h.message_id, "logs.zip");
    let shot_id = attachment_id(&archive_id, "screenshots/shot.png");
    let item = h.item(&shot_id).await;
    assert_eq!(item["parent"], archive_id);
    assert_eq!(item["title"], "screenshots/shot.png");
    assert_eq!(item["text"], FIFTEEN);
    assert_eq!(item["version"], sha256_hex(PICTURE));
    assert_eq!(mock.posts()[0].files[0].filename, "screenshots/shot.png");
}

// TC-58, REQ-40: a picture the mail only links to is never loaded.
#[tokio::test]
async fn a_linked_picture_is_never_loaded() {
    let mock = MockDocling::start(KEY, reading(FIFTEEN)).await;
    // A listener standing in for the address the mail links to: it must not be
    // contacted at all.
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind picture host");
    let address = listener.local_addr().expect("picture host address");
    let reached = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let reached_in_task = std::sync::Arc::clone(&reached);
    let accepting = tokio::spawn(async move {
        if listener.accept().await.is_ok() {
            reached_in_task.store(true, std::sync::atomic::Ordering::SeqCst);
        }
    });

    let body = format!(
        "<html><body><p>See the picture.</p>\
         <img src=\"http://{address}/photo.png\" alt=\"scan\"></body></html>"
    );
    let raw = Mail {
        content_type: "text/html; charset=utf-8",
        body: &body,
        ..Mail::default()
    }
    .raw();
    let h = harness(raw, "scans@example.test", Some(docling(&mock))).await;
    h.sync().await;
    accepting.abort();

    assert!(
        !reached.load(std::sync::atomic::Ordering::SeqCst),
        "a linked picture is never fetched"
    );
    assert!(mock.posts().is_empty(), "a linked picture is never sent on");
    let items = h.items().await;
    assert_eq!(items.len(), 1, "only the message itself is an item");
    let message = h.message().await;
    assert!(
        message["fields"]
            .get("attachments")
            .and_then(Value::as_array)
            .map(Vec::is_empty)
            .unwrap_or(true),
        "a linked picture is not in the attachment list: {message}"
    );
}

/// One conversion, for the queue test.
async fn convert(
    converter: &DoclingConverter,
    kind: ConversionKind,
    name: &str,
    media_type: &str,
    bytes: &[u8],
) -> Option<ConvertedPart> {
    converter
        .convert(ConversionRequest {
            kind,
            name,
            media_type,
            bytes,
            budget_seconds: pagecount::budget_seconds(media_type, bytes),
        })
        .await
}

// REQ-55: the one-at-a-time queue is shared, so a picture call waits while a
// document conversion is open.
#[tokio::test]
async fn a_picture_call_waits_while_a_document_conversion_is_open() {
    let mock = MockDocling::start(
        KEY,
        DoclingBehavior {
            pending_polls: 3,
            ..reading(FIFTEEN)
        },
    )
    .await;
    let converter = DoclingConverter::new(&docling(&mock)).expect("converter");
    let document = pdf_one_page();
    let (document_answer, picture_answer) = tokio::join!(
        convert(
            &converter,
            ConversionKind::Document,
            "offer.pdf",
            "application/pdf",
            &document
        ),
        convert(
            &converter,
            ConversionKind::Picture,
            "scan.png",
            "image/png",
            PICTURE
        ),
    );

    assert!(document_answer.is_some(), "the document is delivered");
    assert_eq!(
        picture_answer.expect("the picture is delivered").text,
        FIFTEEN
    );
    assert!(
        !mock.overlapped(),
        "no second file starts while a conversion is open"
    );
}

// REQ-55: a document conversion waits while a picture call is open.
#[tokio::test]
async fn a_document_conversion_waits_while_a_picture_call_is_open() {
    let mock = MockDocling::start(
        KEY,
        DoclingBehavior {
            pending_polls: 3,
            ..reading(FIFTEEN)
        },
    )
    .await;
    let converter = DoclingConverter::new(&docling(&mock)).expect("converter");
    let document = pdf_one_page();
    let (picture_answer, document_answer) = tokio::join!(
        convert(
            &converter,
            ConversionKind::Picture,
            "scan.png",
            "image/png",
            PICTURE
        ),
        convert(
            &converter,
            ConversionKind::Document,
            "offer.pdf",
            "application/pdf",
            &document
        ),
    );

    assert_eq!(
        picture_answer.expect("the picture is delivered").text,
        FIFTEEN
    );
    assert!(document_answer.is_some(), "the document is delivered");
    assert!(
        !mock.overlapped(),
        "no second file starts while a conversion is open"
    );
}
