//! Filesystem mutations composed of journal savepoints and ordered file data.

use core::ops::Range;

use super::{
    Error, Ext4Fs, Geometry, Group,
    alloc::vec::Vec,
    allocation::{Bitmap, static_blocks},
    csum, dir,
    edit_extent::{self, MAX_EXTENT_LEN, MAX_UNWRITTEN_LEN, Mapping},
    inode::{EXTENTS, GOOD_OLD_SIZE},
    le16, le32, put16, put32,
};
use crate::{
    abi::{Timespec, errno, file_mode},
    block::{BlockDevice, read_bytes},
    jbd2::{BLOCK_SIZE, Step},
};

const BLOCK_BYTES: u64 = BLOCK_SIZE as u64;
const BLOCK_SECTORS: u32 = 8;
const INODE_SIZE: usize = 256;
const CONTENT_CREDITS: usize = 12;
const CREATE_CREDITS: usize = 16;

/// Time inputs from the caller's monotonic and realtime clocks.
#[derive(Clone, Copy)]
pub struct WriteTime {
    pub monotonic_ns: u64,
    pub unix_seconds: u64,
}

pub(super) struct Mutation<'a, D> {
    pub dev: &'a mut D,
    pub step: Step<'a>,
    write_error: &'a mut Option<i64>,
    pub geometry: &'a mut Geometry,
    pub groups: &'a [Group],
    pub seed: u32,
    pub reserved: &'a [Range<u32>],
    pub block_delta: i64,
    pub inode_delta: i64,
}

#[derive(Clone, Copy)]
enum NewEntry<'a> {
    File,
    Directory,
    Symlink(&'a str),
    Fifo,
}

impl<D: BlockDevice> Ext4Fs<D> {
    /// Commit pending changes and flush ordered writes.
    ///
    /// # Errors
    /// Returns the journal or device error and disables further mutations on failure.
    pub fn sync(&mut self, unix_seconds: u64) -> Result<(), Error> {
        if let Some(error) = self.write_error {
            return Err(Error::Io(error));
        }
        if let Some(writer) = &mut self.writer
            && let Err(error) = writer.commit(&mut self.device, unix_seconds)
        {
            self.write_error = Some(error);
            return Err(Error::Io(error));
        }
        Ok(())
    }

    /// Leave the latest committed transaction in the log for a recovery test.
    pub fn defer_checkpoint_for_test(&mut self) {
        if let Some(writer) = &mut self.writer {
            writer.set_defer_checkpoint(true);
        }
    }

    /// Make all committed metadata durable at its home blocks.
    ///
    /// # Errors
    /// Returns the first commit or checkpoint error.
    pub fn sync_checkpoint(&mut self, unix_seconds: u64) -> Result<(), Error> {
        self.sync(unix_seconds)?;
        if let Some(writer) = &mut self.writer
            && let Err(error) = writer.checkpoint(&mut self.device)
        {
            self.write_error = Some(error);
            return Err(Error::Io(error));
        }
        Ok(())
    }

    /// Finish a writable mount and return the clean backing device.
    ///
    /// # Errors
    /// Returns an error if committing or clearing the recovery anchor fails.
    pub fn unmount(mut self, unix_seconds: u64) -> Result<D, Error> {
        self.finish_mount(unix_seconds)?;
        Ok(self.device)
    }

    /// Retire and flush a writable mount before releasing the device.
    ///
    /// # Errors
    /// Returns an error when the mount is busy or pending writes cannot be flushed.
    pub fn finish_mount(&mut self, unix_seconds: u64) -> Result<(), Error> {
        if self.writer.is_some() {
            if !self.held.is_empty() {
                return Err(Error::Io(-errno::EBUSY));
            }
            self.recover_orphans()?;
            self.sync_checkpoint(unix_seconds)?;
            self.set_recovery_anchor(false)?;
            self.writer = None;
        }
        Ok(())
    }

    /// Check the journal's age and commit when it is due.
    ///
    /// # Errors
    /// Returns the first commit failure.
    pub fn sync_if_due(&mut self, time: WriteTime) -> Result<(), Error> {
        if self.write_error.is_none()
            && self
                .writer
                .as_ref()
                .is_some_and(|j| j.needs_commit(time.monotonic_ns, 0))
        {
            self.sync(time.unix_seconds)?;
        }
        Ok(())
    }

    pub(super) fn require_writer(&self) -> Result<(), Error> {
        if self.writer.is_some() && self.write_error.is_none() {
            Ok(())
        } else {
            Err(Error::ReadOnly)
        }
    }

