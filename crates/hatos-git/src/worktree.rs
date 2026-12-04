//! Worktree access that never follows a symbolic-link parent.

use crate::{Error, Result};
use std::path::Path;

pub(crate) enum Entry {
    Missing,
    File { executable: bool },
    Symlink(Vec<u8>),
    Dir,
}

/// True for a path component that names (or can alias) the `.git` directory.
///
/// Compared case-insensitively and ignoring trailing dots and spaces, because
/// case-folding and Windows-style file systems resolve those to `.git`.
fn is_git_component(part: &str) -> bool {
    part.trim_end_matches(['.', ' '])
        .eq_ignore_ascii_case(".git")
}

pub(crate) fn validate_path(rel: &str) -> Result<()> {
    if rel.is_empty()
        || (rel.split('/').all(|part| {
            !part.is_empty()
                && part != "."
                && part != ".."
                && !is_git_component(part)
                && !part.contains(['\\', '\0'])
        }) && !rel.starts_with('/'))
    {
        Ok(())
    } else {
        Err(Error::msg(format!("unsafe repository path '{rel}'")))
    }
}

/// Validate a path taken from a repository tree object (untrusted data).
///
/// Unlike [`validate_path`] this also rejects the empty path.
pub(crate) fn validate_tree_path(rel: &str) -> Result<()> {
    if rel.is_empty() {
        return Err(Error::msg("unsafe repository path ''"));
    }
    validate_path(rel)
}

pub(crate) fn validate_symlink(data: &[u8]) -> Result<()> {
    if data.is_empty()
        || data.len() >= 4096
        || data.contains(&0)
        || std::str::from_utf8(data).is_err()
    {
        return Err(Error::msg("invalid symbolic link target"));
    }
    Ok(())
}

pub(crate) fn check_parents(root: &Path, rel: &str) -> Result<()> {
    validate_path(rel)?;
    let mut path = root.to_path_buf();
    if let Some(parent) = Path::new(rel).parent() {
        for component in parent.components() {
            path.push(component);
            match std::fs::symlink_metadata(&path) {
                Ok(metadata) if metadata.file_type().is_symlink() => {
                    return Err(Error::msg(format!("'{rel}' is beyond a symbolic link")));
                }
                Ok(metadata) if !metadata.is_dir() => {
                    return Err(Error::msg(format!("'{rel}' is in the way")));
                }
                Ok(_) => {}
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => break,
                Err(error) => return Err(error.into()),
            }
        }
    }
    Ok(())
}

pub(crate) fn missing_beneath_file(root: &Path, rel: &str) -> Result<bool> {
    validate_path(rel)?;
    let mut path = root.to_path_buf();
    if let Some(parent) = Path::new(rel).parent() {
        for component in parent.components() {
            path.push(component);
            match std::fs::symlink_metadata(&path) {
                Ok(m) if m.file_type().is_symlink() => {
                    return Err(Error::msg(format!("'{rel}' is beyond a symbolic link")));
                }
                Ok(m) if !m.is_dir() => return Ok(true),
                Ok(_) => {}
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(true),
                Err(e) => return Err(e.into()),
            }
        }
    }
    Ok(false)
}

pub(crate) fn classify(root: &Path, rel: &str) -> Result<Entry> {
    Worktree::open(root)?.classify(rel)
}

