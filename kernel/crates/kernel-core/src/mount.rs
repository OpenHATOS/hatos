//! Mount namespace topology and vnode-based path traversal.
//!
//! Callers serialize updates and keep references to mounts held by tasks or open
//! files. Backends supply vnode lookup and names through `FsQuery`.

extern crate alloc;

use alloc::{
    collections::{BTreeMap, BTreeSet, VecDeque},
    string::{String, ToString},
    vec::Vec,
};
use core::fmt::Write;

use crate::{
    abi::{errno, mount_flags},
    vfs::{InodeId, MemFs},
};

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct FsId(pub u32);

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct MountId(pub u32);

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub enum VnodeKey {
    Ino(u64),
    Path(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Loc {
    pub mount: MountId,
    pub vnode: VnodeKey,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NodeKind {
    Directory,
    Regular,
    Symlink,
    Device,
    Socket,
    Fifo,
}

/// Per-mount restrictions. Filesystem-wide options are stored separately.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct MountFlags(u64);

impl MountFlags {
    const MASK: u64 = mount_flags::MS_RDONLY
        | mount_flags::MS_NOSUID
        | mount_flags::MS_NODEV
        | mount_flags::MS_NOEXEC
        | mount_flags::MS_NOATIME;

    #[must_use]
    pub const fn from_bits(bits: u64) -> Self {
        Self(bits & Self::MASK)
    }

    #[must_use]
    pub const fn bits(self) -> u64 {
        self.0
    }

    fn options(self) -> String {
        let mut options = if self.0 & mount_flags::MS_RDONLY != 0 {
            "ro"
        } else {
            "rw"
        }
        .to_string();
        for (bit, name) in [
            (mount_flags::MS_NOSUID, ",nosuid"),
            (mount_flags::MS_NODEV, ",nodev"),
            (mount_flags::MS_NOEXEC, ",noexec"),
            (mount_flags::MS_NOATIME, ",noatime"),
        ] {
            if self.0 & bit != 0 {
                options.push_str(name);
            }
        }
        options
    }
}

/// An instance of a filesystem root, possibly a subtree created by a bind.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MountSpec {
    pub fs: FsId,
    pub root: VnodeKey,
    pub flags: MountFlags,
    pub fstype: String,
    pub source: String,
    /// Filesystem-wide access mode followed by comma-separated backend options.
    pub super_options: String,
}

impl MountSpec {
    fn proc_options(&self) -> String {
        let mut options = self.flags;
        let mut super_options = self.super_options.split(',');
        match super_options.next() {
            Some("ro") => options.0 |= mount_flags::MS_RDONLY,
            Some("rw") | None => (),
            Some(_) => super_options = self.super_options.split(','),
        }
        let mut output = options.options();
        for option in super_options.filter(|option| !option.is_empty()) {
            output.push(',');
            output.push_str(option);
        }
        output
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum Placement {
    Root,
    Attached(Loc),
    Detached,
}

#[derive(Clone)]
struct Mount {
    spec: MountSpec,
    placement: Placement,
    /// The mount came from a more privileged namespace, so it cannot be moved or unmounted alone.
    locked: bool,
    /// Restrictions that a remount cannot clear, for the same reason.
    locked_flags: MountFlags,
}

impl Mount {
    fn new(spec: MountSpec, placement: Placement) -> Self {
        Self {
            spec,
            placement,
            locked: false,
            locked_flags: MountFlags::default(),
        }
    }
}

type MountStacks = BTreeMap<VnodeKey, Vec<MountId>>;

#[derive(Clone)]
pub struct MountTree {
    root: MountId,
    next: u32,
    mounts: BTreeMap<MountId, Mount>,
    children: BTreeMap<MountId, MountStacks>,
}

pub trait FsQuery {
    /// Find a literal child without following symlinks.
    ///
    /// # Errors
    /// Returns the filesystem's lookup error.
    fn lookup(&mut self, fs: FsId, dir: &VnodeKey, name: &str) -> Result<VnodeKey, i64>;

    /// Return the type of a vnode.
    ///
    /// # Errors
    /// Returns the filesystem's metadata error.
    fn kind(&mut self, fs: FsId, vnode: &VnodeKey) -> Result<NodeKind, i64>;

    /// Read a symlink target without interpreting its path.
    ///
    /// # Errors
    /// Returns the filesystem's readlink error.
    fn readlink(&mut self, fs: FsId, vnode: &VnodeKey) -> Result<String, i64>;

    /// Return the parent vnode, or the vnode itself at the filesystem root.
    ///
    /// # Errors
    /// Returns the filesystem's lookup error.
    fn parent(&mut self, fs: FsId, vnode: &VnodeKey) -> Result<VnodeKey, i64>;

    /// Report the absolute path within this filesystem, independent of mounts.
    ///
    /// # Errors
    /// Returns an error for a vnode without a live name.
    fn path(&mut self, fs: FsId, vnode: &VnodeKey) -> Result<String, i64>;
}

fn ino(vnode: &VnodeKey) -> Result<InodeId, i64> {
    match vnode {
        VnodeKey::Ino(id) => Ok(*id),
        VnodeKey::Path(_) => Err(-errno::EINVAL),
    }
}

impl FsQuery for BTreeMap<FsId, MemFs> {
    fn lookup(&mut self, fs: FsId, dir: &VnodeKey, name: &str) -> Result<VnodeKey, i64> {
        self.get(&fs)
            .ok_or(-errno::ENOENT)?
            .lookup_child(ino(dir)?, name)
            .map(VnodeKey::Ino)
    }

    fn kind(&mut self, fs: FsId, vnode: &VnodeKey) -> Result<NodeKind, i64> {
        self.get(&fs).ok_or(-errno::ENOENT)?.node_kind(ino(vnode)?)
    }

    fn readlink(&mut self, fs: FsId, vnode: &VnodeKey) -> Result<String, i64> {
        self.get(&fs)
            .ok_or(-errno::ENOENT)?
            .readlink_node(ino(vnode)?)
    }

    fn parent(&mut self, fs: FsId, vnode: &VnodeKey) -> Result<VnodeKey, i64> {
        self.get(&fs)
            .ok_or(-errno::ENOENT)?
            .parent_node(ino(vnode)?)
            .map(VnodeKey::Ino)
    }

    fn path(&mut self, fs: FsId, vnode: &VnodeKey) -> Result<String, i64> {
        self.get(&fs).ok_or(-errno::ENOENT)?.node_path(ino(vnode)?)
    }
}

impl MountTree {
    #[must_use]
    pub fn new(root: MountSpec) -> Self {
        let id = MountId(1);
        Self {
            root: id,
            next: 2,
            mounts: BTreeMap::from([(id, Mount::new(root, Placement::Root))]),
            children: BTreeMap::new(),
        }
    }

    #[must_use]
    /// The root location in this mount namespace.
    ///
    /// # Panics
    /// Panics if the namespace root record is missing.
    pub fn root(&self) -> Loc {
        self.root_loc(self.root).expect("namespace root exists")
    }

    #[must_use]
    pub fn root_loc(&self, mount: MountId) -> Option<Loc> {
        Some(Loc {
            mount,
            vnode: self.spec(mount)?.root.clone(),
        })
    }

    #[must_use]
    pub fn spec(&self, mount: MountId) -> Option<&MountSpec> {
        self.mounts.get(&mount).map(|record| &record.spec)
    }

    #[must_use]
    pub fn parent(&self, mount: MountId) -> Option<&Loc> {
        match &self.mounts.get(&mount)?.placement {
            Placement::Attached(at) => Some(at),
            Placement::Root | Placement::Detached => None,
        }
    }

    #[must_use]
    pub fn overmount(&self, at: &Loc) -> Option<MountId> {
        self.children
            .get(&at.mount)?
            .get(&at.vnode)?
            .last()
            .copied()
    }

    fn is_attached(&self, mount: MountId) -> bool {
        self.mounts
            .get(&mount)
            .is_some_and(|record| record.placement != Placement::Detached)
    }

    /// Attach a filesystem (or a subtree from one) to a vnode in the namespace.
    ///
    /// # Errors
    /// Returns `-EINVAL` for a missing or detached destination, or `-ENOSPC`
    /// if no mount ID is available.
    pub fn attach(&mut self, at: Loc, spec: MountSpec) -> Result<MountId, i64> {
        if !self.is_attached(at.mount) {
            return Err(-errno::EINVAL);
        }
        self.check_space(1)?;
        Ok(self.add(at, spec))
    }

    fn check_space(&self, count: usize) -> Result<(), i64> {
        let count = u32::try_from(count).map_err(|_| -errno::ENOSPC)?;
        self.next
            .checked_add(count)
            .map(|_| ())
            .ok_or(-errno::ENOSPC)
    }

    fn add(&mut self, at: Loc, spec: MountSpec) -> MountId {
        let id = MountId(self.next);
        self.next += 1;
        self.index_attachment(&at, id);
        self.mounts
            .insert(id, Mount::new(spec, Placement::Attached(at)));
        id
    }

    /// A copy of the tree for a new mount namespace. Mount IDs are kept, so a location held by a
    /// task (its cwd) means the same place in the copy. With `lock`, the new namespace is less
    /// privileged than this one: the copied mounts cannot be moved or unmounted one by one, and
    /// their restrictions cannot be cleared, as with Linux's `MNT_LOCKED`.
    #[must_use]
    pub fn copy_namespace(&self, lock: bool) -> Self {
        let mut copy = self.clone();
        if lock {
            for mount in copy.mounts.values_mut() {
                mount.locked = matches!(mount.placement, Placement::Attached(_));
                mount.locked_flags = mount.spec.flags;
            }
        }
        copy
    }

    /// Continues mount ID allocation after `other`, so trees that are used in turn never give the
    /// same ID to different mounts.
    pub fn continue_ids(&mut self, other: &Self) {
        self.next = self.next.max(other.next);
    }

    /// How many mounts the tree holds, detached ones included.
    #[must_use]
    pub fn count(&self) -> usize {
        self.mounts.len()
    }

    fn index_attachment(&mut self, at: &Loc, id: MountId) {
        self.children
            .entry(at.mount)
            .or_default()
            .entry(at.vnode.clone())
            .or_default()
            .push(id);
    }

    fn remove_attachment(&mut self, id: MountId) {
        let Some(at) = self.parent(id).cloned() else {
            return;
        };
        let stacks = self
            .children
            .get_mut(&at.mount)
            .expect("indexed mount parent");
        let stack = stacks.get_mut(&at.vnode).expect("indexed mount point");
        stack.retain(|child| *child != id);
        if stack.is_empty() {
            stacks.remove(&at.vnode);
        }
        if stacks.is_empty() {
            self.children.remove(&at.mount);
        }
    }

    fn direct_children(&self, id: MountId) -> impl Iterator<Item = MountId> + '_ {
        self.children
            .get(&id)
            .into_iter()
            .flat_map(|stacks| stacks.values().flatten().copied())
    }

    fn subtree(&self, roots: impl IntoIterator<Item = MountId>) -> Vec<MountId> {
        let mut ids: Vec<_> = roots.into_iter().collect();
        let mut index = 0;
        while let Some(&id) = ids.get(index) {
            ids.extend(self.direct_children(id));
            index += 1;
        }
        ids
    }

    /// Create a bind, with optional copies of descendant mounts crossing only
    /// attachment points inside the selected source subtree.
    ///
    /// # Errors
    /// Returns an error for detached endpoints, a non-recursive bind that would
    /// reveal what a locked mount hides, failed backend lookup, or exhausted mount IDs. Failure leaves the tree unchanged.
    ///
    /// # Panics
    /// Panics if a descendant is missing its indexed attachment.
    pub fn bind(
        &mut self,
        source: &Loc,
        destination: Loc,
        recursive: bool,
        query: &mut impl FsQuery,
    ) -> Result<MountId, i64> {
        if !self.is_attached(source.mount) || !self.is_attached(destination.mount) {
            return Err(-errno::EINVAL);
        }
        let mut source_spec = self.spec(source.mount).ok_or(-errno::EINVAL)?.clone();
        source_spec.root = source.vnode.clone();

        // Collect before attaching anything. The destination may be inside the
        // source, and must not appear in the cloned subtree.
        let mut roots = Vec::new();
        let hidden = |id: &MountId| self.mounts[id].locked;
        // Nothing is mounted below a file, and a filesystem may have no path for one.
        if query.kind(source_spec.fs, &source.vnode)? == NodeKind::Directory
            && (recursive || self.direct_children(source.mount).any(|id| hidden(&id)))
        {
            let base = query.path(source_spec.fs, &source.vnode)?;
            for id in self.direct_children(source.mount) {
                let at = self.parent(id).expect("child has attachment");
                let path = query.path(source_spec.fs, &at.vnode)?;
                if relative_path(&base, &path).is_some() {
                    roots.push(id);
                }
            }
        }
        if !recursive {
            if roots.iter().any(hidden) {
                return Err(-errno::EINVAL);
            }
            roots.clear();
        }
        let children = self.subtree(roots);
        self.check_space(1 + children.len())?;
        let locked_flags = self.mounts[&source.mount].locked_flags;
        let bind = self.add(destination, source_spec);
        self.mounts
            .get_mut(&bind)
            .expect("new bind mount")
            .locked_flags = locked_flags;
        let mut copies = BTreeMap::from([(source.mount, bind)]);
        for original in children {
            let node = &self.mounts[&original];
            let at = self.parent(original).expect("child has attachment");
            let destination = Loc {
                mount: copies[&at.mount],
                vnode: at.vnode.clone(),
            };
            let (locked, locked_flags) = (node.locked, node.locked_flags);
            let copy = self.add(destination, node.spec.clone());
            let record = self.mounts.get_mut(&copy).expect("new bind mount");
            record.locked = locked;
            record.locked_flags = locked_flags;
            copies.insert(original, copy);
        }
        Ok(bind)
    }

    /// Move a mount and its descendants without changing their identities.
    ///
    /// # Errors
    /// Returns `-EINVAL` if the source is the namespace root or locked, or the destination
    /// is missing, detached, or within the source mount tree.
    ///
    /// # Panics
    /// Panics if the indexed source mount is missing.
    pub fn move_mount(&mut self, mount: MountId, destination: Loc) -> Result<(), i64> {
        if self.parent(mount).is_none()
            || self.mounts[&mount].locked
            || !self.is_attached(destination.mount)
        {
            return Err(-errno::EINVAL);
        }
        let mut ancestor = Some(destination.mount);
        while let Some(current) = ancestor {
            if current == mount {
                return Err(-errno::EINVAL);
            }
            ancestor = self.parent(current).map(|at| at.mount);
        }
        self.remove_attachment(mount);
        self.index_attachment(&destination, mount);
        self.mounts
            .get_mut(&mount)
            .expect("attached mount")
            .placement = Placement::Attached(destination);
        Ok(())
    }

    /// Replace the restrictions on one mount, leaving other binds unchanged.
    ///
    /// # Errors
    /// Returns `-EINVAL` if the mount is missing or detached, or `-EPERM` if `flags`
    /// clears a restriction that is locked.
    pub fn remount(&mut self, mount: MountId, flags: MountFlags) -> Result<(), i64> {
        let record = self.mounts.get_mut(&mount).ok_or(-errno::EINVAL)?;
        if record.placement == Placement::Detached {
            return Err(-errno::EINVAL);
        }
        if record.locked_flags.bits() & !flags.bits() != 0 {
            return Err(-errno::EPERM);
        }
        record.spec.flags = flags;
        Ok(())
    }

    /// Mount IDs in the namespace, including retained detached mounts.
    pub fn ids(&self) -> impl Iterator<Item = MountId> + '_ {
        self.mounts.keys().copied()
    }

    /// All live mount records on a filesystem, including retained detached ones.
    #[must_use]
    pub fn mounts_of(&self, fs: FsId) -> Vec<MountId> {
        self.mounts
            .iter()
            .filter_map(|(id, record)| (record.spec.fs == fs).then_some(*id))
            .collect()
    }

    /// Checks whether [`Self::umount`] would accept `mount` without modifying the tree.
    ///
    /// # Errors
    /// Returns `-EINVAL` for a missing, locked or already detached mount, or `-EBUSY`
    /// for the root or a normal unmount with descendants or references.
    pub fn check_umount(
        &self,
        mount: MountId,
        detach: bool,
        references: impl Fn(MountId) -> usize,
    ) -> Result<(), i64> {
        if mount == self.root {
            return Err(-errno::EBUSY);
        }
        let Some(record) = self.mounts.get(&mount) else {
            return Err(-errno::EINVAL);
        };
        if self.parent(mount).is_none() || record.locked {
            return Err(-errno::EINVAL);
        }
        if !detach && (self.children.contains_key(&mount) || references(mount) != 0) {
            return Err(-errno::EBUSY);
        }
        Ok(())
    }

    /// Unmount one idle mount or detach a subtree immediately. Retained mounts
    /// are disconnected from the namespace but keep their filesystem identity.
    ///
    /// # Errors
    /// Returns `-EINVAL` for a missing, locked or already detached mount, or `-EBUSY`
    /// for the root or a normal unmount with descendants or references.
    ///
    /// # Panics
    /// Panics if an indexed mount record is missing.
    pub fn umount(
        &mut self,
        mount: MountId,
        detach: bool,
        references: impl Fn(MountId) -> usize,
    ) -> Result<Vec<FsId>, i64> {
        self.umount_with(mount, detach, references, |_| Ok(()))
    }

    /// Unmount like [`Self::umount`], running `before_remove` only after every mount-tree
    /// refusal check (root, missing, locked, busy) has passed, and leaving the tree intact if
    /// `before_remove` returns an error (#616).
    ///
    /// # Errors
    /// Returns `-EINVAL` or `-EBUSY` from [`Self::check_umount`], or the error returned by
    /// `before_remove`.
    ///
    /// # Panics
    /// Panics if an indexed mount record is missing.
    pub fn umount_with(
        &mut self,
        mount: MountId,
        detach: bool,
        references: impl Fn(MountId) -> usize,
        before_remove: impl FnOnce(FsId) -> Result<(), i64>,
    ) -> Result<Vec<FsId>, i64> {
        self.check_umount(mount, detach, &references)?;
        let fs = self.mounts[&mount].spec.fs;
        before_remove(fs)?;

        let mut removed = BTreeSet::new();
        for id in self.subtree([mount]).into_iter().rev() {
            self.remove_attachment(id);
            if detach && references(id) != 0 {
                self.mounts.get_mut(&id).expect("detached mount").placement = Placement::Detached;
            } else if let Some(node) = self.mounts.remove(&id) {
                removed.insert(node.spec.fs);
            }
        }
        Ok(removed
            .into_iter()
            .filter(|fs| self.unreferenced(*fs))
            .collect())
    }

    fn unreferenced(&self, fs: FsId) -> bool {
        self.mounts.values().all(|mount| mount.spec.fs != fs)
    }

    /// Drop a detached mount after the caller releases its final reference.
    /// Returns the filesystem exactly once if no other mount still holds it.
    pub fn release_detached(&mut self, mount: MountId) -> Option<FsId> {
        if self.mounts.get(&mount)?.placement != Placement::Detached {
            return None;
        }
        let fs = self.mounts.remove(&mount)?.spec.fs;
        self.unreferenced(fs).then_some(fs)
    }

    /// Implement the topology change for `pivot_root(".", ".")`.
    ///
    /// # Errors
    /// Returns `-EINVAL` if the proposed root is the current root, is detached,
    /// or has an existing overmount on its root vnode.
    ///
    /// # Panics
    /// Panics if the root mount records are missing.
    pub fn pivot_dot(&mut self, new_root: MountId) -> Result<(), i64> {
        let new = self.root_loc(new_root).ok_or(-errno::EINVAL)?;
        if self.overmount(&new).is_some() {
            return Err(-errno::EINVAL);
        }
        self.pivot(new_root, new)
    }

    /// Make `new_root` the namespace root and attach the old root at `put_old`.
    ///
    /// # Errors
    /// Returns `-EINVAL` if the proposed root is the current root, locked or detached,
    /// or if `put_old` is not at or below it.
    ///
    /// # Panics
    /// Panics if the root mount records are missing.
    pub fn pivot(&mut self, new_root: MountId, put_old: Loc) -> Result<(), i64> {
        if self.parent(new_root).is_none() || self.mounts[&new_root].locked {
            return Err(-errno::EINVAL);
        }
        let mut at = put_old.mount;
        while at != new_root {
            at = self.parent(at).ok_or(-errno::EINVAL)?.mount;
        }
        let old_root = self.root;
        self.remove_attachment(new_root);
        self.index_attachment(&put_old, old_root);
        self.mounts.get_mut(&old_root).expect("old root").placement = Placement::Attached(put_old);
        self.mounts.get_mut(&new_root).expect("new root").placement = Placement::Root;
        self.root = new_root;
        Ok(())
    }

    /// Render a location relative to the namespace root.
    ///
    /// # Errors
    /// Returns an error if the vnode has no live name or the mount is detached.
    pub fn path_of(&self, loc: &Loc, query: &mut impl FsQuery) -> Result<String, i64> {
        let mut location = loc;
        let mut pieces = Vec::new();
        loop {
            let mount = self.mounts.get(&location.mount).ok_or(-errno::ENOENT)?;
            let within = query.path(mount.spec.fs, &location.vnode)?;
            let root = query.path(mount.spec.fs, &mount.spec.root)?;
            let suffix = relative_path(&root, &within).ok_or(-errno::ENOENT)?;
            pieces.push(suffix.to_string());
            match &mount.placement {
                Placement::Attached(at) => location = at,
                Placement::Root => break,
                Placement::Detached => return Err(-errno::ENOENT),
            }
        }
        let mut path = String::new();
        for piece in pieces.into_iter().rev().filter(|piece| !piece.is_empty()) {
            path.push('/');
            path.push_str(&piece);
        }
        if path.is_empty() {
            path.push('/');
        }
        Ok(path)
    }

    /// Format attached mounts in Linux mountinfo layout.
    ///
    /// # Errors
    /// Returns an error if a mounted vnode has no live name.
    pub fn mountinfo(
        &self,
        device: impl Fn(FsId) -> (u32, u32),
        query: &mut impl FsQuery,
    ) -> Result<String, i64> {
        let mut result = String::new();
        for (&id, mount) in &self.mounts {
            if mount.placement == Placement::Detached {
                continue;
            }
            let (major, minor) = device(mount.spec.fs);
            let root = query.path(mount.spec.fs, &mount.spec.root)?;
            let location = Loc {
                mount: id,
                vnode: mount.spec.root.clone(),
            };
            let path = self.path_of(&location, query)?;
            let parent = self.parent(id).map_or(id, |loc| loc.mount);
            let _ = writeln!(
                result,
                "{} {} {major}:{minor} {} {} {} - {} {} {}",
                id.0,
                parent.0,
                escape(&root),
                escape(&path),
                mount.spec.flags.options(),
                mount.spec.fstype,
                escape(&mount.spec.source),
                mount.spec.super_options,
            );
        }
        Ok(result)
    }

    /// Format attached mounts for `/proc/mounts`.
    ///
    /// # Errors
    /// Returns an error if a mounted vnode has no live name.
    pub fn mounts(&self, query: &mut impl FsQuery) -> Result<String, i64> {
        let mut result = String::new();
        for (&id, mount) in &self.mounts {
            if mount.placement == Placement::Detached {
                continue;
            }
            let location = Loc {
                mount: id,
                vnode: mount.spec.root.clone(),
            };
            let path = self.path_of(&location, query)?;
            let _ = writeln!(
                result,
                "{} {} {} {} 0 0",
                escape(&mount.spec.source),
                escape(&path),
                mount.spec.fstype,
                mount.spec.proc_options(),
            );
        }
        Ok(result)
    }

    fn enter(&self, mut loc: Loc) -> Loc {
        while let Some(id) = self.overmount(&loc) {
            loc = self.root_loc(id).expect("indexed child mount");
        }
        loc
    }

    fn ascend(&self, root: &Loc, mut current: Loc, query: &mut impl FsQuery) -> Result<Loc, i64> {
        loop {
            if &current == root {
                return Ok(current);
            }
            let spec = self.spec(current.mount).ok_or(-errno::ENOENT)?;
            if current.vnode != spec.root {
                current.vnode = query.parent(spec.fs, &current.vnode)?;
                return Ok(current);
            }
            let Some(at) = self.parent(current.mount) else {
                return Ok(current);
            };
            current = at.clone();
        }
    }
}

fn relative_path<'a>(root: &str, path: &'a str) -> Option<&'a str> {
    if root == path {
        Some("")
    } else if root == "/" {
        path.strip_prefix('/')
    } else {
        path.strip_prefix(root)?.strip_prefix('/')
    }
}

