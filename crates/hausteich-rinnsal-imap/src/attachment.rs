//! Planning the attachment tree of one message.
//!
//! Every part `mail-parser` lists as an attachment is one entry of the parent's
//! `fields.attachments`, in MIME order, with the id the part's item has. A part
//! the Rinnsal delivers becomes a child item: text as itself, a forwarded
//! message or an archive file as an item of its own with its own children, and
//! a PDF, an office file or a picture only once a conversion process answers.
//! Every other part stays listed and becomes no item (4.1). [`pond_item`] is
//! the item the sync puts, and the only place the role `attachment` is set.

use std::collections::HashSet;
use std::sync::Arc;

use hausteich_client::ItemPayload;
use mail_parser::{MessageParser, MessagePart, MessageRef};
use serde_json::{json, Map, Value};

use hausteich_rinnsal::archive::{self, ArchiveKind, ArchiveLimits};
use hausteich_rinnsal::conversion::{ConversionKind, ConversionRequest, ConvertedPart, Converter};
use hausteich_rinnsal::hash::sha256_hex;
use hausteich_rinnsal::pagecount;

use crate::headers;

/// A part above this size stays in the list and is not opened or delivered.
pub const MAX_PART_BYTES: usize = 50 * 1024 * 1024;

/// Bounds on planning one message's attachment tree.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AttachmentLimits {
    pub max_part_bytes: usize,
    pub archive: ArchiveLimits,
}

impl Default for AttachmentLimits {
    fn default() -> Self {
        Self {
            max_part_bytes: MAX_PART_BYTES,
            archive: ArchiveLimits::default(),
        }
    }
}

/// The message context an attachment item copies its metadata from.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct FileContext {
    pub author: Option<String>,
    pub date: Option<String>,
    pub container: Option<String>,
    pub tags: Vec<String>,
    pub privacy: Option<String>,
}

/// What one planned attachment item carries as text.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PlannedContent {
    /// Text the Rinnsal has already read.
    Text { format: &'static str, text: String },
    /// A part only a conversion process can deliver.
    Convert(ConversionKind),
}

/// One attachment item the sync delivers after its parent.
#[derive(Debug, Clone)]
pub struct PlannedItem {
    pub id: String,
    /// The SHA-256 of the item's decoded bytes.
    pub version: String,
    pub parent: String,
    /// The mailbox message the tree hangs from, enough to find the part again.
    pub locator: String,
    /// Disambiguated part names from the mailbox message down to this item.
    pub path: Vec<String>,
    pub title: String,
    pub author: Option<String>,
    pub date: Option<String>,
    pub container: Option<String>,
    pub tags: Vec<String>,
    pub privacy: Option<String>,
    /// Custom fields: `recipients`, `thread` and `attachments` on a forwarded
    /// message, `attachments` on an archive file, empty on a file item.
    pub fields: Map<String, Value>,
    pub content: PlannedContent,
    /// The bytes the item's original is served as.
    pub original: Arc<Vec<u8>>,
    pub original_media_type: String,
}

/// The attachment list of one parent and the items it plans, parents first.
#[derive(Debug, Clone, Default)]
pub struct PlannedAttachments {
    /// The parent's `fields.attachments`, in MIME order.
    pub entries: Vec<Value>,
    /// Every planned item, a parent before its own children.
    pub items: Vec<PlannedItem>,
}

/// The external id of an attachment item: its parent's id, `~`, then the
/// lowercase hex SHA-256 of its disambiguated name.
pub fn attachment_id(parent_id: &str, name: &str) -> String {
    format!("{parent_id}~{}", sha256_hex(name.as_bytes()))
}

