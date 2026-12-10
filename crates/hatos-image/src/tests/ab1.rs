//! The A/B `ab1` layout: partition table, slot images, key and boot environment.

use std::{fs, fs::File, os::unix::fs::FileExt};

use super::support::{Env, MIB, env_with};
use crate::{
    boot_env::{self, ENV_OFFSETS, ENV_SIZE},
    ext4,
    install::Outcome,
    mbr::{
        IMAGE_BYTES, LayoutKind, PartKind, Partition, SLOT_BYTES, ab1_layout, decode_mbr,
        detect_layout, encode_mbr, layout, layout_of,
    },
    probe::probe_data,
    repair::extract_partition,
};

/// A small `ab1` table: p1 64 MiB FAT32, p2 and p3 16 MiB slots, p4 `p4_mib`.
fn small_ab1(p4_mib: u64) -> ([Partition; 4], u64) {
    let sectors = |mib: u64| u32::try_from(mib * MIB / 512).unwrap();
    let p1 = Partition {
        start_lba: 2048,
        sectors: sectors(64),
        kind: PartKind::Fat32Lba,
    };
    let p2 = Partition {
        start_lba: p1.start_lba + p1.sectors,
        sectors: sectors(16),
        kind: PartKind::Linux,
    };
    let p3 = Partition {
        start_lba: p2.start_lba + p2.sectors,
        sectors: sectors(16),
        kind: PartKind::Linux,
    };
    let p4 = Partition {
        start_lba: p3.start_lba + p3.sectors,
        sectors: sectors(p4_mib),
        kind: PartKind::Linux,
    };
    let size = p4.end() + MIB;
    ([p1, p2, p3, p4], size)
}

const KERNEL: &[u8] = b"HATOS-AB1-SLOT-KERNEL-IMAGE";
const KEY: &[u8] = b"0123456789abcdef0123456789abcdef";

fn ab1_env(name: &str) -> Env {
    let mut env = env_with(name, 16);
    let (parts, size) = small_ab1(16);
    env.parts = parts;
    env.size = size;
    let kernel = env.dir.path("slot-Image");
    fs::write(&kernel, KERNEL).unwrap();
    let key = env.dir.path("trusted.pub");
    fs::write(&key, KEY).unwrap();
    env.args.layout = LayoutKind::Ab1;
    env.args.slot_kernel = Some(kernel);
    env.args.update_key = Some(key);
    env
}

fn extracted(env: &Env, part: usize) -> std::path::PathBuf {
    let out = env.dir.path(&format!("extract-p{part}.img"));
    let image = File::open(env.image()).unwrap();
    extract_partition(&image, part, &out).unwrap();
    out
}

fn cat(image: &std::path::Path, path: &str) -> Vec<u8> {
    let out = ext4::debugfs_request(&format!("cat {path}"), image).unwrap();
    out.into_bytes()
}

#[test]
fn the_ab1_table_has_two_equal_slots_and_the_single_layouts_data_end() {
    let size = IMAGE_BYTES;
    let ab = ab1_layout(size).unwrap();
    let single = layout(size).unwrap();
    assert_eq!(ab[0], single[0]);
    assert_eq!(ab[0].start_lba, 2048);
    assert_eq!(ab[1].len(), SLOT_BYTES);
    assert_eq!(ab[2].len(), SLOT_BYTES);
    assert_eq!(ab[1].end(), ab[2].offset());
    assert_eq!(ab[2].end(), ab[3].offset());
    assert_eq!(ab[3].end(), single[3].end());
    assert!(ab.iter().all(|p| p.kind != PartKind::LinuxSwap));
    assert_eq!(layout_of(LayoutKind::Ab1, size).unwrap(), ab);
    assert_eq!(layout_of(LayoutKind::Single, size).unwrap(), single);
    // The raw environment copies sit below p1.
    assert!(ENV_OFFSETS[1] + ENV_SIZE as u64 <= ab[0].offset());
}

#[test]
fn layout_detection_tells_the_two_tables_apart() {
    let size = IMAGE_BYTES;
    for kind in [LayoutKind::Single, LayoutKind::Ab1] {
        let parts = layout_of(kind, size).unwrap();
        let sector = encode_mbr(&parts, 7);
        assert_eq!(decode_mbr(&sector), Some(parts));
        assert_eq!(detect_layout(&sector, size), Some((kind, parts)));
    }
    let mut odd = ab1_layout(size).unwrap();
    odd[1].sectors -= 8;
    assert_eq!(detect_layout(&encode_mbr(&odd, 7), size), None);
    assert_eq!(LayoutKind::parse("ab1").unwrap(), LayoutKind::Ab1);
    assert_eq!(LayoutKind::parse("single").unwrap(), LayoutKind::Single);
    assert_eq!(LayoutKind::parse("ab2").unwrap(), LayoutKind::Ab2);
    assert!(LayoutKind::parse("ab3").is_err());
    assert_eq!(LayoutKind::Ab1.labels()[2], "hatos-root-b");
}

