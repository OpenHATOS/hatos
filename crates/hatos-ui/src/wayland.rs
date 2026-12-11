//! Wayland software rendering via standard `wl_shm` and xdg-shell.
use crate::{input, shell::Shell};
use iced_core::{Event, Point, keyboard, window};
use std::{
    fs::{File, OpenOptions},
    io::{self},
    ops::Range,
    os::{
        fd::AsFd,
        unix::{fs::FileExt, net::UnixStream},
    },
    time::{Duration, Instant},
};
use wayland_client::{
    Connection, Dispatch, QueueHandle,
    protocol::{
        wl_buffer, wl_compositor, wl_keyboard, wl_pointer, wl_registry, wl_seat, wl_shm,
        wl_shm_pool, wl_surface,
    },
};
use wayland_protocols::xdg::shell::client::{xdg_surface, xdg_toplevel, xdg_wm_base};
#[derive(Clone, Copy, PartialEq, Eq)]
enum FrameState {
    Initial,
    Available,
    InFlight,
}
struct Client {
    shell: Shell,
    activation_epoch: u64,
    compositor: Option<wl_compositor::WlCompositor>,
    shm: Option<wl_shm::WlShm>,
    shm_format: wl_shm::Format,
    wm: Option<xdg_wm_base::XdgWmBase>,
    surface: Option<wl_surface::WlSurface>,
    configured: bool,
    active: bool,
    frames: [FrameState; 2],
    modifiers: crate::display::Modifiers,
    pointer: Point,
    telemetry: hatos_otel::Telemetry,
    latency: crate::latency::ClientTracker,
    /// Histogram label: the app id, leaked once at start-up.
    app: &'static str,
    /// The last toplevel configure activated this window; its xdg serial is a switch.
    activating: bool,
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
        {
            if caps.contains(wl_seat::Capability::Keyboard) {
                seat.get_keyboard(q, ());
            }
            if caps.contains(wl_seat::Capability::Pointer) {
                seat.get_pointer(q, ());
            }
        }
    }
}
fn toplevel_active(states: &[u8]) -> bool {
    states
        .as_chunks::<4>()
        .0
        .iter()
        .any(|bytes| u32::from_ne_bytes(*bytes) == u32::from(xdg_toplevel::State::Activated))
}
fn activation(previously_active: bool, states: &[u8]) -> (bool, bool) {
    let active = toplevel_active(states);
    (active, active && !previously_active)
}

fn frame_ready(configured: bool, frame: FrameState, active: bool) -> bool {
    configured && frame != FrameState::InFlight && (active || frame == FrameState::Initial)
}

fn idle_timeout(active: bool, next_timer: impl FnOnce() -> Option<Duration>) -> Duration {
    let ceiling = Duration::from_secs(3600);
    if active {
        next_timer().unwrap_or(ceiling).min(ceiling)
    } else {
        ceiling
    }
}

fn damage_span(
    x: i32,
    y: i32,
    width: u32,
    height: u32,
) -> Option<(hatos_graphics::Rect, Range<usize>)> {
    let rect = hatos_graphics::Rect::clip(
        x,
        y,
        i32::try_from(width).unwrap_or(1024),
        i32::try_from(height).unwrap_or(768),
    )?;
    let start = rect.y * 2048;
    let end = start + rect.height * 2048;
    Some((rect, start..end))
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
        match event {
            wl_keyboard::Event::Enter { .. } | wl_keyboard::Event::Leave { .. } => {
                input::reset_modifiers(&mut state.modifiers);
                state
                    .shell
                    .push(Event::Keyboard(keyboard::Event::ModifiersChanged(
                        keyboard::Modifiers::empty(),
                    )));
            }
            wl_keyboard::Event::Key {
                serial,
                key,
                state: wayland_client::WEnum::Value(pressed),
                ..
            } => {
                if pressed == wl_keyboard::KeyState::Pressed
                    && !u16::try_from(key).is_ok_and(hatos_otel::is_modifier_key)
                {
                    state.latency.key(serial, hatos_otel::monotonic_ns());
                }
                if let Ok(code) = u16::try_from(key) {
                    state.shell.evdev_key(
                        code,
                        pressed == wl_keyboard::KeyState::Pressed,
                        &mut state.modifiers,
                    );
                }
            }
            _ => {}
        }
    }
}

