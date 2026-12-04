use std::{
    fs::{self, File},
    io::ErrorKind,
    path::{Path, PathBuf},
};

use hatos_fsprobe::{Ext4Super, seal_journal_superblock, seal_superblock};

use super::support::{Env, MIB, TestDir, dead_pid, env, env_with, ofd_lock, peek, poke};
use crate::{
    ext4,
    install::{Inputs, Outcome, Plan, decide, decide_with, install_with},
    lock::{lock_image, lock_image_with},
    mbr::{PartKind, Partition, decode_mbr, encode_mbr, layout},
    probe::{
        DataIdentity, Masks, VolumeState, check_data_identity, check_data_identity_for, probe_data,
        read_generation, read_generation_of,
    },
    sparse::{sha256_file, sha256_range},
    testing::{CorruptOp, corrupt_for_test},
};

/// Prepared slot images with recognizable patterns, so install tests skip mke2fs.
fn fake_inputs(env: &Env) -> Inputs {
    let boot = env.dir.path("fake-boot.img");
    fs::write(&boot, vec![0x11_u8; 1 << 20]).unwrap();
    let root = env.dir.path("fake-root.img");
    fs::write(&root, vec![0x22_u8; 1 << 20]).unwrap();
    let swap = env.dir.path("fake-swap.img");
    fs::write(&swap, vec![0x33_u8; 4096]).unwrap();
    Inputs {
        boot_files: env.args.boot_files.clone(),
        boot,
        root,
        swap,
        rootfs_list: env.args.rootfs_list.clone(),
        data_layout: env.args.data_layout.clone(),
        data_label: "hatos-data".to_owned(),
    }
}

fn fake_data(env: &Env) -> impl FnOnce() -> std::io::Result<PathBuf> + use<> {
    let path = env.dir.path("fake-data.img");
    move || {
        fs::write(&path, vec![0x44_u8; 1 << 20])?;
        Ok(path)
    }
}

fn run_install(env: &Env, reset: bool, inputs: &Inputs) -> std::io::Result<(Outcome, Vec<String>)> {
    let mut warnings = Vec::new();
    let outcome = install_with(
        &env.parts,
        env.image(),
        env.size,
        reset,
        inputs,
        fake_data(env),
        &mut |w| warnings.push(w.to_owned()),
    )?;
    Ok((outcome, warnings))
}

fn p4_range_hash(env: &Env) -> String {
    let p4 = env.parts[3];
    sha256_range(&File::open(env.image()).unwrap(), p4.offset(), p4.len()).unwrap()
}

/// Edit p4's primary superblock and reseal its checksum.
fn edit_superblock(env: &Env, edit: impl FnOnce(&mut [u8; 1024])) {
    let at = env.parts[3].offset() + 1024;
    let mut sb: [u8; 1024] = peek(env.image(), at, 1024).try_into().unwrap();
    edit(&mut sb);
    seal_superblock(&mut sb);
    poke(env.image(), at, &sb);
}

mod positive {
    use super::*;

