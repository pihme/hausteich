//! TC-99 (REQ-99): a PDF or office file in a listed folder is found by its
//! content, no picture data is in the pond, and an image file in the folder is
//! not an item.
//!
//! The conversion process here is a stand-in for Docling. The shared
//! [`Converter`] answer (`ConvertedPart`) carries a format and a text and no
//! bytes; a real Docling answer reaches that trait already stripped of picture
//! data, so the test can pin what a picture file is offered, and what the
//! stored item holds, but not the stripping itself. See the comment on the
//! seam assertion.

mod common;

use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use hausteich_client::{ItemSummary, ProposedSource};
use hausteich_rinnsal::conversion::{
    ConversionFuture, ConversionKind, ConversionRequest, ConvertedPart, Converter,
};
use hausteich_rinnsal::docling::DOCLING_FORMAT;
use hausteich_rinnsal_folder::config::{RinnsalConfig, RootConfig};
use hausteich_rinnsal_folder::rinnsal::Rinnsal;
use hausteich_rinnsal_folder::state::{RinnsalState, StoredSource};
use hausteich_test_pond::TestPond;
use serde_json::{json, Value};

/// The text the stand-in Docling reads off the PDF. It is a plain sentence a
/// reader would write, because the search core is semantic: a query has to sit
/// close enough to the stored chunk to clear the calibrated cutoff (REQ-64),
/// so an invented token as the only content of a one-item corpus is no query
/// this test can use. The sentence occurs nowhere in the file's own bytes, so
/// only the converted text can carry it into the pond.
const CONTENT: &str = "The offer for the heat pump is cheaper than last year.";

/// The query, worded the way a reader would ask for the same thing. It shares
/// its words with [`CONTENT`] but is no substring of it.
const QUERY: &str = "heat pump offer";

/// One part the stand-in Docling was offered.
#[derive(Clone)]
struct Offer {
    kind: ConversionKind,
    name: String,
    media_type: String,
    bytes: Vec<u8>,
}

/// A Docling stand-in that records every request it is offered and answers
/// each document with a Docling document whose text holds [`CONTENT`].
struct RecordingDocling {
    requests: Mutex<Vec<Offer>>,
}

impl RecordingDocling {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            requests: Mutex::new(Vec::new()),
        })
    }

    /// Every part offered so far.
    fn offers(&self) -> Vec<Offer> {
        self.requests.lock().expect("requests lock").clone()
    }
}

impl Converter for RecordingDocling {
    fn convert<'a>(&'a self, request: ConversionRequest<'a>) -> ConversionFuture<'a> {
        self.requests.lock().expect("requests lock").push(Offer {
            kind: request.kind,
            name: request.name.to_string(),
            media_type: request.media_type.to_string(),
            bytes: request.bytes.to_vec(),
        });
        // A Docling document as `document.json_content` carries it: the page's
        // text in `#/body`, plus the page image a real conversion also
        // produces (`image` on a picture, and the page's `page_image`). The
        // text is reachable only through `#/body`'s children, which is how the
        // pond's Docling cutter reads a document, so this is a document the
        // pond indexes rather than JSON it ignores.
        let document = json!({
            "schema_name": "DoclingDocument",
            "version": "1.7.0",
            "name": "report.pdf",
            "body": {
                "self_ref": "#/body",
                "children": [
                    {"$ref": "#/texts/0"},
                    {"$ref": "#/pictures/0"}
                ]
            },
            "texts": [{
                "self_ref": "#/texts/0",
                "label": "text",
                "text": CONTENT,
                "prov": [{"page_no": 1}]
            }],
            "pictures": [{
                "self_ref": "#/pictures/0",
                "label": "picture",
                "image": {"uri": "data:image/png;base64,iVBORw0KGgo="},
                "page_image": {"uri": "data:image/png;base64,iVBORw0KGgo="}
            }],
            "pages": [{
                "page_no": 1,
                "image": {"size": {"width": 1, "height": 1}, "uri": "data:image/png;base64,iVBORw0KGgo="}
            }]
        });
        Box::pin(async move {
            Some(ConvertedPart {
                format: DOCLING_FORMAT.to_string(),
                text: serde_json::to_string(&document).expect("document JSON"),
            })
        })
    }
}

