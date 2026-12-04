use std::{fs, io, path::Path};

use crate::{Entry, LinuxPlatform, Platform, parse, parse_mountinfo, parse_swaps};

use super::{ext4_image, scratch};

const MOUNTINFO: &str = "\
22 1 179:2 / / ro,noatime shared:1 - ext4 /dev/root ro,errors=remount-ro
30 22 179:4 / /data rw,noatime shared:2 - ext4 /dev/mmcblk0p4 rw
31 22 179:4 /var /var rw,relatime - ext4 /dev/mmcblk0p4 rw
40 22 0:45 / /tmp rw,nosuid - tmpfs tmpfs rw,size=262144k,mode=1777
41 22 8:1 / /mnt/my\\040disk rw - vfat /dev/sda1 rw
";

#[test]
fn mountinfo_parsing_handles_escapes() {
    let recs = parse_mountinfo(MOUNTINFO).unwrap();
    assert_eq!(recs.len(), 5);
    assert_eq!(recs[4].mount_point, Path::new("/mnt/my disk"));
    assert_eq!(recs[1].state.source_dev, (179, 4));
    assert_eq!(recs[2].state.root, Path::new("/var"));
    assert_eq!(recs[3].state.fstype, "tmpfs");
    assert_eq!(recs[3].state.mount_options, ["rw", "nosuid"]);
    assert_eq!(
        recs[3].state.super_options,
        ["rw", "size=262144k", "mode=1777"]
    );
    assert_eq!(
        parse_mountinfo("short line\n").unwrap_err().kind(),
        io::ErrorKind::InvalidData
    );
    assert_eq!(
        parse_mountinfo("1 2 x:y / / rw - ext4 a b\n")
            .unwrap_err()
            .kind(),
        io::ErrorKind::InvalidData
    );
    assert!(parse_mountinfo("1 2 0:1 / / rw shared:1 ext4 a b\n").is_err());
}

#[test]
fn swaps_are_parsed() {
    let s = parse_swaps(
        "Filename\t\t\t\tType\t\tSize\t\tUsed\t\tPriority\n/dev/mmcblk0p3\tpartition\t1048576\t0\t-2\n/a\\040b\tfile\t1\t0\t-3\n",
    );
    assert_eq!(s, [Path::new("/dev/mmcblk0p3"), Path::new("/a b")]);
    assert_eq!(parse_swaps("Filename Type\n").len(), 0);
    // Kernel-shaped row (mm/swapfile.c pads the escaped name with spaces):
    // a raw carriage return is part of the name.
    assert_eq!(
        parse_swaps("Filename\tType\n/swap\rfile                              file\t\t1\t0\t-2\n"),
        [Path::new("/swap\rfile")]
    );
}

struct Tree {
    _tmp: tempfile::TempDir,
    p: LinuxPlatform,
    root: std::path::PathBuf,
}

fn tree(mountinfo: &str, swaps: &str) -> Tree {
    let tmp = scratch();
    let root = tmp.path().to_owned();
    fs::write(root.join("mountinfo"), mountinfo).unwrap();
    fs::write(root.join("swaps"), swaps).unwrap();
    fs::create_dir_all(root.join("sys")).unwrap();
    fs::create_dir_all(root.join("dev")).unwrap();
    let p = LinuxPlatform::with_paths(
        root.join("mountinfo"),
        root.join("swaps"),
        root.join("sys"),
        root.join("dev"),
    )
    .with_regular_files();
    Tree { _tmp: tmp, p, root }
}

