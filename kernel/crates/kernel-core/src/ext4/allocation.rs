//! Journalled allocation from ext4 block groups, including `flex_bg` layouts.

use core::ops::Range;
use hatos_fsprobe::{crc32c_raw, seal_superblock};

use super::{
    Error, Ext4Fs, GROUP_DESC_SIZE, Geometry, csum, le16, le32, mutation::Mutation, put16, put32,
};
use crate::{abi::errno, block::BlockDevice, jbd2::BLOCK_SIZE};

const BLOCK_UNINIT: u16 = 2;
const INODE_UNINIT: u16 = 1;
const SPARSE_SUPER: u32 = 1;
const SUPER_AT: usize = 1024;

#[derive(Clone, Copy)]
pub(super) enum Bitmap {
    Block,
    Inode { directory: bool },
}

impl Bitmap {
    fn flags(self) -> u16 {
        match self {
            Self::Block => BLOCK_UNINIT,
            Self::Inode { .. } => INODE_UNINIT,
        }
    }

    fn group_free(self) -> usize {
        match self {
            Self::Block => 12,
            Self::Inode { .. } => 14,
        }
    }

    fn group_checksum(self) -> usize {
        match self {
            Self::Block => 24,
            Self::Inode { .. } => 26,
        }
    }

    fn super_free(self) -> usize {
        match self {
            Self::Block => 0x0c,
            Self::Inode { .. } => 0x10,
        }
    }

    fn span(self, geometry: &Geometry) -> u32 {
        match self {
            Self::Block => geometry.superblock.blocks_per_group,
            Self::Inode { .. } => geometry.superblock.inodes_per_group,
        }
    }

    fn total(self, geometry: &Geometry) -> u32 {
        match self {
            Self::Block => u32::try_from(geometry.superblock.blocks).unwrap_or(u32::MAX),
            Self::Inode { .. } => geometry.inode_count,
        }
    }
}

fn power_of(mut group: u64, base: u64) -> bool {
    while group.is_multiple_of(base) && group > 1 {
        group /= base;
    }
    group == 1
}

impl<D: BlockDevice> Ext4Fs<D> {
    pub(super) fn validate_writable_layout(&mut self) -> Result<(), Error> {
        let sb = self.superblock();
        let blocks =
            u32::try_from(sb.blocks).map_err(|_| Error::Unsupported("large writable volume"))?;
        let count = self.geometry.groups();
        let gdt_blocks = (count * GROUP_DESC_SIZE).div_ceil(BLOCK_SIZE as u64);
        let table =
            (u64::from(sb.inodes_per_group) * u64::from(sb.inode_size)).div_ceil(BLOCK_SIZE as u64);
        let mut reserved = super::alloc::vec::Vec::new();
        reserved
            .try_reserve_exact(self.groups.len().saturating_mul(4))
            .map_err(|_| Error::Io(-errno::ENOMEM))?;
        let mut add = |start: u64, len: u64| -> Result<(), Error> {
            let end = start + len;
            if end > u64::from(blocks) {
                return Err(Error::Corrupt("writable layout", start));
            }
            let start =
                u32::try_from(start).map_err(|_| Error::Corrupt("writable layout", start))?;
            let end = u32::try_from(end).map_err(|_| Error::Corrupt("writable layout", end))?;
            reserved.push(start..end);
            Ok(())
        };
        for (index, group) in self.groups.iter().enumerate() {
            let index = index as u64;
            if sb.ro_compat & SPARSE_SUPER == 0
                || index <= 1
                || [3, 5, 7].into_iter().any(|base| power_of(index, base))
            {
                let start = index * u64::from(sb.blocks_per_group);
                if 1 + gdt_blocks > u64::from(sb.blocks_per_group) {
                    return Err(Error::Corrupt("backup descriptor layout", index));
                }
                add(start, 1 + gdt_blocks)?;
            }
            add(group.block_bitmap, 1)?;
            add(group.inode_bitmap, 1)?;
            add(group.inode_table, table)?;
        }
        reserved.sort_unstable_by_key(|range| range.start);
        if let Some(pair) = reserved.windows(2).find(|pair| pair[0].end > pair[1].start) {
            return Err(Error::Corrupt(
                "overlapping static metadata",
                u64::from(pair[1].start),
            ));
        }
        self.reserved = reserved;
        Ok(())
    }
}

