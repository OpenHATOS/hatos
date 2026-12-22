use super::*;
use crate::vfs::MemFs;

struct Filesystems(BTreeMap<FsId, MemFs>);

impl Filesystems {
    fn fs_mut(&mut self, id: u32) -> &mut MemFs {
        self.0.get_mut(&FsId(id)).unwrap()
    }
}

struct Namespace {
    tree: MountTree,
    filesystems: Filesystems,
}

fn spec(fs: u32) -> MountSpec {
    MountSpec {
        fs: FsId(fs),
        root: VnodeKey::Ino(1),
        flags: MountFlags::default(),
        fstype: "tmpfs".into(),
        source: "none".into(),
        super_options: "rw".into(),
    }
}

impl Namespace {
    fn new() -> Self {
        let mut filesystems = Filesystems(
            (1..=5)
                .map(|id| (FsId(id), MemFs::new(u64::from(id), 0, None)))
                .collect(),
        );
        for (fs, dirs) in [
            (1, &["/outer/a", "/target", "/target2", "/new root"][..]),
            (2, &["/b", "/sub/child", "/sub/inner", "/submarine"][..]),
            (3, &["/x", "/nested"][..]),
            (4, &["/y"][..]),
            (5, &["/z"][..]),
        ] {
            for dir in dirs {
                filesystems.fs_mut(fs).mkdir_all(dir, 0o755).unwrap();
            }
        }
        Self {
            tree: MountTree::new(spec(1)),
            filesystems,
        }
    }

    fn lookup(&mut self, path: &str) -> Result<Loc, i64> {
        let root = self.tree.root();
        walk(
            &self.tree,
            &root,
            &root,
            path,
            true,
            &mut self.filesystems.0,
        )
    }

    fn at(&mut self, path: &str) -> Loc {
        self.lookup(path).unwrap()
    }

    fn attach(&mut self, path: &str, fs: u32) -> MountId {
        let loc = self.at(path);
        self.tree.attach(loc, spec(fs)).unwrap()
    }

    fn bind(&mut self, src: &str, dst: &str, recursive: bool) -> MountId {
        let source = self.at(src);
        let destination = self.at(dst);
        self.tree
            .bind(&source, destination, recursive, &mut self.filesystems.0)
            .unwrap()
    }
}

#[test]
fn stacked_mount_hides_lower_descendants() {
    let mut ns = Namespace::new();
    let at = ns.at("/outer/a");
    let lower = ns.attach("/outer/a", 2);
    let descendant = ns.attach("/outer/a/b", 3);
    let upper = ns.tree.attach(at, spec(4)).unwrap();
    assert_eq!(ns.at("/outer/a").mount, upper);
    assert_eq!(ns.at("/outer/a/y").mount, upper);
    assert_eq!(ns.lookup("/outer/a/b/x"), Err(-errno::ENOENT));
    assert_eq!(
        ns.tree.umount(upper, false, |_| 0),
        Ok(Vec::from([FsId(4)]))
    );
    assert_eq!(ns.at("/outer/a").mount, lower);
    assert_eq!(ns.at("/outer/a/b/x").mount, descendant);
}

#[test]
fn bind_resolves_subtrees_and_paths_inside_a_bind() {
    let mut ns = Namespace::new();
    ns.attach("/outer/a", 2);
    let sub = ns.at("/outer/a/sub");
    let inner = ns.at("/outer/a/sub/inner");
    let bind = ns.bind("/outer/a/sub", "/target", false);
    let inner_bind = ns.bind("/target/inner", "/target2", false);
    assert_eq!(ns.tree.root_loc(bind).unwrap().vnode, sub.vnode);
    assert_eq!(ns.tree.root_loc(inner_bind).unwrap().vnode, inner.vnode);
    assert_eq!(ns.at("/target/inner").vnode, inner.vnode);
    assert_eq!(ns.lookup("/target/b"), Err(-errno::ENOENT));
    assert_eq!(ns.lookup("/target2/child"), Err(-errno::ENOENT));
    let flags = MountFlags::from_bits(mount_flags::MS_RDONLY | mount_flags::MS_BIND);
    ns.tree.remount(bind, flags).unwrap();
    assert_eq!(
        ns.tree.spec(bind).unwrap().flags.bits(),
        mount_flags::MS_RDONLY
    );
    assert_eq!(ns.tree.spec(sub.mount).unwrap().flags.bits(), 0);
    assert_eq!(ns.tree.spec(inner_bind).unwrap().flags.bits(), 0);
}

