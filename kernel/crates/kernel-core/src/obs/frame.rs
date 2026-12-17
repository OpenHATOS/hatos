//! One Ethernet + IPv4 + UDP frame for the panic datagram.
//!
//! The panic path cannot use the network stack, so it writes the whole frame
//! itself into a preallocated buffer. Nothing here allocates. The UDP checksum
//! is zero, which IPv4 permits ("no checksum"); the IPv4 header checksum is
//! always correct.

/// Largest Ethernet frame (without FCS) that the panic transmitters send.
pub const MAX_FRAME: usize = 1514;
/// Ethernet (14) + IPv4 (20) + UDP (8) header bytes.
pub const HEADERS: usize = 14 + 20 + 8;
/// Largest UDP payload in one [`MAX_FRAME`] frame.
pub const MAX_PAYLOAD: usize = MAX_FRAME - HEADERS;

/// Why [`build_udp_frame`] wrote nothing.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FrameError {
    /// The frame would be longer than [`MAX_FRAME`] bytes.
    TooLarge,
    /// `out` is shorter than the frame.
    BufferTooSmall,
}

/// Write an Ethernet II / IPv4 / UDP frame carrying `payload` into `out`.
///
/// Returns the frame length. The IPv4 header has no options, TTL 64, the
/// don't-fragment bit, identification 0 and a valid header checksum; the UDP
/// checksum is 0. On error `out` is unchanged.
///
/// # Errors
///
/// [`FrameError::TooLarge`] if `payload` is longer than [`MAX_PAYLOAD`],
/// [`FrameError::BufferTooSmall`] if the frame does not fit in `out`.
#[expect(
    clippy::too_many_arguments,
    reason = "each header field is a separate value the caller already has"
)]
pub fn build_udp_frame(
    out: &mut [u8],
    src_mac: [u8; 6],
    dst_mac: [u8; 6],
    src_ip: [u8; 4],
    dst_ip: [u8; 4],
    src_port: u16,
    dst_port: u16,
    payload: &[u8],
) -> Result<usize, FrameError> {
    if payload.len() > MAX_PAYLOAD {
        return Err(FrameError::TooLarge);
    }
    let len = HEADERS + payload.len();
    let Some(f) = out.get_mut(..len) else {
        return Err(FrameError::BufferTooSmall);
    };
    #[expect(
        clippy::cast_possible_truncation,
        reason = "both lengths are at most MAX_FRAME, so they fit in 16 bits"
    )]
    let (ip_len, udp_len) = ((len - 14) as u16, (len - 34) as u16);

    f[0..6].copy_from_slice(&dst_mac);
    f[6..12].copy_from_slice(&src_mac);
    f[12..14].copy_from_slice(&[0x08, 0x00]);

    let ip = &mut f[14..34];
    ip[0] = 0x45;
    ip[1] = 0;
    ip[2..4].copy_from_slice(&ip_len.to_be_bytes());
    ip[4..6].copy_from_slice(&[0, 0]);
    ip[6..8].copy_from_slice(&[0x40, 0x00]);
    ip[8] = 64;
    ip[9] = 17;
    ip[10..12].copy_from_slice(&[0, 0]);
    ip[12..16].copy_from_slice(&src_ip);
    ip[16..20].copy_from_slice(&dst_ip);
    let sum = ipv4_checksum(ip);
    ip[10..12].copy_from_slice(&sum.to_be_bytes());

    let udp = &mut f[34..42];
    udp[0..2].copy_from_slice(&src_port.to_be_bytes());
    udp[2..4].copy_from_slice(&dst_port.to_be_bytes());
    udp[4..6].copy_from_slice(&udp_len.to_be_bytes());
    udp[6..8].copy_from_slice(&[0, 0]);
    f[42..].copy_from_slice(payload);
    Ok(len)
}

/// The IPv4 address and Ethernet source of a received frame, if it is an
/// IPv4 packet or an Ethernet/IPv4 ARP message (the ARP sender fields).
///
/// The panic path uses this to learn next-hop MAC addresses from traffic the
/// network stack already receives, since `smoltcp` keeps its neighbour cache
/// private. For an IPv4 packet the Ethernet source is the last hop, which is
/// the right next hop for replies to that address.
#[must_use]
pub fn sender(frame: &[u8]) -> Option<([u8; 4], [u8; 6])> {
    let ethertype = u16::from_be_bytes([*frame.get(12)?, *frame.get(13)?]);
    let (ip, mac) = match ethertype {
        0x0800 if frame.get(14)? >> 4 == 4 => (frame.get(26..30)?, frame.get(6..12)?),
        0x0806 if frame.get(14..20)? == [0, 1, 0x08, 0x00, 6, 4] => {
            (frame.get(28..32)?, frame.get(22..28)?)
        }
        _ => return None,
    };
    Some((ip.try_into().ok()?, mac.try_into().ok()?))
}

/// RFC 791 header checksum over a 20-byte header whose checksum field is 0.
fn ipv4_checksum(header: &[u8]) -> u16 {
    let mut sum: u32 = header
        .as_chunks::<2>()
        .0
        .iter()
        .map(|w| u32::from(u16::from_be_bytes(*w)))
        .sum();
    while sum > 0xffff {
        sum = (sum & 0xffff) + (sum >> 16);
    }
    #[expect(
        clippy::cast_possible_truncation,
        reason = "the fold above leaves at most 16 bits"
    )]
    let folded = sum as u16;
    !folded
}

#[cfg(test)]
mod tests {
    use super::*;

    const SRC_MAC: [u8; 6] = [0x52, 0x54, 0x00, 0x12, 0x34, 0x56];
    const DST_MAC: [u8; 6] = [0x52, 0x55, 0x0a, 0x00, 0x02, 0x02];
    const SRC_IP: [u8; 4] = [10, 0, 2, 15];
    const DST_IP: [u8; 4] = [10, 0, 2, 2];

