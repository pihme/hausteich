//! In-memory tree of item addresses (not content) for the IMAP Rinnsal.
//!
//! While the Rinnsal runs it keeps, per synced mailbox, a record of where each
//! mailbox message lives: the folder and its UID. It holds neither flags nor
//! message bodies, so its size scales with the number of messages, not their
//! size, and a flag change is never cached here. Two index views over the same
//! nodes answer the two questions the fetch and reconcile paths ask:
//!
//! - global `item id -> address` for the O(1) original lookup;
//! - per-folder `uid -> item id` for reconcile after a UIDVALIDITY change.
//!
//! Beside those nodes, each attachment item records the path of part names from
//! its mailbox message down to the item. That path is names only: no attachment
//! bytes and no flags, and the UID index stays one mailbox message per UID.

use std::collections::{HashMap, HashSet};

/// Where one synced item lives in its mailbox.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ItemAddress {
    pub folder: String,
    pub uid: u64,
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

/// Where one attachment item sits inside its mailbox message.
///
/// Names only: the mailbox message's id, that message's folder and UID, and
/// the part names from the message down to the item. No bytes and no flags.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AttachmentPlace {
    pub root_id: String,
    pub folder: String,
    pub uid: u64,
    /// One name per level: a file, then an archive member or a forwarded
    /// message's child.
    pub path: Vec<String>,
}

