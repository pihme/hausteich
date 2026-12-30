//! TC-123, TC-110, TC-125: one folder archive file opened one level, its member
//! typing, the folder member limit, and the listing shape.

mod common;

use std::io::Write;
use std::path::PathBuf;

use common::TestHausteich;
use hausteich_client::{ItemSummary, ProposedSource};
use hausteich_rinnsal_folder::archive;
use hausteich_rinnsal_folder::config::{RinnsalConfig, RootConfig};
use hausteich_rinnsal_folder::rinnsal::Rinnsal;
use hausteich_rinnsal_folder::state::{RinnsalState, StoredSource};
use serde_json::{json, Value};

fn config(ts: &TestHausteich, state_file: PathBuf, fixture: &common::Fixture) -> RinnsalConfig {
    RinnsalConfig {
        computer_name: "laptop".to_string(),
        server_url: ts.base_url(),
        fingerprint: ts.fingerprint(),
        state_file,
        poll_interval_ms: 10,
        sync_interval_secs: 300,
        roots: vec![RootConfig {
            name: "docs".to_string(),
            path: fixture.root(),
        }],
        blacklist: Vec::new(),
        skip_names: Vec::new(),
        // Small, so a member can be over it without 25 MB on disk.
        max_file_bytes: 64,
        docling: None,
    }
}

async fn approved_source(ts: &TestHausteich) -> StoredSource {
    let registration = ts
        .client
        .register(
            "folder-laptop",
            &[ProposedSource {
                name: "laptop docs".to_string(),
                kind: "file".to_string(),
            }],
        )
        .await
        .expect("register");
    ts.decide_registration(
        &registration.registration_id,
        "approve",
        &[("laptop docs", "file")],
    )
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
    let source = sources.into_iter().next().expect("one source");
    StoredSource {
        root: "docs".to_string(),
        root_path: String::new(),
        id: source.id,
        name: source.name,
        kind: source.kind,
        token: source.token,
    }
}

fn state_for(source: StoredSource) -> RinnsalState {
    RinnsalState {
        rinnsal_name: "folder-laptop".to_string(),
        sources: vec![source],
    }
}

async fn pond(ts: &TestHausteich, source_id: &str) -> Vec<String> {
    let items: Vec<ItemSummary> = ts
        .client
        .list_all_items(source_id)
        .await
        .expect("list items");
    items.into_iter().map(|item| item.id).collect()
}

/// One item's full JSON, by id.
async fn item(ts: &TestHausteich, source_id: &str, item_id: &str) -> Value {
    let mut encoded = String::new();
    for byte in item_id.bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                encoded.push(byte as char)
            }
            other => encoded.push_str(&format!("%{other:02X}")),
        }
    }
    let response = ts
        .client
        .get(&format!("/v1/sources/{source_id}/items/{encoded}"))
        .await
        .expect("item read");
    assert_eq!(response.status, 200, "item {item_id} exists");
    response.json().expect("item JSON")
}

/// A zip with one member per pair, in the given order.
fn zip(members: &[(&str, &[u8])]) -> Vec<u8> {
    let mut writer = zip::ZipWriter::new(std::io::Cursor::new(Vec::new()));
    for (name, data) in members {
        writer
            .start_file::<_, ()>(*name, zip::write::SimpleFileOptions::default())
            .expect("zip member");
        writer.write_all(data).expect("zip bytes");
    }
    writer.finish().expect("zip done").into_inner()
}

/// A tar with one member per pair, in the given order.
fn tar(members: &[(&str, &[u8])]) -> Vec<u8> {
    let mut builder = tar::Builder::new(Vec::new());
    for (name, data) in members {
        let mut header = tar::Header::new_gnu();
        header.set_size(data.len() as u64);
        header.set_mode(0o644);
        header.set_cksum();
        builder
            .append_data(&mut header, *name, *data)
            .expect("tar member");
    }
    builder.into_inner().expect("tar bytes")
}