#[test]
fn linux_platform_inspects_mountinfo() {
    let t = tree(MOUNTINFO, "");
    let data = t.p.mounted(Path::new("/data")).unwrap().unwrap();
    assert_eq!(data.fstype, "ext4");
    assert!(t.p.mounted(Path::new("/nope")).unwrap().is_none());
    // The topmost (last) mount at a point wins.
    let t2 = tree(
        "1 0 1:1 / /x rw - ext4 a rw\n2 1 2:2 / /x rw - tmpfs b rw\n",
        "",
    );
    assert_eq!(
        t2.p.mounted(Path::new("/x")).unwrap().unwrap().fstype,
        "tmpfs"
    );
    // Backing: the longest mount point wins and the root is translated.
    let b =
        t.p.path_backing(Path::new("/var/lib/hatos/usr-local"))
            .unwrap();
    assert_eq!(b.source_dev, (179, 4));
    assert_eq!(b.root, Path::new("/var/lib/hatos/usr-local"));
    let b = t.p.path_backing(Path::new("/data/home")).unwrap();
    assert_eq!(b.root, Path::new("/home"));
    let b = t.p.path_backing(Path::new("/etc")).unwrap();
    assert_eq!(b.source_dev, (179, 2));
    assert_eq!(b.root, Path::new("/etc"));
    let none = tree("", "");
    assert_eq!(
        none.p.path_backing(Path::new("/x")).unwrap_err().kind(),
        io::ErrorKind::NotFound
    );
    let bad = tree("garbage\n", "");
    assert!(bad.p.mounted(Path::new("/")).is_err());
    let missing = LinuxPlatform::with_paths(
        "/nonexistent/m".into(),
        "/nonexistent/s".into(),
        "/n".into(),
        "/n".into(),
    );
    assert!(missing.mounted(Path::new("/")).is_err());
    assert!(missing.swap_active(Path::new("/dev/x")).is_err());
}

#[test]
fn a_non_utf8_swap_path_does_not_stop_the_swap_check() {
    use std::os::unix::ffi::OsStrExt;
    let t = tree("", "");
    let mut swaps =
        b"Filename\tType\n/swap\xff\tfile\t1\t0\t-3\n/dev/mmcblk0p3\tpartition\t1\t0\t-2\n"
            .to_vec();
    fs::write(t.root.join("swaps"), &swaps).unwrap();
    assert!(t.p.swap_active(Path::new("/dev/mmcblk0p3")).unwrap());
    assert!(!t.p.swap_active(Path::new("/dev/mmcblk0p2")).unwrap());
    swaps.truncate(swaps.len() - "/dev/mmcblk0p3\tpartition\t1\t0\t-2\n".len());
    assert_eq!(
        crate::parse_swaps_bytes(&swaps),
        [Path::new(std::ffi::OsStr::from_bytes(b"/swap\xff"))]
    );
}

#[test]
fn a_non_utf8_mount_point_does_not_stop_inspection() {
    let t = tree("", "");
    let mut bytes = b"22 1 179:2 / / ro - ext4 /dev/root ro\n".to_vec();
    bytes.extend_from_slice(b"23 22 8:1 / /mnt/\xff\xfe rw - vfat /dev/sda1 rw\n");
    bytes.extend_from_slice(b"30 22 179:4 / /data rw,noatime - ext4 /dev/mmcblk0p4 rw\n");
    fs::write(t.root.join("mountinfo"), bytes).unwrap();
    let data = t.p.mounted(Path::new("/data")).unwrap().unwrap();
    assert_eq!(data.source_dev, (179, 4));
    let odd =
        Path::new(<std::ffi::OsStr as std::os::unix::ffi::OsStrExt>::from_bytes(b"/mnt/\xff\xfe"));
    assert_eq!(t.p.mounted(odd).unwrap().unwrap().fstype, "vfat");
}

#[test]
fn a_raw_carriage_return_stays_inside_its_mount_point() {
    // Linux escapes only space, tab, newline and backslash in paths
    // (fs/proc_namespace.c), so other control bytes arrive raw.
    let recs = crate::parse_mountinfo_bytes(
        b"22 1 179:2 / / ro - ext4 /dev/root ro\n23 22 8:1 / /mnt/with\rreturn rw,noatime - vfat /dev/sda1 rw\n",
    )
    .unwrap();
    assert_eq!(recs[1].mount_point, Path::new("/mnt/with\rreturn"));
    assert_eq!(recs[1].state.mount_options, ["rw", "noatime"]);
    assert_eq!(recs[1].state.fstype, "vfat");
}

