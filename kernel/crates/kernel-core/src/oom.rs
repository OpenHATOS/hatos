//! Hardware-independent OOM killer scoring and LRU page cache.

extern crate alloc;

use alloc::collections::VecDeque;

/// Maximum number of cached 4 KiB filesystem pages inside [`PageCache`].
pub const MAX_PAGE_CACHE_ENTRIES: usize = 64;

/// Process descriptor scored by the OOM victim selector.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct OomCandidate {
    pub pid: u32,
    pub rss_pages: usize,
    pub oom_score_adj: i16,
    pub is_init: bool,
}

/// Select the OOM killer victim (`pid`) with the highest badness score, protecting PID 1 / init.
#[must_use]
pub fn select_oom_victim(candidates: &[OomCandidate]) -> Option<u32> {
    let mut best_pid: Option<u32> = None;
    let mut best_score = i64::MIN;
    for c in candidates {
        if c.is_init || c.pid <= 1 || c.oom_score_adj <= -1000 {
            continue;
        }
        let rss = i64::try_from(c.rss_pages).unwrap_or(i64::MAX / 2);
        let adj = i64::from(c.oom_score_adj);
        let score = rss.saturating_add(adj).max(0);
        if score > best_score {
            best_score = score;
            best_pid = Some(c.pid);
        }
    }
    best_pid
}

/// Snapshot of [`PageCache`] utilization and hit counters.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct PageCacheStats {
    pub cached_pages: usize,
    pub hits: u64,
    pub misses: u64,
    pub evictions: u64,
}

struct CachedPage {
    tag: (u64, u64), // (inode_or_file_id, page_index)
    data: [u8; 4096],
}

/// Bounded LRU clean Page Cache for 4 KiB blocks.
pub struct PageCache {
    entries: VecDeque<CachedPage>,
    hits: u64,
    misses: u64,
    evictions: u64,
}

impl Default for PageCache {
    fn default() -> Self {
        Self::new()
    }
}

impl PageCache {
    /// Construct an empty bounded Page Cache.
    #[must_use]
    pub const fn new() -> Self {
        Self {
            entries: VecDeque::new(),
            hits: 0,
            misses: 0,
            evictions: 0,
        }
    }

    /// Look up a cached 4 KiB page and promote it to MRU on hit.
    pub fn get(&mut self, file_id: u64, page_idx: u64) -> Option<&[u8; 4096]> {
        let pos = self
            .entries
            .iter()
            .position(|e| e.tag == (file_id, page_idx));
        if let Some(idx) = pos {
            self.hits += 1;
            let item = self.entries.remove(idx)?;
            self.entries.push_back(item);
            self.entries.back().map(|e| &e.data)
        } else {
            self.misses += 1;
            None
        }
    }

    /// Insert or refresh a 4 KiB page, evicting the LRU entry when full.
    pub fn insert(&mut self, file_id: u64, page_idx: u64, data: &[u8; 4096]) {
        if let Some(pos) = self
            .entries
            .iter()
            .position(|e| e.tag == (file_id, page_idx))
        {
            if let Some(mut item) = self.entries.remove(pos) {
                item.data.copy_from_slice(data);
                self.entries.push_back(item);
            }
            return;
        }
        if self.entries.len() >= MAX_PAGE_CACHE_ENTRIES {
            let _ = self.entries.pop_front();
            self.evictions += 1;
        }
        self.entries.push_back(CachedPage {
            tag: (file_id, page_idx),
            data: *data,
        });
    }

    /// Drop up to `count` oldest cached pages to relieve memory pressure; returns count freed.
    pub fn evict_clean(&mut self, count: usize) -> usize {
        let mut freed = 0usize;
        while freed < count {
            if self.entries.pop_front().is_some() {
                freed += 1;
                self.evictions += 1;
            } else {
                break;
            }
        }
        freed
    }

    /// Return current statistics.
    #[must_use]
    pub fn stats(&self) -> PageCacheStats {
        PageCacheStats {
            cached_pages: self.entries.len(),
            hits: self.hits,
            misses: self.misses,
            evictions: self.evictions,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn oom_selector_picks_largest_and_protects_init() {
        let candidates = [
            OomCandidate {
                pid: 1,
                rss_pages: 500_000,
                oom_score_adj: 0,
                is_init: true,
            },
            OomCandidate {
                pid: 4,
                rss_pages: 200,
                oom_score_adj: 0,
                is_init: false,
            },
            OomCandidate {
                pid: 7,
                rss_pages: 4_000,
                oom_score_adj: 100,
                is_init: false,
            },
            OomCandidate {
                pid: 9,
                rss_pages: 9_000,
                oom_score_adj: -1000,
                is_init: false,
            },
        ];
        assert_eq!(select_oom_victim(&candidates), Some(7));
    }

    #[test]
    fn page_cache_manages_capacity() {
        let mut cache = PageCache::new();
        assert!(cache.get(1, 0).is_none());
        let page_a = [0xaau8; 4096];
        cache.insert(1, 0, &page_a);
        assert_eq!(cache.get(1, 0).expect("hit")[0], 0xaa);
        assert_eq!(cache.evict_clean(4), 1);
        assert_eq!(cache.stats().evictions, 1);
    }
}
