use std::{
    fs::{self, File},
    path::PathBuf,
};

use super::support::{MIB, TestDir, debugfs, peek, poke};
use crate::{
    EntryKind, check_root_entries,
    ext4::{self, E2fsVersion, EXPECTED_MASKS, Ext4Spec},
    fat::{read_fat_file, write_fat32},
    mbr::{PartKind, Partition, SECTOR, decode_mbr, encode_mbr, layout},
    parse_layout, parse_list, swap_header,
};

mod positive {
    use super::*;

    #[test]
    fn layout_matches_spec() {
        let p = layout(32_u64 << 30).unwrap();
        assert_eq!(p[0].start_lba, 2048);
        assert_eq!(p[0].sectors, 524_288);
        assert_eq!(p[1].sectors, 16_777_216);
        assert_eq!(p[2].sectors, 2_097_152);
        assert_eq!(
            u64::from(p[3].start_lba) + u64::from(p[3].sectors),
            60_817_408
        );
        assert_eq!(p[3].end(), 31_138_512_896);
        assert_eq!(
            [p[0].kind, p[1].kind, p[2].kind, p[3].kind],
            [
                PartKind::Fat32Lba,
                PartKind::Linux,
                PartKind::LinuxSwap,
                PartKind::Linux
            ]
        );
        for part in p {
            assert_eq!(part.start_lba % 2048, 0, "1 MiB aligned");
            assert!(!part.is_empty());
        }
        // A larger power of two keeps the same table.
        assert_eq!(layout(64_u64 << 30).unwrap(), p);
    }

    #[test]
    fn mbr_round_trips() {
        let p = layout(32_u64 << 30).unwrap();
        let sector = encode_mbr(&p, 0xdead_beef);
        assert_eq!(&sector[510..], &[0x55, 0xaa]);
        assert_eq!(decode_mbr(&sector), Some(p));
        assert_eq!(sector[0x1be + 4], 0x0c);
        assert_eq!(sector[0x1ce + 4], 0x83);
        assert_eq!(sector[0x1de + 4], 0x82);
        assert_eq!(sector[0x1ee + 4], 0x83);
        assert_eq!(sector[0x1b8..0x1bc], 0xdead_beef_u32.to_le_bytes());
    }

    #[test]
    fn swap_header_has_signature_label_and_last_page() {
        let header = swap_header(1024 * 1024 * 1024, "hatos-swap", [42; 16]);
        assert_eq!(&header[4086..], b"SWAPSPACE2");
        assert_eq!(&header[1052..1062], b"hatos-swap");
        assert_eq!(
            u32::from_le_bytes(header[1028..1032].try_into().unwrap()),
            262_143
        );
        assert_eq!(&header[1036..1052], &[42; 16]);
        assert_eq!(hatos_fsprobe::swap_label(&header).unwrap(), "hatos-swap");
        // A long label is cut to the 15 bytes that leave room for the NUL.
        let long = swap_header(MIB, "a-very-long-swap-label", [0; 16]);
        assert_eq!(hatos_fsprobe::swap_label(&long).unwrap().len(), 15);
    }

    #[test]
    fn nested_boot_files_pass_fsck_fat_and_read_back() {
        let dir = TestDir::new("fatnest");
        let src = |name: &str, bytes: Vec<u8>| {
            let p = dir.path(name);
            fs::write(&p, bytes).unwrap();
            p
        };
        let files = vec![
            ("kernel8.img".to_owned(), src("k", vec![7; 70_000])),
            (
                "overlays/vc4-kms-v3d.dtbo".to_owned(),
                src("o1", vec![1; 9000]),
            ),
            (
                "overlays/miniuart-bt.dtbo".to_owned(),
                src("o2", vec![2; 5000]),
            ),
            (
                "overlays/sub/deep.bin".to_owned(),
                src("o3", vec![3; 40_000]),
            ),
            ("bcm2710-rpi-3-b.dtb".to_owned(), src("d", vec![4; 20_000])),
            (
                "zlast.txt".to_owned(),
                src("z", b"after the directories\n".to_vec()),
            ),
        ];
        let out = dir.path("boot.img");
        write_fat32(&out, 64 * MIB, "HATOS-BOOT", &files).unwrap();
        // dosfstools must accept the volume (`.`/`..` entries, FAT copies, sizes).
        let check = std::process::Command::new("fsck.fat")
            .arg("-n")
            .arg(&out)
            .output()
            .expect("fsck.fat (dosfstools) is a required host tool");
        assert!(
            check.status.success(),
            "{}{}",
            String::from_utf8_lossy(&check.stdout),
            String::from_utf8_lossy(&check.stderr)
        );
        let file = File::open(&out).unwrap();
        for (name, source) in &files {
            assert_eq!(
                read_fat_file(&file, 0, 64 * MIB, name).unwrap(),
                fs::read(source).unwrap(),
                "{name}"
            );
        }
        // The first-level `..` names cluster 0 and the entries after `.`/`..` stay reachable
        // (checked above through `zlast.txt` and the second overlay).
        assert!(read_fat_file(&file, 0, 64 * MIB, "overlays/missing").is_err());
    }

