//! Hardware-independent USB Mass Storage (BBB/SCSI), USB Audio (UAC1), and Non-Boot HID helpers.

use crate::hid::{InputEvent, ev_code, ev_type};

/// USB Mass Storage Bulk-Only Transport Command Block Wrapper signature (`"USBC"`).
pub const CBW_SIGNATURE: u32 = 0x4342_5355;
/// USB Mass Storage Bulk-Only Transport Command Status Wrapper signature (`"USBS"`).
pub const CSW_SIGNATURE: u32 = 0x5342_5355;
/// USB Audio Class code (`bInterfaceClass`).
pub const USB_CLASS_AUDIO: u8 = 0x01;
/// USB `AudioStreaming` subclass (`bInterfaceSubClass`).
pub const USB_SUBCLASS_AUDIOSTREAMING: u8 = 0x02;

const BTN_GAMEPAD: u16 = 0x130;

/// Decoded USB Mass Storage Command Status Wrapper (13 bytes).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CswStatus {
    pub tag: u32,
    pub residue: u32,
    pub status: u8,
}

/// Discovered USB Audio Class 1.0 `AudioStreaming` Isochronous OUT alternate setting.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct UacStreamInfo {
    pub iface: u8,
    pub alt: u8,
    pub ep_out: u8,
    pub mps: u16,
}

/// Encode a 31-byte USB Mass Storage Bulk-Only Transport Command Block Wrapper (`CBW`).
#[must_use]
pub fn encode_cbw(tag: u32, transfer_len: u32, dir_in: bool, lun: u8, cdb: &[u8]) -> [u8; 31] {
    let mut cbw = [0u8; 31];
    cbw[0..4].copy_from_slice(&CBW_SIGNATURE.to_le_bytes());
    cbw[4..8].copy_from_slice(&tag.to_le_bytes());
    cbw[8..12].copy_from_slice(&transfer_len.to_le_bytes());
    cbw[12] = if dir_in { 0x80 } else { 0x00 };
    cbw[13] = lun & 0x0f;
    let cb_len = cdb.len().clamp(1, 16);
    #[expect(
        clippy::cast_possible_truncation,
        reason = "cb_len is clamped to 1..=16"
    )]
    {
        cbw[14] = cb_len as u8;
    }
    let copy_len = cdb.len().min(16);
    cbw[15..15 + copy_len].copy_from_slice(&cdb[..copy_len]);
    cbw
}

/// Parse a 13-byte USB Mass Storage Command Status Wrapper (`CSW`).
#[must_use]
pub fn parse_csw(buf: &[u8]) -> Option<CswStatus> {
    if buf.len() < 13 {
        return None;
    }
    let sig = u32::from_le_bytes(buf[0..4].try_into().ok()?);
    if sig != CSW_SIGNATURE {
        return None;
    }
    Some(CswStatus {
        tag: u32::from_le_bytes(buf[4..8].try_into().ok()?),
        residue: u32::from_le_bytes(buf[8..12].try_into().ok()?),
        status: buf[12],
    })
}

/// Build a 6-byte SCSI `INQUIRY` CDB.
#[must_use]
pub const fn cdb_inquiry(alloc_len: u8) -> [u8; 6] {
    [0x12, 0x00, 0x00, 0x00, alloc_len, 0x00]
}

/// Build a 10-byte SCSI `READ CAPACITY (10)` CDB.
#[must_use]
pub const fn cdb_read_capacity_10() -> [u8; 10] {
    [0x25, 0, 0, 0, 0, 0, 0, 0, 0, 0]
}

/// Build a 10-byte SCSI `READ (10)` CDB for `blocks` starting at `lba`.
#[must_use]
pub fn cdb_read_10(lba: u32, blocks: u16) -> [u8; 10] {
    let mut cdb = [0u8; 10];
    cdb[0] = 0x28;
    cdb[2..6].copy_from_slice(&lba.to_be_bytes());
    cdb[7..9].copy_from_slice(&blocks.to_be_bytes());
    cdb
}

/// Build a 10-byte SCSI `WRITE (10)` CDB for `blocks` starting at `lba`.
#[must_use]
pub fn cdb_write_10(lba: u32, blocks: u16) -> [u8; 10] {
    let mut cdb = [0u8; 10];
    cdb[0] = 0x2a;
    cdb[2..6].copy_from_slice(&lba.to_be_bytes());
    cdb[7..9].copy_from_slice(&blocks.to_be_bytes());
    cdb
}

/// Parse an 8-byte SCSI `READ CAPACITY (10)` reply into `(block_count, block_size)`.
#[must_use]
pub fn parse_read_capacity_10(data: &[u8]) -> Option<(u32, u32)> {
    if data.len() < 8 {
        return None;
    }
    let last_lba = u32::from_be_bytes(data[0..4].try_into().ok()?);
    let block_size = u32::from_be_bytes(data[4..8].try_into().ok()?);
    if block_size == 0 {
        return None;
    }
    Some((last_lba.saturating_add(1), block_size))
}

