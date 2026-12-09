//! Creating, updating and resetting the SD image under the image lock.

use std::{
    ffi::OsStr,
    fs::{self, File, OpenOptions},
    io::{self, Read},
    os::unix::{
        ffi::OsStrExt,
        fs::{FileExt, MetadataExt, OpenOptionsExt},
    },
    path::{Path, PathBuf},
};

use crate::{
    Entry, EntryKind, boot_env, check_root_entries, ext4, fat, invalid,
    lock::{ImageLock, lock_image, lock_open_file},
    mbr::{LayoutKind, PartKind, Partition, SECTOR, ab2_layout, decode_mbr, encode_mbr, layout},
    probe::{DATA_LABEL, check_data_identity_for, probe_data},
    read_layout, read_list,
    repair::{PublishFs, RealFs},
    sparse::{ZeroMode, copy_range, punch},
    swap::swap_header,
};

/// What `install` did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Outcome {
    /// A new image was written.
    Created,
    /// p1–p3 were rewritten and p4 was kept.
    Updated,
    /// The whole image was rebuilt, erasing p4.
    Reset,
}

/// What `decide` chose.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Plan {
    /// No image yet.
    Create,
    /// A matching image: rewrite p1–p3.
    Update,
    /// Rebuild everything.
    Reset,
    /// Stop with this message.
    Refuse(String),
}

const SD_RESET_HINT: &str =
    "run `just sd-reset` to rebuild it (this erases /home, /var, /usr/local and /etc/local)";

/// Choose what to do with `existing` (its length and first sector) for an image of `size`.
#[must_use]
pub fn decide(existing: Option<(u64, [u8; 512])>, size: u64, reset: bool) -> Plan {
    match layout(size) {
        Ok(parts) => decide_with(&parts, existing, size, reset),
        Err(e) => Plan::Refuse(e.to_string()),
    }
}

/// [`decide`] against an explicit partition table (tests use small tables).
#[must_use]
pub fn decide_with(
    parts: &[Partition; 4],
    existing: Option<(u64, [u8; 512])>,
    size: u64,
    reset: bool,
) -> Plan {
    let Some((len, sector)) = existing else {
        return Plan::Create;
    };
    if reset {
        return Plan::Reset;
    }
    if decode_mbr(&sector).as_ref() != Some(parts) {
        return Plan::Refuse(format!(
            "the existing image's partition table is not the HATOS layout; {SD_RESET_HINT}"
        ));
    }
    if len != size {
        return Plan::Refuse(format!(
            "the existing image is {len} bytes, not {size}; {SD_RESET_HINT}"
        ));
    }
    Plan::Update
}

/// Everything `install` writes, already prepared.
#[derive(Debug, Clone)]
pub struct Inputs {
    /// The `NAME=PATH` boot inputs; they must include `generation`.
    pub boot_files: Vec<(String, PathBuf)>,
    /// Prepared p1 (FAT32) image.
    pub boot: PathBuf,
    /// Prepared p2 (ext4) image.
    pub root: PathBuf,
    /// Prepared p3 (swap) image.
    pub swap: PathBuf,
    /// The root `gen_init_cpio` list, validated again here.
    pub rootfs_list: PathBuf,
    /// The data layout, validated again here.
    pub data_layout: PathBuf,
    /// The data partition's label (`hatos-data` unless a smoke needs another).
    pub data_label: String,
    /// Write the initial `hatos-boot` environment (the `ab1` layout): on a
    /// create or reset always, on an update only when no valid copy remains.
    pub write_boot_env: bool,
}

fn random<const N: usize>() -> [u8; N] {
    let mut bytes = [0_u8; N];
    let filled = File::open("/dev/urandom").and_then(|mut f| f.read_exact(&mut bytes));
    if filled.is_err() {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.subsec_nanos());
        for (i, b) in bytes.iter_mut().enumerate() {
            *b = nanos.to_le_bytes()[i % 4] ^ u8::try_from(i & 0xff).unwrap_or(0);
        }
    }
    bytes
}

/// A validated input: the open regular file and the length that was checked.
/// The write loop reads exactly `len` bytes from this handle, so a file that is
/// replaced or grows after validation cannot reach beyond its slot.
#[derive(Debug)]
pub(crate) struct Slot {
    pub(crate) file: File,
    pub(crate) len: u64,
}

fn open_slot(name: &str, path: &Path, slot: &Partition) -> io::Result<Slot> {
    let file = File::open(path)
        .map_err(|e| io::Error::new(e.kind(), format!("{name} input {}: {e}", path.display())))?;
    let meta = file.metadata()?;
    if !meta.is_file() {
        return Err(invalid(format!(
            "{name} input {} is not a regular file",
            path.display()
        )));
    }
    let len = meta.len();
    if len > slot.len() {
        return Err(invalid(format!(
            "{name} input {} is {len} bytes but its partition holds {} bytes",
            path.display(),
            slot.len()
        )));
    }
    Ok(Slot { file, len })
}

/// The validated boot, root and swap inputs.
struct Slots {
    boot: Slot,
    root: Slot,
    swap: Slot,
}

fn validate_inputs(parts: &[Partition; 4], inputs: &Inputs) -> io::Result<Slots> {
    if !inputs
        .boot_files
        .iter()
        .any(|(name, _)| name == "generation")
    {
        return Err(invalid(
            "boot inputs must include generation=PATH (the selected kernel's generation file)",
        ));
    }
    fat::check_boot_inputs(&inputs.boot_files)?;
    let slots = Slots {
        boot: open_slot("boot", &inputs.boot, &parts[0])?,
        root: open_slot("root", &inputs.root, &parts[1])?,
        swap: open_slot("swap", &inputs.swap, &parts[2])?,
    };
    check_root_entries(&read_list(&inputs.rootfs_list)?)?;
    read_layout(&inputs.data_layout)?;
    Ok(slots)
}