/// In-memory tree of item addresses. Holds no message content.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AddressTree {
    by_item: HashMap<String, ItemAddress>,
    folders: HashMap<String, FolderState>,
    /// Attachment item id -> place. Not part of either UID index.
    places: HashMap<String, AttachmentPlace>,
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

    /// The recorded place of one attachment item, or `None` when sync did not
    /// keep one.
    pub fn attachment_place(&self, item_id: &str) -> Option<&AttachmentPlace> {
        self.places.get(item_id)
    }

    /// Replaces the places recorded for one mailbox message.
    ///
    /// The UID index is left alone: these are not mailbox messages, and a
    /// message still occupies one UID.
    pub fn record_attachment_places<I>(&mut self, root_id: &str, folder: &str, uid: u64, places: I)
    where
        I: IntoIterator<Item = (String, Vec<String>)>,
    {
        self.places.retain(|_, place| place.root_id != root_id);
        for (item_id, path) in places {
            self.places.insert(
                item_id,
                AttachmentPlace {
                    root_id: root_id.to_string(),
                    folder: folder.to_string(),
                    uid,
                    path,
                },
            );
        }
    }

    /// Replaces the whole tree with one snapshot: every mailbox message's
    /// address plus the examined folders and their metadata.
    ///
    /// Attachment places are not part of that snapshot. A place whose mailbox
    /// message is still present keeps its path. The same folder and UID keep
    /// the place as recorded. A new folder or UID keeps the path too: a
    /// re-plan has already stored fresh places at the new address, so a place
    /// that still carries the old address was not re-read, and the path stays.
    /// A place whose mailbox message left the tree is dropped.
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
        let mut kept = HashMap::new();
        for (item_id, mut place) in std::mem::take(&mut self.places) {
            match by_item.get(&place.root_id) {
                Some(address) if address.folder == place.folder && address.uid == place.uid => {
                    kept.insert(item_id, place);
                }
                Some(address) => {
                    place.folder = address.folder.clone();
                    place.uid = address.uid;
                    kept.insert(item_id, place);
                }
                None => {}
            }
        }
        self.places = kept;
        self.by_item = by_item;
        self.folders = by_folder;
    }

    /// Replaces one folder's subtree after a UIDVALIDITY change forced a
    /// re-scan of that folder. Items that used to live in this folder but are
    /// absent from `items` are dropped.
    pub fn rebuild_folder<I>(&mut self, folder: &str, meta: FolderMeta, items: I)
    where
        I: IntoIterator<Item = (u64, String)>,
    {
        self.by_item.retain(|_, address| address.folder != folder);
        let mut by_uid = HashMap::new();
        for (uid, item_id) in items {
            by_uid.insert(uid, item_id.clone());
            self.by_item.insert(
                item_id,
                ItemAddress {
                    folder: folder.to_string(),
                    uid,
                },
            );
        }
        self.folders
            .insert(folder.to_string(), FolderState { meta, by_uid });
        // A place follows its mailbox message. One whose message left this
        // rebuild is dropped. The UID index is still only mailbox messages.
        self.places
            .retain(|_, place| self.by_item.contains_key(&place.root_id));
        for place in self.places.values_mut() {
            if let Some(address) = self.by_item.get(&place.root_id) {
                place.folder = address.folder.clone();
                place.uid = address.uid;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn address(folder: &str, uid: u64) -> ItemAddress {
        ItemAddress {
            folder: folder.to_string(),
            uid,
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
            vec![(30, "a".to_string())],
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

    #[test]
    fn rebuild_folder_follows_an_attachment_place_and_drops_a_departed_one() {
        let mut tree = AddressTree::new();
        let mut folders = HashMap::new();
        folders.insert("INBOX".to_string(), FolderMeta::default());
        folders.insert("Archive".to_string(), FolderMeta::default());
        tree.replace_all(
            vec![
                ("a".to_string(), address("INBOX", 3)),
                ("gone".to_string(), address("INBOX", 4)),
                ("b".to_string(), address("Archive", 9)),
            ],
            folders,
        );
        tree.record_attachment_places(
            "a",
            "INBOX",
            3,
            vec![("a~file".to_string(), vec!["notes.txt".to_string()])],
        );
        tree.record_attachment_places(
            "gone",
            "INBOX",
            4,
            vec![("gone~file".to_string(), vec!["old.txt".to_string()])],
        );
        tree.record_attachment_places(
            "b",
            "Archive",
            9,
            vec![("b~file".to_string(), vec!["keep.txt".to_string()])],
        );

        tree.rebuild_folder(
            "INBOX",
            FolderMeta {
                uidvalidity: Some("2".to_string()),
                uidnext: Some(31),
            },
            vec![(30, "a".to_string())],
        );

        let place = tree.attachment_place("a~file").expect("place followed");
        assert_eq!(place.uid, 30);
        assert_eq!(place.folder, "INBOX");
        assert_eq!(place.path, ["notes.txt"]);
        assert!(tree.attachment_place("gone~file").is_none());
        assert_eq!(
            tree.attachment_place("b~file").expect("other folder").uid,
            9
        );
        assert_eq!(tree.item_for_uid("INBOX", 30), Some("a"));
        assert_eq!(tree.len(), 2);
    }

    #[test]
    fn replace_all_keeps_attachment_places_beside_the_uid_index() {
        let mut tree = AddressTree::new();
        tree.record_attachment_places(
            "msg",
            "INBOX",
            3,
            vec![
                ("msg~file".to_string(), vec!["notes.txt".to_string()]),
                (
                    "msg~member".to_string(),
                    vec!["logs.tar".to_string(), "a.log".to_string()],
                ),
            ],
        );
        let mut folders = HashMap::new();
        folders.insert("INBOX".to_string(), FolderMeta::default());
        tree.replace_all(vec![("msg".to_string(), address("INBOX", 3))], folders);

        assert_eq!(tree.len(), 1, "the UID index is the mailbox message only");
        assert_eq!(tree.item_for_uid("INBOX", 3), Some("msg"));
        assert_eq!(tree.attachment_place("msg"), None);
        let file = tree.attachment_place("msg~file").expect("file place");
        assert_eq!(file.path, ["notes.txt"]);
        assert_eq!(file.uid, 3);
        assert_eq!(
            tree.attachment_place("msg~member").expect("member").path,
            ["logs.tar", "a.log"]
        );

        // The body was not re-read, and the message is now at UID 8.
        let mut folders = HashMap::new();
        folders.insert("INBOX".to_string(), FolderMeta::default());
        tree.replace_all(vec![("msg".to_string(), address("INBOX", 8))], folders);
        let file = tree
            .attachment_place("msg~file")
            .expect("place followed the UID");
        assert_eq!(file.uid, 8);
        assert_eq!(file.path, ["notes.txt"]);
        assert_eq!(tree.attachment_place("msg~member").expect("member").uid, 8);

        // A re-plan records the places that still exist, at the current address.
        tree.record_attachment_places(
            "msg",
            "INBOX",
            8,
            vec![("msg~file".to_string(), vec!["notes.txt".to_string()])],
        );
        let mut folders = HashMap::new();
        folders.insert("INBOX".to_string(), FolderMeta::default());
        tree.replace_all(vec![("msg".to_string(), address("INBOX", 8))], folders);
        assert!(tree.attachment_place("msg~member").is_none());
        assert!(tree.attachment_place("msg~file").is_some());

        // The mailbox message left the snapshot.
        tree.replace_all(Vec::<(String, ItemAddress)>::new(), HashMap::new());
        assert!(tree.attachment_place("msg~file").is_none());
        assert_eq!(tree.len(), 0);
    }
}
