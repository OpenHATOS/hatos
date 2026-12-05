use alloc::vec::Vec;
use hatos_fsprobe::seal_superblock;

use crate::{
    abi::{errno, file_mode},
    block::{BlockDevice, write_bytes},
    jbd2::{BLOCK_SIZE, CommitPolicy, Journal},
};

use super::{
    Error, Ext4Fs, Geometry, MountOptions, SUPER_OFFSET, features, inode, le32, read_exact,
    read_groups,
};

extern crate alloc;

const HAS_JOURNAL: u32 = 4;
const JOURNAL_INODE: u32 = 8;
pub(super) const LAST_ORPHAN: usize = 0xe8;
pub(super) const INCOMPAT: usize = 0x60;

impl<D: BlockDevice> Ext4Fs<D> {
    fn open_journal(&mut self) -> Result<Journal, Error> {
        let sb = self.superblock();
        if sb.block_size as usize != BLOCK_SIZE
            || sb.journal_inum != JOURNAL_INODE
            || sb.compat & HAS_JOURNAL == 0
        {
            return Err(Error::NeedsRecovery);
        }

        let fs_blocks = sb.blocks;
        let journal = self.inode(JOURNAL_INODE)?;
        let block_count = journal.size / BLOCK_SIZE as u64;
        let invalid_inode = Error::Corrupt("journal inode", u64::from(JOURNAL_INODE));
        if journal.flags & inode::EXTENTS == 0
            || journal.mode & file_mode::S_IFMT != file_mode::S_IFREG
            || journal.size % BLOCK_SIZE as u64 != 0
            || block_count == 0
            || journal.size > journal.sectors * crate::block::SECTOR_SIZE as u64
            || block_count >= fs_blocks
        {
            return Err(invalid_inode);
        }

        let mut blocks = Vec::new();
        blocks
            .try_reserve_exact(usize::try_from(block_count).map_err(|_| invalid_inode)?)
            .map_err(|_| Error::Io(-errno::ENOMEM))?;
        for logical in 0..block_count {
            let block = self.map_block(&journal, logical)?.ok_or(invalid_inode)?;
            blocks.push(u32::try_from(block).map_err(|_| invalid_inode)?);
        }
        let log = Journal::open(&mut self.device, blocks, fs_blocks).map_err(Error::Io)?;
        if log.uuid() != self.superblock().uuid {
            return Err(Error::Corrupt(
                "internal journal UUID",
                u64::from(JOURNAL_INODE),
            ));
        }
        Ok(log)
    }

    pub(super) fn begin_writable(&mut self, options: MountOptions) -> Result<(), Error> {
        features::check(self.superblock(), options)?;
        self.validate_writable_layout()?;
        let log = self.open_journal()?;
        let writer = log
            .into_writer(
                &mut self.device,
                CommitPolicy {
                    max_age_ns: u64::from(options.commit_seconds) * 1_000_000_000,
                },
            )
            .map_err(Error::Io)?;
        self.set_recovery_anchor(true)?;
        self.writer = Some(writer);
        self.recover_orphans()
    }

    pub(super) fn set_recovery_anchor(&mut self, dirty: bool) -> Result<(), Error> {
        let mut raw = [0; 1024];
        read_exact(&mut self.device, SUPER_OFFSET, &mut raw)?;
        let mut state = super::le16(&raw, 0x3a);
        let mut incompat = le32(&raw, INCOMPAT);
        if dirty {
            // The journal needs-recovery feature marks a live mount. Linux
            // preserves EXT4_VALID_FS across writable journaled mounts.
            incompat |= features::INCOMPAT_RECOVER;
        } else {
            state |= 1;
            incompat &= !features::INCOMPAT_RECOVER;
        }
        raw[0x3a..0x3c].copy_from_slice(&state.to_le_bytes());
        raw[INCOMPAT..INCOMPAT + 4].copy_from_slice(&incompat.to_le_bytes());
        seal_superblock(&mut raw);
        write_bytes(&mut self.device, SUPER_OFFSET, &raw).map_err(Error::Io)?;
        self.device.flush().map_err(Error::Io)?;
        self.geometry.superblock.incompat = incompat;
        self.geometry.superblock.state = state;
        Ok(())
    }

    pub(super) fn recover(&mut self, options: MountOptions) -> Result<(), Error> {
        if self.replay_and_refresh(options)? {
            self.begin_writable(MountOptions {
                read_only: false,
                no_recovery: false,
                ..options
            })?;
            self.sync(0)?;
            self.writer = None;
        }
        self.set_recovery_anchor(false)
    }

    // Release the scan's block buffers before opening orphan transactions on
    // the kernel's per-task stack. LTO must keep these phases in separate frames.
    #[inline(never)]
    fn replay_and_refresh(&mut self, options: MountOptions) -> Result<bool, Error> {
        let fs_blocks = self.superblock().blocks;
        let log = self.open_journal()?;
        let report = log.recover(&mut self.device).map_err(Error::Journal)?;

        // Replay may change the primary superblock and group descriptors.
        // Preserve the recovery flag until the replayed orphan chain is empty.
        let mut raw = [0; 1024];
        read_exact(&mut self.device, SUPER_OFFSET, &mut raw)?;
        let geometry = Geometry::read(&raw, self.device.sector_count(), options)?;
        if geometry.superblock.uuid != self.geometry.superblock.uuid
            || geometry.superblock.block_size != self.geometry.superblock.block_size
            || geometry.superblock.blocks != fs_blocks
        {
            return Err(Error::Corrupt("replayed superblock geometry", 0));
        }
        let groups = read_groups(&mut self.device, &geometry, self.seed)?;
        log.mark_empty(&mut self.device, report)
            .map_err(Error::Io)?;
        self.geometry = geometry;
        self.groups = groups;
        Ok(le32(&raw, LAST_ORPHAN) != 0)
    }
}