#[test]
fn recursive_bind_copies_only_child_mounts_in_source_subtree() {
    let mut ns = Namespace::new();
    ns.attach("/outer/a", 2);
    let at = ns.at("/outer/a/sub/child");
    let lower = ns.tree.attach(at.clone(), spec(3)).unwrap();
    ns.attach("/outer/a/sub/child/nested", 5);
    let upper = ns.tree.attach(at, spec(4)).unwrap();
    ns.attach("/outer/a/submarine", 5);
    let recursive = ns.bind("/outer/a/sub", "/target", true);
    let plain = ns.bind("/outer/a/sub", "/target2", false);
    let copied_upper = ns.at("/target/child/y").mount;
    assert_ne!(copied_upper, upper);
    assert_eq!(ns.tree.spec(copied_upper).unwrap().fs, FsId(4));
    assert_eq!(ns.at("/target2/child").mount, plain);
    assert_eq!(ns.lookup("/target/child/nested/z"), Err(-errno::ENOENT));
    assert_eq!(ns.tree.umount(copied_upper, false, |_| 0), Ok(Vec::new()));
    let copied_lower = ns.at("/target/child/x").mount;
    assert_ne!(copied_lower, lower);
    assert_eq!(ns.tree.parent(copied_lower).unwrap().mount, recursive);
    let copied_nested = ns.at("/target/child/nested/z").mount;
    assert_eq!(ns.tree.spec(copied_nested).unwrap().fs, FsId(5));
    assert_eq!(ns.tree.mounts_of(FsId(5)).len(), 3);
}

#[test]
fn move_carries_children_and_rejects_cycles() {
    let mut ns = Namespace::new();
    let parent = ns.attach("/outer/a", 2);
    let child = ns.attach("/outer/a/b", 3);
    let inside_child = ns.at("/outer/a/b/x");
    assert_eq!(
        ns.tree.move_mount(parent, inside_child.clone()),
        Err(-errno::EINVAL)
    );
    let target = ns.at("/target");
    assert_eq!(
        ns.tree.move_mount(ns.tree.root().mount, target.clone()),
        Err(-errno::EINVAL)
    );
    ns.tree.move_mount(parent, target).unwrap();
    assert_eq!(ns.at("/target/b/x"), inside_child);
    assert_eq!(ns.at("/target/b").mount, child);
    assert_eq!(ns.lookup("/outer/a/b"), Err(-errno::ENOENT));
    assert_eq!(
        ns.tree
            .path_of(&inside_child, &mut ns.filesystems.0)
            .unwrap(),
        "/target/b/x"
    );
}