    #[test]
    fn create_writes_the_table_and_all_four_partitions() {
        let env = env("create");
        assert_eq!(env.build().unwrap(), Outcome::Created);
        let file = File::open(env.image()).unwrap();
        assert_eq!(file.metadata().unwrap().len(), env.size);
        let mbr: [u8; 512] = peek(env.image(), 0, 512).try_into().unwrap();
        assert_eq!(decode_mbr(&mbr), Some(env.parts));
        let id = probe_data(&file, &env.parts[3]).unwrap();
        assert_eq!(
            (id.label.as_str(), id.block_size, id.state),
            ("hatos-data", 4096, VolumeState::Clean)
        );
        assert_eq!(
            id.masks,
            Masks {
                compat: 0x0c,
                incompat: 0x242,
                ro_compat: 0x46b,
                journal_incompat: 0
            }
        );
        assert_eq!(check_data_identity(&id, &env.parts[3]), Ok(None));
        let p2 = env.parts[1];
        let sb: [u8; 1024] = peek(env.image(), p2.offset() + 1024, 1024)
            .try_into()
            .unwrap();
        assert_eq!(Ext4Super::parse(&sb).unwrap().label, "hatos-root");
        let swap: [u8; 4096] = peek(env.image(), env.parts[2].offset(), 4096)
            .try_into()
            .unwrap();
        assert_eq!(hatos_fsprobe::swap_label(&swap).unwrap(), "hatos-swap");
        let fat: [u8; 512] = peek(env.image(), env.parts[0].offset(), 512)
            .try_into()
            .unwrap();
        assert_eq!(hatos_fsprobe::fat_label(&fat).unwrap(), "HATOS-BOOT");
        let masks = ext4::read_masks_at(&file, p2.offset(), p2.len()).unwrap();
        assert_eq!(
            (masks.compat, masks.incompat, masks.ro_compat),
            ext4::EXPECTED_MASKS
        );
        // No build debris is left beside the image.
        let names: Vec<_> = fs::read_dir(env.dir.path(""))
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        assert!(names.iter().all(|n| !n.starts_with(".hatos-")), "{names:?}");
    }

    #[test]
    fn update_preserves_data_partition() {
        let mut env = env("update");
        assert_eq!(env.build().unwrap(), Outcome::Created);
        // A marker in free space of p4 (the volume is 16 MiB; block 3000 is unused).
        poke(env.image(), env.parts[3].offset() + 12 * MIB, &[0xab; 4096]);
        let before = p4_range_hash(&env);
        let hostname = env.dir.path("hostname.src");
        fs::write(&hostname, "changed\n").unwrap();
        fs::write(env.dir.path("generation"), "gen-0002\n").unwrap();
        let p2_before = sha256_range(
            &File::open(env.image()).unwrap(),
            env.parts[1].offset(),
            env.parts[1].len(),
        )
        .unwrap();
        env.args.reset = false;
        let (outcome, warnings) = env.build_collecting().unwrap();
        assert_eq!(outcome, Outcome::Updated);
        assert!(warnings.is_empty(), "{warnings:?}");
        assert_eq!(p4_range_hash(&env), before);
        assert_eq!(
            peek(env.image(), env.parts[3].offset() + 12 * MIB, 4),
            [0xab; 4]
        );
        let p2_after = sha256_range(
            &File::open(env.image()).unwrap(),
            env.parts[1].offset(),
            env.parts[1].len(),
        )
        .unwrap();
        assert_ne!(p2_before, p2_after, "p2 carries the new content");
        assert_eq!(
            read_generation_of(&File::open(env.image()).unwrap()).unwrap(),
            "gen-0002"
        );
    }

    #[test]
    fn stale_bytes_in_rewritten_partition_are_zeroed() {
        let env = env("stale");
        env.build().unwrap();
        for (i, part) in env.parts[..3].iter().enumerate() {
            poke(env.image(), part.end() - 8192, &[0xee; 4096]);
            assert_eq!(
                peek(env.image(), part.end() - 8192, 1),
                [0xee],
                "partition {i}"
            );
        }
        assert_eq!(env.build().unwrap(), Outcome::Updated);
        for part in &env.parts[..3] {
            assert_eq!(peek(env.image(), part.end() - 8192, 4096), vec![0; 4096]);
        }
    }

    #[test]
    fn reset_rebuilds_data_and_update_keeps_it() {
        let mut env = env("reset");
        assert_eq!(env.build().unwrap(), Outcome::Created);
        let marker = env.parts[3].offset() + 12 * MIB;
        poke(env.image(), marker, &[0xcd; 4096]);
        assert_eq!(env.build().unwrap(), Outcome::Updated);
        assert_eq!(peek(env.image(), marker, 2), [0xcd; 2]);
        env.args.reset = true;
        assert_eq!(env.build().unwrap(), Outcome::Reset);
        assert_eq!(peek(env.image(), marker, 2), [0; 2]);
        assert_eq!(fs::metadata(env.image()).unwrap().len(), env.size);
    }

