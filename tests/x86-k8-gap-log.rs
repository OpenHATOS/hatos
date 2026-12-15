//! Static musl /init for the x86-64 UEFI smoke of contract K8
//! (specs/001-firefox-on-hatos/contracts/kernel-abi.md).
//!
//! `scripts/smoke-x86-rust-uefi.py` runs this with `HATOS_X86_SMOKE_SYSCALL_LOG=1`, which
//! adds `hatos.syscall-log=1` to the kernel command line. The fixture makes three refused
//! requests of the same unimplemented system call, one missing path and one unknown
//! prctl option, then exits. The smoke expects one serial line for each key, the count
//! line for the repeated system call, and a log that scripts/firefox_gaps.py parses.
#![no_std]
#![no_main]

use core::{
    ffi::{c_char, c_int, c_long},
    panic::PanicInfo,
};

#[link(name = "c")]
unsafe extern "C" {
    fn syscall(number: c_long, ...) -> c_long;
    fn open(path: *const c_char, flags: c_int, ...) -> c_int;
    fn prctl(option: c_int, ...) -> c_int;
    fn write(fd: c_int, data: *const u8, length: usize) -> isize;
    fn __errno_location() -> *mut c_int;
}

/// System call 9999 is not implemented by the kernel and must return ENOSYS.
const UNIMPLEMENTED_SYSCALL: c_long = 9999;
/// Unknown prctl option: refused with ENOSYS.
const UNKNOWN_PRCTL_OPTION: c_int = 9999;
/// A path that does not exist on the boot volume.
const MISSING_PATH: &core::ffi::CStr = c"/hatos-k8-missing";
const ENOENT: c_int = 2;
const ENOSYS: c_int = 38;
const ZERO: c_long = 0;

fn errno() -> c_int {
    // SAFETY: musl returns a pointer to this thread's errno, which is always valid.
    unsafe { *__errno_location() }
}

fn say(message: &[u8]) {
    // SAFETY: The buffer is readable for its whole length, and fd 1 is the console.
    unsafe { write(1, message.as_ptr(), message.len()) };
}

#[unsafe(no_mangle)]
extern "C" fn main(_argc: c_int, _argv: *const *const c_char, _env: *const *const c_char) -> c_int {
    let mut passed = true;
    for _ in 0..3 {
        // SAFETY: Syscall 9999 is unimplemented. musl's variadic wrapper reads six slots.
        let result = unsafe {
            syscall(
                UNIMPLEMENTED_SYSCALL,
                ZERO,
                ZERO,
                ZERO,
                ZERO,
                ZERO,
                ZERO,
            )
        };
        passed &= result == -1 && errno() == ENOSYS;
    }
    // SAFETY: MISSING_PATH is a NUL-terminated string that outlives the call.
    let opened = unsafe { open(MISSING_PATH.as_ptr(), 0) };
    passed &= opened == -1 && errno() == ENOENT;
    // SAFETY: prctl takes an integer option. Unknown options are refused without effect.
    let prctl_result = unsafe { prctl(UNKNOWN_PRCTL_OPTION, ZERO, ZERO, ZERO, ZERO) };
    passed &= prctl_result == -1 && errno() == ENOSYS;
    if passed {
        say(b"HATOS K8 gap log: PASS\n");
        0
    } else {
        say(b"HATOS K8 gap log: FAIL\n");
        1
    }
}

#[panic_handler]
fn panic(_: &PanicInfo<'_>) -> ! {
    loop {
        core::hint::spin_loop();
    }
}
