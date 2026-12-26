//! In-memory tree of item addresses (not content) for the IMAP Rinnsal.
//!
//! While the Rinnsal runs it keeps, per synced mailbox, a record of where each
//! item lives in the mailbox: the folder, its UID and its flags. It holds no
//! message bodies, so its size scales with the number of messages, not their
//! size. Two index views over the same nodes answer the two questions the
//! fetch and reconcile paths ask:
//!
//! - global `item id -> address` for the O(1) original lookup;
//! - per-folder `uid -> item id` for reconcile after a UIDVALIDITY change.

use std::collections::{HashMap, HashSet};

/// Where one synced item lives in its mailbox.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ItemAddress {
    pub folder: String,
    pub uid: u64,
    pub flags: Vec<String>,
}

/// Metadata `EXAMINE` reports for one folder: its UIDVALIDITY token and the
/// predicted UIDNEXT.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct FolderMeta {
    pub uidvalidity: Option<String>,
    pub uidnext: Option<u64>,
}

/// State of one mailbox folder: its metadata and the uid -> item id index.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct FolderState {
    pub meta: FolderMeta,
    pub by_uid: HashMap<u64, String>,
}

/// In-memory tree of item addresses. Holds no message content.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AddressTree {
    by_item: HashMap<String, ItemAddress>,
    folders: HashMap<String, FolderState>,
}

impl AddressTree {
    /// An empty tree.
    pub fn new() -> Self {
        Self::default()
    }

    /// The address of one item, or `None` if it has not been synced.
    pub fn get(&self, item_id: &str) -> Option<&ItemAddress> {
        self.by_item.get(item_id)
    }

    /// The stored UIDVALIDITY of a folder, if the folder has been examined.
    pub fn uidvalidity(&self, folder: &str) -> Option<&str> {
        self.folders
            .get(folder)
            .and_then(|state| state.meta.uidvalidity.as_deref())
    }

    /// The stored UIDNEXT of a folder, if the server reported one.
    pub fn uidnext(&self, folder: &str) -> Option<u64> {
        self.folders
            .get(folder)
            .and_then(|state| state.meta.uidnext)
    }

    /// The item id at a UID in a folder, for reconcile.
    pub fn item_for_uid(&self, folder: &str, uid: u64) -> Option<&str> {
        self.folders
            .get(folder)
            .and_then(|state| state.by_uid.get(&uid).map(String::as_str))
    }

    /// The set of UIDs this tree currently knows for a folder.
    pub fn folder_uids(&self, folder: &str) -> HashSet<u64> {
        self.folders
            .get(folder)
            .map(|state| state.by_uid.keys().copied().collect())
            .unwrap_or_default()
    }

    /// Number of items in the tree.
    pub fn len(&self) -> usize {
        self.by_item.len()
    }

    /// Whether the tree holds no items.
    pub fn is_empty(&self) -> bool {
        self.by_item.is_empty()
    }

    /// Replaces the whole tree with one snapshot: every item's address plus the
    /// examined folders and their metadata.
    pub fn replace_all<I>(&mut self, items: I, folders: HashMap<String, FolderMeta>)
    where
        I: IntoIterator<Item = (String, ItemAddress)>,
    {
        let mut by_item = HashMap::new();
        let mut by_folder: HashMap<String, FolderState> = folders
            .into_iter()
            .map(|(folder, meta)| {
                (
                    folder,
                    FolderState {
                        meta,
                        by_uid: HashMap::new(),
                    },
                )
            })
            .collect();
        for (item_id, address) in items {
            by_folder
                .entry(address.folder.clone())
                .or_default()
                .by_uid
                .insert(address.uid, item_id.clone());
            by_item.insert(item_id, address);
        }
        self.by_item = by_item;
        self.folders = by_folder;
    }

