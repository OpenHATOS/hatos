//! The `/data` directory layout: a version and the directories to keep.

use std::{
    fs, io,
    io::{Read, Write},
    os::{
        fd::AsRawFd,
        unix::fs::{DirBuilderExt, OpenOptionsExt, PermissionsExt},
    },
    path::{Component, Path, PathBuf},
    sync::atomic::{AtomicU64, Ordering},
    time::{SystemTime, UNIX_EPOCH},
};

use crate::ParseError;

/// The file under the data root that records the applied layout version.
const VERSION_FILE: &str = ".hatos-layout";

/// The largest marker accepted; a longer file is refused, never read in part.
const MARKER_LIMIT: u64 = 4096;

/// One directory of the layout.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LayoutDir {
    /// Absolute path below the data root, such as `/var/log`.
    pub path: PathBuf,
    /// Permission bits for a directory created here.
    pub mode: u32,
}

/// The layout manifest (`config/data-layout`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DataLayout {
    /// Bumped whenever directories are added.
    pub version: u32,
    /// Directories, parents first.
    pub dirs: Vec<LayoutDir>,
}

/// What [`ensure_layout`] did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LayoutReport {
    /// Directories created, as listed in the layout.
    pub created: Vec<PathBuf>,
    /// The recorded version after the run (never lower than before).
    pub version: u32,
}

fn bad(line: usize, why: impl std::fmt::Display) -> ParseError {
    ParseError {
        file: "data layout",
        line,
        message: why.to_string(),
    }
}

/// Parse `version N` followed by `dir PATH MODE` lines (parents first).
///
/// # Errors
/// A missing or repeated version, or a malformed, relative, escaping,
/// duplicate or orphaned directory line.
pub fn parse_layout(text: &str) -> Result<DataLayout, ParseError> {
    let mut version = None;
    let mut dirs: Vec<LayoutDir> = Vec::new();
    for (n, raw) in text.lines().enumerate() {
        let line = n + 1;
        let trimmed = raw.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        let tokens: Vec<&str> = trimmed.split_whitespace().collect();
        match tokens.as_slice() {
            ["version", v] => {
                if version.is_some() {
                    return Err(bad(line, "version given twice"));
                }
                version = Some(
                    v.parse::<u32>()
                        .map_err(|_| bad(line, "version is not a number"))?,
                );
            }
            ["dir", name, mode] => {
                if version.is_none() {
                    return Err(bad(line, "the first entry must be `version N`"));
                }
                let path = PathBuf::from(name);
                let clean = path.is_absolute()
                    && path.components().count() > 1
                    && path
                        .components()
                        .all(|c| matches!(c, Component::RootDir | Component::Normal(_)));
                if !clean {
                    return Err(bad(
                        line,
                        format!("{name:?} must be an absolute path without `..`"),
                    ));
                }
                // HATOS: the marker, its lock and its temporary files live at
                // the data root under this name; a directory there breaks them.
                if path.components().nth(1).is_some_and(|c| {
                    c.as_os_str()
                        .as_encoded_bytes()
                        .starts_with(VERSION_FILE.as_bytes())
                }) {
                    return Err(bad(
                        line,
                        format!("{name:?} is reserved for the layout marker ({VERSION_FILE}*)"),
                    ));
                }
                if dirs.iter().any(|d| d.path == path) {
                    return Err(bad(line, format!("duplicate directory {name:?}")));
                }
                if let Some(parent) = path.parent().filter(|p| p.components().count() > 1)
                    && !dirs.iter().any(|d| d.path == parent)
                {
                    return Err(bad(
                        line,
                        format!("parent of {name:?} is not listed before it"),
                    ));
                }
                let mode = u32::from_str_radix(mode, 8)
                    .ok()
                    .filter(|m| *m <= 0o7777)
                    .ok_or_else(|| bad(line, format!("{mode:?} is not an octal mode")))?;
                dirs.push(LayoutDir { path, mode });
            }
            _ => return Err(bad(line, "expected `version N` or `dir PATH MODE`")),
        }
    }
    let version = version.ok_or_else(|| bad(0, "no `version N` line"))?;
    Ok(DataLayout { version, dirs })
}

