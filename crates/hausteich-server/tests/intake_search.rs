use hausteich_client::{ApprovedSource, ClientResponse, ProposedSource};
use hausteich_test_pond::TestPond;
use serde_json::{json, Value};

async fn approve_source(ts: &TestPond, name: &str, kind: &str) -> ApprovedSource {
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
    ts.approve(&registration.registration_id, &registration.secret, &[name])
        .await
        .into_iter()
        .next()
        .expect("one approved source")
}

async fn put_item(
    ts: &TestPond,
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

async fn patch_item(
    ts: &TestPond,
    source: &ApprovedSource,
    id: &str,
    body: &Value,
) -> ClientResponse {
    let path = format!("/v1/sources/{}/items/{id}", source.id);
    let bytes = serde_json::to_vec(body).expect("JSON body serializes");
    ts.client
        .send(
            "PATCH",
            &path,
            Some(&source.token),
            Some("application/json"),
            Some(&bytes),
        )
        .await
        .expect("PATCH request completes")
}

async fn get_item(ts: &TestPond, source: &ApprovedSource, id: &str) -> ClientResponse {
    let path = format!("/v1/sources/{}/items/{id}", source.id);
    ts.client.get(&path).await.expect("GET request completes")
}

async fn delete_item(ts: &TestPond, source: &ApprovedSource, id: &str) -> ClientResponse {
    let path = format!("/v1/sources/{}/items/{id}", source.id);
    ts.client
        .send("DELETE", &path, Some(&source.token), None, None)
        .await
        .expect("DELETE request completes")
}

async fn list_items(ts: &TestPond, source_id: &str, query: &str) -> ClientResponse {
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

fn list_entries(response: &ClientResponse) -> Vec<Value> {
    assert_eq!(response.status, 200, "body: {}", response.text());
    let body: Value = response.json().expect("item list JSON");
    body["items"].as_array().expect("items array").clone()
}

fn list_ids_and_versions(response: &ClientResponse) -> Vec<(String, String)> {
    list_entries(response)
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

async fn search(ts: &TestPond, body: &Value) -> ClientResponse {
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
    let ts = TestPond::start().await;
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

    async fn hit_ids(ts: &TestPond, body: Value) -> Vec<String> {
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

    // Filter values are bound SQL parameters, never interpolated.
    assert!(hit_ids(
        &ts,
        json!({
            "query": "sharedkeyword",
            "filters": {"author": "Alice' OR '1'='1"},
            "limit": 10
        })
    )
    .await
    .is_empty());
}

// TC-65: grouped search returns one hit per item, up to three best passages
// ordered best-first, item score equal to best chunk score, no thread
// grouping, and all common and custom metadata fields on the hit.
#[tokio::test]
async fn tc_65_grouped_hits_passages_scores_and_metadata() {
    let ts = TestPond::start().await;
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
    let child_pos = hits
        .iter()
        .position(|hit| hit["id"] == "child-1")
        .expect("child hit present");
    let other_pos = hits
        .iter()
        .position(|hit| hit["id"] == "other-1")
        .expect("same-thread other item is a separate hit");
    assert_ne!(
        child_pos, other_pos,
        "one hit per item, not grouped by thread"
    );
    assert!(
        hits.iter().filter(|hit| hit["id"] == "child-1").count() == 1,
        "each item appears once"
    );

    let hit = &hits[child_pos];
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
// with the built-in potion-multilingual-128M model. Paraphrase and
// cross-language queries share no exact token with the target document, so
// ranking relies on the real model's semantic embeddings, not folded tokens.
#[tokio::test]
async fn tc_66_tc_67_tc_93_multilingual_search_without_auth_or_llm() {
    let ts = TestPond::start().await;
    let source = approve_source(&ts, "Languages", "mail").await;

    let items = [
        (
            "en",
            "Our furnace technician visits every autumn to inspect the radiator system and clean the pipes.",
        ),
        (
            "de",
            "Der Gärtner pflanzt im Frühling Tomaten, Gurken und Kräuter im Garten.",
        ),
        (
            "es",
            "La receta lleva albahaca fresca, tomates maduros y aceite de oliva.",
        ),
        (
            "pt",
            "O avião para Lisboa parte amanhã de manhã do aeroporto.",
        ),
    ];
    for (id, text) in items {
        let body = json!({
            "version": "v1",
            "format": "text/plain",
            "text": text
        });
        assert_eq!(put_item(&ts, &source, id, &body).await.status, 201);
    }

    fn tokens(text: &str) -> Vec<String> {
        text.split(|ch: char| !ch.is_alphanumeric())
            .filter(|token| !token.is_empty())
            .map(str::to_lowercase)
            .collect()
    }

    fn assert_no_shared_token(query: &str, document: &str) {
        let query_tokens = tokens(query);
        let document_tokens = tokens(document);
        assert!(
            !query_tokens
                .iter()
                .any(|token| document_tokens.contains(token)),
            "query {query:?} shares an exact token with {document:?}"
        );
    }

    async fn first_id_without_token(ts: &TestPond, query: &str) -> Option<String> {
        let response = search(ts, &json!({"query": query, "limit": 10})).await;
        assert_eq!(response.status, 200, "query {query} failed");
        let result: Value = response.json().expect("search JSON");
        result["hits"]
            .as_array()
            .unwrap()
            .first()
            .map(|hit| hit["id"].as_str().expect("hit id").to_string())
    }

    let document_text = |id: &str| {
        items
            .iter()
            .find(|(item_id, _)| *item_id == id)
            .map(|(_, text)| *text)
            .expect("known document")
    };

    // Same-language paraphrases with no exact token overlap, one per language.
    for (query, expected_id) in [
        ("heating repair appointment in fall", "en"),
        ("Pflanzenpflege Gewächshaus", "de"),
        ("ingredientes para cocinar salsa", "es"),
        ("bilhete aéreo viagem", "pt"),
    ] {
        assert_no_shared_token(query, document_text(expected_id));
        assert_eq!(
            first_id_without_token(&ts, query).await.as_deref(),
            Some(expected_id),
            "paraphrase query {query:?}"
        );
    }

    // Cross-language queries exercise the multilingual embedding space. These
    // queries have no tokens in common with the German, Spanish or Portuguese
    // target documents; the full-text ranking contributes nothing for them.
    for (query, expected_id) in [
        ("gardening growing vegetables in the garden", "de"),
        ("fresh tomatoes olive oil cooking", "es"),
        ("plane trip to the airport", "pt"),
    ] {
        assert_no_shared_token(query, document_text(expected_id));
        assert_eq!(
            first_id_without_token(&ts, query).await.as_deref(),
            Some(expected_id),
            "cross-language query {query:?}"
        );
    }

    // Literal accented and case-folded queries also rank the right document.
    assert_eq!(
        first_id_without_token(&ts, "GÄRTNER").await.as_deref(),
        Some("de")
    );
    assert_eq!(
        first_id_without_token(&ts, "AVIÃO").await.as_deref(),
        Some("pt")
    );

    let item = get_item(&ts, &source, "de").await;
    assert_eq!(item.status, 200);
    assert_eq!(item.json::<Value>().unwrap()["text"], document_text("de"));
}

// TC-16, TC-59, TC-60: all four accepted formats are cut into chunks and
// searchable, and an item title is indexed as outer context without being part
// of the returned passage text. A word only in the title finds a body chunk.
#[tokio::test]
async fn tc_16_tc_59_tc_60_all_formats_and_title_context() {
    let ts = TestPond::start().await;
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

    // Script content is not part of the HTML chunks or text. Semantic search
    // may return the HTML item for any query, so inspect every returned passage
    // and the stored RAGite chunks instead of expecting zero hits.
    let script = search(&ts, &json!({"query": "ignoreme", "limit": 10})).await;
    assert_eq!(script.status, 200);
    let script: Value = script.json().expect("search JSON");
    for hit in script["hits"].as_array().unwrap() {
        for passage in hit["passages"].as_array().unwrap() {
            let text = passage["text"].as_str().unwrap();
            assert!(!text.contains("ignoreme"), "script text leaked: {text:?}");
            assert!(!text.contains("<script"), "script tag leaked: {text:?}");
        }
    }
    {
        let conn = rusqlite::Connection::open(ts.data_dir.join("hausteich.sqlite3"))
            .expect("open database");
        let html_chunks: Vec<String> = conn
            .prepare(
                "SELECT c.text FROM hausteich_chunk_rows c
                 JOIN hausteich_documents d ON d.doc_id = c.doc_id
                 JOIN items i ON i.doc_id = d.doc_id
                 WHERE i.external_id = 'html'",
            )
            .expect("html chunk query")
            .query_map([], |row| row.get(0))
            .expect("query html chunks")
            .collect::<Result<_, _>>()
            .expect("html chunk texts");
        assert!(!html_chunks.is_empty());
        assert!(html_chunks
            .iter()
            .all(|chunk| !chunk.contains("ignoreme") && !chunk.contains("script")));
    }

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

    // The item title is the outermost heading-path entry above the Docling
    // document's own heading path, and stays out of the chunk text.
    {
        let conn = rusqlite::Connection::open(ts.data_dir.join("hausteich.sqlite3"))
            .expect("open database");
        let mut stmt = conn
            .prepare(
                "SELECT c.heading_path, c.text FROM hausteich_chunk_rows c
                 JOIN hausteich_documents d ON d.doc_id = c.doc_id
                 JOIN items i ON i.doc_id = d.doc_id
                 WHERE i.external_id = 'docling'",
            )
            .expect("docling chunk query");
        let rows: Vec<(String, String)> = stmt
            .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))
            .expect("query docling chunks")
            .collect::<Result<_, _>>()
            .expect("docling chunk rows");
        let body = rows
            .iter()
            .find(|(_, text)| text.contains("doclingbodykeyword"))
            .expect("docling body chunk");
        let heading_path: Vec<String> = serde_json::from_str(&body.0).expect("heading path JSON");
        assert_eq!(heading_path[0], "DoclingTitleWord");
        assert_eq!(heading_path[1], "Docling Body Title");
        assert_eq!(heading_path[2], "Overview");
        assert!(!body.1.contains("DoclingTitleWord"));
        assert!(!body.1.contains("Docling Body Title"));
    }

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

// TC-61, TC-63: Hausteich records the real built-in RAGite model descriptor in
// the RAGite table meta and stores real model embeddings in the RAGite tables
// in Hausteich's own SQLite database; search persists across a server restart.
#[tokio::test]
async fn tc_61_model_descriptor_and_sqlite_persistence() {
    let ts = TestPond::start().await;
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

        let builtin = ragite_models::default_model().expect("built-in RAGite model");
        let (model_id, dimension, cutoff): (String, i64, f64) = conn
            .query_row(
                "SELECT model_id, dimension, cosine_cutoff FROM hausteich_meta",
                [],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
            )
            .expect("RAGite table meta row");
        assert_eq!(
            model_id,
            ragite_models::potion_multilingual_128m::TECHNICAL_ID
        );
        assert_eq!(model_id, builtin.id());
        assert_eq!(dimension, builtin.dimension() as i64);
        assert_eq!(dimension, 256);
        assert_eq!(cutoff, 0.75);
        assert!(
            (cutoff - builtin.cosine_cutoff()).abs() > f64::EPSILON,
            "Hausteich stores its calibrated cutoff, not the model default"
        );

        let mut stmt = conn
            .prepare("SELECT name FROM sqlite_master WHERE type = 'table'")
            .expect("tables");
        let tables: Vec<String> = stmt
            .query_map([], |row| row.get(0))
            .expect("query tables")
            .collect::<Result<Vec<_>, _>>()
            .expect("table names");
        for expected in [
            "hausteich_documents",
            "hausteich_chunk_rows",
            "hausteich_meta",
            "hausteich_vec",
            "hausteich_fts",
        ] {
            assert!(
                tables.iter().any(|name| name == expected),
                "missing RAGite table {expected}"
            );
        }
        for old in ["search_meta", "search_documents", "search_chunks"] {
            assert!(
                !tables.iter().any(|name| name == old),
                "old local table {old} must not exist"
            );
        }

        let doc_count: i64 = conn
            .query_row("SELECT COUNT(*) FROM hausteich_documents", [], |row| {
                row.get(0)
            })
            .expect("documents count");
        assert_eq!(doc_count, 1);
        let chunk_count: i64 = conn
            .query_row("SELECT COUNT(*) FROM hausteich_chunk_rows", [], |row| {
                row.get(0)
            })
            .expect("chunk count");
        assert!(chunk_count >= 1);
        let vec_sql: String = conn
            .query_row(
                "SELECT sql FROM sqlite_master WHERE type = 'table' AND name = 'hausteich_vec'",
                [],
                |row| row.get(0),
            )
            .expect("RAGite vector table schema");
        assert!(
            vec_sql.contains("float[256]") && vec_sql.contains("distance_metric=cosine"),
            "unexpected RAGite vector table schema: {vec_sql}"
        );
    }

    let ts = ts.restart().await;
    let response = search(&ts, &json!({"query": "persistencekeyword", "limit": 10})).await;
    assert_eq!(response.status, 200);
    let result: Value = response.json().expect("search JSON");
    let hits = result["hits"].as_array().unwrap();
    assert_eq!(hits.len(), 1);
    assert_eq!(hits[0]["id"], "msg-1");
}

// TC-12, TC-17: a PUT of the stored version keeps the stored text and title and
// answers 200; a new version replaces text, all common and custom fields and
// chunks; an external id stays stable. The names a source can rename at an
// unchanged version are refreshed in place and are asserted in
// `a_put_of_the_stored_version_refreshes_names_and_locator_in_place`.
#[tokio::test]
async fn tc_12_tc_17_same_version_noop_and_new_version_replaces_item() {
    let ts = TestPond::start().await;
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

    // Same version: the stored text and title stay even if the body differs.
    let same_version = json!({
        "version": "v1",
        "format": "text/plain",
        "text": "should not replace anything",
        "title": "Ignored title",
        "author": "Alice",
        "container": "INBOX/Old",
        "tags": ["old"],
        "fields": {"thread": "t-1"}
    });
    let response = put_item(&ts, &source, "msg-1", &same_version).await;
    assert_eq!(response.status, 200, "body: {}", response.text());
    let item: Value = get_item(&ts, &source, "msg-1")
        .await
        .json()
        .expect("item JSON");
    assert_eq!(item["text"], v1["text"]);
    assert_eq!(item["title"], "Old title");
    assert_eq!(
        item["fields"],
        json!({"thread": "t-1"}),
        "the names and custom fields the body repeats leave the item as stored"
    );
    let old_search = search(&ts, &json!({"query": "oldword", "limit": 10})).await;
    let old_hits: Value = old_search.json().expect("search JSON");
    assert_eq!(old_hits["hits"].as_array().unwrap().len(), 1);
    let ignored_search = search(&ts, &json!({"query": "should not replace", "limit": 10})).await;
    let ignored_hits: Value = ignored_search.json().expect("search JSON");
    for hit in ignored_hits["hits"].as_array().unwrap() {
        for passage in hit["passages"].as_array().unwrap() {
            let text = passage["text"].as_str().unwrap();
            assert!(
                !text.contains("should not replace"),
                "same-version body must not be indexed: {text:?}"
            );
        }
    }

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
    for hit in stale["hits"].as_array().unwrap() {
        for passage in hit["passages"].as_array().unwrap() {
            let text = passage["text"].as_str().unwrap();
            assert!(
                !text.contains("oldword"),
                "replaced old text must no longer be indexed: {text:?}"
            );
        }
    }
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

// TC-18, TC-119: a patch of `title`, `format` or `text` rebuilds the chunks
// from the stored item, replaces the old passages, keeps every other attribute
// and is searchable when the call returns; a script body cut away by a format
// change is no longer in any passage.
#[tokio::test]
async fn tc_18_tc_119_patch_title_format_and_text_rebuild_chunks() {
    let ts = TestPond::start().await;
    let source = approve_source(&ts, "Archive", "document").await;

    let delivered = json!({
        "version": "v1",
        "format": "text/plain",
        "title": "OldTitleContext",
        "author": "Alice",
        "container": "Folder",
        "tags": ["filing"],
        "text": "The oldpassageword sits beside <script>scriptonlyword</script> in the body.",
        "fields": {"thread": "t-1"}
    });
    assert_eq!(
        put_item(&ts, &source, "doc-1", &delivered).await.status,
        201
    );

    // A title patch is a new cut: the title is context on every chunk.
    let response = patch_item(
        &ts,
        &source,
        "doc-1",
        &json!({"title": "RenewedTitleContext"}),
    )
    .await;
    assert_eq!(response.status, 200, "body: {}", response.text());
    let item: Value = get_item(&ts, &source, "doc-1")
        .await
        .json()
        .expect("item JSON");
    assert_eq!(item["title"], "RenewedTitleContext");
    assert_eq!(item["text"], delivered["text"]);
    assert_eq!(item["format"], "text/plain");
    let title_hit = search(&ts, &json!({"query": "RenewedTitleContext", "limit": 10})).await;
    assert_eq!(title_hit.status, 200);
    let title_hit: Value = title_hit.json().expect("search JSON");
    let hit = title_hit["hits"]
        .as_array()
        .unwrap()
        .iter()
        .find(|hit| hit["id"] == "doc-1")
        .unwrap_or_else(|| panic!("patched title must find the item: {title_hit}"));
    assert_eq!(hit["title"], "RenewedTitleContext");
    assert!(
        hit["passages"]
            .as_array()
            .unwrap()
            .iter()
            .all(|passage| !passage["text"]
                .as_str()
                .unwrap()
                .contains("RenewedTitleContext")),
        "the title is chunk context and not returned passage text"
    );

    // A format patch is a new cut: the HTML cutter drops the script body.
    let response = patch_item(&ts, &source, "doc-1", &json!({"format": "text/html"})).await;
    assert_eq!(response.status, 200, "body: {}", response.text());
    let item: Value = get_item(&ts, &source, "doc-1")
        .await
        .json()
        .expect("item JSON");
    assert_eq!(item["format"], "text/html");
    assert_eq!(item["title"], "RenewedTitleContext");
    let script = search(&ts, &json!({"query": "scriptonlyword", "limit": 10})).await;
    assert_eq!(script.status, 200);
    let script: Value = script.json().expect("search JSON");
    for hit in script["hits"].as_array().unwrap() {
        for passage in hit["passages"].as_array().unwrap() {
            let text = passage["text"].as_str().unwrap();
            assert!(
                !text.contains("scriptonlyword"),
                "a format patch must cut the stored text again: {text:?}"
            );
        }
    }

    // A text patch is a new cut: the new words are searchable as soon as the
    // call returns and the old passage is gone.
    let response = patch_item(
        &ts,
        &source,
        "doc-1",
        &json!({"text": "The newpassageword replaces the old body."}),
    )
    .await;
    assert_eq!(response.status, 200, "body: {}", response.text());
    let item: Value = get_item(&ts, &source, "doc-1")
        .await
        .json()
        .expect("item JSON");
    assert_eq!(item["text"], "The newpassageword replaces the old body.");
    assert_eq!(item["format"], "text/html");
    assert_eq!(item["title"], "RenewedTitleContext");
    assert_eq!(item["author"], "Alice");
    assert_eq!(item["container"], "Folder");
    assert_eq!(item["tags"], json!(["filing"]));
    assert_eq!(item["fields"], json!({"thread": "t-1"}));

    let fresh = search(&ts, &json!({"query": "newpassageword", "limit": 10})).await;
    assert_eq!(fresh.status, 200);
    let fresh: Value = fresh.json().expect("search JSON");
    let hits = fresh["hits"].as_array().unwrap();
    assert_eq!(hits.len(), 1, "the patched text is searchable at once");
    assert_eq!(hits[0]["id"], "doc-1");
    assert!(hits[0]["passages"]
        .as_array()
        .unwrap()
        .iter()
        .any(|passage| passage["text"]
            .as_str()
            .unwrap()
            .contains("newpassageword replaces the old body")));

    let stale = search(&ts, &json!({"query": "oldpassageword", "limit": 10})).await;
    assert_eq!(stale.status, 200);
    let stale: Value = stale.json().expect("search JSON");
    for hit in stale["hits"].as_array().unwrap() {
        for passage in hit["passages"].as_array().unwrap() {
            let text = passage["text"].as_str().unwrap();
            assert!(
                !text.contains("oldpassageword"),
                "a text patch must replace the old passages: {text:?}"
            );
        }
    }
}

// TC-119: a patch never creates an item, needs the source's own token, refuses
// a body that is not an object, refuses a value a delivery would refuse, an
// unheld parent and a patch that would strip an attachment item's role or
// parent, and leaves the stored item unchanged when it refuses.
// TC-119: a present `null` is invalid for every attribute of a patch. It
// answers 422 and changes nothing; an absent attribute keeps its stored value.
// `null` is not a second way to say "absent" and never clears a value.
#[tokio::test]
async fn tc_119_a_null_attribute_is_refused_and_the_item_keeps_its_values() {
    let ts = TestPond::start().await;
    let source = approve_source(&ts, "INBOX", "mail").await;

    let body = json!({
        "version": "v1",
        "format": "text/plain",
        "text": "The original body.",
        "title": "Original title",
        "author": "Alice",
        "date": "2026-03-14T09:26:53Z",
        "container": "INBOX",
        "tags": ["work"],
        "privacy": "sensitive",
        "role": "attachment",
        "parent": "parent-msg",
        "locator": "imap://INBOX/1",
        "fields": {"flags": ["\\Seen"]}
    });
    // The parent the attachment role points at has to exist.
    assert_eq!(
        put_item(
            &ts,
            &source,
            "parent-msg",
            &json!({
                "version": "p1",
                "format": "text/plain",
                "text": "The parent message body."
            })
        )
        .await
        .status,
        201
    );
    assert_eq!(put_item(&ts, &source, "null-1", &body).await.status, 201);
    let before: Value = get_item(&ts, &source, "null-1")
        .await
        .json()
        .expect("item JSON");

    for attribute in [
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
        let mut patch = serde_json::Map::new();
        patch.insert(attribute.to_string(), Value::Null);
        let response = patch_item(&ts, &source, "null-1", &Value::Object(patch)).await;
        assert_eq!(
            response.status,
            422,
            "a null {attribute} must be refused: {}",
            response.text()
        );
        assert_eq!(
            get_item(&ts, &source, "null-1")
                .await
                .json::<Value>()
                .expect("item JSON"),
            before,
            "a refused null {attribute} leaves the item unchanged"
        );
    }

    // A null among valid attributes refuses the whole patch: nothing is applied.
    let mixed = json!({"title": "Changed", "author": null});
    let response = patch_item(&ts, &source, "null-1", &mixed).await;
    assert_eq!(response.status, 422, "body: {}", response.text());
    assert_eq!(
        get_item(&ts, &source, "null-1")
            .await
            .json::<Value>()
            .expect("item JSON"),
        before,
        "a refused patch applies none of its attributes"
    );
}

#[tokio::test]
async fn tc_119_patch_refusals_leave_the_item_unchanged() {
    let ts = TestPond::start().await;
    let source = approve_source(&ts, "INBOX", "mail").await;
    let other_source = approve_source(&ts, "Archive", "document").await;

    let parent_body = json!({
        "version": "p1",
        "format": "text/plain",
        "text": "The parent message body.",
        "title": "Parent",
        "author": "Alice"
    });
    assert_eq!(
        put_item(&ts, &source, "parent-msg", &parent_body)
            .await
            .status,
        201
    );
    let attachment_body = json!({
        "version": "a1",
        "format": "text/plain",
        "text": "The attachment body.",
        "role": "attachment",
        "parent": "parent-msg"
    });
    assert_eq!(
        put_item(&ts, &source, "att-1", &attachment_body)
            .await
            .status,
        201
    );
    let other_body = json!({
        "version": "o1",
        "format": "text/plain",
        "text": "Another source's item."
    });
    assert_eq!(
        put_item(&ts, &other_source, "other-1", &other_body)
            .await
            .status,
        201
    );

    let before: Value = get_item(&ts, &source, "parent-msg")
        .await
        .json()
        .expect("parent JSON");
    let attachment_before: Value = get_item(&ts, &source, "att-1")
        .await
        .json()
        .expect("attachment JSON");

    // An unknown id answers 404 and is never created.
    let response = patch_item(&ts, &source, "never-delivered", &json!({"title": "x"})).await;
    assert_eq!(response.status, 404, "body: {}", response.text());
    assert_eq!(
        get_item(&ts, &source, "never-delivered").await.status,
        404,
        "a patch must not create an item"
    );

    // A body that is not a JSON object answers 422 and changes nothing.
    let response = patch_item(&ts, &source, "parent-msg", &json!(["not", "an", "object"])).await;
    assert_eq!(response.status, 422, "body: {}", response.text());
    assert_eq!(
        get_item(&ts, &source, "parent-msg")
            .await
            .json::<Value>()
            .expect("item JSON"),
        before
    );

    // The source token is required and must belong to this source.
    let path = format!("/v1/sources/{}/items/parent-msg", source.id);
    let bytes = serde_json::to_vec(&json!({"title": "Refused"})).expect("body serializes");
    let response = ts
        .client
        .send("PATCH", &path, None, Some("application/json"), Some(&bytes))
        .await
        .expect("PATCH without a token completes");
    assert_eq!(response.status, 401, "body: {}", response.text());
    let response = ts
        .client
        .send(
            "PATCH",
            &path,
            Some(&other_source.token),
            Some("application/json"),
            Some(&bytes),
        )
        .await
        .expect("PATCH with another source's token completes");
    assert_eq!(response.status, 403, "body: {}", response.text());
    assert_eq!(
        get_item(&ts, &source, "parent-msg")
            .await
            .json::<Value>()
            .expect("item JSON"),
        before
    );

    // A present value a delivery would refuse answers 422.
    for refused in [
        json!({"format": "application/pdf"}),
        json!({"format": ""}),
        json!({"privacy": "secret"}),
        json!({"version": "  "}),
        json!({"tags": "not-a-list"}),
        json!({"fields": "not-an-object"}),
        json!({"text": 42}),
    ] {
        let response = patch_item(&ts, &source, "parent-msg", &refused).await;
        assert_eq!(
            response.status,
            422,
            "patch {refused} must be refused: {}",
            response.text()
        );
    }
    assert_eq!(
        get_item(&ts, &source, "parent-msg")
            .await
            .json::<Value>()
            .expect("item JSON"),
        before
    );

    // An attachment's parent must be held by the source.
    let response = patch_item(&ts, &source, "att-1", &json!({"parent": "does-not-exist"})).await;
    assert_eq!(response.status, 422, "body: {}", response.text());
    assert_eq!(
        get_item(&ts, &source, "att-1")
            .await
            .json::<Value>()
            .expect("attachment JSON"),
        attachment_before
    );

    // A patch cannot turn an attachment item into an orphan.
    for stripping in [json!({"role": null}), json!({"parent": null})] {
        let response = patch_item(&ts, &source, "att-1", &stripping).await;
        assert_eq!(
            response.status,
            422,
            "patch {stripping} must be refused: {}",
            response.text()
        );
        assert_eq!(
            get_item(&ts, &source, "att-1")
                .await
                .json::<Value>()
                .expect("attachment JSON"),
            attachment_before
        );
    }
}

// TC-18, TC-119: a patch of `fields.flags` or `version` alone changes the
// stored metadata, merges custom fields one level, and leaves the text and the
// search passages in place; omitted attributes survive, the patch is
// searchable when it returns, and the next read and search hit show the new
// values.
#[tokio::test]
async fn tc_18_tc_119_patch_flags_and_version_leave_text_and_chunks() {
    let ts = TestPond::start().await;
    let source = approve_source(&ts, "INBOX", "mail").await;

    let delivered = json!({
        "version": "INBOX/1",
        "format": "text/plain",
        "text": "The flagshipword appears in the message body.",
        "title": "Quarterly report",
        "author": "Alice",
        "date": "2026-03-14T09:26:53Z",
        "container": "INBOX",
        "tags": ["work"],
        "privacy": "sensitive",
        "locator": "imap://INBOX/1",
        "fields": {
            "recipients": ["bob@example.org"],
            "thread": "t-1",
            "flags": ["\\Seen", "\\Flagged"]
        }
    });
    assert_eq!(
        put_item(&ts, &source, "msg-1", &delivered).await.status,
        201
    );

    // Flags and version in one patch: only those change.
    let response = patch_item(
        &ts,
        &source,
        "msg-1",
        &json!({"version": "INBOX/2", "fields": {"flags": []}}),
    )
    .await;
    assert_eq!(response.status, 200, "body: {}", response.text());

    let item: Value = get_item(&ts, &source, "msg-1")
        .await
        .json()
        .expect("item JSON");
    assert_eq!(item["id"], "msg-1");
    assert_eq!(item["version"], "INBOX/2");
    assert_eq!(item["text"], delivered["text"]);
    assert_eq!(item["title"], "Quarterly report");
    assert_eq!(item["author"], "Alice");
    assert_eq!(item["date"], "2026-03-14T09:26:53Z");
    assert_eq!(item["container"], "INBOX");
    assert_eq!(item["tags"], json!(["work"]));
    assert_eq!(item["privacy"], "sensitive");
    assert_eq!(item["locator"], "imap://INBOX/1");
    assert_eq!(
        item["fields"],
        json!({
            "recipients": ["bob@example.org"],
            "thread": "t-1",
            "flags": []
        }),
        "fields merge one level and leave the other custom fields"
    );

    // The text and its passage are still searchable as stored.
    let found = search(&ts, &json!({"query": "flagshipword", "limit": 10})).await;
    assert_eq!(found.status, 200);
    let found: Value = found.json().expect("search JSON");
    let hits = found["hits"].as_array().unwrap();
    assert_eq!(hits.len(), 1, "flag and version patches keep the chunks");
    assert_eq!(hits[0]["id"], "msg-1");
    assert_eq!(hits[0]["version"], "INBOX/2");
    assert_eq!(
        hits[0]["fields"],
        json!({
            "recipients": ["bob@example.org"],
            "thread": "t-1",
            "flags": []
        }),
        "the search hit carries the patched custom fields"
    );
    assert!(
        hits[0]["passages"]
            .as_array()
            .unwrap()
            .iter()
            .any(|passage| {
                passage["text"]
                    .as_str()
                    .unwrap()
                    .contains("flagshipword appears in the message body")
            }),
        "the stored passage survives a metadata patch: {found}"
    );
}

// TC-17, TC-92: QA replacement regression. Replacing an item drops the old
// chunk and vector rows, and a POST /v1/search for a token that existed only
// in the replaced text returns no hit; the new version and new-only token are
// searchable.
#[tokio::test]
async fn tc_17_tc_92_replacement_drops_old_only_token_from_search() {
    let ts = TestPond::start().await;
    let source = approve_source(&ts, "INBOX", "mail").await;

    let v1 = json!({
        "version": "v1",
        "format": "text/plain",
        "title": "Old title",
        "author": "Alice",
        "text": "xylophonequartz only in the first version"
    });
    assert_eq!(put_item(&ts, &source, "msg-1", &v1).await.status, 201);

    let db_path = ts.data_dir.join("hausteich.sqlite3");
    let old_chunk_id: i64 = {
        let conn = rusqlite::Connection::open(&db_path).expect("open database");
        conn.query_row(
            "SELECT chunk_id FROM hausteich_chunk_rows LIMIT 1",
            [],
            |row| row.get(0),
        )
        .expect("v1 chunk id")
    };

    let v2 = json!({
        "version": "v2",
        "format": "text/plain",
        "title": "New title",
        "author": "Bob",
        "text": "newword only in the second version"
    });
    let replaced = put_item(&ts, &source, "msg-1", &v2).await;
    assert_eq!(replaced.status, 200, "body: {}", replaced.text());

    {
        let conn = rusqlite::Connection::open(&db_path).expect("open database");
        let chunk_rows: i64 = conn
            .query_row("SELECT COUNT(*) FROM hausteich_chunk_rows", [], |row| {
                row.get(0)
            })
            .expect("chunk row count");
        let vector_rows: i64 = conn
            .query_row("SELECT COUNT(*) FROM hausteich_vec_rowids", [], |row| {
                row.get(0)
            })
            .expect("vector row count");
        let old_chunk_rows: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM hausteich_chunk_rows WHERE chunk_id = ?1",
                [old_chunk_id],
                |row| row.get(0),
            )
            .expect("old chunk row count");
        let old_vector_rows: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM hausteich_vec_rowids WHERE rowid = ?1",
                [old_chunk_id],
                |row| row.get(0),
            )
            .expect("old vector row count");
        assert_eq!(chunk_rows, 1, "only the replacement chunk remains");
        assert_eq!(vector_rows, 1, "only the replacement vector remains");
        assert_eq!(old_chunk_rows, 0, "old chunk id is gone");
        assert_eq!(old_vector_rows, 0, "old vector row is gone");
    }

    let stale = search(&ts, &json!({"query": "xylophonequartz", "limit": 10})).await;
    assert_eq!(stale.status, 200);
    let stale: Value = stale.json().expect("search JSON");
    assert!(
        stale["hits"].as_array().unwrap().is_empty(),
        "replaced-only token must return no hit: {stale}"
    );

    let fresh = search(&ts, &json!({"query": "newword", "limit": 10})).await;
    assert_eq!(fresh.status, 200);
    let fresh: Value = fresh.json().expect("search JSON");
    let hits = fresh["hits"].as_array().unwrap();
    assert_eq!(hits.len(), 1);
    assert_eq!(hits[0]["id"], "msg-1");
    assert_eq!(hits[0]["version"], "v2");
    assert_eq!(hits[0]["title"], "New title");
    assert_eq!(hits[0]["author"], "Bob");
    assert!(hits[0]["passages"]
        .as_array()
        .unwrap()
        .iter()
        .any(|passage| passage["text"]
            .as_str()
            .unwrap()
            .contains("newword only in the second version")));
}

// TC-92: re-delivering one external id under a new version replaces what a
// search finds: the new text and title are returned, the old text is gone. The
// first-cut suite only checks this through a folder move; this is the intake
// path on its own.
#[tokio::test]
async fn tc_92_a_new_version_replaces_the_searchable_text_and_title() {
    let ts = TestPond::start().await;
    let source = approve_source(&ts, "INBOX", "mail").await;

    let first = json!({
        "version": "INBOX/1",
        "format": "text/plain",
        "title": "Old dispatch title",
        "text": "The clockworklark dispatch says the first thing."
    });
    assert_eq!(put_item(&ts, &source, "msg-92", &first).await.status, 201);
    let old_hit = search(&ts, &json!({"query": "clockworklark", "limit": 10})).await;
    assert_eq!(old_hit.status, 200);
    let old_hit: Value = old_hit.json().expect("search JSON");
    assert_eq!(
        old_hit["hits"].as_array().unwrap().len(),
        1,
        "the delivered text is searchable: {old_hit}"
    );

    let second = json!({
        "version": "Archive/1",
        "format": "text/plain",
        "title": "New dispatch title",
        "text": "The sunbeamferry dispatch says the second thing."
    });
    let replaced = put_item(&ts, &source, "msg-92", &second).await;
    assert_eq!(replaced.status, 200, "body: {}", replaced.text());

    let fresh = search(&ts, &json!({"query": "sunbeamferry", "limit": 10})).await;
    assert_eq!(fresh.status, 200);
    let fresh: Value = fresh.json().expect("search JSON");
    let hits = fresh["hits"].as_array().unwrap();
    assert_eq!(hits.len(), 1, "the new text is one hit: {fresh}");
    assert_eq!(hits[0]["id"], "msg-92");
    assert_eq!(hits[0]["version"], "Archive/1");
    assert_eq!(hits[0]["title"], "New dispatch title");
    let passages: Vec<&str> = hits[0]["passages"]
        .as_array()
        .unwrap()
        .iter()
        .map(|passage| passage["text"].as_str().expect("passage text"))
        .collect();
    assert!(
        passages
            .iter()
            .any(|passage| passage.contains("sunbeamferry")),
        "the hit carries the new text: {passages:?}"
    );
    assert!(
        !passages
            .iter()
            .any(|passage| passage.contains("clockworklark")),
        "the old text is gone from the hit: {passages:?}"
    );

    let stale = search(&ts, &json!({"query": "clockworklark", "limit": 10})).await;
    assert_eq!(stale.status, 200);
    let stale: Value = stale.json().expect("search JSON");
    assert!(
        stale["hits"].as_array().unwrap().is_empty(),
        "the old text is no longer found: {stale}"
    );

    let stored: Value = get_item(&ts, &source, "msg-92")
        .await
        .json()
        .expect("item JSON");
    assert_eq!(stored["text"], second["text"]);
    assert_eq!(stored["title"], second["title"]);
}

// TC-12, TC-14, TC-17, TC-90, TC-92: a new version replaces text, all common
// and custom fields (including role, parent and locator), chunks and search
// metadata with the same stable document id; failed replacements leave the old
// item intact.
#[tokio::test]
async fn tc_12_tc_14_tc_17_tc_90_tc_92_replacement_replaces_all_fields_and_chunks() {
    let ts = TestPond::start().await;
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
        "content_hash": "5b1f0e2d3c4a59687a6b5c4d3e2f1a0b9c8d7e6f5a4b3c2d1e0f9a8b7c6d5e4f",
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
        "content_hash",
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
            .query_row("SELECT COUNT(*) FROM hausteich_documents", [], |row| {
                row.get(0)
            })
            .expect("search document count");
        let old_chunk_count = conn
            .query_row(
                "SELECT COUNT(*) FROM hausteich_chunk_rows WHERE doc_id = ?1 AND text LIKE '%oldmoveword%'",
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
    for hit in old_hits["hits"].as_array().unwrap() {
        for passage in hit["passages"].as_array().unwrap() {
            let text = passage["text"].as_str().unwrap();
            assert!(
                !text.contains("oldmoveword"),
                "replaced old text must no longer be indexed: {text:?}"
            );
        }
    }

    let new_hits = search(&ts, &json!({"query": "newmoveword", "limit": 10})).await;
    let new_hits: Value = new_hits.json().expect("search JSON");
    let hits = new_hits["hits"].as_array().unwrap();
    let hit = hits
        .iter()
        .find(|hit| hit["id"] == "move-1")
        .expect("replaced item is searchable");
    assert!(hit["passages"]
        .as_array()
        .unwrap()
        .iter()
        .any(|passage| passage["text"].as_str().unwrap().contains("newmoveword")));
    assert_eq!(hit["version"], "v2");
    assert_eq!(hit["parent"], "parent-new");
    assert_eq!(hit["locator"], "imap://Archive/msg-9");
    assert_eq!(hit["tags"], json!(["seen", "archived"]));
    assert_eq!(hit["privacy"], "sensitive");
    assert_eq!(hit["fields"], v2["fields"]);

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
    assert!(still_new["hits"]
        .as_array()
        .unwrap()
        .iter()
        .any(|hit| hit["id"] == "move-1"
            && hit["passages"]
                .as_array()
                .unwrap()
                .iter()
                .any(|passage| passage["text"].as_str().unwrap().contains("newmoveword"))));
    let never_stored = search(&ts, &json!({"query": "should not replace", "limit": 10})).await;
    let never_stored: Value = never_stored.json().expect("search JSON");
    for hit in never_stored["hits"].as_array().unwrap() {
        for passage in hit["passages"].as_array().unwrap() {
            let text = passage["text"].as_str().unwrap();
            assert!(
                !text.contains("should not replace"),
                "failed replacement text must not be indexed: {text:?}"
            );
        }
    }
}

// TC-14, TC-23, TC-90: deleting an item removes it and its chunks, is
// source-scoped and token-authenticated, answers 204 for an unknown id, and
// removes items that name it as parent (descendants too).
#[tokio::test]
async fn tc_14_tc_23_tc_90_delete_item_descendants_and_unknown_id() {
    let ts = TestPond::start().await;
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
        for hit in result["hits"].as_array().unwrap() {
            for passage in hit["passages"].as_array().unwrap() {
                let text = passage["text"].as_str().unwrap();
                assert!(
                    !text.contains(query),
                    "deleted text {query} is no longer searchable: {text:?}"
                );
            }
        }
    }
    let still_there = search(&ts, &json!({"query": "uniqueunrelatedword", "limit": 10})).await;
    let still_there: Value = still_there.json().expect("search JSON");
    assert!(still_there["hits"]
        .as_array()
        .unwrap()
        .iter()
        .any(|hit| hit["id"] == "msg-2"
            && hit["passages"]
                .as_array()
                .unwrap()
                .iter()
                .any(|passage| passage["text"]
                    .as_str()
                    .unwrap()
                    .contains("uniqueunrelatedword"))));
    let other_source_hit = search(&ts, &json!({"query": "uniqueotherword", "limit": 10})).await;
    let other_source_hit: Value = other_source_hit.json().expect("search JSON");
    assert!(other_source_hit["hits"]
        .as_array()
        .unwrap()
        .iter()
        .any(|hit| hit["id"] == "msg-1"
            && hit["source"] == other_source.id
            && hit["passages"]
                .as_array()
                .unwrap()
                .iter()
                .any(|passage| passage["text"]
                    .as_str()
                    .unwrap()
                    .contains("uniqueotherword"))));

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
                (SELECT COUNT(*) FROM hausteich_documents WHERE source = ?1),
                (SELECT COUNT(*) FROM hausteich_chunk_rows c
                 JOIN hausteich_documents d ON d.doc_id = c.doc_id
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
    let ts = TestPond::start().await;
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
                (SELECT COUNT(*) FROM hausteich_documents WHERE source = ?1),
                (SELECT COUNT(*) FROM hausteich_chunk_rows c
                 JOIN hausteich_documents d ON d.doc_id = c.doc_id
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
                (SELECT COUNT(*) FROM hausteich_documents WHERE source = ?1),
                (SELECT COUNT(*) FROM hausteich_chunk_rows c
                 JOIN hausteich_documents d ON d.doc_id = c.doc_id
                 WHERE d.source = ?1)",
            [&source.id],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .expect("search row counts after delete");
    assert_eq!(documents, 0);
    assert_eq!(chunks, 0);
}

// TC-24: the item list returns one source's items in id order with an exclusive
// after cursor and a limit, page by page. Each entry carries the stored
// attributes except `text` and `format`, and an attribute the item does not
// have is absent. Reading one item still returns the text and the format, and
// a search hit is unchanged.
#[tokio::test]
async fn tc_24_item_list_pages_metadata_without_text() {
    let ts = TestPond::start().await;
    let source = approve_source(&ts, "INBOX", "mail").await;
    let other_source = approve_source(&ts, "Archive", "document").await;

    let message = json!({
        "version": "va1",
        "format": "text/markdown",
        "text": "metadatabodyword body of a",
        "title": "Subject A",
        "author": "Alice <alice@example.test>",
        "date": "2026-01-02T03:04:05Z",
        "container": "INBOX",
        "tags": ["inbox", "unread"],
        "privacy": "sensitive",
        "locator": "INBOX:42",
        "fields": {
            "flags": ["\\Seen"],
            "recipients": ["bob@example.test"]
        }
    });
    assert_eq!(put_item(&ts, &source, "a", &message).await.status, 201);
    let plain = json!({
        "version": "vb1",
        "format": "text/plain",
        "text": "plainbodyword body of b"
    });
    assert_eq!(put_item(&ts, &source, "b", &plain).await.status, 201);
    let attachment = json!({
        "version": "vc1",
        "format": "text/plain",
        "text": "attachmentbodyword body of c",
        "title": "report.pdf",
        "author": "Alice <alice@example.test>",
        "date": "2026-01-02T03:04:05Z",
        "container": "INBOX",
        "tags": ["inbox"],
        "role": "attachment",
        "parent": "a",
        "locator": "INBOX:42:1",
        "fields": {"media_type": "application/pdf"}
    });
    let created = put_item(&ts, &source, "c", &attachment).await;
    assert_eq!(created.status, 201, "attachment body: {}", created.text());
    let other = json!({
        "version": "vd1",
        "format": "text/plain",
        "text": "otherbodyword body of d"
    });
    assert_eq!(put_item(&ts, &source, "d", &other).await.status, 201);
    let foreign = json!({
        "version": "vx",
        "format": "text/plain",
        "text": "other source body"
    });
    assert_eq!(
        put_item(&ts, &other_source, "x", &foreign).await.status,
        201
    );
    // A later version of an existing id shows the current version in the list.
    let updated = json!({
        "version": "vb2",
        "format": "text/plain",
        "text": "plainbodyword body of b updated"
    });
    assert_eq!(put_item(&ts, &source, "b", &updated).await.status, 200);

    let all = list_items(&ts, &source.id, "").await;
    assert_eq!(
        list_ids_and_versions(&all),
        pairs(&[("a", "va1"), ("b", "vb2"), ("c", "vc1"), ("d", "vd1")])
    );

    // The message entry carries every stored attribute except `text` and
    // `format`; an attribute the item does not have is absent.
    let entries = list_entries(&all);
    assert_eq!(
        entries[0],
        json!({
            "id": "a",
            "version": "va1",
            "title": "Subject A",
            "author": "Alice <alice@example.test>",
            "date": "2026-01-02T03:04:05Z",
            "container": "INBOX",
            "tags": ["inbox", "unread"],
            "privacy": "sensitive",
            "locator": "INBOX:42",
            "fields": {
                "flags": ["\\Seen"],
                "recipients": ["bob@example.test"]
            }
        })
    );
    // An item with no optional attributes carries only the attributes it has.
    assert_eq!(
        entries[1],
        json!({
            "id": "b",
            "version": "vb2",
            "tags": [],
            "privacy": "default",
            "fields": {}
        })
    );
    // A child item carries `role` and `parent`.
    assert_eq!(
        entries[2],
        json!({
            "id": "c",
            "version": "vc1",
            "title": "report.pdf",
            "author": "Alice <alice@example.test>",
            "date": "2026-01-02T03:04:05Z",
            "container": "INBOX",
            "tags": ["inbox"],
            "privacy": "default",
            "role": "attachment",
            "parent": "a",
            "locator": "INBOX:42:1",
            "fields": {"media_type": "application/pdf"}
        })
    );

    // No entry carries the text or the format, and no entry carries chunks.
    for entry in &entries {
        for absent in ["text", "format", "chunks"] {
            assert!(
                entry.get(absent).is_none(),
                "list entry must not carry {absent}: {entry}"
            );
        }
    }

    // Reading one item still returns its text and its format.
    let read = get_item(&ts, &source, "a").await;
    assert_eq!(read.status, 200, "body: {}", read.text());
    let read: Value = read.json().expect("item read JSON");
    assert_eq!(read["id"], "a");
    assert_eq!(read["format"], "text/markdown");
    assert_eq!(read["text"], "metadatabodyword body of a");

    // A search hit is not a list entry: it still carries the format and a
    // passage as its text.
    let hits: Value = search(&ts, &json!({"query": "metadatabodyword", "limit": 10}))
        .await
        .json()
        .expect("search JSON");
    let hit = hits["hits"]
        .as_array()
        .expect("hits array")
        .iter()
        .find(|hit| hit["id"] == "a")
        .unwrap_or_else(|| panic!("no hit for item a: {hits}"));
    assert_eq!(hit["format"], "text/markdown");
    assert!(
        hit["text"]
            .as_str()
            .unwrap_or_default()
            .contains("metadatabodyword"),
        "search hit keeps its passage: {hit}"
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

    // A read with no token is allowed (REQ-67, REQ-86); a token that is sent
    // must be this source's, and another source's items are not listed.
    let other_list = list_items(&ts, &other_source.id, "").await;
    assert_eq!(list_ids_and_versions(&other_list), pairs(&[("x", "vx")]));
    assert_eq!(
        list_entries(&other_list),
        vec![json!({
            "id": "x",
            "version": "vx",
            "tags": [],
            "privacy": "default",
            "fields": {}
        })]
    );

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

// TC-24: a token sent with the item list must be the listed source's own. No
// token is allowed, as every read is on the home network (REQ-67); a token
// Hausteich does not know is `401`, and a valid token of another source is
// `403`, the same answers the neighbouring source routes give. The source's own
// token lists its items.
#[tokio::test]
async fn tc_24_item_list_verifies_a_presented_token() {
    let ts = TestPond::start().await;
    let source = approve_source(&ts, "INBOX", "mail").await;
    let other_source = approve_source(&ts, "Archive", "document").await;
    let body = json!({
        "version": "v1",
        "format": "text/plain",
        "text": "tokenlistword body"
    });
    assert_eq!(put_item(&ts, &source, "msg-1", &body).await.status, 201);

    let path = format!("/v1/sources/{}/items", source.id);

    let anonymous = ts.client.get(&path).await.expect("list without a token");
    assert_eq!(anonymous.status, 200, "body: {}", anonymous.text());

    let own = ts
        .client
        .get_with_token(&path, Some(&source.token))
        .await
        .expect("list with the source's token");
    assert_eq!(own.status, 200, "body: {}", own.text());
    let listed: Value = own.json().expect("item list JSON");
    assert_eq!(listed["items"].as_array().expect("items array").len(), 1);

    let unknown = ts
        .client
        .get_with_token(&path, Some("synthetic-token-never-issued"))
        .await
        .expect("list with an unknown token");
    assert_eq!(
        unknown.status,
        401,
        "an unknown token is refused: {}",
        unknown.text()
    );

    let foreign = ts
        .client
        .get_with_token(&path, Some(&other_source.token))
        .await
        .expect("list with another source's token");
    assert_eq!(
        foreign.status,
        403,
        "another source's token is refused: {}",
        foreign.text()
    );
    for refused in [&unknown, &foreign] {
        let text = refused.text();
        assert!(
            !text.contains(&source.token) && !text.contains(&other_source.token),
            "a refusal echoes no token: {text}"
        );
    }
}

// TC-13, TC-14, TC-16, TC-19: required fields, accepted formats, attachment
// parents and privacy labels are validated; parent is stored on the child and
// no children field is stored or returned.
#[tokio::test]
async fn tc_13_tc_14_tc_16_tc_19_intake_validation_parent_and_privacy() {
    let ts = TestPond::start().await;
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
    let ts = TestPond::start().await;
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

// TC-120, TC-119, TC-24: `content_hash` is a common attribute. An item delivered
// with it returns it on the read, the item list and a search hit. A PUT with the
// same version does nothing, so an item stored without a hash receives it by
// patch, and that patch leaves the stored text, the version and the chunks as
// they are. It is not a custom field, and the locator and the custom fields are
// stored without being interpreted.
#[tokio::test]
async fn tc_120_content_hash_is_returned_listed_patched_and_leaves_chunks_alone() {
    let ts = TestPond::start().await;
    let source = approve_source(&ts, "INBOX", "mail").await;
    let hash = "2cf24dba5fb0a30e26e83b2ac5b9e29e1b161e5c1fa7425e73043362938b9824";

    // Delivered with its hash: the read, the list and a hit carry it.
    let with_hash = json!({
        "version": "INBOX/1",
        "format": "text/plain",
        "text": "The hashword sits in the delivered body.",
        "title": "With a hash",
        "content_hash": hash,
        "locator": "//not/a/url/and/not/a/path",
        "fields": {"flags": ["\\Seen"], "custom": {"nested": [1, 2]}}
    });
    assert_eq!(
        put_item(&ts, &source, "msg-1", &with_hash).await.status,
        201
    );
    let item: Value = get_item(&ts, &source, "msg-1")
        .await
        .json()
        .expect("item JSON");
    assert_eq!(item["content_hash"], hash, "the read returns the hash");
    assert_eq!(
        item["locator"], "//not/a/url/and/not/a/path",
        "the locator is stored as given"
    );
    assert_eq!(
        item["fields"],
        json!({"flags": ["\\Seen"], "custom": {"nested": [1, 2]}}),
        "the hash is a common attribute, not a custom field, and the custom fields stay as given"
    );
    let listed = list_entries(&list_items(&ts, &source.id, "").await);
    assert_eq!(listed.len(), 1);
    assert_eq!(listed[0]["content_hash"], hash, "the item list carries it");
    assert!(listed[0].get("text").is_none());
    assert!(listed[0].get("format").is_none());
    let found: Value = search(&ts, &json!({"query": "hashword", "limit": 10}))
        .await
        .json()
        .expect("search JSON");
    let hits = found["hits"].as_array().expect("hits");
    assert_eq!(hits.len(), 1);
    assert_eq!(hits[0]["content_hash"], hash, "a search hit carries it");

    // An item stored without a hash: a same-version PUT does nothing, so the
    // hash cannot arrive that way, and a `null` hash is refused like any other
    // null attribute.
    let earlier = json!({
        "version": "INBOX/2",
        "format": "text/plain",
        "text": "The patchword sits in the earlier body.",
        "title": "Without a hash",
        "fields": {"flags": []}
    });
    assert_eq!(put_item(&ts, &source, "msg-2", &earlier).await.status, 201);
    let read: Value = get_item(&ts, &source, "msg-2")
        .await
        .json()
        .expect("item JSON");
    assert!(
        read.get("content_hash").is_none(),
        "an item delivered without a hash carries none: {read}"
    );
    let mut same_version = earlier.clone();
    same_version["content_hash"] = json!(hash);
    assert_eq!(
        put_item(&ts, &source, "msg-2", &same_version).await.status,
        200,
        "the same version is accepted and ignored"
    );
    let read: Value = get_item(&ts, &source, "msg-2")
        .await
        .json()
        .expect("item JSON");
    assert!(
        read.get("content_hash").is_none(),
        "a PUT with the same version stores no hash: {read}"
    );
    let refused = patch_item(&ts, &source, "msg-2", &json!({"content_hash": null})).await;
    assert_eq!(refused.status, 422, "body: {}", refused.text());

    // The hash arrives by patch, alone, and changes nothing else.
    let patched = patch_item(&ts, &source, "msg-2", &json!({"content_hash": hash})).await;
    assert_eq!(patched.status, 200, "body: {}", patched.text());
    let after: Value = get_item(&ts, &source, "msg-2")
        .await
        .json()
        .expect("item JSON");
    assert_eq!(after["content_hash"], hash);
    assert_eq!(after["version"], "INBOX/2", "the patch keeps the version");
    assert_eq!(after["text"], earlier["text"], "the patch keeps the text");
    assert_eq!(after["title"], earlier["title"]);
    assert_eq!(
        after["fields"],
        json!({"flags": []}),
        "the hash is not a custom field and the patch keeps the custom fields"
    );

    // The stored chunk is untouched: the passage is still found, and the hit
    // now carries the hash.
    let found: Value = search(&ts, &json!({"query": "patchword", "limit": 10}))
        .await
        .json()
        .expect("search JSON");
    let hits = found["hits"].as_array().expect("hits");
    assert_eq!(hits.len(), 1, "a hash patch rebuilds no chunks: {found}");
    assert_eq!(hits[0]["id"], "msg-2");
    assert_eq!(hits[0]["content_hash"], hash);
    assert!(
        hits[0]["passages"]
            .as_array()
            .expect("passages")
            .iter()
            .any(|passage| passage["text"]
                .as_str()
                .unwrap_or_default()
                .contains("patchword sits in the earlier body")),
        "the stored passage survives the hash patch: {found}"
    );

    // The list carries the patched hash and leaves the absent one out.
    let listed = list_entries(&list_items(&ts, &source.id, "").await);
    assert_eq!(listed.len(), 2);
    assert_eq!(listed[0]["content_hash"], hash);
    assert_eq!(listed[1]["content_hash"], hash);
}

/// One `GET` with an optional bearer token (TC-67).
async fn read_with_token(ts: &TestPond, path: &str, token: Option<&str>) -> ClientResponse {
    ts.client
        .get_with_token(path, token)
        .await
        .unwrap_or_else(|err| panic!("GET {path} with a token fails to complete: {err}"))
}

/// Answers to one read that carries no token, the source's own token, a token
/// Hausteich never issued and another source's token (TC-67).
async fn assert_read_token_answers(
    anonymous: ClientResponse,
    own: ClientResponse,
    unknown: ClientResponse,
    foreign: ClientResponse,
    secrets: &[&str],
    read: &str,
) {
    assert_eq!(
        anonymous.status,
        200,
        "{read} with no token is open on the home network: {}",
        anonymous.text()
    );
    assert_eq!(
        own.status,
        200,
        "{read} with the source's own token: {}",
        own.text()
    );
    assert_eq!(
        unknown.status,
        401,
        "{read} with an unknown token is refused: {}",
        unknown.text()
    );
    assert_eq!(
        foreign.status,
        403,
        "{read} with another source's token is refused: {}",
        foreign.text()
    );
    for refused in [&unknown, &foreign] {
        let text = refused.text();
        for secret in secrets {
            assert!(
                !text.contains(secret),
                "{read} refusal echoes no token: {text}"
            );
        }
    }
}

// TC-67: get item is open without a token, and a token it carries must be the
// read source's own: an unknown token is `401`, another source's token `403`,
// the same answers the item list gives (REQ-67).
#[tokio::test]
async fn tc_67_get_item_verifies_a_presented_token() {
    let ts = TestPond::start().await;
    let source = approve_source(&ts, "INBOX", "mail").await;
    let other_source = approve_source(&ts, "Archive", "document").await;
    let body = json!({
        "version": "v1",
        "format": "text/plain",
        "text": "tokenreadword body"
    });
    assert_eq!(put_item(&ts, &source, "msg-1", &body).await.status, 201);

    let path = format!("/v1/sources/{}/items/msg-1", source.id);
    let anonymous = read_with_token(&ts, &path, None).await;
    let own = read_with_token(&ts, &path, Some(&source.token)).await;
    let unknown = read_with_token(&ts, &path, Some("synthetic-token-never-issued")).await;
    let foreign = read_with_token(&ts, &path, Some(&other_source.token)).await;
    assert_read_token_answers(
        anonymous,
        own,
        unknown,
        foreign,
        &[&source.token, &other_source.token],
        "get item",
    )
    .await;
}

// TC-67: the copies read is open without a token, and a token it carries must
// be the read source's own: an unknown token is `401`, another source's token
// `403`. The copies themselves may belong to other sources (REQ-122); the
// token is checked against the source in the path, as on the item list.
#[tokio::test]
async fn tc_67_copies_read_verifies_a_presented_token() {
    let ts = TestPond::start().await;
    let source = approve_source(&ts, "INBOX", "mail").await;
    let other_source = approve_source(&ts, "Archive", "document").await;
    let body = json!({
        "version": "v1",
        "format": "text/plain",
        "text": "tokencopiesword body",
        "content_hash": "sha256:tc67copiessecret"
    });
    assert_eq!(put_item(&ts, &source, "msg-1", &body).await.status, 201);

    let path = format!("/v1/sources/{}/items/msg-1/copies", source.id);
    let anonymous = read_with_token(&ts, &path, None).await;
    let own = read_with_token(&ts, &path, Some(&source.token)).await;
    let unknown = read_with_token(&ts, &path, Some("synthetic-token-never-issued")).await;
    let foreign = read_with_token(&ts, &path, Some(&other_source.token)).await;
    assert_read_token_answers(
        anonymous,
        own,
        unknown,
        foreign,
        &[&source.token, &other_source.token],
        "the copies read",
    )
    .await;
}

// TC-67: get original is open without a token, and a token it carries must be
// the read source's own: an unknown token is `401`, another source's token
// `403`. The token is refused before the Rinnsal is asked, so an offline pond
// answers `401`/`403` here and not its usual `503`.
#[tokio::test]
async fn tc_67_get_original_verifies_a_presented_token() {
    let ts = TestPond::start().await;
    let source = approve_source(&ts, "INBOX", "mail").await;
    let other_source = approve_source(&ts, "Archive", "document").await;
    let body = json!({
        "version": "v1",
        "format": "text/plain",
        "text": "tokenoriginalword body",
        "locator": "imap:message-id:tc67@example.test"
    });
    assert_eq!(put_item(&ts, &source, "msg-1", &body).await.status, 201);

    let path = format!("/v1/sources/{}/items/msg-1/original", source.id);
    let anonymous = read_with_token(&ts, &path, None).await;
    let own = read_with_token(&ts, &path, Some(&source.token)).await;
    let unknown = read_with_token(&ts, &path, Some("synthetic-token-never-issued")).await;
    let foreign = read_with_token(&ts, &path, Some(&other_source.token)).await;
    // No Rinnsal is online in this test, so the two accepted reads answer
    // `503` with `Retry-After` instead of the original; the point is that a
    // token is not what stands between the caller and that answer.
    for accepted in [&anonymous, &own] {
        assert_eq!(
            accepted.status,
            503,
            "an accepted read reaches the Rinnsal path (offline here): {}",
            accepted.text()
        );
        assert_eq!(accepted.retry_after, Some(30));
    }
    assert_eq!(
        unknown.status,
        401,
        "get original with an unknown token is refused: {}",
        unknown.text()
    );
    assert_eq!(
        foreign.status,
        403,
        "get original with another source's token is refused: {}",
        foreign.text()
    );
    for refused in [&unknown, &foreign] {
        let text = refused.text();
        assert!(
            !text.contains(&source.token) && !text.contains(&other_source.token),
            "a refusal echoes no token: {text}"
        );
    }
}

/// One search answer with an optional bearer token (TC-67).
async fn search_with_token(ts: &TestPond, token: Option<&str>, body: &Value) -> ClientResponse {
    let bytes = serde_json::to_vec(body).expect("JSON body serializes");
    ts.client
        .send(
            "POST",
            "/v1/search",
            token,
            Some("application/json"),
            Some(&bytes),
        )
        .await
        .expect("search request completes")
}

fn hit_sources(response: &ClientResponse) -> Vec<String> {
    assert_eq!(response.status, 200, "body: {}", response.text());
    let body: Value = response.json().expect("search JSON");
    body["hits"]
        .as_array()
        .expect("hits array")
        .iter()
        .map(|hit| hit["source"].as_str().expect("hit source").to_string())
        .collect()
}

// TC-67: search has no source in its path, so a token it carries is attributed
// through `filters.sources`: the token is looked up to the source that owns
// it. One Hausteich does not know is `401` whatever the filter says; another
// source's token is `403` against a filter of one source, `403` against a
// wider filter that does not name its owner, and the open answer against a
// wider filter that does. A token with no `filters.sources` is `403`: it names
// no source it reads. The cited sources are ordered so "the first one" is
// never the rule.
#[tokio::test]
async fn tc_67_search_verifies_a_presented_token() {
    let ts = TestPond::start().await;
    let source = approve_source(&ts, "INBOX", "mail").await;
    let other_source = approve_source(&ts, "Archive", "document").await;
    let third_source = approve_source(&ts, "Scans", "document").await;
    for (owner, id) in [
        (&source, "m1"),
        (&other_source, "d1"),
        (&third_source, "s1"),
    ] {
        let body = json!({
            "version": "v1",
            "format": "text/plain",
            "text": "tokensearchword body"
        });
        assert_eq!(put_item(&ts, owner, id, &body).await.status, 201);
    }
    let secrets = [
        source.token.as_str(),
        other_source.token.as_str(),
        third_source.token.as_str(),
    ];

    // No token: open, and the unfiltered search sees every source.
    let anonymous = search_with_token(&ts, None, &json!({"query": "tokensearchword"})).await;
    let mut seen = hit_sources(&anonymous);
    seen.sort();
    let mut expected = vec![
        source.id.clone(),
        other_source.id.clone(),
        third_source.id.clone(),
    ];
    expected.sort();
    assert_eq!(seen, expected);

    // The source's own token with its own source in the filter.
    let one_source = json!({
        "query": "tokensearchword",
        "filters": {"sources": [source.id]}
    });
    let own = search_with_token(&ts, Some(&source.token), &one_source).await;
    assert_eq!(hit_sources(&own), vec![source.id.clone()]);

    // A token Hausteich does not know is refused, with and without a filter.
    let unknown = search_with_token(
        &ts,
        Some("synthetic-token-never-issued"),
        &json!({"query": "tokensearchword"}),
    )
    .await;
    assert_eq!(
        unknown.status,
        401,
        "search with an unknown token is refused: {}",
        unknown.text()
    );
    let unknown_filtered =
        search_with_token(&ts, Some("synthetic-token-never-issued"), &one_source).await;
    assert_eq!(
        unknown_filtered.status,
        401,
        "search with an unknown token and a one-source filter is refused: {}",
        unknown_filtered.text()
    );

    // Another source's token: 403 against a filter of exactly one source.
    let foreign = search_with_token(&ts, Some(&other_source.token), &one_source).await;
    assert_eq!(
        foreign.status,
        403,
        "another source's token with a one-source filter is refused: {}",
        foreign.text()
    );

    // The same token with a wider filter: the open answer, because one of the
    // requested sources owns it. Hits stay attributed by their own source.
    let wider = json!({
        "query": "tokensearchword",
        "filters": {"sources": [source.id, other_source.id]}
    });
    let wider_hits = search_with_token(&ts, Some(&other_source.token), &wider).await;
    let mut wider_seen = hit_sources(&wider_hits);
    wider_seen.sort();
    let mut wider_expected = vec![source.id.clone(), other_source.id.clone()];
    wider_expected.sort();
    assert_eq!(wider_seen, wider_expected);

    // Another source's token naming sources that do not own it: 403.
    let not_owning = json!({
        "query": "tokensearchword",
        "filters": {"sources": [source.id, third_source.id]}
    });
    let not_owning = search_with_token(&ts, Some(&other_source.token), &not_owning).await;
    assert_eq!(
        not_owning.status,
        403,
        "another source's token naming sources that do not own it is refused: {}",
        not_owning.text()
    );

    // No filter at all: a token cannot be attributed to "the source it reads",
    // so even its own source's token is refused.
    let unfiltered = search_with_token(
        &ts,
        Some(&source.token),
        &json!({"query": "tokensearchword"}),
    )
    .await;
    assert_eq!(
        unfiltered.status,
        403,
        "a token with no source filter names no source it reads: {}",
        unfiltered.text()
    );

    for refused in [
        &unknown,
        &unknown_filtered,
        &foreign,
        &not_owning,
        &unfiltered,
    ] {
        let text = refused.text();
        for secret in secrets {
            assert!(
                !text.contains(secret),
                "a search refusal echoes no token: {text}"
            );
        }
    }
}

// TC-24, TC-49: a PUT of the version the pond stores rewrites the item's
// `author`, `container`, `tags` and `locator` in place, so a source that must
// refresh them needs no DELETE first. The item is never absent: a refused PUT
// leaves it as it was, and a stored `content_hash` stays as the patch alone
// put it (REQ-17, REQ-120).
#[tokio::test]
async fn a_put_of_the_stored_version_refreshes_names_and_locator_in_place() {
    let ts = TestPond::start().await;
    let source = approve_source(&ts, "Archiv", "document").await;
    let hash = "2cf24dba5fb0a30e26e83b2ac5b9e29e1b161e5c1fa7425e73043362938b9824";

    let v1 = json!({
        "version": "2026-03-01T10:26:53Z",
        "format": "text/plain",
        "text": "The stored body stays put.",
        "title": "Jahresabrechnung",
        "author": "Stadtwerke Leipzig",
        "container": "Wohnung/Heizung",
        "tags": ["energie"],
        "locator": "http://127.0.0.1:1/api/documents/1/",
        "fields": {"document_type": "Rechnung"}
    });
    assert_eq!(put_item(&ts, &source, "1", &v1).await.status, 201);

    // The archive renames every name and the stored URL changed. The version
    // does not move, so the item is put again with the same version.
    let refreshed = json!({
        "version": "2026-03-01T10:26:53Z",
        "format": "text/plain",
        "text": "The stored body stays put.",
        "title": "Jahresabrechnung",
        "author": "Stadtwerke neu",
        "container": "Wohnung/Heizung neu",
        "tags": ["Energie neu"],
        "locator": "http://127.0.0.1:2/api/documents/1/",
        "fields": {"document_type": "Rechnung neu"}
    });
    let response = put_item(&ts, &source, "1", &refreshed).await;
    assert_eq!(response.status, 200, "body: {}", response.text());
    let after: Value = get_item(&ts, &source, "1").await.json().expect("item JSON");
    assert_eq!(after["version"], "2026-03-01T10:26:53Z");
    assert_eq!(after["author"], "Stadtwerke neu");
    assert_eq!(after["container"], "Wohnung/Heizung neu");
    assert_eq!(after["tags"], json!(["Energie neu"]));
    assert_eq!(after["locator"], "http://127.0.0.1:2/api/documents/1/");
    assert_eq!(
        after["fields"],
        json!({"document_type": "Rechnung neu"}),
        "the custom fields carry a renamed document type (REQ-49)"
    );

    // The names are refreshed and the hash is not: it stays absent, so the
    // item still receives it by patch alone.
    assert!(
        after.get("content_hash").is_none(),
        "a same-version PUT stores no hash: {after}"
    );

    // Same version with the same names is accepted and rewrites nothing. The
    // hash the patch stored stays stored.
    let patched = patch_item(&ts, &source, "1", &json!({"content_hash": hash})).await;
    assert_eq!(patched.status, 200, "body: {}", patched.text());
    let response = put_item(&ts, &source, "1", &refreshed).await;
    assert_eq!(response.status, 200, "body: {}", response.text());
    let same: Value = get_item(&ts, &source, "1").await.json().expect("item JSON");
    assert_eq!(same["author"], "Stadtwerke neu");
    assert_eq!(
        same["fields"],
        json!({"document_type": "Rechnung neu"}),
        "the document type name is current"
    );
    assert_eq!(same["content_hash"], hash, "the patched hash stays");
    assert_eq!(same["text"], "The stored body stays put.");

    // A refused PUT leaves the item present and untouched: there is no
    // delete-then-put window in which it could be gone.
    let refused = put_item(
        &ts,
        &source,
        "1",
        &json!({
            "version": "2026-03-01T10:26:53Z",
            "format": "text/plain",
            "text": "A body that is refused.",
            "title": "Jahresabrechnung",
            "author": 42,
            "locator": "http://127.0.0.1:3/api/documents/1/",
            "fields": {"document_type": "Rechnung neu"}
        }),
    )
    .await;
    assert_eq!(refused.status, 422, "body: {}", refused.text());
    let kept: Value = get_item(&ts, &source, "1").await.json().expect("item JSON");
    assert_eq!(kept["locator"], "http://127.0.0.1:2/api/documents/1/");
    assert_eq!(kept["content_hash"], hash);
    let listed = list_entries(&list_items(&ts, &source.id, "").await);
    assert_eq!(listed.len(), 1, "the item is listed throughout: {listed:?}");
}
