//! Page counts for the Docling wait budget (4.4, REQ-114).
//!
//! [`recognize`] decides whether a media type is a document, a picture or
//! neither. The plan and [`page_count`] both use that decision, so the media
//! types sent to the Docling conversion process are exactly the ones the page
//! count handles. The wait is 30 seconds per page, at least one minute and at
//! most 20 minutes. The page count is read from the document itself: a PDF's
//! page tree `/Count`, a presentation's slides, a word-processing file's
//! stored page count, a spreadsheet's used rows, or one page for a picture.
//! Legacy PowerPoint (`.ppt`) is a document with no page reader. A count that
//! cannot be read is the ceiling.

use std::io::{Cursor, Read};

use calamine::{open_workbook_auto_from_rs, Reader};
use quick_xml::events::Event;
use quick_xml::Reader as XmlReader;

use crate::conversion::ConversionKind;

/// A media type [`recognize`] and [`page_count`] share. The strings live in
/// one match, [`media_class`].
#[derive(Clone, Copy)]
enum MediaClass {
    Pdf,
    Word,
    Odt,
    Rtf,
    Spreadsheet,
    Pptx,
    Odp,
    /// Legacy `.ppt`. There is no page reader.
    LegacyPpt,
    Picture,
}

/// The one classification of a media type.
fn media_class(media_type: &str) -> Option<MediaClass> {
    match media_type {
        "application/pdf" => Some(MediaClass::Pdf),
        "application/msword"
        | "application/vnd.openxmlformats-officedocument.wordprocessingml.document" => {
            Some(MediaClass::Word)
        }
        "application/vnd.oasis.opendocument.text" => Some(MediaClass::Odt),
        "application/rtf" | "application/x-rtf" => Some(MediaClass::Rtf),
        "application/vnd.ms-excel"
        | "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet"
        | "application/vnd.oasis.opendocument.spreadsheet" => Some(MediaClass::Spreadsheet),
        "application/vnd.openxmlformats-officedocument.presentationml.presentation" => {
            Some(MediaClass::Pptx)
        }
        "application/vnd.oasis.opendocument.presentation" => Some(MediaClass::Odp),
        "application/vnd.ms-powerpoint" => Some(MediaClass::LegacyPpt),
        other if other.starts_with("image/") => Some(MediaClass::Picture),
        _ => None,
    }
}

/// Decides whether `media_type` is a document, a picture, or neither.
///
/// The plan and [`page_count`] call this. A document here is a document for
/// the Docling conversion process, and a picture is one page.
pub fn recognize(media_type: &str) -> Option<ConversionKind> {
    match media_class(media_type) {
        Some(MediaClass::Picture) => Some(ConversionKind::Picture),
        Some(
            MediaClass::Pdf
            | MediaClass::Word
            | MediaClass::Odt
            | MediaClass::Rtf
            | MediaClass::Spreadsheet
            | MediaClass::Pptx
            | MediaClass::Odp
            | MediaClass::LegacyPpt,
        ) => Some(ConversionKind::Document),
        None => None,
    }
}

/// Seconds of wait per page.
pub const SECONDS_PER_PAGE: u64 = 30;
/// Floor of the wait budget.
pub const MIN_BUDGET_SECONDS: u64 = 60;
/// Ceiling of the wait budget.
pub const MAX_BUDGET_SECONDS: u64 = 20 * 60;
/// Used rows per spreadsheet page.
const ROWS_PER_SHEET_PAGE: u32 = 500;
/// The ceiling expressed as pages, so an unreadable count takes the same path.
const CEILING_PAGES: u32 = (MAX_BUDGET_SECONDS / SECONDS_PER_PAGE) as u32;

/// The wait budget for one document, in seconds.
pub fn budget_seconds(media_type: &str, bytes: &[u8]) -> u64 {
    let pages = page_count(media_type, bytes)
        .filter(|pages| *pages > 0)
        .unwrap_or(CEILING_PAGES);
    (u64::from(pages) * SECONDS_PER_PAGE).clamp(MIN_BUDGET_SECONDS, MAX_BUDGET_SECONDS)
}

/// The number of pages one document contributes, or `None` when its count
/// cannot be read (or is missing or zero where the file stores it).
///
/// Every document [`recognize`] names has an arm here. Legacy `.ppt` is one of
/// those documents and has no page reader, so that arm returns `None`.
pub fn page_count(media_type: &str, bytes: &[u8]) -> Option<u32> {
    match recognize(media_type) {
        Some(ConversionKind::Picture) => Some(1),
        Some(ConversionKind::Document) => match media_class(media_type) {
            Some(MediaClass::Pdf) => pdf_pages(bytes),
            Some(MediaClass::Word) => word_pages(bytes),
            Some(MediaClass::Odt) => odt_pages(bytes),
            Some(MediaClass::Rtf) => rtf_pages(bytes),
            Some(MediaClass::Spreadsheet) => spreadsheet_pages(bytes),
            Some(MediaClass::Pptx) => pptx_pages(bytes),
            Some(MediaClass::Odp) => odp_pages(bytes),
            // Legacy .ppt has no page reader. The missing count is the ceiling.
            Some(MediaClass::LegacyPpt) => None,
            Some(MediaClass::Picture) | None => {
                unreachable!("a document media type is not a picture")
            }
        },
        None => None,
    }
}

