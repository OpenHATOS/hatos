//! In-kernel IPv4 / Ethernet / `DHCPv4` / TCP / UDP networking stack powered by `smoltcp`.
//!
//! The Pi and x86 kernels share DHCP, routing and Linux IPv4 socket state.
//! Each platform supplies the Ethernet device, clock and boot policy.

#[cfg(target_arch = "x86_64")]
use super::ethernet::{NetDevice, uptime_ns};
use crate::sync::SpinLock;
#[cfg(target_arch = "aarch64")]
use crate::{drivers, drivers::timer::uptime_ns, kprintln};
#[cfg(target_arch = "aarch64")]
use alloc::collections::VecDeque;
use alloc::{format, string::String, vec, vec::Vec};
use core::sync::atomic::{AtomicU64, Ordering};
use kernel_core::abi::{errno, poll, sock};
use smoltcp::{
    iface::{Config, Interface, SocketHandle, SocketSet},
    socket::{dhcpv4, tcp, udp},
    time::Instant,
    wire::{
        EthernetAddress, HardwareAddress, IpAddress, IpCidr, IpEndpoint, Ipv4Address, Ipv4Cidr,
    },
};

#[cfg(target_arch = "aarch64")]
use smoltcp::phy::{Device, DeviceCapabilities, Medium, RxToken, TxToken};

const TCP_BUF_SIZE: usize = 16 * 1024;
const LISTEN_BACKLOG: usize = 4;
const UDP_META_SLOTS: usize = 16;
const UDP_PAYLOAD_BYTES: usize = 8192;
const POLL_INTERVAL_NS: u64 = 5_000_000; // 5 ms background poll interval

#[cfg(target_arch = "aarch64")]
enum NetDevice {
    Smsc,
    CdcEcm,
    Wlan,
    Loopback(VecDeque<Vec<u8>>),
}

#[cfg(target_arch = "aarch64")]
struct NetRxToken(Vec<u8>);

#[cfg(target_arch = "aarch64")]
impl RxToken for NetRxToken {
    fn consume<R, F>(mut self, f: F) -> R
    where
        F: FnOnce(&[u8]) -> R,
    {
        f(&mut self.0)
    }
}

#[cfg(target_arch = "aarch64")]
struct NetTxToken<'a>(&'a mut NetDevice);

#[cfg(target_arch = "aarch64")]
impl TxToken for NetTxToken<'_> {
    fn consume<R, F>(self, len: usize, f: F) -> R
    where
        F: FnOnce(&mut [u8]) -> R,
    {
        let mut buf = vec![0u8; len];
        let result = f(&mut buf);
        match self.0 {
            NetDevice::Smsc => {
                let _ = drivers::smsc95xx::send_frame(&buf);
            }
            NetDevice::CdcEcm => {
                let _ = drivers::cdc_ecm::send_frame(&buf);
            }
            NetDevice::Wlan => {
                let _ = drivers::cyw43::transmit_frame(&buf);
            }
            NetDevice::Loopback(queue) => {
                if queue.len() < 64 {
                    queue.push_back(buf);
                }
            }
        }
        result
    }
}

#[cfg(target_arch = "aarch64")]
impl Device for NetDevice {
    type RxToken<'a> = NetRxToken;
    type TxToken<'a> = NetTxToken<'a>;

    fn receive(&mut self, _timestamp: Instant) -> Option<(Self::RxToken<'_>, Self::TxToken<'_>)> {
        let frame = match self {
            Self::Smsc => drivers::smsc95xx::recv_frame()?,
            Self::CdcEcm => drivers::cdc_ecm::recv_frame()?,
            Self::Wlan => drivers::cyw43::pop_rx_frame()?,
            Self::Loopback(queue) => queue.pop_front()?,
        };
        Some((NetRxToken(frame), NetTxToken(self)))
    }

    fn transmit(&mut self, _timestamp: Instant) -> Option<Self::TxToken<'_>> {
        match self {
            Self::Smsc if !drivers::smsc95xx::is_present() => None,
            Self::CdcEcm if !drivers::cdc_ecm::is_present() => None,
            Self::Wlan if !drivers::cyw43::is_link_up() => None,
            _ => Some(NetTxToken(self)),
        }
    }

    fn capabilities(&self) -> DeviceCapabilities {
        let mut caps = DeviceCapabilities::default();
        caps.medium = Medium::Ethernet;
        caps.max_transmission_unit = 1514;
        caps.max_burst_size = Some(8);
        caps
    }
}

struct NetStack {
    device: NetDevice,
    iface: Interface,
    sockets: SocketSet<'static>,
    dhcp_handle: Option<SocketHandle>,
    closing: Vec<SocketHandle>,
    mac: [u8; 6],
    ifname: &'static str,
    was_link_up: bool,
    dhcp_active: bool,
    ipv4_cidr: Option<Ipv4Cidr>,
    gateway: Option<Ipv4Address>,
    dns_server: Option<Ipv4Address>,
    next_ephemeral_port: u16,
    #[cfg(target_arch = "aarch64")]
    static_ip_pending: Option<Ipv4Address>,
}

static NET: SpinLock<Option<NetStack>> = SpinLock::new(None);
static WLAN: SpinLock<Option<NetStack>> = SpinLock::new(None);
static LAST_POLL_NS: AtomicU64 = AtomicU64::new(0);

