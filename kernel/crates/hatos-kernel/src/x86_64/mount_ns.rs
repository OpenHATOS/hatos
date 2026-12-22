//! Mount namespaces (ADR 0011, stage 2; issue #605).
//!
//! One mount tree is active: `Namespace::tree`, the tree of the running process. The others wait
//! in `Namespace::trees`, and a process switch swaps them, as it does the descriptors and the
//! working directory. All of the path code therefore works on the caller's own tree.
//!
//! Every tree has an owner, the user namespace it was made in. A task may change a tree if it
//! holds `CAP_SYS_ADMIN` globally, or inside the user namespace that owns the tree. The initial
//! tree belongs to the initial user namespace, so nothing here lets an unprivileged task change it.
//! A tree copied into another user namespace is locked (`MountTree::copy_namespace`).
//!
//! Volumes (filesystems) are shared by all trees. One is dropped when no tree mounts it and no open
//! file is on it.

use alloc::{collections::BTreeMap, format, string::String, vec::Vec};
use core::mem::replace;

use kernel_core::{
    abi::{errno, mount_flags as ms},
    mount::{
        FsId, FsQuery, Loc, MountFlags, MountId, MountTree, NodeKind, ReapSyncOutcome, VnodeKey,
    },
};

use super::{
    BOOT_ROOT, DatagramSocket, File, Namespace, SuspendedFiles, Volume, open_flags, with_root,
};

/// Most mount namespaces alive at once, the initial one included.
const MAX_NAMESPACES: usize = 64;
/// Most mounts in one tree. A recursive bind of `/` onto itself would double them each time.
const MAX_MOUNTS: usize = 1024;
/// Most filesystems alive at once, over all namespaces.
const MAX_VOLUMES: usize = 256;
/// A task without global privilege cannot mount a new filesystem beyond this many, so the system
/// always has some left.
const PRIVATE_VOLUMES: usize = 192;
/// The size limit of a tmpfs that a task without global privilege mounts.
const PRIVATE_TMPFS_BYTES: u64 = 16 * 1024 * 1024;

const PROC_MAGIC: u64 = 0x9fa0;
/// `umount2` flag: do not follow a final symbolic link.
const UMOUNT_NOFOLLOW: u64 = 8;
/// Flags that change nothing here: `MS_SILENT`, `MS_NODIRATIME`, `MS_RELATIME`, `MS_STRICTATIME`.
const IGNORED: u64 = ms::MS_SILENT | 2048 | ms::MS_RELATIME | 1 << 24;
const RESTRICTIONS: u64 =
    ms::MS_RDONLY | ms::MS_NOSUID | ms::MS_NODEV | ms::MS_NOEXEC | ms::MS_NOATIME;
const PROPAGATION: u64 = ms::MS_UNBINDABLE | ms::MS_PRIVATE | ms::MS_SLAVE | ms::MS_SHARED;

/// A mount tree that is not the running process's.
pub(super) struct SavedTree {
    tree: MountTree,
    owner: u32,
}

pub(super) type SavedTrees = BTreeMap<u32, SavedTree>;

/// What a `mount` call asks for besides its paths.
pub(super) struct NewMount<'a> {
    pub kind: &'a str,
    pub data: &'a str,
    pub restrictions: u64,
    /// The size limit of a tmpfs, the owner of its root, and no kernel-wide filesystem kinds.
    pub private: Option<PrivateMount>,
}

/// Rules for a mount made by a task that is privileged only inside its own user namespace.
#[derive(Clone, Copy)]
pub(super) struct PrivateMount {
    pub limit: u64,
    pub uid: u32,
    pub gid: u32,
}

impl Namespace {
    /// Makes the tree of namespace `id` the active one.
    pub(super) fn activate(&mut self, id: u32) -> Result<(), i64> {
        if id == self.mount_ns {
            return Ok(());
        }
        let mut next = self.trees.remove(&id).ok_or(-errno::ESRCH)?;
        // Only the active tree makes mounts, so each hands its counter on.
        next.tree.continue_ids(&self.tree);
        let previous = SavedTree {
            tree: replace(&mut self.tree, next.tree),
            owner: replace(&mut self.mount_owner, next.owner),
        };
        self.trees.insert(replace(&mut self.mount_ns, id), previous);
        Ok(())
    }

