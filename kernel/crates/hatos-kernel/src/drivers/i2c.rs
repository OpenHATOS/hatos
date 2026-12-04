//! BCM2835/BCM2837 BSC1 I2C master driver (`0x3f80_4000`, GPIO2=SDA1, GPIO3=SCL1).
#![expect(
    unsafe_code,
    reason = "BCM2837 BSC1 I2C controller uses volatile MMIO register reads and writes"
)]

use crate::{
    arch,
    drivers::{
        gpio::{self, GpioFunc, GpioPull},
        mailbox, timer,
    },
    kprintln, mm,
    sync::SpinLock,
};
use alloc::{format, string::String};
use core::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use kernel_core::{abi::errno, periph::bsc_divider};

const BSC1_PA: u64 = 0x3f80_4000;

const BSC_C: usize = 0x00;
const BSC_S: usize = 0x04;
const BSC_DLEN: usize = 0x08;
const BSC_A: usize = 0x0c;
const BSC_FIFO: usize = 0x10;
const BSC_DIV: usize = 0x14;
const BSC_DEL: usize = 0x18;
const BSC_CLKT: usize = 0x1c;

const C_I2CEN: u32 = 1 << 15;
const C_ST: u32 = 1 << 7;
const C_CLEAR: u32 = 1 << 4;
const C_READ: u32 = 1 << 0;

const S_CLKT: u32 = 1 << 9;
const S_ERR: u32 = 1 << 8;
const S_RXD: u32 = 1 << 5;
const S_TXD: u32 = 1 << 4;
const S_DONE: u32 = 1 << 1;

const TIMEOUT_NS: u64 = 50_000_000;

static I2C_LOCK: SpinLock<()> = SpinLock::new(());
static READY: AtomicBool = AtomicBool::new(false);
static PINS_MUXED: AtomicBool = AtomicBool::new(false);
static TRANSFERS: AtomicU64 = AtomicU64::new(0);
static ERRORS: AtomicU64 = AtomicU64::new(0);

fn base() -> usize {
    mm::phys_to_virt(BSC1_PA)
}

fn read_u32(offset: usize) -> u32 {
    // SAFETY: `BSC1_PA + offset` is inside the BCM2837 BSC1 MMIO page.
    unsafe { ((base() + offset) as *const u32).read_volatile() }
}

fn write_u32(offset: usize, val: u32) {
    // SAFETY: `BSC1_PA + offset` is inside the BCM2837 BSC1 MMIO page.
    unsafe { ((base() + offset) as *mut u32).write_volatile(val) }
}

fn ensure_pins() {
    if !PINS_MUXED.swap(true, Ordering::AcqRel) {
        gpio::set_pull(2, GpioPull::Up);
        gpio::set_pull(3, GpioPull::Up);
        gpio::set_function(2, GpioFunc::Alt0);
        gpio::set_function(3, GpioFunc::Alt0);
    }
}

/// Initialize the BSC1 I2C1 controller at 100 kHz standard mode.
pub fn init() {
    let _guard = I2C_LOCK.lock();
    let core_hz = mailbox::get_clock_rate(mailbox::CLOCK_CORE).unwrap_or(250_000_000);
    let cdiv = bsc_divider(core_hz, 100_000);
    write_u32(BSC_C, C_CLEAR);
    write_u32(BSC_S, S_CLKT | S_ERR | S_DONE);
    write_u32(BSC_DIV, u32::from(cdiv));
    write_u32(BSC_DEL, (0x0030 << 16) | 0x0030);
    write_u32(BSC_CLKT, 0x0040);
    READY.store(true, Ordering::Release);
    kprintln!("i2c: /dev/i2c-1 ready (bsc1={BSC1_PA:#x} 100kHz cdiv={cdiv})");
}

/// Return whether the BSC1 I2C1 driver is initialized.
#[must_use]
pub fn is_ready() -> bool {
    READY.load(Ordering::Acquire)
}

