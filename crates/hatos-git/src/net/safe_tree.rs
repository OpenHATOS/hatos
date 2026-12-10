//! Preflight checks before writing a tree into a worktree.
use crate::{Error, Result};
use std::{
    collections::HashSet,
    path::{Path, PathBuf},
};

/// Check a commit tree and existing worktree paths before checkout.
///
/// # Errors
/// Returns an error for unsafe tree entries, occupied files, or inaccessible objects.
#[allow(clippy::unnecessary_debug_formatting)] // Debug escapes hostile path characters.
pub fn check_tree_safe(
    repo: &gix::Repository,
    commit: gix::ObjectId,
    worktree: &Path,
) -> Result<()> {
    check(repo, commit, Some(worktree))
}

#[allow(clippy::unnecessary_debug_formatting)] // Escape hostile path characters.
pub(crate) fn check(
    repo: &gix::Repository,
    commit: gix::ObjectId,
    worktree: Option<&Path>,
) -> Result<()> {
    check_with_tracked(repo, commit, worktree, None)
}

/// Check a commit tree before `branch::checkout`, allowing tracked files being replaced.
///
/// # Errors
/// Returns an error for unsafe tree entries or untracked/symlinked worktree collisions.
#[allow(clippy::unnecessary_debug_formatting)] // Escape hostile path characters.
pub(crate) fn check_checkout(
    repo: &gix::Repository,
    commit: gix::ObjectId,
    worktree: &Path,
    tracked: &HashSet<PathBuf>,
) -> Result<()> {
    check_with_tracked(repo, commit, Some(worktree), Some(tracked))
}

#[allow(clippy::unnecessary_debug_formatting)] // Escape hostile path characters.
fn check_with_tracked(
    repo: &gix::Repository,
    commit: gix::ObjectId,
    worktree: Option<&Path>,
    tracked: Option<&HashSet<PathBuf>>,
) -> Result<()> {
    let tree = repo.find_commit(commit)?.tree()?;
    let mut pending = vec![(tree.id, PathBuf::new(), 0usize, worktree)];
    let mut count = 0usize;
    while let Some((id, parent, depth, worktree)) = pending.pop() {
        if depth > 4096 {
            return Err(Error::msg("tree depth limit exceeded"));
        }
        let tree = repo.find_tree(id)?;
        let mut seen = HashSet::new();
        for entry in tree.iter() {
            let entry = entry?;
            count += 1;
            if count > 1_000_000 {
                return Err(Error::msg("tree entry limit exceeded"));
            }
            let raw = entry.filename();
            let name = std::str::from_utf8(raw.as_ref())
                .map_err(|_| Error::msg("tree contains a non-UTF-8 name"))?;
            let path = parent.join(name);
            let fail = |reason: &str| Error::msg(format!("unsafe path {path:?}: {reason}"));
            let mode = entry.mode();
            gix::validate::path::component(
                raw,
                if mode.is_link() {
                    Some(gix::validate::path::component::Mode::Symlink)
                } else {
                    None
                },
                gix::validate::path::component::Options::default(),
            )
            .map_err(|_| fail("invalid component"))?;
            if name.contains('\0') {
                return Err(fail("invalid name"));
            }
            if !seen.insert(name.to_ascii_lowercase()) {
                return Err(fail("colliding name in the way"));
            }
            if mode.is_link()
                && [".gitmodules", ".gitignore", ".gitattributes", ".mailmap"]
                    .iter()
                    .any(|n| name.eq_ignore_ascii_case(n))
            {
                return Err(fail("symlinked control file"));
            }
            if mode.is_commit() {
                return Err(fail("submodules are not supported"));
            }
            if !(mode.is_tree() || mode.is_blob() || mode.is_link()) {
                return Err(fail("unsupported mode"));
            }
            let mut child_worktree = worktree;
            if let Some(worktree) = worktree {
                let is_tracked = tracked.is_some_and(|set| set.contains(&path));
                match std::fs::symlink_metadata(worktree.join(&path)) {
                    Ok(metadata) if mode.is_tree() && metadata.file_type().is_dir() => {}
                    Ok(metadata)
                        if is_tracked
                            && (!mode.is_tree() || !metadata.file_type().is_symlink()) =>
                    {
                        if mode.is_tree() {
                            // Tracked file will be replaced by a directory during apply;
                            // validate subtree entries without stating through the old file.
                            child_worktree = None;
                        }
                    }
                    Ok(_) => return Err(fail("worktree path is occupied or a symlink")),
                    Err(error) if error.kind() == std::io::ErrorKind::NotFound => (),
                    Err(error) => return Err(error.into()),
                }
            }
            if mode.is_tree() {
                pending.push((entry.id().detach(), path, depth + 1, child_worktree));
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::process::Command;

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
    fn rejects_symlink_ancestor() {
        use std::os::unix::fs::symlink;
        let tmp = tempfile::tempdir().unwrap();
        let source = tmp.path().join("source");
        std::fs::create_dir(&source).unwrap();
        let git = |args: &[&str]| git(&source, args);
        git(&["init", "-q"]);
        std::fs::create_dir(source.join("sub")).unwrap();
        std::fs::write(source.join("sub/file"), "safe").unwrap();
        git(&["add", "."]);
        git(&["commit", "-qm", "test"]);
        let repo = gix::open(&source).unwrap();
        let id = repo.head_commit().unwrap().id;
        let worktree = tmp.path().join("worktree");
        let outside = tmp.path().join("outside");
        std::fs::create_dir(&worktree).unwrap();
        std::fs::create_dir(&outside).unwrap();
        symlink(&outside, worktree.join("sub")).unwrap();
        assert!(check_tree_safe(&repo, id, &worktree).is_err());
        assert!(!outside.join("file").exists());
    }
    #[test]
    fn rejects_symlinked_control_files() {
        use std::os::unix::fs::symlink;
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path();
        let git = |args: &[&str]| git(dir, args);
        git(&["init", "-q"]);
        symlink("outside", dir.join(".gitignore")).unwrap();
        git(&["add", "-f", ".gitignore"]);
        git(&["commit", "-qm", "control link"]);
        let repo = gix::open(dir).unwrap();
        let id = repo.head_commit().unwrap().id;
        let destination = tmp.path().join("destination");
        std::fs::create_dir(&destination).unwrap();
        let error = check_tree_safe(&repo, id, &destination).unwrap_err();
        assert!(
            error.to_string().contains("symlinked control file"),
            "{error}"
        );
        assert!(std::fs::read_dir(destination).unwrap().next().is_none());
    }
}
