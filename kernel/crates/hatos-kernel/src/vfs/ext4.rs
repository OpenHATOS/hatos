//! The ext4 VFS backend and its open file descriptions.

use crate::{drivers::sdhost, sched, sync::SpinLock};
use alloc::{string::String, sync::Arc, vec::Vec};
use kernel_core::{
    abi::{Stat, Timespec, errno, file_mode, open_flags},
    cred::Credentials,
    ext4::{Error, Ext4Fs, MountOptions, WriteTime},
    mount::{Loc, VnodeKey},
};

use super::{DirBacking, FileObject, OpenFile};

const MMC_MAJOR: u32 = 179;

pub struct Ext4Volume {
    pub(super) fs: SpinLock<Ext4Fs<sdhost::ClaimedPartition>>,
    minor: u8,
}

impl Ext4Volume {
    pub(super) fn mount(
        minor: u8,
        read_only: bool,
        data: &str,
        bootargs: &str,
    ) -> Result<Arc<Self>, i64> {
        let options = MountOptions::parse(read_only, data).map_err(Error::errno)?;
        let device = sdhost::claim_partition(minor)?;
        let mut fs = Ext4Fs::mount(device, options).map_err(|error| {
            crate::kprintln!("ext4: mmcblk0p{minor}: {error}");
            error.errno()
        })?;
        if minor == 4
            && !options.read_only
            && bootargs
                .split_ascii_whitespace()
                .any(|arg| arg == "hatos.disposable_vm=1")
            && bootargs
                .split_ascii_whitespace()
                .any(|arg| arg == "hatos.ext4.defer_checkpoint=1")
        {
            fs.defer_checkpoint_for_test();
            crate::kprintln!("ext4: mmcblk0p4: deferring checkpoints for recovery test");
        }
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
        let cred = sched::current_cred();
        let mut fs = self.fs.lock();
        let stat = fs.stat(dir, self.st_dev()).map_err(Error::errno)?;
        require_access(&cred, &stat, false, false, true)?;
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
        let cred = sched::current_cred();
        let mut fs = self.fs.lock();
        let stat = fs.stat(ino, self.st_dev()).map_err(Error::errno)?;
        if (stat.st_mode & file_mode::S_IFMT) == file_mode::S_IFIFO
            && (flags & open_flags::O_PATH) == 0
        {
            if (flags & open_flags::O_DIRECTORY) != 0 {
                return Err(-errno::ENOTDIR);
            }
            let acc = flags & open_flags::O_ACCMODE;
            require_access(
                &cred,
                &stat,
                acc != open_flags::O_WRONLY,
                acc != open_flags::O_RDONLY,
                false,
            )?;
            drop(fs);
            let fs_id = super::FsId(u32::try_from(self.st_dev()).unwrap_or(0));
            return super::open_fifo((fs_id, u64::from(ino)), flags);
        }
        self.open_inode(&mut fs, node, ino, stat, flags, Some(&cred))
    }

    pub(super) fn create_file(
        self: &Arc<Self>,
        parent: &Loc,
        name: &str,
        flags: u32,
        mode: u32,
    ) -> Result<(Arc<OpenFile>, Loc), i64> {
        let directory = node_id(&parent.vnode)?;
        let cred = sched::current_cred();
        let mut fs = self.fs.lock();
        let parent_info = self.check_parent(&mut fs, directory, &cred)?;
        let ino = fs
            .create(
                directory,
                name,
                mode & 0o777,
                owner(&parent_info, &cred),
                write_time(),
            )
            .map_err(Error::errno)?;
        let node = Loc {
            mount: parent.mount,
            vnode: VnodeKey::Ino(u64::from(ino)),
        };
        let stat = fs.stat(ino, self.st_dev()).map_err(Error::errno)?;
        let opened = self.open_inode(
            &mut fs,
            &node,
            ino,
            stat,
            flags & !open_flags::O_TRUNC,
            None,
        )?;
        Ok((opened, node))
    }