/// Perform an I2C master write of `data` to 7-bit target `addr`.
///
/// # Errors
/// Returns `-EINVAL`, `-ENODEV`, `-ENXIO` (NACK), or `-ETIMEDOUT`.
pub fn transfer_write(addr: u16, data: &[u8]) -> Result<usize, i64> {
    if !is_ready() {
        return Err(-errno::ENODEV);
    }
    if addr > 0x7f || data.len() > 65_535 {
        return Err(-errno::EINVAL);
    }
    let _guard = I2C_LOCK.lock();
    ensure_pins();
    write_u32(BSC_C, C_CLEAR);
    write_u32(BSC_S, S_CLKT | S_ERR | S_DONE);
    write_u32(BSC_A, u32::from(addr));
    write_u32(BSC_DLEN, u32::try_from(data.len()).unwrap_or(0));

    let mut idx = 0usize;
    while idx < data.len() && (read_u32(BSC_S) & S_TXD) != 0 {
        write_u32(BSC_FIFO, u32::from(data[idx]));
        idx += 1;
    }

    arch::dsb_sy();
    write_u32(BSC_C, C_I2CEN | C_ST);

    let deadline = timer::uptime_ns().saturating_add(TIMEOUT_NS);
    loop {
        let s = read_u32(BSC_S);
        if (s & (S_ERR | S_CLKT)) != 0 {
            write_u32(BSC_S, S_CLKT | S_ERR | S_DONE);
            ERRORS.fetch_add(1, Ordering::Relaxed);
            return Err(-errno::ENXIO);
        }
        while idx < data.len() && (read_u32(BSC_S) & S_TXD) != 0 {
            write_u32(BSC_FIFO, u32::from(data[idx]));
            idx += 1;
        }
        if (s & S_DONE) != 0 {
            write_u32(BSC_S, S_DONE);
            TRANSFERS.fetch_add(1, Ordering::Relaxed);
            return Ok(data.len());
        }
        if timer::uptime_ns() >= deadline {
            write_u32(BSC_C, C_CLEAR);
            ERRORS.fetch_add(1, Ordering::Relaxed);
            return Err(-errno::ETIMEDOUT);
        }
        core::hint::spin_loop();
    }
}

/// Perform an I2C master read of `dst.len()` bytes from 7-bit target `addr`.
///
/// # Errors
/// Returns `-EINVAL`, `-ENODEV`, `-ENXIO` (NACK), or `-ETIMEDOUT`.
pub fn transfer_read(addr: u16, dst: &mut [u8]) -> Result<usize, i64> {
    if !is_ready() {
        return Err(-errno::ENODEV);
    }
    if addr > 0x7f || dst.len() > 65_535 {
        return Err(-errno::EINVAL);
    }
    let _guard = I2C_LOCK.lock();
    ensure_pins();
    write_u32(BSC_C, C_CLEAR);
    write_u32(BSC_S, S_CLKT | S_ERR | S_DONE);
    write_u32(BSC_A, u32::from(addr));
    write_u32(BSC_DLEN, u32::try_from(dst.len()).unwrap_or(0));
    arch::dsb_sy();
    write_u32(BSC_C, C_I2CEN | C_ST | C_READ);

    let mut idx = 0usize;
    let deadline = timer::uptime_ns().saturating_add(TIMEOUT_NS);
    loop {
        let s = read_u32(BSC_S);
        if (s & (S_ERR | S_CLKT)) != 0 {
            write_u32(BSC_S, S_CLKT | S_ERR | S_DONE);
            ERRORS.fetch_add(1, Ordering::Relaxed);
            return Err(-errno::ENXIO);
        }
        while idx < dst.len() && (read_u32(BSC_S) & S_RXD) != 0 {
            dst[idx] = (read_u32(BSC_FIFO) & 0xff) as u8;
            idx += 1;
        }
        if (s & S_DONE) != 0 {
            while idx < dst.len() && (read_u32(BSC_S) & S_RXD) != 0 {
                dst[idx] = (read_u32(BSC_FIFO) & 0xff) as u8;
                idx += 1;
            }
            write_u32(BSC_S, S_DONE);
            TRANSFERS.fetch_add(1, Ordering::Relaxed);
            return Ok(idx);
        }
        if timer::uptime_ns() >= deadline {
            write_u32(BSC_C, C_CLEAR);
            ERRORS.fetch_add(1, Ordering::Relaxed);
            return Err(-errno::ETIMEDOUT);
        }
        core::hint::spin_loop();
    }
}

/// Format `/proc/i2c` diagnostic status.
#[must_use]
pub fn status_text() -> String {
    format!(
        "bus=i2c-1 ready={} bsc1={BSC1_PA:#x} pins_muxed={} transfers={} errors={}\n",
        is_ready(),
        PINS_MUXED.load(Ordering::Acquire),
        TRANSFERS.load(Ordering::Relaxed),
        ERRORS.load(Ordering::Relaxed),
    )
}
