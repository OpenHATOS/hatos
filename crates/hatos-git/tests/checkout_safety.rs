//! Checkout must treat tree entries as untrusted data.

#[allow(dead_code)]
mod support;

use std::{fs, path::Path};
use support::{run, run_with_input};

fn git_ok(dir: &Path, args: &[&str], input: Option<&[u8]>) -> String {
    let out = run_with_input(dir, "git", args, input);
    assert!(
        out.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8(out.stdout).unwrap().trim().to_owned()
}

/// One raw tree entry: `<mode> <name>\0<20-byte id>`.
fn entry(mode: &str, name: &str, id: &str) -> Vec<u8> {
    let mut bytes = format!("{mode} {name}\0").into_bytes();
    bytes.extend(
        (0..id.len())
            .step_by(2)
            .map(|i| u8::from_str_radix(&id[i..i + 2], 16).unwrap()),
    );
    bytes
}

fn tree(dir: &Path, entries: &[Vec<u8>]) -> String {
    git_ok(
        dir,
        &["hash-object", "-t", "tree", "-w", "--literally", "--stdin"],
        Some(&entries.concat()),
    )
}

fn blob(dir: &Path, data: &str) -> String {
    git_ok(
        dir,
        &["hash-object", "-w", "--stdin"],
        Some(data.as_bytes()),
    )
}

/// Make `refs/heads/evil` point at a commit holding the built tree.
fn setup(root_builder: impl FnOnce(&Path) -> String) -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    let p = dir.path();
    git_ok(p, &["init"], None);
    fs::write(p.join("a"), "a").unwrap();
    git_ok(p, &["add", "a"], None);
    git_ok(p, &["commit", "-m", "base"], None);
    let root = root_builder(p);
    let commit = git_ok(p, &["commit-tree", &root, "-m", "evil"], None);
    git_ok(p, &["branch", "evil", &commit], None);
    dir
}

struct Out {
    ok: bool,
    stderr: String,
}

fn checkout_evil(dir: &Path) -> Out {
    let out = run(dir, env!("CARGO_BIN_EXE_hgit"), &["checkout", "evil"]);
    Out {
        ok: out.status.success(),
        stderr: String::from_utf8_lossy(&out.stderr).into_owned(),
    }
}

#[test]
fn dot_git_hooks_in_tree_are_refused() {
    let dir = setup(|p| {
        let b = blob(p, "#!/bin/sh\ntouch pwned\n");
        let hooks = tree(p, &[entry("100755", "pre-commit", &b)]);
        let git = tree(p, &[entry("40000", "hooks", &hooks)]);
        tree(p, &[entry("40000", ".GIT", &git)])
    });
    let out = checkout_evil(dir.path());
    assert!(!out.ok, "checkout must fail");
    assert!(
        out.stderr.contains("unsafe repository path"),
        "{}",
        out.stderr
    );
    assert!(!dir.path().join(".git/hooks/pre-commit").exists());
}

#[test]
fn dot_dot_component_in_tree_is_refused() {
    let dir = setup(|p| {
        let b = blob(p, "x");
        let inner = tree(p, &[entry("100644", "..", &b)]);
        tree(p, &[entry("40000", "d", &inner)])
    });
    let out = checkout_evil(dir.path());
    assert!(!out.ok, "checkout must fail");
    assert!(
        out.stderr.contains("unsafe repository path"),
        "{}",
        out.stderr
    );
}

#[test]
fn symlink_ancestor_in_tree_is_not_followed() {
    let outside = tempfile::tempdir().unwrap();
    let target = outside.path().to_str().unwrap().to_owned();
    let dir = setup(|p| {
        let link = blob(p, &target);
        let payload = blob(p, "owned");
        let sub = tree(p, &[entry("100644", "payload", &payload)]);
        tree(
            p,
            &[entry("120000", "link", &link), entry("40000", "link", &sub)],
        )
    });
    let out = checkout_evil(dir.path());
    assert!(!out.ok, "checkout must fail");
    assert!(
        out.stderr.contains("symbolic link") || out.stderr.contains("in the way"),
        "{}",
        out.stderr
    );
    assert!(!outside.path().join("payload").exists());
    assert_eq!(fs::read_to_string(dir.path().join("a")).unwrap(), "a");
}

