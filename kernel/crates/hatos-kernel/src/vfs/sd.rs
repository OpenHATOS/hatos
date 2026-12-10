//! Synthetic block nodes and sysfs entries backed by the SDHOST device.

use super::{
    Arc, DirBacking, DirEntry, FileObject, OpenFile, Stat, String, Vec, d_type, errno, file_mode,
    open_flags, synthetic_stat,
};
use crate::{
    drivers::{sdhost, watchdog},
    sched,
};
use core::sync::atomic::{AtomicBool, AtomicU8, Ordering};
use kernel_core::mount::Loc;
use kernel_core::procfs::{self, MMC_MAJOR, MMC_NAMES};
use kernel_core::update::{self, Slot};

static RUNNING_SLOT: AtomicU8 = AtomicU8::new(0);
static AB2_BOOT: AtomicBool = AtomicBool::new(false);
static AB2_TRIAL: AtomicBool = AtomicBool::new(false);

/// Record the running slot from `hatos.root=LABEL=hatos-root-<a|b>`.
pub(super) fn note_cmdline(cmdline: &str) {
    let value = match update::running_slot(cmdline) {
        Some(Slot::A) => 1,
        Some(Slot::B) => 2,
        None => 0,
    };
    RUNNING_SLOT.store(value, Ordering::Release);
    AB2_BOOT.store(
        cmdline
            .split_whitespace()
            .any(|arg| arg == "hatos.layout=ab2"),
        Ordering::Release,
    );
    AB2_TRIAL.store(
        cmdline
            .split_whitespace()
            .any(|arg| arg == "hatos.firmware_trial=1"),
        Ordering::Release,
    );
}

fn running_slot() -> Option<Slot> {
    match RUNNING_SLOT.load(Ordering::Acquire) {
        1 => Some(Slot::A),
        2 => Some(Slot::B),
        _ => None,
    }
}

const DEV_INO_BASE: u64 = 32;

pub(super) fn node_minor(path: &str) -> Option<u8> {
    procfs::mmc_minor(path.strip_prefix('/')?)
}

pub(super) fn dev_entries() -> impl Iterator<Item = DirEntry> {
    MMC_NAMES
        .into_iter()
        .zip(sdhost::geometries())
        .enumerate()
        .filter_map(|(minor, (name, size))| {
            size.map(|_| DirEntry {
                ino: DEV_INO_BASE + minor as u64,
                name: name.into(),
                kind: d_type::DT_BLK,
            })
        })
}

pub(super) fn stat_device(minor: u8) -> Result<Stat, i64> {
    sdhost::geometry(minor).ok_or(-errno::ENOENT)?;
    let mut stat = synthetic_stat(
        DEV_INO_BASE + u64::from(minor),
        5,
        file_mode::S_IFBLK | 0o600,
        0,
    );
    stat.st_rdev = procfs::makedev(MMC_MAJOR, u32::from(minor));
    Ok(stat)
}

pub(super) fn open_device(minor: u8, flags: u32) -> Result<Arc<OpenFile>, i64> {
    stat_device(minor)?;
    let euid = sched::current_cred().euid;
    let writable = flags & open_flags::O_ACCMODE != open_flags::O_RDONLY;
    if euid != 0 {
        return Err(-errno::EACCES);
    }
    if flags & open_flags::O_DIRECTORY != 0 {
        return Err(-errno::ENOTDIR);
    }
    // A mounted partition is EBUSY and a mount fails while an updater owns it.
    let claim = if writable {
        if sdhost::has_firmware_banks() {
            let confirmed = if AB2_BOOT.load(Ordering::Acquire)
                && (!AB2_TRIAL.load(Ordering::Acquire) || watchdog::trial_disarmed())
            {
                running_slot()
            } else {
                None
            };
            update::ab2_slot_write_decision(minor, euid, confirmed, false)?;
        } else if AB2_BOOT.load(Ordering::Acquire) {
            return Err(-errno::EACCES);
        } else {
            update::slot_write_decision(minor, euid, running_slot(), false)?;
        }
        Some(sdhost::claim_partition(minor)?)
    } else {
        None
    };
    Ok(OpenFile::new(
        FileObject::SdBlock {
            minor,
            offset: 0,
            claim,
        },
        flags,
    ))
}

pub(super) fn partitions_text() -> String {
    procfs::partitions_text(sdhost::geometries())
}

enum SysEntry {
    Directory(Vec<DirEntry>),
    Text(String),
}

fn sys_entry(sub: &str) -> Result<SysEntry, i64> {
    let prefix = "/class/block";
    if sub == prefix {
        let entries = dev_entries()
            .map(|mut entry| {
                entry.kind = d_type::DT_DIR;
                entry
            })
            .collect();
        return Ok(SysEntry::Directory(entries));
    }
    let path = sub.strip_prefix("/class/block/").ok_or(-errno::ENOENT)?;
    let (name, attr) = path.split_once('/').unwrap_or((path, ""));
    let minor = procfs::mmc_minor(name).ok_or(-errno::ENOENT)?;
    let sectors = sdhost::geometry(minor).ok_or(-errno::ENOENT)?;
    if attr.is_empty() {
        let entries = ["dev", "size", "partition"]
            .into_iter()
            .enumerate()
            .filter(|(_, name)| minor != 0 || *name != "partition")
            .map(|(index, name)| DirEntry {
                ino: 50 + index as u64,
                name: name.into(),
                kind: d_type::DT_REG,
            })
            .collect();
        return Ok(SysEntry::Directory(entries));
    }
    procfs::sys_block_text(minor, sectors, attr)
        .map(SysEntry::Text)
        .ok_or(-errno::ENOENT)
}

impl SysEntry {
    fn stat(&self) -> Stat {
        match self {
            Self::Directory(_) => synthetic_stat(32, 4, file_mode::S_IFDIR | 0o555, 0),
            Self::Text(text) => synthetic_stat(50, 4, file_mode::S_IFREG | 0o444, text.len()),
        }
    }
}

pub(super) fn is_sys_path(sub: &str) -> bool {
    sub == "/class/block" || sub.starts_with("/class/block/")
}

pub(super) fn stat_sys(sub: &str) -> Result<Stat, i64> {
    Ok(sys_entry(sub)?.stat())
}

pub(super) fn open_sys(sub: &str, location: &Loc, flags: u32) -> Result<Arc<OpenFile>, i64> {
    let entry = sys_entry(sub)?;
    let stat = entry.stat();
    let file = match entry {
        SysEntry::Text(text) => {
            if flags & open_flags::O_DIRECTORY != 0 {
                return Err(-errno::ENOTDIR);
            }
            FileObject::SyntheticFile {
                data: text.into_bytes(),
                offset: 0,
                stat,
            }
        }
        SysEntry::Directory(entries) => {
            let mut listing = Vec::from([
                DirEntry {
                    ino: 32,
                    name: ".".into(),
                    kind: d_type::DT_DIR,
                },
                DirEntry {
                    ino: 32,
                    name: "..".into(),
                    kind: d_type::DT_DIR,
                },
            ]);
            listing.extend(entries);
            FileObject::Dir {
                entries: listing,
                index: 0,
                stat,
                location: location.clone(),
                backing: DirBacking::Synthetic,
            }
        }
    };
    Ok(OpenFile::new(file, flags))
}
