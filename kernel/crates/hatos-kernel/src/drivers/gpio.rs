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
use alloc::string::String;
use core::fmt::Write as _;
use kernel_core::{abi::errno, periph::is_header_gpio_allowed};

const GPIO_PA: u64 = 0x3f20_0000;
const GPFSEL0: usize = 0x00;
const GPSET0: usize = 0x1c;
const GPCLR0: usize = 0x28;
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

/// Drive digital output `pin` (`0..=53`) high (`GPSET`) or low (`GPCLR`).
pub fn write_level(pin: u32, high: bool) {
    if pin > 53 {
        return;
    }
    let base_off = if high { GPSET0 } else { GPCLR0 };
    let reg = base_off + ((pin / 32) as usize) * 4;
    let bit = 1u32 << (pin % 32);
    write_u32(reg, bit);
    arch::dsb_sy();
}

/// Apply a userspace `/dev/gpiochip0` text command (`out <pin> <0|1>`, `in <pin>`, `pull <pin> <none|up|down>`).
///
/// # Errors
/// Returns `-EINVAL` for malformed commands or `-EACCES` for reserved non-header pins.
pub fn user_command(cmd: &str) -> Result<(), i64> {
    for line in cmd.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let mut parts = trimmed.split_whitespace();
        let op = parts.next().ok_or(-errno::EINVAL)?;
        let pin = parts
            .next()
            .and_then(|s| s.parse::<u32>().ok())
            .ok_or(-errno::EINVAL)?;
        if !is_header_gpio_allowed(pin) {
            return Err(-errno::EACCES);
        }
        match op {
            "in" => set_function(pin, GpioFunc::Input),
            "out" => {
                let val = parts.next().ok_or(-errno::EINVAL)?;
                let high = match val {
                    "0" => false,
                    "1" => true,
                    _ => return Err(-errno::EINVAL),
                };
                write_level(pin, high);
                set_function(pin, GpioFunc::Output);
            }
            "pull" => {
                let bias = match parts.next() {
                    Some("none") => GpioPull::None,
                    Some("up") => GpioPull::Up,
                    Some("down") => GpioPull::Down,
                    _ => return Err(-errno::EINVAL),
                };
                set_pull(pin, bias);
            }
            _ => return Err(-errno::EINVAL),
        }
    }
    Ok(())
}

/// Format `/proc/gpio` summary for 40-pin header GPIOs (`2..=27`).
#[must_use]
pub fn status_text() -> String {
    let mut out = String::from("chip=gpiochip0 lines=54 header_pins=2..=27\n");
    for pin in 2..=27u32 {
        let fsel = get_function(pin);
        let lvl = u8::from(read_level(pin));
        let mode = match fsel {
            0b000 => "in",
            0b001 => "out",
            0b100 => "alt0",
            0b101 => "alt1",
            0b110 => "alt2",
            0b111 => "alt3",
            0b011 => "alt4",
            0b010 => "alt5",
            _ => "?",
        };
        let _ = writeln!(out, "gpio{pin:02} func={mode} level={lvl}");
    }
    out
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
