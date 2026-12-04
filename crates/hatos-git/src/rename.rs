//! Move tracked files and directories within a worktree.
use crate::{Error, Result, commit, pathspec, workdir, worktree};
use gix::{
    bstr::{BStr, ByteSlice},
    index::entry::{Flags, Mode, Stat},
};
use std::{
    collections::{BTreeMap, BTreeSet},
    path::{Path, PathBuf},
};

type Entry = (gix::ObjectId, Mode, Flags, u32);

/// Move tracked paths, preserving index contents and invalidating stat data.
///
/// # Errors
/// Returns an error if a source or destination is invalid or cannot be moved.
#[allow(clippy::too_many_lines)]
pub fn rename(
    repo: &gix::Repository,
    cwd: &Path,
    sources: &[PathBuf],
    destination: &Path,
    force: bool,
) -> Result<()> {
    let root = workdir(repo)?;
    let confined = worktree::Worktree::open(&root)?;
    let cwd = std::fs::canonicalize(cwd)?;
    let specs = pathspec::resolve_specs(&root, &cwd, sources)?;
    let dst = pathspec::resolve_specs(&root, &cwd, &[destination.to_path_buf()])?
        .remove(0)
        .1;
    let lock = worktree::IndexLock::acquire(repo)?;
    let mut index = commit::load_index(repo)?;
    let mut entries = BTreeMap::<String, Entry>::new();
    let mut gitlinks = BTreeSet::new();
    for entry in index.entries() {
        let raw = entry.path(&index);
        let path = raw
            .to_str()
            .map_err(|_| Error::msg(format!("'{raw}' is not valid UTF-8")))?
            .to_owned();
        worktree::validate_path(&path)?;
        if entry.mode == Mode::COMMIT {
            gitlinks.insert(path.clone());
        }
        entries.insert(path, (entry.id, entry.mode, entry.flags, entry.stage_raw()));
    }
    worktree::check_parents(&root, &dst)?;
    let destination_is_dir = matches!(worktree::classify(&root, &dst)?, worktree::Entry::Dir);
    if sources.len() > 1 && !destination_is_dir {
        return Err(Error::msg("destination is not a directory"));
    }
    let mut moves = Vec::new();
    let mut targets = BTreeSet::new();
    for (display, source) in &specs {
        if source.is_empty() {
            return Err(Error::msg("cannot move the repository root"));
        }
        worktree::check_parents(&root, source)?;
        let matched: Vec<_> = entries
            .keys()
            .filter(|p| commit::matches(source, p))
            .cloned()
            .collect();
        let base = Path::new(source)
            .file_name()
            .ok_or_else(|| Error::msg("invalid source"))?;
        let target = if destination_is_dir {
            Path::new(&dst).join(base).to_string_lossy().into_owned()
        } else {
            dst.clone()
        };
        if matched.is_empty() {
            return Err(Error::msg(format!(
                "not under version control, source={display}, destination={target}"
            )));
        }
        for path in &matched {
            worktree::check_parents(&root, path)?;
            let (_, _, _, stage) = entries[path];
            if gitlinks.contains(path) {
                return Err(Error::msg(format!(
                    "'{path}' is a submodule (not supported)"
                )));
            }
            if stage != 0 {
                return Err(Error::msg(format!("'{path}' is conflicted")));
            }
        }
        let source_kind = worktree::classify(&root, source)?;
        if matches!(source_kind, worktree::Entry::Missing) {
            return Err(Error::msg(format!("source '{source}' does not exist")));
        }
        if matches!(source_kind, worktree::Entry::Dir) && commit::matches(source, &target) {
            return Err(Error::msg("can not move directory into itself"));
        }
        if !targets.insert(target.clone()) {
            return Err(Error::msg("multiple sources for the same target"));
        }
        worktree::check_parents(&root, &target)?;
        let parent = Path::new(&target).parent().unwrap_or(Path::new(""));
        if !root.join(parent).is_dir() {
            return Err(Error::msg("destination directory does not exist"));
        }
        if gitlinks.contains(&target) {
            return Err(Error::msg(format!(
                "'{target}' is a submodule (not supported)"
            )));
        }
        let destination_kind = worktree::classify(&root, &target)?;
        let disk_exists = !matches!(destination_kind, worktree::Entry::Missing);
        let index_exists = entries
            .keys()
            .any(|p| commit::matches(&target, p) || commit::matches(p, &target));
        let both_files = !matches!(source_kind, worktree::Entry::Dir)
            && !matches!(destination_kind, worktree::Entry::Dir);
        if (disk_exists || index_exists)
            && !(force
                && both_files
                && !entries.keys().any(|p| {
                    p != &target && (commit::matches(&target, p) || commit::matches(p, &target))
                }))
        {
            return Err(Error::msg(format!("destination exists: {target}")));
        }
        moves.push((source.clone(), target, matched));
    }
    for (i, (a, _, _)) in moves.iter().enumerate() {
        for (b, _, _) in moves.iter().skip(i + 1) {
            if commit::matches(a, b) || commit::matches(b, a) {
                return Err(Error::msg(format!("overlapping sources '{a}' and '{b}'")));
            }
        }
    }
    let mut remove = BTreeSet::new();
    let mut additions = Vec::new();
    for (source, target, paths) in &moves {
        for path in paths {
            let suffix = &path[source.len()..];
            let new = format!("{target}{suffix}");
            if !targets.insert(new.clone()) && new != *target {
                return Err(Error::msg("multiple sources for the same target"));
            }
            remove.insert(path.clone());
            remove.insert(new.clone());
            additions.push((new, entries[path]));
        }
    }
    for (source, target, _) in &moves {
        confined.rename(source, target)?;
    }
    index.remove_entries(|_, path, _| remove.contains(path.to_str_lossy().as_ref()));
    for (path, (id, mode, flags, _)) in additions {
        index.dangerously_push_entry(Stat::default(), id, flags, mode, BStr::new(path.as_bytes()));
    }
    index.sort_entries();
    lock.publish(&index)
}
