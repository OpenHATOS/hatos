//! ARM `PrimeCell` PL011 UART driver (BCM2837 UART0).
#![expect(
    unsafe_code,
    reason = "PL011 UART accesses memory-mapped hardware registers via volatile reads and writes"
)]

use crate::{arch, sync::IrqSpinLock};
use core::fmt::{self, Write};
use kernel_core::dtb::DEFAULT_PL011_BASE;

const DR: usize = 0x00;
const FR: usize = 0x18;
const LCRH: usize = 0x2c;
const CR: usize = 0x30;
const IMSC: usize = 0x38;
const ICR: usize = 0x44;

const FR_TXFF: u32 = 1 << 5;
const FR_BUSY: u32 = 1 << 3;
const LCRH_FEN: u32 = 1 << 4;
const LCRH_WLEN_8: u32 = 0b11 << 5;
const CR_UARTEN: u32 = 1 << 0;
const CR_TXE: u32 = 1 << 8;
const CR_RXE: u32 = 1 << 9;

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

    /// Rebind the UART base address (e.g. after DTB discovery or MMU higher-half mapping)
    /// and initialize control registers cleanly for both QEMU and physical Raspberry Pi 3 B.
    pub fn init(&mut self, base: usize) {
        self.base = base;
        // BCM2835/2837 peripheral boundary barrier before touching UART registers.
        arch::dsb_sy();

        // Wait for any in-flight firmware characters before disabling the UART.
        while (self.read_reg(FR) & FR_BUSY) != 0 {
            core::hint::spin_loop();
        }
        // Disable UART while configuring line control and interrupt masks.
        self.write_reg(CR, 0);
        // Clear all pending interrupts and mask them until the IRQ subsystem is up.
        self.write_reg(ICR, 0x7ff);
        self.write_reg(IMSC, 0);
        // Preserve firmware-configured baud divisors (IBRD/FBRD) for physical Pi 3 compatibility,
        // and enable 8N1 mode with hardware FIFOs.
        self.write_reg(LCRH, LCRH_FEN | LCRH_WLEN_8);
        // Enable UART, TX, and RX.
        self.write_reg(CR, CR_UARTEN | CR_TXE | CR_RXE);
        arch::dsb_sy();
        self.initialized = true;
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

/// Global IRQ-safe serial console protected by [`IrqSpinLock`].
#[expect(
    clippy::cast_possible_truncation,
    reason = "hatos-kernel targets 64-bit AArch64 where usize is 64 bits"
)]
pub static CONSOLE: IrqSpinLock<Pl011> = IrqSpinLock::new(Pl011::new(DEFAULT_PL011_BASE as usize));

/// Initialize or rebind the global PL011 console.
pub fn init_console(base: usize) {
    CONSOLE.lock().init(base);
}

/// Formatted write helper invoked by `kprint!` / `kprintln!`.
pub fn _print(args: fmt::Arguments<'_>) {
    let mut console = CONSOLE.lock();
    let _ = console.write_fmt(args);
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
