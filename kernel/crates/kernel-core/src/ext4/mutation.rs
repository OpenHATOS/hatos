//! Filesystem mutations composed of journal savepoints and ordered file data.

use core::ops::Range;

use super::{
    Error, Ext4Fs, Geometry, Group,
    allocation::{Bitmap, static_blocks},
    csum, dir,
    edit_extent::{self, MAX_EXTENT_LEN, Mapping},
    inode::{EXTENTS, GOOD_OLD_SIZE},
    le16, le32, put16, put32,
};
use crate::{
    abi::{errno, file_mode},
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
    pub used_blocks: u32,
    pub used_inodes: u32,
}

#[derive(Clone, Copy)]
enum NewEntry<'a> {
    File,
    Directory,
    Symlink(&'a str),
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

    /// Finish a writable mount and return the clean backing device.
    ///
    /// # Errors
    /// Returns an error if committing or clearing the recovery anchor fails.
    pub fn unmount(mut self, unix_seconds: u64) -> Result<D, Error> {
        if self.writer.is_some() {
            self.sync(unix_seconds)?;
            self.set_recovery_anchor(false)?;
        }
        Ok(self.device)
    }

    fn require_writer(&self) -> Result<(), Error> {
        if self.writer.is_some() && self.write_error.is_none() {
            Ok(())
        } else {
            Err(Error::ReadOnly)
        }
    }

    fn begin_step(&mut self, credits: usize, time: WriteTime) -> Result<Mutation<'_, D>, Error> {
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
            used_blocks: 0,
            used_inodes: 0,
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
        if name.len() > 255 {
            return Err(Error::Io(-errno::ENAMETOOLONG));
        }
        if matches!(name, "" | "." | "..") || name.contains(['/', '\0']) {
            return Err(Error::Io(-errno::EINVAL));
        }
        let parent = self.inode(parent)?;
        let slot = self.insert_slot(&parent, name)?;
        let mut change = self.begin_step(CREATE_CREDITS, time)?;
        let directory = matches!(kind, NewEntry::Directory);
        let group = (parent.number - 1) / change.geometry.superblock.inodes_per_group;
        let number = change
            .allocate(Bitmap::Inode { directory }, group, None, 1)?
            .start;
        let inode = change.new_inode(number, parent.number, mode, owner, kind, time)?;
        let (slot, added) = if let Some(slot) = slot {
            (slot, None)
        } else {
            let logical =
                u32::try_from(parent.size / BLOCK_BYTES).map_err(|_| Error::Io(-errno::EFBIG))?;
            let plan = change.extent_plan(&parent, logical)?;
            let Mapping::Hole { after, .. } = plan.mapping(logical) else {
                return Err(Error::Corrupt(
                    "directory extent after EOF",
                    u64::from(parent.number),
                ));
            };
            let block = change.allocate(Bitmap::Block, group, after, 1)?.start;
            let (map, nodes) = change.add_extent(&parent, plan, logical, block, 1)?;
            let data = change
                .step
                .get_write(change.dev, block)
                .map_err(Error::Io)?;
            dir::initialize_leaf(data, parent.seed);
            (
                dir::InsertSlot {
                    block,
                    record: 0,
                    used: 0,
                },
                Some((map, nodes + 1)),
            )
        };
        let data = change
            .step
            .get_write(change.dev, slot.block)
            .map_err(Error::Io)?;
        dir::insert_at(
            data,
            slot.record,
            slot.used,
            number,
            inode.entry_type,
            name,
            parent.seed,
        );
        let dir_nlink = change.geometry.superblock.ro_compat & 0x20 != 0;
        change.edit_inode(parent.number, |raw| {
            if let Some((mapping, blocks)) = added {
                raw[40..100].copy_from_slice(&mapping);
                set_size(raw, parent.size + BLOCK_BYTES);
                add_sectors(raw, blocks)?;
            }
            if directory {
                let links = le16(raw, 26);
                let next = match links {
                    1 | 65_000.. if dir_nlink => 1,
                    65_000.. => return Err(Error::Io(-errno::EMLINK)),
                    _ => links + 1,
                };
                put16(raw, 26, next);
            }
            set_time(raw, 12, 132, time.unix_seconds);
            set_time(raw, 16, 136, time.unix_seconds);
            Ok(())
        })?;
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
}

struct Created {
    entry_type: u8,
}

impl<D: BlockDevice> Mutation<'_, D> {
    fn edit_inode(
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

    fn new_inode(
        &mut self,
        number: u32,
        parent: u32,
        mode: u32,
        owner: (u32, u32),
        kind: NewEntry<'_>,
        time: WriteTime,
    ) -> Result<Created, Error> {
        let group = (number - 1) / self.geometry.superblock.inodes_per_group;
        let seed = csum::inode_seed(self.seed, number, 0);
        let mut sectors = 0;
        let mut flags = EXTENTS;
        let mut mapping = edit_extent::empty_root();
        let (entry_type, file_type, size, links) = match kind {
            NewEntry::File => (1, file_mode::S_IFREG, 0, 1),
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
            set_size(raw, size);
            for (base, extra) in [(8, 140), (12, 132), (16, 136), (144, 148)] {
                set_time(raw, base, extra, time.unix_seconds);
            }
            Ok(())
        })?;
        Ok(Created { entry_type })
    }

    fn ordered(&mut self, home: u32, data: &[u8; BLOCK_SIZE]) -> Result<(), Error> {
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

    fn finish(self) -> Result<(), Error> {
        self.step.finish().map_err(Error::Io)?;
        self.geometry.free_blocks -= u64::from(self.used_blocks);
        self.geometry.free_inodes -= self.used_inodes;
        Ok(())
    }
}

fn set_size(raw: &mut [u8], size: u64) {
    let size = size.to_le_bytes();
    raw[4..8].copy_from_slice(&size[..4]);
    raw[108..112].copy_from_slice(&size[4..]);
}

fn add_sectors(raw: &mut [u8], blocks: u32) -> Result<(), Error> {
    if le32(raw, 32) & 0x0004_0000 != 0 {
        return Err(Error::Unsupported("huge inode sector format"));
    }
    let old = u64::from(le32(raw, 28)) | (u64::from(le16(raw, 116)) << 32);
    let sectors = old + u64::from(blocks) * u64::from(BLOCK_SECTORS);
    if sectors >= 1u64 << 48 {
        return Err(Error::Io(-errno::EFBIG));
    }
    let bytes = sectors.to_le_bytes();
    raw[28..32].copy_from_slice(&bytes[..4]);
    raw[116..118].copy_from_slice(&bytes[4..6]);
    Ok(())
}

fn set_time(raw: &mut [u8], base: usize, extra: usize, seconds: u64) {
    // ext4 uses a signed low word plus two unsigned epoch bits.
    let seconds = seconds.min(0x3_7fff_ffff);
    let low = u32::from_le_bytes(seconds.to_le_bytes()[..4].try_into().unwrap_or([0; 4]));
    put32(raw, base, low);
    if base == 144 || GOOD_OLD_SIZE + usize::from(le16(raw, GOOD_OLD_SIZE)) >= extra + 4 {
        let epoch = (seconds >> 32) + u64::from(low >> 31);
        put32(raw, extra, u32::try_from(epoch).unwrap_or(0));
    }
}
