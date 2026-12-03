//! Fullscreen multi-application Wayland compositor and session supervisor.
use hatos_compositor::{
    Running, State, Window, diagnostic, input, launch_requests, output, reap_apps,
    register_globals, spawn_app, status_file,
};
use std::{
    collections::HashMap,
    fs::{File, OpenOptions},
    io::{self, Read},
    os::{
        fd::AsFd,
        unix::{
            fs::{OpenOptionsExt, PermissionsExt},
            net::{UnixDatagram, UnixListener},
        },
    },
    sync::Arc,
    time::{Duration, Instant},
};
use wayland_server::Display;
mod console;
mod framebuffer;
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
            slot.insert(file);
        }
    }
}

fn session_ready(apps: &HashMap<String, Running>) -> Result<(), Box<dyn std::error::Error>> {
    status_file(apps, std::path::Path::new("/run/hatos"))?;
    hatos_service::ready()?;
    Ok(())
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    console::graphics_mode()?;
    std::fs::create_dir_all("/run/hatos")?;
    std::fs::set_permissions("/run/hatos", std::fs::Permissions::from_mode(0o700))?;
    for path in ["/run/hatos/wayland-0", "/run/hatos/launch"] {
        if let Err(e) = std::fs::remove_file(path)
            && e.kind() != io::ErrorKind::NotFound
        {
            return Err(e.into());
        }
    }
    let listener = UnixListener::bind("/run/hatos/wayland-0")?;
    listener.set_nonblocking(true)?;
    let control = UnixDatagram::bind("/run/hatos/launch")?;
    control.set_nonblocking(true)?;
    let mut display = Display::<State>::new()?;
    let handle = display.handle();
    register_globals(&handle);
    let mut state = State {
        pointer: (512.0, 384.0),
        pending_app: Some("launcher".into()),
        ..State::default()
    };
    let mut fb = framebuffer::Framebuffer::open()?;
    let mut apps = HashMap::new();
    diagnostic("WAYLAND COMPOSITOR READY: /run/hatos/wayland-0");
    apps.insert("launcher".to_string(), spawn_app("launcher")?);
    session_ready(&apps)?;
    let start = Instant::now();
    let mut input = HashMap::<std::path::PathBuf, File>::new();
    let mut discovery = Instant::now();
    loop {
        while let Ok((stream, _)) = listener.accept() {
            let client = display.handle().insert_client(stream, Arc::new(()))?;
            let pid = u32::try_from(client.get_credentials(&handle)?.pid)?;
            if let Some((app, _)) = apps.iter().find(|(_, running)| running.child.id() == pid) {
                let mut window = Window::default();
                window.app.clone_from(app);
                state.windows.insert(client.id(), window);
            } else {
                diagnostic("APP REJECT: unexpected Wayland client PID");
                handle.backend_handle().kill_client(
                    client.id(),
                    wayland_server::backend::DisconnectReason::ConnectionClosed,
                );
            }
        }
        launch_requests(
            &control,
            &mut apps,
            &mut state,
            std::path::Path::new("/run/hatos"),
            &mut spawn_app,
        )?;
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
            state.damage.push(output::cursor_rect(state.cursor_drawn));
            state.damage.push(output::cursor_rect(state.pointer));
            state.cursor_drawn = state.pointer;
            state.cursor_dirty = false;
        }
        if !state.damage.is_empty() {
            if let Some(cache) = state
                .active
                .as_ref()
                .and_then(|id| state.windows.get(id))
                .and_then(|w| w.pixels.as_ref())
            {
                output::present(&mut fb.bytes, cache, &state.damage, state.pointer)?;
                state.cursor_drawn = state.pointer;
            }
            state.damage.clear();
        }
        display.flush_clients()?;
        reap_apps(
            &mut apps,
            &mut state,
            std::path::Path::new("/run/hatos"),
            &mut spawn_app,
        )?;
        let mut fds = vec![listener.as_fd(), control.as_fd(), display.as_fd()];
        fds.extend(input.values().map(AsFd::as_fd));
        hatos_graphics::wait_for_input(&fds, Duration::from_millis(100))?;
    }
}
