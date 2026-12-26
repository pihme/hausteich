mod common;

use std::time::Duration;

use common::TestServer;
use hausteich_client::{ApprovedSource, ProposedSource, RegistrationState};
use serde_json::{json, Value};

async fn register_and_approve(
    ts: &TestServer,
    rinnsal: &str,
    sources: &[(&str, &str)],
) -> (hausteich_client::RegistrationResponse, Vec<ApprovedSource>) {
    let proposed: Vec<ProposedSource> = sources
        .iter()
        .map(|(name, kind)| ProposedSource {
            name: (*name).to_string(),
            kind: (*kind).to_string(),
        })
        .collect();
    let registration = ts
        .client
        .register(rinnsal, &proposed)
        .await
        .expect("registration succeeds");
    let mut fields = vec![("action", "approve")];
    let names: Vec<String> = sources
        .iter()
        .map(|(name, _)| (*name).to_string())
        .collect();
    let kinds: Vec<String> = sources
        .iter()
        .map(|(_, kind)| (*kind).to_string())
        .collect();
    let name_fields: Vec<(String, String)> = names
        .into_iter()
        .enumerate()
        .map(|(index, name)| (format!("source_{index}_name"), name))
        .collect();
    let kind_fields: Vec<(String, String)> = kinds
        .into_iter()
        .enumerate()
        .map(|(index, kind)| (format!("source_{index}_kind"), kind))
        .collect();
    let fields: Vec<(&str, &str)> = fields
        .drain(..)
        .chain(name_fields.iter().map(|(k, v)| (k.as_str(), v.as_str())))
        .chain(kind_fields.iter().map(|(k, v)| (k.as_str(), v.as_str())))
        .collect();
    let response = ts
        .client
        .post_form(
            &format!("/admin/registrations/{}", registration.registration_id),
            &fields,
        )
        .await
        .expect("approval request completes");
    assert_eq!(response.status, 303, "body: {}", response.text());
    let approved = match ts
        .client
        .poll_registration(&registration.registration_id, &registration.secret)
        .await
        .expect("poll succeeds")
    {
        RegistrationState::Approved { sources } => sources,
        other => panic!("expected approved, got {other:?}"),
    };
    (registration, approved)
}

async fn approve(ts: &TestServer, rinnsal: &str, sources: &[(&str, &str)]) -> Vec<ApprovedSource> {
    register_and_approve(ts, rinnsal, sources).await.1
}

async fn put_item(
    ts: &TestServer,
    source: &ApprovedSource,
    id: &str,
    body: &Value,
) -> hausteich_client::ClientResponse {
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

async fn search(ts: &TestServer, query: &str) -> Value {
    let response = ts
        .client
        .post_json("/v1/search", &json!({"query": query, "limit": 10}))
        .await
        .expect("search request completes");
    assert_eq!(response.status, 200, "body: {}", response.text());
    response.json().expect("search JSON")
}

async fn dashboard(ts: &TestServer) -> String {
    let response = ts.client.get("/").await.expect("admin UI loads");
    assert_eq!(response.status, 200);
    response.text()
}

fn element_for<'a>(html: &'a str, marker: &str) -> &'a str {
    let start = html
        .find(marker)
        .unwrap_or_else(|| panic!("missing {marker} in dashboard:\n{html}"));
    let element_start = html[..start].rfind('<').expect("element start");
    let tag_end = html[element_start..]
        .find('>')
        .map(|offset| element_start + offset + 1)
        .expect("tag end");
    let tag = &html[element_start + 1..tag_end - 1];
    let name = tag
        .split_whitespace()
        .next()
        .expect("tag name")
        .trim_end_matches('/');
    let close = format!("</{name}>");
    let end = html[tag_end..]
        .find(&close)
        .map(|offset| tag_end + offset + close.len())
        .unwrap_or(html.len());
    &html[element_start..end]
}

fn attr(html: &str, marker: &str) -> String {
    let start = html.find(marker).expect(marker) + marker.len();
    let rest = &html[start..];
    let end = rest.find('"').expect("closing quote");
    rest[..end].to_string()
}

