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

use crate::{arch, kprintln, mm, sync::SpinLock};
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
const HFNUM: usize = 0x408;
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
const HCCHAR_EPTYPE_BULK: u32 = 2 << 18;
const HCCHAR_EPTYPE_INTR: u32 = 3 << 18;
const HCCHAR_MC_1: u32 = 1 << 20;
const HCCHAR_ODDFRM: u32 = 1 << 29;
const HCCHAR_CHDIS: u32 = 1 << 30;
const HCCHAR_CHENA: u32 = 1 << 31;

// HCSPLT bits
const HCSPLT_XACTPOS_ALL: u32 = 3 << 14;
const HCSPLT_COMPSPLT: u32 = 1 << 16;
const HCSPLT_SPLTENA: u32 = 1 << 31;

// HCINT bits
const HCINT_XFERCOMPL: u32 = 1 << 0;
const HCINT_CHHLTD: u32 = 1 << 1;
const HCINT_AHBERR: u32 = 1 << 2;
const HCINT_STALL: u32 = 1 << 3;
const HCINT_NAK: u32 = 1 << 4;
const HCINT_ACK: u32 = 1 << 5;
const HCINT_NYET: u32 = 1 << 6;
const HCINT_XACTERR: u32 = 1 << 7;
const HCINT_BBLERR: u32 = 1 << 8;
const HCINT_FRMOVRUN: u32 = 1 << 9;
const HCINT_DATATGLERR: u32 = 1 << 10;

/// USB PID encodings used in `HCTSIZ[30:29]`.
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

/// High-Speed hub Transaction Translator coordinates for a Full- or Low-Speed child device.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SplitInfo {
    pub hub_addr: u8,
    pub hub_port: u8,
}

/// Discovered USB HID Boot Protocol interface and Interrupt IN endpoint.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HidEndpointInfo {
    pub iface_num: u8,
    /// `1` = Boot Keyboard, `2` = Boot Mouse.
    pub protocol: u8,
    pub ep_num: u8,
    pub mps: u16,
    pub interval_ms: u8,
}

/// Discovered USB device descriptor summary, bulk endpoints, and HID boot endpoints.
#[derive(Debug, Clone, Copy)]
pub struct UsbDeviceInfo {
    pub address: u8,
    pub speed: u8,
    pub split: Option<SplitInfo>,
    pub vendor_id: u16,
    pub product_id: u16,
    pub class: u8,
    pub ep0_mps: u16,
    pub bulk_in_ep: u8,
    pub bulk_in_mps: u16,
    pub bulk_out_ep: u8,
    pub bulk_out_mps: u16,
    pub hid_interfaces: [Option<HidEndpointInfo>; 2],
    pub has_msc: bool,
    pub has_uac: bool,
    pub uac_iface: u8,
    pub uac_alt: u8,
    pub uac_ep: u8,
    pub uac_mps: u16,
}

/// Hotplug changes detected on downstream LAN9514 hub ports.
pub struct HotplugEvent {
    pub detached_ports: Vec<u8>,
    pub attached: Vec<UsbDeviceInfo>,
}

struct HubState {
    hub: UsbDeviceInfo,
    num_ports: u8,
    next_addr: u8,
    port_addrs: [u8; 9],
}

/// Errors returned by synchronous DWC2 USB transfers.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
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
    split_pkt: [u8; 64],
    data: [u8; DMA_BUF_LEN],
}

static DWC2_VA: AtomicUsize = AtomicUsize::new(0);
static USB_LOCK: SpinLock<DmaWorkspace> = SpinLock::new(DmaWorkspace {
    setup: [0; 64],
    split_pkt: [0; 64],
    data: [0; DMA_BUF_LEN],
});
static DEVICES: SpinLock<Vec<UsbDeviceInfo>> = SpinLock::new(Vec::new());
static HUB_STATE: SpinLock<Option<HubState>> = SpinLock::new(None);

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