impl Dispatch<wl_pointer::WlPointer, ()> for Client {
    fn event(
        state: &mut Self,
        _: &wl_pointer::WlPointer,
        event: wl_pointer::Event,
        (): &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let Some(event) = input::pointer_event(event, &mut state.pointer) {
            state.shell.push(event);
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
            if std::mem::take(&mut state.activating) {
                state.latency.configured(serial, hatos_otel::monotonic_ns());
            }
        }
    }
}
impl Dispatch<xdg_toplevel::XdgToplevel, ()> for Client {
    fn event(
        state: &mut Self,
        _: &xdg_toplevel::XdgToplevel,
        event: xdg_toplevel::Event,
        (): &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let xdg_toplevel::Event::Configure { states, .. } = event {
            let (active, bump) = activation(state.active, &states);
            if bump {
                state.activation_epoch = state.activation_epoch.wrapping_add(1);
            }
            state.activating = bump;
            if state.active != active {
                state.shell.push(Event::Window(if active {
                    window::Event::Focused
                } else {
                    window::Event::Unfocused
                }));
            }
            state.active = active;
        }
    }
}
impl Dispatch<wl_buffer::WlBuffer, usize> for Client {
    fn event(
        state: &mut Self,
        _: &wl_buffer::WlBuffer,
        event: wl_buffer::Event,
        slot: &usize,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let wl_buffer::Event::Release = event {
            state.frames[*slot] = FrameState::Available;
        }
    }
}
wayland_client::delegate_noop!(Client: ignore wl_compositor::WlCompositor);
wayland_client::delegate_noop!(Client: ignore wl_surface::WlSurface);
impl Dispatch<wl_shm::WlShm, ()> for Client {
    fn event(
        state: &mut Self,
        _: &wl_shm::WlShm,
        event: wl_shm::Event,
        (): &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let wl_shm::Event::Format {
            format: wayland_client::WEnum::Value(wl_shm::Format::Rgb565),
        } = event
        {
            state.shm_format = wl_shm::Format::Rgb565;
        }
    }
}
wayland_client::delegate_noop!(Client: ignore wl_shm_pool::WlShmPool);
fn wayland_error(error: impl std::fmt::Display) -> io::Error {
    io::Error::other(format!("Wayland: {error}"))
}

fn run_loop(
    connection: &Connection,
    mut queue: wayland_client::EventQueue<Client>,
    mut state: Client,
    memory: &File,
    buffers: &[wl_buffer::WlBuffer; 2],
    buffer_size: usize,
) -> io::Result<()> {
    let mut last_presented = None;
    let mut converted = Vec::new();
    let full_damage = [hatos_graphics::Rect {
        x: 0,
        y: 0,
        width: 1024,
        height: 768,
    }];
    loop {
        queue.dispatch_pending(&mut state).map_err(wayland_error)?;
        if let Some(guard) = connection.prepare_read() {
            match guard.read() {
                Ok(_) => {}
                Err(wayland_client::backend::WaylandError::Io(error))
                    if error.kind() == io::ErrorKind::WouldBlock => {}
                Err(error) => return Err(wayland_error(error)),
            }
        }
        queue.dispatch_pending(&mut state).map_err(wayland_error)?;
        let now = Instant::now();
        let update_start_ns = hatos_otel::monotonic_ns();
        state.shell.poll(now, state.active, state.activation_epoch);
        if (state.active || last_presented.is_none())
            && let Some(slot) = state
                .frames
                .iter()
                .position(|&frame| frame_ready(state.configured, frame, state.active))
            && let Some(surface) = &state.surface
        {
            let damage = state.shell.frame();
            let render_end_ns = hatos_otel::monotonic_ns();
            // A different slot may contain an older frame. Initialize it
            // from the complete canvas before attaching it.
            let transfer = if !damage.is_empty() && last_presented != Some(slot) {
                &full_damage[..]
            } else {
                &damage[..]
            };
            if write_damage(
                memory,
                surface,
                state.shell.pixels(),
                transfer,
                state.shm_format == wl_shm::Format::Rgb565,
                slot * buffer_size,
                &mut converted,
            )? {
                surface.attach(Some(&buffers[slot]), 0, 0);
                surface.commit();
                state.frames[slot] = FrameState::InFlight;
                last_presented = Some(slot);
                let commit_ns = hatos_otel::monotonic_ns();
                let answered = state
                    .latency
                    .frame(update_start_ns, render_end_ns, commit_ns);
                crate::latency::record_frame(
                    &state.telemetry,
                    state.app,
                    &answered,
                    update_start_ns,
                    render_end_ns,
                    commit_ns,
                    crate::latency::damage_pixels(&damage),
                );
            }
        }
        connection.flush().map_err(wayland_error)?;
        let timeout = idle_timeout(state.active, || state.shell.next_deadline(now));
        state.shell.wait_for_input(connection.as_fd(), timeout)?;
    }
}

