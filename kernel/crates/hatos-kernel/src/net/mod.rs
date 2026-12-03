//! In-kernel IPv4 / Ethernet / `DHCPv4` / TCP / UDP networking stack powered by `smoltcp`.
//!
//! Binds directly to [`crate::drivers::smsc95xx`] on physical Raspberry Pi 3 B hardware,
//! runs automatic `DHCPv4` + ICMP echo replies, and backs Linux `AF_INET` sockets and
//! `SIOC*` interface ioctls.

use crate::{drivers, kprintln, sync::SpinLock};
use alloc::{format, string::String, vec, vec::Vec};
use core::sync::atomic::{AtomicU64, Ordering};
use kernel_core::abi::{errno, poll, sock};
use smoltcp::{
    iface::{Config, Interface, SocketHandle, SocketSet},
    phy::{Device, DeviceCapabilities, Medium, RxToken, TxToken},
    socket::{dhcpv4, tcp, udp},
    time::Instant,
    wire::{
        EthernetAddress, HardwareAddress, IpAddress, IpCidr, IpEndpoint, Ipv4Address, Ipv4Cidr,
    },
};

const TCP_BUF_SIZE: usize = 8192;
const UDP_META_SLOTS: usize = 16;
const UDP_PAYLOAD_BYTES: usize = 8192;
const POLL_INTERVAL_NS: u64 = 5_000_000; // 5 ms background poll interval

struct SmscDevice;

struct SmscRxToken(Vec<u8>);

impl RxToken for SmscRxToken {
    fn consume<R, F>(mut self, f: F) -> R
    where
        F: FnOnce(&[u8]) -> R,
    {
        f(&mut self.0)
    }
}

struct SmscTxToken;

impl TxToken for SmscTxToken {
    fn consume<R, F>(self, len: usize, f: F) -> R
    where
        F: FnOnce(&mut [u8]) -> R,
    {
        let mut buf = vec![0u8; len];
        let result = f(&mut buf);
        let _ = drivers::smsc95xx::send_frame(&buf);
        result
    }
}

impl Device for SmscDevice {
    type RxToken<'a> = SmscRxToken;
    type TxToken<'a> = SmscTxToken;

    fn receive(&mut self, _timestamp: Instant) -> Option<(Self::RxToken<'_>, Self::TxToken<'_>)> {
        let frame = drivers::smsc95xx::recv_frame()?;
        Some((SmscRxToken(frame), SmscTxToken))
    }

    fn transmit(&mut self, _timestamp: Instant) -> Option<Self::TxToken<'_>> {
        drivers::smsc95xx::is_present().then_some(SmscTxToken)
    }

    fn capabilities(&self) -> DeviceCapabilities {
        let mut caps = DeviceCapabilities::default();
        caps.medium = Medium::Ethernet;
        caps.max_transmission_unit = 1514;
        caps.max_burst_size = Some(4);
        caps
    }
}

struct NetStack {
    iface: Interface,
    sockets: SocketSet<'static>,
    dhcp_handle: SocketHandle,
    mac: [u8; 6],
    dhcp_active: bool,
    ipv4_cidr: Option<Ipv4Cidr>,
    gateway: Option<Ipv4Address>,
    dns_server: Option<Ipv4Address>,
    next_ephemeral_port: u16,
    static_ip_pending: Option<Ipv4Address>,
}

static NET: SpinLock<Option<NetStack>> = SpinLock::new(None);
static LAST_POLL_NS: AtomicU64 = AtomicU64::new(0);

fn now_instant() -> Instant {
    let ms = drivers::timer::uptime_ns() / 1_000_000;
    Instant::from_millis(i64::try_from(ms).unwrap_or(i64::MAX))
}

fn new_tcp_socket() -> tcp::Socket<'static> {
    tcp::Socket::new(
        tcp::SocketBuffer::new(vec![0u8; TCP_BUF_SIZE]),
        tcp::SocketBuffer::new(vec![0u8; TCP_BUF_SIZE]),
    )
}

