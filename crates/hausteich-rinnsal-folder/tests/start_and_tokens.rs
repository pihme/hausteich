//! TC-41, TC-9: the process refuses a missing config file and a missing
//! required key before it starts; a revoked token names the source on the
//! listing, the patch and the deletion path and on the fetch path, without
//! echoing the token.

mod common;

use std::time::Duration;

use common::TestHausteich;
use hausteich_client::ItemPayload;
use hausteich_rinnsal_folder::cli::{load_config, parse_args};
use hausteich_rinnsal_folder::rinnsal::Rinnsal;
use hausteich_rinnsal_folder::state::{RinnsalState, StoredSource};

const REVOKED_TOKEN: &str = "tok_folder_revoked_synthetic_value";

fn args<'a>(values: &'a [&'a str]) -> impl Iterator<Item = String> + 'a {
    values.iter().map(|value| (*value).to_string())
}

// TC-41: the command line takes the config file and its overrides, and --once
// runs one sync pass.
#[test]
fn tc_41_the_cli_takes_the_config_and_its_overrides() {
    let dir = tempfile::tempdir().expect("tempdir");
    let config_path = dir.path().join("rinnsal.json");
    std::fs::write(&config_path, common_example(dir.path())).expect("write config");
    let cli = parse_args(args(&[
        "--config",
        config_path.to_str().unwrap(),
        "--server-url",
        "https://new.example.test:8443",
        "--fingerprint",
        "new-fingerprint",
        "--state-file",
        "new-state.json",
        "--poll-interval-ms",
        "25",
        "--sync-interval-secs",
        "60",
        "--once",
    ]))
    .expect("parses")
    .expect("not help");
    assert!(cli.once);
    let config = load_config(&cli).expect("config loads");
    assert_eq!(config.server_url, "https://new.example.test:8443");
    assert_eq!(config.fingerprint, "new-fingerprint");
    assert_eq!(
        config.state_file,
        std::path::PathBuf::from("new-state.json")
    );
    assert_eq!(config.poll_interval_ms, 25);
    assert_eq!(config.sync_interval_secs, 60);
    assert_eq!(config.roots.len(), 1);

    assert!(parse_args(args(&["--help"])).unwrap().is_none());
    assert!(parse_args(std::iter::empty()).is_err());
    assert!(parse_args(args(&["--config"])).is_err());
    assert!(parse_args(args(&["--config", "x", "--bogus"])).is_err());
}

// TC-41: a missing config file keeps the process from starting.
#[test]
fn tc_41_a_missing_config_file_keeps_the_process_from_starting() {
    let dir = tempfile::tempdir().expect("tempdir");
    let missing = dir.path().join("absent.json");
    let cli = parse_args(args(&["--config", missing.to_str().unwrap()]))
        .expect("parses")
        .expect("not help");
    let error = load_config(&cli).expect_err("a missing config fails");
    assert!(error.to_string().contains("absent.json"), "{error}");
}

// TC-41: a missing required key keeps the process from starting.
#[test]
fn tc_41_a_missing_required_key_keeps_the_process_from_starting() {
    let dir = tempfile::tempdir().expect("tempdir");
    for key in ["computer_name", "roots", "max_file_bytes", "skip_names"] {
        let value: serde_json::Value =
            serde_json::from_str(&common_example(dir.path())).expect("example JSON");
        let mut object = value.as_object().expect("object").clone();
        object.remove(key);
        let path = dir.path().join(format!("missing-{key}.json"));
        std::fs::write(&path, serde_json::to_vec(&object).expect("json")).expect("write");
        let cli = parse_args(args(&["--config", path.to_str().unwrap()]))
            .expect("parses")
            .expect("not help");
        assert!(
            load_config(&cli).is_err(),
            "a config without {key} must keep the process from starting"
        );
    }
}

fn common_example(dir: &std::path::Path) -> String {
    let root = dir.join("docs");
    std::fs::create_dir_all(&root).expect("root");
    let home = dir.join("home");
    std::fs::create_dir_all(&home).expect("home");
    format!(
        r#"{{
        "computer_name": "laptop",
        "server_url": "https://hausteich.example.test:8443",
        "fingerprint": "ab",
        "roots": [{{"name": "docs", "path": {:?}}}],
        "blacklist": ["GitHub"],
        "skip_names": ["id_rsa", ".key"],
        "max_file_bytes": 1024
    }}"#,
        root.to_str().unwrap()
    )
}

