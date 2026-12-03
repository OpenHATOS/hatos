//! Per-project query history and query-to-file associations.
//!
//! HATOS: upstream persists this in LMDB (the `heed` crate, C code). HATOS
//! guest userspace is C-free, so this version keeps the same API and behavior
//! but stores everything in memory only. History is lost when the tracker is
//! dropped; `open` does not create or read any file. See `HATOS-CHANGES.md`.

use super::db_healthcheck::DbHealthChecker;
use super::store::MemStore;
use crate::error::Error;
use ahash::AHashMap;
use serde::{Deserialize, Serialize};
use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

const MAX_HISTORY_ENTRIES: usize = 128;

/// Simplified QueryFileEntry without redundant fields
#[derive(Debug, Serialize, Deserialize, Clone)]
pub struct QueryMatchEntry {
    pub file_path: PathBuf, // File that was actually opened
    pub open_count: u32,    // Number of times opened with this query
    pub last_opened: u64,   // Unix timestamp
}

/// Entry for query history tracking
#[derive(Debug, Serialize, Deserialize, Clone)]
struct HistoryEntry {
    query: String,
    timestamp: u64,
}

type History = AHashMap<[u8; 32], VecDeque<HistoryEntry>>;

#[derive(Debug)]
pub struct QueryTracker {
    path: PathBuf,
    // (project_path, query) -> QueryMatchEntry mappings
    query_file_db: AHashMap<[u8; 32], QueryMatchEntry>,
    // project_path -> history mappings (file picker)
    query_history_db: History,
    // project_path -> history mappings (grep)
    grep_query_history_db: History,
}

impl DbHealthChecker for QueryTracker {
    fn is_healthy(&self) -> bool {
        true
    }

    fn count_entries(&self) -> Result<Vec<(&'static str, u64)>, Error> {
        Ok(vec![
            ("query_file_entries", self.query_file_db.len() as u64),
            ("query_history_entries", self.query_history_db.len() as u64),
            (
                "grep_query_history_entries",
                self.grep_query_history_db.len() as u64,
            ),
        ])
    }

    fn db_path(&self) -> &Path {
        &self.path
    }
}

impl MemStore for QueryTracker {
    const LABEL: &'static str = "query";

    fn store_path(&self) -> &Path {
        &self.path
    }
}

impl QueryTracker {
    /// Returns the path this tracker was opened with. HATOS: nothing is stored there.
    pub fn db_path(&self) -> &Path {
        &self.path
    }

    /// HATOS: creates an empty in-memory tracker. `db_path` is remembered but
    /// never read or written.
    pub fn open(db_path: impl AsRef<Path>) -> Result<Self, Error> {
        Ok(QueryTracker {
            path: db_path.as_ref().to_path_buf(),
            query_file_db: AHashMap::new(),
            query_history_db: AHashMap::new(),
            grep_query_history_db: AHashMap::new(),
        })
    }

