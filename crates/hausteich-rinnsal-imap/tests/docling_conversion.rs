mod common;

use std::collections::BTreeMap;
use std::io::{Cursor, Write};
use std::time::{Duration, Instant};

use common::{DoclingBehavior, MockDocling, TestHausteich};
use hausteich_client::ItemSummary;
use hausteich_mock_imap::{MockImapServer, MockMailbox, MockMessage};
use hausteich_rinnsal::conversion::{ConversionKind, ConversionRequest, Converter};
use hausteich_rinnsal::docling::DoclingConverter;
use hausteich_rinnsal::DoclingConfig;
use hausteich_rinnsal_imap::attachment::attachment_id;
use hausteich_rinnsal_imap::config::{MailboxConfig, RinnsalConfig};
use hausteich_rinnsal_imap::rinnsal::Rinnsal;
use hausteich_rinnsal_imap::state::{RinnsalState, StoredSource};
use serde_json::Value;
use sha2::{Digest, Sha256};

const KEY: &str = "synthetic-docling-key";

// TC-112: the key is a credential and is redacted wherever the config is shown.
#[test]
fn docling_api_key_is_redacted_in_debug_output() {
    let config = DoclingConfig {
        url: "http://docling.local:5001".to_string(),
        api_key: KEY.to_string(),
    };
    let shown = format!("{config:?}");
    assert!(!shown.contains(KEY));
    assert!(shown.contains("<redacted>"));
}

fn hex(bytes: &[u8]) -> String {
    let mut output = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        use std::fmt::Write as _;
        let _ = write!(&mut output, "{byte:02x}");
    }
    output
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

struct Part {
    content_type: String,
    filename: Option<String>,
    transfer_encoding: &'static str,
    body: String,
}

impl Part {
    fn text(content_type: &str, body: &str) -> Self {
        Self {
            content_type: content_type.to_string(),
            filename: None,
            transfer_encoding: "8bit",
            body: body.to_string(),
        }
    }

    fn file(content_type: &str, filename: &str, bytes: &[u8]) -> Self {
        Self {
            content_type: format!("{content_type}; name=\"{filename}\""),
            filename: Some(filename.to_string()),
            transfer_encoding: "base64",
            body: base64(bytes),
        }
    }

    fn render(&self) -> String {
        let mut rendered = format!("Content-Type: {}\r\n", self.content_type);
        if let Some(filename) = &self.filename {
            rendered.push_str(&format!(
                "Content-Disposition: attachment; filename=\"{filename}\"\r\n"
            ));
        }
        rendered.push_str(&format!(
            "Content-Transfer-Encoding: {}\r\n\r\n{}\r\n",
            self.transfer_encoding, self.body
        ));
        rendered
    }
}

