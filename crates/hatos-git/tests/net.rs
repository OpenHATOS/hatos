use http_server::test_env::IsolatedCommand;

#[test]
fn remotes_are_configured_without_disclosing_unsupported_urls() {
    let temp = tempfile::tempdir().unwrap();
    let run = |args: &[&str]| {
        std::process::Command::new("timeout")
            .args(["20s", env!("CARGO_BIN_EXE_hgit")])
            .current_dir(temp.path())
            .isolated_env()
            .env("PATH", "/usr/bin:/bin")
            .env("HOME", temp.path())
            .env("XDG_CONFIG_HOME", temp.path())
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .args(args)
            .output()
            .unwrap()
    };
    assert!(run(&["init"]).status.success());
    assert!(
        run(&["remote", "add", "origin", "https://example.org/repo.git"])
            .status
            .success()
    );
    let output = run(&["remote", "-v"]);
    assert!(output.status.success());
    assert_eq!(
        String::from_utf8(output.stdout).unwrap(),
        "origin\thttps://example.org/repo.git (fetch)\norigin\thttps://example.org/repo.git (push)\n"
    );
    assert!(
        !run(&["remote", "add", "origin", "https://example.org/other"])
            .status
            .success()
    );
    assert!(
        !run(&[
            "remote",
            "add",
            "secret",
            "https://user:password@example.org/r"
        ])
        .status
        .success()
    );
}

#[test]
fn secret_urls_are_refused_or_hidden() {
    let temp = tempfile::tempdir().unwrap();
    let hgit = |args: &[&str]| {
        std::process::Command::new("timeout")
            .args(["20s", env!("CARGO_BIN_EXE_hgit")])
            .current_dir(temp.path())
            .isolated_env()
            .env("PATH", "/usr/bin:/bin")
            .env("HOME", temp.path())
            .env("XDG_CONFIG_HOME", temp.path())
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .args(args)
            .output()
            .unwrap()
    };
    assert!(hgit(&["init"]).status.success());
    for url in [
        "https://sentinel@example.org/r",
        "https://example.org/r?sentinel",
        "https://example.org/r#sentinel",
        "file:///sentinel",
    ] {
        let out = hgit(&["remote", "add", "bad", url]);
        assert!(!out.status.success());
        assert!(!String::from_utf8_lossy(&out.stderr).contains("sentinel"));
    }
    assert!(
        std::process::Command::new("timeout")
            .args(["20s", "git"])
            .current_dir(temp.path())
            .isolated_env()
            .env("PATH", "/usr/bin:/bin")
            .env("HOME", temp.path())
            .env("XDG_CONFIG_HOME", temp.path())
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .args([
                "config",
                "remote.origin.url",
                "https://sentinel@example.org/r"
            ])
            .status()
            .unwrap()
            .success()
    );
    let out = hgit(&["remote", "-v"]);
    let text = String::from_utf8(out.stdout).unwrap();
    assert!(text.contains("<unsupported URL hidden>"));
    assert!(!text.contains("sentinel"));
    let named = hgit(&["fetch", "https://sentinel@example.org/repo"]);
    assert!(!named.status.success());
    assert!(!String::from_utf8_lossy(&named.stderr).contains("sentinel"));
    let out = hgit(&["fetch"]);
    assert!(!out.status.success());
    assert!(!String::from_utf8_lossy(&out.stderr).contains("sentinel"));
}

