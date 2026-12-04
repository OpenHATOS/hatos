//! BCM2835/BCM2837 `VideoCore` Property Mailbox driver (`0x3f00_b880`).
//!
//! Used for powering on `SoC` domains (USB HCD), reading the factory board MAC address,
//! querying real `SoC` die temperature, and later allocating physical HDMI framebuffers.
#![expect(
    unsafe_code,
    reason = "VideoCore Mailbox communicates via volatile MMIO registers and cache-coherently flushed DMA buffers"
)]

use crate::{arch, mm, sync::IrqSpinLock};
use core::sync::atomic::{AtomicUsize, Ordering};
use kernel_core::dtb::DEFAULT_MAILBOX_BASE;

const MBOX_READ: usize = 0x00;
const MBOX_STATUS: usize = 0x18;
const MBOX_WRITE: usize = 0x20;
const MBOX_FULL: u32 = 1 << 31;
const MBOX_EMPTY: u32 = 1 << 30;
const MBOX_CH_PROP: u32 = 8;
const MBOX_RESPONSE_OK: u32 = 0x8000_0000;

/// BCM2837 uncached L2-bypassing `VideoCore` bus address alias for ARM physical RAM.
const VC_BUS_UNCACHED_BASE: u32 = 0xc000_0000;

const TAG_GET_BOARD_MAC: u32 = 0x0001_0003;
const TAG_GET_VC_MEMORY: u32 = 0x0001_0006;
const TAG_SET_POWER_STATE: u32 = 0x0002_8001;
const TAG_GET_CLOCK_RATE: u32 = 0x0003_0002;
const TAG_GET_MAX_CLOCK_RATE: u32 = 0x0003_0004;
const TAG_GET_TEMPERATURE: u32 = 0x0003_0006;
const TAG_GET_MIN_CLOCK_RATE: u32 = 0x0003_0007;
const TAG_SET_CLOCK_RATE: u32 = 0x0003_8002;
const TAG_SET_GPIO_STATE: u32 = 0x0003_8041;
const TAG_GET_DMA_CHANNELS: u32 = 0x0006_0001;
const TAG_ENABLE_QPU: u32 = 0x0003_0012;
const TAG_FB_ALLOCATE: u32 = 0x0004_0001;
const TAG_FB_GET_PITCH: u32 = 0x0004_0008;
const TAG_FB_SET_PHYS_WH: u32 = 0x0004_8003;
const TAG_FB_SET_VIRT_WH: u32 = 0x0004_8004;
const TAG_FB_SET_DEPTH: u32 = 0x0004_8005;
const TAG_FB_SET_PIXEL_ORDER: u32 = 0x0004_8006;
const TAG_FB_SET_VIRT_OFFSET: u32 = 0x0004_8009;
const TAG_VCHIQ_INIT: u32 = 0x0004_8010;

/// Allocated `VideoCore` HDMI/QEMU framebuffer descriptor.
#[derive(Debug, Clone, Copy)]
pub struct FramebufferInfo {
    pub phys_addr: u64,
    pub size: usize,
    pub width: u32,
    pub height: u32,
    pub pitch: u32,
    pub bpp: u32,
}

/// `VideoCore` power domain ID for the Synopsys DWC2 USB Host Controller.
pub const POWER_DEVICE_USB_HCD: u32 = 3;
/// `VideoCore` clock ID for the Arasan EMMC/SDIO controller (`0x3f30_0000`).
pub const CLOCK_EMMC: u32 = 1;
/// `VideoCore` clock ID for the ARM Cortex-A53 CPU cluster.
pub const CLOCK_ARM: u32 = 3;
/// `VideoCore` clock ID for the VPU core clock (feeds BCM2835 SDHOST).
pub const CLOCK_CORE: u32 = 4;
/// Virtual GPIO expander pin for CYW43438 Wi-Fi power (`WL_ON`).
pub const EXPGPIO_WL_ON: u32 = 129;
/// Virtual GPIO expander pin for the Pi 3 B green `ACT` LED.
pub const EXPGPIO_ACT_LED: u32 = 130;

static MBOX_VA: AtomicUsize = AtomicUsize::new(0);

#[repr(C, align(64))]
struct AlignedMboxBuf([u32; 64]);

static MBOX_LOCK: IrqSpinLock<AlignedMboxBuf> = IrqSpinLock::new(AlignedMboxBuf([0; 64]));

/// Record the `VideoCore` Mailbox MMIO base discovered from DTB.
pub fn init(mbox_pa: u64) {
    let pa = if mbox_pa == 0 {
        DEFAULT_MAILBOX_BASE
    } else {
        mbox_pa
    };
    MBOX_VA.store(mm::phys_to_virt(pa), Ordering::Release);
}

fn mbox_base() -> usize {
    match MBOX_VA.load(Ordering::Acquire) {
        0 => mm::phys_to_virt(DEFAULT_MAILBOX_BASE),
        va => va,
    }
}

fn read_u32(addr: usize) -> u32 {
    // SAFETY: `addr` points to a validated BCM2835 VideoCore Mailbox register.
    unsafe { (addr as *const u32).read_volatile() }
}

