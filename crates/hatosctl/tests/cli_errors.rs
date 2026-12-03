//! Verify the binary reports command-line errors to its caller.
use std::process::Command;

#[test]
fn invalid_command_exits_unsuccessfully_with_diagnostic() {
    let output = Command::new(env!("CARGO_BIN_EXE_hatosctl"))
        .arg("not-a-command")
        .output()
        .unwrap();
    assert!(!output.status.success());
    assert_eq!(output.stdout, []);
    assert!(String::from_utf8_lossy(&output.stderr).contains("hatosctl:"));
}
