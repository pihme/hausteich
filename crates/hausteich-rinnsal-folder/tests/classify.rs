//! TC-44 and TC-46: what a walked file is. Text files use the mail member
//! types, a PDF or office file is that file's Docling document, an image is no
//! item, anything else, an empty file and a file over the configured size are
//! not delivered. The classification reads the file's name and its leading
//! bytes only.

mod common;

use hausteich_rinnsal_folder::classify::{classify, FileKind, NUL_PROBE_BYTES};

fn kind_of(name: &str, bytes: &[u8]) -> FileKind {
    classify(name, bytes)
}

// TC-44: text files use the mail member types (REQ-110), compared without
// regard to case.
#[test]
fn tc_44_text_files_use_the_mail_member_types() {
    assert_eq!(kind_of("notes.txt", b"text"), FileKind::Text("text/plain"));
    assert_eq!(kind_of("Notes.TXT", b"text"), FileKind::Text("text/plain"));
    assert_eq!(kind_of("run.log", b"text"), FileKind::Text("text/plain"));
    assert_eq!(kind_of("data.csv", b"a,b"), FileKind::Text("text/plain"));
    assert_eq!(kind_of("data.json", b"{}"), FileKind::Text("text/plain"));
    assert_eq!(kind_of("feed.xml", b"<a/>"), FileKind::Text("text/plain"));
    assert_eq!(
        kind_of("README.md", b"# t"),
        FileKind::Text("text/markdown")
    );
    assert_eq!(kind_of("Page.HTML", b"<p>"), FileKind::Text("text/html"));
    assert_eq!(kind_of("page.htm", b"<p>"), FileKind::Text("text/html"));
}

// TC-44: a file with no extension and no NUL byte is text/plain.
#[test]
fn tc_44_a_file_with_no_extension_and_no_nul_is_text() {
    assert_eq!(
        kind_of("LICENSE", b"plain text"),
        FileKind::Text("text/plain")
    );
    // A NUL byte anywhere in the leading probe keeps it out.
    let mut with_nul = b"starts as text".to_vec();
    with_nul.push(0);
    with_nul.extend_from_slice(b"and then a byte");
    assert_eq!(kind_of("blob", &with_nul), FileKind::Other);
    let mut late_nul = b"x".repeat(NUL_PROBE_BYTES);
    late_nul.push(0);
    assert_eq!(
        kind_of("blob", &late_nul),
        FileKind::Other,
        "the probe reads one byte past the limit"
    );
    // A known text extension is text even with a NUL byte.
    assert_eq!(
        kind_of("notes.txt", &with_nul),
        FileKind::Text("text/plain")
    );
}

// TC-44: a PDF or office file is that file's Docling document.
#[test]
fn tc_44_a_pdf_or_office_file_goes_to_docling() {
    for name in [
        "a.pdf", "a.doc", "a.docx", "a.xls", "a.xlsx", "a.ppt", "a.pptx", "a.odt", "a.ods",
        "a.odp", "a.rtf", "A.PDF",
    ] {
        assert!(
            matches!(kind_of(name, b"%PDF-1.4"), FileKind::Document(_)),
            "{name} is a document"
        );
    }
    assert_eq!(
        kind_of("report.pdf", b"%PDF-1.4").media_type(),
        Some("application/pdf")
    );
    assert_eq!(
        kind_of("x.DOCX", b"PK").media_type(),
        Some("application/vnd.openxmlformats-officedocument.wordprocessingml.document")
    );
    assert_eq!(
        kind_of("a.rtf", b"{\\rtf1"),
        FileKind::Document("application/rtf")
    );
}

// TC-46: an image file is not an item and is not sent anywhere.
#[test]
fn tc_46_an_image_file_is_no_item() {
    for name in [
        "a.png", "a.jpg", "a.jpeg", "a.gif", "a.tif", "a.tiff", "a.webp", "a.bmp", "A.JPG",
    ] {
        assert_eq!(
            kind_of(name, b"\x89PNG"),
            FileKind::Image,
            "{name} is an image"
        );
    }
}

// TC-44: anything else is no item. The member types are the only text types;
// an unknown text/* extension is not.
#[test]
fn tc_44_any_other_file_is_no_item() {
    assert_eq!(kind_of("app.exe", b"MZ"), FileKind::Other);
    assert_eq!(kind_of("a.xml.gz", b"\x1f\x8b"), FileKind::Other);
    assert_eq!(kind_of("README.rst", b"rst"), FileKind::Other);
}
