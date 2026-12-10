//! `sd-fsck`: repair the data partition on a staged clone and publish it atomically.
//!
//! The original inode is never written. The whole image is cloned to
//! `{image}.fsck-<pid>`, p4's range is copied to a plain file and checked with
//! `e2fsck`, the result is written back into the clone, the clone is verified,
//! and one `rename(2)` makes it the image. The original stays reachable as
//! `{image}.pre-fsck` for `--rollback`. A crash at any step leaves the original
//! image at its path unchanged; the next `fsck` run cleans its PID-named
//! staging files (`{image}.fsck-<pid>` and `{image}.fsck-<pid>.p4`) and
//! reclaims stale canonical `.hatos-extract-<scope-hash>-<pid>-XXXXXX`
//! directories scoped to that image's `fsck` operation. There is no state file
//! and no resume.

use std::{
    ffi::{CStr, CString, OsStr},
    fmt::Write as _,
    fs::{self, File, OpenOptions},
    io,
    os::unix::{
        ffi::OsStrExt,
        fs::{MetadataExt, OpenOptionsExt, PermissionsExt},
    },
    path::{Path, PathBuf},
    process::Command,
};

use rustix::fs::{
    AtFlags, CWD, Dir, FileType, Mode, OFlags, RenameFlags, Stat, openat, renameat_with, statat,
    unlinkat,
};
use sha2::{Digest, Sha256};

use crate::{
    invalid,
    lock::{ImageLock, lock_image, lock_open_file, lock_open_file_readonly_retire, try_lock},
    mbr::{PartKind, Partition, decode_mbr, read_ab2_volumes},
    probe::{VolumeState, probe_data},
    sparse::{ZeroMode, clone_file, copy_range, ranges_equal},
};

/// The only checker command line that repairs: `-p` (preen) does not fall back
/// to a backup superblock when the primary's checksum fails, `-y` does and
/// replays the journal.
///
/// HATOS: `-j /dev/null` confines the checker to the staged p4 file. A p4
/// that names an external journal would otherwise make `e2fsck` look the
/// journal up on the host (by UUID through blkid, then by `s_journal_dev`)
/// and open that device read-write. With `/dev/null` such a p4 fails the check
/// (exit 12, nothing is published). The option is used only for an external
/// journal, so an internal journal and backup-superblock recovery are unchanged.
pub const REPAIR_ARGS: [&str; 4] = ["-f", "-y", "-j", "/dev/null"];
/// The only checker command line that never writes (`-j /dev/null` as in
/// [`REPAIR_ARGS`]).
pub const CHECK_ARGS: [&str; 4] = ["-f", "-n", "-j", "/dev/null"];

/// What `fsck` was asked to do.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RepairMode {
    /// Repair on a clone and publish.
    Repair,
    /// Check a clone and publish nothing.
    Check,
    /// Restore `{image}.pre-fsck`.
    Rollback,
}

/// Which command line the checker is run with.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CheckerMode {
    /// [`REPAIR_ARGS`].
    Repair,
    /// [`CHECK_ARGS`].
    Check,
}

/// What `fsck` did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RepairOutcome {
    /// A repaired clone was published; the original is `{image}.pre-fsck`.
    Repaired {
        /// The checker's exit status.
        checker_exit: i32,
    },
    /// A check ran; nothing was published.
    Checked {
        /// The checker's exit status.
        checker_exit: i32,
        /// Set when an interrupted publication is pending.
        notice: Option<String>,
    },
    /// The kept original was restored.
    RolledBack,
}

/// The filesystem operations of the publication, injectable so tests can
/// record their order and fail any of them.
pub trait PublishFs {
    /// Flush a file's data and metadata to disk.
    ///
    /// # Errors
    /// An I/O error.
    fn fsync_file(&mut self, file: &File) -> io::Result<()>;
    /// Hard-link `from` as `to`.
    ///
    /// # Errors
    /// An I/O error.
    fn link(&mut self, from: &Path, to: &Path) -> io::Result<()>;
    /// Atomically rename `from` over `to`.
    ///
    /// # Errors
    /// An I/O error.
    fn rename(&mut self, from: &Path, to: &Path) -> io::Result<()>;
    /// Atomically rename `from` to `to` without replacing an existing `to`.
    ///
    /// # Errors
    /// [`io::ErrorKind::AlreadyExists`] if `to` already exists, or another I/O error.
    fn rename_noreplace(&mut self, from: &Path, to: &Path) -> io::Result<()> {
        rename_noreplace_real(from, to)
    }
    /// Remove a file.
    ///
    /// # Errors
    /// An I/O error.
    fn unlink(&mut self, path: &Path) -> io::Result<()>;
    /// Flush a directory.
    ///
    /// # Errors
    /// An I/O error.
    fn fsync_dir(&mut self, dir: &Path) -> io::Result<()>;
    /// Called after each of steps 1 to 5 completes; a test returns an error
    /// (or [`SimulatedCrash`]) here to stop the run at that point. Step 7 is
    /// called after the staging files are removed, while the image is still
    /// locked; its result is ignored.
    ///
    /// # Errors
    /// Whatever the implementation injects.
    fn step_done(&mut self, _step: u8) -> io::Result<()> {
        Ok(())
    }
}

fn rename_noreplace_real(from: &Path, to: &Path) -> io::Result<()> {
    renameat_with(CWD, from, CWD, to, RenameFlags::NOREPLACE).map_err(io::Error::from)
}

/// The real filesystem.
#[derive(Debug, Default)]
pub struct RealFs;

impl PublishFs for RealFs {
    fn fsync_file(&mut self, file: &File) -> io::Result<()> {
        file.sync_all()
    }

    fn link(&mut self, from: &Path, to: &Path) -> io::Result<()> {
        fs::hard_link(from, to)
    }

    fn rename(&mut self, from: &Path, to: &Path) -> io::Result<()> {
        fs::rename(from, to)
    }

    fn unlink(&mut self, path: &Path) -> io::Result<()> {
        fs::remove_file(path)
    }

    fn fsync_dir(&mut self, dir: &Path) -> io::Result<()> {
        File::open(dir)?.sync_all()
    }
}

/// An injected error that stands for a process crash: the run stops without
/// cleaning its staging files, as a killed process would.
#[derive(Debug)]
pub struct SimulatedCrash;

impl std::fmt::Display for SimulatedCrash {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("simulated crash")
    }
}

impl std::error::Error for SimulatedCrash {}

