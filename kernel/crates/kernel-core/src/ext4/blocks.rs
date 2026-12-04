//! Read block mappings without allocating blocks or replaying the journal.

use super::alloc::vec::Vec;
use hatos_fsprobe::crc32c_raw;

use super::{
    Error, Ext4Fs, features,
    inode::{EXTENTS, Inode},
    le16, le32, read_exact,
};
use crate::block::BlockDevice;

const EXTENT_MAGIC: u16 = 0xf30a;
const EXTENT_HEADER: usize = 12;
const EXTENT_ENTRY: usize = 12;
const DIRECT_COUNT: u64 = 12;
const MAX_EXTENT_DEPTH: u16 = 5;

#[derive(Clone, Copy)]
struct ExtentHeader {
    entries: usize,
    capacity: usize,
    depth: u16,
}

fn header(bytes: &[u8], tail_size: usize, id: u64) -> Result<ExtentHeader, Error> {
    let error = Error::Corrupt("extent header", id);
    let entries = usize::from(le16(bytes, 2));
    let capacity = usize::from(le16(bytes, 4));
    let depth = le16(bytes, 6);
    if le16(bytes, 0) != EXTENT_MAGIC
        || depth > MAX_EXTENT_DEPTH
        || entries > capacity
        || (depth > 0 && entries == 0)
        || capacity == 0
        || EXTENT_HEADER + capacity * EXTENT_ENTRY + tail_size > bytes.len()
    {
        return Err(error);
    }
    Ok(ExtentHeader {
        entries,
        capacity,
        depth,
    })
}

fn extent_entries(bytes: &[u8], header: ExtentHeader) -> impl Iterator<Item = &[u8; EXTENT_ENTRY]> {
    let end = EXTENT_HEADER + header.entries * EXTENT_ENTRY;
    bytes[EXTENT_HEADER..end]
        .as_chunks::<EXTENT_ENTRY>()
        .0
        .iter()
}

impl<D: BlockDevice> Ext4Fs<D> {
    pub(super) fn read_inode_bytes(
        &mut self,
        inode: &Inode,
        offset: u64,
        dst: &mut [u8],
    ) -> Result<usize, Error> {
        let count = dst
            .len()
            .min(usize::try_from(inode.size.saturating_sub(offset)).unwrap_or(usize::MAX));
        let block_size = u64::from(self.superblock().block_size);
        let mut done = 0;
        while done < count {
            let position = offset + done as u64;
            let logical = position / block_size;
            let within = position % block_size;
            let chunk =
                (count - done).min(usize::try_from(block_size - within).unwrap_or(usize::MAX));
            let output = &mut dst[done..done + chunk];
            if let Some(physical) = self.map_block(inode, logical)? {
                read_exact(&mut self.device, physical * block_size + within, output)?;
            } else {
                output.fill(0);
            }
            done += chunk;
        }
        Ok(done)
    }

    pub(super) fn map_block(&mut self, inode: &Inode, logical: u64) -> Result<Option<u64>, Error> {
        if inode.flags & EXTENTS != 0 {
            self.map_extent(inode, logical)
        } else {
            self.map_indirect(inode, logical)
        }
    }

