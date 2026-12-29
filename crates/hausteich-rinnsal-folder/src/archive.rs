//! One folder archive file opened one level (REQ-108, REQ-109, REQ-123).
//!
//! A file whose name carries an archive suffix is an item even above
//! `max_file_bytes`. It is opened with the shared opener
//! ([`hausteich_rinnsal::archive`]) and the configured `max_file_bytes` as the
//! member limit, so a member above that limit is listed and its bytes are not
//! read (REQ-125). The text is the member paths, one per line, in archive
//! order, and `fields.attachments` carries the same members in the shape the
//! mail Rinnsal uses.
//!
//! A member is classified as a loose file, never by the mail 15-word rule. It
//! is delivered under the archive when its type is one a loose file of that
//! name would deliver as, its bytes were read, and it holds at least one
//! character. An archive, an image, a member over the limit and every other
//! type stay in the listing (REQ-123).

use serde_json::{json, Map, Value};

use hausteich_rinnsal::archive::{self as opener, ArchiveKind, ArchiveLimits};

use crate::classify::{classify, is_mail_file, FileKind};

/// The opener's bounds for one folder archive: the file member count and the
/// total byte sum stay the shared ones, and the member limit is this Rinnsal's
/// configured `max_file_bytes` (REQ-123, REQ-125).
pub fn limits(max_member_bytes: u64) -> ArchiveLimits {
    ArchiveLimits {
        max_member_bytes,
        ..ArchiveLimits::default()
    }
}

/// The archive kind a file name names, or `None` when it names no archive.
pub fn kind_of_name(name: &str) -> Option<ArchiveKind> {
    opener::kind_of_name(name)
}

/// One member of a folder archive: listed, and delivered when its type and
/// bytes qualify.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OpenedMember {
    /// The member path, `\` stored as `/` and no leading `/`.
    pub name: String,
    /// The bytes the opener read, present only when the member's type qualifies
    /// and it is not an archive, a mail file or an image.
    pub deliverable: Option<Vec<u8>>,
    /// The text format a text member is delivered as.
    pub format: Option<&'static str>,
}

impl OpenedMember {
    /// Whether this member becomes an item under the archive.
    pub fn is_delivered(&self) -> bool {
        self.deliverable.is_some()
    }
}

/// Opens one archive file's bytes and lists its members in archive order.
///
/// An archive that cannot be read, including an encrypted one, yields an empty
/// listing so the file itself is still delivered and fetchable (REQ-110,
/// REQ-123). A member is read only for a type that a loose file of that name
/// delivers as; a text member with no characters after decoding is left out of
/// delivery, and a member with no decoded character while its bytes were read
/// stays listed only.
pub fn open(kind: ArchiveKind, bytes: &[u8], max_file_bytes: u64) -> Vec<OpenedMember> {
    let members = opener::open(kind, bytes, &limits(max_file_bytes));
    members
        .into_iter()
        .map(|member| {
            let deliverable = match member.bytes {
                Some(member_bytes) => deliverable_of(&member.name, member_bytes),
                None => None,
            };
            let format = deliverable.as_ref().and_then(|(format, _)| *format);
            OpenedMember {
                deliverable: deliverable.map(|(_, bytes)| bytes),
                format,
                name: member.name,
            }
        })
        .collect()
}

/// The text format and bytes of one member, when a loose folder file of that
/// name would be delivered and its text has at least one character.
///
/// A mail file and an archive file are never opened (REQ-109), an image is
/// never delivered (REQ-46), and a document is left for a conversion process
/// this Rinnsal does not run on members (REQ-123): all of them stay listed.
fn deliverable_of(name: &str, bytes: Vec<u8>) -> Option<(Option<&'static str>, Vec<u8>)> {
    if kind_of_name(name).is_some() || is_mail_file(name) {
        return None;
    }
    let format = match classify(name, &bytes) {
        FileKind::Text(format) => format,
        FileKind::Document(_) => return None,
        FileKind::Image | FileKind::Other => return None,
    };
    if String::from_utf8_lossy(&bytes).is_empty() {
        return None;
    }
    Some((Some(format), bytes))
}

/// The `fields` of an archive item: `size`, `modified` and the member list
/// (REQ-43, REQ-123).
pub fn archive_fields(
    size: u64,
    modified: i64,
    members: &[OpenedMember],
    archive_id: &str,
) -> Map<String, Value> {
    let mut fields = Map::new();
    fields.insert("size".to_string(), json!(size));
    fields.insert("modified".to_string(), json!(modified));
    fields.insert(
        "attachments".to_string(),
        Value::Array(entries(members, archive_id)),
    );
    fields
}

/// The `fields.attachments` entries for one archive's members, in archive
/// order, in the shape the mail Rinnsal uses: `name`, `media_type`, `size` and
/// the id the member's item has.
pub fn entries(members: &[OpenedMember], archive_id: &str) -> Vec<Value> {
    members
        .iter()
        .map(|member| {
            json!({
                "name": member.name,
                "media_type": media_type_of(&member.name),
                "size": member.deliverable.as_ref().map_or(0, Vec::len),
                "id": member_id(archive_id, &member.name),
            })
        })
        .collect()
}

/// The media type a member is listed under: the text format a text member is
/// delivered as, a document's own type, and a member that is no item as it is.
fn media_type_of(name: &str) -> &'static str {
    match classify(name, &[b'a']) {
        FileKind::Text(format) => format,
        FileKind::Document(media_type) => media_type,
        FileKind::Image | FileKind::Other => "application/octet-stream",
    }
}

/// The text of an archive item: the member paths, one per line, in archive
/// order (REQ-108, REQ-123).
pub fn listing_text(members: &[OpenedMember]) -> String {
    let mut text = String::new();
    for member in members {
        text.push_str(&member.name);
        text.push('\n');
    }
    text
}

/// The id of a delivered member: the archive path, `/` and the member path
/// (REQ-123).
pub fn member_id(archive_id: &str, member: &str) -> String {
    format!("{archive_id}/{member}")
}