    pub(super) fn begin_step(
        &mut self,
        credits: usize,
        time: WriteTime,
    ) -> Result<Mutation<'_, D>, Error> {
        self.require_writer()?;
        if self
            .writer
            .as_ref()
            .is_some_and(|writer| writer.needs_commit(time.monotonic_ns, credits))
        {
            self.sync(time.unix_seconds)?;
        }
        let writer = self.writer.as_mut().ok_or(Error::ReadOnly)?;
        let step = writer
            .begin_step(credits, time.monotonic_ns)
            .map_err(Error::Io)?;
        Ok(Mutation {
            dev: &mut self.device,
            step,
            write_error: &mut self.write_error,
            geometry: &mut self.geometry,
            groups: &self.groups,
            seed: self.seed,
            reserved: &self.reserved,
            block_delta: 0,
            inode_delta: 0,
        })
    }

    /// Create an empty regular file and return its inode number.
    ///
    /// # Errors
    /// Returns an error for an invalid or occupied name, or if allocation fails.
    pub fn create(
        &mut self,
        parent: u32,
        name: &str,
        mode: u32,
        owner: (u32, u32),
        time: WriteTime,
    ) -> Result<u32, Error> {
        self.create_entry(parent, name, mode, owner, NewEntry::File, time)
    }

    /// Create a directory and return its inode number.
    ///
    /// # Errors
    /// Returns an error for an invalid or occupied name, or if allocation fails.
    pub fn mkdir(
        &mut self,
        parent: u32,
        name: &str,
        mode: u32,
        owner: (u32, u32),
        time: WriteTime,
    ) -> Result<u32, Error> {
        self.create_entry(parent, name, mode, owner, NewEntry::Directory, time)
    }

    /// Create a symbolic link and return its inode number.
    ///
    /// # Errors
    /// Returns an error for an invalid name or target, or if allocation fails.
    pub fn symlink(
        &mut self,
        parent: u32,
        name: &str,
        target: &str,
        owner: (u32, u32),
        time: WriteTime,
    ) -> Result<u32, Error> {
        if target.len() >= BLOCK_SIZE {
            return Err(Error::Io(-errno::ENAMETOOLONG));
        }
        if target.is_empty() || target.contains('\0') {
            return Err(Error::Io(-errno::EINVAL));
        }
        self.create_entry(parent, name, 0o777, owner, NewEntry::Symlink(target), time)
    }

    /// Create a named pipe (FIFO) and return its inode number.
    ///
    /// # Errors
    /// Returns an error for an invalid or occupied name, or if allocation fails.
    pub fn mkfifo(
        &mut self,
        parent: u32,
        name: &str,
        mode: u32,
        owner: (u32, u32),
        time: WriteTime,
    ) -> Result<u32, Error> {
        self.create_entry(parent, name, mode, owner, NewEntry::Fifo, time)
    }

    /// Create a hard link `name` in `parent` referencing existing inode `target`.
    ///
    /// # Errors
    /// Returns `-EPERM` if `target` is a directory, or an error on invalid/occupied name.
    pub fn link(
        &mut self,
        target: u32,
        parent: u32,
        name: &str,
        time: WriteTime,
    ) -> Result<(), Error> {
        self.require_writer()?;
        super::namespace_edit::check_name(name)?;
        let target_inode = self.inode(target)?;
        if target_inode.kind() == file_mode::S_IFDIR {
            return Err(Error::Io(-errno::EPERM));
        }
        let entry_type = match target_inode.kind() {
            file_mode::S_IFLNK => 7,
            file_mode::S_IFIFO => 5,
            _ => 1,
        };
        let parent_inode = self.inode(parent)?;
        let slot = self.insert_slot(&parent_inode, name)?;
        let mut change = self.begin_step(CREATE_CREDITS, time)?;
        let links_u16 = u16::try_from(target_inode.links.saturating_add(1))
            .map_err(|_| Error::Io(-errno::EMLINK))?;
        change.edit_inode(target, |raw| {
            put16(raw, 26, links_u16);
            set_time(raw, 12, 132, time.unix_seconds);
            Ok(())
        })?;
        change.add_directory_entry(&parent_inode, slot, target, entry_type, name)?;
        change.touch_directory(parent_inode.number, 0, time)?;
        change.finish()
    }

    fn create_entry(
        &mut self,
        parent: u32,
        name: &str,
        mode: u32,
        owner: (u32, u32),
        kind: NewEntry<'_>,
        time: WriteTime,
    ) -> Result<u32, Error> {
        self.require_writer()?;
        super::namespace_edit::check_name(name)?;
        let parent = self.inode(parent)?;
        let slot = self.insert_slot(&parent, name)?;
        let mut change = self.begin_step(CREATE_CREDITS, time)?;
        let directory = matches!(kind, NewEntry::Directory);
        let group = (parent.number - 1) / change.geometry.superblock.inodes_per_group;
        let number = change
            .allocate(Bitmap::Inode { directory }, group, None, 1)?
            .start;
        let entry_type = change.new_inode(number, parent.number, mode, owner, kind, time)?;
        change.add_directory_entry(&parent, slot, number, entry_type, name)?;
        change.touch_directory(parent.number, i16::from(directory), time)?;
        change.finish()?;
        Ok(number)
    }

    /// Write file contents in extent-sized ordered steps, returning a short
    /// count if a later step fails.
    ///
    /// # Errors
    /// Returns an error if no bytes can be written.
    pub fn write(
        &mut self,
        number: u32,
        offset: u64,
        bytes: &[u8],
        time: WriteTime,
    ) -> Result<usize, Error> {
        self.require_writer()?;
        if offset
            .checked_add(bytes.len() as u64)
            .is_none_or(|end| end > (u64::from(u32::MAX) + 1) * BLOCK_BYTES)
        {
            return Err(Error::Io(-errno::EFBIG));
        }
        let mut done = 0;
        while done < bytes.len() {
            match self.write_step(number, offset + done as u64, &bytes[done..], time) {
                Ok(count) => done += count,
                Err(error) => {
                    if error == Error::Io(-errno::EIO) {
                        self.write_error = Some(-errno::EIO);
                    }
                    return if done == 0 { Err(error) } else { Ok(done) };
                }
            }
        }
        Ok(done)
    }

    fn write_step(
        &mut self,
        number: u32,
        offset: u64,
        bytes: &[u8],
        time: WriteTime,
    ) -> Result<usize, Error> {
        let inode = self.inode(number)?;
        if inode.kind() != file_mode::S_IFREG {
            return Err(Error::Io(if inode.kind() == file_mode::S_IFDIR {
                -errno::EISDIR
            } else {
                -errno::EINVAL
            }));
        }
        let logical = u32::try_from(offset / BLOCK_BYTES).map_err(|_| Error::Io(-errno::EFBIG))?;
        let within = (offset % BLOCK_BYTES) as usize;
        let mut change = self.begin_step(CONTENT_CREDITS, time)?;
        let plan = change.extent_plan(&inode, logical)?;
        let requested = u32::try_from(bytes.len().saturating_add(within).div_ceil(BLOCK_SIZE))
            .unwrap_or(u32::MAX);
        let (physical, blocks, new_mapping) = match plan.mapping(logical) {
            Mapping::Data { physical, count } => (physical, count.min(1), None),
            Mapping::Unwritten { physical, count } => {
                let blocks = requested.min(count);
                let (mapping, tree_blocks) =
                    change.initialize_extent(&inode, plan, logical, physical, blocks)?;
                (physical, blocks, Some((mapping, tree_blocks)))
            }
            Mapping::Hole { count, after } => {
                let group = (inode.number - 1) / change.geometry.superblock.inodes_per_group;
                let allocation = change.allocate(
                    Bitmap::Block,
                    group,
                    after,
                    count.min(requested).min(MAX_EXTENT_LEN),
                )?;
                let (mapping, tree_blocks) =
                    change.add_extent(&inode, plan, logical, allocation.start, allocation.count)?;
                (
                    allocation.start,
                    allocation.count,
                    Some((mapping, tree_blocks + allocation.count)),
                )
            }
        };
        let count = bytes.len().min(blocks as usize * BLOCK_SIZE - within);
        // Validate and reserve metadata before writing any ordered file data.
        change.edit_inode(number, |raw| {
            if let Some((mapping, added)) = new_mapping {
                raw[40..100].copy_from_slice(&mapping);
                add_sectors(raw, added)?;
            }
            set_size(raw, inode.size.max(offset + count as u64));
            set_time(raw, 12, 132, time.unix_seconds);
            set_time(raw, 16, 136, time.unix_seconds);
            Ok(())
        })?;
        let mut done = 0;
        let mut data = [0; BLOCK_SIZE];
        for delta in 0..blocks {
            let home = physical + delta;
            let skip = if delta == 0 { within } else { 0 };
            let n = (count - done).min(BLOCK_SIZE - skip);
            if new_mapping.is_none() && (skip != 0 || n != BLOCK_SIZE) {
                if read_bytes(change.dev, u64::from(home) * BLOCK_BYTES, &mut data)
                    .map_err(Error::Io)?
                    != BLOCK_SIZE
                {
                    return Err(Error::Io(-errno::EIO));
                }
                let block_start = offset - within as u64;
                if let Ok(eof) = usize::try_from(inode.size.saturating_sub(block_start))
                    && eof < skip
                {
                    data[eof..skip].fill(0);
                }
            } else {
                data.fill(0);
            }
            data[skip..skip + n].copy_from_slice(&bytes[done..done + n]);
            change.ordered(home, &data)?;
            done += n;
        }
        change.finish()?;
        Ok(count)
    }

    /// Reserve unwritten blocks or punch a hole in a regular file (`fallocate(2)`, #540).
    ///
    /// - When `punch_hole` is false: allocates unwritten extents for holes in
    ///   `[offset, offset + len)`. If `!keep_size` and `offset + len > inode.size`,
    ///   extends `i_size` to `offset + len`. If the filesystem lacks free blocks,
    ///   returns `-ENOSPC` without changing file size or allocated blocks.
    /// - When `punch_hole` is true: zeroes partial edge blocks and frees full blocks
    ///   within `[offset, offset + len)` without changing `i_size`.
    ///
    /// # Errors
    /// Returns `-ENOSPC`, `-EFBIG`, `-EISDIR`, `-EINVAL`, or an ext4/I/O error.
    pub fn fallocate(
        &mut self,
        number: u32,
        offset: u64,
        len: u64,
        keep_size: bool,
        punch_hole: bool,
        time: WriteTime,
    ) -> Result<(), Error> {
        self.require_writer()?;
        if len == 0 {
            return Ok(());
        }
        let end = offset
            .checked_add(len)
            .filter(|&end| end <= (u64::from(u32::MAX) + 1) * BLOCK_BYTES)
            .ok_or(Error::Io(-errno::EFBIG))?;
        let inode = self.inode(number)?;
        if inode.kind() != file_mode::S_IFREG {
            return Err(Error::Io(if inode.kind() == file_mode::S_IFDIR {
                -errno::EISDIR
            } else {
                -errno::EINVAL
            }));
        }
        if punch_hole {
            self.punch_hole_range(number, offset, end, time)
        } else {
            self.preallocate_range(number, offset, end, keep_size, time)
        }
    }

    fn preallocate_range(
        &mut self,
        number: u32,
        offset: u64,
        end: u64,
        keep_size: bool,
        time: WriteTime,
    ) -> Result<(), Error> {
        let inode = self.inode(number)?;
        let old_size = inode.size;
        let first_block =
            u32::try_from(offset / BLOCK_BYTES).map_err(|_| Error::Io(-errno::EFBIG))?;
        let end_block = end.div_ceil(BLOCK_BYTES);

        // Fast upfront check: fail with -ENOSPC before touching disk if holes exceed free space.
        let free = self.geometry.free_blocks;
        let needed = {
            let mut change = self.begin_step(1, time)?;
            change.count_holes_up_to(&inode, first_block, end_block, free)?
        };
        if needed > free {
            return Err(Error::Io(-errno::ENOSPC));
        }

        let mut added: Vec<(u32, u64)> = Vec::new();
        let mut cursor = u64::from(first_block);
        while cursor < end_block {
            let logical = u32::try_from(cursor).map_err(|_| Error::Io(-errno::EFBIG))?;
            let current = self.inode(number)?;
            let step = (|| -> Result<Option<(u32, u64)>, Error> {
                let mut change = self.begin_step(CONTENT_CREDITS, time)?;
                let plan = change.extent_plan(&current, logical)?;
                match plan.mapping(logical) {
                    Mapping::Data { count, .. } | Mapping::Unwritten { count, .. } => {
                        Ok(Some((count, 0)))
                    }
                    Mapping::Hole { count, after } => {
                        let want = u32::try_from(
                            u64::from(count)
                                .min(end_block - cursor)
                                .min(u64::from(MAX_UNWRITTEN_LEN)),
                        )
                        .unwrap_or(MAX_UNWRITTEN_LEN);
                        let group =
                            (current.number - 1) / change.geometry.superblock.inodes_per_group;
                        let allocation = change.allocate(Bitmap::Block, group, after, want)?;
                        let (mapping, tree_blocks) = change.add_unwritten_extent(
                            &current,
                            plan,
                            logical,
                            allocation.start,
                            allocation.count,
                        )?;
                        change.edit_inode(number, |raw| {
                            raw[40..100].copy_from_slice(&mapping);
                            add_sectors(raw, tree_blocks + allocation.count)?;
                            set_time(raw, 12, 132, time.unix_seconds);
                            set_time(raw, 16, 136, time.unix_seconds);
                            Ok(())
                        })?;
                        change.finish()?;
                        Ok(Some((allocation.count, u64::from(allocation.count))))
                    }
                }
            })();
            match step {
                Ok(Some((advance, allocated))) => {
                    if allocated != 0 {
                        let _ = added.try_reserve(1);
                        added.push((logical, cursor + allocated));
                    }
                    cursor += u64::from(advance);
                }
                Ok(None) => break,
                Err(error) => {
                    if error == Error::Io(-errno::ENOSPC) {
                        // Roll back any unwritten extents allocated before running out of
                        // space (e.g. an extent-tree leaf split needing one extra block).
                        for (start, stop) in added.into_iter().rev() {
                            let _ = self.punch_full_blocks(number, start, stop, time);
                        }
                    }
                    return Err(error);
                }
            }
        }

        if !keep_size && end > old_size {
            let current = self.inode(number)?;
            self.zero_tail(&current, old_size, time)?;
            let mut change = self.begin_step(1, time)?;
            change.resize_inode(number, end, time)?;
            change.finish()?;
        }
        Ok(())
    }

    fn punch_hole_range(
        &mut self,
        number: u32,
        offset: u64,
        end: u64,
        time: WriteTime,
    ) -> Result<(), Error> {
        let first_block = offset / BLOCK_BYTES;
        let first_off = (offset % BLOCK_BYTES) as usize;
        let last_block = (end - 1) / BLOCK_BYTES;
        let last_end = ((end - 1) % BLOCK_BYTES) as usize + 1;

        if first_block == last_block {
            if first_off == 0 && last_end == BLOCK_SIZE {
                let start = u32::try_from(first_block).map_err(|_| Error::Io(-errno::EFBIG))?;
                return self.punch_full_blocks(number, start, first_block + 1, time);
            }
            return self.zero_block_slice(number, first_block, first_off, last_end, time);
        }

        let full_start = if first_off == 0 {
            first_block
        } else {
            self.zero_block_slice(number, first_block, first_off, BLOCK_SIZE, time)?;
            first_block + 1
        };
        let full_end = if last_end == BLOCK_SIZE {
            last_block + 1
        } else {
            self.zero_block_slice(number, last_block, 0, last_end, time)?;
            last_block
        };
        if full_start < full_end {
            let start = u32::try_from(full_start).map_err(|_| Error::Io(-errno::EFBIG))?;
            self.punch_full_blocks(number, start, full_end, time)?;
        }
        Ok(())
    }

    fn punch_full_blocks(
        &mut self,
        number: u32,
        start_block: u32,
        end_block: u64,
        time: WriteTime,
    ) -> Result<(), Error> {
        loop {
            let current = self.inode(number)?;
            let mut change = self.begin_step(CONTENT_CREDITS, time)?;
            let Some((root, block_delta)) = change.punch_step(&current, start_block, end_block)?
            else {
                return Ok(());
            };
            change.edit_inode(number, |raw| {
                raw[40..100].copy_from_slice(&root);
                adjust_sectors(raw, block_delta)?;
                set_time(raw, 12, 132, time.unix_seconds);
                set_time(raw, 16, 136, time.unix_seconds);
                Ok(())
            })?;
            change.finish()?;
            // Freed blocks must be durable before any later step may reuse them.
            self.sync(time.unix_seconds)?;
        }
    }

    fn zero_block_slice(
        &mut self,
        number: u32,
        logical: u64,
        from: usize,
        to: usize,
        time: WriteTime,
    ) -> Result<(), Error> {
        let inode = self.inode(number)?;
        let Some(home) = self.map_block(&inode, logical)? else {
            return Ok(());
        };
        let mut data = [0; BLOCK_SIZE];
        if read_bytes(&mut self.device, home * BLOCK_BYTES, &mut data).map_err(Error::Io)?
            != BLOCK_SIZE
        {
            return Err(Error::Io(-errno::EIO));
        }
        if data[from..to].iter().all(|&byte| byte == 0) {
            return Ok(());
        }
        data[from..to].fill(0);
        let home = u32::try_from(home).map_err(|_| Error::Corrupt("punch block", home))?;
        let mut change = self.begin_step(1, time)?;
        change.ordered(home, &data)?;
        change.edit_inode(number, |raw| {
            set_time(raw, 12, 132, time.unix_seconds);
            set_time(raw, 16, 136, time.unix_seconds);
            Ok(())
        })?;
        change.finish()
    }

    /// Change access and modification times. `None` preserves the corresponding time.
    ///
    /// # Errors
    /// Returns an error for an invalid timestamp or inode update.
    pub fn set_times(
        &mut self,
        number: u32,
        accessed: Option<Timespec>,
        modified: Option<Timespec>,
        time: WriteTime,
    ) -> Result<(), Error> {
        self.require_writer()?;
        self.inode(number)?;
        if accessed.is_none() && modified.is_none() {
            return Ok(());
        }
        let mut change = self.begin_step(1, time)?;
        change.edit_inode(number, |raw| {
            if let Some(stamp) = accessed {
                encode_time(raw, 8, 140, stamp)?;
            }
            if let Some(stamp) = modified {
                encode_time(raw, 16, 136, stamp)?;
            }
            set_time(raw, 12, 132, time.unix_seconds);
            Ok(())
        })?;
        change.finish()
    }

    /// Change permissions while preserving the inode type.
    ///
    /// # Errors
    /// Returns an error if the inode cannot be updated.
    pub fn set_mode(&mut self, number: u32, mode: u32, time: WriteTime) -> Result<(), Error> {
        self.require_writer()?;
        self.inode(number)?;
        let mut change = self.begin_step(1, time)?;
        change.edit_inode(number, |raw| {
            let mode = u16::try_from(mode & 0o7777).map_err(|_| Error::Io(-errno::EINVAL))?;
            let previous = le16(raw, 0);
            put16(raw, 0, (previous & !0o7777) | mode);
            set_time(raw, 12, 132, time.unix_seconds);
            Ok(())
        })?;
        change.finish()
    }
    /// Change an inode's owner and group and clear set-ID bits on regular files.
    ///
    /// # Errors
    /// Returns an error if the inode cannot be updated.
    pub fn set_owner(
        &mut self,
        number: u32,
        uid: u32,
        gid: u32,
        time: WriteTime,
    ) -> Result<(), Error> {
        self.require_writer()?;
        let regular = self.inode(number)?.mode & file_mode::S_IFMT == file_mode::S_IFREG;
        let uid = uid.to_le_bytes();
        let gid = gid.to_le_bytes();
        let mut change = self.begin_step(1, time)?;
        change.edit_inode(number, |raw| {
            raw[2..4].copy_from_slice(&uid[..2]);
            raw[120..122].copy_from_slice(&uid[2..]);
            raw[24..26].copy_from_slice(&gid[..2]);
            raw[122..124].copy_from_slice(&gid[2..]);
            if regular {
                let mode = le16(raw, 0);
                put16(raw, 0, mode & !0o6000);
            }
            set_time(raw, 12, 132, time.unix_seconds);
            Ok(())
        })?;
        change.finish()
    }
}

