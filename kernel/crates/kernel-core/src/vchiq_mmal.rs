//! Hardware-independent `VideoCore` IV `VCHIQ` and `MMAL` wire-protocol helpers and
//! H.264 Annex-B access-unit framing utilities.
//!
//! Shared by `hatos-kernel`'s `vchiq` and `mmal` drivers and verified on the host by unit tests.

/// VCHIQ shared-memory slot size in bytes (4 KiB).
pub const VCHIQ_SLOT_SIZE: usize = 4096;
/// Bitmask for byte offset inside a 4 KiB VCHIQ slot.
pub const VCHIQ_SLOT_MASK: usize = VCHIQ_SLOT_SIZE - 1;
/// Size of `vchiq_header` (`msgid: i32`, `size: u32`) in bytes.
pub const VCHIQ_HEADER_SIZE: usize = 8;

/// Construct a VCHIQ big-endian `FourCC` (used in `VCHIQ_MSG_OPEN`, e.g. `"mmal"` = `0x6d6d_616c`).
#[must_use]
pub const fn vchiq_fourcc(a: u8, b: u8, c: u8, d: u8) -> i32 {
    i32::from_be_bytes([a, b, c, d])
}

/// Construct an MMAL little-endian `FourCC` (used in `mmal_msg_header.magic`, encodings, events).
#[must_use]
pub const fn mmal_fourcc(a: u8, b: u8, c: u8, d: u8) -> u32 {
    u32::from_le_bytes([a, b, c, d])
}

/// Pack `(msg_type, srcport, dstport)` into a VCHIQ 32-bit `msgid`.
#[must_use]
pub const fn vchiq_make_msg(msg_type: i32, srcport: u16, dstport: u16) -> i32 {
    ((msg_type & 0xff) << 24) | ((srcport as i32 & 0xfff) << 12) | (dstport as i32 & 0xfff)
}

/// Extract the 8-bit message type from a VCHIQ `msgid`.
#[must_use]
pub const fn vchiq_msg_type(msgid: i32) -> i32 {
    (msgid >> 24) & 0xff
}

/// Extract the 12-bit source port from a VCHIQ `msgid`.
#[must_use]
#[expect(
    clippy::cast_sign_loss,
    reason = "Masked to 12 unsigned bits (0..=4095)"
)]
pub const fn vchiq_msg_srcport(msgid: i32) -> u16 {
    ((msgid >> 12) & 0xfff) as u16
}

/// Extract the 12-bit destination port from a VCHIQ `msgid`.
#[must_use]
#[expect(
    clippy::cast_sign_loss,
    reason = "Masked to 12 unsigned bits (0..=4095)"
)]
pub const fn vchiq_msg_dstport(msgid: i32) -> u16 {
    (msgid & 0xfff) as u16
}

/// Compute the 8-byte-aligned slot stride for a VCHIQ message with `payload_len` bytes.
#[must_use]
pub const fn vchiq_calc_stride(payload_len: usize) -> usize {
    let total = payload_len + VCHIQ_HEADER_SIZE;
    (total + VCHIQ_HEADER_SIZE - 1) & !(VCHIQ_HEADER_SIZE - 1)
}

/// Validate a VideoCore-provided TX slot in the configured ARM-owned range.
#[must_use]
pub fn vchiq_tx_slot(slot: i32) -> Option<usize> {
    let slot = usize::try_from(slot).ok()?;
    (34..=64).contains(&slot).then_some(slot)
}

/// Number of newly recycled slots, bounded by completed submitted slots.
#[must_use]
pub fn vchiq_tx_recycled(available: u32, submitted: u32, recycle: u32) -> Option<u32> {
    let outstanding = submitted.wrapping_add(31).wrapping_sub(available);
    let count = recycle.wrapping_sub(available);
    (outstanding <= 31 && count <= outstanding).then_some(count)
}

/// A single open reservation remains owned until its caller consumes it.
#[derive(Clone, Copy, Debug, Default)]
pub struct VchiqOpen {
    next: u64,
    pending: Option<PendingOpen>,
}
type PendingOpen = (u64, u16, Option<(u16, i16)>, bool);