// TC-123, TC-110, REQ-23: an archive is an item above `max_file_bytes`, its
// text is the member paths one per line with `fields.attachments`, a text
// member is delivered as a loose file under it with the copied metadata, and an
// image, an oversized member, a nested archive and a mail file stay listed
// only. An unchanged archive is not opened again, and deleting it removes the
// members.
#[tokio::test]
async fn tc_123_a_folder_archive_is_an_item_and_its_text_members_are_delivered() {
    let ts = TestHausteich::start().await;
    let fixture = common::Fixture::new();
    let nested = zip(&[("inner.txt", b"inner\n")]);
    let big = vec![b'x'; 100];
    let archive = tar(&[
        ("notes/a.txt", b"the first note\n"),
        ("photo.png", b"\x89PNG not really\n"),
        ("big.log", &big),
        ("inner.zip", &nested),
        ("mail/letter.eml", b"Subject: hi\n\nbody\n"),
        ("Journal.MD", b"# j\n"),
    ]);
    assert!(archive.len() as u64 > 64, "the archive is above the cap");
    let path = fixture.write("bundles/notes.tar", &archive);
    fixture.set_modified(&path, 1_600_000_000);

    let source = approved_source(&ts).await;
    let state = state_for(source.clone());
    let rinnsal =
        Rinnsal::new(config(&ts, fixture.base().join("s.json"), &fixture)).expect("rinnsal");
    let report = rinnsal.sync_once(&state).await.expect("sync");
    // The walk sees one file, the archive, so one delivery; its two delivered
    // members are put under it.
    assert_eq!(report.roots[0].delivered, 1, "the archive is one item");

    let mut ids = pond(&ts, &source.id).await;
    ids.sort();
    assert_eq!(
        ids,
        vec![
            "bundles/notes.tar",
            "bundles/notes.tar/Journal.MD",
            "bundles/notes.tar/notes/a.txt",
        ],
        "the image, the oversized member, the nested archive and the mail file stay listed"
    );

    let archive_item = item(&ts, &source.id, "bundles/notes.tar").await;
    assert_eq!(archive_item["format"], json!("text/plain"));
    assert_eq!(
        archive_item["text"],
        json!("notes/a.txt\nphoto.png\nbig.log\ninner.zip\nmail/letter.eml\nJournal.MD\n")
    );
    let attachments = archive_item["fields"]["attachments"]
        .as_array()
        .expect("attachments");
    assert_eq!(
        attachments
            .iter()
            .map(|entry| entry["name"].clone())
            .collect::<Vec<_>>(),
        vec![
            json!("notes/a.txt"),
            json!("photo.png"),
            json!("big.log"),
            json!("inner.zip"),
            json!("mail/letter.eml"),
            json!("Journal.MD"),
        ],
        "every member stays in the listing"
    );
    assert_eq!(
        attachments[0]["id"],
        json!("bundles/notes.tar/notes/a.txt"),
        "a listing id is the archive path, /, and the member path"
    );

    let member = item(&ts, &source.id, "bundles/notes.tar/notes/a.txt").await;
    assert_eq!(member["parent"], json!("bundles/notes.tar"));
    assert_eq!(member["role"], json!("attachment"));
    assert_eq!(member["title"], json!("notes/a.txt"));
    assert_eq!(member["text"], json!("the first note\n"));
    for copied in ["container", "author", "date", "tags", "privacy"] {
        assert_eq!(
            member[copied], archive_item[copied],
            "the member copies the archive's {copied}"
        );
    }
    assert_eq!(
        member["content_hash"],
        json!(hausteich_rinnsal::hash::sha256_hex(b"the first note\n"))
    );
    let upper = item(&ts, &source.id, "bundles/notes.tar/Journal.MD").await;
    assert_eq!(
        upper["format"],
        json!("text/markdown"),
        "typed by extension"
    );

    // REQ-43: an archive the pond holds as it is is not read again. Its members
    // are descendants, so the reconcile leaves them alone (REQ-23, REQ-124).
    // REQ-124: the member set follows the archive file. A re-zipped archive
    // that drops one text member and changes another leaves neither the
    // dropped member's item nor the changed member's old text behind.
    let rezipped = tar(&[
        ("notes/a.txt", b"the first note, edited\n"),
        ("photo.png", b"\x89PNG not really\n"),
        ("big.log", &big),
        ("inner.zip", &nested),
        ("mail/letter.eml", b"Subject: hi\n\nbody\n"),
    ]);
    let path = fixture.write("bundles/notes.tar", &rezipped);
    fixture.set_modified(&path, 1_600_000_100);
    rinnsal.sync_once(&state).await.expect("re-zipped sync");
    let mut ids = pond(&ts, &source.id).await;
    ids.sort();
    assert_eq!(
        ids,
        vec!["bundles/notes.tar", "bundles/notes.tar/notes/a.txt"],
        "the dropped member's item is gone and the kept member stays"
    );
    let edited = item(&ts, &source.id, "bundles/notes.tar/notes/a.txt").await;
    assert_eq!(edited["text"], json!("the first note, edited\n"));
    assert_eq!(
        item(&ts, &source.id, "bundles/notes.tar").await["text"],
        json!("notes/a.txt\nphoto.png\nbig.log\ninner.zip\nmail/letter.eml\n")
    );

    let again = rinnsal.sync_once(&state).await.expect("second sync");
    assert_eq!(again.roots[0].delivered, 0, "nothing is delivered again");
    assert_eq!(again.roots[0].unchanged, 1, "the archive is not read");
    assert_eq!(
        again.roots[0].deleted, 0,
        "a member is not a file the walk missed"
    );

    let response = ts
        .client
        .delete_item(&source.id, "bundles/notes.tar", &source.token)
        .await
        .expect("delete");
    assert_eq!(response.status, 204);
    assert!(
        pond(&ts, &source.id).await.is_empty(),
        "deleting the archive removes its members (REQ-23)"
    );
}

