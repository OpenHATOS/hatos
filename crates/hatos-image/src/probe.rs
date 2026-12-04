//! Identity checks for the data partition (p4) and the boot generation (p1).

use std::{fmt, fs::File, io, os::unix::fs::FileExt};

use hatos_fsprobe::{Ext4Super, ProbeError, ReadAt, ext4_journal_super};

use crate::{
    fat::read_fat_file,
    mbr::{Partition, decode_mbr},
};

/// The label every HATOS data partition carries.
pub const DATA_LABEL: &str = "hatos-data";

/// ext4 `s_state` bits.
const STATE_CLEAN: u16 = 1;
const STATE_ERROR: u16 = 2;

/// Allowed feature bits of the shared HATOS ext4 format (plus `recover`).
const COMPAT_ALLOWED: u32 = 0x4 | 0x8;
const INCOMPAT_ALLOWED: u32 = 0x2 | 0x4 | 0x40 | 0x200;
const INCOMPAT_REQUIRED: u32 = 0x2 | 0x40;
const RO_COMPAT_ALLOWED: u32 = 0x1 | 0x2 | 0x8 | 0x20 | 0x40 | 0x400;
/// `metadata_csum`: without it `Ext4Super::checksum_ok` is vacuously true, so
/// the superblock checksum gate would pass an unchecked volume.
const RO_COMPAT_REQUIRED: u32 = 0x400;
/// Journal incompat bits the replay policy accepts: `revoke` and `csum_v3`.
const JOURNAL_ALLOWED: u32 = 0x1 | 0x10;
/// Journal compat `checksum` (v1 crc32 commit checksums): refused, as in the shared replay policy.
const JOURNAL_COMPAT_CHECKSUM: u32 = 0x1;

/// What the volume says about its last unmount.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VolumeState {
    /// Cleanly unmounted.
    Clean,
    /// A journal is outstanding (`recover` set) or the volume was not unmounted.
    NeedsRecovery,
    /// Errors are recorded (`ERROR_FS`).
    Errors,
}

/// The identity of a data partition.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DataIdentity {
    /// Volume label.
    pub label: String,
    /// Block count.
    pub blocks: u64,
    /// Block size in bytes.
    pub block_size: u32,
    /// Feature and journal masks.
    pub masks: Masks,
    /// Recorded state.
    pub state: VolumeState,
}

/// Feature masks of an ext4 volume.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Masks {
    /// `s_feature_compat`.
    pub compat: u32,
    /// `s_feature_incompat`.
    pub incompat: u32,
    /// `s_feature_ro_compat`.
    pub ro_compat: u32,
    /// The journal superblock's compat mask.
    pub journal_compat: u32,
    /// The journal superblock's incompat mask.
    pub journal_incompat: u32,
}

/// A reason `install` must stop before writing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Refusal(pub String);

/// A condition `install` reports and then proceeds past.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Warning(pub String);

impl fmt::Display for Refusal {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl fmt::Display for Warning {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for Refusal {}

/// A partition's bytes as a [`ReadAt`] device.
pub struct PartReader<'a> {
    /// The image.
    pub file: &'a File,
    /// The partition start in bytes.
    pub offset: u64,
    /// The partition length in bytes.
    pub len: u64,
}

impl ReadAt for PartReader<'_> {
    fn read_exact_at_offset(&mut self, buf: &mut [u8], offset: u64) -> io::Result<()> {
        if offset
            .checked_add(buf.len() as u64)
            .is_none_or(|end| end > self.len)
        {
            return Err(io::Error::from(io::ErrorKind::UnexpectedEof));
        }
        // HATOS: the absolute range must be representable too.
        let at = self
            .offset
            .checked_add(offset)
            .filter(|at| at.checked_add(buf.len() as u64).is_some())
            .ok_or_else(|| {
                io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "partition range lies beyond the largest file offset",
                )
            })?;
        self.file.read_exact_at(buf, at)
    }
}

fn data_error(message: String) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message)
}

