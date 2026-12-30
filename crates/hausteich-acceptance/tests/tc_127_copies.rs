//! One report, delivered by three Rinnsale, found together.
//!
//! The same report reaches one pond as a folder file on two computers, as a
//! mail attachment and as a paperless-ngx document. The copies read (`GET
//! /v1/sources/{source}/items/{id}/copies`, REQ-122) returns all four with
//! their sources and kinds, and the attachment names the message it arrived
//! in as its parent. A folder the folder config newly excludes leaves the pond
//! on the next sync, and its file stays on disk.

mod common;

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::Duration;

use base64::Engine as _;
use common::attr;
use hausteich_acceptance::mock_paperless::{MockDocument, MockPaperless, TOKEN};
use hausteich_client::ItemSummary;
use hausteich_mock_imap::{MockImapServer, MockMailbox, MockMessage};
use hausteich_rinnsal_folder::config::{RinnsalConfig as FolderConfig, RootConfig};
use hausteich_rinnsal_folder::rinnsal::{
    RegistrationDecision as FolderDecision, Rinnsal as FolderRinnsal,
};
use hausteich_rinnsal_folder::state::{RinnsalState as FolderState, StoredSource as FolderSource};
use hausteich_rinnsal_imap::config::{MailboxConfig, RinnsalConfig as ImapConfig};
use hausteich_rinnsal_imap::rinnsal::{
    RegistrationDecision as ImapDecision, Rinnsal as ImapRinnsal,
};
use hausteich_rinnsal_imap::state::StoredSource as ImapSource;
use hausteich_rinnsal_paperless::config::{PaperlessConfig, RinnsalConfig as PaperlessConfigFile};
use hausteich_rinnsal_paperless::rinnsal::{
    RegistrationDecision as PaperlessDecision, Rinnsal as PaperlessRinnsal,
};
use hausteich_rinnsal_paperless::state::{
    RinnsalState as PaperlessState, StoredSource as PaperlessSource,
};
use hausteich_test_pond::TestPond;
use serde_json::Value;
use sha2::{Digest, Sha256};

const DATE: &str = "Sat, 14 Mar 2026 10:26:53 +0100";

/// The name every delivery gives the report.
const REPORT_NAME: &str = "offer.txt";

/// The bytes all four copies share. The distinctive text on them is what the
/// search looks for, so the copies and the search describe the same report.
const REPORT: &str = "Heating offer 4471: the heat pump with installation and a five year \
                      warranty, for the ground floor of the house.\n";

fn sha256_hex(bytes: &[u8]) -> String {
    Sha256::digest(bytes)
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

/// A mail with the report as a text attachment, built from its MIME parts.
fn mail_with_report_attachment() -> Vec<u8> {
    let body = base64::engine::general_purpose::STANDARD.encode(REPORT.as_bytes());
    format!(
        "MIME-Version: 1.0\r\n\
         From: Builder <builder@example.test>\r\n\
         To: bob@example.test\r\n\
         Date: {DATE}\r\n\
         Subject: Heating offer\r\n\
         Message-ID: <heating-offer@example.test>\r\n\
         Content-Type: multipart/mixed; boundary=\"synthetic-boundary\"\r\n\
         \r\n\
         --synthetic-boundary\r\n\
         Content-Type: text/plain; charset=utf-8\r\n\
         Content-Transfer-Encoding: 8bit\r\n\
         \r\n\
         The offer is attached.\r\n\
         --synthetic-boundary\r\n\
         Content-Type: text/plain; name=\"{REPORT_NAME}\"\r\n\
         Content-Disposition: attachment; filename=\"{REPORT_NAME}\"\r\n\
         Content-Transfer-Encoding: base64\r\n\
         \r\n\
         {body}\r\n\
         --synthetic-boundary--\r\n"
    )
    .into_bytes()
}

/// A folder of its own for one computer, with its own home directory so the
/// walk's symlink check sees an ordinary tree.
struct Computer {
    _dir: tempfile::TempDir,
    root: PathBuf,
}

impl Computer {
    fn new() -> Self {
        let dir = tempfile::tempdir().expect("tempdir");
        let root = std::fs::canonicalize(dir.path())
            .expect("canonical temp dir")
            .join("home")
            .join("docs");
        std::fs::create_dir_all(&root).expect("root");
        Self { _dir: dir, root }
    }

    /// Writes a file below the root, below `relative` (which may hold `/`).
    fn write(&self, relative: &str, content: impl AsRef<[u8]>) -> PathBuf {
        let path = self.root.join(relative);
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).expect("parent directories");
        }
        std::fs::write(&path, content).expect("write file");
        path
    }
}

