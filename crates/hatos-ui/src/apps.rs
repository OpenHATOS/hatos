//! Application roles and launcher control; display transport remains in the backend.
use crate::{App, AppEntry};
use slint::ComponentHandle;
use std::{fs, io, os::unix::net::UnixDatagram, rc::Rc};

pub fn request(id: &str) -> io::Result<()> {
    if id != "launcher" && hatos_apps::find(id).is_none() {
        return Err(io::Error::other("unknown app"));
    }
    UnixDatagram::unbound()?.send_to(id.as_bytes(), "/run/hatos/launch")?;
    Ok(())
}
pub fn entries() -> slint::ModelRc<AppEntry> {
    let running = fs::read_to_string("/run/hatos/running").unwrap_or_default();
    let values: Vec<_> = hatos_apps::APPS
        .iter()
        .map(|app| {
            let pid = running.lines().find_map(|line| {
                let (id, pid) = line.split_once(' ')?;
                (id == app.id).then_some(pid)
            });
            AppEntry {
                id: app.id.into(),
                name: app.name.into(),
                description: app.description.into(),
                running: pid.is_some(),
                pid: pid.unwrap_or_default().into(),
            }
        })
        .collect();
    Rc::new(slint::VecModel::from(values)).into()
}
fn directory(path: &str) -> String {
    match fs::read_dir(path) {
        Ok(entries) => {
            let mut paths: Vec<_> = entries
                .flatten()
                .map(|entry| entry.path().display().to_string())
                .collect();
            paths.sort();
            format!(
                "{}\n\n{}",
                path,
                paths.into_iter().take(16).collect::<Vec<_>>().join("\n")
            )
        }
        Err(error) => format!("{path}: {error}"),
    }
}
pub fn install(app: &App, role: &str) {
    app.set_mode(role.into());
    app.set_app_title(
        hatos_apps::find(role)
            .map_or("Applications", |a| a.name)
            .into(),
    );
    app.set_session_pid(std::process::id().to_string().into());
    app.set_entries(entries());
    let weak = app.as_weak();
    app.on_launch(move |id| {
        if let Some(app) = weak.upgrade() {
            match request(&id) {
                Ok(()) => app.set_launch_status(format!("Opening {id}...").into()),
                Err(e) => app.set_launch_status(e.to_string().into()),
            }
        }
    });
    app.on_home(|| {
        if let Err(e) = request("launcher") {
            eprintln!("launcher: {e}");
        }
    });
    let weak = app.as_weak();
    app.on_browse(move |path| {
        if let Some(app) = weak.upgrade() {
            app.set_details(directory(&path).into());
        }
    });
    if role == "files" {
        app.set_details(directory("/").into());
    }
    if role == "monitor" {
        app.set_details("Guest readings refresh once a second.\n\nTemperature is QEMU-emulated.\nCPU and RAM are guest resources.\n/run is a 64 MiB RAM-backed filesystem.\n\nOther apps keep running while you return to the launcher.".into());
    }
    if role == "about" {
        app.set_details(format!("HATOS\n\nRust userspace from PID 1\nCustom Wayland compositor and Slint apps\nOne running instance per application\n\nKernel: {}\nGuest files and notes are temporary.\n\nUse Super to return without closing an app.", fs::read_to_string("/proc/version").unwrap_or_default()).into());
    }
}
pub fn update(app: &App, role: &str) {
    if role == "launcher" {
        let snapshot = fs::read_to_string("/run/hatos/running").unwrap_or_default();
        if app.get_running_snapshot().as_str() != snapshot {
            app.set_entries(entries());
            app.set_running_snapshot(snapshot.into());
        }
        let count = fs::read_to_string("/run/hatos/running")
            .unwrap_or_default()
            .lines()
            .filter(|line| !line.starts_with("launcher "))
            .count();
        app.set_launch_status(
            format!("6 applications / {count} running. Click to launch or resume.").into(),
        );
    }
    if role == "clock" {
        let seconds = fs::read_to_string("/proc/uptime")
            .ok()
            .and_then(|s| {
                s.split_whitespace()
                    .next()
                    .and_then(|s| s.split('.').next())
                    .and_then(|s| s.parse::<u64>().ok())
            })
            .unwrap_or_default();
        app.set_big_value(
            format!(
                "{:02}:{:02}:{:02}",
                seconds / 3600,
                seconds / 60 % 60,
                seconds % 60
            )
            .into(),
        );
    }
}
