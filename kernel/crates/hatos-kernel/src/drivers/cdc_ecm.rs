//! USB CDC-ECM Ethernet driver (`0525:a4a2` / QEMU `-device usb-net`).
//!
//! Selects the CDC Ethernet Control Model configuration and altsetting on a
//! DWC2-attached USB CDC-ECM device and transfers raw Ethernet frames over
//! Bulk IN/OUT endpoints.

use crate::{
    drivers::dwc2::{self, PID_DATA0, SetupPacket, UsbDeviceInfo, UsbError},
    kprintln,
    sync::SpinLock,
};
use alloc::vec::Vec;

const CDC_ECM_VID: u16 = 0x0525;
const CDC_ECM_PID: u16 = 0xa4a2;

const USB_REQ_GET_DESCRIPTOR: u8 = 6;
const USB_REQ_SET_CONFIGURATION: u8 = 9;
const USB_REQ_SET_INTERFACE: u8 = 11;
const CDC_SET_ETHERNET_PACKET_FILTER: u8 = 0x43;

const DESC_CONFIG: u8 = 2;
const DESC_INTERFACE: u8 = 4;
const DESC_ENDPOINT: u8 = 5;
const DESC_CS_INTERFACE: u8 = 0x24;
const CDC_SUBTYPE_ETHERNET: u8 = 0x0f;

const FALLBACK_MAC: [u8; 6] = [0x52, 0x54, 0x00, 0x12, 0x34, 0x56];
const MAX_FRAME_BYTES: usize = 1518;

struct CdcEcmConfig {
    config_val: u8,
    comm_iface: u8,
    data_iface: u8,
    data_alt: u8,
    bulk_in_ep: u8,
    bulk_in_mps: u16,
    bulk_out_ep: u8,
    bulk_out_mps: u16,
    mac_str_idx: u8,
}

struct CdcEcmState {
    dev: UsbDeviceInfo,
    mac: [u8; 6],
    bulk_in_ep: u8,
    bulk_in_mps: u16,
    bulk_out_ep: u8,
    bulk_out_mps: u16,
    tx_pid: u8,
    rx_pid: u8,
    rx_buf: [u8; 2048],
}

static NIC: SpinLock<Option<CdcEcmState>> = SpinLock::new(None);

fn parse_cdc_ecm_config(cfg: &[u8]) -> Option<CdcEcmConfig> {
    if cfg.len() < 9 || cfg[1] != DESC_CONFIG {
        return None;
    }
    let config_val = cfg[5];
    let mut comm_iface: Option<u8> = None;
    let mut mac_str_idx = 0u8;
    let mut in_ecm_ctrl = false;
    let mut cur_data_iface: Option<(u8, u8)> = None;
    let mut candidate_data: Option<(u8, u8, u8, u16, u8, u16)> = None;
    let mut tmp_in: (u8, u16) = (0, 0);
    let mut tmp_out: (u8, u16) = (0, 0);

    let mut i = 0usize;
    while i + 2 <= cfg.len() {
        let len = cfg[i] as usize;
        let dtype = cfg[i + 1];
        if len < 2 || i + len > cfg.len() {
            break;
        }
        if dtype == DESC_INTERFACE && len >= 9 {
            let iface_num = cfg[i + 2];
            let alt = cfg[i + 3];
            let class = cfg[i + 5];
            let subclass = cfg[i + 6];
            in_ecm_ctrl = class == 0x02 && subclass == 0x06;
            if in_ecm_ctrl && comm_iface.is_none() {
                comm_iface = Some(iface_num);
            }
            if class == 0x0a {
                cur_data_iface = Some((iface_num, alt));
                tmp_in = (0, 0);
                tmp_out = (0, 0);
            } else {
                cur_data_iface = None;
            }
        } else if dtype == DESC_CS_INTERFACE
            && in_ecm_ctrl
            && len >= 4
            && cfg[i + 2] == CDC_SUBTYPE_ETHERNET
        {
            mac_str_idx = cfg[i + 3];
        } else if dtype == DESC_ENDPOINT
            && len >= 7
            && let Some((iface_num, alt)) = cur_data_iface
        {
            let ep_addr = cfg[i + 2];
            let attrs = cfg[i + 3] & 0x03;
            let mps = u16::from_le_bytes([cfg[i + 4], cfg[i + 5]]) & 0x7ff;
            if attrs == 2 && mps > 0 {
                if (ep_addr & 0x80) != 0 {
                    tmp_in = (ep_addr & 0x0f, mps);
                } else {
                    tmp_out = (ep_addr & 0x0f, mps);
                }
                if tmp_in.0 != 0 && tmp_out.0 != 0 {
                    candidate_data =
                        Some((iface_num, alt, tmp_in.0, tmp_in.1, tmp_out.0, tmp_out.1));
                }
            }
        }
        i += len;
    }

    let comm_iface = comm_iface?;
    let (data_iface, data_alt, bulk_in_ep, bulk_in_mps, bulk_out_ep, bulk_out_mps) =
        candidate_data?;
    Some(CdcEcmConfig {
        config_val,
        comm_iface,
        data_iface,
        data_alt,
        bulk_in_ep,
        bulk_in_mps,
        bulk_out_ep,
        bulk_out_mps,
        mac_str_idx,
    })
}