    #[test]
    fn generation_is_written_to_p1() {
        let env = env("generation");
        env.build().unwrap();
        let file = File::open(env.image()).unwrap();
        assert_eq!(read_generation(&file, &env.parts[0]).unwrap(), "gen-0001");
        assert_eq!(read_generation_of(&file).unwrap(), "gen-0001");
    }

    #[test]
    fn data_label_can_be_chosen() {
        let mut env = env("label");
        env.args.data_label = "other-data".into();
        env.build().unwrap();
        let file = File::open(env.image()).unwrap();
        assert_eq!(
            probe_data(&file, &env.parts[3]).unwrap().label,
            "other-data"
        );
        // An update must be told the label too; the default refuses it.
        env.args.data_label = "hatos-data".into();
        assert!(env.build().unwrap_err().to_string().contains("other-data"));
    }

    #[test]
    fn p4_needing_recovery_warns_and_updates() {
        let env = env("recover");
        env.build().unwrap();
        edit_superblock(&env, |sb| sb[0x60] |= 4); // `recover`
        let before = p4_range_hash(&env);
        let (outcome, warnings) = env.build_collecting().unwrap();
        assert_eq!(outcome, Outcome::Updated);
        assert_eq!(
            warnings,
            ["HATOS data partition has a pending journal; it is replayed at the next boot"]
        );
        assert_eq!(p4_range_hash(&env), before);
        // A volume that was never cleanly unmounted reads the same way.
        edit_superblock(&env, |sb| {
            sb[0x60] &= !4;
            sb[0x3a] &= !1;
        });
        let id = probe_data(&File::open(env.image()).unwrap(), &env.parts[3]).unwrap();
        assert_eq!(id.state, VolumeState::NeedsRecovery);
    }

    #[test]
    fn p4_with_errors_warns_names_sd_fsck_and_updates() {
        let env = env("errors");
        env.build().unwrap();
        corrupt_for_test(env.image(), &CorruptOp::ErrorState).unwrap();
        let before = p4_range_hash(&env);
        let (outcome, warnings) = env.build_collecting().unwrap();
        assert_eq!(outcome, Outcome::Updated);
        assert_eq!(warnings.len(), 1);
        assert!(warnings[0].contains("just sd-fsck"), "{warnings:?}");
        assert_eq!(p4_range_hash(&env), before, "p4 is never written");
    }

    #[test]
    fn p4_journal_masks_follow_the_replay_policy() {
        let env = env("jmasks");
        env.build().unwrap();
        let file = File::open(env.image()).unwrap();
        let p4 = env.parts[3];
        let jsb_at = journal_superblock_offset(&env);
        for (mask, accepted) in [
            (0x0_u32, true),
            (0x1, true),
            (0x10, true),
            (0x11, true),
            (0x2, false),
            (0x4, false),
            (0x8, false),
            (0x20, false),
            (0x13, false),
        ] {
            let mut jsb: [u8; 1024] = peek(env.image(), jsb_at, 1024).try_into().unwrap();
            jsb[0x28..0x2c].copy_from_slice(&mask.to_be_bytes());
            jsb[0x50] = if mask & 0x10 != 0 { 4 } else { 0 };
            seal_journal_superblock(&mut jsb);
            poke(env.image(), jsb_at, &jsb);
            let id = probe_data(&file, &p4).unwrap();
            assert_eq!(id.masks.journal_incompat, mask);
            let verdict = check_data_identity(&id, &p4);
            assert_eq!(verdict.is_ok(), accepted, "mask {mask:#x}: {verdict:?}");
            if let Err(refusal) = verdict {
                let name = match mask & !0x11 {
                    0x2 => "64bit",
                    0x4 => "async_commit",
                    0x8 => "csum_v2",
                    _ => "fast_commit",
                };
                assert!(refusal.to_string().contains(name), "{refusal}");
            }
        }
    }

