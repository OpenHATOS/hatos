//! Worktree access that never follows a symbolic-link parent.

use crate::{Error, Result};
use std::path::Path;

pub(crate) enum Entry {
    Missing,
    File,
    Symlink,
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
    static FAIL_WRITE_AFTER: std::cell::Cell<Option<usize>> = const { std::cell::Cell::new(None) };
    static FAIL_ROLLBACK_WRITE: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    static FAIL_INDEX_PUBLISH: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    static FAIL_HEAD_UPDATE: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

#[cfg(test)]
pub(crate) fn set_fail_write_after(count: Option<usize>) {
    FAIL_WRITE_AFTER.set(count);
}

#[cfg(test)]
pub(crate) fn set_fail_rollback_write(fail: bool) {
    FAIL_ROLLBACK_WRITE.set(fail);
}

#[cfg(test)]
pub(crate) fn set_fail_index_publish(fail: bool) {
    FAIL_INDEX_PUBLISH.set(fail);
}

#[cfg(test)]
pub(crate) fn set_fail_head_update(fail: bool) {
    FAIL_HEAD_UPDATE.set(fail);
}

#[cfg(test)]
pub(crate) fn take_fail_head_update() -> bool {
    FAIL_HEAD_UPDATE.replace(false)
}

#[cfg(test)]
fn check_injected_write_failure() -> Result<()> {
    if let Some(remaining) = FAIL_WRITE_AFTER.get() {
        if remaining == 0 {
            FAIL_WRITE_AFTER.set(None);
            return Err(Error::msg("injected worktree write I/O failure"));
        }
        FAIL_WRITE_AFTER.set(Some(remaining - 1));
    }
    Ok(())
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
        use rustix::fs::{AtFlags, FileType, statat};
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
            FileType::Symlink => Entry::Symlink,
            FileType::RegularFile => Entry::File,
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

    /// Descriptor-relative read of a regular file or symbolic link target (#30).
    ///
    /// Opens the leaf directly relative to the pinned parent directory descriptor using
    /// `O_NOFOLLOW | O_CLOEXEC | O_NONBLOCK`, eliminating the pathname reopen race between
    /// classification and reading and avoiding blocking on special files.
    pub(crate) fn read_entry(&self, rel: &str) -> Result<Option<(Vec<u8>, bool)>> {
        use rustix::fs::{FileType, Mode, OFlags, fstat, openat, readlinkat};
        use std::io::Read;
        if rel.is_empty() {
            return Ok(None);
        }
        let Some(fds) = self.parents(rel, false)? else {
            return Ok(None);
        };
        let parent = fds.last().unwrap_or(&self.0);
        let leaf = rel.rsplit('/').next().unwrap();
        let fd = match openat(
            parent,
            leaf,
            OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::CLOEXEC | OFlags::NONBLOCK,
            Mode::empty(),
        ) {
            Ok(fd) => fd,
            Err(rustix::io::Errno::NOENT | rustix::io::Errno::NXIO) => return Ok(None),
            Err(rustix::io::Errno::LOOP) => {
                let target = readlinkat(parent, leaf, Vec::new())?.into_bytes();
                return Ok(Some((target, false)));
            }
            Err(e) => return Err(e.into()),
        };
        let stat = fstat(&fd)?;
        if FileType::from_raw_mode(stat.st_mode) != FileType::RegularFile {
            return Ok(None);
        }
        let executable = stat.st_mode & 0o111 != 0;
        let mut file = std::fs::File::from(fd);
        let mut bytes = Vec::new();
        file.read_to_end(&mut bytes)?;
        Ok(Some((bytes, executable)))
    }

    pub(crate) fn ensure_dir(&self, rel: &str) -> Result<()> {
        use rustix::fs::{Mode, mkdirat};
        let fds = self.parents(rel, true)?.unwrap();
        let parent = fds.last().unwrap_or(&self.0);
        let leaf = rel.rsplit('/').next().unwrap();
        match mkdirat(parent, leaf, Mode::from_raw_mode(0o777)) {
            Ok(()) | Err(rustix::io::Errno::EXIST) => Ok(()),
            Err(e) => Err(e.into()),
        }
    }

    fn existing_parent_depth(&self, rel: &str) -> Result<usize> {
        use rustix::fs::{Mode, OFlags, openat};
        validate_tree_path(rel)?;
        let flags = OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC;
        let parts: Vec<_> = rel.split('/').collect();
        let mut current: Option<std::os::fd::OwnedFd> = None;
        let mut depth = 0;
        for part in &parts[..parts.len() - 1] {
            let parent = current.as_ref().unwrap_or(&self.0);
            match openat(parent, *part, flags, Mode::empty()) {
                Ok(fd) => {
                    current = Some(fd);
                    depth += 1;
                }
                Err(rustix::io::Errno::NOENT) => break,
                Err(rustix::io::Errno::NOTDIR | rustix::io::Errno::LOOP) => {
                    return Err(Error::msg(format!(
                        "'{rel}' is beyond a symbolic link or a parent is in the way"
                    )));
                }
                Err(e) => return Err(e.into()),
            }
        }
        Ok(depth)
    }

    fn snapshot(&self, rel: &str) -> Result<SavedEntry> {
        use rustix::fs::{FileType, Mode, OFlags, fstat, openat, readlinkat};
        use std::io::Read;
        let keep_ancestors = self.existing_parent_depth(rel)?;
        let Some(fds) = self.parents(rel, false)? else {
            return Ok(SavedEntry::Missing { keep_ancestors });
        };
        let parent = fds.last().unwrap_or(&self.0);
        let leaf = rel.rsplit('/').next().unwrap();
        let fd = match openat(
            parent,
            leaf,
            OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::CLOEXEC | OFlags::NONBLOCK,
            Mode::empty(),
        ) {
            Ok(fd) => fd,
            Err(rustix::io::Errno::NOENT | rustix::io::Errno::NXIO) => {
                return Ok(SavedEntry::Missing { keep_ancestors });
            }
            Err(rustix::io::Errno::LOOP) => {
                return Ok(SavedEntry::Symlink(
                    readlinkat(parent, leaf, Vec::new())?.into_bytes(),
                ));
            }
            Err(e) => return Err(e.into()),
        };
        let stat = fstat(&fd)?;
        match FileType::from_raw_mode(stat.st_mode) {
            FileType::RegularFile => {
                let mode_bits = stat.st_mode & 0o777;
                let mut file = std::fs::File::from(fd);
                let mut bytes = Vec::new();
                file.read_to_end(&mut bytes)?;
                Ok(SavedEntry::File { bytes, mode_bits })
            }
            FileType::Directory => Ok(SavedEntry::EmptyDir),
            _ => Ok(SavedEntry::Missing { keep_ancestors }),
        }
    }

    pub(crate) fn write_blob(
        &self,
        repo: &gix::Repository,
        rel: &str,
        id: gix::ObjectId,
        mode: gix::index::entry::Mode,
    ) -> Result<gix::index::entry::Stat> {
        let blob = repo.find_blob(id)?;
        let kind = WriteKind::from_index_mode(mode);
        self.write_data_inner(rel, &blob.data, kind, WritePhase::Forward { replace: true })
    }

    pub(crate) fn write_new_blob(
        &self,
        repo: &gix::Repository,
        rel: &str,
        id: gix::ObjectId,
        mode: gix::index::entry::Mode,
    ) -> Result<gix::index::entry::Stat> {
        let blob = repo.find_blob(id)?;
        let kind = WriteKind::from_index_mode(mode);
        self.write_data_inner(
            rel,
            &blob.data,
            kind,
            WritePhase::Forward { replace: false },
        )
    }

    fn write_data_inner(
        &self,
        rel: &str,
        data: &[u8],
        kind: WriteKind,
        phase: WritePhase,
    ) -> Result<gix::index::entry::Stat> {
        use rustix::fs::{AtFlags, Mode, OFlags, openat, renameat, symlinkat, unlinkat};
        use std::{io::Write, os::unix::ffi::OsStrExt};
        #[cfg(test)]
        match phase {
            WritePhase::Forward { .. } => check_injected_write_failure()?,
            WritePhase::Rollback => {
                if FAIL_ROLLBACK_WRITE.replace(false) {
                    return Err(Error::msg("injected rollback write I/O failure"));
                }
            }
        }
        let replace = match phase {
            WritePhase::Forward { replace } => replace,
            WritePhase::Rollback => true,
        };
        if matches!(kind, WriteKind::Symlink { validate: true }) {
            validate_symlink(data)?;
        }
        let is_symlink = matches!(kind, WriteKind::Symlink { .. });
        let fds = self.parents(rel, true)?.unwrap();
        let parent = fds.last().unwrap_or(&self.0);
        let leaf = rel.rsplit('/').next().unwrap();
        // Stage replacements in the same directory so failed writes preserve the leaf.
        let temp = if replace {
            loop {
                let name = staging_name();
                let result = if is_symlink {
                    symlinkat(std::ffi::OsStr::from_bytes(data), parent, name.as_str())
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
        } else if is_symlink {
            symlinkat(std::ffi::OsStr::from_bytes(data), parent, leaf)?;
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
                file.write_all(data)?;
                let mode_bits = match kind {
                    WriteKind::File { mode_bits } => mode_bits,
                    WriteKind::Symlink { .. } => 0o600,
                };
                rustix::fs::fchmod(&*file, Mode::from_raw_mode(mode_bits))?;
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
        self.remove_and_prune_up_to(rel, 0)
    }

    fn remove_and_prune_up_to(&self, rel: &str, keep_ancestors: usize) -> Result<()> {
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
        for i in (keep_ancestors..fds.len()).rev() {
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

#[derive(Clone, Copy)]
enum WriteKind {
    File { mode_bits: u32 },
    Symlink { validate: bool },
}

impl WriteKind {
    fn from_index_mode(mode: gix::index::entry::Mode) -> Self {
        if mode == gix::index::entry::Mode::SYMLINK {
            Self::Symlink { validate: true }
        } else if mode == gix::index::entry::Mode::FILE_EXECUTABLE {
            Self::File { mode_bits: 0o755 }
        } else {
            Self::File { mode_bits: 0o644 }
        }
    }
}

#[derive(Clone, Copy)]
enum WritePhase {
    Forward { replace: bool },
    Rollback,
}

enum SavedEntry {
    Missing { keep_ancestors: usize },
    File { bytes: Vec<u8>, mode_bits: u32 },
    Symlink(Vec<u8>),
    EmptyDir,
}

fn save_rollback_backup(bytes: &[u8]) -> std::result::Result<std::path::PathBuf, String> {
    use std::io::Write;
    let mut temp = tempfile::Builder::new()
        .prefix("hgit-rollback-")
        .tempfile()
        .map_err(|e| e.to_string())?;
    temp.write_all(bytes).map_err(|e| e.to_string())?;
    temp.flush().map_err(|e| e.to_string())?;
    let (_, path) = temp.keep().map_err(|e| e.error.to_string())?;
    Ok(path)
}

pub(crate) fn combine_rollback_error(original: Error, rollback_errors: &[String]) -> Error {
    if rollback_errors.is_empty() {
        original
    } else {
        Error::msg(format!(
            "{original}; rollback incomplete: {}",
            rollback_errors.join("; ")
        ))
    }
}

/// Best-effort rollback journal for worktree mutations in `checkout` and `restore` (#30).
///
/// Each touched path is snapshotted once before its first modification (preserving original file
/// permissions, raw symlink target bytes, and pre-existing ancestor directory depth). Callers
/// invoke [`WorktreeTxn::rollback`] on failure to receive any recovery diagnostics; [`Drop`] acts
/// as a fallback if the transaction is dropped without calling [`WorktreeTxn::commit`].
pub(crate) struct WorktreeTxn<'a> {
    worktree: &'a Worktree,
    saved: Vec<(String, SavedEntry)>,
    seen: std::collections::HashSet<String>,
    committed: bool,
}

impl<'a> WorktreeTxn<'a> {
    pub(crate) fn new(worktree: &'a Worktree) -> Self {
        Self {
            worktree,
            saved: Vec::new(),
            seen: std::collections::HashSet::new(),
            committed: false,
        }
    }

    fn record(&mut self, rel: &str) -> Result<()> {
        if self.seen.contains(rel) {
            return Ok(());
        }
        let saved = self.worktree.snapshot(rel)?;
        self.seen.insert(rel.to_owned());
        self.saved.push((rel.to_owned(), saved));
        Ok(())
    }

    pub(crate) fn remove_and_prune(&mut self, rel: &str) -> Result<()> {
        self.record(rel)?;
        self.worktree.remove_and_prune(rel)
    }

    pub(crate) fn remove_dir(&mut self, rel: &str) -> Result<()> {
        self.record(rel)?;
        self.worktree.remove_dir(rel)
    }

    pub(crate) fn write_blob(
        &mut self,
        repo: &gix::Repository,
        rel: &str,
        id: gix::ObjectId,
        mode: gix::index::entry::Mode,
    ) -> Result<gix::index::entry::Stat> {
        self.record(rel)?;
        self.worktree.write_blob(repo, rel, id, mode)
    }

    pub(crate) fn write_new_blob(
        &mut self,
        repo: &gix::Repository,
        rel: &str,
        id: gix::ObjectId,
        mode: gix::index::entry::Mode,
    ) -> Result<gix::index::entry::Stat> {
        self.record(rel)?;
        self.worktree.write_new_blob(repo, rel, id, mode)
    }

    pub(crate) fn commit(mut self) {
        self.committed = true;
        self.saved.clear();
    }

    pub(crate) fn rollback(&mut self) -> Vec<String> {
        if self.committed {
            return Vec::new();
        }
        self.committed = true;
        let mut errors = Vec::new();
        for (rel, entry) in self.saved.drain(..).rev() {
            match entry {
                SavedEntry::Missing { keep_ancestors } => {
                    if let Err(err) = self.worktree.remove_and_prune_up_to(&rel, keep_ancestors) {
                        errors.push(format!("'{rel}': {err}"));
                    }
                }
                SavedEntry::File { bytes, mode_bits } => {
                    if let Err(err) = self.worktree.write_data_inner(
                        &rel,
                        &bytes,
                        WriteKind::File { mode_bits },
                        WritePhase::Rollback,
                    ) {
                        let backup = match save_rollback_backup(&bytes) {
                            Ok(path) => format!(" (saved original bytes to {})", path.display()),
                            Err(backup_err) => format!(" (backup write failed: {backup_err})"),
                        };
                        errors.push(format!("'{rel}': {err}{backup}"));
                    }
                }
                SavedEntry::Symlink(target) => {
                    if let Err(err) = self.worktree.write_data_inner(
                        &rel,
                        &target,
                        WriteKind::Symlink { validate: false },
                        WritePhase::Rollback,
                    ) {
                        let backup = match save_rollback_backup(&target) {
                            Ok(path) => {
                                format!(" (saved original link target to {})", path.display())
                            }
                            Err(backup_err) => format!(" (backup write failed: {backup_err})"),
                        };
                        errors.push(format!("'{rel}': {err}{backup}"));
                    }
                }
                SavedEntry::EmptyDir => {
                    if let Err(err) = self.worktree.remove_and_prune(&rel) {
                        errors.push(format!("'{rel}': {err}"));
                        continue;
                    }
                    if let Err(err) = self.worktree.ensure_dir(&rel) {
                        errors.push(format!("'{rel}': {err}"));
                    }
                }
            }
        }
        errors
    }
}

impl Drop for WorktreeTxn<'_> {
    fn drop(&mut self) {
        let _ = self.rollback();
    }
}

/// A lock held from before reading the index until its atomic replacement (or after rollback).
#[allow(dead_code)]
pub(crate) struct IndexLock(Option<gix::lock::File>);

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
        Ok(Self(Some(lock)))
    }

    pub(crate) fn stage(&mut self, index: &gix::index::File) -> Result<()> {
        use std::io::Write;
        let file = self
            .0
            .as_mut()
            .ok_or_else(|| Error::msg("index lock already committed"))?;
        index.write_to(&mut *file, gix::index::write::Options::default())?;
        file.flush()?;
        Ok(())
    }

    pub(crate) fn commit(&mut self) -> Result<()> {
        #[cfg(test)]
        if FAIL_INDEX_PUBLISH.replace(false) {
            return Err(Error::msg("injected index publish failure"));
        }
        let file = self
            .0
            .take()
            .ok_or_else(|| Error::msg("index lock already committed"))?;
        match file.commit() {
            Ok(_) => Ok(()),
            Err(error) => {
                // Keep `.git/index.lock` held while callers roll back the worktree/HEAD.
                self.0 = Some(error.instance);
                Err(Error::msg(error.error.to_string()))
            }
        }
    }

    pub(crate) fn publish(mut self, index: &gix::index::File) -> Result<()> {
        self.stage(index)?;
        self.commit()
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

    #[test]
    fn read_entry_handles_files_symlinks_dirs_fifos_and_swapped_ancestors() {
        use std::os::unix::fs::PermissionsExt;

        let root = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        std::fs::write(root.path().join("plain.txt"), b"hello\n").unwrap();
        std::fs::write(root.path().join("run.sh"), b"#!/bin/sh\n").unwrap();
        std::fs::set_permissions(
            root.path().join("run.sh"),
            std::fs::Permissions::from_mode(0o755),
        )
        .unwrap();
        std::os::unix::fs::symlink("dangling/target", root.path().join("link")).unwrap();
        std::fs::create_dir(root.path().join("subdir")).unwrap();
        std::fs::write(outside.path().join("secret"), b"outside").unwrap();
        std::os::unix::fs::symlink(outside.path(), root.path().join("escaped")).unwrap();

        let tree = Worktree::open(root.path()).unwrap();
        assert_eq!(tree.read_entry("").unwrap(), None);
        assert_eq!(tree.read_entry("missing").unwrap(), None);
        assert_eq!(tree.read_entry("missing/child").unwrap(), None);
        assert_eq!(tree.read_entry("subdir").unwrap(), None);
        assert_eq!(
            tree.read_entry("plain.txt").unwrap(),
            Some((b"hello\n".to_vec(), false))
        );
        assert_eq!(
            tree.read_entry("run.sh").unwrap(),
            Some((b"#!/bin/sh\n".to_vec(), true))
        );
        assert_eq!(
            tree.read_entry("link").unwrap(),
            Some((b"dangling/target".to_vec(), false))
        );
        assert!(tree.read_entry("escaped/secret").is_err());

        // Named pipe (FIFO) must return Ok(None) without blocking thanks to O_NONBLOCK.
        rustix::fs::mknodat(
            &tree.0,
            "pipe",
            rustix::fs::FileType::Fifo,
            rustix::fs::Mode::from_raw_mode(0o600),
            0,
        )
        .unwrap();
        assert_eq!(tree.read_entry("pipe").unwrap(), None);

        // UNIX domain socket (openat -> ENXIO) must also return Ok(None).
        let _listener = std::os::unix::net::UnixListener::bind(root.path().join("sock")).unwrap();
        assert_eq!(tree.read_entry("sock").unwrap(), None);
    }

    #[test]
    fn worktree_txn_rolls_back_files_symlinks_and_empty_dirs_on_drop() {
        use std::os::unix::fs::PermissionsExt;

        let dir = tempfile::tempdir().unwrap();
        let repo = gix::init(dir.path()).unwrap();
        let blob_new = repo.write_blob(b"replaced\n").unwrap().detach();
        let blob_link = repo.write_blob(b"new-target").unwrap().detach();

        std::fs::write(dir.path().join("keep.sh"), b"orig-exec\n").unwrap();
        std::fs::set_permissions(
            dir.path().join("keep.sh"),
            std::fs::Permissions::from_mode(0o755),
        )
        .unwrap();
        std::os::unix::fs::symlink("orig-target", dir.path().join("sym")).unwrap();
        std::fs::create_dir(dir.path().join("was_empty_dir")).unwrap();

        let tree = Worktree::open(dir.path()).unwrap();
        {
            let mut txn = WorktreeTxn::new(&tree);
            txn.write_blob(&repo, "keep.sh", blob_new, gix::index::entry::Mode::FILE)
                .unwrap();
            txn.write_blob(&repo, "sym", blob_link, gix::index::entry::Mode::SYMLINK)
                .unwrap();
            txn.remove_dir("was_empty_dir").unwrap();
            txn.write_new_blob(
                &repo,
                "was_empty_dir",
                blob_new,
                gix::index::entry::Mode::FILE,
            )
            .unwrap();
            txn.write_new_blob(
                &repo,
                "added/nested.txt",
                blob_new,
                gix::index::entry::Mode::FILE,
            )
            .unwrap();
            // Drop without commit() -> automatic rollback in reverse order.
        }

        assert_eq!(
            std::fs::read(dir.path().join("keep.sh")).unwrap(),
            b"orig-exec\n"
        );
        assert_ne!(
            std::fs::metadata(dir.path().join("keep.sh"))
                .unwrap()
                .permissions()
                .mode()
                & 0o111,
            0
        );
        assert_eq!(
            std::fs::read_link(dir.path().join("sym")).unwrap(),
            std::path::Path::new("orig-target")
        );
        assert!(dir.path().join("was_empty_dir").is_dir());
        assert!(!dir.path().join("added").exists());
    }

    #[test]
    fn rollback_preserves_private_mode_non_utf8_symlink_and_existing_empty_parent() {
        use std::os::unix::{ffi::OsStrExt, fs::PermissionsExt};

        let dir = tempfile::tempdir().unwrap();
        let repo = gix::init(dir.path()).unwrap();
        let blob_new = repo.write_blob(b"new-content\n").unwrap().detach();
        let blob_link = repo.write_blob(b"valid-utf8").unwrap().detach();

        std::fs::write(dir.path().join("secret.key"), b"top-secret\n").unwrap();
        std::fs::set_permissions(
            dir.path().join("secret.key"),
            std::fs::Permissions::from_mode(0o600),
        )
        .unwrap();
        let raw_target = std::ffi::OsStr::from_bytes(b"raw-\xff-target");
        std::os::unix::fs::symlink(raw_target, dir.path().join("rawlink")).unwrap();
        std::fs::create_dir(dir.path().join("preexisting")).unwrap();

        let tree = Worktree::open(dir.path()).unwrap();
        let mut txn = WorktreeTxn::new(&tree);
        txn.write_blob(&repo, "secret.key", blob_new, gix::index::entry::Mode::FILE)
            .unwrap();
        txn.write_blob(
            &repo,
            "rawlink",
            blob_link,
            gix::index::entry::Mode::SYMLINK,
        )
        .unwrap();
        txn.write_new_blob(
            &repo,
            "preexisting/child.txt",
            blob_new,
            gix::index::entry::Mode::FILE,
        )
        .unwrap();
        txn.write_new_blob(
            &repo,
            "preexisting/newsub/child.txt",
            blob_new,
            gix::index::entry::Mode::FILE,
        )
        .unwrap();
        assert_eq!(txn.rollback(), Vec::<String>::new());

        assert_eq!(
            std::fs::read(dir.path().join("secret.key")).unwrap(),
            b"top-secret\n"
        );
        assert_eq!(
            std::fs::metadata(dir.path().join("secret.key"))
                .unwrap()
                .permissions()
                .mode()
                & 0o777,
            0o600
        );
        assert_eq!(
            std::fs::read_link(dir.path().join("rawlink"))
                .unwrap()
                .as_os_str()
                .as_bytes(),
            b"raw-\xff-target"
        );
        // Pre-existing empty parent must remain; newly created child subdir must be pruned.
        assert!(dir.path().join("preexisting").is_dir());
        assert!(!dir.path().join("preexisting/child.txt").exists());
        assert!(!dir.path().join("preexisting/newsub").exists());
    }

    #[test]
    fn rollback_write_failure_reports_error_and_saves_private_backup() {
        let dir = tempfile::tempdir().unwrap();
        let repo = gix::init(dir.path()).unwrap();
        let blob_new = repo.write_blob(b"short\n").unwrap().detach();
        std::fs::write(dir.path().join("dirty.txt"), b"uncommitted-user-data\n").unwrap();

        let tree = Worktree::open(dir.path()).unwrap();
        let mut txn = WorktreeTxn::new(&tree);
        txn.write_blob(&repo, "dirty.txt", blob_new, gix::index::entry::Mode::FILE)
            .unwrap();
        set_fail_rollback_write(true);
        let errors = txn.rollback();
        set_fail_rollback_write(false);

        assert_eq!(errors.len(), 1);
        let msg = &errors[0];
        assert!(msg.contains("injected rollback write"), "{msg}");
        let start = msg
            .find("saved original bytes to ")
            .expect("backup path must be reported")
            + "saved original bytes to ".len();
        let end = msg[start..].find(')').unwrap() + start;
        let backup_path = std::path::Path::new(&msg[start..end]);
        assert_eq!(
            std::fs::read(backup_path).unwrap(),
            b"uncommitted-user-data\n"
        );
        let _ = std::fs::remove_file(backup_path);
    }
}
