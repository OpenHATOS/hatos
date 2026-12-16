//! Static musl /init for the x86-64 UEFI smoke of contract K8
//! (specs/001-firefox-on-hatos/contracts/kernel-abi.md).
//!
//! `scripts/smoke-x86-rust-uefi.py` runs this with `HATOS_X86_SMOKE_SYSCALL_LOG=1`, which
//! adds `hatos.syscall-log=1` to the kernel command line. The fixture makes three refused
//! requests of the same unimplemented system call, one missing path and one unknown
//! prctl option, then exits. It also makes two refused process requests (contract K20): a
//! forked child's execve of a missing path, refused with ENOENT and logged as
//! `kind=process name=59:load`, and a clone with no stack, refused with EFAULT and logged as
//! `kind=process name=56:address`. The smoke expects one serial line for each key, the count
//! line for the repeated system call, and a log that scripts/firefox_gaps.py parses.
#![no_std]
#![no_main]

use core::{
    ffi::{c_char, c_int, c_long, c_void},
    panic::PanicInfo,
};

#[link(name = "c")]
unsafe extern "C" {
    fn syscall(number: c_long, ...) -> c_long;
    fn open(path: *const c_char, flags: c_int, ...) -> c_int;
    fn prctl(option: c_int, ...) -> c_int;
    fn socketpair(domain: c_int, kind: c_int, protocol: c_int, pair: *mut c_int) -> c_int;
    fn setsockopt(fd: c_int, level: c_int, name: c_int, value: *const c_void, length: u32) -> c_int;
    fn write(fd: c_int, data: *const u8, length: usize) -> isize;
    fn __errno_location() -> *mut c_int;
    fn execve(path: *const c_char, argv: *const *const c_char, envp: *const *const c_char) -> c_int;
    fn waitpid(pid: c_int, status: *mut c_int, options: c_int) -> c_int;
    fn _exit(status: c_int) -> !;
}

/// fork (57) and clone (56), called directly: musl's fork uses fork (57), and clone takes the
/// flags CLONE_VM, CLONE_VFORK and SIGCHLD, which are fixed here.
const SYS_FORK: c_long = 57;
const SYS_CLONE: c_long = 56;
const CLONE_VM: c_long = 0x100;
const CLONE_VFORK: c_long = 0x4000;
const SIGCHLD: c_long = 17;
const EFAULT: c_int = 14;

/// SOL_SOCKET, and a socket option no kernel defines. Refused with ENOPROTOOPT, logged as
/// `kind=option` named `54:1:32767` (setsockopt is call 54, level 1).
const SOL_SOCKET: c_int = 1;
const UNKNOWN_SOCKET_OPTION: c_int = 0x7fff;
const ENOPROTOOPT: c_int = 92;
/// arch_prctl (call 158) and a code no kernel defines (0x7777). Refused with EINVAL.
const ARCH_PRCTL: c_long = 158;
const UNKNOWN_ARCH_CODE: c_long = 0x7777;
const EINVAL: c_int = 22;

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
    // An unknown socket option on an AF_UNIX socket is refused with ENOPROTOOPT.
    let mut pair = [-1 as c_int; 2];
    // SAFETY: socketpair writes two descriptors into `pair`, which holds room for both.
    let paired = unsafe { socketpair(1, 1, 0, pair.as_mut_ptr()) } == 0;
    let value: c_int = 1;
    // SAFETY: The option value is a readable c_int of the stated length.
    let set = unsafe {
        setsockopt(pair[0], SOL_SOCKET, UNKNOWN_SOCKET_OPTION, (&raw const value).cast::<c_void>(), 4)
    };
    passed &= paired && set == -1 && errno() == ENOPROTOOPT;
    // An arch_prctl code the kernel does not define is refused with EINVAL, logged as
    // `kind=option` named `158:<code>` (Firefox's wasm runtime fails this way for ARCH_SET_GS).
    // SAFETY: arch_prctl takes an integer code and an address; an unknown code reads nothing.
    let arch = unsafe { syscall(ARCH_PRCTL, UNKNOWN_ARCH_CODE, ZERO) };
    passed &= arch == -1 && errno() == EINVAL;
    passed &= refused_process_requests();
    if passed {
        say(b"HATOS K8 gap log: PASS\n");
        0
    } else {
        say(b"HATOS K8 gap log: FAIL\n");
        1
    }
}

/// Makes the two refused process requests and checks each errno. Returns whether both held.
fn refused_process_requests() -> bool {
    // A forked child execs a path that does not exist. The exec is refused with ENOENT, and the
    // child exits with status 0 to show that the refusal left it running. Only the child reaches
    // the exit, so the parent's status check tests the child's exit status.
    let argv: [*const c_char; 2] = [MISSING_PATH.as_ptr(), core::ptr::null()];
    let envp: [*const c_char; 1] = [core::ptr::null()];
    // SAFETY: fork takes no arguments and returns in both processes. The child uses only the
    // NUL-terminated path, the argument vector and the empty environment, which outlive the call.
    let child = unsafe { syscall(SYS_FORK, ZERO, ZERO, ZERO, ZERO, ZERO, ZERO) };
    if child == 0 {
        // SAFETY: As above. execve returns only when it is refused, and then the child exits.
        unsafe {
            execve(MISSING_PATH.as_ptr(), argv.as_ptr(), envp.as_ptr());
            _exit(ZERO as c_int);
        }
    }
    if child < 0 {
        return false;
    }
    let mut status: c_int = -1;
    // SAFETY: `status` is a writable c_int for the duration of the call.
    let reaped = unsafe { waitpid(child as c_int, &raw mut status, 0) };
    let child_exited_zero = reaped == child as c_int && status == 0;
    // A clone with no stack is refused with EFAULT before it creates anything, and it is logged
    // as `kind=process name=56:address`. The flags are the vfork form, so no other path is taken.
    // SAFETY: The arguments are passed as the kernel reads them. The zero stack is never used,
    // because the call is refused before the kernel reads it.
    let cloned = unsafe {
        syscall(SYS_CLONE, CLONE_VM | CLONE_VFORK | SIGCHLD, ZERO, ZERO, ZERO, ZERO, ZERO)
    };
    child_exited_zero && cloned == -1 && errno() == EFAULT
}

#[panic_handler]
fn panic(_: &PanicInfo<'_>) -> ! {
    loop {
        core::hint::spin_loop();
    }
}