fn now_instant() -> Instant {
    let ms = uptime_ns() / 1_000_000;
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

    /// Forget the DHCP lease (link down or deconfigured): addresses, default
    /// route and, on x86-64, the panic path's cached link state.
    fn drop_lease(&mut self) {
        self.dhcp_active = false;
        self.ipv4_cidr = None;
        self.gateway = None;
        self.dns_server = None;
        self.iface.update_ip_addrs(|addrs| {
            addrs.clear();
        });
        self.iface.routes_mut().remove_default_ipv4_route();
        #[cfg(target_arch = "x86_64")]
        {
            super::obs::clear_link();
            // The DHCP panic target belonged to the lease that just ended.
            super::obs::set_target(kernel_core::obs::target::Source::Dhcp, None);
        }
    }

    fn poll_once(&mut self) {
        #[cfg(target_arch = "aarch64")]
        let carrier = matches!(self.device, NetDevice::Wlan).then(|| {
            drivers::cyw43::poll_rx();
            drivers::cyw43::is_link_up()
        });
        #[cfg(target_arch = "x86_64")]
        let carrier = Some(self.device.link_up());
        if let Some(link_up) = carrier {
            if link_up && !self.was_link_up {
                if let Some(h) = self.dhcp_handle {
                    self.sockets.get_mut::<dhcpv4::Socket>(h).reset();
                }
                #[cfg(target_arch = "aarch64")]
                kprintln!("net: wlan0 link up — starting DHCPv4");
            } else if !link_up && self.was_link_up {
                self.drop_lease();
                #[cfg(target_arch = "aarch64")]
                kprintln!("net: wlan0 link down");
            }
            self.was_link_up = link_up;
            if !link_up {
                return;
            }
        }
        let ts = now_instant();
        // Loopback transmits directly into its own RX queue; poll up to 3 times to drain local exchanges.
        #[cfg(target_arch = "x86_64")]
        let iters = 1;
        #[cfg(target_arch = "aarch64")]
        let iters = match self.device {
            NetDevice::Loopback(_) => 3,
            NetDevice::Smsc | NetDevice::CdcEcm | NetDevice::Wlan => 1,
        };
        for _ in 0..iters {
            let _ = self.iface.poll(ts, &mut self.device, &mut self.sockets);
        }

        // Reap gracefully closed TCP sockets once their FIN handshake completes.
        let sockets = &mut self.sockets;
        self.closing.retain(|&handle| {
            let done = sockets.get::<tcp::Socket>(handle).state() == tcp::State::Closed;
            if done {
                let _ = sockets.remove(handle);
            }
            !done
        });

        let Some(dhcp_handle) = self.dhcp_handle else {
            return;
        };
        let lease = match self.sockets.get_mut::<dhcpv4::Socket>(dhcp_handle).poll() {
            None => return,
            Some(dhcpv4::Event::Configured(cfg)) => Some(Lease {
                address: cfg.address,
                router: cfg.router,
                dns: cfg.dns_servers.first().copied(),
                #[cfg(target_arch = "x86_64")]
                panic_target: panic_target_option(cfg.packet.as_ref(), cfg.address.address()),
            }),
            Some(dhcpv4::Event::Deconfigured) => None,
        };
        if let Some(lease) = lease {
            self.apply_lease(&lease);
        } else {
            self.drop_lease();
            #[cfg(target_arch = "x86_64")]
            super::serial("eth0 dhcp deconfigured\r\n");
            #[cfg(target_arch = "aarch64")]
            kprintln!("net: {} dhcp deconfigured", self.ifname);
        }
    }

    /// Apply a configured or renewed DHCP lease.
    fn apply_lease(&mut self, lease: &Lease) {
        // HATOS: on x86-64 the socket keeps the raw reply (for option 224),
        // so every renewal reports `Configured`; only a changed lease touches
        // the interface, and only a changed lease or DNS server logs.
        let changed = !self.dhcp_active
            || self.ipv4_cidr != Some(lease.address)
            || self.gateway != lease.router;
        #[cfg(target_arch = "x86_64")]
        let log = changed || self.dns_server != lease.dns;
        self.ipv4_cidr = Some(lease.address);
        self.gateway = lease.router;
        self.dns_server = lease.dns;
        self.dhcp_active = true;
        if changed {
            self.iface.update_ip_addrs(|addrs| {
                addrs.clear();
                let _ = addrs.push(IpCidr::Ipv4(lease.address));
            });
            self.iface.routes_mut().remove_default_ipv4_route();
            if let Some(gw) = lease.router {
                let _ = self.iface.routes_mut().add_default_ipv4_route(gw);
            }
        }
        #[cfg(target_arch = "x86_64")]
        {
            super::obs::set_link(
                self.mac,
                lease.address.address().octets(),
                lease.router.map(|gw| gw.octets()),
            );
            if log {
                super::serial(&format!(
                    "{} dhcp ip={} gw={:?} dns={:?}\r\n",
                    self.ifname, lease.address, lease.router, self.dns_server
                ));
            }
            super::obs::dhcp_configured(lease.panic_target);
        }
        #[cfg(target_arch = "aarch64")]
        kprintln!(
            "net: {} dhcp ip={} gw={:?} dns={:?}",
            self.ifname,
            lease.address,
            lease.router,
            self.dns_server
        );
    }
}

/// The parts of a `DHCPv4` lease the stack keeps.
struct Lease {
    address: Ipv4Cidr,
    router: Option<Ipv4Address>,
    dns: Option<Ipv4Address>,
    /// The panic target from option 224 of the reply.
    #[cfg(target_arch = "x86_64")]
    panic_target: Option<kernel_core::obs::target::PanicTarget>,
}

