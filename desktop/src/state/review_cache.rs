use std::collections::{HashMap, VecDeque};

use crate::api::{CompareFileResult, ReviewFile};

const DEFAULT_CACHE_CAPACITY: usize = 32;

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

/// Cached payload stored in `ReviewFileCache`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CachedFileContent {
    Revision(ReviewFile),
    Compare(CompareFileResult),
}

/// Bounded LRU cache for lazy-loaded review file diffs.
pub struct ReviewFileCache {
    capacity: usize,
    order: VecDeque<ReviewFileCacheKey>,
    entries: HashMap<ReviewFileCacheKey, CachedFileContent>,
}

impl Default for ReviewFileCache {
    fn default() -> Self {
        Self::new(DEFAULT_CACHE_CAPACITY)
    }
}

impl ReviewFileCache {
    /// Creates an LRU file cache holding up to `capacity` entries (`>= 1`).
    pub fn new(capacity: usize) -> Self {
        Self {
            capacity: capacity.max(1),
            order: VecDeque::new(),
            entries: HashMap::new(),
        }
    }

    /// Returns the cached entry if present and marks it most recently used.
    pub fn get(&mut self, key: &ReviewFileCacheKey) -> Option<&CachedFileContent> {
        if !self.entries.contains_key(key) {
            return None;
        }
        self.touch(key);
        self.entries.get(key)
    }

    /// Inserts or updates a file entry, evicting the least recently used entry when full.
    pub fn insert(&mut self, key: ReviewFileCacheKey, value: CachedFileContent) {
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

    /// Removes one cached entry by key.
    pub fn remove(&mut self, key: &ReviewFileCacheKey) {
        if self.entries.remove(key).is_some() {
            self.order.retain(|item| item != key);
        }
    }

    /// Drops all cached file entries belonging to `review_id`.
    pub fn clear_review(&mut self, review_id: &str) {
        self.entries.retain(|k, _| k.review_id() != review_id);
        self.order.retain(|k| k.review_id() != review_id);
    }

    /// Returns the number of cached entries.
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    /// Returns true when the cache holds no entries.
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    fn touch(&mut self, key: &ReviewFileCacheKey) {
        self.order.retain(|item| item != key);
        self.order.push_back(key.clone());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_revision_file(id: i64, path: &str) -> ReviewFile {
        ReviewFile {
            id,
            review_id: "rev_1".to_string(),
            revision: 1,
            path: path.to_string(),
            ..Default::default()
        }
    }

    #[test]
    fn review_file_cache_lru_eviction_and_promotion() {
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

        cache.insert(
            k1.clone(),
            CachedFileContent::Revision(sample_revision_file(1, "a.rs")),
        );
        cache.insert(
            k2.clone(),
            CachedFileContent::Revision(sample_revision_file(2, "b.rs")),
        );
        assert!(!cache.is_empty());
        assert_eq!(cache.len(), 2);

        // Updating k1 promotes it so k2 becomes the least recently used entry.
        cache.insert(
            k1.clone(),
            CachedFileContent::Revision(sample_revision_file(1, "a-updated.rs")),
        );

        cache.insert(
            k3.clone(),
            CachedFileContent::Compare(CompareFileResult {
                path: "a.rs".to_string(),
                ..Default::default()
            }),
        );
        assert_eq!(cache.len(), 2);
        assert!(matches!(
            cache.get(&k1),
            Some(CachedFileContent::Revision(file)) if file.path == "a-updated.rs"
        ));
        assert!(cache.get(&k2).is_none());
        assert!(cache.get(&k3).is_some());

        cache.remove(&k1);
        assert!(cache.get(&k1).is_none());
        assert_eq!(cache.len(), 1);

        cache.clear_review("rev_2");
        assert!(cache.is_empty());

        let mut zero_cap = ReviewFileCache::new(0);
        zero_cap.insert(
            k1.clone(),
            CachedFileContent::Revision(sample_revision_file(1, "a.rs")),
        );
        assert_eq!(zero_cap.len(), 1);
    }
}