const PRIVATE_NEW_RAND_LEN: usize = 6;

/// Open and lock `image`. When it does not exist, create and lock a private
/// file beside it instead; the second value is then the path to publish it at.
///
/// HATOS: a new image is built under a private exclusive name and published
/// with `link(2)` only when it is complete, so no other builder can ever lock
/// an empty file at the public path, and a failed build removes only its own
/// private file.
fn open_locked(image: &Path) -> io::Result<(ImageLock, Option<PathBuf>)> {
    open_locked_with(image, || {})
}

/// [`open_locked`] with a hook after the private file is created (tests look
/// at the public path there).
pub(crate) fn open_locked_with(
    image: &Path,
    after_create: impl FnOnce(),
) -> io::Result<(ImageLock, Option<PathBuf>)> {
    match lock_image(image) {
        Ok(lock) => return Ok((lock, None)),
        Err(e) if e.kind() == io::ErrorKind::NotFound => {}
        Err(e) => return Err(e),
    }
    let parent = fs::canonicalize(parent_dir(image))?;
    let mut prefix = std::ffi::OsString::from(".");
    prefix.push(image.file_name().unwrap_or_default());
    prefix.push(format!(".new-{}-", std::process::id()));
    let (file, private) = tempfile::Builder::new()
        .prefix(&prefix)
        .rand_bytes(PRIVATE_NEW_RAND_LEN)
        .tempfile_in(&parent)?
        .keep()
        .map_err(|e| e.error)?;
    let canonical_target = image
        .file_name()
        .map_or_else(|| image.to_path_buf(), |name| parent.join(name));
    after_create();
    match lock_open_file(file, &private) {
        Ok(lock) => Ok((lock, Some(canonical_target))),
        Err(e) => {
            let _ = fs::remove_file(&private);
            Err(e)
        }
    }
}

/// Parse a canonical abandoned private new-image filename:
/// `.<image_name>.new-<canonical_pid>-<6 alnum>`.
pub(crate) fn parse_private_new_name(image_name: &OsStr, candidate: &OsStr) -> Option<u32> {
    if image_name.is_empty() {
        return None;
    }
    let rest = candidate
        .as_bytes()
        .strip_prefix(b".")?
        .strip_prefix(image_name.as_bytes())?
        .strip_prefix(b".new-")?;
    let rest = std::str::from_utf8(rest).ok()?;
    let (pid_str, rand_str) = rest.split_once('-')?;
    let pid = crate::repair::parse_canonical_pid(pid_str)?;
    (rand_str.len() == PRIVATE_NEW_RAND_LEN && rand_str.bytes().all(|b| b.is_ascii_alphanumeric()))
        .then_some(pid)
}

#[expect(unsafe_code, reason = "geteuid(2) has no safe std wrapper")]
pub(crate) fn current_euid() -> u32 {
    // SAFETY: `geteuid` takes no arguments and always succeeds.
    unsafe { libc::geteuid() }
}

fn remove_stale_private_builds(image: &Path, lock: &ImageLock, created: bool) -> io::Result<()> {
    remove_stale_private_builds_with(
        image,
        lock,
        created,
        current_euid(),
        crate::repair::pid_alive,
    )
}

fn try_reclaim_crash_link(
    image: &Path,
    path: &Path,
    lock: &ImageLock,
    locked_id: (u64, u64),
    owner_uid: u32,
) {
    if path == image {
        return;
    }
    let Ok(held_before) = lock.file().metadata() else {
        return;
    };
    if !held_before.file_type().is_file()
        || (held_before.dev(), held_before.ino()) != locked_id
        || held_before.uid() != owner_uid
        || held_before.nlink() <= 1
    {
        return;
    }
    let Ok(file) = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)
    else {
        return;
    };
    let Ok(fmeta) = file.metadata() else {
        return;
    };
    if !fmeta.file_type().is_file()
        || fmeta.uid() != owner_uid
        || fmeta.nlink() <= 1
        || (fmeta.dev(), fmeta.ino()) != locked_id
    {
        return;
    }
    let (Ok(held_after), Ok(pub_after), Ok(lmeta_after)) = (
        lock.file().metadata(),
        fs::symlink_metadata(image),
        fs::symlink_metadata(path),
    ) else {
        return;
    };
    if !held_after.file_type().is_file()
        || !pub_after.file_type().is_file()
        || !lmeta_after.file_type().is_file()
        || (held_after.dev(), held_after.ino()) != locked_id
        || held_after.uid() != owner_uid
        || held_after.nlink() <= 1
        || (pub_after.dev(), pub_after.ino()) != locked_id
        || (lmeta_after.dev(), lmeta_after.ino()) != locked_id
        || lmeta_after.uid() != owner_uid
    {
        return;
    }
    let _ = fs::remove_file(path);
}

fn try_remove_standalone_private(path: &Path, locked_id: (u64, u64), owner_uid: u32) {
    let Ok(file) = OpenOptions::new()
        .read(true)
        .write(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)
    else {
        return;
    };
    let Ok(fmeta) = file.metadata() else {
        return;
    };
    if !fmeta.file_type().is_file()
        || fmeta.uid() != owner_uid
        || fmeta.nlink() != 1
        || (fmeta.dev(), fmeta.ino()) == locked_id
    {
        return;
    }
    let Ok(guard) = lock_open_file(file, path) else {
        return;
    };
    let (Ok(lmeta_after), Ok(fmeta_after)) = (fs::symlink_metadata(path), guard.file().metadata())
    else {
        return;
    };
    if !lmeta_after.file_type().is_file()
        || !fmeta_after.file_type().is_file()
        || (lmeta_after.dev(), lmeta_after.ino()) != (fmeta_after.dev(), fmeta_after.ino())
        || fmeta_after.uid() != owner_uid
        || fmeta_after.nlink() != 1
        || (fmeta_after.dev(), fmeta_after.ino()) == locked_id
    {
        return;
    }
    let _ = fs::remove_file(path);
    drop(guard);
}

