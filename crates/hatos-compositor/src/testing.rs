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
        wl_surface as c_surface,
    },
};
use wayland_protocols::xdg::shell::client::{
    xdg_surface as xs, xdg_toplevel as top, xdg_wm_base as wm,
};

#[derive(Default)]
struct Events {
    globals: Vec<(String, u32)>,
    formats: Vec<cs::Format>,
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
        if let cs::Event::Format {
            format: WEnum::Value(f),
        } = e
        {
            s.formats.push(f);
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
    seat::WlSeat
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
        handle.create_global::<State, wl_compositor::WlCompositor, _>(4, ());
        handle.create_global::<State, wl_shm::WlShm, _>(1, ());
        handle.create_global::<State, wl_seat::WlSeat, _>(7, ());
        handle.create_global::<State, xdg_wm_base::XdgWmBase, _>(1, ());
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
        for _ in 0..4 {
            assert!(Instant::now() < self.deadline, "fixture deadline exceeded");
            self.connection.flush()?;
            self.display.dispatch_clients(&mut self.state).unwrap();
            self.display.flush_clients().unwrap();
            if let Some(guard) = self.queue.prepare_read() {
                match guard.read() {
                    Ok(_) => (),
                    Err(wayland_client::backend::WaylandError::Io(e))
                        if e.kind() == io::ErrorKind::WouldBlock => {}
                    Err(e) => return Err(e.into()),
                }
            }
            self.queue.dispatch_pending(&mut self.events)?;
        }
        Ok(())
    }
    fn memfd_pool(bytes: usize) -> File {
        let f = tempfile::tempfile().unwrap();
        f.set_len(bytes as u64).unwrap();
        f
    }
    fn shm_buffer(&mut self, format: cs::Format) -> (cb::WlBuffer, File) {
        let stride = if format == cs::Format::Rgb565 {
            2048
        } else {
            4096
        };
        let file = Self::memfd_pool(stride * 768);
        let q = self.queue.handle();
        let pool = self.events.shm.as_ref().unwrap().create_pool(
            file.as_fd(),
            i32::try_from(stride * 768).unwrap(),
            &q,
            (),
        );
        let buffer =
            pool.create_buffer(0, 1024, 768, i32::try_from(stride).unwrap(), format, &q, ());
        (buffer, file)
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
    ) -> File {
        xdg.ack_configure(*self.events.serials.last().unwrap());
        let (buffer, file) = self.shm_buffer(format);
        surface.attach(Some(&buffer), 0, 0);
        surface.frame(&self.queue.handle(), ());
        surface.commit();
        self.pump().unwrap();
        file
    }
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
        self.pump_peer(&mut peer);
        peer
    }
    fn pump_peer(&mut self, peer: &mut Peer) {
        for _ in 0..4 {
            assert!(Instant::now() < self.deadline, "fixture deadline exceeded");
            peer.connection.flush().unwrap();
            self.connection.flush().unwrap();
            self.display.dispatch_clients(&mut self.state).unwrap();
            self.display.flush_clients().unwrap();
            if let Some(g) = peer.queue.prepare_read() {
                match g.read() {
                    Ok(_) => (),
                    Err(wayland_client::backend::WaylandError::Io(e))
                        if e.kind() == io::ErrorKind::WouldBlock => {}
                    Err(e) => panic!("{e}"),
                }
            }
            peer.queue.dispatch_pending(&mut peer.events).unwrap();
            if let Some(g) = self.queue.prepare_read() {
                match g.read() {
                    Ok(_) => (),
                    Err(wayland_client::backend::WaylandError::Io(e))
                        if e.kind() == io::ErrorKind::WouldBlock => {}
                    Err(e) => panic!("{e}"),
                }
            }
            self.queue.dispatch_pending(&mut self.events).unwrap();
        }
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
                    cs::Format::Rgb565,
                    cs::Format::Argb8888,
                    cs::Format::Xrgb8888
                ]
            );
        }
        #[test]
        fn handshake_to_first_frame() {
            let mut s = TestSession::new("launcher");
            let (surface, xdg) = s.surface();
            assert_eq!(s.events.configs, vec![(1024, 768, vec![])]);
            let _file = s.present(&surface, &xdg, cs::Format::Rgb565);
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
            let _file = s.present(&surface, &xdg, cs::Format::Rgb565);
            s.state.damage.clear();
            let (buffer, _file) = s.shm_buffer(cs::Format::Rgb565);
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
            let (buffer, file) = s.shm_buffer(cs::Format::Argb8888);
            file.write_all_at(&0xffff_0000_u32.to_le_bytes(), 0)
                .unwrap();
            surface.attach(Some(&buffer), 0, 0);
            surface.commit();
            s.pump().unwrap();
            assert_eq!(
                &s.state.windows[&s.id].pixels.as_ref().unwrap()[..2],
                &[0x00, 0xf8]
            );
            let (buffer, file) = s.shm_buffer(cs::Format::Rgb565);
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
            let _file = s.present(&a, &ax, cs::Format::Rgb565);
            let mut b = s.peer("notes");
            let (bs, bx) = b.surface();
            let seat = b.events.seat.as_ref().unwrap();
            let _bk = seat.get_keyboard(&b.queue.handle(), ());
            let _bp = seat.get_pointer(&b.queue.handle(), ());
            s.pump_peer(&mut b);
            assert!(!s.state.focus_app("notes"));
            assert!(!s.state.focus_app("absent"));
            b.present(&bs, &bx);
            s.pump_peer(&mut b);
            s.events.keyboard.clear();
            s.events.pointer.clear();
            b.events.keyboard.clear();
            b.events.pointer.clear();
            assert!(s.state.focus_app("notes"));
            s.pump_peer(&mut b);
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
            let _file = s.present(&a, &ax, cs::Format::Rgb565);
            let mut b = s.peer("notes");
            let (bs, bx) = b.surface();
            let seat = b.events.seat.as_ref().unwrap();
            let _bk = seat.get_keyboard(&b.queue.handle(), ());
            let _bp = seat.get_pointer(&b.queue.handle(), ());
            s.pump_peer(&mut b);
            b.present(&bs, &bx);
            s.pump_peer(&mut b);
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
            s.pump_peer(&mut b);
            assert_eq!(s.events.keyboard, vec!["key"]);
            assert_eq!(s.events.pointer, vec!["motion"]);
            assert_eq!(b.events.keyboard, [] as [&str; 0]);
            assert_eq!(b.events.pointer, [] as [&str; 0]);
        }
    }
}
