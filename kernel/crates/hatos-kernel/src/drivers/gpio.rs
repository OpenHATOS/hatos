//! BCM2835/BCM2837 GPIO controller driver (`0x3f20_0000`).
//!
//! Provides pin-function muxing (`GPFSEL*`), digital I/O, and pull-up/down bias
//! required by analog PWM audio (GPIO40/41), microSD SDHOST (GPIO48–53), and
//! CYW43438 SDIO Wi-Fi (GPIO34–39).
#![expect(
    unsafe_code,
    reason = "BCM2835 GPIO peripheral uses volatile MMIO register reads and writes"
)]

use crate::{arch, mm, sync::IrqSpinLock};

const GPIO_PA: u64 = 0x3f20_0000;
const GPFSEL0: usize = 0x00;
const GPLEV0: usize = 0x34;
const GPPUD: usize = 0x94;
const GPPUDCLK0: usize = 0x98;

/// Pin alternate function encoding in `GPFSELn` (3 bits per pin).
#[repr(u32)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[allow(dead_code)]
pub enum GpioFunc {
    Input = 0b000,
    Output = 0b001,
    Alt0 = 0b100,
    Alt1 = 0b101,
    Alt2 = 0b110,
    Alt3 = 0b111,
    Alt4 = 0b011,
    Alt5 = 0b010,
}

/// Internal pull resistor bias for a GPIO pin (`GPPUD`).
#[repr(u32)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[allow(dead_code)]
pub enum GpioPull {
    None = 0,
    Down = 1,
    Up = 2,
}

static GPIO_LOCK: IrqSpinLock<()> = IrqSpinLock::new(());

fn base() -> usize {
    mm::phys_to_virt(GPIO_PA)
}

fn read_u32(offset: usize) -> u32 {
    // SAFETY: `GPIO_PA + offset` is inside the mapped BCM2835 GPIO MMIO page.
    unsafe { ((base() + offset) as *const u32).read_volatile() }
}

fn write_u32(offset: usize, val: u32) {
    // SAFETY: `GPIO_PA + offset` is inside the mapped BCM2835 GPIO MMIO page.
    unsafe { ((base() + offset) as *mut u32).write_volatile(val) }
}

fn spin_cycles(count: u32) {
    for _ in 0..count {
        core::hint::spin_loop();
    }
}

/// Configure the 3-bit alternate function selector (`GPFSEL`) for `pin` (`0..=53`).
pub fn set_function(pin: u32, func: GpioFunc) {
    if pin > 53 {
        return;
    }
    let _guard = GPIO_LOCK.lock();
    let reg = GPFSEL0 + ((pin / 10) as usize) * 4;
    let shift = (pin % 10) * 3;
    let mut val = read_u32(reg);
    val &= !(0b111 << shift);
    val |= (func as u32) << shift;
    write_u32(reg, val);
    arch::dsb_sy();
}

/// Read the current 3-bit function selector for `pin` (`0..=53`).
#[must_use]
#[allow(dead_code)]
pub fn get_function(pin: u32) -> u32 {
    if pin > 53 {
        return 0;
    }
    let reg = GPFSEL0 + ((pin / 10) as usize) * 4;
    let shift = (pin % 10) * 3;
    (read_u32(reg) >> shift) & 0b111
}

/// Read the live logic level (`true` = high) of `pin` (`0..=53`) from `GPLEV`.
#[must_use]
pub fn read_level(pin: u32) -> bool {
    if pin > 53 {
        return false;
    }
    let reg = GPLEV0 + ((pin / 32) as usize) * 4;
    let bit = 1u32 << (pin % 32);
    (read_u32(reg) & bit) != 0
}

/// Program the pull-up/down bias for `pin` (`0..=53`) using the BCM2835 `GPPUD` sequence.
pub fn set_pull(pin: u32, pull: GpioPull) {
    if pin > 53 {
        return;
    }
    let _guard = GPIO_LOCK.lock();
    let clk_reg = GPPUDCLK0 + ((pin / 32) as usize) * 4;
    let bit = 1u32 << (pin % 32);
    write_u32(GPPUD, pull as u32);
    spin_cycles(300);
    write_u32(clk_reg, bit);
    spin_cycles(300);
    write_u32(GPPUD, 0);
    write_u32(clk_reg, 0);
    arch::dsb_sy();
}
