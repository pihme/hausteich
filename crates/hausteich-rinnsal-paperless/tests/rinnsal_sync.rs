//! TC-47, TC-48, TC-49: the paperless-ngx Rinnsal against a real Hausteich
//! server and a synthetic archive on `127.0.0.1`.
//!
//! The archive is an HTTP stand-in: it checks the token, records every request,
//! and fails a test on a path it was not asked to serve, so nothing here
//! reaches a real archive or a real token.

mod common;

use std::path::PathBuf;
use std::time::Duration;

use common::{MockDocument, MockPaperless, TOKEN};
use hausteich_client::{ItemSummary, ProposedSource};
use hausteich_rinnsal_paperless::config::{PaperlessConfig, RinnsalConfig};
use hausteich_rinnsal_paperless::hausteich_rinnsal::hash::sha256_hex;
use hausteich_rinnsal_paperless::rinnsal::{
    RegistrationDecision, Rinnsal, RinnsalError, SyncReport,
};
use hausteich_rinnsal_paperless::state::{RinnsalState, StoredSource};
use hausteich_test_pond::TestPond;
use serde_json::{json, Value};

fn config(ts: &TestPond, paperless: &MockPaperless) -> RinnsalConfig {
    RinnsalConfig {
        server_url: ts.base_url(),
        fingerprint: ts.fingerprint(),
        rinnsal_name: "paperless".to_string(),
        state_file: ts.data_dir.join("state").join("paperless.json"),
        poll_interval_ms: 10,
        sync_interval_secs: 300,
        paperless: PaperlessConfig {
            url: paperless.base_url(),
            token: TOKEN.to_string(),
        },
    }
}

/// Registers the Rinnsal and approves it in the admin UI, as the owner does.
async fn registered(ts: &TestPond, config: &RinnsalConfig) -> RinnsalState {
    let rinnsal = Rinnsal::new(config.clone()).expect("rinnsal");
    let pending =
        tokio::spawn(async move { rinnsal.load_or_register(Duration::from_millis(10)).await });
    let registration_id = ts.wait_for_pending_registration().await;
    ts.decide(&registration_id, "approve", &["paperless"]).await;
    match tokio::time::timeout(Duration::from_secs(5), pending)
        .await
        .expect("registration finishes")
        .expect("task succeeds")
        .expect("registration")
    {
        RegistrationDecision::Approved(state) => state,
        RegistrationDecision::Denied => panic!("the owner approved"),
    }
}

/// Writes a state file that holds one already-approved source, so a test can
/// drive a source it poses as itself.
fn write_state(config: &RinnsalConfig, source: StoredSource) -> RinnsalState {
    let state = RinnsalState {
        rinnsal_name: config.rinnsal_name.clone(),
        sources: vec![source],
    };
    state.save(&config.state_file).expect("state saves");
    state
}

async fn pond_items(ts: &TestPond, source_id: &str) -> Vec<ItemSummary> {
    ts.client
        .list_all_items(source_id)
        .await
        .expect("pond item list")
}

async fn stored_item(ts: &TestPond, source_id: &str, item_id: &str) -> Value {
    let response = ts
        .client
        .get_item(source_id, item_id)
        .await
        .expect("item read");
    assert_eq!(response.status, 200, "body: {}", response.text());
    response.json().expect("item JSON")
}

