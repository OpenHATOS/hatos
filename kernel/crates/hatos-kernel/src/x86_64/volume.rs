//! Filesystem backends for the native x86 mount namespace.

use alloc::{boxed::Box, collections::BTreeMap, string::String, vec::Vec};
use core::cell::RefCell;
use kernel_core::{
    abi::{Stat, StatFs, Timespec, errno, file_mode},
    cred::{Credentials, ID_UNCHANGED},
    ext4::{Error, Ext4Fs, MountOptions, ROOT_INO, WriteTime},
    mount::{FsId, FsQuery, NodeKind, VnodeKey},
    vfs::{DirEntry, MemFs},
};

use super::{clock, disk::Device, user};

pub(super) enum Volume {
    Memory(MemFs),
    Ext4(Box<RefCell<Ext4Fs<Device>>>),
}

fn inode(number: u64) -> Result<u32, i64> {
    u32::try_from(number).map_err(|_| -errno::ENOENT)
}

fn write_time() -> WriteTime {
    let [seconds, nanos] = clock::gettime(1).unwrap_or_default();
    let realtime = clock::gettime(0).unwrap_or_default();
    WriteTime {
        monotonic_ns: seconds
            .cast_unsigned()
            .saturating_mul(1_000_000_000)
            .saturating_add(nanos.cast_unsigned()),
        unix_seconds: realtime[0].max(0).cast_unsigned(),
    }
}

fn literal_lookup(fs: &mut Ext4Fs<Device>, path: &str) -> Result<u32, Error> {
    path.split('/')
        .filter(|part| !part.is_empty())
        .try_fold(ROOT_INO, |dir, part| fs.lookup(dir, part))
}

fn parent_entry<'a>(fs: &mut Ext4Fs<Device>, path: &'a str) -> Result<(u32, &'a str), Error> {
    let (parent, name) = path.rsplit_once('/').ok_or(Error::Io(-errno::EINVAL))?;
    Ok((literal_lookup(fs, parent)?, name))
}

impl Volume {
    pub(super) fn ext4(device: Device) -> Result<Self, Error> {
        let options = MountOptions::parse(device.read_only(), "").map_err(|error| error)?;
        Ext4Fs::mount(device, options).map(|fs| Self::Ext4(Box::new(RefCell::new(fs))))
    }

    pub(super) fn memory_mut(&mut self) -> Result<&mut MemFs, i64> {
        match self {
            Self::Memory(fs) => Ok(fs),
            Self::Ext4(_) => Err(-errno::EOPNOTSUPP),
        }
    }

    pub(super) fn stat(&self, id: u64) -> Result<Stat, i64> {
        match self {
            Self::Memory(fs) => fs.stat(id),
            Self::Ext4(fs) => fs
                .borrow_mut()
                .stat(inode(id)?, 0xfe00)
                .map_err(Error::errno),
        }
    }

    pub(super) fn generation(&self, id: u64) -> Result<u64, i64> {
        match self {
            // MemFs allocates inode numbers monotonically and never reuses them.
            Self::Memory(_) => Ok(0),
            Self::Ext4(fs) => fs
                .borrow_mut()
                .generation(inode(id)?)
                .map(u64::from)
                .map_err(Error::errno),
        }
    }

    pub(super) fn statfs(&self) -> StatFs {
        match self {
            Self::Memory(fs) => fs.statfs(),
            Self::Ext4(fs) => fs.borrow().statfs(),
        }
    }

    pub(super) fn sync(&self) -> Result<(), i64> {
        match self {
            Self::Memory(_) => Ok(()),
            Self::Ext4(fs) => fs
                .borrow_mut()
                .sync(write_time().unix_seconds)
                .map_err(Error::errno),
        }
    }

    pub(super) fn sync_if_due(&mut self) -> Result<(), i64> {
        match self {
            Self::Memory(_) => Ok(()),
            Self::Ext4(fs) => fs.get_mut().sync_if_due(write_time()).map_err(Error::errno),
        }
    }

    pub(super) fn lookup(&self, path: &str) -> Result<u64, i64> {
        match self {
            Self::Memory(fs) => fs.lookup(path),
            Self::Ext4(fs) => literal_lookup(&mut fs.borrow_mut(), path)
                .map(u64::from)
                .map_err(Error::errno),
        }
    }

