//! Tests for worktree boundary behavior.

use std::{fs, os::unix::fs::symlink, process::Command};

#[test]
fn diff_reads_a_dangling_symlinks_target() {
    let dir = tempfile::tempdir().unwrap();
    let run = |program: &str, args: &[&str]| {
        Command::new(program)
            .args(args)
            .current_dir(dir.path())
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_SYSTEM", "/dev/null")
            .env("GIT_AUTHOR_NAME", "Test")
            .env("GIT_AUTHOR_EMAIL", "test@example.com")
            .env("GIT_COMMITTER_NAME", "Test")
            .env("GIT_COMMITTER_EMAIL", "test@example.com")
            .output()
            .unwrap()
    };
    assert!(run("git", &["init"]).status.success());
    symlink("old", dir.path().join("link")).unwrap();
    assert!(run("git", &["add", "link"]).status.success());
    fs::remove_file(dir.path().join("link")).unwrap();
    symlink("new", dir.path().join("link")).unwrap();
    let out = run(env!("CARGO_BIN_EXE_hgit"), &["diff"]);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let text = String::from_utf8(out.stdout).unwrap();
    assert!(text.contains("-old"), "{text}");
    assert!(text.contains("+new"), "{text}");
}