    #[deprecated(
        since = "0.7.0",
        note = "use `QueryTracker::open` instead. The `_use_unsafe_no_lock` argument is ignored."
    )]
    pub fn new(db_path: impl AsRef<Path>, _use_unsafe_no_lock: bool) -> Result<Self, Error> {
        Self::open(db_path)
    }

    fn get_now(&self) -> u64 {
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_secs()
    }

    fn create_query_key(project_path: &Path, query: &str) -> Result<[u8; 32], Error> {
        let project_str = project_path
            .to_str()
            .ok_or_else(|| Error::InvalidPath(project_path.to_path_buf()))?;

        let mut hasher = blake3::Hasher::default();
        hasher.update(project_str.as_bytes());
        hasher.update(b"::");
        hasher.update(query.as_bytes());

        Ok(*hasher.finalize().as_bytes())
    }

    fn create_project_key(project_path: &Path) -> Result<[u8; 32], Error> {
        let project_str = project_path
            .to_str()
            .ok_or_else(|| Error::InvalidPath(project_path.to_path_buf()))?;

        Ok(*blake3::hash(project_str.as_bytes()).as_bytes())
    }

    /// Append a query to a history map.
    fn append_to_history(db: &mut History, project_key: &[u8; 32], query: &str, now: u64) {
        let history = db.entry(*project_key).or_default();
        history.push_back(HistoryEntry {
            query: query.to_string(),
            timestamp: now,
        });
        while history.len() > MAX_HISTORY_ENTRIES {
            history.pop_front();
        }
    }

    /// Read a query from a history map at a specific offset.
    /// offset=0 returns most recent, offset=1 returns 2nd most recent, etc.
    fn read_history_at_offset(
        db: &History,
        project_key: &[u8; 32],
        offset: usize,
    ) -> Option<String> {
        let history = db.get(project_key)?;
        // history is FIFO, last element is most recent
        if history.len() > offset {
            history
                .get(history.len() - 1 - offset)
                .map(|record| record.query.clone())
        } else {
            None
        }
    }

    pub fn track_query_completion(
        &mut self,
        query: &str,
        project_path: &Path,
        file_path: &Path,
    ) -> Result<(), Error> {
        let now = self.get_now();
        let file_path_buf = file_path.to_path_buf();

        let query_key = Self::create_query_key(project_path, query)?;
        let entry = self
            .query_file_db
            .entry(query_key)
            .or_insert_with(|| QueryMatchEntry {
                file_path: file_path_buf.clone(),
                open_count: 0,
                last_opened: now,
            });

        if entry.file_path == file_path_buf {
            tracing::debug!(
                ?query,
                ?file_path,
                "Query completed for same file as last time"
            );

            // Same file - just increment count
            entry.open_count += 1;
        } else {
            tracing::debug!(
                ?query,
                ?file_path,
                "Query completed for different file than last time"
            );

            // Different file - replace and reset count to 1
            entry.file_path = file_path_buf;
            entry.open_count = 1;
        }

        entry.last_opened = now;

        // Update query history
        let project_key = Self::create_project_key(project_path)?;
        Self::append_to_history(&mut self.query_history_db, &project_key, query, now);

        tracing::debug!(?query, ?file_path, "Tracked query completion");
        Ok(())
    }

    pub fn get_last_query_entry(
        &self,
        query: &str,
        project_path: &Path,
        min_combo_count: u32,
    ) -> Result<Option<QueryMatchEntry>, Error> {
        let query_key = Self::create_query_key(project_path, query)?;
        Ok(self
            .query_file_db
            .get(&query_key)
            .filter(|entry| entry.open_count >= min_combo_count)
            .cloned())
    }

    pub fn get_last_query_path(
        &self,
        query: &str,
        project_path: &Path,
        file_path: &Path,
        combo_boost: i32,
    ) -> Result<i32, Error> {
        let query_key = Self::create_query_key(project_path, query)?;
        tracing::debug!(?query_key, "HASH");

        match self.query_file_db.get(&query_key) {
            Some(entry) => {
                // Check if the file path matches and return boost
                if entry.file_path == file_path && entry.open_count >= 2 {
                    Ok(combo_boost)
                } else {
                    Ok(0)
                }
            }
            None => Ok(0), // Query not found
        }
    }

    /// Get query from file picker history at a specific offset.
    /// offset=0 returns most recent query, offset=1 returns 2nd most recent, etc.
    pub fn get_historical_query(
        &self,
        project_path: &Path,
        offset: usize,
    ) -> Result<Option<String>, Error> {
        let project_key = Self::create_project_key(project_path)?;
        Ok(Self::read_history_at_offset(
            &self.query_history_db,
            &project_key,
            offset,
        ))
    }

    /// Track a grep query in the grep-specific history.
    /// Only records query history (no file association tracking needed for grep).
    pub fn track_grep_query(&mut self, query: &str, project_path: &Path) -> Result<(), Error> {
        let now = self.get_now();
        let project_key = Self::create_project_key(project_path)?;
        Self::append_to_history(&mut self.grep_query_history_db, &project_key, query, now);

        tracing::debug!(?query, "Tracked grep query");
        Ok(())
    }

    /// Get grep query from history at a specific offset.
    /// offset=0 returns most recent grep query, offset=1 returns 2nd most recent, etc.
    pub fn get_historical_grep_query(
        &self,
        project_path: &Path,
        offset: usize,
    ) -> Result<Option<String>, Error> {
        let project_key = Self::create_project_key(project_path)?;
        Ok(Self::read_history_at_offset(
            &self.grep_query_history_db,
            &project_key,
            offset,
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::env;

    #[test]
    fn test_query_tracking() {
        let temp_dir = env::temp_dir().join("fff_test_query_tracking_new");
        let _ = std::fs::remove_dir_all(&temp_dir);

        let mut tracker = QueryTracker::open(temp_dir.to_str().unwrap()).unwrap();

        let project_path = PathBuf::from("/test/project");
        let file_path = PathBuf::from("/test/project/src/main.rs");

        // First completion
        tracker
            .track_query_completion("main", &project_path, &file_path)
            .unwrap();
        let boost = tracker
            .get_last_query_path("main", &project_path, &file_path, 10000)
            .unwrap();
        assert_eq!(boost, 0, "First completion should not boost");

        // Second completion - should boost now
        tracker
            .track_query_completion("main", &project_path, &file_path)
            .unwrap();
        let boost = tracker
            .get_last_query_path("main", &project_path, &file_path, 10000)
            .unwrap();
        assert_eq!(boost, 10000, "Second completion should boost");

        // Different file for same query - should reset count and no boost
        let other_file = PathBuf::from("/test/project/src/lib.rs");
        tracker
            .track_query_completion("main", &project_path, &other_file)
            .unwrap();
        let boost = tracker
            .get_last_query_path("main", &project_path, &other_file, 10000)
            .unwrap();
        assert_eq!(boost, 0, "Different file should reset boost");

        // Original file should no longer get boost (replaced by new file)
        let boost = tracker
            .get_last_query_path("main", &project_path, &file_path, 10000)
            .unwrap();
        assert_eq!(boost, 0, "Original file should not boost after replacement");

        let _ = std::fs::remove_dir_all(&temp_dir);
    }

    #[test]
    fn test_hashing_functions() {
        let project_path = PathBuf::from("/test/project");

        // Test project key hashing
        let key1 = QueryTracker::create_project_key(&project_path).unwrap();
        let key2 = QueryTracker::create_project_key(&project_path).unwrap();
        assert_eq!(key1, key2, "Same project should hash to same key");

        // Test query key hashing
        let query_key1 = QueryTracker::create_query_key(&project_path, "test").unwrap();
        let query_key2 = QueryTracker::create_query_key(&project_path, "test").unwrap();
        assert_eq!(
            query_key1, query_key2,
            "Same project+query should hash to same key"
        );

        // Different queries should hash differently
        let query_key3 = QueryTracker::create_query_key(&project_path, "different").unwrap();
        assert_ne!(
            query_key1, query_key3,
            "Different queries should hash to different keys"
        );

        // Different projects should hash differently
        let other_project = PathBuf::from("/other/project");
        let query_key4 = QueryTracker::create_query_key(&other_project, "test").unwrap();
        assert_ne!(
            query_key1, query_key4,
            "Different projects should hash to different keys"
        );
    }
}