    pub(super) fn lookup_nofollow(&self, path: &str) -> Result<u64, i64> {
        match self {
            Self::Memory(fs) => fs.lookup_nofollow(path),
            Self::Ext4(_) => self.lookup(path),
        }
    }

    fn lookup_child(&self, parent: u64, name: &str) -> Result<u64, i64> {
        match self {
            Self::Memory(fs) => fs.lookup_child(parent, name),
            Self::Ext4(fs) => fs
                .borrow_mut()
                .lookup(inode(parent)?, name)
                .map(u64::from)
                .map_err(Error::errno),
        }
    }

    pub(super) fn node_kind(&self, id: u64) -> Result<NodeKind, i64> {
        if let Self::Memory(fs) = self {
            return fs.node_kind(id);
        }
        match self.stat(id)?.st_mode & file_mode::S_IFMT {
            file_mode::S_IFREG => Ok(NodeKind::Regular),
            file_mode::S_IFDIR => Ok(NodeKind::Directory),
            file_mode::S_IFLNK => Ok(NodeKind::Symlink),
            file_mode::S_IFSOCK => Ok(NodeKind::Socket),
            file_mode::S_IFIFO => Ok(NodeKind::Fifo),
            _ => Ok(NodeKind::Device),
        }
    }

    pub(super) fn node_path(&self, id: u64) -> Result<String, i64> {
        match self {
            Self::Memory(fs) => fs.node_path(id),
            Self::Ext4(fs) => fs
                .borrow_mut()
                .directory_path(inode(id)?)
                .map_err(Error::errno),
        }
    }

    pub(super) fn readlink_node(&self, id: u64) -> Result<String, i64> {
        match self {
            Self::Memory(fs) => fs.readlink_node(id),
            Self::Ext4(fs) => fs.borrow_mut().readlink(inode(id)?).map_err(Error::errno),
        }
    }

    fn parent_node(&self, id: u64) -> Result<u64, i64> {
        match self {
            Self::Memory(fs) => fs.parent_node(id),
            Self::Ext4(fs) => fs
                .borrow_mut()
                .parent(inode(id)?)
                .map(u64::from)
                .map_err(Error::errno),
        }
    }

    pub(super) fn readdir(&self, id: u64) -> Result<Vec<DirEntry>, i64> {
        match self {
            Self::Memory(fs) => fs.readdir(id),
            Self::Ext4(fs) => fs.borrow_mut().readdir(inode(id)?).map_err(Error::errno),
        }
    }

    pub(super) fn read_at(&self, id: u64, offset: usize, output: &mut [u8]) -> Result<usize, i64> {
        match self {
            Self::Memory(fs) => fs.read_at(id, offset, output),
            Self::Ext4(fs) => fs
                .borrow_mut()
                .read(inode(id)?, offset as u64, output)
                .map_err(Error::errno),
        }
    }

    pub(super) fn write_at(&mut self, id: u64, offset: usize, input: &[u8]) -> Result<usize, i64> {
        match self {
            Self::Memory(fs) => fs.write_at(id, offset, input),
            Self::Ext4(fs) => fs
                .get_mut()
                .write(inode(id)?, offset as u64, input, write_time())
                .map_err(Error::errno),
        }
    }

    pub(super) fn truncate(&mut self, id: u64, size: usize) -> Result<(), i64> {
        match self {
            Self::Memory(fs) => fs.truncate(id, size),
            Self::Ext4(fs) => fs
                .get_mut()
                .truncate(inode(id)?, size as u64, write_time())
                .map_err(Error::errno),
        }
    }

    pub(super) fn fallocate(
        &mut self,
        id: u64,
        offset: u64,
        length: u64,
        keep_size: bool,
        punch_hole: bool,
    ) -> Result<(), i64> {
        match self {
            Self::Memory(fs) => {
                if punch_hole {
                    let offset = usize::try_from(offset).map_err(|_| -errno::EFBIG)?;
                    let length = usize::try_from(length).map_err(|_| -errno::EFBIG)?;
                    fs.punch_hole(id, offset, length)
                } else {
                    let end = offset.checked_add(length).ok_or(-errno::EFBIG)?;
                    let size = fs.stat(id)?.st_size;
                    if !keep_size && i64::try_from(end).unwrap_or(i64::MAX) > size {
                        let end = usize::try_from(end).map_err(|_| -errno::EFBIG)?;
                        fs.truncate(id, end)?;
                    }
                    Ok(())
                }
            }
            Self::Ext4(fs) => fs
                .get_mut()
                .fallocate(
                    inode(id)?,
                    offset,
                    length,
                    keep_size,
                    punch_hole,
                    write_time(),
                )
                .map_err(Error::errno),
        }
    }

