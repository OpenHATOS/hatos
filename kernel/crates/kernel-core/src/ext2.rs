//! Pure-Rust `#![no_std]` read/write `ext2` filesystem (`EXT2_SUPER_MAGIC = 0xef53`) over [`BlockDevice`].
//!
//! Supports 1024-, 2048-, and 4096-byte blocks, 12 direct blocks plus single-, double-, and
//! triple-indirect blocks per file/directory, POSIX ownership/permissions, symlinks,
//! directory CRUD, and persistent writes back to the underlying block device.

#![expect(
    clippy::cast_possible_truncation,
    reason = "ext2 blocks, inodes, and directory record lengths fit on-disk 16/32-bit fields"
)]
#![expect(
    clippy::cast_possible_wrap,
    reason = "ext2 block size is <= 4096 and fits i32 st_blksize"
)]

extern crate alloc;

use crate::{
    abi::{Stat, StatFs, d_type, errno, file_mode},
    block::{BlockDevice, MbrPartition, SECTOR_SIZE, parse_mbr},
    fat32::FatDirEntry,
};
use alloc::{
    string::{String, ToString},
    vec,
    vec::Vec,
};

/// Linux `EXT2_SUPER_MAGIC` (`statfs()`).
pub const EXT2_SUPER_MAGIC: u64 = 0xef53;
const EXT2_ROOT_INO: u32 = 2;
const EXT2_FIRST_INO: u32 = 11;
const EXT2_INODE_SIZE: usize = 128;
const EXT2_LINK_MAX: u16 = 32_000;

const EXT2_INDEX_FL: u32 = 0x1000;
const SUPERBLOCK_SIZE: usize = 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LegacyRefusal {
    HasJournal,
    Incompat(u32),
    RoCompat(u32),
}

impl core::fmt::Display for LegacyRefusal {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        let name = match *self {
            Self::HasJournal => "has_journal",
            Self::Incompat(0x1) => "compression",
            Self::Incompat(0x4) => "recover",
            Self::Incompat(0x8) => "journal_dev",
            Self::Incompat(0x10) => "meta_bg",
            Self::Incompat(0x40) => "extents",
            Self::Incompat(0x80) => "64bit",
            Self::Incompat(0x100) => "mmp",
            Self::Incompat(0x200) => "flex_bg",
            Self::Incompat(0x400) => "ea_inode",
            Self::Incompat(0x1000) => "dirdata",
            Self::Incompat(0x2000) => "csum_seed",
            Self::Incompat(0x4000) => "large_dir",
            Self::Incompat(0x8000) => "inline_data",
            Self::Incompat(0x10000) => "encrypt",
            Self::Incompat(0x20000) => "casefold",
            Self::RoCompat(0x4) => "btree_dir",
            Self::RoCompat(0x8) => "huge_file",
            Self::RoCompat(0x10) => "gdt_csum",
            Self::RoCompat(0x20) => "dir_nlink",
            Self::RoCompat(0x40) => "extra_isize",
            Self::RoCompat(0x100) => "quota",
            Self::RoCompat(0x200) => "bigalloc",
            Self::RoCompat(0x400) => "metadata_csum",
            Self::RoCompat(0x1000) => "readonly",
            Self::RoCompat(0x2000) => "project",
            Self::RoCompat(0x8000) => "verity",
            Self::RoCompat(0x10000) => "orphan_present",
            Self::Incompat(bit) => return write!(f, "incompat:0x{bit:x}"),
            Self::RoCompat(bit) => return write!(f, "ro_compat:0x{bit:x}"),
        };
        f.write_str(name)
    }
}

/// Report the first feature that the legacy writer cannot safely handle.
///
/// # Errors
/// Returns the unsupported feature. The caller must separately check the magic.
pub fn check_legacy_features(raw_sb: &[u8; SUPERBLOCK_SIZE]) -> Result<(), LegacyRefusal> {
    let word =
        |offset| u32::from_le_bytes(raw_sb[offset..offset + 4].try_into().unwrap_or_default());
    if word(0x4c) == 0 {
        return Ok(());
    }
    if word(0x5c) & 0x4 != 0 {
        return Err(LegacyRefusal::HasJournal);
    }
    let incompat = word(0x60) & !0x2; // filetype
    if incompat != 0 {
        return Err(LegacyRefusal::Incompat(1 << incompat.trailing_zeros()));
    }
    let ro_compat = word(0x64) & !0x3; // sparse_super and large_file
    if ro_compat != 0 {
        return Err(LegacyRefusal::RoCompat(1 << ro_compat.trailing_zeros()));
    }
    Ok(())
}