/// Scan a USB Configuration Descriptor hierarchy for a UAC1 `AudioStreaming` OUT endpoint.
#[must_use]
pub fn parse_uac1_config(cfg_desc: &[u8]) -> Option<UacStreamInfo> {
    let mut cur_stream: Option<(u8, u8)> = None;
    let mut i = 0usize;
    while i + 2 <= cfg_desc.len() {
        let len = usize::from(cfg_desc[i]);
        let dtype = cfg_desc[i + 1];
        if len < 2 || i + len > cfg_desc.len() {
            break;
        }
        if dtype == 4 && len >= 9 {
            let iface = cfg_desc[i + 2];
            let alt = cfg_desc[i + 3];
            let class = cfg_desc[i + 5];
            let sub = cfg_desc[i + 6];
            if class == USB_CLASS_AUDIO && sub == USB_SUBCLASS_AUDIOSTREAMING && alt > 0 {
                cur_stream = Some((iface, alt));
            } else {
                cur_stream = None;
            }
        } else if dtype == 5
            && len >= 7
            && let Some((iface, alt)) = cur_stream
        {
            let ep_addr = cfg_desc[i + 2];
            let attrs = cfg_desc[i + 3] & 0x03;
            let mps = u16::from_le_bytes([cfg_desc[i + 4], cfg_desc[i + 5]]) & 0x7ff;
            if (ep_addr & 0x80) == 0 && attrs == 1 && mps > 0 {
                return Some(UacStreamInfo {
                    iface,
                    alt,
                    ep_out: ep_addr & 0x0f,
                    mps,
                });
            }
        }
        i += len;
    }
    None
}

// ---------------------------------------------------------------------------
// Isochronous scheduling for UAC1 streaming (issue #390, T066).
//
// Pure arithmetic shared by the DWC2 and xHCI transports: the service interval
// from bInterval, the samples per packet for a sample rate, the bytes per packet
// for a frame layout, the wMaxPacketSize bound, and the choice of an
// AudioStreaming alternate setting for a requested format.
// ---------------------------------------------------------------------------

/// Bus speed as far as isochronous scheduling is concerned (low speed has none).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IsoSpeed {
    /// 12 Mb/s: the schedule runs in 1 ms frames.
    Full,
    /// 480 Mb/s: the schedule runs in 125 µs microframes.
    High,
}

/// Largest sample rate that the 3-byte UAC1 `tSamFreq` field can carry.
pub const UAC1_MAX_SAMPLE_RATE: u32 = 0x00ff_ffff;

/// Typed refusals from the isochronous scheduling helpers.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IsoError {
    /// bInterval is outside the 1..=16 exponent range for an isochronous endpoint.
    IntervalOutOfRange { b_interval: u8 },
    /// Sample rate is zero or does not fit the 24-bit UAC1 field.
    RateOutOfRange { rate: u32 },
    /// Channel count is zero.
    ZeroChannels,
    /// Subframe size is outside 1..=4 bytes (UAC1 Type I).
    SubframeOutOfRange { bytes: u8 },
    /// A packet is larger than the endpoint's wMaxPacketSize.
    ExceedsMaxPacket { bytes: usize, max: u16 },
    /// No `AudioStreaming` alternate setting carries the requested format with an
    /// isochronous OUT endpoint large enough for it.
    NoMatchingAlternate,
}

impl IsoSpeed {
    /// Scheduling ticks per second: 1000 full-speed frames or 8000 microframes.
    #[must_use]
    pub fn ticks_per_sec(self) -> u32 {
        match self {
            Self::Full => 1_000,
            Self::High => 8_000,
        }
    }
}

/// Service interval in scheduling ticks: `2^(bInterval - 1)` for bInterval 1..=16.
///
/// # Errors
/// Returns [`IsoError::IntervalOutOfRange`] for any other bInterval.
pub fn service_interval_ticks(speed: IsoSpeed, b_interval: u8) -> Result<u32, IsoError> {
    // Both speeds use the same exponent; only the length of a tick differs.
    let _ = speed;
    if !(1..=16).contains(&b_interval) {
        return Err(IsoError::IntervalOutOfRange { b_interval });
    }
    Ok(1u32 << (b_interval - 1))
}

/// Service interval in microseconds (1000 µs per full-speed frame, 125 µs per microframe).
///
/// # Errors
/// Returns [`IsoError::IntervalOutOfRange`] for a bInterval outside 1..=16.
pub fn service_interval_us(speed: IsoSpeed, b_interval: u8) -> Result<u32, IsoError> {
    let ticks = service_interval_ticks(speed, b_interval)?;
    // One tick is 1000 µs (full speed) or 125 µs (high speed). At most 2^15 ticks,
    // so the product fits in u32.
    Ok(ticks * (1_000_000 / speed.ticks_per_sec()))
}

/// Exact sample schedule for one isochronous OUT endpoint.
///
/// Each call to [`IsoCadence::next_samples`] returns the number of sample frames
/// for the next service interval. A fractional accumulator carries the remainder,
/// so the running total after `n` packets is exactly `n * rate * interval / ticks`
/// (rounded down), with no drift.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IsoCadence {
    rate: u32,
    ticks_per_sec: u32,
    interval_ticks: u32,
    remainder: u64,
}

impl IsoCadence {
    /// Schedule `rate` sample frames per second on an endpoint with `b_interval`.
    ///
    /// # Errors
    /// Returns [`IsoError::RateOutOfRange`] for a zero or 24-bit-overflowing rate,
    /// or [`IsoError::IntervalOutOfRange`] for a bad bInterval.
    pub fn new(speed: IsoSpeed, b_interval: u8, rate: u32) -> Result<Self, IsoError> {
        if rate == 0 || rate > UAC1_MAX_SAMPLE_RATE {
            return Err(IsoError::RateOutOfRange { rate });
        }
        let interval_ticks = service_interval_ticks(speed, b_interval)?;
        Ok(Self {
            rate,
            ticks_per_sec: speed.ticks_per_sec(),
            interval_ticks,
            remainder: 0,
        })
    }

    /// Sample frames to send in the next service interval.
    pub fn next_samples(&mut self) -> u32 {
        // Bresenham-style accumulator: the carried remainder is always below
        // `ticks_per_sec`, so the running total equals floor(n * rate * interval / ticks).
        let total = self.remainder + u64::from(self.rate) * u64::from(self.interval_ticks);
        let tps = u64::from(self.ticks_per_sec);
        self.remainder = total % tps;
        // rate <= 2^24 and interval_ticks <= 2^15 keep the count far below u32::MAX.
        u32::try_from(total / tps).unwrap_or(u32::MAX)
    }

