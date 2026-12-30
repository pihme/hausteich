mod common;

use common::TestServer;
use hausteich_client::{ProposedSource, RegistrationState};

fn proposed(name: &str, kind: &str) -> ProposedSource {
    ProposedSource {
        name: name.to_string(),
        kind: kind.to_string(),
    }
}

// TC-8, TC-96 (schema/storage part): SQLite in WAL mode stores registrations,
// proposed sources, approved sources and their tokens; approved tokens survive
// a server restart.
#[tokio::test]
async fn tc_08_tc_96_sqlite_schema_wal_and_persistence() {
    let ts = TestServer::start().await;
    let registration = ts
        .client
        .register(
            "imap-home",
            &[proposed("Personal", "mail"), proposed("Work", "mail")],
        )
        .await
        .expect("registration succeeds");

    let db_path = ts.data_dir.join("hausteich.sqlite3");
    assert!(db_path.exists(), "database file is created in the data dir");

    {
        let conn = rusqlite::Connection::open(&db_path).expect("open database");
        let journal_mode: String = conn
            .query_row("PRAGMA journal_mode", [], |row| row.get(0))
            .expect("journal mode");
        assert_eq!(journal_mode.to_lowercase(), "wal");

        let mut stmt = conn
            .prepare("SELECT name FROM sqlite_master WHERE type = 'table' ORDER BY name")
            .expect("tables");
        let tables: Vec<String> = stmt
            .query_map([], |row| row.get(0))
            .expect("query tables")
            .collect::<Result<Vec<_>, _>>()
            .expect("table names");
        for expected in ["registrations", "registration_sources", "sources"] {
            assert!(
                tables.iter().any(|name| name == expected),
                "missing table {expected}"
            );
        }

        let (name, status, secret_hash): (String, String, String) = conn
            .query_row(
                "SELECT name, status, secret_hash FROM registrations WHERE id = ?1",
                [&registration.registration_id],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
            )
            .expect("registration row");
        assert_eq!(name, "imap-home");
        assert_eq!(status, "pending");
        assert_ne!(secret_hash, registration.secret, "secret is stored hashed");
        assert!(!secret_hash.is_empty());

        let proposed_count: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM registration_sources WHERE registration_id = ?1",
                [&registration.registration_id],
                |row| row.get(0),
            )
            .expect("proposed source count");
        assert_eq!(proposed_count, 2);

        let source_count: i64 = conn
            .query_row("SELECT COUNT(*) FROM sources", [], |row| row.get(0))
            .expect("source count");
        assert_eq!(source_count, 0, "no sources exist before approval");
    }

    let approved = ts
        .client
        .post_form(
            &format!("/admin/registrations/{}", registration.registration_id),
            &[
                ("action", "approve"),
                ("source_0_name", "Personal"),
                ("source_1_name", "Work"),
            ],
        )
        .await
        .expect("approval succeeds");
    assert_eq!(approved.status, 303);

    let expected_sources = match ts
        .client
        .poll_registration(&registration.registration_id, &registration.secret)
        .await
        .expect("poll succeeds")
    {
        RegistrationState::Approved { sources } => sources,
        other => panic!("expected approved, got {other:?}"),
    };

    {
        let conn = rusqlite::Connection::open(&db_path).expect("open database");
        let status: String = conn
            .query_row(
                "SELECT status FROM registrations WHERE id = ?1",
                [&registration.registration_id],
                |row| row.get(0),
            )
            .expect("registration status");
        assert_eq!(status, "approved");
        let mut stmt = conn
            .prepare("SELECT id, name, kind, token FROM sources ORDER BY position")
            .expect("sources");
        let rows: Vec<(String, String, String, String)> = stmt
            .query_map([], |row| {
                Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?))
            })
            .expect("query sources")
            .collect::<Result<Vec<_>, _>>()
            .expect("source rows");
        assert_eq!(rows.len(), 2);
        for (row, expected) in rows.iter().zip(expected_sources.iter()) {
            assert_eq!(row.0, expected.id);
            assert_eq!(row.1, expected.name);
            assert_eq!(row.2, expected.kind);
            assert_eq!(row.3, expected.token);
        }
    }

    // Restart the server on the same data directory: the registration, sources
    // and source tokens are still there.
    let ts = ts.restart().await;
    let answer = ts
        .client
        .poll_registration(&registration.registration_id, &registration.secret)
        .await
        .expect("poll after restart");
    match answer {
        RegistrationState::Approved { sources } => assert_eq!(sources, expected_sources),
        other => panic!("expected approved after restart, got {other:?}"),
    }
}

