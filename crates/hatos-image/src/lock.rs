//! The whole-file image lock.
//!
//! Every command that writes or repairs an image takes an `F_OFD_SETLK` write
//! lock over the whole file in one atomic call. The call's result is the only
//! authority (no `F_OFD_GETLK` pre-check, which would race). QEMU's raw-file
//! byte locks conflict with it in both directions.

use std::{
    fs::{File, OpenOptions},
    io,
    os::{fd::AsRawFd, unix::fs::MetadataExt},
    path::{Path, PathBuf},
};

/// A held lock; the descriptor is kept so every read and write of the run goes through it.
#[derive(Debug)]
pub struct ImageLock {
    file: File,
    path: PathBuf,
}

impl ImageLock {
    /// The locked file, for positioned reads and writes.
    #[must_use]
    pub fn file(&self) -> &File {
        &self.file
    }

    /// The path the lock was taken through.
    #[must_use]
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Unlink the path, but only while it still names the locked inode.
    ///
    /// Used by a creator to undo its own `create_new`; a path that was
    /// replaced meanwhile belongs to someone else and is left alone.
    ///
    /// # Errors
    /// An I/O error other than the path having vanished.
    pub fn unlink_if_still_named(&self) -> io::Result<bool> {
        if !names_same_inode(&self.file, &self.path)? {
            return Ok(false);
        }
        match std::fs::remove_file(&self.path) {
            Ok(()) => Ok(true),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(false),
            Err(e) => Err(e),
        }
    }
}

fn in_use(path: &Path) -> io::Error {
    io::Error::new(
        io::ErrorKind::WouldBlock,
        format!(
            "HATOS image {} is in use by a running VM or another hatos-image; stop it first",
            path.display()
        ),
    )
}

#[expect(unsafe_code, reason = "fcntl(2) F_OFD_SETLK has no safe std wrapper")]
fn try_lock_kind(file: &File, lock_type: libc::c_int) -> io::Result<bool> {
    // SAFETY: a zeroed `flock` is a valid initial value; every field the call reads is set below.
    let mut request: libc::flock = unsafe { std::mem::zeroed() };
    request.l_type = i16::try_from(lock_type).expect("a small constant");
    request.l_whence = i16::try_from(libc::SEEK_SET).expect("a small constant");
    request.l_start = 0;
    request.l_len = 0; // to the end of the file and beyond
    request.l_pid = 0; // required to be 0 for open file description locks
    // SAFETY: the descriptor is valid and `request` points to a live `flock` for the call.
    let r = unsafe { libc::fcntl(file.as_raw_fd(), libc::F_OFD_SETLK, &raw const request) };
    if r == 0 {
        return Ok(true);
    }
    let err = io::Error::last_os_error();
    match err.raw_os_error() {
        Some(libc::EAGAIN | libc::EACCES) => Ok(false),
        _ => Err(err),
    }
}

pub(crate) fn try_lock(file: &File) -> io::Result<bool> {
    try_lock_kind(file, libc::F_WRLCK)
}

fn try_flock_exclusive(file: &File) -> io::Result<bool> {
    match rustix::fs::flock(file, rustix::fs::FlockOperation::NonBlockingLockExclusive) {
        Ok(()) => Ok(true),
        Err(rustix::io::Errno::AGAIN) => Ok(false),
        Err(err) => Err(io::Error::from(err)),
    }
}

fn names_same_inode(file: &File, path: &Path) -> io::Result<bool> {
    let held = file.metadata()?;
    match std::fs::metadata(path) {
        Ok(now) => Ok(held.dev() == now.dev() && held.ino() == now.ino()),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(e) => Err(e),
    }
}

/// Lock `path` for writing, hooking `after_open(attempt)` between the open and
/// the lock (tests use it to replace the path).
///
/// # Errors
/// [`io::ErrorKind::WouldBlock`] with the in-use message when another open
/// file description holds a conflicting lock; [`io::ErrorKind::Other`] when the
/// path names a different file after the lock, twice in a row.
pub fn lock_image_with(path: &Path, mut after_open: impl FnMut(u32)) -> io::Result<ImageLock> {
    for attempt in 0..2 {
        let file = OpenOptions::new().read(true).write(true).open(path)?;
        after_open(attempt);
        if !try_lock(&file)? {
            return Err(in_use(path));
        }
        if names_same_inode(&file, path)? {
            return Ok(ImageLock {
                file,
                path: path.to_path_buf(),
            });
        }
        // Dropping `file` here closes the descriptor and so releases its lock.
    }
    Err(io::Error::other(format!(
        "HATOS image {} changed while locking; retry",
        path.display()
    )))
}

fn finish_open_file_lock(file: File, path: &Path) -> io::Result<ImageLock> {
    if !names_same_inode(&file, path)? {
        return Err(io::Error::other(format!(
            "HATOS image {} changed while locking; retry",
            path.display()
        )));
    }
    Ok(ImageLock {
        file,
        path: path.to_path_buf(),
    })
}

/// Lock an already open descriptor of `path` (the creator's own `create_new`
/// descriptor), then check that the path still names it. There is no reopen:
/// the caller holds the inode it created and must not follow a replacement.
///
/// # Errors
/// [`io::ErrorKind::WouldBlock`] with the in-use message when another open file
/// description locked the inode first (the caller must then leave the file
/// alone: it is that other process's now); [`io::ErrorKind::Other`] when the
/// path no longer names the descriptor's file.
pub fn lock_open_file(file: File, path: &Path) -> io::Result<ImageLock> {
    if !try_lock(&file)? {
        return Err(in_use(path));
    }
    finish_open_file_lock(file, path)
}

/// Lock an already open read-only descriptor of `path` for backup retirement:
/// takes a shared `F_OFD_SETLK` read lock (conflicting with any `F_WRLCK`
/// writer or rollback) and a non-blocking exclusive `flock(2)` (serializing
/// concurrent read-only retirees on the same inode), then checks that `path`
/// still names the descriptor's file.
pub(crate) fn lock_open_file_readonly_retire(file: File, path: &Path) -> io::Result<ImageLock> {
    if !try_lock_kind(&file, libc::F_RDLCK)? || !try_flock_exclusive(&file)? {
        return Err(in_use(path));
    }
    finish_open_file_lock(file, path)
}

/// Lock `path` for writing: see [`lock_image_with`].
///
/// # Errors
/// As [`lock_image_with`].
pub fn lock_image(path: &Path) -> io::Result<ImageLock> {
    lock_image_with(path, |_| {})
}
