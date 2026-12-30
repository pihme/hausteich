//! TC-98 (REQ-98): the folder Rinnsal walks the same acceptance points as the
//! IMAP first cut (`first_cut.rs`), in the order of section 4.
//!
//! The points, in the order of section 4, with 4.2 the folder's own:
//!
//! 1. it is a long-running process (REQ-32, REQ-41, REQ-87);
//! 2. it registers, appears pending, is approved with an edited name and holds
//!    a token (REQ-4 to REQ-8, REQ-96, 4.2);
//! 3. everything in its sources is in the pond, and a second run delivers only
//!    what changed (REQ-89);
//! 4. a changed and a removed file are changed and removed in the pond on the
//!    next run (REQ-90, REQ-92);
//! 5. the owner describes five files and finds each within the ten best hits
//!    (REQ-91), and the stored item comes back through the MCP `get_item`
//!    (REQ-3, REQ-74);
//! 6. English, German, Spanish and Portuguese text is searchable (REQ-93);
//! 7. with the process running an original is fetched; with it stopped the
//!    read answers `503`, the stored text and the search stay (REQ-94, REQ-75);
//! 8. the dashboard shows the source online and offline, its item counts, its
//!    last change and the search traffic (REQ-97);
//! 9. revoking removes the sources, items and chunks and stops the token; the
//!    Rinnsal may register again (REQ-79, REQ-96);
//! 10. it reads its source and never changes it (REQ-81).

mod common;

use std::path::PathBuf;
use std::time::Duration;

use base64::Engine as _;
use common::{attr, pending_section, source_row, tool_result, tool_structured, McpHarness};
use hausteich_client::ProposedSource;
use hausteich_rinnsal_folder::config::{RinnsalConfig as FolderConfig, RootConfig};
use hausteich_rinnsal_folder::rinnsal::{
    RegistrationDecision as FolderDecision, Rinnsal as FolderRinnsal,
};
use hausteich_test_pond::TestPond;
use serde_json::{json, Value};

/// The files that stay in the folder for the whole scenario: all five named
/// items and one file in each of the four languages.
const FILES: [(&str, &str); 9] = [
    (
        "offers/heat-pump-offer.txt",
        "The heat pump offer from the spring promotion includes installation and a five year \
         warranty. Total price is 12400 euros.",
    ),
    (
        "letters/dentist-appointment.txt",
        "Reminder of your dentist appointment on Tuesday at the clinic. Please bring your \
         insurance card.",
    ),
    (
        "offers/kitchen-renovation-quote.txt",
        "The kitchen renovation quote covers oak cabinets, new countertops and electrical work in \
         the ground floor.",
    ),
    (
        "travel/barcelona-holiday-flat.txt",
        "Booking confirmation for the holiday flat in Barcelona near the beach, breakfast \
         included for seven nights.",
    ),
    (
        "tax/lisbon-property-tax.txt",
        "Annual property tax notice for the Lisbon apartment, payment deadline is the end of \
         May.",
    ),
    (
        "german/waermepumpe.txt",
        "Die jährliche Wartung der Wärmepumpe mit Zubehör ist für März geplant. Bitte \
         bestätigen Sie den Termin.",
    ),
    (
        "spanish/bomba-calor.txt",
        "Presupuesto para la bomba de calor con instalación y mantenimiento anual.",
    ),
    (
        "portuguese/manutencao.txt",
        "Orçamento para a manutenção da bomba de calor com certificação energética.",
    ),
    // The file the owner changes. The two invented markers are only in the
    // file, so the search can tell the old text from the new one.
    (
        "car/car-insurance-renewal.txt",
        "The car insurance renewal quote is obsoletepremium for the previous vehicle.",
    ),
];

/// The file the owner removes from the folder.
const REMOVED: (&str, &str) = (
    "newsletter/old-newsletter.txt",
    "This oldnewsletter item will be removed from the folder after the first pass.",
);

/// The changed file's new text.
const CAR_NEW: &str =
    "The car insurance renewal quote is replacementpremium for the new electric vehicle.";

