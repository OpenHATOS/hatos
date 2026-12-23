//! Mounted Virtual Filesystem (`/`, `/run` bounded `tmpfs`, `/proc`, `/sys`, `/dev`, `/dev/pts`)
//! and per-process file descriptor table.

use crate::{
    drivers,
    ipc::{self, EpollInstance, EventFd, Pipe, PtyPair, UnixSocket},
    net::InetSocket,
    sched,
    sync::{IrqSpinLock, SpinLock},
};
use alloc::{
    collections::{BTreeMap, BTreeSet},
    string::{String, ToString},
    sync::Arc,
    vec::Vec,
};
use core::sync::atomic::{AtomicU64, Ordering};
use kernel_core::{
    abi::{Stat, StatFs, d_type, errno, file_mode, mount_flags as ms, open_flags, poll, seek},
    mount::{
        FsId, FsQuery, Loc, MountFlags, MountId, MountSpec, MountTree, NodeKind, VnodeKey, walk,
    },
    vfs::{DirEntry, InodeId, InodeKind, MemFs},
};

mod backend;
mod dev;
mod ext4;
mod proc;
mod sd;
mod sys;
mod update;

use backend::{Backend, Backends};

const TMPFS_MAGIC: u64 = 0x0102_1994;
const ROOTFS_MAGIC: u64 = 0x8584_58f6;
const PROC_MAGIC: u64 = 0x9fa0;
const SYSFS_MAGIC: u64 = 0x6265_6572;
const RUN_MAX_BYTES: u64 = 64 * 1024 * 1024;

const ROOT_FS: FsId = FsId(1);
const PROC_FS: FsId = FsId(3);
const SYS_FS: FsId = FsId(4);
const DEV_FS: FsId = FsId(5);
const DEVPTS_FS: FsId = FsId(6);
const DATA_FS: FsId = FsId(7);

struct VfsState {
    filesystems: BTreeMap<FsId, Backend>,
    mounts: MountTree,
    refs: BTreeMap<MountId, Arc<()>>,
    next_fs: u32,
    bootargs: String,
}

impl VfsState {
    fn new(root: MemFs, bootargs: &str) -> Self {
        Self {
            filesystems: BTreeMap::from([(ROOT_FS, Backend::Mem(root))]),
            mounts: MountTree::new(MountSpec {
                fs: ROOT_FS,
                root: VnodeKey::Ino(1),
                flags: MountFlags::default(),
                fstype: "rootfs".into(),
                source: "rootfs".into(),
                super_options: "rw".into(),
            }),
            refs: BTreeMap::from([(MountId(1), Arc::new(()))]),
            next_fs: DATA_FS.0 + 1,
            bootargs: bootargs.into(),
        }
    }

    fn query(&self) -> Backends<'_> {
        Backends {
            filesystems: &self.filesystems,
            bootargs: &self.bootargs,
        }
    }

    fn resolve(&self, path: &PathRequest, follow: bool) -> Result<Loc, i64> {
        self.resolve_from(path, &path.raw, follow)
    }

    fn resolve_from(&self, request: &PathRequest, path: &str, follow: bool) -> Result<Loc, i64> {
        let namespace_root = self.mounts.root();
        let root = request
            .root
            .as_ref()
            .map_or(&namespace_root, |path| &path.location);
        let cwd = request.cwd.as_ref().map_or(root, |path| &path.location);
        walk(&self.mounts, root, cwd, path, follow, &mut self.query())
    }

    fn filesystem(&self, location: &Loc) -> Result<FsId, i64> {
        self.mounts
            .spec(location.mount)
            .map(|spec| spec.fs)
            .ok_or(-errno::ENOENT)
    }

    fn entry(&self, request: &PathRequest) -> Result<(Loc, FsId, String), i64> {
        let trimmed = request.raw.trim_end_matches('/');
        let (parent, name) = match trimmed.rsplit_once('/') {
            Some(("", name)) => ("/", name),
            Some(pair) => pair,
            None => (".", trimmed),
        };
        if matches!(name, "" | "." | "..") {
            return Err(-errno::EINVAL);
        }
        let directory = self.resolve_from(request, parent, true)?;
        self.require_writable(directory.mount)?;
        let fs = self.filesystem(&directory)?;
        let mut query = self.query();
        if query.kind(fs, &directory.vnode)? != NodeKind::Directory {
            return Err(-errno::ENOTDIR);
        }
        if let Ok(vnode) = query.lookup(fs, &directory.vnode, name)
            && self
                .mounts
                .overmount(&Loc {
                    mount: directory.mount,
                    vnode,
                })
                .is_some()
        {
            return Err(-errno::EBUSY);
        }
        if matches!(self.filesystems.get(&fs), Some(Backend::Ext4(_))) {
            return Ok((directory, fs, name.into()));
        }
        let parent_path = query.path(fs, &directory.vnode)?;
        Ok((directory, fs, backend::child_path(&parent_path, name)))
    }

    fn memfs_mut(&mut self, fs: FsId) -> Option<&mut MemFs> {
        match self.filesystems.get_mut(&fs)? {
            Backend::Mem(fs) => Some(fs),
            _ => None,
        }
    }

    fn memfs(&self, fs: FsId) -> Option<&MemFs> {
        match self.filesystems.get(&fs)? {
            Backend::Mem(fs) => Some(fs),
            _ => None,
        }
    }

    fn hold(&self, location: Loc) -> Result<PathRef, i64> {
        let lease = self
            .refs
            .get(&location.mount)
            .ok_or(-errno::ENOENT)?
            .clone();
        Ok(PathRef { location, lease })
    }

    fn reap_detached(&mut self) {
        for (&id, lease) in &self.refs {
            if Arc::strong_count(lease) == 1
                && let Some(fs) = self.mounts.release_detached(id)
            {
                self.filesystems.remove(&fs);
            }
        }
        self.refs.retain(|id, _| self.mounts.spec(*id).is_some());
    }

    fn require_directory(&self, location: &Loc) -> Result<(), i64> {
        if self
            .query()
            .kind(self.filesystem(location)?, &location.vnode)?
            != NodeKind::Directory
        {
            return Err(-errno::ENOTDIR);
        }
        Ok(())
    }

    fn require_writable(&self, mount: MountId) -> Result<(), i64> {
        let flags = self.mounts.spec(mount).ok_or(-errno::ENOENT)?.flags;
        if flags.bits() & ms::MS_RDONLY != 0 {
            return Err(-errno::EROFS);
        }
        Ok(())
    }

    fn allocate_fs(&mut self) -> Result<FsId, i64> {
        let fs = FsId(self.next_fs);
        self.next_fs = self.next_fs.checked_add(1).ok_or(-errno::ENOSPC)?;
        Ok(fs)
    }

    fn attach(
        &mut self,
        location: Loc,
        fs: FsId,
        backend: Backend,
        fstype: &str,
        source: &str,
        mut flags: MountFlags,
    ) -> Result<(), i64> {
        self.require_directory(&location)?;
        let (root, super_options) = match &backend {
            Backend::Mem(_) => (VnodeKey::Ino(1), "rw"),
            Backend::Ext4(volume) => {
                let mode = if volume.is_writable() {
                    "rw"
                } else {
                    flags = MountFlags::from_bits(flags.bits() | ms::MS_RDONLY);
                    "ro"
                };
                (VnodeKey::Ino(u64::from(kernel_core::ext4::ROOT_INO)), mode)
            }
            _ => (VnodeKey::Path("/".into()), "rw"),
        };
        let id = self.mounts.attach(
            location,
            MountSpec {
                fs,
                root,
                flags,
                fstype: fstype.into(),
                source: if source.is_empty() { fstype } else { source }.into(),
                super_options: super_options.into(),
            },
        )?;
        self.refs.insert(id, Arc::new(()));
        self.filesystems.entry(fs).or_insert(backend);
        Ok(())
    }
}

static VFS: IrqSpinLock<Option<VfsState>> = IrqSpinLock::new(None);

/// Unpack the embedded CPIO initramfs into the root RAM filesystem and record `bootargs`.
/// # Panics
/// Panics if the embedded CPIO archive is corrupted.
pub fn init(initramfs: &[u8], bootargs: &str, prepared: Option<(MemFs, usize)>) -> usize {
    let (mut root, count) = if let Some(prepared) = prepared {
        prepared
    } else {
        let mut root = MemFs::new(1, ROOTFS_MAGIC, None);
        let count = if initramfs.is_empty() {
            0
        } else {
            root.unpack_cpio(initramfs)
                .expect("embedded initramfs CPIO must be valid")
        };
        (root, count)
    };
    let _ = root.mkdir("/data", 0o755);
    sd::note_cmdline(bootargs);
    *VFS.lock() = Some(VfsState::new(root, bootargs));
    count
}

/// Register the SD volume detected by the legacy probe, if present.
pub fn register_legacy_data() {
    if let Some(fstype) = drivers::sdhost::mounted_fstype()
        && let Some(vfs) = VFS.lock().as_mut()
        && let Err(error) = vfs
            .resolve(&PathRequest::absolute("/data"), true)
            .and_then(|target| {
                vfs.attach(
                    target,
                    DATA_FS,
                    Backend::LegacyData,
                    fstype,
                    "",
                    MountFlags::default(),
                )
            })
    {
        crate::kprintln!("vfs: cannot mount legacy storage at /data: {error}");
    }
}

/// Read an entire file using mount-aware resolution, for exec and firmware loading.
/// # Errors
/// Returns `-ENOENT` or `-EISDIR`.
pub fn read_file_bytes(abs_path: &str) -> Result<Vec<u8>, i64> {
    read_backing_file(&PathRequest::absolute(abs_path), false).map(|(bytes, _)| bytes)
}

pub fn read_exec(path: &PathRequest) -> Result<(Vec<u8>, String), i64> {
    read_backing_file(path, true)
}

fn read_backing_file(path: &PathRequest, executable: bool) -> Result<(Vec<u8>, String), i64> {
    let guard = VFS.lock();
    let vfs = guard.as_ref().ok_or(-errno::ENOENT)?;
    let node = vfs.resolve(path, true)?;
    if executable
        && vfs
            .mounts
            .spec(node.mount)
            .ok_or(-errno::ENOENT)?
            .flags
            .bits()
            & ms::MS_NOEXEC
            != 0
    {
        return Err(-errno::EACCES);
    }
    let fs = vfs.filesystem(&node)?;
    if let Some(Backend::Ext4(volume)) = vfs.filesystems.get(&fs) {
        let volume = Arc::clone(volume);
        let ino = ext4::node_id(&node.vnode)?;
        // ext4 file inodes can have several hardlink names. Retain the name
        // the caller supplied, relative to its working directory if needed.
        let name = if path.raw.starts_with('/') {
            path.raw.clone()
        } else {
            let directory = path.cwd.as_ref().map_or_else(
                || Ok(String::from("/")),
                |cwd| vfs.mounts.path_of(&cwd.location, &mut vfs.query()),
            )?;
            backend::child_path(&directory, &path.raw)
        };
        drop(guard);
        return Ok((volume.read_exec(ino, executable)?, name));
    }
    let fs = vfs.memfs(fs).ok_or(-errno::ENOENT)?;
    let inode = fs
        .inode(backend::inode(&node.vnode)?)
        .ok_or(-errno::ENOENT)?;
    match &inode.kind {
        InodeKind::File(data) => Ok((data.to_vec(), vfs.mounts.path_of(&node, &mut vfs.query())?)),
        _ => Err(-errno::EISDIR),
    }
}

mod namespace;

pub use namespace::{mount, pivot_root, umount2};

/// Backing storage identity for an open directory descriptor.
#[derive(Clone)]
pub enum DirBacking {
    MemFs(FsId, InodeId),
    Data,
    Ext4(Arc<ext4::Ext4Volume>, u32),
    Synthetic,
}

