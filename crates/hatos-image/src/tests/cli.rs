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

#[test]
fn build_takes_the_ab1_layout_options() {
    let dir = TestDir::new("cli-ab1");
    for (name, data) in [
        ("root.list", "dir /etc 755 0 0\n"),
        ("data-layout", "version 1\n"),
        ("generation", "gen-ab1\n"),
        ("kernel8.img", "hatos-boot"),
        ("Image", "kernel"),
        ("trusted.pub", "0123456789abcdef0123456789abcdef"),
    ] {
        fs::write(dir.path(name), data).unwrap();
    }
    let image = dir.path("ab1.img");
    let base = [
        "--image".to_owned(),
        p(&image).to_owned(),
        "--rootfs-list".to_owned(),
        p(&dir.path("root.list")).to_owned(),
        "--data-layout".to_owned(),
        p(&dir.path("data-layout")).to_owned(),
        "--boot".to_owned(),
        format!("generation={}", p(&dir.path("generation"))),
        "--boot".to_owned(),
        format!("kernel8.img={}", p(&dir.path("kernel8.img"))),
    ];
    let build = |extra: &[&str]| {
        let all: Vec<&str> = base
            .iter()
            .map(String::as_str)
            .chain(extra.iter().copied())
            .collect();
        go("build", &all)
    };
    let (r, ..) = build(&["--layout", "ab9"]);
    assert!(r.unwrap_err().to_string().contains("unknown layout"));
    let (r, ..) = build(&["--layout", "ab1"]);
    assert!(r.unwrap_err().to_string().contains("--slot-kernel"));
    assert!(!image.exists());
    let kernel = dir.path("Image");
    let key = dir.path("trusted.pub");
    let (r, out, _) = build(&[
        "--layout",
        "ab1",
        "--slot-kernel",
        p(&kernel),
        "--update-key",
        p(&key),
    ]);
    r.unwrap();
    assert!(out.contains("created"), "{out}");
    let (r, out, _) = go("probe", &["--image", p(&image)]);
    r.unwrap();
    assert!(out.contains("generation=gen-ab1"), "{out}");
}

#[test]
fn installed_volumes_match_the_installer_and_reject_crossed_manifests() {
    let env = env("cli-nvme");
    let manifest = env.dir.path("manifest");
    let output = env.dir.path("slot.ext4");
    for (name, flag, text, gib, wrong) in [
        (
            "system-a",
            "--rootfs-list",
            "dir /data 755 0 0\n",
            1_u64,
            "data",
        ),
        (
            "system-b",
            "--rootfs-list",
            "dir /home 755 0 0\n",
            1,
            "data",
        ),
        (
            "data",
            "--data-layout",
            "version 1\ndir /home 755\n",
            8,
            "system-a",
        ),
    ] {
        fs::write(&manifest, text).unwrap();
        let mut args = [
            "--out",
            p(&output),
            flag,
            p(&manifest),
            "--installed-volume",
            wrong,
        ];
        assert!(go("build-volume", &args).0.is_err());
        args[5] = name;
        go("build-volume", &args).0.unwrap();
        assert_eq!(fs::metadata(&output).unwrap().len(), gib << 30);
        assert!(debugfs("stats", &output).contains(&format!("hatos-{name}")));
        fs::remove_file(&output).unwrap();
    }
}

