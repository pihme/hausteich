//! Self-signed TLS certificate generation and loading.

use std::fs;
use std::io::{BufReader, Cursor};
use std::path::Path;
use std::sync::Arc;

use rcgen::CertifiedKey;
use rustls::pki_types::{CertificateDer, PrivateKeyDer};
use rustls::ServerConfig;
use sha2::{Digest, Sha256};

const CERT_FILE: &str = "tls-cert.pem";
const KEY_FILE: &str = "tls-key.pem";

/// TLS identity loaded from disk or generated on first start.
#[derive(Debug)]
pub struct TlsIdentity {
    /// Lowercase hex SHA-256 of the leaf certificate DER.
    pub fingerprint: String,
    pub server_config: Arc<ServerConfig>,
}

impl TlsIdentity {
    /// Loads `tls-cert.pem` and `tls-key.pem` from `data_dir`, generating a fresh
    /// self-signed certificate pair when neither file exists.
    pub fn load_or_generate(data_dir: &Path) -> Result<Self, TlsError> {
        let cert_path = data_dir.join(CERT_FILE);
        let key_path = data_dir.join(KEY_FILE);

        let (cert_pem, key_pem) = match (cert_path.exists(), key_path.exists()) {
            (true, true) => (
                fs::read_to_string(&cert_path)?,
                fs::read_to_string(&key_path)?,
            ),
            (false, false) => {
                fs::create_dir_all(data_dir)?;
                let generated = generate_pair()?;
                write_private_key(&key_path, generated.key_pem.as_bytes())?;
                fs::write(&cert_path, generated.cert_pem.as_bytes())?;
                (generated.cert_pem, generated.key_pem)
            }
            (true, false) => {
                return Err(TlsError::IncompletePair(
                    "tls-key.pem is missing next to tls-cert.pem".to_string(),
                ))
            }
            (false, true) => {
                return Err(TlsError::IncompletePair(
                    "tls-cert.pem is missing next to tls-key.pem".to_string(),
                ))
            }
        };

        from_pem(&cert_pem, &key_pem)
    }
}

struct GeneratedPair {
    cert_pem: String,
    key_pem: String,
}

fn generate_pair() -> Result<GeneratedPair, TlsError> {
    let mut names = vec![
        "localhost".to_string(),
        "127.0.0.1".to_string(),
        "::1".to_string(),
    ];
    if let Ok(hostname) = std::env::var("HOSTNAME") {
        let hostname = hostname.trim();
        if !hostname.is_empty()
            && hostname.len() <= 253
            && hostname
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '.')
            && !names.iter().any(|name| name == hostname)
        {
            names.push(hostname.to_string());
        }
    }

    let CertifiedKey { cert, signing_key } = rcgen::generate_simple_self_signed(names)?;
    Ok(GeneratedPair {
        cert_pem: cert.pem(),
        key_pem: signing_key.serialize_pem(),
    })
}

fn from_pem(cert_pem: &str, key_pem: &str) -> Result<TlsIdentity, TlsError> {
    let mut cert_reader = BufReader::new(Cursor::new(cert_pem.as_bytes()));
    let certs: Vec<CertificateDer<'static>> =
        rustls_pemfile::certs(&mut cert_reader).collect::<Result<Vec<_>, _>>()?;
    if certs.is_empty() {
        return Err(TlsError::InvalidPem(
            "certificate file contains no certificates".to_string(),
        ));
    }

    let mut key_reader = BufReader::new(Cursor::new(key_pem.as_bytes()));
    let key: PrivateKeyDer<'static> = rustls_pemfile::private_key(&mut key_reader)?
        .ok_or_else(|| TlsError::InvalidPem("key file contains no private key".to_string()))?;

    let fingerprint = hex(&Sha256::digest(certs[0].as_ref()));
    let provider = ring_provider();
    let mut server_config = ServerConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .map_err(|e| TlsError::Configuration(e.to_string()))?
        .with_no_client_auth()
        .with_single_cert(certs, key)?;
    server_config.alpn_protocols = vec![b"http/1.1".to_vec()];

    Ok(TlsIdentity {
        fingerprint,
        server_config: Arc::new(server_config),
    })
}

#[cfg(unix)]
fn write_private_key(path: &Path, bytes: &[u8]) -> Result<(), TlsError> {
    use std::io::Write;
    use std::os::unix::fs::OpenOptionsExt;

    let mut file = fs::OpenOptions::new()
        .create_new(true)
        .write(true)
        .mode(0o600)
        .open(path)?;
    file.write_all(bytes)?;
    Ok(())
}

#[cfg(not(unix))]
fn write_private_key(path: &Path, bytes: &[u8]) -> Result<(), TlsError> {
    fs::write(path, bytes)?;
    Ok(())
}

#[allow(deprecated)] // ring is the only crypto provider compiled into the server
fn ring_provider() -> Arc<rustls::crypto::CryptoProvider> {
    Arc::new(rustls::crypto::ring::default_provider())
}

/// Formats a lowercase hex fingerprint into colon-separated groups.
pub fn colon_fingerprint(hex_fingerprint: &str) -> String {
    hex_fingerprint
        .as_bytes()
        .chunks(2)
        .map(|pair| String::from_utf8_lossy(pair).to_string())
        .collect::<Vec<_>>()
        .join(":")
}

pub fn hex(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        use std::fmt::Write;
        let _ = write!(out, "{byte:02x}");
    }
    out
}

/// Errors while loading or generating the TLS identity.
#[derive(Debug, thiserror::Error)]
pub enum TlsError {
    #[error("TLS I/O error: {0}")]
    Io(#[from] std::io::Error),
    #[error("invalid TLS PEM: {0}")]
    InvalidPem(String),
    #[error("incomplete TLS certificate pair: {0}")]
    IncompletePair(String),
    #[error("certificate generation failed: {0}")]
    Generate(#[from] rcgen::Error),
    #[error("TLS configuration failed: {0}")]
    Configuration(String),
    #[error("rustls error: {0}")]
    Rustls(#[from] rustls::Error),
}
