//! A single-task RAM namespace for the x86 UEFI bring-up.
#![expect(
    unsafe_code,
    reason = "The sole CPU owns its boot namespace and file descriptors"
)]

use alloc::{
    collections::{BTreeMap, VecDeque},
    string::String,
    vec::Vec,
};
use core::cell::UnsafeCell;
use kernel_core::{
    abi::{Stat, errno, file_mode, mount_flags, open_flags, sock},
    cred::Credentials,
    mount::{FsId, FsQuery, Loc, MountFlags, MountSpec, MountTree, NodeKind, VnodeKey, walk},
    pty::{PTY_COUNT_MAX, PtyPair},
    vfs::{DirEntry, MemFs, parse_tmpfs_size},
};

const RAM_ROOT: FsId = FsId(1);
const FIRST_MOUNT: u32 = 2;
const O_DIRECTORY: u32 = 0x10000;
const O_NOFOLLOW: u32 = 0x20000;
const TMPFS_MAX_BYTES: u64 = 64 * 1024 * 1024;

const DATAGRAM_MAX_BYTES: usize = 64 * 1024;
const DATAGRAM_MAX_QUEUE: usize = 16;

struct Datagram {
    bytes: Vec<u8>,
    sender: Option<String>,
}

struct DatagramSocket {
    bound: Option<(FsId, u64, String)>,
    queue: VecDeque<Datagram>,
    flags: u32,
}

impl DatagramSocket {
    fn receive(&mut self, output: &mut [u8]) -> Result<(usize, Option<String>), i64> {
        let packet = self.queue.pop_front().ok_or(-errno::EAGAIN)?;
        let count = output.len().min(packet.bytes.len());
        output[..count].copy_from_slice(&packet.bytes[..count]);
        Ok((count, packet.sender))
    }
}

const STREAM_CAPACITY: usize = 64 * 1024;
const PIPE_BUF: usize = 4096;

enum File {
    Stream {
        peer: Option<u64>,
        incoming: VecDeque<u8>,
        flags: u32,
        close_on_exec: bool,
    },
    Datagram(DatagramSocket),
    Directory {
        location: Loc,
        entries: Vec<DirEntry>,
        cursor: usize,
    },
    Regular {
        filesystem: FsId,
        inode: u64,
        offset: usize,
        flags: u32,
    },
    Terminal {
        index: u32,
        master: bool,
        access: u32,
        stat: Stat,
    },
}

pub(super) const TIOCGPTN: u32 = 0x8004_5430;
pub(super) const TIOCSPTLCK: u32 = 0x4004_5431;

