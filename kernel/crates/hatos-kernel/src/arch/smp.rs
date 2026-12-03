//! Multi-core (SMP) spin-table bring-up and per-CPU runtime state (`TPIDR_EL1`).
#![expect(
    unsafe_code,
    reason = "SMP bring-up writes spin-table physical mailboxes and configures per-CPU TPIDR_EL1"
)]

use crate::{arch, drivers, mm};
use core::{
    arch::asm,
    sync::atomic::{AtomicBool, AtomicU64, Ordering},
};
use kernel_core::dtb::{BoardInfo, MAX_CPUS};

/// Per-CPU state referenced via `TPIDR_EL1`.
#[repr(C, align(64))]
pub struct PerCpu {
    pub cpu_id: usize,
    pub online: AtomicBool,
    pub timer_ticks: AtomicU64,
}

impl PerCpu {
    const fn new(cpu_id: usize) -> Self {
        Self {
            cpu_id,
            online: AtomicBool::new(false),
            timer_ticks: AtomicU64::new(0),
        }
    }
}

static PER_CPU: [PerCpu; MAX_CPUS] = [
    PerCpu::new(0),
    PerCpu::new(1),
    PerCpu::new(2),
    PerCpu::new(3),
];

unsafe extern "C" {
    static secondary_entry: u8;
}

/// Bind `TPIDR_EL1` to the calling core's [`PerCpu`] record and mark it online.
pub fn init_cpu(cpu_id: usize) {
    let slot = cpu_id.min(MAX_CPUS - 1);
    let ptr = (&raw const PER_CPU[slot]) as u64;
    // SAFETY: `PER_CPU` has `'static` lifetime and each core writes its own `TPIDR_EL1`.
    unsafe {
        asm!("msr tpidr_el1, {0}", in(reg) ptr, options(nostack, preserves_flags));
    }
    PER_CPU[slot].online.store(true, Ordering::Release);
}

/// Return a shared reference to the calling core's [`PerCpu`] record.
#[allow(dead_code)]
#[must_use]
pub fn current_cpu() -> &'static PerCpu {
    &PER_CPU[arch::cpu_id().min(MAX_CPUS - 1)]
}

/// Return a shared reference to core `id`'s [`PerCpu`] record.
#[must_use]
pub fn cpu(id: usize) -> &'static PerCpu {
    &PER_CPU[id.min(MAX_CPUS - 1)]
}

/// Count how many CPUs are currently online.
#[must_use]
pub fn online_count() -> usize {
    PER_CPU
        .iter()
        .filter(|cpu| cpu.online.load(Ordering::Acquire))
        .count()
}

/// Wake secondary CPUs `1..board.cpu_count` via DTB spin-table release addresses.
pub fn boot_secondary_cpus(board: &BoardInfo) {
    let entry_virt = (&raw const secondary_entry) as u64;
    let entry_phys = mm::virt_to_phys(entry_virt);

    for &release_phys in board
        .cpu_release_addrs
        .iter()
        .take(board.cpu_count.min(MAX_CPUS))
        .skip(1)
    {
        if release_phys == 0 {
            continue;
        }
        let mailbox_virt = mm::phys_to_virt(release_phys);
        // SAFETY: `release_phys` is the DTB-declared 64-bit spin-table mailbox in reserved frame 0.
        unsafe {
            (mailbox_virt as *mut u64).write_volatile(entry_phys);
        }
        // Clean D-cache to Point of Coherency for bare-metal Pi 3 silicon before issuing `sev`.
        arch::cache::clean_dcache_poc(mailbox_virt, 8);
    }

    arch::dsb_sy();
    // SAFETY: `sev` wakes sleeping secondary cores waiting in `wfe` spin-table loops.
    unsafe {
        asm!("sev", options(nostack, preserves_flags));
    }

    // Wait up to ~500 ms for all secondary cores to come online.
    let deadline = drivers::timer::uptime_ticks().saturating_add(arch::cntfrq_el0() / 2);
    while online_count() < board.cpu_count.min(MAX_CPUS)
        && drivers::timer::uptime_ticks() < deadline
    {
        core::hint::spin_loop();
    }
}

/// Rust entry point for secondary cores (1..3) after enabling the MMU in `boot.rs`.
#[unsafe(no_mangle)]
pub extern "C" fn secondary_main(cpu_id: usize) -> ! {
    arch::exceptions::init();
    init_cpu(cpu_id);
    drivers::timer::init_cpu(cpu_id);
    arch::irq_enable();
    while !crate::sched::is_ready() {
        arch::wfi();
    }
    crate::sched::run_scheduler_loop(cpu_id)
}
