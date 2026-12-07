use super::*;
use std::{
    os::{
        fd::AsFd,
        unix::{fs::FileExt, net::UnixStream},
    },
    time::{Duration, Instant},
};
use wayland_client::{
    Connection, Dispatch as ClientDispatch, EventQueue, QueueHandle, WEnum,
    protocol::{
        wl_buffer as cb, wl_callback as callback, wl_compositor as cc, wl_keyboard as keyboard,
        wl_pointer as pointer, wl_registry, wl_seat as seat, wl_shm as cs, wl_shm_pool as cp,
        wl_surface as c_surface, wl_touch,
    },
};
use wayland_protocols::xdg::shell::client::{
    xdg_popup, xdg_positioner, xdg_surface as xs, xdg_toplevel as top, xdg_wm_base as wm,
};

#[derive(Default)]
struct Events {
    globals: Vec<(String, u32)>,
    formats: Vec<WEnum<cs::Format>>,
    compositor: Option<cc::WlCompositor>,
    shm: Option<cs::WlShm>,
    wm: Option<wm::XdgWmBase>,
    seat: Option<seat::WlSeat>,
    configs: Vec<(i32, i32, Vec<u8>)>,
    serials: Vec<u32>,
    frames: usize,
    releases: usize,
    keyboard: Vec<&'static str>,
    pointer: Vec<&'static str>,
}
impl ClientDispatch<wl_registry::WlRegistry, ()> for Events {
    fn event(
        s: &mut Self,
        registry: &wl_registry::WlRegistry,
        e: wl_registry::Event,
        (): &(),
        _: &Connection,
        q: &QueueHandle<Self>,
    ) {
        if let wl_registry::Event::Global {
            name,
            interface,
            version,
        } = e
        {
            s.globals.push((interface.clone(), version));
            match interface.as_str() {
                "wl_compositor" => s.compositor = Some(registry.bind(name, version, q, ())),
                "wl_shm" => s.shm = Some(registry.bind(name, version, q, ())),
                "wl_seat" => s.seat = Some(registry.bind(name, version, q, ())),
                "xdg_wm_base" => s.wm = Some(registry.bind(name, version, q, ())),
                _ => (),
            }
        }
    }
}
impl ClientDispatch<cs::WlShm, ()> for Events {
    fn event(
        s: &mut Self,
        _: &cs::WlShm,
        e: cs::Event,
        (): &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let cs::Event::Format { format } = e {
            s.formats.push(format);
        }
    }
}
impl ClientDispatch<top::XdgToplevel, ()> for Events {
    fn event(
        s: &mut Self,
        _: &top::XdgToplevel,
        e: top::Event,
        (): &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let top::Event::Configure {
            width,
            height,
            states,
        } = e
        {
            s.configs.push((width, height, states));
        }
    }
}
impl ClientDispatch<xs::XdgSurface, ()> for Events {
    fn event(
        s: &mut Self,
        _: &xs::XdgSurface,
        e: xs::Event,
        (): &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let xs::Event::Configure { serial } = e {
            s.serials.push(serial);
        }
    }
}
impl ClientDispatch<cb::WlBuffer, ()> for Events {
    fn event(
        s: &mut Self,
        _: &cb::WlBuffer,
        e: cb::Event,
        (): &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let cb::Event::Release = e {
            s.releases += 1;
        }
    }
}
impl ClientDispatch<callback::WlCallback, ()> for Events {
    fn event(
        s: &mut Self,
        _: &callback::WlCallback,
        e: callback::Event,
        (): &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let callback::Event::Done { .. } = e {
            s.frames += 1;
        }
    }
}
impl ClientDispatch<keyboard::WlKeyboard, ()> for Events {
    fn event(
        s: &mut Self,
        _: &keyboard::WlKeyboard,
        e: keyboard::Event,
        (): &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match e {
            keyboard::Event::Enter { .. } => s.keyboard.push("enter"),
            keyboard::Event::Leave { .. } => s.keyboard.push("leave"),
            keyboard::Event::Key { .. } => s.keyboard.push("key"),
            _ => (),
        }
    }
}
impl ClientDispatch<pointer::WlPointer, ()> for Events {
    fn event(
        s: &mut Self,
        _: &pointer::WlPointer,
        e: pointer::Event,
        (): &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match e {
            pointer::Event::Enter { .. } => s.pointer.push("enter"),
            pointer::Event::Leave { .. } => s.pointer.push("leave"),
            pointer::Event::Motion { .. } => s.pointer.push("motion"),
            _ => (),
        }
    }
}
macro_rules! ignore_client {($($ty:ty),*)=>{$(impl ClientDispatch<$ty,()> for Events {fn event(_: &mut Self,_:&$ty,_:<$ty as wayland_client::Proxy>::Event,_:&(),_:&Connection,_:&QueueHandle<Self>) {}})*};}
ignore_client!(
    cc::WlCompositor,
    cp::WlShmPool,
    c_surface::WlSurface,
    wm::XdgWmBase,
    seat::WlSeat,
    wl_touch::WlTouch,
    xdg_popup::XdgPopup,
    xdg_positioner::XdgPositioner
);

