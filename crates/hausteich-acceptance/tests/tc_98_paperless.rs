//! TC-98 (REQ-98): the paperless-ngx Rinnsal walks the same acceptance points
//! as the IMAP first cut (`first_cut.rs`), in the order of section 4.
//!
//! The points, in the order of section 4, with 4.3 the paperless Rinnsal's own:
//!
//! 1. it is a long-running process beside the archive (REQ-32, REQ-47, REQ-87);
//! 2. it registers one source of kind `document`, appears pending, is approved
//!    with an edited name and holds a token (REQ-4 to REQ-8, REQ-48, REQ-96);
//! 3. everything in its archive is in the pond, and a second run delivers only
//!    what changed (REQ-89); a document in the trash is not listed and a
//!    restored one is delivered (REQ-48, REQ-90);
//! 4. a changed and a removed document are changed and removed in the pond on
//!    the next run (REQ-90, REQ-92);
//! 5. the owner describes five documents and finds each within the ten best
//!    hits (REQ-91), and the stored item comes back through the MCP `get_item`
//!    (REQ-3, REQ-74);
//! 6. English, German, Spanish and Portuguese text is searchable (REQ-93);
//! 7. with the process running an original is fetched; with it stopped the
//!    read answers `503`, the stored text and the search stay (REQ-94, REQ-75);
//! 8. the dashboard shows the source online and offline, its item counts, its
//!    last change and the search traffic (REQ-97);
//! 9. revoking removes the sources, items and chunks and stops the token; the
//!    Rinnsal may register again (REQ-79, REQ-96);
//! 10. it reads the archive and never changes it (REQ-47, REQ-81).

mod common;

use std::time::Duration;

use base64::Engine as _;
use common::{attr, pending_section, source_row, tool_result, tool_structured, McpHarness};
use hausteich_acceptance::mock_paperless::{MockDocument, MockPaperless, TOKEN};
use hausteich_client::ProposedSource;
use hausteich_rinnsal_paperless::config::{PaperlessConfig, RinnsalConfig as PaperlessConfigFile};
use hausteich_rinnsal_paperless::rinnsal::{
    RegistrationDecision as PaperlessDecision, Rinnsal as PaperlessRinnsal,
};
use hausteich_test_pond::TestPond;
use serde_json::{json, Value};

/// The five documents the owner names in advance, plus one in each of the four
/// languages, and the two whose arrival and departure the later points turn
/// on. The content is the text the archive extracted, which is what the
/// Rinnsal delivers (REQ-49).
const DOCUMENTS: [(u64, &str, &str); 10] = [
    (
        1,
        "Heat pump offer",
        "The heat pump offer from the spring promotion includes installation and a five year \
         warranty. Total price is 12400 euros.",
    ),
    (
        2,
        "Dentist appointment",
        "Reminder of your dentist appointment on Tuesday at the clinic. Please bring your \
         insurance card.",
    ),
    (
        3,
        "Kitchen renovation quote",
        "The kitchen renovation quote covers oak cabinets, new countertops and electrical work in \
         the ground floor.",
    ),
    (
        4,
        "Barcelona holiday flat",
        "Booking confirmation for the holiday flat in Barcelona near the beach, breakfast \
         included for seven nights.",
    ),
    (
        5,
        "Lisbon property tax",
        "Annual property tax notice for the Lisbon apartment, payment deadline is the end of \
         May.",
    ),
    (
        6,
        "Wartung Wärmepumpe",
        "Die jährliche Wartung der Wärmepumpe mit Zubehör ist für März geplant. Bitte \
         bestätigen Sie den Termin.",
    ),
    (
        7,
        "Presupuesto bomba de calor",
        "Presupuesto para la bomba de calor con instalación y mantenimiento anual.",
    ),
    (
        8,
        "Orçamento manutenção",
        "Orçamento para a manutenção da bomba de calor com certificação energética.",
    ),
    // The document the owner changes. The two invented markers are only in the
    // content, so the search can tell the old text from the new one.
    (
        9,
        "Car insurance renewal",
        "The car insurance renewal quote is obsoletepremium for the previous vehicle.",
    ),
    // The document the owner moves to the trash.
    (
        10,
        "Old newsletter",
        "This oldnewsletter item will be moved to the trash after the first pass.",
    ),
];

/// The changed document's new content.
const CAR_NEW: &str =
    "The car insurance renewal quote is replacementpremium for the new electric vehicle.";

fn document(id: u64, title: &str, content: &str) -> MockDocument {
    let mut document = MockDocument::new(id, title, format!("pdf bytes of {title}").into_bytes());
    document.content = content.to_string();
    document
}