// TC-47, TC-48, TC-49: one process proposes one source of kind document, the
// owner approves, the approved source and its token are kept, and the first
// sync delivers every visible document with its fields, its locator and the
// upload's hash. A second sync writes nothing.
#[tokio::test]
async fn tc_47_tc_48_tc_49_register_one_document_source_and_deliver() {
    let ts = TestPond::start().await;
    let mut invoice = MockDocument::new(2, "Invoice 2026-03", b"%PDF-1.4 invoice".to_vec());
    invoice.original_checksum = Some("b".repeat(64));
    let mut trashed = MockDocument::new(3, "In the bin", b"%PDF-1.4 bin".to_vec());
    trashed.trashed = true;
    let paperless = MockPaperless::start(vec![
        MockDocument::new(1, "Heat pump offer", b"%PDF-1.4 offer".to_vec()),
        invoice,
        trashed,
    ])
    .await;
    let config = config(&ts, &paperless);

    let rinnsal = Rinnsal::new(config.clone()).expect("rinnsal");
    let pending =
        tokio::spawn(async move { rinnsal.load_or_register(Duration::from_millis(10)).await });
    let registration_id = ts.wait_for_pending_registration().await;
    ts.decide(&registration_id, "approve", &["paperless"]).await;
    let state = match tokio::time::timeout(Duration::from_secs(5), pending)
        .await
        .expect("registration finishes")
        .expect("task succeeds")
        .expect("registration")
    {
        RegistrationDecision::Approved(state) => state,
        RegistrationDecision::Denied => panic!("the owner approved"),
    };

    // One source, of kind document, named from the config, with its token.
    assert_eq!(state.sources.len(), 1, "one source");
    let source = &state.sources[0];
    assert_eq!(source.kind, "document");
    assert_eq!(source.name, "paperless");
    assert!(!source.token.is_empty());
    assert!(
        !format!("{state:?}").contains(&source.token),
        "the token is redacted"
    );
    let saved = RinnsalState::load(&config.state_file)
        .expect("state loads")
        .expect("state written");
    assert_eq!(&saved.sources[0], source);

    let rinnsal = Rinnsal::new(config.clone()).expect("rinnsal");
    let report = rinnsal.sync_once(&state).await.expect("sync");
    assert_eq!(
        report,
        SyncReport {
            documents: 2,
            delivered: 2,
            deleted: 0,
            unchanged: 0,
        }
    );
    let mut ids: Vec<String> = pond_items(&ts, &source.id)
        .await
        .iter()
        .map(|item| item.id.clone())
        .collect();
    ids.sort();
    assert_eq!(ids, vec!["1".to_string(), "2".to_string()], "trash skipped");

    let offer = stored_item(&ts, &source.id, "1").await;
    assert_eq!(offer["version"], json!("2026-03-01T10:26:53Z"));
    assert_eq!(offer["format"], json!("text/plain"));
    assert_eq!(offer["text"], json!("Extracted text of Heat pump offer."));
    assert_eq!(offer["title"], json!("Heat pump offer"));
    assert_eq!(offer["date"], json!("2026-03-01T08:00:00Z"));
    assert_eq!(
        offer["locator"],
        json!(format!("{}/documents/1/", paperless.base_url()))
    );
    assert_eq!(offer["content_hash"], json!(sha256_hex(b"%PDF-1.4 offer")));

    let stored_invoice = stored_item(&ts, &source.id, "2").await;
    assert_eq!(
        stored_invoice["content_hash"],
        json!("b".repeat(64)),
        "original_checksum is the hash when it is 64 hex characters"
    );

    // A second sync with no archive change writes nothing and delivers nothing.
    let marker = ts.last_item_change(&source.id).await;
    let report = rinnsal.sync_once(&state).await.expect("second sync");
    assert_eq!(
        report,
        SyncReport {
            documents: 2,
            delivered: 0,
            deleted: 0,
            unchanged: 2,
        }
    );
    assert_eq!(ts.last_item_change(&source.id).await, marker);

    // The archive was only read, with the token, and only through the three
    // reads: no write, and no path the archive does not have.
    assert!(paperless.writes().is_empty(), "the Rinnsal only reads");
    assert!(
        paperless.unexpected().is_empty(),
        "only the paths the Rinnsal reads: {:?}",
        paperless.unexpected()
    );
    let token_header = format!("Token {TOKEN}");
    assert!(
        paperless
            .reads()
            .iter()
            .all(|request| request.authorization.as_deref() == Some(token_header.as_str())),
        "every archive read authenticates with the token"
    );
}

// TC-48: the version is the document's modification time, so a replaced file
// replaces its pond item, and one item per document id is kept.
#[tokio::test]
async fn tc_48_the_version_is_the_modification_time_and_one_item_per_id() {
    let ts = TestPond::start().await;
    let paperless =
        MockPaperless::start(vec![MockDocument::new(1, "Offer", b"%PDF-1.4 v1".to_vec())]).await;
    let config = config(&ts, &paperless);
    let state = registered(&ts, &config).await;
    let rinnsal = Rinnsal::new(config.clone()).expect("rinnsal");
    let source_id = state.sources[0].id.clone();

    rinnsal.sync_once(&state).await.expect("first sync");
    let first = stored_item(&ts, &source_id, "1").await;
    assert_eq!(first["version"], json!("2026-03-01T10:26:53Z"));

    paperless.replace(1, b"%PDF-1.4 v2".to_vec(), "2026-04-02T11:00:00Z");
    let report = rinnsal.sync_once(&state).await.expect("second sync");
    assert_eq!(report.delivered, 1);
    let items = pond_items(&ts, &source_id).await;
    assert_eq!(items.len(), 1, "one item per document id");
    let second = stored_item(&ts, &source_id, "1").await;
    assert_eq!(second["version"], json!("2026-04-02T11:00:00Z"));
    assert_eq!(second["content_hash"], json!(sha256_hex(b"%PDF-1.4 v2")));
    assert!(paperless.writes().is_empty());
}

