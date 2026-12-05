//! Filesystem backends for the vnode path walker.

use super::{
    dev,
    ext4::{Ext4Volume, node_id},
    proc, sys,
};
use crate::drivers;
use alloc::{collections::BTreeMap, string::String, sync::Arc};
use kernel_core::{
    abi::{errno, file_mode},
    ext4::Error,
    mount::{FsId, FsQuery, NodeKind, VnodeKey},
    vfs::{InodeId, MemFs, split_parent},
};

pub(super) enum Backend {
    Mem(MemFs),
    LegacyData,
    Ext4(Arc<Ext4Volume>),
    Proc,
    Sys,
    Dev,
    DevPts,
}

pub(super) struct Backends<'a> {
    pub filesystems: &'a BTreeMap<FsId, Backend>,
    pub bootargs: &'a str,
}

pub(super) fn inode(vnode: &VnodeKey) -> Result<InodeId, i64> {
    match vnode {
        VnodeKey::Ino(id) => Ok(*id),
        VnodeKey::Path(_) => Err(-errno::EINVAL),
    }
}

pub(super) fn path(vnode: &VnodeKey) -> Result<&str, i64> {
    match vnode {
        VnodeKey::Path(path) => Ok(path),
        VnodeKey::Ino(_) => Err(-errno::EINVAL),
    }
}

pub(super) fn child_path(parent: &str, name: &str) -> String {
    let mut child = String::from(parent.trim_end_matches('/'));
    child.push('/');
    child.push_str(name);
    child
}

impl Backends<'_> {
    fn get(&self, id: FsId) -> Result<&Backend, i64> {
        self.filesystems.get(&id).ok_or(-errno::ENOENT)
    }
}

impl FsQuery for Backends<'_> {
    fn lookup(&mut self, fs: FsId, dir: &VnodeKey, name: &str) -> Result<VnodeKey, i64> {
        match self.get(fs)? {
            Backend::Mem(fs) => return fs.lookup_child(inode(dir)?, name).map(VnodeKey::Ino),
            Backend::Ext4(fs) => {
                return fs
                    .lookup(node_id(dir)?, name)
                    .map(|ino| VnodeKey::Ino(ino.into()));
            }
            _ => (),
        }
        let key = VnodeKey::Path(child_path(path(dir)?, name));
        // The caller applies the operation to the final vnode. Traversing any
        // further requires kind() to validate the next directory.
        Ok(key)
    }

    fn kind(&mut self, fs: FsId, vnode: &VnodeKey) -> Result<NodeKind, i64> {
        let mode = match self.get(fs)? {
            Backend::Mem(fs) => return fs.node_kind(inode(vnode)?),
            Backend::LegacyData => drivers::sdhost::lookup_stat(path(vnode)?)?.st_mode,
            Backend::Ext4(fs) => fs.stat(node_id(vnode)?)?.st_mode,
            Backend::Proc => proc::kind_mode(self.bootargs, path(vnode)?)?,
            Backend::Sys => sys::stat(path(vnode)?)?.st_mode,
            Backend::Dev => dev::stat(path(vnode)?)?.st_mode,
            Backend::DevPts => dev::stat(&dev::pts_path(path(vnode)?))?.st_mode,
        };
        Ok(match mode & file_mode::S_IFMT {
            file_mode::S_IFDIR => NodeKind::Directory,
            file_mode::S_IFLNK => NodeKind::Symlink,
            file_mode::S_IFBLK | file_mode::S_IFCHR => NodeKind::Device,
            file_mode::S_IFSOCK => NodeKind::Socket,
            _ => NodeKind::Regular,
        })
    }

    fn readlink(&mut self, fs: FsId, vnode: &VnodeKey) -> Result<String, i64> {
        match self.get(fs)? {
            Backend::Mem(fs) => fs.readlink_node(inode(vnode)?),
            Backend::LegacyData => drivers::sdhost::readlink(path(vnode)?),
            Backend::Ext4(fs) => fs.fs.lock().readlink(node_id(vnode)?).map_err(Error::errno),
            Backend::Proc if path(vnode)? == "/self/exe" => {
                Ok(crate::sched::with_current(|task| task.exe_path.clone())
                    .unwrap_or_else(|| "/init".into()))
            }
            _ => Err(-errno::EINVAL),
        }
    }

    fn parent(&mut self, fs: FsId, vnode: &VnodeKey) -> Result<VnodeKey, i64> {
        match self.get(fs)? {
            Backend::Mem(fs) => return fs.parent_node(inode(vnode)?).map(VnodeKey::Ino),
            Backend::Ext4(fs) => {
                return fs
                    .fs
                    .lock()
                    .parent(node_id(vnode)?)
                    .map(|ino| VnodeKey::Ino(ino.into()))
                    .map_err(Error::errno);
            }
            _ => (),
        }
        let path = path(vnode)?;
        Ok(VnodeKey::Path(String::from(
            split_parent(path).map_or("/", |(parent, _)| parent),
        )))
    }

    fn path(&mut self, fs: FsId, vnode: &VnodeKey) -> Result<String, i64> {
        match self.get(fs)? {
            Backend::Mem(fs) => fs.node_path(inode(vnode)?),
            Backend::Ext4(fs) => fs.path(node_id(vnode)?),
            _ => path(vnode).map(String::from),
        }
    }
}
