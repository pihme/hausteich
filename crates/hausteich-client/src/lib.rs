//! Pinned HTTPS client for Hausteich.
//!
//! Rinnsale are configured with the server URL and the SHA-256 fingerprint of the
//! server's self-signed certificate. This crate implements that pinning directly:
//! the certificate must match the configured fingerprint, no CA trust store is used.

pub mod content_hash;

use std::fmt;
use std::sync::Arc;
use std::time::Duration;

use http_body_util::{BodyExt, Full};
use hyper::body::Bytes;
use hyper::header::{AUTHORIZATION, CONTENT_TYPE, HOST, RETRY_AFTER};
use hyper::Request;
use hyper_util::rt::TokioIo;
use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use rustls::pki_types::{CertificateDer, ServerName, UnixTime};
use rustls::{ClientConfig, DigitallySignedStruct, Error as TlsError, SignatureScheme};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use tokio::net::TcpStream;
use tokio_rustls::TlsConnector;

/// Error returned by the pinned HTTPS client.
#[derive(Debug, thiserror::Error)]
pub enum ClientError {
    #[error("server URL must be an https URL with a host: {0}")]
    InvalidUrl(String),
    #[error("invalid SHA-256 fingerprint: {0}")]
    InvalidFingerprint(String),
    #[error("invalid HTTP request: {0}")]
    InvalidRequest(String),
    #[error("TLS error: {0}")]
    Tls(#[from] TlsError),
    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),
    #[error("HTTP error: {0}")]
    Http(#[from] hyper::Error),
    #[error("invalid JSON response: {0}")]
    Json(#[from] serde_json::Error),
    #[error("unexpected HTTP status {status}: {body}")]
    UnexpectedStatus { status: u16, body: String },
}

/// A proposed source in a Rinnsal registration.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProposedSource {
    pub name: String,
    pub kind: String,
}

/// The registration id and secret returned by `POST /v1/registrations`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RegistrationResponse {
    pub registration_id: String,
    pub secret: String,
}

/// A source returned after approval, with its own source token.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ApprovedSource {
    pub id: String,
    pub name: String,
    pub kind: String,
    pub token: String,
}

/// The answer to `GET /v1/registrations/{registration}`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum RegistrationState {
    Pending,
    Approved { sources: Vec<ApprovedSource> },
    Denied,
}

/// An item delivered through `PUT /v1/sources/{source}/items/{id}`.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct ItemPayload {
    pub version: String,
    pub format: String,
    pub text: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub author: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub date: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub container: Option<String>,
    #[serde(default)]
    pub tags: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub privacy: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub role: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub parent: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub locator: Option<String>,
    /// The lowercase hex SHA-256 of the item's original bytes. Hausteich stores
    /// it as given and matches it for the copies read (REQ-120).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub content_hash: Option<String>,
    #[serde(default)]
    pub fields: serde_json::Map<String, serde_json::Value>,
}

/// One entry from `GET /v1/sources/{source}/items`: every stored attribute
/// except `text` and `format`. The IMAP Rinnsal reads `fields.flags` from a list
/// entry to compare the mailbox flags without fetching a message body, and
/// `parent` to find an attachment item's message.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ItemSummary {
    pub id: String,
    pub version: String,
    #[serde(default)]
    pub title: Option<String>,
    #[serde(default)]
    pub author: Option<String>,
    #[serde(default)]
    pub date: Option<String>,
    #[serde(default)]
    pub container: Option<String>,
    #[serde(default)]
    pub tags: Vec<String>,
    #[serde(default)]
    pub privacy: Option<String>,
    #[serde(default)]
    pub role: Option<String>,
    #[serde(default)]
    pub parent: Option<String>,
    #[serde(default)]
    pub locator: Option<String>,
    /// The lowercase hex SHA-256 of the item's original bytes. It is absent on
    /// an item stored before the hash existed, and on one whose Rinnsal has not
    /// written it yet; the Rinnsal patches it the next time it reads the body.
    #[serde(default)]
    pub content_hash: Option<String>,
    #[serde(default)]
    pub fields: serde_json::Map<String, serde_json::Value>,
}

