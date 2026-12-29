//! A synthetic paperless-ngx archive on `127.0.0.1` and a Hausteich server for
//! the Rinnsal's tests.
//!
//! The archive answers the three reads the Rinnsal makes, with a real token
//! check: every request without the configured `Authorization: Token …` header
//! is refused with `401` and nothing is served. A request for a path the
//! stand-in does not serve is recorded as unexpected, so a test fails on a path
//! the Rinnsal should not use. Every request is recorded, so a test can prove
//! what the Rinnsal did and did not ask for (that no listing carries the
//! content, that nothing was written back). Nothing here reaches a real archive
//! or a real token.

#![allow(dead_code)]

use std::collections::BTreeMap;
use std::net::SocketAddr;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use hausteich_client::PinnedClient;
use hausteich_server::{start_server_with_fetch_config, FetchConfig, RunningServer, ServerConfig};
use serde_json::{json, Value};
use tempfile::TempDir;
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::{TcpListener, TcpStream};

/// The token the synthetic archive accepts.
pub const TOKEN: &str = "synthetic-paperless-token";

// ---------------------------------------------------------------------------
// The synthetic archive.
// ---------------------------------------------------------------------------

/// One document as the synthetic archive holds it.
#[derive(Clone, Debug)]
pub struct MockDocument {
    pub id: u64,
    /// `true` means the document is in the trash: the archive keeps it and
    /// stops listing it.
    pub trashed: bool,
    pub modified: String,
    pub created: String,
    pub title: String,
    pub content: String,
    pub original_checksum: Option<String>,
    pub correspondent: Option<(u64, String)>,
    pub document_type: Option<(u64, String)>,
    pub storage_path: Option<(u64, String)>,
    pub tags: Vec<(u64, String)>,
    /// The archive's own custom fields. They must stay in the archive.
    pub custom_fields: Option<Value>,
    /// The uploaded file and its media type.
    pub original: Vec<u8>,
    pub original_media_type: String,
}

impl MockDocument {
    pub fn new(id: u64, title: &str, original: impl Into<Vec<u8>>) -> Self {
        Self {
            id,
            trashed: false,
            modified: format!("2026-03-{id:02}T10:26:53Z"),
            created: format!("2026-03-{id:02}T08:00:00Z"),
            title: title.to_string(),
            content: format!("Extracted text of {title}."),
            original_checksum: None,
            correspondent: None,
            document_type: None,
            storage_path: None,
            tags: Vec::new(),
            custom_fields: None,
            original: original.into(),
            original_media_type: "application/pdf".to_string(),
        }
    }

    /// The archive's JSON for this document. The listing asks for it truncated,
    /// as the Rinnsal asks the archive for `truncate_content=true`.
    fn json(&self, truncate_content: bool) -> Value {
        let reference = |(id, name): &(u64, String)| json!({"id": id, "name": name});
        let content = if truncate_content {
            String::new()
        } else {
            self.content.clone()
        };
        json!({
            "id": self.id,
            "title": self.title,
            "content": content,
            "created": self.created,
            "modified": self.modified,
            "original_checksum": self.original_checksum,
            "correspondent": self.correspondent.as_ref().map(reference),
            "document_type": self.document_type.as_ref().map(reference),
            "storage_path": self.storage_path.as_ref().map(reference),
            "tags": self.tags.iter().map(reference).collect::<Vec<Value>>(),
            "custom_fields": self.custom_fields,
        })
    }
}

/// One request the synthetic archive received.
#[derive(Clone, Debug)]
pub struct ServedRequest {
    pub method: String,
    pub target: String,
    pub authorization: Option<String>,
}

impl ServedRequest {
    /// The path of the target, without its query string.
    pub fn path(&self) -> &str {
        self.target.split('?').next().unwrap_or_default()
    }
}

struct MockState {
    token: String,
    documents: Mutex<BTreeMap<u64, MockDocument>>,
    requests: Mutex<Vec<ServedRequest>>,
    unexpected: Mutex<Vec<ServedRequest>>,
}

/// The synthetic archive, running on `127.0.0.1`.
pub struct MockPaperless {
    addr: SocketAddr,
    state: Arc<MockState>,
    handle: tokio::task::JoinHandle<()>,
}