// TC-48: a document that leaves the visible list is deleted from the pond, and
// a document restored from the trash is delivered again.
#[tokio::test]
async fn tc_48_trash_deletes_and_restore_delivers_again() {
    let ts = TestPond::start().await;
    let paperless = MockPaperless::start(vec![
        MockDocument::new(1, "Kept", b"%PDF-1.4 kept".to_vec()),
        MockDocument::new(2, "Trashed", b"%PDF-1.4 trashed".to_vec()),
    ])
    .await;
    let config = config(&ts, &paperless);
    let state = registered(&ts, &config).await;
    let rinnsal = Rinnsal::new(config.clone()).expect("rinnsal");
    let source_id = state.sources[0].id.clone();

    rinnsal.sync_once(&state).await.expect("first sync");
    assert_eq!(pond_items(&ts, &source_id).await.len(), 2);

    paperless.trash(2);
    let report = rinnsal.sync_once(&state).await.expect("sync after trash");
    assert_eq!(report.documents, 1, "the trash is not listed");
    assert_eq!(report.deleted, 1);
    let items = pond_items(&ts, &source_id).await;
    assert_eq!(items.len(), 1);
    assert_eq!(
        items[0].id, "1",
        "the trashed document is gone from the pond"
    );

    // The pond no longer holds the trashed document at all.
    let gone = ts
        .client
        .get_item(&source_id, "2")
        .await
        .expect("item read");
    assert_eq!(
        gone.status,
        404,
        "the trashed item is gone: {}",
        gone.text()
    );

    // Restored, it is delivered again. The archive stamps the restore, so the
    // version it comes back with is the one the archive now holds.
    paperless.restore(2);
    paperless.update(2, |document| {
        document.modified = "2026-05-01T09:00:00Z".to_string()
    });
    let report = rinnsal.sync_once(&state).await.expect("sync after restore");
    assert_eq!(report.delivered, 1, "a restored document arrives again");
    let mut ids: Vec<String> = pond_items(&ts, &source_id)
        .await
        .iter()
        .map(|item| item.id.clone())
        .collect();
    ids.sort();
    assert_eq!(ids, vec!["1".to_string(), "2".to_string()]);
    let restored = stored_item(&ts, &source_id, "2").await;
    assert_eq!(restored["title"], json!("Trashed"));
    assert_eq!(
        restored["version"],
        json!("2026-05-01T09:00:00Z"),
        "the restored item carries the archive's current version"
    );

    // A second restore sync is quiet: the same id and version are recognised.
    let report = rinnsal.sync_once(&state).await.expect("quiet sync");
    assert_eq!(report.unchanged, 2);
    assert_eq!(report.delivered, 0);
    assert!(paperless.writes().is_empty());
    assert!(paperless.unexpected().is_empty());
}

// TC-120, TC-49: a checksum that is not 64 hex characters gives the SHA-256 of
// the upload, and the hash is not written back: the archive sees reads only.
#[tokio::test]
async fn tc_120_the_hash_falls_back_to_the_upload_and_is_not_written_back() {
    let ts = TestPond::start().await;
    let mut document = MockDocument::new(4, "Upload signed elsewhere", b"%PDF-1.4 bytes".to_vec());
    document.original_checksum = Some("5f2a".to_string());
    let paperless = MockPaperless::start(vec![document]).await;
    let config = config(&ts, &paperless);
    let state = registered(&ts, &config).await;
    let rinnsal = Rinnsal::new(config.clone()).expect("rinnsal");

    rinnsal.sync_once(&state).await.expect("sync");
    let item = stored_item(&ts, &state.sources[0].id, "4").await;
    assert_eq!(item["content_hash"], json!(sha256_hex(b"%PDF-1.4 bytes")));

    // The next sync leaves the archive's checksum alone: it is read again as it
    // is, and the stored hash is recognised as what the sync computes.
    let report = rinnsal.sync_once(&state).await.expect("second sync");
    assert_eq!(report.unchanged, 1);
    assert!(paperless.writes().is_empty(), "no write back");
    assert!(paperless
        .requests()
        .iter()
        .all(|request| request.method == "GET"));
    assert_eq!(
        paperless.document(4).original_checksum.as_deref(),
        Some("5f2a"),
        "the archive's checksum is unchanged"
    );
}

