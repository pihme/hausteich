#![allow(dead_code)]

use std::collections::BTreeMap;
use std::net::SocketAddr;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::watch;

#[derive(Clone)]
pub struct MockMessage {
    pub uid: u64,
    pub flags: Vec<String>,
    pub raw: Vec<u8>,
}

impl MockMessage {
    pub fn new(uid: u64, flags: &[&str], raw: impl Into<Vec<u8>>) -> Self {
        Self {
            uid,
            flags: flags.iter().map(|flag| flag.to_string()).collect(),
            raw: raw.into(),
        }
    }
}

#[derive(Clone)]
pub struct MockMailbox {
    pub messages: Vec<MockMessage>,
    pub noselect: bool,
}

impl MockMailbox {
    pub fn new(messages: Vec<MockMessage>) -> Self {
        Self {
            messages,
            noselect: false,
        }
    }

    pub fn noselect() -> Self {
        Self {
            messages: Vec::new(),
            noselect: true,
        }
    }
}

struct MockState {
    mailbox_list: Vec<(String, bool)>,
    mailboxes: Mutex<BTreeMap<String, Vec<MockMessage>>>,
    uidvalidity: Mutex<BTreeMap<String, u32>>,
    commands: Mutex<Vec<String>>,
    active_connections: AtomicUsize,
    username: String,
    password: String,
    /// When true, a `BODY.PEEK[]` / `BODY[]` waits until it is cleared.
    body_hold: watch::Sender<bool>,
    body_hold_rx: watch::Receiver<bool>,
    /// Body fetches currently blocked on `body_hold`.
    body_waiting: AtomicUsize,
}

pub struct MockImapServer {
    addr: SocketAddr,
    state: Arc<MockState>,
    handle: tokio::task::JoinHandle<()>,
}

impl MockImapServer {
    pub async fn start(mailboxes: BTreeMap<String, MockMailbox>) -> Self {
        Self::start_with_login(mailboxes, "alice@example.test", "synthetic-password").await
    }