impl MockPaperless {
    pub async fn start(documents: Vec<MockDocument>) -> Self {
        Self::start_with_token(documents, TOKEN).await
    }

    pub async fn start_with_token(documents: Vec<MockDocument>, token: &str) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind synthetic paperless");
        let addr = listener.local_addr().expect("synthetic paperless addr");
        let state = Arc::new(MockState {
            token: token.to_string(),
            documents: Mutex::new(
                documents
                    .into_iter()
                    .map(|document| (document.id, document))
                    .collect(),
            ),
            requests: Mutex::new(Vec::new()),
            unexpected: Mutex::new(Vec::new()),
        });
        let state_for_task = Arc::clone(&state);
        let handle = tokio::spawn(async move {
            while let Ok((stream, _)) = listener.accept().await {
                let state = Arc::clone(&state_for_task);
                tokio::spawn(async move {
                    let _ = serve(stream, state).await;
                });
            }
        });
        Self {
            addr,
            state,
            handle,
        }
    }

    /// The archive's base URL, as the config names it.
    pub fn base_url(&self) -> String {
        format!("http://{}", self.addr)
    }

    /// Every request the archive received, in order.
    pub fn requests(&self) -> Vec<ServedRequest> {
        self.state.requests.lock().expect("requests lock").clone()
    }

    /// Requests that would change the archive. The Rinnsal only reads, so this
    /// stays empty (REQ-47).
    pub fn writes(&self) -> Vec<ServedRequest> {
        self.requests()
            .into_iter()
            .filter(|request| request.method != "GET" && request.method != "HEAD")
            .collect()
    }

    /// Every read of the archive that the archive served: a request with the
    /// token for a path it has.
    pub fn reads(&self) -> Vec<ServedRequest> {
        let unexpected = self.unexpected();
        self.requests()
            .into_iter()
            .filter(|request| request.method == "GET")
            .filter(|request| {
                request.authorization.as_deref() == Some(self.expected_authorization().as_str())
                    && !unexpected.iter().any(|other| {
                        other.target == request.target && other.method == request.method
                    })
            })
            .collect()
    }

    fn expected_authorization(&self) -> String {
        format!("Token {}", self.state.token)
    }

    /// How many requests the archive has received so far.
    pub fn request_count(&self) -> usize {
        self.state.requests.lock().expect("requests lock").len()
    }

    /// Whether one document is in the trash.
    pub fn document_trashed(&self, id: u64) -> bool {
        self.document(id).trashed
    }

    /// Requests for a path this stand-in does not serve.
    pub fn unexpected(&self) -> Vec<ServedRequest> {
        self.state
            .unexpected
            .lock()
            .expect("unexpected lock")
            .clone()
    }

    /// Puts one document in the trash: it stays in the archive and leaves the
    /// visible list.
    pub fn trash(&self, id: u64) {
        self.update(id, |document| document.trashed = true);
    }

    /// Restores one document from the trash.
    pub fn restore(&self, id: u64) {
        self.update(id, |document| document.trashed = false);
    }

    /// Replaces one document's file and modification time, as a replacement
    /// upload does.
    pub fn replace(&self, id: u64, original: impl Into<Vec<u8>>, modified: &str) {
        let original = original.into();
        let modified = modified.to_string();
        self.update(id, |document| {
            document.original = original;
            document.modified = modified;
        });
    }

    /// Changes one document, keeping every field the caller does not set.
    pub fn update(&self, id: u64, update: impl FnOnce(&mut MockDocument)) {
        let mut documents = self.state.documents.lock().expect("documents lock");
        let document = documents
            .get_mut(&id)
            .unwrap_or_else(|| panic!("document {id} exists"));
        update(document);
    }

    /// One document as the archive holds it now.
    pub fn document(&self, id: u64) -> MockDocument {
        self.state
            .documents
            .lock()
            .expect("documents lock")
            .get(&id)
            .unwrap_or_else(|| panic!("document {id} exists"))
            .clone()
    }
}

impl Drop for MockPaperless {
    fn drop(&mut self) {
        self.handle.abort();
    }
}

