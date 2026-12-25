mod common;

use std::time::Duration;

use common::TestServer;
use hausteich_client::{ClientError, PinnedClient};
use sha2::{Digest, Sha256};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;

fn to_hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

fn colon_hex(hex: &str) -> String {
    hex.as_bytes()
        .chunks(2)
        .map(|pair| String::from_utf8_lossy(pair))
        .collect::<Vec<_>>()
        .join(":")
}

// TC-10, TC-86: Hausteich serves HTTPS with a self-signed certificate generated
// on first start, exposes its SHA-256 fingerprint, pins it on the client, and
// rejects a different fingerprint. Read endpoints are open without a token.
#[tokio::test]
async fn tc_10_tc_86_https_self_signed_certificate_and_fingerprint_pinning() {
    let ts = TestServer::start().await;
    let fingerprint = ts.server.fingerprint();
    assert_eq!(fingerprint.len(), 64);
    assert!(fingerprint
        .chars()
        .all(|c| c.is_ascii_hexdigit() && !c.is_ascii_uppercase()));

    // The certificate and key are persisted in the data directory and the
    // fingerprint is the SHA-256 of the certificate DER.
    let cert_pem =
        std::fs::read_to_string(ts.data_dir.join("tls-cert.pem")).expect("certificate file");
    let key_pem = std::fs::read_to_string(ts.data_dir.join("tls-key.pem")).expect("key file");
    assert!(cert_pem.contains("BEGIN CERTIFICATE"));
    assert!(key_pem.contains("PRIVATE KEY"));
    let mut reader = std::io::BufReader::new(cert_pem.as_bytes());
    let certs: Vec<_> = rustls_pemfile::certs(&mut reader)
        .collect::<Result<Vec<_>, _>>()
        .expect("valid certificate PEM");
    let der_fingerprint = to_hex(&Sha256::digest(certs[0].as_ref()));
    assert_eq!(der_fingerprint, fingerprint);

    // Fingerprint is readable without a token over HTTPS, and the admin page
    // shows it so the owner can configure Rinnsale.
    let response = ts
        .client
        .get("/v1/tls-fingerprint")
        .await
        .expect("HTTPS GET");
    assert_eq!(response.status, 200);
    let body: serde_json::Value = response.json().expect("JSON fingerprint");
    assert_eq!(body["sha256"], fingerprint);

    let admin = ts.client.get("/").await.expect("admin UI over HTTPS");
    assert_eq!(admin.status, 200);
    assert!(admin.text().contains(&fingerprint));
    assert!(admin.text().contains(&colon_hex(&fingerprint)));

    // A client configured with the right fingerprint connects; colon-separated
    // fingerprints are accepted too.
    let pinned = PinnedClient::new(&ts.server.base_url(), &fingerprint).expect("pinned client");
    assert_eq!(
        pinned
            .get("/v1/tls-fingerprint")
            .await
            .expect("pinned GET")
            .status,
        200
    );
    let colon_pinned =
        PinnedClient::new(&ts.server.base_url(), &colon_hex(&fingerprint)).expect("colon client");
    assert_eq!(
        colon_pinned
            .get("/v1/tls-fingerprint")
            .await
            .expect("pinned GET")
            .status,
        200
    );

    // A different fingerprint is rejected.
    let mut wrong = fingerprint.clone().into_bytes();
    let last = wrong.last_mut().expect("non-empty fingerprint");
    *last = if *last == b'0' { b'1' } else { b'0' };
    let wrong = String::from_utf8(wrong).expect("hex is ASCII");
    let mismatched =
        PinnedClient::new(&ts.server.base_url(), &wrong).expect("configuration is valid");
    let error = mismatched
        .get("/v1/tls-fingerprint")
        .await
        .expect_err("wrong fingerprint must be rejected");
    assert!(
        error.to_string().to_lowercase().contains("fingerprint"),
        "unexpected error: {error}"
    );

    // Only HTTPS URLs are accepted by the client.
    let plain_client = PinnedClient::new("http://127.0.0.1:1", &fingerprint);
    assert!(matches!(plain_client, Err(ClientError::InvalidUrl(_))));
}

// TC-86: all HTTP traffic uses TLS. Plain HTTP on the server port gets no HTTP
// response and no data.
#[tokio::test]
async fn tc_86_plain_http_is_not_served() {
    let ts = TestServer::start().await;
    let addr = ts.server.local_addr();
    let mut stream = TcpStream::connect(addr).await.expect("TCP connect");
    stream
        .write_all(
            format!(
                "GET /v1/tls-fingerprint HTTP/1.1\r\nHost: {addr}\r\nConnection: close\r\n\r\n"
            )
            .as_bytes(),
        )
        .await
        .expect("write plaintext request");

    let mut buf = Vec::new();
    let read = tokio::time::timeout(Duration::from_secs(2), stream.read_to_end(&mut buf)).await;
    match read {
        Ok(Ok(_)) | Ok(Err(_)) => {}
        Err(_) => { /* timeout is fine: the TLS server ignored the plaintext */ }
    }
    let text = String::from_utf8_lossy(&buf);
    assert!(!text.contains("HTTP/1.1 200"));
    assert!(!text.contains("sha256"));
}

// TC-10: the certificate is generated on first start and reused on restart, so
// the fingerprint stays stable.
#[tokio::test]
async fn tc_10_certificate_is_generated_once_and_reused() {
    let first = TestServer::start().await;
    let fingerprint = first.server.fingerprint();
    let cert_before = std::fs::read(first.data_dir.join("tls-cert.pem")).expect("cert");
    let key_before = std::fs::read(first.data_dir.join("tls-key.pem")).expect("key");

    let second = first.restart().await;
    assert_eq!(second.server.fingerprint(), fingerprint);
    assert_eq!(
        std::fs::read(second.data_dir.join("tls-cert.pem")).expect("cert"),
        cert_before
    );
    assert_eq!(
        std::fs::read(second.data_dir.join("tls-key.pem")).expect("key"),
        key_before
    );
    let response = second
        .client
        .get("/v1/tls-fingerprint")
        .await
        .expect("HTTPS works after restart");
    assert_eq!(response.status, 200);
}
