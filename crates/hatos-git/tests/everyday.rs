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

#[test]
fn restore_both_removes_a_staged_addition() {
    let dir = tempfile::tempdir().unwrap();
    let run = |program: &str, args: &[&str]| {
        let out = Command::new(program)
            .args(args)
            .current_dir(dir.path())
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_SYSTEM", "/dev/null")
            .env("GIT_AUTHOR_NAME", "Test")
            .env("GIT_AUTHOR_EMAIL", "test@example.com")
            .env("GIT_COMMITTER_NAME", "Test")
            .env("GIT_COMMITTER_EMAIL", "test@example.com")
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        out
    };
    run("git", &["init"]);
    fs::write(dir.path().join("a"), "a").unwrap();
    run("git", &["add", "a"]);
    run("git", &["commit", "-m", "first"]);
    fs::write(dir.path().join("new"), "new").unwrap();
    run("git", &["add", "new"]);
    run(env!("CARGO_BIN_EXE_hgit"), &["restore", "-W", "-S", "new"]);
    assert!(!dir.path().join("new").exists());
    assert_eq!(run("git", &["status", "--porcelain"]).stdout, []);
}

#[test]
fn restore_refuses_file_to_directory_transition_without_changes() {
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
    fs::create_dir(dir.path().join("p")).unwrap();
    fs::write(dir.path().join("p/a"), "a").unwrap();
    assert!(run("git", &["add", "."]).status.success());
    assert!(run("git", &["commit", "-m", "directory"]).status.success());
    fs::remove_dir_all(dir.path().join("p")).unwrap();
    fs::write(dir.path().join("p"), "file").unwrap();
    assert!(run("git", &["add", "-A"]).status.success());
    let before = fs::read(dir.path().join(".git/index")).unwrap();
    let out = run(env!("CARGO_BIN_EXE_hgit"), &["restore", "-W", "-S", "p"]);
    assert!(!out.status.success());
    assert!(String::from_utf8_lossy(&out.stderr).contains("changes between file and directory"));
    assert_eq!(fs::read(dir.path().join("p")).unwrap(), b"file");
    assert_eq!(fs::read(dir.path().join(".git/index")).unwrap(), before);
}

#[test]
fn rm_refuses_dirty_paths_before_removing_anything() {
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
    fs::write(dir.path().join("a"), "a").unwrap();
    fs::write(dir.path().join("b"), "b").unwrap();
    assert!(run("git", &["add", "."]).status.success());
    assert!(run("git", &["commit", "-m", "first"]).status.success());
    fs::write(dir.path().join("b"), "dirty").unwrap();
    let before = fs::read(dir.path().join(".git/index")).unwrap();
    let out = run(env!("CARGO_BIN_EXE_hgit"), &["rm", "a", "b"]);
    assert!(!out.status.success());
    assert!(String::from_utf8_lossy(&out.stderr).contains("local modifications"));
    assert_eq!(fs::read(dir.path().join(".git/index")).unwrap(), before);
    assert!(dir.path().join("a").exists());
    let out = run(env!("CARGO_BIN_EXE_hgit"), &["rm", "-f", "a", "b"]);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(out.stdout, b"rm 'a'\nrm 'b'\n");
    assert_eq!(run("git", &["ls-files"]).stdout, []);
}

#[test]
fn tags_match_git_and_refuse_duplicates() {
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
    fs::write(dir.path().join("a"), "a").unwrap();
    assert!(run("git", &["add", "a"]).status.success());
    assert!(run("git", &["commit", "-m", "first"]).status.success());
    assert!(
        run(env!("CARGO_BIN_EXE_hgit"), &["tag", "v1"])
            .status
            .success()
    );
    assert!(
        run(env!("CARGO_BIN_EXE_hgit"), &["tag", "-m", "note", "v2"])
            .status
            .success()
    );
    assert_eq!(
        run(env!("CARGO_BIN_EXE_hgit"), &["tag"]).stdout,
        run("git", &["tag"]).stdout
    );
    assert_eq!(run("git", &["cat-file", "-t", "v2"]).stdout, b"tag\n");
    assert!(run("git", &["pack-refs", "--all"]).status.success());
    assert!(
        !run(env!("CARGO_BIN_EXE_hgit"), &["tag", "v1"])
            .status
            .success()
    );
    assert!(
        run(env!("CARGO_BIN_EXE_hgit"), &["tag", "-d", "v1"])
            .status
            .success()
    );
    assert_eq!(
        run(env!("CARGO_BIN_EXE_hgit"), &["tag"]).stdout,
        run("git", &["tag"]).stdout
    );
}

