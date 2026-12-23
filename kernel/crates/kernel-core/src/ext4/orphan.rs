//! Legacy on-disk orphan chain. Each reclamation step fits a bounded transaction.

use hatos_fsprobe::{crc32c_raw, seal_superblock};

use super::{
    Error, Ext4Fs, SUPER_OFFSET,
    allocation::static_blocks,
    inode::{EXTENTS, Inode},
    le16, le32,
    mutation::{Mutation, WriteTime, adjust_sectors, set_size, set_time},
    put32,
    recovery::LAST_ORPHAN,
};
use crate::{
    abi::{errno, file_mode},
    block::{BlockDevice, read_bytes},
    jbd2::BLOCK_SIZE,
};

const BLOCK_BYTES: u64 = BLOCK_SIZE as u64;
const ORPHAN_CREDITS: usize = 8;
const ORPHAN_NEXT: usize = 20;
const XATTR_CHECKSUM: usize = 16;
const RECOVERY_TIME: WriteTime = WriteTime {
    monotonic_ns: 0,
    unix_seconds: 0,
};

#[derive(Clone, Copy)]
pub(super) struct OrphanLink {
    previous: u32,
    next: u32,
}

impl<D: BlockDevice> Ext4Fs<D> {
    /// Retain an inode for an open file description.
    ///
    /// # Errors
    /// Returns an error for an invalid inode or exhausted descriptor storage.
    pub fn hold(&mut self, number: u32) -> Result<(), Error> {
        self.inode(number)?;
        if let Some((_, references)) = self.held.iter_mut().find(|(inode, _)| *inode == number) {
            *references = references.checked_add(1).ok_or(Error::Io(-errno::EMFILE))?;
        } else {
            self.held
                .try_reserve(1)
                .map_err(|_| Error::Io(-errno::ENOMEM))?;
            self.held.push((number, 1));
        }
        Ok(())
    }

    /// Release an open file description. The last release reclaims an unlinked inode.
    ///
    /// # Errors
    /// Returns an error for an inode without a hold or a failed reclamation.
    pub fn release(&mut self, number: u32, time: WriteTime) -> Result<(), Error> {
        let index = self
            .held
            .iter()
            .position(|&(inode, _)| inode == number)
            .ok_or(Error::Io(-errno::EBADF))?;
        if self.held[index].1 > 1 {
            self.held[index].1 -= 1;
            return Ok(());
        }
        self.held.swap_remove(index);
        if self.read_inode(number, true)?.links == 0 {
            self.reclaim_orphan(number, time)?;
        }
        Ok(())
    }

    pub(super) fn is_held(&self, number: u32) -> bool {
        self.held.iter().any(|&(inode, _)| inode == number)
    }

    pub(super) fn orphan_head(&mut self) -> Result<u32, Error> {
        let mut bytes = [0; 4];
        self.read_metadata(SUPER_OFFSET + LAST_ORPHAN as u64, &mut bytes)?;
        Ok(u32::from_le_bytes(bytes))
    }

    fn orphan_next(&mut self, number: u32) -> Result<u32, Error> {
        if number == 0 {
            return Ok(0);
        }
        if number < self.geometry.first_ino || number > self.geometry.inode_count {
            return Err(Error::Corrupt("orphan inode number", u64::from(number)));
        }
        Ok(self.read_inode(number, true)?.delete_next)
    }

    pub(super) fn orphan_link(&mut self, number: u32) -> Result<Option<OrphanLink>, Error> {
        let mut current = self.orphan_head()?;
        let mut fast = current;
        let mut previous = 0;
        let mut found = None;
        while current != 0 {
            let next = self.orphan_next(current)?;
            if current == number {
                found = Some(OrphanLink { previous, next });
            }
            previous = current;
            current = next;
            fast = self.orphan_next(fast)?;
            fast = self.orphan_next(fast)?;
            if fast != 0 && fast == current {
                return Err(Error::Corrupt("orphan chain cycle", u64::from(fast)));
            }
        }
        Ok(found)
    }

