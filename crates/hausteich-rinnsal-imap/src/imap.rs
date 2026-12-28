//! Minimal read-only IMAP client.
//!
//! The client only opens folders with `EXAMINE`, lists with `LIST`, searches
//! with `UID SEARCH ALL` and fetches bodies with `BODY.PEEK[]`. It never sends
//! `SELECT`, `STORE`, `COPY`, `MOVE`, `DELETE`, `EXPUNGE` or `APPEND`.

use std::fmt;
use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context, Poll};

use rustls::pki_types::ServerName;
use rustls::{ClientConfig, RootCertStore};
use tokio::io::{
    AsyncBufReadExt, AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, BufReader, ReadHalf,
    WriteHalf,
};
use tokio::net::TcpStream;
use tokio_rustls::TlsConnector;

use crate::config::MailboxConfig;

/// One message fetched from an IMAP folder.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FetchedMessage {
    pub folder: String,
    pub flags: Vec<String>,
    pub raw: Vec<u8>,
}

/// What `EXAMINE` reports about a folder: its UIDVALIDITY token and the
/// predicted UIDNEXT. Both are optional; a server may omit either.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct FolderStatus {
    pub uidvalidity: Option<String>,
    pub uidnext: Option<u64>,
}

/// One message's UID and flags from a body-less flags fetch.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UidFlags {
    pub uid: u64,
    pub flags: Vec<String>,
}

/// One message's UID, flags and raw header bytes from a header-only fetch.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FetchedHeaders {
    pub uid: u64,
    pub flags: Vec<String>,
    pub header: Vec<u8>,
}

/// Errors returned by the IMAP client.
#[derive(Debug, thiserror::Error)]
pub enum ImapError {
    #[error("IMAP I/O error: {0}")]
    Io(#[from] std::io::Error),
    #[error("IMAP TLS error: {0}")]
    Tls(#[from] rustls::Error),
    #[error("invalid IMAP server name: {0}")]
    InvalidServerName(String),
    #[error("IMAP protocol error: {0}")]
    Protocol(String),
    #[error("IMAP login failed for {username} at {host}: {reason}")]
    LoginRejected {
        host: String,
        username: String,
        reason: String,
    },
    #[error("could not open IMAP folder {folder:?}: {reason}")]
    FolderRejected { folder: String, reason: String },
    #[error("IMAP server rejected {command}: {reason}")]
    CommandRejected { command: String, reason: String },
}

/// IMAP account parameters.
#[derive(Clone)]
pub struct ImapClient {
    host: String,
    port: u16,
    tls: bool,
    username: String,
    password: String,
}

impl fmt::Debug for ImapClient {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ImapClient")
            .field("host", &self.host)
            .field("port", &self.port)
            .field("tls", &self.tls)
            .field("username", &self.username)
            .field("password", &"<redacted>")
            .finish()
    }
}

impl ImapClient {
    pub fn new(
        host: impl Into<String>,
        port: u16,
        tls: bool,
        username: impl Into<String>,
        password: impl Into<String>,
    ) -> Self {
        Self {
            host: host.into(),
            port,
            tls,
            username: username.into(),
            password: password.into(),
        }
    }

    pub fn from_config(config: &MailboxConfig) -> Self {
        Self::new(
            config.host.clone(),
            config.port,
            config.tls,
            config.username.clone(),
            config.password.clone(),
        )
    }