#[test]
fn the_tmpfs_default_is_half_of_memtotal_in_pages() {
    let t = tree("", "");
    let meminfo = t.root.join("meminfo");
    fs::write(&meminfo, "MemTotal:         948012 kB\nMemFree:  1 kB\n").unwrap();
    let p = t.p.clone().with_meminfo(meminfo.clone());
    let d = p.tmpfs_default().unwrap().unwrap();
    assert!(d.page_size.is_power_of_two() && d.page_size >= 4096);
    assert_eq!(d.max_pages, 948_012 * 1024 / d.page_size / 2);
    // No MemTotal line, or no file: unknown, not an error.
    fs::write(&meminfo, "MemFree: 1 kB\n").unwrap();
    assert_eq!(p.tmpfs_default().unwrap(), None);
    let gone = t.p.clone().with_meminfo(t.root.join("absent"));
    assert_eq!(gone.tmpfs_default().unwrap(), None);
}

#[test]
fn a_symlinked_target_finds_the_mount_on_its_real_directory() {
    let t = tree("", "");
    let real = fs::canonicalize(&t.root).unwrap().join("real");
    fs::create_dir_all(real.join("sub")).unwrap();
    let link = t.root.join("link");
    std::os::unix::fs::symlink(&real, &link).unwrap();
    fs::write(
        t.root.join("mountinfo"),
        format!(
            "22 1 179:2 / / rw - ext4 /dev/root rw\n30 22 179:4 / {} rw - ext4 /dev/x rw\n",
            real.display()
        ),
    )
    .unwrap();
    assert_eq!(
        t.p.mounted(&link).unwrap().unwrap().source_dev,
        (179, 4),
        "Linux mounts on the resolved directory and lists that"
    );
    let b = t.p.path_backing(&link.join("sub")).unwrap();
    assert_eq!((b.source_dev, b.root), ((179, 4), "/sub".into()));
    // A target that does not exist yet is looked up as spelled.
    assert!(t.p.mounted(&t.root.join("absent")).unwrap().is_none());
}

#[test]
fn mounts_hidden_by_an_overmount_are_ignored() {
    // A at /mnt, C at /mnt/sub on A, then B covers /mnt: C is no longer reachable.
    let t = tree(
        "22 1 179:2 / / rw - ext4 /dev/root rw\n\
         30 22 179:4 / /mnt rw - ext4 a rw\n\
         31 30 179:5 / /mnt/sub rw - ext4 c rw\n\
         32 30 179:6 / /mnt rw - ext4 b rw\n",
        "",
    );
    assert!(t.p.mounted(Path::new("/mnt/sub")).unwrap().is_none());
    assert_eq!(
        t.p.mounted(Path::new("/mnt")).unwrap().unwrap().source_dev,
        (179, 6)
    );
    let b = t.p.path_backing(Path::new("/mnt/sub/x")).unwrap();
    assert_eq!((b.source_dev, b.root), ((179, 6), "/sub/x".into()));
    // A mount made on top of B at /mnt/sub is visible again.
    let t = tree(
        "22 1 179:2 / / rw - ext4 /dev/root rw\n\
         30 22 179:4 / /mnt rw - ext4 a rw\n\
         31 30 179:5 / /mnt/sub rw - ext4 c rw\n\
         32 30 179:6 / /mnt rw - ext4 b rw\n\
         33 32 179:7 / /mnt/sub rw - ext4 d rw\n",
        "",
    );
    assert_eq!(
        t.p.mounted(Path::new("/mnt/sub"))
            .unwrap()
            .unwrap()
            .source_dev,
        (179, 7)
    );
}

