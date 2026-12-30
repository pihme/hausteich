//! The Docling conversion client (4.4, 4.5).
//!
//! One file is sent to docling-serve's async file endpoint and the task is
//! polled until it finishes. The wait is the budget on the conversion request,
//! and that is also the moment this client stops. A document is delivered only
//! when a `success` result carries `document.json_content`, and picture data is
//! removed before the document leaves this process. A standalone picture uses
//! the same call asking for `text`: the reading in `document.text_content` is
//! delivered when it holds at least [`MIN_PICTURE_WORDS`] words, and the
//! Docling document is dropped. Documents and pictures share one queue, so only
//! one file is open at a time.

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

use crate::conversion::{
    ConversionFuture, ConversionKind, ConversionRequest, ConvertedPart, Converter,
};
use crate::DoclingConfig;

/// The format a converted document is delivered as.
pub const DOCLING_FORMAT: &str = "application/vnd.docling.document+json";

/// The format a picture's reading is delivered as (4.5).
pub const OCR_FORMAT: &str = "text/plain";

/// The fewest whitespace-separated words on a picture that make it an item
/// (4.5, REQ-38). The 15-word rule is the only relevance rule.
pub const MIN_PICTURE_WORDS: usize = 15;

/// The format a document conversion asks for.
const DOCUMENT_FORMATS: &str = "json";
/// The format a picture call asks for: the reading, not a document.
const PICTURE_FORMATS: &str = "text";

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

/// The queue every Docling call in this process takes its permit from.
///
/// REQ-112 allows one file in flight per Rinnsal process, and the IMAP
/// Rinnsal runs several conversion clients in one process: the sync and the
/// fetch task each hold their own. One queue per process keeps documents and
/// pictures — from either — from overlapping.
static DOCLING_QUEUE: std::sync::OnceLock<tokio::sync::Mutex<()>> = std::sync::OnceLock::new();

fn docling_queue() -> &'static tokio::sync::Mutex<()> {
    DOCLING_QUEUE.get_or_init(|| tokio::sync::Mutex::new(()))
}