// TC-49: a 404 for one referenced id (correspondent, document type, storage
// path or tag) does not fail the sync. That reference has no name. The
// document that carried it is still delivered, and so are the others.
#[tokio::test]
async fn tc_49_a_dangling_reference_is_empty_and_does_not_fail_the_sync() {
    let ts = TestPond::start().await;
    let mut kept = MockDocument::new(1, "Kept", b"%PDF-1.4 kept".to_vec());
    kept.correspondent = Some((2, "Alice".to_string()));
    kept.document_type = Some((3, "Invoice".to_string()));
    kept.storage_path = Some((4, "Heating".to_string()));
    kept.tags = vec![(5, "house".to_string())];

    let mut dangling = MockDocument::new(2, "Dangling", b"%PDF-1.4 dangling".to_vec());
    dangling.dangling_correspondent = Some(20);
    dangling.dangling_document_type = Some(30);
    dangling.dangling_storage_path = Some(40);
    dangling.tags = vec![(5, "house".to_string())];
    dangling.dangling_tags = vec![99];

    let paperless = MockPaperless::start(vec![kept, dangling]).await;
    let config = config(&ts, &paperless);
    let state = registered(&ts, &config).await;
    let rinnsal = Rinnsal::new(config).expect("rinnsal");
    let source_id = state.sources[0].id.clone();

    let report = rinnsal
        .sync_once(&state)
        .await
        .expect("a 404 for one referenced id does not fail the sync");
    assert_eq!(
        report,
        SyncReport {
            documents: 2,
            delivered: 2,
            deleted: 0,
            unchanged: 0,
        }
    );

    let mut ids: Vec<String> = pond_items(&ts, &source_id)
        .await
        .iter()
        .map(|item| item.id.clone())
        .collect();
    ids.sort();
    assert_eq!(ids, vec!["1".to_string(), "2".to_string()]);

    let kept_item = stored_item(&ts, &source_id, "1").await;
    assert_eq!(kept_item["author"], json!("Alice"));
    assert_eq!(kept_item["container"], json!("Heating"));
    assert_eq!(kept_item["tags"], json!(["house"]));
    assert_eq!(kept_item["fields"]["document_type"], json!("Invoice"));

    let delivered = stored_item(&ts, &source_id, "2").await;
    assert_eq!(delivered["title"], json!("Dangling"));
    assert_eq!(
        delivered["text"],
        json!("Extracted text of Dangling."),
        "the document that carried the dangling ids is still delivered"
    );
    assert_eq!(
        delivered["author"],
        json!(""),
        "a missing correspondent has no name"
    );
    assert_eq!(
        delivered["container"],
        json!(""),
        "a missing storage path has no name"
    );
    assert_eq!(
        delivered["tags"],
        json!(["house"]),
        "a missing tag has no name and the tag that resolved stays"
    );
    assert!(
        delivered["fields"].get("document_type").is_none(),
        "a missing document type has no name: {}",
        delivered["fields"]
    );
    assert!(paperless.writes().is_empty(), "the archive is only read");
    assert!(
        paperless.unexpected().is_empty(),
        "a dangling reference is a path the Rinnsal reads: {:?}",
        paperless.unexpected()
    );
}

// TC-49: renaming or deleting a correspondent, tag, storage path or document
// type delivers the stored item again. The archive leaves `modified` as it is.
#[tokio::test]
async fn tc_49_a_renamed_or_deleted_name_is_delivered_again() {
    let ts = TestPond::start().await;
    let mut document = MockDocument::new(1, "Jahresabrechnung", b"%PDF-1.4 abrechnung".to_vec());
    document.original_checksum = Some("ab".repeat(32));
    document.correspondent = Some((2, "Stadtwerke Leipzig".to_string()));
    document.document_type = Some((3, "Rechnung".to_string()));
    document.storage_path = Some((4, "Wohnung/Heizung".to_string()));
    document.tags = vec![
        (5, "energie".to_string()),
        (6, "prüfen".to_string()),
        (7, "wird-geloescht".to_string()),
    ];
    let paperless = MockPaperless::start(vec![document]).await;
    let config = config(&ts, &paperless);
    let state = registered(&ts, &config).await;
    let rinnsal = Rinnsal::new(config).expect("rinnsal");
    let source_id = state.sources[0].id.clone();

    let report = rinnsal.sync_once(&state).await.expect("first sync");
    assert_eq!(
        report,
        SyncReport {
            documents: 1,
            delivered: 1,
            deleted: 0,
            unchanged: 0,
        }
    );
    let stored = stored_item(&ts, &source_id, "1").await;
    assert_eq!(stored["version"], json!("2026-03-01T10:26:53Z"));
    assert_eq!(stored["author"], json!("Stadtwerke Leipzig"));
    assert_eq!(stored["container"], json!("Wohnung/Heizung"));
    assert_eq!(
        stored["tags"],
        json!(["energie", "prüfen", "wird-geloescht"])
    );
    assert_eq!(stored["fields"]["document_type"], json!("Rechnung"));
    assert_eq!(stored["content_hash"], json!("ab".repeat(32)));

    // The archive renames every name and does not touch `modified`.
    paperless.update(1, |document| {
        document.correspondent = Some((2, "Stadtwerke neu".to_string()));
        document.document_type = Some((3, "Rechnung neu".to_string()));
        document.storage_path = Some((4, "Wohnung/Heizung neu".to_string()));
        document.tags = vec![
            (5, "Energie neu".to_string()),
            (6, "prüfen".to_string()),
            (7, "wird-geloescht".to_string()),
        ];
    });
    assert_eq!(
        paperless.document(1).modified,
        "2026-03-01T10:26:53Z",
        "a renamed name does not change modified"
    );
    let report = rinnsal.sync_once(&state).await.expect("sync after rename");
    assert_eq!(
        report,
        SyncReport {
            documents: 1,
            delivered: 1,
            deleted: 0,
            unchanged: 0,
        },
        "a renamed name is delivered again"
    );
    let renamed = stored_item(&ts, &source_id, "1").await;
    assert_eq!(renamed["version"], json!("2026-03-01T10:26:53Z"));
    assert_eq!(renamed["author"], json!("Stadtwerke neu"));
    assert_eq!(renamed["container"], json!("Wohnung/Heizung neu"));
    assert_eq!(
        renamed["tags"],
        json!(["Energie neu", "prüfen", "wird-geloescht"])
    );
    assert_eq!(renamed["fields"]["document_type"], json!("Rechnung neu"));

    // The correspondent, the storage path, the document type and the tag
    // `wird-geloescht` are gone. `modified` stays.
    paperless.update(1, |document| {
        document.correspondent = None;
        document.document_type = None;
        document.storage_path = None;
        document.tags = vec![(5, "Energie neu".to_string()), (6, "prüfen".to_string())];
    });
    assert_eq!(paperless.document(1).modified, "2026-03-01T10:26:53Z");
    let report = rinnsal.sync_once(&state).await.expect("sync after delete");
    assert_eq!(
        report,
        SyncReport {
            documents: 1,
            delivered: 1,
            deleted: 0,
            unchanged: 0,
        },
        "a deleted name is delivered again"
    );
    let deleted = stored_item(&ts, &source_id, "1").await;
    assert_eq!(deleted["version"], json!("2026-03-01T10:26:53Z"));
    assert_eq!(
        deleted["author"],
        json!(""),
        "a deleted correspondent is an empty author"
    );
    assert_eq!(
        deleted["container"],
        json!(""),
        "a deleted storage path is an empty container"
    );
    assert_eq!(
        deleted["tags"],
        json!(["Energie neu", "prüfen"]),
        "a deleted tag is gone and the others stay in archive order"
    );
    assert!(
        deleted["fields"].get("document_type").is_none(),
        "a deleted document type is absent: {}",
        deleted["fields"]
    );

    let report = rinnsal
        .sync_once(&state)
        .await
        .expect("sync with no further name change");
    assert_eq!(
        report,
        SyncReport {
            documents: 1,
            delivered: 0,
            deleted: 0,
            unchanged: 1,
        }
    );
    let quiet = stored_item(&ts, &source_id, "1").await;
    assert_eq!(quiet["author"], json!(""));
    assert_eq!(quiet["container"], json!(""));
    assert_eq!(quiet["tags"], json!(["Energie neu", "prüfen"]));
    assert!(quiet["fields"].get("document_type").is_none());
    assert!(paperless.writes().is_empty(), "the archive is only read");
    assert!(
        paperless.unexpected().is_empty(),
        "only the paths the Rinnsal reads: {:?}",
        paperless.unexpected()
    );
}

