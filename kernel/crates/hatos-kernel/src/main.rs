//! Minimal Linux-ABI `AArch64` Rust kernel for HATOS on Raspberry Pi 3 B.
#![no_std]
#![no_main]

extern crate alloc;

mod arch;
mod drivers;
mod mm;
mod sync;
mod syscall;

use alloc::vec::Vec;
use core::{panic::PanicInfo, sync::atomic::Ordering};
use kernel_core::{
    cpio,
    dtb::{self, BoardInfo, DEFAULT_PL011_BASE, PhysRange},
};

/// Honest kernel identification exposed at boot and in `/proc/version`.
pub const KERNEL_VERSION: &str = "HATOS-kernel 0.1.0 (aarch64-rust)";

#[cfg(has_initramfs)]
static INITRAMFS: &[u8] = include_bytes!(env!("HATOS_INITRAMFS_CPIO"));

#[cfg(not(has_initramfs))]
static INITRAMFS: &[u8] = &[];

#[expect(
    unsafe_code,
    reason = "Linker symbols and DTB physical address cross the assembly boot boundary"
)]
fn kernel_phys_range() -> PhysRange {
    unsafe extern "C" {
        static __kernel_start: u8;
        static __kernel_end: u8;
    }
    let start = mm::virt_to_phys((&raw const __kernel_start) as u64);
    let end = mm::virt_to_phys((&raw const __kernel_end) as u64);
    PhysRange {
        base: start,
        size: end.saturating_sub(start),
    }
}

#[expect(
    unsafe_code,
    reason = "Reading firmware-provided DTB from the higher-half direct PhysMap"
)]
fn read_dtb_slice(dtb_phys: usize) -> Option<&'static [u8]> {
    if dtb_phys == 0 || !dtb_phys.is_multiple_of(4) {
        return None;
    }
    let dtb_virt = mm::phys_to_virt(dtb_phys as u64);
    // SAFETY: `dtb_phys` was passed in x0 by QEMU or Pi firmware and is mapped in PhysMap.
    let header = unsafe { core::slice::from_raw_parts(dtb_virt as *const u8, 8) };
    let magic = u32::from_be_bytes([header[0], header[1], header[2], header[3]]);
    if magic != 0xd00d_feed {
        return None;
    }
    let total_size = u32::from_be_bytes([header[4], header[5], header[6], header[7]]) as usize;
    if !(40..=2 * 1024 * 1024).contains(&total_size) {
        return None;
    }
    // SAFETY: Header validated magic and bounded `total_size` for the firmware DTB.
    Some(unsafe { core::slice::from_raw_parts(dtb_virt as *const u8, total_size) })
}

/// Primary CPU kernel entry point invoked from `arch::boot` after enabling higher-half MMU.
///
/// # Panics
/// Panics if early memory allocation or page-table setup fails.
#[expect(
    unsafe_code,
    reason = "Kernel entry point symbol is invoked directly by arch::boot assembly"
)]
#[unsafe(no_mangle)]
pub extern "C" fn kmain(dtb_pa: usize) -> ! {
    drivers::pl011::init_console(mm::phys_to_virt(DEFAULT_PL011_BASE));

    kprintln!("{KERNEL_VERSION}");
    kprintln!(
        "boot: cpu={} EL={} cntfrq={} Hz dtb={:#x}",
        arch::cpu_id(),
        arch::current_el(),
        arch::cntfrq_el0(),
        dtb_pa
    );

    let (board, dtb_size) = if let Some(dtb_bytes) = read_dtb_slice(dtb_pa) {
        match dtb::parse_dtb(dtb_bytes) {
            Ok(board) => {
                if board.pl011_base != DEFAULT_PL011_BASE {
                    drivers::pl011::init_console(mm::phys_to_virt(board.pl011_base));
                }
                (board, dtb_bytes.len() as u64)
            }
            Err(error) => {
                kprintln!("dtb: parse error: {error:?}");
                (BoardInfo::default(), 0)
            }
        }
    } else {
        kprintln!("dtb: not present or invalid magic at {dtb_pa:#x}");
        (BoardInfo::default(), 0)
    };

    log_board(&board);
    init_memory(&board, dtb_pa as u64, dtb_size);

    // Verify 3-level TTBR0_EL1 user page-table mapping, translation, and teardown.
    let mut test_pt = arch::pmap::PageTable::new().expect("test page table");
    let test_frame = mm::alloc_zeroed_frame().expect("test user frame");
    test_pt
        .map_page(
            0x0040_0000,
            test_frame,
            arch::pmap::MapFlags::READ | arch::pmap::MapFlags::WRITE | arch::pmap::MapFlags::USER,
        )
        .expect("map test page");
    assert_eq!(test_pt.translate(0x0040_0123), Some(test_frame + 0x123));
    test_pt.activate();
    let test_pt_root = test_pt.root_pa();
    let empty_ttbr0 = mm::alloc_zeroed_frame().expect("empty ttbr0 frame");
    arch::pmap::clear_boot_identity_map(empty_ttbr0);
    drop(test_pt);
    mm::free_frame(test_frame);
    kprintln!("mm: ttbr0_pmap=ok (test_root={test_pt_root:#x})");

    // Self-check kernel heap allocation via `alloc`.
    let mut probe = Vec::with_capacity(64);
    for i in 0u32..64 {
        probe.push(i);
    }
    let sum: u32 = probe.iter().sum();
    kprintln!(
        "mm: heap={} MiB alloc_check={} (sum={sum})",
        mm::KERNEL_HEAP_BYTES / (1024 * 1024),
        if sum == 2016 { "ok" } else { "fail" }
    );

    // Install exception vectors, interrupt controller, timer, and hardware RNG on CPU 0.
    arch::exceptions::init();
    arch::smp::init_cpu(0);
    drivers::irq::init(board.local_intc_base, board.armctrl_intc_base);
    drivers::timer::init_global();
    drivers::timer::init_cpu(0);
    arch::irq_enable();

    drivers::rng::init(board.rng_base);
    let mut entropy = [0u8; 16];
    drivers::rng::fill_bytes(&mut entropy);
    kprintln!(
        "rng: ok sample={:02x}{:02x}{:02x}{:02x}",
        entropy[0],
        entropy[1],
        entropy[2],
        entropy[3]
    );

    // Bring up secondary Cortex-A53 cores and wait briefly to observe SMP timer ticks.
    arch::smp::boot_secondary_cpus(&board);
    let wait_until = drivers::timer::uptime_ns().saturating_add(50_000_000);
    while drivers::timer::uptime_ns() < wait_until {
        arch::wfi();
    }
    kprintln!(
        "smp: online_cpus={} self_cpu={} ticks=[{}, {}, {}, {}]",
        arch::smp::online_count(),
        arch::smp::current_cpu().cpu_id,
        arch::smp::cpu(0).timer_ticks.load(Ordering::Relaxed),
        arch::smp::cpu(1).timer_ticks.load(Ordering::Relaxed),
        arch::smp::cpu(2).timer_ticks.load(Ordering::Relaxed),
        arch::smp::cpu(3).timer_ticks.load(Ordering::Relaxed)
    );

    log_initramfs();
    launch_phase1b_shell();
}

