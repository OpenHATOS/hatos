//! `hgit add`, `commit` and `log`.

use crate::{Change, Error, Result, status, workdir};
use gix::bstr::{BStr, ByteSlice};
use std::{
    collections::HashSet,
    path::{Component, Path, PathBuf},
};

/// Resolve `spec` (relative to `cwd`) to a repository-relative path with `/`
/// separators. The repository root is the empty string.
pub(crate) fn repo_relative(workdir: &Path, cwd: &Path, spec: &Path) -> Result<String> {
    let mut parts: Vec<std::ffi::OsString> = Vec::new();
    let absolute = if spec.is_absolute() {
        spec.to_path_buf()
    } else {
        cwd.join(spec)
    };
    for component in absolute.components() {
        match component {
            Component::ParentDir => {
                parts.pop();
            }
            Component::Normal(name) => parts.push(name.to_owned()),
            _ => {}
        }
    }
    let normalized: PathBuf = std::iter::once(Component::RootDir.as_os_str().to_owned())
        .chain(parts)
        .collect();
    let relative = normalized
        .strip_prefix(workdir)
        .map_err(|_| Error::msg(format!("'{}' is outside the repository", spec.display())))?;
    relative
        .components()
        .map(|c| {
            c.as_os_str()
                .to_str()
                .ok_or_else(|| Error::msg("repository-relative path is not valid UTF-8"))
        })
        .collect::<Result<Vec<_>>>()
        .map(|parts| parts.join("/"))
}

pub(crate) fn matches(spec: &str, path: &str) -> bool {
    spec.is_empty()
        || path == spec
        || path
            .strip_prefix(spec)
            .is_some_and(|rest| rest.starts_with('/'))
}

pub(crate) fn load_index(repo: &gix::Repository) -> Result<gix::index::File> {
    match repo.open_index() {
        Ok(index) => Ok(index),
        Err(_) if !repo.index_path().exists() => Ok(gix::index::File::from_state(
            gix::index::State::new(repo.object_hash()),
            repo.index_path(),
        )),
        Err(error) => Err(error.into()),
    }
}

/// Stage the changes at `specs` (relative to `cwd`): new, modified and deleted
/// files, honoring `.gitignore`. A spec of `.` stages everything below `cwd`.
///
/// # Errors
///
/// Returns an error if a spec matches nothing, lies outside the repository, or
/// the index cannot be written.
pub fn add(repo: &gix::Repository, cwd: &Path, specs: &[PathBuf]) -> Result<usize> {
    use gix::index::entry::{Flags, Mode, Stat};

    let root = workdir(repo)?;
    let cwd = std::fs::canonicalize(cwd)?;
    let specs = specs
        .iter()
        .map(|spec| repo_relative(&root, &cwd, spec).map(|rel| (spec, rel)))
        .collect::<Result<Vec<_>>>()?;
    let changes = status(repo)?;
    let mut index = load_index(repo)?;

    let mut selected: Vec<(String, bool)> = Vec::new(); // (path, deleted)
    for (spec, relative) in &specs {
        let mut any = false;
        for entry in &changes {
            let Some(unstaged) = entry.unstaged else {
                continue;
            };
            if !matches(relative, &entry.path) {
                continue;
            }
            any = true;
            if !selected.iter().any(|(path, _)| *path == entry.path) {
                selected.push((entry.path.clone(), unstaged == Change::Deleted));
            }
        }
        let tracked = index
            .entries()
            .iter()
            .any(|e| matches(relative, e.path(&index).to_str_lossy().as_ref()));
        if !any && !tracked {
            return Err(Error::msg(format!(
                "pathspec '{}' did not match any files",
                spec.display()
            )));
        }
    }

    let paths: HashSet<&str> = selected.iter().map(|(path, _)| path.as_str()).collect();
    index.remove_entries(|_, path, _| paths.contains(path.to_str_lossy().as_ref()));
    for (path, deleted) in &selected {
        if *deleted {
            continue;
        }
        let absolute = root.join(path);
        let metadata = std::fs::symlink_metadata(&absolute)?;
        let (bytes, mode) = if metadata.file_type().is_symlink() {
            use std::os::unix::ffi::OsStrExt;
            (
                std::fs::read_link(&absolute)?
                    .as_os_str()
                    .as_bytes()
                    .to_vec(),
                Mode::SYMLINK,
            )
        } else {
            use std::os::unix::fs::PermissionsExt;
            let mode = if metadata.permissions().mode() & 0o111 != 0 {
                Mode::FILE_EXECUTABLE
            } else {
                Mode::FILE
            };
            (std::fs::read(&absolute)?, mode)
        };
        let id = repo.write_blob(&bytes)?.detach();
        let stat = Stat::from_fs(&gix::index::fs::Metadata::from_path_no_follow(&absolute)?)
            .map_err(|e| Error::msg(e.to_string()))?;
        index.dangerously_push_entry(stat, id, Flags::empty(), mode, BStr::new(path.as_bytes()));
    }
    index.sort_entries();
    crate::write_index(&mut index)?;
    Ok(selected.len())
}