    /// Largest value [`IsoCadence::next_samples`] can return, for sizing wMaxPacketSize.
    #[must_use]
    pub fn max_samples(&self) -> u32 {
        let per_interval = u64::from(self.rate) * u64::from(self.interval_ticks);
        let tps = u64::from(self.ticks_per_sec);
        u32::try_from(per_interval.div_ceil(tps)).unwrap_or(u32::MAX)
    }
}

/// PCM frame layout of a UAC1 Type I format: channels and bytes per subslot.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PcmFrameLayout {
    pub channels: u8,
    pub subframe_bytes: u8,
}

impl PcmFrameLayout {
    /// Validate a layout.
    ///
    /// # Errors
    /// Returns [`IsoError::ZeroChannels`] or [`IsoError::SubframeOutOfRange`].
    pub fn new(channels: u8, subframe_bytes: u8) -> Result<Self, IsoError> {
        if channels == 0 {
            return Err(IsoError::ZeroChannels);
        }
        if !(1..=4).contains(&subframe_bytes) {
            return Err(IsoError::SubframeOutOfRange {
                bytes: subframe_bytes,
            });
        }
        Ok(Self {
            channels,
            subframe_bytes,
        })
    }

    /// Bytes in one sample frame (all channels).
    #[must_use]
    pub fn frame_bytes(self) -> usize {
        usize::from(self.channels) * usize::from(self.subframe_bytes)
    }
}

/// Bytes in a packet of `samples` sample frames.
#[must_use]
pub fn packet_bytes(samples: u32, layout: PcmFrameLayout) -> usize {
    usize::try_from(samples)
        .unwrap_or(usize::MAX)
        .saturating_mul(layout.frame_bytes())
}

/// Accept a packet only if it fits the endpoint's wMaxPacketSize.
///
/// # Errors
/// Returns [`IsoError::ExceedsMaxPacket`] when `bytes` is larger than `max_packet`.
pub fn check_packet_fits(bytes: usize, max_packet: u16) -> Result<usize, IsoError> {
    if bytes > usize::from(max_packet) {
        Err(IsoError::ExceedsMaxPacket {
            bytes,
            max: max_packet,
        })
    } else {
        Ok(bytes)
    }
}

/// wMaxPacketSize that covers the largest packet the cadence can produce.
///
/// # Errors
/// Propagates the errors of [`IsoCadence::new`].
pub fn required_max_packet(
    speed: IsoSpeed,
    b_interval: u8,
    layout: PcmFrameLayout,
    rate: u32,
) -> Result<usize, IsoError> {
    let cadence = IsoCadence::new(speed, b_interval, rate)?;
    Ok(packet_bytes(cadence.max_samples(), layout))
}

/// A requested PCM format for alternate setting selection.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct UacRequest {
    pub rate: u32,
    pub layout: PcmFrameLayout,
}

/// An `AudioStreaming` alternate setting chosen for a [`UacRequest`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct UacSelection {
    pub stream: UacStreamInfo,
    pub b_interval: u8,
}

/// Choose the first `AudioStreaming` alternate setting (alt > 0) whose Type I format
/// accepts `req` and whose isochronous OUT endpoint has a wMaxPacketSize that covers
/// the largest packet for `req`.
///
/// The class-specific format descriptor must precede the endpoint descriptor, as
/// UAC1 lays them out. Malformed or truncated descriptors are skipped, never panicked on.
///
/// # Errors
/// Returns [`IsoError::NoMatchingAlternate`] when no alternate setting qualifies.
pub fn select_uac1_alt(
    cfg_desc: &[u8],
    speed: IsoSpeed,
    req: UacRequest,
) -> Result<UacSelection, IsoError> {
    const DESC_INTERFACE: u8 = 4;
    const DESC_ENDPOINT: u8 = 5;
    const DESC_CS_INTERFACE: u8 = 0x24;
    const AS_FORMAT_TYPE: u8 = 0x02;

    // (interface, alt, whether its Type I format accepts the request)
    let mut current: Option<(u8, u8, bool)> = None;
    for desc in cfg_descriptors(cfg_desc) {
        match desc[1] {
            DESC_INTERFACE => {
                current = None;
                if desc.len() >= 9
                    && desc[3] > 0
                    && desc[5] == USB_CLASS_AUDIO
                    && desc[6] == USB_SUBCLASS_AUDIOSTREAMING
                {
                    current = Some((desc[2], desc[3], false));
                }
            }
            DESC_CS_INTERFACE if desc.len() >= 4 && desc[2] == AS_FORMAT_TYPE => {
                if let Some((_, _, accepts)) = current.as_mut() {
                    *accepts = format_type_i_accepts(desc, req);
                }
            }
            DESC_ENDPOINT if desc.len() >= 7 => {
                let Some((iface, alt, true)) = current else {
                    continue;
                };
                let addr = desc[2];
                let attrs = desc[3] & 0x03;
                let mps = u16::from_le_bytes([desc[4], desc[5]]) & 0x7ff;
                let b_interval = desc[6];
                if addr & 0x80 != 0 || attrs != 1 || mps == 0 {
                    continue;
                }
                let Ok(need) = required_max_packet(speed, b_interval, req.layout, req.rate) else {
                    continue;
                };
                if check_packet_fits(need, mps).is_ok() {
                    return Ok(UacSelection {
                        stream: UacStreamInfo {
                            iface,
                            alt,
                            ep_out: addr & 0x0f,
                            mps,
                        },
                        b_interval,
                    });
                }
            }
            _ => {}
        }
    }
    Err(IsoError::NoMatchingAlternate)
}

