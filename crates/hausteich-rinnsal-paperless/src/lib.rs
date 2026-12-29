//! paperless-ngx Rinnsal for Hausteich: registers one document source, reads
//! the archive read-only and delivers its documents to the pond (4.3).
//!
//! This crate keeps the walk of one paperless-ngx archive: the HTTP reads
//! ([`client`]), the document fields ([`document`]) and the sync and fetch
//! ([`rinnsal`], `fetch`). The Docling client, the page counter, the archive
//! opener, content hashing and the fetch long-poll come from
//! [`hausteich_rinnsal`], which every Rinnsal shares (REQ-126).
//!
//! The archive's documents need no Docling conversion (REQ-53) and no archive
//! file is opened (REQ-47): paperless-ngx has their text already, and the
//! uploaded file is read through its HTTP API alone.

pub mod cli;
pub mod client;
pub mod config;
pub mod document;
mod fetch;
pub mod rinnsal;
pub mod state;

pub use hausteich_rinnsal::{docling, pagecount};

/// The shared Rinnsal library, re-exported so a test computes the same hashes
/// the Rinnsal does.
pub use hausteich_rinnsal;

/// The kind of source this Rinnsal registers (REQ-47).
pub const SOURCE_KIND: &str = "document";
