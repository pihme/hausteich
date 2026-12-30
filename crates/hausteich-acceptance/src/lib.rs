//! Offline first-cut acceptance support for Hausteich.
//!
//! The acceptance suite assembles the real server, the IMAP Rinnsal, the MCP
//! adapter and a synthetic IMAP server. This crate holds only test-grade
//! support code; the acceptance scenarios live in `tests/`. The mailbox mock
//! is `hausteich-mock-imap`, shared with the IMAP Rinnsal tests. The paperless
//! stand-in stays here.

pub mod mock_paperless;
