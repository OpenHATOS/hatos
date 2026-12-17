//! Minimal Linux-ABI `AArch64` Rust kernel for HATOS on Raspberry Pi 3 B.
#![no_std]
#![no_main]

#[cfg(target_arch = "aarch64")]
extern crate alloc;

#[cfg(target_arch = "aarch64")]
mod aarch64_main;
#[cfg(target_arch = "aarch64")]
mod arch;
#[cfg(target_arch = "aarch64")]
mod drivers;
#[cfg(target_arch = "aarch64")]
mod ipc;
#[cfg(target_arch = "aarch64")]
mod mm;
#[cfg(target_arch = "aarch64")]
mod net;
#[cfg(target_arch = "aarch64")]
mod obs;
#[cfg(target_arch = "aarch64")]
mod sched;
#[cfg(target_arch = "aarch64")]
mod sync;
#[cfg(target_arch = "aarch64")]
mod syscall;
#[cfg(target_arch = "aarch64")]
mod vfs;

/// Honest kernel identification exposed at boot and in `/proc/version`.
#[cfg(target_arch = "aarch64")]
pub const KERNEL_VERSION: &str = "HATOS-kernel 0.1.0 (aarch64-rust)";

/// Panic handler for non-`AArch64` builds of this binary, which only exist so
/// workspace-wide host builds link. They never boot, so there is no device to
/// report on; the `AArch64` handler is `obs::panic` (structured panic record)
/// and the x86-64 kernel is the separate `hatos-kernel-x86` binary.
#[cfg(not(target_arch = "aarch64"))]
#[panic_handler]
fn panic(_: &core::panic::PanicInfo<'_>) -> ! {
    loop {
        core::hint::spin_loop();
    }
}
