//! Bounded LRU cache of original message bodies, keyed by item id.
//!
//! The address tree stores only where items live; message content lives here,
//! in a small LRU cache bounded by entry count. A repeated fetch of the same
//! original is served from this cache without re-reading the mailbox.

use std::collections::{HashMap, VecDeque};
use std::sync::Arc;

/// A bounded LRU cache of original bodies keyed by item id.
#[derive(Debug, Clone)]
pub struct ContentCache {
    entries: HashMap<String, Arc<Vec<u8>>>,
    order: VecDeque<String>,
    capacity: usize,
}

impl ContentCache {
    /// An empty cache that evicts the least-recently-used entry beyond
    /// `capacity` entries.
    pub fn new(capacity: usize) -> Self {
        Self {
            entries: HashMap::new(),
            order: VecDeque::new(),
            capacity,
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
        self.entries.get(key).cloned()
    }

    /// Inserts a body, evicting the least-recently-used entry when full.
    pub fn insert(&mut self, key: String, value: Arc<Vec<u8>>) {
        if self.capacity == 0 {
            return;
        }
        if self.entries.contains_key(&key) {
            self.entries.insert(key.clone(), value);
            if let Some(position) = self.order.iter().position(|entry| *entry == key) {
                self.order.remove(position);
            }
            self.order.push_back(key);
            return;
        }
        if self.entries.len() >= self.capacity {
            if let Some(evicted) = self.order.pop_front() {
                self.entries.remove(&evicted);
            }
        }
        self.entries.insert(key.clone(), value);
        self.order.push_back(key);
    }

    /// Number of cached bodies.
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    /// Drops a cached body, if present.
    pub fn invalidate(&mut self, key: &str) {
        self.entries.remove(key);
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
        let mut cache = ContentCache::new(2);
        cache.insert("a".to_string(), cached("one"));
        cache.insert("b".to_string(), cached("two"));

        // Touching "a" makes "b" the least-recently-used.
        assert_eq!(
            cache.get("a").as_deref().map(Vec::as_slice),
            Some(b"one".as_slice())
        );
        cache.insert("c".to_string(), cached("three"));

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
    fn reinserting_an_existing_key_does_not_grow_the_cache() {
        let mut cache = ContentCache::new(1);
        cache.insert("a".to_string(), cached("one"));
        cache.insert("a".to_string(), cached("two"));
        assert_eq!(cache.len(), 1);
        assert_eq!(
            cache.get("a").as_deref().map(Vec::as_slice),
            Some(b"two".as_slice())
        );
    }

    #[test]
    fn zero_capacity_caches_nothing() {
        let mut cache = ContentCache::new(0);
        cache.insert("a".to_string(), cached("one"));
        assert_eq!(cache.len(), 0);
        assert_eq!(cache.get("a"), None);
    }
}
