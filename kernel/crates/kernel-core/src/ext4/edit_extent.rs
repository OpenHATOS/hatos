//! Insert initialized extents into an inode or its depth-one leaves.

use super::{
    Error,
    alloc::vec::Vec,
    allocation::{Bitmap, static_blocks},
    inode::Inode,
    le16, le32,
    mutation::Mutation,
    put16, put32,
};
use crate::{abi::errno, block::BlockDevice, jbd2::BLOCK_SIZE};
use hatos_fsprobe::crc32c_raw;

const MAGIC: u16 = 0xf30a;
const HEADER: usize = 12;
const RECORD: usize = 12;
const INLINE: usize = 4;
const LEAF: usize = (BLOCK_SIZE - HEADER - 4) / RECORD;
pub(super) const MAX_EXTENT_LEN: u32 = 32_768;
/// Maximum length of an unwritten extent (`ee_len` stores `len + 32768`, which must fit in `u16`).
pub(super) const MAX_UNWRITTEN_LEN: u32 = MAX_EXTENT_LEN - 1;

#[derive(Clone, Copy)]
struct Extent {
    start: u32,
    physical: u32,
    len: u32,
    unwritten: bool,
}

impl Extent {
    fn end(self) -> u64 {
        u64::from(self.start) + u64::from(self.len)
    }
}

#[derive(Clone, Copy)]
struct Index {
    start: u32,
    physical: u32,
}

pub(super) struct ExtentPlan {
    entries: Vec<Extent>,
    indexes: Vec<Index>,
    index: usize,
    ceiling: u64,
}

pub(super) enum Mapping {
    Data { physical: u32, count: u32 },
    Hole { count: u32, after: Option<u32> },
    Unwritten { physical: u32, count: u32 },
}

pub(super) fn empty_root() -> [u8; 60] {
    let mut raw = [0; 60];
    write_header(&mut raw, 0, INLINE, 0);
    raw
}

fn write_header(raw: &mut [u8], count: usize, capacity: usize, depth: u16) {
    raw.fill(0);
    put16(raw, 0, MAGIC);
    put16(raw, 2, u16::try_from(count).unwrap_or(0));
    put16(raw, 4, u16::try_from(capacity).unwrap_or(0));
    put16(raw, 6, depth);
}

fn read_header(raw: &[u8], max: usize, depth: u16, id: u64) -> Result<(usize, usize), Error> {
    let count = usize::from(le16(raw, 2));
    let capacity = usize::from(le16(raw, 4));
    if le16(raw, 0) != MAGIC
        || le16(raw, 6) != depth
        || count > capacity
        || capacity == 0
        || capacity > max
        || (depth > 0 && count == 0)
    {
        return Err(Error::Corrupt("writable extent header", id));
    }
    Ok((count, capacity))
}

fn decode(
    raw: &[u8],
    count: usize,
    blocks: u64,
    min: u64,
    max: u64,
    id: u64,
) -> Result<Vec<Extent>, Error> {
    let mut entries = Vec::new();
    entries
        .try_reserve_exact(count + 2)
        .map_err(|_| Error::Io(-errno::ENOMEM))?;
    let mut end = min;
    for offset in (HEADER..HEADER + count * RECORD).step_by(RECORD) {
        let len = u32::from(le16(raw, offset + 4));
        let unwritten = len > MAX_EXTENT_LEN;
        let entry = Extent {
            start: le32(raw, offset),
            physical: le32(raw, offset + 8),
            len: if unwritten { len - MAX_EXTENT_LEN } else { len },
            unwritten,
        };
        if entry.len == 0
            || u64::from(entry.start) < end
            || entry.end() > max
            || le16(raw, offset + 6) != 0
            || entry.physical == 0
            || u64::from(entry.physical) + u64::from(entry.len) > blocks
        {
            return Err(Error::Corrupt("writable extent", id));
        }
        end = entry.end();
        entries.push(entry);
    }
    Ok(entries)
}

