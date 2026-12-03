//! Synopsys DWC2 USB 2.0 Host Controller driver (`0x3f98_0000`) and root/external hub enumerator
//! for BCM2837 / Raspberry Pi 3 B.
//!
//! Operates in Internal DMA mode using cache-coherently flushed buffers mapped to the BCM2837
//! uncached `VideoCore` bus alias (`pa | 0xc000_0000`). Discovers the onboard SMSC LAN9514
//! hub (`0424:9514`) and its downstream devices (including SMSC9514 Ethernet `0424:ec00`).
#![expect(
    unsafe_code,
    reason = "DWC2 USB host controller uses volatile MMIO registers and cache-flushed DMA buffers"
)]

use crate::{arch, kprintln, mm, sync::IrqSpinLock};
use alloc::vec::Vec;
use core::sync::atomic::{AtomicUsize, Ordering};
use kernel_core::dtb::DEFAULT_DWC2_BASE;

const VC_BUS_UNCACHED_BASE: u32 = 0xc000_0000;

// Core global registers
const GAHBCFG: usize = 0x008;
const GUSBCFG: usize = 0x00c;
const GRSTCTL: usize = 0x010;
const GINTSTS: usize = 0x014;
const GINTMSK: usize = 0x018;
const GRXFSIZ: usize = 0x024;
const GNPTXFSIZ: usize = 0x028;
const GSNPSID: usize = 0x040;
const HPTXFSIZ: usize = 0x100;

// Host mode registers
const HCFG: usize = 0x400;
const HPRT: usize = 0x440;
const HC_BASE: usize = 0x500;
const HC_STRIDE: usize = 0x20;
const HCCHAR: usize = 0x00;
const HCSPLT: usize = 0x04;
const HCINT: usize = 0x08;
const HCINTMSK: usize = 0x0c;
const HCTSIZ: usize = 0x10;
const HCDMA: usize = 0x14;

// GAHBCFG bits
const GAHBCFG_DMAEN: u32 = 1 << 5;
const GAHBCFG_HBSTLEN_INCR4: u32 = 3 << 1;

// GUSBCFG bits
const GUSBCFG_PHYIF: u32 = 1 << 3;
const GUSBCFG_ULPI_UTMI_SEL: u32 = 1 << 4;
const GUSBCFG_PHYSEL: u32 = 1 << 6;
const GUSBCFG_SRPCAP: u32 = 1 << 8;
const GUSBCFG_HNPCAP: u32 = 1 << 9;
const GUSBCFG_FHMOD: u32 = 1 << 29;
const GUSBCFG_FDMOD: u32 = 1 << 30;

// GRSTCTL bits
const GRSTCTL_CSFTRST: u32 = 1 << 0;
const GRSTCTL_RXFFLSH: u32 = 1 << 4;
const GRSTCTL_TXFFLSH: u32 = 1 << 5;
const GRSTCTL_TXFNUM_ALL: u32 = 0x10 << 6;
const GRSTCTL_AHBIDLE: u32 = 1 << 31;

// HPRT bits (bits 1,2,3,5 are W1C; NEVER write them back as 1 unintentionally!)
const HPRT_PRTCONNSTS: u32 = 1 << 0;
const HPRT_PRTENA: u32 = 1 << 2;
const HPRT_PRTRST: u32 = 1 << 8;
const HPRT_PRTPWR: u32 = 1 << 12;
const HPRT_W1C_MASK: u32 = (1 << 1) | (1 << 2) | (1 << 3) | (1 << 5);

// HCCHAR bits
const HCCHAR_EPDIR_IN: u32 = 1 << 15;
const HCCHAR_LSPDDEV: u32 = 1 << 17;
const HCCHAR_EPTYPE_CTRL: u32 = 0 << 18;
#[allow(dead_code)]
const HCCHAR_EPTYPE_BULK: u32 = 2 << 18;
const HCCHAR_MC_1: u32 = 1 << 20;
const HCCHAR_CHDIS: u32 = 1 << 30;
const HCCHAR_CHENA: u32 = 1 << 31;

