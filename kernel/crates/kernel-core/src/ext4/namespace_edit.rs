//! Namespace edits. Removing the last link publishes an orphan with the edit.

use super::{
    Error, Ext4Fs, ROOT_INO, dir,
    inode::Inode,
    le16,
    mutation::{Mutation, WriteTime, set_time},
    orphan::validate_reclaim,
    put16,
};
use crate::{
    abi::{errno, file_mode},
    block::BlockDevice,
};

const REMOVE_CREDITS: usize = 8;

pub(super) fn check_name(name: &str) -> Result<(), Error> {
    if name.len() > 255 {
        return Err(Error::Io(-errno::ENAMETOOLONG));
    }
    if matches!(name, "" | "." | "..") || name.contains(['/', '\0']) {
        return Err(Error::Io(-errno::EINVAL));
    }
    Ok(())
}

impl<D: BlockDevice> Ext4Fs<D> {
    /// Remove a non-directory entry. Open descriptions keep the inode live.
    ///
    /// # Errors
    /// Returns an error if the name or filesystem transaction is invalid.
    pub fn unlink(&mut self, parent: u32, name: &str, time: WriteTime) -> Result<(), Error> {
        self.remove_name(parent, name, false, time)
    }

    /// Remove an empty directory.
    ///
    /// # Errors
    /// Returns an error if the directory is nonempty or the edit cannot be committed.
    pub fn rmdir(&mut self, parent: u32, name: &str, time: WriteTime) -> Result<(), Error> {
        self.remove_name(parent, name, true, time)
    }

    fn remove_name(
        &mut self,
        parent: u32,
        name: &str,
        directory: bool,
        time: WriteTime,
    ) -> Result<(), Error> {
        self.require_writer()?;
        check_name(name)?;
        let containing = self.inode(parent)?;
        let slot = self.entry_location(&containing, name)?;
        let target = self.inode(slot.number)?;
        if directory {
            self.check_empty_directory(&target, parent)?;
        } else if target.kind() == file_mode::S_IFDIR {
            return Err(Error::Io(-errno::EISDIR));
        }
        let last = directory || target.links == 1;
        let head = self.prepare_unlink(&target, last)?;
        let mut change = self.begin_step(REMOVE_CREDITS, time)?;
        let data = change
            .step
            .get_write(change.dev, slot.block)
            .map_err(Error::Io)?;
        dir::remove_at(data, slot, containing.seed)?;
        change.decrement_links(&target, directory, time, head)?;
        change.touch_directory(parent, -i16::from(directory), time)?;
        change.finish()?;
        if last && !self.is_held(target.number) {
            // Make the orphan link durable before freeing anything it owns.
            self.sync(time.unix_seconds)?;
            self.reclaim_orphan(target.number, time)?;
        }
        Ok(())
    }

    pub(super) fn check_empty_directory(
        &mut self,
        inode: &Inode,
        parent: u32,
    ) -> Result<(), Error> {
        if inode.kind() != file_mode::S_IFDIR {
            return Err(Error::Io(-errno::ENOTDIR));
        }
        if inode.number == ROOT_INO {
            return Err(Error::Io(-errno::EBUSY));
        }
        let entries = self.readdir(inode.number)?;
        if entries
            .iter()
            .any(|entry| !matches!(entry.name.as_str(), "." | ".."))
        {
            return Err(Error::Io(-errno::ENOTEMPTY));
        }
        if entries.len() != 2
            || !entries
                .iter()
                .any(|entry| entry.name == "." && entry.ino == u64::from(inode.number))
            || !entries
                .iter()
                .any(|entry| entry.name == ".." && entry.ino == u64::from(parent))
        {
            return Err(Error::Corrupt(
                "empty directory parents",
                u64::from(inode.number),
            ));
        }
        Ok(())
    }

    pub(super) fn prepare_unlink(
        &mut self,
        inode: &Inode,
        last: bool,
    ) -> Result<Option<u32>, Error> {
        if inode.number < self.geometry.first_ino {
            return Err(Error::Corrupt(
                "reserved unlink inode",
                u64::from(inode.number),
            ));
        }
        if !last {
            return Ok(None);
        }
        validate_reclaim(inode)?;
        if self.orphan_link(inode.number)?.is_some() {
            return Err(Error::Corrupt(
                "linked unlink target on orphan list",
                u64::from(inode.number),
            ));
        }
        self.orphan_head().map(Some)
    }
}

