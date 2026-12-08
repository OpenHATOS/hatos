//! Minimal static musl program for the x86-64 UEFI kernel smoke.
#![no_std]
#![no_main]

use core::{panic::PanicInfo, ptr};

#[link(name = "c")]
unsafe extern "C" {
    fn mount(
        source: *const core::ffi::c_char,
        target: *const core::ffi::c_char,
        kind: *const core::ffi::c_char,
        flags: usize,
        data: *const u8,
    ) -> i32;
    fn open(path: *const core::ffi::c_char, flags: i32, ...) -> i32;
    fn read(fd: i32, data: *mut u8, length: usize) -> isize;
    fn close(fd: i32) -> i32;
    fn mkdir(path: *const core::ffi::c_char, mode: u32) -> i32;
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
    // SAFETY: All names are NUL-terminated static C strings. The fixture
    // attaches procfs to the empty directory supplied by its initramfs.
    if unsafe { open(c"/proc/cmdline".as_ptr(), 0) } >= 0
        || unsafe {
            mount(
                c"proc".as_ptr(),
                c"/proc".as_ptr(),
                c"proc".as_ptr(),
                0,
                ptr::null(),
            )
        } != 0
    {
        return 4;
    }
    let mut cmdline = [0; 64];
    // SAFETY: fd is checked before the read and cmdline can receive 64 bytes.
    let fd = unsafe { open(c"/proc/cmdline".as_ptr(), 0) };
    if fd < 0 {
        return 5;
    }
    let length = unsafe { read(fd, cmdline.as_mut_ptr(), cmdline.len()) };
    if length != 28
        || &cmdline[..28] != b"hatos.target=console.target\n"
        || unsafe { close(fd) } != 0
    {
        return 6;
    }
    // SAFETY: Mount and mkdir arguments are static C strings.
    unsafe {
        for (kind, path) in [(c"sysfs", c"/sys"), (c"devtmpfs", c"/dev")] {
            if mount(kind.as_ptr(), path.as_ptr(), kind.as_ptr(), 0, ptr::null()) != 0 {
                return 7;
            }
        }
        if mkdir(c"/sys/test".as_ptr(), 0o755) == 0 || mkdir(c"/dev/pts".as_ptr(), 0o755) != 0
        {
            return 8;
        }
        if mount(
            c"tmpfs".as_ptr(),
            c"/run".as_ptr(),
            c"tmpfs".as_ptr(),
            0,
            c"mode=invalid".as_ptr().cast(),
        ) == 0
            || mount(
                c"tmpfs".as_ptr(),
                c"/run".as_ptr(),
                c"tmpfs".as_ptr(),
                0,
                c"size=64m,mode=0755".as_ptr().cast(),
            ) != 0
            || mkdir(c"/run/test".as_ptr(), 0o755) != 0
            || mkdir(c"/run/test".as_ptr(), 0o755) == 0
        {
            return 9;
        }
    }
    let message = b"HATOS x86 musl CRT, PID, mmap and virtual mounts: PASS\n";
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