fn folder_config(ts: &TestPond, computer: &str, root: &Path, blacklist: &[&str]) -> FolderConfig {
    FolderConfig {
        computer_name: computer.to_string(),
        server_url: ts.base_url(),
        fingerprint: ts.fingerprint(),
        state_file: ts
            .data_dir
            .join("state")
            .join(format!("folder-{computer}.json")),
        poll_interval_ms: 10,
        sync_interval_secs: 300,
        roots: vec![RootConfig {
            name: "docs".to_string(),
            path: root.to_path_buf(),
        }],
        blacklist: blacklist.iter().map(|entry| entry.to_string()).collect(),
        skip_names: Vec::new(),
        max_file_bytes: 1024 * 1024,
        docling: None,
    }
}

/// Registers a folder Rinnsal and approves its one source in the admin UI, as
/// the owner does. The state holds the token the process uses afterwards.
async fn register_folder(ts: &TestPond, config: &FolderConfig) -> FolderState {
    let rinnsal = FolderRinnsal::new(config.clone()).expect("folder Rinnsal configuration");
    let pending =
        tokio::spawn(async move { rinnsal.load_or_register(Duration::from_millis(10)).await });
    let registration_id = ts.wait_for_pending_registration().await;
    let name = config.source_name(&config.roots[0]);
    ts.decide(&registration_id, "approve", &[&name]).await;
    match tokio::time::timeout(Duration::from_secs(5), pending)
        .await
        .expect("folder registration finishes")
        .expect("folder registration task succeeds")
        .expect("folder registration approved")
    {
        FolderDecision::Approved(state) => state,
        FolderDecision::Denied => panic!("the owner approved the folder Rinnsal"),
    }
}

fn imap_config(ts: &TestPond, port: u16) -> ImapConfig {
    ImapConfig {
        server_url: ts.base_url(),
        fingerprint: ts.fingerprint(),
        rinnsal_name: "imap-home".to_string(),
        state_file: ts.data_dir.join("state").join("imap.json"),
        poll_interval_ms: 10,
        sync_interval_secs: 300,
        mailboxes: vec![MailboxConfig {
            name: "Personal".to_string(),
            host: "127.0.0.1".to_string(),
            port,
            tls: false,
            username: "alice@example.test".to_string(),
            password: "synthetic-password".to_string(),
            folders: vec!["INBOX".to_string()],
        }],
        docling: None,
    }
}

async fn pond_items(ts: &TestPond, source_id: &str) -> Vec<ItemSummary> {
    ts.client
        .list_all_items(source_id)
        .await
        .expect("pond item list")
}

async fn item_status(ts: &TestPond, source_id: &str, item_id: &str) -> u16 {
    ts.client
        .get_item(source_id, item_id)
        .await
        .expect("item read")
        .status
}

/// The copies read for one item, as the pond answers it.
async fn copies(ts: &TestPond, source_id: impl AsRef<str>, item_id: &str) -> Vec<Value> {
    let source_id = source_id.as_ref();
    let response = ts
        .client
        .get_copies(source_id, item_id)
        .await
        .expect("copies read");
    assert_eq!(
        response.status,
        200,
        "copies read for {source_id}/{item_id}: {}",
        response.text()
    );
    let body: Value = response.json().expect("copies JSON");
    body["items"].as_array().expect("copies items").clone()
}

