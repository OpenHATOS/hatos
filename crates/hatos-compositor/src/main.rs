//! Fullscreen multi-application Wayland compositor and session supervisor.
use hatos_compositor::{
    Running, State, admit_client, diagnostic, input, launch_requests, output, reap_apps,
    register_globals, spawn_app_in, status_file,
};
use hatos_graphics::{
    Rect,
    accessibility::{AccessibilitySettings, read_focus_file},
};
use std::{
    collections::HashMap,
    fs::{File, OpenOptions},
    io::{self, Read},
    os::{
        fd::AsFd,
        unix::{
            fs::OpenOptionsExt,
            net::{UnixDatagram, UnixListener},
        },
    },
    path::Path,
    sync::Arc,
    time::{Duration, Instant},
};
use wayland_server::Display;
mod console;
use hatos_compositor::framebuffer;
/// `EVIOCSCLOCKID`: make evdev timestamps use the clock whose ID is passed.
const EVIOCSCLOCKID: rustix::ioctl::Opcode = 0x4004_45a0;

/// Ask a device for `CLOCK_MONOTONIC` timestamps (the Linux fallback defaults to realtime).
/// Failure is fine: timestamps from another clock are replaced by the read time.
#[expect(
    unsafe_code,
    reason = "EVIOCSCLOCKID takes a pointer to a C int; the call is bounded to this one ioctl"
)]
fn use_monotonic_timestamps(file: &File) {
    let clock: std::ffi::c_int = 1;
    // SAFETY: the opcode is EVIOCSCLOCKID and the argument is a c_int, matching the kernel ABI.
    let _ = unsafe {
        let request = rustix::ioctl::Setter::<EVIOCSCLOCKID, std::ffi::c_int>::new(clock);
        rustix::ioctl::ioctl(file, request)
    };
}

fn discover_inputs(input: &mut HashMap<std::path::PathBuf, File>) {
    let Ok(entries) = std::fs::read_dir("/dev/input") else {
        return;
    };
    for entry in entries
        .flatten()
        .filter(|entry| entry.file_name().to_string_lossy().starts_with("event"))
    {
        if let std::collections::hash_map::Entry::Vacant(slot) = input.entry(entry.path())
            && let Ok(file) = OpenOptions::new()
                .read(true)
                .custom_flags(2048)
                .open(entry.path())
        {
            let name = std::fs::read_to_string(
                std::path::Path::new("/sys/class/input")
                    .join(entry.file_name())
                    .join("device/name"),
            )
            .unwrap_or_else(|_| "unknown".into());
            diagnostic(&format!(
                "INPUT DEVICE READY: {} ({})",
                name.trim(),
                entry.path().display()
            ));
            use_monotonic_timestamps(&file);
            slot.insert(file);
        }
    }
}

fn session_ready(
    apps: &HashMap<String, Running>,
    runtime: &Path,
) -> Result<(), Box<dyn std::error::Error>> {
    status_file(apps, runtime)?;
    hatos_service::ready()?;
    Ok(())
}