    fn open_inode(
        self: &Arc<Self>,
        fs: &mut Ext4Fs<sdhost::ClaimedPartition>,
        node: &Loc,
        ino: u32,
        stat: Stat,
        flags: u32,
        cred: Option<&Credentials>,
    ) -> Result<Arc<OpenFile>, i64> {
        let kind = stat.st_mode & file_mode::S_IFMT;
        let path_only = flags & open_flags::O_PATH != 0;
        let access_mode = flags & open_flags::O_ACCMODE;
        let write =
            !path_only && (access_mode != open_flags::O_RDONLY || flags & open_flags::O_TRUNC != 0);
        if kind == file_mode::S_IFDIR && write {
            return Err(-errno::EISDIR);
        }
        if !path_only && let Some(cred) = cred {
            require_access(
                cred,
                &stat,
                access_mode != open_flags::O_WRONLY,
                write,
                false,
            )?;
        }
        if kind != file_mode::S_IFDIR && flags & open_flags::O_DIRECTORY != 0 {
            return Err(-errno::ENOTDIR);
        }
        let object = if kind == file_mode::S_IFDIR {
            let entries = if path_only {
                Vec::new()
            } else {
                fs.readdir(ino).map_err(Error::errno)?
            };
            fs.hold(ino).map_err(Error::errno)?;
            FileObject::Dir {
                entries,
                index: 0,
                stat,
                location: node.clone(),
                backing: DirBacking::Ext4(Arc::clone(self), ino),
            }
        } else {
            if kind != file_mode::S_IFREG {
                return Err(-errno::ENXIO);
            }
            if !path_only && flags & open_flags::O_TRUNC != 0 {
                fs.truncate(ino, 0, write_time()).map_err(Error::errno)?;
            }
            fs.hold(ino).map_err(Error::errno)?;
            FileObject::Ext4File {
                volume: Arc::clone(self),
                ino,
                offset: 0,
            }
        };
        Ok(OpenFile::new(object, flags))
    }

    fn check_parent(
        &self,
        fs: &mut Ext4Fs<sdhost::ClaimedPartition>,
        ino: u32,
        cred: &Credentials,
    ) -> Result<Stat, i64> {
        let stat = fs.stat(ino, self.st_dev()).map_err(Error::errno)?;
        if stat.st_mode & file_mode::S_IFMT != file_mode::S_IFDIR {
            return Err(-errno::ENOTDIR);
        }
        require_access(cred, &stat, false, true, true)?;
        Ok(stat)
    }

    pub(super) fn mkdir(&self, ino: u32, name: &str, mode: u32) -> Result<(), i64> {
        let cred = sched::current_cred();
        let mut fs = self.fs.lock();
        let stat = self.check_parent(&mut fs, ino, &cred)?;
        let mode = (mode & 0o1777) | (stat.st_mode & 0o2000);
        fs.mkdir(ino, name, mode, owner(&stat, &cred), write_time())
            .map(|_| ())
            .map_err(Error::errno)
    }

    pub(super) fn symlink(&self, ino: u32, name: &str, target: &str) -> Result<(), i64> {
        let cred = sched::current_cred();
        let mut fs = self.fs.lock();
        let stat = self.check_parent(&mut fs, ino, &cred)?;
        fs.symlink(ino, name, target, owner(&stat, &cred), write_time())
            .map(|_| ())
            .map_err(Error::errno)
    }

    pub(super) fn mkfifo(&self, ino: u32, name: &str, mode: u32) -> Result<(), i64> {
        let cred = sched::current_cred();
        let mut fs = self.fs.lock();
        let stat = self.check_parent(&mut fs, ino, &cred)?;
        fs.mkfifo(ino, name, mode, owner(&stat, &cred), write_time())
            .map(|_| ())
            .map_err(Error::errno)
    }

    pub(super) fn link(&self, target: u32, parent: u32, name: &str) -> Result<(), i64> {
        let cred = sched::current_cred();
        let mut fs = self.fs.lock();
        let _ = self.check_parent(&mut fs, parent, &cred)?;
        fs.link(target, parent, name, write_time())
            .map_err(Error::errno)
    }

    pub(super) fn unlink(&self, ino: u32, name: &str, directory: bool) -> Result<(), i64> {
        let cred = sched::current_cred();
        let mut fs = self.fs.lock();
        let stat = self.check_parent(&mut fs, ino, &cred)?;
        self.check_sticky(&mut fs, &stat, ino, name, &cred, true)?;
        if directory {
            fs.rmdir(ino, name, write_time())
        } else {
            fs.unlink(ino, name, write_time())
        }
        .map_err(Error::errno)
    }

    pub(super) fn rename(&self, old: (u32, &str), new: (u32, &str), flags: u64) -> Result<(), i64> {
        if flags & !1 != 0 {
            return Err(-errno::EINVAL);
        }
        let cred = sched::current_cred();
        let mut fs = self.fs.lock();
        let source = self.check_parent(&mut fs, old.0, &cred)?;
        let dest = self.check_parent(&mut fs, new.0, &cred)?;
        self.check_sticky(&mut fs, &source, old.0, old.1, &cred, true)?;
        let existing = self.check_sticky(&mut fs, &dest, new.0, new.1, &cred, false)?;
        if existing && flags & 1 != 0 {
            return Err(-errno::EEXIST);
        }
        fs.rename(old.0, old.1, new.0, new.1, write_time())
            .map_err(Error::errno)
    }

