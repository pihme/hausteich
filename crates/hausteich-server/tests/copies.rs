//! TC-122, REQ-122: `GET /v1/sources/{source}/items/{id}/copies` lists the
//! items that carry the same original bytes, computed for the request.

mod common;

use common::TestServer;
use hausteich_client::{ApprovedSource, ClientResponse, ProposedSource, RegistrationState};
use serde_json::{json, Value};

async fn approve_source(ts: &TestServer, rinnsal: &str, name: &str, kind: &str) -> ApprovedSource {
    let registration = ts
        .client
        .register(
            rinnsal,
            &[ProposedSource {
                name: name.to_string(),
                kind: kind.to_string(),
            }],
        )
        .await
        .expect("registration succeeds");
    let response = ts
        .client
        .post_form(
            &format!("/admin/registrations/{}", registration.registration_id),
            &[
                ("action", "approve"),
                ("source_0_name", name),
                ("source_0_kind", kind),
            ],
        )
        .await
        .expect("approval request completes");
    assert_eq!(response.status, 303);
    match ts
        .client
        .poll_registration(&registration.registration_id, &registration.secret)
        .await
        .expect("poll succeeds")
    {
        RegistrationState::Approved { sources } => sources.into_iter().next().unwrap(),
        other => panic!("expected approved, got {other:?}"),
    }
}

async fn put_item(
    ts: &TestServer,
    source: &ApprovedSource,
    id: &str,
    body: &Value,
) -> ClientResponse {
    let path = format!("/v1/sources/{}/items/{}", source.id, encode_segment(id));
    let bytes = serde_json::to_vec(body).expect("JSON body serializes");
    ts.client
        .send(
            "PUT",
            &path,
            Some(&source.token),
            Some("application/json"),
            Some(&bytes),
        )
        .await
        .expect("PUT request completes")
}

async fn copies(ts: &TestServer, source_id: &str, id: &str) -> ClientResponse {
    let path = format!(
        "/v1/sources/{source_id}/items/{}/copies",
        encode_segment(id)
    );
    ts.client
        .get(&path)
        .await
        .expect("copies request completes")
}

/// Percent-encodes one path segment, as an external id such as `msg-1/2` needs.
fn encode_segment(segment: &str) -> String {
    let mut encoded = String::with_capacity(segment.len());
    for byte in segment.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'.' | b'_' | b'~') {
            encoded.push(byte as char);
        } else {
            encoded.push_str(&format!("%{byte:02X}"));
        }
    }
    encoded
}

/// The entries of a copies answer as `(source, id)` pairs, sorted so the test
/// does not depend on the order the server picks within a hash.
fn entries(response: &ClientResponse) -> Vec<(String, String)> {
    assert_eq!(response.status, 200, "body: {}", response.text());
    let body: Value = response.json().expect("copies JSON");
    let mut entries: Vec<(String, String)> = body["items"]
        .as_array()
        .expect("items array")
        .iter()
        .map(|entry| {
            (
                entry["source"].as_str().expect("source").to_string(),
                entry["id"].as_str().expect("id").to_string(),
            )
        })
        .collect();
    entries.sort();
    entries
}

async fn get_item(ts: &TestServer, source_id: &str, id: &str) -> Value {
    ts.client
        .get_item(source_id, id)
        .await
        .expect("GET request completes")
        .json()
        .expect("item JSON")
}

