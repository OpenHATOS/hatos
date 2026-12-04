//! The `hatos-image` executable: exit statuses and the one-line error format.

use std::process::Command;

fn run(args: &[&str]) -> (Option<i32>, String, String) {
    let out = Command::new(env!("CARGO_BIN_EXE_hatos-image"))
        .args(args)
        .output()
        .unwrap();
    (
        out.status.code(),
        String::from_utf8_lossy(&out.stdout).into_owned(),
        String::from_utf8_lossy(&out.stderr).into_owned(),
    )
}

#[test]
fn without_arguments_it_prints_usage_and_exits_2() {
    for args in [&[][..], &["--help"], &["-h"]] {
        let (code, out, _) = run(args);
        assert_eq!(code, Some(2));
        assert!(
            out.contains("hatos-image build") && out.contains("corrupt-for-test"),
            "{out}"
        );
    }
}

#[test]
fn an_unknown_command_exits_1_with_the_usage() {
    let (code, out, err) = run(&["frobnicate"]);
    assert_eq!(code, Some(1));
    assert_eq!(out, "");
    assert!(
        err.starts_with("hatos-image: unknown command \"frobnicate\""),
        "{err}"
    );
}

#[test]
fn a_command_error_names_the_problem() {
    // A fresh directory, so the image is certainly absent.
    let base = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../build/fixtures");
    std::fs::create_dir_all(&base).unwrap();
    let dir = tempfile::tempdir_in(base).unwrap();
    let absent = dir.path().join("absent.img");
    let (code, _, err) = run(&["probe", "--image", absent.to_str().unwrap()]);
    assert_eq!(code, Some(1));
    assert!(err.starts_with("hatos-image: "), "{err}");
    assert!(err.contains("No such file or directory"), "{err}");
}

#[test]
fn a_non_utf8_operand_is_an_error_not_a_panic() {
    use std::os::unix::ffi::OsStrExt;
    let out = Command::new(env!("CARGO_BIN_EXE_hatos-image"))
        .arg("probe")
        .arg("--image")
        .arg(std::ffi::OsStr::from_bytes(b"/nonexistent/\xff.img"))
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(1));
    assert!(
        String::from_utf8_lossy(&out.stderr).contains("No such file or directory"),
        "{out:?}"
    );
}