fn write_damage(
    memory: &File,
    surface: &wl_surface::WlSurface,
    pixels: &[u16],
    damage: &[hatos_graphics::Rect],
    rgb565: bool,
    buffer_offset: usize,
    converted: &mut Vec<u32>,
) -> io::Result<bool> {
    let bytes: &[u8] = bytemuck::cast_slice(pixels);
    let mut damaged = false;
    for rect in damage {
        let x = i32::try_from(rect.x).unwrap_or(i32::MAX);
        let y = i32::try_from(rect.y).unwrap_or(i32::MAX);
        let width = u32::try_from(rect.width).unwrap_or(u32::MAX);
        let height = u32::try_from(rect.height).unwrap_or(u32::MAX);
        if let Some((rect, span)) = damage_span(x, y, width, height) {
            let start = span.start;
            if rgb565 {
                memory.write_all_at(&bytes[span], (buffer_offset + start) as u64)?;
            } else {
                converted.clear();
                converted.extend(
                    pixels[span.start / 2..span.end / 2]
                        .iter()
                        .map(|&pixel| rgb565_to_xrgb8888(pixel)),
                );
                memory.write_all_at(
                    bytemuck::cast_slice(converted),
                    (buffer_offset + start * 2) as u64,
                )?;
            }
            surface.damage_buffer(
                x,
                y,
                i32::try_from(rect.width).unwrap_or_default(),
                i32::try_from(rect.height).unwrap_or_default(),
            );
            damaged = true;
        }
    }
    Ok(damaged)
}

pub fn run(shell: Shell, app_id: &str) -> io::Result<()> {
    let runtime = hatos_xdg::BaseDirs::from_env()
        .runtime_dir
        .ok_or_else(|| wayland_error("missing or invalid XDG_RUNTIME_DIR"))?;
    let name = std::env::var("WAYLAND_DISPLAY").map_err(wayland_error)?;
    if !hatos_xdg::is_valid_wayland_display(&name) {
        return Err(wayland_error("invalid WAYLAND_DISPLAY"));
    }
    let socket = hatos_xdg::wayland_socket_path(&runtime, &name);
    run_connected(shell, app_id, &runtime, UnixStream::connect(socket)?)
}

/// Expands one RGB565 pixel to XRGB8888, replicating the high bits so that
/// full-scale channels stay full scale.
fn rgb565_to_xrgb8888(pixel: u16) -> u32 {
    let red = u32::from(pixel >> 11);
    let green = u32::from(pixel >> 5 & 63);
    let blue = u32::from(pixel & 31);
    ((red << 3 | red >> 2) << 16) | ((green << 2 | green >> 4) << 8) | (blue << 3 | blue >> 2)
}

fn shared_buffer(runtime: &std::path::Path) -> io::Result<File> {
    #[cfg(target_os = "linux")]
    match nix::sys::memfd::memfd_create(c"hatos-ui", nix::sys::memfd::MFdFlags::MFD_CLOEXEC) {
        Ok(fd) => return Ok(File::from(fd)),
        Err(nix::errno::Errno::ENOSYS) => {}
        Err(error) => return Err(error.into()),
    }
    unlinked_buffer(runtime)
}

/// Creates the buffer as a file in the runtime directory and unlinks it, for
/// kernels without `memfd_create`.
fn unlinked_buffer(runtime: &std::path::Path) -> io::Result<File> {
    let path = runtime.join(format!("buffer-{}", std::process::id()));
    let memory = OpenOptions::new()
        .read(true)
        .write(true)
        .create_new(true)
        .open(&path)?;
    std::fs::remove_file(path)?;
    Ok(memory)
}

