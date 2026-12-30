//! TC-49: one archive document becomes one item with the upload's hash, the
//! extracted text, the references as names, the document address and the
//! document type, and without the archive's own custom fields.

mod common;

use common::{MockDocument, MockPaperless, TOKEN};
use hausteich_rinnsal_paperless::client::{
    locator, Archive, ArchiveDocument, HttpArchive, DOCUMENT_TYPE_FIELD,
};
use hausteich_rinnsal_paperless::document::item;
use hausteich_rinnsal_paperless::hausteich_rinnsal::hash::sha256_hex;
use serde_json::{json, Value};

#[tokio::test]
async fn tc_49_the_listing_is_metadata_only_and_skips_the_trash() {
    let mut trashed = MockDocument::new(9, "In the bin", b"bin".to_vec());
    trashed.trashed = true;
    let paperless = MockPaperless::start(vec![
        MockDocument::new(1, "Heat pump offer", b"%PDF-1.4 one".to_vec()),
        trashed,
        MockDocument::new(2, "Invoice", b"%PDF-1.4 two".to_vec()),
    ])
    .await;
    let archive = HttpArchive::new(&paperless.base_url(), TOKEN).expect("archive");

    let documents = archive.documents().await.expect("listing");
    let ids: Vec<u64> = documents.iter().map(|document| document.id).collect();
    assert_eq!(ids, vec![1, 2], "trash is not listed");
    for listed in &documents {
        let read = archive
            .document(listed.id)
            .await
            .expect("read")
            .expect("visible");
        assert!(
            listed.content.len() <= read.content.len(),
            "the listing carries no more text than the document: {:?}",
            listed.content
        );
    }

    let one = archive
        .document(1)
        .await
        .expect("read")
        .expect("document 1 is visible");
    assert_eq!(one.content, "Extracted text of Heat pump offer.");
    assert_eq!(
        archive.document(9).await.expect("read"),
        None,
        "a trashed document is not visible"
    );

    let requests = paperless.reads();
    assert!(!requests.is_empty());
    for request in &requests {
        if request.path() == "/api/documents/" {
            assert!(
                request.target.contains("truncate_content=true"),
                "the listing never carries the extracted content: {request:?}"
            );
        }
    }
    assert!(paperless.writes().is_empty(), "the archive is only read");
    assert!(
        paperless.unexpected().is_empty(),
        "only the paths the Rinnsal reads: {:?}",
        paperless.unexpected()
    );
}

#[tokio::test]
async fn tc_49_a_document_maps_onto_one_pond_item() {
    let mut mortgage = MockDocument::new(
        7,
        "Mortgage offer",
        b"%PDF-1.4 the upload, not the archive PDF".to_vec(),
    );
    mortgage.content = "Line one.\nLine two.".to_string();
    mortgage.created = "2026-03-01T08:00:00Z".to_string();
    mortgage.modified = "2026-03-14T10:26:53Z".to_string();
    mortgage.correspondent = Some((2, "Alice".to_string()));
    mortgage.document_type = Some((3, "Offer".to_string()));
    mortgage.storage_path = Some((4, "Heating".to_string()));
    mortgage.tags = vec![(5, "house".to_string()), (6, "2026".to_string())];
    mortgage.custom_fields =
        Some(json!([{"field": 10, "value": "stays in the archive"}, {"field": 11, "value": 3}]));
    mortgage.original_checksum = Some("A".repeat(64));

    let mut bare = MockDocument::new(8, "Scanned page", b"%PDF-1.4 unsigned upload".to_vec());
    bare.content = String::new();
    bare.original_checksum = Some("not-64-hex".to_string());

    let paperless = MockPaperless::start(vec![mortgage, bare]).await;
    let archive = HttpArchive::new(&paperless.base_url(), TOKEN).expect("archive");

    let listed = archive.documents().await.expect("listing");
    let document = archive.document(7).await.expect("read").expect("visible");
    let mut listed_without_content = listed[0].clone();
    listed_without_content.content = document.content.clone();
    assert_eq!(
        listed_without_content, document,
        "the listing and the read agree, except the text the listing truncates"
    );
    assert_eq!(
        document.content, "Line one.\nLine two.",
        "the read carries the extracted text"
    );

    let file = archive
        .original(7)
        .await
        .expect("download")
        .expect("the upload is there");
    assert_eq!(file.bytes, b"%PDF-1.4 the upload, not the archive PDF");
    assert_eq!(file.media_type, "application/pdf");

    let payload = item(&paperless.base_url(), &document, Some(&file));
    assert_eq!(payload.version, "2026-03-14T10:26:53Z");
    assert_eq!(payload.format, "text/plain");
    assert_eq!(payload.text, "Line one.\nLine two.");
    assert_eq!(payload.title.as_deref(), Some("Mortgage offer"));
    assert_eq!(payload.author.as_deref(), Some("Alice"));
    assert_eq!(payload.date.as_deref(), Some("2026-03-01T08:00:00Z"));
    assert_eq!(payload.container.as_deref(), Some("Heating"));
    assert_eq!(payload.tags, vec!["house".to_string(), "2026".to_string()]);
    let expected_locator = format!("{}/documents/7/", paperless.base_url());
    assert_eq!(payload.locator.as_deref(), Some(expected_locator.as_str()));
    assert_eq!(
        payload.fields[DOCUMENT_TYPE_FIELD],
        Value::String("Offer".to_string())
    );
    assert_eq!(
        payload.fields.len(),
        1,
        "the archive's own custom fields stay in the archive"
    );
    assert_eq!(
        payload.content_hash.as_deref(),
        Some("a".repeat(64).as_str()),
        "64 hex characters of original_checksum are the hash, stored lowercase"
    );

    // The empty content is still delivered, and a checksum that is not 64 hex
    // characters gives way to the SHA-256 of the upload.
    let listed = archive.document(8).await.expect("read").expect("visible");
    assert_eq!(listed.content, "");
    let upload = archive
        .original(8)
        .await
        .expect("download")
        .expect("upload");
    let payload = item(&paperless.base_url(), &listed, Some(&upload));
    assert_eq!(payload.text, "");
    assert_eq!(payload.author.as_deref(), Some(""));
    assert_eq!(payload.container.as_deref(), Some(""));
    assert!(payload.fields.is_empty());
    assert_eq!(
        payload.content_hash.as_deref(),
        Some(sha256_hex(b"%PDF-1.4 unsigned upload").as_str())
    );

    // Only the documents were downloaded with original=true, and nothing was
    // ever written: the hash is not written back into the archive (REQ-49).
    let downloads: Vec<String> = paperless
        .reads()
        .into_iter()
        .filter(|request| request.path().ends_with("/download/"))
        .map(|request| request.target)
        .collect();
    assert_eq!(
        downloads,
        vec![
            "/api/documents/7/download/?original=true".to_string(),
            "/api/documents/8/download/?original=true".to_string(),
        ]
    );
    assert!(paperless.writes().is_empty(), "only reads");
    assert!(paperless.unexpected().is_empty(), "only known paths");
}

