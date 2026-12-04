use std::path::{Path, PathBuf};

use crate::{ApplyReport, Entry, LayoutInput, Match, apply, matches, parse, parse_layout, run};

use super::{
    SHIPPED_FSTAB, SHIPPED_LAYOUT,
    fake::{BOOT_DEV, DATA_DEV, Fake, SWAP_DEV, state},
    scratch,
};

fn entries(text: &str) -> Vec<Entry> {
    parse(text).unwrap()
}

fn shipped() -> Vec<Entry> {
    entries(SHIPPED_FSTAB)
}

fn go(f: &mut Fake, e: &[Entry]) -> (ApplyReport, String) {
    let mut log = Vec::new();
    let r = apply(e, LayoutInput::Absent, f, &mut log);
    (r, String::from_utf8(log).unwrap())
}

#[test]
fn correct_existing_mount_is_skipped() {
    let mut f = Fake::booted();
    f.mounts.insert(
        "/data".into(),
        state(DATA_DEV, "/", "ext4", &["rw", "noatime"], &["rw"]),
    );
    let e = entries("LABEL=hatos-data /data ext4 defaults,noatime 0 2\n");
    let (r, log) = go(&mut f, &e);
    assert!(log.contains("HATOS mount: /data already mounted"), "{log}");
    assert_eq!(f.count("mount "), 0);
    assert_eq!(r.already, 1);
    assert!(log.contains("HATOS mount: nothing to do"));
}

#[test]
fn conflicting_existing_mount_is_an_error() {
    let mut f = Fake::booted();
    f.mounts.insert(
        "/data".into(),
        state((0, 45), "/", "tmpfs", &["rw"], &["rw"]),
    );
    let e = entries(
        "LABEL=hatos-data /data ext4 defaults,noatime 0 2\ntmpfs /tmp tmpfs mode=1777 0 0\n",
    );
    let (r, log) = go(&mut f, &e);
    assert!(
        log.contains("HATOS mount: /data has tmpfs from 0:45, expected ext4 from 179:4"),
        "{log}"
    );
    assert_eq!(r.failures.len(), 1);
    assert_eq!(mounts_at(&f, "/data"), 0, "{:?}", f.calls);
    assert_eq!(
        f.mounts[Path::new("/data")],
        state((0, 45), "/", "tmpfs", &["rw"], &["rw"]),
        "the conflicting mount is left as it was"
    );
    // The independent entry still ran.
    assert_eq!(f.count("mount tmpfs /tmp"), 1);
}

/// `mount` calls whose target (the last word) is `target`.
fn mounts_at(f: &Fake, target: &str) -> usize {
    f.calls
        .iter()
        .filter(|c| c.starts_with("mount ") && c.rsplit(' ').next() == Some(target))
        .count()
}

#[test]
fn mount_counting_is_by_target() {
    let mut f = Fake::booted();
    f.calls.push("mount /dev/mmcblk0p4 /data".to_owned());
    f.calls.push("mount /data/home /home".to_owned());
    assert_eq!(mounts_at(&f, "/data"), 1);
    assert_eq!(mounts_at(&f, "/home"), 1);
}

#[test]
fn a_block_mount_of_a_subtree_is_a_conflict() {
    let mut f = Fake::booted();
    f.mounts.insert(
        "/data".into(),
        state(DATA_DEV, "/home", "ext4", &["rw", "noatime"], &["rw"]),
    );
    let e = entries("LABEL=hatos-data /data ext4 defaults,noatime 0 2\n");
    let (r, log) = go(&mut f, &e);
    assert_eq!(r.failures.len(), 1, "{log}");
    assert!(log.contains("root /home"), "{log}");
    assert_eq!(mounts_at(&f, "/data"), 0);
}