/// Remove abandoned `.<image>.new-<pid>-<rand6>` staging files whose owning
/// process is dead: both standalone private files (`nlink == 1`, verified under
/// an exclusive OFD write lock) and, on existing-image builds (`!created`),
/// leftover private links equal to the already-locked public image inode from
/// a crash between `link` and private `unlink`.
pub(crate) fn remove_stale_private_builds_with(
    image: &Path,
    lock: &ImageLock,
    created: bool,
    owner_uid: u32,
    is_pid_alive: impl Fn(u32) -> bool,
) -> io::Result<()> {
    let Some(image_name) = image.file_name() else {
        return Ok(());
    };
    let held = lock.file().metadata()?;
    let locked_id = (held.dev(), held.ino());
    let my_pid = std::process::id();

    for item in fs::read_dir(parent_dir(image))? {
        let item = item?;
        let Some(pid) = parse_private_new_name(image_name, &item.file_name()) else {
            continue;
        };
        if pid == my_pid || is_pid_alive(pid) {
            continue;
        }
        let path = item.path();
        let Ok(lmeta) = fs::symlink_metadata(&path) else {
            continue;
        };
        if !lmeta.file_type().is_file() {
            continue;
        }
        if (lmeta.dev(), lmeta.ino()) == locked_id {
            if !created {
                try_reclaim_crash_link(image, &path, lock, locked_id, owner_uid);
            }
        } else {
            try_remove_standalone_private(&path, locked_id, owner_uid);
        }
    }
    Ok(())
}

fn created_meanwhile(image: &Path) -> io::Error {
    io::Error::new(
        io::ErrorKind::AlreadyExists,
        format!(
            "HATOS image {} was created meanwhile by another builder; nothing was replaced, run the build again",
            image.display()
        ),
    )
}

/// Publish a completed private image at `image`; never replaces a file that
/// appeared there meanwhile.
///
/// HATOS: once the public link exists the image is published and a retry
/// takes the update path, so a later failure says so and tells a leftover
/// private name apart from a directory sync whose durability is uncertain.
pub(crate) fn publish_new(
    lock: &ImageLock,
    image: &Path,
    ops: &mut impl PublishFs,
) -> io::Result<()> {
    match ops.link(lock.path(), image) {
        Ok(()) => {}
        Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {
            return Err(created_meanwhile(image));
        }
        Err(e) => return Err(e),
    }
    let published = format!("the new HATOS image is published at {}", image.display());
    ops.unlink(lock.path()).map_err(|e| {
        io::Error::new(
            e.kind(),
            format!(
                "{published}, but its private name {} could not be removed ({e})",
                lock.path().display()
            ),
        )
    })?;
    let parent = parent_dir(image);
    ops.fsync_dir(parent).map_err(|e| {
        io::Error::new(
            e.kind(),
            format!(
                "{published}, but syncing the directory failed ({e}), so durability is uncertain"
            ),
        )
    })
}

/// HATOS: an interrupted `sd-fsck` publication keeps the pre-repair image at
/// `.pre-fsck.new-<pid>`, and the next fsck or rollback promotes it. Writing
/// the image first would let that undo the build, so refuse (the caller holds
/// the image lock, so no publication is running) and keep the retained image.
///
/// The sidecars are named after the image file's own name, so an existing
/// image is looked up through its resolved path (a symlink operand takes the
/// lock of its target), and an image with a second hard-linked name is
/// refused: from that other name its sidecars cannot be found.
pub(crate) fn refuse_pending_repair(
    image: &Path,
    lock: &ImageLock,
    created: bool,
) -> io::Result<PathBuf> {
    let real = if created {
        let target_canonical = canonical_created_target(image)?;
        if parent_dir(lock.path()) != parent_dir(&target_canonical) {
            return Err(io::Error::other(format!(
                "HATOS image {} parent directory changed while locking; retry",
                image.display()
            )));
        }
        target_canonical
    } else {
        resolved_image(image, lock)?
    };
    let pending = crate::repair::pending_links(&real).map_err(|e| {
        io::Error::new(
            e.kind(),
            format!(
                "HATOS image {} refused: its directory {} could not be listed to check for an interrupted sd-fsck ({e}); a build needs read permission there",
                image.display(),
                parent_dir(&real).display()
            ),
        )
    })?;
    if let Some(link) = pending.first() {
        return Err(invalid(format!(
            "HATOS image {} refused: an interrupted sd-fsck left the pre-repair image at {}; run just sd-fsck or just sd-fsck-rollback first",
            image.display(),
            link.display()
        )));
    }
    remove_stale_private_builds(&real, lock, created)?;
    let names = if created {
        1
    } else {
        resolved_image(image, lock)?;
        lock.file().metadata()?.nlink()
    };
    if names > 1 {
        return Err(invalid(format!(
            "HATOS image {} refused: the file has {names} names, so its sd-fsck files cannot be found by name; build through a path with one name",
            image.display()
        )));
    }
    Ok(real)
}

fn parent_dir(path: &Path) -> &Path {
    path.parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."))
}

/// The real path of the locked image: symlinks resolved, and still naming the
/// locked inode (a symlink retargeted after the lock is refused).
fn resolved_image(image: &Path, lock: &ImageLock) -> io::Result<PathBuf> {
    let real = fs::canonicalize(image)?;
    let held = lock.file().metadata()?;
    let now = fs::metadata(&real)?;
    if (held.dev(), held.ino()) != (now.dev(), now.ino()) {
        return Err(io::Error::other(format!(
            "HATOS image {} changed while locking; retry",
            image.display()
        )));
    }
    Ok(real)
}