/// The pond item for one planned attachment item.
///
/// Text is always a payload. A part that needs a conversion process is a
/// payload only when that process returns text; `None` leaves the part listed.
/// The role `attachment` is set here.
pub async fn pond_item(item: &PlannedItem, converter: &dyn Converter) -> Option<ItemPayload> {
    let (format, text) = match &item.content {
        PlannedContent::Text { format, text } => (format.to_string(), text.clone()),
        PlannedContent::Convert(kind) => {
            let request = ConversionRequest {
                kind: *kind,
                name: &item.title,
                media_type: &item.original_media_type,
                bytes: &item.original,
                budget_seconds: pagecount::budget_seconds(
                    &item.original_media_type,
                    &item.original,
                ),
            };
            let ConvertedPart { format, text } = converter.convert(request).await?;
            (format, text)
        }
    };
    Some(ItemPayload {
        version: item.version.clone(),
        format,
        text,
        title: Some(item.title.clone()),
        author: item.author.clone(),
        date: item.date.clone(),
        container: item.container.clone(),
        tags: item.tags.clone(),
        privacy: item.privacy.clone(),
        role: Some("attachment".to_string()),
        parent: Some(item.parent.clone()),
        locator: Some(item.locator.clone()),
        // An attachment item's version is the SHA-256 of its decoded bytes, and
        // that is its content hash too (REQ-120, REQ-104).
        content_hash: Some(item.version.clone()),
        fields: item.fields.clone(),
    })
}

/// Plans every attachment of one message under `parent_id`.
///
/// `root_id` is the mailbox message the tree hangs from, stored as each item's
/// locator. `context` is the metadata the items copy.
pub fn plan(
    message: MessageRef<'_>,
    parent_id: &str,
    root_id: &str,
    context: &FileContext,
    limits: &AttachmentLimits,
) -> PlannedAttachments {
    plan_prefixed(message, parent_id, root_id, context, limits, &[])
}

fn plan_prefixed(
    message: MessageRef<'_>,
    parent_id: &str,
    root_id: &str,
    context: &FileContext,
    limits: &AttachmentLimits,
    prefix: &[String],
) -> PlannedAttachments {
    let mut names = NameSet::default();
    let mut planned = PlannedAttachments::default();
    for (index, part) in message.attachments().enumerate() {
        let name = names.disambiguate(part_name(&part, index));
        let media_type = part_media_type(&part);
        let size = part.decoded_len();
        let id = attachment_id(parent_id, &name);
        let mut path = prefix.to_vec();
        path.push(name.clone());
        planned.entries.push(json!({
            "name": name,
            "media_type": media_type,
            "size": size,
            "id": id,
        }));
        planned.items.extend(plan_part(
            &part,
            &PartPlan {
                carrier_id: parent_id,
                name: &name,
                media_type: &media_type,
                size,
                id: &id,
                root_id,
                context,
                limits,
                path: &path,
            },
        ));
    }
    planned
}

/// What planning one part needs besides the part itself.
struct PartPlan<'a> {
    /// The id of the item that lists this part.
    carrier_id: &'a str,
    name: &'a str,
    media_type: &'a str,
    size: usize,
    id: &'a str,
    root_id: &'a str,
    context: &'a FileContext,
    limits: &'a AttachmentLimits,
    /// Part names from the mailbox message down to this part.
    path: &'a [String],
}

fn plan_part(part: &MessagePart<'_>, part_plan: &PartPlan<'_>) -> Vec<PlannedItem> {
    if part_plan.size > part_plan.limits.max_part_bytes {
        return Vec::new();
    }
    if matches!(part_plan.media_type, "message/rfc822" | "message/global") {
        let Some(nested) = part.nested() else {
            // A wrapper the parser did not open is one list entry and is not
            // walked; the parts inside it are not items.
            return Vec::new();
        };
        return plan_forward(nested, decoded_bytes(part), part_plan);
    }
    if let Some(kind) = archive::kind_of_name(part_plan.name) {
        return plan_archive(decoded_bytes(part), kind, part_plan);
    }
    if let Some(format) = text_format(part_plan.media_type) {
        let text = part_text(part);
        if text.is_empty() {
            return Vec::new();
        }
        return vec![file_item(
            part_plan,
            PlannedContent::Text { format, text },
            part_plan.media_type.to_string(),
            decoded_bytes(part),
        )];
    }
    if let Some(conversion) = conversion_of_media_type(part_plan.media_type) {
        return vec![file_item(
            part_plan,
            PlannedContent::Convert(conversion),
            part_plan.media_type.to_string(),
            decoded_bytes(part),
        )];
    }
    Vec::new()
}

fn decoded_bytes(part: &MessagePart<'_>) -> Arc<Vec<u8>> {
    Arc::new(part.decoded().into_owned())
}