#[test]
fn unmount_busy_rules_and_detached_filesystem_lifetime() {
    let mut ns = Namespace::new();
    let parent = ns.attach("/outer/a", 2);
    let child = ns.attach("/outer/a/b", 3);
    ns.attach("/outer/a/b/nested", 4);
    let held = ns.at("/outer/a/b/x");
    let alias = ns.bind("/outer/a/b", "/target", false);
    assert_eq!(
        ns.tree.umount(ns.tree.root().mount, false, |_| 0),
        Err(-errno::EBUSY)
    );
    assert_eq!(ns.tree.umount(parent, false, |_| 0), Err(-errno::EBUSY));
    assert_eq!(ns.tree.umount(alias, false, |_| 1), Err(-errno::EBUSY));
    assert_eq!(
        ns.tree.umount(parent, true, |id| usize::from(id == child)),
        Ok(Vec::from([FsId(2), FsId(4)]))
    );
    assert_eq!(ns.tree.mounts_of(FsId(3)), [child, alias]);
    assert_eq!(ns.lookup("/outer/a/b"), Err(-errno::ENOENT));
    assert_eq!(
        ns.tree.path_of(&held, &mut ns.filesystems.0),
        Err(-errno::ENOENT)
    );
    assert_eq!(ns.tree.umount(child, false, |_| 0), Err(-errno::EINVAL));
    assert_eq!(ns.tree.umount(alias, false, |_| 0), Ok(Vec::new()));
    assert_eq!(ns.tree.release_detached(child), Some(FsId(3)));
    assert_eq!(ns.tree.release_detached(child), None);
}

#[test]
fn retained_directory_resolves_the_same_node_after_rename_move_and_detach() {
    let mut ns = Namespace::new();
    let mount = ns.attach("/outer/a", 2);
    let cwd = ns.at("/outer/a/sub");
    let child = ns.at("/outer/a/sub/child");
    ns.filesystems.fs_mut(2).rename("/sub", "/renamed").unwrap();
    let target = ns.at("/target");
    ns.tree.move_mount(mount, target).unwrap();
    assert_eq!(
        ns.tree.path_of(&cwd, &mut ns.filesystems.0).unwrap(),
        "/target/renamed"
    );
    let root = ns.tree.root();
    assert_eq!(
        walk(&ns.tree, &root, &cwd, "child", true, &mut ns.filesystems.0),
        Ok(child.clone())
    );
    assert_eq!(ns.tree.umount(mount, true, |_| 1), Ok(Vec::new()));
    assert_eq!(
        walk(&ns.tree, &root, &cwd, "child", true, &mut ns.filesystems.0),
        Ok(child)
    );
    assert_eq!(ns.tree.release_detached(mount), Some(FsId(2)));
}

#[test]
fn pivot_skips_the_stacked_old_root_and_can_detach_it() {
    let mut ns = Namespace::new();
    let old = ns.tree.root();
    let new = ns.attach("/new root", 2);
    let old_child = ns.attach("/outer/a", 3);
    assert_eq!(ns.tree.pivot_dot(old.mount), Err(-errno::EINVAL));
    ns.tree.pivot_dot(new).unwrap();
    assert_eq!(ns.at("/").mount, new);
    assert_eq!(ns.at("/.").mount, new);
    assert_eq!(ns.at("/..").mount, new);
    assert_eq!(ns.at("/sub").mount, new);
    assert_eq!(ns.lookup("/outer"), Err(-errno::ENOENT));
    assert_eq!(ns.tree.overmount(&ns.tree.root()), Some(old.mount));
    assert_eq!(
        ns.tree.umount(old.mount, true, |_| 0),
        Ok(Vec::from([FsId(1), FsId(3)]))
    );
    assert!(ns.tree.spec(old_child).is_none());
    assert_eq!(ns.tree.overmount(&ns.tree.root()), None);
}