#[test]
fn builds_the_slots_the_key_and_the_boot_environment() {
    let env = ab1_env("ab1-build");
    assert_eq!(env.build().unwrap(), Outcome::Created);
    let image = File::open(env.image()).unwrap();

    let mut sector = [0_u8; 512];
    image.read_exact_at(&mut sector, 0).unwrap();
    assert_eq!(decode_mbr(&sector), Some(env.parts));

    // Both raw environment copies equal the kernel-compatible initial block.
    let expected =
        boot_env::encode(boot_env::INITIAL_GENERATION, &boot_env::initial_vars()).unwrap();
    for offset in ENV_OFFSETS {
        let mut block = vec![0_u8; ENV_SIZE];
        image.read_exact_at(&mut block, offset).unwrap();
        assert_eq!(block, expected);
    }
    let selected = boot_env::check_usable(&image).unwrap();
    assert_eq!(selected.get(boot_env::KEY_CONFIRMED), Some("a"));
    assert_eq!(selected.get(boot_env::KEY_TRIAL_SLOT), None);

    // Each slot is its own label and carries the same kernel.
    for (part, label) in [(1, "hatos-root-a"), (2, "hatos-root-b")] {
        assert_eq!(probe_data(&image, &env.parts[part]).unwrap().label, label);
        let slot = extracted(&env, part + 1);
        assert_eq!(cat(&slot, "/boot/Image"), KERNEL, "{label}");
        assert_eq!(cat(&slot, "/etc/hostname"), b"hatos\n", "{label}");
    }
    // The verification key is in the data partition, where /etc/local lives.
    let data = extracted(&env, 4);
    assert_eq!(
        cat(&data, "/var/lib/hatos/etc-local/update/trusted.pub"),
        KEY
    );
    assert_eq!(
        probe_data(&image, &env.parts[3]).unwrap().label,
        "hatos-data"
    );
}

#[test]
fn managed_card_provisions_the_root_without_a_legacy_fallback() {
    let mut env = ab1_env("ab1-managed-root");
    let root = env.dir.path("root.pub");
    let key = hatos_release::SigningKey::from_bytes(&[11; 32]).verifying_key();
    let encoded = hatos_release::hex::encode(&key.to_bytes());
    fs::write(&root, &encoded).unwrap();
    env.args.update_root_key = Some(root);
    let error = env.build().unwrap_err();
    assert!(error.to_string().contains("mutually exclusive"), "{error}");
    env.args.update_key = None;
    env.build().unwrap();
    let data = extracted(&env, 4);
    assert_eq!(
        cat(&data, "/var/lib/hatos/etc-local/update/root.pub"),
        encoded.as_bytes()
    );
    let listing = ext4::debugfs_request("ls -l /var/lib/hatos/etc-local/update", &data).unwrap();
    assert!(!listing.contains("trusted.pub"), "{listing}");
}

#[test]
fn without_a_key_the_data_partition_has_none() {
    let mut env = ab1_env("ab1-nokey");
    env.args.update_key = None;
    env.build().unwrap();
    let data = extracted(&env, 4);
    let listing = ext4::debugfs_request("ls -l /var/lib/hatos/etc-local", &data).unwrap();
    assert!(!listing.contains("update"), "{listing}");
}