// TC-49: after `paperless.url` changes, every stored document uses the new
// base, including one whose `modified` did not change. A changed document and
// a new document already receive the new URL. The next sync with the same URL
// leaves that unchanged document alone. The archive sees no writes.
#[tokio::test]
async fn tc_49_a_changed_archive_url_replaces_every_stored_locator() {
    let ts = TestPond::start().await;
    let mut kept = MockDocument::new(1, "Kept notice", b"%PDF-1.4 kept".to_vec());
    kept.modified = "2026-03-01T10:26:53Z".to_string();
    let changed = MockDocument::new(2, "Old title", b"%PDF-1.4 old".to_vec());
    let paperless = MockPaperless::start(vec![kept, changed]).await;
    let port = paperless
        .base_url()
        .rsplit_once(':')
        .expect("host and port")
        .1
        .to_string();
    let mut subpath_config = config(&ts, &paperless);
    subpath_config.paperless.url = format!("http://127.0.0.1:{port}/subpath");
    let state = registered(&ts, &subpath_config).await;
    let source_id = state.sources[0].id.clone();
    let rinnsal = Rinnsal::new(subpath_config.clone()).expect("rinnsal");

    let report = rinnsal.sync_once(&state).await.expect("first sync");
    assert_eq!(
        report,
        SyncReport {
            documents: 2,
            delivered: 2,
            deleted: 0,
            unchanged: 0,
        }
    );
    let kept_item = stored_item(&ts, &source_id, "1").await;
    let changed_item = stored_item(&ts, &source_id, "2").await;
    assert_eq!(
        kept_item["locator"],
        json!(format!("http://127.0.0.1:{port}/subpath/documents/1/"))
    );
    assert_eq!(
        changed_item["locator"],
        json!(format!("http://127.0.0.1:{port}/subpath/documents/2/"))
    );
    assert_eq!(kept_item["version"], json!("2026-03-01T10:26:53Z"));

    paperless.update(2, |document| {
        document.title = "New title".to_string();
        document.modified = "2026-04-02T11:00:00Z".to_string();
    });
    paperless.add(MockDocument::new(
        3,
        "New meter reading",
        b"%PDF-1.4 new".to_vec(),
    ));
    let mut root_config = subpath_config;
    root_config.paperless.url = format!("http://127.0.0.1:{port}");
    let rinnsal = Rinnsal::new(root_config).expect("rinnsal for the root url");
    rinnsal
        .sync_once(&state)
        .await
        .expect("sync after the archive url changes");

    let kept_item = stored_item(&ts, &source_id, "1").await;
    let changed_item = stored_item(&ts, &source_id, "2").await;
    let new_item = stored_item(&ts, &source_id, "3").await;
    assert_eq!(
        changed_item["locator"],
        json!(format!("http://127.0.0.1:{port}/documents/2/")),
        "a changed document stores the new base"
    );
    assert_eq!(changed_item["title"], json!("New title"));
    assert_eq!(changed_item["version"], json!("2026-04-02T11:00:00Z"));
    assert_eq!(
        new_item["locator"],
        json!(format!("http://127.0.0.1:{port}/documents/3/")),
        "a new document stores the new base"
    );
    assert_eq!(new_item["title"], json!("New meter reading"));
    assert_eq!(
        kept_item["locator"],
        json!(format!("http://127.0.0.1:{port}/documents/1/")),
        "an unchanged document stores the new base"
    );
    assert_eq!(
        kept_item["version"],
        json!("2026-03-01T10:26:53Z"),
        "modified stays the version"
    );

    let report = rinnsal
        .sync_once(&state)
        .await
        .expect("sync with the same root url");
    assert_eq!(
        report,
        SyncReport {
            documents: 3,
            delivered: 0,
            deleted: 0,
            unchanged: 3,
        },
        "the document whose modified did not change is unchanged"
    );
    let kept_item = stored_item(&ts, &source_id, "1").await;
    assert_eq!(kept_item["version"], json!("2026-03-01T10:26:53Z"));
    assert_eq!(
        kept_item["locator"],
        json!(format!("http://127.0.0.1:{port}/documents/1/"))
    );
    assert!(paperless.writes().is_empty(), "the archive sees no writes");
    assert!(
        paperless.unexpected().is_empty(),
        "a subpath read is a path the Rinnsal uses: {:?}",
        paperless.unexpected()
    );
}

