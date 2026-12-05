use std::fs;

use crate::check_ext4;
use crate::{Refusal, check_ext4_rw};

use super::{debugfs, ext4_image, scratch};

const PART: u64 = 16 * 1024 * 1024;

fn image(label: &str) -> (tempfile::TempDir, std::path::PathBuf) {
    let tmp = scratch();
    let img = ext4_image(tmp.path(), label);
    (tmp, img)
}

fn msg(r: Result<crate::Ext4Check, Refusal>) -> String {
    r.unwrap_err().to_string()
}

#[test]
fn rw_check_accepts_a_clean_volume() {
    let (_t, img) = image("hatos-data");
    let mut f = fs::File::open(&img).unwrap();
    let ok = check_ext4_rw(&mut f, PART, Some("hatos-data")).unwrap();
    assert!(!ok.needs_recovery);
    check_ext4_rw(&mut f, PART, None).unwrap();
}

#[test]
fn rw_check_refuses_error_state() {
    let (_t, img) = image("hatos-data");
    debugfs(&img, "ssv state 3");
    let mut f = fs::File::open(&img).unwrap();
    assert_eq!(
        msg(check_ext4_rw(&mut f, PART, Some("hatos-data"))),
        "HATOS mount: hatos-data: errors recorded; run just sd-fsck"
    );
}

#[test]
fn ro_mount_skips_only_the_error_refusal() {
    let (_t, img) = image("hatos-data");
    debugfs(&img, "ssv state 3");
    let mut f = fs::File::open(&img).unwrap();
    check_ext4(&mut f, PART, Some("hatos-data"), true).unwrap();
    // Every other refusal still applies to a read-only mount.
    let mut bytes = fs::read(&img).unwrap();
    bytes[1024 + 0x78] ^= 1; // label byte: checksum no longer matches
    assert!(
        check_ext4(&mut bytes, PART, None, true)
            .unwrap_err()
            .to_string()
            .contains("superblock checksum mismatch; run just sd-fsck")
    );
    assert!(check_ext4(&mut fs::read(&img).unwrap(), PART / 2, None, true).is_err());
}

#[test]
fn rw_check_refuses_a_bad_checksum() {
    let (_t, img) = image("hatos-data");
    let mut bytes = fs::read(&img).unwrap();
    bytes[1024 + 0x100] ^= 0xff;
    assert_eq!(
        msg(check_ext4_rw(&mut bytes, PART, Some("hatos-data"))),
        "HATOS mount: hatos-data: superblock checksum mismatch; run just sd-fsck"
    );
}

#[test]
fn rw_check_refuses_an_oversized_or_foreign_volume() {
    let (_t, img) = image("hatos-data");
    let mut bytes = fs::read(&img).unwrap();
    // Larger than its partition.
    assert!(
        msg(check_ext4_rw(&mut bytes, PART - 4096, None)).contains("larger than its partition")
    );
    // Wrong label.
    assert!(
        msg(check_ext4_rw(&mut bytes, PART, Some("hatos-root")))
            .contains("label \"hatos-data\" does not match LABEL=hatos-root")
    );
    // Not ext4 at all.
    let mut blank = vec![0_u8; 8192];
    assert!(msg(check_ext4_rw(&mut blank, PART, Some("x"))).contains("HATOS mount: x:"));
    // Too short to read.
    let mut short = vec![0_u8; 100];
    assert!(check_ext4_rw(&mut short, PART, None).is_err());
}

#[test]
fn rw_check_refuses_foreign_features() {
    let (_t, img) = image("hatos-data");
    // Add `encrypt` (ro_compat... use incompat 0x10000 = encrypt) and re-seal.
    let mut bytes = fs::read(&img).unwrap();
    let mut sb = [0_u8; 1024];
    sb.copy_from_slice(&bytes[1024..2048]);
    let inc = u32::from_le_bytes(sb[0x60..0x64].try_into().unwrap()) | 0x1_0000;
    sb[0x60..0x64].copy_from_slice(&inc.to_le_bytes());
    hatos_fsprobe::seal_superblock(&mut sb);
    bytes[1024..2048].copy_from_slice(&sb);
    assert!(msg(check_ext4_rw(&mut bytes, PART, None)).contains("unsupported features"));
    // A volume without metadata_csum cannot prove its superblock.
    let mut sb2 = [0_u8; 1024];
    sb2.copy_from_slice(&fs::read(&img).unwrap()[1024..2048]);
    let ro = u32::from_le_bytes(sb2[0x64..0x68].try_into().unwrap()) & !0x400;
    sb2[0x64..0x68].copy_from_slice(&ro.to_le_bytes());
    let mut b2 = fs::read(&img).unwrap();
    b2[1024..2048].copy_from_slice(&sb2);
    assert!(msg(check_ext4_rw(&mut b2, PART, None)).contains("unsupported features"));
}

