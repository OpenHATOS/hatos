//! `hgit branch` and `checkout`.

use crate::{Change, Error, Result, status, workdir, worktree};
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
        if !entry.mode.is_tree()
            && !entry.mode.is_commit()
            && files
                .insert(path.clone(), (entry.oid, entry.mode))
                .is_some()
        {
            return Err(Error::msg(format!("duplicate tree path '{path}'")));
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
    let worktree = worktree::Worktree::open(root)?;
    for (path, (id, mode)) in new {
        let mut parent = Path::new(path).parent();
        let mut blocked = false;
        while let Some(part) = parent.filter(|p| !p.as_os_str().is_empty()) {
            let name = part
                .to_str()
                .ok_or_else(|| Error::msg("invalid tree path"))?;
            if new.contains_key(name) {
                return Err(Error::msg(format!("'{name}' is in the way")));
            }
            if old.contains_key(name) && !new.contains_key(name) {
                if !matches!(worktree.classify(name)?, worktree::Entry::File { .. }) {
                    return Err(Error::msg(format!("'{name}' is in the way")));
                }
                blocked = true;
            }
            parent = part.parent();
        }
        let blob = repo.find_blob(*id)?;
        if gix::index::entry::Mode::from(*mode) == gix::index::entry::Mode::SYMLINK {
            worktree::validate_symlink(&blob.data)?;
        }
        if !old.contains_key(path) && !blocked && worktree.exists(path)? {
            return Err(Error::msg(format!(
                "untracked file '{path}' would be overwritten by checkout"
            )));
        }
    }
    for path in old.keys().filter(|path| !new.contains_key(*path)) {
        worktree.remove_and_prune(path)?;
    }
    for (path, (id, mode)) in new {
        if old.get(path) == Some(&(*id, *mode)) {
            continue;
        }
        let mode = gix::index::entry::Mode::from(*mode);
        if old.contains_key(path) {
            worktree.write_blob(repo, path, *id, mode)?;
        } else {
            worktree.write_new_blob(repo, path, *id, mode)?;
        }
    }
    Ok(())
}

/// Rebuild the index from `tree` with empty stat records.
fn rebuild_index(repo: &gix::Repository, tree: gix::ObjectId) -> Result<()> {
    let mut index = repo.index_from_tree(&tree)?;
    // Empty stat entries avoid re-resolving paths through replaced ancestors.
    // Status checks contents but does not persist refreshed stat records.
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
    let tracked = old
        .keys()
        .map(std::path::PathBuf::from)
        .collect::<std::collections::HashSet<_>>();
    crate::net_safe_tree::check_checkout(repo, commit_id, &root, &tracked)?;
    apply(repo, &root, &old, &new)?;
    rebuild_index(repo, new_tree.id)?;

    let (head, name) = match branch {
        Some(full) => (gix::refs::Target::Symbolic(full), target.to_owned()),
        None => (
            gix::refs::Target::Object(commit_id),
            commit_id.to_hex_with_len(7).to_string(),
        ),
    };
    set_head(repo, head, format!("checkout: moving to {name}"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{path::Path, process::Command};

    fn git(dir: &Path, args: &[&str]) {
        let mut command = Command::new("git");
        for (key, _) in std::env::vars_os() {
            if key.to_string_lossy().starts_with("GIT_") {
                command.env_remove(key);
            }
        }
        let output = command
            .current_dir(dir)
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_SYSTEM", "/dev/null")
            .args(["-c", "user.name=Test", "-c", "user.email=test@example.org"])
            .args(["-c", "commit.gpgsign=false"])
            .args(args)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
    }

    #[test]
    fn checkout_rejects_hostile_tree_and_untracked_symlink_ancestor() {
        use std::os::unix::fs::symlink;
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join("repo");
        let outside = tmp.path().join("outside");
        std::fs::create_dir(&dir).unwrap();
        std::fs::create_dir(&outside).unwrap();

        git(&dir, &["init", "-q", "-b", "main"]);
        std::fs::write(dir.join("base.txt"), "base\n").unwrap();
        git(&dir, &["add", "."]);
        git(&dir, &["commit", "-qm", "base"]);

        git(&dir, &["checkout", "-qb", "hostile"]);
        symlink("outside", dir.join(".gitignore")).unwrap();
        git(&dir, &["add", "-f", ".gitignore"]);
        git(&dir, &["commit", "-qm", "hostile"]);

        git(&dir, &["checkout", "-qb", "nested", "main"]);
        std::fs::create_dir(dir.join("sub")).unwrap();
        std::fs::write(dir.join("sub/file"), "payload\n").unwrap();
        git(&dir, &["add", "."]);
        git(&dir, &["commit", "-qm", "nested"]);

        git(&dir, &["checkout", "-qb", "safe", "main"]);
        std::fs::write(dir.join("base.txt"), "updated\n").unwrap();
        std::fs::write(dir.join("extra.txt"), "extra\n").unwrap();
        git(&dir, &["add", "."]);
        git(&dir, &["commit", "-qm", "safe"]);

        git(&dir, &["checkout", "-q", "main"]);
        let repo = gix::open(&dir).unwrap();

        let err = checkout(&repo, "hostile", false).unwrap_err();
        assert!(err.to_string().contains("symlinked control file"), "{err}");
        assert_eq!(repo.head_name().unwrap().unwrap().shorten(), "main");

        symlink(&outside, dir.join("sub")).unwrap();
        let err = checkout(&repo, "nested", false).unwrap_err();
        assert!(
            err.to_string()
                .contains("worktree path is occupied or a symlink"),
            "{err}"
        );
        assert!(!outside.join("file").exists());
        assert_eq!(repo.head_name().unwrap().unwrap().shorten(), "main");
        std::fs::remove_file(dir.join("sub")).unwrap();

        checkout(&repo, "safe", false).unwrap();
        assert_eq!(repo.head_name().unwrap().unwrap().shorten(), "safe");
        assert_eq!(
            std::fs::read_to_string(dir.join("base.txt")).unwrap(),
            "updated\n"
        );
        assert_eq!(
            std::fs::read_to_string(dir.join("extra.txt")).unwrap(),
            "extra\n"
        );
    }
}
