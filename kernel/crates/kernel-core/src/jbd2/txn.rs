//! Savepoints and ordered commit for the internal ext4 journal.

extern crate alloc;

use alloc::vec::Vec;
use core::mem;

use crate::{abi::errno, block::BlockDevice};

use super::{
    Journal,
    format::{BLOCK_SIZE, Block, DESCRIPTOR_TAGS, needs_escape},
    recovery::{read_block, write_block},
};

const MAX_METADATA_BLOCKS: usize = 256;

/// Bounds on pending metadata and how long it may stay uncommitted.
#[derive(Clone, Copy, Debug)]
pub struct CommitPolicy {
    pub max_age_ns: u64,
}

impl Default for CommitPolicy {
    fn default() -> Self {
        Self {
            max_age_ns: 5_000_000_000,
        }
    }
}

struct Metadata {
    home: u32,
    data: Block,
}

#[derive(Default)]
struct Transaction {
    blocks: Vec<Metadata>,
    started_ns: Option<u64>,
}

impl Transaction {
    fn data(&self, home: u32) -> Option<&Block> {
        self.blocks
            .iter()
            .find(|entry| entry.home == home)
            .map(|entry| &entry.data)
    }
}

/// Owns the single running transaction and, optionally, the latest durable commit.
pub struct JournalWriter {
    journal: Journal,
    running: Transaction,
    deferred: Vec<Metadata>,
    sequence: u32,
    head: u32,
    max_blocks: usize,
    policy: CommitPolicy,
    defer_checkpoint: bool,
    failed: Option<i64>,
}

impl Journal {
    /// Open an empty journal for writing, enabling checksum v3 before any log write.
    /// Reopen the journal from disk after recovering a dirty journal. The filesystem
    /// caller must set its own needs-recovery anchor before accepting writes.
    ///
    /// # Errors
    /// Returns an errno for a dirty log, read-only media, unusable geometry or an I/O failure.
    pub fn into_writer(
        mut self,
        dev: &mut impl BlockDevice,
        policy: CommitPolicy,
    ) -> Result<JournalWriter, i64> {
        if dev.read_only() {
            return Err(-errno::EROFS);
        }
        if self.superblock.start != 0 {
            return Err(-errno::EUCLEAN);
        }
        let ring = (self.superblock.end - self.superblock.first) as usize;
        let max_blocks = (1..=MAX_METADATA_BLOCKS)
            // Leave a gap after the last commit so recovery can find the end.
            .rfind(|count| count + count.div_ceil(DESCRIPTOR_TAGS) + 2 <= ring)
            .ok_or(-errno::EINVAL)?;

        if !self.superblock.checksummed {
            let mut raw = [0; BLOCK_SIZE];
            self.read_log(dev, 0, &mut raw)?;
            self.superblock.enable_checksums(&mut raw);
            self.write_super_sector(dev, &raw)?;
            dev.flush()?;
        }
        let sequence = self.superblock.sequence.wrapping_add(1);
        let head = self.superblock.head;
        Ok(JournalWriter {
            journal: self,
            running: Transaction::default(),
            deferred: Vec::new(),
            sequence,
            head,
            max_blocks,
            policy,
            defer_checkpoint: false,
            failed: None,
        })
    }
}

impl JournalWriter {
    /// Retain the latest committed transaction in the log until the next
    /// commit or explicit checkpoint.
    pub fn set_defer_checkpoint(&mut self, defer: bool) {
        self.defer_checkpoint = defer;
    }

    #[must_use]
    pub const fn max_blocks(&self) -> usize {
        self.max_blocks
    }

    /// Whether to commit before reserving the next step.
    #[must_use]
    pub fn needs_commit(&self, now_ns: u64, next_credits: usize) -> bool {
        !self.running.blocks.is_empty()
            && (next_credits > self.max_blocks - self.running.blocks.len()
                || self
                    .running
                    .started_ns
                    .is_some_and(|start| now_ns.saturating_sub(start) >= self.policy.max_age_ns))
    }

