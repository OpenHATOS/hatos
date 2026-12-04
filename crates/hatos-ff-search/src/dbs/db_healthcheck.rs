use crate::error::Result;
use std::path::Path;

/// Health information about a store.
///
/// HATOS: upstream reports LMDB environment details. The in-memory stores
/// report zero bytes on disk and are healthy unless a lock is poisoned.
#[derive(Debug, Clone)]
pub struct DbHealth {
    /// Path the store was opened with (nothing is stored there)
    pub path: String,
    /// Size on disk in bytes (always 0)
    pub disk_size: u64,
    /// Entry counts by table name
    pub entry_counts: Vec<(&'static str, u64)>,
    /// Set to `false` if the store's lock is poisoned
    pub healthy: bool,
}

pub trait DbHealthChecker {
    fn db_path(&self) -> &Path;
    fn is_healthy(&self) -> bool;
    /// Entries per table, each group has a static string label
    fn count_entries(&self) -> Result<Vec<(&'static str, u64)>>;

    /// Health summary of the store, returns summary struct
    fn get_health(&self) -> Result<DbHealth> {
        Ok(DbHealth {
            path: self.db_path().to_string_lossy().to_string(),
            disk_size: 0,
            entry_counts: self.count_entries()?,
            healthy: self.is_healthy(),
        })
    }
}
