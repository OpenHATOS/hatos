//! Fullscreen multi-application Wayland compositor and session supervisor.
#![expect(
    clippy::implicit_hasher,
    reason = "Internal binary interface uses the session map directly"
)]
use std::{
    collections::{HashMap, HashSet},
    fs::File,
    io,
    os::{fd::AsFd, unix::net::UnixDatagram},
    path::Path,
    sync::Arc,
};
#[cfg(not(test))]
use std::{fs::OpenOptions, io::Write};
use wayland_protocols::xdg::shell::server::{
    xdg_popup, xdg_positioner, xdg_surface, xdg_toplevel, xdg_wm_base,
};
use wayland_server::{
    Client, DataInit, Dispatch, DisplayHandle, GlobalDispatch, New, Resource,
    backend::ClientId,
    protocol::{
        wl_buffer, wl_callback, wl_compositor, wl_keyboard, wl_pointer, wl_region, wl_seat, wl_shm,
        wl_shm_pool, wl_surface, wl_touch,
    },
};

pub mod output;
use hatos_graphics::{HEIGHT, Rect, WIDTH};
#[derive(Clone)]
struct Pool {
    file: Arc<File>,
    size: usize,
}
#[derive(Clone)]
struct Buffer {
    pool: Pool,
    offset: usize,
    stride: usize,
}
#[derive(Default)]
pub struct Window {
    pub app: String,
    pending: Option<wl_buffer::WlBuffer>,
    callbacks: Vec<wl_callback::WlCallback>,
    surface: Option<wl_surface::WlSurface>,
    xdg: Option<xdg_surface::XdgSurface>,
    keyboards: Vec<wl_keyboard::WlKeyboard>,
    pointers: Vec<wl_pointer::WlPointer>,
    configured: bool,
    configure_serial: u32,
    pub damage: Option<Rect>,
    configure_sent: bool,
    toplevel: Option<xdg_toplevel::XdgToplevel>,
    pub pixels: Option<Vec<u8>>,
}
#[derive(Default)]
pub struct State {
    pub windows: HashMap<ClientId, Window>,
    pub active: Option<ClientId>,
    pub pending_app: Option<String>,
    pub damage: Vec<Rect>,
    pub cursor_drawn: (f64, f64),
    pub cursor_dirty: bool,
    pub frame_count: usize,
    pub serial: u32,
    pub pointer: (f64, f64),
    pub held: HashSet<u16>,
    pub suppressed: HashSet<u16>,
}
pub fn diagnostic(message: &str) {
    #[cfg(test)]
    {
        eprintln!("{message}");
    }
    #[cfg(not(test))]
    if let Ok(mut serial) = OpenOptions::new().write(true).open("/dev/ttyAMA0") {
        let _ = writeln!(serial, "{message}");
    } else {
        eprintln!("{message}");
    }
}