fn source_row<'a>(html: &'a str, source_id: &str) -> &'a str {
    element_for(html, &format!("data-source-id=\"{source_id}\""))
}

// TC-78, TC-97: the dashboard lists registered Rinnsale and their sources with
// item and chunk counts, the last item change and the total SQLite file size
// (main database file plus WAL).
#[tokio::test]
async fn tc_78_tc_97_dashboard_lists_registered_sources_counts_and_size() {
    let ts = TestServer::start().await;
    let sources = approve(
        &ts,
        "imap-home",
        &[("Personal mailbox", "mail"), ("Documents", "document")],
    )
    .await;
    assert_eq!(sources.len(), 2);

    let markdown = json!({
        "version": "v1",
        "format": "text/markdown",
        "title": "Notes",
        "text": "# First\nalpha\n# Second\nbeta\n"
    });
    assert_eq!(
        put_item(&ts, &sources[0], "m1", &markdown).await.status,
        201
    );
    let plain = json!({
        "version": "v1",
        "format": "text/plain",
        "title": "Plain",
        "text": "gamma delta epsilon"
    });
    assert_eq!(put_item(&ts, &sources[0], "m2", &plain).await.status, 201);
    let doc = json!({
        "version": "v1",
        "format": "text/plain",
        "title": "Document",
        "text": "zeta eta theta"
    });
    assert_eq!(put_item(&ts, &sources[1], "d1", &doc).await.status, 201);

    let page = dashboard(&ts).await;
    assert!(page.contains("imap-home"));
    assert!(page.contains("Personal mailbox"));
    assert!(page.contains("Documents"));

    let personal = source_row(&page, &sources[0].id);
    assert_eq!(attr(personal, "data-item-count=\""), "2");
    assert_eq!(attr(personal, "data-chunk-count=\""), "5");
    let first_change = attr(personal, "data-last-item-change=\"");
    assert_ne!(first_change, "");
    assert_ne!(first_change, "0");
    assert!(personal.contains("online") || personal.contains("offline"));

    let documents = source_row(&page, &sources[1].id);
    assert_eq!(attr(documents, "data-item-count=\""), "1");
    assert_eq!(attr(documents, "data-chunk-count=\""), "1");

    let db = ts.data_dir.join("hausteich.sqlite3");
    let wal = ts.data_dir.join("hausteich.sqlite3-wal");
    let expected_size = std::fs::metadata(&db)
        .expect("main database metadata")
        .len()
        + std::fs::metadata(&wal).map(|meta| meta.len()).unwrap_or(0);
    let reported_size: u64 = attr(&page, "data-database-size-bytes=\"")
        .parse()
        .expect("numeric database size");
    assert_eq!(
        reported_size, expected_size,
        "dashboard reports main database plus WAL size"
    );

    // Updating an item moves the source's last item change forward.
    tokio::time::sleep(Duration::from_millis(20)).await;
    let plain_v2 = json!({
        "version": "v2",
        "format": "text/plain",
        "title": "Plain",
        "text": "gamma delta epsilon updated"
    });
    assert_eq!(
        put_item(&ts, &sources[0], "m2", &plain_v2).await.status,
        200
    );
    let page = dashboard(&ts).await;
    let personal = source_row(&page, &sources[0].id);
    let second_change = attr(personal, "data-last-item-change=\"");
    let first_ms: u64 = first_change.parse().expect("numeric last change");
    let second_ms: u64 = second_change.parse().expect("numeric last change");
    assert!(
        second_ms > first_ms,
        "last item change advances: {first_ms} -> {second_ms}"
    );
    assert_eq!(attr(personal, "data-item-count=\""), "2");
    assert_eq!(attr(personal, "data-chunk-count=\""), "5");
}

