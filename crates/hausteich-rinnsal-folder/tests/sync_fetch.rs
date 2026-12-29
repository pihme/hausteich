//! TC-41 through TC-46, TC-120: the folder Rinnsal's sync and its original
//! fetch, end to end against a real Hausteich server and a synthetic folder
//! tree.

mod common;

use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;

use common::TestHausteich;
use hausteich_client::{ItemPayload, ItemSummary, ProposedSource};
use hausteich_rinnsal::conversion::{
    ConversionFuture, ConversionKind, ConversionRequest, ConvertedPart, Converter,
};
use hausteich_rinnsal::docling::DOCLING_FORMAT;
use hausteich_rinnsal_folder::config::{RinnsalConfig, RootConfig};
use hausteich_rinnsal_folder::rinnsal::{RegistrationDecision, Rinnsal};
use hausteich_rinnsal_folder::state::{RinnsalState, StoredSource};
use serde_json::{json, Value};

/// A Docling process that answers every document with one document text and
/// counts its calls.
struct CountingDocling {
    calls: AtomicUsize,
    kinds: std::sync::Mutex<Vec<ConversionKind>>,
}

impl CountingDocling {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            calls: AtomicUsize::new(0),
            kinds: std::sync::Mutex::new(Vec::new()),
        })
    }

    fn calls(&self) -> usize {
        self.calls.load(Ordering::SeqCst)
    }

    fn kinds(&self) -> Vec<ConversionKind> {
        self.kinds.lock().expect("kinds lock").clone()
    }
}

