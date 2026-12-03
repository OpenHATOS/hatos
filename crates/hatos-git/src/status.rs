//! `hgit status`: HEAD to index and index to working tree.

use crate::{Error, Result};
use gix::bstr::ByteSlice;
use std::collections::BTreeMap;

/// How a path changed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Change {
    Added,
    Modified,
    Deleted,
    TypeChange,
    Conflicted,
    Untracked,
}

impl Change {
    /// The one-letter code used by `git status --short`.
    #[must_use]
    pub fn letter(self) -> char {
        match self {
            Self::Added => 'A',
            Self::Modified => 'M',
            Self::Deleted => 'D',
            Self::TypeChange => 'T',
            Self::Conflicted => 'U',
            Self::Untracked => '?',
        }
    }
}

/// One changed path with its staged and unstaged state.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StatusEntry {
    pub path: String,
    /// HEAD compared with the index.
    pub staged: Option<Change>,
    /// Index compared with the working tree, including untracked files.
    pub unstaged: Option<Change>,
}

fn slot<'a>(
    entries: &'a mut BTreeMap<String, StatusEntry>,
    path: &gix::bstr::BStr,
) -> &'a mut StatusEntry {
    let path = path.to_str_lossy().into_owned();
    entries.entry(path.clone()).or_insert(StatusEntry {
        path,
        staged: None,
        unstaged: None,
    })
}

/// The checked-out branch name, or `None` when HEAD is detached.
#[must_use]
pub fn current_branch(repo: &gix::Repository) -> Option<String> {
    repo.head_name()
        .ok()
        .flatten()
        .map(|name| name.shorten().to_string())
}

/// Changed paths, sorted. Ignored files and renames are not reported.
///
/// # Errors
///
/// Returns an error if the index or working tree cannot be read.
pub fn status(repo: &gix::Repository) -> Result<Vec<StatusEntry>> {
    use gix::status::index_worktree::Item as Worktree;
    use gix::status::plumbing::index_as_worktree::{Change as Wt, EntryStatus};
    use gix::status::{Item, UntrackedFiles};

    let platform = repo
        .status(gix::progress::Discard)?
        .untracked_files(UntrackedFiles::Files)
        .index_worktree_rewrites(None)
        .tree_index_track_renames(gix::status::tree_index::TrackRenames::Disabled)
        .index_worktree_submodules(None::<gix::status::Submodule>);
    let mut entries: BTreeMap<String, StatusEntry> = BTreeMap::new();
    for item in platform.into_iter(Vec::<gix::bstr::BString>::new())? {
        match item? {
            Item::TreeIndex(change) => {
                use gix::diff::index::ChangeRef as C;
                let kind = match &change {
                    C::Addition { .. } => Change::Added,
                    C::Deletion { .. } => Change::Deleted,
                    C::Modification { .. } | C::Rewrite { .. } => Change::Modified,
                };
                slot(&mut entries, change.location()).staged = Some(kind);
            }
            Item::IndexWorktree(Worktree::Modification {
                rela_path, status, ..
            }) => {
                let kind = match status {
                    EntryStatus::Conflict { .. } => Change::Conflicted,
                    EntryStatus::IntentToAdd => {
                        slot(&mut entries, rela_path.as_ref()).staged = Some(Change::Added);
                        continue;
                    }
                    EntryStatus::NeedsUpdate(_) => continue,
                    EntryStatus::Change(Wt::Removed) => Change::Deleted,
                    EntryStatus::Change(Wt::Type { .. }) => Change::TypeChange,
                    EntryStatus::Change(_) => Change::Modified,
                };
                slot(&mut entries, rela_path.as_ref()).unstaged = Some(kind);
            }
            Item::IndexWorktree(Worktree::DirectoryContents { entry, .. }) => {
                if matches!(entry.status, gix::dir::entry::Status::Untracked) {
                    slot(&mut entries, entry.rela_path.as_ref()).unstaged = Some(Change::Untracked);
                }
            }
            Item::IndexWorktree(Worktree::Rewrite { .. }) => {
                return Err(Error::msg("unexpected rename in status"));
            }
        }
    }
    Ok(entries.into_values().collect())
}
