//! A single-task RAM namespace for the x86 UEFI bring-up.
#![expect(
    unsafe_code,
    reason = "The sole CPU owns its boot namespace and file descriptors"
)]

use super::{
    inotify,
    net::inet::Socket,
    volume::{Volume, Volumes},
};
use alloc::{
    collections::{BTreeMap, BTreeSet, VecDeque},
    rc::Rc,
    string::String,
    vec::Vec,
};
use core::{
    cell::{RefCell, UnsafeCell},
    sync::atomic::{AtomicI64, Ordering},
};
use kernel_core::{
    abi::{
        Flock, Stat, StatFs, Timespec, UCred, epoll, errno, fcntl as fd_cmd, file_mode,
        mount_flags, open_flags, sock,
    },
    cred::Credentials,
    lock::{FileKey, LockKind, LockOwner, LockTable, resolve_byte_range},
    mount::{
        FsId, FsQuery, Loc, MountFlags, MountId, MountSpec, MountTree, NodeKind, ReapSyncFailures,
        VnodeKey, walk_with_search,
    },
    pty::{PTY_COUNT_MAX, PtyPair},
    socket_buffer::{DEFAULT_SIZE, stored_size},
    vfs::{DirEntry, MemFs, parse_tmpfs_size},
};

fn check_access(
    stat: Stat,
    cred: &Credentials,
    read: bool,
    write: bool,
    search: bool,
) -> Result<(), i64> {
    if cred.can_access(stat.st_uid, stat.st_gid, stat.st_mode, read, write, search) {
        Ok(())
    } else {
        Err(-errno::EACCES)
    }
}

fn check_open_access(stat: Stat, flags: u32) -> Result<(), i64> {
    let access = flags & open_flags::O_ACCMODE;
    check_access(
        stat,
        &super::user::current_credentials(),
        access != open_flags::O_WRONLY,
        access != open_flags::O_RDONLY || flags & open_flags::O_TRUNC != 0,
        false,
    )
}

const BOOT_ROOT: FsId = FsId(1);
const FIRST_MOUNT: u32 = 2;
const O_DIRECTORY: u32 = 0x10000;
const O_NOFOLLOW: u32 = 0x20000;
const TMPFS_MAX_BYTES: u64 = 64 * 1024 * 1024;

const DATAGRAM_MAX_BYTES: usize = 64 * 1024;
const DATAGRAM_MAX_QUEUE: usize = 16;

struct Datagram {
    bytes: Vec<u8>,
    sender: Option<String>,
    files: Vec<u64>,
}

struct DatagramSocket {
    seqpacket: bool,
    peer_cred: Option<UCred>,
    shutdown: u8,
    peer: Option<u64>,
    bound: Option<(FsId, u64, String)>,
    queue: VecDeque<Datagram>,
    flags: u32,
    // HATOS: SO_PASSCRED (contract K13). Kept and read back; no credential record is delivered.
    pass_credentials: bool,
    // HATOS: SO_SNDBUF and SO_RCVBUF (contract K25).
    buffers: Buffers,
}

/// The stored send and receive buffer sizes of an AF_UNIX socket (contract K25). They are the
/// values `getsockopt` returns, already doubled as Linux stores them (`stored_size`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Buffers {
    send: u32,
    receive: u32,
}

impl Buffers {
    const DEFAULT: Self = Self {
        send: DEFAULT_SIZE,
        receive: DEFAULT_SIZE,
    };

    /// The stored size for `option`, or `None` when `option` is not a buffer size.
    fn get(self, level: u64, option: u64) -> Option<u32> {
        match (level, option) {
            (sock::SOL_SOCKET, sock::SO_SNDBUF) => Some(self.send),
            (sock::SOL_SOCKET, sock::SO_RCVBUF) => Some(self.receive),
            _ => None,
        }
    }

    /// Stores a request for `level`/`option`. Returns `false` when `option` is not a buffer size.
    fn set(&mut self, level: u64, option: u64, requested: u32) -> bool {
        match (level, option) {
            (sock::SOL_SOCKET, sock::SO_SNDBUF) => self.send = stored_size(requested),
            (sock::SOL_SOCKET, sock::SO_RCVBUF) => self.receive = stored_size(requested),
            _ => return false,
        }
        true
    }
}

impl DatagramSocket {
    fn enqueue(
        &mut self,
        bytes: &[u8],
        sender: Option<String>,
        files: Vec<u64>,
    ) -> Result<usize, i64> {
        if bytes.len() > DATAGRAM_MAX_BYTES {
            return Err(-90);
        }
        if self.queue.len() == DATAGRAM_MAX_QUEUE {
            return Err(-errno::EAGAIN);
        }
        let mut message = Vec::new();
        message
            .try_reserve_exact(bytes.len())
            .map_err(|_| -errno::ENOBUFS)?;
        message.extend_from_slice(bytes);
        self.queue.push_back(Datagram {
            bytes: message,
            sender,
            files,
        });
        Ok(bytes.len())
    }
}

#[derive(Default)]
struct ReceivedPacket {
    count: usize,
    sender: Option<String>,
    descriptors: Vec<i32>,
    flags: i32,
}

const STREAM_CAPACITY: usize = 64 * 1024;
const PIPE_BUF: usize = 4096;
const MAX_RIGHTS_MESSAGES: usize = 64;

struct RightsMessage {
    position: usize,
    files: Vec<u64>,
}

pub(super) const FD_LIMIT: u64 = if cfg!(feature = "x86-cosmic-memory") {
    512
} else {
    128
};

#[derive(Clone, Copy)]
struct Descriptor {
    file: u64,
    close_on_exec: bool,
}

struct EpollWatch {
    fd: u64,
    file: u64,
    events: u32,
    data: u64,
    armed: bool,
    delivered: u32,
}

#[cfg(feature = "x86-installed")]
use kernel_core::block::{self, BlockDevice};

#[cfg(feature = "x86-installed")]
struct UpdateFile {
    device: Rc<RefCell<super::disk::Device>>,
    offset: usize,
    flags: u32,
    rdev: u64,
}

#[cfg(feature = "x86-installed")]
impl UpdateFile {
    fn size(&self) -> usize {
        self.device.borrow().sector_count() as usize * block::SECTOR_SIZE
    }

    fn read_at(&self, offset: usize, output: &mut [u8]) -> Result<usize, i64> {
        if self.flags & open_flags::O_ACCMODE == open_flags::O_WRONLY {
            return Err(-errno::EBADF);
        }
        block::read_bytes(&mut *self.device.borrow_mut(), offset as u64, output)
    }

    fn write_at(&self, offset: usize, input: &[u8]) -> Result<usize, i64> {
        if self.flags & open_flags::O_ACCMODE == open_flags::O_RDONLY {
            return Err(-errno::EBADF);
        }
        self.device
            .borrow_mut()
            .write_update(offset as u64, input)?;
        Ok(input.len())
    }
}

enum File {
    Epoll(VecDeque<EpollWatch>),
    UeventMonitor {
        address: Option<[u32; 2]>,
        flags: u32,
        pass_credentials: bool,
        buffer_size: u32,
    },
    Inotify(inotify::Inotify, u32),
    Signal {
        mask: u64,
        flags: u32,
    },
    EventCounter {
        value: u64,
        semaphore: bool,
        flags: u32,
    },
    Timer {
        timer: super::notify::Timer,
        flags: u32,
    },
    Input(super::ps2::Input, u32),
    Console {
        access: u32,
        status: u32,
        rdev: u64,
    },
    Framebuffer {
        access: u32,
    },
    DrmCard(super::drm::Card),
    Playback(super::pcm::Playback),
    #[cfg(feature = "x86-installed")]
    Update(UpdateFile),
    Memfd(super::memfd::MemFile),
    DmaBuf {
        buffer: alloc::rc::Rc<super::drm::Buffer>,
        access: u32,
    },
    Null {
        access: u32,
    },
    /// `/dev/random` (1:8) and `/dev/urandom` (1:9). HATOS has one RDRAND-backed source for both.
    Random {
        access: u32,
        rdev: u64,
    },
    Stream {
        shutdown: u8,
        peer: Option<u64>,
        peer_cred: Option<UCred>,
        local_name: Option<Rc<[u8]>>,
        rights: VecDeque<RightsMessage>,
        incoming: VecDeque<u8>,
        flags: u32,
        // HATOS: SO_PASSCRED (contract K13). The flag is kept and read back; credential
        // records are not delivered (see kernel-build.md, socket options).
        pass_credentials: bool,
        // HATOS: SO_SNDBUF and SO_RCVBUF (contract K25).
        buffers: Buffers,
    },
    Inet(RefCell<Socket>, u32),
    Datagram(DatagramSocket),
    Listener {
        bound: Option<(FsId, u64)>,
        local_name: Option<Rc<[u8]>>,
        listener_cred: Option<UCred>,
        backlog: Option<usize>,
        pending: VecDeque<u64>,
        flags: u32,
        // HATOS: SO_SNDBUF and SO_RCVBUF (contract K25).
        buffers: Buffers,
    },
    Directory {
        location: Loc,
        /// The filesystem of `location`, whose mount can be in another namespace's tree.
        filesystem: FsId,
        entries: Vec<DirEntry>,
        cursor: usize,
    },
    Regular {
        filesystem: FsId,
        inode: u64,
        offset: usize,
        flags: u32,
        /// Opened on a `noexec` mount.
        noexec: bool,
    },
    Terminal {
        index: u32,
        master: bool,
        access: u32,
        status: u32,
        stat: Stat,
    },
}

fn populate_input_sysfs(volume: &mut MemFs) -> Result<(), i64> {
    use alloc::format;
    use core::fmt::Write;

    volume.mkdir_all("/class/input", 0o755)?;
    volume.mkdir_all("/dev/char", 0o755)?;
    for input in [super::ps2::Input::Keyboard, super::ps2::Input::Pointer] {
        if !input.enabled() {
            continue;
        }
        let minor = input.minor();
        let index = minor - 64;
        let parent = format!("/devices/platform/i8042/serio{index}/input/input{index}");
        let event = format!("{parent}/event{index}");
        volume.mkdir_all(&event, 0o755)?;
        volume.mkdir_all(&format!("{parent}/capabilities"), 0o755)?;
        volume.create_symlink(
            &format!("/class/input/input{index}"),
            &format!("../..{parent}"),
        )?;
        for path in [
            format!("/class/input/event{index}"),
            format!("/dev/char/13:{minor}"),
        ] {
            volume.create_symlink(&path, &format!("../..{event}"))?;
        }
        volume.create_symlink(&format!("{event}/device"), "..")?;
        volume.create_symlink(
            &format!("{parent}/subsystem"),
            "../../../../../../class/input",
        )?;
        volume.create_symlink(
            &format!("{event}/subsystem"),
            "../../../../../../../class/input",
        )?;
        let [bus, vendor, product, version] = input.id();
        for (path, data) in [
            (format!("{parent}/name"), format!("{}\n", input.name())),
            (
                format!("{parent}/phys"),
                format!("{}\n", input.physical_path()),
            ),
            (
                format!("{parent}/uevent"),
                format!(
                    "PRODUCT={bus:x}/{vendor:x}/{product:x}/{version:x}\nNAME=\"{}\"\n",
                    input.name()
                ),
            ),
            (format!("{event}/dev"), format!("13:{minor}\n")),
            (
                format!("{event}/uevent"),
                format!("MAJOR=13\nMINOR={minor}\nDEVNAME=input/event{index}\n"),
            ),
        ] {
            let inode = volume.create_file(&path, 0o444, false)?;
            volume.write_at(inode, 0, data.as_bytes())?;
        }
        for (name, kind) in [
            ("capabilities/ev", Some(0)),
            ("capabilities/key", Some(1)),
            ("capabilities/rel", Some(2)),
            ("capabilities/abs", Some(3)),
            ("properties", None),
        ] {
            let mut words = [0_u8; 40];
            if let Some(kind) = kind {
                input.capabilities(kind, &mut words);
            } else {
                input.properties(&mut words);
            }
            let mut data = alloc::string::String::new();
            for word in words
                .rchunks_exact(8)
                .map(|bytes| u64::from_le_bytes(bytes.try_into().unwrap()))
                .skip_while(|&word| word == 0)
            {
                if !data.is_empty() {
                    data.push(' ');
                }
                write!(data, "{word:x}").unwrap();
            }
            if data.is_empty() {
                data.push('0');
            }
            data.push('\n');
            let inode = volume.create_file(&format!("{parent}/{name}"), 0o444, false)?;
            volume.write_at(inode, 0, data.as_bytes())?;
        }
    }
    Ok(())
}

fn populate_drm_sysfs(volume: &mut MemFs) -> Result<(), i64> {
    let identity = super::display::pci_identity().ok_or(-errno::ENODEV)?;
    let slot = alloc::format!("0000:00:{:02x}.{}", identity.device, identity.function);
    let pci = alloc::format!("/devices/pci0000:00/{slot}");
    let virtio = alloc::format!("{pci}/virtio0");
    let card = alloc::format!("{virtio}/drm/card0");
    volume.mkdir_all(&card, 0o755)?;
    for path in ["/class/drm", "/bus/pci", "/bus/virtio", "/dev/char"] {
        volume.mkdir_all(path, 0o755)?;
    }
    let target = alloc::format!("../..{card}");
    volume.create_symlink("/class/drm/card0", &target)?;
    volume.create_symlink("/dev/char/226:0", &target)?;
    for (path, target) in [
        (
            alloc::format!("{card}/subsystem"),
            "../../../../../../class/drm",
        ),
        (alloc::format!("{card}/device"), "../.."),
        (
            alloc::format!("{virtio}/subsystem"),
            "../../../../bus/virtio",
        ),
        (alloc::format!("{pci}/subsystem"), "../../../bus/pci"),
    ] {
        volume.create_symlink(&path, target)?;
    }
    for (path, contents) in [
        (alloc::format!("{card}/dev"), b"226:0\n".as_slice()),
        (
            alloc::format!("{card}/uevent"),
            b"MAJOR=226\nMINOR=0\nDEVNAME=dri/card0\nDEVTYPE=drm_minor\n".as_slice(),
        ),
    ] {
        let inode = volume.create_file(&path, 0o444, false)?;
        volume.write_at(inode, 0, contents)?;
    }
    for (name, value) in [
        "vendor",
        "device",
        "subsystem_vendor",
        "subsystem_device",
        "revision",
    ]
    .into_iter()
    .zip(
        identity
            .ids
            .into_iter()
            .chain([u16::from(identity.revision)]),
    ) {
        let inode = volume.create_file(&alloc::format!("{pci}/{name}"), 0o444, false)?;
        volume.write_at(inode, 0, alloc::format!("{value:#06x}\n").as_bytes())?;
    }
    let uevent = volume.create_file(&alloc::format!("{pci}/uevent"), 0o444, false)?;
    volume.write_at(
        uevent,
        0,
        alloc::format!("PCI_SLOT_NAME={slot}\n").as_bytes(),
    )?;
    Ok(())
}

fn console_device(rdev: u64, flags: u32) -> Result<File, i64> {
    let access = flags & open_flags::O_ACCMODE;
    let flags = access | (flags & open_flags::O_NONBLOCK);
    match rdev {
        0x0400 | 0x0401 | 0x0440 | 0x0501 => Ok(File::Console {
            access,
            status: flags & open_flags::O_NONBLOCK,
            rdev,
        }),
        0x0d40 if matches!(access, open_flags::O_RDONLY | open_flags::O_RDWR) => {
            Ok(File::Input(super::ps2::Input::Keyboard, flags))
        }
        0x0d41 if matches!(access, open_flags::O_RDONLY | open_flags::O_RDWR) => {
            Ok(File::Input(super::ps2::Input::Pointer, flags))
        }
        0x0d40 | 0x0d41 => Err(-errno::EACCES),
        super::drm::CARD_RDEV if super::display::active() => {
            Ok(File::DrmCard(super::drm::Card::new(access)))
        }
        super::pcm::RDEV if access == open_flags::O_WRONLY => {
            super::pcm::Playback::open().map(File::Playback)
        }
        super::pcm::RDEV => Err(-errno::EACCES),
        0x1d00 => Ok(File::Framebuffer { access }),
        0x0103 => Ok(File::Null { access }),
        _ => Err(-errno::ENODEV),
    }
}

pub(super) const TIOCGPTN: u32 = 0x8004_5430;
pub(super) const TIOCSPTLCK: u32 = 0x4004_5431;

mod mount_ns;
use mount_ns::{NewMount, PrivateMount, SavedTrees};
pub(super) use mount_ns::{mount, pivot_root, umount, unshare_mounts};

struct SuspendedFiles {
    descriptors: BTreeMap<u64, Descriptor>,
    mount_ns: u32,
    cwd: Loc,
    umask: u32,
    executable: String,
}