fn config(ts: &TestPond, state_file: PathBuf, fixture: &common::Fixture) -> RinnsalConfig {
    RinnsalConfig {
        computer_name: "laptop".to_string(),
        server_url: ts.base_url(),
        fingerprint: ts.fingerprint(),
        state_file,
        poll_interval_ms: 10,
        sync_interval_secs: 300,
        roots: vec![RootConfig {
            name: "docs".to_string(),
            path: fixture.root(),
        }],
        blacklist: Vec::new(),
        skip_names: Vec::new(),
        // Small, so a file can be over it without 25 MB on disk.
        max_file_bytes: 1024,
        docling: None,
    }
}

async fn approved_source(ts: &TestPond) -> StoredSource {
    let registration = ts
        .client
        .register(
            "folder-laptop",
            &[ProposedSource {
                name: "laptop docs".to_string(),
                kind: "file".to_string(),
            }],
        )
        .await
        .expect("register");
    ts.decide(&registration.registration_id, "approve", &["laptop docs"])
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
        root: "docs".to_string(),
        root_path: String::new(),
        id: source.id,
        name: source.name,
        kind: source.kind,
        token: source.token,
    }
}

async fn search(ts: &TestPond, query: &str) -> Value {
    let response = ts
        .client
        .post_json("/v1/search", &json!({"query": query, "limit": 10}))
        .await
        .expect("search completes");
    assert_eq!(response.status, 200, "search of {query:?}");
    response.json().expect("search JSON")
}

fn hits(body: &Value) -> &[Value] {
    body["hits"].as_array().expect("hits array")
}

fn hit_texts(hit: &Value) -> Vec<String> {
    hit["passages"]
        .as_array()
        .expect("passages array")
        .iter()
        .map(|passage| passage["text"].as_str().expect("passage text").to_string())
        .collect()
}

async fn item(ts: &TestPond, source_id: &str, item_id: &str) -> Value {
    let response = ts
        .client
        .get_item(source_id, item_id)
        .await
        .expect("item read");
    assert_eq!(response.status, 200, "item {item_id} exists");
    response.json().expect("item JSON")
}