    /// Reserve the maximum number of distinct metadata blocks the step may change.
    ///
    /// # Errors
    /// Returns an errno if the reservation will not fit, allocation fails, or the writer failed.
    pub fn begin_step(&mut self, credits: usize, now_ns: u64) -> Result<Step<'_>, i64> {
        self.check_failed()?;
        let initial_len = self.running.blocks.len();
        if credits > self.max_blocks - initial_len {
            return Err(-errno::ENOSPC);
        }
        let capacity = self.running.blocks.capacity();
        let needed = initial_len + credits;
        if needed > capacity {
            let reserve = (2 * capacity).max(needed).min(self.max_blocks);
            self.running
                .blocks
                .try_reserve_exact(reserve - initial_len)
                .map_err(|_| -errno::ENOMEM)?;
        }
        let mut undo = Vec::new();
        undo.try_reserve_exact(credits.min(initial_len))
            .map_err(|_| -errno::ENOMEM)?;
        Ok(Step {
            writer: self,
            undo,
            initial_len,
            credits,
            now_ns,
            failed: None,
            finished: false,
        })
    }

    /// Read the latest metadata through the running and committed overlays.
    ///
    /// # Errors
    /// Returns an errno for an invalid home address or a device read failure.
    pub fn read(&self, dev: &mut impl BlockDevice, home: u32, data: &mut Block) -> Result<(), i64> {
        if !self.journal.valid_home(home) {
            return Err(-errno::EINVAL);
        }
        if let Some(overlay) = self.running.data(home).or_else(|| {
            self.deferred
                .iter()
                .find(|entry| entry.home == home)
                .map(|entry| &entry.data)
        }) {
            *data = *overlay;
            Ok(())
        } else {
            read_block(dev, home, data)
        }
    }

    /// Commit after flushing earlier ordered file data. By default this also
    /// checkpoints home blocks and retires the log.
    ///
    /// # Errors
    /// Returns the first I/O failure. An I/O failure disables further writes
    /// through this instance because the durable position may be unknown.
    pub fn commit(&mut self, dev: &mut impl BlockDevice, seconds: u64) -> Result<(), i64> {
        self.check_failed()?;
        let result = self.commit_pending(dev, seconds);
        self.record_failure(result)
    }

    fn commit_pending(&mut self, dev: &mut impl BlockDevice, seconds: u64) -> Result<(), i64> {
        if self.running.blocks.is_empty() {
            if !self.defer_checkpoint && !self.deferred.is_empty() {
                return self.checkpoint_pending(dev);
            }
            return dev.flush();
        }

        self.checkpoint_pending(dev)?;
        dev.flush()?;
        self.write_position(dev, self.sequence, self.head)?;
        let next_head = self.write_transaction(dev, seconds)?;
        // A successful commit flush is the durability point for this transaction.
        dev.flush()?;
        self.head = next_head;
        self.sequence = self.sequence.wrapping_add(1);
        mem::swap(&mut self.deferred, &mut self.running.blocks);
        self.running.started_ns = None;
        if !self.defer_checkpoint {
            self.checkpoint_pending(dev)?;
        }
        Ok(())
    }

    /// Checkpoint a deferred commit and make its space reusable.
    ///
    /// # Errors
    /// Returns an errno if the writer failed, the home blocks cannot be made durable,
    /// or the journal superblock cannot be updated.
    pub fn checkpoint(&mut self, dev: &mut impl BlockDevice) -> Result<(), i64> {
        self.check_failed()?;
        let result = self.checkpoint_pending(dev);
        self.record_failure(result)
    }

    fn checkpoint_pending(&mut self, dev: &mut impl BlockDevice) -> Result<(), i64> {
        if self.deferred.is_empty() {
            return Ok(());
        }
        for entry in &self.deferred {
            write_block(dev, entry.home, &entry.data, || {})?;
        }
        dev.flush()?;
        self.write_position(dev, self.sequence, 0)?;
        dev.flush()?;
        self.deferred.clear();
        Ok(())
    }

    fn write_position(
        &self,
        dev: &mut impl BlockDevice,
        sequence: u32,
        start: u32,
    ) -> Result<(), i64> {
        let mut raw = [0; BLOCK_SIZE];
        self.journal.read_log(dev, 0, &mut raw)?;
        self.journal
            .superblock
            .set_position(&mut raw, sequence, start, self.head);
        self.journal.write_super_sector(dev, &raw)
    }

    fn write_transaction(&self, dev: &mut impl BlockDevice, seconds: u64) -> Result<u32, i64> {
        let mut log = self.head;
        let sb = &self.journal.superblock;
        let mut raw = [0; BLOCK_SIZE];
        for entries in self.running.blocks.chunks(DESCRIPTOR_TAGS) {
            sb.descriptor(
                &mut raw,
                self.sequence,
                entries.iter().map(|entry| (entry.home, &entry.data)),
            );
            self.journal.write_log(dev, log, &raw)?;
            log = sb.advance(log);
            for entry in entries {
                let data = if needs_escape(&entry.data) {
                    raw = entry.data;
                    raw[..4].fill(0);
                    &raw
                } else {
                    &entry.data
                };
                self.journal.write_log(dev, log, data)?;
                log = sb.advance(log);
            }
        }
        sb.commit(&mut raw, self.sequence, seconds);
        self.journal.write_log(dev, log, &raw)?;
        Ok(sb.advance(log))
    }

    fn check_failed(&self) -> Result<(), i64> {
        self.failed.map_or(Ok(()), Err)
    }

    fn record_failure(&mut self, result: Result<(), i64>) -> Result<(), i64> {
        if let Err(error) = result {
            self.failed = Some(error);
        }
        result
    }
}

