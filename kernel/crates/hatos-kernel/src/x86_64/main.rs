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

#[cfg(not(target_arch = "x86_64"))]
#[panic_handler]
fn panic(_: &core::panic::PanicInfo<'_>) -> ! {
    loop {}
}
