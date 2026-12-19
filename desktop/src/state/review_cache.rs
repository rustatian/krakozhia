use std::collections::{HashMap, VecDeque};
use std::hash::Hash;

use crate::ui::code_diff::DiffDocument;

const DEFAULT_CACHE_CAPACITY: usize = 32;

/// Bounded least-recently-used cache with non-mutating `peek` and resizable capacity.
pub struct BoundedLru<K, V> {
    capacity: usize,
    order: VecDeque<K>,
    entries: HashMap<K, V>,
}

impl<K: Eq + Hash + Clone, V> BoundedLru<K, V> {
    /// Creates an empty LRU cache holding at least one entry up to `capacity`.
    pub fn new(capacity: usize) -> Self {
        Self {
            capacity: capacity.max(1),
            order: VecDeque::new(),
            entries: HashMap::new(),
        }
    }

    /// Returns the cached value without altering recency ordering.
    pub fn peek(&self, key: &K) -> Option<&V> {
        self.entries.get(key)
    }

    /// Returns the cached value and promotes `key` to most recently used.
    pub fn get(&mut self, key: &K) -> Option<&V> {
        if !self.entries.contains_key(key) {
            return None;
        }
        self.touch(key);
        self.entries.get(key)
    }

    /// Inserts or updates `key`, evicting the oldest entries while at capacity.
    pub fn insert(&mut self, key: K, value: V) {
        if self.entries.contains_key(&key) {
            self.touch(&key);
            self.entries.insert(key, value);
            return;
        }
        while self.entries.len() >= self.capacity {
            let Some(oldest) = self.order.pop_front() else {
                break;
            };
            self.entries.remove(&oldest);
        }
        self.order.push_back(key.clone());
        self.entries.insert(key, value);
    }

    /// Resizes capacity (`>= 1`), evicting the oldest entries if over the new bound.
    pub fn set_capacity(&mut self, capacity: usize) {
        self.capacity = capacity.max(1);
        while self.entries.len() > self.capacity {
            let Some(oldest) = self.order.pop_front() else {
                break;
            };
            self.entries.remove(&oldest);
        }
    }

    /// Retains only entries whose keys satisfy `keep`.
    pub fn retain(&mut self, mut keep: impl FnMut(&K) -> bool) {
        self.entries.retain(|k, _| keep(k));
        let entries = &self.entries;
        self.order.retain(|k| entries.contains_key(k));
    }

    /// Returns the active capacity limit.
    pub fn capacity(&self) -> usize {
        self.capacity
    }

    /// Returns the number of cached entries.
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    /// Returns true when the cache holds no entries.
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    fn touch(&mut self, key: &K) {
        self.order.retain(|item| item != key);
        self.order.push_back(key.clone());
    }
}

/// Key identifying a cached revision file or inter-revision compare diff.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum ReviewFileCacheKey {
    RevisionFile {
        review_id: String,
        file_id: i64,
    },
    CompareFile {
        review_id: String,
        base_revision: i32,
        head_revision: i32,
        path: String,
    },
}

impl ReviewFileCacheKey {
    fn review_id(&self) -> &str {
        match self {
            Self::RevisionFile { review_id, .. } | Self::CompareFile { review_id, .. } => review_id,
        }
    }
}

/// Cached diff and raw text payload stored in `ReviewFileCache`.
#[derive(Clone)]
pub struct CachedFileEntry {
    pub diff: Option<DiffDocument>,
    pub hunk_count: usize,
    pub omitted_reason: String,
    pub before_content: String,
    pub after_content: String,
}

/// Bounded LRU cache for lazy-loaded pre-built review file diffs.
pub struct ReviewFileCache {
    base_capacity: usize,
    lru: BoundedLru<ReviewFileCacheKey, CachedFileEntry>,
}

impl Default for ReviewFileCache {
    fn default() -> Self {
        Self::new(DEFAULT_CACHE_CAPACITY)
    }
}

impl ReviewFileCache {
    /// Creates an LRU file cache with default capacity `capacity.max(1)`.
    pub fn new(capacity: usize) -> Self {
        let base_capacity = capacity.max(1);
        Self {
            base_capacity,
            lru: BoundedLru::new(base_capacity),
        }
    }

    /// Returns the cached entry if present without changing recency order.
    pub fn peek(&self, key: &ReviewFileCacheKey) -> Option<&CachedFileEntry> {
        self.lru.peek(key)
    }

    /// Returns the cached entry if present and marks it most recently used.
    pub fn get(&mut self, key: &ReviewFileCacheKey) -> Option<&CachedFileEntry> {
        self.lru.get(key)
    }

    /// Inserts or updates a file entry, evicting the least recently used entry when full.
    pub fn insert(&mut self, key: ReviewFileCacheKey, value: CachedFileEntry) {
        self.lru.insert(key, value);
    }

    /// Expands cache capacity monotonically so `min_capacity` active entries do not thrash.
    pub fn ensure_min_capacity(&mut self, min_capacity: usize) {
        let target = self
            .lru
            .capacity()
            .max(self.base_capacity)
            .max(min_capacity);
        self.lru.set_capacity(target);
    }

    /// Restores capacity to the base limit, evicting excess oldest entries.
    pub fn restore_default_capacity(&mut self) {
        self.lru.set_capacity(self.base_capacity);
    }