// TC-99: a PDF in a listed folder root, with a picture beside it, is delivered
// as its Docling document and found by a query whose words only its converted
// text holds; the picture file becomes no item and is offered to no conversion
// process.
// What the pond holds for the PDF is checked at the item and at the seam. The
// item cannot show the stripping: a real Docling converter removes picture
// data before it answers (`DoclingConverter`), so at this seam the stored text
// is the stand-in's whole answer; a page image would reach the pond, and no
// assertion here claims otherwise. The item checks that no field carries a
// picture, and the seam checks that no picture is offered to a document
// process. The red this test first saw was the content search: a Docling
// document whose text sits outside `#/body` is stored and never indexed, so
// the query found nothing while the stored text held the query's words.
#[tokio::test]
async fn tc_99_a_pdf_is_found_by_its_content_and_the_picture_is_not_an_item() {
    let ts = TestPond::start().await;
    let fixture = common::Fixture::new();
    // A synthetic PDF as the bytes of a real one would arrive; the stand-in
    // Docling does not parse them, so they only need to be a PDF's bytes.
    let pdf_bytes = b"%PDF-1.4\n% synthetic report of the house\n%%EOF\n";
    fixture.write("report.pdf", pdf_bytes);
    // A picture file beside it carries no word, and is no item (REQ-46).
    fixture.write("photo.png", b"\x89PNG\r\n\x1a\n\x00\x00\x00\rIHDR");

    let source = approved_source(&ts).await;
    let state = RinnsalState {
        rinnsal_name: "folder-laptop".to_string(),
        sources: vec![source.clone()],
    };
    let docling = RecordingDocling::new();
    let rinnsal = Rinnsal::with_converter(
        config(&ts, ts.data_dir.join("s.json"), &fixture),
        docling.clone(),
    )
    .expect("rinnsal");
    let report = rinnsal.sync_once(&state).await.expect("sync");
    assert_eq!(report.roots[0].delivered, 1, "the PDF is delivered");

    // The seam: the document process is offered the PDF as a document and is
    // never offered the picture, and the PDF is the only part offered at all.
    // The shared `Converter` answer carries a format and a text and no bytes,
    // so a test cannot show a conversion producing a picture and the Rinnsal
    // dropping it. Real Docling answers are stripped by `DoclingConverter`
    // (`docling.rs`, `strip_picture_data`) before this trait sees them, and a
    // stand-in's answer reaches the pond whole; so this pins what a test can
    // prove at the seam: no picture is ever offered as a document, and a
    // picture file is offered to no process at all. The stripping itself is
    // pinned by the unit tests `picture_data_is_stripped_wherever_it_sits` and
    // `stripping_keeps_keys_that_only_contain_image_or_page_image` in
    // `docling.rs`.
    let offered = docling.offers();
    assert_eq!(offered.len(), 1, "one part is offered");
    assert_eq!(offered[0].kind, ConversionKind::Document);
    assert_eq!(offered[0].name, "report.pdf");
    assert_eq!(offered[0].media_type, "application/pdf");
    assert_eq!(offered[0].bytes, pdf_bytes);
    assert!(
        !offered
            .iter()
            .any(|offer| offer.kind == ConversionKind::Picture),
        "no picture is offered to a process"
    );

    // Found by its content: the sentence is in the converted text only.
    assert!(
        !String::from_utf8_lossy(pdf_bytes).contains(QUERY),
        "the query's words are not in the file's own bytes"
    );
    let found = search(&ts, QUERY).await;
    let stored = item(&ts, &source.id, "report.pdf").await;
    assert!(
        stored["text"]
            .as_str()
            .is_some_and(|text| text.contains(CONTENT)),
        "the stored text is the converted text: {stored}"
    );
    // The pond indexed the converted sentence: the source has a chunk row.
    // This is the one thing the red showed, and the dashboard names it (TC-72).
    let chunk_count = ts.dashboard().await;
    let mark = format!("data-source-id=\"{}\"", source.id);
    let source_row = chunk_count
        .find(&mark)
        .map(|start| &chunk_count[start..])
        .expect("the dashboard lists the source");
    let chunks = source_row
        .find("data-chunk-count=\"")
        .map(|start| &source_row[start + "data-chunk-count=\"".len()..])
        .and_then(|rest| rest.split('"').next())
        .expect("the source row names its chunk count");
    assert_ne!(chunks, "0", "the converted text was indexed: {source_row}");
    let found_hits = hits(&found);
    let hit = found_hits
        .iter()
        .find(|hit| hit["id"] == json!("report.pdf"))
        .unwrap_or_else(|| {
            panic!("expected report.pdf in hits for {QUERY:?}: {found}\nstored item: {stored:?}")
        });
    assert!(
        hit_texts(hit).iter().any(|text| text.contains(CONTENT)),
        "the hit carries the converted sentence as a passage: {hit}"
    );

    // The item: its format is the Docling document, its text is the converted
    // text, and its fields carry the file's size and modification time and
    // nothing else, so no field holds a picture. Picture data in the Docling
    // document's own text is not checked here: none of it is a row of the
    // pond by the time a real Docling answer arrives.
    assert_eq!(stored["format"], json!(DOCLING_FORMAT));
    let fields = stored["fields"].as_object().expect("fields object");
    let mut field_keys: Vec<&str> = fields.keys().map(String::as_str).collect();
    field_keys.sort_unstable();
    assert_eq!(
        field_keys,
        vec!["modified", "size"],
        "no field carries a picture: {fields:?}"
    );
    assert_eq!(fields["size"], json!(pdf_bytes.len()));

    // The picture is no item and is not delivered under its own name.
    let response = ts
        .client
        .get_item(&source.id, "photo.png")
        .await
        .expect("item read");
    assert_eq!(response.status, 404, "photo.png is no item");
    let mut listed: Vec<String> = ts
        .client
        .list_all_items(&source.id)
        .await
        .expect("list items")
        .into_iter()
        .map(|item: ItemSummary| item.id)
        .collect();
    listed.sort();
    assert_eq!(listed, vec!["report.pdf"], "only the PDF is an item");

    // A second sync reads the same bytes once: the picture is still offered
    // nowhere, and the query still finds its one item.
    rinnsal.sync_once(&state).await.expect("second sync");
    assert_eq!(docling.offers().len(), 1, "no part is offered again");
    let again = search(&ts, QUERY).await;
    let mut ids: Vec<&str> = hits(&again)
        .iter()
        .map(|hit| hit["id"].as_str().unwrap_or_default())
        .collect();
    ids.sort_unstable();
    assert_eq!(ids, vec!["report.pdf"], "the query finds one item");
}