    /// Opens a session, logs in and returns it.
    pub async fn connect(&self) -> Result<ImapSession, ImapError> {
        if self.username.contains(['\r', '\n']) || self.password.contains(['\r', '\n']) {
            return Err(ImapError::Protocol(
                "IMAP credentials must not contain line breaks".to_string(),
            ));
        }
        let tcp = TcpStream::connect((self.host.as_str(), self.port)).await?;
        let stream: Box<dyn AsyncStream> = if self.tls {
            let config = build_tls_config()?;
            let server_name = ServerName::try_from(self.host.clone())
                .map_err(|err| ImapError::InvalidServerName(err.to_string()))?;
            let connector = TlsConnector::from(Arc::new(config));
            Box::new(connector.connect(server_name, tcp).await?)
        } else {
            Box::new(tcp)
        };

        let (read_half, write_half) = tokio::io::split(BoxStream(stream));
        let mut session = ImapSession {
            reader: BufReader::new(read_half),
            writer: write_half,
            next_tag: 1,
            current_folder: None,
        };

        let greeting = session.read_logical().await?;
        let greeting_text = greeting.text();
        let upper = greeting_text.to_ascii_uppercase();
        let preauth = if upper.starts_with("* PREAUTH") {
            true
        } else if upper.starts_with("* OK") {
            false
        } else {
            return Err(ImapError::Protocol(format!(
                "unexpected IMAP greeting: {greeting_text}"
            )));
        };

        if !preauth {
            let command = format!(
                "LOGIN {} {}",
                quote_string(&self.username),
                quote_string(&self.password)
            );
            let result = session.send_command(&command).await?;
            match result.status {
                CommandStatus::Ok => {}
                CommandStatus::No(reason) | CommandStatus::Bad(reason) => {
                    return Err(ImapError::LoginRejected {
                        host: self.host.clone(),
                        username: self.username.clone(),
                        reason,
                    });
                }
            }
        }
        Ok(session)
    }

    /// Connects and fetches all messages from `folders`. With an empty folder
    /// list, all selectable folders returned by `LIST` are read.
    pub async fn fetch_all(&self, folders: &[String]) -> Result<Vec<FetchedMessage>, ImapError> {
        let mut session = self.connect().await?;
        let result = fetch_all_in_session(&mut session, folders).await;
        let _ = session.logout().await;
        result
    }
}

async fn fetch_all_in_session(
    session: &mut ImapSession,
    folders: &[String],
) -> Result<Vec<FetchedMessage>, ImapError> {
    let selected: Vec<String> = if folders.is_empty() {
        session.list_folders().await?
    } else {
        folders.to_vec()
    };
    let mut messages = Vec::new();
    for folder in selected {
        session.examine(&folder).await?;
        let uids = session.uid_search_all().await?;
        for uid in uids {
            if let Some(message) = session.uid_fetch(uid).await? {
                messages.push(message);
            }
        }
    }
    Ok(messages)
}

/// An authenticated IMAP connection.
pub struct ImapSession {
    reader: BufReader<ReadHalf<BoxStream>>,
    writer: WriteHalf<BoxStream>,
    next_tag: u32,
    current_folder: Option<String>,
}

impl ImapSession {
    fn next_tag(&mut self) -> String {
        let tag = format!("A{:04}", self.next_tag);
        self.next_tag += 1;
        tag
    }

    /// Lists mailbox names, skipping `\Noselect` entries.
    pub async fn list_folders(&mut self) -> Result<Vec<String>, ImapError> {
        let untagged = self.command_ok("LIST", "LIST \"\" \"*\"").await?;
        let mut folders = Vec::new();
        for response in untagged {
            let text = response.text();
            let upper = text.to_ascii_uppercase();
            if !upper.starts_with("* LIST") || upper.contains("\\NOSELECT") {
                continue;
            }
            if let Some(name) = parse_list_name(&response) {
                if !folders.contains(&name) {
                    folders.push(name);
                }
            }
        }
        Ok(folders)
    }

    /// Opens `folder` read-only with `EXAMINE` and returns its UIDVALIDITY and
    /// UIDNEXT values when the server reports them.
    pub async fn examine(&mut self, folder: &str) -> Result<FolderStatus, ImapError> {
        if folder.contains(['\r', '\n']) {
            return Err(ImapError::Protocol(
                "folder name must not contain line breaks".to_string(),
            ));
        }
        let command = format!("EXAMINE {}", quote_string(folder));
        let result = self.send_command(&command).await?;
        match result.status {
            CommandStatus::Ok => {
                self.current_folder = Some(folder.to_string());
                Ok(FolderStatus {
                    uidvalidity: parse_uidvalidity(&result.untagged),
                    uidnext: parse_uidnext(&result.untagged),
                })
            }
            CommandStatus::No(reason) | CommandStatus::Bad(reason) => {
                Err(ImapError::FolderRejected {
                    folder: folder.to_string(),
                    reason,
                })
            }
        }
    }