async fn serve(stream: TcpStream, state: Arc<MockState>) -> std::io::Result<()> {
    let (read_half, mut write_half) = stream.into_split();
    let mut reader = BufReader::new(read_half);

    let mut request_line = String::new();
    if reader.read_line(&mut request_line).await? == 0 {
        return Ok(());
    }
    let mut parts = request_line.split_whitespace();
    let method = parts.next().unwrap_or_default().to_string();
    let target = parts.next().unwrap_or_default().to_string();

    let mut headers: BTreeMap<String, String> = BTreeMap::new();
    loop {
        let mut line = String::new();
        if reader.read_line(&mut line).await? == 0 {
            break;
        }
        if line == "\r\n" || line == "\n" {
            break;
        }
        if let Some((name, value)) = line.split_once(':') {
            headers.insert(name.trim().to_ascii_lowercase(), value.trim().to_string());
        }
    }
    let length: usize = headers
        .get("content-length")
        .and_then(|value| value.parse().ok())
        .unwrap_or(0);
    let mut body = vec![0u8; length];
    if length > 0 {
        reader.read_exact(&mut body).await?;
    }

    let request = ServedRequest {
        method,
        target: target.clone(),
        authorization: headers.get("authorization").cloned(),
    };
    state
        .requests
        .lock()
        .expect("requests lock")
        .push(request.clone());

    // A request with no token at all is never the archive's. Hausteich answers
    // its own listings that way too, with `200` and an empty list instead of a
    // refusal (see the ticket report), so the stand-in answers the same and
    // records the request as one it did not serve.
    if request.authorization.is_none() {
        state
            .unexpected
            .lock()
            .expect("unexpected lock")
            .push(request);
        return answer_json(&mut write_half, 200, &json!({"items": []})).await;
    }

    let expected = format!("Token {}", state.token);
    if request.authorization.as_deref() != Some(expected.as_str()) {
        state
            .unexpected
            .lock()
            .expect("unexpected lock")
            .push(request);
        return answer(
            &mut write_half,
            401,
            "application/json",
            br#"{"detail":"Invalid token."}"#,
        )
        .await;
    }

    let path = request.path().to_string();
    let query = target
        .split_once('?')
        .map(|(_, query)| query.to_string())
        .unwrap_or_default();
    let visible: Vec<MockDocument> = state
        .documents
        .lock()
        .expect("documents lock")
        .values()
        .filter(|document| !document.trashed)
        .cloned()
        .collect();

    if path == "/api/documents/" {
        let truncate = query.split('&').any(|pair| pair == "truncate_content=true");
        // The archive keeps the first characters of the content and marks the
        // rest as cut; the Rinnsal reads the content on its own for any
        // document it delivers.
        let truncated = |document: &MockDocument| {
            let cut = document.content.char_indices();
            let keep = cut
                .into_iter()
                .nth(100)
                .map(|(index, _)| index)
                .unwrap_or(document.content.len());
            document.content[..keep].to_string()
        };
        let results: Vec<Value> = visible
            .iter()
            .map(|document| {
                let mut json = document.json(false);
                if truncate {
                    json["content"] = Value::String(truncated(document));
                }
                json
            })
            .collect();
        let body = json!({
            "count": results.len(),
            "next": null,
            "previous": null,
            "results": results,
        });
        return answer_json(&mut write_half, 200, &body).await;
    }

    if let Some(rest) = path.strip_prefix("/api/documents/") {
        let rest = rest.trim_end_matches('/');
        let mut segments = rest.split('/');
        let id: u64 = segments
            .next()
            .unwrap_or_default()
            .parse()
            .unwrap_or_default();
        let action = segments.next();
        match (action, visible.iter().find(|document| document.id == id)) {
            (None, Some(document)) if rest.parse::<u64>().is_ok() => {
                return answer_json(&mut write_half, 200, &document.json(false)).await
            }
            (Some("download"), Some(document)) => {
                if query != "original=true" {
                    state
                        .unexpected
                        .lock()
                        .expect("unexpected lock")
                        .push(request);
                    return answer_json(&mut write_half, 400, &json!({"detail": "original=true"}))
                        .await;
                }
                return answer(
                    &mut write_half,
                    200,
                    &document.original_media_type,
                    &document.original,
                )
                .await;
            }
            // A document that is not visible is not there: the archive's own
            // `404`, so a path the Rinnsal reads on purpose.
            (None | Some("download"), None) if rest.parse::<u64>().is_ok() => {
                return answer_json(&mut write_half, 404, &json!({"detail": "Not found."})).await
            }
            _ => {}
        }
    }

    state
        .unexpected
        .lock()
        .expect("unexpected lock")
        .push(request);
    answer_json(&mut write_half, 404, &json!({"detail": "Not found."})).await
}

