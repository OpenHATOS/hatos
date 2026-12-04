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
    let (code, _, err) = run(&["probe", "--image", "build/does-not-exist.img"]);
    assert_eq!(code, Some(1));
    assert!(err.starts_with("hatos-image: "), "{err}");
}