/// The canonical path for a newly created image target whose parent
/// directory already exists (resolving symlinks in the parent directory).
fn canonical_created_target(image: &Path) -> io::Result<PathBuf> {
    if let Some(name) = image.file_name() {
        Ok(fs::canonicalize(parent_dir(image))?.join(name))
    } else {
        Ok(image.to_path_buf())
    }
}

/// Durably retire any finished `<canonical_image>.pre-fsck` backup to a unique
/// no-clobber `<canonical_image>.pre-fsck.retired-<pid>-<6hex>` (or bounded
/// `.hatos-retired-<16hex>-<pid>-<6hex>`) name before an irreversible image mutation.
pub(crate) fn retire_pre_fsck(
    canonical_image: &Path,
    lock: &ImageLock,
    must_be_absent: Option<&Path>,
    ops: &mut impl PublishFs,
) -> io::Result<Option<(PathBuf, ImageLock)>> {
    let pre_fsck = crate::repair::with_suffix_pub(canonical_image, ".pre-fsck");
    let Some(pre_lock) = crate::repair::open_and_lock_pre_fsck(
        canonical_image,
        &pre_fsck,
        lock,
        crate::repair::PreFsckLockMode::Retire,
    )?
    else {
        ops.fsync_dir(parent_dir(&pre_fsck))?;
        return Ok(None);
    };

    if let Some(target) = must_be_absent {
        match fs::symlink_metadata(target) {
            Ok(_) => return Err(created_meanwhile(target)),
            Err(e) if e.kind() == io::ErrorKind::NotFound => {}
            Err(e) => return Err(e),
        }
    }

    ops.fsync_file(pre_lock.file())?;

    let pid = std::process::id();
    let mut retired = None;
    let mut force_short = false;
    for _ in 0..16 {
        let candidate = crate::repair::retired_backup_candidate(
            canonical_image,
            pid,
            random::<3>(),
            force_short,
        );
        match ops.rename_noreplace(&pre_fsck, &candidate) {
            Ok(()) => {
                retired = Some(candidate);
                break;
            }
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {}
            Err(e) if !force_short && e.raw_os_error() == Some(libc::ENAMETOOLONG) => {
                force_short = true;
            }
            Err(e) => return Err(e),
        }
    }
    let Some(retired) = retired else {
        return Err(io::Error::new(
            io::ErrorKind::AlreadyExists,
            format!(
                "could not allocate a unique retired rollback path for {}",
                pre_fsck.display()
            ),
        ));
    };

    if let Err(e) = ops.fsync_dir(parent_dir(&pre_fsck)) {
        if crate::repair::is_crash(&e) {
            return Err(e);
        }
        return Err(io::Error::new(
            e.kind(),
            format!(
                "prior rollback {} was retired to {}, but syncing the directory failed ({e}), so durability is uncertain; the image was not modified, retry the build",
                pre_fsck.display(),
                retired.display()
            ),
        ));
    }
    Ok(Some((retired, pre_lock)))
}

/// Run `body` on the locked image, then publish a new image or remove the
/// private file of a failed create.
fn with_image<O: PublishFs>(
    image: &Path,
    ops: &mut O,
    before_publish: impl FnOnce(),
    body: impl FnOnce(&ImageLock, bool, &mut O) -> io::Result<Outcome>,
) -> io::Result<Outcome> {
    let (lock, publish_to) = open_locked(image)?;
    let created = publish_to.is_some();
    let result = refuse_pending_repair(publish_to.as_deref().unwrap_or(image), &lock, created)
        .and_then(|_| {
            let outcome = body(&lock, created, ops)?;
            if let Some(initial_canonical) = &publish_to {
                before_publish();
                let current_canonical = canonical_created_target(image)?;
                if current_canonical != *initial_canonical {
                    return Err(io::Error::other(format!(
                        "HATOS image {} parent directory changed while building; retry",
                        image.display()
                    )));
                }
                match fs::symlink_metadata(initial_canonical) {
                    Ok(_) => return Err(created_meanwhile(initial_canonical)),
                    Err(e) if e.kind() == io::ErrorKind::NotFound => {}
                    Err(e) => return Err(e),
                }
                let _retired =
                    retire_pre_fsck(initial_canonical, &lock, Some(initial_canonical), ops)?;
                publish_new(&lock, initial_canonical, ops)?;
            }
            Ok(outcome)
        });
    if result.is_err() && created {
        let _ = lock.unlink_if_still_named();
    }
    result
}

/// Write `slots` (partition, source handle, validated length) into `file`; for
/// an update each range is punched first so stale bytes are zeroed.
pub(crate) fn write_slots(
    file: &File,
    slots: &[(Partition, &Slot)],
    punch_first: bool,
) -> io::Result<()> {
    for (part, source) in slots {
        // HATOS: `copy_range` reads past the end of a file as a hole, so an
        // input that shrank after validation would write a short slot as success.
        check_not_shrunk(source)?;
        if punch_first {
            punch(file, part.offset(), part.len())?;
        }
        copy_range(
            &source.file,
            0,
            file,
            part.offset(),
            source.len,
            ZeroMode::Skip,
        )?;
        check_not_shrunk(source)?;
    }
    Ok(())
}

fn check_not_shrunk(source: &Slot) -> io::Result<()> {
    let now = source.file.metadata()?.len();
    if now < source.len {
        return Err(invalid(format!(
            "a prepared input shrank from {} to {now} bytes while it was written",
            source.len
        )));
    }
    Ok(())
}