fn bind_runtime_sockets(
    runtime_dir: &Path,
    display_name: &str,
) -> Result<(UnixListener, UnixDatagram, std::path::PathBuf), Box<dyn std::error::Error>> {
    if matches!(
        display_name,
        "launch" | "running" | "running.tmp" | "rejected"
    ) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("WAYLAND_DISPLAY={display_name} collides with compositor runtime file"),
        )
        .into());
    }
    hatos_xdg::ensure_runtime_dir(runtime_dir)?;
    let wayland_socket = hatos_xdg::wayland_socket_path(runtime_dir, display_name);
    let launch_socket = runtime_dir.join("launch");
    for path in [&wayland_socket, &launch_socket] {
        if let Err(e) = std::fs::remove_file(path)
            && e.kind() != io::ErrorKind::NotFound
        {
            return Err(e.into());
        }
    }
    let listener = UnixListener::bind(&wayland_socket)?;
    listener.set_nonblocking(true)?;
    let control = UnixDatagram::bind(&launch_socket)?;
    control.set_nonblocking(true)?;
    Ok((listener, control, wayland_socket))
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    console::graphics_mode()?;
    let uid = hatos_xdg::current_uid();
    let dirs = hatos_xdg::BaseDirs::resolve_guest(&hatos_xdg::default_guest_home(), uid, |key| {
        std::env::var_os(key)
    });
    let runtime_dir = dirs.runtime_dir_or_default(uid);
    let display_name = hatos_xdg::wayland_display_from_env();
    let (listener, control, wayland_socket) = bind_runtime_sockets(&runtime_dir, &display_name)?;
    let mut display = Display::<State>::new()?;
    let handle = display.handle();
    register_globals(&handle);
    let session = hatos_otel::new_session();
    hatos_compositor::latency::set_session(&hatos_otel::session_to_hex(&session));
    let telemetry = hatos_otel::Telemetry::init_from_proc_with_session("hatos-compositor", session);
    let mut state = State {
        pointer: (512.0, 384.0),
        pending_app: Some("launcher".into()),
        ..State::default()
    };
    let mut fb = framebuffer::Framebuffer::open(Path::new("/dev/fb0"))?;
    let mut apps = HashMap::new();
    diagnostic(&format!(
        "WAYLAND COMPOSITOR READY: {}",
        wayland_socket.display()
    ));
    let mut spawn = |app: &str| spawn_app_in(app, &dirs, &display_name);
    apps.insert("launcher".to_string(), spawn("launcher")?);
    session_ready(&apps, &runtime_dir)?;
    let start = Instant::now();
    let mut input = HashMap::<std::path::PathBuf, File>::new();
    let mut discovery = Instant::now();
    loop {
        while let Ok((stream, _)) = listener.accept() {
            let admission_stream = stream.try_clone()?;
            let client = display.handle().insert_client(stream, Arc::new(()))?;
            admit_client(
                &client,
                &admission_stream,
                &handle,
                &apps,
                &mut state,
                &mut diagnostic,
            )?;
        }
        launch_requests(&control, &mut apps, &mut state, &runtime_dir, &mut spawn)?;
        display.dispatch_clients(&mut state)?;
        if discovery.elapsed() >= Duration::from_millis(250) {
            discovery = Instant::now();
            discover_inputs(&mut input);
        }
        for file in input.values_mut() {
            let mut event = [0u8; 24];
            while let Ok(24) = file.read(&mut event) {
                input::dispatch(&mut state, event, start.elapsed());
            }
        }
        if state.cursor_dirty {
            if state.magnifier.is_active() {
                state.damage.push(Rect::FULL);
            } else {
                state.damage.push(output::cursor_rect(state.cursor_drawn));
                state.damage.push(output::cursor_rect(state.pointer));
            }
            state.cursor_drawn = state.pointer;
            state.cursor_dirty = false;
        }
        sync_accessibility_and_focus(&mut state, &apps);
        present_frame(&mut state, &mut fb, &telemetry)?;
        display.flush_clients()?;
        reap_apps(&mut apps, &mut state, &runtime_dir, &mut spawn)?;
        let mut fds = vec![listener.as_fd(), control.as_fd(), display.as_fd()];
        fds.extend(input.values().map(AsFd::as_fd));
        hatos_graphics::wait_for_input(&fds, Duration::from_millis(100))?;
    }
}

fn present_frame(
    state: &mut State,
    fb: &mut framebuffer::Framebuffer,
    telemetry: &hatos_otel::Telemetry,
) -> io::Result<()> {
    if state.damage.is_empty() {
        return Ok(());
    }
    if let Some(cache) = state
        .active
        .as_ref()
        .and_then(|id| state.windows.get(id))
        .and_then(|w| w.pixels.as_ref())
    {
        output::present_magnified(
            &mut fb.bytes,
            cache,
            &state.damage,
            state.pointer,
            &state.magnifier,
        )?;
        #[cfg(target_arch = "x86_64")]
        fb.submit();
        state.cursor_drawn = state.pointer;
        // Always drain so pending entries do not pile up when export is off.
        for finished in state.latency.presented(hatos_otel::monotonic_ns()) {
            finished.record(telemetry);
        }
    }
    state.damage.clear();
    Ok(())
}

fn sync_accessibility_and_focus(state: &mut State, apps: &HashMap<String, Running>) {
    let runtime = std::path::Path::new("/run/hatos");
    let a11y = AccessibilitySettings::load_from_dir(
        runtime,
        Some(std::path::Path::new("/etc/local/hatos")),
    );
    state.magnifier.reduced_motion = a11y.reduced_motion;
    if state.magnifier.is_active()
        && let Some(active_id) = state.active.as_ref().and_then(|id| state.windows.get(id))
        && let Some(running) = apps.get(&active_id.app)
        && let Some(focus) = read_focus_file(runtime)
        && focus.pid == running.child.id()
        && state.last_focus != Some(focus)
    {
        state.last_focus = Some(focus);
        if state.magnifier.pan_to_rect(focus.rect) {
            state.damage.push(Rect::FULL);
        }
    }
}
