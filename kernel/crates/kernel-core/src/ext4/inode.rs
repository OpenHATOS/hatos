//! Inode table reads, file metadata, and fast and block-backed symlinks.

use super::alloc::{string::String, vec};
use super::{Error, Ext4Fs, csum, features, le16, le32};
use crate::{
    abi::{Stat, errno, file_mode},
    block::{BlockDevice, SECTOR_SIZE},
};

pub(super) const GOOD_OLD_SIZE: usize = 128;
const HUGE_FILE: u32 = 0x0004_0000;
pub(super) const EXTENTS: u32 = 0x0008_0000;
pub(super) const INDEXED_DIR: u32 = 0x0000_1000;

pub(super) struct Inode {
    pub number: u32,
    pub mode: u32,
    pub links: u32,
    pub uid: u32,
    pub gid: u32,
    pub size: u64,
    pub sectors: u64,
    pub flags: u32,
    pub block_map: [u8; 60],
    pub generation: u32,
    pub seed: u32,
    pub file_acl: u64,
    pub delete_next: u32,
    atime: Timestamp,
    ctime: Timestamp,
    mtime: Timestamp,
}

#[derive(Default)]
struct Timestamp {
    seconds: i64,
    nanos: i64,
}

impl Timestamp {
    fn parse(raw: &[u8], extra_size: usize, low: usize, extra: usize) -> Self {
        let low = i64::from(i32::from_le_bytes(le32(raw, low).to_le_bytes()));
        let extended = if GOOD_OLD_SIZE + extra_size >= extra + 4 {
            le32(raw, extra)
        } else {
            0
        };
        Self {
            seconds: low + (i64::from(extended & 3) << 32),
            nanos: i64::from(extended >> 2),
        }
    }
}

impl Inode {
    pub(super) fn kind(&self) -> u32 {
        self.mode & file_mode::S_IFMT
    }

    pub(super) fn changed_seconds(&self) -> u64 {
        u64::try_from(self.ctime.seconds).unwrap_or(0)
    }

    fn device_number(&self) -> u64 {
        let old = u64::from(le32(&self.block_map, 0));
        if old != 0 {
            return old;
        }
        let new = u64::from(le32(&self.block_map, 4));
        // Linux new_encode_dev puts the upper minor bits above the 12-bit major.
        let major = (new >> 8) & 0xfff;
        let minor = (new & 0xff) | ((new >> 12) & 0xfff00);
        (major << 8) | (minor & 0xff) | ((minor & !0xff) << 12)
    }
}

impl super::Geometry {
    pub(super) fn inode_offset(&self, groups: &[super::Group], number: u32) -> Result<u64, Error> {
        let corrupt = Error::Corrupt("inode", u64::from(number));
        if number == 0 || number > self.inode_count {
            return Err(corrupt);
        }
        let sb = &self.superblock;
        let group = (number - 1) / sb.inodes_per_group;
        let index = (number - 1) % sb.inodes_per_group;
        let table = groups.get(group as usize).ok_or(corrupt)?.inode_table;
        Ok(table * u64::from(sb.block_size) + u64::from(index) * u64::from(sb.inode_size))
    }
}

impl<D: BlockDevice> Ext4Fs<D> {
    pub(super) fn inode_offset(&self, number: u32) -> Result<u64, Error> {
        self.geometry.inode_offset(&self.groups, number)
    }

    pub(super) fn inode(&mut self, number: u32) -> Result<Inode, Error> {
        let held = self.held.iter().any(|&(ino, _)| ino == number);
        self.read_inode(number, held)
    }

