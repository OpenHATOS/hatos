use std::fs;

use crate::{read_label, resolve_spec, resolve_spec_with};

use super::{ext4_image, scratch};

fn ext4_buf(label: &str) -> Vec<u8> {
    let mut b = vec![0_u8; 8192];
    b[1024 + 56..1024 + 58].copy_from_slice(&0xef53_u16.to_le_bytes());
    b[1024 + 120..1024 + 120 + label.len()].copy_from_slice(label.as_bytes());
    b
}

fn fat_buf(label: &str) -> Vec<u8> {
    let mut b = vec![0_u8; 8192];
    b[82..90].copy_from_slice(b"FAT32   ");
    b[71..82].fill(b' ');
    b[71..71 + label.len()].copy_from_slice(label.as_bytes());
    b[510] = 0x55;
    b[511] = 0xaa;
    b
}

fn swap_buf(label: &str) -> Vec<u8> {
    let mut b = vec![0_u8; 8192];
    b[1024..1028].copy_from_slice(&1_u32.to_le_bytes());
    b[1052..1052 + label.len()].copy_from_slice(label.as_bytes());
    b[1028..1032].copy_from_slice(&255_u32.to_le_bytes());
    b[4086..4096].copy_from_slice(b"SWAPSPACE2");
    b
}

#[test]
fn ext4_fat32_and_swap_labels_are_read() {
    assert_eq!(
        read_label(&mut ext4_buf("hatos-data")).unwrap().as_deref(),
        Some("hatos-data")
    );
    assert_eq!(
        read_label(&mut fat_buf("HATOS-BOOT")).unwrap().as_deref(),
        Some("HATOS-BOOT")
    );
    assert_eq!(
        read_label(&mut swap_buf("hatos-swap")).unwrap().as_deref(),
        Some("hatos-swap")
    );
}

#[test]
fn unlabeled_device_reads_none() {
    assert_eq!(read_label(&mut vec![0_u8; 8192]).unwrap(), None);
    assert_eq!(read_label(&mut vec![0_u8; 100]).unwrap(), None);
    assert_eq!(read_label(&mut ext4_buf("")).unwrap(), None);
}

fn fake_tree(
    parts: &[(&str, Vec<u8>)],
) -> (tempfile::TempDir, std::path::PathBuf, std::path::PathBuf) {
    let tmp = scratch();
    let sys = tmp.path().join("sys/class/block");
    let dev = tmp.path().join("dev");
    fs::create_dir_all(&dev).unwrap();
    for (name, bytes) in parts {
        fs::create_dir_all(sys.join(name)).unwrap();
        fs::write(sys.join(name).join("partition"), "1\n").unwrap();
        fs::write(dev.join(name), bytes).unwrap();
    }
    // A whole-disk entry without `partition` is never a candidate.
    fs::create_dir_all(sys.join("mmcblk0")).unwrap();
    fs::write(dev.join("mmcblk0"), ext4_buf("hatos-root")).unwrap();
    (tmp, sys, dev)
}

#[test]
fn label_resolves_through_sys_block() {
    let (_t, sys, dev) = fake_tree(&[
        ("mmcblk0p1", fat_buf("HATOS-BOOT")),
        ("mmcblk0p2", ext4_buf("hatos-root")),
    ]);
    assert_eq!(
        resolve_spec_with("LABEL=hatos-root", &sys, &dev, true).unwrap(),
        dev.join("mmcblk0p2")
    );
    assert_eq!(
        resolve_spec("/dev/mmcblk0p9", &sys, &dev).unwrap(),
        std::path::PathBuf::from("/dev/mmcblk0p9")
    );
    assert_eq!(
        resolve_spec("UUID=x", &sys, &dev).unwrap_err().kind(),
        std::io::ErrorKind::InvalidInput
    );
}

#[test]
fn missing_label_is_not_found() {
    let (_t, sys, dev) = fake_tree(&[("mmcblk0p1", fat_buf("HATOS-BOOT"))]);
    let err = resolve_spec_with("LABEL=nope", &sys, &dev, true).unwrap_err();
    assert_eq!(err.kind(), std::io::ErrorKind::NotFound);
    // A listed partition whose node is missing is skipped, not fatal.
    fs::remove_file(dev.join("mmcblk0p1")).unwrap();
    assert_eq!(
        resolve_spec_with("LABEL=HATOS-BOOT", &sys, &dev, true)
            .unwrap_err()
            .kind(),
        std::io::ErrorKind::NotFound
    );
    let none = scratch();
    assert_eq!(
        resolve_spec("LABEL=x", &none.path().join("absent"), &dev)
            .unwrap_err()
            .kind(),
        std::io::ErrorKind::NotFound
    );
}

#[test]
fn duplicate_label_is_an_error() {
    let (_t, sys, dev) = fake_tree(&[
        ("mmcblk0p2", ext4_buf("hatos-data")),
        ("mmcblk0p4", ext4_buf("hatos-data")),
    ]);
    let msg = resolve_spec_with("LABEL=hatos-data", &sys, &dev, true)
        .unwrap_err()
        .to_string();
    assert!(
        msg.contains("mmcblk0p2") && msg.contains("mmcblk0p4"),
        "{msg}"
    );
}

#[test]
fn real_ext4_label_is_read() {
    let tmp = scratch();
    let img = ext4_image(tmp.path(), "hatos-data");
    let mut f = fs::File::open(img).unwrap();
    assert_eq!(read_label(&mut f).unwrap().as_deref(), Some("hatos-data"));
}

#[test]
fn only_block_nodes_are_label_candidates() {
    let (_t, sys, dev) = fake_tree(&[("mmcblk0p2", ext4_buf("hatos-root"))]);
    // Without the test seam a regular file is never read as a partition.
    assert_eq!(
        resolve_spec("LABEL=hatos-root", &sys, &dev)
            .unwrap_err()
            .kind(),
        std::io::ErrorKind::NotFound
    );
}

#[test]
fn a_fifo_candidate_is_skipped_without_blocking() {
    let (_t, sys, dev) = fake_tree(&[
        ("mmcblk0p1", fat_buf("HATOS-BOOT")),
        ("mmcblk0p2", ext4_buf("hatos-root")),
    ]);
    fs::remove_file(dev.join("mmcblk0p1")).unwrap();
    assert!(
        std::process::Command::new("mkfifo")
            .arg(dev.join("mmcblk0p1"))
            .status()
            .unwrap()
            .success()
    );
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let r = resolve_spec_with("LABEL=hatos-root", &sys, &dev, true);
        tx.send(r.map(|p| p.file_name().unwrap().to_owned()))
            .unwrap();
    });
    let found = rx
        .recv_timeout(std::time::Duration::from_secs(10))
        .expect("a FIFO without a writer must not block the scan");
    assert_eq!(found.unwrap(), "mmcblk0p2");
}