impl VchiqOpen {
    #[must_use]
    pub const fn new() -> Self {
        Self {
            next: 0,
            pending: None,
        }
    }
    pub fn reserve(&mut self, port: u16) -> Option<u64> {
        if self.pending.is_some() {
            return None;
        }
        self.next = self.next.wrapping_add(1);
        self.pending = Some((self.next, port, None, false));
        Some(self.next)
    }
    /// Reserve the current local port and advance the cursor only on success.
    pub fn reserve_next(&mut self, cursor: &mut u16) -> Option<(u16, u64)> {
        self.reserve_next_free(cursor, |_| false)
    }

    /// Reserve the next non-busy local port starting at `cursor`, wrapping `u16::MAX -> 1`.
    pub fn reserve_next_free<F>(&mut self, cursor: &mut u16, mut is_busy: F) -> Option<(u16, u64)>
    where
        F: FnMut(u16) -> bool,
    {
        if self.pending.is_some() {
            return None;
        }
        let mut port = (*cursor).max(1);
        for _ in 0..u16::MAX {
            if !is_busy(port) {
                let token = self.reserve(port)?;
                *cursor = port.wrapping_add(1).max(1);
                return Some((port, token));
            }
            port = port.wrapping_add(1).max(1);
        }
        None
    }
    pub fn ack(&mut self, port: u16, remote: u16, version: i16) -> bool {
        if let Some((_, p, ack, closed)) = &mut self.pending
            && *p == port
            && ack.is_none()
            && !*closed
        {
            *ack = Some((remote, version));
            return true;
        }
        false
    }
    pub fn close(&mut self, port: u16) {
        if let Some((_, p, _, closed)) = &mut self.pending
            && *p == port
        {
            *closed = true;
        }
    }
    pub fn result(&self, token: u64) -> Option<Result<(u16, i16), ()>> {
        let (owner, _, ack, closed) = self.pending?;
        if owner != token {
            return None;
        }
        if closed { Some(Err(())) } else { ack.map(Ok) }
    }
    pub fn release(&mut self, token: u64) -> bool {
        if self.pending.is_some_and(|p| p.0 == token) {
            self.pending = None;
            true
        } else {
            false
        }
    }
}

/// Validate the RX slot and available header before dereferencing shared memory.
#[must_use]
pub fn vchiq_rx_header(slot: i32, pos: u32, producer: u32) -> Option<usize> {
    let slot = usize::try_from(slot).ok()?;
    let pending = producer.wrapping_sub(pos) as usize;
    let offset = pos as usize & VCHIQ_SLOT_MASK;
    if !(2..=32).contains(&slot)
        || !(VCHIQ_HEADER_SIZE..=31 * VCHIQ_SLOT_SIZE).contains(&pending)
        || !producer.is_multiple_of(8)
        || !offset.is_multiple_of(VCHIQ_HEADER_SIZE)
        || offset + VCHIQ_HEADER_SIZE > VCHIQ_SLOT_SIZE
    {
        return None;
    }
    Some(slot)
}

/// Validate a message length against its slot and published producer position.
#[must_use]
pub fn vchiq_rx_stride(pos: u32, producer: u32, payload: usize) -> Option<usize> {
    let stride = payload.checked_add(VCHIQ_HEADER_SIZE)?.checked_add(7)? & !7;
    let offset = pos as usize & VCHIQ_SLOT_MASK;
    if stride > VCHIQ_SLOT_SIZE - offset || stride > producer.wrapping_sub(pos) as usize {
        return None;
    }
    Some(stride)
}

/// Encode a contiguous `VCHIQ` pagelist address entry (`bus_page_addr | (num_pages - 1)`).
///
/// Returns `None` if `byte_len == 0`, `bus_addr` is not 4 KiB-aligned, or the span exceeds
/// the 4096-page (16 MiB) limit of a single contiguous pagelist entry.
#[must_use]
pub const fn encode_contiguous_pagelist_entry(bus_addr: u32, byte_len: usize) -> Option<u32> {
    if byte_len == 0 || (bus_addr & 0xfff) != 0 {
        return None;
    }
    let aligned_len = (byte_len + 3) & !3;
    let num_pages = aligned_len.div_ceil(VCHIQ_SLOT_SIZE);
    if num_pages == 0 || num_pages > 4096 {
        return None;
    }
    #[expect(
        clippy::cast_possible_truncation,
        reason = "num_pages is validated to be in 1..=4096"
    )]
    let extra = (num_pages - 1) as u32;
    Some((bus_addr & !0xfff) | extra)
}