// TC-120: an archive checksum and the stored hash are the same content hash
// when they are the same 64 hex characters, ignoring letter case. The upload
// is not read again just to settle the case.
#[tokio::test]
async fn tc_120_letter_case_does_not_make_a_stored_checksum_stale() {
    let ts = TestPond::start().await;
    let mut document = MockDocument::new(1, "Offer", b"%PDF-1.4 offer".to_vec());
    let checksum = "AB".repeat(32);
    document.original_checksum = Some(checksum.clone());
    let paperless = MockPaperless::start(vec![document]).await;
    let config = config(&ts, &paperless);
    let state = registered(&ts, &config).await;
    let rinnsal = Rinnsal::new(config).expect("rinnsal");
    let source = &state.sources[0];

    let report = rinnsal.sync_once(&state).await.expect("first sync");
    assert_eq!(report.delivered, 1);
    let stored = stored_item(&ts, &source.id, "1").await;
    assert_eq!(
        stored["content_hash"],
        json!("ab".repeat(32)),
        "delivery stores the checksum in lowercase"
    );

    let patched = ts
        .client
        .patch_item(
            &source.id,
            "1",
            &source.token,
            &json!({ "content_hash": checksum }),
        )
        .await
        .expect("patch");
    assert_eq!(patched.status, 200, "body: {}", patched.text());
    let stored = stored_item(&ts, &source.id, "1").await;
    assert_eq!(
        stored["content_hash"],
        json!(checksum),
        "the stored letter case stays as given"
    );

    let before = paperless.requests().len();
    let report = rinnsal.sync_once(&state).await.expect("second sync");
    assert_eq!(
        report,
        SyncReport {
            documents: 1,
            delivered: 0,
            deleted: 0,
            unchanged: 1,
        },
        "the same 64 hex characters are still current"
    );
    let later = paperless.requests();
    assert!(
        later[before..]
            .iter()
            .all(|request| !request.path().contains("download")),
        "a case difference does not read the upload: {:?}",
        &later[before..]
    );
}