// TC-123, TC-110: a `.tar.gz` is one archive file opened one level, a member
// over `max_file_bytes` stays listed and is not delivered, and an unreadable
// file is delivered with an empty listing.
#[tokio::test]
async fn tc_123_the_member_limit_is_the_file_cap_and_a_bad_archive_lists_nothing() {
    let ts = TestHausteich::start().await;
    let fixture = common::Fixture::new();
    let inner = tar(&[("small.txt", b"ok\n"), ("big.txt", &[b'y'; 100])]);
    let mut encoder = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
    encoder.write_all(&inner).expect("gzip bytes");
    fixture.write("logs.tar.gz", encoder.finish().expect("gzip"));
    fixture.write("broken.zip", b"not a zip at all");

    let source = approved_source(&ts).await;
    let state = state_for(source.clone());
    let rinnsal =
        Rinnsal::new(config(&ts, fixture.base().join("s.json"), &fixture)).expect("rinnsal");
    rinnsal.sync_once(&state).await.expect("sync");

    let mut ids = pond(&ts, &source.id).await;
    ids.sort();
    assert_eq!(
        ids,
        vec!["broken.zip", "logs.tar.gz", "logs.tar.gz/small.txt"]
    );
    let gz = item(&ts, &source.id, "logs.tar.gz").await;
    assert_eq!(
        gz["fields"]["attachments"].as_array().unwrap().len(),
        2,
        "the oversized member stays in the listing"
    );
    assert_eq!(gz["text"], json!("small.txt\nbig.txt\n"));
    let broken = item(&ts, &source.id, "broken.zip").await;
    assert_eq!(
        broken["text"],
        json!(""),
        "an unreadable archive lists nothing"
    );
    assert_eq!(broken["fields"]["attachments"], json!([]));
}

// TC-123: text members are typed by extension, an image, a nested archive and
// a mail file stay listed, and the text is the member paths one per line.
#[test]
fn tc_123_members_are_typed_as_loose_files_and_listed_in_order() {
    let nested = zip(&[("inner.txt", b"inner\n")]);
    let members = archive::open(
        hausteich_rinnsal::ArchiveKind::Zip,
        &zip(&[
            ("a.txt", b"alpha\n"),
            ("b.md", b"# beta\n"),
            ("c.png", b"\x89PNG"),
            ("d.zip", &nested),
            ("e.eml", b"Subject: x\n\nbody\n"),
            ("f.unknownext", b"?"),
            ("g.docx", b"PK.."),
            ("h", b"no extension, no NUL\n"),
            ("empty.txt", b""),
        ]),
        64,
    );
    assert_eq!(
        deliverable(&members),
        vec![("a.txt", Some("text/plain")), ("b.md", Some("text/markdown")), ("h", Some("text/plain"))],
        "an image, a nested archive, a mail file, an unknown type, a document and an empty text member stay listed"
    );
    assert_eq!(
        archive::listing_text(&members),
        "a.txt\nb.md\nc.png\nd.zip\ne.eml\nf.unknownext\ng.docx\nh\nempty.txt\n"
    );
    assert_eq!(
        archive::member_id("dir/a.zip", "x/y.txt"),
        "dir/a.zip/x/y.txt"
    );
}

/// The members that become items, with their format.
fn deliverable(members: &[archive::OpenedMember]) -> Vec<(&str, Option<&'static str>)> {
    members
        .iter()
        .filter(|member| member.is_delivered())
        .map(|member| (member.name.as_str(), member.format))
        .collect()
}