impl<D: BlockDevice> Mutation<'_, D> {
    pub(super) fn edit_inode(
        &mut self,
        number: u32,
        edit: impl FnOnce(&mut [u8]) -> Result<(), Error>,
    ) -> Result<(), Error> {
        let offset = self.geometry.inode_offset(self.groups, number)?;
        let block = u32::try_from(offset / BLOCK_BYTES).map_err(|_| Error::Io(-errno::EIO))?;
        let at = (offset % BLOCK_BYTES) as usize;
        let home = self.step.get_write(self.dev, block).map_err(Error::Io)?;
        let raw = &mut home[at..at + INODE_SIZE];
        edit(raw)?;
        let extra = usize::from(le16(raw, GOOD_OLD_SIZE));
        let seed = csum::inode_seed(self.seed, number, le32(raw, 100));
        csum::seal_inode(seed, raw, extra);
        Ok(())
    }

    pub(super) fn add_directory_entry(
        &mut self,
        parent: &super::inode::Inode,
        slot: Option<dir::InsertSlot>,
        number: u32,
        kind: u8,
        name: &str,
    ) -> Result<(), Error> {
        let slot = if let Some(slot) = slot {
            slot
        } else {
            let logical =
                u32::try_from(parent.size / BLOCK_BYTES).map_err(|_| Error::Io(-errno::EFBIG))?;
            let plan = self.extent_plan(parent, logical)?;
            let Mapping::Hole { after, .. } = plan.mapping(logical) else {
                return Err(Error::Corrupt(
                    "directory extent after EOF",
                    u64::from(parent.number),
                ));
            };
            let group = (parent.number - 1) / self.geometry.superblock.inodes_per_group;
            let block = self.allocate(Bitmap::Block, group, after, 1)?.start;
            let (mapping, nodes) = self.add_extent(parent, plan, logical, block, 1)?;
            self.edit_inode(parent.number, |raw| {
                raw[40..100].copy_from_slice(&mapping);
                set_size(raw, parent.size + BLOCK_BYTES);
                add_sectors(raw, nodes + 1)
            })?;
            let data = self.step.get_write(self.dev, block).map_err(Error::Io)?;
            dir::initialize_leaf(data, parent.seed);
            dir::InsertSlot {
                block,
                record: 0,
                used: 0,
            }
        };
        let data = self
            .step
            .get_write(self.dev, slot.block)
            .map_err(Error::Io)?;
        dir::insert_at(
            data,
            slot.record,
            slot.used,
            number,
            kind,
            name,
            parent.seed,
        );
        Ok(())
    }

    fn new_inode(
        &mut self,
        number: u32,
        parent: u32,
        mode: u32,
        owner: (u32, u32),
        kind: NewEntry<'_>,
        time: WriteTime,
    ) -> Result<u8, Error> {
        let group = (number - 1) / self.geometry.superblock.inodes_per_group;
        // Advance `i_generation` on every allocation so a reused inode number gets a distinct
        // cache identity (#465) while keeping metadata checksums valid for e2fsck.
        let generation = {
            let offset = self.geometry.inode_offset(self.groups, number)?;
            let block = u32::try_from(offset / BLOCK_BYTES).map_err(|_| Error::Io(-errno::EIO))?;
            let at = (offset % BLOCK_BYTES) as usize;
            let mut existing = [0; BLOCK_SIZE];
            self.step
                .read(self.dev, block, &mut existing)
                .map_err(Error::Io)?;
            le32(&existing[at..at + INODE_SIZE], 100).wrapping_add(1)
        };
        let seed = csum::inode_seed(self.seed, number, generation);
        let mut sectors = 0;
        let mut flags = EXTENTS;
        let mut mapping = edit_extent::empty_root();
        let (entry_type, file_type, size, links) = match kind {
            NewEntry::File => (1, file_mode::S_IFREG, 0, 1),
            NewEntry::Fifo => (5, file_mode::S_IFIFO, 0, 1),
            NewEntry::Directory => {
                let block = self.allocate(Bitmap::Block, group, None, 1)?.start;
                let data = self.step.get_write(self.dev, block).map_err(Error::Io)?;
                dir::new_directory(data, number, parent, seed);
                sectors = BLOCK_SECTORS;
                mapping = edit_extent::single_block(block);
                (2, file_mode::S_IFDIR, BLOCK_BYTES, 2)
            }
            NewEntry::Symlink(target) => {
                if target.len() < mapping.len() {
                    flags = 0;
                    mapping.fill(0);
                    mapping[..target.len()].copy_from_slice(target.as_bytes());
                } else {
                    let block = self.allocate(Bitmap::Block, group, None, 1)?.start;
                    let mut data = [0; BLOCK_SIZE];
                    data[..target.len()].copy_from_slice(target.as_bytes());
                    self.ordered(block, &data)?;
                    sectors = BLOCK_SECTORS;
                    mapping = edit_extent::single_block(block);
                }
                (7, file_mode::S_IFLNK, target.len() as u64, 1)
            }
        };
        self.edit_inode(number, |raw| {
            raw.fill(0);
            put16(raw, 128, 32);
            put16(
                raw,
                0,
                u16::try_from(file_type | (mode & 0o7777))
                    .map_err(|_| Error::Io(-errno::EINVAL))?,
            );
            let uid = owner.0.to_le_bytes();
            let gid = owner.1.to_le_bytes();
            raw[2..4].copy_from_slice(&uid[..2]);
            raw[120..122].copy_from_slice(&uid[2..]);
            raw[24..26].copy_from_slice(&gid[..2]);
            raw[122..124].copy_from_slice(&gid[2..]);
            put16(raw, 26, links);
            put32(raw, 28, sectors);
            put32(raw, 32, flags);
            raw[40..100].copy_from_slice(&mapping);
            put32(raw, 100, generation);
            set_size(raw, size);
            for (base, extra) in [(8, 140), (12, 132), (16, 136), (144, 148)] {
                set_time(raw, base, extra, time.unix_seconds);
            }
            Ok(())
        })?;
        Ok(entry_type)
    }

    pub(super) fn ordered(&mut self, home: u32, data: &[u8; BLOCK_SIZE]) -> Result<(), Error> {
        if static_blocks(self.reserved, home..home.saturating_add(1))
            .next()
            .is_some()
        {
            return Err(Error::Corrupt(
                "file data overlaps static metadata",
                u64::from(home),
            ));
        }
        self.step
            .write_ordered(self.dev, home, data)
            .map_err(|error| {
                // A failed sector write can leave earlier sectors updated. The
                // mount cannot continue to publish metadata after that failure.
                *self.write_error = Some(error);
                Error::Io(error)
            })
    }

    pub(super) fn finish(self) -> Result<(), Error> {
        let blocks = self
            .geometry
            .free_blocks
            .checked_add_signed(self.block_delta)
            .ok_or(Error::Corrupt("superblock free blocks", 0))?;
        let inodes = u32::try_from(i64::from(self.geometry.free_inodes) + self.inode_delta)
            .map_err(|_| Error::Corrupt("superblock free inodes", 0))?;
        self.step.finish().map_err(Error::Io)?;
        self.geometry.free_blocks = blocks;
        self.geometry.free_inodes = inodes;
        Ok(())
    }
}