fn escape(path: &str) -> String {
    let mut result = String::new();
    for ch in path.chars() {
        match ch {
            ' ' => result.push_str("\\040"),
            '\t' => result.push_str("\\011"),
            '\n' => result.push_str("\\012"),
            '\\' => result.push_str("\\134"),
            _ => result.push(ch),
        }
    }
    result
}

fn components(path: &str) -> impl DoubleEndedIterator<Item = &str> {
    path.split('/')
        .filter(|part| !part.is_empty())
        .chain(path.ends_with('/').then_some("."))
}

/// Resolve a path through mounts and symlinks relative to a task's root and cwd.
///
/// # Errors
/// Returns `-ENOENT` for an empty or missing path, `-ENOTDIR` for a non-directory
/// prefix, `-ELOOP` after 40 symlinks, or the backend's lookup error.
pub fn walk(
    tree: &MountTree,
    root: &Loc,
    cwd: &Loc,
    path: &str,
    follow_last: bool,
    query: &mut impl FsQuery,
) -> Result<Loc, i64> {
    walk_with_search(tree, root, cwd, path, follow_last, query, |_, _, _| Ok(()))
}

/// Resolve a path, checking search permission before consuming each component.
///
/// # Errors
/// Returns the same errors as [`walk`] and any error from the search check.
pub fn walk_with_search<Q: FsQuery>(
    tree: &MountTree,
    root: &Loc,
    cwd: &Loc,
    path: &str,
    follow_last: bool,
    query: &mut Q,
    mut search: impl FnMut(&mut Q, FsId, &VnodeKey) -> Result<(), i64>,
) -> Result<Loc, i64> {
    if path.is_empty() {
        return Err(-errno::ENOENT);
    }
    let mut pending: VecDeque<_> = components(path).map(str::to_string).collect();
    let mut current = if path.starts_with('/') {
        root.clone()
    } else {
        cwd.clone()
    };
    let mut links = 0;
    while let Some(component) = pending.pop_front() {
        let fs = tree.spec(current.mount).ok_or(-errno::ENOENT)?.fs;
        if query.kind(fs, &current.vnode)? != NodeKind::Directory {
            return Err(-errno::ENOTDIR);
        }
        search(query, fs, &current.vnode)?;
        match component.as_str() {
            "." => (),
            ".." => current = tree.ascend(root, current, query)?,
            name => {
                let vnode = query.lookup(fs, &current.vnode, name)?;
                let next = tree.enter(Loc {
                    mount: current.mount,
                    vnode,
                });
                let next_fs = tree.spec(next.mount).ok_or(-errno::ENOENT)?.fs;
                if (!pending.is_empty() || follow_last)
                    && query.kind(next_fs, &next.vnode)? == NodeKind::Symlink
                {
                    links += 1;
                    if links > 40 {
                        return Err(-errno::ELOOP);
                    }
                    let target = query.readlink(next_fs, &next.vnode)?;
                    if target.is_empty() {
                        return Err(-errno::ENOENT);
                    }
                    if target.starts_with('/') {
                        current = root.clone();
                    }
                    for part in components(&target).rev() {
                        pending.push_front(part.into());
                    }
                } else {
                    current = next;
                }
            }
        }
    }
    Ok(current)
}