fn launch_phase1b_shell() -> ! {
    let elf_bytes = cpio::iter(INITRAMFS)
        .filter_map(Result::ok)
        .find(|entry| entry.path == "bin/hatos-shell")
        .map(|entry| entry.data)
        .expect("embedded initramfs must contain bin/hatos-shell");

    let mut vm = mm::vm::VmSpace::new().expect("user VmSpace");
    let loaded = vm
        .load_elf(elf_bytes)
        .expect("load static ELF64 hatos-shell");
    let mut random16 = [0u8; 16];
    drivers::rng::fill_bytes(&mut random16);
    let sp = vm
        .setup_user_stack(
            &["/bin/hatos-shell", "--command", "pid"],
            &["PATH=/bin"],
            loaded,
            random16,
        )
        .expect("setup initial EL0 stack");

    kprintln!(
        "el0: launching /bin/hatos-shell entry={:#x} sp={:#x}",
        loaded.entry,
        sp
    );
    syscall::install_active_vm(vm);
    arch::exceptions::enter_user_mode(loaded.entry, sp)
}

fn log_board(board: &BoardInfo) {
    kprintln!("dtb: model=\"{}\"", board.model.as_str());
    kprintln!("dtb: bootargs=\"{}\"", board.bootargs.as_str());
    kprintln!(
        "dtb: cpus={} release_addrs=[{:#x}, {:#x}, {:#x}, {:#x}]",
        board.cpu_count,
        board.cpu_release_addrs[0],
        board.cpu_release_addrs[1],
        board.cpu_release_addrs[2],
        board.cpu_release_addrs[3]
    );
    kprintln!(
        "dtb: pl011={:#x} local_intc={:#x} armctrl={:#x} rng={:#x}",
        board.pl011_base,
        board.local_intc_base,
        board.armctrl_intc_base,
        board.rng_base
    );
    for (index, range) in board.memory().iter().enumerate() {
        kprintln!(
            "dtb: memory[{index}] base={:#x} size={:#x} ({} MiB)",
            range.base,
            range.size,
            range.size / (1024 * 1024)
        );
    }
}

fn init_memory(board: &BoardInfo, dtb_pa: u64, dtb_size: u64) {
    let mut reserved = [PhysRange::default(); 20];
    let mut count = 0usize;
    for &r in board.reserved() {
        if count < reserved.len() {
            reserved[count] = r;
            count += 1;
        }
    }
    reserved[count] = kernel_phys_range();
    count += 1;
    if dtb_size > 0 {
        reserved[count] = PhysRange {
            base: dtb_pa,
            size: dtb_size,
        };
        count += 1;
    }

    let default_mem = [PhysRange {
        base: 0,
        size: 0x3c00_0000,
    }];
    let memory = if board.memory().is_empty() {
        &default_mem[..]
    } else {
        board.memory()
    };

    mm::init(memory, &reserved[..count]);
    let (total, free) = mm::memory_bytes();
    kprintln!(
        "mm: frames total={} MiB free={} MiB",
        total / (1024 * 1024),
        free / (1024 * 1024)
    );
}

fn log_initramfs() {
    if INITRAMFS.is_empty() {
        kprintln!("initramfs: none embedded");
        return;
    }
    let mut count = 0usize;
    for entry in cpio::iter(INITRAMFS) {
        match entry {
            Ok(_) => count += 1,
            Err(error) => {
                kprintln!("initramfs: cpio error: {error:?}");
                return;
            }
        }
    }
    kprintln!(
        "initramfs: {} bytes, {} cpio entries",
        INITRAMFS.len(),
        count
    );
}

#[panic_handler]
fn panic(info: &PanicInfo<'_>) -> ! {
    kprintln!("KERNEL PANIC: {info}");
    arch::halt_forever()
}