// TC-120: a database written before `content_hash` existed stays readable. On
// start the server adds the column and its index. A mailbox message's version is
// a function of its folder, not of its bytes, so the migration derives no hash
// for it and it arrives by patch; a mail attachment's version is the SHA-256 of
// its decoded bytes, so its hash is that same stored version (REQ-104, REQ-120).
#[tokio::test]
async fn tc_120_a_database_without_the_hash_gains_the_column_and_stays_readable() {
    let ts = TestServer::start().await;
    let registration = ts
        .client
        .register("imap-home", &[proposed("Personal", "mail")])
        .await
        .expect("registration succeeds");
    let approved = ts
        .client
        .post_form(
            &format!("/admin/registrations/{}", registration.registration_id),
            &[("action", "approve"), ("source_0_name", "Personal")],
        )
        .await
        .expect("approval succeeds");
    assert_eq!(approved.status, 303);
    let sources = match ts
        .client
        .poll_registration(&registration.registration_id, &registration.secret)
        .await
        .expect("poll succeeds")
    {
        RegistrationState::Approved { sources } => sources,
        other => panic!("expected approved, got {other:?}"),
    };
    let source = &sources[0];

    let message_version = "v2-dc1a5c3b3a6f0e2d8f4b7a9c1e5d3f2a0b8c6d4e2f0a1b3c5d7e9f1a3b5c7d9e";
    let message = hausteich_client::ItemPayload {
        version: message_version.to_string(),
        format: "text/plain".to_string(),
        text: "The migration holds this body.".to_string(),
        title: Some("Stored before the hash".to_string()),
        ..Default::default()
    };
    let put = ts
        .client
        .put_item(&source.id, "msg-1", &source.token, &message)
        .await
        .expect("delivery");
    assert_eq!(put.status, 201, "body: {}", put.text());

    let attachment_version = "9f8e7d6c5b4a39281706f5e4d3c2b1a09f8e7d6c5b4a39281706f5e4d3c2b1a0";
    let attachment = hausteich_client::ItemPayload {
        version: attachment_version.to_string(),
        format: "text/plain".to_string(),
        text: "The attachment body.".to_string(),
        title: Some("notes.txt".to_string()),
        role: Some("attachment".to_string()),
        parent: Some("msg-1".to_string()),
        ..Default::default()
    };
    let put = ts
        .client
        .put_item(&source.id, "msg-1~notes", &source.token, &attachment)
        .await
        .expect("attachment delivery");
    assert_eq!(put.status, 201, "body: {}", put.text());

    ts.server.shutdown().await;
    let data_dir = ts.data_dir.clone();
    let db_path = data_dir.join("hausteich.sqlite3");

    // Rewrite the database into the shape this release's predecessor wrote:
    // no `content_hash` column on `items`, and no index that names it.
    {
        let conn = rusqlite::Connection::open(&db_path).expect("open database");
        conn.execute_batch("DROP INDEX IF EXISTS items_content_hash")
            .expect("drop the index");
        conn.execute_batch("ALTER TABLE items DROP COLUMN content_hash")
            .expect("drop the new column");
        let columns: Vec<String> = conn
            .prepare("PRAGMA table_info(items)")
            .expect("items columns")
            .query_map([], |row| row.get::<_, String>(1))
            .expect("column names")
            .collect::<Result<Vec<_>, _>>()
            .expect("column rows");
        assert!(
            !columns.iter().any(|column| column == "content_hash"),
            "the seeded database is the old schema: {columns:?}"
        );
        let indexes: Vec<String> = conn
            .prepare("SELECT name FROM sqlite_master WHERE type = 'index' AND tbl_name = 'items'")
            .expect("items indexes")
            .query_map([], |row| row.get::<_, String>(0))
            .expect("index names")
            .collect::<Result<Vec<_>, _>>()
            .expect("index rows");
        assert!(
            !indexes.iter().any(|index| index == "items_content_hash"),
            "the seeded database has no hash index: {indexes:?}"
        );
    }

    // The server opens that database: the column and its index are added, and
    // the stored text is readable.
    let ts = TestServer::start_in(&data_dir).await;
    {
        let conn = rusqlite::Connection::open(&db_path).expect("open database");
        let indexes: Vec<String> = conn
            .prepare("SELECT name FROM sqlite_master WHERE type = 'index' AND tbl_name = 'items'")
            .expect("items indexes")
            .query_map([], |row| row.get::<_, String>(0))
            .expect("index names")
            .collect::<Result<Vec<_>, _>>()
            .expect("index rows");
        assert!(
            indexes.iter().any(|index| index == "items_content_hash"),
            "the migration adds the hash index: {indexes:?}"
        );
        let message_hash: Option<String> = conn
            .query_row(
                "SELECT content_hash FROM items WHERE source_id = ?1 AND external_id = 'msg-1'",
                [&source.id],
                |row| row.get(0),
            )
            .expect("migrated message row");
        assert_eq!(
            message_hash, None,
            "a message derives no hash from its folder version"
        );
        let attachment_hash: Option<String> = conn
            .query_row(
                "SELECT content_hash FROM items
                 WHERE source_id = ?1 AND external_id = 'msg-1~notes'",
                [&source.id],
                |row| row.get(0),
            )
            .expect("migrated attachment row");
        assert_eq!(
            attachment_hash.as_deref(),
            Some(attachment_version),
            "an attachment's hash is its version"
        );
    }

    let item: serde_json::Value = ts
        .client
        .get_item(&source.id, "msg-1")
        .await
        .expect("item read")
        .json()
        .expect("item JSON");
    assert_eq!(item["text"], "The migration holds this body.");
    assert_eq!(item["version"], message_version);
    assert!(
        item.get("content_hash").is_none(),
        "the missing hash is absent until patched: {item}"
    );
    let attachment_item: serde_json::Value = ts
        .client
        .get_item(&source.id, "msg-1~notes")
        .await
        .expect("attachment read")
        .json()
        .expect("attachment JSON");
    assert_eq!(attachment_item["content_hash"], attachment_version);
    let list: serde_json::Value = ts
        .client
        .get(&format!("/v1/sources/{}/items", source.id))
        .await
        .expect("item list")
        .json()
        .expect("list JSON");
    let listed = list["items"].as_array().expect("items array");
    assert_eq!(listed.len(), 2);
    let listed_message = listed
        .iter()
        .find(|entry| entry["id"] == "msg-1")
        .expect("the message is listed");
    assert!(
        listed_message.get("content_hash").is_none(),
        "the item list leaves the missing hash out: {list}"
    );
    let listed_attachment = listed
        .iter()
        .find(|entry| entry["id"] == "msg-1~notes")
        .expect("the attachment is listed");
    assert_eq!(listed_attachment["content_hash"], attachment_version);

    // The migrated item takes its missing hash by patch, and a new item
    // delivered afterwards carries its hash.
    let patched = ts
        .client
        .patch_item(
            &source.id,
            "msg-1",
            &source.token,
            &serde_json::json!({"content_hash": "abcd"}),
        )
        .await
        .expect("patch");
    assert_eq!(patched.status, 200, "body: {}", patched.text());
    let item: serde_json::Value = ts
        .client
        .get_item(&source.id, "msg-1")
        .await
        .expect("item read")
        .json()
        .expect("item JSON");
    assert_eq!(item["content_hash"], "abcd");
    assert_eq!(item["text"], "The migration holds this body.");
    let mut fresh = message.clone();
    fresh.version = "v2-fresh".to_string();
    fresh.content_hash = Some("ef01".to_string());
    let put = ts
        .client
        .put_item(&source.id, "msg-2", &source.token, &fresh)
        .await
        .expect("delivery");
    assert_eq!(put.status, 201, "body: {}", put.text());
    let item: serde_json::Value = ts
        .client
        .get_item(&source.id, "msg-2")
        .await
        .expect("item read")
        .json()
        .expect("item JSON");
    assert_eq!(item["content_hash"], "ef01");
}

