//! Pure-Rust in-memory POSIX filesystem (`MemFs`) supporting CPIO initramfs unpacking,
//! bounded `tmpfs` (`statfs`), directory listing, and unlinked-open-inode lifetimes.

extern crate alloc;

use crate::{
    abi::{Stat, StatFs, Timespec, d_type, errno, file_mode},
    cpio,
    frame::PAGE_SIZE,
    mount::NodeKind,
};
use alloc::{borrow::Cow, collections::BTreeMap, string::String, vec::Vec};

/// Unique inode identifier within a [`MemFs`] instance.
pub type InodeId = u64;

/// Maximum number of inodes permitted in a [`MemFs`] instance.
pub const MAX_MEMFS_INODES: usize = 65_536;
const MAX_NAME_LEN: usize = 255;

fn try_clone_str(s: &str) -> Result<String, i64> {
    let mut out = String::new();
    out.try_reserve(s.len()).map_err(|_| -errno::ENOMEM)?;
    out.push_str(s);
    Ok(out)
}

fn try_clone_name(name: &str) -> Result<String, i64> {
    if name.len() > MAX_NAME_LEN {
        return Err(-errno::ENAMETOOLONG);
    }
    try_clone_str(name)
}

fn resize_payload(data: &mut Cow<'static, [u8]>, len: usize) -> Result<(), i64> {
    if let Cow::Borrowed(bytes) = data {
        let keep = bytes.len().min(len);
        let mut owned = Vec::new();
        owned.try_reserve_exact(len).map_err(|_| -errno::ENOSPC)?;
        owned.extend_from_slice(&bytes[..keep]);
        owned.resize(len, 0);
        *data = Cow::Owned(owned);
    } else if let Cow::Owned(bytes) = data {
        bytes
            .try_reserve(len.saturating_sub(bytes.len()))
            .map_err(|_| -errno::ENOSPC)?;
        bytes.resize(len, 0);
    }
    Ok(())
}

/// Type-specific payload stored inside an in-memory inode.
#[derive(Debug, Clone)]
pub enum InodeKind {
    Dir(BTreeMap<String, InodeId>),
    File(Cow<'static, [u8]>),
    Symlink(String),
    CharDev { major: u32, minor: u32 },
    Socket,
    Fifo,
}

/// An inode stored inside [`MemFs`].
#[derive(Debug, Clone)]
pub struct Inode {
    pub id: InodeId,
    parent: InodeId,
    pub mode: u32,
    pub uid: u32,
    pub gid: u32,
    pub nlink: u32,
    pub open_count: usize,
    times: [Timespec; 3],
    pub kind: InodeKind,
}

impl Inode {
    /// Convert inode metadata to Linux `AArch64` [`Stat`].
    #[must_use]
    pub fn to_stat(&self, dev: u64) -> Stat {
        let size = match &self.kind {
            InodeKind::File(data) => i64::try_from(data.len()).unwrap_or(i64::MAX),
            InodeKind::Symlink(target) => i64::try_from(target.len()).unwrap_or(i64::MAX),
            InodeKind::Dir(entries) => i64::try_from(entries.len()).unwrap_or(0),
            InodeKind::CharDev { .. } | InodeKind::Socket | InodeKind::Fifo => 0,
        };
        let rdev = match self.kind {
            InodeKind::CharDev { major, minor } => {
                ((u64::from(major) & 0xfff) << 8) | (u64::from(minor) & 0xff)
            }
            _ => 0,
        };
        Stat {
            st_dev: dev,
            st_atime: self.times[0].tv_sec,
            st_atime_nsec: self.times[0].tv_nsec,
            st_mtime: self.times[1].tv_sec,
            st_mtime_nsec: self.times[1].tv_nsec,
            st_ctime: self.times[2].tv_sec,
            st_ctime_nsec: self.times[2].tv_nsec,
            st_ino: self.id,
            st_mode: self.mode,
            st_nlink: self.nlink,
            st_uid: self.uid,
            st_gid: self.gid,
            st_rdev: rdev,
            st_size: size,
            st_blksize: 4096,
            st_blocks: (size + 511) / 512,
            ..Stat::default()
        }
    }

    /// Directory entry type byte (`DT_*`) for `getdents64`.
    #[must_use]
    pub const fn dirent_type(&self) -> u8 {
        match self.kind {
            InodeKind::Dir(_) => d_type::DT_DIR,
            InodeKind::File(_) => d_type::DT_REG,
            InodeKind::Symlink(_) => d_type::DT_LNK,
            InodeKind::CharDev { .. } => d_type::DT_CHR,
            InodeKind::Socket => d_type::DT_SOCK,
            InodeKind::Fifo => d_type::DT_FIFO,
        }
    }
}

/// Directory entry returned by [`MemFs::readdir`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DirEntry {
    pub ino: u64,
    pub name: String,
    pub kind: u8,
}

/// Normalize an absolute or relative POSIX path against `cwd` into a clean `/a/b` path.
#[must_use]
pub fn normalize_path(cwd: &str, path: &str) -> String {
    let mut parts: Vec<&str> = Vec::new();
    let seed = if path.starts_with('/') { "" } else { cwd };
    for source in [seed, path] {
        for component in source.split('/') {
            match component {
                "" | "." => {}
                ".." => {
                    parts.pop();
                }
                other => parts.push(other),
            }
        }
    }
    if parts.is_empty() {
        String::from("/")
    } else {
        let mut out = String::new();
        for part in parts {
            out.push('/');
            out.push_str(part);
        }
        out
    }
}

/// Split a normalized absolute path into `(parent_dir, basename)`.
#[must_use]
pub fn split_parent(normalized: &str) -> Option<(&str, &str)> {
    let trimmed = normalized.trim_end_matches('/');
    if trimmed.is_empty() {
        return None;
    }
    let slash = trimmed.rfind('/')?;
    let parent = if slash == 0 { "/" } else { &trimmed[..slash] };
    let name = &trimmed[slash + 1..];
    (!name.is_empty()).then_some((parent, name))
}

/// In-memory RAM/tmpfs filesystem with optional bounded byte capacity.
pub struct MemFs {
    dev: u64,
    fs_magic: u64,
    max_bytes: Option<u64>,
    used_bytes: u64,
    next_ino: InodeId,
    inodes: BTreeMap<InodeId, Inode>,
}

impl MemFs {
    /// Create a new empty [`MemFs`] rooted at inode `1`.
    #[must_use]
    pub fn new(dev: u64, fs_magic: u64, max_bytes: Option<u64>) -> Self {
        let mut inodes = BTreeMap::new();
        inodes.insert(
            1,
            Inode {
                id: 1,
                parent: 1,
                mode: file_mode::S_IFDIR | 0o755,
                uid: 0,
                gid: 0,
                nlink: 2,
                open_count: 0,
                times: [Timespec::default(); 3],
                kind: InodeKind::Dir(BTreeMap::new()),
            },
        );
        Self {
            dev,
            fs_magic,
            max_bytes,
            used_bytes: 0,
            next_ino: 2,
            inodes,
        }
    }

    /// Remove a temporary extraction limit after validation.
    pub fn clear_byte_limit(&mut self) {
        self.max_bytes = None;
    }