#[derive(Debug, Deserialize)]
struct ItemListResponse {
    items: Vec<ItemSummary>,
}

/// Header media type used by fetch PUTs that report a non-original result
/// (`gone` or `too_large`) instead of raw original bytes.
pub const FETCH_RESULT_MEDIA_TYPE: &str = "application/vnd.hausteich.fetch-result+json";

/// The task returned by the source's open `GET /v1/sources/{source}/fetches`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FetchTask {
    pub fetch_id: String,
    pub id: String,
    #[serde(default)]
    pub locator: Option<String>,
}

/// Raw HTTP response returned by [`PinnedClient::send`].
#[derive(Debug, Clone)]
pub struct ClientResponse {
    pub status: u16,
    pub body: Vec<u8>,
    pub content_type: Option<String>,
    pub retry_after: Option<u64>,
}

impl ClientResponse {
    pub fn text(&self) -> String {
        String::from_utf8_lossy(&self.body).into_owned()
    }

    pub fn json<T: DeserializeOwned>(&self) -> Result<T, ClientError> {
        Ok(serde_json::from_slice(&self.body)?)
    }
}

/// HTTPS client that pins the server certificate's SHA-256 fingerprint.
#[derive(Clone)]
pub struct PinnedClient {
    authority: String,
    host: String,
    port: u16,
    tls_config: Arc<ClientConfig>,
}

impl PinnedClient {
    /// Creates a client that only accepts a certificate whose DER SHA-256 matches
    /// `fingerprint`. Hex digits may be separated by `:` or whitespace.
    pub fn new(server_url: &str, fingerprint: &str) -> Result<Self, ClientError> {
        let uri: hyper::Uri = server_url
            .parse()
            .map_err(|_| ClientError::InvalidUrl(server_url.to_string()))?;
        if uri.scheme_str() != Some("https") {
            return Err(ClientError::InvalidUrl(server_url.to_string()));
        }
        let authority = uri
            .authority()
            .ok_or_else(|| ClientError::InvalidUrl(server_url.to_string()))?
            .as_str()
            .to_string();
        let host = uri
            .host()
            .ok_or_else(|| ClientError::InvalidUrl(server_url.to_string()))?
            .to_string();
        let port = uri.port_u16().unwrap_or(443);
        let expected = parse_fingerprint(fingerprint)?;

        let provider = ring_provider();
        let verifier = Arc::new(FingerprintVerifier {
            expected,
            provider: Arc::clone(&provider),
        });
        let tls_config = ClientConfig::builder_with_provider(provider)
            .with_safe_default_protocol_versions()
            .map_err(|e| ClientError::InvalidRequest(e.to_string()))?
            .dangerous()
            .with_custom_certificate_verifier(verifier)
            .with_no_client_auth();

        Ok(Self {
            authority,
            host,
            port,
            tls_config: Arc::new(tls_config),
        })
    }

    /// `https://` plus the host this client sends in the `Host` header.
    pub fn origin(&self) -> String {
        format!("https://{}", self.authority)
    }

    /// Sends one HTTP/1.1 request over a freshly pinned TLS connection.
    pub async fn send(
        &self,
        method: &str,
        path: &str,
        bearer: Option<&str>,
        content_type: Option<&str>,
        body: Option<&[u8]>,
    ) -> Result<ClientResponse, ClientError> {
        self.send_with_headers(method, path, bearer, content_type, &[], body)
            .await
    }