// HCINT bits
const HCINT_XFERCOMPL: u32 = 1 << 0;
const HCINT_CHHLTD: u32 = 1 << 1;
const HCINT_AHBERR: u32 = 1 << 2;
const HCINT_STALL: u32 = 1 << 3;
const HCINT_NAK: u32 = 1 << 4;
const HCINT_XACTERR: u32 = 1 << 7;
const HCINT_BBLERR: u32 = 1 << 8;
const HCINT_FRMOVRUN: u32 = 1 << 9;
const HCINT_DATATGLERR: u32 = 1 << 10;

/// USB PID encodings used in `HCTSIZ[30:29]`.
#[allow(dead_code)]
pub const PID_DATA0: u8 = 0;
pub const PID_DATA1: u8 = 2;
const PID_SETUP: u8 = 3;

const DMA_BUF_LEN: usize = 4096;

/// USB 8-byte Control SETUP packet.
#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct SetupPacket {
    pub request_type: u8,
    pub request: u8,
    pub value: u16,
    pub index: u16,
    pub length: u16,
}

impl SetupPacket {
    #[must_use]
    pub fn to_bytes(self) -> [u8; 8] {
        let v = self.value.to_le_bytes();
        let i = self.index.to_le_bytes();
        let l = self.length.to_le_bytes();
        [
            self.request_type,
            self.request,
            v[0],
            v[1],
            i[0],
            i[1],
            l[0],
            l[1],
        ]
    }
}

/// Discovered USB device descriptor summary and bulk endpoints.
#[derive(Debug, Clone, Copy)]
pub struct UsbDeviceInfo {
    pub address: u8,
    pub speed: u8,
    pub vendor_id: u16,
    pub product_id: u16,
    pub class: u8,
    pub ep0_mps: u16,
    pub bulk_in_ep: u8,
    pub bulk_in_mps: u16,
    pub bulk_out_ep: u8,
    pub bulk_out_mps: u16,
}

/// Errors returned by synchronous DWC2 USB transfers.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[allow(dead_code)]
pub enum UsbError {
    NotReady,
    Timeout,
    Stall,
    Nak,
    TransferError(u32),
    InvalidSize,
}

#[repr(C, align(64))]
struct DmaWorkspace {
    setup: [u8; 64],
    data: [u8; DMA_BUF_LEN],
}

static DWC2_VA: AtomicUsize = AtomicUsize::new(0);
static USB_LOCK: IrqSpinLock<DmaWorkspace> = IrqSpinLock::new(DmaWorkspace {
    setup: [0; 64],
    data: [0; DMA_BUF_LEN],
});
static DEVICES: IrqSpinLock<Vec<UsbDeviceInfo>> = IrqSpinLock::new(Vec::new());

fn dwc2_base() -> usize {
    DWC2_VA.load(Ordering::Acquire)
}

fn read_u32(offset: usize) -> u32 {
    let base = dwc2_base();
    // SAFETY: `base + offset` points to a validated BCM2837 DWC2 MMIO register.
    unsafe { ((base + offset) as *const u32).read_volatile() }
}

fn write_u32(offset: usize, val: u32) {
    let base = dwc2_base();
    // SAFETY: `base + offset` points to a validated BCM2837 DWC2 MMIO register.
    unsafe { ((base + offset) as *mut u32).write_volatile(val) }
}

fn delay_us(us: u64) {
    let freq = arch::cntfrq_el0().max(1);
    let ticks = (freq.saturating_mul(us) / 1_000_000).max(1);
    let start = arch::cntpct_el0();
    while arch::cntpct_el0().wrapping_sub(start) < ticks {
        core::hint::spin_loop();
    }
}

fn delay_ms(ms: u64) {
    delay_us(ms.saturating_mul(1000));
}

fn expired_us(start: u64, limit_us: u64) -> bool {
    let freq = arch::cntfrq_el0().max(1);
    let ticks = (freq.saturating_mul(limit_us) / 1_000_000).max(1);
    arch::cntpct_el0().wrapping_sub(start) >= ticks
}

fn to_vc_bus(va: usize) -> Result<u32, UsbError> {
    let pa = mm::virt_to_phys(va as u64);
    let pa32 = u32::try_from(pa).map_err(|_| UsbError::InvalidSize)?;
    Ok(pa32 | VC_BUS_UNCACHED_BASE)
}