#[test]
fn existing_mount_with_wrong_flags_is_an_error() {
    let mut f = Fake::booted();
    f.mounts.insert(
        "/data".into(),
        state(DATA_DEV, "/", "ext4", &["rw", "relatime"], &["rw"]),
    );
    let e = entries("LABEL=hatos-data /data ext4 defaults,noatime 0 2\n");
    let (r, log) = go(&mut f, &e);
    assert!(log.contains("differing mount flags (noatime)"), "{log}");
    assert_eq!(f.count("mount "), 0, "never an automatic remount");
    assert_eq!(r.failures.len(), 1);

    let mut f = Fake::booted();
    let e = entries("LABEL=hatos-data / ext4 ro,noatime 0 1\n");
    f.mounts.insert(
        "/".into(),
        state(DATA_DEV, "/", "ext4", &["rw", "noatime"], &["rw"]),
    );
    let (_, log) = go(&mut f, &e);
    assert!(log.contains("differing mount flags (ro)"), "{log}");
}

#[test]
fn active_swap_is_not_enabled_again() {
    let mut f = Fake::booted();
    f.swaps.insert("/dev/mmcblk0p3".into());
    let e = entries("LABEL=hatos-swap none swap defaults,nofail 0 0\n");
    let (r, log) = go(&mut f, &e);
    assert_eq!(f.count("swapon"), 0);
    assert!(
        log.contains("swap LABEL=hatos-swap already active"),
        "{log}"
    );
    assert_eq!(r.already, 1);
}

#[test]
fn missing_bind_sources_are_created() {
    let mut f = Fake::booted();
    let (_, _) = go(&mut f, &shipped());
    for p in [
        "/data/home",
        "/home",
        "/data/var",
        "/var",
        "/var/lib/hatos/usr-local",
        "/usr/local",
        "/boot",
        "/tmp",
    ] {
        assert_eq!(
            f.calls
                .iter()
                .filter(|c| **c == format!("mkdir {p}"))
                .count(),
            1,
            "{p} in {:?}",
            f.calls
        );
    }
    assert_eq!(f.count("mkdir none"), 0, "swap has no target directory");
    assert!(f.index("mkdir /data/home") < f.index("mount /data/home /home"));
}

#[test]
fn nofail_failure_continues() {
    let mut f = Fake::booted();
    f.mount_errors.insert("/boot".into(), libc::EIO);
    let (r, log) = go(&mut f, &shipped());
    assert!(log.contains("HATOS mount: /boot skipped: "), "{log}");
    assert_eq!(r.skipped, vec![PathBuf::from("/boot")]);
    assert_eq!(r.failures.len(), 0);
    assert!(f.mounts.contains_key(Path::new("/data")));
    // A label that is not on the card is also skipped.
    let mut f = Fake::booted();
    f.labels.remove("LABEL=HATOS-BOOT");
    let (r, log) = go(&mut f, &shipped());
    assert!(
        log.contains("/boot skipped: no partition for LABEL=HATOS-BOOT"),
        "{log}"
    );
    assert_eq!(r.failures.len(), 0);
}

#[test]
fn required_failure_skips_dependents_and_continues_independent_entries() {
    let mut f = Fake::booted();
    f.mount_errors.insert("/data".into(), libc::EIO);
    let (r, log) = go(&mut f, &shipped());
    assert_eq!(r.failures.len(), 1);
    assert_eq!(r.failures[0].0, Path::new("/data"));
    let skipped: Vec<_> = r
        .skipped_dependents
        .iter()
        .map(|p| p.to_str().unwrap())
        .collect();
    assert_eq!(skipped, ["/home", "/var", "/usr/local", "/etc/local"]);
    assert!(
        log.contains("HATOS mount: /home skipped: /data unavailable"),
        "{log}"
    );
    assert!(
        log.contains("HATOS mount: /usr/local skipped: /var unavailable"),
        "{log}"
    );
    assert_eq!(f.count("mount tmpfs /tmp"), 1);
    assert_eq!(f.count("swapon"), 1);
    assert!(!r.is_success());
}

#[test]
fn enodev_vfat_is_skipped_when_nofail() {
    let mut f = Fake::booted();
    f.mount_errors.insert("/boot".into(), libc::ENODEV);
    f.swapon_error = Some(libc::ENOSYS);
    let (r, log) = go(&mut f, &shipped());
    assert!(log.contains("HATOS mount: /boot skipped: "), "{log}");
    assert!(log.contains("HATOS mount: none skipped: "), "{log}");
    assert_eq!(r.skipped.len(), 2);
    assert!(r.is_success());
}

