//! Restore tracked paths from the index or a tree.

use crate::{Error, Result, commit, pathspec, workdir, worktree};
use gix::bstr::{BStr, ByteSlice};
use gix::index::entry::{Flags, Mode, Stat};
use std::{
    collections::{BTreeMap, BTreeSet},
    path::{Path, PathBuf},
};

/// Destinations and optional source for restore.
#[derive(Default)]
pub struct RestoreOptions {
    pub staged: bool,
    pub worktree: bool,
    pub source: Option<String>,
}

/// Restore selected paths from the index or a revision tree.
///
/// # Errors
/// Returns an error for invalid paths, conflicting entries, or I/O failures.
#[allow(clippy::too_many_lines, clippy::collapsible_if)]
pub fn restore(
    repo: &gix::Repository,
    cwd: &Path,
    specs: &[PathBuf],
    options: &RestoreOptions,
) -> Result<()> {
    let root = workdir(repo)?;
    let confined = worktree::Worktree::open(&root)?;
    let cwd = std::fs::canonicalize(cwd)?;
    let specs = pathspec::resolve_specs(&root, &cwd, specs)?;
    let lock = worktree::IndexLock::acquire(repo)?;
    let mut index = commit::load_index(repo)?;
    let before = index.clone();
    let mut original = BTreeMap::new();
    let mut conflicts = BTreeSet::new();
    let mut skipped = BTreeSet::new();
    for entry in index.entries() {
        let bytes = entry.path(&index);
        let path = bytes
            .to_str()
            .map_err(|_| Error::msg(format!("'{bytes}' is not valid UTF-8")))?
            .to_owned();
        worktree::validate_path(&path)?;
        if entry.flags.contains(Flags::SKIP_WORKTREE) {
            skipped.insert(path.clone());
        }
        if entry.mode == Mode::COMMIT {
            return Err(Error::msg(format!(
                "'{path}' is a submodule (not supported)"
            )));
        }
        if entry.stage_raw() == 0 {
            original.insert(path, (entry.id, entry.mode, entry.stat));
        } else {
            conflicts.insert(path.clone());
            original
                .entry(path)
                .or_insert((entry.id, entry.mode, Stat::default()));
        }
    }
    let tree_backed = options.source.is_some() || options.staged;
    let source = if tree_backed {
        let rev = options.source.as_deref().unwrap_or("HEAD");
        let tree = repo
            .rev_parse_single(rev)
            .map_err(|_| Error::msg(format!("could not resolve {rev}")))?
            .object()?
            .peel_to_tree()?;
        worktree::tree_files(&tree)?
            .into_iter()
            .map(|(p, (id, mode))| (p, (id, Mode::from(mode))))
            .collect::<BTreeMap<_, _>>()
    } else {
        BTreeMap::new()
    };
    let mut candidates: BTreeSet<String> = original.keys().cloned().collect();
    candidates.extend(source.keys().cloned());
    let selected = pathspec::select(&specs, &candidates, true)?;
    for path in &selected {
        if skipped.contains(path) {
            return Err(Error::msg(format!(
                "'{path}' has skip-worktree set (not supported)"
            )));
        }
    }
    if tree_backed {
        for path in &selected {
            let overlaps = |other: &String| {
                other != path && (commit::matches(path, other) || commit::matches(other, path))
            };
            if (original.contains_key(path) && source.keys().any(overlaps))
                || (source.contains_key(path) && original.keys().any(overlaps))
            {
                return Err(Error::msg(format!(
                    "restore: path {path} changes between file and directory; not supported"
                )));
            }
        }
    }
    if options.staged {
        let mut proposed: BTreeSet<_> = original
            .keys()
            .filter(|p| !selected.contains(*p))
            .cloned()
            .collect();
        proposed.extend(selected.iter().filter(|p| source.contains_key(*p)).cloned());
        for path in &proposed {
            let mut parent = Path::new(path).parent();
            while let Some(part) = parent.filter(|p| !p.as_os_str().is_empty()) {
                if part.to_str().is_some_and(|name| proposed.contains(name)) {
                    return Err(Error::msg(format!(
                        "restore: path {path} changes between file and directory; not supported"
                    )));
                }
                parent = part.parent();
            }
        }
    }
    let work = options.worktree || !options.staged;
    for path in &selected {
        if work {
            let mut parent = Path::new(path).parent();
            while let Some(part) = parent.filter(|part| !part.as_os_str().is_empty()) {
                if let Some(rel) = part.to_str()
                    && selected.contains(rel)
                    && !source.contains_key(rel)
                    && matches!(confined.classify(rel), Ok(worktree::Entry::File { .. }))
                {
                    return Err(Error::msg(format!(
                        "restore: path {rel} changes between file and directory; not supported"
                    )));
                }
                parent = part.parent();
            }
        }
        // Walk parents using no-follow directory descriptors.
        let _ = confined.exists(path)?;
        if work && !tree_backed && conflicts.contains(path) {
            return Err(Error::msg(format!("path '{path}' is unmerged")));
        }
        if work
            && matches!(confined.classify(path)?, worktree::Entry::Dir)
            && (if tree_backed {
                source.contains_key(path)
            } else {
                original.contains_key(path)
            })
        {
            if selected
                .iter()
                .any(|other| other.starts_with(&format!("{path}/")))
            {
                return Err(Error::msg(format!(
                    "restore: path {path} changes between file and directory; not supported"
                )));
            }
            if !confined.dir_empty(path)? {
                return Err(Error::msg(format!("'{path}' is in the way")));
            }
        }
    }
    if work {
        for path in &selected {
            let value = if tree_backed {
                source.get(path).copied()
            } else {
                original.get(path).map(|(id, mode, _)| (*id, *mode))
            };
            if let Some((id, mode)) = value {
                let blob = repo.find_blob(id)?;
                if mode == Mode::SYMLINK {
                    worktree::validate_symlink(&blob.data)?;
                }
            }
        }
    }
    if options.staged {
        index.remove_entries(|_, path, _| selected.contains(path.to_str_lossy().as_ref()));
        for path in &selected {
            if let Some(&(id, mode)) = source.get(path) {
                let stat = original
                    .get(path)
                    .filter(|(old, oldmode, _)| {
                        *old == id && *oldmode == mode && !conflicts.contains(path)
                    })
                    .map_or_else(Stat::default, |(_, _, stat)| *stat);
                index.dangerously_push_entry(
                    stat,
                    id,
                    Flags::empty(),
                    mode,
                    BStr::new(path.as_bytes()),
                );
            }
        }
        index.sort_entries();
    }
    if work {
        for path in &selected {
            if tree_backed
                && !source.contains_key(path)
                && matches!(
                    confined.classify(path)?,
                    worktree::Entry::File { .. } | worktree::Entry::Symlink(_)
                )
            {
                confined.remove_and_prune(path)?;
            }
        }
        for path in &selected {
            let value = if tree_backed {
                source.get(path).copied()
            } else {
                original.get(path).map(|(id, mode, _)| (*id, *mode))
            };
            if let Some((id, mode)) = value {
                if matches!(confined.classify(path)?, worktree::Entry::Dir) {
                    confined.remove_dir(path)?;
                }
                let stat = confined.write_blob(repo, path, id, mode)?;
                if (options.staged || options.source.is_none())
                    && let Ok(position) = index.entry_index_by_path(path.as_str().into())
                {
                    let entry = &mut index.entries_mut()[position];
                    if entry.id == id && entry.mode == mode {
                        entry.stat = stat;
                    }
                }
            }
        }
    }
    let changed = before.entries().len() != index.entries().len()
        || before
            .entries()
            .iter()
            .zip(index.entries())
            .any(|(old, new)| {
                old.path(&before) != new.path(&index)
                    || old.id != new.id
                    || old.mode != new.mode
                    || old.flags != new.flags
                    || old.stat != new.stat
            });
    if changed {
        lock.publish(&index)?;
    }
    Ok(())
}