struct Namespace {
    tree: MountTree,
    volumes: BTreeMap<FsId, MemFs>,
    files: BTreeMap<u64, File>,
    next_fs: u32,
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

pub(super) fn init(root: MemFs) {
    // SAFETY: Boot has exclusive access and no driver starts another CPU.
    unsafe {
        ROOT.0.get().write(Some(Namespace {
            tree: MountTree::new(spec(RAM_ROOT, "rootfs", MountFlags::default())),
            volumes: BTreeMap::from([(RAM_ROOT, root)]),
            files: BTreeMap::new(),
            next_fs: FIRST_MOUNT,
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

impl Namespace {
    fn lookup(&mut self, path: &str) -> Result<Loc, i64> {
        self.lookup_path(path, true)
    }

    fn lookup_at(&mut self, fd: Option<u64>, path: &str, follow: bool) -> Result<Loc, i64> {
        if path.is_empty() {
            return Err(-errno::ENOENT);
        }
        let root = self.tree.root();
        let start = match fd {
            Some(fd) if !path.starts_with('/') => match self.files.get(&fd).ok_or(-errno::EBADF)? {
                File::Directory { location, .. } => location,
                _ => return Err(-errno::ENOTDIR),
            },
            _ => &root,
        };
        walk(&self.tree, &root, start, path, follow, &mut self.volumes)
    }

    fn lookup_path(&mut self, path: &str, follow: bool) -> Result<Loc, i64> {
        self.lookup_at(None, path, follow)
    }

    fn stat_at(&mut self, fd: Option<u64>, path: &str, follow: bool) -> Result<Stat, i64> {
        let location = self.lookup_at(fd, path, follow)?;
        self.stat_location(&location)
    }

    fn stat_location(&self, location: &Loc) -> Result<Stat, i64> {
        let filesystem = self.tree.spec(location.mount).ok_or(-errno::ENOENT)?.fs;
        let VnodeKey::Ino(inode) = location.vnode else {
            return Err(-errno::EINVAL);
        };
        self.stat_inode(filesystem, inode)
    }

    fn chmod(&mut self, path: &str, mode: u32) -> Result<(), i64> {
        let location = self.lookup(path)?;
        let mounted = self.tree.spec(location.mount).ok_or(-errno::ENOENT)?;
        if mounted.flags.bits() & mount_flags::MS_RDONLY != 0 {
            return Err(-errno::EROFS);
        }
        let VnodeKey::Ino(inode) = location.vnode else {
            return Err(-errno::EINVAL);
        };
        self.volumes
            .get_mut(&mounted.fs)
            .ok_or(-errno::ENOENT)?
            .chmod(inode, mode, &Credentials::root())
    }

    fn stat_inode(&self, filesystem: FsId, inode: u64) -> Result<Stat, i64> {
        self.volumes
            .get(&filesystem)
            .ok_or(-errno::ENOENT)?
            .stat(inode)
    }

    fn stat_fd(&self, fd: u64) -> Result<Stat, i64> {
        if fd < 3 {
            // The boot descriptors refer to the serial console.
            return Ok(Stat {
                st_mode: file_mode::S_IFCHR | 0o600,
                st_nlink: 1,
                st_rdev: (5 << 8) | 1,
                ..Stat::default()
            });
        }
        match self.files.get(&fd).ok_or(-errno::EBADF)? {
            File::Regular {
                filesystem, inode, ..
            } => self.stat_inode(*filesystem, *inode),
            File::Terminal { stat, .. } => Ok(*stat),
            File::Directory { location, .. } => self.stat_location(location),
            File::Stream { flags, .. } => Ok(Stat {
                st_mode: if flags & open_flags::O_ACCMODE == open_flags::O_RDWR {
                    file_mode::S_IFSOCK | 0o777
                } else {
                    file_mode::S_IFIFO | 0o600
                },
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
            ("devpts", _) if self.devpts.is_none() => (0x1cd1, 0, None),
            ("devpts", _) => return Err(-errno::EBUSY),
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
            "devtmpfs" => {
                volume.create_char_dev("/ptmx", 0o666, 5, 2)?;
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
        let pts_mode = if kind == "devpts" {
            let mut mode = 0o600;
            for option in data.split(',').filter(|option| !option.is_empty()) {
                if let Some(value) = option.strip_prefix("mode=") {
                    mode = u32::from_str_radix(value, 8).map_err(|_| -errno::EINVAL)? & 0o777;
                } else if option != "ptmxmode=0666" {
                    return Err(-errno::EINVAL);
                }
            }
            Some(mode)
        } else {
            None
        };
        self.tree
            .attach(location, spec(id, kind, MountFlags::from_bits(flags)))?;
        self.volumes.insert(id, volume);
        if let Some(mode) = pts_mode {
            self.devpts = Some((id, mode));
        }
        self.next_fs = next_fs;
        Ok(())
    }

    fn writable_entry(&mut self, fd: Option<u64>, path: &str) -> Result<(FsId, String), i64> {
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
        let volume = self.volumes.get(&mounted.fs).ok_or(-errno::ENOENT)?;
        let VnodeKey::Ino(inode) = location.vnode else {
            return Err(-errno::EINVAL);
        };
        let parent = volume.node_path(inode)?;
        Ok((
            mounted.fs,
            alloc::format!("{}/{name}", parent.trim_end_matches('/')),
        ))
    }

    fn unlink(&mut self, fd: Option<u64>, path: &str) -> Result<(), i64> {
        if path.is_empty() {
            return Err(-errno::ENOENT);
        }
        let location = self.lookup_at(fd, path, false)?;
        if self.tree.root_loc(location.mount).as_ref() == Some(&location) {
            return Err(-errno::EBUSY);
        }
        if path.ends_with('/') {
            return Err(
                if self.stat_location(&location)?.st_mode & file_mode::S_IFMT == file_mode::S_IFDIR
                {
                    -errno::EISDIR
                } else {
                    -errno::ENOTDIR
                },
            );
        }
        let (filesystem, entry) = self.writable_entry(fd, path)?;
        self.volumes
            .get_mut(&filesystem)
            .ok_or(-errno::ENOENT)?
            .unlink(&entry, false)
    }

    fn mkdir(&mut self, path: &str, mode: u32) -> Result<(), i64> {
        let (filesystem, path) = self.writable_entry(None, path)?;
        self.volumes
            .get_mut(&filesystem)
            .ok_or(-errno::ENOENT)?
            .mkdir(&path, mode & 0o777)?;
        Ok(())
    }

    fn allocate_fd(&self) -> Result<u64, i64> {
        (3..128)
            .find(|fd| !self.files.contains_key(fd))
            .ok_or(-errno::EMFILE)
    }

    fn datagram(&mut self, fd: u64) -> Result<&mut DatagramSocket, i64> {
        match self.files.get_mut(&fd).ok_or(-errno::EBADF)? {
            File::Datagram(socket) => Ok(socket),
            _ => Err(-errno::ENOTSOCK),
        }
    }

    fn bind_datagram(&mut self, fd: u64, path: &str) -> Result<(), i64> {
        if self.datagram(fd)?.bound.is_some() {
            return Err(-errno::EINVAL);
        }
        let (filesystem, entry) = self.writable_entry(None, path)?;
        let inode = self
            .volumes
            .get_mut(&filesystem)
            .ok_or(-errno::ENOENT)?
            .create_socket(&entry, 0o755)
            .map_err(|error| {
                if error == -errno::EEXIST {
                    -errno::EADDRINUSE
                } else {
                    error
                }
            })?;
        self.volumes
            .get_mut(&filesystem)
            .ok_or(-errno::ENOENT)?
            .retain(inode);
        self.datagram(fd)?.bound = Some((filesystem, inode, path.into()));
        Ok(())
    }

    fn send_datagram(&mut self, fd: u64, path: &str, bytes: &[u8]) -> Result<usize, i64> {
        if bytes.len() > DATAGRAM_MAX_BYTES {
            return Err(-90); // EMSGSIZE
        }
        let sender = self
            .datagram(fd)?
            .bound
            .as_ref()
            .map(|(_, _, name)| name.clone());
        let location = self.lookup(path)?;
        let fs = self.tree.spec(location.mount).ok_or(-errno::ENOENT)?.fs;
        let VnodeKey::Ino(inode) = location.vnode else {
            return Err(-errno::ECONNREFUSED);
        };
        let queue = self
            .files
            .values_mut()
            .find_map(|file| {
                let File::Datagram(socket) = file else {
                    return None;
                };
                let (bound_fs, bound_inode, _) = socket.bound.as_ref()?;
                (*bound_fs == fs && *bound_inode == inode).then_some(&mut socket.queue)
            })
            .ok_or(-errno::ECONNREFUSED)?;
        if queue.len() == DATAGRAM_MAX_QUEUE {
            return Err(-errno::EAGAIN);
        }
        let mut message = Vec::new();
        message
            .try_reserve_exact(bytes.len())
            .map_err(|_| -errno::ENOBUFS)?;
        message.extend_from_slice(bytes);
        queue.push_back(Datagram {
            bytes: message,
            sender,
        });
        Ok(bytes.len())
    }

    fn open(&mut self, dir: Option<u64>, path: &str, flags: u32, mode: u32) -> Result<u64, i64> {
        let access = flags & open_flags::O_ACCMODE;
        let create = flags & open_flags::O_CREAT != 0;
        let exclusive = create && flags & open_flags::O_EXCL != 0;
        let fd = self.allocate_fd()?;
        let (filesystem, inode, read_only, fstype, location) =
            match self.lookup_at(dir, path, !exclusive && flags & O_NOFOLLOW == 0) {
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
                        spec.flags.bits() & mount_flags::MS_RDONLY != 0,
                        spec.fstype.as_str(),
                        Some(location),
                    )
                }
                Err(error)
                    if error == -errno::ENOENT
                        && create
                        && !path.is_empty()
                        && !path.ends_with('/')
                        && flags & O_DIRECTORY == 0 =>
                {
                    let (filesystem, entry) = self.writable_entry(dir, path)?;
                    let inode = self
                        .volumes
                        .get_mut(&filesystem)
                        .ok_or(-errno::ENOENT)?
                        .create_file(&entry, mode, false)?;
                    (filesystem, inode, false, "", None)
                }
                Err(error) => return Err(error),
            };
        let volume = self.volumes.get_mut(&filesystem).ok_or(-errno::ENOENT)?;
        let kind = volume.node_kind(inode)?;
        if flags & O_DIRECTORY != 0 && kind != NodeKind::Directory {
            return Err(-errno::ENOTDIR);
        }
        let file = match kind {
            NodeKind::Regular => {
                let truncate = flags & open_flags::O_TRUNC != 0;
                if read_only && (access != open_flags::O_RDONLY || truncate) {
                    return Err(-errno::EROFS);
                }
                if truncate {
                    volume.truncate(inode, 0)?;
                }
                File::Regular {
                    filesystem,
                    inode,
                    offset: 0,
                    flags,
                }
            }
            NodeKind::Device if fstype == "devtmpfs" && volume.node_path(inode)? == "/ptmx" => {
                let stat = volume.stat(inode)?;
                self.open_master(access, stat)?
            }
            NodeKind::Device if fstype == "devpts" => {
                let path = volume.node_path(inode)?;
                let index = path[1..].parse::<u32>().map_err(|_| -errno::ENODEV)?;
                let stat = volume.stat(inode)?;
                let pair = self.ptys.get_mut(&index).ok_or(-errno::ENOENT)?;
                if pair.locked || !pair.master_open {
                    return Err(-errno::EIO);
                }
                pair.slave_opens += 1;
                pair.slave_ever_opened = true;
                File::Terminal {
                    index,
                    master: false,
                    access,
                    stat,
                }
            }
            NodeKind::Directory if access == open_flags::O_RDONLY => File::Directory {
                location: location.ok_or(-errno::ENOENT)?,
                entries: volume.readdir(inode)?,
                cursor: 0,
            },
            NodeKind::Directory => return Err(-errno::EISDIR),
            NodeKind::Symlink => return Err(-errno::ELOOP),
            _ => return Err(-errno::ENODEV),
        };
        if matches!(file, File::Regular { .. }) {
            self.volumes
                .get_mut(&filesystem)
                .ok_or(-errno::ENOENT)?
                .retain(inode);
        }
        self.files.insert(fd, file);
        Ok(fd)
    }

    fn open_master(&mut self, access: u32, stat: Stat) -> Result<File, i64> {
        let (pts, mode) = self.devpts.ok_or(-errno::ENODEV)?;
        if self.ptys.len() >= PTY_COUNT_MAX {
            return Err(-errno::ENOSPC);
        }
        let index = self.next_pty;
        let next = index.checked_add(1).ok_or(-errno::ENOSPC)?;
        let volume = self.volumes.get_mut(&pts).ok_or(-errno::ENODEV)?;
        volume.create_char_dev(
            &alloc::format!("/{index}"),
            mode,
            136 + index / 256,
            index % 256,
        )?;
        self.ptys.insert(index, PtyPair::new(index));
        self.next_pty = next;
        Ok(File::Terminal {
            index,
            master: true,
            access,
            stat,
        })
    }

    fn read(&mut self, fd: u64, output: &mut [u8]) -> Result<usize, i64> {
        match self.files.get_mut(&fd).ok_or(-errno::EBADF)? {
            File::Regular {
                filesystem,
                inode,
                offset,
                flags,
            } => {
                if *flags & open_flags::O_ACCMODE == open_flags::O_WRONLY {
                    return Err(-errno::EBADF);
                }
                let root = self.volumes.get(filesystem).ok_or(-errno::ENOENT)?;
                let count = root.read_at(*inode, *offset, output)?;
                *offset += count;
                Ok(count)
            }
            File::Stream { flags, .. }
                if *flags & open_flags::O_ACCMODE == open_flags::O_WRONLY =>
            {
                Err(-errno::EBADF)
            }
            File::Stream { peer, incoming, .. } => {
                if !output.is_empty() && incoming.is_empty() && peer.is_some() {
                    return Err(-errno::EAGAIN);
                }
                let count = output.len().min(incoming.len());
                for (slot, byte) in output.iter_mut().zip(incoming.drain(..count)) {
                    *slot = byte;
                }
                Ok(count)
            }
            File::Directory { .. } => Err(-errno::EISDIR),
            File::Datagram(socket) => socket.receive(output).map(|(len, _)| len),
            File::Terminal { access, .. } if *access == open_flags::O_WRONLY => Err(-errno::EBADF),
            File::Terminal { .. } if output.is_empty() => Ok(0),
            File::Terminal { index, master, .. } => {
                let pair = self.ptys.get_mut(index).ok_or(-errno::EIO)?;
                if *master {
                    pair.master_read(output)
                } else {
                    pair.slave_read(output)
                }
            }
        }
    }

    fn getdents64(&mut self, fd: u64, output: &mut [u8]) -> Result<usize, i64> {
        let File::Directory {
            entries, cursor, ..
        } = self.files.get_mut(&fd).ok_or(-errno::EBADF)?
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

    fn write(&mut self, fd: u64, input: &[u8]) -> Result<usize, i64> {
        if let Some(File::Regular {
            filesystem,
            inode,
            offset,
            flags,
        }) = self.files.get_mut(&fd)
        {
            if *flags & open_flags::O_ACCMODE == open_flags::O_RDONLY {
                return Err(-errno::EBADF);
            }
            if input.is_empty() {
                return Ok(0);
            }
            let volume = self.volumes.get_mut(filesystem).ok_or(-errno::ENOENT)?;
            let start = if *flags & open_flags::O_APPEND != 0 {
                usize::try_from(volume.stat(*inode)?.st_size).map_err(|_| -errno::EOVERFLOW)?
            } else {
                *offset
            };
            let count = volume.write_at(*inode, start, input)?;
            *offset = start + count;
            return Ok(count);
        }
        if let Some(File::Stream { peer, flags, .. }) = self.files.get(&fd) {
            let access = flags & open_flags::O_ACCMODE;
            if access == open_flags::O_RDONLY {
                return Err(-errno::EBADF);
            }
            if input.is_empty() {
                return Ok(0);
            }
            let Some(File::Stream { incoming, .. }) =
                peer.and_then(|peer| self.files.get_mut(&peer))
            else {
                return Err(-errno::EPIPE);
            };
            let count = input.len().min(STREAM_CAPACITY - incoming.len());
            if count == 0
                || (access == open_flags::O_WRONLY
                    && input.len() <= PIPE_BUF
                    && count < input.len())
            {
                return Err(-errno::EAGAIN);
            }
            incoming.extend(&input[..count]);
            return Ok(count);
        }
        let Some(File::Terminal {
            index,
            master,
            access,
            ..
        }) = self.files.get(&fd)
        else {
            return Err(-errno::EBADF);
        };
        if *access == open_flags::O_RDONLY {
            return Err(-errno::EBADF);
        }
        if input.is_empty() {
            return Ok(0);
        }
        let pair = self.ptys.get_mut(index).ok_or(-errno::EIO)?;
        if *master {
            pair.master_write(input)
        } else {
            pair.slave_write(input)
        }
    }

    fn close(&mut self, fd: u64) -> Result<(), i64> {
        let file = self.files.remove(&fd).ok_or(-errno::EBADF)?;
        match &file {
            File::Regular {
                filesystem, inode, ..
            }
            | File::Datagram(DatagramSocket {
                bound: Some((filesystem, inode, _)),
                ..
            }) => {
                self.volumes
                    .get_mut(filesystem)
                    .ok_or(-errno::ENOENT)?
                    .release(*inode);
            }
            _ => {}
        }
        if let File::Stream {
            peer: Some(peer), ..
        } = &file
            && let Some(File::Stream { peer, .. }) = self.files.get_mut(peer)
        {
            *peer = None;
        }
        if let File::Terminal { index, master, .. } = file {
            let pair = self.ptys.get_mut(&index).ok_or(-errno::EIO)?;
            if master {
                pair.master_open = false;
                let (id, _) = self.devpts.ok_or(-errno::EIO)?;
                self.volumes
                    .get_mut(&id)
                    .ok_or(-errno::EIO)?
                    .unlink(&alloc::format!("/{index}"), false)?;
            } else {
                pair.slave_opens -= 1;
            }
            if !pair.master_open && pair.slave_opens == 0 {
                self.ptys.remove(&index);
            }
        }
        Ok(())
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

pub(super) fn stat(path: &str, follow: bool) -> Result<Stat, i64> {
    stat_at(None, path, follow)
}

pub(super) fn stat_at(dir: Option<u64>, path: &str, follow: bool) -> Result<Stat, i64> {
    with_root(|ns| ns.stat_at(dir, path, follow))
}

pub(super) fn fstat(fd: u64) -> Result<Stat, i64> {
    with_root(|ns| ns.stat_fd(fd))
}

pub(super) fn chmod(path: &str, mode: u32) -> i64 {
    with_root(|ns| ns.chmod(path, mode)).map_or_else(|error| error, |()| 0)
}

pub(super) fn unlink(fd: Option<u64>, path: &str) -> i64 {
    with_root(|ns| ns.unlink(fd, path)).map_or_else(|error| error, |()| 0)
}

pub(super) fn rename(old: &str, new: &str) -> i64 {
    with_root(|ns| {
        for path in [old, new] {
            if path.is_empty() {
                return Err(-errno::ENOENT);
            }
            match ns.lookup_path(path, false) {
                Ok(location) if ns.tree.root_loc(location.mount).as_ref() == Some(&location) => {
                    return Err(-errno::EBUSY);
                }
                Err(error) if error != -errno::ENOENT => return Err(error),
                _ => {}
            }
        }
        let (old_fs, old) = ns.writable_entry(None, old)?;
        let (new_fs, new) = ns.writable_entry(None, new)?;
        if old_fs != new_fs {
            return Err(-errno::EXDEV);
        }
        ns.volumes
            .get_mut(&old_fs)
            .ok_or(-errno::ENOENT)?
            .rename(&old, &new)
    })
    .map_or_else(|error| error, |()| 0)
}

pub(super) fn mkdir(path: &str, mode: u32) -> i64 {
    with_root(|ns| ns.mkdir(path, mode)).map_or_else(|error| error, |()| 0)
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

pub(super) fn read(fd: u64, output: &mut [u8]) -> i64 {
    with_root(|ns| ns.read(fd, output)).map_or_else(
        |error| error,
        |len| i64::try_from(len).unwrap_or(-errno::EINVAL),
    )
}

pub(super) fn getdents64(fd: u64, output: &mut [u8]) -> i64 {
    with_root(|ns| ns.getdents64(fd, output)).map_or_else(
        |error| error,
        |len| i64::try_from(len).unwrap_or(-errno::EOVERFLOW),
    )
}

pub(super) fn write(fd: u64, input: &[u8]) -> i64 {
    with_root(|ns| ns.write(fd, input)).map_or_else(
        |error| error,
        |len| i64::try_from(len).unwrap_or(-errno::EINVAL),
    )
}

pub(super) fn close(fd: u64) -> i64 {
    with_root(|ns| ns.close(fd)).map_or_else(|error| error, |()| 0)
}

pub(super) fn pty_ioctl(fd: u64, request: u32, value: u32) -> Result<u32, i64> {
    with_root(|ns| {
        let file = ns.files.get(&fd).ok_or(-errno::EBADF)?;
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
                ns.ptys.get_mut(index).ok_or(-errno::EIO)?.locked = value != 0;
                Ok(0)
            }
            _ => Err(-errno::ENOTTY),
        }
    })
}

pub(super) fn socket(domain: u64, kind: u64, protocol: u64) -> i64 {
    if domain != sock::AF_UNIX {
        return -errno::EAFNOSUPPORT;
    }
    if kind & !(sock::SOCK_CLOEXEC | sock::SOCK_NONBLOCK) != sock::SOCK_DGRAM || protocol != 0 {
        return -93; // EPROTONOSUPPORT
    }
    with_root(|ns| {
        let fd = ns.allocate_fd()?;
        let flags = if kind & sock::SOCK_NONBLOCK != 0 {
            open_flags::O_NONBLOCK
        } else {
            0
        };
        ns.files.insert(
            fd,
            File::Datagram(DatagramSocket {
                bound: None,
                queue: VecDeque::new(),
                flags,
            }),
        );
        i64::try_from(fd).map_err(|_| -errno::EINVAL)
    })
    .unwrap_or_else(|error| error)
}

pub(super) fn bind(fd: u64, path: &str) -> i64 {
    with_root(|ns| ns.bind_datagram(fd, path)).map_or_else(|error| error, |()| 0)
}

pub(super) fn sendto(fd: u64, path: &str, bytes: &[u8]) -> i64 {
    with_root(|ns| ns.send_datagram(fd, path, bytes)).map_or_else(
        |error| error,
        |len| i64::try_from(len).unwrap_or(-errno::EINVAL),
    )
}

pub(super) fn recvfrom(fd: u64, bytes: &mut [u8]) -> Result<(usize, Option<String>), i64> {
    with_root(|ns| match ns.files.get(&fd) {
        Some(File::Stream { flags, .. }) if flags & open_flags::O_ACCMODE == open_flags::O_RDWR => {
            ns.read(fd, bytes).map(|count| (count, None))
        }
        _ => ns.datagram(fd)?.receive(bytes),
    })
}

pub(super) fn socketpair(domain: u64, kind: u64, protocol: u64) -> Result<[i32; 2], i64> {
    if domain != sock::AF_UNIX {
        return Err(-errno::EAFNOSUPPORT);
    }
    if kind & !(sock::SOCK_CLOEXEC | sock::SOCK_NONBLOCK) != sock::SOCK_STREAM || protocol != 0 {
        return Err(-93); // EPROTONOSUPPORT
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
    )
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
    )
}

fn stream_pair(access: [u32; 2], flags: u32, close_on_exec: bool) -> Result<[i32; 2], i64> {
    with_root(|ns| {
        let first = ns.allocate_fd()?;
        let second = ((first + 1)..128)
            .find(|fd| !ns.files.contains_key(fd))
            .ok_or(-errno::EMFILE)?;
        let descriptors = [
            i32::try_from(first).map_err(|_| -errno::EMFILE)?,
            i32::try_from(second).map_err(|_| -errno::EMFILE)?,
        ];
        for ((fd, peer), access) in [(first, second), (second, first)].into_iter().zip(access) {
            ns.files.insert(
                fd,
                File::Stream {
                    peer: Some(peer),
                    incoming: VecDeque::new(),
                    flags: flags | access,
                    close_on_exec,
                },
            );
        }
        Ok(descriptors)
    })
}

pub(super) fn fcntl(fd: u64, command: u64, flags: u64) -> i64 {
    with_root(|ns| {
        let socket = ns.files.get_mut(&fd).ok_or(-errno::EBADF)?;
        let (status, access) = match socket {
            File::Datagram(socket) => (&mut socket.flags, open_flags::O_RDWR),
            File::Stream { close_on_exec, .. } if command == 1 => {
                return Ok(i64::from(*close_on_exec));
            }
            File::Stream { close_on_exec, .. } if command == 2 => {
                *close_on_exec = flags & 1 != 0;
                return Ok(0);
            }
            File::Stream { flags, .. } => {
                let access = *flags & open_flags::O_ACCMODE;
                (flags, access)
            }
            _ => return Err(-errno::ENOTSOCK),
        };
        match command {
            3 => Ok(i64::from(*status | access)),
            4 => {
                *status = access
                    | if flags & u64::from(open_flags::O_NONBLOCK) != 0 {
                        open_flags::O_NONBLOCK
                    } else {
                        0
                    };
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
    with_root(|ns| match ns.files.get(&fd) {
        Some(File::Stream { flags, .. }) if flags & open_flags::O_ACCMODE == open_flags::O_RDWR => {
            ns.write(fd, bytes)
        }
        Some(File::Datagram(_)) => Err(-89), // EDESTADDRREQ
        Some(_) => Err(-errno::ENOTSOCK),
        None => Err(-errno::EBADF),
    })
    .map_or_else(
        |error| error,
        |count| i64::try_from(count).unwrap_or(-errno::EINVAL),
    )
}
