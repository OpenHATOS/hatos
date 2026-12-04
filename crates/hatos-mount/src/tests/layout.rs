use std::{
    cell::RefCell,
    fs, io,
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
};

use crate::{
    LayoutFs, RealLayoutFs, ensure_layout,
    layout::{flock_exclusive, mkdir_with_mode, publish},
    parse_layout,
};

use super::{SHIPPED_LAYOUT, scratch};

#[test]
fn parses_the_shipped_layout() {
    let l = parse_layout(SHIPPED_LAYOUT).unwrap();
    assert_eq!(l.version, 1);
    assert_eq!(l.dirs.len(), 8);
    assert_eq!(l.dirs[1].path, Path::new("/home/root"));
    assert_eq!(l.dirs[1].mode, 0o700);
}

#[test]
fn malformed_layouts_are_refused() {
    for (text, why) in [
        ("dir /a 755\n", "version"),
        ("version 1\nversion 2\n", "twice"),
        ("version x\n", "number"),
        ("version 1\ndir a 755\n", "absolute"),
        ("version 1\ndir /a/../b 755\n", "absolute"),
        ("version 1\ndir /a/b 755\n", "parent"),
        ("version 1\ndir /a 755\ndir /a 755\n", "duplicate"),
        ("version 1\ndir /a 9\n", "mode"),
        ("version 1\ndir /a 77777\n", "mode"),
        ("version 1\nbogus\n", "expected"),
        ("# nothing\n", "version"),
        ("version 1\ndir / 755\n", "absolute"),
        ("version 1\ndir /.hatos-layout 755\n", "reserved"),
        ("version 1\ndir /.hatos-layout.lock 755\n", "reserved"),
        ("version 1\ndir /.hatos-layout.tmp.1 755\n", "reserved"),
    ] {
        let err = parse_layout(text).unwrap_err();
        assert!(err.to_string().contains(why), "{text:?}: {err}");
    }
}

fn mode(p: &Path) -> u32 {
    fs::metadata(p).unwrap().permissions().mode() & 0o7777
}

#[test]
fn layout_creates_missing_dirs_only() {
    let tmp = scratch();
    let root = tmp.path();
    // An older /data: has /home and /home/root (mode 750), /var, /var/lib, lacks /var/log.
    for d in ["home", "home/root", "var", "var/lib"] {
        fs::create_dir_all(root.join(d)).unwrap();
    }
    fs::set_permissions(root.join("home/root"), fs::Permissions::from_mode(0o750)).unwrap();
    let layout = parse_layout(SHIPPED_LAYOUT).unwrap();
    let report = ensure_layout(root, &layout, &mut RealLayoutFs).unwrap();
    let created: Vec<_> = report.created.iter().map(|p| p.to_str().unwrap()).collect();
    assert_eq!(
        created,
        [
            "/var/lib/hatos",
            "/var/lib/hatos/usr-local",
            "/var/lib/hatos/etc-local",
            "/var/log"
        ]
    );
    assert_eq!(report.version, 1);
    assert_eq!(mode(&root.join("var/log")), 0o755);
    assert_eq!(
        mode(&root.join("home/root")),
        0o750,
        "existing modes are never changed"
    );
    assert_eq!(
        fs::read_to_string(root.join(".hatos-layout")).unwrap(),
        "version 1\n"
    );
    // Second run: nothing to create.
    let again = ensure_layout(root, &layout, &mut RealLayoutFs).unwrap();
    assert_eq!(again.created.len(), 0);
}

#[test]
fn a_file_in_the_way_is_an_error() {
    let tmp = scratch();
    fs::write(tmp.path().join("home"), "x").unwrap();
    let layout = parse_layout("version 1\ndir /home 755\n").unwrap();
    let err = ensure_layout(tmp.path(), &layout, &mut RealLayoutFs).unwrap_err();
    assert!(err.to_string().contains("not a directory"), "{err}");
}

/// A recording filesystem.
#[derive(Default)]
struct Rec {
    version: Option<String>,
    writes: RefCell<Vec<String>>,
    fail_write: bool,
}

impl LayoutFs for Rec {
    fn is_dir(&self, _: &Path) -> io::Result<Option<bool>> {
        Ok(Some(true))
    }
    fn mkdir(&mut self, _: &Path, _: u32) -> io::Result<()> {
        unreachable!()
    }
    fn read(&self, _: &Path) -> io::Result<Option<String>> {
        Ok(self.version.clone())
    }
    fn write(&mut self, _: &Path, text: &str) -> io::Result<()> {
        if self.fail_write {
            return Err(io::Error::other("disk full"));
        }
        self.writes.borrow_mut().push(text.to_owned());
        Ok(())
    }
}