// TC-122: the read is open and lists every item with the same `content_hash`
// across sources, including the queried item, each entry with source, kind, id,
// title, locator and parent. An item with no hash returns only itself, and the
// list is not stored on the items.
#[tokio::test]
async fn tc_122_copies_lists_items_with_the_same_content_hash_across_sources() {
    let ts = TestServer::start().await;
    let mailbox = approve_source(&ts, "imap-1", "INBOX", "mail").await;
    let files = approve_source(&ts, "files-1", "Laptop", "file").await;
    let documents = approve_source(&ts, "paperless-1", "Paperless", "document").await;
    let hash = "9f86d081884c7d659a2feaa0c55ad015a3bf4f1b2b0b822cd15d6c15b0f00a08";
    let other = "2cf24dba5fb0a30e26e83b2ac5b9e29e1b161e5c1fa7425e73043362938b9824";

    // One report: the message, its attachment, a folder file and a paperless
    // document, all with the same original bytes.
    let message = json!({
        "version": "INBOX/1",
        "format": "text/plain",
        "text": "The message that carried the report.",
        "title": "Spring offer",
        "content_hash": hash,
        "locator": "imap://INBOX/1"
    });
    assert_eq!(put_item(&ts, &mailbox, "msg-1", &message).await.status, 201);
    let attachment = json!({
        "version": hash,
        "format": "text/plain",
        "text": "The report itself.",
        "title": "offer.txt",
        "role": "attachment",
        "parent": "msg-1",
        "content_hash": hash,
        "locator": "imap://INBOX/1/2"
    });
    assert_eq!(
        put_item(&ts, &mailbox, "msg-1/2", &attachment).await.status,
        201
    );
    let file = json!({
        "version": hash,
        "format": "text/plain",
        "text": "The same report on the laptop.",
        "title": "offer.txt",
        "content_hash": hash,
        "locator": "/home/owner/offer.txt"
    });
    assert_eq!(put_item(&ts, &files, "offer.txt", &file).await.status, 201);
    let document = json!({
        "version": "4217",
        "format": "text/plain",
        "text": "The same report in the archive.",
        "title": "Offer",
        "content_hash": hash,
        "locator": "https://paperless.example/documents/4217"
    });
    assert_eq!(
        put_item(&ts, &documents, "4217", &document).await.status,
        201
    );
    // Decoys: a different hash in the same sources, and an item with no hash.
    let elsewhere = json!({
        "version": "INBOX/2",
        "format": "text/plain",
        "text": "An unrelated message.",
        "title": "Other",
        "content_hash": other,
        "locator": "imap://INBOX/2"
    });
    assert_eq!(
        put_item(&ts, &mailbox, "msg-2", &elsewhere).await.status,
        201
    );
    let unhashed = json!({
        "version": "INBOX/3",
        "format": "text/plain",
        "text": "An item whose hash is not written yet.",
        "title": "Unhashed",
        "locator": "imap://INBOX/3"
    });
    assert_eq!(
        put_item(&ts, &mailbox, "msg-3", &unhashed).await.status,
        201
    );

    // Open: a GET with no token at all.
    let answer = copies(&ts, &mailbox.id, "msg-1").await;
    let mut expected = vec![
        (files.id.clone(), "offer.txt".to_string()),
        (documents.id.clone(), "4217".to_string()),
        (mailbox.id.clone(), "msg-1".to_string()),
        (mailbox.id.clone(), "msg-1/2".to_string()),
    ];
    expected.sort();
    assert_eq!(
        entries(&answer),
        expected,
        "every source with the same hash comes back, including the queried item"
    );

    // Each entry carries source, kind, id, title, locator and parent.
    let body: Value = answer.json().expect("copies JSON");
    let listed = body["items"].as_array().expect("items array");
    let find = |source: &str, id: &str| -> Value {
        listed
            .iter()
            .find(|entry| entry["source"] == source && entry["id"] == id)
            .unwrap_or_else(|| panic!("entry {source}/{id} is listed: {body}"))
            .clone()
    };
    let attachment_entry = find(&mailbox.id, "msg-1/2");
    assert_eq!(attachment_entry["kind"], "mail");
    assert_eq!(attachment_entry["title"], "offer.txt");
    assert_eq!(attachment_entry["locator"], "imap://INBOX/1/2");
    assert_eq!(
        attachment_entry["parent"], "msg-1",
        "the attachment's parent is the message it arrived in"
    );
    let message_entry = find(&mailbox.id, "msg-1");
    assert_eq!(message_entry["kind"], "mail");
    assert_eq!(message_entry["title"], "Spring offer");
    assert_eq!(message_entry["locator"], "imap://INBOX/1");
    assert!(
        message_entry
            .get("parent")
            .map(Value::is_null)
            .unwrap_or(true),
        "a message has no parent: {message_entry}"
    );
    let file_entry = find(&files.id, "offer.txt");
    assert_eq!(file_entry["kind"], "file");
    assert_eq!(file_entry["title"], "offer.txt");
    assert_eq!(file_entry["locator"], "/home/owner/offer.txt");
    let document_entry = find(&documents.id, "4217");
    assert_eq!(document_entry["kind"], "document");
    assert_eq!(document_entry["title"], "Offer");
    assert_eq!(
        document_entry["locator"],
        "https://paperless.example/documents/4217"
    );
    // An entry is a reference, not the item: no text, no stored list.
    assert!(file_entry.get("text").is_none(), "{file_entry}");
    assert!(file_entry.get("content_hash").is_none(), "{file_entry}");

    // Asked about any member, the answer is the same set.
    assert_eq!(
        entries(&copies(&ts, &documents.id, "4217").await),
        entries(&copies(&ts, &mailbox.id, "msg-1").await),
        "the answer does not depend on which copy was asked about"
    );

    // An item with no hash returns only itself.
    assert_eq!(
        entries(&copies(&ts, &mailbox.id, "msg-3").await),
        vec![(mailbox.id.clone(), "msg-3".to_string())]
    );

    // The copies are not stored on the items: the stored items are unchanged.
    let stored = get_item(&ts, &mailbox.id, "msg-1").await;
    assert_eq!(stored["title"], "Spring offer");
    assert!(stored.get("copies").is_none(), "{stored}");
    let stored = get_item(&ts, &files.id, "offer.txt").await;
    assert!(stored.get("copies").is_none(), "{stored}");

    // An item that appears later is listed without rewriting the others.
    let twice = json!({
        "version": "0.7",
        "format": "text/plain",
        "text": "The report, synced a second time.",
        "title": "offer-copy.txt",
        "content_hash": hash,
        "locator": "/home/owner/copies/offer.txt"
    });
    assert_eq!(
        put_item(&ts, &files, "copy/offer.txt", &twice).await.status,
        201
    );
    let listed = entries(&copies(&ts, &mailbox.id, "msg-1").await);
    assert_eq!(listed.len(), 5, "the new copy joins the list: {listed:?}");
    assert!(listed.contains(&(files.id.clone(), "copy/offer.txt".to_string())));
    assert!(
        entries(&copies(&ts, &files.id, "copy/offer.txt").await)
            .contains(&(mailbox.id.clone(), "msg-1".to_string())),
        "the older items are untouched and still answer"
    );

    // Removal leaves the pond: a deleted copy is no longer listed.
    let deleted = ts
        .client
        .delete_item(&documents.id, "4217", &documents.token)
        .await
        .expect("DELETE request completes");
    assert_eq!(deleted.status, 204);
    let listed = entries(&copies(&ts, &mailbox.id, "msg-1").await);
    assert!(
        !listed.contains(&(documents.id.clone(), "4217".to_string())),
        "a removed copy is gone from the list: {listed:?}"
    );

    // The source kind is per source: a document in a folder source is a file.
    let loose = json!({
        "version": "0.9",
        "format": "text/plain",
        "text": "A loose file among documents.",
        "title": "loose.txt",
        "content_hash": hash,
        "locator": "/archive/loose.txt"
    });
    assert_eq!(
        put_item(&ts, &documents, "loose.txt", &loose).await.status,
        201
    );
    let answer: Value = copies(&ts, &documents.id, "loose.txt")
        .await
        .json()
        .expect("copies JSON");
    let loose_entry = answer["items"]
        .as_array()
        .expect("items array")
        .iter()
        .find(|entry| entry["id"] == "loose.txt")
        .expect("loose file listed")
        .clone();
    assert_eq!(
        loose_entry["kind"], "document",
        "the kind is the source's kind: {answer}"
    );
}

