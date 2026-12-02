//! Slint software-renderer adapter using standard Wayland `wl_shm` and xdg-shell.
use slint::platform::{
    Platform, WindowAdapter,
    software_renderer::{MinimalSoftwareWindow, RepaintBufferType, Rgb565Pixel},
};
use std::{
    cell::RefCell,
    fs::{File, OpenOptions},
    io::{self, Seek, SeekFrom, Write},
    os::{fd::AsFd, unix::net::UnixStream},
    rc::Rc,
    time::{Duration, Instant},
};
use wayland_client::{
    Connection, Dispatch, QueueHandle,
    protocol::{
        wl_buffer, wl_compositor, wl_keyboard, wl_registry, wl_seat, wl_shm, wl_shm_pool,
        wl_surface,
    },
};
use wayland_protocols::xdg::shell::client::{xdg_surface, xdg_toplevel, xdg_wm_base};
struct Client {
    window: Rc<MinimalSoftwareWindow>,
    compositor: Option<wl_compositor::WlCompositor>,
    shm: Option<wl_shm::WlShm>,
    wm: Option<xdg_wm_base::XdgWmBase>,
    surface: Option<wl_surface::WlSurface>,
    configured: bool,
    busy: bool,
    shift: bool,
}
impl Dispatch<wl_registry::WlRegistry, ()> for Client {
    fn event(
        state: &mut Self,
        registry: &wl_registry::WlRegistry,
        event: wl_registry::Event,
        (): &(),
        _: &Connection,
        q: &QueueHandle<Self>,
    ) {
        if let wl_registry::Event::Global {
            name,
            interface,
            version,
        } = event
        {
            match interface.as_str() {
                "wl_compositor" => {
                    state.compositor = Some(registry.bind(name, version.min(4), q, ()));
                }
                "wl_shm" => state.shm = Some(registry.bind(name, 1, q, ())),
                "xdg_wm_base" => state.wm = Some(registry.bind(name, 1, q, ())),
                "wl_seat" => {
                    let _: wl_seat::WlSeat = registry.bind(name, version.min(7), q, ());
                }
                _ => {}
            }
        }
    }
}
impl Dispatch<wl_seat::WlSeat, ()> for Client {
    fn event(
        _: &mut Self,
        seat: &wl_seat::WlSeat,
        event: wl_seat::Event,
        (): &(),
        _: &Connection,
        q: &QueueHandle<Self>,
    ) {
        if let wl_seat::Event::Capabilities {
            capabilities: wayland_client::WEnum::Value(caps),
        } = event
            && caps.contains(wl_seat::Capability::Keyboard)
        {
            seat.get_keyboard(q, ());
        }
    }
}
impl Dispatch<wl_keyboard::WlKeyboard, ()> for Client {
    fn event(
        state: &mut Self,
        _: &wl_keyboard::WlKeyboard,
        event: wl_keyboard::Event,
        (): &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let wl_keyboard::Event::Key {
            key,
            state: wayland_client::WEnum::Value(pressed),
            ..
        } = event
        {
            let down = pressed == wl_keyboard::KeyState::Pressed;
            if key == 42 || key == 54 {
                state.shift = down;
                return;
            }
            if let Ok(key) = u16::try_from(key)
                && let Some(text) = crate::display::key_text(key, state.shift)
            {
                state.window.dispatch_event(if down {
                    slint::platform::WindowEvent::KeyPressed { text: text.into() }
                } else {
                    slint::platform::WindowEvent::KeyReleased { text: text.into() }
                });
            }
        }
    }
}
impl Dispatch<xdg_wm_base::XdgWmBase, ()> for Client {
    fn event(
        _: &mut Self,
        wm: &xdg_wm_base::XdgWmBase,
        event: xdg_wm_base::Event,
        (): &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let xdg_wm_base::Event::Ping { serial } = event {
            wm.pong(serial);
        }
    }
}
impl Dispatch<xdg_surface::XdgSurface, ()> for Client {
    fn event(
        state: &mut Self,
        surface: &xdg_surface::XdgSurface,
        event: xdg_surface::Event,
        (): &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let xdg_surface::Event::Configure { serial } = event {
            surface.ack_configure(serial);
            state.configured = true;
            state.window.request_redraw();
        }
    }
}
impl Dispatch<wl_buffer::WlBuffer, ()> for Client {
    fn event(
        state: &mut Self,
        _: &wl_buffer::WlBuffer,
        event: wl_buffer::Event,
        (): &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let wl_buffer::Event::Release = event {
            state.busy = false;
        }
    }
}
wayland_client::delegate_noop!(Client: ignore wl_compositor::WlCompositor);
wayland_client::delegate_noop!(Client: ignore wl_surface::WlSurface);
wayland_client::delegate_noop!(Client: ignore wl_shm::WlShm);
wayland_client::delegate_noop!(Client: ignore wl_shm_pool::WlShmPool);
wayland_client::delegate_noop!(Client: ignore xdg_toplevel::XdgToplevel);
struct Backend {
    connection: Connection,
    queue: RefCell<wayland_client::EventQueue<Client>>,
    state: RefCell<Client>,
    start: Instant,
    memory: RefCell<File>,
    buffer: wl_buffer::WlBuffer,
    _xdg: xdg_surface::XdgSurface,
    _top: xdg_toplevel::XdgToplevel,
}
fn platform_error(error: impl std::fmt::Display) -> slint::PlatformError {
    format!("Wayland: {error}").into()
}
impl Platform for Backend {
    fn create_window_adapter(&self) -> Result<Rc<dyn WindowAdapter>, slint::PlatformError> {
        Ok(self.state.borrow().window.clone())
    }
    fn duration_since_start(&self) -> Duration {
        self.start.elapsed()
    }
    fn run_event_loop(&self) -> Result<(), slint::PlatformError> {
        let mut pixels = vec![Rgb565Pixel::default(); 1024 * 768];
        loop {
            slint::platform::update_timers_and_animations();
            {
                let mut queue = self.queue.borrow_mut();
                queue
                    .dispatch_pending(&mut self.state.borrow_mut())
                    .map_err(platform_error)?;
                if let Some(guard) = self.connection.prepare_read() {
                    match guard.read() {
                        Ok(_) => {}
                        Err(wayland_client::backend::WaylandError::Io(e))
                            if e.kind() == io::ErrorKind::WouldBlock => {}
                        Err(e) => return Err(platform_error(e)),
                    }
                }
                queue
                    .dispatch_pending(&mut self.state.borrow_mut())
                    .map_err(platform_error)?;
            }
            // Drop the state borrow before rendering: Slint callbacks may process commands.
            let ready = {
                let state = self.state.borrow();
                state.configured && !state.busy
            };
            if ready {
                let window = self.state.borrow().window.clone();
                let mut rendered = false;
                window.draw_if_needed(|renderer| {
                    renderer.render(&mut pixels, 1024);
                    let bytes: Vec<u8> = pixels
                        .iter()
                        .flat_map(|p| [p.blue(), p.green(), p.red(), 255])
                        .collect();
                    let mut file = self.memory.borrow_mut();
                    if let Err(e) = file
                        .seek(SeekFrom::Start(0))
                        .and_then(|_| file.write_all(&bytes))
                    {
                        eprintln!("wl_shm: {e}");
                        return;
                    }
                    let state = self.state.borrow();
                    if let Some(surface) = &state.surface {
                        surface.attach(Some(&self.buffer), 0, 0);
                        surface.damage_buffer(0, 0, 1024, 768);
                        surface.commit();
                        rendered = true;
                    }
                });
                if rendered {
                    self.state.borrow_mut().busy = true;
                }
            }
            self.connection.flush().map_err(platform_error)?;
            std::thread::sleep(Duration::from_millis(8));
        }
    }
}
pub fn install() -> Result<(), Box<dyn std::error::Error>> {
    let runtime = std::env::var("XDG_RUNTIME_DIR")?;
    let name = std::env::var("WAYLAND_DISPLAY")?;
    let socket = UnixStream::connect(std::path::Path::new(&runtime).join(name))?;
    socket.set_nonblocking(true)?;
    let connection = Connection::from_socket(socket)?;
    let mut queue = connection.new_event_queue::<Client>();
    let q = queue.handle();
    connection.display().get_registry(&q, ());
    let window = MinimalSoftwareWindow::new(RepaintBufferType::ReusedBuffer);
    window.set_size(slint::PhysicalSize::new(1024, 768));
    let mut state = Client {
        window,
        compositor: None,
        shm: None,
        wm: None,
        surface: None,
        configured: false,
        busy: false,
        shift: false,
    };
    queue.roundtrip(&mut state)?;
    let compositor = state.compositor.as_ref().ok_or("missing wl_compositor")?;
    let shm = state.shm.as_ref().ok_or("missing wl_shm")?;
    let wm = state.wm.as_ref().ok_or("missing xdg_wm_base")?;
    let surface = compositor.create_surface(&q, ());
    let xdg = wm.get_xdg_surface(&surface, &q, ());
    let top = xdg.get_toplevel(&q, ());
    top.set_title("HATOS Slint Console".into());
    top.set_app_id("org.hatos.console".into());
    surface.commit();
    let path = std::path::Path::new(&runtime).join(format!("buffer-{}", std::process::id()));
    let memory = OpenOptions::new()
        .read(true)
        .write(true)
        .create_new(true)
        .open(&path)?;
    std::fs::remove_file(path)?;
    memory.set_len(1024 * 768 * 4)?;
    let pool = shm.create_pool(memory.as_fd(), 1024 * 768 * 4, &q, ());
    let buffer = pool.create_buffer(0, 1024, 768, 4096, wl_shm::Format::Xrgb8888, &q, ());
    pool.destroy();
    state.surface = Some(surface);
    slint::platform::set_platform(Box::new(Backend {
        connection,
        queue: RefCell::new(queue),
        state: RefCell::new(state),
        start: Instant::now(),
        memory: RefCell::new(memory),
        buffer,
        _xdg: xdg,
        _top: top,
    }))?;
    Ok(())
}