/// Walk the descriptors of a configuration blob. Stops at the first malformed length.
fn cfg_descriptors(cfg: &[u8]) -> impl Iterator<Item = &[u8]> {
    let mut pos = 0usize;
    core::iter::from_fn(move || {
        let len = usize::from(*cfg.get(pos)?);
        if len < 2 || pos + len > cfg.len() {
            pos = cfg.len();
            return None;
        }
        let desc = &cfg[pos..pos + len];
        pos += len;
        Some(desc)
    })
}

/// Little-endian 24-bit value, as UAC1 stores `tSamFreq`.
fn le24(b: &[u8]) -> u32 {
    u32::from(b[0]) | (u32::from(b[1]) << 8) | (u32::from(b[2]) << 16)
}

/// Whether a UAC1 `FORMAT_TYPE` descriptor is Type I and accepts the request's
/// channel count, subslot size and sample rate. Bit resolution is not compared: the
/// subslot size fixes how samples are packed on the wire.
fn format_type_i_accepts(desc: &[u8], req: UacRequest) -> bool {
    // [len, 0x24, 0x02, bFormatType, bNrChannels, bSubframeSize, bBitResolution,
    //  bSamFreqType, tSamFreq...]
    if desc.len() < 8
        || desc[3] != 1
        || desc[4] != req.layout.channels
        || desc[5] != req.layout.subframe_bytes
    {
        return false;
    }
    let freq_type = desc[7];
    if freq_type == 0 {
        // Continuous range: tLowerSamFreq then tUpperSamFreq.
        if desc.len() < 14 {
            return false;
        }
        let lower = le24(&desc[8..11]);
        let upper = le24(&desc[11..14]);
        (lower..=upper).contains(&req.rate)
    } else {
        let n = usize::from(freq_type);
        if desc.len() < 8 + 3 * n {
            return false;
        }
        (0..n).any(|i| {
            let at = 8 + 3 * i;
            le24(&desc[at..at + 3]) == req.rate
        })
    }
}

/// Parsed field extracted from a non-boot USB HID report descriptor.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HidFieldKind {
    /// 8-bit or 16-bit absolute axis (e.g., `ABS_X` / `ABS_Y`).
    AbsAxis { code: u16, bit_len: u8 },
    /// Up to `count` 1-bit buttons mapped sequentially from `BTN_GAMEPAD`.
    Buttons { count: u8, base_code: u16 },
}

/// Single input field inside a HID report packet.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HidField {
    pub bit_offset: usize,
    pub kind: HidFieldKind,
}

/// Compact descriptor-driven decoder for non-boot HID gamepads / consumer devices.
#[derive(Debug, Clone)]
pub struct HidReportLayout {
    pub fields: [Option<HidField>; 4],
    prev_buttons: u32,
    prev_x: i32,
    prev_y: i32,
}

impl Default for HidReportLayout {
    fn default() -> Self {
        Self::default_gamepad()
    }
}

impl HidReportLayout {
    /// Default non-boot gamepad layout: byte 0 = `ABS_X`, byte 1 = `ABS_Y`, byte 2 = 8 buttons.
    #[must_use]
    pub const fn default_gamepad() -> Self {
        Self {
            fields: [
                Some(HidField {
                    bit_offset: 0,
                    kind: HidFieldKind::AbsAxis {
                        code: ev_code::ABS_X,
                        bit_len: 8,
                    },
                }),
                Some(HidField {
                    bit_offset: 8,
                    kind: HidFieldKind::AbsAxis {
                        code: ev_code::ABS_Y,
                        bit_len: 8,
                    },
                }),
                Some(HidField {
                    bit_offset: 16,
                    kind: HidFieldKind::Buttons {
                        count: 8,
                        base_code: BTN_GAMEPAD,
                    },
                }),
                None,
            ],
            prev_buttons: 0,
            prev_x: -1,
            prev_y: -1,
        }
    }