fn find_cdc_ecm_config(dev: UsbDeviceInfo) -> Option<CdcEcmConfig> {
    for idx in 0..4u16 {
        let mut hdr = [0u8; 9];
        if dwc2::control_transfer(
            dev.address,
            dev.ep0_mps,
            dev.speed,
            SetupPacket {
                request_type: 0x80,
                request: USB_REQ_GET_DESCRIPTOR,
                value: 0x0200 | idx,
                index: 0,
                length: 9,
            },
            Some(&mut hdr),
        )
        .is_err()
        {
            break;
        }
        let total = usize::from(u16::from_le_bytes([hdr[2], hdr[3]])).clamp(9, 1024);
        let mut buf = [0u8; 1024];
        let Ok(n) = dwc2::control_transfer(
            dev.address,
            dev.ep0_mps,
            dev.speed,
            SetupPacket {
                request_type: 0x80,
                request: USB_REQ_GET_DESCRIPTOR,
                value: 0x0200 | idx,
                index: 0,
                length: u16::try_from(total).unwrap_or(9),
            },
            Some(&mut buf[..total]),
        ) else {
            continue;
        };
        if let Some(parsed) = parse_cdc_ecm_config(&buf[..n]) {
            return Some(parsed);
        }
    }
    None
}

fn read_mac_string(dev: UsbDeviceInfo, str_idx: u8) -> [u8; 6] {
    if str_idx == 0 {
        return FALLBACK_MAC;
    }
    let mut raw = [0u8; 64];
    let Ok(n) = dwc2::control_transfer(
        dev.address,
        dev.ep0_mps,
        dev.speed,
        SetupPacket {
            request_type: 0x80,
            request: USB_REQ_GET_DESCRIPTOR,
            value: 0x0300 | u16::from(str_idx),
            index: 0x0409,
            length: 64,
        },
        Some(&mut raw),
    ) else {
        return FALLBACK_MAC;
    };
    if n < 26 || raw[1] != 3 {
        return FALLBACK_MAC;
    }
    let mut nibbles = [0u8; 12];
    let mut count = 0usize;
    let mut off = 2usize;
    while off + 1 < n && count < 12 {
        let ch = u16::from_le_bytes([raw[off], raw[off + 1]]);
        off += 2;
        let val = match u8::try_from(ch) {
            Ok(b @ b'0'..=b'9') => b - b'0',
            Ok(b @ b'a'..=b'f') => b - b'a' + 10,
            Ok(b @ b'A'..=b'F') => b - b'A' + 10,
            _ => return FALLBACK_MAC,
        };
        nibbles[count] = val;
        count += 1;
    }
    if count != 12 {
        return FALLBACK_MAC;
    }
    let mut mac = [0u8; 6];
    for (idx, byte) in mac.iter_mut().enumerate() {
        *byte = (nibbles[idx * 2] << 4) | nibbles[idx * 2 + 1];
    }
    mac
}

fn configure_device(dev: UsbDeviceInfo, cfg: &CdcEcmConfig) -> Result<[u8; 6], UsbError> {
    dwc2::control_transfer(
        dev.address,
        dev.ep0_mps,
        dev.speed,
        SetupPacket {
            request_type: 0x00,
            request: USB_REQ_SET_CONFIGURATION,
            value: u16::from(cfg.config_val),
            index: 0,
            length: 0,
        },
        None,
    )?;
    if cfg.data_alt != 0 {
        dwc2::control_transfer(
            dev.address,
            dev.ep0_mps,
            dev.speed,
            SetupPacket {
                request_type: 0x01,
                request: USB_REQ_SET_INTERFACE,
                value: u16::from(cfg.data_alt),
                index: u16::from(cfg.data_iface),
                length: 0,
            },
            None,
        )?;
    }
    let _ = dwc2::control_transfer(
        dev.address,
        dev.ep0_mps,
        dev.speed,
        SetupPacket {
            request_type: 0x21,
            request: CDC_SET_ETHERNET_PACKET_FILTER,
            value: 0x000e,
            index: u16::from(cfg.comm_iface),
            length: 0,
        },
        None,
    );
    Ok(read_mac_string(dev, cfg.mac_str_idx))
}