/// The Docling conversion process as one Rinnsal sees it. A call takes the
/// process-wide queue for a whole submit-and-poll, so a second file, including
/// a standalone picture, never starts while one task is open.
pub struct DoclingConverter {
    endpoint: Endpoint,
    api_key: String,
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
        })
    }

    async fn convert_document(
        &self,
        request: ConversionRequest<'_>,
        timeout_seconds: u64,
    ) -> Result<Option<ConvertedPart>, DoclingError> {
        let task_id = self
            .submit(request, timeout_seconds, DOCUMENT_FORMATS)
            .await?;
        if !self.wait_for_success(&task_id).await? {
            return Ok(None);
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

    /// Reads a standalone picture (4.5). The same async call asks for text, and
    /// the answer is the OCR reading in `text_content`; the Docling document is
    /// dropped. A reading below [`MIN_PICTURE_WORDS`] is no item.
    async fn read_picture(
        &self,
        request: ConversionRequest<'_>,
        timeout_seconds: u64,
    ) -> Result<Option<ConvertedPart>, DoclingError> {
        let task_id = self
            .submit(request, timeout_seconds, PICTURE_FORMATS)
            .await?;
        if !self.wait_for_success(&task_id).await? {
            return Ok(None);
        }
        let result = self.result(&task_id).await?;
        if result.get("status").and_then(Value::as_str) != Some("success") {
            return Ok(None);
        }
        let Some(text) = result
            .get("document")
            .and_then(|document| document.get("text_content"))
            .and_then(Value::as_str)
        else {
            return Ok(None);
        };
        if text.split_whitespace().count() < MIN_PICTURE_WORDS {
            return Ok(None);
        }
        Ok(Some(ConvertedPart {
            format: OCR_FORMAT.to_string(),
            text: text.to_string(),
        }))
    }

    /// Polls a task until it reports a terminal status. `true` is `success`;
    /// every other terminal status is no item.
    async fn wait_for_success(&self, task_id: &str) -> Result<bool, DoclingError> {
        loop {
            match self.poll(task_id).await?.as_str() {
                "success" => return Ok(true),
                "failure" | "partial_success" | "skipped" => return Ok(false),
                _ => tokio::time::sleep(POLL_INTERVAL).await,
            }
        }
    }

    async fn submit(
        &self,
        request: ConversionRequest<'_>,
        timeout_seconds: u64,
        to_formats: &str,
    ) -> Result<String, DoclingError> {
        let (content_type, body) = multipart(request, timeout_seconds, to_formats);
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
            // The Rinnsal counted pages before the call. Counting them again
            // would ignore the budget on the request.
            let seconds = request.budget_seconds;
            // One file at a time, pictures included: a picture call waits while
            // a document conversion is open and the other way round (REQ-55,
            // REQ-112). The permit is held across the whole submit-and-poll, so
            // a second file never starts while one task is open.
            let _permit = docling_queue().lock().await;
            let call = async {
                match request.kind {
                    ConversionKind::Document => self.convert_document(request, seconds).await,
                    ConversionKind::Picture => self.read_picture(request, seconds).await,
                }
            };
            match tokio::time::timeout(Duration::from_secs(seconds), call).await {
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
    let body = read_response_body(response.into_body(), MAX_RESPONSE_BYTES).await?;
    connection.abort();
    Ok(Response { status, body })
}

/// Largest answer read from the conversion process.
const MAX_RESPONSE_BYTES: usize = 200 * 1024 * 1024;

async fn read_response_body<B>(mut body: B, limit: usize) -> Result<Vec<u8>, DoclingError>
where
    B: hyper::body::Body<Data = Bytes> + Unpin,
    B::Error: Into<DoclingError>,
{
    let mut data = Vec::new();
    while let Some(frame) = body.frame().await {
        if let Ok(chunk) = frame.map_err(Into::into)?.into_data() {
            if chunk.len() > limit.saturating_sub(data.len()) {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::InvalidData,
                    "docling answer exceeds its byte limit",
                )
                .into());
            }
            data.extend_from_slice(&chunk);
        }
    }
    Ok(data)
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
/// REQ-114, and one `files` part. A picture call is the same request with
/// `to_formats=text` (REQ-115); only the format asked for differs.
fn multipart(
    request: ConversionRequest<'_>,
    timeout_seconds: u64,
    to_formats: &str,
) -> (String, Vec<u8>) {
    let mut body = Vec::new();
    let fields: [(&str, &str); 17] = [
        ("to_formats", to_formats),
        ("image_export_mode", "placeholder"),
        ("include_images", "false"),
        ("do_ocr", "true"),
        ("force_ocr", "false"),
        ("ocr_preset", "easyocr"),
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

#[cfg(test)]
mod response_tests {
    use super::*;

    use serde_json::json;

    #[tokio::test]
    async fn a_conversion_answer_is_read_only_up_to_the_limit() {
        let body = || {
            Full::new(Bytes::from_static(b"0123456789"))
                .map_err(|never| -> DoclingError { match never {} })
        };
        assert_eq!(
            read_response_body(body(), 10).await.expect("exact answer"),
            b"0123456789"
        );
        assert!(read_response_body(body(), 9).await.is_err());
        assert!(read_response_body(body(), 0).await.is_err());
        assert_eq!(
            read_response_body(
                Full::new(Bytes::new()).map_err(|never| -> DoclingError { match never {} }),
                0
            )
            .await
            .expect("empty answer"),
            b""
        );
    }

    #[test]
    fn picture_data_is_stripped_wherever_it_sits() {
        let mut document = json!({
            "schema_name": "DoclingDocument",
            "image": {"uri": "data:image/png;base64,iVBORw0KGgo="},
            "page_image": {"uri": "data:image/png;base64,iVBORw0KGgo="},
            "body": {
                "self_ref": "#/body",
                "children": [{"$ref": "#/texts/0"}, {"$ref": "#/pictures/0"}]
            },
            "texts": [{
                "self_ref": "#/texts/0",
                "label": "text",
                "text": "The offer for the heat pump is cheaper than last year.",
                "prov": [{"page_no": 1}]
            }],
            "pictures": [{
                "self_ref": "#/pictures/0",
                "label": "picture",
                "image": {"uri": "data:image/png;base64,iVBORw0KGgo="},
                "page_image": {"uri": "data:image/png;base64,iVBORw0KGgo="}
            }],
            "pages": [{
                "page_no": 1,
                "image": {"size": {"width": 1, "height": 1}, "uri": "data:image/png;base64,iVBORw0KGgo="}
            }],
            "array_of_pictures": [
                {"image": {"uri": "data:image/png;base64,AAAA"}, "label": "kept"},
                [{"page_image": {"uri": "data:image/png;base64,BBBB"}}]
            ]
        });

        strip_picture_data(&mut document);

        assert_eq!(
            document,
            json!({
                "schema_name": "DoclingDocument",
                "body": {
                    "self_ref": "#/body",
                    "children": [{"$ref": "#/texts/0"}, {"$ref": "#/pictures/0"}]
                },
                "texts": [{
                    "self_ref": "#/texts/0",
                    "label": "text",
                    "text": "The offer for the heat pump is cheaper than last year.",
                    "prov": [{"page_no": 1}]
                }],
                "pictures": [{
                    "self_ref": "#/pictures/0",
                    "label": "picture"
                }],
                "pages": [{
                    "page_no": 1
                }],
                "array_of_pictures": [
                    {"label": "kept"},
                    [{}]
                ]
            })
        );
    }

    #[test]
    fn stripping_keeps_keys_that_only_contain_image_or_page_image() {
        let mut document = json!({
            "image_uri": "data:image/png;base64,iVBORw0KGgo=",
            "page_image_uri": "data:image/png;base64,iVBORw0KGgo=",
            "images": [{"image": {"uri": "data:image/png;base64,AAAA"}, "caption": "kept"}],
            "picture": {"caption": "a kept caption", "imaged": true},
            "texts": ["plain", "strings", "survive", null, 42, 1.5, true, [["deep"]]]
        });

        strip_picture_data(&mut document);

        assert_eq!(
            document,
            json!({
                "image_uri": "data:image/png;base64,iVBORw0KGgo=",
                "page_image_uri": "data:image/png;base64,iVBORw0KGgo=",
                "images": [{"caption": "kept"}],
                "picture": {"caption": "a kept caption", "imaged": true},
                "texts": ["plain", "strings", "survive", null, 42, 1.5, true, [["deep"]]]
            })
        );
    }
}
