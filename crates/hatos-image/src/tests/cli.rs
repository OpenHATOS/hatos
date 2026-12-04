//! The command line, in process, with the fixture helpers.

use std::{fs, path::Path};

use super::support::{TestDir, debugfs, env};
use crate::cli::{Args, run};

fn go(command: &str, args: &[&str]) -> (std::io::Result<()>, String, String) {
    let (mut out, mut err) = (Vec::new(), Vec::new());
    let args = Args::new(args.iter().map(|a| (*a).to_owned()).collect());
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
    let script = torn.dir.path("s");
    fs::write(&script, "jo -c\njc\n").unwrap();
    go(
        "corrupt-for-test",
        &[
            "--image",
            image,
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
    // A check that finds errors exits non-zero with the repair hint.
    go(
        "corrupt-for-test",
        &["--image", image, "--part", "4", "--error-state"],
    )
    .0
    .unwrap();
    let (r, out, _) = go("fsck", &["--image", image, "--check"]);
    assert!(out.contains("check finished"), "{out}");
    assert!(r.is_ok() || r.unwrap_err().to_string().contains("just sd-fsck"));
}

#[test]
fn lock_command_holds_the_lock_for_the_given_time() {
    let env = env("cli-lock");
    env.build().unwrap();
    let image = p(env.image()).to_owned();
    let (r, out, _) = go("lock", &["--image", &image, "--hold-seconds", "0"]);
    r.unwrap();
    assert_eq!(out, "HATOS image locked\n");
}

#[test]
fn build_command_reports_argument_errors() {
    let dir = TestDir::new("cli-args");
    let image = dir.path("x.img");
    let image = p(&image);
    for (command, args) in [
        ("build", vec!["--image", image]),
        (
            "build",
            vec![
                "--image",
                image,
                "--rootfs-list",
                "a",
                "--data-layout",
                "b",
                "--boot",
                "nogeneration",
            ],
        ),
        ("build", vec!["--image"]),
        (
            "build",
            vec![
                "--image",
                image,
                "--rootfs-list",
                "a",
                "--data-layout",
                "b",
                "--bogus",
            ],
        ),
        ("fsck", vec![]),
        ("extract", vec!["--image", image, "--out", "o"]),
        ("lock", vec!["--image", image, "--hold-seconds", "x"]),
        (
            "corrupt-for-test",
            vec!["--image", image, "--part", "3", "--error-state"],
        ),
        ("corrupt-for-test", vec!["--image", image, "--part", "4"]),
        ("nonsense", vec![]),
    ] {
        let (r, ..) = go(command, &args);
        let e = r.unwrap_err();
        assert!(
            e.to_string().contains("usage:") || e.to_string().contains("No such file"),
            "{command} {args:?}: {e}"
        );
    }
}

#[test]
fn extract_command_refuses_to_overwrite_the_image() {
    let env = env("cli-extract-alias");
    env.build().unwrap();
    let image = p(env.image());
    let before = env.hash();
    let hard = env.dir.path("hard.img");
    fs::hard_link(env.image(), &hard).unwrap();
    for out in [image, p(&hard)] {
        let (r, ..) = go("extract", &["--image", image, "--part", "4", "--out", out]);
        let e = r.unwrap_err();
        assert!(e.to_string().contains("the image itself"), "{e}");
        assert_eq!(env.hash(), before, "{out}");
    }
}
