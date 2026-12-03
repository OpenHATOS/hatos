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