pub(super) fn set_size(raw: &mut [u8], size: u64) {
    let size = size.to_le_bytes();
    raw[4..8].copy_from_slice(&size[..4]);
    raw[108..112].copy_from_slice(&size[4..]);
}

fn add_sectors(raw: &mut [u8], blocks: u32) -> Result<(), Error> {
    adjust_sectors(raw, i64::from(blocks))
}

pub(super) fn adjust_sectors(raw: &mut [u8], blocks: i64) -> Result<(), Error> {
    if le32(raw, 32) & 0x0004_0000 != 0 {
        return Err(Error::Unsupported("huge inode sector format"));
    }
    let old = u64::from(le32(raw, 28)) | (u64::from(le16(raw, 116)) << 32);
    let sectors = old
        .checked_add_signed(blocks * i64::from(BLOCK_SECTORS))
        .ok_or(Error::Corrupt("inode sector count", 0))?;
    if sectors >= 1u64 << 48 {
        return Err(Error::Io(-errno::EFBIG));
    }
    let bytes = sectors.to_le_bytes();
    raw[28..32].copy_from_slice(&bytes[..4]);
    raw[116..118].copy_from_slice(&bytes[4..6]);
    Ok(())
}

fn has_extended_time(raw: &[u8], extra: usize) -> bool {
    GOOD_OLD_SIZE + usize::from(le16(raw, GOOD_OLD_SIZE)) >= extra + 4
}