#[test]
fn empty_userinfo_is_rejected_before_normalization() {
    let temp = tempfile::tempdir().unwrap();
    let run = |args: &[&str]| {
        std::process::Command::new("timeout")
            .args(["20s", env!("CARGO_BIN_EXE_hgit")])
            .current_dir(temp.path())
            .isolated_env()
            .env("PATH", "/usr/bin:/bin")
            .env("HOME", temp.path())
            .env("XDG_CONFIG_HOME", temp.path())
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .isolated_env()
            .env("PATH", "/usr/bin:/bin")
            .env("HOME", temp.path())
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .args(args)
            .output()
            .unwrap()
    };
    assert!(run(&["init"]).status.success());
    for url in [
        "https://@example.invalid/r",
        "https://:@example.invalid/r",
        "https://user@example.invalid/r",
    ] {
        assert!(!run(&["remote", "add", "bad", url]).status.success());
        assert!(!run(&["clone", url, "clone"]).status.success());
        let config = format!(
            "[remote \"origin\"]\n url = {url}\n fetch = +refs/heads/*:refs/remotes/origin/*\n"
        );
        std::fs::write(temp.path().join(".git/config"), config).unwrap();
        assert!(
            String::from_utf8_lossy(&run(&["remote", "-v"]).stdout)
                .contains("<unsupported URL hidden>")
        );
        let out = run(&["fetch", "origin"]);
        assert!(!out.status.success());
        assert!(String::from_utf8_lossy(&out.stderr).contains("unsupported URL:"));
        let config = format!(
            "[remote \"origin\"]\n url = https://alias/r\n fetch = +refs/heads/*:refs/remotes/origin/*\n[url \"{url}\"]\n insteadOf = https://alias/\n"
        );
        std::fs::write(temp.path().join(".git/config"), config).unwrap();
        let out = run(&["fetch", "origin"]);
        assert!(!out.status.success());
        assert!(String::from_utf8_lossy(&out.stderr).contains("unsupported URL:"));
    }
}

#[test]
fn clean_rewrite_does_not_hide_original_empty_userinfo_from_policy() {
    let temp = tempfile::tempdir().unwrap();
    let run = |args: &[&str]| {
        std::process::Command::new("timeout")
            .args(["20s", env!("CARGO_BIN_EXE_hgit")])
            .current_dir(temp.path())
            .isolated_env()
            .env("PATH", "/usr/bin:/bin")
            .env("HOME", temp.path())
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .args(args)
            .output()
            .unwrap()
    };
    assert!(run(&["init"]).status.success());
    std::fs::write(temp.path().join(".git/config"), "[remote \"origin\"]\n url = https://@alias/r\n fetch = +refs/heads/*:refs/remotes/origin/*\n[url \"https://example.invalid/\"]\n insteadOf = https://alias/\n").unwrap();
    let listing = run(&["remote", "-v"]);
    assert!(listing.status.success());
    assert!(String::from_utf8_lossy(&listing.stdout).contains("<unsupported URL hidden>"));
    let fetch = run(&["fetch", "origin"]);
    assert!(!fetch.status.success());
    assert!(String::from_utf8_lossy(&fetch.stderr).contains("unsupported URL:"));
}

#[test]
fn invalid_rewrite_does_not_abort_other_remote_listing() {
    let temp = tempfile::tempdir().unwrap();
    let run = |args: &[&str]| {
        std::process::Command::new("timeout")
            .args(["20s", env!("CARGO_BIN_EXE_hgit")])
            .current_dir(temp.path())
            .isolated_env()
            .env("PATH", "/usr/bin:/bin")
            .env("HOME", temp.path())
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .args(args)
            .output()
            .unwrap()
    };
    assert!(run(&["init"]).status.success());
    std::fs::write(temp.path().join(".git/config"), "[remote \"bad\"]\n url = https://alias/r\n[remote \"good\"]\n url = https://example.invalid/good\n[url \"https://secret@[invalid/\"]\n insteadOf = https://alias/\n").unwrap();
    let listing = run(&["remote", "-v"]);
    assert!(listing.status.success());
    let text = String::from_utf8_lossy(&listing.stdout);
    assert!(text.contains("bad\t<unsupported URL hidden>"));
    assert!(text.contains("good\thttps://example.invalid/good"));
    assert!(!text.contains("secret"));
    assert!(!run(&["fetch", "bad"]).status.success());
}