fn pdf_pages(bytes: &[u8]) -> Option<u32> {
    let document = lopdf::Document::load_mem(bytes).ok()?;
    let catalog = document.catalog().ok()?;
    let pages_id = catalog.get(b"Pages").ok()?.as_reference().ok()?;
    let pages = document.get_object(pages_id).ok()?.as_dict().ok()?;
    let count = pages.get(b"Count").ok()?.as_i64().ok()?;
    u32::try_from(count).ok()
}

fn word_pages(bytes: &[u8]) -> Option<u32> {
    docx_pages(bytes).or_else(|| doc_pages(bytes))
}

/// The page count a DOCX stores in `docProps/app.xml`.
fn docx_pages(bytes: &[u8]) -> Option<u32> {
    let xml = zip_entry(bytes, "docProps/app.xml")?;
    let mut reader = XmlReader::from_reader(Cursor::new(xml));
    let mut buffer = Vec::new();
    let mut in_pages = false;
    loop {
        match reader.read_event_into(&mut buffer).ok()? {
            Event::Start(event) if event.local_name().as_ref() == "Pages" => in_pages = true,
            Event::End(event) if event.local_name().as_ref() == "Pages" => in_pages = false,
            Event::Text(text) if in_pages => {
                return text.xml10_content().trim().parse().ok();
            }
            Event::Eof => return None,
            _ => {}
        }
        buffer.clear();
    }
}

/// The page count stored in a legacy `.doc` SummaryInformation stream.
fn doc_pages(bytes: &[u8]) -> Option<u32> {
    let mut compound = cfb::CompoundFile::open(Cursor::new(bytes)).ok()?;
    let mut stream = compound.open_stream("\u{5}SummaryInformation").ok()?;
    let mut data = Vec::new();
    stream.read_to_end(&mut data).ok()?;
    summary_page_count(&data)
}

fn summary_page_count(data: &[u8]) -> Option<u32> {
    if data.len() < 28 || u16::from_le_bytes(data[0..2].try_into().ok()?) != 0xFFFE {
        return None;
    }
    let sets = u32::from_le_bytes(data[24..28].try_into().ok()?) as usize;
    for index in 0..sets {
        let entry = 28 + index * 20;
        let offset =
            u32::from_le_bytes(data.get(entry + 16..entry + 20)?.try_into().ok()?) as usize;
        if let Some(pages) = property_section_page_count(data, offset) {
            return Some(pages);
        }
    }
    None
}

fn property_section_page_count(data: &[u8], offset: usize) -> Option<u32> {
    let count = u32::from_le_bytes(data.get(offset + 4..offset + 8)?.try_into().ok()?) as usize;
    for index in 0..count {
        let entry = offset + 8 + index * 8;
        let id = u32::from_le_bytes(data.get(entry..entry + 4)?.try_into().ok()?);
        if id != 14 {
            continue;
        }
        let value_offset =
            u32::from_le_bytes(data.get(entry + 4..entry + 8)?.try_into().ok()?) as usize;
        let value = offset + value_offset;
        let kind = u32::from_le_bytes(data.get(value..value + 4)?.try_into().ok()?);
        if kind == 0x03 || kind == 0x13 {
            return Some(u32::from_le_bytes(
                data.get(value + 4..value + 8)?.try_into().ok()?,
            ));
        }
        return None;
    }
    None
}

/// The stored page count in an ODT's `meta.xml`.
fn odt_pages(bytes: &[u8]) -> Option<u32> {
    let xml = zip_entry(bytes, "meta.xml")?;
    let mut reader = XmlReader::from_reader(Cursor::new(xml));
    let mut buffer = Vec::new();
    loop {
        match reader.read_event_into(&mut buffer).ok()? {
            Event::Start(event) => {
                if event.local_name().as_ref() != "document-statistic" {
                    buffer.clear();
                    continue;
                }
                for attribute in event.attributes().flatten() {
                    if attribute.key.local_name().as_ref() == "page-count" {
                        return attribute.value.as_ref().trim().parse().ok();
                    }
                }
                return None;
            }
            Event::Eof => return None,
            _ => {}
        }
        buffer.clear();
    }
}

/// The `\nofpagesN` control word of an RTF file.
fn rtf_pages(bytes: &[u8]) -> Option<u32> {
    const NEEDLE: &[u8] = b"\\nofpages";
    let position = bytes
        .windows(NEEDLE.len())
        .position(|part| part == NEEDLE)?;
    let mut index = position + NEEDLE.len();
    if bytes.get(index) == Some(&b' ') {
        index += 1;
    }
    let start = index;
    while bytes.get(index).is_some_and(u8::is_ascii_digit) {
        index += 1;
    }
    if start == index {
        return None;
    }
    std::str::from_utf8(&bytes[start..index]).ok()?.parse().ok()
}