#[test]
fn a_required_swap_failure_is_a_failure() {
    let mut f = Fake::booted();
    f.swapon_error = Some(libc::EINVAL);
    let e = entries("LABEL=hatos-swap none swap defaults 0 0\n");
    let (r, log) = go(&mut f, &e);
    assert!(log.contains("HATOS mount: none failed: "), "{log}");
    assert_eq!(r.failures.len(), 1);
}

#[test]
fn ext4_entries_run_the_superblock_check_first() {
    let mut f = Fake::booted();
    go(&mut f, &shipped());
    assert!(
        f.index("check /dev/mmcblk0p4 hatos-data ro=false") < f.index("mount /dev/mmcblk0p4 /data")
    );
    assert_eq!(f.count("check"), 1, "only ext4 entries are checked");

    let mut f = Fake::booted();
    f.refuse.insert("/dev/mmcblk0p4".into());
    let (r, log) = go(&mut f, &shipped());
    assert!(
        log.contains("HATOS mount: /data failed: HATOS mount: refused"),
        "{log}"
    );
    assert_eq!(f.count("mount /dev/mmcblk0p4"), 0);
    assert_eq!(r.skipped_dependents.len(), 4);

    let mut f = Fake::booted();
    go(&mut f, &entries("LABEL=hatos-data /data ext4 ro 0 0\n"));
    assert_eq!(f.count("check /dev/mmcblk0p4 hatos-data ro=true"), 1);
    let mut f = Fake::booted();
    go(&mut f, &entries("/dev/mmcblk0p4 /data ext4 defaults 0 0\n"));
    assert_eq!(f.count("check /dev/mmcblk0p4 - ro=false"), 1);
}

#[test]
fn a_fifo_ext4_source_fails_its_entry_and_later_entries_still_run() {
    let tmp = super::scratch();
    let fifo = tmp.path().join("fifo");
    assert!(
        std::process::Command::new("mkfifo")
            .arg(&fifo)
            .status()
            .unwrap()
            .success()
    );
    let text = format!(
        "{} /data ext4 defaults 0 0\ntmpfs /tmp tmpfs nosuid 0 0\n",
        fifo.display()
    );
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let mut f = Fake::booted();
        f.real_check = Some(crate::LinuxPlatform::new());
        let (r, log) = go(&mut f, &entries(&text));
        let _ = tx.send((r.failures.len(), log, f.count("mount tmpfs /tmp")));
    });
    let (failures, log, tmpfs_mounts) = rx
        .recv_timeout(std::time::Duration::from_secs(10))
        .expect("a FIFO source must not block the run");
    assert_eq!(failures, 1, "{log}");
    assert!(log.contains("not a block device"), "{log}");
    assert_eq!(tmpfs_mounts, 1, "{log}");
}

#[test]
fn inspection_error_propagates() {
    let mut f = Fake::booted();
    f.inspect_error = true;
    let mut log = Vec::new();
    assert!(
        apply(&shipped(), LayoutInput::Absent, &mut f, &mut log)
            .inspection_error
            .is_some()
    );
    assert_eq!(f.count("mount "), 0);
}