pub(crate) fn is_crash(err: &io::Error) -> bool {
    err.get_ref()
        .and_then(|inner| inner.downcast_ref::<SimulatedCrash>())
        .is_some()
}

/// HATOS: a directory sync that fails after a rename has already changed what
/// is in place; say what, and that it may not be durable yet.
fn after_publish(e: io::Error, done: &str, next: &str) -> io::Error {
    if is_crash(&e) {
        return e;
    }
    io::Error::new(
        e.kind(),
        format!("{done}, but syncing the directory failed ({e}), so durability is uncertain{next}"),
    )
}

/// The argument list for a checker mode.
#[must_use]
pub fn checker_args(mode: CheckerMode) -> [&'static str; 4] {
    match mode {
        CheckerMode::Repair => REPAIR_ARGS,
        CheckerMode::Check => CHECK_ARGS,
    }
}

/// Run the real `e2fsck` on a plain partition file; returns its exit status.
///
/// # Errors
/// `e2fsck` is missing or killed by a signal.
pub fn real_e2fsck(path: &Path, mode: CheckerMode) -> io::Result<i32> {
    let status = Command::new("e2fsck")
        .args(checker_args(mode))
        .arg(path)
        .stdout(std::process::Stdio::null())
        .status()
        .map_err(|e| {
            if e.kind() == io::ErrorKind::NotFound {
                invalid("e2fsck not found; HATOS needs e2fsprogs 1.47.x (install the e2fsprogs package)")
            } else {
                e
            }
        })?;
    status
        .code()
        .ok_or_else(|| io::Error::other("e2fsck was killed by a signal"))
}

#[expect(unsafe_code, reason = "kill(2) with signal 0 has no safe std wrapper")]
pub(crate) fn pid_alive(pid: u32) -> bool {
    let Ok(pid) = libc::pid_t::try_from(pid) else {
        return true;
    };
    // SAFETY: signal 0 only checks that the process exists; nothing is sent or read.
    let r = unsafe { libc::kill(pid, 0) };
    r == 0 || io::Error::last_os_error().raw_os_error() != Some(libc::ESRCH)
}

/// `path` with `suffix` appended to its file name.
#[must_use]
pub fn with_suffix_pub(path: &Path, suffix: &str) -> PathBuf {
    with_suffix(path, suffix)
}

fn with_suffix(path: &Path, suffix: &str) -> PathBuf {
    let mut name = path.as_os_str().to_owned();
    name.push(suffix);
    PathBuf::from(name)
}

fn parent_of(path: &Path) -> &Path {
    path.parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."))
}

/// Parse the canonical decimal spelling of a positive Linux `pid_t` (`1..=i32::MAX`, no leading zeros).
pub(crate) fn parse_canonical_pid(digits: &str) -> Option<u32> {
    digits
        .parse::<u32>()
        .ok()
        .filter(|p| p.to_string() == digits && *p > 0 && i32::try_from(*p).is_ok())
}

/// `{image}.<prefix><pid>[rest]` files in the image's directory: (path, pid, rest).
///
/// Names are matched as bytes: two distinct Unix names never share a prefix
/// through lossy conversion. A `rest` that is not UTF-8 is not ours.
fn staged(image: &Path, prefix: &str) -> io::Result<Vec<(PathBuf, u32, String)>> {
    let Some(name) = image.file_name() else {
        return Ok(Vec::new());
    };
    let mut full = name.as_bytes().to_vec();
    full.extend_from_slice(prefix.as_bytes());
    let mut found = Vec::new();
    for item in fs::read_dir(parent_of(image))? {
        let item = item?;
        let file_name = item.file_name();
        let Some(rest) = file_name.as_bytes().strip_prefix(full.as_slice()) else {
            continue;
        };
        let Ok(rest) = std::str::from_utf8(rest) else {
            continue;
        };
        let digits: String = rest.chars().take_while(char::is_ascii_digit).collect();
        // HATOS: only the spelling `format!("{pid}")` produces (no leading
        // zeros) of a pid Linux can give (positive, fits a signed pid_t), so
        // a name this tool never generates is never matched.
        let Some(pid) = parse_canonical_pid(&digits) else {
            continue;
        };
        found.push((item.path(), pid, rest[digits.len()..].to_owned()));
    }
    found.sort();
    Ok(found)
}

/// Remove `{image}.fsck-<pid>` clones, their `{image}.fsck-<pid>.p4`
/// copies, and stale `.hatos-extract-<scope-hash>-<pid>-XXXXXX` staging
/// directories left by processes that are gone; no other name is touched.
///
/// Each file is locked first and stays locked until it is unlinked, so a file
/// that another process still holds is never removed from under it.
fn remove_stale_staging(image: &Path) -> io::Result<()> {
    for (path, pid, rest) in staged(image, ".fsck-")? {
        // HATOS: exactly the names this tool creates.
        if !(rest.is_empty() || rest == ".p4") {
            continue;
        }
        if pid == std::process::id() || pid_alive(pid) {
            continue;
        }
        let Ok(guard) = lock_image(&path) else {
            continue; // another process still holds it, or it is not lockable
        };
        let _ = fs::remove_file(&path);
        drop(guard);
    }
    if let Some(scope_tag) = fsck_extract_scope(image) {
        let image_id = fs::metadata(image).ok().map(|m| (m.dev(), m.ino()));
        reclaim_stale_extract_stages(parent_of(image), &scope_tag, image_id)?;
    }
    Ok(())
}

/// Remove this process's own leftovers (`{image}.fsck-<mypid>` and its `.p4`).
/// A live process owns its pid, so a leftover is normally abandoned (a reused
/// pid, or an earlier call in this process that crashed) — but each one is
/// locked first and stays locked until it is unlinked, so a file another open
/// file description still holds is never removed from under it. A held leftover
/// is an error, and this run then owns no staging name (see [`Staging::owned`]).
fn remove_own_staging(image: &Path, staging: &mut Staging) -> io::Result<()> {
    let image_id = fs::metadata(image).map(|m| (m.dev(), m.ino()))?;
    for path in [&staging.clone, &staging.p4] {
        let Ok(meta) = fs::symlink_metadata(path) else {
            continue;
        };
        // A symlink, a non-file, or another name of the image itself (which this
        // run has locked) is not anyone's staging file: removing the name never
        // touches the inode behind it.
        let alias =
            !meta.is_file() || fs::metadata(path).is_ok_and(|m| (m.dev(), m.ino()) == image_id);
        if alias {
            fs::remove_file(path)?;
            continue;
        }
        let guard = lock_image(path).map_err(|e| {
            io::Error::new(
                e.kind(),
                format!(
                    "staging file {} is held by another process: {e}",
                    path.display()
                ),
            )
        })?;
        fs::remove_file(path)?;
        drop(guard);
    }
    staging.owned = true;
    Ok(())
}