    #[test]
    fn fat_normalization_leaves_file_payload_clusters_alone() {
        let dir = TestDir::new("fatpayload");
        // A payload whose first 128 bytes look exactly like a fatfs directory's
        // first four entries (long `.`, short `.`, long `..`, short `..`).
        let mut look_alike = vec![0_u8; 128];
        look_alike[0] = 0x41;
        look_alike[1] = b'.';
        look_alike[11] = 0x0f;
        look_alike[32..43].copy_from_slice(b".          ");
        look_alike[43] = 0x10;
        look_alike[64] = 0x41;
        look_alike[65] = b'.';
        look_alike[67] = b'.';
        look_alike[75] = 0x0f;
        look_alike[96..107].copy_from_slice(b"..         ");
        look_alike[107] = 0x10;
        look_alike[52..54].copy_from_slice(&[9, 9]);
        let mut payload = look_alike.clone();
        payload.extend(vec![0x5a_u8; 20_000]);
        let src = dir.path("payload.bin");
        fs::write(&src, &payload).unwrap();
        let top = dir.path("top.bin");
        fs::write(&top, &payload).unwrap();
        let files = vec![
            ("overlays/payload.bin".to_owned(), src),
            ("top.bin".to_owned(), top),
        ];
        let out = dir.path("boot.img");
        write_fat32(&out, 64 * MIB, "HATOS-BOOT", &files).unwrap();
        let file = File::open(&out).unwrap();
        for (name, _) in &files {
            assert_eq!(
                read_fat_file(&file, 0, 64 * MIB, name).unwrap(),
                payload,
                "{name} must be byte-identical"
            );
        }
        let check = std::process::Command::new("fsck.fat")
            .arg("-n")
            .arg(&out)
            .output()
            .unwrap();
        assert!(
            check.status.success(),
            "{}",
            String::from_utf8_lossy(&check.stdout)
        );
    }

    #[test]
    fn fat32_volume_has_type_label_and_files() {
        let dir = TestDir::new("fat");
        let source = dir.path("kernel.src");
        fs::write(&source, vec![7_u8; 100_000]).unwrap();
        let config = dir.path("config.src");
        fs::write(&config, "arm_64bit=1\n").unwrap();
        let out = dir.path("boot.img");
        let files = vec![
            ("kernel8.img".to_owned(), source),
            ("config.txt".to_owned(), config),
        ];
        write_fat32(&out, 64 * MIB, "HATOS-BOOT", &files).unwrap();
        let file = File::open(&out).unwrap();
        assert_eq!(file.metadata().unwrap().len(), 64 * MIB);
        let sector = peek(&out, 0, 512);
        assert_eq!(&sector[71..82], b"HATOS-BOOT ");
        assert_eq!(&sector[82..87], b"FAT32");
        assert_eq!(
            hatos_fsprobe::fat_label(sector.as_slice().try_into().unwrap()).unwrap(),
            "HATOS-BOOT"
        );
        assert_eq!(
            read_fat_file(&file, 0, 64 * MIB, "kernel8.img").unwrap(),
            vec![7_u8; 100_000]
        );
        assert_eq!(
            read_fat_file(&file, 0, 64 * MIB, "config.txt").unwrap(),
            b"arm_64bit=1\n"
        );
        assert!(read_fat_file(&file, 0, 64 * MIB, "missing").is_err());
        // The same volume reopens with `fsck.fat` (when present) without complaint.
        if let Ok(status) = std::process::Command::new("fsck.fat")
            .arg("-n")
            .arg(&out)
            .output()
        {
            assert!(
                status.status.success(),
                "{}",
                String::from_utf8_lossy(&status.stdout)
            );
        }
    }

    #[test]
    fn parse_list_inserts_parents_and_skips_nodes() {
        let entries = parse_list("dir /usr/bin 755 0 0\nnod /dev/console 600 0 0 c 5 1\npipe /p 600 0 0\nsock /s 600 0 0\n# c\n\n").unwrap();
        let paths: Vec<_> = entries
            .iter()
            .map(|e| e.path.to_str().unwrap().to_owned())
            .collect();
        assert_eq!(paths, ["usr", "usr/bin"]);
        assert_eq!(entries[0].mode, 0o755);
        assert_eq!(entries[1].kind, EntryKind::Dir);
    }

    #[test]
    fn parse_list_handles_files_links_duplicates_and_modes() {
        let dir = TestDir::new("list");
        let src = dir.path("a.src");
        fs::write(&src, "x").unwrap();
        let text = format!(
            "file /bin/tool {} 4755 1 2\nslink /bin/t tool 777 0 0\ndir /bin 700 3 4\ndir / 755 0 0\nfile /x {} 600 0 0 2\n",
            src.display(),
            src.display()
        );
        let entries = parse_list(&text).unwrap();
        let by = |p: &str| {
            entries
                .iter()
                .find(|e| e.path.as_path() == std::path::Path::new(p))
                .unwrap()
        };
        // The explicit `dir /bin` later in the list updates the inserted parent in place.
        assert_eq!(entries[0].path, PathBuf::from("bin"));
        assert_eq!(
            (by("bin").mode, by("bin").uid, by("bin").gid),
            (0o700, 3, 4)
        );
        assert_eq!(
            (by("bin/tool").mode, by("bin/tool").uid, by("bin/tool").gid),
            (0o4755, 1, 2)
        );
        assert_eq!(by("bin/t").kind, EntryKind::Symlink("tool".into()));
        assert_eq!(by("x").kind, EntryKind::File(src));
        assert_eq!(entries.len(), 4);
    }