    /// A copy of the active tree in a new namespace owned by user namespace `owner`. It is not made
    /// active.
    pub(super) fn copy_mount_namespace(&mut self, owner: u32) -> Result<u32, i64> {
        self.reap_mounts();
        if self.trees.len() + 1 >= MAX_NAMESPACES {
            return Err(-errno::ENOSPC);
        }
        let id = self.next_mount_ns;
        self.next_mount_ns = id.checked_add(1).ok_or(-errno::ENOSPC)?;
        let tree = self.tree.copy_namespace(owner != self.mount_owner);
        self.trees.insert(id, SavedTree { tree, owner });
        Ok(id)
    }

    /// Frees the trees that no process is in, the detached mounts that nothing refers to, and then
    /// the filesystems that no tree, no open file and no file mapping uses.
    pub(super) fn reap_mounts(&mut self) {
        let suspended = &self.suspended;
        self.trees
            .retain(|id, _| suspended.values().any(|files| files.mount_ns == *id));
        let mounts: Vec<MountId> = self.tree.ids().collect();
        for mount in mounts {
            if self.references(mount) == 0 {
                self.tree.release_detached(mount);
            }
        }
        let unused: Vec<FsId> = self
            .volumes
            .0
            .keys()
            .copied()
            .filter(|&fs| {
                !self.mounted_anywhere(fs)
                    && !self.has_open_file(fs)
                    && !super::super::user::maps_filesystem(fs)
            })
            .collect();
        for fs in unused {
            let Some(sync_result) = self.volumes.get(fs).map(Volume::sync) else {
                continue;
            };
            match self.sync_failures.record(fs, sync_result) {
                ReapSyncOutcome::Synced { recovered } => {
                    self.volumes.0.remove(&fs);
                    if recovered {
                        super::super::serial(
                            "HATOS x86 kernel: retry sync of an unmounted volume succeeded\r\n",
                        );
                    }
                }
                ReapSyncOutcome::Failed { first_failure, .. } => {
                    // Retain the volume instead of silently dropping it. Backends that can
                    // recover clear on a later retry; ext4 latches write/journal errors for
                    // the rest of the boot (fail-stop), keeping the slot occupied until reboot.
                    if first_failure {
                        super::super::serial(
                            "HATOS x86 kernel: sync of an unmounted volume failed; retaining volume\r\n",
                        );
                    }
                }
            }
        }
    }

    fn mounted_anywhere(&self, fs: FsId) -> bool {
        // The boot root and the pseudo-terminal filesystem are used without a mount.
        fs == BOOT_ROOT
            || self.devpts.is_some_and(|(id, _)| id == fs)
            || !self.tree.mounts_of(fs).is_empty()
            || self
                .trees
                .values()
                .any(|saved| !saved.tree.mounts_of(fs).is_empty())
    }

    fn has_open_file(&self, fs: FsId) -> bool {
        self.files.values().any(|file| match file {
            File::Regular { filesystem, .. }
            | File::Directory { filesystem, .. }
            | File::Listener {
                bound: Some((filesystem, _)),
                ..
            }
            | File::Datagram(DatagramSocket {
                bound: Some((filesystem, _, _)),
                ..
            }) => *filesystem == fs,
            _ => false,
        })
    }

    /// How many open directories and working directories are on `mount` of the active tree. An open
    /// directory of another namespace can have the same mount ID and is counted too, which only
    /// keeps a mount longer.
    fn references(&self, mount: MountId) -> usize {
        let directories = self
            .files
            .values()
            .filter(
                |file| matches!(file, File::Directory { location, .. } if location.mount == mount),
            )
            .count();
        let suspended = self
            .suspended
            .values()
            .filter(|files| files.mount_ns == self.mount_ns && files.cwd.mount == mount)
            .count();
        directories + suspended + usize::from(self.cwd.mount == mount)
    }

    fn check_mount_admin(&self) -> Result<(), i64> {
        if super::super::user::holds_mount_admin(self.mount_owner) {
            Ok(())
        } else {
            Err(-errno::EPERM)
        }
    }

