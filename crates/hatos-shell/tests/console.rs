use std::{
    io::Write,
    process::{Command, Stdio},
};

#[test]
fn commands_survive_errors_and_exit_on_host() -> Result<(), Box<dyn std::error::Error>> {
    let mut child = Command::new(env!("CARGO_BIN_EXE_hatos-shell"))
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()?;
    let mut input = child.stdin.take().ok_or("missing stdin")?;
    input.write_all(b"help\necho hello from rust\ncat\nreboot\nexit\n")?;
    drop(input);
    let output = child.wait_with_output()?;
    assert!(output.status.success());
    let stdout = String::from_utf8(output.stdout)?;
    let stderr = String::from_utf8(output.stderr)?;
    assert!(stdout.contains("hello from rust"));
    assert!(stdout.contains("cpuinfo"));
    assert!(stderr.contains("usage: cat PATH"));
    assert!(stderr.contains("Only available when running as guest PID 1"));
    Ok(())
}

#[test]
fn graphical_command_mode_returns_output_without_a_prompt() -> Result<(), Box<dyn std::error::Error>>
{
    let output = Command::new(env!("CARGO_BIN_EXE_hatos-shell"))
        .args(["--command", "echo graphical-command-ok"])
        .output()?;
    assert!(output.status.success());
    assert_eq!(String::from_utf8(output.stdout)?, "graphical-command-ok\n");
    Ok(())
}

#[test]
fn command_errors_return_failure_for_remote_callers() -> Result<(), Box<dyn std::error::Error>> {
    let output = Command::new(env!("CARGO_BIN_EXE_hatos-shell"))
        .args(["--command", "cat /proc/self/hatos-missing-file"])
        .output()?;
    assert!(!output.status.success());
    assert_ne!(output.stderr, [] as [u8; 0]);
    Ok(())
}