/// DHCP options the x86-64 client asks for: subnet mask, router, DNS server
/// and the panic target (`kernel_core::obs::target::DHCP_OPTION`, 224).
#[cfg(target_arch = "x86_64")]
static DHCP_PARAMETERS: [u8; 4] = [1, 3, 6, kernel_core::obs::target::DHCP_OPTION];

/// Bytes kept of the last DHCP reply. `smoltcp` copies every DHCP payload
/// it processes into this buffer when it fits and leaves the old bytes when
/// it does not, so the buffer can hold a different reply than the one that
/// configured the lease; [`panic_target_option`] checks that it matches.
#[cfg(target_arch = "x86_64")]
const DHCP_REPLY_BYTES: usize = 1500;

/// A `DHCPv4` socket that requests option 224 and keeps the raw reply, so
/// the panic target can be read from it (`smoltcp`'s `Config` exposes the
/// reply as `packet`, not unknown options).
#[cfg(target_arch = "x86_64")]
fn dhcp_socket() -> dhcpv4::Socket<'static> {
    let mut socket = dhcpv4::Socket::new();
    socket.set_parameter_request_list(&DHCP_PARAMETERS);
    // One buffer per interface for the life of the kernel.
    socket.set_receive_packet_buffer(vec![0u8; DHCP_REPLY_BYTES].leak());
    socket
}

/// The panic target in option 224 of the DHCP reply, if present and valid.
///
/// The kept reply must be a `DHCPACK` (option 53 = 5) for `address`;
/// anything else is a stale or unrelated reply left in the buffer (see
/// [`DHCP_REPLY_BYTES`]) and gives no target.
#[cfg(target_arch = "x86_64")]
fn panic_target_option(
    packet: Option<&smoltcp::wire::DhcpPacket<&[u8]>>,
    address: smoltcp::wire::Ipv4Address,
) -> Option<kernel_core::obs::target::PanicTarget> {
    use kernel_core::obs::target::{DHCP_OPTION, from_dhcp_option};
    const MESSAGE_TYPE: u8 = 53;
    const ACK: u8 = 5;
    let packet = packet?;
    let ack = packet
        .options()
        .any(|option| option.kind == MESSAGE_TYPE && option.data == [ACK]);
    if !ack || packet.your_ip() != address {
        return None;
    }
    packet
        .options()
        .find(|option| option.kind == DHCP_OPTION)
        .and_then(|option| from_dhcp_option(option.data))
}