#[test]
fn tmpfs_matches_by_type_and_options() {
    let f = Fake::booted();
    let e = &entries("tmpfs /tmp tmpfs mode=1777,size=256m 0 0\n")[0];
    let ok = state(
        (0, 45),
        "/",
        "tmpfs",
        &["rw"],
        &["rw", "size=262144k", "mode=1777"],
    );
    assert_eq!(matches(e, &ok, &f).unwrap(), Match::Same);
    let wrong_size = state(
        (0, 45),
        "/",
        "tmpfs",
        &["rw"],
        &["rw", "size=1024k", "mode=1777"],
    );
    assert!(
        matches!(matches(e, &wrong_size, &f).unwrap(), Match::Conflict(m) if m.contains("size=256m"))
    );
    let missing = state((0, 45), "/", "tmpfs", &["rw"], &["rw"]);
    assert!(matches!(
        matches(e, &missing, &f).unwrap(),
        Match::Conflict(_)
    ));
    let other = state(DATA_DEV, "/", "ext4", &["rw"], &["rw"]);
    assert!(
        matches!(matches(e, &other, &f).unwrap(), Match::Conflict(m) if m.contains("expected tmpfs"))
    );
    // Sizes with other suffixes normalise too.
    let g = &entries("tmpfs /t tmpfs size=1g 0 0\n")[0];
    let gs = state((0, 45), "/", "tmpfs", &["rw"], &["size=1048576k"]);
    assert_eq!(matches(g, &gs, &f).unwrap(), Match::Same);
    let b = &entries("tmpfs /t tmpfs size=4096 0 0\n")[0];
    let bs = state((0, 45), "/", "tmpfs", &["rw"], &["size=4k"]);
    assert_eq!(matches(b, &bs, &f).unwrap(), Match::Same);
    let odd = &entries("tmpfs /t tmpfs size=50% 0 0\n")[0];
    let os = state((0, 45), "/", "tmpfs", &["rw"], &["size=50%"]);
    assert_eq!(matches(odd, &os, &f).unwrap(), Match::Same);
}

#[test]
fn bind_matches_by_backing_device_and_translated_root() {
    let mut f = Fake::booted();
    f.mounts.insert(
        "/data".into(),
        state(DATA_DEV, "/", "ext4", &["rw", "noatime"], &["rw"]),
    );
    f.mounts.insert(
        "/var".into(),
        state(DATA_DEV, "/var", "ext4", &["rw"], &["rw"]),
    );
    let e = &entries("/var/lib/hatos/usr-local /usr/local none bind 0 0\n")[0];
    let good = state(
        DATA_DEV,
        "/var/lib/hatos/usr-local",
        "ext4",
        &["rw"],
        &["rw"],
    );
    assert_eq!(matches(e, &good, &f).unwrap(), Match::Same);
    // Same device but the wrong directory.
    let wrong_root = state(DATA_DEV, "/var/lib/other", "ext4", &["rw"], &["rw"]);
    assert!(
        matches!(matches(e, &wrong_root, &f).unwrap(), Match::Conflict(m) if m.contains("expected bind of /var/lib/hatos/usr-local"))
    );
    let wrong_dev = state(ROOT, "/var/lib/hatos/usr-local", "ext4", &["rw"], &["rw"]);
    assert!(matches!(
        matches(e, &wrong_dev, &f).unwrap(),
        Match::Conflict(_)
    ));
    // A swap entry has no mount to match.
    let s = &entries("LABEL=hatos-swap none swap defaults 0 0\n")[0];
    assert!(matches!(matches(s, &good, &f).unwrap(), Match::Conflict(_)));
}

const ROOT: (u32, u32) = super::fake::ROOT_DEV;

#[test]
fn applying_the_shipped_fstab_twice_is_a_no_op() {
    let mut f = Fake::booted();
    let (first, _) = go(&mut f, &shipped());
    assert_eq!(first.applied.len(), 8);
    f.calls.clear();
    let (second, log) = go(&mut f, &shipped());
    assert_eq!(second.already, 8, "{log}");
    assert_eq!(f.count("mount "), 0);
    assert_eq!(f.count("swapon"), 0);
    assert_eq!(f.count("mkdir"), 0);
    assert!(log.contains("HATOS mount: nothing to do"), "{log}");
    assert!(second.is_success());
    let _ = (BOOT_DEV, SWAP_DEV);
}

#[test]
fn layout_runs_before_binds() {
    let mut f = Fake::booted();
    let layout = parse_layout(SHIPPED_LAYOUT).unwrap();
    let mut log = Vec::new();
    apply(&shipped(), LayoutInput::Loaded(&layout), &mut f, &mut log);
    let log = String::from_utf8(log).unwrap();
    assert_eq!(f.count("layout /data"), 1);
    assert!(f.index("mount /dev/mmcblk0p4 /data") < f.index("layout /data"));
    assert!(f.index("layout /data") < f.index("mkdir /data/home"));
    assert!(
        log.contains("HATOS mount: data layout v1 (2 directories created)"),
        "{log}"
    );
    // An already mounted /data still gets its layout upkeep.
    f.calls.clear();
    let mut log = Vec::new();
    apply(&shipped(), LayoutInput::Loaded(&layout), &mut f, &mut log);
    assert_eq!(f.count("layout /data"), 1);
    // No layout, no upkeep.
    let mut g = Fake::booted();
    go(&mut g, &shipped());
    assert_eq!(g.count("layout"), 0);
}