/// What the locked image allows (the fixed order's `decide` step; p4 is probed
/// later, after every input is validated).
fn plan_locked(
    parts: &[Partition; 4],
    lock: &ImageLock,
    size: u64,
    reset: bool,
    created: bool,
) -> io::Result<Plan> {
    let file = lock.file();
    let len = file.metadata()?.len();
    // An existing empty image is a truncated one (refused without --reset); only
    // a file this call created is a fresh create.
    let existing = if created {
        None
    } else {
        let mut sector = [0_u8; 512];
        let n = usize::try_from(len.min(SECTOR)).unwrap_or(512);
        file.read_exact_at(&mut sector[..n], 0)?;
        Some((len, sector))
    };
    let plan = decide_with(parts, existing, size, reset);
    if let Plan::Refuse(message) = &plan {
        return Err(invalid(format!(
            "HATOS image {} refused: {message}",
            lock.path().display()
        )));
    }
    Ok(plan)
}

/// For an update, probe and check p4 (refusal stops here; warnings print).
fn probe_for_update(
    parts: &[Partition; 4],
    lock: &ImageLock,
    plan: &Plan,
    data_label: &str,
    warn: &mut dyn FnMut(&str),
) -> io::Result<()> {
    if *plan != Plan::Update {
        return Ok(());
    }
    let id = probe_data(lock.file(), &parts[3])?;
    match check_data_identity_for(&id, &parts[3], data_label) {
        Ok(Some(warning)) => warn(&warning.to_string()),
        Ok(None) => {}
        Err(refusal) => {
            return Err(invalid(format!(
                "HATOS image {} refused: {refusal}",
                lock.path().display()
            )));
        }
    }
    Ok(())
}

/// Validate the inputs, probe p4 for an update (unless the caller did, with
/// `probe` false), build p4 when the plan needs it, and write.
#[expect(
    clippy::too_many_arguments,
    reason = "the lock, plan, inputs and warning sink all come from the caller"
)]
fn write_locked(
    parts: &[Partition; 4],
    image: &Path,
    lock: &ImageLock,
    plan: &Plan,
    probe: bool,
    size: u64,
    inputs: &Inputs,
    make_data: impl FnOnce() -> io::Result<PathBuf>,
    warn: &mut dyn FnMut(&str),
    ops: &mut impl PublishFs,
) -> io::Result<Outcome> {
    let file = lock.file();
    let slots = validate_inputs(parts, inputs)?;
    if probe {
        probe_for_update(parts, lock, plan, &inputs.data_label, warn)?;
    }
    match plan {
        Plan::Update => {
            check_not_shrunk(&slots.boot)?;
            check_not_shrunk(&slots.root)?;
            check_not_shrunk(&slots.swap)?;
            let canonical = resolved_image(image, lock)?;
            let _ = retire_pre_fsck(&canonical, lock, None, ops)?;
            // p4 is not in the list the write loop receives.
            write_slots(
                file,
                &[
                    (parts[0], &slots.boot),
                    (parts[1], &slots.root),
                    (parts[2], &slots.swap),
                ],
                true,
            )?;
            if inputs.write_boot_env && boot_env::read_selected(file)?.is_none() {
                boot_env::write_initial(file)?;
            }
            file.sync_all()?;
            Ok(Outcome::Updated)
        }
        Plan::Create | Plan::Reset => {
            let data_path = make_data()?;
            let data = open_slot("data", &data_path, &parts[3])?;
            check_not_shrunk(&slots.boot)?;
            check_not_shrunk(&slots.root)?;
            check_not_shrunk(&slots.swap)?;
            check_not_shrunk(&data)?;
            if *plan == Plan::Reset {
                let canonical = resolved_image(image, lock)?;
                let _ = retire_pre_fsck(&canonical, lock, None, ops)?;
            }
            file.set_len(0)?;
            file.set_len(size)?;
            file.write_all_at(&encode_mbr(parts, u32::from_le_bytes(random::<4>())), 0)?;
            write_slots(
                file,
                &[
                    (parts[0], &slots.boot),
                    (parts[1], &slots.root),
                    (parts[2], &slots.swap),
                    (parts[3], &data),
                ],
                false,
            )?;
            if inputs.write_boot_env {
                boot_env::write_initial(file)?;
            }
            file.sync_all()?;
            Ok(if *plan == Plan::Reset {
                Outcome::Reset
            } else {
                Outcome::Created
            })
        }
        Plan::Refuse(_) => unreachable!("refusals return before the write"),
    }
}

/// Install the prepared inputs into `image` as described in the module docs,
/// against an explicit partition table, reporting warnings through `warn`.
///
/// Fixed order: lock → read the existing MBR and length → [`decide_with`] →
/// validate every input and list → for an update, probe and check p4 → for a
/// create or reset, build the data partition → write → for a new image,
/// publish it at `image`. An update writes p1–p3 only: the write loop never
/// receives p4.
///
/// # Errors
/// A held lock, a refusal, an invalid input, or an I/O error.
pub fn install_with(
    parts: &[Partition; 4],
    image: &Path,
    size: u64,
    reset: bool,
    inputs: &Inputs,
    make_data: impl FnOnce() -> io::Result<PathBuf>,
    warn: &mut dyn FnMut(&str),
) -> io::Result<Outcome> {
    install_with_hook(parts, image, size, reset, inputs, make_data, warn, || {})
}