    #[test]
    fn data_layout_parses_the_shipped_file() {
        let text = fs::read_to_string(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../config/data-layout"
        ))
        .unwrap();
        let layout = parse_layout(&text).unwrap();
        assert_eq!(layout.version, 1);
        let paths: Vec<_> = layout
            .dirs
            .iter()
            .map(|d| d.path.to_str().unwrap())
            .collect();
        assert_eq!(
            paths,
            [
                "home",
                "home/root",
                "var",
                "var/lib",
                "var/lib/hatos",
                "var/lib/hatos/usr-local",
                "var/lib/hatos/etc-local",
                "var/log"
            ]
        );
        assert_eq!(layout.dirs[1].mode, 0o700);
    }

    #[test]
    fn spec_comes_from_the_shared_feature_file() {
        let spec = Ext4Spec::shared(64);
        assert_eq!(spec.journal_mib, 64);
        assert_eq!(
            spec.features.join(","),
            "has_journal,ext_attr,filetype,extent,flex_bg,sparse_super,large_file,huge_file,dir_nlink,extra_isize,metadata_csum"
        );
    }

    #[test]
    fn mke2fs_command_line_is_the_documented_one() {
        let spec = Ext4Spec::shared(64);
        let cmd = ext4::mke2fs_command(
            &spec,
            "out.img".as_ref(),
            8192 * 1024,
            "hatos-root",
            Some("stage".as_ref()),
        );
        let args: Vec<String> = cmd
            .get_args()
            .map(|a| a.to_string_lossy().into_owned())
            .collect();
        assert_eq!(
            args.join(" "),
            "-q -F -T hatos -O none,has_journal,ext_attr,filetype,extent,flex_bg,sparse_super,large_file,huge_file,dir_nlink,extra_isize,metadata_csum -b 4096 -I 256 -J size=64 -E lazy_itable_init=0,lazy_journal_init=0,root_owner=0:0 -L hatos-root -d stage out.img 8192k"
        );
        let envs: Vec<_> = cmd.get_envs().collect();
        assert_eq!(envs.len(), 1);
        assert_eq!(envs[0].0, "MKE2FS_CONFIG");
        assert!(
            envs[0]
                .1
                .unwrap()
                .to_str()
                .unwrap()
                .ends_with("config/mke2fs.conf")
        );
        assert!(std::path::Path::new(ext4::MKE2FS_CONFIG).is_file());
    }

    #[test]
    fn ext4_image_has_the_exact_hatos_masks() {
        let dir = TestDir::new("masks");
        let check = |path: &std::path::Path| {
            let m = ext4::read_masks(path).unwrap();
            assert_eq!(
                (m.compat, m.incompat, m.ro_compat),
                EXPECTED_MASKS,
                "{}",
                path.display()
            );
            assert_eq!(
                (m.journal_compat, m.journal_incompat),
                (0, 0),
                "a fresh journal has compat and incompat 0x0"
            );
        };
        let small = dir.path("small.img");
        ext4::make_ext4(&[], &small, 16 * MIB, "hatos-test", 4).unwrap();
        check(&small);
        // The full-size slots, as sparse files (the worklog records these observed values).
        let parts = layout(32_u64 << 30).unwrap();
        let p2 = dir.path("p2.img");
        ext4::make_ext4(&[], &p2, parts[1].len(), "hatos-root", ext4::JOURNAL_MIB).unwrap();
        check(&p2);
        let p4 = dir.path("p4.img");
        ext4::make_ext4(&[], &p4, parts[3].len(), "hatos-data", ext4::JOURNAL_MIB).unwrap();
        check(&p4);
    }

    #[test]
    fn host_mke2fs_conf_is_not_read() {
        // The child's MKE2FS_CONFIG is the pinned profile whatever the parent has;
        // and a volume made while the profile is in force has exactly the HATOS masks
        // (an /etc profile with base_features would add dir_index and resize_inode).
        let spec = Ext4Spec::shared(4);
        let cmd = ext4::mke2fs_command(&spec, "x".as_ref(), 4096 * 1024, "l", None);
        let pinned = cmd
            .get_envs()
            .find(|(k, _)| *k == "MKE2FS_CONFIG")
            .and_then(|(_, v)| v)
            .unwrap();
        assert!(pinned.to_str().unwrap().ends_with("/config/mke2fs.conf"));
        let profile = fs::read_to_string(pinned).unwrap();
        assert!(profile.contains("hatos = {"));
        assert!(
            !profile
                .lines()
                .any(|l| !l.trim_start().starts_with('#') && l.contains("base_features"))
        );
        assert!(profile.contains("enable_periodic_fsck = 0"));
        let dir = TestDir::new("conf");
        let image = dir.path("v.img");
        ext4::make_ext4(&[], &image, 16 * MIB, "l", 4).unwrap();
        let m = ext4::read_masks(&image).unwrap();
        assert_eq!(m.compat & 0x30, 0, "no resize_inode or dir_index");
    }

    /// Set in the child that [`a_competing_host_profile_in_the_environment_changes_nothing`]
    /// starts; the child builds the volume with the competing profile in its
    /// environment from the start, so no test thread ever calls `set_var`.
    const COMPETING_CHILD: &str = "HATOS_IMAGE_TEST_COMPETING_PROFILE";

    #[test]
    fn a_competing_host_profile_in_the_environment_changes_nothing() {
        if let Some(dir) = std::env::var_os(COMPETING_CHILD) {
            let image = PathBuf::from(dir).join("v.img");
            ext4::make_ext4(&[], &image, 16 * MIB, "l", 4).unwrap();
            let m = ext4::read_masks(&image).unwrap();
            assert_eq!(
                (m.compat, m.incompat, m.ro_compat),
                EXPECTED_MASKS,
                "the pinned profile won over the environment's"
            );
            assert_eq!(m.compat & 0x30, 0, "no resize_inode or dir_index");
            return;
        }
        // A profile that would add resize_inode and dir_index to every volume.
        let dir = TestDir::new("competing");
        let competing = dir.path("competing.conf");
        fs::write(
            &competing,
            "[defaults]\n\tbase_features = sparse_super,large_file,filetype,resize_inode,dir_index,ext_attr\n\tblocksize = 1024\n\tinode_size = 128\n[fs_types]\n\thatos = {\n\t\tfeatures = has_journal\n\t}\n",
        )
        .unwrap();
        let out = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "tests::basic::positive::a_competing_host_profile_in_the_environment_changes_nothing",
                "--test-threads=1",
                "--nocapture",
            ])
            .env("MKE2FS_CONFIG", &competing)
            .env(COMPETING_CHILD, &dir.0)
            .output()
            .unwrap();
        let text = format!(
            "{}{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        assert!(out.status.success(), "{text}");
        assert!(text.contains("1 passed"), "the child ran the check: {text}");
        assert!(dir.path("v.img").exists());
    }

    #[test]
    fn ext4_has_root_ownership_modes_and_links() {
        let dir = TestDir::new("owner");
        let key = dir.path("host_key.src");
        fs::write(&key, "secret").unwrap();
        let list = format!(
            "dir /etc/ssh 700 0 0\nfile /etc/ssh/host_key {} 600 0 0\nslink /bin usr/bin 777 0 0\ndir /usr/bin 755 0 0\nfile /usr/bin/tool {} 4755 0 0\n",
            key.display(),
            key.display()
        );
        let entries = parse_list(&list).unwrap();
        let image = dir.path("root.img");
        ext4::make_ext4(&entries, &image, 16 * MIB, "hatos-root", 4).unwrap();
        let stat = debugfs("stat /etc/ssh/host_key", &image);
        assert!(stat.contains("User:     0   Group:     0"), "{stat}");
        assert!(stat.contains("Mode:  0600"), "{stat}");
        assert!(debugfs("stat /bin", &image).contains("Fast link dest: \"usr/bin\""));
        assert!(debugfs("stat /usr/bin/tool", &image).contains("Mode:  04755"));
        let root = debugfs("stat /", &image);
        assert!(root.contains("Mode:  0755"), "{root}");
        assert!(root.contains("User:     0   Group:     0"), "{root}");
        assert!(!debugfs("ea_list /etc/ssh/host_key", &image).contains("security.selinux"));
        ext4::verify_ext4(&entries, &image).unwrap();
    }

    #[test]
    fn version_parsing_accepts_147() {
        assert_eq!(
            ext4::parse_version(
                "mke2fs 1.47.4 (6-Mar-2025)\n\tUsing EXT2FS Library version 1.47.4\n"
            )
            .unwrap(),
            E2fsVersion {
                major: 1,
                minor: 47,
                patch: 4
            }
        );
        assert!(
            ext4::check_tools().is_ok(),
            "the host needs e2fsprogs 1.47.x"
        );
    }
}

