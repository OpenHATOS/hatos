//! Mounted Virtual Filesystem (`/`, `/run` bounded `tmpfs`, `/proc`, `/sys`, `/dev`, `/dev/pts`)
//! and per-process file descriptor table.

use crate::{
    KERNEL_VERSION, arch, drivers,
    ipc::{self, EpollInstance, EventFd, Pipe, PtyPair, UnixSocket},
    mm,
    net::{self, InetSocket},
    sched,
    sync::{IrqSpinLock, SpinLock},
};
use alloc::{
    collections::{BTreeMap, BTreeSet},
    format,
    string::{String, ToString},
    sync::Arc,
    vec::Vec,
};
use bitflags::bitflags;
use core::{
    fmt::Write,
    sync::atomic::{AtomicU64, Ordering},
};
use kernel_core::{
    abi::{Stat, StatFs, d_type, errno, file_mode, open_flags, poll, seek},
    vfs::{DirEntry, InodeId, InodeKind, MemFs, normalize_path},
};

mod sd;

const TMPFS_MAGIC: u64 = 0x0102_1994;
const ROOTFS_MAGIC: u64 = 0x8584_58f6;
const PROC_MAGIC: u64 = 0x9fa0;
const SYSFS_MAGIC: u64 = 0x6265_6572;
const RUN_MAX_BYTES: u64 = 64 * 1024 * 1024;

/// Which backing filesystem owns a path.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MountPoint {
    Root,
    Run,
    Proc,
    Sys,
    Dev,
}

bitflags! {
    /// Bitmask of mounted kernel virtual filesystems.
    #[derive(Debug, Clone, Copy, Default)]
    pub struct MountedFs: u8 {
        const PROC   = 1 << 0;
        const SYS    = 1 << 1;
        const DEV    = 1 << 2;
        const RUN    = 1 << 3;
        const DEVPTS = 1 << 4;
    }
}

/// Kernel-wide mounted filesystem state.
pub struct VfsState {
    pub root: MemFs,
    pub run: MemFs,
    pub bootargs: String,
    pub mounted: MountedFs,
}

impl VfsState {
    fn new() -> Self {
        Self {
            root: MemFs::new(1, ROOTFS_MAGIC, None),
            run: MemFs::new(2, TMPFS_MAGIC, Some(RUN_MAX_BYTES)),
            bootargs: String::new(),
            mounted: MountedFs::empty(),
        }
    }

    fn classify<'a>(&self, abs_path: &'a str) -> (MountPoint, &'a str) {
        if self.mounted.contains(MountedFs::RUN)
            && (abs_path == "/run" || abs_path.starts_with("/run/"))
        {
            let sub = abs_path.strip_prefix("/run").unwrap_or("");
            return (MountPoint::Run, if sub.is_empty() { "/" } else { sub });
        }
        if self.mounted.contains(MountedFs::PROC)
            && (abs_path == "/proc" || abs_path.starts_with("/proc/"))
        {
            let sub = abs_path.strip_prefix("/proc").unwrap_or("");
            return (MountPoint::Proc, if sub.is_empty() { "/" } else { sub });
        }
        if self.mounted.contains(MountedFs::SYS)
            && (abs_path == "/sys" || abs_path.starts_with("/sys/"))
        {
            let sub = abs_path.strip_prefix("/sys").unwrap_or("");
            return (MountPoint::Sys, if sub.is_empty() { "/" } else { sub });
        }
        if self.mounted.contains(MountedFs::DEV)
            && (abs_path == "/dev" || abs_path.starts_with("/dev/"))
        {
            let sub = abs_path.strip_prefix("/dev").unwrap_or("");
            return (MountPoint::Dev, if sub.is_empty() { "/" } else { sub });
        }
        (MountPoint::Root, abs_path)
    }

    fn memfs_mut(&mut self, mount: MountPoint) -> Option<&mut MemFs> {
        match mount {
            MountPoint::Root => Some(&mut self.root),
            MountPoint::Run => Some(&mut self.run),
            _ => None,
        }
    }

    fn memfs(&self, mount: MountPoint) -> Option<&MemFs> {
        match mount {
            MountPoint::Root => Some(&self.root),
            MountPoint::Run => Some(&self.run),
            _ => None,
        }
    }
}

static VFS: IrqSpinLock<Option<VfsState>> = IrqSpinLock::new(None);

/// Unpack the embedded CPIO initramfs into the root RAM filesystem and record `bootargs`.
///
/// # Panics
/// Panics if the embedded CPIO archive is corrupted.
pub fn init(initramfs: &[u8], bootargs: &str, prepared: Option<(MemFs, usize)>) -> usize {
    let mut state = VfsState::new();
    state.bootargs = bootargs.to_string();
    let count = if let Some((root, count)) = prepared {
        state.root = root;
        count
    } else if initramfs.is_empty() {
        0
    } else {
        state
            .root
            .unpack_cpio(initramfs)
            .expect("embedded initramfs CPIO must be valid")
    };
    let _ = state.root.mkdir("/data", 0o755);
    *VFS.lock() = Some(state);
    count
}

fn strip_data_path(abs_path: &str) -> Option<&str> {
    if !drivers::sdhost::is_mounted() {
        return None;
    }
    if abs_path == "/data" {
        Some("/")
    } else {
        abs_path.strip_prefix("/data")
    }
}

/// Read an entire file from root/run `MemFs` (used by `execve` to load ELF64 executables).
///
/// # Errors
/// Returns `-ENOENT` or `-EISDIR`.
pub fn read_file_bytes(abs_path: &str) -> Result<Vec<u8>, i64> {
    let guard = VFS.lock();
    let vfs = guard.as_ref().ok_or(-errno::ENOENT)?;
    let (mount, sub) = vfs.classify(abs_path);
    let fs = vfs.memfs(mount).ok_or(-errno::ENOENT)?;
    let ino = fs.lookup(sub)?;
    let inode = fs.inode(ino).ok_or(-errno::ENOENT)?;
    match &inode.kind {
        InodeKind::File(data) => Ok(data.clone()),
        _ => Err(-errno::EISDIR),
    }
}

/// Handle Linux `mount(source, target, fstype, flags, data)`.
///
/// # Errors
/// Returns `-ENOENT` or `-EINVAL`.
pub fn mount(target: &str, fstype: &str, data: &str) -> Result<(), i64> {
    let mut guard = VFS.lock();
    let vfs = guard.as_mut().ok_or(-errno::EINVAL)?;
    let norm = normalize_path("/", target);
    match (fstype, norm.as_str()) {
        ("proc", "/proc") => vfs.mounted.insert(MountedFs::PROC),
        ("sysfs", "/sys") => vfs.mounted.insert(MountedFs::SYS),
        ("devtmpfs", "/dev") => vfs.mounted.insert(MountedFs::DEV),
        ("tmpfs", "/run") => {
            if vfs.mounted.contains(MountedFs::RUN) {
                return Err(-errno::EBUSY);
            }
            let cap =
                kernel_core::vfs::parse_tmpfs_size(data, RUN_MAX_BYTES).unwrap_or(RUN_MAX_BYTES);
            vfs.run = MemFs::new(2, TMPFS_MAGIC, Some(cap));
            vfs.mounted.insert(MountedFs::RUN);
        }
        ("devpts", "/dev/pts") => vfs.mounted.insert(MountedFs::DEVPTS),
        _ => return Err(-errno::EINVAL),
    }
    Ok(())
}