#[test]
fn walker_follows_symlinks_across_mounts_and_respects_component_order() {
    let mut ns = Namespace::new();
    let mount = ns.attach("/outer/a", 2);
    let outer = ns.filesystems.fs_mut(1);
    outer.create_symlink("/relative", "outer/a/sub").unwrap();
    outer.create_symlink("/absolute", "/outer/a/sub").unwrap();
    outer.create_symlink("/loop", "../loop").unwrap();
    outer.create_symlink("/empty", "").unwrap();
    outer.create_file("/file", 0o644, false).unwrap();
    ns.filesystems
        .fs_mut(2)
        .create_symlink("/escape", "../../target")
        .unwrap();
    let child = ns.at("/outer/a/sub/child");
    assert_eq!(ns.at("/relative/child"), child);
    assert_eq!(ns.at("/absolute/child"), child);
    assert_eq!(ns.at("/relative/../b").mount, mount);
    assert_eq!(ns.at("/outer/a/escape"), ns.at("/target"));
    let root = ns.tree.root();
    let link = walk(
        &ns.tree,
        &root,
        &root,
        "/relative",
        false,
        &mut ns.filesystems.0,
    )
    .unwrap();
    assert_eq!(
        ns.filesystems.0.kind(FsId(1), &link.vnode),
        Ok(NodeKind::Symlink)
    );
    assert_eq!(
        walk(
            &ns.tree,
            &root,
            &root,
            "/relative/",
            false,
            &mut ns.filesystems.0
        )
        .unwrap()
        .mount,
        mount
    );
    assert_eq!(ns.lookup("/loop"), Err(-errno::ELOOP));
    assert_eq!(ns.lookup("/empty"), Err(-errno::ENOENT));
    assert_eq!(ns.lookup(""), Err(-errno::ENOENT));
    for path in ["/file/..", "/file/.", "/file/child", "/file/"] {
        assert_eq!(ns.lookup(path), Err(-errno::ENOTDIR));
    }
}

#[test]
fn walker_checks_search_after_symlinks_and_mount_crossings() {
    let mut ns = Namespace::new();
    ns.attach("/outer/a", 2);
    ns.filesystems
        .fs_mut(1)
        .create_symlink("/alias", "/outer/a/sub")
        .unwrap();
    let denied = ns.at("/outer/a/sub").vnode;
    let root = ns.tree.root();
    for path in ["/outer/a/sub/child", "/alias/child", "/alias/.."] {
        assert_eq!(
            walk_with_search(
                &ns.tree,
                &root,
                &root,
                path,
                true,
                &mut ns.filesystems.0,
                |_, fs, node| {
                    if fs == FsId(2) && *node == denied {
                        Err(-errno::EACCES)
                    } else {
                        Ok(())
                    }
                }
            ),
            Err(-errno::EACCES)
        );
    }
}

#[test]
fn dotdot_leaves_a_mount_but_stops_at_the_process_root() {
    let mut ns = Namespace::new();
    ns.attach("/outer/a", 2);
    assert_eq!(ns.at("/outer/a/.."), ns.at("/outer"));
    ns.bind("/outer/a/sub", "/outer/a/b", false);
    assert_eq!(ns.at("/outer/a/b/.."), ns.at("/outer/a"));
    let root = ns.at("/outer/a/b");
    let cwd = ns.at("/outer/a/b/inner");
    assert_eq!(
        walk(
            &ns.tree,
            &root,
            &cwd,
            "../../..",
            true,
            &mut ns.filesystems.0
        ),
        Ok(root)
    );
}