fn write_u32(addr: usize, value: u32) {
    // SAFETY: `addr` points to a validated BCM2835 VideoCore Mailbox register.
    unsafe { (addr as *mut u32).write_volatile(value) }
}

fn wait_timeout(start: u64, max_ms: u64) -> bool {
    let freq = arch::cntfrq_el0().max(1);
    let ticks = (freq / 1000).saturating_mul(max_ms).max(1);
    arch::cntpct_el0().wrapping_sub(start) >= ticks
}

/// Submit a formatted `VideoCore` Property Tag message (`words[0]` = total byte size).
fn call_property(words: &mut [u32]) -> bool {
    let mut guard = MBOX_LOCK.lock();
    let count = words.len().min(guard.0.len());
    guard.0[..count].copy_from_slice(&words[..count]);

    let virt_addr = guard.0.as_ptr() as usize;
    let phys_addr = mm::virt_to_phys(virt_addr as u64);
    let Ok(phys32) = u32::try_from(phys_addr) else {
        return false;
    };
    let bus_msg = (phys32 | VC_BUS_UNCACHED_BASE) & !0xf | MBOX_CH_PROP;
    let flush_bytes = (count * 4).next_multiple_of(64);

    arch::cache::clean_invalidate_dcache_poc(virt_addr, flush_bytes);

    let base = mbox_base();
    let t0 = arch::cntpct_el0();
    while (read_u32(base + MBOX_STATUS) & MBOX_FULL) != 0 {
        if wait_timeout(t0, 50) {
            return false;
        }
        core::hint::spin_loop();
    }
    write_u32(base + MBOX_WRITE, bus_msg);
    arch::dsb_sy();

    loop {
        while (read_u32(base + MBOX_STATUS) & MBOX_EMPTY) != 0 {
            if wait_timeout(t0, 1000) {
                return false;
            }
            core::hint::spin_loop();
        }
        let resp = read_u32(base + MBOX_READ);
        if resp == bus_msg {
            break;
        }
    }

    arch::cache::clean_invalidate_dcache_poc(virt_addr, flush_bytes);
    words[..count].copy_from_slice(&guard.0[..count]);
    words.get(1).copied() == Some(MBOX_RESPONSE_OK)
}

/// Query the factory 6-byte Ethernet MAC address programmed into the Raspberry Pi OTP/firmware.
#[must_use]
pub fn get_board_mac() -> Option<[u8; 6]> {
    let mut msg = [
        8 * 4,             // total bytes
        0,                 // request code
        TAG_GET_BOARD_MAC, // tag ID
        8,                 // value buffer size
        0,                 // request/response length
        0,                 // mac bytes 0..4
        0,                 // mac bytes 4..6
        0,                 // end tag
    ];
    if !call_property(&mut msg) {
        return None;
    }
    let lo = msg[5].to_le_bytes();
    let hi = msg[6].to_le_bytes();
    let mac = [lo[0], lo[1], lo[2], lo[3], hi[0], hi[1]];
    if mac == [0; 6] || mac == [0xff; 6] {
        return None;
    }
    Some(mac)
}

/// Power a `VideoCore` peripheral domain on or off (waiting until power stabilizes).
#[must_use]
pub fn set_power_state(device_id: u32, on: bool) -> Option<bool> {
    let state = if on { 0x3 } else { 0x2 }; // bit 0 = ON, bit 1 = WAIT
    let mut msg = [8 * 4, 0, TAG_SET_POWER_STATE, 8, 8, device_id, state, 0];
    if !call_property(&mut msg) {
        return None;
    }
    let result_state = msg[6];
    if (result_state & 0x2) != 0 {
        // Bit 1 set in response means device does not exist.
        return None;
    }
    Some((result_state & 0x1) != 0)
}

/// Query the real BCM2837 `SoC` die temperature in millidegrees Celsius (e.g. `45123` = 45.123 °C).
#[must_use]
pub fn get_temperature_millicelsius() -> Option<u32> {
    let mut msg = [
        8 * 4,
        0,
        TAG_GET_TEMPERATURE,
        8,
        4,
        0, // temperature ID 0 (SoC)
        0, // response temperature in milli-°C
        0,
    ];
    if !call_property(&mut msg) {
        return None;
    }
    let temp = msg[6];
    (temp > 0 && temp < 150_000).then_some(temp)
}

/// Query `(base_phys, size_bytes)` of RAM reserved for the `VideoCore` GPU.
#[must_use]
pub fn get_vc_memory() -> Option<(u32, u32)> {
    let mut msg = [8 * 4, 0, TAG_GET_VC_MEMORY, 8, 0, 0, 0, 0];
    if !call_property(&mut msg) {
        return None;
    }
    (msg[6] > 0).then_some((msg[5], msg[6]))
}

/// Query the current clock rate in Hz for `clock_id` (`CLOCK_ARM`, `CLOCK_CORE`, `CLOCK_EMMC`, ...).
#[must_use]
pub fn get_clock_rate(clock_id: u32) -> Option<u32> {
    let mut msg = [8 * 4, 0, TAG_GET_CLOCK_RATE, 8, 4, clock_id, 0, 0];
    if !call_property(&mut msg) {
        return None;
    }
    (msg[6] > 0).then_some(msg[6])
}

