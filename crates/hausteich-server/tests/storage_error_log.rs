//! A storage failure that leaves a client with a `500` must leave a trace on
//! the server. `storage_error_response` keeps the `500` and its body and adds a
//! `hausteich-server: storage error:` line on stderr (REQ-31 keeps retries; a
//! reported `500` that nobody can explain is what this line fixes).

use std::io::{BufRead, BufReader};
use std::process::{Child, Command, Stdio};
use std::sync::mpsc::{self, Receiver};
use std::sync::{Mutex, MutexGuard};
use std::time::{Duration, Instant};

use hausteich_client::PinnedClient;
use tempfile::TempDir;

const DB_FILE: &str = "hausteich.sqlite3";

/// Each test starts its own server process; running them one at a time keeps a
/// failure in one from tearing down a sibling's connection.
static SERIAL: Mutex<()> = Mutex::new(());

fn serial() -> MutexGuard<'static, ()> {
    SERIAL
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// A server binary started on a fresh data directory with piped stderr, so the
/// test sees exactly what the process writes there.
struct ServerUnderTest {
    _serial: MutexGuard<'static, ()>,
    child: Child,
    stderr: Receiver<String>,
    client: PinnedClient,
    _dir: TempDir,
}

impl ServerUnderTest {
    fn start() -> Self {
        let serial = serial();
        let dir = tempfile::tempdir().expect("tempdir");
        let mut child = Command::new(env!("CARGO_BIN_EXE_hausteich-server"))
            .arg("--listen")
            .arg("127.0.0.1:0")
            .arg("--data-dir")
            .arg(dir.path())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("server binary starts");
        let stdout = child.stdout.take().expect("piped stdout");
        let mut lines = BufReader::new(stdout).lines();
        let listening = lines
            .next()
            .expect("a listening line")
            .expect("a listening line");
        let base_url = listening
            .trim()
            .strip_prefix("Hausteich listening on ")
            .unwrap_or_else(|| panic!("listening line names the base URL: {listening}"))
            .to_string();
        let fingerprint_line = lines
            .next()
            .expect("a hex fingerprint line")
            .expect("a hex fingerprint line");
        let fingerprint = fingerprint_line
            .split_whitespace()
            .last()
            .expect("a fingerprint on the line")
            .to_string();
        let client = PinnedClient::new(&base_url, &fingerprint).expect("valid pinned client");
        let stderr = child.stderr.take().expect("piped stderr");
        let (sender, receiver) = mpsc::channel();
        std::thread::spawn(move || {
            for line in BufReader::new(stderr).lines().map_while(Result::ok) {
                if sender.send(line).is_err() {
                    break;
                }
            }
        });
        Self {
            _serial: serial,
            child,
            stderr: receiver,
            client,
            _dir: dir,
        }
    }

    /// Replaces the database with bytes that are not SQLite, so the next read
    /// connection's first statement fails as `StorageError::Sqlite`.
    fn corrupt_database(&self) {
        std::fs::write(self._dir.path().join(DB_FILE), b"not a sqlite database")
            .expect("database file is replaced");
    }

    /// Waits for one stderr line containing `needle`, or fails showing the
    /// lines that did arrive.
    fn expect_stderr(&self, needle: &str) -> String {
        let deadline = Instant::now() + Duration::from_secs(10);
        let mut seen = Vec::new();
        loop {
            let left = deadline.saturating_duration_since(Instant::now());
            match self.stderr.recv_timeout(left) {
                Ok(line) if line.contains(needle) => return line,
                Ok(line) => seen.push(line),
                Err(err) => {
                    panic!("no stderr line contains {needle:?} ({err}); stderr so far: {seen:?}")
                }
            }
        }
    }

    /// Waits for stderr activity to settle, so a claim that a line is *not*
    /// written is checked against everything the request produced.
    fn drain_stderr(&self) -> Vec<String> {
        let mut seen = Vec::new();
        while let Ok(line) = self.stderr.recv_timeout(Duration::from_millis(250)) {
            seen.push(line);
        }
        seen
    }
}

impl Drop for ServerUnderTest {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

// A `StorageError::Sqlite` behind a read is a `500` whose body names the
// database, and the same error is written to stderr as a `storage error`.
#[tokio::test]
async fn storage_error_behind_a_500_is_logged_and_keeps_the_status_and_body() {
    let server = ServerUnderTest::start();
    server.corrupt_database();

    let response = server
        .client
        .get("/v1/sources/src_any/items/msg-1")
        .await
        .expect("the request completes");

    assert_eq!(
        response.status,
        500,
        "a corrupt database stays a 500 for the client: {}",
        response.text()
    );
    let body: serde_json::Value = response.json().expect("an error body");
    let message = body["error"].as_str().expect("an error message");
    assert!(
        message.contains("SQLite error"),
        "the client keeps the storage error's text: {message}"
    );

    let line = server.expect_stderr("hausteich-server: storage error:");
    assert!(
        line.contains(message),
        "the log line names the same error the client got: line={line:?} message={message:?}"
    );
}

// Every request through the read path reaches the same line, so the one that
// runs a copies read is not anonymous either.
#[tokio::test]
async fn a_failing_copies_read_is_logged_with_the_storage_error() {
    let server = ServerUnderTest::start();
    server.corrupt_database();

    let response = server
        .client
        .get("/v1/sources/src_any/items/msg-1/copies")
        .await
        .expect("the request completes");
    assert_eq!(response.status, 500, "body: {}", response.text());

    let line = server.expect_stderr("hausteich-server: storage error:");
    assert!(
        line.contains("SQLite error"),
        "the copies read's 500 names its storage error: {line:?}"
    );
}

// A request that succeeds writes no storage error line, so the line above is
// evidence of a failure rather than startup noise.
#[tokio::test]
async fn a_successful_request_writes_no_storage_error_line() {
    let server = ServerUnderTest::start();

    let response = server
        .client
        .get("/v1/sources/src_missing/items/msg-1/copies")
        .await
        .expect("the request completes");
    assert_eq!(response.status, 404, "body: {}", response.text());

    let stderr = server.drain_stderr();
    assert!(
        !stderr
            .iter()
            .any(|line| line.contains("hausteich-server: storage error:")),
        "a missing source is a 404, not a logged storage error: {stderr:?}"
    );
}