    fn mount_root(&self, at: &Loc) -> Result<MountId, i64> {
        if self.tree.root_loc(at.mount).as_ref() == Some(at) {
            Ok(at.mount)
        } else {
            Err(-errno::EINVAL)
        }
    }

    fn is_directory(&mut self, at: &Loc) -> Result<bool, i64> {
        let fs = self.tree.spec(at.mount).ok_or(-errno::ENOENT)?.fs;
        Ok(self.volumes.kind(fs, &at.vnode)? == NodeKind::Directory)
    }

    /// Both must be directories, or neither.
    fn check_same_kind(&mut self, source: &Loc, target: &Loc) -> Result<(), i64> {
        if self.is_directory(source)? == self.is_directory(target)? {
            Ok(())
        } else {
            Err(-errno::ENOTDIR)
        }
    }

    /// Whether the tree has room for one mount, or for a recursive bind, which can at most double it.
    fn check_mount_space(&mut self, recursive: bool) -> Result<(), i64> {
        let full =
            |tree: &MountTree| tree.count() + if recursive { tree.count() } else { 1 } > MAX_MOUNTS;
        if full(&self.tree) {
            // The last descriptor of a detached mount may have been closed since the last call.
            self.reap_mounts();
            if full(&self.tree) {
                return Err(-errno::ENOSPC);
            }
        }
        Ok(())
    }

    fn mount_call(
        &mut self,
        source: &str,
        target: &str,
        kind: &str,
        flags: u64,
        data: &str,
    ) -> Result<(), i64> {
        // An old binary may put a magic number in the high half.
        let flags = if flags & 0xffff_0000 == 0xc0ed_0000 {
            flags & 0xffff
        } else {
            flags
        } & !IGNORED;
        let operations = ms::MS_REMOUNT | ms::MS_BIND | ms::MS_MOVE | ms::MS_REC | PROPAGATION;
        if flags & !(RESTRICTIONS | operations) != 0 {
            return Err(-errno::EINVAL);
        }
        let restrictions = flags & RESTRICTIONS;
        if flags & ms::MS_REMOUNT != 0 {
            let location = self.lookup(target)?;
            let mount = self.mount_root(&location)?;
            let spec = self.tree.spec(mount).ok_or(-errno::EINVAL)?;
            // The kernel writes these two filesystems itself. They stay read-only.
            let fixed = if matches!(spec.fstype.as_str(), "proc" | "sysfs") {
                ms::MS_RDONLY
            } else {
                0
            };
            return self
                .tree
                .remount(mount, MountFlags::from_bits(restrictions | fixed));
        }
        if flags & ms::MS_BIND != 0 {
            let recursive = flags & ms::MS_REC != 0;
            self.check_mount_space(recursive)?;
            let source = self.lookup(source)?;
            let location = self.lookup(target)?;
            self.check_same_kind(&source, &location)?;
            self.tree
                .bind(&source, location, recursive, &mut self.volumes)?;
            return Ok(());
        }
        let propagation = flags & PROPAGATION;
        if propagation != 0 {
            let location = self.lookup(target)?;
            self.mount_root(&location)?;
            // A mount event never leaves its tree, so every mount is private already. A shared
            // mount would need events to travel, which does not happen, so it is refused.
            return if propagation.is_power_of_two() && propagation != ms::MS_SHARED {
                Ok(())
            } else {
                Err(-errno::EINVAL)
            };
        }
        if flags & ms::MS_MOVE != 0 {
            let source = self.lookup(source)?;
            let location = self.lookup(target)?;
            self.check_same_kind(&source, &location)?;
            let mount = self.mount_root(&source)?;
            return self.tree.move_mount(mount, location);
        }
        self.check_mount_space(false)?;
        let credentials = super::super::user::current_credentials();
        let private = (!credentials.is_privileged(kernel_core::cred::CAP_SYS_ADMIN)).then_some(
            PrivateMount {
                limit: PRIVATE_TMPFS_BYTES,
                uid: credentials.fsuid,
                gid: credentials.fsgid,
            },
        );
        let limit = if private.is_some() {
            PRIVATE_VOLUMES
        } else {
            MAX_VOLUMES
        };
        if self.volumes.0.len() >= limit {
            // The last file of a detached filesystem may have been closed since the last call.
            self.reap_mounts();
            if self.volumes.0.len() >= limit {
                return Err(-errno::ENOSPC);
            }
        }
        self.mount(
            target,
            &NewMount {
                kind,
                data,
                restrictions,
                private,
            },
        )
    }