/// Query the maximum supported clock rate in Hz for `clock_id`.
#[must_use]
pub fn get_max_clock_rate(clock_id: u32) -> Option<u32> {
    let mut msg = [8 * 4, 0, TAG_GET_MAX_CLOCK_RATE, 8, 4, clock_id, 0, 0];
    if !call_property(&mut msg) {
        return None;
    }
    (msg[6] > 0).then_some(msg[6])
}

/// Query the minimum supported clock rate in Hz for `clock_id`.
#[must_use]
pub fn get_min_clock_rate(clock_id: u32) -> Option<u32> {
    let mut msg = [8 * 4, 0, TAG_GET_MIN_CLOCK_RATE, 8, 4, clock_id, 0, 0];
    if !call_property(&mut msg) {
        return None;
    }
    (msg[6] > 0).then_some(msg[6])
}

/// Set the clock rate in Hz for `clock_id` (returns the new rate in Hz on success).
#[must_use]
pub fn set_clock_rate(clock_id: u32, rate_hz: u32, skip_turbo: bool) -> Option<u32> {
    let mut msg = [
        9 * 4,
        0,
        TAG_SET_CLOCK_RATE,
        12,
        12,
        clock_id,
        rate_hz,
        u32::from(skip_turbo),
        0,
    ];
    if !call_property(&mut msg) {
        return None;
    }
    (msg[6] > 0).then_some(msg[6])
}

/// Drive a Pi 3 B virtual GPIO expander pin (`EXPGPIO_ACT_LED`, `EXPGPIO_WL_ON`, ...) high or low.
pub fn set_gpio_expander(pin: u32, high: bool) -> bool {
    let mut msg = [8 * 4, 0, TAG_SET_GPIO_STATE, 8, 8, pin, u32::from(high), 0];
    call_property(&mut msg)
}

/// Query the bitmask of BCM2835 DMA channels available for ARM use (not reserved by `VideoCore`).
#[must_use]
pub fn get_dma_channels() -> Option<u32> {
    let mut msg = [7 * 4, 0, TAG_GET_DMA_CHANNELS, 4, 0, 0, 0];
    if !call_property(&mut msg) {
        return None;
    }
    (msg[5] != 0).then_some(msg[5])
}

/// Register the `VideoCore` bus address (`0xc000_0000 | pa`) of `vchiq_slot_zero` with firmware.
///
/// Firmware writes `0` back into the value word on success; QEMU's stub mailbox leaves the tag
/// unhandled or non-zero so QEMU cleanly reports `false`.
#[must_use]
pub fn vchiq_init(slot_zero_bus_addr: u32) -> bool {
    let mut msg = [7 * 4, 0, TAG_VCHIQ_INIT, 4, 4, slot_zero_bus_addr, 0];
    if !call_property(&mut msg) {
        return false;
    }
    (msg[4] & 0x8000_0000) != 0 && msg[5] == 0
}

/// Enable or disable `VideoCore` IV QPUs (`TAG_ENABLE_QPU = 0x0003_0012`).
#[must_use]
pub fn enable_qpu(enable: bool) -> bool {
    let mut msg = [7 * 4, 0, TAG_ENABLE_QPU, 4, 4, u32::from(enable), 0];
    if !call_property(&mut msg) {
        return false;
    }
    (msg[4] & 0x8000_0000) != 0 && msg[5] == 0
}

/// Request a linear RGB framebuffer (`width x height x depth` bpp) from `VideoCore`.
#[must_use]
pub fn alloc_framebuffer(width: u32, height: u32, depth: u32) -> Option<FramebufferInfo> {
    let mut msg = [
        35 * 4,
        0,
        TAG_FB_SET_PHYS_WH,
        8,
        8,
        width,
        height,
        TAG_FB_SET_VIRT_WH,
        8,
        8,
        width,
        height,
        TAG_FB_SET_VIRT_OFFSET,
        8,
        8,
        0,
        0,
        TAG_FB_SET_DEPTH,
        4,
        4,
        depth,
        TAG_FB_SET_PIXEL_ORDER,
        4,
        4,
        1, // RGB
        TAG_FB_ALLOCATE,
        8,
        4,
        4096, // alignment
        0,
        TAG_FB_GET_PITCH,
        4,
        0,
        0,
        0, // end tag
    ];
    if !call_property(&mut msg) {
        return None;
    }
    let bus_addr = msg[28];
    let size = msg[29] as usize;
    let phys_addr = u64::from(bus_addr & 0x3fff_ffff);
    let actual_w = msg[5];
    let actual_h = msg[6];
    let actual_bpp = msg[20];
    let pitch = msg[33];
    if phys_addr == 0 || size == 0 || actual_w == 0 || actual_h == 0 || pitch == 0 {
        return None;
    }
    Some(FramebufferInfo {
        phys_addr,
        size,
        width: actual_w,
        height: actual_h,
        pitch,
        bpp: actual_bpp,
    })
}
