//! Git integration on pure Rust `gix` (gitoxide).
//!
//! HATOS: upstream `fff-search` implements this module on libgit2 (the `git2`
//! crate), which is C code. HATOS guest userspace is C-free, so this module
//! keeps the same public API on top of `gix`, <https://github.com/GitoxideLabs/gitoxide>.
//! See `HATOS-CHANGES.md` for the differences from upstream behavior.

use crate::error::Result;
use ahash::AHashMap;
use gix::bstr::{BString, ByteSlice};
use std::{
    fmt::{self, Debug},
    ops::{BitAnd, BitOr},
    path::{Path, PathBuf},
};

/// Error returned by the git layer. HATOS: replaces `git2::Error`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GitError(String);

impl GitError {
    fn new(error: impl fmt::Display) -> Self {
        Self(error.to_string())
    }
}

impl fmt::Display for GitError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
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

/// An open git repository. HATOS: wraps `gix::Repository` (upstream wraps
/// libgit2's `git2::Repository`).
pub struct Repository {
    inner: gix::Repository,
    git_dir: PathBuf,
    common_dir: PathBuf,
    workdir: Option<PathBuf>,
}

impl Debug for Repository {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Repository")
            .field("git_dir", &self.git_dir)
            .field("workdir", &self.workdir)
            .finish()
    }
}

impl Repository {
    fn wrap(inner: gix::Repository) -> Self {
        Self {
            git_dir: inner.git_dir().to_path_buf(),
            common_dir: inner.common_dir().to_path_buf(),
            workdir: inner.workdir().map(Path::to_path_buf),
            inner,
        }
    }

    /// Opens the repository whose working directory or git directory is `path`.
    pub fn open(path: impl AsRef<Path>) -> std::result::Result<Self, GitError> {
        gix::open(path.as_ref())
            .map(Self::wrap)
            .map_err(GitError::new)
    }

    /// Opens the repository containing `path`, searching its parents.
    pub fn discover(path: impl AsRef<Path>) -> std::result::Result<Self, GitError> {
        gix::discover(path.as_ref())
            .map(Self::wrap)
            .map_err(GitError::new)
    }

    /// The git directory. For a linked worktree this is `.git/worktrees/<name>`.
    #[must_use]
    pub fn path(&self) -> &Path {
        &self.git_dir
    }

    /// The directory holding history shared by every worktree.
    #[must_use]
    pub fn commondir(&self) -> &Path {
        &self.common_dir
    }

    /// The working directory, or `None` for a bare repository.
    #[must_use]
    pub fn workdir(&self) -> Option<&Path> {
        self.workdir.as_deref()
    }

    /// True for a linked worktree (its git directory differs from the common one).
    #[must_use]
    pub fn is_worktree(&self) -> bool {
        self.git_dir != self.common_dir
    }

    pub(crate) fn inner(&self) -> &gix::Repository {
        &self.inner
    }

    /// Whether `path` is ignored by `.gitignore` rules. `path` may be absolute
    /// (below the working directory) or relative to it.
    pub fn is_path_ignored(&self, path: &Path) -> std::result::Result<bool, GitError> {
        let workdir = self
            .workdir()
            .ok_or_else(|| GitError::new("bare repository"))?;
        let relative = path.strip_prefix(workdir).unwrap_or(path);
        let index = self.inner.index_or_empty().map_err(GitError::new)?;
        let mut excludes = self
            .inner
            .excludes(
                &index,
                None,
                gix::worktree::stack::state::ignore::Source::WorktreeThenIdMappingIfNotSkipped,
            )
            .map_err(GitError::new)?;
        let is_dir = workdir.join(relative).is_dir();
        let platform = excludes
            .at_path(
                relative,
                Some(if is_dir {
                    gix::index::entry::Mode::DIR
                } else {
                    gix::index::entry::Mode::FILE
                }),
            )
            .map_err(GitError::new)?;
        Ok(platform.is_excluded())
    }

    /// Repository-relative paths (forward slashes) of every tracked file,
    /// excluding submodules.
    pub(crate) fn tracked_paths(&self) -> std::result::Result<Vec<String>, GitError> {
        let index = self.inner.index_or_empty().map_err(GitError::new)?;
        Ok(index
            .entries()
            .iter()
            .filter(|entry| entry.mode != gix::index::entry::Mode::COMMIT)
            .map(|entry| entry.path(&index).to_str_lossy().into_owned())
            .collect())
    }