    fn umount(&mut self, path: &str, flags: u64) -> Result<(), i64> {
        if flags & !(ms::MNT_FORCE | ms::MNT_DETACH | UMOUNT_NOFOLLOW) != 0 {
            return Err(-errno::EINVAL);
        }
        let mut location = self.lookup_path(path, flags & UMOUNT_NOFOLLOW == 0)?;
        // `.` can name a place under a stacked mount: `pivot_root(".", ".")` leaves the old root
        // on top of the new one, and the next call takes it off.
        while let Some(top) = self.tree.overmount(&location) {
            location = self.tree.root_loc(top).ok_or(-errno::EINVAL)?;
        }
        let mount = self.mount_root(&location)?;
        let detach = flags & ms::MNT_DETACH != 0;
        let ids: Vec<MountId> = self.tree.ids().collect();
        let used: Vec<MountId> = ids
            .into_iter()
            .filter(|&id| self.references(id) != 0)
            .collect();
        // Check locked / root / busy mount rules before syncing so a refused umount2
        // never triggers writeback on a shared volume (#616).
        let open_busy =
            |fs: FsId| !detach && self.tree.mounts_of(fs).len() == 1 && self.has_open_file(fs);
        self.tree
            .check_umount(mount, detach, |id| usize::from(used.contains(&id)))?;
        let fs = self.tree.spec(mount).ok_or(-errno::EINVAL)?.fs;
        if open_busy(fs) {
            return Err(-errno::EBUSY);
        }
        self.volumes.get(fs).ok_or(-errno::EINVAL)?.sync()?;
        self.tree
            .umount(mount, detach, |id| usize::from(used.contains(&id)))?;
        self.reap_mounts();
        Ok(())
    }

    fn pivot_root(&mut self, new_root: &str, put_old: &str) -> Result<(), i64> {
        let new_root = self.lookup(new_root)?;
        let put_old = self.lookup(put_old)?;
        if !self.is_directory(&new_root)? || !self.is_directory(&put_old)? {
            return Err(-errno::ENOTDIR);
        }
        let mount = self.mount_root(&new_root)?;
        let old_root = self.tree.root();
        if mount == old_root.mount {
            return Err(-errno::EBUSY);
        }
        self.tree.pivot(mount, put_old)?;
        // A process whose working directory was the old root follows to the new one.
        let namespace = self.mount_ns;
        for cwd in self
            .suspended
            .values_mut()
            .filter(|files| files.mount_ns == namespace)
            .map(|files| &mut files.cwd)
            .chain([&mut self.cwd])
        {
            if *cwd == old_root {
                cwd.clone_from(&new_root);
            }
        }
        Ok(())
    }

    /// The proc filesystem that an open or stat of `path` from `dir` reaches first, if any: the one
    /// at `/proc`, or the one that `dir` is in.
    pub(super) fn proc_filesystem(&mut self, dir: Option<u64>, path: &str) -> Option<FsId> {
        let fs = if super::is_proc_path(path) {
            let mount = self.lookup("/proc").ok()?.mount;
            self.tree.spec(mount)?.fs
        } else if path.starts_with('/') {
            return None;
        } else {
            match self.file(dir?).ok()? {
                File::Directory { filesystem, .. } => *filesystem,
                _ => return None,
            }
        };
        self.is_proc(fs).then_some(fs)
    }

    /// Whether `fs` is a proc filesystem, wherever it is mounted.
    pub(super) fn is_proc(&self, fs: FsId) -> bool {
        self.volumes
            .get(fs)
            .is_some_and(|volume| volume.statfs().f_type == PROC_MAGIC)
    }

