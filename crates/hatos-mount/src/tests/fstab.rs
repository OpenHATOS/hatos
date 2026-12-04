use std::path::Path;

use crate::{Entry, parse};

use super::SHIPPED_FSTAB;

#[test]
fn parses_the_shipped_fstab() {
    let e = parse(SHIPPED_FSTAB).unwrap();
    let targets: Vec<&str> = e.iter().map(|e| e.target.to_str().unwrap()).collect();
    assert_eq!(
        targets,
        [
            "/boot",
            "/data",
            "/home",
            "/var",
            "/usr/local",
            "/etc/local",
            "/tmp",
            "none"
        ]
    );
    assert!(e[0].nofail && e[0].fstype == "vfat" && e[0].spec == "LABEL=HATOS-BOOT");
    assert!(!e[1].nofail && e[1].flags == libc::MS_NOATIME && e[1].data.is_empty());
    assert_eq!(e[2].flags, libc::MS_BIND);
    assert_eq!(e[2].spec, "/data/home");
    assert_eq!(e[6].fstype, "tmpfs");
    assert_eq!(e[6].data, "mode=1777,size=256m");
    assert!(e[7].nofail && e[7].fstype == "swap");
}

#[test]
fn comments_blank_lines_and_tabs_are_ignored() {
    let e = parse("# c\n\n  \nLABEL=x\t/x\text4\tro,nosuid,nodev,noexec,noatime\t0\t1\n").unwrap();
    assert_eq!(e.len(), 1);
    assert_eq!(
        e[0].flags,
        libc::MS_RDONLY | libc::MS_NOSUID | libc::MS_NODEV | libc::MS_NOEXEC | libc::MS_NOATIME
    );
    assert_eq!(e[0].target, Path::new("/x"));
    let four = parse("tmpfs /t tmpfs defaults\n").unwrap();
    assert_eq!(four[0].flags, 0);
    assert_eq!(parse("a /b c rw,defaults 0 0\n").unwrap()[0].flags, 0);
}

#[test]
fn unknown_options_become_mount_data() {
    let e: Entry = parse("tmpfs /t tmpfs nofail,mode=0755,uid=5,size=1m 0 0\n")
        .unwrap()
        .remove(0);
    assert_eq!(e.data, "mode=0755,uid=5,size=1m");
    assert!(e.nofail);
}

#[test]
fn malformed_line_reports_its_number() {
    let err = parse("# ok\nLABEL=x /x ext4\n").unwrap_err();
    assert_eq!(err.line, 2);
    assert!(err.to_string().starts_with("fstab line 2: "), "{err}");
    let err = parse("a /b c d 0 0 extra\n").unwrap_err();
    assert_eq!(err.line, 1);
    let err = parse("a b c d\n").unwrap_err();
    assert!(err.to_string().contains("absolute"), "{err}");
}

#[test]
fn none_is_a_target_only_for_swap() {
    let e = parse("LABEL=s none swap defaults 0 0\n").unwrap();
    assert_eq!(e[0].target, Path::new("none"));
    let err = parse("tmpfs none tmpfs defaults 0 0\n").unwrap_err();
    assert_eq!(err.line, 1);
    assert!(err.message.contains("absolute"), "{err}");
    assert!(parse("/dev/x relative ext4 defaults 0 0\n").is_err());
}

#[test]
fn a_bind_source_must_be_absolute() {
    // A relative source would be created below the cwd and never matches a
    // failed mount's prefix.
    for spec in ["LABEL=hatos-data", "data/home", "./home"] {
        let err = parse(&format!("{spec} /home none bind 0 0\n")).unwrap_err();
        assert_eq!(err.line, 1);
        assert!(err.message.contains("bind source"), "{err}");
        assert!(err.message.contains("absolute"), "{err}");
    }
    let e = parse("# x\n/data/home /home none bind,nofail 0 0\n").unwrap();
    assert_eq!(e[0].spec, "/data/home");
    // Other entries keep their non-path sources.
    assert!(parse("tmpfs /tmp tmpfs defaults 0 0\n").is_ok());
}

#[test]
fn the_command_line_takes_at_most_one_fstab() {
    use crate::fstab_arg;
    use std::ffi::OsString;
    let args = |a: &[&str]| a.iter().map(OsString::from).collect::<Vec<_>>();
    assert_eq!(fstab_arg(args(&[])).unwrap(), None);
    assert_eq!(
        fstab_arg(args(&["/etc/fstab.test"])).unwrap().as_deref(),
        Some(Path::new("/etc/fstab.test"))
    );
    let err = fstab_arg(args(&["/a", "/b"])).unwrap_err();
    assert!(err.contains("usage: hatos-mount [FSTAB]"), "{err}");
    assert!(err.contains("/b"), "{err}");
}