/// The filesystem operations [`ensure_layout`] needs.
pub trait LayoutFs {
    /// `Some(true)` for a directory, `Some(false)` for anything else, `None` when absent.
    ///
    /// # Errors
    /// Other I/O errors.
    fn is_dir(&self, p: &Path) -> io::Result<Option<bool>>;
    /// Create one directory with exactly `mode`.
    ///
    /// # Errors
    /// Creation failed.
    fn mkdir(&mut self, p: &Path, mode: u32) -> io::Result<()>;
    /// Read a small text file; `None` when absent.
    ///
    /// # Errors
    /// Other I/O errors.
    fn read(&self, p: &Path) -> io::Result<Option<String>>;
    /// Replace a small text file.
    ///
    /// # Errors
    /// Writing failed.
    fn write(&mut self, p: &Path, text: &str) -> io::Result<()>;
}

/// The real filesystem.
#[derive(Debug, Default, Clone, Copy)]
pub struct RealLayoutFs;

impl LayoutFs for RealLayoutFs {
    fn is_dir(&self, p: &Path) -> io::Result<Option<bool>> {
        match fs::symlink_metadata(p) {
            Ok(m) => Ok(Some(m.is_dir())),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(e),
        }
    }

    fn mkdir(&mut self, p: &Path, mode: u32) -> io::Result<()> {
        mkdir_with_mode(p, mode, |p, mode| {
            fs::set_permissions(p, fs::Permissions::from_mode(mode))
        })
    }

    fn read(&self, p: &Path) -> io::Result<Option<String>> {
        // HATOS: the marker must be a regular file; a link could point anywhere,
        // and O_NONBLOCK keeps a FIFO in its place from blocking the open.
        let file = match fs::OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
            .open(p)
        {
            Ok(f) => f,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(not_regular(p, &e)),
        };
        if !file.metadata()?.is_file() {
            return Err(io::Error::other(format!(
                "{} is not a regular file",
                p.display()
            )));
        }
        // HATOS: read one byte past the limit so an oversized marker is
        // refused instead of being parsed from its first 4096 bytes.
        let mut text = String::new();
        file.take(MARKER_LIMIT + 1).read_to_string(&mut text)?;
        if text.len() as u64 > MARKER_LIMIT {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!(
                    "{} is too large for a layout marker (over {MARKER_LIMIT} bytes)",
                    p.display()
                ),
            ));
        }
        Ok(Some(text))
    }

    fn write(&mut self, p: &Path, text: &str) -> io::Result<()> {
        publish(p, text, flock_exclusive, &mut io::stdout(), || {})
    }
}

/// Create the directory `p` with `mode`; `set_mode` then sets the mode exactly
/// (the umask may have stripped bits). When `set_mode` fails, the directory
/// this call created is removed again, so a retry creates it with its mode
/// instead of finding it with the wrong one. `set_mode` is a seam for tests.
///
/// # Errors
/// The creation or `set_mode` error.
pub(crate) fn mkdir_with_mode(
    p: &Path,
    mode: u32,
    set_mode: impl FnOnce(&Path, u32) -> io::Result<()>,
) -> io::Result<()> {
    fs::DirBuilder::new().mode(mode).create(p)?;
    set_mode(p, mode).inspect_err(|_| {
        // HATOS: the new directory is still empty and ours; never publish it.
        let _ = fs::remove_dir(p);
    })
}

/// Publish `text` as the marker `p`: under an exclusive `flock(2)` on
/// `{p}.lock`, re-read the marker, drop the write when a version at least as
/// new is there, else write a uniquely named temporary file in the same
/// directory, sync it and rename it over `p`. `lock` takes the lock on the
/// open lock file (`flock_exclusive` in production); `before_rename` runs after
/// the recheck and before the rename. Both are seams for tests.
///
/// HATOS: the lock serializes the whole read-compare-write-rename, so a slow
/// writer holding an older version can never rename over a newer one. A kernel
/// without `flock(2)` (`ENOSYS`, the Rust kernel for now) gets one line on `log`
/// and the same steps without the lock: `storage.service` is the only writer.
pub(crate) fn publish(
    p: &Path,
    text: &str,
    lock: impl FnOnce(&fs::File) -> io::Result<()>,
    log: &mut impl Write,
    before_rename: impl FnOnce(),
) -> io::Result<()> {
    let _lock = lock_for(p, lock, log)?;
    let ours = recorded_version(text);
    // HATOS: a read error is not "absent": stop before anything can replace
    // a newer marker this run could not see.
    let current = RealLayoutFs.read(p)?.as_deref().and_then(recorded_version);
    if ours.is_some() && current >= ours {
        return Ok(());
    }
    let (tmp, mut file) = create_unique_tmp(p)?;
    let published = file
        .write_all(text.as_bytes())
        .and_then(|()| file.sync_all())
        .and_then(|()| {
            before_rename();
            fs::rename(&tmp, p)
        });
    if published.is_err() {
        let _ = fs::remove_file(&tmp);
    }
    published?;
    if let Some(dir) = p.parent() {
        // Best effort: make the rename itself durable.
        let _ = fs::File::open(dir).and_then(|d| d.sync_all());
    }
    Ok(())
}