/// Initialize the `smoltcp` IPv4 stack (`eth0` + `DHCPv4` on Pi 3 B, or `127.0.0.1/8` loopback fallback).
#[cfg(target_arch = "aarch64")]
pub fn init() {
    let mut seed_bytes = [0u8; 8];
    if drivers::rng::fill_bytes(&mut seed_bytes).is_err() {
        kprintln!("net: hardware RNG unavailable; interface initialization deferred");
        return;
    }

    let eth_iface = if let Some(mac) = drivers::smsc95xx::mac_address() {
        Some((mac, NetDevice::Smsc))
    } else {
        drivers::cdc_ecm::mac_address().map(|mac| (mac, NetDevice::CdcEcm))
    };

    if let Some((mac, mut device)) = eth_iface {
        let mut cfg = Config::new(HardwareAddress::Ethernet(EthernetAddress(mac)));
        cfg.random_seed = u64::from_le_bytes(seed_bytes);

        let iface = Interface::new(cfg, &mut device, now_instant());
        let mut sockets = SocketSet::new(Vec::new());
        let dhcp_handle = sockets.add(dhcpv4::Socket::new());

        let mut stack = NetStack {
            device,
            iface,
            sockets,
            dhcp_handle: Some(dhcp_handle),
            closing: Vec::new(),
            mac,
            ifname: "eth0",
            was_link_up: false,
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
    } else {
        let lo_mac = [0x02, 0x00, 0x00, 0x00, 0x00, 0x01];
        let mut cfg = Config::new(HardwareAddress::Ethernet(EthernetAddress(lo_mac)));
        cfg.random_seed = u64::from_le_bytes(seed_bytes);
        let mut device = NetDevice::Loopback(VecDeque::new());
        let mut iface = Interface::new(cfg, &mut device, now_instant());
        let lo_cidr = Ipv4Cidr::new(Ipv4Address::LOCALHOST, 8);
        iface.update_ip_addrs(|addrs| {
            let _ = addrs.push(IpCidr::Ipv4(lo_cidr));
        });
        let stack = NetStack {
            device,
            iface,
            sockets: SocketSet::new(Vec::new()),
            dhcp_handle: None,
            closing: Vec::new(),
            mac: lo_mac,
            ifname: "lo",
            was_link_up: true,
            dhcp_active: false,
            ipv4_cidr: Some(lo_cidr),
            gateway: None,
            dns_server: None,
            next_ephemeral_port: 49_152,
            static_ip_pending: None,
        };
        *NET.lock() = Some(stack);
        kprintln!("net: smoltcp IPv4 loopback started on lo (127.0.0.1/8)");
    }
}

/// Attach a `smoltcp` IPv4 + `DHCPv4` interface for onboard CYW43438 Wi-Fi (`wlan0`).
#[cfg(target_arch = "aarch64")]
pub fn attach_wlan0() {
    let Some(mac) = drivers::cyw43::mac_address() else {
        kprintln!("net: wlan0 attachment failed; Wi-Fi unavailable for this boot");
        return;
    };
    let mut seed_bytes = [0u8; 8];
    if drivers::rng::fill_bytes(&mut seed_bytes).is_err() {
        kprintln!(
            "net: wlan0 attachment failed: hardware RNG unavailable; Wi-Fi unavailable for this boot"
        );
        return;
    }
    let mut cfg = Config::new(HardwareAddress::Ethernet(EthernetAddress(mac)));
    cfg.random_seed = u64::from_le_bytes(seed_bytes);

    let mut device = NetDevice::Wlan;
    let iface = Interface::new(cfg, &mut device, now_instant());
    let mut sockets = SocketSet::new(Vec::new());
    let dhcp_handle = sockets.add(dhcpv4::Socket::new());
    *WLAN.lock() = Some(NetStack {
        device,
        iface,
        sockets,
        dhcp_handle: Some(dhcp_handle),
        closing: Vec::new(),
        mac,
        ifname: "wlan0",
        was_link_up: false,
        dhcp_active: false,
        ipv4_cidr: None,
        gateway: None,
        dns_server: None,
        next_ephemeral_port: 49_152,
        static_ip_pending: None,
    });
    kprintln!("net: smoltcp IPv4 + DHCPv4 attached on wlan0");
}

/// Return whether `eth0` is active in the kernel network stack.
#[must_use]
#[cfg(target_arch = "aarch64")]
pub fn has_eth0() -> bool {
    drivers::smsc95xx::is_present() || drivers::cdc_ecm::is_present()
}

#[cfg(target_arch = "x86_64")]
pub(super) fn has_eth0() -> bool {
    NET.lock().is_some()
}

#[cfg(target_arch = "x86_64")]
pub(super) fn start(mac: [u8; 6], mut device: NetDevice) {
    let mut seed = [0; 8];
    if super::random::fill(&mut seed) != Ok(seed.len()) {
        super::serial("eth0: no random seed, interface disabled\r\n");
        return;
    }
    let mut config = Config::new(HardwareAddress::Ethernet(EthernetAddress(mac)));
    config.random_seed = u64::from_ne_bytes(seed);
    let iface = Interface::new(config, &mut device, now_instant());
    let mut sockets = SocketSet::new(Vec::new());
    let dhcp_handle = Some(sockets.add(dhcp_socket()));
    let mut stack = NetStack {
        device,
        iface,
        sockets,
        dhcp_handle,
        closing: Vec::new(),
        mac,
        ifname: "eth0",
        was_link_up: false,
        dhcp_active: false,
        ipv4_cidr: None,
        gateway: None,
        dns_server: None,
        next_ephemeral_port: 49_152,
    };
    stack.poll_once();
    *NET.lock() = Some(stack);
}

#[cfg(target_arch = "x86_64")]
#[path = "../x86_64/inet.rs"]
pub(super) mod inet;

/// Return whether `wlan0` is active in the kernel network stack.
#[must_use]
#[cfg(target_arch = "aarch64")]
pub fn has_wlan0() -> bool {
    drivers::cyw43::is_ready()
}

/// Retry deferred initial interfaces once entropy becomes available.
#[cfg(target_arch = "aarch64")]
pub fn retry_init() {
    if NET.lock().is_none() {
        init();
    }
    attach_wlan0();
}

/// Poll the network stack if at least [`POLL_INTERVAL_NS`] has elapsed (non-blocking).
pub fn poll_periodic() {
    let now = uptime_ns();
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
    if let Some(mut guard) = WLAN.try_lock()
        && let Some(wlan) = guard.as_mut()
    {
        wlan.poll_once();
    }
}

/// Immediately poll the network stack (used by `AF_INET` syscalls).
pub fn poll_now() {
    if let Some(stack) = NET.lock().as_mut() {
        stack.poll_once();
    }
    if let Some(wlan) = WLAN.lock().as_mut() {
        wlan.poll_once();
    }
}

/// Fetch an initramfs CPIO archive over HTTP when `hatos.net_initrd=IP:PORT/PATH` is present
/// on the kernel command line and copper Ethernet (`eth0`) is available.
#[expect(
    clippy::too_many_lines,
    reason = "Self-contained HTTP/1.0 netboot client keeps socket lifecycle linear"
)]
#[must_use]
#[cfg(target_arch = "aarch64")]
pub fn fetch_http_initramfs(cmdline: &str) -> Option<Vec<u8>> {
    const MAX_HEADER: usize = 16 * 1024;
    const MAX_BODY: usize = 128 * 1024 * 1024;
    if !has_eth0() {
        return None;
    }
    let spec = cmdline
        .split_whitespace()
        .find_map(|tok| tok.strip_prefix("hatos.net_initrd="))?;
    let (host_port, path_part) = spec.split_once('/')?;
    let (ip_str, port_str) = host_port.split_once(':')?;
    let mut octets = [0u8; 4];
    for (idx, part) in ip_str.split('.').enumerate() {
        if idx >= 4 {
            return None;
        }
        octets[idx] = part.parse::<u8>().ok()?;
    }
    let port = port_str.parse::<u16>().ok()?;
    let req_path = format!("/{path_part}");

    kprintln!(
        "netboot: waiting for eth0 DHCP before fetching http://{}.{}.{}.{}:{port}{req_path}",
        octets[0],
        octets[1],
        octets[2],
        octets[3]
    );
    let dhcp_deadline = drivers::timer::uptime_ns().saturating_add(15_000_000_000);
    loop {
        let stack_present = NET.lock().is_some();
        match kernel_core::retry::net_retry(
            stack_present,
            drivers::timer::uptime_ns(),
            dhcp_deadline,
        ) {
            kernel_core::retry::NetRetry::UseStack => {}
            kernel_core::retry::NetRetry::Timeout => return None,
            kernel_core::retry::NetRetry::Initialize => {
                init();
                if NET.lock().is_none() {
                    drivers::timer::delay_us(1000);
                    continue;
                }
            }
        }
        let ready = {
            let mut guard = NET.lock();
            let stack = guard.as_mut()?;
            stack.poll_once();
            stack.ipv4_cidr.is_some()
        };
        if ready {
            break;
        }
        if drivers::timer::uptime_ns() >= dhcp_deadline {
            kprintln!("netboot: DHCP timeout, falling back to local initrd");
            return None;
        }
        drivers::timer::delay_us(1000);
    }

    let t0 = drivers::timer::uptime_ns();
    let handle = {
        let mut guard = NET.lock();
        let stack = guard.as_mut()?;
        let sock = tcp::Socket::new(
            tcp::SocketBuffer::new(vec![0u8; 64 * 1024]),
            tcp::SocketBuffer::new(vec![0u8; 4 * 1024]),
        );
        let h = stack.sockets.add(sock);
        let local_port = stack.alloc_ephemeral_port();
        let remote = IpEndpoint::new(IpAddress::Ipv4(Ipv4Address::from_octets(octets)), port);
        let cx = stack.iface.context();
        if stack
            .sockets
            .get_mut::<tcp::Socket>(h)
            .connect(cx, remote, local_port)
            .is_err()
        {
            let _ = stack.sockets.remove(h);
            return None;
        }
        stack.poll_once();
        h
    };

    let req = format!("GET {req_path} HTTP/1.0\r\nHost: hatos\r\nConnection: close\r\n\r\n");
    let mut sent = false;
    let mut header_buf: Vec<u8> = Vec::with_capacity(512);
    let mut headers_done = false;
    let mut body: Vec<u8> = Vec::new();
    let mut expected_len: Option<usize> = None;
    let mut chunk = vec![0u8; 8192];
    let xfer_deadline = drivers::timer::uptime_ns().saturating_add(60_000_000_000);
    macro_rules! reject_transfer {
        () => {{
            kprintln!("netboot: response exceeds limits or allocation failed");
            let mut guard = NET.lock();
            if let Some(stack) = guard.as_mut() {
                stack.sockets.get_mut::<tcp::Socket>(handle).abort();
                let _ = stack.sockets.remove(handle);
            }
            return None;
        }};
    }

    loop {
        let (got, eof, failed) = {
            let mut guard = NET.lock();
            let stack = guard.as_mut()?;
            stack.poll_once();
            let tcp_sock = stack.sockets.get_mut::<tcp::Socket>(handle);
            if !sent && tcp_sock.can_send() && tcp_sock.send_slice(req.as_bytes()).is_ok() {
                sent = true;
                stack.poll_once();
            }
            let tcp_sock = stack.sockets.get_mut::<tcp::Socket>(handle);
            if tcp_sock.can_recv() {
                let n = tcp_sock.recv_slice(&mut chunk).unwrap_or(0);
                stack.poll_once();
                (n, false, false)
            } else if !sent && tcp_sock.state() == tcp::State::Closed {
                (0, false, true)
            } else if sent && !tcp_sock.may_recv() {
                (0, true, false)
            } else {
                (0, false, false)
            }
        };

        if failed || drivers::timer::uptime_ns() >= xfer_deadline {
            kprintln!("netboot: HTTP transfer failed or timed out");
            let mut guard = NET.lock();
            if let Some(stack) = guard.as_mut() {
                stack.sockets.get_mut::<tcp::Socket>(handle).abort();
                let _ = stack.sockets.remove(handle);
            }
            return None;
        }
        if got > 0 {
            if headers_done {
                if !kernel_core::limits::fits(body.len(), got, MAX_BODY)
                    || body.try_reserve(got).is_err()
                {
                    reject_transfer!();
                }
                body.extend_from_slice(&chunk[..got]);
            } else {
                if header_buf.try_reserve(got).is_err() {
                    reject_transfer!();
                }
                header_buf.extend_from_slice(&chunk[..got]);
                if let Some(pos) = header_buf.windows(4).position(|w| w == b"\r\n\r\n") {
                    if pos + 4 > MAX_HEADER {
                        reject_transfer!();
                    }
                    let hdr_text = core::str::from_utf8(&header_buf[..pos]).unwrap_or("");
                    if !hdr_text.starts_with("HTTP/1.0 200")
                        && !hdr_text.starts_with("HTTP/1.1 200")
                    {
                        kprintln!(
                            "netboot: HTTP error status: {}",
                            hdr_text.lines().next().unwrap_or("")
                        );
                        let mut guard = NET.lock();
                        if let Some(stack) = guard.as_mut() {
                            stack.sockets.get_mut::<tcp::Socket>(handle).abort();
                            let _ = stack.sockets.remove(handle);
                        }
                        return None;
                    }
                    for line in hdr_text.lines() {
                        if let Some(val) = line
                            .strip_prefix("Content-Length:")
                            .or_else(|| line.strip_prefix("content-length:"))
                            && let Ok(n) = val.trim().parse::<usize>()
                        {
                            if n > MAX_BODY || body.try_reserve(n).is_err() {
                                reject_transfer!();
                            }
                            expected_len = Some(n);
                        }
                    }
                    if !kernel_core::limits::fits(0, header_buf.len() - pos - 4, MAX_BODY)
                        || body.try_reserve(header_buf.len() - pos - 4).is_err()
                    {
                        reject_transfer!();
                    }
                    body.extend_from_slice(&header_buf[pos + 4..]);
                    headers_done = true;
                } else if header_buf.len() > MAX_HEADER {
                    reject_transfer!();
                }
            }
        } else if eof {
            break;
        } else {
            drivers::timer::delay_us(200);
        }
    }

    {
        let mut guard = NET.lock();
        if let Some(stack) = guard.as_mut() {
            stack.sockets.get_mut::<tcp::Socket>(handle).close();
            stack.closing.push(handle);
            stack.poll_once();
        }
    }

    if !headers_done || expected_len.is_some_and(|want| body.len() < want) {
        kprintln!(
            "netboot: truncated HTTP initrd (got {} expected {:?})",
            body.len(),
            expected_len
        );
        return None;
    }
    let dt_ms = (drivers::timer::uptime_ns().saturating_sub(t0) / 1_000_000).max(1);
    let kib = body.len() as u64 / 1024;
    let rate = kib.saturating_mul(1000) / dt_ms;
    kprintln!("netboot: fetched initrd {kib} KiB over HTTP in {dt_ms} ms ({rate} KiB/s)");
    Some(body)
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
    #[cfg(target_arch = "x86_64")]
    let link = if stack.device.link_up() { "up" } else { "down" };
    #[cfg(target_arch = "aarch64")]
    let link = if drivers::smsc95xx::link_up() || drivers::cdc_ecm::link_up() {
        "up"
    } else {
        "down"
    };
    let out = format!(
        "eth0 ip={ip} gw={gw} dns={dns} mac={:02x}:{:02x}:{:02x}:{:02x}:{:02x}:{:02x} link={link}\n",
        stack.mac[0], stack.mac[1], stack.mac[2], stack.mac[3], stack.mac[4], stack.mac[5]
    );
    drop(guard);
    #[cfg(target_arch = "aarch64")]
    let mut out = out;
    #[cfg(target_arch = "aarch64")]
    if let Some(wlan) = WLAN.lock().as_ref() {
        let wip = wlan
            .ipv4_cidr
            .map_or_else(|| String::from("unassigned"), |c| format!("{c}"));
        let wgw = wlan
            .gateway
            .map_or_else(|| String::from("none"), |g| format!("{g}"));
        let wdns = wlan
            .dns_server
            .map_or_else(|| String::from("none"), |d| format!("{d}"));
        let wlink = if drivers::cyw43::is_link_up() {
            "up"
        } else {
            "down"
        };
        let _ = core::fmt::Write::write_fmt(
            &mut out,
            format_args!(
                "wlan0 ip={wip} gw={wgw} dns={wdns} mac={:02x}:{:02x}:{:02x}:{:02x}:{:02x}:{:02x} link={wlink}\n",
                wlan.mac[0], wlan.mac[1], wlan.mac[2], wlan.mac[3], wlan.mac[4], wlan.mac[5]
            ),
        );
    }
    out
}