fn new_udp_socket() -> udp::Socket<'static> {
    udp::Socket::new(
        udp::PacketBuffer::new(
            vec![udp::PacketMetadata::EMPTY; UDP_META_SLOTS],
            vec![0u8; UDP_PAYLOAD_BYTES],
        ),
        udp::PacketBuffer::new(
            vec![udp::PacketMetadata::EMPTY; UDP_META_SLOTS],
            vec![0u8; UDP_PAYLOAD_BYTES],
        ),
    )
}

impl NetStack {
    fn alloc_ephemeral_port(&mut self) -> u16 {
        let port = self.next_ephemeral_port;
        self.next_ephemeral_port = if port >= 65_000 { 49_152 } else { port + 1 };
        port
    }

    fn poll_once(&mut self) {
        let ts = now_instant();
        let mut dev = SmscDevice;
        let _ = self.iface.poll(ts, &mut dev, &mut self.sockets);

        let dhcp_event = self
            .sockets
            .get_mut::<dhcpv4::Socket>(self.dhcp_handle)
            .poll();
        if let Some(event) = dhcp_event {
            match event {
                dhcpv4::Event::Configured(cfg) => {
                    self.ipv4_cidr = Some(cfg.address);
                    self.gateway = cfg.router;
                    self.dns_server = cfg.dns_servers.first().copied();
                    self.dhcp_active = true;
                    self.iface.update_ip_addrs(|addrs| {
                        addrs.clear();
                        let _ = addrs.push(IpCidr::Ipv4(cfg.address));
                    });
                    if let Some(gw) = cfg.router {
                        let _ = self.iface.routes_mut().add_default_ipv4_route(gw);
                    }
                    kprintln!(
                        "net: eth0 dhcp ip={} gw={:?} dns={:?}",
                        cfg.address,
                        cfg.router,
                        self.dns_server
                    );
                }
                dhcpv4::Event::Deconfigured => {
                    self.dhcp_active = false;
                    self.ipv4_cidr = None;
                    self.gateway = None;
                    self.dns_server = None;
                    self.iface.update_ip_addrs(|addrs| {
                        addrs.clear();
                    });
                    self.iface.routes_mut().remove_default_ipv4_route();
                    kprintln!("net: eth0 dhcp deconfigured");
                }
            }
        }
    }
}

/// Initialize the `smoltcp` IPv4/DHCPv4 stack if the SMSC9514 Ethernet NIC is present.
pub fn init() {
    let Some(mac) = drivers::smsc95xx::mac_address() else {
        return;
    };
    let mut seed_bytes = [0u8; 8];
    drivers::rng::fill_bytes(&mut seed_bytes);
    let mut cfg = Config::new(HardwareAddress::Ethernet(EthernetAddress(mac)));
    cfg.random_seed = u64::from_le_bytes(seed_bytes);

    let mut dev = SmscDevice;
    let iface = Interface::new(cfg, &mut dev, now_instant());
    let mut sockets = SocketSet::new(Vec::new());
    let dhcp_handle = sockets.add(dhcpv4::Socket::new());

    let mut stack = NetStack {
        iface,
        sockets,
        dhcp_handle,
        mac,
        dhcp_active: false,
        ipv4_cidr: None,
        gateway: None,
        dns_server: None,
        next_ephemeral_port: 49_152,
        static_ip_pending: None,
    };
    stack.poll_once();
    *NET.lock() = Some(stack);
    kprintln!("net: smoltcp IPv4 + DHCPv4 started on eth0");
}

/// Return whether `eth0` is active in the kernel network stack.
#[must_use]
pub fn has_eth0() -> bool {
    drivers::smsc95xx::is_present()
}

