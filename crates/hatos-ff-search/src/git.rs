//! Git integration, reduced for HATOS.
//!
//! HATOS: upstream `fff-search` implements this module on libgit2 (the `git2`
//! crate), which is C code. HATOS guest userspace is C-free, so this module
//! keeps the same public API but has no git backend: `Repository` can never
//! be opened, so no git status is read and files are never boosted or filtered
//! by git state. See `HATOS-CHANGES.md`. A pure Rust backend (`gix`) can
//! implement `Repository` later without changing callers.

use crate::error::Result;
use ahash::AHashMap;
use std::{
    convert::Infallible,
    fmt::{self, Debug},
    ops::{BitAnd, BitOr},
    path::{Path, PathBuf},
};

/// Error returned by the git layer. HATOS: replaces `git2::Error`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GitError;

impl fmt::Display for GitError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("git support is not available in this HATOS build")
    }
}

impl std::error::Error for GitError {}

/// Git file status flags. HATOS: replaces `git2::Status`, with the same bit
/// values so serialized or compared statuses keep their meaning.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Default)]
pub struct Status(u32);

impl Status {
    pub const CURRENT: Self = Self(0);
    pub const INDEX_NEW: Self = Self(1 << 0);
    pub const INDEX_MODIFIED: Self = Self(1 << 1);
    pub const INDEX_DELETED: Self = Self(1 << 2);
    pub const INDEX_RENAMED: Self = Self(1 << 3);
    pub const INDEX_TYPECHANGE: Self = Self(1 << 4);
    pub const WT_NEW: Self = Self(1 << 7);
    pub const WT_MODIFIED: Self = Self(1 << 8);
    pub const WT_DELETED: Self = Self(1 << 9);
    pub const WT_TYPECHANGE: Self = Self(1 << 10);
    pub const WT_RENAMED: Self = Self(1 << 11);
    pub const IGNORED: Self = Self(1 << 14);
    pub const CONFLICTED: Self = Self(1 << 15);

    #[must_use]
    pub const fn empty() -> Self {
        Self(0)
    }

    #[must_use]
    pub const fn bits(self) -> u32 {
        self.0
    }

    #[must_use]
    pub const fn is_empty(self) -> bool {
        self.0 == 0
    }

    /// True when every bit of `other` is set (so always true for `CURRENT`).
    #[must_use]
    pub const fn contains(self, other: Self) -> bool {
        self.0 & other.0 == other.0
    }

    /// True when any bit of `other` is set.
    #[must_use]
    pub const fn intersects(self, other: Self) -> bool {
        self.0 & other.0 != 0
    }
}

impl BitOr for Status {
    type Output = Self;

    fn bitor(self, rhs: Self) -> Self {
        Self(self.0 | rhs.0)
    }
}

impl BitAnd for Status {
    type Output = Self;

    fn bitand(self, rhs: Self) -> Self {
        Self(self.0 & rhs.0)
    }
}

impl Debug for Status {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Status({:#x})", self.0)
    }
}

/// An open git repository. HATOS: uninhabited, because no git backend is built.
/// Every method is therefore statically unreachable.
#[derive(Debug)]
pub struct Repository(Infallible);

impl Repository {
    /// Always fails: there is no git backend.
    pub fn open(_path: impl AsRef<Path>) -> std::result::Result<Self, GitError> {
        Err(GitError)
    }

    /// Always fails: there is no git backend.
    pub fn discover(_path: impl AsRef<Path>) -> std::result::Result<Self, GitError> {
        Err(GitError)
    }

    /// Statically unreachable: no `Repository` value can exist.
    pub(crate) fn unreachable(&self) -> ! {
        match self.0 {}
    }

    #[must_use]
    pub fn path(&self) -> &Path {
        match self.0 {}
    }

    #[must_use]
    pub fn workdir(&self) -> Option<&Path> {
        match self.0 {}
    }

    #[must_use]
    pub fn is_path_ignored(&self, _path: &Path) -> std::result::Result<bool, GitError> {
        match self.0 {}
    }
}

/// Options for a status query. HATOS: accepted and ignored, there is no backend.
#[derive(Debug, Default)]
pub struct StatusOptions;

impl StatusOptions {
    #[must_use]
    pub fn new() -> Self {
        Self
    }

    pub fn include_untracked(&mut self, _on: bool) -> &mut Self {
        self
    }

    pub fn recurse_untracked_dirs(&mut self, _on: bool) -> &mut Self {
        self
    }

    pub fn include_unmodified(&mut self, _on: bool) -> &mut Self {
        self
    }

    pub fn exclude_submodules(&mut self, _on: bool) -> &mut Self {
        self
    }

    pub fn disable_pathspec_match(&mut self, _on: bool) -> &mut Self {
        self
    }

    pub fn pathspec(&mut self, _path: impl AsRef<Path>) -> &mut Self {
        self
    }
}

// Repository layout resolved from a single discovery
#[derive(Debug, Clone)]
pub(crate) struct GitDiscovery {
    pub(crate) workdir: PathBuf,
    // Per-worktree git dir holding HEAD, index and logs
    pub(crate) git_dir: PathBuf,
    // Checkout owning the history shared by every worktree, set only for linked worktrees
    shared_root: Option<PathBuf>,
}

impl GitDiscovery {
    /// HATOS: no git backend, so no repository is ever discovered.
    pub(crate) fn discover(_base_path: &Path) -> Option<Self> {
        None
    }