#[test]
fn a_mount_hidden_by_a_later_mount_on_an_ancestor_is_ignored() {
    // C at /mnt/sub first, then B at /mnt: both are children of the root
    // mount (the kernel does not reparent C), but a lookup of /mnt/sub now
    // walks into B, so C is unreachable.
    let t = tree(
        "22 1 179:2 / / rw - ext4 root rw\n\
         30 22 179:5 / /mnt/sub rw - ext4 old rw\n\
         31 22 179:6 / /mnt rw - ext4 new rw\n\
         32 30 179:8 / /mnt/sub/deep rw - ext4 below rw\n",
        "",
    );
    assert!(t.p.mounted(Path::new("/mnt/sub")).unwrap().is_none());
    assert!(t.p.mounted(Path::new("/mnt/sub/deep")).unwrap().is_none());
    let b = t.p.path_backing(Path::new("/mnt/sub/x")).unwrap();
    assert_eq!((b.source_dev, b.root), ((179, 6), "/sub/x".into()));
    // The same hiding applies below a stacked mount: D is stacked on C, and
    // C's sibling B covers /mnt, so D is unreachable too.
    let t = tree(
        "22 1 179:2 / / rw - ext4 root rw\n\
         30 22 179:5 / /mnt/sub rw - ext4 old rw\n\
         33 30 179:9 / /mnt/sub rw - ext4 stacked rw\n\
         31 22 179:6 / /mnt rw - ext4 new rw\n",
        "",
    );
    assert!(t.p.mounted(Path::new("/mnt/sub")).unwrap().is_none());
    // Control: a new /mnt/sub mount made on B (parent 31) is visible.
    let t = tree(
        "22 1 179:2 / / rw - ext4 root rw\n\
         30 22 179:5 / /mnt/sub rw - ext4 old rw\n\
         31 22 179:6 / /mnt rw - ext4 new rw\n\
         34 31 179:7 / /mnt/sub rw - ext4 fresh rw\n",
        "",
    );
    assert_eq!(
        t.p.mounted(Path::new("/mnt/sub"))
            .unwrap()
            .unwrap()
            .source_dev,
        (179, 7)
    );
    // A sibling on an unrelated path or a longer name hides nothing.
    let t = tree(
        "22 1 179:2 / / rw - ext4 root rw\n\
         30 22 179:5 / /mnt/sub rw - ext4 old rw\n\
         31 22 179:6 / /mn rw - ext4 a rw\n\
         35 22 179:10 / /mnt/subx rw - ext4 b rw\n",
        "",
    );
    assert_eq!(
        t.p.mounted(Path::new("/mnt/sub"))
            .unwrap()
            .unwrap()
            .source_dev,
        (179, 5)
    );
}

#[test]
fn linux_platform_swaps_rdev_and_resolve() {
    let t = tree(
        "",
        "Filename Type Size Used Priority\n/dev/mmcblk0p3 partition 1 0 -2\n",
    );
    assert!(t.p.swap_active(Path::new("/dev/mmcblk0p3")).unwrap());
    assert!(!t.p.swap_active(Path::new("/dev/mmcblk0p9")).unwrap());
    // A symlink to the active node counts as active.
    let node = t.root.join("dev/real");
    fs::write(&node, "").unwrap();
    fs::write(
        t.root.join("swaps"),
        format!("Filename\n{} partition 1 0 -2\n", node.display()),
    )
    .unwrap();
    std::os::unix::fs::symlink(&node, t.root.join("dev/link")).unwrap();
    assert!(t.p.swap_active(&t.root.join("dev/link")).unwrap());
    assert_eq!(t.p.rdev(&node).unwrap(), (0, 0));
    assert!(t.p.rdev(&t.root.join("nothing")).is_err());
    assert!(t.p.resolve("LABEL=x").is_err());
    assert_eq!(t.p.resolve("/dev/x").unwrap(), Path::new("/dev/x"));
}

#[test]
fn linux_platform_mkdir_and_failing_syscalls() {
    let mut t = tree("", "");
    let d = t.root.join("a/b/c");
    t.p.mkdir_all(&d).unwrap();
    assert!(d.is_dir());
    let missing = t.root.join("no/such/target");
    let entry: Entry = parse("/nonexistent/src /x none bind,nodev 0 0\n")
        .unwrap()
        .remove(0);
    let mut bind = entry.clone();
    bind.target = missing.clone();
    assert!(t.p.mount(Path::new("/nonexistent/src"), &bind).is_err());
    let mut tmp = parse("tmpfs /x tmpfs mode=1777 0 0\n").unwrap().remove(0);
    tmp.target = missing;
    assert!(t.p.mount(Path::new("tmpfs"), &tmp).is_err());
    assert!(t.p.swapon(&t.root.join("swaps")).is_err());
    // An interior NUL cannot be passed to the kernel.
    let mut nul = tmp.clone();
    nul.data = "a\0b".into();
    assert_eq!(
        t.p.mount(Path::new("tmpfs"), &nul).unwrap_err().kind(),
        io::ErrorKind::InvalidInput
    );
}