#[test]
fn ordinary_checkout_still_works() {
    let dir = setup(|p| {
        let b = blob(p, "fine");
        let sub = tree(p, &[entry("100644", ".gitignore", &b)]);
        tree(p, &[entry("40000", "d", &sub)])
    });
    let out = checkout_evil(dir.path());
    assert!(out.ok, "{}", out.stderr);
    assert_eq!(
        fs::read_to_string(dir.path().join("d/.gitignore")).unwrap(),
        "fine"
    );
}

#[test]
fn checkout_refuses_untracked_symlink_ancestor() {
    let outside = tempfile::tempdir().unwrap();
    let dir = setup(|p| {
        let payload = blob(p, "owned");
        let sub = tree(p, &[entry("100644", "payload", &payload)]);
        tree(p, &[entry("40000", "link", &sub)])
    });
    std::os::unix::fs::symlink(outside.path(), dir.path().join("link")).unwrap();
    let out = checkout_evil(dir.path());
    assert!(!out.ok, "checkout must reject untracked symlink ancestors");
    assert!(!outside.path().join("payload").exists());
    assert_eq!(fs::read_to_string(dir.path().join("a")).unwrap(), "a");
}

#[test]
fn checkout_tracked_file_to_directory() {
    let dir = setup(|p| {
        let b = blob(p, "new");
        let sub = tree(p, &[entry("100644", "child", &b)]);
        tree(p, &[entry("40000", "a", &sub)])
    });
    let out = checkout_evil(dir.path());
    assert!(out.ok, "{}", out.stderr);
    assert_eq!(
        fs::read_to_string(dir.path().join("a/child")).unwrap(),
        "new"
    );
}

#[test]
fn checkout_missing_blob_preserves_old_files() {
    let dir = setup(|p| {
        tree(
            p,
            &[entry(
                "100644",
                "new",
                "1234567890abcdef1234567890abcdef12345678",
            )],
        )
    });
    let out = checkout_evil(dir.path());
    assert!(!out.ok);
    assert_eq!(fs::read_to_string(dir.path().join("a")).unwrap(), "a");
}

#[test]
fn restore_failed_symlink_staging_preserves_original() {
    let dir = setup(|p| tree(p, &[]));
    let p = dir.path();
    let id = git_ok(p, &["hash-object", "-w", "--stdin"], Some(b"bad\0target"));
    git_ok(
        p,
        &["update-index", "--cacheinfo", "120000", &id, "a"],
        None,
    );
    let out = run(p, env!("CARGO_BIN_EXE_hgit"), &["restore", "a"]);
    assert!(!out.status.success());
    assert_eq!(fs::read_to_string(p.join("a")).unwrap(), "a");
    assert!(!fs::read_dir(p).unwrap().any(|e| {
        e.unwrap()
            .file_name()
            .to_string_lossy()
            .starts_with(".hgit-tmp-")
    }));
}

#[test]
fn restore_invalid_symlink_preserves_worktree_index_and_head() {
    for target in [&b"bad\xfftarget"[..], &vec![b'x'; 4096][..]] {
        for tree_backed in [false, true] {
            let dir = setup(|p| {
                let id = git_ok(p, &["hash-object", "-w", "--stdin"], Some(target));
                tree(p, &[entry("120000", "z", &id)])
            });
            let p = dir.path();
            if !tree_backed {
                let id = git_ok(p, &["hash-object", "-w", "--stdin"], Some(target));
                git_ok(
                    p,
                    &["update-index", "--add", "--cacheinfo", "120000", &id, "z"],
                    None,
                );
            }
            fs::create_dir(p.join("z")).unwrap();
            let head = fs::read(p.join(".git/HEAD")).unwrap();
            let index = fs::read(p.join(".git/index")).unwrap();
            let args = if tree_backed {
                vec![
                    "restore",
                    "--source",
                    "evil",
                    "--staged",
                    "--worktree",
                    "a",
                    "z",
                ]
            } else {
                vec!["restore", "a", "z"]
            };
            assert!(!run(p, env!("CARGO_BIN_EXE_hgit"), &args).status.success());
            assert_eq!(fs::read(p.join("a")).unwrap(), b"a");
            assert!(p.join("z").is_dir());
            assert_eq!(fs::read(p.join(".git/HEAD")).unwrap(), head);
            assert_eq!(fs::read(p.join(".git/index")).unwrap(), index);
        }
    }
}