/// One file attachment item, with no custom fields.
fn file_item(
    part_plan: &PartPlan<'_>,
    content: PlannedContent,
    original_media_type: String,
    original: Arc<Vec<u8>>,
) -> PlannedItem {
    PlannedItem {
        id: part_plan.id.to_string(),
        version: sha256_hex(&original),
        parent: part_plan.carrier_id.to_string(),
        locator: part_plan.root_id.to_string(),
        path: part_plan.path.to_vec(),
        title: part_plan.name.to_string(),
        author: part_plan.context.author.clone(),
        date: part_plan.context.date.clone(),
        container: part_plan.context.container.clone(),
        tags: part_plan.context.tags.clone(),
        privacy: part_plan.context.privacy.clone(),
        fields: Map::new(),
        content,
        original,
        original_media_type,
    }
}

fn plan_forward(
    nested: MessageRef<'_>,
    bytes: Arc<Vec<u8>>,
    part_plan: &PartPlan<'_>,
) -> Vec<PlannedItem> {
    let (format, text) = crate::mail::select_body(&nested);
    let title = headers::subject(&nested).unwrap_or_else(|| part_plan.name.to_string());
    let author = headers::author(&nested);
    let date = headers::date_utc(&nested);
    let recipients = headers::recipients(&nested);
    let thread = headers::thread(&nested, part_plan.id);
    let nested_context = FileContext {
        author: author.clone().or_else(|| part_plan.context.author.clone()),
        date: date.clone().or_else(|| part_plan.context.date.clone()),
        container: part_plan.context.container.clone(),
        tags: part_plan.context.tags.clone(),
        privacy: part_plan.context.privacy.clone(),
    };
    let nested_plan = plan_prefixed(
        nested,
        part_plan.id,
        part_plan.root_id,
        &nested_context,
        part_plan.limits,
        part_plan.path,
    );

    let mut fields = Map::new();
    fields.insert("recipients".to_string(), json!(recipients));
    fields.insert("thread".to_string(), json!(thread));
    fields.insert("attachments".to_string(), Value::Array(nested_plan.entries));

    let mut items = vec![PlannedItem {
        id: part_plan.id.to_string(),
        version: sha256_hex(&bytes),
        parent: part_plan.carrier_id.to_string(),
        locator: part_plan.root_id.to_string(),
        path: part_plan.path.to_vec(),
        title,
        author,
        date,
        container: part_plan.context.container.clone(),
        tags: part_plan.context.tags.clone(),
        privacy: part_plan.context.privacy.clone(),
        fields,
        content: PlannedContent::Text { format, text },
        original_media_type: part_plan.media_type.to_string(),
        original: bytes,
    }];
    items.extend(nested_plan.items);
    items
}

/// Plans one archive file and its file members, one level deep.
fn plan_archive(
    bytes: Arc<Vec<u8>>,
    kind: ArchiveKind,
    part_plan: &PartPlan<'_>,
) -> Vec<PlannedItem> {
    let members = archive::open(kind, &bytes, &part_plan.limits.archive);

    let mut names = NameSet::default();
    let mut entries = Vec::with_capacity(members.len());
    let mut lines = Vec::with_capacity(members.len());
    let mut children = Vec::new();
    for member in &members {
        let name = names.disambiguate(member.name.clone());
        let member_kind = MemberKind::of(&member.name, member.bytes.as_deref());
        let member_id = attachment_id(part_plan.id, &name);
        entries.push(json!({
            "name": name,
            "media_type": member_kind.media_type,
            "size": member.size,
            "id": member_id,
        }));
        lines.push(name.clone());
        let Some(member_bytes) = member.bytes.clone() else {
            continue;
        };
        let member_bytes = Arc::new(member_bytes);
        let mut member_path = part_plan.path.to_vec();
        member_path.push(name.clone());
        let member_plan = PartPlan {
            carrier_id: part_plan.id,
            name: &name,
            media_type: member_kind.media_type,
            size: member_bytes.len(),
            id: &member_id,
            root_id: part_plan.root_id,
            context: part_plan.context,
            limits: part_plan.limits,
            path: &member_path,
        };
        if let Some(format) = member_kind.text_format {
            let text = String::from_utf8_lossy(&member_bytes).into_owned();
            if text.is_empty() {
                continue;
            }
            children.push(file_item(
                &member_plan,
                PlannedContent::Text { format, text },
                member_kind.media_type.to_string(),
                member_bytes,
            ));
        } else if let Some(conversion) = member_kind.conversion {
            children.push(file_item(
                &member_plan,
                PlannedContent::Convert(conversion),
                member_kind.media_type.to_string(),
                member_bytes,
            ));
        }
    }

    let mut fields = Map::new();
    fields.insert("attachments".to_string(), Value::Array(entries));

    let mut text = String::new();
    for line in lines {
        text.push_str(&line);
        text.push('\n');
    }

    let mut items = vec![PlannedItem {
        id: part_plan.id.to_string(),
        version: sha256_hex(&bytes),
        parent: part_plan.carrier_id.to_string(),
        locator: part_plan.root_id.to_string(),
        path: part_plan.path.to_vec(),
        title: part_plan.name.to_string(),
        author: part_plan.context.author.clone(),
        date: part_plan.context.date.clone(),
        container: part_plan.context.container.clone(),
        tags: part_plan.context.tags.clone(),
        privacy: part_plan.context.privacy.clone(),
        fields,
        content: PlannedContent::Text {
            format: "text/plain",
            text,
        },
        original_media_type: part_plan.media_type.to_string(),
        original: bytes,
    }];
    items.extend(children);
    items
}

