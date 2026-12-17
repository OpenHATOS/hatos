//! Cached link state for the panic datagram.
//!
//! The panic path cannot ask the network stack for addresses: the stack may
//! hold its lock, and `smoltcp` keeps its neighbour cache private. So the
//! kernel copies what it needs into a [`PanicNet`] while it runs normally:
//!
//! - the target picked by [`super::target::TargetSources`] from the command
//!   line, `/proc/hatos/panic-target` and DHCP option 224
//!   ([`PanicNet::set_target`], [`PanicNet::clear_target`]);
//! - the local MAC, the leased IPv4 address and the gateway address when DHCP
//!   configures the interface or renews the lease ([`PanicNet::set_link`]);
//! - next-hop MAC addresses learned from received frames
//!   ([`PanicNet::learn`]): a frame whose IPv4 source (or ARP sender) is the
//!   target gives the target's next hop, one from the gateway gives the
//!   gateway's MAC.
//!
//! Every field is an atomic word, so the panic path reads it without a lock
//! and nothing allocates. [`prepare_panic_datagram`] then builds the whole
//! Ethernet frame, or returns `None` when something is still unknown.

use core::sync::atomic::{AtomicU64, Ordering};

use super::frame::{self, build_udp_frame};
use super::target::{PanicTarget, pack_target, unpack_target};

/// UDP source port of the panic datagram.
pub const SOURCE_PORT: u16 = 6600;

/// Marks a word as holding a value (no stored value uses bit 63).
const VALID: u64 = 1 << 63;

fn pack_mac(mac: [u8; 6]) -> u64 {
    let mut b = [0u8; 8];
    b[2..].copy_from_slice(&mac);
    VALID | u64::from_be_bytes(b)
}

fn unpack_mac(word: u64) -> Option<[u8; 6]> {
    let b = word.to_be_bytes();
    (word & VALID != 0).then(|| [b[2], b[3], b[4], b[5], b[6], b[7]])
}

fn pack_ip(ip: [u8; 4]) -> u64 {
    VALID | u64::from(u32::from_be_bytes(ip))
}

fn unpack_ip(word: u64) -> Option<[u8; 4]> {
    let b = word.to_be_bytes();
    (word & VALID != 0).then(|| [b[4], b[5], b[6], b[7]])
}

/// A usable unicast next hop: not multicast or broadcast, not all zero.
fn unicast(mac: [u8; 6]) -> bool {
    mac[0] & 1 == 0 && mac != [0; 6]
}

/// Lock-free store of everything the panic datagram needs.
///
/// Writers are the boot path (target) and the network poll path (link and
/// learning); the reader is the panic handler. A field may be read while it
/// is being replaced, so each field is one word and is valid on its own.
pub struct PanicNet {
    target: AtomicU64,
    local_mac: AtomicU64,
    local_ip: AtomicU64,
    gateway_ip: AtomicU64,
    gateway_mac: AtomicU64,
    target_mac: AtomicU64,
    /// Sender of the last frame learned, to adopt it when the lease that
    /// names it as gateway arrives just after (the DHCP reply itself).
    recent_ip: AtomicU64,
    recent_mac: AtomicU64,
}

impl Default for PanicNet {
    fn default() -> Self {
        Self::new()
    }
}

impl PanicNet {
    /// Empty state: no target, no link.
    #[must_use]
    pub const fn new() -> Self {
        Self {
            target: AtomicU64::new(0),
            local_mac: AtomicU64::new(0),
            local_ip: AtomicU64::new(0),
            gateway_ip: AtomicU64::new(0),
            gateway_mac: AtomicU64::new(0),
            target_mac: AtomicU64::new(0),
            recent_ip: AtomicU64::new(0),
            recent_mac: AtomicU64::new(0),
        }
    }

    /// Set where panic records go. A changed target forgets its next hop.
    pub fn set_target(&self, target: PanicTarget) {
        let word = pack_target(target);
        if self.target.swap(word, Ordering::AcqRel) != word {
            self.target_mac.store(0, Ordering::Release);
        }
    }

    /// Forget the target: no panic datagram is sent until a new one is set.
    pub fn clear_target(&self) {
        self.target.store(0, Ordering::Release);
        self.target_mac.store(0, Ordering::Release);
    }