/// Handle `SIOCSIFADDR` for `eth0` (preserves DHCP lease against QEMU's hardcoded `10.0.2.15`).
#[cfg(target_arch = "aarch64")]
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
#[cfg(target_arch = "aarch64")]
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
#[cfg(target_arch = "aarch64")]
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
    on_wlan: bool,
    handle: Option<SocketHandle>,
    listen_handles: Vec<SocketHandle>,
    wlan_listen_handles: Vec<SocketHandle>,
    pub local_port: u16,
    pub remote: Option<([u8; 4], u16)>,
    pub listening_port: Option<u16>,
    nodelay: bool,
    pub rcv_timeout_ns: Option<u64>,
    pub snd_timeout_ns: Option<u64>,
    connecting: bool,
    #[cfg(target_arch = "x86_64")]
    connect_waiter: Option<i32>,
    shutdown_mask: u8,
    last_error: i32,
}

impl InetSocket {
    const fn stack_lock(&self) -> &'static SpinLock<Option<NetStack>> {
        if self.on_wlan { &WLAN } else { &NET }
    }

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
            on_wlan: false,
            handle,
            listen_handles: Vec::new(),
            wlan_listen_handles: Vec::new(),
            local_port: 0,
            remote: None,
            listening_port: None,
            nodelay: false,
            rcv_timeout_ns: None,
            snd_timeout_ns: None,
            connecting: false,
            #[cfg(target_arch = "x86_64")]
            connect_waiter: None,
            shutdown_mask: 0,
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

    fn listener_socket(&self) -> tcp::Socket<'static> {
        let mut socket = new_tcp_socket();
        socket.set_nagle_enabled(!self.nodelay);
        socket
    }

    /// Start listening on a bound TCP port (`listen`) with a multi-socket backlog pool.
    ///
    /// # Errors
    /// Returns `-ENETUNREACH`, `-EADDRINUSE`, or `-EINVAL`.
    pub fn listen(&mut self) -> Result<(), i64> {
        if self.kind != sock::SOCK_STREAM {
            return Err(-errno::EINVAL);
        }
        let mut guard = NET.lock();
        let stack = guard.as_mut().ok_or(-errno::ENETUNREACH)?;
        let port = if self.local_port == 0 {
            let p = stack.alloc_ephemeral_port();
            self.local_port = p;
            p
        } else {
            self.local_port
        };
        if let Some(handle) = self.handle.take() {
            let tcp_sock = stack.sockets.get_mut::<tcp::Socket>(handle);
            if !tcp_sock.is_listening() {
                tcp_sock.listen(port).map_err(|_| -errno::EADDRINUSE)?;
            }
            self.listen_handles.push(handle);
        }
        while self.listen_handles.len() < LISTEN_BACKLOG {
            let h = stack.sockets.add(self.listener_socket());
            if stack.sockets.get_mut::<tcp::Socket>(h).listen(port).is_ok() {
                self.listen_handles.push(h);
            } else {
                let _ = stack.sockets.remove(h);
                break;
            }
        }
        self.listening_port = Some(port);
        stack.poll_once();
        drop(guard);

        // Also mirror TCP listen backlog onto `wlan0` so services like `hatos-sshd` accept Wi-Fi connections.
        if let Some(wlan) = WLAN.lock().as_mut() {
            while self.wlan_listen_handles.len() < LISTEN_BACKLOG {
                let h = wlan.sockets.add(self.listener_socket());
                if wlan.sockets.get_mut::<tcp::Socket>(h).listen(port).is_ok() {
                    self.wlan_listen_handles.push(h);
                } else {
                    let _ = wlan.sockets.remove(h);
                    break;
                }
            }
            wlan.poll_once();
        }
        Ok(())
    }

    /// Non-blocking accept on a listening TCP socket (checks both `eth0` and `wlan0`).
    ///
    /// # Errors
    /// Returns `-EAGAIN` if no client has completed the handshake yet.
    pub fn try_accept(&mut self) -> Result<(Self, [u8; 4], u16), i64> {
        let listen_port = self.listening_port.ok_or(-errno::EINVAL)?;
        {
            let mut guard = NET.lock();
            let stack = guard.as_mut().ok_or(-errno::ENETUNREACH)?;
            stack.poll_once();
            if let Some(pos) = self.listen_handles.iter().position(|&h| {
                let tcp_sock = stack.sockets.get::<tcp::Socket>(h);
                tcp_sock.is_active() && tcp_sock.state() != tcp::State::Listen
            }) {
                let handle = self.listen_handles.swap_remove(pos);
                let (peer_ip, peer_port) = extract_remote_ep(stack, handle);
                let replacement = stack.sockets.add(self.listener_socket());
                let _ = stack
                    .sockets
                    .get_mut::<tcp::Socket>(replacement)
                    .listen(listen_port);
                self.listen_handles.push(replacement);
                return Ok((
                    self.accepted(handle, false, listen_port, peer_ip, peer_port),
                    peer_ip,
                    peer_port,
                ));
            }
        }
        if !self.wlan_listen_handles.is_empty()
            && let Some(wlan) = WLAN.lock().as_mut()
        {
            wlan.poll_once();
            if let Some(pos) = self.wlan_listen_handles.iter().position(|&h| {
                let tcp_sock = wlan.sockets.get::<tcp::Socket>(h);
                tcp_sock.is_active() && tcp_sock.state() != tcp::State::Listen
            }) {
                let handle = self.wlan_listen_handles.swap_remove(pos);
                let (peer_ip, peer_port) = extract_remote_ep(wlan, handle);
                let replacement = wlan.sockets.add(self.listener_socket());
                let _ = wlan
                    .sockets
                    .get_mut::<tcp::Socket>(replacement)
                    .listen(listen_port);
                self.wlan_listen_handles.push(replacement);
                return Ok((
                    self.accepted(handle, true, listen_port, peer_ip, peer_port),
                    peer_ip,
                    peer_port,
                ));
            }
        }
        Err(-errno::EAGAIN)
    }

    fn accepted(
        &self,
        handle: SocketHandle,
        on_wlan: bool,
        local_port: u16,
        peer_ip: [u8; 4],
        peer_port: u16,
    ) -> Self {
        Self {
            kind: sock::SOCK_STREAM,
            on_wlan,
            handle: Some(handle),
            listen_handles: Vec::new(),
            wlan_listen_handles: Vec::new(),
            local_port,
            remote: Some((peer_ip, peer_port)),
            listening_port: None,
            nodelay: self.nodelay,
            rcv_timeout_ns: self.rcv_timeout_ns,
            snd_timeout_ns: self.snd_timeout_ns,
            connecting: false,
            #[cfg(target_arch = "x86_64")]
            connect_waiter: None,
            shutdown_mask: 0,
            last_error: 0,
        }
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
            let mut guard = self.stack_lock().lock();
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
        let mut guard = self.stack_lock().lock();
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
        if self.shutdown_mask & 2 != 0 {
            return Err(-errno::EPIPE);
        }
        let mut guard = self.stack_lock().lock();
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
    #[cfg(target_arch = "aarch64")]
    pub fn try_recv(&mut self, dst: &mut [u8]) -> Result<(usize, Option<Ipv4Endpoint>), i64> {
        self.try_recv_msg(dst).map(|(n, peer, _)| (n, peer))
    }

    /// Receive data, its source, and the output flags for `recvmsg`.
    ///
    /// # Errors
    /// Returns `-EAGAIN` if no data is available, or a transport error.
    pub fn try_recv_msg(
        &mut self,
        dst: &mut [u8],
    ) -> Result<(usize, Option<Ipv4Endpoint>, i32), i64> {
        if self.shutdown_mask & 1 != 0 || (dst.is_empty() && self.kind == sock::SOCK_STREAM) {
            return Ok((0, self.remote, 0));
        }
        let mut guard = self.stack_lock().lock();
        let stack = guard.as_mut().ok_or(-errno::ENETUNREACH)?;
        stack.poll_once();
        let handle = self.handle.ok_or(-errno::ENETUNREACH)?;

        if self.kind == sock::SOCK_DGRAM {
            let udp_sock = stack.sockets.get_mut::<udp::Socket>(handle);
            if !udp_sock.can_recv() {
                return Err(-errno::EAGAIN);
            }
            let (packet, meta) = udp_sock.recv().map_err(|_| -errno::EAGAIN)?;
            let n = dst.len().min(packet.len());
            dst[..n].copy_from_slice(&packet[..n]);
            let IpAddress::Ipv4(ip) = meta.endpoint.addr;
            let flags = if n < packet.len() { sock::MSG_TRUNC } else { 0 };
            return Ok((n, Some((ip.octets(), meta.endpoint.port)), flags));
        }

        let tcp_sock = stack.sockets.get_mut::<tcp::Socket>(handle);
        if tcp_sock.can_recv() {
            let n = tcp_sock.recv_slice(dst).map_err(|_| -errno::ECONNRESET)?;
            stack.poll_once();
            return Ok((n, self.remote, 0));
        }
        if !tcp_sock.may_recv() {
            return Ok((0, self.remote, 0)); // EOF
        }
        Err(-errno::EAGAIN)
    }

    /// Compute `poll`/`ppoll`/`epoll` readiness bits for this `AF_INET` socket.
    #[must_use]
    pub fn poll_events(&mut self, events: i16) -> i16 {
        if self.listening_port.is_some() {
            let mut has_client = {
                let mut guard = NET.lock();
                if let Some(stack) = guard.as_mut() {
                    stack.poll_once();
                    self.listen_handles.iter().any(|&h| {
                        let tcp_sock = stack.sockets.get::<tcp::Socket>(h);
                        tcp_sock.is_active() && tcp_sock.state() != tcp::State::Listen
                    })
                } else {
                    false
                }
            };
            if !has_client
                && !self.wlan_listen_handles.is_empty()
                && let Some(wlan) = WLAN.lock().as_mut()
            {
                wlan.poll_once();
                has_client = self.wlan_listen_handles.iter().any(|&h| {
                    let tcp_sock = wlan.sockets.get::<tcp::Socket>(h);
                    tcp_sock.is_active() && tcp_sock.state() != tcp::State::Listen
                });
            }
            return if has_client && (events & poll::POLLIN) != 0 {
                poll::POLLIN
            } else {
                0
            };
        }
        let mut guard = self.stack_lock().lock();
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
                && (tcp_sock.can_recv() || (!self.connecting && !tcp_sock.may_recv()))
            {
                revents |= poll::POLLIN;
            }
            if !self.connecting && !tcp_sock.may_recv() && (events & poll::POLLRDHUP) != 0 {
                revents |= poll::POLLRDHUP;
            }
            if (events & poll::POLLOUT) != 0 && tcp_sock.can_send() {
                revents |= poll::POLLOUT;
            }
        }
        if self.shutdown_mask & 1 != 0 {
            revents |= events & (poll::POLLIN | poll::POLLRDHUP);
        }
        revents
    }

    /// Return local `(ipv4_octets, port)` for `getsockname`.
    #[must_use]
    pub fn local_addr(&self) -> ([u8; 4], u16) {
        let ip = self
            .stack_lock()
            .lock()
            .as_ref()
            .and_then(|s| s.ipv4_cidr)
            .map_or([0; 4], |c| c.address().octets());
        (ip, self.local_port)
    }

    /// Disable reading (bit 0), writing (bit 1), or both on this open socket.
    ///
    /// # Errors
    /// Returns `-ENOTCONN` for an unconnected socket.
    pub fn shutdown(&mut self, mask: u8) -> Result<(), i64> {
        if self.remote.is_none() {
            return Err(-errno::ENOTCONN);
        }
        self.shutdown_mask |= mask;
        if mask & 2 != 0 && self.kind == sock::SOCK_STREAM {
            let mut guard = self.stack_lock().lock();
            if let (Some(stack), Some(handle)) = (guard.as_mut(), self.handle) {
                stack.sockets.get_mut::<tcp::Socket>(handle).close();
                stack.poll_once();
            }
        }
        Ok(())
    }
}

