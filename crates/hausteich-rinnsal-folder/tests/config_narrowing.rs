//! TC-124: on the next sync the folder Rinnsal deletes every stored item the
//! current rules would not deliver, and a file it could not read this time is
//! kept until a later sync reads it.

mod common;

use std::path::PathBuf;

use common::TestHausteich;
use hausteich_client::{ItemPayload, ItemSummary, ProposedSource};
use hausteich_rinnsal_folder::config::{RinnsalConfig, RootConfig};
use hausteich_rinnsal_folder::rinnsal::Rinnsal;
use hausteich_rinnsal_folder::state::{RinnsalState, StoredSource};
use serde_json::{json, Map, Value};

fn config_for(
    ts: &TestHausteich,
    state_file: PathBuf,
    roots: Vec<RootConfig>,
    blacklist: Vec<&str>,
    skip_names: Vec<&str>,
    max_file_bytes: u64,
) -> RinnsalConfig {
    RinnsalConfig {
        computer_name: "laptop".to_string(),
        server_url: ts.base_url(),
        fingerprint: ts.fingerprint(),
        state_file,
        poll_interval_ms: 10,
        sync_interval_secs: 300,
        roots,
        blacklist: blacklist.into_iter().map(str::to_string).collect(),
        skip_names: skip_names.into_iter().map(str::to_string).collect(),
        max_file_bytes,
        docling: None,
    }
}

fn docs_root(fixture: &common::Fixture) -> RootConfig {
    RootConfig {
        name: "docs".to_string(),
        path: fixture.root(),
    }
}

/// The same root under a name the sync tests' blacklist does not hide:
/// `common::Fixture` puts the root below a directory called `home`, and the
/// blacklist takes a directory of any name before the walk enters it.
fn home_root(fixture: &common::Fixture) -> RootConfig {
    RootConfig {
        name: "home".to_string(),
        path: fixture.root(),
    }
}

/// Registers and approves one source per root, then stores the state the
/// Rinnsal keeps for them.
async fn approved_state(ts: &TestHausteich, roots: &[RootConfig]) -> RinnsalState {
    let proposed: Vec<ProposedSource> = roots
        .iter()
        .map(|root| ProposedSource {
            name: format!("laptop {}", root.name),
            kind: "file".to_string(),
        })
        .collect();
    let registration = ts
        .client
        .register("folder-laptop", &proposed)
        .await
        .expect("register");
    let approved: Vec<(String, &str)> = roots
        .iter()
        .map(|root| (format!("laptop {}", root.name), "file"))
        .collect();
    let approved_refs: Vec<(&str, &str)> = approved
        .iter()
        .map(|(name, kind)| (name.as_str(), *kind))
        .collect();
    ts.decide_registration(&registration.registration_id, "approve", &approved_refs)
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
    assert_eq!(sources.len(), roots.len());
    let stored = roots
        .iter()
        .zip(sources)
        .map(|(root, source)| StoredSource {
            root: root.name.clone(),
            root_path: root.path.to_string_lossy().into_owned(),
            id: source.id,
            name: source.name,
            kind: source.kind,
            token: source.token,
        })
        .collect();
    RinnsalState {
        rinnsal_name: "folder-laptop".to_string(),
        sources: stored,
    }
}