/// Locate the next H.264 Annex-B start code (`00 00 01` or `00 00 00 01`) at or after `from`.
///
/// Returns `(start_offset, start_code_len)` where `start_code_len` is `3` or `4`.
#[must_use]
pub fn find_annexb_start_code(data: &[u8], from: usize) -> Option<(usize, usize)> {
    if from + 3 > data.len() {
        return None;
    }
    let mut i = from;
    while i + 3 <= data.len() {
        if data[i] == 0 && data[i + 1] == 0 {
            if data[i + 2] == 1 {
                return Some((i, 3));
            }
            if i + 4 <= data.len() && data[i + 2] == 0 && data[i + 3] == 1 {
                return Some((i, 4));
            }
        }
        i += 1;
    }
    None
}

/// Classify an H.264 NALU type byte (`nal_header & 0x1f`) as a VCL slice (`1..=5`).
#[must_use]
pub const fn is_h264_vcl_nal(nal_header: u8) -> bool {
    let nal_type = nal_header & 0x1f;
    nal_type >= 1 && nal_type <= 5
}

/// VCHIQ `"AUDS"` digital audio service `FourCC`.
pub const VC_AUDIO_SERVER_NAME: i32 = vchiq_fourcc(b'A', b'U', b'D', b'S');
/// `MMAL` CSI camera component name on `VideoCore` IV.
pub const MMAL_CAMERA_COMPONENT: &str = "ril.camera";
/// `MMAL` planar YUV 4:2:0 encoding (`I420`).
pub const MMAL_ENCODING_I420: u32 = mmal_fourcc(b'I', b'4', b'2', b'0');
/// `MMAL` JPEG still-capture encoding (`JPEG`).
pub const MMAL_ENCODING_JPEG: u32 = mmal_fourcc(b'J', b'P', b'E', b'G');
/// `MMAL_PARAMETER_CAMERA_NUM`.
pub const MMAL_PARAMETER_CAMERA_NUM: u32 = (1 << 16) + 27;
/// `MMAL_PARAMETER_CAPTURE`.
pub const MMAL_PARAMETER_CAPTURE: u32 = (1 << 16) + 1;

/// CSI camera output frame geometry and pixel format.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CameraFormat {
    pub width: u32,
    pub height: u32,
    pub encoding: u32,
}

impl CameraFormat {
    /// Expected uncompressed or worst-case encoded frame buffer byte capacity.
    #[must_use]
    pub const fn frame_byte_size(self) -> usize {
        let pixels = (self.width as usize).saturating_mul(self.height as usize);
        if self.encoding == MMAL_ENCODING_I420 {
            pixels.saturating_mul(3) / 2
        } else {
            pixels
        }
    }
}
/// VCHIQ `"AUDS"` protocol version.
pub const VC_AUDIO_VER: i16 = 2;
/// Fixed wire size of `struct vc_audio_msg` in bytes.
pub const VC_AUDIO_MSG_SIZE: usize = 40;
/// `VC_AUDIO_MSG_RESULT` message type.
pub const VC_AUDIO_MSG_RESULT: u32 = 0;
/// `VC_AUDIO_MSG_COMPLETE` message type.
pub const VC_AUDIO_MSG_COMPLETE: u32 = 1;
/// `VC_AUDIO_MSG_CONFIG` message type.
pub const VC_AUDIO_MSG_CONFIG: u32 = 2;
/// `VC_AUDIO_MSG_CONTROL` message type.
pub const VC_AUDIO_MSG_CONTROL: u32 = 3;
/// `VC_AUDIO_MSG_OPEN` message type.
pub const VC_AUDIO_MSG_OPEN: u32 = 4;
/// `VC_AUDIO_MSG_CLOSE` message type.
pub const VC_AUDIO_MSG_CLOSE: u32 = 5;
/// `VC_AUDIO_MSG_START` message type.
pub const VC_AUDIO_MSG_START: u32 = 6;
/// `VC_AUDIO_MSG_STOP` message type.
pub const VC_AUDIO_MSG_STOP: u32 = 7;
/// `VC_AUDIO_MSG_WRITE` message type.
pub const VC_AUDIO_MSG_WRITE: u32 = 8;
/// `VC_AUDIO_DEST_HDMI` output destination identifier.
pub const VC_AUDIO_DEST_HDMI: u32 = 2;

/// Encode a parameterless VCHIQ `"AUDS"` message (`OPEN`, `CLOSE`, `START`, `STOP`).
#[must_use]
pub fn encode_auds_simple(msg_type: u32) -> [u8; VC_AUDIO_MSG_SIZE] {
    let mut msg = [0u8; VC_AUDIO_MSG_SIZE];
    msg[0..4].copy_from_slice(&msg_type.to_le_bytes());
    msg
}