    /// Unpack a `newc` CPIO archive into this filesystem, creating intermediate directories.
    ///
    /// # Errors
    /// Returns an error if the CPIO archive is malformed.
    pub fn unpack_cpio(&mut self, bytes: &[u8]) -> Result<usize, cpio::CpioError> {
        let mut count = 0usize;
        for entry in cpio::iter(bytes) {
            let entry = entry?;
            let path = normalize_path("/", entry.path);
            if path == "/" {
                continue;
            }
            let file_type = entry.mode & file_mode::S_IFMT;
            let inode = match file_type {
                file_mode::S_IFDIR => self.mkdir_all(&path, entry.mode & 0o7777).ok(),
                file_mode::S_IFCHR => {
                    if let Some((parent, _)) = split_parent(&path) {
                        let _ = self.mkdir_all(parent, 0o755);
                    }
                    self.create_char_dev(
                        &path,
                        entry.mode & 0o7777,
                        entry.rdev_major,
                        entry.rdev_minor,
                    )
                    .ok()
                }
                file_mode::S_IFLNK => {
                    if let Ok(target) = core::str::from_utf8(entry.data) {
                        if let Some((parent, _)) = split_parent(&path) {
                            let _ = self.mkdir_all(parent, 0o755);
                        }
                        self.create_symlink(&path, target).ok()
                    } else {
                        None
                    }
                }
                _ => {
                    if let Some((parent, _)) = split_parent(&path) {
                        let _ = self.mkdir_all(parent, 0o755);
                    }
                    if let Ok(ino) = self.create_file(&path, entry.mode & 0o7777, true) {
                        let _ = self.write_at(ino, 0, entry.data);
                        Some(ino)
                    } else {
                        None
                    }
                }
            };
            if let Some(inode) = inode {
                self.set_created_owner(inode, entry.uid, entry.gid);
            }
            count += 1;
        }
        Ok(count)
    }

    /// Unpack a `newc` CPIO archive into this filesystem, creating intermediate directories.
    ///
    /// # Errors
    /// Returns an error if the CPIO archive is malformed or extraction fails.
    pub fn unpack_cpio_strict(&mut self, bytes: &[u8]) -> Result<usize, cpio::CpioError> {
        self.unpack_cpio_with(bytes, |fs, inode, data| {
            fs.write_at(inode, 0, data).map(|_| ())
        })
    }

    pub(crate) fn unpack_cpio_embedded(
        &mut self,
        bytes: &'static [u8],
    ) -> Result<usize, cpio::CpioError> {
        self.unpack_cpio_with(bytes, Self::set_embedded_payload)
    }

    fn set_embedded_payload(&mut self, id: InodeId, data: &'static [u8]) -> Result<(), i64> {
        let new_used = self
            .used_bytes
            .checked_add(data.len() as u64)
            .ok_or(-errno::ENOSPC)?;
        if self.max_bytes.is_some_and(|limit| new_used > limit) {
            return Err(-errno::ENOSPC);
        }
        let inode = self.inodes.get_mut(&id).ok_or(-errno::EBADF)?;
        inode.kind = InodeKind::File(Cow::Borrowed(data));
        self.used_bytes = new_used;
        Ok(())
    }

    fn unpack_cpio_with<'a>(
        &mut self,
        bytes: &'a [u8],
        regular: impl Fn(&mut Self, InodeId, &'a [u8]) -> Result<(), i64>,
    ) -> Result<usize, cpio::CpioError> {
        let mut count = 0usize;
        for entry in cpio::iter(bytes) {
            let entry = entry?;
            let path = normalize_path("/", entry.path);
            if path == "/" {
                continue;
            }
            let file_type = entry.mode & file_mode::S_IFMT;
            let inode = match file_type {
                file_mode::S_IFDIR => self
                    .mkdir_all(&path, entry.mode & 0o7777)
                    .map_err(|_| cpio::CpioError::ExtractionFailed)?,
                file_mode::S_IFCHR => {
                    if let Some((parent, _)) = split_parent(&path) {
                        self.ensure_cpio_parent(parent)?;
                    }
                    self.create_char_dev(
                        &path,
                        entry.mode & 0o7777,
                        entry.rdev_major,
                        entry.rdev_minor,
                    )
                    .map_err(|_| cpio::CpioError::ExtractionFailed)?
                }
                file_mode::S_IFLNK => {
                    let target = core::str::from_utf8(entry.data)
                        .map_err(|_| cpio::CpioError::InvalidUtf8)?;
                    if let Some((parent, _)) = split_parent(&path) {
                        self.ensure_cpio_parent(parent)?;
                    }
                    self.create_symlink(&path, target)
                        .map_err(|_| cpio::CpioError::ExtractionFailed)?
                }
                _ => {
                    if let Some((parent, _)) = split_parent(&path) {
                        self.ensure_cpio_parent(parent)?;
                    }
                    let ino = self
                        .create_file(&path, entry.mode & 0o7777, true)
                        .map_err(|_| cpio::CpioError::ExtractionFailed)?;
                    regular(self, ino, entry.data)
                        .map_err(|_| cpio::CpioError::ExtractionFailed)?;
                    ino
                }
            };
            self.set_created_owner(inode, entry.uid, entry.gid);
            count += 1;
        }
        Ok(count)
    }

    fn ensure_cpio_parent(&mut self, path: &str) -> Result<(), cpio::CpioError> {
        if self.mkdir_all(path, 0o755).is_ok() {
            return Ok(());
        }
        let id = self
            .lookup(path)
            .map_err(|_| cpio::CpioError::ExtractionFailed)?;
        let stat = self
            .stat(id)
            .map_err(|_| cpio::CpioError::ExtractionFailed)?;
        if stat.st_mode & file_mode::S_IFMT == file_mode::S_IFDIR {
            Ok(())
        } else {
            Err(cpio::CpioError::ExtractionFailed)
        }
    }

    /// Look up a normalized path, following symbolic links (up to 16 hops).
    ///
    /// # Errors
    /// Returns `-ENOENT`, `-ENOTDIR`, or `-ELOOP` if lookup fails.
    pub fn lookup(&self, normalized: &str) -> Result<InodeId, i64> {
        self.lookup_inner(normalized, true, 0)
    }

    /// Look up a normalized path without following a symbolic link on the final component.
    ///
    /// # Errors
    /// Returns `-ENOENT`, `-ENOTDIR`, or `-ELOOP` if lookup fails.
    pub fn lookup_nofollow(&self, normalized: &str) -> Result<InodeId, i64> {
        self.lookup_inner(normalized, false, 0)
    }

    fn lookup_inner(
        &self,
        normalized: &str,
        follow_final: bool,
        depth: usize,
    ) -> Result<InodeId, i64> {
        if depth > 16 {
            return Err(-errno::ELOOP);
        }
        let parts: Vec<&str> = normalized.split('/').filter(|s| !s.is_empty()).collect();
        let mut current = 1u64;
        let mut prefix = String::new();
        for (idx, part) in parts.iter().enumerate() {
            let next_id = self.lookup_child(current, part)?;
            let is_last = idx + 1 == parts.len();
            if let Some(Inode {
                kind: InodeKind::Symlink(target),
                ..
            }) = self.inodes.get(&next_id)
                && (!is_last || follow_final)
            {
                let base_dir = if prefix.is_empty() { "/" } else { &prefix };
                let mut resolved = normalize_path(base_dir, target);
                for rem in &parts[idx + 1..] {
                    if !resolved.ends_with('/') {
                        resolved.push('/');
                    }
                    resolved.push_str(rem);
                }
                let final_path = normalize_path("/", &resolved);
                return self.lookup_inner(&final_path, follow_final, depth + 1);
            }
            prefix.push('/');
            prefix.push_str(part);
            current = next_id;
        }
        Ok(current)
    }

    /// Read the target string of a symbolic link at `normalized`.
    ///
    /// # Errors
    /// Returns `-ENOENT`, `-ENOTDIR`, or `-EINVAL` (if not a symlink).
    pub fn readlink(&self, normalized: &str) -> Result<String, i64> {
        self.readlink_node(self.lookup_nofollow(normalized)?)
    }

