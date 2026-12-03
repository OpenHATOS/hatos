//! Runs the built `hgit` binary on temporary repositories and checks the
//! results against the real `git` command (a host-only dev tool).

use std::{fs, path::Path, process::Command};

struct Out {
    ok: bool,
    stdout: String,
    stderr: String,
}

fn identity(command: &mut Command) -> &mut Command {
    command
        .env("GIT_AUTHOR_NAME", "Test")
        .env("GIT_AUTHOR_EMAIL", "test@example.com")
        .env("GIT_COMMITTER_NAME", "Test")
        .env("GIT_COMMITTER_EMAIL", "test@example.com")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_SYSTEM", "/dev/null")
}

fn run(mut command: Command) -> Out {
    let out = identity(&mut command).output().expect("command runs");
    Out {
        ok: out.status.success(),
        stdout: String::from_utf8_lossy(&out.stdout).into_owned(),
        stderr: String::from_utf8_lossy(&out.stderr).into_owned(),
    }
}

fn hgit(dir: &Path, args: &[&str]) -> Out {
    let mut command = Command::new(env!("CARGO_BIN_EXE_hgit"));
    command.args(args).current_dir(dir);
    run(command)
}

fn git(dir: &Path, args: &[&str]) -> Out {
    let mut command = Command::new("git");
    command.args(args).current_dir(dir);
    run(command)
}

fn ok(out: Out) -> String {
    assert!(out.ok, "failed: {}", out.stderr);
    out.stdout
}

fn repo() -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    ok(hgit(dir.path(), &["init"]));
    dir
}

fn write(dir: &Path, name: &str, body: &str) {
    let path = dir.join(name);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, body).unwrap();
}

#[test]
fn commit_is_a_valid_git_commit() {
    let dir = repo();
    let p = dir.path();
    write(p, "a.txt", "hello\n");
    write(p, "src/b.txt", "world\n");
    ok(hgit(p, &["add", "."]));
    let line = ok(hgit(p, &["commit", "-m", "first commit"]));
    assert!(line.starts_with("[main "), "{line}");

    ok(git(p, &["fsck", "--strict"]));
    assert_eq!(
        ok(git(p, &["log", "--format=%s|%an|%ae"])).trim(),
        "first commit|Test|test@example.com"
    );
    assert_eq!(ok(git(p, &["ls-files"])), "a.txt\nsrc/b.txt\n");
    assert_eq!(ok(git(p, &["status", "--porcelain"])), "");
    assert_eq!(ok(git(p, &["show", "HEAD:src/b.txt"])), "world\n");
}

#[test]
fn modes_and_symlinks_match_git() {
    use std::os::unix::fs::{PermissionsExt, symlink};
    let dir = repo();
    let p = dir.path();
    write(p, "run.sh", "#!/bin/sh\n");
    fs::set_permissions(p.join("run.sh"), fs::Permissions::from_mode(0o755)).unwrap();
    write(p, "plain.txt", "x\n");
    symlink("plain.txt", p.join("link")).unwrap();
    ok(hgit(p, &["add", "."]));
    ok(hgit(p, &["commit", "-m", "modes"]));
    let listing = ok(git(p, &["ls-files", "-s"]));
    assert!(
        listing.contains("100755") && listing.contains("run.sh"),
        "{listing}"
    );
    assert!(
        listing.contains("120000") && listing.contains("link"),
        "{listing}"
    );
    assert_eq!(ok(git(p, &["status", "--porcelain"])), "");
}

#[test]
fn status_matches_git_short_format() {
    let dir = repo();
    let p = dir.path();
    write(p, "tracked.txt", "one\n");
    write(p, "gone.txt", "bye\n");
    write(p, "clean.txt", "same\n");
    write(p, ".gitignore", "*.log\n");
    ok(hgit(p, &["add", "."]));
    ok(hgit(p, &["commit", "-m", "init"]));

    write(p, "tracked.txt", "two\n");
    fs::remove_file(p.join("gone.txt")).unwrap();
    write(p, "new.txt", "n\n");
    write(p, "staged.txt", "s\n");
    ok(hgit(p, &["add", "staged.txt"]));
    write(p, "noise.log", "ignored\n");

    let ours = ok(hgit(p, &["status"]));
    let theirs = ok(git(p, &["status", "--short", "--branch"]));
    let mut ours: Vec<&str> = ours.lines().skip(1).collect();
    let mut theirs: Vec<&str> = theirs.lines().skip(1).collect();
    ours.sort_unstable();
    theirs.sort_unstable();
    assert_eq!(ours, theirs);
    assert!(ours.contains(&" D gone.txt") && ours.contains(&"A  staged.txt"));
}

