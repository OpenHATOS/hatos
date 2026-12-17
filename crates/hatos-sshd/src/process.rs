//! Per-channel child lifecycle and bounded asynchronous stream forwarding.
use crate::pty;
use hatos_russh::{
    Channel, ChannelId,
    server::{Handle, Msg},
};
use std::{
    io,
    path::Path,
    process::Stdio,
    sync::{
        OnceLock,
        atomic::{AtomicU32, Ordering},
    },
    time::Duration,
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    task::JoinSet,
};

fn shell_command(shell: &Path, command: Option<String>, has_pty: bool) -> tokio::process::Command {
    let mut child_command = tokio::process::Command::new(shell);
    let uid = hatos_xdg::current_uid();
    let dirs = hatos_xdg::BaseDirs::resolve_guest(&hatos_xdg::default_guest_home(), uid, |key| {
        std::env::var_os(key)
    });
    child_command
        .kill_on_drop(true)
        .args(["--noprofile", "--norc", "--no-config"])
        .env_remove("HATOS_NOTIFY_SOCKET")
        .env("PATH", "/bin")
        .env("SHELL", "/bin/brush")
        .env("PS1", "hatos> ")
        .env("HISTFILE", "")
        .env("USER", "hatos")
        .current_dir("/");
    for (key, value) in dirs.env_pairs() {
        child_command.env(key, value);
    }
    if let Some(command) = command {
        child_command.arg("-c").arg(command);
    } else if has_pty {
        child_command.arg("--input-backend=vt");
    }
    child_command
}

