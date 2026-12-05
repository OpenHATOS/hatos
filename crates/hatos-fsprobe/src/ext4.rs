//! ext4 primary superblock and journal superblock probes.

use crate::{ProbeError, crc32c, label_string, le16, le32};
#[cfg(feature = "std")]
use crate::{ReadAt, be32};
use alloc::string::String;

const MAGIC: u16 = 0xef53;
const RO_COMPAT_METADATA_CSUM: u32 = 0x400;
const INCOMPAT_64BIT: u32 = 0x80;
#[cfg(feature = "std")]
const JOURNAL_INODE: u32 = 8;
#[cfg(feature = "std")]
const JBD2_MAGIC: u32 = 0xc03b_3998;
#[cfg(feature = "std")]
const JBD2_INCOMPAT_CSUM_V2: u32 = 0x8;
#[cfg(feature = "std")]
const JBD2_INCOMPAT_CSUM_V3: u32 = 0x10;

/// The fields of an ext4 primary superblock that HATOS reads.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Ext4Super {
    /// Volume label (`s_volume_name`).
    pub label: String,
    /// Volume UUID (`s_uuid`).
    pub uuid: [u8; 16],
    /// Block count (`s_blocks_count`, 64-bit when the feature is set).
    pub blocks: u64,
    /// Block size in bytes.
    pub block_size: u32,
    /// `s_state`: bit 0 cleanly unmounted, bit 1 errors recorded.
    pub state: u16,
    /// `s_feature_compat`.
    pub compat: u32,
    /// `s_feature_incompat`.
    pub incompat: u32,
    /// `s_feature_ro_compat`.
    pub ro_compat: u32,
    /// True when the `metadata_csum` checksum matches (or the feature is absent).
    pub checksum_ok: bool,
    /// `s_first_data_block`.
    pub first_data_block: u32,
    /// `s_blocks_per_group`.
    pub blocks_per_group: u32,
    /// `s_inodes_per_group`.
    pub inodes_per_group: u32,
    /// `s_inode_size`.
    pub inode_size: u16,
    /// `s_desc_size` (32 when the `64bit` feature is absent).
    pub desc_size: u16,
    /// `s_journal_inum`.
    pub journal_inum: u32,
}

impl Ext4Super {
    /// Parse the 1024-byte primary superblock (bytes 1024..2048 of the partition).
    ///
    /// A failing `metadata_csum` checksum is reported through `checksum_ok`,
    /// not as an error, so callers can tell a torn superblock from a foreign volume.
    ///
    /// # Errors
    /// [`ProbeError::BadSignature`] without the ext4 magic, [`ProbeError::Corrupt`]
    /// for an impossible block size or group geometry.
    pub fn parse(sb: &[u8; 1024]) -> Result<Self, ProbeError> {
        if le16(sb, 0x38) != MAGIC {
            return Err(ProbeError::BadSignature(
                "ext4: missing superblock magic 0xEF53",
            ));
        }
        let log = le32(sb, 0x18);
        if log > 6 {
            return Err(ProbeError::Corrupt("ext4: impossible block size"));
        }
        let incompat = le32(sb, 0x60);
        let ro_compat = le32(sb, 0x64);
        let lo = u64::from(le32(sb, 0x04));
        let hi = if incompat & INCOMPAT_64BIT != 0 {
            u64::from(le32(sb, 0x150))
        } else {
            0
        };
        let checksum_ok = ro_compat & RO_COMPAT_METADATA_CSUM == 0
            || crc32c(0, &sb[..0x3fc]) ^ 0xffff_ffff == le32(sb, 0x3fc);
        let desc_size = if incompat & INCOMPAT_64BIT != 0 {
            le16(sb, 0xfe)
        } else {
            32
        };
        let mut uuid = [0; 16];
        uuid.copy_from_slice(&sb[0x68..0x78]);
        Ok(Self {
            label: label_string(&sb[0x78..0x88]),
            uuid,
            blocks: lo | hi << 32,
            block_size: 1024 << log,
            state: le16(sb, 0x3a),
            compat: le32(sb, 0x5c),
            incompat,
            ro_compat,
            checksum_ok,
            first_data_block: le32(sb, 0x14),
            blocks_per_group: le32(sb, 0x20),
            inodes_per_group: le32(sb, 0x28),
            inode_size: le16(sb, 0x58),
            desc_size,
            journal_inum: le32(sb, 0xe0),
        })
    }
}

/// Recompute the `metadata_csum` checksum of a primary superblock in place.
///
/// Used by tools that edit a superblock (`hatos-image corrupt-for-test`).
pub fn seal_superblock(sb: &mut [u8; 1024]) {
    let sum = crc32c(0, &sb[..0x3fc]) ^ 0xffff_ffff;
    sb[0x3fc..].copy_from_slice(&sum.to_le_bytes());
}

