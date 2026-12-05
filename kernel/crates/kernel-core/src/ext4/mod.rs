//! Checked read-only access to the ext4 filesystem used by HATOS SD images.

use alloc::vec::Vec;
use core::fmt;
use hatos_fsprobe::Ext4Super;

use crate::{
    abi::{StatFs, errno},
    block::{BlockDevice, SECTOR_SIZE, read_bytes},
    jbd2::{BLOCK_SIZE, JournalWriter, RecoveryError},
};

extern crate alloc;

mod allocation;
mod blocks;
mod csum;
mod dir;
mod edit_extent;
mod features;
mod inode;
mod mutation;
mod namespace_edit;
mod orphan;

pub use mutation::WriteTime;
mod recovery;

const MAGIC: u64 = 0xef53;
const SUPER_OFFSET: u64 = 1024;
const GROUP_DESC_SIZE: u64 = 32;

/// Inode number of an ext4 filesystem root.
pub const ROOT_INO: u32 = 2;

/// An error with the metadata context needed to diagnose a refused mount.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Error {
    Io(i64),
    BadOption,
    Unsupported(&'static str),
    Corrupt(&'static str, u64),
    Checksum(&'static str, u64),
    NeedsRecovery,
    ReplayRequiresWrites,
    Journal(RecoveryError),
    HasErrors,
    ReadOnly,
}

impl Error {
    #[must_use]
    pub const fn errno(self) -> i64 {
        match self {
            Self::Io(err) => err,
            Self::BadOption | Self::Unsupported(_) => -errno::EINVAL,
            Self::Corrupt(..) | Self::Checksum(..) | Self::NeedsRecovery | Self::HasErrors => {
                -errno::EUCLEAN
            }
            Self::ReadOnly | Self::ReplayRequiresWrites => -errno::EROFS,
            Self::Journal(err) => err.errno,
        }
    }
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io(errno) => write!(f, "ext4 I/O error {errno}"),
            Self::BadOption => f.write_str("unrecognized ext4 option"),
            Self::Unsupported(feature) => write!(f, "unsupported ext4 feature: {feature}"),
            Self::Corrupt(kind, id) => write!(f, "invalid ext4 {kind} {id}"),
            Self::Checksum("primary superblock", _) => {
                f.write_str("primary superblock checksum mismatch; run just sd-fsck")
            }
            Self::Checksum(kind, id) => write!(f, "ext4 checksum mismatch in {kind} {id}"),
            Self::NeedsRecovery => f.write_str("ext4 needs journal recovery"),
            Self::ReplayRequiresWrites => {
                f.write_str("ext4 journal recovery needs write access; mount with norecovery")
            }
            Self::Journal(err) => write!(
                f,
                "ext4 journal {:?} failed for transaction {} at log block {} (errno {})",
                err.phase, err.transaction, err.log_block, err.errno
            ),
            Self::HasErrors => f.write_str("ext4 has recorded errors; run just sd-fsck"),
            Self::ReadOnly => f.write_str("ext4 read/write needs the journal driver"),
        }
    }
}

/// On-disk error handling requested for an ext4 mount.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub enum ErrorPolicy {
    #[default]
    RemountReadOnly,
    Continue,
    Panic,
}

/// Options retained for later journal-aware mounts.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MountOptions {
    pub read_only: bool,
    pub no_recovery: bool,
    pub errors: ErrorPolicy,
    pub commit_seconds: u32,
}

impl MountOptions {
    /// Parse the mount's data string.
    ///
    /// # Errors
    /// Returns `BadOption` for an invalid or unrecognized option.
    pub fn parse(read_only: bool, data: &str) -> Result<Self, Error> {
        let mut options = Self {
            read_only,
            no_recovery: false,
            errors: ErrorPolicy::RemountReadOnly,
            commit_seconds: 5,
        };
        for option in data.split(',').filter(|s| !s.is_empty()) {
            match option {
                "ro" => options.read_only = true,
                "norecovery" | "noload" => options.no_recovery = true,
                "errors=remount-ro" => options.errors = ErrorPolicy::RemountReadOnly,
                "errors=continue" => options.errors = ErrorPolicy::Continue,
                "errors=panic" => options.errors = ErrorPolicy::Panic,
                _ => {
                    options.commit_seconds = option
                        .strip_prefix("commit=")
                        .and_then(|value| value.parse().ok())
                        .ok_or(Error::BadOption)?;
                }
            }
        }
        Ok(options)
    }
}

#[derive(Debug)]
struct Geometry {
    superblock: Ext4Super,
    inode_count: u32,
    free_inodes: u32,
    first_ino: u32,
    free_blocks: u64,
    reserved_blocks: u64,
}