fn multipart(parts: &[Part]) -> Vec<u8> {
    let boundary = "synthetic-boundary";
    let mut body = String::new();
    for part in parts {
        body.push_str(&format!("--{boundary}\r\n"));
        body.push_str(&part.render());
    }
    body.push_str(&format!("--{boundary}--\r\n"));
    Mail {
        content_type: &format!("multipart/mixed; boundary=\"{boundary}\""),
        body: &body,
        ..Mail::default()
    }
    .raw()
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

/// A minimal valid PDF whose page tree reports `pages` pages.
fn pdf(pages: usize) -> Vec<u8> {
    let mut objects = Vec::new();
    objects.push("<< /Type /Catalog /Pages 2 0 R >>".to_string());
    let kids: Vec<String> = (0..pages)
        .map(|index| format!("{} 0 R", index + 3))
        .collect();
    objects.push(format!(
        "<< /Type /Pages /Kids [{}] /Count {pages} >>",
        kids.join(" ")
    ));
    for _ in 0..pages {
        objects.push(
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 100 100] /Resources << >> >>".to_string(),
        );
    }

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

fn zip_with(entries: &[(String, Vec<u8>)]) -> Vec<u8> {
    let mut buffer = Cursor::new(Vec::new());
    {
        let mut writer = zip::ZipWriter::new(&mut buffer);
        for (name, data) in entries {
            writer
                .start_file(
                    name.as_str(),
                    zip::write::SimpleFileOptions::default()
                        .compression_method(zip::CompressionMethod::Stored),
                )
                .expect("start zip entry");
            writer.write_all(data).expect("write zip entry");
        }
        writer.finish().expect("finish zip");
    }
    buffer.into_inner()
}

fn docx(pages: u32) -> Vec<u8> {
    zip_with(&[(
        "docProps/app.xml".to_string(),
        format!(
            "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\
             <Properties xmlns=\"http://schemas.openxmlformats.org/officeDocument/2006/extended-properties\">\
             <Pages>{pages}</Pages></Properties>"
        )
        .into_bytes(),
    )])
}

fn pptx(slides: u32) -> Vec<u8> {
    let mut entries = Vec::new();
    for number in 1..=slides {
        entries.push((
            format!("ppt/slides/slide{number}.xml"),
            b"<p:sld xmlns:p=\"synthetic\"/>".to_vec(),
        ));
    }
    entries.push((
        "ppt/slides/_rels/slide1.xml.rels".to_string(),
        b"<Relationships/>".to_vec(),
    ));
    zip_with(&entries)
}

fn xlsx(sheet_rows: &[u32]) -> Vec<u8> {
    let mut entries: Vec<(String, Vec<u8>)> = Vec::new();
    let mut overrides = String::new();
    let mut relationships = String::new();
    let mut sheets = String::new();
    for (index, rows) in sheet_rows.iter().enumerate() {
        let number = index + 1;
        overrides.push_str(&format!(
            "<Override PartName=\"/xl/worksheets/sheet{number}.xml\" \
             ContentType=\"application/vnd.openxmlformats-officedocument.spreadsheetml.worksheet+xml\"/>"
        ));
        relationships.push_str(&format!(
            "<Relationship Id=\"rId{number}\" \
             Type=\"http://schemas.openxmlformats.org/officeDocument/2006/relationships/worksheet\" \
             Target=\"worksheets/sheet{number}.xml\"/>"
        ));
        sheets.push_str(&format!(
            "<sheet name=\"Sheet{number}\" sheetId=\"{number}\" r:id=\"rId{number}\"/>"
        ));
        let mut data = String::from(
            "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\
             <worksheet xmlns=\"http://schemas.openxmlformats.org/spreadsheetml/2006/main\"><sheetData>",
        );
        for row in 1..=*rows {
            data.push_str(&format!(
                "<row r=\"{row}\"><c r=\"A{row}\"><v>{row}</v></c></row>"
            ));
        }
        data.push_str("</sheetData></worksheet>");
        entries.push((
            format!("xl/worksheets/sheet{number}.xml"),
            data.into_bytes(),
        ));
    }
    let content_types = format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\
         <Types xmlns=\"http://schemas.openxmlformats.org/package/2006/content-types\">\
         <Default Extension=\"rels\" ContentType=\"application/vnd.openxmlformats-package.relationships+xml\"/>\
         <Default Extension=\"xml\" ContentType=\"application/xml\"/>\
         <Override PartName=\"/xl/workbook.xml\" \
         ContentType=\"application/vnd.openxmlformats-officedocument.spreadsheetml.sheet.main+xml\"/>\
         {overrides}</Types>"
    );
    let workbook = format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\
         <workbook xmlns=\"http://schemas.openxmlformats.org/spreadsheetml/2006/main\" \
         xmlns:r=\"http://schemas.openxmlformats.org/officeDocument/2006/relationships\">\
         <sheets>{sheets}</sheets></workbook>"
    );
    let workbook_rels = format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\
         <Relationships xmlns=\"http://schemas.openxmlformats.org/package/2006/relationships\">\
         {relationships}</Relationships>"
    );
    let root_rels = "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\
         <Relationships xmlns=\"http://schemas.openxmlformats.org/package/2006/relationships\">\
         <Relationship Id=\"rId1\" \
         Type=\"http://schemas.openxmlformats.org/officeDocument/2006/relationships/officeDocument\" \
         Target=\"xl/workbook.xml\"/></Relationships>";
    entries.push((
        "[Content_Types].xml".to_string(),
        content_types.into_bytes(),
    ));
    entries.push(("_rels/.rels".to_string(), root_rels.as_bytes().to_vec()));
    entries.push(("xl/workbook.xml".to_string(), workbook.into_bytes()));
    entries.push((
        "xl/_rels/workbook.xml.rels".to_string(),
        workbook_rels.into_bytes(),
    ));
    zip_with(&entries)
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