    /// Returns all message UIDs in the currently examined folder.
    pub async fn uid_search_all(&mut self) -> Result<Vec<u64>, ImapError> {
        let untagged = self.command_ok("UID SEARCH ALL", "UID SEARCH ALL").await?;
        Ok(parse_search_uids(&untagged))
    }

    /// Returns the UIDs in the current folder whose `Message-ID` header equals
    /// `message_id` (without the angle brackets).
    pub async fn uid_search_message_id(&mut self, message_id: &str) -> Result<Vec<u64>, ImapError> {
        let needle = format!("<{message_id}>");
        let command = format!("UID SEARCH HEADER MESSAGE-ID {}", quote_string(&needle));
        let untagged = self
            .command_ok("UID SEARCH HEADER MESSAGE-ID", &command)
            .await?;
        Ok(parse_search_uids(&untagged))
    }

    /// Fetches one message body with `BODY.PEEK[]` only, for the O(1) original
    /// fetch path.
    pub async fn uid_fetch_body(&mut self, uid: u64) -> Result<Option<Vec<u8>>, ImapError> {
        let command = format!("UID FETCH {uid} (BODY.PEEK[])");
        let untagged = self.command_ok(&command, &command).await?;
        for response in untagged {
            if !response.text().to_ascii_uppercase().contains("FETCH") {
                continue;
            }
            if let Some(literal) = response.literal() {
                return Ok(Some(literal.to_vec()));
            }
        }
        Ok(None)
    }

    /// Fetches one message body with `BODY.PEEK[]` and its flags.
    pub async fn uid_fetch(&mut self, uid: u64) -> Result<Option<FetchedMessage>, ImapError> {
        let command = format!("UID FETCH {uid} (UID FLAGS BODY.PEEK[])");
        let untagged = self.command_ok(&command, &command).await?;
        for response in untagged {
            let Some(literal) = response.literal() else {
                continue;
            };
            let text = response.text();
            if !text.to_ascii_uppercase().contains("FETCH") {
                continue;
            }
            return Ok(Some(FetchedMessage {
                folder: self.current_folder.clone().unwrap_or_default(),
                flags: parse_flags(&text),
                raw: literal.to_vec(),
            }));
        }
        Ok(None)
    }

    /// Fetches UID and flags for every message from `start` UID upward, without
    /// any body. Used to re-read flags cheaply during reconcile.
    pub async fn uid_fetch_flags(&mut self, start: u64) -> Result<Vec<UidFlags>, ImapError> {
        let command = format!("UID FETCH {start}:* (UID FLAGS)");
        let untagged = self.command_ok(&command, &command).await?;
        let mut out = Vec::new();
        for response in untagged {
            let text = response.text();
            if !text.to_ascii_uppercase().contains("FETCH") {
                continue;
            }
            if let Some(uid) = parse_fetch_uid(&text) {
                out.push(UidFlags {
                    uid,
                    flags: parse_flags(&text),
                });
            }
        }
        Ok(out)
    }

    /// Fetches UID, flags and the `Message-ID` header for every message from
    /// `start` UID upward, without any body. Used to discover new messages and
    /// their stable ids during reconcile.
    pub async fn uid_fetch_headers(
        &mut self,
        start: u64,
    ) -> Result<Vec<FetchedHeaders>, ImapError> {
        let command =
            format!("UID FETCH {start}:* (UID FLAGS BODY.PEEK[HEADER.FIELDS (MESSAGE-ID)])");
        let untagged = self.command_ok(&command, &command).await?;
        let mut out = Vec::new();
        for response in untagged {
            let text = response.text();
            if !text.to_ascii_uppercase().contains("FETCH") {
                continue;
            }
            let Some(literal) = response.literal() else {
                continue;
            };
            let Some(uid) = parse_fetch_uid(&text) else {
                continue;
            };
            out.push(FetchedHeaders {
                uid,
                flags: parse_flags(&text),
                header: literal.to_vec(),
            });
        }
        Ok(out)
    }

