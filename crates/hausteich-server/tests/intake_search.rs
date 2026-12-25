mod common;

use common::TestServer;
use hausteich_client::{ApprovedSource, ClientResponse, ProposedSource, RegistrationState};
use serde_json::{json, Value};

async fn approve_source(ts: &TestServer, name: &str, kind: &str) -> ApprovedSource {
    let registration = ts
        .client
        .register(
            "imap-test",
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
    let path = format!("/v1/sources/{}/items/{id}", source.id);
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

async fn get_item(ts: &TestServer, source: &ApprovedSource, id: &str) -> ClientResponse {
    let path = format!("/v1/sources/{}/items/{id}", source.id);
    ts.client.get(&path).await.expect("GET request completes")
}

async fn delete_item(ts: &TestServer, source: &ApprovedSource, id: &str) -> ClientResponse {
    let path = format!("/v1/sources/{}/items/{id}", source.id);
    ts.client
        .send("DELETE", &path, Some(&source.token), None, None)
        .await
        .expect("DELETE request completes")
}

async fn list_items(ts: &TestServer, source_id: &str, query: &str) -> ClientResponse {
    let suffix = if query.is_empty() {
        String::new()
    } else {
        format!("?{query}")
    };
    ts.client
        .get(&format!("/v1/sources/{source_id}/items{suffix}"))
        .await
        .expect("item list request completes")
}

fn list_ids_and_versions(response: &ClientResponse) -> Vec<(String, String)> {
    assert_eq!(response.status, 200, "body: {}", response.text());
    let body: Value = response.json().expect("item list JSON");
    body["items"]
        .as_array()
        .expect("items array")
        .iter()
        .map(|item| {
            assert!(item["id"].is_string(), "item id must be a string: {item}");
            assert!(
                item["version"].is_string(),
                "item version must be a string: {item}"
            );
            (
                item["id"].as_str().unwrap().to_string(),
                item["version"].as_str().unwrap().to_string(),
            )
        })
        .collect()
}

fn pairs(items: &[(&str, &str)]) -> Vec<(String, String)> {
    items
        .iter()
        .map(|(id, version)| (id.to_string(), version.to_string()))
        .collect()
}

async fn search(ts: &TestServer, body: &Value) -> ClientResponse {
    ts.client
        .post_json("/v1/search", body)
        .await
        .expect("search request completes")
}

// TC-64: all six filters narrow candidates before ranking; equality and IN
// lists work, dates are inclusive after and exclusive before ISO-8601 UTC,
// empty IN lists match nothing and invalid dates are refused.
#[tokio::test]
async fn tc_64_six_filters_narrow_candidates_before_ranking() {
    let ts = TestServer::start().await;
    let mail = approve_source(&ts, "Personal", "mail").await;
    let docs = approve_source(&ts, "Docs", "document").await;

    let items = [
        (
            &mail,
            "m1",
            json!({
                "version": "v1",
                "format": "text/plain",
                "title": "Best match",
                "text": "sharedkeyword sharedkeyword sharedkeyword best match",
                "author": "Alice",
                "date": "2026-01-15T12:00:00Z",
                "container": "INBOX/A"
            }),
        ),
        (
            &mail,
            "m2",
            json!({
                "version": "v1",
                "format": "text/plain",
                "title": "Later mail",
                "text": "sharedkeyword minor mention",
                "author": "Bob",
                "date": "2026-07-01T00:00:00Z",
                "container": "INBOX/B"
            }),
        ),
        (
            &docs,
            "d1",
            json!({
                "version": "v1",
                "format": "text/plain",
                "title": "Document",
                "text": "sharedkeyword in a document",
                "author": "Alice",
                "date": "2026-06-30T23:59:59Z",
                "container": "Folder"
            }),
        ),
        (
            &docs,
            "d2",
            json!({
                "version": "v1",
                "format": "text/plain",
                "title": "Old document",
                "text": "sharedkeyword from last year",
                "author": "Carol",
                "date": "2025-12-31",
                "container": "Archive"
            }),
        ),
    ];
    for (source, id, body) in items {
        assert_eq!(put_item(&ts, source, id, &body).await.status, 201);
    }

    async fn hit_ids(ts: &TestServer, body: Value) -> Vec<String> {
        let response = search(ts, &body).await;
        assert_eq!(response.status, 200, "body: {}", response.text());
        let result: Value = response.json().expect("search JSON");
        result["hits"]
            .as_array()
            .expect("hits array")
            .iter()
            .map(|hit| hit["id"].as_str().unwrap().to_string())
            .collect()
    }

    let all = hit_ids(&ts, json!({"query": "sharedkeyword", "limit": 10})).await;
    assert_eq!(all.len(), 4, "all four items match without filters");

    let mut by_source_name = hit_ids(
        &ts,
        json!({"query": "sharedkeyword", "filters": {"sources": ["Personal"]}, "limit": 10}),
    )
    .await;
    by_source_name.sort();
    assert_eq!(by_source_name, vec!["m1", "m2"]);

    let mut by_source_id = hit_ids(
        &ts,
        json!({"query": "sharedkeyword", "filters": {"sources": [docs.id.clone(), mail.id.clone()]}, "limit": 10}),
    )
    .await;
    by_source_id.sort();
    assert_eq!(by_source_id, vec!["d1", "d2", "m1", "m2"]);

    let mut by_kind = hit_ids(
        &ts,
        json!({"query": "sharedkeyword", "filters": {"kinds": ["document"]}, "limit": 10}),
    )
    .await;
    by_kind.sort();
    assert_eq!(by_kind, vec!["d1", "d2"]);

    let mut by_author = hit_ids(
        &ts,
        json!({"query": "sharedkeyword", "filters": {"author": "Alice"}, "limit": 10}),
    )
    .await;
    by_author.sort();
    assert_eq!(by_author, vec!["d1", "m1"]);

    let mut by_author_in = hit_ids(
        &ts,
        json!({"query": "sharedkeyword", "filters": {"author": ["Bob", "Carol"]}, "limit": 10}),
    )
    .await;
    by_author_in.sort();
    assert_eq!(by_author_in, vec!["d2", "m2"]);

    let by_container = hit_ids(
        &ts,
        json!({"query": "sharedkeyword", "filters": {"container": "INBOX/B"}, "limit": 10}),
    )
    .await;
    assert_eq!(by_container, vec!["m2"]);

    let mut by_container_in = hit_ids(
        &ts,
        json!({"query": "sharedkeyword", "filters": {"container": ["INBOX/A", "Folder"]}, "limit": 10}),
    )
    .await;
    by_container_in.sort();
    assert_eq!(by_container_in, vec!["d1", "m1"]);

    let after_inclusive = hit_ids(
        &ts,
        json!({"query": "sharedkeyword", "filters": {"after": "2026-07-01T00:00:00Z"}, "limit": 10}),
    )
    .await;
    assert_eq!(after_inclusive, vec!["m2"]);

    let after_date = hit_ids(
        &ts,
        json!({"query": "sharedkeyword", "filters": {"after": "2026-01-01"}, "limit": 10}),
    )
    .await;
    assert_eq!(after_date.len(), 3);
    assert!(!after_date.contains(&"d2".to_string()));

    let before_exclusive = hit_ids(
        &ts,
        json!({"query": "sharedkeyword", "filters": {"before": "2026-07-01"}, "limit": 10}),
    )
    .await;
    assert_eq!(before_exclusive.len(), 3);
    assert!(before_exclusive.contains(&"m1".to_string()));
    assert!(before_exclusive.contains(&"d1".to_string()));
    assert!(before_exclusive.contains(&"d2".to_string()));
    assert!(!before_exclusive.contains(&"m2".to_string()));

    let combined = hit_ids(
        &ts,
        json!({
            "query": "sharedkeyword",
            "filters": {
                "sources": ["Personal"],
                "kinds": ["mail"],
                "author": "Bob",
                "after": "2026-07-01",
                "before": "2026-07-02",
                "container": "INBOX/B"
            },
            "limit": 10
        }),
    )
    .await;
    assert_eq!(combined, vec!["m2"]);

    assert!(hit_ids(
        &ts,
        json!({"query": "sharedkeyword", "filters": {"sources": []}, "limit": 10})
    )
    .await
    .is_empty());
    assert!(hit_ids(
        &ts,
        json!({"query": "sharedkeyword", "filters": {"author": []}, "limit": 10})
    )
    .await
    .is_empty());

    let invalid_date = search(
        &ts,
        &json!({"query": "sharedkeyword", "filters": {"after": "not-a-date"}}),
    )
    .await;
    assert_eq!(invalid_date.status, 422);
}

// TC-65: grouped search returns one hit per item, up to three best passages
// ordered best-first, item score equal to best chunk score, no thread
// grouping, and all common and custom metadata fields on the hit.
#[tokio::test]
async fn tc_65_grouped_hits_passages_scores_and_metadata() {
    let ts = TestServer::start().await;
    let source = approve_source(&ts, "INBOX", "mail").await;

    let parent = json!({
        "version": "v1",
        "format": "text/plain",
        "text": "Parent message without the search word."
    });
    assert_eq!(
        put_item(&ts, &source, "parent-1", &parent).await.status,
        201
    );

    let fields = json!({
        "recipients": ["recipient@example.test"],
        "thread": "shared-thread",
        "attachments": []
    });
    let long_item = json!({
        "version": "v1",
        "format": "text/plain",
        "text": "passageword passageword passageword first best paragraph.\n\npassageword passageword second paragraph.\n\npassageword third paragraph.\n\npassageword fourth paragraph.",
        "title": "Long attachment",
        "author": "Alice",
        "date": "2026-03-14T09:26:53Z",
        "container": "INBOX/Offers",
        "tags": ["tag-one", "tag-two"],
        "privacy": "sensitive",
        "role": "attachment",
        "parent": "parent-1",
        "locator": "imap://mailbox/msg-2",
        "fields": fields.clone()
    });
    assert_eq!(
        put_item(&ts, &source, "child-1", &long_item).await.status,
        201
    );

    // Same thread, different item: no thread grouping in the first cut.
    let same_thread = json!({
        "version": "v1",
        "format": "text/plain",
        "text": "Another item with passageword in a single paragraph.",
        "title": "Other thread item",
        "fields": {"thread": "shared-thread"}
    });
    assert_eq!(
        put_item(&ts, &source, "other-1", &same_thread).await.status,
        201
    );

    let response = search(&ts, &json!({"query": "passageword", "limit": 10})).await;
    assert_eq!(response.status, 200, "body: {}", response.text());
    let result: Value = response.json().expect("search JSON");
    let hits = result["hits"].as_array().expect("hits array");
    assert_eq!(hits.len(), 2, "one hit per item, not grouped by thread");

    let hit = hits
        .iter()
        .find(|hit| hit["id"] == "child-1")
        .expect("child hit present");
    let passages = hit["passages"].as_array().expect("passages array");
    assert_eq!(passages.len(), 3, "at most three passages");
    let scores: Vec<f64> = passages
        .iter()
        .map(|passage| passage["score"].as_f64().unwrap())
        .collect();
    assert!(scores.windows(2).all(|pair| pair[0] >= pair[1]));
    assert!((hit["score"].as_f64().unwrap() - scores[0]).abs() < f64::EPSILON);
    assert_eq!(hit["text"], passages[0]["text"]);
    assert!(passages[0]["text"]
        .as_str()
        .unwrap()
        .contains("first best paragraph"));
    for passage in passages {
        assert!(!passage["text"]
            .as_str()
            .unwrap()
            .contains("Long attachment"));
    }

    assert_eq!(hit["source"], source.id);
    assert_eq!(hit["version"], "v1");
    assert_eq!(hit["format"], "text/plain");
    assert_eq!(hit["title"], "Long attachment");
    assert_eq!(hit["author"], "Alice");
    assert_eq!(hit["date"], "2026-03-14T09:26:53Z");
    assert_eq!(hit["container"], "INBOX/Offers");
    assert_eq!(hit["tags"], json!(["tag-one", "tag-two"]));
    assert_eq!(hit["privacy"], "sensitive");
    assert_eq!(hit["role"], "attachment");
    assert_eq!(hit["parent"], "parent-1");
    assert_eq!(hit["locator"], "imap://mailbox/msg-2");
    assert_eq!(hit["fields"], fields);

    let limited = search(&ts, &json!({"query": "passageword", "limit": 1})).await;
    let limited: Value = limited.json().expect("search JSON");
    assert_eq!(limited["hits"].as_array().unwrap().len(), 1);
}

// TC-66, TC-67, TC-93: search and item reads need no application token and no
// language model; English, German, Spanish and Portuguese text is searchable
// including accents, case differences and multi-token queries.
#[tokio::test]
async fn tc_66_tc_67_tc_93_multilingual_search_without_auth_or_llm() {
    let ts = TestServer::start().await;
    let source = approve_source(&ts, "Languages", "mail").await;

    let items = [
        (
            "en",
            json!({
                "version": "v1",
                "format": "text/plain",
                "title": "Boiler maintenance",
                "text": "The heat pump maintenance schedule for the house."
            }),
        ),
        (
            "de",
            json!({
                "version": "v1",
                "format": "text/plain",
                "title": "Angebot",
                "text": "Ein Angebot für die Wärmepumpe mit Zubehör."
            }),
        ),
        (
            "es",
            json!({
                "version": "v1",
                "format": "text/plain",
                "title": "Presupuesto",
                "text": "Presupuesto para la bomba de calor con instalación."
            }),
        ),
        (
            "pt",
            json!({
                "version": "v1",
                "format": "text/plain",
                "title": "Orçamento",
                "text": "Orçamento para a bomba de calor com manutenção."
            }),
        ),
    ];
    for (id, body) in &items {
        assert_eq!(put_item(&ts, &source, id, body).await.status, 201);
    }

    async fn ids_without_token(ts: &TestServer, query: &str) -> Vec<String> {
        let response = search(ts, &json!({"query": query, "limit": 10})).await;
        assert_eq!(response.status, 200, "query {query} failed");
        let result: Value = response.json().expect("search JSON");
        let mut ids: Vec<String> = result["hits"]
            .as_array()
            .unwrap()
            .iter()
            .map(|hit| hit["id"].as_str().unwrap().to_string())
            .collect();
        ids.sort();
        ids
    }

    assert_eq!(ids_without_token(&ts, "maintenance").await, vec!["en"]);
    assert_eq!(ids_without_token(&ts, "wärmepumpe").await, vec!["de"]);
    assert_eq!(ids_without_token(&ts, "WARMEPUMPE").await, vec!["de"]);
    assert_eq!(ids_without_token(&ts, "instalación").await, vec!["es"]);
    assert_eq!(ids_without_token(&ts, "INSTALACION").await, vec!["es"]);
    assert_eq!(ids_without_token(&ts, "orçamento").await, vec!["pt"]);
    assert_eq!(ids_without_token(&ts, "ORCAMENTO").await, vec!["pt"]);
    assert_eq!(
        ids_without_token(&ts, "bomba de calor").await,
        vec!["es", "pt"]
    );
    assert_eq!(ids_without_token(&ts, "zubehör").await, vec!["de"]);

    let item = get_item(&ts, &source, "de").await;
    assert_eq!(item.status, 200);
    assert_eq!(item.json::<Value>().unwrap()["text"], items[1].1["text"]);
}

// TC-16, TC-59, TC-60: all four accepted formats are cut into chunks and
// searchable, and an item title is indexed as outer context without being part
// of the returned passage text. A word only in the title finds a body chunk.
#[tokio::test]
async fn tc_16_tc_59_tc_60_all_formats_and_title_context() {
    let ts = TestServer::start().await;
    let source = approve_source(&ts, "Documents", "file").await;

    let plain = json!({
        "version": "v1",
        "format": "text/plain",
        "title": "PlainTitleWord",
        "text": "First plain paragraph contains plainalpha.\n\nSecond plain paragraph contains plainbeta."
    });
    assert_eq!(put_item(&ts, &source, "plain", &plain).await.status, 201);

    let markdown = json!({
        "version": "v1",
        "format": "text/markdown",
        "title": "MarkdownTitleWord",
        "text": "# Section One\n\nMarkdown first body markdownalpha.\n\n## Sub Section\n\nMarkdown second body markdownbeta."
    });
    assert_eq!(
        put_item(&ts, &source, "markdown", &markdown).await.status,
        201
    );

    let html = json!({
        "version": "v1",
        "format": "text/html",
        "title": "HtmlTitleWord",
        "text": "<html><body><h1>Heading Alpha</h1><p>htmlbodykeyword with <b>bold</b> and &amp; entity.</p><script>ignoreme</script></body></html>"
    });
    assert_eq!(put_item(&ts, &source, "html", &html).await.status, 201);

    let docling_document = json!({
        "schema_name": "DoclingDocument",
        "version": "1.7.0",
        "name": "fixture",
        "body": {
            "self_ref": "#/body",
            "children": [
                {"$ref": "#/texts/0"},
                {"$ref": "#/texts/1"},
                {"$ref": "#/texts/2"}
            ]
        },
        "texts": [
            {"self_ref": "#/texts/0", "label": "title", "text": "Docling Body Title"},
            {"self_ref": "#/texts/1", "label": "section_header", "level": 1, "text": "Overview"},
            {"self_ref": "#/texts/2", "label": "paragraph", "text": "doclingbodykeyword in a paragraph."}
        ],
        "pictures": []
    });
    let docling = json!({
        "version": "v1",
        "format": "application/vnd.docling.document+json",
        "title": "DoclingTitleWord",
        "text": docling_document.to_string()
    });
    assert_eq!(
        put_item(&ts, &source, "docling", &docling).await.status,
        201
    );

    for (query, expected_id, body_word) in [
        ("plainalpha", "plain", "plainalpha"),
        ("markdownbeta", "markdown", "markdownbeta"),
        ("htmlbodykeyword", "html", "htmlbodykeyword"),
        ("doclingbodykeyword", "docling", "doclingbodykeyword"),
    ] {
        let response = search(&ts, &json!({"query": query, "limit": 10})).await;
        assert_eq!(response.status, 200);
        let result: Value = response.json().expect("search JSON");
        let hits = result["hits"].as_array().unwrap();
        let hit = hits
            .iter()
            .find(|hit| hit["id"] == expected_id)
            .unwrap_or_else(|| panic!("expected {expected_id} for {query}, got {hits:?}"));
        let passages = hit["passages"].as_array().unwrap();
        assert!(passages
            .iter()
            .any(|passage| passage["text"].as_str().unwrap().contains(body_word)));
        if expected_id == "html" {
            assert!(passages
                .iter()
                .all(|passage| !passage["text"].as_str().unwrap().contains("<p>")));
        }
    }

    // Script content is not part of the HTML text.
    let script = search(&ts, &json!({"query": "ignoreme", "limit": 10})).await;
    let script: Value = script.json().expect("search JSON");
    assert_eq!(script["hits"].as_array().unwrap().len(), 0);

    // A query matching only the title finds a body chunk whose text and
    // offsets do not include the title.
    let title_only = search(&ts, &json!({"query": "PlainTitleWord", "limit": 10})).await;
    let title_only: Value = title_only.json().expect("search JSON");
    let hits = title_only["hits"].as_array().unwrap();
    let hit = hits
        .iter()
        .find(|hit| hit["id"] == "plain")
        .expect("title-only search finds the plain item");
    let passages = hit["passages"].as_array().unwrap();
    assert!(!passages.is_empty());
    for passage in passages {
        let text = passage["text"].as_str().unwrap();
        assert!(
            !text.contains("PlainTitleWord"),
            "title leaks into passage text: {text:?}"
        );
    }
    assert_eq!(hit["text"], hit["passages"][0]["text"]);

    // Invalid Docling JSON is refused and stores nothing.
    let invalid_docling = json!({
        "version": "v1",
        "format": "application/vnd.docling.document+json",
        "text": "not a Docling document"
    });
    assert_eq!(
        put_item(&ts, &source, "bad-docling", &invalid_docling)
            .await
            .status,
        422
    );
    assert_eq!(get_item(&ts, &source, "bad-docling").await.status, 404);
}

// TC-61, TC-63: Hausteich records the model descriptor and embeddings in its
// own SQLite database, and search persists across a server restart.
#[tokio::test]
async fn tc_61_model_descriptor_and_sqlite_persistence() {
    let ts = TestServer::start().await;
    let source = approve_source(&ts, "INBOX", "mail").await;
    let body = json!({
        "version": "v1",
        "format": "text/plain",
        "title": "Persistence",
        "text": "persisted searchable content persistencekeyword"
    });
    assert_eq!(put_item(&ts, &source, "msg-1", &body).await.status, 201);

    let db_path = ts.data_dir.join("hausteich.sqlite3");
    {
        let conn = rusqlite::Connection::open(&db_path).expect("open database");
        let journal_mode: String = conn
            .query_row("PRAGMA journal_mode", [], |row| row.get(0))
            .expect("journal mode");
        assert_eq!(journal_mode.to_lowercase(), "wal");

        let (model_id, dimension, cutoff): (String, i64, f64) = conn
            .query_row(
                "SELECT model_id, dimension, cosine_cutoff FROM search_meta WHERE id = 1",
                [],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
            )
            .expect("model descriptor row");
        assert!(
            model_id.starts_with("potion-multilingual-128M@"),
            "unexpected model id {model_id:?}"
        );
        assert_eq!(dimension, 256);
        assert!((cutoff - 1.0).abs() < f64::EPSILON);

        let doc_count: i64 = conn
            .query_row("SELECT COUNT(*) FROM search_documents", [], |row| {
                row.get(0)
            })
            .expect("documents count");
        assert_eq!(doc_count, 1);
        let embedding_len: i64 = conn
            .query_row(
                "SELECT length(embedding) FROM search_chunks LIMIT 1",
                [],
                |row| row.get(0),
            )
            .expect("embedding length");
        assert_eq!(embedding_len, 256 * 4);
    }

    let ts = ts.restart().await;
    let response = search(&ts, &json!({"query": "persistencekeyword", "limit": 10})).await;
    let result: Value = response.json().expect("search JSON");
    assert_eq!(result["hits"].as_array().unwrap().len(), 1);
}

// TC-12, TC-17: same version is a 200 no-op; a new version replaces text, all
// common and custom fields and chunks; an external id stays stable.
#[tokio::test]
async fn tc_12_tc_17_same_version_noop_and_new_version_replaces_item() {
    let ts = TestServer::start().await;
    let source = approve_source(&ts, "INBOX", "mail").await;

    let v1 = json!({
        "version": "v1",
        "format": "text/plain",
        "text": "The oldword appears only in the first version.",
        "title": "Old title",
        "author": "Alice",
        "container": "INBOX/Old",
        "tags": ["old"],
        "fields": {"thread": "t-1"}
    });
    assert_eq!(put_item(&ts, &source, "msg-1", &v1).await.status, 201);

    // Same version: nothing changes even if the body differs.
    let same_version = json!({
        "version": "v1",
        "format": "text/plain",
        "text": "should not replace anything",
        "title": "Ignored title",
        "fields": {"thread": "changed"}
    });
    let response = put_item(&ts, &source, "msg-1", &same_version).await;
    assert_eq!(response.status, 200, "body: {}", response.text());
    let item: Value = get_item(&ts, &source, "msg-1")
        .await
        .json()
        .expect("item JSON");
    assert_eq!(item["text"], v1["text"]);
    assert_eq!(item["title"], "Old title");
    assert_eq!(item["fields"], json!({"thread": "t-1"}));
    let old_search = search(&ts, &json!({"query": "oldword", "limit": 10})).await;
    let old_hits: Value = old_search.json().expect("search JSON");
    assert_eq!(old_hits["hits"].as_array().unwrap().len(), 1);
    let ignored_search = search(&ts, &json!({"query": "should not replace", "limit": 10})).await;
    let ignored_hits: Value = ignored_search.json().expect("search JSON");
    assert_eq!(ignored_hits["hits"].as_array().unwrap().len(), 0);

    // New version with the same id replaces the whole item.
    let v2 = json!({
        "version": "v2",
        "format": "text/plain",
        "text": "The newword appears only in the second version.",
        "title": "New title",
        "author": "Bob",
        "date": "2026-04-01T00:00:00Z",
        "container": "INBOX/New",
        "tags": ["new", "sorted"],
        "privacy": "sensitive",
        "fields": {"thread": "t-2", "extra": {"nested": true}}
    });
    let response = put_item(&ts, &source, "msg-1", &v2).await;
    assert_eq!(response.status, 200, "body: {}", response.text());

    let item: Value = get_item(&ts, &source, "msg-1")
        .await
        .json()
        .expect("item JSON");
    assert_eq!(item["id"], "msg-1");
    assert_eq!(item["version"], "v2");
    assert_eq!(item["text"], v2["text"]);
    assert_eq!(item["title"], "New title");
    assert_eq!(item["author"], "Bob");
    assert_eq!(item["date"], "2026-04-01T00:00:00Z");
    assert_eq!(item["container"], "INBOX/New");
    assert_eq!(item["tags"], json!(["new", "sorted"]));
    assert_eq!(item["privacy"], "sensitive");
    assert_eq!(
        item["fields"],
        json!({"thread": "t-2", "extra": {"nested": true}})
    );

    let stale = search(&ts, &json!({"query": "oldword", "limit": 10})).await;
    let stale: Value = stale.json().expect("search JSON");
    assert_eq!(stale["hits"].as_array().unwrap().len(), 0);
    let fresh = search(&ts, &json!({"query": "newword", "limit": 10})).await;
    let fresh: Value = fresh.json().expect("search JSON");
    let hits = fresh["hits"].as_array().unwrap();
    assert_eq!(hits.len(), 1);
    assert_eq!(hits[0]["id"], "msg-1");
    assert_eq!(hits[0]["version"], "v2");
    assert_eq!(hits[0]["title"], "New title");
    assert_eq!(hits[0]["privacy"], "sensitive");

    // A different external id is created, not updated.
    assert_eq!(put_item(&ts, &source, "msg-2", &v2).await.status, 201);
}

// TC-12, TC-14, TC-17, TC-90, TC-92: a new version replaces text, all common
// and custom fields (including role, parent and locator), chunks and search
// metadata with the same stable document id; failed replacements leave the old
// item intact.
#[tokio::test]
async fn tc_12_tc_14_tc_17_tc_90_tc_92_replacement_replaces_all_fields_and_chunks() {
    let ts = TestServer::start().await;
    let source = approve_source(&ts, "INBOX", "mail").await;

    for (id, text) in [
        ("parent-old", "first parent"),
        ("parent-new", "second parent"),
    ] {
        let body = json!({
            "version": "p1",
            "format": "text/plain",
            "text": text
        });
        assert_eq!(put_item(&ts, &source, id, &body).await.status, 201);
    }

    let v1 = json!({
        "version": "v1",
        "format": "text/plain",
        "text": "oldmoveword in the original folder",
        "title": "Old subject",
        "author": "Alice",
        "date": "2026-01-01T00:00:00Z",
        "container": "INBOX/Offers",
        "tags": ["unseen"],
        "privacy": "default",
        "role": "attachment",
        "parent": "parent-old",
        "locator": "imap://INBOX/msg-1",
        "fields": {"thread": "t-old", "nested": {"a": 1}}
    });
    assert_eq!(put_item(&ts, &source, "move-1", &v1).await.status, 201);

    let db_path = ts.data_dir.join("hausteich.sqlite3");
    let doc_id_before: i64 = {
        let conn = rusqlite::Connection::open(&db_path).expect("open database");
        conn.query_row(
            "SELECT doc_id FROM items WHERE source_id = ?1 AND external_id = 'move-1'",
            [&source.id],
            |row| row.get(0),
        )
        .expect("doc id before")
    };

    let v2 = json!({
        "version": "v2",
        "format": "text/plain",
        "text": "newmoveword in the archive folder",
        "title": "New subject",
        "author": "Bob",
        "date": "2026-02-02T00:00:00Z",
        "container": "Archive/2026",
        "tags": ["seen", "archived"],
        "privacy": "sensitive",
        "role": "attachment",
        "parent": "parent-new",
        "locator": "imap://Archive/msg-9",
        "fields": {"thread": "t-new", "nested": {"b": 2}, "extra": ["x"]}
    });
    let replaced = put_item(&ts, &source, "move-1", &v2).await;
    assert_eq!(replaced.status, 200, "body: {}", replaced.text());

    let item: Value = get_item(&ts, &source, "move-1")
        .await
        .json()
        .expect("item JSON");
    assert_eq!(item["id"], "move-1");
    assert_eq!(item["source"], source.id);
    for field in [
        "version",
        "format",
        "text",
        "title",
        "author",
        "date",
        "container",
        "tags",
        "privacy",
        "role",
        "parent",
        "locator",
        "fields",
    ] {
        assert_eq!(item[field], v2[field], "field {field} after replacement");
    }

    let (doc_id_after, doc_count, old_chunk_count): (i64, i64, i64) = {
        let conn = rusqlite::Connection::open(&db_path).expect("open database");
        let doc_id = conn
            .query_row(
                "SELECT doc_id FROM items WHERE source_id = ?1 AND external_id = 'move-1'",
                [&source.id],
                |row| row.get(0),
            )
            .expect("doc id after");
        let doc_count = conn
            .query_row("SELECT COUNT(*) FROM search_documents", [], |row| {
                row.get(0)
            })
            .expect("search document count");
        let old_chunk_count = conn
            .query_row(
                "SELECT COUNT(*) FROM search_chunks WHERE doc_id = ?1 AND indexed_text LIKE '%oldmoveword%'",
                [doc_id],
                |row| row.get(0),
            )
            .expect("old chunk count");
        (doc_id, doc_count, old_chunk_count)
    };
    assert_eq!(doc_id_after, doc_id_before, "document id stays stable");
    assert_eq!(doc_count, 3, "no stale document left behind");
    assert_eq!(old_chunk_count, 0, "old chunks are replaced as a whole");

    let old_hits = search(&ts, &json!({"query": "oldmoveword", "limit": 10})).await;
    let old_hits: Value = old_hits.json().expect("search JSON");
    assert_eq!(old_hits["hits"].as_array().unwrap().len(), 0);

    let new_hits = search(&ts, &json!({"query": "newmoveword", "limit": 10})).await;
    let new_hits: Value = new_hits.json().expect("search JSON");
    let hits = new_hits["hits"].as_array().unwrap();
    assert_eq!(hits.len(), 1);
    assert_eq!(hits[0]["id"], "move-1");
    assert_eq!(hits[0]["version"], "v2");
    assert_eq!(hits[0]["parent"], "parent-new");
    assert_eq!(hits[0]["locator"], "imap://Archive/msg-9");
    assert_eq!(hits[0]["tags"], json!(["seen", "archived"]));
    assert_eq!(hits[0]["privacy"], "sensitive");
    assert_eq!(hits[0]["fields"], v2["fields"]);

    // A failed replacement leaves the previous version and its chunks intact.
    let bad_docling = json!({
        "version": "v3",
        "format": "application/vnd.docling.document+json",
        "text": "not a Docling document",
        "title": "Broken update"
    });
    assert_eq!(
        put_item(&ts, &source, "move-1", &bad_docling).await.status,
        422
    );
    let missing_parent = json!({
        "version": "v4",
        "format": "text/plain",
        "text": "should not replace the archived version",
        "role": "attachment"
    });
    assert_eq!(
        put_item(&ts, &source, "move-1", &missing_parent)
            .await
            .status,
        422
    );
    let after_failures: Value = get_item(&ts, &source, "move-1")
        .await
        .json()
        .expect("item JSON");
    assert_eq!(after_failures["version"], "v2");
    assert_eq!(after_failures["text"], v2["text"]);
    let still_new = search(&ts, &json!({"query": "newmoveword", "limit": 10})).await;
    let still_new: Value = still_new.json().expect("search JSON");
    assert_eq!(still_new["hits"].as_array().unwrap().len(), 1);
    let never_stored = search(&ts, &json!({"query": "should not replace", "limit": 10})).await;
    let never_stored: Value = never_stored.json().expect("search JSON");
    assert_eq!(never_stored["hits"].as_array().unwrap().len(), 0);
}

// TC-14, TC-23, TC-90: deleting an item removes it and its chunks, is
// source-scoped and token-authenticated, answers 204 for an unknown id, and
// removes items that name it as parent (descendants too).
#[tokio::test]
async fn tc_14_tc_23_tc_90_delete_item_descendants_and_unknown_id() {
    let ts = TestServer::start().await;
    let source = approve_source(&ts, "INBOX", "mail").await;
    let other_source = approve_source(&ts, "Archive", "document").await;

    let parent = json!({
        "version": "v1",
        "format": "text/plain",
        "text": "parent uniqueparentword"
    });
    assert_eq!(put_item(&ts, &source, "msg-1", &parent).await.status, 201);
    let child = json!({
        "version": "v1",
        "format": "text/plain",
        "text": "child uniquechildword",
        "role": "attachment",
        "parent": "msg-1"
    });
    assert_eq!(put_item(&ts, &source, "att-1", &child).await.status, 201);
    let grandchild = json!({
        "version": "v1",
        "format": "text/plain",
        "text": "grandchild uniquegrandchildword",
        "role": "attachment",
        "parent": "att-1"
    });
    assert_eq!(
        put_item(&ts, &source, "att-2", &grandchild).await.status,
        201
    );
    let unrelated = json!({
        "version": "v1",
        "format": "text/plain",
        "text": "unrelated uniqueunrelatedword"
    });
    assert_eq!(
        put_item(&ts, &source, "msg-2", &unrelated).await.status,
        201
    );
    let other_parent = json!({
        "version": "v1",
        "format": "text/plain",
        "text": "other source uniqueotherword"
    });
    assert_eq!(
        put_item(&ts, &other_source, "msg-1", &other_parent)
            .await
            .status,
        201
    );

    // Deleting an unknown id is a 204 no-op.
    assert_eq!(delete_item(&ts, &source, "missing-id").await.status, 204);

    // DELETE requires the source's own token and writes nothing otherwise.
    let path = format!("/v1/sources/{}/items/msg-1", source.id);
    let missing = ts
        .client
        .send("DELETE", &path, None, None, None)
        .await
        .expect("request completes");
    assert_eq!(missing.status, 401);
    let wrong_source = ts
        .client
        .send("DELETE", &path, Some(&other_source.token), None, None)
        .await
        .expect("request completes");
    assert_eq!(wrong_source.status, 403);
    assert_eq!(get_item(&ts, &source, "msg-1").await.status, 200);

    // Deleting the parent removes direct and further descendants.
    let deleted = delete_item(&ts, &source, "msg-1").await;
    assert_eq!(deleted.status, 204, "body: {}", deleted.text());
    assert_eq!(get_item(&ts, &source, "msg-1").await.status, 404);
    assert_eq!(get_item(&ts, &source, "att-1").await.status, 404);
    assert_eq!(get_item(&ts, &source, "att-2").await.status, 404);
    assert_eq!(get_item(&ts, &source, "msg-2").await.status, 200);
    assert_eq!(get_item(&ts, &other_source, "msg-1").await.status, 200);

    for query in [
        "uniqueparentword",
        "uniquechildword",
        "uniquegrandchildword",
    ] {
        let response = search(&ts, &json!({"query": query, "limit": 10})).await;
        let result: Value = response.json().expect("search JSON");
        assert_eq!(
            result["hits"].as_array().unwrap().len(),
            0,
            "deleted text {query} is no longer searchable"
        );
    }
    let still_there = search(&ts, &json!({"query": "uniqueunrelatedword", "limit": 10})).await;
    let still_there: Value = still_there.json().expect("search JSON");
    assert_eq!(still_there["hits"].as_array().unwrap().len(), 1);
    let other_source_hit = search(&ts, &json!({"query": "uniqueotherword", "limit": 10})).await;
    let other_source_hit: Value = other_source_hit.json().expect("search JSON");
    assert_eq!(other_source_hit["hits"].as_array().unwrap().len(), 1);

    // Deleting an already deleted id is still 204.
    assert_eq!(delete_item(&ts, &source, "msg-1").await.status, 204);

    // Deleting a child leaves its parent alone.
    let parent2 = json!({
        "version": "v1",
        "format": "text/plain",
        "text": "second parent"
    });
    assert_eq!(put_item(&ts, &source, "msg-3", &parent2).await.status, 201);
    let child2 = json!({
        "version": "v1",
        "format": "text/plain",
        "text": "second child",
        "role": "attachment",
        "parent": "msg-3"
    });
    assert_eq!(put_item(&ts, &source, "att-3", &child2).await.status, 201);
    assert_eq!(delete_item(&ts, &source, "att-3").await.status, 204);
    assert_eq!(get_item(&ts, &source, "att-3").await.status, 404);
    assert_eq!(get_item(&ts, &source, "msg-3").await.status, 200);

    // Removing every item of the source leaves no stale search rows.
    assert_eq!(delete_item(&ts, &source, "msg-2").await.status, 204);
    assert_eq!(delete_item(&ts, &source, "msg-3").await.status, 204);
    assert!(list_ids_and_versions(&list_items(&ts, &source.id, "").await).is_empty());
    let db_path = ts.data_dir.join("hausteich.sqlite3");
    let conn = rusqlite::Connection::open(&db_path).expect("open database");
    let (documents, chunks): (i64, i64) = conn
        .query_row(
            "SELECT
                (SELECT COUNT(*) FROM search_documents WHERE source = ?1),
                (SELECT COUNT(*) FROM search_chunks c
                 JOIN search_documents d ON d.doc_id = c.doc_id
                 WHERE d.source = ?1)",
            [&source.id],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .expect("search row counts");
    assert_eq!(documents, 0);
    assert_eq!(chunks, 0);
}

// TC-23: a failed delete rolls back both the item row and its search rows, so
// the item stays fetchable and searchable; a later successful delete removes
// both.
#[tokio::test]
async fn tc_23_failed_delete_keeps_item_and_chunks() {
    let ts = TestServer::start().await;
    let source = approve_source(&ts, "INBOX", "mail").await;
    let body = json!({
        "version": "v1",
        "format": "text/plain",
        "text": "atomicdeleteword stays searchable after a failed delete"
    });
    assert_eq!(put_item(&ts, &source, "msg-1", &body).await.status, 201);

    let db_path = ts.data_dir.join("hausteich.sqlite3");
    let conn = rusqlite::Connection::open(&db_path).expect("open database");
    conn.busy_timeout(std::time::Duration::from_secs(5))
        .expect("busy timeout");
    conn.execute_batch(
        "CREATE TRIGGER abort_item_delete
         BEFORE DELETE ON items
         WHEN OLD.external_id = 'msg-1'
         BEGIN
             SELECT RAISE(ABORT, 'injected item delete failure');
         END;",
    )
    .expect("inject failing trigger");

    let failed = delete_item(&ts, &source, "msg-1").await;
    assert_eq!(failed.status, 500, "body: {}", failed.text());

    assert_eq!(get_item(&ts, &source, "msg-1").await.status, 200);
    let search_result: Value = search(&ts, &json!({"query": "atomicdeleteword", "limit": 10}))
        .await
        .json()
        .expect("search JSON");
    assert_eq!(search_result["hits"].as_array().unwrap().len(), 1);
    let (documents, chunks): (i64, i64) = conn
        .query_row(
            "SELECT
                (SELECT COUNT(*) FROM search_documents WHERE source = ?1),
                (SELECT COUNT(*) FROM search_chunks c
                 JOIN search_documents d ON d.doc_id = c.doc_id
                 WHERE d.source = ?1)",
            [&source.id],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .expect("search row counts after failed delete");
    assert_eq!(documents, 1);
    assert!(chunks > 0);

    conn.execute_batch("DROP TRIGGER abort_item_delete;")
        .expect("remove failing trigger");
    assert_eq!(delete_item(&ts, &source, "msg-1").await.status, 204);
    assert_eq!(get_item(&ts, &source, "msg-1").await.status, 404);
    let after_delete: Value = search(&ts, &json!({"query": "atomicdeleteword", "limit": 10}))
        .await
        .json()
        .expect("search JSON");
    assert_eq!(after_delete["hits"].as_array().unwrap().len(), 0);
    let (documents, chunks): (i64, i64) = conn
        .query_row(
            "SELECT
                (SELECT COUNT(*) FROM search_documents WHERE source = ?1),
                (SELECT COUNT(*) FROM search_chunks c
                 JOIN search_documents d ON d.doc_id = c.doc_id
                 WHERE d.source = ?1)",
            [&source.id],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .expect("search row counts after delete");
    assert_eq!(documents, 0);
    assert_eq!(chunks, 0);
}

// TC-24: the item list returns ids and versions in id order with an exclusive
// after cursor and a limit, page by page, and reflects replacements.
#[tokio::test]
async fn tc_24_item_list_orders_and_pages_by_id() {
    let ts = TestServer::start().await;
    let source = approve_source(&ts, "INBOX", "mail").await;
    let other_source = approve_source(&ts, "Archive", "document").await;

    for (id, version) in [("b", "vb1"), ("a", "va1"), ("d", "vd1"), ("c", "vc1")] {
        let body = json!({
            "version": version,
            "format": "text/plain",
            "text": format!("body of {id}")
        });
        assert_eq!(put_item(&ts, &source, id, &body).await.status, 201);
    }
    let other = json!({
        "version": "vx",
        "format": "text/plain",
        "text": "other source body"
    });
    assert_eq!(put_item(&ts, &other_source, "x", &other).await.status, 201);
    // A later version of an existing id shows the current version in the list.
    let updated = json!({
        "version": "vb2",
        "format": "text/plain",
        "text": "body of b updated"
    });
    assert_eq!(put_item(&ts, &source, "b", &updated).await.status, 200);

    let all = list_items(&ts, &source.id, "").await;
    assert_eq!(
        list_ids_and_versions(&all),
        pairs(&[("a", "va1"), ("b", "vb2"), ("c", "vc1"), ("d", "vd1")])
    );

    let page_one = list_items(&ts, &source.id, "limit=2").await;
    assert_eq!(
        list_ids_and_versions(&page_one),
        pairs(&[("a", "va1"), ("b", "vb2")])
    );
    let page_two = list_items(&ts, &source.id, "after=b&limit=2").await;
    assert_eq!(
        list_ids_and_versions(&page_two),
        pairs(&[("c", "vc1"), ("d", "vd1")])
    );
    let page_three = list_items(&ts, &source.id, "after=d&limit=2").await;
    assert!(list_ids_and_versions(&page_three).is_empty());

    // after is exclusive by id, even when the id is not in the list.
    let after_a = list_items(&ts, &source.id, "after=a&limit=10").await;
    assert_eq!(
        list_ids_and_versions(&after_a),
        pairs(&[("b", "vb2"), ("c", "vc1"), ("d", "vd1")])
    );
    let after_gap = list_items(&ts, &source.id, "after=bb&limit=10").await;
    assert_eq!(
        list_ids_and_versions(&after_gap),
        pairs(&[("c", "vc1"), ("d", "vd1")])
    );

    // Unauthenticated read is allowed; another source's items are not listed.
    let other_list = list_items(&ts, &other_source.id, "").await;
    assert_eq!(list_ids_and_versions(&other_list), pairs(&[("x", "vx")]));

    // Limits are validated and bounded; unknown sources answer 404.
    for bad_query in ["limit=0", "limit=abc", "limit=-1", "limit=1001"] {
        let response = list_items(&ts, &source.id, bad_query).await;
        assert_eq!(
            response.status,
            422,
            "query {bad_query} must be refused: {}",
            response.text()
        );
    }
    let max = list_items(&ts, &source.id, "limit=1000").await;
    assert_eq!(max.status, 200);
    let unknown = list_items(&ts, "src_missing", "").await;
    assert_eq!(unknown.status, 404);
}

// TC-13, TC-14, TC-16, TC-19: required fields, accepted formats, attachment
// parents and privacy labels are validated; parent is stored on the child and
// no children field is stored or returned.
#[tokio::test]
async fn tc_13_tc_14_tc_16_tc_19_intake_validation_parent_and_privacy() {
    let ts = TestServer::start().await;
    let source = approve_source(&ts, "INBOX", "mail").await;
    let other_source = approve_source(&ts, "Archive", "document").await;

    let valid = json!({
        "version": "v1",
        "format": "text/plain",
        "text": "body"
    });
    for missing in ["version", "format", "text"] {
        let mut body = valid.clone();
        body.as_object_mut().unwrap().remove(missing);
        let response = put_item(&ts, &source, "missing-field", &body).await;
        assert_eq!(
            response.status,
            422,
            "missing {missing} must be refused: {}",
            response.text()
        );
    }
    let empty_version = json!({"version": "  ", "format": "text/plain", "text": "body"});
    assert_eq!(
        put_item(&ts, &source, "empty-version", &empty_version)
            .await
            .status,
        422
    );
    for format in ["application/pdf", "text/plain; charset=utf-8", ""] {
        let body = json!({"version": "v1", "format": format, "text": "body"});
        assert_eq!(
            put_item(&ts, &source, "bad-format", &body).await.status,
            422,
            "format {format:?} must be refused"
        );
    }
    assert_eq!(get_item(&ts, &source, "missing-field").await.status, 404);
    assert_eq!(get_item(&ts, &source, "bad-format").await.status, 404);

    // Attachments need a held parent in the same source.
    let parent = json!({
        "version": "p1",
        "format": "text/plain",
        "text": "Message body"
    });
    assert_eq!(
        put_item(&ts, &source, "parent-msg", &parent).await.status,
        201
    );
    let other_parent = json!({
        "version": "p1",
        "format": "text/plain",
        "text": "Other source body"
    });
    assert_eq!(
        put_item(&ts, &other_source, "other-parent", &other_parent)
            .await
            .status,
        201
    );

    let no_parent = json!({
        "version": "a1",
        "format": "text/plain",
        "text": "attachment body",
        "role": "attachment"
    });
    assert_eq!(
        put_item(&ts, &source, "att-no-parent", &no_parent)
            .await
            .status,
        422
    );
    let unknown_parent = json!({
        "version": "a1",
        "format": "text/plain",
        "text": "attachment body",
        "role": "attachment",
        "parent": "does-not-exist"
    });
    assert_eq!(
        put_item(&ts, &source, "att-unknown-parent", &unknown_parent)
            .await
            .status,
        422
    );
    let cross_source_parent = json!({
        "version": "a1",
        "format": "text/plain",
        "text": "attachment body",
        "role": "attachment",
        "parent": "other-parent"
    });
    assert_eq!(
        put_item(&ts, &source, "att-cross-parent", &cross_source_parent)
            .await
            .status,
        422
    );
    let attachment = json!({
        "version": "a1",
        "format": "text/plain",
        "text": "attachment body",
        "role": "attachment",
        "parent": "parent-msg"
    });
    assert_eq!(
        put_item(&ts, &source, "att-1", &attachment).await.status,
        201
    );
    let child: Value = get_item(&ts, &source, "att-1")
        .await
        .json()
        .expect("child JSON");
    assert_eq!(child["parent"], "parent-msg");
    assert_eq!(child["role"], "attachment");
    let parent_item: Value = get_item(&ts, &source, "parent-msg")
        .await
        .json()
        .expect("parent JSON");
    assert!(
        parent_item.get("children").is_none(),
        "no children field is stored or returned"
    );

    // Privacy defaults to default, accepts sensitive, and refuses other values.
    let default_privacy: Value = get_item(&ts, &source, "parent-msg")
        .await
        .json()
        .expect("item JSON");
    assert_eq!(default_privacy["privacy"], "default");
    let bad_privacy = json!({
        "version": "v1",
        "format": "text/plain",
        "text": "body",
        "privacy": "secret"
    });
    assert_eq!(
        put_item(&ts, &source, "bad-privacy", &bad_privacy)
            .await
            .status,
        422
    );
    let found = search(&ts, &json!({"query": "body", "limit": 10})).await;
    let found: Value = found.json().expect("search JSON");
    let default_hit = found["hits"]
        .as_array()
        .unwrap()
        .iter()
        .find(|hit| hit["id"] == "parent-msg")
        .expect("parent hit present");
    assert_eq!(default_hit["privacy"], "default");
}

// TC-2, TC-11, TC-15, TC-68: a delivered item with common and custom fields is
// stored, indexed and returned by search; GET of the item returns its stored
// text and all common and custom fields.
#[tokio::test]
async fn tc_02_tc_11_tc_15_tc_68_deliver_and_get_item_with_all_fields() {
    let ts = TestServer::start().await;
    let source = approve_source(&ts, "INBOX", "mail").await;

    let fields = json!({
        "recipients": ["bob@example.test"],
        "thread": "thread-1",
        "attachments": [{"name": "offer.pdf", "media_type": "application/pdf", "size": 48211}]
    });
    let body = json!({
        "version": "v1",
        "format": "text/plain",
        "text": "The heat pump offer from last spring covers installation and service.",
        "title": "Heat pump offer",
        "author": "Alice <alice@example.test>",
        "date": "2026-03-14T09:26:53Z",
        "container": "INBOX/Offers",
        "tags": ["inbox", "offer"],
        "privacy": "sensitive",
        "locator": "imap://mailbox/msg-1",
        "fields": fields.clone()
    });

    let response = put_item(&ts, &source, "msg-1", &body).await;
    assert_eq!(response.status, 201, "body: {}", response.text());

    let fetched = get_item(&ts, &source, "msg-1").await;
    assert_eq!(fetched.status, 200, "body: {}", fetched.text());
    let item: Value = fetched.json().expect("item JSON");
    assert_eq!(item["source"], source.id);
    assert_eq!(item["id"], "msg-1");
    assert_eq!(item["version"], "v1");
    assert_eq!(item["format"], "text/plain");
    assert_eq!(item["text"], body["text"]);
    assert_eq!(item["title"], "Heat pump offer");
    assert_eq!(item["author"], "Alice <alice@example.test>");
    assert_eq!(item["date"], "2026-03-14T09:26:53Z");
    assert_eq!(item["container"], "INBOX/Offers");
    assert_eq!(item["tags"], json!(["inbox", "offer"]));
    assert_eq!(item["privacy"], "sensitive");
    assert_eq!(item["locator"], "imap://mailbox/msg-1");
    assert_eq!(item["fields"], fields);

    let found = search(&ts, &json!({"query": "heat pump", "limit": 10})).await;
    assert_eq!(found.status, 200, "body: {}", found.text());
    let result: Value = found.json().expect("search JSON");
    let hits = result["hits"].as_array().expect("hits array");
    assert_eq!(hits.len(), 1, "one item matches");
    let hit = &hits[0];
    assert_eq!(hit["id"], "msg-1");
    assert_eq!(hit["source"], source.id);
    assert_eq!(hit["version"], "v1");
    assert_eq!(hit["format"], "text/plain");
    assert_eq!(hit["title"], "Heat pump offer");
    assert_eq!(hit["author"], "Alice <alice@example.test>");
    assert_eq!(hit["date"], "2026-03-14T09:26:53Z");
    assert_eq!(hit["container"], "INBOX/Offers");
    assert_eq!(hit["tags"], json!(["inbox", "offer"]));
    assert_eq!(hit["privacy"], "sensitive");
    assert_eq!(hit["locator"], "imap://mailbox/msg-1");
    assert_eq!(hit["fields"], fields);
    let passages = hit["passages"].as_array().expect("passages array");
    assert!(!passages.is_empty());
    assert!(passages[0]["text"]
        .as_str()
        .unwrap()
        .contains("heat pump offer"));
    assert!(hit["score"].as_f64().unwrap() > 0.0);
}