/// Underlying open object referenced by a file descriptor.
pub enum FileObject {
    Console,
    Null,
    Tty1,
    Framebuffer {
        offset: usize,
    },
    Audio,
    HdmiAudio,
    UsbAudio,
    Wifi,
    BtHci,
    Video,
    Camera,
    V3d,
    UsbBlock {
        offset: usize,
    },
    SdBlock {
        minor: u8,
        offset: usize,
        /// Exclusive claim held by a writable (inactive root slot) open.
        claim: Option<drivers::sdhost::ClaimedPartition>,
    },
    /// `/dev/watchdog`: the update confirmation window.
    Watchdog {
        offset: usize,
    },
    /// `/dev/hatos-bootenv`: the two raw boot-environment copies.
    BootEnv {
        offset: usize,
    },
    GpioChip,
    I2c {
        addr: u16,
    },
    Spi {
        mode: u8,
        speed_hz: u32,
        bits: u8,
    },
    Evdev {
        index: u8,
    },
    MemFile {
        mount: FsId,
        ino: InodeId,
        offset: usize,
    },
    FatFile {
        rel_path: String,
        handle: Option<drivers::sdhost::LegacyFileId>,
        offset: usize,
    },
    Ext4File {
        volume: Arc<ext4::Ext4Volume>,
        ino: u32,
        offset: usize,
    },
    SyntheticFile {
        data: Vec<u8>,
        offset: usize,
        stat: Stat,
    },
    Dir {
        entries: Vec<DirEntry>,
        index: usize,
        stat: Stat,
        location: Loc,
        backing: DirBacking,
    },
    PipeRead(Arc<IrqSpinLock<Pipe>>),
    PipeWrite(Arc<IrqSpinLock<Pipe>>),
    UnixSocket(Arc<IrqSpinLock<UnixSocket>>),
    InetSocket(Arc<SpinLock<InetSocket>>),
    EventFd(Arc<IrqSpinLock<EventFd>>),
    Epoll(Arc<SpinLock<EpollInstance>>),
    PtyMaster(Arc<IrqSpinLock<PtyPair>>),
    PtySlave(Arc<IrqSpinLock<PtyPair>>),
}

impl Drop for FileObject {
    fn drop(&mut self) {
        match self {
            Self::MemFile { mount, ino, .. }
            | Self::Dir {
                backing: DirBacking::MemFs(mount, ino),
                ..
            } => {
                if let Some(vfs) = VFS.lock().as_mut()
                    && let Some(fs) = vfs.memfs_mut(*mount)
                {
                    fs.release(*ino);
                }
            }
            Self::PipeRead(pipe) => {
                let mut g = pipe.lock();
                g.readers = g.readers.saturating_sub(1);
            }
            Self::PipeWrite(pipe) => {
                let mut g = pipe.lock();
                g.writers = g.writers.saturating_sub(1);
            }
            Self::UnixSocket(sock) => {
                if Arc::strong_count(sock) == 1 {
                    sock.lock().close_endpoint();
                }
            }
            Self::PtyMaster(pty) => {
                let idx = {
                    let mut g = pty.lock();
                    g.master_open = false;
                    g.index
                };
                ipc::pty::cleanup_if_dead(idx);
            }
            Self::PtySlave(pty) => {
                let idx = {
                    let mut g = pty.lock();
                    g.slave_opens = g.slave_opens.saturating_sub(1);
                    g.index
                };
                ipc::pty::cleanup_if_dead(idx);
            }
            Self::Video => {
                drivers::mmal::close_session();
            }
            Self::Ext4File { volume, ino, .. }
            | Self::Dir {
                backing: DirBacking::Ext4(volume, ino),
                ..
            } => volume.release(*ino),
            Self::Console
            | Self::Null
            | Self::Tty1
            | Self::Framebuffer { .. }
            | Self::Audio
            | Self::HdmiAudio
            | Self::UsbAudio
            | Self::Wifi
            | Self::BtHci
            | Self::Camera
            | Self::V3d
            | Self::UsbBlock { .. }
            | Self::SdBlock { .. }
            | Self::Watchdog { .. }
            | Self::BootEnv { .. }
            | Self::GpioChip
            | Self::I2c { .. }
            | Self::Spi { .. }
            | Self::Evdev { .. }
            | Self::SyntheticFile { .. }
            | Self::FatFile { .. }
            | Self::Dir { .. }
            | Self::InetSocket(_)
            | Self::EventFd(_)
            | Self::Epoll(_) => {}
        }
    }
}

static NEXT_OFD_ID: AtomicU64 = AtomicU64::new(1);
pub static LOCK_TABLE: IrqSpinLock<kernel_core::lock::LockTable> =
    IrqSpinLock::new(kernel_core::lock::LockTable::new());

/// Shared open file description (duplicated across `dup`/`fork`).
pub struct OpenFile {
    pub ofd_id: u64,
    pub object: IrqSpinLock<FileObject>,
    pub status_flags: IrqSpinLock<kernel_core::vfs::OpenFlags>,
    /// Readiness activity counter that resets `EPOLLET` latches.
    pub io_seq: AtomicU64,
    mount: Option<(MountId, Arc<()>)>,
}

impl Drop for OpenFile {
    fn drop(&mut self) {
        release_ofd_locks(self.ofd_id);
    }
}

impl OpenFile {
    #[must_use]
    pub fn new(object: FileObject, status_flags: u32) -> Arc<Self> {
        Arc::new(Self {
            ofd_id: NEXT_OFD_ID.fetch_add(1, Ordering::Relaxed),
            object: IrqSpinLock::new(object),
            status_flags: IrqSpinLock::new(kernel_core::vfs::OpenFlags::new(status_flags)),
            io_seq: AtomicU64::new(0),
            mount: None,
        })
    }

    #[must_use]
    pub fn access_mode(&self) -> u32 {
        self.status_flags.lock().get() & open_flags::O_ACCMODE
    }

    fn require_writable(&self, vfs: &VfsState) -> Result<(), i64> {
        if let Some((mount, _)) = &self.mount {
            vfs.require_writable(*mount)?;
        }
        Ok(())
    }

    fn require_backing_writable(&self) -> Result<(), i64> {
        let guard = VFS.lock();
        self.require_writable(guard.as_ref().ok_or(-errno::ENOENT)?)
    }

    #[must_use]
    pub fn is_nonblocking(&self) -> bool {
        (self.status_flags.lock().get() & open_flags::O_NONBLOCK) != 0
    }

    #[must_use]
    pub fn is_path_only(&self) -> bool {
        self.status_flags.lock().get() & open_flags::O_PATH != 0
    }

    /// Record I/O activity that changes edge-triggered `epoll` readiness.
    ///
    /// Edge-triggered watches compare this sequence with their last delivered
    /// state, so every operation that can raise or consume readiness must
    /// advance it even when readiness never drops to zero between events.
    pub fn bump_io_seq(&self) {
        self.io_seq.fetch_add(1, Ordering::Relaxed);
    }

    /// Preserve the write result and record write activity for edge-triggered `epoll`.
    ///
    /// # Errors
    /// Returns the original write error, if any.
    pub fn record_write_result(&self, result: Result<usize, i64>) -> Result<usize, i64> {
        if result.is_ok() || result == Err(-errno::EAGAIN) {
            self.bump_io_seq();
        }
        result
    }
}

/// One entry in a process's file descriptor table.
#[derive(Clone)]
pub struct FdEntry {
    pub file: Arc<OpenFile>,
    pub cloexec: bool,
}

/// Per-process open file descriptor table.
#[derive(Clone)]
pub struct FdTable {
    entries: BTreeMap<i32, FdEntry>,
    reserved: BTreeSet<i32>,
}

impl FdTable {
    /// Create the initial FD table with `0`, `1`, `2` connected to the PL011 serial console.
    #[must_use]
    pub fn with_stdio() -> Self {
        let mut entries = BTreeMap::new();
        let console = OpenFile::new(FileObject::Console, open_flags::O_RDWR);
        for fd in 0..=2 {
            entries.insert(
                fd,
                FdEntry {
                    file: console.clone(),
                    cloexec: false,
                },
            );
        }
        Self {
            entries,
            reserved: BTreeSet::new(),
        }
    }

    /// Reserve an open descriptor before performing filesystem side effects, respecting `RLIMIT_NOFILE`.
    pub fn reserve_open(&mut self) -> Option<i32> {
        let max_hard = i32::try_from(kernel_core::resource::DEFAULT_NOFILE_HARD).unwrap_or(4096);
        let limit = i32::try_from(
            crate::sched::current_rlimit(kernel_core::abi::rlimit::RLIMIT_NOFILE).rlim_cur,
        )
        .unwrap_or(max_hard)
        .min(max_hard);
        let fd =
            (0..limit).find(|fd| !self.entries.contains_key(fd) && !self.reserved.contains(fd))?;
        self.reserved.insert(fd);
        Some(fd)
    }

    pub fn release_open(&mut self, fd: i32) {
        self.reserved.remove(&fd);
    }

    pub fn install_open(&mut self, fd: i32, file: Arc<OpenFile>, cloexec: bool) {
        assert!(self.reserved.remove(&fd));
        self.entries.insert(fd, FdEntry { file, cloexec });
    }

    pub fn is_reserved(&self, fd: i32) -> bool {
        self.reserved.contains(&fd)
    }

    /// Allocate the lowest unused descriptor >= `min_fd` within `max_fds` (`RLIMIT_NOFILE`).
    pub fn try_insert_from(
        &mut self,
        min_fd: i32,
        max_fds: u64,
        file: Arc<OpenFile>,
        cloexec: bool,
    ) -> Option<i32> {
        let mut fd = min_fd.max(0);
        while u64::from(fd.cast_unsigned()) < max_fds {
            if !self.entries.contains_key(&fd) && !self.reserved.contains(&fd) {
                self.entries.insert(fd, FdEntry { file, cloexec });
                return Some(fd);
            }
            fd = fd.checked_add(1)?;
        }
        None
    }

    /// Install `file` at exact descriptor `fd`, returning any previous descriptor there.
    pub fn insert_at(
        &mut self,
        fd: i32,
        file: Arc<OpenFile>,
        cloexec: bool,
    ) -> Option<Arc<OpenFile>> {
        self.entries
            .insert(fd, FdEntry { file, cloexec })
            .map(|e| e.file)
    }

    #[must_use]
    pub fn get(&self, fd: i32) -> Option<FdEntry> {
        self.entries.get(&fd).cloned()
    }

    pub fn set_cloexec(&mut self, fd: i32, cloexec: bool) -> Result<(), i64> {
        let entry = self.entries.get_mut(&fd).ok_or(-errno::EBADF)?;
        entry.cloexec = cloexec;
        Ok(())
    }

    pub fn close(&mut self, fd: i32) -> Result<Arc<OpenFile>, i64> {
        self.entries
            .remove(&fd)
            .map(|e| e.file)
            .ok_or(-errno::EBADF)
    }

    /// Close all open descriptors (used on process exit).
    pub fn clear(&mut self) {
        self.entries.clear();
    }

    /// Close all descriptors marked `FD_CLOEXEC` during `execve`.
    pub fn close_cloexec(&mut self) {
        self.entries.retain(|_, entry| !entry.cloexec);
    }

    /// Clone table for `fork()`. Shared `Arc<OpenFile>` handles naturally track open-file-description lifetime.
    #[must_use]
    pub fn fork_clone(&self) -> Self {
        Self {
            entries: self.entries.clone(),
            reserved: BTreeSet::new(),
        }
    }
}

/// A vnode location with a reference that keeps its mount and backend alive.
#[derive(Clone)]
pub struct PathRef {
    pub location: Loc,
    lease: Arc<()>,
}

/// A path together with the root and working directory used to interpret it.
pub struct PathRequest {
    pub root: Option<PathRef>,
    pub cwd: Option<PathRef>,
    pub raw: String,
}

impl PathRequest {
    pub fn absolute(raw: &str) -> Self {
        Self {
            root: None,
            cwd: None,
            raw: raw.into(),
        }
    }
}

pub fn root_location() -> Result<PathRef, i64> {
    let guard = VFS.lock();
    let vfs = guard.as_ref().ok_or(-errno::ENOENT)?;
    vfs.hold(vfs.mounts.root())
}

pub fn reap_mounts() {
    if let Some(vfs) = VFS.lock().as_mut() {
        vfs.reap_detached();
    }
}

pub fn path_of(path: &PathRef) -> Result<String, i64> {
    let guard = VFS.lock();
    let vfs = guard.as_ref().ok_or(-errno::ENOENT)?;
    vfs.mounts.path_of(&path.location, &mut vfs.query())
}

pub fn directory_location(path: &PathRequest) -> Result<PathRef, i64> {
    let guard = VFS.lock();
    let vfs = guard.as_ref().ok_or(-errno::ENOENT)?;
    let location = vfs.resolve(path, true)?;
    if vfs
        .query()
        .kind(vfs.filesystem(&location)?, &location.vnode)?
        != NodeKind::Directory
    {
        return Err(-errno::ENOTDIR);
    }
    vfs.hold(location)
}

pub fn fd_directory(fds: &FdTable, dirfd: i32) -> Result<PathRef, i64> {
    let entry = fds.get(dirfd).ok_or(-errno::EBADF)?;
    let object = entry.file.object.lock();
    match &*object {
        FileObject::Dir { location, .. } => {
            let (_, lease) = entry.file.mount.as_ref().ok_or(-errno::ENOENT)?;
            Ok(PathRef {
                location: location.clone(),
                lease: lease.clone(),
            })
        }
        _ => Err(-errno::ENOTDIR),
    }
}

