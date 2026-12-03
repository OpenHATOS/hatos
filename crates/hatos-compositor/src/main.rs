//! Fullscreen multi-application Wayland compositor and session supervisor.
use std::{
    collections::{HashMap, HashSet},
    fs::{File, OpenOptions},
    io::{self, Read, Write},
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
use wayland_protocols::xdg::shell::server::{
    xdg_positioner, xdg_surface, xdg_toplevel, xdg_wm_base,
};
use wayland_server::{
    Client, DataInit, Dispatch, Display, DisplayHandle, GlobalDispatch, New, Resource,
    backend::ClientId,
    protocol::{
        wl_buffer, wl_callback, wl_compositor, wl_keyboard, wl_pointer, wl_region, wl_seat, wl_shm,
        wl_shm_pool, wl_surface,
    },
};

mod console;
mod output;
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
struct Window {
    app: String,
    pending: Option<wl_buffer::WlBuffer>,
    callbacks: Vec<wl_callback::WlCallback>,
    surface: Option<wl_surface::WlSurface>,
    xdg: Option<xdg_surface::XdgSurface>,
    keyboards: Vec<wl_keyboard::WlKeyboard>,
    pointers: Vec<wl_pointer::WlPointer>,
    configured: bool,
    configure_serial: u32,
    damage: Option<Rect>,
    configure_sent: bool,
    toplevel: Option<xdg_toplevel::XdgToplevel>,
    pixels: Option<Vec<u8>>,
}
#[derive(Default)]
struct State {
    windows: HashMap<ClientId, Window>,
    active: Option<ClientId>,
    pending_app: Option<String>,
    damage: Vec<Rect>,
    cursor_drawn: (f64, f64),
    cursor_dirty: bool,
    frame_count: usize,
    serial: u32,
    pointer: (f64, f64),
    held: HashSet<u16>,
    suppressed: HashSet<u16>,
}
fn diagnostic(message: &str) {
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
            if !(1..=16 * 1024 * 1024).contains(&size) {
                init.post_error(id, 1u32, "invalid pool size");
                return;
            }
            let pool = Pool {
                file: Arc::new(File::from(fd)),
                size: usize::try_from(size).unwrap_or_default(),
            };
            if pool
                .file
                .metadata()
                .map_or(true, |m| m.len() < pool.size as u64)
            {
                init.post_error(id, 1u32, "pool file too short");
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
                let bytes_per_pixel = match format {
                    wayland_server::WEnum::Value(wl_shm::Format::Rgb565) => 2,
                    wayland_server::WEnum::Value(
                        wl_shm::Format::Argb8888 | wl_shm::Format::Xrgb8888,
                    ) => 4,
                    _ => {
                        init.post_error(id, 0u32, "unsupported pixel format");
                        return;
                    }
                };
                if offset < 0 || width != 1024 || height != 768 || stride != 1024 * bytes_per_pixel
                {
                    init.post_error(
                        id,
                        0u32,
                        "only fullscreen 1024x768 buffers with packed stride supported",
                    );
                    return;
                }
                let stride = usize::try_from(stride).unwrap_or_default();
                let offset = usize::try_from(offset).unwrap_or(usize::MAX);
                if offset
                    .checked_add(stride * 768)
                    .is_none_or(|end| end > pool.size)
                {
                    init.post_error(id, 1u32, "buffer exceeds pool");
                    return;
                }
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
                    init.post_error(id, 0u32, "unknown session");
                    return;
                };
                if window.xdg.is_some() {
                    init.post_error(id, 0u32, "one surface per app supported");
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
                init.post_error(id, 0u32, "popups unsupported");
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
                if let Ok(file) = File::open("/dev/null") {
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
            wl_seat::Request::GetTouch { id } => init.post_error(id, 0u32, "touch not advertised"),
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
mod input;
struct Running {
    child: std::process::Child,
}
impl Drop for Running {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}
fn spawn_app(app: &str) -> io::Result<Running> {
    let child = std::process::Command::new("/bin/hatos-ui")
        .env("XDG_RUNTIME_DIR", "/run/hatos")
        .env("WAYLAND_DISPLAY", "wayland-0")
        .env("HATOS_UI_BACKEND", "wayland")
        .env("HATOS_APP_ID", app)
        .spawn()?;
    diagnostic(&format!("APP START: {app} pid={}", child.id()));
    Ok(Running { child })
}
fn status_file(apps: &HashMap<String, Running>) -> io::Result<()> {
    use std::fmt::Write as _;
    let mut text = String::new();
    for (id, app) in apps {
        let _ = writeln!(text, "{id} {}", app.child.id());
    }
    std::fs::write("/run/hatos/running.tmp", text)?;
    std::fs::rename("/run/hatos/running.tmp", "/run/hatos/running")
}
fn launch_requests(
    control: &UnixDatagram,
    apps: &mut HashMap<String, Running>,
    state: &mut State,
) -> io::Result<()> {
    let mut request = [0u8; 128];
    while let Ok(size) = control.recv(&mut request) {
        let Ok(id) = std::str::from_utf8(&request[..size]) else {
            continue;
        };
        if id != "launcher" && hatos_apps::find(id).is_none() {
            diagnostic("APP REJECT: unknown application");
            continue;
        }
        if state.focus_app(id) {
            diagnostic(&format!("APP RESUME: {id}"));
        } else {
            if !apps.contains_key(id) {
                apps.insert(id.to_string(), spawn_app(id)?);
                status_file(apps)?;
            }
            state.pending_app = Some(id.to_string());
        }
    }
    Ok(())
}
fn reap_apps(apps: &mut HashMap<String, Running>, state: &mut State) -> io::Result<()> {
    let mut exited = Vec::new();
    for (id, running) in apps.iter_mut() {
        if let Some(status) = running.child.try_wait()? {
            diagnostic(&format!("APP EXIT: {id} {status}"));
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
            apps.insert(id, spawn_app("launcher")?);
            state.pending_app = Some("launcher".into());
        }
        status_file(apps)?;
    }
    Ok(())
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
            slot.insert(file);
        }
    }
}

fn session_ready(apps: &HashMap<String, Running>) -> Result<(), Box<dyn std::error::Error>> {
    status_file(apps)?;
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
    handle.create_global::<State, wl_compositor::WlCompositor, _>(4, ());
    handle.create_global::<State, wl_shm::WlShm, _>(1, ());
    handle.create_global::<State, wl_seat::WlSeat, _>(7, ());
    handle.create_global::<State, xdg_wm_base::XdgWmBase, _>(1, ());
    let mut state = State {
        pointer: (512.0, 384.0),
        pending_app: Some("launcher".into()),
        ..State::default()
    };
    let mut fb = output::Framebuffer::open()?;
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
                state.windows.insert(
                    client.id(),
                    Window {
                        app: app.clone(),
                        ..Window::default()
                    },
                );
            } else {
                return Err(io::Error::other("unexpected Wayland client PID").into());
            }
        }
        launch_requests(&control, &mut apps, &mut state)?;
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
        reap_apps(&mut apps, &mut state)?;
        let mut fds = vec![listener.as_fd(), control.as_fd(), display.as_fd()];
        fds.extend(input.values().map(AsFd::as_fd));
        hatos_graphics::wait_for_input(&fds, Duration::from_millis(100))?;
    }
}