fn activate(window: &mut Window, active: bool, serial: u32) {
    if let (Some(top), Some(xdg)) = (&window.toplevel, &window.xdg) {
        top.configure(
            1024,
            768,
            if active {
                u32::from(xdg_toplevel::State::Activated)
                    .to_ne_bytes()
                    .to_vec()
            } else {
                vec![]
            },
        );
        xdg.configure(serial);
        window.configure_serial = serial;
    }
}
impl State {
    fn focus(&mut self, next: ClientId) {
        if self.active.as_ref() == Some(&next) {
            return;
        }
        self.serial = self.serial.wrapping_add(1);
        if let Some(old) = self.active.as_ref().and_then(|id| self.windows.get_mut(id))
            && let Some(surface) = &old.surface
        {
            for keyboard in &old.keyboards {
                keyboard.leave(self.serial, surface);
            }
            for pointer in &old.pointers {
                pointer.leave(self.serial, surface);
                pointer.frame();
            }
            activate(old, false, self.serial);
        }
        self.suppressed.extend(self.held.iter().copied());
        if let Some(window) = self.windows.get_mut(&next) {
            if let Some(surface) = &window.surface {
                for keyboard in &window.keyboards {
                    keyboard.enter(self.serial, surface, vec![]);
                }
                for pointer in &window.pointers {
                    pointer.enter(self.serial, surface, self.pointer.0, self.pointer.1);
                    pointer.frame();
                }
            }
            activate(window, true, self.serial);
            self.damage.push(Rect::FULL);
            diagnostic(&format!("APP FOCUS: {}", window.app));
        }
        self.active = Some(next);
    }
    fn focus_app(&mut self, app: &str) -> bool {
        if let Some((id, _)) = self
            .windows
            .iter()
            .find(|(_, window)| window.app == app && window.pixels.is_some())
        {
            self.focus(id.clone());
            true
        } else {
            false
        }
    }
    fn redraw_pointer(&mut self) {
        self.cursor_dirty = true;
    }
}
/// Register the Wayland globals advertised by the compositor session.
pub fn register_globals(handle: &DisplayHandle) {
    handle.create_global::<State, wl_compositor::WlCompositor, _>(4, ());
    handle.create_global::<State, wl_shm::WlShm, _>(1, ());
    handle.create_global::<State, wl_seat::WlSeat, _>(7, ());
    handle.create_global::<State, xdg_wm_base::XdgWmBase, _>(1, ());
}
macro_rules! global {
    ($ty:ty, $body:expr) => {
        impl GlobalDispatch<$ty, ()> for State {
            fn bind(
                state: &mut Self,
                _: &DisplayHandle,
                _: &Client,
                new: New<$ty>,
                _: &(),
                init: &mut DataInit<'_, Self>,
            ) {
                let object = init.init(new, ());
                ($body)(state, object);
            }
        }
    };
}
global!(
    wl_compositor::WlCompositor,
    |_: &mut State, _: wl_compositor::WlCompositor| {}
);
global!(wl_shm::WlShm, |_: &mut State, o: wl_shm::WlShm| {
    o.format(wl_shm::Format::Rgb565);
    o.format(wl_shm::Format::Argb8888);
    o.format(wl_shm::Format::Xrgb8888);
});
global!(
    xdg_wm_base::XdgWmBase,
    |_: &mut State, _: xdg_wm_base::XdgWmBase| {}
);
global!(wl_seat::WlSeat, |_: &mut State, o: wl_seat::WlSeat| {
    o.capabilities(wl_seat::Capability::Keyboard | wl_seat::Capability::Pointer);
    o.name("hatos-seat".into());
});
impl Dispatch<wl_compositor::WlCompositor, ()> for State {
    fn request(
        _: &mut Self,
        _: &Client,
        _: &wl_compositor::WlCompositor,
        req: wl_compositor::Request,
        (): &(),
        _: &DisplayHandle,
        init: &mut DataInit<'_, Self>,
    ) {
        match req {
            wl_compositor::Request::CreateSurface { id } => {
                init.init(id, ());
            }
            wl_compositor::Request::CreateRegion { id } => {
                init.init(id, ());
            }
            _ => {}
        }
    }
}
impl Dispatch<wl_shm::WlShm, ()> for State {
    fn request(
        _: &mut Self,
        _: &Client,
        obj: &wl_shm::WlShm,
        req: wl_shm::Request,
        (): &(),
        _: &DisplayHandle,
        init: &mut DataInit<'_, Self>,
    ) {
        if let wl_shm::Request::CreatePool { id, fd, size } = req {
            let pool = Pool {
                file: Arc::new(File::from(fd)),
                size: usize::try_from(size).unwrap_or_default(),
            };
            if !(1..=16 * 1024 * 1024).contains(&size) {
                init.init(id, pool).post_error(1u32, "invalid pool size");
                return;
            }
            if pool
                .file
                .metadata()
                .map_or(true, |m| m.len() < pool.size as u64)
            {
                init.init(id, pool).post_error(1u32, "pool file too short");
                return;
            }
            let _ = obj;
            init.init(id, pool);
        }
    }
}
impl Dispatch<wl_shm_pool::WlShmPool, Pool> for State {
    fn request(
        _: &mut Self,
        _: &Client,
        obj: &wl_shm_pool::WlShmPool,
        req: wl_shm_pool::Request,
        pool: &Pool,
        _: &DisplayHandle,
        init: &mut DataInit<'_, Self>,
    ) {
        match req {
            wl_shm_pool::Request::CreateBuffer {
                id,
                offset,
                width,
                height,
                stride,
                format,
            } => {
                let validation = (|| {
                    let bytes_per_pixel = match format {
                        wayland_server::WEnum::Value(wl_shm::Format::Rgb565) => 2,
                        wayland_server::WEnum::Value(
                            wl_shm::Format::Argb8888 | wl_shm::Format::Xrgb8888,
                        ) => 4,
                        _ => return Err((0u32, "unsupported pixel format")),
                    };
                    if offset < 0
                        || width != 1024
                        || height != 768
                        || stride != 1024 * bytes_per_pixel
                    {
                        return Err((
                            0u32,
                            "only fullscreen 1024x768 buffers with packed stride supported",
                        ));
                    }
                    let stride = usize::try_from(stride).unwrap_or_default();
                    let offset = usize::try_from(offset).unwrap_or(usize::MAX);
                    if offset
                        .checked_add(stride * 768)
                        .is_none_or(|end| end > pool.size)
                    {
                        return Err((1u32, "buffer exceeds pool"));
                    }
                    Ok((offset, stride))
                })();
                let (offset, stride) = match validation {
                    Ok(valid) => valid,
                    Err((code, message)) => {
                        init.init(
                            id,
                            Buffer {
                                pool: pool.clone(),
                                offset: 0,
                                stride: 0,
                            },
                        )
                        .post_error(code, message);
                        return;
                    }
                };
                init.init(
                    id,
                    Buffer {
                        pool: pool.clone(),
                        offset,
                        stride,
                    },
                );
            }
            wl_shm_pool::Request::Resize { .. } => {
                obj.post_error(1u32, "pool resizing unsupported in this proof of concept");
            }
            _ => {}
        }
    }
}
impl Dispatch<wl_surface::WlSurface, ()> for State {
    fn request(
        state: &mut Self,
        client: &Client,
        obj: &wl_surface::WlSurface,
        req: wl_surface::Request,
        (): &(),
        _: &DisplayHandle,
        init: &mut DataInit<'_, Self>,
    ) {
        let id = client.id();
        let Some(window) = state.windows.get_mut(&id) else {
            if let wl_surface::Request::Frame { callback } = req {
                init.init(callback, ());
            }
            return;
        };
        match req {
            wl_surface::Request::Attach { buffer, .. } => window.pending = buffer,
            wl_surface::Request::DamageBuffer {
                x,
                y,
                width,
                height,
            }
            | wl_surface::Request::Damage {
                x,
                y,
                width,
                height,
            } => {
                if let Some(rect) = Rect::clip(x, y, width, height) {
                    window.damage = Some(window.damage.map_or(rect, |old| old.union(rect)));
                }
            }
            wl_surface::Request::Frame { callback } => {
                window.callbacks.push(init.init(callback, ()));
            }
            wl_surface::Request::Commit => {
                if !window.configure_sent
                    && window.pending.is_none()
                    && let (Some(top), Some(xdg)) = (&window.toplevel, &window.xdg)
                {
                    top.configure(1024, 768, vec![]);
                    xdg.configure(1);
                    window.configure_sent = true;
                    window.configure_serial = 1;
                }
                let mut presented = false;
                if let Some(buffer) = window.pending.take() {
                    if !window.configured {
                        obj.post_error(3u32, "buffer committed before configure ack");
                        return;
                    }
                    let rect = if window.pixels.is_none() {
                        Rect::FULL
                    } else {
                        window.damage.unwrap_or(Rect::FULL)
                    };
                    let cache = window
                        .pixels
                        .get_or_insert_with(|| vec![0; hatos_graphics::FRAME_BYTES]);
                    match output::read_damage(&buffer, cache, rect) {
                        Ok(()) => {
                            presented = true;
                            if state.active.as_ref() == Some(&id) {
                                state.damage.push(rect);
                            }
                        }
                        Err(error) => obj.post_error(2u32, error.to_string()),
                    }
                    window.damage = None;
                    buffer.release();
                }
                for callback in window.callbacks.drain(..) {
                    callback.done(0);
                }
                let app = window.app.clone();
                if presented {
                    state.frame_count += 1;
                    if state.frame_count == 1 {
                        diagnostic("WAYLAND FRAME PRESENTED: xdg-shell wl_shm 1024x768");
                    }
                    if state.pending_app.as_deref() == Some(app.as_str()) || state.active.is_none()
                    {
                        state.pending_app = None;
                        state.focus(id.clone());
                    }
                }
            }
            _ => {}
        }
    }
}
impl Dispatch<xdg_wm_base::XdgWmBase, ()> for State {
    fn request(
        state: &mut Self,
        client: &Client,
        _: &xdg_wm_base::XdgWmBase,
        req: xdg_wm_base::Request,
        (): &(),
        _: &DisplayHandle,
        init: &mut DataInit<'_, Self>,
    ) {
        match req {
            xdg_wm_base::Request::GetXdgSurface { id, surface } => {
                let Some(window) = state.windows.get_mut(&client.id()) else {
                    init.init(id, ()).post_error(0u32, "unknown session");
                    return;
                };
                if window.xdg.is_some() {
                    init.init(id, ())
                        .post_error(0u32, "one surface per app supported");
                    return;
                }
                window.surface = Some(surface);
                window.xdg = Some(init.init(id, ()));
            }
            xdg_wm_base::Request::CreatePositioner { id } => {
                init.init(id, ());
            }
            _ => {}
        }
    }
}
impl Dispatch<xdg_surface::XdgSurface, ()> for State {
    fn request(
        state: &mut Self,
        client: &Client,
        _: &xdg_surface::XdgSurface,
        req: xdg_surface::Request,
        (): &(),
        _: &DisplayHandle,
        init: &mut DataInit<'_, Self>,
    ) {
        let Some(window) = state.windows.get_mut(&client.id()) else {
            return;
        };
        match req {
            xdg_surface::Request::GetToplevel { id } => window.toplevel = Some(init.init(id, ())),
            xdg_surface::Request::AckConfigure { serial } if serial == window.configure_serial => {
                window.configured = true;
            }
            xdg_surface::Request::GetPopup { id, .. } => {
                init.init(id, ()).post_error(0u32, "popups unsupported");
            }
            _ => {}
        }
    }
}
impl Dispatch<wl_seat::WlSeat, ()> for State {
    fn request(
        state: &mut Self,
        client: &Client,
        _: &wl_seat::WlSeat,
        req: wl_seat::Request,
        (): &(),
        _: &DisplayHandle,
        init: &mut DataInit<'_, Self>,
    ) {
        let id = client.id();
        let active = state.active.as_ref() == Some(&id);
        let Some(window) = state.windows.get_mut(&id) else {
            return;
        };
        match req {
            wl_seat::Request::GetKeyboard { id } => {
                let keyboard = init.init(id, ());
                #[cfg(not(test))]
                let keymap = File::open("/dev/null");
                #[cfg(test)]
                let keymap = tempfile::tempfile();
                if let Ok(file) = keymap {
                    keyboard.keymap(wl_keyboard::KeymapFormat::NoKeymap, file.as_fd(), 0);
                }
                keyboard.repeat_info(25, 500);
                if active && let Some(surface) = &window.surface {
                    keyboard.enter(state.serial, surface, vec![]);
                }
                window.keyboards.push(keyboard);
            }
            wl_seat::Request::GetPointer { id } => {
                let pointer = init.init(id, ());
                if active && let Some(surface) = &window.surface {
                    pointer.enter(state.serial, surface, state.pointer.0, state.pointer.1);
                    pointer.frame();
                }
                window.pointers.push(pointer);
            }
            wl_seat::Request::GetTouch { id } => {
                init.init(id, ()).post_error(0u32, "touch not advertised");
            }
            _ => {}
        }
    }
}
macro_rules! ignore {
    ($ty:ty, $data:ty) => {
        impl Dispatch<$ty, $data> for State {
            fn request(
                _: &mut Self,
                _: &Client,
                _: &$ty,
                _: <$ty as Resource>::Request,
                _: &$data,
                _: &DisplayHandle,
                _: &mut DataInit<'_, Self>,
            ) {
            }
        }
    };
}
ignore!(wl_region::WlRegion, ());
ignore!(wl_buffer::WlBuffer, Buffer);
ignore!(wl_callback::WlCallback, ());
ignore!(wl_keyboard::WlKeyboard, ());
ignore!(wl_pointer::WlPointer, ());
ignore!(xdg_toplevel::XdgToplevel, ());
ignore!(xdg_positioner::XdgPositioner, ());
ignore!(xdg_popup::XdgPopup, ());
ignore!(wl_touch::WlTouch, ());
pub mod input;
/// Admit a client owned by a running application, or disconnect an unknown peer.
///
/// # Errors
/// Returns an error if peer credentials cannot be read or converted.
pub fn admit_client(
    client: &Client,
    stream: &std::os::unix::net::UnixStream,
    handle: &DisplayHandle,
    apps: &HashMap<String, Running>,
    state: &mut State,
    log: &mut dyn FnMut(&str),
) -> io::Result<()> {
    let pid = u32::try_from(
        client
            .get_credentials(handle)
            .map_err(io::Error::other)?
            .pid,
    )
    .map_err(io::Error::other)?;
    if let Some((app, _)) = apps.iter().find(|(_, running)| running.child.id() == pid) {
        let mut window = Window::default();
        window.app.clone_from(app);
        state.windows.insert(client.id(), window);
    } else {
        log("APP REJECT: unexpected Wayland client PID");
        stream.shutdown(std::net::Shutdown::Both)?;
        handle.backend_handle().kill_client(
            client.id(),
            wayland_server::backend::DisconnectReason::ConnectionClosed,
        );
    }
    Ok(())
}
pub struct Running {
    pub child: std::process::Child,
}
impl Drop for Running {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}
/// # Errors
/// Returns an error if the application cannot be spawned.
pub fn spawn_app(app: &str) -> io::Result<Running> {
    let child = app_command("/bin/hatos-ui", app).spawn()?;
    diagnostic(&format!("APP START: {app} pid={}", child.id()));
    Ok(Running { child })
}
fn app_command(program: &str, app: &str) -> std::process::Command {
    configure_app_command(std::process::Command::new(program), app)
}
fn configure_app_command(mut command: std::process::Command, app: &str) -> std::process::Command {
    command
        .env("XDG_RUNTIME_DIR", "/run/hatos")
        .env("WAYLAND_DISPLAY", "wayland-0")
        .env("HATOS_UI_BACKEND", "wayland")
        .env("HATOS_APP_ID", app)
        .env_remove("NOTIFY_SOCKET");
    command
}
/// # Errors
/// Returns an error if the status file cannot be written.
pub fn status_file(apps: &HashMap<String, Running>, runtime: &Path) -> io::Result<()> {
    use std::fmt::Write as _;
    let mut text = String::new();
    for (id, app) in apps {
        let _ = writeln!(text, "{id} {}", app.child.id());
    }
    std::fs::write(runtime.join("running.tmp"), text)?;
    std::fs::rename(runtime.join("running.tmp"), runtime.join("running"))
}
/// # Errors
/// Returns an error if application launch or status writing fails.
pub fn launch_requests(
    control: &UnixDatagram,
    apps: &mut HashMap<String, Running>,
    state: &mut State,
    runtime: &Path,
    spawn: &mut dyn FnMut(&str) -> io::Result<Running>,
) -> io::Result<()> {
    launch_requests_with_log(control, apps, state, runtime, spawn, &mut diagnostic)
}
fn launch_requests_with_log(
    control: &UnixDatagram,
    apps: &mut HashMap<String, Running>,
    state: &mut State,
    runtime: &Path,
    spawn: &mut dyn FnMut(&str) -> io::Result<Running>,
    log: &mut dyn FnMut(&str),
) -> io::Result<()> {
    let mut request = [0u8; 128];
    for _ in 0..32 {
        let size = match control.recv(&mut request) {
            Ok(size) => size,
            Err(error) if error.kind() == io::ErrorKind::WouldBlock => break,
            Err(error) => return Err(error),
        };
        let Ok(id) = std::str::from_utf8(&request[..size]) else {
            continue;
        };
        if id != "launcher" && hatos_apps::find(id).is_none() {
            log("APP REJECT: unknown application");
            continue;
        }
        if state.focus_app(id) {
            log(&format!("APP RESUME: {id}"));
        } else {
            if !apps.contains_key(id) {
                match spawn(id) {
                    Ok(running) => {
                        apps.insert(id.to_string(), running);
                    }
                    Err(error) => {
                        log(&format!("APP REJECT: {id}: {error}"));
                        continue;
                    }
                }
                status_file(apps, runtime)?;
            }
            state.pending_app = Some(id.to_string());
        }
    }
    Ok(())
}
/// # Errors
/// Returns an error if child status or session updates fail.
pub fn reap_apps(
    apps: &mut HashMap<String, Running>,
    state: &mut State,
    runtime: &Path,
    spawn: &mut dyn FnMut(&str) -> io::Result<Running>,
) -> io::Result<()> {
    reap_apps_with_log(apps, state, runtime, spawn, &mut diagnostic)
}
fn reap_apps_with_log(
    apps: &mut HashMap<String, Running>,
    state: &mut State,
    runtime: &Path,
    spawn: &mut dyn FnMut(&str) -> io::Result<Running>,
    log: &mut dyn FnMut(&str),
) -> io::Result<()> {
    let mut exited = Vec::new();
    for (id, running) in apps.iter_mut() {
        if let Some(status) = running.child.try_wait()? {
            log(&format!("APP EXIT: {id} {status}"));
            exited.push(id.clone());
        }
    }
    for id in exited {
        apps.remove(&id);
        let active_died = state
            .active
            .as_ref()
            .is_some_and(|active| state.windows.get(active).is_some_and(|w| w.app == id));
        state.windows.retain(|_, window| window.app != id);
        if active_died {
            state.active = None;
            state.focus_app("launcher");
        }
        if state.pending_app.as_deref() == Some(id.as_str()) {
            state.pending_app = None;
            state.focus_app("launcher");
        }
        if id == "launcher" {
            match spawn("launcher") {
                Ok(running) => {
                    apps.insert(id, running);
                    state.pending_app = Some("launcher".into());
                }
                Err(error) => log(&format!("APP REJECT: launcher: {error}")),
            }
        }
        status_file(apps, runtime)?;
    }
    Ok(())
}

