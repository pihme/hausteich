//! The comparison with the pond list, shared by every Rinnsal.
//!
//! TC-126: the IMAP, folder and paperless-ngx Rinnsale call one comparison with
//! the pond's item list, and each keeps only the walk of its own sources. The
//! listing here is Hausteich's answer to `GET .../items`; what each source knows
//! about one listed part is what that Rinnsal hands in.

use std::collections::BTreeMap;

use hausteich_client::{ItemPayload, ItemSummary};
use hausteich_rinnsal::pond::{gone, ListedPart, Match, Pond};
use serde_json::{json, Map};

/// One stored item as the list route returns it: every stored attribute except
/// `text` and `format`.
fn stored(
    id: &str,
    version: &str,
    hash: Option<&str>,
    parent: Option<&str>,
    fields: serde_json::Value,
) -> ItemSummary {
    let payload: ItemPayload = serde_json::from_value(json!({
        "version": version,
        "format": "text/plain",
        "text": "",
        "title": id,
        "parent": parent,
        "content_hash": hash,
        "fields": fields,
    }))
    .expect("a stored item payload");
    ItemSummary {
        id: id.to_string(),
        version: payload.version,
        title: payload.title,
        author: payload.author,
        date: payload.date,
        container: payload.container,
        tags: payload.tags,
        privacy: payload.privacy,
        role: payload.role,
        parent: payload.parent,
        locator: payload.locator,
        content_hash: payload.content_hash,
        fields: payload.fields,
    }
}

fn listing(items: Vec<ItemSummary>) -> Pond {
    Pond::from_listing(items)
}

/// The part a folder file is before its bytes are read: the stored `size` and
/// `modified` (REQ-43).
fn metadata_part(id: &str, size: u64, modified: i64) -> ListedPart {
    let mut fields = Map::new();
    fields.insert("size".to_string(), json!(size));
    fields.insert("modified".to_string(), json!(modified));
    ListedPart {
        id: id.to_string(),
        version: String::new(),
        content_hash: None,
        fields,
    }
}

/// TC-126: a stored folder file with the same size and modification time is
/// current without its bytes being read; a rewritten file is changed.
#[test]
fn tc_126_a_folder_file_is_compared_on_its_size_and_modified_time() {
    let pond = listing(vec![stored(
        "docs/report.pdf",
        "sha-a",
        Some("sha-a"),
        None,
        json!({"size": 1200, "modified": 1_700}),
    )]);
    assert_eq!(
        pond.fields_match(&metadata_part("docs/report.pdf", 1200, 1_700)),
        Match::Current
    );
    assert_eq!(
        pond.fields_match(&metadata_part("docs/report.pdf", 1200, 1_701)),
        Match::Changed
    );
    assert_eq!(
        pond.fields_match(&metadata_part("docs/other.pdf", 1200, 1_700)),
        Match::Absent
    );
}

/// TC-126: for a message, whose version is the folder, the version alone is
/// the comparison.
#[test]
fn tc_126_a_message_is_compared_on_its_folder_version() {
    let pond = listing(vec![stored("msg-1", "v2-a", None, None, json!({}))]);
    assert_eq!(
        pond.bytes_match(&ListedPart::new("msg-1", "v2-a")),
        Match::HashMissing,
        "the version matches; the shared rule says so apart from a hash the item would carry"
    );
    assert_eq!(
        pond.bytes_match(&ListedPart::new("msg-1", "v2-b")),
        Match::Changed
    );
    assert_eq!(
        pond.bytes_match(&ListedPart::new("msg-2", "v2-a")),
        Match::Absent
    );
    let hashed = listing(vec![stored("msg-1", "v2-a", Some("sha"), None, json!({}))]);
    assert_eq!(
        hashed.bytes_match(&ListedPart::new("msg-1", "v2-a")),
        Match::Current
    );
}

/// TC-126: a stored item whose bytes are stored but whose hash is not is set
/// apart, so the Rinnsal patches the hash instead of delivering again
/// (REQ-120).
#[test]
fn tc_126_a_stored_item_without_its_hash_is_not_current() {
    // A paperless document: the version is the entry's `modified`, not its hash,
    // so the hash is stored separately.
    let unhashed = listing(vec![stored("42", "2026-12-01", None, None, json!({}))]);
    let mut part = ListedPart::new("42", "2026-12-01");
    part.content_hash = Some("sha-42".to_string());
    assert_eq!(unhashed.bytes_match(&part), Match::HashMissing);

    let hashed = listing(vec![stored(
        "42",
        "2026-12-01",
        Some("sha-42"),
        None,
        json!({}),
    )]);
    assert_eq!(hashed.bytes_match(&part), Match::Current);
    let other = ListedPart {
        content_hash: Some("sha-other".to_string()),
        ..part
    };
    assert_eq!(hashed.bytes_match(&other), Match::Changed);
}

/// TC-126: the stored ids the walk no longer keeps are the ones to delete; an
/// id the source's own listing still holds is named `true` and stays.
#[test]
fn tc_126_the_stored_ids_the_walk_no_longer_keeps_are_the_gone_ones() {
    let pond = listing(vec![
        stored("kept", "v", None, None, json!({})),
        stored("kept/member", "v", None, Some("kept"), json!({})),
        stored("gone", "v", None, None, json!({})),
        stored("unseen", "v", None, None, json!({})),
    ]);
    let seen: BTreeMap<String, bool> = BTreeMap::from([
        ("kept".to_string(), true),
        ("kept/member".to_string(), true),
        ("gone".to_string(), false),
    ]);
    assert_eq!(
        gone(&pond, &seen),
        vec!["gone".to_string(), "unseen".to_string()],
        "a kept part and the member it still holds stay; a kept-out part goes; a part the walk did not look at is gone"
    );
}

/// TC-126: removing the archive of a member that no listing names, as a
/// blacklisted directory does, reports both ids: the server removes the member
/// with its archive, and says so (TC-124).
#[test]
fn tc_126_a_member_of_a_kept_out_archive_is_reported_with_it() {
    let pond = listing(vec![
        stored("archived/bundle.tar", "v", None, None, json!({})),
        stored(
            "archived/bundle.tar!member.txt",
            "v",
            None,
            Some("archived/bundle.tar"),
            json!({}),
        ),
    ]);
    let seen: BTreeMap<String, bool> = BTreeMap::from([
        ("archived/bundle.tar".to_string(), false),
        ("archived/bundle.tar!member.txt".to_string(), false),
    ]);
    assert_eq!(
        gone(&pond, &seen),
        vec![
            "archived/bundle.tar".to_string(),
            "archived/bundle.tar!member.txt".to_string()
        ]
    );
}
