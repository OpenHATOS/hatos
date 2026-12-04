//! Slint software-renderer adapter using standard Wayland `wl_shm` and xdg-shell.
use slint::platform::{
    Platform, WindowAdapter,
    software_renderer::{MinimalSoftwareWindow, RepaintBufferType, Rgb565Pixel},
};
use std::{
    cell::RefCell,
    fs::{File, OpenOptions},
    io::{self},
    ops::Range,
    os::{
        fd::AsFd,
        unix::{fs::FileExt, net::UnixStream},
    },
    rc::Rc,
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
std::thread_local! {
    static ACTIVE: std::cell::Cell<bool> = const { std::cell::Cell::new(true) };
    static EPOCH: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
}
pub fn activation_epoch() -> u64 {
    EPOCH.with(std::cell::Cell::get)
}
pub fn is_active() -> bool {
    ACTIVE.with(std::cell::Cell::get)
}
#[derive(Clone, Copy, PartialEq, Eq)]
enum FrameState {
    Initial,
    Available,
    InFlight,
}
struct Client {
    window: Rc<MinimalSoftwareWindow>,
    compositor: Option<wl_compositor::WlCompositor>,
    shm: Option<wl_shm::WlShm>,
    wm: Option<xdg_wm_base::XdgWmBase>,
    surface: Option<wl_surface::WlSurface>,
    configured: bool,
    active: bool,
    frame: FrameState,
    modifiers: crate::display::Modifiers,
    pointer: slint::LogicalPosition,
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
/// Translates a key event into a Slint event, or `None` when a modifier or the terminal consumed it.
fn key_event(
    key: u32,
    down: bool,
    modifiers: &mut crate::display::Modifiers,
    terminal_key: impl FnOnce(u16, bool, bool, bool) -> bool,
) -> Option<slint::platform::WindowEvent> {
    let key = u16::try_from(key).ok()?;
    if modifiers.update(key, down) || terminal_key(key, modifiers.shift, modifiers.control, down) {
        return None;
    }
    let text = crate::display::key_text(key, modifiers.shift)?.into();
    Some(if down {
        slint::platform::WindowEvent::KeyPressed { text }
    } else {
        slint::platform::WindowEvent::KeyReleased { text }
    })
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

fn idle_timeout(
    active: bool,
    animating: impl FnOnce() -> bool,
    next_timer: impl FnOnce() -> Option<Duration>,
) -> Duration {
    if !active {
        Duration::from_secs(3600)
    } else if animating() {
        Duration::from_millis(16)
    } else {
        next_timer()
            .unwrap_or(Duration::from_secs(3600))
            .min(Duration::from_secs(3600))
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

#[expect(
    clippy::cast_possible_truncation,
    clippy::needless_pass_by_value,
    reason = "Wayland event dispatch owns the event; coordinates and wheel deltas are display-sized"
)]
fn pointer_event(
    event: wl_pointer::Event,
    pointer: &mut slint::LogicalPosition,
) -> Option<slint::platform::WindowEvent> {
    use slint::platform::{PointerEventButton, WindowEvent};
    match event {
        wl_pointer::Event::Motion {
            surface_x,
            surface_y,
            ..
        } => {
            *pointer = slint::LogicalPosition::new(surface_x as f32, surface_y as f32);
            Some(WindowEvent::PointerMoved { position: *pointer })
        }
        wl_pointer::Event::Button {
            button: 0x110,
            state: wayland_client::WEnum::Value(button),
            ..
        } => Some(if button == wl_pointer::ButtonState::Pressed {
            WindowEvent::PointerPressed {
                position: *pointer,
                button: PointerEventButton::Left,
            }
        } else {
            WindowEvent::PointerReleased {
                position: *pointer,
                button: PointerEventButton::Left,
            }
        }),
        wl_pointer::Event::Axis {
            axis: wayland_client::WEnum::Value(wl_pointer::Axis::VerticalScroll),
            value,
            ..
        } => Some(WindowEvent::PointerScrolled {
            position: *pointer,
            delta_x: 0.0,
            delta_y: -value as f32,
        }),
        _ => None,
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
        if matches!(
            event,
            wl_keyboard::Event::Enter { .. } | wl_keyboard::Event::Leave { .. }
        ) {
            state.modifiers = crate::display::Modifiers::default();
        }
        if let wl_keyboard::Event::Key {
            key,
            state: wayland_client::WEnum::Value(pressed),
            ..
        } = event
            && let Some(event) = key_event(
                key,
                pressed == wl_keyboard::KeyState::Pressed,
                &mut state.modifiers,
                crate::terminal::key,
            )
        {
            state.window.dispatch_event(event);
        }
    }
}
#[expect(
    clippy::cast_possible_truncation,
    reason = "Wayland coordinates and wheel deltas are display-sized"
)]
impl Dispatch<wl_pointer::WlPointer, ()> for Client {
    fn event(
        state: &mut Self,
        _: &wl_pointer::WlPointer,
        event: wl_pointer::Event,
        (): &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            wl_pointer::Event::Enter {
                surface_x,
                surface_y,
                ..
            } => {
                state.pointer = slint::LogicalPosition::new(surface_x as f32, surface_y as f32);
                state
                    .window
                    .dispatch_event(slint::platform::WindowEvent::PointerMoved {
                        position: state.pointer,
                    });
            }
            wl_pointer::Event::Leave { .. } => state
                .window
                .dispatch_event(slint::platform::WindowEvent::PointerExited),
            event => {
                if let Some(event) = pointer_event(event, &mut state.pointer) {
                    state.window.dispatch_event(event);
                }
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
            if !state.configured {
                state.window.request_redraw();
            }
            state.configured = true;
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
                EPOCH.with(|epoch| epoch.set(epoch.get().wrapping_add(1)));
            }
            state.active = active;
            ACTIVE.with(|value| value.set(active));
            state
                .window
                .dispatch_event(slint::platform::WindowEvent::WindowActiveChanged(active));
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
            state.frame = FrameState::Available;
        }
    }
}
wayland_client::delegate_noop!(Client: ignore wl_compositor::WlCompositor);
wayland_client::delegate_noop!(Client: ignore wl_surface::WlSurface);
wayland_client::delegate_noop!(Client: ignore wl_shm::WlShm);
wayland_client::delegate_noop!(Client: ignore wl_shm_pool::WlShmPool);
struct Backend {
    connection: Connection,
    queue: RefCell<wayland_client::EventQueue<Client>>,
    state: RefCell<Client>,
    start: Instant,
    memory: File,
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
            if self.state.borrow().active || self.state.borrow().frame == FrameState::Initial {
                slint::platform::update_timers_and_animations();
            }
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
            crate::terminal::update();
            // Drop the state borrow before rendering: Slint callbacks can access it.
            let ready = {
                let state = self.state.borrow();
                frame_ready(state.configured, state.frame, state.active)
            };
            if ready {
                let window = self.state.borrow().window.clone();
                let mut rendered = false;
                window.draw_if_needed(|renderer| {
                    let region = renderer.render(&mut pixels, 1024);
                    let bytes: &[u8] = bytemuck::cast_slice(&pixels);
                    let state = self.state.borrow();
                    if let Some(surface) = &state.surface {
                        let mut damaged = false;
                        for (origin, size) in region.iter() {
                            let Some((rect, span)) =
                                damage_span(origin.x, origin.y, size.width, size.height)
                            else {
                                continue;
                            };
                            let start = span.start;
                            let write = self.memory.write_all_at(&bytes[span], start as u64);
                            if let Err(error) = write {
                                eprintln!("wl_shm: {error}");
                                return;
                            }
                            surface.damage_buffer(
                                i32::try_from(rect.x).unwrap_or_default(),
                                i32::try_from(rect.y).unwrap_or_default(),
                                i32::try_from(rect.width).unwrap_or_default(),
                                i32::try_from(rect.height).unwrap_or_default(),
                            );
                            damaged = true;
                        }
                        if damaged {
                            surface.attach(Some(&self.buffer), 0, 0);
                            surface.commit();
                            rendered = true;
                        }
                    }
                });
                if rendered {
                    let mut state = self.state.borrow_mut();
                    state.frame = FrameState::InFlight;
                }
            }
            self.connection.flush().map_err(platform_error)?;
            let state = self.state.borrow();
            let timeout = idle_timeout(
                state.active,
                || state.window.window().has_active_animations(),
                slint::platform::duration_until_next_timer_update,
            );
            drop(state);
            crate::terminal::wait_for_input(self.connection.as_fd(), timeout)
                .map_err(platform_error)?;
        }
    }
}
pub fn install() -> Result<(), Box<dyn std::error::Error>> {
    ACTIVE.with(|value| value.set(false));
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
        active: false,
        frame: FrameState::Initial,
        modifiers: crate::display::Modifiers::default(),
        pointer: slint::LogicalPosition::default(),
    };
    queue.roundtrip(&mut state)?;
    let compositor = state.compositor.as_ref().ok_or("missing wl_compositor")?;
    let shm = state.shm.as_ref().ok_or("missing wl_shm")?;
    let wm = state.wm.as_ref().ok_or("missing xdg_wm_base")?;
    let surface = compositor.create_surface(&q, ());
    let xdg = wm.get_xdg_surface(&surface, &q, ());
    let top = xdg.get_toplevel(&q, ());
    let app_id = std::env::var("HATOS_APP_ID").unwrap_or_else(|_| "console".into());
    top.set_title(format!("HATOS {app_id}"));
    top.set_app_id(format!("org.hatos.{app_id}"));
    surface.commit();
    let path = std::path::Path::new(&runtime).join(format!("buffer-{}", std::process::id()));
    let memory = OpenOptions::new()
        .read(true)
        .write(true)
        .create_new(true)
        .open(&path)?;
    std::fs::remove_file(path)?;
    memory.set_len(1024 * 768 * 2)?;
    let pool = shm.create_pool(memory.as_fd(), 1024 * 768 * 2, &q, ());
    let buffer = pool.create_buffer(0, 1024, 768, 2048, wl_shm::Format::Rgb565, &q, ());
    pool.destroy();
    state.surface = Some(surface);
    slint::platform::set_platform(Box::new(Backend {
        connection,
        queue: RefCell::new(queue),
        state: RefCell::new(state),
        start: Instant::now(),
        memory,
        buffer,
        _xdg: xdg,
        _top: top,
    }))?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn arrow_dispatch_only_writes_to_an_active_terminal_sink() {
        let mut modifiers = crate::display::Modifiers::default();
        let mut bytes = Vec::new();
        for console_active in [false, true] {
            for code in [103, 108, 105, 106] {
                let event = key_event(code, true, &mut modifiers, |code, shift, control, down| {
                    if console_active && down {
                        bytes.extend(
                            crate::terminal::key_bytes(code, shift, control, false).unwrap(),
                        );
                    }
                    console_active
                });
                assert_eq!(event.is_none(), console_active);
            }
            if !console_active {
                assert_eq!(bytes, Vec::<u8>::new());
            }
        }
        assert_eq!(bytes, b"\x1b[A\x1b[B\x1b[D\x1b[C");
    }
    mod positive {
        use super::*;
        use slint::platform::{PointerEventButton, WindowEvent};
        use wayland_client::WEnum;

        #[test]
        fn a_modifier_stays_held_until_both_keys_are_released() {
            for (left, right, shift_chord) in [(42, 54, true), (29, 97, false)] {
                for (first, second) in [(left, right), (right, left)] {
                    let mut modifiers = crate::display::Modifiers::default();
                    assert!(key_event(first, true, &mut modifiers, |_, _, _, _| false).is_none());
                    assert!(key_event(second, true, &mut modifiers, |_, _, _, _| false).is_none());
                    assert!(key_event(first, false, &mut modifiers, |_, _, _, _| false).is_none());
                    let mut seen_control = None;
                    let event = key_event(30, true, &mut modifiers, |_, _, control, _| {
                        seen_control = Some(control);
                        false
                    });
                    if shift_chord {
                        assert!(
                            matches!(event, Some(WindowEvent::KeyPressed { text }) if text == "A")
                        );
                    } else {
                        assert_eq!(seen_control, Some(true));
                    }
                    assert!(key_event(second, false, &mut modifiers, |_, _, _, _| false).is_none());
                    let event = key_event(30, true, &mut modifiers, |_, _, control, _| {
                        seen_control = Some(control);
                        false
                    });
                    if shift_chord {
                        assert!(
                            matches!(event, Some(WindowEvent::KeyPressed { text }) if text == "a")
                        );
                    } else {
                        assert_eq!(seen_control, Some(false));
                    }
                }
            }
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
        fn idle_timeout_rules() {
            assert_eq!(
                idle_timeout(false, || panic!("animation"), || panic!("timer")),
                Duration::from_secs(3600)
            );
            assert_eq!(
                idle_timeout(true, || true, || panic!("timer")),
                Duration::from_millis(16)
            );
            assert_eq!(
                idle_timeout(true, || false, || None),
                Duration::from_secs(3600)
            );
            assert_eq!(
                idle_timeout(true, || false, || Some(Duration::from_millis(5))),
                Duration::from_millis(5)
            );
            assert_eq!(
                idle_timeout(true, || false, || Some(Duration::from_secs(7200))),
                Duration::from_secs(3600)
            );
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
        fn pointer_motion_button_and_scroll() {
            let mut pointer = slint::LogicalPosition::default();
            let position = slint::LogicalPosition::new(3.5, 4.0);
            assert!(
                matches!(pointer_event(wl_pointer::Event::Motion { time: 0, surface_x: 3.5, surface_y: 4.0 }, &mut pointer), Some(WindowEvent::PointerMoved { position: p }) if p == position)
            );
            assert_eq!(pointer, position);
            assert!(
                matches!(pointer_event(wl_pointer::Event::Button { serial: 0, time: 0, button: 0x110, state: WEnum::Value(wl_pointer::ButtonState::Pressed) }, &mut pointer), Some(WindowEvent::PointerPressed { position: p, button: PointerEventButton::Left }) if p == position)
            );
            assert!(
                matches!(pointer_event(wl_pointer::Event::Button { serial: 0, time: 0, button: 0x110, state: WEnum::Value(wl_pointer::ButtonState::Released) }, &mut pointer), Some(WindowEvent::PointerReleased { position: p, button: PointerEventButton::Left }) if p == position)
            );
            assert!(
                matches!(pointer_event(wl_pointer::Event::Axis { time: 0, axis: WEnum::Value(wl_pointer::Axis::VerticalScroll), value: 10.0 }, &mut pointer), Some(WindowEvent::PointerScrolled { position: p, delta_x: 0.0, delta_y: -10.0 }) if p == position)
            );
        }
    }
    mod negative {
        use super::*;
        #[test]
        fn offscreen_damage_is_skipped() {
            assert!(damage_span(1024, 0, 1, 1).is_none());
            assert!(damage_span(0, 0, 0, 0).is_none());
        }

        use crate::display::Modifiers;
        use std::cell::Cell;
        #[test]
        fn key_event_ignores_codes_above_u16_and_unmapped_keys() {
            for key in [70000, 0, 255] {
                let mut modifiers = Modifiers::default();
                let terminal_calls = Cell::new(0);
                assert!(
                    key_event(key, true, &mut modifiers, |_, _, _, _| {
                        terminal_calls.set(terminal_calls.get() + 1);
                        false
                    })
                    .is_none()
                );
                assert!(!modifiers.shift && !modifiers.control);
                // Codes above u16 never reach the terminal; unmapped codes reach it once.
                assert_eq!(terminal_calls.get(), u32::from(key <= 255));
            }
        }
    }
    mod robustness {
        use super::*;
        #[test]
        fn oversized_damage_falls_back_to_the_display_size_before_clipping() {
            let (rect, span) = damage_span(-100, -100, u32::MAX, u32::MAX).unwrap();
            assert_eq!((rect.x, rect.y, rect.width, rect.height), (0, 0, 924, 668));
            assert_eq!(span, 0..1_368_064);
        }
        #[test]
        fn unsupported_buttons_and_horizontal_scroll_are_ignored() {
            let mut pointer = slint::LogicalPosition::new(3.5, 4.0);
            let before = pointer;
            assert!(
                pointer_event(
                    wl_pointer::Event::Button {
                        serial: 0,
                        time: 0,
                        button: 0x111,
                        state: wayland_client::WEnum::Value(wl_pointer::ButtonState::Pressed)
                    },
                    &mut pointer
                )
                .is_none()
            );
            assert_eq!(pointer, before);
            assert!(
                pointer_event(
                    wl_pointer::Event::Axis {
                        time: 0,
                        axis: wayland_client::WEnum::Value(wl_pointer::Axis::HorizontalScroll),
                        value: 10.0
                    },
                    &mut pointer
                )
                .is_none()
            );
            assert_eq!(pointer, before);
        }

        use crate::display::Modifiers;
        #[test]
        fn shift_state_tracks_press_and_release_and_resets_independently() {
            for code in [42, 54] {
                let mut modifiers = Modifiers::default();
                assert!(key_event(code, true, &mut modifiers, |_, _, _, _| false).is_none());
                assert!(modifiers.shift);
                assert!(
                    matches!(key_event(30, true, &mut modifiers, |_, _, _, _| false), Some(slint::platform::WindowEvent::KeyPressed { text }) if text == "A")
                );
                assert!(key_event(code, false, &mut modifiers, |_, _, _, _| false).is_none());
                assert!(!modifiers.shift);
                assert!(
                    matches!(key_event(30, false, &mut modifiers, |_, _, _, _| false), Some(slint::platform::WindowEvent::KeyReleased { text }) if text == "a")
                );
            }
        }
        #[test]
        fn control_keys_update_modifiers_without_reaching_the_terminal() {
            for code in [29, 97] {
                let mut modifiers = Modifiers::default();
                assert!(
                    key_event(code, true, &mut modifiers, |_, _, _, _| panic!(
                        "terminal must not see modifier keys"
                    ))
                    .is_none()
                );
                assert!(modifiers.control && !modifiers.shift);
                assert!(key_event(code, false, &mut modifiers, |_, _, _, _| false).is_none());
                assert!(!modifiers.control);
            }
        }
        #[test]
        fn a_key_consumed_by_the_terminal_produces_no_window_event_and_sees_modifiers() {
            let mut modifiers = Modifiers::default();
            assert!(key_event(42, true, &mut modifiers, |_, _, _, _| false).is_none());
            assert!(key_event(29, true, &mut modifiers, |_, _, _, _| false).is_none());
            let mut seen = None;
            assert!(
                key_event(30, true, &mut modifiers, |code, shift, control, down| {
                    seen = Some((code, shift, control, down));
                    true
                })
                .is_none()
            );
            assert_eq!(seen, Some((30, true, true, true)));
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
}