fn core_soft_reset() -> bool {
    let t0 = arch::cntpct_el0();
    while (read_u32(GRSTCTL) & GRSTCTL_AHBIDLE) == 0 {
        if expired_us(t0, 100_000) {
            return false;
        }
        core::hint::spin_loop();
    }
    write_u32(GRSTCTL, GRSTCTL_CSFTRST);
    let t1 = arch::cntpct_el0();
    while (read_u32(GRSTCTL) & GRSTCTL_CSFTRST) != 0 {
        if expired_us(t1, 100_000) {
            return false;
        }
        core::hint::spin_loop();
    }
    let t2 = arch::cntpct_el0();
    while (read_u32(GRSTCTL) & GRSTCTL_AHBIDLE) == 0 {
        if expired_us(t2, 100_000) {
            return false;
        }
        core::hint::spin_loop();
    }
    delay_ms(50);
    true
}

fn flush_fifos() {
    write_u32(GRSTCTL, GRSTCTL_TXFFLSH | GRSTCTL_TXFNUM_ALL);
    let t0 = arch::cntpct_el0();
    while (read_u32(GRSTCTL) & GRSTCTL_TXFFLSH) != 0 && !expired_us(t0, 50_000) {
        core::hint::spin_loop();
    }
    write_u32(GRSTCTL, GRSTCTL_RXFFLSH);
    let t1 = arch::cntpct_el0();
    while (read_u32(GRSTCTL) & GRSTCTL_RXFFLSH) != 0 && !expired_us(t1, 50_000) {
        core::hint::spin_loop();
    }
    delay_us(100);
}

#[allow(clippy::too_many_arguments)]
fn run_channel_dma(
    channel: usize,
    dev_addr: u8,
    ep_num: u8,
    ep_type: u32,
    is_in: bool,
    mps: u16,
    speed: u8,
    pid: &mut u8,
    buf_va: usize,
    xfer_len: usize,
    timeout_us: u64,
    abort_on_nak: bool,
) -> Result<usize, UsbError> {
    if mps == 0 || xfer_len > DMA_BUF_LEN {
        return Err(UsbError::InvalidSize);
    }
    let hc = HC_BASE + channel * HC_STRIDE;
    let mps_usize = usize::from(mps);
    let pkt_cnt = if xfer_len == 0 {
        1u32
    } else {
        u32::try_from(xfer_len.div_ceil(mps_usize)).map_err(|_| UsbError::InvalidSize)?
    };
    let dma_len = if is_in && xfer_len > 0 {
        // Round IN DMA size up to whole packets (bounded by DMA_BUF_LEN) so DWC2 never overruns.
        (usize::try_from(pkt_cnt).unwrap_or(1) * mps_usize).min(DMA_BUF_LEN)
    } else {
        xfer_len
    };
    let flush_len = dma_len.max(64).next_multiple_of(64);
    let bus_addr = to_vc_bus(buf_va)?;

    arch::cache::clean_invalidate_dcache_poc(buf_va, flush_len);

    // Clear stale channel state.
    write_u32(hc + HCINT, 0x7ff);
    write_u32(hc + HCINTMSK, 0x7ff);
    write_u32(hc + HCSPLT, 0);

    let dma_len_u32 = u32::try_from(dma_len).map_err(|_| UsbError::InvalidSize)?;
    let hctsiz = (dma_len_u32 & 0x7_ffff) | ((pkt_cnt & 0x3ff) << 19) | (u32::from(*pid & 3) << 29);
    write_u32(hc + HCTSIZ, hctsiz);
    write_u32(hc + HCDMA, bus_addr);

    let mut hcchar = u32::from(mps & 0x7ff)
        | (u32::from(ep_num & 0xf) << 11)
        | ep_type
        | HCCHAR_MC_1
        | (u32::from(dev_addr & 0x7f) << 22)
        | HCCHAR_CHENA;
    if is_in {
        hcchar |= HCCHAR_EPDIR_IN;
    }
    if speed == 2 {
        hcchar |= HCCHAR_LSPDDEV;
    }

    arch::dsb_sy();
    write_u32(hc + HCCHAR, hcchar);
    arch::dsb_sy();

    let start = arch::cntpct_el0();
    let mut halted = false;
    let mut timed_out = false;
    let mut saw_nak = false;

    loop {
        let int = read_u32(hc + HCINT);
        if (int & HCINT_CHHLTD) != 0 {
            halted = true;
            break;
        }
        if abort_on_nak && (int & HCINT_NAK) != 0 {
            saw_nak = true;
            break;
        }
        if expired_us(start, timeout_us) {
            timed_out = true;
            break;
        }
        core::hint::spin_loop();
    }

    if !halted {
        // Explicitly halt the channel and wait for CHHLTD so DMA is completely idle.
        let cur = read_u32(hc + HCCHAR);
        write_u32(hc + HCCHAR, cur | HCCHAR_CHENA | HCCHAR_CHDIS);
        let h_start = arch::cntpct_el0();
        while (read_u32(hc + HCINT) & HCINT_CHHLTD) == 0 && !expired_us(h_start, 20_000) {
            core::hint::spin_loop();
        }
    }

    let final_int = read_u32(hc + HCINT);
    let final_siz = read_u32(hc + HCTSIZ);
    write_u32(hc + HCINT, 0x7ff);

    if is_in {
        arch::cache::clean_invalidate_dcache_poc(buf_va, flush_len);
    }

    // Preserve hardware-updated DATA0/DATA1 toggle for next transfer on this endpoint.
    *pid = ((final_siz >> 29) & 3) as u8;

    if (final_int & HCINT_STALL) != 0 {
        return Err(UsbError::Stall);
    }
    if (final_int & HCINT_XFERCOMPL) != 0 {
        let rem = (final_siz & 0x7_ffff) as usize;
        let actual = if is_in {
            dma_len.saturating_sub(rem).min(xfer_len)
        } else {
            xfer_len
        };
        return Ok(actual);
    }
    if saw_nak {
        return Err(UsbError::Nak);
    }
    if timed_out {
        return Err(UsbError::Timeout);
    }
    if (final_int
        & (HCINT_AHBERR | HCINT_XACTERR | HCINT_BBLERR | HCINT_FRMOVRUN | HCINT_DATATGLERR))
        != 0
    {
        return Err(UsbError::TransferError(final_int));
    }
    Err(UsbError::TransferError(final_int))
}

