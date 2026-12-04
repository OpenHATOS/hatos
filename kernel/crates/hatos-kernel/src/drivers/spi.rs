//! BCM2835/BCM2837 SPI0 master driver (`0x3f20_4000`, GPIO7–11 Alt0).
#![expect(
    unsafe_code,
    reason = "BCM2837 SPI0 controller uses volatile MMIO register reads and writes"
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
use kernel_core::{abi::errno, periph::spi_divider};

const SPI0_PA: u64 = 0x3f20_4000;

const SPI_CS: usize = 0x00;
const SPI_FIFO: usize = 0x04;
const SPI_CLK: usize = 0x08;

const CS_CPOL: u32 = 1 << 3;
const CS_CPHA: u32 = 1 << 2;
const CS_CLEAR_TX: u32 = 1 << 4;
const CS_CLEAR_RX: u32 = 1 << 5;
const CS_TA: u32 = 1 << 7;
const CS_DONE: u32 = 1 << 16;
const CS_RXD: u32 = 1 << 17;
const CS_TXD: u32 = 1 << 18;

const TIMEOUT_NS: u64 = 50_000_000;

static SPI_LOCK: SpinLock<()> = SpinLock::new(());
static READY: AtomicBool = AtomicBool::new(false);
static PINS_MUXED: AtomicBool = AtomicBool::new(false);
static TRANSFERS: AtomicU64 = AtomicU64::new(0);

fn base() -> usize {
    mm::phys_to_virt(SPI0_PA)
}

fn read_u32(offset: usize) -> u32 {
    // SAFETY: `SPI0_PA + offset` is inside the BCM2837 SPI0 MMIO page.
    unsafe { ((base() + offset) as *const u32).read_volatile() }
}

fn write_u32(offset: usize, val: u32) {
    // SAFETY: `SPI0_PA + offset` is inside the BCM2837 SPI0 MMIO page.
    unsafe { ((base() + offset) as *mut u32).write_volatile(val) }
}

fn ensure_pins() {
    if !PINS_MUXED.swap(true, Ordering::AcqRel) {
        for pin in 7..=11u32 {
            gpio::set_pull(pin, GpioPull::None);
            gpio::set_function(pin, GpioFunc::Alt0);
        }
    }
}

/// Initialize the BCM2837 SPI0 controller at 1 MHz default clock.
pub fn init() {
    let _guard = SPI_LOCK.lock();
    let core_hz = mailbox::get_clock_rate(mailbox::CLOCK_CORE).unwrap_or(250_000_000);
    let cdiv = spi_divider(core_hz, 1_000_000);
    write_u32(SPI_CS, CS_CLEAR_TX | CS_CLEAR_RX);
    write_u32(SPI_CLK, u32::from(cdiv));
    READY.store(true, Ordering::Release);
    kprintln!("spi: /dev/spidev0.0 ready (spi0={SPI0_PA:#x} 1MHz cdiv={cdiv})");
}

/// Return whether the SPI0 driver is initialized.
#[must_use]
pub fn is_ready() -> bool {
    READY.load(Ordering::Acquire)
}

/// Perform a full-duplex SPI0 transfer of `len` bytes on chip-select `cs` (`0` or `1`).
///
/// # Errors
/// Returns `-EINVAL`, `-ENODEV`, or `-ETIMEDOUT`.
pub fn transfer(cs: u8, mode: u8, speed_hz: u32, tx: &[u8], rx: &mut [u8]) -> Result<usize, i64> {
    if !is_ready() {
        return Err(-errno::ENODEV);
    }
    let len = tx.len().max(rx.len());
    if cs > 1 || len > 65_536 {
        return Err(-errno::EINVAL);
    }
    let _guard = SPI_LOCK.lock();
    ensure_pins();

    let core_hz = mailbox::get_clock_rate(mailbox::CLOCK_CORE).unwrap_or(250_000_000);
    let cdiv = spi_divider(core_hz, speed_hz);
    write_u32(SPI_CLK, u32::from(cdiv));

    let mut cs_val = u32::from(cs & 3);
    if (mode & 0x01) != 0 {
        cs_val |= CS_CPHA;
    }
    if (mode & 0x02) != 0 {
        cs_val |= CS_CPOL;
    }

    write_u32(SPI_CS, cs_val | CS_CLEAR_TX | CS_CLEAR_RX);
    arch::dsb_sy();
    write_u32(SPI_CS, cs_val | CS_TA);

    let mut tx_idx = 0usize;
    let mut rx_idx = 0usize;
    let deadline = timer::uptime_ns().saturating_add(TIMEOUT_NS);

    while tx_idx < len || rx_idx < len {
        let status = read_u32(SPI_CS);
        if tx_idx < len && (status & CS_TXD) != 0 {
            let byte = tx.get(tx_idx).copied().unwrap_or(0);
            write_u32(SPI_FIFO, u32::from(byte));
            tx_idx += 1;
        }
        if rx_idx < len && (read_u32(SPI_CS) & CS_RXD) != 0 {
            let byte = (read_u32(SPI_FIFO) & 0xff) as u8;
            if let Some(slot) = rx.get_mut(rx_idx) {
                *slot = byte;
            }
            rx_idx += 1;
        }
        if timer::uptime_ns() >= deadline {
            write_u32(SPI_CS, cs_val | CS_CLEAR_TX | CS_CLEAR_RX);
            return Err(-errno::ETIMEDOUT);
        }
    }

    while (read_u32(SPI_CS) & CS_DONE) == 0 {
        if timer::uptime_ns() >= deadline {
            write_u32(SPI_CS, cs_val | CS_CLEAR_TX | CS_CLEAR_RX);
            return Err(-errno::ETIMEDOUT);
        }
        core::hint::spin_loop();
    }
    write_u32(SPI_CS, cs_val);
    TRANSFERS.fetch_add(1, Ordering::Relaxed);
    Ok(len)
}

/// Format `/proc/spi` diagnostic status.
#[must_use]
pub fn status_text() -> String {
    format!(
        "bus=spidev0.0 ready={} spi0={SPI0_PA:#x} pins_muxed={} transfers={}\n",
        is_ready(),
        PINS_MUXED.load(Ordering::Acquire),
        TRANSFERS.load(Ordering::Relaxed),
    )
}