/// The name of one part: its filename, else its Content-Id, else
/// `attachment-N`. Duplicate sibling names are disambiguated by [`NameSet`].
fn part_name(part: &MessagePart<'_>, index: usize) -> String {
    part.attachment_name()
        .map(str::trim)
        .filter(|name| !name.is_empty())
        .map(str::to_string)
        .or_else(|| {
            part.content_id()
                .map(|id| {
                    id.trim()
                        .trim_start_matches('<')
                        .trim_end_matches('>')
                        .trim()
                        .to_string()
                })
                .filter(|id| !id.is_empty())
        })
        .unwrap_or_else(|| format!("attachment-{}", index + 1))
}

fn part_media_type(part: &MessagePart<'_>) -> String {
    part.content_type()
        .map(|content_type| match content_type.subtype() {
            Some(subtype) if !subtype.is_empty() => {
                format!("{}/{}", content_type.ctype(), subtype).to_ascii_lowercase()
            }
            _ => "application/octet-stream".to_string(),
        })
        .unwrap_or_else(|| "application/octet-stream".to_string())
}

fn part_text(part: &MessagePart<'_>) -> String {
    match part.text() {
        Some(text) => text.into_owned(),
        None => String::from_utf8_lossy(&part.decoded()).into_owned(),
    }
}

/// The format a text part is delivered as, or `None` when it is not text.
fn text_format(media_type: &str) -> Option<&'static str> {
    match media_type {
        "text/markdown" => Some("text/markdown"),
        "text/html" => Some("text/html"),
        "text/plain" => Some("text/plain"),
        other if other.starts_with("text/") => Some("text/plain"),
        _ => None,
    }
}

fn conversion_of_media_type(media_type: &str) -> Option<ConversionKind> {
    if is_document_type(media_type) {
        return Some(ConversionKind::Document);
    }
    match pagecount::recognize(media_type) {
        Some(ConversionKind::Picture) => Some(ConversionKind::Picture),
        Some(ConversionKind::Document) | None => None,
    }
}

/// Whether the plan sends this media type to the Docling conversion process.
pub(crate) fn is_document_type(media_type: &str) -> bool {
    pagecount::recognize(media_type) == Some(ConversionKind::Document)
}

/// How one archive member is typed by its filename extension.
struct MemberKind {
    media_type: &'static str,
    text_format: Option<&'static str>,
    conversion: Option<ConversionKind>,
}

impl MemberKind {
    fn listed(media_type: &'static str) -> Self {
        Self {
            media_type,
            text_format: None,
            conversion: None,
        }
    }

    fn text(media_type: &'static str, format: &'static str) -> Self {
        Self {
            media_type,
            text_format: Some(format),
            conversion: None,
        }
    }

    fn convert(media_type: &'static str, conversion: ConversionKind) -> Self {
        Self {
            media_type,
            text_format: None,
            conversion: Some(conversion),
        }
    }