    /// Sends one HTTP/1.1 request with extra headers over a freshly pinned TLS connection.
    pub async fn send_with_headers(
        &self,
        method: &str,
        path: &str,
        bearer: Option<&str>,
        content_type: Option<&str>,
        extra_headers: &[(&str, &str)],
        body: Option<&[u8]>,
    ) -> Result<ClientResponse, ClientError> {
        if !path.starts_with('/') {
            return Err(ClientError::InvalidRequest(
                "path must start with '/'".to_string(),
            ));
        }

        let tcp = TcpStream::connect((self.host.as_str(), self.port)).await?;
        let server_name = ServerName::try_from(self.host.clone())
            .map_err(|e| ClientError::InvalidRequest(e.to_string()))?;
        let connector = TlsConnector::from(self.tls_config.clone());
        let tls = connector.connect(server_name, tcp).await?;
        let io = TokioIo::new(tls);

        let (mut sender, connection) = hyper::client::conn::http1::handshake(io).await?;
        let _connection_guard = ConnectionTask(tokio::spawn(async move {
            let _ = connection.await;
        }));

        let mut builder = Request::builder()
            .method(method)
            .uri(path)
            .header(HOST, &self.authority);
        if let Some(token) = bearer {
            builder = builder.header(AUTHORIZATION, format!("Bearer {token}"));
        }
        if let Some(content_type) = content_type {
            builder = builder.header(CONTENT_TYPE, content_type);
        }
        for (name, value) in extra_headers {
            builder = builder.header(*name, *value);
        }
        let request = builder
            .body(Full::new(Bytes::copy_from_slice(body.unwrap_or_default())))
            .map_err(|e| ClientError::InvalidRequest(e.to_string()))?;

        let response = sender.send_request(request).await?;
        let status = response.status().as_u16();
        let content_type = response
            .headers()
            .get(CONTENT_TYPE)
            .and_then(|value| value.to_str().ok())
            .map(str::to_string);
        let retry_after = response
            .headers()
            .get(RETRY_AFTER)
            .and_then(|value| value.to_str().ok())
            .and_then(|value| value.trim().parse::<u64>().ok());
        let body = response.into_body().collect().await?.to_bytes().to_vec();
        Ok(ClientResponse {
            status,
            body,
            content_type,
            retry_after,
        })
    }

    pub async fn get(&self, path: &str) -> Result<ClientResponse, ClientError> {
        self.send("GET", path, None, None, None).await
    }

    /// A `GET` that carries a bearer token when one is given.
    pub async fn get_with_token(
        &self,
        path: &str,
        token: Option<&str>,
    ) -> Result<ClientResponse, ClientError> {
        self.send("GET", path, token, None, None).await
    }

    pub async fn post_json<T: Serialize>(
        &self,
        path: &str,
        value: &T,
    ) -> Result<ClientResponse, ClientError> {
        let body = serde_json::to_vec(value)?;
        self.send("POST", path, None, Some("application/json"), Some(&body))
            .await
    }

    /// Posts an `application/x-www-form-urlencoded` body.
    ///
    /// Sets `Origin` to [`PinnedClient::origin`], as a browser does for a same-origin form.
    pub async fn post_form(
        &self,
        path: &str,
        fields: &[(&str, &str)],
    ) -> Result<ClientResponse, ClientError> {
        let body = form_urlencoded::Serializer::new(String::new())
            .extend_pairs(fields.iter().copied())
            .finish();
        let origin = self.origin();
        self.send_with_headers(
            "POST",
            path,
            None,
            Some("application/x-www-form-urlencoded"),
            &[("origin", origin.as_str())],
            Some(body.as_bytes()),
        )
        .await
    }

    /// Delivers one item to a source using that source's token.
    pub async fn put_item(
        &self,
        source_id: &str,
        item_id: &str,
        token: &str,
        item: &ItemPayload,
    ) -> Result<ClientResponse, ClientError> {
        let path = format!(
            "/v1/sources/{}/items/{}",
            encode_path_segment(source_id),
            encode_path_segment(item_id)
        );
        let body = serde_json::to_vec(item)?;
        self.send(
            "PUT",
            &path,
            Some(token),
            Some("application/json"),
            Some(&body),
        )
        .await
    }