#[test]
fn mount_tables_report_bind_roots_options_and_escaped_paths() {
    let mut ns = Namespace::new();
    let fs = ns.filesystems.fs_mut(2);
    fs.mkdir("/sub dir\t\n\\", 0o755).unwrap();
    let mut disk = spec(2);
    disk.fstype = "ext4".into();
    disk.source = "/dev/a b".into();
    disk.super_options = "rw,data=ordered".into();
    let at = ns.at("/outer/a");
    ns.tree.attach(at, disk).unwrap();
    let bind = ns.bind("/outer/a/sub dir\t\n\\", "/new root", false);
    ns.tree
        .remount(
            bind,
            MountFlags::from_bits(
                mount_flags::MS_RDONLY
                    | mount_flags::MS_NOSUID
                    | mount_flags::MS_NODEV
                    | mount_flags::MS_NOEXEC
                    | mount_flags::MS_NOATIME,
            ),
        )
        .unwrap();
    assert_eq!(
        ns.tree
            .mountinfo(|fs| (179, fs.0), &mut ns.filesystems.0)
            .unwrap(),
        concat!(
            "1 1 179:1 / / rw - tmpfs none rw\n",
            "2 1 179:2 / /outer/a rw - ext4 /dev/a\\040b rw,data=ordered\n",
            "3 1 179:2 /sub\\040dir\\011\\012\\134 /new\\040root ro,nosuid,nodev,noexec,noatime - ext4 /dev/a\\040b rw,data=ordered\n",
        )
    );
    assert_eq!(
        ns.tree.mounts(&mut ns.filesystems.0).unwrap(),
        concat!(
            "none / tmpfs rw 0 0\n",
            "/dev/a\\040b /outer/a ext4 rw,data=ordered 0 0\n",
            "/dev/a\\040b /new\\040root ext4 ro,nosuid,nodev,noexec,noatime,data=ordered 0 0\n",
        )
    );
    let held = ns.tree.root_loc(bind).unwrap();
    assert_eq!(ns.tree.umount(bind, true, |_| 1), Ok(Vec::new()));
    assert_eq!(
        ns.tree.path_of(&held, &mut ns.filesystems.0),
        Err(-errno::ENOENT)
    );
    assert!(
        !ns.tree
            .mounts(&mut ns.filesystems.0)
            .unwrap()
            .contains("/new\\040root")
    );
}

/// A filesystem that, like ext4, has a path for directories only.
struct DirectoryPaths<'a>(&'a mut BTreeMap<FsId, MemFs>);

impl FsQuery for DirectoryPaths<'_> {
    fn lookup(&mut self, fs: FsId, dir: &VnodeKey, name: &str) -> Result<VnodeKey, i64> {
        self.0.lookup(fs, dir, name)
    }
    fn kind(&mut self, fs: FsId, vnode: &VnodeKey) -> Result<NodeKind, i64> {
        self.0.kind(fs, vnode)
    }
    fn readlink(&mut self, fs: FsId, vnode: &VnodeKey) -> Result<String, i64> {
        self.0.readlink(fs, vnode)
    }
    fn parent(&mut self, fs: FsId, vnode: &VnodeKey) -> Result<VnodeKey, i64> {
        self.0.parent(fs, vnode)
    }
    fn path(&mut self, fs: FsId, vnode: &VnodeKey) -> Result<String, i64> {
        if self.kind(fs, vnode)? != NodeKind::Directory {
            return Err(-errno::ENOTDIR);
        }
        self.0.path(fs, vnode)
    }
}

#[test]
fn a_file_binds_from_a_filesystem_that_has_locked_mounts() {
    let mut ns = Namespace::new();
    for name in ["/file", "/over"] {
        ns.filesystems
            .fs_mut(1)
            .create_file(name, 0o644, false)
            .unwrap();
    }
    let target = ns.lookup("/target").unwrap();
    ns.tree.attach(target, spec(2)).unwrap();
    let mut tree = ns.tree.copy_namespace(true);
    let file = ns.lookup("/file").unwrap();
    let over = ns.lookup("/over").unwrap();
    for recursive in [false, true] {
        let mut query = DirectoryPaths(&mut ns.filesystems.0);
        tree.bind(&file, over.clone(), recursive, &mut query)
            .unwrap();
    }
}