fn assert_docling_options(request: &common::DoclingRequest, timeout: &str) {
    assert_eq!(request.path, "/v1/convert/file/async");
    assert_eq!(
        request.headers.get("x-api-key").map(String::as_str),
        Some(KEY)
    );
    assert_eq!(request.field("to_formats"), Some("json"));
    assert_eq!(request.field("image_export_mode"), Some("placeholder"));
    assert_eq!(request.field("include_images"), Some("false"));
    assert_eq!(request.field("do_ocr"), Some("true"));
    assert_eq!(request.field("force_ocr"), Some("false"));
    assert_eq!(request.field("ocr_preset"), Some("easyocr"));
    assert_eq!(request.field_values("ocr_lang"), ["en", "de", "es", "pt"]);
    assert_eq!(request.field("pipeline"), Some("standard"));
    assert_eq!(request.field("do_pdf_heading_hierarchy"), Some("true"));
    assert_eq!(request.field("table_mode"), Some("accurate"));
    assert_eq!(request.field("do_picture_description"), Some("false"));
    assert_eq!(request.field("do_picture_classification"), Some("false"));
    assert_eq!(request.field("do_chart_extraction"), Some("false"));
    assert_eq!(request.field("do_formula_enrichment"), Some("false"));
    assert_eq!(request.field("document_timeout"), Some(timeout));
    assert!(
        request.field("pdf_backend").is_none(),
        "PDF backend stays the server default"
    );
    assert!(
        request.field("callbacks").is_none(),
        "callbacks stay disabled"
    );
    assert!(
        request.field("chunking_options").is_none() && request.field("chunking_preset").is_none(),
        "Docling's chunker stays off"
    );
    assert_eq!(request.files.len(), 1);
}

// TC-112, TC-113: the request carries the async file endpoint, the key and the
// options the spec fixes, and only a success result becomes an item.
#[tokio::test]
async fn conversion_request_carries_options_and_key_and_delivers_json() {
    let mock = MockDocling::start(KEY, DoclingBehavior::default()).await;
    let raw = multipart(&[
        Part::text("text/plain; charset=utf-8", "See the attachment.\r\n"),
        Part::file("application/pdf", "offer.pdf", &pdf(1)),
    ]);
    let h = harness(raw, "report@example.test", Some(docling(&mock))).await;
    h.sync().await;

    let posts = mock.posts();
    assert_eq!(posts.len(), 1);
    assert_docling_options(&posts[0], "60");
    assert_eq!(posts[0].files[0].filename, "offer.pdf");
    assert_eq!(posts[0].files[0].content_type, "application/pdf");

    let id = attachment_id(&h.message_id, "offer.pdf");
    let item = h.item(&id).await;
    assert_eq!(item["format"], "application/vnd.docling.document+json");
    assert_eq!(item["role"], "attachment");
    assert_eq!(item["parent"], h.message_id);
    let text = item["text"].as_str().expect("stored document text");
    assert!(text.contains("Converted text."));
    let document: Value = serde_json::from_str(text).expect("stored text is JSON");
    assert_eq!(document["schema_name"], "DoclingDocument");

    // The key is a credential: it is not part of what Hausteich stores.
    assert!(!text.contains(KEY));
    assert!(!h.message().await.to_string().contains(KEY));
}

// TC-114: the wait follows the document kind, and a count that cannot be read
// takes the 20-minute ceiling.
#[tokio::test]
async fn wait_budget_follows_pages_slides_stored_pages_rows_and_ceiling() {
    let mock = MockDocling::start(KEY, DoclingBehavior::default()).await;
    let raw = multipart(&[
        Part::text("text/plain; charset=utf-8", "See the attachments.\r\n"),
        Part::file("application/pdf", "three-pages.pdf", &pdf(3)),
        Part::file(
            "application/vnd.openxmlformats-officedocument.wordprocessingml.document",
            "ten-pages.docx",
            &docx(10),
        ),
        Part::file(
            "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet",
            "rows.xlsx",
            &xlsx(&[100, 600]),
        ),
        Part::file(
            "application/vnd.openxmlformats-officedocument.presentationml.presentation",
            "deck.pptx",
            &pptx(4),
        ),
        Part::file("application/pdf", "broken.pdf", b"not a pdf at all"),
    ]);
    let h = harness(raw, "report@example.test", Some(docling(&mock))).await;
    h.sync().await;

    let posts = mock.posts();
    assert_eq!(posts.len(), 5);
    let timeouts: BTreeMap<String, String> = posts
        .iter()
        .map(|request| {
            (
                request.files[0].filename.clone(),
                request
                    .field("document_timeout")
                    .expect("document_timeout")
                    .to_string(),
            )
        })
        .collect();
    assert_eq!(timeouts["three-pages.pdf"], "90");
    assert_eq!(timeouts["ten-pages.docx"], "300");
    assert_eq!(timeouts["rows.xlsx"], "90");
    assert_eq!(timeouts["deck.pptx"], "120");
    assert_eq!(timeouts["broken.pdf"], "1200");

    let items = h.items().await;
    assert_eq!(items.len(), 6);
    for name in [
        "three-pages.pdf",
        "ten-pages.docx",
        "rows.xlsx",
        "deck.pptx",
        "broken.pdf",
    ] {
        let id = attachment_id(&h.message_id, name);
        assert_eq!(
            items[&id]["format"],
            "application/vnd.docling.document+json"
        );
    }
}