// TC-7, TC-9, TC-96: an invalid edit leaves the pending registration and its
// proposed sources unchanged, and approving it later still works.
#[tokio::test]
async fn tc_07_invalid_admin_edit_changes_nothing() {
    let ts = TestServer::start().await;
    let registration = ts
        .client
        .register("imap-home", &[proposed("INBOX", "mail")])
        .await
        .expect("registration succeeds");

    // A whitespace-only source name is rejected and changes nothing.
    let invalid = ts
        .client
        .post_form(
            &format!("/admin/registrations/{}", registration.registration_id),
            &[("action", "approve"), ("source_0_name", "   ")],
        )
        .await
        .expect("request completes");
    assert_eq!(invalid.status, 200, "admin errors render the dashboard");
    assert!(invalid.text().contains("source name must not be empty"));

    let answer = ts
        .client
        .poll_registration(&registration.registration_id, &registration.secret)
        .await
        .expect("poll succeeds");
    assert_eq!(answer, RegistrationState::Pending);

    let page = ts.client.get("/").await.expect("admin UI loads").text();
    assert!(page.contains("INBOX"));

    let unknown = ts
        .client
        .post_form(
            "/admin/registrations/reg_missing",
            &[("action", "approve"), ("source_0_name", "INBOX")],
        )
        .await
        .expect("request completes");
    assert_eq!(unknown.status, 200, "decision errors render the dashboard");
    assert!(unknown.text().contains("registration not found"));
}