struct Namespace {
    /// The mount tree of the running process, in mount namespace `mount_ns` (0 is the initial one),
    /// which user namespace `mount_owner` owns. `trees` holds the others (ADR 0011).
    tree: MountTree,
    mount_ns: u32,
    mount_owner: u32,
    trees: SavedTrees,
    next_mount_ns: u32,
    volumes: Volumes,
    sync_failures: ReapSyncFailures,
    files: BTreeMap<u64, File>,
    locks: LockTable,
    descriptors: BTreeMap<u64, Descriptor>,
    cwd: Loc,
    umask: u32,
    executable: String,
    cmdline: Vec<u8>,
    framebuffer: Option<super::gop::Framebuffer>,
    #[cfg(feature = "x86-installed")]
    updates: Option<super::disk::Updates>,
    suspended: BTreeMap<i32, SuspendedFiles>,
    next_file: u64,
    next_fs: u32,
    move_cookie: u32,
    devpts: Option<(FsId, u32)>,
    ptys: BTreeMap<u32, PtyPair>,
    next_pty: u32,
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

pub(super) fn boot_cmdline(root: &Volume) -> Result<Vec<u8>, i64> {
    let inode = match root.lookup_nofollow("/etc/hatos/x86-cmdline") {
        Ok(inode) => inode,
        Err(error) if error == -errno::ENOENT => {
            return Ok(b"hatos.target=console.target\n".to_vec());
        }
        Err(error) => return Err(error),
    };
    let length = usize::try_from(root.stat(inode)?.st_size).map_err(|_| -errno::EINVAL)?;
    if length == 0 || length > 4095 {
        return Err(-errno::EINVAL);
    }
    let mut bytes = alloc::vec![0; length];
    if root.read_at(inode, 0, &mut bytes)? != length
        || core::str::from_utf8(&bytes).is_err()
        || bytes.contains(&0)
    {
        return Err(-errno::EINVAL);
    }
    if !bytes.ends_with(b"\n") {
        bytes.push(b'\n');
    }
    Ok(bytes)
}

pub(super) fn init(
    root: Volume,
    cmdline: Vec<u8>,
    framebuffer: Option<super::gop::Framebuffer>,
    #[cfg(feature = "x86-installed")] updates: Option<super::disk::Updates>,
) {
    let mount = match &root {
        Volume::Memory(_) => spec(BOOT_ROOT, "rootfs", MountFlags::default()),
        Volume::Ext4(_) => {
            let mut mount = spec(
                BOOT_ROOT,
                "ext4",
                MountFlags::from_bits(mount_flags::MS_RDONLY),
            );
            mount.root = VnodeKey::Ino(u64::from(kernel_core::ext4::ROOT_INO));
            mount.source = "nvme".into();
            mount
        }
    };
    let tree = MountTree::new(mount);
    let cwd = tree.root();
    // SAFETY: Boot has exclusive access and no driver starts another CPU.
    unsafe {
        ROOT.0.get().write(Some(Namespace {
            tree,
            mount_ns: 0,
            mount_owner: 0,
            trees: SavedTrees::new(),
            next_mount_ns: 1,
            volumes: Volumes(BTreeMap::from([(BOOT_ROOT, root)])),
            sync_failures: ReapSyncFailures::new(),
            locks: LockTable::new(),
            files: BTreeMap::from([
                (
                    0,
                    File::Console {
                        access: open_flags::O_RDONLY,
                        status: 0,
                        rdev: (5 << 8) | 1,
                    },
                ),
                (
                    1,
                    File::Console {
                        access: open_flags::O_WRONLY,
                        status: 0,
                        rdev: (5 << 8) | 1,
                    },
                ),
            ]),
            descriptors: BTreeMap::from([
                (
                    0,
                    Descriptor {
                        file: 0,
                        close_on_exec: false,
                    },
                ),
                (
                    1,
                    Descriptor {
                        file: 1,
                        close_on_exec: false,
                    },
                ),
                (
                    2,
                    Descriptor {
                        file: 1,
                        close_on_exec: false,
                    },
                ),
            ]),
            cwd,
            umask: 0o022,
            executable: "/init".into(),
            cmdline,
            framebuffer,
            #[cfg(feature = "x86-installed")]
            updates,
            suspended: BTreeMap::new(),
            next_file: 2,
            next_fs: FIRST_MOUNT,
            move_cookie: 0,
            devpts: None,
            ptys: BTreeMap::new(),
            next_pty: 0,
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

fn write_event_counter(value: &mut u64, input: &[u8]) -> Result<usize, i64> {
    let bytes: [u8; 8] = input
        .get(..8)
        .ok_or(-errno::EINVAL)?
        .try_into()
        .map_err(|_| -errno::EINVAL)?;
    let count = u64::from_ne_bytes(bytes);
    if count == u64::MAX {
        return Err(-errno::EINVAL);
    }
    *value = value
        .checked_add(count)
        .filter(|next| *next < u64::MAX)
        .ok_or(-errno::EAGAIN)?;
    Ok(8)
}

/// The generated files of each `/proc/<pid>` directory (contract K27).
const PROCESS_FILES: [&str; 3] = ["stat", "status", "cmdline"];
/// The user-namespace files of a process (ADR 0011). Unlike the others, a task may write them: the mode is open to all, and `userns_file_write` decides.
const NAMESPACE_FILES: [&str; 3] = ["uid_map", "gid_map", "setgroups"];
/// The mount table of the caller's namespace, under the root of the proc filesystem.
const MOUNTINFO: &str = "/self/mountinfo";

/// Whether `path` is the proc root or lies under it, which is when the per-process directories
/// are made current (contract K27).
fn is_proc_path(path: &str) -> bool {
    path == "/proc" || path.starts_with("/proc/")
}

impl Namespace {
    fn lookup(&mut self, path: &str) -> Result<Loc, i64> {
        self.lookup_path(path, true)
    }

    fn lookup_at(&mut self, fd: Option<u64>, path: &str, follow: bool) -> Result<Loc, i64> {
        if path.is_empty() {
            return Err(-errno::ENOENT);
        }
        let root = self.tree.root();
        let start = if path.starts_with('/') {
            root.clone()
        } else if let Some(fd) = fd {
            match self.file(fd)? {
                File::Directory { location, .. } => location.clone(),
                _ => return Err(-errno::ENOTDIR),
            }
        } else {
            self.cwd.clone()
        };
        let cred = super::user::current_credentials();
        walk_with_search(
            &self.tree,
            &root,
            &start,
            path,
            follow,
            &mut self.volumes,
            |volumes, fs, node| {
                let VnodeKey::Ino(inode) = node else {
                    return Err(-errno::EINVAL);
                };
                let node_stat = volumes.get(fs).ok_or(-errno::ENOENT)?.stat(*inode)?;
                check_access(node_stat, &cred, false, false, true)
            },
        )
    }

    fn lookup_path(&mut self, path: &str, follow: bool) -> Result<Loc, i64> {
        self.lookup_at(None, path, follow)
    }

    fn stat_at(&mut self, fd: Option<u64>, path: &str, follow: bool) -> Result<Stat, i64> {
        if let Some(proc) = self.proc_filesystem(fd, path) {
            self.refresh_process_directories(proc)?;
        }
        let location = self.lookup_at(fd, path, follow)?;
        self.stat_location(&location)
    }

    fn stat_location(&self, location: &Loc) -> Result<Stat, i64> {
        let (fs, id) = self.location_inode(location)?;
        self.stat_inode(fs, id)
    }

    fn location_inode(&self, location: &Loc) -> Result<(FsId, u64), i64> {
        let fs = self.tree.spec(location.mount).ok_or(-errno::ENOENT)?.fs;
        let VnodeKey::Ino(id) = location.vnode else {
            return Err(-errno::EINVAL);
        };
        Ok((fs, id))
    }

    fn chmod(&mut self, path: &str, mode: u32) -> Result<(), i64> {
        let location = self.lookup(path)?;
        let (filesystem, inode) = self.location_inode(&location)?;
        self.volume_through(filesystem, location.mount)?.chmod(
            inode,
            mode,
            &super::user::current_credentials(),
        )
    }

    /// The volume that descriptor `fd` is on, for a change to the metadata or size of its file. An
    /// open file does not record its mount, so one opened for reading is refused if any mount of
    /// its filesystem in this namespace is read-only. One opened for writing passed that check.
    fn writable_volume(&mut self, fd: u64) -> Result<(&mut Volume, u64), i64> {
        match self.file(fd)? {
            File::Regular {
                filesystem,
                inode,
                flags,
                ..
            } => {
                let (filesystem, inode) = (*filesystem, *inode);
                if flags & open_flags::O_ACCMODE == open_flags::O_RDONLY
                    && self.tree.mounts_of(filesystem).into_iter().any(|mount| {
                        self.tree
                            .spec(mount)
                            .is_some_and(|spec| spec.flags.bits() & mount_flags::MS_RDONLY != 0)
                    })
                {
                    return Err(-errno::EROFS);
                }
                let volume = self.volumes.get_mut(filesystem).ok_or(-errno::ENOENT)?;
                Ok((volume, inode))
            }
            File::Directory {
                location,
                filesystem,
                ..
            } => {
                let (filesystem, mount) = (*filesystem, location.mount);
                let inode = Self::vnode_inode(&location.vnode)?;
                Ok((self.volume_through(filesystem, mount)?, inode))
            }
            _ => Err(-errno::EINVAL),
        }
    }

    fn stat_inode(&self, filesystem: FsId, inode: u64) -> Result<Stat, i64> {
        let volume = self.volumes.get(filesystem).ok_or(-errno::ENOENT)?;
        // Bind mounts share the same filesystem, even under another mount ID.
        Ok(Stat {
            st_dev: u64::from(filesystem.0),
            ..volume.stat(inode)?
        })
    }

    fn stat_fd(&self, fd: u64) -> Result<Stat, i64> {
        match self.file(fd)? {
            File::Console { rdev, .. } => Ok(Stat {
                st_mode: file_mode::S_IFCHR | 0o600,
                st_nlink: 1,
                st_rdev: *rdev,
                ..Stat::default()
            }),
            File::DmaBuf { buffer, .. } => Ok(Stat {
                st_mode: file_mode::S_IFREG | 0o600,
                st_nlink: 1,
                st_size: i64::try_from(buffer.size()).map_err(|_| -errno::EOVERFLOW)?,
                st_ino: buffer.inode,
                ..Stat::default()
            }),
            #[cfg(feature = "x86-installed")]
            File::Update(file) => Ok(Stat {
                st_mode: file_mode::S_IFCHR | 0o600,
                st_nlink: 1,
                st_rdev: file.rdev,
                st_size: file.size() as i64,
                ..Stat::default()
            }),
            File::Playback(_) => Ok(Stat {
                st_mode: file_mode::S_IFCHR | 0o222,
                st_nlink: 1,
                st_rdev: super::pcm::RDEV,
                ..Stat::default()
            }),
            File::DrmCard(_) => Ok(Stat {
                st_mode: file_mode::S_IFCHR | 0o600,
                st_nlink: 1,
                st_rdev: super::drm::CARD_RDEV,
                ..Stat::default()
            }),
            File::Framebuffer { .. } => Ok(Stat {
                st_mode: file_mode::S_IFCHR | 0o600,
                st_nlink: 1,
                st_rdev: 29 << 8,
                ..Stat::default()
            }),
            File::Null { .. } => Ok(Stat {
                st_mode: file_mode::S_IFCHR | 0o666,
                st_nlink: 1,
                st_rdev: (1 << 8) | 3,
                ..Stat::default()
            }),
            File::Random { rdev, .. } => Ok(Stat {
                st_mode: file_mode::S_IFCHR | 0o666,
                st_nlink: 1,
                st_rdev: *rdev,
                ..Stat::default()
            }),
            File::Input(input, _) => Ok(Stat {
                st_mode: file_mode::S_IFCHR | 0o660,
                st_nlink: 1,
                st_rdev: (13 << 8) | u64::from(input.minor()),
                ..Stat::default()
            }),
            File::Inet(..) | File::UeventMonitor { .. } => Ok(Stat {
                st_mode: file_mode::S_IFSOCK | 0o600,
                st_nlink: 1,
                ..Stat::default()
            }),
            File::Epoll(_)
            | File::Inotify(..)
            | File::Signal { .. }
            | File::EventCounter { .. }
            | File::Timer { .. } => Ok(Stat {
                st_mode: 0o600,
                st_nlink: 1,
                ..Stat::default()
            }),
            File::Memfd(file) => Ok(Stat {
                st_mode: file_mode::S_IFREG | 0o777,
                st_nlink: 0,
                st_ino: file.inode(),
                st_size: i64::try_from(file.length()).map_err(|_| -errno::EOVERFLOW)?,
                ..Stat::default()
            }),
            File::Regular {
                filesystem, inode, ..
            } => self.stat_inode(*filesystem, *inode),
            File::Terminal { stat, .. } => Ok(*stat),
            File::Directory {
                location,
                filesystem,
                ..
            } => self.stat_inode(*filesystem, Self::vnode_inode(&location.vnode)?),
            File::Stream { flags, .. } => Ok(Stat {
                st_mode: if flags & open_flags::O_ACCMODE == open_flags::O_RDWR {
                    file_mode::S_IFSOCK | 0o777
                } else {
                    file_mode::S_IFIFO | 0o600
                },
                st_nlink: 1,
                ..Stat::default()
            }),
            File::Listener {
                bound: Some((fs, inode)),
                ..
            } => self.stat_inode(*fs, *inode),
            File::Listener { .. } => Ok(Stat {
                st_mode: file_mode::S_IFSOCK | 0o777,
                st_nlink: 1,
                ..Stat::default()
            }),
            File::Datagram(socket) => match &socket.bound {
                Some((filesystem, inode, _)) => self.stat_inode(*filesystem, *inode),
                None => Ok(Stat {
                    st_mode: file_mode::S_IFSOCK | 0o777,
                    st_nlink: 1,
                    ..Stat::default()
                }),
            },
        }
    }

    /// Mounts a new filesystem of `kind` on the directory `target` of the active tree.
    fn mount(&mut self, target: &str, request: &NewMount<'_>) -> Result<(), i64> {
        let NewMount {
            kind,
            data,
            restrictions,
            private,
        } = *request;
        let location = self.lookup(target)?;
        let mounted = self.tree.spec(location.mount).ok_or(-errno::ENOENT)?;
        // Linux stacks a new filesystem here. The initial namespace refuses, so that a repeated boot
        // mount cannot hide the first one.
        if self.mount_ns == 0 && location.vnode == mounted.root {
            return Err(-errno::EBUSY);
        }
        if self.volumes.kind(mounted.fs, &location.vnode)? != NodeKind::Directory {
            return Err(-errno::ENOTDIR);
        }
        let id = FsId(self.next_fs);
        let next_fs = self.next_fs.checked_add(1).ok_or(-errno::ENOSPC)?;
        let tmpfs_limit = private.map_or(TMPFS_MAX_BYTES, |private| private.limit);
        let (magic, flags, limit) = match (kind, data) {
            // These two show the devices of the machine, which a user namespace does not own.
            ("devtmpfs" | "sysfs", _) if private.is_some() => return Err(-errno::EPERM),
            ("proc", "") => (0x9fa0, mount_flags::MS_RDONLY, None),
            ("sysfs", "") => (0x6265_6572, mount_flags::MS_RDONLY, None),
            ("devtmpfs", "") => (0x0102_1994, 0, Some(TMPFS_MAX_BYTES)),
            // Pseudo-terminals live in the instance that the initial namespace mounts. Another
            // namespace gets an empty instance of its own.
            ("devpts", _) if self.mount_ns != 0 || self.devpts.is_none() => (0x1cd1, 0, None),
            ("devpts", _) => return Err(-errno::EBUSY),
            ("tmpfs", _) => (
                0x0102_1994,
                0,
                Some(parse_tmpfs_size(data, tmpfs_limit).unwrap_or(tmpfs_limit)),
            ),
            ("proc" | "sysfs" | "devtmpfs", _) => return Err(-errno::EINVAL),
            _ => return Err(-errno::ENOSYS),
        };
        let mut volume = MemFs::new(u64::from(id.0), magic, limit);
        match kind {
            "proc" => {
                volume.mkdir_all("/self", 0o555)?;
                volume.mkdir_all("/self/fd", 0o555)?;
                volume.mkdir_all("/self/task", 0o555)?;
                volume.create_file("/self/stat", 0o444, false)?;
                volume.create_file("/self/status", 0o444, false)?;
                volume.create_file("/self/maps", 0o444, false)?;
                volume.create_file("/self/comm", 0o444, false)?;
                for file in NAMESPACE_FILES {
                    volume.create_file(&alloc::format!("/self/{file}"), 0o666, false)?;
                }
                volume.create_file(MOUNTINFO, 0o444, false)?;
                volume.mkdir_all("/self/ns", 0o555)?;
                for name in ["mnt", "user"] {
                    volume.create_file(&alloc::format!("/self/ns/{name}"), 0o444, false)?;
                }
                // HATOS has no cgroups, so the membership file is empty (contract K16).
                volume.create_file("/self/cgroup", 0o444, false)?;
                // `/proc/sys/crypto/fips_enabled`: the kernel has no FIPS mode (contract K16).
                volume.mkdir_all("/sys/crypto", 0o555)?;
                volume.create_file("/sys/crypto/fips_enabled", 0o444, false)?;
                volume.create_file("/cpuinfo", 0o444, false)?;
                volume.create_file("/meminfo", 0o444, false)?;
                volume.mkdir_all("/net", 0o555)?;
                volume.create_file("/net/ip", 0o444, false)?;
                volume.create_file("/net/route", 0o444, false)?;
                let cmdline = volume.create_file("/cmdline", 0o444, false)?;
                volume.write_at(cmdline, 0, &self.cmdline)?;
            }
            "sysfs" => {
                // This VM path does not enumerate drivers yet. Expose class
                // directories without claiming any devices.
                volume.mkdir_all("/class/block", 0o755)?;
                volume.mkdir_all("/class/net", 0o755)?;
                populate_input_sysfs(&mut volume)?;
                if super::display::active() {
                    populate_drm_sysfs(&mut volume)?;
                }
            }
            "devtmpfs" => {
                volume.create_char_dev("/ptmx", 0o666, 5, 2)?;
                volume.create_char_dev("/tty", 0o666, 5, 0)?;
                volume.create_char_dev("/console", 0o600, 5, 1)?;
                volume.create_char_dev("/tty0", 0o600, 4, 0)?;
                volume.create_char_dev("/tty1", 0o600, 4, 1)?;
                volume.create_char_dev("/ttyS0", 0o600, 4, 64)?;
                volume.create_char_dev("/null", 0o666, 1, 3)?;
                volume.create_char_dev("/random", 0o666, 1, 8)?;
                volume.create_char_dev("/urandom", 0o666, 1, 9)?;
                #[cfg(feature = "x86-installed")]
                if let Some(updates) = &self.updates {
                    volume.create_char_dev("/hatos-bootenv", 0o600, 240, 0)?;
                    let inactive = match updates.running {
                        hatos_boot::boot::BootSlot::A => "/hatos-system-b",
                        hatos_boot::boot::BootSlot::B => "/hatos-system-a",
                    };
                    volume.create_char_dev(inactive, 0o600, 240, 1)?;
                }
                for (input, path) in [
                    (super::ps2::Input::Keyboard, "/input/event0"),
                    (super::ps2::Input::Pointer, "/input/event1"),
                ] {
                    if input.enabled() {
                        volume.mkdir_all("/input", 0o755)?;
                        volume.create_char_dev(path, 0o660, 13, input.minor())?;
                    }
                }
                if super::display::active() {
                    volume.mkdir_all("/dri", 0o755)?;
                    volume.create_char_dev("/dri/card0", 0o600, 226, 0)?;
                }
                if super::pcm::available() {
                    volume.create_char_dev("/hatos-pcm", 0o222, super::pcm::MAJOR, 0)?;
                }
                if self.framebuffer.is_some() {
                    volume.create_char_dev("/fb0", 0o600, 29, 0)?;
                }
            }
            "tmpfs" => {
                // As on Linux, the root belongs to the task that mounts it.
                if let Some(PrivateMount { uid, gid, .. }) = private {
                    volume.chmod(1, 0o1777, &Credentials::root())?;
                    volume.chown(1, uid, gid, &Credentials::root())?;
                }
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
        let pts_mode = if kind == "devpts" {
            let mut mode = 0o600;
            for option in data.split(',').filter(|option| !option.is_empty()) {
                if let Some(value) = option.strip_prefix("mode=") {
                    mode = u32::from_str_radix(value, 8).map_err(|_| -errno::EINVAL)? & 0o777;
                } else if !matches!(option, "ptmxmode=0666" | "newinstance") {
                    return Err(-errno::EINVAL);
                }
            }
            Some(mode)
        } else {
            None
        };
        self.tree.attach(
            location,
            spec(id, kind, MountFlags::from_bits(flags | restrictions)),
        )?;
        self.volumes.0.insert(id, Volume::Memory(volume));
        if let Some(mode) = pts_mode
            && self.mount_ns == 0
        {
            self.devpts = Some((id, mode));
        }
        self.next_fs = next_fs;
        Ok(())
    }

    fn writable_entry(&mut self, fd: Option<u64>, path: &str) -> Result<(FsId, String), i64> {
        self.destination(fd, path).map(|(_, fs, entry)| (fs, entry))
    }

    fn destination(&mut self, fd: Option<u64>, path: &str) -> Result<(MountId, FsId, String), i64> {
        let path = path.trim_end_matches('/');
        let (parent, name) = path.rsplit_once('/').unwrap_or((".", path));
        if matches!(name, "" | "." | "..") {
            return Err(-errno::EEXIST);
        }
        let location = self.lookup_at(fd, if parent.is_empty() { "/" } else { parent }, true)?;
        let mounted = self.tree.spec(location.mount).ok_or(-errno::ENOENT)?;
        if mounted.flags.bits() & mount_flags::MS_RDONLY != 0 {
            return Err(-errno::EROFS);
        }
        let volume = self.volumes.get(mounted.fs).ok_or(-errno::ENOENT)?;
        let VnodeKey::Ino(inode) = location.vnode else {
            return Err(-errno::EINVAL);
        };
        let stat = volume.stat(inode)?;
        if stat.st_mode & file_mode::S_IFMT != file_mode::S_IFDIR {
            return Err(-errno::ENOTDIR);
        }
        check_access(stat, &super::user::current_credentials(), false, true, true)?;
        let parent = volume.node_path(inode)?;
        Ok((
            location.mount,
            mounted.fs,
            alloc::format!("{}/{name}", parent.trim_end_matches('/')),
        ))
    }

    fn replaceable_entry(&mut self, fd: Option<u64>, path: &str) -> Result<(FsId, String), i64> {
        let (fs, entry) = self.writable_entry(fd, path)?;
        let (parent, _) = entry.rsplit_once('/').ok_or(-errno::EINVAL)?;
        let volume = self.volumes.get(fs).ok_or(-errno::ENOENT)?;
        let stat = volume.stat(volume.lookup(if parent.is_empty() { "/" } else { parent })?)?;
        let cred = super::user::current_credentials();
        if stat.st_mode & 0o1000 != 0 && !cred.may_chmod(stat.st_uid) {
            match volume.lookup_nofollow(&entry) {
                Ok(inode) if cred.fsuid != volume.stat(inode)?.st_uid => return Err(-errno::EPERM),
                Err(error) if error != -errno::ENOENT => return Err(error),
                _ => {}
            }
        }
        Ok((fs, entry))
    }

    fn clear_drained_edges(&mut self, fd: u64) {
        let Some(id) = self.descriptors.get(&fd).map(|descriptor| descriptor.file) else {
            return;
        };
        if !self.has_epoll_watch(id) {
            return;
        }
        let Some(open) = self.files.get(&id) else {
            return;
        };
        let ready = poll_open(self, open, 0x7fff).unwrap_or(0);
        let ready = u32::try_from(ready).unwrap_or(0);
        self.retain_delivered_edges(id, ready);
    }

    fn has_epoll_watch(&self, id: u64) -> bool {
        self.files.values().any(|open| {
            matches!(
                open,
                File::Epoll(watches) if watches.iter().any(|watch| watch.file == id)
            )
        })
    }

    /// Rearms read-side `EPOLLET` watches after a read, receive, or accept call.
    ///
    /// On `EAGAIN` the caller just observed an empty descriptor, so `EPOLLIN`/`EPOLLPRI`
    /// must clear unconditionally without re-polling (re-polling a `File::Inet` socket runs
    /// `smoltcp`'s `poll_once`, which can ingest a newly arrived TCP segment and keep
    /// `EPOLLIN` latched in `delivered` while userspace received `EAGAIN`). `File::Inet`
    /// also clears on `Ok` because `smoltcp` has no push callback when new segments arrive.
    fn finish_read_edges(&mut self, fd: u64, eagain: bool) {
        let Some(id) = self.descriptors.get(&fd).map(|descriptor| descriptor.file) else {
            return;
        };
        if eagain || matches!(self.files.get(&id), Some(File::Inet(..))) {
            self.retain_delivered_edges(id, !(epoll::EPOLLIN | epoll::EPOLLPRI));
        } else {
            self.clear_drained_edges(fd);
        }
    }

    /// Rearms write-side `EPOLLET` watches after a write or send call.
    fn finish_write_edges(&mut self, fd: u64, eagain: bool) {
        let Some(id) = self.descriptors.get(&fd).map(|descriptor| descriptor.file) else {
            return;
        };
        if eagain || matches!(self.files.get(&id), Some(File::Inet(..))) {
            self.retain_delivered_edges(id, !epoll::EPOLLOUT);
        } else {
            self.clear_drained_edges(fd);
        }
    }

    fn retain_delivered_edges(&mut self, id: u64, mask: u32) {
        for open in self.files.values_mut() {
            if let File::Epoll(watches) = open {
                for watch in watches.iter_mut().filter(|watch| watch.file == id) {
                    watch.delivered &= mask;
                }
            }
        }
    }

    fn retain_terminal_edges(&mut self, index: u32, master: bool, mask: u32) {
        let targets: Vec<u64> = self
            .files
            .iter()
            .filter_map(|(&id, open)| match open {
                File::Terminal {
                    index: i,
                    master: m,
                    ..
                } if *i == index && *m == master => Some(id),
                _ => None,
            })
            .collect();
        for id in targets {
            self.retain_delivered_edges(id, mask);
        }
    }

    fn emit_watch(&mut self, node: inotify::Node, mask: u32, name: &str, cookie: u32) {
        for file in self.files.values_mut() {
            if let File::Inotify(watches, _) = file {
                watches.notify(node, mask, name, cookie);
            }
        }
    }

    fn emit_entry_watch(&mut self, filesystem: FsId, path: &str, mask: u32, cookie: u32) {
        let Some((parent, name)) = path.rsplit_once('/') else {
            return;
        };
        let parent = if parent.is_empty() { "/" } else { parent };
        if let Some(inode) = self
            .volumes
            .get(filesystem)
            .and_then(|volume| volume.lookup(parent).ok())
        {
            self.emit_watch((filesystem, inode), mask, name, cookie);
        }
    }

    fn unlink(&mut self, fd: Option<u64>, path: &str, directory: bool) -> Result<(), i64> {
        if path.is_empty() {
            return Err(-errno::ENOENT);
        }
        let location = self.lookup_at(fd, path, false)?;
        if self.tree.root_loc(location.mount).as_ref() == Some(&location) {
            return Err(-errno::EBUSY);
        }
        if !directory && path.ends_with('/') {
            return Err(
                if self.stat_location(&location)?.st_mode & file_mode::S_IFMT == file_mode::S_IFDIR
                {
                    -errno::EISDIR
                } else {
                    -errno::ENOTDIR
                },
            );
        }
        let (filesystem, entry) = self.replaceable_entry(fd, path.trim_end_matches('/'))?;
        self.volumes
            .get_mut(filesystem)
            .ok_or(-errno::ENOENT)?
            .unlink(&entry, directory)?;
        self.emit_entry_watch(filesystem, &entry, inotify::DELETE, 0);
        Ok(())
    }

    fn mkdir(&mut self, fd: Option<u64>, path: &str, mode: u32) -> Result<(), i64> {
        if path.is_empty() {
            return Err(-errno::ENOENT);
        }
        let name = path.trim_end_matches('/');
        match self.lookup_at(fd, if name.is_empty() { "/" } else { name }, false) {
            Ok(_) => return Err(-errno::EEXIST),
            Err(error) if error == -errno::ENOENT => {}
            Err(error) => return Err(error),
        }
        let (filesystem, path) = self.writable_entry(fd, path)?;
        let volume = self.volumes.get_mut(filesystem).ok_or(-errno::ENOENT)?;
        let inode = volume.mkdir(&path, mode & 0o777 & !self.umask)?;
        let cred = super::user::current_credentials();
        volume.set_created_owner(inode, cred.fsuid, cred.fsgid);
        self.emit_entry_watch(filesystem, &path, inotify::CREATE | inotify::ISDIR, 0);
        Ok(())
    }

    fn allocate_fd(&self, start: u64) -> Result<u64, i64> {
        (start..super::user::descriptor_limit())
            .find(|fd| !self.descriptors.contains_key(fd))
            .ok_or(-errno::EMFILE)
    }

    fn file(&self, fd: u64) -> Result<&File, i64> {
        let descriptor = self.descriptors.get(&fd).ok_or(-errno::EBADF)?;
        self.files.get(&descriptor.file).ok_or(-errno::EBADF)
    }

    fn file_mut(&mut self, fd: u64) -> Result<&mut File, i64> {
        let descriptor = self.descriptors.get(&fd).ok_or(-errno::EBADF)?;
        self.files.get_mut(&descriptor.file).ok_or(-errno::EBADF)
    }

    fn install(&mut self, fd: u64, file: File, close_on_exec: bool) {
        let id = self.next_file;
        self.next_file += 1;
        self.files.insert(id, file);
        self.descriptors.insert(
            fd,
            Descriptor {
                file: id,
                close_on_exec,
            },
        );
    }

    fn duplicate(&mut self, source: u64, target: u64, close_on_exec: bool) -> Result<(), i64> {
        let source = *self.descriptors.get(&source).ok_or(-errno::EBADF)?;
        if self.descriptors.contains_key(&target) {
            self.close(target)?;
        }
        self.descriptors.insert(
            target,
            Descriptor {
                close_on_exec,
                ..source
            },
        );
        Ok(())
    }

    fn datagram(&mut self, fd: u64) -> Result<&mut DatagramSocket, i64> {
        match self.file_mut(fd)? {
            File::Datagram(socket) => Ok(socket),
            _ => Err(-errno::ENOTSOCK),
        }
    }

    fn bind(&mut self, fd: u64, path: &str) -> Result<(), i64> {
        match self.file(fd)? {
            File::Listener {
                local_name: None, ..
            }
            | File::Datagram(DatagramSocket {
                bound: None,
                peer: None,
                ..
            }) => {}
            File::Listener { .. } | File::Datagram(_) => return Err(-errno::EINVAL),
            File::Stream { flags, .. } if flags & open_flags::O_ACCMODE == open_flags::O_RDWR => {
                return Err(-errno::EINVAL);
            }
            _ => return Err(-errno::ENOTSOCK),
        }
        let (filesystem, entry) = self.writable_entry(None, path)?;
        let volume = self.volumes.get_mut(filesystem).ok_or(-errno::ENOENT)?;
        let inode = volume
            .memory_mut()?
            .create_socket(&entry, 0o777 & !self.umask)
            .map_err(|error| {
                if error == -errno::EEXIST {
                    -errno::EADDRINUSE
                } else {
                    error
                }
            })?;
        let cred = super::user::current_credentials();
        volume.set_created_owner(inode, cred.fsuid, cred.fsgid);
        volume.retain(inode)?;
        match self.file_mut(fd)? {
            File::Listener {
                bound, local_name, ..
            } => {
                *bound = Some((filesystem, inode));
                *local_name = Some(Rc::from(path.as_bytes()));
            }
            File::Datagram(socket) => socket.bound = Some((filesystem, inode, path.into())),
            _ => return Err(-errno::ENOTSOCK),
        }
        Ok(())
    }

    fn bind_abstract(&mut self, fd: u64, name: &[u8]) -> Result<(), i64> {
        match self.file(fd)? {
            File::Listener {
                local_name: None, ..
            } => {}
            File::Listener { .. }
            | File::Stream {
                peer_cred: Some(_), ..
            } => {
                return Err(-errno::EINVAL);
            }
            File::Datagram(_) => return Err(-errno::EOPNOTSUPP),
            _ => return Err(-errno::ENOTSOCK),
        }
        if self.files.values().any(|file| {
            matches!(file, File::Listener { local_name: Some(existing), .. } if existing.as_ref() == name)
        }) {
            return Err(-errno::EADDRINUSE);
        }
        if let File::Listener { local_name, .. } = self.file_mut(fd)? {
            *local_name = Some(Rc::from(name));
        }
        Ok(())
    }

    fn connect(&mut self, fd: u64, name: &[u8], credentials: UCred) -> Result<(), i64> {
        let flags = match self.file(fd)? {
            File::Listener {
                local_name: None,
                flags,
                ..
            } => *flags,
            File::Stream { flags, .. } if flags & open_flags::O_ACCMODE == open_flags::O_RDWR => {
                return Err(-errno::EISCONN);
            }
            File::Listener { .. } => return Err(-errno::EINVAL),
            _ => return Err(-errno::ENOTSOCK),
        };
        let pathname_inode = if name.first() == Some(&0) {
            None
        } else {
            let path = core::str::from_utf8(name).map_err(|_| -errno::EINVAL)?;
            let location = self.lookup(path)?;
            check_access(
                self.stat_location(&location)?,
                &super::user::current_credentials(),
                false,
                true,
                false,
            )?;
            let filesystem = self.tree.spec(location.mount).ok_or(-errno::ENOENT)?.fs;
            let VnodeKey::Ino(inode) = location.vnode else {
                return Err(-errno::ECONNREFUSED);
            };
            Some((filesystem, inode))
        };
        let pending_id = self.next_file;
        let client_id = self.descriptors.get(&fd).ok_or(-errno::EBADF)?.file;
        let (listener_id, pending, limit, server_cred, server_name) = self
            .files
            .iter_mut()
            .find_map(|(&id, file)| match file {
                File::Listener {
                    bound,
                    local_name,
                    backlog: Some(limit),
                    listener_cred: Some(credentials),
                    pending,
                    ..
                } if pathname_inode.map_or_else(
                    || local_name.as_deref() == Some(name),
                    |inode| *bound == Some(inode),
                ) =>
                {
                    Some((id, pending, *limit, *credentials, local_name.clone()))
                }
                _ => None,
            })
            .ok_or(-errno::ECONNREFUSED)?;
        if pending.len() >= limit {
            return Err(-errno::EAGAIN);
        }
        pending.push_back(pending_id);
        self.next_file += 1;
        self.files.insert(
            pending_id,
            File::Stream {
                shutdown: 0,
                peer: Some(client_id),
                peer_cred: Some(credentials),
                local_name: server_name,
                rights: VecDeque::new(),
                incoming: VecDeque::new(),
                flags: open_flags::O_RDWR,
                pass_credentials: false,
                buffers: Buffers::DEFAULT,
            },
        );
        self.files.insert(
            client_id,
            File::Stream {
                shutdown: 0,
                peer: Some(pending_id),
                peer_cred: Some(server_cred),
                local_name: None,
                rights: VecDeque::new(),
                incoming: VecDeque::new(),
                flags: flags | open_flags::O_RDWR,
                pass_credentials: false,
                buffers: Buffers::DEFAULT,
            },
        );
        self.retain_delivered_edges(listener_id, !epoll::EPOLLIN);
        Ok(())
    }

    fn send_datagram(&mut self, fd: u64, path: &str, bytes: &[u8]) -> Result<usize, i64> {
        let sender = self
            .datagram(fd)?
            .bound
            .as_ref()
            .map(|(_, _, name)| name.clone());
        let location = self.lookup(path)?;
        check_access(
            self.stat_location(&location)?,
            &super::user::current_credentials(),
            false,
            true,
            false,
        )?;
        let fs = self.tree.spec(location.mount).ok_or(-errno::ENOENT)?.fs;
        let VnodeKey::Ino(inode) = location.vnode else {
            return Err(-errno::ECONNREFUSED);
        };
        let (target_id, socket) = self
            .files
            .iter_mut()
            .find_map(|(&id, file)| {
                let File::Datagram(socket) = file else {
                    return None;
                };
                let (bound_fs, bound_inode, _) = socket.bound.as_ref()?;
                (*bound_fs == fs && *bound_inode == inode).then_some((id, socket))
            })
            .ok_or(-errno::ECONNREFUSED)?;
        let sent = socket.enqueue(bytes, sender, Vec::new())?;
        self.retain_delivered_edges(target_id, !epoll::EPOLLIN);
        Ok(sent)
    }

    fn send_paired_packet(&mut self, fd: u64, bytes: &[u8], files: Vec<u64>) -> Result<usize, i64> {
        let File::Datagram(socket) = self.file(fd)? else {
            return Err(-errno::ENOTSOCK);
        };
        if socket.shutdown & 2 != 0 {
            return Err(-errno::EPIPE);
        }
        let missing_peer = if socket.seqpacket {
            -errno::EPIPE
        } else {
            -errno::ECONNREFUSED
        };
        let peer = socket.peer.ok_or(-89)?;
        // HATOS: rights in a packet may not reach its receiver, as for a stream (K25).
        if !files.is_empty() && self.queued_rights_reach(&files, peer) {
            return Err(-errno::ETOOMANYREFS);
        }
        let Some(File::Datagram(target)) = self.files.get_mut(&peer) else {
            return Err(missing_peer);
        };
        if target.shutdown & 1 != 0 {
            return Err(-errno::EPIPE);
        }
        let sent = target.enqueue(bytes, None, files)?;
        self.retain_delivered_edges(peer, !epoll::EPOLLIN);
        Ok(sent)
    }

    fn receive_packet(
        &mut self,
        fd: u64,
        output: &mut [u8],
        capacity: usize,
        close_on_exec: bool,
    ) -> Result<ReceivedPacket, i64> {
        let File::Datagram(socket) = self.file(fd)? else {
            return Err(-errno::ENOTSOCK);
        };
        let peer = socket.peer;
        let eof = socket.seqpacket && self.packet_eof(socket);
        let Some(packet) = self.datagram(fd)?.queue.pop_front() else {
            return if eof {
                Ok(ReceivedPacket::default())
            } else {
                Err(-errno::EAGAIN)
            };
        };
        let count = output.len().min(packet.bytes.len());
        output[..count].copy_from_slice(&packet.bytes[..count]);
        let (descriptors, control_truncated) =
            self.install_rights(packet.files, capacity, close_on_exec)?;
        if let Some(peer) = peer {
            self.retain_delivered_edges(peer, !epoll::EPOLLOUT);
        }
        let flags =
            (i32::from(control_truncated) * 8) | (i32::from(count < packet.bytes.len()) * 32);
        Ok(ReceivedPacket {
            count,
            sender: packet.sender,
            descriptors,
            flags,
        })
    }

    fn packet_eof(&self, socket: &DatagramSocket) -> bool {
        socket.shutdown & 1 != 0 || !socket.peer.is_some_and(|peer| {
            matches!(self.files.get(&peer), Some(File::Datagram(target)) if target.shutdown & 2 == 0)
        })
    }

    fn create_watched_file(&mut self, filesystem: FsId, path: &str, mode: u32) -> Result<u64, i64> {
        let volume = self.volumes.get_mut(filesystem).ok_or(-errno::ENOENT)?;
        let inode = volume.create_file(path, mode, false)?;
        let cred = super::user::current_credentials();
        volume.set_created_owner(inode, cred.fsuid, cred.fsgid);
        self.emit_entry_watch(filesystem, path, inotify::CREATE, 0);
        Ok(inode)
    }

    fn lookup_process_root(&mut self, path: &str, follow: bool) -> Result<Option<Loc>, i64> {
        let Some(process) = path
            .strip_prefix("/proc/")
            .and_then(|suffix| suffix.strip_suffix("/root"))
        else {
            return Ok(None);
        };
        let pid = if process == "self" {
            super::user::current_pid()
        } else if let Ok(pid) = process.parse::<i32>()
            && pid > 0
            && process.bytes().all(|byte| byte.is_ascii_digit())
        {
            pid
        } else {
            return Ok(None);
        };
        let proc = self.lookup("/proc")?;
        if self
            .tree
            .spec(proc.mount)
            .is_none_or(|spec| spec.fstype != "proc")
        {
            return Ok(None);
        }
        super::user::check_process_root_access(pid)?;
        if !follow {
            return Err(-errno::ELOOP);
        }
        // A location in another process's mount tree means nothing in this one.
        if !self.shares_mounts(pid) {
            return Err(-errno::EACCES);
        }
        Ok(Some(self.tree.root()))
    }

    /// The process and file name when node `inode` of volume `filesystem` is a user-namespace file
    /// of the proc filesystem (`/proc/self/uid_map`, `/proc/<pid>/gid_map`, ...).
    fn namespace_write_target(
        &mut self,
        filesystem: FsId,
        inode: u64,
    ) -> Option<(i32, &'static str)> {
        if !self.is_proc(filesystem) {
            return None;
        }
        let path = self.volumes.get(filesystem)?.node_path(inode).ok()?;
        let (pid, file) = super::procself::namespace_file(&path)?;
        let file = NAMESPACE_FILES.into_iter().find(|name| *name == file)?;
        Some((pid, file))
    }

    /// Whether the proc filesystem is mounted at `/proc`.
    fn proc_mounted(&mut self) -> bool {
        self.lookup("/proc")
            .ok()
            .and_then(|location| self.tree.spec(location.mount))
            .is_some_and(|spec| spec.fstype == "proc")
    }

    /// Opens a new description of the open descriptor `source`, as `open("/proc/self/fd/N")`
    /// does on Linux (contract K4). Only a memfd can be reopened; other kinds fail with `ENXIO`.
    fn reopen_descriptor(&mut self, source: u64, flags: u32) -> Result<u64, i64> {
        let id = self.descriptors.get(&source).ok_or(-errno::ENOENT)?.file;
        let file = match self.files.get(&id).ok_or(-errno::ENOENT)? {
            File::Memfd(memfd) => File::Memfd(memfd.reopen(flags)),
            _ => return Err(-errno::ENXIO),
        };
        let fd = self.allocate_fd(0)?;
        self.install(fd, file, flags & open_flags::O_CLOEXEC != 0);
        Ok(fd)
    }

    /// Makes the `/proc/<pid>` directories match the live processes, with their `stat`, `status`
    /// and `cmdline` files, and removes the directories of processes that have ended (contract
    /// K27). `open` and `stat` call it for an absolute `/proc` path, so a listing or a lookup sees
    /// the processes that are live when it is made.
    fn refresh_process_directories(&mut self, filesystem: FsId) -> Result<(), i64> {
        let live = super::user::live_process_ids();
        let volume = self.volumes.get_mut(filesystem).ok_or(-errno::ENOENT)?;
        let root = volume.lookup("/")?;
        let listed: Vec<String> = volume
            .readdir(root)?
            .into_iter()
            .map(|entry| entry.name)
            .collect();
        for name in listed {
            let Some(pid) = kernel_core::procfs::pid_of_name(&name) else {
                continue;
            };
            if live.contains(&pid) {
                continue;
            }
            for file in PROCESS_FILES.into_iter().chain(NAMESPACE_FILES) {
                let _ = volume.unlink(&alloc::format!("/{name}/{file}"), false);
            }
            let _ = volume.unlink(&alloc::format!("/{name}"), true);
        }
        for pid in live {
            let directory = alloc::format!("/{pid}");
            if volume.lookup(&directory).is_err() {
                volume.mkdir(&directory, 0o555)?;
            }
            for file in PROCESS_FILES {
                let path = alloc::format!("/{pid}/{file}");
                if volume.lookup(&path).is_err() {
                    volume.create_file(&path, 0o444, false)?;
                }
            }
            for file in NAMESPACE_FILES {
                let path = alloc::format!("/{pid}/{file}");
                if volume.lookup(&path).is_err() {
                    volume.create_file(&path, 0o666, false)?;
                }
            }
        }
        Ok(())
    }

    /// Makes the files of thread `tid` exist under `/proc/self/task`, and removes those of threads
    /// that have exited, so that `/proc/self/task` lists only the caller's threads.
    fn ensure_thread_files(&mut self, tid: i32) -> Result<(), i64> {
        let mount = self.lookup("/proc")?.mount;
        let filesystem = self.tree.spec(mount).ok_or(-errno::ENOENT)?.fs;
        let volume = self.volumes.get_mut(filesystem).ok_or(-errno::ENOENT)?;
        let current = alloc::format!("{tid}");
        let task_directory = volume.lookup("/self/task")?;
        let stale: Vec<String> = volume
            .readdir(task_directory)?
            .into_iter()
            .map(|entry| entry.name)
            .filter(|name| name != "." && name != ".." && *name != current)
            .collect();
        for name in stale {
            let _ = volume.unlink(&alloc::format!("/self/task/{name}/stat"), false);
            let _ = volume.unlink(&alloc::format!("/self/task/{name}"), true);
        }
        let directory = alloc::format!("/self/task/{current}");
        if volume.lookup(&directory).is_err() {
            volume.mkdir(&directory, 0o555)?;
        }
        let stat = alloc::format!("{directory}/stat");
        if volume.lookup(&stat).is_err() {
            volume.create_file(&stat, 0o444, false)?;
        }
        Ok(())
    }

    fn open(&mut self, dir: Option<u64>, path: &str, flags: u32, mode: u32) -> Result<u64, i64> {
        let access = flags & open_flags::O_ACCMODE;
        let exclusive = flags & open_flags::O_CREAT != 0 && flags & open_flags::O_EXCL != 0;
        if let Some(proc) = self.proc_filesystem(dir, path) {
            self.refresh_process_directories(proc)?;
        }
        // HATOS: `/proc/self/fd/N` reopens a descriptor, and `/proc/self/task/<tid>` names a thread.
        if self.proc_mounted() {
            let pid = super::user::current_pid();
            if let Some(source) = kernel_core::procfs::descriptor_number(path, pid) {
                return self.reopen_descriptor(source, flags);
            }
            if let Some(tid) = kernel_core::procfs::task_id(path, pid) {
                if tid != super::user::current_tid() {
                    return Err(-errno::ENOENT);
                }
                self.ensure_thread_files(tid)?;
            }
        }
        let fd = self.allocate_fd(0)?;
        let follow = !exclusive && flags & O_NOFOLLOW == 0;
        let location = match self.lookup_process_root(path, follow)? {
            Some(root) => Ok(root),
            None => self.lookup_at(dir, path, follow),
        };
        let (filesystem, inode, restrictions, fstype, location) = match location {
            Ok(location) => {
                if exclusive {
                    return Err(-errno::EEXIST);
                }
                let spec = self.tree.spec(location.mount).ok_or(-errno::ENOENT)?;
                let VnodeKey::Ino(inode) = location.vnode else {
                    return Err(-errno::EINVAL);
                };
                (
                    spec.fs,
                    inode,
                    spec.flags.bits(),
                    spec.fstype.as_str(),
                    Some(location),
                )
            }
            Err(error)
                if error == -errno::ENOENT
                    && flags & open_flags::O_CREAT != 0
                    && !path.is_empty()
                    && !path.ends_with('/')
                    && flags & O_DIRECTORY == 0 =>
            {
                let (filesystem, entry) = self.writable_entry(dir, path)?;
                let inode = self.create_watched_file(filesystem, &entry, mode & !self.umask)?;
                // The new file is on a writable mount, whose `noexec` it must keep.
                let mount = self.lookup_at(dir, path, follow)?.mount;
                let restrictions = self.tree.spec(mount).ok_or(-errno::ENOENT)?.flags.bits();
                (filesystem, inode, restrictions, "", None)
            }
            Err(error) => return Err(error),
        };
        let read_only = restrictions & mount_flags::MS_RDONLY != 0;
        let no_devices = restrictions & mount_flags::MS_NODEV != 0;
        if fstype == "proc"
            && self
                .volumes
                .get(filesystem)
                .ok_or(-errno::ENOENT)?
                .node_path(inode)?
                == MOUNTINFO
        {
            let file = self.open_mountinfo(filesystem, flags)?;
            self.install(fd, file, flags & open_flags::O_CLOEXEC != 0);
            return Ok(fd);
        }
        // HATOS: The descriptors of the caller, for the generated `/proc/self/fd` listing.
        let descriptors: Vec<u64> = self.descriptors.keys().copied().collect();
        let open_files = u32::try_from(descriptors.len()).unwrap_or(u32::MAX);
        let volume = self.volumes.get_mut(filesystem).ok_or(-errno::ENOENT)?;
        let kind = volume.node_kind(inode)?;
        if location.is_some() && kind != NodeKind::Symlink {
            check_open_access(volume.stat(inode)?, flags)?;
        }
        if flags & O_DIRECTORY != 0 && kind != NodeKind::Directory {
            return Err(-errno::ENOTDIR);
        }
        let file = match kind {
            NodeKind::Regular => {
                let truncate = flags & open_flags::O_TRUNC != 0;
                // HATOS: The user-namespace files of a read-only proc mount take writes (ADR 0011).
                let namespace_file = fstype == "proc"
                    && volume
                        .node_path(inode)
                        .ok()
                        .is_some_and(|path| super::procself::namespace_file(&path).is_some());
                if read_only && !namespace_file && (access != open_flags::O_RDONLY || truncate) {
                    return Err(-errno::EROFS);
                }
                let generated = if fstype == "proc" {
                    super::procself::file_text(&volume.node_path(inode)?, open_files)
                } else {
                    None
                };
                if let Some(text) = generated {
                    volume.truncate(inode, 0)?;
                    volume.write_at(inode, 0, &text)?;
                } else if fstype == "proc" && volume.node_path(inode)? == "/net/ip" {
                    let status = super::net::status_text();
                    volume.truncate(inode, 0)?;
                    volume.write_at(inode, 0, status.as_bytes())?;
                } else if fstype == "proc" && volume.node_path(inode)? == "/net/route" {
                    let routes = super::net::route_text();
                    volume.truncate(inode, 0)?;
                    volume.write_at(inode, 0, routes.as_bytes())?;
                } else if truncate {
                    let generation = volume.generation(inode).unwrap_or(0);
                    volume.truncate(inode, 0)?;
                    let file = kernel_core::filemap::FileId {
                        filesystem,
                        inode,
                        generation,
                    };
                    // Invalidate any cached pages across live mappings (does not touch `fs`).
                    super::user::invalidate_file_pages_from(file, 0);
                }
                File::Regular {
                    filesystem,
                    inode,
                    offset: 0,
                    flags,
                    noexec: restrictions & mount_flags::MS_NOEXEC != 0,
                }
            }
            NodeKind::Device if no_devices => return Err(-errno::EACCES),
            NodeKind::Device if fstype == "devtmpfs" && volume.node_path(inode)? == "/ptmx" => {
                let stat = self.stat_inode(filesystem, inode)?;
                self.open_master(flags, stat)?
            }
            NodeKind::Device if fstype == "devtmpfs" => {
                let rdev = volume.stat(inode)?.st_rdev;
                match rdev {
                    0x0500 => self.open_controlling_terminal(flags)?,
                    0x0108 | 0x0109 => File::Random { access, rdev },
                    #[cfg(feature = "x86-installed")]
                    0xf000 | 0xf001 => {
                        const { assert!(!matches!(super::pcm::RDEV, 0xf000 | 0xf001)) };
                        if super::user::current_credentials().euid != 0 {
                            return Err(-errno::EACCES);
                        }
                        let updates = self.updates.as_ref().ok_or(-errno::ENODEV)?;
                        let device = if rdev == 0xf000 {
                            &updates.environment
                        } else {
                            &updates.inactive
                        };
                        if access != open_flags::O_RDONLY && device.borrow().read_only() {
                            return Err(-errno::EROFS);
                        }
                        File::Update(UpdateFile {
                            device: Rc::clone(device),
                            offset: 0,
                            flags,
                            rdev,
                        })
                    }
                    _ => console_device(rdev, flags)?,
                }
            }
            NodeKind::Device if fstype == "devpts" => {
                let path = volume.node_path(inode)?;
                let index = path[1..].parse::<u32>().map_err(|_| -errno::ENODEV)?;
                let stat = self.stat_inode(filesystem, inode)?;
                self.open_slave(index, flags, stat)?
            }
            NodeKind::Directory if access == open_flags::O_RDONLY => {
                let generated = if fstype == "proc" {
                    super::procself::directory_entries(&volume.node_path(inode)?, &descriptors)
                } else {
                    None
                };
                File::Directory {
                    filesystem,
                    location: location.ok_or(-errno::ENOENT)?,
                    entries: match generated {
                        Some(entries) => entries,
                        None => volume.readdir(inode)?,
                    },
                    cursor: 0,
                }
            }
            NodeKind::Directory => return Err(-errno::EISDIR),
            NodeKind::Symlink => return Err(-errno::ELOOP),
            _ => return Err(-errno::ENODEV),
        };
        if matches!(file, File::Regular { .. } | File::Directory { .. }) {
            self.volumes
                .get_mut(filesystem)
                .ok_or(-errno::ENOENT)?
                .retain(inode)?;
        }
        self.install(fd, file, flags & open_flags::O_CLOEXEC != 0);
        Ok(fd)
    }

    fn open_controlling_terminal(&mut self, flags: u32) -> Result<File, i64> {
        let (session, console) = super::user::current_terminal_session();
        if console {
            return console_device(0x0401, flags);
        }
        let index = self
            .ptys
            .values()
            .find(|pair| pair.session == Some(session))
            .map(|pair| pair.index)
            .ok_or(-errno::ENXIO)?;
        self.open_slave(index, flags, self.pty_slave_stat(index)?)
    }

    fn open_master(&mut self, flags: u32, stat: Stat) -> Result<File, i64> {
        let (pts, mode) = self.devpts.ok_or(-errno::ENODEV)?;
        if self.ptys.len() >= PTY_COUNT_MAX {
            return Err(-errno::ENOSPC);
        }
        let index = self.next_pty;
        let next = index.checked_add(1).ok_or(-errno::ENOSPC)?;
        let pair = PtyPair::try_new(index)?;
        let volume = self.volumes.get_mut(pts).ok_or(-errno::ENODEV)?;
        let volume = volume.memory_mut()?;
        let slave = volume.create_char_dev(
            &alloc::format!("/{index}"),
            mode,
            136 + index / 256,
            index % 256,
        )?;
        let creator = super::user::current_credentials();
        volume.chown(slave, creator.fsuid, creator.fsgid, &Credentials::root())?;
        self.ptys.insert(index, pair);
        self.next_pty = next;
        Ok(File::Terminal {
            index,
            master: true,
            access: flags & open_flags::O_ACCMODE,
            status: flags & open_flags::O_NONBLOCK,
            stat,
        })
    }

    fn pty_slave_stat(&self, index: u32) -> Result<Stat, i64> {
        let (pts, _) = self.devpts.ok_or(-errno::ENODEV)?;
        let volume = self.volumes.get(pts).ok_or(-errno::ENODEV)?;
        self.stat_inode(pts, volume.lookup(&alloc::format!("/{index}"))?)
    }

    fn open_slave(&mut self, index: u32, flags: u32, stat: Stat) -> Result<File, i64> {
        let pair = self.ptys.get_mut(&index).ok_or(-errno::ENOENT)?;
        if pair.locked || !pair.master_open {
            return Err(-errno::EIO);
        }
        pair.slave_opens += 1;
        pair.slave_ever_opened = true;
        Ok(File::Terminal {
            index,
            master: false,
            access: flags & open_flags::O_ACCMODE,
            status: flags & open_flags::O_NONBLOCK,
            stat,
        })
    }

    fn read(&mut self, fd: u64, output: &mut [u8]) -> Result<usize, i64> {
        let id = self.descriptors.get(&fd).ok_or(-errno::EBADF)?.file;
        match self.files.get_mut(&id).ok_or(-errno::EBADF)? {
            File::Memfd(file) => file.read(output),
            File::Regular {
                filesystem,
                inode,
                offset,
                flags,
                ..
            } => {
                if *flags & open_flags::O_ACCMODE == open_flags::O_WRONLY {
                    return Err(-errno::EBADF);
                }
                let root = self.volumes.get(*filesystem).ok_or(-errno::ENOENT)?;
                let count = root.read_at(*inode, *offset, output)?;
                *offset += count;
                Ok(count)
            }
            File::Stream { .. } => self
                .receive_stream(fd, output, 0, false)
                .map(|(count, _, _)| count),
            File::Console { access, .. } | File::Null { access }
                if *access == open_flags::O_WRONLY =>
            {
                Err(-errno::EBADF)
            }
            File::Random { access, .. } => {
                if *access == open_flags::O_WRONLY {
                    return Err(-errno::EBADF);
                }
                super::random::fill(output)
            }
            #[cfg(feature = "x86-installed")]
            File::Update(file) => {
                let count = file.read_at(file.offset, output)?;
                file.offset += count;
                Ok(count)
            }
            File::Playback(_) => Err(-errno::EBADF),
            File::Null { .. } => Ok(0),
            File::Framebuffer { .. } | File::Epoll(_) | File::DmaBuf { .. } => Err(-errno::EINVAL),
            File::Console { .. } if output.is_empty() => Ok(0),
            File::Console { .. } => {
                let count = super::serial_read(output);
                if count == 0 {
                    Err(-errno::EAGAIN)
                } else {
                    Ok(count)
                }
            }
            File::Input(input, _) => super::ps2::read(*input, output),
            File::Timer { timer, .. } => timer.read(output),
            File::Inotify(watches, _) => watches.read(output),
            File::Signal { mask, .. } => super::user::read_signals(*mask, output),
            File::DrmCard(card) => card.read_events(output),
            File::Inet(..) if output.is_empty() => Ok(0),
            File::Inet(socket, _) => socket.get_mut().recv(output).map(|(n, _, _)| n),
            File::UeventMonitor { .. } => Err(-errno::EAGAIN),
            File::EventCounter {
                value, semaphore, ..
            } => {
                let bytes = output.get_mut(..8).ok_or(-errno::EINVAL)?;
                if *value == 0 {
                    return Err(-errno::EAGAIN);
                }
                let count = if *semaphore { 1 } else { *value };
                *value -= count;
                bytes.copy_from_slice(&count.to_ne_bytes());
                Ok(8)
            }
            File::Directory { .. } => Err(-errno::EISDIR),
            File::Datagram(_) => self
                .receive_packet(fd, output, 0, false)
                .map(|packet| packet.count),
            File::Listener { .. } => Err(-errno::ENOTCONN),
            File::Terminal { access, .. } if *access == open_flags::O_WRONLY => Err(-errno::EBADF),
            File::Terminal { .. } if output.is_empty() => Ok(0),
            File::Terminal { index, master, .. } => {
                let (index, master) = (*index, *master);
                let pair = self.ptys.get_mut(&index).ok_or(-errno::EIO)?;
                let count = if master {
                    pair.master_read(output)?
                } else {
                    pair.slave_read(output)?
                };
                if count > 0 {
                    self.retain_terminal_edges(index, !master, !epoll::EPOLLOUT);
                }
                Ok(count)
            }
        }
    }

    fn receive_stream(
        &mut self,
        fd: u64,
        output: &mut [u8],
        capacity: usize,
        close_on_exec: bool,
    ) -> Result<(usize, Vec<i32>, bool), i64> {
        let (peer_id, eof) = match self.file(fd)? {
            File::Stream { peer, shutdown, .. } => (
                *peer,
                shutdown & 1 != 0 || !peer.is_some_and(|peer| {
                    matches!(self.files.get(&peer), Some(File::Stream { shutdown, .. }) if shutdown & 2 == 0)
                }),
            ),
            _ => return Err(-errno::ENOTCONN),
        };
        let File::Stream {
            incoming,
            flags,
            rights,
            ..
        } = self.file_mut(fd)?
        else {
            return Err(-errno::ENOTCONN);
        };
        if *flags & open_flags::O_ACCMODE == open_flags::O_WRONLY {
            return Err(-errno::EBADF);
        }
        if !output.is_empty() && incoming.is_empty() && !eof {
            return Err(-errno::EAGAIN);
        }
        let limit = rights.get(1).map_or(output.len(), |next| next.position);
        let count = output.len().min(incoming.len()).min(limit);
        for (slot, byte) in output.iter_mut().zip(incoming.drain(..count)) {
            *slot = byte;
        }
        let delivered = if rights
            .front()
            .is_some_and(|message| message.position < count)
        {
            rights.pop_front()
        } else {
            None
        };
        for remaining in rights {
            remaining.position -= count;
        }
        let (descriptors, truncated) = self.install_rights(
            delivered.map_or_else(Vec::new, |message| message.files),
            capacity,
            close_on_exec,
        )?;
        if count > 0
            && let Some(peer) = peer_id
        {
            self.retain_delivered_edges(peer, !epoll::EPOLLOUT);
        }
        Ok((count, descriptors, truncated))
    }

    fn install_rights(
        &mut self,
        files: Vec<u64>,
        capacity: usize,
        close_on_exec: bool,
    ) -> Result<(Vec<i32>, bool), i64> {
        let mut descriptors = Vec::new();
        let mut discarded = Vec::new();
        for id in files {
            if descriptors.len() < capacity
                && let Ok(fd) = self.allocate_fd(0)
            {
                self.descriptors.insert(
                    fd,
                    Descriptor {
                        file: id,
                        close_on_exec,
                    },
                );
                descriptors.push(i32::try_from(fd).unwrap_or_default());
            } else {
                discarded.push(id);
            }
        }
        let truncated = !discarded.is_empty();
        for id in discarded {
            self.release_if_unused(id)?;
        }
        Ok((descriptors, truncated))
    }

    fn files_for_rights(&self, descriptors: &[i32]) -> Result<Vec<u64>, i64> {
        let mut files = Vec::new();
        for &fd in descriptors {
            let fd = u64::try_from(fd).map_err(|_| -errno::EBADF)?;
            let descriptor = self.descriptors.get(&fd).ok_or(-errno::EBADF)?;
            let file = self.files.get(&descriptor.file);
            if !matches!(
                file,
                Some(
                    File::Regular { .. }
                        | File::Null { .. }
                        | File::Random { .. }
                        | File::DrmCard(_)
                        | File::Input(..)
                        | File::DmaBuf { .. }
                        | File::Memfd(_)
                        | File::Listener { .. }
                        | File::Stream { .. }
                        | File::Datagram(_)
                )
            ) {
                // HATOS: K25 measures which kind of descriptor a sendmsg cannot pass.
                super::gap_log::rights_refused(file_kind(file), fd);
                return Err(-errno::EOPNOTSUPP);
            }
            files.push(descriptor.file);
        }
        Ok(files)
    }

    // Listeners own their pending connections and streams own queued rights.
    // Reject cycles so closing a socket can reclaim its queued descriptors.
    fn queued_rights_reach(&self, files: &[u64], receiver: u64) -> bool {
        let mut pending = Vec::new();
        let mut visited = BTreeSet::new();
        let mut next = files.iter().copied();
        loop {
            let Some(id) = next.next().or_else(|| pending.pop()) else {
                return false;
            };
            if id == receiver {
                return true;
            }
            match self.files.get(&id) {
                Some(File::Listener {
                    pending: connections,
                    ..
                }) if visited.insert(id) => {
                    pending.extend(connections);
                }
                Some(File::Stream { rights, .. }) if visited.insert(id) => {
                    pending.extend(rights.iter().flat_map(|message| &message.files));
                }
                // HATOS: K25 lets datagram sockets carry descriptors, so their packets count too.
                Some(File::Datagram(socket)) if visited.insert(id) => {
                    pending.extend(socket.queue.iter().flat_map(|packet| &packet.files));
                }
                _ => {}
            }
        }
    }

    fn send_stream(&mut self, fd: u64, bytes: &[u8], descriptors: &[i32]) -> Result<usize, i64> {
        let File::Stream {
            peer,
            flags,
            shutdown,
            ..
        } = self.file(fd)?
        else {
            return Err(-errno::ENOTCONN);
        };
        if flags & open_flags::O_ACCMODE != open_flags::O_RDWR {
            return Err(-errno::ENOTSOCK);
        }
        if descriptors.is_empty() {
            return self.write(fd, bytes);
        }
        if bytes.is_empty() {
            return Err(-errno::EINVAL);
        }
        if shutdown & 2 != 0 {
            return Err(-errno::EPIPE);
        }
        let peer = peer.ok_or(-errno::EPIPE)?;
        let files = self.files_for_rights(descriptors)?;
        if self.queued_rights_reach(&files, peer) {
            return Err(-errno::ETOOMANYREFS);
        }
        let Some(File::Stream {
            incoming,
            rights,
            shutdown,
            ..
        }) = self.files.get_mut(&peer)
        else {
            return Err(-errno::EPIPE);
        };
        if *shutdown & 1 != 0 {
            return Err(-errno::EPIPE);
        }
        let count = bytes.len().min(STREAM_CAPACITY - incoming.len());
        if count == 0 || rights.len() == MAX_RIGHTS_MESSAGES {
            return Err(-errno::EAGAIN);
        }
        rights.push_back(RightsMessage {
            position: incoming.len(),
            files,
        });
        incoming.extend(&bytes[..count]);
        if count > 0 {
            self.retain_delivered_edges(peer, !epoll::EPOLLIN);
        }
        Ok(count)
    }

    fn getdents64(&mut self, fd: u64, output: &mut [u8]) -> Result<usize, i64> {
        let File::Directory {
            entries, cursor, ..
        } = self.file_mut(fd)?
        else {
            return Err(-errno::ENOTDIR);
        };
        let mut written = 0;
        for entry in &entries[*cursor..] {
            let name = entry.name.as_bytes();
            let record_size = (20 + name.len()).next_multiple_of(8);
            if record_size > output.len() - written {
                return if written == 0 {
                    Err(-errno::EINVAL)
                } else {
                    Ok(written)
                };
            }
            let length = u16::try_from(record_size).map_err(|_| -errno::EOVERFLOW)?;
            let next = i64::try_from(*cursor + 1).map_err(|_| -errno::EOVERFLOW)?;
            let record = &mut output[written..written + record_size];
            record.fill(0);
            record[..8].copy_from_slice(&entry.ino.to_le_bytes());
            record[8..16].copy_from_slice(&next.to_le_bytes());
            record[16..18].copy_from_slice(&length.to_le_bytes());
            record[18] = entry.kind;
            record[19..19 + name.len()].copy_from_slice(name);
            *cursor += 1;
            written += record_size;
        }
        Ok(written)
    }

    fn write_stream(
        &mut self,
        peer: Option<u64>,
        flags: u32,
        shutdown: u8,
        input: &[u8],
    ) -> Result<usize, i64> {
        let access = flags & open_flags::O_ACCMODE;
        if access == open_flags::O_RDONLY {
            return Err(-errno::EBADF);
        }
        if shutdown & 2 != 0 {
            return Err(-errno::EPIPE);
        }
        if input.is_empty() {
            return Ok(0);
        }
        let peer_id = peer.ok_or(-errno::EPIPE)?;
        let Some(File::Stream {
            incoming, shutdown, ..
        }) = self.files.get_mut(&peer_id)
        else {
            return Err(-errno::EPIPE);
        };
        if *shutdown & 1 != 0 {
            return Err(-errno::EPIPE);
        }
        let count = input.len().min(STREAM_CAPACITY - incoming.len());
        if count == 0
            || (access == open_flags::O_WRONLY && input.len() <= PIPE_BUF && count < input.len())
        {
            return Err(-errno::EAGAIN);
        }
        incoming.extend(&input[..count]);
        self.retain_delivered_edges(peer_id, !epoll::EPOLLIN);
        Ok(count)
    }

    fn write(&mut self, fd: u64, input: &[u8]) -> Result<usize, i64> {
        let id = self.descriptors.get(&fd).ok_or(-errno::EBADF)?.file;
        if matches!(self.files.get(&id), Some(File::Datagram(_))) {
            return self.send_paired_packet(fd, input, Vec::new());
        }
        if let Some(File::Inet(socket, _)) = self.files.get_mut(&id) {
            return socket.get_mut().send(input, None);
        }
        if let Some(File::EventCounter { value, .. }) = self.files.get_mut(&id) {
            let written = write_event_counter(value, input)?;
            // Linux notifies readable epoll watches on every successful eventfd
            // write, including when the counter was already readable.
            self.retain_delivered_edges(id, !epoll::EPOLLIN);
            return Ok(written);
        }
        if let Some(File::Random { access, .. }) = self.files.get(&id) {
            return if *access == open_flags::O_RDONLY {
                Err(-errno::EBADF)
            } else {
                Ok(input.len())
            };
        }
        if let Some(File::Null { access }) = self.files.get(&id) {
            return if *access == open_flags::O_RDONLY {
                Err(-errno::EBADF)
            } else {
                Ok(input.len())
            };
        }
        if let Some(File::Console { access, .. }) = self.files.get(&id) {
            if *access == open_flags::O_RDONLY {
                return Err(-errno::EBADF);
            }
            super::serial_bytes(input);
            return Ok(input.len());
        }
        #[cfg(feature = "x86-installed")]
        if let Some(File::Update(file)) = self.files.get_mut(&id) {
            let count = file.write_at(file.offset, input)?;
            file.offset += count;
            return Ok(count);
        }
        if let Some(File::Playback(playback)) = self.files.get_mut(&id) {
            return playback.write(input);
        }
        if let Some(File::Memfd(file)) = self.files.get_mut(&id) {
            return file.write(input);
        }
        if let Some(File::Regular {
            filesystem,
            inode,
            flags,
            ..
        }) = self.files.get_mut(&id)
        {
            if *flags & open_flags::O_ACCMODE == open_flags::O_RDONLY {
                return Err(-errno::EBADF);
            }
            if input.is_empty() {
                return Ok(0);
            }
            let (filesystem, inode) = (*filesystem, *inode);
            if let Some((pid, file)) = self.namespace_write_target(filesystem, inode) {
                // HATOS: A write to a user-namespace file sets the map; it is not stored (ADR 0011).
                let text = core::str::from_utf8(input).map_err(|_| -errno::EINVAL)?;
                super::user::userns_file_write(pid, file, text)?;
                return Ok(input.len());
            }
            let Some(File::Regular {
                filesystem,
                inode,
                offset,
                flags,
                ..
            }) = self.files.get_mut(&id)
            else {
                return Err(-errno::EBADF);
            };
            let volume = self.volumes.get_mut(*filesystem).ok_or(-errno::ENOENT)?;
            let start = if *flags & open_flags::O_APPEND != 0 {
                usize::try_from(volume.stat(*inode)?.st_size).map_err(|_| -errno::EOVERFLOW)?
            } else {
                *offset
            };
            let count = volume.write_at(*inode, start, input)?;
            *offset = start + count;
            if count != 0 {
                let generation = volume.generation(*inode).unwrap_or(0);
                super::lazy::sync_file_write(
                    kernel_core::filemap::FileId {
                        filesystem: *filesystem,
                        inode: *inode,
                        generation,
                    },
                    start as u64,
                    &input[..count],
                );
            }
            let node = (*filesystem, *inode);
            let path = volume.node_path(*inode).ok();
            if count != 0 {
                self.emit_watch(node, inotify::MODIFY, "", 0);
                if let Some(path) = path {
                    self.emit_entry_watch(node.0, &path, inotify::MODIFY, 0);
                }
            }
            return Ok(count);
        }
        if let Some(File::Stream {
            peer,
            flags,
            shutdown,
            ..
        }) = self.files.get(&id)
        {
            return self.write_stream(*peer, *flags, *shutdown, input);
        }
        let Some(File::Terminal {
            index,
            master,
            access,
            ..
        }) = self.files.get(&id)
        else {
            return Err(-errno::EBADF);
        };
        if *access == open_flags::O_RDONLY {
            return Err(-errno::EBADF);
        }
        if input.is_empty() {
            return Ok(0);
        }
        let (index, master) = (*index, *master);
        let pair = self.ptys.get_mut(&index).ok_or(-errno::EIO)?;
        let count = if master {
            let session = pair.session;
            let group = pair.fg_pgrp;
            pair.master_write_with_interrupt(input, || {
                session.is_some_and(|sid| super::user::interrupt_pty_group(sid, group))
            })?
        } else {
            pair.slave_write(input)?
        };
        if count > 0 {
            self.retain_terminal_edges(index, !master, !epoll::EPOLLIN);
        }
        Ok(count)
    }

    fn close(&mut self, fd: u64) -> Result<(), i64> {
        let descriptor = self.descriptors.remove(&fd).ok_or(-errno::EBADF)?;
        if let Some(File::Regular {
            filesystem, inode, ..
        }) = self.files.get(&descriptor.file)
        {
            self.locks.release_process_file(
                FileKey {
                    dev: u64::from(filesystem.0),
                    ino: *inode,
                },
                super::user::current_pid().cast_unsigned(),
            );
        }
        self.release_if_unused(descriptor.file)
    }

    fn release_if_unused(&mut self, id: u64) -> Result<(), i64> {
        let mut pending = Vec::new();
        let mut first = Some((id, false));
        while let Some((id, owned_pending_connection)) = first.take().or_else(|| pending.pop()) {
            if owned_pending_connection
                || (self.files.contains_key(&id) && !self.file_referenced(id))
            {
                self.release_file(id, &mut pending)?;
            }
        }
        Ok(())
    }

    fn file_referenced(&self, id: u64) -> bool {
        self.descriptors
            .values()
            .chain(
                self.suspended
                    .values()
                    .flat_map(|files| files.descriptors.values()),
            )
            .any(|descriptor| descriptor.file == id)
            || self.files.values().any(|file| match file {
                File::Stream { rights, .. } => {
                    rights.iter().any(|message| message.files.contains(&id))
                }
                File::Datagram(socket) => {
                    socket.queue.iter().any(|packet| packet.files.contains(&id))
                }
                _ => false,
            })
    }

    fn release_file(&mut self, id: u64, pending: &mut Vec<(u64, bool)>) -> Result<(), i64> {
        let file = self.files.remove(&id).ok_or(-errno::EBADF)?;
        self.locks.release_owner(LockOwner::Ofd(id));
        for open in self.files.values_mut() {
            if let File::Epoll(watches) = open {
                watches.retain(|watch| watch.file != id);
            }
        }
        match &file {
            File::Directory {
                location,
                filesystem,
                ..
            } => {
                let inode = Self::vnode_inode(&location.vnode)?;
                self.volumes
                    .get_mut(*filesystem)
                    .ok_or(-errno::ENOENT)?
                    .release(inode)?;
            }
            File::Regular {
                filesystem, inode, ..
            }
            | File::Listener {
                bound: Some((filesystem, inode)),
                ..
            }
            | File::Datagram(DatagramSocket {
                bound: Some((filesystem, inode, _)),
                ..
            }) => {
                self.volumes
                    .get_mut(*filesystem)
                    .ok_or(-errno::ENOENT)?
                    .release(*inode)?;
            }
            _ => {}
        }
        match &file {
            File::Stream { rights, .. } => pending.extend(
                rights
                    .iter()
                    .flat_map(|message| &message.files)
                    .map(|&id| (id, false)),
            ),
            File::Datagram(socket) => pending.extend(
                socket
                    .queue
                    .iter()
                    .flat_map(|packet| &packet.files)
                    .map(|&id| (id, false)),
            ),
            File::Listener {
                pending: connections,
                ..
            } => {
                pending.extend(connections.iter().map(|&id| (id, true)));
            }
            _ => {}
        }
        if let File::Stream {
            peer: Some(peer_id),
            ..
        } = &file
        {
            let peer_id = *peer_id;
            if let Some(File::Stream { peer, .. }) = self.files.get_mut(&peer_id) {
                *peer = None;
            }
            self.retain_delivered_edges(peer_id, 0);
        }
        if let File::Datagram(DatagramSocket {
            peer: Some(peer_id),
            ..
        }) = &file
        {
            self.retain_delivered_edges(*peer_id, 0);
        }
        if let File::Terminal { index, master, .. } = file {
            let pair = self.ptys.get_mut(&index).ok_or(-errno::EIO)?;
            if master {
                pair.master_open = false;
                let (id, _) = self.devpts.ok_or(-errno::EIO)?;
                self.volumes
                    .get_mut(id)
                    .ok_or(-errno::EIO)?
                    .unlink(&alloc::format!("/{index}"), false)?;
            } else {
                pair.slave_opens -= 1;
            }
            if !pair.master_open && pair.slave_opens == 0 {
                self.ptys.remove(&index);
            }
            self.retain_terminal_edges(index, !master, 0);
        }
        Ok(())
    }
}

pub(super) fn chdir(path: &str) -> i64 {
    with_root(|ns| {
        let location = ns.lookup(path)?;
        let stat = ns.stat_location(&location)?;
        if stat.st_mode & file_mode::S_IFMT != file_mode::S_IFDIR {
            return Err(-errno::ENOTDIR);
        }
        check_access(
            stat,
            &super::user::current_credentials(),
            false,
            false,
            true,
        )?;
        ns.cwd = location;
        Ok(0)
    })
    .unwrap_or_else(|error| error)
}

/// `fchdir` (81).
pub(super) fn fchdir(fd: u64) -> Result<(), i64> {
    with_root(|ns| {
        let File::Directory { location, .. } = ns.file(fd)? else {
            return Err(-errno::ENOTDIR);
        };
        let location = location.clone();
        check_access(
            ns.stat_location(&location)?,
            &super::user::current_credentials(),
            false,
            false,
            true,
        )?;
        ns.cwd = location;
        Ok(())
    })
}

pub(super) fn cwd() -> Result<String, i64> {
    with_root(|ns| ns.tree.path_of(&ns.cwd, &mut ns.volumes))
}

pub(super) struct Executable {
    pub bytes: Vec<u8>,
    pub trusted: bool,
    pub set_group: Option<u32>,
}

/// The executable at `path`, a symbolic link followed. This is the absolute `PT_INTERP` path and
/// every program's own path.
pub(super) fn executable(path: &str, limit: usize) -> Result<Executable, i64> {
    executable_at(path, limit, true)
}

/// An interpreter found beside a program (ADR 0008, contract K24). The final component is not
/// followed. A symbolic link, or anything that is not a regular file, is `ENOENT`, so the search
/// goes on to the next candidate, and the link is never read.
pub(super) fn interpreter_candidate(path: &str, limit: usize) -> Result<Executable, i64> {
    executable_at(path, limit, false)
}

fn executable_at(path: &str, limit: usize, follow: bool) -> Result<Executable, i64> {
    with_root(|ns| {
        let location = ns.lookup_path(path, follow)?;
        let stat = ns.stat_location(&location)?;
        if !follow && stat.st_mode & file_mode::S_IFMT != file_mode::S_IFREG {
            return Err(-errno::ENOENT);
        }
        if stat.st_mode & file_mode::S_IFMT != file_mode::S_IFREG || stat.st_mode & 0o111 == 0 {
            return Err(-errno::EACCES);
        }
        check_access(
            stat,
            &super::user::current_credentials(),
            false,
            false,
            true,
        )?;
        let size = usize::try_from(stat.st_size).map_err(|_| -errno::ENOEXEC)?;
        if size > limit {
            return Err(-errno::E2BIG);
        }
        let spec = ns.tree.spec(location.mount).ok_or(-errno::ENOENT)?;
        if spec.flags.bits() & mount_flags::MS_NOEXEC != 0 {
            return Err(-errno::EACCES);
        }
        let VnodeKey::Ino(inode) = location.vnode else {
            return Err(-errno::ENOEXEC);
        };
        let volume = ns.volumes.get(spec.fs).ok_or(-errno::ENOENT)?;
        let mut bytes = Vec::new();
        bytes.try_reserve_exact(size).map_err(|_| -errno::ENOMEM)?;
        bytes.resize(size, 0);
        let count = volume.read_at(inode, 0, &mut bytes)?;
        if count != size {
            return Err(-errno::EIO);
        }
        let trusted = spec.fs == BOOT_ROOT && stat.st_uid == 0 && stat.st_mode & 0o022 == 0;
        let set_group = (trusted
            && spec.flags.bits() & mount_flags::MS_NOSUID == 0
            && stat.st_mode & 0o2010 == 0o2010)
            .then_some(stat.st_gid);
        Ok(Executable {
            bytes,
            trusted,
            set_group,
        })
    })
}

pub(super) fn read_program(path: &str, limit: usize) -> Result<(Executable, String), i64> {
    let executable_path = with_root(|ns| {
        let location = ns.lookup(path)?;
        match ns.tree.path_of(&location, &mut ns.volumes) {
            Err(error)
                if error == -errno::ENOTDIR
                    && ns
                        .tree
                        .spec(location.mount)
                        .is_some_and(|spec| spec.fstype == "ext4") =>
            {
                if path.starts_with('/') {
                    Ok(String::from(path))
                } else {
                    let cwd = ns.tree.path_of(&ns.cwd, &mut ns.volumes)?;
                    Ok(alloc::format!("{}/{path}", cwd.trim_end_matches('/')))
                }
            }
            result => result,
        }
    })?;
    Ok((executable(path, limit)?, executable_path))
}

pub(super) fn finish_exec(executable: String) {
    let _ = with_root(|ns| {
        ns.executable = executable;
        while let Some((&fd, _)) = ns
            .descriptors
            .iter()
            .find(|(_, descriptor)| descriptor.close_on_exec)
        {
            let _ = ns.close(fd);
        }
        Ok(())
    });
}

/// Saves a copy of the caller's files under `key`. `mounts` puts the copy in a new mount namespace
/// that the given user namespace owns.
fn save_child_files(key: i32, mounts: Option<u32>) -> Result<(), i64> {
    with_root(|ns| {
        if ns.suspended.contains_key(&key) {
            return Err(-errno::EAGAIN);
        }
        let mount_ns = match mounts {
            Some(owner) => ns.copy_mount_namespace(owner)?,
            None => ns.mount_ns,
        };
        ns.suspended.insert(
            key,
            SuspendedFiles {
                descriptors: ns.descriptors.clone(),
                mount_ns,
                cwd: ns.cwd.clone(),
                umask: ns.umask,
                executable: ns.executable.clone(),
            },
        );
        Ok(())
    })
}

pub(super) fn begin_child(parent: i32) -> Result<(), i64> {
    save_child_files(parent, None)
}

pub(super) fn queue_child(child: i32, mounts: Option<u32>) -> Result<(), i64> {
    save_child_files(child, mounts)
}

pub(super) fn switch_task(from: i32, to: i32, exiting: bool) {
    with_root(|ns| {
        if exiting {
            while let Some((&fd, _)) = ns.descriptors.first_key_value() {
                // Removal precedes backend cleanup, even on error.
                let _ = ns.close(fd);
            }
        }
        let next = ns.suspended.remove(&to).ok_or(-errno::ESRCH)?;
        let mount_ns = ns.mount_ns;
        ns.activate(next.mount_ns)?;
        let previous = SuspendedFiles {
            mount_ns,
            descriptors: core::mem::replace(&mut ns.descriptors, next.descriptors),
            cwd: core::mem::replace(&mut ns.cwd, next.cwd),
            umask: core::mem::replace(&mut ns.umask, next.umask),
            executable: core::mem::replace(&mut ns.executable, next.executable),
        };
        if !exiting {
            ns.suspended.insert(from, previous);
        }
        Ok(())
    })
    .unwrap_or_else(|_| super::fail("task has no descriptor context"));
}

/// Frees what the mount namespace of an exited process kept. The caller has made the next process's
/// address space active first, because a file mapping keeps its filesystem alive.
pub(super) fn reap_after_exit() {
    let _ = with_root(|ns| {
        if !ns.trees.is_empty() || !ns.sync_failures.is_empty() {
            ns.reap_mounts();
        }
        Ok(())
    });
}

// Disabled until the persistent namespace is mounted.
static NEXT_SYNC_CHECK: AtomicI64 = AtomicI64::new(i64::MAX);

pub(super) fn poll_periodic() {
    let next = NEXT_SYNC_CHECK.load(Ordering::Relaxed);
    if next == i64::MAX {
        return;
    }
    let Ok([seconds, _]) = super::clock::gettime(1) else {
        return;
    };
    if seconds < next {
        return;
    }
    NEXT_SYNC_CHECK.store(seconds.saturating_add(1), Ordering::Relaxed);
    let _ = with_root(|ns| {
        for volume in ns.volumes.0.values_mut() {
            if volume.sync_if_due().is_err() {
                super::serial("HATOS x86 ext4 periodic sync failed\r\n");
            }
        }
        if !ns.sync_failures.is_empty() {
            ns.reap_mounts();
        }
        Ok(())
    });
}

pub(super) fn mount_data(device: super::disk::Device) -> Result<(), i64> {
    with_root(|ns| {
        if ns.lookup("/data") == Err(-errno::ENOENT) {
            ns.mkdir(None, "/data", 0o755)?;
        }
        let at = ns.lookup("/data")?;
        if ns.stat_location(&at)?.st_mode & file_mode::S_IFMT != file_mode::S_IFDIR {
            return Err(-errno::ENOTDIR);
        }
        let id = FsId(ns.next_fs);
        let next = ns.next_fs.checked_add(1).ok_or(-errno::ENOSPC)?;
        let source = device.source();
        let volume = match Volume::ext4(device) {
            Ok(volume) => volume,
            Err(error) => {
                super::serial("HATOS x86 ext4 /data: ");
                super::serial(&alloc::format!("{error}"));
                super::serial("\r\n");
                return Err(error.errno());
            }
        };
        let flags = MountFlags::from_bits(volume.statfs().f_flags & mount_flags::MS_RDONLY);
        let mut mount = spec(id, "ext4", flags);
        mount.source = source.into();
        mount.root = VnodeKey::Ino(u64::from(kernel_core::ext4::ROOT_INO));
        ns.tree.attach(at, mount)?;
        ns.volumes.0.insert(id, volume);
        ns.next_fs = next;
        for (source, destination) in [("/data/home", "/home"), ("/data/var", "/var")] {
            let source = ns.lookup(source)?;
            if ns.stat_location(&source)?.st_mode & file_mode::S_IFMT != file_mode::S_IFDIR {
                return Err(-errno::ENOTDIR);
            }
            if ns.lookup(destination) == Err(-errno::ENOENT) {
                ns.mkdir(None, destination, 0o755)?;
            }
            let destination = ns.lookup(destination)?;
            ns.tree.bind(&source, destination, false, &mut ns.volumes)?;
        }
        NEXT_SYNC_CHECK.store(0, Ordering::Relaxed);
        Ok(())
    })
}

pub(super) fn stat(path: &str, follow: bool) -> Result<Stat, i64> {
    stat_at(None, path, follow)
}

pub(super) fn stat_at(dir: Option<u64>, path: &str, follow: bool) -> Result<Stat, i64> {
    with_root(|ns| ns.stat_at(dir, path, follow))
}

pub(super) fn fstat(fd: u64) -> Result<Stat, i64> {
    with_root(|ns| ns.stat_fd(fd))
}

pub(super) fn statfs(path: &str) -> Result<StatFs, i64> {
    with_root(|ns| {
        let location = ns.lookup(path)?;
        let fs = ns.tree.spec(location.mount).ok_or(-errno::ENOENT)?.fs;
        ns.volumes.get(fs).map(Volume::statfs).ok_or(-errno::ENOENT)
    })
}

pub(super) fn fstatfs(fd: u64) -> Result<StatFs, i64> {
    with_root(|ns| {
        let fs = match ns.file(fd)? {
            File::Regular { filesystem, .. } | File::Directory { filesystem, .. } => *filesystem,
            _ => return Err(-errno::ENODEV),
        };
        ns.volumes.get(fs).map(Volume::statfs).ok_or(-errno::ENOENT)
    })
}

/// `chown` and `fchownat` (contract K28 for the directory-relative form): `dir` is the directory
/// descriptor a relative `path` starts from, or None for the working directory.
pub(super) fn chown(
    dir: Option<u64>,
    path: &str,
    uid: u32,
    gid: u32,
    follow: bool,
) -> Result<(), i64> {
    with_root(|ns| {
        let location = ns.lookup_at(dir, path, follow)?;
        let mounted = ns.tree.spec(location.mount).ok_or(-errno::ENOENT)?;
        if mounted.flags.bits() & mount_flags::MS_RDONLY != 0 {
            return Err(-errno::EROFS);
        }
        let VnodeKey::Ino(inode) = location.vnode else {
            return Err(-errno::EINVAL);
        };
        ns.volumes.get_mut(mounted.fs).ok_or(-errno::ENOENT)?.chown(
            inode,
            uid,
            gid,
            &super::user::current_credentials(),
        )
    })
}

pub(super) fn chmod(path: &str, mode: u32) -> i64 {
    with_root(|ns| ns.chmod(path, mode)).map_or_else(|error| error, |()| 0)
}

pub(super) fn fchmod(fd: u64, mode: u32) -> i64 {
    with_root(|ns| {
        let (volume, inode) = ns.writable_volume(fd)?;
        volume.chmod(inode, mode, &super::user::current_credentials())
    })
    .map_or_else(|error| error, |()| 0)
}

pub(super) fn umask(mask: u64) -> i64 {
    let mask = u32::try_from(mask & 0o777).unwrap_or_default();
    with_root(|ns| Ok(i64::from(core::mem::replace(&mut ns.umask, mask))))
        .unwrap_or_else(|error| error)
}

pub(super) enum LinkSource<'a> {
    Hard(Option<u64>, &'a str, bool),
    Symbolic(&'a str),
}

pub(super) fn link(source: LinkSource<'_>, dir: Option<u64>, path: &str) -> Result<(), i64> {
    with_root(|ns| {
        if path.is_empty() {
            return Err(-errno::ENOENT);
        }
        if path.ends_with('/') {
            ns.lookup_at(dir, path, false)?;
            return Err(-errno::EEXIST);
        }
        let (mount, fs, entry) = ns.destination(dir, path)?;
        match source {
            LinkSource::Hard(old_dir, old, follow) => {
                let location = ns.lookup_at(old_dir, old, follow)?;
                if location.mount != mount {
                    return Err(-errno::EXDEV);
                }
                let (_, id) = ns.location_inode(&location)?;
                ns.volumes
                    .get_mut(fs)
                    .ok_or(-errno::ENOENT)?
                    .link(id, &entry)?;
            }
            LinkSource::Symbolic(target) => {
                if target.is_empty() {
                    return Err(-errno::ENOENT);
                }
                ns.volumes
                    .get_mut(fs)
                    .ok_or(-errno::ENOENT)?
                    .symlink(target, &entry)?;
            }
        }
        ns.emit_entry_watch(fs, &entry, inotify::CREATE, 0);
        Ok(())
    })
}

pub(super) fn set_times(
    fd: Option<u64>,
    path: Option<&str>,
    follow: bool,
    stamps: [Option<Timespec>; 2],
    now: Timespec,
    current: bool,
) -> Result<(), i64> {
    with_root(|ns| {
        let (volume, id) = match (path, fd) {
            (None, Some(fd)) => ns.writable_volume(fd)?,
            (path, fd) => {
                let loc = match path {
                    Some(path) => ns.lookup_at(fd, path, follow)?,
                    None => ns.cwd.clone(),
                };
                let (fs, id) = ns.location_inode(&loc)?;
                (ns.volume_through(fs, loc.mount)?, id)
            }
        };
        let stat = volume.stat(id)?;
        let cred = super::user::current_credentials();
        if !cred.may_chmod(stat.st_uid) {
            if !current {
                return Err(-errno::EPERM);
            }
            check_access(stat, &cred, false, true, false)?;
        }
        volume.set_times(id, stamps, now)
    })
}

/// `fchown(2)` on a regular file or directory descriptor (contract K23). `ID_UNCHANGED` (-1)
/// leaves that id as it is; the volume checks the caller's privilege.
pub(super) fn fchown(fd: u64, uid: u32, gid: u32) -> i64 {
    with_root(|ns| {
        let (volume, inode) = ns.writable_volume(fd)?;
        volume.chown(inode, uid, gid, &super::user::current_credentials())
    })
    .map_or_else(|error| error, |()| 0)
}

pub(super) fn unlink(fd: Option<u64>, path: &str, directory: bool) -> i64 {
    with_root(|ns| ns.unlink(fd, path, directory)).map_or_else(|error| error, |()| 0)
}

pub(super) fn rename(old_dir: Option<u64>, old: &str, new_dir: Option<u64>, new: &str) -> i64 {
    with_root(|ns| {
        for (directory, path) in [(old_dir, old), (new_dir, new)] {
            if path.is_empty() {
                return Err(-errno::ENOENT);
            }
            match ns.lookup_at(directory, path, false) {
                Ok(location) if ns.tree.root_loc(location.mount).as_ref() == Some(&location) => {
                    return Err(-errno::EBUSY);
                }
                Err(error) if error != -errno::ENOENT => return Err(error),
                _ => {}
            }
        }
        let (old_fs, old) = ns.replaceable_entry(old_dir, old)?;
        let (new_fs, new) = ns.replaceable_entry(new_dir, new)?;
        if old_fs != new_fs {
            return Err(-errno::EXDEV);
        }
        let volume = ns.volumes.get_mut(old_fs).ok_or(-errno::ENOENT)?;
        let moved = volume
            .lookup_nofollow(&old)
            .ok()
            .filter(|&inode| volume.lookup_nofollow(&new) != Ok(inode));
        let kind = moved
            .and_then(|inode| volume.stat(inode).ok())
            .map_or(0, |stat| {
                if stat.st_mode & file_mode::S_IFMT == file_mode::S_IFDIR {
                    inotify::ISDIR
                } else {
                    0
                }
            });
        volume.rename(&old, &new)?;
        if let Some(inode) = moved {
            ns.move_cookie = ns.move_cookie.wrapping_add(1).max(1);
            let cookie = ns.move_cookie;
            ns.emit_entry_watch(old_fs, &old, inotify::MOVED_FROM | kind, cookie);
            ns.emit_entry_watch(old_fs, &new, inotify::MOVED_TO | kind, cookie);
            ns.emit_watch((old_fs, inode), inotify::MOVE_SELF, "", 0);
        }
        Ok(())
    })
    .map_or_else(|error| error, |()| 0)
}

pub(super) fn mkdir(fd: Option<u64>, path: &str, mode: u32) -> i64 {
    with_root(|ns| ns.mkdir(fd, path, mode)).map_or_else(|error| error, |()| 0)
}

pub(super) fn open(dir: Option<u64>, path: &str, flags: u64, mode: u64) -> i64 {
    const O_NOCTTY: u32 = 0x100;
    const O_LARGEFILE: u32 = 0x8000;
    let allowed = open_flags::O_ACCMODE
        | open_flags::O_CLOEXEC
        | O_DIRECTORY
        | O_NOFOLLOW
        | open_flags::O_NONBLOCK
        | O_NOCTTY
        | O_LARGEFILE
        | open_flags::O_CREAT
        | open_flags::O_EXCL
        | open_flags::O_TRUNC
        | open_flags::O_APPEND;
    let Ok(flags) = u32::try_from(flags) else {
        return -errno::EINVAL;
    };
    let access = flags & open_flags::O_ACCMODE;
    if flags & !allowed != 0 || access == open_flags::O_ACCMODE {
        return -errno::EINVAL;
    }
    with_root(|ns| ns.open(dir, path, flags, u32::try_from(mode & 0o7777).unwrap_or(0)))
        .map_or_else(
            |error| error,
            |fd| i64::try_from(fd).unwrap_or(-errno::EINVAL),
        )
}

pub(super) fn blocking_reader(fd: u64) -> bool {
    with_root(|ns| {
        Ok(match ns.file(fd)? {
            File::Stream {
                peer_cred: None,
                flags,
                ..
            } => flags & (open_flags::O_ACCMODE | open_flags::O_NONBLOCK) == open_flags::O_RDONLY,
            // HATOS: a read on a connected AF_UNIX socket waits for the peer, as `recv` does
            // (contract K14).
            File::Stream {
                peer_cred: Some(_),
                flags,
                ..
            } => flags & (open_flags::O_ACCMODE | open_flags::O_NONBLOCK) == open_flags::O_RDWR,
            File::Console { access, status, .. } => {
                *access != open_flags::O_WRONLY && status & open_flags::O_NONBLOCK == 0
            }
            File::Inet(_, status)
            | File::Terminal { status, .. }
            | File::Signal { flags: status, .. } => status & open_flags::O_NONBLOCK == 0,
            _ => false,
        })
    })
    .unwrap_or(false)
}

pub(super) fn read(fd: u64, output: &mut [u8]) -> i64 {
    with_root(|ns| {
        let result = ns.read(fd, output);
        ns.finish_read_edges(fd, result == Err(-errno::EAGAIN));
        result
    })
    .map_or_else(
        |error| error,
        |len| i64::try_from(len).unwrap_or(-errno::EINVAL),
    )
}

fn poll_open(ns: &Namespace, file: &File, events: i16) -> Result<i16, i64> {
    use kernel_core::abi::poll::{POLLERR, POLLHUP, POLLIN, POLLOUT};
    let ready = match file {
        File::Input(input, _) => i16::from(super::ps2::ready(*input)) * POLLIN,
        File::Timer { timer, .. } => i16::from(timer.ready()) * POLLIN,
        File::Inotify(watches, _) => i16::from(watches.ready()) * POLLIN,
        File::Signal { mask, .. } => i16::from(super::user::pending_signals(*mask) != 0) * POLLIN,
        File::DrmCard(card) => i16::from(card.events_ready()) * POLLIN,
        File::Inet(socket, _) => socket.borrow_mut().poll(events),
        File::DmaBuf { .. } | File::UeventMonitor { .. } => 0,
        File::EventCounter { value, .. } => {
            (i16::from(*value != 0) * POLLIN) | (i16::from(*value < u64::MAX - 1) * POLLOUT)
        }
        File::Epoll(watches) => {
            i16::from(watches.iter().any(|watch| epoll_ready(ns, watch) != 0)) * POLLIN
        }
        File::Console { access, .. } => {
            let readable = *access != open_flags::O_WRONLY && super::serial_input_ready();
            let writable = *access != open_flags::O_RDONLY;
            (i16::from(readable) * POLLIN) | (i16::from(writable) * POLLOUT)
        }
        File::Stream {
            peer,
            flags,
            incoming,
            shutdown,
            ..
        } => {
            let access = flags & open_flags::O_ACCMODE;
            let remote = peer.and_then(|id| ns.files.get(&id));
            let eof = shutdown & 1 != 0
                || !matches!(remote, Some(File::Stream { shutdown, .. }) if shutdown & 2 == 0);
            let read = access != open_flags::O_WRONLY && (!incoming.is_empty() || eof);
            let min_free = if access == open_flags::O_WRONLY {
                PIPE_BUF
            } else {
                1
            };
            let write = access != open_flags::O_RDONLY
                && (shutdown & 2 != 0
                    || matches!(
                        remote,
                        Some(File::Stream { incoming, shutdown, .. })
                            if STREAM_CAPACITY.saturating_sub(incoming.len()) >= min_free
                                || shutdown & 1 != 0
                    ));
            let hangup = if peer.is_none() {
                if access == open_flags::O_WRONLY {
                    POLLERR
                } else {
                    POLLHUP
                }
            } else {
                0
            };
            (i16::from(read) * POLLIN) | (i16::from(write) * POLLOUT) | hangup
        }
        File::Datagram(socket) => {
            let eof = socket.seqpacket && ns.packet_eof(socket);
            let readable = !socket.queue.is_empty() || eof;
            let writable = match socket.peer {
                Some(peer) => {
                    socket.shutdown & 2 != 0
                        || match ns.files.get(&peer) {
                            Some(File::Datagram(target)) => {
                                target.queue.len() < DATAGRAM_MAX_QUEUE || target.shutdown & 1 != 0
                            }
                            _ => true,
                        }
                }
                None => true,
            };
            (i16::from(readable) * POLLIN)
                | (i16::from(writable) * POLLOUT)
                | (i16::from(eof) * POLLHUP)
        }
        File::Listener { pending, .. } => i16::from(!pending.is_empty()) * POLLIN,
        File::Terminal { index, master, .. } => {
            let pair = ns.ptys.get(index).ok_or(-errno::EIO)?;
            if *master {
                pair.poll_master(events)
            } else {
                pair.poll_slave(events)
            }
        }
        File::Playback(_) => POLLOUT,
        #[cfg(feature = "x86-installed")]
        File::Update(_) => POLLIN | POLLOUT,
        File::Directory { .. }
        | File::Regular { .. }
        | File::Memfd(_)
        | File::Null { .. }
        | File::Random { .. }
        | File::Framebuffer { .. } => POLLIN | POLLOUT,
    };
    Ok(ready & (events | POLLERR | POLLHUP))
}

pub(super) fn poll(fd: u64, events: i16) -> i16 {
    with_root(|ns| poll_open(ns, ns.file(fd)?, events)).unwrap_or(kernel_core::abi::poll::POLLNVAL)
}

fn epoll_ready(ns: &Namespace, watch: &EpollWatch) -> u32 {
    epoll_poll_mask(ns, watch) & !watch.delivered
}

fn epoll_poll_mask(ns: &Namespace, watch: &EpollWatch) -> u32 {
    if !watch.armed {
        return 0;
    }
    let Some(file) = ns.files.get(&watch.file) else {
        return 0;
    };
    let events = i16::try_from(watch.events & 0x7fff).unwrap_or(0);
    let ready = poll_open(ns, file, events).unwrap_or(0);
    u32::try_from(ready).unwrap_or(0)
}

pub(super) fn memfd_create(flags: u64) -> Result<i64, i64> {
    const MFD_CLOEXEC: u64 = 1;
    const MFD_ALLOW_SEALING: u64 = 2;
    if flags & !(MFD_CLOEXEC | MFD_ALLOW_SEALING) != 0 {
        return Err(-errno::EINVAL);
    }
    with_root(|ns| {
        let fd = ns.allocate_fd(0)?;
        ns.install(
            fd,
            File::Memfd(super::memfd::MemFile::new(
                ns.next_file,
                flags & MFD_ALLOW_SEALING != 0,
            )),
            flags & MFD_CLOEXEC != 0,
        );
        i64::try_from(fd).map_err(|_| -errno::EMFILE)
    })
}

pub(super) fn map_memfd(
    fd: u64,
    offset: usize,
    length: usize,
    writable: bool,
) -> Result<Option<alloc::rc::Rc<super::memfd::Lease>>, i64> {
    with_root(|ns| match ns.file(fd)? {
        File::Memfd(file) => file.mapping(offset, length, writable).map(Some),
        _ => Ok(None),
    })
}

pub(super) fn signalfd(fd: i32, mask: u64, flags: u64) -> Result<i64, i64> {
    use kernel_core::abi::eventfd::{EFD_CLOEXEC, EFD_NONBLOCK};
    if flags & !(EFD_CLOEXEC | EFD_NONBLOCK) != 0 {
        return Err(-errno::EINVAL);
    }
    with_root(|ns| {
        if fd == -1 {
            let fd = ns.allocate_fd(0)?;
            let status = if flags & EFD_NONBLOCK == 0 {
                0
            } else {
                open_flags::O_NONBLOCK
            };
            ns.install(
                fd,
                File::Signal {
                    mask,
                    flags: status,
                },
                flags & EFD_CLOEXEC != 0,
            );
            return i64::try_from(fd).map_err(|_| -errno::EMFILE);
        }
        let descriptor = u64::try_from(fd).map_err(|_| -errno::EBADF)?;
        let File::Signal { mask: current, .. } = ns.file_mut(descriptor)? else {
            return Err(-errno::EINVAL);
        };
        *current = mask;
        ns.clear_drained_edges(descriptor);
        Ok(i64::from(fd))
    })
}

pub(super) fn inotify_init(flags: u64) -> Result<i64, i64> {
    use kernel_core::abi::eventfd::{EFD_CLOEXEC, EFD_NONBLOCK};
    if flags & !(EFD_CLOEXEC | EFD_NONBLOCK) != 0 {
        return Err(-errno::EINVAL);
    }
    with_root(|ns| {
        let fd = ns.allocate_fd(0)?;
        let status = if flags & EFD_NONBLOCK == 0 {
            0
        } else {
            open_flags::O_NONBLOCK
        };
        ns.install(
            fd,
            File::Inotify(inotify::Inotify::new(), status),
            flags & EFD_CLOEXEC != 0,
        );
        i64::try_from(fd).map_err(|_| -errno::EMFILE)
    })
}

pub(super) fn inotify_add(fd: u64, path: &str, mask: u32) -> Result<i64, i64> {
    with_root(|ns| {
        let location = ns.lookup_path(path, mask & 0x0200_0000 == 0)?;
        if mask & 0x0100_0000 != 0
            && ns.stat_location(&location)?.st_mode & file_mode::S_IFMT != file_mode::S_IFDIR
        {
            return Err(-errno::ENOTDIR);
        }
        let filesystem = ns.tree.spec(location.mount).ok_or(-errno::ENOENT)?.fs;
        let VnodeKey::Ino(inode) = location.vnode else {
            return Err(-errno::EINVAL);
        };
        let File::Inotify(watches, _) = ns.file_mut(fd)? else {
            return Err(-errno::EINVAL);
        };
        watches.add((filesystem, inode), mask).map(i64::from)
    })
}

pub(super) fn inotify_remove(fd: u64, descriptor: i32) -> Result<i64, i64> {
    with_root(|ns| {
        let File::Inotify(watches, _) = ns.file_mut(fd)? else {
            return Err(-errno::EINVAL);
        };
        watches.remove(descriptor)?;
        Ok(0)
    })
}

pub(super) fn notification_create(number: u64, value: u64, flags: u64) -> Result<i64, i64> {
    use kernel_core::abi::eventfd::{EFD_CLOEXEC, EFD_NONBLOCK, EFD_SEMAPHORE};
    let allowed = EFD_CLOEXEC | EFD_NONBLOCK | if number == 290 { EFD_SEMAPHORE } else { 0 };
    if flags & !allowed != 0 {
        return Err(-errno::EINVAL);
    }
    let status = if flags & EFD_NONBLOCK == 0 {
        0
    } else {
        open_flags::O_NONBLOCK
    };
    let file = if number == 290 {
        File::EventCounter {
            value: u64::from(u32::try_from(value).map_err(|_| -errno::EINVAL)?),
            semaphore: flags & EFD_SEMAPHORE != 0,
            flags: status,
        }
    } else {
        File::Timer {
            timer: super::notify::Timer::new(value)?,
            flags: status,
        }
    };
    with_root(|ns| {
        let fd = ns.allocate_fd(0)?;
        ns.install(fd, file, flags & EFD_CLOEXEC != 0);
        i64::try_from(fd).map_err(|_| -errno::EMFILE)
    })
}

pub(super) fn timer_spec(fd: u64, request: Option<(u64, [i64; 4])>) -> Result<[i64; 4], i64> {
    with_root(|ns| {
        let File::Timer { timer, .. } = ns.file_mut(fd)? else {
            return Err(-errno::EINVAL);
        };
        if let Some((flags, spec)) = request {
            timer.set(flags, spec)
        } else {
            timer.get()
        }
    })
}

pub(super) fn epoll_create(flags: u64) -> i64 {
    if flags & !epoll::EPOLL_CLOEXEC != 0 {
        return -errno::EINVAL;
    }
    with_root(|ns| {
        let fd = ns.allocate_fd(0)?;
        ns.install(fd, File::Epoll(VecDeque::new()), flags != 0);
        i64::try_from(fd).map_err(|_| -errno::EMFILE)
    })
    .unwrap_or_else(|error| error)
}

const EPOLL_NESTING_LIMIT: usize = 5;

fn epoll_chain_fits(ns: &Namespace, current: u64, added: (u64, u64), depth: usize) -> bool {
    let Some(File::Epoll(watches)) = ns.files.get(&current) else {
        return true;
    };
    if depth == EPOLL_NESTING_LIMIT {
        return false;
    }
    let next = (current == added.0).then_some(added.1);
    watches
        .iter()
        .map(|watch| watch.file)
        .chain(next)
        .all(|child| epoll_chain_fits(ns, child, added, depth + 1))
}

fn check_epoll_add(ns: &Namespace, epfd: u64, file: u64) -> Result<(), i64> {
    let parent = ns.descriptors.get(&epfd).ok_or(-errno::EBADF)?.file;
    if parent == file {
        return Err(-errno::EINVAL);
    }
    if matches!(ns.files.get(&file), Some(File::Epoll(_)))
        && !ns
            .files
            .iter()
            .filter(|(_, open)| matches!(open, File::Epoll(_)))
            .all(|(&id, _)| epoll_chain_fits(ns, id, (parent, file), 0))
    {
        return Err(-errno::ELOOP);
    }
    Ok(())
}

pub(super) fn epoll_ctl(epfd: u64, op: u64, fd: u64, events: u32, data: u64) -> i64 {
    const SUPPORTED: u32 = epoll::EPOLLIN
        | epoll::EPOLLPRI
        | epoll::EPOLLOUT
        | epoll::EPOLLERR
        | epoll::EPOLLHUP
        | epoll::EPOLLRDHUP
        | epoll::EPOLLONESHOT
        | epoll::EPOLLET;
    with_root(|ns| {
        if events & !SUPPORTED != 0 {
            return Err(-errno::EINVAL);
        }
        let file = ns.descriptors.get(&fd).ok_or(-errno::EBADF)?.file;
        match ns.file(fd)? {
            File::Directory { .. } | File::Regular { .. } => return Err(-errno::EPERM),
            _ => {}
        }
        if op == epoll::EPOLL_CTL_ADD {
            check_epoll_add(ns, epfd, file)?;
        }
        let File::Epoll(watches) = ns.file_mut(epfd)? else {
            return Err(-errno::EINVAL);
        };
        let index = watches
            .iter()
            .position(|watch| watch.fd == fd && watch.file == file);
        let watch = EpollWatch {
            fd,
            file,
            events,
            data,
            armed: true,
            delivered: 0,
        };
        match (op, index) {
            (epoll::EPOLL_CTL_ADD, None) => watches.push_back(watch),
            (epoll::EPOLL_CTL_ADD, Some(_)) => return Err(-errno::EEXIST),
            (epoll::EPOLL_CTL_MOD, Some(index)) => watches[index] = watch,
            (epoll::EPOLL_CTL_DEL, Some(index)) => {
                watches.remove(index);
            }
            (epoll::EPOLL_CTL_MOD | epoll::EPOLL_CTL_DEL, None) => return Err(-errno::ENOENT),
            _ => return Err(-errno::EINVAL),
        }
        Ok(())
    })
    .map_or_else(|error| error, |()| 0)
}

pub(super) fn epoll_wait(fd: u64, output: &mut [u8]) -> i64 {
    with_root(|ns| {
        let File::Epoll(watches) = ns.file_mut(fd)? else {
            return Err(-errno::EINVAL);
        };
        let mut watches = core::mem::take(watches);
        let mut emitted = 0;
        for _ in 0..watches.len() {
            if emitted == output.len() / 12 {
                break;
            }
            let Some(mut watch) = watches.pop_front() else {
                break;
            };
            let ready = epoll_poll_mask(ns, &watch);
            watch.delivered &= ready;
            let events = ready & !watch.delivered;
            if events != 0 {
                let offset = emitted * 12;
                output[offset..offset + 4].copy_from_slice(&events.to_le_bytes());
                output[offset + 4..offset + 12].copy_from_slice(&watch.data.to_le_bytes());
                emitted += 1;
                watch.armed = watch.events & epoll::EPOLLONESHOT == 0;
                if watch.events & epoll::EPOLLET != 0 {
                    watch.delivered |= events;
                }
            }
            watches.push_back(watch);
        }
        let File::Epoll(slot) = ns.file_mut(fd)? else {
            return Err(-errno::EINVAL);
        };
        *slot = watches;
        ns.clear_drained_edges(fd);
        i64::try_from(emitted).map_err(|_| -errno::EOVERFLOW)
    })
    .unwrap_or_else(|error| error)
}

/// The bytes of a readable regular file that still lives in the boot archive,
/// which is part of the kernel image and never changes.
pub(super) fn archive_file(fd: u64) -> Option<&'static [u8]> {
    with_root(|ns| {
        let File::Regular {
            filesystem,
            inode,
            flags,
            ..
        } = ns.file(fd)?
        else {
            return Err(-errno::ESPIPE);
        };
        if *flags & open_flags::O_ACCMODE == open_flags::O_WRONLY {
            return Err(-errno::EBADF);
        }
        let Some(Volume::Memory(volume)) = ns.volumes.get(*filesystem) else {
            return Err(-errno::ENOENT);
        };
        match volume.inode(*inode).map(|inode| &inode.kind) {
            Some(kernel_core::vfs::InodeKind::File(alloc::borrow::Cow::Borrowed(bytes))) => {
                Ok(*bytes)
            }
            _ => Err(-errno::ENOENT),
        }
    })
    .ok()
}

/// The file behind a descriptor, when a mapping may take it as file pages (research R4): a
/// regular file that is not in the boot archive. `None` for other descriptors, and `EACCES` for a
/// write-only one. The flag is set for a file that was opened on a `noexec` mount.
pub(super) fn mapped_file(fd: u64) -> Result<Option<(kernel_core::filemap::FileId, bool)>, i64> {
    with_root(|ns| {
        // HATOS: A descriptor that is not a regular file (a memfd, the framebuffer, or a bad
        // number) is not this path's to judge, so the caller tries the other mapping paths.
        let Ok(File::Regular {
            filesystem,
            inode,
            flags,
            noexec,
            ..
        }) = ns.file(fd)
        else {
            return Ok(None);
        };
        if *flags & open_flags::O_ACCMODE == open_flags::O_WRONLY {
            return Err(-errno::EACCES);
        }
        let volume = ns.volumes.get(*filesystem).ok_or(-errno::ENOENT)?;
        // A noexec file always takes file pages, which record that.
        if !*noexec
            && let Volume::Memory(memory) = volume
            && let Some(kernel_core::vfs::InodeKind::File(alloc::borrow::Cow::Borrowed(_))) =
                memory.inode(*inode).map(|inode| &inode.kind)
        {
            return Ok(None);
        }
        let file = kernel_core::filemap::FileId {
            filesystem: *filesystem,
            inode: *inode,
            generation: volume.generation(*inode)?,
        };
        Ok(Some((file, *noexec)))
    })
}

/// Whether `fd` is a file that was opened on a `noexec` mount, which cannot be mapped executable.
pub(super) fn opened_noexec(fd: u64) -> bool {
    with_root(|ns| Ok(matches!(ns.file(fd)?, File::Regular { noexec: true, .. }))).unwrap_or(false)
}

/// Reads `output.len()` bytes of a file from `offset`, for the file cache. Returns the count, which
/// is short at the end of the file.
pub(super) fn read_file(
    file: kernel_core::filemap::FileId,
    offset: usize,
    output: &mut [u8],
) -> Result<usize, i64> {
    with_root(|ns| {
        let volume = ns.volumes.get(file.filesystem).ok_or(-errno::ENOENT)?;
        volume.read_at(file.inode, offset, output)
    })
}

/// Retains the inode of a mapped file so it stays readable after `unlink` and `close` (#616).
pub(super) fn retain_mapped_file(file: kernel_core::filemap::FileId) -> Result<(), i64> {
    with_root(|ns| {
        ns.volumes
            .get_mut(file.filesystem)
            .ok_or(-errno::ENOENT)?
            .retain(file.inode)
    })
}

/// Releases the inode reference held by an address space for a mapped file (#616).
pub(super) fn release_mapped_file(file: kernel_core::filemap::FileId) {
    let _ = with_root(|ns| {
        if let Some(volume) = ns.volumes.get_mut(file.filesystem)
            && volume.release(file.inode).is_err()
        {
            super::serial("HATOS x86 kernel: failed to release unmapped file inode\r\n");
        }
        Ok(())
    });
}

pub(super) fn pread(fd: u64, output: &mut [u8], offset: usize) -> i64 {
    with_root(|ns| {
        #[cfg(feature = "x86-installed")]
        if let File::Update(file) = ns.file(fd)? {
            return file.read_at(offset, output);
        }
        if let File::Memfd(file) = ns.file(fd)? {
            return file.read_at(offset, output);
        }
        let File::Regular {
            filesystem,
            inode,
            flags,
            ..
        } = ns.file(fd)?
        else {
            return Err(-errno::ESPIPE);
        };
        if *flags & open_flags::O_ACCMODE == open_flags::O_WRONLY {
            return Err(-errno::EBADF);
        }
        let volume = ns.volumes.get(*filesystem).ok_or(-errno::ENOENT)?;
        volume.read_at(*inode, offset, output)
    })
    .map_or_else(
        |error| error,
        |count| i64::try_from(count).unwrap_or(-errno::EOVERFLOW),
    )
}

pub(super) fn pwrite(fd: u64, input: &[u8], offset: usize) -> i64 {
    with_root(|ns| {
        #[cfg(feature = "x86-installed")]
        if let File::Update(file) = ns.file(fd)? {
            return file.write_at(offset, input);
        }
        if let File::Memfd(file) = ns.file_mut(fd)? {
            return file.write_at(offset, input);
        }
        let File::Regular {
            filesystem,
            inode,
            flags,
            ..
        } = *ns.file(fd)?
        else {
            return Err(-errno::ESPIPE);
        };
        if flags & open_flags::O_ACCMODE == open_flags::O_RDONLY {
            return Err(-errno::EBADF);
        }
        if input.is_empty() {
            return Ok(0);
        }
        let volume = ns.volumes.get_mut(filesystem).ok_or(-errno::ENOENT)?;
        let start = if flags & open_flags::O_APPEND != 0 {
            usize::try_from(volume.stat(inode)?.st_size).map_err(|_| -errno::EOVERFLOW)?
        } else {
            offset
        };
        let count = volume.write_at(inode, start, input)?;
        if count != 0 {
            let generation = volume.generation(inode).unwrap_or(0);
            super::lazy::sync_file_write(
                kernel_core::filemap::FileId {
                    filesystem,
                    inode,
                    generation,
                },
                start as u64,
                &input[..count],
            );
        }
        Ok(count)
    })
    .map_or_else(
        |error| error,
        |count| i64::try_from(count).unwrap_or(-errno::EOVERFLOW),
    )
}

pub(super) fn ftruncate(fd: u64, length: usize) -> i64 {
    with_root(|ns| {
        if let File::Memfd(file) = ns.file_mut(fd)? {
            return file.resize(length, true).map(|refresh| (refresh, None));
        }
        let File::Regular {
            filesystem,
            inode,
            flags,
            ..
        } = *ns.file(fd)?
        else {
            return Err(-errno::EINVAL);
        };
        if flags & open_flags::O_ACCMODE == open_flags::O_RDONLY {
            return Err(-errno::EINVAL);
        }
        let volume = ns.volumes.get_mut(filesystem).ok_or(-errno::ENOENT)?;
        let generation = volume.generation(inode).unwrap_or(0);
        volume.truncate(inode, length)?;
        let file = kernel_core::filemap::FileId {
            filesystem,
            inode,
            generation,
        };
        let tail = length % 4096;
        if tail != 0 {
            super::lazy::sync_file_zero(file, length as u64, (4096 - tail) as u64);
        }
        let first_past_eof = (length as u64).div_ceil(4096) * 4096;
        Ok((false, Some((file, first_past_eof))))
    })
    .map_or_else(
        |error| error,
        |(refresh, invalidate)| {
            if let Some((file, first_past_eof)) = invalidate {
                super::user::invalidate_file_pages_from(file, first_past_eof);
            }
            if refresh {
                super::user::refresh_shared_pages();
            }
            0
        },
    )
}

/// `fallocate(2)` with mode 0, `FALLOC_FL_KEEP_SIZE`, or `FALLOC_FL_PUNCH_HOLE | FALLOC_FL_KEEP_SIZE`
/// (contract K28, #540). On ext4, mode 0 and `KEEP_SIZE` reserve unwritten extents (failing with
/// `ENOSPC` when free space is exhausted) and `PUNCH_HOLE | KEEP_SIZE` zeroes partial edge blocks
/// and frees full interior blocks. On memory files and memfds, mode 0 grows the file and
/// `PUNCH_HOLE | KEEP_SIZE` zeroes the range without changing size. The argument checks, in
/// Linux's order, are in `kernel_core::fallocate`.
pub(super) fn fallocate(fd: u64, mode: u32, offset: i64, length: i64) -> i64 {
    use kernel_core::fallocate::{Target, check};
    with_root(|ns| {
        let (target, writable) = match ns.file(fd)? {
            File::Regular { flags, .. } => (
                Target::Regular,
                flags & open_flags::O_ACCMODE != open_flags::O_RDONLY,
            ),
            File::Memfd(file) => (Target::Regular, file.writable()),
            File::Directory { .. } => (Target::Directory, false),
            File::Stream { flags, .. } => (
                // A socket is read and written at once (O_RDWR); a pipe end is one or the other.
                if flags & open_flags::O_ACCMODE == open_flags::O_RDWR {
                    Target::Other
                } else {
                    Target::Fifo
                },
                flags & open_flags::O_ACCMODE != open_flags::O_RDONLY,
            ),
            _ => (Target::Other, true),
        };
        let allocation = check(mode, offset, length, target, writable)?;
        let offset = u64::try_from(allocation.offset).map_err(|_| -errno::EINVAL)?;
        let length =
            u64::try_from(allocation.end - allocation.offset).map_err(|_| -errno::EINVAL)?;
        if let File::Memfd(file) = ns.file_mut(fd)? {
            if allocation.punch_hole {
                let offset = usize::try_from(offset).map_err(|_| -errno::EFBIG)?;
                let length = usize::try_from(length).map_err(|_| -errno::EFBIG)?;
                file.punch_hole(offset, length)?;
                return Ok(false);
            }
            let size = i64::try_from(file.length()).unwrap_or(i64::MAX);
            if allocation.keep_size || allocation.end <= size {
                return Ok(false);
            }
            return file.resize(usize::try_from(allocation.end).unwrap_or(usize::MAX), false);
        }
        let File::Regular {
            filesystem, inode, ..
        } = *ns.file(fd)?
        else {
            return Err(-errno::ENODEV);
        };
        let (volume, _) = ns.writable_volume(fd)?;
        let generation = volume.generation(inode).unwrap_or(0);
        volume.fallocate(
            inode,
            offset,
            length,
            allocation.keep_size,
            allocation.punch_hole,
        )?;
        if allocation.punch_hole {
            super::lazy::sync_file_zero(
                kernel_core::filemap::FileId {
                    filesystem,
                    inode,
                    generation,
                },
                offset,
                length,
            );
        }
        Ok(false)
    })
    .map_or_else(
        |error| error,
        |refresh| {
            if refresh {
                super::user::refresh_shared_pages();
            }
            0
        },
    )
}

pub(super) fn getdents64(fd: u64, output: &mut [u8]) -> i64 {
    with_root(|ns| ns.getdents64(fd, output)).map_or_else(
        |error| error,
        |len| i64::try_from(len).unwrap_or(-errno::EOVERFLOW),
    )
}

pub(super) fn write(fd: u64, input: &[u8]) -> i64 {
    with_root(|ns| {
        let result = ns.write(fd, input);
        ns.finish_write_edges(fd, result == Err(-errno::EAGAIN));
        result
    })
    .map_or_else(
        |error| error,
        |len| i64::try_from(len).unwrap_or(-errno::EINVAL),
    )
}

pub(super) fn record_lock(fd: u64, command: u64, lock: &mut Flock) -> Result<(), i64> {
    with_root(|ns| {
        let File::Regular {
            filesystem,
            inode,
            offset,
            flags,
            ..
        } = *ns.file(fd)?
        else {
            return Err(-errno::EBADF);
        };
        let is_get = command == fd_cmd::F_GETLK;
        let kind = match lock.l_type {
            fd_cmd::F_RDLCK => {
                if !is_get && flags & open_flags::O_ACCMODE == open_flags::O_WRONLY {
                    return Err(-errno::EBADF);
                }
                Some(LockKind::Read)
            }
            fd_cmd::F_WRLCK => {
                if !is_get && flags & open_flags::O_ACCMODE == open_flags::O_RDONLY {
                    return Err(-errno::EBADF);
                }
                Some(LockKind::Write)
            }
            fd_cmd::F_UNLCK if !is_get => None,
            _ => return Err(-errno::EINVAL),
        };
        let size = ns
            .volumes
            .get(filesystem)
            .ok_or(-errno::ENOENT)?
            .stat(inode)?
            .st_size;
        let range = resolve_byte_range(
            lock.l_whence,
            lock.l_start,
            lock.l_len,
            offset as u64,
            u64::try_from(size).map_err(|_| -errno::EIO)?,
        )?;
        let key = FileKey {
            dev: u64::from(filesystem.0),
            ino: inode,
        };
        let owner = LockOwner::Process(super::user::current_pid().cast_unsigned());
        if is_get {
            if let Some(conflict) = ns
                .locks
                .getlk(key, owner, kind.ok_or(-errno::EINVAL)?, range)
            {
                *lock = Flock {
                    l_type: conflict.kind.to_fcntl_type(),
                    l_whence: 0,
                    l_start: i64::try_from(conflict.range.start).unwrap_or(i64::MAX),
                    l_len: conflict.len_for_getlk(),
                    l_pid: conflict.pid(),
                };
            } else {
                lock.l_type = fd_cmd::F_UNLCK;
            }
            return Ok(());
        }
        ns.locks.setlk(key, owner, kind, range).map_err(|conflict| {
            if conflict.is_some() {
                -errno::EAGAIN
            } else {
                -errno::ENOMEM
            }
        })
    })
}

pub(super) fn flock(fd: u64, operation: u32) -> Result<(), i64> {
    with_root(|ns| {
        let id = ns.descriptors.get(&fd).ok_or(-errno::EBADF)?.file;
        let File::Regular {
            filesystem, inode, ..
        } = ns.file(fd)?
        else {
            return Err(-errno::EBADF);
        };
        let key = FileKey {
            dev: u64::from(filesystem.0),
            ino: *inode,
        };
        ns.locks.flock(key, id, operation)
    })
}

pub(super) fn readlink(fd: Option<u64>, path: &str) -> Result<String, i64> {
    with_root(|ns| {
        let (parent, name) = path.rsplit_once('/').unwrap_or((".", path));
        if matches!(name, "exe" | "mnt" | "user") {
            let parent = ns.lookup_at(fd, if parent.is_empty() { "/" } else { parent }, true)?;
            let spec = ns.tree.spec(parent.mount).ok_or(-errno::ENOENT)?;
            if spec.fstype == "proc"
                && let VnodeKey::Ino(inode) = parent.vnode
            {
                let directory = ns
                    .volumes
                    .get(spec.fs)
                    .ok_or(-errno::ENOENT)?
                    .node_path(inode)?;
                match directory.as_str() {
                    "/self" if name == "exe" => return Ok(ns.executable.clone()),
                    "/self/ns" => return ns.namespace_link(name).ok_or(-errno::ENOENT),
                    _ => {}
                }
            }
        }
        let location = ns.lookup_at(fd, path, false)?;
        let filesystem = ns.tree.spec(location.mount).ok_or(-errno::ENOENT)?.fs;
        let VnodeKey::Ino(inode) = location.vnode else {
            return Err(-errno::EINVAL);
        };
        ns.volumes
            .get(filesystem)
            .ok_or(-errno::ENOENT)?
            .readlink_node(inode)
    })
}

pub(super) fn close(fd: u64) -> i64 {
    with_root(|ns| ns.close(fd)).map_or_else(|error| error, |()| 0)
}

pub(super) fn dma_buf_create(
    buffer: alloc::rc::Rc<super::drm::Buffer>,
    flags: u32,
) -> Result<u32, i64> {
    with_root(|ns| {
        let fd = ns.allocate_fd(0)?;
        let result = u32::try_from(fd).map_err(|_| -errno::EMFILE)?;
        let access = flags & open_flags::O_ACCMODE;
        ns.install(
            fd,
            File::DmaBuf { buffer, access },
            flags & open_flags::O_CLOEXEC != 0,
        );
        Ok(result)
    })
}

pub(super) fn dma_buf(fd: u64, writable: bool) -> Result<alloc::rc::Rc<super::drm::Buffer>, i64> {
    with_root(|ns| match ns.file(fd)? {
        File::DmaBuf { buffer, access } => {
            if writable && *access != open_flags::O_RDWR {
                return Err(-errno::EACCES);
            }
            Ok(alloc::rc::Rc::clone(buffer))
        }
        _ => Err(-errno::ENODEV),
    })
}

pub(super) fn sync_file(fd: u64) -> i64 {
    with_root(|ns| match ns.file(fd)? {
        File::Regular { filesystem, .. } | File::Directory { filesystem, .. } => {
            ns.volumes.get(*filesystem).ok_or(-errno::ENOENT)?.sync()
        }
        #[cfg(feature = "x86-installed")]
        File::Update(file) => file.device.borrow_mut().flush(),
        File::Memfd(_) => Ok(()),
        _ => Err(-errno::EINVAL),
    })
    .map_or_else(|error| error, |()| 0)
}

pub(super) fn seek(fd: u64, offset: u64, whence: u64) -> i64 {
    with_root(|ns| {
        let length = match (ns.file(fd)?, whence) {
            (
                File::Regular {
                    filesystem, inode, ..
                },
                2,
            ) => usize::try_from(ns.stat_inode(*filesystem, *inode)?.st_size)
                .map_err(|_| -errno::EOVERFLOW)?,
            _ => 0,
        };
        let displacement = i64::from_ne_bytes(offset.to_ne_bytes());
        match ns.file_mut(fd)? {
            File::Regular {
                offset: current, ..
            } => seek_offset(current, length, displacement, whence),
            File::DmaBuf { buffer, .. } => match (offset, whence) {
                (0, 0) => Ok(0),
                (0, 2) => i64::try_from(buffer.size()).map_err(|_| -errno::EOVERFLOW),
                _ => Err(-errno::EINVAL),
            },
            #[cfg(feature = "x86-installed")]
            File::Update(file) => {
                let size = file.size();
                seek_offset(&mut file.offset, size, displacement, whence)
            }
            File::Memfd(file) => file.seek(displacement, whence),
            File::Terminal { .. } | File::Playback(_) => Err(-errno::ESPIPE),
            _ => Err(-errno::ENODEV),
        }
    })
    .unwrap_or_else(|error| error)
}

pub(super) fn seek_offset(
    current: &mut usize,
    length: usize,
    displacement: i64,
    whence: u64,
) -> Result<i64, i64> {
    let base = match whence {
        0 => 0,
        1 => *current,
        2 => length,
        _ => return Err(-errno::EINVAL),
    };
    let position = i64::try_from(base)
        .map_err(|_| -errno::EOVERFLOW)?
        .checked_add(displacement)
        .ok_or(-errno::EOVERFLOW)?;
    *current = usize::try_from(position).map_err(|_| -errno::EINVAL)?;
    Ok(position)
}

pub(super) fn is_drm_card(fd: u64) -> bool {
    with_root(|ns| Ok(matches!(ns.file(fd)?, File::DrmCard(_)))).unwrap_or(false)
}

pub(super) fn drm_card<T>(
    fd: u64,
    operation: impl FnOnce(&mut super::drm::Card) -> Result<T, i64>,
) -> Result<T, i64> {
    with_root(|ns| match ns.file_mut(fd)? {
        File::DrmCard(card) => operation(card),
        _ => Err(-errno::ENODEV),
    })
}

pub(super) fn framebuffer(fd: u64, writable: bool) -> Result<super::gop::Framebuffer, i64> {
    with_root(|ns| {
        let File::Framebuffer { access } = ns.file(fd)? else {
            return Err(-errno::ENODEV);
        };
        if *access == open_flags::O_WRONLY || (writable && *access != open_flags::O_RDWR) {
            return Err(-errno::EACCES);
        }
        ns.framebuffer.ok_or(-errno::ENODEV)
    })
}

pub(super) fn input_device(fd: u64) -> Result<super::ps2::Input, i64> {
    with_root(|ns| match ns.file(fd)? {
        File::Input(input, _) => Ok(*input),
        _ => Err(-errno::ENOTTY),
    })
}

pub(super) fn input_clock(fd: u64, clock: i32) -> i64 {
    with_root(|ns| {
        if !matches!(ns.file(fd)?, File::Input(..)) {
            return Err(-errno::ENOTTY);
        }
        if clock != 1 {
            return Err(-errno::EINVAL);
        }
        Ok(0)
    })
    .unwrap_or_else(|error| error)
}

pub(super) fn require_virtual_console(fd: u64) -> Result<(), i64> {
    with_root(|ns| match ns.file(fd)? {
        File::Console {
            rdev: 0x0400 | 0x0401,
            ..
        } => Ok(()),
        _ => Err(-errno::ENOTTY),
    })
}

pub(super) fn console_ioctl(fd: u64, request: u32, value: u64) -> i64 {
    with_root(|ns| {
        if !matches!(ns.file(fd)?, File::Console { rdev: 0x0401, .. }) {
            return Err(-errno::ENOTTY);
        }
        match (request, value & u64::from(u32::MAX)) {
            (0x4b3a, 1) | (0x4b45, 4) if ns.framebuffer.is_some() => Ok(0),
            (0x4b3a, 0) | (0x4b45, 1) => Ok(0), // KD_TEXT and K_XLATE
            _ => Err(-errno::EINVAL),
        }
    })
    .unwrap_or_else(|error| error)
}

pub(super) fn open_pty_peer(fd: u64, flags: u64) -> Result<i64, i64> {
    const O_NOCTTY: u32 = 0x100;
    let flags = u32::try_from(flags).map_err(|_| -errno::EINVAL)?;
    let allowed = open_flags::O_ACCMODE | open_flags::O_CLOEXEC | open_flags::O_NONBLOCK | O_NOCTTY;
    if flags & !allowed != 0 || flags & open_flags::O_ACCMODE == open_flags::O_ACCMODE {
        return Err(-errno::EINVAL);
    }
    with_root(|ns| {
        let File::Terminal {
            index,
            master: true,
            ..
        } = ns.file(fd)?
        else {
            return Err(-errno::EIO);
        };
        let index = *index;
        let stat = ns.pty_slave_stat(index)?;
        check_open_access(stat, flags)?;
        let peer = ns.allocate_fd(0)?;
        let file = ns.open_slave(index, flags, stat)?;
        ns.install(peer, file, flags & open_flags::O_CLOEXEC != 0);
        i64::try_from(peer).map_err(|_| -errno::EMFILE)
    })
}

pub(super) fn pty_pair<T>(
    fd: u64,
    operation: impl FnOnce(&mut PtyPair) -> Result<T, i64>,
) -> Result<T, i64> {
    with_root(|ns| {
        let File::Terminal { index, .. } = ns.file(fd)? else {
            return Err(-errno::ENOTTY);
        };
        let index = *index;
        operation(ns.ptys.get_mut(&index).ok_or(-errno::EIO)?)
    })
}

pub(super) fn pty_foreground(fd: u64, session: i32, group: Option<u32>) -> Result<u32, i64> {
    with_root(|ns| {
        let File::Terminal { index, master, .. } = *ns.file(fd)? else {
            return Err(-errno::ENOTTY);
        };
        let pair = ns.ptys.get_mut(&index).ok_or(-errno::EIO)?;
        if (!master || group.is_some()) && pair.session != Some(session) {
            return Err(-errno::ENOTTY);
        }
        if let Some(group) = group {
            pair.fg_pgrp = group;
        }
        Ok(pair.fg_pgrp)
    })
}

pub(super) fn claim_pty(fd: u64, session: i32, group: i32, can_claim: bool) -> Result<i64, i64> {
    with_root(|ns| {
        let File::Terminal {
            index,
            master: false,
            ..
        } = ns.file(fd)?
        else {
            return Err(-errno::ENOTTY);
        };
        let index = *index;
        let pair = ns.ptys.get(&index).ok_or(-errno::EIO)?;
        if pair.session == Some(session) {
            return Ok(0);
        }
        if !can_claim
            || pair.session.is_some()
            || ns.ptys.values().any(|pair| pair.session == Some(session))
        {
            return Err(-errno::EPERM);
        }
        let pair = ns.ptys.get_mut(&index).ok_or(-errno::EIO)?;
        pair.session = Some(session);
        pair.fg_pgrp = group.cast_unsigned();
        Ok(0)
    })
}

pub(super) fn session_has_pty(session: i32) -> bool {
    with_root(|ns| Ok(ns.ptys.values().any(|pair| pair.session == Some(session)))).unwrap_or(false)
}

pub(super) fn release_pty_session(session: i32) {
    let _ = with_root(|ns| {
        for pair in ns
            .ptys
            .values_mut()
            .filter(|pair| pair.session == Some(session))
        {
            pair.session = None;
            pair.fg_pgrp = 0;
        }
        Ok(())
    });
}

pub(super) fn pty_ioctl(fd: u64, request: u32, value: u32) -> Result<u32, i64> {
    with_root(|ns| {
        let file = ns.file(fd)?;
        let File::Terminal {
            index,
            master: true,
            ..
        } = file
        else {
            return Err(-errno::ENOTTY);
        };
        match request {
            TIOCGPTN => Ok(*index),
            TIOCSPTLCK => {
                let index = *index;
                ns.ptys.get_mut(&index).ok_or(-errno::EIO)?.locked = value != 0;
                Ok(0)
            }
            _ => Err(-errno::ENOTTY),
        }
    })
}

pub(super) fn inet_nonblocking(fd: u64) -> Option<bool> {
    with_root(|ns| match ns.file(fd)? {
        File::Inet(_, flags) => Ok(flags & open_flags::O_NONBLOCK != 0),
        _ => Err(-errno::ENOTSOCK),
    })
    .ok()
}

pub(super) fn inet<T>(fd: u64, f: impl FnOnce(&mut Socket) -> Result<T, i64>) -> Result<T, i64> {
    with_root(|ns| {
        let File::Inet(socket, _) = ns.file_mut(fd)? else {
            return Err(-errno::ENOTSOCK);
        };
        f(socket.get_mut())
    })
}

pub(super) fn inet_send(
    fd: u64,
    bytes: &[u8],
    dest: Option<super::net::Ipv4Endpoint>,
) -> Result<usize, i64> {
    with_root(|ns| {
        let File::Inet(socket, _) = ns.file_mut(fd)? else {
            return Err(-errno::ENOTSOCK);
        };
        let result = socket.get_mut().send(bytes, dest);
        ns.finish_write_edges(fd, result == Err(-errno::EAGAIN));
        result
    })
}

pub(super) fn inet_recv(
    fd: u64,
    bytes: &mut [u8],
) -> Result<(usize, Option<super::net::Ipv4Endpoint>, i32), i64> {
    with_root(|ns| {
        let File::Inet(socket, _) = ns.file_mut(fd)? else {
            return Err(-errno::ENOTSOCK);
        };
        let result = socket.get_mut().recv(bytes);
        ns.finish_read_edges(fd, result == Err(-errno::EAGAIN));
        result
    })
}

pub(super) fn socket(domain: u64, kind: u64, protocol: u64) -> i64 {
    if domain == sock::AF_INET {
        return with_root(|ns| {
            let fd = ns.allocate_fd(0)?;
            let base = kind & !(sock::SOCK_CLOEXEC | sock::SOCK_NONBLOCK);
            let file = File::Inet(
                RefCell::new(Socket::new(base, protocol)?),
                socket_status(kind),
            );
            ns.install(fd, file, kind & sock::SOCK_CLOEXEC != 0);
            i64::try_from(fd).map_err(|_| -errno::EMFILE)
        })
        .unwrap_or_else(|error| error);
    }
    if domain == 16 && protocol == 15 {
        let base = kind & !(sock::SOCK_CLOEXEC | sock::SOCK_NONBLOCK);
        if !matches!(base, 2 | 3) {
            return -errno::EPROTONOSUPPORT;
        }
        return with_root(|ns| {
            let fd = ns.allocate_fd(0)?;
            let file = File::UeventMonitor {
                address: None,
                flags: socket_status(kind),
                pass_credentials: false,
                buffer_size: 212_992,
            };
            ns.install(fd, file, kind & sock::SOCK_CLOEXEC != 0);
            i64::try_from(fd).map_err(|_| -errno::EMFILE)
        })
        .unwrap_or_else(|error| error);
    }
    if domain != sock::AF_UNIX {
        return -errno::EAFNOSUPPORT;
    }
    if protocol != 0 {
        return -93; // EPROTONOSUPPORT
    }
    let flags = socket_status(kind);
    let file = match kind & !(sock::SOCK_CLOEXEC | sock::SOCK_NONBLOCK) {
        sock::SOCK_DGRAM => File::Datagram(DatagramSocket {
            seqpacket: false,
            peer_cred: None,
            shutdown: 0,
            peer: None,
            bound: None,
            queue: VecDeque::new(),
            flags,
            pass_credentials: false,
            buffers: Buffers::DEFAULT,
        }),
        sock::SOCK_STREAM => File::Listener {
            bound: None,
            local_name: None,
            listener_cred: None,
            backlog: None,
            pending: VecDeque::new(),
            flags,
            buffers: Buffers::DEFAULT,
        },
        _ => return -93,
    };
    with_root(|ns| {
        let fd = ns.allocate_fd(0)?;
        ns.install(fd, file, kind & sock::SOCK_CLOEXEC != 0);
        i64::try_from(fd).map_err(|_| -errno::EINVAL)
    })
    .unwrap_or_else(|error| error)
}

/// The kind of an open file, for the `HATOS rights refusal:` detail line (contract K25).
fn file_kind(file: Option<&File>) -> &'static str {
    match file {
        None => "none",
        Some(File::Epoll(_)) => "epoll",
        Some(File::UeventMonitor { .. }) => "uevent",
        Some(File::Inotify(..)) => "inotify",
        Some(File::Signal { .. }) => "signalfd",
        Some(File::EventCounter { .. }) => "eventfd",
        Some(File::Timer { .. }) => "timerfd",
        Some(File::Input(..)) => "input",
        Some(File::Console { .. }) => "console",
        Some(File::Framebuffer { .. }) => "framebuffer",
        Some(File::DrmCard(_)) => "drm",
        Some(File::Playback(_)) => "playback",
        #[cfg(feature = "x86-installed")]
        Some(File::Update(_)) => "update",
        Some(File::Memfd(_)) => "memfd",
        Some(File::DmaBuf { .. }) => "dmabuf",
        Some(File::Null { .. }) => "null",
        Some(File::Random { .. }) => "random",
        Some(File::Stream { .. }) => "stream",
        Some(File::Inet(..)) => "inet",
        Some(File::Datagram(socket)) if socket.seqpacket => "seqpacket",
        Some(File::Datagram(_)) => "dgram",
        Some(File::Listener { .. }) => "listener",
        Some(File::Directory { .. }) => "directory",
        Some(File::Regular { .. }) => "regular",
        Some(File::Terminal { .. }) => "terminal",
    }
}

fn socket_status(kind: u64) -> u32 {
    if kind & sock::SOCK_NONBLOCK == 0 {
        0
    } else {
        open_flags::O_NONBLOCK
    }
}

pub(super) fn uevent_address(fd: u64) -> Option<[u32; 2]> {
    with_root(|ns| {
        let File::UeventMonitor { address, .. } = ns.file(fd)? else {
            return Err(-errno::ENOTSOCK);
        };
        Ok(address.unwrap_or([0, 0]))
    })
    .ok()
}

pub(super) fn uevent_bind(fd: u64, [pid, groups]: [u32; 2], process: u32) -> Result<i64, i64> {
    with_root(|ns| {
        let File::UeventMonitor { address, .. } = ns.file_mut(fd)? else {
            return Err(-errno::ENOTSOCK);
        };
        if address.is_some() {
            return Err(-errno::EINVAL);
        }
        *address = Some([if pid == 0 { process } else { pid }, groups]);
        Ok(0)
    })
}

/// `setsockopt` on a socket of HATOS's own kinds: the uevent monitor, and the AF_UNIX stream and
/// datagram sockets. `SO_PASSCRED` (contract K13) is kept on AF_UNIX sockets and read back by
/// [`pass_credentials`]. Any other option is `ENOPROTOOPT`. A descriptor that is not a socket
/// is `ENOTSOCK`.
pub(super) fn socket_option(fd: u64, level: u64, option: u64, value: u32) -> Result<i64, i64> {
    with_root(|ns| {
        match ns.file_mut(fd)? {
            File::UeventMonitor {
                pass_credentials,
                buffer_size,
                ..
            } => match (level, option) {
                (1, 16) => *pass_credentials = value != 0,
                (1, 8 | 33) => *buffer_size = value.saturating_mul(2).max(256),
                _ => return Err(-errno::ENOPROTOOPT),
            },
            File::Stream {
                pass_credentials,
                buffers,
                ..
            } => {
                if !buffers.set(level, option, value) {
                    set_pass_credentials(pass_credentials, level, option, value)?;
                }
            }
            File::Datagram(socket) => {
                if !socket.buffers.set(level, option, value) {
                    set_pass_credentials(&mut socket.pass_credentials, level, option, value)?;
                }
            }
            // HATOS: an unbound stream socket takes the buffer options (contract K25); its other
            // options stay ENOTSOCK, as before.
            File::Listener { buffers, .. } => {
                if !buffers.set(level, option, value) {
                    return Err(-errno::ENOTSOCK);
                }
            }
            _ => return Err(-errno::ENOTSOCK),
        }
        Ok(0)
    })
}

fn set_pass_credentials(flag: &mut bool, level: u64, option: u64, value: u32) -> Result<(), i64> {
    if (level, option) != (sock::SOL_SOCKET, sock::SO_PASSCRED) {
        return Err(-errno::ENOPROTOOPT);
    }
    *flag = value != 0;
    Ok(())
}

/// The stored `SO_SNDBUF` or `SO_RCVBUF` of a socket, for `getsockopt` (contract K25). Any other
/// option is `ENOPROTOOPT`. A descriptor that is not a socket is `ENOTSOCK`.
pub(super) fn socket_buffer_size(fd: u64, level: u64, option: u64) -> Result<u32, i64> {
    with_root(|ns| {
        let buffers = match ns.file(fd)? {
            File::Stream { buffers, .. }
            | File::Listener { buffers, .. }
            | File::Datagram(DatagramSocket { buffers, .. }) => *buffers,
            File::UeventMonitor { buffer_size, .. } => Buffers {
                send: *buffer_size,
                receive: *buffer_size,
            },
            _ => return Err(-errno::ENOTSOCK),
        };
        buffers.get(level, option).ok_or(-errno::ENOPROTOOPT)
    })
}

/// The `SO_PASSCRED` flag of a socket, for `getsockopt`. Only the socket kinds that
/// [`socket_option`] accepts have one.
pub(super) fn pass_credentials(fd: u64) -> Result<bool, i64> {
    with_root(|ns| match ns.file(fd)? {
        File::UeventMonitor {
            pass_credentials, ..
        }
        | File::Stream {
            pass_credentials, ..
        } => Ok(*pass_credentials),
        File::Datagram(socket) => Ok(socket.pass_credentials),
        _ => Err(-errno::ENOTSOCK),
    })
}

pub(super) fn bind(fd: u64, name: &[u8]) -> i64 {
    with_root(|ns| {
        if name.first() == Some(&0) {
            ns.bind_abstract(fd, name)
        } else {
            ns.bind(fd, core::str::from_utf8(name).map_err(|_| -errno::EINVAL)?)
        }
    })
    .map_or_else(|error| error, |()| 0)
}

pub(super) fn connect(fd: u64, name: &[u8], credentials: UCred) -> i64 {
    with_root(|ns| ns.connect(fd, name, credentials)).map_or_else(|error| error, |()| 0)
}

pub(super) fn listen(fd: u64, backlog: i32, credentials: UCred) -> i64 {
    const MAX_PENDING: usize = 16;
    with_root(|ns| {
        if let File::Inet(socket, _) = ns.file_mut(fd)? {
            return socket.get_mut().transport()?.listen();
        }
        let File::Listener {
            local_name: Some(_),
            backlog: limit,
            listener_cred,
            ..
        } = ns.file_mut(fd)?
        else {
            return Err(-errno::EINVAL);
        };
        *listener_cred = Some(credentials);
        *limit = Some(
            usize::try_from(backlog)
                .unwrap_or(MAX_PENDING)
                .clamp(1, MAX_PENDING),
        );
        Ok(())
    })
    .map_or_else(|error| error, |()| 0)
}

pub(super) fn unix_socket_name(fd: u64, output: &mut [u8; 111]) -> Result<usize, i64> {
    with_root(|ns| {
        let path = match ns.file(fd)? {
            File::Listener { local_name, .. }
            | File::Stream {
                local_name,
                peer_cred: Some(_),
                ..
            } => local_name.as_deref(),
            File::Datagram(socket) => socket.bound.as_ref().map(|(_, _, path)| path.as_bytes()),
            _ => return Err(-errno::ENOTSOCK),
        };
        output[..2].copy_from_slice(&1_u16.to_ne_bytes());
        let Some(path) = path else { return Ok(2) };
        let end = 2 + path.len();
        output[2..end].copy_from_slice(path);
        if path.first() == Some(&0) {
            return Ok(end);
        }
        output[end] = 0;
        Ok(end + 1)
    })
}

pub(super) fn socket_error(fd: u64) -> Result<i32, i64> {
    with_root(|ns| match ns.file(fd)? {
        File::Inet(socket, _) => Ok(socket
            .borrow_mut()
            .transport()
            .map_or(0, |s| s.take_error())),
        File::Stream {
            peer_cred: Some(_), ..
        }
        | File::Listener { .. }
        | File::Datagram(_)
        | File::UeventMonitor { .. } => Ok(0),
        _ => Err(-errno::ENOTSOCK),
    })
}

pub(super) fn peer_credentials(fd: u64) -> Result<UCred, i64> {
    with_root(|ns| match ns.file(fd)? {
        File::Stream {
            peer_cred: Some(credentials),
            ..
        } => Ok(*credentials),
        File::Datagram(socket) if socket.seqpacket => socket.peer_cred.ok_or(-errno::ENOTCONN),
        File::Listener { .. } | File::Datagram(_) => Err(-errno::ENOTCONN),
        _ => Err(-errno::ENOTSOCK),
    })
}

pub(super) fn accept(fd: u64, flags: u64) -> i64 {
    if flags & !(sock::SOCK_CLOEXEC | sock::SOCK_NONBLOCK) != 0 {
        return -errno::EINVAL;
    }
    with_root(|ns| {
        let target = ns.allocate_fd(0)?;
        if let File::Inet(socket, _) = ns.file_mut(fd)? {
            let result = socket.get_mut().transport()?.try_accept();
            ns.finish_read_edges(fd, result.as_ref().is_err_and(|&e| e == -errno::EAGAIN));
            let (client, _, _) = result?;
            let file = File::Inet(
                RefCell::new(Socket::Transport(client)),
                socket_status(flags),
            );
            ns.install(target, file, flags & sock::SOCK_CLOEXEC != 0);
            return i64::try_from(target).map_err(|_| -errno::EMFILE);
        }
        let File::Listener {
            backlog: Some(_),
            pending,
            ..
        } = ns.file_mut(fd)?
        else {
            return Err(-errno::EINVAL);
        };
        let accepted = pending.pop_front().ok_or(-errno::EAGAIN);
        ns.finish_read_edges(fd, accepted == Err(-errno::EAGAIN));
        let file = accepted?;
        let Some(File::Stream { flags: status, .. }) = ns.files.get_mut(&file) else {
            return Err(-errno::EIO);
        };
        *status = open_flags::O_RDWR | socket_status(flags);
        ns.descriptors.insert(
            target,
            Descriptor {
                file,
                close_on_exec: flags & sock::SOCK_CLOEXEC != 0,
            },
        );
        i64::try_from(target).map_err(|_| -errno::EMFILE)
    })
    .unwrap_or_else(|error| error)
}

pub(super) fn sendto(fd: u64, path: &str, bytes: &[u8]) -> i64 {
    with_root(|ns| {
        let result = ns.send_datagram(fd, path, bytes);
        ns.finish_write_edges(fd, result == Err(-errno::EAGAIN));
        result
    })
    .map_or_else(
        |error| error,
        |len| i64::try_from(len).unwrap_or(-errno::EINVAL),
    )
}

pub(super) fn sendmsg(fd: u64, bytes: &[u8], descriptors: &[i32]) -> i64 {
    with_root(|ns| {
        let result = if matches!(ns.file(fd)?, File::Datagram(socket) if socket.seqpacket) {
            let files = ns.files_for_rights(descriptors)?;
            ns.send_paired_packet(fd, bytes, files)
        } else {
            ns.send_stream(fd, bytes, descriptors)
        };
        ns.finish_write_edges(fd, result == Err(-errno::EAGAIN));
        result
    })
    .map_or_else(
        |error| error,
        |len| i64::try_from(len).unwrap_or(-errno::EOVERFLOW),
    )
}

pub(super) fn recvmsg(
    fd: u64,
    output: &mut [u8],
    capacity: usize,
    close_on_exec: bool,
) -> Result<(usize, Vec<i32>, i32), i64> {
    with_root(|ns| {
        let result = match ns.file(fd)? {
            File::Datagram(socket) if socket.seqpacket => ns
                .receive_packet(fd, output, capacity, close_on_exec)
                .map(|packet| (packet.count, packet.descriptors, packet.flags)),
            File::Stream { flags, .. } if flags & open_flags::O_ACCMODE == open_flags::O_RDWR => ns
                .receive_stream(fd, output, capacity, close_on_exec)
                .map(|(count, files, truncated)| (count, files, i32::from(truncated) * 8)),
            _ => return Err(-errno::ENOTSOCK),
        };
        ns.finish_read_edges(fd, result == Err(-errno::EAGAIN));
        result
    })
}

pub(super) fn blocking_datagram_pair(fd: u64) -> bool {
    with_root(|ns| {
        Ok(matches!(ns.file(fd)?, File::Datagram(DatagramSocket {
            shutdown: 0,
            peer: Some(_), flags, ..
        }) if flags & open_flags::O_NONBLOCK == 0))
    })
    .unwrap_or(false)
}

/// True for a connected AF_UNIX stream socket that has not set `O_NONBLOCK`. A receive on it
/// with no data waits for the peer (contract K14).
pub(super) fn blocking_stream_pair(fd: u64) -> bool {
    with_root(|ns| {
        Ok(matches!(ns.file(fd)?, File::Stream { flags, .. }
            if flags & open_flags::O_ACCMODE == open_flags::O_RDWR
                && flags & open_flags::O_NONBLOCK == 0))
    })
    .unwrap_or(false)
}

pub(super) fn shutdown(fd: u64, how: i32) -> i64 {
    let mask = match how {
        0 => 1,
        1 => 2,
        2 => 3,
        _ => return -errno::EINVAL,
    };
    with_root(|ns| {
        let mut peer_to_wake = None;
        match ns.file_mut(fd)? {
            File::Stream {
                flags,
                shutdown,
                peer,
                ..
            } if *flags & open_flags::O_ACCMODE == open_flags::O_RDWR => {
                *shutdown |= mask;
                peer_to_wake = *peer;
            }
            File::Inet(socket, _) => socket.get_mut().transport()?.shutdown(mask)?,
            File::Datagram(socket) if socket.peer.is_some() => {
                socket.shutdown |= mask;
                peer_to_wake = socket.peer;
            }
            File::Listener { .. } | File::Datagram(_) => return Err(-errno::ENOTCONN),
            _ => return Err(-errno::ENOTSOCK),
        }
        ns.clear_drained_edges(fd);
        if let Some(peer) = peer_to_wake {
            ns.retain_delivered_edges(peer, 0);
        }
        Ok(0)
    })
    .unwrap_or_else(|error| error)
}

pub(super) fn recvfrom(fd: u64, bytes: &mut [u8]) -> Result<(usize, Option<String>), i64> {
    with_root(|ns| {
        let result = match ns.file(fd) {
            Ok(File::Stream { flags, .. })
                if flags & open_flags::O_ACCMODE == open_flags::O_RDWR =>
            {
                ns.read(fd, bytes).map(|count| (count, None))
            }
            _ => ns
                .receive_packet(fd, bytes, 0, false)
                .map(|packet| (packet.count, packet.sender)),
        };
        ns.finish_read_edges(fd, result == Err(-errno::EAGAIN));
        result
    })
}

pub(super) fn socketpair(
    domain: u64,
    kind: u64,
    protocol: u64,
    credentials: UCred,
) -> Result<[i32; 2], i64> {
    if domain != sock::AF_UNIX {
        return Err(-errno::EAFNOSUPPORT);
    }
    let base_kind = kind & !(sock::SOCK_CLOEXEC | sock::SOCK_NONBLOCK);
    if !matches!(
        base_kind,
        sock::SOCK_STREAM | sock::SOCK_DGRAM | sock::SOCK_SEQPACKET
    ) || protocol != 0
    {
        return Err(-errno::EPROTONOSUPPORT);
    }
    if base_kind != sock::SOCK_STREAM {
        return datagram_pair(
            kind,
            (base_kind == sock::SOCK_SEQPACKET).then_some(credentials),
        );
    }
    let flags = if kind & sock::SOCK_NONBLOCK != 0 {
        open_flags::O_NONBLOCK
    } else {
        0
    };
    stream_pair(
        [open_flags::O_RDWR; 2],
        flags,
        kind & sock::SOCK_CLOEXEC != 0,
        Some(credentials),
    )
}

fn datagram_pair(kind: u64, peer_cred: Option<UCred>) -> Result<[i32; 2], i64> {
    with_root(|ns| {
        let first = ns.allocate_fd(0)?;
        let second = ns.allocate_fd(first + 1)?;
        let descriptors = [
            i32::try_from(first).map_err(|_| -errno::EMFILE)?,
            i32::try_from(second).map_err(|_| -errno::EMFILE)?,
        ];
        let first_id = ns.next_file;
        for (fd, peer) in [(first, first_id + 1), (second, first_id)] {
            ns.install(
                fd,
                File::Datagram(DatagramSocket {
                    seqpacket: peer_cred.is_some(),
                    peer_cred,
                    shutdown: 0,
                    peer: Some(peer),
                    bound: None,
                    queue: VecDeque::new(),
                    flags: socket_status(kind),
                    pass_credentials: false,
                    buffers: Buffers::DEFAULT,
                }),
                kind & sock::SOCK_CLOEXEC != 0,
            );
        }
        Ok(descriptors)
    })
}

pub(super) fn pipe(flags: u64) -> Result<[i32; 2], i64> {
    let flags = u32::try_from(flags).map_err(|_| -errno::EINVAL)?;
    if flags & !(open_flags::O_NONBLOCK | open_flags::O_CLOEXEC) != 0 {
        return Err(-errno::EINVAL);
    }
    stream_pair(
        [open_flags::O_RDONLY, open_flags::O_WRONLY],
        flags & open_flags::O_NONBLOCK,
        flags & open_flags::O_CLOEXEC != 0,
        None,
    )
}

fn stream_pair(
    access: [u32; 2],
    flags: u32,
    close_on_exec: bool,
    peer_cred: Option<UCred>,
) -> Result<[i32; 2], i64> {
    with_root(|ns| {
        let first = ns.allocate_fd(0)?;
        let second = ns.allocate_fd(first + 1)?;
        let descriptors = [
            i32::try_from(first).map_err(|_| -errno::EMFILE)?,
            i32::try_from(second).map_err(|_| -errno::EMFILE)?,
        ];
        let first_id = ns.next_file;
        for ((fd, peer), access) in [(first, first_id + 1), (second, first_id)]
            .into_iter()
            .zip(access)
        {
            ns.install(
                fd,
                File::Stream {
                    shutdown: 0,
                    peer: Some(peer),
                    peer_cred,
                    local_name: None,
                    rights: VecDeque::new(),
                    incoming: VecDeque::new(),
                    flags: flags | access,
                    pass_credentials: false,
                    buffers: Buffers::DEFAULT,
                },
                close_on_exec,
            );
        }
        Ok(descriptors)
    })
}

pub(super) fn dup2(source: u64, target: u64) -> i64 {
    with_root(|ns| {
        if target >= super::user::descriptor_limit() {
            return Err(-errno::EBADF);
        }
        if source == target {
            ns.file(source)?;
        } else {
            ns.duplicate(source, target, false)?;
        }
        i64::try_from(target).map_err(|_| -errno::EBADF)
    })
    .unwrap_or_else(|error| error)
}

pub(super) fn fcntl(fd: u64, command: u64, flags: u64) -> i64 {
    with_root(|ns| {
        let descriptor = ns.descriptors.get_mut(&fd).ok_or(-errno::EBADF)?;
        match command {
            fd_cmd::F_GETFD => return Ok(i64::from(descriptor.close_on_exec)),
            fd_cmd::F_SETFD => {
                descriptor.close_on_exec = flags & u64::from(fd_cmd::FD_CLOEXEC) != 0;
                return Ok(0);
            }
            fd_cmd::F_DUPFD | fd_cmd::F_DUPFD_CLOEXEC => {
                if flags >= super::user::descriptor_limit() {
                    return Err(-errno::EINVAL);
                }
                let target = ns.allocate_fd(flags)?;
                ns.duplicate(fd, target, command == fd_cmd::F_DUPFD_CLOEXEC)?;
                return i64::try_from(target).map_err(|_| -errno::EMFILE);
            }
            _ => {}
        }
        let (status, extra) = match ns.file_mut(fd)? {
            File::Datagram(socket) => (&mut socket.flags, open_flags::O_RDWR),
            File::Listener { flags, .. } | File::EventCounter { flags, .. } => {
                (flags, open_flags::O_RDWR)
            }
            File::Timer { flags, .. } | File::Inotify(_, flags) | File::Signal { flags, .. } => {
                (flags, open_flags::O_RDONLY)
            }
            File::Inet(_, flags) | File::UeventMonitor { flags, .. } => (flags, open_flags::O_RDWR),
            File::Stream { flags, .. } | File::Regular { flags, .. } | File::Input(_, flags) => {
                (flags, 0)
            }
            File::Memfd(file) => match command {
                1033 => return file.add_seals(flags).map(|()| 0),
                1034 => return Ok(i64::from(file.seals())),
                _ => (&mut file.flags, 0),
            },
            File::Terminal { access, status, .. } | File::Console { access, status, .. } => {
                (status, *access)
            }
            File::DmaBuf { access, .. } | File::Null { access } | File::Random { access, .. }
                if command == fd_cmd::F_GETFL =>
            {
                return Ok(i64::from(*access));
            }
            #[cfg(feature = "x86-installed")]
            File::Update(file) if command == fd_cmd::F_GETFL => {
                return Ok(i64::from(file.flags));
            }
            File::Playback(_) if command == fd_cmd::F_GETFL => {
                return Ok(i64::from(open_flags::O_WRONLY));
            }
            File::Directory { .. } if command == fd_cmd::F_GETFL => return Ok(0),
            _ => return Err(-errno::EINVAL),
        };
        match command {
            fd_cmd::F_GETFL => Ok(i64::from(*status | extra)),
            fd_cmd::F_SETFL => {
                let mutable = open_flags::O_NONBLOCK | open_flags::O_APPEND;
                let requested = u32::try_from(flags & u64::from(mutable)).unwrap_or(0);
                *status = (*status & !mutable) | requested;
                Ok(0)
            }
            _ => Err(-errno::EINVAL),
        }
    })
    .unwrap_or_else(|error| error)
}

pub(super) fn set_nonblocking(fd: u64, enabled: bool) -> i64 {
    fcntl(
        fd,
        4,
        if enabled {
            u64::from(open_flags::O_NONBLOCK)
        } else {
            0
        },
    )
}

pub(super) fn send_connected(fd: u64, bytes: &[u8]) -> i64 {
    with_root(|ns| {
        let result = match ns.file(fd) {
            Ok(File::Stream { flags, .. })
                if flags & open_flags::O_ACCMODE == open_flags::O_RDWR =>
            {
                ns.write(fd, bytes)
            }
            Ok(File::Listener { .. }) => Err(-errno::ENOTCONN),
            Ok(File::Datagram(_)) => ns.send_paired_packet(fd, bytes, Vec::new()),
            Ok(_) => Err(-errno::ENOTSOCK),
            Err(error) => Err(error),
        };
        ns.finish_write_edges(fd, result == Err(-errno::EAGAIN));
        result
    })
    .map_or_else(
        |error| error,
        |count| i64::try_from(count).unwrap_or(-errno::EINVAL),
    )
}
