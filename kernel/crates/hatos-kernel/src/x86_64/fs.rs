//! A single-task RAM namespace for the x86 UEFI bring-up.
#![expect(
    unsafe_code,
    reason = "The sole CPU owns its boot namespace and file descriptors"
)]

use alloc::collections::BTreeMap;
use core::cell::UnsafeCell;
use kernel_core::{
    abi::{errno, mount_flags, open_flags},
    cred::Credentials,
    mount::{FsId, FsQuery, Loc, MountFlags, MountSpec, MountTree, NodeKind, VnodeKey, walk},
    vfs::{MemFs, parse_tmpfs_size},
};

const RAM_ROOT: FsId = FsId(1);
const FIRST_MOUNT: u32 = 2;
const TMPFS_MAX_BYTES: u64 = 64 * 1024 * 1024;

struct File {
    filesystem: FsId,
    inode: u64,
    offset: usize,
}

struct Namespace {
    tree: MountTree,
    volumes: BTreeMap<FsId, MemFs>,
    files: BTreeMap<u64, File>,
    next_fs: u32,
}

fn spec(id: FsId, name: &str, flags: MountFlags) -> MountSpec {
    MountSpec {
        fs: id,
        root: VnodeKey::Ino(1),
        flags,
        fstype: name.into(),
        source: name.into(),
        super_options: if flags.bits() & mount_flags::MS_RDONLY != 0 {
            "ro"
        } else {
            "rw"
        }
        .into(),
    }
}

struct Root(UnsafeCell<Option<Namespace>>);

// SAFETY: x86 bring-up runs on one CPU, with IRQs masked in the kernel, and
// only the synchronous syscall dispatcher calls the Namespace methods.
unsafe impl Sync for Root {}

static ROOT: Root = Root(UnsafeCell::new(None));

pub(super) fn init(root: MemFs) {
    // SAFETY: Boot has exclusive access and no driver starts another CPU.
    unsafe {
        ROOT.0.get().write(Some(Namespace {
            tree: MountTree::new(spec(RAM_ROOT, "rootfs", MountFlags::default())),
            volumes: BTreeMap::from([(RAM_ROOT, root)]),
            files: BTreeMap::new(),
            next_fs: FIRST_MOUNT,
        }));
    }
}

fn with_root<T>(operation: impl FnOnce(&mut Namespace) -> Result<T, i64>) -> Result<T, i64> {
    // SAFETY: Access is sequential and operation cannot reenter the namespace.
    operation(
        unsafe { &mut *ROOT.0.get() }
            .as_mut()
            .ok_or(-errno::ENOENT)?,
    )
}

impl Namespace {
    fn lookup(&mut self, path: &str) -> Result<Loc, i64> {
        let root = self.tree.root();
        walk(&self.tree, &root, &root, path, true, &mut self.volumes)
    }

    fn mount(&mut self, target: &str, kind: &str, data: &str) -> Result<(), i64> {
        let location = self.lookup(target)?;
        let mounted = self.tree.spec(location.mount).ok_or(-errno::ENOENT)?;
        if location.vnode == mounted.root {
            return Err(-errno::EBUSY);
        }
        if self.volumes.kind(mounted.fs, &location.vnode)? != NodeKind::Directory {
            return Err(-errno::ENOTDIR);
        }
        let id = FsId(self.next_fs);
        let next_fs = self.next_fs.checked_add(1).ok_or(-errno::ENOSPC)?;
        let (magic, flags, limit) = match (kind, data) {
            ("proc", "") => (0x9fa0, mount_flags::MS_RDONLY, None),
            ("sysfs", "") => (0x6265_6572, mount_flags::MS_RDONLY, None),
            ("devtmpfs", "") => (0x0102_1994, 0, Some(TMPFS_MAX_BYTES)),
            ("tmpfs", _) => (
                0x0102_1994,
                0,
                Some(parse_tmpfs_size(data, TMPFS_MAX_BYTES).unwrap_or(TMPFS_MAX_BYTES)),
            ),
            ("proc" | "sysfs" | "devtmpfs", _) => return Err(-errno::EINVAL),
            _ => return Err(-errno::ENOSYS),
        };
        let mut volume = MemFs::new(u64::from(id.0), magic, limit);
        match kind {
            "proc" => {
                let cmdline = volume.create_file("/cmdline", 0o444, false)?;
                volume.write_at(cmdline, 0, b"hatos.target=console.target\n")?;
            }
            "sysfs" => {
                // This VM path does not enumerate drivers yet. Expose class
                // directories without claiming any devices.
                volume.mkdir_all("/class/block", 0o755)?;
                volume.mkdir_all("/class/net", 0o755)?;
            }
            "tmpfs" => {
                if let Some(mode) = data
                    .split(',')
                    .find_map(|option| option.strip_prefix("mode="))
                {
                    let mode = u32::from_str_radix(mode, 8).map_err(|_| -errno::EINVAL)?;
                    volume.chmod(1, mode, &Credentials::root())?;
                }
            }
            _ => {}
        }
        self.tree
            .attach(location, spec(id, kind, MountFlags::from_bits(flags)))?;
        self.volumes.insert(id, volume);
        self.next_fs = next_fs;
        Ok(())
    }