    /// Parse standard HID Report Descriptor short items (`Usage Page`, `Report Size`, `Report Count`, `Input`).
    #[must_use]
    pub fn from_report_descriptor(desc: &[u8]) -> Self {
        let mut usage_page: u32 = 0;
        let mut report_size: usize = 0;
        let mut report_count: usize = 0;
        let mut axis_seen = 0usize;
        let mut bit_cursor = 0usize;
        let mut fields = [None, None, None, None];
        let mut slot = 0usize;

        let mut i = 0usize;
        while i < desc.len() {
            let prefix = desc[i];
            if prefix == 0xfe {
                if i + 2 >= desc.len() {
                    break;
                }
                i += 3 + usize::from(desc[i + 1]);
                continue;
            }
            let size_code = prefix & 0x03;
            let len = if size_code == 3 {
                4
            } else {
                usize::from(size_code)
            };
            if i + 1 + len > desc.len() {
                break;
            }
            let mut val = 0u32;
            for b in 0..len {
                val |= u32::from(desc[i + 1 + b]) << (b * 8);
            }
            let tag = prefix & 0xfc;
            match tag {
                0x04 => usage_page = val,
                0x74 => report_size = val as usize,
                0x94 => report_count = val as usize,
                0x80 => {
                    let is_const = (val & 0x01) != 0;
                    if !is_const && report_size > 0 && report_count > 0 && slot < fields.len() {
                        if usage_page == 0x09 && report_size == 1 {
                            fields[slot] = Some(HidField {
                                bit_offset: bit_cursor,
                                kind: HidFieldKind::Buttons {
                                    #[expect(
                                        clippy::cast_possible_truncation,
                                        reason = "clamped to <= 16 buttons"
                                    )]
                                    count: report_count.min(16) as u8,
                                    base_code: BTN_GAMEPAD,
                                },
                            });
                            slot += 1;
                        } else if usage_page == 0x01 && report_size >= 8 {
                            for axis_i in 0..report_count {
                                if slot >= fields.len() {
                                    break;
                                }
                                let code = if axis_seen == 0 {
                                    ev_code::ABS_X
                                } else {
                                    ev_code::ABS_Y
                                };
                                axis_seen += 1;
                                fields[slot] = Some(HidField {
                                    bit_offset: bit_cursor + axis_i * report_size,
                                    kind: HidFieldKind::AbsAxis {
                                        code,
                                        #[expect(
                                            clippy::cast_possible_truncation,
                                            reason = "clamped to 16-bit axis width"
                                        )]
                                        bit_len: report_size.min(16) as u8,
                                    },
                                });
                                slot += 1;
                            }
                        }
                    }
                    bit_cursor += report_size * report_count;
                }
                _ => {}
            }
            i += 1 + len;
        }
        Self {
            fields,
            prev_buttons: 0,
            prev_x: -1,
            prev_y: -1,
        }
    }

    /// Decode a generic non-boot HID report into Linux `evdev` events, returning count emitted.
    pub fn decode_report(&mut self, report: &[u8], ts_ns: u64, out: &mut [InputEvent]) -> usize {
        let mut count = 0usize;
        let mut emit = |ev: InputEvent| {
            if count < out.len() {
                out[count] = ev;
                count += 1;
            }
        };

        let mut emitted_any = false;
        for field in self.fields.into_iter().flatten() {
            let byte_idx = field.bit_offset / 8;
            if byte_idx >= report.len() {
                continue;
            }
            match field.kind {
                HidFieldKind::AbsAxis { code, bit_len } => {
                    let val = if bit_len >= 16 && byte_idx + 1 < report.len() {
                        i32::from(u16::from_le_bytes([report[byte_idx], report[byte_idx + 1]]))
                    } else {
                        i32::from(report[byte_idx])
                    };
                    let prev = if code == ev_code::ABS_X {
                        &mut self.prev_x
                    } else {
                        &mut self.prev_y
                    };
                    if *prev != val {
                        *prev = val;
                        emit(InputEvent::new(ts_ns, ev_type::EV_ABS, code, val));
                        emitted_any = true;
                    }
                }
                HidFieldKind::Buttons {
                    count: btn_n,
                    base_code,
                } => {
                    let bits = u32::from(report[byte_idx]);
                    for idx in 0..btn_n {
                        let mask = 1u32 << idx;
                        let now_on = (bits & mask) != 0;
                        let was_on = (self.prev_buttons & mask) != 0;
                        if now_on != was_on {
                            emit(InputEvent::new(
                                ts_ns,
                                ev_type::EV_KEY,
                                base_code + u16::from(idx),
                                i32::from(now_on),
                            ));
                            emitted_any = true;
                        }
                    }
                    self.prev_buttons = bits;
                }
            }
        }
        if emitted_any {
            emit(InputEvent::new(
                ts_ns,
                ev_type::EV_SYN,
                ev_code::SYN_REPORT,
                0,
            ));
        }
        count
    }

    /// Release any currently held buttons (e.g. on USB disconnect) so buttons never stick.
    pub fn release_buttons(&mut self, ts_ns: u64, out: &mut [InputEvent]) -> usize {
        if self.prev_buttons == 0 {
            return 0;
        }
        let mut count = 0usize;
        let mut emit = |ev: InputEvent| {
            if count < out.len() {
                out[count] = ev;
                count += 1;
            }
        };
        let mut emitted_any = false;
        for field in self.fields.into_iter().flatten() {
            if let HidFieldKind::Buttons {
                count: btn_n,
                base_code,
            } = field.kind
            {
                for idx in 0..btn_n {
                    let mask = 1u32 << idx;
                    if (self.prev_buttons & mask) != 0 {
                        emit(InputEvent::new(
                            ts_ns,
                            ev_type::EV_KEY,
                            base_code + u16::from(idx),
                            0,
                        ));
                        emitted_any = true;
                    }
                }
            }
        }
        self.prev_buttons = 0;
        if emitted_any {
            emit(InputEvent::new(
                ts_ns,
                ev_type::EV_SYN,
                ev_code::SYN_REPORT,
                0,
            ));
        }
        count
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn encodes_cbw_parses_csw_and_read_capacity() {
        let cap_cdb = cdb_read_capacity_10();
        let cbw = encode_cbw(0x1234_5678, 8, true, 0, &cap_cdb);
        assert_eq!(&cbw[0..4], &CBW_SIGNATURE.to_le_bytes());
        assert_eq!(&cbw[4..8], &0x1234_5678u32.to_le_bytes());
        assert_eq!(cbw[12], 0x80);
        assert_eq!(cbw[14], 10);
        assert_eq!(cbw[15], 0x25);

        let mut csw = [0u8; 13];
        csw[0..4].copy_from_slice(&CSW_SIGNATURE.to_le_bytes());
        csw[4..8].copy_from_slice(&0x1234_5678u32.to_le_bytes());
        csw[8..12].copy_from_slice(&0u32.to_le_bytes());
        csw[12] = 0;
        assert_eq!(
            parse_csw(&csw),
            Some(CswStatus {
                tag: 0x1234_5678,
                residue: 0,
                status: 0,
            })
        );

        let cap_reply = [0x00, 0x0e, 0x7f, 0xff, 0x00, 0x00, 0x02, 0x00];
        assert_eq!(parse_read_capacity_10(&cap_reply), Some((0x000e_8000, 512)));
        assert_eq!(cdb_read_10(16, 4)[0], 0x28);
        assert_eq!(cdb_write_10(16, 4)[0], 0x2a);
    }

    #[test]
    fn parses_uac1_audiostreaming_descriptor() {
        let cfg = [
            9, 2, 34, 0, 2, 1, 0, 0x80, 50, // config
            9, 4, 0, 0, 0, 1, 1, 0, 0, // AudioControl iface 0
            9, 4, 1, 0, 0, 1, 2, 0, 0, // AudioStreaming alt 0
            9, 4, 1, 1, 1, 1, 2, 0, 0, // AudioStreaming alt 1
            7, 5, 0x03, 0x01, 0xc0, 0x00, 1, // Iso OUT ep=3, mps=192
        ];
        assert_eq!(
            parse_uac1_config(&cfg),
            Some(UacStreamInfo {
                iface: 1,
                alt: 1,
                ep_out: 3,
                mps: 192,
            })
        );
    }

    #[test]
    fn parses_generic_hid_descriptor_and_decodes_events() {
        #[rustfmt::skip]
        let desc = [
            0x05, 0x01,       // Usage Page (Generic Desktop)
            0x75, 0x08,       // Report Size (8)
            0x95, 0x02,       // Report Count (2)
            0x81, 0x02,       // Input (Data,Var,Abs) -> X, Y at bits 0, 8
            0x05, 0x09,       // Usage Page (Button)
            0x75, 0x01,       // Report Size (1)
            0x95, 0x04,       // Report Count (4)
            0x81, 0x02,       // Input (Data,Var,Abs) -> 4 buttons at bit 16
        ];
        let mut layout = HidReportLayout::from_report_descriptor(&desc);
        let mut evs = [InputEvent::default(); 8];
        let n = layout.decode_report(&[128, 64, 0b0010], 1_000_000, &mut evs);
        assert_eq!(n, 4); // ABS_X, ABS_Y, BTN_GAMEPAD+1, SYN_REPORT
        assert_eq!(evs[0].kind, ev_type::EV_ABS);
        assert_eq!(evs[0].code, ev_code::ABS_X);
        assert_eq!(evs[0].value, 128);
        assert_eq!(evs[2].kind, ev_type::EV_KEY);
        assert_eq!(evs[2].code, BTN_GAMEPAD + 1);
        assert_eq!(evs[2].value, 1);
        assert_eq!(evs[3].kind, ev_type::EV_SYN);
    }
}

