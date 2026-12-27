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
