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

fn create_branch_inner(
    repo: &gix::Repository,
    name: &str,
    start: Option<&str>,
) -> Result<(gix::refs::FullName, gix::ObjectId)> {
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
        full.clone(),
        id,
        PreviousValue::MustNotExist,
        format!("branch: Created from {}", start.unwrap_or("HEAD")),
    )
    .map_err(|_| Error::msg(format!("a branch named '{name}' already exists")))?;
    Ok((full, id))
}

/// Create branch `name` at `start` (a branch, tag or commit id), or at HEAD.
///
/// # Errors
///
/// Returns an error if the name is invalid or taken, or `start` is unknown.
pub fn create_branch(repo: &gix::Repository, name: &str, start: Option<&str>) -> Result<()> {
    create_branch_inner(repo, name, start)?;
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

fn edit_head(
    repo: &gix::Repository,
    expected: PreviousValue,
    target: gix::refs::Target,
    message: String,
) -> Result<()> {
    repo.edit_reference(RefEdit {
        change: RefChange::Update {
            log: LogChange {
                mode: RefLog::AndReference,
                force_create_reflog: false,
                message: message.into(),
            },
            expected,
            new: target,
        },
        name: "HEAD".try_into().map_err(|_| Error::msg("invalid HEAD"))?,
        deref: false,
    })?;
    Ok(())
}

fn set_head(repo: &gix::Repository, target: gix::refs::Target, message: String) -> Result<()> {
    #[cfg(test)]
    if worktree::take_fail_head_update() {
        return Err(Error::msg("injected HEAD update failure"));
    }
    edit_head(repo, PreviousValue::Any, target, message)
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

/// Move the working tree from the `old` file set to `new`, byte for byte, recording every
/// mutation in `txn` so a mid-checkout I/O, index, or HEAD error rolls the worktree back (#30).
fn apply(
    repo: &gix::Repository,
    worktree: &worktree::Worktree,
    txn: &mut worktree::WorktreeTxn<'_>,
    old: &Files,
    new: &Files,
) -> Result<()> {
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
                if !matches!(worktree.classify(name)?, worktree::Entry::File) {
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
        txn.remove_and_prune(path)?;
    }
    for (path, (id, mode)) in new {
        if old.get(path) == Some(&(*id, *mode)) {
            continue;
        }
        let mode = gix::index::entry::Mode::from(*mode);
        if old.contains_key(path) {
            txn.write_blob(repo, path, *id, mode)?;
        } else {
            txn.write_new_blob(repo, path, *id, mode)?;
        }
    }
    Ok(())
}

/// Switch to a branch or commit, or with `create` make a branch at HEAD and
/// switch to it. Refuses when tracked files have uncommitted changes or an
/// untracked file is in the way.
///
/// Files are written byte for byte: no line-ending conversion, filters or
/// submodule updates. On a mid-operation worktree, `HEAD`, or index-commit
/// failure, best-effort rollback restores the worktree and `HEAD` while
/// `.git/index.lock` stays held (and reports any recovery failure alongside the
/// original error) (#30).
///
/// # Errors
///
/// Returns an error if the target is unknown or the working tree is not clean.
pub fn checkout(repo: &gix::Repository, target: &str, create: bool) -> Result<()> {
    if create {
        let (full, created_id) = create_branch_inner(repo, target, None)?;
        if let Err(error) = set_head(
            repo,
            gix::refs::Target::Symbolic(full.clone()),
            format!("checkout: moving to {target}"),
        ) {
            // Only delete the branch if it still points to the exact commit we created.
            let cleanup = repo.edit_reference(RefEdit {
                change: RefChange::Delete {
                    expected: PreviousValue::MustExistAndMatch(gix::refs::Target::Object(
                        created_id,
                    )),
                    log: RefLog::AndReference,
                },
                name: full,
                deref: false,
            });
            return match cleanup {
                Ok(_) => Err(error),
                Err(cleanup_err) => Err(Error::msg(format!(
                    "{error}; could not remove newly created branch '{target}' (manual cleanup may be required): {cleanup_err}"
                ))),
            };
        }
        return Ok(());
    }
    let (branch, commit_id) = resolve(repo, target)?;
    let root = workdir(repo)?;
    let worktree = worktree::Worktree::open(&root)?;
    let mut lock = worktree::IndexLock::acquire(repo)?;
    require_clean(repo)?;
    let old_head = repo
        .try_find_reference("HEAD")?
        .map(|reference| reference.target().into_owned());
    let new_tree = repo.find_commit(commit_id)?.tree()?;
    let old = match repo.head_commit() {
        Ok(commit) => flatten(&commit.tree()?)?,
        Err(_) => BTreeMap::new(),
    };
    // Validate the whole new tree and stage the replacement index while keeping `.git/index.lock`
    // held across worktree mutation, `HEAD` update, and any rollback.
    let new = flatten(&new_tree)?;
    let new_index = repo.index_from_tree(&new_tree.id)?;
    let tracked = old
        .keys()
        .map(std::path::PathBuf::from)
        .collect::<std::collections::HashSet<_>>();
    crate::net_safe_tree::check_checkout(repo, commit_id, &root, &tracked)?;
    // Empty stat entries avoid re-resolving paths through replaced ancestors.
    lock.stage(&new_index)?;

    let mut txn = worktree::WorktreeTxn::new(&worktree);
    if let Err(error) = apply(repo, &worktree, &mut txn, &old, &new) {
        return Err(worktree::combine_rollback_error(error, &txn.rollback()));
    }

    let (head, name) = match branch {
        Some(full) => (gix::refs::Target::Symbolic(full), target.to_owned()),
        None => (
            gix::refs::Target::Object(commit_id),
            commit_id.to_hex_with_len(7).to_string(),
        ),
    };
    if let Err(error) = set_head(repo, head.clone(), format!("checkout: moving to {name}")) {
        return Err(worktree::combine_rollback_error(error, &txn.rollback()));
    }
    if let Err(error) = lock.commit() {
        let mut recovery_errors = Vec::new();
        if let Some(previous_head) = old_head
            && let Err(head_err) = edit_head(
                repo,
                PreviousValue::MustExistAndMatch(head),
                previous_head,
                format!("checkout: rollback after failed index commit for {name}"),
            )
        {
            recovery_errors.push(format!("HEAD restore failed: {head_err}"));
        }
        recovery_errors.extend(txn.rollback());
        return Err(worktree::combine_rollback_error(error, &recovery_errors));
    }
    txn.commit();
    Ok(())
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

    fn setup_rollback_repo(dir: &Path) -> gix::Repository {
        git(dir, &["init", "-q", "-b", "main"]);
        git(dir, &["config", "user.name", "Test"]);
        git(dir, &["config", "user.email", "test@example.org"]);
        std::fs::write(dir.join("a.txt"), "main-a\n").unwrap();
        std::fs::write(dir.join("only_main.txt"), "gone-on-target\n").unwrap();
        std::fs::write(dir.join("swap"), "file-on-main\n").unwrap();
        git(dir, &["add", "."]);
        git(dir, &["commit", "-qm", "main"]);

        git(dir, &["checkout", "-qb", "target"]);
        std::fs::write(dir.join("a.txt"), "target-a\n").unwrap();
        std::fs::remove_file(dir.join("only_main.txt")).unwrap();
        std::fs::remove_file(dir.join("swap")).unwrap();
        std::fs::create_dir(dir.join("swap")).unwrap();
        std::fs::write(dir.join("swap/child.txt"), "dir-on-target\n").unwrap();
        std::fs::write(dir.join("z_new.txt"), "target-z\n").unwrap();
        git(dir, &["add", "-A"]);
        git(dir, &["commit", "-qm", "target"]);

        git(dir, &["checkout", "-q", "main"]);
        gix::open(dir).unwrap()
    }

    fn assert_main_intact(dir: &Path, repo: &gix::Repository, index_before: &[u8]) {
        assert_eq!(repo.head_name().unwrap().unwrap().shorten(), "main");
        assert_eq!(std::fs::read(repo.index_path()).unwrap(), index_before);
        assert_eq!(
            std::fs::read_to_string(dir.join("a.txt")).unwrap(),
            "main-a\n"
        );
        assert_eq!(
            std::fs::read_to_string(dir.join("only_main.txt")).unwrap(),
            "gone-on-target\n"
        );
        assert_eq!(
            std::fs::read_to_string(dir.join("swap")).unwrap(),
            "file-on-main\n"
        );
        assert!(!dir.join("z_new.txt").exists());
        assert_eq!(status(repo).unwrap(), Vec::new());
    }

    #[test]
    fn checkout_rolls_back_worktree_and_index_on_mid_write_failure() {
        let tmp = tempfile::tempdir().unwrap();
        let repo = setup_rollback_repo(tmp.path());
        let index_before = std::fs::read(repo.index_path()).unwrap();

        // Fail after writing a.txt and swap/child.txt (when writing z_new.txt).
        worktree::set_fail_write_after(Some(2));
        let err = checkout(&repo, "target", false).unwrap_err();
        worktree::set_fail_write_after(None);
        assert!(err.to_string().contains("injected worktree write"), "{err}");
        assert_main_intact(tmp.path(), &repo, &index_before);
    }

    #[test]
    fn checkout_rolls_back_worktree_on_index_publish_failure() {
        let tmp = tempfile::tempdir().unwrap();
        let repo = setup_rollback_repo(tmp.path());
        let index_before = std::fs::read(repo.index_path()).unwrap();

        worktree::set_fail_index_publish(true);
        let err = checkout(&repo, "target", false).unwrap_err();
        worktree::set_fail_index_publish(false);
        assert!(err.to_string().contains("injected index publish"), "{err}");
        assert_main_intact(tmp.path(), &repo, &index_before);
    }

    #[test]
    fn checkout_rolls_back_worktree_and_index_on_head_update_failure() {
        let tmp = tempfile::tempdir().unwrap();
        let repo = setup_rollback_repo(tmp.path());
        let index_before = std::fs::read(repo.index_path()).unwrap();

        worktree::set_fail_head_update(true);
        let err = checkout(&repo, "target", false).unwrap_err();
        worktree::set_fail_head_update(false);
        assert!(err.to_string().contains("injected HEAD update"), "{err}");
        assert_main_intact(tmp.path(), &repo, &index_before);

        // checkout -b also removes the created branch if HEAD update fails.
        worktree::set_fail_head_update(true);
        let err = checkout(&repo, "aborted-branch", true).unwrap_err();
        worktree::set_fail_head_update(false);
        assert!(err.to_string().contains("injected HEAD update"), "{err}");
        assert!(
            !branches(&repo)
                .unwrap()
                .contains(&"aborted-branch".to_owned())
        );
        assert_eq!(repo.head_name().unwrap().unwrap().shorten(), "main");
    }
}