async fn answer_json(
    stream: &mut tokio::net::tcp::OwnedWriteHalf,
    status: u16,
    value: &Value,
) -> std::io::Result<()> {
    let body = serde_json::to_vec(value).expect("serialize synthetic paperless answer");
    answer(stream, status, "application/json", &body).await
}

async fn answer(
    stream: &mut tokio::net::tcp::OwnedWriteHalf,
    status: u16,
    content_type: &str,
    body: &[u8],
) -> std::io::Result<()> {
    let reason = match status {
        200 => "OK",
        400 => "Bad Request",
        401 => "Unauthorized",
        404 => "Not Found",
        _ => "Error",
    };
    let head = format!(
        "HTTP/1.1 {status} {reason}\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        body.len()
    );
    stream.write_all(head.as_bytes()).await?;
    stream.write_all(body).await
}

// ---------------------------------------------------------------------------
// The Hausteich server, as the other Rinnsale's tests start it.
// ---------------------------------------------------------------------------

pub struct TestHausteich {
    pub dir: TempDir,
    pub server: RunningServer,
    pub client: PinnedClient,
}

impl TestHausteich {
    pub async fn start() -> Self {
        let dir = tempfile::tempdir().expect("tempdir");
        let config = ServerConfig {
            data_dir: dir.path().to_path_buf(),
            listen_addr: "127.0.0.1:0".parse().expect("listen addr"),
        };
        let server = start_server_with_fetch_config(config, FetchConfig::default())
            .await
            .expect("Hausteich server starts");
        let client =
            PinnedClient::new(&server.base_url(), &server.fingerprint()).expect("pinned client");
        Self {
            dir,
            server,
            client,
        }
    }

    pub fn base_url(&self) -> String {
        self.server.base_url()
    }

    pub fn fingerprint(&self) -> String {
        self.server.fingerprint()
    }

    /// Reads one source's `data-last-item-change` marker from the dashboard.
    /// An unchanged marker means the sync wrote nothing.
    pub async fn last_item_change(&self, source_id: &str) -> String {
        let page = self.client.get("/").await.expect("admin UI loads");
        let html = page.text();
        let marker = format!("data-source-id=\"{source_id}\"");
        let start = html
            .find(&marker)
            .unwrap_or_else(|| panic!("dashboard has a row for source {source_id}"));
        let row = &html[start..];
        let key = "data-last-item-change=\"";
        let value_start = row.find(key).expect("source row carries the marker") + key.len();
        let rest = &row[value_start..];
        let end = rest.find('"').expect("marker value is quoted");
        rest[..end].to_string()
    }

    /// Waits for the first pending registration and returns its id.
    pub async fn wait_for_pending_registration(&self) -> String {
        for _ in 0..200 {
            let page = self.client.get("/").await.expect("admin UI loads");
            let html = page.text();
            if let Some(start) = html.find("data-registration-id=\"") {
                let rest = &html[start + "data-registration-id=\"".len()..];
                if let Some(end) = rest.find('"') {
                    return rest[..end].to_string();
                }
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        panic!("no pending registration appeared");
    }

    /// The admin page as it is served right now.
    pub async fn admin_page(&self) -> String {
        self.client.get("/").await.expect("admin UI loads").text()
    }

    pub async fn decide_registration(
        &self,
        registration_id: &str,
        action: &str,
        names: &[(&str, &str)],
    ) {
        let mut form: Vec<(String, String)> = vec![("action".to_string(), action.to_string())];
        for (index, (name, kind)) in names.iter().enumerate() {
            form.push((format!("source_{index}_name"), name.to_string()));
            form.push((format!("source_{index}_kind"), kind.to_string()));
        }
        let fields: Vec<(&str, &str)> = form
            .iter()
            .map(|(key, value)| (key.as_str(), value.as_str()))
            .collect();
        let response = self
            .client
            .post_form(&format!("/admin/registrations/{registration_id}"), &fields)
            .await
            .expect("admin form request completes");
        assert_eq!(response.status, 303, "admin form redirects");
    }
}