#[test]
fn linux_platform_checks_a_block_node() {
    let mut t = tree("", "");
    let img = ext4_image(&t.root, "hatos-data");
    // A regular file has st_rdev 0, so its sysfs entry is 0:0.
    let size = t.root.join("sys/mmcblk0p4/size");
    fs::create_dir_all(size.parent().unwrap()).unwrap();
    fs::write(size.with_file_name("dev"), "0:0\n").unwrap();
    let node = t.root.join("dev/node");
    fs::copy(&img, &node).unwrap();
    fs::write(&size, "32768\n").unwrap(); // 16 MiB in sectors
    t.p.check_ext4(&node, Some("hatos-data"), false).unwrap();
    let err = t.p.check_ext4(&node, Some("other"), false).unwrap_err();
    assert!(err.to_string().contains("does not match"), "{err}");
    fs::write(&size, "8\n").unwrap();
    assert!(t.p.check_ext4(&node, None, false).is_err());
    fs::write(&size, "junk\n").unwrap();
    assert!(t.p.check_ext4(&node, None, false).is_err());
    assert!(
        t.p.check_ext4(&t.root.join("dev/absent"), None, false)
            .is_err()
    );
}

#[test]
fn linux_platform_ensures_a_layout() {
    let mut t = tree("", "");
    let layout = crate::parse_layout(super::SHIPPED_LAYOUT).unwrap();
    let data = t.root.join("data");
    fs::create_dir_all(&data).unwrap();
    let report = t.p.ensure_layout(&data, &layout).unwrap();
    assert_eq!(report.created.len(), 8);
    assert!(data.join("var/log").is_dir());
}

// ---- the production mount(2) boundary (findings 1 and 2) ----

use crate::platform::{MountCall, MountSys, mount_entry, mount_plan};

/// Records the kernel calls and can fail one of them.
#[derive(Default)]
struct RecSys {
    calls: Vec<(String, libc::c_ulong, Option<String>)>,
    fail_on: Option<usize>,
    fail_umount: bool,
}

impl MountSys for RecSys {
    fn mount(&mut self, _: &Path, target: &Path, call: &MountCall) -> io::Result<()> {
        self.calls.push((
            format!("mount {}", target.display()),
            call.flags,
            call.data.clone(),
        ));
        if self.fail_on == Some(self.calls.len() - 1) {
            return Err(io::Error::from_raw_os_error(libc::EPERM));
        }
        Ok(())
    }
    fn umount(&mut self, target: &Path) -> io::Result<()> {
        self.calls
            .push((format!("umount {}", target.display()), 0, None));
        if self.fail_umount {
            return Err(io::Error::from_raw_os_error(libc::EBUSY));
        }
        Ok(())
    }
}

fn entry(line: &str) -> Entry {
    parse(line).unwrap().remove(0)
}

#[test]
fn ordinary_mount_passes_every_per_mount_flag() {
    let e = entry("LABEL=hatos-data /data ext4 noatime,nosuid,nodev,noexec,ro,nofail 0 0\n");
    let mut sys = RecSys::default();
    mount_entry(&mut sys, Path::new("/dev/mmcblk0p4"), &e).unwrap();
    let want =
        libc::MS_RDONLY | libc::MS_NOATIME | libc::MS_NOSUID | libc::MS_NODEV | libc::MS_NOEXEC;
    assert_eq!(sys.calls, vec![("mount /data".to_owned(), want, None)]);
    // The shipped /data entry keeps `noatime` (a second run must match it).
    let shipped = parse(super::SHIPPED_FSTAB).unwrap();
    let data = shipped
        .iter()
        .find(|e| e.target == Path::new("/data"))
        .unwrap();
    assert_eq!(mount_plan(data)[0].flags, libc::MS_NOATIME);
}