    #[test]
    fn check_data_identity_covers_each_refusal() {
        let p4 = Partition {
            start_lba: 2048,
            sectors: 32768,
            kind: PartKind::Linux,
        };
        let good = DataIdentity {
            label: "hatos-data".into(),
            blocks: 4096,
            block_size: 4096,
            masks: Masks {
                compat: 0x0c,
                incompat: 0x242,
                ro_compat: 0x46b,
                journal_incompat: 0x10,
            },
            state: VolumeState::Clean,
        };
        assert_eq!(check_data_identity(&good, &p4), Ok(None));
        let refuse = |edit: &dyn Fn(&mut DataIdentity), needle: &str| {
            let mut id = good.clone();
            edit(&mut id);
            let err = check_data_identity(&id, &p4).unwrap_err().to_string();
            assert!(err.contains(needle), "{err}");
            assert!(err.contains("just sd-reset"), "{err}");
        };
        refuse(&|id| id.label = "other".into(), "other");
        refuse(&|id| id.block_size = 1024, "block size");
        refuse(&|id| id.blocks = 5000, "larger than partition 4");
        refuse(&|id| id.masks.compat |= 0x20, "dir_index");
        refuse(&|id| id.masks.incompat |= 0x80, "64bit");
        refuse(&|id| id.masks.incompat &= !0x40, "extents");
        refuse(&|id| id.masks.ro_compat |= 0x200, "bigalloc");
        refuse(&|id| id.masks.ro_compat |= 0x4_0000, "0x40000");
        let mut recover = good.clone();
        recover.masks.incompat |= 4;
        recover.state = VolumeState::NeedsRecovery;
        assert!(
            check_data_identity_for(&recover, &p4, "hatos-data")
                .unwrap()
                .is_some()
        );
        assert!(check_data_identity_for(&good, &p4, "x").is_err());
    }

    #[test]
    fn decide_cases() {
        let size = 32_u64 << 30;
        let parts = layout(size).unwrap();
        let table = encode_mbr(&parts, 7);
        assert_eq!(decide(None, size, false), Plan::Create);
        assert_eq!(decide(None, size, true), Plan::Create);
        assert_eq!(decide(Some((size, table)), size, false), Plan::Update);
        assert_eq!(decide(Some((size, table)), size, true), Plan::Reset);
        assert_eq!(decide(Some((size, [0; 512])), size, true), Plan::Reset);
        for (existing, why) in [
            (Some((size, [0; 512])), "partition table"),
            (Some((size - 4096, table)), "bytes"),
        ] {
            match decide(existing, size, false) {
                Plan::Refuse(m) => {
                    assert!(
                        m.contains("just sd-reset") && m.contains("/etc/local"),
                        "{m}"
                    );
                    assert!(m.contains(why), "{m}");
                }
                other => panic!("{other:?}"),
            }
        }
        assert!(matches!(decide(None, 3, false), Plan::Refuse(_)));
        let (small, small_size) = super::super::support::small_parts(16);
        assert_eq!(
            decide_with(
                &small,
                Some((small_size, encode_mbr(&small, 1))),
                small_size,
                false
            ),
            Plan::Update
        );
    }
}

fn journal_superblock_offset(env: &Env) -> u64 {
    let p4 = env.parts[3];
    let off = p4.offset();
    let gd: [u8; 32] = peek(env.image(), off + 4096, 32).try_into().unwrap();
    let table = u64::from(u32::from_le_bytes(gd[8..12].try_into().unwrap()));
    let inode = peek(env.image(), off + table * 4096 + 7 * 256, 128);
    let start = u64::from(u32::from_le_bytes(
        inode[0x28 + 20..0x28 + 24].try_into().unwrap(),
    ));
    off + start * 4096
}

mod negative {
    use super::*;