#[test]
fn layout_version_only_grows() {
    let layout = parse_layout("version 3\ndir /a 755\n").unwrap();
    let root = PathBuf::from("/data");
    // Older recorded version: rewritten.
    let mut fs = Rec {
        version: Some("version 2\n".into()),
        ..Rec::default()
    };
    let r = ensure_layout(&root, &layout, &mut fs).unwrap();
    assert_eq!(
        (r.version, fs.writes.borrow().clone()),
        (3, vec!["version 3\n".to_owned()])
    );
    // Same version: not written.
    let mut fs = Rec {
        version: Some("version 3\n".into()),
        ..Rec::default()
    };
    ensure_layout(&root, &layout, &mut fs).unwrap();
    assert!(fs.writes.borrow().is_empty());
    // A newer recorded version (an older image on a newer data partition): kept.
    let mut fs = Rec {
        version: Some("9\n".into()),
        ..Rec::default()
    };
    let r = ensure_layout(&root, &layout, &mut fs).unwrap();
    assert_eq!(r.version, 9);
    assert!(fs.writes.borrow().is_empty());
    // Garbage counts as unrecorded.
    let mut fs = Rec {
        version: Some("junk".into()),
        ..Rec::default()
    };
    ensure_layout(&root, &layout, &mut fs).unwrap();
    assert_eq!(fs.writes.borrow().len(), 1);
    // A failing write is an error.
    let mut fs = Rec {
        fail_write: true,
        ..Rec::default()
    };
    assert!(ensure_layout(&root, &layout, &mut fs).is_err());
}

// ---- the persistent marker (finding 4) ----

#[test]
fn layout_errors_are_parse_errors_naming_the_file() {
    let err: crate::ParseError = parse_layout("version 1\ndir a 755\n").unwrap_err();
    assert_eq!((err.file, err.line), ("data layout", 2));
    assert!(err.to_string().starts_with("data layout line 2:"), "{err}");
    let err = parse_layout("# nothing\n").unwrap_err();
    assert_eq!(err.line, 0);
    assert!(err.to_string().starts_with("data layout: "), "{err}");
}

#[test]
fn a_linked_marker_is_refused_and_its_target_untouched() {
    let tmp = scratch();
    let root = tmp.path();
    let victim = root.join("victim");
    fs::write(&victim, "precious").unwrap();
    std::os::unix::fs::symlink(&victim, root.join(".hatos-layout")).unwrap();
    let layout = parse_layout("version 2\n").unwrap();
    let err = ensure_layout(root, &layout, &mut RealLayoutFs).unwrap_err();
    assert!(err.to_string().contains(".hatos-layout"), "{err}");
    assert_eq!(fs::read_to_string(&victim).unwrap(), "precious");
    assert!(
        fs::symlink_metadata(root.join(".hatos-layout"))
            .unwrap()
            .is_symlink()
    );
    // A directory in the marker's place is refused too.
    let other = scratch();
    fs::create_dir(other.path().join(".hatos-layout")).unwrap();
    assert!(ensure_layout(other.path(), &layout, &mut RealLayoutFs).is_err());
}

/// Names under `root`, sorted.
fn names(root: &Path) -> Vec<String> {
    let mut v: Vec<String> = fs::read_dir(root)
        .unwrap()
        .map(|e| e.unwrap().file_name().into_string().unwrap())
        .collect();
    v.sort();
    v
}

#[test]
fn a_fifo_marker_is_refused_without_blocking() {
    let tmp = scratch();
    let made = std::process::Command::new("mkfifo")
        .arg(tmp.path().join(".hatos-layout"))
        .status()
        .unwrap();
    assert!(made.success());
    let root = tmp.path().to_owned();
    let (tx, rx) = std::sync::mpsc::channel();
    // Without O_NONBLOCK the open would wait for a writer forever.
    std::thread::spawn(move || {
        let layout = parse_layout("version 2\n").unwrap();
        let _ = tx.send(ensure_layout(&root, &layout, &mut RealLayoutFs));
    });
    let res = rx
        .recv_timeout(std::time::Duration::from_secs(10))
        .expect("opening a FIFO marker must not block");
    assert!(res.unwrap_err().to_string().contains("not a regular file"));
}

#[test]
fn a_failed_rename_cleans_up_and_keeps_the_marker() {
    let tmp = scratch();
    let root = tmp.path();
    // A non-empty directory is the destination: the temporary file is created,
    // written and synced, and only the rename fails.
    let marker = root.join(".hatos-layout");
    fs::create_dir(&marker).unwrap();
    fs::write(marker.join("keep"), "x").unwrap();
    assert!(RealLayoutFs.write(&marker, "version 2\n").is_err());
    assert_eq!(names(root), [".hatos-layout", ".hatos-layout.lock"]);
    assert!(marker.join("keep").exists());
    // A failure to even create the temporary file leaves nothing behind.
    assert!(
        RealLayoutFs
            .write(&root.join("absent/.hatos-layout"), "version 2\n")
            .is_err()
    );
    assert_eq!(names(root), [".hatos-layout", ".hatos-layout.lock"]);
}

