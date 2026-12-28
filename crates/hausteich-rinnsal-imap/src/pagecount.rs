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

/// Largest document part read for a page count, the same as one archive member.
const MAX_DOCUMENT_PART_BYTES: u64 = crate::archive::MAX_MEMBER_BYTES;

/// Reads one document part, or `None` when it holds more than `limit` bytes.
fn read_document_part(reader: &mut impl Read, limit: u64) -> Option<Vec<u8>> {
    let mut data = Vec::new();
    reader
        .take(limit.saturating_add(1))
        .read_to_end(&mut data)
        .ok()?;
    (data.len() as u64 <= limit).then_some(data)
}

fn pdf_pages(bytes: &[u8]) -> Option<u32> {
    pdf_pages_within(bytes, MAX_DOCUMENT_PART_BYTES as usize)
}

fn pdf_pages_within(bytes: &[u8], limit: usize) -> Option<u32> {
    let options = lopdf::LoadOptions::with_max_decompressed_size(limit);
    let document = lopdf::Document::load_mem_with_options(bytes, options).ok()?;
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
    doc_pages_within(bytes, MAX_DOCUMENT_PART_BYTES)
}

fn doc_pages_within(bytes: &[u8], limit: u64) -> Option<u32> {
    let mut compound = cfb::CompoundFile::open(Cursor::new(bytes)).ok()?;
    let mut stream = compound.open_stream("\u{5}SummaryInformation").ok()?;
    let data = read_document_part(&mut stream, limit)?;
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
    spreadsheet_pages_within(bytes, &crate::archive::ArchiveLimits::default())
}

/// Checks the parts calamine will read before handing it the workbook.
/// Compressed parts are decompressed into a fixed buffer and discarded.
fn spreadsheet_within(bytes: &[u8], limits: &crate::archive::ArchiveLimits) -> Option<()> {
    if let Ok(mut archive) = zip::ZipArchive::new(Cursor::new(bytes)) {
        let mut total = 0u64;
        let mut buffer = [0u8; 8192];
        for index in 0..archive.len() {
            let declared = archive.by_index_data(index).ok()?.size();
            if declared > limits.max_member_bytes {
                return None;
            }
            let remaining = limits.max_total_bytes.checked_sub(total)?;
            if declared > remaining {
                return None;
            }
            let mut actual = 0u64;
            // An entry that cannot be opened cannot be read by calamine
            // either; an unused one does not make the workbook unreadable.
            if let Ok(mut file) = archive.by_index(index) {
                let cap = limits.max_member_bytes.min(remaining).saturating_add(1);
                let mut limited = (&mut file).take(cap);
                loop {
                    match limited.read(&mut buffer) {
                        Ok(0) => break,
                        Ok(n) => {
                            actual = actual.saturating_add(n as u64);
                            if actual > limits.max_member_bytes || actual > remaining {
                                return None;
                            }
                        }
                        Err(error) if error.kind() == std::io::ErrorKind::Interrupted => continue,
                        // Calamine meets the same error when it reads this entry.
                        Err(_) => break,
                    }
                }
            }
            total = total.saturating_add(declared.max(actual));
        }
    } else if let Ok(compound) = cfb::CompoundFile::open(Cursor::new(bytes)) {
        for name in [
            "/Workbook",
            "/Book",
            "/\u{5}SummaryInformation",
            "/\u{5}DocumentSummaryInformation",
        ] {
            if let Ok(entry) = compound.entry(name) {
                if entry.len() > limits.max_member_bytes {
                    return None;
                }
            }
        }
    }
    Some(())
}

fn spreadsheet_pages_within(bytes: &[u8], limits: &crate::archive::ArchiveLimits) -> Option<u32> {
    spreadsheet_within(bytes, limits)?;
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
    zip_entry_within(bytes, name, MAX_DOCUMENT_PART_BYTES)
}

