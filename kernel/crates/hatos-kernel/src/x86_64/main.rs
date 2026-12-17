//! Experimental single-process x86-64 UEFI kernel entry.
#![no_std]
#![no_main]

#[cfg(target_arch = "x86_64")]
extern crate alloc;

#[cfg(target_arch = "x86_64")]
mod entry;

#[cfg(target_arch = "x86_64")]
#[path = "../sync.rs"]
mod sync;

/// Panic handler for non-x86-64 builds of this binary, which only exist so
/// workspace-wide builds with `x86-uefi` link. They never boot, so there is no
/// device to report on; the x86-64 handler is `entry::obs::panic`
/// (structured panic record, see `x86_64/obs.rs`).
#[cfg(not(target_arch = "x86_64"))]
#[panic_handler]
fn panic(_: &core::panic::PanicInfo<'_>) -> ! {
    loop {
        core::hint::spin_loop();
    }
}