#[cfg(test)]
thread_local! {
    static FAIL_ENTROPY: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

fn staging_name() -> String {
    use std::{
        fmt::Write,
        sync::atomic::{AtomicU64, Ordering},
        time::{SystemTime, UNIX_EPOCH},
    };
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let mut random = [0_u8; 16];
    let mut filled = 0;
    while filled < random.len() {
        #[cfg(test)]
        if FAIL_ENTROPY.get() {
            break;
        }
        match rustix::rand::getrandom(&mut random[filled..], rustix::rand::GetRandomFlags::empty())
        {
            Ok(0) | Err(_) => break,
            Ok(count) => filled += count,
        }
    }
    let mut name = String::from(".hgit-tmp-");
    if filled == random.len() {
        for byte in random {
            write!(name, "{byte:02x}").unwrap();
        }
    } else {
        let time = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        let counter = COUNTER.fetch_add(1, Ordering::Relaxed);
        write!(name, "{}-{counter:x}-{time:x}", std::process::id()).unwrap();
    }
    name
}

fn same_identity(a: &rustix::fs::Stat, b: &rustix::fs::Stat) -> bool {
    a.st_dev == b.st_dev && a.st_ino == b.st_ino
}

/// Descriptor-relative access for mutation and metadata checks.
pub(crate) struct Worktree(std::os::fd::OwnedFd);

impl Worktree {
    pub(crate) fn open(root: &Path) -> Result<Self> {
        use rustix::fs::{Mode, OFlags, open};
        Ok(Self(open(
            root,
            OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC,
            Mode::empty(),
        )?))
    }

    // Keep all ancestors open for relative pruning; never follow a symlink.
    fn parents(&self, rel: &str, create: bool) -> Result<Option<Vec<std::os::fd::OwnedFd>>> {
        use rustix::fs::{Mode, OFlags, mkdirat, openat};
        validate_tree_path(rel)?;
        let flags = OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC;
        let mut fds = Vec::new();
        let parts: Vec<_> = rel.split('/').collect();
        for part in &parts[..parts.len() - 1] {
            let parent = fds.last().unwrap_or(&self.0);
            let fd = match openat(parent, *part, flags, Mode::empty()) {
                Ok(fd) => fd,
                Err(rustix::io::Errno::NOENT) if create => {
                    match mkdirat(parent, *part, Mode::from_raw_mode(0o777)) {
                        Ok(()) | Err(rustix::io::Errno::EXIST) => {}
                        Err(e) => return Err(e.into()),
                    }
                    openat(parent, *part, flags, Mode::empty())?
                }
                Err(rustix::io::Errno::NOENT) => return Ok(None),
                Err(rustix::io::Errno::NOTDIR | rustix::io::Errno::LOOP) => {
                    return Err(Error::msg(format!(
                        "'{rel}' is beyond a symbolic link or a parent is in the way"
                    )));
                }
                Err(e) => return Err(e.into()),
            };
            fds.push(fd);
        }
        Ok(Some(fds))
    }

    pub(crate) fn classify(&self, rel: &str) -> Result<Entry> {
        use rustix::fs::{AtFlags, FileType, readlinkat, statat};
        if rel.is_empty() {
            rustix::fs::fstat(&self.0)?;
            return Ok(Entry::Dir);
        }
        let Some(fds) = self.parents(rel, false)? else {
            return Ok(Entry::Missing);
        };
        let parent = fds.last().unwrap_or(&self.0);
        let leaf = rel.rsplit('/').next().unwrap();
        let stat = match statat(parent, leaf, AtFlags::SYMLINK_NOFOLLOW) {
            Ok(stat) => stat,
            Err(rustix::io::Errno::NOENT) => return Ok(Entry::Missing),
            Err(e) => return Err(e.into()),
        };
        Ok(match FileType::from_raw_mode(stat.st_mode) {
            FileType::Symlink => Entry::Symlink(readlinkat(parent, leaf, Vec::new())?.into_bytes()),
            FileType::RegularFile => Entry::File {
                executable: stat.st_mode & 0o111 != 0,
            },
            _ => Entry::Dir,
        })
    }

    pub(crate) fn dir_empty(&self, rel: &str) -> Result<bool> {
        use rustix::fs::{Dir, Mode, OFlags, openat};
        let fds = self
            .parents(rel, false)?
            .ok_or_else(|| Error::msg("missing directory"))?;
        let fd = openat(
            fds.last().unwrap_or(&self.0),
            rel.rsplit('/').next().unwrap(),
            OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC,
            Mode::empty(),
        )?;
        for entry in Dir::read_from(&fd)? {
            let entry = entry?;
            if entry.file_name().to_bytes() != b"." && entry.file_name().to_bytes() != b".." {
                return Ok(false);
            }
        }
        Ok(true)
    }

    pub(crate) fn exists(&self, rel: &str) -> Result<bool> {
        use rustix::fs::{AtFlags, statat};
        let Some(fds) = self.parents(rel, false)? else {
            return Ok(false);
        };
        match statat(
            fds.last().unwrap_or(&self.0),
            rel.rsplit('/').next().unwrap(),
            AtFlags::SYMLINK_NOFOLLOW,
        ) {
            Ok(_) => Ok(true),
            Err(rustix::io::Errno::NOENT) => Ok(false),
            Err(e) => Err(e.into()),
        }
    }

    pub(crate) fn write_blob(
        &self,
        repo: &gix::Repository,
        rel: &str,
        id: gix::ObjectId,
        mode: gix::index::entry::Mode,
    ) -> Result<gix::index::entry::Stat> {
        self.write_blob_inner(repo, rel, id, mode, true)
    }

    pub(crate) fn write_new_blob(
        &self,
        repo: &gix::Repository,
        rel: &str,
        id: gix::ObjectId,
        mode: gix::index::entry::Mode,
    ) -> Result<gix::index::entry::Stat> {
        self.write_blob_inner(repo, rel, id, mode, false)
    }

    fn write_blob_inner(
        &self,
        repo: &gix::Repository,
        rel: &str,
        id: gix::ObjectId,
        mode: gix::index::entry::Mode,
        replace: bool,
    ) -> Result<gix::index::entry::Stat> {
        use rustix::fs::{AtFlags, Mode, OFlags, openat, renameat, symlinkat, unlinkat};
        use std::{io::Write, os::unix::ffi::OsStrExt};
        let blob = repo.find_blob(id)?;
        if mode == gix::index::entry::Mode::SYMLINK {
            validate_symlink(&blob.data)?;
        }
        let fds = self.parents(rel, true)?.unwrap();
        let parent = fds.last().unwrap_or(&self.0);
        let leaf = rel.rsplit('/').next().unwrap();
        // Stage replacements in the same directory so failed writes preserve the leaf.
        let temp = if replace {
            loop {
                let name = staging_name();
                let result = if mode == gix::index::entry::Mode::SYMLINK {
                    symlinkat(
                        std::ffi::OsStr::from_bytes(&blob.data),
                        parent,
                        name.as_str(),
                    )
                    .map(|()| None)
                } else {
                    openat(
                        parent,
                        name.as_str(),
                        OFlags::WRONLY
                            | OFlags::CREATE
                            | OFlags::EXCL
                            | OFlags::NOFOLLOW
                            | OFlags::CLOEXEC,
                        Mode::from_raw_mode(0o600),
                    )
                    .map(Some)
                };
                match result {
                    Ok(fd) => break (name, fd),
                    Err(rustix::io::Errno::EXIST) => {}
                    Err(e) => return Err(e.into()),
                }
            }
        } else if mode == gix::index::entry::Mode::SYMLINK {
            symlinkat(std::ffi::OsStr::from_bytes(&blob.data), parent, leaf)?;
            (leaf.to_owned(), None)
        } else {
            let fd = openat(
                parent,
                leaf,
                OFlags::WRONLY | OFlags::CREATE | OFlags::EXCL | OFlags::NOFOLLOW | OFlags::CLOEXEC,
                Mode::from_raw_mode(0o600),
            )?;
            (leaf.to_owned(), Some(fd))
        };
        let mut file = temp.1.map(std::fs::File::from);
        let identity = if let Some(ref fd) = file {
            rustix::fs::fstat(fd)?
        } else {
            rustix::fs::statat(parent, temp.0.as_str(), AtFlags::SYMLINK_NOFOLLOW)?
        };
        let result = (|| -> Result<_> {
            let stat = if let Some(ref mut file) = file {
                file.write_all(&blob.data)?;
                let bits = if mode == gix::index::entry::Mode::FILE_EXECUTABLE {
                    0o755
                } else {
                    0o644
                };
                rustix::fs::fchmod(&*file, Mode::from_raw_mode(bits))?;
                gix::index::entry::Stat::from_fs(&gix::index::fs::Metadata::from_file(file)?)?
            } else {
                gix::index::entry::Stat::default()
            };
            if replace {
                let current =
                    rustix::fs::statat(parent, temp.0.as_str(), AtFlags::SYMLINK_NOFOLLOW)?;
                if !same_identity(&current, &identity) {
                    return Err(Error::msg("staged file was replaced"));
                }
                renameat(parent, temp.0.as_str(), parent, leaf)?;
            }
            Ok(stat)
        })();
        if result.is_err()
            && let Ok(current) =
                rustix::fs::statat(parent, temp.0.as_str(), AtFlags::SYMLINK_NOFOLLOW)
            && same_identity(&current, &identity)
        {
            let _ = unlinkat(parent, temp.0.as_str(), AtFlags::empty());
        }
        result
    }

    pub(crate) fn rename(&self, source: &str, target: &str) -> Result<()> {
        let from = self
            .parents(source, false)?
            .ok_or_else(|| Error::msg("source directory does not exist"))?;
        let to = self
            .parents(target, false)?
            .ok_or_else(|| Error::msg("destination directory does not exist"))?;
        rustix::fs::renameat(
            from.last().unwrap_or(&self.0),
            source.rsplit('/').next().unwrap(),
            to.last().unwrap_or(&self.0),
            target.rsplit('/').next().unwrap(),
        )?;
        Ok(())
    }

    pub(crate) fn remove_and_prune(&self, rel: &str) -> Result<()> {
        use rustix::fs::{AtFlags, unlinkat};
        let Some(fds) = self.parents(rel, false)? else {
            return Ok(());
        };
        let parts: Vec<_> = rel.split('/').collect();
        match unlinkat(
            fds.last().unwrap_or(&self.0),
            parts[parts.len() - 1],
            AtFlags::empty(),
        ) {
            Ok(()) | Err(rustix::io::Errno::NOENT) => {}
            Err(e) => return Err(e.into()),
        }
        for i in (0..fds.len()).rev() {
            let parent = if i == 0 { &self.0 } else { &fds[i - 1] };
            if unlinkat(parent, parts[i], AtFlags::REMOVEDIR).is_err() {
                break;
            }
        }
        Ok(())
    }

    pub(crate) fn remove_dir(&self, rel: &str) -> Result<()> {
        use rustix::fs::{AtFlags, unlinkat};
        let Some(fds) = self.parents(rel, false)? else {
            return Ok(());
        };
        unlinkat(
            fds.last().unwrap_or(&self.0),
            rel.rsplit('/').next().unwrap(),
            AtFlags::REMOVEDIR,
        )?;
        Ok(())
    }
}

/// A lock held from before reading the index until its atomic replacement.
#[allow(dead_code)]
pub(crate) struct IndexLock(gix::lock::File);

#[allow(dead_code, clippy::default_trait_access)]
impl IndexLock {
    pub(crate) fn acquire(repo: &gix::Repository) -> Result<Self> {
        let path = repo.index_path();
        let lock = gix::lock::File::acquire_to_update_resource(
            &path,
            gix::lock::acquire::Fail::Immediately,
            None,
            Default::default(),
        )
        .map_err(|error| {
            if path.with_extension("lock").exists() {
                Error::msg("Unable to create '.git/index.lock': File exists")
            } else {
                Error::msg(error.to_string())
            }
        })?;
        Ok(Self(lock))
    }

    pub(crate) fn publish(mut self, index: &gix::index::File) -> Result<()> {
        use std::io::Write;
        index.write_to(&mut self.0, gix::index::write::Options::default())?;
        self.0.flush()?;
        self.0.commit()?;
        Ok(())
    }
}

#[allow(dead_code)]
pub(crate) fn remove_and_prune(root: &Path, rel: &str) -> Result<()> {
    Worktree::open(root)?.remove_and_prune(rel)
}

#[allow(dead_code)]
pub(crate) fn tree_files(
    tree: &gix::Tree<'_>,
) -> Result<std::collections::BTreeMap<String, (gix::ObjectId, gix::object::tree::EntryMode)>> {
    use gix::bstr::ByteSlice;
    let mut recorder = gix::traverse::tree::Recorder::default();
    tree.traverse().breadthfirst(&mut recorder)?;
    let mut files = std::collections::BTreeMap::new();
    for entry in recorder.records {
        let path = entry
            .filepath
            .to_str()
            .map_err(|_| Error::msg(format!("'{}' is not valid UTF-8", entry.filepath)))?
            .to_owned();
        validate_tree_path(&path)?;
        if entry.mode.is_commit() {
            return Err(Error::msg(format!(
                "'{path}' is a submodule (not supported)"
            )));
        }
        if !entry.mode.is_tree() {
            files.insert(path, (entry.oid, entry.mode));
        }
    }
    Ok(files)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn checkout_completes_when_entropy_fails() {
        use std::process::Command;
        let dir = tempfile::tempdir().unwrap();
        let git = |args: &[&str]| {
            let status = Command::new("git")
                .current_dir(dir.path())
                .args(["-c", "user.name=Test", "-c", "user.email=test@example.com"])
                .args(args)
                .output()
                .unwrap();
            assert!(
                status.status.success(),
                "{}",
                String::from_utf8_lossy(&status.stderr)
            );
        };
        git(&["init"]);
        std::fs::write(dir.path().join("a"), "old").unwrap();
        std::fs::write(dir.path().join("removed"), "old").unwrap();
        git(&["add", "."]);
        git(&["commit", "-m", "base"]);
        git(&["checkout", "-b", "target"]);
        std::fs::write(dir.path().join("a"), "new").unwrap();
        std::fs::remove_file(dir.path().join("removed")).unwrap();
        git(&["add", "-A"]);
        git(&["commit", "-m", "target"]);
        git(&["checkout", "-"]);
        let repo = gix::open(dir.path()).unwrap();
        FAIL_ENTROPY.set(true);
        let result = crate::checkout(&repo, "target", false);
        FAIL_ENTROPY.set(false);
        result.unwrap();
        assert_eq!(std::fs::read(dir.path().join("a")).unwrap(), b"new");
        assert!(!dir.path().join("removed").exists());
        assert_eq!(
            std::fs::read_to_string(dir.path().join(".git/HEAD")).unwrap(),
            "ref: refs/heads/target\n"
        );
        git(&["diff", "--exit-code"]);
        git(&["diff", "--cached", "--exit-code"]);
    }

    #[test]
    fn staging_identity_detects_replacement() {
        let dir = tempfile::tempdir().unwrap();
        let name = dir.path().join("stage");
        std::fs::write(&name, b"first").unwrap();
        let file = std::fs::File::open(&name).unwrap();
        let original = rustix::fs::fstat(&file).unwrap();
        let current = rustix::fs::stat(&name).unwrap();
        assert!(same_identity(&original, &current));
        std::fs::remove_file(&name).unwrap();
        std::fs::write(&name, b"replacement").unwrap();
        let replacement = rustix::fs::stat(&name).unwrap();
        assert!(!same_identity(&original, &replacement));
    }

    #[test]
    fn descriptor_walk_rejects_swapped_symlink_and_preserves_open_handle() {
        let root = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        std::fs::create_dir(root.path().join("dir")).unwrap();
        let tree = Worktree::open(root.path()).unwrap();
        // Model an attacker swapping the ancestor after a path preflight.
        assert!(!tree.exists("dir/file").unwrap());
        let held = tree.parents("dir/file", false).unwrap().unwrap();
        std::fs::rename(root.path().join("dir"), root.path().join("old")).unwrap();
        std::os::unix::fs::symlink(outside.path(), root.path().join("dir")).unwrap();
        assert!(tree.parents("dir/file", false).is_err());
        assert!(tree.exists("dir/file").is_err());
        assert!(tree.remove_and_prune("dir/file").is_err());
        let fd = rustix::fs::openat(
            held.last().unwrap(),
            "file",
            rustix::fs::OFlags::WRONLY | rustix::fs::OFlags::CREATE | rustix::fs::OFlags::EXCL,
            rustix::fs::Mode::from_raw_mode(0o600),
        )
        .unwrap();
        drop(fd);
        assert!(root.path().join("old/file").exists());
        assert!(!outside.path().join("file").exists());
    }

    #[test]
    fn descriptor_rename_refuses_swapped_ancestor() {
        let root = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        std::fs::create_dir(root.path().join("source")).unwrap();
        std::fs::write(root.path().join("source/file"), b"inside").unwrap();
        std::fs::write(outside.path().join("file"), b"outside").unwrap();
        let tree = Worktree::open(root.path()).unwrap();
        std::fs::rename(root.path().join("source"), root.path().join("old")).unwrap();
        std::os::unix::fs::symlink(outside.path(), root.path().join("source")).unwrap();
        assert!(tree.rename("source/file", "target").is_err());
        assert_eq!(
            std::fs::read(outside.path().join("file")).unwrap(),
            b"outside"
        );
        assert!(!root.path().join("target").exists());
    }

    #[test]
    fn root_is_borrowed_and_nested_parents_are_opened_once() {
        let root = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(root.path().join("a/b")).unwrap();
        let tree = Worktree::open(root.path()).unwrap();
        assert!(matches!(tree.classify("").unwrap(), Entry::Dir));
        assert!(tree.parents("", false).is_err());
        assert!(tree.parents("file", false).unwrap().unwrap().is_empty());
        assert_eq!(tree.parents("a/b/file", false).unwrap().unwrap().len(), 2);
        std::fs::write(root.path().join("file"), b"x").unwrap();
        tree.remove_and_prune("file").unwrap();
        assert!(!root.path().join("file").exists());
    }

    #[test]
    fn descriptor_pruning_stops_at_nonempty_parent() {
        let root = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(root.path().join("a/b")).unwrap();
        std::fs::write(root.path().join("a/b/file"), b"x").unwrap();
        std::fs::write(root.path().join("a/keep"), b"x").unwrap();
        let tree = Worktree::open(root.path()).unwrap();
        tree.remove_and_prune("a/b/file").unwrap();
        assert!(!root.path().join("a/b").exists());
        assert!(root.path().join("a/keep").exists());
    }

    #[test]
    fn rejects_unsafe_tree_paths() {
        for bad in [
            "",
            "/etc/passwd",
            "../x",
            "a/../x",
            "a//b",
            ".git/hooks/pre-commit",
            ".GIT/config",
            "a/.Git/x",
            ".git./x",
            ".git /x",
            "a\\b",
            "a\0b",
            "./x",
        ] {
            assert!(validate_tree_path(bad).is_err(), "{bad:?} must be rejected");
        }
        for good in ["a", "dir/file.txt", ".gitignore", "a/.github/x", "x.git"] {
            assert!(
                validate_tree_path(good).is_ok(),
                "{good:?} must be accepted"
            );
        }
    }

    #[test]
    fn write_blob_refuses_symlink_ancestor_and_dot_git() {
        let dir = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        std::os::unix::fs::symlink(outside.path(), dir.path().join("link")).unwrap();
        assert!(check_parents(dir.path(), "link/evil").is_err());
        assert!(check_parents(dir.path(), ".git/hooks/pre-commit").is_err());
        assert!(check_parents(dir.path(), "../evil").is_err());
    }
}
