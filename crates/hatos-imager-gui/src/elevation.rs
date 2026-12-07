//! Privilege-separated helper invocation (`pkexec`, `sudo`, `run0`, `doas`, or direct).

use std::{
    io::{BufRead, BufReader, Write},
    path::Path,
    process::{Command, Stdio},
};

use hatos_imager_core::{
    ImagerError, Result,
    helper::{HelperEvent, HelperRequest, decode_event_line},
};

/// Privilege escalation mechanism for invoking `hatos-imager internal-write-helper`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ElevationMethod {
    /// Run the helper directly without privilege escalation (used for `local-image` targets).
    Direct,
    /// Graphical Polkit prompt on Linux desktops (`pkexec`).
    Pkexec,
    /// Standard `sudo` escalation.
    Sudo,
    /// Systemd `run0` escalation.
    Run0,
    /// OpenBSD/Linux `doas` escalation.
    Doas,
}

impl ElevationMethod {
    /// Build the command `(program, args)` that launches `helper_bin` in
    /// `internal-write-helper` mode under this elevation method.
    #[must_use]
    pub fn build_command(self, helper_bin: &Path) -> (String, Vec<String>) {
        let bin = helper_bin.display().to_string();
        match self {
            Self::Direct => (bin, vec!["internal-write-helper".into()]),
            Self::Pkexec => ("pkexec".into(), vec![bin, "internal-write-helper".into()]),
            Self::Sudo => ("sudo".into(), vec![bin, "internal-write-helper".into()]),
            Self::Run0 => ("run0".into(), vec![bin, "internal-write-helper".into()]),
            Self::Doas => ("doas".into(), vec![bin, "internal-write-helper".into()]),
        }
    }
}

/// Spawn `helper_bin internal-write-helper` using `method`, send `request` as
/// JSON over stdin, and stream every decoded [`HelperEvent`] to `on_event`.
///
/// # Errors
/// Returns an error if spawning the helper fails, stdin/stdout I/O fails, or
/// the helper exits with a non-zero status.
pub fn run_write_helper(
    method: ElevationMethod,
    helper_bin: &Path,
    request: &HelperRequest,
    mut on_event: impl FnMut(HelperEvent),
) -> Result<()> {
    let (program, args) = method.build_command(helper_bin);
    let mut child = Command::new(&program)
        .args(&args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()?;

    {
        let mut stdin = child
            .stdin
            .take()
            .ok_or_else(|| ImagerError::InvalidInput("failed to open helper stdin".into()))?;
        let payload = serde_json::to_string(request).map_err(|err| {
            ImagerError::InvalidInput(format!("failed to encode helper request: {err}"))
        })?;
        stdin.write_all(payload.as_bytes())?;
        stdin.flush()?;
    }

    let stdout = child
        .stdout
        .take()
        .ok_or_else(|| ImagerError::InvalidInput("failed to open helper stdout".into()))?;
    for line in BufReader::new(stdout).lines() {
        let line = line?;
        if line.trim().is_empty() {
            continue;
        }
        let event = decode_event_line(&line)?;
        on_event(event);
    }

    let status = child.wait()?;
    if !status.success() {
        return Err(ImagerError::InvalidInput(format!(
            "write helper exited with status {status}"
        )));
    }
    Ok(())
}