#[cfg(test)]
mod testing;

#[cfg(test)]
mod task15_session_tests {
    use super::*;
    use std::time::{Duration, Instant};

    fn sockets() -> (UnixDatagram, UnixDatagram) {
        let (server, client) = UnixDatagram::pair().unwrap();
        server.set_nonblocking(true).unwrap();
        client
            .set_write_timeout(Some(Duration::from_secs(2)))
            .unwrap();
        (server, client)
    }
    fn exited() -> Running {
        let mut child = std::process::Command::new("/bin/true").spawn().unwrap();
        let deadline = Instant::now() + Duration::from_secs(2);
        while child.try_wait().unwrap().is_none() {
            assert!(Instant::now() < deadline);
            std::thread::yield_now();
        }
        Running { child }
    }
    mod launch {
        use super::*;
        mod positive {
            use super::*;
            #[test]
            fn request_spawns_once_and_writes_the_running_file() {
                let dir = tempfile::tempdir().unwrap();
                let (server, client) = sockets();
                let mut apps = HashMap::new();
                let mut state = State::default();
                let mut calls = Vec::new();
                let mut spawn = |id: &str| {
                    calls.push(id.to_string());
                    Ok(Running {
                        child: std::process::Command::new("/bin/sleep").arg("30").spawn()?,
                    })
                };
                client.send(b"notes").unwrap();
                launch_requests(&server, &mut apps, &mut state, dir.path(), &mut spawn).unwrap();
                let pid = apps["notes"].child.id();
                assert_eq!(
                    std::fs::read_to_string(dir.path().join("running")).unwrap(),
                    format!("notes {pid}\n")
                );
                client.send(b"notes").unwrap();
                launch_requests(&server, &mut apps, &mut state, dir.path(), &mut spawn).unwrap();
                assert_eq!(apps["notes"].child.id(), pid);
                client.send(b"launcher").unwrap();
                launch_requests(&server, &mut apps, &mut state, dir.path(), &mut spawn).unwrap();
                drop(spawn);
                assert_eq!(calls, ["notes", "launcher"]);
                assert_eq!(state.pending_app.as_deref(), Some("launcher"));
            }
        }
        mod negative {
            use super::*;
            fn rejected_request(request: &[u8], expected: &[&str]) {
                let dir = tempfile::tempdir().unwrap();
                let (server, client) = sockets();
                let mut apps = HashMap::new();
                let mut state = State::default();
                let mut messages = Vec::new();
                client.send(request).unwrap();
                launch_requests_with_log(
                    &server,
                    &mut apps,
                    &mut state,
                    dir.path(),
                    &mut |_| panic!("invalid request spawned"),
                    &mut |message| messages.push(message.to_owned()),
                )
                .unwrap();
                assert_eq!(messages, expected);
                assert!(apps.is_empty());
                assert_eq!(state.pending_app, None);
                assert!(!dir.path().join("running").exists());
            }
            #[test]
            fn unknown_request_is_rejected() {
                rejected_request(b"bogus", &["APP REJECT: unknown application"]);
            }
            #[test]
            fn path_request_is_rejected() {
                rejected_request(b"/bin/sh", &["APP REJECT: unknown application"]);
            }
            #[test]
            fn oversized_request_is_rejected() {
                rejected_request(&[b'x'; 129], &["APP REJECT: unknown application"]);
            }
            #[test]
            fn non_utf8_request_is_ignored() {
                rejected_request(&[0xff], &[]);
            }
            #[test]
            fn spawn_failure_rejects_the_request_and_keeps_the_session() {
                let dir = tempfile::tempdir().unwrap();
                let (server, client) = sockets();
                client.send(b"notes").unwrap();
                let mut apps = HashMap::new();
                let mut state = State::default();
                let mut messages = Vec::new();
                let result = launch_requests_with_log(
                    &server,
                    &mut apps,
                    &mut state,
                    dir.path(),
                    &mut |_| Err(io::Error::other("fixture failure")),
                    &mut |message| messages.push(message.to_owned()),
                );
                assert!(result.is_ok(), "{result:?}");
                assert_eq!(messages, ["APP REJECT: notes: fixture failure"]);
                assert!(apps.is_empty());
                assert_eq!(state.pending_app, None);
            }
        }
        mod robustness {
            use super::*;
            #[test]
            fn request_flood_is_bounded_per_tick() {
                let dir = tempfile::tempdir().unwrap();
                let (server, client) = sockets();
                for _ in 0..100 {
                    client.send(b"bogus").unwrap();
                }
                let mut state = State::default();
                let mut apps = HashMap::new();
                let mut messages = Vec::new();
                launch_requests_with_log(
                    &server,
                    &mut apps,
                    &mut state,
                    dir.path(),
                    &mut |_| panic!("unknown app spawned"),
                    &mut |message| messages.push(message.to_owned()),
                )
                .unwrap();
                assert_eq!(messages, vec!["APP REJECT: unknown application"; 32]);
                let mut buf = [0; 128];
                let mut remaining = 0;
                while server.recv(&mut buf).is_ok() {
                    remaining += 1;
                }
                assert_eq!(remaining, 68);
                assert!(apps.is_empty());
            }
            #[test]
            fn children_do_not_inherit_the_notify_socket() {
                let mut seeded = std::process::Command::new("/bin/sh");
                seeded
                    .arg("-c")
                    .arg("test -z \"${NOTIFY_SOCKET+x}\" && test \"$HATOS_APP_ID\" = notes");
                seeded.env("NOTIFY_SOCKET", "/fixture/notify");
                let mut child = configure_app_command(seeded, "notes").spawn().unwrap();
                let deadline = Instant::now() + Duration::from_secs(2);
                let status = loop {
                    if let Some(status) = child.try_wait().unwrap() {
                        break status;
                    }
                    if Instant::now() >= deadline {
                        child.kill().unwrap();
                        child.wait().unwrap();
                        panic!("child deadline exceeded");
                    }
                    std::thread::yield_now();
                };
                assert!(status.success(), "status: {status}");
            }
        }
    }
    mod reap {
        use super::*;
        mod robustness {
            use super::*;
            #[test]
            fn failed_launcher_respawn_is_reported_without_ending_the_session() {
                let dir = tempfile::tempdir().unwrap();
                let mut apps = HashMap::from([("launcher".to_string(), exited())]);
                let mut state = State::default();
                let mut messages = Vec::new();
                let result = reap_apps_with_log(
                    &mut apps,
                    &mut state,
                    dir.path(),
                    &mut |_| Err(io::Error::other("fixture failure")),
                    &mut |message| messages.push(message.to_owned()),
                );
                assert!(result.is_ok(), "{result:?}");
                assert_eq!(
                    messages,
                    [
                        "APP EXIT: launcher exit status: 0",
                        "APP REJECT: launcher: fixture failure"
                    ]
                );
                assert!(apps.is_empty());
                assert_eq!(state.pending_app, None);
                assert_eq!(
                    std::fs::read_to_string(dir.path().join("running")).unwrap(),
                    ""
                );
            }
        }
    }
}