pub(super) fn static_blocks(
    reserved: &[Range<u32>],
    range: Range<u32>,
) -> impl Iterator<Item = &Range<u32>> {
    let begin = reserved.partition_point(|entry| entry.end <= range.start);
    reserved[begin..]
        .iter()
        .take_while(move |entry| entry.start < range.end)
}

#[derive(Clone, Copy)]
pub(super) struct Allocation {
    pub start: u32,
    pub count: u32,
}

impl<D: BlockDevice> Mutation<'_, D> {
    pub(super) fn allocate(
        &mut self,
        kind: Bitmap,
        group_hint: u32,
        goal: Option<u32>,
        max_count: u32,
    ) -> Result<Allocation, Error> {
        let groups = u32::try_from(self.groups.len()).map_err(|_| Error::Io(-errno::EIO))?;
        for distance in 0..groups {
            let group = (group_hint + distance) % groups;
            if let Some(allocation) = self.allocate_in(kind, group, goal, max_count)? {
                return Ok(allocation);
            }
        }
        Err(Error::Io(-errno::ENOSPC))
    }

    fn allocate_in(
        &mut self,
        kind: Bitmap,
        group: u32,
        goal: Option<u32>,
        max_count: u32,
    ) -> Result<Option<Allocation>, Error> {
        self.edit_group(
            kind,
            group,
            Change::Allocate {
                goal,
                limit: max_count,
            },
        )
    }

    pub(super) fn free_blocks(&mut self, start: u32, count: u32) -> Result<(), Error> {
        let span = self.geometry.superblock.blocks_per_group;
        self.edit_group(Bitmap::Block, start / span, Change::Free { start, count })?;
        Ok(())
    }

    pub(super) fn free_inode(&mut self, number: u32, directory: bool) -> Result<(), Error> {
        let index = number
            .checked_sub(1)
            .ok_or(Error::Corrupt("free inode number", 0))?;
        let group = index / self.geometry.superblock.inodes_per_group;
        self.edit_group(
            Bitmap::Inode { directory },
            group,
            Change::Free {
                start: index,
                count: 1,
            },
        )?;
        Ok(())
    }

    fn edit_group(
        &mut self,
        kind: Bitmap,
        group: u32,
        change: Change,
    ) -> Result<Option<Allocation>, Error> {
        let descriptor_pos = BLOCK_SIZE as u64 + u64::from(group) * GROUP_DESC_SIZE;
        let desc_home = u32::try_from(descriptor_pos / BLOCK_SIZE as u64)
            .map_err(|_| Error::Io(-errno::EIO))?;
        let at = usize::try_from(descriptor_pos % BLOCK_SIZE as u64)
            .map_err(|_| Error::Io(-errno::EIO))?;
        let mut scratch = [0; BLOCK_SIZE];
        self.step
            .read(self.dev, desc_home, &mut scratch)
            .map_err(Error::Io)?;
        let mut desc = [0; 32];
        desc.copy_from_slice(&scratch[at..at + 32]);
        if csum::group_desc(self.seed, group, desc) != le16(&desc, 30) {
            return Err(Error::Checksum("group descriptor", u64::from(group)));
        }
        let free = u32::from(le16(&desc, kind.group_free()));
        if free == 0 && matches!(change, Change::Allocate { .. }) {
            return Ok(None);
        }

        let bitmap = self.bitmap_location(kind, group)?;
        self.load_bitmap(
            kind,
            &bitmap,
            &desc,
            &mut scratch,
            matches!(change, Change::Free { .. }),
        )?;
        let first = bitmap.range.start;
        let end = bitmap.range.end;
        let usable = end - first;
        let flags = le16(&desc, 18);
        let (index, count, left, freeing) =
            change
                .select(&scratch, first..end, free)
                .ok_or(Error::Corrupt(
                    "block group free count or bitmap",
                    u64::from(group),
                ))?;
        let start = first + index;
        let valid = match kind {
            Bitmap::Block => {
                static_blocks(self.reserved, start..start + count)
                    .next()
                    .is_none()
                    && (!freeing || (start..start + count).all(|block| self.step.valid_home(block)))
            }
            Bitmap::Inode { .. } => start + 1 >= self.geometry.first_ino,
        };
        if !valid {
            return Err(Error::Corrupt(
                "unallocated reserved entry",
                u64::from(start),
            ));
        }
        for bit in index..index + count {
            if freeing {
                scratch[bit as usize / 8] &= !(1 << (bit % 8));
            } else {
                mark(&mut scratch, bit);
            }
        }
        put16(
            &mut desc,
            kind.group_checksum(),
            csum::trunc(crc32c_raw(self.seed, &scratch[..bitmap.checksum_len])),
        );
        update_counts(
            &mut desc,
            kind,
            flags,
            left,
            usable - index - count,
            freeing,
        )?;
        let checksum = csum::group_desc(self.seed, group, desc);
        put16(&mut desc, 30, checksum);
        *self
            .step
            .get_write(self.dev, bitmap.home)
            .map_err(Error::Io)? = scratch;
        let table = self
            .step
            .get_write(self.dev, desc_home)
            .map_err(Error::Io)?;
        table[at..at + 32].copy_from_slice(&desc);
        self.adjust_free(
            kind,
            if freeing {
                i64::from(count)
            } else {
                -i64::from(count)
            },
        )?;
        let start = match kind {
            Bitmap::Block => start,
            Bitmap::Inode { .. } => start + 1,
        };
        Ok(Some(Allocation { start, count }))
    }

    fn bitmap_location(&self, kind: Bitmap, group: u32) -> Result<BitmapLocation, Error> {
        let span = kind.span(self.geometry);
        let first = group.checked_mul(span).ok_or(Error::Io(-errno::EIO))?;
        let end = first.saturating_add(span).min(kind.total(self.geometry));
        if end < first {
            return Err(Error::Corrupt("bitmap group bounds", u64::from(group)));
        }
        let map = self
            .groups
            .get(group as usize)
            .ok_or(Error::Corrupt("bitmap group bounds", u64::from(group)))?;
        let map_home = match kind {
            Bitmap::Block => map.block_bitmap,
            Bitmap::Inode { .. } => map.inode_bitmap,
        };
        let map_home = u32::try_from(map_home).map_err(|_| Error::Io(-errno::EIO))?;
        let checksum_len = span as usize / 8;
        Ok(BitmapLocation {
            home: map_home,
            range: first..end,
            checksum_len,
        })
    }

    fn load_bitmap(
        &mut self,
        kind: Bitmap,
        bitmap: &BitmapLocation,
        desc: &[u8; 32],
        scratch: &mut [u8; BLOCK_SIZE],
        freeing: bool,
    ) -> Result<(), Error> {
        let map_home = bitmap.home;
        let checksum_len = bitmap.checksum_len;
        let flags = le16(desc, 18);
        let free = u32::from(le16(desc, kind.group_free()));
        if flags & kind.flags() == 0 {
            self.step
                .read(self.dev, map_home, scratch)
                .map_err(Error::Io)?;
            if csum::trunc(crc32c_raw(self.seed, &scratch[..checksum_len]))
                != le16(desc, kind.group_checksum())
            {
                return Err(Error::Checksum("allocation bitmap", u64::from(map_home)));
            }
        } else {
            if freeing {
                return Err(Error::Corrupt(
                    "free in uninitialized bitmap",
                    u64::from(map_home),
                ));
            }
            self.init_bitmap(kind, bitmap.range.clone(), scratch);
            let available = scratch[..checksum_len]
                .iter()
                .map(|byte| byte.count_zeros())
                .sum::<u32>();
            if available != free {
                return Err(Error::Corrupt(
                    "uninitialized bitmap free count",
                    u64::from(map_home),
                ));
            }
        }

        Ok(())
    }

    fn init_bitmap(&self, kind: Bitmap, usable: Range<u32>, dst: &mut [u8; BLOCK_SIZE]) {
        dst.fill(0);
        let base = usable.start;
        match kind {
            Bitmap::Block => {
                for entry in static_blocks(self.reserved, usable.clone()) {
                    for number in entry.start.max(base)..entry.end.min(usable.end) {
                        mark(dst, number - base);
                    }
                }
            }
            Bitmap::Inode { .. } => {
                for number in base..(self.geometry.first_ino - 1).min(usable.end) {
                    mark(dst, number - base);
                }
            }
        }
        let count = usable.end - base;
        let tail = count.div_ceil(8) as usize;
        for bit in count..count.next_multiple_of(8) {
            mark(dst, bit);
        }
        dst[tail..].fill(0xff);
    }

    fn adjust_free(&mut self, kind: Bitmap, delta: i64) -> Result<(), Error> {
        let primary = self.step.get_write(self.dev, 0).map_err(Error::Io)?;
        let raw: &mut [u8; 1024] = (&mut primary[SUPER_AT..SUPER_AT + 1024])
            .try_into()
            .map_err(|_| Error::Io(-errno::EIO))?;
        let at = kind.super_free();
        let free = u32::try_from(i64::from(le32(raw, at)) + delta)
            .map_err(|_| Error::Corrupt("superblock free count", 0))?;
        if free > kind.total(self.geometry) {
            return Err(Error::Corrupt("superblock free count", 0));
        }
        put32(raw, at, free);
        seal_superblock(raw);
        match kind {
            Bitmap::Block => self.block_delta += delta,
            Bitmap::Inode { .. } => self.inode_delta += delta,
        }
        Ok(())
    }
}