fn encode_time(raw: &mut [u8], base: usize, extra: usize, stamp: Timespec) -> Result<(), Error> {
    if !(0..1_000_000_000).contains(&stamp.tv_nsec) {
        return Err(Error::Io(-errno::EINVAL));
    }
    let extended = has_extended_time(raw, extra);
    let max = if extended {
        0x3_7fff_ffff
    } else {
        i64::from(i32::MAX)
    };
    if !(i64::from(i32::MIN)..=max).contains(&stamp.tv_sec) || (!extended && stamp.tv_nsec != 0) {
        return Err(Error::Io(-errno::EOVERFLOW));
    }
    let low = i32::from_le_bytes(
        stamp.tv_sec.to_le_bytes()[..4]
            .try_into()
            .map_err(|_| Error::Io(-errno::EIO))?,
    );
    raw[base..base + 4].copy_from_slice(&low.to_le_bytes());
    if extended {
        let epoch = u32::try_from((stamp.tv_sec - i64::from(low)) >> 32)
            .map_err(|_| Error::Io(-errno::EOVERFLOW))?;
        let nsec = u32::try_from(stamp.tv_nsec).map_err(|_| Error::Io(-errno::EINVAL))?;
        put32(raw, extra, epoch | (nsec << 2));
    }
    Ok(())
}

pub(super) fn set_time(raw: &mut [u8], base: usize, extra: usize, seconds: u64) {
    let max = if has_extended_time(raw, extra) {
        0x3_7fff_ffff
    } else {
        u64::from(i32::MAX.unsigned_abs())
    };
    let seconds = i64::try_from(seconds.min(max)).unwrap_or(0);
    let _ = encode_time(
        raw,
        base,
        extra,
        Timespec {
            tv_sec: seconds,
            tv_nsec: 0,
        },
    );
}
