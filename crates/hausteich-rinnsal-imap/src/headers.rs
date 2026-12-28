//! Reading message headers into the values an item carries.
//!
//! The same rules apply to a mailbox message and to a message forwarded as an
//! attachment, so both paths read headers through these helpers.

use mail_parser::{AddressList, DateTime, Mailbox, MessageRef, TextList};

/// The subject as a title, or `None` when it is missing or blank.
pub fn subject(message: &MessageRef<'_>) -> Option<String> {
    message
        .subject()
        .map(str::trim)
        .filter(|subject| !subject.is_empty())
        .map(str::to_string)
}

/// The `From` header as `Name <address>`, or a bare address.
pub fn author(message: &MessageRef<'_>) -> Option<String> {
    message
        .from()
        .as_ref()
        .and_then(format_addresses)
        .filter(|author| !author.is_empty())
}

/// The `Date` header as RFC 3339 UTC, or `None` when absent or invalid.
pub fn date_utc(message: &MessageRef<'_>) -> Option<String> {
    message
        .date()
        .filter(|date| date.is_valid())
        .as_ref()
        .map(format_date_utc)
}

/// The distinct envelope recipients of `To`, `Cc` and `Bcc`.
pub fn recipients(message: &MessageRef<'_>) -> Vec<String> {
    let mut recipients = Vec::new();
    for address in [message.to(), message.cc(), message.bcc()] {
        for recipient in addresses(address) {
            if !recipients.contains(&recipient) {
                recipients.push(recipient);
            }
        }
    }
    recipients
}

/// The thread of a message: its first reference, else its own message id, else
/// `fallback`.
pub fn thread(message: &MessageRef<'_>, fallback: &str) -> String {
    first_reference(message.references())
        .or_else(|| first_reference(message.in_reply_to()))
        .or_else(|| message.message_id().and_then(normalize_message_id))
        .unwrap_or_else(|| fallback.to_string())
}

/// The `Message-ID` without its angle brackets.
pub fn message_id(message: &MessageRef<'_>) -> Option<String> {
    message.message_id().and_then(normalize_message_id)
}

pub fn normalize_message_id(raw: &str) -> Option<String> {
    let normalized = raw
        .trim()
        .trim_start_matches('<')
        .trim_end_matches('>')
        .trim();
    (!normalized.is_empty()).then(|| normalized.to_string())
}

pub fn first_reference(ids: Option<TextList<'_>>) -> Option<String> {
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