async fn stored_source(
    ts: &TestHausteich,
    token: &str,
) -> (
    StoredSource,
    hausteich_rinnsal_folder::config::RinnsalConfig,
    common::Fixture,
) {
    let fixture = common::Fixture::new();
    fixture.write("a.txt", "a file");
    let registration = ts
        .client
        .register(
            "folder-laptop",
            &[hausteich_client::ProposedSource {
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
    let config = hausteich_rinnsal_folder::config::RinnsalConfig {
        computer_name: "laptop".to_string(),
        server_url: ts.base_url(),
        fingerprint: ts.fingerprint(),
        state_file: ts.dir.path().join("state.json"),
        poll_interval_ms: 10,
        sync_interval_secs: 300,
        roots: vec![hausteich_rinnsal_folder::config::RootConfig {
            name: "docs".to_string(),
            path: fixture.root(),
        }],
        blacklist: Vec::new(),
        skip_names: Vec::new(),
        max_file_bytes: 1024,
        docling: None,
    };
    (
        StoredSource {
            root: "docs".to_string(),
            root_path: fixture.root().to_string_lossy().into_owned(),
            id: source.id,
            name: source.name,
            kind: source.kind,
            token: token.to_string(),
        },
        config,
        fixture,
    )
}

// TC-9, REQ-41: a revoked token is refused on the item listing path, which
// runs first in every sync. The refusal names the source and never echoes the
// token. Hausteich leaves the item list open on the home network, so the path
// is reached in the test by a server that answers the list with `401`.
#[tokio::test]
async fn tc_9_a_revoked_token_names_the_source_on_the_listing_path() {
    let ts = TestHausteich::start().await;
    let (source, config, _fixture) = stored_source(&ts, REVOKED_TOKEN).await;
    let state = RinnsalState {
        rinnsal_name: "folder-laptop".to_string(),
        sources: vec![source.clone()],
    };
    let answering = AnsweringServer::start(401, "{\"error\":\"revoked\"}").await;
    let mut config = config;
    config.server_url = answering.base_url();
    config.fingerprint = answering.fingerprint();
    let rinnsal = Rinnsal::new(config).expect("rinnsal");
    let error = rinnsal
        .sync_once(&state)
        .await
        .expect_err("a 401 on the item list is refused");
    assert!(
        matches!(
            error,
            hausteich_rinnsal_folder::rinnsal::RinnsalError::SourceTokenRejected { .. }
        ),
        "the listing draws the refusal, not a bare client error: {error:?}"
    );
    let message = error.to_string();
    assert!(message.contains("401"), "reports HTTP 401: {message}");
    assert!(
        message.contains("laptop docs"),
        "names the source: {message}"
    );
    assert!(
        message.contains(&source.id),
        "names the source id: {message}"
    );
    assert!(
        !message.contains(REVOKED_TOKEN),
        "never echoes the token: {message}"
    );
    assert_eq!(answering.requests(), 1, "the listing is the first call");
    assert!(
        answering.saw_token(REVOKED_TOKEN),
        "the listing presents the source's token: the server saw {:?}",
        answering.tokens()
    );
}

// TC-9: a token refused on a mutation names the source and never echoes the
// token. A changed file whose stored item carries no hash is patched, so the
// patch path runs for a folder file.
#[tokio::test]
async fn tc_9_a_revoked_token_names_the_source_on_the_patch_path() {
    let ts = TestHausteich::start().await;
    let (source, config, fixture) = stored_source(&ts, REVOKED_TOKEN).await;
    let state = RinnsalState {
        rinnsal_name: "folder-laptop".to_string(),
        sources: vec![source.clone()],
    };
    let rinnsal = Rinnsal::new(config.clone()).expect("rinnsal");

    // A stored item for the file at an old size and modification time, with
    // no hash: the file changed, so the sync reads it and patches it.
    let mut fields = serde_json::Map::new();
    fields.insert("size".to_string(), serde_json::json!(1));
    fields.insert("modified".to_string(), serde_json::json!(1));
    ts.client
        .put_item(
            &source.id,
            "a.txt",
            &source.token,
            &ItemPayload {
                version: hausteich_rinnsal::hash::sha256_hex(b"old contents"),
                format: "text/plain".to_string(),
                text: "stored".to_string(),
                locator: Some("laptop://docs/a.txt".to_string()),
                fields,
                ..ItemPayload::default()
            },
        )
        .await
        .expect("stored item");
    let _ = fixture;

    let error = rinnsal
        .sync_once(&state)
        .await
        .expect_err("the patch is refused");
    assert!(
        matches!(
            error,
            hausteich_rinnsal_folder::rinnsal::RinnsalError::SourceTokenRejected { .. }
        ),
        "a PUT or patch refusal names the token: {error:?}"
    );
    let message = error.to_string();
    assert!(message.contains("401"), "{message}");
    assert!(
        message.contains("laptop docs"),
        "names the source: {message}"
    );
    assert!(
        !message.contains(REVOKED_TOKEN),
        "never echoes it: {message}"
    );
}

// TC-9, REQ-121: a revoked token is refused on the fetch long-poll as well,
// and the refusal names the source without echoing the token.
#[tokio::test]
async fn tc_9_a_revoked_token_is_refused_on_the_fetch_path() {
    let ts = TestHausteich::start().await;
    let (source, config, _fixture) = stored_source(&ts, REVOKED_TOKEN).await;
    let state = RinnsalState {
        rinnsal_name: "folder-laptop".to_string(),
        sources: vec![source],
    };
    let rinnsal = Rinnsal::new(config).expect("rinnsal");
    let result = tokio::time::timeout(Duration::from_secs(5), rinnsal.serve_fetches(&state))
        .await
        .expect("the loop ends on the refusal");
    let expected = result.expect_err("a revoked token ends the loop");
    assert!(
        matches!(
            &expected,
            hausteich_rinnsal_folder::rinnsal::RinnsalError::SourceTokenRejected {
                status: 401,
                ..
            }
        ),
        "the fetch loop's refusal names the token: {expected:?}"
    );
    let message = expected.to_string();
    assert!(message.contains("401"), "reports HTTP 401: {message}");
    assert!(
        message.contains("laptop docs"),
        "names the source: {message}"
    );
    assert!(
        !message.contains(REVOKED_TOKEN),
        "never echoes the token: {message}"
    );
}

/// A TLS server that answers every request with one status, so a test can put
/// a `401` where Hausteich would not answer one: its item list is open on the
/// home network.
struct AnsweringServer {
    addr: std::net::SocketAddr,
    fingerprint: String,
    requests: std::sync::Arc<std::sync::atomic::AtomicUsize>,
    /// The `Authorization` header of each request, empty when none was sent.
    tokens: std::sync::Arc<std::sync::Mutex<Vec<String>>>,
    handle: tokio::task::JoinHandle<()>,
}

impl AnsweringServer {
    async fn start(status: u16, body: &str) -> Self {
        use std::sync::atomic::Ordering;
        use std::sync::Arc;
        let certified = rcgen::generate_simple_self_signed(vec!["localhost".to_string()])
            .expect("self-signed certificate");
        let cert_der = certified.cert.der().to_vec();
        let key_der = certified.signing_key.serialize_der();
        let fingerprint = hausteich_rinnsal::hash::sha256_hex(&cert_der);

        let key = rustls::pki_types::PrivateKeyDer::try_from(key_der).expect("private key");
        #[allow(deprecated)] // ring is the only crypto provider compiled into the crate
        let provider = Arc::new(rustls::crypto::ring::default_provider());
        let config = rustls::ServerConfig::builder_with_provider(provider)
            .with_safe_default_protocol_versions()
            .expect("protocol versions")
            .with_no_client_auth()
            .with_single_cert(vec![rustls::pki_types::CertificateDer::from(cert_der)], key)
            .expect("server certificate");
        let acceptor = tokio_rustls::TlsAcceptor::from(Arc::new(config));

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind answering server");
        let addr = listener.local_addr().expect("answering addr");
        let requests = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let counter = Arc::clone(&requests);
        let tokens = Arc::new(std::sync::Mutex::new(Vec::new()));
        let seen = Arc::clone(&tokens);
        let body = body.as_bytes().to_vec();
        let handle = tokio::spawn(async move {
            loop {
                let Ok((stream, _)) = listener.accept().await else {
                    break;
                };
                let acceptor = acceptor.clone();
                let body = body.clone();
                let counter = Arc::clone(&counter);
                let seen = Arc::clone(&seen);
                tokio::spawn(async move {
                    use tokio::io::{AsyncReadExt, AsyncWriteExt};
                    let Ok(mut stream) = acceptor.accept(stream).await else {
                        return;
                    };
                    let mut buffer = [0u8; 4096];
                    let read = stream.read(&mut buffer).await.unwrap_or(0);
                    counter.fetch_add(1, Ordering::SeqCst);
                    seen.lock().expect("seen").push(
                        String::from_utf8_lossy(&buffer[..read])
                            .lines()
                            .find(|line| line.to_ascii_lowercase().starts_with("authorization:"))
                            .map(|line| line.to_string())
                            .unwrap_or_default(),
                    );
                    let head = format!(
                        "HTTP/1.1 {status} Answer\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                        body.len()
                    );
                    let _ = stream.write_all(head.as_bytes()).await;
                    let _ = stream.write_all(&body).await;
                    let _ = stream.flush().await;
                });
            }
        });
        Self {
            addr,
            fingerprint,
            requests,
            tokens,
            handle,
        }
    }

    fn base_url(&self) -> String {
        format!("https://localhost:{}", self.addr.port())
    }

    fn fingerprint(&self) -> String {
        self.fingerprint.clone()
    }

    fn requests(&self) -> usize {
        self.requests.load(std::sync::atomic::Ordering::SeqCst)
    }

    fn tokens(&self) -> Vec<String> {
        self.tokens.lock().expect("seen").clone()
    }

    fn saw_token(&self, token: &str) -> bool {
        self.tokens().iter().any(|header| header.contains(token))
    }
}

impl Drop for AnsweringServer {
    fn drop(&mut self) {
        self.handle.abort();
    }
}
