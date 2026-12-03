//! Revision-aware diffs.
use crate::{Change, Error, Result, commit, diff, pathspec, status, workdir, worktree};
use gix::{bstr::ByteSlice, prelude::ObjectIdExt};
use std::{
    collections::{BTreeMap, BTreeSet},
    ffi::OsString,
    path::{Path, PathBuf},
};

type Files = BTreeMap<String, (gix::ObjectId, gix::index::entry::Mode)>;

fn tree(repo: &gix::Repository, id: gix::ObjectId) -> Result<Files> {
    let object = id.attach(repo).object()?;
    let tree = object
        .peel_to_tree()
        .map_err(|_| Error::msg("blob diffs are not supported"))?;
    Ok(worktree::tree_files(&tree)?
        .into_iter()
        .map(|(p, (id, mode))| (p, (id, mode.into())))
        .collect())
}

#[allow(dead_code)]
pub(crate) fn tree_diff(
    repo: &gix::Repository,
    a: gix::ObjectId,
    b: gix::ObjectId,
) -> Result<String> {
    render_maps(repo, &tree(repo, a)?, &tree(repo, b)?, None)
}

fn render_maps(
    repo: &gix::Repository,
    old: &Files,
    new: &Files,
    limits: Option<&BTreeSet<String>>,
) -> Result<String> {
    let paths: BTreeSet<_> = old.keys().chain(new.keys()).collect();
    let mut output = String::new();
    for path in paths {
        if limits.is_some_and(|limits| !limits.contains(path)) {
            continue;
        }
        let side = |files: &Files| -> Result<Option<diff::Side>> {
            files
                .get(path)
                .map(|(id, mode)| {
                    diff::blob_side(repo, *id, *mode == gix::index::entry::Mode::FILE_EXECUTABLE)
                })
                .transpose()
        };
        output.push_str(&diff::render(
            path,
            side(old)?.as_ref(),
            side(new)?.as_ref(),
        )?);
    }
    Ok(output)
}