impl Converter for CountingDocling {
    fn convert<'a>(&'a self, request: ConversionRequest<'a>) -> ConversionFuture<'a> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        self.kinds.lock().expect("kinds lock").push(request.kind);
        // A Docling document, as `document.json_content` carries it.
        let document = json!({
            "schema_name": "DoclingDocument",
            "version": "1.0.0",
            "texts": [{
                "self_ref": "#/texts/0",
                "label": "text",
                "text": format!("converted {}", request.name)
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

/// A Docling process that never converts.
struct RefusingDocling {
    calls: AtomicUsize,
}

impl Converter for RefusingDocling {
    fn convert<'a>(&'a self, _request: ConversionRequest<'a>) -> ConversionFuture<'a> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        Box::pin(async { None })
    }
}

fn roots(fixture: &common::Fixture) -> Vec<RootConfig> {
    vec![RootConfig {
        name: "docs".to_string(),
        path: fixture.root(),
    }]
}

fn config(ts: &TestHausteich, state_file: PathBuf, fixture: &common::Fixture) -> RinnsalConfig {
    RinnsalConfig {
        computer_name: "laptop".to_string(),
        server_url: ts.base_url(),
        fingerprint: ts.fingerprint(),
        state_file,
        poll_interval_ms: 10,
        sync_interval_secs: 300,
        roots: roots(fixture),
        blacklist: vec!["GitHub".to_string()],
        skip_names: vec!["id_rsa".to_string(), "credentials.json".to_string()],
        // Small, so a test file can be over it without 25 MB on disk.
        max_file_bytes: 1024,
        docling: None,
    }
}

async fn approved_source(ts: &TestHausteich) -> StoredSource {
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
    ts.decide_registration(
        &registration.registration_id,
        "approve",
        &[("laptop docs", "file")],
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
        root: "docs".to_string(),
        root_path: String::new(),
        id: source.id,
        name: source.name,
        kind: source.kind,
        token: source.token,
    }
}

fn state_for(source: StoredSource) -> RinnsalState {
    RinnsalState {
        rinnsal_name: "folder-laptop".to_string(),
        sources: vec![source],
    }
}

async fn pond(ts: &TestHausteich, source_id: &str) -> Vec<ItemSummary> {
    ts.client
        .list_all_items(source_id)
        .await
        .expect("list items")
}

async fn item(ts: &TestHausteich, source_id: &str, item_id: &str) -> Value {
    let response = ts
        .client
        .get(&format!(
            "/v1/sources/{source_id}/items/{}",
            encode(item_id)
        ))
        .await
        .expect("item read");
    assert_eq!(response.status, 200, "item {item_id} exists");
    response.json().expect("item JSON")
}

fn encode(value: &str) -> String {
    let mut out = String::new();
    for byte in value.bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(byte as char)
            }
            other => out.push_str(&format!("%{other:02X}")),
        }
    }
    out
}

fn sha256(bytes: &[u8]) -> String {
    hausteich_rinnsal::hash::sha256_hex(bytes)
}

async fn wait_until(timeout: Duration, mut condition: impl FnMut() -> bool) {
    let deadline = tokio::time::Instant::now() + timeout;
    while tokio::time::Instant::now() < deadline {
        if condition() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    panic!("condition was not met within {timeout:?}");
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

// TC-41, TC-43: one process proposes one source per root of kind `file` with
// the source name; the initial sync delivers each qualifying file with the
// path below the root as its id, the SHA-256 of its bytes as version and
// content hash, the file name as title, the modification time as date, the
// directory as container, `size` and `modified` as fields, empty author and
// tags, and `laptop://docs/<path>` as locator.
#[tokio::test]
async fn tc_41_tc_43_a_root_is_a_source_and_a_file_is_an_item() {
    let ts = TestHausteich::start().await;
    let fixture = common::Fixture::new();
    let bytes = b"the offer for the heat pump\n";
    let path = fixture.write("reports/offer.txt", bytes);
    fixture.set_modified(&path, 1_600_000_000);
    fixture.write("root-note.md", "# note");

    let rinnsal =
        Rinnsal::new(config(&ts, ts.dir.path().join("s.json"), &fixture)).expect("rinnsal");
    let pending = tokio::spawn({
        let rinnsal = rinnsal.clone();
        async move { rinnsal.load_or_register(Duration::from_millis(10)).await }
    });
    let registration_id = ts.wait_for_pending_registration().await;
    let page = ts.client.get("/").await.expect("admin UI loads").text();
    assert!(
        page.contains("laptop docs") && page.contains("file"),
        "the admin UI proposes the source name and the kind file"
    );
    ts.decide_registration(&registration_id, "approve", &[("laptop docs", "file")])
        .await;
    let decided = tokio::time::timeout(Duration::from_secs(5), pending)
        .await
        .expect("registration finishes")
        .expect("task succeeds")
        .expect("decision");
    let state = match decided {
        RegistrationDecision::Approved(state) => state,
        other => panic!("expected approval, got {other:?}"),
    };
    assert_eq!(state.sources.len(), 1);
    assert_eq!(state.sources[0].root, "docs");
    assert_eq!(
        state.sources[0].root_path,
        fixture.root().to_string_lossy(),
        "the approved source keeps the root's path, which a removed root needs"
    );
    assert_eq!(state.sources[0].kind, "file");
    assert_eq!(state.sources[0].name, "laptop docs");
    let source = state.sources[0].clone();

    let report = rinnsal.sync_once(&state).await.expect("sync");
    assert_eq!(report.roots.len(), 1);
    assert_eq!(report.roots[0].delivered, 2, "two files delivered");
    assert_eq!(report.roots[0].files, 2);

    let items = pond(&ts, &source.id).await;
    let mut ids: Vec<&str> = items.iter().map(|item| item.id.as_str()).collect();
    ids.sort_unstable();
    assert_eq!(ids, vec!["reports/offer.txt", "root-note.md"]);

    let offer = item(&ts, &source.id, "reports/offer.txt").await;
    let hash = sha256(bytes);
    assert_eq!(offer["version"], json!(hash));
    assert_eq!(
        offer["content_hash"],
        json!(hash),
        "hash equals the version"
    );
    assert_eq!(offer["title"], json!("offer.txt"));
    assert_eq!(offer["container"], json!("reports"));
    assert_eq!(offer["locator"], json!("laptop://docs/reports/offer.txt"));
    assert_eq!(offer["format"], json!("text/plain"));
    assert!(offer["text"].as_str().unwrap().contains("heat pump"));
    assert_eq!(
        offer["date"],
        json!("1600000000"),
        "the date is the modification time"
    );
    assert_eq!(offer["fields"]["size"], json!(bytes.len()));
    assert_eq!(offer["fields"]["modified"], json!(1_600_000_000));
    assert_eq!(offer["author"], Value::Null);
    assert_eq!(offer["tags"], json!([]));

    let note = item(&ts, &source.id, "root-note.md").await;
    assert_eq!(
        note["container"],
        Value::Null,
        "a root file has no container"
    );
    assert_eq!(note["format"], json!("text/markdown"));
    // The locator is the computer name and the walked path, never a filesystem
    // path.
    assert_eq!(note["locator"], json!("laptop://docs/root-note.md"));
    let locator = note["locator"].as_str().expect("locator");
    assert!(!locator.contains(&*fixture.base().to_string_lossy()));
}

// TC-41: a root whose path is `/` or a parent of home keeps the process from
// starting, and so does a symlink root to one. The check is against this
// process's home, so a directory outside it is a root.
#[test]
fn tc_41_a_refused_root_keeps_the_process_from_starting() {
    let fixture = common::Fixture::new();
    let ts_config = |root: PathBuf| RinnsalConfig {
        computer_name: "laptop".to_string(),
        server_url: "https://hausteich.example.test:8443".to_string(),
        fingerprint: "ab".repeat(32),
        state_file: fixture.base().join("state.json"),
        poll_interval_ms: 10,
        sync_interval_secs: 300,
        roots: vec![RootConfig {
            name: "root".to_string(),
            path: root,
        }],
        blacklist: Vec::new(),
        skip_names: Vec::new(),
        max_file_bytes: 1024,
        docling: None,
    };
    let slash = Rinnsal::new(ts_config(PathBuf::from("/")))
        .err()
        .expect("/ is refused, so the process does not start");
    assert!(slash.to_string().contains("refused"), "{slash}");

    let home = std::env::var_os("HOME")
        .map(PathBuf::from)
        .expect("the test process has a home directory");
    let mut parent = home.clone();
    let mut checked = 0;
    while let Some(next) = parent.parent() {
        if next.as_os_str().is_empty() {
            break;
        }
        let error = Rinnsal::new(ts_config(next.to_path_buf()))
            .err()
            .unwrap_or_else(|| panic!("a parent of home {next:?} keeps the process from starting"));
        // `/` names itself; every other parent names the rule.
        assert!(
            error.to_string().contains("refused"),
            "a parent of home is refused: {error}"
        );
        checked += 1;
        parent = next.to_path_buf();
    }
    assert!(checked > 0, "home has a parent");

    let link = fixture.base().join("home-parent-link");
    std::os::unix::fs::symlink(home.parent().expect("home has a parent"), &link)
        .expect("symlink to a parent of home");
    let error = Rinnsal::new(ts_config(link))
        .err()
        .expect("a symlink root to a parent of home is refused");
    assert!(error.to_string().contains("refused"), "{error}");

    // A directory outside the home directory is a root: home may be anywhere.
    Rinnsal::new(ts_config(fixture.root())).expect("a root outside home starts");
}

// TC-124: a source whose root left the config is still served, so its fetches
// do not stop the process; the sync deletes what the rules no longer deliver.
#[tokio::test]
async fn tc_124_a_removed_root_is_still_served() {
    let ts = TestHausteich::start().await;
    let fixture = common::Fixture::new();
    fixture.write("note.txt", "of the removed root");
    let source = approved_source(&ts).await;
    let mut source = source;
    source.root_path = fixture.root().to_string_lossy().into_owned();
    let state = state_for(source.clone());
    let mut other = common::Fixture::new();
    other.write("kept.txt", "of the root still configured");
    let mut narrowed = config(&ts, ts.dir.path().join("s.json"), &other);
    narrowed.blacklist = Vec::new();
    narrowed.skip_names = Vec::new();
    let rinnsal = Rinnsal::new(narrowed).expect("rinnsal");
    rinnsal.sync_once(&state).await.expect("the sync walk");
    assert_eq!(pond(&ts, &source.id).await.len(), 1, "the walk delivers");

    let service = tokio::spawn({
        let rinnsal = rinnsal.clone();
        let state = state.clone();
        async move { rinnsal.serve_fetches(&state).await }
    });
    wait_until(Duration::from_secs(2), || source_online(&ts, &source.id)).await;
    service.abort();
    let _ = service.await;
}

// TC-43: a later sync reads the file only when the size or the modification
// time differs from the stored fields, or when the pond has no item for it.
#[tokio::test]
async fn tc_43_an_unchanged_file_is_not_read_again() {
    let ts = TestHausteich::start().await;
    let fixture = common::Fixture::new();
    let path = fixture.write("a.txt", "first contents");
    fixture.set_modified(&path, 1_600_000_000);
    let source = approved_source(&ts).await;
    let state = state_for(source.clone());
    let docling = CountingDocling::new();
    let rinnsal = Rinnsal::with_converter(
        config(&ts, ts.dir.path().join("s.json"), &fixture),
        docling.clone(),
    )
    .expect("rinnsal");

    let first = rinnsal.sync_once(&state).await.expect("first sync");
    assert_eq!(first.roots[0].delivered, 1);
    let before = ts.last_item_change(&source.id).await;

    let second = rinnsal.sync_once(&state).await.expect("second sync");
    assert_eq!(second.roots[0].unchanged, 1);
    assert_eq!(second.roots[0].delivered, 0);
    assert_eq!(
        ts.last_item_change(&source.id).await,
        before,
        "an unchanged sync writes nothing"
    );

    // A new modification time with the same content is read again. The same
    // bytes keep the same version, so the read rewrites nothing.
    let version = item(&ts, &source.id, "a.txt").await["version"].clone();
    fixture.set_modified(&path, 1_600_000_100);
    let third = rinnsal.sync_once(&state).await.expect("third sync");
    assert_eq!(third.roots[0].delivered, 0);
    let after = item(&ts, &source.id, "a.txt").await;
    assert_eq!(after["version"], version, "the same bytes keep the version");

    // New bytes are a new version.
    fixture.write("a.txt", "second contents");
    let fourth = rinnsal.sync_once(&state).await.expect("fourth sync");
    assert_eq!(fourth.roots[0].delivered, 1);
    let changed = item(&ts, &source.id, "a.txt").await;
    assert_eq!(changed["version"], json!(sha256(b"second contents")));
    assert_eq!(changed["content_hash"], json!(sha256(b"second contents")));
}

// TC-43, TC-120: a stored item without a content hash receives it by patch,
// and the patch leaves the text and the version as they are.
#[tokio::test]
async fn tc_43_tc_120_a_missing_hash_is_patched_without_reading_the_file() {
    let ts = TestHausteich::start().await;
    let fixture = common::Fixture::new();
    let bytes = b"hash me";
    let mut metadata_fields = serde_json::Map::new();
    metadata_fields.insert("size".to_string(), json!(bytes.len()));
    metadata_fields.insert("modified".to_string(), json!(1_600_000_000));
    let path = fixture.write("a.txt", bytes);
    fixture.set_modified(&path, 1_600_000_000);
    let source = approved_source(&ts).await;
    let state = state_for(source.clone());

    // An item stored without a hash, as a folder item stored before REQ-120.
    let hash = sha256(bytes);
    let response = ts
        .client
        .put_item(
            &source.id,
            "a.txt",
            &source.token,
            &ItemPayload {
                version: hash.clone(),
                format: "text/plain".to_string(),
                text: "stored text before the hash\n".to_string(),
                title: Some("a.txt".to_string()),
                date: Some("1600000000".to_string()),
                locator: Some("laptop://docs/a.txt".to_string()),
                fields: metadata_fields,
                ..ItemPayload::default()
            },
        )
        .await
        .expect("stored item");
    assert!(matches!(response.status, 200 | 201));
    let docling = CountingDocling::new();
    let rinnsal = Rinnsal::with_converter(
        config(&ts, ts.dir.path().join("s.json"), &fixture),
        docling.clone(),
    )
    .expect("rinnsal");

    let report = rinnsal.sync_once(&state).await.expect("sync");
    assert_eq!(report.roots[0].patched, 1, "the hash is patched");
    assert_eq!(
        report.roots[0].delivered, 0,
        "a PUT with the same version does nothing"
    );
    let after = item(&ts, &source.id, "a.txt").await;
    assert_eq!(after["content_hash"], json!(hash));
    assert_eq!(
        after["text"],
        json!("stored text before the hash\n"),
        "the patch leaves the text alone"
    );
    assert_eq!(after["version"], json!(hash));

    let again = rinnsal.sync_once(&state).await.expect("sync again");
    assert_eq!(again.roots[0].patched, 0, "the hash is patched once");
    assert_eq!(again.roots[0].unchanged, 1);
    assert_eq!(docling.calls(), 0);
}

// TC-43: a move is a new id; the old id is deleted.
#[tokio::test]
async fn tc_43_a_move_deletes_the_old_id_and_delivers_the_new_one() {
    let ts = TestHausteich::start().await;
    let fixture = common::Fixture::new();
    let from = fixture.write("old/report.txt", "the report");
    let source = approved_source(&ts).await;
    let state = state_for(source.clone());
    let rinnsal =
        Rinnsal::new(config(&ts, ts.dir.path().join("s.json"), &fixture)).expect("rinnsal");
    rinnsal.sync_once(&state).await.expect("first sync");
    assert_eq!(pond(&ts, &source.id).await.len(), 1);

    std::fs::create_dir_all(fixture.root().join("new")).expect("new");
    std::fs::rename(&from, fixture.root().join("new/report.txt")).expect("move");
    let report = rinnsal.sync_once(&state).await.expect("second sync");
    assert_eq!(report.roots[0].delivered, 1);
    assert_eq!(report.roots[0].deleted, 1);
    let items = pond(&ts, &source.id).await;
    assert_eq!(items.len(), 1);
    assert_eq!(items[0].id, "new/report.txt");
}

// TC-44: text files use the mail member types, a file with no extension and no
// NUL is text, a PDF is the Docling document too, but an image is not sent
// there, and an empty file, a file over the configured size and any other
// file are not delivered.
#[tokio::test]
async fn tc_44_tc_46_the_file_types_and_the_exclusions() {
    let ts = TestHausteich::start().await;
    let fixture = common::Fixture::new();
    fixture.write("notes.txt", "plain text");
    fixture.write("README", "no extension, no NUL");
    fixture.write("page.html", "<p>html</p>");
    fixture.write("report.pdf", b"%PDF-1.4 synthetic");
    fixture.write("photo.png", b"\x89PNG\r\n\x1a\n");
    fixture.write("empty.txt", "");
    fixture.write("big.txt", vec![b'x'; 1025]);
    fixture.write("tool.exe", b"MZ\x90\x00");
    let blob = {
        let mut bytes = b"starts as text".to_vec();
        bytes.push(0);
        bytes
    };
    fixture.write("blob", &blob);

    let source = approved_source(&ts).await;
    let state = state_for(source.clone());
    let docling = CountingDocling::new();
    let rinnsal = Rinnsal::with_converter(
        config(&ts, ts.dir.path().join("s.json"), &fixture),
        docling.clone(),
    )
    .expect("rinnsal");
    let report = rinnsal.sync_once(&state).await.expect("sync");
    assert_eq!(report.roots[0].delivered, 4);

    let mut items = pond(&ts, &source.id).await;
    items.sort_by(|a, b| a.id.cmp(&b.id));
    let ids: Vec<&str> = items.iter().map(|item| item.id.as_str()).collect();
    assert_eq!(ids, vec!["README", "notes.txt", "page.html", "report.pdf"]);

    let readme = item(&ts, &source.id, "README").await;
    assert_eq!(readme["format"], json!("text/plain"));
    let html = item(&ts, &source.id, "page.html").await;
    assert_eq!(html["format"], json!("text/html"));
    let pdf = item(&ts, &source.id, "report.pdf").await;
    assert_eq!(pdf["format"], json!(DOCLING_FORMAT));

    // Only the PDF was sent, and only as a document.
    assert_eq!(docling.kinds(), vec![ConversionKind::Document]);
    // The same bytes keep the document: no second conversion.
    rinnsal.sync_once(&state).await.expect("second sync");
    assert_eq!(docling.calls(), 1, "docling is not called again");
}

// TC-45: a file that cannot be read, and a PDF or office file Docling does not
// convert, leaves no item and is tried again on the next sync. The unreadable
// file is a symlink to a path the walk may open as a file but whose target
// cannot be read, so this holds for a run as root too.
#[tokio::test]
async fn tc_45_a_file_that_cannot_be_read_or_converted_leaves_no_item() {
    let ts = TestHausteich::start().await;
    let fixture = common::Fixture::new();
    let unreadable = fixture.root().join("locked.txt");
    std::os::unix::fs::symlink(fixture.home().join("missing-target.txt"), &unreadable)
        .expect("dangling symlink");
    fixture.write("report.pdf", b"%PDF-1.4 synthetic");
    fixture.write("kept.txt", "readable");
    let source = approved_source(&ts).await;
    let state = state_for(source.clone());

    let refusing = Arc::new(RefusingDocling {
        calls: AtomicUsize::new(0),
    });
    let rinnsal = Rinnsal::with_converter(
        config(&ts, ts.dir.path().join("s.json"), &fixture),
        refusing.clone(),
    )
    .expect("rinnsal");
    let report = rinnsal.sync_once(&state).await.expect("sync");
    assert_eq!(report.roots[0].delivered, 1);
    let items = pond(&ts, &source.id).await;
    assert_eq!(items.len(), 1, "only the readable text file is an item");
    assert_eq!(items[0].id, "kept.txt");

    // The next sync tries the PDF again, because the pond has no item for it.
    let second = rinnsal.sync_once(&state).await.expect("second sync");
    assert_eq!(
        refusing.calls.load(Ordering::SeqCst),
        2,
        "docling is tried again"
    );
    assert_eq!(second.roots[0].delivered, 0);
    assert_eq!(pond(&ts, &source.id).await.len(), 1);

    // Once Docling answers and the unreadable file has a target, both are
    // items: neither was given up on.
    let docling = CountingDocling::new();
    let rinnsal = Rinnsal::with_converter(
        config(&ts, ts.dir.path().join("s.json"), &fixture),
        docling.clone(),
    )
    .expect("rinnsal");
    fixture.write_at(&fixture.home(), "missing-target.txt", "now readable");
    let third = rinnsal.sync_once(&state).await.expect("third sync");
    assert_eq!(third.roots[0].delivered, 2);
    let mut ids: Vec<String> = pond(&ts, &source.id)
        .await
        .into_iter()
        .map(|item| item.id)
        .collect();
    ids.sort();
    assert_eq!(ids, vec!["kept.txt", "locked.txt", "report.pdf"]);
    assert_eq!(docling.calls(), 1, "the PDF is converted once");
}

// TC-42: a dot component, a blacklisted directory, a skip-name file and a
// device are skipped by the sync, and a symlink that leaves the root is
// delivered under its walked id.
#[tokio::test]
async fn tc_42_the_sync_skips_and_follows_by_the_walk_rules() {
    let ts = TestHausteich::start().await;
    let fixture = common::Fixture::new();
    fixture.write("kept.txt", "kept");
    fixture.write(".hidden.txt", "hidden");
    fixture.write("GitHub/readme.txt", "blacklisted");
    fixture.write("id_rsa", "a key");
    fixture.write("server.key", "a key");
    fixture.symlink("device", "/dev/null");
    let outside = fixture.base().join("elsewhere");
    fixture.write_at(&outside, "shared.txt", "outside the root");
    fixture.symlink("shared-link.txt", outside.join("shared.txt"));

    let source = approved_source(&ts).await;
    let state = state_for(source.clone());
    let rinnsal =
        Rinnsal::new(config(&ts, ts.dir.path().join("s.json"), &fixture)).expect("rinnsal");
    rinnsal.sync_once(&state).await.expect("sync");
    let mut ids: Vec<String> = pond(&ts, &source.id)
        .await
        .into_iter()
        .map(|item| item.id)
        .collect();
    ids.sort();
    assert_eq!(ids, vec!["kept.txt", "shared-link.txt"]);
    let link = item(&ts, &source.id, "shared-link.txt").await;
    assert_eq!(link["locator"], json!("laptop://docs/shared-link.txt"));
}

// TC-43: the original fetch walks the id from the root under the current
// rules. The file's own bytes come back; an excluded, missing or
// no-longer-qualifying file is gone; the stored locator is never opened as a
// path.
#[tokio::test]
async fn tc_43_the_original_fetch_walks_the_id_from_the_root() {
    let ts = TestHausteich::start().await;
    let fixture = common::Fixture::new();
    let bytes = b"original bytes of the offer\n";
    fixture.write("reports/offer.txt", bytes);
    fixture.write("archived/readme.txt", "excluded after delivery");
    fixture.write("moved/page.txt", "moved after delivery");
    let removed = fixture.write("removed.txt", "removed after delivery");
    let big = fixture.write("grows.txt", "small at delivery");
    let source = approved_source(&ts).await;
    let state = state_for(source.clone());
    let rinnsal =
        Rinnsal::new(config(&ts, ts.dir.path().join("s.json"), &fixture)).expect("rinnsal");
    rinnsal.sync_once(&state).await.expect("sync");
    let mut stored: Vec<String> = pond(&ts, &source.id)
        .await
        .into_iter()
        .map(|item| item.id)
        .collect();
    stored.sort();
    assert_eq!(
        stored,
        vec![
            "archived/readme.txt",
            "grows.txt",
            "moved/page.txt",
            "removed.txt",
            "reports/offer.txt",
        ]
    );

    // A process whose rules exclude `archived` on top of the delivered ones:
    // the same source, the current rules.
    let mut narrowed = config(&ts, ts.dir.path().join("s.json"), &fixture);
    narrowed.blacklist.push("archived".to_string());
    let service = tokio::spawn({
        let narrowed = Rinnsal::new(narrowed).expect("rinnsal with a narrowed rule");
        let state = state.clone();
        async move { narrowed.serve_fetches(&state).await }
    });
    wait_until(Duration::from_secs(2), || source_online(&ts, &source.id)).await;

    let response = ts
        .client
        .get_original(&source.id, "reports/offer.txt")
        .await
        .expect("original request");
    assert_eq!(response.status, 200, "body: {}", response.text());
    assert_eq!(response.body, bytes);
    assert_eq!(response.content_type.as_deref(), Some("text/plain"));
    let document = ts
        .client
        .get_original(&source.id, "archived/readme.txt")
        .await
        .expect("original request for an excluded file");
    assert_eq!(document.status, 410, "an excluded file is gone");

    // A file that moved is gone under its old id.
    std::fs::rename(
        fixture.root().join("moved/page.txt"),
        fixture.root().join("page.txt"),
    )
    .expect("move");
    let gone = ts
        .client
        .get_original(&source.id, "moved/page.txt")
        .await
        .expect("original request");
    assert_eq!(gone.status, 410, "a moved file is gone under the old id");

    // A file removed from disk is gone.
    std::fs::remove_file(&removed).expect("remove");
    let gone = ts
        .client
        .get_original(&source.id, "removed.txt")
        .await
        .expect("original request");
    assert_eq!(gone.status, 410, "a removed file is gone");

    // A file that no longer qualifies is gone.
    std::fs::write(&big, vec![b'x'; 4000]).expect("grow");
    let gone = ts
        .client
        .get_original(&source.id, "grows.txt")
        .await
        .expect("original request");
    assert_eq!(gone.status, 410, "a file over the cap is gone");

    // The stored locator is a name, not a path: an id the walk does not see
    // under the root is gone even when the locator names a readable file.
    let forged = ts
        .client
        .put_item(
            &source.id,
            "z-forged.txt",
            &source.token,
            &ItemPayload {
                version: "v".to_string(),
                format: "text/plain".to_string(),
                text: "forged".to_string(),
                locator: Some(format!("{}/reports/offer.txt", fixture.root().display())),
                ..ItemPayload::default()
            },
        )
        .await
        .expect("forged item");
    assert!(matches!(forged.status, 200 | 201));
    let gone = ts
        .client
        .get_original(&source.id, "z-forged.txt")
        .await
        .expect("original request");
    assert_eq!(gone.status, 410, "the locator is not opened as a path");

    service.abort();
    wait_until(Duration::from_secs(2), || !source_online(&ts, &source.id)).await;
    let offline = ts
        .client
        .get_original(&source.id, "reports/offer.txt")
        .await
        .expect("offline original request");
    assert_eq!(offline.status, 503, "stopping the process goes offline");
}

// TC-42, TC-43: the id is one percent-encoded path segment; a name with a
// space and a slash below the root round-trips through the id.
#[tokio::test]
async fn tc_43_a_path_below_the_root_is_one_encoded_segment() {
    let ts = TestHausteich::start().await;
    let fixture = common::Fixture::new();
    fixture.write("my folder/my report.txt", "space in the names");
    let source = approved_source(&ts).await;
    let state = state_for(source.clone());
    let rinnsal =
        Rinnsal::new(config(&ts, ts.dir.path().join("s.json"), &fixture)).expect("rinnsal");
    rinnsal.sync_once(&state).await.expect("sync");
    let items = pond(&ts, &source.id).await;
    assert_eq!(items.len(), 1);
    assert_eq!(items[0].id, "my folder/my report.txt");
    assert_eq!(items[0].title.as_deref(), Some("my report.txt"));
    assert_eq!(items[0].container.as_deref(), Some("my folder"));
    assert_eq!(
        items[0].locator.as_deref(),
        Some("laptop://docs/my folder/my report.txt")
    );
}

// TC-120, REQ-122: a folder file's content hash matches the same bytes in
// another source, so the copies read returns both together.
#[tokio::test]
async fn tc_120_a_folder_file_matches_the_same_bytes_in_another_source() {
    let ts = TestHausteich::start().await;
    let fixture = common::Fixture::new();
    let bytes = b"one report, two places";
    fixture.write("report.txt", bytes);
    let source = approved_source(&ts).await;
    let other = approved_source(&ts).await;
    let state = state_for(source.clone());
    let rinnsal =
        Rinnsal::new(config(&ts, ts.dir.path().join("s.json"), &fixture)).expect("rinnsal");
    rinnsal.sync_once(&state).await.expect("sync");
    let hash = sha256(bytes);

    // The same bytes under another source: the copies read joins them.
    ts.client
        .put_item(
            &other.id,
            "same.txt",
            &other.token,
            &ItemPayload {
                version: hash.clone(),
                format: "text/plain".to_string(),
                text: "same".to_string(),
                content_hash: Some(hash.clone()),
                ..ItemPayload::default()
            },
        )
        .await
        .expect("second copy");
    let copies = ts
        .client
        .get_copies(&source.id, "report.txt")
        .await
        .expect("copies read");
    let body: Value = copies.json().expect("copies JSON");
    let sources: Vec<&str> = body["items"]
        .as_array()
        .expect("copies items")
        .iter()
        .map(|copy| copy["source"].as_str().unwrap_or_default())
        .collect();
    assert!(
        sources.contains(&source.id.as_str()) && sources.contains(&other.id.as_str()),
        "both sources carry the copy: {body}"
    );
}