fn paperless_config(ts: &TestPond, archive_url: &str, name: &str) -> PaperlessConfigFile {
    PaperlessConfigFile {
        server_url: ts.base_url(),
        fingerprint: ts.fingerprint(),
        rinnsal_name: name.to_string(),
        state_file: ts.data_dir.join("state").join("paperless.json"),
        poll_interval_ms: 10,
        sync_interval_secs: 300,
        paperless: PaperlessConfig {
            url: archive_url.to_string(),
            token: TOKEN.to_string(),
        },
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

/// The one hit whose source and id are `source` and `id`, within the first ten.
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
async fn tc_98_paperless_rinnsal_follows_the_section_4_acceptance_points() {
    // The markers the later assertions turn on are only in this fixture.
    assert!(DOCUMENTS
        .iter()
        .any(|(_, _, text)| text.contains("obsoletepremium")));
    assert!(CAR_NEW.contains("replacementpremium"));
    assert!(DOCUMENTS
        .iter()
        .any(|(_, _, text)| text.contains("oldnewsletter")));

    let ts = TestPond::start().await;

    // 1. A long-running process beside the archive, which it only reads
    // (REQ-32, REQ-47).
    let paperless = MockPaperless::start(
        DOCUMENTS
            .iter()
            .map(|(id, title, content)| document(*id, title, content))
            .collect(),
    )
    .await;
    let config = paperless_config(&ts, &paperless.base_url(), "paperless-home");

    // 2. One proposed source of kind `document`, approved with an edited name,
    // and the token (REQ-4 to REQ-8, REQ-48, REQ-96).
    let rinnsal = PaperlessRinnsal::new(config.clone()).expect("paperless Rinnsal configuration");
    let pending = tokio::spawn({
        let rinnsal = rinnsal.clone();
        async move { rinnsal.load_or_register(Duration::from_millis(10)).await }
    });
    let registration_id = ts.wait_for_pending_registration().await;
    let html = ts.dashboard().await;
    assert!(pending_section(&html).contains("paperless-home"));
    assert!(pending_section(&html).contains("paperless-home"));
    assert!(html.contains("source_0_name"), "owner can edit sources");
    let approved_name = "Paperless archive";
    ts.decide(&registration_id, "approve", &[approved_name])
        .await;
    let state = match tokio::time::timeout(Duration::from_secs(5), pending)
        .await
        .expect("registration finishes")
        .expect("registration task succeeds")
        .expect("registration approved")
    {
        PaperlessDecision::Approved(state) => state,
        PaperlessDecision::Denied => panic!("expected approval"),
    };
    assert_eq!(state.sources.len(), 1);
    let source = state.sources[0].clone();
    assert_eq!(source.name, approved_name);
    assert_eq!(source.kind, "document");
    assert!(!source.token.is_empty());
    assert!(
        config.state_file.exists(),
        "approved tokens are stored locally"
    );
    let html = ts.dashboard().await;
    assert!(pending_section(&html).contains("No pending registrations"));
    assert!(source_row(&html, &source.id).contains(approved_name));
    assert_eq!(ts.online_marker(&source.id).await, "false");

    // 3. Everything the archive lists is in the pond; a second run delivers
    // only what changed (REQ-89), and the trash is skipped (REQ-48).
    let first_sync = rinnsal.sync_once(&state).await.expect("initial sync");
    assert_eq!(first_sync.documents, 10);
    assert_eq!(first_sync.delivered, 10);
    assert_eq!(first_sync.deleted, 0);
    assert_eq!(first_sync.unchanged, 0);
    let second_sync = rinnsal.sync_once(&state).await.expect("idempotent sync");
    assert_eq!(second_sync.documents, 10);
    assert_eq!(second_sync.delivered, 0);
    assert_eq!(second_sync.deleted, 0);
    assert_eq!(second_sync.unchanged, 10);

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

    // 5. The owner describes five documents and finds each within the first
    // ten hits (REQ-91); the MCP `get_item` returns the stored text (REQ-3,
    // REQ-74).
    let mut heat_id = String::new();
    for (description, id, title) in [
        (
            "the heat pump offer from spring promotion",
            1,
            "Heat pump offer",
        ),
        (
            "dentist appointment at the clinic",
            2,
            "Dentist appointment",
        ),
        (
            "kitchen renovation quote for oak cabinets",
            3,
            "Kitchen renovation quote",
        ),
        (
            "Barcelona holiday flat near the beach",
            4,
            "Barcelona holiday flat",
        ),
        (
            "Lisbon property tax payment deadline",
            5,
            "Lisbon property tax",
        ),
    ] {
        let hits = search_hits(&ts, description).await;
        let hit = hit_of(&hits, &source.id, &id.to_string()).clone();
        assert_eq!(hit["title"], title);
        assert_eq!(hit["source"], source.id);
        assert!(!passages_of(&hit).is_empty(), "the hit carries passages");
        if id == 1 {
            heat_id = hit["id"].as_str().expect("heat item id").to_string();
        }
    }
    let item_response = mcp
        .call_tool("get_item", json!({"source": source.id, "id": heat_id}))
        .await;
    assert_eq!(tool_result(&item_response)["isError"], false);
    let item = tool_structured(&item_response);
    assert_eq!(item["title"], "Heat pump offer");
    assert!(item["text"]
        .as_str()
        .expect("stored text")
        .contains("spring promotion"));

    // A hit carries no `kind` (REQ-65); the source's kind is what search
    // filters on (REQ-64), and this source is a `document` source.
    let kind_hits: Value = ts
        .client
        .post_json(
            "/v1/search",
            &json!({"query": "heat pump offer", "filters": {"kinds": ["document"]}, "limit": 10}),
        )
        .await
        .expect("filtered search completes")
        .json()
        .expect("filtered search JSON");
    hit_of(
        kind_hits["hits"].as_array().expect("hits"),
        &source.id,
        &heat_id,
    );
    let wrong_kind: Value = ts
        .client
        .post_json(
            "/v1/search",
            &json!({"query": "heat pump offer", "filters": {"kinds": ["file"]}, "limit": 10}),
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
        "the archive's documents are not folder files: {wrong_kind}"
    );

    // 6. English, German, Spanish and Portuguese text is searchable (REQ-93).
    for (query, id) in [
        ("heat pump offer", 1),
        ("Wärmepumpe Wartung", 6),
        ("instalación bomba de calor", 7),
        ("manutenção orçamento", 8),
    ] {
        let hits = search_hits(&ts, query).await;
        hit_of(&hits, &source.id, &id.to_string());
    }

    // 4. The owner changes one document and moves another to the trash. The
    // next run replaces the one and removes the other; the search follows
    // (REQ-48, REQ-90, REQ-92).
    let obsolete = search_hits(&ts, "obsoletepremium").await;
    hit_of(&obsolete, &source.id, "9");
    assert_eq!(hits_containing(&obsolete, "obsoletepremium").len(), 1);
    paperless.update(9, |document| {
        document.content = CAR_NEW.to_string();
        document.modified = "2026-04-01T10:26:53Z".to_string();
    });
    paperless.trash(10);
    let change_sync = rinnsal.sync_once(&state).await.expect("changed sync");
    assert_eq!(change_sync.documents, 9);
    assert_eq!(change_sync.delivered, 1, "the changed document");
    assert_eq!(change_sync.unchanged, 8);
    assert_eq!(change_sync.deleted, 1, "the trashed document");

    let stale = search_hits(&ts, "obsoletepremium").await;
    assert!(
        hits_containing(&stale, "obsoletepremium").is_empty(),
        "the old text leaves the search: {stale:?}"
    );
    let fresh = search_hits(&ts, "replacementpremium").await;
    let fresh_hit = hit_of(&fresh, &source.id, "9");
    assert_eq!(fresh_hit["title"], "Car insurance renewal");
    let changed = mcp
        .call_tool("get_item", json!({"source": source.id, "id": "9"}))
        .await;
    assert!(tool_structured(&changed)["text"]
        .as_str()
        .expect("changed text")
        .contains("replacementpremium"));
    let gone = search_hits(&ts, "oldnewsletter").await;
    assert!(
        hits_containing(&gone, "oldnewsletter").is_empty(),
        "the trashed document leaves the search: {gone:?}"
    );
    assert_eq!(
        ts.client
            .get_item(&source.id, "10")
            .await
            .expect("item read")
            .status,
        404,
        "the trashed document has no item any more"
    );

    // A document restored from the trash is delivered again on the next sync
    // (REQ-48).
    paperless.restore(10);
    let restore_sync = rinnsal.sync_once(&state).await.expect("restore sync");
    assert_eq!(restore_sync.documents, 10);
    assert_eq!(restore_sync.delivered, 1, "the restored document");
    assert_eq!(restore_sync.deleted, 0);
    let restored = search_hits(&ts, "oldnewsletter").await;
    hit_of(&restored, &source.id, "10");

    // 7. With the process running, the original is the uploaded file
    // (REQ-49, REQ-94, REQ-75).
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
    assert_eq!(original["title"], "Heat pump offer");
    assert_eq!(original["media_type"], "application/pdf");
    assert_eq!(original["source"], source.id);
    assert_eq!(original["id"], heat_id);
    let decoded = base64::engine::general_purpose::STANDARD
        .decode(original["content_base64"].as_str().expect("base64"))
        .expect("valid base64 original");
    assert_eq!(decoded, paperless.document(1).original);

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
    assert_eq!(
        attr(row, "data-item-count=\""),
        "10",
        "the changed and the restored document are items"
    );
    let remaining_chunks: u64 = attr(row, "data-chunk-count=\"")
        .parse()
        .expect("chunk count after change and restore");
    assert!(
        remaining_chunks > 0 && remaining_chunks <= chunk_count + 1,
        "the chunks follow the 10 documents in the pond: {remaining_chunks}"
    );
    assert_ne!(attr(row, "data-last-item-change=\""), "");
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
    assert!(!html.contains("spring promotion"));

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
            "paperless-home",
            &[ProposedSource {
                name: "Paperless archive".to_string(),
                kind: "document".to_string(),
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
                ("source_0_name", "Paperless archive again"),
            ],
        )
        .await
        .expect("approval after revocation completes");
    assert_eq!(approved.status, 303);

    // 10. It reads the archive and never changes it (REQ-47, REQ-81).
    assert!(paperless.writes().is_empty(), "{:?}", paperless.writes());
    assert!(
        paperless.unexpected().is_empty(),
        "{:?}",
        paperless.unexpected()
    );
}