    /// Sends `LOGOUT` and ends the session.
    pub async fn logout(mut self) -> Result<(), ImapError> {
        match self.send_command("LOGOUT").await {
            Ok(_) => Ok(()),
            Err(ImapError::Io(_)) => Ok(()),
            Err(err) => Err(err),
        }
    }

    async fn command_ok(
        &mut self,
        label: &str,
        command: &str,
    ) -> Result<Vec<LogicalResponse>, ImapError> {
        let result = self.send_command(command).await?;
        match result.status {
            CommandStatus::Ok => Ok(result.untagged),
            CommandStatus::No(reason) | CommandStatus::Bad(reason) => {
                Err(ImapError::CommandRejected {
                    command: label.to_string(),
                    reason,
                })
            }
        }
    }

    async fn send_command(&mut self, command: &str) -> Result<CommandResult, ImapError> {
        let tag = self.next_tag();
        self.writer
            .write_all(format!("{tag} {command}\r\n").as_bytes())
            .await?;
        self.writer.flush().await?;

        let mut untagged = Vec::new();
        loop {
            let response = self.read_logical().await?;
            let text = response.text();
            let prefix = format!("{tag} ");
            if let Some(rest) = text.strip_prefix(&prefix) {
                let rest = rest.trim();
                let (status_word, reason) = rest.split_once(' ').unwrap_or((rest, ""));
                let reason = reason.trim().to_string();
                let status = match status_word.to_ascii_uppercase().as_str() {
                    "OK" => CommandStatus::Ok,
                    "NO" => CommandStatus::No(reason),
                    "BAD" => CommandStatus::Bad(reason),
                    _ => {
                        return Err(ImapError::Protocol(format!(
                            "unexpected tagged response: {text}"
                        )))
                    }
                };
                return Ok(CommandResult { untagged, status });
            } else if text.starts_with('*') {
                untagged.push(response);
            } else {
                return Err(ImapError::Protocol(format!(
                    "unexpected IMAP response: {text}"
                )));
            }
        }
    }

    async fn read_logical(&mut self) -> Result<LogicalResponse, ImapError> {
        let mut segments = Vec::new();
        loop {
            let mut line = Vec::new();
            let read = self.reader.read_until(b'\n', &mut line).await?;
            if read == 0 {
                return Err(ImapError::Protocol(
                    "IMAP connection closed unexpectedly".to_string(),
                ));
            }
            if !line.ends_with(b"\n") {
                return Err(ImapError::Protocol(
                    "IMAP line did not end with CRLF".to_string(),
                ));
            }
            line.pop();
            if line.ends_with(b"\r") {
                line.pop();
            }
            if let Some((prefix, literal_len)) = split_literal_marker(&line) {
                if !prefix.is_empty() {
                    segments.push(Segment::Text(prefix.to_vec()));
                }
                let literal = read_literal(&mut self.reader, literal_len).await?;
                segments.push(Segment::Literal(literal));
                continue;
            }
            if !line.is_empty() {
                segments.push(Segment::Text(line));
            }
            break;
        }
        Ok(LogicalResponse { segments })
    }
}

struct CommandResult {
    untagged: Vec<LogicalResponse>,
    status: CommandStatus,
}

enum CommandStatus {
    Ok,
    No(String),
    Bad(String),
}

#[derive(Debug, Clone)]
struct LogicalResponse {
    segments: Vec<Segment>,
}

#[derive(Debug, Clone)]
enum Segment {
    Text(Vec<u8>),
    Literal(Vec<u8>),
}

impl LogicalResponse {
    fn text(&self) -> String {
        let mut text = String::new();
        for segment in &self.segments {
            if let Segment::Text(bytes) = segment {
                text.push_str(&String::from_utf8_lossy(bytes));
            }
        }
        text
    }