struct TestSession {
    display: wayland_server::Display<State>,
    state: State,
    connection: Connection,
    queue: EventQueue<Events>,
    events: Events,
    id: ClientId,
    deadline: Instant,
}
impl TestSession {
    fn new(app: &str) -> Self {
        let display = wayland_server::Display::<State>::new().unwrap();
        let handle = display.handle();
        register_globals(&handle);
        let (server, client) = UnixStream::pair().unwrap();
        client.set_nonblocking(true).unwrap();
        let id = display
            .handle()
            .insert_client(server, Arc::new(()))
            .unwrap()
            .id();
        let mut state = State::default();
        state.windows.insert(
            id.clone(),
            Window {
                app: app.into(),
                ..Window::default()
            },
        );
        let connection = Connection::from_socket(client).unwrap();
        let queue = connection.new_event_queue();
        connection.display().get_registry(&queue.handle(), ());
        let mut s = Self {
            display,
            state,
            connection,
            queue,
            events: Events::default(),
            id,
            deadline: Instant::now() + Duration::from_secs(2),
        };
        s.pump().unwrap();
        s
    }
    fn pump(&mut self) -> Result<(), wayland_client::DispatchError> {
        self.pump_clients(None)
    }
    fn pump_clients(
        &mut self,
        mut peer: Option<&mut Peer>,
    ) -> Result<(), wayland_client::DispatchError> {
        for _ in 0..4 {
            assert!(Instant::now() < self.deadline, "fixture deadline exceeded");
            self.connection.flush()?;
            if let Some(peer) = peer.as_mut() {
                peer.connection.flush()?;
            }
            self.display.dispatch_clients(&mut self.state).unwrap();
            self.display.flush_clients().unwrap();
            drain(&mut self.queue, &mut self.events)?;
            if let Some(peer) = peer.as_mut() {
                drain(&mut peer.queue, &mut peer.events)?;
            }
        }
        Ok(())
    }
    fn memfd_pool(bytes: usize) -> File {
        let f = tempfile::tempfile().unwrap();
        f.set_len(bytes as u64).unwrap();
        f
    }
    fn shm_buffer(&mut self, format: cs::Format) -> cb::WlBuffer {
        let stride = if format == cs::Format::Rgb565 {
            2048
        } else {
            4096
        };
        let file = Self::memfd_pool(stride * 768);
        self.shm_buffer_from_file(format, &file)
    }
    fn shm_buffer_from_file(&mut self, format: cs::Format, file: &File) -> cb::WlBuffer {
        let stride = if format == cs::Format::Rgb565 {
            2048
        } else {
            4096
        };
        let q = self.queue.handle();
        let pool =
            self.events
                .shm
                .as_ref()
                .unwrap()
                .create_pool(file.as_fd(), stride * 768, &q, ());
        pool.create_buffer(0, 1024, 768, stride, format, &q, ())
    }
    fn surface(&mut self) -> (c_surface::WlSurface, xs::XdgSurface) {
        let q = self.queue.handle();
        let surface = self
            .events
            .compositor
            .as_ref()
            .unwrap()
            .create_surface(&q, ());
        let xdg = self
            .events
            .wm
            .as_ref()
            .unwrap()
            .get_xdg_surface(&surface, &q, ());
        let _top = xdg.get_toplevel(&q, ());
        surface.commit();
        self.pump().unwrap();
        (surface, xdg)
    }
    fn present(
        &mut self,
        surface: &c_surface::WlSurface,
        xdg: &xs::XdgSurface,
        format: cs::Format,
    ) {
        xdg.ack_configure(*self.events.serials.last().unwrap());
        let buffer = self.shm_buffer(format);
        surface.attach(Some(&buffer), 0, 0);
        surface.frame(&self.queue.handle(), ());
        surface.commit();
        self.pump().unwrap();
    }
}

fn drain(
    queue: &mut EventQueue<Events>,
    events: &mut Events,
) -> Result<(), wayland_client::DispatchError> {
    if let Some(guard) = queue.prepare_read() {
        match guard.read() {
            Ok(_) => (),
            Err(wayland_client::backend::WaylandError::Io(e))
                if e.kind() == io::ErrorKind::WouldBlock => {}
            Err(e) => return Err(e.into()),
        }
    }
    queue.dispatch_pending(events)?;
    Ok(())
}