/// Backing storage identity for an open directory descriptor.
#[derive(Clone, Copy)]
pub enum DirBacking {
    MemFs(MountPoint, InodeId),
    Data,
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
        mount: MountPoint,
        ino: InodeId,
        offset: usize,
    },
    FatFile {
        rel_path: String,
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
        abs_path: String,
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

/// Shared open file description (duplicated across `dup`/`fork`).
pub struct OpenFile {
    pub object: IrqSpinLock<FileObject>,
    pub status_flags: IrqSpinLock<kernel_core::vfs::OpenFlags>,
    /// Incremented whenever non-blocking I/O observes `EAGAIN`, resetting `EPOLLET` latches.
    pub io_seq: AtomicU64,
}

impl OpenFile {
    #[must_use]
    pub fn new(object: FileObject, status_flags: u32) -> Arc<Self> {
        Arc::new(Self {
            object: IrqSpinLock::new(object),
            status_flags: IrqSpinLock::new(kernel_core::vfs::OpenFlags::new(status_flags)),
            io_seq: AtomicU64::new(0),
        })
    }

    #[must_use]
    pub fn is_nonblocking(&self) -> bool {
        (self.status_flags.lock().get() & open_flags::O_NONBLOCK) != 0
    }

    /// Record an `EAGAIN` transition so edge-triggered `epoll` re-arms on the next readiness event.
    pub fn bump_io_seq(&self) {
        self.io_seq.fetch_add(1, Ordering::Relaxed);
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

    /// Reserve an open descriptor before performing filesystem side effects.
    pub fn reserve_open(&mut self) -> Option<i32> {
        let fd =
            (0..1024).find(|fd| !self.entries.contains_key(fd) && !self.reserved.contains(fd))?;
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

    /// Allocate the lowest unused descriptor >= `min_fd`.
    pub fn insert_from(&mut self, min_fd: i32, file: Arc<OpenFile>, cloexec: bool) -> i32 {
        let mut fd = min_fd.max(0);
        while self.entries.contains_key(&fd) || self.reserved.contains(&fd) {
            fd += 1;
        }
        self.entries.insert(fd, FdEntry { file, cloexec });
        fd
    }

    /// Install `file` at exact descriptor `fd`, closing any previous descriptor there.
    pub fn insert_at(&mut self, fd: i32, file: Arc<OpenFile>, cloexec: bool) {
        self.entries.insert(fd, FdEntry { file, cloexec });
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

    pub fn close(&mut self, fd: i32) -> Result<(), i64> {
        self.entries.remove(&fd).map(|_| ()).ok_or(-errno::EBADF)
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

/// Resolve a path relative to `dirfd` (or `cwd` if `AT_FDCWD`).
///
/// # Errors
/// Returns `-EBADF` if `dirfd` is invalid.
pub fn resolve_at(fds: &FdTable, cwd: &str, dirfd: i32, raw_path: &str) -> Result<String, i64> {
    if raw_path.starts_with('/') {
        return Ok(normalize_path("/", raw_path));
    }
    if dirfd == open_flags::AT_FDCWD {
        return Ok(normalize_path(cwd, raw_path));
    }
    let entry = fds.get(dirfd).ok_or(-errno::EBADF)?;
    let obj = entry.file.object.lock();
    let FileObject::Dir { abs_path, .. } = &*obj else {
        return Err(-errno::ENOTDIR);
    };
    Ok(normalize_path(abs_path, raw_path))
}

/// Open a file, directory, or device at normalized `abs_path`.
///
/// # Errors
/// Returns negated Linux errno on failure.
#[expect(
    clippy::too_many_lines,
    reason = "Direct lock-free dispatch for synthetic /proc and /dev nodes before VFS lock"
)]
pub fn open_path(abs_path: &str, flags: u32, mode: u32) -> Result<Arc<OpenFile>, i64> {
    if abs_path == "/proc/self/stat" {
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
    if abs_path == "/proc/wifi" {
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
    if abs_path == "/proc/vchiq" {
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
    if abs_path == "/proc/video" {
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
    if abs_path == "/dev/video0" {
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
    if let Some(rel) = strip_data_path(abs_path) {
        return open_data(rel, abs_path, flags);
    }
    let mut guard = VFS.lock();
    let vfs = guard.as_mut().ok_or(-errno::ENOENT)?;
    let (mount, sub) = vfs.classify(abs_path);

    match mount {
        MountPoint::Proc => open_proc(vfs, sub, abs_path, flags),
        MountPoint::Sys if sd::is_sys_path(sub) => sd::open_sys(sub, abs_path, flags),
        MountPoint::Sys => open_sys(sub, abs_path, flags),
        MountPoint::Dev => open_dev(vfs, sub, abs_path, flags),
        MountPoint::Root | MountPoint::Run => {
            let fs = vfs.memfs_mut(mount).ok_or(-errno::ENOENT)?;
            let create = (flags & open_flags::O_CREAT) != 0;
            let excl = (flags & open_flags::O_EXCL) != 0;
            let trunc = (flags & open_flags::O_TRUNC) != 0;
            let want_dir = (flags & open_flags::O_DIRECTORY) != 0;

            let ino = match fs.lookup(sub) {
                Ok(existing) => {
                    if create && excl {
                        return Err(-errno::EEXIST);
                    }
                    existing
                }
                Err(e) if e == -errno::ENOENT && create => {
                    let ino = fs.create_file(sub, mode & 0o777, false)?;
                    let cred = sched::current_cred();
                    fs.set_created_owner(ino, cred.euid, cred.egid);
                    ino
                }
                Err(err) => return Err(err),
            };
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
                        abs_path: abs_path.to_string(),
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
    }
}

fn open_data(rel_path: &str, abs_path: &str, flags: u32) -> Result<Arc<OpenFile>, i64> {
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
                abs_path: abs_path.to_string(),
                backing: DirBacking::Data,
            },
            flags,
        ));
    }
    if trunc {
        drivers::sdhost::truncate_file(rel_path, 0)?;
    }
    let offset = if (flags & open_flags::O_APPEND) != 0 {
        usize::try_from(drivers::sdhost::stat(rel_path)?.st_size.max(0)).unwrap_or(0)
    } else {
        0
    };
    Ok(OpenFile::new(
        FileObject::FatFile {
            rel_path: rel_path.to_string(),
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

fn generate_proc_bytes(vfs: &VfsState, sub: &str) -> Option<Vec<u8>> {
    match sub {
        "/cmdline" => Some(format!("{}\n", vfs.bootargs).into_bytes()),
        "/version" => Some(format!("{KERNEL_VERSION}\n").into_bytes()),
        "/cpuinfo" => {
            let mut out = String::new();
            let count = arch::smp::online_count().max(1);
            for cpu in 0..count {
                let _ = write!(
                    out,
                    "processor\t: {cpu}\nBogoMIPS\t: 125.00\nFeatures\t: fp asimd evtstrm crc32 cpuid\nCPU implementer\t: 0x41\nCPU architecture: 8\nCPU variant\t: 0x0\nCPU part\t: 0xd03\nCPU revision\t: 4\n\n"
                );
            }
            Some(out.into_bytes())
        }
        "/meminfo" => {
            let (total, free) = mm::memory_bytes();
            let total_kb = total / 1024;
            let free_kb = free / 1024;
            Some(
                format!(
                    "MemTotal:       {total_kb:>8} kB\nMemFree:        {free_kb:>8} kB\nMemAvailable:   {free_kb:>8} kB\n"
                )
                .into_bytes(),
            )
        }
        "/stat" => {
            let total_ticks: u64 = (0..arch::smp::online_count().max(1))
                .map(|c| arch::smp::cpu(c).timer_ticks.load(Ordering::Relaxed))
                .sum();
            let busy = total_ticks / 10;
            let idle = total_ticks.saturating_sub(busy);
            Some(format!("cpu  {busy} 0 0 {idle} 0 0 0 0 0 0\n").into_bytes())
        }
        "/uptime" => {
            let ms = drivers::timer::uptime_ns() / 1_000_000;
            let secs = ms / 1000;
            let centis = (ms % 1000) / 10;
            Some(format!("{secs}.{centis:02} {secs}.{centis:02}\n").into_bytes())
        }
        _ => None,
    }
}

#[allow(clippy::too_many_lines)]
fn open_proc(vfs: &VfsState, sub: &str, abs_path: &str, flags: u32) -> Result<Arc<OpenFile>, i64> {
    if sub == "/" {
        let entries = Vec::from([
            DirEntry {
                ino: 1,
                name: ".".into(),
                kind: d_type::DT_DIR,
            },
            DirEntry {
                ino: 1,
                name: "..".into(),
                kind: d_type::DT_DIR,
            },
            DirEntry {
                ino: 2,
                name: "cmdline".into(),
                kind: d_type::DT_REG,
            },
            DirEntry {
                ino: 3,
                name: "version".into(),
                kind: d_type::DT_REG,
            },
            DirEntry {
                ino: 4,
                name: "cpuinfo".into(),
                kind: d_type::DT_REG,
            },
            DirEntry {
                ino: 5,
                name: "meminfo".into(),
                kind: d_type::DT_REG,
            },
            DirEntry {
                ino: 6,
                name: "stat".into(),
                kind: d_type::DT_REG,
            },
            DirEntry {
                ino: 7,
                name: "uptime".into(),
                kind: d_type::DT_REG,
            },
            DirEntry {
                ino: 8,
                name: "net".into(),
                kind: d_type::DT_DIR,
            },
            DirEntry {
                ino: 11,
                name: "audio".into(),
                kind: d_type::DT_REG,
            },
            DirEntry {
                ino: 12,
                name: "storage".into(),
                kind: d_type::DT_REG,
            },
            DirEntry {
                ino: 25,
                name: "partitions".into(),
                kind: d_type::DT_REG,
            },
            DirEntry {
                ino: 13,
                name: "wifi".into(),
                kind: d_type::DT_REG,
            },
            DirEntry {
                ino: 16,
                name: "thermal".into(),
                kind: d_type::DT_REG,
            },
            DirEntry {
                ino: 17,
                name: "gpio".into(),
                kind: d_type::DT_REG,
            },
            DirEntry {
                ino: 18,
                name: "i2c".into(),
                kind: d_type::DT_REG,
            },
            DirEntry {
                ino: 19,
                name: "spi".into(),
                kind: d_type::DT_REG,
            },
            DirEntry {
                ino: 20,
                name: "bluetooth".into(),
                kind: d_type::DT_REG,
            },
            DirEntry {
                ino: 21,
                name: "usb".into(),
                kind: d_type::DT_REG,
            },
            DirEntry {
                ino: 22,
                name: "v3d".into(),
                kind: d_type::DT_REG,
            },
            DirEntry {
                ino: 23,
                name: "camera".into(),
                kind: d_type::DT_REG,
            },
            DirEntry {
                ino: 24,
                name: "vmstat".into(),
                kind: d_type::DT_REG,
            },
        ]);
        return Ok(OpenFile::new(
            FileObject::Dir {
                entries,
                index: 0,
                stat: synthetic_stat(1, 3, file_mode::S_IFDIR | 0o555, 0),
                abs_path: abs_path.to_string(),
                backing: DirBacking::Synthetic,
            },
            flags,
        ));
    }
    if sub == "/net" {
        let entries = Vec::from([
            DirEntry {
                ino: 8,
                name: ".".into(),
                kind: d_type::DT_DIR,
            },
            DirEntry {
                ino: 1,
                name: "..".into(),
                kind: d_type::DT_DIR,
            },
            DirEntry {
                ino: 9,
                name: "ip".into(),
                kind: d_type::DT_REG,
            },
        ]);
        return Ok(OpenFile::new(
            FileObject::Dir {
                entries,
                index: 0,
                stat: synthetic_stat(8, 3, file_mode::S_IFDIR | 0o555, 0),
                abs_path: abs_path.to_string(),
                backing: DirBacking::Synthetic,
            },
            flags,
        ));
    }
    if sub == "/net/ip" {
        let data = net::status_text().into_bytes();
        let stat = synthetic_stat(9, 3, file_mode::S_IFREG | 0o444, data.len());
        return Ok(OpenFile::new(
            FileObject::SyntheticFile {
                data,
                offset: 0,
                stat,
            },
            flags,
        ));
    }
    if sub == "/audio" {
        let data = drivers::audio::status_text().into_bytes();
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
    if sub == "/partitions" {
        let data = sd::partitions_text().into_bytes();
        let stat = synthetic_stat(25, 3, file_mode::S_IFREG | 0o444, data.len());
        return Ok(OpenFile::new(
            FileObject::SyntheticFile {
                data,
                offset: 0,
                stat,
            },
            flags,
        ));
    }
    if sub == "/storage" {
        let data = drivers::sdhost::status_text().into_bytes();
        let stat = synthetic_stat(12, 3, file_mode::S_IFREG | 0o444, data.len());
        return Ok(OpenFile::new(
            FileObject::SyntheticFile {
                data,
                offset: 0,
                stat,
            },
            flags,
        ));
    }
    if sub == "/thermal" {
        let data = drivers::thermal::status_text().into_bytes();
        let stat = synthetic_stat(16, 3, file_mode::S_IFREG | 0o444, data.len());
        return Ok(OpenFile::new(
            FileObject::SyntheticFile {
                data,
                offset: 0,
                stat,
            },
            flags,
        ));
    }
    if sub == "/gpio" {
        let data = drivers::gpio::status_text().into_bytes();
        let stat = synthetic_stat(17, 3, file_mode::S_IFREG | 0o444, data.len());
        return Ok(OpenFile::new(
            FileObject::SyntheticFile {
                data,
                offset: 0,
                stat,
            },
            flags,
        ));
    }
    if sub == "/i2c" {
        let data = drivers::i2c::status_text().into_bytes();
        let stat = synthetic_stat(18, 3, file_mode::S_IFREG | 0o444, data.len());
        return Ok(OpenFile::new(
            FileObject::SyntheticFile {
                data,
                offset: 0,
                stat,
            },
            flags,
        ));
    }
    if sub == "/spi" {
        let data = drivers::spi::status_text().into_bytes();
        let stat = synthetic_stat(19, 3, file_mode::S_IFREG | 0o444, data.len());
        return Ok(OpenFile::new(
            FileObject::SyntheticFile {
                data,
                offset: 0,
                stat,
            },
            flags,
        ));
    }
    if sub == "/bluetooth" {
        let data = drivers::bt_hci::status_text().into_bytes();
        let stat = synthetic_stat(20, 3, file_mode::S_IFREG | 0o444, data.len());
        return Ok(OpenFile::new(
            FileObject::SyntheticFile {
                data,
                offset: 0,
                stat,
            },
            flags,
        ));
    }
    if sub == "/usb" {
        let data = drivers::usb_storage::usb_status_text().into_bytes();
        let stat = synthetic_stat(21, 3, file_mode::S_IFREG | 0o444, data.len());
        return Ok(OpenFile::new(
            FileObject::SyntheticFile {
                data,
                offset: 0,
                stat,
            },
            flags,
        ));
    }
    if sub == "/v3d" {
        let data = drivers::v3d::status_text().into_bytes();
        let stat = synthetic_stat(22, 3, file_mode::S_IFREG | 0o444, data.len());
        return Ok(OpenFile::new(
            FileObject::SyntheticFile {
                data,
                offset: 0,
                stat,
            },
            flags,
        ));
    }
    if sub == "/camera" {
        let data = drivers::camera::status_text().into_bytes();
        let stat = synthetic_stat(23, 3, file_mode::S_IFREG | 0o444, data.len());
        return Ok(OpenFile::new(
            FileObject::SyntheticFile {
                data,
                offset: 0,
                stat,
            },
            flags,
        ));
    }
    if sub == "/vmstat" {
        let data = crate::mm::vmstat_text().into_bytes();
        let stat = synthetic_stat(24, 3, file_mode::S_IFREG | 0o444, data.len());
        return Ok(OpenFile::new(
            FileObject::SyntheticFile {
                data,
                offset: 0,
                stat,
            },
            flags,
        ));
    }
    let data = generate_proc_bytes(vfs, sub).ok_or(-errno::ENOENT)?;
    let stat = synthetic_stat(10, 3, file_mode::S_IFREG | 0o444, data.len());
    Ok(OpenFile::new(
        FileObject::SyntheticFile {
            data,
            offset: 0,
            stat,
        },
        flags,
    ))
}

fn open_sys(sub: &str, abs_path: &str, flags: u32) -> Result<Arc<OpenFile>, i64> {
    let net_entries: &[(&str, u8)] = match (net::has_eth0(), net::has_wlan0()) {
        (true, true) => &[
            ("lo", d_type::DT_DIR),
            ("eth0", d_type::DT_DIR),
            ("wlan0", d_type::DT_DIR),
        ],
        (true, false) => &[("lo", d_type::DT_DIR), ("eth0", d_type::DT_DIR)],
        (false, true) => &[("lo", d_type::DT_DIR), ("wlan0", d_type::DT_DIR)],
        (false, false) => &[("lo", d_type::DT_DIR)],
    };
    let classes = [
        ("thermal", d_type::DT_DIR),
        ("net", d_type::DT_DIR),
        ("block", d_type::DT_DIR),
        ("input", d_type::DT_DIR),
    ];
    let class_entries = &classes[..if drivers::hid::is_enabled() { 4 } else { 3 }];
    let dir_entries: Option<&[(&str, u8)]> = match sub {
        "/" => Some(&[("class", d_type::DT_DIR)]),
        "/class" => Some(class_entries),
        "/class/net" => Some(net_entries),
        "/class/net/lo" => Some(&[]),
        "/class/net/eth0" if net::has_eth0() => Some(&[]),
        "/class/net/wlan0" if net::has_wlan0() => Some(&[]),
        "/class/input" if drivers::hid::is_enabled() => {
            Some(&[("event0", d_type::DT_DIR), ("event1", d_type::DT_DIR)])
        }
        "/class/input/event0" | "/class/input/event1" if drivers::hid::is_enabled() => {
            Some(&[("device", d_type::DT_DIR)])
        }
        "/class/input/event0/device" | "/class/input/event1/device"
            if drivers::hid::is_enabled() =>
        {
            Some(&[("name", d_type::DT_REG)])
        }
        "/class/thermal" => Some(&[("thermal_zone0", d_type::DT_DIR)]),
        "/class/thermal/thermal_zone0" => {
            Some(&[("type", d_type::DT_REG), ("temp", d_type::DT_REG)])
        }
        _ => None,
    };
    if let Some(items) = dir_entries {
        let mut entries = Vec::with_capacity(items.len() + 2);
        entries.push(DirEntry {
            ino: 1,
            name: ".".into(),
            kind: d_type::DT_DIR,
        });
        entries.push(DirEntry {
            ino: 1,
            name: "..".into(),
            kind: d_type::DT_DIR,
        });
        for (idx, &(name, kind)) in items.iter().enumerate() {
            entries.push(DirEntry {
                ino: (idx + 2) as u64,
                name: name.into(),
                kind,
            });
        }
        return Ok(OpenFile::new(
            FileObject::Dir {
                entries,
                index: 0,
                stat: synthetic_stat(1, 4, file_mode::S_IFDIR | 0o555, 0),
                abs_path: abs_path.to_string(),
                backing: DirBacking::Synthetic,
            },
            flags,
        ));
    }
    let data = match sub {
        "/class/thermal/thermal_zone0/type" => b"cpu-thermal\n".to_vec(),
        "/class/thermal/thermal_zone0/temp" => {
            let temp = drivers::mailbox::get_temperature_millicelsius().unwrap_or(25_000);
            format!("{temp}\n").into_bytes()
        }
        "/class/input/event0/device/name" if drivers::hid::is_enabled() => {
            format!("{}\n", drivers::hid::device_name(0).unwrap_or("keyboard")).into_bytes()
        }
        "/class/input/event1/device/name" if drivers::hid::is_enabled() => {
            format!("{}\n", drivers::hid::device_name(1).unwrap_or("pointer")).into_bytes()
        }
        _ => return Err(-errno::ENOENT),
    };
    let stat = synthetic_stat(20, 4, file_mode::S_IFREG | 0o444, data.len());
    Ok(OpenFile::new(
        FileObject::SyntheticFile {
            data,
            offset: 0,
            stat,
        },
        flags,
    ))
}

#[expect(
    clippy::too_many_lines,
    reason = "Flat synthetic /dev device-node dispatch table"
)]
fn open_dev(vfs: &VfsState, sub: &str, abs_path: &str, flags: u32) -> Result<Arc<OpenFile>, i64> {
    if let Some(minor) = sd::node_minor(sub) {
        return sd::open_device(minor, flags);
    }
    match sub {
        "/" => {
            let mut entries = Vec::from([
                DirEntry {
                    ino: 1,
                    name: ".".into(),
                    kind: d_type::DT_DIR,
                },
                DirEntry {
                    ino: 1,
                    name: "..".into(),
                    kind: d_type::DT_DIR,
                },
                DirEntry {
                    ino: 2,
                    name: "null".into(),
                    kind: d_type::DT_CHR,
                },
                DirEntry {
                    ino: 3,
                    name: "console".into(),
                    kind: d_type::DT_CHR,
                },
                DirEntry {
                    ino: 4,
                    name: "ttyAMA0".into(),
                    kind: d_type::DT_CHR,
                },
                DirEntry {
                    ino: 5,
                    name: "tty1".into(),
                    kind: d_type::DT_CHR,
                },
                DirEntry {
                    ino: 7,
                    name: "ptmx".into(),
                    kind: d_type::DT_CHR,
                },
                DirEntry {
                    ino: 9,
                    name: "input".into(),
                    kind: d_type::DT_DIR,
                },
            ]);
            if drivers::fb::info().is_some() {
                entries.push(DirEntry {
                    ino: 8,
                    name: "fb0".into(),
                    kind: d_type::DT_CHR,
                });
            }
            if drivers::audio::is_ready() {
                entries.push(DirEntry {
                    ino: 10,
                    name: "audio".into(),
                    kind: d_type::DT_CHR,
                });
            }
            if drivers::hdmi_audio::is_ready() {
                entries.push(DirEntry {
                    ino: 16,
                    name: "audio-hdmi".into(),
                    kind: d_type::DT_CHR,
                });
            }
            if drivers::cyw43::is_ready() {
                entries.push(DirEntry {
                    ino: 11,
                    name: "wifi".into(),
                    kind: d_type::DT_CHR,
                });
            }
            if drivers::mmal::is_ready() {
                entries.push(DirEntry {
                    ino: 12,
                    name: "video0".into(),
                    kind: d_type::DT_CHR,
                });
            }
            entries.push(DirEntry {
                ino: 13,
                name: "gpiochip0".into(),
                kind: d_type::DT_CHR,
            });
            if drivers::i2c::is_ready() {
                entries.push(DirEntry {
                    ino: 14,
                    name: "i2c-1".into(),
                    kind: d_type::DT_CHR,
                });
            }
            if drivers::spi::is_ready() {
                entries.push(DirEntry {
                    ino: 15,
                    name: "spidev0.0".into(),
                    kind: d_type::DT_CHR,
                });
            }
            if drivers::bt_hci::is_ready() {
                entries.push(DirEntry {
                    ino: 17,
                    name: "hci0".into(),
                    kind: d_type::DT_CHR,
                });
            }
            entries.extend(sd::dev_entries());
            if drivers::usb_storage::is_ready() {
                entries.push(DirEntry {
                    ino: 18,
                    name: "sda".into(),
                    kind: d_type::DT_CHR,
                });
            }
            if drivers::usb_audio::is_ready() {
                entries.push(DirEntry {
                    ino: 19,
                    name: "audio-usb".into(),
                    kind: d_type::DT_CHR,
                });
            }
            if drivers::v3d::is_ready() {
                entries.push(DirEntry {
                    ino: 22,
                    name: "v3d".into(),
                    kind: d_type::DT_CHR,
                });
            }
            if drivers::camera::is_ready() {
                entries.push(DirEntry {
                    ino: 23,
                    name: "camera0".into(),
                    kind: d_type::DT_CHR,
                });
            }
            if vfs.mounted.contains(MountedFs::DEVPTS) {
                entries.push(DirEntry {
                    ino: 6,
                    name: "pts".into(),
                    kind: d_type::DT_DIR,
                });
            }
            Ok(OpenFile::new(
                FileObject::Dir {
                    entries,
                    index: 0,
                    stat: synthetic_stat(1, 5, file_mode::S_IFDIR | 0o755, 0),
                    abs_path: abs_path.to_string(),
                    backing: DirBacking::Synthetic,
                },
                flags,
            ))
        }
        "/pts" => {
            let mut entries = Vec::from([
                DirEntry {
                    ino: 6,
                    name: ".".into(),
                    kind: d_type::DT_DIR,
                },
                DirEntry {
                    ino: 1,
                    name: "..".into(),
                    kind: d_type::DT_DIR,
                },
            ]);
            for idx in ipc::pty::active_indices() {
                entries.push(DirEntry {
                    ino: 100 + u64::from(idx),
                    name: format!("{idx}"),
                    kind: d_type::DT_CHR,
                });
            }
            Ok(OpenFile::new(
                FileObject::Dir {
                    entries,
                    index: 0,
                    stat: synthetic_stat(6, 5, file_mode::S_IFDIR | 0o755, 0),
                    abs_path: abs_path.to_string(),
                    backing: DirBacking::Synthetic,
                },
                flags,
            ))
        }
        "/null" => Ok(OpenFile::new(FileObject::Null, flags)),
        "/console" | "/ttyAMA0" => Ok(OpenFile::new(FileObject::Console, flags)),
        "/tty1" => Ok(OpenFile::new(FileObject::Tty1, flags)),
        "/fb0" => {
            if drivers::fb::info().is_some() {
                Ok(OpenFile::new(FileObject::Framebuffer { offset: 0 }, flags))
            } else {
                Err(-errno::ENOENT)
            }
        }
        "/audio" if drivers::audio::is_ready() => {
            drivers::audio::reset_stream();
            Ok(OpenFile::new(FileObject::Audio, flags))
        }
        "/audio-hdmi" if drivers::hdmi_audio::is_ready() => {
            Ok(OpenFile::new(FileObject::HdmiAudio, flags))
        }
        "/audio-usb" if drivers::usb_audio::is_ready() => {
            Ok(OpenFile::new(FileObject::UsbAudio, flags))
        }
        "/wifi" if drivers::cyw43::is_ready() => Ok(OpenFile::new(FileObject::Wifi, flags)),
        "/hci0" if drivers::bt_hci::is_ready() => Ok(OpenFile::new(FileObject::BtHci, flags)),
        "/sda" if drivers::usb_storage::is_ready() => {
            Ok(OpenFile::new(FileObject::UsbBlock { offset: 0 }, flags))
        }
        "/v3d" if drivers::v3d::is_ready() => Ok(OpenFile::new(FileObject::V3d, flags)),
        "/camera0" if drivers::camera::is_ready() => Ok(OpenFile::new(FileObject::Camera, flags)),
        "/gpiochip0" => Ok(OpenFile::new(FileObject::GpioChip, flags)),
        "/i2c-1" if drivers::i2c::is_ready() => {
            Ok(OpenFile::new(FileObject::I2c { addr: 0 }, flags))
        }
        "/spidev0.0" if drivers::spi::is_ready() => Ok(OpenFile::new(
            FileObject::Spi {
                mode: 0,
                speed_hz: 1_000_000,
                bits: 8,
            },
            flags,
        )),
        "/input" => {
            let mut entries = Vec::from([
                DirEntry {
                    ino: 9,
                    name: ".".into(),
                    kind: d_type::DT_DIR,
                },
                DirEntry {
                    ino: 1,
                    name: "..".into(),
                    kind: d_type::DT_DIR,
                },
            ]);
            if drivers::hid::is_enabled() {
                entries.push(DirEntry {
                    ino: 20,
                    name: "event0".into(),
                    kind: d_type::DT_CHR,
                });
                entries.push(DirEntry {
                    ino: 21,
                    name: "event1".into(),
                    kind: d_type::DT_CHR,
                });
            }
            Ok(OpenFile::new(
                FileObject::Dir {
                    entries,
                    index: 0,
                    stat: synthetic_stat(9, 5, file_mode::S_IFDIR | 0o755, 0),
                    abs_path: abs_path.to_string(),
                    backing: DirBacking::Synthetic,
                },
                flags,
            ))
        }
        "/input/event0" if drivers::hid::is_enabled() => {
            Ok(OpenFile::new(FileObject::Evdev { index: 0 }, flags))
        }
        "/input/event1" if drivers::hid::is_enabled() => {
            Ok(OpenFile::new(FileObject::Evdev { index: 1 }, flags))
        }
        "/ptmx" => Ok(OpenFile::new(
            FileObject::PtyMaster(ipc::pty::alloc_pty()?),
            flags,
        )),
        other => {
            if let Some(num_str) = other.strip_prefix("/pts/")
                && let Ok(idx) = num_str.parse::<u32>()
            {
                let pty = ipc::pty::open_slave(idx)?;
                return Ok(OpenFile::new(FileObject::PtySlave(pty), flags));
            }
            Err(-errno::ENOENT)
        }
    }
}

/// Stat any normalized path (following symlinks on the final component).
///
/// # Errors
/// Returns `-ENOENT` if the path does not exist.
pub fn stat_path(abs_path: &str) -> Result<Stat, i64> {
    stat_path_ex(abs_path, true)
}

/// Stat any normalized path with optional final-symlink following (`AT_SYMLINK_NOFOLLOW`).
///
/// # Errors
/// Returns `-ENOENT` if the path does not exist.
#[expect(
    clippy::too_many_lines,
    reason = "Flat synthetic stat dispatch across Root, Run, Proc, Sys, and Dev mounts"
)]
pub fn stat_path_ex(abs_path: &str, follow_links: bool) -> Result<Stat, i64> {
    if abs_path == "/proc/self/stat" {
        let data = sched::current_proc_stat();
        return Ok(synthetic_stat(
            11,
            3,
            file_mode::S_IFREG | 0o444,
            data.len(),
        ));
    }
    if abs_path == "/proc/wifi" {
        let data = drivers::cyw43::status_text();
        return Ok(synthetic_stat(
            13,
            3,
            file_mode::S_IFREG | 0o444,
            data.len(),
        ));
    }
    if abs_path == "/proc/vchiq" {
        let data = drivers::vchiq::proc_status();
        return Ok(synthetic_stat(
            14,
            3,
            file_mode::S_IFREG | 0o444,
            data.len(),
        ));
    }
    if abs_path == "/proc/video" {
        let data = drivers::mmal::proc_status();
        return Ok(synthetic_stat(
            15,
            3,
            file_mode::S_IFREG | 0o444,
            data.len(),
        ));
    }
    if let Some(rel) = strip_data_path(abs_path) {
        return drivers::sdhost::stat(rel);
    }
    let guard = VFS.lock();
    let vfs = guard.as_ref().ok_or(-errno::ENOENT)?;
    let (mount, sub) = vfs.classify(abs_path);
    match mount {
        MountPoint::Root | MountPoint::Run => {
            let fs = vfs.memfs(mount).ok_or(-errno::ENOENT)?;
            let ino = if follow_links {
                fs.lookup(sub)?
            } else {
                fs.lookup_nofollow(sub)?
            };
            fs.stat(ino)
        }
        MountPoint::Proc => {
            if sub == "/" || sub == "/net" || sub == "/self" {
                Ok(synthetic_stat(1, 3, file_mode::S_IFDIR | 0o555, 0))
            } else if sub == "/self/exe" {
                Ok(synthetic_stat(8, 3, file_mode::S_IFLNK | 0o777, 16))
            } else if sub == "/net/ip" {
                let data = net::status_text();
                Ok(synthetic_stat(9, 3, file_mode::S_IFREG | 0o444, data.len()))
            } else if sub == "/audio" {
                let data = drivers::audio::status_text();
                Ok(synthetic_stat(
                    11,
                    3,
                    file_mode::S_IFREG | 0o444,
                    data.len(),
                ))
            } else if sub == "/partitions" {
                Ok(synthetic_stat(
                    25,
                    3,
                    file_mode::S_IFREG | 0o444,
                    sd::partitions_text().len(),
                ))
            } else if sub == "/storage" {
                let data = drivers::sdhost::status_text();
                Ok(synthetic_stat(
                    12,
                    3,
                    file_mode::S_IFREG | 0o444,
                    data.len(),
                ))
            } else if sub == "/thermal" {
                let data = drivers::thermal::status_text();
                Ok(synthetic_stat(
                    16,
                    3,
                    file_mode::S_IFREG | 0o444,
                    data.len(),
                ))
            } else if sub == "/gpio" {
                let data = drivers::gpio::status_text();
                Ok(synthetic_stat(
                    17,
                    3,
                    file_mode::S_IFREG | 0o444,
                    data.len(),
                ))
            } else if sub == "/i2c" {
                let data = drivers::i2c::status_text();
                Ok(synthetic_stat(
                    18,
                    3,
                    file_mode::S_IFREG | 0o444,
                    data.len(),
                ))
            } else if sub == "/spi" {
                let data = drivers::spi::status_text();
                Ok(synthetic_stat(
                    19,
                    3,
                    file_mode::S_IFREG | 0o444,
                    data.len(),
                ))
            } else if sub == "/bluetooth" {
                let data = drivers::bt_hci::status_text();
                Ok(synthetic_stat(
                    20,
                    3,
                    file_mode::S_IFREG | 0o444,
                    data.len(),
                ))
            } else if sub == "/usb" {
                let data = drivers::usb_storage::usb_status_text();
                Ok(synthetic_stat(
                    21,
                    3,
                    file_mode::S_IFREG | 0o444,
                    data.len(),
                ))
            } else if sub == "/v3d" {
                let data = drivers::v3d::status_text();
                Ok(synthetic_stat(
                    22,
                    3,
                    file_mode::S_IFREG | 0o444,
                    data.len(),
                ))
            } else if sub == "/camera" {
                let data = drivers::camera::status_text();
                Ok(synthetic_stat(
                    23,
                    3,
                    file_mode::S_IFREG | 0o444,
                    data.len(),
                ))
            } else if sub == "/vmstat" {
                let data = crate::mm::vmstat_text();
                Ok(synthetic_stat(
                    24,
                    3,
                    file_mode::S_IFREG | 0o444,
                    data.len(),
                ))
            } else {
                let data = generate_proc_bytes(vfs, sub).ok_or(-errno::ENOENT)?;
                Ok(synthetic_stat(
                    10,
                    3,
                    file_mode::S_IFREG | 0o444,
                    data.len(),
                ))
            }
        }
        MountPoint::Sys => match sub {
            _ if sd::is_sys_path(sub) => sd::stat_sys(sub),
            "/"
            | "/class"
            | "/class/net"
            | "/class/net/lo"
            | "/class/thermal"
            | "/class/thermal/thermal_zone0" => {
                Ok(synthetic_stat(1, 4, file_mode::S_IFDIR | 0o555, 0))
            }
            "/class/net/eth0" if net::has_eth0() => {
                Ok(synthetic_stat(2, 4, file_mode::S_IFDIR | 0o555, 0))
            }
            "/class/net/wlan0" if net::has_wlan0() => {
                Ok(synthetic_stat(4, 4, file_mode::S_IFDIR | 0o555, 0))
            }
            "/class/input"
            | "/class/input/event0"
            | "/class/input/event1"
            | "/class/input/event0/device"
            | "/class/input/event1/device"
                if drivers::hid::is_enabled() =>
            {
                Ok(synthetic_stat(3, 4, file_mode::S_IFDIR | 0o555, 0))
            }
            "/class/input/event0/device/name" if drivers::hid::is_enabled() => Ok(synthetic_stat(
                22,
                4,
                file_mode::S_IFREG | 0o444,
                drivers::hid::device_name(0).map_or(0, |s| s.len() + 1),
            )),
            "/class/input/event1/device/name" if drivers::hid::is_enabled() => Ok(synthetic_stat(
                23,
                4,
                file_mode::S_IFREG | 0o444,
                drivers::hid::device_name(1).map_or(0, |s| s.len() + 1),
            )),
            "/class/thermal/thermal_zone0/type" => {
                Ok(synthetic_stat(20, 4, file_mode::S_IFREG | 0o444, 12))
            }
            "/class/thermal/thermal_zone0/temp" => {
                Ok(synthetic_stat(21, 4, file_mode::S_IFREG | 0o444, 6))
            }
            _ => Err(-errno::ENOENT),
        },
        MountPoint::Dev => match sub {
            _ if sd::node_minor(sub).is_some() => {
                sd::stat_device(sd::node_minor(sub).ok_or(-errno::ENOENT)?)
            }
            "/" | "/pts" | "/input" => Ok(synthetic_stat(1, 5, file_mode::S_IFDIR | 0o755, 0)),
            "/null" | "/console" | "/ttyAMA0" | "/tty1" | "/ptmx" => {
                Ok(synthetic_stat(2, 5, file_mode::S_IFCHR | 0o666, 0))
            }
            "/fb0" if drivers::fb::info().is_some() => {
                let mut st = synthetic_stat(8, 5, file_mode::S_IFCHR | 0o660, 0);
                st.st_rdev = 29 << 8;
                Ok(st)
            }
            "/audio" if drivers::audio::is_ready() => {
                let mut st = synthetic_stat(10, 5, file_mode::S_IFCHR | 0o666, 0);
                st.st_rdev = (14 << 8) | 4;
                Ok(st)
            }
            "/audio-hdmi" if drivers::hdmi_audio::is_ready() => {
                let mut st = synthetic_stat(16, 5, file_mode::S_IFCHR | 0o666, 0);
                st.st_rdev = (14 << 8) | 5;
                Ok(st)
            }
            "/wifi" if drivers::cyw43::is_ready() => {
                let mut st = synthetic_stat(11, 5, file_mode::S_IFCHR | 0o600, 0);
                st.st_rdev = (10 << 8) | 0xc8;
                Ok(st)
            }
            "/video0" if drivers::mmal::is_ready() => {
                let mut st = synthetic_stat(12, 5, file_mode::S_IFCHR | 0o660, 0);
                st.st_rdev = 81 << 8;
                Ok(st)
            }
            "/gpiochip0" => {
                let mut st = synthetic_stat(13, 5, file_mode::S_IFCHR | 0o660, 0);
                st.st_rdev = 254 << 8;
                Ok(st)
            }
            "/i2c-1" if drivers::i2c::is_ready() => {
                let mut st = synthetic_stat(14, 5, file_mode::S_IFCHR | 0o660, 0);
                st.st_rdev = (89 << 8) | 1;
                Ok(st)
            }
            "/spidev0.0" if drivers::spi::is_ready() => {
                let mut st = synthetic_stat(15, 5, file_mode::S_IFCHR | 0o660, 0);
                st.st_rdev = 153 << 8;
                Ok(st)
            }
            "/hci0" if drivers::bt_hci::is_ready() => {
                let mut st = synthetic_stat(17, 5, file_mode::S_IFCHR | 0o660, 0);
                st.st_rdev = (10 << 8) | 0xc9;
                Ok(st)
            }
            "/sda" if drivers::usb_storage::is_ready() => {
                let sz = usize::try_from(drivers::usb_storage::size_bytes()).unwrap_or(usize::MAX);
                let mut st = synthetic_stat(18, 5, file_mode::S_IFCHR | 0o660, sz);
                st.st_rdev = 8 << 8;
                Ok(st)
            }
            "/audio-usb" if drivers::usb_audio::is_ready() => {
                let mut st = synthetic_stat(19, 5, file_mode::S_IFCHR | 0o666, 0);
                st.st_rdev = (14 << 8) | 6;
                Ok(st)
            }
            "/v3d" if drivers::v3d::is_ready() => {
                let mut st = synthetic_stat(22, 5, file_mode::S_IFCHR | 0o660, 0);
                st.st_rdev = 226 << 8;
                Ok(st)
            }
            "/camera0" if drivers::camera::is_ready() => {
                let mut st = synthetic_stat(23, 5, file_mode::S_IFCHR | 0o660, 0);
                st.st_rdev = (81 << 8) | 1;
                Ok(st)
            }
            "/input/event0" if drivers::hid::is_enabled() => {
                let mut st = synthetic_stat(20, 5, file_mode::S_IFCHR | 0o660, 0);
                st.st_rdev = (13 << 8) | 0x40;
                Ok(st)
            }
            "/input/event1" if drivers::hid::is_enabled() => {
                let mut st = synthetic_stat(21, 5, file_mode::S_IFCHR | 0o660, 0);
                st.st_rdev = (13 << 8) | 0x41;
                Ok(st)
            }
            other => {
                if let Some(num_str) = other.strip_prefix("/pts/")
                    && let Ok(idx) = num_str.parse::<u32>()
                    && ipc::pty::exists(idx)
                {
                    let mut st =
                        synthetic_stat(100 + u64::from(idx), 5, file_mode::S_IFCHR | 0o620, 0);
                    st.st_rdev = (136 << 8) | u64::from(idx & 0xff);
                    return Ok(st);
                }
                Err(-errno::ENOENT)
            }
        },
    }
}

/// Read symbolic link target from rootfs or `/run`.
///
/// # Errors
/// Returns `-ENOENT` or `-EINVAL`.
pub fn readlink_path(abs_path: &str) -> Result<String, i64> {
    let guard = VFS.lock();
    let vfs = guard.as_ref().ok_or(-errno::ENOENT)?;
    let (mount, sub) = vfs.classify(abs_path);
    let fs = vfs.memfs(mount).ok_or(-errno::EINVAL)?;
    fs.readlink(sub)
}

/// Create a symbolic link at normalized `abs_path`.
///
/// # Errors
/// Returns `-EEXIST`, `-ENOENT`, or `-EACCES`.
pub fn symlink_path(abs_path: &str, target: &str) -> Result<(), i64> {
    let mut guard = VFS.lock();
    let vfs = guard.as_mut().ok_or(-errno::ENOENT)?;
    let (mount, sub) = vfs.classify(abs_path);
    let fs = vfs.memfs_mut(mount).ok_or(-errno::EACCES)?;
    let ino = fs.create_symlink(sub, target)?;
    let cred = sched::current_cred();
    fs.set_created_owner(ino, cred.euid, cred.egid);
    Ok(())
}

/// Rename/move an entry within the same mount (`renameat` / `renameat2`).
///
/// # Errors
/// Returns `-ENOENT`, `-EINVAL`, or `-EACCES`.
pub fn rename_path(old_abs: &str, new_abs: &str, flags: u64) -> Result<(), i64> {
    if let (Some(old_rel), Some(new_rel)) = (strip_data_path(old_abs), strip_data_path(new_abs)) {
        return drivers::sdhost::rename(old_rel, new_rel, flags);
    }
    if strip_data_path(old_abs).is_some() || strip_data_path(new_abs).is_some() {
        return Err(-errno::EINVAL);
    }
    let mut guard = VFS.lock();
    let vfs = guard.as_mut().ok_or(-errno::ENOENT)?;
    let (old_m, old_sub) = vfs.classify(old_abs);
    let (new_m, new_sub) = vfs.classify(new_abs);
    if old_m != new_m {
        return Err(-errno::EINVAL);
    }
    let fs = vfs.memfs_mut(old_m).ok_or(-errno::EACCES)?;
    fs.rename_with_flags(old_sub, new_sub, flags)
}

/// Return `StatFs` for a normalized path (reports 64 MiB bounded `/run` capacity).
///
/// # Errors
/// Returns `-ENOENT` if the VFS is uninitialized.
pub fn statfs_path(abs_path: &str) -> Result<StatFs, i64> {
    if strip_data_path(abs_path).is_some() {
        return Ok(drivers::sdhost::statfs());
    }
    let guard = VFS.lock();
    let vfs = guard.as_ref().ok_or(-errno::ENOENT)?;
    let (mount, _) = vfs.classify(abs_path);
    match mount {
        MountPoint::Run => Ok(vfs.run.statfs()),
        MountPoint::Root => Ok(vfs.root.statfs()),
        MountPoint::Proc => Ok(StatFs {
            f_type: PROC_MAGIC,
            f_bsize: 4096,
            f_frsize: 4096,
            f_namelen: 255,
            ..StatFs::default()
        }),
        MountPoint::Sys | MountPoint::Dev => Ok(StatFs {
            f_type: SYSFS_MAGIC,
            f_bsize: 4096,
            f_frsize: 4096,
            f_namelen: 255,
            ..StatFs::default()
        }),
    }
}

/// Create a directory at normalized `abs_path`.
///
/// # Errors
/// Returns `-EEXIST`, `-ENOENT`, or `-EACCES`.
pub fn mkdir_path(abs_path: &str, mode: u32) -> Result<(), i64> {
    if let Some(rel) = strip_data_path(abs_path) {
        return drivers::sdhost::mkdir(rel);
    }
    let mut guard = VFS.lock();
    let vfs = guard.as_mut().ok_or(-errno::ENOENT)?;
    let (mount, sub) = vfs.classify(abs_path);
    if mount == MountPoint::Dev && sub == "/pts" {
        return Ok(());
    }
    let fs = vfs.memfs_mut(mount).ok_or(-errno::EACCES)?;
    let ino = fs.mkdir(sub, mode)?;
    let cred = sched::current_cred();
    fs.set_created_owner(ino, cred.euid, cred.egid);
    Ok(())
}

/// Create a Unix socket node at normalized `abs_path`.
///
/// # Errors
/// Returns `-EADDRINUSE`, `-ENOENT`, or `-EACCES`.
pub fn create_socket_node(abs_path: &str) -> Result<(), i64> {
    let mut guard = VFS.lock();
    let vfs = guard.as_mut().ok_or(-errno::ENOENT)?;
    let (mount, sub) = vfs.classify(abs_path);
    let fs = vfs.memfs_mut(mount).ok_or(-errno::EACCES)?;
    match fs.create_socket(sub, 0o700) {
        Ok(ino) => {
            let cred = sched::current_cred();
            fs.set_created_owner(ino, cred.euid, cred.egid);
            Ok(())
        }
        Err(e) if e == -errno::EEXIST => Err(-errno::EADDRINUSE),
        Err(err) => Err(err),
    }
}

/// Unlink a file, socket, or empty directory at normalized `abs_path`.
///
/// # Errors
/// Returns `-ENOENT`, `-EISDIR`, `-ENOTDIR`, or `-ENOTEMPTY`.
pub fn unlink_path(abs_path: &str, rmdir: bool) -> Result<(), i64> {
    if let Some(rel) = strip_data_path(abs_path) {
        return drivers::sdhost::unlink(rel, rmdir);
    }
    let mut guard = VFS.lock();
    let vfs = guard.as_mut().ok_or(-errno::ENOENT)?;
    let (mount, sub) = vfs.classify(abs_path);
    let fs = vfs.memfs_mut(mount).ok_or(-errno::EACCES)?;
    fs.unlink(sub, rmdir)?;
    if !rmdir {
        ipc::unregister_unix_path(abs_path);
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
            let fs = guard
                .as_mut()
                .and_then(|vfs| vfs.memfs_mut(*mount))
                .ok_or(-errno::ENOENT)?;
            fs.chmod(*ino, mode, &sched::current_cred())
        }
        FileObject::FatFile { .. } => Ok(()),
        // FAT32 (/data) and synthetic directories have no mutable POSIX mode bits.
        _ => Err(-errno::EINVAL),
    }
}

/// Update permissions on a normalized path (`fchmodat`).
///
/// # Errors
/// Returns `-ENOENT` if the path does not exist.
pub fn chmod_path(abs_path: &str, mode: u32) -> Result<(), i64> {
    if let Some(rel) = strip_data_path(abs_path) {
        let _ = drivers::sdhost::stat(rel)?;
        return Ok(());
    }
    let mut guard = VFS.lock();
    let vfs = guard.as_mut().ok_or(-errno::ENOENT)?;
    let (mount, sub) = vfs.classify(abs_path);
    if let Some(fs) = vfs.memfs_mut(mount) {
        let ino = fs.lookup(sub)?;
        fs.chmod(ino, mode, &sched::current_cred())?;
    }
    Ok(())
}

/// Read from an open regular/synthetic file at explicit offset (`pread64`).
///
/// # Errors
/// Returns `-ESPIPE` or `-EBADF`.
pub fn pread_file(file: &OpenFile, offset: usize, dst: &mut [u8]) -> Result<usize, i64> {
    let fat_path = {
        let guard = file.object.lock();
        if let FileObject::FatFile { rel_path, .. } = &*guard {
            Some(rel_path.clone())
        } else {
            None
        }
    };
    if let Some(rel) = fat_path {
        return drivers::sdhost::read_file(&rel, offset, dst);
    }
    match &*file.object.lock() {
        FileObject::MemFile { mount, ino, .. } => {
            let guard = VFS.lock();
            let vfs = guard.as_ref().ok_or(-errno::EBADF)?;
            let fs = vfs.memfs(*mount).ok_or(-errno::EBADF)?;
            fs.read_at(*ino, offset, dst)
        }
        FileObject::Framebuffer { .. } => Ok(drivers::fb::read_at(offset, dst)),
        FileObject::SdBlock { minor, .. } => drivers::sdhost::read_at(*minor, offset, dst),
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
        return drivers::sdhost::write_file(&rel, offset, src);
    }
    match &*file.object.lock() {
        FileObject::MemFile { mount, ino, .. } => {
            let mut guard = VFS.lock();
            let vfs = guard.as_mut().ok_or(-errno::EBADF)?;
            let fs = vfs.memfs_mut(*mount).ok_or(-errno::EBADF)?;
            fs.write_at(*ino, offset, src)
        }
        FileObject::Framebuffer { .. } => Ok(drivers::fb::write_at(offset, src)),
        FileObject::SdBlock { .. } => Err(-errno::EBADF),
        _ => Err(-errno::ESPIPE),
    }
}

/// Truncate an open regular file (`ftruncate`).
///
/// # Errors
/// Returns `-EINVAL` or `-ENOSPC`.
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
        return drivers::sdhost::truncate_file(&rel, len);
    }
    match &*file.object.lock() {
        FileObject::MemFile { mount, ino, .. } => {
            let mut guard = VFS.lock();
            let vfs = guard.as_mut().ok_or(-errno::EBADF)?;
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
pub fn lseek_file(file: &OpenFile, offset: i64, whence: u64) -> Result<i64, i64> {
    let fat_info = {
        let guard = file.object.lock();
        if let FileObject::FatFile {
            rel_path,
            offset: off,
        } = &*guard
        {
            Some((rel_path.clone(), *off))
        } else {
            None
        }
    };
    if let Some((rel, cur)) = fat_info {
        let size = usize::try_from(drivers::sdhost::stat(&rel)?.st_size.max(0)).unwrap_or(0);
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
        FileObject::Framebuffer { offset: off } => {
            (*off, drivers::fb::info().map_or(0, |f| f.size))
        }
        FileObject::SdBlock { minor, offset: off } => (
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
        | FileObject::SyntheticFile { offset: off, .. }
        | FileObject::SdBlock { offset: off, .. }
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
            let mut st = synthetic_stat(20 + u64::from(*index), 5, file_mode::S_IFCHR | 0o660, 0);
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
            if (events & poll::POLLIN) != 0 && drivers::pl011::has_rx_data() {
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
        | FileObject::GpioChip
        | FileObject::I2c { .. }
        | FileObject::Spi { .. }
        | FileObject::MemFile { .. }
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
                revents |= poll::POLLHUP;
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
        Fat(String, usize),
    }
    let fast = {
        let guard = file.object.lock();
        match &*guard {
            FileObject::InetSocket(s) => Some(FastRead::Inet(s.clone())),
            FileObject::FatFile { rel_path, offset } => {
                Some(FastRead::Fat(rel_path.clone(), *offset))
            }
            _ => None,
        }
    };
    if let Some(target) = fast {
        return match target {
            FastRead::Inet(sock) => {
                let res = sock.lock().try_recv(dst).map(|(n, _)| n);
                if res == Err(-errno::EAGAIN) || matches!(res, Ok(n) if n < dst.len()) {
                    file.bump_io_seq();
                }
                res
            }
            FastRead::Fat(rel, off) => {
                let n = drivers::sdhost::read_file(&rel, off, dst)?;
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
                let n = drivers::pl011::read_rx(dst);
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
            FileObject::BtHci => drivers::bt_hci::read_hci(dst),
            FileObject::Camera => drivers::camera::read_frame(dst),
            FileObject::SdBlock { minor, offset } => {
                let count = drivers::sdhost::read_at(*minor, *offset, dst)?;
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
    if res == Err(-errno::EAGAIN) || matches!(res, Ok(n) if n < dst.len()) {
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
            FileObject::FatFile { rel_path, offset } => {
                Some(FastWrite::Fat(rel_path.clone(), *offset))
            }
            _ => None,
        }
    };
    if let Some(target) = fast_path {
        let res = match target {
            FastWrite::Console => {
                drivers::pl011::write_bytes(src);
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
                let n = drivers::sdhost::write_file(&rel, off, src)?;
                if let FileObject::FatFile { offset, .. } = &mut *file.object.lock() {
                    *offset += n;
                }
                Ok(n)
            }
        };
        if res == Err(-errno::EAGAIN) || matches!(res, Ok(n) if n < src.len()) {
            file.bump_io_seq();
        }
        return res;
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
            FileObject::MemFile { mount, ino, offset } => {
                let mut guard = VFS.lock();
                let vfs = guard.as_mut().ok_or(-errno::EBADF)?;
                let fs = vfs.memfs_mut(*mount).ok_or(-errno::EBADF)?;
                let n = fs.write_at(*ino, *offset, src)?;
                *offset += n;
                Ok(n)
            }
            FileObject::SdBlock { .. }
            | FileObject::SyntheticFile { .. }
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
    if res == Err(-errno::EAGAIN) || matches!(res, Ok(n) if n < src.len()) {
        file.bump_io_seq();
    }
    res
}