/// Pending rollback links: `{image}.pre-fsck.new-<pid>`.
///
/// The caller holds the image lock. A publisher keeps the lock of the original
/// inode until its image rename and the lock of the new inode (the clone) after
/// it, so no other process can hold the image lock while a publication is in
/// progress: every link found is abandoned, whatever its pid names (a pid may
/// have been reused, or be this process's own earlier call).
pub(crate) fn pending_links(image: &Path) -> io::Result<Vec<PathBuf>> {
    Ok(staged(image, ".pre-fsck.new-")?
        .into_iter()
        .filter(|(_, _, rest)| rest.is_empty())
        .map(|(path, ..)| path)
        .collect())
}

/// Finish an interrupted publication: a staged rollback link whose inode
/// differs from the image's is the image from before that repair and replaces
/// `.pre-fsck`; one that is the image's own inode (the crash came before the
/// image rename) is removed.
fn finish_interrupted(image: &Path, pre_fsck: &Path, fs: &mut impl PublishFs) -> io::Result<()> {
    let links = pending_links(image)?;
    if links.is_empty() {
        return Ok(());
    }
    let current = fs::metadata(image)?;
    // HATOS: a failed sync after the image rename may leave that rename not
    // yet durable; make it durable before a link replaces the old rollback.
    fs.fsync_dir(parent_of(image))?;
    for link in links {
        let held = fs::metadata(&link)?;
        if (held.dev(), held.ino()) == (current.dev(), current.ino()) {
            fs.unlink(&link)?;
        } else {
            fs.rename(&link, pre_fsck)?;
        }
    }
    fs.fsync_dir(parent_of(image))
}

fn bad_table() -> io::Error {
    invalid("the image has no HATOS partition table; nothing to repair")
}

pub(crate) fn data_partition(file: &File) -> io::Result<Partition> {
    let mut sector = [0_u8; 512];
    std::os::unix::fs::FileExt::read_exact_at(file, &mut sector, 0)?;
    let parts = decode_mbr(&sector).ok_or_else(bad_table)?;
    if parts[3].kind == PartKind::ExtendedLba {
        return Ok(read_ab2_volumes(&mut &*file, &parts)?[2]);
    }
    Ok(parts[3])
}

fn check_extract_bounds(image: &File, p: &Partition) -> io::Result<fs::Metadata> {
    // Bounds first: a short source must not cost the destination anything.
    let source = image.metadata()?;
    if p.end() > source.len() {
        return Err(invalid(
            "the image is shorter than its partition table says",
        ));
    }
    Ok(source)
}

/// Copy a filesystem or swap partition of `image` to the plain file `out`
/// (sparse, bounded to the partition). An existing regular file is
/// overwritten, but never the image itself (the same inode, through any name
/// or hard link) and never anything that is not a regular file.
///
/// # Errors
/// An unknown partition, a missing table, a source shorter than the partition,
/// an output that aliases the source, or an I/O error. Nothing is created or
/// truncated before these checks pass.
pub fn extract_partition(image: &File, part: usize, out: &Path) -> io::Result<()> {
    let mut sector = [0_u8; 512];
    std::os::unix::fs::FileExt::read_exact_at(image, &mut sector, 0)?;
    let parts = decode_mbr(&sector).ok_or_else(bad_table)?;
    let p = if parts[3].kind == PartKind::ExtendedLba {
        let logical = read_ab2_volumes(&mut &*image, &parts)?;
        match part {
            1..=3 => parts[part - 1],
            5..=7 => logical[part - 5],
            _ => return Err(invalid("ab2 volumes are p1 through p3 and p5 through p7")),
        }
    } else {
        *parts
            .get(part.wrapping_sub(1))
            .ok_or_else(|| invalid("partition must be 1 to 4"))?
    };
    let source = check_extract_bounds(image, &p)?;
    // No `truncate`: the alias check in `fill_extract` comes before any byte is destroyed.
    let target = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .mode(0o600)
        .open(out)?;
    fill_extract(image, &p, out, &target, &source)
}

const EXTRACT_STAGE_DIR_PREFIX: &str = ".hatos-extract-";
const EXTRACT_STAGE_FILE_PREFIX: &str = "extract-";
const EXTRACT_RAND_LEN: usize = 6;
const EXTRACT_SCOPE_TAG_BYTES: usize = 8;
const EXTRACT_SCOPE_TAG_LEN: usize = EXTRACT_SCOPE_TAG_BYTES * 2;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ExtractScopeKind {
    Output,
    Fsck,
    Corrupt,
}

/// Compute a fixed-width, domain-separated scope tag (16 lowercase hex chars)
/// from the operation kind and raw basename bytes so long or non-UTF-8 output
/// names stay well below `NAME_MAX` and operation-kind domains are hashed
/// separately.
pub(crate) fn extract_scope_tag(kind: ExtractScopeKind, name: &OsStr) -> Option<String> {
    if name.is_empty() {
        return None;
    }
    let domain: &[u8] = match kind {
        ExtractScopeKind::Output => b"hatos-extract:output\0",
        ExtractScopeKind::Fsck => b"hatos-extract:fsck\0",
        ExtractScopeKind::Corrupt => b"hatos-extract:corrupt\0",
    };
    let mut hasher = Sha256::new();
    hasher.update(domain);
    hasher.update(name.as_bytes());
    let digest = hasher.finalize();
    let mut tag = String::with_capacity(EXTRACT_SCOPE_TAG_LEN);
    for b in &digest[..EXTRACT_SCOPE_TAG_BYTES] {
        let _ = write!(tag, "{b:02x}");
    }
    Some(tag)
}