mod negative {
    use super::*;

    #[test]
    fn make_ext4_refuses_unsupported_tools_before_creating_anything() {
        let dir = TestDir::new("gate");
        let out = dir.path("v.img");
        let e = ext4::make_ext4_gated(
            || ext4::check_program_with("mke2fs", || Ok("mke2fs 1.46.6 (1-Feb-2023)".to_owned())),
            &[],
            &out,
            16 * MIB,
            "l",
            4,
        )
        .unwrap_err();
        assert!(e.to_string().contains("1.47"), "{e}");
        assert!(!out.exists(), "nothing was created");
        for program in ["debugfs", "e2fsck"] {
            let e = ext4::check_program_with(program, || {
                Err(std::io::Error::from(std::io::ErrorKind::NotFound))
            })
            .unwrap_err();
            assert!(e.to_string().contains(program), "{e}");
        }
        assert!(ext4::check_tools().is_ok(), "the host tools are 1.47.x");
    }

    #[test]
    fn debugfs_exit_zero_does_not_hide_a_failed_command() {
        let dir = TestDir::new("debugfs-exit0");
        let image = dir.path("v.img");
        ext4::make_ext4(&[], &image, 16 * MIB, "l", 4).unwrap();
        let script = dir.path("s");
        fs::write(
            &script,
            "sif / uid 0\nsif /nonexistent mode 0100644\nbogus_command\n",
        )
        .unwrap();
        // Real debugfs: exit status or not, the command errors are on stderr.
        let e = ext4::run_debugfs(&["-w", "-f"], &script, &image).unwrap_err();
        assert!(e.to_string().contains("File not found"), "{e}");
        // The stderr classifier: only the version banner is legitimate.
        assert_eq!(
            ext4::debugfs_script_failure("debugfs 1.47.4 (6-Mar-2025)\n"),
            None
        );
        assert_eq!(ext4::debugfs_script_failure(""), None);
        assert_eq!(
            ext4::debugfs_script_failure(
                "debugfs 1.47.4 (6-Mar-2025)\nCouldn't parse 'nope' for field uid.\n"
            )
            .as_deref(),
            Some("Couldn't parse 'nope' for field uid.")
        );
        assert_eq!(
            ext4::debugfs_script_failure("\ndebugfs: Command not found x\n").as_deref(),
            Some("debugfs: Command not found x")
        );
        assert!(ext4::debugfs_script_failure("/a: File not found by ext2_lookup\n").is_some());
        // Not the banner: no version digit, or no date in parentheses.
        assert!(ext4::debugfs_script_failure("debugfs: stat /\n").is_some());
        assert!(ext4::debugfs_script_failure("debugfs 1.47.4\n").is_some());
    }