    /// Resize a regular file. Shrink publishes the new size and an orphan link
    /// before releasing any allocation. A fresh mount can resume that work.
    ///
    /// # Errors
    /// Returns an error for an invalid inode, size, or filesystem transaction.
    pub fn truncate(&mut self, number: u32, size: u64, time: WriteTime) -> Result<(), Error> {
        self.require_writer()?;
        if size > (u64::from(u32::MAX) + 1) * BLOCK_BYTES {
            return Err(Error::Io(-errno::EFBIG));
        }
        let inode = self.inode(number)?;
        if inode.kind() != file_mode::S_IFREG {
            return Err(Error::Io(if inode.kind() == file_mode::S_IFDIR {
                -errno::EISDIR
            } else {
                -errno::EINVAL
            }));
        }
        validate_reclaim(&inode)?;
        let old = inode.size;
        if old <= size {
            if old < size {
                self.zero_tail(&inode, old, time)?;
            }
            let mut change = self.begin_step(1, time)?;
            change.resize_inode(number, size, time)?;
            return change.finish();
        }
        let listed = self.orphan_link(number)?.is_some();
        let head = if listed { 0 } else { self.orphan_head()? };
        let mut change = self.begin_step(ORPHAN_CREDITS, time)?;
        change.resize_inode(number, size, time)?;
        if !listed {
            change.add_orphan(number, head)?;
        }
        change.finish()?;
        // Commit the smaller size before modifying any bytes in the old tail.
        self.sync(time.unix_seconds)?;
        let result = self.trim_orphan(number, size, time).and_then(|()| {
            if inode.links == 0 {
                Ok(())
            } else {
                self.finish_orphan(number, false, time)
            }
        });
        self.record_reclaim_failure(result)
    }

    pub(super) fn zero_tail(
        &mut self,
        inode: &Inode,
        size: u64,
        time: WriteTime,
    ) -> Result<(), Error> {
        let within = usize::try_from(size % BLOCK_BYTES).map_err(|_| Error::Io(-errno::EIO))?;
        if within == 0 {
            return Ok(());
        }
        let Some(home) = self.map_block(inode, size / BLOCK_BYTES)? else {
            return Ok(());
        };
        let mut data = [0; BLOCK_SIZE];
        if read_bytes(&mut self.device, home * BLOCK_BYTES, &mut data).map_err(Error::Io)?
            != BLOCK_SIZE
        {
            return Err(Error::Io(-errno::EIO));
        }
        data[within..].fill(0);
        let home = u32::try_from(home).map_err(|_| Error::Corrupt("orphan tail block", home))?;
        let mut change = self.begin_step(0, time)?;
        change.ordered(home, &data)?;
        change.finish()
    }

    fn trim_orphan(&mut self, number: u32, size: u64, time: WriteTime) -> Result<(), Error> {
        let inode = self.read_inode(number, true)?;
        self.zero_tail(&inode, size, time)?;
        if inode.flags & EXTENTS == 0 {
            return Ok(());
        }
        let keep = size.div_ceil(BLOCK_BYTES);
        loop {
            let inode = self.read_inode(number, true)?;
            let mut change = self.begin_step(ORPHAN_CREDITS, time)?;
            let Some((mapping, released)) = change.reclaim_tail(&inode, keep)? else {
                return Ok(());
            };
            change.edit_inode(number, |raw| {
                raw[40..100].copy_from_slice(&mapping);
                adjust_sectors(raw, -i64::from(released))
            })?;
            change.finish()?;
            // Freed space must be durable before another step may reuse it.
            self.sync(time.unix_seconds)?;
        }
    }

    pub(super) fn reclaim_orphan(&mut self, number: u32, time: WriteTime) -> Result<(), Error> {
        let inode = self.read_inode(number, true)?;
        validate_reclaim(&inode)?;
        let dead = inode.links == 0;
        if !dead && inode.kind() != file_mode::S_IFREG {
            return Err(Error::Corrupt("linked orphan type", u64::from(number)));
        }
        let result = self
            .trim_orphan(number, if dead { 0 } else { inode.size }, time)
            .and_then(|()| self.finish_orphan(number, dead, time));
        self.record_reclaim_failure(result)
    }

    fn record_reclaim_failure(&mut self, result: Result<(), Error>) -> Result<(), Error> {
        if let Err(error) = result {
            self.write_error.get_or_insert(error.errno());
        }
        result
    }