/// Parse a canonical extraction stage directory name:
/// `.hatos-extract-<16-hex-scope-tag>-<canonical_pid>-<6 alnum>`.
pub(crate) fn parse_extract_stage_name(scope_tag: &str, candidate: &OsStr) -> Option<u32> {
    if scope_tag.len() != EXTRACT_SCOPE_TAG_LEN
        || !scope_tag
            .bytes()
            .all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
    {
        return None;
    }
    let rest = std::str::from_utf8(candidate.as_bytes())
        .ok()?
        .strip_prefix(EXTRACT_STAGE_DIR_PREFIX)?
        .strip_prefix(scope_tag)?
        .strip_prefix('-')?;
    let (pid_str, rand_str) = rest.split_once('-')?;
    let pid = parse_canonical_pid(pid_str)?;
    (rand_str.len() == EXTRACT_RAND_LEN && rand_str.bytes().all(|b| b.is_ascii_alphanumeric()))
        .then_some(pid)
}

/// Match a canonical extraction stage file name: `extract-<6 alnum>`.
pub(crate) fn parse_extract_stage_file_name(candidate: &OsStr) -> bool {
    let Some(rand_bytes) = candidate
        .as_bytes()
        .strip_prefix(EXTRACT_STAGE_FILE_PREFIX.as_bytes())
    else {
        return false;
    };
    rand_bytes.len() == EXTRACT_RAND_LEN && rand_bytes.iter().all(u8::is_ascii_alphanumeric)
}

fn extract_stage_prefix(scope_tag: &str, pid: u32) -> String {
    format!("{EXTRACT_STAGE_DIR_PREFIX}{scope_tag}-{pid}-")
}

fn fsck_extract_scope(image: &Path) -> Option<String> {
    extract_scope_tag(ExtractScopeKind::Fsck, image.file_name()?)
}

/// Non-owner permission bits (`0o077`): owner-only staging (`0700` dir / `0600` file,
/// independent of process umask) must have no group or other bits set.
const NON_OWNER_PERMS: Mode = Mode::RWXG.union(Mode::RWXO);

fn is_owner_only_mode(raw_mode: u32) -> bool {
    !Mode::from_raw_mode(raw_mode).intersects(NON_OWNER_PERMS)
}

fn is_private_owned_dir(meta: &fs::Metadata, owner_uid: u32, dev: u64) -> bool {
    meta.is_dir() && meta.uid() == owner_uid && is_owner_only_mode(meta.mode()) && meta.dev() == dev
}

fn is_private_owned_stage_file(
    meta: &fs::Metadata,
    owner_uid: u32,
    dev: u64,
    protected_id: Option<(u64, u64)>,
) -> bool {
    meta.file_type().is_file()
        && meta.uid() == owner_uid
        && is_owner_only_mode(meta.mode())
        && meta.nlink() == 1
        && meta.dev() == dev
        && protected_id != Some((meta.dev(), meta.ino()))
}

fn stat_is_private_file(
    st: &Stat,
    owner_uid: u32,
    dev: u64,
    protected_id: Option<(u64, u64)>,
) -> bool {
    FileType::from_raw_mode(st.st_mode) == FileType::RegularFile
        && st.st_uid == owner_uid
        && is_owner_only_mode(st.st_mode)
        && st.st_nlink == 1
        && st.st_dev == dev
        && protected_id != Some((st.st_dev, st.st_ino))
}

struct StageReclaimCtx<'a, F> {
    parent_dev: u64,
    owner_uid: u32,
    protected_id: Option<(u64, u64)>,
    is_pid_alive: &'a F,
}

struct VerifiedStageDir<'a> {
    path: &'a Path,
    file: &'a File,
    id: (u64, u64),
    pid: u32,
}

enum StageDirContent {
    Empty,
    One(CString),
    Unexpected,
}

fn read_single_stage_entry(dir_file: &File) -> StageDirContent {
    let Ok(mut dir) = Dir::read_from(dir_file) else {
        return StageDirContent::Unexpected;
    };
    let mut single: Option<CString> = None;
    for entry in &mut dir {
        let Ok(entry) = entry else {
            return StageDirContent::Unexpected;
        };
        let name = entry.file_name();
        if name.to_bytes() == b"." || name.to_bytes() == b".." {
            continue;
        }
        if single.is_some() {
            return StageDirContent::Unexpected;
        }
        single = Some(name.to_owned());
    }
    match single {
        Some(name) => StageDirContent::One(name),
        None => StageDirContent::Empty,
    }
}

fn dir_matches_id(dir_path: &Path, dir_id: (u64, u64), owner_uid: u32, parent_dev: u64) -> bool {
    fs::symlink_metadata(dir_path).is_ok_and(|meta| {
        is_private_owned_dir(&meta, owner_uid, parent_dev) && (meta.dev(), meta.ino()) == dir_id
    })
}

fn try_reclaim_extract_stage<F: Fn(u32) -> bool>(
    dir_path: &Path,
    pid: u32,
    ctx: &StageReclaimCtx<'_, F>,
) {
    let Ok(lmeta) = fs::symlink_metadata(dir_path) else {
        return;
    };
    if !is_private_owned_dir(&lmeta, ctx.owner_uid, ctx.parent_dev) {
        return;
    }
    let Ok(dir_file) = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(dir_path)
    else {
        return;
    };
    let Ok(dmeta) = dir_file.metadata() else {
        return;
    };
    let dir_id = (dmeta.dev(), dmeta.ino());
    if !is_private_owned_dir(&dmeta, ctx.owner_uid, ctx.parent_dev)
        || dir_id != (lmeta.dev(), lmeta.ino())
    {
        return;
    }
    let child_cstr = match read_single_stage_entry(&dir_file) {
        StageDirContent::Unexpected => return,
        StageDirContent::Empty => {
            // Revalidate directory pathname against its verified inode before rmdir (never follows final symlinks).
            if dir_matches_id(dir_path, dir_id, ctx.owner_uid, ctx.parent_dev)
                && !(ctx.is_pid_alive)(pid)
            {
                let _ = fs::remove_dir(dir_path);
            }
            return;
        }
        StageDirContent::One(name) => name,
    };
    if !parse_extract_stage_file_name(OsStr::from_bytes(child_cstr.to_bytes())) {
        return;
    }
    let stage_dir = VerifiedStageDir {
        path: dir_path,
        file: &dir_file,
        id: dir_id,
        pid,
    };
    try_reclaim_extract_stage_file(&stage_dir, &child_cstr, ctx);
}

