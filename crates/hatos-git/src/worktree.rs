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
    use std::os::unix::{ffi::OsStrExt, fs::PermissionsExt};
    check_parents(root, rel)?;
    let path = root.join(rel);
    match std::fs::symlink_metadata(&path) {
        Ok(metadata) if metadata.file_type().is_symlink() => Ok(Entry::Symlink(
            std::fs::read_link(path)?.as_os_str().as_bytes().to_vec(),
        )),
        Ok(metadata) if metadata.is_file() => Ok(Entry::File {
            executable: metadata.permissions().mode() & 0o111 != 0,
        }),
        Ok(_) => Ok(Entry::Dir),
        Err(error)
            if matches!(
                error.kind(),
                std::io::ErrorKind::NotFound | std::io::ErrorKind::NotADirectory
            ) =>
        {
            Ok(Entry::Missing)
        }
        Err(error) => Err(error.into()),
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
pub(crate) fn write_blob(
    repo: &gix::Repository,
    root: &Path,
    rel: &str,
    id: gix::ObjectId,
    mode: gix::index::entry::Mode,
) -> Result<gix::index::entry::Stat> {
    use std::os::unix::{ffi::OsStrExt, fs::PermissionsExt};
    validate_tree_path(rel)?;
    check_parents(root, rel)?;
    let path = root.join(rel);
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    if std::fs::symlink_metadata(&path).is_ok() {
        std::fs::remove_file(&path)?;
    }
    let blob = repo.find_blob(id)?;
    if mode == gix::index::entry::Mode::SYMLINK {
        std::os::unix::fs::symlink(std::ffi::OsStr::from_bytes(&blob.data), &path)?;
    } else {
        use std::io::Write;
        let mut file = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&path)?;
        file.write_all(&blob.data)?;
        let permissions = if mode == gix::index::entry::Mode::FILE_EXECUTABLE {
            0o755
        } else {
            0o644
        };
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(permissions))?;
    }
    Ok(gix::index::entry::Stat::from_fs(
        &gix::index::fs::Metadata::from_path_no_follow(&path)?,
    )?)
}

#[allow(dead_code)]
pub(crate) fn remove_and_prune(root: &Path, rel: &str) -> Result<()> {
    let path = root.join(rel);
    std::fs::remove_file(&path)?;
    let mut parent = path.parent();
    while let Some(dir) = parent.filter(|dir| *dir != root) {
        if std::fs::remove_dir(dir).is_err() {
            break;
        }
        parent = dir.parent();
    }
    Ok(())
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