#[test]
fn amend_keeps_author_parent_and_message() {
    let dir = tempfile::tempdir().unwrap();
    let run = |program: &str, args: &[&str]| {
        Command::new(program)
            .args(args)
            .current_dir(dir.path())
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_SYSTEM", "/dev/null")
            .env("GIT_AUTHOR_NAME", "Author")
            .env("GIT_AUTHOR_EMAIL", "author@example.com")
            .env("GIT_COMMITTER_NAME", "Committer")
            .env("GIT_COMMITTER_EMAIL", "committer@example.com")
            .output()
            .unwrap()
    };
    assert!(run("git", &["init"]).status.success());
    fs::write(dir.path().join("a"), "a").unwrap();
    assert!(run("git", &["add", "a"]).status.success());
    assert!(run("git", &["commit", "-m", "first"]).status.success());
    fs::write(dir.path().join("a"), "b").unwrap();
    assert!(run("git", &["add", "a"]).status.success());
    assert!(run("git", &["commit", "-m", "second"]).status.success());
    let parent = run("git", &["rev-parse", "HEAD^"]).stdout;
    fs::write(dir.path().join("a"), "c").unwrap();
    assert!(run("git", &["add", "a"]).status.success());
    let out = run(env!("CARGO_BIN_EXE_hgit"), &["commit", "--amend"]);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(run("git", &["rev-parse", "HEAD^"]).stdout, parent);
    assert_eq!(
        run("git", &["log", "-1", "--format=%an|%cn|%s"]).stdout,
        b"Author|Committer|second\n"
    );
    assert!(
        String::from_utf8_lossy(&run("git", &["reflog", "-1"]).stdout)
            .contains("commit (amend): second")
    );
}

#[test]
fn revision_diff_matches_git_for_tree_and_worktree() {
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
    fs::write(dir.path().join("a"), "one\n").unwrap();
    assert!(run("git", &["add", "a"]).status.success());
    assert!(run("git", &["commit", "-m", "first"]).status.success());
    fs::write(dir.path().join("a"), "two\n").unwrap();
    assert!(run("git", &["add", "a"]).status.success());
    assert!(run("git", &["commit", "-m", "second"]).status.success());
    for args in [
        &["diff", "HEAD~1", "HEAD"][..],
        &["diff", "HEAD~1..HEAD"][..],
        &["diff", "HEAD~1"][..],
        &["diff", "--cached", "HEAD~1"][..],
        &["diff", "HEAD", "--", "missing"][..],
    ] {
        let actual = run(env!("CARGO_BIN_EXE_hgit"), args);
        assert!(
            actual.status.success(),
            "{}",
            String::from_utf8_lossy(&actual.stderr)
        );
        assert_eq!(actual.stdout, run("git", args).stdout, "{args:?}");
    }
}

#[test]
fn show_matches_git_for_commit_tag_tree_and_blob() {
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
            .env("LC_ALL", "C")
            .env("TZ", "UTC")
            .output()
            .unwrap()
    };
    assert!(run("git", &["init"]).status.success());
    fs::write(dir.path().join("a"), b"binary\0\xff").unwrap();
    assert!(run("git", &["add", "a"]).status.success());
    assert!(run("git", &["commit", "-m", "first"]).status.success());
    assert!(
        run("git", &["tag", "-a", "v1", "-m", "note"])
            .status
            .success()
    );
    for rev in ["HEAD", "v1", "HEAD^{tree}", "HEAD:a"] {
        let actual = run(env!("CARGO_BIN_EXE_hgit"), &["show", rev]);
        assert!(
            actual.status.success(),
            "{rev}: {}",
            String::from_utf8_lossy(&actual.stderr)
        );
        assert_eq!(actual.stdout, run("git", &["show", rev]).stdout, "{rev}");
    }
}

#[test]
fn mv_keeps_staged_and_unstaged_content() {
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
    fs::write(dir.path().join("a"), "original").unwrap();
    assert!(run("git", &["add", "a"]).status.success());
    assert!(run("git", &["commit", "-m", "first"]).status.success());
    fs::write(dir.path().join("a"), "staged").unwrap();
    assert!(run("git", &["add", "a"]).status.success());
    let staged = run("git", &["show", ":a"]).stdout;
    fs::write(dir.path().join("a"), "unstaged").unwrap();
    let out = run(env!("CARGO_BIN_EXE_hgit"), &["mv", "a", "b"]);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(run("git", &["show", ":b"]).stdout, staged);
    assert_eq!(fs::read(dir.path().join("b")).unwrap(), b"unstaged");
    assert_ne!(run("git", &["diff", "--", "b"]).stdout, []);
    assert!(
        !run(env!("CARGO_BIN_EXE_hgit"), &["mv", "unknown", "c"])
            .status
            .success()
    );
}
