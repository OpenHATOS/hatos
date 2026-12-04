//! `hgit branch` and `checkout`.

use crate::{Change, Error, Result, status, workdir, worktree};
use gix::bstr::ByteSlice;
use gix::refs::transaction::{Change as RefChange, LogChange, PreviousValue, RefEdit, RefLog};
use std::{collections::BTreeMap, path::Path};

/// Names of the local branches, sorted.
///
/// # Errors
///
/// Returns an error if the references cannot be read.
pub fn branches(repo: &gix::Repository) -> Result<Vec<String>> {
    let mut names = Vec::new();
    for reference in repo.references()?.local_branches()? {
        let reference = reference.map_err(|e| Error::msg(e.to_string()))?;
        names.push(reference.name().shorten().to_string());
    }
    names.sort();
    Ok(names)
}

fn branch_name(name: &str) -> Result<gix::refs::FullName> {
    gix::refs::FullName::try_from(format!("refs/heads/{name}"))
        .map_err(|_| Error::msg(format!("'{name}' is not a valid branch name")))
}

/// Create branch `name` at `start` (a branch, tag or commit id), or at HEAD.
///
/// # Errors
///
/// Returns an error if the name is invalid or taken, or `start` is unknown.
pub fn create_branch(repo: &gix::Repository, name: &str, start: Option<&str>) -> Result<()> {
    let full = branch_name(name)?;
    let id = match start {
        Some(start) => {
            repo.rev_parse_single(start)
                .map_err(|_| Error::msg(format!("unknown revision '{start}'")))?
                .object()?
                .peel_to_commit()?
                .id
        }
        None => repo
            .head_id()
            .map_err(|_| Error::msg("cannot create a branch before the first commit"))?
            .detach(),
    };
    repo.reference(
        full,
        id,
        PreviousValue::MustNotExist,
        format!("branch: Created from {}", start.unwrap_or("HEAD")),
    )
    .map_err(|_| Error::msg(format!("a branch named '{name}' already exists")))?;
    Ok(())
}

fn flatten(
    tree: &gix::Tree<'_>,
) -> Result<BTreeMap<String, (gix::ObjectId, gix::object::tree::EntryMode)>> {
    let mut recorder = gix::traverse::tree::Recorder::default();
    tree.traverse().breadthfirst(&mut recorder)?;
    let mut files = BTreeMap::new();
    for entry in recorder.records {
        // HATOS: tree entries are untrusted (a remote can plant `..`, absolute
        // or `.git/hooks` paths), so validate every one, directories included.
        let path = entry.filepath.to_string();
        worktree::validate_tree_path(&path)?;
        if !entry.mode.is_tree() && !entry.mode.is_commit() {
            files.insert(path, (entry.oid, entry.mode));
        }
    }
    Ok(files)
}

fn set_head(repo: &gix::Repository, target: gix::refs::Target, message: String) -> Result<()> {
    repo.edit_reference(RefEdit {
        change: RefChange::Update {
            log: LogChange {
                mode: RefLog::AndReference,
                force_create_reflog: false,
                message: message.into(),
            },
            expected: PreviousValue::Any,
            new: target,
        },
        name: "HEAD".try_into().map_err(|_| Error::msg("invalid HEAD"))?,
        deref: false,
    })?;
    Ok(())
}

type Files = BTreeMap<String, (gix::ObjectId, gix::object::tree::EntryMode)>;

/// Resolve `target` to a local branch (kept as a symbolic HEAD) or a commit.
fn resolve(
    repo: &gix::Repository,
    target: &str,
) -> Result<(Option<gix::refs::FullName>, gix::ObjectId)> {
    let full = format!("refs/heads/{target}");
    if let Some(reference) = repo.try_find_reference(full.as_str()).ok().flatten() {
        return Ok((Some(branch_name(target)?), reference.id().detach()));
    }
    let id = repo
        .rev_parse_single(target)
        .map_err(|_| {
            Error::msg(format!(
                "pathspec '{target}' did not match any branch or commit"
            ))
        })?
        .object()?
        .peel_to_commit()?
        .id;
    Ok((None, id))
}

fn require_clean(repo: &gix::Repository) -> Result<()> {
    let dirty: Vec<String> = status(repo)?
        .into_iter()
        .filter(|e| e.staged.is_some() || matches!(e.unstaged, Some(c) if c != Change::Untracked))
        .map(|e| e.path)
        .collect();
    if dirty.is_empty() {
        return Ok(());
    }
    Err(Error::msg(format!(
        "your local changes would be overwritten by checkout; commit them first:\n  {}",
        dirty.join("\n  ")
    )))
}