#[test]
fn rw_check_allows_needs_recovery() {
    let (_t, img) = image("hatos-data");
    debugfs(&img, "feature needs_recovery");
    let mut f = fs::File::open(&img).unwrap();
    let ok = check_ext4_rw(&mut f, PART, Some("hatos-data")).unwrap();
    assert!(ok.needs_recovery);
}

#[test]
fn rw_check_refuses_a_volume_without_a_journal() {
    let (_t, img) = image("hatos-data");
    let mut bytes = fs::read(&img).unwrap();
    let mut sb = [0_u8; 1024];
    sb.copy_from_slice(&bytes[1024..2048]);
    // Clear `has_journal` (compat 0x4) and re-seal the checksum.
    let compat = u32::from_le_bytes(sb[0x5c..0x60].try_into().unwrap()) & !0x4;
    sb[0x5c..0x60].copy_from_slice(&compat.to_le_bytes());
    hatos_fsprobe::seal_superblock(&mut sb);
    bytes[1024..2048].copy_from_slice(&sb);
    let m = msg(check_ext4_rw(&mut bytes, PART, Some("hatos-data")));
    assert!(m.contains("unsupported features"), "{m}");
    assert!(check_ext4(&mut bytes, PART, Some("hatos-data"), true).is_err());
}

/// The byte offset of the journal superblock (inode 8's first block).
fn journal_offset(img: &std::path::Path) -> usize {
    let out = std::process::Command::new("debugfs")
        .args(["-R", "bmap <8> 0"])
        .arg(img)
        .output()
        .unwrap();
    let block: usize = String::from_utf8_lossy(&out.stdout).trim().parse().unwrap();
    block * 4096
}

#[test]
fn a_block_size_other_than_4096_is_not_the_shared_format() {
    let (_t, img) = image("hatos-data");
    let mut bytes = fs::read(&img).unwrap();
    let mut sb = [0_u8; 1024];
    sb.copy_from_slice(&bytes[1024..2048]);
    // s_log_block_size 0: 1024-byte blocks.
    sb[0x18..0x1c].copy_from_slice(&0_u32.to_le_bytes());
    hatos_fsprobe::seal_superblock(&mut sb);
    bytes[1024..2048].copy_from_slice(&sb);
    let m = msg(check_ext4_rw(&mut bytes, PART, Some("hatos-data")));
    assert!(m.contains("block size 1024"), "{m}");
    assert!(check_ext4(&mut bytes, PART, Some("hatos-data"), true).is_err());
}

#[test]
fn a_journal_outside_the_replay_policy_is_refused() {
    let (_t, img) = image("hatos-data");
    let at = journal_offset(&img);
    let mut bytes = fs::read(&img).unwrap();
    // revoke and csum_v3 (Linux's own bits) pass.
    bytes[at + 0x28..at + 0x2c].copy_from_slice(&0x11_u32.to_be_bytes());
    let mut jsb = [0_u8; 1024];
    jsb.copy_from_slice(&bytes[at..at + 1024]);
    hatos_fsprobe::seal_journal_superblock(&mut jsb);
    bytes[at..at + 1024].copy_from_slice(&jsb);
    check_ext4_rw(&mut bytes.clone(), PART, Some("hatos-data")).unwrap();
    // async_commit (0x4) is not in the policy.
    bytes[at + 0x28..at + 0x2c].copy_from_slice(&0x4_u32.to_be_bytes());
    let m = msg(check_ext4_rw(&mut bytes, PART, Some("hatos-data")));
    assert!(m.contains("journal features 0x4"), "{m}");
    assert!(check_ext4(&mut bytes, PART, Some("hatos-data"), true).is_err());
}

#[test]
fn a_journal_with_the_v1_checksum_compat_feature_is_refused() {
    let (_t, img) = image("hatos-data");
    let at = journal_offset(&img);
    let mut bytes = fs::read(&img).unwrap();
    // Journal compat `checksum` (0x1): v1 crc32 commit checksums, which the
    // HATOS replay does not implement.
    bytes[at + 0x24..at + 0x28].copy_from_slice(&1_u32.to_be_bytes());
    let m = msg(check_ext4_rw(&mut bytes.clone(), PART, Some("hatos-data")));
    assert!(m.contains("journal compat features 0x1"), "{m}");
    assert!(check_ext4(&mut bytes, PART, Some("hatos-data"), true).is_err());
}