#[cfg(test)]
mod iso_tests {
    use super::*;

    const STEREO_16: PcmFrameLayout = PcmFrameLayout {
        channels: 2,
        subframe_bytes: 2,
    };

    /// Config: one `AudioStreaming` interface 1 with alt 0 (zero bandwidth), alt 1
    /// (44100 and 48000 Hz, stereo 16-bit, mps 192), alt 2 (96000 Hz, stereo 16-bit,
    /// mps 384). Every endpoint is isochronous OUT at ep 3, bInterval 1.
    #[rustfmt::skip]
    const CFG_THREE_ALTS: &[u8] = &[
        9, 2, 0, 0, 2, 1, 0, 0x80, 50, // configuration
        9, 4, 1, 0, 0, 1, 2, 0, 0, // AudioStreaming iface 1 alt 0
        9, 4, 1, 1, 1, 1, 2, 0, 0, // AudioStreaming iface 1 alt 1
        7, 0x24, 1, 1, 0, 1, 0, // AS_GENERAL
        14, 0x24, 2, 1, 2, 2, 16, 2, 0x44, 0xac, 0x00, 0x80, 0xbb, 0x00, // Type I: 44100, 48000
        7, 5, 0x03, 0x01, 0xc0, 0x00, 1, // iso OUT ep 3, mps 192, bInterval 1
        9, 4, 1, 2, 1, 1, 2, 0, 0, // AudioStreaming iface 1 alt 2
        7, 0x24, 1, 1, 0, 1, 0, // AS_GENERAL
        11, 0x24, 2, 1, 2, 2, 16, 1, 0x00, 0x77, 0x01, // Type I: 96000
        7, 5, 0x03, 0x01, 0x80, 0x01, 1, // iso OUT ep 3, mps 384, bInterval 1
    ];

    /// Alt 1 is stereo 16-bit at 44100 and 48000 Hz with mps 176, which is too small
    /// for either rate (44100 needs 180 bytes per packet, 48000 needs 192).
    #[rustfmt::skip]
    const CFG_SMALL_MPS: &[u8] = &[
        9, 2, 0, 0, 2, 1, 0, 0x80, 50,
        9, 4, 1, 1, 1, 1, 2, 0, 0,
        7, 0x24, 1, 1, 0, 1, 0,
        14, 0x24, 2, 1, 2, 2, 16, 2, 0x44, 0xac, 0x00, 0x80, 0xbb, 0x00,
        7, 5, 0x03, 0x01, 0xb0, 0x00, 1, // mps 176
    ];

    /// Alt 1 is stereo 16-bit with a continuous rate range 8000..=48000 Hz.
    #[rustfmt::skip]
    const CFG_CONTINUOUS: &[u8] = &[
        9, 2, 0, 0, 2, 1, 0, 0x80, 50,
        9, 4, 1, 1, 1, 1, 2, 0, 0,
        7, 0x24, 1, 1, 0, 1, 0,
        14, 0x24, 2, 1, 2, 2, 16, 0, 0x40, 0x1f, 0x00, 0x80, 0xbb, 0x00,
        7, 5, 0x03, 0x01, 0xc0, 0x00, 1,
    ];

    /// The only alternate setting declares a Type II format, which is not accepted.
    #[rustfmt::skip]
    const CFG_TYPE_II: &[u8] = &[
        9, 2, 0, 0, 2, 1, 0, 0x80, 50,
        9, 4, 1, 1, 1, 1, 2, 0, 0,
        7, 0x24, 1, 1, 0, 1, 0,
        14, 0x24, 2, 2, 2, 2, 16, 2, 0x44, 0xac, 0x00, 0x80, 0xbb, 0x00,
        7, 5, 0x03, 0x01, 0xc0, 0x00, 1,
    ];

    fn request(rate: u32, channels: u8, subframe_bytes: u8) -> UacRequest {
        UacRequest {
            rate,
            layout: PcmFrameLayout {
                channels,
                subframe_bytes,
            },
        }
    }