fn run_connected(
    shell: Shell,
    app_id: &str,
    runtime: &std::path::Path,
    socket: UnixStream,
) -> io::Result<()> {
    socket.set_nonblocking(true)?;
    let connection = Connection::from_socket(socket).map_err(wayland_error)?;
    let mut queue = connection.new_event_queue::<Client>();
    let q = queue.handle();
    connection.display().get_registry(&q, ());
    let mut state = Client {
        shell,
        activation_epoch: 0,
        compositor: None,
        shm: None,
        shm_format: wl_shm::Format::Xrgb8888,
        wm: None,
        surface: None,
        configured: false,
        active: false,
        frames: [FrameState::Initial; 2],
        modifiers: crate::display::Modifiers::default(),
        pointer: Point::default(),
        telemetry: hatos_otel::Telemetry::init_from_proc_for_app("hatos-ui", app_id),
        latency: crate::latency::ClientTracker::default(),
        app: Box::leak(app_id.to_owned().into_boxed_str()),
        activating: false,
    };
    queue.roundtrip(&mut state).map_err(wayland_error)?;
    // The first roundtrip binds wl_shm. The second receives its formats.
    queue.roundtrip(&mut state).map_err(wayland_error)?;
    let compositor = state
        .compositor
        .as_ref()
        .ok_or_else(|| wayland_error("missing wl_compositor"))?;
    let shm = state
        .shm
        .as_ref()
        .ok_or_else(|| wayland_error("missing wl_shm"))?;
    let wm = state
        .wm
        .as_ref()
        .ok_or_else(|| wayland_error("missing xdg_wm_base"))?;
    let surface = compositor.create_surface(&q, ());
    let xdg = wm.get_xdg_surface(&surface, &q, ());
    let top = xdg.get_toplevel(&q, ());
    top.set_title(format!("HATOS {app_id}"));
    top.set_app_id(format!("org.hatos.{app_id}"));
    surface.commit();
    let memory = shared_buffer(runtime)?;
    let (stride, format) = if state.shm_format == wl_shm::Format::Rgb565 {
        (2048, wl_shm::Format::Rgb565)
    } else {
        (4096, wl_shm::Format::Xrgb8888)
    };
    let size = stride * 768;
    let pool_size = size * 2;
    memory.set_len(u64::try_from(pool_size).expect("positive pool size"))?;
    let pool = shm.create_pool(memory.as_fd(), pool_size, &q, ());
    let buffers = [
        pool.create_buffer(0, 1024, 768, stride, format, &q, 0_usize),
        pool.create_buffer(size, 1024, 768, stride, format, &q, 1_usize),
    ];
    pool.destroy();
    state.surface = Some(surface);
    run_loop(
        &connection,
        queue,
        state,
        &memory,
        &buffers,
        usize::try_from(size).expect("positive buffer size"),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rgb565_expands_to_full_scale_xrgb8888() {
        assert_eq!(rgb565_to_xrgb8888(0), 0);
        assert_eq!(rgb565_to_xrgb8888(0xffff), 0x00ff_ffff);
        assert_eq!(rgb565_to_xrgb8888(0xf800), 0x00ff_0000);
        assert_eq!(rgb565_to_xrgb8888(0x07e0), 0x0000_ff00);
        assert_eq!(rgb565_to_xrgb8888(0x001f), 0x0000_00ff);
        assert_eq!(rgb565_to_xrgb8888(0x8410), 0x0084_8284);
    }

    #[test]
    fn unlinked_buffer_is_writable_and_leaves_no_file() {
        use std::os::unix::fs::FileExt;

        let runtime = std::env::temp_dir().join(format!("hatos-ui-buffer-{}", std::process::id()));
        std::fs::create_dir_all(&runtime).unwrap();
        let memory = unlinked_buffer(&runtime).unwrap();
        memory.write_all_at(b"pixels", 0).unwrap();
        let mut read = [0; 6];
        memory.read_exact_at(&mut read, 0).unwrap();
        assert_eq!(&read, b"pixels");
        assert_eq!(std::fs::read_dir(&runtime).unwrap().count(), 0);
        std::fs::remove_dir(&runtime).unwrap();
    }

    #[test]
    fn launcher_presents_and_accepts_input_over_wayland() {
        use crate::harness::{fixture_env, unix_listener};
        use hatos_compositor::{State, Window, input, register_globals};
        use std::{sync::Arc, thread};
        use wayland_server::Display;

        let dir = tempfile::tempdir().unwrap();
        let runtime = dir.path().to_path_buf();
        let _ = fixture_env(&runtime);
        let socket = unix_listener(&runtime);
        let (server, client) = UnixStream::pair().unwrap();
        let server_socket = server.try_clone().unwrap();
        let mut display = Display::<State>::new().unwrap();
        let handle = display.handle();
        register_globals(&handle);
        let id = display
            .handle()
            .insert_client(server, Arc::new(()))
            .unwrap()
            .id();
        let mut state = State::default();
        let mut window = Window::default();
        window.app = "launcher".to_owned();
        state.windows.insert(id.clone(), window);
        let ui = thread::spawn(move || {
            let (env, _) = fixture_env(&runtime);
            run_connected(
                Shell::with_env("launcher", env),
                "launcher",
                &runtime,
                client,
            )
        });

        wait_for_frame(&mut display, &mut state, 1);
        assert_eq!(state.active.as_ref(), Some(&id));
        let pixels = state.windows[&id].pixels.as_ref().unwrap();
        assert_eq!(pixels.len(), 1024 * 768 * 2);
        assert!(pixels.as_chunks::<2>().0.contains(&[0x38, 0x77]));

        for (kind, code, value) in [
            (3_u16, 0_u16, 3000_i32),
            (3, 1, 9000),
            (1, 108, 1),
            (1, 108, 0),
            (1, 28, 1),
            (1, 28, 0),
        ] {
            let mut event = [0; 24];
            event[16..18].copy_from_slice(&kind.to_ne_bytes());
            event[18..20].copy_from_slice(&code.to_ne_bytes());
            event[20..24].copy_from_slice(&value.to_ne_bytes());
            input::dispatch(&mut state, event, Duration::ZERO);
        }
        wait_for_frame(&mut display, &mut state, 2);
        let mut received = [0; 64];
        let n = socket.recv(&mut received).unwrap();
        assert_eq!(&received[..n], hatos_apps::APPS[2].id.as_bytes());

        server_socket.shutdown(std::net::Shutdown::Both).unwrap();
        assert!(ui.join().unwrap().is_err());
    }

    fn wait_for_frame(
        display: &mut wayland_server::Display<hatos_compositor::State>,
        state: &mut hatos_compositor::State,
        count: usize,
    ) {
        let end = Instant::now() + Duration::from_secs(5);
        loop {
            display.dispatch_clients(state).unwrap();
            display.flush_clients().unwrap();
            if state.frame_count >= count {
                break;
            }
            assert!(Instant::now() < end, "waiting for frame {count}");
            std::thread::sleep(Duration::from_millis(2));
        }
    }

    #[test]
    fn idle_timeout_uses_deadlines_only_while_active() {
        assert_eq!(
            idle_timeout(false, || panic!("timer")),
            Duration::from_secs(3600)
        );
        assert_eq!(idle_timeout(true, || None), Duration::from_secs(3600));
        assert_eq!(
            idle_timeout(true, || Some(Duration::from_millis(5))),
            Duration::from_millis(5)
        );
        assert_eq!(
            idle_timeout(true, || Some(Duration::from_secs(7200))),
            Duration::from_secs(3600)
        );
    }
    #[test]
    fn frame_readiness_allows_the_first_frame_while_inactive() {
        assert!(frame_ready(true, FrameState::Initial, false));
        assert!(frame_ready(true, FrameState::Initial, true));
        assert!(frame_ready(true, FrameState::Available, true));
        assert!(!frame_ready(true, FrameState::Available, false));
        assert!(!frame_ready(true, FrameState::InFlight, true));
        assert!(!frame_ready(true, FrameState::InFlight, false));
        assert!(!frame_ready(false, FrameState::Initial, true));
    }
    #[test]
    fn damage_covers_whole_rows_of_the_buffer() {
        let (_, span) = damage_span(0, 0, 1024, 768).unwrap();
        assert_eq!(span, 0..1_572_864);
        let (rect, span) = damage_span(10, 767, 5, 1).unwrap();
        assert_eq!((rect.x, rect.y, rect.width, rect.height), (10, 767, 5, 1));
        assert_eq!(span, 1_570_816..1_572_864);
    }
    #[test]
    fn activation_bumps_the_epoch_only_on_a_rising_edge() {
        let states = u32::from(xdg_toplevel::State::Activated).to_ne_bytes();
        assert_eq!(activation(false, &states), (true, true));
        assert_eq!(activation(true, &states), (true, false));
        assert_eq!(activation(true, &[]), (false, false));
    }
    #[test]
    fn offscreen_damage_is_skipped() {
        assert!(damage_span(1024, 0, 1, 1).is_none());
        assert!(damage_span(0, 0, 0, 0).is_none());
    }
    #[test]
    fn oversized_damage_falls_back_to_the_display_size_before_clipping() {
        let (rect, span) = damage_span(-100, -100, u32::MAX, u32::MAX).unwrap();
        assert_eq!((rect.x, rect.y, rect.width, rect.height), (0, 0, 924, 668));
        assert_eq!(span, 0..1_368_064);
    }
    #[test]
    fn toplevel_active_handles_odd_lengths() {
        assert!(!toplevel_active(&[]));
        assert!(!toplevel_active(&[4, 0, 0]));
        let mut inactive_with_truncated_activation = 1_u32.to_ne_bytes().to_vec();
        inactive_with_truncated_activation.extend_from_slice(&4_u32.to_ne_bytes()[..3]);
        assert!(!toplevel_active(&inactive_with_truncated_activation));
        let mut states = 1_u32.to_ne_bytes().to_vec();
        states.extend_from_slice(&4_u32.to_ne_bytes());
        states.extend_from_slice(&[1, 2, 3]);
        assert!(toplevel_active(&states));
    }
}
