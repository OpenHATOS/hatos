//! The read-only ext4 VFS backend and its open file descriptions.

use crate::{drivers::sdhost, sched, sync::SpinLock};
use alloc::{string::String, sync::Arc, vec::Vec};
use kernel_core::{
    abi::{Stat, errno, file_mode, open_flags},
    ext4::{Error, Ext4Fs, MountOptions},
    mount::{Loc, VnodeKey},
};

use super::{DirBacking, FileObject, OpenFile};

const MMC_MAJOR: u32 = 179;

pub struct Ext4Volume {
    pub(super) fs: SpinLock<Ext4Fs<sdhost::Ext4Device>>,
    minor: u8,
}

impl Ext4Volume {
    pub(super) fn mount(minor: u8, read_only: bool, data: &str) -> Result<Arc<Self>, i64> {
        let options = MountOptions::parse(read_only, data).map_err(Error::errno)?;
        if !options.read_only {
            return Err(-errno::EROFS);
        }
        let device = sdhost::claim_ext4(minor)?;
        let fs = Ext4Fs::mount(device, options).map_err(|error| {
            crate::kprintln!("ext4: mmcblk0p{minor}: {error}");
            error.errno()
        })?;
        Ok(Arc::new(Self {
            fs: SpinLock::new(fs),
            minor,
        }))
    }

    pub(super) fn device(&self) -> (u32, u32) {
        (MMC_MAJOR, u32::from(self.minor))
    }

    fn st_dev(&self) -> u64 {
        (u64::from(MMC_MAJOR) << 8) | u64::from(self.minor)
    }

    pub(super) fn stat(&self, ino: u32) -> Result<Stat, i64> {
        self.fs
            .lock()
            .stat(ino, self.st_dev())
            .map_err(Error::errno)
    }

    pub(super) fn lookup(&self, dir: u32, name: &str) -> Result<u32, i64> {
        let mut fs = self.fs.lock();
        let stat = fs.stat(dir, self.st_dev()).map_err(Error::errno)?;
        access(&stat, false, true)?;
        fs.lookup(dir, name).map_err(Error::errno)
    }

    pub(super) fn read(&self, ino: u32, offset: usize, dst: &mut [u8]) -> Result<usize, i64> {
        self.fs
            .lock()
            .read(ino, offset as u64, dst)
            .map_err(Error::errno)
    }

    pub(super) fn read_exec(&self, ino: u32, executable: bool) -> Result<Vec<u8>, i64> {
        let stat = self.stat(ino)?;
        access(&stat, !executable, executable)?;
        if stat.st_mode & file_mode::S_IFMT != file_mode::S_IFREG {
            return Err(-errno::EISDIR);
        }
        let size = usize::try_from(stat.st_size).map_err(|_| -errno::EFBIG)?;
        let mut data = Vec::new();
        data.try_reserve_exact(size).map_err(|_| -errno::ENOMEM)?;
        data.resize(size, 0);
        if self.read(ino, 0, &mut data)? != size {
            return Err(-errno::EIO);
        }
        Ok(data)
    }

    pub(super) fn path(&self, ino: u32) -> Result<String, i64> {
        self.fs.lock().directory_path(ino).map_err(Error::errno)
    }

    pub(super) fn open(self: &Arc<Self>, node: &Loc, flags: u32) -> Result<Arc<OpenFile>, i64> {
        let ino = node_id(&node.vnode)?;
        let stat = self.stat(ino)?;
        let kind = stat.st_mode & file_mode::S_IFMT;
        let path_only = flags & open_flags::O_PATH != 0;
        if !path_only {
            access(&stat, true, false)?;
        }
        if kind == file_mode::S_IFDIR {
            let entries = if path_only {
                Vec::new()
            } else {
                self.fs.lock().readdir(ino).map_err(Error::errno)?
            };
            return Ok(OpenFile::new(
                FileObject::Dir {
                    entries,
                    index: 0,
                    stat,
                    location: node.clone(),
                    backing: DirBacking::Ext4,
                },
                flags,
            ));
        }
        if flags & open_flags::O_DIRECTORY != 0 {
            return Err(-errno::ENOTDIR);
        }
        if kind != file_mode::S_IFREG {
            return Err(-errno::ENXIO);
        }
        Ok(OpenFile::new(
            FileObject::Ext4File {
                volume: Arc::clone(self),
                ino,
                offset: 0,
            },
            flags,
        ))
    }
}

pub(super) fn node_id(vnode: &VnodeKey) -> Result<u32, i64> {
    u32::try_from(super::backend::inode(vnode)?).map_err(|_| -errno::EUCLEAN)
}

fn access(stat: &Stat, read: bool, execute: bool) -> Result<(), i64> {
    let cred = sched::current_cred();
    if cred.euid != 0
        && !cred.can_access(stat.st_uid, stat.st_gid, stat.st_mode, read, false, execute)
    {
        return Err(-errno::EACCES);
    }
    Ok(())
}