    /// The configured target, if any.
    #[must_use]
    pub fn target(&self) -> Option<PanicTarget> {
        unpack_target(self.target.load(Ordering::Acquire))
    }

    /// Record the interface MAC, the leased address and the default gateway.
    ///
    /// Called when DHCP configures the interface and on every renewal. A new
    /// gateway address forgets the old gateway MAC; the sender of the frame
    /// learned just before (normally the DHCP reply) is adopted if it is the
    /// gateway or the target.
    pub fn set_link(&self, local_mac: [u8; 6], local_ip: [u8; 4], gateway: Option<[u8; 4]>) {
        self.local_mac.store(pack_mac(local_mac), Ordering::Release);
        self.local_ip.store(pack_ip(local_ip), Ordering::Release);
        let gw = gateway.map_or(0, pack_ip);
        if self.gateway_ip.swap(gw, Ordering::AcqRel) != gw {
            self.gateway_mac.store(0, Ordering::Release);
        }
        let recent_ip = self.recent_ip.load(Ordering::Acquire);
        if let (Some(ip), Some(mac)) = (
            unpack_ip(recent_ip),
            unpack_mac(self.recent_mac.load(Ordering::Acquire)),
        ) {
            self.note(ip, mac);
        }
    }

    /// Forget the lease (link down or DHCP deconfigured). The local MAC and
    /// the target stay.
    pub fn clear_link(&self) {
        self.local_ip.store(0, Ordering::Release);
        self.gateway_ip.store(0, Ordering::Release);
        self.gateway_mac.store(0, Ordering::Release);
        self.target_mac.store(0, Ordering::Release);
    }

    /// Learn a next-hop MAC from a received Ethernet frame (see
    /// [`frame::sender`]). Cheap enough to call on every received frame.
    pub fn learn(&self, received: &[u8]) {
        let Some((ip, mac)) = frame::sender(received) else {
            return;
        };
        if !unicast(mac) || ip == [0; 4] || ip == [255; 4] {
            return;
        }
        self.recent_ip.store(pack_ip(ip), Ordering::Release);
        self.recent_mac.store(pack_mac(mac), Ordering::Release);
        self.note(ip, mac);
    }

    fn note(&self, ip: [u8; 4], mac: [u8; 6]) {
        if self.target().is_some_and(|t| t.ip == ip) {
            self.target_mac.store(pack_mac(mac), Ordering::Release);
        }
        if unpack_ip(self.gateway_ip.load(Ordering::Acquire)) == Some(ip) {
            self.gateway_mac.store(pack_mac(mac), Ordering::Release);
        }
    }

    /// The MAC to send the datagram to: the one learned from the target's own
    /// traffic, else the gateway's.
    ///
    /// There is no subnet check (the prefix is not cached): an on-link target
    /// that sent no traffic yet gets the gateway's MAC, which works only when
    /// the gateway forwards the frame back onto the link.
    #[must_use]
    pub fn next_hop(&self) -> Option<[u8; 6]> {
        unpack_mac(self.target_mac.load(Ordering::Acquire))
            .or_else(|| unpack_mac(self.gateway_mac.load(Ordering::Acquire)))
    }
}

