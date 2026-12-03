//! HATOS: replaces upstream's LMDB-backed store plumbing (`lmdb.rs` and
//! `env_pool.rs`, built on the C library LMDB). Stores are in-memory.

use std::path::Path;

/// A store that [`crate::SharedDb`] can hold. Sealed: only `FrecencyTracker`
/// and `QueryTracker` implement it, as in upstream.
pub(crate) trait MemStore: Send + Sync + 'static {
    const LABEL: &'static str;

    /// The path the store was opened with. Nothing is stored there.
    fn store_path(&self) -> &Path;
}