/// Open a file, directory, or device by walking the requested path.
///
/// # Errors
/// Returns negated Linux errno on failure.
pub fn open_path(path: &PathRequest, flags: u32, mode: u32) -> Result<Arc<OpenFile>, i64> {
    let flags = if flags & open_flags::O_PATH == 0 {
        flags
    } else {
        flags & (open_flags::O_PATH | open_flags::O_DIRECTORY | open_flags::O_CLOEXEC)
    };
    let create = flags & open_flags::O_CREAT != 0;
    let exclusive = create && flags & open_flags::O_EXCL != 0;
    let mut guard = VFS.lock();
    let vfs = guard.as_mut().ok_or(-errno::ENOENT)?;
    vfs.reap_detached();
    let location = match vfs.resolve(path, !exclusive) {
        Ok(node) => node,
        Err(err) if err == -errno::ENOENT && create && !path.raw.ends_with('/') => {
            let (parent, fs, sub) = vfs.entry(path)?;
            if fs == DATA_FS {
                let location = Loc {
                    mount: parent.mount,
                    vnode: VnodeKey::Path(sub.clone()),
                };
                let held = vfs.hold(location)?;
                drop(guard);
                let file = open_data(&sub, &held.location, flags)?;
                return Ok(hold_open(file, held));
            }
            return create_open_file(vfs, &parent, fs, &sub, flags, mode);
        }
        Err(err) => return Err(err),
    };
    let fs = vfs.filesystem(&location)?;
    let held = vfs.hold(location.clone())?;
    if flags & (open_flags::O_ACCMODE | open_flags::O_TRUNC) != 0 {
        vfs.require_writable(location.mount)?;
    }
    if let Some(Backend::Ext4(volume)) = vfs.filesystems.get(&fs) {
        if exclusive {
            return Err(-errno::EEXIST);
        }
        let volume = Arc::clone(volume);
        drop(guard);
        return Ok(hold_open(volume.open(&location, flags)?, held));
    }
    if let Some(memory) = vfs.memfs_mut(fs) {
        if exclusive {
            return Err(-errno::EEXIST);
        }
        let ino = backend::inode(&location.vnode)?;
        if memory
            .inode(ino)
            .is_some_and(|i| matches!(i.kind, InodeKind::Fifo))
            && (flags & open_flags::O_PATH) == 0
        {
            if (flags & open_flags::O_DIRECTORY) != 0 {
                return Err(-errno::ENOTDIR);
            }
            drop(guard);
            return Ok(hold_open(open_fifo((fs, ino), flags)?, held));
        }
        let file = open_mem(memory, fs, ino, &location, flags)?;
        return Ok(hold_open(file, held));
    }
    let sub = backend::path(&location.vnode)?;
    if fs == DATA_FS || is_live_device(fs, sub) {
        drop(guard);
        if fs == DATA_FS {
            return Ok(hold_open(open_data(sub, &location, flags)?, held));
        }
        return Ok(hold_open(open_live_device(fs, sub, flags)?, held));
    }

    let file = match fs {
        PROC_FS if let Some(detailed) = proc::mount_table_kind(sub) => {
            let data = namespace::mount_table(vfs, detailed)?.into_bytes();
            let stat = mount_table_stat(data.len());
            Ok(OpenFile::new(
                FileObject::SyntheticFile {
                    data,
                    offset: 0,
                    stat,
                },
                flags,
            ))
        }
        PROC_FS => proc::open(&vfs.bootargs, sub, &location, flags),
        SYS_FS if sd::is_sys_path(sub) => sd::open_sys(sub, &location, flags),
        SYS_FS => sys::open(sub, &location, flags),
        DEV_FS => dev::open(
            sub,
            &location,
            flags,
            vfs.filesystems.contains_key(&DEVPTS_FS),
        ),
        DEVPTS_FS => dev::open(&dev::pts_path(sub), &location, flags, true),
        _ => Err(-errno::ENOENT),
    }?;
    Ok(hold_open(file, held))
}

fn create_open_file(
    vfs: &mut VfsState,
    parent: &Loc,
    fs: FsId,
    sub: &str,
    flags: u32,
    mode: u32,
) -> Result<Arc<OpenFile>, i64> {
    let lease = vfs.hold(parent.clone())?.lease;
    if let Some(Backend::Ext4(volume)) = vfs.filesystems.get(&fs) {
        let (file, location) =
            volume.create_file(parent, sub, flags, mode & !sched::current_umask())?;
        return Ok(hold_open(file, PathRef { location, lease }));
    }
    let memory = vfs.memfs_mut(fs).ok_or(-errno::ENOENT)?;
    let id = memory.create_file(sub, mode & 0o777 & !sched::current_umask(), false)?;
    let cred = sched::current_cred();
    memory.set_created_owner(id, cred.euid, cred.egid);
    let location = Loc {
        mount: parent.mount,
        vnode: VnodeKey::Ino(id),
    };
    let file = open_mem(memory, fs, id, &location, flags)?;
    Ok(hold_open(file, PathRef { location, lease }))
}

fn hold_open(mut file: Arc<OpenFile>, path: PathRef) -> Arc<OpenFile> {
    // The backend has constructed a new description that has not reached an fd table.
    Arc::get_mut(&mut file)
        .expect("new open file description")
        .mount = Some((path.location.mount, path.lease));
    file
}

fn is_live_device(fs: FsId, sub: &str) -> bool {
    (fs == PROC_FS
        && (matches!(sub, "/self/stat" | "/wifi" | "/vchiq" | "/video")
            || proc::is_owner_maps(sub)))
        || (fs == DEV_FS && sub == "/video0")
}

fn open_live_device(fs: FsId, sub: &str, flags: u32) -> Result<Arc<OpenFile>, i64> {
    if fs == PROC_FS && proc::is_owner_maps(sub) {
        let data = sched::current_vm().map_or_default(|vm| vm.lock().format_maps().into_bytes());
        let stat = synthetic_stat(27, 3, file_mode::S_IFREG | 0o444, data.len());
        return Ok(OpenFile::new(
            FileObject::SyntheticFile {
                data,
                offset: 0,
                stat,
            },
            flags,
        ));
    }
    if fs == PROC_FS && sub == "/self/stat" {
        let data = sched::current_proc_stat().into_bytes();
        let stat = synthetic_stat(11, 3, file_mode::S_IFREG | 0o444, data.len());
        return Ok(OpenFile::new(
            FileObject::SyntheticFile {
                data,
                offset: 0,
                stat,
            },
            flags,
        ));
    }
    if fs == PROC_FS && sub == "/wifi" {
        let data = drivers::cyw43::status_text().into_bytes();
        let stat = synthetic_stat(13, 3, file_mode::S_IFREG | 0o444, data.len());
        return Ok(OpenFile::new(
            FileObject::SyntheticFile {
                data,
                offset: 0,
                stat,
            },
            flags,
        ));
    }
    if fs == PROC_FS && sub == "/vchiq" {
        let data = drivers::vchiq::proc_status().into_bytes();
        let stat = synthetic_stat(14, 3, file_mode::S_IFREG | 0o444, data.len());
        return Ok(OpenFile::new(
            FileObject::SyntheticFile {
                data,
                offset: 0,
                stat,
            },
            flags,
        ));
    }
    if fs == PROC_FS && sub == "/video" {
        let data = drivers::mmal::proc_status().into_bytes();
        let stat = synthetic_stat(15, 3, file_mode::S_IFREG | 0o444, data.len());
        return Ok(OpenFile::new(
            FileObject::SyntheticFile {
                data,
                offset: 0,
                stat,
            },
            flags,
        ));
    }
    if fs == DEV_FS && sub == "/video0" {
        if !drivers::mmal::is_ready() {
            return Err(-errno::ENOENT);
        }
        drivers::mmal::open_session().map_err(|e| {
            if e.contains("busy") {
                -errno::EBUSY
            } else {
                -errno::EIO
            }
        })?;
        return Ok(OpenFile::new(FileObject::Video, flags));
    }
    Err(-errno::ENOENT)
}

fn open_mem(
    fs: &mut MemFs,
    mount: FsId,
    ino: InodeId,
    location: &Loc,
    flags: u32,
) -> Result<Arc<OpenFile>, i64> {
    let trunc = flags & open_flags::O_TRUNC != 0;
    let want_dir = flags & open_flags::O_DIRECTORY != 0;
    let stat = fs.stat(ino)?;
    let cred = sched::current_cred();
    if cred.euid != 0 {
        let acc = flags & open_flags::O_ACCMODE;
        let want_read = acc == open_flags::O_RDONLY || acc == open_flags::O_RDWR;
        let want_write = acc == open_flags::O_WRONLY || acc == open_flags::O_RDWR || trunc;
        if !cred.can_access(
            stat.st_uid,
            stat.st_gid,
            stat.st_mode,
            want_read,
            want_write,
            false,
        ) {
            return Err(-errno::EACCES);
        }
    }
    let kind_is_dir = matches!(fs.inode(ino).map(|i| &i.kind), Some(InodeKind::Dir(_)));
    if want_dir && !kind_is_dir {
        return Err(-errno::ENOTDIR);
    }
    if kind_is_dir {
        let entries = fs.readdir(ino)?;
        fs.retain(ino);
        return Ok(OpenFile::new(
            FileObject::Dir {
                entries,
                index: 0,
                stat,
                location: location.clone(),
                backing: DirBacking::MemFs(mount, ino),
            },
            flags,
        ));
    }
    if let Some(InodeKind::CharDev { major, minor }) = fs.inode(ino).map(|i| &i.kind) {
        return match (*major, *minor) {
            (5, 1) => Ok(OpenFile::new(FileObject::Console, flags)),
            (1, 3) => Ok(OpenFile::new(FileObject::Null, flags)),
            _ => Err(-errno::ENOENT),
        };
    }
    if (stat.st_mode & file_mode::S_IFMT) == file_mode::S_IFIFO && (flags & open_flags::O_PATH) == 0
    {
        return open_fifo((DATA_FS, stat.st_ino), flags);
    }
    if trunc {
        fs.truncate(ino, 0)?;
    }
    let offset = if (flags & open_flags::O_APPEND) != 0 {
        usize::try_from(fs.stat(ino)?.st_size.max(0)).unwrap_or(0)
    } else {
        0
    };
    fs.retain(ino);
    Ok(OpenFile::new(
        FileObject::MemFile { mount, ino, offset },
        flags,
    ))
}

fn open_data(rel_path: &str, location: &Loc, flags: u32) -> Result<Arc<OpenFile>, i64> {
    let create = (flags & open_flags::O_CREAT) != 0;
    let excl = (flags & open_flags::O_EXCL) != 0;
    let trunc = (flags & open_flags::O_TRUNC) != 0;
    let want_dir = (flags & open_flags::O_DIRECTORY) != 0;

    let stat = match drivers::sdhost::stat(rel_path) {
        Ok(st) => {
            if create && excl {
                return Err(-errno::EEXIST);
            }
            st
        }
        Err(e) if e == -errno::ENOENT && create => {
            drivers::sdhost::create_file(rel_path, excl)?;
            drivers::sdhost::stat(rel_path)?
        }
        Err(err) => return Err(err),
    };
    let is_dir = (stat.st_mode & file_mode::S_IFMT) == file_mode::S_IFDIR;
    if want_dir && !is_dir {
        return Err(-errno::ENOTDIR);
    }
    if is_dir {
        let entries = drivers::sdhost::list_dir(rel_path)?
            .into_iter()
            .map(|e| DirEntry {
                ino: e.ino,
                name: e.name,
                kind: e.kind,
            })
            .collect();
        return Ok(OpenFile::new(
            FileObject::Dir {
                entries,
                index: 0,
                stat,
                location: location.clone(),
                backing: DirBacking::Data,
            },
            flags,
        ));
    }
    if (stat.st_mode & file_mode::S_IFMT) == file_mode::S_IFIFO && (flags & open_flags::O_PATH) == 0
    {
        return open_fifo((DATA_FS, stat.st_ino), flags);
    }
    if trunc {
        drivers::sdhost::truncate_file(rel_path, 0)?;
    }
    let offset = if (flags & open_flags::O_APPEND) != 0 {
        usize::try_from(drivers::sdhost::stat(rel_path)?.st_size.max(0)).unwrap_or(0)
    } else {
        0
    };
    let handle = drivers::sdhost::open_file_id(rel_path).ok();
    Ok(OpenFile::new(
        FileObject::FatFile {
            rel_path: rel_path.to_string(),
            handle,
            offset,
        },
        flags,
    ))
}