/// One page per 500 used rows, at least one page for each non-empty sheet.
fn spreadsheet_pages(bytes: &[u8]) -> Option<u32> {
    let mut workbook = open_workbook_auto_from_rs(Cursor::new(bytes)).ok()?;
    let mut pages = 0u32;
    for name in workbook.sheet_names() {
        let range = workbook.worksheet_range(&name).ok()?;
        let Some((last_row, _)) = range.end() else {
            continue;
        };
        if range.used_cells().next().is_none() {
            continue;
        }
        let rows = last_row + 1;
        pages += rows.div_ceil(ROWS_PER_SHEET_PAGE).max(1);
    }
    Some(pages)
}

/// One page per slide in a PPTX.
fn pptx_pages(bytes: &[u8]) -> Option<u32> {
    let mut archive = zip::ZipArchive::new(Cursor::new(bytes)).ok()?;
    let mut slides = 0u32;
    for index in 0..archive.len() {
        let file = archive.by_index(index).ok()?;
        let Ok(name) = file.name() else {
            continue;
        };
        let Some(rest) = name.strip_prefix("ppt/slides/slide") else {
            continue;
        };
        let Some(number) = rest.strip_suffix(".xml") else {
            continue;
        };
        if !number.is_empty() && number.bytes().all(|byte| byte.is_ascii_digit()) {
            slides += 1;
        }
    }
    Some(slides).filter(|slides| *slides > 0)
}

/// One page per `draw:page` in an ODP's `content.xml`.
fn odp_pages(bytes: &[u8]) -> Option<u32> {
    let xml = zip_entry(bytes, "content.xml")?;
    let mut reader = XmlReader::from_reader(Cursor::new(xml));
    let mut buffer = Vec::new();
    let mut slides = 0u32;
    loop {
        match reader.read_event_into(&mut buffer).ok()? {
            Event::Start(event) if event.local_name().as_ref() == "page" => slides += 1,
            Event::Eof => return Some(slides).filter(|slides| *slides > 0),
            _ => {}
        }
        buffer.clear();
    }
}

fn zip_entry(bytes: &[u8], name: &str) -> Option<Vec<u8>> {
    let mut archive = zip::ZipArchive::new(Cursor::new(bytes)).ok()?;
    let mut file = archive.by_name(name).ok()?;
    let mut data = Vec::new();
    file.read_to_end(&mut data).ok()?;
    Some(data)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::attachment::is_document_type;

    /// The document media types, in the order [`media_class`] names them.
    const DOCUMENTS: &[&str] = &[
        "application/pdf",
        "application/msword",
        "application/vnd.openxmlformats-officedocument.wordprocessingml.document",
        "application/vnd.oasis.opendocument.text",
        "application/rtf",
        "application/x-rtf",
        "application/vnd.ms-excel",
        "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet",
        "application/vnd.oasis.opendocument.spreadsheet",
        "application/vnd.openxmlformats-officedocument.presentationml.presentation",
        "application/vnd.oasis.opendocument.presentation",
        "application/vnd.ms-powerpoint",
    ];

    // Legacy PowerPoint is a document. Bytes that are not a `.ppt` have no
    // readable count, so the wait is the ceiling. A picture is one page. The
    // plan's document media types are exactly the ones the page count handles.
    #[test]
    fn legacy_powerpoint_is_a_document_and_shares_one_list_with_the_plan() {
        let bytes = b"not a powerpoint file";
        assert_eq!(
            recognize("application/vnd.ms-powerpoint"),
            Some(ConversionKind::Document)
        );
        assert_eq!(page_count("application/vnd.ms-powerpoint", bytes), None);
        assert_eq!(budget_seconds("application/vnd.ms-powerpoint", bytes), 1200);
        assert_eq!(MAX_BUDGET_SECONDS, 1200);
        assert_eq!(page_count("image/png", bytes), Some(1));
        assert_eq!(recognize("image/png"), Some(ConversionKind::Picture));

        let mut probe: Vec<&str> = DOCUMENTS.to_vec();
        probe.extend([
            "image/png",
            "image/jpeg",
            "text/plain",
            "text/html",
            "application/zip",
            "application/octet-stream",
            "message/rfc822",
        ]);
        let plan: Vec<&str> = probe
            .iter()
            .copied()
            .filter(|media_type| is_document_type(media_type))
            .collect();
        let recognised: Vec<&str> = probe
            .iter()
            .copied()
            .filter(|media_type| recognize(media_type) == Some(ConversionKind::Document))
            .collect();
        assert_eq!(
            plan, DOCUMENTS,
            "the plan's document media types are the one list"
        );
        assert_eq!(
            recognised, DOCUMENTS,
            "the page count recognises exactly the document media types"
        );
        for media_type in DOCUMENTS {
            let _count = page_count(media_type, bytes);
        }
        assert_eq!(page_count("application/zip", bytes), None);
        assert_eq!(recognize("text/plain"), None);
    }
}