#[allow(
    clippy::too_many_lines,
    reason = "PTY and pipe forwarding share one child lifecycle"
)]
pub async fn run(
    channel: Channel<Msg>,
    handle: Handle,
    command: Option<String>,
    terminal: Option<(pty::Master, std::fs::File, String)>,
    shell: &Path,
) -> io::Result<()> {
    static TELEMETRY: OnceLock<hatos_otel::Telemetry> = OnceLock::new();
    static NEXT: AtomicU32 = AtomicU32::new(1);
    let telemetry = TELEMETRY.get_or_init(|| hatos_otel::Telemetry::init_from_proc("hatos-sshd"));
    let serial = NEXT.fetch_add(1, Ordering::Relaxed);
    let start = hatos_otel::monotonic_ns();
    let is_pty = terminal.is_some();
    log_child(telemetry, serial, "start", i64::from(is_pty));
    let id = channel.id();
    let mut child_command = shell_command(shell, command, terminal.is_some());
    // Keep the channel open until finish sends the exit status after output drains.
    let (mut ssh_input, ssh_output) = channel.split();
    let mut ssh_write = ssh_output.make_writer();
    let mut tasks = JoinSet::new();
    let mut child;
    let spawned;
    let outputs;
    if let Some((master, slave, term)) = terminal {
        child_command
            .env("TERM", term)
            .stdin(Stdio::from(slave.try_clone()?))
            .stdout(Stdio::from(slave.try_clone()?))
            .stderr(Stdio::from(slave));
        pty::new_session(&mut child_command, true);
        child = child_command.spawn()?;
        spawned = hatos_otel::monotonic_ns();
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
        spawned = hatos_otel::monotonic_ns();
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
    log_child(telemetry, serial, "spawned", 0);
    let (status, retried) = wait_for_child(&mut child).await?;
    let exited = hatos_otel::monotonic_ns();
    if retried {
        log_child(telemetry, serial, "reaped_retry", 0);
    }
    log_child(
        telemetry,
        serial,
        "exit",
        i64::from(status.code().unwrap_or(255)),
    );
    drain_outputs(&mut tasks, outputs).await;
    tasks.abort_all();
    finish(
        &handle,
        id,
        u32::try_from(status.code().unwrap_or(255)).unwrap_or(255),
    )
    .await;
    if telemetry.is_enabled() {
        record_channel(
            telemetry,
            serial,
            is_pty,
            status.code().unwrap_or(255),
            [start, spawned, exited, hatos_otel::monotonic_ns()],
        );
    }
    Ok(())
}

// A missed SIGCHLD can leave Tokio's process waiter asleep after the child is
// already waitable. Periodically check the child as a bounded fallback while
// retaining the normal notification-driven fast path.
async fn wait_for_child(
    child: &mut tokio::process::Child,
) -> io::Result<(std::process::ExitStatus, bool)> {
    wait_for_child_with_notifications(child, true).await
}

async fn wait_for_child_with_notifications(
    child: &mut tokio::process::Child,
    notifications: bool,
) -> io::Result<(std::process::ExitStatus, bool)> {
    loop {
        tokio::select! {
            biased;
            () = tokio::time::sleep(Duration::from_millis(100)) => {}
            status = child.wait(), if notifications => return status.map(|status| (status, false)),
        }
        if let Some(status) = child.try_wait()? {
            return Ok((status, true));
        }
    }
}

fn record_channel(
    telemetry: &hatos_otel::Telemetry,
    serial: u32,
    is_pty: bool,
    status: i32,
    times: [u64; 4],
) {
    let [start, spawned, exited, ended] = times;
    let attrs = [
        ("ssh.channel_id", i64::from(serial)),
        ("ssh.pty", i64::from(is_pty)),
        ("process.exit_code", i64::from(status)),
    ];
    for (name, root, from, to) in [
        ("ssh.channel", true, start, ended),
        ("ssh.spawn", false, start, spawned),
        ("ssh.child", false, spawned, exited),
        ("ssh.drain", false, exited, ended),
    ] {
        telemetry.span(name, hatos_otel::Flow::Key, serial, root, from, to, &attrs);
    }
    let kind = if is_pty { "pty" } else { "exec" };
    telemetry.latency_ms(
        "hatos.ssh.spawn",
        kind,
        Duration::from_nanos(spawned.saturating_sub(start)).as_secs_f64() * 1000.0,
    );
    telemetry.latency_ms(
        "hatos.ssh.channel",
        kind,
        Duration::from_nanos(ended.saturating_sub(start)).as_secs_f64() * 1000.0,
    );
}

fn log_child(telemetry: &hatos_otel::Telemetry, serial: u32, stage: &str, value: i64) {
    if telemetry.is_enabled() {
        eprintln!("ssh child {stage} id={serial} value={value}");
    }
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

    #[tokio::test(flavor = "current_thread")]
    async fn child_wait_recovers_without_notification() {
        let mut child = tokio::process::Command::new("/bin/sh")
            .args(["-c", "sleep 0.2; exit 42"])
            .spawn()
            .unwrap();
        let (status, retried) = tokio::time::timeout(
            std::time::Duration::from_secs(5),
            super::wait_for_child_with_notifications(&mut child, false),
        )
        .await
        .expect("child was not reaped without notification")
        .unwrap();
        assert_eq!(status.code(), Some(42));
        assert!(retried);
    }

    #[test]
    fn channel_telemetry_records_the_stages_and_metrics() {
        use opentelemetry_sdk::{
            metrics::{InMemoryMetricExporter, PeriodicReader, SdkMeterProvider},
            trace::{InMemorySpanExporter, SdkTracerProvider},
        };
        let spans = InMemorySpanExporter::default();
        let metrics = InMemoryMetricExporter::default();
        let tracer = SdkTracerProvider::builder()
            .with_id_generator(hatos_otel::Telemetry::id_generator())
            .with_simple_exporter(spans.clone())
            .build();
        let meter = SdkMeterProvider::builder()
            .with_reader(PeriodicReader::builder(metrics.clone()).build())
            .build();
        let telemetry = hatos_otel::Telemetry::from_providers(tracer, meter.clone(), [3; 16]);
        super::log_child(&telemetry, 7, "start", 0);
        super::log_child(&telemetry, 7, "spawned", 0);
        super::log_child(&telemetry, 7, "exit", 0);
        super::log_child(&hatos_otel::Telemetry::disabled(), 9, "start", 0);
        let start = hatos_otel::monotonic_ns();
        super::record_channel(
            &telemetry,
            7,
            false,
            0,
            [
                start,
                start + 1_000_000,
                start + 3_000_000,
                start + 4_000_000,
            ],
        );
        super::record_channel(
            &telemetry,
            8,
            true,
            1,
            [
                start,
                start + 2_000_000,
                start + 5_000_000,
                start + 7_000_000,
            ],
        );
        let finished = spans.get_finished_spans().unwrap();
        assert_eq!(finished.len(), 8);
        for name in ["ssh.channel", "ssh.spawn", "ssh.child", "ssh.drain"] {
            assert_eq!(finished.iter().filter(|span| span.name == name).count(), 2);
        }
        meter.force_flush().unwrap();
        let finished = metrics.get_finished_metrics().unwrap();
        let names: Vec<_> = finished
            .iter()
            .flat_map(opentelemetry_sdk::metrics::data::ResourceMetrics::scope_metrics)
            .flat_map(opentelemetry_sdk::metrics::data::ScopeMetrics::metrics)
            .map(opentelemetry_sdk::metrics::data::Metric::name)
            .collect();
        assert!(names.contains(&"hatos.ssh.spawn"));
        assert!(names.contains(&"hatos.ssh.channel"));
    }

    mod positive {
        use super::*;
        #[test]
        fn exec_command_is_one_argument_to_dash_c() {
            let cmd = shell_command(Path::new("/test/shell"), Some("echo hello".into()), false);
            assert_eq!(cmd.as_std().get_program(), "/test/shell");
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
            assert!(env.contains(&("PATH".as_ref(), Some("/bin".as_ref()))));
            let home = if Path::new("/root").is_dir() {
                "/root"
            } else {
                "/"
            };
            assert!(env.contains(&("HOME".as_ref(), Some(home.as_ref()))));
            assert!(env.contains(&("USER".as_ref(), Some("hatos".as_ref()))));
            assert!(env.contains(&("HISTFILE".as_ref(), Some("".as_ref()))));
            for key in [
                "XDG_RUNTIME_DIR",
                "XDG_CONFIG_HOME",
                "XDG_DATA_HOME",
                "XDG_STATE_HOME",
                "XDG_CACHE_HOME",
                "XDG_CONFIG_DIRS",
                "XDG_DATA_DIRS",
            ] {
                assert!(
                    env.iter().any(|(k, v)| *k == key && v.is_some()),
                    "missing {key} in SSH shell environment"
                );
            }
            assert_eq!(plain.as_std().get_current_dir(), Some(Path::new("/")));
        }
    }
    mod negative {
        use super::*;
        #[test]
        fn hostile_command_text_is_never_split_or_expanded() {
            let hostile = shell_command(
                Path::new("/bin/brush"),
                Some("$(reboot); rm -rf /".into()),
                false,
            );
            assert_eq!(
                hostile.as_std().get_args().collect::<Vec<_>>(),
                [
                    "--noprofile",
                    "--norc",
                    "--no-config",
                    "-c",
                    "$(reboot); rm -rf /"
                ]
            );
            let leading = shell_command(Path::new("/bin/brush"), Some("-leading".into()), false);
            assert_eq!(
                leading.as_std().get_args().collect::<Vec<_>>(),
                ["--noprofile", "--norc", "--no-config", "-c", "-leading"]
            );
            let long = "x".repeat(4096);
            let command = shell_command(Path::new("/bin/brush"), Some(long.clone()), false);
            assert_eq!(
                command.as_std().get_args().collect::<Vec<_>>(),
                ["--noprofile", "--norc", "--no-config", "-c", long.as_str()]
            );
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