// The converter waits the budget on the request. It does not count pages again:
// three pages would otherwise wait 90 seconds, and this budget is one second.
#[tokio::test]
async fn the_converter_waits_the_budget_it_was_given() {
    let mock = MockDocling::start(
        KEY,
        DoclingBehavior {
            poll_never_finishes: true,
            ..DoclingBehavior::default()
        },
    )
    .await;
    let converter = DoclingConverter::new(&docling(&mock)).expect("converter");
    let bytes = pdf(3);
    let started = Instant::now();
    let converted = converter
        .convert(ConversionRequest {
            kind: ConversionKind::Document,
            name: "three-pages.pdf",
            media_type: "application/pdf",
            bytes: &bytes,
            budget_seconds: 1,
        })
        .await;
    let elapsed = started.elapsed();
    assert!(
        elapsed < Duration::from_secs(30),
        "the converter waited {elapsed:?} instead of the one-second budget"
    );
    assert!(converted.is_none(), "an unfinished task is no document");
    let posts = mock.posts();
    assert_eq!(posts.len(), 1, "the submit was accepted");
    assert_eq!(posts[0].field("document_timeout"), Some("1"));
}

// TC-54: picture data present in the document is gone from what is stored.
#[tokio::test]
async fn picture_data_is_stripped_before_delivery() {
    let mock = MockDocling::start(KEY, DoclingBehavior::default()).await;
    let raw = multipart(&[
        Part::text("text/plain; charset=utf-8", "See the attachment.\r\n"),
        Part::file("application/pdf", "scanned.pdf", &pdf(1)),
    ]);
    let h = harness(raw, "report@example.test", Some(docling(&mock))).await;
    h.sync().await;

    let id = attachment_id(&h.message_id, "scanned.pdf");
    let item = h.item(&id).await;
    let text = item["text"].as_str().expect("stored document text");
    assert!(
        !text.contains("data:image"),
        "picture data is stripped: {text}"
    );
    assert!(!text.contains("UElDVERBVEE"), "picture bytes are stripped");
    assert!(
        !text.contains("UEFHRURBVEE"),
        "page image bytes are stripped"
    );
    let document: Value = serde_json::from_str(text).expect("stored text is JSON");
    assert!(document["pictures"][0].get("image").is_none());
    assert!(document["pages"][0].get("image").is_none());
}

// TC-52: a non-success status creates no item and leaves the part listed.
#[tokio::test]
async fn non_success_status_leaves_the_part_listed() {
    let mock = MockDocling::start(
        KEY,
        DoclingBehavior {
            result_status: "failure".to_string(),
            ..DoclingBehavior::default()
        },
    )
    .await;
    let raw = multipart(&[
        Part::text("text/plain; charset=utf-8", "See the attachment.\r\n"),
        Part::file("application/pdf", "offer.pdf", &pdf(1)),
    ]);
    let h = harness(raw, "report@example.test", Some(docling(&mock))).await;
    h.sync().await;

    let message = h.message().await;
    let entry = h.listed(&message, "offer.pdf");
    assert_eq!(entry["media_type"], "application/pdf");
    let id = attachment_id(&h.message_id, "offer.pdf");
    assert!(!h.items().await.contains_key(&id));
}

// TC-52: an unreachable process creates no item and leaves the part listed.
#[tokio::test]
async fn unreachable_process_leaves_the_part_listed() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind unused port");
    let port = listener.local_addr().expect("unused port").port();
    drop(listener);
    let raw = multipart(&[
        Part::text("text/plain; charset=utf-8", "See the attachment.\r\n"),
        Part::file("application/pdf", "offer.pdf", &pdf(1)),
    ]);
    let h = harness(
        raw,
        "report@example.test",
        Some(DoclingConfig {
            url: format!("http://127.0.0.1:{port}"),
            api_key: KEY.to_string(),
        }),
    )
    .await;
    h.sync().await;

    let message = h.message().await;
    h.listed(&message, "offer.pdf");
    let id = attachment_id(&h.message_id, "offer.pdf");
    assert!(!h.items().await.contains_key(&id));
}

