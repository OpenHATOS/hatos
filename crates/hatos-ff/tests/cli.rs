//! Runs the built `hff` binary against a temporary directory tree.

use std::{fs, path::PathBuf, process::Command};

fn fixture(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("hatos-ff-{name}-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(dir.join("bin")).unwrap();
    fs::write(dir.join("bin/hatos-shell"), "").unwrap();
    fs::write(dir.join("bin/hatosctl"), "").unwrap();
    fs::write(dir.join("bin/brush"), "").unwrap();
    dir
}

#[test]
fn ranks_the_exact_file_name_first() {
    let dir = fixture("rank");
    let out = Command::new(env!("CARGO_BIN_EXE_hff"))
        .args(["hatos-shell"])
        .arg(&dir)
        .output()
        .unwrap();
    assert!(out.status.success());
    let stdout = String::from_utf8(out.stdout).unwrap();
    assert_eq!(stdout.lines().next(), Some("bin/hatos-shell"), "{stdout}");
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn rejects_a_missing_directory() {
    let out = Command::new(env!("CARGO_BIN_EXE_hff"))
        .args(["anything", "/no-such-directory"])
        .output()
        .unwrap();
    assert!(!out.status.success());
    assert!(String::from_utf8(out.stderr).unwrap().starts_with("hff: "));
}
