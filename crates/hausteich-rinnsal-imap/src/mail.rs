//! Converts one RFC 5322 message into the items Hausteich receives.

use hausteich_client::ItemPayload;
use mail_parser::{MessageParser, MessageRef, PartKind};
use serde_json::{json, Map, Value};
use sha2::{Digest, Sha256};

use crate::attachment::{self, AttachmentLimits, FileContext, PlannedItem};
use crate::headers;

/// Error while decoding a mail message.
#[derive(Debug, thiserror::Error)]
pub enum MailError {
    #[error("could not parse RFC 822 message")]
    Parse,
}

/// One IMAP message decoded into an intake item and its attachment tree.
#[derive(Debug, Clone)]
pub struct ParsedMessage {
    pub folder: String,
    pub flags: Vec<String>,
    pub item_id: String,
    pub payload: ItemPayload,
    /// The attachment items under the message, a parent before its children.
    pub attachments: Vec<PlannedItem>,
}

/// Decodes an RFC 822 message read from `folder` with its IMAP `flags`.
pub fn parse_message(
    raw: &[u8],
    folder: &str,
    flags: &[String],
) -> Result<ParsedMessage, MailError> {
    parse_message_with_limits(raw, folder, flags, &AttachmentLimits::default())
}

/// `parse_message` with explicit attachment bounds.
pub(crate) fn parse_message_with_limits(
    raw: &[u8],
    folder: &str,
    flags: &[String],
    limits: &AttachmentLimits,
) -> Result<ParsedMessage, MailError> {
    let message = MessageParser::default()
        .parse(raw)
        .ok_or(MailError::Parse)?;
    let root = message.root();

    let item_id = item_id_of_parsed(&root, raw);
    let version = version(folder);
    let (format, text) = select_body(&root);
    let title = headers::subject(&root);
    let author = headers::author(&root);
    let date = headers::date_utc(&root);
    let recipients = headers::recipients(&root);
    let thread = headers::thread(&root, &item_id);

    let context = FileContext {
        author: author.clone(),
        date: date.clone(),
        container: Some(folder.to_string()),
        tags: Vec::new(),
        privacy: None,
    };
    let planned = attachment::plan(root, &item_id, &item_id, &context, limits);

    let mut fields = Map::new();
    fields.insert("recipients".to_string(), json!(recipients));
    fields.insert("thread".to_string(), json!(thread));
    fields.insert("attachments".to_string(), Value::Array(planned.entries));
    fields.insert("flags".to_string(), json!(flags));

    Ok(ParsedMessage {
        folder: folder.to_string(),
        flags: flags.to_vec(),
        item_id,
        payload: ItemPayload {
            version,
            format: format.to_string(),
            text,
            title,
            author,
            date,
            container: Some(folder.to_string()),
            tags: Vec::new(),
            privacy: None,
            role: None,
            parent: None,
            locator: headers::message_id(&root),
            fields,
        },
        attachments: planned.items,
    })
}

/// The body of a message or forward: HTML when a real HTML part is present,
/// otherwise the plain-text part, otherwise empty text.
pub(crate) fn select_body(message: &MessageRef<'_>) -> (&'static str, String) {
    // RFC 8621 puts a plain-text part into `html_body` when the message has
    // no HTML version, and `html_bodies` turns that text into HTML. Only a
    // real `text/html` part is stored as text/html.
    if let Some(html) = message
        .html_body()
        .find(|part| matches!(part.kind(), PartKind::Html))
        .and_then(|part| part.text())
    {
        return ("text/html", html.into_owned());
    }
    if let Some(text) = message
        .text_body()
        .find(|part| matches!(part.kind(), PartKind::Text))
        .and_then(|part| part.text())
    {
        return ("text/plain", text.into_owned());
    }
    ("text/plain", String::new())
}

/// Derives the stable external id for one raw message, or `None` when the raw
/// bytes do not parse as a mail. Used to verify that a fetched body really is
/// the requested item.
pub fn item_id_of(raw: &[u8]) -> Option<String> {
    let message = MessageParser::default().parse(raw)?;
    Some(item_id_of_parsed(&message.root(), raw))
}

/// Derives the stable external id from a header-only fetch, or `None` when the
/// headers carry no `Message-ID`. A message without a `Message-ID` falls back to
/// the full-body hash, which a header-only fetch cannot compute, so the caller
/// must fetch the body in that case.
pub fn item_id_of_headers(headers: &[u8]) -> Option<String> {
    let message = MessageParser::default().parse(headers)?;
    headers::message_id(&message.root()).map(|id| format!("msg-{}", sha256_hex(id.as_bytes())))
}

fn item_id_of_parsed(message: &MessageRef<'_>, raw: &[u8]) -> String {
    match headers::message_id(message) {
        Some(id) => format!("msg-{}", sha256_hex(id.as_bytes())),
        None => format!("raw-{}", sha256_hex(raw)),
    }
}

/// The opaque version of an item, a function of its folder only. IMAP flags are
/// an item field (`fields.flags`), not part of the version, so marking a message
/// read neither replaces it nor rebuilds its chunks. The reconcile recomputes
/// this from the folder alone and patches only the flags that differ.
///
/// The `v2` domain and prefix differ from the earlier folder+flags scheme, so a
/// message stored under it is delivered once more and moves its flags into
/// `fields.flags`.
pub fn version(folder: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update(b"mail-item-version-v2\0");
    hasher.update(folder.as_bytes());
    format!("v2-{}", hex(&hasher.finalize()))
}

fn sha256_hex(input: &[u8]) -> String {
    hex(&Sha256::digest(input))
}

fn hex(bytes: &[u8]) -> String {
    let mut output = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        use std::fmt::Write as _;
        let _ = write!(&mut output, "{byte:02x}");
    }
    output
}
