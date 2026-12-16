//! Live mount namespace operations shared by the Linux-ABI syscalls.

use super::PathRequest;
use super::{
    Backend, Backends, DEV_FS, DEVPTS_FS, PROC_FS, RUN_MAX_BYTES, SYS_FS, TMPFS_MAGIC, VFS,
    VfsState, backend, ext4::Ext4Volume, sd,
};
use crate::sched;
use alloc::{string::String, sync::Arc};
use kernel_core::{
    abi::{errno, mount_flags as ms},
    cred::Credentials,
    mount::{FsId, FsQuery, Loc, MountFlags, MountId, NodeKind},
    vfs::{MemFs, parse_tmpfs_size},
};

pub fn mount(
    source: &str,
    target: &PathRequest,
    fstype: &str,
    flags: u64,
    data: &str,
) -> Result<(), i64> {
    let mut guard = VFS.lock();
    let vfs = guard.as_mut().ok_or(-errno::ENOENT)?;
    vfs.reap_detached();
    let location = vfs.resolve(target, true)?;
    let restrictions = MountFlags::from_bits(flags);
    let operation = flags & (ms::MS_BIND | ms::MS_MOVE | ms::MS_REMOUNT | ms::MS_REC);
    match operation {
        n if n == ms::MS_REMOUNT || n == (ms::MS_REMOUNT | ms::MS_BIND) => {
            if let Some(Backend::Ext4(volume)) = vfs.filesystems.get(&vfs.filesystem(&location)?) {
                if flags & ms::MS_RDONLY != 0 {
                    volume.sync_checkpoint()?;
                } else if !volume.is_writable() {
                    return Err(-errno::EROFS);
                }
            }
            vfs.mounts
                .remount(mount_root(vfs, &location)?, restrictions)
        }
        ms::MS_MOVE => {
            let source = resolve_source(vfs, target, source)?;
            compatible_mountpoints(vfs, &source, &location)?;
            vfs.mounts.move_mount(mount_root(vfs, &source)?, location)
        }
        n if n == ms::MS_BIND || n == ms::MS_BIND | ms::MS_REC => {
            let source = resolve_source(vfs, target, source)?;
            compatible_mountpoints(vfs, &source, &location)?;
            vfs.mounts.bind(
                &source,
                location,
                flags & ms::MS_REC != 0,
                &mut Backends {
                    filesystems: &vfs.filesystems,
                    bootargs: &vfs.bootargs,
                },
            )?;
            for id in vfs.mounts.ids() {
                vfs.refs.entry(id).or_insert_with(|| Arc::new(()));
            }
            Ok(())
        }
        0 => {
            let (fs, backend) = match fstype {
                "proc" => (PROC_FS, Backend::Proc),
                "sysfs" => (SYS_FS, Backend::Sys),
                "devtmpfs" => (DEV_FS, Backend::Dev),
                "devpts" => (DEVPTS_FS, Backend::DevPts),
                "tmpfs" => tmpfs(vfs, data)?,
                "ext4" => {
                    let node = resolve_source(vfs, target, source)?;
                    if vfs.filesystem(&node)? != DEV_FS {
                        return Err(-errno::ENOTBLK);
                    }
                    let minor = sd::node_minor(backend::path(&node.vnode)?)
                        .filter(|minor| *minor != 0)
                        .ok_or(-errno::ENOTBLK)?;
                    vfs.require_directory(&location)?;
                    let volume =
                        Ext4Volume::mount(minor, flags & ms::MS_RDONLY != 0, data, &vfs.bootargs)?;
                    let fs = vfs.allocate_fs()?;
                    return vfs.attach(
                        location,
                        fs,
                        Backend::Ext4(volume),
                        fstype,
                        source,
                        restrictions,
                    );
                }
                _ => return Err(-errno::ENODEV),
            };
            vfs.attach(location, fs, backend, fstype, source, restrictions)
        }
        _ => Err(-errno::EINVAL),
    }
}

fn tmpfs(vfs: &mut VfsState, data: &str) -> Result<(FsId, Backend), i64> {
    let size = parse_tmpfs_size(data, RUN_MAX_BYTES).unwrap_or(RUN_MAX_BYTES);
    let fs = vfs.allocate_fs()?;
    let mut memory = MemFs::new(u64::from(fs.0), TMPFS_MAGIC, Some(size));
    if let Some(mode) = data
        .split(',')
        .find_map(|value| value.strip_prefix("mode="))
    {
        let mode = u32::from_str_radix(mode, 8).map_err(|_| -errno::EINVAL)?;
        memory.chmod(1, mode, &Credentials::root())?;
    }
    Ok((fs, Backend::Mem(memory)))
}

