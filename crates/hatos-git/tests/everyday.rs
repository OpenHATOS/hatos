//! Tests for worktree boundary behavior.

mod support;

use std::{fs, os::unix::fs::symlink};

#[test]
fn diff_reads_a_dangling_symlinks_target() {
    let dir = tempfile::tempdir().unwrap();
    let run = |program: &str, args: &[&str]| support::run(dir.path(), program, args);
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
    let run = |program: &str, args: &[&str]| support::ok(dir.path(), program, args);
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
    let run = |program: &str, args: &[&str]| support::run(dir.path(), program, args);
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
    let run = |program: &str, args: &[&str]| support::run(dir.path(), program, args);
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
    let run = |program: &str, args: &[&str]| support::run(dir.path(), program, args);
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
    let run = |program: &str, args: &[&str]| support::run(dir.path(), program, args);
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
    let run = |program: &str, args: &[&str]| support::run(dir.path(), program, args);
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
        assert_eq!(
            actual.stdout,
            support::ok(dir.path(), "git", args).stdout,
            "{args:?}"
        );
    }
}

#[test]
fn show_matches_git_for_commit_tag_tree_and_blob() {
    let dir = tempfile::tempdir().unwrap();
    let run = |program: &str, args: &[&str]| support::run(dir.path(), program, args);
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
        assert_eq!(
            actual.stdout,
            support::ok(dir.path(), "git", &["show", rev]).stdout,
            "{rev}"
        );
    }
}