/// Result of attempting the final sync of an unused, unmounted volume (#616).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ReapSyncOutcome {
    /// The final sync succeeded and the volume can be dropped. `recovered` is true if an earlier
    /// final sync attempt for this filesystem had failed.
    Synced {
        /// Whether a prior failed final sync for this filesystem is now resolved.
        recovered: bool,
    },
    /// The final sync failed with `errno`; the volume must remain in the table for retry.
    /// `first_failure` is true when this filesystem had not yet recorded `errno`, so callers
    /// log once without spamming on every retry.
    Failed {
        /// The negative errno returned by `sync`.
        errno: i64,
        /// True on the first failure for this filesystem or when the error code changes.
        first_failure: bool,
    },
}

/// Tracks unmounted filesystems whose final sync failed and therefore stay in the volume table
/// until a subsequent sync succeeds (#616).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ReapSyncFailures {
    failed: BTreeMap<FsId, i64>,
}

impl ReapSyncFailures {
    /// Creates an empty tracker.
    #[must_use]
    pub const fn new() -> Self {
        Self {
            failed: BTreeMap::new(),
        }
    }

    /// Records the result of syncing unused filesystem `fs`.
    pub fn record(&mut self, fs: FsId, result: Result<(), i64>) -> ReapSyncOutcome {
        match result {
            Ok(()) => ReapSyncOutcome::Synced {
                recovered: self.failed.remove(&fs).is_some(),
            },
            Err(errno) => {
                let previous = self.failed.insert(fs, errno);
                ReapSyncOutcome::Failed {
                    errno,
                    first_failure: previous != Some(errno),
                }
            }
        }
    }

    /// Whether no unmounted filesystem has a pending failed final sync.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.failed.is_empty()
    }

    /// Last recorded sync error for `fs`, if its final sync is still pending retry.
    #[must_use]
    pub fn last_error(&self, fs: FsId) -> Option<i64> {
        self.failed.get(&fs).copied()
    }
}

#[cfg(test)]
mod tests;