    /// One's-complement sum of big-endian 16-bit words.
    fn ones_sum(bytes: &[u8]) -> u16 {
        let mut sum: u32 = bytes
            .chunks(2)
            .map(|w| u32::from(u16::from_be_bytes([w[0], *w.get(1).unwrap_or(&0)])))
            .sum();
        while sum > 0xffff {
            sum = (sum & 0xffff) + (sum >> 16);
        }
        u16::try_from(sum).unwrap()
    }

    fn frame(payload: &[u8]) -> Vec<u8> {
        let mut out = vec![0u8; MAX_FRAME];
        let n = build_udp_frame(
            &mut out, SRC_MAC, DST_MAC, SRC_IP, DST_IP, 40000, 6600, payload,
        )
        .unwrap();
        out.truncate(n);
        out
    }

    #[test]
    fn udp_frame_has_valid_ip_checksum() {
        for payload in [&b""[..], b"x", b"HATOS1 kind=panic sev=fatal\nmsg=odd"] {
            let f = frame(payload);
            let ip = &f[14..34];
            // A correct header sums to 0xffff including its own checksum.
            assert_eq!(ones_sum(ip), 0xffff, "payload {payload:?}");
            assert_ne!(&ip[10..12], &[0, 0]);
        }
    }

    #[test]
    fn udp_frame_fields_roundtrip() {
        let payload = b"HATOS1 kind=panic sev=fatal cpu=0\nmsg=boom\n";
        let f = frame(payload);
        assert_eq!(f.len(), HEADERS + payload.len());
        // Ethernet: destination, source, IPv4 ethertype.
        assert_eq!(&f[0..6], &DST_MAC);
        assert_eq!(&f[6..12], &SRC_MAC);
        assert_eq!(&f[12..14], &[0x08, 0x00]);
        // IPv4: version 4, IHL 5, total length, DF, TTL 64, protocol UDP.
        let ip = &f[14..34];
        assert_eq!(ip[0], 0x45);
        let total = u16::from_be_bytes([ip[2], ip[3]]) as usize;
        assert_eq!(total, 20 + 8 + payload.len());
        assert_eq!(&ip[6..8], &[0x40, 0x00]);
        assert_eq!(ip[8], 64);
        assert_eq!(ip[9], 17);
        assert_eq!(&ip[12..16], &SRC_IP);
        assert_eq!(&ip[16..20], &DST_IP);
        // UDP: ports, length, zero checksum, payload.
        let udp = &f[34..42];
        assert_eq!(u16::from_be_bytes([udp[0], udp[1]]), 40000);
        assert_eq!(u16::from_be_bytes([udp[2], udp[3]]), 6600);
        assert_eq!(
            u16::from_be_bytes([udp[4], udp[5]]) as usize,
            8 + payload.len()
        );
        assert_eq!(&udp[6..8], &[0, 0]);
        assert_eq!(&f[42..], payload);
    }

    #[test]
    fn too_large_payload_errors() {
        let mut out = vec![0xAAu8; MAX_FRAME + 64];
        let big = vec![b'x'; MAX_PAYLOAD + 1];
        assert_eq!(
            build_udp_frame(&mut out, SRC_MAC, DST_MAC, SRC_IP, DST_IP, 1, 2, &big),
            Err(FrameError::TooLarge)
        );
        assert!(out.iter().all(|&b| b == 0xAA), "out changed on error");
        // Exactly the largest payload fits.
        let max = vec![b'y'; MAX_PAYLOAD];
        assert_eq!(
            build_udp_frame(&mut out, SRC_MAC, DST_MAC, SRC_IP, DST_IP, 1, 2, &max),
            Ok(MAX_FRAME)
        );
    }

    #[test]
    fn short_buffer_errors() {
        let mut out = [0x55u8; HEADERS + 3];
        assert_eq!(
            build_udp_frame(&mut out, SRC_MAC, DST_MAC, SRC_IP, DST_IP, 1, 2, b"four"),
            Err(FrameError::BufferTooSmall)
        );
        assert!(out.iter().all(|&b| b == 0x55));
        assert_eq!(
            build_udp_frame(&mut out, SRC_MAC, DST_MAC, SRC_IP, DST_IP, 1, 2, b"abc"),
            Ok(HEADERS + 3)
        );
    }

    #[test]
    fn sender_reads_ipv4_and_arp() {
        let f = frame(b"hi");
        assert_eq!(sender(&f), Some((SRC_IP, SRC_MAC)));
        // ARP reply from 10.0.2.2 at DST_MAC.
        let mut arp = vec![0u8; 42];
        arp[0..6].copy_from_slice(&SRC_MAC);
        arp[6..12].copy_from_slice(&DST_MAC);
        arp[12..14].copy_from_slice(&[0x08, 0x06]);
        arp[14..22].copy_from_slice(&[0, 1, 0x08, 0x00, 6, 4, 0, 2]);
        arp[22..28].copy_from_slice(&DST_MAC);
        arp[28..32].copy_from_slice(&DST_IP);
        assert_eq!(sender(&arp), Some((DST_IP, DST_MAC)));
        // Truncated, non-IPv4 ARP, IPv6, and IPv4 with a bad version.
        assert_eq!(sender(&arp[..31]), None);
        arp[16] = 0x86;
        assert_eq!(sender(&arp), None);
        let mut v6 = f.clone();
        v6[12..14].copy_from_slice(&[0x86, 0xdd]);
        assert_eq!(sender(&v6), None);
        let mut bad = f;
        bad[14] = 0x65;
        assert_eq!(sender(&bad), None);
        assert_eq!(sender(&[]), None);
    }
}