    /// Types one member from its path and, for a name without an extension,
    /// from its bytes. A known extension maps to a media type, and the shared
    /// document or picture decision then says whether a conversion process
    /// has to read it.
    fn of(name: &str, bytes: Option<&[u8]>) -> Self {
        if let Some(kind) = archive::kind_of_name(name) {
            return Self::listed(archive_media_type(kind));
        }
        let Some(extension) = extension_of(name) else {
            return match bytes {
                Some(bytes) if !bytes.contains(&0) => Self::text("text/plain", "text/plain"),
                _ => Self::listed("application/octet-stream"),
            };
        };
        let media_type = match extension.as_str() {
            "txt" | "log" | "csv" | "json" | "xml" => {
                return Self::text("text/plain", "text/plain");
            }
            "md" => return Self::text("text/markdown", "text/markdown"),
            "html" | "htm" => return Self::text("text/html", "text/html"),
            "pdf" => "application/pdf",
            "doc" => "application/msword",
            "docx" => "application/vnd.openxmlformats-officedocument.wordprocessingml.document",
            "xls" => "application/vnd.ms-excel",
            "xlsx" => "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet",
            "ppt" => "application/vnd.ms-powerpoint",
            "pptx" => "application/vnd.openxmlformats-officedocument.presentationml.presentation",
            "odt" => "application/vnd.oasis.opendocument.text",
            "ods" => "application/vnd.oasis.opendocument.spreadsheet",
            "odp" => "application/vnd.oasis.opendocument.presentation",
            "rtf" => "application/rtf",
            "png" => "image/png",
            "jpg" | "jpeg" => "image/jpeg",
            "gif" => "image/gif",
            "tif" | "tiff" => "image/tiff",
            "webp" => "image/webp",
            "bmp" => "image/bmp",
            _ => return Self::listed("application/octet-stream"),
        };
        match conversion_of_media_type(media_type) {
            Some(kind) => Self::convert(media_type, kind),
            None => Self::listed(media_type),
        }
    }
}

fn archive_media_type(kind: ArchiveKind) -> &'static str {
    match kind {
        ArchiveKind::Zip => "application/zip",
        ArchiveKind::Tar => "application/x-tar",
        ArchiveKind::TarGzip => "application/gzip",
        ArchiveKind::TarBzip2 => "application/x-bzip2",
        ArchiveKind::TarXz => "application/x-xz",
    }
}

/// The lowercased extension of a member's name, or `None` for a name without
/// one.
fn extension_of(name: &str) -> Option<String> {
    let file = name.rsplit('/').next().unwrap_or(name);
    let (_, extension) = file.rsplit_once('.')?;
    let extension = extension.trim().to_ascii_lowercase();
    (!extension.is_empty()).then_some(extension)
}

/// Assigns the disambiguated name of each sibling: the name itself, then `-2`,
/// then `-3`, in MIME or archive order.
#[derive(Default)]
struct NameSet {
    used: HashSet<String>,
}

impl NameSet {
    fn disambiguate(&mut self, base: String) -> String {
        let mut candidate = base.clone();
        let mut counter = 1;
        while !self.used.insert(candidate.clone()) {
            counter += 1;
            candidate = format!("{base}-{counter}");
        }
        candidate
    }
}

/// The bytes of one attachment item, found by walking its recorded path.
#[derive(Debug, Clone)]
pub(crate) struct AttachmentOriginal {
    /// Recomputed from the mailbox message id and each disambiguated name.
    pub id: String,
    pub media_type: String,
    pub bytes: Arc<Vec<u8>>,
}

/// Walks `path` from the mailbox message and returns that item's original.
///
/// Only the named MIME part is decoded. A sibling's name is read so the same
/// [`NameSet`] rules as [`plan`] can pick the disambiguated name; a sibling
/// archive is not opened and a sibling forwarded message is not walked. Inside
/// an archive file only the named member's bytes are read.
pub(crate) fn original_at_path(
    raw: &[u8],
    root_id: &str,
    path: &[String],
    limits: &AttachmentLimits,
) -> Option<AttachmentOriginal> {
    let message = MessageParser::default().parse(raw)?;
    walk_message(message.root(), root_id, path, limits)
}