#[tokio::test]
async fn tc_49_a_refused_token_fails_the_archive_read() {
    let paperless = MockPaperless::start(vec![MockDocument::new(1, "A", b"a".to_vec())]).await;
    let archive = HttpArchive::new(&paperless.base_url(), "the-wrong-token").expect("archive");
    let error = archive.documents().await.expect_err("a refused token");
    assert!(
        error.to_string().contains("answered HTTP 401"),
        "the refusal names the status: {error}"
    );
    assert!(
        !error.to_string().contains("the-wrong-token"),
        "the token is not echoed"
    );
    assert_eq!(
        paperless.reads().len(),
        0,
        "the archive served nothing without its token"
    );
}

#[tokio::test]
async fn tc_49_a_subpath_is_prefixed_once() {
    use std::sync::{Arc, Mutex};

    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    let listener = TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind a one-shot archive");
    let addr = listener.local_addr().expect("one-shot archive addr");
    let seen = Arc::new(Mutex::new(String::new()));
    let recorded = Arc::clone(&seen);
    tokio::spawn(async move {
        let (mut socket, _) = listener.accept().await.expect("accept");
        let mut buf = vec![0u8; 2048];
        let read = socket.read(&mut buf).await.expect("read the request");
        let text = String::from_utf8_lossy(&buf[..read]);
        *recorded.lock().expect("request line") = text.lines().next().unwrap_or("").to_string();
        let body = br#"{"count":0,"next":null,"previous":null,"results":[]}"#;
        let head = format!(
            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
            body.len()
        );
        socket.write_all(head.as_bytes()).await.expect("write");
        socket.write_all(body).await.expect("write body");
    });

    let archive = HttpArchive::new(&format!("http://{addr}/subpath"), TOKEN).expect("archive");
    archive.documents().await.expect("an empty listing");
    let line = seen.lock().expect("request line").clone();
    assert!(
        line.starts_with("GET /subpath/api/documents/"),
        "the subpath is the prefix of the API path: {line}"
    );
    assert!(
        !line.contains("/subpath/subpath"),
        "the subpath is added once: {line}"
    );
}

#[test]
fn tc_49_the_locator_is_the_document_address() {
    assert_eq!(
        locator("http://paperless.local:8000", 42),
        "http://paperless.local:8000/documents/42/"
    );
    assert_eq!(
        locator("http://paperless.local:8000/", 42),
        "http://paperless.local:8000/documents/42/"
    );
    assert_eq!(
        locator("https://archive.example.test/paperless", 42),
        "https://archive.example.test/paperless/documents/42/"
    );
}

#[test]
fn tc_49_the_archive_document_reads_the_fields_the_mapping_needs() {
    let value = json!({
        "id": 12,
        "title": "Title",
        "content": "Text",
        "created": "2026-01-01T00:00:00Z",
        "modified": "2026-01-02T00:00:00Z",
        "original_checksum": null,
        "correspondent": null,
        "document_type": {"id": 3, "name": "Offer"},
        "storage_path": null,
        "tags": [],
        "custom_fields": [],
        "an_unread_field": {"anything": true}
    });
    let document = ArchiveDocument::from_json(&value).expect("reads");
    assert_eq!(document.id, 12);
    assert_eq!(document.modified, "2026-01-02T00:00:00Z");
    assert_eq!(document.original_checksum, None);
    assert_eq!(document.correspondent, None);
    assert_eq!(document.storage_path, None);
    let payload = item("http://archive.example.test", &document, None);
    assert!(payload.content_hash.is_none(), "no file, no hash");
    assert_eq!(
        payload.fields[DOCUMENT_TYPE_FIELD],
        Value::String("Offer".to_string())
    );

    let without_id = json!({"title": "No id"});
    assert!(ArchiveDocument::from_json(&without_id).is_err());
}