/// [`install_with`] with a hook just before a new image is published (tests
/// create the public name there).
#[expect(
    clippy::too_many_arguments,
    reason = "install_with's arguments plus the test hook"
)]
pub(crate) fn install_with_hook(
    parts: &[Partition; 4],
    image: &Path,
    size: u64,
    reset: bool,
    inputs: &Inputs,
    make_data: impl FnOnce() -> io::Result<PathBuf>,
    warn: &mut dyn FnMut(&str),
    before_publish: impl FnOnce(),
) -> io::Result<Outcome> {
    install_with_ops(
        parts,
        image,
        size,
        reset,
        inputs,
        make_data,
        warn,
        &mut RealFs,
        before_publish,
    )
}

/// [`install_with_hook`] with an injectable [`PublishFs`] for retirement and
/// publication fault/crash tests.
#[expect(
    clippy::too_many_arguments,
    reason = "install_with_hook's arguments plus the PublishFs injection"
)]
pub(crate) fn install_with_ops(
    parts: &[Partition; 4],
    image: &Path,
    size: u64,
    reset: bool,
    inputs: &Inputs,
    make_data: impl FnOnce() -> io::Result<PathBuf>,
    warn: &mut dyn FnMut(&str),
    ops: &mut impl PublishFs,
    before_publish: impl FnOnce(),
) -> io::Result<Outcome> {
    check_label(&inputs.data_label)?;
    with_image(image, ops, before_publish, |lock, created, ops| {
        let plan = plan_locked(parts, lock, size, reset, created)?;
        write_locked(
            parts, image, lock, &plan, true, size, inputs, make_data, warn, ops,
        )
    })
}

/// The longest label ext4 stores (`s_volume_name`).
const MAX_LABEL_BYTES: usize = 16;

/// HATOS: mke2fs truncates a longer label, and the truncated volume would
/// then fail the identity check on every update.
fn check_label(label: &str) -> io::Result<()> {
    if label.len() > MAX_LABEL_BYTES {
        return Err(invalid(format!(
            "data label {label:?} is {} bytes; an ext4 label holds at most {MAX_LABEL_BYTES} bytes",
            label.len()
        )));
    }
    Ok(())
}

/// [`install_with`] for the real 32 GiB layout, printing warnings to stderr.
///
/// # Errors
/// As [`install_with`], plus an unsupported `size`.
pub fn install(
    image: &Path,
    size: u64,
    reset: bool,
    inputs: &Inputs,
    make_data: impl FnOnce() -> io::Result<PathBuf>,
) -> io::Result<Outcome> {
    let parts = layout(size)?;
    install_with(&parts, image, size, reset, inputs, make_data, &mut |w| {
        eprintln!("HATOS warning: {w}");
    })
}

/// The arguments of `hatos-image build`.
#[derive(Debug, Clone)]
pub struct BuildArgs {
    /// The image to create or update.
    pub image: PathBuf,
    /// The root `gen_init_cpio` list.
    pub rootfs_list: PathBuf,
    /// The data layout file.
    pub data_layout: PathBuf,
    /// `NAME=PATH` boot inputs.
    pub boot_files: Vec<(String, PathBuf)>,
    /// Rebuild everything, erasing p4.
    pub reset: bool,
    /// The data partition's label.
    pub data_label: String,
    /// The partition layout to build.
    pub layout: LayoutKind,
    /// `ab1`: the kernel stored as `/boot/Image` in both slots.
    pub slot_kernel: Option<PathBuf>,
    /// `ab1`: the update verification key, stored at
    /// `/etc/local/update/trusted.pub` (in the data partition) on a create or reset.
    pub update_key: Option<PathBuf>,
    /// `ab1`: offline root verification key, stored as `/etc/local/update/root.pub`.
    pub update_root_key: Option<PathBuf>,
}

impl BuildArgs {
    /// Defaults for everything except the three required paths.
    #[must_use]
    pub fn new(image: PathBuf, rootfs_list: PathBuf, data_layout: PathBuf) -> Self {
        Self {
            image,
            rootfs_list,
            data_layout,
            boot_files: Vec::new(),
            reset: false,
            data_label: DATA_LABEL.to_owned(),
            layout: LayoutKind::Single,
            slot_kernel: None,
            update_key: None,
            update_root_key: None,
        }
    }
}

/// The data-partition path the update key is stored at: the data-backed
/// `/etc/local` is `/data/var/lib/hatos/etc-local`.
const KEY_DIR: &str = "var/lib/hatos/etc-local/update";
/// The largest key file accepted.
const MAX_KEY_BYTES: u64 = 4096;

/// HATOS (ab1): the slot root list gets `/boot/Image` and its directory.
fn slot_entries(mut entries: Vec<Entry>, kernel: &Path) -> io::Result<Vec<Entry>> {
    if entries.iter().any(|e| e.path == Path::new("boot/Image")) {
        return Err(invalid(
            "the root list already holds boot/Image; the A/B slot kernel comes from --slot-kernel",
        ));
    }
    if !entries.iter().any(|e| e.path == Path::new("boot")) {
        entries.push(Entry {
            path: PathBuf::from("boot"),
            kind: EntryKind::Dir,
            mode: 0o755,
            uid: 0,
            gid: 0,
        });
    }
    entries.push(Entry {
        path: PathBuf::from("boot/Image"),
        kind: EntryKind::File(kernel.to_path_buf()),
        mode: 0o644,
        uid: 0,
        gid: 0,
    });
    Ok(entries)
}

/// HATOS (ab1): the data entries plus the key file and the directories above it.
fn data_entries_with_key(mut entries: Vec<Entry>, key: &Path, name: &str) -> Vec<Entry> {
    let mut dir = PathBuf::new();
    for part in KEY_DIR.split('/') {
        dir.push(part);
        if !entries.iter().any(|e| e.path == dir) {
            entries.push(Entry {
                path: dir.clone(),
                kind: EntryKind::Dir,
                mode: 0o755,
                uid: 0,
                gid: 0,
            });
        }
    }
    entries.push(Entry {
        path: Path::new(KEY_DIR).join(name),
        kind: EntryKind::File(key.to_path_buf()),
        mode: 0o644,
        uid: 0,
        gid: 0,
    });
    entries
}

