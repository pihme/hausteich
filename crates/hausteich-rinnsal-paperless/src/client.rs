//! The paperless-ngx archive as this Rinnsal reads it (REQ-47, REQ-48).
//!
//! The archive is a live HTTP API, so the sync and the fetch talk to it through
//! one small seam, [`Archive`], which has exactly the three reads this Rinnsal
//! makes and nothing that writes:
//!
//! - [`Archive::documents`] — the documents the token can see, trash excluded;
//! - [`Archive::document`] — one document on its own;
//! - [`Archive::original`] — the uploaded file of one document.
//!
//! [`HttpArchive`] is the real one. It only sends `GET` with the configured
//! token, so the Rinnsal cannot write anything back into the archive, and a
//! test stands an HTTP server in for the archive on `127.0.0.1` instead of
//! reaching a real one.
//!
//! A listing request carries `truncate_content=true`: the `content` of every
//! document on the list is cut to its first characters, so the listing carries
//! little text. The extracted text of a document that needs delivering is read
//! in full by [`Archive::document`].

use std::collections::HashMap;
use std::fmt;
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;

use http_body_util::{BodyExt, Full};
use hyper::body::Bytes;
use hyper::header::{AUTHORIZATION, HOST};
use hyper::Request;
use hyper_util::rt::TokioIo;
use serde_json::Value;
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::net::TcpStream;

/// Largest answer one archive read keeps in memory.
pub const MAX_ANSWER_BYTES: usize = 200 * 1024 * 1024;

/// How many documents [`Archive::documents`] asks for on one page.
pub const PAGE_SIZE: u32 = 100;

/// The `fields` key a document's type is stored under (REQ-49).
pub const DOCUMENT_TYPE_FIELD: &str = "document_type";