// TC-122: an unknown item is a `404`, and the read is open like the other reads.
#[tokio::test]
async fn tc_122_copies_of_an_unknown_item_is_not_found() {
    let ts = TestServer::start().await;
    let mailbox = approve_source(&ts, "imap-1", "INBOX", "mail").await;
    let unknown_item = copies(&ts, &mailbox.id, "msg-missing").await;
    assert_eq!(unknown_item.status, 404, "body: {}", unknown_item.text());
    let unknown_source = copies(&ts, "src_missing", "msg-1").await;
    assert_eq!(
        unknown_source.status,
        404,
        "body: {}",
        unknown_source.text()
    );
}

// TC-120, TC-122: two stored hashes that are the same 64 hex characters,
// ignoring letter case, are copies. The stored text keeps the case it was given.
#[tokio::test]
async fn copies_match_64_hex_characters_ignoring_letter_case() {
    let ts = TestServer::start().await;
    let files = approve_source(&ts, "files-1", "Laptop", "file").await;
    let documents = approve_source(&ts, "paperless-1", "Paperless", "document").await;
    let lower = "9f86d081884c7d659a2feaa0c55ad015a3bf4f1b2b0b822cd15d6c15b0f00a08";
    let upper = "9F86D081884C7D659A2FEAA0C55AD015A3BF4F1B2B0B822CD15D6C15B0F00A08";

    let file = json!({
        "version": lower,
        "format": "text/plain",
        "text": "The report on the laptop.",
        "title": "offer.txt",
        "content_hash": lower
    });
    assert_eq!(put_item(&ts, &files, "offer.txt", &file).await.status, 201);
    let document = json!({
        "version": "4217",
        "format": "text/plain",
        "text": "The same report in the archive.",
        "title": "Offer",
        "content_hash": upper
    });
    assert_eq!(
        put_item(&ts, &documents, "4217", &document).await.status,
        201
    );

    let stored = get_item(&ts, &documents.id, "4217").await;
    assert_eq!(
        stored["content_hash"], upper,
        "the stored hash keeps its letter case"
    );
    let mut expected = vec![
        (documents.id.clone(), "4217".to_string()),
        (files.id.clone(), "offer.txt".to_string()),
    ];
    expected.sort();
    assert_eq!(
        entries(&copies(&ts, &files.id, "offer.txt").await),
        expected
    );
    assert_eq!(entries(&copies(&ts, &documents.id, "4217").await), expected);
}