/// Encode a `VC_AUDIO_MSG_CONFIG` message (channels, sample rate, bits per sample).
#[must_use]
pub fn encode_auds_config(channels: u32, samplerate: u32, bps: u32) -> [u8; VC_AUDIO_MSG_SIZE] {
    let mut msg = encode_auds_simple(VC_AUDIO_MSG_CONFIG);
    msg[4..8].copy_from_slice(&channels.to_le_bytes());
    msg[8..12].copy_from_slice(&samplerate.to_le_bytes());
    msg[12..16].copy_from_slice(&bps.to_le_bytes());
    msg
}

/// Encode a `VC_AUDIO_MSG_CONTROL` message (volume and destination).
#[must_use]
pub fn encode_auds_control(volume: u32, dest: u32) -> [u8; VC_AUDIO_MSG_SIZE] {
    let mut msg = encode_auds_simple(VC_AUDIO_MSG_CONTROL);
    msg[4..8].copy_from_slice(&volume.to_le_bytes());
    msg[8..12].copy_from_slice(&dest.to_le_bytes());
    msg
}

/// Encode a `VC_AUDIO_MSG_WRITE` message for a `VCHIQ` bulk PCM transfer.
#[must_use]
pub fn encode_auds_write(count: u32, max_packet: u16, latency: u16) -> [u8; VC_AUDIO_MSG_SIZE] {
    let mut msg = encode_auds_simple(VC_AUDIO_MSG_WRITE);
    msg[4..8].copy_from_slice(&count.to_le_bytes());
    msg[20..22].copy_from_slice(&max_packet.to_le_bytes());
    msg[22..24].copy_from_slice(&latency.to_le_bytes());
    msg
}