#[test]
fn effective_fetch_url_obeys_resets_precedence_and_rewrites() {
    let temp = tempfile::tempdir().unwrap();
    let run = |args: &[&str]| {
        std::process::Command::new("timeout")
            .args(["20s", env!("CARGO_BIN_EXE_hgit")])
            .current_dir(temp.path())
            .isolated_env()
            .env("PATH", "/usr/bin:/bin")
            .env("HOME", temp.path())
            .env("XDG_CONFIG_HOME", temp.path())
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .args(args)
            .output()
            .unwrap()
    };
    assert!(run(&["init"]).status.success());
    let global = temp.path().join(".gitconfig");
    let local = temp.path().join(".git/config");
    std::fs::write(
        &global,
        "[remote \"origin\"]\n url = http://safe.invalid/global\n",
    )
    .unwrap();
    for bad in [
        "https://@example.invalid/r",
        "https://user@example.invalid/r",
        "https://example.invalid/r?q",
        "https://example.invalid/r#f",
    ] {
        std::fs::write(&local, format!("[remote \"origin\"]\n url =\n url = \"{bad}\"\n url = http://safe.invalid/second\n fetch = +refs/heads/*:refs/remotes/origin/*\n")).unwrap();
        let out = run(&["fetch", "origin"]);
        assert!(
            String::from_utf8_lossy(&out.stderr).contains("unsupported URL:"),
            "{bad}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        assert!(
            String::from_utf8_lossy(&run(&["remote", "-v"]).stdout)
                .contains("<unsupported URL hidden>")
        );
    }
    std::fs::write(
        &global,
        "[remote \"origin\"]\n url = https://user@example.invalid/r\n",
    )
    .unwrap();
    std::fs::write(&local, "[remote \"origin\"]\n url =\n url = http://safe.invalid/first\n url = https://user@example.invalid/second\n").unwrap();
    let out = run(&["remote", "-v"]);
    assert!(String::from_utf8_lossy(&out.stdout).contains("http://safe.invalid/first"));
    std::fs::write(&local, "[remote \"origin\"]\n url =\n url = https://alias/r\n[url \"https://example.invalid/new/\"]\n insteadOf = https://alias/\n").unwrap();
    let out = run(&["remote", "-v"]);
    assert!(String::from_utf8_lossy(&out.stdout).contains("https://example.invalid/new/r"));
}