    #[test]
    fn mismatched_table_is_refused() {
        let env = env("mismatch");
        fs::write(env.image(), vec![0_u8; usize::try_from(env.size).unwrap()]).unwrap();
        let before = env.hash();
        let inputs = fake_inputs(&env);
        let mut called = false;
        let e = install_with(
            &env.parts,
            env.image(),
            env.size,
            false,
            &inputs,
            || {
                called = true;
                Ok(PathBuf::new())
            },
            &mut |_| {},
        )
        .unwrap_err();
        assert!(e.to_string().contains("just sd-reset"), "{e}");
        assert!(!called, "make_data must not run on a refusal");
        assert_eq!(env.hash(), before);
    }

    #[test]
    fn truncated_image_is_refused() {
        let env = env("truncated");
        env.build().unwrap();
        let file = fs::OpenOptions::new()
            .write(true)
            .open(env.image())
            .unwrap();
        file.set_len(env.size - 8192).unwrap();
        let before = env.hash();
        let e = env.build().unwrap_err();
        assert!(
            e.to_string().contains("just sd-reset")
                && e.to_string().contains(&(env.size - 8192).to_string()),
            "{e}"
        );
        assert_eq!(env.hash(), before);
    }

    #[test]
    fn oversized_input_is_rejected_before_writing() {
        let env = env("oversize");
        env.build().unwrap();
        let before = env.hash();
        let mut inputs = fake_inputs(&env);
        let swap = File::create(env.dir.path("big-swap.img")).unwrap();
        swap.set_len(env.parts[2].len() + 4096).unwrap();
        inputs.swap = env.dir.path("big-swap.img");
        let e = run_install(&env, false, &inputs).unwrap_err();
        assert!(
            e.to_string().contains("swap input") && e.to_string().contains("partition holds"),
            "{e}"
        );
        assert_eq!(env.hash(), before);
        // Each of the other slots is checked the same way.
        for slot in ["boot", "root"] {
            let mut inputs = fake_inputs(&env);
            let big = env.dir.path("big.img");
            File::create(&big)
                .unwrap()
                .set_len(env.parts[usize::from(slot == "root")].len() + 1)
                .unwrap();
            if slot == "boot" {
                inputs.boot = big;
            } else {
                inputs.root = big;
            }
            assert!(
                run_install(&env, false, &inputs)
                    .unwrap_err()
                    .to_string()
                    .contains(slot)
            );
        }
        let mut missing = fake_inputs(&env);
        missing.boot = env.dir.path("nope.img");
        assert!(
            run_install(&env, false, &missing)
                .unwrap_err()
                .to_string()
                .contains("boot input")
        );
        assert_eq!(env.hash(), before);
    }

    #[test]
    fn invalid_list_is_rejected_before_writing() {
        let env = env("badlist");
        env.build().unwrap();
        let before = env.hash();
        let mut inputs = fake_inputs(&env);
        for bad in ["dir /home/x 755 0 0\n", "garbage line\n"] {
            fs::write(env.dir.path("bad.list"), bad).unwrap();
            inputs.rootfs_list = env.dir.path("bad.list");
            assert!(run_install(&env, false, &inputs).is_err(), "{bad}");
            assert_eq!(env.hash(), before);
        }
        let mut inputs = fake_inputs(&env);
        fs::write(env.dir.path("bad.layout"), "dir /home 755\n").unwrap();
        inputs.data_layout = env.dir.path("bad.layout");
        assert!(run_install(&env, false, &inputs).is_err());
        assert_eq!(env.hash(), before);
        // A failed create leaves no image behind.
        let fresh = super::super::support::env("badlist-fresh");
        let mut inputs = fake_inputs(&fresh);
        inputs.rootfs_list = env.dir.path("bad.list");
        assert!(run_install(&fresh, false, &inputs).is_err());
        assert!(!fresh.image().exists());
    }