    /// Replaces one folder's subtree after a UIDVALIDITY change forced a
    /// re-scan of that folder. Items that used to live in this folder but are
    /// absent from `items` are dropped.
    pub fn rebuild_folder<I>(&mut self, folder: &str, meta: FolderMeta, items: I)
    where
        I: IntoIterator<Item = (u64, String, Vec<String>)>,
    {
        self.by_item.retain(|_, address| address.folder != folder);
        let mut by_uid = HashMap::new();
        for (uid, item_id, flags) in items {
            by_uid.insert(uid, item_id.clone());
            self.by_item.insert(
                item_id,
                ItemAddress {
                    folder: folder.to_string(),
                    uid,
                    flags,
                },
            );
        }
        self.folders
            .insert(folder.to_string(), FolderState { meta, by_uid });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn address(folder: &str, uid: u64) -> ItemAddress {
        ItemAddress {
            folder: folder.to_string(),
            uid,
            flags: vec!["\\Seen".to_string()],
        }
    }

    #[test]
    fn replace_all_builds_both_index_views() {
        let mut tree = AddressTree::new();
        let mut folders = HashMap::new();
        folders.insert(
            "INBOX".to_string(),
            FolderMeta {
                uidvalidity: Some("1".to_string()),
                uidnext: Some(4),
            },
        );
        folders.insert(
            "Archive".to_string(),
            FolderMeta {
                uidvalidity: Some("7".to_string()),
                uidnext: Some(10),
            },
        );

        tree.replace_all(
            vec![
                ("a".to_string(), address("INBOX", 3)),
                ("b".to_string(), address("Archive", 9)),
            ],
            folders,
        );

        assert_eq!(tree.get("a"), Some(&address("INBOX", 3)));
        assert_eq!(tree.get("b"), Some(&address("Archive", 9)));
        assert_eq!(tree.get("missing"), None);
        assert_eq!(tree.uidvalidity("INBOX"), Some("1"));
        assert_eq!(tree.uidvalidity("Archive"), Some("7"));
        assert_eq!(tree.uidnext("INBOX"), Some(4));
        assert_eq!(tree.uidnext("Archive"), Some(10));
        assert_eq!(tree.item_for_uid("INBOX", 3), Some("a"));
        assert_eq!(tree.item_for_uid("Archive", 9), Some("b"));
        assert_eq!(tree.item_for_uid("INBOX", 9), None);
        assert_eq!(tree.folder_uids("INBOX"), [3].into_iter().collect());
        assert_eq!(tree.len(), 2);
    }

    #[test]
    fn rebuild_folder_drops_stale_entries_and_keeps_others() {
        let mut tree = AddressTree::new();
        let mut folders = HashMap::new();
        folders.insert(
            "INBOX".to_string(),
            FolderMeta {
                uidvalidity: Some("1".to_string()),
                uidnext: None,
            },
        );
        folders.insert(
            "Archive".to_string(),
            FolderMeta {
                uidvalidity: Some("7".to_string()),
                uidnext: None,
            },
        );
        tree.replace_all(
            vec![
                ("a".to_string(), address("INBOX", 3)),
                ("b".to_string(), address("Archive", 9)),
            ],
            folders,
        );

        // INBOX is renumbered: uid 3 becomes uid 30 for item "a".
        tree.rebuild_folder(
            "INBOX",
            FolderMeta {
                uidvalidity: Some("2".to_string()),
                uidnext: Some(31),
            },
            vec![(30, "a".to_string(), vec!["\\Seen".to_string()])],
        );

        assert_eq!(tree.get("a"), Some(&address("INBOX", 30)));
        assert_eq!(tree.item_for_uid("INBOX", 30), Some("a"));
        assert_eq!(tree.item_for_uid("INBOX", 3), None, "old UID is dropped");
        assert_eq!(tree.uidvalidity("INBOX"), Some("2"));
        assert_eq!(tree.uidnext("INBOX"), Some(31));
        // Archive is untouched.
        assert_eq!(tree.get("b"), Some(&address("Archive", 9)));
        assert_eq!(tree.len(), 2);
    }
}