/// Diff revision trees, the index or the working tree, with literal path limits.
///
/// # Errors
/// Returns an error for ambiguous or unsupported revisions and unreadable paths.
#[allow(clippy::too_many_lines)]
pub fn revision_diff(
    repo: &gix::Repository,
    cwd: &Path,
    cached: bool,
    args: &[OsString],
) -> Result<String> {
    let root = workdir(repo)?;
    let cwd = std::fs::canonicalize(cwd)?;
    let separator = args.iter().position(|arg| arg == "--");
    let mut revisions = Vec::new();
    let mut paths = Vec::new();
    let mut in_paths = false;
    for (i, arg) in args.iter().enumerate() {
        if separator == Some(i) {
            in_paths = true;
            continue;
        }
        let word = arg
            .to_str()
            .ok_or_else(|| Error::msg(format!("'{}' is not valid UTF-8", arg.to_string_lossy())))?;
        if in_paths {
            if separator.is_none() {
                let relative = commit::repo_relative(&root, &cwd, Path::new(word))?;
                let exists = std::fs::symlink_metadata(cwd.join(word)).is_ok()
                    || repo.open_index().is_ok_and(|index| {
                        index.entries().iter().any(|e| {
                            commit::matches(&relative, e.path(&index).to_str_lossy().as_ref())
                        })
                    });
                if !exists {
                    return Err(Error::msg(format!("bad revision or path '{word}'")));
                }
            }
            paths.push(PathBuf::from(arg));
            continue;
        }
        match repo.rev_parse(word) {
            Ok(spec) => {
                if separator.is_none() && std::fs::symlink_metadata(cwd.join(word)).is_ok() {
                    return Err(Error::msg(format!(
                        "ambiguous argument '{word}': both revision and filename; use '--'"
                    )));
                }
                match spec.detach() {
                    gix::revision::plumbing::Spec::Include(id) => revisions.push(id),
                    gix::revision::plumbing::Spec::Range { from, to } => {
                        revisions.extend([from, to]);
                    }
                    _ => return Err(Error::msg(format!("unsupported revision '{word}'"))),
                }
            }
            Err(_) if separator.is_some_and(|pos| i < pos) => {
                return Err(Error::msg(format!("bad revision '{word}'")));
            }
            Err(_) => {
                let relative = commit::repo_relative(&root, &cwd, Path::new(word))?;
                let exists = std::fs::symlink_metadata(cwd.join(word)).is_ok()
                    || repo.open_index().is_ok_and(|index| {
                        index.entries().iter().any(|e| {
                            commit::matches(&relative, e.path(&index).to_str_lossy().as_ref())
                        })
                    });
                if !exists {
                    return Err(Error::msg(format!("bad revision or path '{word}'")));
                }
                in_paths = true;
                paths.push(PathBuf::from(arg));
            }
        }
    }
    if revisions.len() > 2 || (cached && revisions.len() == 2) {
        return Err(Error::msg("too many revisions"));
    }
    if revisions.is_empty() {
        return diff::diff(repo, cached, &paths, &cwd);
    }
    let old = tree(repo, revisions[0])?;
    if revisions.len() == 2 {
        let other = tree(repo, revisions[1])?;
        let all: BTreeSet<_> = old.keys().chain(other.keys()).cloned().collect();
        let limits = if paths.is_empty() {
            None
        } else {
            Some(pathspec::select(
                &pathspec::resolve_specs(&root, &cwd, &paths)?,
                &all,
                false,
            )?)
        };
        return render_maps(repo, &old, &other, limits.as_ref());
    }
    let mut index_files = Files::new();
    let index = commit::load_index(repo)?;
    for entry in index.entries() {
        let raw = entry.path(&index);
        let path = raw
            .to_str()
            .map_err(|_| Error::msg(format!("'{raw}' is not valid UTF-8")))?;
        worktree::validate_path(path)?;
        if entry.stage_raw() != 0 {
            return Err(Error::msg(format!("path '{path}' is unmerged")));
        }
        if entry.mode == gix::index::entry::Mode::COMMIT {
            return Err(Error::msg(format!(
                "'{path}' is a submodule (not supported)"
            )));
        }
        if entry.stage_raw() == 0 {
            index_files.insert(path.to_owned(), (entry.id, entry.mode));
        }
    }
    let other = if revisions.len() == 2 {
        tree(repo, revisions[1])?
    } else {
        index_files.clone()
    };
    let all: BTreeSet<_> = old.keys().chain(other.keys()).cloned().collect();
    let limits = if paths.is_empty() {
        None
    } else {
        Some(pathspec::select(
            &pathspec::resolve_specs(&root, &cwd, &paths)?,
            &all,
            false,
        )?)
    };
    if cached || revisions.len() == 2 {
        return render_maps(repo, &old, &other, limits.as_ref());
    }
    let changes: BTreeMap<_, _> = status(repo)?
        .into_iter()
        .map(|e| (e.path, e.unstaged))
        .collect();
    let mut output = String::new();
    for path in &all {
        if limits.as_ref().is_some_and(|l| !l.contains(path)) {
            continue;
        }
        let before = old
            .get(path)
            .map(|(id, mode)| {
                diff::blob_side(repo, *id, *mode == gix::index::entry::Mode::FILE_EXECUTABLE)
            })
            .transpose()?;
        let after = if index_files.contains_key(path)
            && matches!(
                changes.get(path).copied().flatten(),
                Some(Change::Modified | Change::Deleted | Change::TypeChange)
            ) {
            diff::worktree_side(repo, &root, path)?
        } else {
            index_files
                .get(path)
                .map(|(id, mode)| {
                    diff::blob_side(repo, *id, *mode == gix::index::entry::Mode::FILE_EXECUTABLE)
                })
                .transpose()?
        };
        output.push_str(&diff::render(path, before.as_ref(), after.as_ref())?);
    }
    Ok(output)
}