fn synthetic_stat(ino: u64, dev: u64, mode: u32, size: usize) -> Stat {
    Stat {
        st_dev: dev,
        st_ino: ino,
        st_mode: mode,
        st_nlink: 1,
        st_size: i64::try_from(size).unwrap_or(i64::MAX),
        st_blksize: 4096,
        ..Stat::default()
    }
}

/// Stat any normalized path (following symlinks on the final component).
///
/// # Errors
/// Returns `-ENOENT` if the path does not exist.
pub fn stat_path(path: &PathRequest) -> Result<Stat, i64> {
    stat_path_ex(path, true)
}

/// Stat any normalized path with optional final-symlink following (`AT_SYMLINK_NOFOLLOW`).
///
/// # Errors
/// Returns `-ENOENT` if the path does not exist.
pub fn stat_path_ex(path: &PathRequest, follow_links: bool) -> Result<Stat, i64> {
    let guard = VFS.lock();
    let vfs = guard.as_ref().ok_or(-errno::ENOENT)?;
    let node = vfs.resolve(path, follow_links)?;
    let fs = vfs.filesystem(&node)?;
    if let Some(memory) = vfs.memfs(fs) {
        return memory.stat(backend::inode(&node.vnode)?);
    }
    if let Some(Backend::Ext4(volume)) = vfs.filesystems.get(&fs) {
        let volume = Arc::clone(volume);
        drop(guard);
        return volume.stat(ext4::node_id(&node.vnode)?);
    }
    let sub = backend::path(&node.vnode)?;
    if fs == DATA_FS {
        drop(guard);
        return drivers::sdhost::stat(sub);
    }
    if fs == PROC_FS && is_live_device(fs, sub) {
        drop(guard);
        return stat_live_proc(sub);
    }
    match fs {
        PROC_FS if let Some(detailed) = proc::mount_table_kind(sub) => {
            namespace::mount_table(vfs, detailed).map(|table| mount_table_stat(table.len()))
        }
        PROC_FS => proc::stat(&vfs.bootargs, sub),
        SYS_FS => sys::stat(sub),
        DEV_FS => dev::stat(sub),
        DEVPTS_FS => dev::stat(&dev::pts_path(sub)),
        _ => Err(-errno::ENOENT),
    }
}

fn mount_table_stat(len: usize) -> Stat {
    synthetic_stat(26, 3, file_mode::S_IFREG | 0o444, len)
}

fn stat_live_proc(sub: &str) -> Result<Stat, i64> {
    if proc::is_owner_maps(sub) {
        let len = sched::current_vm().map_or(0, |vm| vm.lock().format_maps().len());
        return Ok(synthetic_stat(27, 3, file_mode::S_IFREG | 0o444, len));
    }
    if sub == "/self/stat" {
        let data = sched::current_proc_stat();
        return Ok(synthetic_stat(
            11,
            3,
            file_mode::S_IFREG | 0o444,
            data.len(),
        ));
    }
    if sub == "/wifi" {
        let data = drivers::cyw43::status_text();
        return Ok(synthetic_stat(
            13,
            3,
            file_mode::S_IFREG | 0o444,
            data.len(),
        ));
    }
    if sub == "/vchiq" {
        let data = drivers::vchiq::proc_status();
        return Ok(synthetic_stat(
            14,
            3,
            file_mode::S_IFREG | 0o444,
            data.len(),
        ));
    }
    if sub == "/video" {
        let data = drivers::mmal::proc_status();
        return Ok(synthetic_stat(
            15,
            3,
            file_mode::S_IFREG | 0o444,
            data.len(),
        ));
    }
    Err(-errno::ENOENT)
}

/// Read symbolic link target from rootfs or `/run`.
///
/// # Errors
/// Returns `-ENOENT` or `-EINVAL`.
pub fn readlink_path(path: &PathRequest) -> Result<String, i64> {
    let guard = VFS.lock();
    let vfs = guard.as_ref().ok_or(-errno::ENOENT)?;
    let node = vfs.resolve(path, false)?;
    let fs = vfs.filesystem(&node)?;
    if fs == PROC_FS
        && let Some(pid) = proc::root_link_pid(backend::path(&node.vnode)?)
    {
        let root = sched::task_root(pid).ok_or(-errno::ENOENT)?;
        if path.root.as_ref().map(|task_root| &task_root.location) == Some(&root.location) {
            return Ok("/".into());
        }
        return vfs.mounts.path_of(&root.location, &mut vfs.query());
    }
    vfs.query().readlink(fs, &node.vnode)
}

/// Create a symbolic link at a requested path.
///
/// # Errors
/// Returns `-EEXIST`, `-ENOENT`, or `-EACCES`.
pub fn symlink_path(path: &PathRequest, target: &str) -> Result<(), i64> {
    let mut guard = VFS.lock();
    let vfs = guard.as_mut().ok_or(-errno::ENOENT)?;
    let (parent, mount, sub) = vfs.entry(path)?;
    if let Some(Backend::Ext4(volume)) = vfs.filesystems.get(&mount) {
        return volume.symlink(ext4::node_id(&parent.vnode)?, &sub, target);
    }
    let fs = vfs.memfs_mut(mount).ok_or(-errno::EACCES)?;
    let ino = fs.create_symlink(&sub, target)?;
    let cred = sched::current_cred();
    fs.set_created_owner(ino, cred.euid, cred.egid);
    Ok(())
}

/// Rename/move an entry within the same mount (`renameat` / `renameat2`).
///
/// # Errors
/// Returns `-ENOENT`, `-EINVAL`, or `-EACCES`.
pub fn rename_path(old_path: &PathRequest, new_path: &PathRequest, flags: u64) -> Result<(), i64> {
    let mut guard = VFS.lock();
    let vfs = guard.as_mut().ok_or(-errno::ENOENT)?;
    let (old_parent, fs, old_sub) = vfs.entry(old_path)?;
    let (new_parent, _, new_sub) = vfs.entry(new_path)?;
    if old_parent.mount != new_parent.mount {
        return Err(-errno::EXDEV);
    }
    if fs == DATA_FS {
        drop(guard);
        return drivers::sdhost::rename(&old_sub, &new_sub, flags);
    }
    if let Some(Backend::Ext4(volume)) = vfs.filesystems.get(&fs) {
        return volume.rename(
            (ext4::node_id(&old_parent.vnode)?, &old_sub),
            (ext4::node_id(&new_parent.vnode)?, &new_sub),
            flags,
        );
    }
    let fs = vfs.memfs_mut(fs).ok_or(-errno::EACCES)?;
    fs.rename_with_flags(&old_sub, &new_sub, flags)
}

/// Return `StatFs` for a normalized path (reports 64 MiB bounded `/run` capacity).
///
/// # Errors
/// Returns `-ENOENT` if the VFS is uninitialized.
pub fn statfs_path(path: &PathRequest) -> Result<StatFs, i64> {
    let guard = VFS.lock();
    let vfs = guard.as_ref().ok_or(-errno::ENOENT)?;
    let node = vfs.resolve(path, true)?;
    let mount = vfs.filesystem(&node)?;
    statfs_mount(guard, mount)
}

/// Return `StatFs` for an already-open file descriptor (`fstatfs`).
///
/// # Errors
/// Returns `-ENOENT` if the VFS is uninitialized.
pub fn fstatfs_file(file: &OpenFile) -> Result<StatFs, i64> {
    let Some((mount_id, _)) = &file.mount else {
        return Ok(StatFs {
            f_type: 0x0102_1994,
            f_bsize: 4096,
            f_frsize: 4096,
            f_namelen: 255,
            ..StatFs::default()
        });
    };
    let guard = VFS.lock();
    let vfs = guard.as_ref().ok_or(-errno::ENOENT)?;
    let fs_id = vfs.filesystem(&Loc {
        mount: *mount_id,
        vnode: VnodeKey::Ino(1),
    })?;
    statfs_mount(guard, fs_id)
}

fn statfs_mount(
    guard: crate::sync::IrqSpinGuard<'_, Option<VfsState>>,
    mount: FsId,
) -> Result<StatFs, i64> {
    let vfs = guard.as_ref().ok_or(-errno::ENOENT)?;
    if let Some(memory) = vfs.memfs(mount) {
        return Ok(memory.statfs());
    }
    if let Some(Backend::Ext4(volume)) = vfs.filesystems.get(&mount) {
        return Ok(volume.fs.lock().statfs());
    }
    if mount == DATA_FS {
        drop(guard);
        return Ok(drivers::sdhost::statfs());
    }
    Ok(StatFs {
        f_type: if mount == PROC_FS {
            PROC_MAGIC
        } else {
            SYSFS_MAGIC
        },
        f_bsize: 4096,
        f_frsize: 4096,
        f_namelen: 255,
        ..StatFs::default()
    })
}

/// Create a hard link (`linkat`).
///
/// # Errors
/// Returns `-ENOENT`, `-EEXIST`, `-EXDEV`, `-EPERM`, or `-EACCES`.
pub fn link_path(
    old_path: &PathRequest,
    new_path: &PathRequest,
    follow_symlinks: bool,
) -> Result<(), i64> {
    let mut guard = VFS.lock();
    let vfs = guard.as_mut().ok_or(-errno::ENOENT)?;
    let target = vfs.resolve(old_path, follow_symlinks)?;
    let (new_parent, new_mount, new_sub) = vfs.entry(new_path)?;
    if target.mount != new_parent.mount {
        return Err(-errno::EXDEV);
    }
    vfs.require_writable(new_parent.mount)?;
    if new_mount == DATA_FS {
        let old_sub = backend::path(&target.vnode)?.to_string();
        drop(guard);
        return drivers::sdhost::link(&old_sub, &new_sub);
    }
    if let Some(Backend::Ext4(volume)) = vfs.filesystems.get(&new_mount) {
        let target_ino = ext4::node_id(&target.vnode)?;
        let parent_ino = ext4::node_id(&new_parent.vnode)?;
        return volume.link(target_ino, parent_ino, &new_sub);
    }
    let old_sub = {
        let (_, _, s) = vfs.entry(old_path)?;
        s
    };
    let fs = vfs.memfs_mut(new_mount).ok_or(-errno::EACCES)?;
    fs.link(&old_sub, &new_sub, follow_symlinks).map(|_| ())
}

/// Create a FIFO (`mknodat` with `S_IFIFO`).
///
/// # Errors
/// Returns `-EINVAL`, `-EPERM`, `-EEXIST`, `-ENOENT`, or `-EACCES`.
pub fn mknod_path(path: &PathRequest, mode: u32) -> Result<(), i64> {
    let ftype = mode & file_mode::S_IFMT;
    if ftype != 0 && ftype != file_mode::S_IFIFO {
        return Err(-errno::EPERM);
    }
    let mut guard = VFS.lock();
    let vfs = guard.as_mut().ok_or(-errno::ENOENT)?;
    let (parent, mount, sub) = vfs.entry(path)?;
    vfs.require_writable(parent.mount)?;
    if mount == DATA_FS {
        drop(guard);
        return drivers::sdhost::mkfifo(&sub, mode);
    }
    if let Some(Backend::Ext4(volume)) = vfs.filesystems.get(&mount) {
        return volume.mkfifo(ext4::node_id(&parent.vnode)?, &sub, mode);
    }
    let fs = vfs.memfs_mut(mount).ok_or(-errno::EACCES)?;
    let ino = fs.create_fifo(&sub, mode)?;
    let cred = sched::current_cred();
    fs.set_created_owner(ino, cred.euid, cred.egid);
    Ok(())
}

/// Truncate a regular file by path (`truncate`).
///
/// # Errors
/// Returns `-ENOENT`, `-EISDIR`, `-EINVAL`, or `-EACCES`.
pub fn truncate_path(path: &PathRequest, len: usize) -> Result<(), i64> {
    let file = open_path(path, open_flags::O_WRONLY, 0)?;
    ftruncate_file(&file, len)
}

#[derive(Default)]
struct FifoEntry {
    pipe: Option<Arc<IrqSpinLock<crate::ipc::Pipe>>>,
    readers: usize,
    writers: usize,
}

static FIFOS: IrqSpinLock<BTreeMap<(FsId, u64), FifoEntry>> = IrqSpinLock::new(BTreeMap::new());