#[test]
fn bind_mount_sets_exactly_the_requested_flags() {
    // A plain bind of a noatime mount must clear the inherited `noatime`.
    let plain = entry("/data/home /home none bind 0 0\n");
    let mut sys = RecSys::default();
    mount_entry(&mut sys, Path::new("/data/home"), &plain).unwrap();
    assert_eq!(
        sys.calls,
        vec![
            ("mount /home".to_owned(), libc::MS_BIND, None),
            (
                "mount /home".to_owned(),
                libc::MS_BIND | libc::MS_REMOUNT | libc::MS_RELATIME,
                None
            ),
        ]
    );
    let flagged = entry("/data/home /home none bind,ro,nosuid 0 0\n");
    let mut sys = RecSys::default();
    mount_entry(&mut sys, Path::new("/data/home"), &flagged).unwrap();
    assert_eq!(
        sys.calls[1].1,
        libc::MS_BIND | libc::MS_REMOUNT | libc::MS_RDONLY | libc::MS_NOSUID | libc::MS_RELATIME
    );
    // An entry that asks for noatime gets exactly that, not relatime.
    let noatime = entry("/data/home /home none bind,noatime 0 0\n");
    assert_eq!(
        mount_plan(&noatime)[1].flags,
        libc::MS_BIND | libc::MS_REMOUNT | libc::MS_NOATIME
    );
}

#[test]
fn failed_flag_remount_undoes_the_new_bind() {
    let e = entry("/data/home /home none bind 0 0\n");
    let mut sys = RecSys {
        fail_on: Some(1),
        ..RecSys::default()
    };
    let err = mount_entry(&mut sys, Path::new("/data/home"), &e).unwrap_err();
    assert_eq!(err.raw_os_error(), Some(libc::EPERM));
    assert_eq!(sys.calls.last().unwrap().0, "umount /home");
    // A failed first call installs nothing, so nothing is undone.
    let mut sys = RecSys {
        fail_on: Some(0),
        ..RecSys::default()
    };
    mount_entry(&mut sys, Path::new("/data/home"), &e).unwrap_err();
    assert_eq!(sys.calls.len(), 1);
    // A failed undo is reported with the original error.
    let mut sys = RecSys {
        fail_on: Some(1),
        fail_umount: true,
        ..RecSys::default()
    };
    let err = mount_entry(&mut sys, Path::new("/data/home"), &e).unwrap_err();
    assert!(
        err.to_string().contains("removing the new mount failed"),
        "{err}"
    );
}

/// A model of the kernel's flag bookkeeping (`do_mount`): a new bind inherits
/// the flags of the mount it was made from; a remount replaces the per-mount
/// flags, except that it keeps the existing atime mode when it names none.
#[derive(Default)]
struct KernelModel {
    flags: std::collections::BTreeMap<std::path::PathBuf, libc::c_ulong>,
}

impl MountSys for KernelModel {
    fn mount(&mut self, source: &Path, target: &Path, call: &MountCall) -> io::Result<()> {
        let per_mount =
            libc::MS_RDONLY | libc::MS_NOATIME | libc::MS_NOSUID | libc::MS_NODEV | libc::MS_NOEXEC;
        let atime_named = libc::MS_NOATIME | libc::MS_RELATIME | libc::MS_STRICTATIME;
        let have = if call.flags & libc::MS_REMOUNT != 0 {
            let kept = if call.flags & atime_named == 0 {
                self.flags.get(target).copied().unwrap_or(0) & libc::MS_NOATIME
            } else {
                call.flags & libc::MS_NOATIME
            };
            (call.flags & per_mount & !libc::MS_NOATIME) | kept
        } else if call.flags & libc::MS_BIND != 0 {
            self.flags
                .iter()
                .filter(|(m, _)| source.starts_with(m))
                .max_by_key(|(m, _)| m.components().count())
                .map_or(0, |(_, f)| *f)
        } else {
            call.flags & per_mount
        };
        self.flags.insert(target.to_owned(), have);
        Ok(())
    }
    fn umount(&mut self, target: &Path) -> io::Result<()> {
        self.flags.remove(target);
        Ok(())
    }
}

