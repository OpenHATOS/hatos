//! One signed system-slot trial per boot, with manual restart and local confirmation.
use super::{Error, Host, Live, Slot, VerifyingKey, network, update};
use hatos_release::{
    bootenv::BootEnv,
    state::{Trial, View},
};
use std::{
    fs,
    io::{self, Write},
    os::unix::net::UnixStream,
    path::Path,
    thread,
    time::Duration,
};

pub(super) fn running(cmdline: &str) -> Result<Slot, Error> {
    let mut slots = cmdline
        .split_whitespace()
        .filter_map(|arg| arg.strip_prefix("hatos.nvme-slot="));
    match (slots.next().and_then(Slot::parse), slots.next()) {
        (Some(slot), None) => Ok(slot),
        _ => Err(Error::Refused("expected one installed NVMe slot".into())),
    }
}

fn greeter_ready(dir: &Path) -> io::Result<bool> {
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        if entry
            .file_name()
            .to_str()
            .and_then(|s| s.strip_prefix("wayland-"))
            .is_some_and(|s| s.parse::<u32>().is_ok())
            && UnixStream::connect(entry.path()).is_ok()
        {
            return Ok(true);
        }
    }
    Ok(false)
}

pub(super) fn unready_units() -> Result<Vec<String>, Error> {
    for _ in 0..240 {
        match greeter_ready(Path::new("/run/cosmic-greeter")) {
            Ok(true) if Path::new("/home/cosmic").is_dir() => {
                // Direct invocations do not inherit the service dependency.
                return Ok(if Path::new("/run/network.ready").is_file() {
                    Vec::new()
                } else {
                    vec!["network.service".into()]
                });
            }
            Err(e) if e.kind() != io::ErrorKind::NotFound => return Err(e.into()),
            _ => thread::sleep(Duration::from_secs(1)),
        }
    }
    Ok(vec!["cosmic-probe.service".into()])
}

#[derive(Clone, Copy)]
pub(super) enum Source {
    Bench,
    Release,
}

fn apply(host: &mut Live<'_>, out: &mut impl Write, source: Source) -> Result<String, Error> {
    let running = host.running_slot()?;
    let boot = BootEnv::load(&mut *host.open_bootenv()?)?;
    match View::read(&boot.env, running).trial_state() {
        Trial::Running(_) => {
            let slot = update::confirm(host)?;
            return Ok(format!("confirmed slot {slot}"));
        }
        Trial::Pending(slot) => return Ok(format!("trial of slot {slot} already armed")),
        Trial::Failed(slot) => writeln!(out, "HATOS update: rolled back from {slot} to {running}")?,
        Trial::None => (),
    }
    let key = host.paths.trusted_key()?;
    writeln!(
        out,
        "HATOS update: fetching signed release on slot {running}"
    )?;
    out.flush()?;
    let download = match source {
        Source::Bench => bench_download(host, &key),
        Source::Release => network::Repository::public().stage_nvme(host, &key, out),
    };
    let staged = match download {
        Err(Error::NotNewer) => return Ok("no newer NVMe release".into()),
        other => other?,
    };
    let trial = update::arm_trial(host, &staged)?;
    Ok(format!(
        "verified generation {}; trial slot {trial} on next boot",
        staged.manifest.generation
    ))
}

fn bench_download(host: &mut Live<'_>, key: &VerifyingKey) -> Result<update::Staged, Error> {
    let url = fs::read_to_string(host.paths.trusted_key.with_file_name("bench-url"))?;
    let agent: ureq::Agent = ureq::Agent::config_builder()
        .max_redirects(0)
        .proxy(None)
        .timeout_global(Some(Duration::from_mins(30)))
        .timeout_connect(Some(Duration::from_secs(15)))
        .build()
        .into();
    let mut reply = agent.get(url.trim()).call().map_err(io::Error::other)?;
    if reply.status() != ureq::http::StatusCode::OK {
        return Err(Error::Refused(format!(
            "unexpected HTTP status {}",
            reply.status()
        )));
    }
    update::stage(host, key, reply.body_mut().as_reader())
}

pub(super) fn run(
    host: &mut Live<'_>,
    out: &mut impl Write,
    report: &Path,
    source: Source,
) -> Result<(), Error> {
    let status = update::status(host)?;
    fs::write(report, format!("{status}\nChecking for updates\n"))?;
    writeln!(out, "{status}")?;
    let result = apply(host, out, source);
    let text = result.as_deref().unwrap_or("update failed; see console");
    fs::write(report, format!("{}\n{text}\n", update::status(host)?))?;
    writeln!(out, "HATOS update: {}", result?)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::net::UnixListener;

    #[test]
    fn refuse_ambiguous_or_non_native_boot_sources() {
        assert_eq!(running("quiet hatos.nvme-slot=b\n").unwrap(), Slot::B);
        for line in [
            "hatos.root=LABEL=hatos-root-a",
            "hatos.nvme-slot=a hatos.nvme-slot=b",
            "hatos.nvme-slot=c",
        ] {
            assert!(running(line).is_err());
        }
    }

    #[test]
    fn greeter_needs_a_live_compositor_not_a_stale_socket_or_lock() {
        let dir = tempfile::tempdir().unwrap();
        let _lock = UnixListener::bind(dir.path().join("wayland-1.lock")).unwrap();
        assert!(!greeter_ready(dir.path()).unwrap());
        let live = UnixListener::bind(dir.path().join("wayland-1")).unwrap();
        assert!(greeter_ready(dir.path()).unwrap());
        drop(live);
        assert!(!greeter_ready(dir.path()).unwrap());
    }
}
