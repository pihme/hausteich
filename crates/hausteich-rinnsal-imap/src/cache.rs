//! Bounded LRU cache of original message bodies, keyed by item id.
//!
//! The address tree stores only where items live; message content lives here,
//! in a small LRU cache bounded by both entry count and total bytes. A repeated
//! fetch of the same original is served from this cache without re-reading the
//! mailbox. Each entry records the (folder, uid) it was stored under, so the
//! caller can validate it against the address tree before serving it.

use std::collections::{HashMap, VecDeque};
use std::sync::Arc;

/// One cached body plus the address it was fetched from.
#[derive(Debug, Clone)]
struct CacheEntry {
    folder: String,
    uid: u64,
    body: Arc<Vec<u8>>,
    /// Set for an attachment original. A mailbox message leaves this empty;
    /// its media type is always `message/rfc822`.
    media_type: Option<String>,
}

/// A bounded LRU cache of original bodies keyed by item id.
#[derive(Debug, Clone)]
pub struct ContentCache {
    entries: HashMap<String, CacheEntry>,
    order: VecDeque<String>,
    max_entries: usize,
    max_bytes: usize,
    total_bytes: usize,
}

impl ContentCache {
    /// An empty cache that evicts the least-recently-used entry beyond
    /// `max_entries` entries or `max_bytes` bytes in total.
    pub fn new(max_entries: usize, max_bytes: usize) -> Self {
        Self {
            entries: HashMap::new(),
            order: VecDeque::new(),
            max_entries,
            max_bytes,
            total_bytes: 0,
        }
    }

    /// Returns a cached body, marking it most-recently-used, or `None`.
    pub fn get(&mut self, key: &str) -> Option<Arc<Vec<u8>>> {
        if !self.entries.contains_key(key) {
            return None;
        }
        if let Some(position) = self.order.iter().position(|entry| entry == key) {
            self.order.remove(position);
        }
        self.order.push_back(key.to_string());
        self.entries.get(key).map(|entry| Arc::clone(&entry.body))
    }

    /// The (folder, uid) a cached body was stored under, or `None` if the key
    /// is not cached. Does not touch recency.
    pub fn cached_address(&self, key: &str) -> Option<(String, u64)> {
        self.entries
            .get(key)
            .map(|entry| (entry.folder.clone(), entry.uid))
    }

    /// The cached body when it was stored for `folder` and `uid`, marking it
    /// most-recently-used. A body stored for a different address is dropped.
    /// The media type is set only for an attachment original.
    pub fn get_at(
        &mut self,
        key: &str,
        folder: &str,
        uid: u64,
    ) -> Option<(Arc<Vec<u8>>, Option<String>)> {
        match self.cached_address(key) {
            Some((cached_folder, cached_uid)) if cached_folder == folder && cached_uid == uid => {
                let media_type = self
                    .entries
                    .get(key)
                    .and_then(|entry| entry.media_type.clone());
                self.get(key).map(|body| (body, media_type))
            }
            Some(_) => {
                self.invalidate(key);
                None
            }
            None => None,
        }
    }

    /// Inserts a body under its address, evicting least-recently-used entries
    /// until it fits within both bounds. A body larger than the byte bound on
    /// its own is never cached.
    pub fn insert(&mut self, key: String, folder: String, uid: u64, body: Arc<Vec<u8>>) {
        self.insert_entry(key, folder, uid, body, None);
    }

    /// Inserts an attachment original, remembering the media type beside the bytes.
    pub fn insert_with_media_type(
        &mut self,
        key: String,
        folder: String,
        uid: u64,
        body: Arc<Vec<u8>>,
        media_type: String,
    ) {
        self.insert_entry(key, folder, uid, body, Some(media_type));
    }

    fn insert_entry(
        &mut self,
        key: String,
        folder: String,
        uid: u64,
        body: Arc<Vec<u8>>,
        media_type: Option<String>,
    ) {
        if self.max_entries == 0 || body.len() > self.max_bytes {
            return;
        }
        if let Some(existing) = self.entries.get(&key) {
            self.total_bytes = self.total_bytes.saturating_sub(existing.body.len());
            self.entries.insert(
                key.clone(),
                CacheEntry {
                    folder,
                    uid,
                    body: Arc::clone(&body),
                    media_type,
                },
            );
            self.total_bytes += body.len();
            if let Some(position) = self.order.iter().position(|entry| *entry == key) {
                self.order.remove(position);
            }
            self.order.push_back(key);
            return;
        }
        while self.entries.len() >= self.max_entries
            || self.total_bytes + body.len() > self.max_bytes
        {
            let Some(evicted) = self.order.pop_front() else {
                break;
            };
            if let Some(entry) = self.entries.remove(&evicted) {
                self.total_bytes = self.total_bytes.saturating_sub(entry.body.len());
            }
        }
        self.entries.insert(
            key.clone(),
            CacheEntry {
                folder,
                uid,
                body: Arc::clone(&body),
                media_type,
            },
        );
        self.total_bytes += body.len();
        self.order.push_back(key);
    }