    /// Applies a partial update to one stored item using that source's token.
    /// Only the attributes in `patch` change; `fields` merges one level.
    pub async fn patch_item(
        &self,
        source_id: &str,
        item_id: &str,
        token: &str,
        patch: &serde_json::Value,
    ) -> Result<ClientResponse, ClientError> {
        let path = format!(
            "/v1/sources/{}/items/{}",
            encode_path_segment(source_id),
            encode_path_segment(item_id)
        );
        let body = serde_json::to_vec(patch)?;
        self.send(
            "PATCH",
            &path,
            Some(token),
            Some("application/json"),
            Some(&body),
        )
        .await
    }

    /// Deletes one item from a source using that source's token.
    pub async fn delete_item(
        &self,
        source_id: &str,
        item_id: &str,
        token: &str,
    ) -> Result<ClientResponse, ClientError> {
        let path = format!(
            "/v1/sources/{}/items/{}",
            encode_path_segment(source_id),
            encode_path_segment(item_id)
        );
        self.send("DELETE", &path, Some(token), None, None).await
    }

    /// Lists one page of a source's items in id order, starting after `after`.
    /// No token is sent, so the list is the open home-network read.
    pub async fn list_items(
        &self,
        source_id: &str,
        after: Option<&str>,
        limit: usize,
    ) -> Result<Vec<ItemSummary>, ClientError> {
        self.list_items_page(source_id, after, limit, None).await
    }

    async fn list_items_page(
        &self,
        source_id: &str,
        after: Option<&str>,
        limit: usize,
        token: Option<&str>,
    ) -> Result<Vec<ItemSummary>, ClientError> {
        let mut path = format!(
            "/v1/sources/{}/items?limit={limit}",
            encode_path_segment(source_id)
        );
        if let Some(after) = after {
            path.push_str("&after=");
            path.push_str(&encode_path_segment(after));
        }
        let response = self.send("GET", &path, token, None, None).await?;
        if response.status != 200 {
            return Err(ClientError::UnexpectedStatus {
                status: response.status,
                body: response.text(),
            });
        }
        let body: ItemListResponse = response.json()?;
        Ok(body.items)
    }

    /// Lists all of a source's items by paging through the item list.
    pub async fn list_all_items(&self, source_id: &str) -> Result<Vec<ItemSummary>, ClientError> {
        self.list_items_paged(source_id, None).await
    }

    /// Lists all of a source's items, seen as that source: every page carries
    /// the source's token. Hausteich refuses a token it does not know, or one of
    /// another source, with `401` or `403`, and a source's Rinnsal reports that
    /// as the source's own refusal.
    pub async fn list_items_with_token(
        &self,
        source_id: &str,
        token: &str,
    ) -> Result<Vec<ItemSummary>, ClientError> {
        self.list_items_paged(source_id, Some(token)).await
    }

    async fn list_items_paged(
        &self,
        source_id: &str,
        token: Option<&str>,
    ) -> Result<Vec<ItemSummary>, ClientError> {
        const PAGE_LIMIT: usize = 100;
        let mut items = Vec::new();
        let mut after: Option<String> = None;
        loop {
            let page = self
                .list_items_page(source_id, after.as_deref(), PAGE_LIMIT, token)
                .await?;
            let page_len = page.len();
            if let Some(last) = page.last() {
                after = Some(last.id.clone());
            }
            items.extend(page);
            if page_len < PAGE_LIMIT {
                break;
            }
        }
        Ok(items)
    }

    /// Holds the source's fetch long-poll open until Hausteich hands out a
    /// fetch task. Dropping the returned future closes the connection.
    pub async fn long_poll_fetch(
        &self,
        source_id: &str,
        token: &str,
    ) -> Result<FetchTask, ClientError> {
        let path = format!("/v1/sources/{}/fetches", encode_path_segment(source_id));
        let response = self.send("GET", &path, Some(token), None, None).await?;
        if response.status != 200 {
            return Err(ClientError::UnexpectedStatus {
                status: response.status,
                body: response.text(),
            });
        }
        response.json()
    }

