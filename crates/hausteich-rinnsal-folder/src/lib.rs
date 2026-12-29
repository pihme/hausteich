//! Folder Rinnsal for Hausteich: registers folder roots, walks them read-only
//! and delivers their qualifying files to the pond.
//!
//! This crate keeps the walk of a folder tree: the root check, the skip rules,
//! the symlink rules, the file classification and the sync. The Docling client,
//! the page counter and content hashing come from [`hausteich_rinnsal`], which
//! every Rinnsal shares (REQ-126).

pub mod archive;
pub mod classify;
pub mod cli;
pub mod config;
mod fetch;
pub mod files;
pub mod rinnsal;
pub mod state;
pub mod walk;

pub use hausteich_rinnsal::{conversion, docling, pagecount, DoclingConfig};