    /// Changed paths (repository-relative, forward slashes) with their combined
    /// index and working tree status. Untracked files are listed one by one;
    /// ignored files and renames are not reported. `patterns` limits the paths
    /// looked at (empty means everything); each is matched literally.
    pub(crate) fn changed_statuses(
        &self,
        patterns: &[String],
    ) -> std::result::Result<AHashMap<String, Status>, GitError> {
        use gix::status::index_worktree::Item as WorktreeItem;
        use gix::status::{Item, UntrackedFiles};

        let mut platform = self
            .inner
            .status(gix::progress::Discard)
            .map_err(GitError::new)?
            .untracked_files(UntrackedFiles::Files)
            .index_worktree_rewrites(None)
            .tree_index_track_renames(gix::status::tree_index::TrackRenames::Disabled)
            .index_worktree_submodules(None::<gix::status::Submodule>);
        let _ = &mut platform;
        let patterns = patterns
            .iter()
            .map(|pattern| BString::from(format!(":(literal){pattern}")));
        let iter = platform.into_iter(patterns).map_err(GitError::new)?;

        let mut statuses: AHashMap<String, Status> = AHashMap::new();
        let mut add = |path: &gix::bstr::BStr, flag: Status| {
            let slot = statuses
                .entry(path.to_str_lossy().into_owned())
                .or_default();
            *slot = *slot | flag;
        };
        for item in iter {
            match item.map_err(GitError::new)? {
                Item::TreeIndex(change) => {
                    use gix::diff::index::ChangeRef as Change;
                    let flag = match &change {
                        Change::Addition { .. } => Status::INDEX_NEW,
                        Change::Deletion { .. } => Status::INDEX_DELETED,
                        Change::Modification { .. } => Status::INDEX_MODIFIED,
                        Change::Rewrite { .. } => Status::INDEX_RENAMED,
                    };
                    add(change.location(), flag);
                }
                Item::IndexWorktree(WorktreeItem::Modification {
                    rela_path, status, ..
                }) => {
                    use gix::status::plumbing::index_as_worktree::{Change, EntryStatus};
                    let flag = match status {
                        EntryStatus::Conflict { .. } => Status::CONFLICTED,
                        EntryStatus::IntentToAdd => Status::INDEX_NEW,
                        EntryStatus::NeedsUpdate(_) => continue,
                        EntryStatus::Change(Change::Removed) => Status::WT_DELETED,
                        EntryStatus::Change(Change::Type { .. }) => Status::WT_TYPECHANGE,
                        EntryStatus::Change(_) => Status::WT_MODIFIED,
                    };
                    add(rela_path.as_ref(), flag);
                }
                Item::IndexWorktree(WorktreeItem::DirectoryContents { entry, .. }) => {
                    if matches!(entry.status, gix::dir::entry::Status::Untracked) {
                        add(entry.rela_path.as_ref(), Status::WT_NEW);
                    }
                }
                Item::IndexWorktree(WorktreeItem::Rewrite { dirwalk_entry, .. }) => {
                    add(dirwalk_entry.rela_path.as_ref(), Status::WT_RENAMED);
                }
            }
        }
        Ok(statuses)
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
    pub(crate) fn discover(base_path: &Path) -> Option<Self> {
        let repo = Repository::discover(base_path).ok()?;
        let workdir = crate::path_utils::normalize(repo.workdir()?.to_path_buf());
        let shared_root = repo
            .is_worktree()
            .then(|| main_checkout_root(&repo))
            .map(crate::path_utils::normalize);

        Some(Self {
            workdir,
            git_dir: repo.path().to_path_buf(),
            shared_root,
        })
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

// Same as git's main worktree: the common dir without its `.git` suffix, so bare
// and separate git dirs key the shared history by the common dir itself.
fn main_checkout_root(repo: &Repository) -> PathBuf {
    // gix reports a linked worktree's common dir as `<git_dir>/../..`, so resolve it
    let common_dir = std::fs::canonicalize(repo.commondir())
        .unwrap_or_else(|_| repo.commondir().components().collect());
    match common_dir.parent() {
        Some(main_root) if common_dir.file_name().is_some_and(|name| name == ".git") => {
            main_root.to_path_buf()
        }
        _ => common_dir,
    }
}

/// Status options for a status query. HATOS: kept for API compatibility. The
/// `gix` backend always lists untracked files individually and never reports
/// ignored files or renames.
#[derive(Debug, Default)]
pub struct StatusOptions;

impl StatusOptions {
    #[must_use]
    pub fn new() -> Self {
        Self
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

    fn from_relative(
        repo: &Repository,
        entries: impl IntoIterator<Item = (String, Status)>,
    ) -> Self {
        let Some(workdir) = repo.workdir() else {
            return Self::default(); // bare repository
        };
        let workdir = crate::path_utils::normalize(workdir.to_path_buf());
        Self(
            entries
                .into_iter()
                // git reports forward slashes on every platform; fff stores native paths
                .map(|(path, status)| (crate::path_utils::normalize(workdir.join(path)), status))
                .collect(),
        )
    }

    /// Statuses of changed files only. A file with no entry is clean.
    pub(crate) fn read_status(repo: &Repository) -> Result<Self> {
        let changed = repo.changed_statuses(&[])?;
        Ok(Self::from_relative(repo, changed))
    }

    /// Statuses of every tracked file: changed ones carry their flags and clean
    /// ones are `Status::CURRENT`, so a refresh also clears files that became clean.
    pub(crate) fn read_full_status(repo: &Repository) -> Result<Self> {
        let mut entries: AHashMap<String, Status> = repo
            .tracked_paths()?
            .into_iter()
            .map(|path| (path, Status::CURRENT))
            .collect();
        entries.extend(repo.changed_statuses(&[])?);
        Ok(Self::from_relative(repo, entries))
    }

    pub fn read_git_status(
        git_workdir: Option<&Path>,
        _status_options: &mut StatusOptions,
    ) -> Option<Self> {
        let repository = Repository::open(git_workdir?).ok()?;

        match Self::read_status(&repository) {
            Ok(status) => Some(status),
            Err(e) => {
                tracing::error!(?e, "Failed to read git status");

                None
            }
        }
    }

    #[tracing::instrument(skip(repo), fields(paths_count = paths.len()), level = tracing::Level::DEBUG)]
    pub fn git_status_for_paths<TPath: AsRef<Path> + Debug>(
        repo: &Repository,
        paths: &[TPath],
    ) -> Result<Self> {
        let Some(workdir) = repo.workdir() else {
            return Ok(Self::default());
        };
        if paths.is_empty() {
            return Ok(Self::default());
        }
        let workdir = crate::path_utils::normalize(workdir.to_path_buf());

        let mut patterns = Vec::with_capacity(paths.len());
        for path in paths {
            let relative = path.as_ref().strip_prefix(&workdir)?;
            patterns.push(
                crate::path_utils::to_canonical_slashes(&relative.to_string_lossy()).into_owned(),
            );
        }

        // Every requested path gets an entry: clean ones are `CURRENT`
        let mut entries: AHashMap<String, Status> = patterns
            .iter()
            .map(|path| (path.clone(), Status::CURRENT))
            .collect();
        entries.extend(repo.changed_statuses(&patterns)?);
        Ok(Self::from_relative(repo, entries))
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

    use std::process::Command;

    fn git(dir: &Path, args: &[&str]) {
        let out = Command::new("git")
            .args([
                "-c",
                "user.name=t",
                "-c",
                "user.email=t@t",
                "-c",
                "commit.gpgsign=false",
            ])
            .args(args)
            .current_dir(dir)
            .output()
            .expect("git is installed");
        assert!(
            out.status.success(),
            "git {args:?}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
    }

    fn fixture() -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path();
        git(p, &["init", "-q", "-b", "main"]);
        std::fs::write(p.join("tracked.txt"), "one\n").unwrap();
        std::fs::write(p.join("clean.txt"), "same\n").unwrap();
        std::fs::write(p.join("gone.txt"), "bye\n").unwrap();
        std::fs::write(p.join(".gitignore"), "ignored.log\nbuild/\n").unwrap();
        git(p, &["add", "."]);
        git(p, &["commit", "-q", "-m", "init"]);
        dir
    }

    #[test]
    fn non_repositories_fail_to_open() {
        let dir = tempfile::tempdir().unwrap();
        assert!(Repository::open(dir.path()).is_err());
        assert!(GitDiscovery::discover(dir.path()).is_none());
    }

    #[test]
    fn status_matches_git() {
        let dir = fixture();
        let p = dir.path();
        std::fs::write(p.join("tracked.txt"), "two\n").unwrap(); // worktree modified
        std::fs::remove_file(p.join("gone.txt")).unwrap(); // worktree deleted
        std::fs::write(p.join("new.txt"), "n\n").unwrap(); // untracked
        std::fs::write(p.join("staged.txt"), "s\n").unwrap();
        git(p, &["add", "staged.txt"]); // index new
        std::fs::write(p.join("ignored.log"), "x\n").unwrap();

        let repo = Repository::open(p).unwrap();
        let changed = repo.changed_statuses(&[]).unwrap();
        assert!(changed["tracked.txt"].contains(Status::WT_MODIFIED));
        assert!(changed["gone.txt"].contains(Status::WT_DELETED));
        assert!(changed["new.txt"].contains(Status::WT_NEW));
        assert!(changed["staged.txt"].contains(Status::INDEX_NEW));
        assert!(!changed.contains_key("clean.txt"));
        assert!(!changed.contains_key("ignored.log"));
    }

    #[test]
    fn full_status_marks_clean_files_current() {
        let dir = fixture();
        let repo = Repository::open(dir.path()).unwrap();
        let cache = GitStatusCache::read_full_status(&repo).unwrap();
        let workdir = crate::path_utils::normalize(repo.workdir().unwrap().to_path_buf());
        assert_eq!(
            cache.lookup_status(&workdir.join("clean.txt")),
            Some(Status::CURRENT)
        );
        assert_eq!(cache.statuses_len(), 4); // 3 files + .gitignore
    }

    #[test]
    fn status_for_paths_is_limited_to_the_request() {
        let dir = fixture();
        let p = dir.path();
        std::fs::write(p.join("tracked.txt"), "two\n").unwrap();
        std::fs::write(p.join("new.txt"), "n\n").unwrap();
        let repo = Repository::open(p).unwrap();
        let workdir = crate::path_utils::normalize(repo.workdir().unwrap().to_path_buf());
        let cache = GitStatusCache::git_status_for_paths(
            &repo,
            &[workdir.join("tracked.txt"), workdir.join("clean.txt")],
        )
        .unwrap();
        assert_eq!(cache.statuses_len(), 2);
        assert!(
            cache
                .lookup_status(&workdir.join("tracked.txt"))
                .unwrap()
                .contains(Status::WT_MODIFIED)
        );
        assert_eq!(
            cache.lookup_status(&workdir.join("clean.txt")),
            Some(Status::CURRENT)
        );
        assert_eq!(cache.lookup_status(&workdir.join("new.txt")), None);
    }

    #[test]
    fn ignore_rules_are_honored() {
        let dir = fixture();
        let p = dir.path();
        std::fs::create_dir(p.join("build")).unwrap();
        std::fs::write(p.join("build/out.o"), "x").unwrap();
        std::fs::write(p.join("ignored.log"), "x").unwrap();
        let repo = Repository::open(p).unwrap();
        assert!(repo.is_path_ignored(&p.join("ignored.log")).unwrap());
        assert!(repo.is_path_ignored(&p.join("build/out.o")).unwrap());
        assert!(!repo.is_path_ignored(&p.join("tracked.txt")).unwrap());
    }

    #[test]
    fn linked_worktree_shares_the_main_checkout() {
        let dir = fixture();
        let p = dir.path();
        let wt = tempfile::tempdir().unwrap();
        let wt_path = wt.path().join("wt");
        git(
            p,
            &[
                "worktree",
                "add",
                "-q",
                wt_path.to_str().unwrap(),
                "-b",
                "feature",
            ],
        );
        let discovery = GitDiscovery::discover(&wt_path).unwrap();
        let shared = discovery.shared_base(&wt_path).unwrap();
        assert_eq!(shared, crate::path_utils::normalize(p.to_path_buf()));
        assert!(GitDiscovery::discover(p).unwrap().shared_base(p).is_none());
    }

    #[test]
    fn modified_statuses_are_detected() {
        assert!(is_modified_status(Status::WT_MODIFIED | Status::IGNORED));
        assert!(!is_modified_status(Status::CURRENT));
    }
}