    /// Look up a literal name in the directory identified by `dir`.
    ///
    /// # Errors
    /// Returns `-ENOENT` for a missing inode or entry, or `-ENOTDIR` for a
    /// non-directory parent.
    pub fn lookup_child(&self, dir: InodeId, name: &str) -> Result<InodeId, i64> {
        let InodeKind::Dir(entries) = &self.inodes.get(&dir).ok_or(-errno::ENOENT)?.kind else {
            return Err(-errno::ENOTDIR);
        };
        entries.get(name).copied().ok_or(-errno::ENOENT)
    }

    /// Return the vnode type of an inode.
    ///
    /// # Errors
    /// Returns `-ENOENT` if the inode does not exist.
    pub fn node_kind(&self, id: InodeId) -> Result<NodeKind, i64> {
        let inode = self.inodes.get(&id).ok_or(-errno::ENOENT)?;
        Ok(match inode.kind {
            InodeKind::Dir(_) => NodeKind::Directory,
            InodeKind::File(_) => NodeKind::Regular,
            InodeKind::Symlink(_) => NodeKind::Symlink,
            InodeKind::CharDev { .. } => NodeKind::Device,
            InodeKind::Socket => NodeKind::Socket,
            InodeKind::Fifo => NodeKind::Fifo,
        })
    }

    /// Read a symlink target by inode number.
    ///
    /// # Errors
    /// Returns `-ENOENT` for a missing inode or `-EINVAL` for a non-symlink.
    pub fn readlink_node(&self, id: InodeId) -> Result<String, i64> {
        let inode = self.inodes.get(&id).ok_or(-errno::ENOENT)?;
        match &inode.kind {
            InodeKind::Symlink(target) => Ok(target.clone()),
            _ => Err(-errno::EINVAL),
        }
    }

    /// Return the parent inode. The root inode is its own parent.
    ///
    /// # Errors
    /// Returns `-ENOENT` for an unknown inode.
    pub fn parent_node(&self, id: InodeId) -> Result<InodeId, i64> {
        Ok(self.inodes.get(&id).ok_or(-errno::ENOENT)?.parent)
    }

    /// Recover an inode's current absolute path within this filesystem.
    ///
    /// # Errors
    /// Returns `-ENOENT` if the inode has no live path to the root.
    pub fn node_path(&self, mut id: InodeId) -> Result<String, i64> {
        let mut names = Vec::new();
        while id != 1 {
            let parent = self.parent_node(id)?;
            let Some(Inode {
                kind: InodeKind::Dir(entries),
                ..
            }) = self.inodes.get(&parent)
            else {
                return Err(-errno::ENOENT);
            };
            let (name, _) = entries
                .iter()
                .find(|(_, child)| **child == id)
                .ok_or(-errno::ENOENT)?;
            names.push(name);
            id = parent;
        }
        let mut path = String::new();
        for name in names.into_iter().rev() {
            path.push('/');
            path.push_str(name);
        }
        if path.is_empty() {
            path.push('/');
        }
        Ok(path)
    }

    /// Rename/move an entry within this filesystem (`renameat` / `renameat2`).
    ///
    /// # Errors
    /// Returns `-ENOENT`, `-ENOTDIR`, or `-EINVAL`.
    pub fn rename(&mut self, old_norm: &str, new_norm: &str) -> Result<(), i64> {
        self.rename_with_flags(old_norm, new_norm, 0)
    }

    /// Rename with optional `RENAME_NOREPLACE`.
    ///
    /// # Errors
    /// Returns an errno for invalid flags or filesystem errors.
    pub fn rename_with_flags(
        &mut self,
        old_norm: &str,
        new_norm: &str,
        flags: u64,
    ) -> Result<(), i64> {
        validate_rename_flags(flags)?;
        let (old_parent_path, old_name) = split_parent(old_norm).ok_or(-errno::EINVAL)?;
        let (new_parent_path, new_name) = split_parent(new_norm).ok_or(-errno::EINVAL)?;
        let old_parent_id = self.lookup(old_parent_path)?;
        let new_parent_id = self.lookup(new_parent_path)?;
        let children = |id| match &self.inodes.get(&id).ok_or(-errno::ENOENT)?.kind {
            InodeKind::Dir(children) => Ok(children),
            _ => Err(-errno::ENOTDIR),
        };
        let moved_id = *children(old_parent_id)?
            .get(old_name)
            .ok_or(-errno::ENOENT)?;
        let replaced = children(new_parent_id)?.get(new_name).copied();
        if flags == 1 && replaced.is_some() {
            return Err(-errno::EEXIST);
        }
        if replaced == Some(moved_id) {
            return Ok(());
        }
        let moved = self.inodes.get(&moved_id).ok_or(-errno::ENOENT)?;
        let is_dir = matches!(moved.kind, InodeKind::Dir(_));
        if is_dir {
            let mut ancestor = new_parent_id;
            loop {
                if ancestor == moved_id {
                    return Err(-errno::EINVAL);
                }
                let parent = self.inodes.get(&ancestor).ok_or(-errno::ENOENT)?.parent;
                if parent == ancestor {
                    break;
                }
                ancestor = parent;
            }
        }
        if let Some(id) = replaced {
            let target = self.inodes.get(&id).ok_or(-errno::ENOENT)?;
            match (&moved.kind, &target.kind) {
                (InodeKind::Dir(_), InodeKind::Dir(entries)) if !entries.is_empty() => {
                    return Err(-errno::ENOTEMPTY);
                }
                (InodeKind::Dir(_), InodeKind::Dir(_)) => {}
                (InodeKind::Dir(_), _) => return Err(-errno::ENOTDIR),
                (_, InodeKind::Dir(_)) => return Err(-errno::EISDIR),
                _ => {}
            }
        }
        let new_name_owned = try_clone_name(new_name)?;
        if let InodeKind::Dir(entries) = &mut self
            .inodes
            .get_mut(&old_parent_id)
            .ok_or(-errno::ENOENT)?
            .kind
        {
            entries.remove(old_name);
        }
        if let InodeKind::Dir(entries) = &mut self
            .inodes
            .get_mut(&new_parent_id)
            .ok_or(-errno::ENOENT)?
            .kind
        {
            entries.insert(new_name_owned, moved_id);
        }
        self.inodes.get_mut(&moved_id).ok_or(-errno::ENOENT)?.parent = new_parent_id;
        if let Some(old_id) = replaced {
            let should_drop = if let Some(inode) = self.inodes.get_mut(&old_id) {
                inode.nlink = if matches!(inode.kind, InodeKind::Dir(_)) {
                    0
                } else {
                    inode.nlink.saturating_sub(1)
                };
                inode.nlink == 0 && inode.open_count == 0
            } else {
                false
            };
            if should_drop
                && let Some(removed) = self.inodes.remove(&old_id)
                && let InodeKind::File(data) = removed.kind
            {
                self.used_bytes = self.used_bytes.saturating_sub(data.len() as u64);
            }
        }
        Ok(())
    }

    /// Fetch immutable inode reference by ID.
    #[must_use]
    pub fn inode(&self, id: InodeId) -> Option<&Inode> {
        self.inodes.get(&id)
    }

    /// Increment open handle count for `id` (protects unlinked-but-open files).
    pub fn retain(&mut self, id: InodeId) {
        if let Some(inode) = self.inodes.get_mut(&id) {
            inode.open_count += 1;
        }
    }

