//! Byte-budgeted LRU cache for decoded CPU frames.
//!
//! A plain entry-count LRU is not enough: one 100 MP photo is ~400 MB while a
//! 320 px preview is ~0.4 MB. Eviction therefore tracks total pixel bytes.

use std::hash::Hash;
use std::num::NonZeroUsize;
use std::sync::Arc;

use lru::LruCache;

use crate::formats::DecodedFrame;

/// An LRU cache bounded by both total byte size and entry count.
pub struct ByteLru<K: Hash + Eq> {
    cache: LruCache<K, Arc<DecodedFrame>>,
    total_bytes: usize,
    max_bytes: usize,
}

impl<K: Hash + Eq> ByteLru<K> {
    pub fn new(max_bytes: usize, max_entries: usize) -> Self {
        let entries = NonZeroUsize::new(max_entries.max(1)).expect("max_entries >= 1");
        Self {
            cache: LruCache::new(entries),
            total_bytes: 0,
            max_bytes,
        }
    }

    pub fn with_default_budget() -> Self {
        Self::new(512 * 1024 * 1024, 64)
    }

    pub fn max_bytes(&self) -> usize {
        self.max_bytes
    }

    pub fn total_bytes(&self) -> usize {
        self.total_bytes
    }

    pub fn len(&self) -> usize {
        self.cache.len()
    }

    pub fn is_empty(&self) -> bool {
        self.cache.is_empty()
    }

    /// Inserts a frame, refreshing recency if the key already exists, then
    /// evicts least-recently-used entries until the byte budget is respected.
    /// Returns the evicted entries so callers can free GPU resources.
    pub fn insert(&mut self, key: K, value: Arc<DecodedFrame>) -> Vec<(K, Arc<DecodedFrame>)> {
        let new_size = value.footprint();
        // `push` returns the replaced entry *or* the entry evicted because the
        // entry-count capacity was reached, keeping byte accounting honest.
        if let Some((_, old)) = self.cache.push(key, Arc::clone(&value)) {
            self.total_bytes = self.total_bytes.saturating_sub(old.footprint());
        }
        self.total_bytes = self.total_bytes.saturating_add(new_size);

        let mut evicted = Vec::new();
        while self.total_bytes > self.max_bytes {
            let Some((key, frame)) = self.cache.pop_lru() else {
                break;
            };
            self.total_bytes = self.total_bytes.saturating_sub(frame.footprint());
            evicted.push((key, frame));
        }
        evicted
    }

    /// Looks up a frame and marks it most-recently-used.
    pub fn get(&mut self, key: &K) -> Option<Arc<DecodedFrame>> {
        self.cache.get(key).cloned()
    }

    /// Looks up without changing recency (useful for speculative prefetch).
    pub fn peek(&self, key: &K) -> Option<&Arc<DecodedFrame>> {
        self.cache.peek(key)
    }

    pub fn contains(&self, key: &K) -> bool {
        self.cache.contains(key)
    }

    pub fn remove(&mut self, key: &K) -> Option<Arc<DecodedFrame>> {
        let removed = self.cache.pop(key);
        if let Some(frame) = &removed {
            self.total_bytes = self.total_bytes.saturating_sub(frame.footprint());
        }
        removed
    }

    pub fn clear(&mut self) {
        self.cache.clear();
        self.total_bytes = 0;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::image_buf::ImageBuf;

    fn frame(w: u32, h: u32) -> Arc<DecodedFrame> {
        let img = ImageBuf::from_rgba8(w, h, vec![0; (w * h * 4) as usize]).unwrap();
        Arc::new(DecodedFrame {
            width: w,
            height: h,
            pixels_rgba8: img.into_rgba8(),
            is_preview: false,
            orientation: 1,
            icc_applied: false,
            source_width: w,
            source_height: h,
        })
    }

    #[test]
    fn evicts_by_total_bytes_not_entry_count() {
        let mut cache = ByteLru::new(100, 16);
        cache.insert("a", frame(3, 3)); // 36 bytes
        cache.insert("b", frame(3, 3)); // 72
        assert_eq!(cache.len(), 2);
        cache.insert("c", frame(3, 3)); // 108 > 100 -> evict "a"
        assert_eq!(cache.len(), 2);
        assert!(!cache.contains(&"a"));
        assert!(cache.contains(&"b"));
        assert!(cache.contains(&"c"));
    }

    #[test]
    fn get_refreshes_recency() {
        let mut cache = ByteLru::new(100, 16);
        cache.insert("a", frame(3, 3));
        cache.insert("b", frame(3, 3));
        cache.get(&"a");
        cache.insert("c", frame(3, 3));
        assert!(cache.contains(&"a"));
        assert!(!cache.contains(&"b"));
    }

    #[test]
    fn replacing_updates_byte_accounting() {
        let mut cache = ByteLru::new(1000, 16);
        cache.insert("a", frame(2, 2));
        cache.insert("a", frame(4, 4));
        assert_eq!(cache.len(), 1);
        assert_eq!(cache.total_bytes(), 64);
    }

    #[test]
    fn oversized_frame_is_not_retained_forever() {
        let mut cache = ByteLru::new(64, 16);
        cache.insert("huge", frame(10, 10)); // 400 bytes
        assert_eq!(cache.len(), 0);
        assert_eq!(cache.total_bytes(), 0);
    }
}