#[test]
fn authentication_is_refused_without_running_helpers() {
    use std::io::{Read, Write};
    let temp = tempfile::tempdir().unwrap();
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let addr = listener.local_addr().unwrap();
    let worker = std::thread::spawn(move || {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        let mut stream = loop {
            match listener.accept() {
                Ok((stream, _)) => break stream,
                Err(error)
                    if error.kind() == std::io::ErrorKind::WouldBlock
                        && std::time::Instant::now() < deadline =>
                {
                    std::thread::sleep(std::time::Duration::from_millis(10));
                }
                Err(error) => panic!("accept failed or timed out: {error}"),
            }
        };
        stream
            .set_read_timeout(Some(std::time::Duration::from_secs(10)))
            .unwrap();
        stream
            .set_write_timeout(Some(std::time::Duration::from_secs(10)))
            .unwrap();
        let mut buf = [0; 2048];
        let _ = stream.read(&mut buf);
        stream.write_all(b"HTTP/1.1 401 Unauthorized\r\nWWW-Authenticate: Basic realm=private\r\nContent-Length: 0\r\nConnection: close\r\n\r\n").unwrap();
    });
    let git = |args: &[&str]| {
        std::process::Command::new("timeout")
            .args(["20s", "git"])
            .current_dir(temp.path())
            .isolated_env()
            .env("PATH", "/usr/bin:/bin")
            .env("HOME", temp.path())
            .env("XDG_CONFIG_HOME", temp.path())
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .args(args)
            .status()
            .unwrap()
    };
    assert!(git(&["init", "-q"]).success());
    assert!(git(&["remote", "add", "origin", &format!("http://{addr}/r.git")]).success());
    let marker = temp.path().join("helper-ran");
    assert!(
        git(&[
            "config",
            "credential.helper",
            &format!("!touch {}", marker.display())
        ])
        .success()
    );
    let out = std::process::Command::new("timeout")
        .args(["20s", env!("CARGO_BIN_EXE_hgit")])
        .current_dir(temp.path())
        .isolated_env()
        .env("PATH", "/usr/bin:/bin")
        .env("HOME", temp.path())
        .env("XDG_CONFIG_HOME", temp.path())
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .args(["fetch"])
        .output()
        .unwrap();
    worker.join().unwrap();
    assert!(!out.status.success());
    assert!(
        String::from_utf8_lossy(&out.stderr).contains("authentication required"),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(!marker.exists());
}

#[test]
fn unsupported_tls_configuration_is_refused_before_connecting() {
    let temp = tempfile::tempdir().unwrap();
    let git = |args: &[&str]| {
        std::process::Command::new("timeout")
            .args(["20s", "git"])
            .current_dir(temp.path())
            .isolated_env()
            .env("PATH", "/usr/bin:/bin")
            .env("HOME", temp.path())
            .env("XDG_CONFIG_HOME", temp.path())
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .args(args)
            .status()
            .unwrap()
    };
    assert!(git(&["init", "-q"]).success());
    assert!(git(&["remote", "add", "origin", "http://127.0.0.1:1/r.git"]).success());
    assert!(git(&["config", "http.sslVerify", "false"]).success());
    let run = || {
        std::process::Command::new("timeout")
            .args(["20s", env!("CARGO_BIN_EXE_hgit")])
            .current_dir(temp.path())
            .isolated_env()
            .env("PATH", "/usr/bin:/bin")
            .env("HOME", temp.path())
            .env("XDG_CONFIG_HOME", temp.path())
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .arg("fetch")
            .output()
            .unwrap()
    };
    let out = run();
    assert!(!out.status.success());
    assert!(String::from_utf8_lossy(&out.stderr).contains("disabling TLS verification"));
    assert!(git(&["config", "--unset", "http.sslVerify"]).success());
    assert!(git(&["config", "http.sslCAInfo", "/tmp/sentinel"]).success());
    let out = run();
    assert!(!out.status.success());
    assert!(String::from_utf8_lossy(&out.stderr).contains("custom CA files"));
}
mod http_server;

#[test]
fn clone_ignores_worktree_and_index_overrides() {
    use std::process::Command;
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    std::fs::write(
        root.join(".gitconfig"),
        "[user]\n name = Test\n email = test@example.org\n",
    )
    .unwrap();
    let git = |dir: &std::path::Path, args: &[&str]| {
        assert!(
            Command::new("timeout")
                .args(["20s", "git"])
                .current_dir(dir)
                .isolated_env()
                .env("PATH", "/usr/bin:/bin")
                .env("HOME", root)
                .env("GIT_CONFIG_NOSYSTEM", "1")
                .args(args)
                .status()
                .unwrap()
                .success()
        );
    };
    git(root, &["init", "-q", "--bare", "r.git"]);
    git(root, &["init", "-q", "source"]);
    let source = root.join("source");
    git(&source, &["config", "user.name", "Test"]);
    git(&source, &["config", "user.email", "test@example.org"]);
    std::fs::write(source.join("file"), "tracked").unwrap();
    git(&source, &["add", "file"]);
    git(&source, &["commit", "-qm", "test"]);
    git(&source, &["push", "-q", "../r.git", "HEAD:refs/heads/main"]);
    git(
        root,
        &["--git-dir=r.git", "symbolic-ref", "HEAD", "refs/heads/main"],
    );
    let outside = root.join("outside");
    std::fs::create_dir(&outside).unwrap();
    let index = root.join("outside-index");
    std::fs::write(&index, "sentinel").unwrap();
    let server = http_server::Server::new(root.to_owned());
    let output = Command::new("timeout")
        .args(["20s", env!("CARGO_BIN_EXE_hgit")])
        .current_dir(root)
        .isolated_env()
        .env("PATH", "/usr/bin:/bin")
        .env("HOME", root)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_WORK_TREE", &outside)
        .env("GIT_INDEX_FILE", &index)
        .args(["clone", &server.url, "clone"])
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(std::fs::read(root.join("clone/file")).unwrap(), b"tracked");
    assert!(std::fs::read_dir(outside).unwrap().next().is_none());
    assert_eq!(std::fs::read(index).unwrap(), b"sentinel");
}

#[test]
fn clone_refuses_shared_parent_without_sticky_bit() {
    use std::os::unix::fs::PermissionsExt;
    let tmp = tempfile::tempdir().unwrap();
    for mode in [0o770, 0o707] {
        std::fs::set_permissions(tmp.path(), std::fs::Permissions::from_mode(mode)).unwrap();
        let out = std::process::Command::new(env!("CARGO_BIN_EXE_hgit"))
            .current_dir(tmp.path())
            .isolated_env()
            .env("PATH", "/usr/bin:/bin")
            .env("HOME", tmp.path())
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .args(["clone", "http://127.0.0.1:1/repo", "dest"])
            .output()
            .unwrap();
        assert!(String::from_utf8_lossy(&out.stderr).contains(
            "clone parent directory is writable by group or others without the sticky bit"
        ));
        assert!(!tmp.path().join("dest").exists());
    }
    std::fs::set_permissions(tmp.path(), std::fs::Permissions::from_mode(0o1777)).unwrap();
    let out = std::process::Command::new(env!("CARGO_BIN_EXE_hgit"))
        .current_dir(tmp.path())
        .isolated_env()
        .env("PATH", "/usr/bin:/bin")
        .env("HOME", tmp.path())
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .args(["clone", "http://127.0.0.1:1/repo", "dest"])
        .output()
        .unwrap();
    assert!(!String::from_utf8_lossy(&out.stderr).contains("clone parent directory is writable"));
}

#[test]
fn fetch_works_without_a_configured_committer() {
    check_fetch_committer("", &[], "hgit <hgit@localhost>");
}

#[test]
fn fetch_preserves_configured_committers() {
    for (config, env, identity) in [
        (
            "[gitoxide \"committer\"]\n nameFallback = Configured Fallback\n emailFallback = fallback@example.org\n",
            &[][..],
            "Configured Fallback <fallback@example.org>",
        ),
        (
            "[user]\n name = Configured User\n email = user@example.org\n",
            &[][..],
            "Configured User <user@example.org>",
        ),
        (
            "[committer]\n name = Configured Committer\n email = committer@example.org\n",
            &[][..],
            "Configured Committer <committer@example.org>",
        ),
        (
            "",
            &[
                ("GIT_COMMITTER_NAME", "Environment Committer"),
                ("GIT_COMMITTER_EMAIL", "env@example.org"),
            ][..],
            "Environment Committer <env@example.org>",
        ),
    ] {
        check_fetch_committer(config, env, identity);
    }
}

fn check_fetch_committer(config: &str, env: &[(&str, &str)], identity: &str) {
    use std::process::Command;
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    // Isolate identity configuration from the host for each case.
    let home = root.join("home");
    std::fs::create_dir(&home).unwrap();
    std::fs::write(home.join(".gitconfig"), config).unwrap();
    let git = |dir: &std::path::Path, args: &[&str]| {
        let out = Command::new("timeout")
            .args(["20s", "git"])
            .current_dir(dir)
            .isolated_env()
            .env("PATH", "/usr/bin:/bin")
            .env("HOME", root)
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .args(args)
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8_lossy(&out.stdout).into_owned()
    };
    let hgit = |dir: &std::path::Path, args: &[&str]| {
        Command::new("timeout")
            .args(["20s", env!("CARGO_BIN_EXE_hgit")])
            .current_dir(dir)
            .isolated_env()
            .env("PATH", "/usr/bin:/bin")
            .env("HOME", &home)
            .env("XDG_CONFIG_HOME", &home)
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .envs(env.iter().copied())
            .args(args)
            .output()
            .unwrap()
    };
    git(root, &["init", "-q", "--bare", "r.git"]);
    git(root, &["init", "-q", "source"]);
    let source = root.join("source");
    git(&source, &["config", "user.name", "Test"]);
    git(&source, &["config", "user.email", "test@example.org"]);
    std::fs::write(source.join("file"), "one").unwrap();
    git(&source, &["add", "file"]);
    git(&source, &["commit", "-qm", "one"]);
    git(&source, &["push", "-q", "../r.git", "HEAD:refs/heads/main"]);
    git(
        root,
        &["--git-dir=r.git", "symbolic-ref", "HEAD", "refs/heads/main"],
    );
    let server = http_server::Server::new(root.to_owned());
    let cloned = hgit(root, &["clone", &server.url, "clone"]);
    assert!(
        cloned.status.success(),
        "{}",
        String::from_utf8_lossy(&cloned.stderr)
    );
    let clone_reflog = git(
        &root.join("clone"),
        &["reflog", "show", "--format=%gn <%ge> %gs", "origin/main"],
    );
    assert!(clone_reflog.contains(identity), "{clone_reflog}");
    std::fs::write(source.join("file"), "two").unwrap();
    git(&source, &["commit", "-qam", "two"]);
    git(&source, &["push", "-q", "../r.git", "HEAD:refs/heads/main"]);
    let fetched = hgit(&root.join("clone"), &["fetch"]);
    assert!(
        fetched.status.success(),
        "{}",
        String::from_utf8_lossy(&fetched.stderr)
    );
    let log = git(&root.join("clone"), &["log", "--format=%s", "origin/main"]);
    assert_eq!(log.lines().collect::<Vec<_>>(), ["two", "one"]);
    let reflog = git(
        &root.join("clone"),
        &["reflog", "show", "--format=%gn <%ge> %gs", "origin/main"],
    );
    assert!(
        reflog.contains(&format!("{identity} fetch from origin")),
        "{reflog}"
    );
}
