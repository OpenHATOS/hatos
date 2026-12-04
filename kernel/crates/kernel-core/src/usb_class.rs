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
