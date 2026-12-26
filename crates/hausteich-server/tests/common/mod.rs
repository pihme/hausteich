#![allow(dead_code)]

use std::net::SocketAddr;
use std::path::{Path, PathBuf};

use hausteich_client::PinnedClient;
use hausteich_server::{
    start_server, start_server_with_fetch_config, FetchConfig, RunningServer, ServerConfig,
};
use tempfile::TempDir;

pub struct TestServer {
    pub dir: Option<TempDir>,
    pub data_dir: PathBuf,
    pub server: RunningServer,
    pub client: PinnedClient,
}

impl TestServer {
    pub async fn start() -> Self {
        let dir = tempfile::tempdir().expect("tempdir");
        let data_dir = dir.path().to_path_buf();
        let server = start_on(&data_dir).await;
        let client = PinnedClient::new(&server.base_url(), &server.fingerprint())
            .expect("valid pinned client configuration");
        Self {
            dir: Some(dir),
            data_dir,
            server,
            client,
        }
    }

    pub async fn start_with_fetch_config(fetch_config: FetchConfig) -> Self {
        let dir = tempfile::tempdir().expect("tempdir");
        let data_dir = dir.path().to_path_buf();
        let server = start_on_with_fetch_config(&data_dir, fetch_config).await;
        let client = PinnedClient::new(&server.base_url(), &server.fingerprint())
            .expect("valid pinned client configuration");
        Self {
            dir: Some(dir),
            data_dir,
            server,
            client,
        }
    }

    pub async fn start_in(data_dir: &Path) -> Self {
        let server = start_on(data_dir).await;
        let client = PinnedClient::new(&server.base_url(), &server.fingerprint())
            .expect("valid pinned client configuration");
        Self {
            dir: None,
            data_dir: data_dir.to_path_buf(),
            server,
            client,
        }
    }

    pub async fn restart(self) -> Self {
        let Self {
            dir,
            data_dir,
            server,
            ..
        } = self;
        server.shutdown().await;
        let new_server = start_on(&data_dir).await;
        let client = PinnedClient::new(&new_server.base_url(), &new_server.fingerprint())
            .expect("valid pinned client configuration");
        Self {
            dir,
            data_dir,
            server: new_server,
            client,
        }
    }
}

async fn start_on(data_dir: &Path) -> RunningServer {
    let config = ServerConfig {
        data_dir: data_dir.to_path_buf(),
        listen_addr: "127.0.0.1:0".parse::<SocketAddr>().unwrap(),
    };
    start_server(config).await.expect("server starts")
}

async fn start_on_with_fetch_config(data_dir: &Path, fetch_config: FetchConfig) -> RunningServer {
    let config = ServerConfig {
        data_dir: data_dir.to_path_buf(),
        listen_addr: "127.0.0.1:0".parse::<SocketAddr>().unwrap(),
    };
    start_server_with_fetch_config(config, fetch_config)
        .await
        .expect("server starts")
}
