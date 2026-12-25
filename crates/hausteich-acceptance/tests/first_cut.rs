mod common;

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::time::Duration;

use base64::Engine as _;
use common::{
    attr, pending_section, source_row, tool_result, tool_structured, McpHarness, TestHausteich,
};
use hausteich_acceptance::mock_imap::{MockImapServer, MockMailbox, MockMessage};
use hausteich_client::{ItemPayload, ProposedSource, RegistrationState};
use hausteich_rinnsal_imap::config::{MailboxConfig, RinnsalConfig};
use hausteich_rinnsal_imap::rinnsal::{RegistrationDecision, Rinnsal};
use serde_json::{json, Value};

const DATE: &str = "Sat, 14 Mar 2026 10:26:53 +0100";

fn raw_message(subject: &str, message_id: &str, from: &str, body: &str) -> Vec<u8> {
    let subject = if subject.is_ascii() {
        subject.to_string()
    } else {
        format!(
            "=?UTF-8?B?{}?=",
            base64::engine::general_purpose::STANDARD.encode(subject)
        )
    };
    format!(
        "MIME-Version: 1.0\r\n\
         From: {from}\r\n\
         To: bob@example.test\r\n\
         Date: {DATE}\r\n\
         Subject: {subject}\r\n\
         Message-ID: <{message_id}>\r\n\
         Content-Type: text/plain; charset=utf-8\r\n\
         \r\n\
         {body}\r\n"
    )
    .into_bytes()
}

fn mailbox_cfg(name: &str, port: u16, folders: &[&str]) -> MailboxConfig {
    MailboxConfig {
        name: name.to_string(),
        host: "127.0.0.1".to_string(),
        port,
        tls: false,
        username: "alice@example.test".to_string(),
        password: "synthetic-password".to_string(),
        folders: folders.iter().map(|folder| folder.to_string()).collect(),
    }
}

fn rinnsal_config_named(
    ts: &TestHausteich,
    name: &str,
    state_file: PathBuf,
    mailboxes: Vec<MailboxConfig>,
) -> RinnsalConfig {
    RinnsalConfig {
        server_url: ts.base_url(),
        fingerprint: ts.fingerprint(),
        rinnsal_name: name.to_string(),
        state_file,
        poll_interval_ms: 10,
        sync_interval_secs: 300,
        mailboxes,
    }
}

fn rinnsal_config(
    ts: &TestHausteich,
    state_file: PathBuf,
    mailboxes: Vec<MailboxConfig>,
) -> RinnsalConfig {
    rinnsal_config_named(ts, "imap-home", state_file, mailboxes)
}

fn search_hits(response: &Value) -> Vec<Value> {
    let result = tool_result(response);
    assert_eq!(result["isError"], false, "search failed: {response}");
    result["structuredContent"]["hits"]
        .as_array()
        .expect("hits array")
        .clone()
}

fn hits_contain(hits: &[Value], needle: &str) -> bool {
    hits.iter().any(|hit| {
        hit["passages"].as_array().is_some_and(|passages| {
            passages.iter().any(|passage| {
                passage["text"]
                    .as_str()
                    .is_some_and(|text| text.contains(needle))
            })
        })
    })
}

fn search_hit_in_first_ten(response: &Value, locator: &str) -> (usize, Value) {
    let hits = search_hits(response);
    assert!(hits.len() <= 10, "a search returns at most ten hits");
    let (index, hit) = hits
        .iter()
        .enumerate()
        .find(|(_, hit)| hit["locator"] == locator)
        .unwrap_or_else(|| panic!("expected locator {locator} in hits: {hits:?}"));
    assert!(index < 10, "expected hit within the first ten hits");
    (index, hit.clone())
}

async fn put_payload(
    ts: &TestHausteich,
    source_id: &str,
    token: &str,
    id: &str,
    text: &str,
) -> hausteich_client::ClientResponse {
    let payload = ItemPayload {
        version: "v1".to_string(),
        format: "text/plain".to_string(),
        text: text.to_string(),
        ..Default::default()
    };
    ts.client
        .put_item(source_id, id, token, &payload)
        .await
        .expect("PUT request completes")
}

