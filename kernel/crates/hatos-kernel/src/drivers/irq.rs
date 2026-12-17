//! BCM2836 ARM Local Interrupt Controller (`0x4000_0000`) and BCM2835 IRQ Controller (`0x3f00_b200`).
#![expect(
    unsafe_code,
    reason = "Interrupt controllers are programmed via volatile MMIO registers"
)]

use crate::{arch, drivers, mm};
use core::sync::atomic::{AtomicUsize, Ordering};
use kernel_core::dtb::{DEFAULT_ARMCTRL_INTC_BASE, DEFAULT_LOCAL_INTC_BASE};

const LOCAL_GPU_ROUTING: usize = 0x0c;
const LOCAL_TIMER_INT_CTRL: usize = 0x40;
const LOCAL_IRQ_SOURCE: usize = 0x60;
const LOCAL_CNTPNSIRQ_BIT: u32 = 1 << 1;
const LOCAL_GPU_IRQ_BIT: u32 = 1 << 8;

// Offsets relative to the BCM2835 armctrl-ic base (`0x3f00_b200`, size `0x200`).
const ARMCTRL_IRQ_PENDING_2: usize = 0x08;
const ARMCTRL_ENABLE_IRQS_2: usize = 0x14;
const ARMCTRL_DISABLE_IRQS_1: usize = 0x1c;
const ARMCTRL_DISABLE_IRQS_2: usize = 0x20;
const ARMCTRL_DISABLE_BASIC: usize = 0x24;
/// BCM2835 GPU IRQ 57 (PL011 UART0) = bit 25 in IRQ bank 2 (`57 - 32`).
const UART0_IRQ_BANK2_BIT: u32 = 1 << 25;

static LOCAL_INTC_VA: AtomicUsize = AtomicUsize::new(0);
static ARMCTRL_VA: AtomicUsize = AtomicUsize::new(0);

/// Initialize interrupt controller MMIO mappings and mask all peripheral IRQs cleanly.
pub fn init(local_intc_pa: u64, armctrl_pa: u64) {
    let local_base = mm::phys_to_virt(if local_intc_pa == 0 {
        DEFAULT_LOCAL_INTC_BASE
    } else {
        local_intc_pa
    });
    let arm_base = mm::phys_to_virt(if armctrl_pa == 0 {
        DEFAULT_ARMCTRL_INTC_BASE
    } else {
        armctrl_pa
    });
    LOCAL_INTC_VA.store(local_base, Ordering::Release);
    ARMCTRL_VA.store(arm_base, Ordering::Release);

    // Route BCM2835 GPU/peripheral IRQs (including PL011 UART0) to Core 0 IRQ and mask leftovers.
    arch::dsb_sy();
    write_u32(local_base + LOCAL_GPU_ROUTING, 0);
    write_u32(arm_base + ARMCTRL_DISABLE_IRQS_1, u32::MAX);
    write_u32(arm_base + ARMCTRL_DISABLE_IRQS_2, u32::MAX);
    write_u32(arm_base + ARMCTRL_DISABLE_BASIC, u32::MAX);
    arch::dsb_sy();
}

/// Enable the ARM Generic Timer (`CNTPNSIRQ`) interrupt route on `cpu_id`.
pub fn enable_local_timer(cpu_id: usize) {
    let base = LOCAL_INTC_VA.load(Ordering::Acquire);
    if base == 0 {
        return;
    }
    let reg = base + LOCAL_TIMER_INT_CTRL + (cpu_id & 3) * 4;
    let current = read_u32(reg);
    write_u32(reg, current | LOCAL_CNTPNSIRQ_BIT);
    arch::dsb_sy();
}

/// Unmask PL011 UART0 (GPU IRQ 57) in the BCM2835 peripheral interrupt controller.
pub fn enable_uart0_irq() {
    let arm_base = ARMCTRL_VA.load(Ordering::Acquire);
    if arm_base == 0 {
        return;
    }
    arch::dsb_sy();
    write_u32(arm_base + ARMCTRL_ENABLE_IRQS_2, UART0_IRQ_BANK2_BIT);
    arch::dsb_sy();
}

/// Dispatch pending IRQs for the calling CPU core; returns `true` if a timer tick fired.
pub fn dispatch() -> bool {
    // A panicking CPU asks the others to stop; they park here.
    crate::obs::park_if_stopping();
    let base = LOCAL_INTC_VA.load(Ordering::Acquire);
    if base == 0 {
        return false;
    }
    let cpu_id = arch::cpu_id();
    let src = read_u32(base + LOCAL_IRQ_SOURCE + (cpu_id & 3) * 4);
    let mut timer_fired = false;

    if (src & LOCAL_CNTPNSIRQ_BIT) != 0 {
        drivers::timer::handle_tick(cpu_id);
        timer_fired = true;
    }
    if (src & LOCAL_GPU_IRQ_BIT) != 0 {
        let arm_base = ARMCTRL_VA.load(Ordering::Acquire);
        if arm_base != 0 {
            let pending2 = read_u32(arm_base + ARMCTRL_IRQ_PENDING_2);
            if (pending2 & UART0_IRQ_BANK2_BIT) != 0 {
                drivers::pl011::drain_rx();
            }
        }
    }
    timer_fired
}

#[inline]
fn read_u32(addr: usize) -> u32 {
    // SAFETY: `addr` points to a validated BCM2836/BCM2835 interrupt controller MMIO register.
    unsafe { (addr as *const u32).read_volatile() }
}

#[inline]
fn write_u32(addr: usize, value: u32) {
    // SAFETY: `addr` points to a validated BCM2836/BCM2835 interrupt controller MMIO register.
    unsafe { (addr as *mut u32).write_volatile(value) }
}