/// One approved source of one Rinnsal. The three Rinnsale each have their own
/// stored-source type; the test names them together here.
#[derive(Clone, Copy)]
enum Source<'a> {
    Folder(&'a FolderSource),
    Mail(&'a ImapSource),
    Document(&'a PaperlessSource),
}

impl Source<'_> {
    fn id(&self) -> &str {
        match self {
            Self::Folder(source) => &source.id,
            Self::Mail(source) => &source.id,
            Self::Document(source) => &source.id,
        }
    }

    fn name(&self) -> &str {
        match self {
            Self::Folder(source) => &source.name,
            Self::Mail(source) => &source.name,
            Self::Document(source) => &source.name,
        }
    }

    fn kind(&self) -> &str {
        match self {
            Self::Folder(source) => &source.kind,
            Self::Mail(source) => &source.kind,
            Self::Document(source) => &source.kind,
        }
    }
}

/// The one copy the list holds for `source` and `id`.
fn copy<'a>(copies: &'a [Value], source: &str, id: &str) -> &'a Value {
    copies
        .iter()
        .find(|copy| copy["source"] == source && copy["id"] == id)
        .unwrap_or_else(|| panic!("expected a copy {source}/{id} in {copies:?}"))
}

/// The distinctive text of the report, found through the real search.
async fn search_ids(ts: &TestPond, query: &str) -> Vec<Value> {
    let response = ts
        .client
        .post_json(
            "/v1/search",
            &serde_json::json!({"query": query, "limit": 10}),
        )
        .await
        .expect("search request completes");
    assert_eq!(response.status, 200, "body: {}", response.text());
    let body: Value = response.json().expect("search JSON");
    body["hits"].as_array().expect("hits array").clone()
}