// TC-1, TC-3, TC-72, TC-73, TC-74, TC-75, TC-79, TC-91, TC-92, TC-93,
// TC-94, TC-96, TC-97: the first-cut acceptance scenario assembles the HTTPS
// server, admin UI, IMAP Rinnsal, mock IMAP mailbox and MCP adapter. It
// registers and approves a Rinnsal, syncs a mailbox, finds five named items
// and four languages, follows changed and deleted items, fetches originals
// online and offline (including a gone original), checks the dashboard and
// revokes the Rinnsal.
#[tokio::test]
async fn tc_01_tc_03_tc_72_tc_73_tc_74_tc_75_tc_79_tc_91_tc_92_tc_93_tc_94_tc_96_tc_97_first_cut_end_to_end(
) {
    let ts = TestHausteich::start().await;

    let heat_raw = raw_message(
        "Heat pump offer",
        "heat-offer@example.test",
        "Alice Example <alice@example.test>",
        "The heat pump offer from the spring promotion includes installation and a five year warranty. Total price is 12400 euros.",
    );
    let dentist_raw = raw_message(
        "Dentist appointment",
        "dentist@example.test",
        "Dental Clinic <clinic@example.test>",
        "Reminder of your dentist appointment on Tuesday at the clinic. Please bring your insurance card.",
    );
    let kitchen_raw = raw_message(
        "Kitchen renovation quote",
        "kitchen@example.test",
        "Builder <builder@example.test>",
        "The kitchen renovation quote covers oak cabinets, new countertops and electrical work in the ground floor.",
    );
    let barcelona_raw = raw_message(
        "Barcelona holiday flat",
        "barcelona@example.test",
        "Travel Desk <travel@example.test>",
        "Booking confirmation for the holiday flat in Barcelona near the beach, breakfast included for seven nights.",
    );
    let lisbon_raw = raw_message(
        "Lisbon property tax",
        "lisbon@example.test",
        "Accountant <accountant@example.test>",
        "Annual property tax notice for the Lisbon apartment, payment deadline is the end of May.",
    );
    let grocery_raw = raw_message(
        "Weekly grocery list",
        "grocery@example.test",
        "Household <home@example.test>",
        "Buy bread, milk, apples and coffee before Saturday.",
    );
    let garden_raw = raw_message(
        "Garden watering schedule",
        "garden@example.test",
        "Household <home@example.test>",
        "Water the tomato plants every morning and trim the hedge in June.",
    );
    let book_raw = raw_message(
        "Book club minutes",
        "bookclub@example.test",
        "Book Club <books@example.test>",
        "Discussion of chapter four, next meeting planned for Thursday evening.",
    );
    let bike_raw = raw_message(
        "Bike repair receipt",
        "bike@example.test",
        "Bike Shop <shop@example.test>",
        "Replaced the rear tyre tube and adjusted the brakes on the city bicycle.",
    );
    let meter_raw = raw_message(
        "Electricity meter reading",
        "meter@example.test",
        "Utility <utility@example.test>",
        "Submitted the annual electricity meter reading to the utility company.",
    );
    let school_raw = raw_message(
        "School newsletter",
        "school@example.test",
        "School <school@example.test>",
        "Autumn term starts after the holidays; remember the bus pass form.",
    );
    let german_raw = raw_message(
        "Wartung Wärmepumpe",
        "german-waermepumpe@example.test",
        "Heizung <service@example.test>",
        "Die jährliche Wartung der Wärmepumpe mit Zubehör ist für März geplant. Bitte bestätigen Sie den Termin.",
    );
    let spanish_raw = raw_message(
        "Presupuesto bomba de calor",
        "spanish-calor@example.test",
        "Talleres <talleres@example.test>",
        "Presupuesto para la bomba de calor con instalación y mantenimiento anual.",
    );
    let portuguese_raw = raw_message(
        "Orçamento manutenção",
        "portuguese-calor@example.test",
        "Manutenção <manutencao@example.test>",
        "Orçamento para a manutenção da bomba de calor com certificação energética.",
    );
    let car_old_raw = raw_message(
        "Car insurance renewal",
        "car-insurance@example.test",
        "Insurance <insurance@example.test>",
        "The car insurance renewal quote is obsoletepremium for the previous vehicle.",
    );
    let newsletter_raw = raw_message(
        "Old newsletter",
        "newsletter@example.test",
        "Newsletter <news@example.test>",
        "This oldnewsletter item will be removed from the mailbox after the first pass.",
    );
    let car_new_raw = raw_message(
        "Car insurance renewal updated",
        "car-insurance@example.test",
        "Insurance <insurance@example.test>",
        "The car insurance renewal quote is replacementpremium for the new electric vehicle.",
    );

    let initial_messages = vec![
        MockMessage::new(1, &["\\Seen"], heat_raw.clone()),
        MockMessage::new(2, &[], dentist_raw.clone()),
        MockMessage::new(3, &["\\Seen"], kitchen_raw.clone()),
        MockMessage::new(4, &["\\Seen"], barcelona_raw.clone()),
        MockMessage::new(5, &[], lisbon_raw.clone()),
        MockMessage::new(6, &[], grocery_raw.clone()),
        MockMessage::new(7, &[], garden_raw.clone()),
        MockMessage::new(8, &[], book_raw.clone()),
        MockMessage::new(9, &[], bike_raw.clone()),
        MockMessage::new(10, &[], meter_raw.clone()),
        MockMessage::new(11, &[], school_raw.clone()),
        MockMessage::new(12, &[], german_raw.clone()),
        MockMessage::new(13, &[], spanish_raw.clone()),
        MockMessage::new(14, &[], portuguese_raw.clone()),
        MockMessage::new(15, &["\\Seen"], car_old_raw),
        MockMessage::new(16, &[], newsletter_raw.clone()),
    ];
    let mut mail = BTreeMap::new();
    mail.insert("INBOX".to_string(), MockMailbox::new(initial_messages));
    let imap = MockImapServer::start(mail).await;

    let state_file = ts.dir.path().join("state").join("first-cut.json");
    let config = rinnsal_config(
        &ts,
        state_file.clone(),
        vec![mailbox_cfg("Personal", imap.port(), &["INBOX"])],
    );
    let rinnsal = Rinnsal::new(config.clone()).expect("Rinnsal configuration is valid");

    let registration_task = tokio::spawn({
        let rinnsal = rinnsal.clone();
        async move { rinnsal.load_or_register(Duration::from_millis(10)).await }
    });
    let registration_id = ts.wait_for_pending_registration().await;
    let html = ts.dashboard().await;
    let pending = pending_section(&html);
    assert!(pending.contains("imap-home"), "pending registration shown");
    assert!(pending.contains("Personal"), "proposed source shown");
    assert!(html.contains("source_0_name"), "owner can edit sources");

    // Owner edits the proposed source name and saves while it stays pending.
    ts.decide_registration(&registration_id, "save", &[("Personal mailbox", "mail")])
        .await;
    let html = ts.dashboard().await;
    assert!(pending_section(&html).contains("Personal mailbox"));

    // Owner approves with the edited source.
    ts.decide_registration(&registration_id, "approve", &[("Personal mailbox", "mail")])
        .await;
    let decision = tokio::time::timeout(Duration::from_secs(5), registration_task)
        .await
        .expect("registration finishes")
        .expect("registration task succeeds")
        .expect("registration approved");
    let state = match decision {
        RegistrationDecision::Approved(state) => state,
        RegistrationDecision::Denied => panic!("expected approval"),
    };
    assert_eq!(state.sources.len(), 1);
    let source = state.sources[0].clone();
    assert_eq!(source.mailbox, "Personal");
    assert_eq!(source.name, "Personal mailbox");
    assert_eq!(source.kind, "mail");
    assert!(!source.token.is_empty());
    assert!(state_file.exists(), "approved tokens are stored locally");

    let html = ts.dashboard().await;
    assert!(pending_section(&html).contains("No pending registrations"));
    let row = source_row(&html, &source.id);
    assert!(row.contains("Personal mailbox"));
    assert_eq!(attr(row, "data-online=\""), "false");

    // Initial sync delivers everything; an immediate second run is a no-op.
    let first_sync = rinnsal.sync_once(&state).await.expect("initial sync");
    assert_eq!(first_sync.mailboxes.len(), 1);
    assert_eq!(first_sync.mailboxes[0].messages, 16);
    assert_eq!(first_sync.mailboxes[0].delivered, 16);
    assert_eq!(first_sync.mailboxes[0].deleted, 0);
    assert_eq!(first_sync.mailboxes[0].unchanged, 0);

    let second_sync = rinnsal.sync_once(&state).await.expect("idempotent sync");
    assert_eq!(second_sync.mailboxes[0].messages, 16);
    assert_eq!(second_sync.mailboxes[0].delivered, 0);
    assert_eq!(second_sync.mailboxes[0].deleted, 0);
    assert_eq!(second_sync.mailboxes[0].unchanged, 16);

    let html = ts.dashboard().await;
    let row = source_row(&html, &source.id);
    assert_eq!(attr(row, "data-item-count=\""), "16");
    let chunk_count: u64 = attr(row, "data-chunk-count=\"")
        .parse()
        .expect("chunk count");
    assert!(chunk_count >= 16);
    let last_change = attr(row, "data-last-item-change=\"");
    assert!(!last_change.is_empty() && last_change != "0");
    let database_size: u64 = attr(&html, "data-database-size-bytes=\"")
        .parse()
        .expect("database size");
    assert!(database_size > 0);

    // The Rinnsal holds the source fetch long-poll while it runs.
    let fetch_service = tokio::spawn({
        let rinnsal = rinnsal.clone();
        let state = state.clone();
        async move { rinnsal.serve_fetches(&state).await }
    });
    ts.wait_for_source_online(&source.id, true).await;
    let html = ts.dashboard().await;
    let row = source_row(&html, &source.id);
    assert_eq!(attr(row, "data-online=\""), "true");
    let last_seen: i64 = attr(row, "data-last-seen=\"")
        .parse()
        .expect("last seen timestamp");
    assert!(last_seen > 0);

    // MCP client initialization and the exact three read-only tools.
    let mut mcp = McpHarness::new(ts.client.clone());
    let initialize = mcp.initialize().await;
    assert_eq!(initialize["result"]["serverInfo"]["name"], "hausteich-mcp");
    let mut tools = mcp.tools_list().await;
    tools.sort();
    assert_eq!(tools, vec!["get_item", "get_original", "search"]);

    // TC-91: the owner describes five named items and each is within the
    // first ten hits.
    let mut heat_item_id = String::new();
    for (description, locator, title) in [
        (
            "the heat pump offer from spring promotion",
            "heat-offer@example.test",
            "Heat pump offer",
        ),
        (
            "dentist appointment at the clinic",
            "dentist@example.test",
            "Dentist appointment",
        ),
        (
            "kitchen renovation quote for oak cabinets",
            "kitchen@example.test",
            "Kitchen renovation quote",
        ),
        (
            "Barcelona holiday flat near the beach",
            "barcelona@example.test",
            "Barcelona holiday flat",
        ),
        (
            "Lisbon property tax payment deadline",
            "lisbon@example.test",
            "Lisbon property tax",
        ),
    ] {
        let response = mcp.search(json!({"query": description, "limit": 10})).await;
        let (_, hit) = search_hit_in_first_ten(&response, locator);
        assert_eq!(hit["title"], title);
        assert_eq!(hit["source"], source.id);
        assert!(hit["passages"]
            .as_array()
            .is_some_and(|passages| !passages.is_empty()));
        if locator == "heat-offer@example.test" {
            heat_item_id = hit["id"].as_str().expect("heat item id").to_string();
        }
    }
    assert!(!heat_item_id.is_empty());

    // TC-93: English, German, Spanish and Portuguese text is searchable.
    for (query, locator, title_part) in [
        (
            "heat pump offer",
            "heat-offer@example.test",
            "Heat pump offer",
        ),
        (
            "Wärmepumpe Wartung",
            "german-waermepumpe@example.test",
            "Wärmepumpe",
        ),
        (
            "instalación bomba de calor",
            "spanish-calor@example.test",
            "Presupuesto",
        ),
        (
            "manutenção orçamento",
            "portuguese-calor@example.test",
            "Orçamento",
        ),
    ] {
        let response = mcp.search(json!({"query": query, "limit": 10})).await;
        let (_, hit) = search_hit_in_first_ten(&response, locator);
        assert!(
            hit["title"].as_str().expect("title").contains(title_part),
            "unexpected title for {query}: {hit}"
        );
    }

    // TC-3, TC-74: get_item returns the stored text and all fields through the
    // MCP adapter.
    let item_response = mcp
        .call_tool("get_item", json!({"source": source.id, "id": heat_item_id}))
        .await;
    assert_eq!(tool_result(&item_response)["isError"], false);
    let item = tool_structured(&item_response);
    assert_eq!(item["id"], heat_item_id);
    assert_eq!(item["source"], source.id);
    assert_eq!(item["title"], "Heat pump offer");
    assert!(item["text"]
        .as_str()
        .expect("stored text")
        .contains("spring promotion"));
    assert_eq!(item["locator"], "heat-offer@example.test");
    assert_eq!(item["fields"]["recipients"], json!(["bob@example.test"]));
    assert_eq!(item["fields"]["attachments"], json!([]));

    // TC-92: change one message's body, title and flags in the mailbox. The
    // next sync replaces the item and its chunks; old text is gone.
    let old_search = mcp
        .search(json!({"query": "obsoletepremium", "limit": 10}))
        .await;
    let (_, old_hit) = search_hit_in_first_ten(&old_search, "car-insurance@example.test");
    let car_item_id = old_hit["id"].as_str().expect("car item id").to_string();
    assert_eq!(old_hit["title"], "Car insurance renewal");

    let updated_messages = vec![
        MockMessage::new(1, &["\\Seen"], heat_raw.clone()),
        MockMessage::new(2, &[], dentist_raw.clone()),
        MockMessage::new(3, &["\\Seen"], kitchen_raw.clone()),
        MockMessage::new(4, &["\\Seen"], barcelona_raw.clone()),
        MockMessage::new(5, &[], lisbon_raw.clone()),
        MockMessage::new(6, &[], grocery_raw.clone()),
        MockMessage::new(7, &[], garden_raw.clone()),
        MockMessage::new(8, &[], book_raw.clone()),
        MockMessage::new(9, &[], bike_raw.clone()),
        MockMessage::new(10, &[], meter_raw.clone()),
        MockMessage::new(11, &[], school_raw.clone()),
        MockMessage::new(12, &[], german_raw.clone()),
        MockMessage::new(13, &[], spanish_raw.clone()),
        MockMessage::new(14, &[], portuguese_raw.clone()),
        MockMessage::new(15, &["\\Seen", "\\Answered"], car_new_raw),
        MockMessage::new(16, &[], newsletter_raw),
    ];
    imap.set_messages("INBOX", updated_messages.clone());
    let change_sync = rinnsal.sync_once(&state).await.expect("changed-item sync");
    assert_eq!(change_sync.mailboxes[0].messages, 16);
    assert_eq!(change_sync.mailboxes[0].delivered, 1);
    assert_eq!(change_sync.mailboxes[0].deleted, 0);
    assert_eq!(change_sync.mailboxes[0].unchanged, 15);

    let stale_search = mcp
        .search(json!({"query": "obsoletepremium", "limit": 10}))
        .await;
    assert!(
        !hits_contain(&search_hits(&stale_search), "obsoletepremium"),
        "old text disappears from search: {stale_search}"
    );
    let fresh_search = mcp
        .search(json!({"query": "replacementpremium", "limit": 10}))
        .await;
    let (_, fresh_hit) = search_hit_in_first_ten(&fresh_search, "car-insurance@example.test");
    assert_eq!(fresh_hit["id"], car_item_id);
    assert_eq!(fresh_hit["title"], "Car insurance renewal updated");
    assert_eq!(fresh_hit["tags"], json!(["\\Seen", "\\Answered"]));
    let updated_item = mcp
        .call_tool("get_item", json!({"source": source.id, "id": car_item_id}))
        .await;
    assert!(tool_structured(&updated_item)["text"]
        .as_str()
        .expect("updated text")
        .contains("replacementpremium"));

    // A message removed from the mailbox reports its original gone while the
    // stored text still exists, and the next sync removes the item.
    let newsletter_search = mcp
        .search(json!({"query": "oldnewsletter", "limit": 10}))
        .await;
    let (_, newsletter_hit) =
        search_hit_in_first_ten(&newsletter_search, "newsletter@example.test");
    let newsletter_id = newsletter_hit["id"]
        .as_str()
        .expect("newsletter item id")
        .to_string();

    let mut after_delete_messages = updated_messages;
    after_delete_messages.pop();
    imap.set_messages("INBOX", after_delete_messages);
    ts.wait_for_source_online(&source.id, true).await;
    let gone_original = mcp
        .call_tool(
            "get_original",
            json!({"source": source.id, "id": newsletter_id}),
        )
        .await;
    assert_eq!(tool_result(&gone_original)["isError"], true);
    assert_eq!(tool_structured(&gone_original), &json!({"status": 410}));
    assert!(
        !gone_original.to_string().contains("oldnewsletter"),
        "410 must not fall back to stored text: {gone_original}"
    );
    let still_there = mcp
        .call_tool(
            "get_item",
            json!({"source": source.id, "id": newsletter_id}),
        )
        .await;
    assert!(tool_structured(&still_there)["text"]
        .as_str()
        .expect("stored text before sync")
        .contains("oldnewsletter"));

    let delete_sync = rinnsal.sync_once(&state).await.expect("deleted-item sync");
    assert_eq!(delete_sync.mailboxes[0].messages, 15);
    assert_eq!(delete_sync.mailboxes[0].delivered, 0);
    assert_eq!(delete_sync.mailboxes[0].deleted, 1);
    assert_eq!(delete_sync.mailboxes[0].unchanged, 15);
    let deleted_search = mcp
        .search(json!({"query": "oldnewsletter", "limit": 10}))
        .await;
    assert!(
        !hits_contain(&search_hits(&deleted_search), "oldnewsletter"),
        "deleted item leaves search: {deleted_search}"
    );
    let deleted_item = mcp
        .call_tool(
            "get_item",
            json!({"source": source.id, "id": newsletter_id}),
        )
        .await;
    assert_eq!(tool_result(&deleted_item)["isError"], true);
    assert_eq!(tool_structured(&deleted_item)["status"], 404);
    let html = ts.dashboard().await;
    assert_eq!(
        attr(source_row(&html, &source.id), "data-item-count=\""),
        "15"
    );

    // TC-75, TC-94: with the Rinnsal running, get_original returns the exact
    // raw message base64-encoded with metadata.
    ts.wait_for_source_online(&source.id, true).await;
    let online_original = mcp
        .call_tool(
            "get_original",
            json!({"source": source.id, "id": heat_item_id}),
        )
        .await;
    let online_result = tool_result(&online_original);
    assert_eq!(
        online_result["isError"], false,
        "online original fetch succeeded: {online_original}"
    );
    let original = tool_structured(&online_original);
    assert_eq!(original["media_type"], "message/rfc822");
    assert_eq!(original["title"], "Heat pump offer");
    assert_eq!(original["extension"], "eml");
    assert_eq!(original["size"], heat_raw.len());
    assert_eq!(original["source"], source.id);
    assert_eq!(original["id"], heat_item_id);
    let decoded = base64::engine::general_purpose::STANDARD
        .decode(original["content_base64"].as_str().expect("base64"))
        .expect("valid base64 original");
    assert_eq!(decoded, heat_raw);
    assert!(original.get("text").is_none());

    // Stop the Rinnsal: its long-poll closes, original fetches return 503 with
    // Retry-After while stored text and searches remain available.
    fetch_service.abort();
    let _ = fetch_service.await;
    ts.wait_for_source_online(&source.id, false).await;
    let offline_original = mcp
        .call_tool(
            "get_original",
            json!({"source": source.id, "id": heat_item_id}),
        )
        .await;
    assert_eq!(tool_result(&offline_original)["isError"], true);
    assert_eq!(
        tool_structured(&offline_original),
        &json!({"status": 503, "retry_after_seconds": 30})
    );
    assert!(
        !offline_original.to_string().contains("spring promotion"),
        "503 must not fall back to stored text: {offline_original}"
    );
    let offline_item = mcp
        .call_tool("get_item", json!({"source": source.id, "id": heat_item_id}))
        .await;
    assert_eq!(tool_result(&offline_item)["isError"], false);
    assert!(tool_structured(&offline_item)["text"]
        .as_str()
        .expect("stored text while offline")
        .contains("spring promotion"));
    let offline_search = mcp
        .search(json!({"query": "heat pump offer", "limit": 10}))
        .await;
    let (_, offline_hit) = search_hit_in_first_ten(&offline_search, "heat-offer@example.test");
    assert_eq!(offline_hit["id"], heat_item_id);

    // TC-97: dashboard shows offline state, last seen, counts, last change,
    // database size and search traffic without query text.
    let html = ts.dashboard().await;
    let row = source_row(&html, &source.id);
    assert_eq!(attr(row, "data-online=\""), "false");
    assert!(row.contains("Personal mailbox"));
    assert_eq!(attr(row, "data-item-count=\""), "15");
    let remaining_chunks: u64 = attr(row, "data-chunk-count=\"")
        .parse()
        .expect("chunk count after change and delete");
    assert_eq!(
        remaining_chunks,
        chunk_count - 1,
        "one deleted one-chunk item removes exactly one chunk"
    );
    assert_ne!(attr(row, "data-last-item-change=\""), "");
    let offline_last_seen: i64 = attr(row, "data-last-seen=\"")
        .parse()
        .expect("last seen after going offline");
    assert!(offline_last_seen >= last_seen);
    assert_eq!(
        attr(&html, "data-search-count=\""),
        mcp.search_calls.to_string()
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
    assert!(!html.contains("heat pump offer"));

    // A rejected source token increments failed authentication attempts.
    let rejected = put_payload(&ts, &source.id, "not-the-source-token", "bad-1", "x").await;
    assert_eq!(rejected.status, 401);
    let html = ts.dashboard().await;
    assert_eq!(attr(&html, "data-failed-auth-count=\""), "1");

    // TC-79, TC-96: revoking the Rinnsal removes its sources, items, chunks and
    // token, and the dashboard no longer lists it.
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
    assert!(!html.contains("Personal mailbox"));
    let revoked_search = mcp
        .search(json!({"query": "heat pump offer", "limit": 10}))
        .await;
    assert!(search_hits(&revoked_search).is_empty());
    let revoked_item = mcp
        .call_tool("get_item", json!({"source": source.id, "id": heat_item_id}))
        .await;
    assert_eq!(tool_result(&revoked_item)["isError"], true);
    assert_eq!(tool_structured(&revoked_item)["status"], 404);
    let revoked_put = put_payload(&ts, &source.id, &source.token, "after-revoke", "x").await;
    assert_eq!(revoked_put.status, 401);
    let html = ts.dashboard().await;
    assert_eq!(attr(&html, "data-failed-auth-count=\""), "2");

    // The IMAP Rinnsal only ever used read-only commands.
    let uppercase: Vec<String> = imap
        .commands()
        .iter()
        .map(|line| line.to_ascii_uppercase())
        .collect();
    assert!(uppercase.iter().any(|line| line.contains("EXAMINE")));
    assert!(uppercase.iter().any(|line| line.contains("BODY.PEEK[]")));
    for forbidden in [
        " SELECT ", " STORE ", " MOVE ", " DELETE ", " EXPUNGE", " APPEND ",
    ] {
        assert!(
            !uppercase.iter().any(|line| line.contains(forbidden)),
            "IMAP Rinnsal must remain read-only, saw {forbidden:?}"
        );
    }
}

fn direct_search_hits(response: &Value) -> Vec<Value> {
    response["hits"].as_array().expect("hits array").clone()
}

async fn search_direct(ts: &TestHausteich, query: &str) -> Vec<Value> {
    let response = ts
        .client
        .post_json("/v1/search", &json!({"query": query, "limit": 10}))
        .await
        .expect("search request completes");
    assert_eq!(response.status, 200, "body: {}", response.text());
    let body: Value = response.json().expect("search JSON");
    direct_search_hits(&body)
}

// TC-9, TC-79, TC-96: a denied Rinnsal exits without state; for a multi-source
// Rinnsal, revoking one source keeps the other source working, revoking the
// Rinnsal removes everything and invalidates tokens, and the Rinnsal can
// register again afterwards.
#[tokio::test]
async fn tc_09_tc_79_tc_96_denial_single_source_revocation_and_reregistration() {
    let ts = TestHausteich::start().await;

    // Denied registration exits cleanly and leaves no state.
    let mut denied_mail = BTreeMap::new();
    denied_mail.insert(
        "INBOX".to_string(),
        MockMailbox::new(vec![MockMessage::new(
            1,
            &[],
            raw_message(
                "Denied message",
                "denied@example.test",
                "Alice <alice@example.test>",
                "This message must never reach the pond.",
            ),
        )]),
    );
    let denied_imap = MockImapServer::start(denied_mail).await;
    let denied_state = ts.dir.path().join("state").join("denied.json");
    let denied_config = rinnsal_config_named(
        &ts,
        "imap-denied",
        denied_state.clone(),
        vec![mailbox_cfg("Denied", denied_imap.port(), &["INBOX"])],
    );
    let denied_task = tokio::spawn(async move {
        let rinnsal = Rinnsal::new(denied_config).expect("Rinnsal configuration is valid");
        rinnsal.load_or_register(Duration::from_millis(10)).await
    });
    let denied_registration_id = ts.wait_for_pending_registration().await;
    let html = ts.dashboard().await;
    assert!(pending_section(&html).contains("imap-denied"));
    ts.decide_registration(
        &denied_registration_id,
        "deny",
        &[("Denied mailbox", "mail")],
    )
    .await;
    let denied_decision = tokio::time::timeout(Duration::from_secs(5), denied_task)
        .await
        .expect("denied registration finishes")
        .expect("denied task succeeds")
        .expect("denial returns a decision");
    assert!(matches!(denied_decision, RegistrationDecision::Denied));
    assert!(
        !denied_state.exists(),
        "a denied Rinnsal stores no tokens and exits"
    );
    let html = ts.dashboard().await;
    assert!(!html.contains("imap-denied"));
    assert!(pending_section(&html).contains("No pending registrations"));

    // Multi-source Rinnsal over two mailboxes/sources.
    let alpha_raw = raw_message(
        "Mailbox A message",
        "alpha@example.test",
        "Alice <alice@example.test>",
        "singlealpha appears only in mailbox a.",
    );
    let beta_raw = raw_message(
        "Mailbox B message",
        "beta@example.test",
        "Alice <alice@example.test>",
        "singlebeta appears only in mailbox b.",
    );
    let mut a_mail = BTreeMap::new();
    a_mail.insert(
        "INBOX".to_string(),
        MockMailbox::new(vec![MockMessage::new(1, &["\\Seen"], alpha_raw)]),
    );
    let a_imap = MockImapServer::start(a_mail).await;
    let mut b_mail = BTreeMap::new();
    b_mail.insert(
        "INBOX".to_string(),
        MockMailbox::new(vec![MockMessage::new(1, &[], beta_raw)]),
    );
    let b_imap = MockImapServer::start(b_mail).await;

    let multi_state_file = ts.dir.path().join("state").join("multi.json");
    let multi_config = rinnsal_config_named(
        &ts,
        "imap-multi",
        multi_state_file.clone(),
        vec![
            mailbox_cfg("Personal", a_imap.port(), &["INBOX"]),
            mailbox_cfg("Work", b_imap.port(), &["INBOX"]),
        ],
    );
    let multi_rinnsal = Rinnsal::new(multi_config.clone()).expect("Rinnsal configuration is valid");
    let multi_task = tokio::spawn({
        let rinnsal = multi_rinnsal.clone();
        async move { rinnsal.load_or_register(Duration::from_millis(10)).await }
    });
    let registration_id = ts.wait_for_pending_registration().await;
    ts.decide_registration(
        &registration_id,
        "save",
        &[("Personal mailbox", "mail"), ("Work mailbox", "mail")],
    )
    .await;
    let html = ts.dashboard().await;
    assert!(pending_section(&html).contains("Personal mailbox"));
    ts.decide_registration(
        &registration_id,
        "approve",
        &[("Personal mailbox", "mail"), ("Work mailbox", "mail")],
    )
    .await;
    let decision = tokio::time::timeout(Duration::from_secs(5), multi_task)
        .await
        .expect("multi registration finishes")
        .expect("multi task succeeds")
        .expect("multi registration approved");
    let state = match decision {
        RegistrationDecision::Approved(state) => state,
        RegistrationDecision::Denied => panic!("expected approval"),
    };
    assert_eq!(state.sources.len(), 2);
    assert!(multi_state_file.exists());
    let source_a = state
        .source_for_mailbox("Personal")
        .expect("personal source")
        .clone();
    let source_b = state
        .source_for_mailbox("Work")
        .expect("work source")
        .clone();
    assert_eq!(source_a.name, "Personal mailbox");
    assert_eq!(source_b.name, "Work mailbox");
    assert_ne!(source_a.id, source_b.id);
    assert_ne!(source_a.token, source_b.token);

    let report = multi_rinnsal
        .sync_once(&state)
        .await
        .expect("multi-source sync");
    assert_eq!(report.mailboxes.len(), 2);
    assert_eq!(report.mailboxes[0].delivered, 1);
    assert_eq!(report.mailboxes[1].delivered, 1);

    let alpha_hits = search_direct(&ts, "singlealpha").await;
    let alpha_hit = alpha_hits
        .iter()
        .find(|hit| {
            hit["source"] == source_a.id && hits_contain(std::slice::from_ref(*hit), "singlealpha")
        })
        .unwrap_or_else(|| panic!("expected source A hit containing singlealpha: {alpha_hits:?}"));
    let alpha_item_id = alpha_hit["id"].as_str().expect("alpha item id").to_string();
    let beta_hits = search_direct(&ts, "singlebeta").await;
    let beta_hit = beta_hits
        .iter()
        .find(|hit| {
            hit["source"] == source_b.id && hits_contain(std::slice::from_ref(*hit), "singlebeta")
        })
        .unwrap_or_else(|| panic!("expected source B hit containing singlebeta: {beta_hits:?}"));
    let beta_item_id = beta_hit["id"].as_str().expect("beta item id").to_string();

    // Revoke only source A: B's items, token and search results remain.
    let revoked_source = ts
        .client
        .post_form(&format!("/admin/sources/{}/revoke", source_a.id), &[])
        .await
        .expect("revoke source completes");
    assert_eq!(revoked_source.status, 303);
    let html = ts.dashboard().await;
    assert!(!html.contains(&format!("data-source-id=\"{}\"", source_a.id)));
    let row_b = source_row(&html, &source_b.id);
    assert_eq!(attr(row_b, "data-item-count=\""), "1");
    assert_eq!(attr(row_b, "data-chunk-count=\""), "1");
    assert!(html.contains("imap-multi"));
    let alpha_hits = search_direct(&ts, "singlealpha").await;
    assert!(!hits_contain(&alpha_hits, "singlealpha"));
    let beta_hits = search_direct(&ts, "singlebeta").await;
    assert_eq!(beta_hits.len(), 1);
    assert_eq!(beta_hits[0]["source"], source_b.id);
    let gone_a = ts
        .client
        .get(&format!(
            "/v1/sources/{}/items/{alpha_item_id}",
            source_a.id
        ))
        .await
        .expect("get revoked source item completes");
    assert_eq!(gone_a.status, 404);
    let revoked_token = put_payload(&ts, &source_a.id, &source_a.token, "a-2", "x").await;
    assert_eq!(revoked_token.status, 401);
    let b_put = put_payload(
        &ts,
        &source_b.id,
        &source_b.token,
        "b-2",
        "singlebeta extension still works",
    )
    .await;
    assert_eq!(b_put.status, 201);

    // Revoke the whole Rinnsal: B's source, items and token are gone too.
    let revoked_rinnsal = ts
        .client
        .post_form(
            &format!("/admin/registrations/{registration_id}/revoke"),
            &[],
        )
        .await
        .expect("revoke Rinnsal completes");
    assert_eq!(revoked_rinnsal.status, 303);
    let html = ts.dashboard().await;
    assert!(!html.contains(&format!("data-source-id=\"{}\"", source_b.id)));
    assert!(!html.contains("imap-multi"));
    assert!(search_direct(&ts, "singlebeta").await.is_empty());
    let gone_b = ts
        .client
        .get(&format!("/v1/sources/{}/items/{beta_item_id}", source_b.id))
        .await
        .expect("get revoked source item completes");
    assert_eq!(gone_b.status, 404);
    let b_revoked = put_payload(&ts, &source_b.id, &source_b.token, "b-3", "x").await;
    assert_eq!(b_revoked.status, 401);

    // The Rinnsal may register again freshly.
    let fresh_registration = ts
        .client
        .register(
            "imap-multi",
            &[ProposedSource {
                name: "Fresh".to_string(),
                kind: "mail".to_string(),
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
                ("source_0_name", "Fresh mailbox"),
                ("source_0_kind", "mail"),
            ],
        )
        .await
        .expect("approval after revocation completes");
    assert_eq!(approved.status, 303);
    let fresh_sources = match ts
        .client
        .poll_registration(
            &fresh_registration.registration_id,
            &fresh_registration.secret,
        )
        .await
        .expect("fresh registration polls")
    {
        RegistrationState::Approved { sources } => sources,
        other => panic!("expected approved, got {other:?}"),
    };
    assert_eq!(fresh_sources.len(), 1);
    let fresh = &fresh_sources[0];
    assert_eq!(fresh.name, "Fresh mailbox");
    assert_ne!(fresh.id, source_b.id);
    assert_ne!(fresh.token, source_b.token);
    let fresh_put = put_payload(
        &ts,
        &fresh.id,
        &fresh.token,
        "fresh-1",
        "freshword after registration",
    )
    .await;
    assert_eq!(fresh_put.status, 201);
    let fresh_hits = search_direct(&ts, "freshword").await;
    assert_eq!(fresh_hits.len(), 1);
    assert_eq!(fresh_hits[0]["source"], fresh.id);
    let beta_hits = search_direct(&ts, "singlebeta").await;
    assert!(!hits_contain(&beta_hits, "singlebeta"));
    let old_token_attempt = put_payload(&ts, &fresh.id, &source_b.token, "old-1", "x").await;
    assert_eq!(old_token_attempt.status, 401);
}
