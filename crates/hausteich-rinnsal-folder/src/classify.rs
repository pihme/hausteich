//! What one walked file is (REQ-44, REQ-46, REQ-123).
//!
//! The member types are the mail member types (REQ-110). A file with no
//! extension is text when its leading bytes hold no NUL. A PDF or office file
//! is that file's Docling document. An image is no item and is sent nowhere.
//! Every other file is no item. A mail file is recognized so an archive's
//! members can leave it listed and unopened (REQ-109).

/// How many leading bytes are read to decide whether a file with no extension
/// holds a NUL byte. One byte past the limit is read before it is a candidate.
pub const NUL_PROBE_BYTES: usize = 1024;

/// What a file is to this Rinnsal.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FileKind {
    /// A text file, delivered as this format.
    Text(&'static str),
    /// A PDF or office file, delivered as its Docling document.
    Document(&'static str),
    /// An image file: no item, and not sent to Docling or OCR.
    Image,
    /// Anything else: no item.
    Other,
}

impl FileKind {
    /// The media type this file is sent to Docling as, for a document.
    pub fn media_type(self) -> Option<&'static str> {
        match self {
            Self::Document(media_type) => Some(media_type),
            Self::Text(format) => Some(format),
            Self::Image | Self::Other => None,
        }
    }
}

/// The lowercase extension of a file name, or `None` for a name without one.
pub fn extension_of(name: &str) -> Option<String> {
    let (_, extension) = name.rsplit_once('.')?;
    let extension = extension.to_ascii_lowercase();
    (!extension.is_empty()).then_some(extension)
}

/// The text format of a member type, following REQ-110. `None` for anything
/// that is not a text member.
fn text_format(extension: &str) -> Option<&'static str> {
    match extension {
        "txt" | "log" | "csv" | "json" | "xml" => Some("text/plain"),
        "md" => Some("text/markdown"),
        "html" | "htm" => Some("text/html"),
        _ => None,
    }
}

/// The media type of a document or office file, by its extension (REQ-110).
fn document_media_type(extension: &str) -> &'static str {
    match extension {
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
        _ => "application/octet-stream",
    }
}

/// The picture suffixes of REQ-110, which decide an image file.
fn is_picture(extension: &str) -> bool {
    matches!(
        extension,
        "png" | "jpg" | "jpeg" | "gif" | "tif" | "tiff" | "webp" | "bmp"
    )
}

/// The document suffixes of REQ-110, which go to Docling.
fn is_document(extension: &str) -> bool {
    matches!(
        extension,
        "pdf" | "doc" | "docx" | "xls" | "xlsx" | "ppt" | "pptx" | "odt" | "ods" | "odp" | "rtf"
    )
}

/// The suffixes of a mail file (REQ-109): a message or an mbox inside an
/// archive file is listed and not walked.
const MAIL_SUFFIXES: [&str; 2] = ["eml", "mbox"];

/// Whether a name is a mail file's, by its case-insensitive suffix.
pub fn is_mail_file(name: &str) -> bool {
    extension_of(name).is_some_and(|extension| MAIL_SUFFIXES.contains(&extension.as_str()))
}

/// Types one file from its name and its first bytes.
pub fn classify(name: &str, leading: &[u8]) -> FileKind {
    let Some(extension) = extension_of(name) else {
        // A name with no extension is text when the leading bytes hold no NUL.
        return if leading.contains(&0) {
            FileKind::Other
        } else {
            FileKind::Text("text/plain")
        };
    };
    if let Some(format) = text_format(&extension) {
        return FileKind::Text(format);
    }
    if is_picture(&extension) {
        return FileKind::Image;
    }
    if is_document(&extension) {
        return FileKind::Document(document_media_type(&extension));
    }
    FileKind::Other
}