fn allocated(bitmap: &[u8], bit: u32) -> bool {
    bitmap[bit as usize / 8] & (1 << (bit % 8)) != 0
}

fn mark(bitmap: &mut [u8], bit: u32) {
    bitmap[bit as usize / 8] |= 1 << (bit % 8);
}

fn choose_free(
    raw: &[u8],
    range: Range<u32>,
    goal: Option<u32>,
    limit: u32,
    free_count: u32,
) -> Option<(u32, u32, u32)> {
    let size = range.end - range.start;
    let preferred = goal
        .filter(|goal| range.contains(goal))
        .map_or(0, |goal| goal - range.start);
    let index = (preferred..size)
        .chain(0..preferred)
        .find(|&bit| !allocated(raw, bit))?;
    let count = u32::try_from(
        (index..size)
            .take(limit as usize)
            .take_while(|&bit| !allocated(raw, bit))
            .count(),
    )
    .ok()?;
    let remaining = free_count.checked_sub(count)?;
    (count != 0).then_some((index, count, remaining))
}

fn update_counts(
    desc: &mut [u8; 32],
    kind: Bitmap,
    flags: u16,
    left: u32,
    inode_tail: u32,
    freeing: bool,
) -> Result<(), Error> {
    put16(desc, 18, flags & !kind.flags());
    put16(
        desc,
        kind.group_free(),
        u16::try_from(left).map_err(|_| Error::Io(-errno::EIO))?,
    );
    if let Bitmap::Inode { directory } = kind {
        if !freeing {
            let unused = u32::from(le16(desc, 28)).min(inode_tail);
            put16(
                desc,
                28,
                u16::try_from(unused).map_err(|_| Error::Io(-errno::EIO))?,
            );
        }
        if directory {
            let used = le16(desc, 16)
                .checked_add_signed(if freeing { -1 } else { 1 })
                .ok_or(Error::Io(-errno::EIO))?;
            put16(desc, 16, used);
        }
    }
    Ok(())
}

struct BitmapLocation {
    home: u32,
    range: Range<u32>,
    checksum_len: usize,
}

enum Change {
    Allocate { goal: Option<u32>, limit: u32 },
    Free { start: u32, count: u32 },
}

impl Change {
    fn select(self, raw: &[u8], range: Range<u32>, free: u32) -> Option<(u32, u32, u32, bool)> {
        match self {
            Self::Allocate { goal, limit } => {
                let (index, count, left) = choose_free(raw, range, goal, limit, free)?;
                Some((index, count, left, false))
            }
            Self::Free { start, count } => {
                let end = start.checked_add(count)?;
                if count == 0 || !range.contains(&start) || end > range.end {
                    return None;
                }
                let index = start - range.start;
                let available = free.checked_add(count)?;
                ((index..index + count).all(|bit| allocated(raw, bit))
                    && available <= range.end - range.start)
                    .then_some((index, count, available, true))
            }
        }
    }
}