impl<D: BlockDevice> Mutation<'_, D> {
    pub(super) fn decrement_links(
        &mut self,
        inode: &Inode,
        directory: bool,
        time: WriteTime,
        orphan_head: Option<u32>,
    ) -> Result<(), Error> {
        self.edit_inode(inode.number, |raw| {
            let links = if directory {
                0
            } else {
                le16(raw, 26).saturating_sub(1)
            };
            put16(raw, 26, links);
            set_time(raw, 12, 132, time.unix_seconds);
            Ok(())
        })?;
        if let Some(head) = orphan_head {
            self.add_orphan(inode.number, head)?;
        }
        Ok(())
    }

    pub(super) fn touch_directory(
        &mut self,
        number: u32,
        delta: i16,
        time: WriteTime,
    ) -> Result<(), Error> {
        let overflow_supported = self.geometry.superblock.ro_compat & 0x20 != 0;
        self.edit_inode(number, |raw| {
            let links = le16(raw, 26);
            let next = if (links == 1 || (delta > 0 && links >= 65_000)) && overflow_supported {
                1
            } else {
                links
                    .checked_add_signed(delta)
                    .filter(|&count| (2..=65_000).contains(&count))
                    .ok_or(Error::Io(-errno::EMLINK))?
            };
            put16(raw, 26, next);
            set_time(raw, 12, 132, time.unix_seconds);
            set_time(raw, 16, 136, time.unix_seconds);
            Ok(())
        })
    }
}

const RENAME_CREDITS: usize = 20;

enum Destination {
    Existing(dir::EntryLocation),
    New(Option<dir::InsertSlot>),
}

struct RenamePlan<'a> {
    source_dir: Inode,
    destination_dir: Inode,
    source: Inode,
    source_slot: dir::EntryLocation,
    destination: Destination,
    name: &'a str,
    victim: Option<Inode>,
    victim_head: Option<u32>,
    dotdot: Option<dir::EntryLocation>,
}

impl<D: BlockDevice> Ext4Fs<D> {
    /// Move a file or directory, atomically replacing the target if present.
    ///
    /// # Errors
    /// Returns an error for an invalid move, nonempty target directory, or I/O failure.
    pub fn rename(
        &mut self,
        source_dir: u32,
        source_name: &str,
        destination_dir: u32,
        destination_name: &str,
        time: WriteTime,
    ) -> Result<(), Error> {
        self.require_writer()?;
        check_name(source_name)?;
        check_name(destination_name)?;
        let Some(plan) =
            self.plan_rename(source_dir, source_name, destination_dir, destination_name)?
        else {
            return Ok(());
        };
        let mut change = self.begin_step(RENAME_CREDITS, time)?;
        change.apply_rename(&plan, time)?;
        change.finish()?;
        if plan.victim_head.is_some()
            && let Some(victim) = plan.victim
            && !self.is_held(victim.number)
        {
            self.sync(time.unix_seconds)?;
            self.reclaim_orphan(victim.number, time)?;
        }
        Ok(())
    }