/// Poll the network stack if at least [`POLL_INTERVAL_NS`] has elapsed (non-blocking).
pub fn poll_periodic() {
    if !drivers::smsc95xx::is_present() {
        return;
    }
    let now = drivers::timer::uptime_ns();
    let prev = LAST_POLL_NS.load(Ordering::Relaxed);
    if now.saturating_sub(prev) < POLL_INTERVAL_NS {
        return;
    }
    if LAST_POLL_NS
        .compare_exchange(prev, now, Ordering::Relaxed, Ordering::Relaxed)
        .is_err()
    {
        return;
    }
    if let Some(mut guard) = NET.try_lock()
        && let Some(stack) = guard.as_mut()
    {
        stack.poll_once();
    }
}

/// Immediately poll the network stack (used by `AF_INET` syscalls).
pub fn poll_now() {
    if let Some(stack) = NET.lock().as_mut() {
        stack.poll_once();
    }
}

/// Format current `eth0` IP/MAC/gateway/link state for `/proc/net/ip`.
#[must_use]
pub fn status_text() -> String {
    poll_now();
    let guard = NET.lock();
    let Some(stack) = guard.as_ref() else {
        return String::from("eth0 down\n");
    };
    let ip = stack
        .ipv4_cidr
        .map_or_else(|| String::from("unassigned"), |c| format!("{c}"));
    let gw = stack
        .gateway
        .map_or_else(|| String::from("none"), |g| format!("{g}"));
    let dns = stack
        .dns_server
        .map_or_else(|| String::from("none"), |d| format!("{d}"));
    let link = if drivers::smsc95xx::link_up() {
        "up"
    } else {
        "down"
    };
    format!(
        "eth0 ip={ip} gw={gw} dns={dns} mac={:02x}:{:02x}:{:02x}:{:02x}:{:02x}:{:02x} link={link}\n",
        stack.mac[0], stack.mac[1], stack.mac[2], stack.mac[3], stack.mac[4], stack.mac[5]
    )
}

/// Handle `SIOCSIFADDR` for `eth0` (preserves DHCP lease against QEMU's hardcoded `10.0.2.15`).
pub fn ioctl_set_ipv4(ifname: &str, octets: [u8; 4]) -> i64 {
    if ifname == "lo" {
        return 0;
    }
    if ifname != "eth0" || !has_eth0() {
        return -errno::ENOENT;
    }
    let mut guard = NET.lock();
    let Some(stack) = guard.as_mut() else {
        return -errno::ENOENT;
    };
    // Keep real LAN DHCP active when unmodified `hatos-net` applies QEMU's 10.0.2.15 default.
    if octets == [10, 0, 2, 15] {
        return 0;
    }
    let ip = Ipv4Address::from_octets(octets);
    stack.static_ip_pending = Some(ip);
    let cidr = Ipv4Cidr::new(ip, 24);
    stack.ipv4_cidr = Some(cidr);
    stack.iface.update_ip_addrs(|addrs| {
        addrs.clear();
        let _ = addrs.push(IpCidr::Ipv4(cidr));
    });
    0
}

/// Handle `SIOCSIFNETMASK` for `eth0`.
pub fn ioctl_set_netmask(ifname: &str, mask: [u8; 4]) -> i64 {
    if ifname == "lo" {
        return 0;
    }
    if ifname != "eth0" || !has_eth0() {
        return -errno::ENOENT;
    }
    let mut guard = NET.lock();
    let Some(stack) = guard.as_mut() else {
        return -errno::ENOENT;
    };
    if let Some(ip) = stack.static_ip_pending {
        let prefix = u32::from_be_bytes(mask).leading_ones();
        let prefix_u8 = u8::try_from(prefix.min(32)).unwrap_or(24);
        let cidr = Ipv4Cidr::new(ip, prefix_u8);
        stack.ipv4_cidr = Some(cidr);
        stack.iface.update_ip_addrs(|addrs| {
            addrs.clear();
            let _ = addrs.push(IpCidr::Ipv4(cidr));
        });
    }
    0
}

