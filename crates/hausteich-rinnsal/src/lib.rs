//! The library every Rinnsal calls (REQ-126).
//!
//! The Docling client, the page counter, the archive opener, content hashing,
//! the pond-answer classification, the comparison with the pond's item list,
//! the state-file write and the fetch long-poll live here once. A
//! Rinnsal keeps only the walk of its own sources: it decides which parts
//! exist, hands them to this library, and stores what comes back. The record
//! in a state file stays in that Rinnsal.
//!
//! - [`docling`] — the Docling conversion client (4.4, 4.5): one file in
//!   flight at a time, the wait from the page budget.
//! - [`pagecount`] — page counts and the wait budget (REQ-114).
//! - [`archive`] — the archive opener: member listing and bounded reads
//!   (REQ-110, REQ-125).
//! - [`conversion`] — the seam between a Rinnsal and the conversion processes.
//! - [`hash`] — lowercase hexadecimal SHA-256, the digest form item ids and
//!   versions use.
//! - [`pond`] — one classification of a pond answer for list, deliver, patch
//!   and delete, and the comparison with the pond's item list: whether a stored
//!   item is current for a listed part, and which stored ids are gone.
//! - [`state`] — one state-file write: a missing file is no state, the
//!   directory and the file are owner-only, and the write renames a temporary
//!   file into place.
//! - [`fetch`] — the fetch long-poll every Rinnsal runs: one open poll per
//!   source across an original delivery (REQ-121).

pub mod archive;
pub mod conversion;
pub mod docling;
pub mod fetch;
pub mod hash;
pub mod pagecount;
pub mod pond;
pub mod state;

pub use archive::{ArchiveKind, ArchiveLimits};
pub use conversion::{
    ConversionFuture, ConversionKind, ConversionRequest, ConvertedPart, Converter, NotConfigured,
};
pub use docling::DoclingConverter;
pub use hash::sha256_hex;

use std::fmt;

use serde::{Deserialize, Serialize};

/// The Docling conversion process a Rinnsal calls (4.4).
///
/// The API key is a source credential like a mailbox password: it is read from
/// a config file, sent only to the Docling process as `X-Api-Key`, and never
/// written to a log or to Hausteich.
#[derive(Clone, Deserialize, Serialize)]
pub struct DoclingConfig {
    /// Base URL of docling-serve, for example `http://docling.local:5001`.
    pub url: String,
    /// Value of `DOCLING_SERVE_API_KEY` on the home server.
    pub api_key: String,
}

impl fmt::Debug for DoclingConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("DoclingConfig")
            .field("url", &self.url)
            .field("api_key", &"<redacted>")
            .finish()
    }
}
