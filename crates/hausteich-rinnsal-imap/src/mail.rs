//! Converts one RFC 5322 message into the item Hausteich receives.

use hausteich_client::ItemPayload;
use mail_parser::{AddressList, DateTime, Mailbox, Message, MessageParser, PartKind, TextList};
use serde_json::{json, Map, Value};
use sha2::{Digest, Sha256};

/// Error while decoding a mail message.
#[derive(Debug, thiserror::Error)]
pub enum MailError {
    #[error("could not parse RFC 822 message")]
    Parse,
}

/// One IMAP message decoded into an intake item.
#[derive(Debug, Clone)]
pub struct ParsedMessage {
    pub folder: String,
    pub flags: Vec<String>,
    pub item_id: String,
    pub payload: ItemPayload,
}

/// Decodes an RFC 822 message read from `folder` with its IMAP `flags`.
pub fn parse_message(
    raw: &[u8],
    folder: &str,
    flags: &[String],
) -> Result<ParsedMessage, MailError> {
    let message = MessageParser::default()
        .parse(raw)
        .ok_or(MailError::Parse)?;

    let message_id = message_id(&message);
    let item_id = item_id_of_parsed(&message, raw);
    let version = version(folder);
    let (format, text) = select_body(&message);
    let title = message
        .subject()
        .map(str::trim)
        .filter(|subject| !subject.is_empty())
        .map(str::to_string);
    let author = message
        .from()
        .as_ref()
        .and_then(format_addresses)
        .filter(|author| !author.is_empty());
    let date = message
        .date()
        .filter(|date| date.is_valid())
        .as_ref()
        .map(format_date_utc);

    let mut recipients = Vec::new();
    for address in [message.to(), message.cc(), message.bcc()] {
        for recipient in addresses(address) {
            if !recipients.contains(&recipient) {
                recipients.push(recipient);
            }
        }
    }

    let thread = first_reference(message.references())
        .or_else(|| first_reference(message.in_reply_to()))
        .or_else(|| message_id.clone())
        .unwrap_or_else(|| item_id.clone());

    let mut attachments = Vec::new();
    for (index, part) in message.attachments().enumerate() {
        let name = part
            .attachment_name()
            .map(str::trim)
            .filter(|name| !name.is_empty())
            .map(str::to_string)
            .or_else(|| {
                part.content_id()
                    .map(|id| {
                        id.trim()
                            .trim_matches('<')
                            .trim_matches('>')
                            .trim()
                            .to_string()
                    })
                    .filter(|id| !id.is_empty())
            })
            .unwrap_or_else(|| format!("attachment-{}", index + 1));
        let media_type = part
            .content_type()
            .map(|content_type| match content_type.subtype() {
                Some(subtype) if !subtype.is_empty() => {
                    format!("{}/{}", content_type.ctype(), subtype).to_ascii_lowercase()
                }
                _ => "application/octet-stream".to_string(),
            })
            .unwrap_or_else(|| "application/octet-stream".to_string());
        attachments.push(json!({
            "name": name,
            "media_type": media_type,
            "size": part.decoded_len(),
        }));
    }

    let mut fields = Map::new();
    fields.insert("recipients".to_string(), json!(recipients));
    fields.insert("thread".to_string(), json!(thread));
    fields.insert("attachments".to_string(), Value::Array(attachments));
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
            locator: message_id,
            fields,
        },
    })
}

fn select_body(message: &Message<'_>) -> (&'static str, String) {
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

fn message_id(message: &Message<'_>) -> Option<String> {
    message.message_id().and_then(normalize_message_id)
}

/// Derives the stable external id for one raw message, or `None` when the raw
/// bytes do not parse as a mail. Used to verify that a fetched body really is
/// the requested item.
pub fn item_id_of(raw: &[u8]) -> Option<String> {
    let message = MessageParser::default().parse(raw)?;
    Some(item_id_of_parsed(&message, raw))
}

/// Derives the stable external id from a header-only fetch, or `None` when the
/// headers carry no `Message-ID`. A message without a `Message-ID` falls back to
/// the full-body hash, which a header-only fetch cannot compute, so the caller
/// must fetch the body in that case.
pub fn item_id_of_headers(headers: &[u8]) -> Option<String> {
    let message = MessageParser::default().parse(headers)?;
    message_id(&message).map(|id| format!("msg-{}", sha256_hex(id.as_bytes())))
}

fn item_id_of_parsed(message: &Message<'_>, raw: &[u8]) -> String {
    match message_id(message) {
        Some(id) => format!("msg-{}", sha256_hex(id.as_bytes())),
        None => format!("raw-{}", sha256_hex(raw)),
    }
}

fn normalize_message_id(raw: &str) -> Option<String> {
    let normalized = raw
        .trim()
        .trim_start_matches('<')
        .trim_end_matches('>')
        .trim();
    (!normalized.is_empty()).then(|| normalized.to_string())
}

fn first_reference(ids: Option<TextList<'_>>) -> Option<String> {
    ids.and_then(|list| list.iter().find_map(normalize_message_id))
}

fn addresses(list: Option<AddressList<'_>>) -> Vec<String> {
    let Some(list) = list else {
        return Vec::new();
    };
    list.mailboxes()
        .filter_map(|mailbox| {
            mailbox
                .address()
                .map(str::trim)
                .filter(|address| !address.is_empty())
                .map(str::to_string)
        })
        .collect()
}

fn format_addresses(list: &AddressList<'_>) -> Option<String> {
    let parts: Vec<String> = list
        .mailboxes()
        .filter_map(|mailbox| format_mailbox(&mailbox))
        .collect();
    (!parts.is_empty()).then(|| parts.join(", "))
}

fn format_mailbox(mailbox: &Mailbox<'_>) -> Option<String> {
    let name = mailbox
        .name()
        .map(str::trim)
        .filter(|name| !name.is_empty());
    let address = mailbox
        .address()
        .map(str::trim)
        .filter(|address| !address.is_empty());
    match (name, address) {
        (Some(name), Some(address)) => Some(format!("{name} <{address}>")),
        (None, Some(address)) => Some(address.to_string()),
        (Some(name), None) => Some(name.to_string()),
        (None, None) => None,
    }
}

fn format_date_utc(date: &DateTime) -> String {
    DateTime::from_timestamp(date.to_timestamp()).to_rfc3339()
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