struct Peer {
    connection: Connection,
    queue: EventQueue<Events>,
    events: Events,
    id: ClientId,
}
impl TestSession {
    fn peer(&mut self, app: &str) -> Peer {
        let (server, client) = UnixStream::pair().unwrap();
        client.set_nonblocking(true).unwrap();
        let id = self
            .display
            .handle()
            .insert_client(server, Arc::new(()))
            .unwrap()
            .id();
        self.state.windows.insert(
            id.clone(),
            Window {
                app: app.into(),
                ..Window::default()
            },
        );
        let connection = Connection::from_socket(client).unwrap();
        let queue = connection.new_event_queue();
        connection.display().get_registry(&queue.handle(), ());
        let mut peer = Peer {
            connection,
            queue,
            events: Events::default(),
            id,
        };
        self.pump_peer(&mut peer).unwrap();
        peer
    }
    fn pump_peer(&mut self, peer: &mut Peer) -> Result<(), wayland_client::DispatchError> {
        self.pump_clients(Some(peer))
    }
}
impl Peer {
    fn surface(&mut self) -> (c_surface::WlSurface, xs::XdgSurface) {
        let q = self.queue.handle();
        let surface = self
            .events
            .compositor
            .as_ref()
            .unwrap()
            .create_surface(&q, ());
        let xdg = self
            .events
            .wm
            .as_ref()
            .unwrap()
            .get_xdg_surface(&surface, &q, ());
        let _top = xdg.get_toplevel(&q, ());
        surface.commit();
        (surface, xdg)
    }
    fn present(&mut self, surface: &c_surface::WlSurface, xdg: &xs::XdgSurface) {
        let q = self.queue.handle();
        xdg.ack_configure(*self.events.serials.last().unwrap());
        let file = TestSession::memfd_pool(2048 * 768);
        let pool = self
            .events
            .shm
            .as_ref()
            .unwrap()
            .create_pool(file.as_fd(), 2048 * 768, &q, ());
        let buffer = pool.create_buffer(0, 1024, 768, 2048, cs::Format::Rgb565, &q, ());
        surface.attach(Some(&buffer), 0, 0);
        surface.commit();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    mod positive {
        use super::*;
        #[test]
        fn globals_and_versions() {
            let s = TestSession::new("launcher");
            assert_eq!(
                s.events.globals,
                vec![
                    ("wl_compositor".into(), 4),
                    ("wl_shm".into(), 1),
                    ("wl_seat".into(), 7),
                    ("xdg_wm_base".into(), 1)
                ]
            );
            assert_eq!(
                s.events.formats,
                vec![
                    WEnum::Value(cs::Format::Rgb565),
                    WEnum::Value(cs::Format::Argb8888),
                    WEnum::Value(cs::Format::Xrgb8888)
                ]
            );
        }
        #[test]
        fn handshake_to_first_frame() {
            let mut s = TestSession::new("launcher");
            let (surface, xdg) = s.surface();
            assert_eq!(s.events.configs, vec![(1024, 768, vec![])]);
            s.present(&surface, &xdg, cs::Format::Rgb565);
            assert_eq!(s.events.frames, 1);
            assert_eq!(s.events.releases, 1);
            assert_eq!(s.state.active.as_ref(), Some(&s.id));
            assert_eq!(
                s.events.configs.last().unwrap(),
                &(1024, 768, 4_u32.to_ne_bytes().to_vec())
            );
            assert_eq!(s.state.frame_count, 1);
            assert_eq!(s.state.damage, vec![Rect::FULL]);
        }
        #[test]
        fn later_commits_report_only_the_damaged_rect() {
            let mut s = TestSession::new("launcher");
            let (surface, xdg) = s.surface();
            s.present(&surface, &xdg, cs::Format::Rgb565);
            s.state.damage.clear();
            let buffer = s.shm_buffer(cs::Format::Rgb565);
            surface.attach(Some(&buffer), 0, 0);
            surface.damage_buffer(10, 10, 5, 5);
            surface.commit();
            s.pump().unwrap();
            assert_eq!(
                s.state.damage,
                vec![Rect {
                    x: 10,
                    y: 10,
                    width: 5,
                    height: 5
                }]
            );
        }
        #[test]
        fn argb8888_and_rgb565_pixels_land_in_the_cache_correctly() {
            let mut s = TestSession::new("launcher");
            let (surface, xdg) = s.surface();
            xdg.ack_configure(*s.events.serials.last().unwrap());
            let file = TestSession::memfd_pool(4096 * 768);
            let buffer = s.shm_buffer_from_file(cs::Format::Argb8888, &file);
            file.write_all_at(&0xffff_0000_u32.to_le_bytes(), 0)
                .unwrap();
            surface.attach(Some(&buffer), 0, 0);
            surface.commit();
            s.pump().unwrap();
            assert_eq!(
                &s.state.windows[&s.id].pixels.as_ref().unwrap()[..2],
                &[0x00, 0xf8]
            );
            let file = TestSession::memfd_pool(2048 * 768);
            let buffer = s.shm_buffer_from_file(cs::Format::Rgb565, &file);
            file.write_all_at(&0x07e0_u16.to_le_bytes(), 0).unwrap();
            surface.attach(Some(&buffer), 0, 0);
            surface.commit();
            s.pump().unwrap();
            assert_eq!(
                &s.state.windows[&s.id].pixels.as_ref().unwrap()[..2],
                &[0xe0, 0x07]
            );
        }
        #[test]
        fn focus_moves_between_two_clients() {
            let mut s = TestSession::new("launcher");
            let (a, ax) = s.surface();
            let seat = s.events.seat.as_ref().unwrap();
            let _ak = seat.get_keyboard(&s.queue.handle(), ());
            let _ap = seat.get_pointer(&s.queue.handle(), ());
            s.present(&a, &ax, cs::Format::Rgb565);
            let mut b = s.peer("notes");
            let (bs, bx) = b.surface();
            let seat = b.events.seat.as_ref().unwrap();
            let _bk = seat.get_keyboard(&b.queue.handle(), ());
            let _bp = seat.get_pointer(&b.queue.handle(), ());
            s.pump_peer(&mut b).unwrap();
            assert!(!s.state.focus_app("notes"));
            assert!(!s.state.focus_app("absent"));
            b.present(&bs, &bx);
            s.pump_peer(&mut b).unwrap();
            s.events.keyboard.clear();
            s.events.pointer.clear();
            b.events.keyboard.clear();
            b.events.pointer.clear();
            assert!(s.state.focus_app("notes"));
            s.pump_peer(&mut b).unwrap();
            assert_eq!(s.events.keyboard, vec!["leave"]);
            assert_eq!(s.events.pointer, vec!["leave"]);
            assert_eq!(s.events.configs.last().unwrap(), &(1024, 768, vec![]));
            assert_eq!(b.events.keyboard, vec!["enter"]);
            assert_eq!(b.events.pointer, vec!["enter"]);
            assert_eq!(
                b.events.configs.last().unwrap(),
                &(1024, 768, 4_u32.to_ne_bytes().to_vec())
            );
            assert_eq!(s.state.active.as_ref(), Some(&b.id));
        }
        #[test]
        fn keyboard_and_pointer_events_reach_only_the_active_client() {
            let mut s = TestSession::new("launcher");
            let (a, ax) = s.surface();
            let seat = s.events.seat.as_ref().unwrap();
            let _ak = seat.get_keyboard(&s.queue.handle(), ());
            let _ap = seat.get_pointer(&s.queue.handle(), ());
            s.present(&a, &ax, cs::Format::Rgb565);
            let mut b = s.peer("notes");
            let (bs, bx) = b.surface();
            let seat = b.events.seat.as_ref().unwrap();
            let _bk = seat.get_keyboard(&b.queue.handle(), ());
            let _bp = seat.get_pointer(&b.queue.handle(), ());
            s.pump_peer(&mut b).unwrap();
            b.present(&bs, &bx);
            s.pump_peer(&mut b).unwrap();
            s.events.keyboard.clear();
            s.events.pointer.clear();
            b.events.keyboard.clear();
            b.events.pointer.clear();
            let mut key = [0; 24];
            key[16..18].copy_from_slice(&1_u16.to_ne_bytes());
            key[18..20].copy_from_slice(&30_u16.to_ne_bytes());
            key[20..24].copy_from_slice(&1_i32.to_ne_bytes());
            crate::input::dispatch(&mut s.state, key, Duration::ZERO);
            let mut motion = [0; 24];
            motion[16..18].copy_from_slice(&3_u16.to_ne_bytes());
            motion[20..24].copy_from_slice(&1000_i32.to_ne_bytes());
            crate::input::dispatch(&mut s.state, motion, Duration::ZERO);
            s.pump_peer(&mut b).unwrap();
            assert_eq!(s.events.keyboard, vec!["key"]);
            assert_eq!(s.events.pointer, vec!["motion"]);
            assert_eq!(b.events.keyboard, [] as [&str; 0]);
            assert_eq!(b.events.pointer, [] as [&str; 0]);
        }
    }
    mod negative {
        use super::*;
        use wayland_client::{DispatchError, Proxy, backend::WaylandError};

        pub(super) fn error_and_peer(
            mut s: TestSession,
            mut peer: Peer,
            object: u32,
            interface: &str,
            code: u32,
            message: &str,
        ) {
            let error = s.pump().unwrap_err();
            let DispatchError::Backend(WaylandError::Protocol(error)) = error else {
                panic!("expected protocol error, got {error:?}");
            };
            assert_eq!(error.object_id, object);
            assert_eq!(error.object_interface, interface);
            assert_eq!(error.code, code);
            assert!(error.message.contains(message), "{}", error.message);
            let (surface, xdg) = peer.surface();
            s.connection = peer.connection;
            s.queue = peer.queue;
            s.events = peer.events;
            s.id = peer.id;
            s.pump().unwrap();
            s.present(&surface, &xdg, cs::Format::Rgb565);
            assert_eq!(s.state.active.as_ref(), Some(&s.id));
            assert_eq!(s.events.frames, 1);
        }

        fn invalid_pool(size: i32, file_size: usize, message: &str) {
            let mut s = TestSession::new("bad");
            let peer = s.peer("healthy");
            let file = TestSession::memfd_pool(file_size);
            let pool = s.events.shm.as_ref().unwrap().create_pool(
                file.as_fd(),
                size,
                &s.queue.handle(),
                (),
            );
            error_and_peer(s, peer, pool.id().protocol_id(), "wl_shm_pool", 1, message);
        }

        #[test]
        fn invalid_pool_sizes() {
            invalid_pool(0, 1, "invalid pool size");
            invalid_pool(-1, 1, "invalid pool size");
            invalid_pool(16 * 1024 * 1024 + 1, 1, "invalid pool size");
            invalid_pool(2, 1, "pool file too short");
        }

        fn invalid_buffer(
            offset: i32,
            width: i32,
            height: i32,
            stride: i32,
            format: cs::Format,
            code: u32,
            message: &str,
        ) {
            let mut s = TestSession::new("bad");
            let peer = s.peer("healthy");
            let file = TestSession::memfd_pool(2048 * 768);
            let q = s.queue.handle();
            let pool = s
                .events
                .shm
                .as_ref()
                .unwrap()
                .create_pool(file.as_fd(), 2048 * 768, &q, ());
            let buffer = pool.create_buffer(offset, width, height, stride, format, &q, ());
            error_and_peer(
                s,
                peer,
                buffer.id().protocol_id(),
                "wl_buffer",
                code,
                message,
            );
        }

        #[test]
        fn invalid_buffers() {
            invalid_buffer(
                0,
                1023,
                768,
                2048,
                cs::Format::Rgb565,
                0,
                "only fullscreen 1024x768 buffers with packed stride supported",
            );
            invalid_buffer(
                0,
                1024,
                767,
                2048,
                cs::Format::Rgb565,
                0,
                "only fullscreen 1024x768 buffers with packed stride supported",
            );
            invalid_buffer(
                0,
                1024,
                768,
                2049,
                cs::Format::Rgb565,
                0,
                "only fullscreen 1024x768 buffers with packed stride supported",
            );
            invalid_buffer(
                -1,
                1024,
                768,
                2048,
                cs::Format::Rgb565,
                0,
                "only fullscreen 1024x768 buffers with packed stride supported",
            );
            invalid_buffer(
                1,
                1024,
                768,
                2048,
                cs::Format::Rgb565,
                1,
                "buffer exceeds pool",
            );
            invalid_buffer(
                0,
                1024,
                768,
                2048,
                cs::Format::Abgr8888,
                0,
                "unsupported pixel format",
            );
        }

        #[test]
        fn buffer_before_configure_ack() {
            let mut s = TestSession::new("bad");
            let peer = s.peer("healthy");
            let (surface, _) = s.surface();
            let buffer = s.shm_buffer(cs::Format::Rgb565);
            surface.attach(Some(&buffer), 0, 0);
            surface.commit();
            error_and_peer(
                s,
                peer,
                surface.id().protocol_id(),
                "wl_surface",
                3,
                "buffer committed before configure ack",
            );

            let mut s = TestSession::new("bad");
            let peer = s.peer("healthy");
            let (surface, xdg) = s.surface();
            xdg.ack_configure(s.events.serials[0].wrapping_add(1));
            s.pump().unwrap();
            assert!(!s.state.windows[&s.id].configured);
            let buffer = s.shm_buffer(cs::Format::Rgb565);
            surface.attach(Some(&buffer), 0, 0);
            surface.commit();
            error_and_peer(
                s,
                peer,
                surface.id().protocol_id(),
                "wl_surface",
                3,
                "buffer committed before configure ack",
            );
        }

        #[test]
        fn second_xdg_surface_popup_and_touch_are_refused() {
            let mut s = TestSession::new("bad");
            let peer = s.peer("healthy");
            let _ = s.surface();
            let q = s.queue.handle();
            let surface = s.events.compositor.as_ref().unwrap().create_surface(&q, ());
            let xdg = s
                .events
                .wm
                .as_ref()
                .unwrap()
                .get_xdg_surface(&surface, &q, ());
            error_and_peer(
                s,
                peer,
                xdg.id().protocol_id(),
                "xdg_surface",
                0,
                "one surface per app supported",
            );

            let mut s = TestSession::new("bad");
            let peer = s.peer("healthy");
            let (_, xdg) = s.surface();
            let q = s.queue.handle();
            let positioner = s.events.wm.as_ref().unwrap().create_positioner(&q, ());
            let popup = xdg.get_popup(None, &positioner, &q, ());
            error_and_peer(
                s,
                peer,
                popup.id().protocol_id(),
                "xdg_popup",
                0,
                "popups unsupported",
            );

            let mut s = TestSession::new("bad");
            let peer = s.peer("healthy");
            let touch = s
                .events
                .seat
                .as_ref()
                .unwrap()
                .get_touch(&s.queue.handle(), ());
            error_and_peer(
                s,
                peer,
                touch.id().protocol_id(),
                "wl_touch",
                0,
                "touch not advertised",
            );
        }

        #[test]
        fn frame_without_window_is_ignored_and_peer_remains_healthy() {
            let mut s = TestSession::new("missing");
            let peer = s.peer("healthy");
            s.state.windows.remove(&s.id);
            let q = s.queue.handle();
            let surface = s.events.compositor.as_ref().unwrap().create_surface(&q, ());
            let _callback = surface.frame(&q, ());
            surface.commit();
            s.pump().unwrap();
            assert_eq!(s.events.frames, 0);
            assert_eq!(s.state.frame_count, 0);
            assert_eq!(s.state.damage, [] as [Rect; 0]);
            assert!(!s.state.windows.contains_key(&s.id));
            let mut peer = peer;
            let (surface, xdg) = peer.surface();
            s.connection = peer.connection;
            s.queue = peer.queue;
            s.events = peer.events;
            s.id = peer.id;
            s.pump().unwrap();
            s.present(&surface, &xdg, cs::Format::Rgb565);
            assert_eq!(s.events.frames, 1);
            assert_eq!(s.state.frame_count, 1);
        }

        #[test]
        fn client_with_no_window_entry_gets_unknown_session() {
            let mut s = TestSession::new("bad");
            let peer = s.peer("healthy");
            s.state.windows.remove(&s.id);
            let q = s.queue.handle();
            let surface = s.events.compositor.as_ref().unwrap().create_surface(&q, ());
            surface.damage(1, 1, 2, 2);
            surface.commit();
            s.pump().unwrap();
            assert!(!s.state.windows.contains_key(&s.id));
            assert_eq!(s.state.damage, [] as [Rect; 0]);
            assert_eq!(s.state.frame_count, 0);
            let xdg = s
                .events
                .wm
                .as_ref()
                .unwrap()
                .get_xdg_surface(&surface, &q, ());
            error_and_peer(
                s,
                peer,
                xdg.id().protocol_id(),
                "xdg_surface",
                0,
                "unknown session",
            );
        }

        #[test]
        fn pool_resize_is_refused() {
            let mut s = TestSession::new("bad");
            let peer = s.peer("healthy");
            let file = TestSession::memfd_pool(1);
            let pool =
                s.events
                    .shm
                    .as_ref()
                    .unwrap()
                    .create_pool(file.as_fd(), 1, &s.queue.handle(), ());
            pool.resize(2);
            error_and_peer(
                s,
                peer,
                pool.id().protocol_id(),
                "wl_shm_pool",
                1,
                "pool resizing unsupported in this proof of concept",
            );
        }
    }
    mod robustness {
        use super::*;
        use wayland_client::Proxy;

        #[test]
        fn client_truncates_its_pool_file_after_buffer_creation() {
            let mut s = TestSession::new("bad");
            let peer = s.peer("healthy");
            let (surface, xdg) = s.surface();
            xdg.ack_configure(*s.events.serials.last().unwrap());
            let file = TestSession::memfd_pool(2048 * 768);
            let buffer = s.shm_buffer_from_file(cs::Format::Rgb565, &file);
            s.pump().unwrap();
            file.set_len(0).unwrap();
            surface.attach(Some(&buffer), 0, 0);
            surface.commit();
            super::negative::error_and_peer(
                s,
                peer,
                surface.id().protocol_id(),
                "wl_surface",
                2,
                "failed to fill whole buffer",
            );
        }

        #[test]
        fn client_disconnects_mid_frame_with_pending_callbacks() {
            let mut s = TestSession::new("healthy");
            let (surface, xdg) = s.surface();
            s.present(&surface, &xdg, cs::Format::Rgb565);
            let mut peer = s.peer("bad");
            let (other, _) = peer.surface();
            other.frame(&peer.queue.handle(), ());
            s.pump_peer(&mut peer).unwrap();
            assert_eq!(s.state.windows[&peer.id].callbacks.len(), 1);
            let server_surface = s.state.windows[&peer.id].surface.clone().unwrap();
            assert!(server_surface.is_alive());
            drop(other);
            drop(peer);
            while server_surface.is_alive() {
                assert!(Instant::now() < s.deadline, "disconnect deadline exceeded");
                s.pump().unwrap();
            }
            assert!(!server_surface.is_alive());
            let frames_before = s.state.frame_count;
            let callbacks_before = s.events.frames;
            let buffer = s.shm_buffer(cs::Format::Rgb565);
            surface.attach(Some(&buffer), 0, 0);
            surface.frame(&s.queue.handle(), ());
            surface.commit();
            s.pump().unwrap();
            assert_eq!(s.events.frames, callbacks_before + 1);
            assert_eq!(s.state.frame_count, frames_before + 1);
            assert_eq!(s.state.active.as_ref(), Some(&s.id));
        }

        #[test]
        fn two_sessions_for_the_same_app_id_do_not_cross_deliver_input() {
            let mut s = TestSession::new("same");
            let (surface, xdg) = s.surface();
            let _keyboard = s
                .events
                .seat
                .as_ref()
                .unwrap()
                .get_keyboard(&s.queue.handle(), ());
            let _pointer = s
                .events
                .seat
                .as_ref()
                .unwrap()
                .get_pointer(&s.queue.handle(), ());
            s.present(&surface, &xdg, cs::Format::Rgb565);
            let mut peer = s.peer("same");
            let (other, other_xdg) = peer.surface();
            let _other_keyboard = peer
                .events
                .seat
                .as_ref()
                .unwrap()
                .get_keyboard(&peer.queue.handle(), ());
            let _other_pointer = peer
                .events
                .seat
                .as_ref()
                .unwrap()
                .get_pointer(&peer.queue.handle(), ());
            s.pump_peer(&mut peer).unwrap();
            peer.present(&other, &other_xdg);
            s.pump_peer(&mut peer).unwrap();
            s.events.keyboard.clear();
            peer.events.keyboard.clear();
            s.events.pointer.clear();
            peer.events.pointer.clear();
            let mut key = [0; 24];
            key[16..18].copy_from_slice(&1_u16.to_ne_bytes());
            key[18..20].copy_from_slice(&30_u16.to_ne_bytes());
            key[20..24].copy_from_slice(&1_i32.to_ne_bytes());
            crate::input::dispatch(&mut s.state, key, Duration::ZERO);
            let mut motion = [0; 24];
            motion[16..18].copy_from_slice(&3_u16.to_ne_bytes());
            motion[20..24].copy_from_slice(&1000_i32.to_ne_bytes());
            crate::input::dispatch(&mut s.state, motion, Duration::ZERO);
            s.pump_peer(&mut peer).unwrap();
            assert_eq!(s.events.keyboard, vec!["key"]);
            assert_eq!(peer.events.keyboard, [] as [&str; 0]);
            assert_eq!(s.events.pointer, vec!["motion"]);
            assert_eq!(peer.events.pointer, [] as [&str; 0]);
            assert_eq!(s.state.active.as_ref(), Some(&s.id));
            s.state.focus(peer.id.clone());
            s.pump_peer(&mut peer).unwrap();
            s.events.keyboard.clear();
            peer.events.keyboard.clear();
            s.events.pointer.clear();
            peer.events.pointer.clear();
            key[18..20].copy_from_slice(&31_u16.to_ne_bytes());
            crate::input::dispatch(&mut s.state, key, Duration::ZERO);
            crate::input::dispatch(&mut s.state, motion, Duration::ZERO);
            s.pump_peer(&mut peer).unwrap();
            assert_eq!(s.events.keyboard, [] as [&str; 0]);
            assert_eq!(peer.events.keyboard, vec!["key"]);
            assert_eq!(s.events.pointer, [] as [&str; 0]);
            assert_eq!(peer.events.pointer, vec!["motion"]);
            assert_eq!(s.state.active.as_ref(), Some(&peer.id));
        }

        #[test]
        fn hostile_damage_values_are_clipped() {
            let mut s = TestSession::new("app");
            let (surface, xdg) = s.surface();
            s.present(&surface, &xdg, cs::Format::Rgb565);
            s.state.damage.clear();
            surface.damage_buffer(i32::MIN, i32::MIN, i32::MAX, i32::MAX);
            surface.damage_buffer(i32::MAX, 0, i32::MAX, 1);
            surface.damage_buffer(0, 0, -1, -1);
            surface.damage_buffer(i32::MAX, i32::MAX, i32::MAX, i32::MAX);
            surface.damage_buffer(1023, 767, i32::MAX, i32::MAX);
            let buffer = s.shm_buffer(cs::Format::Rgb565);
            surface.attach(Some(&buffer), 0, 0);
            surface.commit();
            s.pump().unwrap();
            assert_eq!(
                s.state.damage,
                vec![Rect {
                    x: 1023,
                    y: 767,
                    width: 1,
                    height: 1
                }]
            );
        }
    }

    mod input {
        use super::*;
        fn key(code: u16, value: i32) -> [u8; 24] {
            let mut event = [0; 24];
            event[16..18].copy_from_slice(&1u16.to_ne_bytes());
            event[18..20].copy_from_slice(&code.to_ne_bytes());
            event[20..24].copy_from_slice(&value.to_ne_bytes());
            event
        }
        pub(super) fn sessions() -> (TestSession, Peer) {
            let mut s = TestSession::new("launcher");
            let (surface, xdg) = s.surface();
            let _keyboard = s
                .events
                .seat
                .as_ref()
                .unwrap()
                .get_keyboard(&s.queue.handle(), ());
            s.present(&surface, &xdg, cs::Format::Rgb565);
            let mut peer = s.peer("notes");
            let (surface, xdg) = peer.surface();
            let _keyboard = peer
                .events
                .seat
                .as_ref()
                .unwrap()
                .get_keyboard(&peer.queue.handle(), ());
            s.pump_peer(&mut peer).unwrap();
            peer.present(&surface, &xdg);
            s.pump_peer(&mut peer).unwrap();
            (s, peer)
        }
        mod positive {
            use super::*;
            #[test]
            fn super_keys_request_the_launcher_and_are_never_forwarded() {
                let (mut s, mut peer) = sessions();
                assert!(s.state.focus_app("notes"));
                s.pump_peer(&mut peer).unwrap();
                s.events.keyboard.clear();
                peer.events.keyboard.clear();
                crate::input::dispatch(&mut s.state, key(125, 1), Duration::ZERO);
                crate::input::dispatch(&mut s.state, key(125, 0), Duration::ZERO);
                s.pump_peer(&mut peer).unwrap();
                assert_eq!(s.state.active.as_ref(), Some(&s.id));
                assert_eq!(s.state.pending_app, None);
                assert_eq!(s.events.keyboard, vec!["enter"]);
                assert_eq!(peer.events.keyboard, vec!["leave"]);
                assert!(s.state.focus_app("notes"));
                s.pump_peer(&mut peer).unwrap();
                s.events.keyboard.clear();
                peer.events.keyboard.clear();
                crate::input::dispatch(&mut s.state, key(126, 1), Duration::ZERO);
                crate::input::dispatch(&mut s.state, key(126, 0), Duration::ZERO);
                s.pump_peer(&mut peer).unwrap();
                assert_eq!(s.state.active.as_ref(), Some(&s.id));
                assert_eq!(s.state.pending_app, None);
                assert_eq!(s.events.keyboard, vec!["enter"]);
                assert_eq!(peer.events.keyboard, vec!["leave"]);
            }
            #[test]
            fn held_keys_are_suppressed_across_a_focus_change() {
                let (mut s, mut peer) = sessions();
                s.events.keyboard.clear();
                peer.events.keyboard.clear();
                crate::input::dispatch(&mut s.state, key(30, 1), Duration::ZERO);
                assert!(s.state.focus_app("notes"));
                crate::input::dispatch(&mut s.state, key(30, 0), Duration::ZERO);
                s.pump_peer(&mut peer).unwrap();
                assert_eq!(s.events.keyboard, vec!["key", "leave"]);
                assert_eq!(peer.events.keyboard, vec!["enter"]);
                assert!(!s.state.held.contains(&30));
                assert!(!s.state.suppressed.contains(&30));
            }
        }
    }

    mod reap {
        use super::*;

        mod positive {
            use super::*;
            #[test]
            fn active_app_exit_returns_focus_to_launcher() {
                let (mut s, mut peer) = super::super::input::sessions();
                assert!(s.state.focus_app("notes"));
                let dir = tempfile::tempdir().unwrap();
                let mut apps = HashMap::from([("notes".into(), exited())]);
                reap_apps(&mut apps, &mut s.state, dir.path(), &mut |_| {
                    panic!("unexpected spawn")
                })
                .unwrap();
                s.pump_peer(&mut peer).unwrap();
                assert_eq!(s.state.active.as_ref(), Some(&s.id));
                assert!(!s.state.windows.contains_key(&peer.id));
                assert!(apps.is_empty());
                assert_eq!(
                    std::fs::read_to_string(dir.path().join("running")).unwrap(),
                    ""
                );
            }
            #[test]
            fn launcher_exit_respawns_and_requests_focus() {
                let (mut s, _peer) = super::super::input::sessions();
                let dir = tempfile::tempdir().unwrap();
                let mut apps = HashMap::from([("launcher".into(), exited())]);
                let mut requested = Vec::new();
                reap_apps(&mut apps, &mut s.state, dir.path(), &mut |id| {
                    requested.push(id.to_string());
                    Ok(Running {
                        child: std::process::Command::new("/bin/sleep").arg("30").spawn()?,
                    })
                })
                .unwrap();
                assert_eq!(requested, ["launcher"]);
                assert_eq!(s.state.pending_app.as_deref(), Some("launcher"));
                assert_eq!(
                    std::fs::read_to_string(dir.path().join("running")).unwrap(),
                    format!("launcher {}\n", apps["launcher"].child.id())
                );
            }
        }
        mod negative {
            use super::*;
            #[test]
            fn pending_app_that_dies_before_its_first_frame_falls_back_to_launcher() {
                let mut s = TestSession::new("launcher");
                let (surface, xdg) = s.surface();
                s.present(&surface, &xdg, cs::Format::Rgb565);
                s.state.pending_app = Some("notes".into());
                let dir = tempfile::tempdir().unwrap();
                let mut apps = HashMap::from([("notes".into(), exited())]);
                reap_apps(&mut apps, &mut s.state, dir.path(), &mut |_| {
                    panic!("unexpected spawn")
                })
                .unwrap();
                assert_eq!(s.state.active.as_ref(), Some(&s.id));
                assert_eq!(s.state.pending_app, None);
                assert!(apps.is_empty());
                assert_eq!(
                    std::fs::read_to_string(dir.path().join("running")).unwrap(),
                    ""
                );
            }
        }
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
                assert_eq!(state.launcher_retry, Some(1));
                assert_eq!(
                    std::fs::read_to_string(dir.path().join("running")).unwrap(),
                    ""
                );
            }
            #[test]
            fn a_restored_launcher_is_not_respawned_by_a_pending_retry() {
                let dir = tempfile::tempdir().unwrap();
                let mut apps = HashMap::from([("launcher".to_string(), exited())]);
                let mut state = State::default();
                let mut messages = Vec::new();
                let mut fail = |_: &str| Err(io::Error::other("fixture failure"));
                reap_apps_with_log(&mut apps, &mut state, dir.path(), &mut fail, &mut |m| {
                    messages.push(m.to_owned());
                })
                .unwrap();
                assert!(state.launcher_retry.is_some());
                let restored = Running {
                    child: std::process::Command::new("/bin/sleep")
                        .arg("30")
                        .spawn()
                        .unwrap(),
                };
                let pid = restored.child.id();
                apps.insert("launcher".into(), restored);
                for _ in 0..=LAUNCHER_RETRY_PASSES {
                    reap_apps_with_log(
                        &mut apps,
                        &mut state,
                        dir.path(),
                        &mut |_| panic!("unexpected spawn"),
                        &mut |_| {},
                    )
                    .unwrap();
                }
                assert_eq!(apps["launcher"].child.id(), pid);
                assert_eq!(state.launcher_retry, None);
            }
            #[test]
            fn failed_launcher_respawn_is_retried_until_it_succeeds() {
                let dir = tempfile::tempdir().unwrap();
                let mut apps = HashMap::from([("launcher".to_string(), exited())]);
                let mut state = State::default();
                let mut attempts = 0;
                let mut messages = Vec::new();
                for _ in 0..=LAUNCHER_RETRY_PASSES {
                    reap_apps_with_log(
                        &mut apps,
                        &mut state,
                        dir.path(),
                        &mut |_| {
                            attempts += 1;
                            if attempts == 1 {
                                Err(io::Error::other("fixture failure"))
                            } else {
                                Ok(exited())
                            }
                        },
                        &mut |message| messages.push(message.to_owned()),
                    )
                    .unwrap();
                }
                assert_eq!(attempts, 2);
                assert_eq!(messages.len(), 2, "{messages:?}");
                assert!(apps.contains_key("launcher"));
                assert_eq!(state.launcher_retry, None);
                assert_eq!(state.pending_app.as_deref(), Some("launcher"));
            }
        }
    }

    mod admission {
        use super::*;
        mod negative {
            use super::*;
            #[test]
            #[ignore = "subprocess helper invoked by admission regression"]
            fn supervised_peer_process() {
                use std::io::Read as _;
                let path = std::env::var_os("HATOS_TEST_SOCKET").unwrap();
                let mut stream = UnixStream::connect(path).unwrap();
                stream
                    .set_read_timeout(Some(Duration::from_secs(2)))
                    .unwrap();
                let mut byte = [0];
                let _ = stream.read(&mut byte);
            }
            #[test]
            fn unexpected_client_is_logged_and_disconnected_without_ending_session() {
                use std::io::Read as _;
                let mut display = wayland_server::Display::<State>::new().unwrap();
                let handle = display.handle();
                let (server, mut peer) = UnixStream::pair().unwrap();
                peer.set_nonblocking(true).unwrap();
                let admission_stream = server.try_clone().unwrap();
                let client = display
                    .handle()
                    .insert_client(server, Arc::new(()))
                    .unwrap();
                let mut state = State::default();
                let mut messages = Vec::new();
                let result = admit_client(
                    &client,
                    &admission_stream,
                    &handle,
                    &HashMap::new(),
                    &mut state,
                    &mut |message| messages.push(message.to_owned()),
                );
                assert!(result.is_ok(), "{result:?}");
                assert_eq!(messages, ["APP REJECT: unexpected Wayland client PID"]);
                assert!(state.windows.is_empty());
                drop(client);
                let deadline = Instant::now() + Duration::from_secs(2);
                let mut byte = [0];
                loop {
                    display.dispatch_clients(&mut state).unwrap();
                    match peer.read(&mut byte) {
                        Ok(0) => break,
                        Err(e) if e.kind() == io::ErrorKind::WouldBlock => {
                            assert!(Instant::now() < deadline, "peer remained connected");
                            std::thread::yield_now();
                        }
                        other => panic!("expected closed connection, got {other:?}"),
                    }
                }
                let dir = tempfile::tempdir().unwrap();
                let path = dir.path().join("wayland-test");
                let listener = std::os::unix::net::UnixListener::bind(&path).unwrap();
                listener.set_nonblocking(true).unwrap();
                let child = std::process::Command::new(std::env::current_exe().unwrap())
                    .args([
                        "--exact",
                        "testing::tests::admission::negative::supervised_peer_process",
                        "--ignored",
                    ])
                    .env("HATOS_TEST_SOCKET", &path)
                    .spawn()
                    .unwrap();
                let mut apps = HashMap::from([("notes".to_string(), Running { child })]);
                let deadline = Instant::now() + Duration::from_secs(2);
                let (server2, _) = loop {
                    match listener.accept() {
                        Ok(connection) => break connection,
                        Err(error) if error.kind() == io::ErrorKind::WouldBlock => {
                            assert!(Instant::now() < deadline, "supervised peer did not connect");
                            assert!(
                                apps.get_mut("notes")
                                    .unwrap()
                                    .child
                                    .try_wait()
                                    .unwrap()
                                    .is_none(),
                                "supervised peer exited"
                            );
                            std::thread::yield_now();
                        }
                        Err(error) => panic!("accept failed: {error}"),
                    }
                };
                let admission2 = server2.try_clone().unwrap();
                let client2 = display
                    .handle()
                    .insert_client(server2, Arc::new(()))
                    .unwrap();
                let mut followup_messages = Vec::new();
                admit_client(
                    &client2,
                    &admission2,
                    &handle,
                    &apps,
                    &mut state,
                    &mut |message| followup_messages.push(message.to_owned()),
                )
                .unwrap();
                assert_eq!(followup_messages, [] as [String; 0]);
                assert_eq!(state.windows.get(&client2.id()).unwrap().app, "notes");
            }
        }
    }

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
                assert_eq!(calls, ["notes", "launcher"]);
                assert_eq!(state.pending_app.as_deref(), Some("launcher"));
            }

            #[test]
            fn repeat_request_resumes_a_live_window() {
                let (mut s, peer) = super::super::input::sessions();
                let dir = tempfile::tempdir().unwrap();
                let (server, client) = UnixDatagram::pair().unwrap();
                server.set_nonblocking(true).unwrap();
                let child = std::process::Command::new("/bin/sleep")
                    .arg("30")
                    .spawn()
                    .unwrap();
                let pid = child.id();
                let mut apps = HashMap::from([("notes".into(), Running { child })]);
                assert_eq!(s.state.active.as_ref(), Some(&s.id));
                client.send(b"notes").unwrap();
                launch_requests(&server, &mut apps, &mut s.state, dir.path(), &mut |_| {
                    panic!("resume spawned a new process")
                })
                .unwrap();
                assert_eq!(s.state.active.as_ref(), Some(&peer.id));
                assert_eq!(apps["notes"].child.id(), pid);
                assert_eq!(s.state.pending_app, None);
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
                assert_eq!(
                    std::fs::read_to_string(dir.path().join("rejected")).unwrap(),
                    "notes"
                );
                client.send(b"clock").unwrap();
                let result = launch_requests_with_log(
                    &server,
                    &mut apps,
                    &mut state,
                    dir.path(),
                    &mut |_| {
                        Ok(Running {
                            child: std::process::Command::new("/bin/sleep").arg("30").spawn()?,
                        })
                    },
                    &mut |_| {},
                );
                assert!(result.is_ok(), "{result:?}");
                assert!(!dir.path().join("rejected").exists());
            }
        }
        mod robustness {
            use super::*;
            #[test]
            fn request_flood_is_bounded_per_tick() {
                let dir = tempfile::tempdir().unwrap();
                let (server, client) = sockets();
                for _ in 0..4 {
                    client.send(b"bogus").unwrap();
                }
                let mut state = State::default();
                let mut apps = HashMap::new();
                let mut messages = Vec::new();
                launch_requests_with_limit(
                    &server,
                    &mut apps,
                    &mut state,
                    dir.path(),
                    &mut |_| panic!("unknown app spawned"),
                    &mut |message| messages.push(message.to_owned()),
                    3,
                )
                .unwrap();
                assert_eq!(messages, vec!["APP REJECT: unknown application"; 3]);
                let mut buf = [0; 128];
                let mut remaining = 0;
                while server.recv(&mut buf).is_ok() {
                    remaining += 1;
                }
                assert_eq!(remaining, 1);
                assert!(apps.is_empty());
            }
            #[test]
            fn production_launch_limit_is_32() {
                assert_eq!(LAUNCH_REQUEST_LIMIT, 32);
            }
            #[test]
            fn children_do_not_inherit_the_notify_socket() {
                let mut seeded = std::process::Command::new("/bin/sh");
                seeded
                    .arg("-c")
                    .arg("test -z \"${HATOS_NOTIFY_SOCKET+x}\" && test \"$HATOS_APP_ID\" = notes");
                seeded.env("HATOS_NOTIFY_SOCKET", "/fixture/notify");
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
            #[test]
            fn children_receive_resolved_xdg_environment_and_wayland_display() {
                let dirs =
                    hatos_xdg::BaseDirs::resolve_guest(Path::new("/home/hatos"), 1000, |key| {
                        match key {
                            "XDG_RUNTIME_DIR" => Some("/run/user/1000".into()),
                            "XDG_CONFIG_HOME" => Some("/home/hatos/.config".into()),
                            _ => None,
                        }
                    });
                let cmd = configure_app_command_with(
                    std::process::Command::new("/bin/hatos-ui"),
                    "console",
                    &dirs,
                    "wayland-2",
                );
                let envs: HashMap<_, _> = cmd
                    .get_envs()
                    .filter_map(|(k, v)| Some((k.to_str()?, v?.to_str()?)))
                    .collect();
                assert_eq!(envs.get("XDG_RUNTIME_DIR"), Some(&"/run/user/1000"));
                assert_eq!(envs.get("WAYLAND_DISPLAY"), Some(&"wayland-2"));
                assert_eq!(envs.get("XDG_CONFIG_HOME"), Some(&"/home/hatos/.config"));
                assert_eq!(envs.get("XDG_DATA_HOME"), Some(&"/home/hatos/.local/share"));
                assert_eq!(
                    envs.get("XDG_STATE_HOME"),
                    Some(&"/home/hatos/.local/state")
                );
                assert_eq!(envs.get("XDG_CACHE_HOME"), Some(&"/home/hatos/.cache"));
                assert_eq!(envs.get("XDG_CONFIG_DIRS"), Some(&"/etc/xdg"));
                assert_eq!(
                    envs.get("XDG_DATA_DIRS"),
                    Some(&"/usr/local/share:/usr/share")
                );
                assert_eq!(envs.get("HATOS_APP_ID"), Some(&"console"));
                assert!(
                    cmd.get_envs()
                        .any(|(k, v)| k == "HATOS_NOTIFY_SOCKET" && v.is_none())
                );
            }
        }
    }
}