/// Move the working tree from the `old` file set to `new`, byte for byte.
fn apply(repo: &gix::Repository, root: &Path, old: &Files, new: &Files) -> Result<()> {
    use std::os::unix::fs::PermissionsExt;

    for path in new.keys() {
        if !old.contains_key(path) && std::fs::symlink_metadata(root.join(path)).is_ok() {
            return Err(Error::msg(format!(
                "untracked file '{path}' would be overwritten by checkout"
            )));
        }
    }
    for path in old.keys().filter(|path| !new.contains_key(*path)) {
        // Never delete through a symbolic-link ancestor.
        if worktree::check_parents(root, path).is_err() {
            continue;
        }
        let absolute = root.join(path);
        let _ = std::fs::remove_file(&absolute);
        let mut parent = absolute.parent();
        while let Some(dir) = parent.filter(|dir| *dir != root) {
            if std::fs::remove_dir(dir).is_err() {
                break;
            }
            parent = dir.parent();
        }
    }
    for (path, (id, mode)) in new {
        if old.get(path) == Some(&(*id, *mode)) {
            continue;
        }
        worktree::check_parents(root, path)?;
        let absolute = root.join(path);
        if let Some(parent) = absolute.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let blob = repo.find_blob(*id)?;
        let _ = std::fs::remove_file(&absolute);
        if mode.is_link() {
            use std::os::unix::ffi::OsStrExt;
            std::os::unix::fs::symlink(std::ffi::OsStr::from_bytes(&blob.data), &absolute)?;
        } else {
            std::fs::write(&absolute, &blob.data)?;
            let bits = if mode.is_executable() { 0o755 } else { 0o644 };
            std::fs::set_permissions(&absolute, std::fs::Permissions::from_mode(bits))?;
        }
    }
    Ok(())
}

/// Rebuild the index from `tree`, recording the stat of every file on disk.
fn rebuild_index(repo: &gix::Repository, root: &Path, tree: gix::ObjectId) -> Result<()> {
    let mut index = repo.index_from_tree(&tree)?;
    let paths: Vec<_> = index
        .entries()
        .iter()
        .map(|entry| entry.path(&index).to_owned())
        .collect();
    for (entry, path) in index.entries_mut().iter_mut().zip(paths) {
        let Ok(relative) = gix::path::from_bstr(path.as_slice().as_bstr()) else {
            continue;
        };
        let metadata = gix::index::fs::Metadata::from_path_no_follow(&root.join(relative));
        if let Ok(stat) = metadata
            .map_err(|_| ())
            .and_then(|m| gix::index::entry::Stat::from_fs(&m).map_err(|_| ()))
        {
            entry.stat = stat;
        }
    }
    crate::write_index(&mut index)?;
    Ok(())
}

/// Switch to a branch or commit, or with `create` make a branch at HEAD and
/// switch to it. Refuses when tracked files have uncommitted changes or an
/// untracked file is in the way.
///
/// Files are written byte for byte: no line-ending conversion, filters or
/// submodule updates.
///
/// # Errors
///
/// Returns an error if the target is unknown or the working tree is not clean.
pub fn checkout(repo: &gix::Repository, target: &str, create: bool) -> Result<()> {
    if create {
        create_branch(repo, target, None)?;
        return set_head(
            repo,
            gix::refs::Target::Symbolic(branch_name(target)?),
            format!("checkout: moving to {target}"),
        );
    }
    let (branch, commit_id) = resolve(repo, target)?;
    require_clean(repo)?;

    let root = workdir(repo)?;
    let new_tree = repo.find_commit(commit_id)?.tree()?;
    let old = match repo.head_commit() {
        Ok(commit) => flatten(&commit.tree()?)?,
        Err(_) => BTreeMap::new(),
    };
    // Validate the whole new tree before touching the working tree.
    let new = flatten(&new_tree)?;
    apply(repo, &root, &old, &new)?;
    rebuild_index(repo, &root, new_tree.id)?;

    let (head, name) = match branch {
        Some(full) => (gix::refs::Target::Symbolic(full), target.to_owned()),
        None => (
            gix::refs::Target::Object(commit_id),
            commit_id.to_hex_with_len(7).to_string(),
        ),
    };
    set_head(repo, head, format!("checkout: moving to {name}"))
}
