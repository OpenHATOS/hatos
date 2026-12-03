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
            input::dispatch(&mut s.state, key, Duration::ZERO);
            let mut motion = [0; 24];
            motion[16..18].copy_from_slice(&3_u16.to_ne_bytes());
            motion[20..24].copy_from_slice(&1000_i32.to_ne_bytes());
            input::dispatch(&mut s.state, motion, Duration::ZERO);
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
            input::dispatch(&mut s.state, key, Duration::ZERO);
            let mut motion = [0; 24];
            motion[16..18].copy_from_slice(&3_u16.to_ne_bytes());
            motion[20..24].copy_from_slice(&1000_i32.to_ne_bytes());
            input::dispatch(&mut s.state, motion, Duration::ZERO);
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
            input::dispatch(&mut s.state, key, Duration::ZERO);
            input::dispatch(&mut s.state, motion, Duration::ZERO);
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
}
