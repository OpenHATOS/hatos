//! Per-channel child lifecycle and bounded asynchronous stream forwarding.
use crate::pty;
use russh::{
    Channel, ChannelId,
    server::{Handle, Msg},
};
use std::{io, process::Stdio, time::Duration};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    task::JoinSet,
};

fn shell_command(
    shell: &std::path::Path,
    command: Option<String>,
    has_pty: bool,
) -> tokio::process::Command {
    let mut child_command = tokio::process::Command::new(shell);
    child_command
        .kill_on_drop(true)
        .args(["--noprofile", "--norc", "--no-config"])
        .env("PATH", "/bin")
        .env("SHELL", "/bin/brush")
        .env("PS1", "hatos> ")
        .env("HISTFILE", "")
        .env("HOME", "/")
        .env("USER", "hatos")
        .current_dir("/");
    if let Some(command) = command {
        child_command.arg("-c").arg(command);
    } else if has_pty {
        child_command.arg("--input-backend=vt");
    }
    child_command
}

pub async fn run(
    channel: Channel<Msg>,
    handle: Handle,
    command: Option<String>,
    terminal: Option<(pty::Master, std::fs::File, String)>,
) -> io::Result<()> {
    let id = channel.id();
    let mut child_command = shell_command(
        std::path::Path::new("/bin/brush"),
        command,
        terminal.is_some(),
    );
    // Keep the channel open until finish sends the exit status after output drains.
    let (mut ssh_input, ssh_output) = channel.split();
    let mut ssh_write = ssh_output.make_writer();
    let mut tasks = JoinSet::new();
    let mut child;
    let outputs;
    if let Some((master, slave, term)) = terminal {
        child_command
            .env("TERM", term)
            .stdin(Stdio::from(slave.try_clone()?))
            .stdout(Stdio::from(slave.try_clone()?))
            .stderr(Stdio::from(slave));
        pty::new_session(&mut child_command, true);
        child = child_command.spawn()?;
        drop(child_command);
        let mut input = master.clone();
        tasks.spawn(async move {
            let result = tokio::io::copy(&mut ssh_input.make_reader(), &mut input).await;
            let _ = input.write_all(&[4]).await;
            (false, result.map(|_| ()))
        });
        let mut output = master;
        tasks.spawn(async move {
            (
                true,
                tokio::io::copy(&mut output, &mut ssh_write)
                    .await
                    .map(|_| ()),
            )
        });
        outputs = 1;
    } else {
        pty::new_session(&mut child_command, false);
        child_command
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        child = child_command.spawn()?;
        let mut input = child
            .stdin
            .take()
            .ok_or_else(|| io::Error::other("missing child stdin"))?;
        let mut output = child
            .stdout
            .take()
            .ok_or_else(|| io::Error::other("missing child stdout"))?;
        let mut errors = child
            .stderr
            .take()
            .ok_or_else(|| io::Error::other("missing child stderr"))?;
        tasks.spawn(async move {
            (
                false,
                tokio::io::copy(&mut ssh_input.make_reader(), &mut input)
                    .await
                    .map(|_| ()),
            )
        });
        tasks.spawn(async move {
            (
                true,
                tokio::io::copy(&mut output, &mut ssh_write)
                    .await
                    .map(|_| ()),
            )
        });
        let errors_handle = handle.clone();
        tasks.spawn(async move {
            let result = async {
                let mut buffer = [0; 8192];
                loop {
                    let count = errors.read(&mut buffer).await?;
                    if count == 0 {
                        break;
                    }
                    errors_handle
                        .extended_data(id, 1, buffer[..count].to_vec())
                        .await
                        .map_err(|_| io::Error::other("SSH stderr channel closed"))?;
                }
                Ok(())
            }
            .await;
            (true, result)
        });
        outputs = 2;
    }
    let status = child.wait().await?;
    drain_outputs(&mut tasks, outputs).await;
    tasks.abort_all();
    finish(
        &handle,
        id,
        u32::try_from(status.code().unwrap_or(255)).unwrap_or(255),
    )
    .await;
    Ok(())
}
async fn drain_outputs(tasks: &mut JoinSet<(bool, io::Result<()>)>, outputs: usize) {
    let _ = tokio::time::timeout(Duration::from_secs(5), async {
        let mut remaining = outputs;
        while remaining > 0 {
            match tasks.join_next().await {
                Some(Ok((true, result))) => {
                    remaining -= 1;
                    result?;
                }
                Some(Ok((false, _))) => {}
                Some(Err(error)) => return Err(io::Error::other(error)),
                None => break,
            }
        }
        Ok::<(), io::Error>(())
    })
    .await;
}
pub async fn finish(handle: &Handle, id: ChannelId, status: u32) {
    let _ = handle.exit_status_request(id, status).await;
    let _ = handle.eof(id).await;
    let _ = handle.close(id).await;
}

#[cfg(test)]
mod tests {
    use super::shell_command;
    use std::path::Path;

    mod positive {
        use super::*;
        #[test]
        fn exec_command_is_one_argument_to_dash_c() {
            let cmd = shell_command(Path::new("/bin/brush"), Some("echo hello".into()), false);
            assert_eq!(
                cmd.as_std().get_args().collect::<Vec<_>>(),
                ["--noprofile", "--norc", "--no-config", "-c", "echo hello"]
            );
        }
        #[test]
        fn pty_shell_adds_input_backend_vt() {
            let cmd = shell_command(Path::new("/bin/brush"), None, true);
            assert_eq!(
                cmd.as_std().get_args().collect::<Vec<_>>(),
                ["--noprofile", "--norc", "--no-config", "--input-backend=vt"]
            );
            let plain = shell_command(Path::new("/bin/brush"), None, false);
            assert_eq!(
                plain.as_std().get_args().collect::<Vec<_>>(),
                ["--noprofile", "--norc", "--no-config"]
            );
            let env = plain.as_std().get_envs().collect::<Vec<_>>();
            for (key, value) in [
                ("PATH", "/bin"),
                ("HOME", "/"),
                ("USER", "hatos"),
                ("HISTFILE", ""),
            ] {
                assert!(env.contains(&(key.as_ref(), Some(value.as_ref()))));
            }
            assert_eq!(plain.as_std().get_current_dir(), Some(Path::new("/")));
        }
    }
    mod negative {
        use super::*;
        #[test]
        fn hostile_command_text_is_never_split_or_expanded() {
            let long = "x".repeat(4096);
            for command in ["$(reboot); rm -rf /", "-leading", long.as_str()] {
                let cmd = shell_command(Path::new("/bin/brush"), Some(command.into()), false);
                assert_eq!(
                    cmd.as_std().get_args().collect::<Vec<_>>(),
                    ["--noprofile", "--norc", "--no-config", "-c", command]
                );
            }
        }
    }
    mod robustness {
        use super::*;
        #[test]
        fn notify_socket_does_not_leak_into_shells() {
            let cmd = shell_command(Path::new("/bin/brush"), None, false);
            assert!(
                cmd.as_std()
                    .get_envs()
                    .any(|(key, value)| key == "HATOS_NOTIFY_SOCKET" && value.is_none())
            );
        }
    }
}
