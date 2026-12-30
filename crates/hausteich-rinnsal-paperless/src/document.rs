//! One archive document as the item Hausteich receives (REQ-48, REQ-49).
//!
//! The item id is the document id. The archive addresses a document by its id
//! alone: a restored document comes back with the same id, so a redelivery
//! replaces the pond item instead of adding a second one. The version is the
//! document's `modified` time, so a document whose file was replaced arrives
//! again while an unchanged one is recognised without reading its text.

use hausteich_client::ItemPayload;
use hausteich_rinnsal::hash::sha256_hex;
use serde_json::{json, Map};

use crate::client::{locator, tag_names, ArchiveDocument, ArchiveFile, DOCUMENT_TYPE_FIELD};

/// The format every paperless-ngx document is delivered as (REQ-49).
pub const DOCUMENT_FORMAT: &str = "text/plain";

/// The external id of one archive document: its document id.
pub fn item_id(document_id: u64) -> String {
    document_id.to_string()
}

/// The item one archive document becomes. The file is `None` while the document
/// only arrives from the list; its hash is then left out.
///
/// `content_hash` follows REQ-120: `original_checksum` when the archive's value
/// is 64 hex characters, otherwise the SHA-256 of the uploaded file.
pub fn item(
    archive_url: &str,
    document: &ArchiveDocument,
    file: Option<&ArchiveFile>,
) -> ItemPayload {
    let mut fields = Map::new();
    if let Some(name) = document
        .document_type
        .as_ref()
        .and_then(ArchiveDocument::reference_name)
    {
        fields.insert(DOCUMENT_TYPE_FIELD.to_string(), json!(name));
    }
    ItemPayload {
        version: document.modified.clone(),
        format: DOCUMENT_FORMAT.to_string(),
        text: document.content.clone(),
        title: Some(document.title.clone()),
        author: Some(
            document
                .correspondent
                .as_ref()
                .and_then(ArchiveDocument::reference_name)
                .unwrap_or_default(),
        ),
        date: Some(document.created.clone()),
        container: Some(
            document
                .storage_path
                .as_ref()
                .and_then(ArchiveDocument::reference_name)
                .unwrap_or_default(),
        ),
        tags: tag_names(document),
        privacy: None,
        role: None,
        parent: None,
        locator: Some(locator(archive_url, document.id)),
        content_hash: file.map(|file| content_hash(document, file)),
        fields,
    }
}

/// The `content_hash` of one document (REQ-120): the archive's
/// `original_checksum` when that value is 64 hex characters, and otherwise the
/// SHA-256 of the uploaded file. Either value is stored as lowercase hex. The
/// hash is not written back into the archive (REQ-49).
pub fn content_hash(document: &ArchiveDocument, file: &ArchiveFile) -> String {
    match document.original_checksum.as_deref() {
        Some(checksum) if is_sha256_hex(checksum) => checksum.to_ascii_lowercase(),
        _ => sha256_hex(&file.bytes),
    }
}

/// Whether `value` is 64 hex characters, the form the archive's
/// `original_checksum` must have to be used as the hash.
pub(crate) fn is_sha256_hex(value: &str) -> bool {
    value.len() == 64 && value.bytes().all(|byte| byte.is_ascii_hexdigit())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn document() -> ArchiveDocument {
        ArchiveDocument {
            id: 7,
            modified: "2026-03-14T10:26:53Z".to_string(),
            created: "2026-03-01T08:00:00Z".to_string(),
            title: "Heat pump offer".to_string(),
            content: "Quoted reply and signature stay here.".to_string(),
            original_checksum: None,
            correspondent: Some(json!({"id": 2, "name": "Alice"})),
            document_type: Some(json!({"id": 3, "name": "Offer"})),
            storage_path: Some(json!({"id": 4, "name": "Heating"})),
            tags: vec![json!({"id": 5, "name": "house"})],
            custom_fields: Some(json!([{"field": 9, "value": "kept in the archive"}])),
        }
    }

    fn file(bytes: &[u8]) -> ArchiveFile {
        ArchiveFile {
            media_type: "application/pdf".to_string(),
            bytes: bytes.to_vec(),
        }
    }

    #[test]
    fn a_document_maps_onto_its_item() {
        let payload = item("http://paperless.example.test:8000/", &document(), None);
        assert_eq!(payload.version, "2026-03-14T10:26:53Z");
        assert_eq!(payload.format, "text/plain");
        assert_eq!(payload.text, "Quoted reply and signature stay here.");
        assert_eq!(payload.title.as_deref(), Some("Heat pump offer"));
        assert_eq!(payload.author.as_deref(), Some("Alice"));
        assert_eq!(payload.date.as_deref(), Some("2026-03-01T08:00:00Z"));
        assert_eq!(payload.container.as_deref(), Some("Heating"));
        assert_eq!(payload.tags, vec!["house".to_string()]);
        assert_eq!(
            payload.locator.as_deref(),
            Some("http://paperless.example.test:8000/documents/7/")
        );
        assert_eq!(payload.fields["document_type"], json!("Offer"));
        assert_eq!(payload.fields.len(), 1, "the archive's own fields stay put");
        assert!(payload.content_hash.is_none());
    }

    #[test]
    fn missing_references_and_empty_content_are_empty() {
        let mut bare = document();
        bare.content = String::new();
        bare.correspondent = None;
        bare.document_type = None;
        bare.storage_path = None;
        bare.tags = Vec::new();
        let payload = item("http://paperless.example.test:8000", &bare, None);
        assert_eq!(payload.text, "");
        assert_eq!(payload.author.as_deref(), Some(""));
        assert_eq!(payload.container.as_deref(), Some(""));
        assert!(payload.tags.is_empty());
        assert!(payload.fields.is_empty());
    }

    #[test]
    fn a_64_hex_checksum_is_the_hash_and_anything_else_is_not() {
        let file = file(b"%PDF-1.4");
        let mut document = document();
        let upload_hash = sha256_hex(b"%PDF-1.4");

        document.original_checksum = Some("A1".repeat(32));
        assert_eq!(
            content_hash(&document, &file),
            "a1".repeat(32),
            "a 64-hex checksum is stored as lowercase hex"
        );

        document.original_checksum = Some("not-a-checksum".to_string());
        assert_eq!(content_hash(&document, &file), upload_hash);

        document.original_checksum = Some("g".repeat(64));
        assert_eq!(content_hash(&document, &file), upload_hash);

        document.original_checksum = Some("a".repeat(63));
        assert_eq!(content_hash(&document, &file), upload_hash);

        document.original_checksum = Some("ab12".to_string());
        assert_eq!(
            content_hash(&document, &file),
            upload_hash,
            "a checksum that is not 64 hex characters gives way to the upload"
        );

        document.original_checksum = None;
        assert_eq!(content_hash(&document, &file), upload_hash);
    }
}
