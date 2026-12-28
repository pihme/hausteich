//! Page counts for the Docling wait budget (4.4, REQ-114).
//!
//! The wait is 30 seconds per page, at least one minute and at most 20 minutes.
//! The page count is read from the document itself: a PDF's page tree
//! `/Count`, a presentation's slides, a word-processing file's stored page
//! count, a spreadsheet's used rows, or one page for a picture. A count that
//! cannot be read is the ceiling.

use std::io::{Cursor, Read};
use std::time::Duration;

use calamine::{open_workbook_auto_from_rs, Reader};
use quick_xml::events::Event;
use quick_xml::Reader as XmlReader;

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

/// The wait budget as a duration, for the moment the client stops waiting.
pub fn budget(media_type: &str, bytes: &[u8]) -> Duration {
    Duration::from_secs(budget_seconds(media_type, bytes))
}

/// The number of pages one document contributes, or `None` when its count
/// cannot be read (or is missing or zero where the file stores it).
pub fn page_count(media_type: &str, bytes: &[u8]) -> Option<u32> {
    match media_type {
        "application/pdf" => pdf_pages(bytes),
        "application/msword"
        | "application/vnd.openxmlformats-officedocument.wordprocessingml.document" => {
            word_pages(bytes)
        }
        "application/vnd.oasis.opendocument.text" => odt_pages(bytes),
        "application/rtf" | "application/x-rtf" => rtf_pages(bytes),
        "application/vnd.ms-excel"
        | "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet"
        | "application/vnd.oasis.opendocument.spreadsheet" => spreadsheet_pages(bytes),
        "application/vnd.openxmlformats-officedocument.presentationml.presentation" => {
            pptx_pages(bytes)
        }
        "application/vnd.oasis.opendocument.presentation" => odp_pages(bytes),
        // A picture on its own is one page (REQ-114, 4.5).
        other if other.starts_with("image/") => Some(1),
        _ => None,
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