async fn pond_ids(ts: &TestHausteich, source_id: &str) -> Vec<String> {
    let mut ids: Vec<String> = ts
        .client
        .list_all_items(source_id)
        .await
        .expect("list items")
        .into_iter()
        .map(|item: ItemSummary| item.id)
        .collect();
    ids.sort();
    ids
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

async fn put_item(
    ts: &TestHausteich,
    source: &StoredSource,
    item_id: &str,
    payload: &ItemPayload,
) {
    let put = ts
        .client
        .put_item(&source.id, item_id, &source.token, payload)
        .await
        .expect("stored item");
    assert!(matches!(put.status, 200 | 201), "{}", put.text());
}

/// An item stored by hand: an archive or one of its members (#95).
fn fake(title: &str) -> ItemPayload {
    ItemPayload {
        version: "stored-v".to_string(),
        format: "text/plain".to_string(),
        text: format!("stored {title}"),
        title: Some(title.to_string()),
        ..ItemPayload::default()
    }
}

/// The fields a folder item carries (REQ-43): `size` and `modified`.
fn fields(size: u64, modified: i64) -> Map<String, Value> {
    let mut fields = Map::new();
    fields.insert("size".to_string(), json!(size));
    fields.insert("modified".to_string(), json!(modified));
    fields
}

// TC-124: a new blacklist entry, a new skip-name, a lower size limit and a file
// that is gone each take their stored item on the next sync, and every file
// stays on disk. Taking the exclusions out again delivers the files once more.
#[tokio::test]
async fn tc_124_a_narrowed_config_deletes_the_items_it_no_longer_delivers() {
    let ts = TestHausteich::start().await;
    let fixture = common::Fixture::new();
    let archived = fixture.write("archived/readme.txt", "an archived page");
    let secret = fixture.write("id_rsa", "a key");
    // Thirty bytes: over a cap of twenty-four, under the wide cap.
    let grows = fixture.write("grows.txt", "a file that grows past the cap");
    let removed = fixture.write("removed.txt", "removed later");
    fixture.write("kept.txt", "kept all along");

    let roots = vec![docs_root(&fixture)];
    let state = approved_state(&ts, &roots).await;
    let source = state.sources[0].clone();
    let state_file = ts.dir.path().join("s.json");

    // Everything is delivered under the wide config.
    let wide = Rinnsal::new(config_for(
        &ts,
        state_file.clone(),
        roots.clone(),
        vec![],
        vec![],
        1024,
    ))
    .expect("rinnsal");
    let first = wide.sync_once(&state).await.expect("first sync");
    assert_eq!(first.roots[0].delivered, 5);
    assert_eq!(
        pond_ids(&ts, &source.id).await,
        vec![
            "archived/readme.txt",
            "grows.txt",
            "id_rsa",
            "kept.txt",
            "removed.txt"
        ]
    );

    // The config narrows: `archived` is blacklisted, `id_rsa` is a skip name,
    // the cap drops below `grows.txt`, and one file leaves the disk. The cap
    // stays above `kept.txt` and `archived/readme.txt`, which only the
    // blacklist keeps out.
    std::fs::remove_file(&removed).expect("remove from disk");
    let narrow = Rinnsal::new(config_for(
        &ts,
        state_file.clone(),
        roots.clone(),
        vec!["archived"],
        vec!["id_rsa"],
        24,
    ))
    .expect("rinnsal");
    // The blacklist keeps `archived` out of the walk, so its item is the one the
    // walk did not see; the other rules show in the ids the walk did see.
    let second = narrow.sync_once(&state).await.expect("second sync");
    assert_eq!(second.roots[0].deleted, 4, "{:?}", second.roots[0]);
    assert_eq!(
        pond_ids(&ts, &source.id).await,
        vec!["kept.txt"],
        "only the file the rules still deliver is stored"
    );
    // The file stays on disk (REQ-124).
    assert!(archived.exists(), "a blacklisted file stays on disk");
    assert!(secret.exists(), "a skipped file stays on disk");
    assert!(grows.exists(), "a file over the cap stays on disk");

    // The exclusions are taken out again: the next sync delivers the files that
    // are still there, the removed one is not back.
    let restored = Rinnsal::new(config_for(
        &ts,
        state_file.clone(),
        roots.clone(),
        vec![],
        vec![],
        1024,
    ))
    .expect("rinnsal");
    let third = restored.sync_once(&state).await.expect("third sync");
    assert_eq!(third.roots[0].delivered, 3);
    assert_eq!(
        pond_ids(&ts, &source.id).await,
        vec!["archived/readme.txt", "grows.txt", "id_rsa", "kept.txt"]
    );
}

// TC-124: a root taken out of the config keeps its source registered; the
// Rinnsal still walks that source's root and deletes its items with the token
// it holds, while the sources of the roots still configured stay as they are.
// The owner revokes the source, and its token is refused from then on.
#[tokio::test]
async fn tc_124_a_removed_root_leaves_its_source_and_its_deletions() {
    let ts = TestHausteich::start().await;
    let fixture = common::Fixture::new();
    fixture.write("docs-note.txt", "under the docs root");
    let other = fixture.base().join("media");
    fixture.write_at(&other, "clip.txt", "under the media root");

    let roots = vec![
        docs_root(&fixture),
        RootConfig {
            name: "media".to_string(),
            path: other.clone(),
        },
    ];
    let state = approved_state(&ts, &roots).await;
    let docs = state.sources[0].clone();
    let media = state.sources[1].clone();
    let state_file = ts.dir.path().join("s.json");
    state.save(&state_file).expect("state saved");

    Rinnsal::new(config_for(
        &ts,
        state_file.clone(),
        roots.clone(),
        vec![],
        vec![],
        1024,
    ))
    .expect("rinnsal")
    .sync_once(&state)
    .await
    .expect("first sync");
    assert_eq!(pond_ids(&ts, &media.id).await, vec!["clip.txt"]);

    // The config now names only `docs`. The state still holds `media`, so the
    // Rinnsal serves it and syncs it under the current rules.
    let without_media = Rinnsal::new(config_for(
        &ts,
        state_file.clone(),
        vec![docs_root(&fixture)],
        vec![],
        vec![],
        1024,
    ))
    .expect("rinnsal");
    let report = without_media.sync_once(&state).await.expect("second sync");
    assert_eq!(report.roots.len(), 2, "the stored source is still served");
    assert!(
        report.roots.iter().any(|root| root.source_id == media.id),
        "the removed root's source is synced from the state"
    );
    assert!(
        without_media
            .config()
            .roots
            .iter()
            .all(|root| root.name != "media"),
        "the config no longer names the root"
    );

    // The file under the removed root leaves the disk: the Rinnsal deletes its
    // item with the token in the state.
    std::fs::remove_file(other.join("clip.txt")).expect("remove from disk");
    without_media.sync_once(&state).await.expect("third sync");
    assert!(
        pond_ids(&ts, &media.id).await.is_empty(),
        "the removed root's items are deleted with the stored token"
    );
    assert_eq!(pond_ids(&ts, &docs.id).await, vec!["docs-note.txt"]);

    // The owner revokes the source: it leaves the pond, and the state file still
    // names it until the Rinnsal is started again.
    let response = ts
        .client
        .post_form(&format!("/admin/sources/{}/revoke", media.id), &[])
        .await
        .expect("revoke");
    assert_eq!(response.status, 303, "the admin form redirects");
    // The token the state holds is refused from now on.
    let refused = ts.client.list_all_items(&media.id).await;
    assert!(refused.is_err(), "the revoked source is gone");
    // The state file still names the source until the Rinnsal is started again.
    let stored = RinnsalState::load(&state_file)
        .expect("state loads")
        .expect("state exists");
    assert!(stored.sources.iter().any(|source| source.id == media.id));
}

// TC-124: deleting a stored archive item removes its members (REQ-23), so the
// reconcile needs only the archive's id; a member no walk sees is not deleted on
// its own, or the archive's item would fail to be stored the next sync.
#[tokio::test]
async fn tc_124_deleting_a_stored_archive_takes_its_members() {
    let ts = TestHausteich::start().await;
    let fixture = common::Fixture::new();
    fixture.write("archived/bundle.tar", "a whole file claim");
    fixture.write("kept.txt", "kept all along");
    let roots = vec![home_root(&fixture)];
    let state = approved_state(&ts, &roots).await;
    let source = state.sources[0].clone();
    let state_file = ts.dir.path().join("s.json");

    // The archive item, as the folder archive delivery (#95) leaves one: a
    // `.tar` is no item, so a sync deletes it; its stored size and time say
    // that syncs delivered it in an earlier pass.
    let mut archive = fake("bundle.tar");
    archive.fields = fields(17, 0);
    put_item(&ts, &source, "archived/bundle.tar", &archive).await;
    // Its member names the archive as `parent`.
    let mut member = fake("member.txt");
    member.role = Some("attachment".to_string());
    member.parent = Some("archived/bundle.tar".to_string());
    put_item(&ts, &source, "archived/bundle.tar!member.txt", &member).await;
    let parent = item(&ts, &source.id, "archived/bundle.tar").await;
    assert_eq!(parent["title"], json!("bundle.tar"));

    let narrow = Rinnsal::new(config_for(
        &ts,
        state_file.clone(),
        roots.clone(),
        vec!["archived"],
        vec![],
        1024,
    ))
    .expect("rinnsal");
    let report = narrow.sync_once(&state).await.expect("sync");
    assert_eq!(report.roots[0].delivered, 1, "kept.txt is delivered");
    // The server removes the member with the archive, so the Rinnsal deletes
    // the archive's id, and an id no walk sees besides it is left alone.
    assert_eq!(
        report.roots[0].deleted, 2,
        "the archive and the member the walk cannot see: {:?}",
        report.roots[0]
    );
    assert_eq!(
        pond_ids(&ts, &source.id).await,
        vec!["kept.txt"],
        "the archive's member went with the archive (REQ-23)"
    );
    assert!(
        fixture.root().join("archived/bundle.tar").exists(),
        "the archive stays on disk"
    );
}