/// A folder of its own for one computer, with its own home directory so the
/// walk's symlink check sees an ordinary tree.
struct Computer {
    _dir: tempfile::TempDir,
    root: PathBuf,
}

impl Computer {
    fn new() -> Self {
        let dir = tempfile::tempdir().expect("tempdir");
        let root = std::fs::canonicalize(dir.path())
            .expect("canonical temp dir")
            .join("home")
            .join("docs");
        std::fs::create_dir_all(&root).expect("root");
        Self { _dir: dir, root }
    }

    /// Writes a file below the root, below `relative` (which may hold `/`).
    fn write(&self, relative: &str, content: impl AsRef<[u8]>) -> PathBuf {
        let path = self.root.join(relative);
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).expect("parent directories");
        }
        std::fs::write(&path, content).expect("write file");
        path
    }

    /// The path below the root, as the walk sees it.
    fn path(&self, relative: &str) -> PathBuf {
        self.root.join(relative)
    }
}

fn folder_config(ts: &TestPond, computer: &str, root: &std::path::Path) -> FolderConfig {
    FolderConfig {
        computer_name: computer.to_string(),
        server_url: ts.base_url(),
        fingerprint: ts.fingerprint(),
        state_file: ts
            .data_dir
            .join("state")
            .join(format!("folder-{computer}.json")),
        poll_interval_ms: 10,
        sync_interval_secs: 300,
        roots: vec![RootConfig {
            name: "docs".to_string(),
            path: root.to_path_buf(),
        }],
        blacklist: Vec::new(),
        skip_names: Vec::new(),
        max_file_bytes: 1024 * 1024,
        docling: None,
    }
}

/// The first ten hits of a search, best first (REQ-65).
async fn search_hits(ts: &TestPond, query: &str) -> Vec<Value> {
    let response = ts
        .client
        .post_json("/v1/search", &json!({"query": query, "limit": 10}))
        .await
        .expect("search request completes");
    assert_eq!(response.status, 200, "body: {}", response.text());
    let body: Value = response.json().expect("search JSON");
    let hits = body["hits"].as_array().expect("hits array").clone();
    assert!(hits.len() <= 10, "a search returns at most ten hits");
    hits
}

/// The one hit whose source and id are `source` and `id`, alone on the hit, so
/// the ranking puts it within the first ten and no look-alike stands in.
fn hit_of<'a>(hits: &'a [Value], source: &str, id: &str) -> &'a Value {
    hits.iter()
        .find(|hit| hit["source"] == source && hit["id"] == id)
        .unwrap_or_else(|| panic!("expected {source}/{id} within the first ten hits: {hits:?}"))
}

fn passages_of(hit: &Value) -> String {
    hit["passages"]
        .as_array()
        .expect("passages")
        .iter()
        .filter_map(|passage| passage["text"].as_str())
        .collect::<Vec<_>>()
        .join("\n")
}

/// Every hit in the first ten that carries `needle` in one of its passages.
fn hits_containing<'a>(hits: &'a [Value], needle: &str) -> Vec<&'a Value> {
    hits.iter()
        .filter(|hit| passages_of(hit).contains(needle))
        .collect()
}