// TC-78: search traffic is recorded as an aggregate count and latency without
// storing query text, failed authentication attempts are counted, and both
// metrics persist in SQLite across a restart.
#[tokio::test]
async fn tc_78_dashboard_records_search_traffic_without_query_text_and_failed_auth() {
    let ts = TestServer::start().await;
    let sources = approve(&ts, "imap-metrics", &[("INBOX", "mail")]).await;
    let source = &sources[0];
    let item = json!({
        "version": "v1",
        "format": "text/plain",
        "title": "Mail",
        "text": "metrics searchable content"
    });
    assert_eq!(put_item(&ts, source, "m1", &item).await.status, 201);

    let unique_query = "unique_search_query_text_9f3a";
    for query in [unique_query, "metrics", "searchable"] {
        let _ = search(&ts, query).await;
    }

    let page = dashboard(&ts).await;
    assert_eq!(attr(&page, "data-search-count=\""), "3");
    let total_latency: u64 = attr(&page, "data-search-total-latency-micros=\"")
        .parse()
        .expect("numeric total latency");
    assert!(total_latency > 0, "latency is measured around searches");
    assert_eq!(attr(&page, "data-failed-auth-count=\""), "0");

    // Query text is not stored in the database, WAL, or dashboard.
    assert!(!page.contains(unique_query));
    for name in ["hausteich.sqlite3", "hausteich.sqlite3-wal"] {
        let path = ts.data_dir.join(name);
        if let Ok(bytes) = std::fs::read(&path) {
            assert!(
                !bytes
                    .windows(unique_query.len())
                    .any(|window| window == unique_query.as_bytes()),
                "query text must not be stored in {name}"
            );
        }
    }
    {
        let conn = rusqlite::Connection::open(ts.data_dir.join("hausteich.sqlite3"))
            .expect("open database");
        let tables: Vec<String> = conn
            .prepare(
                "SELECT name FROM sqlite_master
                 WHERE type = 'table' AND sql NOT LIKE '%USING vec0%'",
            )
            .expect("tables")
            .query_map([], |row| row.get(0))
            .expect("query tables")
            .collect::<Result<Vec<_>, _>>()
            .expect("table names");
        for table in tables {
            let mut stmt = conn
                .prepare(&format!("SELECT * FROM \"{table}\""))
                .expect("select table");
            let columns = stmt.column_count();
            let rows = stmt
                .query_map([], |row| {
                    let mut values = Vec::new();
                    for index in 0..columns {
                        let value: rusqlite::types::Value = row.get(index)?;
                        values.push(format!("{value:?}"));
                    }
                    Ok(values.join(" "))
                })
                .expect("query rows");
            for row in rows {
                let row = row.expect("row value");
                assert!(
                    !row.contains(unique_query),
                    "query text stored in table {table}: {row}"
                );
            }
        }
    }

    // Failed registration-secret and source-token authentication attempts are
    // counted. Successful authentication is not counted.
    let pending_registration = ts
        .client
        .register(
            "pending-for-auth",
            &[ProposedSource {
                name: "Pending".to_string(),
                kind: "mail".to_string(),
            }],
        )
        .await
        .expect("registration succeeds");
    let wrong_secret = ts
        .client
        .send(
            "GET",
            &format!("/v1/registrations/{}", pending_registration.registration_id),
            Some("wrong-secret"),
            None,
            None,
        )
        .await
        .expect("request completes");
    assert_eq!(wrong_secret.status, 401);

    let missing_token = ts
        .client
        .send(
            "PUT",
            &format!("/v1/sources/{}/items/m1", source.id),
            None,
            Some("application/json"),
            Some(b"{}"),
        )
        .await
        .expect("request completes");
    assert_eq!(missing_token.status, 401);

    let bogus_token = ts
        .client
        .send(
            "DELETE",
            &format!("/v1/sources/{}/items/m1", source.id),
            Some("not-a-token"),
            None,
            None,
        )
        .await
        .expect("request completes");
    assert_eq!(bogus_token.status, 401);

    let valid = put_item(
        &ts,
        source,
        "m2",
        &json!({
            "version": "v1",
            "format": "text/plain",
            "text": "successful auth does not count"
        }),
    )
    .await;
    assert_eq!(valid.status, 201);

    let page = dashboard(&ts).await;
    assert_eq!(attr(&page, "data-failed-auth-count=\""), "3");

    // Aggregate metrics survive a server restart.
    let ts = ts.restart().await;
    let page = dashboard(&ts).await;
    assert_eq!(attr(&page, "data-search-count=\""), "3");
    assert_eq!(attr(&page, "data-failed-auth-count=\""), "3");
    assert_eq!(
        attr(&page, "data-search-total-latency-micros=\""),
        total_latency.to_string()
    );
}