fn resolve_source(vfs: &VfsState, request: &PathRequest, source: &str) -> Result<Loc, i64> {
    vfs.resolve_from(request, source, true)
}

fn compatible_mountpoints(vfs: &VfsState, source: &Loc, target: &Loc) -> Result<(), i64> {
    let mut query = vfs.query();
    let from = vfs.filesystem(source)?;
    let to = vfs.filesystem(target)?;
    let from_dir = query.kind(from, &source.vnode)? == NodeKind::Directory;
    let to_dir = query.kind(to, &target.vnode)? == NodeKind::Directory;
    if from_dir != to_dir {
        return Err(-errno::ENOTDIR);
    }
    // Directory inodes have parent entries. A file inode can have several
    // names, so it alone cannot identify an ext4 file mountpoint in mountinfo.
    if !from_dir
        && [from, to]
            .into_iter()
            .any(|id| matches!(vfs.filesystems.get(&id), Some(Backend::Ext4(_))))
    {
        return Err(-errno::EOPNOTSUPP);
    }
    Ok(())
}

fn mount_root(vfs: &VfsState, path: &Loc) -> Result<MountId, i64> {
    if vfs.mounts.root_loc(path.mount).as_ref() != Some(path) {
        return Err(-errno::EINVAL);
    }
    Ok(path.mount)
}

pub fn umount2(path: &PathRequest, flags: u64) -> Result<(), i64> {
    if flags & !(ms::MNT_DETACH | ms::MNT_FORCE) != 0 {
        return Err(-errno::EINVAL);
    }
    let mut guard = VFS.lock();
    let vfs = guard.as_mut().ok_or(-errno::ENOENT)?;
    vfs.reap_detached();
    let location = vfs.resolve(path, true)?;
    let mut id = mount_root(vfs, &location)?;
    // Dot-to-dot pivot stacks the old root over the new root. Starting at the
    // cwd skips overmounts, so umount2(".") selects that attachment explicitly.
    if location == vfs.mounts.root()
        && let Some(stacked) = vfs.mounts.overmount(&location)
    {
        id = stacked;
    }
    if flags & ms::MNT_DETACH == 0
        && let Some(spec) = vfs.mounts.spec(id)
        && let Some(Backend::Ext4(volume)) = vfs.filesystems.get(&spec.fs)
    {
        volume.sync_checkpoint()?;
    }
    let refs = &vfs.refs;
    let removed = vfs.mounts.umount(id, flags & ms::MNT_DETACH != 0, |id| {
        refs.get(&id)
            .map_or(0, |lease| Arc::strong_count(lease) - 1)
    })?;
    for fs in removed {
        vfs.filesystems.remove(&fs);
    }
    vfs.reap_detached();
    Ok(())
}

pub fn pivot_root(old: &str, path: &PathRequest) -> Result<(), i64> {
    if old != "." || path.raw != "." {
        return Err(-errno::EINVAL);
    }
    let mut guard = VFS.lock();
    let vfs = guard.as_mut().ok_or(-errno::ENOENT)?;
    let old_root = vfs.mounts.root();
    let new_root = vfs.resolve(path, true)?;
    vfs.require_directory(&new_root)?;
    let id = mount_root(vfs, &new_root)?;
    let replacement = vfs.hold(new_root)?;
    vfs.mounts.pivot_dot(id)?;
    sched::replace_root_paths(&old_root, &replacement);
    // The new system owns the display and evdev queues from this point.
    crate::drivers::recovery::handoff();
    Ok(())
}

pub(super) fn mount_table(vfs: &VfsState, detailed: bool) -> Result<String, i64> {
    let mut query = vfs.query();
    if detailed {
        vfs.mounts.mountinfo(
            |fs| match vfs.filesystems.get(&fs) {
                Some(Backend::Ext4(volume)) => volume.device(),
                _ => (0, fs.0),
            },
            &mut query,
        )
    } else {
        vfs.mounts.mounts(&mut query)
    }
}
