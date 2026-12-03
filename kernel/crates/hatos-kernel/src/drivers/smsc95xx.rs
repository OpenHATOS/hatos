//! SMSC/Microchip LAN9514 (`0424:ec00`) USB 2.0 Ethernet driver for Raspberry Pi 3 B.
//!
//! Uses [`crate::drivers::dwc2`] vendor control transfers for MAC/PHY configuration and
//! Bulk IN/OUT transfers for raw Ethernet frames.

use crate::{
    arch,
    drivers::dwc2::{self, PID_DATA0, SetupPacket, UsbDeviceInfo, UsbError},
    kprintln,
    sync::SpinLock,
};
use alloc::collections::VecDeque;
use alloc::vec::Vec;

const SMSC_VID: u16 = 0x0424;
const SMSC_PID_9514: u16 = 0xec00;

const USB_VENDOR_WRITE_REG: u8 = 0xa0;
const USB_VENDOR_READ_REG: u8 = 0xa1;

// SMSC9514 register offsets
const ID_REV: u16 = 0x000;
const INT_STS: u16 = 0x008;
const TX_CFG: u16 = 0x010;
const HW_CFG: u16 = 0x014;
const PM_CTRL: u16 = 0x020;
const LED_GPIO_CFG: u16 = 0x024;
const AFC_CFG: u16 = 0x02c;
const BURST_CAP: u16 = 0x038;
const INT_EP_CTL: u16 = 0x068;
const BULK_IN_DLY: u16 = 0x06c;
const MAC_CR: u16 = 0x100;
const ADDRH: u16 = 0x104;
const ADDRL: u16 = 0x108;
const HASHH: u16 = 0x10c;
const HASHL: u16 = 0x110;
const MII_ADDR: u16 = 0x114;
const MII_DATA: u16 = 0x118;
const FLOW: u16 = 0x11c;
const COE_CR: u16 = 0x130;

const HW_CFG_LRST: u32 = 1 << 3;
const HW_CFG_BIR: u32 = 1 << 12;
const PM_CTL_PHY_RST: u32 = 1 << 4;
const TX_CFG_ON: u32 = 1 << 2;
const MAC_CR_RXEN: u32 = 1 << 2;
const MAC_CR_TXEN: u32 = 1 << 3;
const MAC_CR_MCPAS: u32 = 1 << 19;
const MAC_CR_FDPX: u32 = 1 << 20;
const MAC_CR_RCVOWN: u32 = 1 << 23;

const PHY_ID: u32 = 1;
const MII_BUSY: u32 = 1 << 0;
const MII_WRITE: u32 = 1 << 1;
const MII_BMCR: u32 = 0;
const MII_BMSR: u32 = 1;
const MII_ADVERTISE: u32 = 4;

const TX_CMD_A_FIRST_SEG: u32 = 1 << 13;
const TX_CMD_A_LAST_SEG: u32 = 1 << 12;
const RX_STS_ES: u32 = 1 << 15;

const MAX_RX_QUEUE: usize = 32;

struct Smsc95xxState {
    dev: UsbDeviceInfo,
    mac: [u8; 6],
    tx_pid: u8,
    rx_pid: u8,
    rx_queue: VecDeque<Vec<u8>>,
    tx_buf: [u8; 2048],
    rx_buf: [u8; 2048],
}

static NIC: SpinLock<Option<Smsc95xxState>> = SpinLock::new(None);

fn delay_ms(ms: u64) {
    let freq = arch::cntfrq_el0().max(1);
    let ticks = (freq.saturating_mul(ms) / 1000).max(1);
    let start = arch::cntpct_el0();
    while arch::cntpct_el0().wrapping_sub(start) < ticks {
        core::hint::spin_loop();
    }
}

fn read_reg(dev: UsbDeviceInfo, reg: u16) -> Result<u32, UsbError> {
    let mut buf = [0u8; 4];
    dwc2::control_transfer(
        dev.address,
        dev.ep0_mps,
        dev.speed,
        SetupPacket {
            request_type: 0xc0,
            request: USB_VENDOR_READ_REG,
            value: 0,
            index: reg,
            length: 4,
        },
        Some(&mut buf),
    )?;
    Ok(u32::from_le_bytes(buf))
}

fn write_reg(dev: UsbDeviceInfo, reg: u16, val: u32) -> Result<(), UsbError> {
    let mut buf = val.to_le_bytes();
    dwc2::control_transfer(
        dev.address,
        dev.ep0_mps,
        dev.speed,
        SetupPacket {
            request_type: 0x40,
            request: USB_VENDOR_WRITE_REG,
            value: 0,
            index: reg,
            length: 4,
        },
        Some(&mut buf),
    )?;
    Ok(())
}

