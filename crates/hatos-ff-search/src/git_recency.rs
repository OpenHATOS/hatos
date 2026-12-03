//! Git commit recency scoring, reduced for HATOS.
//!
//! HATOS: upstream walks commits and diffs with libgit2 (C code). Without a
//! git backend there is never a repository to read, so no recency bonuses are
//! computed. The config type is unchanged. See `HATOS-CHANGES.md`.

use crate::git::Repository;
use ahash::AHashMap;
use std::path::Path;

#[derive(Debug, Clone, Copy)]
pub struct GitRecencyConfig {
    pub enabled: bool,
    pub max_commits: usize,
    pub max_files_per_commit: usize,
}

impl Default for GitRecencyConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            max_commits: 10,
            // Ignore commits that touched every single file in the repo
            max_files_per_commit: 50,
        }
    }
}

// Computes per file recency bonuses
pub(crate) fn compute_git_recency(
    repo: &Repository,
    _config: &GitRecencyConfig,
    _base_path: &Path,
) -> Option<AHashMap<String, i16>> {
    // HATOS: `Repository` is uninhabited, so this cannot be called.
    repo.unreachable()
}