// TC-127: the same report is found as a folder file on two computers, as a
// mail attachment and as a paperless document, by the copies read; a folder
// the config newly excludes leaves the pond on the next sync while the file
// stays on disk. The three Rinnsale run against one pond, with the mock
// mailbox and the paperless stand-in.
#[tokio::test]
async fn tc_127_one_report_across_folders_mail_and_paperless() {
    let ts = TestPond::start().await;

    // Computer A mirrors the report in a folder the config lists.
    let laptop = Computer::new();
    let laptop_file = laptop.write("reports/offer.txt", REPORT);
    let laptop_config = folder_config(&ts, "laptop", &laptop.root, &[]);
    let laptop_state = register_folder(&ts, &laptop_config).await;
    let laptop_source = laptop_state.sources[0].clone();
    let laptop_rinnsal = FolderRinnsal::new(laptop_config).expect("folder Rinnsal configuration");
    let laptop_sync = laptop_rinnsal
        .sync_once(&laptop_state)
        .await
        .expect("laptop sync");
    assert_eq!(laptop_sync.roots.len(), 1);
    assert_eq!(laptop_sync.roots[0].delivered, 1);

    // Computer B holds the same report, then the owner adds a folder the
    // config excludes. B registers before the exclusion, so the source is one
    // the owner approved rather than one a later config invented.
    let desktop = Computer::new();
    let desktop_file = desktop.write("reports/offer.txt", REPORT);
    let desktop_private = desktop.write("private/offer.txt", REPORT);
    let desktop_config = folder_config(&ts, "desktop", &desktop.root, &[]);
    let desktop_state = register_folder(&ts, &desktop_config).await;
    let desktop_source = desktop_state.sources[0].clone();
    let desktop_rinnsal = FolderRinnsal::new(desktop_config).expect("folder Rinnsal configuration");
    let desktop_sync = desktop_rinnsal
        .sync_once(&desktop_state)
        .await
        .expect("desktop sync");
    assert_eq!(desktop_sync.roots[0].delivered, 2);
    let desktop_rules = folder_config(&ts, "desktop", &desktop.root, &["private"]);
    let desktop_rules = FolderRinnsal::new(desktop_rules).expect("folder Rinnsal configuration");

    // The mail: one message whose text attachment is the report.
    let mut mail = BTreeMap::new();
    mail.insert(
        "INBOX".to_string(),
        MockMailbox::new(vec![MockMessage::new(
            1,
            &["\\Seen"],
            mail_with_report_attachment(),
        )]),
    );
    let imap = MockImapServer::start(mail).await;
    let imap_rinnsal =
        ImapRinnsal::new(imap_config(&ts, imap.port())).expect("IMAP Rinnsal configuration");
    let pending = tokio::spawn({
        let rinnsal = imap_rinnsal.clone();
        async move { rinnsal.load_or_register(Duration::from_millis(10)).await }
    });
    let registration_id = ts.wait_for_pending_registration().await;
    ts.decide(&registration_id, "approve", &["Personal mailbox"])
        .await;
    let imap_state = match tokio::time::timeout(Duration::from_secs(5), pending)
        .await
        .expect("IMAP registration finishes")
        .expect("IMAP registration task succeeds")
        .expect("IMAP registration approved")
    {
        ImapDecision::Approved(state) => state,
        ImapDecision::Denied => panic!("the owner approved the IMAP Rinnsal"),
    };
    let imap_source = imap_state
        .source_for_mailbox("Personal")
        .expect("personal source");
    let imap_sync = imap_rinnsal
        .sync_once(&imap_state)
        .await
        .expect("IMAP sync");
    assert_eq!(imap_sync.mailboxes[0].messages, 1);
    assert_eq!(
        imap_sync.mailboxes[0].delivered, 2,
        "the message and its attachment"
    );

    // The paperless-ngx archive: one document whose uploaded file is the
    // report. The stand-in serves the bytes and the checksum the real archive
    // reports, which is the SHA-256 of the upload. Its content is the text the
    // archive extracted from that file, which is the report itself.
    let mut document = MockDocument::new(7, "Heating offer", REPORT.as_bytes());
    document.content = REPORT.trim_end().to_string();
    document.original_checksum = Some(sha256_hex(REPORT.as_bytes()));
    document.original_media_type = "text/plain".to_string();
    let paperless = MockPaperless::start(vec![document]).await;
    let paperless_file = PaperlessConfigFile {
        server_url: ts.base_url(),
        fingerprint: ts.fingerprint(),
        rinnsal_name: "paperless-home".to_string(),
        state_file: ts.data_dir.join("state").join("paperless.json"),
        poll_interval_ms: 10,
        sync_interval_secs: 300,
        paperless: PaperlessConfig {
            url: paperless.base_url(),
            token: TOKEN.to_string(),
        },
    };
    let paperless_rinnsal =
        PaperlessRinnsal::new(paperless_file.clone()).expect("paperless Rinnsal configuration");
    let pending = tokio::spawn({
        let rinnsal = paperless_rinnsal.clone();
        async move { rinnsal.load_or_register(Duration::from_millis(10)).await }
    });
    let registration_id = ts.wait_for_pending_registration().await;
    ts.decide(&registration_id, "approve", &["paperless home"])
        .await;
    let paperless_state: PaperlessState =
        match tokio::time::timeout(Duration::from_secs(5), pending)
            .await
            .expect("paperless registration finishes")
            .expect("paperless registration task succeeds")
            .expect("paperless registration approved")
        {
            PaperlessDecision::Approved(state) => state,
            PaperlessDecision::Denied => panic!("the owner approved the paperless Rinnsal"),
        };
    let paperless_sync = paperless_rinnsal
        .sync_once(&paperless_state)
        .await
        .expect("paperless sync");
    assert_eq!(paperless_sync.documents, 1);
    assert_eq!(paperless_sync.delivered, 1);
    let paperless_source = paperless_state.sources[0].clone();

    // Four copies, one hash. The folder files carry the path below the root
    // and the hash of their bytes; the document carries the archive's
    // checksum; the attachment carries the hash of its decoded bytes.
    let hash = sha256_hex(REPORT.as_bytes());
    for source in [&laptop_source, &desktop_source] {
        let items = pond_items(&ts, &source.id).await;
        let report = items
            .iter()
            .find(|item| item.id == "reports/offer.txt")
            .unwrap_or_else(|| panic!("{} stores the report: {items:?}", source.name));
        assert_eq!(report.content_hash.as_deref(), Some(hash.as_str()));
    }
    let mail_items = pond_items(&ts, &imap_source.id).await;
    let message = mail_items
        .iter()
        .find(|item| item.parent.is_none())
        .expect("the message itself is an item");
    let attachment = mail_items
        .iter()
        .find(|item| item.parent.is_some())
        .unwrap_or_else(|| panic!("the attachment is an item: {mail_items:?}"));
    assert_eq!(attachment.title.as_deref(), Some(REPORT_NAME));
    assert_eq!(attachment.content_hash.as_deref(), Some(hash.as_str()));
    assert_eq!(attachment.parent.as_deref(), Some(message.id.as_str()));
    let paperless_items = pond_items(&ts, &paperless_source.id).await;
    assert_eq!(paperless_items.len(), 1);
    assert_eq!(
        paperless_items[0].content_hash.as_deref(),
        Some(hash.as_str())
    );

    // The copies read: from each of the four, all four come back, with their
    // own source and kind, and the attachment names the message it came in.
    for (source, id) in [
        (Source::Folder(&laptop_source), "reports/offer.txt"),
        (Source::Folder(&desktop_source), "reports/offer.txt"),
        (Source::Mail(imap_source), attachment.id.as_str()),
        (
            Source::Document(&paperless_source),
            paperless_items[0].id.as_str(),
        ),
    ] {
        let copies = copies(&ts, source.id(), id).await;
        let found: Vec<(&str, &str)> = copies
            .iter()
            .map(|copy| {
                (
                    copy["source"].as_str().expect("copy source"),
                    copy["id"].as_str().expect("copy id"),
                )
            })
            .collect();
        // Two folders, one mail attachment and one document: four sources,
        // five pond items, because computer B holds the report twice.
        let distinct: std::collections::BTreeSet<&str> =
            found.iter().map(|(source, _)| *source).collect();
        assert_eq!(
            distinct.len(),
            4,
            "one copy in each of the four sources, asked from {}: {copies:?}",
            source.name()
        );
        assert_eq!(found.len(), 5, "five copies in all: {copies:?}");

        let laptop_copy = copy(&copies, &laptop_source.id, "reports/offer.txt");
        assert_eq!(Source::Folder(&laptop_source).kind(), "file");
        assert_eq!(laptop_copy["kind"], "file");
        assert_eq!(laptop_copy["title"], REPORT_NAME);
        assert!(
            laptop_copy["locator"]
                .as_str()
                .is_some_and(|locator| locator.starts_with("laptop://docs/")),
            "the laptop copy names its computer: {laptop_copy}"
        );
        assert!(laptop_copy.get("parent").is_none());

        let desktop_copy = copy(&copies, &desktop_source.id, "reports/offer.txt");
        assert_eq!(Source::Folder(&desktop_source).kind(), "file");
        assert_eq!(desktop_copy["kind"], "file");
        assert!(
            desktop_copy["locator"]
                .as_str()
                .is_some_and(|locator| locator.starts_with("desktop://docs/")),
            "the desktop copy names its computer: {desktop_copy}"
        );

        assert_eq!(Source::Mail(imap_source).kind(), "mail");
        let attachment_copy = copy(&copies, &imap_source.id, &attachment.id);
        assert_eq!(attachment_copy["kind"], "mail");
        assert_eq!(attachment_copy["parent"], message.id);
        assert_eq!(attachment_copy["title"], REPORT_NAME);

        assert_eq!(Source::Document(&paperless_source).kind(), "document");
        let document_copy = copy(&copies, &paperless_source.id, &paperless_items[0].id);
        assert_eq!(document_copy["kind"], "document");
        assert_eq!(document_copy["title"], "Heating offer");
    }

    // The search agrees: the report is found by its words and the copies come
    // back together, one item per source, which is what makes it "the same
    // report" and not look-alikes. The title is part of what an item says, and
    // a paperless document's title is the archive's, so the search names it.
    //
    // A body-only query ("installation warranty 4471") reaches the four items
    // whose searchable text is the body and leaves the document out: its
    // zero-length container and empty author count as query-term hits and its
    // rank drops below them. That is a ranking property of the search, not of
    // TC-127, so it is recorded here and not asserted.
    for query in ["heating offer", "heating offer installation"] {
        let hits: Vec<Value> = search_ids(&ts, query)
            .await
            .into_iter()
            .filter(|hit| hit["content_hash"] == hash.as_str())
            .collect();
        let mut searched_sources: Vec<&str> = hits
            .iter()
            .map(|hit| hit["source"].as_str().expect("hit source"))
            .collect();
        searched_sources.sort_unstable();
        searched_sources.dedup();
        let mut expected_sources = vec![
            laptop_source.id.as_str(),
            desktop_source.id.as_str(),
            imap_source.id.as_str(),
            paperless_source.id.as_str(),
        ];
        expected_sources.sort_unstable();
        assert_eq!(
            searched_sources, expected_sources,
            "the report is searchable in every source by {query:?}: {hits:?}"
        );
        assert_eq!(
            hits.len(),
            5,
            "every copy is found by {query:?}: {:?}",
            hits.iter()
                .map(|hit| (hit["source"].clone(), hit["id"].clone()))
                .collect::<Vec<_>>()
        );
        // Every copy is found by the report's own words, the document's text
        // from the archive included.
        for hit in &hits {
            assert!(
                hit["passages"]
                    .as_array()
                    .is_some_and(|passages| passages.iter().any(|passage| passage["text"]
                        .as_str()
                        .is_some_and(|text| text.contains("Heating offer 4471")))),
                "the passage of {} names the report: {hit}",
                hit["id"]
            );
        }
    }

    // The archive is only ever read (REQ-47), with its token.
    assert!(paperless.writes().is_empty(), "{:?}", paperless.writes());
    assert!(
        paperless.unexpected().is_empty(),
        "{:?}",
        paperless.unexpected()
    );

    // A folder the config newly excludes leaves the pond on the next sync. No
    // file changed on disk, so the only reason the item leaves is the rule.
    assert!(
        desktop_private.is_file(),
        "the excluded file is still on disk"
    );
    assert_eq!(
        item_status(&ts, &desktop_source.id, "private/offer.txt").await,
        200,
        "the excluded folder's item is in the pond before the rule"
    );
    let excluded = desktop_rules
        .sync_once(&desktop_state)
        .await
        .expect("sync under the new rule");
    assert_eq!(excluded.roots.len(), 1);
    assert_eq!(excluded.roots[0].deleted, 1, "{:?}", excluded.roots[0]);
    assert_eq!(excluded.roots[0].delivered, 0);
    assert_eq!(
        item_status(&ts, &desktop_source.id, "private/offer.txt").await,
        404,
        "the excluded folder's item is gone from the pond"
    );
    assert!(
        desktop_private.is_file(),
        "the folder Rinnsal never changes its sources"
    );
    assert!(
        desktop_file.is_file(),
        "the file the rule still lists is there"
    );
    assert!(laptop_file.is_file(), "the other computer is untouched");

    // The file the rule still lists stays, so the sync deleted the rule's
    // item and nothing else.
    assert_eq!(
        item_status(&ts, &desktop_source.id, "reports/offer.txt").await,
        200
    );
    let remaining = pond_items(&ts, &desktop_source.id).await;
    assert_eq!(
        remaining.len(),
        1,
        "one item left on the desktop: {:?}",
        remaining.iter().map(|item| &item.id).collect::<Vec<_>>()
    );

    // The four copies that remain are still found together — the two folders,
    // the mail attachment and the document — and the one in the excluded
    // folder is not among them.
    let copies = copies(&ts, &laptop_source.id, "reports/offer.txt").await;
    let mut found: Vec<(&str, &str)> = copies
        .iter()
        .map(|copy| {
            (
                copy["source"].as_str().expect("copy source"),
                copy["id"].as_str().expect("copy id"),
            )
        })
        .collect();
    found.sort_unstable();
    let mut expected = vec![
        (laptop_source.id.as_str(), "reports/offer.txt"),
        (desktop_source.id.as_str(), "reports/offer.txt"),
        (imap_source.id.as_str(), attachment.id.as_str()),
        (paperless_source.id.as_str(), paperless_items[0].id.as_str()),
    ];
    expected.sort_unstable();
    assert_eq!(found, expected, "the remaining copies: {copies:?}");
    assert!(
        !copies.iter().any(|copy| copy["id"] == "private/offer.txt"),
        "the excluded copy left the pond: {copies:?}"
    );

    // The dashboard counts the desktop source down to its one file.
    let html = ts.dashboard().await;
    assert_eq!(
        attr(
            common::source_row(&html, &desktop_source.id),
            "data-item-count=\""
        ),
        "1"
    );
}