// TC-29, TC-78: the dashboard shows source online/offline state and last seen,
// updates on disconnect, and is honest about offline state after a restart.
#[tokio::test]
async fn tc_29_tc_78_dashboard_shows_online_offline_last_seen_and_restart() {
    let ts = TestServer::start().await;
    let sources = approve(&ts, "imap-status", &[("INBOX", "mail")]).await;
    let source = &sources[0];

    let page = dashboard(&ts).await;
    let row = source_row(&page, &source.id);
    assert_eq!(attr(row, "data-online=\""), "false");
    assert!(row.contains("offline"));
    assert!(row.contains("never"));

    let long_poll = tokio::spawn({
        let client = ts.client.clone();
        let source_id = source.id.clone();
        let token = source.token.clone();
        async move { client.long_poll_fetch(&source_id, &token).await }
    });

    let deadline = tokio::time::Instant::now() + Duration::from_secs(3);
    let online_page = loop {
        let page = dashboard(&ts).await;
        if source_row(&page, &source.id).contains("data-online=\"true\"") {
            break page;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "source did not become online in dashboard:\n{page}"
        );
        tokio::time::sleep(Duration::from_millis(10)).await;
    };
    let online_row = source_row(&online_page, &source.id);
    assert!(online_row.contains("online"));
    let seen_online: i64 = attr(online_row, "data-last-seen=\"")
        .parse()
        .expect("last seen timestamp while online");
    assert!(seen_online > 0);

    long_poll.abort();
    let deadline = tokio::time::Instant::now() + Duration::from_secs(3);
    let offline_page = loop {
        let page = dashboard(&ts).await;
        if source_row(&page, &source.id).contains("data-online=\"false\"") {
            break page;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "source did not become offline in dashboard:\n{page}"
        );
        tokio::time::sleep(Duration::from_millis(10)).await;
    };
    let offline_row = source_row(&offline_page, &source.id);
    assert!(offline_row.contains("offline"));
    let seen_offline: i64 = attr(offline_row, "data-last-seen=\"")
        .parse()
        .expect("last seen timestamp after disconnect");
    assert!(seen_offline >= seen_online);

    // Simulate a server that stops while the persisted state still says a
    // source is online. On restart the dashboard must say offline, not replay
    // the stale online flag, and keep last seen.
    {
        let conn = rusqlite::Connection::open(ts.data_dir.join("hausteich.sqlite3"))
            .expect("open database");
        conn.execute("UPDATE sources SET online = 1 WHERE id = ?1", [&source.id])
            .expect("mark persisted online");
    }
    let ts = ts.restart().await;
    let page = dashboard(&ts).await;
    let row = source_row(&page, &source.id);
    assert_eq!(attr(row, "data-online=\""), "false");
    assert!(row.contains("offline"));
    let seen_after_restart: i64 = attr(row, "data-last-seen=\"")
        .parse()
        .expect("last seen survives restart");
    assert!(seen_after_restart > 0);
}

async fn token_put(
    ts: &TestServer,
    source_id: &str,
    token: &str,
    id: &str,
    text: &str,
) -> hausteich_client::ClientResponse {
    let body = json!({
        "version": "v1",
        "format": "text/plain",
        "text": text
    });
    let bytes = serde_json::to_vec(&body).expect("JSON body serializes");
    ts.client
        .send(
            "PUT",
            &format!("/v1/sources/{source_id}/items/{id}"),
            Some(token),
            Some("application/json"),
            Some(&bytes),
        )
        .await
        .expect("PUT request completes")
}