    fn first_packets(cadence: &mut IsoCadence, n: usize) -> Vec<u32> {
        (0..n).map(|_| cadence.next_samples()).collect()
    }

    #[test]
    fn full_speed_service_interval_is_a_power_of_two_of_1ms_frames() {
        assert_eq!(service_interval_ticks(IsoSpeed::Full, 1), Ok(1));
        assert_eq!(service_interval_us(IsoSpeed::Full, 1), Ok(1_000));
        assert_eq!(service_interval_ticks(IsoSpeed::Full, 4), Ok(8));
        assert_eq!(service_interval_us(IsoSpeed::Full, 4), Ok(8_000));
        assert_eq!(service_interval_ticks(IsoSpeed::Full, 16), Ok(32_768));
    }

    #[test]
    fn high_speed_service_interval_is_a_power_of_two_of_125us_microframes() {
        assert_eq!(service_interval_ticks(IsoSpeed::High, 1), Ok(1));
        assert_eq!(service_interval_us(IsoSpeed::High, 1), Ok(125));
        assert_eq!(service_interval_ticks(IsoSpeed::High, 4), Ok(8));
        assert_eq!(service_interval_us(IsoSpeed::High, 4), Ok(1_000));
        assert_eq!(service_interval_us(IsoSpeed::High, 8), Ok(16_000));
    }

    #[test]
    fn b_interval_outside_one_to_sixteen_is_refused_on_both_speeds() {
        for speed in [IsoSpeed::Full, IsoSpeed::High] {
            for b in [0u8, 17, 255] {
                assert_eq!(
                    service_interval_ticks(speed, b),
                    Err(IsoError::IntervalOutOfRange { b_interval: b })
                );
                assert_eq!(
                    service_interval_us(speed, b),
                    Err(IsoError::IntervalOutOfRange { b_interval: b })
                );
            }
        }
    }

    #[test]
    fn ticks_per_second_are_frames_and_microframes() {
        assert_eq!(IsoSpeed::Full.ticks_per_sec(), 1_000);
        assert_eq!(IsoSpeed::High.ticks_per_sec(), 8_000);
    }

    #[test]
    fn full_speed_44100_is_44_or_45_samples_in_a_nine_to_one_pattern() {
        let mut cadence = IsoCadence::new(IsoSpeed::Full, 1, 44_100).unwrap();
        let got = first_packets(&mut cadence, 10);
        assert_eq!(got, [44, 44, 44, 44, 44, 44, 44, 44, 44, 45]);
        assert_eq!(got.iter().sum::<u32>(), 441);
    }

    #[test]
    fn full_speed_48000_and_96000_are_constant_per_frame() {
        let mut c48 = IsoCadence::new(IsoSpeed::Full, 1, 48_000).unwrap();
        assert!(first_packets(&mut c48, 1_000).iter().all(|&n| n == 48));
        let mut c96 = IsoCadence::new(IsoSpeed::Full, 1, 96_000).unwrap();
        assert!(first_packets(&mut c96, 1_000).iter().all(|&n| n == 96));
    }

    #[test]
    fn running_total_is_exact_for_every_packet_with_no_drift() {
        for speed in [IsoSpeed::Full, IsoSpeed::High] {
            for b in 1u8..=4 {
                for rate in [8_000u32, 22_050, 44_100, 48_000, 88_200, 96_000] {
                    let interval = u64::from(service_interval_ticks(speed, b).unwrap());
                    let tps = u64::from(speed.ticks_per_sec());
                    let mut cadence = IsoCadence::new(speed, b, rate).unwrap();
                    let mut total = 0u64;
                    for n in 1u64..=20_000 {
                        total += u64::from(cadence.next_samples());
                        assert_eq!(
                            total,
                            n * u64::from(rate) * interval / tps,
                            "speed {speed:?} bInterval {b} rate {rate} after {n} packets"
                        );
                    }
                }
            }
        }
    }

    #[test]
    fn high_speed_44100_microframes_are_five_or_six_and_sum_to_the_rate_per_second() {
        let mut cadence = IsoCadence::new(IsoSpeed::High, 1, 44_100).unwrap();
        let got = first_packets(&mut cadence, 8_000);
        assert!(got.iter().all(|&n| n == 5 || n == 6));
        assert_eq!(got.iter().map(|&n| u64::from(n)).sum::<u64>(), 44_100);
    }

    #[test]
    fn high_speed_one_millisecond_interval_gives_the_same_44_or_45_pattern() {
        // bInterval 4 on high speed is 8 microframes, which is 1 ms.
        let mut cadence = IsoCadence::new(IsoSpeed::High, 4, 44_100).unwrap();
        let got = first_packets(&mut cadence, 10);
        assert_eq!(got, [44, 44, 44, 44, 44, 44, 44, 44, 44, 45]);
    }

    #[test]
    fn max_samples_bounds_every_packet_and_is_the_ceiling_of_the_average() {
        let cases = [
            (IsoSpeed::Full, 1u8, 44_100u32, 45u32),
            (IsoSpeed::Full, 1, 48_000, 48),
            (IsoSpeed::Full, 1, 96_000, 96),
            (IsoSpeed::High, 1, 44_100, 6),
            (IsoSpeed::High, 4, 44_100, 45),
        ];
        for (speed, b, rate, max) in cases {
            let mut cadence = IsoCadence::new(speed, b, rate).unwrap();
            assert_eq!(cadence.max_samples(), max, "{speed:?} b{b} {rate}");
            assert!(first_packets(&mut cadence, 2_000).iter().all(|&n| n <= max));
        }
    }