    /// Number of cached bodies.
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    /// Whether the cache holds no bodies.
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// Total bytes of cached bodies.
    pub fn total_bytes(&self) -> usize {
        self.total_bytes
    }

    /// Drops a cached body, if present.
    pub fn invalidate(&mut self, key: &str) {
        if let Some(entry) = self.entries.remove(key) {
            self.total_bytes = self.total_bytes.saturating_sub(entry.body.len());
        }
        if let Some(position) = self.order.iter().position(|entry| entry == key) {
            self.order.remove(position);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cached(value: &str) -> Arc<Vec<u8>> {
        Arc::new(value.as_bytes().to_vec())
    }

    #[test]
    fn get_returns_most_recently_used_and_marks_recency() {
        let mut cache = ContentCache::new(2, 1024);
        cache.insert("a".to_string(), "INBOX".to_string(), 1, cached("one"));
        cache.insert("b".to_string(), "INBOX".to_string(), 2, cached("two"));

        // Touching "a" makes "b" the least-recently-used.
        assert_eq!(
            cache.get("a").as_deref().map(Vec::as_slice),
            Some(b"one".as_slice())
        );
        cache.insert("c".to_string(), "INBOX".to_string(), 3, cached("three"));

        assert_eq!(
            cache.get("a").as_deref().map(Vec::as_slice),
            Some(b"one".as_slice())
        );
        assert_eq!(cache.get("b"), None, "least-recently-used entry is evicted");
        assert_eq!(
            cache.get("c").as_deref().map(Vec::as_slice),
            Some(b"three".as_slice())
        );
        assert_eq!(cache.len(), 2);
    }

    #[test]
    fn cached_address_records_the_address_without_touching_recency() {
        let mut cache = ContentCache::new(2, 1024);
        cache.insert("a".to_string(), "INBOX".to_string(), 1, cached("one"));
        cache.insert("b".to_string(), "Archive".to_string(), 9, cached("two"));

        assert_eq!(cache.cached_address("a"), Some(("INBOX".to_string(), 1)));
        assert_eq!(cache.cached_address("b"), Some(("Archive".to_string(), 9)));
        assert_eq!(cache.cached_address("missing"), None);
        assert_eq!(cache.len(), 2);
    }

    #[test]
    fn reinserting_an_existing_key_does_not_grow_the_cache() {
        let mut cache = ContentCache::new(1, 1024);
        cache.insert("a".to_string(), "INBOX".to_string(), 1, cached("one"));
        cache.insert("a".to_string(), "INBOX".to_string(), 1, cached("two"));
        assert_eq!(cache.len(), 1);
        assert_eq!(
            cache.get("a").as_deref().map(Vec::as_slice),
            Some(b"two".as_slice())
        );
    }

    #[test]
    fn byte_bound_evicts_entries_even_when_the_count_bound_is_not_reached() {
        // Two entries whose bodies together exceed the byte bound: the first
        // inserted entry is evicted when the second arrives.
        let mut cache = ContentCache::new(10, 8);
        cache.insert("a".to_string(), "INBOX".to_string(), 1, cached("12345"));
        cache.insert("b".to_string(), "INBOX".to_string(), 2, cached("67890"));

        assert_eq!(cache.len(), 1);
        assert!(cache.total_bytes() <= 8, "byte bound is respected");
        assert_eq!(cache.get("a"), None, "least-recently-used entry is evicted");
        assert_eq!(
            cache.get("b").as_deref().map(Vec::as_slice),
            Some(b"67890".as_slice())
        );
    }

    #[test]
    fn a_body_larger_than_the_byte_bound_is_never_cached() {
        let mut cache = ContentCache::new(10, 4);
        cache.insert("a".to_string(), "INBOX".to_string(), 1, cached("12345"));
        assert_eq!(cache.len(), 0);
        assert_eq!(cache.get("a"), None);
    }

    #[test]
    fn zero_capacity_caches_nothing() {
        let mut cache = ContentCache::new(0, 1024);
        cache.insert("a".to_string(), "INBOX".to_string(), 1, cached("one"));
        assert_eq!(cache.len(), 0);
        assert!(cache.is_empty());
        assert_eq!(cache.get("a"), None);
    }

    #[test]
    fn invalidate_releases_bytes() {
        let mut cache = ContentCache::new(10, 1024);
        cache.insert("a".to_string(), "INBOX".to_string(), 1, cached("one"));
        assert_eq!(cache.total_bytes(), 3);
        cache.invalidate("a");
        assert_eq!(cache.total_bytes(), 0);
        assert!(cache.is_empty());
    }
}