fn control_transfer_locked(
    ws: &mut DmaWorkspace,
    dev_addr: u8,
    mps: u16,
    speed: u8,
    setup: SetupPacket,
    data: Option<&mut [u8]>,
) -> Result<usize, UsbError> {
    let is_in = (setup.request_type & 0x80) != 0;
    let data_len = data.as_ref().map_or(0, |d| d.len());
    if data_len > DMA_BUF_LEN {
        return Err(UsbError::InvalidSize);
    }

    // 1. SETUP stage (PID = SETUP)
    ws.setup[..8].copy_from_slice(&setup.to_bytes());
    let mut pid = PID_SETUP;
    run_channel_dma(
        0,
        dev_addr,
        0,
        HCCHAR_EPTYPE_CTRL,
        false,
        mps,
        speed,
        &mut pid,
        ws.setup.as_ptr() as usize,
        8,
        250_000,
        false,
    )?;

    // 2. Optional DATA stage (PID = DATA1)
    let mut transferred = 0usize;
    if data_len > 0 {
        if !is_in && let Some(ref src) = data {
            ws.data[..data_len].copy_from_slice(src);
        }
        let mut data_pid = PID_DATA1;
        transferred = run_channel_dma(
            0,
            dev_addr,
            0,
            HCCHAR_EPTYPE_CTRL,
            is_in,
            mps,
            speed,
            &mut data_pid,
            ws.data.as_ptr() as usize,
            data_len,
            500_000,
            false,
        )?;
        if is_in && let Some(dst) = data {
            dst[..transferred].copy_from_slice(&ws.data[..transferred]);
        }
    }

    // 3. STATUS stage (ZLP in opposite direction, PID = DATA1)
    let status_in = data_len == 0 || !is_in;
    let mut status_pid = PID_DATA1;
    run_channel_dma(
        0,
        dev_addr,
        0,
        HCCHAR_EPTYPE_CTRL,
        status_in,
        mps,
        speed,
        &mut status_pid,
        ws.setup.as_ptr() as usize,
        0,
        250_000,
        false,
    )?;

    Ok(transferred)
}