    // `base_path` re-rooted into the shared checkout, `None` outside linked worktrees
    pub(crate) fn shared_base(&self, base_path: &Path) -> Option<PathBuf> {
        let shared_root = self.shared_root.as_ref()?;
        let relative = match base_path.strip_prefix(&self.workdir) {
            Ok(relative) => relative.to_path_buf(),
            Err(_) => crate::path_utils::canonicalize(base_path)
                .ok()?
                .strip_prefix(&self.workdir)
                .ok()?
                .to_path_buf(),
        };

        // `join("")` appends a separator, changing the history key of the main checkout
        Some(if relative.as_os_str().is_empty() {
            shared_root.clone()
        } else {
            shared_root.join(relative)
        })
    }
}

pub(crate) fn initial_scan_status_options() -> StatusOptions {
    StatusOptions::new()
}

#[derive(Debug, Clone, Default)]
pub(crate) struct GitStatusCache(AHashMap<PathBuf, Status>);

impl IntoIterator for GitStatusCache {
    type Item = (PathBuf, Status);
    type IntoIter = <AHashMap<PathBuf, Status> as IntoIterator>::IntoIter;

    fn into_iter(self) -> Self::IntoIter {
        self.0.into_iter()
    }
}

impl GitStatusCache {
    pub fn statuses_len(&self) -> usize {
        self.0.len()
    }

    #[inline]
    pub fn lookup_status(&self, full_path: &Path) -> Option<Status> {
        self.0.get(full_path).copied()
    }

    pub(crate) fn read_full_status(repo: &Repository) -> Result<Self> {
        match repo.0 {}
    }

    /// HATOS: without a git backend there is never a repository to read.
    pub fn read_git_status(
        _git_workdir: Option<&Path>,
        _status_options: &mut StatusOptions,
    ) -> Option<Self> {
        None
    }

    pub fn git_status_for_paths<TPath: AsRef<Path> + Debug>(
        repo: &Repository,
        _paths: &[TPath],
    ) -> Result<Self> {
        match repo.0 {}
    }
}

#[inline]
pub fn is_modified_status(status: Status) -> bool {
    status.intersects(
        Status::WT_MODIFIED
            | Status::INDEX_MODIFIED
            | Status::WT_NEW
            | Status::INDEX_NEW
            | Status::WT_RENAMED,
    )
}

pub fn format_git_status_opt(status: Option<Status>) -> Option<&'static str> {
    match status {
        None => Some("clean"),
        Some(status) => {
            if status.contains(Status::WT_NEW) {
                Some("untracked")
            } else if status.contains(Status::WT_MODIFIED) {
                Some("modified")
            } else if status.contains(Status::WT_DELETED) {
                Some("deleted")
            } else if status.contains(Status::WT_RENAMED) {
                Some("renamed")
            } else if status.contains(Status::INDEX_NEW) {
                Some("staged_new")
            } else if status.contains(Status::INDEX_MODIFIED) {
                Some("staged_modified")
            } else if status.contains(Status::INDEX_DELETED) {
                Some("staged_deleted")
            } else if status.contains(Status::IGNORED) {
                Some("ignored")
            // `Status::CURRENT` is 0, so `contains` is true for every status:
            // testing it here labelled conflicted/typechanged files "clean".
            } else if status.is_empty() {
                Some("clean")
            } else {
                None
            }
        }
    }
}

pub fn format_git_status(status: Option<Status>) -> &'static str {
    format_git_status_opt(status).unwrap_or("unknown")
}

// Main checkout twin of `path` for a picker at `base_path` keyed by `shared_base`
pub(crate) fn shared_twin(path: &Path, base_path: &Path, shared_base: &Path) -> Option<PathBuf> {
    Some(shared_base.join(path.strip_prefix(base_path).ok()?))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn status_labels_match_flags() {
        assert_eq!(format_git_status_opt(None), Some("clean"));
        assert_eq!(format_git_status_opt(Some(Status::empty())), Some("clean"));
        assert_eq!(format_git_status_opt(Some(Status::CURRENT)), Some("clean"));
        assert_eq!(
            format_git_status_opt(Some(Status::WT_NEW)),
            Some("untracked")
        );
        assert_eq!(
            format_git_status_opt(Some(Status::WT_MODIFIED)),
            Some("modified")
        );
        assert_eq!(
            format_git_status_opt(Some(Status::INDEX_MODIFIED)),
            Some("staged_modified")
        );
        assert_eq!(
            format_git_status_opt(Some(Status::IGNORED)),
            Some("ignored")
        );
        assert_eq!(format_git_status_opt(Some(Status::CONFLICTED)), None);
        assert_eq!(format_git_status(Some(Status::WT_TYPECHANGE)), "unknown");
    }

    #[test]
    fn repositories_cannot_be_opened() {
        assert_eq!(Repository::open(".").unwrap_err(), GitError);
        assert_eq!(Repository::discover(".").unwrap_err(), GitError);
        assert!(GitDiscovery::discover(Path::new(".")).is_none());
    }

    #[test]
    fn modified_statuses_are_detected() {
        assert!(is_modified_status(Status::WT_MODIFIED | Status::IGNORED));
        assert!(!is_modified_status(Status::CURRENT));
    }
}