    fn map_extent(&mut self, inode: &Inode, logical: u64) -> Result<Option<u64>, Error> {
        let mut bytes = &inode.block_map[..];
        let mut external = Vec::new();
        let mut number = u64::from(inode.number);
        let mut expected_depth = None;
        let mut minimum = 0;
        let mut maximum = u64::from(u32::MAX) + 1;
        let checksummed = self.superblock().ro_compat & features::METADATA_CSUM != 0;
        loop {
            let tail_size = usize::from(expected_depth.is_some() && checksummed) * 4;
            let h = header(bytes, tail_size, number)?;
            if let Some(expected) = expected_depth {
                if h.depth != expected {
                    return Err(Error::Corrupt("extent depth", number));
                }
                if checksummed {
                    let end = EXTENT_HEADER + h.capacity * EXTENT_ENTRY;
                    if crc32c_raw(inode.seed, &bytes[..end]) != le32(bytes, end) {
                        return Err(Error::Checksum("extent block", number));
                    }
                }
            }
            if h.depth == 0 {
                return self.map_leaf(bytes, h, logical, minimum, maximum, number);
            }
            let mut selected = None;
            let mut next_start = maximum;
            let mut previous = None;
            for item in extent_entries(bytes, h) {
                let first = u64::from(le32(item, 0));
                let child = u64::from(le32(item, 4)) | u64::from(le16(item, 8)) << 32;
                if first < minimum
                    || first >= maximum
                    || previous.is_some_and(|p| p >= first)
                    || !self.valid_block(child)
                {
                    return Err(Error::Corrupt("extent index", number));
                }
                if first <= logical {
                    selected = Some((first, child));
                } else if next_start == maximum {
                    next_start = first;
                }
                previous = Some(first);
            }
            let Some((first, child)) = selected else {
                return Ok(None);
            };
            if external.is_empty() {
                external.resize(self.superblock().block_size as usize, 0);
            }
            self.read_block(child, &mut external)?;
            bytes = &external;
            expected_depth = Some(h.depth - 1);
            number = child;
            minimum = first;
            maximum = next_start;
        }
    }

    fn map_leaf(
        &self,
        bytes: &[u8],
        header: ExtentHeader,
        logical: u64,
        minimum: u64,
        maximum: u64,
        id: u64,
    ) -> Result<Option<u64>, Error> {
        let mut previous_end = minimum;
        let mut mapped = None;
        for item in extent_entries(bytes, header) {
            let start = u64::from(le32(item, 0));
            let encoded = le16(item, 4);
            let uninitialized = encoded > 0x8000;
            let len = u64::from(if uninitialized {
                encoded - 0x8000
            } else {
                encoded
            });
            let end = start + len;
            let physical = u64::from(le32(item, 8)) | u64::from(le16(item, 6)) << 32;
            if len == 0
                || start < previous_end
                || end > maximum
                || !self.valid_block(physical)
                || physical + len > self.superblock().blocks
            {
                return Err(Error::Corrupt("extent", id));
            }
            if (start..end).contains(&logical) && !uninitialized {
                mapped = Some(physical + logical - start);
            }
            previous_end = end;
        }
        Ok(mapped)
    }

    fn map_indirect(&mut self, inode: &Inode, logical: u64) -> Result<Option<u64>, Error> {
        let corrupt = Error::Corrupt("legacy block map", u64::from(inode.number));
        if logical < DIRECT_COUNT {
            let index = usize::try_from(logical).map_err(|_| corrupt)?;
            return self.optional_block(u64::from(le32(&inode.block_map, index * 4)));
        }
        let addresses = u64::from(self.superblock().block_size) / 4;
        let mut relative = logical - DIRECT_COUNT;
        let mut span = addresses;
        for depth in 1..=3 {
            if relative < span {
                let mut physical = u64::from(le32(&inode.block_map, (11 + depth) * 4));
                let mut divisor = span;
                for _ in 0..depth {
                    if self.optional_block(physical)?.is_none() {
                        return Ok(None);
                    }
                    divisor /= addresses;
                    let index = relative / divisor;
                    relative %= divisor;
                    let offset = physical * u64::from(self.superblock().block_size) + index * 4;
                    let mut raw = [0; 4];
                    read_exact(&mut self.device, offset, &mut raw)?;
                    physical = u64::from(u32::from_le_bytes(raw));
                }
                return self.optional_block(physical);
            }
            relative -= span;
            span *= addresses;
        }
        Err(corrupt)
    }

    fn optional_block(&self, number: u64) -> Result<Option<u64>, Error> {
        if number == 0 {
            return Ok(None);
        }
        if !self.valid_block(number) {
            return Err(Error::Corrupt("block pointer", number));
        }
        Ok(Some(number))
    }

    fn valid_block(&self, number: u64) -> bool {
        number > u64::from(self.superblock().first_data_block) && number < self.superblock().blocks
    }

    pub(super) fn read_block(&mut self, physical: u64, dst: &mut [u8]) -> Result<(), Error> {
        let size = u64::from(self.superblock().block_size);
        if !self.valid_block(physical) || dst.len() as u64 != size {
            return Err(Error::Corrupt("block pointer", physical));
        }
        read_exact(&mut self.device, physical * size, dst)
    }
}