#[test]
fn an_update_rewrites_both_slots_and_keeps_data_and_a_valid_environment() {
    let env = ab1_env("ab1-update");
    env.build().unwrap();
    let image = File::open(env.image()).unwrap();
    // Pretend the guest confirmed slot b: a newer copy in the redundant slot.
    let mut vars = boot_env::initial_vars();
    vars[1].1 = "b".into();
    let newer = boot_env::encode(2, &vars).unwrap();
    let writer = fs::OpenOptions::new()
        .write(true)
        .open(env.image())
        .unwrap();
    writer.write_all_at(&newer, ENV_OFFSETS[1]).unwrap();
    let mut data_before = vec![0_u8; 4096];
    image
        .read_exact_at(&mut data_before, env.parts[3].offset())
        .unwrap();

    let new_kernel = env.dir.path("slot-Image-2");
    fs::write(&new_kernel, b"SECOND-KERNEL").unwrap();
    let mut args = env.args.clone();
    args.slot_kernel = Some(new_kernel);
    let outcome = crate::install::run_build(&args, &env.parts, env.size, 4, &mut |_| {}).unwrap();
    assert_eq!(outcome, Outcome::Updated);

    let after = boot_env::check_usable(&image).unwrap();
    assert_eq!(
        after.get(boot_env::KEY_CONFIRMED),
        Some("b"),
        "env was kept"
    );
    assert_eq!(after.generation, 2);
    for part in [2, 3] {
        assert_eq!(cat(&extracted(&env, part), "/boot/Image"), b"SECOND-KERNEL");
    }
    let mut data_after = vec![0_u8; 4096];
    image
        .read_exact_at(&mut data_after, env.parts[3].offset())
        .unwrap();
    assert_eq!(data_before, data_after);
}

#[test]
fn an_update_restores_a_missing_environment() {
    let env = ab1_env("ab1-env-lost");
    env.build().unwrap();
    let writer = fs::OpenOptions::new()
        .write(true)
        .open(env.image())
        .unwrap();
    for offset in ENV_OFFSETS {
        writer.write_all_at(&vec![0_u8; ENV_SIZE], offset).unwrap();
    }
    assert_eq!(env.build().unwrap(), Outcome::Updated);
    let image = File::open(env.image()).unwrap();
    assert!(boot_env::check_usable(&image).is_ok());
}

#[test]
fn a_reset_restores_the_initial_environment() {
    let mut env = ab1_env("ab1-reset");
    env.build().unwrap();
    let writer = fs::OpenOptions::new()
        .write(true)
        .open(env.image())
        .unwrap();
    let mut vars = boot_env::initial_vars();
    vars[1].1 = "b".into();
    writer
        .write_all_at(&boot_env::encode(9, &vars).unwrap(), ENV_OFFSETS[0])
        .unwrap();
    env.args.reset = true;
    assert_eq!(env.build().unwrap(), Outcome::Reset);
    let image = File::open(env.image()).unwrap();
    let selected = boot_env::check_usable(&image).unwrap();
    assert_eq!(selected.get(boot_env::KEY_CONFIRMED), Some("a"));
    assert_eq!(selected.generation, boot_env::INITIAL_GENERATION);
}

#[test]
fn the_layouts_do_not_update_each_other() {
    let env = ab1_env("ab1-vs-single");
    env.build().unwrap();
    let mut single = env.args.clone();
    single.layout = LayoutKind::Single;
    single.slot_kernel = None;
    single.update_key = None;
    let (parts, size) = super::support::small_parts(16);
    let error = crate::install::run_build(&single, &parts, size, 4, &mut |_| {}).unwrap_err();
    assert!(error.to_string().contains("refused"), "{error}");
}

#[test]
fn ab1_inputs_are_checked_before_anything_is_built() {
    let mut env = ab1_env("ab1-inputs");
    env.args.slot_kernel = None;
    let error = env.build().unwrap_err();
    assert!(error.to_string().contains("--slot-kernel"), "{error}");
    assert!(!env.image().exists());

    let mut env = ab1_env("ab1-bad-key");
    let key = env.dir.path("empty.pub");
    fs::write(&key, b"").unwrap();
    env.args.update_key = Some(key);
    assert!(env.build().unwrap_err().to_string().contains("key"));
    assert!(!env.image().exists());

    let mut env = ab1_env("ab1-single-flags");
    env.args.layout = LayoutKind::Single;
    let (parts, size) = super::support::small_parts(16);
    env.parts = parts;
    env.size = size;
    let error = env.build().unwrap_err();
    assert!(error.to_string().contains("--layout ab1"), "{error}");
}

#[test]
fn a_slot_kernel_inside_the_root_list_is_refused() {
    let env = ab1_env("ab1-dup");
    let list = &env.args.rootfs_list;
    let mut text = fs::read_to_string(list).unwrap();
    let source = env.dir.path("slot-Image");
    text += "dir /boot 755 0 0\nfile /boot/Image ";
    text += source.to_str().unwrap();
    text += " 644 0 0\n";
    fs::write(list, text).unwrap();
    let error = env.build().unwrap_err();
    assert!(error.to_string().contains("boot/Image"), "{error}");
}
