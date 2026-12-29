//! IMAP Rinnsal for Hausteich: registers mailboxes, reads them read-only and
//! delivers messages to the pond.

pub mod archive;
pub mod attachment;
pub mod cache;
pub mod cli;
pub mod config;
pub mod conversion;
pub mod docling;
pub mod hash;
mod headers;
pub mod imap;
pub mod mail;
pub mod pagecount;
pub mod rinnsal;
pub mod state;
pub mod tree;