impl Geometry {
    fn read(raw: &[u8; 1024], sectors: u64, options: MountOptions) -> Result<Self, Error> {
        let sb = Ext4Super::parse(raw).map_err(|error| match error {
            hatos_fsprobe::ProbeError::BadSignature(_) => Error::Unsupported("missing magic"),
            _ => Error::Corrupt("primary superblock", 0),
        })?;
        if !sb.checksum_ok {
            return Err(Error::Checksum("primary superblock", 0));
        }
        features::check(&sb, options)?;
        let error = Error::Corrupt("filesystem geometry", 0);
        let inode_count = le32(raw, 0);
        let free_inodes = le32(raw, 0x10);
        let free_blocks = u64::from(le32(raw, 0x0c));
        let reserved_blocks = u64::from(le32(raw, 8));
        let inode_size = u32::from(sb.inode_size);
        let first_block = u64::from(sb.first_data_block);
        if first_block >= sb.blocks
            || sb.first_data_block != u32::from(sb.block_size == 1024)
            || sb.blocks_per_group == 0
            || sb.blocks_per_group % 8 != 0
            || sb.inodes_per_group == 0
            || sb.blocks_per_group > sb.block_size * 8
            || sb.inodes_per_group > sb.block_size * 8
            || sb.inodes_per_group % 8 != 0
            || sb.blocks > sectors / (u64::from(sb.block_size) / SECTOR_SIZE as u64)
            || !(128..=sb.block_size).contains(&inode_size)
            || !inode_size.is_power_of_two()
            || inode_count < ROOT_INO
            || free_inodes > inode_count
            || free_blocks > sb.blocks
            || reserved_blocks > sb.blocks
            || le32(raw, 0x48) != 0 // Linux inode layout, including checksum fields.
            || (sb.ro_compat & features::METADATA_CSUM != 0 && raw[0x175] != 1)
        {
            return Err(error);
        }
        let groups = (sb.blocks - first_block).div_ceil(u64::from(sb.blocks_per_group));
        if groups != u64::from(inode_count.div_ceil(sb.inodes_per_group)) {
            return Err(error);
        }
        let table_blocks = (groups * GROUP_DESC_SIZE).div_ceil(u64::from(sb.block_size));
        if first_block + 1 + table_blocks > sb.blocks {
            return Err(error);
        }
        Ok(Self {
            superblock: sb,
            inode_count,
            free_inodes,
            first_ino: le32(raw, 84).max(11),
            free_blocks,
            reserved_blocks,
        })
    }

    fn groups(&self) -> u64 {
        let sb = &self.superblock;
        (sb.blocks - u64::from(sb.first_data_block)).div_ceil(u64::from(sb.blocks_per_group))
    }
}

#[derive(Debug)]
struct Group {
    inode_table: u64,
    block_bitmap: u64,
    inode_bitmap: u64,
}

/// An ext4 filesystem with validated superblock and group descriptors.
pub struct Ext4Fs<D> {
    device: D,
    geometry: Geometry,
    groups: Vec<Group>,
    seed: u32,
    writer: Option<JournalWriter>,
    write_error: Option<i64>,
    reserved: Vec<core::ops::Range<u32>>,
    held: Vec<(u32, u32)>,
}

impl<D: BlockDevice> Ext4Fs<D> {
    /// Validate a partition and prepare it for filesystem access.
    ///
    /// # Errors
    /// Returns an error on unreadable or invalid metadata, unsupported features,
    /// journal recovery failure, or unsupported writable geometry.
    pub fn mount(mut device: D, options: MountOptions) -> Result<Self, Error> {
        let mut raw = [0; 1024];
        read_exact(&mut device, SUPER_OFFSET, &mut raw)?;
        let geometry = Geometry::read(&raw, device.sector_count(), options)?;
        let recover =
            geometry.superblock.incompat & features::INCOMPAT_RECOVER != 0 && !options.no_recovery;
        if device.read_only() {
            if !options.read_only {
                return Err(Error::ReadOnly);
            }
            if recover {
                return Err(Error::ReplayRequiresWrites);
            }
        }
        let seed = csum::fs_seed(&geometry.superblock.uuid);
        let groups = read_groups(&mut device, &geometry, seed)?;
        let mut fs = Self {
            device,
            geometry,
            groups,
            seed,
            writer: None,
            write_error: None,
            reserved: Vec::new(),
            held: Vec::new(),
        };
        if recover {
            fs.recover(options)?;
        }
        if !options.read_only {
            fs.begin_writable(options)?;
        }
        Ok(fs)
    }

    #[must_use]
    pub fn superblock(&self) -> &Ext4Super {
        &self.geometry.superblock
    }

    #[must_use]
    pub fn statfs(&self) -> StatFs {
        let sb = self.superblock();
        StatFs {
            f_type: MAGIC,
            f_bsize: u64::from(sb.block_size),
            f_blocks: sb.blocks,
            f_bfree: self.geometry.free_blocks,
            f_bavail: self
                .geometry
                .free_blocks
                .saturating_sub(self.geometry.reserved_blocks),
            f_files: u64::from(self.geometry.inode_count),
            f_ffree: u64::from(self.geometry.free_inodes),
            f_namelen: 255,
            f_frsize: u64::from(sb.block_size),
            f_flags: u64::from(self.writer.is_none() || self.write_error.is_some()),
            ..StatFs::default()
        }
    }