#[test]
fn a_locked_copy_keeps_ids_and_cannot_reveal_or_loosen_what_it_got() {
    let mut ns = Namespace::new();
    let target = ns.lookup("/target").unwrap();
    let mut nosuid = spec(2);
    nosuid.flags = MountFlags::from_bits(mount_flags::MS_RDONLY | mount_flags::MS_NOSUID);
    let outer = ns.tree.attach(target.clone(), nosuid).unwrap();
    let nested = ns.lookup("/target/sub/child").unwrap();
    let child = ns.tree.attach(nested, spec(3)).unwrap();

    let mut copy = Namespace {
        tree: ns.tree.copy_namespace(true),
        filesystems: ns.filesystems,
    };
    assert_eq!(copy.lookup("/target").unwrap().mount, outer);
    // Neither an unmount nor a move nor a pivot removes a locked mount.
    assert_eq!(copy.tree.umount(outer, true, |_| 0), Err(-errno::EINVAL));
    let elsewhere = copy.lookup("/target2").unwrap();
    assert_eq!(
        copy.tree.move_mount(outer, elsewhere.clone()),
        Err(-errno::EINVAL)
    );
    assert_eq!(copy.tree.pivot_dot(outer), Err(-errno::EINVAL));
    // A remount may add a restriction, and may not clear a locked one.
    let read_only = MountFlags::from_bits(mount_flags::MS_RDONLY);
    assert_eq!(copy.tree.remount(outer, read_only), Err(-errno::EPERM));
    let more = MountFlags::from_bits(
        mount_flags::MS_RDONLY | mount_flags::MS_NOSUID | mount_flags::MS_NODEV,
    );
    copy.tree.remount(outer, more).unwrap();

    // A plain bind would show what the locked child hides. One beside it, or a recursive one, is
    // allowed, and the copy keeps the locked restrictions while its top can be unmounted.
    let source = copy.lookup("/target/sub").unwrap();
    let query = &mut copy.filesystems.0;
    assert_eq!(
        copy.tree.bind(&source, elsewhere.clone(), false, query),
        Err(-errno::EINVAL)
    );
    let bind = copy
        .tree
        .bind(&source, elsewhere.clone(), true, query)
        .unwrap();
    assert_eq!(
        copy.tree.remount(bind, MountFlags::default()),
        Err(-errno::EPERM)
    );
    let hidden = copy.lookup("/target2/child").unwrap().mount;
    assert_ne!(hidden, child);
    assert_eq!(copy.tree.umount(hidden, true, |_| 0), Err(-errno::EINVAL));
    copy.tree.umount(bind, true, |_| 0).unwrap();
    let beside = copy.lookup("/target/b").unwrap();
    copy.tree
        .bind(&beside, elsewhere, false, &mut copy.filesystems.0)
        .unwrap();
    // The original namespace is untouched.
    assert_eq!(ns.tree.count(), 3);
    ns.tree.remount(outer, MountFlags::default()).unwrap();
    ns.tree.umount(outer, true, |_| 0).unwrap();
}

#[test]
fn trees_used_in_turn_do_not_reuse_a_mount_id() {
    let mut ns = Namespace::new();
    let target = ns.lookup("/target").unwrap();
    let mut copy = ns.tree.copy_namespace(false);
    let first = ns.tree.attach(target.clone(), spec(2)).unwrap();
    copy.continue_ids(&ns.tree);
    let second = copy.attach(target, spec(3)).unwrap();
    assert_ne!(first, second);
    assert!(copy.spec(first).is_none());
    copy.umount(second, false, |_| 0).unwrap();
}

#[test]
fn pivot_puts_the_old_root_below_the_new_one() {
    let mut ns = Namespace::new();
    let target = ns.lookup("/target").unwrap();
    let new = ns.tree.attach(target, spec(2)).unwrap();
    let old = ns.tree.root();
    let outside = ns.lookup("/target2").unwrap();
    assert_eq!(ns.tree.pivot(new, outside), Err(-errno::EINVAL));
    assert_eq!(ns.tree.pivot(old.mount, old.clone()), Err(-errno::EINVAL));
    let put_old = ns.lookup("/target/b").unwrap();
    ns.tree.pivot(new, put_old).unwrap();
    assert_eq!(ns.tree.root().mount, new);
    assert_eq!(ns.lookup("/b").unwrap(), old);
    assert_eq!(ns.lookup("/b/outer/a").unwrap().mount, old.mount);
    assert_eq!(ns.lookup("/outer"), Err(-errno::ENOENT));
    ns.tree.umount(old.mount, true, |_| 0).unwrap();
    assert_eq!(ns.lookup("/b/outer"), Err(-errno::ENOENT));
}