    /// Decrement open handle count and free unlinked inode storage when count hits zero.
    pub fn release(&mut self, id: InodeId) {
        let should_remove = if let Some(inode) = self.inodes.get_mut(&id) {
            inode.open_count = inode.open_count.saturating_sub(1);
            inode.nlink == 0 && inode.open_count == 0
        } else {
            false
        };
        if should_remove
            && let Some(removed) = self.inodes.remove(&id)
            && let InodeKind::File(data) = removed.kind
        {
            self.used_bytes = self.used_bytes.saturating_sub(data.len() as u64);
        }
    }

    /// Create a single directory at `normalized`.
    ///
    /// # Errors
    /// Returns `-EEXIST`, `-ENOENT`, or `-ENOTDIR`.
    pub fn mkdir(&mut self, normalized: &str, perm: u32) -> Result<InodeId, i64> {
        let (parent_path, name) = split_parent(normalized).ok_or(-errno::EEXIST)?;
        let parent_id = self.lookup(parent_path)?;
        self.insert_child(
            parent_id,
            name,
            file_mode::S_IFDIR | (perm & 0o7777),
            2,
            InodeKind::Dir(BTreeMap::new()),
            false,
        )
    }

    /// Create a directory and any missing parent directories.
    ///
    /// # Errors
    /// Returns `-ENOTDIR` if an existing prefix component is not a directory.
    pub fn mkdir_all(&mut self, normalized: &str, perm: u32) -> Result<InodeId, i64> {
        let mut current = 1u64;
        for part in normalized.split('/').filter(|s| !s.is_empty()) {
            let existing = {
                let inode = self.inodes.get(&current).ok_or(-errno::ENOENT)?;
                let InodeKind::Dir(children) = &inode.kind else {
                    return Err(-errno::ENOTDIR);
                };
                children.get(part).copied()
            };
            current = if let Some(id) = existing {
                if !matches!(
                    self.inodes.get(&id).map(|i| &i.kind),
                    Some(InodeKind::Dir(_))
                ) {
                    return Err(-errno::ENOTDIR);
                }
                id
            } else {
                self.insert_child(
                    current,
                    part,
                    file_mode::S_IFDIR | (perm & 0o7777),
                    2,
                    InodeKind::Dir(BTreeMap::new()),
                    false,
                )?
            };
        }
        Ok(current)
    }

    /// Create an unlinked RAM file with one open reference.
    ///
    /// # Errors
    /// Returns `-ENOSPC` if this filesystem cannot allocate another inode.
    pub fn create_anonymous_file(&mut self) -> Result<InodeId, i64> {
        if self.inodes.len() >= MAX_MEMFS_INODES {
            return Err(-errno::ENOSPC);
        }
        let id = self.next_ino;
        self.next_ino = id.checked_add(1).ok_or(-errno::ENOSPC)?;
        self.inodes.insert(
            id,
            Inode {
                id,
                parent: 1,
                mode: file_mode::S_IFREG | 0o600,
                uid: 0,
                gid: 0,
                nlink: 0,
                open_count: 1,
                times: [Timespec::default(); 3],
                kind: InodeKind::File(Cow::Owned(Vec::new())),
            },
        );
        Ok(id)
    }

    /// Create a regular file at `normalized`.
    ///
    /// # Errors
    /// Returns `-EEXIST`, `-ENOENT`, or `-ENOTDIR`.
    pub fn create_file(
        &mut self,
        normalized: &str,
        perm: u32,
        replace: bool,
    ) -> Result<InodeId, i64> {
        let (parent_path, name) = split_parent(normalized).ok_or(-errno::EISDIR)?;
        let parent_id = self.lookup(parent_path)?;
        self.insert_child(
            parent_id,
            name,
            file_mode::S_IFREG | (perm & 0o7777),
            1,
            InodeKind::File(Cow::Owned(Vec::new())),
            replace,
        )
    }

    /// Create a character device node at `normalized`.
    ///
    /// # Errors
    /// Returns `-EEXIST`, `-ENOENT`, or `-ENOTDIR`.
    pub fn create_char_dev(
        &mut self,
        normalized: &str,
        perm: u32,
        major: u32,
        minor: u32,
    ) -> Result<InodeId, i64> {
        let (parent_path, name) = split_parent(normalized).ok_or(-errno::EEXIST)?;
        let parent_id = self.lookup(parent_path)?;
        self.insert_child(
            parent_id,
            name,
            file_mode::S_IFCHR | (perm & 0o7777),
            1,
            InodeKind::CharDev { major, minor },
            true,
        )
    }

    /// Create a symlink at `normalized`.
    ///
    /// # Errors
    /// Returns `-EEXIST`, `-ENOENT`, or `-ENOTDIR`.
    pub fn create_symlink(&mut self, normalized: &str, target: &str) -> Result<InodeId, i64> {
        let (parent_path, name) = split_parent(normalized).ok_or(-errno::EEXIST)?;
        let parent_id = self.lookup(parent_path)?;
        let target_owned = try_clone_str(target)?;
        self.insert_child(
            parent_id,
            name,
            file_mode::S_IFLNK | 0o777,
            1,
            InodeKind::Symlink(target_owned),
            true,
        )
    }

    /// Create a Unix domain socket placeholder node at `normalized`.
    ///
    /// # Errors
    /// Returns `-EADDRINUSE` / `-EEXIST`, `-ENOENT`, or `-ENOTDIR`.
    pub fn create_socket(&mut self, normalized: &str, perm: u32) -> Result<InodeId, i64> {
        let (parent_path, name) = split_parent(normalized).ok_or(-errno::EINVAL)?;
        let parent_id = self.lookup(parent_path)?;
        self.insert_child(
            parent_id,
            name,
            file_mode::S_IFSOCK | (perm & 0o7777),
            1,
            InodeKind::Socket,
            false,
        )
    }

    /// Create a named pipe (FIFO) at `normalized`.
    ///
    /// # Errors
    /// Returns `-EEXIST`, `-ENOENT`, or `-ENOTDIR`.
    pub fn create_fifo(&mut self, normalized: &str, perm: u32) -> Result<InodeId, i64> {
        let (parent_path, name) = split_parent(normalized).ok_or(-errno::EINVAL)?;
        let parent_id = self.lookup(parent_path)?;
        self.insert_child(
            parent_id,
            name,
            file_mode::S_IFIFO | (perm & 0o7777),
            1,
            InodeKind::Fifo,
            false,
        )
    }

    /// Create a hard link at `new_norm` referencing the inode at `old_norm`.
    ///
    /// # Errors
    /// Returns `-ENOENT`, `-EEXIST`, `-EPERM` (if target is a directory), or `-ENOTDIR`.
    pub fn link(
        &mut self,
        old_norm: &str,
        new_norm: &str,
        follow_symlinks: bool,
    ) -> Result<InodeId, i64> {
        let target_id = if follow_symlinks {
            self.lookup(old_norm)?
        } else {
            self.lookup_nofollow(old_norm)?
        };
        self.link_inode(target_id, new_norm)
    }

    /// Apply an inode timestamp update, preserving omitted fields.
    ///
    /// # Errors
    /// Returns `-ENOENT` for a missing inode or `-EINVAL` for invalid nanoseconds.
    pub fn set_times(
        &mut self,
        id: InodeId,
        accessed: Option<Timespec>,
        modified: Option<Timespec>,
        now: Timespec,
    ) -> Result<(), i64> {
        let node = self.inodes.get_mut(&id).ok_or(-errno::ENOENT)?;
        if accessed.is_none() && modified.is_none() {
            return Ok(());
        }
        let stamps = [
            accessed.unwrap_or(node.times[0]),
            modified.unwrap_or(node.times[1]),
            now,
        ];
        if stamps
            .iter()
            .any(|t| !(0..1_000_000_000).contains(&t.tv_nsec))
        {
            return Err(-errno::EINVAL);
        }
        node.times = stamps;
        Ok(())
    }

