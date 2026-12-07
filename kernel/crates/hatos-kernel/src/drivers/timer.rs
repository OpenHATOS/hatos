//! ARM Generic Timer (`CNTP_*`) 100 Hz tick driver using dynamic `CNTFRQ_EL0`.
#![expect(
    unsafe_code,
    reason = "ARM Generic Timer registers CNTP_TVAL_EL0 and CNTP_CTL_EL0 require inline assembly"
)]

use crate::{arch, drivers};
use core::{
    arch::asm,
    sync::atomic::{AtomicI64, AtomicU64, Ordering},
};

/// Kernel scheduler tick rate in Hz.
pub const TICK_HZ: u64 = 100;

static BOOT_CNT: AtomicU64 = AtomicU64::new(0);
static TICKS_PER_IRQ: AtomicU64 = AtomicU64::new(625_000);
static REALTIME_OFFSET_NS: AtomicI64 = AtomicI64::new(0);

/// Record the boot-time counter baseline and compute tick interval from `CNTFRQ_EL0`.
pub fn init_global() {
    let freq = arch::cntfrq_el0().max(TICK_HZ);
    TICKS_PER_IRQ.store(freq / TICK_HZ, Ordering::Release);
    BOOT_CNT.store(arch::cntpct_el0(), Ordering::Release);
}

/// Enable the 100 Hz physical timer interrupt on `cpu_id`.
pub fn init_cpu(cpu_id: usize) {
    let interval = TICKS_PER_IRQ.load(Ordering::Acquire);
    drivers::irq::enable_local_timer(cpu_id);
    // SAFETY: Programming `CNTP_TVAL_EL0` and enabling `CNTP_CTL_EL0` in EL1 is architecturally valid.
    unsafe {
        asm!(
            "msr cntp_tval_el0, {0}",
            "mov x9, #1",
            "msr cntp_ctl_el0, x9",
            "isb",
            in(reg) interval,
            out("x9") _,
            options(nostack, preserves_flags),
        );
    }
}

/// Handle a physical timer tick IRQ on `cpu_id` and re-arm the next tick.
pub fn handle_tick(cpu_id: usize) {
    let interval = TICKS_PER_IRQ.load(Ordering::Acquire);
    // SAFETY: Writing `CNTP_TVAL_EL0` clears the pending timer interrupt and schedules the next tick.
    unsafe {
        asm!(
            "msr cntp_tval_el0, {0}",
            in(reg) interval,
            options(nostack, preserves_flags),
        );
    }
    arch::smp::cpu(cpu_id)
        .timer_ticks
        .fetch_add(1, Ordering::Relaxed);
    drivers::watchdog::tick(cpu_id);
}

/// Raw monotonic counter ticks elapsed since [`init_global`].
#[must_use]
pub fn uptime_ticks() -> u64 {
    arch::cntpct_el0().saturating_sub(BOOT_CNT.load(Ordering::Acquire))
}

/// Monotonic nanoseconds elapsed since [`init_global`].
#[must_use]
pub fn uptime_ns() -> u64 {
    let freq = u128::from(arch::cntfrq_el0().max(1));
    let ticks = u128::from(uptime_ticks());
    u64::try_from((ticks * 1_000_000_000) / freq).unwrap_or(u64::MAX)
}

/// Set the `CLOCK_REALTIME` wall clock to `unix_ns` nanoseconds since the Unix epoch.
pub fn set_realtime_ns(unix_ns: u64) {
    let mono = uptime_ns().cast_signed();
    let offset = unix_ns.cast_signed().wrapping_sub(mono);
    REALTIME_OFFSET_NS.store(offset, Ordering::Release);
}

/// Current `CLOCK_REALTIME` nanoseconds since the Unix epoch.
#[must_use]
pub fn realtime_ns() -> u64 {
    let mono = uptime_ns().cast_signed();
    let offset = REALTIME_OFFSET_NS.load(Ordering::Acquire);
    mono.wrapping_add(offset).max(0).cast_unsigned()
}

/// Busy-wait for at least `us` microseconds using the ARM Generic Timer counter.
pub fn delay_us(us: u64) {
    let target = uptime_ns().saturating_add(us.saturating_mul(1000));
    while uptime_ns() < target {
        core::hint::spin_loop();
    }
}