    fn read_metadata(&mut self, offset: u64, dst: &mut [u8]) -> Result<(), Error> {
        if let Some(writer) = &self.writer {
            let block =
                u32::try_from(offset / BLOCK_SIZE as u64).map_err(|_| Error::Io(-errno::EIO))?;
            let within =
                usize::try_from(offset % BLOCK_SIZE as u64).map_err(|_| Error::Io(-errno::EIO))?;
            if within == 0
                && let Ok(output) = <&mut [u8; BLOCK_SIZE]>::try_from(&mut *dst)
            {
                return writer
                    .read(&mut self.device, block, output)
                    .map_err(Error::Io);
            }
            let mut raw = [0; BLOCK_SIZE];
            writer
                .read(&mut self.device, block, &mut raw)
                .map_err(Error::Io)?;
            let bytes = raw
                .get(within..within + dst.len())
                .ok_or(Error::Io(-errno::EIO))?;
            dst.copy_from_slice(bytes);
            Ok(())
        } else {
            read_exact(&mut self.device, offset, dst)
        }
    }

    /// Read the inode table block for a block group.
    ///
    /// # Errors
    /// Returns `EUCLEAN` for a block group outside the volume.
    pub fn inode_table(&self, group: u32) -> Result<u64, Error> {
        self.groups
            .get(group as usize)
            .map(|group| group.inode_table)
            .ok_or(Error::Corrupt("block group", u64::from(group)))
    }
}

fn read_groups<D: BlockDevice>(
    device: &mut D,
    geometry: &Geometry,
    seed: u32,
) -> Result<Vec<Group>, Error> {
    let sb = &geometry.superblock;
    let block_size = u64::from(sb.block_size);
    let gdt = (u64::from(sb.first_data_block) + 1) * block_size;
    let groups = geometry.groups();
    let metadata_start = gdt / block_size + (groups * GROUP_DESC_SIZE).div_ceil(block_size);
    let table_blocks =
        (u64::from(sb.inodes_per_group) * u64::from(sb.inode_size)).div_ceil(block_size);
    let mut result = Vec::new();
    result
        .try_reserve_exact(usize::try_from(groups).map_err(|_| Error::Io(-errno::ENOMEM))?)
        .map_err(|_| Error::Io(-errno::ENOMEM))?;
    for group in 0..groups {
        let mut raw = [0; 32];
        read_exact(device, gdt + group * GROUP_DESC_SIZE, &mut raw)?;
        let group_id = u32::try_from(group).map_err(|_| Error::Corrupt("block group", group))?;
        if sb.ro_compat & features::METADATA_CSUM != 0
            && csum::group_desc(seed, group_id, raw) != le16(&raw, 30)
        {
            return Err(Error::Checksum("group descriptor", group));
        }
        let block_bitmap = u64::from(le32(&raw, 0));
        let inode_bitmap = u64::from(le32(&raw, 4));
        let inode_table = u64::from(le32(&raw, 8));
        let end = inode_table + table_blocks;
        if ![block_bitmap, inode_bitmap, inode_table]
            .iter()
            .all(|&block| (metadata_start..sb.blocks).contains(&block))
            || end > sb.blocks
            || block_bitmap == inode_bitmap
            || (inode_table..end).contains(&block_bitmap)
            || (inode_table..end).contains(&inode_bitmap)
        {
            return Err(Error::Corrupt("group descriptor", group));
        }
        result.push(Group {
            inode_table,
            block_bitmap,
            inode_bitmap,
        });
    }
    Ok(result)
}

fn read_exact<D: BlockDevice>(dev: &mut D, offset: u64, dst: &mut [u8]) -> Result<(), Error> {
    if read_bytes(dev, offset, dst).map_err(Error::Io)? != dst.len() {
        return Err(Error::Io(-errno::EIO));
    }
    Ok(())
}

fn le16(bytes: &[u8], offset: usize) -> u16 {
    u16::from_le_bytes([bytes[offset], bytes[offset + 1]])
}

fn le32(bytes: &[u8], offset: usize) -> u32 {
    u32::from_le_bytes([
        bytes[offset],
        bytes[offset + 1],
        bytes[offset + 2],
        bytes[offset + 3],
    ])
}

fn put16(bytes: &mut [u8], offset: usize, value: u16) {
    bytes[offset..offset + 2].copy_from_slice(&value.to_le_bytes());
}

fn put32(bytes: &mut [u8], offset: usize, value: u32) {
    bytes[offset..offset + 4].copy_from_slice(&value.to_le_bytes());
}