impl ExtentPlan {
    pub fn mapping(&self, logical: u32) -> Mapping {
        let position = u64::from(logical);
        let index = self.entries.partition_point(|entry| entry.start <= logical);
        let previous = index.checked_sub(1).map(|at| self.entries[at]);
        if let Some(entry) = previous
            && position < entry.end()
        {
            let physical = entry.physical + (logical - entry.start);
            let count = entry.len - (logical - entry.start);
            return if entry.unwritten {
                Mapping::Unwritten { physical, count }
            } else {
                Mapping::Data { physical, count }
            };
        }
        let next = self
            .entries
            .get(index)
            .map_or(self.ceiling, |entry| u64::from(entry.start));
        Mapping::Hole {
            count: u32::try_from(next - position).unwrap_or(u32::MAX),
            after: previous
                .filter(|entry| entry.end() == position)
                .and_then(|entry| entry.physical.checked_add(entry.len)),
        }
    }
}

impl<D: BlockDevice> Mutation<'_, D> {
    pub(super) fn extent_plan(&mut self, inode: &Inode, logical: u32) -> Result<ExtentPlan, Error> {
        let id = u64::from(inode.number);
        if inode.flags & super::inode::EXTENTS == 0 {
            return Err(Error::Unsupported("mutation of indirect block maps"));
        }
        let tree_end = u64::from(u32::MAX) + 1;
        let blocks = self.geometry.superblock.blocks;
        let depth = le16(&inode.block_map, 6);
        if depth == 0 {
            let (count, _) = read_header(&inode.block_map, INLINE, 0, id)?;
            let entries = decode(&inode.block_map, count, blocks, 0, tree_end, id)?;
            return Ok(ExtentPlan {
                entries,
                indexes: Vec::new(),
                index: 0,
                ceiling: tree_end,
            });
        }
        if depth != 1 {
            return Err(Error::Io(-errno::EFBIG));
        }

        let (count, _) = read_header(&inode.block_map, INLINE, 1, id)?;
        let mut indexes = Vec::<Index>::new();
        indexes
            .try_reserve_exact(INLINE)
            .map_err(|_| Error::Io(-errno::ENOMEM))?;
        for offset in (HEADER..HEADER + count * RECORD).step_by(RECORD) {
            let start = le32(&inode.block_map, offset);
            let physical = le32(&inode.block_map, offset + 4);
            if le16(&inode.block_map, offset + 8) != 0
                || physical == 0
                || u64::from(physical) >= blocks
                || static_blocks(self.reserved, physical..physical.saturating_add(1))
                    .next()
                    .is_some()
                || indexes.iter().any(|item| item.physical == physical)
                || indexes.last().is_some_and(|item| item.start >= start)
            {
                return Err(Error::Corrupt("writable extent index", id));
            }
            indexes.push(Index { start, physical });
        }
        let index = indexes
            .partition_point(|entry| entry.start <= logical)
            .saturating_sub(1);
        let current = indexes[index];
        let ceiling = indexes
            .get(index + 1)
            .map_or(tree_end, |item| u64::from(item.start));
        let mut leaf = [0; BLOCK_SIZE];
        self.step
            .read(self.dev, current.physical, &mut leaf)
            .map_err(Error::Io)?;
        let (count, capacity) = read_header(&leaf, LEAF, 0, u64::from(current.physical))?;
        let tail = HEADER + capacity * RECORD;
        if crc32c_raw(inode.seed, &leaf[..tail]) != le32(&leaf, tail) {
            return Err(Error::Checksum("extent block", u64::from(current.physical)));
        }
        let entries = decode(
            &leaf,
            count,
            blocks,
            u64::from(current.start),
            ceiling,
            u64::from(current.physical),
        )?;
        if entries
            .first()
            .is_none_or(|entry| entry.start != current.start)
        {
            return Err(Error::Corrupt(
                "extent index key",
                u64::from(current.physical),
            ));
        }
        Ok(ExtentPlan {
            entries,
            indexes,
            index,
            ceiling,
        })
    }

    pub(super) fn initialize_extent(
        &mut self,
        inode: &Inode,
        mut plan: ExtentPlan,
        logical: u32,
        physical: u32,
        len: u32,
    ) -> Result<([u8; 60], u32), Error> {
        let invalid = Error::Corrupt("unwritten extent conversion", u64::from(inode.number));
        let at = plan
            .entries
            .partition_point(|entry| entry.start <= logical)
            .checked_sub(1)
            .ok_or(invalid)?;
        let old = plan.entries.remove(at);
        let prefix = logical - old.start;
        if !old.unwritten || old.physical.checked_add(prefix) != Some(physical) {
            return Err(invalid);
        }
        let suffix = old.len.checked_sub(prefix + len).ok_or(invalid)?;
        if prefix != 0 {
            plan.entries.insert(at, Extent { len: prefix, ..old });
        }
        if suffix != 0 {
            plan.entries.insert(
                at + usize::from(prefix != 0),
                Extent {
                    start: logical + len,
                    physical: physical + len,
                    len: suffix,
                    ..old
                },
            );
        }
        self.add_extent(inode, plan, logical, physical, len)
    }

    pub(super) fn add_extent(
        &mut self,
        inode: &Inode,
        plan: ExtentPlan,
        logical: u32,
        physical: u32,
        len: u32,
    ) -> Result<([u8; 60], u32), Error> {
        self.add_extent_with(inode, plan, logical, physical, len, false)
    }

    pub(super) fn add_unwritten_extent(
        &mut self,
        inode: &Inode,
        plan: ExtentPlan,
        logical: u32,
        physical: u32,
        len: u32,
    ) -> Result<([u8; 60], u32), Error> {
        self.add_extent_with(inode, plan, logical, physical, len, true)
    }

    fn add_extent_with(
        &mut self,
        inode: &Inode,
        mut plan: ExtentPlan,
        logical: u32,
        physical: u32,
        len: u32,
        unwritten: bool,
    ) -> Result<([u8; 60], u32), Error> {
        let max_len = if unwritten {
            MAX_UNWRITTEN_LEN
        } else {
            MAX_EXTENT_LEN
        };
        let mut entry = Extent {
            start: logical,
            physical,
            len,
            unwritten,
        };
        let mut at = plan.entries.partition_point(|old| old.start < logical);
        if len == 0
            || len > max_len
            || entry.end() > plan.ceiling
            || (at > 0 && plan.entries[at - 1].end() > u64::from(logical))
            || plan
                .entries
                .get(at)
                .is_some_and(|next| u64::from(next.start) < entry.end())
        {
            return Err(Error::Corrupt(
                "overlapping new extent",
                u64::from(inode.number),
            ));
        }
        if at > 0 && contiguous(plan.entries[at - 1], entry) {
            at -= 1;
            let old = plan.entries.remove(at);
            entry.start = old.start;
            entry.physical = old.physical;
            entry.len += old.len;
        }
        if let Some(next) = plan.entries.get(at).copied()
            && contiguous(entry, next)
        {
            entry.len += next.len;
            plan.entries.remove(at);
        }
        plan.entries.insert(at, entry);

        let (root, delta) = self.commit_extent_plan(inode, plan)?;
        let new_blocks = u32::try_from(delta)
            .map_err(|_| Error::Corrupt("extent tree growth underflow", u64::from(inode.number)))?;
        Ok((root, new_blocks))
    }

    fn commit_extent_plan(
        &mut self,
        inode: &Inode,
        mut plan: ExtentPlan,
    ) -> Result<([u8; 60], i64), Error> {
        let mut root = [0; 60];
        if plan.indexes.is_empty() && plan.entries.len() <= INLINE {
            encode(&mut root, &plan.entries, INLINE);
            return Ok((root, 0));
        }
        let group = (inode.number - 1) / self.geometry.superblock.inodes_per_group;
        let mut delta: i64 = 0;
        if plan.indexes.is_empty() {
            let physical = self.allocate(Bitmap::Block, group, None, 1)?.start;
            plan.indexes
                .try_reserve_exact(INLINE)
                .map_err(|_| Error::Io(-errno::ENOMEM))?;
            plan.indexes.push(Index {
                start: plan.entries[0].start,
                physical,
            });
            delta += 1;
        }
        if plan.indexes.len() == 1 && plan.entries.len() <= INLINE {
            let leaf = plan.indexes.remove(0);
            self.free_blocks(leaf.physical, 1)?;
            delta -= 1;
            encode(&mut root, &plan.entries, INLINE);
            return Ok((root, delta));
        }
        if plan.entries.is_empty() {
            let empty_leaf = plan.indexes.remove(plan.index);
            self.free_blocks(empty_leaf.physical, 1)?;
            delta -= 1;
            write_header(&mut root, plan.indexes.len(), INLINE, 1);
            for (record, index) in root[HEADER..]
                .as_chunks_mut::<RECORD>()
                .0
                .iter_mut()
                .zip(plan.indexes)
            {
                put32(record, 0, index.start);
                put32(record, 4, index.physical);
            }
            return Ok((root, delta));
        }
        if plan.entries.len() > LEAF {
            if plan.indexes.len() == INLINE {
                return Err(Error::Io(-errno::EFBIG));
            }
            let right = plan.entries.len() / 2;
            let physical = self.allocate(Bitmap::Block, group, None, 1)?.start;
            self.write_leaf(inode, physical, &plan.entries[right..])?;
            plan.indexes.insert(
                plan.index + 1,
                Index {
                    start: plan.entries[right].start,
                    physical,
                },
            );
            plan.entries.truncate(right);
            delta += 1;
        }
        let index = &mut plan.indexes[plan.index];
        index.start = plan.entries[0].start;
        self.write_leaf(inode, index.physical, &plan.entries)?;
        write_header(&mut root, plan.indexes.len(), INLINE, 1);
        for (record, index) in root[HEADER..]
            .as_chunks_mut::<RECORD>()
            .0
            .iter_mut()
            .zip(plan.indexes)
        {
            put32(record, 0, index.start);
            put32(record, 4, index.physical);
        }
        Ok((root, delta))
    }

    fn write_leaf(&mut self, inode: &Inode, home: u32, entries: &[Extent]) -> Result<(), Error> {
        let data = self.step.get_write(self.dev, home).map_err(Error::Io)?;
        encode(data, entries, LEAF);
        let tail = HEADER + LEAF * RECORD;
        let crc = crc32c_raw(inode.seed, &data[..tail]);
        put32(data, tail, crc);
        Ok(())
    }
}