fn has_ext_magic(raw_sb: &[u8; SUPERBLOCK_SIZE]) -> bool {
    u64::from(u16::from_le_bytes([raw_sb[56], raw_sb[57]])) == EXT2_SUPER_MAGIC
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LegacyProbe {
    Candidate(MbrPartition),
    Refused(MbrPartition, LegacyRefusal),
    None,
}

/// Inspect the first Linux partition with an ext superblock on an MBR card.
pub fn probe_legacy_partition<D: BlockDevice>(dev: &mut D) -> LegacyProbe {
    let mut mbr = [0; SECTOR_SIZE];
    if dev.read_sector(0, &mut mbr).is_err() {
        return LegacyProbe::None;
    }
    for part in parse_mbr(&mbr) {
        if part.part_type != 0x83
            || part.sector_count < 4
            || part
                .start_lba
                .checked_add(3)
                .is_none_or(|last| u64::from(last) >= dev.sector_count())
        {
            continue;
        }
        let mut sb = [0; SUPERBLOCK_SIZE];
        if read_sectors(dev, part.start_lba, SUPERBLOCK_SIZE, &mut sb).is_ok() && has_ext_magic(&sb)
        {
            return match check_legacy_features(&sb) {
                Ok(()) => LegacyProbe::Candidate(part),
                Err(feature) => LegacyProbe::Refused(part, feature),
            };
        }
    }
    LegacyProbe::None
}

const FT_REG_FILE: u8 = 1;
const FT_DIR: u8 = 2;
const FT_FIFO: u8 = 5;
const FT_SYMLINK: u8 = 7;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum BlockPath {
    Direct(usize),
    Single(usize),
    Double(usize, usize),
    Triple(usize, usize, usize),
}

#[derive(Debug, Clone, Copy)]
enum IndirectLookup {
    Present(u32),
    Missing {
        attach: Option<(u32, usize)>,
        new_table_indices: [usize; 3],
        new_tables: usize,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum DirInsertSlot {
    Reuse {
        phys_blk: u32,
        offset: usize,
    },
    Split {
        phys_blk: u32,
        offset: usize,
        split_at: usize,
        rec_len: usize,
    },
    Append {
        logical_blk: usize,
        indirect_blocks: usize,
    },
}

impl DirInsertSlot {
    const fn blocks_needed(self) -> usize {
        match self {
            Self::Reuse { .. } | Self::Split { .. } => 0,
            Self::Append {
                indirect_blocks, ..
            } => 1 + indirect_blocks,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum AllocatedDirInsert {
    Reuse {
        phys_blk: u32,
        offset: usize,
    },
    Split {
        phys_blk: u32,
        offset: usize,
        split_at: usize,
        rec_len: usize,
    },
    Append {
        logical_blk: usize,
        indirect_blks: [u32; 3],
        indirect_count: usize,
        new_blk: u32,
    },
}

#[derive(Debug, Clone, Copy)]
struct Superblock {
    inodes_count: u32,
    blocks_count: u32,
    free_blocks_count: u32,
    free_inodes_count: u32,
    first_data_block: u32,
    block_size: usize,
    blocks_per_group: u32,
    inodes_per_group: u32,
    inode_size: usize,
    has_large_file: bool,
}

#[derive(Debug, Clone, Copy)]
struct GroupDesc {
    block_bitmap: u32,
    inode_bitmap: u32,
    inode_table: u32,
    free_blocks_count: u16,
    free_inodes_count: u16,
    used_dirs_count: u16,
}

#[derive(Debug, Clone, Copy, Default)]
struct Ext2Inode {
    mode: u16,
    uid: u16,
    size: u32,
    size_high: u32,
    gid: u16,
    links_count: u16,
    blocks_512: u32,
    flags: u32,
    direct: [u32; 12],
    indirect: u32,
    double_indirect: u32,
    triple_indirect: u32,
}

impl Ext2Inode {
    fn from_bytes(raw: &[u8]) -> Self {
        let mut direct = [0u32; 12];
        for (idx, slot) in direct.iter_mut().enumerate() {
            let off = 40 + idx * 4;
            *slot = u32::from_le_bytes(raw[off..off + 4].try_into().unwrap_or_default());
        }
        Self {
            mode: u16::from_le_bytes(raw[0..2].try_into().unwrap_or_default()),
            uid: u16::from_le_bytes(raw[2..4].try_into().unwrap_or_default()),
            size: u32::from_le_bytes(raw[4..8].try_into().unwrap_or_default()),
            size_high: u32::from_le_bytes(raw[108..112].try_into().unwrap_or_default()),
            gid: u16::from_le_bytes(raw[24..26].try_into().unwrap_or_default()),
            links_count: u16::from_le_bytes(raw[26..28].try_into().unwrap_or_default()),
            blocks_512: u32::from_le_bytes(raw[28..32].try_into().unwrap_or_default()),
            flags: u32::from_le_bytes(raw[32..36].try_into().unwrap_or_default()),
            direct,
            indirect: u32::from_le_bytes(raw[88..92].try_into().unwrap_or_default()),
            double_indirect: u32::from_le_bytes(raw[92..96].try_into().unwrap_or_default()),
            triple_indirect: u32::from_le_bytes(raw[96..100].try_into().unwrap_or_default()),
        }
    }

    fn write_to(&self, raw: &mut [u8]) {
        raw[0..2].copy_from_slice(&self.mode.to_le_bytes());
        raw[2..4].copy_from_slice(&self.uid.to_le_bytes());
        raw[4..8].copy_from_slice(&self.size.to_le_bytes());
        raw[24..26].copy_from_slice(&self.gid.to_le_bytes());
        raw[26..28].copy_from_slice(&self.links_count.to_le_bytes());
        raw[28..32].copy_from_slice(&self.blocks_512.to_le_bytes());
        raw[32..36].copy_from_slice(&self.flags.to_le_bytes());
        for (idx, val) in self.direct.iter().enumerate() {
            let off = 40 + idx * 4;
            raw[off..off + 4].copy_from_slice(&val.to_le_bytes());
        }
        raw[88..92].copy_from_slice(&self.indirect.to_le_bytes());
        raw[92..96].copy_from_slice(&self.double_indirect.to_le_bytes());
        raw[96..100].copy_from_slice(&self.triple_indirect.to_le_bytes());
        if !self.is_dir() {
            raw[108..112].copy_from_slice(&self.size_high.to_le_bytes());
        }
    }

    fn file_size(&self) -> u64 {
        if self.is_dir() {
            u64::from(self.size)
        } else {
            (u64::from(self.size_high) << 32) | u64::from(self.size)
        }
    }

    fn set_file_size(&mut self, len: u64) {
        self.size = len as u32;
        if !self.is_dir() {
            self.size_high = (len >> 32) as u32;
        }
    }

    fn is_dir(&self) -> bool {
        (u32::from(self.mode) & file_mode::S_IFMT) == file_mode::S_IFDIR
    }

    fn is_symlink(&self) -> bool {
        (u32::from(self.mode) & file_mode::S_IFMT) == file_mode::S_IFLNK
    }

    fn dir_entry_type(&self) -> u8 {
        match u32::from(self.mode) & file_mode::S_IFMT {
            file_mode::S_IFDIR => FT_DIR,
            file_mode::S_IFLNK => FT_SYMLINK,
            file_mode::S_IFIFO => FT_FIFO,
            _ => FT_REG_FILE,
        }
    }
}

/// Read-write `ext2` filesystem mounted inside a partition `[part_lba, part_lba + part_sectors)`.
pub struct Ext2Fs<D: BlockDevice> {
    dev: D,
    part_lba: u32,
    sb: Superblock,
    groups: Vec<GroupDesc>,
}

fn read_sectors<D: BlockDevice>(
    dev: &mut D,
    part_lba: u32,
    byte_off: usize,
    dst: &mut [u8],
) -> Result<(), i64> {
    let mut done = 0usize;
    let mut sec_buf = [0u8; SECTOR_SIZE];
    while done < dst.len() {
        let abs_byte = byte_off + done;
        let lba = part_lba + u32::try_from(abs_byte / SECTOR_SIZE).map_err(|_| -errno::EIO)?;
        let in_sec = abs_byte % SECTOR_SIZE;
        let take = (SECTOR_SIZE - in_sec).min(dst.len() - done);
        dev.read_sector(lba, &mut sec_buf)?;
        dst[done..done + take].copy_from_slice(&sec_buf[in_sec..in_sec + take]);
        done += take;
    }
    Ok(())
}

fn write_sectors<D: BlockDevice>(
    dev: &mut D,
    part_lba: u32,
    byte_off: usize,
    src: &[u8],
) -> Result<(), i64> {
    let mut done = 0usize;
    let mut sec_buf = [0u8; SECTOR_SIZE];
    while done < src.len() {
        let abs_byte = byte_off + done;
        let lba = part_lba + u32::try_from(abs_byte / SECTOR_SIZE).map_err(|_| -errno::EIO)?;
        let in_sec = abs_byte % SECTOR_SIZE;
        let put = (SECTOR_SIZE - in_sec).min(src.len() - done);
        if in_sec != 0 || put < SECTOR_SIZE {
            dev.read_sector(lba, &mut sec_buf)?;
        }
        sec_buf[in_sec..in_sec + put].copy_from_slice(&src[done..done + put]);
        dev.write_sector(lba, &sec_buf)?;
        done += put;
    }
    Ok(())
}

/// Format an MBR partition span `[part_lba, part_lba + part_sectors)` with a clean `ext2` filesystem.
///
/// Uses 1024-byte blocks inside a single block group (up to 8 MiB partitions).
///
/// # Errors
/// Returns `-EINVAL` if the partition is too small or `-EIO` on device write error.
pub fn format_ext2<D: BlockDevice>(
    dev: &mut D,
    part_lba: u32,
    part_sectors: u32,
) -> Result<(), i64> {
    const BSIZE: usize = 1024;
    let total_blocks = (part_sectors / 2).min(8192);
    if total_blocks < 64 {
        return Err(-errno::EINVAL);
    }
    let inodes_count = 128u32;
    let inode_table_blocks = (inodes_count * 128).div_ceil(1024);
    let block_bitmap_blk = 3u32;
    let inode_bitmap_blk = 4u32;
    let inode_table_blk = 5u32;
    let root_dir_blk = inode_table_blk + inode_table_blocks;
    let used_blocks = root_dir_blk; // blocks 0..root_dir_blk inclusive are allocated (block 0 unused + boot/sb=1 + bgdt=2 + bitmaps + itable + root_dir)
    if total_blocks <= root_dir_blk + 2 {
        return Err(-errno::EINVAL);
    }

    // Clear metadata area.
    let zero = [0u8; BSIZE];
    for blk in 0..=root_dir_blk {
        write_sectors(dev, part_lba, blk as usize * BSIZE, &zero)?;
    }

    // Superblock at offset 1024.
    let mut sb = [0u8; BSIZE];
    let free_blocks = total_blocks - used_blocks;
    let free_inodes = inodes_count - 10; // inodes 1..=10 reserved
    sb[0..4].copy_from_slice(&inodes_count.to_le_bytes());
    sb[4..8].copy_from_slice(&total_blocks.to_le_bytes());
    sb[12..16].copy_from_slice(&free_blocks.to_le_bytes());
    sb[16..20].copy_from_slice(&free_inodes.to_le_bytes());
    sb[20..24].copy_from_slice(&1u32.to_le_bytes()); // first_data_block = 1 for 1 KiB blocks
    sb[24..28].copy_from_slice(&0u32.to_le_bytes()); // log_block_size = 0 -> 1024
    sb[32..36].copy_from_slice(&8192u32.to_le_bytes()); // blocks_per_group
    sb[40..44].copy_from_slice(&inodes_count.to_le_bytes()); // inodes_per_group
    sb[56..58].copy_from_slice(&0xef53u16.to_le_bytes()); // s_magic
    sb[58..60].copy_from_slice(&1u16.to_le_bytes()); // valid fs state
    sb[76..80].copy_from_slice(&1u32.to_le_bytes()); // rev 1
    sb[84..88].copy_from_slice(&EXT2_FIRST_INO.to_le_bytes());
    sb[88..90].copy_from_slice(&128u16.to_le_bytes());
    write_sectors(dev, part_lba, 1024, &sb)?;

    // Block Group Descriptor at block 2 (offset 2048).
    let mut bg = [0u8; BSIZE];
    bg[0..4].copy_from_slice(&block_bitmap_blk.to_le_bytes());
    bg[4..8].copy_from_slice(&inode_bitmap_blk.to_le_bytes());
    bg[8..12].copy_from_slice(&inode_table_blk.to_le_bytes());
    bg[12..14].copy_from_slice(&(free_blocks as u16).to_le_bytes());
    bg[14..16].copy_from_slice(&(free_inodes as u16).to_le_bytes());
    bg[16..18].copy_from_slice(&1u16.to_le_bytes()); // root directory
    write_sectors(dev, part_lba, 2 * BSIZE, &bg)?;

    // Mark blocks 1..=root_dir_blk allocated in block_bitmap (bit 0 = first_data_block = block 1).
    let mut bmap = [0u8; BSIZE];
    for rel_blk in 0..(root_dir_blk) {
        let idx = rel_blk as usize;
        bmap[idx / 8] |= 1u8 << (idx % 8);
    }
    // Also mark tail beyond total_blocks - 1 as used so allocator never overshoots.
    for bit in (total_blocks - 1) as usize..(BSIZE * 8) {
        bmap[bit / 8] |= 1u8 << (bit % 8);
    }
    write_sectors(dev, part_lba, block_bitmap_blk as usize * BSIZE, &bmap)?;

    // Mark reserved inodes 1..=10 allocated in inode_bitmap.
    let mut imap = [0u8; BSIZE];
    for bit in 0..10 {
        imap[bit / 8] |= 1u8 << (bit % 8);
    }
    for bit in inodes_count as usize..(BSIZE * 8) {
        imap[bit / 8] |= 1u8 << (bit % 8);
    }
    write_sectors(dev, part_lba, inode_bitmap_blk as usize * BSIZE, &imap)?;

    // Write root inode (#2) at inode_table[1].
    let mut root_ino_bytes = [0u8; EXT2_INODE_SIZE];
    let mut direct = [0u32; 12];
    direct[0] = root_dir_blk;
    #[expect(
        clippy::cast_possible_truncation,
        reason = "directory mode fits in u16"
    )]
    let root_mode = (file_mode::S_IFDIR | 0o755) as u16;
    let root_ino = Ext2Inode {
        mode: root_mode,
        size: BSIZE as u32,
        links_count: 2,
        blocks_512: 2,
        direct,
        ..Ext2Inode::default()
    };
    root_ino.write_to(&mut root_ino_bytes);
    write_sectors(
        dev,
        part_lba,
        inode_table_blk as usize * BSIZE + EXT2_INODE_SIZE,
        &root_ino_bytes,
    )?;

    // Write "." and ".." entries inside root directory block.
    let mut dir_blk = [0u8; BSIZE];
    // "." entry (rec_len = 12)
    dir_blk[0..4].copy_from_slice(&EXT2_ROOT_INO.to_le_bytes());
    dir_blk[4..6].copy_from_slice(&12u16.to_le_bytes());
    dir_blk[6] = 1;
    dir_blk[7] = FT_DIR;
    dir_blk[8] = b'.';
    // ".." entry spanning remainder (rec_len = 1012)
    dir_blk[12..16].copy_from_slice(&EXT2_ROOT_INO.to_le_bytes());
    dir_blk[16..18].copy_from_slice(&((BSIZE - 12) as u16).to_le_bytes());
    dir_blk[18] = 2;
    dir_blk[19] = FT_DIR;
    dir_blk[20..22].copy_from_slice(b"..");
    write_sectors(dev, part_lba, root_dir_blk as usize * BSIZE, &dir_blk)?;
    Ok(())
}

impl<D: BlockDevice> Ext2Fs<D> {
    /// Mount an existing `ext2` partition starting at `part_lba`.
    ///
    /// # Errors
    /// Returns `-EINVAL` for an invalid magic or unsupported filesystem features,
    /// or `-EIO` on device error.
    pub fn mount(mut dev: D, part_lba: u32) -> Result<Self, i64> {
        let mut raw_sb = [0u8; SUPERBLOCK_SIZE];
        read_sectors(&mut dev, part_lba, SUPERBLOCK_SIZE, &mut raw_sb)?;
        if !has_ext_magic(&raw_sb) || check_legacy_features(&raw_sb).is_err() {
            return Err(-errno::EINVAL);
        }
        let log_bsize = u32::from_le_bytes(raw_sb[24..28].try_into().unwrap_or_default());
        if log_bsize > 2 {
            return Err(-errno::EINVAL);
        }
        let block_size = 1024usize << log_bsize;
        let rev = u32::from_le_bytes(raw_sb[76..80].try_into().unwrap_or_default());
        let inode_size = if rev >= 1 {
            usize::from(u16::from_le_bytes(
                raw_sb[88..90].try_into().unwrap_or_default(),
            ))
            .max(128)
        } else {
            128
        };
        let has_large_file = rev >= 1
            && (u32::from_le_bytes(raw_sb[0x64..0x68].try_into().unwrap_or_default()) & 0x2) != 0;
        let sb = Superblock {
            inodes_count: u32::from_le_bytes(raw_sb[0..4].try_into().unwrap_or_default()),
            blocks_count: u32::from_le_bytes(raw_sb[4..8].try_into().unwrap_or_default()),
            free_blocks_count: u32::from_le_bytes(raw_sb[12..16].try_into().unwrap_or_default()),
            free_inodes_count: u32::from_le_bytes(raw_sb[16..20].try_into().unwrap_or_default()),
            first_data_block: u32::from_le_bytes(raw_sb[20..24].try_into().unwrap_or_default()),
            block_size,
            blocks_per_group: u32::from_le_bytes(raw_sb[32..36].try_into().unwrap_or_default())
                .max(1),
            inodes_per_group: u32::from_le_bytes(raw_sb[40..44].try_into().unwrap_or_default())
                .max(1),
            inode_size,
            has_large_file,
        };
        let group_count = sb.blocks_count.div_ceil(sb.blocks_per_group).max(1) as usize;
        let bgdt_byte = (sb.first_data_block as usize + 1) * sb.block_size;
        let mut raw_bgdt = vec![0u8; group_count * 32];
        read_sectors(&mut dev, part_lba, bgdt_byte, &mut raw_bgdt)?;
        let mut groups = Vec::with_capacity(group_count);
        for idx in 0..group_count {
            let off = idx * 32;
            groups.push(GroupDesc {
                block_bitmap: u32::from_le_bytes(
                    raw_bgdt[off..off + 4].try_into().unwrap_or_default(),
                ),
                inode_bitmap: u32::from_le_bytes(
                    raw_bgdt[off + 4..off + 8].try_into().unwrap_or_default(),
                ),
                inode_table: u32::from_le_bytes(
                    raw_bgdt[off + 8..off + 12].try_into().unwrap_or_default(),
                ),
                free_blocks_count: u16::from_le_bytes(
                    raw_bgdt[off + 12..off + 14].try_into().unwrap_or_default(),
                ),
                free_inodes_count: u16::from_le_bytes(
                    raw_bgdt[off + 14..off + 16].try_into().unwrap_or_default(),
                ),
                used_dirs_count: u16::from_le_bytes(
                    raw_bgdt[off + 16..off + 18].try_into().unwrap_or_default(),
                ),
            });
        }
        Ok(Self {
            dev,
            part_lba,
            sb,
            groups,
        })
    }

    /// Borrow the underlying block device.
    #[must_use]
    pub const fn device(&self) -> &D {
        &self.dev
    }

    fn read_block(&mut self, blk: u32, dst: &mut [u8]) -> Result<(), i64> {
        read_sectors(
            &mut self.dev,
            self.part_lba,
            blk as usize * self.sb.block_size,
            dst,
        )
    }

    fn write_block(&mut self, blk: u32, src: &[u8]) -> Result<(), i64> {
        write_sectors(
            &mut self.dev,
            self.part_lba,
            blk as usize * self.sb.block_size,
            src,
        )
    }

    fn sync_metadata(&mut self) -> Result<(), i64> {
        let mut raw_sb = [0u8; 1024];
        read_sectors(&mut self.dev, self.part_lba, 1024, &mut raw_sb)?;
        raw_sb[12..16].copy_from_slice(&self.sb.free_blocks_count.to_le_bytes());
        raw_sb[16..20].copy_from_slice(&self.sb.free_inodes_count.to_le_bytes());
        write_sectors(&mut self.dev, self.part_lba, 1024, &raw_sb)?;

        let bgdt_byte = (self.sb.first_data_block as usize + 1) * self.sb.block_size;
        let mut raw_bgdt = vec![0u8; self.groups.len() * 32];
        for (idx, g) in self.groups.iter().enumerate() {
            let off = idx * 32;
            raw_bgdt[off..off + 4].copy_from_slice(&g.block_bitmap.to_le_bytes());
            raw_bgdt[off + 4..off + 8].copy_from_slice(&g.inode_bitmap.to_le_bytes());
            raw_bgdt[off + 8..off + 12].copy_from_slice(&g.inode_table.to_le_bytes());
            raw_bgdt[off + 12..off + 14].copy_from_slice(&g.free_blocks_count.to_le_bytes());
            raw_bgdt[off + 14..off + 16].copy_from_slice(&g.free_inodes_count.to_le_bytes());
            raw_bgdt[off + 16..off + 18].copy_from_slice(&g.used_dirs_count.to_le_bytes());
        }
        write_sectors(&mut self.dev, self.part_lba, bgdt_byte, &raw_bgdt)
    }

    fn inode_byte_offset(&self, ino: u32) -> Result<usize, i64> {
        if ino == 0 || ino > self.sb.inodes_count {
            return Err(-errno::ENOENT);
        }
        let idx = (ino - 1) as usize;
        let grp = idx / (self.sb.inodes_per_group as usize);
        let in_grp = idx % (self.sb.inodes_per_group as usize);
        let gd = self.groups.get(grp).ok_or(-errno::EIO)?;
        Ok(gd.inode_table as usize * self.sb.block_size + in_grp * self.sb.inode_size)
    }

    fn read_inode(&mut self, ino: u32) -> Result<Ext2Inode, i64> {
        let off = self.inode_byte_offset(ino)?;
        let mut raw = [0u8; EXT2_INODE_SIZE];
        read_sectors(&mut self.dev, self.part_lba, off, &mut raw)?;
        Ok(Ext2Inode::from_bytes(&raw))
    }

    fn write_inode(&mut self, ino: u32, node: &Ext2Inode) -> Result<(), i64> {
        let off = self.inode_byte_offset(ino)?;
        let mut raw = [0u8; EXT2_INODE_SIZE];
        read_sectors(&mut self.dev, self.part_lba, off, &mut raw)?;
        node.write_to(&mut raw);
        write_sectors(&mut self.dev, self.part_lba, off, &raw)
    }

    fn alloc_block(&mut self) -> Result<u32, i64> {
        let bsz = self.sb.block_size;
        let mut bmap = vec![0u8; bsz];
        for grp_idx in 0..self.groups.len() {
            let bmap_blk = self.groups[grp_idx].block_bitmap;
            if self.groups[grp_idx].free_blocks_count == 0 {
                continue;
            }
            self.read_block(bmap_blk, &mut bmap)?;
            for byte_idx in 0..bmap.len() {
                if bmap[byte_idx] != 0xff {
                    let bit = (!bmap[byte_idx]).trailing_zeros() as usize;
                    let rel_blk = u32::try_from(byte_idx * 8 + bit).map_err(|_| -errno::ENOSPC)?;
                    if rel_blk >= self.sb.blocks_per_group {
                        continue;
                    }
                    let abs_blk = self.sb.first_data_block
                        + grp_idx as u32 * self.sb.blocks_per_group
                        + rel_blk;
                    if abs_blk >= self.sb.blocks_count {
                        continue;
                    }
                    let zero = vec![0u8; bsz];
                    self.write_block(abs_blk, &zero)?;
                    bmap[byte_idx] |= 1u8 << bit;
                    self.write_block(bmap_blk, &bmap)?;
                    self.groups[grp_idx].free_blocks_count =
                        self.groups[grp_idx].free_blocks_count.saturating_sub(1);
                    self.sb.free_blocks_count = self.sb.free_blocks_count.saturating_sub(1);
                    if let Err(err) = self.sync_metadata() {
                        bmap[byte_idx] &= !(1u8 << bit);
                        self.groups[grp_idx].free_blocks_count =
                            self.groups[grp_idx].free_blocks_count.saturating_add(1);
                        self.sb.free_blocks_count = self.sb.free_blocks_count.saturating_add(1);
                        let _ = self.write_block(bmap_blk, &bmap);
                        return Err(err);
                    }
                    return Ok(abs_blk);
                }
            }
        }
        Err(-errno::ENOSPC)
    }

    fn free_block(&mut self, abs_blk: u32) -> Result<(), i64> {
        if abs_blk < self.sb.first_data_block || abs_blk >= self.sb.blocks_count {
            return Ok(());
        }
        let rel = abs_blk - self.sb.first_data_block;
        let grp_idx = (rel / self.sb.blocks_per_group) as usize;
        let in_grp = (rel % self.sb.blocks_per_group) as usize;
        let Some(gd) = self.groups.get_mut(grp_idx) else {
            return Ok(());
        };
        let bmap_blk = gd.block_bitmap;
        let mut bmap = vec![0u8; self.sb.block_size];
        self.read_block(bmap_blk, &mut bmap)?;
        let byte_idx = in_grp / 8;
        let bit = in_grp % 8;
        if let Some(byte) = bmap.get_mut(byte_idx)
            && (*byte & (1u8 << bit)) != 0
        {
            *byte &= !(1u8 << bit);
            self.write_block(bmap_blk, &bmap)?;
            self.groups[grp_idx].free_blocks_count =
                self.groups[grp_idx].free_blocks_count.saturating_add(1);
            self.sb.free_blocks_count = self.sb.free_blocks_count.saturating_add(1);
            self.sync_metadata()?;
        }
        Ok(())
    }

    fn alloc_inode(&mut self, is_dir: bool) -> Result<u32, i64> {
        let mut imap = vec![0u8; self.sb.block_size];
        for grp_idx in 0..self.groups.len() {
            if self.groups[grp_idx].free_inodes_count == 0 {
                continue;
            }
            let imap_blk = self.groups[grp_idx].inode_bitmap;
            self.read_block(imap_blk, &mut imap)?;
            for (byte_idx, byte) in imap.iter_mut().enumerate() {
                let mut free_bits = !*byte;
                while free_bits != 0 {
                    let bit = free_bits.trailing_zeros() as usize;
                    free_bits &= free_bits - 1;
                    let rel_ino = u32::try_from(byte_idx * 8 + bit).map_err(|_| -errno::ENOSPC)?;
                    if rel_ino >= self.sb.inodes_per_group {
                        continue;
                    }
                    let ino = grp_idx as u32 * self.sb.inodes_per_group + rel_ino + 1;
                    if ino < EXT2_FIRST_INO || ino > self.sb.inodes_count {
                        continue;
                    }
                    *byte |= 1u8 << bit;
                    self.write_block(imap_blk, &imap)?;
                    self.groups[grp_idx].free_inodes_count =
                        self.groups[grp_idx].free_inodes_count.saturating_sub(1);
                    if is_dir {
                        self.groups[grp_idx].used_dirs_count =
                            self.groups[grp_idx].used_dirs_count.saturating_add(1);
                    }
                    self.sb.free_inodes_count = self.sb.free_inodes_count.saturating_sub(1);
                    self.sync_metadata()?;
                    return Ok(ino);
                }
            }
        }
        Err(-errno::ENOSPC)
    }

    fn free_inode(&mut self, ino: u32, is_dir: bool) -> Result<(), i64> {
        if ino < EXT2_FIRST_INO || ino > self.sb.inodes_count {
            return Ok(());
        }
        let idx = ino - 1;
        let grp_idx = (idx / self.sb.inodes_per_group) as usize;
        let in_grp = (idx % self.sb.inodes_per_group) as usize;
        let Some(gd) = self.groups.get(grp_idx) else {
            return Ok(());
        };
        let imap_blk = gd.inode_bitmap;
        let mut imap = vec![0u8; self.sb.block_size];
        self.read_block(imap_blk, &mut imap)?;
        if let Some(byte) = imap.get_mut(in_grp / 8)
            && (*byte & (1u8 << (in_grp % 8))) != 0
        {
            // A freed inode must not retain a live mode and block pointers:
            // e2fsck otherwise finds an unallocated but apparently live file.
            let inode_offset = self.inode_byte_offset(ino)?;
            write_sectors(
                &mut self.dev,
                self.part_lba,
                inode_offset,
                &[0u8; EXT2_INODE_SIZE],
            )?;
            *byte &= !(1u8 << (in_grp % 8));
            self.write_block(imap_blk, &imap)?;
            self.groups[grp_idx].free_inodes_count =
                self.groups[grp_idx].free_inodes_count.saturating_add(1);
            if is_dir {
                self.groups[grp_idx].used_dirs_count =
                    self.groups[grp_idx].used_dirs_count.saturating_sub(1);
            }
            self.sb.free_inodes_count = self.sb.free_inodes_count.saturating_add(1);
            self.sync_metadata()?;
        }
        Ok(())
    }

    fn max_tree_blocks(&self) -> u64 {
        let p = (self.sb.block_size / 4) as u64;
        12u64
            .saturating_add(p)
            .saturating_add(p.saturating_mul(p))
            .saturating_add(p.saturating_mul(p).saturating_mul(p))
    }

    fn max_dir_blocks(&self) -> usize {
        let tree_cap = usize::try_from(self.max_tree_blocks()).unwrap_or(usize::MAX);
        let size_cap = (u32::MAX as usize) / self.sb.block_size;
        tree_cap.min(size_cap)
    }

    fn max_file_size(&self) -> u64 {
        let tree_bytes = self
            .max_tree_blocks()
            .saturating_mul(self.sb.block_size as u64)
            .min(i64::MAX as u64);
        if self.sb.has_large_file {
            tree_bytes
        } else {
            tree_bytes.min(u64::from(i32::MAX as u32))
        }
    }

    fn block_path(&self, logical_blk: usize) -> Result<BlockPath, i64> {
        if logical_blk < 12 {
            return Ok(BlockPath::Direct(logical_blk));
        }
        let p = self.sb.block_size / 4;
        let rem = logical_blk - 12;
        if rem < p {
            return Ok(BlockPath::Single(rem));
        }
        let rem = rem - p;
        let p2 = p.checked_mul(p).ok_or(-errno::EFBIG)?;
        if rem < p2 {
            return Ok(BlockPath::Double(rem / p, rem % p));
        }
        let rem = rem - p2;
        let p3 = p2.checked_mul(p).ok_or(-errno::EFBIG)?;
        if rem < p3 {
            let i0 = rem / p2;
            let sub = rem % p2;
            return Ok(BlockPath::Triple(i0, sub / p, sub % p));
        }
        Err(-errno::EFBIG)
    }

    fn read_block_ptr(&mut self, table_blk: u32, idx: usize) -> Result<u32, i64> {
        if table_blk == 0 {
            return Ok(0);
        }
        let mut blk_buf = vec![0u8; self.sb.block_size];
        self.read_block(table_blk, &mut blk_buf)?;
        let off = idx * 4;
        Ok(u32::from_le_bytes(
            blk_buf[off..off + 4].try_into().unwrap_or_default(),
        ))
    }

    fn inspect_indirect_path(
        &mut self,
        root_blk: u32,
        indices: &[usize],
    ) -> Result<IndirectLookup, i64> {
        if root_blk == 0 {
            let mut new_table_indices = [0usize; 3];
            new_table_indices[..indices.len()].copy_from_slice(indices);
            return Ok(IndirectLookup::Missing {
                attach: None,
                new_table_indices,
                new_tables: indices.len(),
            });
        }
        let mut cur_tbl = root_blk;
        for (level, &idx) in indices.iter().enumerate() {
            let next = self.read_block_ptr(cur_tbl, idx)?;
            let remaining = indices.len() - 1 - level;
            if next == 0 {
                let mut new_table_indices = [0usize; 3];
                new_table_indices[..remaining].copy_from_slice(&indices[level + 1..]);
                return Ok(IndirectLookup::Missing {
                    attach: Some((cur_tbl, idx)),
                    new_table_indices,
                    new_tables: remaining,
                });
            }
            if remaining == 0 {
                return Ok(IndirectLookup::Present(next));
            }
            cur_tbl = next;
        }
        Err(-errno::EIO)
    }

    fn inspect_block(&mut self, node: &Ext2Inode, path: BlockPath) -> Result<IndirectLookup, i64> {
        match path {
            BlockPath::Direct(i) => {
                let blk = node.direct[i];
                if blk != 0 {
                    Ok(IndirectLookup::Present(blk))
                } else {
                    Ok(IndirectLookup::Missing {
                        attach: None,
                        new_table_indices: [0; 3],
                        new_tables: 0,
                    })
                }
            }
            BlockPath::Single(i0) => self.inspect_indirect_path(node.indirect, &[i0]),
            BlockPath::Double(i0, i1) => {
                self.inspect_indirect_path(node.double_indirect, &[i0, i1])
            }
            BlockPath::Triple(i0, i1, i2) => {
                self.inspect_indirect_path(node.triple_indirect, &[i0, i1, i2])
            }
        }
    }

    fn attach_indirect_chain(
        &mut self,
        root_slot: &mut u32,
        attach: Option<(u32, usize)>,
        new_table_indices: &[usize],
        new_tables: &[u32],
        new_data: u32,
    ) -> Result<(), i64> {
        let bsz = self.sb.block_size;
        let mut child_ptr = new_data;
        let mut buf = vec![0u8; bsz];
        for (&tbl_blk, &idx) in new_tables.iter().zip(new_table_indices).rev() {
            buf.fill(0);
            let off = idx * 4;
            buf[off..off + 4].copy_from_slice(&child_ptr.to_le_bytes());
            if let Err(err) = self.write_block(tbl_blk, &buf) {
                let _ = self.free_block(new_data);
                for &blk in new_tables {
                    let _ = self.free_block(blk);
                }
                return Err(err);
            }
            child_ptr = tbl_blk;
        }
        if let Some((parent_tbl, parent_idx)) = attach {
            if let Err(err) = self.read_block(parent_tbl, &mut buf) {
                let _ = self.free_block(new_data);
                for &blk in new_tables {
                    let _ = self.free_block(blk);
                }
                return Err(err);
            }
            let off = parent_idx * 4;
            buf[off..off + 4].copy_from_slice(&child_ptr.to_le_bytes());
            if let Err(err) = self.write_block(parent_tbl, &buf) {
                // An existing indirect table may already have persisted the new pointer
                // in an earlier sector; restore zero before releasing blocks, and retain
                // the allocations if restoration fails so free space is never referenced.
                buf[off..off + 4].copy_from_slice(&0u32.to_le_bytes());
                if self.write_block(parent_tbl, &buf).is_ok() {
                    let _ = self.free_block(new_data);
                    for &blk in new_tables {
                        let _ = self.free_block(blk);
                    }
                }
                return Err(err);
            }
        } else {
            *root_slot = child_ptr;
        }
        Ok(())
    }

    fn data_block_get(&mut self, node: &Ext2Inode, logical_blk: usize) -> Result<u32, i64> {
        let path = self.block_path(logical_blk)?;
        match self.inspect_block(node, path)? {
            IndirectLookup::Present(blk) => Ok(blk),
            IndirectLookup::Missing { .. } => Ok(0),
        }
    }

    fn has_allocatable_blocks(&mut self, needed: usize) -> Result<bool, i64> {
        if needed == 0 {
            return Ok(true);
        }
        if (self.sb.free_blocks_count as usize) < needed {
            return Ok(false);
        }
        let mut found = 0usize;
        let mut bmap = vec![0u8; self.sb.block_size];
        for grp_idx in 0..self.groups.len() {
            let grp_free = usize::from(self.groups[grp_idx].free_blocks_count);
            if grp_free == 0 {
                continue;
            }
            self.read_block(self.groups[grp_idx].block_bitmap, &mut bmap)?;
            let mut grp_found = 0usize;
            for (byte_idx, &byte) in bmap.iter().enumerate() {
                let mut free_bits = !byte;
                while free_bits != 0 && grp_found < grp_free {
                    let bit = free_bits.trailing_zeros() as usize;
                    free_bits &= free_bits - 1;
                    let rel_blk = byte_idx * 8 + bit;
                    if rel_blk >= self.sb.blocks_per_group as usize {
                        continue;
                    }
                    let abs_blk = self.sb.first_data_block
                        + grp_idx as u32 * self.sb.blocks_per_group
                        + rel_blk as u32;
                    if abs_blk >= self.sb.blocks_count {
                        continue;
                    }
                    grp_found += 1;
                    found += 1;
                    if found >= needed {
                        return Ok(true);
                    }
                }
            }
        }
        Ok(false)
    }

    fn has_allocatable_inode(&mut self) -> Result<bool, i64> {
        if self.sb.free_inodes_count == 0 {
            return Ok(false);
        }
        let mut imap = vec![0u8; self.sb.block_size];
        for grp_idx in 0..self.groups.len() {
            if self.groups[grp_idx].free_inodes_count == 0 {
                continue;
            }
            self.read_block(self.groups[grp_idx].inode_bitmap, &mut imap)?;
            for (byte_idx, &byte) in imap.iter().enumerate() {
                let mut free_bits = !byte;
                while free_bits != 0 {
                    let bit = free_bits.trailing_zeros() as usize;
                    free_bits &= free_bits - 1;
                    let rel_ino = byte_idx * 8 + bit;
                    if rel_ino >= self.sb.inodes_per_group as usize {
                        continue;
                    }
                    let ino = grp_idx as u32 * self.sb.inodes_per_group + rel_ino as u32 + 1;
                    if ino >= EXT2_FIRST_INO && ino <= self.sb.inodes_count {
                        return Ok(true);
                    }
                }
            }
        }
        Ok(false)
    }

    fn data_block_ensure(&mut self, node: &mut Ext2Inode, logical_blk: usize) -> Result<u32, i64> {
        let block_sectors = (self.sb.block_size / 512) as u32;
        let path = self.block_path(logical_blk)?;
        let (attach, new_table_indices, new_tables_needed) = match self.inspect_block(node, path)? {
            IndirectLookup::Present(blk) => return Ok(blk),
            IndirectLookup::Missing {
                attach,
                new_table_indices,
                new_tables,
            } => (attach, new_table_indices, new_tables),
        };
        let total_needed = 1 + new_tables_needed;
        if !self.has_allocatable_blocks(total_needed)? {
            return Err(-errno::ENOSPC);
        }
        let mut table_blks = [0u32; 3];
        for idx in 0..new_tables_needed {
            match self.alloc_block() {
                Ok(blk) => table_blks[idx] = blk,
                Err(err) => {
                    for &prev in &table_blks[..idx] {
                        let _ = self.free_block(prev);
                    }
                    return Err(err);
                }
            }
        }
        let new_data = match self.alloc_block() {
            Ok(blk) => blk,
            Err(err) => {
                for &prev in &table_blks[..new_tables_needed] {
                    let _ = self.free_block(prev);
                }
                return Err(err);
            }
        };
        match path {
            BlockPath::Direct(i) => {
                node.direct[i] = new_data;
            }
            BlockPath::Single(_) => {
                self.attach_indirect_chain(
                    &mut node.indirect,
                    attach,
                    &new_table_indices[..new_tables_needed],
                    &table_blks[..new_tables_needed],
                    new_data,
                )?;
            }
            BlockPath::Double(_, _) => {
                self.attach_indirect_chain(
                    &mut node.double_indirect,
                    attach,
                    &new_table_indices[..new_tables_needed],
                    &table_blks[..new_tables_needed],
                    new_data,
                )?;
            }
            BlockPath::Triple(_, _, _) => {
                self.attach_indirect_chain(
                    &mut node.triple_indirect,
                    attach,
                    &new_table_indices[..new_tables_needed],
                    &table_blks[..new_tables_needed],
                    new_data,
                )?;
            }
        }
        node.blocks_512 = node
            .blocks_512
            .saturating_add(block_sectors.saturating_mul(total_needed as u32));
        Ok(new_data)
    }

    fn split_parent_and_leaf(rel_path: &str) -> Result<(Vec<String>, String), i64> {
        let comps: Vec<String> = rel_path
            .split('/')
            .filter(|c| !c.is_empty() && *c != ".")
            .map(ToString::to_string)
            .collect();
        let leaf = comps.last().ok_or(-errno::EINVAL)?.clone();
        if leaf == ".." || leaf.len() > 255 {
            return Err(-errno::EINVAL);
        }
        Ok((comps[..comps.len() - 1].to_vec(), leaf))
    }

    fn lookup_in_dir(&mut self, dir_ino: u32, name: &str) -> Result<u32, i64> {
        let dir = self.read_inode(dir_ino)?;
        if !dir.is_dir() {
            return Err(-errno::ENOTDIR);
        }
        let bsz = self.sb.block_size;
        let num_blks = (dir.size as usize).div_ceil(bsz);
        let mut buf = vec![0u8; bsz];
        for lb in 0..num_blks {
            let pb = self.data_block_get(&dir, lb)?;
            if pb == 0 {
                continue;
            }
            self.read_block(pb, &mut buf)?;
            let mut pos = 0usize;
            while pos + 8 <= bsz {
                let entry_ino =
                    u32::from_le_bytes(buf[pos..pos + 4].try_into().unwrap_or_default());
                let rec_len = usize::from(u16::from_le_bytes(
                    buf[pos + 4..pos + 6].try_into().unwrap_or_default(),
                ));
                let name_len = usize::from(buf[pos + 6]);
                if rec_len < 8 || pos + rec_len > bsz {
                    break;
                }
                if entry_ino != 0
                    && pos + 8 + name_len <= bsz
                    && let Ok(ename) = core::str::from_utf8(&buf[pos + 8..pos + 8 + name_len])
                    && ename == name
                {
                    return Ok(entry_ino);
                }
                pos += rec_len;
            }
        }
        Err(-errno::ENOENT)
    }

    fn resolve_path(&mut self, rel_path: &str) -> Result<u32, i64> {
        let mut cur = EXT2_ROOT_INO;
        for seg in rel_path.split('/').filter(|s| !s.is_empty() && *s != ".") {
            cur = self.lookup_in_dir(cur, seg)?;
        }
        Ok(cur)
    }

    fn resolve_parent(&mut self, rel_path: &str) -> Result<(u32, String), i64> {
        let (parents, leaf) = Self::split_parent_and_leaf(rel_path)?;
        let mut cur = EXT2_ROOT_INO;
        for seg in parents {
            cur = self.lookup_in_dir(cur, &seg)?;
        }
        Ok((cur, leaf))
    }

    fn plan_dir_insert(&mut self, dir_ino: u32, name: &str) -> Result<DirInsertSlot, i64> {
        let name_bytes = name.as_bytes();
        if name_bytes.is_empty() || name_bytes.len() > 255 {
            return Err(-errno::EINVAL);
        }
        let needed = (8 + name_bytes.len() + 3) & !3;
        let bsz = self.sb.block_size;
        let dir = self.read_inode(dir_ino)?;
        if !dir.is_dir() {
            return Err(-errno::ENOTDIR);
        }
        let num_blks = (dir.size as usize).div_ceil(bsz);
        let mut buf = vec![0u8; bsz];
        for lb in 0..num_blks {
            let pb = self.data_block_get(&dir, lb)?;
            if pb == 0 {
                continue;
            }
            self.read_block(pb, &mut buf)?;
            let mut pos = 0usize;
            while pos + 8 <= bsz {
                let entry_ino =
                    u32::from_le_bytes(buf[pos..pos + 4].try_into().unwrap_or_default());
                let rec_len = usize::from(u16::from_le_bytes(
                    buf[pos + 4..pos + 6].try_into().unwrap_or_default(),
                ));
                let name_len = usize::from(buf[pos + 6]);
                if rec_len < 8 || pos + rec_len > bsz {
                    break;
                }
                if entry_ino == 0 && rec_len >= needed {
                    return Ok(DirInsertSlot::Reuse {
                        phys_blk: pb,
                        offset: pos,
                    });
                }
                let actual = (8 + name_len + 3) & !3;
                if entry_ino != 0 && rec_len >= actual + needed {
                    return Ok(DirInsertSlot::Split {
                        phys_blk: pb,
                        offset: pos,
                        split_at: actual,
                        rec_len,
                    });
                }
                pos += rec_len;
            }
        }
        if num_blks >= self.max_dir_blocks() {
            return Err(-errno::EFBIG);
        }
        let path = self.block_path(num_blks)?;
        let indirect_blocks = match self.inspect_block(&dir, path)? {
            IndirectLookup::Present(_) => 0,
            IndirectLookup::Missing { new_tables, .. } => new_tables,
        };
        Ok(DirInsertSlot::Append {
            logical_blk: num_blks,
            indirect_blocks,
        })
    }

    fn prepare_dir_insert(
        &mut self,
        dir_ino: u32,
        name: &str,
        extra_inode: bool,
        extra_blocks: usize,
    ) -> Result<DirInsertSlot, i64> {
        self.validate_dir_writable(dir_ino)?;
        let slot = self.plan_dir_insert(dir_ino, name)?;
        if extra_inode && !self.has_allocatable_inode()? {
            return Err(-errno::ENOSPC);
        }
        let total_blocks = extra_blocks
            .checked_add(slot.blocks_needed())
            .ok_or(-errno::ENOSPC)?;
        if !self.has_allocatable_blocks(total_blocks)? {
            return Err(-errno::ENOSPC);
        }
        Ok(slot)
    }

    fn alloc_dir_insert(&mut self, slot: DirInsertSlot) -> Result<AllocatedDirInsert, i64> {
        match slot {
            DirInsertSlot::Reuse { phys_blk, offset } => {
                Ok(AllocatedDirInsert::Reuse { phys_blk, offset })
            }
            DirInsertSlot::Split {
                phys_blk,
                offset,
                split_at,
                rec_len,
            } => Ok(AllocatedDirInsert::Split {
                phys_blk,
                offset,
                split_at,
                rec_len,
            }),
            DirInsertSlot::Append {
                logical_blk,
                indirect_blocks,
            } => {
                let mut indirect_blks = [0u32; 3];
                for idx in 0..indirect_blocks {
                    match self.alloc_block() {
                        Ok(blk) => indirect_blks[idx] = blk,
                        Err(err) => {
                            for &prev in &indirect_blks[..idx] {
                                let _ = self.free_block(prev);
                            }
                            return Err(err);
                        }
                    }
                }
                let new_blk = match self.alloc_block() {
                    Ok(blk) => blk,
                    Err(err) => {
                        for &prev in &indirect_blks[..indirect_blocks] {
                            let _ = self.free_block(prev);
                        }
                        return Err(err);
                    }
                };
                Ok(AllocatedDirInsert::Append {
                    logical_blk,
                    indirect_blks,
                    indirect_count: indirect_blocks,
                    new_blk,
                })
            }
        }
    }

    fn rollback_dir_insert(&mut self, alloc: AllocatedDirInsert) {
        if let AllocatedDirInsert::Append {
            indirect_blks,
            indirect_count,
            new_blk,
            ..
        } = alloc
        {
            let _ = self.free_block(new_blk);
            for &blk in &indirect_blks[..indirect_count] {
                let _ = self.free_block(blk);
            }
        }
    }

    fn commit_dir_insert(
        &mut self,
        dir_ino: u32,
        alloc: AllocatedDirInsert,
        child_ino: u32,
        name: &str,
        ftype: u8,
        inc_parent_links: bool,
    ) -> Result<(), i64> {
        let name_bytes = name.as_bytes();
        let bsz = self.sb.block_size;
        let mut dir = match self.read_inode(dir_ino) {
            Ok(dir) => dir,
            Err(err) => {
                self.rollback_dir_insert(alloc);
                return Err(err);
            }
        };
        let had_index = dir.flags & EXT2_INDEX_FL != 0;
        // Clear the flag before changing entries so Linux never trusts a stale tree.
        dir.flags &= !EXT2_INDEX_FL;
        if inc_parent_links {
            dir.links_count = dir.links_count.saturating_add(1);
        }
        match alloc {
            AllocatedDirInsert::Reuse { phys_blk, offset } => {
                if had_index || inc_parent_links {
                    self.write_inode(dir_ino, &dir)?;
                }
                let mut buf = vec![0u8; bsz];
                self.read_block(phys_blk, &mut buf)?;
                buf[offset..offset + 4].copy_from_slice(&child_ino.to_le_bytes());
                buf[offset + 6] = name_bytes.len() as u8;
                buf[offset + 7] = ftype;
                buf[offset + 8..offset + 8 + name_bytes.len()].copy_from_slice(name_bytes);
                self.write_block(phys_blk, &buf)
            }
            AllocatedDirInsert::Split {
                phys_blk,
                offset,
                split_at,
                rec_len,
            } => {
                if had_index || inc_parent_links {
                    self.write_inode(dir_ino, &dir)?;
                }
                let mut buf = vec![0u8; bsz];
                self.read_block(phys_blk, &mut buf)?;
                let rem = rec_len - split_at;
                buf[offset + 4..offset + 6].copy_from_slice(&(split_at as u16).to_le_bytes());
                let npos = offset + split_at;
                buf[npos..npos + 4].copy_from_slice(&child_ino.to_le_bytes());
                buf[npos + 4..npos + 6].copy_from_slice(&(rem as u16).to_le_bytes());
                buf[npos + 6] = name_bytes.len() as u8;
                buf[npos + 7] = ftype;
                buf[npos + 8..npos + 8 + name_bytes.len()].copy_from_slice(name_bytes);
                self.write_block(phys_blk, &buf)
            }
            AllocatedDirInsert::Append {
                logical_blk,
                indirect_blks,
                indirect_count,
                new_blk,
            } => self.commit_dir_append(
                dir_ino,
                &mut dir,
                logical_blk,
                indirect_blks,
                indirect_count,
                new_blk,
                child_ino,
                name_bytes,
                ftype,
            ),
        }
    }

    #[expect(
        clippy::too_many_arguments,
        reason = "internal helper carries the pre-allocated append state and entry fields"
    )]
    fn commit_dir_append(
        &mut self,
        dir_ino: u32,
        dir: &mut Ext2Inode,
        logical_blk: usize,
        indirect_blks: [u32; 3],
        indirect_count: usize,
        new_blk: u32,
        child_ino: u32,
        name_bytes: &[u8],
        ftype: u8,
    ) -> Result<(), i64> {
        let alloc = AllocatedDirInsert::Append {
            logical_blk,
            indirect_blks,
            indirect_count,
            new_blk,
        };
        let bsz = self.sb.block_size;
        let block_sectors = (bsz / 512) as u32;
        let mut new_buf = vec![0u8; bsz];
        new_buf[0..4].copy_from_slice(&child_ino.to_le_bytes());
        new_buf[4..6].copy_from_slice(&(bsz as u16).to_le_bytes());
        new_buf[6] = name_bytes.len() as u8;
        new_buf[7] = ftype;
        new_buf[8..8 + name_bytes.len()].copy_from_slice(name_bytes);
        if let Err(err) = self.write_block(new_blk, &new_buf) {
            self.rollback_dir_insert(alloc);
            return Err(err);
        }
        let path = match self.block_path(logical_blk) {
            Ok(path) => path,
            Err(err) => {
                self.rollback_dir_insert(alloc);
                return Err(err);
            }
        };
        match path {
            BlockPath::Direct(i) => {
                dir.direct[i] = new_blk;
                dir.blocks_512 = dir.blocks_512.saturating_add(block_sectors);
            }
            BlockPath::Single(_) | BlockPath::Double(_, _) | BlockPath::Triple(_, _, _) => {
                let (attach, new_table_indices, expected_tables) = match self
                    .inspect_block(dir, path)
                {
                    Ok(IndirectLookup::Missing {
                        attach,
                        new_table_indices,
                        new_tables,
                    }) if new_tables == indirect_count => (attach, new_table_indices, new_tables),
                    Ok(_) => {
                        self.rollback_dir_insert(alloc);
                        return Err(-errno::EIO);
                    }
                    Err(err) => {
                        self.rollback_dir_insert(alloc);
                        return Err(err);
                    }
                };
                match path {
                    BlockPath::Single(_) => self.attach_indirect_chain(
                        &mut dir.indirect,
                        attach,
                        &new_table_indices[..expected_tables],
                        &indirect_blks[..expected_tables],
                        new_blk,
                    )?,
                    BlockPath::Double(_, _) => self.attach_indirect_chain(
                        &mut dir.double_indirect,
                        attach,
                        &new_table_indices[..expected_tables],
                        &indirect_blks[..expected_tables],
                        new_blk,
                    )?,
                    BlockPath::Triple(_, _, _) => self.attach_indirect_chain(
                        &mut dir.triple_indirect,
                        attach,
                        &new_table_indices[..expected_tables],
                        &indirect_blks[..expected_tables],
                        new_blk,
                    )?,
                    BlockPath::Direct(_) => unreachable!(),
                }
                dir.blocks_512 = dir
                    .blocks_512
                    .saturating_add(block_sectors.saturating_mul((1 + expected_tables) as u32));
            }
        }
        dir.size = ((logical_blk + 1) * bsz) as u32;
        self.write_inode(dir_ino, dir)
    }

    fn update_dir_entry(
        &mut self,
        dir_ino: u32,
        name: &str,
        new_ino: u32,
        new_ftype: Option<u8>,
    ) -> Result<u32, i64> {
        let dir = self.read_inode(dir_ino)?;
        let bsz = self.sb.block_size;
        let num_blks = (dir.size as usize).div_ceil(bsz);
        let mut buf = vec![0u8; bsz];
        for lb in 0..num_blks {
            let pb = self.data_block_get(&dir, lb)?;
            if pb == 0 {
                continue;
            }
            self.read_block(pb, &mut buf)?;
            let mut pos = 0usize;
            while pos + 8 <= bsz {
                let entry_ino =
                    u32::from_le_bytes(buf[pos..pos + 4].try_into().unwrap_or_default());
                let rec_len = usize::from(u16::from_le_bytes(
                    buf[pos + 4..pos + 6].try_into().unwrap_or_default(),
                ));
                let name_len = usize::from(buf[pos + 6]);
                if rec_len < 8 || pos + rec_len > bsz {
                    break;
                }
                if entry_ino != 0
                    && pos + 8 + name_len <= bsz
                    && let Ok(ename) = core::str::from_utf8(&buf[pos + 8..pos + 8 + name_len])
                    && ename == name
                {
                    buf[pos..pos + 4].copy_from_slice(&new_ino.to_le_bytes());
                    if let Some(ftype) = new_ftype {
                        buf[pos + 7] = ftype;
                    }
                    self.write_block(pb, &buf)?;
                    return Ok(entry_ino);
                }
                pos += rec_len;
            }
        }
        Err(-errno::ENOENT)
    }

    fn remove_dir_entry(&mut self, dir_ino: u32, name: &str) -> Result<u32, i64> {
        self.update_dir_entry(dir_ino, name, 0, None)
    }

    fn replace_dir_entry(
        &mut self,
        dir_ino: u32,
        name: &str,
        child_ino: u32,
        ftype: u8,
    ) -> Result<u32, i64> {
        self.update_dir_entry(dir_ino, name, child_ino, Some(ftype))
    }

    /// List directory entries at `rel_path`.
    ///
    /// # Errors
    /// Returns `-ENOENT`, `-ENOTDIR`, or `-EIO`.
    pub fn list_dir(&mut self, rel_path: &str) -> Result<Vec<FatDirEntry>, i64> {
        let ino = self.resolve_path(rel_path)?;
        let dir = self.read_inode(ino)?;
        if !dir.is_dir() {
            return Err(-errno::ENOTDIR);
        }
        let bsz = self.sb.block_size;
        let num_blks = (dir.size as usize).div_ceil(bsz);
        let mut buf = vec![0u8; bsz];
        let mut out = Vec::new();
        for lb in 0..num_blks {
            let pb = self.data_block_get(&dir, lb)?;
            if pb == 0 {
                continue;
            }
            self.read_block(pb, &mut buf)?;
            let mut pos = 0usize;
            while pos + 8 <= bsz {
                let entry_ino =
                    u32::from_le_bytes(buf[pos..pos + 4].try_into().unwrap_or_default());
                let rec_len = usize::from(u16::from_le_bytes(
                    buf[pos + 4..pos + 6].try_into().unwrap_or_default(),
                ));
                let name_len = usize::from(buf[pos + 6]);
                let ftype = buf[pos + 7];
                if rec_len < 8 || pos + rec_len > bsz {
                    break;
                }
                if entry_ino != 0
                    && pos + 8 + name_len <= bsz
                    && let Ok(ename) = core::str::from_utf8(&buf[pos + 8..pos + 8 + name_len])
                    && ename != "."
                    && ename != ".."
                {
                    let child = self.read_inode(entry_ino)?;
                    let kind = match ftype {
                        FT_DIR => d_type::DT_DIR,
                        FT_SYMLINK => d_type::DT_LNK,
                        _ => {
                            if child.is_dir() {
                                d_type::DT_DIR
                            } else if child.is_symlink() {
                                d_type::DT_LNK
                            } else {
                                d_type::DT_REG
                            }
                        }
                    };
                    out.push(FatDirEntry {
                        ino: u64::from(entry_ino),
                        name: ename.to_string(),
                        kind,
                        size: child.size,
                    });
                }
                pos += rec_len;
            }
        }
        Ok(out)
    }

    /// Return POSIX `Stat` (including persisted `mode`, `uid`, `gid`, and `links`) for `rel_path`.
    ///
    /// # Errors
    /// Returns `-ENOENT` or `-EIO`.
    pub fn stat(&mut self, rel_path: &str) -> Result<Stat, i64> {
        let ino = self.resolve_path(rel_path)?;
        let node = self.read_inode(ino)?;
        Ok(Stat {
            st_dev: 0x802,
            st_ino: u64::from(ino),
            st_mode: u32::from(node.mode),
            st_nlink: u32::from(node.links_count),
            st_uid: u32::from(node.uid),
            st_gid: u32::from(node.gid),
            st_size: i64::try_from(node.file_size()).unwrap_or(i64::MAX),
            st_blksize: self.sb.block_size as i32,
            st_blocks: i64::from(node.blocks_512),
            ..Stat::default()
        })
    }

    // Inspect raw records so non-UTF-8 names cannot make a live directory
    // appear empty. Indexed metadata is stored in slack or unused records.
    fn directory_is_empty(&mut self, dir: &Ext2Inode) -> Result<bool, i64> {
        let bsz = self.sb.block_size;
        let size = dir.size as usize;
        if !dir.is_dir()
            || size == 0
            || !size.is_multiple_of(bsz)
            || size / bsz > self.max_dir_blocks()
        {
            return Err(-errno::EROFS);
        }
        let mut empty = true;
        let mut block = vec![0u8; bsz];
        for logical in 0..size / bsz {
            let physical = self.data_block_get(dir, logical)?;
            if physical == 0 {
                return Err(-errno::EROFS);
            }
            self.read_block(physical, &mut block)?;
            let mut pos = 0;
            while pos < bsz {
                if pos + 8 > bsz {
                    return Err(-errno::EROFS);
                }
                let entry_ino =
                    u32::from_le_bytes(block[pos..pos + 4].try_into().unwrap_or_default());
                let len = usize::from(u16::from_le_bytes(
                    block[pos + 4..pos + 6].try_into().unwrap_or_default(),
                ));
                let name_len = usize::from(block[pos + 6]);
                if len < 8
                    || !len.is_multiple_of(4)
                    || len > bsz - pos
                    || (entry_ino != 0 && name_len > len - 8)
                {
                    return Err(-errno::EROFS);
                }
                if entry_ino != 0 {
                    let name = &block[pos + 8..pos + 8 + name_len];
                    let leading_dot = logical == 0
                        && ((pos == 0 && name == b".") || (pos == 12 && name == b".."));
                    if !leading_dot {
                        empty = false;
                    }
                }
                pos += len;
            }
        }
        Ok(empty)
    }

    fn validate_dir_writable(&mut self, ino: u32) -> Result<(), i64> {
        let dir = self.read_inode(ino)?;
        if dir.flags & EXT2_INDEX_FL != 0 {
            let _ = self.directory_is_empty(&dir)?;
        }
        Ok(())
    }

    fn clear_dir_index(&mut self, ino: u32) -> Result<(), i64> {
        let mut dir = self.read_inode(ino)?;
        if dir.flags & EXT2_INDEX_FL != 0 {
            // Clear the flag before changing entries so Linux never trusts a stale tree.
            dir.flags &= !EXT2_INDEX_FL;
            self.write_inode(ino, &dir)?;
        }
        Ok(())
    }

    fn create_empty_entry(
        &mut self,
        parent_ino: u32,
        leaf: &str,
        mode: u16,
        uid: u16,
        gid: u16,
        ftype: u8,
    ) -> Result<(), i64> {
        let slot = self.prepare_dir_insert(parent_ino, leaf, true, 0)?;
        let dir_alloc = self.alloc_dir_insert(slot)?;
        let new_ino = match self.alloc_inode(false) {
            Ok(ino) => ino,
            Err(err) => {
                self.rollback_dir_insert(dir_alloc);
                return Err(err);
            }
        };
        let node = Ext2Inode {
            mode,
            uid,
            size: 0,
            size_high: 0,
            gid,
            links_count: 1,
            blocks_512: 0,
            flags: 0,
            direct: [0; 12],
            indirect: 0,
            double_indirect: 0,
            triple_indirect: 0,
        };
        if let Err(err) = self.write_inode(new_ino, &node) {
            let _ = self.free_inode(new_ino, false);
            self.rollback_dir_insert(dir_alloc);
            return Err(err);
        }
        self.commit_dir_insert(parent_ino, dir_alloc, new_ino, leaf, ftype, false)
    }

    /// Create an empty regular file with `mode` and `(uid, gid)`.
    ///
    /// # Errors
    /// Returns `-EEXIST`, `-ENOENT`, `-EFBIG`, `-ENOSPC`, or `-EIO`.
    pub fn create_file_with_cred(
        &mut self,
        rel_path: &str,
        mode: u32,
        uid: u32,
        gid: u32,
        exclusive: bool,
    ) -> Result<(), i64> {
        let (parent_ino, leaf) = self.resolve_parent(rel_path)?;
        if let Ok(existing) = self.lookup_in_dir(parent_ino, &leaf) {
            if exclusive {
                return Err(-errno::EEXIST);
            }
            let node = self.read_inode(existing)?;
            if node.is_dir() {
                return Err(-errno::EISDIR);
            }
            return Ok(());
        }
        #[expect(
            clippy::cast_possible_truncation,
            reason = "POSIX mode/uid/gid fit u16"
        )]
        self.create_empty_entry(
            parent_ino,
            &leaf,
            (file_mode::S_IFREG | (mode & 0o777)) as u16,
            uid as u16,
            gid as u16,
            FT_REG_FILE,
        )
    }

    /// Create a regular file with default `0o644` permissions (`uid=0, gid=0`).
    ///
    /// # Errors
    /// Returns `-EEXIST`, `-ENOENT`, `-ENOSPC`, or `-EIO`.
    pub fn create_file(&mut self, rel_path: &str, exclusive: bool) -> Result<(), i64> {
        self.create_file_with_cred(rel_path, 0o644, 0, 0, exclusive)
    }

    /// Resolve `rel_path` to a regular file's stable inode number (#47).
    ///
    /// # Errors
    /// Returns `-ENOENT`, `-EISDIR`, or `-EIO`.
    pub fn open_inode(&mut self, rel_path: &str) -> Result<u32, i64> {
        let ino = self.resolve_path(rel_path)?;
        let node = self.read_inode(ino)?;
        if node.is_dir() {
            return Err(-errno::EISDIR);
        }
        Ok(ino)
    }

    /// Return the current byte size of regular inode `ino` (#47).
    ///
    /// # Errors
    /// Returns `-EISDIR` or `-EIO`.
    pub fn inode_size(&mut self, ino: u32) -> Result<u64, i64> {
        let node = self.read_inode(ino)?;
        if node.is_dir() {
            return Err(-errno::EISDIR);
        }
        Ok(node.file_size())
    }

    /// Read bytes starting at `offset` directly from regular inode `ino` without re-resolving
    /// a pathname (#47).
    ///
    /// # Errors
    /// Returns `-EISDIR`, `-ENOMEM`, or `-EIO`.
    pub fn read_inode_data(
        &mut self,
        ino: u32,
        offset: usize,
        dst: &mut [u8],
    ) -> Result<usize, i64> {
        let node = self.read_inode(ino)?;
        if node.is_dir() {
            return Err(-errno::EISDIR);
        }
        let fsize = usize::try_from(node.file_size()).unwrap_or(usize::MAX);
        if offset >= fsize || dst.is_empty() {
            return Ok(0);
        }
        let want = dst.len().min(fsize - offset);
        let bsz = self.sb.block_size;
        let mut buf = Vec::new();
        buf.try_reserve_exact(bsz).map_err(|_| -errno::ENOMEM)?;
        buf.resize(bsz, 0);
        let mut done = 0usize;
        while done < want {
            let cur = offset + done;
            let lb = cur / bsz;
            let in_blk = cur % bsz;
            let take = (bsz - in_blk).min(want - done);
            let pb = self.data_block_get(&node, lb)?;
            if pb == 0 {
                dst[done..done + take].fill(0);
            } else {
                self.read_block(pb, &mut buf)?;
                dst[done..done + take].copy_from_slice(&buf[in_blk..in_blk + take]);
            }
            done += take;
        }
        Ok(done)
    }

    /// Read bytes starting at `offset` from `rel_path`.
    ///
    /// # Errors
    /// Returns `-ENOENT`, `-EISDIR`, or `-EIO`.
    pub fn read_file(
        &mut self,
        rel_path: &str,
        offset: usize,
        dst: &mut [u8],
    ) -> Result<usize, i64> {
        let ino = self.open_inode(rel_path)?;
        self.read_inode_data(ino, offset, dst)
    }

    /// Write bytes starting at `offset` into `rel_path`.
    ///
    /// # Errors
    /// Returns `-ENOENT`, `-EISDIR`, `-EFBIG`, `-ENOSPC`, or `-EIO`.
    pub fn write_file(&mut self, rel_path: &str, offset: usize, src: &[u8]) -> Result<usize, i64> {
        let ino = self.resolve_path(rel_path)?;
        let mut node = self.read_inode(ino)?;
        if node.is_dir() {
            return Err(-errno::EISDIR);
        }
        if src.is_empty() {
            return Ok(0);
        }
        let end = (offset as u64)
            .checked_add(src.len() as u64)
            .ok_or(-errno::EFBIG)?;
        if end > self.max_file_size() {
            return Err(-errno::EFBIG);
        }
        let bsz = self.sb.block_size;
        let mut buf = vec![0u8; bsz];
        let mut done = 0usize;
        while done < src.len() {
            let cur = offset + done;
            let lb = cur / bsz;
            let in_blk = cur % bsz;
            let put = (bsz - in_blk).min(src.len() - done);
            let pb = match self.data_block_ensure(&mut node, lb) {
                Ok(pb) => pb,
                Err(err) => {
                    if done > 0 {
                        let written_end = (offset + done) as u64;
                        if written_end > node.file_size() {
                            node.set_file_size(written_end);
                        }
                        self.write_inode(ino, &node)?;
                        return Ok(done);
                    }
                    return Err(err);
                }
            };
            if in_blk != 0 || put < bsz {
                self.read_block(pb, &mut buf)?;
            }
            buf[in_blk..in_blk + put].copy_from_slice(&src[done..done + put]);
            self.write_block(pb, &buf)?;
            done += put;
        }
        if end > node.file_size() {
            node.set_file_size(end);
        }
        self.write_inode(ino, &node)?;
        Ok(done)
    }

    fn truncate_indirect_tree(
        &mut self,
        tbl_blk: &mut u32,
        depth: u8,
        keep_from: usize,
    ) -> Result<u32, i64> {
        if *tbl_blk == 0 {
            return Ok(0);
        }
        let bsz = self.sb.block_size;
        let p = bsz / 4;
        let stride = p.saturating_pow(u32::from(depth - 1));
        let total_span = p.saturating_mul(stride);
        if keep_from >= total_span {
            return Ok(0);
        }
        let mut buf = vec![0u8; bsz];
        self.read_block(*tbl_blk, &mut buf)?;
        let mut freed = 0u32;
        let mut modified = false;
        let start_slot = keep_from / stride;
        for slot in start_slot..p {
            let off = slot * 4;
            let mut child = u32::from_le_bytes(buf[off..off + 4].try_into().unwrap_or_default());
            if child == 0 {
                continue;
            }
            if depth == 1 {
                buf[off..off + 4].copy_from_slice(&0u32.to_le_bytes());
                modified = true;
                self.free_block(child)?;
                freed = freed.saturating_add(1);
            } else {
                let child_keep = keep_from.saturating_sub(slot * stride);
                freed = freed.saturating_add(self.truncate_indirect_tree(
                    &mut child,
                    depth - 1,
                    child_keep,
                )?);
                if child == 0 {
                    buf[off..off + 4].copy_from_slice(&0u32.to_le_bytes());
                    modified = true;
                }
            }
        }
        let any_remaining = buf.as_chunks::<4>().0.iter().any(|&chunk| chunk != [0; 4]);
        if !any_remaining {
            let old = *tbl_blk;
            *tbl_blk = 0;
            self.free_block(old)?;
            freed = freed.saturating_add(1);
        } else if modified {
            self.write_block(*tbl_blk, &buf)?;
        }
        Ok(freed)
    }

    fn truncate_inode_blocks(&mut self, node: &mut Ext2Inode, keep_blks: usize) -> Result<(), i64> {
        let bsz = self.sb.block_size;
        let block_sectors = (bsz / 512) as u32;
        let p = bsz / 4;
        let mut freed = 0u32;
        for slot in node.direct.iter_mut().skip(keep_blks) {
            let pb = *slot;
            if pb != 0 {
                *slot = 0;
                self.free_block(pb)?;
                freed = freed.saturating_add(1);
            }
        }
        let single_keep = keep_blks.saturating_sub(12);
        freed = freed.saturating_add(self.truncate_indirect_tree(
            &mut node.indirect,
            1,
            single_keep,
        )?);
        let double_keep = keep_blks.saturating_sub(12 + p);
        freed = freed.saturating_add(self.truncate_indirect_tree(
            &mut node.double_indirect,
            2,
            double_keep,
        )?);
        let triple_keep = keep_blks.saturating_sub(12 + p + p.saturating_mul(p));
        freed = freed.saturating_add(self.truncate_indirect_tree(
            &mut node.triple_indirect,
            3,
            triple_keep,
        )?);
        node.blocks_512 = node
            .blocks_512
            .saturating_sub(freed.saturating_mul(block_sectors));
        Ok(())
    }

    /// Truncate `rel_path` to `new_len` bytes, freeing trailing blocks on shrink.
    ///
    /// # Errors
    /// Returns `-ENOENT`, `-EISDIR`, `-EFBIG`, `-ENOSPC`, or `-EIO`.
    pub fn truncate_file(&mut self, rel_path: &str, new_len: usize) -> Result<(), i64> {
        let ino = self.resolve_path(rel_path)?;
        let mut node = self.read_inode(ino)?;
        if node.is_dir() {
            return Err(-errno::EISDIR);
        }
        if (new_len as u64) > self.max_file_size() {
            return Err(-errno::EFBIG);
        }
        let keep_blks = new_len.div_ceil(self.sb.block_size);
        self.truncate_inode_blocks(&mut node, keep_blks)?;
        node.set_file_size(new_len as u64);
        self.write_inode(ino, &node)
    }

    /// Create a directory at `rel_path`.
    ///
    /// # Errors
    /// Returns `-EEXIST`, `-ENOENT`, `-EFBIG`, `-ENOSPC`, or `-EIO`.
    pub fn mkdir(&mut self, rel_path: &str) -> Result<(), i64> {
        let (parent_ino, leaf) = self.resolve_parent(rel_path)?;
        if self.lookup_in_dir(parent_ino, &leaf).is_ok() {
            return Err(-errno::EEXIST);
        }
        let slot = self.prepare_dir_insert(parent_ino, &leaf, true, 1)?;
        let dir_alloc = self.alloc_dir_insert(slot)?;
        let dir_ino = match self.alloc_inode(true) {
            Ok(ino) => ino,
            Err(err) => {
                self.rollback_dir_insert(dir_alloc);
                return Err(err);
            }
        };
        let blk = match self.alloc_block() {
            Ok(blk) => blk,
            Err(err) => {
                let _ = self.free_inode(dir_ino, true);
                self.rollback_dir_insert(dir_alloc);
                return Err(err);
            }
        };
        let bsz = self.sb.block_size;
        let mut dir_blk = vec![0u8; bsz];
        dir_blk[0..4].copy_from_slice(&dir_ino.to_le_bytes());
        dir_blk[4..6].copy_from_slice(&12u16.to_le_bytes());
        dir_blk[6] = 1;
        dir_blk[7] = FT_DIR;
        dir_blk[8] = b'.';
        dir_blk[12..16].copy_from_slice(&parent_ino.to_le_bytes());
        dir_blk[16..18].copy_from_slice(&((bsz - 12) as u16).to_le_bytes());
        dir_blk[18] = 2;
        dir_blk[19] = FT_DIR;
        dir_blk[20..22].copy_from_slice(b"..");
        if let Err(err) = self.write_block(blk, &dir_blk) {
            let _ = self.free_block(blk);
            let _ = self.free_inode(dir_ino, true);
            self.rollback_dir_insert(dir_alloc);
            return Err(err);
        }

        let mut direct = [0u32; 12];
        direct[0] = blk;
        #[expect(clippy::cast_possible_truncation, reason = "dir mode fits u16")]
        let mode = (file_mode::S_IFDIR | 0o755) as u16;
        let node = Ext2Inode {
            mode,
            uid: 0,
            size: bsz as u32,
            size_high: 0,
            gid: 0,
            links_count: 2,
            blocks_512: (bsz / 512) as u32,
            flags: 0,
            direct,
            indirect: 0,
            double_indirect: 0,
            triple_indirect: 0,
        };
        if let Err(err) = self.write_inode(dir_ino, &node) {
            let _ = self.free_block(blk);
            let _ = self.free_inode(dir_ino, true);
            self.rollback_dir_insert(dir_alloc);
            return Err(err);
        }
        self.commit_dir_insert(parent_ino, dir_alloc, dir_ino, &leaf, FT_DIR, true)
    }

    /// Create a symbolic link at `rel_path` pointing to `target`.
    ///
    /// # Errors
    /// Returns `-EEXIST`, `-ENOENT`, `-EFBIG`, `-ENOSPC`, or `-EIO`.
    pub fn symlink(&mut self, rel_path: &str, target: &str) -> Result<(), i64> {
        let (parent_ino, leaf) = self.resolve_parent(rel_path)?;
        if self.lookup_in_dir(parent_ino, &leaf).is_ok() {
            return Err(-errno::EEXIST);
        }
        let bytes = target.as_bytes();
        if bytes.len() > self.sb.block_size {
            return Err(-errno::ENOTEMPTY);
        }
        let needs_target_block = bytes.len() > 48;
        let slot =
            self.prepare_dir_insert(parent_ino, &leaf, true, usize::from(needs_target_block))?;
        let dir_alloc = self.alloc_dir_insert(slot)?;
        let sym_ino = match self.alloc_inode(false) {
            Ok(ino) => ino,
            Err(err) => {
                self.rollback_dir_insert(dir_alloc);
                return Err(err);
            }
        };
        #[expect(clippy::cast_possible_truncation, reason = "symlink mode fits u16")]
        let mode = (file_mode::S_IFLNK | 0o777) as u16;
        let mut node = Ext2Inode {
            mode,
            uid: 0,
            size: u32::try_from(bytes.len()).map_err(|_| -errno::EINVAL)?,
            size_high: 0,
            gid: 0,
            links_count: 1,
            blocks_512: 0,
            flags: 0,
            direct: [0; 12],
            indirect: 0,
            double_indirect: 0,
            triple_indirect: 0,
        };
        let target_blk = if needs_target_block {
            match self.alloc_block() {
                Ok(blk) => Some(blk),
                Err(err) => {
                    let _ = self.free_inode(sym_ino, false);
                    self.rollback_dir_insert(dir_alloc);
                    return Err(err);
                }
            }
        } else {
            None
        };
        if let Some(blk) = target_blk {
            node.direct[0] = blk;
            node.blocks_512 = (self.sb.block_size / 512) as u32;
            let mut buf = vec![0u8; self.sb.block_size];
            buf[..bytes.len()].copy_from_slice(bytes);
            if let Err(err) = self.write_block(blk, &buf) {
                let _ = self.free_block(blk);
                let _ = self.free_inode(sym_ino, false);
                self.rollback_dir_insert(dir_alloc);
                return Err(err);
            }
        } else {
            let mut raw = [0u8; 48];
            raw[..bytes.len()].copy_from_slice(bytes);
            for (idx, chunk) in raw.as_chunks::<4>().0.iter().enumerate() {
                node.direct[idx] = u32::from_le_bytes(*chunk);
            }
        }
        if let Err(err) = self.write_inode(sym_ino, &node) {
            if let Some(blk) = target_blk {
                let _ = self.free_block(blk);
            }
            let _ = self.free_inode(sym_ino, false);
            self.rollback_dir_insert(dir_alloc);
            return Err(err);
        }
        self.commit_dir_insert(parent_ino, dir_alloc, sym_ino, &leaf, FT_SYMLINK, false)
    }

    /// Create a named pipe (FIFO) at `rel_path`.
    ///
    /// # Errors
    /// Returns `-EEXIST`, `-ENOENT`, `-EFBIG`, `-ENOSPC`, or `-EIO`.
    pub fn create_fifo(&mut self, rel_path: &str, perm: u32) -> Result<(), i64> {
        let (parent_ino, leaf) = self.resolve_parent(rel_path)?;
        if self.lookup_in_dir(parent_ino, &leaf).is_ok() {
            return Err(-errno::EEXIST);
        }
        #[expect(clippy::cast_possible_truncation, reason = "FIFO mode fits u16")]
        self.create_empty_entry(
            parent_ino,
            &leaf,
            (file_mode::S_IFIFO | (perm & 0o7777)) as u16,
            0,
            0,
            FT_FIFO,
        )
    }

    /// Create a hard link at `new_path` pointing to `old_path`.
    ///
    /// # Errors
    /// Returns `-ENOENT`, `-EEXIST`, `-EPERM` (directory), `-EFBIG`, `-ENOSPC`, or `-EIO`.
    pub fn link(&mut self, old_path: &str, new_path: &str) -> Result<(), i64> {
        let target_ino = self.resolve_path(old_path)?;
        let mut target = self.read_inode(target_ino)?;
        if target.is_dir() {
            return Err(-errno::EPERM);
        }
        let (parent_ino, leaf) = self.resolve_parent(new_path)?;
        if self.lookup_in_dir(parent_ino, &leaf).is_ok() {
            return Err(-errno::EEXIST);
        }
        let slot = self.prepare_dir_insert(parent_ino, &leaf, false, 0)?;
        let dir_alloc = self.alloc_dir_insert(slot)?;
        let file_type = target.dir_entry_type();
        target.links_count = target.links_count.saturating_add(1);
        if let Err(err) = self.write_inode(target_ino, &target) {
            self.rollback_dir_insert(dir_alloc);
            return Err(err);
        }
        self.commit_dir_insert(parent_ino, dir_alloc, target_ino, &leaf, file_type, false)
    }

    /// Read the target string of a symbolic link at `rel_path`.
    ///
    /// # Errors
    /// Returns `-ENOENT`, `-EINVAL`, or `-EIO`.
    pub fn readlink(&mut self, rel_path: &str) -> Result<String, i64> {
        let ino = self.resolve_path(rel_path)?;
        let node = self.read_inode(ino)?;
        if !node.is_symlink() {
            return Err(-errno::EINVAL);
        }
        let len = node.size as usize;
        if node.blocks_512 == 0 && len <= 48 {
            let mut raw = [0u8; 48];
            for (idx, val) in node.direct.iter().enumerate() {
                raw[idx * 4..idx * 4 + 4].copy_from_slice(&val.to_le_bytes());
            }
            return core::str::from_utf8(&raw[..len])
                .map(ToString::to_string)
                .map_err(|_| -errno::EIO);
        }
        let mut buf = vec![0u8; len];
        let n = self.read_file(rel_path, 0, &mut buf)?;
        core::str::from_utf8(&buf[..n])
            .map(ToString::to_string)
            .map_err(|_| -errno::EIO)
    }

    fn release_unlinked_inode(&mut self, parent_ino: u32, child_ino: u32) -> Result<(), i64> {
        let node = self.read_inode(child_ino)?;
        if !node.is_dir() && node.links_count > 1 {
            let mut updated = node;
            updated.links_count = updated.links_count.saturating_sub(1);
            return self.write_inode(child_ino, &updated);
        }
        if !(node.is_dir() || node.is_symlink() && node.blocks_512 == 0) {
            self.truncate_file_inode(child_ino)?;
        } else if node.is_dir() {
            self.truncate_file_inode(child_ino)?;
            let mut pnode = self.read_inode(parent_ino)?;
            pnode.links_count = pnode.links_count.saturating_sub(1);
            self.write_inode(parent_ino, &pnode)?;
        }
        self.free_inode(child_ino, node.is_dir())
    }

    /// Unlink a regular file/symlink or remove an empty directory (`rmdir = true`).
    ///
    /// # Errors
    /// Returns `-ENOENT`, `-EISDIR`, `-ENOTDIR`, `-ENOTEMPTY`, or `-EIO`.
    pub fn unlink(&mut self, rel_path: &str, rmdir: bool) -> Result<(), i64> {
        let (parent_ino, leaf) = self.resolve_parent(rel_path)?;
        let child_ino = self.lookup_in_dir(parent_ino, &leaf)?;
        let node = self.read_inode(child_ino)?;
        if node.is_dir() && !rmdir {
            return Err(-errno::EISDIR);
        }
        if !node.is_dir() && rmdir {
            return Err(-errno::ENOTDIR);
        }
        if node.is_dir() && !self.directory_is_empty(&node)? {
            return Err(-errno::ENOTEMPTY);
        }
        self.validate_dir_writable(parent_ino)?;
        if node.is_dir() {
            self.validate_dir_writable(child_ino)?;
        }
        self.clear_dir_index(parent_ino)?;
        let _ = self.remove_dir_entry(parent_ino, &leaf)?;
        self.release_unlinked_inode(parent_ino, child_ino)
    }

    fn truncate_file_inode(&mut self, ino: u32) -> Result<(), i64> {
        let mut node = self.read_inode(ino)?;
        self.truncate_inode_blocks(&mut node, 0)?;
        self.write_inode(ino, &node)
    }

    fn is_ancestor_dir(&mut self, ancestor_ino: u32, mut dir_ino: u32) -> Result<bool, i64> {
        for _ in 0..256 {
            if dir_ino == ancestor_ino {
                return Ok(true);
            }
            if dir_ino == EXT2_ROOT_INO {
                return Ok(false);
            }
            let next = self.lookup_in_dir(dir_ino, "..")?;
            if next == dir_ino {
                return Ok(false);
            }
            dir_ino = next;
        }
        Err(-errno::EIO)
    }

    fn decrement_links_count(&mut self, ino: u32) -> Result<(), i64> {
        let mut node = self.read_inode(ino)?;
        node.links_count = node.links_count.saturating_sub(1);
        self.write_inode(ino, &node)
    }

    #[expect(
        clippy::too_many_arguments,
        reason = "internal helper coordinates in-place rename replacement and rollback"
    )]
    fn rename_replace_existing(
        &mut self,
        old_parent: u32,
        old_leaf: &str,
        new_parent: u32,
        new_leaf: &str,
        child_ino: u32,
        dst_ino: u32,
        ftype: u8,
        cross_parent_dir: bool,
    ) -> Result<(), i64> {
        self.validate_dir_writable(new_parent)?;
        self.clear_dir_index(old_parent)?;
        if new_parent != old_parent {
            self.clear_dir_index(new_parent)?;
        }
        let dst_ftype = self.read_inode(dst_ino)?.dir_entry_type();
        let _ = self.replace_dir_entry(new_parent, new_leaf, child_ino, ftype)?;
        if cross_parent_dir
            && let Err(err) = self.replace_dir_entry(child_ino, "..", new_parent, FT_DIR)
        {
            let _ = self.replace_dir_entry(new_parent, new_leaf, dst_ino, dst_ftype);
            return Err(err);
        }
        if let Err(err) = self.remove_dir_entry(old_parent, old_leaf) {
            if cross_parent_dir {
                let _ = self.replace_dir_entry(child_ino, "..", old_parent, FT_DIR);
            }
            let _ = self.replace_dir_entry(new_parent, new_leaf, dst_ino, dst_ftype);
            return Err(err);
        }
        // For directory replacements (both same-parent and cross-parent), old_parent loses
        // one subdirectory link while new_parent's net link count is unchanged when distinct.
        self.release_unlinked_inode(old_parent, dst_ino)
    }

    /// Rename/move an entry cleanly within the mounted `ext2` partition.
    ///
    /// # Errors
    /// Returns `-ENOENT`, `-EINVAL`, `-EISDIR`, `-ENOTDIR`, `-ENOTEMPTY`, `-EMLINK`,
    /// `-EFBIG`, `-ENOSPC`, `-EROFS`, or `-EIO`.
    pub fn rename(&mut self, old_path: &str, new_path: &str) -> Result<(), i64> {
        let (old_parent, old_leaf) = self.resolve_parent(old_path)?;
        let (new_parent, new_leaf) = self.resolve_parent(new_path)?;
        let child_ino = self.lookup_in_dir(old_parent, &old_leaf)?;
        let child = self.read_inode(child_ino)?;
        if old_parent == new_parent && old_leaf == new_leaf {
            return Ok(());
        }
        if child.is_dir() && self.is_ancestor_dir(child_ino, new_parent)? {
            return Err(-errno::EINVAL);
        }
        let existing_ino = self.lookup_in_dir(new_parent, &new_leaf).ok();
        if existing_ino == Some(child_ino) {
            return Ok(());
        }
        if let Some(dst_ino) = existing_ino {
            let dst = self.read_inode(dst_ino)?;
            if dst.is_dir() && !child.is_dir() {
                return Err(-errno::EISDIR);
            }
            if !dst.is_dir() && child.is_dir() {
                return Err(-errno::ENOTDIR);
            }
            if dst.is_dir() {
                if !self.directory_is_empty(&dst)? {
                    return Err(-errno::ENOTEMPTY);
                }
                self.validate_dir_writable(dst_ino)?;
            }
        }
        let cross_parent_dir = child.is_dir() && old_parent != new_parent;
        if cross_parent_dir {
            self.validate_dir_writable(child_ino)?;
            if self.lookup_in_dir(child_ino, "..").is_err() {
                return Err(-errno::EIO);
            }
            if existing_ino.is_none() && self.read_inode(new_parent)?.links_count >= EXT2_LINK_MAX {
                return Err(-errno::EMLINK);
            }
        }
        self.validate_dir_writable(old_parent)?;
        let ftype = child.dir_entry_type();
        if let Some(dst_ino) = existing_ino {
            return self.rename_replace_existing(
                old_parent,
                &old_leaf,
                new_parent,
                &new_leaf,
                child_ino,
                dst_ino,
                ftype,
                cross_parent_dir,
            );
        }
        let slot = self.prepare_dir_insert(new_parent, &new_leaf, false, 0)?;
        let dir_alloc = self.alloc_dir_insert(slot)?;
        if let Err(err) = self.clear_dir_index(old_parent) {
            self.rollback_dir_insert(dir_alloc);
            return Err(err);
        }
        self.commit_dir_insert(
            new_parent,
            dir_alloc,
            child_ino,
            &new_leaf,
            ftype,
            cross_parent_dir,
        )?;
        if cross_parent_dir
            && let Err(err) = self.replace_dir_entry(child_ino, "..", new_parent, FT_DIR)
        {
            let _ = self.remove_dir_entry(new_parent, &new_leaf);
            let _ = self.decrement_links_count(new_parent);
            return Err(err);
        }
        if let Err(err) = self.remove_dir_entry(old_parent, &old_leaf) {
            if cross_parent_dir {
                let _ = self.replace_dir_entry(child_ino, "..", old_parent, FT_DIR);
            }
            let _ = self.remove_dir_entry(new_parent, &new_leaf);
            if cross_parent_dir {
                let _ = self.decrement_links_count(new_parent);
            }
            return Err(err);
        }
        if cross_parent_dir {
            self.decrement_links_count(old_parent)?;
        }
        Ok(())
    }

    /// Report `StatFs` capacity and free block counts (`EXT2_SUPER_MAGIC = 0xef53`).
    #[must_use]
    pub fn statfs(&self) -> StatFs {
        StatFs {
            f_type: EXT2_SUPER_MAGIC,
            f_bsize: self.sb.block_size as u64,
            f_blocks: u64::from(self.sb.blocks_count),
            f_bfree: u64::from(self.sb.free_blocks_count),
            f_bavail: u64::from(self.sb.free_blocks_count),
            f_files: u64::from(self.sb.inodes_count),
            f_ffree: u64::from(self.sb.free_inodes_count),
            f_namelen: 255,
            f_frsize: self.sb.block_size as u64,
            ..StatFs::default()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct MemDisk {
        sectors: Vec<[u8; SECTOR_SIZE]>,
    }

    impl MemDisk {
        fn new(num_sectors: usize) -> Self {
            Self {
                sectors: vec![[0u8; SECTOR_SIZE]; num_sectors],
            }
        }
    }

    impl BlockDevice for MemDisk {
        fn read_sector(&mut self, lba: u32, buf: &mut [u8; SECTOR_SIZE]) -> Result<(), i64> {
            let idx = lba as usize;
            let s = self.sectors.get(idx).ok_or(-errno::EIO)?;
            buf.copy_from_slice(s);
            Ok(())
        }

        fn write_sector(&mut self, lba: u32, buf: &[u8; SECTOR_SIZE]) -> Result<(), i64> {
            let idx = lba as usize;
            let s = self.sectors.get_mut(idx).ok_or(-errno::EIO)?;
            s.copy_from_slice(buf);
            Ok(())
        }

        fn sector_count(&self) -> u64 {
            self.sectors.len() as u64
        }
    }

    #[test]
    fn legacy_feature_allowlist_and_precedence() {
        let mut sb = [0; SUPERBLOCK_SIZE];
        sb[0x5c] = 0xff;
        assert_eq!(check_legacy_features(&sb), Ok(())); // Revision zero.

        sb[0x4c] = 1;
        sb[0x5c] = 0x20; // dir_index still allows writes to linear directories.
        sb[0x60] = 0x2;
        sb[0x64] = 0x3;
        assert_eq!(check_legacy_features(&sb), Ok(()));

        for (offset, bit, reason) in [
            (0x5c, 0x4, LegacyRefusal::HasJournal),
            (0x60, 0x4, LegacyRefusal::Incompat(0x4)),
            (0x60, 0x40, LegacyRefusal::Incompat(0x40)),
            (0x60, 0x80, LegacyRefusal::Incompat(0x80)),
            (0x60, 0x200, LegacyRefusal::Incompat(0x200)),
            (0x60, 0x8000_0000, LegacyRefusal::Incompat(0x8000_0000)),
            (0x64, 0x8, LegacyRefusal::RoCompat(0x8)),
            (0x64, 0x20, LegacyRefusal::RoCompat(0x20)),
            (0x64, 0x40, LegacyRefusal::RoCompat(0x40)),
            (0x64, 0x400, LegacyRefusal::RoCompat(0x400)),
            (0x64, 0x8000_0000, LegacyRefusal::RoCompat(0x8000_0000)),
        ] {
            let mut unsupported = sb;
            let allowed = u32::from_le_bytes(sb[offset..offset + 4].try_into().unwrap());
            unsupported[offset..offset + 4].copy_from_slice(&(allowed | bit).to_le_bytes());
            assert_eq!(check_legacy_features(&unsupported), Err(reason));
        }

        sb[0x5c] = 0x0c;
        sb[0x60..0x64].copy_from_slice(&0x242u32.to_le_bytes());
        sb[0x64..0x68].copy_from_slice(&0x46bu32.to_le_bytes());
        assert_eq!(check_legacy_features(&sb), Err(LegacyRefusal::HasJournal));
        sb[0x5c] &= !0x4;
        assert_eq!(
            check_legacy_features(&sb),
            Err(LegacyRefusal::Incompat(0x40))
        );
        sb[0x60] |= 0x4;
        assert_eq!(
            check_legacy_features(&sb),
            Err(LegacyRefusal::Incompat(0x4))
        );
    }

    #[test]
    fn probe_and_mount_refuse_a_clean_journaled_volume() {
        let mut disk = MemDisk::new(512);
        format_ext2(&mut disk, 1, 511).unwrap();
        let mbr = &mut disk.sectors[0];
        mbr[510..512].copy_from_slice(&[0x55, 0xaa]);
        mbr[450] = 0x83;
        mbr[454..458].copy_from_slice(&1u32.to_le_bytes());
        mbr[458..462].copy_from_slice(&511u32.to_le_bytes());
        let LegacyProbe::Candidate(part) = probe_legacy_partition(&mut disk) else {
            panic!("expected plain ext2 candidate");
        };

        disk.sectors[3][0x5c] = 0x4;
        assert_eq!(
            probe_legacy_partition(&mut disk),
            LegacyProbe::Refused(part, LegacyRefusal::HasJournal)
        );
        disk.sectors.truncate(5); // No group descriptors are readable.
        assert!(matches!(Ext2Fs::mount(disk, 1), Err(e) if e == -errno::EINVAL));
    }

    #[test]
    fn indexed_directory_mutations_preserve_a_clean_linear_directory() {
        check_indexed_directory_mutations("1024", "1");
        check_indexed_directory_mutations("4096", "0");
    }

    #[expect(
        clippy::too_many_lines,
        reason = "real image setup, mutation and independent fsck validation"
    )]
    fn check_indexed_directory_mutations(block_size: &str, indirect_levels: &str) {
        use std::{fs, io::Write, process::Command};

        struct Cleanup(std::path::PathBuf);
        impl Drop for Cleanup {
            fn drop(&mut self) {
                let _ = fs::remove_dir_all(&self.0);
            }
        }

        let fixture = std::env::temp_dir().join(format!(
            "hatos-ext2-htree-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir(&fixture).unwrap();
        let _cleanup = Cleanup(fixture.clone());
        let image = fixture.join("card.img");
        let run = |tool: &str, args: &[&str], corrected: bool| {
            let output = Command::new(tool)
                .current_dir(&fixture)
                .args(args)
                .output()
                .unwrap();
            assert!(
                output.status.success() || (corrected && output.status.code() == Some(1)),
                "{tool} {args:?}: {} {}",
                String::from_utf8_lossy(&output.stdout),
                String::from_utf8_lossy(&output.stderr)
            );
        };
        run(
            "mke2fs",
            &[
                "-q",
                "-F",
                "-t",
                "ext2",
                "-b",
                block_size,
                "-O",
                "none,filetype,sparse_super,large_file,dir_index",
                "card.img",
                "8192",
            ],
            false,
        );
        fs::write(fixture.join("payload"), b"fixture").unwrap();
        let mut commands = fs::File::create(fixture.join("populate")).unwrap();
        writeln!(
            commands,
            "mkdir /indexed\nmkdir /indexed/empty\nmkdir /indexed/empty-src\nmkdir /bad"
        )
        .unwrap();
        writeln!(
            commands,
            "write payload /outside\nwrite payload /indexed/file"
        )
        .unwrap();
        for n in 0..1800 {
            writeln!(
                commands,
                "write payload /indexed/filler-{n:04}-{}",
                "x".repeat(70)
            )
            .unwrap();
        }
        drop(commands);
        run("debugfs", &["-w", "-f", "populate", "card.img"], false);
        run("e2fsck", &["-fyD", "card.img"], true);
        let tree = Command::new("debugfs")
            .current_dir(&fixture)
            .args(["-R", "htree_dump /indexed", "card.img"])
            .output()
            .unwrap();
        assert!(tree.status.success());
        let tree = String::from_utf8_lossy(&tree.stdout);
        assert!(
            tree.contains(&format!("Indirect levels: {indirect_levels}")),
            "{tree}"
        );

        let bytes = fs::read(&image).unwrap();
        let (sectors, tail) = bytes.as_chunks::<SECTOR_SIZE>();
        assert_eq!(tail, []);
        let mut fs = Ext2Fs::mount(
            MemDisk {
                sectors: sectors.to_vec(),
            },
            0,
        )
        .unwrap();
        let ino = fs.resolve_path("indexed").unwrap();
        assert_ne!(fs.read_inode(ino).unwrap().flags & EXT2_INDEX_FL, 0);
        let before = fs.dev.sectors.clone();
        let oversized = format!("indexed/{}", "n".repeat(256));
        for result in [
            fs.create_file(&oversized, true),
            fs.mkdir(&oversized),
            fs.symlink(&oversized, "target"),
            fs.create_fifo(&oversized, 0o600),
            fs.link("indexed/file", &oversized),
            fs.rename("indexed/file", &oversized),
        ] {
            assert_eq!(result, Err(-errno::EINVAL));
        }
        assert_eq!(fs.dev.sectors, before);
        assert_eq!(fs.rename("indexed/file", "indexed/file"), Ok(()));
        assert_eq!(
            fs.rename("indexed", "indexed/empty/cycle"),
            Err(-errno::EINVAL)
        );
        assert_eq!(fs.dev.sectors, before);

        let empty_ino = fs.resolve_path("indexed/empty").unwrap();
        let empty = fs.read_inode(empty_ino).unwrap();
        let mut empty_block = vec![0; fs.sb.block_size];
        fs.read_block(empty.direct[0], &mut empty_block).unwrap();
        let original_empty = empty_block.clone();
        empty_block[16..18].copy_from_slice(&12u16.to_le_bytes());
        empty_block[24..28]
            .copy_from_slice(&fs.resolve_path("indexed/file").unwrap().to_le_bytes());
        empty_block[28..30].copy_from_slice(&((fs.sb.block_size - 24) as u16).to_le_bytes());
        empty_block[30] = 1;
        empty_block[31] = FT_REG_FILE;
        empty_block[32] = 0xff;
        fs.write_block(empty.direct[0], &empty_block).unwrap();
        let before = fs.dev.sectors.clone();
        assert_eq!(fs.unlink("indexed/empty", true), Err(-errno::ENOTEMPTY));
        assert_eq!(
            fs.rename("indexed/empty-src", "indexed/empty"),
            Err(-errno::ENOTEMPTY)
        );
        assert_eq!(fs.dev.sectors, before);
        empty_block[32] = b'.';
        fs.write_block(empty.direct[0], &empty_block).unwrap();
        let before = fs.dev.sectors.clone();
        assert_eq!(fs.unlink("indexed/empty", true), Err(-errno::ENOTEMPTY));
        assert_eq!(fs.dev.sectors, before);
        empty_block[30] = 2;
        empty_block[32..34].copy_from_slice(b"..");
        fs.write_block(empty.direct[0], &empty_block).unwrap();
        let before = fs.dev.sectors.clone();
        assert_eq!(fs.unlink("indexed/empty", true), Err(-errno::ENOTEMPTY));
        assert_eq!(fs.dev.sectors, before);
        fs.write_block(empty.direct[0], &original_empty).unwrap();

        let bad_ino = fs.resolve_path("bad").unwrap();
        let bad = fs.read_inode(bad_ino).unwrap();
        let mut bad_indexed = bad;
        bad_indexed.flags |= EXT2_INDEX_FL;
        fs.write_inode(bad_ino, &bad_indexed).unwrap();
        let mut bad_block = vec![0; fs.sb.block_size];
        fs.read_block(bad.direct[0], &mut bad_block).unwrap();
        let original_bad = bad_block.clone();
        bad_block[4..6].copy_from_slice(&0u16.to_le_bytes());
        fs.write_block(bad.direct[0], &bad_block).unwrap();
        let before = fs.dev.sectors.clone();
        assert_eq!(fs.rename("indexed/file", "bad/new"), Err(-errno::EROFS));
        assert_eq!(fs.dev.sectors, before);
        fs.write_block(bad.direct[0], &original_bad).unwrap();
        fs.write_inode(bad_ino, &bad).unwrap();

        let original = fs.read_inode(ino).unwrap();
        let mut unsupported = original;
        unsupported.size = ((13 + fs.sb.block_size / 4) * fs.sb.block_size) as u32;
        fs.write_inode(ino, &unsupported).unwrap();
        let before = fs.dev.sectors.clone();
        assert_eq!(
            fs.create_file("indexed/oversized-dir", true),
            Err(-errno::EROFS)
        );
        assert_eq!(fs.dev.sectors, before);
        fs.write_inode(ino, &original).unwrap();

        let root_block = original.direct[0];
        let mut block = vec![0; fs.sb.block_size];
        fs.read_block(root_block, &mut block).unwrap();
        let good_block = block.clone();
        block[4..6].copy_from_slice(&0u16.to_le_bytes());
        fs.write_block(root_block, &block).unwrap();
        let before = fs.dev.sectors.clone();
        assert_eq!(
            fs.create_file("indexed/corrupt-dir", true),
            Err(-errno::EROFS)
        );
        assert_eq!(fs.dev.sectors, before);
        fs.write_block(root_block, &good_block).unwrap();

        fs.create_file("indexed/new", true).unwrap();
        assert_eq!(fs.read_inode(ino).unwrap().flags & EXT2_INDEX_FL, 0);
        let maximum_name = format!("indexed/{}", "m".repeat(255));
        fs.create_file(&maximum_name, true).unwrap();
        fs.unlink(&maximum_name, false).unwrap();
        fs.mkdir("indexed/new-dir").unwrap();
        fs.symlink("indexed/link", "file").unwrap();
        fs.unlink("indexed/file", false).unwrap();
        fs.unlink("indexed/empty", true).unwrap();
        fs.rename("indexed/new", "moved").unwrap();
        fs.rename("outside", "indexed/moved-in").unwrap();
        assert_eq!(fs.list_dir("indexed").unwrap().len(), 1804);
        assert_eq!(fs.write_file("indexed/moved-in", 0, b"x"), Ok(1));
        fs.create_file("linear", true).unwrap();
        fs::write(&image, fs.dev.sectors.as_flattened()).unwrap();
        run("e2fsck", &["-fn", "card.img"], false);
    }

    #[test]
    fn ext2_format_crud_symlinks_permissions_and_remount() {
        let mut disk = MemDisk::new(1024);
        format_ext2(&mut disk, 100, 512).expect("format ext2");
        let mut fs = Ext2Fs::mount(disk, 100).expect("mount ext2");
        assert_eq!(fs.statfs().f_type, EXT2_SUPER_MAGIC);

        fs.mkdir("work").expect("mkdir");
        fs.create_file_with_cred("work/secret.txt", 0o640, 1000, 1000, true)
            .expect("create");
        let payload: Vec<u8> = (0..18_000u32).map(|i| (i & 0xff) as u8).collect();
        assert_eq!(fs.write_file("work/secret.txt", 0, &payload), Ok(18_000));
        let st = fs.stat("work/secret.txt").expect("stat");
        assert_eq!(st.st_uid, 1000);
        assert_eq!(st.st_gid, 1000);
        assert_eq!(st.st_mode & 0o777, 0o640);
        assert_eq!(st.st_size, 18_000);

        fs.symlink("work/link", "secret.txt").expect("symlink");
        assert_eq!(fs.readlink("work/link").as_deref(), Ok("secret.txt"));

        fs.rename("work/secret.txt", "work/renamed.txt")
            .expect("rename");
        let disk = fs.dev;
        let mut fs2 = Ext2Fs::mount(disk, 100).expect("remount");
        let mut read_back = vec![0u8; 18_000];
        assert_eq!(
            fs2.read_file("work/renamed.txt", 0, &mut read_back),
            Ok(18_000)
        );
        assert_eq!(read_back, payload);

        fs2.unlink("work/link", false).expect("unlink symlink");
        fs2.unlink("work/renamed.txt", false).expect("unlink file");
        fs2.unlink("work", true).expect("rmdir");
        assert_eq!(fs2.list_dir("").expect("root").len(), 0);
    }

    #[test]
    fn ext2_hard_links_and_fifos_update_nlink_and_mode() {
        let mut disk = MemDisk::new(1024);
        format_ext2(&mut disk, 100, 512).expect("format ext2");
        let mut fs = Ext2Fs::mount(disk, 100).expect("mount");
        fs.create_file("orig.txt", true).unwrap();
        fs.write_file("orig.txt", 0, b"data").unwrap();
        fs.link("orig.txt", "hard.txt").unwrap();
        assert_eq!(fs.stat("orig.txt").unwrap().st_nlink, 2);
        assert_eq!(fs.stat("hard.txt").unwrap().st_nlink, 2);
        fs.unlink("orig.txt", false).unwrap();
        assert_eq!(fs.stat("hard.txt").unwrap().st_nlink, 1);

        fs.create_fifo("myfifo", 0o640).unwrap();
        let st = fs.stat("myfifo").unwrap();
        assert_eq!(st.st_mode & file_mode::S_IFMT, file_mode::S_IFIFO);
    }

    #[test]
    fn ext2_rename_rejects_cycles_and_type_mismatches() {
        let mut disk = MemDisk::new(1024);
        format_ext2(&mut disk, 100, 512).expect("format ext2");
        let mut fs = Ext2Fs::mount(disk, 100).expect("mount");
        fs.mkdir("dir").unwrap();
        fs.mkdir("dir/sub").unwrap();
        fs.mkdir("nonempty").unwrap();
        fs.create_file("nonempty/item", true).unwrap();
        fs.create_file("reg", true).unwrap();

        assert_eq!(fs.rename("reg", "reg"), Ok(()));
        assert_eq!(fs.rename("dir", "dir/sub/into_self"), Err(-errno::EINVAL));
        assert_eq!(fs.rename("dir", "reg"), Err(-errno::ENOTDIR));
        assert_eq!(fs.rename("reg", "dir"), Err(-errno::EISDIR));
        assert_eq!(fs.rename("dir", "nonempty"), Err(-errno::ENOTEMPTY));
        assert!(fs.stat("reg").is_ok());
        assert!(fs.stat("nonempty/item").is_ok());
    }

    struct RealExt2Fixture {
        dir: std::path::PathBuf,
        image: std::path::PathBuf,
    }

    impl RealExt2Fixture {
        fn create(tag: &str, block_size: &str, blocks: &str, extra_mke2fs: &[&str]) -> Self {
            use std::fs;
            let dir = std::env::temp_dir().join(format!(
                "hatos-ext2-{tag}-{}-{}",
                std::process::id(),
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .unwrap()
                    .as_nanos()
            ));
            fs::create_dir(&dir).unwrap();
            let fixture = Self {
                image: dir.join("card.img"),
                dir,
            };
            let mut args = vec![
                "-q",
                "-F",
                "-t",
                "ext2",
                "-b",
                block_size,
                "-O",
                "none,filetype,sparse_super,large_file,dir_index",
            ];
            args.extend_from_slice(extra_mke2fs);
            args.push("card.img");
            args.push(blocks);
            fixture.run("mke2fs", &args, false);
            fixture
        }

        fn run(&self, tool: &str, args: &[&str], corrected: bool) {
            let output = std::process::Command::new(tool)
                .current_dir(&self.dir)
                .args(args)
                .output()
                .unwrap();
            assert!(
                output.status.success() || (corrected && output.status.code() == Some(1)),
                "{tool} {args:?}: {} {}",
                String::from_utf8_lossy(&output.stdout),
                String::from_utf8_lossy(&output.stderr)
            );
        }

        fn populate_indexed_dir(&self, filler_count: usize, extra_cmds: &str) {
            use std::{fs, io::Write};
            fs::write(self.dir.join("payload"), b"fixture-data").unwrap();
            let mut cmds = fs::File::create(self.dir.join("populate")).unwrap();
            writeln!(
                cmds,
                "mkdir /indexed\nmkdir /indexed/empty-src\nmkdir /indexed/empty-dst\n\
                 write payload /outside\nwrite payload /indexed/file"
            )
            .unwrap();
            if !extra_cmds.is_empty() {
                writeln!(cmds, "{extra_cmds}").unwrap();
            }
            for n in 0..filler_count {
                writeln!(
                    cmds,
                    "write payload /indexed/filler-{n:04}-{}",
                    "x".repeat(70)
                )
                .unwrap();
            }
            drop(cmds);
            self.run("debugfs", &["-w", "-f", "populate", "card.img"], false);
            self.run("e2fsck", &["-fyD", "card.img"], true);
            let dump = std::process::Command::new("debugfs")
                .current_dir(&self.dir)
                .args(["-R", "htree_dump /indexed", "card.img"])
                .output()
                .unwrap();
            assert!(dump.status.success());
            let dump = String::from_utf8_lossy(&dump.stdout);
            assert!(dump.contains("Indirect levels:"), "{dump}");
        }

        fn mount(&self) -> Ext2Fs<MemDisk> {
            let bytes = std::fs::read(&self.image).unwrap();
            let (sectors, tail) = bytes.as_chunks::<SECTOR_SIZE>();
            assert_eq!(tail, []);
            Ext2Fs::mount(
                MemDisk {
                    sectors: sectors.to_vec(),
                },
                0,
            )
            .unwrap()
        }

        fn write_and_fsck(&self, fs: &Ext2Fs<MemDisk>) {
            std::fs::write(&self.image, fs.dev.sectors.as_flattened()).unwrap();
            self.run("e2fsck", &["-fn", "card.img"], false);
        }
    }

    impl Drop for RealExt2Fixture {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.dir);
        }
    }

    fn pack_1k_dir(
        fs: &mut Ext2Fs<MemDisk>,
        dir_name: &str,
        targets: &[&str],
        num_blocks: usize,
        first_entry_name: Option<&str>,
    ) -> String {
        let mut first = String::new();
        for blk in 0..num_blocks {
            let name_len = if blk == 0 { 240 } else { 248 };
            for slot in 0..4 {
                let idx = blk * 4 + slot;
                let entry = if idx == 0
                    && let Some(custom) = first_entry_name
                {
                    assert_eq!(custom.len(), name_len);
                    custom.to_string()
                } else {
                    let prefix = format!("e{idx:04}-");
                    format!("{prefix}{}", "p".repeat(name_len - prefix.len()))
                };
                if idx == 0 {
                    first.clone_from(&entry);
                }
                let path = format!("{dir_name}/{entry}");
                fs.link(targets[idx % targets.len()], &path).unwrap();
            }
        }
        let dir_ino = fs.resolve_path(dir_name).unwrap();
        assert_eq!(
            fs.read_inode(dir_ino).unwrap().size as usize,
            num_blocks * 1024
        );
        first
    }

    fn drain_blocks_until(fs: &mut Ext2Fs<MemDisk>, path: &str, leave_free: u64) {
        let mut offset = usize::try_from(fs.stat(path).unwrap().st_size).unwrap();
        let chunk = [0x5au8; 1024];
        while fs.statfs().f_bfree > leave_free {
            let remaining = fs.statfs().f_bfree - leave_free;
            if remaining == 1 && offset == 12 * 1024 {
                // Avoid needing an indirect block when only 1 block remains to consume.
                break;
            }
            fs.write_file(path, offset, &chunk).unwrap();
            offset += chunk.len();
        }
    }

    #[test]
    #[expect(
        clippy::too_many_lines,
        reason = "real-image ENOSPC, partial-allocation and replacement verification with e2fsck"
    )]
    fn indexed_directory_enospc_and_partial_alloc_preserve_metadata() {
        let fixture = RealExt2Fixture::create("enospc", "1024", "4096", &["-N", "1024"]);
        fixture.populate_indexed_dir(
            600,
            "mkdir /full1\nmkdir /boundary12\nmkdir /drain\nwrite payload /t0\nwrite payload /t1",
        );
        let mut fs = fixture.mount();
        let indexed_ino = fs.resolve_path("indexed").unwrap();
        assert_ne!(fs.read_inode(indexed_ino).unwrap().flags & EXT2_INDEX_FL, 0);

        let existing_name = format!("existing-{}", "e".repeat(231));
        fs.create_file(&format!("full1/{existing_name}"), true)
            .unwrap();
        fs.write_file(&format!("full1/{existing_name}"), 0, b"old-target")
            .unwrap();
        // Fill remaining 3 slots of block 0 in /full1 so no entry fits without appending block 1.
        for slot in 1..4 {
            let entry = format!("f{slot:04}-{}", "f".repeat(234));
            fs.link("t0", &format!("full1/{entry}")).unwrap();
        }
        let full1_ino = fs.resolve_path("full1").unwrap();
        assert_eq!(fs.read_inode(full1_ino).unwrap().size, 1024);

        pack_1k_dir(&mut fs, "boundary12", &["t0", "t1"], 12, None);
        let boundary_ino = fs.resolve_path("boundary12").unwrap();
        assert_eq!(fs.read_inode(boundary_ino).unwrap().indirect, 0);

        // Create a 12-block file with indirect == 0 to also test data_block_ensure at 1 free block.
        fs.create_file("drain/twelve", true).unwrap();
        fs.write_file("drain/twelve", 0, &[0x33u8; 12 * 1024])
            .unwrap();
        let twelve_ino = fs.resolve_path("drain/twelve").unwrap();
        assert_eq!(fs.read_inode(twelve_ino).unwrap().indirect, 0);

        // Drain free blocks down to 1 using multi-block drain files.
        let mut drain_idx = 0usize;
        while fs.statfs().f_bfree > 1 {
            let name = format!("drain/b{drain_idx}");
            fs.create_file(&name, true).unwrap();
            let limit = 12 * 1024;
            let mut off = 0usize;
            while fs.statfs().f_bfree > 1 && off < limit {
                fs.write_file(&name, off, &[0x11u8; 1024]).unwrap();
                off += 1024;
            }
            drain_idx += 1;
        }
        assert_eq!(fs.statfs().f_bfree, 1);
        fixture.write_and_fsck(&fs);

        // Partial allocation ENOSPC: 1 free block when 2 blocks are needed (indirect + new dir block,
        // or child dir/slow symlink + 1 dir append block).
        let before = fs.dev.sectors.clone();
        let before_statfs = fs.statfs();
        let before_outside = fs.stat("outside").unwrap();
        let before_indexed_len = fs.list_dir("indexed").unwrap().len();
        let before_boundary_len = fs.list_dir("boundary12").unwrap().len();

        assert_eq!(fs.create_file("boundary12/x", true), Err(-errno::ENOSPC));
        assert_eq!(
            fs.create_fifo("boundary12/fifo", 0o600),
            Err(-errno::ENOSPC)
        );
        assert_eq!(fs.link("outside", "boundary12/hl"), Err(-errno::ENOSPC));
        assert_eq!(
            fs.rename("indexed/file", "boundary12/moved"),
            Err(-errno::ENOSPC)
        );
        assert_eq!(fs.mkdir("full1/sub"), Err(-errno::ENOSPC));
        assert_eq!(
            fs.symlink("full1/slow", &"s".repeat(80)),
            Err(-errno::ENOSPC)
        );
        assert_eq!(
            fs.write_file("drain/twelve", 12 * 1024, b"x"),
            Err(-errno::ENOSPC)
        );
        assert_eq!(fs.dev.sectors, before);
        assert_ne!(fs.read_inode(indexed_ino).unwrap().flags & EXT2_INDEX_FL, 0);
        assert_eq!(fs.read_inode(boundary_ino).unwrap().indirect, 0);
        assert_eq!(
            fs.stat("outside").unwrap().st_nlink,
            before_outside.st_nlink
        );
        assert_eq!(fs.statfs().f_bfree, before_statfs.f_bfree);
        assert_eq!(fs.statfs().f_ffree, before_statfs.f_ffree);
        assert_eq!(fs.list_dir("indexed").unwrap().len(), before_indexed_len);
        assert_eq!(
            fs.list_dir("boundary12").unwrap().len(),
            before_boundary_len
        );

        // Partial allocation ENOSPC: 2 free blocks when 3 blocks are needed (child + indirect + dir).
        let last_drain = format!("drain/b{}", drain_idx - 1);
        let cur_len = usize::try_from(fs.stat(&last_drain).unwrap().st_size).unwrap();
        fs.truncate_file(&last_drain, cur_len - 1024).unwrap();
        assert_eq!(fs.statfs().f_bfree, 2);
        let before = fs.dev.sectors.clone();
        assert_eq!(fs.mkdir("boundary12/sub"), Err(-errno::ENOSPC));
        assert_eq!(
            fs.symlink("boundary12/slow", &"s".repeat(80)),
            Err(-errno::ENOSPC)
        );
        assert_eq!(fs.dev.sectors, before);
        fixture.write_and_fsck(&fs);

        // Zero free blocks ENOSPC (while free inodes remain).
        drain_blocks_until(&mut fs, &last_drain, 0);
        assert_eq!(fs.statfs().f_bfree, 0);
        assert!(fs.statfs().f_ffree > 0);
        let before = fs.dev.sectors.clone();
        assert_eq!(fs.mkdir("indexed/no-blk-dir"), Err(-errno::ENOSPC));
        assert_eq!(
            fs.symlink("indexed/no-blk-slow", &"s".repeat(80)),
            Err(-errno::ENOSPC)
        );
        assert_eq!(fs.create_file("full1/no-blk", true), Err(-errno::ENOSPC));
        assert_eq!(
            fs.create_fifo("full1/no-blk-fifo", 0o600),
            Err(-errno::ENOSPC)
        );
        assert_eq!(fs.link("outside", "full1/no-blk-hl"), Err(-errno::ENOSPC));
        assert_eq!(
            fs.rename("indexed/file", "full1/no-blk-mv"),
            Err(-errno::ENOSPC)
        );
        assert_eq!(fs.dev.sectors, before);
        assert_ne!(fs.read_inode(indexed_ino).unwrap().flags & EXT2_INDEX_FL, 0);
        fixture.write_and_fsck(&fs);

        // Zero free inodes ENOSPC (with free blocks available).
        fs.truncate_file(&last_drain, 0).unwrap();
        assert!(fs.statfs().f_bfree > 0);
        let mut ino_idx = 0usize;
        while fs.statfs().f_ffree > 0 {
            fs.create_file(&format!("drain/i{ino_idx}"), true).unwrap();
            ino_idx += 1;
        }
        assert_eq!(fs.statfs().f_ffree, 0);
        let before = fs.dev.sectors.clone();
        assert_eq!(fs.create_file("indexed/no-ino", true), Err(-errno::ENOSPC));
        assert_eq!(fs.mkdir("indexed/no-ino-dir"), Err(-errno::ENOSPC));
        assert_eq!(
            fs.symlink("indexed/no-ino-fast", "short"),
            Err(-errno::ENOSPC)
        );
        assert_eq!(
            fs.symlink("indexed/no-ino-slow", &"s".repeat(80)),
            Err(-errno::ENOSPC)
        );
        assert_eq!(
            fs.create_fifo("indexed/no-ino-fifo", 0o600),
            Err(-errno::ENOSPC)
        );
        assert_eq!(fs.dev.sectors, before);
        assert_ne!(fs.read_inode(indexed_ino).unwrap().flags & EXT2_INDEX_FL, 0);
        fixture.write_and_fsck(&fs);

        // Drain blocks back to 0 so BOTH f_bfree == 0 and f_ffree == 0, then verify in-place
        // rename replacement succeeds cleanly for both files and empty directories.
        let mut ref_idx = drain_idx - 1;
        while fs.statfs().f_bfree > 0 {
            let p = format!("drain/b{ref_idx}");
            let mut off = usize::try_from(fs.stat(&p).unwrap().st_size).unwrap();
            while fs.statfs().f_bfree > 0 && off < 12 * 1024 {
                fs.write_file(&p, off, &[0x22u8; 1024]).unwrap();
                off += 1024;
            }
            if ref_idx == 0 {
                break;
            }
            ref_idx -= 1;
        }
        assert_eq!(fs.statfs().f_bfree, 0);
        assert_eq!(fs.statfs().f_ffree, 0);

        fs.rename("indexed/empty-src", "indexed/empty-dst").unwrap();
        assert_eq!(fs.stat("indexed/empty-src").err(), Some(-errno::ENOENT));
        assert!(fs.stat("indexed/empty-dst").is_ok());

        let dst_path = format!("full1/{existing_name}");
        fs.rename("indexed/file", &dst_path).unwrap();
        assert_eq!(fs.stat("indexed/file").err(), Some(-errno::ENOENT));
        let mut content = [0u8; 12];
        assert_eq!(fs.read_file(&dst_path, 0, &mut content), Ok(12));
        assert_eq!(&content, b"fixture-data");
        assert_eq!(fs.read_inode(indexed_ino).unwrap().flags & EXT2_INDEX_FL, 0);
        fixture.write_and_fsck(&fs);
    }

    #[test]
    #[expect(
        clippy::too_many_lines,
        reason = "real-image double-indirect directory growth, ENOSPC, EFBIG, and replacement checks"
    )]
    fn ext2_directory_efbig_preserves_index_and_metadata_and_allows_replacement() {
        let fixture = RealExt2Fixture::create("efbig", "1024", "4096", &["-N", "1024"]);
        fixture.populate_indexed_dir(
            600,
            "mkdir /maxdir\nmkdir /drain\nwrite payload /t0\nwrite payload /t1\nwrite payload /t2\nwrite payload /t3",
        );
        let mut fs = fixture.mount();
        let indexed_ino = fs.resolve_path("indexed").unwrap();
        assert_ne!(fs.read_inode(indexed_ino).unwrap().flags & EXT2_INDEX_FL, 0);

        // Pack /maxdir to the single-indirect boundary (12 + 256 = 268 blocks).
        let first_entry = pack_1k_dir(&mut fs, "maxdir", &["t0", "t1", "t2", "t3"], 268, None);
        let maxdir_ino = fs.resolve_path("maxdir").unwrap();
        assert_eq!(fs.read_inode(maxdir_ino).unwrap().double_indirect, 0);
        fixture.write_and_fsck(&fs);

        // 1. Growing /maxdir past 268 blocks allocates double_indirect + L1 + data (3 blocks).
        // First verify partial-allocation ENOSPC when only 2 free blocks remain.
        let mut drain_idx = 0usize;
        while fs.statfs().f_bfree > 2 {
            let name = format!("drain/d{drain_idx}");
            fs.create_file(&name, true).unwrap();
            let mut off = 0usize;
            while fs.statfs().f_bfree > 2 && off < 12 * 1024 {
                fs.write_file(&name, off, &[0x44u8; 1024]).unwrap();
                off += 1024;
            }
            drain_idx += 1;
        }
        assert_eq!(fs.statfs().f_bfree, 2);
        let before = fs.dev.sectors.clone();
        assert_eq!(
            fs.create_file("maxdir/dind-fail", true),
            Err(-errno::ENOSPC)
        );
        assert_eq!(
            fs.link("outside", "maxdir/dind-fail-hl"),
            Err(-errno::ENOSPC)
        );
        assert_eq!(
            fs.rename("indexed/file", "maxdir/dind-fail-mv"),
            Err(-errno::ENOSPC)
        );
        assert_eq!(fs.dev.sectors, before);
        assert_ne!(fs.read_inode(indexed_ino).unwrap().flags & EXT2_INDEX_FL, 0);
        assert_eq!(fs.read_inode(maxdir_ino).unwrap().double_indirect, 0);

        // Free space and grow /maxdir into its first double-indirect block (block 268).
        for idx in 0..drain_idx {
            fs.unlink(&format!("drain/d{idx}"), false).unwrap();
        }
        fs.create_file("maxdir/in-double-indirect", true).unwrap();
        let maxdir_node = fs.read_inode(maxdir_ino).unwrap();
        assert_ne!(maxdir_node.double_indirect, 0);
        assert_eq!(maxdir_node.size as usize, 269 * 1024);
        assert!(fs.stat("maxdir/in-double-indirect").is_ok());
        fixture.write_and_fsck(&fs);

        // 2. Verify EFBIG at the true max_dir_blocks limit preserves HTree flags and metadata.
        // Pack /maxdir's 269th block too so no slot has slack, then simulate max_dir_blocks size.
        fs.unlink("maxdir/in-double-indirect", false).unwrap();
        let saved_maxdir = fs.read_inode(maxdir_ino).unwrap();
        let max_dir_bytes = (fs.max_dir_blocks() * fs.sb.block_size) as u32;
        // Build a compact 1-block packed directory at /fullcap with size set to max_dir_bytes.
        fs.mkdir("fullcap").unwrap();
        let fullcap_first = pack_1k_dir(&mut fs, "fullcap", &["t0"], 1, None);
        let fullcap_ino = fs.resolve_path("fullcap").unwrap();
        let saved_fullcap = fs.read_inode(fullcap_ino).unwrap();
        let mut at_limit = saved_fullcap;
        at_limit.size = max_dir_bytes;
        fs.write_inode(fullcap_ino, &at_limit).unwrap();
        assert_eq!(
            fs.plan_dir_insert(fullcap_ino, "overflow"),
            Err(-errno::EFBIG)
        );
        let before = fs.dev.sectors.clone();
        let before_statfs = fs.statfs();
        let before_outside = fs.stat("outside").unwrap();
        assert_eq!(fs.create_file("fullcap/overflow", true), Err(-errno::EFBIG));
        assert_eq!(fs.mkdir("fullcap/overflow-dir"), Err(-errno::EFBIG));
        assert_eq!(
            fs.symlink("fullcap/overflow-fast", "short"),
            Err(-errno::EFBIG)
        );
        assert_eq!(
            fs.symlink("fullcap/overflow-slow", &"s".repeat(80)),
            Err(-errno::EFBIG)
        );
        assert_eq!(
            fs.create_fifo("fullcap/overflow-fifo", 0o600),
            Err(-errno::EFBIG)
        );
        assert_eq!(
            fs.link("outside", "fullcap/overflow-link"),
            Err(-errno::EFBIG)
        );
        assert_eq!(
            fs.rename("indexed/file", "fullcap/overflow-move"),
            Err(-errno::EFBIG)
        );
        assert_eq!(fs.dev.sectors, before);
        assert_ne!(fs.read_inode(indexed_ino).unwrap().flags & EXT2_INDEX_FL, 0);
        assert_eq!(
            fs.stat("outside").unwrap().st_nlink,
            before_outside.st_nlink
        );
        assert_eq!(fs.statfs().f_bfree, before_statfs.f_bfree);
        assert_eq!(fs.statfs().f_ffree, before_statfs.f_ffree);
        // Restore valid size before replacement and e2fsck.
        fs.write_inode(fullcap_ino, &saved_fullcap).unwrap();
        fs.write_inode(maxdir_ino, &saved_maxdir).unwrap();
        fixture.write_and_fsck(&fs);

        // Replacement rename into a packed double-indirect directory succeeds in place.
        let dst_path = format!("maxdir/{first_entry}");
        fs.rename("indexed/file", &dst_path).unwrap();
        assert_eq!(fs.stat("indexed/file").err(), Some(-errno::ENOENT));
        let mut content = [0u8; 12];
        assert_eq!(fs.read_file(&dst_path, 0, &mut content), Ok(12));
        assert_eq!(&content, b"fixture-data");
        assert!(fs.stat(&format!("fullcap/{fullcap_first}")).is_ok());
        fixture.write_and_fsck(&fs);
    }

    struct FailWriteDisk {
        inner: MemDisk,
        fail_range: Option<(usize, usize)>,
        writes_seen: usize,
    }

    impl BlockDevice for FailWriteDisk {
        fn read_sector(&mut self, lba: u32, buf: &mut [u8; SECTOR_SIZE]) -> Result<(), i64> {
            self.inner.read_sector(lba, buf)
        }

        fn write_sector(&mut self, lba: u32, buf: &[u8; SECTOR_SIZE]) -> Result<(), i64> {
            let cur = self.writes_seen;
            self.writes_seen += 1;
            if let Some((start, end)) = self.fail_range
                && (start..end).contains(&cur)
            {
                return Err(-errno::EIO);
            }
            self.inner.write_sector(lba, buf)
        }

        fn sector_count(&self) -> u64 {
            self.inner.sector_count()
        }
    }

    #[test]
    fn ext2_partial_alloc_rollback_and_fifo_rename_preserve_consistency() {
        let mut disk = MemDisk::new(1024);
        format_ext2(&mut disk, 100, 512).unwrap();
        let mut fs = Ext2Fs::mount(disk, 100).unwrap();
        fs.create_fifo("pipe-a", 0o640).unwrap();
        fs.rename("pipe-a", "pipe-b").unwrap();
        assert_eq!(
            fs.stat("pipe-b").unwrap().st_mode & file_mode::S_IFMT,
            file_mode::S_IFIFO
        );

        // Exercise direct rollback of alloc_dir_insert when only 1 block can be allocated
        // (the indirect block allocates, the data block hits ENOSPC, and rollback frees indirect).
        fs.create_file("fill", true).unwrap();
        let mut off = 0usize;
        while fs.statfs().f_bfree > 1 {
            if fs.statfs().f_bfree == 2 && off == 12 * 1024 {
                break;
            }
            fs.write_file("fill", off, &[0u8; 1024]).unwrap();
            off += 1024;
        }
        if fs.statfs().f_bfree == 2 {
            fs.create_file("one", true).unwrap();
            fs.write_file("one", 0, &[0u8; 1024]).unwrap();
        }
        assert_eq!(fs.statfs().f_bfree, 1);
        assert_eq!(
            fs.alloc_dir_insert(DirInsertSlot::Append {
                logical_blk: 12,
                indirect_blocks: 1,
            }),
            Err(-errno::ENOSPC)
        );
        assert_eq!(fs.statfs().f_bfree, 1);

        // Verify rollback_dir_insert frees both indirect and data blocks cleanly.
        fs.truncate_file("fill", 0).unwrap();
        let free_before = fs.statfs().f_bfree;
        let alloc = fs
            .alloc_dir_insert(DirInsertSlot::Append {
                logical_blk: 12,
                indirect_blocks: 1,
            })
            .unwrap();
        assert_eq!(fs.statfs().f_bfree, free_before - 2);
        fs.rollback_dir_insert(alloc);
        assert_eq!(fs.statfs().f_bfree, free_before);

        // Also test single-write I/O failure during data_block_ensure indirect write.
        let mut node = Ext2Inode {
            mode: (file_mode::S_IFREG | 0o644) as u16,
            uid: 0,
            size: 12 * 1024,
            size_high: 0,
            gid: 0,
            links_count: 1,
            blocks_512: 24,
            flags: 0,
            direct: [0; 12],
            indirect: 0,
            double_indirect: 0,
            triple_indirect: 0,
        };
        let fail_disk = FailWriteDisk {
            inner: fs.dev,
            fail_range: Some((14, 15)), // 7 writes per alloc_block (zero+bitmap+sb+bgdt), fail indirect table write.
            writes_seen: 0,
        };
        let mut fs_fail = Ext2Fs::mount(fail_disk, 100).unwrap();
        assert_eq!(fs_fail.data_block_ensure(&mut node, 12), Err(-errno::EIO));
        assert_eq!(node.indirect, 0);
        assert_eq!(node.blocks_512, 24);
        assert_eq!(fs_fail.statfs().f_bfree, free_before);
    }

    #[test]
    fn ext2_existing_indirect_table_alloc_block_and_commit_rollbacks() {
        let mut disk = MemDisk::new(1024);
        format_ext2(&mut disk, 100, 512).unwrap();
        let mut fs = Ext2Fs::mount(disk, 100).unwrap();

        // 1. Existing indirect table on a sparse 1 KiB file with a hole at logical block 13.
        fs.create_file("sparse", true).unwrap();
        fs.write_file("sparse", 12 * 1024, b"a").unwrap();
        let sparse_ino = fs.resolve_path("sparse").unwrap();
        let mut node = fs.read_inode(sparse_ino).unwrap();
        assert_ne!(node.indirect, 0);
        assert_eq!(fs.data_block_get(&node, 13), Ok(0));

        // 1a. Fail only the second sector write of write_block(node.indirect):
        // sector 0 persisted the pointer at offset 4, then sector 1 fails; rollback
        // restores zero in the indirect table and frees the allocated block.
        let free_before = fs.statfs().f_bfree;
        let fail_disk = FailWriteDisk {
            inner: fs.dev,
            fail_range: Some((8, 9)), // 7 writes for alloc_block + sector 0 of indirect, fail sector 1.
            writes_seen: 0,
        };
        let mut fs_fail = Ext2Fs::mount(fail_disk, 100).unwrap();
        assert_eq!(fs_fail.data_block_ensure(&mut node, 13), Err(-errno::EIO));
        assert_eq!(fs_fail.data_block_get(&node, 13), Ok(0));
        assert_eq!(fs_fail.statfs().f_bfree, free_before);

        // 1b. Fail sector 1 of write_block(node.indirect) AND fail restoration writes too:
        // the pointer in sector 0 reached disk and could not be cleared, so the block
        // must remain allocated rather than being freed for another file.
        let fail_disk = FailWriteDisk {
            inner: fs_fail.dev.inner,
            fail_range: Some((8, 12)), // Fail sector 1 and the restoration rewrite.
            writes_seen: 0,
        };
        let mut fs_fail = Ext2Fs::mount(fail_disk, 100).unwrap();
        assert_eq!(fs_fail.data_block_ensure(&mut node, 13), Err(-errno::EIO));
        let persisted_ptr = fs_fail.data_block_get(&node, 13).unwrap();
        assert_ne!(persisted_ptr, 0);
        assert_eq!(fs_fail.statfs().f_bfree, free_before - 1);
        // A subsequent allocation must not return the still-referenced block.
        fs_fail.dev.fail_range = None;
        let next_blk = fs_fail.alloc_block().unwrap();
        assert_ne!(next_blk, persisted_ptr);
        fs_fail.free_block(next_blk).unwrap();
        fs_fail.free_block(persisted_ptr).unwrap();

        // 2. alloc_block failure during zeroing (write 0) and during sync_metadata (write 4).
        let free_before = fs_fail.statfs().f_bfree;
        fs_fail.dev.writes_seen = 0;
        fs_fail.dev.fail_range = Some((0, 1));
        assert_eq!(fs_fail.alloc_block(), Err(-errno::EIO));
        assert_eq!(fs_fail.statfs().f_bfree, free_before);

        fs_fail.dev.writes_seen = 0;
        fs_fail.dev.fail_range = Some((4, 5)); // 2 zero + 2 bitmap, fail sb write in sync_metadata.
        assert_eq!(fs_fail.alloc_block(), Err(-errno::EIO));
        assert_eq!(fs_fail.statfs().f_bfree, free_before);

        // 3. commit_dir_insert rolls back unpublished Append blocks if writing new_blk fails.
        fs_fail.dev.fail_range = None;
        let alloc = fs_fail
            .alloc_dir_insert(DirInsertSlot::Append {
                logical_blk: 1,
                indirect_blocks: 0,
            })
            .unwrap();
        assert_eq!(fs_fail.statfs().f_bfree, free_before - 1);
        fs_fail.dev.writes_seen = 0;
        fs_fail.dev.fail_range = Some((0, 1)); // Fail writing new_blk before any pointer is published.
        assert_eq!(
            fs_fail.commit_dir_insert(
                EXT2_ROOT_INO,
                alloc,
                sparse_ino,
                "new-entry",
                FT_REG_FILE,
                false
            ),
            Err(-errno::EIO)
        );
        assert_eq!(fs_fail.statfs().f_bfree, free_before);

        // 4. Non-replacing rename rolls back unpublished destination append blocks if
        // clear_dir_index(old_parent) fails.
        fs_fail.dev.fail_range = None;
        fs_fail.mkdir("src").unwrap();
        fs_fail.mkdir("dst").unwrap();
        fs_fail.create_file("src/item", true).unwrap();
        fs_fail.create_file("t0", true).unwrap();
        // Pack dst block 0 so rename("src/item", "dst/moved") must append block 1.
        for slot in 0..4 {
            let entry = format!("d{slot:04}-{}", "d".repeat(234));
            fs_fail.link("t0", &format!("dst/{entry}")).unwrap();
        }
        let src_ino = fs_fail.resolve_path("src").unwrap();
        let mut src_node = fs_fail.read_inode(src_ino).unwrap();
        src_node.flags |= EXT2_INDEX_FL;
        fs_fail.write_inode(src_ino, &src_node).unwrap();

        let free_before = fs_fail.statfs().f_bfree;
        fs_fail.dev.writes_seen = 0;
        fs_fail.dev.fail_range = Some((7, 8)); // 7 writes for alloc_block(dst), fail clear_dir_index(src).
        assert_eq!(fs_fail.rename("src/item", "dst/moved"), Err(-errno::EIO));
        assert_eq!(fs_fail.statfs().f_bfree, free_before);
        assert_ne!(
            fs_fail.read_inode(src_ino).unwrap().flags & EXT2_INDEX_FL,
            0
        );
    }

    #[test]
    #[expect(
        clippy::too_many_lines,
        reason = "real-image cross-parent directory moves, replacements, refusals and e2fsck checks"
    )]
    fn ext2_cross_parent_directory_renames_and_refusals_pass_e2fsck() {
        let fixture = RealExt2Fixture::create("crossdir", "1024", "4096", &["-N", "1024"]);
        fixture.populate_indexed_dir(
            400,
            "mkdir /dest\nmkdir /dest/empty-target\nmkdir /dest/nonempty-target\n\
             write payload /dest/nonempty-target/keep\nwrite payload /dest/reg\n\
             mkdir /indexed/tree\nmkdir /indexed/tree/child\n\
             write payload /indexed/tree/child/note\nmkdir /holder",
        );
        let mut fs = fixture.mount();
        let indexed_ino = fs.resolve_path("indexed").unwrap();
        let dest_ino = fs.resolve_path("dest").unwrap();
        let tree_ino = fs.resolve_path("indexed/tree").unwrap();
        assert_ne!(fs.read_inode(indexed_ino).unwrap().flags & EXT2_INDEX_FL, 0);

        // 1. Refusal paths must leave disk byte-for-byte unchanged and keep HTree flags intact.
        let before = fs.dev.sectors.clone();
        assert_eq!(
            fs.rename("indexed", "indexed/tree/child/cycle"),
            Err(-errno::EINVAL)
        );
        assert_eq!(
            fs.rename("indexed/tree", "dest/nonempty-target"),
            Err(-errno::ENOTEMPTY)
        );
        assert_eq!(fs.rename("indexed/tree", "dest/reg"), Err(-errno::ENOTDIR));
        assert_eq!(
            fs.rename("indexed/file", "dest/empty-target"),
            Err(-errno::EISDIR)
        );
        assert_eq!(fs.dev.sectors, before);
        assert_ne!(fs.read_inode(indexed_ino).unwrap().flags & EXT2_INDEX_FL, 0);

        // EMLINK refusal when destination parent is at EXT2_LINK_MAX (non-replacing only).
        let saved_dest = fs.read_inode(dest_ino).unwrap();
        let mut maxed_dest = saved_dest;
        maxed_dest.links_count = EXT2_LINK_MAX;
        fs.write_inode(dest_ino, &maxed_dest).unwrap();
        let before_maxed = fs.dev.sectors.clone();
        assert_eq!(
            fs.rename("indexed/tree", "dest/new-dir"),
            Err(-errno::EMLINK)
        );
        assert_eq!(fs.dev.sectors, before_maxed);
        fs.write_inode(dest_ino, &saved_dest).unwrap();

        // Corrupt indexed child refuses cross-parent move with EROFS before touching parents.
        let saved_tree = fs.read_inode(tree_ino).unwrap();
        let mut corrupt_tree = saved_tree;
        corrupt_tree.flags |= EXT2_INDEX_FL;
        fs.write_inode(tree_ino, &corrupt_tree).unwrap();
        let mut tree_blk = vec![0u8; fs.sb.block_size];
        fs.read_block(saved_tree.direct[0], &mut tree_blk).unwrap();
        let saved_tree_blk = tree_blk.clone();
        tree_blk[4..6].copy_from_slice(&0u16.to_le_bytes());
        fs.write_block(saved_tree.direct[0], &tree_blk).unwrap();
        let before_corrupt = fs.dev.sectors.clone();
        assert_eq!(
            fs.rename("indexed/tree", "dest/new-dir"),
            Err(-errno::EROFS)
        );
        assert_eq!(fs.dev.sectors, before_corrupt);
        fs.write_block(saved_tree.direct[0], &saved_tree_blk)
            .unwrap();
        fs.write_inode(tree_ino, &saved_tree).unwrap();

        // Missing ".." entry in moved directory refuses with EIO before touching parents.
        let mut no_dotdot = saved_tree_blk.clone();
        no_dotdot[12..16].copy_from_slice(&0u32.to_le_bytes());
        fs.write_block(saved_tree.direct[0], &no_dotdot).unwrap();
        let before_missing = fs.dev.sectors.clone();
        assert_eq!(fs.rename("indexed/tree", "dest/new-dir"), Err(-errno::EIO));
        assert_eq!(fs.dev.sectors, before_missing);
        fs.write_block(saved_tree.direct[0], &saved_tree_blk)
            .unwrap();

        // 2. Non-replacing cross-parent move: HTree parent -> linear /dest.
        let old_links = fs.read_inode(indexed_ino).unwrap().links_count;
        let new_links = fs.read_inode(dest_ino).unwrap().links_count;
        fs.rename("indexed/tree", "dest/moved-tree").unwrap();
        assert_eq!(fs.stat("indexed/tree").err(), Some(-errno::ENOENT));
        assert_eq!(fs.resolve_path("dest/moved-tree"), Ok(tree_ino));
        assert_eq!(fs.lookup_in_dir(tree_ino, ".."), Ok(dest_ino));
        assert_eq!(
            fs.read_inode(indexed_ino).unwrap().links_count,
            old_links - 1
        );
        assert_eq!(fs.read_inode(dest_ino).unwrap().links_count, new_links + 1);
        let mut note = [0u8; 12];
        assert_eq!(
            fs.read_file("dest/moved-tree/child/note", 0, &mut note),
            Ok(12)
        );
        assert_eq!(&note, b"fixture-data");
        // Verify cycle detection reflects updated ".." (dest is now ancestor of moved-tree).
        assert_eq!(
            fs.rename("dest", "dest/moved-tree/child/cycle"),
            Err(-errno::EINVAL)
        );
        fixture.write_and_fsck(&fs);

        // 3. Cross-parent replacement of an empty directory: /dest/moved-tree -> /holder/slot.
        fs.mkdir("holder/slot").unwrap();
        let holder_ino = fs.resolve_path("holder").unwrap();
        let dest_links_before = fs.read_inode(dest_ino).unwrap().links_count;
        let holder_links_before = fs.read_inode(holder_ino).unwrap().links_count;
        let free_inodes_before = fs.statfs().f_ffree;
        fs.rename("dest/moved-tree", "holder/slot").unwrap();
        assert_eq!(fs.stat("dest/moved-tree").err(), Some(-errno::ENOENT));
        assert_eq!(fs.resolve_path("holder/slot"), Ok(tree_ino));
        assert_eq!(fs.lookup_in_dir(tree_ino, ".."), Ok(holder_ino));
        assert_eq!(
            fs.read_inode(dest_ino).unwrap().links_count,
            dest_links_before - 1
        );
        assert_eq!(
            fs.read_inode(holder_ino).unwrap().links_count,
            holder_links_before
        );
        assert_eq!(fs.statfs().f_ffree, free_inodes_before + 1);
        fixture.write_and_fsck(&fs);

        // 4. Moving a real HTree-indexed directory itself across parents preserves its HTree.
        // Re-index /indexed with e2fsck -fyD first, then move /indexed into /holder/rehomed.
        fixture.run("e2fsck", &["-fyD", "card.img"], true);
        let mut fs = fixture.mount();
        let indexed_ino = fs.resolve_path("indexed").unwrap();
        let holder_ino = fs.resolve_path("holder").unwrap();
        assert_ne!(fs.read_inode(indexed_ino).unwrap().flags & EXT2_INDEX_FL, 0);
        let root_links_before = fs.read_inode(EXT2_ROOT_INO).unwrap().links_count;
        let holder_links_before = fs.read_inode(holder_ino).unwrap().links_count;
        fs.rename("indexed", "holder/rehomed").unwrap();
        assert_eq!(fs.resolve_path("holder/rehomed"), Ok(indexed_ino));
        assert_eq!(fs.lookup_in_dir(indexed_ino, ".."), Ok(holder_ino));
        assert_ne!(fs.read_inode(indexed_ino).unwrap().flags & EXT2_INDEX_FL, 0);
        assert_eq!(
            fs.read_inode(EXT2_ROOT_INO).unwrap().links_count,
            root_links_before - 1
        );
        assert_eq!(
            fs.read_inode(holder_ino).unwrap().links_count,
            holder_links_before + 1
        );
        fixture.write_and_fsck(&fs);

        // 5. Rollback when updating ".." fails on I/O during cross-parent rename.
        let fail_disk = FailWriteDisk {
            inner: fs.dev,
            fail_range: None,
            writes_seen: 0,
        };
        let mut fs_io = Ext2Fs::mount(fail_disk, 0).unwrap();
        fs_io.mkdir("io-src").unwrap();
        fs_io.mkdir("io-src/sub").unwrap();
        fs_io.mkdir("io-dst").unwrap();
        let io_src_ino = fs_io.resolve_path("io-src").unwrap();
        let io_dst_ino = fs_io.resolve_path("io-dst").unwrap();
        let io_sub_ino = fs_io.resolve_path("io-src/sub").unwrap();
        let dst_links = fs_io.read_inode(io_dst_ino).unwrap().links_count;
        // commit_dir_insert writes: 1 sector for io_dst inode (links_count) + 2 sectors for io_dst block;
        // write index 3 is sector 0 of io_sub's ".." update.
        fs_io.dev.writes_seen = 0;
        fs_io.dev.fail_range = Some((3, 4));
        assert_eq!(fs_io.rename("io-src/sub", "io-dst/sub"), Err(-errno::EIO));
        fs_io.dev.fail_range = None;
        assert_eq!(fs_io.resolve_path("io-src/sub"), Ok(io_sub_ino));
        assert_eq!(fs_io.stat("io-dst/sub").err(), Some(-errno::ENOENT));
        assert_eq!(fs_io.lookup_in_dir(io_sub_ino, ".."), Ok(io_src_ino));
        assert_eq!(fs_io.read_inode(io_dst_ino).unwrap().links_count, dst_links);
    }

    #[test]
    #[expect(
        clippy::too_many_lines,
        reason = "real-image 1 KiB and 4 KiB double/triple-indirect file, directory, remount and deletion checks"
    )]
    fn ext2_double_and_triple_indirect_files_and_dirs_pass_e2fsck() {
        // 1. Real 1 KiB image: existing double-indirect file written by debugfs,
        // newly allocated sparse file across direct/single/double/triple-indirect,
        // remount, progressive truncation, deletion, and a real >268-block HTree directory.
        let fixture = RealExt2Fixture::create("indirect1k", "1024", "4096", &["-N", "2048"]);
        let mut dense = vec![0u8; 300 * 1024];
        dense[0..11].copy_from_slice(b"DIRECT-DATA");
        dense[12 * 1024..12 * 1024 + 11].copy_from_slice(b"SINGLE-DATA");
        dense[268 * 1024..268 * 1024 + 11].copy_from_slice(b"DOUBLE-DATA");
        dense[299 * 1024..299 * 1024 + 11].copy_from_slice(b"DOUBLE-TAIL");
        std::fs::write(fixture.dir.join("dense.bin"), &dense).unwrap();
        std::fs::write(fixture.dir.join("p"), b"").unwrap();
        let mut cmds = std::fs::File::create(fixture.dir.join("setup")).unwrap();
        {
            use std::io::Write;
            writeln!(cmds, "write dense.bin /dense.bin").unwrap();
            writeln!(cmds, "mkdir /bigidx").unwrap();
            // Create >268 blocks of long-named empty files in /bigidx so e2fsck -fyD builds a
            // real double-indirect HTree directory on 1 KiB blocks.
            for n in 0..1200 {
                writeln!(cmds, "write p /bigidx/d{n:04}-{}", "z".repeat(220)).unwrap();
            }
        }
        drop(cmds);
        fixture.run("debugfs", &["-w", "-f", "setup", "card.img"], false);
        fixture.run("e2fsck", &["-fyD", "card.img"], true);

        let mut fs = fixture.mount();
        let dense_ino = fs.resolve_path("dense.bin").unwrap();
        assert_ne!(fs.read_inode(dense_ino).unwrap().double_indirect, 0);
        for (off, expected) in [
            (0usize, b"DIRECT-DATA"),
            (12 * 1024, b"SINGLE-DATA"),
            (268 * 1024, b"DOUBLE-DATA"),
            (299 * 1024, b"DOUBLE-TAIL"),
        ] {
            let mut got = [0u8; 11];
            assert_eq!(fs.read_file("dense.bin", off, &mut got), Ok(11));
            assert_eq!(&got, expected);
        }

        // Verify /bigidx is a real double-indirect HTree directory, mutate it, and fsck.
        let bigidx_ino = fs.resolve_path("bigidx").unwrap();
        let bigidx_node = fs.read_inode(bigidx_ino).unwrap();
        assert_ne!(bigidx_node.flags & EXT2_INDEX_FL, 0);
        assert_ne!(bigidx_node.double_indirect, 0);
        assert!(bigidx_node.size as usize > 268 * 1024);
        fs.create_file("bigidx/added-in-double-indirect-htree", true)
            .unwrap();
        assert!(fs.stat("bigidx/added-in-double-indirect-htree").is_ok());
        fixture.write_and_fsck(&fs);

        // Allocate a sparse file spanning direct, single, double, and triple indirect blocks.
        let free_before_sparse = fs.statfs().f_bfree;
        fs.create_file("sparse4.bin", true).unwrap();
        let sparse_offsets: &[(usize, &[u8; 8])] = &[
            (0, b"LVL0-DIR"),
            (12 * 1024, b"LVL1-SGL"),
            (268 * 1024, b"LVL2-000"),
            (529 * 1024, b"LVL2-105"),
            (65_804 * 1024, b"LVL3-000"),
            (66_062 * 1024, b"LVL3-012"),
            (131_340 * 1024, b"LVL3-100"),
        ];
        for &(off, tag) in sparse_offsets {
            assert_eq!(fs.write_file("sparse4.bin", off, tag), Ok(8));
        }
        let sparse_ino = fs.resolve_path("sparse4.bin").unwrap();
        let sparse_node = fs.read_inode(sparse_ino).unwrap();
        assert_ne!(sparse_node.direct[0], 0);
        assert_ne!(sparse_node.indirect, 0);
        assert_ne!(sparse_node.double_indirect, 0);
        assert_ne!(sparse_node.triple_indirect, 0);
        assert_eq!(
            fs.stat("sparse4.bin").unwrap().st_size,
            i64::from(131_340 * 1024 + 8)
        );
        fixture.write_and_fsck(&fs);

        // Remount and verify every level and an unallocated hole.
        let mut fs = fixture.mount();
        for &(off, tag) in sparse_offsets {
            let mut got = [0u8; 8];
            assert_eq!(fs.read_file("sparse4.bin", off, &mut got), Ok(8));
            assert_eq!(&got, tag);
        }
        let mut hole = [0xffu8; 16];
        assert_eq!(
            fs.read_file("sparse4.bin", 65_900 * 1024, &mut hole),
            Ok(16)
        );
        assert_eq!(hole, [0u8; 16]);

        // Verify EFBIG beyond max_file_size.
        let too_far = usize::try_from(fs.max_file_size()).unwrap();
        assert_eq!(
            fs.write_file("sparse4.bin", too_far, b"x"),
            Err(-errno::EFBIG)
        );
        assert_eq!(
            fs.truncate_file("sparse4.bin", too_far + 1),
            Err(-errno::EFBIG)
        );

        // Progressive truncation across triple -> double -> single, checking e2fsck each step.
        fs.truncate_file("sparse4.bin", 66_063 * 1024).unwrap();
        assert_ne!(fs.read_inode(sparse_ino).unwrap().triple_indirect, 0);
        fixture.write_and_fsck(&fs);

        fs.truncate_file("sparse4.bin", 269 * 1024).unwrap();
        assert_eq!(fs.read_inode(sparse_ino).unwrap().triple_indirect, 0);
        assert_ne!(fs.read_inode(sparse_ino).unwrap().double_indirect, 0);
        fixture.write_and_fsck(&fs);

        fs.truncate_file("sparse4.bin", 13 * 1024).unwrap();
        assert_eq!(fs.read_inode(sparse_ino).unwrap().double_indirect, 0);
        assert_ne!(fs.read_inode(sparse_ino).unwrap().indirect, 0);
        fixture.write_and_fsck(&fs);

        // Deleting both files must return all allocated blocks cleanly.
        fs.unlink("sparse4.bin", false).unwrap();
        assert_eq!(fs.statfs().f_bfree, free_before_sparse);
        fs.unlink("dense.bin", false).unwrap();
        fixture.write_and_fsck(&fs);

        // 2. Real 4 KiB image with large_file: sparse file crossing 4 GiB into triple-indirect.
        let fixture4k = RealExt2Fixture::create("indirect4k", "4096", "1024", &[]);
        let mut fs4k = fixture4k.mount();
        let free4k = fs4k.statfs().f_bfree;
        fs4k.create_file("huge.bin", true).unwrap();
        let dind_4k = (12 + 1024) * 4096; // First double-indirect block on 4 KiB (~4 MiB)
        let tind_4k = (12 + 1024 + 1024 * 1024) * 4096; // First triple-indirect block (> 4 GiB)
        assert_eq!(fs4k.write_file("huge.bin", dind_4k, b"4K-DIND!"), Ok(8));
        assert_eq!(fs4k.write_file("huge.bin", tind_4k, b"4K-TIND!"), Ok(8));
        let huge_ino = fs4k.resolve_path("huge.bin").unwrap();
        assert_ne!(fs4k.read_inode(huge_ino).unwrap().double_indirect, 0);
        assert_ne!(fs4k.read_inode(huge_ino).unwrap().triple_indirect, 0);
        assert_eq!(
            fs4k.stat("huge.bin").unwrap().st_size,
            i64::try_from(tind_4k + 8).unwrap()
        );
        fixture4k.write_and_fsck(&fs4k);

        let mut fs4k = fixture4k.mount();
        let mut got = [0u8; 8];
        assert_eq!(fs4k.read_file("huge.bin", dind_4k, &mut got), Ok(8));
        assert_eq!(&got, b"4K-DIND!");
        assert_eq!(fs4k.read_file("huge.bin", tind_4k, &mut got), Ok(8));
        assert_eq!(&got, b"4K-TIND!");
        fs4k.unlink("huge.bin", false).unwrap();
        assert_eq!(fs4k.statfs().f_bfree, free4k);
        fixture4k.write_and_fsck(&fs4k);
    }

    #[test]
    fn open_inode_and_read_inode_data_follow_file_across_rename() {
        let fixture = RealExt2Fixture::create("inode_handle", "1024", "256", &[]);
        let mut fs = fixture.mount();
        fs.mkdir("dir").unwrap();
        fs.create_file("orig.bin", true).unwrap();
        assert_eq!(fs.write_file("orig.bin", 0, b"original-payload"), Ok(16));

        let ino = fs.open_inode("orig.bin").unwrap();
        assert_eq!(fs.inode_size(ino), Ok(16));
        assert_eq!(fs.open_inode("dir"), Err(-errno::EISDIR));
        let dir_ino = fs.resolve_path("dir").unwrap();
        assert_eq!(fs.inode_size(dir_ino), Err(-errno::EISDIR));
        let mut dir_buf = [0u8; 4];
        assert_eq!(
            fs.read_inode_data(dir_ino, 0, &mut dir_buf),
            Err(-errno::EISDIR)
        );

        // Rename the original file and place different data at the old path.
        fs.rename("orig.bin", "moved.bin").unwrap();
        fs.create_file("orig.bin", true).unwrap();
        assert_eq!(fs.write_file("orig.bin", 0, b"new-data"), Ok(8));

        let mut got = [0u8; 16];
        assert_eq!(fs.read_inode_data(ino, 0, &mut got), Ok(16));
        assert_eq!(&got, b"original-payload");
        assert_eq!(fs.read_inode_data(ino, 9, &mut got[..7]), Ok(7));
        assert_eq!(&got[..7], b"payload");
        assert_eq!(fs.read_inode_data(ino, 32, &mut got), Ok(0));
    }
}