    fn literal(&self) -> Option<&[u8]> {
        self.segments.iter().find_map(|segment| match segment {
            Segment::Literal(bytes) => Some(bytes.as_slice()),
            Segment::Text(_) => None,
        })
    }
}

trait AsyncStream: AsyncRead + AsyncWrite + Unpin + Send {}
impl<T: AsyncRead + AsyncWrite + Unpin + Send> AsyncStream for T {}

struct BoxStream(Box<dyn AsyncStream>);

impl AsyncRead for BoxStream {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut tokio::io::ReadBuf<'_>,
    ) -> Poll<std::io::Result<()>> {
        Pin::new(&mut *self.0).poll_read(cx, buf)
    }
}

impl AsyncWrite for BoxStream {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<std::io::Result<usize>> {
        Pin::new(&mut *self.0).poll_write(cx, buf)
    }

    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<std::io::Result<()>> {
        Pin::new(&mut *self.0).poll_flush(cx)
    }

    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<std::io::Result<()>> {
        Pin::new(&mut *self.0).poll_shutdown(cx)
    }
}

#[allow(deprecated)] // ring is the only crypto provider compiled into the client
fn build_tls_config() -> Result<ClientConfig, ImapError> {
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let mut roots = RootCertStore::empty();
    roots.extend(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());
    let config = ClientConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()?
        .with_root_certificates(roots)
        .with_no_client_auth();
    Ok(config)
}

/// Reads one IMAP literal. The announced length is not trusted for an
/// allocation: the buffer grows only with the bytes that actually arrive.
async fn read_literal<R: AsyncRead + Unpin>(
    reader: &mut R,
    len: usize,
) -> Result<Vec<u8>, ImapError> {
    let mut literal = Vec::with_capacity(len.min(64 * 1024));
    reader.take(len as u64).read_to_end(&mut literal).await?;
    if literal.len() != len {
        return Err(std::io::Error::new(
            std::io::ErrorKind::UnexpectedEof,
            "IMAP connection closed inside a literal",
        )
        .into());
    }
    Ok(literal)
}

fn split_literal_marker(line: &[u8]) -> Option<(&[u8], usize)> {
    let text = std::str::from_utf8(line).ok()?;
    if !text.ends_with('}') {
        return None;
    }
    let open = text.rfind('{')?;
    let inner = &text[open + 1..text.len() - 1];
    let digits = inner.strip_suffix('+').unwrap_or(inner);
    if digits.is_empty() || !digits.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    let len = digits.parse::<usize>().ok()?;
    Some((&line[..open], len))
}

fn parse_list_name(response: &LogicalResponse) -> Option<String> {
    if let Some(literal) = response.literal() {
        let name = String::from_utf8(literal.to_vec()).ok()?;
        let name = name.trim().to_string();
        return (!name.is_empty()).then_some(name);
    }
    let text = response.text();
    let lower = text.to_ascii_lowercase();
    let start = lower.find("* list")? + "* list".len();
    let mut rest = text.get(start..)?.trim_start();
    if rest.starts_with('(') {
        let end = rest.find(')')?;
        rest = rest.get(end + 1..)?.trim_start();
    }
    if rest.starts_with('"') {
        let (_, after) = parse_quoted_prefix(rest)?;
        rest = after.trim_start();
    } else {
        let (_, after) = rest.split_once(char::is_whitespace)?;
        rest = after.trim_start();
    }
    if rest.starts_with('"') {
        parse_quoted_prefix(rest).map(|(name, _)| name)
    } else {
        rest.split_whitespace().next().map(str::to_string)
    }
}