/// A transaction savepoint. Dropping it without finishing restores its earlier images.
#[must_use]
pub struct Step<'a> {
    writer: &'a mut JournalWriter,
    undo: Vec<(usize, Block)>,
    initial_len: usize,
    credits: usize,
    now_ns: u64,
    failed: Option<i64>,
    finished: bool,
}

impl Step<'_> {
    pub(crate) fn valid_home(&self, home: u32) -> bool {
        self.writer.journal.valid_home(home)
    }
    /// Read through the current savepoint and preceding journal state.
    ///
    /// # Errors
    /// Returns an errno for an invalid home address or device read failure.
    pub fn read(&self, dev: &mut impl BlockDevice, home: u32, data: &mut Block) -> Result<(), i64> {
        self.writer.read(dev, home, data)
    }

    /// Write ordered data directly to its home block.
    ///
    /// # Errors
    /// Refuses journal and staged metadata blocks, or returns the device error.
    pub fn write_ordered(
        &mut self,
        dev: &mut impl BlockDevice,
        home: u32,
        data: &Block,
    ) -> Result<(), i64> {
        if let Some(error) = self.failed {
            return Err(error);
        }
        let result = if self.writer.journal.valid_home(home)
            && self.writer.running.data(home).is_none()
            && self.writer.deferred.iter().all(|entry| entry.home != home)
        {
            write_block(dev, home, data, || {})
        } else {
            Err(-errno::EUCLEAN)
        };
        if let Err(error) = result {
            self.failed = Some(error);
        }
        result
    }

    /// Get this step's mutable copy of a metadata block.
    ///
    /// # Errors
    /// Returns an errno for a bad home address, exhausted credits or a device read failure.
    /// A step that fails cannot be finished.
    pub fn get_write(&mut self, dev: &mut impl BlockDevice, home: u32) -> Result<&mut Block, i64> {
        if let Some(error) = self.failed {
            return Err(error);
        }
        match self.prepare_write(dev, home) {
            Ok(index) => Ok(&mut self.writer.running.blocks[index].data),
            Err(error) => {
                self.failed = Some(error);
                Err(error)
            }
        }
    }

    fn prepare_write(&mut self, dev: &mut impl BlockDevice, home: u32) -> Result<usize, i64> {
        let blocks = &self.writer.running.blocks;
        let existing = blocks.iter().position(|entry| entry.home == home);
        if let Some(index) = existing
            && (index >= self.initial_len || self.undo.iter().any(|(seen, _)| *seen == index))
        {
            return Ok(index);
        }
        let touched = self.undo.len() + blocks.len() - self.initial_len;
        if touched >= self.credits {
            return Err(-errno::EIO);
        }
        if let Some(index) = existing {
            self.undo.push((index, blocks[index].data));
            Ok(index)
        } else {
            let mut data = [0; BLOCK_SIZE];
            self.writer.read(dev, home, &mut data)?;
            let index = self.writer.running.blocks.len();
            self.writer.running.blocks.push(Metadata { home, data });
            Ok(index)
        }
    }

    /// Accept this step. If access to any block failed, restore the savepoint.
    ///
    /// # Errors
    /// Returns the failed block access errno, if any.
    pub fn finish(mut self) -> Result<(), i64> {
        if let Some(error) = self.failed {
            return Err(error);
        }
        if !self.writer.running.blocks.is_empty() {
            self.writer.running.started_ns.get_or_insert(self.now_ns);
        }
        self.finished = true;
        Ok(())
    }

    /// Explicitly restore the savepoint, including newly added blocks.
    pub fn abort(self) {
        drop(self);
    }
}

impl Drop for Step<'_> {
    fn drop(&mut self) {
        if !self.finished {
            self.writer.running.blocks.truncate(self.initial_len);
            for (index, before) in self.undo.drain(..) {
                self.writer.running.blocks[index].data = before;
            }
        }
    }
}