// TC-52, TC-114: the client stops at the same budget it sent, creating no item.
#[tokio::test]
async fn timeout_leaves_the_part_listed() {
    let mock = MockDocling::start(
        KEY,
        DoclingBehavior {
            poll_never_finishes: true,
            ..DoclingBehavior::default()
        },
    )
    .await;
    let raw = multipart(&[
        Part::text("text/plain; charset=utf-8", "See the attachment.\r\n"),
        Part::file("application/pdf", "offer.pdf", &pdf(1)),
    ]);
    let h = harness(raw, "report@example.test", Some(docling(&mock))).await;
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
    let message = h.message().await;
    h.listed(&message, "offer.pdf");
    let id = attachment_id(&h.message_id, "offer.pdf");
    assert!(!h.items().await.contains_key(&id));
}

// TC-104: the same bytes, once delivered, are not sent a second time.
#[tokio::test]
async fn second_sync_of_the_same_bytes_sends_nothing() {
    let mock = MockDocling::start(KEY, DoclingBehavior::default()).await;
    let raw = multipart(&[
        Part::text("text/plain; charset=utf-8", "See the attachment.\r\n"),
        Part::file("application/pdf", "offer.pdf", &pdf(1)),
    ]);
    let h = harness(raw, "report@example.test", Some(docling(&mock))).await;
    h.sync().await;
    assert_eq!(mock.posts().len(), 1);

    h.sync().await;
    assert_eq!(mock.posts().len(), 1, "a second sync sends no conversion");
}

// TC-104: a part with no item is tried again the next time the body is read.
#[tokio::test]
async fn a_later_body_read_retries_a_part_with_no_item() {
    let mock = MockDocling::start(
        KEY,
        DoclingBehavior {
            result_status: "failure".to_string(),
            ..DoclingBehavior::default()
        },
    )
    .await;
    let raw = multipart(&[
        Part::text("text/plain; charset=utf-8", "See the attachment.\r\n"),
        Part::file("application/pdf", "offer.pdf", &pdf(1)),
    ]);
    let h = harness(raw, "report@example.test", Some(docling(&mock))).await;
    h.sync().await;
    let id = attachment_id(&h.message_id, "offer.pdf");
    assert!(!h.items().await.contains_key(&id));

    mock.set_behavior(DoclingBehavior::default());
    h.move_to_archive();
    h.sync().await;
    assert_eq!(mock.posts().len(), 2, "the later body read tried again");
    let item = h.item(&id).await;
    assert_eq!(item["format"], "application/vnd.docling.document+json");
    assert_eq!(item["container"], "Archive");
}

// TC-51, TC-113: text parts pass through, and a standalone picture goes to the
// OCR call asking for text (4.5), never as a document with `to_formats=json`.
#[tokio::test]
async fn text_and_standalone_pictures_are_not_sent_as_documents() {
    let mock = MockDocling::start(KEY, DoclingBehavior::default()).await;
    let raw = multipart(&[
        Part::text("text/plain; charset=utf-8", "See the attachments.\r\n"),
        Part::file("text/plain", "notes.txt", b"already text\n"),
        Part::file("image/png", "photo.png", b"\x89PNG\r\n\x1a\nsynthetic"),
    ]);
    let h = harness(raw, "report@example.test", Some(docling(&mock))).await;
    h.sync().await;

    let posts = mock.posts();
    assert_eq!(posts.len(), 1, "only the picture was sent");
    assert_eq!(posts[0].files[0].filename, "photo.png");
    assert_eq!(
        posts[0].field("to_formats"),
        Some("text"),
        "a picture is read, not converted into a document"
    );
    assert!(
        posts
            .iter()
            .all(|request| request.field("to_formats") != Some("json")),
        "no document conversion was requested"
    );
    let message = h.message().await;
    h.listed(&message, "notes.txt");
    h.listed(&message, "photo.png");
    let items = h.items().await;
    let notes = attachment_id(&h.message_id, "notes.txt");
    assert_eq!(items[&notes]["format"], "text/plain");
    assert!(
        !items.contains_key(&attachment_id(&h.message_id, "photo.png")),
        "the empty reading leaves the picture listed"
    );
}