/// Handle `SIOCADDRT` default gateway for `eth0`.
pub fn ioctl_set_gateway(ifname: &str, gw: [u8; 4]) -> i64 {
    if ifname == "lo" {
        return 0;
    }
    if ifname != "eth0" || !has_eth0() {
        return -errno::ENOENT;
    }
    let mut guard = NET.lock();
    let Some(stack) = guard.as_mut() else {
        return -errno::ENOENT;
    };
    if gw == [10, 0, 2, 2] && stack.static_ip_pending.is_none() {
        return 0;
    }
    let gw_ip = Ipv4Address::from_octets(gw);
    stack.gateway = Some(gw_ip);
    let _ = stack.iface.routes_mut().add_default_ipv4_route(gw_ip);
    0
}

/// An IPv4 `(octets, port)` endpoint.
pub type Ipv4Endpoint = ([u8; 4], u16);

/// Handle backing an open Linux `AF_INET` socket (`SOCK_STREAM` or `SOCK_DGRAM`).
pub struct InetSocket {
    pub kind: u64,
    handle: Option<SocketHandle>,
    pub local_port: u16,
    pub remote: Option<([u8; 4], u16)>,
    pub listening_port: Option<u16>,
    pub rcv_timeout_ns: Option<u64>,
    pub snd_timeout_ns: Option<u64>,
    connecting: bool,
    last_error: i32,
}

impl InetSocket {
    /// Allocate a new `AF_INET` socket in the global `smoltcp` `SocketSet`.
    ///
    /// # Errors
    /// Returns `-EINVAL` for unsupported socket types.
    pub fn new(kind: u64) -> Result<Self, i64> {
        if kind != sock::SOCK_STREAM && kind != sock::SOCK_DGRAM {
            return Err(-errno::EINVAL);
        }
        let handle = NET.lock().as_mut().map(|stack| {
            if kind == sock::SOCK_STREAM {
                stack.sockets.add(new_tcp_socket())
            } else {
                stack.sockets.add(new_udp_socket())
            }
        });
        Ok(Self {
            kind,
            handle,
            local_port: 0,
            remote: None,
            listening_port: None,
            rcv_timeout_ns: None,
            snd_timeout_ns: None,
            connecting: false,
            last_error: 0,
        })
    }

    /// Bind the socket to a local IPv4 port (`0` allocates an ephemeral port).
    ///
    /// # Errors
    /// Returns `-EADDRINUSE` or `-EINVAL`.
    pub fn bind(&mut self, _ip: [u8; 4], port: u16) -> Result<(), i64> {
        let mut guard = NET.lock();
        let Some(stack) = guard.as_mut() else {
            self.local_port = if port == 0 { 49_152 } else { port };
            return Ok(());
        };
        let chosen = if port == 0 {
            stack.alloc_ephemeral_port()
        } else {
            port
        };
        if self.kind == sock::SOCK_DGRAM
            && let Some(h) = self.handle
        {
            let udp_sock = stack.sockets.get_mut::<udp::Socket>(h);
            if udp_sock.is_open() {
                udp_sock.close();
            }
            udp_sock.bind(chosen).map_err(|_| -errno::EADDRINUSE)?;
        }
        self.local_port = chosen;
        Ok(())
    }

    /// Start listening on a bound TCP port (`listen`).
    ///
    /// # Errors
    /// Returns `-ENETUNREACH`, `-EADDRINUSE`, or `-EINVAL`.
    pub fn listen(&mut self) -> Result<(), i64> {
        if self.kind != sock::SOCK_STREAM {
            return Err(-errno::EINVAL);
        }
        let mut guard = NET.lock();
        let stack = guard.as_mut().ok_or(-errno::ENETUNREACH)?;
        let handle = self.handle.ok_or(-errno::ENETUNREACH)?;
        let port = if self.local_port == 0 {
            let p = stack.alloc_ephemeral_port();
            self.local_port = p;
            p
        } else {
            self.local_port
        };
        let tcp_sock = stack.sockets.get_mut::<tcp::Socket>(handle);
        if !tcp_sock.is_listening() {
            tcp_sock.listen(port).map_err(|_| -errno::EADDRINUSE)?;
        }
        self.listening_port = Some(port);
        stack.poll_once();
        Ok(())
    }

