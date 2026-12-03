#[test]
fn remotes_are_configured_without_disclosing_unsupported_urls() {
    let temp = tempfile::tempdir().unwrap();
    let run = |args: &[&str]| {
        std::process::Command::new(env!("CARGO_BIN_EXE_hgit"))
            .current_dir(temp.path())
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
        std::process::Command::new(env!("CARGO_BIN_EXE_hgit"))
            .current_dir(temp.path())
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
        std::process::Command::new("git")
            .current_dir(temp.path())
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
    let out = hgit(&["fetch"]);
    assert!(!out.status.success());
    assert!(!String::from_utf8_lossy(&out.stderr).contains("sentinel"));
}