    pub(super) fn retain(&mut self, id: u64) -> Result<(), i64> {
        match self {
            Self::Memory(fs) => {
                fs.retain(id);
                Ok(())
            }
            Self::Ext4(fs) => fs.get_mut().hold(inode(id)?).map_err(Error::errno),
        }
    }

    pub(super) fn release(&mut self, id: u64) -> Result<(), i64> {
        match self {
            Self::Memory(fs) => {
                fs.release(id);
                Ok(())
            }
            Self::Ext4(fs) => fs
                .get_mut()
                .release(inode(id)?, write_time())
                .map_err(Error::errno),
        }
    }

    pub(super) fn chmod(&mut self, id: u64, mode: u32, cred: &Credentials) -> Result<(), i64> {
        match self {
            Self::Memory(fs) => fs.chmod(id, mode, cred),
            Self::Ext4(fs) => {
                let id = inode(id)?;
                let fs = fs.get_mut();
                let stat = fs.stat(id, 0xfe00).map_err(Error::errno)?;
                if !cred.may_chmod(stat.st_uid) {
                    return Err(-errno::EPERM);
                }
                let mode = if cred.euid == 0 || cred.egid == stat.st_gid {
                    mode
                } else {
                    mode & !0o2000
                };
                fs.set_mode(id, mode, write_time()).map_err(Error::errno)
            }
        }
    }

    pub(super) fn chown(
        &mut self,
        id: u64,
        uid: u32,
        gid: u32,
        cred: &Credentials,
    ) -> Result<(), i64> {
        match self {
            Self::Memory(fs) => fs.chown(id, uid, gid, cred),
            Self::Ext4(fs) => {
                let id = inode(id)?;
                let fs = fs.get_mut();
                let stat = fs.stat(id, 0xfe00).map_err(Error::errno)?;
                if !cred.may_chown(stat.st_uid, stat.st_gid, uid, gid) {
                    return Err(-errno::EPERM);
                }
                let uid = if uid == ID_UNCHANGED {
                    stat.st_uid
                } else {
                    uid
                };
                let gid = if gid == ID_UNCHANGED {
                    stat.st_gid
                } else {
                    gid
                };
                fs.set_owner(id, uid, gid, write_time())
                    .map_err(Error::errno)
            }
        }
    }

    pub(super) fn set_created_owner(&mut self, id: u64, uid: u32, gid: u32) {
        if let Self::Memory(fs) = self {
            fs.set_created_owner(id, uid, gid);
        }
    }

    pub(super) fn create_file(&mut self, path: &str, mode: u32, replace: bool) -> Result<u64, i64> {
        match self {
            Self::Memory(fs) => fs.create_file(path, mode, replace),
            Self::Ext4(fs) => {
                let fs = fs.get_mut();
                let (dir, name) = parent_entry(fs, path).map_err(Error::errno)?;
                let cred = user::current_credentials();
                fs.create(dir, name, mode, (cred.fsuid, cred.fsgid), write_time())
                    .map(u64::from)
                    .map_err(Error::errno)
            }
        }
    }

    pub(super) fn link(&mut self, target: u64, path: &str) -> Result<(), i64> {
        match self {
            Self::Memory(fs) => fs.link_inode(target, path).map(|_| ()),
            Self::Ext4(fs) => {
                let fs = fs.get_mut();
                let (dir, name) = parent_entry(fs, path).map_err(Error::errno)?;
                fs.link(inode(target)?, dir, name, write_time())
                    .map_err(Error::errno)
            }
        }
    }

    pub(super) fn symlink(&mut self, target: &str, path: &str) -> Result<(), i64> {
        let cred = user::current_credentials();
        match self {
            Self::Memory(fs) => {
                if fs.lookup_nofollow(path).is_ok() {
                    return Err(-errno::EEXIST);
                }
                let id = fs.create_symlink(path, target)?;
                fs.set_created_owner(id, cred.fsuid, cred.fsgid);
                Ok(())
            }
            Self::Ext4(fs) => {
                let fs = fs.get_mut();
                let (dir, name) = parent_entry(fs, path).map_err(Error::errno)?;
                fs.symlink(dir, name, target, (cred.fsuid, cred.fsgid), write_time())
                    .map(|_| ())
                    .map_err(Error::errno)
            }
        }
    }