/// Take the exclusive lock for marker `p`; it is released when the returned
/// file is dropped. The lock file is a regular file next to the marker, opened
/// without following links. `ENOSYS` from `lock` is logged and tolerated;
/// any other error fails.
fn lock_for(
    p: &Path,
    lock: impl FnOnce(&fs::File) -> io::Result<()>,
    log: &mut impl Write,
) -> io::Result<fs::File> {
    let mut name = p.as_os_str().to_owned();
    name.push(".lock");
    let path = PathBuf::from(name);
    let file = fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC | libc::O_NONBLOCK)
        .open(&path)
        .map_err(|e| not_regular(&path, &e))?;
    if !file.metadata()?.is_file() {
        return Err(io::Error::other(format!(
            "{} is not a regular file",
            path.display()
        )));
    }
    match lock(&file) {
        Ok(()) => {}
        Err(e) if e.raw_os_error() == Some(libc::ENOSYS) => {
            // A closed log must never stop the publication.
            let _ = writeln!(
                log,
                "HATOS mount: flock unsupported; publishing the layout marker without a lock"
            );
        }
        Err(e) => return Err(e),
    }
    Ok(file)
}

/// `flock(file, LOCK_EX)`, retried on `EINTR`.
#[expect(unsafe_code, reason = "flock(2) has no safe std wrapper")]
pub(crate) fn flock_exclusive(file: &fs::File) -> io::Result<()> {
    loop {
        // SAFETY: the descriptor is owned by `file`, which outlives the call.
        let rc = unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX) };
        if rc == 0 {
            return Ok(());
        }
        let e = io::Error::last_os_error();
        if e.kind() != io::ErrorKind::Interrupted {
            return Err(e);
        }
    }
}

/// A fresh temporary file next to `p`: `{name}.tmp.{pid}.{nanos}.{n}`,
/// created exclusively, so no two publishers (or runs) share one.
fn create_unique_tmp(p: &Path) -> io::Result<(PathBuf, fs::File)> {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let mut last = io::Error::other("no temporary name");
    for _ in 0..16 {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| d.subsec_nanos());
        let mut name = p.as_os_str().to_owned();
        name.push(format!(
            ".tmp.{}.{nanos}.{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        let tmp = PathBuf::from(name);
        match fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            // HATOS: only hatos-mount (root) reads the marker.
            .mode(0o600)
            .custom_flags(libc::O_NOFOLLOW)
            .open(&tmp)
        {
            Ok(f) => return Ok((tmp, f)),
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => last = e,
            Err(e) => return Err(e),
        }
    }
    Err(last)
}

fn not_regular(p: &Path, e: &io::Error) -> io::Error {
    io::Error::new(
        e.kind(),
        format!("{} is not a readable regular file: {e}", p.display()),
    )
}

/// The version recorded in a version file: its last token, when numeric.
fn recorded_version(text: &str) -> Option<u32> {
    text.split_whitespace().last()?.parse().ok()
}

/// Create every missing directory of `layout` below `root` with its mode,
/// never touching existing ones, and record the layout version in
/// `root/.hatos-layout` only when it grows.
///
/// # Errors
/// A path that exists but is not a directory, or any filesystem failure.
pub fn ensure_layout(
    root: &Path,
    layout: &DataLayout,
    fs: &mut impl LayoutFs,
) -> io::Result<LayoutReport> {
    let mut created = Vec::new();
    for dir in &layout.dirs {
        let full = root.join(dir.path.strip_prefix("/").unwrap_or(&dir.path));
        match fs.is_dir(&full)? {
            Some(true) => {}
            Some(false) => {
                return Err(io::Error::other(format!(
                    "{} exists and is not a directory",
                    full.display()
                )));
            }
            None => {
                fs.mkdir(&full, dir.mode)?;
                created.push(dir.path.clone());
            }
        }
    }
    let file = root.join(VERSION_FILE);
    let recorded = fs.read(&file)?.as_deref().and_then(recorded_version);
    let version = recorded.map_or(layout.version, |r| r.max(layout.version));
    if recorded.is_none_or(|r| r < layout.version) {
        fs.write(&file, &format!("version {}\n", layout.version))?;
    }
    Ok(LayoutReport { created, version })
}
