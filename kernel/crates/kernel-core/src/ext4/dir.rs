//! Linear directory lookup, including the leaves of indexed directories.

use super::alloc::{collections::BTreeSet, string::String, vec, vec::Vec};
use hatos_fsprobe::crc32c_raw;

use super::{
    Error, Ext4Fs, ROOT_INO, features,
    inode::{INDEXED_DIR, Inode},
    le16, le32,
};
use crate::{
    abi::{d_type, errno, file_mode},
    block::BlockDevice,
    vfs::DirEntry,
};

// The VFS currently materializes a directory snapshot at open time.
const MAX_DIRECTORY_BLOCKS: u64 = 65_536;
const MAX_SNAPSHOT_BYTES: usize = 4 * 1024 * 1024;
const ENTRY_HEADER: usize = 8;
const LEAF_TAIL: usize = 12;
const INDEX_ENTRY: usize = 8;
const INDEX_TAIL: usize = 8;
const INDEX_ROOT_OFFSET: usize = 32;
const LEAF_TAIL_TYPE: u8 = 0xde;

fn record_length(value: u16, block_size: usize) -> usize {
    if block_size == 65_536 && (value == 0 || value == u16::MAX) {
        return block_size;
    }
    usize::from(value)
}

fn entry_type(value: u8) -> Result<u8, ()> {
    Ok(match value {
        0 => d_type::DT_UNKNOWN,
        1 => d_type::DT_REG,
        2 => d_type::DT_DIR,
        3 => d_type::DT_CHR,
        4 => d_type::DT_BLK,
        5 => d_type::DT_FIFO,
        6 => d_type::DT_SOCK,
        7 => d_type::DT_LNK,
        _ => return Err(()),
    })
}

fn entries(
    bytes: &[u8],
    limit: usize,
    inode_count: u32,
    id: u64,
    visit: &mut impl FnMut(u32, u8, &[u8]) -> Result<bool, Error>,
) -> Result<bool, Error> {
    let error = Error::Corrupt("directory entry", id);
    let mut pos = 0;
    while pos < limit {
        let entry = bytes.get(pos..pos + ENTRY_HEADER).ok_or(error)?;
        let len = record_length(le16(entry, 4), bytes.len());
        let end = pos + len;
        if len < ENTRY_HEADER || !len.is_multiple_of(4) || end > limit {
            return Err(error);
        }
        let ino = le32(entry, 0);
        if ino != 0 {
            let name_len = usize::from(entry[6]);
            if ino > inode_count || name_len == 0 || name_len + ENTRY_HEADER > len {
                return Err(error);
            }
            let name = &bytes[pos + ENTRY_HEADER..pos + ENTRY_HEADER + name_len];
            if name.contains(&0) || name.contains(&b'/') {
                return Err(error);
            }
            let kind = entry_type(entry[7]).map_err(|()| error)?;
            if visit(ino, kind, name)? {
                return Ok(true);
            }
        }
        pos = end;
    }
    Ok(false)
}

fn leaf_limit(bytes: &[u8], inode: &Inode, physical: u64, checksum: bool) -> Result<usize, Error> {
    if !checksum {
        return Ok(bytes.len());
    }
    let end = bytes.len() - LEAF_TAIL;
    let tail = &bytes[end..];
    if le32(tail, 0) != 0 || le16(tail, 4) != 12 || tail[6] != 0 || tail[7] != LEAF_TAIL_TYPE {
        return Err(Error::Corrupt("directory checksum tail", physical));
    }
    if crc32c_raw(inode.seed, &bytes[..end]) != le32(tail, 8) {
        return Err(Error::Checksum("directory block", physical));
    }
    Ok(end)
}

fn verify_index(
    bytes: &[u8],
    inode: &Inode,
    physical: u64,
    root: bool,
    checksum: bool,
) -> Result<(), Error> {
    let offset = if root {
        INDEX_ROOT_OFFSET
    } else {
        ENTRY_HEADER
    };
    let limit = usize::from(le16(bytes, offset));
    let count = usize::from(le16(bytes, offset + 2));
    let tail_size = if checksum { INDEX_TAIL } else { 0 };
    let end = offset + limit * INDEX_ENTRY;
    let error = Error::Corrupt("directory index", physical);
    if count == 0 || count > limit || end + tail_size > bytes.len() {
        return Err(error);
    }
    if root
        && (le32(bytes, 24) != 0
            || bytes[29] != 8
            || record_length(le16(bytes, 4), bytes.len()) != 12
            || record_length(le16(bytes, 16), bytes.len()) != bytes.len() - 12)
    {
        return Err(error);
    }
    if checksum {
        let crc = crc32c_raw(inode.seed, &bytes[..offset + count * INDEX_ENTRY]);
        let crc = crc32c_raw(crc32c_raw(crc, &bytes[end..end + 4]), &[0; 4]);
        if crc != le32(bytes, end + 4) {
            return Err(Error::Checksum("directory index", physical));
        }
    }
    Ok(())
}