fn try_reclaim_extract_stage_file<F: Fn(u32) -> bool>(
    stage_dir: &VerifiedStageDir<'_>,
    child_name: &CStr,
    ctx: &StageReclaimCtx<'_, F>,
) {
    let Ok(st_before) = statat(stage_dir.file, child_name, AtFlags::SYMLINK_NOFOLLOW) else {
        return;
    };
    if !stat_is_private_file(&st_before, ctx.owner_uid, ctx.parent_dev, ctx.protected_id) {
        return;
    }
    let child_id = (st_before.st_dev, st_before.st_ino);
    let flags = OFlags::RDWR | OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::CLOEXEC;
    let Ok(file) = openat(stage_dir.file, child_name, flags, Mode::empty()).map(File::from) else {
        return;
    };
    let Ok(fmeta) = file.metadata() else {
        return;
    };
    if !is_private_owned_stage_file(&fmeta, ctx.owner_uid, ctx.parent_dev, ctx.protected_id)
        || (fmeta.dev(), fmeta.ino()) != child_id
    {
        return;
    }
    if !matches!(try_lock(&file), Ok(true)) {
        return;
    }
    let (Ok(st_after), Ok(fmeta_after)) = (
        statat(stage_dir.file, child_name, AtFlags::SYMLINK_NOFOLLOW),
        file.metadata(),
    ) else {
        return;
    };
    if !dir_matches_id(stage_dir.path, stage_dir.id, ctx.owner_uid, ctx.parent_dev)
        || !stat_is_private_file(&st_after, ctx.owner_uid, ctx.parent_dev, ctx.protected_id)
        || (st_after.st_dev, st_after.st_ino) != child_id
        || !is_private_owned_stage_file(
            &fmeta_after,
            ctx.owner_uid,
            ctx.parent_dev,
            ctx.protected_id,
        )
        || (fmeta_after.dev(), fmeta_after.ino()) != child_id
        || (ctx.is_pid_alive)(stage_dir.pid)
    {
        return;
    }
    if unlinkat(stage_dir.file, child_name, AtFlags::empty()).is_ok() {
        drop(file);
        // Revalidate directory pathname against its verified inode before rmdir (never follows final symlinks).
        if dir_matches_id(stage_dir.path, stage_dir.id, ctx.owner_uid, ctx.parent_dev)
            && !(ctx.is_pid_alive)(stage_dir.pid)
        {
            let _ = fs::remove_dir(stage_dir.path);
        }
    }
}

fn reclaim_stale_extract_stages(
    parent: &Path,
    scope_tag: &str,
    protected_id: Option<(u64, u64)>,
) -> io::Result<()> {
    reclaim_stale_extract_stages_with(
        parent,
        scope_tag,
        protected_id,
        crate::install::current_euid(),
        pid_alive,
    )
}

/// Reclaim abandoned `.hatos-extract-<scope-hash>-<pid>-XXXXXX` staging
/// directories in `parent` whose owning process is dead, owned by `owner_uid`,
/// private (`0700` / no group or other permissions), on the same device as
/// `parent`, and holding at most one canonical private unlocked `extract-XXXXXX`
/// regular file.
pub(crate) fn reclaim_stale_extract_stages_with(
    parent: &Path,
    scope_tag: &str,
    protected_id: Option<(u64, u64)>,
    owner_uid: u32,
    is_pid_alive: impl Fn(u32) -> bool,
) -> io::Result<()> {
    if scope_tag.is_empty() {
        return Ok(());
    }
    let parent_dev = fs::metadata(parent)?.dev();
    let my_pid = std::process::id();
    let ctx = StageReclaimCtx {
        parent_dev,
        owner_uid,
        protected_id,
        is_pid_alive: &is_pid_alive,
    };
    for item in fs::read_dir(parent)? {
        let item = item?;
        let Some(pid) = parse_extract_stage_name(scope_tag, &item.file_name()) else {
            continue;
        };
        if pid == my_pid || is_pid_alive(pid) {
            continue;
        }
        try_reclaim_extract_stage(&item.path(), pid, &ctx);
    }
    Ok(())
}

/// Copy `p`'s range of `image` to the **new** plain file `out`.
///
/// The copy is staged in a private (`0700`) temporary directory inside `out`'s
/// parent directory (`.hatos-extract-<scope-hash>-<pid>-XXXXXX/extract-XXXXXX`,
/// where `<scope-hash>` is a 16-hex-char domain-separated SHA-256 tag over the
/// operation kind and raw basename bytes) as a mode `0600` file under an
/// exclusive `F_OFD_SETLK` write lock, filled with a sparse bounded copy, and
/// published with namespace-atomic no-clobber semantics (`renameat2` with
/// `RENAME_NOREPLACE` on Linux, or `hard_link` and `unlink` fallback) only
/// after the copy succeeds. `extract_range` does not `fsync` the file or parent
/// directory, so publication is namespace-atomic rather than power-loss
/// durable. On normal error cleanup, only the private staging directory and
/// staged file are removed (`out` is never unlinked).
///
/// Before creating a new staging directory (and only after source bounds and
/// `out` non-existence checks pass), `extract_range` reclaims stale canonical
/// staging directories in `out`'s parent for the same scope whose owning PID is
/// dead and whose staged file is unlocked. Legacy `.hatos-extract-XXXXXX`
/// directories, live or reused PIDs (unless proven dead), foreign-UID entries,
/// symlinks, extra hard links, and directories with unexpected or non-private
/// contents are left untouched.
///
/// # Guarantees and trust boundary
/// - An existing name, symlink, or source alias at `out` is never overwritten
///   or unlinked, whether present before the call or appearing before
///   publication.
/// - Publication is namespace-atomic on return, not power-loss durable (no
///   `fsync` is issued).
/// - Assumes `out`'s parent directory is trusted: a process with write access
///   to that directory (or the same UID) can still manipulate names before or
///   after publication.
/// - Requires a filesystem that supports creating a private staging directory
///   in `out`'s parent and atomic no-clobber publication (`RENAME_NOREPLACE` or
///   hard links).
///
/// # Errors
/// An existing `out` (including a symlink), an image shorter than the
/// partition, or an I/O error.
pub fn extract_range(image: &File, p: &Partition, out: &Path) -> io::Result<()> {
    extract_range_with(image, p, out, || {})
}

pub(crate) fn extract_range_with(
    image: &File,
    p: &Partition,
    out: &Path,
    before_publish: impl FnOnce(),
) -> io::Result<()> {
    let out_name = out
        .file_name()
        .filter(|name| !name.is_empty())
        .ok_or_else(|| invalid("output path has no file name"))?;
    let scope_tag = extract_scope_tag(ExtractScopeKind::Output, out_name)
        .ok_or_else(|| invalid("output path has no file name"))?;
    extract_range_scoped_with(image, p, out, &scope_tag, true, before_publish)
}

