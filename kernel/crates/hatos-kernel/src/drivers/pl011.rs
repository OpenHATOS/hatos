//! ARM `PrimeCell` PL011 UART driver (BCM2837 UART0) with interrupt-driven RX ring buffer.
#![expect(
    unsafe_code,
    reason = "PL011 UART accesses memory-mapped hardware registers via volatile reads and writes"
)]

use crate::{arch, drivers, sync::IrqSpinLock};
use core::{
    fmt::{self, Write},
    sync::atomic::{AtomicBool, AtomicUsize, Ordering},
};
use kernel_core::{dtb::DEFAULT_PL011_BASE, ring::RingBuf};

const DR: usize = 0x00;
const FR: usize = 0x18;
const IBRD: usize = 0x24;
const FBRD: usize = 0x28;
const LCRH: usize = 0x2c;
const CR: usize = 0x30;
const IFLS: usize = 0x34;
const IMSC: usize = 0x38;
const ICR: usize = 0x44;

const FR_RXFE: u32 = 1 << 4;
const FR_TXFF: u32 = 1 << 5;
const FR_BUSY: u32 = 1 << 3;
const LCRH_FEN: u32 = 1 << 4;
const LCRH_WLEN_8: u32 = 0b11 << 5;
const CR_UARTEN: u32 = 1 << 0;
const CR_TXE: u32 = 1 << 8;
const CR_RXE: u32 = 1 << 9;
const IMSC_RXIM: u32 = 1 << 4;
const IMSC_RTIM: u32 = 1 << 6;

/// Minimal serial console trait shared across board UART implementations.
pub trait Console {
    fn write_byte(&mut self, byte: u8);
}

/// Memory-mapped PL011 UART instance.
pub struct Pl011 {
    base: usize,
    initialized: bool,
}

impl Pl011 {
    #[must_use]
    pub const fn new(base: usize) -> Self {
        Self {
            base,
            initialized: false,
        }
    }

    /// Rebind the UART base address and initialize control registers cleanly for
    /// both QEMU and physical Raspberry Pi 3 B.
    pub fn init(&mut self, base: usize) {
        self.base = base;
        arch::dsb_sy();
        while (self.read_reg(FR) & FR_BUSY) != 0 {
            core::hint::spin_loop();
        }
        self.write_reg(CR, 0);
        self.write_reg(ICR, 0x7ff);
        self.write_reg(IMSC, 0);
        // Preserve firmware-configured baud divisors when present; otherwise default to
        // 115200 baud on BCM2837's 48 MHz PL011 clock (48_000_000 / (16 * 115200) = 26.0416).
        if self.read_reg(IBRD) == 0 && self.read_reg(FBRD) == 0 {
            self.write_reg(IBRD, 26);
            self.write_reg(FBRD, 3);
        }
        self.write_reg(LCRH, LCRH_FEN | LCRH_WLEN_8);
        self.write_reg(CR, CR_UARTEN | CR_TXE | CR_RXE);
        arch::dsb_sy();
        self.initialized = true;
    }

    /// Enable PL011 receive and receive-timeout interrupts (`RXIM | RTIM`).
    pub fn enable_rx_irq(&mut self) {
        arch::dsb_sy();
        self.write_reg(IFLS, 0b001 << 3); // 1/4 FIFO (4 bytes) RX watermark
        self.write_reg(ICR, 0x7ff);
        self.write_reg(IMSC, IMSC_RXIM | IMSC_RTIM);
        arch::dsb_sy();
    }

    /// Read one pending byte from the hardware RX FIFO, if present.
    pub fn try_read_hw(&self) -> Option<u8> {
        if !self.initialized || (self.read_reg(FR) & FR_RXFE) != 0 {
            return None;
        }
        Some((self.read_reg(DR) & 0xff) as u8)
    }

    /// Clear PL011 receive and receive-timeout interrupt flags (`RXIC | RTIC`).
    pub fn clear_rx_irqs(&self) {
        self.write_reg(ICR, IMSC_RXIM | IMSC_RTIM);
    }

    #[inline]
    fn read_reg(&self, offset: usize) -> u32 {
        let ptr = (self.base + offset) as *const u32;
        // SAFETY: `self.base` is the validated MMIO base of the PL011 UART peripheral.
        unsafe { ptr.read_volatile() }
    }

    #[inline]
    fn write_reg(&self, offset: usize, value: u32) {
        let ptr = (self.base + offset) as *mut u32;
        // SAFETY: `self.base` is the validated MMIO base of the PL011 UART peripheral.
        unsafe { ptr.write_volatile(value) }
    }
}

impl Console for Pl011 {
    fn write_byte(&mut self, byte: u8) {
        if !self.initialized {
            self.init(self.base);
        }
        while (self.read_reg(FR) & FR_TXFF) != 0 {
            core::hint::spin_loop();
        }
        self.write_reg(DR, u32::from(byte));
    }
}

impl Write for Pl011 {
    fn write_str(&mut self, s: &str) -> fmt::Result {
        for byte in s.bytes() {
            if byte == b'\n' {
                self.write_byte(b'\r');
            }
            self.write_byte(byte);
        }
        Ok(())
    }
}

/// Non-IRQ-disabling TX spinlock so 115200-baud TX FIFO waits never mask PL011 RX IRQ 57.
static TX_LOCK: AtomicBool = AtomicBool::new(false);

