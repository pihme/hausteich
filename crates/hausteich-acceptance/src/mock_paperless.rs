//! Synthetic paperless-ngx archive used by the paperless Rinnsal tests.
//!
//! It lives here rather than in the paperless crate's `tests/common`. The
//! paperless Rinnsal tests are the only caller, and the stand-in needs only
//! `serde_json` and `tokio`.
//!
//! The archive answers the three reads the Rinnsal makes, with a real token
//! check: every request without the configured `Authorization: Token …` header
//! is refused with `401` and nothing is served. A request for a path the
//! stand-in does not serve is recorded as unexpected, so a test fails on a path
//! the Rinnsal should not use. Every request is recorded, so a test can prove
//! what the Rinnsal did and did not ask for (that no listing carries the
//! content, that nothing was written back). Nothing here reaches a real archive
//! or a real token.

use std::collections::BTreeMap;
use std::net::SocketAddr;
use std::sync::{Arc, Mutex};

use serde_json::{json, Value};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::{TcpListener, TcpStream};

/// The token the synthetic archive accepts.
pub const TOKEN: &str = "synthetic-paperless-token";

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
    /// Ids this document lists that the archive answers `404` for. A real
    /// paperless-ngx drops a deleted reference; these stand in for one that
    /// still dangles. A `GET` for one of them is a read the Rinnsal makes on
    /// purpose, not an unexpected path.
    pub dangling_correspondent: Option<u64>,
    pub dangling_document_type: Option<u64>,
    pub dangling_storage_path: Option<u64>,
    pub dangling_tags: Vec<u64>,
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
            dangling_correspondent: None,
            dangling_document_type: None,
            dangling_storage_path: None,
            dangling_tags: Vec::new(),
            custom_fields: None,
            original: original.into(),
            original_media_type: "application/pdf".to_string(),
        }
    }

    /// The archive's JSON for this document. References are integer ids, which
    /// is what a paperless-ngx document list returns. The names are served from
    /// `/api/correspondents/`, `/api/document_types/`, `/api/storage_paths/` and
    /// `/api/tags/`.
    fn json(&self, truncate_content: bool) -> Value {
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
            "correspondent": self.listed_id(self.dangling_correspondent, &self.correspondent),
            "document_type": self.listed_id(self.dangling_document_type, &self.document_type),
            "storage_path": self.listed_id(self.dangling_storage_path, &self.storage_path),
            "tags": self.tag_ids(),
            "custom_fields": self.custom_fields,
        })
    }

    /// The id the document list carries. A dangling id replaces the named one:
    /// the archive still cites it, and the object itself is gone.
    fn listed_id(&self, dangling: Option<u64>, named: &Option<(u64, String)>) -> Option<u64> {
        dangling.or_else(|| named.as_ref().map(|(id, _)| *id))
    }

    fn tag_ids(&self) -> Vec<u64> {
        let mut ids: Vec<u64> = self.tags.iter().map(|(id, _)| *id).collect();
        ids.extend(self.dangling_tags.iter().copied());
        ids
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

    /// Adds one document the archive did not list before.
    pub fn add(&self, document: MockDocument) {
        let mut documents = self.state.documents.lock().expect("documents lock");
        let id = document.id;
        assert!(
            documents.insert(id, document).is_none(),
            "document {id} is new"
        );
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

    // One `/subpath` in front of `/api` is the same archive. The configured
    // URL is both the connection address and the locator base, so a test can
    // sync under `http://127.0.0.1:{port}/subpath` and again under the root.
    // A request under that prefix is a read the Rinnsal makes on purpose.
    let path = without_subpath_prefix(request.path()).to_string();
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

    if let Some(body) = named_reference(&state, &path) {
        return answer_json(&mut write_half, 200, &body).await;
    }
    if dangling_reference(&state, &path) {
        return answer_json(&mut write_half, 404, &json!({"detail": "Not found."})).await;
    }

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

/// Drops a single `/subpath` prefix. A second `/subpath` stays, and a dangling
/// reference under the prefix is still the archive's own `404`.
fn without_subpath_prefix(path: &str) -> &str {
    match path.strip_prefix("/subpath") {
        Some(rest) if rest.starts_with('/') => rest,
        _ => path,
    }
}

/// `GET /api/<collection>/<id>/` for a correspondent, document type, storage
/// path or tag. The name is the one stored on a document in this archive.
fn named_reference(state: &MockState, path: &str) -> Option<Value> {
    let rest = path.strip_prefix("/api/")?;
    let mut parts = rest.trim_end_matches('/').split('/');
    let collection = parts.next()?;
    let id: u64 = parts.next()?.parse().ok()?;
    if parts.next().is_some() {
        return None;
    }
    let documents = state.documents.lock().expect("documents lock");
    let name = documents.values().find_map(|document| match collection {
        "correspondents" => document
            .correspondent
            .as_ref()
            .filter(|(stored, _)| *stored == id)
            .map(|(_, name)| name.clone()),
        "document_types" => document
            .document_type
            .as_ref()
            .filter(|(stored, _)| *stored == id)
            .map(|(_, name)| name.clone()),
        "storage_paths" => document
            .storage_path
            .as_ref()
            .filter(|(stored, _)| *stored == id)
            .map(|(_, name)| name.clone()),
        "tags" => document
            .tags
            .iter()
            .find(|(stored, _)| *stored == id)
            .map(|(_, name)| name.clone()),
        _ => None,
    })?;
    Some(json!({"id": id, "name": name}))
}

/// `GET /api/<collection>/<id>/` for an id a document still cites and the
/// archive no longer has. The answer is the archive's own `404`.
fn dangling_reference(state: &MockState, path: &str) -> bool {
    let Some(rest) = path.strip_prefix("/api/") else {
        return false;
    };
    let mut parts = rest.trim_end_matches('/').split('/');
    let Some(collection) = parts.next() else {
        return false;
    };
    let Ok(id) = parts.next().unwrap_or_default().parse::<u64>() else {
        return false;
    };
    if parts.next().is_some() {
        return false;
    }
    let documents = state.documents.lock().expect("documents lock");
    documents.values().any(|document| match collection {
        "correspondents" => document.dangling_correspondent == Some(id),
        "document_types" => document.dangling_document_type == Some(id),
        "storage_paths" => document.dangling_storage_path == Some(id),
        "tags" => document.dangling_tags.contains(&id),
        _ => false,
    })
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