    /// Drops all cached file entries belonging to `review_id`.
    pub fn clear_review(&mut self, review_id: &str) {
        self.lru.retain(|k| k.review_id() != review_id);
    }

    /// Returns the active capacity limit.
    pub fn capacity(&self) -> usize {
        self.lru.capacity()
    }

    /// Returns the number of cached entries.
    pub fn len(&self) -> usize {
        self.lru.len()
    }

    /// Returns true when the cache holds no entries.
    pub fn is_empty(&self) -> bool {
        self.lru.is_empty()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_entry(path: &str, before: &str, after: &str) -> CachedFileEntry {
        use crate::ui::code_diff::DiffFileStatus;

        CachedFileEntry {
            diff: Some(DiffDocument::from_snapshots(
                path,
                None,
                DiffFileStatus::Modified,
                "rust",
                before,
                after,
            )),
            hunk_count: 1,
            omitted_reason: String::new(),
            before_content: before.to_string(),
            after_content: after.to_string(),
        }
    }

    #[test]
    fn bounded_lru_peek_resize_and_retain() {
        let mut lru = BoundedLru::new(0);
        lru.insert("k1", 1);
        lru.insert("k2", 2);
        assert_eq!(lru.len(), 1);
        assert_eq!(lru.peek(&"k1"), None);
        assert_eq!(lru.peek(&"k2"), Some(&2));

        let mut resized = BoundedLru::new(3);
        resized.insert("a", 1);
        resized.insert("b", 2);
        resized.insert("c", 3);
        // Peek does not promote "a"; "a" remains oldest.
        assert_eq!(resized.peek(&"a"), Some(&1));
        resized.set_capacity(2);
        assert_eq!(resized.len(), 2);
        assert_eq!(resized.peek(&"a"), None);
        assert_eq!(resized.peek(&"b"), Some(&2));
        assert_eq!(resized.peek(&"c"), Some(&3));

        // get("b") promotes "b" so "c" is evicted when shrinking to 1.
        assert_eq!(resized.get(&"b"), Some(&2));
        resized.set_capacity(1);
        assert_eq!(resized.peek(&"b"), Some(&2));
        assert_eq!(resized.peek(&"c"), None);

        resized.retain(|k| *k != "b");
        assert!(resized.is_empty());
    }

    #[test]
    fn review_file_cache_lru_eviction_promotion_and_capacity_resizing() {
        let mut cache = ReviewFileCache::new(2);
        assert!(cache.is_empty());
        let k1 = ReviewFileCacheKey::RevisionFile {
            review_id: "rev_1".to_string(),
            file_id: 1,
        };
        let k2 = ReviewFileCacheKey::RevisionFile {
            review_id: "rev_1".to_string(),
            file_id: 2,
        };
        let k3 = ReviewFileCacheKey::CompareFile {
            review_id: "rev_2".to_string(),
            base_revision: 1,
            head_revision: 2,
            path: "a.rs".to_string(),
        };

        cache.insert(k1.clone(), sample_entry("a.rs", "old1", "new1"));
        cache.insert(k2.clone(), sample_entry("b.rs", "old2", "new2"));
        assert!(!cache.is_empty());
        assert_eq!(cache.len(), 2);

        // Updating k1 promotes it so k2 becomes the least recently used entry.
        cache.insert(k1.clone(), sample_entry("a.rs", "old1b", "new1b"));
        assert_eq!(
            cache.peek(&k1).map(|e| e.after_content.as_str()),
            Some("new1b")
        );

        cache.insert(k3.clone(), sample_entry("c.rs", "old3", "new3"));
        assert_eq!(cache.len(), 2);
        assert_eq!(
            cache.get(&k1).map(|e| e.before_content.as_str()),
            Some("old1b")
        );
        assert!(cache.get(&k1).and_then(|e| e.diff.as_ref()).is_some());
        assert!(cache.get(&k2).is_none());
        assert!(cache.get(&k3).is_some());

        // Temporary stream expansion grows monotonically and ignores smaller targets until restore.
        cache.ensure_min_capacity(4);
        cache.ensure_min_capacity(3);
        cache.insert(k2.clone(), sample_entry("b.rs", "old2", "new2"));
        let k4 = ReviewFileCacheKey::RevisionFile {
            review_id: "rev_1".to_string(),
            file_id: 4,
        };
        cache.insert(k4.clone(), sample_entry("d.rs", "old4", "new4"));
        assert_eq!(cache.len(), 4);
        assert!(cache.peek(&k1).is_some());
        assert!(cache.peek(&k3).is_some());

        // Clear rev_2 while rev_1 and rev_2 entries are both still cached.
        cache.clear_review("rev_2");
        assert!(cache.peek(&k3).is_none());
        assert_eq!(cache.len(), 3);
        assert!(cache.peek(&k1).is_some());
        assert!(cache.peek(&k2).is_some());
        assert!(cache.peek(&k4).is_some());

        cache.restore_default_capacity();
        assert_eq!(cache.len(), 2);
        assert!(cache.peek(&k1).is_none());
        assert!(cache.peek(&k2).is_some());
        assert!(cache.peek(&k4).is_some());

        cache.clear_review("rev_1");
        assert!(cache.is_empty());
    }
}