pub(crate) fn extract_range_scoped(
    image: &File,
    p: &Partition,
    out: &Path,
    scope_tag: &str,
    reclaim: bool,
) -> io::Result<()> {
    extract_range_scoped_with(image, p, out, scope_tag, reclaim, || {})
}

pub(crate) fn extract_range_scoped_with(
    image: &File,
    p: &Partition,
    out: &Path,
    scope_tag: &str,
    reclaim: bool,
    before_publish: impl FnOnce(),
) -> io::Result<()> {
    let source = check_extract_bounds(image, p)?;
    match fs::symlink_metadata(out) {
        Ok(_) => {
            return Err(io::Error::new(
                io::ErrorKind::AlreadyExists,
                format!("{} already exists", out.display()),
            ));
        }
        Err(e) if e.kind() == io::ErrorKind::NotFound => {}
        Err(e) => return Err(e),
    }
    let parent = parent_of(out);
    if reclaim {
        reclaim_stale_extract_stages(parent, scope_tag, Some((source.dev(), source.ino())))?;
    }
    let stage_dir = tempfile::Builder::new()
        .prefix(&extract_stage_prefix(scope_tag, std::process::id()))
        .rand_bytes(EXTRACT_RAND_LEN)
        .permissions(fs::Permissions::from_mode(0o700))
        .tempdir_in(parent)?;
    let stage = tempfile::Builder::new()
        .prefix(EXTRACT_STAGE_FILE_PREFIX)
        .rand_bytes(EXTRACT_RAND_LEN)
        .tempfile_in(stage_dir.path())?;
    if !try_lock(stage.as_file())? {
        return Err(io::Error::new(
            io::ErrorKind::WouldBlock,
            format!(
                "extraction staging file {} is held by another process",
                stage.path().display()
            ),
        ));
    }
    fill_extract(image, p, stage.path(), stage.as_file(), &source)?;
    before_publish();
    let published = stage.persist_noclobber(out).map_err(|e| e.error)?;
    drop(stage_dir);
    drop(published);
    Ok(())
}

fn fill_extract(
    image: &File,
    p: &Partition,
    out: &Path,
    target: &File,
    source: &fs::Metadata,
) -> io::Result<()> {
    let meta = target.metadata()?;
    if !meta.is_file() {
        return Err(invalid(format!(
            "{} is not a regular file; refusing to write a partition into it",
            out.display()
        )));
    }
    if (meta.dev(), meta.ino()) == (source.dev(), source.ino()) {
        return Err(invalid(format!(
            "{} is the image itself (or a link to it); refusing to overwrite the source",
            out.display()
        )));
    }
    target.set_len(0)?;
    target.set_len(p.len())?;
    copy_range(image, p.offset(), target, 0, p.len(), ZeroMode::Skip)
}

/// [`extract_range_scoped`] over a staging name this run owns: an earlier copy is removed first.
fn extract_fresh(image: &File, p: &Partition, out: &Path, scope_tag: &str) -> io::Result<()> {
    match fs::remove_file(out) {
        Ok(()) => {}
        Err(e) if e.kind() == io::ErrorKind::NotFound => {}
        Err(e) => return Err(e),
    }
    extract_range_scoped(image, p, out, scope_tag, false)
}

/// Staging bookkeeping for cleanup after a failure.
struct Staging {
    clone: PathBuf,
    p4: PathBuf,
    link: PathBuf,
    linked: bool,
    published: bool,
    /// Set once the clone and `.p4` names were verified free (or removed under
    /// their lock): until then they may belong to someone else, so cleanup
    /// removes nothing.
    owned: bool,
}

impl Staging {
    fn cleanup(&self) {
        if !self.owned {
            return;
        }
        let _ = fs::remove_file(&self.p4);
        if !self.published {
            let _ = fs::remove_file(&self.clone);
            if self.linked {
                let _ = fs::remove_file(&self.link);
            }
        }
    }
}

/// Repair, check or roll back `image`; see the module docs.
///
/// `run_e2fsck` runs the checker on a plain partition file and returns its
/// exit status; `fs` performs the publication operations.
///
/// # Errors
/// A held lock, a checker failure (exit 4 or more), a failed verification, or
/// an I/O error. Nothing is published unless the result is `Ok`.
pub fn fsck(
    image: &Path,
    mode: RepairMode,
    mut run_e2fsck: impl FnMut(&Path, CheckerMode) -> io::Result<i32>,
    fs: &mut impl PublishFs,
) -> io::Result<RepairOutcome> {
    // HATOS: link(2) would link a symlink itself and rename(2) would replace
    // it, so the rollback could name the wrong file; take the real path.
    if fs::symlink_metadata(image).is_ok_and(|m| m.file_type().is_symlink()) {
        return Err(invalid(format!(
            "{} is a symbolic link; run sd-fsck on the image file itself",
            image.display()
        )));
    }
    let pid = std::process::id();
    let lock = lock_image(image)?;
    let mut staging = Staging {
        clone: with_suffix(image, &format!(".fsck-{pid}")),
        p4: with_suffix(image, &format!(".fsck-{pid}.p4")),
        link: with_suffix(image, &format!(".pre-fsck.new-{pid}")),
        linked: false,
        published: false,
        owned: false,
    };
    // HATOS: the lock of the inode the image path names at the end (the
    // published clone or the restored rollback); it is held until the staging
    // names are removed, so another call cannot reuse them before then.
    let mut held = None;
    let result = fsck_locked(
        image,
        mode,
        &lock,
        &mut staging,
        &mut held,
        &mut run_e2fsck,
        fs,
    );
    if !result.as_ref().is_err_and(is_crash) {
        staging.cleanup();
        let _ = fs.step_done(7);
    }
    drop(held);
    drop(lock);
    result
}