pub(crate) fn tree_from_index(
    repo: &gix::Repository,
    index: &gix::index::File,
) -> Result<gix::ObjectId> {
    let mut editor = repo.edit_tree(gix::ObjectId::empty_tree(repo.object_hash()))?;
    for entry in index.entries() {
        let path = entry.path(index);
        if entry.stage_raw() != 0 {
            return Err(Error::msg(format!("unresolved conflict in '{path}'")));
        }
        let mode = entry
            .mode
            .to_tree_entry_mode()
            .ok_or_else(|| Error::msg(format!("unsupported file type for '{path}'")))?;
        editor.upsert(path.to_str_lossy().as_ref(), mode.kind(), entry.id)?;
    }
    Ok(editor.write()?.detach())
}

pub(crate) fn finish_message(message: &str) -> String {
    let mut message = message.to_owned();
    if !message.ends_with('\n') {
        message.push('\n');
    }
    message
}

/// Commit the index to the current branch and return the new commit id.
///
/// The author and committer come from `user.name` and `user.email` in the Git
/// configuration, or from `GIT_AUTHOR_NAME`, `GIT_AUTHOR_EMAIL`,
/// `GIT_COMMITTER_NAME` and `GIT_COMMITTER_EMAIL`.
///
/// # Errors
///
/// Returns an error if nothing changed (unless `allow_empty`), there are
/// unresolved conflicts, or no identity is configured.
pub fn commit(repo: &gix::Repository, message: &str, allow_empty: bool) -> Result<gix::ObjectId> {
    let index = load_index(repo)?;
    let tree = tree_from_index(repo, &index)?;
    let parent = repo.head_id().ok().map(gix::Id::detach);
    if let Some(parent) = parent
        && !allow_empty
        && repo.find_commit(parent)?.tree_id()?.detach() == tree
    {
        return Err(Error::msg("nothing to commit (use `hgit add` first)"));
    }
    let message = finish_message(message);
    let id = repo
        .commit("HEAD", message, tree, parent)
        .map_err(|e| Error::msg(format!(
            "{e} (set user.name and user.email, or GIT_AUTHOR_NAME/GIT_AUTHOR_EMAIL and GIT_COMMITTER_NAME/GIT_COMMITTER_EMAIL)"
        )))?;
    Ok(id.detach())
}

/// One commit in the history.
#[derive(Debug, Clone)]
pub struct LogEntry {
    pub id: String,
    pub author: String,
    pub date: String,
    pub message: String,
}

/// The newest `limit` commits reachable from HEAD, newest first.
///
/// # Errors
///
/// Returns an error if there are no commits yet or history cannot be read.
pub fn log(repo: &gix::Repository, limit: usize) -> Result<Vec<LogEntry>> {
    let head = repo
        .head_id()
        .map_err(|_| Error::msg("your current branch has no commits yet"))?
        .detach();
    let walk = repo
        .rev_walk([head])
        .sorting(gix::revision::walk::Sorting::ByCommitTime(
            gix::traverse::commit::simple::CommitTimeOrder::NewestFirst,
        ))
        .all()?;
    let mut entries = Vec::new();
    for info in walk.take(limit) {
        let commit = repo.find_commit(info?.id)?;
        let author = commit.author()?;
        entries.push(LogEntry {
            id: commit.id.to_string(),
            author: format!("{} <{}>", author.name, author.email),
            date: author.time()?.format(gix::date::time::format::DEFAULT)?,
            message: commit.message_raw_sloppy().to_str_lossy().into_owned(),
        });
    }
    Ok(entries)
}