    #[test]
    fn debugfs_stat_output_with_timestamps_is_not_a_failure() {
        let dir = TestDir::new("debugfs-stat");
        let image = dir.path("v.img");
        ext4::make_ext4(&[], &image, 16 * MIB, "l", 4).unwrap();
        let script = dir.path("s");
        fs::write(&script, "stat /\nsif / uid 1234\n").unwrap();
        let text = ext4::run_debugfs(&["-w", "-f"], &script, &image).unwrap();
        assert!(text.contains("crtime:"), "{text}");
        assert!(debugfs("stat /", &image).contains("User:  1234"));
    }

    #[test]
    fn non_power_of_two_size_is_rejected() {
        assert!(layout(33 * 1024 * 1024 * 1024).is_err());
    }

    #[test]
    fn too_small_image_is_rejected() {
        assert!(layout(16 * 1024 * 1024 * 1024).is_err());
    }

    #[test]
    fn size_beyond_u32_sectors_is_rejected() {
        let e = layout(1_u64 << 42).unwrap_err();
        assert!(e.to_string().contains("u32"), "{e}");
    }

    #[test]
    fn parse_list_rejects_dotdot() {
        assert!(parse_list("dir /usr/../escape 755 0 0\n").is_err());
    }

    #[test]
    fn parse_list_reports_missing_source_file() {
        let e =
            parse_list("dir /a 755 0 0\nfile /missing build/nonexistent-fsprobe-source 644 0 0\n")
                .unwrap_err();
        assert!(e.to_string().contains("line 2"), "{e}");
    }