fn fsck_locked(
    image: &Path,
    mode: RepairMode,
    lock: &ImageLock,
    staging: &mut Staging,
    held: &mut Option<ImageLock>,
    run_e2fsck: &mut impl FnMut(&Path, CheckerMode) -> io::Result<i32>,
    fs: &mut impl PublishFs,
) -> io::Result<RepairOutcome> {
    let pre_fsck = &with_suffix(image, ".pre-fsck");
    // Step 1: stale staging files, then (not for --check) an interrupted publication.
    remove_stale_staging(image)?;
    remove_own_staging(image, staging)?;
    let mut notice = None;
    if mode == RepairMode::Check {
        if !pending_links(image)?.is_empty() {
            notice = Some("interrupted sd-fsck publication pending; run just sd-fsck or just sd-fsck-rollback".to_owned());
        }
    } else {
        finish_interrupted(image, pre_fsck, fs)?;
    }
    if mode == RepairMode::Rollback {
        return rollback(image, pre_fsck, lock, held, fs);
    }
    fs.step_done(1)?;

    // Step 2: clone the image and lock the clone. HATOS: the clone is private
    // while it is staged; the image's mode is set on it before publication
    // (an explicit chmod, so the umask cannot narrow it).
    let original = lock.file();
    let source_mode = original.metadata()?.permissions().mode() & 0o777;
    let clone_file_handle = OpenOptions::new()
        .read(true)
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&staging.clone)?;
    clone_file(original, &clone_file_handle)?;
    let clone = held.insert(lock_image(&staging.clone)?).file();
    fs.step_done(2)?;

    // Step 3: p4 as a plain file, checked or repaired there, so no offset or
    // geometry can reach outside p4.
    let extract_scope =
        fsck_extract_scope(image).ok_or_else(|| invalid("image path has no file name"))?;
    let p4 = data_partition(clone)?;
    extract_fresh(clone, &p4, &staging.p4, &extract_scope)?;
    let checker_mode = if mode == RepairMode::Check {
        CheckerMode::Check
    } else {
        CheckerMode::Repair
    };
    let exit = run_e2fsck(&staging.p4, checker_mode)?;
    if mode == RepairMode::Check {
        return Ok(RepairOutcome::Checked {
            checker_exit: exit,
            notice,
        });
    }
    if exit >= 4 {
        return Err(io::Error::other(format!(
            "e2fsck exited {exit}; nothing was published and the image is unchanged; run `just sd-fsck --check` to inspect it"
        )));
    }
    fs.step_done(3)?;

    // Step 4: write every block of the repaired copy back into the clone.
    let repaired = File::open(&staging.p4)?;
    copy_range(&repaired, 0, clone, p4.offset(), p4.len(), ZeroMode::Punch)?;
    fs.step_done(4)?;

    // Step 5: verify the clone.
    extract_fresh(clone, &p4, &staging.p4, &extract_scope)?;
    let verify = run_e2fsck(&staging.p4, CheckerMode::Check)?;
    if verify != 0 {
        return Err(io::Error::other(format!(
            "the repaired copy still fails e2fsck -fn (exit {verify}); nothing was published"
        )));
    }
    if !ranges_equal(clone, original, 0, p4.offset())? {
        return Err(io::Error::other(
            "the repaired clone differs from the image outside partition 4; nothing was published",
        ));
    }
    let id = probe_data(clone, &p4)?;
    if id.state != VolumeState::Clean {
        return Err(io::Error::other(
            "the repaired volume is not marked clean; nothing was published",
        ));
    }
    fs.step_done(5)?;

    clone.set_permissions(fs::Permissions::from_mode(source_mode))?;
    publish(image, pre_fsck, clone, staging, fs)?;
    // Step 7: the caller removes the `.p4` copy, then drops the locks.
    Ok(RepairOutcome::Repaired { checker_exit: exit })
}

/// Step 6 of [`fsck_locked`]: publish the verified clone.
fn publish(
    image: &Path,
    pre_fsck: &Path,
    clone: &File,
    staging: &mut Staging,
    fs: &mut impl PublishFs,
) -> io::Result<()> {
    // Step 6: publish. An existing `.pre-fsck` is never removed or replaced
    // before the new image is in place, and each commit point is made durable
    // before the next step: the staged rollback link (so a power loss after the
    // image rename still finds the original), then the image rename, then the
    // rollback rename.
    fs.fsync_file(clone)?;
    fs.link(image, &staging.link)?;
    staging.linked = true;
    fs.fsync_dir(parent_of(image))?;
    if let Err(e) = fs.rename(&staging.clone, image) {
        // A real crash cannot clean up; the next run drops the link that names the image's own inode.
        if !is_crash(&e) {
            let _ = fs.unlink(&staging.link);
            staging.linked = false;
        }
        return Err(e);
    }
    staging.published = true;
    // HATOS: after the rename an error must say what is already in place.
    fs.fsync_dir(parent_of(image)).map_err(|e| {
        after_publish(
            e,
            &format!(
                "the repaired image is published at {} and the original is at {} (rollback pending)",
                image.display(),
                staging.link.display()
            ),
            "; the next just sd-fsck or just sd-fsck-rollback finishes it",
        )
    })?;
    fs.rename(&staging.link, pre_fsck).map_err(|e| {
        if is_crash(&e) {
            return e;
        }
        io::Error::new(
            e.kind(),
            format!("the repaired image is published but its rollback is not in place ({e}); the next just sd-fsck or just sd-fsck-rollback finishes it"),
        )
    })?;
    staging.linked = false;
    fs.fsync_dir(parent_of(image)).map_err(|e| {
        after_publish(
            e,
            &format!(
                "the repaired image and its rollback are in place ({})",
                pre_fsck.display()
            ),
            "",
        )
    })?;
    Ok(())
}

const RETIRED_NAME_MAX: usize = 255;

pub(crate) fn retired_short_prefix(image_name: &OsStr) -> String {
    let mut hasher = Sha256::new();
    hasher.update(b"hatos-retired-pre-fsck\0");
    hasher.update(image_name.as_bytes());
    let digest = hasher.finalize();
    let mut tag = String::with_capacity(EXTRACT_SCOPE_TAG_LEN);
    for b in &digest[..EXTRACT_SCOPE_TAG_BYTES] {
        let _ = write!(tag, "{b:02x}");
    }
    format!(".hatos-retired-{tag}-")
}

pub(crate) fn retired_backup_candidate(
    canonical_image: &Path,
    pid: u32,
    rand: [u8; 3],
    force_short: bool,
) -> PathBuf {
    let suffix = format!("{pid}-{:02x}{:02x}{:02x}", rand[0], rand[1], rand[2]);
    let Some(image_name) = canonical_image.file_name() else {
        return with_suffix(canonical_image, &format!(".pre-fsck.retired-{suffix}"));
    };
    let mut primary = image_name.as_bytes().to_vec();
    primary.extend_from_slice(b".pre-fsck.retired-");
    primary.extend_from_slice(suffix.as_bytes());
    if !force_short && primary.len() <= RETIRED_NAME_MAX {
        return parent_of(canonical_image).join(OsStr::from_bytes(&primary));
    }
    parent_of(canonical_image).join(format!("{}{suffix}", retired_short_prefix(image_name)))
}