/// Read p4's identity through `hatos-fsprobe`.
///
/// # Errors
/// An unreadable partition, a non-ext4 volume (the message names `just
/// sd-reset`), or a bad superblock or journal checksum (the message names
/// `just sd-fsck`).
pub fn probe_data(image: &File, p4: &Partition) -> io::Result<DataIdentity> {
    let mut dev = PartReader {
        file: image,
        offset: p4.offset(),
        len: p4.len(),
    };
    let mut raw = [0_u8; 1024];
    dev.read_exact_at_offset(&mut raw, 1024)?;
    let sb = Ext4Super::parse(&raw).map_err(|e| match e {
        ProbeError::Io(e) => e,
        // HATOS: a damaged primary superblock looks like a foreign volume; a
        // backup superblock may still be intact, so repair comes first.
        other => data_error(format!(
            "HATOS data partition's primary superblock is unreadable or it is not a HATOS ext4 volume ({other}); `just sd-fsck` can try the backup superblocks; if it was never a HATOS volume, `just sd-reset` rebuilds it and erases /home, /var, /usr/local and /etc/local"
        )),
    })?;
    if !sb.checksum_ok {
        return Err(data_error(
            "HATOS data partition has a bad superblock checksum; run `just sd-fsck` to repair it"
                .to_owned(),
        ));
    }
    let journal = ext4_journal_super(&mut dev, &sb).map_err(|e| match e {
        ProbeError::Io(e) => e,
        ProbeError::Checksum(m) => data_error(format!(
            "HATOS data partition: {m}; run `just sd-fsck` to repair it"
        )),
        other => data_error(format!(
            "HATOS data partition journal is unreadable ({other}); run `just sd-fsck`"
        )),
    })?;
    let state = if sb.state & STATE_ERROR != 0 {
        VolumeState::Errors
    } else if sb.state & STATE_CLEAN == 0 || sb.incompat & 0x4 != 0 {
        VolumeState::NeedsRecovery
    } else {
        VolumeState::Clean
    };
    Ok(DataIdentity {
        label: sb.label,
        blocks: sb.blocks,
        block_size: sb.block_size,
        masks: Masks {
            compat: sb.compat,
            incompat: sb.incompat,
            ro_compat: sb.ro_compat,
            journal_compat: journal.compat,
            journal_incompat: journal.incompat,
        },
        state,
    })
}

fn bit_names(bits: u32, table: &[(u32, &str)]) -> String {
    let named: Vec<String> = (0..32)
        .map(|i| 1_u32 << i)
        .filter(|bit| bits & bit != 0)
        .map(|bit| {
            table
                .iter()
                .find(|(b, _)| *b == bit)
                .map_or_else(|| format!("0x{bit:x}"), |(_, n)| (*n).to_owned())
        })
        .collect();
    named.join(", ")
}

const COMPAT_NAMES: [(u32, &str); 8] = [
    (0x1, "dir_prealloc"),
    (0x2, "imagic_inodes"),
    (0x10, "resize_inode"),
    (0x20, "dir_index"),
    (0x200, "sparse_super2"),
    (0x400, "fast_commit"),
    (0x800, "stable_inodes"),
    (0x1000, "orphan_file"),
];
const INCOMPAT_NAMES: [(u32, &str); 16] = [
    (0x1, "compression"),
    (0x2, "filetype"),
    (0x8, "journal_dev"),
    (0x10, "meta_bg"),
    (0x40, "extents"),
    (0x80, "64bit"),
    (0x100, "mmp"),
    (0x200, "flex_bg"),
    (0x400, "ea_inode"),
    (0x1000, "dirdata"),
    (0x2000, "csum_seed"),
    (0x4000, "largedir"),
    (0x8000, "inline_data"),
    (0x10000, "encrypt"),
    (0x20000, "casefold"),
    (0x4, "recover"),
];
const RO_COMPAT_NAMES: [(u32, &str); 11] = [
    (0x4, "btree_dir"),
    (0x10, "gdt_csum"),
    (0x80, "has_snapshot"),
    (0x100, "quota"),
    (0x200, "bigalloc"),
    (0x800, "replica"),
    (0x1000, "readonly"),
    (0x2000, "project"),
    (0x4000, "shared_blocks"),
    (0x8000, "verity"),
    (0x10000, "orphan_present"),
];
const JOURNAL_NAMES: [(u32, &str); 4] = [
    (0x2, "64bit"),
    (0x4, "async_commit"),
    (0x8, "csum_v2"),
    (0x20, "fast_commit"),
];

