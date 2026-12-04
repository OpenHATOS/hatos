use std::{
    cell::RefCell,
    fs, io,
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
};

use crate::{LayoutFs, RealLayoutFs, ensure_layout, parse_layout};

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

#[test]
fn a_failed_publication_keeps_the_recorded_version() {
    let tmp = scratch();
    let root = tmp.path();
    fs::write(root.join(".hatos-layout"), "version 1\n").unwrap();
    // The temporary name is taken by a directory: the write cannot start.
    fs::create_dir(root.join(".hatos-layout.tmp")).unwrap();
    let layout = parse_layout("version 2\n").unwrap();
    assert!(ensure_layout(root, &layout, &mut RealLayoutFs).is_err());
    assert_eq!(
        fs::read_to_string(root.join(".hatos-layout")).unwrap(),
        "version 1\n"
    );
    // Once the obstacle is gone the marker is replaced in one step, and a
    // stale temporary file from an interrupted run is cleared.
    fs::remove_dir(root.join(".hatos-layout.tmp")).unwrap();
    fs::write(root.join(".hatos-layout.tmp"), "stale").unwrap();
    ensure_layout(root, &layout, &mut RealLayoutFs).unwrap();
    assert_eq!(
        fs::read_to_string(root.join(".hatos-layout")).unwrap(),
        "version 2\n"
    );
    assert!(!root.join(".hatos-layout.tmp").exists());
}
