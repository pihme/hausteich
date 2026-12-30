//! Local state holding approved source tokens.
//!
//! The stored record stays in this Rinnsal: a source is tied to its mailbox.
//! Tokens are secrets and are redacted from `Debug` output. Loading and saving
//! go through the one state-file write in [`hausteich_rinnsal::state`].

use std::fmt;
use std::path::Path;

use serde::{Deserialize, Serialize};

pub use hausteich_rinnsal::state::StateError;

/// One approved source and its token, linked to the configured mailbox.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StoredSource {
    /// Configured mailbox name this source was proposed for.
    pub mailbox: String,
    /// Source id returned by Hausteich.
    pub id: String,
    /// Approved source name (the owner may have edited it).
    pub name: String,
    /// Approved source kind.
    pub kind: String,
    /// Source token secret.
    pub token: String,
}

impl fmt::Debug for StoredSource {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("StoredSource")
            .field("mailbox", &self.mailbox)
            .field("id", &self.id)
            .field("name", &self.name)
            .field("kind", &self.kind)
            .field("token", &"<redacted>")
            .finish()
    }
}

/// Local state persisted after approval.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RinnsalState {
    pub rinnsal_name: String,
    pub sources: Vec<StoredSource>,
}

impl RinnsalState {
    /// Loads the state file, or returns `None` when it does not exist yet.
    pub fn load(path: &Path) -> Result<Option<Self>, StateError> {
        hausteich_rinnsal::state::load(path)
    }

    /// Writes the state file through the shared owner-only write.
    pub fn save(&self, path: &Path) -> Result<(), StateError> {
        hausteich_rinnsal::state::save(self, path)
    }

    /// Finds the approved source proposed for a configured mailbox.
    pub fn source_for_mailbox(&self, mailbox: &str) -> Option<&StoredSource> {
        self.sources.iter().find(|source| source.mailbox == mailbox)
    }
}