    pub(super) fn set_times(
        &mut self,
        id: u64,
        [accessed, modified]: [Option<Timespec>; 2],
        now: Timespec,
    ) -> Result<(), i64> {
        match self {
            Self::Memory(fs) => fs.set_times(id, accessed, modified, now),
            Self::Ext4(fs) => fs
                .get_mut()
                .set_times(inode(id)?, accessed, modified, write_time())
                .map_err(Error::errno),
        }
    }

    pub(super) fn mkdir(&mut self, path: &str, mode: u32) -> Result<u64, i64> {
        match self {
            Self::Memory(fs) => fs.mkdir(path, mode),
            Self::Ext4(fs) => {
                let fs = fs.get_mut();
                let (dir, name) = parent_entry(fs, path).map_err(Error::errno)?;
                let cred = user::current_credentials();
                fs.mkdir(dir, name, mode, (cred.fsuid, cred.fsgid), write_time())
                    .map(u64::from)
                    .map_err(Error::errno)
            }
        }
    }

    pub(super) fn unlink(&mut self, path: &str, directory: bool) -> Result<(), i64> {
        match self {
            Self::Memory(fs) => fs.unlink(path, directory),
            Self::Ext4(fs) => {
                let fs = fs.get_mut();
                let (dir, name) = parent_entry(fs, path).map_err(Error::errno)?;
                if directory {
                    fs.rmdir(dir, name, write_time())
                } else {
                    fs.unlink(dir, name, write_time())
                }
                .map_err(Error::errno)
            }
        }
    }

    pub(super) fn rename(&mut self, from: &str, to: &str) -> Result<(), i64> {
        match self {
            Self::Memory(fs) => fs.rename(from, to),
            Self::Ext4(fs) => {
                let fs = fs.get_mut();
                let (source, old) = parent_entry(fs, from).map_err(Error::errno)?;
                let (target, new) = parent_entry(fs, to).map_err(Error::errno)?;
                fs.rename(source, old, target, new, write_time())
                    .map_err(Error::errno)
            }
        }
    }
}

#[derive(Default)]
pub(super) struct Volumes(pub(super) BTreeMap<FsId, Volume>);

fn vnode_id(vnode: &VnodeKey) -> Result<u64, i64> {
    match vnode {
        VnodeKey::Ino(id) => Ok(*id),
        VnodeKey::Path(_) => Err(-errno::EINVAL),
    }
}

impl Volumes {
    pub(super) fn get(&self, fs: FsId) -> Option<&Volume> {
        self.0.get(&fs)
    }

    pub(super) fn get_mut(&mut self, fs: FsId) -> Option<&mut Volume> {
        self.0.get_mut(&fs)
    }

    fn volume(&self, fs: FsId) -> Result<&Volume, i64> {
        self.get(fs).ok_or(-errno::ENOENT)
    }
}

impl FsQuery for Volumes {
    fn lookup(&mut self, fs: FsId, dir: &VnodeKey, name: &str) -> Result<VnodeKey, i64> {
        self.volume(fs)?
            .lookup_child(vnode_id(dir)?, name)
            .map(VnodeKey::Ino)
    }

    fn kind(&mut self, fs: FsId, vnode: &VnodeKey) -> Result<NodeKind, i64> {
        self.volume(fs)?.node_kind(vnode_id(vnode)?)
    }

    fn readlink(&mut self, fs: FsId, vnode: &VnodeKey) -> Result<String, i64> {
        self.volume(fs)?.readlink_node(vnode_id(vnode)?)
    }

    fn parent(&mut self, fs: FsId, vnode: &VnodeKey) -> Result<VnodeKey, i64> {
        self.volume(fs)?
            .parent_node(vnode_id(vnode)?)
            .map(VnodeKey::Ino)
    }

    fn path(&mut self, fs: FsId, vnode: &VnodeKey) -> Result<String, i64> {
        self.volume(fs)?.node_path(vnode_id(vnode)?)
    }
}