    /// Non-blocking accept on a listening TCP socket.
    ///
    /// # Errors
    /// Returns `-EAGAIN` if no client has completed the handshake yet.
    pub fn try_accept(&mut self) -> Result<(Self, [u8; 4], u16), i64> {
        let listen_port = self.listening_port.ok_or(-errno::EINVAL)?;
        let mut guard = NET.lock();
        let stack = guard.as_mut().ok_or(-errno::ENETUNREACH)?;
        stack.poll_once();
        let handle = self.handle.ok_or(-errno::ENETUNREACH)?;
        let tcp_sock = stack.sockets.get_mut::<tcp::Socket>(handle);
        if !tcp_sock.is_active() || tcp_sock.state() == tcp::State::Listen {
            return Err(-errno::EAGAIN);
        }
        let remote_ep = tcp_sock.remote_endpoint();
        let (peer_ip, peer_port) = match remote_ep {
            Some(IpEndpoint {
                addr: IpAddress::Ipv4(ip),
                port,
            }) => (ip.octets(), port),
            None => ([0; 4], 0),
        };

        // Hand the established socket handle to the accepted child and open a fresh listener.
        let replacement = stack.sockets.add(new_tcp_socket());
        let _ = stack
            .sockets
            .get_mut::<tcp::Socket>(replacement)
            .listen(listen_port);
        self.handle = Some(replacement);

        let accepted = Self {
            kind: sock::SOCK_STREAM,
            handle: Some(handle),
            local_port: listen_port,
            remote: Some((peer_ip, peer_port)),
            listening_port: None,
            rcv_timeout_ns: None,
            snd_timeout_ns: None,
            connecting: false,
            last_error: 0,
        };
        Ok((accepted, peer_ip, peer_port))
    }

    /// Initiate a TCP connection or set the default UDP destination.
    ///
    /// # Errors
    /// Returns `-ENETUNREACH`, `-ECONNREFUSED`, or `-EINPROGRESS`.
    pub fn connect_start(&mut self, ip: [u8; 4], port: u16) -> Result<bool, i64> {
        self.remote = Some((ip, port));
        if self.kind == sock::SOCK_DGRAM {
            if self.local_port == 0 {
                self.bind([0; 4], 0)?;
            }
            return Ok(true);
        }
        let mut guard = NET.lock();
        let stack = guard.as_mut().ok_or(-errno::ENETUNREACH)?;
        let handle = self.handle.ok_or(-errno::ENETUNREACH)?;
        let local_port = if self.local_port == 0 {
            let p = stack.alloc_ephemeral_port();
            self.local_port = p;
            p
        } else {
            self.local_port
        };
        let remote = IpEndpoint::new(IpAddress::Ipv4(Ipv4Address::from_octets(ip)), port);
        let cx = stack.iface.context();
        let tcp_sock = stack.sockets.get_mut::<tcp::Socket>(handle);
        tcp_sock
            .connect(cx, remote, local_port)
            .map_err(|_| -errno::ENETUNREACH)?;
        stack.poll_once();
        let ready = stack.sockets.get::<tcp::Socket>(handle).may_send();
        self.connecting = !ready;
        self.last_error = 0;
        Ok(ready)
    }

    /// Return and clear pending socket error (`SO_ERROR`) for non-blocking `connect`.
    pub fn take_error(&mut self) -> i32 {
        if self.connecting {
            let mut guard = NET.lock();
            if let (Some(stack), Some(handle)) = (guard.as_mut(), self.handle) {
                stack.poll_once();
                let tcp_sock = stack.sockets.get::<tcp::Socket>(handle);
                if tcp_sock.may_send() {
                    self.connecting = false;
                    self.last_error = 0;
                } else if tcp_sock.state() == tcp::State::Closed {
                    self.connecting = false;
                    self.last_error = 111; // ECONNREFUSED
                }
            }
        }
        let err = self.last_error;
        self.last_error = 0;
        err
    }