    /// Opens `/proc/self/mountinfo`: the mounts of the caller's namespace. Each open gets its own
    /// unnamed file, so a process of another namespace never reads this text.
    pub(super) fn open_mountinfo(&mut self, proc: FsId, flags: u32) -> Result<File, i64> {
        const NAME: &str = "/self/.mountinfo";
        if flags & open_flags::O_ACCMODE != open_flags::O_RDONLY {
            return Err(-errno::EACCES);
        }
        if flags & super::O_DIRECTORY != 0 {
            return Err(-errno::ENOTDIR);
        }
        let text = self.tree.mountinfo(|fs| (0, fs.0), &mut self.volumes)?;
        let volume = self.volumes.get_mut(proc).ok_or(-errno::ENOENT)?;
        let inode = volume.create_file(NAME, 0o444, false)?;
        let written = volume
            .write_at(inode, 0, text.as_bytes())
            .and_then(|_| volume.retain(inode));
        volume.unlink(NAME, false)?;
        written?;
        Ok(File::Regular {
            filesystem: proc,
            inode,
            offset: 0,
            flags,
            noexec: false,
        })
    }

    /// The target of `/proc/self/ns/<name>`. Two processes are in the same namespace if the text is
    /// equal. The files cannot be passed to `setns`, which is not implemented.
    pub(super) fn namespace_link(&self, name: &str) -> Option<String> {
        // The numbers of the initial namespaces are the ones Linux gives them.
        let number = |initial: u32, id: u32| {
            if id == 0 {
                initial
            } else {
                0xf000_0010_u32.wrapping_add(id)
            }
        };
        match name {
            "user" => Some(format!(
                "user:[{}]",
                number(0xefff_fffd, super::super::user::current_userns())
            )),
            "mnt" => Some(format!("mnt:[{}]", number(0xf000_0000, self.mount_ns))),
            _ => None,
        }
    }

    /// Whether process `pid` has the caller's mount tree.
    pub(super) fn shares_mounts(&self, pid: i32) -> bool {
        pid == super::super::user::current_pid()
            || self
                .suspended
                .get(&pid)
                .is_some_and(|files: &SuspendedFiles| files.mount_ns == self.mount_ns)
    }

    /// Whether a change to the metadata of `inode` through `mount` is refused as read-only.
    pub(super) fn volume_through(
        &mut self,
        filesystem: FsId,
        mount: MountId,
    ) -> Result<&mut Volume, i64> {
        // A directory descriptor from another namespace can name a mount this tree does not have.
        let writable = self
            .tree
            .spec(mount)
            .is_some_and(|spec| spec.fs == filesystem && spec.flags.bits() & ms::MS_RDONLY == 0);
        if !writable {
            return Err(-errno::EROFS);
        }
        self.volumes.get_mut(filesystem).ok_or(-errno::ENOENT)
    }

    pub(super) fn vnode_inode(vnode: &VnodeKey) -> Result<u64, i64> {
        match vnode {
            VnodeKey::Ino(inode) => Ok(*inode),
            VnodeKey::Path(_) => Err(-errno::EINVAL),
        }
    }
}

pub(in super::super) fn mount(
    source: &str,
    target: &str,
    kind: &str,
    flags: u64,
    data: &str,
) -> i64 {
    let result = with_root(|ns| {
        ns.check_mount_admin()?;
        ns.mount_call(source, target, kind, flags, data)
    });
    if result == Err(-errno::ENOSYS) {
        super::super::serial("HATOS x86 kernel: mount filesystem unsupported: ");
        super::super::serial(kind);
        super::super::serial("\r\n");
    }
    result.map_or_else(|error| error, |()| 0)
}

pub(in super::super) fn umount(path: &str, flags: u64) -> Result<(), i64> {
    with_root(|ns| {
        ns.check_mount_admin()?;
        ns.umount(path, flags)
    })
}

pub(in super::super) fn pivot_root(new_root: &str, put_old: &str) -> Result<(), i64> {
    with_root(|ns| {
        ns.check_mount_admin()?;
        ns.pivot_root(new_root, put_old)
    })
}

/// Moves the caller to a new mount namespace owned by user namespace `owner`.
pub(in super::super) fn unshare_mounts(owner: u32) -> Result<(), i64> {
    with_root(|ns| {
        let id = ns.copy_mount_namespace(owner)?;
        ns.activate(id)?;
        ns.reap_mounts();
        Ok(())
    })
}