/// Decide whether `id` may be kept by an update, for a data partition labelled `label`.
///
/// # Errors
/// A [`Refusal`] for a foreign label, a block size other than 4096, a volume
/// larger than `p4`, a feature outside the shared format plus `recover`, a
/// journal incompat mask with a bit outside `revoke` and `csum_v3`, or the
/// journal compat `checksum` feature.
pub fn check_data_identity_for(
    id: &DataIdentity,
    p4: &Partition,
    label: &str,
) -> Result<Option<Warning>, Refusal> {
    let reset = "`just sd-reset` rebuilds the data partition and erases /home, /var, /usr/local and /etc/local";
    if id.label != label {
        return Err(Refusal(format!(
            "partition 4 holds a volume labelled {:?}, not {label:?}; {reset}",
            id.label
        )));
    }
    if id.block_size != 4096 {
        return Err(Refusal(format!(
            "HATOS data partition has block size {}, not 4096; {reset}",
            id.block_size
        )));
    }
    if id.blocks.saturating_mul(u64::from(id.block_size)) > p4.len() {
        return Err(Refusal(format!(
            "HATOS data partition volume ({} blocks) is larger than partition 4 ({} bytes); {reset}",
            id.blocks,
            p4.len()
        )));
    }
    let m = id.masks;
    if m.compat & !COMPAT_ALLOWED != 0 {
        return Err(Refusal(format!(
            "HATOS data partition uses unsupported compat features ({}); {reset}",
            bit_names(m.compat & !COMPAT_ALLOWED, &COMPAT_NAMES)
        )));
    }
    if m.incompat & !INCOMPAT_ALLOWED != 0 || m.incompat & INCOMPAT_REQUIRED != INCOMPAT_REQUIRED {
        let bad = (m.incompat & !INCOMPAT_ALLOWED) | (INCOMPAT_REQUIRED & !m.incompat);
        return Err(Refusal(format!(
            "HATOS data partition has unsupported incompat features ({}); {reset}",
            bit_names(bad, &INCOMPAT_NAMES)
        )));
    }
    if m.ro_compat & !RO_COMPAT_ALLOWED != 0 {
        return Err(Refusal(format!(
            "HATOS data partition uses unsupported ro_compat features ({}); {reset}",
            bit_names(m.ro_compat & !RO_COMPAT_ALLOWED, &RO_COMPAT_NAMES)
        )));
    }
    if m.ro_compat & RO_COMPAT_REQUIRED != RO_COMPAT_REQUIRED {
        return Err(Refusal(format!(
            "HATOS data partition lacks metadata_csum, so its superblock checksum cannot be verified; {reset}"
        )));
    }
    if m.journal_compat & JOURNAL_COMPAT_CHECKSUM != 0 {
        return Err(Refusal(format!(
            "HATOS data partition journal uses the journal compat feature checksum (v1), which is not replayed; {reset}"
        )));
    }
    if m.journal_incompat & !JOURNAL_ALLOWED != 0 {
        return Err(Refusal(format!(
            "HATOS data partition journal has unsupported incompat bits ({}); only revoke and csum_v3 are replayed; {reset}",
            bit_names(m.journal_incompat & !JOURNAL_ALLOWED, &JOURNAL_NAMES)
        )));
    }
    Ok(match id.state {
        VolumeState::Clean => None,
        VolumeState::NeedsRecovery => {
            Some(Warning("HATOS data partition has a pending journal; it is replayed at the next boot".to_owned()))
        }
        VolumeState::Errors => Some(Warning(
            "HATOS data partition has errors recorded; run `just sd-fsck` (it is not mounted read/write until repaired)"
                .to_owned(),
        )),
    })
}

/// [`check_data_identity_for`] with the standard `hatos-data` label.
///
/// # Errors
/// As [`check_data_identity_for`].
pub fn check_data_identity(id: &DataIdentity, p4: &Partition) -> Result<Option<Warning>, Refusal> {
    check_data_identity_for(id, p4, DATA_LABEL)
}

/// Read p1's `generation` file. Touches only the MBR and p1's FAT volume and
/// never opens or parses p4, so it works when [`probe_data`] fails.
///
/// # Errors
/// An unreadable MBR, no HATOS table, or no `generation` file.
pub fn read_generation(image: &File, p1: &Partition) -> io::Result<String> {
    let bytes = read_fat_file(image, p1.offset(), p1.len(), "generation")
        .map_err(|e| io::Error::new(e.kind(), format!("cannot read p1 generation: {e}")))?;
    Ok(String::from_utf8_lossy(&bytes).trim().to_owned())
}

/// Locate p1 through the image's own MBR, then [`read_generation`].
///
/// # Errors
/// As [`read_generation`], or an image without a HATOS partition table.
pub fn read_generation_of(image: &File) -> io::Result<String> {
    let mut sector = [0_u8; 512];
    image.read_exact_at(&mut sector, 0)?;
    let parts = decode_mbr(&sector)
        .ok_or_else(|| data_error("image has no HATOS partition table".to_owned()))?;
    read_generation(image, &parts[0])
}