fn zip_entry_within(bytes: &[u8], name: &str, limit: u64) -> Option<Vec<u8>> {
    let mut archive = zip::ZipArchive::new(Cursor::new(bytes)).ok()?;
    let mut file = archive.by_name(name).ok()?;
    if file.size() > limit {
        return None;
    }
    read_document_part(&mut file, limit)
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

    fn document_zip(files: &[(&str, &[u8])]) -> Vec<u8> {
        use std::io::Write;
        let mut writer = zip::ZipWriter::new(Cursor::new(Vec::new()));
        for (name, data) in files {
            writer
                .start_file(
                    *name,
                    zip::write::SimpleFileOptions::default()
                        .compression_method(zip::CompressionMethod::Deflated),
                )
                .expect("zip entry");
            writer.write_all(data).expect("zip write");
        }
        writer.finish().expect("zip finish").into_inner()
    }

    fn set_zip_size(zip: &mut [u8], declared: u32) {
        let mut patched = 0;
        for i in 0..zip.len().saturating_sub(4) {
            let at = match &zip[i..i + 4] {
                b"PK\x03\x04" => i + 22,
                b"PK\x01\x02" => i + 24,
                _ => continue,
            };
            zip[at..at + 4].copy_from_slice(&declared.to_le_bytes());
            patched += 1;
        }
        assert_eq!(patched, 2);
    }

    #[test]
    fn office_document_parts_are_read_only_up_to_the_limit() {
        let docx = b"<Properties><Pages>3</Pages></Properties>";
        let odt = b"<meta><document-statistic meta:page-count=\"3\"></document-statistic></meta>";
        let odp = b"<content><page></page><page></page><page></page></content>";
        for (name, xml) in [
            ("docProps/app.xml", &docx[..]),
            ("meta.xml", &odt[..]),
            ("content.xml", &odp[..]),
        ] {
            let bytes = document_zip(&[(name, xml)]);
            let len = xml.len() as u64;
            assert_eq!(zip_entry_within(&bytes, name, len).as_deref(), Some(xml));
            assert_eq!(zip_entry_within(&bytes, name, len - 1), None, "{name}");

            let mut understated = bytes.clone();
            set_zip_size(&mut understated, 1);
            assert_eq!(zip_entry_within(&understated, name, 10), None, "{name}");

            let mut overstated = bytes;
            set_zip_size(&mut overstated, 100_000);
            assert_eq!(zip_entry_within(&overstated, name, 1_000), None, "{name}");
        }
        assert_eq!(
            page_count(
                "application/vnd.openxmlformats-officedocument.wordprocessingml.document",
                &document_zip(&[("docProps/app.xml", docx)])
            ),
            Some(3)
        );
        assert_eq!(
            page_count(
                "application/vnd.oasis.opendocument.text",
                &document_zip(&[("meta.xml", odt)])
            ),
            Some(3)
        );
        assert_eq!(
            page_count(
                "application/vnd.oasis.opendocument.presentation",
                &document_zip(&[("content.xml", odp)])
            ),
            Some(3)
        );
    }

    #[test]
    fn a_document_part_read_stops_one_byte_past_the_limit() {
        let mut reader = Cursor::new(vec![b'x'; 20_000]);
        assert_eq!(read_document_part(&mut reader, 1_000), None);
        assert_eq!(reader.position(), 1_001);
        let mut exact = Cursor::new(vec![b'x'; 1_000]);
        assert_eq!(
            read_document_part(&mut exact, 1_000).map(|d| d.len()),
            Some(1_000)
        );
    }

    fn legacy_doc() -> Vec<u8> {
        use std::io::Write;
        let mut data = vec![0u8; 64];
        data[0..2].copy_from_slice(&0xFFFEu16.to_le_bytes());
        data[24..28].copy_from_slice(&1u32.to_le_bytes());
        data[44..48].copy_from_slice(&48u32.to_le_bytes());
        // One property: id 14 (page count), value at offset 16 of the section.
        data.resize(80, 0);
        data[52..56].copy_from_slice(&1u32.to_le_bytes());
        data[56..60].copy_from_slice(&14u32.to_le_bytes());
        data[60..64].copy_from_slice(&16u32.to_le_bytes());
        data[64..68].copy_from_slice(&3u32.to_le_bytes());
        data[68..72].copy_from_slice(&7u32.to_le_bytes());
        let mut compound = cfb::CompoundFile::create(Cursor::new(Vec::new())).expect("compound");
        {
            let mut stream = compound
                .create_stream("/\u{5}SummaryInformation")
                .expect("stream");
            stream.write_all(&data).expect("write stream");
        }
        compound.flush().expect("flush");
        compound.into_inner().into_inner()
    }

    #[test]
    fn a_legacy_word_summary_is_read_only_up_to_the_limit() {
        let bytes = legacy_doc();
        assert_eq!(page_count("application/msword", &bytes), Some(7));
        assert_eq!(doc_pages_within(&bytes, 80), Some(7));
        assert_eq!(doc_pages_within(&bytes, 79), None);
    }

    fn xlsx(padding: usize) -> Vec<u8> {
        let workbook = br#"<workbook xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships"><sheets><sheet name="Sheet1" sheetId="1" r:id="rId1"/></sheets></workbook>"#;
        let rels = br#"<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/worksheet" Target="worksheets/sheet1.xml"/></Relationships>"#;
        let sheet = format!(
            r#"<worksheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main"><sheetData><row r="1"><c r="A1"><v>1</v></c></row></sheetData></worksheet>{}"#,
            " ".repeat(padding)
        );
        let root = br#"<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/officeDocument" Target="xl/workbook.xml"/></Relationships>"#;
        document_zip(&[
            ("_rels/.rels", root),
            ("xl/workbook.xml", workbook),
            ("xl/_rels/workbook.xml.rels", rels),
            ("xl/worksheets/sheet1.xml", sheet.as_bytes()),
        ])
    }

    #[test]
    fn a_spreadsheet_is_opened_only_when_its_parts_stay_within_the_limits() {
        let small = xlsx(0);
        assert_eq!(
            page_count(
                "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet",
                &small
            ),
            Some(1)
        );
        let large = xlsx(20_000);
        let member = crate::archive::ArchiveLimits {
            max_member_bytes: 1_000,
            max_total_bytes: 100_000,
            ..crate::archive::ArchiveLimits::default()
        };
        assert_eq!(spreadsheet_pages_within(&small, &member), Some(1));
        assert_eq!(spreadsheet_pages_within(&large, &member), None);

        let total = crate::archive::ArchiveLimits {
            max_member_bytes: 30_000,
            max_total_bytes: 20_000,
            ..crate::archive::ArchiveLimits::default()
        };
        assert_eq!(spreadsheet_pages_within(&small, &total), Some(1));
        assert_eq!(spreadsheet_pages_within(&large, &total), None);

        let mut lying = document_zip(&[("content.xml", &[b'x'; 20_000])]);
        set_zip_size(&mut lying, 10);
        assert_eq!(spreadsheet_pages_within(&lying, &member), None);

        let mut declared = document_zip(&[("content.xml", b"x")]);
        set_zip_size(&mut declared, 100_000);
        assert_eq!(spreadsheet_within(&declared, &member), None);
    }

    /// A PDF whose catalog and page tree sit in one compressed object stream.
    fn compressed_pdf(padding: usize) -> Vec<u8> {
        use std::io::Write;
        let catalog = "<< /Type /Catalog /RootIgnored 0 /Pages 2 0 R >>";
        let pages = format!(
            "<< /Type /Pages /Kids [] /Count 3 /Pad ({}) >>",
            "x".repeat(padding)
        );
        let header = format!("1 0 2 {} ", catalog.len() + 1);
        let content = format!("{header}{catalog} {pages}");
        let mut encoder =
            flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::default());
        encoder.write_all(content.as_bytes()).expect("zlib");
        let compressed = encoder.finish().expect("zlib finish");

        let mut pdf = b"%PDF-1.5\n".to_vec();
        let object_at = pdf.len() as u32;
        pdf.extend_from_slice(
            format!(
                "3 0 obj\n<< /Type /ObjStm /N 2 /First {} /Filter /FlateDecode /Length {} >>\nstream\n",
                header.len(),
                compressed.len()
            )
            .as_bytes(),
        );
        pdf.extend_from_slice(&compressed);
        pdf.extend_from_slice(b"\nendstream\nendobj\n");

        let xref_at = pdf.len() as u32;
        let mut xref = Vec::new();
        for (kind, field, index) in [
            (0u8, 0u32, 65535u16),
            (2, 3, 0),
            (2, 3, 1),
            (1, object_at, 0),
            (1, xref_at, 0),
        ] {
            xref.push(kind);
            xref.extend_from_slice(&field.to_be_bytes());
            xref.extend_from_slice(&index.to_be_bytes());
        }
        pdf.extend_from_slice(
            format!(
                "4 0 obj\n<< /Type /XRef /Size 5 /W [1 4 2] /Root 1 0 R /Length {} >>\nstream\n",
                xref.len()
            )
            .as_bytes(),
        );
        pdf.extend_from_slice(&xref);
        pdf.extend_from_slice(
            format!("\nendstream\nendobj\nstartxref\n{xref_at}\n%%EOF\n").as_bytes(),
        );
        pdf
    }

    #[test]
    fn a_pdf_object_stream_is_decompressed_only_up_to_the_limit() {
        assert_eq!(page_count("application/pdf", &compressed_pdf(0)), Some(3));
        assert_eq!(pdf_pages_within(&compressed_pdf(0), 1_000), Some(3));
        assert_eq!(pdf_pages_within(&compressed_pdf(20_000), 1_000), None);
    }
}