    fn check_sticky(
        &self,
        fs: &mut Ext4Fs<sdhost::ClaimedPartition>,
        parent: &Stat,
        directory: u32,
        name: &str,
        cred: &Credentials,
        required: bool,
    ) -> Result<bool, i64> {
        let target = match fs.lookup(directory, name) {
            Err(Error::Io(e)) if e == -errno::ENOENT && !required => return Ok(false),
            other => other.map_err(Error::errno)?,
        };
        if parent.st_mode & 0o1000 != 0 && !cred.may_chmod(parent.st_uid) {
            let stat = fs.stat(target, self.st_dev()).map_err(Error::errno)?;
            if !cred.may_chmod(stat.st_uid) {
                return Err(-errno::EPERM);
            }
        }
        Ok(true)
    }

    pub(super) fn chmod(&self, ino: u32, mode: u32) -> Result<(), i64> {
        let cred = sched::current_cred();
        let mut fs = self.fs.lock();
        let stat = fs.stat(ino, self.st_dev()).map_err(Error::errno)?;
        if !cred.may_chmod(stat.st_uid) {
            return Err(-errno::EPERM);
        }
        let mode = if cred.euid == 0 || cred.egid == stat.st_gid {
            mode
        } else {
            mode & !0o2000
        };
        fs.set_mode(ino, mode, write_time()).map_err(Error::errno)
    }

    pub(super) fn set_times(
        &self,
        ino: u32,
        times: [Option<Timespec>; 2],
        now_or_omit: bool,
    ) -> Result<(), i64> {
        let cred = sched::current_cred();
        let mut fs = self.fs.lock();
        let stat = fs.stat(ino, self.st_dev()).map_err(Error::errno)?;
        if !cred.may_chmod(stat.st_uid) {
            if !now_or_omit {
                return Err(-errno::EPERM);
            }
            require_access(&cred, &stat, false, true, false)?;
        }
        fs.set_times(ino, times[0], times[1], write_time())
            .map_err(Error::errno)
    }

    pub(super) fn write(
        &self,
        ino: u32,
        offset: usize,
        src: &[u8],
        flags: u32,
    ) -> Result<(usize, usize), i64> {
        let mut fs = self.fs.lock();
        let offset = if flags & open_flags::O_APPEND != 0 {
            usize::try_from(fs.stat(ino, self.st_dev()).map_err(Error::errno)?.st_size)
                .map_err(|_| -errno::EFBIG)?
        } else {
            offset
        };
        let time = write_time();
        let done = fs
            .write(ino, offset as u64, src, time)
            .map_err(Error::errno)?;
        if flags & open_flags::O_DSYNC != 0 {
            fs.sync(time.unix_seconds).map_err(Error::errno)?;
        }
        Ok((offset, done))
    }

    pub(super) fn truncate(&self, ino: u32, len: usize) -> Result<(), i64> {
        self.fs
            .lock()
            .truncate(ino, len as u64, write_time())
            .map_err(Error::errno)
    }

    pub(super) fn release(&self, ino: u32) {
        if let Err(error) = self.fs.lock().release(ino, write_time()) {
            crate::kprintln!("ext4: final release of inode {ino}: {error}");
        }
    }

    pub(super) fn is_writable(&self) -> bool {
        self.fs.lock().statfs().f_flags & 1 == 0
    }

    pub(super) fn sync_checkpoint(&self) -> Result<(), i64> {
        self.fs
            .lock()
            .sync_checkpoint(write_time().unix_seconds)
            .map_err(Error::errno)
    }

    pub(super) fn sync(&self) -> Result<(), i64> {
        self.fs
            .lock()
            .sync(write_time().unix_seconds)
            .map_err(Error::errno)
    }
}

impl Drop for Ext4Volume {
    fn drop(&mut self) {
        if let Err(error) = self.fs.lock().finish_mount(write_time().unix_seconds) {
            crate::kprintln!("ext4: mmcblk0p{} clean unmount failed: {error}", self.minor);
        }
    }
}

pub(super) fn write_time() -> WriteTime {
    WriteTime {
        monotonic_ns: crate::drivers::timer::uptime_ns(),
        unix_seconds: crate::drivers::timer::realtime_ns() / 1_000_000_000,
    }
}

fn owner(parent: &Stat, cred: &Credentials) -> (u32, u32) {
    (
        cred.euid,
        if parent.st_mode & 0o2000 == 0 {
            cred.egid
        } else {
            parent.st_gid
        },
    )
}

pub(super) fn node_id(vnode: &VnodeKey) -> Result<u32, i64> {
    u32::try_from(super::backend::inode(vnode)?).map_err(|_| -errno::EUCLEAN)
}

fn access(stat: &Stat, read: bool, execute: bool) -> Result<(), i64> {
    require_access(&sched::current_cred(), stat, read, false, execute)
}

fn require_access(
    cred: &Credentials,
    stat: &Stat,
    read: bool,
    write: bool,
    execute: bool,
) -> Result<(), i64> {
    if cred.euid != 0
        && !cred.can_access(stat.st_uid, stat.st_gid, stat.st_mode, read, write, execute)
    {
        return Err(-errno::EACCES);
    }
    Ok(())
}
