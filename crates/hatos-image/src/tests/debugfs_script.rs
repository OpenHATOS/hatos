use std::{fs, path::PathBuf};

use super::support::{MIB, TestDir};
use crate::{
    Entry, EntryKind,
    debugfs_script::{check_debugfs_script, usage_line},
    ext4,
};

fn refused(script: &str) -> String {
    check_debugfs_script(script).expect_err(script).to_string()
}

#[test]
fn allowlisted_scripts_are_accepted() {
    for script in [
        "",
        "\n   \n# a comment\n",
        "jo -c\njw -b 7 /f/b.bin\njw -b 5 -r 7 /f/a.bin\njc\n",
        "jo\njw -b 1,2-4 f\njw -r 9\njw -c -b 3 f\njw -r 1 -b 2 f\njc\n",
        "sif / uid 1234\nsif /etc mode 040755\nsif /x block[2] 0\n",
        "stat /\nstat /home/root\n",
        "ea_rm / security.selinux\nea_rm /x user.a user.b\n",
        // A failing value is debugfs's to report (on stderr): the shape is right.
        "sif / uid nope\n",
    ] {
        check_debugfs_script(script).unwrap_or_else(|e| panic!("{script:?}: {e}"));
    }
}

#[test]
fn other_commands_and_bad_shapes_are_refused_naming_the_line() {
    for (script, line, why) in [
        ("ea_rm\nsif / uid 1234\n", 1, "`ea_rm` takes a file"),
        ("ea_rm /\n", 1, "`ea_rm` takes a file"),
        ("stat /\nno_such_command\n", 2, "not an allowed command"),
        ("rm /etc\n", 1, "not an allowed command"),
        ("journal_open\n", 1, "not an allowed command"),
        ("  # indented comment\n", 1, "not an allowed command"),
        ("stat\n", 1, "`stat` takes one file"),
        ("stat / /x\n", 1, "`stat` takes one file"),
        ("sif / uid\n", 1, "`sif` takes"),
        ("sif / UID 0\n", 1, "`sif` takes"),
        ("sif / block[x] 0\n", 1, "`sif` takes"),
        ("sif / uid -1\n", 1, "`sif` takes"),
        ("sif \"/a b\" uid 0\n", 1, "quotes"),
        ("stat /a\\ b\n", 1, "quotes"),
        ("stat /\u{1b}\n", 1, "control"),
        ("jo -x\njc\n", 1, "`jo` takes only `-c`"),
        ("jo -c\njo -c\n", 2, "already open"),
        ("jc\n", 1, "`jc` without `jo`"),
        ("jo\njc now\n", 2, "`jc` takes no arguments"),
        ("jw -b 5 f\n", 1, "`jw` without `jo`"),
        ("jo -c\njw -b\njc\n", 2, "needs a block list"),
        ("jo -c\njw -b 12x f\njc\n", 2, "needs a block list"),
        ("jo -c\njw -b 1,,2 f\njc\n", 2, "needs a block list"),
        ("jo -c\njw -b 1- f\njc\n", 2, "needs a block list"),
        ("jo -c\njw -r -b 1 f\njc\n", 2, "needs a block list"),
        ("jo -c\njw -b 5\njc\n", 2, "exactly one data file"),
        ("jo -c\njw -b 5 f g\njc\n", 2, "exactly one data file"),
        ("jo -c\njw -b 5 -x f\njc\n", 2, "exactly one data file"),
        ("jo -c\njw -b 5 -b 6 f\njc\n", 2, "given twice"),
        ("jo -c\njw -r 5 f\njc\n", 2, "takes no file"),
        ("jo -c\njw f\njc\n", 2, "needs `-b`"),
        ("jo -c\njw -c\njc\n", 2, "needs `-b`"),
        ("jo -c\njw -b 1 f\n", 2, "never closed"),
    ] {
        let e = refused(script);
        assert!(e.contains(&format!("line {line}")), "{script:?}: {e}");
        assert!(e.contains(why), "{script:?}: {e}");
    }
}

#[test]
fn usage_lines_of_allowlisted_commands_are_found_on_stdout() {
    assert_eq!(
        usage_line("debugfs: ea_rm\nea_rm: Usage: ea_rm <file> <attrs>...\n").as_deref(),
        Some("ea_rm: Usage: ea_rm <file> <attrs>...")
    );
    assert!(usage_line("stat: Usage: stat <file>\n").is_some());
    assert_eq!(
        usage_line("debugfs: stat /\nInode: 2   Type: directory\n"),
        None
    );
    // Only allowlisted command names count; a file name in stat output does not.
    assert_eq!(usage_line("other: Usage: x\n"), None);
}

#[test]
fn generated_scripts_pass_the_allowlist() {
    let entries = [
        Entry {
            path: PathBuf::from("etc"),
            kind: EntryKind::Dir,
            mode: 0o755,
            uid: 0,
            gid: 0,
        },
        Entry {
            path: PathBuf::from("etc/passwd"),
            kind: EntryKind::File(PathBuf::from("/src/passwd")),
            mode: 0o644,
            uid: 1000,
            gid: 100,
        },
        Entry {
            path: PathBuf::from("bin/sh"),
            kind: EntryKind::Symlink("busybox".into()),
            mode: 0o777,
            uid: 0,
            gid: 0,
        },
    ];
    let own = ext4::ownership_script(&entries).unwrap();
    check_debugfs_script(&own).unwrap();
    assert!(own.contains("ea_rm /etc/passwd security.selinux"), "{own}");
    let (verify, paths) = ext4::verify_script(&entries).unwrap();
    check_debugfs_script(&verify).unwrap();
    assert_eq!(paths, ["/etc", "/etc/passwd", "/bin/sh"]);
    check_debugfs_script(&ext4::ownership_script(&[]).unwrap()).unwrap();
}

#[test]
fn a_stdout_only_usage_error_fails_an_unchecked_run() {
    // Real debugfs 1.47.4 prints this usage message only on stdout and exits 0.
    let dir = TestDir::new("debugfs-usage");
    let image = dir.path("v.img");
    ext4::make_ext4(&[], &image, 16 * MIB, "l", 4).unwrap();
    let script = dir.path("s");
    fs::write(&script, "ea_rm\n").unwrap();
    let e = ext4::run_debugfs(&["-w", "-f"], &script, &image).unwrap_err();
    assert!(e.to_string().contains("ea_rm: Usage:"), "{e}");
    // The checked runner refuses it before debugfs runs.
    let e = ext4::run_checked_debugfs_script("ea_rm\n", &image).unwrap_err();
    assert!(e.to_string().contains("line 1"), "{e}");
}