    fn finish_orphan(&mut self, number: u32, dead: bool, time: WriteTime) -> Result<(), Error> {
        let inode = self.read_inode(number, true)?;
        let link = self
            .orphan_link(number)?
            .ok_or(Error::Corrupt("missing orphan link", u64::from(number)))?;
        let seconds = time.unix_seconds.max(inode.changed_seconds());
        // e2fsck treats low, nonzero values that could be inode numbers as
        // stale orphan links. During early recovery the wall clock may be absent.
        let deleted_at = u32::try_from(seconds)
            .ok()
            .filter(|stamp| *stamp > self.geometry.inode_count)
            .unwrap_or(u32::MAX);
        let mut change = self.begin_step(ORPHAN_CREDITS, time)?;
        if link.previous == 0 {
            change.set_orphan_head(link.next)?;
        } else {
            change.edit_inode(link.previous, |raw| {
                put32(raw, ORPHAN_NEXT, link.next);
                Ok(())
            })?;
        }
        if dead {
            change.drop_xattr(inode.file_acl)?;
            change.free_inode(number, inode.kind() == file_mode::S_IFDIR)?;
        }
        change.edit_inode(number, |raw| {
            if dead {
                raw.fill(0);
                put32(raw, ORPHAN_NEXT, deleted_at);
                // Preserve `i_generation` across deletion so reusing this inode slot advances
                // to a fresh generation (#465).
                put32(raw, 100, inode.generation);
            } else {
                put32(raw, ORPHAN_NEXT, 0);
            }
            Ok(())
        })?;
        change.finish()?;
        self.sync(time.unix_seconds)
    }

    pub(super) fn recover_orphans(&mut self) -> Result<(), Error> {
        self.orphan_link(0)?;
        while let number @ 1.. = self.orphan_head()? {
            self.reclaim_orphan(number, RECOVERY_TIME)?;
        }
        Ok(())
    }
}

pub(super) fn validate_reclaim(inode: &Inode) -> Result<(), Error> {
    let xattr_sectors = if inode.file_acl == 0 { 0 } else { 8 };
    if inode.sectors < xattr_sectors {
        return Err(Error::Corrupt(
            "orphan inode sectors",
            u64::from(inode.number),
        ));
    }
    if inode.flags & EXTENTS == 0 {
        if inode.sectors != xattr_sectors {
            return Err(Error::Unsupported("reclaiming indirect block maps"));
        }
    } else if le16(&inode.block_map, 6) > 1 || inode.flags & 0x0004_0000 != 0 {
        return Err(Error::Unsupported("reclaiming deep or huge extents"));
    }
    Ok(())
}

impl<D: BlockDevice> Mutation<'_, D> {
    pub(super) fn add_orphan(&mut self, number: u32, head: u32) -> Result<(), Error> {
        self.edit_inode(number, |raw| {
            put32(raw, ORPHAN_NEXT, head);
            Ok(())
        })?;
        self.set_orphan_head(number)
    }

    fn set_orphan_head(&mut self, number: u32) -> Result<(), Error> {
        let block = self.step.get_write(self.dev, 0).map_err(Error::Io)?;
        let superblock = <&mut [u8; 1024]>::try_from(&mut block[1024..2048])
            .map_err(|_| Error::Io(-errno::EIO))?;
        put32(superblock, LAST_ORPHAN, number);
        seal_superblock(superblock);
        Ok(())
    }

    pub(super) fn resize_inode(
        &mut self,
        number: u32,
        size: u64,
        time: WriteTime,
    ) -> Result<(), Error> {
        self.edit_inode(number, |raw| {
            set_size(raw, size);
            set_time(raw, 12, 132, time.unix_seconds);
            set_time(raw, 16, 136, time.unix_seconds);
            Ok(())
        })
    }

    fn drop_xattr(&mut self, block: u64) -> Result<(), Error> {
        if block == 0 {
            return Ok(());
        }
        let home = u32::try_from(block).map_err(|_| Error::Corrupt("xattr block", block))?;
        if static_blocks(self.reserved, home..home.saturating_add(1))
            .next()
            .is_some()
        {
            return Err(Error::Corrupt("xattr overlaps static metadata", block));
        }
        let mut raw = [0; BLOCK_SIZE];
        self.step
            .read(self.dev, home, &mut raw)
            .map_err(Error::Io)?;
        let refs = le32(&raw, 4);
        if le32(&raw, 0) != 0xea02_0000 || le32(&raw, 8) != 1 || !(1..=1024).contains(&refs) {
            return Err(Error::Corrupt("external xattr header", block));
        }
        let stored = le32(&raw, XATTR_CHECKSUM);
        put32(&mut raw, XATTR_CHECKSUM, 0);
        let seed = crc32c_raw(self.seed, &block.to_le_bytes());
        if crc32c_raw(seed, &raw) != stored {
            return Err(Error::Checksum("external xattr block", block));
        }
        if refs == 1 {
            return self.free_blocks(home, 1);
        }
        put32(&mut raw, 4, refs - 1);
        let checksum = crc32c_raw(seed, &raw);
        put32(&mut raw, XATTR_CHECKSUM, checksum);
        *self.step.get_write(self.dev, home).map_err(Error::Io)? = raw;
        Ok(())
    }
}
