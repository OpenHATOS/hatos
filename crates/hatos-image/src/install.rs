//! Creating, updating and resetting the SD image under the image lock.

use std::{
    fs::{self, File, OpenOptions},
    io::{self, Read},
    os::unix::fs::FileExt,
    path::{Path, PathBuf},
};

use crate::{
    EntryKind, check_root_entries, ext4, fat, invalid,
    lock::{ImageLock, lock_image, lock_open_file},
    mbr::{PartKind, Partition, SECTOR, decode_mbr, encode_mbr, layout},
    probe::{DATA_LABEL, check_data_identity_for, probe_data},
    read_layout, read_list,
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
    for (name, path) in &inputs.boot_files {
        if !path.is_file() {
            return Err(invalid(format!(
                "boot input {name}={} is not a file",
                path.display()
            )));
        }
    }
    let slots = Slots {
        boot: open_slot("boot", &inputs.boot, &parts[0])?,
        root: open_slot("root", &inputs.root, &parts[1])?,
        swap: open_slot("swap", &inputs.swap, &parts[2])?,
    };
    check_root_entries(&read_list(&inputs.rootfs_list)?)?;
    read_layout(&inputs.data_layout)?;
    Ok(slots)
}

/// Open and lock `image`, creating it empty when it does not exist.
/// Returns the lock and whether this call created the file.
///
/// A creator locks the descriptor it created, never a reopened path, and a
/// failed lock never unlinks anything: when another builder locked the new
/// inode first, the file is theirs.
fn open_locked(image: &Path) -> io::Result<(ImageLock, bool)> {
    open_locked_with(image, || {})
}

/// [`open_locked`] with a hook between the exclusive create and the lock
/// (tests start the second builder there).
pub(crate) fn open_locked_with(
    image: &Path,
    after_create: impl FnOnce(),
) -> io::Result<(ImageLock, bool)> {
    match OpenOptions::new()
        .read(true)
        .write(true)
        .create_new(true)
        .open(image)
    {
        Ok(file) => {
            after_create();
            lock_open_file(file, image).map(|lock| (lock, true))
        }
        Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {
            lock_image(image).map(|lock| (lock, false))
        }
        Err(e) => Err(e),
    }
}

/// Write `slots` (partition, source handle, validated length) into `file`; for
/// an update each range is punched first so stale bytes are zeroed.
pub(crate) fn write_slots(
    file: &File,
    slots: &[(Partition, &Slot)],
    punch_first: bool,
) -> io::Result<()> {
    for (part, source) in slots {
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

/// Validate the inputs, probe p4 for an update, build p4 when the plan needs it, and write.
fn write_locked(
    parts: &[Partition; 4],
    lock: &ImageLock,
    plan: &Plan,
    size: u64,
    inputs: &Inputs,
    make_data: impl FnOnce() -> io::Result<PathBuf>,
    warn: &mut dyn FnMut(&str),
) -> io::Result<Outcome> {
    let file = lock.file();
    let slots = validate_inputs(parts, inputs)?;
    probe_for_update(parts, lock, plan, &inputs.data_label, warn)?;
    match plan {
        Plan::Update => {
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
            file.sync_all()?;
            Ok(Outcome::Updated)
        }
        Plan::Create | Plan::Reset => {
            let data_path = make_data()?;
            let data = open_slot("data", &data_path, &parts[3])?;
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

/// Remove an image this call created when the run failed, but only while the
/// path still names the inode this call locked.
fn undo_create(lock: &ImageLock, created: bool) {
    if created {
        let _ = lock.unlink_if_still_named();
    }
}

/// Install the prepared inputs into `image` as described in the module docs,
/// against an explicit partition table, reporting warnings through `warn`.
///
/// Fixed order: lock → read the existing MBR and length → [`decide_with`] →
/// validate every input and list → for an update, probe and check p4 → for a
/// create or reset, build the data partition → write. An update writes
/// p1–p3 only: the write loop never receives p4.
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
    let (lock, created) = open_locked(image)?;
    let result = plan_locked(parts, &lock, size, reset, created)
        .and_then(|plan| write_locked(parts, &lock, &plan, size, inputs, make_data, warn));
    if result.is_err() {
        undo_create(&lock, created);
    }
    result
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
        }
    }
}

/// Build every slot image next to the image and install them.
///
/// The image lock is taken first and held to the end, so a refusal (a held
/// lock or a foreign partition table) costs no build; the lists and boot
/// inputs are validated before p4 is probed. The slot
/// images are temporary files beside the image, never in `/tmp`.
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
    ext4::check_tools()?;
    let work_dir = args
        .image
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    fs::create_dir_all(work_dir)?;
    let (lock, created) = open_locked(&args.image)?;
    let result = (|| {
        let plan = plan_locked(parts, &lock, size, args.reset, created)?;
        build_and_write(args, parts, size, journal_mib, work_dir, &lock, &plan, warn)
    })();
    if result.is_err() {
        undo_create(&lock, created);
    }
    result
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
) -> io::Result<Outcome> {
    let root_entries = read_list(&args.rootfs_list)?;
    check_root_entries(&root_entries)?;
    let data_layout = read_layout(&args.data_layout)?;
    if !args.boot_files.iter().any(|(n, _)| n == "generation") {
        return Err(invalid(
            "boot inputs must include generation=PATH (the selected kernel's generation file)",
        ));
    }
    let work = tempfile::Builder::new()
        .prefix(".hatos-image-")
        .tempdir_in(work_dir)?;
    let boot = work.path().join("boot.img");
    let root = work.path().join("root.img");
    let swap = work.path().join("swap.img");
    fat::write_fat32(&boot, parts[0].len(), "HATOS-BOOT", &args.boot_files)?;
    ext4::make_ext4(
        &root_entries,
        &root,
        parts[1].len(),
        "hatos-root",
        journal_mib,
    )?;
    {
        let file = File::create(&swap)?;
        file.set_len(parts[2].len())?;
        debug_assert_eq!(parts[2].kind, PartKind::LinuxSwap);
        file.write_all_at(
            &swap_header(parts[2].len(), "hatos-swap", random::<16>()),
            0,
        )?;
    }
    let data_entries: Vec<_> = data_layout.dirs;
    let inputs = Inputs {
        boot_files: args.boot_files.clone(),
        boot,
        root,
        swap,
        rootfs_list: args.rootfs_list.clone(),
        data_layout: args.data_layout.clone(),
        data_label: args.data_label.clone(),
    };
    let data_path = work.path().join("data.img");
    let label = args.data_label.clone();
    let p4_len = parts[3].len();
    let make_data = move || {
        debug_assert!(data_entries.iter().all(|e| e.kind == EntryKind::Dir));
        ext4::make_ext4(&data_entries, &data_path, p4_len, &label, journal_mib)?;
        Ok(data_path)
    };
    write_locked(parts, lock, plan, size, &inputs, make_data, warn)
}