/// Decode a `VideoCore` `"AUDS"` reply into `(msg_type, arg)`.
#[must_use]
pub fn parse_auds_reply(data: &[u8]) -> Option<(u32, i32)> {
    if data.len() < 8 {
        return None;
    }
    let msg_type = u32::from_le_bytes(data[0..4].try_into().ok()?);
    let arg = i32::from_le_bytes(data[4..8].try_into().ok()?);
    Some((msg_type, arg))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rx_bounds_reject_malformed_metadata() {
        assert_eq!(vchiq_rx_header(2, 0, 16), Some(2));
        for slot in [-1, 0, 1, 33, i32::MAX] {
            assert_eq!(vchiq_rx_header(slot, 0, 16), None);
        }
        assert_eq!(vchiq_rx_header(2, 0, 7), None);
        assert_eq!(vchiq_rx_header(2, 0, 17), None);
        assert_eq!(vchiq_rx_header(2, 1, 16), None);
        assert_eq!(vchiq_rx_header(2, 8, 0), None);
        assert_eq!(vchiq_rx_header(2, 0, 32 * 4096), None);
        assert_eq!(vchiq_rx_stride(0, 16, 8), Some(16));
        assert_eq!(vchiq_rx_stride(0, 8, 1), None);
        assert_eq!(vchiq_rx_stride(4088, 4104, 1), None);
        assert_eq!(vchiq_rx_stride(0, 4096, usize::MAX), None);
        assert_eq!(vchiq_rx_header(32, u32::MAX - 7, 8), Some(32));
        assert_eq!(vchiq_rx_stride(u32::MAX - 7, 0, 0), Some(8));
    }

    #[test]
    fn tx_metadata_and_open_ownership() {
        assert_eq!(vchiq_tx_slot(34), Some(34));
        assert_eq!(vchiq_tx_slot(64), Some(64));
        for slot in [-1, 33, 65] {
            assert_eq!(vchiq_tx_slot(slot), None);
        }
        assert_eq!(vchiq_tx_recycled(31, 2, 33), Some(2));
        assert_eq!(vchiq_tx_recycled(31, 2, 34), None);
        assert_eq!(vchiq_tx_recycled(31, 2, 30), None);
        let mut open = VchiqOpen::new();
        let mut cursor = 1;
        let (port, a) = open.reserve_next(&mut cursor).unwrap();
        assert_eq!((port, cursor), (1, 2));
        assert_eq!(open.reserve_next(&mut cursor), None);
        assert_eq!(cursor, 2);
        assert!(open.ack(1, 2, 3));
        assert!(!open.ack(1, 4, 5));
        open.close(1);
        assert!(open.reserve(2).is_none());
        assert_eq!(open.result(a), Some(Err(())));
        assert!(!open.release(a.wrapping_add(1)));
        assert!(open.release(a));
        let b = open.reserve(2).unwrap();
        assert!(!open.release(a));
        assert!(open.ack(2, 9, 1));
        assert_eq!(open.result(b), Some(Ok((9, 1))));
    }

    #[test]
    fn fourcc_endianness_matches_vchiq_vs_mmal_abi() {
        // VCHIQ_MAKE_FOURCC('m','m','a','l') is big-endian; MMAL_FOURCC is little-endian.
        assert_eq!(vchiq_fourcc(b'V', b'C', b'H', b'I'), 0x5643_4849);
        assert_eq!(vchiq_fourcc(b'm', b'm', b'a', b'l'), 0x6d6d_616c);
        assert_eq!(mmal_fourcc(b'm', b'm', b'a', b'l'), 0x6c61_6d6d);
        assert_eq!(mmal_fourcc(b'H', b'2', b'6', b'4'), 0x3436_3248);
        assert_eq!(mmal_fourcc(b'O', b'P', b'Q', b'V'), 0x5651_504f);
        assert_eq!(mmal_fourcc(b'E', b'F', b'C', b'H'), 0x4843_4645);
    }

    #[test]
    fn msgid_round_trips_type_and_ports() {
        let id = vchiq_make_msg(5, 17, 0x3ab);
        assert_eq!(vchiq_msg_type(id), 5);
        assert_eq!(vchiq_msg_srcport(id), 17);
        assert_eq!(vchiq_msg_dstport(id), 0x3ab);

        let connect = vchiq_make_msg(1, 0, 0);
        assert_eq!(connect, 0x0100_0000);
        assert_eq!(vchiq_msg_type(connect), 1);
    }

    #[test]
    fn calc_stride_aligns_header_plus_payload_to_eight_bytes() {
        assert_eq!(vchiq_calc_stride(0), 8);
        assert_eq!(vchiq_calc_stride(1), 16);
        assert_eq!(vchiq_calc_stride(8), 16);
        assert_eq!(vchiq_calc_stride(12), 24);
        assert_eq!(vchiq_calc_stride(296), 304);
    }

    #[test]
    fn pagelist_entry_encodes_contiguous_bus_pages() {
        assert_eq!(encode_contiguous_pagelist_entry(0xc204_4000, 0), None);
        assert_eq!(encode_contiguous_pagelist_entry(0xc204_4010, 4096), None);
        assert_eq!(
            encode_contiguous_pagelist_entry(0xc204_4000, 1),
            Some(0xc204_4000)
        );
        assert_eq!(
            encode_contiguous_pagelist_entry(0xc204_4000, 4096),
            Some(0xc204_4000)
        );
        assert_eq!(
            encode_contiguous_pagelist_entry(0xc204_4000, 4097),
            Some(0xc204_4001)
        );
        assert_eq!(
            encode_contiguous_pagelist_entry(0xc204_4000, 131_072),
            Some(0xc204_4000 | 31)
        );
        assert_eq!(
            encode_contiguous_pagelist_entry(0xc204_4000, 16 * 1024 * 1024 + 4),
            None
        );
    }

    #[test]
    fn annexb_scanner_finds_three_and_four_byte_start_codes() {
        let stream = [
            0x00, 0x00, 0x00, 0x01, 0x67, 0x64, 0x1f, // SPS (nal_type=7)
            0x00, 0x00, 0x01, 0x68, 0xee, // PPS (nal_type=8)
            0x00, 0x00, 0x00, 0x01, 0x65, 0x88, // IDR slice (nal_type=5)
        ];
        assert_eq!(find_annexb_start_code(&stream, 0), Some((0, 4)));
        assert!(!is_h264_vcl_nal(stream[4]));
        assert_eq!(find_annexb_start_code(&stream, 4), Some((7, 3)));
        assert!(!is_h264_vcl_nal(stream[10]));
        assert_eq!(find_annexb_start_code(&stream, 10), Some((12, 4)));
        assert!(is_h264_vcl_nal(stream[16]));
        assert_eq!(find_annexb_start_code(&stream, 16), None);
    }

    #[test]
    fn auds_messages_encode_and_parse_reply() {
        assert_eq!(VC_AUDIO_SERVER_NAME, 0x4155_4453);

        let cfg = encode_auds_config(2, 48_000, 16);
        assert_eq!(cfg.len(), VC_AUDIO_MSG_SIZE);
        assert_eq!(
            u32::from_le_bytes(cfg[0..4].try_into().unwrap()),
            VC_AUDIO_MSG_CONFIG
        );
        assert_eq!(u32::from_le_bytes(cfg[4..8].try_into().unwrap()), 2);
        assert_eq!(u32::from_le_bytes(cfg[8..12].try_into().unwrap()), 48_000);
        assert_eq!(u32::from_le_bytes(cfg[12..16].try_into().unwrap()), 16);

        let ctl = encode_auds_control(0, VC_AUDIO_DEST_HDMI);
        assert_eq!(
            u32::from_le_bytes(ctl[0..4].try_into().unwrap()),
            VC_AUDIO_MSG_CONTROL
        );
        assert_eq!(u32::from_le_bytes(ctl[4..8].try_into().unwrap()), 0);
        assert_eq!(
            u32::from_le_bytes(ctl[8..12].try_into().unwrap()),
            VC_AUDIO_DEST_HDMI
        );

        let wr = encode_auds_write(4096, 4000, 100);
        assert_eq!(
            u32::from_le_bytes(wr[0..4].try_into().unwrap()),
            VC_AUDIO_MSG_WRITE
        );
        assert_eq!(u32::from_le_bytes(wr[4..8].try_into().unwrap()), 4096);
        assert_eq!(u16::from_le_bytes(wr[20..22].try_into().unwrap()), 4000);
        assert_eq!(u16::from_le_bytes(wr[22..24].try_into().unwrap()), 100);

        let mut reply = encode_auds_simple(VC_AUDIO_MSG_COMPLETE);
        reply[4..8].copy_from_slice(&(-128i32).to_le_bytes());
        assert_eq!(
            parse_auds_reply(&reply),
            Some((VC_AUDIO_MSG_COMPLETE, -128))
        );
        assert_eq!(parse_auds_reply(&reply[..4]), None);
    }

    #[test]
    fn camera_format_calculates_i420_and_jpeg_capacities() {
        let i420 = CameraFormat {
            width: 640,
            height: 480,
            encoding: MMAL_ENCODING_I420,
        };
        assert_eq!(i420.frame_byte_size(), 640 * 480 * 3 / 2);
        let jpeg = CameraFormat {
            width: 1920,
            height: 1080,
            encoding: MMAL_ENCODING_JPEG,
        };
        assert_eq!(jpeg.frame_byte_size(), 1920 * 1080);
    }
}