    pub async fn start_with_login(
        mailboxes: BTreeMap<String, MockMailbox>,
        username: &str,
        password: &str,
    ) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind mock IMAP");
        let addr = listener.local_addr().expect("mock IMAP addr");
        let mailbox_list: Vec<(String, bool)> = mailboxes
            .iter()
            .map(|(name, mailbox)| (name.clone(), mailbox.noselect))
            .collect();
        let mailboxes = mailboxes
            .into_iter()
            .map(|(name, mailbox)| (name, mailbox.messages))
            .collect();
        let uidvalidity = mailbox_list
            .iter()
            .map(|(name, _)| (name.clone(), 1u32))
            .collect();
        let (body_hold, body_hold_rx) = watch::channel(false);
        let state = Arc::new(MockState {
            mailbox_list,
            mailboxes: Mutex::new(mailboxes),
            uidvalidity: Mutex::new(uidvalidity),
            commands: Mutex::new(Vec::new()),
            active_connections: AtomicUsize::new(0),
            username: username.to_string(),
            password: password.to_string(),
            body_hold,
            body_hold_rx,
            body_waiting: AtomicUsize::new(0),
        });
        let state_for_task = Arc::clone(&state);
        let handle = tokio::spawn(async move {
            while let Ok((stream, _)) = listener.accept().await {
                let state = Arc::clone(&state_for_task);
                state.active_connections.fetch_add(1, Ordering::SeqCst);
                tokio::spawn(async move {
                    let _ = serve_connection(stream, Arc::clone(&state)).await;
                    state.active_connections.fetch_sub(1, Ordering::SeqCst);
                });
            }
        });
        Self {
            addr,
            state,
            handle,
        }
    }

    pub fn port(&self) -> u16 {
        self.addr.port()
    }

    pub fn commands(&self) -> Vec<String> {
        self.state.commands.lock().expect("commands lock").clone()
    }

    /// How many full-body fetches (`BODY.PEEK[]` or `BODY[]`) the server has
    /// served. Counted on the server side, so a count taken after
    /// [`Self::wait_idle`] does not race the recording of the commands.
    pub fn body_fetch_count(&self) -> usize {
        self.state
            .commands
            .lock()
            .expect("commands lock")
            .iter()
            .filter(|line| {
                let uppercase = line.to_ascii_uppercase();
                uppercase.contains("BODY.PEEK[]") || uppercase.contains("BODY[]")
            })
            .count()
    }

    /// Waits until every accepted connection has finished serving, so all of
    /// its commands are recorded. Use this before snapshotting `commands()` to
    /// avoid racing the asynchronous command recording.
    pub async fn wait_idle(&self) {
        while self.state.active_connections.load(Ordering::SeqCst) != 0 {
            tokio::time::sleep(Duration::from_millis(1)).await;
        }
    }

    /// Makes the next full-body fetches wait until [`Self::release_body_fetches`].
    pub fn hold_body_fetches(&self) {
        self.state.body_waiting.store(0, Ordering::SeqCst);
        self.state
            .body_hold
            .send(true)
            .expect("body-hold receiver is kept");
    }

    /// Lets held full-body fetches continue.
    pub fn release_body_fetches(&self) {
        self.state
            .body_hold
            .send(false)
            .expect("body-hold receiver is kept");
    }

    /// How many full-body fetches are blocked in [`Self::hold_body_fetches`].
    pub fn body_fetches_waiting(&self) -> usize {
        self.state.body_waiting.load(Ordering::SeqCst)
    }

    /// Replaces the messages in an existing mock mailbox between sync runs.
    pub fn set_messages(&self, folder: &str, messages: Vec<MockMessage>) {
        let mut mailboxes = self.state.mailboxes.lock().expect("mailboxes lock");
        assert!(
            self.state
                .mailbox_list
                .iter()
                .any(|(name, _)| name == folder),
            "folders must be present when the mock server starts: {folder}"
        );
        mailboxes.insert(folder.to_string(), messages);
    }

    /// Changes a folder's UIDVALIDITY, simulating a server-side renumbering.
    pub fn set_uidvalidity(&self, folder: &str, value: u32) {
        let mut uidvalidity = self.state.uidvalidity.lock().expect("uidvalidity lock");
        uidvalidity.insert(folder.to_string(), value);
    }
}

impl Drop for MockImapServer {
    fn drop(&mut self) {
        self.handle.abort();
    }
}

