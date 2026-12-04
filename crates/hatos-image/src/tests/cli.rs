//! The command line, in process, with the fixture helpers.

use std::{fs, path::Path};

use super::support::{TestDir, debugfs, env};
use crate::cli::{Args, run};

fn go(command: &str, args: &[&str]) -> (std::io::Result<()>, String, String) {
    let (mut out, mut err) = (Vec::new(), Vec::new());
    let args = Args::new(args.iter().copied());
    let result = run(command, args, &mut out, &mut err);
    (
        result,
        String::from_utf8(out).unwrap(),
        String::from_utf8(err).unwrap(),
    )
}

fn p(path: &Path) -> &str {
    path.to_str().unwrap()
}

#[test]
fn probe_extract_and_corrupt_commands_work_on_a_fixture() {
    let env = env("cli");
    env.build().unwrap();
    let image = p(env.image());
    let (r, out, _) = go("probe", &["--image", image]);
    r.unwrap();
    for needle in [
        "label=hatos-data",
        "block_size=4096",
        "state=Clean",
        "compat=0xc incompat=0x242 ro_compat=0x46b",
        "journal_incompat=0x0",
        "generation=gen-0001",
    ] {
        assert!(out.contains(needle), "{out}");
    }
    let (r, out, _) = go("probe", &["--image", image, "--p1-only"]);
    r.unwrap();
    assert_eq!(out, "generation=gen-0001\n");

    let part = env.dir.path("p4.out");
    go(
        "extract",
        &["--image", image, "--part", "4", "--out", p(&part)],
    )
    .0
    .unwrap();
    assert!(debugfs("stats", &part).contains("Filesystem volume name:   hatos-data"));

    go(
        "corrupt-for-test",
        &["--image", image, "--part", "4", "--error-state"],
    )
    .0
    .unwrap();
    let (r, out, _) = go("probe", &["--image", image]);
    r.unwrap();
    assert!(out.contains("state=Errors"), "{out}");
    go(
        "corrupt-for-test",
        &["--image", image, "--part", "4", "--grow-blocks"],
    )
    .0
    .unwrap();
    // Torn primary: probe names the checksum, --p1-only still answers.
    let torn = crate::tests::support::env_with("cli-torn", 160);
    torn.build().unwrap();
    let timage = p(torn.image());
    go(
        "corrupt-for-test",
        &["--image", timage, "--part", "4", "--tear-superblock"],
    )
    .0
    .unwrap();
    let (r, ..) = go("probe", &["--image", timage]);
    assert!(r.unwrap_err().to_string().contains("checksum"));
    let (r, out, _) = go("probe", &["--image", timage, "--p1-only"]);
    r.unwrap();
    assert_eq!(out, "generation=gen-0001\n");
    // A journal script needs a clean volume (the first fixture has errors).
    let clean = crate::tests::support::env("cli-jo");
    clean.build().unwrap();
    let script = clean.dir.path("s");
    fs::write(&script, "jo -c\njc\n").unwrap();
    go(
        "corrupt-for-test",
        &[
            "--image",
            p(clean.image()),
            "--part",
            "4",
            "--debugfs-script",
            p(&script),
        ],
    )
    .0
    .unwrap();
}

#[test]
fn fsck_command_checks_repairs_and_rolls_back() {
    let env = env("cli-fsck");
    env.build().unwrap();
    let image = p(env.image());
    let (r, out, _) = go("fsck", &["--image", image, "--check"]);
    r.unwrap();
    assert!(out.contains("check finished (e2fsck exit 0)"), "{out}");
    let (r, out, _) = go("fsck", &["--image", image]);
    r.unwrap();
    assert!(
        out.contains("repaired") && out.contains(".pre-fsck"),
        "{out}"
    );
    let (r, out, _) = go("fsck", &["--image", image, "--rollback"]);
    r.unwrap();
    assert!(out.contains("restored"), "{out}");
    let (r, ..) = go("fsck", &["--image", image, "--check", "--rollback"]);
    assert!(r.unwrap_err().to_string().contains("exclude each other"));
    // A check that finds errors exits non-zero with the repair hint. A volume
    // larger than its partition always fails `e2fsck -fn`.
    go(
        "corrupt-for-test",
        &["--image", image, "--part", "4", "--grow-blocks"],
    )
    .0
    .unwrap();
    let (r, out, _) = go("fsck", &["--image", image, "--check"]);
    assert!(out.contains("check finished (e2fsck exit "), "{out}");
    assert!(!out.contains("(e2fsck exit 0)"), "{out}");
    let e = r.unwrap_err().to_string();
    assert!(e.contains("run just sd-fsck to repair it"), "{e}");
}

#[test]
fn an_option_operand_is_never_read_as_an_option() {
    // `--part` after `--out` is the output file name, not the partition option.
    let mut args = Args::new(["--out", "--part", "--image", "card.img", "--part", "4"]);
    assert_eq!(args.number::<usize>("--part").unwrap(), 4);
    assert_eq!(
        args.required("--out").unwrap(),
        std::path::PathBuf::from("--part")
    );
    assert_eq!(
        args.required("--image").unwrap(),
        std::path::PathBuf::from("card.img")
    );
    args.finish().unwrap();
    // A trailing option without its value is a usage error.
    let mut args = Args::new(["--image"]);
    assert!(
        args.required("--image")
            .unwrap_err()
            .to_string()
            .contains("needs a value")
    );
}

#[test]
fn path_operands_need_not_be_utf8() {
    use std::os::unix::ffi::OsStrExt;
    let dir = TestDir::new("cli-bytes");
    let odd = dir.0.join(std::ffi::OsStr::from_bytes(b"\xff.img"));
    let args = Args::new(vec![
        std::ffi::OsString::from("--image"),
        odd.into_os_string(),
    ]);
    let e = run("probe", args, &mut Vec::new(), &mut Vec::new()).unwrap_err();
    assert_eq!(e.kind(), std::io::ErrorKind::NotFound, "{e}");
}

#[test]
fn build_boot_operands_are_split_as_bytes() {
    use std::{ffi::OsString, os::unix::ffi::OsStringExt};
    let build = |boot: OsString, extra: &[&str]| {
        let mut words: Vec<OsString> = [
            "--image",
            "x.img",
            "--rootfs-list",
            "l",
            "--data-layout",
            "d",
            "--data-label",
            "a-label-of-17-chr",
            "--boot",
        ]
        .iter()
        .map(OsString::from)
        .collect();
        words.push(boot);
        words.extend(extra.iter().map(OsString::from));
        run("build", Args::new(words), &mut Vec::new(), &mut Vec::new())
            .unwrap_err()
            .to_string()
    };
    assert!(build("noeq".into(), &[]).contains("NAME=PATH"));
    assert!(build(OsString::from_vec(b"\xff=p".to_vec()), &[]).contains("not valid UTF-8"));
    // A path that is not UTF-8 is accepted; the run stops at the label check.
    let e = build(OsString::from_vec(b"generation=\xff".to_vec()), &[]);
    assert!(e.contains("16 bytes"), "{e}");
    assert!(build("generation=g".into(), &["stray"]).contains("unexpected arguments: stray"));
}
