use std::{fs, path::PathBuf};

use super::support::{MIB, TestDir};
use crate::{
    Entry, EntryKind,
    debugfs_script::{
        Command, DebugfsScript, InodeField, MAX_LINE_BYTES, check_debugfs_script, check_stat,
        usage_line,
    },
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
        "sif / uid 1234\nsif /etc mode 040755\nsif /x gid 0x10\n",
        "sif / links_count 3\nsif / flags 0x80000\nsif / generation 7\nsif <2> uid 0\n",
        "stat /\nstat /home/root\n",
        "ea_rm / security.selinux\nea_rm /x user.a user.b\n",
        // A value too wide for the field is debugfs's to report (on stderr): the shape is right.
        "sif / uid 4294967296\n",
        // Every byte the ownership pass's path builder accepts, ESC included.
        "stat /a\u{1b}b\n",
        "\tsif\t/  uid   5 \r\n",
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
        ("sif / UID 0\n", 1, "cannot be verified"),
        ("sif / block[2] 0\n", 1, "cannot be verified"),
        ("sif / checksum 5\n", 1, "cannot be verified"),
        ("sif / size 0\n", 1, "cannot be verified"),
        ("sif / uid -1\n", 1, "not a decimal"),
        ("sif / uid nope\n", 1, "not a decimal"),
        ("sif / uid 08\n", 1, "not a decimal"),
        ("sif / uid 0x\n", 1, "not a decimal"),
        ("sif / uid 1e3\n", 1, "not a decimal"),
        ("sif / uid 99999999999999999999999\n", 1, "not a decimal"),
        ("sif \"/a b\" uid 0\n", 1, "quotes"),
        ("stat /a\\ b\n", 1, "quotes"),
        ("stat /a\u{0}\n", 1, "NUL"),
        ("stat /a\u{b}b\n", 1, "whitespace other than space and tab"),
        ("stat /a\u{a0}b\n", 1, "whitespace other than space and tab"),
        ("jo\njc\njo -c\njc\n", 3, "open the journal once"),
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

#[test]
fn over_long_words_and_lines_are_refused() {
    let word = "a".repeat(1025);
    let e = refused(&format!("stat /{word}\n"));
    assert!(
        e.contains("line 1") && e.contains("longer than 1024"),
        "{e}"
    );
    // The message shows only the start of the line.
    assert!(e.len() < 400, "{e}");
    let attr = "u".repeat(1000);
    let e = refused(&format!(
        "stat /\nea_rm / {attr} {attr} {attr} {attr} {attr}\n"
    ));
    assert!(
        e.contains("line 2") && e.contains(&format!("longer than {MAX_LINE_BYTES}")),
        "{e}"
    );
}

#[test]
fn the_normalized_script_drops_comments_and_rebuilds_every_line() {
    // A comment longer than debugfs's 8,191-byte read chunk, whose tail would run.
    let long = format!("#{}sif / uid 4321\n", "x".repeat(8190));
    let text = format!(
        "# header\n\n{long}  jo   -c\njw\t-b 7 -r 9 -c\t/f/b.bin  \njw -r 3\njc\r\n\
         sif\t/etc mode   0100644\nstat /\nea_rm /x user.a\tuser.b\n"
    );
    let script = DebugfsScript::parse(&text).unwrap();
    assert_eq!(
        script.emit(),
        "jo -c\njw -b 7 -r 9 -c /f/b.bin\njw -r 3\njc\n\
         sif /etc mode 0100644\nstat /\nea_rm /x user.a user.b\n"
    );
    assert!(script.emit().lines().all(|l| l.len() <= MAX_LINE_BYTES));
    assert!(script.opens_journal() && script.wants_journal_checksums());
    // `jw -c` leaves its transaction uncommitted.
    assert_eq!(script.committed_transactions(), 1);
    assert_eq!(
        script.commands[1],
        Command::JournalWrite {
            blocks: Some("7".into()),
            revoke: Some("9".into()),
            no_commit: true,
            file: Some("/f/b.bin".into()),
        }
    );
    let plain = DebugfsScript::parse("stat /\n").unwrap();
    assert!(!plain.opens_journal() && !plain.wants_journal_checksums());
    assert_eq!(DebugfsScript::parse("jo\njc\n").unwrap().emit(), "jo\njc\n");
}

#[test]
fn inode_expectations_keep_the_last_value_of_each_field() {
    let script =
        DebugfsScript::parse("sif / uid 1\nsif / mode 040700\nsif /x uid 0x10\nsif / uid 010\n")
            .unwrap();
    assert_eq!(
        script.inode_expectations(),
        [
            ("/".to_owned(), InodeField::Uid, 8),
            ("/".to_owned(), InodeField::Mode, 0o40_700),
            ("/x".to_owned(), InodeField::Uid, 16),
        ]
    );
}

#[test]
fn stat_output_is_compared_field_by_field() {
    let stat = "Inode: 2   Type: directory    Mode:  0755   Flags: 0x80000\n\
                Generation: 7    Version: 0x00000000:00000000\n\
                User:  1234   Group:    -1   Project:     0   Size: 1024\n\
                Links: 3   Blockcount: 2\n";
    for (field, value) in [
        (InodeField::Mode, 0o40_755),
        (InodeField::Uid, 1234),
        (InodeField::Gid, 4_294_967_295),
        (InodeField::LinksCount, 3),
        (InodeField::Flags, 0x80000),
        (InodeField::Generation, 7),
    ] {
        check_stat(stat, field, value).unwrap_or_else(|e| panic!("{field:?}: {e}"));
    }
    for (field, value, why) in [
        (
            InodeField::Mode,
            0o100_755,
            "directory 0755, the script set regular 0755",
        ),
        (InodeField::Mode, 0o40_700, "the script set directory 0700"),
        (InodeField::Mode, 0o170_755, "the script set bad type 0755"),
        (InodeField::Mode, 65536, "wider than the 16-bit field"),
        (InodeField::Uid, 1, "uid 1234, the script set 1"),
        (InodeField::Gid, 0, "gid 4294967295"),
        (InodeField::LinksCount, 2, "links_count 3"),
        (InodeField::Flags, 0, "flags 0x80000, the script set 0x0"),
        (InodeField::Generation, 0, "generation 7"),
    ] {
        let e = check_stat(stat, field, value).unwrap_err();
        assert!(e.contains(why), "{field:?}: {e}");
    }
    // debugfs prints nothing for `stat <0>`: no field to compare.
    let e = check_stat("", InodeField::Uid, 9).unwrap_err();
    assert!(e.contains("shows no uid"), "{e}");
    let e = check_stat("", InodeField::Mode, 0).unwrap_err();
    assert!(e.contains("shows no mode"), "{e}");
    let e = check_stat("User:  abc\n", InodeField::Uid, 9).unwrap_err();
    assert!(e.contains("not a number"), "{e}");
    let bad = "Inode: 9   Type: bad type    Mode:  0000   Flags: 0x0\n";
    check_stat(bad, InodeField::Mode, 0).unwrap();
}

#[test]
fn generated_scripts_accept_every_name_the_path_builder_accepts() {
    // debugfs 1.47.4 runs `sif` and `stat` on a name holding an ASCII escape.
    let dir = TestDir::new("debugfs-esc");
    let src = dir.path("src");
    fs::write(&src, b"x").unwrap();
    let entries = [Entry {
        path: PathBuf::from("a\u{1b}[1mb"),
        kind: EntryKind::File(src),
        mode: 0o640,
        uid: 1234,
        gid: 56,
    }];
    check_debugfs_script(&ext4::ownership_script(&entries).unwrap()).unwrap();
    check_debugfs_script(&ext4::verify_script(&entries).unwrap().0).unwrap();
    let image = dir.path("v.img");
    // Debug builds assert both generated scripts pass the allowlist.
    ext4::make_ext4(&entries, &image, 16 * MIB, "l", 4).unwrap();
    ext4::verify_ext4(&entries, &image).unwrap();
    // The path builder and the allowlist both refuse NUL.
    let nul = Entry {
        path: PathBuf::from("a\u{0}b"),
        ..entries[0].clone()
    };
    assert!(ext4::ownership_script(&[nul]).is_err());
}

#[test]
fn the_journal_must_hold_exactly_the_committed_transactions() {
    let script = DebugfsScript::parse("jo -c\njw -r 1\njw -r 2 -c\njw -r 3\njc\n").unwrap();
    script.check_journal(0, 2, 0x11).unwrap();
    script.check_journal(3, 5, 0x10).unwrap();
    for (before, after, incompat, why) in [
        (
            0,
            1,
            0x11,
            "lists 1 committed transactions after the script and 0 before it, but the script commits 2",
        ),
        (0, 3, 0x11, "script commits 2"),
        (4, 2, 0x11, "script commits 2"),
        (0, 2, 0x1, "the journal's incompat mask is 0x1"),
    ] {
        let e = script.check_journal(before, after, incompat).unwrap_err();
        assert!(e.contains(why), "{e}");
    }
    // Without `-c` no checksums are required.
    let plain = DebugfsScript::parse("jo\njc\n").unwrap();
    plain.check_journal(0, 0, 0).unwrap();
    assert!(plain.check_journal(0, 1, 0).is_err());
}
