//! The Docling conversion client (4.4).
//!
//! One file is sent to docling-serve's async file endpoint and the task is
//! polled until it finishes, while the wait budget from [`crate::pagecount`] is
//! also the moment this client stops. Only a `success` result with
//! `document.json_content` becomes an item, and picture data is removed before
//! the document leaves this process.

use std::fmt;
use std::sync::Arc;
use std::time::Duration;

use http_body_util::{BodyExt, Full};
use hyper::body::Bytes;
use hyper::header::{CONTENT_TYPE, HOST};
use hyper::{Method, Request};
use hyper_util::rt::TokioIo;
use rustls::pki_types::ServerName;
use rustls::{ClientConfig, RootCertStore};
use serde_json::Value;
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::net::TcpStream;
use tokio_rustls::TlsConnector;

use crate::config::DoclingConfig;
use crate::conversion::{
    ConversionFuture, ConversionKind, ConversionRequest, ConvertedPart, Converter,
};
use crate::pagecount;

/// The format a converted document is delivered as.
pub const DOCLING_FORMAT: &str = "application/vnd.docling.document+json";

/// How often the client asks a running task for its status.
const POLL_INTERVAL: Duration = Duration::from_millis(500);

const BOUNDARY: &str = "hausteich-docling-boundary";

/// Errors talking to the Docling process. None of these reaches Hausteich; a
/// conversion failure leaves the part in its parent's list.
#[derive(Debug, thiserror::Error)]
pub enum DoclingError {
    #[error("invalid docling URL: {0}")]
    Url(String),
    #[error("docling TLS error: {0}")]
    Tls(#[from] rustls::Error),
    #[error("docling I/O error: {0}")]
    Io(#[from] std::io::Error),
    #[error("docling HTTP error: {0}")]
    Http(#[from] hyper::Error),
    #[error("invalid docling JSON: {0}")]
    Json(#[from] serde_json::Error),
    #[error("docling answered HTTP {status}: {body}")]
    Status { status: u16, body: String },
    #[error("docling task id is not usable in a path: {0}")]
    TaskId(String),
    #[error("docling answer is missing {0}")]
    Missing(&'static str),
}

enum Scheme {
    Http,
    Https,
}

struct Endpoint {
    scheme: Scheme,
    host: String,
    port: u16,
    /// A path prefix from the configured URL, without a trailing slash.
    base: String,
    authority: String,
}

impl Endpoint {
    fn parse(url: &str) -> Result<Self, DoclingError> {
        let uri: hyper::Uri = url
            .parse()
            .map_err(|_| DoclingError::Url(url.to_string()))?;
        let scheme = match uri.scheme_str() {
            Some("http") => Scheme::Http,
            Some("https") => Scheme::Https,
            _ => return Err(DoclingError::Url(url.to_string())),
        };
        let host = uri
            .host()
            .ok_or_else(|| DoclingError::Url(url.to_string()))?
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
            .ok_or_else(|| DoclingError::Url(url.to_string()))?
            .as_str()
            .to_string();
        let base = uri.path().trim_end_matches('/').to_string();
        Ok(Self {
            scheme,
            host,
            port,
            base,
            authority,
        })
    }

    fn path(&self, suffix: &str) -> String {
        format!("{}{suffix}", self.base)
    }
}

struct Response {
    status: u16,
    body: Vec<u8>,
}

/// The Docling conversion process as one Rinnsal sees it. The queue is held
/// for a whole submit-and-poll, so a second file, including a standalone
/// picture, never starts while one task is open.
pub struct DoclingConverter {
    endpoint: Endpoint,
    api_key: String,
    queue: tokio::sync::Mutex<()>,
}

impl fmt::Debug for DoclingConverter {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("DoclingConverter")
            .field("endpoint", &self.endpoint.authority)
            .field("api_key", &"<redacted>")
            .finish()
    }
}

impl DoclingConverter {
    pub fn new(config: &DoclingConfig) -> Result<Self, DoclingError> {
        Ok(Self {
            endpoint: Endpoint::parse(&config.url)?,
            api_key: config.api_key.clone(),
            queue: tokio::sync::Mutex::new(()),
        })
    }

    async fn convert_document(
        &self,
        request: ConversionRequest<'_>,
        timeout_seconds: u64,
    ) -> Result<Option<ConvertedPart>, DoclingError> {
        let task_id = self.submit(request, timeout_seconds).await?;
        loop {
            match self.poll(&task_id).await? {
                status if status == "success" => break,
                status if matches!(status.as_str(), "failure" | "partial_success" | "skipped") => {
                    return Ok(None)
                }
                _ => tokio::time::sleep(POLL_INTERVAL).await,
            }
        }
        let result = self.result(&task_id).await?;
        if result.get("status").and_then(Value::as_str) != Some("success") {
            return Ok(None);
        }
        let Some(mut document) = result
            .get("document")
            .and_then(|document| document.get("json_content"))
            .cloned()
        else {
            return Ok(None);
        };
        strip_picture_data(&mut document);
        Ok(Some(ConvertedPart {
            format: DOCLING_FORMAT.to_string(),
            text: serde_json::to_string(&document)?,
        }))
    }

    async fn submit(
        &self,
        request: ConversionRequest<'_>,
        timeout_seconds: u64,
    ) -> Result<String, DoclingError> {
        let (content_type, body) = multipart(request, timeout_seconds);
        let response = self
            .send(
                Method::POST,
                &self.endpoint.path("/v1/convert/file/async"),
                Some(&content_type),
                Some(&body),
            )
            .await?;
        require_success(&response)?;
        let value: Value = serde_json::from_slice(&response.body)?;
        value
            .get("task_id")
            .and_then(Value::as_str)
            .map(str::to_string)
            .ok_or(DoclingError::Missing("task_id"))
    }

    async fn poll(&self, task_id: &str) -> Result<String, DoclingError> {
        let response = self
            .send(Method::GET, &self.poll_path(task_id)?, None, None)
            .await?;
        require_success(&response)?;
        let value: Value = serde_json::from_slice(&response.body)?;
        value
            .get("task_status")
            .and_then(Value::as_str)
            .map(str::to_string)
            .ok_or(DoclingError::Missing("task_status"))
    }

    async fn result(&self, task_id: &str) -> Result<Value, DoclingError> {
        let response = self
            .send(Method::GET, &self.result_path(task_id)?, None, None)
            .await?;
        require_success(&response)?;
        Ok(serde_json::from_slice(&response.body)?)
    }

    fn poll_path(&self, task_id: &str) -> Result<String, DoclingError> {
        checked_task_id(task_id)?;
        Ok(self.endpoint.path(&format!("/v1/status/poll/{task_id}")))
    }

    fn result_path(&self, task_id: &str) -> Result<String, DoclingError> {
        checked_task_id(task_id)?;
        Ok(self.endpoint.path(&format!("/v1/result/{task_id}")))
    }

    async fn send(
        &self,
        method: Method,
        path: &str,
        content_type: Option<&str>,
        body: Option<&[u8]>,
    ) -> Result<Response, DoclingError> {
        let mut builder = Request::builder()
            .method(method)
            .uri(path)
            .header(HOST, &self.endpoint.authority)
            .header("X-Api-Key", &self.api_key);
        if let Some(content_type) = content_type {
            builder = builder.header(CONTENT_TYPE, content_type);
        }
        let request = builder
            .body(Full::new(Bytes::copy_from_slice(body.unwrap_or_default())))
            .map_err(|error| DoclingError::Url(error.to_string()))?;

        match self.endpoint.scheme {
            Scheme::Http => {
                let stream =
                    TcpStream::connect((self.endpoint.host.as_str(), self.endpoint.port)).await?;
                exchange(stream, request).await
            }
            Scheme::Https => {
                let stream =
                    TcpStream::connect((self.endpoint.host.as_str(), self.endpoint.port)).await?;
                let server_name = ServerName::try_from(self.endpoint.host.clone())
                    .map_err(|_| DoclingError::Url(self.endpoint.host.clone()))?;
                let connector = TlsConnector::from(Arc::new(tls_config()?));
                let stream = connector.connect(server_name, stream).await?;
                exchange(stream, request).await
            }
        }
    }
}

impl Converter for DoclingConverter {
    fn convert<'a>(&'a self, request: ConversionRequest<'a>) -> ConversionFuture<'a> {
        Box::pin(async move {
            if request.kind != ConversionKind::Document {
                // A standalone picture is the OCR call (4.5), not this one.
                return None;
            }
            let seconds = pagecount::budget_seconds(request.media_type, request.bytes);
            let _permit = self.queue.lock().await;
            match tokio::time::timeout(
                Duration::from_secs(seconds),
                self.convert_document(request, seconds),
            )
            .await
            {
                Ok(Ok(converted)) => converted,
                Ok(Err(_)) | Err(_) => None,
            }
        })
    }
}

#[allow(deprecated)] // ring is the only crypto provider compiled into the client
fn tls_config() -> Result<ClientConfig, DoclingError> {
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let mut roots = RootCertStore::empty();
    roots.extend(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());
    let config = ClientConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()?
        .with_root_certificates(roots)
        .with_no_client_auth();
    Ok(config)
}

async fn exchange<S>(stream: S, request: Request<Full<Bytes>>) -> Result<Response, DoclingError>
where
    S: AsyncRead + AsyncWrite + Unpin + Send + 'static,
{
    let io = TokioIo::new(stream);
    let (mut sender, connection) = hyper::client::conn::http1::handshake(io).await?;
    let connection = tokio::spawn(async move {
        let _ = connection.await;
    });
    let response = sender.send_request(request).await?;
    let status = response.status().as_u16();
    let body = response.into_body().collect().await?.to_bytes().to_vec();
    connection.abort();
    Ok(Response { status, body })
}

fn require_success(response: &Response) -> Result<(), DoclingError> {
    if response.status == 200 {
        return Ok(());
    }
    Err(DoclingError::Status {
        status: response.status,
        body: String::from_utf8_lossy(&response.body).into_owned(),
    })
}

fn checked_task_id(task_id: &str) -> Result<(), DoclingError> {
    if !task_id.is_empty()
        && task_id
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-' || byte == b'_')
    {
        Ok(())
    } else {
        Err(DoclingError::TaskId(task_id.to_string()))
    }
}

/// Builds the async file request: the options of REQ-113, the page budget of
/// REQ-114, and one `files` part.
fn multipart(request: ConversionRequest<'_>, timeout_seconds: u64) -> (String, Vec<u8>) {
    let mut body = Vec::new();
    let fields: [(&str, &str); 17] = [
        ("to_formats", "json"),
        ("image_export_mode", "placeholder"),
        ("include_images", "false"),
        ("do_ocr", "true"),
        ("force_ocr", "false"),
        ("ocr_preset", "auto"),
        ("ocr_lang", "en"),
        ("ocr_lang", "de"),
        ("ocr_lang", "es"),
        ("ocr_lang", "pt"),
        ("pipeline", "standard"),
        ("do_pdf_heading_hierarchy", "true"),
        ("table_mode", "accurate"),
        ("do_picture_description", "false"),
        ("do_picture_classification", "false"),
        ("do_chart_extraction", "false"),
        ("do_formula_enrichment", "false"),
    ];
    let timeout = timeout_seconds.to_string();
    for (name, value) in fields {
        push_field(&mut body, name, value);
    }
    push_field(&mut body, "document_timeout", &timeout);

    let filename = safe_filename(request.name);
    body.extend_from_slice(format!("--{BOUNDARY}\r\n").as_bytes());
    body.extend_from_slice(
        format!("Content-Disposition: form-data; name=\"files\"; filename=\"{filename}\"\r\n")
            .as_bytes(),
    );
    body.extend_from_slice(format!("Content-Type: {}\r\n\r\n", request.media_type).as_bytes());
    body.extend_from_slice(request.bytes);
    body.extend_from_slice(format!("\r\n--{BOUNDARY}--\r\n").as_bytes());

    let content_type = format!("multipart/form-data; boundary={BOUNDARY}");
    (content_type, body)
}

fn push_field(body: &mut Vec<u8>, name: &str, value: &str) {
    body.extend_from_slice(format!("--{BOUNDARY}\r\n").as_bytes());
    body.extend_from_slice(
        format!("Content-Disposition: form-data; name=\"{name}\"\r\n\r\n").as_bytes(),
    );
    body.extend_from_slice(value.as_bytes());
    body.extend_from_slice(b"\r\n");
}

fn safe_filename(name: &str) -> String {
    name.chars()
        .map(|character| match character {
            '"' | '\\' | '\r' | '\n' => '_',
            other => other,
        })
        .collect()
}

/// Removes picture data, including page images, from a Docling document: the
/// pond holds text only (REQ-54).
fn strip_picture_data(value: &mut Value) {
    match value {
        Value::Object(map) => {
            map.remove("image");
            map.remove("page_image");
            for value in map.values_mut() {
                strip_picture_data(value);
            }
        }
        Value::Array(values) => {
            for value in values {
                strip_picture_data(value);
            }
        }
        _ => {}
    }
}
