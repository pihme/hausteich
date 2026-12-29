//! IMAP Rinnsal for Hausteich: registers mailboxes, reads them read-only and
//! delivers messages to the pond.
//!
//! This crate keeps the walk of a mailbox: the IMAP session, the header and
//! MIME plan, the attachment tree, the address tree, the content cache and the
//! sync. The Docling client, the page counter, the archive opener and content
//! hashing come from [`hausteich_rinnsal`], which every Rinnsal shares
//! (REQ-126).

pub mod attachment;
pub mod cache;
pub mod cli;
pub mod config;
mod fetch;
mod hash;
mod headers;
pub mod imap;
pub mod mail;
pub mod rinnsal;
pub mod state;
pub mod tree;

pub use hausteich_rinnsal::{conversion, docling, pagecount, DoclingConfig};
