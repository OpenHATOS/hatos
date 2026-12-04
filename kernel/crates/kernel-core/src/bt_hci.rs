//! Hardware-independent Bluetooth HCI (H4 UART) framing and Mini-UART baud calculation.

/// H4 UART packet indicator: HCI Command (`host -> controller`).
pub const HCI_CMD: u8 = 0x01;
/// H4 UART packet indicator: HCI ACL Data.
pub const HCI_ACL: u8 = 0x02;
/// H4 UART packet indicator: HCI Event (`controller -> host`).
pub const HCI_EVT: u8 = 0x04;

/// `HCI_Reset` (`OGF=0x03`, `OCF=0x0003`).
pub const HCI_RESET: u16 = 0x0c03;
/// `HCI_Read_Local_Version_Information` (`OGF=0x04`, `OCF=0x0001`).
pub const HCI_READ_LOCAL_VERSION: u16 = 0x1001;
/// `HCI_Read_BD_ADDR` (`OGF=0x04`, `OCF=0x0009`).
pub const HCI_READ_BD_ADDR: u16 = 0x1009;
/// `HCI_LE_Set_Scan_Parameters` (`OGF=0x08`, `OCF=0x000b`).
pub const HCI_LE_SET_SCAN_PARAMS: u16 = 0x200b;
/// `HCI_LE_Set_Scan_Enable` (`OGF=0x08`, `OCF=0x000c`).
pub const HCI_LE_SET_SCAN_ENABLE: u16 = 0x200c;

/// Decoded HCI H4 controller event.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HciEvent {
    /// `Command Complete` (`0x0e`) carrying opcode, status byte, and remaining payload length.
    CommandComplete {
        opcode: u16,
        status: u8,
        payload_len: usize,
    },
    /// `LE Advertising Report` (`0x3e`, subevent `0x02`) carrying 6-byte `BD_ADDR` and RSSI (dBm).
    LeAdvReport { addr: [u8; 6], rssi: i8 },
}

/// Compute BCM2837 AUX Mini-UART `AUX_MU_BAUD` register (`core_clk / (8 * baud) - 1`).
#[must_use]
pub const fn mini_uart_baudreg(core_clk_hz: u32, baud: u32) -> u16 {
    let clk = if core_clk_hz == 0 {
        250_000_000
    } else {
        core_clk_hz
    };
    let rate = if baud == 0 { 115_200 } else { baud };
    let div = clk / rate.saturating_mul(8);
    let reg = div.saturating_sub(1);
    if reg > 0xffff {
        0xffff
    } else {
        #[expect(
            clippy::cast_possible_truncation,
            reason = "reg is clamped to <= 0xffff"
        )]
        let v = reg as u16;
        v
    }
}

/// Encode an H4 HCI command packet into `out`, returning total byte length (`4 + params.len()`).
#[must_use]
pub fn encode_hci_cmd(opcode: u16, params: &[u8], out: &mut [u8]) -> Option<usize> {
    if params.len() > usize::from(u8::MAX) {
        return None;
    }
    let total = 4 + params.len();
    if out.len() < total {
        return None;
    }
    out[0] = HCI_CMD;
    out[1..3].copy_from_slice(&opcode.to_le_bytes());
    #[expect(
        clippy::cast_possible_truncation,
        reason = "params.len() validated <= 255"
    )]
    let plen = params.len() as u8;
    out[3] = plen;
    out[4..total].copy_from_slice(params);
    Some(total)
}

/// Encode default passive BLE scan parameters (`10 ms` interval/window, public address, accept all).
#[must_use]
pub fn encode_le_scan_params(out: &mut [u8]) -> Option<usize> {
    const PARAMS: [u8; 7] = [0x00, 0x10, 0x00, 0x10, 0x00, 0x00, 0x00];
    encode_hci_cmd(HCI_LE_SET_SCAN_PARAMS, &PARAMS, out)
}

/// Encode BLE `LE_Set_Scan_Enable` (`enable`, duplicate filtering off).
#[must_use]
pub fn encode_le_scan_enable(enable: bool, out: &mut [u8]) -> Option<usize> {
    let params = [u8::from(enable), 0x00];
    encode_hci_cmd(HCI_LE_SET_SCAN_ENABLE, &params, out)
}

/// Parse an H4 HCI Event packet (`0x04 ...`).
#[must_use]
pub fn parse_hci_event(pkt: &[u8]) -> Option<HciEvent> {
    if pkt.len() < 3 || pkt[0] != HCI_EVT {
        return None;
    }
    let evt_code = pkt[1];
    let param_len = usize::from(pkt[2]);
    if pkt.len() < 3 + param_len {
        return None;
    }
    let params = &pkt[3..3 + param_len];
    match evt_code {
        0x0e => {
            if params.len() < 4 {
                return None;
            }
            let opcode = u16::from_le_bytes([params[1], params[2]]);
            let status = params[3];
            Some(HciEvent::CommandComplete {
                opcode,
                status,
                payload_len: params.len() - 4,
            })
        }
        0x3e => {
            if params.len() < 12 || params[0] != 0x02 || params[1] == 0 {
                return None;
            }
            let mut addr = [0u8; 6];
            addr.copy_from_slice(&params[4..10]);
            let data_len = usize::from(params[10]);
            let rssi_idx = 11 + data_len;
            if params.len() <= rssi_idx {
                return None;
            }
            Some(HciEvent::LeAdvReport {
                addr,
                rssi: params[rssi_idx].cast_signed(),
            })
        }
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mini_uart_baud_register_matches_bcm2837_formula() {
        assert_eq!(mini_uart_baudreg(250_000_000, 115_200), 270);
        assert_eq!(mini_uart_baudreg(500_000_000, 115_200), 541);
    }

    #[test]
    fn encodes_hci_reset_and_le_scan_commands() {
        let mut buf = [0u8; 16];
        assert_eq!(encode_hci_cmd(HCI_RESET, &[], &mut buf), Some(4));
        assert_eq!(&buf[..4], &[HCI_CMD, 0x03, 0x0c, 0x00]);

        assert_eq!(encode_le_scan_params(&mut buf), Some(11));
        assert_eq!(&buf[..4], &[HCI_CMD, 0x0b, 0x20, 0x07]);

        assert_eq!(encode_le_scan_enable(true, &mut buf), Some(6));
        assert_eq!(&buf[..6], &[HCI_CMD, 0x0c, 0x20, 0x02, 0x01, 0x00]);
    }

    #[test]
    fn parses_command_complete_and_le_adv_report() {
        let cc = [
            HCI_EVT, 0x0e, 0x0a, 0x01, 0x09, 0x10, 0x00, 1, 2, 3, 4, 5, 6,
        ];
        assert_eq!(
            parse_hci_event(&cc),
            Some(HciEvent::CommandComplete {
                opcode: HCI_READ_BD_ADDR,
                status: 0,
                payload_len: 6,
            })
        );

        let adv = [
            HCI_EVT, 0x3e, 0x0f, // header
            0x02, 0x01, 0x00, 0x01, // subevent, num=1, connectable, random
            0xaa, 0xbb, 0xcc, 0xdd, 0xee, 0xff, // BD_ADDR
            0x03, 0x02, 0x01, 0x06, // AD data (3 bytes)
            0xc6, // RSSI = -58 dBm
        ];
        assert_eq!(
            parse_hci_event(&adv),
            Some(HciEvent::LeAdvReport {
                addr: [0xaa, 0xbb, 0xcc, 0xdd, 0xee, 0xff],
                rssi: -58,
            })
        );
    }
}