/// Errors reading the archive. None of these reaches Hausteich: a failed read
/// fails the sync, and the next sync reads again.
#[derive(Debug, thiserror::Error)]
pub enum ArchiveError {
    #[error("invalid paperless URL: {0}")]
    Url(String),
    #[error("paperless TLS error: {0}")]
    Tls(#[from] rustls::Error),
    #[error("paperless I/O error: {0}")]
    Io(#[from] std::io::Error),
    #[error("paperless HTTP error: {0}")]
    Http(#[from] hyper::Error),
    #[error("paperless answered HTTP {status}: {body}")]
    Status { status: u16, body: String },
    #[error("invalid paperless JSON: {0}")]
    Json(#[from] serde_json::Error),
    #[error("paperless answer is missing {0}")]
    Missing(&'static str),
    #[error("invalid paperless request: {0}")]
    Request(String),
}

/// One document as the archive lists or reads it.
///
/// The fields are the archive's own API fields. They stay raw JSON so the
/// mapping in [`crate::document`] reads exactly what the archive sent and the
/// client keeps no second copy of the schema.
#[derive(Debug, Clone, PartialEq)]
pub struct ArchiveDocument {
    /// The archive's document id, the external id of the item (REQ-48).
    pub id: u64,
    /// The modification time, the item's version (REQ-48).
    pub modified: String,
    /// The created date (REQ-49).
    pub created: String,
    pub title: String,
    /// The extracted content, empty when the document has none.
    pub content: String,
    /// The uploaded file's checksum, `original_checksum` in the archive's API.
    pub original_checksum: Option<String>,
    pub correspondent: Option<Value>,
    pub document_type: Option<Value>,
    pub storage_path: Option<Value>,
    pub tags: Vec<Value>,
    /// The archive's own custom fields. They stay in the archive (REQ-49) and
    /// are never delivered.
    pub custom_fields: Option<Value>,
}

impl ArchiveDocument {
    /// Reads one document from the archive's JSON. A field the Rinnsal does not
    /// read is ignored, and the archive's own custom fields are carried only to
    /// leave them alone.
    pub fn from_json(value: &Value) -> Result<Self, ArchiveError> {
        let id = value
            .get("id")
            .and_then(Value::as_u64)
            .ok_or(ArchiveError::Missing("a document id"))?;
        Ok(Self {
            id,
            modified: string_field(value, "modified"),
            created: string_field(value, "created"),
            title: string_field(value, "title"),
            content: string_field(value, "content"),
            original_checksum: value
                .get("original_checksum")
                .and_then(Value::as_str)
                .map(str::to_string),
            correspondent: reference(value, "correspondent"),
            document_type: reference(value, "document_type"),
            storage_path: reference(value, "storage_path"),
            tags: value
                .get("tags")
                .and_then(Value::as_array)
                .cloned()
                .unwrap_or_default(),
            custom_fields: value.get("custom_fields").cloned(),
        })
    }

    /// The name a reference carries. The live archive sends an integer id, which
    /// [`HttpArchive`] resolves to an object before this is called. An object
    /// that already has a `name` is used as it stands.
    pub fn reference_name(reference: &Value) -> Option<String> {
        reference
            .get("name")
            .and_then(Value::as_str)
            .map(str::to_string)
    }
}

/// A document's raw field as a string. The archive sends `null` or omits a field
/// it has no value for.
fn string_field(value: &Value, field: &str) -> String {
    value
        .get(field)
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string()
}

/// A reference field, kept only when it names something.
fn reference(value: &Value, field: &str) -> Option<Value> {
    match value.get(field) {
        Some(Value::Null) | None => None,
        Some(value) => Some(value.clone()),
    }
}

/// One uploaded file: its media type and its bytes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ArchiveFile {
    pub media_type: String,
    pub bytes: Vec<u8>,
}

/// The answer of one archive read.
pub type ArchiveFuture<'a, T> = Pin<Box<dyn Future<Output = Result<T, ArchiveError>> + Send + 'a>>;

/// The reads this Rinnsal makes on the archive. Every method is a read: there is
/// deliberately no call that changes anything in the archive (REQ-47).
pub trait Archive: Send + Sync {
    /// The documents the token can see, without the ones in the trash (REQ-48).
    fn documents(&self) -> ArchiveFuture<'_, Vec<ArchiveDocument>>;

    /// One document, with its extracted content. `None` when the archive does
    /// not have it, or not in the visible list.
    fn document(&self, id: u64) -> ArchiveFuture<'_, Option<ArchiveDocument>>;

    /// The uploaded file of one document (`original=true`), never the archive's
    /// generated PDF (REQ-49). `None` when the archive does not have it.
    fn original(&self, id: u64) -> ArchiveFuture<'_, Option<ArchiveFile>>;
}

/// The base URL of the archive without its trailing slash.
pub fn base_url(url: &str) -> &str {
    url.trim_end_matches('/')
}

/// The document's address in the archive, the item's locator (REQ-49).
pub fn locator(url: &str, id: u64) -> String {
    format!("{}/documents/{id}/", base_url(url))
}

/// What one exchange with the archive sends: a method, a path and the token.
struct Exchange<'a> {
    method: &'a str,
    path: &'a str,
    token: &'a str,
}

enum Scheme {
    Http,
    Https,
}

struct Endpoint {
    scheme: Scheme,
    host: String,
    port: u16,
    authority: String,
    /// A path prefix from the configured URL, without a trailing slash.
    base: String,
}

impl Endpoint {
    fn parse(url: &str) -> Result<Self, ArchiveError> {
        let uri: hyper::Uri = url
            .parse()
            .map_err(|_| ArchiveError::Url(url.to_string()))?;
        let scheme = match uri.scheme_str() {
            Some("http") => Scheme::Http,
            Some("https") => Scheme::Https,
            _ => return Err(ArchiveError::Url(url.to_string())),
        };
        let host = uri
            .host()
            .ok_or_else(|| ArchiveError::Url(url.to_string()))?
            .to_string();
        let port = uri
            .port_u16()
            .unwrap_or(if matches!(scheme, Scheme::Https) {
                443
            } else {
                80
            });
        let authority = uri
            .authority()
            .ok_or_else(|| ArchiveError::Url(url.to_string()))?
            .as_str()
            .to_string();
        let base = uri.path().trim_end_matches('/').to_string();
        Ok(Self {
            scheme,
            host,
            port,
            authority,
            base,
        })
    }
}

/// One answer from the archive.
struct Answer {
    status: u16,
    content_type: Option<String>,
    body: Vec<u8>,
}

/// The real archive: `GET` with the configured token, nothing else.
pub struct HttpArchive {
    endpoint: Endpoint,
    token: String,
}

impl fmt::Debug for HttpArchive {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("HttpArchive")
            .field("endpoint", &self.endpoint.authority)
            .field("token", &"<redacted>")
            .finish()
    }
}

impl HttpArchive {
    pub fn new(url: &str, token: &str) -> Result<Self, ArchiveError> {
        Ok(Self {
            endpoint: Endpoint::parse(url)?,
            token: token.to_string(),
        })
    }

    /// Reads every page of the visible document list.
    async fn visible_documents(&self) -> Result<Vec<ArchiveDocument>, ArchiveError> {
        let mut documents = Vec::new();
        let mut page = 1u32;
        loop {
            let path =
                format!("/api/documents/?page={page}&page_size={PAGE_SIZE}&truncate_content=true");
            let answer = self.get(&path).await?;
            let value: Value = match answer.status {
                200 => serde_json::from_slice(&answer.body)?,
                404 if page > 1 => {
                    // Past the last page: every document has been read.
                    break;
                }
                status => {
                    return Err(ArchiveError::Status {
                        status,
                        body: String::from_utf8_lossy(&answer.body).into_owned(),
                    })
                }
            };
            let entries = match &value {
                // A paginated answer wraps the documents under `results`.
                Value::Object(map) if map.contains_key("results") => map
                    .get("results")
                    .and_then(Value::as_array)
                    .cloned()
                    .unwrap_or_default(),
                // The archive without pagination answers with the list itself.
                Value::Array(entries) => entries.clone(),
                _ => return Err(ArchiveError::Missing("a document list")),
            };
            let count = entries.len();
            let mut page_documents = Vec::with_capacity(count);
            for entry in &entries {
                page_documents.push(ArchiveDocument::from_json(entry)?);
            }
            self.resolve_names(&mut page_documents).await?;
            documents.extend(page_documents);
            let next = value
                .get("next")
                .map(|next| !next.is_null())
                .unwrap_or_else(|| count >= PAGE_SIZE as usize);
            if !next || count == 0 {
                break;
            }
            page += 1;
        }
        Ok(documents)
    }

    async fn get(&self, path: &str) -> Result<Answer, ArchiveError> {
        let exchange = Exchange {
            method: "GET",
            path,
            token: &self.token,
        };
        match self.endpoint.scheme {
            Scheme::Http => {
                let stream =
                    TcpStream::connect((self.endpoint.host.as_str(), self.endpoint.port)).await?;
                exchange_http(stream, self, exchange).await
            }
            Scheme::Https => {
                let stream =
                    TcpStream::connect((self.endpoint.host.as_str(), self.endpoint.port)).await?;
                let server_name =
                    rustls::pki_types::ServerName::try_from(self.endpoint.host.clone())
                        .map_err(|_| ArchiveError::Url(self.endpoint.host.clone()))?;
                let connector = tokio_rustls::TlsConnector::from(Arc::new(tls_config()?));
                let stream = connector.connect(server_name, stream).await?;
                exchange_http(stream, self, exchange).await
            }
        }
    }

    /// Replaces integer ids with the archive object that carries the name.
    /// An object that already has a `name` is left as it stands. The live
    /// archive sends ids (REQ-49); a stand-in may send either shape.
    async fn resolve_names(&self, documents: &mut [ArchiveDocument]) -> Result<(), ArchiveError> {
        let mut names = HashMap::<(&str, u64), Value>::new();
        for document in documents.iter_mut() {
            Self::resolve_slot(
                self,
                &mut names,
                "correspondents",
                &mut document.correspondent,
            )
            .await?;
            Self::resolve_slot(
                self,
                &mut names,
                "document_types",
                &mut document.document_type,
            )
            .await?;
            Self::resolve_slot(
                self,
                &mut names,
                "storage_paths",
                &mut document.storage_path,
            )
            .await?;
            let mut tags = Vec::with_capacity(document.tags.len());
            for tag in document.tags.drain(..) {
                tags.push(self.resolve_value(&mut names, "tags", tag).await?);
            }
            document.tags = tags;
        }
        Ok(())
    }

    async fn resolve_slot(
        &self,
        names: &mut HashMap<(&str, u64), Value>,
        collection: &'static str,
        slot: &mut Option<Value>,
    ) -> Result<(), ArchiveError> {
        if let Some(value) = slot.take() {
            *slot = Some(self.resolve_value(names, collection, value).await?);
        }
        Ok(())
    }

    async fn resolve_value(
        &self,
        names: &mut HashMap<(&str, u64), Value>,
        collection: &'static str,
        value: Value,
    ) -> Result<Value, ArchiveError> {
        if value.get("name").and_then(Value::as_str).is_some() {
            return Ok(value);
        }
        let Some(id) = value.as_u64() else {
            return Ok(value);
        };
        if let Some(cached) = names.get(&(collection, id)) {
            return Ok(cached.clone());
        }
        let answer = self.get(&format!("/api/{collection}/{id}/")).await?;
        if answer.status == 404 {
            // The archive no longer has this correspondent, tag, storage path
            // or document type. The id stays and has no name, so the field is
            // empty and the sync continues (REQ-49).
            names.insert((collection, id), value.clone());
            return Ok(value);
        }
        if answer.status != 200 {
            return Err(ArchiveError::Status {
                status: answer.status,
                body: String::from_utf8_lossy(&answer.body).into_owned(),
            });
        }
        let resolved: Value = serde_json::from_slice(&answer.body)?;
        names.insert((collection, id), resolved.clone());
        Ok(resolved)
    }
}

impl Archive for HttpArchive {
    fn documents(&self) -> ArchiveFuture<'_, Vec<ArchiveDocument>> {
        Box::pin(self.visible_documents())
    }

    fn document(&self, id: u64) -> ArchiveFuture<'_, Option<ArchiveDocument>> {
        Box::pin(async move {
            let answer = self.get(&format!("/api/documents/{id}/")).await?;
            match answer.status {
                200 => {
                    let mut document =
                        ArchiveDocument::from_json(&serde_json::from_slice(&answer.body)?)?;
                    self.resolve_names(std::slice::from_mut(&mut document))
                        .await?;
                    Ok(Some(document))
                }
                404 => Ok(None),
                status => Err(ArchiveError::Status {
                    status,
                    body: String::from_utf8_lossy(&answer.body).into_owned(),
                }),
            }
        })
    }