#[test]
fn layout_failure_is_reported_and_skips_the_data_backed_binds() {
    let mut f = Fake::booted();
    f.layout_error = true;
    let layout = parse_layout(SHIPPED_LAYOUT).unwrap();
    let mut log = Vec::new();
    let r = apply(&shipped(), LayoutInput::Loaded(&layout), &mut f, &mut log);
    let log = String::from_utf8(log).unwrap();
    assert_eq!(r.failures.len(), 1, "{log}");
    assert!(
        log.contains("data layout failed: layout write failed"),
        "{log}"
    );
    assert!(
        log.contains("HATOS mount: /home skipped: /data unavailable"),
        "{log}"
    );
    for target in ["/home", "/var", "/usr/local", "/etc/local"] {
        assert_eq!(mounts_at(&f, target), 0, "{target}: {:?}", f.calls);
        assert!(r.skipped_dependents.contains(&PathBuf::from(target)));
    }
    assert_eq!(f.count("mkdir /data/home"), 0, "no source is made by mkdir");
    // Independent entries still run.
    assert_eq!(mounts_at(&f, "/tmp"), 1);
    assert_eq!(f.count("swapon"), 1);
}

#[test]
fn a_layout_manifest_that_cannot_be_loaded_skips_the_data_backed_binds() {
    let tmp = scratch();
    let fstab = write(tmp.path(), "fstab", SHIPPED_FSTAB);
    let malformed = write(tmp.path(), "bad-layout", "dir /x 755\n");
    // A directory in place of the manifest cannot be read.
    let unreadable = tmp.path().join("layout-dir");
    std::fs::create_dir(&unreadable).unwrap();
    for layout in [&malformed, &unreadable] {
        let mut f = Fake::booted();
        let mut log = Vec::new();
        assert_eq!(run(Some(&fstab), &fstab, layout, &mut f, &mut log), 1);
        let log = String::from_utf8(log).unwrap();
        assert!(log.contains("data layout failed"), "{log}");
        assert!(
            log.contains("HATOS mount: /home skipped: /data unavailable"),
            "{log}"
        );
        assert_eq!(mounts_at(&f, "/data"), 1, "/data itself still mounts");
        for target in ["/home", "/var", "/usr/local", "/etc/local"] {
            assert_eq!(mounts_at(&f, target), 0, "{target}: {:?}", f.calls);
        }
        assert_eq!(f.count("mkdir /data/home"), 0, "no source is made by mkdir");
        assert_eq!(f.count("layout"), 0);
        // Independent entries still run.
        assert_eq!(mounts_at(&f, "/tmp"), 1);
        assert_eq!(f.count("swapon"), 1);
    }
}

fn write(dir: &Path, name: &str, text: &str) -> PathBuf {
    let p = dir.join(name);
    std::fs::write(&p, text).unwrap();
    p
}

#[test]
fn missing_default_fstab_is_a_no_op() {
    let tmp = scratch();
    let mut f = Fake::booted();
    let mut log = Vec::new();
    let code = run(
        None,
        &tmp.path().join("fstab"),
        &tmp.path().join("layout"),
        &mut f,
        &mut log,
    );
    assert_eq!(code, 0);
    let log = String::from_utf8(log).unwrap();
    assert!(log.contains("fstab not found; nothing to mount"), "{log}");
    assert!(log.starts_with("HATOS mount: "));
    assert_eq!(f.calls.len(), 0);
}

#[test]
fn missing_explicit_fstab_is_an_error() {
    let tmp = scratch();
    let mut log = Vec::new();
    let code = run(
        Some(&tmp.path().join("nope")),
        &tmp.path().join("fstab"),
        &tmp.path().join("layout"),
        &mut Fake::booted(),
        &mut log,
    );
    assert_eq!(code, 1);
    assert!(String::from_utf8(log).unwrap().contains("nope"));
}

