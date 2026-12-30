use std::time::Duration;

use hausteich_client::{ItemPayload, ProposedSource, RegistrationState};
use hausteich_test_pond::TestPond;

/// Starts the pond, waits until a registration is pending, approves it, and
/// reads the approved source back. The same test reads the dashboard markers
/// for online and for the last item change from the admin page, not from the
/// database file.
#[tokio::test]
async fn starts_the_pond_approves_a_pending_registration_and_reads_dashboard_markers() {
    let pond = TestPond::start().await;
    let registration = pond
        .client()
        .register(
            "home",
            &[ProposedSource {
                name: "Inbox".to_string(),
                kind: "mail".to_string(),
            }],
        )
        .await
        .expect("registration succeeds");

    let pending_id = pond.wait_for_pending_registration().await;
    assert_eq!(pending_id, registration.registration_id);

    let sources = pond
        .approve(&pending_id, &registration.secret, &["Inbox mail"])
        .await;
    assert_eq!(sources.len(), 1, "approval returns the one approved source");
    let source = &sources[0];
    assert_eq!(source.name, "Inbox mail");
    assert_eq!(source.kind, "mail");
    assert!(!source.id.is_empty(), "approved source has an id");
    assert!(!source.token.is_empty(), "approved source has a token");
    assert!(
        matches!(
            pond.client()
                .poll_registration(&registration.registration_id, &registration.secret)
                .await
                .expect("poll succeeds"),
            RegistrationState::Approved { .. }
        ),
        "polling reads the registration back as approved"
    );

    assert_eq!(
        pond.online_marker(&source.id).await,
        "false",
        "a source with no open long-poll is offline on the dashboard"
    );
    assert_eq!(
        pond.last_item_change(&source.id).await,
        "",
        "the dashboard last-item-change marker is empty before any item is delivered"
    );

    let item = ItemPayload {
        version: "1".to_string(),
        format: "text/plain".to_string(),
        text: "the pond holds this note".to_string(),
        title: Some("Note".to_string()),
        ..ItemPayload::default()
    };
    let put = pond
        .client()
        .put_item(&source.id, "note-1", &source.token, &item)
        .await
        .expect("put item");
    assert_eq!(put.status, 201, "body: {}", put.text());

    let changed = pond.last_item_change(&source.id).await;
    let millis: i64 = changed.parse().unwrap_or_else(|_| {
        panic!("last item change marker {changed:?} is not the dashboard millisecond value")
    });
    assert!(
        millis > 0,
        "delivering an item moves the last-item-change marker"
    );

    let poll = tokio::spawn({
        let client = pond.client().clone();
        let id = source.id.clone();
        let token = source.token.clone();
        async move {
            let _ = client.long_poll_fetch(&id, &token).await;
        }
    });
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    let mut online = String::new();
    while tokio::time::Instant::now() < deadline {
        online = pond.online_marker(&source.id).await;
        if online == "true" {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert_eq!(
        online, "true",
        "the dashboard online marker is true while the source long-poll is open"
    );
    poll.abort();
}

/// The test pond is not a library dependency, and the acceptance library does
/// not depend on the server. Both would put the server into the acceptance
/// library build.
#[test]
fn the_test_pond_is_only_a_test_dependency() {
    let crates = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("..");
    let mut saw_acceptance = false;
    for entry in std::fs::read_dir(&crates).expect("crates directory") {
        let path = entry.expect("crate entry").path();
        let manifest = path.join("Cargo.toml");
        if !manifest.is_file() {
            continue;
        }
        let text = std::fs::read_to_string(&manifest).expect("read manifest");
        let deps = section(&text, "[dependencies]");
        let name = path
            .file_name()
            .and_then(|name| name.to_str())
            .expect("crate name");
        assert!(
            !deps.contains("hausteich-test-pond"),
            "{name} lists the test pond in [dependencies]; it is a test dependency only"
        );
        if name == "hausteich-acceptance" {
            saw_acceptance = true;
            assert!(
                !deps.contains("hausteich-server"),
                "acceptance [dependencies] include the server:\n{deps}"
            );
        }
    }
    assert!(saw_acceptance, "acceptance manifest was not checked");
}

/// The folder, paperless, IMAP, acceptance, MCP and server tests start the
/// pond through this crate. None of them still starts Hausteich itself, and
/// none of them opens the database to decide whether a source is online.
/// The MCP stdio stand-in stays in the MCP tests.
#[test]
fn the_moved_suites_start_the_pond_through_the_test_pond() {
    let crates = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("..");
    let suites = [
        "hausteich-rinnsal-folder",
        "hausteich-rinnsal-paperless",
        "hausteich-rinnsal-imap",
        "hausteich-acceptance",
        "hausteich-mcp",
        "hausteich-server",
    ];
    let mut problems = Vec::new();
    for name in suites {
        let crate_dir = crates.join(name);
        let manifest = std::fs::read_to_string(crate_dir.join("Cargo.toml")).expect("manifest");
        let dev = section(&manifest, "[dev-dependencies]");
        if !dev.contains("hausteich-test-pond") {
            problems.push(format!("{name} tests do not depend on hausteich-test-pond"));
        }
        let tests = crate_dir.join("tests");
        for path in rust_files(&tests) {
            let text = std::fs::read_to_string(&path).expect("read test");
            let relative = path
                .strip_prefix(&crates)
                .unwrap_or(&path)
                .display()
                .to_string();
            if text.contains("SELECT online") {
                problems.push(format!(
                    "{relative} opens the database to decide whether a source is online"
                ));
            }
            if text.contains("start_server(") || text.contains("start_server_with_fetch_config(") {
                problems.push(format!(
                    "{relative} starts the pond itself instead of through the test pond"
                ));
            }
        }
    }
    let mcp_common = crates.join("hausteich-mcp/tests/common/mod.rs");
    let mcp_text = std::fs::read_to_string(&mcp_common).unwrap_or_default();
    if !mcp_text.contains("struct McpProcess") {
        problems.push("the MCP stdio stand-in is no longer in the MCP tests".to_string());
    }
    assert!(
        problems.is_empty(),
        "the moved suites still carry their own pond start or an sqlite online check:\n{}",
        problems.join("\n")
    );
}

fn rust_files(dir: &std::path::Path) -> Vec<std::path::PathBuf> {
    let mut files = Vec::new();
    let Ok(entries) = std::fs::read_dir(dir) else {
        return files;
    };
    for entry in entries {
        let path = entry.expect("test entry").path();
        if path.is_dir() {
            files.extend(rust_files(&path));
        } else if path.extension().and_then(|ext| ext.to_str()) == Some("rs") {
            files.push(path);
        }
    }
    files
}

fn section(manifest: &str, header: &str) -> String {
    let mut body = String::new();
    let mut inside = false;
    for line in manifest.lines() {
        let trimmed = line.trim();
        if trimmed.starts_with('[') && trimmed.ends_with(']') {
            inside = trimmed == header;
            continue;
        }
        if inside {
            body.push_str(line);
            body.push('\n');
        }
    }
    body
}