async fn serve_connection(stream: TcpStream, state: Arc<MockState>) -> std::io::Result<()> {
    let (read_half, mut write_half) = stream.into_split();
    let mut reader = BufReader::new(read_half);
    write_half
        .write_all(b"* OK [CAPABILITY IMAP4rev1] mock ready\r\n")
        .await?;

    let mut selected: Option<String> = None;
    let mut line = String::new();
    loop {
        line.clear();
        let read = reader.read_line(&mut line).await?;
        if read == 0 {
            break;
        }
        let trimmed = line.trim_end_matches(['\r', '\n']).to_string();
        state
            .commands
            .lock()
            .expect("commands lock")
            .push(trimmed.clone());

        let Some((tag, rest)) = trimmed.split_once(' ') else {
            break;
        };
        let (verb, args) = rest.split_once(' ').unwrap_or((rest, ""));
        let verb_upper = verb.to_ascii_uppercase();
        match verb_upper.as_str() {
            "LOGIN" => {
                let tokens = parse_args_quoted(args);
                if tokens.len() == 2 && tokens[0] == state.username && tokens[1] == state.password {
                    write_half
                        .write_all(format!("{tag} OK LOGIN completed\r\n").as_bytes())
                        .await?;
                } else {
                    write_half
                        .write_all(
                            format!("{tag} NO [AUTHENTICATIONFAILED] invalid credentials\r\n")
                                .as_bytes(),
                        )
                        .await?;
                }
            }
            "LIST" => {
                for (name, noselect) in &state.mailbox_list {
                    let flags = if *noselect {
                        "\\Noselect"
                    } else {
                        "\\HasNoChildren"
                    };
                    write_half
                        .write_all(
                            format!("* LIST ({flags}) \"/\" \"{}\"\r\n", escape_quoted(name))
                                .as_bytes(),
                        )
                        .await?;
                }
                write_half
                    .write_all(format!("{tag} OK LIST completed\r\n").as_bytes())
                    .await?;
            }
            "EXAMINE" => {
                let tokens = parse_args_quoted(args);
                let folder = tokens.first().cloned().unwrap_or_default();
                if state.mailbox_list.iter().any(|(name, _)| name == &folder) {
                    selected = Some(folder.clone());
                    let uidvalidity = state
                        .uidvalidity
                        .lock()
                        .expect("uidvalidity lock")
                        .get(&folder)
                        .copied()
                        .unwrap_or(1);
                    write_half
                        .write_all(
                            format!(
                                "* OK [UIDVALIDITY {uidvalidity}] UIDVALIDITY for \"{folder}\"\r\n"
                            )
                            .as_bytes(),
                        )
                        .await?;
                    let uidnext = {
                        let mailboxes = state.mailboxes.lock().expect("mailboxes lock");
                        mailboxes
                            .get(&folder)
                            .and_then(|messages| messages.iter().map(|m| m.uid).max())
                            .map_or(1, |max| max + 1)
                    };
                    write_half
                        .write_all(
                            format!("* OK [UIDNEXT {uidnext}] Predicted next UID\r\n").as_bytes(),
                        )
                        .await?;
                    write_half
                        .write_all(format!("{tag} OK [READ-ONLY] EXAMINE completed\r\n").as_bytes())
                        .await?;
                } else {
                    write_half
                        .write_all(format!("{tag} NO no such mailbox\r\n").as_bytes())
                        .await?;
                }
            }
            "UID" => {
                let uppercase = args.to_ascii_uppercase();
                if uppercase.starts_with("SEARCH ALL") {
                    let uids: Vec<String> = {
                        let mailboxes = state.mailboxes.lock().expect("mailboxes lock");
                        selected
                            .as_ref()
                            .and_then(|folder| mailboxes.get(folder))
                            .map(|messages| {
                                messages
                                    .iter()
                                    .map(|message| message.uid.to_string())
                                    .collect()
                            })
                            .unwrap_or_default()
                    };
                    if !uids.is_empty() {
                        write_half
                            .write_all(format!("* SEARCH {}\r\n", uids.join(" ")).as_bytes())
                            .await?;
                    }
                    write_half
                        .write_all(format!("{tag} OK SEARCH completed\r\n").as_bytes())
                        .await?;
                } else if uppercase.starts_with("SEARCH HEADER MESSAGE-ID") {
                    let tokens = parse_args_quoted(args);
                    let needle = tokens
                        .get(3)
                        .cloned()
                        .unwrap_or_default()
                        .trim_matches(|ch| ch == '<' || ch == '>')
                        .to_string();
                    let uids: Vec<String> = {
                        let mailboxes = state.mailboxes.lock().expect("mailboxes lock");
                        selected
                            .as_ref()
                            .and_then(|folder| mailboxes.get(folder))
                            .map(|messages| {
                                messages
                                    .iter()
                                    .filter(|message| {
                                        raw_message_id(&message.raw).as_deref()
                                            == Some(needle.as_str())
                                    })
                                    .map(|message| message.uid.to_string())
                                    .collect()
                            })
                            .unwrap_or_default()
                    };
                    if !uids.is_empty() {
                        write_half
                            .write_all(format!("* SEARCH {}\r\n", uids.join(" ")).as_bytes())
                            .await?;
                    }
                    write_half
                        .write_all(format!("{tag} OK SEARCH completed\r\n").as_bytes())
                        .await?;
                } else if uppercase.starts_with("FETCH ") {
                    let uid_set = args.split_whitespace().nth(1).unwrap_or_default();
                    let range = parse_uid_set(uid_set);
                    let header_only = uppercase.contains("HEADER.FIELDS");
                    let body_fetch =
                        uppercase.contains("BODY.PEEK[]") || uppercase.contains("BODY[]");
                    let messages: Vec<MockMessage> = {
                        let mailboxes = state.mailboxes.lock().expect("mailboxes lock");
                        selected
                            .as_ref()
                            .and_then(|folder| mailboxes.get(folder))
                            .cloned()
                            .unwrap_or_default()
                    };
                    let mut seq = 0usize;
                    for message in messages {
                        if let Some((start, end)) = range {
                            if message.uid < start {
                                continue;
                            }
                            if let Some(end) = end {
                                if message.uid > end {
                                    continue;
                                }
                            }
                        }
                        seq += 1;
                        let flags = message.flags.join(" ");
                        if header_only {
                            let header = header_block(&message.raw);
                            write_half
                                .write_all(
                                    format!(
                                        "* {seq} FETCH (UID {} FLAGS ({flags}) BODY[HEADER.FIELDS (MESSAGE-ID)] {{{}}}\r\n",
                                        message.uid,
                                        header.len()
                                    )
                                    .as_bytes(),
                                )
                                .await?;
                            write_half.write_all(header).await?;
                            write_half.write_all(b")\r\n").await?;
                        } else if body_fetch {
                            if *state.body_hold.borrow() {
                                state.body_waiting.fetch_add(1, Ordering::SeqCst);
                                let mut hold = state.body_hold.subscribe();
                                while *hold.borrow() {
                                    if hold.changed().await.is_err() {
                                        break;
                                    }
                                }
                                state.body_waiting.fetch_sub(1, Ordering::SeqCst);
                            }
                            write_half
                                .write_all(
                                    format!(
                                        "* {seq} FETCH (UID {} FLAGS ({flags}) BODY[] {{{}}}\r\n",
                                        message.uid,
                                        message.raw.len()
                                    )
                                    .as_bytes(),
                                )
                                .await?;
                            write_half.write_all(&message.raw).await?;
                            write_half.write_all(b")\r\n").await?;
                        } else {
                            write_half
                                .write_all(
                                    format!(
                                        "* {seq} FETCH (UID {} FLAGS ({flags}))\r\n",
                                        message.uid
                                    )
                                    .as_bytes(),
                                )
                                .await?;
                        }
                    }
                    write_half
                        .write_all(format!("{tag} OK FETCH completed\r\n").as_bytes())
                        .await?;
                } else {
                    write_half
                        .write_all(format!("{tag} BAD unsupported UID command\r\n").as_bytes())
                        .await?;
                }
            }
            "CAPABILITY" => {
                write_half.write_all(b"* CAPABILITY IMAP4rev1\r\n").await?;
                write_half
                    .write_all(format!("{tag} OK CAPABILITY completed\r\n").as_bytes())
                    .await?;
            }
            "LOGOUT" => {
                write_half.write_all(b"* BYE logging out\r\n").await?;
                write_half
                    .write_all(format!("{tag} OK LOGOUT completed\r\n").as_bytes())
                    .await?;
                break;
            }
            _ => {
                write_half
                    .write_all(format!("{tag} BAD unsupported command\r\n").as_bytes())
                    .await?;
            }
        }
    }
    let _ = tokio::time::timeout(Duration::from_millis(10), write_half.flush()).await;
    Ok(())
}

