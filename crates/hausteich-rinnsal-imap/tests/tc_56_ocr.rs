// TC-56, REQ-56: OCR text in a picture inside a document is part of the
// document's text.
//
// Run the whole IMAP sync against the synthetic mailbox and a synthetic
// docling-serve (the one the Docling and picture tests use), send one PDF and
// give the process a document whose text is what it read off a picture. The
// question this file answers is whether that text reaches Hausteich's search
// index. It is here, in the IMAP Rinnsal crate, because the acceptance suite
// (`crates/hausteich-acceptance`) has no synthetic docling-serve and keeps its
// tests offline; everything on the path from the request to the stored item is
// the real code: the real `Rinnsal`, the real `DoclingConverter`, the shared
// conversion queue, the real Hausteich server and its search core. Only the
// Docling process itself is a stand-in.

mod common;

use std::collections::BTreeMap;
use std::time::Duration;

use common::{DoclingBehavior, MockDocling};
use hausteich_client::ItemSummary;
use hausteich_mock_imap::{MockImapServer, MockMailbox, MockMessage};
use hausteich_rinnsal::DoclingConfig;
use hausteich_rinnsal_imap::config::{MailboxConfig, RinnsalConfig};
use hausteich_rinnsal_imap::rinnsal::Rinnsal;
use hausteich_rinnsal_imap::state::{RinnsalState, StoredSource};
use hausteich_test_pond::TestPond;
use serde_json::{json, Value};

const KEY: &str = "synthetic-ocr-key";

/// The phrase that appears only in the picture inside the document.
const OCR_PHRASE: &str = "sextant";

/// A message with one PDF attachment and no body text, so the phrase can only
/// come from the document.
fn message_with_pdf(pdf: &[u8]) -> Vec<u8> {
    let mut wrapped = String::new();
    let payload = base64(pdf);
    for chunk in payload.as_bytes().chunks(76) {
        wrapped.push_str(std::str::from_utf8(chunk).expect("base64 is ASCII"));
        wrapped.push_str("\r\n");
    }
    let boundary = "tc56-boundary";
    format!(
        "From: Alice <alice@example.test>\r\n\
         To: bob@example.test\r\n\
         Date: Sat, 14 Mar 2026 10:26:53 +0100\r\n\
         Subject: Scanned plan\r\n\
         Message-ID: <plan@example.test>\r\n\
         MIME-Version: 1.0\r\n\
         Content-Type: multipart/mixed; boundary=\"{boundary}\"\r\n\
         \r\n\
         --{boundary}\r\n\
         Content-Type: application/pdf; name=\"plan.pdf\"\r\n\
         Content-Disposition: attachment; filename=\"plan.pdf\"\r\n\
         Content-Transfer-Encoding: base64\r\n\
         \r\n\
         {wrapped}\r\n\
         --{boundary}--\r\n"
    )
    .into_bytes()
}

/// Standard base64, so the fixture needs no dev-dependency.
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

/// A minimal valid single-page PDF.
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

/// What docling-serve answers with `do_ocr=true`: the picture's words are part
/// of the document's text, as a `paragraph` the real process emits next to the
/// text it read directly.
fn document_reading_the_picture() -> DoclingBehavior {
    DoclingBehavior {
        json_content: json!({
            "schema_name": "DoclingDocument",
            "version": "1.10.0",
            "name": "plan",
            "body": {
                "self_ref": "#/body",
                "children": [{"$ref": "#/texts/0"}]
            },
            "texts": [{
                "self_ref": "#/texts/0",
                "label": "paragraph",
                "text": format!("Plan of the garden, with a {OCR_PHRASE} sketched on it.")
            }],
            "pictures": [],
            "pages": []
        }),
        ..DoclingBehavior::default()
    }
}