#[test]
fn run_applies_the_fstab_and_the_layout_file() {
    let tmp = scratch();
    let fstab = write(tmp.path(), "fstab", SHIPPED_FSTAB);
    let layout = write(tmp.path(), "layout", SHIPPED_LAYOUT);
    let mut f = Fake::booted();
    let mut log = Vec::new();
    assert_eq!(run(None, &fstab, &layout, &mut f, &mut log), 0);
    assert_eq!(f.count("layout /data"), 1);

    // A failing required entry gives exit status 1.
    let mut f = Fake::booted();
    f.mount_errors.insert("/data".into(), libc::EIO);
    assert_eq!(
        run(
            Some(&fstab),
            Path::new("/nonexistent"),
            &layout,
            &mut f,
            &mut Vec::new()
        ),
        1
    );

    // A malformed fstab or layout is reported and gives 1.
    let bad = write(tmp.path(), "bad", "x y\n");
    let mut log = Vec::new();
    assert_eq!(
        run(Some(&bad), &fstab, &layout, &mut Fake::booted(), &mut log),
        1
    );
    assert!(String::from_utf8(log).unwrap().contains("fstab line 1"));
    let bad_layout = write(tmp.path(), "bad-layout", "dir /x 755\n");
    let mut f = Fake::booted();
    let mut log = Vec::new();
    assert_eq!(run(Some(&fstab), &fstab, &bad_layout, &mut f, &mut log), 1);
    assert!(String::from_utf8(log).unwrap().contains("data layout"));
    assert_eq!(
        f.count("mount /dev/mmcblk0p4 /data"),
        1,
        "mounting still happens"
    );

    // An inspection error is reported and gives 1.
    let mut f = Fake::booted();
    f.inspect_error = true;
    assert_eq!(
        run(Some(&fstab), &fstab, &layout, &mut f, &mut Vec::new()),
        1
    );

    // An unreadable fstab (a directory) is an error even by default.
    assert_eq!(
        run(
            None,
            tmp.path(),
            &layout,
            &mut Fake::booted(),
            &mut Vec::new()
        ),
        1
    );
}

// ---- nofail covers entry-specific failures (finding 3) ----

#[test]
fn nofail_conflict_is_skipped_and_the_existing_mount_stays() {
    let mut f = Fake::booted();
    // A foreign filesystem sits at the optional /boot.
    f.mounts.insert(
        "/boot".into(),
        state((0, 45), "/", "tmpfs", &["rw"], &["rw"]),
    );
    let (r, log) = go(&mut f, &shipped());
    assert!(r.is_success(), "{r:?}\n{log}");
    assert_eq!(r.skipped, vec![PathBuf::from("/boot")]);
    assert!(
        log.contains("HATOS mount: /boot skipped: has tmpfs from 0:45"),
        "{log}"
    );
    assert_eq!(f.count("mount /dev/mmcblk0p1 /boot"), 0);
    assert_eq!(f.mounts[Path::new("/boot")].fstype, "tmpfs");
    // The independent entries were still processed.
    assert_eq!(f.count("mount /dev/mmcblk0p4 /data"), 1);
    assert_eq!(f.count("mount tmpfs /tmp"), 1);
    assert_eq!(f.count("swapon"), 1);
}

#[test]
fn missing_label_for_a_mounted_target_is_that_entrys_failure() {
    // Optional entry: its label is gone, the target is mounted; the run goes on.
    let mut f = Fake::booted();
    f.mounts.insert(
        "/boot".into(),
        state(BOOT_DEV, "/", "vfat", &["rw"], &["rw"]),
    );
    f.labels.remove("LABEL=HATOS-BOOT");
    let (r, log) = go(&mut f, &shipped());
    assert!(r.is_success(), "{r:?}\n{log}");
    assert_eq!(r.skipped, vec![PathBuf::from("/boot")]);
    assert!(r.inspection_error.is_none());
    assert_eq!(f.count("mount /dev/mmcblk0p4 /data"), 1);
    assert_eq!(f.count("swapon"), 1);
    // Required entry: a failure, not an aborted run; independent entries still run.
    let mut f = Fake::booted();
    f.mounts.insert(
        "/data".into(),
        state(DATA_DEV, "/", "ext4", &["rw", "noatime"], &["rw"]),
    );
    f.labels.remove("LABEL=hatos-data");
    let (r, _) = go(&mut f, &shipped());
    assert!(r.inspection_error.is_none());
    assert_eq!(r.failures.len(), 1);
    assert_eq!(r.failures[0].0, Path::new("/data"));
    assert_eq!(f.count("mount tmpfs /tmp"), 1);
}