    /// Check TCP handshake completion (`Ok(true)` connected, `Ok(false)` pending, `Err` failed).
    ///
    /// # Errors
    /// Returns `-ECONNREFUSED` if the remote closed/reset the connection.
    pub fn check_connected(&self) -> Result<bool, i64> {
        let mut guard = NET.lock();
        let stack = guard.as_mut().ok_or(-errno::ENETUNREACH)?;
        stack.poll_once();
        let handle = self.handle.ok_or(-errno::ENETUNREACH)?;
        let tcp_sock = stack.sockets.get::<tcp::Socket>(handle);
        if tcp_sock.may_send() {
            Ok(true)
        } else if tcp_sock.state() == tcp::State::Closed {
            Err(-errno::ECONNREFUSED)
        } else {
            Ok(false)
        }
    }

    /// Non-blocking send on TCP or UDP.
    ///
    /// # Errors
    /// Returns `-EAGAIN`, `-EPIPE`, `-ENOTCONN`, or `-ENETUNREACH`.
    pub fn try_send(&mut self, data: &[u8], dest: Option<([u8; 4], u16)>) -> Result<usize, i64> {
        let mut guard = NET.lock();
        let stack = guard.as_mut().ok_or(-errno::ENETUNREACH)?;
        stack.poll_once();
        let handle = self.handle.ok_or(-errno::ENETUNREACH)?;

        if self.kind == sock::SOCK_DGRAM {
            let (dst_ip, dst_port) = dest.or(self.remote).ok_or(-errno::ENOTCONN)?;
            let needs_bind = !stack.sockets.get::<udp::Socket>(handle).is_open();
            let bind_port = if needs_bind {
                if self.local_port == 0 {
                    let p = stack.alloc_ephemeral_port();
                    self.local_port = p;
                    p
                } else {
                    self.local_port
                }
            } else {
                0
            };
            let udp_sock = stack.sockets.get_mut::<udp::Socket>(handle);
            if needs_bind {
                udp_sock.bind(bind_port).map_err(|_| -errno::EADDRINUSE)?;
            }
            if !udp_sock.can_send() {
                return Err(-errno::EAGAIN);
            }
            let ep = IpEndpoint::new(IpAddress::Ipv4(Ipv4Address::from_octets(dst_ip)), dst_port);
            udp_sock
                .send_slice(data, ep)
                .map_err(|_| -errno::ENETUNREACH)?;
            stack.poll_once();
            return Ok(data.len());
        }

        let tcp_sock = stack.sockets.get_mut::<tcp::Socket>(handle);
        if !tcp_sock.is_active() {
            return Err(-errno::EPIPE);
        }
        if !tcp_sock.may_send() {
            return Err(-errno::EAGAIN);
        }
        if !tcp_sock.can_send() {
            return Err(-errno::EAGAIN);
        }
        let n = tcp_sock.send_slice(data).map_err(|_| -errno::EPIPE)?;
        stack.poll_once();
        Ok(n)
    }