// TC-49: a sync that must refresh a stored document's names at an unchanged
// `modified` replaces the item in place. The item is never removed to replace
// it, so its stored hash survives a delivery that only changes the names.
#[tokio::test]
async fn tc_49_a_renamed_document_is_replaced_in_place_and_keeps_its_hash() {
    let ts = TestPond::start().await;
    let mut document = MockDocument::new(1, "Jahresabrechnung", b"%PDF-1.4 abrechnung".to_vec());
    document.original_checksum = Some("ab".repeat(32));
    document.correspondent = Some((2, "Stadtwerke Leipzig".to_string()));
    document.tags = vec![(5, "energie".to_string())];
    let paperless = MockPaperless::start(vec![document]).await;
    let config = config(&ts, &paperless);
    let state = registered(&ts, &config).await;
    let source_id = state.sources[0].id.clone();
    let rinnsal = Rinnsal::new(config).expect("rinnsal");

    let report = rinnsal.sync_once(&state).await.expect("first sync");
    assert_eq!(report.delivered, 1);
    let stored = stored_item(&ts, &source_id, "1").await;
    assert_eq!(stored["author"], json!("Stadtwerke Leipzig"));

    // The archive renames the correspondent and leaves `modified` as it is.
    paperless.update(1, |document| {
        document.correspondent = Some((2, "Stadtwerke neu".to_string()));
        document.tags = vec![(5, "Energie neu".to_string())];
    });
    assert_eq!(
        paperless.document(1).modified,
        "2026-03-01T10:26:53Z",
        "a renamed name does not change modified"
    );

    // The sync puts the stored version again: the names move and the item is
    // replaced in place, so it is never absent and its stored hash stays
    // (REQ-17). The sync sends no removal.
    let report = rinnsal
        .sync_once(&state)
        .await
        .expect("sync after the rename");
    assert_eq!(report.delivered, 1, "the names are delivered: {report:?}");
    let renamed = stored_item(&ts, &source_id, "1").await;
    assert_eq!(renamed["author"], json!("Stadtwerke neu"));
    assert_eq!(renamed["tags"], json!(["Energie neu"]));
    assert_eq!(
        renamed["version"],
        json!("2026-03-01T10:26:53Z"),
        "the version did not move"
    );
    assert_eq!(
        renamed["content_hash"],
        json!("ab".repeat(32)),
        "the stored hash stays"
    );
    let listed = pond_items(&ts, &source_id).await;
    assert_eq!(listed.len(), 1, "one item, never absent: {listed:?}");
    assert_eq!(listed[0].id, "1");
    assert!(paperless.writes().is_empty(), "the archive is only read");
}

// TC-47: a listing refused with 401 or 403 is the source's own token refusal,
// naming the source, not a bare client error. The listing is the first call the
// sync makes, with the source's token, and nobody but this Rinnsal knows which
// source it serves.
//
// This is the test the #91 merger found missing: before, the listing's `401`
// and `403` were mapped but nothing failed if the mapping was removed. The
// refusal is Hausteich's own: the store is the real server, the listing is the
// real list route, and the archive is a stand-in it must not reach.
#[tokio::test(flavor = "multi_thread")]
async fn the_listing_token_refusal_names_the_source() {
    let ts = TestPond::start().await;
    let source = approve_one(&ts, "paperless").await;
    let other = approve_one(&ts, "paperless-other").await;
    assert_ne!(source.id, other.id);

    for (label, token) in [
        (
            "a token Hausteich does not know",
            "synthetic-token-never-issued",
        ),
        ("another source's token", other.token.as_str()),
    ] {
        let paperless = MockPaperless::start(vec![MockDocument::new(1, "A", b"a".to_vec())]).await;
        let config = config(&ts, &paperless);
        let state = write_state(
            &config,
            StoredSource {
                paperless: "paperless".to_string(),
                id: source.id.clone(),
                name: source.name.clone(),
                kind: source.kind.clone(),
                token: token.to_string(),
            },
        );
        let rinnsal = Rinnsal::new(config.clone()).expect("rinnsal");
        let error = rinnsal
            .sync_once(&state)
            .await
            .expect_err("the listing is refused");
        match &error {
            RinnsalError::SourceTokenRejected {
                source_name,
                source_id,
                status,
                body,
            } => {
                assert_eq!(source_name, "paperless");
                assert_eq!(source_id, &source.id);
                assert_eq!(*status, expected_status(token, &source.token, &other.token));
                assert!(
                    !body.is_empty(),
                    "the refusal carries Hausteich's body: {body}"
                );
            }
            other => {
                panic!("{label} must be the source's refusal, not a bare client error: {other:?}")
            }
        }
        let message = error.to_string();
        assert!(
            message.starts_with("source \"paperless\" ("),
            "the message names the source: {message}"
        );
        assert!(
            message.contains("rejected its token with HTTP"),
            "the message reports the refusal: {message}"
        );
        assert!(
            !message.contains(token),
            "the token is not echoed: {message}"
        );
        // The listing was the first call and the sync ended there: the archive
        // was not read.
        assert!(
            paperless.requests().is_empty(),
            "the archive is not read once the listing is refused: {:?}",
            paperless.requests()
        );
    }
}

/// The status Hausteich answers a listing with `token` for `own`: `401` for a
/// token it does not know, `403` for another source's.
fn expected_status(token: &str, own: &str, other: &str) -> u16 {
    if token == own {
        200
    } else if token == other {
        403
    } else {
        401
    }
}

/// Registers one Rinnsal with one proposed source, approves it as the owner and
/// returns the approved source.
async fn approve_one(ts: &TestPond, name: &str) -> hausteich_client::ApprovedSource {
    let registration = ts
        .client
        .register(
            name,
            &[ProposedSource {
                name: name.to_string(),
                kind: "document".to_string(),
            }],
        )
        .await
        .expect("registration");
    let registration_id = ts.wait_for_pending_registration().await;
    ts.decide(&registration_id, "approve", &[name]).await;
    let decision = ts
        .client
        .wait_for_decision(&registration, Duration::from_millis(10))
        .await
        .expect("the decision is readable");
    match decision {
        hausteich_client::RegistrationState::Approved { sources } => {
            sources.into_iter().next().expect("one approved source")
        }
        other => panic!("the owner approved: {other:?}"),
    }
}