    /// Link an inode already resolved by the mount namespace.
    ///
    /// # Errors
    /// Returns the same errors as [`Self::link`].
    pub fn link_inode(&mut self, target_id: InodeId, new_norm: &str) -> Result<InodeId, i64> {
        let target = self.inodes.get(&target_id).ok_or(-errno::ENOENT)?;
        if matches!(target.kind, InodeKind::Dir(_)) {
            return Err(-errno::EPERM);
        }
        let (parent_path, name) = split_parent(new_norm).ok_or(-errno::EEXIST)?;
        let parent_id = self.lookup(parent_path)?;
        let parent = self.inodes.get(&parent_id).ok_or(-errno::ENOENT)?;
        let InodeKind::Dir(entries) = &parent.kind else {
            return Err(-errno::ENOTDIR);
        };
        if entries.contains_key(name) {
            return Err(-errno::EEXIST);
        }
        let name_owned = try_clone_name(name)?;
        if let Some(InodeKind::Dir(entries)) = self.inodes.get_mut(&parent_id).map(|p| &mut p.kind)
        {
            entries.insert(name_owned, target_id);
        }
        if let Some(target) = self.inodes.get_mut(&target_id) {
            target.nlink = target.nlink.saturating_add(1);
        }
        Ok(target_id)
    }

    /// Unlink a file, socket, symlink, or empty directory (`rmdir = true`).
    ///
    /// # Errors
    /// Returns `-ENOENT`, `-EISDIR`, `-ENOTDIR`, or `-ENOTEMPTY`.
    pub fn unlink(&mut self, normalized: &str, rmdir: bool) -> Result<(), i64> {
        let (parent_path, name) = split_parent(normalized).ok_or(-errno::EBUSY)?;
        let parent_id = self.lookup(parent_path)?;
        let child_id = {
            let parent = self.inodes.get(&parent_id).ok_or(-errno::ENOENT)?;
            let InodeKind::Dir(children) = &parent.kind else {
                return Err(-errno::ENOTDIR);
            };
            *children.get(name).ok_or(-errno::ENOENT)?
        };
        let child = self.inodes.get(&child_id).ok_or(-errno::ENOENT)?;
        match &child.kind {
            InodeKind::Dir(entries) => {
                if !rmdir {
                    return Err(-errno::EISDIR);
                }
                if !entries.is_empty() {
                    return Err(-errno::ENOTEMPTY);
                }
            }
            _ if rmdir => return Err(-errno::ENOTDIR),
            _ => {}
        }
        if let Some(InodeKind::Dir(children)) = self.inodes.get_mut(&parent_id).map(|i| &mut i.kind)
        {
            children.remove(name);
        }
        let remove_now = if let Some(inode) = self.inodes.get_mut(&child_id) {
            inode.nlink = inode.nlink.saturating_sub(1);
            inode.nlink == 0 && inode.open_count == 0
        } else {
            false
        };
        if remove_now
            && let Some(removed) = self.inodes.remove(&child_id)
            && let InodeKind::File(data) = removed.kind
        {
            self.used_bytes = self.used_bytes.saturating_sub(data.len() as u64);
        }
        Ok(())
    }

    /// Read bytes from a regular file starting at `offset`.
    ///
    /// # Errors
    /// Returns `-EBADF` or `-EISDIR` if `id` is not a regular file.
    pub fn read_at(&self, id: InodeId, offset: usize, dst: &mut [u8]) -> Result<usize, i64> {
        let inode = self.inodes.get(&id).ok_or(-errno::EBADF)?;
        let InodeKind::File(data) = &inode.kind else {
            return Err(-errno::EISDIR);
        };
        if offset >= data.len() {
            return Ok(0);
        }
        let count = dst.len().min(data.len() - offset);
        dst[..count].copy_from_slice(&data[offset..offset + count]);
        Ok(count)
    }

    /// Write bytes into a regular file starting at `offset`, enforcing `max_bytes` if set.
    ///
    /// # Errors
    /// Returns `-EBADF`, `-EISDIR`, or `-ENOSPC`.
    pub fn write_at(&mut self, id: InodeId, offset: usize, src: &[u8]) -> Result<usize, i64> {
        let new_end = offset.checked_add(src.len()).ok_or(-errno::ENOSPC)?;
        let old_len = match &self.inodes.get(&id).ok_or(-errno::EBADF)?.kind {
            InodeKind::File(data) => data.len(),
            _ => return Err(-errno::EISDIR),
        };
        let growth = new_end.saturating_sub(old_len) as u64;
        if let Some(limit) = self.max_bytes
            && self.used_bytes.saturating_add(growth) > limit
        {
            return Err(-errno::ENOSPC);
        }
        let inode = self.inodes.get_mut(&id).ok_or(-errno::EBADF)?;
        let InodeKind::File(data) = &mut inode.kind else {
            return Err(-errno::EISDIR);
        };
        if !src.is_empty() || new_end > old_len {
            resize_payload(data, new_end.max(old_len))?;
            if let Cow::Owned(bytes) = data {
                bytes[offset..new_end].copy_from_slice(src);
            }
            self.used_bytes = self.used_bytes.saturating_add(growth);
        }
        Ok(src.len())
    }

    /// Resize a regular file to `new_len` bytes.
    ///
    /// # Errors
    /// Returns `-EBADF`, `-EISDIR`, or `-ENOSPC`.
    pub fn truncate(&mut self, id: InodeId, new_len: usize) -> Result<(), i64> {
        let old_len = match &self.inodes.get(&id).ok_or(-errno::EBADF)?.kind {
            InodeKind::File(data) => data.len(),
            _ => return Err(-errno::EISDIR),
        };
        let growth = new_len.saturating_sub(old_len) as u64;
        if self
            .max_bytes
            .is_some_and(|limit| self.used_bytes.saturating_add(growth) > limit)
        {
            return Err(-errno::ENOSPC);
        }
        if let Some(InodeKind::File(data)) = self.inodes.get_mut(&id).map(|i| &mut i.kind) {
            match data {
                Cow::Borrowed(bytes) if new_len <= old_len => *bytes = &bytes[..new_len],
                _ => resize_payload(data, new_len)?,
            }
        }
        self.used_bytes = self
            .used_bytes
            .saturating_add(growth)
            .saturating_sub(old_len.saturating_sub(new_len) as u64);
        Ok(())
    }

    /// Zeroes `[offset, offset + len)` inside a regular file without changing its size
    /// (`fallocate(FALLOC_FL_PUNCH_HOLE | FALLOC_FL_KEEP_SIZE)`, #540).
    ///
    /// # Errors
    /// Returns `-EBADF` for a missing inode, `-EISDIR` for a non-file inode, or `-ENOSPC` if
    /// copying a borrowed boot-archive payload runs out of memory.
    pub fn punch_hole(&mut self, id: InodeId, offset: usize, len: usize) -> Result<(), i64> {
        let Some(inode) = self.inodes.get_mut(&id) else {
            return Err(-errno::EBADF);
        };
        let InodeKind::File(data) = &mut inode.kind else {
            return Err(-errno::EISDIR);
        };
        let current_len = data.len();
        let end = offset.saturating_add(len).min(current_len);
        if offset < end && data[offset..end].iter().any(|&byte| byte != 0) {
            resize_payload(data, current_len)?;
            if let Cow::Owned(bytes) = data {
                bytes[offset..end].fill(0);
            }
        }
        Ok(())
    }