    async fn put_fetch_result(
        &self,
        source_id: &str,
        fetch_id: &str,
        token: &str,
        content_type: &str,
        body: &[u8],
    ) -> Result<ClientResponse, ClientError> {
        let path = format!(
            "/v1/sources/{}/fetches/{}",
            encode_path_segment(source_id),
            encode_path_segment(fetch_id)
        );
        self.send("PUT", &path, Some(token), Some(content_type), Some(body))
            .await
    }

    /// Delivers raw original bytes with their media type for one fetch.
    pub async fn put_fetch_original(
        &self,
        source_id: &str,
        fetch_id: &str,
        token: &str,
        media_type: &str,
        bytes: &[u8],
    ) -> Result<ClientResponse, ClientError> {
        self.put_fetch_result(source_id, fetch_id, token, media_type, bytes)
            .await
    }

    /// Reports that the requested original is gone from the source.
    pub async fn put_fetch_gone(
        &self,
        source_id: &str,
        fetch_id: &str,
        token: &str,
    ) -> Result<ClientResponse, ClientError> {
        let body = serde_json::to_vec(&serde_json::json!({"status": "gone"}))?;
        self.put_fetch_result(source_id, fetch_id, token, FETCH_RESULT_MEDIA_TYPE, &body)
            .await
    }

    /// Reports that the requested original exceeds the size limit.
    pub async fn put_fetch_too_large(
        &self,
        source_id: &str,
        fetch_id: &str,
        token: &str,
        size: Option<u64>,
    ) -> Result<ClientResponse, ClientError> {
        let body = serde_json::to_vec(&serde_json::json!({
            "status": "too_large",
            "size": size,
        }))?;
        self.put_fetch_result(source_id, fetch_id, token, FETCH_RESULT_MEDIA_TYPE, &body)
            .await
    }

    /// Requests the original of one item without an application token.
    pub async fn get_original(
        &self,
        source_id: &str,
        item_id: &str,
    ) -> Result<ClientResponse, ClientError> {
        let path = format!(
            "/v1/sources/{}/items/{}/original",
            encode_path_segment(source_id),
            encode_path_segment(item_id)
        );
        self.send("GET", &path, None, None, None).await
    }

    /// Reads the stored text and all fields of one item without an application token.
    pub async fn get_item(
        &self,
        source_id: &str,
        item_id: &str,
    ) -> Result<ClientResponse, ClientError> {
        let path = format!(
            "/v1/sources/{}/items/{}",
            encode_path_segment(source_id),
            encode_path_segment(item_id)
        );
        self.send("GET", &path, None, None, None).await
    }

    /// Reads the items that carry the same original bytes as one item, without
    /// an application token (REQ-122, `GET /v1/sources/{source}/items/{id}/copies`).
    pub async fn get_copies(
        &self,
        source_id: &str,
        item_id: &str,
    ) -> Result<ClientResponse, ClientError> {
        let path = format!(
            "/v1/sources/{}/items/{}/copies",
            encode_path_segment(source_id),
            encode_path_segment(item_id)
        );
        self.send("GET", &path, None, None, None).await
    }

    /// Calls `POST /v1/search` without an application token.
    pub async fn search<T: Serialize>(&self, request: &T) -> Result<ClientResponse, ClientError> {
        self.post_json("/v1/search", request).await
    }