fn escape_quoted(value: &str) -> String {
    value.replace('\\', "\\\\").replace('"', "\\\"")
}

fn raw_message_id(raw: &[u8]) -> Option<String> {
    let text = String::from_utf8_lossy(raw);
    let lower = text.to_ascii_lowercase();
    let start = lower.find("message-id:")? + "message-id:".len();
    let value = text[start..].trim_start().lines().next()?.trim();
    let value = value.trim_start_matches('<').trim_end_matches('>').trim();
    (!value.is_empty()).then(|| value.to_string())
}

/// Parses a UID set token like `7`, `7:*` or `1:10` into an inclusive range;
/// `None` means the whole mailbox and `Some(None)` means "from start upward".
fn parse_uid_set(token: &str) -> Option<(u64, Option<u64>)> {
    if let Some(start) = token.strip_suffix(":*") {
        return Some((start.parse().ok()?, None));
    }
    if let Some((start, end)) = token.split_once(':') {
        return Some((start.parse().ok()?, Some(end.parse().ok()?)));
    }
    let single = token.parse().ok()?;
    Some((single, Some(single)))
}

/// The header section of a raw message, up to and including the blank line that
/// separates headers from the body.
fn header_block(raw: &[u8]) -> &[u8] {
    if let Some(pos) = find_bytes(raw, b"\r\n\r\n") {
        return &raw[..pos + 4];
    }
    if let Some(pos) = find_bytes(raw, b"\n\n") {
        return &raw[..pos + 2];
    }
    raw
}