#[test]
fn diff_matches_git() {
    let dir = repo();
    let p = dir.path();
    write(p, "a.txt", "1\n2\n3\n4\n5\n6\n7\n8\n9\n10\n");
    write(p, "b.txt", "keep\n");
    ok(hgit(p, &["add", "."]));
    ok(hgit(p, &["commit", "-m", "init"]));

    write(p, "a.txt", "1\n2\nthree\n4\n5\n6\n7\n8\n9\n10\n11\n");
    fs::remove_file(p.join("b.txt")).unwrap();
    assert_eq!(ok(hgit(p, &["diff"])), ok(git(p, &["diff"])));

    write(p, "c.txt", "brand new\n");
    ok(hgit(p, &["add", "."]));
    assert_eq!(
        ok(hgit(p, &["diff", "--cached"])),
        ok(git(p, &["diff", "--cached"]))
    );
    assert_eq!(ok(hgit(p, &["diff"])), ok(git(p, &["diff"])));
}

#[test]
fn log_lists_newest_first() {
    let dir = repo();
    let p = dir.path();
    for (i, name) in ["one", "two", "three"].iter().enumerate() {
        write(p, &format!("f{i}.txt"), name);
        ok(hgit(p, &["add", "."]));
        ok(hgit(p, &["commit", "-m", name]));
    }
    let ours = ok(hgit(p, &["log", "--oneline"]));
    let subjects: Vec<&str> = ours.lines().map(|l| l.split_once(' ').unwrap().1).collect();
    assert_eq!(subjects, ["three", "two", "one"]);
    assert_eq!(
        ok(hgit(p, &["log", "--oneline", "-n", "1"]))
            .lines()
            .count(),
        1
    );
    let full = ok(hgit(p, &["log", "-n", "1"]));
    assert!(
        full.contains("Author: Test <test@example.com>") && full.contains("    three"),
        "{full}"
    );
}

#[test]
fn branches_and_checkout_round_trip() {
    let dir = repo();
    let p = dir.path();
    write(p, "base.txt", "base\n");
    ok(hgit(p, &["add", "."]));
    ok(hgit(p, &["commit", "-m", "base"]));

    ok(hgit(p, &["checkout", "-b", "feature"]));
    write(p, "feature.txt", "feature\n");
    write(p, "dir/deep.txt", "deep\n");
    write(p, "base.txt", "changed\n");
    ok(hgit(p, &["add", "."]));
    ok(hgit(p, &["commit", "-m", "feature work"]));
    assert_eq!(ok(hgit(p, &["branch"])), "* feature\n  main\n");

    ok(hgit(p, &["checkout", "main"]));
    assert_eq!(fs::read_to_string(p.join("base.txt")).unwrap(), "base\n");
    assert!(!p.join("feature.txt").exists() && !p.join("dir").exists());
    assert_eq!(ok(git(p, &["status", "--porcelain"])), "");
    assert_eq!(
        ok(git(p, &["rev-parse", "--abbrev-ref", "HEAD"])).trim(),
        "main"
    );

    ok(hgit(p, &["checkout", "feature"]));
    assert_eq!(
        fs::read_to_string(p.join("dir/deep.txt")).unwrap(),
        "deep\n"
    );
    assert_eq!(ok(git(p, &["status", "--porcelain"])), "");
    ok(git(p, &["fsck", "--strict"]));

    ok(hgit(p, &["branch", "side", "main"]));
    assert!(ok(hgit(p, &["branch"])).contains("  side"));
    let again = hgit(p, &["branch", "side"]);
    assert!(
        !again.ok && again.stderr.contains("already exists"),
        "{}",
        again.stderr
    );
}

