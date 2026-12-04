//! Tests for the crate, grouped by module. `fake` holds the in-memory platform.

mod apply;
mod check;
mod fake;
mod fstab;
mod labels;
mod layout;
mod platform;

use std::{
    fs::{self, File},
    path::{Path, PathBuf},
    process::Command,
};

use tempfile::TempDir;

/// A scratch directory under `build/fixtures/`, never `/tmp`.
pub fn scratch() -> TempDir {
    let base = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../build/fixtures/hatos-mount-tests");
    fs::create_dir_all(&base).unwrap();
    tempfile::tempdir_in(base).unwrap()
}

pub const SHIPPED_FSTAB: &str = include_str!("../../../../config/fstab");
pub const SHIPPED_LAYOUT: &str = include_str!("../../../../config/data-layout");

/// A real 16 MiB ext4 image in the shared HATOS format, returned as bytes.
pub fn ext4_image(dir: &Path, label: &str) -> PathBuf {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let features = fs::read_to_string(root.join("config/ext4-features.conf")).unwrap();
    let path = dir.join(format!("{label}.img"));
    File::create(&path)
        .unwrap()
        .set_len(16 * 1024 * 1024)
        .unwrap();
    let status = Command::new("mke2fs")
        .env("MKE2FS_CONFIG", root.join("config/mke2fs.conf"))
        .args(["-q", "-F", "-t", "ext4", "-O"])
        .arg(format!("none,{}", features.trim()))
        .args(["-b", "4096", "-J", "size=4", "-L", label])
        .arg(&path)
        .status()
        .expect("mke2fs is required for the superblock tests");
    assert!(status.success());
    path
}

/// Run one `debugfs -w` request on an image.
pub fn debugfs(image: &Path, request: &str) {
    let out = Command::new("debugfs")
        .args(["-w", "-R", request])
        .arg(image)
        .output()
        .unwrap();
    assert!(out.status.success(), "debugfs {request}: {out:?}");
}