/// Check the options that only the `ab1` layout takes, before any build.
fn check_layout_args(args: &BuildArgs) -> io::Result<()> {
    match args.layout {
        LayoutKind::Single => {
            if args.slot_kernel.is_some()
                || args.update_key.is_some()
                || args.update_root_key.is_some()
            {
                return Err(invalid(
                    "--slot-kernel, --update-key and --update-root-key need --layout ab1 or ab2",
                ));
            }
        }
        LayoutKind::Ab1 | LayoutKind::Ab2 => {
            let kernel = args.slot_kernel.as_deref().ok_or_else(|| {
                invalid(format!(
                    "--layout {} needs --slot-kernel PATH (the /boot/Image of both slots)",
                    args.layout.name()
                ))
            })?;
            check_regular(kernel, "--slot-kernel", 1)?;
            if let Some(root) = &args.update_root_key {
                if args.update_key.is_some() {
                    return Err(invalid(
                        "--update-root-key and --update-key are mutually exclusive",
                    ));
                }
                check_regular(root, "update root key", MAX_KEY_BYTES)?;
                hatos_release::bundle::parse_public_key(&std::fs::read_to_string(root)?)
                    .map_err(io::Error::other)?;
            }
            if let Some(key) = &args.update_key {
                check_regular(key, "update key", MAX_KEY_BYTES)?;
            }
            for needed in ["kernel8.img", "generation"] {
                if !args.boot_files.iter().any(|(n, _)| n == needed) {
                    return Err(invalid(format!(
                        "--layout {} needs --boot {needed}=PATH (hatos-boot.img is kernel8.img)",
                        args.layout.name()
                    )));
                }
            }
        }
    }
    Ok(())
}

/// A non-empty regular file of at most `max` bytes (`max` 1 only checks non-empty).
fn check_regular(path: &Path, what: &str, max: u64) -> io::Result<()> {
    let meta =
        fs::metadata(path).map_err(|e| invalid(format!("{what} {}: {e}", path.display())))?;
    if !meta.is_file() || meta.len() == 0 || (max > 1 && meta.len() > max) {
        return Err(invalid(format!(
            "{what} {} must be a non-empty regular file{}",
            path.display(),
            if max > 1 {
                format!(" of at most {max} bytes")
            } else {
                String::new()
            }
        )));
    }
    Ok(())
}

/// Build every slot image next to the image and install them.
///
/// The image lock is taken first and held to the end, so a refusal (a held
/// lock, a foreign partition table or, for an update, a refused p4) costs no
/// build; the lists and boot inputs are validated before p4 is probed. The slot
/// images are temporary files beside the image, never in `/tmp`. A new image
/// is built under a private name and published only when complete.
///
/// # Errors
/// Missing `e2fsprogs`, an invalid input, a held lock, a refusal, or an I/O error.
pub fn run_build(
    args: &BuildArgs,
    parts: &[Partition; 4],
    size: u64,
    journal_mib: u32,
    warn: &mut dyn FnMut(&str),
) -> io::Result<Outcome> {
    check_layout_args(args)?;
    ext4::check_tools()?;
    let work_dir = args
        .image
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    check_label(&args.data_label)?;
    fs::create_dir_all(work_dir)?;
    with_image(
        &args.image,
        &mut RealFs,
        || {},
        |lock, created, ops| {
            if args.layout == LayoutKind::Ab2 {
                return build_ab2(args, size, journal_mib, work_dir, lock, created, ops);
            }
            let plan = plan_locked(parts, lock, size, args.reset, created)?;
            build_and_write(
                args,
                parts,
                size,
                journal_mib,
                work_dir,
                lock,
                &plan,
                warn,
                ops,
            )
        },
    )
}

fn build_ab2(
    args: &BuildArgs,
    size: u64,
    journal_mib: u32,
    work_dir: &Path,
    lock: &ImageLock,
    created: bool,
    ops: &mut impl PublishFs,
) -> io::Result<Outcome> {
    if !created && !args.reset {
        return Err(invalid(
            "an ab2 provisioning image already exists; choose a fresh image or use --reset to erase its data",
        ));
    }
    let layout = ab2_layout(size)?;
    let labels = args.layout.labels();
    let kernel = args
        .slot_kernel
        .as_deref()
        .ok_or_else(|| invalid("ab2 needs the system kernel"))?;
    let root_entries = read_list(&args.rootfs_list)?;
    check_root_entries(&root_entries)?;
    let root_entries = slot_entries(root_entries, kernel)?;
    let data_layout = read_layout(&args.data_layout)?;
    let mut data_entries = data_layout.dirs;
    if let Some(key) = &args.update_key {
        data_entries = data_entries_with_key(data_entries, key, "trusted.pub");
    }
    if let Some(key) = &args.update_root_key {
        data_entries = data_entries_with_key(data_entries, key, "root.pub");
    }
    if args
        .boot_files
        .iter()
        .any(|(name, _)| name.eq_ignore_ascii_case("cmdline.txt"))
    {
        return Err(invalid("ab2 writes cmdline.txt for each firmware role"));
    }
    for required in [
        "bootcode.bin",
        "start.elf",
        "fixup.dat",
        "bcm2710-rpi-3-b.dtb",
        "overlays/disable-bt.dtbo",
        "config.txt",
    ] {
        if !args
            .boot_files
            .iter()
            .any(|(name, _)| name.eq_ignore_ascii_case(required))
        {
            return Err(invalid(format!("ab2 needs boot file {required}")));
        }
    }
    fat::check_boot_inputs(&args.boot_files)?;

    let work = tempfile::Builder::new()
        .prefix(".hatos-image-")
        .tempdir_in(work_dir)?;
    let mut volumes = Vec::new();
    for (index, role) in ["bootstrap", "a", "b"].into_iter().enumerate() {
        let cmdline = work.path().join("cmdline.txt");
        fs::write(&cmdline, format!("hatos.firmware={role}\n"))?;
        let mut files = args.boot_files.clone();
        files.push(("cmdline.txt".into(), cmdline));
        let image = work.path().join(format!("{role}.fat"));
        let partition = layout.primary[index];
        fat::write_fat32(&image, partition.len(), labels[index], &files)?;
        volumes.push((partition, open_slot(role, &image, &partition)?));
    }
    for (index, partition) in layout.logical.iter().copied().enumerate() {
        let (entries, label) = if index == 2 {
            (&data_entries, args.data_label.as_str())
        } else {
            (&root_entries, labels[index + 3])
        };
        let image = work.path().join(format!("volume-{index}.ext4"));
        ext4::make_ext4(entries, &image, partition.len(), label, journal_mib)?;
        volumes.push((partition, open_slot(label, &image, &partition)?));
    }
    if !created {
        let canonical = resolved_image(&args.image, lock)?;
        let _ = retire_pre_fsck(&canonical, lock, None, ops)?;
    }
    let file = lock.file();
    file.set_len(0)?;
    file.set_len(size)?;
    layout.write_tables(file, u32::from_le_bytes(random::<4>()))?;
    let slots: Vec<_> = volumes.iter().map(|(part, slot)| (*part, slot)).collect();
    write_slots(file, &slots, false)?;
    boot_env::write_initial_ab2(file)?;
    file.sync_all()?;
    Ok(if created {
        Outcome::Created
    } else {
        Outcome::Reset
    })
}