// TC-9, TC-79: revoking one source deletes only that source's items, chunks
// and token while the Rinnsal keeps its other sources; revoking the Rinnsal
// deletes everything and invalidates every token; it may register again.
#[tokio::test]
async fn tc_09_tc_79_revoke_source_and_rinnsal_with_isolation_and_reregister() {
    let ts = TestServer::start().await;
    let (registration, sources) = register_and_approve(
        &ts,
        "imap-revoke",
        &[("Mailbox A", "mail"), ("Mailbox B", "mail")],
    )
    .await;
    let source_a = &sources[0];
    let source_b = &sources[1];

    let parent = json!({
        "version": "v1",
        "format": "text/plain",
        "title": "Parent",
        "text": "alphaword parent body"
    });
    assert_eq!(
        put_item(&ts, source_a, "parent-1", &parent).await.status,
        201
    );
    let child = json!({
        "version": "v1",
        "format": "text/plain",
        "title": "Child",
        "role": "attachment",
        "parent": "parent-1",
        "text": "alphaword child body"
    });
    assert_eq!(put_item(&ts, source_a, "child-1", &child).await.status, 201);
    let b_item = json!({
        "version": "v1",
        "format": "text/plain",
        "title": "Mail B",
        "text": "betaword only in mailbox b"
    });
    assert_eq!(put_item(&ts, source_b, "b-1", &b_item).await.status, 201);

    let hits = search(&ts, "alphaword").await;
    let matching_alpha = hits["hits"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|hit| {
            hit["source"] == source_a.id
                && hit["passages"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .any(|passage| passage["text"].as_str().unwrap().contains("alphaword"))
        })
        .count();
    assert_eq!(matching_alpha, 2);
    let hits = search(&ts, "betaword").await;
    assert!(hits["hits"].as_array().unwrap().iter().any(|hit| {
        hit["source"] == source_b.id
            && hit["passages"]
                .as_array()
                .unwrap()
                .iter()
                .any(|passage| passage["text"].as_str().unwrap().contains("betaword"))
    }));

    let page = dashboard(&ts).await;
    assert!(page.contains(&format!("action=\"/admin/sources/{}/revoke\"", source_a.id)));
    assert!(page.contains(&format!(
        "action=\"/admin/registrations/{}/revoke\"",
        registration.registration_id
    )));

    // Revoke only source A.
    let revoked = ts
        .client
        .post_form(&format!("/admin/sources/{}/revoke", source_a.id), &[])
        .await
        .expect("revoke source request completes");
    assert_eq!(revoked.status, 303, "body: {}", revoked.text());

    let page = dashboard(&ts).await;
    assert!(
        !page.contains(&format!("data-source-id=\"{}\"", source_a.id)),
        "revoked source leaves the dashboard"
    );
    let row_b = source_row(&page, &source_b.id);
    assert_eq!(attr(row_b, "data-item-count=\""), "1");
    assert_eq!(attr(row_b, "data-chunk-count=\""), "1");
    assert_eq!(attr(&page, "data-failed-auth-count=\""), "0");

    // A's token and data are gone; B keeps working.
    let revoked_token_put = token_put(&ts, &source_a.id, &source_a.token, "x", "x").await;
    assert_eq!(revoked_token_put.status, 401);
    let revoked_token_long_poll = ts
        .client
        .send(
            "GET",
            &format!("/v1/sources/{}/fetches", source_a.id),
            Some(&source_a.token),
            None,
            None,
        )
        .await
        .expect("request completes");
    assert_eq!(revoked_token_long_poll.status, 401);
    let revoked_fetch_put = ts
        .client
        .send(
            "PUT",
            &format!("/v1/sources/{}/fetches/fetch_missing", source_a.id),
            Some(&source_a.token),
            Some("message/rfc822"),
            Some(b"x"),
        )
        .await
        .expect("request completes");
    assert_eq!(revoked_fetch_put.status, 401);

    let gone_item = ts
        .client
        .get(&format!("/v1/sources/{}/items/parent-1", source_a.id))
        .await
        .expect("GET completes");
    assert_eq!(gone_item.status, 404);
    let hits = search(&ts, "alphaword").await;
    for hit in hits["hits"].as_array().unwrap() {
        for passage in hit["passages"].as_array().unwrap() {
            let text = passage["text"].as_str().unwrap();
            assert!(
                !text.contains("alphaword"),
                "parent and attachment child search documents are gone: {text:?}"
            );
        }
    }
    let hits = search(&ts, "betaword").await;
    assert_eq!(hits["hits"].as_array().unwrap().len(), 1);
    assert!(hits["hits"][0]["passages"]
        .as_array()
        .unwrap()
        .iter()
        .any(|passage| passage["text"].as_str().unwrap().contains("betaword")));

    let b_put = token_put(&ts, &source_b.id, &source_b.token, "b-2", "gammaword").await;
    assert_eq!(b_put.status, 201);

    match ts
        .client
        .poll_registration(&registration.registration_id, &registration.secret)
        .await
        .expect("poll succeeds")
    {
        RegistrationState::Approved { sources } => {
            assert_eq!(sources.len(), 1);
            assert_eq!(sources[0].id, source_b.id);
            assert_eq!(sources[0].token, source_b.token);
        }
        other => panic!("expected approved, got {other:?}"),
    }

    let page = dashboard(&ts).await;
    assert_eq!(
        attr(&page, "data-failed-auth-count=\""),
        "3",
        "each rejected revoked-token request counts as a failed auth attempt"
    );

    // Revoke the whole Rinnsal.
    let revoked = ts
        .client
        .post_form(
            &format!(
                "/admin/registrations/{}/revoke",
                registration.registration_id
            ),
            &[],
        )
        .await
        .expect("revoke rinnsal request completes");
    assert_eq!(revoked.status, 303, "body: {}", revoked.text());

    let page = dashboard(&ts).await;
    assert!(!page.contains(&registration.registration_id));
    assert!(!page.contains(&format!("data-source-id=\"{}\"", source_b.id)));

    let b_revoked = token_put(&ts, &source_b.id, &source_b.token, "b-3", "x").await;
    assert_eq!(b_revoked.status, 401);
    let hits = search(&ts, "betaword").await;
    for hit in hits["hits"].as_array().unwrap() {
        for passage in hit["passages"].as_array().unwrap() {
            let text = passage["text"].as_str().unwrap();
            assert!(
                !text.contains("betaword"),
                "revoked text is no longer searchable: {text:?}"
            );
        }
    }
    let hits = search(&ts, "gammaword").await;
    assert!(hits["hits"].as_array().unwrap().is_empty());
    let gone = ts
        .client
        .get(&format!("/v1/sources/{}/items/b-1", source_b.id))
        .await
        .expect("GET completes");
    assert_eq!(gone.status, 404);

    // The old registration secret no longer resolves.
    let old_poll = ts
        .client
        .send(
            "GET",
            &format!("/v1/registrations/{}", registration.registration_id),
            Some(&registration.secret),
            None,
            None,
        )
        .await
        .expect("request completes");
    assert_eq!(old_poll.status, 404);

    // The same Rinnsal may register again freshly.
    let (fresh_registration, fresh_sources) =
        register_and_approve(&ts, "imap-revoke", &[("Fresh", "mail")]).await;
    assert_ne!(
        fresh_registration.registration_id,
        registration.registration_id
    );
    let fresh = &fresh_sources[0];
    assert_ne!(fresh.id, source_b.id);
    assert_ne!(fresh.token, source_b.token);
    assert_eq!(
        token_put(&ts, &fresh.id, &fresh.token, "fresh-1", "freshword")
            .await
            .status,
        201
    );
    let hits = search(&ts, "freshword").await;
    assert_eq!(hits["hits"].as_array().unwrap().len(), 1);
    let hits = search(&ts, "betaword").await;
    for hit in hits["hits"].as_array().unwrap() {
        for passage in hit["passages"].as_array().unwrap() {
            let text = passage["text"].as_str().unwrap();
            assert!(
                !text.contains("betaword"),
                "revoked text is no longer searchable: {text:?}"
            );
        }
    }
    let old_token_after_reregister =
        token_put(&ts, &fresh.id, &source_b.token, "bad", "betaword").await;
    assert_eq!(old_token_after_reregister.status, 401);
}

// TC-9, TC-79: revocation deletions run in one host transaction, so a failure
// rolls back item, chunk/document and token deletion together.
#[tokio::test]
async fn tc_09_tc_79_revocation_is_atomic_on_transaction_failure() {
    let ts = TestServer::start().await;
    let (registration, sources) =
        register_and_approve(&ts, "imap-atomic", &[("Atomic", "mail")]).await;
    let source = &sources[0];
    let item = json!({
        "version": "v1",
        "format": "text/plain",
        "title": "Atomic item",
        "text": "atomicword must survive rollback"
    });
    assert_eq!(put_item(&ts, source, "atomic-1", &item).await.status, 201);

    let raw = rusqlite::Connection::open(ts.data_dir.join("hausteich.sqlite3"))
        .expect("raw host connection");
    raw.execute_batch(&format!(
        "CREATE TRIGGER abort_source_delete
         BEFORE DELETE ON sources
         WHEN OLD.id = '{id}'
         BEGIN
             SELECT RAISE(ABORT, 'injected source revocation failure');
         END;",
        id = source.id
    ))
    .expect("inject failing source delete trigger");

    let failed = ts
        .client
        .post_form(&format!("/admin/sources/{}/revoke", source.id), &[])
        .await
        .expect("revoke source request completes");
    assert_eq!(failed.status, 500, "body: {}", failed.text());

    let page = dashboard(&ts).await;
    let row = source_row(&page, &source.id);
    assert_eq!(attr(row, "data-item-count=\""), "1");
    assert_eq!(attr(row, "data-chunk-count=\""), "1");
    let item_after = ts
        .client
        .get(&format!("/v1/sources/{}/items/atomic-1", source.id))
        .await
        .expect("GET completes");
    assert_eq!(item_after.status, 200);
    assert!(item_after
        .text()
        .contains("atomicword must survive rollback"));
    let hits = search(&ts, "atomicword").await;
    assert_eq!(hits["hits"].as_array().unwrap().len(), 1);
    let update = token_put(
        &ts,
        &source.id,
        &source.token,
        "atomic-2",
        "stillauthorized",
    )
    .await;
    assert_eq!(update.status, 201);

    raw.execute_batch("DROP TRIGGER abort_source_delete;")
        .expect("remove source delete trigger");
    raw.execute_batch(&format!(
        "CREATE TRIGGER abort_registration_delete
         BEFORE DELETE ON registrations
         WHEN OLD.id = '{}'
         BEGIN
             SELECT RAISE(ABORT, 'injected rinnsal revocation failure');
         END;",
        registration.registration_id
    ))
    .expect("inject failing registration delete trigger");

    let failed = ts
        .client
        .post_form(
            &format!(
                "/admin/registrations/{}/revoke",
                registration.registration_id
            ),
            &[],
        )
        .await
        .expect("revoke rinnsal request completes");
    assert_eq!(failed.status, 500, "body: {}", failed.text());

    let page = dashboard(&ts).await;
    let row = source_row(&page, &source.id);
    assert_eq!(attr(row, "data-item-count=\""), "2");
    assert_eq!(attr(row, "data-chunk-count=\""), "2");
    let hits = search(&ts, "stillauthorized").await;
    assert!(hits["hits"]
        .as_array()
        .unwrap()
        .iter()
        .any(|hit| hit["passages"]
            .as_array()
            .unwrap()
            .iter()
            .any(|passage| passage["text"]
                .as_str()
                .unwrap()
                .contains("stillauthorized"))));
    match ts
        .client
        .poll_registration(&registration.registration_id, &registration.secret)
        .await
        .expect("poll succeeds")
    {
        RegistrationState::Approved { sources } => {
            assert_eq!(sources.len(), 1);
            assert_eq!(sources[0].id, source.id);
            assert_eq!(sources[0].token, source.token);
        }
        other => panic!("expected approved, got {other:?}"),
    }
}