    /// Assign ownership to a newly created inode before it becomes visible to other callers.
    pub fn set_created_owner(&mut self, id: InodeId, uid: u32, gid: u32) {
        if let Some(inode) = self.inodes.get_mut(&id) {
            inode.uid = uid;
            inode.gid = gid;
        }
    }

    /// Change an inode's owner and group, respecting the caller's credentials.
    ///
    /// # Errors
    /// Returns `-ENOENT` for a missing inode or `-EPERM` for an unauthorized change.
    pub fn chown(
        &mut self,
        id: InodeId,
        uid: u32,
        gid: u32,
        cred: &crate::cred::Credentials,
    ) -> Result<(), i64> {
        use crate::cred::ID_UNCHANGED;

        let inode = self.inodes.get_mut(&id).ok_or(-errno::ENOENT)?;
        if !cred.may_chown(inode.uid, inode.gid, uid, gid) {
            return Err(-errno::EPERM);
        }
        if uid != ID_UNCHANGED {
            inode.uid = uid;
        }
        if gid != ID_UNCHANGED {
            inode.gid = gid;
        }
        if matches!(inode.kind, InodeKind::File(_)) {
            inode.mode &= !0o6000;
        }
        Ok(())
    }

    /// Update permission bits on an inode (`fchmod`/`fchmodat`).
    ///
    /// # Errors
    /// Returns `-ENOENT` for a missing inode or `-EPERM` for an unauthorized caller.
    pub fn chmod(
        &mut self,
        id: InodeId,
        perm: u32,
        cred: &crate::cred::Credentials,
    ) -> Result<(), i64> {
        let inode = self.inodes.get_mut(&id).ok_or(-errno::ENOENT)?;
        if !cred.may_chmod(inode.uid) {
            return Err(-errno::EPERM);
        }
        inode.mode = (inode.mode & file_mode::S_IFMT) | (perm & 0o7777);
        Ok(())
    }

    /// Return Linux `stat` metadata for `id`.
    ///
    /// # Errors
    /// Returns `-ENOENT` if `id` does not exist.
    pub fn stat(&self, id: InodeId) -> Result<Stat, i64> {
        let inode = self.inodes.get(&id).ok_or(-errno::ENOENT)?;
        Ok(inode.to_stat(self.dev))
    }

    /// List entries of directory `id` (including `.` and `..`).
    ///
    /// # Errors
    /// Returns `-ENOTDIR` or `-ENOENT`.
    pub fn readdir(&self, id: InodeId) -> Result<Vec<DirEntry>, i64> {
        let inode = self.inodes.get(&id).ok_or(-errno::ENOENT)?;
        let InodeKind::Dir(children) = &inode.kind else {
            return Err(-errno::ENOTDIR);
        };
        let mut out = Vec::new();
        out.try_reserve(children.len() + 2)
            .map_err(|_| -errno::ENOMEM)?;
        out.push(DirEntry {
            ino: id,
            name: String::from("."),
            kind: d_type::DT_DIR,
        });
        out.push(DirEntry {
            ino: 1,
            name: String::from(".."),
            kind: d_type::DT_DIR,
        });
        for (name, &child_id) in children {
            if let Some(child) = self.inodes.get(&child_id) {
                out.push(DirEntry {
                    ino: child_id,
                    name: try_clone_str(name)?,
                    kind: child.dirent_type(),
                });
            }
        }
        Ok(out)
    }

    /// Return `statfs` filesystem statistics (reports bounded capacity for `/run` tmpfs).
    #[must_use]
    pub fn statfs(&self) -> StatFs {
        let bsize = PAGE_SIZE as u64;
        let blocks = self.max_bytes.unwrap_or(0) / bsize;
        let used_blocks = self.used_bytes.div_ceil(bsize);
        let free_blocks = blocks.saturating_sub(used_blocks);
        StatFs {
            f_type: self.fs_magic,
            f_bsize: bsize,
            f_blocks: blocks,
            f_bfree: free_blocks,
            f_bavail: free_blocks,
            f_files: 65_536,
            f_ffree: 65_536u64.saturating_sub(self.inodes.len() as u64),
            f_namelen: 255,
            f_frsize: bsize,
            ..StatFs::default()
        }
    }

    fn insert_child(
        &mut self,
        parent_id: InodeId,
        name: &str,
        mode: u32,
        nlink: u32,
        kind: InodeKind,
        replace: bool,
    ) -> Result<InodeId, i64> {
        let existing = {
            let parent = self.inodes.get(&parent_id).ok_or(-errno::ENOENT)?;
            let InodeKind::Dir(children) = &parent.kind else {
                return Err(-errno::ENOTDIR);
            };
            children.get(name).copied()
        };
        if existing.is_none() && self.inodes.len() >= MAX_MEMFS_INODES {
            return Err(-errno::ENOSPC);
        }
        let name_owned = try_clone_name(name)?;
        if let Some(old_id) = existing {
            if !replace {
                return Err(-errno::EEXIST);
            }
            let remove = if let Some(old) = self.inodes.get_mut(&old_id) {
                old.nlink = if matches!(old.kind, InodeKind::Dir(_)) {
                    0
                } else {
                    old.nlink.saturating_sub(1)
                };
                old.nlink == 0 && old.open_count == 0
            } else {
                false
            };
            if remove
                && let Some(removed) = self.inodes.remove(&old_id)
                && let InodeKind::File(data) = removed.kind
            {
                self.used_bytes = self.used_bytes.saturating_sub(data.len() as u64);
            }
        }
        let id = self.next_ino;
        self.next_ino += 1;
        self.inodes.insert(
            id,
            Inode {
                id,
                parent: parent_id,
                mode,
                uid: 0,
                gid: 0,
                nlink,
                open_count: 0,
                times: [Timespec::default(); 3],
                kind,
            },
        );
        if let Some(InodeKind::Dir(children)) = self.inodes.get_mut(&parent_id).map(|i| &mut i.kind)
        {
            children.insert(name_owned, id);
        }
        Ok(id)
    }
}

/// Parse the `size=` option of a tmpfs mount (`k`/`m` suffixes) using checked arithmetic.
///
/// Returns `None` when no `size=` option is present. Malformed or overflowing values and values
/// above `max_bytes` are clamped to `max_bytes`, so a caller can never exceed the mount policy.
#[must_use]
pub fn parse_tmpfs_size(options: &str, max_bytes: u64) -> Option<u64> {
    let val = options.split(',').find_map(|p| p.strip_prefix("size="))?;
    let (digits, mult) = if let Some(n) = val.strip_suffix(['m', 'M']) {
        (n, 1024 * 1024)
    } else if let Some(n) = val.strip_suffix(['k', 'K']) {
        (n, 1024)
    } else {
        (val, 1)
    };
    let bytes = digits
        .parse::<u64>()
        .ok()
        .and_then(|n| n.checked_mul(mult))
        .unwrap_or(max_bytes);
    Some(bytes.min(max_bytes))
}

