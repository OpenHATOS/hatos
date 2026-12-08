use std::{
    ffi::OsStr,
    fs::{self, File},
    io::ErrorKind,
    os::unix::{
        ffi::OsStrExt,
        fs::{MetadataExt, PermissionsExt},
    },
    path::{Path, PathBuf},
};

use hatos_fsprobe::{Ext4Super, seal_journal_superblock, seal_superblock};

use super::support::{Env, MIB, TestDir, dead_pid, env, env_with, ofd_lock, peek, poke};
use crate::{
    ext4,
    install::{
        Inputs, Outcome, Plan, Slot, current_euid, decide, decide_with, install_with,
        open_locked_with, parse_private_new_name, publish_new, refuse_pending_repair,
        remove_stale_private_builds_with, run_build, write_slots,
    },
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
        write_boot_env: false,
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
                journal_compat: 0,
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
                journal_compat: 0,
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
        refuse(
            &|id| id.masks.journal_compat |= 1,
            "journal compat feature checksum",
        );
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

pub(super) fn journal_superblock_offset(env: &Env) -> u64 {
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
    fn inputs_are_validated_before_p4_is_probed() {
        // A p4 that would warn (needs recovery) must stay silent when an input is bad.
        let env = env("order-warn");
        env.build().unwrap();
        edit_superblock(&env, |sb| sb[0x3a] |= 2);
        let before = env.hash();
        let mut inputs = fake_inputs(&env);
        fs::write(env.dir.path("bad.list"), "garbage line\n").unwrap();
        inputs.rootfs_list = env.dir.path("bad.list");
        let mut warnings = Vec::new();
        let e = install_with(
            &env.parts,
            env.image(),
            env.size,
            false,
            &inputs,
            fake_data(&env),
            &mut |w| warnings.push(w.to_owned()),
        )
        .unwrap_err();
        assert!(!e.to_string().contains("refused"), "{e}");
        assert!(
            warnings.is_empty(),
            "no p4 warning before input errors: {warnings:?}"
        );
        assert_eq!(env.hash(), before);
        // A p4 that would be refused: the input error comes first, in both install paths.
        let foreign = super::super::support::env("order-foreign");
        foreign.build().unwrap();
        corrupt_for_test(foreign.image(), &CorruptOp::GrowBlocks).unwrap();
        let mut inputs = fake_inputs(&foreign);
        inputs.rootfs_list = env.dir.path("bad.list");
        let e = run_install(&foreign, false, &inputs).unwrap_err();
        assert!(!e.to_string().contains("larger than partition 4"), "{e}");
        let mut bad = foreign.args.clone();
        bad.rootfs_list = env.dir.path("bad.list");
        let e = run_build(&bad, &foreign.parts, foreign.size, 4, &mut |_| {}).unwrap_err();
        assert!(!e.to_string().contains("larger than partition 4"), "{e}");
        assert!(!e.to_string().contains("refused"), "{e}");
    }

    #[test]
    fn p4_with_a_bad_checksum_is_refused_naming_sd_fsck() {
        let env = env("badsum");
        env.build().unwrap();
        let offset = env.parts[3].offset() + 1024 + 0x30;
        let original = peek(env.image(), offset, 1)[0];
        poke(env.image(), offset, &[original ^ 0x01]);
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
    fn disposable_qemu_flags_are_refused_in_fat_cmdline() {
        let mut env = env("qemu-cmdline");
        env.build().unwrap();
        let before = env.hash();
        let path = env.dir.path("cmdline.txt");
        env.args
            .boot_files
            .push(("CMDLINE.TXT".into(), path.clone()));
        for flag in ["hatos.disposable_vm", "hatos.ext4.defer_checkpoint"] {
            fs::write(&path, format!("console=serial0 {flag}=1\n")).unwrap();
            let error = env.build().unwrap_err();
            assert!(
                error.to_string().contains("disposable QEMU flag"),
                "{error}"
            );
            assert_eq!(env.hash(), before);
        }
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
    fn a_new_image_is_built_privately_and_never_strands_an_empty_file() {
        let dir = TestDir::new("create-private");
        let path = dir.path("hatos-sd.img");
        let mut seen = None;
        let (lock, publish_to) = open_locked_with(&path, || {
            // Another builder looking now finds no image at all, so it cannot
            // lock an empty file and refuse it.
            seen = Some(path.exists());
        })
        .unwrap();
        assert_eq!(seen, Some(false));
        let canonical = fs::canonicalize(&dir.0).unwrap().join("hatos-sd.img");
        assert_eq!(publish_to.as_deref(), Some(canonical.as_path()));
        assert_ne!(lock.path(), canonical, "the lock holds a private name");
        assert!(lock.path().exists());
        drop(lock);
    }

    #[test]
    fn a_creator_never_replaces_an_image_published_meanwhile() {
        let env = env("create-race");
        let inputs = fake_inputs(&env);
        let image = env.image().to_path_buf();
        let mut warnings = Vec::new();
        let e = crate::install::install_with_hook(
            &env.parts,
            &image,
            env.size,
            false,
            &inputs,
            fake_data(&env),
            &mut |w| warnings.push(w.to_owned()),
            || fs::write(&image, b"winner").unwrap(),
        )
        .unwrap_err();
        assert!(e.to_string().contains("created meanwhile"), "{e}");
        assert_eq!(fs::read(&image).unwrap(), b"winner", "theirs is untouched");
        assert!(
            !names_in(&env.dir).iter().any(|n| n.contains(".new-")),
            "the private image is removed: {:?}",
            names_in(&env.dir)
        );
    }

    /// Fails one publication step after the public link exists.
    struct FailAfterLink(&'static str);

    impl crate::repair::PublishFs for FailAfterLink {
        fn fsync_file(&mut self, file: &File) -> std::io::Result<()> {
            file.sync_all()
        }
        fn link(&mut self, from: &Path, to: &Path) -> std::io::Result<()> {
            fs::hard_link(from, to)
        }
        fn rename(&mut self, from: &Path, to: &Path) -> std::io::Result<()> {
            fs::rename(from, to)
        }
        fn unlink(&mut self, path: &Path) -> std::io::Result<()> {
            if self.0 == "unlink" {
                return Err(std::io::Error::other("injected unlink failure"));
            }
            fs::remove_file(path)
        }
        fn fsync_dir(&mut self, dir: &Path) -> std::io::Result<()> {
            if self.0 == "fsync_dir" {
                return Err(std::io::Error::other("injected sync failure"));
            }
            File::open(dir)?.sync_all()
        }
    }

    #[test]
    fn a_failure_after_the_public_link_says_the_image_is_published() {
        for (op, says) in [
            ("unlink", "could not be removed"),
            ("fsync_dir", "durability is uncertain"),
        ] {
            let dir = TestDir::new(&format!("create-after-link-{op}"));
            let path = dir.path("hatos-sd.img");
            let (lock, publish_to) = open_locked_with(&path, || {}).unwrap();
            fs::write(lock.path(), b"complete").unwrap();
            let published_path = publish_to.as_deref().unwrap();
            let e = publish_new(&lock, published_path, &mut FailAfterLink(op)).unwrap_err();
            let text = e.to_string();
            assert!(text.contains("is published at"), "{op}: {text}");
            assert!(
                text.contains(&published_path.display().to_string()),
                "{op}: {text}"
            );
            assert!(text.contains(says), "{op}: {text}");
            assert_eq!(
                fs::read(&path).unwrap(),
                b"complete",
                "{op}: the image is in place"
            );
        }
    }

    #[test]
    fn a_failed_first_create_removes_only_its_own_image() {
        let env = env("create-fail");
        let mut inputs = fake_inputs(&env);
        inputs.root = env.dir.path("no-such-root.img");
        assert!(run_install(&env, false, &inputs).is_err());
        assert!(!env.image().exists(), "nothing was published");
        assert!(
            !names_in(&env.dir).iter().any(|n| n.contains(".new-")),
            "the private image is removed"
        );
        // An image that already existed (empty) is refused and kept.
        fs::write(env.image(), b"").unwrap();
        let inputs = fake_inputs(&env);
        let e = run_install(&env, false, &inputs).unwrap_err();
        assert!(e.to_string().contains("partition table"), "{e}");
        assert!(env.image().exists());
    }

    #[test]
    fn an_existing_empty_image_needs_reset() {
        let env = env("empty-existing");
        fs::write(env.image(), b"").unwrap();
        let inputs = fake_inputs(&env);
        let e = run_install(&env, false, &inputs).unwrap_err();
        assert!(e.to_string().contains("sd-reset"), "{e}");
        assert_eq!(fs::metadata(env.image()).unwrap().len(), 0);
        assert_eq!(run_install(&env, true, &inputs).unwrap().0, Outcome::Reset);
    }

    #[test]
    fn lock_refusal_comes_before_input_errors_and_costs_no_build() {
        let env = env("lock-first");
        env.build().unwrap();
        let before = env.hash();
        let holder = fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open(env.image())
            .unwrap();
        ofd_lock(&holder, libc::F_WRLCK, 0, 0);
        let mut args = env.args.clone();
        fs::write(&args.rootfs_list, "dir /home/x 755 0 0\n").unwrap(); // would be an input error
        let e = run_build(&args, &env.parts, env.size, 4, &mut |_| {}).unwrap_err();
        assert_eq!(e.kind(), ErrorKind::WouldBlock, "{e}");
        assert_eq!(env.hash(), before);
        // A foreign p4 refuses before any slot image is built.
        drop(holder);
        args.rootfs_list = env.dir.path("rootfs-good.list");
        fs::write(&args.rootfs_list, "dir /etc 755 0 0\n").unwrap();
        edit_superblock(&env, |sb| sb[0x78..0x7e].copy_from_slice(b"other\0"));
        let builds = crate::install::slot_builds();
        let e = run_build(&args, &env.parts, env.size, 4, &mut |_| {}).unwrap_err();
        assert!(e.to_string().contains("refused"), "{e}");
        assert_eq!(
            crate::install::slot_builds(),
            builds,
            "a p4 refusal comes before any slot image is prepared"
        );
    }

    #[test]
    fn boot_input_errors_come_before_the_p4_probe() {
        let env = env("boot-first");
        env.build().unwrap();
        // A foreign p4 would be refused if it were probed.
        edit_superblock(&env, |sb| sb[0x78..0x7e].copy_from_slice(b"other\0"));
        let before = env.hash();
        let source = env.args.boot_files[0].1.clone();
        let unreadable = env.dir.path("unreadable-boot-file");
        fs::write(&unreadable, "x").unwrap();
        fs::set_permissions(&unreadable, fs::Permissions::from_mode(0o000)).unwrap();
        let root = fs::File::open(&unreadable).is_ok(); // root reads any file
        let long = "a".repeat(256);
        let mut cases = vec![
            ("../escape".to_owned(), source.clone(), "bad boot file name"),
            (
                "extra.txt".to_owned(),
                env.dir.path("no-such-boot-file"),
                "extra.txt",
            ),
            // fatfs 0.3.6 rejects these characters and lengths in a long name.
            ("bad:name".to_owned(), source.clone(), "bad boot file name"),
            ("dir/a*b".to_owned(), source.clone(), "bad boot file name"),
            (long, source.clone(), "bad boot file name"),
            (
                "emoji-\u{1F600}".to_owned(),
                source.clone(),
                "bad boot file name",
            ),
            // A name used both as a file and (case-insensitively) as a directory.
            (
                "GENERATION/x".to_owned(),
                source.clone(),
                "both a file and a directory",
            ),
        ];
        if !root {
            cases.push(("locked.txt".to_owned(), unreadable, "locked.txt"));
        }
        for (name, path, says) in cases {
            let name = name.as_str();
            let mut args = env.args.clone();
            args.boot_files.push((name.to_owned(), path));
            let mut warnings = Vec::new();
            let builds = crate::install::slot_builds();
            let e = run_build(&args, &env.parts, env.size, 4, &mut |w| {
                warnings.push(w.to_owned());
            })
            .unwrap_err();
            assert!(e.to_string().contains(says), "{name}: {e}");
            assert!(!e.to_string().contains("refused"), "{name}: {e}");
            assert!(warnings.is_empty(), "{name}: {warnings:?}");
            assert_eq!(crate::install::slot_builds(), builds, "{name}");
            assert_eq!(env.hash(), before, "{name}");
        }
    }

    #[test]
    fn an_update_in_a_directory_that_cannot_be_listed_names_the_directory() {
        let env = env("unlistable");
        env.build().unwrap();
        let dir = env.args.image.parent().unwrap().to_path_buf();
        fs::set_permissions(&dir, fs::Permissions::from_mode(0o300)).unwrap();
        let listable = fs::read_dir(&dir).is_ok(); // root lists any directory
        let result = env.build();
        fs::set_permissions(&dir, fs::Permissions::from_mode(0o700)).unwrap();
        if listable {
            return;
        }
        let e = result.unwrap_err();
        let text = e.to_string();
        assert!(text.contains("could not be listed"), "{text}");
        assert!(text.contains(&dir.display().to_string()), "{text}");
        assert!(text.contains("interrupted sd-fsck"), "{text}");
    }

    #[test]
    fn a_boot_source_that_is_not_a_regular_file_is_refused() {
        let env = env("boot-dir-source");
        let mut args = env.args.clone();
        args.boot_files
            .push(("extra.txt".to_owned(), env.dir.path("")));
        let e = run_build(&args, &env.parts, env.size, 4, &mut |_| {}).unwrap_err();
        assert!(e.to_string().contains("not a regular file"), "{e}");
    }

    #[test]
    fn slot_writes_are_bounded_by_the_validated_length() {
        let dir = TestDir::new("slot-bound");
        let image = dir.path("image");
        let file = fs::OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(true)
            .open(&image)
            .unwrap();
        file.set_len(8 * MIB).unwrap();
        // The input grew after validation: only the validated 4096 bytes are copied.
        let grown = dir.path("grown");
        fs::write(&grown, vec![0x77_u8; 1 << 20]).unwrap();
        let slot = Slot {
            file: File::open(&grown).unwrap(),
            len: 4096,
        };
        let part = Partition {
            start_lba: 8,
            sectors: 8192,
            kind: PartKind::Linux,
        };
        write_slots(&file, &[(part, &slot)], false).unwrap();
        assert_eq!(peek(&image, part.offset(), 4096), vec![0x77; 4096]);
        assert_eq!(peek(&image, part.offset() + 4096, 4096), vec![0; 4096]);
        assert_eq!(
            peek(&image, part.end(), 4096),
            vec![0; 4096],
            "nothing past the slot"
        );
    }

    #[test]
    fn inputs_must_be_regular_files() {
        let env = env("not-regular");
        env.build().unwrap();
        let before = env.hash();
        let mut inputs = fake_inputs(&env);
        inputs.root = env.dir.0.clone(); // a directory
        let e = run_install(&env, false, &inputs).unwrap_err();
        assert!(e.to_string().contains("not a regular file"), "{e}");
        assert_eq!(env.hash(), before, "no slot was punched");
    }

    #[test]
    fn p4_without_metadata_csum_is_refused_and_the_image_unchanged() {
        let env = env("no-csum");
        env.build().unwrap();
        edit_superblock(&env, |sb| {
            let ro = u32::from_le_bytes(sb[0x64..0x68].try_into().unwrap()) & !0x400;
            sb[0x64..0x68].copy_from_slice(&ro.to_le_bytes());
        });
        // Without metadata_csum the superblock checksum is vacuously "ok" ...
        let id = probe_data(&File::open(env.image()).unwrap(), &env.parts[3]).unwrap();
        assert_eq!(id.masks.ro_compat & 0x400, 0);
        // ... so identity must refuse it.
        let before = env.hash();
        let inputs = fake_inputs(&env);
        let e = run_install(&env, false, &inputs).unwrap_err();
        assert!(e.to_string().contains("metadata_csum"), "{e}");
        assert!(e.to_string().contains("sd-reset"), "{e}");
        assert_eq!(env.hash(), before);
        let e = run_build(&env.args, &env.parts, env.size, 4, &mut |_| {}).unwrap_err();
        assert!(e.to_string().contains("metadata_csum"), "{e}");
        assert_eq!(env.hash(), before);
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

fn names_in(dir: &TestDir) -> Vec<String> {
    fs::read_dir(&dir.0)
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect()
}

#[test]
fn a_prepared_input_that_shrinks_is_an_error_not_success() {
    let dir = TestDir::new("slot-shrink");
    let image = dir.path("image");
    let file = fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create_new(true)
        .open(&image)
        .unwrap();
    file.set_len(8 * MIB).unwrap();
    let part = Partition {
        start_lba: 2048,
        sectors: 4096,
        kind: PartKind::Linux,
    };
    let input = dir.path("input");
    fs::write(&input, vec![0x55_u8; 1 << 20]).unwrap();
    let slot = Slot {
        file: File::open(&input).unwrap(),
        len: 1 << 20,
    };
    // The producer truncates the file after it was validated.
    fs::OpenOptions::new()
        .write(true)
        .open(&input)
        .unwrap()
        .set_len(0)
        .unwrap();
    std::os::unix::fs::FileExt::write_all_at(&file, &[0x77; 4096], part.offset()).unwrap();
    let e = write_slots(&file, &[(part, &slot)], true).unwrap_err();
    assert!(e.to_string().contains("shrank"), "{e}");
    assert_eq!(
        peek(&image, part.offset(), 4),
        [0x77; 4],
        "the slot is not punched for an input that cannot fill it"
    );
}

#[test]
fn a_data_label_that_ext4_would_truncate_is_refused_before_writing() {
    let env = env("long-label");
    let mut args = env.args.clone();
    args.data_label = "a-label-of-17-chr".to_owned();
    assert_eq!(args.data_label.len(), 17);
    let e = run_build(&args, &env.parts, env.size, 4, &mut |_| {}).unwrap_err();
    assert!(e.to_string().contains("16 bytes"), "{e}");
    assert!(!env.image().exists());
    args.data_label = "a-label-of-16-ch".to_owned();
    assert_eq!(
        run_build(&args, &env.parts, env.size, 4, &mut |_| {}).unwrap(),
        Outcome::Created
    );
    let p4 = env.parts[3];
    let id = probe_data(&File::open(env.image()).unwrap(), &p4).unwrap();
    assert_eq!(id.label, "a-label-of-16-ch");
}

#[test]
fn an_unreadable_primary_superblock_points_to_sd_fsck_before_sd_reset() {
    let env = env("bad-magic");
    env.build().unwrap();
    let p4 = env.parts[3];
    poke(env.image(), p4.offset() + 1024 + 0x38, &[0, 0]);
    let e = probe_data(&File::open(env.image()).unwrap(), &p4)
        .unwrap_err()
        .to_string();
    assert!(e.contains("primary superblock"), "{e}");
    let fsck = e.find("just sd-fsck").expect("names sd-fsck");
    let reset = e.find("just sd-reset").expect("names sd-reset");
    assert!(
        fsck < reset,
        "repair is offered before the erasing reset: {e}"
    );
}

#[test]
fn test_dirs_are_always_fresh() {
    let a = TestDir::new("fresh");
    let b = TestDir::new("fresh");
    assert_ne!(a.0, b.0);
    assert_eq!(fs::read_dir(&a.0).unwrap().count(), 0);
}

#[test]
fn private_new_image_name_uses_canonical_pid_and_random_suffix() {
    let dir = TestDir::new("private-name-format");
    let image = dir.path("hatos-sd.img");
    let (lock, publish_to) = open_locked_with(&image, || {}).unwrap();
    let canonical = fs::canonicalize(&dir.0).unwrap().join("hatos-sd.img");
    assert_eq!(publish_to.as_deref(), Some(canonical.as_path()));
    assert_eq!(
        parse_private_new_name(OsStr::new("hatos-sd.img"), lock.path().file_name().unwrap()),
        Some(std::process::id())
    );
    drop(lock);

    let img = OsStr::new("hatos-sd.img");
    for (name, expected) in [
        (".hatos-sd.img.new-1-aB3dE9", Some(1)),
        (".hatos-sd.img.new-2147483647-012345", Some(2_147_483_647)),
        (".hatos-sd.img.new-aB12cD", None),
        (".hatos-sd.img.new-0123-AbCdEf", None),
        (".hatos-sd.img.new-0-AbCdEf", None),
        (".hatos-sd.img.new-2147483648-AbCdEf", None),
        (".hatos-sd.img.new-123-AbCdE", None),
        (".hatos-sd.img.new-123-AbCdEfG", None),
        (".hatos-sd.img.new-123-AbCd_f", None),
        (".hatos-sd.img.new-123-AbCdEf.p4", None),
        ("hatos-sd.img.new-123-AbCdEf", None),
        (".other.img.new-123-AbCdEf", None),
        (".hatos-extract-123456", None),
    ] {
        assert_eq!(
            parse_private_new_name(img, OsStr::new(name)),
            expected,
            "{name}"
        );
    }
    assert_eq!(
        parse_private_new_name(img, OsStr::from_bytes(b".hatos-sd.img.new-123-AbCd\xff")),
        None
    );
    assert_eq!(
        parse_private_new_name(OsStr::new(""), OsStr::new("..new-123-AbCdEf")),
        None
    );
}

fn lock_write(path: &Path) -> File {
    let file = fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(path)
        .unwrap();
    ofd_lock(&file, libc::F_WRLCK, 0, 0);
    file
}

fn assert_kept(paths: &[PathBuf]) {
    for p in paths {
        assert!(
            fs::symlink_metadata(p).is_ok(),
            "protected entry must remain: {}",
            p.display()
        );
    }
}

#[test]
fn update_cleans_abandoned_private_builds_and_preserves_protected_files() {
    let env = env("update-stale-private");
    assert_eq!(env.build().unwrap(), Outcome::Created);
    let dead = dead_pid();
    let stale = env.dir.path(&format!(".hatos-sd.img.new-{dead}-AbCd12"));
    fs::write(&stale, b"stale").unwrap();

    let mut kept = Vec::new();
    for (name, data) in [
        (
            format!(
                ".hatos-sd.img.new-{}-Live01",
                std::os::unix::process::parent_id()
            ),
            b"live".as_slice(),
        ),
        (
            format!(".hatos-sd.img.new-{}-Self01", std::process::id()),
            b"self",
        ),
        (".hatos-sd.img.new-aB12cD".to_owned(), b"legacy"),
        (format!(".hatos-sd.img.new-0{dead}-AbCd12"), b"zero"),
        (format!(".hatos-sd.img.new-{dead}-AbCd1"), b"short"),
    ] {
        let p = env.dir.path(&name);
        fs::write(&p, data).unwrap();
        kept.push(p);
    }

    let locked = env.dir.path(&format!(".hatos-sd.img.new-{dead}-Lock01"));
    fs::write(&locked, b"locked").unwrap();
    let _guard = lock_write(&locked);
    kept.push(locked);

    for d in [
        ".hatos-extract-abc123".to_owned(),
        format!(".hatos-sd.img.new-{dead}-Dir001"),
    ] {
        let p = env.dir.path(&d);
        fs::create_dir(&p).unwrap();
        kept.push(p);
    }

    let sym_target = env.dir.path("real-target.bin");
    fs::write(&sym_target, b"keep-target").unwrap();
    kept.push(sym_target.clone());
    for (name, target) in [
        (format!(".hatos-sd.img.new-{dead}-Sym001"), &sym_target),
        (
            format!(".hatos-sd.img.new-{dead}-Sym002"),
            &env.dir.path("missing-target"),
        ),
    ] {
        let p = env.dir.path(&name);
        std::os::unix::fs::symlink(target, &p).unwrap();
        kept.push(p);
    }

    let hlk_other = env.dir.path("hardlink-other");
    fs::write(&hlk_other, b"hardlink").unwrap();
    let hlk_private = env.dir.path(&format!(".hatos-sd.img.new-{dead}-Hlk001"));
    fs::hard_link(&hlk_other, &hlk_private).unwrap();
    kept.extend([hlk_other.clone(), hlk_private]);

    assert_eq!(env.build().unwrap(), Outcome::Updated);
    assert!(!stale.exists(), "stale canonical file must be removed");
    assert_kept(&kept);
    assert_eq!(fs::read(&sym_target).unwrap(), b"keep-target");
    assert_eq!(fs::metadata(&hlk_other).unwrap().nlink(), 2);
}

#[test]
fn create_flow_cleans_abandoned_private_builds_without_public_lock() {
    let env = env("create-stale-private");
    assert!(!env.image().exists());
    let dead = dead_pid();
    let stale = env.dir.path(&format!(".hatos-sd.img.new-{dead}-AbCd12"));
    fs::write(&stale, b"stale").unwrap();

    let live = env.dir.path(&format!(
        ".hatos-sd.img.new-{}-Live01",
        std::os::unix::process::parent_id()
    ));
    let locked = env.dir.path(&format!(".hatos-sd.img.new-{dead}-Lock01"));
    let legacy = env.dir.path(".hatos-sd.img.new-aB12cD");
    for (p, data) in [
        (&live, b"live".as_slice()),
        (&locked, b"locked"),
        (&legacy, b"legacy"),
    ] {
        fs::write(p, data).unwrap();
    }
    let _guard = lock_write(&locked);

    let sym = env.dir.path(&format!(".hatos-sd.img.new-{dead}-Sym001"));
    std::os::unix::fs::symlink(&legacy, &sym).unwrap();
    let hlk_other = env.dir.path("hardlink-other");
    fs::write(&hlk_other, b"hardlink").unwrap();
    let hlk_private = env.dir.path(&format!(".hatos-sd.img.new-{dead}-Hlk001"));
    fs::hard_link(&hlk_other, &hlk_private).unwrap();

    assert_eq!(env.build().unwrap(), Outcome::Created);
    assert!(env.image().exists());
    assert!(!stale.exists(), "stale canonical file must be removed");
    assert_kept(&[live, locked, legacy, sym, hlk_other, hlk_private]);
    let my_prefix = format!(".hatos-sd.img.new-{}-", std::process::id());
    assert!(
        !names_in(&env.dir).iter().any(|n| n.starts_with(&my_prefix)),
        "creator's own private file must be removed on publish"
    );
}

#[test]
fn update_reclaims_abandoned_private_link_after_crash_before_unlink() {
    let env = env("crash-after-link");
    assert_eq!(env.build().unwrap(), Outcome::Created);
    let dead = dead_pid();

    let crash_link = env.dir.path(&format!(".hatos-sd.img.new-{dead}-AbCd12"));
    fs::hard_link(env.image(), &crash_link).unwrap();
    assert_eq!(fs::metadata(env.image()).unwrap().nlink(), 2);

    assert_eq!(env.build().unwrap(), Outcome::Updated);
    assert!(!crash_link.exists(), "crash-after-link alias reclaimed");
    assert_eq!(fs::metadata(env.image()).unwrap().nlink(), 1);

    // An unrelated extra hard link still causes refusal while the dead-PID private link is reclaimed.
    let extra_alias = env.dir.path("extra-alias.img");
    fs::hard_link(env.image(), &extra_alias).unwrap();
    let crash_link2 = env.dir.path(&format!(".hatos-sd.img.new-{dead}-XyZ987"));
    fs::hard_link(env.image(), &crash_link2).unwrap();
    assert_eq!(fs::metadata(env.image()).unwrap().nlink(), 3);

    let e = env.build().unwrap_err();
    assert!(e.to_string().contains("2 names"), "{e}");
    assert!(!crash_link2.exists(), "dead-PID private link reclaimed");
    assert!(extra_alias.exists(), "unrelated hard link preserved");
    assert_eq!(fs::metadata(env.image()).unwrap().nlink(), 2);
}

#[test]
fn crash_link_reclaim_preserves_last_link_when_public_name_vanishes() {
    let dir = TestDir::new("crash-link-last-link");
    let image = dir.path("hatos-sd.img");
    fs::write(&image, b"img").unwrap();
    let lock = lock_image(&image).unwrap();
    let last_link = dir.path(&format!(".hatos-sd.img.new-{}-Last01", dead_pid()));
    fs::hard_link(&image, &last_link).unwrap();
    fs::remove_file(&image).unwrap();
    assert_eq!(fs::metadata(&last_link).unwrap().nlink(), 1);

    remove_stale_private_builds_with(&image, &lock, false, current_euid(), |_| false).unwrap();
    assert!(last_link.exists(), "last remaining link must be preserved");
    assert_eq!(fs::metadata(&last_link).unwrap().nlink(), 1);
    assert_eq!(
        refuse_pending_repair(&image, &lock, false)
            .unwrap_err()
            .kind(),
        ErrorKind::NotFound
    );
}

#[test]
fn stale_private_build_cleanup_refuses_foreign_owner_uid() {
    let dir = TestDir::new("foreign-owner-uid");
    let image = dir.path("hatos-sd.img");
    fs::write(&image, b"img").unwrap();
    let lock = lock_image(&image).unwrap();
    let dead = dead_pid();
    let stale = dir.path(&format!(".hatos-sd.img.new-{dead}-AbCd12"));
    fs::write(&stale, b"stale").unwrap();
    let crash_link = dir.path(&format!(".hatos-sd.img.new-{dead}-CrsH01"));
    fs::hard_link(&image, &crash_link).unwrap();

    let foreign = current_euid().wrapping_add(1);
    remove_stale_private_builds_with(&image, &lock, false, foreign, |_| false).unwrap();
    assert!(stale.exists(), "foreign owner standalone file preserved");
    assert!(crash_link.exists(), "foreign owner crash link preserved");

    remove_stale_private_builds_with(&image, &lock, false, current_euid(), |_| false).unwrap();
    assert!(!stale.exists(), "same owner standalone file removed");
    assert!(!crash_link.exists(), "same owner crash link reclaimed");
}

#[test]
fn stale_private_build_cleanup_respects_symlink_aliases_and_locked_public_image() {
    let env = env("alias-and-lock");
    env.build().unwrap();
    let dead = dead_pid();

    // Locked existing image refuses before cleaning stale files.
    let target_stale = env.dir.path(&format!(".hatos-sd.img.new-{dead}-AbCd12"));
    fs::write(&target_stale, b"stale").unwrap();
    let holder = lock_write(env.image());
    let e = env.build().unwrap_err();
    assert_eq!(e.kind(), ErrorKind::WouldBlock);
    assert!(target_stale.exists());
    drop(holder);

    // Updating through a symlink cleans stale files named after the resolved target,
    // leaving files beside the symlink untouched.
    let other_dir = TestDir::new("symlink-alias-dir");
    let alias = other_dir.path("alias.img");
    std::os::unix::fs::symlink(env.image(), &alias).unwrap();
    let alias_stale = other_dir.path(&format!(".alias.img.new-{dead}-AbCd12"));
    fs::write(&alias_stale, b"keep-alias-side").unwrap();

    let mut alias_args = env.args.clone();
    alias_args.image = alias;
    assert_eq!(
        run_build(&alias_args, &env.parts, env.size, 4, &mut |_| {}).unwrap(),
        Outcome::Updated
    );
    assert!(!target_stale.exists());
    assert!(alias_stale.exists());

    // Attempted create through a dangling alias cleans standalone names beside it
    // while preserving the dangling symlink itself.
    let dangling_dir = TestDir::new("dangling-symlink-create");
    let dangling = dangling_dir.path("alias.img");
    std::os::unix::fs::symlink(dangling_dir.path("missing-target.img"), &dangling).unwrap();
    let dangling_stale = dangling_dir.path(&format!(".alias.img.new-{dead}-AbCd12"));
    fs::write(&dangling_stale, b"stale").unwrap();

    let mut dangling_args = env.args.clone();
    dangling_args.image = dangling.clone();
    let e = run_build(&dangling_args, &env.parts, env.size, 4, &mut |_| {}).unwrap_err();
    assert_eq!(e.kind(), ErrorKind::AlreadyExists);
    assert!(!dangling_stale.exists());
    assert!(fs::symlink_metadata(&dangling).is_ok());
}
