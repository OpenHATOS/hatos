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
    let named = hgit(&["fetch", "https://sentinel@example.org/repo"]);
    assert!(!named.status.success());
    assert!(!String::from_utf8_lossy(&named.stderr).contains("sentinel"));
    let out = hgit(&["fetch"]);
    assert!(!out.status.success());
    assert!(!String::from_utf8_lossy(&out.stderr).contains("sentinel"));
}

#[test]
fn authentication_is_refused_without_running_helpers() {
    use std::io::{Read, Write};
    let temp = tempfile::tempdir().unwrap();
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let worker = std::thread::spawn(move || {
        let (mut stream, _) = listener.accept().unwrap();
        stream
            .set_read_timeout(Some(std::time::Duration::from_secs(10)))
            .unwrap();
        let mut buf = [0; 2048];
        let _ = stream.read(&mut buf);
        stream.write_all(b"HTTP/1.1 401 Unauthorized\r\nWWW-Authenticate: Basic realm=private\r\nContent-Length: 0\r\nConnection: close\r\n\r\n").unwrap();
    });
    let git = |args: &[&str]| {
        std::process::Command::new("git")
            .current_dir(temp.path())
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
    let out = std::process::Command::new(env!("CARGO_BIN_EXE_hgit"))
        .current_dir(temp.path())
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
        std::process::Command::new("git")
            .current_dir(temp.path())
            .args(args)
            .status()
            .unwrap()
    };
    assert!(git(&["init", "-q"]).success());
    assert!(git(&["remote", "add", "origin", "http://127.0.0.1:1/r.git"]).success());
    assert!(git(&["config", "http.sslVerify", "false"]).success());
    let run = || {
        std::process::Command::new(env!("CARGO_BIN_EXE_hgit"))
            .current_dir(temp.path())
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