/// Open a named pipe (FIFO) following POSIX `O_RDONLY`/`O_WRONLY`/`O_RDWR`/`O_NONBLOCK` rules.
///
/// # Errors
/// Returns `-ENXIO`, `-EINTR`, or `-EINVAL`.
pub fn open_fifo(key: (FsId, u64), flags: u32) -> Result<Arc<OpenFile>, i64> {
    let acc = flags & open_flags::O_ACCMODE;
    let nonblock = (flags & open_flags::O_NONBLOCK) != 0;
    let pipe = {
        let mut map = FIFOS.lock();
        let entry = map.entry(key).or_default();
        let pipe = entry.pipe.get_or_insert_with(crate::ipc::Pipe::new).clone();
        match acc {
            open_flags::O_RDONLY => entry.readers += 1,
            open_flags::O_WRONLY => {
                if nonblock && entry.readers == 0 {
                    return Err(-errno::ENXIO);
                }
                entry.writers += 1;
            }
            open_flags::O_RDWR => {
                entry.readers += 1;
                entry.writers += 1;
            }
            _ => return Err(-errno::EINVAL),
        }
        pipe
    };

    if !nonblock && acc != open_flags::O_RDWR {
        loop {
            let ready = {
                let map = FIFOS.lock();
                map.get(&key).is_some_and(|e| match acc {
                    open_flags::O_RDONLY => e.writers > 0,
                    open_flags::O_WRONLY => e.readers > 0,
                    _ => true,
                })
            };
            if ready {
                break;
            }
            sched::check_pending_signals();
            if sched::has_deliverable_signal() {
                let mut map = FIFOS.lock();
                if let Some(e) = map.get_mut(&key) {
                    if acc == open_flags::O_RDONLY {
                        e.readers = e.readers.saturating_sub(1);
                    } else {
                        e.writers = e.writers.saturating_sub(1);
                    }
                }
                return Err(-errno::EINTR);
            }
            sched::sleep_ns(2_000_000);
        }
    }

    let obj = if acc == open_flags::O_WRONLY {
        FileObject::PipeWrite(pipe)
    } else {
        FileObject::PipeRead(pipe)
    };
    Ok(OpenFile::new(obj, flags))
}

/// Create a directory at a requested path.
///
/// # Errors
/// Returns `-EEXIST`, `-ENOENT`, or `-EACCES`.
pub fn mkdir_path(path: &PathRequest, mode: u32) -> Result<(), i64> {
    let mut guard = VFS.lock();
    let vfs = guard.as_mut().ok_or(-errno::ENOENT)?;
    let (parent, mount, sub) = match vfs.entry(path) {
        Err(e)
            if (e == -errno::EROFS || e == -errno::EINVAL) && vfs.resolve(path, false).is_ok() =>
        {
            // mkdir(2) reports EEXIST for an existing entry (including `.`, `..`, `/`,
            // and entries on a read-only mount). create_dir_all relies on this.
            return Err(-errno::EEXIST);
        }
        result => result?,
    };
    if mount == DATA_FS {
        drop(guard);
        return drivers::sdhost::mkdir(&sub);
    }
    if mount == DEV_FS && sub == "/pts" {
        return Ok(());
    }
    let mode = mode & !sched::current_umask();
    if let Some(Backend::Ext4(volume)) = vfs.filesystems.get(&mount) {
        return volume.mkdir(ext4::node_id(&parent.vnode)?, &sub, mode);
    }
    let fs = vfs.memfs_mut(mount).ok_or(-errno::EACCES)?;
    let ino = fs.mkdir(&sub, mode)?;
    let cred = sched::current_cred();
    fs.set_created_owner(ino, cred.euid, cred.egid);
    Ok(())
}

/// Create a Unix socket node at a requested path.
///
/// # Errors
/// Returns `-EADDRINUSE`, `-ENOENT`, or `-EACCES`.
pub fn create_socket_node(abs_path: &str) -> Result<(), i64> {
    let path = &PathRequest::absolute(abs_path);
    let mut guard = VFS.lock();
    let vfs = guard.as_mut().ok_or(-errno::ENOENT)?;
    let (_, mount, sub) = vfs.entry(path)?;
    let fs = vfs.memfs_mut(mount).ok_or(-errno::EACCES)?;
    match fs.create_socket(&sub, 0o700) {
        Ok(ino) => {
            let cred = sched::current_cred();
            fs.set_created_owner(ino, cred.euid, cred.egid);
            Ok(())
        }
        Err(e) if e == -errno::EEXIST => Err(-errno::EADDRINUSE),
        Err(err) => Err(err),
    }
}

/// Unlink a file, socket, or empty directory at a requested path.
///
/// # Errors
/// Returns `-ENOENT`, `-EISDIR`, `-ENOTDIR`, or `-ENOTEMPTY`.
pub fn unlink_path(path: &PathRequest, rmdir: bool) -> Result<(), i64> {
    let mut guard = VFS.lock();
    let vfs = guard.as_mut().ok_or(-errno::ENOENT)?;
    let (parent, mount, sub) = vfs.entry(path)?;
    if mount == DATA_FS {
        drop(guard);
        return drivers::sdhost::unlink(&sub, rmdir);
    }
    if let Some(Backend::Ext4(volume)) = vfs.filesystems.get(&mount) {
        return volume.unlink(ext4::node_id(&parent.vnode)?, &sub, rmdir);
    }
    let socket_path = if rmdir {
        None
    } else {
        let name = sub.rsplit('/').next().ok_or(-errno::EINVAL)?;
        let directory = vfs.mounts.path_of(&parent, &mut vfs.query())?;
        Some(backend::child_path(&directory, name))
    };
    let fs = vfs.memfs_mut(mount).ok_or(-errno::EACCES)?;
    fs.unlink(&sub, rmdir)?;
    if let Some(socket_path) = socket_path {
        ipc::unregister_unix_path(&socket_path);
    }
    Ok(())
}

/// Update permissions of an open memory file using its inode identity.
///
/// # Errors
/// Returns an error for unsupported file types or missing filesystem state.
pub fn chmod_file(file: &OpenFile, mode: u32) -> Result<(), i64> {
    let object = file.object.lock();
    match &*object {
        FileObject::MemFile { mount, ino, .. }
        | FileObject::Dir {
            backing: DirBacking::MemFs(mount, ino),
            ..
        } => {
            let mut guard = VFS.lock();
            let vfs = guard.as_mut().ok_or(-errno::ENOENT)?;
            file.require_writable(vfs)?;
            let fs = vfs.memfs_mut(*mount).ok_or(-errno::ENOENT)?;
            fs.chmod(*ino, mode, &sched::current_cred())
        }
        FileObject::Ext4File { volume, ino, .. }
        | FileObject::Dir {
            backing: DirBacking::Ext4(volume, ino),
            ..
        } => {
            file.require_backing_writable()?;
            volume.chmod(*ino, mode)
        }
        FileObject::FatFile { .. } => file.require_backing_writable(),
        // FAT32 (/data) and synthetic directories have no mutable POSIX mode bits.
        _ => Err(-errno::EINVAL),
    }
}

/// Update permissions on a normalized path (`fchmodat`).
///
/// # Errors
/// Returns `-ENOENT` if the path does not exist.
pub fn chmod_path(path: &PathRequest, mode: u32) -> Result<(), i64> {
    let mut guard = VFS.lock();
    let vfs = guard.as_mut().ok_or(-errno::ENOENT)?;
    let node = vfs.resolve(path, true)?;
    vfs.require_writable(node.mount)?;
    let mount = vfs.filesystem(&node)?;
    if let Some(Backend::Ext4(volume)) = vfs.filesystems.get(&mount) {
        return volume.chmod(ext4::node_id(&node.vnode)?, mode);
    }
    if let Some(fs) = vfs.memfs_mut(mount) {
        fs.chmod(backend::inode(&node.vnode)?, mode, &sched::current_cred())?;
    }
    Ok(())
}

/// Explicit backing classification for `mmap` (#47).
///
/// Distinguishes framebuffer and regular files from `eventfd`, `epoll`, pipes, sockets,
/// directories, and devices (even when `fstat` synthesizes `S_IFREG`), so unsupported objects
/// return `-ENODEV`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MmapBacking {
    Framebuffer,
    Regular { size: u64 },
}

/// Inspect an open file's explicit `mmap` backing object and regular-file size (#47).
///
/// # Errors
/// - `-EBADF` for `O_PATH` descriptors.
/// - `-ENODEV` for non-mappable objects (including `eventfd`, `epoll`, pipes, sockets, dirs).
pub fn mmap_backing(file: &OpenFile) -> Result<MmapBacking, i64> {
    if file.is_path_only() {
        return Err(-errno::EBADF);
    }
    let fat_target = {
        let guard = file.object.lock();
        match &*guard {
            FileObject::Framebuffer { .. } => return Ok(MmapBacking::Framebuffer),
            FileObject::SyntheticFile { data, .. } => {
                return Ok(MmapBacking::Regular {
                    size: u64::try_from(data.len()).unwrap_or(u64::MAX),
                });
            }
            FileObject::MemFile { mount, ino, .. } => {
                let vfs_guard = VFS.lock();
                let vfs = vfs_guard.as_ref().ok_or(-errno::EBADF)?;
                let fs = vfs.memfs(*mount).ok_or(-errno::EBADF)?;
                let st = fs.stat(*ino)?;
                return Ok(MmapBacking::Regular {
                    size: u64::try_from(st.st_size.max(0)).unwrap_or(0),
                });
            }
            FileObject::Ext4File { volume, ino, .. } => {
                let st = volume.stat(*ino)?;
                return Ok(MmapBacking::Regular {
                    size: u64::try_from(st.st_size.max(0)).unwrap_or(0),
                });
            }
            FileObject::FatFile {
                rel_path, handle, ..
            } => Some((rel_path.clone(), *handle)),
            _ => return Err(-errno::ENODEV),
        }
    };
    if let Some((rel, handle)) = fat_target {
        let size = if let Some(id) = handle {
            drivers::sdhost::file_id_size(id)?
        } else {
            u64::try_from(drivers::sdhost::stat(&rel)?.st_size.max(0)).unwrap_or(0)
        };
        return Ok(MmapBacking::Regular { size });
    }
    Err(-errno::ENODEV)
}

/// Stream up to `len` bytes from a regular file starting at `offset` into `sink(copied, chunk)`
/// without holding any `VmSpace` lock (#47).
///
/// # Errors
/// Returns `-EBADF`, `-ENODEV`, `-ENOMEM`, `-EIO`, or any error returned by `sink`.
pub fn read_regular_into(
    file: &OpenFile,
    offset: usize,
    len: usize,
    mut sink: impl FnMut(usize, &[u8]) -> Result<(), i64>,
) -> Result<usize, i64> {
    if file.is_path_only() {
        return Err(-errno::EBADF);
    }
    if len == 0 {
        return Ok(0);
    }
    let fat_target = {
        let guard = file.object.lock();
        if let FileObject::FatFile {
            rel_path, handle, ..
        } = &*guard
        {
            Some((rel_path.clone(), *handle))
        } else {
            None
        }
    };
    if let Some((rel, handle)) = fat_target {
        let id = match handle {
            Some(id) => id,
            None => drivers::sdhost::open_file_id(&rel)?,
        };
        return drivers::sdhost::read_file_id_into(id, offset, len, sink);
    }
    let ext4_target = {
        let guard = file.object.lock();
        if let FileObject::Ext4File { volume, ino, .. } = &*guard {
            Some((volume.clone(), *ino))
        } else {
            None
        }
    };
    if let Some((volume, ino)) = ext4_target {
        let mut buf = [0u8; 4096];
        let mut done = 0usize;
        while done < len {
            let want = buf.len().min(len - done);
            let n = volume.read(ino, offset.saturating_add(done), &mut buf[..want])?;
            if n == 0 {
                break;
            }
            sink(done, &buf[..n])?;
            done += n;
        }
        return Ok(done);
    }
    match &*file.object.lock() {
        FileObject::MemFile { mount, ino, .. } => {
            let guard = VFS.lock();
            let vfs = guard.as_ref().ok_or(-errno::EBADF)?;
            let fs = vfs.memfs(*mount).ok_or(-errno::EBADF)?;
            let mut buf = [0u8; 4096];
            let mut done = 0usize;
            while done < len {
                let want = buf.len().min(len - done);
                let n = fs.read_at(*ino, offset.saturating_add(done), &mut buf[..want])?;
                if n == 0 {
                    break;
                }
                sink(done, &buf[..n])?;
                done += n;
            }
            Ok(done)
        }
        FileObject::SyntheticFile { data, .. } => {
            if offset >= data.len() {
                return Ok(0);
            }
            let take = len.min(data.len() - offset);
            sink(0, &data[offset..offset + take])?;
            Ok(take)
        }
        _ => Err(-errno::ENODEV),
    }
}