fn walk_message(
    message: MessageRef<'_>,
    parent_id: &str,
    path: &[String],
    limits: &AttachmentLimits,
) -> Option<AttachmentOriginal> {
    let (segment, rest) = path.split_first()?;
    let part = find_attachment(message, segment)?;
    if part.decoded_len() > limits.max_part_bytes {
        return None;
    }
    let id = attachment_id(parent_id, segment);
    let media_type = part_media_type(&part);
    if rest.is_empty() {
        if matches!(media_type.as_str(), "message/rfc822" | "message/global")
            && part.nested().is_none()
        {
            return None;
        }
        return Some(AttachmentOriginal {
            id,
            media_type,
            bytes: decoded_bytes(&part),
        });
    }
    if matches!(media_type.as_str(), "message/rfc822" | "message/global") {
        let nested = part.nested()?;
        return walk_message(nested, &id, rest, limits);
    }
    if let Some(kind) = archive::kind_of_name(segment) {
        let (member_name, deeper) = rest.split_first()?;
        if !deeper.is_empty() {
            // An archive file is opened one level deep; a member has no children.
            return None;
        }
        let archive_bytes = decoded_bytes(&part);
        return walk_archive(&archive_bytes, kind, &id, member_name, limits);
    }
    None
}

fn walk_archive(
    bytes: &[u8],
    kind: archive::ArchiveKind,
    parent_id: &str,
    member_name: &str,
    limits: &AttachmentLimits,
) -> Option<AttachmentOriginal> {
    let mut names = NameSet::default();
    let member = archive::read_named_member(kind, bytes, &limits.archive, |raw_name| {
        names.disambiguate(raw_name.to_string()) == member_name
    })?;
    let member_bytes = member.bytes?;
    let member_kind = MemberKind::of(&member.name, Some(&member_bytes));
    Some(AttachmentOriginal {
        id: attachment_id(parent_id, member_name),
        media_type: member_kind.media_type.to_string(),
        bytes: Arc::new(member_bytes),
    })
}

