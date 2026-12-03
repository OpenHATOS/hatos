//! Remove tracked paths from the index and optionally the worktree.
use crate::{Change, Error, Result, commit, pathspec, status, workdir, worktree};
use gix::{
    bstr::ByteSlice,
    index::entry::{Flags, Mode},
};
use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
};

/// Options for removing paths.
#[derive(Default)]
pub struct RemoveOptions {
    pub cached: bool,
    pub recursive: bool,
    pub force: bool,
}

/// Remove tracked paths and return their names.
///
/// # Errors
/// Returns an error when a path is unsafe or cannot be removed.
#[allow(clippy::too_many_lines)]
pub fn remove(
    repo: &gix::Repository,
    cwd: &Path,
    specs: &[PathBuf],
    options: &RemoveOptions,
) -> Result<Vec<String>> {
    let root = workdir(repo)?;
    let cwd = std::fs::canonicalize(cwd)?;
    let specs = pathspec::resolve_specs(&root, &cwd, specs)?;
    let lock = worktree::IndexLock::acquire(repo)?;
    let mut index = commit::load_index(repo)?;
    let mut entries = BTreeMap::new();
    let mut conflicts = std::collections::BTreeSet::new();
    let mut gitlinks = std::collections::BTreeSet::new();
    let mut skipped = std::collections::BTreeSet::new();
    for entry in index.entries() {
        let raw = entry.path(&index);
        let name = raw
            .to_str()
            .map_err(|_| Error::msg(format!("'{raw}' is not valid UTF-8")))?
            .to_owned();
        worktree::validate_path(&name)?;
        if entry.flags.contains(Flags::SKIP_WORKTREE) {
            skipped.insert(name.clone());
        }
        if entry.mode == Mode::COMMIT {
            gitlinks.insert(name.clone());
        }
        if entry.stage_raw() != 0 {
            conflicts.insert(name.clone());
        }
        entries.insert(name, (entry.id, entry.mode, entry.flags));
    }
    let selected = pathspec::select(&specs, entries.keys(), true)?;
    for (spec, relative) in &specs {
        if !options.recursive
            && selected.iter().any(|p| {
                relative.is_empty()
                    || p.strip_prefix(relative)
                        .is_some_and(|rest| rest.starts_with('/'))
            })
        {
            return Err(Error::msg(format!(
                "not removing '{spec}' recursively without -r"
            )));
        }
    }
    let head = match repo.head_commit() {
        Ok(c) => worktree::tree_files(&c.tree()?)?,
        Err(_) => BTreeMap::new(),
    };
    let changes: BTreeMap<_, _> = status(repo)?
        .into_iter()
        .map(|e| (e.path, e.unstaged))
        .collect();
    for path in &selected {
        let (id, mode, flags) = entries[path];
        if skipped.contains(path) {
            return Err(Error::msg(format!(
                "'{path}' has skip-worktree set (not supported)"
            )));
        }
        if gitlinks.contains(path) {
            return Err(Error::msg(format!(
                "'{path}' is a submodule (not supported)"
            )));
        }
        let missing = worktree::missing_beneath_file(&root, path)?;
        if missing
            || conflicts.contains(path)
            || options.force
            || matches!(
                worktree::classify(&root, path)?,
                worktree::Entry::Missing | worktree::Entry::Dir
            )
        {
            continue;
        }
        let staged = head
            .get(path)
            .is_none_or(|(old, oldmode)| *old != id || Mode::from(*oldmode) != mode);
        let local = matches!(
            changes.get(path).copied().flatten(),
            Some(Change::Modified | Change::TypeChange)
        );
        if staged && local && !(options.cached && flags.contains(Flags::INTENT_TO_ADD)) {
            return Err(Error::msg(format!(
                "'{path}' has staged content different from both the file and the HEAD"
            )));
        }
        if !options.cached && staged {
            return Err(Error::msg(format!(
                "'{path}' has changes staged in the index"
            )));
        }
        if !options.cached && local {
            return Err(Error::msg(format!("'{path}' has local modifications")));
        }
    }
    if !options.cached {
        for path in &selected {
            if !worktree::missing_beneath_file(&root, path)?
                && matches!(
                    worktree::classify(&root, path)?,
                    worktree::Entry::File { .. } | worktree::Entry::Symlink(_)
                )
            {
                worktree::remove_and_prune(&root, path)?;
            }
        }
    }
    index.remove_entries(|_, path, _| selected.contains(path.to_str_lossy().as_ref()));
    lock.publish(&index)?;
    Ok(selected.into_iter().collect())
}