    fn original(&self, id: u64) -> ArchiveFuture<'_, Option<ArchiveFile>> {
        Box::pin(async move {
            let answer = self
                .get(&format!("/api/documents/{id}/download/?original=true"))
                .await?;
            match answer.status {
                200 => Ok(Some(ArchiveFile {
                    media_type: answer
                        .content_type
                        .filter(|media_type| !media_type.trim().is_empty())
                        .unwrap_or_else(|| "application/octet-stream".to_string()),
                    bytes: answer.body,
                })),
                404 => Ok(None),
                status => Err(ArchiveError::Status {
                    status,
                    body: String::from_utf8_lossy(&answer.body).into_owned(),
                }),
            }
        })
    }
}

async fn exchange_http<S>(
    stream: S,
    archive: &HttpArchive,
    exchange: Exchange<'_>,
) -> Result<Answer, ArchiveError>
where
    S: AsyncRead + AsyncWrite + Unpin + Send + 'static,
{
    let io = TokioIo::new(stream);
    let (mut sender, connection) = hyper::client::conn::http1::handshake(io).await?;
    let connection = tokio::spawn(async move {
        let _ = connection.await;
    });
    // `exchange.path` is the API path (`/api/...`). The configured prefix, such
    // as a reverse-proxy subpath, is added once here.
    let uri = format!("{}{}", archive.endpoint.base, exchange.path);
    let request = Request::builder()
        .method(exchange.method)
        .uri(request_target(&uri))
        .header(HOST, &archive.endpoint.authority)
        .header(AUTHORIZATION, format!("Token {}", exchange.token))
        .body(Full::new(Bytes::new()))
        .map_err(|error| ArchiveError::Request(error.to_string()))?;
    let response = sender.send_request(request).await?;
    let status = response.status().as_u16();
    let content_type = response
        .headers()
        .get(hyper::header::CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .map(str::to_string);
    let body = read_answer(response.into_body()).await?;
    connection.abort();
    Ok(Answer {
        status,
        content_type,
        body,
    })
}

/// The TLS client for an `https` archive: the public roots, as the Docling
/// client uses.
#[allow(deprecated)] // ring is the only crypto provider in the Rinnsal binaries
fn tls_config() -> Result<rustls::ClientConfig, ArchiveError> {
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let mut roots = rustls::RootCertStore::empty();
    roots.extend(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());
    let config = rustls::ClientConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()?
        .with_root_certificates(roots)
        .with_no_client_auth();
    Ok(config)
}

/// The request target of one archive read: the path and its query.
fn request_target(uri: &str) -> hyper::Uri {
    uri.parse().unwrap_or_else(|_| hyper::Uri::from_static("/"))
}

async fn read_answer<B>(mut body: B) -> Result<Vec<u8>, ArchiveError>
where
    B: hyper::body::Body<Data = Bytes> + Unpin,
    B::Error: Into<ArchiveError>,
{
    let mut data = Vec::new();
    while let Some(frame) = body.frame().await {
        if let Ok(chunk) = frame.map_err(Into::into)?.into_data() {
            if chunk.len() > MAX_ANSWER_BYTES.saturating_sub(data.len()) {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::InvalidData,
                    "the archive's answer exceeds its byte limit",
                )
                .into());
            }
            data.extend_from_slice(&chunk);
        }
    }
    Ok(data)
}

/// The tags of a document as their names, in the archive's order (REQ-49).
pub fn tag_names(document: &ArchiveDocument) -> Vec<String> {
    document
        .tags
        .iter()
        .filter_map(ArchiveDocument::reference_name)
        .collect()
}