fn contiguous(left: Extent, right: Extent) -> bool {
    let limit = if left.unwritten {
        MAX_UNWRITTEN_LEN
    } else {
        MAX_EXTENT_LEN
    };
    left.unwritten == right.unwritten
        && left.end() == u64::from(right.start)
        && left.physical.checked_add(left.len) == Some(right.physical)
        && left.len + right.len <= limit
}

fn encode(raw: &mut [u8], entries: &[Extent], capacity: usize) {
    write_header(raw, entries.len(), capacity, 0);
    for (record, entry) in raw[HEADER..]
        .as_chunks_mut::<RECORD>()
        .0
        .iter_mut()
        .zip(entries)
    {
        put32(record, 0, entry.start);
        let len = entry.len + if entry.unwritten { MAX_EXTENT_LEN } else { 0 };
        put16(record, 4, u16::try_from(len).unwrap_or(0));
        put32(record, 8, entry.physical);
    }
}

pub(super) fn single_block(physical: u32) -> [u8; 60] {
    let mut raw = [0; 60];
    encode(
        &mut raw,
        &[Extent {
            start: 0,
            physical,
            len: 1,
            unwritten: false,
        }],
        INLINE,
    );
    raw
}

impl<D: BlockDevice> Mutation<'_, D> {
    /// Reclaim a suffix that fits in one block group, plus at most one extent leaf.
    pub(super) fn reclaim_tail(
        &mut self,
        inode: &Inode,
        keep: u64,
    ) -> Result<Option<([u8; 60], u32)>, Error> {
        let mut plan = self.extent_plan(inode, u32::MAX)?;
        let Some(last) = plan.entries.last_mut().filter(|entry| entry.end() > keep) else {
            return Ok(None);
        };
        let first = u64::from(last.start);
        let physical_end = last.physical + last.len;
        let span = self.geometry.superblock.blocks_per_group;
        let group_start = ((physical_end - 1) / span) * span;
        let release = u32::try_from(last.end() - first.max(keep))
            .map_err(|_| Error::Corrupt("extent length", u64::from(inode.number)))?
            .min(physical_end - group_start);
        self.free_blocks(physical_end - release, release)?;

        last.len -= release;
        if last.len == 0 {
            plan.entries.pop();
        }
        let mut released = release;
        if let Some(index) = plan.indexes.last().copied() {
            if plan.entries.is_empty() {
                self.free_blocks(index.physical, 1)?;
                plan.indexes.pop();
                released += 1;
            } else {
                self.write_leaf(inode, index.physical, &plan.entries)?;
            }
        }
        let mut root = [0; 60];
        if plan.indexes.is_empty() {
            encode(&mut root, &plan.entries, INLINE);
        } else {
            write_header(&mut root, plan.indexes.len(), INLINE, 1);
            for (record, index) in root[HEADER..]
                .as_chunks_mut::<RECORD>()
                .0
                .iter_mut()
                .zip(plan.indexes)
            {
                put32(record, 0, index.start);
                put32(record, 4, index.physical);
            }
        }
        Ok(Some((root, released)))
    }

    /// Releases one block-group-bounded run of blocks overlapping `[start_block, end_block)` for
    /// `fallocate(FALLOC_FL_PUNCH_HOLE | FALLOC_FL_KEEP_SIZE)` (#540).
    ///
    /// Returns `Ok(None)` when no extent overlaps `[start_block, end_block)`, or
    /// `Ok(Some((new_root, net_block_delta)))` where `net_block_delta` accounts for freed data
    /// blocks as well as any allocated or freed extent-tree leaf block.
    pub(super) fn punch_step(
        &mut self,
        inode: &Inode,
        start_block: u32,
        end_block: u64,
    ) -> Result<Option<([u8; 60], i64)>, Error> {
        let mut cursor = u64::from(start_block);
        while cursor < end_block {
            let logical = u32::try_from(cursor).map_err(|_| Error::Io(-errno::EFBIG))?;
            let mut plan = self.extent_plan(inode, logical)?;
            let found = plan
                .entries
                .iter()
                .position(|entry| u64::from(entry.start) < end_block && entry.end() > cursor);
            let Some(at) = found else {
                if plan.ceiling >= end_block {
                    return Ok(None);
                }
                cursor = plan.ceiling;
                continue;
            };
            let entry = plan.entries.remove(at);
            let cut_start = entry.start.max(start_block);
            let cut_end = entry.end().min(end_block);
            let phys_start = entry.physical + (cut_start - entry.start);
            let span = self.geometry.superblock.blocks_per_group;
            let group_end = (u64::from(phys_start) / u64::from(span) + 1) * u64::from(span);
            let release = u32::try_from(
                (cut_end - u64::from(cut_start)).min(group_end - u64::from(phys_start)),
            )
            .map_err(|_| Error::Corrupt("extent length", u64::from(inode.number)))?;

            let prefix_len = cut_start - entry.start;
            let suffix_start = u64::from(cut_start) + u64::from(release);
            let suffix_len = u32::try_from(entry.end() - suffix_start).unwrap_or(0);
            if prefix_len != 0 {
                plan.entries.insert(
                    at,
                    Extent {
                        len: prefix_len,
                        ..entry
                    },
                );
            }
            if suffix_len != 0 {
                let suffix_start = u32::try_from(suffix_start)
                    .map_err(|_| Error::Corrupt("extent start", u64::from(inode.number)))?;
                plan.entries.insert(
                    at + usize::from(prefix_len != 0),
                    Extent {
                        start: suffix_start,
                        physical: phys_start + release,
                        len: suffix_len,
                        ..entry
                    },
                );
            }
            // Commit the updated extent tree before freeing data blocks so any leaf allocation
            // needed for a middle split cannot reuse a block freed in the same transaction.
            let (root, tree_delta) = self.commit_extent_plan(inode, plan)?;
            self.free_blocks(phys_start, release)?;
            return Ok(Some((root, tree_delta - i64::from(release))));
        }
        Ok(None)
    }

    /// Counts hole blocks in `[first_block, end_block)`, stopping early once `limit` is exceeded.
    pub(super) fn count_holes_up_to(
        &mut self,
        inode: &Inode,
        first_block: u32,
        end_block: u64,
        limit: u64,
    ) -> Result<u64, Error> {
        let mut holes = 0_u64;
        let mut cursor = u64::from(first_block);
        while cursor < end_block && holes <= limit {
            let logical = u32::try_from(cursor).map_err(|_| Error::Io(-errno::EFBIG))?;
            let plan = self.extent_plan(inode, logical)?;
            match plan.mapping(logical) {
                Mapping::Data { count, .. } | Mapping::Unwritten { count, .. } => {
                    cursor += u64::from(count);
                }
                Mapping::Hole { count, .. } => {
                    let take = u64::from(count).min(end_block - cursor);
                    holes = holes.saturating_add(take);
                    cursor += take;
                }
            }
        }
        Ok(holes)
    }
}
