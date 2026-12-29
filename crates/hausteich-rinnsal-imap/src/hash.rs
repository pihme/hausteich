//! Lowercase hexadecimal SHA-256, the digest form item ids and versions use.
//!
//! The digest lives in [`hausteich_rinnsal::hash`], shared by every Rinnsal;
//! this module is the crate-local name the mail walk uses.

pub(crate) use hausteich_rinnsal::hash::{hex, sha256_hex};