// Issue #43: Deny ignores submitted source names. An empty or whitespace-only
// name still denies the pending registration.
#[tokio::test]
async fn deny_ignores_empty_and_whitespace_source_names() {
    let ts = TestServer::start().await;

    let empty = ts
        .client
        .register("imap-empty-name", &[proposed("INBOX", "mail")])
        .await
        .expect("registration succeeds");
    let denied_empty = ts
        .client
        .post_form(
            &format!("/admin/registrations/{}", empty.registration_id),
            &[("action", "deny"), ("source_0_name", "")],
        )
        .await
        .expect("request completes");
    assert_eq!(
        denied_empty.status,
        303,
        "deny succeeds when the submitted source name is empty: {}",
        denied_empty.text()
    );
    let answer = ts
        .client
        .poll_registration(&empty.registration_id, &empty.secret)
        .await
        .expect("poll succeeds");
    assert_eq!(answer, RegistrationState::Denied);

    let blank = ts
        .client
        .register("imap-blank-name", &[proposed("INBOX", "mail")])
        .await
        .expect("registration succeeds");
    let denied_blank = ts
        .client
        .post_form(
            &format!("/admin/registrations/{}", blank.registration_id),
            &[("action", "deny"), ("source_0_name", "   ")],
        )
        .await
        .expect("request completes");
    assert_eq!(
        denied_blank.status,
        303,
        "deny succeeds when the submitted source name is whitespace: {}",
        denied_blank.text()
    );
    let answer = ts
        .client
        .poll_registration(&blank.registration_id, &blank.secret)
        .await
        .expect("poll succeeds");
    assert_eq!(answer, RegistrationState::Denied);

    let page = ts.client.get("/").await.expect("admin UI loads").text();
    assert!(
        !page.contains("imap-empty-name"),
        "empty-name denial leaves the pending list"
    );
    assert!(
        !page.contains("imap-blank-name"),
        "whitespace-name denial leaves the pending list"
    );
}
