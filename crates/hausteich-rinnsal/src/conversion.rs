//! The seam for the separate conversion processes.
//!
//! A PDF or an office document needs the Docling conversion process (4.4) and a
//! picture needs the OCR process (4.5). Neither is part of the IMAP Rinnsal:
//! this module fixes the shape of the request the Rinnsal makes and of the
//! answer it stores, so those processes can be filled in without changing the
//! attachment tree. With no process configured, every part that needs one stays
//! in `fields.attachments` and becomes no item.

use std::future::Future;
use std::pin::Pin;

/// The process one part needs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConversionKind {
    /// A PDF or an office document, for the Docling conversion process.
    Document,
    /// A picture, for the OCR process.
    Picture,
}

/// One part offered to a conversion process.
#[derive(Debug, Clone, Copy)]
pub struct ConversionRequest<'a> {
    pub kind: ConversionKind,
    /// The manifest name of the part.
    pub name: &'a str,
    /// The media type the part arrived with.
    pub media_type: &'a str,
    /// The part's decoded bytes.
    pub bytes: &'a [u8],
    /// Seconds this call may take. The Rinnsal sets it from the page count
    /// before it asks the conversion process. [`NotConfigured`] does not use it.
    pub budget_seconds: u64,
}

/// What a conversion process returns for one part.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConvertedPart {
    /// The format the text is delivered as.
    pub format: String,
    /// The text the process read.
    pub text: String,
}

/// The answer of one conversion call. `None` means the part stays in the list.
pub type ConversionFuture<'a> = Pin<Box<dyn Future<Output = Option<ConvertedPart>> + Send + 'a>>;

/// The conversion processes a sync asks to convert a part.
///
/// An implementation decides on its own answer: the Docling process returns a
/// document or nothing, the OCR process applies the 15-word rule. The Rinnsal
/// stores what comes back and leaves the part listed when nothing does.
pub trait Converter: Send + Sync {
    fn convert<'a>(&'a self, request: ConversionRequest<'a>) -> ConversionFuture<'a>;
}

/// No conversion process is configured: every part that needs one stays listed.
#[derive(Debug, Default, Clone, Copy)]
pub struct NotConfigured;

impl Converter for NotConfigured {
    fn convert<'a>(&'a self, _request: ConversionRequest<'a>) -> ConversionFuture<'a> {
        Box::pin(async { None })
    }
}