/// Locking mode for [`open_and_lock_pre_fsck`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum PreFsckLockMode {
    /// Exclusive `F_OFD_SETLK` write lock on an `O_RDWR` descriptor (rollback).
    ExclusiveWrite,
    /// Exclusive write lock when writable, falling back on `PermissionDenied`
    /// to `O_RDONLY` with shared `F_OFD_SETLK` read lock + exclusive `flock(2)`.
    Retire,
}

/// Open and lock `pre_fsck` safely (`O_NOFOLLOW`, regular file, not an alias
/// of `image_lock`). Returns `Ok(None)` when `pre_fsck` is absent or its name
/// exceeds `NAME_MAX`.
pub(crate) fn open_and_lock_pre_fsck(
    canonical_image: &Path,
    pre_fsck: &Path,
    image_lock: &ImageLock,
    mode: PreFsckLockMode,
) -> io::Result<Option<ImageLock>> {
    let sidecar_name_too_long = pre_fsck
        .file_name()
        .is_some_and(|n| n.as_bytes().len() > RETIRED_NAME_MAX);
    let non_regular = || {
        invalid(format!(
            "HATOS image {} refused: rollback path {} is not a regular file; move or remove it before proceeding",
            canonical_image.display(),
            pre_fsck.display()
        ))
    };
    let is_absent_err = |e: &io::Error| {
        e.kind() == io::ErrorKind::NotFound
            || (sidecar_name_too_long && e.raw_os_error() == Some(libc::ENAMETOOLONG))
    };
    match fs::symlink_metadata(pre_fsck) {
        Err(e) if is_absent_err(&e) => return Ok(None),
        Err(e) => return Err(e),
        Ok(lmeta) if !lmeta.file_type().is_file() => return Err(non_regular()),
        Ok(_) => {}
    }
    let open_pre = |write: bool| {
        OpenOptions::new()
            .read(true)
            .write(write)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
            .open(pre_fsck)
    };
    let mut readonly_fallback = false;
    let pre_file = match open_pre(true) {
        Ok(f) => f,
        Err(e) if is_absent_err(&e) => return Ok(None),
        Err(e) if e.raw_os_error() == Some(libc::ELOOP) => return Err(non_regular()),
        Err(e) if e.kind() == io::ErrorKind::PermissionDenied => match mode {
            PreFsckLockMode::ExclusiveWrite => {
                return Err(io::Error::new(
                    io::ErrorKind::PermissionDenied,
                    format!(
                        "HATOS image {} refused: rollback {} cannot be opened read-write for its exclusive lock ({e}); make it writable or move it aside first",
                        canonical_image.display(),
                        pre_fsck.display()
                    ),
                ));
            }
            PreFsckLockMode::Retire => {
                readonly_fallback = true;
                match open_pre(false) {
                    Ok(f) => f,
                    Err(re) if is_absent_err(&re) => return Ok(None),
                    Err(re) if re.raw_os_error() == Some(libc::ELOOP) => return Err(non_regular()),
                    Err(re) if re.kind() == io::ErrorKind::PermissionDenied => {
                        return Err(io::Error::new(
                            io::ErrorKind::PermissionDenied,
                            format!(
                                "HATOS image {} refused: rollback {} cannot be opened for reading to retire it ({re}); make it readable or move it aside first",
                                canonical_image.display(),
                                pre_fsck.display()
                            ),
                        ));
                    }
                    Err(re) => return Err(re),
                }
            }
        },
        Err(e) => return Err(e),
    };
    let pre_meta = pre_file.metadata()?;
    if !pre_meta.is_file() {
        return Err(non_regular());
    }
    let held_meta = image_lock.file().metadata()?;
    if (pre_meta.dev(), pre_meta.ino()) == (held_meta.dev(), held_meta.ino()) {
        return Err(invalid(format!(
            "HATOS image {} refused: rollback path {} aliases the image itself",
            canonical_image.display(),
            pre_fsck.display()
        )));
    }
    let pre_lock = if readonly_fallback {
        lock_open_file_readonly_retire(pre_file, pre_fsck)?
    } else {
        lock_open_file(pre_file, pre_fsck)?
    };
    let lmeta_after = fs::symlink_metadata(pre_fsck)?;
    if !lmeta_after.file_type().is_file()
        || (lmeta_after.dev(), lmeta_after.ino()) != (pre_meta.dev(), pre_meta.ino())
    {
        return Err(io::Error::other(format!(
            "HATOS rollback {} changed while locking; retry",
            pre_fsck.display()
        )));
    }
    Ok(Some(pre_lock))
}

fn rollback(
    image: &Path,
    pre_fsck: &Path,
    lock: &ImageLock,
    held: &mut Option<ImageLock>,
    fs: &mut impl PublishFs,
) -> io::Result<RepairOutcome> {
    let Some(pre_lock) =
        open_and_lock_pre_fsck(image, pre_fsck, lock, PreFsckLockMode::ExclusiveWrite)?
    else {
        return Err(invalid(format!(
            "there is no rollback ({}); run just sd-fsck first",
            pre_fsck.display()
        )));
    };
    *held = Some(pre_lock);
    fs.rename(pre_fsck, image)?;
    fs.fsync_dir(parent_of(image)).map_err(|e| {
        after_publish(
            e,
            &format!("the image was restored from {}", pre_fsck.display()),
            "",
        )
    })?;
    Ok(RepairOutcome::RolledBack)
}

/// [`fsck_real`] with an injected tool check, run before the image is touched
/// (and not at all for a rollback, which runs no tool).
///
/// # Errors
/// The gate's error, or as [`fsck`].
pub fn fsck_real_gated(
    image: &Path,
    mode: RepairMode,
    gate: impl FnOnce() -> io::Result<()>,
) -> io::Result<RepairOutcome> {
    if mode != RepairMode::Rollback {
        gate()?;
    }
    fsck(image, mode, real_e2fsck, &mut RealFs)
}

/// `fsck` with the real checker and filesystem, after checking that the
/// installed e2fsprogs is the supported 1.47.x.
///
/// # Errors
/// An unsupported or missing e2fsprogs, or as [`fsck`].
pub fn fsck_real(image: &Path, mode: RepairMode) -> io::Result<RepairOutcome> {
    fsck_real_gated(image, mode, || crate::ext4::check_tools().map(|_| ()))
}