#[allow(clippy::too_many_arguments, clippy::too_many_lines)]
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
    if ep_type == HCCHAR_EPTYPE_INTR && (read_u32(HFNUM).wrapping_add(1) & 1) != 0 {
        hcchar |= HCCHAR_ODDFRM;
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

fn wait_channel_halt(hc: usize, timeout_us: u64) -> (u32, u32, bool) {
    let start = arch::cntpct_el0();
    let mut halted = false;
    while !expired_us(start, timeout_us) {
        let int = read_u32(hc + HCINT);
        if (int & HCINT_CHHLTD) != 0 {
            halted = true;
            break;
        }
        core::hint::spin_loop();
    }
    if !halted {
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
    (final_int, final_siz, halted)
}

#[allow(clippy::too_many_arguments, clippy::too_many_lines)]
fn run_split_packet_dma(
    channel: usize,
    dev_addr: u8,
    ep_num: u8,
    ep_type: u32,
    is_in: bool,
    mps: u16,
    speed: u8,
    split: SplitInfo,
    pid: &mut u8,
    pkt_buf: &mut [u8; 64],
    pkt_len: usize,
    timeout_us: u64,
    abort_on_nak: bool,
) -> Result<usize, UsbError> {
    if mps == 0 || pkt_len > usize::from(mps) || pkt_len > 64 {
        return Err(UsbError::InvalidSize);
    }
    let hc = HC_BASE + channel * HC_STRIDE;
    let buf_va = pkt_buf.as_ptr() as usize;
    let bus_addr = to_vc_bus(buf_va)?;
    let is_periodic = ep_type == HCCHAR_EPTYPE_INTR;
    let hcsplt_start = HCSPLT_SPLTENA
        | HCSPLT_XACTPOS_ALL
        | (u32::from(split.hub_addr & 0x7f) << 7)
        | u32::from(split.hub_port & 0x7f);
    let hcsplt_comp = hcsplt_start | HCSPLT_COMPSPLT;

    let build_hcchar = || {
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
        if is_periodic && (read_u32(HFNUM).wrapping_add(1) & 1) != 0 {
            hcchar |= HCCHAR_ODDFRM;
        }
        hcchar
    };

    let deadline = arch::cntpct_el0();
    let mut err_retries = 0u32;

    loop {
        if expired_us(deadline, timeout_us) {
            return Err(UsbError::Timeout);
        }

        // Phase 1: Start-Split (SSPLIT).
        // USB 2.0 periodic split transactions must start in microframes 0..=3 so
        // Complete-Splits finish before the 1 ms frame boundary (microframe 7).
        if is_periodic {
            let uf_t0 = arch::cntpct_el0();
            while (read_u32(HFNUM).wrapping_add(1) & 7) > 3 && !expired_us(uf_t0, 1_500) {
                core::hint::spin_loop();
            }
        }
        if !is_in && pkt_len > 0 {
            arch::cache::clean_invalidate_dcache_poc(buf_va, 64);
        }
        let ssplit_bytes = if is_in {
            0u32
        } else {
            u32::try_from(pkt_len).unwrap_or(0)
        };
        write_u32(hc + HCINT, 0x7ff);
        write_u32(hc + HCINTMSK, 0x7ff);
        write_u32(hc + HCSPLT, hcsplt_start);
        write_u32(
            hc + HCTSIZ,
            (ssplit_bytes & 0x7_ffff) | (1 << 19) | (u32::from(*pid & 3) << 29),
        );
        write_u32(hc + HCDMA, bus_addr);
        arch::dsb_sy();
        write_u32(hc + HCCHAR, build_hcchar());
        arch::dsb_sy();

        let (sint, _, shalted) = wait_channel_halt(hc, 15_000);
        if !shalted {
            return Err(UsbError::Timeout);
        }
        if (sint & HCINT_STALL) != 0 {
            return Err(UsbError::Stall);
        }
        if (sint & (HCINT_NAK | HCINT_NYET | HCINT_FRMOVRUN)) != 0 {
            if abort_on_nak {
                return Err(UsbError::Nak);
            }
            delay_us(150);
            continue;
        }
        if (sint & (HCINT_AHBERR | HCINT_BBLERR | HCINT_XACTERR | HCINT_DATATGLERR)) != 0 {
            err_retries += 1;
            if err_retries >= 4 {
                return Err(UsbError::TransferError(sint));
            }
            delay_us(200);
            continue;
        }
        if !is_periodic && (sint & (HCINT_ACK | HCINT_XFERCOMPL)) == 0 {
            err_retries += 1;
            if err_retries >= 4 {
                return Err(UsbError::TransferError(sint));
            }
            delay_us(150);
            continue;
        }

        // Wait at least one microframe before Complete-Split for periodic transactions.
        if is_periodic {
            let ssplit_fr = read_u32(HFNUM) & 0x3fff;
            let wait_t0 = arch::cntpct_el0();
            while (read_u32(HFNUM) & 0x3fff) == ssplit_fr && !expired_us(wait_t0, 400) {
                core::hint::spin_loop();
            }
        }

        // Phase 2: Complete-Split (CSPLIT), retrying on NYET while hub TT finishes FS/LS packet.
        let mut retry_ssplit = false;
        let mut csplit_nyets = 0u32;
        while csplit_nyets < 24 {
            if expired_us(deadline, timeout_us) {
                return Err(UsbError::Timeout);
            }
            if is_in {
                arch::cache::clean_invalidate_dcache_poc(buf_va, 64);
            }
            let csplit_bytes = if is_in && pkt_len > 0 {
                u32::from(mps)
            } else {
                0u32
            };
            write_u32(hc + HCINT, 0x7ff);
            write_u32(hc + HCINTMSK, 0x7ff);
            write_u32(hc + HCSPLT, hcsplt_comp);
            write_u32(
                hc + HCTSIZ,
                (csplit_bytes & 0x7_ffff) | (1 << 19) | (u32::from(*pid & 3) << 29),
            );
            write_u32(hc + HCDMA, bus_addr);
            arch::dsb_sy();
            write_u32(hc + HCCHAR, build_hcchar());
            arch::dsb_sy();

            let (cint, csiz, chalted) = wait_channel_halt(hc, 15_000);
            if is_in {
                arch::cache::clean_invalidate_dcache_poc(buf_va, 64);
            }
            if !chalted {
                return Err(UsbError::Timeout);
            }
            if (cint & HCINT_STALL) != 0 {
                return Err(UsbError::Stall);
            }
            if (cint & HCINT_XFERCOMPL) != 0 {
                if *pid == PID_DATA0 {
                    *pid = PID_DATA1;
                } else if *pid == PID_DATA1 {
                    *pid = PID_DATA0;
                }
                let rem = (csiz & 0x7_ffff) as usize;
                let actual = if is_in {
                    usize::try_from(csplit_bytes)
                        .unwrap_or(0)
                        .saturating_sub(rem)
                        .min(pkt_len)
                } else {
                    pkt_len
                };
                return Ok(actual);
            }
            if (cint & HCINT_NYET) != 0 {
                csplit_nyets += 1;
                if is_periodic {
                    let cur_fr = read_u32(HFNUM) & 0x3fff;
                    let w0 = arch::cntpct_el0();
                    while (read_u32(HFNUM) & 0x3fff) == cur_fr && !expired_us(w0, 300) {
                        core::hint::spin_loop();
                    }
                } else {
                    delay_us(130);
                }
                continue;
            }
            if (cint & HCINT_NAK) != 0 {
                if abort_on_nak {
                    return Err(UsbError::Nak);
                }
                retry_ssplit = true;
                break;
            }
            if (cint & HCINT_FRMOVRUN) != 0 {
                if abort_on_nak {
                    return Err(UsbError::Nak);
                }
                retry_ssplit = true;
                break;
            }
            if (cint & (HCINT_AHBERR | HCINT_BBLERR | HCINT_XACTERR | HCINT_DATATGLERR)) != 0 {
                err_retries += 1;
                if err_retries >= 4 {
                    return Err(UsbError::TransferError(cint));
                }
                retry_ssplit = true;
                break;
            }
            retry_ssplit = true;
            break;
        }

        if abort_on_nak && !retry_ssplit {
            return Err(UsbError::Nak);
        }
        delay_us(200);
    }
}

#[allow(clippy::too_many_arguments)]
fn run_split_transfer_dma(
    channel: usize,
    dev_addr: u8,
    ep_num: u8,
    ep_type: u32,
    is_in: bool,
    mps: u16,
    speed: u8,
    split: SplitInfo,
    pid: &mut u8,
    pkt_buf: &mut [u8; 64],
    data: &mut [u8],
    timeout_us: u64,
    abort_on_nak: bool,
) -> Result<usize, UsbError> {
    if data.is_empty() {
        return run_split_packet_dma(
            channel,
            dev_addr,
            ep_num,
            ep_type,
            is_in,
            mps,
            speed,
            split,
            pid,
            pkt_buf,
            0,
            timeout_us,
            abort_on_nak,
        );
    }
    let mps_usize = usize::from(mps).clamp(1, 64);
    let mut offset = 0usize;
    while offset < data.len() {
        let chunk = (data.len() - offset).min(mps_usize);
        if !is_in {
            pkt_buf[..chunk].copy_from_slice(&data[offset..offset + chunk]);
        }
        let n = run_split_packet_dma(
            channel,
            dev_addr,
            ep_num,
            ep_type,
            is_in,
            mps,
            speed,
            split,
            pid,
            pkt_buf,
            chunk,
            timeout_us,
            abort_on_nak,
        )?;
        if is_in {
            data[offset..offset + n].copy_from_slice(&pkt_buf[..n]);
        }
        offset += n;
        if is_in && n < mps_usize {
            break;
        }
    }
    Ok(offset)
}

#[allow(clippy::too_many_arguments, clippy::too_many_lines)]
fn control_transfer_locked(
    ws: &mut DmaWorkspace,
    dev_addr: u8,
    mps: u16,
    speed: u8,
    split: Option<SplitInfo>,
    setup: SetupPacket,
    data: Option<&mut [u8]>,
) -> Result<usize, UsbError> {
    let is_in = (setup.request_type & 0x80) != 0;
    let data_len = data.as_ref().map_or(0, |d| d.len());
    if data_len > DMA_BUF_LEN {
        return Err(UsbError::InvalidSize);
    }

    // 1. SETUP stage (PID = SETUP)
    let setup_bytes = setup.to_bytes();
    let mut pid = PID_SETUP;
    if let Some(sp) = split {
        ws.split_pkt[..8].copy_from_slice(&setup_bytes);
        run_split_packet_dma(
            0,
            dev_addr,
            0,
            HCCHAR_EPTYPE_CTRL,
            false,
            mps,
            speed,
            sp,
            &mut pid,
            &mut ws.split_pkt,
            8,
            250_000,
            false,
        )?;
    } else {
        ws.setup[..8].copy_from_slice(&setup_bytes);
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
    }

    // 2. Optional DATA stage (PID = DATA1)
    let mut transferred = 0usize;
    if data_len > 0 {
        let mut data_pid = PID_DATA1;
        if let Some(sp) = split {
            if let Some(buf) = data {
                transferred = run_split_transfer_dma(
                    0,
                    dev_addr,
                    0,
                    HCCHAR_EPTYPE_CTRL,
                    is_in,
                    mps,
                    speed,
                    sp,
                    &mut data_pid,
                    &mut ws.split_pkt,
                    buf,
                    500_000,
                    false,
                )?;
            }
        } else {
            if !is_in && let Some(ref src) = data {
                ws.data[..data_len].copy_from_slice(src);
            }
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
    }

    // 3. STATUS stage (ZLP in opposite direction, PID = DATA1)
    let status_in = data_len == 0 || !is_in;
    let mut status_pid = PID_DATA1;
    if let Some(sp) = split {
        run_split_packet_dma(
            0,
            dev_addr,
            0,
            HCCHAR_EPTYPE_CTRL,
            status_in,
            mps,
            speed,
            sp,
            &mut status_pid,
            &mut ws.split_pkt,
            0,
            250_000,
            false,
        )?;
    } else {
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
    }

    Ok(transferred)
}

/// Perform a synchronous USB Control transfer to `dev_addr`.
///
/// # Errors
/// Returns [`UsbError`] if DWC2 is uninitialized or the transfer fails/times out.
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
    control_transfer_locked(&mut ws, dev_addr, mps, speed, None, setup, data)
}

/// Perform a synchronous USB Bulk OUT transfer (updating `toggle_pid` on completion).
///
/// # Errors
/// Returns [`UsbError`] if the transfer fails or times out.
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

const ASYNC_RX_LEN: usize = 2048;
const ASYNC_RX_CHANNEL: usize = 4;

#[repr(C, align(64))]
struct AlignedRxBuf([u8; ASYNC_RX_LEN]);

static ASYNC_RX_BUF: SpinLock<AlignedRxBuf> = SpinLock::new(AlignedRxBuf([0; ASYNC_RX_LEN]));

fn async_rx_geom(mps: u16) -> (u32, usize) {
    let mps_usize = usize::from(mps.max(1));
    let pkt_cnt = (ASYNC_RX_LEN / mps_usize).max(1);
    let dma_len = (pkt_cnt * mps_usize).min(ASYNC_RX_LEN);
    (u32::try_from(pkt_cnt).unwrap_or(1), dma_len)
}

fn start_bulk_in_async_locked(
    buf: &mut AlignedRxBuf,
    dev_addr: u8,
    ep_num: u8,
    mps: u16,
    speed: u8,
    toggle_pid: u8,
) -> Result<(), UsbError> {
    if mps == 0 {
        return Err(UsbError::InvalidSize);
    }
    let (pkt_cnt, dma_len) = async_rx_geom(mps);
    let buf_va = buf.0.as_ptr() as usize;
    let bus_addr = to_vc_bus(buf_va)?;
    arch::cache::clean_invalidate_dcache_poc(buf_va, ASYNC_RX_LEN);

    let hc = HC_BASE + ASYNC_RX_CHANNEL * HC_STRIDE;
    write_u32(hc + HCINT, 0x7ff);
    write_u32(hc + HCINTMSK, 0x7ff);
    write_u32(hc + HCSPLT, 0);

    let dma_len_u32 = u32::try_from(dma_len).map_err(|_| UsbError::InvalidSize)?;
    let hctsiz =
        (dma_len_u32 & 0x7_ffff) | ((pkt_cnt & 0x3ff) << 19) | (u32::from(toggle_pid & 3) << 29);
    write_u32(hc + HCTSIZ, hctsiz);
    write_u32(hc + HCDMA, bus_addr);

    let mut hcchar = u32::from(mps & 0x7ff)
        | (u32::from(ep_num & 0xf) << 11)
        | HCCHAR_EPTYPE_BULK
        | HCCHAR_MC_1
        | (u32::from(dev_addr & 0x7f) << 22)
        | HCCHAR_EPDIR_IN
        | HCCHAR_CHENA;
    if speed == 2 {
        hcchar |= HCCHAR_LSPDDEV;
    }
    arch::dsb_sy();
    write_u32(hc + HCCHAR, hcchar);
    arch::dsb_sy();
    Ok(())
}

/// Arm dedicated DWC2 Channel 4 with a persistent non-blocking Bulk IN DMA transfer.
///
/// # Errors
/// Returns [`UsbError`] if DWC2 is uninitialized or parameters are invalid.
pub fn start_bulk_in_async(
    dev_addr: u8,
    ep_num: u8,
    mps: u16,
    speed: u8,
    toggle_pid: u8,
) -> Result<(), UsbError> {
    if dwc2_base() == 0 {
        return Err(UsbError::NotReady);
    }
    let mut buf = ASYNC_RX_BUF.lock();
    start_bulk_in_async_locked(&mut buf, dev_addr, ep_num, mps, speed, toggle_pid)
}

/// Poll dedicated DWC2 Channel 4 without halting on NAK, re-arming automatically on completion.
///
/// # Errors
/// Returns [`UsbError`] on STALL or bus transfer errors.
pub fn poll_bulk_in_async(
    dev_addr: u8,
    ep_num: u8,
    mps: u16,
    speed: u8,
    toggle_pid: &mut u8,
    dst: &mut [u8],
) -> Result<usize, UsbError> {
    if dwc2_base() == 0 {
        return Err(UsbError::NotReady);
    }
    let mut buf = ASYNC_RX_BUF.lock();
    let hc = HC_BASE + ASYNC_RX_CHANNEL * HC_STRIDE;
    let int = read_u32(hc + HCINT);

    if (int & HCINT_XFERCOMPL) != 0 {
        let siz = read_u32(hc + HCTSIZ);
        arch::cache::clean_invalidate_dcache_poc(buf.0.as_ptr() as usize, ASYNC_RX_LEN);
        let (_, dma_len) = async_rx_geom(mps);
        let rem = (siz & 0x7_ffff) as usize;
        let actual = dma_len.saturating_sub(rem).min(dst.len());
        *toggle_pid = ((siz >> 29) & 3) as u8;
        dst[..actual].copy_from_slice(&buf.0[..actual]);
        let _ = start_bulk_in_async_locked(&mut buf, dev_addr, ep_num, mps, speed, *toggle_pid);
        return Ok(actual);
    }

    if (int & HCINT_STALL) != 0 {
        write_u32(hc + HCINT, 0x7ff);
        return Err(UsbError::Stall);
    }

    if (int & (HCINT_AHBERR | HCINT_XACTERR | HCINT_BBLERR | HCINT_DATATGLERR)) != 0 {
        write_u32(hc + HCINT, 0x7ff);
        let _ = start_bulk_in_async_locked(&mut buf, dev_addr, ep_num, mps, speed, *toggle_pid);
        return Err(UsbError::TransferError(int));
    }

    if (read_u32(hc + HCCHAR) & HCCHAR_CHENA) == 0 {
        let _ = start_bulk_in_async_locked(&mut buf, dev_addr, ep_num, mps, speed, *toggle_pid);
    }
    Ok(0)
}

/// Poll a USB Interrupt IN endpoint (direct or split transaction), returning `Ok(0)` on NAK.
///
/// # Errors
/// Returns [`UsbError`] on STALL, timeout, or bus errors (NAK returns `Ok(0)`).
#[allow(clippy::too_many_arguments)]
pub fn interrupt_in_poll(
    dev_addr: u8,
    ep_num: u8,
    mps: u16,
    speed: u8,
    split: Option<SplitInfo>,
    toggle_pid: &mut u8,
    dst: &mut [u8],
) -> Result<usize, UsbError> {
    if dwc2_base() == 0 {
        return Err(UsbError::NotReady);
    }
    let max_len = dst.len().min(64);
    let mut ws = USB_LOCK.lock();
    let res = if let Some(sp) = split {
        run_split_packet_dma(
            3,
            dev_addr,
            ep_num,
            HCCHAR_EPTYPE_INTR,
            true,
            mps,
            speed,
            sp,
            toggle_pid,
            &mut ws.split_pkt,
            max_len,
            15_000,
            true,
        )
        .inspect(|&n| {
            dst[..n].copy_from_slice(&ws.split_pkt[..n]);
        })
    } else {
        run_channel_dma(
            3,
            dev_addr,
            ep_num,
            HCCHAR_EPTYPE_INTR,
            true,
            mps,
            speed,
            toggle_pid,
            ws.data.as_ptr() as usize,
            max_len,
            5_000,
            true,
        )
        .inspect(|&n| {
            dst[..n].copy_from_slice(&ws.data[..n]);
        })
    };
    match res {
        Ok(n) => Ok(n),
        Err(UsbError::Nak) => Ok(0),
        Err(err) => Err(err),
    }
}

struct ParsedConfig {
    bulk_in: u8,
    bulk_in_mps: u16,
    bulk_out: u8,
    bulk_out_mps: u16,
    hid_interfaces: [Option<HidEndpointInfo>; 2],
    has_msc: bool,
    has_uac: bool,
    uac_iface: u8,
    uac_alt: u8,
    uac_ep: u8,
    uac_mps: u16,
}

fn parse_config_descriptors(cfg: &[u8]) -> ParsedConfig {
    let mut out = ParsedConfig {
        bulk_in: 0,
        bulk_in_mps: 0,
        bulk_out: 0,
        bulk_out_mps: 0,
        hid_interfaces: [None, None],
        has_msc: false,
        has_uac: false,
        uac_iface: 0,
        uac_alt: 0,
        uac_ep: 0,
        uac_mps: 0,
    };
    let mut cur_hid: Option<(u8, u8)> = None; // (iface_num, protocol: 0=generic, 1=kbd, 2=mouse)
    let mut hid_slot = 0usize;
    let mut i = 0usize;
    while i + 2 <= cfg.len() {
        let len = cfg[i] as usize;
        let dtype = cfg[i + 1];
        if len < 2 || i + len > cfg.len() {
            break;
        }
        // Interface descriptor (type 4, len >= 9)
        if dtype == 4 && len >= 9 {
            let iface_num = cfg[i + 2];
            let iface_class = cfg[i + 5];
            let iface_sub = cfg[i + 6];
            let iface_proto = cfg[i + 7];
            if iface_class == 0x08 && iface_sub == 0x06 && iface_proto == 0x50 {
                out.has_msc = true;
            }
            if iface_class == 0x03
                && ((iface_sub == 0x01 && (iface_proto == 1 || iface_proto == 2))
                    || iface_proto == 0)
            {
                cur_hid = Some((iface_num, iface_proto));
            } else {
                cur_hid = None;
            }
        }
        // Endpoint descriptor (type 5, len >= 7)
        if dtype == 5 && len >= 7 {
            let ep_addr = cfg[i + 2];
            let attrs = cfg[i + 3] & 0x3;
            let mps = u16::from_le_bytes([cfg[i + 4], cfg[i + 5]]) & 0x7ff;
            let interval = cfg[i + 6];
            if attrs == 2 {
                // Bulk endpoint
                if (ep_addr & 0x80) != 0 && out.bulk_in == 0 {
                    out.bulk_in = ep_addr & 0x0f;
                    out.bulk_in_mps = mps;
                } else if (ep_addr & 0x80) == 0 && out.bulk_out == 0 {
                    out.bulk_out = ep_addr & 0x0f;
                    out.bulk_out_mps = mps;
                }
            } else if attrs == 3
                && (ep_addr & 0x80) != 0
                && let Some((iface_num, protocol)) = cur_hid.take()
                && hid_slot < out.hid_interfaces.len()
            {
                out.hid_interfaces[hid_slot] = Some(HidEndpointInfo {
                    iface_num,
                    protocol,
                    ep_num: ep_addr & 0x0f,
                    mps: mps.clamp(1, 64),
                    interval_ms: interval.max(1),
                });
                hid_slot += 1;
            }
        }
        i += len;
    }
    if let Some(uac) = kernel_core::usb_class::parse_uac1_config(cfg) {
        out.has_uac = true;
        out.uac_iface = uac.iface;
        out.uac_alt = uac.alt;
        out.uac_ep = uac.ep_out;
        out.uac_mps = uac.mps;
    }
    out
}

#[allow(clippy::too_many_lines)]
fn enumerate_device(
    ws: &mut DmaWorkspace,
    new_addr: u8,
    speed: u8,
    split: Option<SplitInfo>,
) -> Result<UsbDeviceInfo, UsbError> {
    // Use 8-byte MPS at address 0 for FS/LS devices until bMaxPacketSize0 is read.
    let initial_mps = if speed == 0 { 64 } else { 8 };
    let mut dev_desc = [0u8; 18];

    // Read first 8 bytes at address 0 to discover bMaxPacketSize0.
    control_transfer_locked(
        ws,
        0,
        initial_mps,
        speed,
        split,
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
        split,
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
        split,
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
        split,
        SetupPacket {
            request_type: 0x80,
            request: 6,
            value: 0x0200,
            index: 0,
            length: 9,
        },
        Some(&mut cfg_hdr),
    )?;
    let total_len = usize::from(u16::from_le_bytes([cfg_hdr[2], cfg_hdr[3]])).min(512);
    let config_val = cfg_hdr[5].max(1);
    let mut cfg_buf = [0u8; 512];
    let n = control_transfer_locked(
        ws,
        new_addr,
        ep0_mps,
        speed,
        split,
        SetupPacket {
            request_type: 0x80,
            request: 6,
            value: 0x0200,
            index: 0,
            length: u16::try_from(total_len).unwrap_or(9),
        },
        Some(&mut cfg_buf[..total_len]),
    )?;
    let parsed = parse_config_descriptors(&cfg_buf[..n]);

    // Select configuration.
    control_transfer_locked(
        ws,
        new_addr,
        ep0_mps,
        speed,
        split,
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

    // Put Boot HID interfaces into Boot Protocol (0) and idle duration 0 (report on change).
    for hid in parsed.hid_interfaces.into_iter().flatten() {
        if hid.protocol == 1 || hid.protocol == 2 {
            let _ = control_transfer_locked(
                ws,
                new_addr,
                ep0_mps,
                speed,
                split,
                SetupPacket {
                    request_type: 0x21,
                    request: 0x0b, // HID SET_PROTOCOL
                    value: 0,      // Boot protocol
                    index: u16::from(hid.iface_num),
                    length: 0,
                },
                None,
            );
        }
        let _ = control_transfer_locked(
            ws,
            new_addr,
            ep0_mps,
            speed,
            split,
            SetupPacket {
                request_type: 0x21,
                request: 0x0a, // HID SET_IDLE
                value: 0,      // Indefinite (report only on change)
                index: u16::from(hid.iface_num),
                length: 0,
            },
            None,
        );
    }

    Ok(UsbDeviceInfo {
        address: new_addr,
        speed,
        split,
        vendor_id,
        product_id,
        class,
        ep0_mps,
        bulk_in_ep: parsed.bulk_in,
        bulk_in_mps: parsed.bulk_in_mps,
        bulk_out_ep: parsed.bulk_out,
        bulk_out_mps: parsed.bulk_out_mps,
        hid_interfaces: parsed.hid_interfaces,
        has_msc: parsed.has_msc,
        has_uac: parsed.has_uac,
        uac_iface: parsed.uac_iface,
        uac_alt: parsed.uac_alt,
        uac_ep: parsed.uac_ep,
        uac_mps: parsed.uac_mps,
    })
}

fn hub_get_port_status(ws: &mut DmaWorkspace, hub: UsbDeviceInfo, port: u8) -> Option<(u16, u16)> {
    let mut status = [0u8; 4];
    control_transfer_locked(
        ws,
        hub.address,
        hub.ep0_mps,
        hub.speed,
        None,
        SetupPacket {
            request_type: 0xa3,
            request: 0, // GET_STATUS
            value: 0,
            index: u16::from(port),
            length: 4,
        },
        Some(&mut status),
    )
    .ok()?;
    Some((
        u16::from_le_bytes([status[0], status[1]]),
        u16::from_le_bytes([status[2], status[3]]),
    ))
}

fn hub_clear_port_changes(ws: &mut DmaWorkspace, hub: UsbDeviceInfo, port: u8) {
    for feature in [16u16, 17u16, 20u16] {
        let _ = control_transfer_locked(
            ws,
            hub.address,
            hub.ep0_mps,
            hub.speed,
            None,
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
}

fn reset_and_enumerate_hub_port(
    ws: &mut DmaWorkspace,
    hub: UsbDeviceInfo,
    port: u8,
    next_addr: &mut u8,
) -> Option<UsbDeviceInfo> {
    let _ = control_transfer_locked(
        ws,
        hub.address,
        hub.ep0_mps,
        hub.speed,
        None,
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

    let mut enabled_speed = None;
    for _ in 0..10 {
        if let Some((ps, _)) = hub_get_port_status(ws, hub, port)
            && (ps & 0x0010) == 0
            && (ps & 0x0002) != 0
        {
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
        delay_ms(10);
    }
    hub_clear_port_changes(ws, hub, port);

    let spd = enabled_speed?;
    // Split transactions are only used for FS/LS devices behind a High-Speed hub (speed == 0).
    let split = if hub.speed == 0 && spd != 0 {
        Some(SplitInfo {
            hub_addr: hub.address,
            hub_port: port,
        })
    } else {
        None
    };
    let addr = *next_addr;
    match enumerate_device(ws, addr, spd, split) {
        Ok(dev) => {
            *next_addr = if addr >= 120 { 4 } else { addr + 1 };
            let hid_count = dev.hid_interfaces.iter().flatten().count();
            kprintln!(
                "usb: port={port} addr={} spd={spd} vid={:#06x} pid={:#06x} class={:#04x} bulk_in={}({}) bulk_out={}({}) hid_ifs={hid_count}",
                dev.address,
                dev.vendor_id,
                dev.product_id,
                dev.class,
                dev.bulk_in_ep,
                dev.bulk_in_mps,
                dev.bulk_out_ep,
                dev.bulk_out_mps
            );
            Some(dev)
        }
        Err(err) => {
            kprintln!("usb: hub port={port} (spd={spd}) enumeration error: {err:?}");
            None
        }
    }
}

fn enumerate_hub(
    ws: &mut DmaWorkspace,
    hub: UsbDeviceInfo,
    next_addr: &mut u8,
) -> (Vec<UsbDeviceInfo>, Option<HubState>) {
    let mut found = Vec::new();
    let mut hub_desc = [0u8; 9];
    if control_transfer_locked(
        ws,
        hub.address,
        hub.ep0_mps,
        hub.speed,
        None,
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
        return (found, None);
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
            None,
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

    let mut port_addrs = [0u8; 9];
    for port in 1..=num_ports {
        let Some((port_sts, _)) = hub_get_port_status(ws, hub, port) else {
            continue;
        };
        if (port_sts & 0x0001) == 0 {
            continue;
        }
        if let Some(dev) = reset_and_enumerate_hub_port(ws, hub, port, next_addr) {
            port_addrs[usize::from(port)] = dev.address;
            found.push(dev);
        }
    }
    let state = HubState {
        hub,
        num_ports,
        next_addr: *next_addr,
        port_addrs,
    };
    (found, Some(state))
}

/// Poll downstream LAN9514 hub ports `2..=num_ports` for connect/disconnect hotplug events
/// (leaving port 1 = onboard SMSC9514 Ethernet untouched).
#[must_use]
pub fn poll_hub_hotplug(force_ports: &[u8]) -> HotplugEvent {
    let mut event = HotplugEvent {
        detached_ports: Vec::new(),
        attached: Vec::new(),
    };
    if dwc2_base() == 0 {
        return event;
    }
    let mut hub_guard = HUB_STATE.lock();
    let Some(state) = hub_guard.as_mut() else {
        return event;
    };
    // Skip port 1 on onboard LAN9514 (0424:9514) where SMSC9514 Ethernet is permanently wired.
    let start_port = if state.hub.vendor_id == 0x0424 && state.hub.product_id == 0x9514 {
        2
    } else {
        1
    };
    let mut ws = USB_LOCK.lock();
    for port in start_port..=state.num_ports {
        let Some((port_sts, port_chg)) = hub_get_port_status(&mut ws, state.hub, port) else {
            continue;
        };
        let connected = (port_sts & 0x0001) != 0;
        let enabled = (port_sts & 0x0002) != 0;
        let changed = (port_chg & 0x0003) != 0;
        let forced = force_ports.contains(&port);
        let had_dev = state.port_addrs[usize::from(port)] != 0;

        if !connected {
            if had_dev || changed {
                hub_clear_port_changes(&mut ws, state.hub, port);
                if had_dev {
                    state.port_addrs[usize::from(port)] = 0;
                    event.detached_ports.push(port);
                    kprintln!("usb: hub port={port} disconnected");
                }
            }
            continue;
        }

        if !had_dev || changed || !enabled || forced {
            if had_dev {
                state.port_addrs[usize::from(port)] = 0;
                event.detached_ports.push(port);
            }
            if let Some(dev) =
                reset_and_enumerate_hub_port(&mut ws, state.hub, port, &mut state.next_addr)
            {
                state.port_addrs[usize::from(port)] = dev.address;
                event.attached.push(dev);
            }
        }
    }
    drop(ws);
    drop(hub_guard);

    if !event.detached_ports.is_empty() || !event.attached.is_empty() {
        let mut devs = DEVICES.lock();
        if !event.detached_ports.is_empty() {
            devs.retain(|d| {
                d.split
                    .is_none_or(|sp| !event.detached_ports.contains(&sp.hub_port))
            });
        }
        devs.extend(event.attached.iter().copied());
    }
    event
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
    let mut hub_state = None;
    {
        let mut ws = USB_LOCK.lock();
        let mut next_addr = 2u8;
        match enumerate_device(&mut ws, 1, root_speed, None) {
            Ok(root_dev) => {
                let hid_count = root_dev.hid_interfaces.iter().flatten().count();
                kprintln!(
                    "usb: root addr=1 spd={root_speed} vid={:#06x} pid={:#06x} class={:#04x} hid_ifs={hid_count}",
                    root_dev.vendor_id,
                    root_dev.product_id,
                    root_dev.class
                );
                discovered.push(root_dev);
                if root_dev.class == 0x09 {
                    let (children, state) = enumerate_hub(&mut ws, root_dev, &mut next_addr);
                    discovered.extend(children);
                    hub_state = state;
                }
            }
            Err(err) => {
                kprintln!("usb: root device enumeration error: {err:?}");
            }
        }
    }
    *HUB_STATE.lock() = hub_state;
    *DEVICES.lock() = discovered;
}

/// Return `true` when the DWC2 USB host controller is initialized.
#[must_use]
pub fn is_ready() -> bool {
    dwc2_base() != 0
}

/// Return a snapshot of all currently enumerated USB devices.
#[must_use]
pub fn devices() -> Vec<UsbDeviceInfo> {
    DEVICES.lock().clone()
}

/// Find the first enumerated USB device matching `(vendor_id, product_id)`.
#[must_use]
pub fn find_device(vendor_id: u16, product_id: u16) -> Option<UsbDeviceInfo> {
    DEVICES
        .lock()
        .iter()
        .copied()
        .find(|d| d.vendor_id == vendor_id && d.product_id == product_id)
}