/// Build the Ethernet frame that carries `record` to the panic target.
///
/// Returns its length in `out`, or `None` when the target, the lease or a
/// next-hop MAC is unknown, or the record does not fit in one frame. Never
/// allocates or blocks.
#[must_use]
pub fn prepare_panic_datagram(net: &PanicNet, record: &[u8], out: &mut [u8]) -> Option<usize> {
    let target = net.target()?;
    let src_mac = unpack_mac(net.local_mac.load(Ordering::Acquire))?;
    let src_ip = unpack_ip(net.local_ip.load(Ordering::Acquire))?;
    let dst_mac = net.next_hop()?;
    build_udp_frame(
        out,
        src_mac,
        dst_mac,
        src_ip,
        target.ip,
        SOURCE_PORT,
        target.port,
        record,
    )
    .ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::obs::frame::{HEADERS, MAX_FRAME, MAX_PAYLOAD};

    const LOCAL_MAC: [u8; 6] = [0x52, 0x54, 0x00, 0x12, 0x34, 0x56];
    const LOCAL_IP: [u8; 4] = [192, 168, 1, 50];
    const GW_IP: [u8; 4] = [192, 168, 1, 1];
    const GW_MAC: [u8; 6] = [0x02, 0, 0, 0, 0, 1];
    const KUDZU_IP: [u8; 4] = [192, 168, 1, 199];
    const KUDZU_MAC: [u8; 6] = [0x02, 0, 0, 0, 0, 0x99];
    const TARGET: PanicTarget = PanicTarget {
        ip: KUDZU_IP,
        port: 6600,
    };

    /// A received IPv4 frame from `ip` whose Ethernet source is `mac`.
    fn from(ip: [u8; 4], mac: [u8; 6]) -> Vec<u8> {
        let mut out = vec![0u8; MAX_FRAME];
        let n = build_udp_frame(&mut out, mac, LOCAL_MAC, ip, LOCAL_IP, 67, 68, b"x").unwrap();
        out.truncate(n);
        out
    }

    fn prepared(net: &PanicNet, record: &[u8]) -> Option<Vec<u8>> {
        let mut out = vec![0u8; MAX_FRAME];
        let n = prepare_panic_datagram(net, record, &mut out)?;
        out.truncate(n);
        Some(out)
    }

    #[test]
    fn packing_round_trips() {
        assert_eq!(unpack_mac(pack_mac([0xff; 6])), Some([0xff; 6]));
        assert_eq!(unpack_mac(0), None);
        assert_eq!(unpack_ip(pack_ip([255, 0, 1, 2])), Some([255, 0, 1, 2]));
        assert_eq!(unpack_ip(0), None);
        let t = PanicTarget {
            ip: [255, 254, 1, 0],
            port: 65535,
        };
        assert_eq!(unpack_target(pack_target(t)), Some(t));
        assert_eq!(unpack_target(0), None);
    }

    #[test]
    fn nothing_without_target_or_gateway_mac() {
        let net = PanicNet::default();
        assert_eq!(prepared(&net, b"rec"), None);
        net.set_link(LOCAL_MAC, LOCAL_IP, Some(GW_IP));
        assert_eq!(prepared(&net, b"rec"), None, "no target");
        net.set_target(TARGET);
        assert_eq!(net.target(), Some(TARGET));
        assert_eq!(prepared(&net, b"rec"), None, "no next-hop MAC");
        net.learn(&from(GW_IP, GW_MAC));
        assert!(prepared(&net, b"rec").is_some());
    }

    #[test]
    fn nothing_without_lease() {
        let net = PanicNet::new();
        net.set_target(TARGET);
        net.learn(&from(KUDZU_IP, KUDZU_MAC));
        assert_eq!(net.next_hop(), Some(KUDZU_MAC));
        assert_eq!(prepared(&net, b"rec"), None);
    }

    #[test]
    fn datagram_goes_to_gateway_with_cached_addresses() {
        let net = PanicNet::new();
        net.set_target(TARGET);
        net.set_link(LOCAL_MAC, LOCAL_IP, Some(GW_IP));
        net.learn(&from(GW_IP, GW_MAC));
        let record = b"HATOS1 kind=panic sev=fatal\nmsg=boom\n";
        let f = prepared(&net, record).unwrap();
        assert_eq!(f.len(), HEADERS + record.len());
        assert_eq!(&f[0..6], &GW_MAC);
        assert_eq!(&f[6..12], &LOCAL_MAC);
        assert_eq!(&f[26..30], &LOCAL_IP);
        assert_eq!(&f[30..34], &KUDZU_IP);
        assert_eq!(u16::from_be_bytes([f[34], f[35]]), SOURCE_PORT);
        assert_eq!(u16::from_be_bytes([f[36], f[37]]), 6600);
        assert_eq!(&f[42..], record);
    }

    #[test]
    fn target_traffic_beats_gateway() {
        let net = PanicNet::new();
        net.set_target(TARGET);
        net.set_link(LOCAL_MAC, LOCAL_IP, Some(GW_IP));
        net.learn(&from(GW_IP, GW_MAC));
        net.learn(&from(KUDZU_IP, KUDZU_MAC));
        assert_eq!(&prepared(&net, b"r").unwrap()[0..6], &KUDZU_MAC);
        // A new target forgets the old target's next hop.
        net.set_target(PanicTarget {
            ip: [10, 9, 9, 9],
            port: 1,
        });
        assert_eq!(net.next_hop(), Some(GW_MAC));
        // Setting the same target again keeps a learned next hop.
        net.set_target(TARGET);
        net.learn(&from(KUDZU_IP, KUDZU_MAC));
        net.set_target(TARGET);
        assert_eq!(net.next_hop(), Some(KUDZU_MAC));
    }

    #[test]
    fn dhcp_reply_just_before_lease_is_adopted() {
        // The DHCP ACK from the router arrives before the lease names it.
        let net = PanicNet::new();
        net.set_target(TARGET);
        net.learn(&from(GW_IP, GW_MAC));
        assert_eq!(net.next_hop(), None);
        net.set_link(LOCAL_MAC, LOCAL_IP, Some(GW_IP));
        assert_eq!(net.next_hop(), Some(GW_MAC));
    }

    #[test]
    fn renewal_keeps_same_gateway_and_forgets_changed_one() {
        let net = PanicNet::new();
        net.set_target(TARGET);
        net.set_link(LOCAL_MAC, LOCAL_IP, Some(GW_IP));
        net.learn(&from(GW_IP, GW_MAC));
        net.learn(&from([192, 168, 1, 7], [0x02, 0, 0, 0, 0, 7]));
        net.set_link(LOCAL_MAC, LOCAL_IP, Some(GW_IP));
        assert_eq!(net.next_hop(), Some(GW_MAC), "same gateway on renewal");
        net.set_link(LOCAL_MAC, LOCAL_IP, Some([192, 168, 1, 254]));
        assert_eq!(net.next_hop(), None, "gateway changed");
        net.set_link(LOCAL_MAC, LOCAL_IP, None);
        assert_eq!(net.next_hop(), None);
    }

    #[test]
    fn clear_link_forgets_lease_and_next_hops() {
        let net = PanicNet::new();
        net.set_target(TARGET);
        net.set_link(LOCAL_MAC, LOCAL_IP, Some(GW_IP));
        net.learn(&from(GW_IP, GW_MAC));
        net.learn(&from(KUDZU_IP, KUDZU_MAC));
        net.clear_link();
        assert_eq!(net.next_hop(), None);
        assert_eq!(prepared(&net, b"r"), None);
        assert_eq!(net.target(), Some(TARGET));
    }

    #[test]
    fn clear_target_stops_the_datagram_and_forgets_its_next_hop() {
        let net = PanicNet::new();
        net.set_target(TARGET);
        net.set_link(LOCAL_MAC, LOCAL_IP, Some(GW_IP));
        net.learn(&from(KUDZU_IP, KUDZU_MAC));
        assert!(prepared(&net, b"r").is_some());
        net.clear_target();
        assert_eq!(net.target(), None);
        assert_eq!(prepared(&net, b"r"), None);
        // The target's own MAC is gone; only the gateway's could be used.
        net.set_target(TARGET);
        assert_eq!(net.next_hop(), None);
    }

    #[test]
    fn ignores_unusable_senders_and_non_ip_frames() {
        let net = PanicNet::new();
        net.set_target(TARGET);
        net.set_link(LOCAL_MAC, LOCAL_IP, Some(GW_IP));
        net.learn(&from(GW_IP, [0x01, 0, 0x5e, 0, 0, 1])); // multicast source
        net.learn(&from(GW_IP, [0; 6]));
        net.learn(&from([0; 4], GW_MAC));
        net.learn(&from([255; 4], GW_MAC));
        net.learn(&[0u8; 20]);
        assert_eq!(net.next_hop(), None);
    }

    #[test]
    fn oversized_record_is_not_sent() {
        let net = PanicNet::new();
        net.set_target(TARGET);
        net.set_link(LOCAL_MAC, LOCAL_IP, Some(GW_IP));
        net.learn(&from(GW_IP, GW_MAC));
        assert!(prepared(&net, &vec![b'x'; MAX_PAYLOAD]).is_some());
        assert_eq!(prepared(&net, &vec![b'x'; MAX_PAYLOAD + 1]), None);
        let mut small = [0u8; 10];
        assert_eq!(prepare_panic_datagram(&net, b"r", &mut small), None);
    }
}