fn mii_wait(dev: UsbDeviceInfo) -> Result<(), UsbError> {
    for _ in 0..100 {
        if (read_reg(dev, MII_ADDR)? & MII_BUSY) == 0 {
            return Ok(());
        }
        delay_ms(1);
    }
    Err(UsbError::Timeout)
}

fn mii_read(dev: UsbDeviceInfo, reg: u32) -> Result<u16, UsbError> {
    mii_wait(dev)?;
    let addr = (PHY_ID << 11) | ((reg & 0x1f) << 6) | MII_BUSY;
    write_reg(dev, MII_ADDR, addr)?;
    mii_wait(dev)?;
    Ok((read_reg(dev, MII_DATA)? & 0xffff) as u16)
}

fn mii_write(dev: UsbDeviceInfo, reg: u32, val: u16) -> Result<(), UsbError> {
    mii_wait(dev)?;
    write_reg(dev, MII_DATA, u32::from(val))?;
    let addr = (PHY_ID << 11) | ((reg & 0x1f) << 6) | MII_WRITE | MII_BUSY;
    write_reg(dev, MII_ADDR, addr)?;
    mii_wait(dev)
}

fn init_hw(dev: UsbDeviceInfo, mac: [u8; 6]) -> Result<(u32, bool), UsbError> {
    let id_rev = read_reg(dev, ID_REV)?;

    // 1. Hardware Lite Reset.
    write_reg(dev, HW_CFG, HW_CFG_LRST)?;
    for _ in 0..100 {
        if (read_reg(dev, HW_CFG)? & HW_CFG_LRST) == 0 {
            break;
        }
        delay_ms(5);
    }

    // 2. PHY Reset.
    write_reg(dev, PM_CTRL, PM_CTL_PHY_RST)?;
    for _ in 0..100 {
        if (read_reg(dev, PM_CTRL)? & PM_CTL_PHY_RST) == 0 {
            break;
        }
        delay_ms(5);
    }

    // 3. Program MAC address and clear multicast/status registers.
    let mac_low = u32::from_le_bytes([mac[0], mac[1], mac[2], mac[3]]);
    let mac_high = u32::from_le_bytes([mac[4], mac[5], 0, 0]);
    write_reg(dev, ADDRL, mac_low)?;
    write_reg(dev, ADDRH, mac_high)?;
    write_reg(dev, HASHH, 0)?;
    write_reg(dev, HASHL, 0)?;
    write_reg(dev, INT_STS, u32::MAX)?;
    write_reg(dev, INT_EP_CTL, 0)?;
    write_reg(dev, FLOW, 0)?;
    write_reg(dev, AFC_CFG, 0x00f8_30a1)?;
    write_reg(dev, COE_CR, 0)?;

    // 4. Enable RJ45 speed/link/activity LEDs and single-frame NAK-on-empty Bulk IN mode.
    write_reg(dev, LED_GPIO_CFG, 0x0111_0000)?;
    write_reg(dev, BURST_CAP, 0)?;
    write_reg(dev, BULK_IN_DLY, 0x0000_2000)?;
    write_reg(dev, HW_CFG, HW_CFG_BIR)?;

    // 5. Advertise 10/100 Full/Half duplex and start auto-negotiation on internal PHY.
    mii_write(dev, MII_ADVERTISE, 0x01e1)?;
    mii_write(dev, MII_BMCR, 0x1200)?;

    // 6. Enable MAC TX + RX (Full Duplex, multicast pass, don't receive own TX).
    write_reg(dev, TX_CFG, TX_CFG_ON)?;
    write_reg(
        dev,
        MAC_CR,
        MAC_CR_TXEN | MAC_CR_RXEN | MAC_CR_FDPX | MAC_CR_MCPAS | MAC_CR_RCVOWN,
    )?;

    // Wait briefly (up to 1.5 s) for Ethernet link up on switch port.
    let mut link_up = false;
    for _ in 0..30 {
        let _ = mii_read(dev, MII_BMSR)?;
        let bmsr = mii_read(dev, MII_BMSR)?;
        if (bmsr & 0x0004) != 0 {
            link_up = true;
            break;
        }
        delay_ms(50);
    }

    Ok((id_rev, link_up))
}