    #[test]
    fn cadence_refuses_zero_and_24_bit_overflowing_rates() {
        assert_eq!(
            IsoCadence::new(IsoSpeed::Full, 1, 0),
            Err(IsoError::RateOutOfRange { rate: 0 })
        );
        assert_eq!(
            IsoCadence::new(IsoSpeed::Full, 1, UAC1_MAX_SAMPLE_RATE + 1),
            Err(IsoError::RateOutOfRange {
                rate: UAC1_MAX_SAMPLE_RATE + 1
            })
        );
        assert!(IsoCadence::new(IsoSpeed::Full, 1, UAC1_MAX_SAMPLE_RATE).is_ok());
        assert_eq!(
            IsoCadence::new(IsoSpeed::High, 0, 48_000),
            Err(IsoError::IntervalOutOfRange { b_interval: 0 })
        );
    }

    #[test]
    fn packet_bytes_follow_channels_and_subslot_size() {
        assert_eq!(packet_bytes(44, STEREO_16), 176);
        assert_eq!(packet_bytes(45, STEREO_16), 180);
        let mono_24_in_3 = PcmFrameLayout {
            channels: 1,
            subframe_bytes: 3,
        };
        assert_eq!(packet_bytes(48, mono_24_in_3), 144);
        let stereo_24_in_4 = PcmFrameLayout {
            channels: 2,
            subframe_bytes: 4,
        };
        assert_eq!(packet_bytes(96, stereo_24_in_4), 768);
    }

    #[test]
    fn frame_layout_refuses_zero_channels_and_bad_subslot_sizes() {
        assert_eq!(PcmFrameLayout::new(0, 2), Err(IsoError::ZeroChannels));
        assert_eq!(
            PcmFrameLayout::new(2, 0),
            Err(IsoError::SubframeOutOfRange { bytes: 0 })
        );
        assert_eq!(
            PcmFrameLayout::new(2, 5),
            Err(IsoError::SubframeOutOfRange { bytes: 5 })
        );
        assert_eq!(PcmFrameLayout::new(2, 4).unwrap().frame_bytes(), 8);
    }

    #[test]
    fn required_max_packet_covers_the_largest_packet_for_each_rate() {
        assert_eq!(
            required_max_packet(IsoSpeed::Full, 1, STEREO_16, 44_100),
            Ok(180)
        );
        assert_eq!(
            required_max_packet(IsoSpeed::Full, 1, STEREO_16, 48_000),
            Ok(192)
        );
        assert_eq!(
            required_max_packet(IsoSpeed::Full, 1, STEREO_16, 96_000),
            Ok(384)
        );
        assert_eq!(
            required_max_packet(IsoSpeed::High, 1, STEREO_16, 44_100),
            Ok(24)
        );
    }

    #[test]
    fn packet_larger_than_wmaxpacketsize_is_refused_with_a_typed_error() {
        assert_eq!(
            check_packet_fits(180, 176),
            Err(IsoError::ExceedsMaxPacket {
                bytes: 180,
                max: 176
            })
        );
        assert_eq!(check_packet_fits(176, 176), Ok(176));
        assert_eq!(check_packet_fits(0, 0), Ok(0));
    }

    #[test]
    fn alt_selection_picks_the_alternate_for_the_requested_rate() {
        assert_eq!(
            select_uac1_alt(CFG_THREE_ALTS, IsoSpeed::Full, request(96_000, 2, 2)),
            Ok(UacSelection {
                stream: UacStreamInfo {
                    iface: 1,
                    alt: 2,
                    ep_out: 3,
                    mps: 384,
                },
                b_interval: 1,
            })
        );
        let sel = select_uac1_alt(CFG_THREE_ALTS, IsoSpeed::Full, request(44_100, 2, 2)).unwrap();
        assert_eq!(sel.stream.alt, 1);
        assert_eq!(sel.stream.mps, 192);
        let sel = select_uac1_alt(CFG_THREE_ALTS, IsoSpeed::Full, request(48_000, 2, 2)).unwrap();
        assert_eq!(sel.stream.alt, 1);
    }

    #[test]
    fn alt_selection_uses_a_continuous_rate_range() {
        let sel = select_uac1_alt(CFG_CONTINUOUS, IsoSpeed::Full, request(32_000, 2, 2)).unwrap();
        assert_eq!(sel.stream.alt, 1);
        assert_eq!(
            select_uac1_alt(CFG_CONTINUOUS, IsoSpeed::Full, request(96_000, 2, 2)),
            Err(IsoError::NoMatchingAlternate)
        );
    }

    #[test]
    fn alt_selection_refuses_an_endpoint_too_small_for_the_packet() {
        for rate in [44_100u32, 48_000] {
            assert_eq!(
                select_uac1_alt(CFG_SMALL_MPS, IsoSpeed::Full, request(rate, 2, 2)),
                Err(IsoError::NoMatchingAlternate),
                "rate {rate}"
            );
        }
    }

    #[test]
    fn alt_selection_refuses_a_channel_count_the_config_does_not_offer() {
        assert_eq!(
            select_uac1_alt(CFG_THREE_ALTS, IsoSpeed::Full, request(44_100, 1, 2)),
            Err(IsoError::NoMatchingAlternate)
        );
    }

    #[test]
    fn alt_selection_refuses_a_type_ii_format() {
        assert_eq!(
            select_uac1_alt(CFG_TYPE_II, IsoSpeed::Full, request(44_100, 2, 2)),
            Err(IsoError::NoMatchingAlternate)
        );
    }

    #[test]
    fn alt_selection_survives_every_truncation_of_a_config() {
        for n in 0..=CFG_THREE_ALTS.len() {
            let _ = select_uac1_alt(&CFG_THREE_ALTS[..n], IsoSpeed::Full, request(96_000, 2, 2));
        }
        assert!(select_uac1_alt(CFG_THREE_ALTS, IsoSpeed::Full, request(96_000, 2, 2)).is_ok());
    }
}