#[tokio::test]
async fn tc_98_folder_rinnsal_follows_the_section_4_acceptance_points() {
    // The two markers the later assertions turn on. They are only in this
    // fixture; the scenario reads them here so a wording slip is caught before
    // the pond is started.
    assert!(FILES
        .iter()
        .any(|(_, text)| text.contains("obsoletepremium")));
    assert!(CAR_NEW.contains("replacementpremium"));
    assert!(REMOVED.1.contains("oldnewsletter"));

    let ts = TestPond::start().await;

    // 1. A long-running process beside the folders (REQ-32, REQ-41).
    let laptop = Computer::new();
    for (relative, text) in FILES.iter().chain(std::iter::once(&REMOVED)) {
        laptop.write(relative, text);
    }
    let config = folder_config(&ts, "laptop", &laptop.root);

    // 2. It registers, appears pending, is approved with an edited name and
    // holds the token it writes with (REQ-4 to REQ-8, REQ-96).
    let rinnsal = FolderRinnsal::new(config.clone()).expect("folder Rinnsal configuration");
    let pending = tokio::spawn({
        let rinnsal = rinnsal.clone();
        async move { rinnsal.load_or_register(Duration::from_millis(10)).await }
    });
    let registration_id = ts.wait_for_pending_registration().await;
    let html = ts.dashboard().await;
    assert!(pending_section(&html).contains("folder-laptop"));
    assert!(pending_section(&html).contains("laptop docs"));
    assert!(html.contains("source_0_name"), "owner can edit sources");
    let approved_name = "Laptop documents";
    ts.decide(&registration_id, "approve", &[approved_name])
        .await;
    let state = match tokio::time::timeout(Duration::from_secs(5), pending)
        .await
        .expect("registration finishes")
        .expect("registration task succeeds")
        .expect("registration approved")
    {
        FolderDecision::Approved(state) => state,
        FolderDecision::Denied => panic!("expected approval"),
    };
    assert_eq!(state.sources.len(), 1);
    let source = state.sources[0].clone();
    assert_eq!(source.name, approved_name);
    assert_eq!(source.kind, "file");
    assert_eq!(source.root, "docs");
    assert!(!source.token.is_empty());
    assert!(
        config.state_file.exists(),
        "approved tokens are stored locally"
    );
    let html = ts.dashboard().await;
    assert!(pending_section(&html).contains("No pending registrations"));
    assert!(source_row(&html, &source.id).contains(approved_name));
    assert_eq!(ts.online_marker(&source.id).await, "false");

    // 3. Everything in the root is in the pond; a second run delivers only
    // what changed (REQ-89).
    let first_sync = rinnsal.sync_once(&state).await.expect("initial sync");
    assert_eq!(first_sync.roots.len(), 1);
    assert_eq!(first_sync.roots[0].files, 10);
    assert_eq!(first_sync.roots[0].delivered, 10);
    assert_eq!(first_sync.roots[0].deleted, 0);
    assert_eq!(first_sync.roots[0].unchanged, 0);
    let second_sync = rinnsal.sync_once(&state).await.expect("idempotent sync");
    assert_eq!(second_sync.roots[0].files, 10);
    assert_eq!(second_sync.roots[0].delivered, 0);
    assert_eq!(second_sync.roots[0].deleted, 0);
    assert_eq!(second_sync.roots[0].unchanged, 10);

    let html = ts.dashboard().await;
    let row = source_row(&html, &source.id);
    assert_eq!(attr(row, "data-item-count=\""), "10");
    let chunk_count: u64 = attr(row, "data-chunk-count=\"")
        .parse()
        .expect("chunk count");
    assert!(chunk_count >= 10);
    assert_ne!(attr(row, "data-last-item-change=\""), "");

    // The long-poll: while the process runs, the source is online.
    let fetch_service = tokio::spawn({
        let rinnsal = rinnsal.clone();
        let state = state.clone();
        async move { rinnsal.serve_fetches(&state).await }
    });
    ts.wait_for_online(&source.id, true, Duration::from_secs(5))
        .await;

    // The MCP adapter offers the three read-only tools and nothing more
    // (REQ-72).
    let mut mcp = McpHarness::new(ts.client.clone());
    let initialize = mcp.initialize().await;
    assert_eq!(initialize["result"]["serverInfo"]["name"], "hausteich-mcp");
    let mut tools = mcp.tools_list().await;
    tools.sort();
    assert_eq!(tools, vec!["get_item", "get_original", "search"]);

    // 5. The owner describes five files and finds each within the first ten
    // hits (REQ-91); the MCP `get_item` returns the stored text (REQ-3,
    // REQ-74).
    let mut heat_hit = Value::Null;
    for (description, id, title) in [
        (
            "the heat pump offer from spring promotion",
            "offers/heat-pump-offer.txt",
            "heat-pump-offer.txt",
        ),
        (
            "dentist appointment at the clinic",
            "letters/dentist-appointment.txt",
            "dentist-appointment.txt",
        ),
        (
            "kitchen renovation quote for oak cabinets",
            "offers/kitchen-renovation-quote.txt",
            "kitchen-renovation-quote.txt",
        ),
        (
            "Barcelona holiday flat near the beach",
            "travel/barcelona-holiday-flat.txt",
            "barcelona-holiday-flat.txt",
        ),
        (
            "Lisbon property tax payment deadline",
            "tax/lisbon-property-tax.txt",
            "lisbon-property-tax.txt",
        ),
    ] {
        let hits = search_hits(&ts, description).await;
        let hit = hit_of(&hits, &source.id, id).clone();
        assert_eq!(hit["title"], title);
        assert_eq!(hit["source"], source.id);
        assert!(!passages_of(&hit).is_empty(), "the hit carries passages");
        if id == "offers/heat-pump-offer.txt" {
            heat_hit = hit;
        }
    }
    // A hit carries no `kind` (REQ-65); the source's kind is what search
    // filters on (REQ-64), and this source is a `file` source.
    let kind_hits: Value = ts
        .client
        .post_json(
            "/v1/search",
            &json!({"query": "heat pump offer", "filters": {"kinds": ["file"]}, "limit": 10}),
        )
        .await
        .expect("filtered search completes")
        .json()
        .expect("filtered search JSON");
    hit_of(
        kind_hits["hits"].as_array().expect("hits"),
        &source.id,
        "offers/heat-pump-offer.txt",
    );
    let wrong_kind: Value = ts
        .client
        .post_json(
            "/v1/search",
            &json!({"query": "heat pump offer", "filters": {"kinds": ["mail"]}, "limit": 10}),
        )
        .await
        .expect("filtered search completes")
        .json()
        .expect("filtered search JSON");
    assert!(
        wrong_kind["hits"]
            .as_array()
            .expect("hits")
            .iter()
            .all(|hit| hit["source"] != source.id),
        "the folder's items are not mail: {wrong_kind}"
    );
    let heat_id = heat_hit["id"].as_str().expect("heat item id").to_string();
    let item_response = mcp
        .call_tool("get_item", json!({"source": source.id, "id": heat_id}))
        .await;
    assert_eq!(tool_result(&item_response)["isError"], false);
    let item = tool_structured(&item_response);
    assert_eq!(item["title"], "heat-pump-offer.txt");
    assert!(item["text"]
        .as_str()
        .expect("stored text")
        .contains("spring promotion"));

    // 6. English, German, Spanish and Portuguese text is searchable (REQ-93).
    for (query, id) in [
        ("heat pump offer", "offers/heat-pump-offer.txt"),
        ("Wärmepumpe Wartung", "german/waermepumpe.txt"),
        ("instalación bomba de calor", "spanish/bomba-calor.txt"),
        ("manutenção orçamento", "portuguese/manutencao.txt"),
    ] {
        let hits = search_hits(&ts, query).await;
        hit_of(&hits, &source.id, id);
    }

    // 4. The owner changes one file and removes another. The next run
    // replaces the one and removes the other; the search follows (REQ-90,
    // REQ-92).
    let obsolete = search_hits(&ts, "obsoletepremium").await;
    let car_hit = hit_of(&obsolete, &source.id, "car/car-insurance-renewal.txt");
    let car_id = car_hit["id"].as_str().expect("car item id").to_string();
    assert_eq!(hits_containing(&obsolete, "obsoletepremium").len(), 1);

    laptop.write("car/car-insurance-renewal.txt", CAR_NEW);
    std::fs::remove_file(laptop.path(REMOVED.0)).expect("remove the newsletter file");
    let change_sync = rinnsal.sync_once(&state).await.expect("changed sync");
    assert_eq!(change_sync.roots[0].files, 9);
    assert_eq!(
        change_sync.roots[0].delivered, 1,
        "{:?}",
        change_sync.roots[0]
    );
    assert_eq!(
        change_sync.roots[0].deleted, 1,
        "{:?}",
        change_sync.roots[0]
    );
    assert_eq!(
        change_sync.roots[0].unchanged, 8,
        "{:?}",
        change_sync.roots[0]
    );

    let stale = search_hits(&ts, "obsoletepremium").await;
    assert!(
        hits_containing(&stale, "obsoletepremium").is_empty(),
        "the old text leaves the search: {stale:?}"
    );
    let fresh = search_hits(&ts, "replacementpremium").await;
    let fresh_hit = hit_of(&fresh, &source.id, "car/car-insurance-renewal.txt");
    assert_eq!(fresh_hit["title"], "car-insurance-renewal.txt");
    assert_eq!(fresh_hit["container"], "car");
    assert_eq!(fresh_hit["content_hash"], fresh_hit["version"]);
    let changed = mcp
        .call_tool("get_item", json!({"source": source.id, "id": car_id}))
        .await;
    assert!(tool_structured(&changed)["text"]
        .as_str()
        .expect("changed text")
        .contains("replacementpremium"));
    let gone_removed = search_hits(&ts, "oldnewsletter").await;
    assert!(
        hits_containing(&gone_removed, "oldnewsletter").is_empty(),
        "the removed file leaves the search: {gone_removed:?}"
    );
    assert_eq!(
        ts.client
            .get_item(&source.id, "newsletter/old-newsletter.txt")
            .await
            .expect("item read")
            .status,
        404,
        "the removed file has no item any more"
    );

    // 7. With the process running, the original comes back byte for byte
    // (REQ-94, REQ-75).
    ts.wait_for_online(&source.id, true, Duration::from_secs(5))
        .await;
    let online_original = mcp
        .call_tool("get_original", json!({"source": source.id, "id": heat_id}))
        .await;
    assert_eq!(
        tool_result(&online_original)["isError"],
        false,
        "online original fetch: {online_original}"
    );
    let original = tool_structured(&online_original);
    assert_eq!(original["title"], "heat-pump-offer.txt");
    assert_eq!(original["source"], source.id);
    assert_eq!(original["id"], heat_id);
    assert_eq!(original["size"], FILES[0].1.len());
    let decoded = base64::engine::general_purpose::STANDARD
        .decode(original["content_base64"].as_str().expect("base64"))
        .expect("valid base64 original");
    assert_eq!(decoded, FILES[0].1.as_bytes());

    // Stop the process: the long-poll closes, the source goes offline, an
    // original answers `503` and never falls back to the stored text, and the
    // stored text and the search stay (REQ-94, REQ-70, REQ-75).
    fetch_service.abort();
    let _ = fetch_service.await;
    ts.wait_for_online(&source.id, false, Duration::from_secs(5))
        .await;
    let offline_original = mcp
        .call_tool("get_original", json!({"source": source.id, "id": heat_id}))
        .await;
    assert_eq!(tool_result(&offline_original)["isError"], true);
    assert_eq!(
        tool_structured(&offline_original),
        &json!({"status": 503, "retry_after_seconds": 30})
    );
    assert!(
        !offline_original.to_string().contains("spring promotion"),
        "503 carries no stored text: {offline_original}"
    );
    let offline_item = mcp
        .call_tool("get_item", json!({"source": source.id, "id": heat_id}))
        .await;
    assert_eq!(tool_result(&offline_item)["isError"], false);
    assert!(tool_structured(&offline_item)["text"]
        .as_str()
        .expect("stored text while offline")
        .contains("spring promotion"));
    let offline_search = search_hits(&ts, "heat pump offer").await;
    hit_of(&offline_search, &source.id, &heat_id);

    // 8. The dashboard shows the offline source, its counts, its last change,
    // the database size and the search traffic (REQ-97).
    let html = ts.dashboard().await;
    let row = source_row(&html, &source.id);
    assert_eq!(ts.online_marker(&source.id).await, "false");
    assert!(row.contains(approved_name));
    assert_eq!(attr(row, "data-item-count=\""), "9");
    let remaining_chunks: u64 = attr(row, "data-chunk-count=\"")
        .parse()
        .expect("chunk count after change and removal");
    assert_eq!(
        remaining_chunks,
        chunk_count - 1,
        "one removed one-chunk file removes exactly one chunk"
    );
    assert_ne!(attr(row, "data-last-item-change=\""), "");
    // Every read-only search the scenario made went through this interface,
    // MCP and direct; the kind probe carries no query and is counted by the
    // interface as it counts it. The count is at least the MCP searches.
    let searches: usize = attr(&html, "data-search-count=\"")
        .parse()
        .expect("search count");
    assert!(
        searches >= mcp.search_calls,
        "the search traffic is counted: {searches} < {}",
        mcp.search_calls
    );
    let latency: u64 = attr(&html, "data-search-total-latency-micros=\"")
        .parse()
        .expect("search latency");
    assert!(latency > 0);
    assert_eq!(attr(&html, "data-failed-auth-count=\""), "0");
    let database_size: u64 = attr(&html, "data-database-size-bytes=\"")
        .parse()
        .expect("database size");
    assert!(database_size > 0);
    assert!(!html.contains("obsoletepremium"));
    assert!(!html.contains("heat pump offer text"));

    // 9. Revoking removes the source, its items and chunks, and its token stops
    // working; the Rinnsal may register again (REQ-79, REQ-96).
    let revoked = ts
        .client
        .post_form(
            &format!("/admin/registrations/{registration_id}/revoke"),
            &[],
        )
        .await
        .expect("revoke request completes");
    assert_eq!(revoked.status, 303);
    let html = ts.dashboard().await;
    assert!(!html.contains(&format!("data-source-id=\"{}\"", source.id)));
    assert!(!html.contains(approved_name));
    let revoked_search = search_hits(&ts, "heat pump offer").await;
    assert!(
        hits_containing(&revoked_search, "spring promotion").is_empty(),
        "a revoked Rinnsal leaves no searchable item: {revoked_search:?}"
    );
    assert_eq!(
        ts.client
            .get_item(&source.id, &heat_id)
            .await
            .expect("item read")
            .status,
        404
    );
    let revoked_put = ts
        .client
        .put_item(
            &source.id,
            "after-revoke",
            &source.token,
            &hausteich_client::ItemPayload {
                version: "v1".to_string(),
                format: "text/plain".to_string(),
                text: "x".to_string(),
                ..Default::default()
            },
        )
        .await
        .expect("PUT request completes");
    assert_eq!(revoked_put.status, 401);

    let fresh_registration = ts
        .client
        .register(
            "folder-laptop",
            &[ProposedSource {
                name: "Laptop documents".to_string(),
                kind: "file".to_string(),
            }],
        )
        .await
        .expect("registration after revocation succeeds");
    let approved = ts
        .client
        .post_form(
            &format!(
                "/admin/registrations/{}",
                fresh_registration.registration_id
            ),
            &[
                ("action", "approve"),
                ("source_0_name", "Laptop documents again"),
            ],
        )
        .await
        .expect("approval after revocation completes");
    assert_eq!(approved.status, 303);

    // 10. It reads its source and never changes it (REQ-81).
    for (relative, text) in FILES.iter() {
        // The owner's own edit is the one file whose text moved; every other
        // file is read back exactly as it was written.
        let expected = if *relative == "car/car-insurance-renewal.txt" {
            CAR_NEW
        } else {
            text
        };
        assert_eq!(
            std::fs::read_to_string(laptop.path(relative)).expect("read the file"),
            expected,
            "{relative} holds only what the owner wrote"
        );
    }
    assert!(
        !laptop.path(REMOVED.0).exists(),
        "the Rinnsal never puts a removed file back"
    );
}