    #[test]
    fn foreign_p4_is_refused_before_writing() {
        // An ext4 volume labelled `other`.
        let mut env = env("foreign");
        env.args.data_label = "other".into();
        env.build().unwrap();
        env.args.data_label = "hatos-data".into();
        let before = env.hash();
        let e = env.build().unwrap_err();
        assert!(
            e.to_string().contains("other") && e.to_string().contains("just sd-reset"),
            "{e}"
        );
        assert_eq!(env.hash(), before);

        // FAT in p4.
        let env = super::super::support::env("foreign-fat");
        env.build().unwrap();
        let fat = env.dir.path("p4-fat.img");
        crate::fat::write_fat32(&fat, env.parts[3].len(), "FOREIGN", &[]).unwrap();
        let fat_bytes = fs::read(&fat).unwrap();
        poke(
            env.image(),
            env.parts[3].offset(),
            &fat_bytes[..usize::try_from(4 * MIB).unwrap()],
        );
        let before = env.hash();
        let e = env.build().unwrap_err();
        assert!(e.to_string().contains("just sd-reset"), "{e}");
        assert_eq!(env.hash(), before);

        // A volume larger than p4.
        let env = super::super::support::env("foreign-big");
        env.build().unwrap();
        corrupt_for_test(env.image(), &CorruptOp::GrowBlocks).unwrap();
        let before = env.hash();
        let e = env.build().unwrap_err();
        assert!(e.to_string().contains("larger than partition 4"), "{e}");
        assert_eq!(env.hash(), before);
    }

    #[test]
    fn p4_with_a_bad_checksum_is_refused_naming_sd_fsck() {
        let env = env("badsum");
        env.build().unwrap();
        poke(env.image(), env.parts[3].offset() + 1024 + 0x30, &[0x77]);
        let before = env.hash();
        let e = env.build().unwrap_err();
        assert!(
            e.to_string().contains("just sd-fsck") && e.to_string().contains("checksum"),
            "{e}"
        );
        assert_eq!(env.hash(), before);
    }

    #[test]
    fn generation_boot_input_is_required() {
        let mut env = env("nogen");
        env.build().unwrap();
        let before = env.hash();
        env.args.boot_files.retain(|(n, _)| n != "generation");
        let e = env.build().unwrap_err();
        assert!(e.to_string().contains("generation"), "{e}");
        assert_eq!(env.hash(), before);
        let mut inputs = fake_inputs(&env);
        inputs.boot_files = env.args.boot_files.clone();
        assert!(
            run_install(&env, false, &inputs)
                .unwrap_err()
                .to_string()
                .contains("generation")
        );
        assert_eq!(env.hash(), before);
        inputs.boot_files = vec![("generation".into(), env.dir.path("missing-file"))];
        assert!(
            run_install(&env, false, &inputs)
                .unwrap_err()
                .to_string()
                .contains("not a file")
        );
    }

    #[test]
    fn locked_image_is_refused_and_unchanged() {
        let env = env("locked");
        env.build().unwrap();
        let before = env.hash();
        let inputs = fake_inputs(&env);
        for (ltype, start, len) in [
            (libc::F_RDLCK, 0, 0),
            (libc::F_RDLCK, 200, 1),
            (libc::F_WRLCK, 0, 1),
        ] {
            let holder = fs::OpenOptions::new()
                .read(true)
                .write(true)
                .open(env.image())
                .unwrap();
            ofd_lock(&holder, ltype, start, len);
            let e = run_install(&env, false, &inputs).unwrap_err();
            assert_eq!(e.kind(), ErrorKind::WouldBlock);
            assert!(
                e.to_string()
                    .contains("in use by a running VM or another hatos-image; stop it first"),
                "{e}"
            );
            assert!(e.to_string().contains("hatos-sd.img"), "{e}");
            let again = run_install(&env, true, &inputs).unwrap_err();
            assert_eq!(again.kind(), ErrorKind::WouldBlock);
            assert_eq!(env.hash(), before);
        }
        // Once released, the same install goes through.
        assert_eq!(
            run_install(&env, false, &inputs).unwrap().0,
            Outcome::Updated
        );
    }