/// Perform a synchronous USB Control transfer to `dev_addr`.
///
/// # Errors
/// Returns [`UsbError`] if DWC2 is uninitialized or the transfer fails/times out.
#[allow(dead_code)]
pub fn control_transfer(
    dev_addr: u8,
    mps: u16,
    speed: u8,
    setup: SetupPacket,
    data: Option<&mut [u8]>,
) -> Result<usize, UsbError> {
    if dwc2_base() == 0 {
        return Err(UsbError::NotReady);
    }
    let mut ws = USB_LOCK.lock();
    control_transfer_locked(&mut ws, dev_addr, mps, speed, setup, data)
}

/// Perform a synchronous USB Bulk OUT transfer (updating `toggle_pid` on completion).
///
/// # Errors
/// Returns [`UsbError`] if the transfer fails or times out.
#[allow(dead_code)]
pub fn bulk_out(
    dev_addr: u8,
    ep_num: u8,
    mps: u16,
    speed: u8,
    toggle_pid: &mut u8,
    src: &[u8],
) -> Result<usize, UsbError> {
    if dwc2_base() == 0 {
        return Err(UsbError::NotReady);
    }
    if src.len() > DMA_BUF_LEN {
        return Err(UsbError::InvalidSize);
    }
    let mut ws = USB_LOCK.lock();
    ws.data[..src.len()].copy_from_slice(src);
    run_channel_dma(
        1,
        dev_addr,
        ep_num,
        HCCHAR_EPTYPE_BULK,
        false,
        mps,
        speed,
        toggle_pid,
        ws.data.as_ptr() as usize,
        src.len(),
        250_000,
        false,
    )
}

/// Poll a USB Bulk IN endpoint (`timeout_us`, returning `Ok(0)` on NAK/no-data).
///
/// # Errors
/// Returns [`UsbError`] on STALL or bus errors (NAK/timeout return `Ok(0)`).
#[allow(dead_code)]
pub fn bulk_in_poll(
    dev_addr: u8,
    ep_num: u8,
    mps: u16,
    speed: u8,
    toggle_pid: &mut u8,
    dst: &mut [u8],
    timeout_us: u64,
) -> Result<usize, UsbError> {
    if dwc2_base() == 0 {
        return Err(UsbError::NotReady);
    }
    let max_len = dst.len().min(DMA_BUF_LEN);
    let ws = USB_LOCK.lock();
    match run_channel_dma(
        2,
        dev_addr,
        ep_num,
        HCCHAR_EPTYPE_BULK,
        true,
        mps,
        speed,
        toggle_pid,
        ws.data.as_ptr() as usize,
        max_len,
        timeout_us,
        true,
    ) {
        Ok(n) => {
            dst[..n].copy_from_slice(&ws.data[..n]);
            Ok(n)
        }
        Err(UsbError::Nak | UsbError::Timeout) => Ok(0),
        Err(err) => Err(err),
    }
}

fn parse_config_endpoints(cfg: &[u8]) -> (u8, u16, u8, u16) {
    let (mut bulk_in, mut bulk_in_mps) = (0u8, 0u16);
    let (mut bulk_out, mut bulk_out_mps) = (0u8, 0u16);
    let mut i = 0usize;
    while i + 2 <= cfg.len() {
        let len = cfg[i] as usize;
        let dtype = cfg[i + 1];
        if len < 2 || i + len > cfg.len() {
            break;
        }
        // Endpoint descriptor (type 5, len >= 7)
        if dtype == 5 && len >= 7 {
            let ep_addr = cfg[i + 2];
            let attrs = cfg[i + 3] & 0x3;
            let mps = u16::from_le_bytes([cfg[i + 4], cfg[i + 5]]) & 0x7ff;
            if attrs == 2 {
                // Bulk endpoint
                if (ep_addr & 0x80) != 0 && bulk_in == 0 {
                    bulk_in = ep_addr & 0x0f;
                    bulk_in_mps = mps;
                } else if (ep_addr & 0x80) == 0 && bulk_out == 0 {
                    bulk_out = ep_addr & 0x0f;
                    bulk_out_mps = mps;
                }
            }
        }
        i += len;
    }
    (bulk_in, bulk_in_mps, bulk_out, bulk_out_mps)
}