/// The fields of the internal journal's superblock that HATOS reads (both
/// big-endian on disk).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg(feature = "std")]
pub struct Jbd2Super {
    /// `s_feature_compat` (bit `0x1` is the v1 crc32 `checksum` feature).
    pub compat: u32,
    /// `s_feature_incompat`.
    pub incompat: u32,
    /// `s_start`: the first block of the log, 0 when the journal is empty.
    pub start: u32,
}

/// Read the internal journal's superblock `s_feature_incompat` (a big-endian
/// field) by following inode 8's first extent from the group descriptor table.
///
/// # Errors
/// As [`ext4_journal_super`].
#[cfg(feature = "std")]
pub fn ext4_journal_incompat(dev: &mut impl ReadAt, sb: &Ext4Super) -> Result<u32, ProbeError> {
    ext4_journal_super(dev, sb).map(|j| j.incompat)
}

/// Read the internal journal's superblock by following inode 8's first extent
/// from the group descriptor table.
///
/// # Errors
/// Any [`ProbeError`]: unreadable device, a journal that is not inode 8, an
/// extent tree deeper than one level, or a bad journal superblock magic or
/// checksum.
#[cfg(feature = "std")]
pub fn ext4_journal_super(dev: &mut impl ReadAt, sb: &Ext4Super) -> Result<Jbd2Super, ProbeError> {
    if sb.journal_inum != JOURNAL_INODE {
        return Err(ProbeError::Unsupported(
            "ext4: journal is not the internal inode 8",
        ));
    }
    if sb.inodes_per_group == 0 || sb.inode_size < 128 || sb.desc_size < 32 {
        return Err(ProbeError::Corrupt(
            "ext4: impossible inode or descriptor geometry",
        ));
    }
    let bs = u64::from(sb.block_size);
    // Inode 8 is in group 0; the group descriptor table follows the superblock block.
    let gdt = (u64::from(sb.first_data_block) + 1) * bs;
    let mut gd = [0_u8; 32];
    dev.read_exact_at_offset(&mut gd, gdt)?;
    let inode_table = u64::from(le32(&gd, 8));
    let at = inode_table * bs + u64::from(JOURNAL_INODE - 1) * u64::from(sb.inode_size);
    let mut inode = [0_u8; 128];
    dev.read_exact_at_offset(&mut inode, at)?;
    let iblock = &inode[0x28..0x28 + 60];
    if le16(iblock, 0) != 0xf30a {
        return Err(ProbeError::Unsupported(
            "ext4: journal inode does not use extents",
        ));
    }
    if le16(iblock, 2) == 0 || le16(iblock, 6) != 0 {
        return Err(ProbeError::Unsupported(
            "ext4: journal extent tree is empty or deeper than one level",
        ));
    }
    let start = u64::from(le32(iblock, 20)) | u64::from(le16(iblock, 18)) << 32;
    let mut jsb = [0_u8; 1024];
    dev.read_exact_at_offset(&mut jsb, start * bs)?;
    if be32(&jsb, 0) != JBD2_MAGIC {
        return Err(ProbeError::BadSignature(
            "ext4: journal superblock magic missing",
        ));
    }
    let blocktype = be32(&jsb, 4);
    if blocktype != 3 && blocktype != 4 {
        return Err(ProbeError::Corrupt(
            "ext4: journal superblock has the wrong block type",
        ));
    }
    let incompat = be32(&jsb, 0x28);
    if incompat & (JBD2_INCOMPAT_CSUM_V2 | JBD2_INCOMPAT_CSUM_V3) != 0 {
        let mut copy = jsb;
        copy[0xfc..0x100].fill(0);
        if crc32c(0, &copy) ^ 0xffff_ffff != be32(&jsb, 0xfc) {
            return Err(ProbeError::Checksum(
                "ext4: journal superblock checksum mismatch",
            ));
        }
    }
    Ok(Jbd2Super {
        compat: be32(&jsb, 0x24),
        incompat,
        start: be32(&jsb, 0x1c),
    })
}

/// Recompute the checksum of a journal superblock (`csum_v2`/`csum_v3`) in place.
#[cfg(feature = "std")]
pub fn seal_journal_superblock(jsb: &mut [u8; 1024]) {
    jsb[0xfc..0x100].fill(0);
    let sum = crc32c(0, jsb) ^ 0xffff_ffff;
    jsb[0xfc..0x100].copy_from_slice(&sum.to_be_bytes());
}
