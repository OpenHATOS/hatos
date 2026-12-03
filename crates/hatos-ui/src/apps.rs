//! Application roles and launcher control; display transport remains in the backend.
use crate::{App, AppEntry};
use slint::ComponentHandle;
use std::{collections::BTreeMap, fs, io, os::unix::net::UnixDatagram, path::Path, rc::Rc};

pub fn request(id: &str) -> io::Result<()> {
    request_to(Path::new("/run/hatos/launch"), id)
}
fn request_to(socket: &Path, id: &str) -> io::Result<()> {
    if id != "launcher" && hatos_apps::find(id).is_none() {
        return Err(io::Error::other("unknown app"));
    }
    UnixDatagram::unbound()?.send_to(id.as_bytes(), socket)?;
    Ok(())
}
fn parse_running(text: &str) -> BTreeMap<&str, &str> {
    let mut result = BTreeMap::new();
    for line in text.lines() {
        if let Some((id, pid)) = line.split_once(' ') {
            result.entry(id).or_insert(pid);
        }
    }
    result
}
fn launcher_status(running: &str, catalog: &[hatos_apps::AppSpec]) -> String {
    let catalog_len = catalog.len();
    let count = running
        .lines()
        .filter(|line| !line.starts_with("launcher "))
        .count();
    format!("{catalog_len} applications / {count} running. Click to launch or resume.")
}
fn parse_uptime(text: &str) -> Option<u64> {
    let token = text.split_whitespace().next()?;
    let (seconds, fraction) = token.split_once('.').unwrap_or((token, "0"));
    if seconds.is_empty()
        || fraction.is_empty()
        || !seconds.bytes().all(|b| b.is_ascii_digit())
        || !fraction.bytes().all(|b| b.is_ascii_digit())
    {
        return None;
    }
    seconds.parse().ok()
}
fn format_uptime(seconds: u64) -> String {
    format!(
        "{:02}:{:02}:{:02}",
        seconds / 3600,
        seconds / 60 % 60,
        seconds % 60
    )
}
fn uptime_display(text: Option<&str>) -> String {
    text.and_then(parse_uptime)
        .map_or_else(|| "--:--:--".to_owned(), format_uptime)
}
pub fn entries() -> slint::ModelRc<AppEntry> {
    let running = fs::read_to_string("/run/hatos/running").unwrap_or_default();
    let values: Vec<_> = hatos_apps::APPS
        .iter()
        .map(|app| {
            let pid = parse_running(&running).get(app.id).copied();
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
            app.set_running_snapshot(snapshot.clone().into());
        }
        let running = fs::read_to_string("/run/hatos/running").unwrap_or_default();
        app.set_launch_status(launcher_status(&running, &hatos_apps::APPS).into());
    }
    if role == "clock" {
        let uptime = fs::read_to_string("/proc/uptime").ok();
        app.set_big_value(uptime_display(uptime.as_deref()).into());
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;

    mod positive {
        use super::*;
        proptest! {
            #![proptest_config(ProptestConfig { failure_persistence: None, ..ProptestConfig::default() })]
            #[test]
            fn uptime_round_trips_seconds(seconds in prop_oneof![0u64..10000, any::<u64>()]) {
                prop_assert_eq!(parse_uptime(&format!("{seconds}.42 0.00")), Some(seconds));
            }
        }

        #[test]
        fn request_to_sends_exactly_the_id_bytes() {
            let dir = tempfile::tempdir().unwrap();
            let path = dir.path().join("socket");
            let socket = UnixDatagram::bind(&path).unwrap();
            socket
                .set_read_timeout(Some(std::time::Duration::from_secs(1)))
                .unwrap();
            for (id, expected) in [("notes", &b"notes"[..]), ("launcher", &b"launcher"[..])] {
                request_to(&path, id).unwrap();
                let mut buf = [0; 64];
                let n = socket.recv(&mut buf).unwrap();
                assert_eq!(&buf[..n], expected);
            }
        }
        #[test]
        fn parse_running_maps_ids_to_pids() {
            assert_eq!(
                parse_running("notes 123\nclock 456\n")
                    .into_iter()
                    .collect::<Vec<_>>(),
                vec![("clock", "456"), ("notes", "123")]
            );
        }
        #[test]
        fn launcher_status_counts_running_excluding_launcher() {
            assert_eq!(
                launcher_status("launcher 1\nnotes 2\nclock 3\n", &hatos_apps::APPS),
                format!(
                    "{} applications / 2 running. Click to launch or resume.",
                    hatos_apps::APPS.len()
                )
            );
        }
        #[test]
        fn format_uptime_examples() {
            assert_eq!(format_uptime(0), "00:00:00");
            assert_eq!(format_uptime(3661), "01:01:01");
            assert_eq!(format_uptime(360_000), "100:00:00");
        }
        #[test]
        fn directory_listing_is_sorted_and_capped_at_16_entries() {
            let dir = tempfile::tempdir().unwrap();
            for i in (0..20).rev() {
                fs::write(dir.path().join(format!("{i:02}")), "").unwrap();
            }
            let expected = (0..16)
                .map(|i| dir.path().join(format!("{i:02}")).display().to_string())
                .collect::<Vec<_>>()
                .join("\n");
            assert_eq!(
                directory(dir.path().to_str().unwrap()),
                format!("{}\n\n{expected}", dir.path().display())
            );
        }
    }
    mod negative {
        use super::*;
        #[test]
        fn request_to_rejects_unknown_ids_without_touching_the_socket() {
            let dir = tempfile::tempdir().unwrap();
            let path = dir.path().join("socket");
            let socket = UnixDatagram::bind(&path).unwrap();
            socket.set_nonblocking(true).unwrap();
            for id in ["bogus", "/bin/sh", "console --x", ""] {
                assert!(request_to(&path, id).is_err());
                assert_eq!(
                    socket.recv(&mut [0; 64]).unwrap_err().kind(),
                    io::ErrorKind::WouldBlock
                );
            }
            assert!(request_to(&dir.path().join("missing"), "notes").is_err());
        }
        #[test]
        fn parse_running_characterizes_malformed_lines_and_duplicates() {
            let parsed = parse_running("\nmissing\nnotes 10\nnotes 20\n clock 30\nclock  40\n");
            assert_eq!(parsed.get("missing"), None);
            assert_eq!(parsed.get("notes"), Some(&"10"));
            assert_eq!(parsed.get(""), Some(&"clock 30"));
            assert_eq!(parsed.get("clock"), Some(&" 40"));
        }
        #[test]
        fn directory_reports_errors_as_text() {
            let dir = tempfile::tempdir().unwrap();
            let file = dir.path().join("file");
            fs::write(&file, "").unwrap();
            for path in [dir.path().join("missing"), file] {
                let text = directory(path.to_str().unwrap());
                assert!(text.starts_with(&format!("{}: ", path.display())));
                assert!(text.len() > path.display().to_string().len() + 2);
            }
        }
        #[test]
        fn parse_uptime_rejects_garbage() {
            for text in ["", "abc", "-5.0", "1e99"] {
                assert_eq!(parse_uptime(text), None);
            }
        }
    }
    mod robustness {
        use super::*;
        #[test]
        fn uptime_unreadable_is_not_displayed_as_zero() {
            assert_eq!(uptime_display(None), "--:--:--");
            assert_eq!(uptime_display(Some("0.bad 0.00")), "--:--:--");
            assert_eq!(uptime_display(Some("0.00 0.00")), "00:00:00");
        }
        #[test]
        fn launcher_status_uses_catalog_length() {
            let catalog: [hatos_apps::AppSpec; 7] = std::array::from_fn(|_| hatos_apps::AppSpec {
                id: "fixture",
                name: "Fixture",
                description: "Fixture",
            });
            assert_eq!(
                launcher_status("", &catalog),
                "7 applications / 0 running. Click to launch or resume."
            );
        }
    }
}