#[expect(
    clippy::too_many_arguments,
    reason = "the lock, plan and warning sink all come from run_build"
)]
fn build_and_write(
    args: &BuildArgs,
    parts: &[Partition; 4],
    size: u64,
    journal_mib: u32,
    work_dir: &Path,
    lock: &ImageLock,
    plan: &Plan,
    warn: &mut dyn FnMut(&str),
    ops: &mut impl PublishFs,
) -> io::Result<Outcome> {
    let mut root_entries = read_list(&args.rootfs_list)?;
    check_root_entries(&root_entries)?;
    if let Some(kernel) = &args.slot_kernel {
        root_entries = slot_entries(root_entries, kernel)?;
    }
    let data_layout = read_layout(&args.data_layout)?;
    if !args.boot_files.iter().any(|(n, _)| n == "generation") {
        return Err(invalid(
            "boot inputs must include generation=PATH (the selected kernel's generation file)",
        ));
    }
    // HATOS: boot names and sources are checked before p4 is probed, so a
    // p4 warning or refusal never hides an input error.
    fat::check_boot_inputs(&args.boot_files)?;
    // HATOS: an update's p4 refusal comes before any slot image is built.
    probe_for_update(parts, lock, plan, &args.data_label, warn)?;
    note_slot_build();
    let work = tempfile::Builder::new()
        .prefix(".hatos-image-")
        .tempdir_in(work_dir)?;
    let boot = work.path().join("boot.img");
    let root = work.path().join("root.img");
    let swap = work.path().join("swap.img");
    fat::write_fat32(&boot, parts[0].len(), "HATOS-BOOT", &args.boot_files)?;
    let labels = args.layout.labels();
    ext4::make_ext4(&root_entries, &root, parts[1].len(), labels[1], journal_mib)?;
    if args.layout == LayoutKind::Ab1 {
        // HATOS: the second slot is built from the same root manifest; only its
        // label (and the volume UUID and timestamps mke2fs picks) differ.
        ext4::make_ext4(&root_entries, &swap, parts[2].len(), labels[2], journal_mib)?;
    } else {
        let file = File::create(&swap)?;
        file.set_len(parts[2].len())?;
        debug_assert_eq!(parts[2].kind, PartKind::LinuxSwap);
        file.write_all_at(&swap_header(parts[2].len(), labels[2], random::<16>()), 0)?;
    }
    let mut data_entries: Vec<_> = data_layout.dirs;
    if let Some(key) = &args.update_key {
        data_entries = data_entries_with_key(data_entries, key, "trusted.pub");
    }
    if let Some(key) = &args.update_root_key {
        data_entries = data_entries_with_key(data_entries, key, "root.pub");
    }
    let inputs = Inputs {
        boot_files: args.boot_files.clone(),
        boot,
        root,
        swap,
        rootfs_list: args.rootfs_list.clone(),
        data_layout: args.data_layout.clone(),
        data_label: args.data_label.clone(),
        write_boot_env: args.layout == LayoutKind::Ab1,
    };
    let data_path = work.path().join("data.img");
    let label = args.data_label.clone();
    let p4_len = parts[3].len();
    let make_data = move || {
        ext4::make_ext4(&data_entries, &data_path, p4_len, &label, journal_mib)?;
        Ok(data_path)
    };
    write_locked(
        parts,
        &args.image,
        lock,
        plan,
        false,
        size,
        &inputs,
        make_data,
        warn,
        ops,
    )
}

#[cfg(test)]
thread_local! {
    static SLOT_BUILDS: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
}

/// Count slot-image builds on this thread (tests check refusals cost none).
fn note_slot_build() {
    #[cfg(test)]
    SLOT_BUILDS.with(|n| n.set(n.get() + 1));
}

/// How many times this thread started building slot images.
#[cfg(test)]
pub(crate) fn slot_builds() -> u64 {
    SLOT_BUILDS.with(std::cell::Cell::get)
}