#[test]
fn refused_umount_never_runs_before_remove_sync() {
    let mut ns = Namespace::new();
    let target = ns.lookup("/target").unwrap();
    let attached = ns.tree.attach(target, spec(2)).unwrap();
    // Root mount is EBUSY and must not sync.
    let mut syncs = 0;
    assert_eq!(
        ns.tree.umount_with(
            ns.tree.root().mount,
            false,
            |_| 0,
            |_| {
                syncs += 1;
                Ok(())
            }
        ),
        Err(-errno::EBUSY)
    );
    assert_eq!(syncs, 0);

    // Busy non-detach mount is EBUSY and must not sync.
    assert_eq!(
        ns.tree.umount_with(
            attached,
            false,
            |_| 1,
            |_| {
                syncs += 1;
                Ok(())
            }
        ),
        Err(-errno::EBUSY)
    );
    assert_eq!(syncs, 0);

    // Locked mount in a child user namespace is EINVAL and must not sync (#616).
    let mut locked_tree = ns.tree.copy_namespace(true);
    assert_eq!(
        locked_tree.umount_with(
            attached,
            true,
            |_| 0,
            |_| {
                syncs += 1;
                Ok(())
            }
        ),
        Err(-errno::EINVAL)
    );
    assert_eq!(syncs, 0);

    // Failing sync leaves an allowed mount attached in the tree.
    assert_eq!(
        ns.tree.umount_with(
            attached,
            false,
            |_| 0,
            |_| {
                syncs += 1;
                Err(-errno::EIO)
            }
        ),
        Err(-errno::EIO)
    );
    assert_eq!(syncs, 1);
    assert!(ns.tree.spec(attached).is_some());

    // Once sync succeeds, the mount is removed.
    let removed = ns
        .tree
        .umount_with(
            attached,
            false,
            |_| 0,
            |_| {
                syncs += 1;
                Ok(())
            },
        )
        .unwrap();
    assert_eq!(syncs, 2);
    assert_eq!(removed, vec![FsId(2)]);
    assert!(ns.tree.spec(attached).is_none());
}

#[test]
fn reap_sync_failures_retains_volume_until_retry_succeeds() {
    let mut failures = ReapSyncFailures::new();
    assert!(failures.is_empty());

    // A clean sync never enters the failure table.
    assert_eq!(
        failures.record(FsId(2), Ok(())),
        ReapSyncOutcome::Synced { recovered: false }
    );
    assert!(failures.is_empty());

    // First failure reports first_failure = true and records errno; repeated same failure does not spam.
    assert_eq!(
        failures.record(FsId(3), Err(-errno::EIO)),
        ReapSyncOutcome::Failed {
            errno: -errno::EIO,
            first_failure: true,
        }
    );
    assert!(!failures.is_empty());
    assert_eq!(failures.last_error(FsId(3)), Some(-errno::EIO));
    assert_eq!(
        failures.record(FsId(3), Err(-errno::EIO)),
        ReapSyncOutcome::Failed {
            errno: -errno::EIO,
            first_failure: false,
        }
    );

    // A different error code logs again.
    assert_eq!(
        failures.record(FsId(3), Err(-errno::EROFS)),
        ReapSyncOutcome::Failed {
            errno: -errno::EROFS,
            first_failure: true,
        }
    );
    assert_eq!(failures.last_error(FsId(3)), Some(-errno::EROFS));

    // Subsequent success clears the record and reports recovery.
    assert_eq!(
        failures.record(FsId(3), Ok(())),
        ReapSyncOutcome::Synced { recovered: true }
    );
    assert!(failures.is_empty());
    assert_eq!(failures.last_error(FsId(3)), None);
}
