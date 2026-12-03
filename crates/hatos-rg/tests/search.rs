//! Runs the built `hrg` binary against a temporary directory tree.

use std::{fs, path::PathBuf, process::Command};

fn fixture(name: &str) -> PathBuf {
    let dir = std::env::temp_dir()
        .join(format!("hatos-rg-{name}-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(dir.join("logs")).unwrap();
    fs::write(dir.join("logs/boot.log"), "kernel: ready\nsshd: listening\n")
        .unwrap();
    fs::write(dir.join("logs/net.log"), "net: dhcp ok\n").unwrap();
    dir
}

fn hrg(dir: &PathBuf, args: &[&str]) -> (String, i32) {
    let out = Command::new(env!("CARGO_BIN_EXE_hrg"))
        .args(args)
        .current_dir(dir)
        .output()
        .unwrap();
    (String::from_utf8(out.stdout).unwrap(), out.status.code().unwrap())
}

#[test]
fn finds_matching_lines_with_line_numbers() {
    let dir = fixture("match");
    let (out, code) = hrg(&dir, &["-n", "sshd", "logs"]);
    assert_eq!(code, 0);
    assert_eq!(out, "logs/boot.log:2:sshd: listening\n");
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn exits_one_when_nothing_matches() {
    let dir = fixture("nomatch");
    let (out, code) = hrg(&dir, &["absent-pattern", "logs"]);
    assert_eq!((out.as_str(), code), ("", 1));
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn lists_files_and_reports_the_hatos_version() {
    let dir = fixture("files");
    let (out, code) = hrg(&dir, &["--files", "--sort", "path"]);
    assert_eq!((out.as_str(), code), ("logs/boot.log\nlogs/net.log\n", 0));
    let (version, _) = hrg(&dir, &["--version"]);
    assert!(
        version.starts_with("hrg 16.0.0 (HATOS build of ripgrep)"),
        "{version}"
    );
    fs::remove_dir_all(dir).unwrap();
}
