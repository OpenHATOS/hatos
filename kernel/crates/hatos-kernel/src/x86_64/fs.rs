//! A single-task RAM namespace for the x86 UEFI bring-up.
#![expect(
    unsafe_code,
    reason = "The sole CPU owns its boot namespace and file descriptors"
)]

use alloc::collections::BTreeMap;
use core::cell::UnsafeCell;
use kernel_core::{
    abi::{errno, mount_flags, open_flags},
    mount::{FsId, FsQuery, Loc, MountFlags, MountSpec, MountTree, NodeKind, VnodeKey, walk},
    vfs::MemFs,
};

const RAM_ROOT: FsId = FsId(1);
const PROC: FsId = FsId(2);

struct File {
    filesystem: FsId,
    inode: u64,
    offset: usize,
}

struct Namespace {
    tree: MountTree,
    volumes: BTreeMap<FsId, MemFs>,
    files: BTreeMap<u64, File>,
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

    fn mount_proc(&mut self, target: &str) -> Result<(), i64> {
        if self.volumes.contains_key(&PROC) {
            return Err(-errno::EBUSY);
        }
        let location = self.lookup(target)?;
        let mounted = self.tree.spec(location.mount).ok_or(-errno::ENOENT)?.fs;
        if self.volumes.kind(mounted, &location.vnode)? != NodeKind::Directory {
            return Err(-errno::ENOTDIR);
        }
        let mut proc = MemFs::new(u64::from(PROC.0), 0x9fa0, None);
        let cmdline = proc.create_file("/cmdline", 0o444, false)?;
        proc.write_at(cmdline, 0, b"hatos.target=console.target\n")?;
        self.tree.attach(
            location,
            spec(PROC, "proc", MountFlags::from_bits(mount_flags::MS_RDONLY)),
        )?;
        self.volumes.insert(PROC, proc);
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

pub(super) fn mount(source: &str, target: &str, kind: &str, flags: u64, data: u64) -> i64 {
    if source != "proc" || kind != "proc" {
        super::serial("HATOS x86 kernel: mount filesystem unsupported: ");
        super::serial(kind);
        super::serial("\r\n");
        return -errno::ENOSYS;
    }
    if flags != 0 || data != 0 {
        return -errno::EINVAL;
    }
    with_root(|ns| ns.mount_proc(target)).map_or_else(|error| error, |()| 0)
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