#[allow(clippy::too_many_lines)]
fn enumerate_device(
    ws: &mut DmaWorkspace,
    new_addr: u8,
    speed: u8,
) -> Result<UsbDeviceInfo, UsbError> {
    let initial_mps = if speed == 2 { 8 } else { 64 };
    let mut dev_desc = [0u8; 18];

    // Read first 8 bytes at address 0 to discover bMaxPacketSize0.
    control_transfer_locked(
        ws,
        0,
        initial_mps,
        speed,
        SetupPacket {
            request_type: 0x80,
            request: 6, // GET_DESCRIPTOR
            value: 0x0100,
            index: 0,
            length: 8,
        },
        Some(&mut dev_desc[..8]),
    )?;
    let ep0_mps = u16::from(dev_desc[7]).max(8);

    // Assign USB address.
    control_transfer_locked(
        ws,
        0,
        ep0_mps,
        speed,
        SetupPacket {
            request_type: 0x00,
            request: 5, // SET_ADDRESS
            value: u16::from(new_addr),
            index: 0,
            length: 0,
        },
        None,
    )?;
    delay_ms(10);

    // Read full 18-byte device descriptor at new address.
    control_transfer_locked(
        ws,
        new_addr,
        ep0_mps,
        speed,
        SetupPacket {
            request_type: 0x80,
            request: 6,
            value: 0x0100,
            index: 0,
            length: 18,
        },
        Some(&mut dev_desc),
    )?;

    let vendor_id = u16::from_le_bytes([dev_desc[8], dev_desc[9]]);
    let product_id = u16::from_le_bytes([dev_desc[10], dev_desc[11]]);
    let class = dev_desc[4];

    // Read configuration descriptor header (9 bytes) then full config descriptor.
    let mut cfg_hdr = [0u8; 9];
    control_transfer_locked(
        ws,
        new_addr,
        ep0_mps,
        speed,
        SetupPacket {
            request_type: 0x80,
            request: 6,
            value: 0x0200,
            index: 0,
            length: 9,
        },
        Some(&mut cfg_hdr),
    )?;
    let total_len = usize::from(u16::from_le_bytes([cfg_hdr[2], cfg_hdr[3]])).min(256);
    let config_val = cfg_hdr[5].max(1);
    let mut cfg_buf = [0u8; 256];
    let n = control_transfer_locked(
        ws,
        new_addr,
        ep0_mps,
        speed,
        SetupPacket {
            request_type: 0x80,
            request: 6,
            value: 0x0200,
            index: 0,
            length: u16::try_from(total_len).unwrap_or(9),
        },
        Some(&mut cfg_buf[..total_len]),
    )?;
    let (bulk_in_ep, bulk_in_mps, bulk_out_ep, bulk_out_mps) =
        parse_config_endpoints(&cfg_buf[..n]);

    // Select configuration 1.
    control_transfer_locked(
        ws,
        new_addr,
        ep0_mps,
        speed,
        SetupPacket {
            request_type: 0x00,
            request: 9, // SET_CONFIGURATION
            value: u16::from(config_val),
            index: 0,
            length: 0,
        },
        None,
    )?;
    delay_ms(5);

    Ok(UsbDeviceInfo {
        address: new_addr,
        speed,
        vendor_id,
        product_id,
        class,
        ep0_mps,
        bulk_in_ep,
        bulk_in_mps,
        bulk_out_ep,
        bulk_out_mps,
    })
}