/// Decide whether an incoming message fits the bounded receive queue.
#[must_use]
pub fn vchiq_rx_admit(registered: bool, entries: usize, bytes: usize, payload: usize) -> bool {
    const MAX_ENTRIES: usize = 128;
    const MAX_BYTES: usize = 256 * 1024;
    registered
        && entries < MAX_ENTRIES
        && bytes.checked_add(payload).is_some_and(|n| n <= MAX_BYTES)
}

#[cfg(test)]
mod rx_budget_tests {
    use super::vchiq_rx_admit;
    #[test]
    fn enforces_port_entry_and_byte_limits() {
        assert!(vchiq_rx_admit(true, 127, 256 * 1024 - 4, 4));
        assert!(!vchiq_rx_admit(false, 0, 0, 1));
        assert!(!vchiq_rx_admit(true, 128, 0, 0));
        assert!(!vchiq_rx_admit(true, 0, 256 * 1024, 1));
        assert!(!vchiq_rx_admit(true, 0, usize::MAX, 1));
    }

    #[test]
    fn open_tracker_skips_busy_ports_and_wraps_without_zero() {
        let mut tracker = super::VchiqOpen::new();
        let mut cursor = u16::MAX - 1;
        let (p1, t1) = tracker
            .reserve_next_free(&mut cursor, |p| p == u16::MAX - 1)
            .expect("first free port");
        assert_eq!(p1, u16::MAX);
        assert_eq!(cursor, 1);
        assert!(tracker.release(t1));

        let (p2, t2) = tracker
            .reserve_next_free(&mut cursor, |p| p == 1)
            .expect("second free port");
        assert_eq!(p2, 2);
        assert_eq!(cursor, 3);
        assert!(tracker.release(t2));

        assert!(tracker.reserve_next_free(&mut cursor, |_| true).is_none());
    }
}