#[test]
fn diff_errors_escape_index_names_on_stderr() {
    let dir = setup(|p| tree(p, &[]));
    let p = dir.path();
    let id = git_ok(p, &["rev-parse", "HEAD"], None);
    let name = "bad\x1b[31m";
    git_ok(
        p,
        &["update-index", "--add", "--cacheinfo", "160000", &id, name],
        None,
    );
    for args in [&["diff"][..], &["diff", "HEAD"][..]] {
        let out = run(p, env!("CARGO_BIN_EXE_hgit"), args);
        assert!(!out.status.success());
        assert!(!out.stderr.contains(&0x1b));
        assert!(String::from_utf8_lossy(&out.stderr).contains("\\u{001b}"));
        assert!(!out.stdout.contains(&0x1b));
    }
}

#[test]
fn checkout_invalid_symlink_preserves_checkout() {
    for target in [
        &b"bad\0target"[..],
        &b"bad\xfftarget"[..],
        &vec![b'x'; 4096][..],
    ] {
        let dir = setup(|p| {
            let id = git_ok(p, &["hash-object", "-w", "--stdin"], Some(target));
            tree(p, &[entry("120000", "new", &id)])
        });
        let p = dir.path();
        let head = fs::read(p.join(".git/HEAD")).unwrap();
        let index = fs::read(p.join(".git/index")).unwrap();
        assert!(!checkout_evil(p).ok);
        assert_eq!(fs::read(p.join("a")).unwrap(), b"a");
        assert_eq!(fs::read(p.join(".git/HEAD")).unwrap(), head);
        assert_eq!(fs::read(p.join(".git/index")).unwrap(), index);
    }
}

#[test]
fn checkout_duplicate_leaves_preserves_checkout() {
    let dir = setup(|p| {
        let id = blob(p, "data");
        tree(
            p,
            &[entry("100644", "new", &id), entry("100644", "new", &id)],
        )
    });
    assert!(!checkout_evil(dir.path()).ok);
    assert_eq!(fs::read(dir.path().join("a")).unwrap(), b"a");
}

#[test]
fn diff_shared_errors_escape_tree_and_parent_names() {
    let name = "bad\x1bname";
    let dir = setup(|p| {
        let id = git_ok(p, &["rev-parse", "HEAD"], None);
        tree(p, &[entry("160000", name, &id)])
    });
    let p = dir.path();
    let out = run(p, env!("CARGO_BIN_EXE_hgit"), &["diff", "evil"]);
    assert!(!out.status.success());
    assert!(!out.stderr.contains(&0x1b));
    assert!(String::from_utf8_lossy(&out.stderr).contains("\\u{001b}"));

    fs::create_dir(p.join(name)).unwrap();
    fs::write(p.join(name).join("file"), "x").unwrap();
    git_ok(p, &["add", &format!("{name}/file")], None);
    fs::remove_dir_all(p.join(name)).unwrap();
    std::os::unix::fs::symlink("elsewhere", p.join(name)).unwrap();
    for args in [&["diff"][..], &["diff", "HEAD"][..]] {
        let out = run(p, env!("CARGO_BIN_EXE_hgit"), args);
        assert!(!out.status.success());
        assert!(!out.stderr.contains(&0x1b));
        assert!(String::from_utf8_lossy(&out.stderr).contains("\\u{001b}"));
    }
}
