//! Minimal static musl program for the x86-64 UEFI kernel smoke.
#![no_std]
#![no_main]

use core::{panic::PanicInfo, ptr};

#[link(name = "c")]
unsafe extern "C" {
    fn getpid() -> i32;
    fn mmap(addr: *mut u8, len: usize, prot: i32, flags: i32, fd: i32, offset: i64) -> *mut u8;
    fn write(fd: i32, data: *const u8, length: usize) -> isize;
}

#[unsafe(no_mangle)]
extern "C" fn main() -> i32 {
    // SAFETY: No address hint is supplied. The mapping has no shared file and
    // is readable and writable for one page on success.
    let page = unsafe { mmap(ptr::null_mut(), 4096, 3, 0x22, -1, 0) };
    if page.addr() == usize::MAX {
        return 1;
    }
    // SAFETY: mmap succeeded and we access only the first byte of its page.
    if unsafe { page.read_volatile() } != 0 {
        return 2;
    }
    unsafe { page.write_volatile(91) };
    if unsafe { page.read_volatile() } != 91 || unsafe { getpid() } != 1 {
        return 3;
    }
    let message = b"HATOS x86 musl CRT, PID and mmap: PASS\n";
    // SAFETY: The static buffer is readable for exactly message.len() bytes.
    if unsafe { write(1, message.as_ptr(), message.len()) } == message.len() as isize {
        0
    } else {
        4
    }
}

#[panic_handler]
fn panic(_: &PanicInfo<'_>) -> ! {
    loop {
        core::hint::spin_loop();
    }
}