// TC-120, TC-122: a stored value that is not 64 hex characters stays stored and
// is not a copies key, the same as a missing hash. Another item that stores
// the same text is not a copy.
#[tokio::test]
async fn a_stored_value_that_is_not_64_hex_characters_is_not_a_copies_key() {
    let ts = TestServer::start().await;
    let files = approve_source(&ts, "files-1", "Laptop", "file").await;
    let documents = approve_source(&ts, "paperless-1", "Paperless", "document").await;

    for (source, id) in [(&files, "short.txt"), (&documents, "also-short.txt")] {
        let body = json!({
            "version": "1",
            "format": "text/plain",
            "text": "Not a digest.",
            "title": id,
            "content_hash": "abcd"
        });
        assert_eq!(put_item(&ts, source, id, &body).await.status, 201);
    }
    let stored = get_item(&ts, &files.id, "short.txt").await;
    assert_eq!(stored["content_hash"], "abcd", "a short value stays stored");
    assert_eq!(
        entries(&copies(&ts, &files.id, "short.txt").await),
        vec![(files.id.clone(), "short.txt".to_string())]
    );
    assert_eq!(
        entries(&copies(&ts, &documents.id, "also-short.txt").await),
        vec![(documents.id.clone(), "also-short.txt".to_string())]
    );

    let not_hex = "g".repeat(64);
    for (source, id) in [(&files, "letters.txt"), (&documents, "also-letters.txt")] {
        let body = json!({
            "version": "1",
            "format": "text/plain",
            "text": "Sixty-four letters, not hex.",
            "title": id,
            "content_hash": not_hex
        });
        assert_eq!(put_item(&ts, source, id, &body).await.status, 201);
    }
    let stored = get_item(&ts, &files.id, "letters.txt").await;
    assert_eq!(stored["content_hash"], not_hex);
    assert_eq!(
        entries(&copies(&ts, &files.id, "letters.txt").await),
        vec![(files.id.clone(), "letters.txt".to_string())]
    );
    assert_eq!(
        entries(&copies(&ts, &documents.id, "also-letters.txt").await),
        vec![(documents.id, "also-letters.txt".to_string())]
    );
}