/// Check the supported renameat2 flags.
///
/// # Errors
/// Returns `-EINVAL` for unsupported flags.
pub const fn validate_rename_flags(flags: u64) -> Result<(), i64> {
    if flags & !1 != 0 {
        Err(-errno::EINVAL)
    } else {
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn tmpfs_size_is_clamped_and_checked() {
        const MAX: u64 = 64 << 20;
        assert_eq!(parse_tmpfs_size("mode=755", MAX), None);
        assert_eq!(parse_tmpfs_size("size=1m", MAX), Some(1 << 20));
        assert_eq!(parse_tmpfs_size("a,size=4K", MAX), Some(4096));
        assert_eq!(parse_tmpfs_size("size=1048576", MAX), Some(1 << 20));
        assert_eq!(parse_tmpfs_size("size=999999999m", MAX), Some(MAX));
        assert_eq!(
            parse_tmpfs_size("size=18446744073709551615m", MAX),
            Some(MAX)
        );
        assert_eq!(parse_tmpfs_size("size=junk", MAX), Some(MAX));
    }

    use super::*;

    #[test]
    fn normalizes_paths_and_handles_parent_traversal() {
        assert_eq!(normalize_path("/etc/hatos", "../hosts"), "/etc/hosts");
        assert_eq!(
            normalize_path("/", "/bin//./hatos-shell/"),
            "/bin/hatos-shell"
        );
        assert_eq!(normalize_path("/a/b", "../../.."), "/");
    }

    #[test]
    fn bounded_tmpfs_enforces_capacity_and_unlinked_open_lifetime() {
        let mut fs = MemFs::new(2, 0x0102_1994, Some(8192));
        let ino = fs.create_file("/buf", 0o600, false).unwrap();
        fs.retain(ino);
        assert_eq!(fs.write_at(ino, 0, &[0xaa; 4096]), Ok(4096));
        assert_eq!(fs.write_at(ino, 4096, &[0xbb; 4097]), Err(-errno::ENOSPC));

        let stats = fs.statfs();
        assert_eq!(stats.f_blocks, 2);
        assert_eq!(stats.f_bfree, 1);

        // Unlinking while open preserves data until released.
        fs.unlink("/buf", false).unwrap();
        assert_eq!(fs.lookup("/buf"), Err(-errno::ENOENT));
        let mut out = [0u8; 4];
        assert_eq!(fs.read_at(ino, 0, &mut out), Ok(4));
        assert_eq!(out, [0xaa; 4]);

        fs.release(ino);
        assert_eq!(fs.statfs().f_bfree, 2);
    }

    #[test]
    fn allocation_failure_does_not_change_file_or_accounting() {
        let mut fs = MemFs::new(1, 0, None);
        let id = fs.create_file("/f", 0o600, false).unwrap();
        assert_eq!(fs.truncate(id, usize::MAX), Err(-errno::ENOSPC));
        assert_eq!(fs.write_at(id, usize::MAX - 1, &[1]), Err(-errno::ENOSPC));
        assert!(matches!(&fs.inode(id).unwrap().kind, InodeKind::File(data) if data.is_empty()));
    }

    #[test]
    fn rename_validates_before_mutating_and_releases_replacements() {
        let mut fs = MemFs::new(1, 0, None);
        fs.mkdir("/a", 0o755).unwrap();
        fs.mkdir("/a/child", 0o755).unwrap();
        fs.mkdir("/target", 0o755).unwrap();
        fs.create_file("/target/file", 0o600, false).unwrap();
        fs.create_file("/file", 0o600, false).unwrap();
        assert_eq!(fs.rename("/a", "/a/child/moved"), Err(-errno::EINVAL));
        assert_eq!(fs.rename("/a", "/target"), Err(-errno::ENOTEMPTY));
        assert_eq!(fs.rename("/a", "/file"), Err(-errno::ENOTDIR));
        assert_eq!(fs.rename("/file", "/a"), Err(-errno::EISDIR));
        assert_eq!(fs.rename_with_flags("/file", "/a", 1), Err(-errno::EEXIST));
        assert_eq!(
            fs.rename_with_flags("/file", "/new", 2),
            Err(-errno::EINVAL)
        );
        assert!(fs.lookup("/a/child").is_ok());
        assert!(fs.lookup("/target/file").is_ok());
        assert!(fs.lookup("/file").is_ok());
        fs.mkdir("/empty", 0o755).unwrap();
        let old = fs.lookup("/empty").unwrap();
        fs.rename("/a", "/empty").unwrap();
        assert!(fs.inode(old).is_none());
        assert!(fs.lookup("/empty/child").is_ok());
        fs.create_symlink("/alias", "/empty/child").unwrap();
        assert_eq!(fs.rename("/empty", "/alias/moved"), Err(-errno::EINVAL));
        fs.mkdir("/other", 0o755).unwrap();
        fs.rename("/empty/child", "/other/child").unwrap();
        assert_eq!(
            fs.rename("/other", "/other/child/moved"),
            Err(-errno::EINVAL)
        );
        assert!(fs.lookup("/other/child").is_ok());
        assert_eq!(fs.rename("/missing", "/missing"), Err(-errno::ENOENT));
    }

    #[test]
    fn resolves_relative_and_absolute_symlinks_and_detects_loops() {
        let mut fs = MemFs::new(1, 0x0102_1994, None);
        fs.mkdir("/bin", 0o755).unwrap();
        let target = fs.create_file("/bin/coreutils", 0o755, false).unwrap();
        fs.create_symlink("/bin/uname", "coreutils").unwrap();
        assert_eq!(fs.lookup("/bin/uname"), Ok(target));
        assert_eq!(fs.readlink("/bin/uname"), Ok(String::from("coreutils")));

        fs.create_symlink("/bin/a", "b").unwrap();
        fs.create_symlink("/bin/b", "a").unwrap();
        assert_eq!(fs.lookup("/bin/a"), Err(-errno::ELOOP));

        fs.rename("/bin/uname", "/bin/cat").unwrap();
        assert_eq!(fs.lookup("/bin/uname"), Err(-errno::ENOENT));
        assert_eq!(fs.lookup("/bin/cat"), Ok(target));
    }
}

/// Flags shared by an open file description. Open-time flags cannot be changed
/// by descriptor operations.
pub struct OpenFlags(u32);

impl OpenFlags {
    #[must_use]
    pub const fn new(flags: u32) -> Self {
        Self(flags)
    }

    #[must_use]
    pub const fn get(&self) -> u32 {
        self.0
    }

    /// Apply the flags mutable by `F_SETFL`.
    pub const fn set_status_flags(&mut self, requested: u32) {
        const MUTABLE: u32 = 0o2000 | 0o4000 | 0o20000 | 0o200_000 | 0o1_000_000;
        self.0 = (self.0 & !MUTABLE) | (requested & MUTABLE);
    }

    /// Validate this open description for `fchmod`.
    ///
    /// # Errors
    /// Returns `-EBADF` for a path-only descriptor.
    pub const fn fchmod_open_target(&self) -> Result<(), i64> {
        if self.0 & crate::abi::open_flags::O_PATH == 0 {
            Ok(())
        } else {
            Err(-errno::EBADF)
        }
    }
}

#[cfg(test)]
mod fchmod_fd_tests {
    use super::*;
    #[test]
    fn chmod_checks_inode_owner_and_preserves_mode_on_failure() {
        let mut fs = MemFs::new(1, 0, None);
        let id = fs.create_file("/f", 0o600, false).unwrap();
        let mut cred = crate::cred::Credentials::root();
        cred.euid = 42;
        cred.fsuid = 42;
        cred.caps_effective = 0;
        assert_eq!(fs.chmod(id, 0o755, &cred), Err(-errno::EPERM));
        assert_eq!(fs.stat(id).unwrap().st_mode & 0o777, 0o600);
        cred.caps_effective = crate::cred::CAP_FOWNER;
        assert_eq!(fs.chmod(id, 0o755, &cred), Ok(()));
        assert_eq!(fs.stat(id).unwrap().st_mode & 0o777, 0o755);
        assert_eq!(fs.chmod(u64::MAX, 0, &cred), Err(-errno::ENOENT));
    }
}

#[cfg(test)]
mod status_flag_tests {
    use super::*;
    #[test]
    fn creator_owns_new_inodes_for_chmod() {
        let mut fs = MemFs::new(1, 0, None);
        let file = fs.create_file("/file", 0o600, false).unwrap();
        let dir = fs.mkdir("/dir", 0o700).unwrap();
        let mut creator = crate::cred::Credentials::root();
        creator.euid = 1000;
        creator.fsuid = 1000;
        creator.egid = 1001;
        creator.fsgid = 1001;
        creator.caps_effective = 0;
        for ino in [file, dir] {
            fs.set_created_owner(ino, creator.euid, creator.egid);
            assert_eq!(fs.stat(ino).unwrap().st_uid, 1000);
            assert_eq!(fs.stat(ino).unwrap().st_gid, 1001);
            assert_eq!(fs.chmod(ino, 0o755, &creator), Ok(()));
            let mut stranger = creator;
            stranger.euid = 2000;
            stranger.fsuid = 2000;
            assert_eq!(
                fs.chmod(ino, 0o700, &stranger),
                Err(-crate::abi::errno::EPERM)
            );
            assert_eq!(
                fs.chmod(ino, 0o700, &crate::cred::Credentials::root()),
                Ok(())
            );
            stranger.caps_effective = crate::cred::CAP_FOWNER;
            assert_eq!(fs.chmod(ino, 0o755, &stranger), Ok(()));
        }
    }

    #[test]
    fn path_flag_survives_setfl() {
        let path = crate::abi::open_flags::O_PATH;
        let nonblock = crate::abi::open_flags::O_NONBLOCK;
        let mut path_flags = OpenFlags::new(path);
        path_flags.set_status_flags(0);
        assert_eq!(path_flags.get() & path, path);
        assert_eq!(path_flags.fchmod_open_target(), Err(-errno::EBADF));

        let mut ordinary = OpenFlags::new(0);
        ordinary.set_status_flags(nonblock | path);
        assert_eq!(ordinary.get(), nonblock);
        assert_eq!(ordinary.fchmod_open_target(), Ok(()));
    }

    #[test]
    fn linked_timestamps_preserve_omitted_fields_and_reject_invalid_pairs() {
        let mut fs = MemFs::new(1, 0x0102_1994, None);
        let id = fs.create_file("/a", 0o644, true).unwrap();
        assert_eq!(fs.link_inode(999, "/b"), Err(-errno::ENOENT));
        fs.link_inode(id, "/b").unwrap();
        let alias = fs.lookup("/b").unwrap();
        let first = Timespec {
            tv_sec: -5,
            tv_nsec: 77,
        };
        let last = Timespec {
            tv_sec: 100,
            tv_nsec: 999_999_999,
        };
        fs.set_times(id, Some(first), None, first).unwrap();
        fs.set_times(alias, None, Some(last), last).unwrap();
        let invalid = Timespec {
            tv_sec: 1,
            tv_nsec: 1_000_000_000,
        };
        assert_eq!(
            fs.set_times(alias, Some(last), Some(invalid), first),
            Err(-errno::EINVAL)
        );
        fs.set_times(id, None, None, first).unwrap();
        let stat = fs.stat(id).unwrap();
        assert_eq!((stat.st_atime, stat.st_atime_nsec), (-5, 77));
        assert_eq!((stat.st_mtime, stat.st_mtime_nsec), (100, 999_999_999));
        assert_eq!((stat.st_ctime, stat.st_ctime_nsec), (100, 999_999_999));
    }

    #[test]
    fn hard_link_and_fifo_work_with_nlink_and_symlink_follow() {
        let mut fs = MemFs::new(1, 0x0102_1994, Some(4 * 1024 * 1024));
        fs.mkdir("/dir", 0o755).unwrap();
        let id = fs.create_file("/dir/a", 0o644, true).unwrap();
        fs.write_at(id, 0, b"hello").unwrap();
        fs.create_symlink("/dir/sym", "/dir/a").unwrap();

        // Directory hard links are rejected with EPERM.
        assert_eq!(fs.link("/dir", "/dir/dirlink", false), Err(-errno::EPERM));

        // Link following symlink links directly to `/dir/a`.
        let linked = fs.link("/dir/sym", "/dir/b", true).unwrap();
        assert_eq!(linked, id);
        assert_eq!(fs.stat(id).unwrap().st_nlink, 2);

        fs.unlink("/dir/a", false).unwrap();
        assert_eq!(fs.stat(id).unwrap().st_nlink, 1);
        let mut buf = [0u8; 5];
        assert_eq!(fs.read_at(id, 0, &mut buf), Ok(5));
        assert_eq!(&buf, b"hello");

        let fifo = fs.create_fifo("/dir/pipe", 0o600).unwrap();
        assert_eq!(
            fs.stat(fifo).unwrap().st_mode & file_mode::S_IFMT,
            file_mode::S_IFIFO
        );
    }

    #[test]
    fn replacing_one_name_preserves_other_hard_links() {
        let mut fs = MemFs::new(1, 0x0102_1994, None);
        let id = fs.create_file("/original", 0o644, true).unwrap();
        fs.write_at(id, 0, b"hello").unwrap();
        fs.link("/original", "/alias", false).unwrap();
        fs.create_file("/source", 0o644, true).unwrap();
        fs.rename("/source", "/original").unwrap();
        assert_eq!(fs.stat(id).unwrap().st_nlink, 1);
        assert_eq!(fs.lookup("/alias"), Ok(id));
        let mut buf = [0; 5];
        assert_eq!(fs.read_at(id, 0, &mut buf), Ok(5));
        assert_eq!(&buf, b"hello");
        fs.link("/alias", "/other", false).unwrap();
        fs.create_file("/other", 0o644, true).unwrap();
        assert_eq!(fs.stat(id).unwrap().st_nlink, 1);
        assert_eq!(fs.lookup("/alias"), Ok(id));
    }

    #[test]
    fn memfs_rejects_oversized_names_with_enametoolong() {
        let mut fs = MemFs::new(1, 0x0102_1994, Some(4 * 1024 * 1024));
        let too_long = alloc::format!("/{}", "a".repeat(256));
        assert_eq!(
            fs.create_file(&too_long, 0o644, false),
            Err(-errno::ENAMETOOLONG)
        );
        assert_eq!(fs.mkdir(&too_long, 0o755), Err(-errno::ENAMETOOLONG));
        assert_eq!(try_clone_str("ok").as_deref(), Ok("ok"));
    }

    #[test]
    fn memfs_punch_hole_zeroes_range_and_preserves_size() {
        let mut fs = MemFs::new(1, 0x0102_1994, None);
        let id = fs.create_file("/data", 0o644, true).unwrap();
        fs.write_at(id, 0, b"abcdefghij").unwrap();
        assert_eq!(fs.punch_hole(id, 2, 5), Ok(()));
        assert_eq!(fs.stat(id).unwrap().st_size, 10);
        let mut buf = [0_u8; 10];
        assert_eq!(fs.read_at(id, 0, &mut buf), Ok(10));
        assert_eq!(&buf, b"ab\0\0\0\0\0hij");
        // Punching past EOF is a no-op and does not extend the file.
        assert_eq!(fs.punch_hole(id, 8, 100), Ok(()));
        assert_eq!(fs.stat(id).unwrap().st_size, 10);
        assert_eq!(fs.read_at(id, 0, &mut buf), Ok(10));
        assert_eq!(&buf, b"ab\0\0\0\0\0h\0\0");
        assert_eq!(fs.punch_hole(id, 100, 10), Ok(()));
        assert_eq!(fs.stat(id).unwrap().st_size, 10);
    }
}