fn find_bytes(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    haystack
        .windows(needle.len())
        .position(|window| window == needle)
}

fn parse_args_quoted(args: &str) -> Vec<String> {
    let mut tokens = Vec::new();
    let mut current = String::new();
    let mut chars = args.chars().peekable();
    let mut in_quotes = false;
    let mut has_token = false;
    while let Some(ch) = chars.next() {
        match ch {
            '"' if !in_quotes => {
                in_quotes = true;
                has_token = true;
            }
            '"' if in_quotes => {
                in_quotes = false;
                tokens.push(std::mem::take(&mut current));
                has_token = false;
            }
            '\\' if in_quotes => {
                if let Some(next) = chars.next() {
                    current.push(next);
                }
            }
            ' ' | '\t' if !in_quotes => {
                if has_token {
                    tokens.push(std::mem::take(&mut current));
                    has_token = false;
                }
            }
            _ => {
                current.push(ch);
                has_token = true;
            }
        }
    }
    if has_token || in_quotes {
        tokens.push(current);
    }
    tokens
}

use hausteich_client::PinnedClient;
use hausteich_server::{start_server_with_fetch_config, FetchConfig, RunningServer, ServerConfig};
use tempfile::TempDir;

pub struct TestHausteich {
    pub dir: TempDir,
    pub server: RunningServer,
    pub client: PinnedClient,
}

impl TestHausteich {
    pub async fn start() -> Self {
        Self::start_with_fetch_config(FetchConfig::default()).await
    }

    pub async fn start_with_fetch_config(fetch_config: FetchConfig) -> Self {
        let dir = tempfile::tempdir().expect("tempdir");
        let config = ServerConfig {
            data_dir: dir.path().to_path_buf(),
            listen_addr: "127.0.0.1:0".parse().expect("listen addr"),
        };
        let server = start_server_with_fetch_config(config, fetch_config)
            .await
            .expect("Hausteich server starts");
        let client =
            PinnedClient::new(&server.base_url(), &server.fingerprint()).expect("pinned client");
        Self {
            dir,
            server,
            client,
        }
    }

    pub fn base_url(&self) -> String {
        self.server.base_url()
    }

    pub fn fingerprint(&self) -> String {
        self.server.fingerprint()
    }

    /// Reads one source's `data-last-item-change` marker from the dashboard.
    /// An empty string means the source has never recorded an item change. The
    /// marker moves on every write to a stored item, so an unchanged marker
    /// means the sync wrote nothing.
    pub async fn last_item_change(&self, source_id: &str) -> String {
        let page = self.client.get("/").await.expect("admin UI loads");
        let html = page.text();
        let marker = format!("data-source-id=\"{source_id}\"");
        let start = html
            .find(&marker)
            .unwrap_or_else(|| panic!("dashboard has a row for source {source_id}"));
        let row = &html[start..];
        let key = "data-last-item-change=\"";
        let value_start = row.find(key).expect("source row carries the marker") + key.len();
        let rest = &row[value_start..];
        let end = rest.find('"').expect("marker value is quoted");
        rest[..end].to_string()
    }

