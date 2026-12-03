//! Minimal Linux-ABI `AArch64` Rust kernel for HATOS on Raspberry Pi 3 B.
#![no_std]
#![no_main]

mod arch;
mod drivers;
mod sync;

use core::panic::PanicInfo;
use kernel_core::{
    cpio,
    dtb::{self, DEFAULT_PL011_BASE},
};

/// Honest kernel identification exposed at boot and in `/proc/version`.
pub const KERNEL_VERSION: &str = "HATOS-kernel 0.1.0 (aarch64-rust)";

#[cfg(has_initramfs)]
static INITRAMFS: &[u8] = include_bytes!(env!("HATOS_INITRAMFS_CPIO"));

#[cfg(not(has_initramfs))]
static INITRAMFS: &[u8] = &[];

#[expect(
    unsafe_code,
    reason = "Linker symbols and DTB physical memory pointer are passed across the assembly boot boundary"
)]
fn read_dtb_slice(dtb_pa: usize) -> Option<&'static [u8]> {
    if dtb_pa == 0 || !dtb_pa.is_multiple_of(4) {
        return None;
    }
    // FDT header begins with big-endian magic (0xd00dfeed) followed by totalsize (u32).
    // SAFETY: `dtb_pa` was passed in x0 by QEMU or Pi firmware according to the ARM64 boot protocol.
    let header = unsafe { core::slice::from_raw_parts(dtb_pa as *const u8, 8) };
    let magic = u32::from_be_bytes([header[0], header[1], header[2], header[3]]);
    if magic != 0xd00d_feed {
        return None;
    }
    let total_size = u32::from_be_bytes([header[4], header[5], header[6], header[7]]) as usize;
    if !(40..=2 * 1024 * 1024).contains(&total_size) {
        return None;
    }
    // SAFETY: The FDT header validated magic and bounded `total_size` for the firmware-provided DTB.
    Some(unsafe { core::slice::from_raw_parts(dtb_pa as *const u8, total_size) })
}

#[expect(
    unsafe_code,
    reason = "Kernel entry point symbol is invoked directly by arch::boot assembly"
)]
#[unsafe(no_mangle)]
pub extern "C" fn kmain(dtb_pa: usize) -> ! {
    drivers::pl011::init_console(usize::try_from(DEFAULT_PL011_BASE).unwrap_or(0x3f20_1000));

    kprintln!("{KERNEL_VERSION}");
    kprintln!(
        "boot: cpu={} EL={} cntfrq={} Hz dtb={:#x}",
        arch::cpu_id(),
        arch::current_el(),
        arch::cntfrq_el0(),
        dtb_pa
    );

    if let Some(dtb_bytes) = read_dtb_slice(dtb_pa) {
        match dtb::parse_dtb(dtb_bytes) {
            Ok(board) => {
                if let Ok(pl011) = usize::try_from(board.pl011_base)
                    && pl011 != usize::try_from(DEFAULT_PL011_BASE).unwrap_or(0x3f20_1000)
                {
                    drivers::pl011::init_console(pl011);
                }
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
                for (index, range) in board.reserved().iter().enumerate() {
                    kprintln!(
                        "dtb: reserved[{index}] base={:#x} size={:#x}",
                        range.base,
                        range.size
                    );
                }
            }
            Err(error) => {
                kprintln!("dtb: parse error: {error:?}");
            }
        }
    } else {
        kprintln!("dtb: not present or invalid magic at {dtb_pa:#x}");
    }

    if INITRAMFS.is_empty() {
        kprintln!("initramfs: none embedded");
    } else {
        let mut count = 0usize;
        let mut ok = true;
        for entry in cpio::iter(INITRAMFS) {
            match entry {
                Ok(_) => count += 1,
                Err(error) => {
                    kprintln!("initramfs: cpio error: {error:?}");
                    ok = false;
                    break;
                }
            }
        }
        if ok {
            kprintln!(
                "initramfs: {} bytes, {} cpio entries",
                INITRAMFS.len(),
                count
            );
        }
    }

    kprintln!("HATOS-kernel Phase 0 boot OK");
    arch::halt_forever()
}

#[panic_handler]
fn panic(info: &PanicInfo<'_>) -> ! {
    kprintln!("KERNEL PANIC: {info}");
    arch::halt_forever()
}