    pub(super) fn read_inode(&mut self, number: u32, allow_unlinked: bool) -> Result<Inode, Error> {
        let corrupt = Error::Corrupt("inode", u64::from(number));
        let offset = self.inode_offset(number)?;
        let mut raw = vec![0; usize::from(self.superblock().inode_size)];
        self.read_metadata(offset, &mut raw)?;
        let sb = self.superblock();
        let extra_size = if raw.len() > GOOD_OLD_SIZE {
            usize::from(le16(&raw, GOOD_OLD_SIZE))
        } else {
            0
        };
        if extra_size % 4 != 0 || GOOD_OLD_SIZE + extra_size > raw.len() {
            return Err(corrupt);
        }
        let generation = le32(&raw, 100);
        let seed = csum::inode_seed(self.seed, number, generation);
        if sb.ro_compat & features::METADATA_CSUM != 0
            && !csum::verify_inode(seed, &raw, extra_size)
        {
            return Err(Error::Checksum("inode", u64::from(number)));
        }
        let mode = u32::from(le16(&raw, 0));
        let kind = mode & file_mode::S_IFMT;
        let links = u32::from(le16(&raw, 26));
        if kind == 0 || (links == 0 && !allow_unlinked) {
            return Err(corrupt);
        }
        let flags = le32(&raw, 32);
        let mut sectors = u64::from(le32(&raw, 28));
        if sb.ro_compat & 8 != 0 {
            sectors |= u64::from(le16(&raw, 116)) << 32;
            if flags & HUGE_FILE != 0 {
                sectors = sectors
                    .checked_mul(u64::from(sb.block_size) / SECTOR_SIZE as u64)
                    .ok_or(corrupt)?;
            }
        }
        let mut size = u64::from(le32(&raw, 4));
        if matches!(
            kind,
            file_mode::S_IFREG | file_mode::S_IFDIR | file_mode::S_IFLNK
        ) {
            size |= u64::from(le32(&raw, 108)) << 32;
        }
        if size > i64::MAX.unsigned_abs() {
            return Err(corrupt);
        }
        let mut block_map = [0; 60];
        block_map.copy_from_slice(&raw[40..100]);
        Ok(Inode {
            number,
            mode,
            links,
            uid: u32::from(le16(&raw, 2)) | u32::from(le16(&raw, 120)) << 16,
            gid: u32::from(le16(&raw, 24)) | u32::from(le16(&raw, 122)) << 16,
            size,
            sectors,
            flags,
            block_map,
            generation,
            seed,
            delete_next: le32(&raw, 20),
            file_acl: u64::from(le32(&raw, 104)) | u64::from(le16(&raw, 118)) << 32,
            atime: Timestamp::parse(&raw, extra_size, 8, 140),
            ctime: Timestamp::parse(&raw, extra_size, 12, 132),
            mtime: Timestamp::parse(&raw, extra_size, 16, 136),
        })
    }

    /// Read the on-disk inode generation counter (`i_generation`, #465).
    ///
    /// # Errors
    /// Returns an error if the inode is missing, corrupt or unreadable.
    pub fn generation(&mut self, number: u32) -> Result<u32, Error> {
        self.inode(number).map(|inode| inode.generation)
    }

    /// Read POSIX metadata for an inode.
    ///
    /// # Errors
    /// Returns an error if the inode is missing, corrupt or unreadable.
    pub fn stat(&mut self, number: u32, dev: u64) -> Result<Stat, Error> {
        let inode = self.inode(number)?;
        let st_rdev = if matches!(inode.kind(), file_mode::S_IFCHR | file_mode::S_IFBLK) {
            inode.device_number()
        } else {
            0
        };
        Ok(Stat {
            st_dev: dev,
            st_ino: u64::from(number),
            st_mode: inode.mode,
            st_nlink: inode.links,
            st_uid: inode.uid,
            st_gid: inode.gid,
            st_rdev,
            st_size: i64::try_from(inode.size)
                .map_err(|_| Error::Corrupt("inode size", u64::from(number)))?,
            st_blksize: i32::try_from(self.superblock().block_size)
                .map_err(|_| Error::Corrupt("block size", 0))?,
            st_blocks: i64::try_from(inode.sectors)
                .map_err(|_| Error::Corrupt("inode blocks", u64::from(number)))?,
            st_atime: inode.atime.seconds,
            st_atime_nsec: inode.atime.nanos,
            st_mtime: inode.mtime.seconds,
            st_mtime_nsec: inode.mtime.nanos,
            st_ctime: inode.ctime.seconds,
            st_ctime_nsec: inode.ctime.nanos,
            ..Stat::default()
        })
    }

    /// Read bytes of a regular file, stopping at EOF and zero-filling holes.
    ///
    /// # Errors
    /// Returns an error for an unreadable file or invalid block mapping.
    pub fn read(&mut self, number: u32, offset: u64, dst: &mut [u8]) -> Result<usize, Error> {
        let inode = self.inode(number)?;
        match inode.kind() {
            file_mode::S_IFREG => self.read_inode_bytes(&inode, offset, dst),
            file_mode::S_IFDIR => Err(Error::Io(-errno::EISDIR)),
            _ => Err(Error::Io(-errno::EINVAL)),
        }
    }

    /// Read a symlink target from inline inode storage or data blocks.
    ///
    /// # Errors
    /// Returns an error for a non-symlink, invalid bytes or unreadable storage.
    pub fn readlink(&mut self, number: u32) -> Result<String, Error> {
        let inode = self.inode(number)?;
        if inode.kind() != file_mode::S_IFLNK {
            return Err(Error::Io(-errno::EINVAL));
        }
        let error = Error::Corrupt("symlink", u64::from(number));
        let len = usize::try_from(inode.size).map_err(|_| error)?;
        if len == 0 || len >= 4096 {
            return Err(error);
        }
        let acl_sectors = if inode.file_acl == 0 {
            0
        } else {
            u64::from(self.superblock().block_size) / SECTOR_SIZE as u64
        };
        let mut target = vec![0; len];
        if inode.sectors == acl_sectors {
            target.copy_from_slice(inode.block_map.get(..len).ok_or(error)?);
        } else {
            self.read_inode_bytes(&inode, 0, &mut target)?;
        }
        if target.contains(&0) {
            return Err(error);
        }
        String::from_utf8(target).map_err(|_| Error::Unsupported("non-UTF-8 symlink"))
    }
}