#[test]
fn private_seed_goes_only_on_the_installed_data_volume() {
    let env = env("cli-seed");
    let layout = env.dir.path("layout");
    let seed = env.dir.path("seed");
    let identity = env.dir.path("identity");
    let output = env.dir.path("volume.ext4");
    fs::write(&identity, "unique-id\n").unwrap();
    fs::write(&seed, format!("file /identity {} 640 0 42\n", p(&identity))).unwrap();
    fs::write(&layout, "version 1\ndir /var 755\ndir /var/lib 755\ndir /var/lib/hatos 755\ndir /var/lib/hatos/etc-local 755\n").unwrap();
    let mut args = [
        "--out",
        p(&output),
        "--data-layout",
        p(&layout),
        "--data-seed",
        p(&seed),
        "--installed-volume",
        "system-a",
    ];
    assert!(go("build-volume", &args).0.is_err());
    args[7] = "data";
    let mut text = fs::read_to_string(&layout).unwrap();
    text.push_str("dir /var/lib/hatos/etc-local/identity 700\n");
    fs::write(&layout, text).unwrap();
    assert!(go("build-volume", &args).0.is_err());
    fs::write(
        &seed,
        format!("file /identity/id {} 640 0 42\n", p(&identity)),
    )
    .unwrap();
    go("build-volume", &args).0.unwrap();
    let parent = debugfs("stat /var/lib/hatos/etc-local/identity", &output);
    assert!(parent.contains("0700"), "{parent}");
    let stat = debugfs("stat /var/lib/hatos/etc-local/identity/id", &output);
    assert!(
        stat.contains("0640") && stat.contains("Group:") && stat.contains("42"),
        "{stat}"
    );
    assert!(debugfs("cat /var/lib/hatos/etc-local/identity/id", &output).contains("unique-id"));
}

#[test]
fn data_extra_adds_root_paths_to_the_installed_data_volume_only() {
    let env = env("cli-extra");
    let layout = env.dir.path("layout");
    let extra = env.dir.path("extra");
    let payload = env.dir.path("payload.bin");
    let output = env.dir.path("volume.ext4");
    fs::write(&payload, "package-data\n").unwrap();
    fs::write(
        &layout,
        "version 1\ndir /var 755\ndir /var/lib 755\ndir /var/lib/hatos 755\n",
    )
    .unwrap();
    fs::write(
        &extra,
        format!("file /var/lib/hatos/rack/payload.bin {} 640 0 0\n", p(&payload)),
    )
    .unwrap();
    let mut args = [
        "--out",
        p(&output),
        "--data-layout",
        p(&layout),
        "--data-extra",
        p(&extra),
        "--installed-volume",
        "system-a",
    ];
    assert!(go("build-volume", &args).0.is_err());
    args[7] = "data";
    go("build-volume", &args).0.unwrap();
    let stat = debugfs("stat /var/lib/hatos/rack/payload.bin", &output);
    assert!(stat.contains("0640"), "{stat}");
    assert!(debugfs("cat /var/lib/hatos/rack/payload.bin", &output).contains("package-data"));
    assert!(debugfs("stat /var", &output).contains("Type: directory"));
    fs::remove_file(&output).unwrap();

    fs::write(
        &extra,
        format!("file /var/lib/hatos {} 640 0 0\n", p(&payload)),
    )
    .unwrap();
    assert!(go("build-volume", &args).0.is_err());
    fs::write(&extra, "dir /.hatos-layout-shadow 755 0 0\n").unwrap();
    assert!(go("build-volume", &args).0.is_err());
    fs::remove_file(&output).ok();
}

#[test]
fn build_volume_uses_the_selected_manifest_and_preserves_existing_output() {
    let env = env("cli-volume");
    let manifest = env.dir.path("manifest");
    let output = env.dir.path("volume.ext4");
    for (flag, manifest_text, label, directory) in [
        ("--rootfs-list", "dir /etc 755 0 0\n", "hatos-root", "/etc"),
        (
            "--data-layout",
            "version 1\ndir /home 755\n",
            "hatos-data",
            "/home",
        ),
    ] {
        fs::write(&manifest, manifest_text).unwrap();
        let args = ["--out", p(&output), flag, p(&manifest)];
        go("build-volume", &args).0.unwrap();
        assert!(debugfs("stats", &output).contains(label));
        assert!(debugfs(&format!("stat {directory}"), &output).contains("Type: directory"));
        assert!(go("build-volume", &args).0.is_err());
        assert!(debugfs("stats", &output).contains(label));
        fs::remove_file(&output).unwrap();
    }
    assert!(go("build-volume", &["--out", p(&output)]).0.is_err());
    assert!(!output.exists());
}
