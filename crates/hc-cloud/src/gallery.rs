//! Cloud Gallery metadata model & decoded-byte-budgeted LRU thumbnail cache.

use std::collections::{BTreeMap, VecDeque};

use serde::{Deserialize, Serialize};

pub mod catalog;
pub mod reader;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum MediaKind {
    Photo,
    Video,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GalleryItem {
    pub id: String,
    pub kind: MediaKind,
    pub date_group: String,
    pub duration_secs: Option<u32>,
    pub width: u32,
    pub height: u32,
    pub encrypted: bool,
}

/// LRU thumbnail cache billed strictly by decoded byte count (never item count alone).
pub struct ByteBudgetThumbCache {
    max_bytes: usize,
    used_bytes: usize,
    entries: BTreeMap<String, Vec<u8>>,
    order: VecDeque<String>,
}

impl ByteBudgetThumbCache {
    pub fn new(max_bytes: usize) -> Self {
        Self {
            max_bytes,
            used_bytes: 0,
            entries: BTreeMap::new(),
            order: VecDeque::new(),
        }
    }

    pub fn used_bytes(&self) -> usize {
        self.used_bytes
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    fn remove(&mut self, key: &str) {
        if let Some(old) = self.entries.remove(key) {
            self.used_bytes = self.used_bytes.saturating_sub(old.len());
            self.order.retain(|k| k != key);
        }
    }

    pub fn insert(&mut self, key: String, decoded_bgra: Vec<u8>) {
        if decoded_bgra.is_empty() || decoded_bgra.len() > self.max_bytes {
            return;
        }
        self.remove(&key);
        while self.used_bytes.saturating_add(decoded_bgra.len()) > self.max_bytes {
            let Some(evict_key) = self.order.pop_front() else {
                break;
            };
            if let Some(evicted) = self.entries.remove(&evict_key) {
                self.used_bytes = self.used_bytes.saturating_sub(evicted.len());
            }
        }
        self.used_bytes += decoded_bgra.len();
        self.order.push_back(key.clone());
        self.entries.insert(key, decoded_bgra);
    }

    pub fn get(&mut self, key: &str) -> Option<&[u8]> {
        if self.entries.contains_key(key) {
            self.order.retain(|k| k != key);
            self.order.push_back(key.to_string());
        }
        self.entries.get(key).map(Vec::as_slice)
    }

    pub fn clear(&mut self) {
        self.entries.clear();
        self.order.clear();
        self.used_bytes = 0;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn thumb_cache_enforces_decoded_byte_budget_and_lru() {
        let mut cache = ByteBudgetThumbCache::new(100);
        cache.insert("a".into(), vec![1; 40]);
        cache.insert("b".into(), vec![2; 40]);
        let _ = cache.get("a"); // touch a so b is LRU
        cache.insert("c".into(), vec![3; 40]); // evicts b
        assert!(cache.get("b").is_none());
        assert!(cache.get("a").is_some());
        assert!(cache.get("c").is_some());
        assert_eq!(cache.used_bytes(), 80);
        cache.clear();
        assert_eq!(cache.used_bytes(), 0);
    }
}