#[expect(
    clippy::cast_possible_truncation,
    reason = "hatos-kernel targets 64-bit AArch64 where usize is 64 bits"
)]
static UART_BASE: AtomicUsize = AtomicUsize::new(DEFAULT_PL011_BASE as usize);
static UART_INITIALIZED: AtomicBool = AtomicBool::new(false);

static RX_QUEUE: IrqSpinLock<Option<RingBuf>> = IrqSpinLock::new(None);

struct TxGuard;

impl TxGuard {
    fn lock() -> Self {
        while TX_LOCK
            .compare_exchange_weak(false, true, Ordering::Acquire, Ordering::Relaxed)
            .is_err()
        {
            core::hint::spin_loop();
        }
        Self
    }

    /// Spin at most `spins` times for the TX lock; `None` if it stays busy.
    fn lock_bounded(spins: u32) -> Option<Self> {
        for _ in 0..spins {
            if TX_LOCK
                .compare_exchange_weak(false, true, Ordering::Acquire, Ordering::Relaxed)
                .is_ok()
            {
                return Some(Self);
            }
            core::hint::spin_loop();
        }
        None
    }
}

impl Drop for TxGuard {
    fn drop(&mut self) {
        TX_LOCK.store(false, Ordering::Release);
    }
}

fn current_uart() -> Pl011 {
    Pl011 {
        base: UART_BASE.load(Ordering::Acquire),
        initialized: UART_INITIALIZED.load(Ordering::Acquire),
    }
}

/// Initialize or rebind the global PL011 console.
pub fn init_console(base: usize) {
    let _tx = TxGuard::lock();
    let mut uart = Pl011::new(base);
    uart.init(base);
    UART_BASE.store(base, Ordering::Release);
    UART_INITIALIZED.store(true, Ordering::Release);
}

/// Allocate the RX ring buffer and unmask PL011 RX interrupts on BCM2835 IRQ 57.
pub fn init_rx() {
    *RX_QUEUE.lock() = Some(RingBuf::new(4096));
    let _tx = TxGuard::lock();
    let mut uart = current_uart();
    uart.enable_rx_irq();
    drivers::irq::enable_uart0_irq();
}

/// Drain the hardware RX FIFO into the software queue (invoked by IRQ 57 and polling paths).
///
/// Never acquires the TX lock so RX IRQ 57 can preempt slow serial TX without deadlocking.
pub fn drain_rx() {
    if !UART_INITIALIZED.load(Ordering::Acquire) {
        return;
    }
    let uart = current_uart();
    let mut queue_guard = RX_QUEUE.lock();
    let mut tmp = [0u8; 64];
    let mut n = 0usize;
    while n < tmp.len() {
        let Some(byte) = uart.try_read_hw() else {
            break;
        };
        tmp[n] = if byte == b'\r' { b'\n' } else { byte };
        n += 1;
    }
    uart.clear_rx_irqs();
    if n > 0
        && let Some(queue) = queue_guard.as_mut()
    {
        let _ = queue.write(&tmp[..n]);
    }
}

/// Write raw console bytes (translating `\n` -> `\r\n`) without masking IRQs.
pub fn write_bytes(src: &[u8]) {
    let _tx = TxGuard::lock();
    let mut uart = current_uart();
    for &byte in src {
        if byte == b'\n' {
            uart.write_byte(b'\r');
        }
        uart.write_byte(byte);
    }
}

/// Drop bytes received while the boot console was reading USB input.
pub(super) fn discard_rx() {
    drain_rx();
    if let Some(queue) = RX_QUEUE.lock().as_mut() {
        queue.clear();
    }
}

/// Return whether buffered serial RX bytes are available to read.
#[must_use]
pub fn has_rx_data() -> bool {
    drain_rx();
    RX_QUEUE
        .lock()
        .as_ref()
        .is_some_and(|queue| !queue.is_empty())
}

/// Read up to `dst.len()` received bytes from the serial RX buffer without blocking.
pub fn read_rx(dst: &mut [u8]) -> usize {
    drain_rx();
    RX_QUEUE.lock().as_mut().map_or(0, |queue| queue.read(dst))
}

/// TX-lock attempts before panic output goes ahead without the lock.
const PANIC_LOCK_SPINS: u32 = 1_000_000;

/// Write raw bytes (translating `\n` -> `\r\n`) from the panic path.
///
/// Waits a bounded time for the TX lock, then writes without it, so a lock
/// held by a parked CPU or by the panicking CPU itself (a panic inside
/// `kprintln!`) cannot deadlock the panic handler. Output may then interleave.
pub fn panic_write(src: &[u8]) {
    let _tx = TxGuard::lock_bounded(PANIC_LOCK_SPINS);
    let mut uart = current_uart();
    for &byte in src {
        if byte == b'\n' {
            uart.write_byte(b'\r');
        }
        uart.write_byte(byte);
    }
}

/// Formatted write helper invoked by `kprint!` / `kprintln!`.
pub fn _print(args: fmt::Arguments<'_>) {
    let _tx = TxGuard::lock();
    let mut uart = current_uart();
    let _ = uart.write_fmt(args);
}

#[macro_export]
macro_rules! kprint {
    ($($arg:tt)*) => {
        $crate::drivers::pl011::_print(format_args!($($arg)*))
    };
}

#[macro_export]
macro_rules! kprintln {
    () => {
        $crate::kprint!("\n")
    };
    ($($arg:tt)*) => {
        $crate::drivers::pl011::_print(format_args!("{}\n", format_args!($($arg)*)))
    };
}
