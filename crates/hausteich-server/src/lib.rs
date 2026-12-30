//! Hausteich server library.

use std::io;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use axum::extract::DefaultBodyLimit;
use axum::middleware;
use axum::routing::{get, post, put};
use axum::Router;
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::oneshot;
use tokio::task::JoinHandle;
use tokio_rustls::server::TlsStream;
use tokio_rustls::TlsAcceptor;

mod admin;
mod api;
mod date;
mod fetch;
mod search;
mod storage;
mod tls;

use fetch::FetchBroker;
use search::RagiteSearchCore;
use storage::Storage;

/// Default time an application waits for the Rinnsal to deliver an original.
pub const DEFAULT_FETCH_TIMEOUT: Duration = Duration::from_secs(10);
/// Default maximum original size passed through by the server.
pub const DEFAULT_MAX_ORIGINAL_BYTES: usize = 50 * 1024 * 1024;

/// Fetch path limits, configurable for tests while defaulting to 10 seconds
/// and 50 MB.
#[derive(Debug, Clone)]
pub struct FetchConfig {
    pub timeout: Duration,
    pub max_original_bytes: usize,
}

impl Default for FetchConfig {
    fn default() -> Self {
        Self {
            timeout: DEFAULT_FETCH_TIMEOUT,
            max_original_bytes: DEFAULT_MAX_ORIGINAL_BYTES,
        }
    }
}

/// Configuration for starting the Hausteich server.
#[derive(Debug, Clone)]
pub struct ServerConfig {
    pub data_dir: PathBuf,
    pub listen_addr: SocketAddr,
}

/// Shared application state for the HTTP router.
#[derive(Clone)]
pub struct AppState {
    storage: Arc<Storage>,
    fetches: Arc<FetchBroker>,
    fingerprint: String,
    /// Process-wide admin CSRF token minted at server start.
    csrf_token: String,
}

/// A running HTTPS server.
pub struct RunningServer {
    addr: SocketAddr,
    fingerprint: String,
    shutdown: Option<oneshot::Sender<()>>,
    handle: JoinHandle<()>,
}

impl RunningServer {
    /// Base URL of the server, including `https://`.
    pub fn base_url(&self) -> String {
        format!("https://{}", self.addr)
    }

    /// Bound local address.
    pub fn local_addr(&self) -> SocketAddr {
        self.addr
    }

    /// Lowercase hex SHA-256 fingerprint of the server certificate.
    pub fn fingerprint(&self) -> String {
        self.fingerprint.clone()
    }

    /// SHA-256 fingerprint of the server certificate in colon-separated hex.
    pub fn fingerprint_colon(&self) -> String {
        tls::colon_fingerprint(&self.fingerprint)
    }

    /// Gracefully stops the server and waits for it to finish.
    pub async fn shutdown(mut self) {
        if let Some(tx) = self.shutdown.take() {
            let _ = tx.send(());
        }
        let _ = (&mut self.handle).await;
    }
}

impl Drop for RunningServer {
    fn drop(&mut self) {
        if let Some(tx) = self.shutdown.take() {
            let _ = tx.send(());
        }
        self.handle.abort();
    }
}