async fn approved_source(ts: &TestPond) -> StoredSource {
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
    ts.decide(&registration.registration_id, "approve", &["Personal"])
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

struct Harness {
    ts: TestPond,
    imap: MockImapServer,
    rinnsal: Rinnsal,
    source: StoredSource,
    state: RinnsalState,
}

async fn harness(raw: Vec<u8>, mock: &MockDocling) -> Harness {
    let ts = TestPond::start().await;
    let mut mail = BTreeMap::new();
    mail.insert(
        "INBOX".to_string(),
        MockMailbox::new(vec![MockMessage::new(1, &["\\Seen"], raw)]),
    );
    let imap = MockImapServer::start(mail).await;
    let source = approved_source(&ts).await;
    let state = RinnsalState {
        rinnsal_name: "imap-home".to_string(),
        sources: vec![source.clone()],
    };
    let rinnsal = Rinnsal::new(RinnsalConfig {
        server_url: ts.base_url(),
        fingerprint: ts.fingerprint(),
        rinnsal_name: "imap-home".to_string(),
        state_file: ts.data_dir.join("state.json"),
        poll_interval_ms: 10,
        sync_interval_secs: 300,
        mailboxes: vec![MailboxConfig {
            name: "Personal".to_string(),
            host: "127.0.0.1".to_string(),
            port: imap.port(),
            tls: false,
            username: "alice@example.test".to_string(),
            password: "synthetic-password".to_string(),
            folders: vec!["INBOX".to_string()],
        }],
        docling: Some(DoclingConfig {
            url: mock.base_url(),
            api_key: KEY.to_string(),
        }),
    })
    .expect("rinnsal");
    Harness {
        ts,
        imap,
        rinnsal,
        source,
        state,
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

    async fn items(&self) -> Vec<Value> {
        let mut items = Vec::new();
        for summary in self.summaries().await {
            items.push(
                self.ts
                    .client
                    .get(&format!(
                        "/v1/sources/{}/items/{}",
                        self.source.id, summary.id
                    ))
                    .await
                    .expect("get item")
                    .json::<Value>()
                    .expect("item JSON"),
            );
        }
        items
    }

    async fn search(&self, query: &str) -> Value {
        self.ts
            .client
            .post_json("/v1/search", &json!({"query": query, "limit": 10}))
            .await
            .expect("search request completes")
            .json()
            .expect("search JSON")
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
}

// TC-56: a phrase that only the OCR read off a picture inside the PDF is
// searchable, and it is searchable as the document's own text.
#[tokio::test]
async fn tc_56_picture_text_inside_a_document_is_searchable() {
    let mock = MockDocling::start(KEY, document_reading_the_picture()).await;
    let pdf = pdf_one_page();
    let h = harness(message_with_pdf(&pdf), &mock).await;
    h.sync().await;

    // The document was converted with OCR on, as a document, not as a picture.
    let posts = mock.posts();
    assert_eq!(posts.len(), 1, "one conversion for the one PDF");
    assert_eq!(posts[0].field("do_ocr"), Some("true"));
    assert_eq!(posts[0].field("to_formats"), Some("json"));
    assert_eq!(posts[0].files[0].filename, "plan.pdf");

    // The document became an item whose stored text carries the reading.
    let items = h.items().await;
    let document = items
        .iter()
        .find(|item| item["role"] == "attachment")
        .unwrap_or_else(|| panic!("the PDF became an item: {items:#?}"));
    assert_eq!(document["format"], "application/vnd.docling.document+json");
    let stored_text = document["text"].as_str().expect("stored document text");
    assert!(
        stored_text.contains(OCR_PHRASE),
        "the stored document text carries the OCR reading: {stored_text}"
    );
    // The message itself never mentions the phrase: the only place it exists
    // is the picture inside the document.
    let message = items
        .iter()
        .find(|item| item["role"].is_null())
        .unwrap_or_else(|| panic!("the message is an item: {items:#?}"));
    assert!(
        !message["text"]
            .as_str()
            .expect("message text")
            .contains(OCR_PHRASE),
        "the phrase exists only in the picture"
    );

    let search = h.search(OCR_PHRASE).await;
    let hits = search["hits"].as_array().expect("hits");
    let hit = hits
        .iter()
        .find(|hit| hit["id"] == document["id"])
        .unwrap_or_else(|| panic!("search finds the document by the picture's text: {search}"));
    let passages = hit["passages"].as_array().expect("passages");
    assert!(
        passages.iter().any(|passage| passage["text"]
            .as_str()
            .is_some_and(|text| text.contains(OCR_PHRASE))),
        "a passage of the document carries the phrase: {hit}"
    );

    // The original of the document, with its pictures, comes back through the
    // Rinnsal byte-identical. The bytes are compared against the PDF the
    // mailbox held, not against anything Hausteich stored.
    let service = tokio::spawn({
        let rinnsal = h.rinnsal.clone();
        let state = h.state.clone();
        async move { rinnsal.serve_fetches(&state).await }
    });
    h.ts.wait_for_online(&h.source.id, true, Duration::from_secs(5))
        .await;
    let document_id = document["id"].as_str().expect("document id");
    let original = h.original(document_id).await;
    assert_eq!(original.status, 200, "{}", original.text());
    assert_eq!(original.content_type.as_deref(), Some("application/pdf"));
    assert_eq!(
        original.body, pdf,
        "the fetched original is the document exactly, pictures included"
    );
    service.abort();
    let _ = service.await;
}
