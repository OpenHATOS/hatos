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
    );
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
    fs::create_dir_all(t.root.join("sys/node")).unwrap();
    let node = t.root.join("dev/node");
    fs::copy(&img, &node).unwrap();
    fs::write(t.root.join("sys/node/size"), "32768\n").unwrap(); // 16 MiB in sectors
    t.p.check_ext4(&node, Some("hatos-data"), false).unwrap();
    let err = t.p.check_ext4(&node, Some("other"), false).unwrap_err();
    assert!(err.to_string().contains("does not match"), "{err}");
    fs::write(t.root.join("sys/node/size"), "8\n").unwrap();
    assert!(t.p.check_ext4(&node, None, false).is_err());
    fs::write(t.root.join("sys/node/size"), "junk\n").unwrap();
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