    /// Registers a Rinnsal with its name and proposed sources.
    pub async fn register(
        &self,
        name: &str,
        sources: &[ProposedSource],
    ) -> Result<RegistrationResponse, ClientError> {
        #[derive(Serialize)]
        struct Body<'a> {
            name: &'a str,
            sources: &'a [ProposedSource],
        }
        let response = self
            .post_json("/v1/registrations", &Body { name, sources })
            .await?;
        if response.status != 201 {
            return Err(ClientError::UnexpectedStatus {
                status: response.status,
                body: response.text(),
            });
        }
        response.json()
    }

    /// Polls one registration with its secret.
    pub async fn poll_registration(
        &self,
        registration_id: &str,
        secret: &str,
    ) -> Result<RegistrationState, ClientError> {
        let path = format!("/v1/registrations/{registration_id}");
        let response = self.send("GET", &path, Some(secret), None, None).await?;
        if response.status != 200 {
            return Err(ClientError::UnexpectedStatus {
                status: response.status,
                body: response.text(),
            });
        }
        response.json()
    }

    /// Polls until the owner approves or denies the registration. A denied
    /// Rinnsal gets [`RegistrationState::Denied`] and is expected to exit.
    pub async fn wait_for_decision(
        &self,
        registration: &RegistrationResponse,
        poll_interval: Duration,
    ) -> Result<RegistrationState, ClientError> {
        loop {
            let state = self
                .poll_registration(&registration.registration_id, &registration.secret)
                .await?;
            if !matches!(state, RegistrationState::Pending) {
                return Ok(state);
            }
            tokio::time::sleep(poll_interval).await;
        }
    }
}

impl fmt::Debug for PinnedClient {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PinnedClient")
            .field("authority", &self.authority)
            .finish_non_exhaustive()
    }
}

struct ConnectionTask(tokio::task::JoinHandle<()>);

impl Drop for ConnectionTask {
    fn drop(&mut self) {
        self.0.abort();
    }
}

#[allow(deprecated)] // ring is the only crypto provider compiled into the client
fn ring_provider() -> Arc<rustls::crypto::CryptoProvider> {
    Arc::new(rustls::crypto::ring::default_provider())
}

fn encode_path_segment(segment: &str) -> String {
    let mut encoded = String::with_capacity(segment.len());
    for byte in segment.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'.' | b'_' | b'~') {
            encoded.push(byte as char);
        } else {
            encoded.push_str(&format!("%{byte:02X}"));
        }
    }
    encoded
}

fn parse_fingerprint(fingerprint: &str) -> Result<[u8; 32], ClientError> {
    let cleaned: String = fingerprint
        .chars()
        .filter(|c| !c.is_whitespace() && *c != ':')
        .collect();
    if cleaned.len() != 64 {
        return Err(ClientError::InvalidFingerprint(
            "expected 64 hex characters".to_string(),
        ));
    }
    let mut bytes = [0u8; 32];
    for (index, pair) in cleaned.as_bytes().as_chunks::<2>().0.iter().enumerate() {
        let pair = std::str::from_utf8(pair)
            .map_err(|_| ClientError::InvalidFingerprint("not ASCII hex".to_string()))?;
        bytes[index] = u8::from_str_radix(pair, 16)
            .map_err(|_| ClientError::InvalidFingerprint("not hex".to_string()))?;
    }
    Ok(bytes)
}

#[derive(Debug)]
struct FingerprintVerifier {
    expected: [u8; 32],
    provider: Arc<rustls::crypto::CryptoProvider>,
}

impl ServerCertVerifier for FingerprintVerifier {
    fn verify_server_cert(
        &self,
        end_entity: &CertificateDer<'_>,
        _intermediates: &[CertificateDer<'_>],
        _server_name: &ServerName<'_>,
        _ocsp_response: &[u8],
        _now: UnixTime,
    ) -> Result<ServerCertVerified, TlsError> {
        let digest = Sha256::digest(end_entity.as_ref());
        if digest.as_slice() == self.expected {
            Ok(ServerCertVerified::assertion())
        } else {
            Err(TlsError::General(
                "server certificate SHA-256 fingerprint mismatch".to_string(),
            ))
        }
    }

    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, TlsError> {
        rustls::crypto::verify_tls12_signature(
            message,
            cert,
            dss,
            &self.provider.signature_verification_algorithms,
        )
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, TlsError> {
        rustls::crypto::verify_tls13_signature(
            message,
            cert,
            dss,
            &self.provider.signature_verification_algorithms,
        )
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.provider
            .signature_verification_algorithms
            .supported_schemes()
    }
}