fn parse_quoted_prefix(input: &str) -> Option<(String, &str)> {
    let mut chars = input.char_indices();
    let (_, first) = chars.next()?;
    if first != '"' {
        return None;
    }
    let mut output = String::new();
    let mut escaped = false;
    for (index, ch) in chars {
        if escaped {
            output.push(ch);
            escaped = false;
            continue;
        }
        match ch {
            '\\' => escaped = true,
            '"' => return Some((output, &input[index + 1..])),
            _ => output.push(ch),
        }
    }
    None
}

fn parse_flags(text: &str) -> Vec<String> {
    let upper = text.to_ascii_uppercase();
    let Some(position) = upper.find("FLAGS") else {
        return Vec::new();
    };
    let rest = text[position + "FLAGS".len()..].trim_start();
    let Some(rest) = rest.strip_prefix('(') else {
        return Vec::new();
    };
    let Some(end) = rest.find(')') else {
        return Vec::new();
    };
    rest[..end].split_whitespace().map(str::to_string).collect()
}

fn parse_search_uids(responses: &[LogicalResponse]) -> Vec<u64> {
    let mut uids = Vec::new();
    for response in responses {
        let text = response.text();
        let upper = text.to_ascii_uppercase();
        if upper.starts_with("* SEARCH") {
            for token in text["* SEARCH".len()..].split_whitespace() {
                if let Ok(uid) = token.parse::<u64>() {
                    uids.push(uid);
                }
            }
        }
    }
    uids
}

fn parse_uidvalidity(responses: &[LogicalResponse]) -> Option<String> {
    for response in responses {
        let text = response.text();
        let upper = text.to_ascii_uppercase();
        let Some(position) = upper.find("[UIDVALIDITY") else {
            continue;
        };
        let rest = text[position + "[UIDVALIDITY".len()..].trim_start();
        let value = rest.split(|ch: char| !ch.is_ascii_digit()).next()?;
        if value.is_empty() {
            return None;
        }
        return Some(value.to_string());
    }
    None
}

fn parse_uidnext(responses: &[LogicalResponse]) -> Option<u64> {
    for response in responses {
        let text = response.text();
        let upper = text.to_ascii_uppercase();
        let Some(position) = upper.find("[UIDNEXT") else {
            continue;
        };
        let rest = text[position + "[UIDNEXT".len()..].trim_start();
        let value = rest.split(|ch: char| !ch.is_ascii_digit()).next()?;
        if let Ok(uidnext) = value.parse::<u64>() {
            return Some(uidnext);
        }
    }
    None
}

/// The UID of one `* n FETCH (UID <uid> ...)` response, or `None` when the
/// response carries no UID token.
fn parse_fetch_uid(text: &str) -> Option<u64> {
    let upper = text.to_ascii_uppercase();
    let position = upper.find("UID")?;
    let rest = text[position + "UID".len()..].trim_start();
    let digits: String = rest.chars().take_while(|ch| ch.is_ascii_digit()).collect();
    digits.parse::<u64>().ok()
}

fn quote_string(value: &str) -> String {
    let escaped = value.replace('\\', "\\\\").replace('"', "\\\"");
    format!("\"{escaped}\"")
}

#[cfg(test)]
mod literal_tests {
    use super::*;

    #[tokio::test]
    async fn a_literal_is_read_exactly_and_leaves_the_following_bytes() {
        let mut reader = &b"abcdeREST"[..];
        assert_eq!(
            read_literal(&mut reader, 5).await.expect("literal"),
            b"abcde"
        );
        assert_eq!(reader, b"REST");
        assert_eq!(
            read_literal(&mut reader, 0).await.expect("empty literal"),
            b""
        );
    }

    #[tokio::test]
    async fn a_literal_announcing_more_than_arrives_fails_without_preallocating() {
        let mut reader = &b"abc"[..];
        let error = read_literal(&mut reader, usize::MAX)
            .await
            .expect_err("truncated literal");
        match error {
            ImapError::Io(error) => assert_eq!(error.kind(), std::io::ErrorKind::UnexpectedEof),
            other => panic!("unexpected error: {other}"),
        }
    }
}