/// Read from an open regular/synthetic file at explicit offset (`pread64`).
///
/// # Errors
/// Returns `-ESPIPE` or `-EBADF`.
pub fn pread_file(file: &OpenFile, offset: usize, dst: &mut [u8]) -> Result<usize, i64> {
    if file.is_path_only() {
        return Err(-errno::EBADF);
    }
    let fat_target = {
        let guard = file.object.lock();
        if let FileObject::FatFile {
            rel_path, handle, ..
        } = &*guard
        {
            Some((rel_path.clone(), *handle))
        } else {
            None
        }
    };
    if let Some((rel, handle)) = fat_target {
        return if let Some(id) = handle {
            drivers::sdhost::read_file_id(id, offset, dst)
        } else {
            drivers::sdhost::read_file(&rel, offset, dst)
        };
    }
    match &*file.object.lock() {
        FileObject::MemFile { mount, ino, .. } => {
            let guard = VFS.lock();
            let vfs = guard.as_ref().ok_or(-errno::EBADF)?;
            let fs = vfs.memfs(*mount).ok_or(-errno::EBADF)?;
            fs.read_at(*ino, offset, dst)
        }
        FileObject::Ext4File { volume, ino, .. } => {
            if file.status_flags.lock().get() & open_flags::O_ACCMODE == open_flags::O_WRONLY {
                return Err(-errno::EBADF);
            }
            volume.read(*ino, offset, dst)
        }
        FileObject::Framebuffer { .. } => Ok(drivers::fb::read_at(offset, dst)),
        FileObject::SdBlock { minor, .. } => drivers::sdhost::read_at(*minor, offset, dst),
        FileObject::Watchdog { .. } => Ok(update::watchdog_read(offset, dst)),
        FileObject::BootEnv { .. } => update::bootenv_read(offset, dst),
        FileObject::SyntheticFile { data, .. } => {
            if offset >= data.len() {
                return Ok(0);
            }
            let n = dst.len().min(data.len() - offset);
            dst[..n].copy_from_slice(&data[offset..offset + n]);
            Ok(n)
        }
        _ => Err(-errno::ESPIPE),
    }
}

/// Write to an open regular file at explicit offset (`pwrite64`).
///
/// # Errors
/// Returns `-ESPIPE`, `-EBADF`, or `-ENOSPC`.
pub fn pwrite_file(file: &OpenFile, offset: usize, src: &[u8]) -> Result<usize, i64> {
    let fat_path = {
        let guard = file.object.lock();
        if let FileObject::FatFile { rel_path, .. } = &*guard {
            Some(rel_path.clone())
        } else {
            None
        }
    };
    if let Some(rel) = fat_path {
        file.require_backing_writable()?;
        let n = drivers::sdhost::write_file(&rel, offset, src)?;
        let refreshed = drivers::sdhost::open_file_id(&rel).ok();
        if let FileObject::FatFile { handle, .. } = &mut *file.object.lock() {
            *handle = refreshed;
        }
        return Ok(n);
    }
    match &mut *file.object.lock() {
        FileObject::Ext4File { volume, ino, .. } => {
            let flags = ext4_write_flags(file)?;
            file.require_backing_writable()?;
            volume
                .write(*ino, offset, src, flags)
                .map(|(_, count)| count)
        }
        FileObject::MemFile { mount, ino, .. } => {
            let mut guard = VFS.lock();
            let vfs = guard.as_mut().ok_or(-errno::EBADF)?;
            file.require_writable(vfs)?;
            let fs = vfs.memfs_mut(*mount).ok_or(-errno::EBADF)?;
            fs.write_at(*ino, offset, src)
        }
        FileObject::Framebuffer { .. } => Ok(drivers::fb::write_at(offset, src)),
        FileObject::SdBlock { minor, claim, .. } => {
            let claim = claim.as_mut().ok_or(-errno::EBADF)?;
            update::slot_write(*minor, claim, offset, src)
        }
        FileObject::BootEnv { .. } => {
            ext4_write_flags(file)?;
            update::bootenv_write(offset, src)
        }
        _ => Err(-errno::ESPIPE),
    }
}

/// Truncate an open regular file (`ftruncate`).
///
/// # Errors
/// Returns `-EINVAL` or `-ENOSPC`.
/// Return the current file offset if `file` is a regular writable file (`MemFile`/`FatFile`/`Ext4File`),
/// or `None` for pipes, sockets, and character/block devices (used for `RLIMIT_FSIZE`).
#[must_use]
pub fn regular_write_offset(file: &OpenFile) -> Option<usize> {
    match &*file.object.lock() {
        FileObject::MemFile { offset, .. }
        | FileObject::FatFile { offset, .. }
        | FileObject::Ext4File { offset, .. } => Some(*offset),
        _ => None,
    }
}

pub fn ftruncate_file(file: &OpenFile, len: usize) -> Result<(), i64> {
    let fat_path = {
        let guard = file.object.lock();
        if let FileObject::FatFile { rel_path, .. } = &*guard {
            Some(rel_path.clone())
        } else {
            None
        }
    };
    if let Some(rel) = fat_path {
        file.require_backing_writable()?;
        drivers::sdhost::truncate_file(&rel, len)?;
        let refreshed = drivers::sdhost::open_file_id(&rel).ok();
        if let FileObject::FatFile { handle, .. } = &mut *file.object.lock() {
            *handle = refreshed;
        }
        return Ok(());
    }
    match &*file.object.lock() {
        FileObject::Ext4File { volume, ino, .. } => {
            ext4_write_flags(file)?;
            file.require_backing_writable()?;
            volume.truncate(*ino, len)
        }
        FileObject::MemFile { mount, ino, .. } => {
            let mut guard = VFS.lock();
            let vfs = guard.as_mut().ok_or(-errno::EBADF)?;
            file.require_writable(vfs)?;
            let fs = vfs.memfs_mut(*mount).ok_or(-errno::EBADF)?;
            fs.truncate(*ino, len)
        }
        _ => Err(-errno::EINVAL),
    }
}

/// Seek on an open regular or synthetic file (`lseek`).
///
/// # Errors
/// Returns `-ESPIPE` or `-EINVAL`.
#[expect(
    clippy::too_many_lines,
    reason = "Flat per-FileObject seek size and offset dispatch"
)]
pub fn lseek_file(file: &OpenFile, offset: i64, whence: u64) -> Result<i64, i64> {
    if file.is_path_only() {
        return Err(-errno::EBADF);
    }
    let fat_info = {
        let guard = file.object.lock();
        if let FileObject::FatFile {
            rel_path,
            handle,
            offset: off,
        } = &*guard
        {
            Some((rel_path.clone(), *handle, *off))
        } else {
            None
        }
    };
    if let Some((rel, handle, cur)) = fat_info {
        let size = if let Some(id) = handle {
            usize::try_from(drivers::sdhost::file_id_size(id)?).unwrap_or(0)
        } else {
            usize::try_from(drivers::sdhost::stat(&rel)?.st_size.max(0)).unwrap_or(0)
        };
        let base: i64 = match whence {
            seek::SEEK_SET => 0,
            seek::SEEK_CUR => i64::try_from(cur).unwrap_or(0),
            seek::SEEK_END => i64::try_from(size).unwrap_or(0),
            _ => return Err(-errno::EINVAL),
        };
        let next = base.checked_add(offset).ok_or(-errno::EINVAL)?;
        if next < 0 {
            return Err(-errno::EINVAL);
        }
        let next_usize = usize::try_from(next).map_err(|_| -errno::EINVAL)?;
        if let FileObject::FatFile { offset: off, .. } = &mut *file.object.lock() {
            *off = next_usize;
        }
        return Ok(next);
    }
    let mut obj = file.object.lock();
    let (cur, size) = match &*obj {
        FileObject::MemFile {
            mount,
            ino,
            offset: off,
        } => {
            let guard = VFS.lock();
            let vfs = guard.as_ref().ok_or(-errno::EBADF)?;
            let fs = vfs.memfs(*mount).ok_or(-errno::EBADF)?;
            (
                *off,
                usize::try_from(fs.stat(*ino)?.st_size.max(0)).unwrap_or(0),
            )
        }
        FileObject::Ext4File {
            volume,
            ino,
            offset: off,
        } => (
            *off,
            usize::try_from(volume.stat(*ino)?.st_size).map_err(|_| -errno::EFBIG)?,
        ),
        FileObject::Framebuffer { offset: off } => {
            (*off, drivers::fb::info().map_or(0, |f| f.size))
        }
        FileObject::BootEnv { offset: off } => (*off, kernel_core::update::BOOTENV_SIZE),
        FileObject::Watchdog { offset: off } => (*off, 0),
        FileObject::SdBlock {
            minor, offset: off, ..
        } => (
            *off,
            usize::try_from(drivers::sdhost::geometry(*minor).ok_or(-errno::ENODEV)? * 512)
                .map_err(|_| -errno::EIO)?,
        ),
        FileObject::UsbBlock { offset: off } => (
            *off,
            usize::try_from(drivers::usb_storage::size_bytes()).unwrap_or(usize::MAX),
        ),
        FileObject::SyntheticFile {
            data, offset: off, ..
        } => (*off, data.len()),
        _ => return Err(-errno::ESPIPE),
    };
    let base: i64 = match whence {
        seek::SEEK_SET => 0,
        seek::SEEK_CUR => i64::try_from(cur).unwrap_or(0),
        seek::SEEK_END => i64::try_from(size).unwrap_or(0),
        _ => return Err(-errno::EINVAL),
    };
    let next = base.checked_add(offset).ok_or(-errno::EINVAL)?;
    if next < 0 {
        return Err(-errno::EINVAL);
    }
    let next_usize = usize::try_from(next).map_err(|_| -errno::EINVAL)?;
    match &mut *obj {
        FileObject::MemFile { offset: off, .. }
        | FileObject::Ext4File { offset: off, .. }
        | FileObject::SyntheticFile { offset: off, .. }
        | FileObject::SdBlock { offset: off, .. }
        | FileObject::Watchdog { offset: off }
        | FileObject::BootEnv { offset: off }
        | FileObject::UsbBlock { offset: off }
        | FileObject::Framebuffer { offset: off } => {
            *off = next_usize;
        }
        _ => {}
    }
    Ok(next)
}

/// Return `Stat` for an open file descriptor (`fstat`).
///
/// # Errors
/// Returns `-EBADF` on failure.
/// Return `(FileKey, file_size)` for advisory locking.
///
/// # Errors
/// Returns `-EBADF` if the file cannot be stat'd.
pub fn file_key(file: &OpenFile) -> Result<(kernel_core::lock::FileKey, u64), i64> {
    let st = fstat_file(file)?;
    Ok((
        kernel_core::lock::FileKey {
            dev: st.st_dev,
            ino: st.st_ino,
        },
        u64::try_from(st.st_size).unwrap_or(0),
    ))
}

/// Release all POSIX record locks held by `pid` on `file`'s underlying inode.
pub fn release_process_file_locks(file: &OpenFile, pid: u32) {
    if let Ok((key, _)) = file_key(file) {
        LOCK_TABLE.lock().release_process_file(key, pid);
    }
}

/// Release all POSIX record locks held by `pid` across all files (on process exit).
pub fn release_process_locks(pid: u32) {
    LOCK_TABLE
        .lock()
        .release_owner(kernel_core::lock::LockOwner::Process(pid));
}

/// Release all OFD record locks and `flock` entries for `ofd_id` (when `OpenFile` drops).
pub fn release_ofd_locks(ofd_id: u64) {
    LOCK_TABLE
        .lock()
        .release_owner(kernel_core::lock::LockOwner::Ofd(ofd_id));
}

