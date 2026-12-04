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

#[cfg(test)]
mod tests {
    use super::*;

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
}