#[test]
fn publication_replaces_the_marker_with_no_leftovers() {
    let tmp = scratch();
    let root = tmp.path();
    fs::write(root.join(".hatos-layout"), "version 1\n").unwrap();
    // A shared legacy temporary name is neither used nor disturbed.
    fs::create_dir(root.join(".hatos-layout.tmp")).unwrap();
    let layout = parse_layout("version 2\n").unwrap();
    ensure_layout(root, &layout, &mut RealLayoutFs).unwrap();
    assert_eq!(
        fs::read_to_string(root.join(".hatos-layout")).unwrap(),
        "version 2\n"
    );
    assert_eq!(
        names(root),
        [".hatos-layout", ".hatos-layout.lock", ".hatos-layout.tmp"]
    );
}

#[test]
fn concurrent_publishers_never_share_a_temporary_file() {
    let tmp = scratch();
    let root = tmp.path().to_owned();
    fs::write(root.join(".hatos-layout"), "version 0\n").unwrap();
    let handles: Vec<_> = (1..=8_u32)
        .map(|v| {
            let root = root.clone();
            std::thread::spawn(move || {
                for _ in 0..20 {
                    RealLayoutFs
                        .write(&root.join(".hatos-layout"), &format!("version {v}\n"))
                        .unwrap();
                }
            })
        })
        .collect();
    for h in handles {
        h.join().unwrap();
    }
    // Always a complete, well-formed marker, and no temporary left over.
    let text = fs::read_to_string(root.join(".hatos-layout")).unwrap();
    let v: u32 = text
        .strip_prefix("version ")
        .and_then(|t| t.trim().parse().ok())
        .unwrap_or_else(|| panic!("torn marker {text:?}"));
    assert!((1..=8).contains(&v));
    assert_eq!(names(&root), [".hatos-layout", ".hatos-layout.lock"]);
}

#[test]
fn a_concurrent_newer_marker_is_not_overwritten() {
    let tmp = scratch();
    let marker = tmp.path().join(".hatos-layout");
    // The marker already holds a newer version when this run publishes.
    fs::write(&marker, "version 5\n").unwrap();
    RealLayoutFs.write(&marker, "version 3\n").unwrap();
    assert_eq!(fs::read_to_string(&marker).unwrap(), "version 5\n");
    assert_eq!(names(tmp.path()), [".hatos-layout", ".hatos-layout.lock"]);
}

#[test]
fn a_paused_older_writer_cannot_rename_over_a_newer_one() {
    use std::sync::mpsc;
    use std::time::Duration;
    let tmp = scratch();
    let marker = tmp.path().join(".hatos-layout");
    fs::write(&marker, "version 1\n").unwrap();
    let (paused_tx, paused_rx) = mpsc::channel();
    let (resume_tx, resume_rx) = mpsc::channel::<()>();
    let (done_tx, done_rx) = mpsc::channel();
    // v2 has read v1 and sits just before its rename, holding the lock.
    let m2 = marker.clone();
    let v2 = std::thread::spawn(move || {
        publish(&m2, "version 2\n", flock_exclusive, &mut io::sink(), || {
            paused_tx.send(()).unwrap();
            resume_rx.recv().unwrap();
        })
        .unwrap();
    });
    paused_rx.recv_timeout(Duration::from_secs(10)).unwrap();
    // v3 starts while v2 is paused. It must wait for the lock.
    let m3 = marker.clone();
    let v3 = std::thread::spawn(move || {
        RealLayoutFs.write(&m3, "version 3\n").unwrap();
        done_tx.send(()).unwrap();
    });
    assert!(
        done_rx.recv_timeout(Duration::from_millis(300)).is_err(),
        "v3 must not publish while v2 holds the lock"
    );
    resume_tx.send(()).unwrap();
    v2.join().unwrap();
    v3.join().unwrap();
    assert_eq!(fs::read_to_string(&marker).unwrap(), "version 3\n");
    assert_eq!(names(tmp.path()), [".hatos-layout", ".hatos-layout.lock"]);
}

#[test]
fn a_linked_lock_file_is_refused() {
    let tmp = scratch();
    let target = tmp.path().join("elsewhere");
    fs::write(&target, "keep").unwrap();
    std::os::unix::fs::symlink(&target, tmp.path().join(".hatos-layout.lock")).unwrap();
    let marker = tmp.path().join(".hatos-layout");
    assert!(RealLayoutFs.write(&marker, "version 1\n").is_err());
    assert_eq!(fs::read_to_string(&target).unwrap(), "keep");
    assert!(!marker.exists());
}