impl<D: BlockDevice> Ext4Fs<D> {
    fn visit_dir(
        &mut self,
        number: u32,
        mut visit: impl FnMut(u32, u8, &[u8]) -> Result<bool, Error>,
    ) -> Result<(), Error> {
        let inode = self.inode(number)?;
        if inode.kind() != file_mode::S_IFDIR {
            return Err(Error::Io(-errno::ENOTDIR));
        }
        let block_size = u64::from(self.superblock().block_size);
        let checksum = self.superblock().ro_compat & features::METADATA_CSUM != 0;
        let indexed = inode.flags & INDEXED_DIR != 0;
        let blocks = inode.size / block_size;
        if inode.size == 0 || inode.size % block_size != 0 {
            return Err(Error::Corrupt("directory size", u64::from(number)));
        }
        if blocks > self.superblock().blocks || inode.size > inode.sectors * 512 {
            return Err(Error::Corrupt("directory allocation", u64::from(number)));
        }
        if blocks > MAX_DIRECTORY_BLOCKS {
            return Err(Error::Io(-errno::EFBIG));
        }
        let mut visited = BTreeSet::new();
        let mut bytes = vec![0; self.superblock().block_size as usize];
        for logical in 0..blocks {
            let physical = self
                .map_block(&inode, logical)?
                .ok_or(Error::Corrupt("directory hole", u64::from(number)))?;
            if !visited.insert(physical) {
                return Err(Error::Corrupt("duplicate directory block", physical));
            }
            self.read_block(physical, &mut bytes)?;
            let is_root_index = indexed && logical == 0;
            let is_internal_index = indexed
                && le32(&bytes, 0) == 0
                && record_length(le16(&bytes, 4), bytes.len()) == bytes.len();
            let limit = if is_root_index || is_internal_index {
                verify_index(&bytes, &inode, physical, is_root_index, checksum)?;
                if is_internal_index {
                    continue;
                }
                // The root's dotdot entry spans the index metadata. Parsing the
                // two directory records reaches the end without reading any keys.
                bytes.len()
            } else {
                leaf_limit(&bytes, &inode, physical, checksum)?
            };
            if entries(
                &bytes,
                limit,
                self.geometry.inode_count,
                physical,
                &mut visit,
            )? {
                break;
            }
        }
        Ok(())
    }

    /// Find a literal child of an ext4 directory.
    ///
    /// # Errors
    /// Returns `ENOENT` for a missing name or an error for invalid directory data.
    pub fn lookup(&mut self, dir: u32, name: &str) -> Result<u32, Error> {
        let mut found = None;
        self.visit_dir(dir, |ino, _, bytes| {
            if bytes == name.as_bytes() {
                found = Some(ino);
            }
            Ok(found.is_some())
        })?;
        found.ok_or(Error::Io(-errno::ENOENT))
    }

    /// List an ext4 directory with its dot entries and reported file types.
    ///
    /// # Errors
    /// Returns an error for an invalid directory or a name HATOS cannot represent.
    pub fn readdir(&mut self, dir: u32) -> Result<Vec<DirEntry>, Error> {
        let mut entries = Vec::new();
        let mut snapshot_bytes = 0;
        self.visit_dir(dir, |ino, kind, name| {
            let name = core::str::from_utf8(name)
                .map_err(|_| Error::Unsupported("non-UTF-8 directory name"))?;
            snapshot_bytes += size_of::<DirEntry>() + name.len();
            if snapshot_bytes > MAX_SNAPSHOT_BYTES {
                return Err(Error::Io(-errno::EFBIG));
            }
            entries
                .try_reserve(1)
                .map_err(|_| Error::Io(-errno::ENOMEM))?;
            let mut owned = String::new();
            owned
                .try_reserve_exact(name.len())
                .map_err(|_| Error::Io(-errno::ENOMEM))?;
            owned.push_str(name);
            entries.push(DirEntry {
                ino: u64::from(ino),
                name: owned,
                kind,
            });
            Ok(false)
        })?;
        Ok(entries)
    }

