//! Minimal single-client, fullscreen xdg-shell compositor with `wl_shm` presentation.
use std::{
    fs::{File, OpenOptions},
    io::{self, Read, Seek, SeekFrom, Write},
    os::{
        fd::AsFd,
        unix::{
            fs::{FileExt, OpenOptionsExt, PermissionsExt},
            net::UnixListener,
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
    protocol::{
        wl_buffer, wl_callback, wl_compositor, wl_keyboard, wl_region, wl_seat, wl_shm,
        wl_shm_pool, wl_surface,
    },
};

mod console;
const WIDTH: usize = 1024;
const HEIGHT: usize = 768;
#[derive(Clone)]
struct Pool {
    file: Arc<File>,
    size: usize,
}
#[derive(Clone)]
struct Buffer {
    pool: Pool,
    offset: usize,
    width: usize,
    height: usize,
    stride: usize,
}
#[derive(Default)]
struct State {
    pending: Option<wl_buffer::WlBuffer>,
    callbacks: Vec<wl_callback::WlCallback>,
    surface: Option<wl_surface::WlSurface>,
    xdg: Option<xdg_surface::XdgSurface>,
    keyboards: Vec<wl_keyboard::WlKeyboard>,
    configured: bool,
    configure_sent: bool,
    toplevel: Option<xdg_toplevel::XdgToplevel>,
    frame: Option<Vec<u8>>,
    frame_count: usize,
    serial: u32,
}
fn diagnostic(message: &str) {
    eprintln!("{message}");
    if let Ok(mut serial) = OpenOptions::new().write(true).open("/dev/ttyAMA0") {
        let _ = writeln!(serial, "{message}");
    }
}
impl State {
    fn present(&mut self, buffer: &wl_buffer::WlBuffer) -> io::Result<()> {
        let data = buffer
            .data::<Buffer>()
            .ok_or_else(|| io::Error::other("missing buffer data"))?;
        let mut src = vec![0; data.stride * data.height];
        data.pool.file.read_exact_at(&mut src, data.offset as u64)?;
        let mut dst = Vec::with_capacity(WIDTH * HEIGHT * 2);
        for y in 0..HEIGHT {
            for x in 0..WIDTH {
                let color = if x < data.width && y < data.height {
                    let at = y * data.stride + x * 4;
                    (u16::from(src[at + 2] >> 3) << 11)
                        | (u16::from(src[at + 1] >> 2) << 5)
                        | u16::from(src[at] >> 3)
                } else {
                    0
                };
                dst.extend_from_slice(&color.to_le_bytes());
            }
        }
        self.frame = Some(dst);
        self.frame_count += 1;
        if self.frame_count == 1 {
            diagnostic("WAYLAND FRAME PRESENTED: xdg-shell wl_shm 1024x768");
        }
        Ok(())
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
    o.format(wl_shm::Format::Argb8888);
    o.format(wl_shm::Format::Xrgb8888);
});
global!(
    xdg_wm_base::XdgWmBase,
    |_: &mut State, _: xdg_wm_base::XdgWmBase| {}
);
global!(wl_seat::WlSeat, |_: &mut State, o: wl_seat::WlSeat| {
    o.capabilities(wl_seat::Capability::Keyboard);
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
                let valid = offset >= 0
                    && width == 1024
                    && height == 768
                    && stride == 4096
                    && matches!(
                        format,
                        wayland_server::WEnum::Value(
                            wl_shm::Format::Argb8888 | wl_shm::Format::Xrgb8888
                        )
                    );
                if !valid {
                    init.post_error(id, 0u32, "only fullscreen 1024x768 XRGB/ARGB8888 supported");
                    return;
                }
                let offset = usize::try_from(offset).unwrap_or(usize::MAX);
                if offset
                    .checked_add(4096 * 768)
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
                        width: WIDTH,
                        height: HEIGHT,
                        stride: 4096,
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
        _: &Client,
        obj: &wl_surface::WlSurface,
        req: wl_surface::Request,
        (): &(),
        _: &DisplayHandle,
        init: &mut DataInit<'_, Self>,
    ) {
        match req {
            wl_surface::Request::Attach { buffer, .. } => state.pending = buffer,
            wl_surface::Request::Frame { callback } => {
                let cb = init.init(callback, ());
                state.callbacks.push(cb);
            }
            wl_surface::Request::Commit => {
                if !state.configure_sent
                    && state.pending.is_none()
                    && let (Some(top), Some(xdg)) = (&state.toplevel, &state.xdg)
                {
                    top.configure(1024, 768, vec![]);
                    xdg.configure(1);
                    state.configure_sent = true;
                }
                if let Some(buffer) = state.pending.take() {
                    if !state.configured {
                        obj.post_error(3u32, "buffer committed before configure ack");
                        return;
                    }
                    if let Err(error) = state.present(&buffer) {
                        obj.post_error(2u32, error.to_string());
                    }
                    buffer.release();
                }
                for cb in state.callbacks.drain(..) {
                    cb.done(0);
                }
            }
            _ => {}
        }
    }
}
impl Dispatch<xdg_wm_base::XdgWmBase, ()> for State {
    fn request(
        state: &mut Self,
        _: &Client,
        _: &xdg_wm_base::XdgWmBase,
        req: xdg_wm_base::Request,
        (): &(),
        _: &DisplayHandle,
        init: &mut DataInit<'_, Self>,
    ) {
        match req {
            xdg_wm_base::Request::GetXdgSurface { id, surface } => {
                state.surface = Some(surface);
                state.xdg = Some(init.init(id, ()));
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
        _: &Client,
        _: &xdg_surface::XdgSurface,
        req: xdg_surface::Request,
        (): &(),
        _: &DisplayHandle,
        init: &mut DataInit<'_, Self>,
    ) {
        match req {
            xdg_surface::Request::GetToplevel { id } => {
                state.toplevel = Some(init.init(id, ()));
            }
            xdg_surface::Request::AckConfigure { serial: 1 } => {
                state.configured = true;
                if let Some(surface) = &state.surface {
                    for keyboard in &state.keyboards {
                        keyboard.enter(1, surface, vec![]);
                    }
                }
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
        _: &Client,
        _: &wl_seat::WlSeat,
        req: wl_seat::Request,
        (): &(),
        _: &DisplayHandle,
        init: &mut DataInit<'_, Self>,
    ) {
        match req {
            wl_seat::Request::GetKeyboard { id } => {
                let keyboard = init.init(id, ());
                if let Ok(file) = File::open("/dev/null") {
                    keyboard.keymap(wl_keyboard::KeymapFormat::NoKeymap, file.as_fd(), 0);
                }
                keyboard.repeat_info(25, 500);
                if state.configured
                    && let Some(surface) = &state.surface
                {
                    keyboard.enter(1, surface, vec![]);
                }
                state.keyboards.push(keyboard);
            }
            wl_seat::Request::GetPointer { id } => {
                init.post_error(id, 0u32, "pointer not advertised");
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
ignore!(xdg_toplevel::XdgToplevel, ());
ignore!(xdg_positioner::XdgPositioner, ());
fn main() -> Result<(), Box<dyn std::error::Error>> {
    console::graphics_mode()?;
    std::fs::create_dir_all("/run/hatos")?;
    std::fs::set_permissions("/run/hatos", std::fs::Permissions::from_mode(0o700))?;
    let socket = "/run/hatos/wayland-0";
    if let Err(e) = std::fs::remove_file(socket)
        && e.kind() != io::ErrorKind::NotFound
    {
        return Err(e.into());
    }
    let listener = UnixListener::bind(socket)?;
    listener.set_nonblocking(true)?;
    let mut display = Display::<State>::new()?;
    let handle = display.handle();
    handle.create_global::<State, wl_compositor::WlCompositor, _>(4, ());
    handle.create_global::<State, wl_shm::WlShm, _>(1, ());
    handle.create_global::<State, wl_seat::WlSeat, _>(7, ());
    handle.create_global::<State, xdg_wm_base::XdgWmBase, _>(1, ());
    let mut state = State::default();
    let mut fb = OpenOptions::new().write(true).open("/dev/fb0")?;
    diagnostic("WAYLAND COMPOSITOR READY: /run/hatos/wayland-0");
    let mut child = std::process::Command::new("/bin/hatos-ui")
        .env("XDG_RUNTIME_DIR", "/run/hatos")
        .env("WAYLAND_DISPLAY", "wayland-0")
        .env("HATOS_UI_BACKEND", "wayland")
        .spawn()?;
    let start = Instant::now();
    let mut input = Vec::<File>::new();
    let mut accepted = false;
    loop {
        if !accepted && let Ok((stream, _)) = listener.accept() {
            display.handle().insert_client(stream, Arc::new(()))?;
            accepted = true;
        }
        display.dispatch_clients(&mut state)?;
        if let Some(bytes) = state.frame.take() {
            fb.seek(SeekFrom::Start(0))?;
            fb.write_all(&bytes)?;
        }
        if input.is_empty()
            && let Ok(entries) = std::fs::read_dir("/dev/input")
        {
            input = entries
                .flatten()
                .filter(|e| e.file_name().to_string_lossy().starts_with("event"))
                .filter_map(|e| {
                    OpenOptions::new()
                        .read(true)
                        .custom_flags(2048)
                        .open(e.path())
                        .ok()
                })
                .collect();
        }
        for file in &mut input {
            let mut event = [0u8; 24];
            while let Ok(24) = file.read(&mut event) {
                if u16::from_ne_bytes([event[16], event[17]]) != 1 {
                    continue;
                }
                let code = u16::from_ne_bytes([event[18], event[19]]);
                let value = i32::from_ne_bytes(event[20..24].try_into()?);
                state.serial = state.serial.wrapping_add(1);
                for key in &state.keyboards {
                    key.key(
                        state.serial,
                        u32::try_from(start.elapsed().as_millis()).unwrap_or(u32::MAX),
                        u32::from(code),
                        if value == 0 {
                            wl_keyboard::KeyState::Released
                        } else {
                            wl_keyboard::KeyState::Pressed
                        },
                    );
                }
            }
        }
        display.flush_clients()?;
        if let Some(status) = child.try_wait()? {
            return Err(io::Error::other(format!("Slint client exited: {status}")).into());
        }
        std::thread::sleep(Duration::from_millis(8));
    }
}