#[expect(
    clippy::too_many_lines,
    reason = "Flat per-FileObject fstat metadata dispatch"
)]
pub fn fstat_file(file: &OpenFile) -> Result<Stat, i64> {
    let fat_path = {
        let guard = file.object.lock();
        if let FileObject::FatFile { rel_path, .. } = &*guard {
            Some(rel_path.clone())
        } else {
            None
        }
    };
    if let Some(rel) = fat_path {
        return drivers::sdhost::stat(&rel);
    }
    match &*file.object.lock() {
        FileObject::Console | FileObject::Null | FileObject::Tty1 => {
            Ok(synthetic_stat(2, 5, file_mode::S_IFCHR | 0o666, 0))
        }
        FileObject::Framebuffer { .. } => {
            let mut st = synthetic_stat(8, 5, file_mode::S_IFCHR | 0o660, 0);
            st.st_rdev = 29 << 8;
            Ok(st)
        }
        FileObject::Audio => {
            let mut st = synthetic_stat(10, 5, file_mode::S_IFCHR | 0o666, 0);
            st.st_rdev = (14 << 8) | 4;
            Ok(st)
        }
        FileObject::HdmiAudio => {
            let mut st = synthetic_stat(16, 5, file_mode::S_IFCHR | 0o666, 0);
            st.st_rdev = (14 << 8) | 5;
            Ok(st)
        }
        FileObject::UsbAudio => {
            let mut st = synthetic_stat(19, 5, file_mode::S_IFCHR | 0o666, 0);
            st.st_rdev = (14 << 8) | 6;
            Ok(st)
        }
        FileObject::Wifi => {
            let mut st = synthetic_stat(11, 5, file_mode::S_IFCHR | 0o600, 0);
            st.st_rdev = (10 << 8) | 0xc8;
            Ok(st)
        }
        FileObject::BtHci => {
            let mut st = synthetic_stat(17, 5, file_mode::S_IFCHR | 0o660, 0);
            st.st_rdev = (10 << 8) | 0xc9;
            Ok(st)
        }
        FileObject::Video => {
            let mut st = synthetic_stat(12, 5, file_mode::S_IFCHR | 0o660, 0);
            st.st_rdev = 81 << 8;
            Ok(st)
        }
        FileObject::Camera => {
            let mut st = synthetic_stat(23, 5, file_mode::S_IFCHR | 0o660, 0);
            st.st_rdev = (81 << 8) | 1;
            Ok(st)
        }
        FileObject::V3d => {
            let mut st = synthetic_stat(22, 5, file_mode::S_IFCHR | 0o660, 0);
            st.st_rdev = 226 << 8;
            Ok(st)
        }
        FileObject::SdBlock { minor, .. } => sd::stat_device(*minor),
        FileObject::Watchdog { .. } => Ok(update::stat_watchdog()),
        FileObject::BootEnv { .. } => update::stat_bootenv(),
        FileObject::UsbBlock { .. } => {
            let sz = usize::try_from(drivers::usb_storage::size_bytes()).unwrap_or(usize::MAX);
            let mut st = synthetic_stat(18, 5, file_mode::S_IFCHR | 0o660, sz);
            st.st_rdev = 8 << 8;
            Ok(st)
        }
        FileObject::GpioChip => {
            let mut st = synthetic_stat(13, 5, file_mode::S_IFCHR | 0o660, 0);
            st.st_rdev = 254 << 8;
            Ok(st)
        }
        FileObject::I2c { .. } => {
            let mut st = synthetic_stat(14, 5, file_mode::S_IFCHR | 0o660, 0);
            st.st_rdev = (89 << 8) | 1;
            Ok(st)
        }
        FileObject::Spi { .. } => {
            let mut st = synthetic_stat(15, 5, file_mode::S_IFCHR | 0o660, 0);
            st.st_rdev = 153 << 8;
            Ok(st)
        }
        FileObject::Evdev { index } => {
            let mut st = synthetic_stat(dev::evdev_ino(*index), 5, file_mode::S_IFCHR | 0o660, 0);
            st.st_rdev = (13 << 8) | (64 + u64::from(*index));
            Ok(st)
        }
        FileObject::MemFile { mount, ino, .. }
        | FileObject::Dir {
            backing: DirBacking::MemFs(mount, ino),
            ..
        } => {
            let guard = VFS.lock();
            let vfs = guard.as_ref().ok_or(-errno::EBADF)?;
            let fs = vfs.memfs(*mount).ok_or(-errno::EBADF)?;
            fs.stat(*ino)
        }
        FileObject::Ext4File { volume, ino, .. }
        | FileObject::Dir {
            backing: DirBacking::Ext4(volume, ino),
            ..
        } => volume.stat(*ino),
        FileObject::SyntheticFile { stat, .. } | FileObject::Dir { stat, .. } => Ok(*stat),
        FileObject::PipeRead(_) | FileObject::PipeWrite(_) => {
            Ok(synthetic_stat(100, 6, file_mode::S_IFIFO | 0o600, 0))
        }
        FileObject::UnixSocket(_) | FileObject::InetSocket(_) => {
            Ok(synthetic_stat(200, 7, file_mode::S_IFSOCK | 0o700, 0))
        }
        FileObject::EventFd(_) | FileObject::Epoll(_) => {
            Ok(synthetic_stat(300, 8, file_mode::S_IFREG | 0o600, 0))
        }
        FileObject::PtyMaster(pty) => {
            let idx = pty.lock().index;
            let mut st = synthetic_stat(400 + u64::from(idx), 5, file_mode::S_IFCHR | 0o666, 0);
            st.st_rdev = (5 << 8) | 2;
            Ok(st)
        }
        FileObject::PtySlave(pty) => {
            let idx = pty.lock().index;
            let mut st = synthetic_stat(100 + u64::from(idx), 5, file_mode::S_IFCHR | 0o620, 0);
            st.st_rdev = (136 << 8) | u64::from(idx & 0xff);
            Ok(st)
        }
        FileObject::FatFile { .. } => unreachable!(),
    }
}

/// Check nonblocking poll readiness bits for an open descriptor (`ppoll` / `epoll`).
#[must_use]
#[expect(
    clippy::too_many_lines,
    reason = "Dispatch readiness by open file type"
)]
pub fn poll_file(file: &OpenFile, events: i16) -> i16 {
    enum SpinTarget {
        Inet(Arc<SpinLock<InetSocket>>),
        Epoll(Arc<SpinLock<EpollInstance>>),
    }
    let spin_target = {
        let guard = file.object.lock();
        match &*guard {
            FileObject::InetSocket(s) => Some(SpinTarget::Inet(s.clone())),
            FileObject::Epoll(e) => Some(SpinTarget::Epoll(e.clone())),
            _ => None,
        }
    };
    if let Some(target) = spin_target {
        return match target {
            SpinTarget::Inet(sock) => sock.lock().poll_events(events),
            SpinTarget::Epoll(ep) => {
                if (events & poll::POLLIN) != 0 && ep.lock().has_ready() {
                    poll::POLLIN
                } else {
                    0
                }
            }
        };
    }

    let mut revents = 0i16;
    match &*file.object.lock() {
        FileObject::Console => {
            if (events & poll::POLLIN) != 0 && drivers::recovery::readable() {
                revents |= poll::POLLIN;
            }
            if (events & poll::POLLOUT) != 0 {
                revents |= poll::POLLOUT;
            }
        }
        FileObject::Null
        | FileObject::Tty1
        | FileObject::Framebuffer { .. }
        | FileObject::Audio
        | FileObject::HdmiAudio
        | FileObject::UsbAudio
        | FileObject::Wifi
        | FileObject::BtHci
        | FileObject::Video
        | FileObject::Camera
        | FileObject::V3d
        | FileObject::UsbBlock { .. }
        | FileObject::SdBlock { .. }
        | FileObject::Watchdog { .. }
        | FileObject::BootEnv { .. }
        | FileObject::GpioChip
        | FileObject::I2c { .. }
        | FileObject::Spi { .. }
        | FileObject::MemFile { .. }
        | FileObject::Ext4File { .. }
        | FileObject::FatFile { .. }
        | FileObject::SyntheticFile { .. }
        | FileObject::Dir { .. } => {
            revents |= events & (poll::POLLIN | poll::POLLOUT);
        }
        FileObject::PipeRead(pipe) => {
            let g = pipe.lock();
            if !g.buf.is_empty() && (events & poll::POLLIN) != 0 {
                revents |= poll::POLLIN;
            }
            if g.writers == 0 {
                // Linux marks an exhausted pipe readable as well as hung up: EOF is
                // readable, and epoll consumers that only decode IN/HUP bits must
                // observe it as such.
                revents |= poll::POLLIN | poll::POLLHUP;
            }
        }
        FileObject::PipeWrite(pipe) => {
            let g = pipe.lock();
            if g.readers == 0 {
                revents |= poll::POLLERR;
            } else if !g.buf.is_full() && (events & poll::POLLOUT) != 0 {
                revents |= poll::POLLOUT;
            }
        }
        FileObject::UnixSocket(sock) => {
            let s = sock.lock();
            if (events & poll::POLLIN) != 0 && s.is_readable() {
                revents |= poll::POLLIN;
            }
            if (events & poll::POLLOUT) != 0 {
                revents |= poll::POLLOUT;
            }
        }
        FileObject::EventFd(efd) => {
            revents |= efd.lock().poll_events(events);
        }
        FileObject::Evdev { index } => {
            if (events & poll::POLLIN) != 0 && drivers::hid::has_events(*index) {
                revents |= poll::POLLIN;
            }
        }
        FileObject::Epoll(_) => {}
        FileObject::PtyMaster(pty) => {
            revents |= pty.lock().poll_master(events);
        }
        FileObject::PtySlave(pty) => {
            revents |= pty.lock().poll_slave(events);
        }
        FileObject::InetSocket(_) => unreachable!(),
    }
    revents
}

/// Optional receive timeout configured on a socket descriptor (`SO_RCVTIMEO`).
#[must_use]
pub fn file_rcv_timeout_ns(file: &OpenFile) -> Option<u64> {
    let target = {
        let guard = file.object.lock();
        match &*guard {
            FileObject::UnixSocket(u) => Some((Some(u.clone()), None)),
            FileObject::InetSocket(s) => Some((None, Some(s.clone()))),
            _ => None,
        }
    };
    match target {
        Some((Some(u), _)) => u.lock().rcv_timeout_ns,
        Some((_, Some(s))) => s.lock().rcv_timeout_ns,
        _ => None,
    }
}

/// Optional send timeout configured on a socket descriptor (`SO_SNDTIMEO`).
#[must_use]
pub fn file_snd_timeout_ns(file: &OpenFile) -> Option<u64> {
    let inet = {
        let guard = file.object.lock();
        if let FileObject::InetSocket(s) = &*guard {
            Some(s.clone())
        } else {
            None
        }
    };
    inet.and_then(|s| s.lock().snd_timeout_ns)
}

/// Nonblocking read from an open file (`read` retries via scheduler yield if `-EAGAIN`).
///
/// # Errors
/// Returns `-EAGAIN`, `-EISDIR`, or `-EBADF`.
#[expect(
    clippy::too_many_lines,
    reason = "Flat per-FileObject nonblocking read dispatch"
)]
pub fn try_read_file(file: &OpenFile, dst: &mut [u8]) -> Result<usize, i64> {
    enum FastRead {
        Inet(Arc<SpinLock<InetSocket>>),
        Fat(String, Option<drivers::sdhost::LegacyFileId>, usize),
    }
    if file.is_path_only() {
        return Err(-errno::EBADF);
    }
    let fast = {
        let guard = file.object.lock();
        match &*guard {
            FileObject::InetSocket(s) => Some(FastRead::Inet(s.clone())),
            FileObject::FatFile {
                rel_path,
                handle,
                offset,
            } => Some(FastRead::Fat(rel_path.clone(), *handle, *offset)),
            _ => None,
        }
    };
    if let Some(target) = fast {
        return match target {
            FastRead::Inet(sock) => {
                let res = sock.lock().try_recv(dst).map(|(n, _)| n);
                if res.is_ok() || res == Err(-errno::EAGAIN) {
                    file.bump_io_seq();
                }
                res
            }
            FastRead::Fat(rel, handle, off) => {
                let n = if let Some(id) = handle {
                    drivers::sdhost::read_file_id(id, off, dst)?
                } else {
                    drivers::sdhost::read_file(&rel, off, dst)?
                };
                if let FileObject::FatFile { offset, .. } = &mut *file.object.lock() {
                    *offset += n;
                }
                Ok(n)
            }
        };
    }

    let res = {
        let mut obj = file.object.lock();
        match &mut *obj {
            FileObject::Console => {
                let n = drivers::recovery::read(dst);
                if n == 0 { Err(-errno::EAGAIN) } else { Ok(n) }
            }
            FileObject::Null
            | FileObject::Tty1
            | FileObject::Audio
            | FileObject::HdmiAudio
            | FileObject::UsbAudio
            | FileObject::Wifi
            | FileObject::Video
            | FileObject::V3d
            | FileObject::GpioChip => Ok(0),
            FileObject::Ext4File {
                volume,
                ino,
                offset,
            } => {
                let count = volume.read(*ino, *offset, dst)?;
                *offset += count;
                Ok(count)
            }
            FileObject::BtHci => drivers::bt_hci::read_hci(dst),
            FileObject::Camera => drivers::camera::read_frame(dst),
            FileObject::SdBlock { minor, offset, .. } => {
                let count = drivers::sdhost::read_at(*minor, *offset, dst)?;
                *offset += count;
                Ok(count)
            }
            FileObject::Watchdog { offset } => {
                let count = update::watchdog_read(*offset, dst);
                *offset += count;
                Ok(count)
            }
            FileObject::BootEnv { offset } => {
                let count = update::bootenv_read(*offset, dst)?;
                *offset += count;
                Ok(count)
            }
            FileObject::UsbBlock { offset } => {
                let n = drivers::usb_storage::read_at(*offset, dst)?;
                *offset += n;
                Ok(n)
            }
            FileObject::I2c { addr } => {
                if *addr == 0 {
                    Err(-errno::EINVAL)
                } else {
                    drivers::i2c::transfer_read(*addr, dst)
                }
            }
            FileObject::Spi { mode, speed_hz, .. } => {
                drivers::spi::transfer(0, *mode, *speed_hz, &[], dst)
            }
            FileObject::Framebuffer { offset } => {
                let n = drivers::fb::read_at(*offset, dst);
                *offset += n;
                Ok(n)
            }
            FileObject::Evdev { index } => drivers::hid::try_read(*index, dst),
            FileObject::MemFile { mount, ino, offset } => {
                let guard = VFS.lock();
                let vfs = guard.as_ref().ok_or(-errno::EBADF)?;
                let fs = vfs.memfs(*mount).ok_or(-errno::EBADF)?;
                let n = fs.read_at(*ino, *offset, dst)?;
                *offset += n;
                Ok(n)
            }
            FileObject::SyntheticFile { data, offset, .. } => {
                if *offset >= data.len() {
                    return Ok(0);
                }
                let n = dst.len().min(data.len() - *offset);
                dst[..n].copy_from_slice(&data[*offset..*offset + n]);
                *offset += n;
                Ok(n)
            }
            FileObject::Dir { .. } => Err(-errno::EISDIR),
            FileObject::PipeRead(pipe) => {
                let mut g = pipe.lock();
                if !g.buf.is_empty() {
                    Ok(g.buf.read(dst))
                } else if g.writers == 0 {
                    Ok(0)
                } else {
                    Err(-errno::EAGAIN)
                }
            }
            FileObject::PipeWrite(_) | FileObject::Epoll(_) => Err(-errno::EBADF),
            FileObject::UnixSocket(sock) => sock.lock().try_recv(dst).map(|(n, _)| n),
            FileObject::EventFd(efd) => efd.lock().try_read(dst),
            FileObject::PtyMaster(pty) => pty.lock().master_read(dst),
            FileObject::PtySlave(pty) => pty.lock().slave_read(dst),
            FileObject::InetSocket(_) | FileObject::FatFile { .. } => unreachable!(),
        }
    };
    if res.is_ok() || res == Err(-errno::EAGAIN) {
        file.bump_io_seq();
    }
    res
}