    /// Reconstruct the filesystem-relative name of a directory from its parent entries.
    ///
    /// # Errors
    /// Returns an error if the directory has no live name, contains an invalid
    /// parent chain, or cannot be represented as a HATOS path.
    pub fn directory_path(&mut self, mut dir: u32) -> Result<String, Error> {
        let mut names = Vec::new();
        let mut length = 0;
        while dir != ROOT_INO {
            let parent = self.parent(dir)?;
            if parent == dir {
                return Err(Error::Corrupt("directory parent", u64::from(dir)));
            }
            let mut name = None;
            self.visit_dir(parent, |ino, _, bytes| {
                if ino == dir && bytes != b"." && bytes != b".." {
                    name =
                        Some(String::from(core::str::from_utf8(bytes).map_err(|_| {
                            Error::Unsupported("non-UTF-8 directory name")
                        })?));
                }
                Ok(name.is_some())
            })?;
            let name = name.ok_or(Error::Corrupt("directory parent", u64::from(dir)))?;
            length += name.len() + 1;
            if length >= 4096 {
                return Err(Error::Corrupt("directory path length", u64::from(dir)));
            }
            names.push(name);
            dir = parent;
        }
        let mut path = String::new();
        for name in names.into_iter().rev() {
            path.push('/');
            path.push_str(&name);
        }
        if path.is_empty() {
            path.push('/');
        }
        Ok(path)
    }

    /// Return the directory inode's parent. The root is its own parent.
    ///
    /// # Errors
    /// Returns an error for invalid directory data or an absent parent entry.
    pub fn parent(&mut self, dir: u32) -> Result<u32, Error> {
        if dir == ROOT_INO {
            Ok(ROOT_INO)
        } else {
            self.lookup(dir, "..")
        }
    }
}

#[derive(Clone, Copy)]
pub(super) struct InsertSlot {
    pub block: u32,
    pub record: usize,
    pub used: usize,
}

impl<D: BlockDevice> Ext4Fs<D> {
    pub(super) fn insert_slot(
        &mut self,
        inode: &Inode,
        name: &str,
    ) -> Result<Option<InsertSlot>, Error> {
        use crate::jbd2::BLOCK_SIZE;

        if inode.kind() != file_mode::S_IFDIR {
            return Err(Error::Io(-errno::ENOTDIR));
        }
        if inode.flags & INDEXED_DIR != 0 {
            return Err(Error::Unsupported("indexed directory mutation"));
        }
        // Lookup checks every block when the name is absent, including
        // duplicate mappings, directory size, checksums, and entry boundaries.
        match self.lookup(inode.number, name) {
            Err(Error::Io(err)) if err == -errno::ENOENT => {}
            Err(err) => return Err(err),
            Ok(_) => return Err(Error::Io(-errno::EEXIST)),
        }
        let mut data = [0; BLOCK_SIZE];
        for logical in 0..inode.size / BLOCK_SIZE as u64 {
            let physical = self
                .map_block(inode, logical)?
                .ok_or(Error::Corrupt("directory hole", u64::from(inode.number)))?;
            self.read_block(physical, &mut data)?;
            let limit = leaf_limit(&data, inode, physical, true)?;
            let mut offset = 0;
            while offset < limit {
                let len = usize::from(le16(&data, offset + 4));
                let used = if le32(&data, offset) == 0 {
                    0
                } else {
                    min_record(usize::from(data[offset + 6]))
                };
                if len - used >= min_record(name.len()) {
                    let block = u32::try_from(physical)
                        .map_err(|_| Error::Corrupt("directory block", physical))?;
                    if super::allocation::static_blocks(
                        &self.reserved,
                        block..block.saturating_add(1),
                    )
                    .next()
                    .is_some()
                    {
                        return Err(Error::Corrupt(
                            "directory overlaps static metadata",
                            physical,
                        ));
                    }
                    return Ok(Some(InsertSlot {
                        block,
                        record: offset,
                        used,
                    }));
                }
                offset += len;
            }
        }
        Ok(None)
    }
}

fn min_record(len: usize) -> usize {
    (ENTRY_HEADER + len).next_multiple_of(4)
}

pub(super) fn initialize_leaf(bytes: &mut [u8], seed: u32) {
    bytes.fill(0);
    let end = bytes.len() - LEAF_TAIL;
    super::put16(bytes, 4, u16::try_from(end).unwrap_or(0));
    super::put16(bytes, end + 4, 12);
    bytes[end + 7] = LEAF_TAIL_TYPE;
    seal_leaf(bytes, seed);
}

pub(super) fn insert_at(
    bytes: &mut [u8],
    record: usize,
    used: usize,
    ino: u32,
    kind: u8,
    name: &str,
    seed: u32,
) {
    let len = usize::from(le16(bytes, record + 4));
    let offset = record + used;
    if used != 0 {
        super::put16(bytes, record + 4, u16::try_from(used).unwrap_or(0));
    }
    bytes[offset..record + len].fill(0);
    super::put32(bytes, offset, ino);
    super::put16(bytes, offset + 4, u16::try_from(len - used).unwrap_or(0));
    bytes[offset + 6] = u8::try_from(name.len()).unwrap_or(0);
    bytes[offset + 7] = kind;
    bytes[offset + ENTRY_HEADER..offset + ENTRY_HEADER + name.len()]
        .copy_from_slice(name.as_bytes());
    seal_leaf(bytes, seed);
}