#[test]
fn the_shipped_tmp_matches_when_linux_omits_its_default_mode() {
    let f = Fake::booted();
    let e = &entries("tmpfs /tmp tmpfs mode=1777,size=256m 0 0\n")[0];
    // Linux prints `mode=` only when it is not 1777 (mm/shmem.c shmem_show_options).
    let emitted = state(
        (0, 45),
        "/",
        "tmpfs",
        &["rw", "relatime"],
        &["rw", "size=262144k", "inode64"],
    );
    assert_eq!(matches(e, &emitted, &f).unwrap(), Match::Same);
    // A missing mode is the default 1777, never "any mode".
    let strict = &entries("tmpfs /tmp tmpfs mode=0755 0 0\n")[0];
    let default_mode = state((0, 45), "/", "tmpfs", &["rw"], &["rw", "inode64"]);
    assert!(matches!(
        matches(strict, &default_mode, &f).unwrap(),
        Match::Conflict(m) if m.contains("mode=0755")
    ));
    // A missing size conflicts with a requested one while the kernel's
    // default is unknown (this fake reports none).
    let no_size = state((0, 45), "/", "tmpfs", &["rw"], &["rw", "inode64"]);
    assert!(matches!(
        matches(e, &no_size, &f).unwrap(),
        Match::Conflict(m) if m.contains("size=256m")
    ));
}

#[test]
fn an_omitted_tmpfs_size_matches_only_the_kernel_default() {
    // Linux omits `size=` when the limit is totalram_pages / 2 (mm/shmem.c
    // shmem_show_options); a requested size becomes DIV_ROUND_UP(bytes, PAGE_SIZE).
    let mut f = Fake::booted();
    f.tmpfs_default = Some(crate::TmpfsDefault {
        page_size: 4096,
        max_pages: 65536, // 512 MiB of RAM
    });
    let omitted = state((0, 45), "/", "tmpfs", &["rw"], &["rw", "inode64"]);
    for (data, same) in [
        ("mode=1777,size=256m", true),
        ("size=262144k", true),
        ("size=268431361", true),  // rounds up to the same 65536 pages
        ("size=268431360", false), // one page short
        ("size=128m", false),
        ("size=512m", false),
    ] {
        let e = &entries(&format!("tmpfs /tmp tmpfs {data} 0 0\n"))[0];
        let got = matches(e, &omitted, &f).unwrap();
        assert_eq!(got == Match::Same, same, "{data}: {got:?}");
    }
    // An unknown default never matches an omitted size.
    f.tmpfs_default = None;
    let e = &entries("tmpfs /tmp tmpfs size=256m 0 0\n")[0];
    assert!(matches!(
        matches(e, &omitted, &f).unwrap(),
        Match::Conflict(_)
    ));
}

#[test]
fn octal_modes_compare_by_value() {
    let f = Fake::booted();
    let e = &entries("tmpfs /tmp tmpfs mode=1777,size=256m 0 0\n")[0];
    let leading_zero = state(
        (0, 45),
        "/",
        "tmpfs",
        &["rw"],
        &["rw", "size=262144k", "mode=01777"],
    );
    assert_eq!(matches(e, &leading_zero, &f).unwrap(), Match::Same);
    let other_mode = state(
        (0, 45),
        "/",
        "tmpfs",
        &["rw"],
        &["rw", "size=262144k", "mode=0755"],
    );
    assert!(matches!(
        matches(e, &other_mode, &f).unwrap(),
        Match::Conflict(_)
    ));
}