// TC-47: the binary registers one document source, runs one pass with --once,
// keeps the token out of its output, and serves the uploaded file through the
// shared long-poll while it runs. A document that left the visible list is
// answered gone.
#[tokio::test]
async fn tc_47_the_binary_delivers_once_and_serves_the_upload() {
    let ts = TestPond::start().await;
    let upload = b"%PDF-1.4 the original upload".to_vec();
    let paperless =
        MockPaperless::start(vec![MockDocument::new(11, "Binary run", upload.clone())]).await;
    let config = config(&ts, &paperless);
    assert_eq!(
        config.sync_interval_secs, 300,
        "the example interval, from the config defaults"
    );
    let config_path = write_config(&ts, &config);

    let child = tokio::process::Command::new(env!("CARGO_BIN_EXE_hausteich-rinnsal-paperless"))
        .arg("--config")
        .arg(&config_path)
        .arg("--once")
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .expect("spawn the paperless binary");
    let registration_id = ts.wait_for_pending_registration().await;
    ts.decide(&registration_id, "approve", &["paperless"]).await;
    let output = tokio::time::timeout(Duration::from_secs(60), child.wait_with_output())
        .await
        .expect("the binary exits after one pass")
        .expect("the binary ran");
    assert!(
        output.status.success(),
        "status={} stderr={}",
        output.status,
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(stdout.contains("1 delivered"), "stdout: {stdout}");
    assert!(!stdout.contains(TOKEN), "the token is not printed");
    assert!(!String::from_utf8_lossy(&output.stderr).contains(TOKEN));

    let state = RinnsalState::load(&config.state_file)
        .expect("state loads")
        .expect("state written");
    let source_id = state.sources[0].id.clone();
    assert_eq!(state.sources[0].kind, "document");

    // With the state file present the process serves the upload through the
    // shared long-poll: the uploaded file as it is, its own media type.
    let mut child = tokio::process::Command::new(env!("CARGO_BIN_EXE_hausteich-rinnsal-paperless"))
        .arg("--config")
        .arg(&config_path)
        .arg("--sync-interval-secs")
        .arg("1")
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .expect("spawn the paperless binary again");
    ts.wait_for_online(&source_id, true, Duration::from_secs(10))
        .await;
    let response = ts
        .client
        .get_original(&source_id, "11")
        .await
        .expect("original request completes");
    assert_eq!(response.status, 200, "body: {}", response.text());
    assert_eq!(response.body, upload, "the original is the uploaded file");
    assert_eq!(response.content_type.as_deref(), Some("application/pdf"));

    // The document leaves the visible list: the archive marks it trashed and
    // the next sync takes it out of the pond.
    paperless.trash(11);
    let settled = wait_until(Duration::from_secs(10), || async {
        !pond_has(&ts, &source_id, "11").await
    })
    .await;
    assert!(settled, "the next sync removed the trashed document");

    // Stop the process and let the archive fall quiet, so no sync of its own
    // races the snapshot below. Nothing may be read after the trash, which the
    // last listing of the sequence above is the first request after.
    let _ = child.start_kill();
    tokio::time::sleep(Duration::from_millis(1500)).await;
    let requests = paperless.requests();
    let last_listing = requests
        .iter()
        .rposition(|request| request.path() == "/api/documents/")
        .expect("the process listed the archive");
    let after_trash = &requests[last_listing..];
    assert!(
        after_trash
            .iter()
            .all(|request| !request.target.contains("/api/documents/11/")),
        "a trashed document is not read: {after_trash:?}"
    );
    assert_eq!(
        requests
            .iter()
            .filter(|request| request.path() == "/api/documents/11/download/")
            .count(),
        2,
        "the upload was read for the delivery and for the fetch, and never after the trash"
    );
    assert!(
        requests.iter().all(|request| request.method == "GET"),
        "the Rinnsal never writes to the archive"
    );
    assert!(paperless.writes().is_empty());
    assert!(paperless.unexpected().is_empty());
}

fn write_config(ts: &TestPond, config: &RinnsalConfig) -> PathBuf {
    let path = ts.data_dir.join("paperless-config.json");
    std::fs::write(
        &path,
        serde_json::to_vec_pretty(config).expect("config serializes"),
    )
    .expect("write config");
    path
}

/// Whether the pond holds one item of a source.
async fn pond_has(ts: &TestPond, source_id: &str, item_id: &str) -> bool {
    ts.client
        .list_all_items(source_id)
        .await
        .expect("pond item list")
        .iter()
        .any(|item| item.id == item_id)
}

async fn wait_until<F, Fut>(timeout: Duration, mut condition: F) -> bool
where
    F: FnMut() -> Fut,
    Fut: std::future::Future<Output = bool>,
{
    let deadline = tokio::time::Instant::now() + timeout;
    while tokio::time::Instant::now() < deadline {
        if condition().await {
            return true;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    false
}