#[test]
fn shipped_fstab_mounts_match_on_the_second_run() {
    use super::fake::{DATA_DEV, Fake, state};
    let entries = parse(super::SHIPPED_FSTAB).unwrap();
    let mut model = KernelModel::default();
    let mut fake = Fake::booted();
    for e in entries
        .iter()
        .filter(|e| e.target == Path::new("/data") || e.flags & libc::MS_BIND != 0)
    {
        let source = if e.flags & libc::MS_BIND != 0 {
            std::path::PathBuf::from(&e.spec)
        } else {
            "/dev/mmcblk0p4".into()
        };
        mount_entry(&mut model, &source, e).unwrap();
        // Render what mountinfo would show for the model's flags.
        let have = model.flags[&e.target];
        let mut opts = vec![if have & libc::MS_RDONLY != 0 {
            "ro"
        } else {
            "rw"
        }];
        for (bit, name) in [
            (libc::MS_NOSUID, "nosuid"),
            (libc::MS_NODEV, "nodev"),
            (libc::MS_NOEXEC, "noexec"),
            (libc::MS_NOATIME, "noatime"),
        ] {
            if have & bit != 0 {
                opts.push(name);
            }
        }
        let root = if e.flags & libc::MS_BIND != 0 {
            fake.path_backing(&source).unwrap().root
        } else {
            "/".into()
        };
        fake.mounts.insert(
            e.target.clone(),
            state(DATA_DEV, root.to_str().unwrap(), "ext4", &opts, &["rw"]),
        );
        let st = fake.mounts[&e.target].clone();
        assert_eq!(
            crate::matches(e, &st, &fake).unwrap(),
            crate::Match::Same,
            "{}",
            e.target.display()
        );
    }
}

#[test]
fn check_ext4_finds_geometry_by_dev_in_sys_class_block() {
    let mut t = tree("", "");
    let img = ext4_image(&t.root, "hatos-data");
    // The node's name matches a decoy sysfs entry (other dev, far too small);
    // the real entry has another name and `dev` equal to the node's 0:0.
    fs::create_dir_all(t.root.join("sys/mmcblk0p9")).unwrap();
    fs::write(t.root.join("sys/mmcblk0p9/dev"), "179:9\n").unwrap();
    fs::write(t.root.join("sys/mmcblk0p9/size"), "8\n").unwrap();
    fs::create_dir_all(t.root.join("sys/sdz1")).unwrap();
    fs::write(t.root.join("sys/sdz1/dev"), "0:0\n").unwrap();
    fs::write(t.root.join("sys/sdz1/size"), "32768\n").unwrap();
    let node = t.root.join("dev/some-other-name");
    fs::copy(&img, &node).unwrap();
    let alias = t.root.join("dev/mmcblk0p9");
    std::os::unix::fs::symlink(&node, &alias).unwrap();
    t.p.check_ext4(&node, Some("hatos-data"), false).unwrap();
    t.p.check_ext4(&alias, Some("hatos-data"), false).unwrap();
    // No entry with the node's major:minor: refused, whatever its name.
    fs::remove_dir_all(t.root.join("sys/sdz1")).unwrap();
    assert!(t.p.check_ext4(&alias, None, false).is_err());
}

#[test]
fn check_ext4_refuses_non_block_nodes_without_blocking() {
    let t = tree("", "");
    let fifo = t.root.join("dev/fifo");
    assert!(
        std::process::Command::new("mkfifo")
            .arg(&fifo)
            .status()
            .unwrap()
            .success()
    );
    let (tx, rx) = std::sync::mpsc::channel();
    let mut p = t.p.clone();
    let path = fifo.clone();
    // Without O_NONBLOCK the open would wait for a writer forever.
    std::thread::spawn(move || {
        let _ = tx.send(p.check_ext4(&path, None, false));
    });
    let err = rx
        .recv_timeout(std::time::Duration::from_secs(10))
        .expect("a FIFO source must not block")
        .unwrap_err();
    assert!(err.to_string().contains("not a block device"), "{err}");
    // A regular file is refused too unless the test seam allows it.
    let plain = t.root.join("dev/plain");
    fs::write(&plain, "x").unwrap();
    let mut prod = LinuxPlatform::with_paths(
        t.root.join("mountinfo"),
        t.root.join("swaps"),
        t.root.join("sys"),
        t.root.join("dev"),
    );
    let err = prod.check_ext4(&plain, None, false).unwrap_err();
    assert!(err.to_string().contains("not a block device"), "{err}");
}