    #[test]
    fn locked_new_image_path_is_not_left_behind() {
        let env = env("lockedfresh");
        let holder = File::create(env.image()).unwrap();
        ofd_lock(&holder, libc::F_WRLCK, 0, 0);
        let inputs = fake_inputs(&env);
        assert!(run_install(&env, false, &inputs).is_err());
        assert!(
            env.image().exists(),
            "an image that existed before is not removed"
        );
    }
}

mod robustness {
    use super::*;

    #[test]
    fn lock_refuses_a_path_replaced_after_open() {
        let dir = TestDir::new("lockrace");
        let path = dir.path("image");
        fs::write(&path, "original").unwrap();
        let swap_in = |n: u32| {
            let other = dir.path(&format!("other{n}"));
            fs::write(&other, format!("replacement {n}")).unwrap();
            fs::rename(other, &path).unwrap();
        };
        // One replacement: the lock reopens once and follows the new inode.
        let lock = lock_image_with(&path, |attempt| {
            if attempt == 0 {
                swap_in(1);
            }
        })
        .unwrap();
        assert_eq!(fs::read_to_string(&path).unwrap(), "replacement 1");
        assert_eq!(
            std::io::read_to_string(lock.file()).unwrap(),
            "replacement 1"
        );
        assert_eq!(lock.path(), path);
        drop(lock);
        // A second replacement during the retry gives the "changed while locking" refusal.
        let e = lock_image_with(&path, |attempt| swap_in(10 + attempt)).unwrap_err();
        assert!(
            e.to_string().contains("changed while locking; retry"),
            "{e}"
        );
        // A missing path is an ordinary error.
        assert_eq!(
            lock_image(&dir.path("absent")).unwrap_err().kind(),
            ErrorKind::NotFound
        );
    }

    #[test]
    fn lock_conflicts_in_both_directions() {
        let dir = TestDir::new("lockdir");
        let path = dir.path("image");
        fs::write(&path, vec![0_u8; 4096]).unwrap();
        let held = lock_image(&path).unwrap();
        let reader = File::open(&path).unwrap();
        // A second writer is refused while the lock is held; a one-byte read lock conflicts too.
        assert_eq!(lock_image(&path).unwrap_err().kind(), ErrorKind::WouldBlock);
        let other = fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open(&path)
            .unwrap();
        let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            ofd_lock(&other, libc::F_RDLCK, 200, 1);
        }));
        assert!(
            r.is_err(),
            "the held lock conflicts with another description's byte lock"
        );
        drop((held, reader));
        lock_image(&path).unwrap();
    }

    #[test]
    fn dead_pid_helper_names_an_exited_process() {
        let pid = dead_pid();
        assert!(!Path::new(&format!("/proc/{pid}")).exists());
    }

    #[test]
    fn probe_errors_name_the_remedy() {
        let env = env("probeerr");
        fs::write(env.image(), vec![0_u8; usize::try_from(env.size).unwrap()]).unwrap();
        let file = File::open(env.image()).unwrap();
        let e = probe_data(&file, &env.parts[3]).unwrap_err();
        assert!(e.to_string().contains("just sd-reset"), "{e}");
        // A partition shorter than the file is an I/O error, not a panic.
        let short = Partition {
            start_lba: env.parts[3].start_lba,
            sectors: 1,
            kind: PartKind::Linux,
        };
        assert!(probe_data(&file, &short).is_err());
        // p1 generation needs a FAT volume.
        assert!(read_generation(&file, &env.parts[0]).is_err());
        assert!(
            read_generation_of(&file)
                .unwrap_err()
                .to_string()
                .contains("partition table")
        );
    }

    #[test]
    fn image_hash_helpers_agree() {
        let env = env_with("hash", 16);
        env.build().unwrap();
        let whole = sha256_file(&File::open(env.image()).unwrap()).unwrap();
        assert_eq!(whole, env.hash());
        assert_eq!(whole.len(), 64);
    }
}