/// The part whose disambiguated name is `wanted`.
///
/// Sibling names are taken from headers only. Sibling bodies are not decoded.
fn find_attachment<'a>(message: MessageRef<'a>, wanted: &str) -> Option<MessagePart<'a>> {
    let mut names = NameSet::default();
    for (index, part) in message.attachments().enumerate() {
        let name = names.disambiguate(part_name(&part, index));
        if name == wanted {
            return Some(part);
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use serde_json::Map;

    use hausteich_rinnsal::archive::ArchiveLimits;
    use hausteich_rinnsal::conversion::{
        ConversionFuture, ConversionKind, ConversionRequest, ConvertedPart, Converter,
        NotConfigured,
    };

    use super::*;
    use crate::mail::parse_message_with_limits;

    /// A message with a plain body and the given parts.
    fn raw_message(parts: &[(&str, &str, &[u8])]) -> Vec<u8> {
        let boundary = "limit-boundary";
        let mut raw = String::from(
            "From: Alice <alice@example.test>\r\n\
             To: bob@example.test\r\n\
             Date: Sat, 14 Mar 2026 10:26:53 +0000\r\n\
             Subject: Limits\r\n\
             Message-ID: <limits@example.test>\r\n\
             MIME-Version: 1.0\r\n",
        );
        raw.push_str(&format!(
            "Content-Type: multipart/mixed; boundary=\"{boundary}\"\r\n\r\n"
        ));
        raw.push_str(&format!("--{boundary}\r\n"));
        raw.push_str("Content-Type: text/plain; charset=utf-8\r\n\r\nBody.\r\n");
        for (content_type, filename, data) in parts {
            raw.push_str(&format!("--{boundary}\r\n"));
            raw.push_str(&format!(
                "Content-Type: {content_type}; name=\"{filename}\"\r\n\
                 Content-Disposition: attachment; filename=\"{filename}\"\r\n\
                 Content-Transfer-Encoding: base64\r\n\r\n"
            ));
            raw.push_str(&base64(data));
            raw.push_str("\r\n");
        }
        raw.push_str(&format!("--{boundary}--\r\n"));
        raw.into_bytes()
    }

    fn base64(input: &[u8]) -> String {
        const ALPHABET: &[u8; 64] =
            b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
        let mut output = String::new();
        for chunk in input.chunks(3) {
            let b = [
                chunk[0],
                chunk.get(1).copied().unwrap_or(0),
                chunk.get(2).copied().unwrap_or(0),
            ];
            let n = ((b[0] as u32) << 16) | ((b[1] as u32) << 8) | b[2] as u32;
            output.push(ALPHABET[(n >> 18) as usize & 63] as char);
            output.push(ALPHABET[(n >> 12) as usize & 63] as char);
            output.push(if chunk.len() > 1 {
                ALPHABET[(n >> 6) as usize & 63] as char
            } else {
                '='
            });
            output.push(if chunk.len() > 2 {
                ALPHABET[n as usize & 63] as char
            } else {
                '='
            });
        }
        output
    }

    fn tar_with_file(name: &str, data: &[u8]) -> Vec<u8> {
        let mut builder = tar::Builder::new(Vec::new());
        let mut header = tar::Header::new_gnu();
        header.set_size(data.len() as u64);
        header.set_mode(0o644);
        header.set_cksum();
        builder
            .append_data(&mut header, name, data)
            .expect("tar member");
        builder.into_inner().expect("tar bytes")
    }

    fn tiny_limits(max_part_bytes: usize) -> AttachmentLimits {
        AttachmentLimits {
            max_part_bytes,
            archive: ArchiveLimits {
                max_members: 10,
                max_total_bytes: 1024,
                max_member_bytes: 1024,
            },
        }
    }

    // TC-104: a part larger than 50 MB stays in the list and is not opened or
    // delivered. Small bounds stand in for the 50 MB limit, which a fixture
    // cannot carry.
    #[test]
    fn a_part_above_the_part_limit_stays_listed() {
        let raw = raw_message(&[
            ("text/plain", "small.log", b"ok\n"),
            ("text/plain", "big.log", b"too large\n"),
        ]);
        let limits = AttachmentLimits {
            max_part_bytes: 4,
            ..tiny_limits(4)
        };
        let parsed = parse_message_with_limits(&raw, "INBOX", &[], &limits).expect("parses");

        let entries = parsed.payload.fields.get("attachments").unwrap();
        assert_eq!(entries.as_array().unwrap().len(), 2);
        assert_eq!(parsed.attachments.len(), 1);
        assert_eq!(parsed.attachments[0].title, "small.log");
    }

    #[test]
    fn the_default_part_limit_is_the_spec_number() {
        assert_eq!(AttachmentLimits::default().max_part_bytes, 50 * 1024 * 1024);
        assert_eq!(MAX_PART_BYTES, 50 * 1024 * 1024);
    }

    // TC-110: a member above the member limit stays listed and is not
    // delivered, and the archive file itself is still an item.
    #[test]
    fn a_member_above_the_member_limit_stays_listed() {
        let archive = tar_with_file("big.log", b"0123456789");
        let raw = raw_message(&[("application/x-tar", "logs.tar", &archive)]);
        let limits = AttachmentLimits {
            max_part_bytes: 64 * 1024,
            archive: ArchiveLimits {
                max_members: 10,
                max_total_bytes: 1024,
                max_member_bytes: 5,
            },
        };
        let parsed = parse_message_with_limits(&raw, "INBOX", &[], &limits).expect("parses");

        assert_eq!(parsed.attachments.len(), 1, "the archive file is an item");
        let archive_item = &parsed.attachments[0];
        assert_eq!(archive_item.title, "logs.tar");
        assert_eq!(
            archive_item.fields.get("attachments").unwrap(),
            &json!([{
                "name": "big.log",
                "media_type": "text/plain",
                "size": 10,
                "id": attachment_id(&archive_item.id, "big.log"),
            }])
        );
    }

    // TC-110: an archive file itself above the part limit stays listed and is
    // neither opened nor delivered.
    #[test]
    fn an_archive_above_the_part_limit_is_not_opened() {
        let archive = tar_with_file("member.log", b"member\n");
        let raw = raw_message(&[("application/x-tar", "logs.tar", &archive)]);
        let parsed = parse_message_with_limits(&raw, "INBOX", &[], &tiny_limits(archive.len() - 1))
            .expect("parses");

        assert_eq!(
            parsed
                .payload
                .fields
                .get("attachments")
                .unwrap()
                .as_array()
                .unwrap()
                .len(),
            1
        );
        assert!(
            parsed.attachments.is_empty(),
            "the archive stays in the list and becomes no item"
        );
    }

    /// A conversion process that refuses every part.
    struct ReturnsNone;

    impl Converter for ReturnsNone {
        fn convert<'a>(&'a self, _request: ConversionRequest<'a>) -> ConversionFuture<'a> {
            Box::pin(async { None })
        }
    }

    /// A conversion process that returns one fixed part.
    struct FixedPart(ConvertedPart);

    impl Converter for FixedPart {
        fn convert<'a>(&'a self, _request: ConversionRequest<'a>) -> ConversionFuture<'a> {
            let part = self.0.clone();
            Box::pin(async move { Some(part) })
        }
    }

    fn text_item() -> PlannedItem {
        let mut fields = Map::new();
        fields.insert("attachments".to_string(), json!([]));
        PlannedItem {
            id: "root~notes".to_string(),
            version: "version-a".to_string(),
            parent: "root-message".to_string(),
            locator: "root-message".to_string(),
            path: vec!["notes.txt".to_string()],
            title: "notes.txt".to_string(),
            author: Some("Alice <alice@example.test>".to_string()),
            date: Some("2026-03-14T10:26:53Z".to_string()),
            container: Some("INBOX".to_string()),
            tags: Vec::new(),
            privacy: None,
            fields,
            content: PlannedContent::Text {
                format: "text/plain",
                text: "planned text\n".to_string(),
            },
            original: Arc::new(b"planned text\n".to_vec()),
            original_media_type: "text/plain".to_string(),
        }
    }

    fn convert_item() -> PlannedItem {
        let mut item = text_item();
        item.id = "root~doc".to_string();
        item.title = "doc.pdf".to_string();
        item.original_media_type = "application/pdf".to_string();
        item.original = Arc::new(b"%PDF-1.4".to_vec());
        item.content = PlannedContent::Convert(ConversionKind::Document);
        item.fields = Map::new();
        item
    }

    // A text attachment item is a pond item with role, parent and the planned text.
    #[tokio::test]
    async fn pond_item_for_text_carries_the_attachment_role_parent_and_text() {
        let item = text_item();
        let payload = pond_item(&item, &NotConfigured)
            .await
            .expect("text is a payload");
        assert_eq!(payload.role.as_deref(), Some("attachment"));
        assert_eq!(payload.parent.as_deref(), Some(item.parent.as_str()));
        assert_eq!(payload.locator.as_deref(), Some(item.locator.as_str()));
        assert_eq!(payload.fields, item.fields);
        assert_eq!(payload.text, "planned text\n");
        assert_eq!(payload.format, "text/plain");
        assert_eq!(payload.version, item.version);
        assert_eq!(
            payload.content_hash.as_deref(),
            Some(item.version.as_str()),
            "an attachment item's content hash is its version"
        );
        assert_eq!(payload.title.as_deref(), Some("notes.txt"));
        assert_eq!(payload.author, item.author);
        assert_eq!(payload.date, item.date);
        assert_eq!(payload.container, item.container);
        assert_eq!(payload.tags, item.tags);
        assert_eq!(payload.privacy, item.privacy);
    }

    // A conversion that returns nothing produces no payload.
    #[tokio::test]
    async fn pond_item_is_absent_when_conversion_returns_nothing() {
        let item = convert_item();
        assert!(pond_item(&item, &NotConfigured).await.is_none());
        assert!(pond_item(&item, &ReturnsNone).await.is_none());
    }

    // A conversion that returns text produces a payload with that text and role.
    #[tokio::test]
    async fn pond_item_carries_converted_text_and_the_attachment_role() {
        let item = convert_item();
        let converter = FixedPart(ConvertedPart {
            format: "text/plain".to_string(),
            text: "words the conversion process read".to_string(),
        });
        let payload = pond_item(&item, &converter)
            .await
            .expect("converted text is a payload");
        assert_eq!(payload.text, "words the conversion process read");
        assert_eq!(payload.format, "text/plain");
        assert_eq!(payload.role.as_deref(), Some("attachment"));
        assert_eq!(payload.parent.as_deref(), Some(item.parent.as_str()));
        assert_eq!(payload.locator.as_deref(), Some(item.locator.as_str()));
        assert_eq!(payload.fields, item.fields);
        assert_eq!(payload.version, item.version);
        assert_eq!(payload.content_hash.as_deref(), Some(item.version.as_str()));
        assert_eq!(payload.title.as_deref(), Some("doc.pdf"));
    }
}