#[allow(clippy::too_many_lines)]
fn enumerate_hub(
    ws: &mut DmaWorkspace,
    hub: UsbDeviceInfo,
    next_addr: &mut u8,
) -> Vec<UsbDeviceInfo> {
    let mut found = Vec::new();
    let mut hub_desc = [0u8; 9];
    if control_transfer_locked(
        ws,
        hub.address,
        hub.ep0_mps,
        hub.speed,
        SetupPacket {
            request_type: 0xa0,
            request: 6, // GET_DESCRIPTOR (HUB)
            value: 0x2900,
            index: 0,
            length: 9,
        },
        Some(&mut hub_desc),
    )
    .is_err()
    {
        return found;
    }

    let num_ports = hub_desc[2].min(8);
    let pwr_good_ms = u64::from(hub_desc[5]).saturating_mul(2).max(50);

    // Power on all downstream hub ports.
    for port in 1..=num_ports {
        let _ = control_transfer_locked(
            ws,
            hub.address,
            hub.ep0_mps,
            hub.speed,
            SetupPacket {
                request_type: 0x23,
                request: 3, // SET_FEATURE
                value: 8,   // PORT_POWER
                index: u16::from(port),
                length: 0,
            },
            None,
        );
    }
    delay_ms(pwr_good_ms.max(100));

    for port in 1..=num_ports {
        let mut status = [0u8; 4];
        if control_transfer_locked(
            ws,
            hub.address,
            hub.ep0_mps,
            hub.speed,
            SetupPacket {
                request_type: 0xa3,
                request: 0, // GET_STATUS
                value: 0,
                index: u16::from(port),
                length: 4,
            },
            Some(&mut status),
        )
        .is_err()
        {
            continue;
        }
        let port_sts = u16::from_le_bytes([status[0], status[1]]);
        if (port_sts & 0x0001) == 0 {
            continue; // Nothing connected on this port.
        }

        // Reset downstream port.
        let _ = control_transfer_locked(
            ws,
            hub.address,
            hub.ep0_mps,
            hub.speed,
            SetupPacket {
                request_type: 0x23,
                request: 3, // SET_FEATURE
                value: 4,   // PORT_RESET
                index: u16::from(port),
                length: 0,
            },
            None,
        );
        delay_ms(60);

        // Wait for port enable and clear reset/connection change bits.
        let mut enabled_speed = None;
        for _ in 0..10 {
            if control_transfer_locked(
                ws,
                hub.address,
                hub.ep0_mps,
                hub.speed,
                SetupPacket {
                    request_type: 0xa3,
                    request: 0,
                    value: 0,
                    index: u16::from(port),
                    length: 4,
                },
                Some(&mut status),
            )
            .is_ok()
            {
                let ps = u16::from_le_bytes([status[0], status[1]]);
                if (ps & 0x0010) == 0 && (ps & 0x0002) != 0 {
                    // Port speed: bit 10 = High Speed, bit 9 = Low Speed, else Full Speed.
                    let spd = if (ps & 0x0400) != 0 {
                        0
                    } else if (ps & 0x0200) != 0 {
                        2
                    } else {
                        1
                    };
                    enabled_speed = Some(spd);
                    break;
                }
            }
            delay_ms(10);
        }
        for feature in [16u16, 20u16] {
            let _ = control_transfer_locked(
                ws,
                hub.address,
                hub.ep0_mps,
                hub.speed,
                SetupPacket {
                    request_type: 0x23,
                    request: 1, // CLEAR_FEATURE
                    value: feature,
                    index: u16::from(port),
                    length: 0,
                },
                None,
            );
        }

        let Some(spd) = enabled_speed else {
            continue;
        };
        // Only High-Speed downstream devices can be enumerated directly without split transactions.
        if spd != 0 {
            kprintln!("usb: hub port={port} non-HS device (speed={spd}), skipping for now");
            continue;
        }
        let addr = *next_addr;
        match enumerate_device(ws, addr, spd) {
            Ok(dev) => {
                *next_addr = next_addr.saturating_add(1);
                kprintln!(
                    "usb: port={port} addr={} vid={:#06x} pid={:#06x} class={:#04x} bulk_in={}({}) bulk_out={}({})",
                    dev.address,
                    dev.vendor_id,
                    dev.product_id,
                    dev.class,
                    dev.bulk_in_ep,
                    dev.bulk_in_mps,
                    dev.bulk_out_ep,
                    dev.bulk_out_mps
                );
                found.push(dev);
            }
            Err(err) => {
                kprintln!("usb: hub port={port} enumeration error: {err:?}");
            }
        }
    }
    found
}