    /// Waits for the first pending registration and returns its id.
    pub async fn wait_for_pending_registration(&self) -> String {
        for _ in 0..200 {
            let page = self.client.get("/").await.expect("admin UI loads");
            let html = page.text();
            if let Some(start) = html.find("data-registration-id=\"") {
                let rest = &html[start + "data-registration-id=\"".len()..];
                if let Some(end) = rest.find('"') {
                    return rest[..end].to_string();
                }
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        panic!("no pending registration appeared");
    }

    pub async fn decide_registration(
        &self,
        registration_id: &str,
        action: &str,
        names: &[(&str, &str)],
    ) {
        let mut form: Vec<(String, String)> = vec![("action".to_string(), action.to_string())];
        for (index, (name, kind)) in names.iter().enumerate() {
            form.push((format!("source_{index}_name"), name.to_string()));
            form.push((format!("source_{index}_kind"), kind.to_string()));
        }
        let fields: Vec<(&str, &str)> = form
            .iter()
            .map(|(key, value)| (key.as_str(), value.as_str()))
            .collect();
        let response = self
            .client
            .post_form(&format!("/admin/registrations/{registration_id}"), &fields)
            .await
            .expect("admin form request completes");
        assert_eq!(response.status, 303, "admin form redirects");
    }
}

// ---------------------------------------------------------------------------
// A synthetic docling-serve for the Docling conversion tests.
// ---------------------------------------------------------------------------

#[derive(Clone, Debug)]
pub struct DoclingBehavior {
    /// Keep answering `pending`, so the client has to stop at its own budget.
    pub poll_never_finishes: bool,
    /// How many polls answer `pending` before the task reports `success`.
    pub pending_polls: usize,
    /// The `status` in the result body.
    pub result_status: String,
    /// The `document.text_content` in the result body: the OCR reading.
    pub text_content: String,
    /// The `document.json_content` in the result body.
    pub json_content: serde_json::Value,
}

impl Default for DoclingBehavior {
    fn default() -> Self {
        Self {
            poll_never_finishes: false,
            pending_polls: 0,
            result_status: "success".to_string(),
            text_content: String::new(),
            json_content: serde_json::json!({
                "schema_name": "DoclingDocument",
                "version": "1.0.0",
                "name": "synthetic",
                "texts": [{
                    "self_ref": "#/texts/0",
                    "label": "text",
                    "text": "Converted text."
                }],
                "pictures": [{
                    "self_ref": "#/pictures/0",
                    "image": {
                        "mimetype": "image/png",
                        "dpi": 72,
                        "uri": "data:image/png;base64,UElDVERBVEE="
                    }
                }],
                "pages": [{
                    "page_no": 1,
                    "image": {
                        "mimetype": "image/png",
                        "uri": "data:image/png;base64,UEFHRURBVEE="
                    }
                }]
            }),
        }
    }
}

#[derive(Clone, Debug)]
pub struct DoclingFile {
    pub filename: String,
    pub content_type: String,
    pub bytes: Vec<u8>,
}

#[derive(Clone, Debug)]
pub struct DoclingRequest {
    pub method: String,
    pub path: String,
    pub headers: BTreeMap<String, String>,
    pub fields: BTreeMap<String, Vec<String>>,
    pub files: Vec<DoclingFile>,
}

impl DoclingRequest {
    pub fn field(&self, name: &str) -> Option<&str> {
        self.fields
            .get(name)
            .and_then(|values| values.first())
            .map(String::as_str)
    }

    pub fn field_values(&self, name: &str) -> &[String] {
        self.fields.get(name).map(Vec::as_slice).unwrap_or(&[])
    }
}

struct MockDoclingState {
    key: String,
    behavior: Mutex<DoclingBehavior>,
    requests: Mutex<Vec<DoclingRequest>>,
    /// Conversion tasks the client has opened and not yet read the result of.
    open_tasks: std::sync::atomic::AtomicUsize,
    /// How many polls have been answered, for `pending_polls`.
    polls: std::sync::atomic::AtomicUsize,
    /// Whether a task was opened while another one was still open. The shared
    /// queue forbids it: one file at a time, whether document or picture.
    overlapped: std::sync::atomic::AtomicBool,
}

impl MockDoclingState {
    fn note_task_opened(&self) {
        use std::sync::atomic::Ordering;
        if self.open_tasks.fetch_add(1, Ordering::SeqCst) > 0 {
            self.overlapped.store(true, Ordering::SeqCst);
        }
    }

    fn note_task_finished(&self) {
        use std::sync::atomic::Ordering;
        let _ = self
            .open_tasks
            .try_update(Ordering::SeqCst, Ordering::SeqCst, |open| {
                open.checked_sub(1)
            });
    }
}

pub struct MockDocling {
    addr: SocketAddr,
    state: Arc<MockDoclingState>,
    handle: tokio::task::JoinHandle<()>,
}

impl MockDocling {
    pub async fn start(key: &str, behavior: DoclingBehavior) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind mock docling");
        let addr = listener.local_addr().expect("mock docling addr");
        let state = Arc::new(MockDoclingState {
            key: key.to_string(),
            behavior: Mutex::new(behavior),
            requests: Mutex::new(Vec::new()),
            open_tasks: std::sync::atomic::AtomicUsize::new(0),
            polls: std::sync::atomic::AtomicUsize::new(0),
            overlapped: std::sync::atomic::AtomicBool::new(false),
        });
        let state_for_task = Arc::clone(&state);
        let handle = tokio::spawn(async move {
            while let Ok((stream, _)) = listener.accept().await {
                let state = Arc::clone(&state_for_task);
                tokio::spawn(async move {
                    let _ = serve_docling(stream, state).await;
                });
            }
        });
        Self {
            addr,
            state,
            handle,
        }
    }

    pub fn base_url(&self) -> String {
        format!("http://{}", self.addr)
    }

    pub fn set_behavior(&self, behavior: DoclingBehavior) {
        *self.state.behavior.lock().expect("behavior lock") = behavior;
    }

    pub fn requests(&self) -> Vec<DoclingRequest> {
        self.state.requests.lock().expect("requests lock").clone()
    }

    pub fn posts(&self) -> Vec<DoclingRequest> {
        self.requests()
            .into_iter()
            .filter(|request| request.method == "POST")
            .collect()
    }

    /// Whether a conversion task was opened while another was still open.
    pub fn overlapped(&self) -> bool {
        use std::sync::atomic::Ordering;
        self.state.overlapped.load(Ordering::SeqCst)
    }
}

impl Drop for MockDocling {
    fn drop(&mut self) {
        self.handle.abort();
    }
}

async fn serve_docling(stream: TcpStream, state: Arc<MockDoclingState>) -> std::io::Result<()> {
    let (read_half, mut write_half) = stream.into_split();
    let mut reader = BufReader::new(read_half);

    let mut request_line = String::new();
    if reader.read_line(&mut request_line).await? == 0 {
        return Ok(());
    }
    let mut parts = request_line.split_whitespace();
    let method = parts.next().unwrap_or_default().to_string();
    let path = parts.next().unwrap_or_default().to_string();

    let mut headers = BTreeMap::new();
    loop {
        let mut line = String::new();
        if reader.read_line(&mut line).await? == 0 {
            break;
        }
        if line == "\r\n" || line == "\n" {
            break;
        }
        if let Some((name, value)) = line.split_once(':') {
            headers.insert(name.trim().to_ascii_lowercase(), value.trim().to_string());
        }
    }
    let length: usize = headers
        .get("content-length")
        .and_then(|value| value.parse().ok())
        .unwrap_or(0);
    let mut body = vec![0u8; length];
    if length > 0 {
        use tokio::io::AsyncReadExt;
        reader.read_exact(&mut body).await?;
    }

    let (fields, files) = match headers.get("content-type") {
        Some(content_type) => parse_multipart(content_type, &body),
        None => (BTreeMap::new(), Vec::new()),
    };
    let request = DoclingRequest {
        method: method.clone(),
        path: path.clone(),
        headers: headers.clone(),
        fields,
        files,
    };
    state.requests.lock().expect("requests lock").push(request);

    let authorized = headers.get("x-api-key").map(String::as_str) == Some(state.key.as_str());
    if !authorized {
        return write_docling_json(
            &mut write_half,
            401,
            &serde_json::json!({ "detail": "unauthorized" }),
        )
        .await;
    }

    let behavior = state.behavior.lock().expect("behavior lock").clone();
    match (method.as_str(), path.as_str()) {
        ("POST", "/v1/convert/file/async") => {
            state.note_task_opened();
            write_docling_json(
                &mut write_half,
                200,
                &serde_json::json!({
                    "task_id": "task-1",
                    "task_type": "convert",
                    "task_status": "pending"
                }),
            )
            .await
        }
        ("GET", "/v1/status/poll/task-1") => {
            let polls = state
                .polls
                .fetch_add(1, std::sync::atomic::Ordering::SeqCst)
                + 1;
            let status = if behavior.poll_never_finishes || polls <= behavior.pending_polls {
                "pending"
            } else {
                "success"
            };
            write_docling_json(
                &mut write_half,
                200,
                &serde_json::json!({
                    "task_id": "task-1",
                    "task_type": "convert",
                    "task_status": status
                }),
            )
            .await
        }
        ("GET", "/v1/result/task-1") => {
            state.note_task_finished();
            write_docling_json(
                &mut write_half,
                200,
                &serde_json::json!({
                    "document": {
                        "json_content": behavior.json_content,
                        "text_content": behavior.text_content
                    },
                    "status": behavior.result_status,
                    "processing_time": 0.1
                }),
            )
            .await
        }
        _ => {
            write_docling_json(
                &mut write_half,
                404,
                &serde_json::json!({ "detail": "not found" }),
            )
            .await
        }
    }
}

async fn write_docling_json(
    stream: &mut tokio::net::tcp::OwnedWriteHalf,
    status: u16,
    value: &serde_json::Value,
) -> std::io::Result<()> {
    let body = serde_json::to_vec(value).expect("serialize mock docling answer");
    let reason = match status {
        200 => "OK",
        401 => "Unauthorized",
        _ => "Not Found",
    };
    let head = format!(
        "HTTP/1.1 {status} {reason}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        body.len()
    );
    stream.write_all(head.as_bytes()).await?;
    stream.write_all(&body).await
}

fn parse_multipart(
    content_type: &str,
    body: &[u8],
) -> (BTreeMap<String, Vec<String>>, Vec<DoclingFile>) {
    let boundary = content_type
        .split(';')
        .find_map(|part| part.trim().strip_prefix("boundary="))
        .map(|value| value.trim_matches('"').to_string())
        .expect("multipart boundary");
    let delimiter = format!("--{boundary}").into_bytes();
    let mut fields: BTreeMap<String, Vec<String>> = BTreeMap::new();
    let mut files = Vec::new();
    let positions = find_all(body, &delimiter);
    for pair in positions.windows(2) {
        let segment = &body[pair[0] + delimiter.len()..pair[1]];
        let segment = segment.strip_prefix(b"\r\n").unwrap_or(segment);
        let Some(split) = find(segment, b"\r\n\r\n") else {
            continue;
        };
        let head = String::from_utf8_lossy(&segment[..split]);
        let content = &segment[split + 4..];
        let content = content.strip_suffix(b"\r\n").unwrap_or(content);
        if segment.starts_with(b"--") {
            break;
        }
        let mut name = None;
        let mut filename = None;
        let mut part_type = String::new();
        for line in head.lines() {
            let Some((key, value)) = line.split_once(':') else {
                continue;
            };
            let key = key.trim().to_ascii_lowercase();
            let value = value.trim();
            if key == "content-disposition" {
                name = quoted_parameter(value, "name");
                filename = quoted_parameter(value, "filename");
            } else if key == "content-type" {
                part_type = value.to_string();
            }
        }
        let Some(name) = name else {
            continue;
        };
        match filename {
            Some(filename) => files.push(DoclingFile {
                filename,
                content_type: part_type,
                bytes: content.to_vec(),
            }),
            None => fields
                .entry(name)
                .or_default()
                .push(String::from_utf8_lossy(content).into_owned()),
        }
    }
    (fields, files)
}

fn find(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    haystack
        .windows(needle.len())
        .position(|window| window == needle)
}

fn find_all(haystack: &[u8], needle: &[u8]) -> Vec<usize> {
    let mut positions = Vec::new();
    let mut offset = 0;
    while let Some(position) = find(&haystack[offset..], needle) {
        positions.push(offset + position);
        offset += position + needle.len();
    }
    positions
}

fn quoted_parameter(value: &str, name: &str) -> Option<String> {
    let marker = format!("{name}=\"");
    let start = value.find(&marker)? + marker.len();
    let rest = &value[start..];
    let end = rest.find('"')?;
    Some(rest[..end].to_string())
}