#[test]
fn a_kernel_without_flock_publishes_unlocked_and_says_so() {
    let tmp = scratch();
    let marker = tmp.path().join(".hatos-layout");
    fs::write(&marker, "version 1\n").unwrap();
    let mut log = Vec::new();
    publish(
        &marker,
        "version 2\n",
        |_| Err(io::Error::from_raw_os_error(libc::ENOSYS)),
        &mut log,
        || {},
    )
    .unwrap();
    assert_eq!(fs::read_to_string(&marker).unwrap(), "version 2\n");
    assert_eq!(
        String::from_utf8(log).unwrap(),
        "HATOS mount: flock unsupported; publishing the layout marker without a lock\n"
    );
    assert_eq!(names(tmp.path()), [".hatos-layout", ".hatos-layout.lock"]);
}

#[test]
fn any_other_flock_error_still_fails() {
    let tmp = scratch();
    let marker = tmp.path().join(".hatos-layout");
    fs::write(&marker, "version 1\n").unwrap();
    let mut log = Vec::new();
    let err = publish(
        &marker,
        "version 2\n",
        |_| Err(io::Error::from_raw_os_error(libc::EIO)),
        &mut log,
        || panic!("nothing may be renamed without the lock"),
    )
    .unwrap_err();
    assert_eq!(err.raw_os_error(), Some(libc::EIO));
    assert_eq!(String::from_utf8(log).unwrap(), "");
    assert_eq!(fs::read_to_string(&marker).unwrap(), "version 1\n");
    assert_eq!(names(tmp.path()), [".hatos-layout", ".hatos-layout.lock"]);
}

#[test]
fn a_marker_past_the_size_limit_is_refused_not_truncated() {
    let tmp = scratch();
    let marker = tmp.path().join(".hatos-layout");
    // The first 4096 bytes alone would read as version 1; the whole file says 9.
    let text = format!("version 1{}9\n", " ".repeat(5000));
    fs::write(&marker, &text).unwrap();
    let err = RealLayoutFs.read(&marker).unwrap_err();
    assert!(err.to_string().contains("too large"), "{err}");
    let layout = parse_layout("version 2\n").unwrap();
    assert!(ensure_layout(tmp.path(), &layout, &mut RealLayoutFs).is_err());
    assert_eq!(fs::read_to_string(&marker).unwrap(), text, "never replaced");
    // A complete marker at the limit is still read.
    let at_limit = format!("{}version 3\n", " ".repeat(4096 - 10));
    assert_eq!(at_limit.len(), 4096);
    fs::write(&marker, &at_limit).unwrap();
    assert_eq!(RealLayoutFs.read(&marker).unwrap().unwrap(), at_limit);
}

#[test]
fn an_unreadable_marker_under_the_lock_stops_the_publication() {
    let tmp = scratch();
    let marker = tmp.path().join(".hatos-layout");
    assert!(
        std::process::Command::new("mkfifo")
            .arg(&marker)
            .status()
            .unwrap()
            .success()
    );
    let err = publish(
        &marker,
        "version 2\n",
        |_| Ok(()),
        &mut io::sink(),
        || panic!("nothing may be renamed over a marker that could not be read"),
    )
    .unwrap_err();
    assert!(err.to_string().contains("regular file"), "{err}");
    assert!(std::os::unix::fs::FileTypeExt::is_fifo(
        &fs::symlink_metadata(&marker).unwrap().file_type()
    ));
    assert_eq!(names(tmp.path()), [".hatos-layout", ".hatos-layout.lock"]);
}

#[test]
fn the_marker_is_private_to_root() {
    let tmp = scratch();
    let marker = tmp.path().join(".hatos-layout");
    RealLayoutFs.write(&marker, "version 1\n").unwrap();
    assert_eq!(mode(&marker), 0o600);
}

#[test]
fn a_directory_whose_mode_cannot_be_set_is_removed_again() {
    let tmp = scratch();
    let dir = tmp.path().join("var");
    let err =
        mkdir_with_mode(&dir, 0o755, |_, _| Err(io::Error::other("chmod failed"))).unwrap_err();
    assert!(err.to_string().contains("chmod failed"), "{err}");
    assert!(!dir.exists(), "a retry creates it again with its mode");
    mkdir_with_mode(&dir, 0o750, |p, m| {
        fs::set_permissions(p, fs::Permissions::from_mode(m))
    })
    .unwrap();
    assert_eq!(mode(&dir), 0o750);
    // An existing directory is never this attempt's to remove.
    assert!(mkdir_with_mode(&dir, 0o755, |_, _| Ok(())).is_err());
    assert!(dir.is_dir());
}