#[test]
fn mv_keeps_staged_and_unstaged_content() {
    let dir = tempfile::tempdir().unwrap();
    let run = |program: &str, args: &[&str]| support::run(dir.path(), program, args);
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

#[test]
fn index_lock_prevents_changes_and_restore_source_leaves_index_untouched() {
    let dir = tempfile::tempdir().unwrap();
    let run = |program: &str, args: &[&str]| support::run(dir.path(), program, args);
    assert!(run("git", &["init"]).status.success());
    fs::write(dir.path().join("a"), "original").unwrap();
    assert!(run("git", &["add", "a"]).status.success());
    assert!(run("git", &["commit", "-m", "first"]).status.success());
    fs::write(dir.path().join("a"), "staged").unwrap();
    assert!(run("git", &["add", "a"]).status.success());
    let before = fs::read(dir.path().join(".git/index")).unwrap();
    fs::write(dir.path().join(".git/index.lock"), "locked").unwrap();
    for args in [
        &["restore", "a"][..],
        &["rm", "-f", "a"][..],
        &["mv", "a", "b"][..],
    ] {
        let result = run(env!("CARGO_BIN_EXE_hgit"), args);
        assert!(!result.status.success(), "{args:?}");
        assert_eq!(fs::read(dir.path().join(".git/index")).unwrap(), before);
        assert_eq!(fs::read(dir.path().join("a")).unwrap(), b"staged");
    }
    fs::remove_file(dir.path().join(".git/index.lock")).unwrap();
    let result = run(env!("CARGO_BIN_EXE_hgit"), &["restore", "-s", "HEAD", "a"]);
    assert!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
    assert_eq!(fs::read(dir.path().join(".git/index")).unwrap(), before);
    assert_eq!(fs::read(dir.path().join("a")).unwrap(), b"original");
}

#[test]
fn commands_reject_a_symlinked_parent_without_touching_sentinel() {
    let dir = tempfile::tempdir().unwrap();
    let run = |program: &str, args: &[&str]| support::run(dir.path(), program, args);
    assert!(run("git", &["init"]).status.success());
    fs::create_dir(dir.path().join("tracked")).unwrap();
    fs::write(dir.path().join("tracked/a"), "original").unwrap();
    assert!(run("git", &["add", "."]).status.success());
    assert!(run("git", &["commit", "-m", "first"]).status.success());
    fs::remove_dir_all(dir.path().join("tracked")).unwrap();
    fs::create_dir(dir.path().join("outside")).unwrap();
    fs::write(dir.path().join("outside/a"), "sentinel").unwrap();
    symlink("outside", dir.path().join("tracked")).unwrap();
    let before = fs::read(dir.path().join(".git/index")).unwrap();
    for args in [
        &["restore", "tracked/a"][..],
        &["rm", "-f", "tracked/a"][..],
        &["mv", "tracked/a", "b"][..],
    ] {
        let result = run(env!("CARGO_BIN_EXE_hgit"), args);
        assert!(!result.status.success(), "{args:?}");
        assert!(
            String::from_utf8_lossy(&result.stderr).contains("beyond a symbolic link"),
            "{}",
            String::from_utf8_lossy(&result.stderr)
        );
        assert_eq!(fs::read(dir.path().join(".git/index")).unwrap(), before);
        assert_eq!(fs::read(dir.path().join("outside/a")).unwrap(), b"sentinel");
    }
}

#[test]
fn move_file_into_worktree_root() {
    let dir = tempfile::tempdir().unwrap();
    let p = dir.path();
    support::ok(p, "git", &["init"]);
    fs::create_dir(p.join("dir")).unwrap();
    fs::write(p.join("dir/file"), "content").unwrap();
    support::ok(p, "git", &["add", "."]);
    support::ok(p, env!("CARGO_BIN_EXE_hgit"), &["mv", "dir/file", "."]);
    assert_eq!(fs::read(p.join("file")).unwrap(), b"content");
    assert_eq!(support::ok(p, "git", &["ls-files"]).stdout, b"file\n");
}

#[test]
fn directory_move_keeps_untracked_contents() {
    let dir = tempfile::tempdir().unwrap();
    let p = dir.path();
    support::ok(p, "git", &["init"]);
    fs::create_dir(p.join("src")).unwrap();
    fs::write(p.join("src/a"), "tracked").unwrap();
    support::ok(p, "git", &["add", "."]);
    support::ok(p, "git", &["commit", "-m", "first"]);
    fs::write(p.join("src/untracked"), "sentinel").unwrap();
    support::ok(p, env!("CARGO_BIN_EXE_hgit"), &["mv", "src", "dst"]);
    assert_eq!(fs::read(p.join("dst/untracked")).unwrap(), b"sentinel");
    assert_eq!(support::ok(p, "git", &["ls-files"]).stdout, b"dst/a\n");
}

#[test]
fn rm_recursive_and_cached_match_git_index() {
    let dir = tempfile::tempdir().unwrap();
    let p = dir.path();
    support::ok(p, "git", &["init"]);
    fs::create_dir(p.join("src")).unwrap();
    fs::write(p.join("src/a"), "tracked").unwrap();
    support::ok(p, "git", &["add", "."]);
    support::ok(p, "git", &["commit", "-m", "first"]);
    let denied = support::run(p, env!("CARGO_BIN_EXE_hgit"), &["rm", "src"]);
    assert!(!denied.status.success());
    assert!(String::from_utf8_lossy(&denied.stderr).contains("recursively"));
    support::ok(
        p,
        env!("CARGO_BIN_EXE_hgit"),
        &["rm", "--cached", "-r", "src"],
    );
    assert_eq!(support::ok(p, "git", &["ls-files"]).stdout, []);
    assert_eq!(fs::read(p.join("src/a")).unwrap(), b"tracked");
}

#[test]
fn gitlink_is_rejected_before_index_or_worktree_mutation() {
    let dir = tempfile::tempdir().unwrap();
    let p = dir.path();
    support::ok(p, "git", &["init"]);
    fs::write(p.join("a"), "a").unwrap();
    support::ok(p, "git", &["add", "a"]);
    support::ok(p, "git", &["commit", "-m", "first"]);
    let id = String::from_utf8(support::ok(p, "git", &["rev-parse", "HEAD"]).stdout).unwrap();
    support::ok(
        p,
        "git",
        &[
            "update-index",
            "--add",
            "--cacheinfo",
            "160000",
            id.trim(),
            "sub",
        ],
    );
    let before = fs::read(p.join(".git/index")).unwrap();
    for args in [
        &["restore", "sub"][..],
        &["rm", "-f", "sub"][..],
        &["mv", "sub", "other"][..],
        &["diff", "--", "sub"][..],
        &["commit", "--amend", "--allow-empty"][..],
    ] {
        let result = support::run(p, env!("CARGO_BIN_EXE_hgit"), args);
        assert!(!result.status.success(), "{args:?}");
        assert!(String::from_utf8_lossy(&result.stderr).contains("submodule"));
        assert_eq!(fs::read(p.join(".git/index")).unwrap(), before);
    }
}

#[test]
fn mv_force_replaces_tracked_destination_and_refuses_duplicate_targets() {
    let dir = tempfile::tempdir().unwrap();
    let p = dir.path();
    support::ok(p, "git", &["init"]);
    fs::write(p.join("a"), "source").unwrap();
    fs::write(p.join("b"), "target").unwrap();
    fs::create_dir_all(p.join("one")).unwrap();
    fs::create_dir_all(p.join("two")).unwrap();
    fs::create_dir_all(p.join("dest")).unwrap();
    fs::write(p.join("one/x"), "one").unwrap();
    fs::write(p.join("two/x"), "two").unwrap();
    support::ok(p, "git", &["add", "."]);
    support::ok(p, "git", &["commit", "-m", "first"]);
    let before = fs::read(p.join(".git/index")).unwrap();
    let denied = support::run(
        p,
        env!("CARGO_BIN_EXE_hgit"),
        &["mv", "one/x", "two/x", "dest"],
    );
    assert!(!denied.status.success());
    assert!(String::from_utf8_lossy(&denied.stderr).contains("multiple sources"));
    assert_eq!(fs::read(p.join(".git/index")).unwrap(), before);
    support::ok(p, env!("CARGO_BIN_EXE_hgit"), &["mv", "-f", "a", "b"]);
    assert_eq!(fs::read(p.join("b")).unwrap(), b"source");
    assert_eq!(support::ok(p, "git", &["show", ":b"]).stdout, b"source");
}

#[test]
fn review_path_and_index_regressions() {
    use std::os::unix::ffi::OsStringExt;
    let dir = tempfile::tempdir().unwrap();
    let p = dir.path();
    support::ok(p, "git", &["init"]);
    let invalid = p.join(std::ffi::OsString::from_vec(vec![b'x', 0xff]));
    let sibling = p.join("x�");
    fs::create_dir(&invalid).unwrap();
    fs::create_dir(&sibling).unwrap();
    fs::write(invalid.join("a"), "invalid").unwrap();
    fs::write(sibling.join("a"), "sibling").unwrap();
    support::ok(p, "git", &["add", "x�/a"]);
    let before = fs::read(p.join(".git/index")).unwrap();
    assert!(
        !support::run(&invalid, env!("CARGO_BIN_EXE_hgit"), &["rm", "a"])
            .status
            .success()
    );
    assert_eq!(before, fs::read(p.join(".git/index")).unwrap());
    assert_eq!(fs::read(invalid.join("a")).unwrap(), b"invalid");
    assert_eq!(fs::read(sibling.join("a")).unwrap(), b"sibling");
}

#[test]
fn review_restore_rm_and_mv_regressions() {
    let dir = tempfile::tempdir().unwrap();
    let p = dir.path();
    support::ok(p, "git", &["init"]);
    fs::create_dir(p.join("d")).unwrap();
    fs::write(p.join("d/a"), "a").unwrap();
    support::ok(p, "git", &["add", "."]);
    support::ok(p, "git", &["commit", "-m", "old"]);
    fs::remove_dir_all(p.join("d")).unwrap();
    fs::write(p.join("d"), "replacement").unwrap();
    support::ok(p, env!("CARGO_BIN_EXE_hgit"), &["rm", "d/a"]);
    assert_eq!(fs::read(p.join("d")).unwrap(), b"replacement");
    assert_eq!(support::ok(p, "git", &["ls-files"]).stdout, b"");
    support::ok(p, "git", &["add", "-A"]);
    support::ok(p, "git", &["commit", "-m", "new"]);
    fs::remove_file(p.join("d")).unwrap();
    let before = fs::read(p.join(".git/index")).unwrap();
    assert!(
        !support::run(
            p,
            env!("CARGO_BIN_EXE_hgit"),
            &["restore", "-S", "-s", "HEAD~1", "d/a"]
        )
        .status
        .success()
    );
    assert_eq!(before, fs::read(p.join(".git/index")).unwrap());
    fs::write(p.join("src"), "src").unwrap();
    support::ok(p, "git", &["add", "src"]);
    let id = String::from_utf8(support::ok(p, "git", &["rev-parse", "HEAD"]).stdout).unwrap();
    support::ok(
        p,
        "git",
        &[
            "update-index",
            "--add",
            "--cacheinfo",
            &format!("160000,{},sub", id.trim()),
        ],
    );
    let before = fs::read(p.join(".git/index")).unwrap();
    assert!(
        !support::run(p, env!("CARGO_BIN_EXE_hgit"), &["mv", "-f", "src", "sub"])
            .status
            .success()
    );
    assert_eq!(before, fs::read(p.join(".git/index")).unwrap());
    assert_eq!(fs::read(p.join("src")).unwrap(), b"src");
}

#[test]
fn review_tags_and_diff_regressions() {
    let dir = tempfile::tempdir().unwrap();
    let p = dir.path();
    support::ok(p, "git", &["init"]);
    fs::write(p.join("a"), "a\n").unwrap();
    fs::write(p.join("--"), "old\n").unwrap();
    support::ok(p, "git", &["add", "."]);
    support::ok(p, "git", &["commit", "-m", "one"]);
    support::ok(p, "git", &["tag", "v"]);
    for args in [
        &["tag", "-d", "-l", "v"][..],
        &["tag", "-d", "-m", "x", "v"][..],
    ] {
        assert!(
            !support::run(p, env!("CARGO_BIN_EXE_hgit"), args)
                .status
                .success()
        );
    }
    support::ok(p, "git", &["symbolic-ref", "refs/tags/sym", "refs/tags/v"]);
    assert!(
        !support::run(p, env!("CARGO_BIN_EXE_hgit"), &["tag", "-d", "sym"])
            .status
            .success()
    );
    assert!(p.join(".git/refs/tags/sym").exists());
    assert!(p.join(".git/refs/tags/v").exists());
    fs::write(p.join("--"), "new\n").unwrap();
    fs::write(p.join("a"), "changed\n").unwrap();
    let git = support::ok(p, "git", &["diff", "HEAD", "--", "--"]);
    let hgit = support::ok(p, env!("CARGO_BIN_EXE_hgit"), &["diff", "HEAD", "--", "--"]);
    assert_eq!(git.stdout, hgit.stdout);
    assert!(
        !support::run(
            p,
            env!("CARGO_BIN_EXE_hgit"),
            &["diff", "HEAD", "a", "nope"]
        )
        .status
        .success()
    );
    let id = String::from_utf8(support::ok(p, "git", &["rev-parse", "HEAD"]).stdout).unwrap();
    support::ok(
        p,
        "git",
        &[
            "update-index",
            "--add",
            "--cacheinfo",
            &format!("160000,{},sub", id.trim()),
        ],
    );
    let args = &["diff", "HEAD", "HEAD"];
    assert_eq!(
        support::ok(p, env!("CARGO_BIN_EXE_hgit"), args).stdout,
        support::ok(p, "git", args).stdout
    );
}

#[test]
fn review_amend_replaces_legacy_encoding() {
    let dir = tempfile::tempdir().unwrap();
    let p = dir.path();
    support::ok(p, "git", &["init"]);
    support::ok(p, "git", &["config", "i18n.commitEncoding", "ISO-8859-1"]);
    fs::write(p.join("a"), "a").unwrap();
    support::ok(p, "git", &["add", "a"]);
    fs::write(p.join("message"), b"ancien \xe9\n").unwrap();
    support::ok(p, "git", &["commit", "-F", "message"]);
    support::ok(p, env!("CARGO_BIN_EXE_hgit"), &["commit", "--amend"]);
    let retained = support::ok(p, "git", &["cat-file", "commit", "HEAD"]);
    assert!(
        retained
            .stdout
            .windows(19)
            .any(|w| w == b"encoding ISO-8859-1")
    );
    assert!(retained.stdout.ends_with(b"ancien \xe9\n"));
    support::ok(
        p,
        env!("CARGO_BIN_EXE_hgit"),
        &["commit", "--amend", "-m", "prévu"],
    );
    let raw = support::ok(p, "git", &["cat-file", "commit", "HEAD"]);
    assert!(!raw.stdout.windows(9).any(|w| w == b"encoding "));
    assert!(raw.stdout.ends_with("prévu\n".as_bytes()));
}

#[test]
fn review_revision_diff_refuses_unmerged_index() {
    let dir = tempfile::tempdir().unwrap();
    let p = dir.path();
    support::ok(p, "git", &["init"]);
    fs::write(p.join("a"), "base\n").unwrap();
    support::ok(p, "git", &["add", "a"]);
    support::ok(p, "git", &["commit", "-m", "base"]);
    support::ok(p, "git", &["checkout", "-b", "other"]);
    fs::write(p.join("a"), "other\n").unwrap();
    support::ok(p, "git", &["commit", "-am", "other"]);
    support::ok(p, "git", &["checkout", "main"]);
    fs::write(p.join("a"), "main\n").unwrap();
    support::ok(p, "git", &["commit", "-am", "main"]);
    assert!(!support::run(p, "git", &["merge", "other"]).status.success());
    for args in [&["diff", "HEAD"][..], &["diff", "--cached", "HEAD"][..]] {
        let output = support::run(p, env!("CARGO_BIN_EXE_hgit"), args);
        assert!(!output.status.success());
        assert!(String::from_utf8_lossy(&output.stderr).contains("unmerged"));
    }
}

#[test]
fn mixed_stage_gitlinks_refuse_rm_and_mv() {
    let dir = tempfile::tempdir().unwrap();
    let p = dir.path();
    support::ok(p, "git", &["init"]);
    fs::write(p.join("src"), b"source").unwrap();
    support::ok(p, "git", &["add", "src"]);
    support::ok(p, "git", &["commit", "-m", "first"]);
    let commit = String::from_utf8(support::ok(p, "git", &["rev-parse", "HEAD"]).stdout).unwrap();
    let blob = String::from_utf8(support::ok(p, "git", &["rev-parse", "HEAD:src"]).stdout).unwrap();
    let fixture = format!(
        "160000 {} 2\tsub\n100644 {} 3\tsub\n",
        commit.trim(),
        blob.trim()
    );
    assert!(
        support::run_with_input(
            p,
            "git",
            &["update-index", "--index-info"],
            Some(fixture.as_bytes())
        )
        .status
        .success()
    );
    fs::write(p.join("sub"), b"sentinel").unwrap();
    let before = fs::read(p.join(".git/index")).unwrap();
    for args in [
        &["rm", "sub"][..],
        &["mv", "-f", "src", "sub"][..],
        &["mv", "sub", "other"][..],
    ] {
        let result = support::run(p, env!("CARGO_BIN_EXE_hgit"), args);
        assert!(!result.status.success(), "{args:?}");
        assert!(String::from_utf8_lossy(&result.stderr).contains("submodule"));
        assert_eq!(fs::read(p.join(".git/index")).unwrap(), before);
        assert_eq!(fs::read(p.join("sub")).unwrap(), b"sentinel");
        assert_eq!(fs::read(p.join("src")).unwrap(), b"source");
    }
}

#[test]
fn restore_refuses_both_index_tree_file_directory_transitions() {
    let dir = tempfile::tempdir().unwrap();
    let p = dir.path();
    support::ok(p, "git", &["init"]);
    fs::create_dir(p.join("d")).unwrap();
    fs::write(p.join("d/a"), b"old descendant").unwrap();
    support::ok(p, "git", &["add", "."]);
    support::ok(p, "git", &["commit", "-m", "directory"]);
    fs::remove_dir_all(p.join("d")).unwrap();
    fs::write(p.join("d"), b"new file").unwrap();
    support::ok(p, "git", &["add", "-A"]);
    support::ok(p, "git", &["commit", "-m", "file"]);
    fs::remove_file(p.join("d")).unwrap();
    fs::create_dir(p.join("d")).unwrap();
    fs::write(p.join("d/a"), b"untracked sentinel").unwrap();
    let before = fs::read(p.join(".git/index")).unwrap();
    let result = support::run(
        p,
        env!("CARGO_BIN_EXE_hgit"),
        &["restore", "-W", "-S", "-s", "HEAD~1", "d"],
    );
    assert!(!result.status.success());
    assert_eq!(fs::read(p.join(".git/index")).unwrap(), before);
    assert_eq!(fs::read(p.join("d/a")).unwrap(), b"untracked sentinel");

    fs::remove_dir_all(p.join("d")).unwrap();
    support::ok(p, "git", &["read-tree", "HEAD~1"]);
    fs::write(p.join("sentinel"), b"untouched").unwrap();
    let before = fs::read(p.join(".git/index")).unwrap();
    let result = support::run(
        p,
        env!("CARGO_BIN_EXE_hgit"),
        &["restore", "-W", "-S", "-s", "HEAD", "d"],
    );
    assert!(!result.status.success());
    assert_eq!(fs::read(p.join(".git/index")).unwrap(), before);
    assert!(!p.join("d").exists());
    assert_eq!(fs::read(p.join("sentinel")).unwrap(), b"untouched");
}

#[test]
fn skip_worktree_refuses_rm_and_restore_without_mutation() {
    let dir = tempfile::tempdir().unwrap();
    let p = dir.path();
    support::ok(p, "git", &["init"]);
    fs::write(p.join("a"), b"original").unwrap();
    support::ok(p, "git", &["add", "a"]);
    support::ok(p, "git", &["commit", "-m", "first"]);
    let blob = String::from_utf8(support::ok(p, "git", &["rev-parse", "HEAD:a"]).stdout).unwrap();
    let fixture = format!("100644 {}\ta\n", blob.trim());
    assert!(
        support::run_with_input(
            p,
            "git",
            &["update-index", "--index-info"],
            Some(fixture.as_bytes())
        )
        .status
        .success()
    );
    support::ok(p, "git", &["update-index", "--skip-worktree", "a"]);
    fs::write(p.join("a"), b"local sentinel").unwrap();
    let before = fs::read(p.join(".git/index")).unwrap();
    for args in [
        &["rm", "a"][..],
        &["rm", "-f", "a"][..],
        &["restore", "a"][..],
        &["restore", "-S", "a"][..],
    ] {
        let result = support::run(p, env!("CARGO_BIN_EXE_hgit"), args);
        assert!(!result.status.success(), "{args:?}");
        assert!(String::from_utf8_lossy(&result.stderr).contains("skip-worktree"));
        assert_eq!(fs::read(p.join(".git/index")).unwrap(), before);
        assert_eq!(fs::read(p.join("a")).unwrap(), b"local sentinel");
    }
}

#[test]
fn revision_diff_resolves_revisions_before_paths() {
    use std::os::unix::ffi::OsStringExt;
    let dir = tempfile::tempdir().unwrap();
    let p = dir.path();
    support::ok(p, "git", &["init"]);
    fs::write(p.join("a"), b"old\n").unwrap();
    support::ok(p, "git", &["add", "a"]);
    support::ok(p, "git", &["commit", "-m", "../../token"]);
    fs::write(p.join("a"), b"new\n").unwrap();
    support::ok(p, "git", &["commit", "-am", "second"]);
    let args = &["diff", ":/../../token", "HEAD", "--"];
    assert_eq!(
        support::ok(p, env!("CARGO_BIN_EXE_hgit"), args).stdout,
        support::ok(p, "git", args).stdout
    );
    let invalid = p.join(std::ffi::OsString::from_vec(vec![b'x', 0xff]));
    fs::create_dir(&invalid).unwrap();
    let args = &["diff", "HEAD"];
    assert_eq!(
        support::ok(&invalid, env!("CARGO_BIN_EXE_hgit"), args).stdout,
        support::ok(&invalid, "git", args).stdout
    );
}

#[test]
fn tag_and_revision_errors_preserve_repository_state() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path();
    support::ok(path, "git", &["init"]);
    fs::write(path.join("a"), "original\n").unwrap();
    support::ok(path, "git", &["add", "a"]);
    support::ok(path, "git", &["commit", "-m", "initial"]);
    let index = fs::read(path.join(".git/index")).unwrap();
    for (args, expected) in [
        (vec!["tag", "-a", "annotated"], "annotated tags need -m"),
        (vec!["tag", "-d"], "tag -d needs a name"),
        (vec!["tag", "one", "two", "three"], "too many tag arguments"),
        (vec!["tag", "bad..name"], "not a valid tag name"),
        (vec!["tag", "-d", "missing"], "not found"),
        (vec!["branch", "bad..name"], "not a valid branch name"),
        (vec!["diff", "missing", "--"], "bad revision"),
        (vec!["restore", "-s", "missing", "a"], "could not resolve"),
    ] {
        let out = support::run(path, env!("CARGO_BIN_EXE_hgit"), &args);
        assert!(!out.status.success(), "{args:?}");
        assert!(
            String::from_utf8_lossy(&out.stderr).contains(expected),
            "{args:?}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
    }
    assert_eq!(fs::read(path.join("a")).unwrap(), b"original\n");
    assert_eq!(fs::read(path.join(".git/index")).unwrap(), index);
    assert_eq!(support::ok(path, "git", &["tag", "-l"]).stdout, []);
}

#[test]
fn revision_diff_path_limits_and_forced_tag_update_match_git() {
    let dir = tempfile::tempdir().unwrap();
    let p = dir.path();
    support::ok(p, "git", &["init"]);
    fs::write(p.join("a"), "first\n").unwrap();
    fs::write(p.join("b"), "first\n").unwrap();
    support::ok(p, "git", &["add", "."]);
    support::ok(p, "git", &["commit", "-m", "first"]);
    support::ok(p, "git", &["tag", "version"]);
    fs::write(p.join("a"), "second\n").unwrap();
    fs::write(p.join("b"), "second\n").unwrap();
    support::ok(p, "git", &["commit", "-am", "second"]);
    for args in [
        &["diff", "HEAD~1", "HEAD", "--", "a"][..],
        &["diff", "HEAD~1", "--", "b"][..],
    ] {
        assert_eq!(
            support::ok(p, env!("CARGO_BIN_EXE_hgit"), args).stdout,
            support::ok(p, "git", args).stdout
        );
    }
    let updated = support::ok(p, env!("CARGO_BIN_EXE_hgit"), &["tag", "-f", "version"]);
    assert!(String::from_utf8_lossy(&updated.stdout).contains("Updated tag 'version'"));
    assert_eq!(
        support::ok(p, "git", &["rev-parse", "version"]).stdout,
        support::ok(p, "git", &["rev-parse", "HEAD"]).stdout
    );
}