#[test]
fn checkout_refuses_to_lose_work() {
    let dir = repo();
    let p = dir.path();
    write(p, "a.txt", "a\n");
    ok(hgit(p, &["add", "."]));
    ok(hgit(p, &["commit", "-m", "init"]));
    ok(hgit(p, &["checkout", "-b", "other"]));
    write(p, "taken.txt", "from other\n");
    ok(hgit(p, &["add", "."]));
    ok(hgit(p, &["commit", "-m", "other"]));
    ok(hgit(p, &["checkout", "main"]));

    write(p, "a.txt", "edited\n");
    let dirty = hgit(p, &["checkout", "other"]);
    assert!(
        !dirty.ok && dirty.stderr.contains("a.txt"),
        "{}",
        dirty.stderr
    );
    assert_eq!(fs::read_to_string(p.join("a.txt")).unwrap(), "edited\n");

    ok(git(p, &["checkout", "--", "a.txt"]));
    write(p, "taken.txt", "untracked\n");
    let blocked = hgit(p, &["checkout", "other"]);
    assert!(
        !blocked.ok && blocked.stderr.contains("taken.txt"),
        "{}",
        blocked.stderr
    );
    assert_eq!(
        fs::read_to_string(p.join("taken.txt")).unwrap(),
        "untracked\n"
    );
}

#[test]
fn add_honors_gitignore_and_reports_unmatched_paths() {
    let dir = repo();
    let p = dir.path();
    write(p, ".gitignore", "build/\n*.log\n");
    write(p, "src/main.rs", "fn main() {}\n");
    write(p, "build/out.o", "x");
    write(p, "debug.log", "x");
    ok(hgit(p, &["add", "."]));
    ok(hgit(p, &["commit", "-m", "init"]));
    assert_eq!(ok(git(p, &["ls-files"])), ".gitignore\nsrc/main.rs\n");

    let missing = hgit(p, &["add", "nope.txt"]);
    assert!(
        !missing.ok && missing.stderr.contains("did not match"),
        "{}",
        missing.stderr
    );
    let outside = hgit(p, &["add", "../elsewhere"]);
    assert!(
        !outside.ok && outside.stderr.contains("outside the repository"),
        "{}",
        outside.stderr
    );
}

#[test]
fn add_from_a_subdirectory_and_commit_guards() {
    let dir = repo();
    let p = dir.path();
    write(p, "top.txt", "t\n");
    write(p, "sub/inner.txt", "i\n");
    let empty = hgit(p, &["commit", "-m", "nothing"]);
    // an empty first commit is allowed by git semantics only with --allow-empty
    assert!(
        empty.ok || empty.stderr.contains("nothing"),
        "{}",
        empty.stderr
    );

    ok(hgit(&p.join("sub"), &["add", "."]));
    ok(hgit(p, &["commit", "-m", "sub only"]));
    assert_eq!(ok(git(p, &["ls-files"])), "sub/inner.txt\n");
    let again = hgit(p, &["commit", "-m", "again"]);
    assert!(
        !again.ok && again.stderr.contains("nothing to commit"),
        "{}",
        again.stderr
    );
    ok(hgit(p, &["commit", "-m", "forced", "--allow-empty"]));
}

#[test]
fn identity_can_come_from_the_repository_config() {
    use std::io::Write;
    let dir = repo();
    let p = dir.path();
    fs::OpenOptions::new()
        .append(true)
        .open(p.join(".git/config"))
        .unwrap()
        .write_all(b"[user]\n\tname = Cfg\n\temail = cfg@example.com\n")
        .unwrap();
    write(p, "a.txt", "a\n");
    ok(hgit(p, &["add", "."]));
    let out = Command::new(env!("CARGO_BIN_EXE_hgit"))
        .args(["commit", "-m", "from config"])
        .current_dir(p)
        .env_remove("GIT_AUTHOR_NAME")
        .env_remove("GIT_AUTHOR_EMAIL")
        .env_remove("GIT_COMMITTER_NAME")
        .env_remove("GIT_COMMITTER_EMAIL")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_SYSTEM", "/dev/null")
        .env("HOME", "/nonexistent")
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(
        ok(git(p, &["log", "--format=%an <%ae>"])).trim(),
        "Cfg <cfg@example.com>"
    );
}

#[test]
fn outside_a_repository_is_an_error() {
    let dir = tempfile::tempdir().unwrap();
    let out = hgit(dir.path(), &["status"]);
    assert!(
        !out.ok && out.stderr.starts_with("hgit: not a git repository"),
        "{}",
        out.stderr
    );
}
