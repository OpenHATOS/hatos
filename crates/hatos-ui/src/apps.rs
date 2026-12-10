//! Application roles and launcher control; display transport remains in the backend.
use crate::{
    env::Env,
    ui::{AppEntry, Mode, State},
};
use std::{collections::BTreeMap, io, os::unix::net::UnixDatagram, path::Path};

pub(crate) fn request_to(socket: &Path, id: &str) -> io::Result<()> {
    if id != "launcher"
        && hatos_apps::find(id).is_none()
        && !hatos_rack::system_wayland_apps().is_ok_and(|apps| apps.iter().any(|app| app.id == id))
    {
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
fn launcher_status(running: &str, rejected: &str, catalog_len: usize) -> String {
    let count = running
        .lines()
        .filter(|line| !line.starts_with("launcher "))
        .count();
    if !rejected.is_empty() {
        return format!("Could not open {rejected}. {count} running.");
    }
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
pub fn install(state: &mut State, env: &Env) {
    state.session_pid = std::process::id().to_string();
    match state.mode {
        Mode::Monitor => state.details = "Guest readings refresh once a second.\n\nTemperature is QEMU-emulated.\nCPU and RAM are guest resources.\n/run is a 64 MiB RAM-backed filesystem.\n\nOther apps keep running while you return to the launcher.".into(),
        Mode::About => state.details = format!("HATOS\n\nRust userspace from PID 1\nCustom Wayland compositor and Iced apps\nOne running instance per application\n\nKernel: {}\nGuest files and notes are temporary.\n\nUse Super to return without closing an app.", env.kernel_version()),
        _ => {}
    }
}

const STORAGE_STATUS: &str = "Storage unavailable: changes will not be saved. Open Console and run hatosctl status storage.service";

fn refresh_rack_apps(state: &mut State) -> bool {
    replace_rack_apps(state, hatos_rack::system_wayland_apps().unwrap_or_default())
}

fn replace_rack_apps(state: &mut State, apps: Vec<hatos_rack::WaylandApp>) -> bool {
    if state.rack_apps == apps {
        return false;
    }
    state.entries.retain(|entry| {
        !state.rack_apps.iter().any(|app| app.id == entry.id)
            && !apps.iter().any(|app| app.id == entry.id)
    });
    state.entries.extend(apps.iter().map(|app| AppEntry {
        id: app.id.clone(),
        name: app.name.clone(),
        description: String::new(),
        icon_path: None,
        pid: None,
    }));
    state.rack_apps = apps;
    state.selected = state.selected.min(state.entries.len().saturating_sub(1));
    true
}

pub fn update(state: &mut State, env: &Env) -> bool {
    match state.mode {
        Mode::Launcher => {
            let running = env.running();
            let apps_changed = refresh_rack_apps(state);
            let changed = apps_changed || running != state.running_snapshot;
            if changed {
                let pids = parse_running(&running);
                for entry in &mut state.entries {
                    let instance = state
                        .rack_apps
                        .iter()
                        .find(|app| app.id == entry.id)
                        .map(|app| format!("{}@{}", app.id, app.digest));
                    let key = instance.as_deref().unwrap_or(&entry.id);
                    entry.pid = pids.get(key).map(|pid| (*pid).to_owned());
                }
            }
            let status = if env.storage_unavailable() {
                if state.launch_status != STORAGE_STATUS {
                    env.serial_line("launcher: degraded banner (storage.service)");
                }
                STORAGE_STATUS.to_owned()
            } else {
                launcher_status(&running, &env.rejected(), state.entries.len())
            };
            let status_changed = state.launch_status != status;
            state.running_snapshot = running;
            state.launch_status = status;
            changed || status_changed
        }
        Mode::Clock => {
            let uptime = uptime_display(env.uptime().as_deref());
            let changed = uptime != state.big_value;
            state.big_value = uptime;
            changed
        }
        _ => false,
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;

    #[test]
    fn launcher_reports_storage_failure_until_the_marker_clears() {
        let dir = tempfile::tempdir().unwrap();
        let (env, serial) = crate::harness::fixture_env(dir.path());
        let mut state = State::new(Mode::Launcher);
        let degraded = env.system_run_dir.join("degraded");
        std::fs::write(&degraded, "network.service: exited\n").unwrap();
        update(&mut state, &env);
        assert_ne!(state.launch_status, STORAGE_STATUS);
        std::fs::write(&degraded, "storage.service: retries exhausted\n").unwrap();
        assert!(update(&mut state, &env));
        assert_eq!(state.launch_status, STORAGE_STATUS);
        assert!(!update(&mut state, &env));
        assert_eq!(
            &*serial.borrow(),
            b"launcher: degraded banner (storage.service)\n"
        );
        std::fs::remove_file(&degraded).unwrap();
        assert!(update(&mut state, &env));
        assert_ne!(state.launch_status, STORAGE_STATUS);
    }

    #[test]
    fn launcher_tracks_the_selected_package_generation() {
        let mut state = State::new(Mode::Launcher);
        let original_count = state.entries.len();
        let mut app = hatos_rack::WaylandApp {
            id: "fixture".into(),
            name: "External Fixture".into(),
            digest: "a".repeat(64),
            executable: "/data/fixture".into(),
            directory: "/data".into(),
            data_schema: None,
        };
        assert!(replace_rack_apps(&mut state, vec![app.clone()]));
        assert_eq!(state.entries.len(), original_count + 1);
        assert!(!replace_rack_apps(&mut state, vec![app.clone()]));
        app.digest = "b".repeat(64);
        assert!(replace_rack_apps(&mut state, vec![app]));
        assert_eq!(state.entries.len(), original_count + 1);
        assert!(replace_rack_apps(&mut state, Vec::new()));
        assert_eq!(state.entries.len(), original_count);
    }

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
        fn launcher_status_reports_a_rejected_launch() {
            assert_eq!(
                launcher_status("launcher 1\nclock 3\n", "notes", hatos_apps::APPS.len()),
                "Could not open notes. 1 running."
            );
        }
        #[test]
        fn launcher_status_counts_running_excluding_launcher() {
            assert_eq!(
                launcher_status("launcher 1\nnotes 2\nclock 3\n", "", hatos_apps::APPS.len()),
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
                launcher_status("", "", catalog.len()),
                "7 applications / 0 running. Click to launch or resume."
            );
        }
    }
}