    #[test]
    fn parse_list_rejects_malformed_lines() {
        for bad in [
            "bogus /a 755 0 0",
            "dir /a",
            "dir /a 999 0 0",
            "dir /a 755 x 0",
            "file /a 755",
            "dir /a 755 0 0\nfile /a /dev/null 644 0 0",
        ] {
            assert!(parse_list(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn root_entries_below_data_mounts_are_rejected() {
        for path in [
            "/home/x",
            "/var/x",
            "/usr/local/x",
            "/etc/local/x",
            "/data/x",
            "/tmp/x",
            "/var/lib/hatos/y",
        ] {
            let entries = parse_list(&format!("dir {path} 755 0 0\n")).unwrap();
            assert!(check_root_entries(&entries).is_err(), "{path}");
        }
        // The empty mount-point directories themselves, and look-alikes, are fine.
        let ok = parse_list("dir /home 755 0 0\ndir /var 755 0 0\ndir /usr/local 755 0 0\ndir /etc/local 755 0 0\ndir /data 755 0 0\ndir /tmp 1777 0 0\ndir /usr/locale/x 755 0 0\ndir /homes/x 755 0 0\n").unwrap();
        check_root_entries(&ok).unwrap();
    }

    #[test]
    fn data_layout_rejects_bad_input() {
        for bad in [
            "",
            "dir /home 755\n",
            "version 1\nversion 2\n",
            "version 1\ndir /a/b 755\n",
            "version 1\ndir /home 755\ndir /home 755\n",
            "version 1\ndir /../x 755\n",
            "version 1\nfoo\n",
            "version x\n",
            "version 1\ndir / 755\n",
        ] {
            assert!(parse_layout(bad).is_err(), "{bad:?}");
        }
    }

    /// The host builds p4 from the manifest the guest re-reads at every boot,
    /// so a manifest one side accepts and the other refuses ships a broken
    /// layout. Both public parsers must agree on every case.
    #[test]
    fn host_and_guest_agree_on_every_data_layout_manifest() {
        let shipped = fs::read_to_string(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../config/data-layout"
        ))
        .unwrap();
        let cases = [
            shipped.as_str(),
            "version 1\ndir /home 755\n",
            "version 1\ndir /a/./b 755\ndir /a 755\n",
            "version 1\ndir /a 755\ndir /a/./b 755\n",
            "version 1\ndir /.hatos-layout 755\n",
            "version 1\ndir /.hatos-layout.lock 755\n",
            "version 1\ndir /.hatos-layoutx 755\n",
            "version 1\ndir /home 755\ndir /home/.hatos-layout 755\n",
            "version 1\ndir home 755\n",
            "version 1\ndir ./home 755\n",
            "version 1\ndir /../x 755\n",
            "version 1\ndir / 755\n",
            "version 1\ndir /a 7777\n",
            "version 1\ndir /a 10000\n",
            "version 1\ndir /a/b 755\n",
            "dir /home 755\n",
            "",
        ];
        for text in cases {
            let host = parse_layout(text).map(|_| ());
            let guest = hatos_mount::parse_layout(text).map(|_| ());
            assert_eq!(
                host.is_ok(),
                guest.is_ok(),
                "{text:?}: host {host:?}, guest {guest:?}"
            );
        }
        let reserved = parse_layout("version 1\ndir /.hatos-layout 755\n").unwrap_err();
        assert!(reserved.to_string().contains("reserved"), "{reserved}");
    }

    #[test]
    fn staging_refuses_paths_through_symlinks() {
        let dir = TestDir::new("stage");
        let entries = parse_list("slink /a /tmp 777 0 0\ndir /a/x 755 0 0\n").unwrap();
        let stage = dir.path("stage");
        fs::create_dir(&stage).unwrap();
        let e = ext4::stage_entries(&entries, &stage).unwrap_err();
        assert!(e.to_string().contains("symbolic link"), "{e}");
        let image = dir.path("v.img");
        assert!(ext4::make_ext4(&entries, &image, 16 * MIB, "x", 4).is_err());
    }

    #[test]
    fn unsupported_e2fsprogs_version_is_refused() {
        for (text, needle) in [
            ("mke2fs 1.46.5 (30-Dec-2021)", "1.46.5"),
            ("mke2fs 1.48.0 (1-Jan-2030)", "1.48.0"),
            ("mke2fs 2.0.1", "2.0.1"),
            ("garbage", "cannot read"),
        ] {
            let e = ext4::check_tools_with(|| Ok(text.to_owned())).unwrap_err();
            assert!(e.to_string().contains(needle), "{e}");
            assert!(e.to_string().contains("e2fsprogs 1.47.x"), "{e}");
        }
        let missing =
            ext4::check_tools_with(|| Err(std::io::ErrorKind::NotFound.into())).unwrap_err();
        assert!(missing.to_string().contains("e2fsprogs"), "{missing}");
        let other = ext4::check_tools_with(|| Err(std::io::Error::other("boom"))).unwrap_err();
        assert_eq!(other.to_string(), "boom");
    }

    #[test]
    fn ext4_verification_detects_a_wrong_owner() {
        let dir = TestDir::new("verify");
        let entries = parse_list("dir /etc 755 0 0\nslink /l etc 777 0 0\n").unwrap();
        let image = dir.path("root.img");
        ext4::make_ext4(&entries, &image, 16 * MIB, "hatos-root", 4).unwrap();
        ext4::verify_ext4(&entries, &image).unwrap();
        let out = std::process::Command::new("debugfs")
            .args(["-w", "-R", "sif /etc uid 1000"])
            .arg(&image)
            .output()
            .unwrap();
        assert!(out.status.success());
        let e = ext4::verify_ext4(&entries, &image).unwrap_err();
        assert!(
            e.to_string().contains("/etc") && e.to_string().contains("owner 1000:0"),
            "{e}"
        );
        // A wrong mode, a wrong type and a missing path are caught too.
        let modes = parse_list("dir /etc 700 0 0\n").unwrap();
        assert!(
            ext4::verify_ext4(&modes, &image)
                .unwrap_err()
                .to_string()
                .contains("mode")
        );
        let real = dir.path("real.src");
        fs::write(&real, "x").unwrap();
        let types = parse_list(&format!("file /etc {} 755 0 0\n", real.display())).unwrap();
        assert!(
            ext4::verify_ext4(&types, &image)
                .unwrap_err()
                .to_string()
                .contains("type")
        );
        let missing = parse_list("dir /nope 755 0 0\n").unwrap();
        assert!(
            ext4::verify_ext4(&missing, &image)
                .unwrap_err()
                .to_string()
                .contains("/nope: File not found")
        );
        let links = parse_list("slink /l other 777 0 0\n").unwrap();
        assert!(
            ext4::verify_ext4(&links, &image)
                .unwrap_err()
                .to_string()
                .contains("link target")
        );
    }

    #[test]
    fn paths_debugfs_cannot_take_are_refused() {
        let entries = parse_list("dir /has space 755 0 0\n");
        // The list parser splits on whitespace, so a space is a field error there ...
        assert!(entries.is_err());
        let quoted = parse_list("dir /a\"b 755 0 0\n").unwrap();
        let dir = TestDir::new("quote");
        assert!(ext4::make_ext4(&quoted, &dir.path("v.img"), 16 * MIB, "x", 4).is_err());
    }

    #[test]
    fn decode_rejects_unknown_types_and_overlaps() {
        let mut p = layout(32_u64 << 30).unwrap();
        let mut sector = encode_mbr(&p, 1);
        sector[0x1be + 4] = 0x07;
        assert!(decode_mbr(&sector).is_none());
        p[1].start_lba = p[0].start_lba;
        assert!(decode_mbr(&encode_mbr(&p, 1)).is_none());
        let mut empty = layout(32_u64 << 30).unwrap();
        empty[2].sectors = 0;
        assert!(decode_mbr(&encode_mbr(&empty, 1)).is_none());
    }

    #[test]
    fn bad_boot_file_names_are_refused() {
        let dir = TestDir::new("badboot");
        let src = dir.path("s");
        fs::write(&src, "x").unwrap();
        for name in [
            "",
            "../x",
            "a//b",
            "./x",
            "/abs",
            "dir/",
            "overlays/../x",
            "..",
        ] {
            let r = write_fat32(
                &dir.path("b.img"),
                64 * MIB,
                "L",
                &[(name.to_owned(), src.clone())],
            );
            assert!(r.is_err(), "{name:?}");
        }
        let missing = write_fat32(
            &dir.path("b.img"),
            64 * MIB,
            "L",
            &[("x".to_owned(), dir.path("nope"))],
        );
        assert!(missing.unwrap_err().to_string().contains("nope"));
    }
}

mod robustness {
    use super::*;

    #[test]
    fn garbage_sector_decodes_to_none() {
        assert!(decode_mbr(&[0xa5; 512]).is_none());
        assert!(decode_mbr(&[0; 512]).is_none());
    }

    #[test]
    fn sparse_helpers_round_trip_and_compare() {
        use crate::sparse::{
            ZeroMode, clone_file, copy_range, data_extents, punch, ranges_equal, sha256_file,
            sha256_range,
        };
        let dir = TestDir::new("sparse");
        let a = dir.path("a");
        let file = fs::OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(true)
            .open(&a)
            .unwrap();
        file.set_len(4 * MIB).unwrap();
        poke(&a, 100_000, &[1; 5000]);
        poke(&a, 3 * MIB, &vec![2; 70_000]);
        let b = dir.path("b");
        let dst = fs::OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(true)
            .open(&b)
            .unwrap();
        dst.set_len(4 * MIB).unwrap();
        poke(&b, 2 * MIB, &[9; 4096]); // stale bytes in the destination
        copy_range(&file, 0, &dst, 0, 4 * MIB, ZeroMode::Punch).unwrap();
        assert!(ranges_equal(&file, &dst, 0, 4 * MIB).unwrap());
        assert_eq!(sha256_file(&file).unwrap(), sha256_file(&dst).unwrap());
        assert_eq!(peek(&b, 2 * MIB, 4), [0; 4]);
        // Skip mode leaves stale bytes alone, so the ranges then differ.
        poke(&b, 2 * MIB, &[9; 4096]);
        copy_range(&file, 0, &dst, 0, 4 * MIB, ZeroMode::Skip).unwrap();
        assert!(!ranges_equal(&file, &dst, 0, 4 * MIB).unwrap());
        punch(&dst, 2 * MIB, 4096).unwrap();
        assert!(ranges_equal(&file, &dst, 0, 4 * MIB).unwrap());
        assert_ne!(
            sha256_range(&file, 0, 4096).unwrap(),
            sha256_range(&file, 100_000 - 100_000 % 4096, 4096).unwrap()
        );
        let extents = data_extents(&file, 0, 4 * MIB).unwrap();
        assert!(!extents.is_empty() && extents.iter().all(|(s, e)| s < e));
        let c = dir.path("c");
        let cloned = fs::OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(true)
            .open(&c)
            .unwrap();
        clone_file(&file, &cloned).unwrap();
        assert!(ranges_equal(&file, &cloned, 0, 4 * MIB).unwrap());
        assert_eq!(cloned.metadata().unwrap().len(), 4 * MIB);
        // A range that runs past the end of the source reads as zeros there
        // (a hole), not an error: Skip leaves the destination's bytes there,
        // Punch clears them.
        let past = dir.path("past");
        let past_file = fs::OpenOptions::new()
            .read(true)
            .write(true)
            .create_new(true)
            .open(&past)
            .unwrap();
        past_file.set_len(8 * MIB).unwrap();
        poke(&past, 6 * MIB, &[0xab; 4096]);
        copy_range(&file, 0, &past_file, 0, 8 * MIB, ZeroMode::Skip).unwrap();
        assert_eq!(peek(&past, 6 * MIB, 4096), [0xab; 4096]);
        assert!(ranges_equal(&file, &past_file, 0, 4 * MIB).unwrap());
        copy_range(&file, 0, &past_file, 0, 8 * MIB, ZeroMode::Punch).unwrap();
        assert_eq!(peek(&past, 6 * MIB, 4096), [0; 4096]);
        assert!(ranges_equal(&file, &past_file, 0, 4 * MIB).unwrap());
    }

    #[test]
    fn extent_seeking_that_is_unsupported_falls_back_to_a_dense_range() {
        use crate::sparse::data_extents_with;
        let dir = TestDir::new("seek-einval");
        let a = dir.path("a");
        fs::write(&a, [1_u8; 100]).unwrap();
        let file = File::open(&a).unwrap();
        let einval = |_: &File, _: u64, _: libc::c_int| -> std::io::Result<Option<u64>> {
            Err(std::io::Error::from_raw_os_error(libc::EINVAL))
        };
        assert_eq!(
            data_extents_with(&file, 0, 100, einval).unwrap(),
            [(0, 100)]
        );
        let eio = |_: &File, _: u64, _: libc::c_int| -> std::io::Result<Option<u64>> {
            Err(std::io::Error::from_raw_os_error(libc::EIO))
        };
        assert!(data_extents_with(&file, 0, 100, eio).is_err());
        // A dense fallback never reaches past the end of the file: the rest
        // reads as a hole, as with extent seeking.
        assert_eq!(
            data_extents_with(&file, 0, 300, einval).unwrap(),
            [(0, 100)]
        );
        assert_eq!(data_extents_with(&file, 150, 300, einval).unwrap(), []);
        let hole_einval = |f: &File, pos: u64, whence: libc::c_int| {
            if whence == libc::SEEK_HOLE {
                Err(std::io::Error::from_raw_os_error(libc::EINVAL))
            } else {
                Ok(Some(pos.min(f.metadata()?.len())))
            }
        };
        assert_eq!(
            data_extents_with(&file, 10, 300, hole_einval).unwrap(),
            [(10, 100)]
        );
    }

    #[test]
    fn a_copy_past_the_source_end_completes_without_extent_seeking() {
        use crate::sparse::{ZeroMode, copy_range_with};
        let dir = TestDir::new("seek-einval-copy");
        let (a, b) = (dir.path("a"), dir.path("b"));
        fs::write(&a, [1_u8; 8192]).unwrap();
        fs::write(&b, [7_u8; 16384]).unwrap();
        let src = File::open(&a).unwrap();
        let dst = fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open(&b)
            .unwrap();
        let einval = |_: &File, _: u64, _: libc::c_int| -> std::io::Result<Option<u64>> {
            Err(std::io::Error::from_raw_os_error(libc::EINVAL))
        };
        copy_range_with(&src, 0, &dst, 0, 16384, ZeroMode::Skip, einval).unwrap();
        assert_eq!(peek(&b, 0, 8192), [1; 8192]);
        assert_eq!(peek(&b, 8192, 8192), [7; 8192], "Skip keeps the tail");
        copy_range_with(&src, 0, &dst, 0, 16384, ZeroMode::Punch, einval).unwrap();
        assert_eq!(peek(&b, 8192, 8192), [0; 8192], "Punch clears the tail");
    }

    #[test]
    fn partition_reads_never_overflow_the_absolute_offset() {
        use crate::probe::PartReader;
        use hatos_fsprobe::ReadAt;
        let dir = TestDir::new("part-overflow");
        let a = dir.path("a");
        fs::write(&a, [0_u8; 4096]).unwrap();
        let file = File::open(&a).unwrap();
        let mut r = PartReader {
            file: &file,
            offset: u64::MAX - 100,
            len: 4096,
        };
        let mut buf = [0_u8; 1024];
        assert!(r.read_exact_at_offset(&mut buf, 1024).is_err());
        assert!(ext4::read_masks_at(&file, u64::MAX, 2048).is_err());
    }

    #[test]
    fn partition_math_is_consistent() {
        let p = Partition {
            start_lba: 10,
            sectors: 4,
            kind: PartKind::Linux,
        };
        assert_eq!(
            (p.offset(), p.len(), p.end()),
            (10 * SECTOR, 4 * SECTOR, 14 * SECTOR)
        );
        assert_eq!(PartKind::Linux.type_byte(), 0x83);
    }
}

mod debugfs_runs {
    use super::*;
    use crate::{Entry, ext4::ownership_script};

    fn dir_entry(path: &str) -> Entry {
        Entry {
            path: PathBuf::from(path),
            kind: EntryKind::Dir,
            mode: 0o755,
            uid: 0,
            gid: 0,
        }
    }

    #[test]
    fn a_path_longer_than_a_debugfs_word_is_an_input_error() {
        let base = vec!["x".repeat(200); 5].join("/");
        // `/` + 1004 + `/` + 18 = 1024 bytes, the longest word a script may hold.
        let at_limit = format!("{base}/{}", "y".repeat(18));
        assert_eq!(at_limit.len() + 1, 1024);
        ownership_script(&[dir_entry(&at_limit)]).unwrap();
        let over = format!("{base}/{}", "y".repeat(19));
        let e = ownership_script(&[dir_entry(&over)]).unwrap_err();
        assert!(e.to_string().contains("1024"), "{e}");
        assert!(ext4::verify_script(&[dir_entry(&over)]).is_err());
    }

    #[test]
    fn scripts_reach_debugfs_without_a_shared_file() {
        let dir = TestDir::new("private-scripts");
        let image = dir.path("v.img");
        // Names a concurrent call in this process would have shared: if either
        // is used, the directory in the way fails the build.
        let pid = std::process::id();
        fs::create_dir(dir.path(&format!(".hatos-debugfs-{pid}.script"))).unwrap();
        fs::create_dir(image.with_extension(format!("verify-{pid}.script"))).unwrap();
        ext4::make_ext4(&[dir_entry("etc")], &image, 16 * MIB, "l", 4).unwrap();
    }

    #[test]
    fn a_short_symlink_target_with_a_quote_verifies() {
        let dir = TestDir::new("quote-link");
        let image = dir.path("v.img");
        let link = Entry {
            path: PathBuf::from("q"),
            kind: EntryKind::Symlink("tar\"get\"x".to_owned()),
            mode: 0o777,
            uid: 0,
            gid: 0,
        };
        ext4::make_ext4(&[link], &image, 16 * MIB, "l", 4).unwrap();
        // A wrong target is still caught.
        let wrong = Entry {
            path: PathBuf::from("q"),
            kind: EntryKind::Symlink("tar\"get".to_owned()),
            mode: 0o777,
            uid: 0,
            gid: 0,
        };
        let e = ext4::verify_ext4(&[wrong], &image).unwrap_err();
        assert!(e.to_string().contains("link target"), "{e}");
    }
}