/// Probe for SMSC9514 (`0424:ec00`) on the DWC2 USB bus and initialize it with `mac`.
pub fn init(mac: Option<[u8; 6]>) {
    let Some(dev) = dwc2::find_device(SMSC_VID, SMSC_PID_9514) else {
        return;
    };
    if dev.bulk_in_ep == 0 || dev.bulk_out_ep == 0 {
        kprintln!("net: smsc95xx missing bulk endpoints");
        return;
    }
    let hw_mac = mac.unwrap_or([0x02, 0x48, 0x41, 0x54, 0x4f, 0x53]);
    match init_hw(dev, hw_mac) {
        Ok((id_rev, link_up)) => {
            kprintln!(
                "net: eth0 smsc95xx id={id_rev:#010x} mac={:02x}:{:02x}:{:02x}:{:02x}:{:02x}:{:02x} link={}",
                hw_mac[0],
                hw_mac[1],
                hw_mac[2],
                hw_mac[3],
                hw_mac[4],
                hw_mac[5],
                if link_up { "up" } else { "down" }
            );
            *NIC.lock() = Some(Smsc95xxState {
                dev,
                mac: hw_mac,
                tx_pid: PID_DATA0,
                rx_pid: PID_DATA0,
                rx_queue: VecDeque::new(),
                tx_buf: [0; 2048],
                rx_buf: [0; 2048],
            });
        }
        Err(err) => {
            kprintln!("net: smsc95xx init failed: {err:?}");
        }
    }
}

/// Return whether the SMSC9514 Ethernet NIC is present and initialized.
#[must_use]
pub fn is_present() -> bool {
    NIC.lock().is_some()
}

/// Return the active 6-byte hardware MAC address, if initialized.
#[must_use]
pub fn mac_address() -> Option<[u8; 6]> {
    NIC.lock().as_ref().map(|nic| nic.mac)
}

/// Query current MII PHY link status (`BMSR` bit 2).
#[must_use]
pub fn link_up() -> bool {
    let Some(dev) = NIC.lock().as_ref().map(|nic| nic.dev) else {
        return false;
    };
    let _ = mii_read(dev, MII_BMSR);
    mii_read(dev, MII_BMSR).is_ok_and(|bmsr| (bmsr & 0x0004) != 0)
}

/// Transmit one raw Ethernet frame (14..=1518 bytes, without FCS).
pub fn send_frame(frame: &[u8]) -> bool {
    if frame.len() < 14 || frame.len() > 1518 {
        return false;
    }
    let mut guard = NIC.lock();
    let Some(nic) = guard.as_mut() else {
        return false;
    };
    let Ok(len_u32) = u32::try_from(frame.len()) else {
        return false;
    };
    let cmd_a = (len_u32 & 0x7ff) | TX_CMD_A_FIRST_SEG | TX_CMD_A_LAST_SEG;
    let cmd_b = len_u32 & 0x7ff;
    nic.tx_buf[0..4].copy_from_slice(&cmd_a.to_le_bytes());
    nic.tx_buf[4..8].copy_from_slice(&cmd_b.to_le_bytes());
    nic.tx_buf[8..8 + frame.len()].copy_from_slice(frame);
    let mut total = 8 + frame.len();
    let mps = usize::from(nic.dev.bulk_out_mps.max(64));
    if total.is_multiple_of(mps) {
        // Avoid USB ZLP ambiguity on exact MPS multiples; SMSC95xx ignores bytes past cmd_a length.
        nic.tx_buf[total..total + 4].fill(0);
        total += 4;
    }
    dwc2::bulk_out(
        nic.dev.address,
        nic.dev.bulk_out_ep,
        nic.dev.bulk_out_mps,
        nic.dev.speed,
        &mut nic.tx_pid,
        &nic.tx_buf[..total],
    )
    .is_ok()
}

/// Poll SMSC9514 Bulk IN and return the next valid Ethernet frame (FCS stripped), if any.
#[must_use]
pub fn recv_frame() -> Option<Vec<u8>> {
    let mut guard = NIC.lock();
    let nic = guard.as_mut()?;
    if let Some(frame) = nic.rx_queue.pop_front() {
        return Some(frame);
    }

    let n = match dwc2::bulk_in_poll(
        nic.dev.address,
        nic.dev.bulk_in_ep,
        nic.dev.bulk_in_mps,
        nic.dev.speed,
        &mut nic.rx_pid,
        &mut nic.rx_buf,
        250,
    ) {
        Ok(n) if n >= 4 => n,
        _ => return None,
    };

    // Unpack one or more 4-byte-aligned SMSC95xx RX frames from the Bulk IN URB.
    let mut off = 0usize;
    while off + 4 <= n {
        let sts = u32::from_le_bytes([
            nic.rx_buf[off],
            nic.rx_buf[off + 1],
            nic.rx_buf[off + 2],
            nic.rx_buf[off + 3],
        ]);
        off += 4;
        let frame_len = ((sts >> 16) & 0x3fff) as usize;
        if frame_len == 0 || off + frame_len > n {
            break;
        }
        if (sts & RX_STS_ES) == 0 && frame_len >= 18 && nic.rx_queue.len() < MAX_RX_QUEUE {
            // Strip 4-byte trailing Ethernet FCS CRC.
            nic.rx_queue
                .push_back(nic.rx_buf[off..off + frame_len - 4].to_vec());
        }
        off = (off + frame_len + 3) & !3;
    }

    nic.rx_queue.pop_front()
}