/// Initialize the BCM2837 Synopsys DWC2 USB 2.0 Host Controller and enumerate attached devices.
pub fn init(dwc2_pa: u64) {
    let pa = if dwc2_pa == 0 {
        DEFAULT_DWC2_BASE
    } else {
        dwc2_pa
    };
    DWC2_VA.store(mm::phys_to_virt(pa), Ordering::Release);

    let snpsid = read_u32(GSNPSID);
    if (snpsid & 0xffff_0000) != 0x4f54_0000 {
        kprintln!("usb: DWC2 not present (GSNPSID={snpsid:#010x})");
        DWC2_VA.store(0, Ordering::Release);
        return;
    }

    // Configure UTMI+ 8-bit HS PHY and force host mode before core reset.
    let mut gusbcfg = read_u32(GUSBCFG);
    gusbcfg &= !(GUSBCFG_PHYIF | GUSBCFG_ULPI_UTMI_SEL | GUSBCFG_PHYSEL | GUSBCFG_FDMOD);
    gusbcfg &= !(GUSBCFG_SRPCAP | GUSBCFG_HNPCAP);
    gusbcfg |= GUSBCFG_FHMOD;
    write_u32(GUSBCFG, gusbcfg);
    delay_ms(30);

    if !core_soft_reset() {
        kprintln!("usb: DWC2 core soft reset timed out");
        DWC2_VA.store(0, Ordering::Release);
        return;
    }

    // Re-apply host mode and PHY settings after reset.
    let mut gusbcfg = read_u32(GUSBCFG);
    gusbcfg &= !(GUSBCFG_PHYIF | GUSBCFG_ULPI_UTMI_SEL | GUSBCFG_PHYSEL | GUSBCFG_FDMOD);
    gusbcfg &= !(GUSBCFG_SRPCAP | GUSBCFG_HNPCAP);
    gusbcfg |= GUSBCFG_FHMOD;
    write_u32(GUSBCFG, gusbcfg);
    delay_ms(30);

    // Enable internal DMA mode (polling-driven transfers).
    write_u32(GINTMSK, 0);
    write_u32(GINTSTS, u32::MAX);
    write_u32(GAHBCFG, GAHBCFG_DMAEN | GAHBCFG_HBSTLEN_INCR4);

    // Configure host clock (30/60 MHz HS/FS) and FIFO partitioning (1024 + 1024 + 1024 words).
    write_u32(HCFG, 0);
    write_u32(GRXFSIZ, 1024);
    write_u32(GNPTXFSIZ, (1024 << 16) | 1024);
    write_u32(HPTXFSIZ, (1024 << 16) | 2048);
    flush_fifos();

    // Power on root port (preserving W1C bits).
    let hprt = read_u32(HPRT) & !HPRT_W1C_MASK;
    write_u32(HPRT, hprt | HPRT_PRTPWR);

    // Wait up to 250 ms for root device connection (onboard LAN9514 hub on Pi 3 B).
    let t0 = arch::cntpct_el0();
    while (read_u32(HPRT) & HPRT_PRTCONNSTS) == 0 {
        if expired_us(t0, 250_000) {
            kprintln!("usb: DWC2 ready (id={snpsid:#x}), no root device connected");
            return;
        }
        delay_ms(5);
    }

    // Issue 60 ms USB bus reset on root port.
    let hprt = read_u32(HPRT) & !HPRT_W1C_MASK;
    write_u32(HPRT, hprt | HPRT_PRTRST);
    delay_ms(60);
    let hprt = read_u32(HPRT) & !HPRT_W1C_MASK;
    write_u32(HPRT, hprt & !HPRT_PRTRST);
    delay_ms(20);

    let hprt = read_u32(HPRT);
    let root_speed = ((hprt >> 17) & 3) as u8;
    let enabled = (hprt & HPRT_PRTENA) != 0;
    kprintln!("usb: DWC2 id={snpsid:#x} root_enabled={enabled} speed={root_speed}");
    if !enabled {
        return;
    }

    let mut discovered = Vec::new();
    {
        let mut ws = USB_LOCK.lock();
        let mut next_addr = 2u8;
        match enumerate_device(&mut ws, 1, root_speed) {
            Ok(root_dev) => {
                kprintln!(
                    "usb: root addr=1 vid={:#06x} pid={:#06x} class={:#04x}",
                    root_dev.vendor_id,
                    root_dev.product_id,
                    root_dev.class
                );
                discovered.push(root_dev);
                if root_dev.class == 0x09 {
                    let children = enumerate_hub(&mut ws, root_dev, &mut next_addr);
                    discovered.extend(children);
                }
            }
            Err(err) => {
                kprintln!("usb: root device enumeration error: {err:?}");
            }
        }
    }
    *DEVICES.lock() = discovered;
}

/// Find the first enumerated USB device matching `(vendor_id, product_id)`.
#[must_use]
#[allow(dead_code)]
pub fn find_device(vendor_id: u16, product_id: u16) -> Option<UsbDeviceInfo> {
    DEVICES
        .lock()
        .iter()
        .copied()
        .find(|d| d.vendor_id == vendor_id && d.product_id == product_id)
}