    fn mkdir(&mut self, path: &str, mode: u32) -> Result<(), i64> {
        let path = path.trim_end_matches('/');
        let (parent, name) = path.rsplit_once('/').unwrap_or((".", path));
        if matches!(name, "" | "." | "..") {
            return Err(-errno::EEXIST);
        }
        let location = self.lookup(if parent.is_empty() { "/" } else { parent })?;
        let mounted = self.tree.spec(location.mount).ok_or(-errno::ENOENT)?;
        if mounted.flags.bits() & mount_flags::MS_RDONLY != 0 {
            return Err(-errno::EROFS);
        }
        let volume = self.volumes.get_mut(&mounted.fs).ok_or(-errno::ENOENT)?;
        let VnodeKey::Ino(inode) = location.vnode else {
            return Err(-errno::EINVAL);
        };
        let parent = volume.node_path(inode)?;
        let path = alloc::format!("{}/{name}", parent.trim_end_matches('/'));
        volume.mkdir(&path, mode & 0o777)?;
        Ok(())
    }

    fn open(&mut self, path: &str) -> Result<u64, i64> {
        let location = self.lookup(path)?;
        let filesystem = self.tree.spec(location.mount).ok_or(-errno::ENOENT)?.fs;
        if self.volumes.kind(filesystem, &location.vnode)? != NodeKind::Regular {
            return Err(-errno::EISDIR);
        }
        let VnodeKey::Ino(inode) = location.vnode else {
            return Err(-errno::EINVAL);
        };
        let fd = (3..128)
            .find(|fd| !self.files.contains_key(fd))
            .ok_or(-errno::EMFILE)?;
        self.files.insert(
            fd,
            File {
                filesystem,
                inode,
                offset: 0,
            },
        );
        Ok(fd)
    }

    fn read(&mut self, fd: u64, output: &mut [u8]) -> Result<usize, i64> {
        let file = self.files.get_mut(&fd).ok_or(-errno::EBADF)?;
        let root = self.volumes.get(&file.filesystem).ok_or(-errno::ENOENT)?;
        let count = root.read_at(file.inode, file.offset, output)?;
        file.offset += count;
        Ok(count)
    }
}

pub(super) fn mount(source: &str, target: &str, kind: &str, flags: u64, data: &str) -> i64 {
    if source != kind || flags != 0 {
        return -errno::EINVAL;
    }
    let result = with_root(|ns| ns.mount(target, kind, data));
    if result == Err(-errno::ENOSYS) {
        super::serial("HATOS x86 kernel: mount filesystem unsupported: ");
        super::serial(kind);
        super::serial("\r\n");
    }
    result.map_or_else(|error| error, |()| 0)
}

pub(super) fn mkdir(path: &str, mode: u32) -> i64 {
    with_root(|ns| ns.mkdir(path, mode)).map_or_else(|error| error, |()| 0)
}

pub(super) fn open(path: &str, flags: u64) -> i64 {
    if flags & !u64::from(open_flags::O_CLOEXEC | 0x8000) != 0 {
        return -errno::EINVAL;
    }
    with_root(|ns| ns.open(path)).map_or_else(
        |error| error,
        |fd| i64::try_from(fd).unwrap_or(-errno::EINVAL),
    )
}

pub(super) fn read(fd: u64, output: &mut [u8]) -> i64 {
    with_root(|ns| ns.read(fd, output)).map_or_else(
        |error| error,
        |len| i64::try_from(len).unwrap_or(-errno::EINVAL),
    )
}

pub(super) fn close(fd: u64) -> i64 {
    with_root(|ns| ns.files.remove(&fd).ok_or(-errno::EBADF)).map_or_else(|error| error, |_| 0)
}