/// Probe for a USB CDC-ECM network device (`0525:a4a2`) on the DWC2 bus and initialize it.
pub fn init() {
    let Some(dev) = dwc2::find_device(CDC_ECM_VID, CDC_ECM_PID) else {
        return;
    };
    let Some(cfg) = find_cdc_ecm_config(dev) else {
        kprintln!("net: cdc_ecm no valid CDC-ECM configuration found");
        return;
    };
    match configure_device(dev, &cfg) {
        Ok(mac) => {
            kprintln!(
                "net: eth0 cdc_ecm cfg={} if={} alt={} in={}({}) out={}({}) mac={:02x}:{:02x}:{:02x}:{:02x}:{:02x}:{:02x}",
                cfg.config_val,
                cfg.data_iface,
                cfg.data_alt,
                cfg.bulk_in_ep,
                cfg.bulk_in_mps,
                cfg.bulk_out_ep,
                cfg.bulk_out_mps,
                mac[0],
                mac[1],
                mac[2],
                mac[3],
                mac[4],
                mac[5]
            );
            *NIC.lock() = Some(CdcEcmState {
                dev,
                mac,
                bulk_in_ep: cfg.bulk_in_ep,
                bulk_in_mps: cfg.bulk_in_mps,
                bulk_out_ep: cfg.bulk_out_ep,
                bulk_out_mps: cfg.bulk_out_mps,
                tx_pid: PID_DATA0,
                rx_pid: PID_DATA0,
                rx_buf: [0; 2048],
            });
            let _ = dwc2::start_bulk_in_async(
                dev.address,
                cfg.bulk_in_ep,
                cfg.bulk_in_mps,
                dev.speed,
                PID_DATA0,
            );
        }
        Err(err) => {
            kprintln!("net: cdc_ecm init failed: {err:?}");
        }
    }
}

/// Return whether a USB CDC-ECM NIC is present and initialized.
#[must_use]
pub fn is_present() -> bool {
    NIC.lock().is_some()
}

/// Return the 6-byte MAC address of the initialized CDC-ECM NIC.
#[must_use]
pub fn mac_address() -> Option<[u8; 6]> {
    NIC.lock().as_ref().map(|nic| nic.mac)
}

/// Return link status for the CDC-ECM NIC (always up once configured).
#[must_use]
pub fn link_up() -> bool {
    is_present()
}

/// Transmit one raw Ethernet frame (`14..=1518` bytes) over CDC-ECM Bulk OUT.
pub fn send_frame(frame: &[u8]) -> bool {
    if frame.len() < 14 || frame.len() > MAX_FRAME_BYTES {
        return false;
    }
    let mut guard = NIC.lock();
    let Some(nic) = guard.as_mut() else {
        return false;
    };
    if dwc2::bulk_out(
        nic.dev.address,
        nic.bulk_out_ep,
        nic.bulk_out_mps,
        nic.dev.speed,
        &mut nic.tx_pid,
        frame,
    )
    .is_err()
    {
        return false;
    }
    if frame
        .len()
        .is_multiple_of(usize::from(nic.bulk_out_mps.max(1)))
    {
        let _ = dwc2::bulk_out(
            nic.dev.address,
            nic.bulk_out_ep,
            nic.bulk_out_mps,
            nic.dev.speed,
            &mut nic.tx_pid,
            &[],
        );
    }
    true
}

/// Poll CDC-ECM Bulk IN for one incoming Ethernet frame, returning `None` if no complete frame is ready.
#[must_use]
pub fn recv_frame() -> Option<Vec<u8>> {
    let mut guard = NIC.lock();
    let nic = guard.as_mut()?;
    let Ok(n) = dwc2::poll_bulk_in_async(
        nic.dev.address,
        nic.bulk_in_ep,
        nic.bulk_in_mps,
        nic.dev.speed,
        &mut nic.rx_pid,
        &mut nic.rx_buf,
    ) else {
        return None;
    };
    if n >= 14 {
        Some(nic.rx_buf[..n].to_vec())
    } else {
        None
    }
}