/// Nonblocking write to an open file.
///
/// # Errors
/// Returns `-EAGAIN`, `-EPIPE`, `-ENOSPC`, or `-EBADF`.
#[expect(
    clippy::too_many_lines,
    reason = "Flat per-FileObject nonblocking write dispatch"
)]
pub fn try_write_file(file: &OpenFile, src: &[u8]) -> Result<usize, i64> {
    enum FastWrite {
        Console,
        Audio,
        HdmiAudio,
        UsbAudio,
        Wifi,
        BtHci,
        Video,
        Inet(Arc<SpinLock<InetSocket>>),
        Fat(String, usize),
    }
    let fast_path = {
        let guard = file.object.lock();
        match &*guard {
            FileObject::Console => Some(FastWrite::Console),
            FileObject::Audio => Some(FastWrite::Audio),
            FileObject::HdmiAudio => Some(FastWrite::HdmiAudio),
            FileObject::UsbAudio => Some(FastWrite::UsbAudio),
            FileObject::Wifi => Some(FastWrite::Wifi),
            FileObject::BtHci => Some(FastWrite::BtHci),
            FileObject::Video => Some(FastWrite::Video),
            FileObject::InetSocket(s) => Some(FastWrite::Inet(s.clone())),
            FileObject::FatFile {
                rel_path, offset, ..
            } => Some(FastWrite::Fat(rel_path.clone(), *offset)),
            _ => None,
        }
    };
    if let Some(target) = fast_path {
        let res = match target {
            FastWrite::Console => {
                drivers::pl011::write_bytes(src);
                drivers::recovery::write(src);
                Ok(src.len())
            }
            FastWrite::Audio => drivers::audio::try_write_pcm(src),
            FastWrite::HdmiAudio => drivers::hdmi_audio::write_pcm(src),
            FastWrite::UsbAudio => drivers::usb_audio::write_pcm(src),
            FastWrite::Wifi => drivers::cyw43::write_control(src),
            FastWrite::BtHci => drivers::bt_hci::write_hci(src),
            FastWrite::Video => drivers::mmal::write_h264(src).map_err(|_| -errno::EIO),
            FastWrite::Inet(sock) => sock.lock().try_send(src, None),
            FastWrite::Fat(rel, off) => {
                file.require_backing_writable()?;
                let n = drivers::sdhost::write_file(&rel, off, src)?;
                let refreshed = drivers::sdhost::open_file_id(&rel).ok();
                if let FileObject::FatFile { offset, handle, .. } = &mut *file.object.lock() {
                    *offset += n;
                    *handle = refreshed;
                }
                Ok(n)
            }
        };
        return file.record_write_result(res);
    }

    let res = {
        let mut obj = file.object.lock();
        match &mut *obj {
            FileObject::Console
            | FileObject::Audio
            | FileObject::HdmiAudio
            | FileObject::UsbAudio
            | FileObject::Wifi
            | FileObject::BtHci
            | FileObject::Video
            | FileObject::InetSocket(_)
            | FileObject::FatFile { .. } => unreachable!(),
            FileObject::Null | FileObject::Tty1 | FileObject::Camera => Ok(src.len()),
            FileObject::V3d => {
                if src.len() != 12 {
                    return Err(-errno::EINVAL);
                }
                let code = u32::from_le_bytes(src[0..4].try_into().unwrap_or_default());
                let unif = u32::from_le_bytes(src[4..8].try_into().unwrap_or_default());
                let ulen = u32::from_le_bytes(src[8..12].try_into().unwrap_or_default());
                let _ = drivers::v3d::submit_qpu(code, unif, ulen)?;
                Ok(12)
            }
            FileObject::UsbBlock { offset } => {
                let n = drivers::usb_storage::write_at(*offset, src)?;
                *offset += n;
                Ok(n)
            }
            FileObject::GpioChip => {
                let cmd = core::str::from_utf8(src).map_err(|_| -errno::EINVAL)?;
                drivers::gpio::user_command(cmd)?;
                Ok(src.len())
            }
            FileObject::I2c { addr } => {
                if *addr == 0 {
                    Err(-errno::EINVAL)
                } else {
                    drivers::i2c::transfer_write(*addr, src)
                }
            }
            FileObject::Spi { mode, speed_hz, .. } => {
                drivers::spi::transfer(0, *mode, *speed_hz, src, &mut [])
            }
            FileObject::Framebuffer { offset } => {
                let n = drivers::fb::write_at(*offset, src);
                *offset += n;
                Ok(n)
            }
            FileObject::Ext4File {
                volume,
                ino,
                offset,
            } => {
                let flags = ext4_write_flags(file)?;
                file.require_backing_writable()?;
                let (start, count) = volume.write(*ino, *offset, src, flags)?;
                *offset = start + count;
                Ok(count)
            }
            FileObject::MemFile { mount, ino, offset } => {
                let mut guard = VFS.lock();
                let vfs = guard.as_mut().ok_or(-errno::EBADF)?;
                file.require_writable(vfs)?;
                let fs = vfs.memfs_mut(*mount).ok_or(-errno::EBADF)?;
                let n = fs.write_at(*ino, *offset, src)?;
                *offset += n;
                Ok(n)
            }
            FileObject::SdBlock {
                minor,
                offset,
                claim,
            } => {
                let claim = claim.as_mut().ok_or(-errno::EBADF)?;
                let count = update::slot_write(*minor, claim, *offset, src)?;
                *offset += count;
                Ok(count)
            }
            FileObject::Watchdog { .. } => {
                ext4_write_flags(file)?;
                update::watchdog_write(src)
            }
            FileObject::BootEnv { offset } => {
                ext4_write_flags(file)?;
                let count = update::bootenv_write(*offset, src)?;
                *offset += count;
                Ok(count)
            }
            FileObject::SyntheticFile { .. }
            | FileObject::Dir { .. }
            | FileObject::PipeRead(_)
            | FileObject::Evdev { .. }
            | FileObject::Epoll(_) => Err(-errno::EBADF),
            FileObject::PipeWrite(pipe) => {
                let mut g = pipe.lock();
                if g.readers == 0 {
                    return Err(-errno::EPIPE);
                }
                let n = g.buf.write(src);
                if n == 0 && !src.is_empty() {
                    Err(-errno::EAGAIN)
                } else {
                    Ok(n)
                }
            }
            FileObject::UnixSocket(sock) => sock.lock().send(src, None),
            FileObject::EventFd(efd) => efd.lock().try_write(src),
            FileObject::PtyMaster(pty) => pty.lock().master_write(src),
            FileObject::PtySlave(pty) => pty.lock().slave_write(src),
        }
    };
    file.record_write_result(res)
}

fn ext4_write_flags(file: &OpenFile) -> Result<u32, i64> {
    let flags = file.status_flags.lock().get();
    if flags & open_flags::O_PATH != 0 || flags & open_flags::O_ACCMODE == open_flags::O_RDONLY {
        Err(-errno::EBADF)
    } else {
        Ok(flags)
    }
}

/// Flush pending writes on the filesystem backing an open descriptor.
///
/// # Errors
/// Returns an error for an invalid descriptor or failed commit.
pub fn sync_file(file: &OpenFile) -> Result<(), i64> {
    if file.is_path_only() {
        return Err(-errno::EBADF);
    }
    match &*file.object.lock() {
        FileObject::Ext4File { volume, .. }
        | FileObject::Dir {
            backing: DirBacking::Ext4(volume, _),
            ..
        } => volume.sync(),
        FileObject::FatFile { .. }
        | FileObject::SdBlock { .. }
        | FileObject::BootEnv { .. }
        | FileObject::Dir {
            backing: DirBacking::Data,
            ..
        } => drivers::sdhost::sync(),
        _ => Ok(()),
    }
}

/// Commit pending ext4 data and flush the legacy SD backend.
pub fn sync_all() {
    if let Some(vfs) = VFS.lock().as_ref() {
        for backend in vfs.filesystems.values() {
            if let Backend::Ext4(volume) = backend
                && let Err(error) = volume.sync()
            {
                crate::kprintln!("HATOS-kernel: ext4 sync failed: {error}");
            }
        }
    }
    if let Err(error) = drivers::sdhost::sync() {
        crate::kprintln!("HATOS-kernel: SD sync failed: {error}");
    }
}

/// Commit ext4 transactions that have exceeded their age limit.
pub fn poll_periodic() {
    let time = ext4::write_time();
    if let Some(vfs) = VFS.lock().as_ref() {
        for backend in vfs.filesystems.values() {
            if let Backend::Ext4(volume) = backend
                && let Some(mut fs) = volume.fs.try_lock()
                && let Err(error) = fs.sync_if_due(time)
            {
                crate::kprintln!("HATOS-kernel: ext4 periodic sync failed: {error}");
            }
        }
    }
}

/// Update timestamps by path on a writable ext4 mount.
///
/// # Errors
/// Returns an error for an invalid path, permissions, or a timestamp update.
pub fn set_times_path(
    path: &PathRequest,
    follow: bool,
    times: [Option<kernel_core::abi::Timespec>; 2],
    current: bool,
) -> Result<(), i64> {
    let guard = VFS.lock();
    let vfs = guard.as_ref().ok_or(-errno::ENOENT)?;
    let node = vfs.resolve(path, follow)?;
    vfs.require_writable(node.mount)?;
    if let Some(Backend::Ext4(volume)) = vfs.filesystems.get(&vfs.filesystem(&node)?) {
        return volume.set_times(ext4::node_id(&node.vnode)?, times, current);
    }
    Err(-errno::EOPNOTSUPP)
}

/// Update timestamps by descriptor on a writable ext4 mount.
///
/// # Errors
/// Returns an error for an invalid descriptor, permissions, or a timestamp update.
pub fn set_times_fd(
    file: &OpenFile,
    times: [Option<kernel_core::abi::Timespec>; 2],
    current: bool,
) -> Result<(), i64> {
    if file.is_path_only() {
        return Err(-errno::EBADF);
    }
    match &*file.object.lock() {
        FileObject::Ext4File { volume, ino, .. }
        | FileObject::Dir {
            backing: DirBacking::Ext4(volume, ino),
            ..
        } => {
            file.require_backing_writable()?;
            volume.set_times(*ino, times, current)
        }
        _ => Err(-errno::EOPNOTSUPP),
    }
}

/// True when `write(2)` on this descriptor must complete in full or fail
/// (raw slot and boot-environment nodes), never return a short count.
#[must_use]
pub fn is_raw_write_file(file: &OpenFile) -> bool {
    update::is_raw_write_node(&file.object.lock())
}