pub(super) fn new_directory(bytes: &mut [u8], ino: u32, parent: u32, seed: u32) {
    initialize_leaf(bytes, seed);
    insert_at(bytes, 0, 0, ino, 2, ".", seed);
    insert_at(bytes, 0, min_record(1), parent, 2, "..", seed);
}

pub(super) fn seal_leaf(bytes: &mut [u8], seed: u32) {
    let end = bytes.len() - LEAF_TAIL;
    let checksum = crc32c_raw(seed, &bytes[..end]);
    super::put32(bytes, end + 8, checksum);
}

#[derive(Clone, Copy)]
pub(super) struct EntryLocation {
    pub number: u32,
    pub block: u32,
    pub offset: usize,
}

impl<D: BlockDevice> Ext4Fs<D> {
    pub(super) fn entry_location(
        &mut self,
        inode: &Inode,
        name: &str,
    ) -> Result<EntryLocation, Error> {
        use crate::jbd2::BLOCK_SIZE;
        if inode.kind() != file_mode::S_IFDIR {
            return Err(Error::Io(-errno::ENOTDIR));
        }
        if inode.flags & INDEXED_DIR != 0 {
            return Err(Error::Unsupported("indexed directory mutation"));
        }
        // Reject corrupt records and verify inode numbers through the normal parser.
        let number = self.lookup(inode.number, name)?;
        let mut data = [0; BLOCK_SIZE];
        for logical in 0..inode.size / BLOCK_SIZE as u64 {
            let physical = self
                .map_block(inode, logical)?
                .ok_or(Error::Corrupt("directory hole", u64::from(inode.number)))?;
            self.read_block(physical, &mut data)?;
            let limit = leaf_limit(&data, inode, physical, true)?;
            let mut offset = 0;
            while offset < limit {
                let len = usize::from(le16(&data, offset + 4));
                if len < ENTRY_HEADER
                    || !len.is_multiple_of(4)
                    || len > limit - offset
                    || usize::from(data[offset + 6]) > len - ENTRY_HEADER
                {
                    return Err(Error::Corrupt("directory entry", physical));
                }
                let length = usize::from(data[offset + 6]);
                if le32(&data, offset) == number
                    && &data[offset + ENTRY_HEADER..offset + ENTRY_HEADER + length]
                        == name.as_bytes()
                {
                    let block = u32::try_from(physical)
                        .map_err(|_| Error::Corrupt("directory block", physical))?;
                    if super::allocation::static_blocks(
                        &self.reserved,
                        block..block.saturating_add(1),
                    )
                    .next()
                    .is_some()
                    {
                        return Err(Error::Corrupt(
                            "directory overlaps static metadata",
                            physical,
                        ));
                    }
                    return Ok(EntryLocation {
                        number,
                        block,
                        offset,
                    });
                }
                offset += len;
            }
        }
        Err(Error::Io(-errno::ENOENT))
    }
}

pub(super) fn remove_at(bytes: &mut [u8], slot: EntryLocation, seed: u32) -> Result<(), Error> {
    let corrupt = Error::Corrupt("directory removal slot", u64::from(slot.block));
    let mut previous = None;
    let mut position = 0;
    while position < slot.offset {
        previous = Some(position);
        let len = usize::from(le16(bytes, position + 4));
        if len < ENTRY_HEADER || len > slot.offset - position {
            return Err(corrupt);
        }
        position += len;
    }
    if le32(bytes, position) != slot.number {
        return Err(corrupt);
    }
    let len = usize::from(le16(bytes, position + 4));
    if len < ENTRY_HEADER || bytes.len() - LEAF_TAIL - position < len {
        return Err(corrupt);
    }
    bytes[position..position + len].fill(0);
    let merged = previous.unwrap_or(position);
    let length = u16::try_from(position + len - merged).map_err(|_| corrupt)?;
    super::put16(bytes, merged + 4, length);
    seal_leaf(bytes, seed);
    Ok(())
}

pub(super) fn retarget(
    bytes: &mut [u8],
    slot: EntryLocation,
    number: u32,
    kind: u8,
    seed: u32,
) -> Result<(), Error> {
    if le32(bytes, slot.offset) != slot.number {
        return Err(Error::Corrupt(
            "directory replacement slot",
            u64::from(slot.block),
        ));
    }
    super::put32(bytes, slot.offset, number);
    bytes[slot.offset + 7] = kind;
    seal_leaf(bytes, seed);
    Ok(())
}