    fn plan_rename<'a>(
        &mut self,
        source_dir: u32,
        source_name: &str,
        destination_dir: u32,
        name: &'a str,
    ) -> Result<Option<RenamePlan<'a>>, Error> {
        let source_dir = self.inode(source_dir)?;
        let source_slot = self.entry_location(&source_dir, source_name)?;
        let source = self.inode(source_slot.number)?;
        if source.number < self.geometry.first_ino {
            return Err(Error::Corrupt(
                "reserved rename inode",
                u64::from(source.number),
            ));
        }
        let destination_dir = self.inode(destination_dir)?;
        let directory = source.kind() == file_mode::S_IFDIR;
        let mut victim = None;
        let mut victim_head = None;
        let destination = match self.entry_location(&destination_dir, name) {
            Ok(slot) => {
                if slot.number == source.number {
                    return Ok(None);
                }
                let old = self.inode(slot.number)?;
                if directory {
                    self.check_empty_directory(&old, destination_dir.number)?;
                } else if old.kind() == file_mode::S_IFDIR {
                    return Err(Error::Io(-errno::EISDIR));
                }
                victim_head = self.prepare_unlink(&old, directory || old.links == 1)?;
                victim = Some(old);
                Destination::Existing(slot)
            }
            Err(Error::Io(err)) if err == -errno::ENOENT => {
                Destination::New(self.insert_slot(&destination_dir, name)?)
            }
            Err(error) => return Err(error),
        };
        let dotdot = if directory && source_dir.number != destination_dir.number {
            self.check_rename_ancestor(source.number, destination_dir.number)?;
            let dotdot = self.entry_location(&source, "..")?;
            if dotdot.number != source_dir.number {
                return Err(Error::Corrupt(
                    "directory rename parent",
                    u64::from(source.number),
                ));
            }
            Some(dotdot)
        } else {
            None
        };
        Ok(Some(RenamePlan {
            source_dir,
            destination_dir,
            source,
            source_slot,
            destination,
            name,
            victim,
            victim_head,
            dotdot,
        }))
    }

    fn check_rename_ancestor(&mut self, source: u32, destination: u32) -> Result<(), Error> {
        let mut parent = destination;
        let mut fast = parent;
        loop {
            if parent == source {
                return Err(Error::Io(-errno::EINVAL));
            }
            if parent == ROOT_INO {
                return Ok(());
            }
            parent = self.parent(parent)?;
            fast = self.parent(fast)?;
            fast = self.parent(fast)?;
            if parent != ROOT_INO && parent == fast {
                return Err(Error::Corrupt(
                    "directory ancestry cycle",
                    u64::from(parent),
                ));
            }
        }
    }
}

impl<D: BlockDevice> Mutation<'_, D> {
    fn apply_rename(&mut self, plan: &RenamePlan<'_>, time: WriteTime) -> Result<(), Error> {
        let directory = plan.source.kind() == file_mode::S_IFDIR;
        let kind = directory_type(plan.source.kind())?;
        match plan.destination {
            Destination::New(ref slot) => {
                self.add_directory_entry(
                    &plan.destination_dir,
                    slot.as_ref().copied(),
                    plan.source.number,
                    kind,
                    plan.name,
                )?;
            }
            Destination::Existing(slot) => {
                let data = self
                    .step
                    .get_write(self.dev, slot.block)
                    .map_err(Error::Io)?;
                dir::retarget(
                    data,
                    slot,
                    plan.source.number,
                    kind,
                    plan.destination_dir.seed,
                )?;
            }
        }
        let data = self
            .step
            .get_write(self.dev, plan.source_slot.block)
            .map_err(Error::Io)?;
        dir::remove_at(data, plan.source_slot, plan.source_dir.seed)?;
        if let Some(dotdot) = plan.dotdot {
            let data = self
                .step
                .get_write(self.dev, dotdot.block)
                .map_err(Error::Io)?;
            dir::retarget(
                data,
                dotdot,
                plan.destination_dir.number,
                2,
                plan.source.seed,
            )?;
        }
        self.edit_inode(plan.source.number, |raw| {
            set_time(raw, 12, 132, time.unix_seconds);
            Ok(())
        })?;
        if let Some(victim) = &plan.victim {
            self.decrement_links(victim, directory, time, plan.victim_head)?;
        }

        let dropped = i16::from(directory && plan.victim.is_some());
        let moved = i16::from(plan.dotdot.is_some());
        if plan.source_dir.number == plan.destination_dir.number {
            self.touch_directory(plan.source_dir.number, -dropped, time)
        } else {
            self.touch_directory(plan.source_dir.number, -moved, time)?;
            self.touch_directory(plan.destination_dir.number, moved - dropped, time)
        }
    }
}

fn directory_type(kind: u32) -> Result<u8, Error> {
    Ok(match kind {
        file_mode::S_IFREG => 1,
        file_mode::S_IFDIR => 2,
        file_mode::S_IFCHR => 3,
        file_mode::S_IFBLK => 4,
        file_mode::S_IFIFO => 5,
        file_mode::S_IFSOCK => 6,
        file_mode::S_IFLNK => 7,
        _ => return Err(Error::Io(-errno::EINVAL)),
    })
}