    /// Non-blocking receive on TCP or UDP.
    ///
    /// # Errors
    /// Returns `-EAGAIN` when no bytes/datagrams are ready yet.
    pub fn try_recv(&mut self, dst: &mut [u8]) -> Result<(usize, Option<Ipv4Endpoint>), i64> {
        let mut guard = NET.lock();
        let stack = guard.as_mut().ok_or(-errno::ENETUNREACH)?;
        stack.poll_once();
        let handle = self.handle.ok_or(-errno::ENETUNREACH)?;

        if self.kind == sock::SOCK_DGRAM {
            let udp_sock = stack.sockets.get_mut::<udp::Socket>(handle);
            if !udp_sock.can_recv() {
                return Err(-errno::EAGAIN);
            }
            let (n, meta) = udp_sock.recv_slice(dst).map_err(|_| -errno::EAGAIN)?;
            let IpAddress::Ipv4(ip) = meta.endpoint.addr;
            return Ok((n, Some((ip.octets(), meta.endpoint.port))));
        }

        let tcp_sock = stack.sockets.get_mut::<tcp::Socket>(handle);
        if tcp_sock.can_recv() {
            let n = tcp_sock.recv_slice(dst).map_err(|_| -errno::ECONNRESET)?;
            stack.poll_once();
            return Ok((n, self.remote));
        }
        if !tcp_sock.may_recv() {
            return Ok((0, self.remote)); // EOF
        }
        Err(-errno::EAGAIN)
    }

    /// Compute `poll`/`ppoll` readiness bits for this `AF_INET` socket.
    #[must_use]
    pub fn poll_events(&mut self, events: i16) -> i16 {
        let mut guard = NET.lock();
        let Some(stack) = guard.as_mut() else {
            return 0;
        };
        stack.poll_once();
        let Some(handle) = self.handle else {
            return 0;
        };
        let mut revents = 0i16;
        if self.kind == sock::SOCK_DGRAM {
            let udp_sock = stack.sockets.get::<udp::Socket>(handle);
            if (events & poll::POLLIN) != 0 && udp_sock.can_recv() {
                revents |= poll::POLLIN;
            }
            if (events & poll::POLLOUT) != 0 && udp_sock.can_send() {
                revents |= poll::POLLOUT;
            }
        } else {
            let tcp_sock = stack.sockets.get::<tcp::Socket>(handle);
            if self.connecting {
                if tcp_sock.may_send() {
                    self.connecting = false;
                    self.last_error = 0;
                } else if tcp_sock.state() == tcp::State::Closed {
                    self.connecting = false;
                    self.last_error = 111; // ECONNREFUSED
                    return poll::POLLOUT | poll::POLLERR | poll::POLLHUP;
                }
            }
            if (events & poll::POLLIN) != 0
                && (tcp_sock.can_recv()
                    || (!self.connecting && !tcp_sock.may_recv())
                    || (self.listening_port.is_some()
                        && tcp_sock.is_active()
                        && tcp_sock.state() != tcp::State::Listen))
            {
                revents |= poll::POLLIN;
            }
            if (events & poll::POLLOUT) != 0 && tcp_sock.can_send() {
                revents |= poll::POLLOUT;
            }
        }
        revents
    }

    /// Return local `(ipv4_octets, port)` for `getsockname`.
    #[must_use]
    pub fn local_addr(&self) -> ([u8; 4], u16) {
        let ip = NET
            .lock()
            .as_ref()
            .and_then(|s| s.ipv4_cidr)
            .map_or([0; 4], |c| c.address().octets());
        (ip, self.local_port)
    }

    /// Gracefully close/shutdown the socket endpoint.
    pub fn shutdown(&mut self) {
        let mut guard = NET.lock();
        if let (Some(stack), Some(handle)) = (guard.as_mut(), self.handle) {
            if self.kind == sock::SOCK_STREAM {
                stack.sockets.get_mut::<tcp::Socket>(handle).close();
            } else {
                stack.sockets.get_mut::<udp::Socket>(handle).close();
            }
            stack.poll_once();
        }
    }
}

impl Drop for InetSocket {
    fn drop(&mut self) {
        let mut guard = NET.lock();
        if let (Some(stack), Some(handle)) = (guard.as_mut(), self.handle.take()) {
            if self.kind == sock::SOCK_STREAM {
                stack.sockets.get_mut::<tcp::Socket>(handle).abort();
            } else {
                stack.sockets.get_mut::<udp::Socket>(handle).close();
            }
            let _ = stack.sockets.remove(handle);
            stack.poll_once();
        }
    }
}