fn extract_remote_ep(stack: &NetStack, handle: SocketHandle) -> ([u8; 4], u16) {
    match stack.sockets.get::<tcp::Socket>(handle).remote_endpoint() {
        Some(IpEndpoint {
            addr: IpAddress::Ipv4(ip),
            port,
        }) => (ip.octets(), port),
        None => ([0; 4], 0),
    }
}

impl Drop for InetSocket {
    fn drop(&mut self) {
        if !self.listen_handles.is_empty()
            && let Some(stack) = NET.lock().as_mut()
        {
            for h in self.listen_handles.drain(..) {
                stack.sockets.get_mut::<tcp::Socket>(h).abort();
                let _ = stack.sockets.remove(h);
            }
            stack.poll_once();
        }
        if !self.wlan_listen_handles.is_empty()
            && let Some(wlan) = WLAN.lock().as_mut()
        {
            for h in self.wlan_listen_handles.drain(..) {
                wlan.sockets.get_mut::<tcp::Socket>(h).abort();
                let _ = wlan.sockets.remove(h);
            }
            wlan.poll_once();
        }
        if let Some(handle) = self.handle.take()
            && let Some(stack) = self.stack_lock().lock().as_mut()
        {
            if self.kind == sock::SOCK_STREAM {
                let tcp_sock = stack.sockets.get_mut::<tcp::Socket>(handle);
                if tcp_sock.is_active() {
                    tcp_sock.close();
                    stack.closing.push(handle);
                } else {
                    tcp_sock.abort();
                    let _ = stack.sockets.remove(handle);
                }
            } else {
                stack.sockets.get_mut::<udp::Socket>(handle).close();
                let _ = stack.sockets.remove(handle);
            }
            stack.poll_once();
        }
    }
}