/// Errors returned while starting the server.
#[derive(Debug, thiserror::Error)]
pub enum ServerError {
    #[error("storage error: {0}")]
    Storage(#[from] storage::StorageError),
    #[error("TLS error: {0}")]
    Tls(#[from] tls::TlsError),
    #[error("I/O error: {0}")]
    Io(#[from] io::Error),
}

/// Starts the HTTPS server with the default fetch timeout and size limit.
pub async fn start_server(config: ServerConfig) -> Result<RunningServer, ServerError> {
    start_server_with_fetch_config(config, FetchConfig::default()).await
}

/// Starts the HTTPS server with explicit fetch path limits.
pub async fn start_server_with_fetch_config(
    config: ServerConfig,
    fetch_config: FetchConfig,
) -> Result<RunningServer, ServerError> {
    let identity = tls::TlsIdentity::load_or_generate(&config.data_dir)?;
    let search: Arc<dyn search::SearchCore> =
        Arc::new(RagiteSearchCore::new().map_err(storage::StorageError::from)?);
    let storage = Arc::new(Storage::open(&config.data_dir, search)?);
    let fetches = Arc::new(FetchBroker::new(
        Arc::clone(&storage),
        fetch_config.timeout,
        fetch_config.max_original_bytes,
    ));
    let fingerprint = identity.fingerprint.clone();
    let csrf_token = admin::mint_csrf_token()?;
    let state = AppState {
        storage,
        fetches,
        fingerprint: fingerprint.clone(),
        csrf_token,
    };
    let app = router(state);

    let listener = TcpListener::bind(config.listen_addr).await?;
    let addr = listener.local_addr()?;
    let acceptor = TlsAcceptor::from(identity.server_config);
    let tls_listener = TlsListener {
        inner: listener,
        acceptor,
    };

    let (shutdown_tx, shutdown_rx) = oneshot::channel();
    let handle = tokio::spawn(async move {
        let served = axum::serve(tls_listener, app)
            .with_graceful_shutdown(async move {
                let _ = shutdown_rx.await;
            })
            .await;
        if let Err(err) = served {
            eprintln!("Hausteich server stopped with error: {err}");
        }
    });

    Ok(RunningServer {
        addr,
        fingerprint,
        shutdown: Some(shutdown_tx),
        handle,
    })
}

fn router(state: AppState) -> Router {
    // The cross-site check applies only to admin POST routes added above
    // `route_layer`. `/` and `/v1`, added afterwards, are not checked.
    Router::new()
        .route("/admin/registrations/{registration}", post(admin::decide))
        .route(
            "/admin/registrations/{registration}/revoke",
            post(admin::revoke_registration),
        )
        .route(
            "/admin/rinnsale/{registration}/revoke",
            post(admin::revoke_registration),
        )
        .route(
            "/admin/rinnsale/{registration}",
            post(admin::revoke_registration),
        )
        .route("/admin/sources/{source}/revoke", post(admin::revoke_source))
        .route("/admin/sources/{source}", post(admin::revoke_source))
        .route_layer(middleware::from_fn_with_state(
            state.clone(),
            admin::require_admin_post,
        ))
        .route("/", get(admin::index))
        .route("/v1/registrations", post(api::register))
        .route("/v1/registrations/{registration}", get(api::poll))
        .route("/v1/tls-fingerprint", get(api::tls_fingerprint))
        .route("/v1/sources/{source}/items", get(api::list_items))
        .route(
            "/v1/sources/{source}/items/{id}",
            put(api::put_item)
                .patch(api::patch_item)
                .get(api::get_item)
                .delete(api::delete_item),
        )
        .route(
            "/v1/sources/{source}/items/{id}/original",
            get(api::get_original),
        )
        .route(
            "/v1/sources/{source}/items/{id}/copies",
            get(api::get_copies),
        )
        .route("/v1/sources/{source}/fetches", get(api::get_fetches))
        .route(
            "/v1/sources/{source}/fetches/{fetch}",
            put(api::put_fetch).layer(DefaultBodyLimit::disable()),
        )
        .route("/v1/search", post(api::search))
        .with_state(state)
}

struct TlsListener {
    inner: TcpListener,
    acceptor: TlsAcceptor,
}

impl axum::serve::Listener for TlsListener {
    type Io = TlsStream<TcpStream>;
    type Addr = SocketAddr;

    async fn accept(&mut self) -> (Self::Io, Self::Addr) {
        loop {
            match self.inner.accept().await {
                Ok((stream, addr)) => match self.acceptor.accept(stream).await {
                    Ok(tls_stream) => return (tls_stream, addr),
                    Err(_) => continue,
                },
                Err(_) => {
                    tokio::time::sleep(std::time::Duration::from_millis(50)).await;
                }
            }
        }
    }

    fn local_addr(&self) -> io::Result<Self::Addr> {
        self.inner.local_addr()
    }
}
