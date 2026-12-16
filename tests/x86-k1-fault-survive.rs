//! Static musl /init for the x86-64 UEFI smoke of contract K1
//! (specs/001-firefox-on-hatos/contracts/kernel-abi.md).
//!
//! `scripts/smoke-x86-rust-uefi.py` runs this with `HATOS_X86_SMOKE_CONTRACT=k1`. Five
//! children each take one CPU fault in user mode, with the default disposition: a bad
//! address (SIGSEGV), a write to a read-only page (SIGSEGV), an invalid opcode (SIGILL),
//! a divide by zero (SIGFPE) and an `int3` breakpoint (SIGTRAP). The parent checks that
//! `wait4` reports death by each signal, and that a sibling forked before the faults
//! still runs to completion. The kernel writes one failure record per fault.
//!
//! The fixture also runs on the Linux fallback kernel as the control.
#![no_std]
#![no_main]

use core::{
    arch::asm,
    ffi::{c_char, c_int, c_long, c_void},
    panic::PanicInfo,
    ptr,
};

#[link(name = "c")]
unsafe extern "C" {
    fn syscall(number: c_long, ...) -> c_long;
    fn fork() -> c_int;
    fn mmap(
        address: *mut c_void,
        length: usize,
        protection: c_int,
        flags: c_int,
        fd: c_int,
        offset: i64,
    ) -> *mut c_void;
    fn write(fd: c_int, data: *const u8, length: usize) -> isize;
    fn _exit(status: c_int) -> !;
}

const WAIT4: c_long = 61;
const NANOSLEEP: c_long = 35;
const PROT_READ: c_int = 1;
const MAP_PRIVATE_ANONYMOUS: c_int = 0x22;
const SIGILL: c_int = 4;
const SIGTRAP: c_int = 5;
const SIGFPE: c_int = 8;
const SIGSEGV: c_int = 11;
/// Exit status of the sibling, which must survive every fault in the parent.
const SIBLING_STATUS: c_int = 42;

fn say(message: &[u8]) {
    // SAFETY: The buffer is readable for its whole length, and fd 1 is the console.
    unsafe { write(1, message.as_ptr(), message.len()) };
}

/// Reads an unmapped address. The child never returns; `_exit(1)` marks a fault that failed to arrive.
unsafe extern "C" fn fault_bad_address() -> ! {
    // SAFETY: Deliberately faults. Address 0x10 is not mapped in any process.
    unsafe {
        ptr::write_volatile(0x10 as *mut u8, 1);
        _exit(1)
    }
}

/// Writes to a read-only anonymous page. The fault is a protection violation.
unsafe extern "C" fn fault_protection() -> ! {
    // SAFETY: Deliberately faults. The page is mapped PROT_READ, so the write is refused.
    unsafe {
        let page = mmap(ptr::null_mut(), 4096, PROT_READ, MAP_PRIVATE_ANONYMOUS, -1, 0);
        ptr::write_volatile(page.cast::<u8>(), 1);
        _exit(1)
    }
}

/// Executes `ud2`, the defined invalid opcode.
unsafe extern "C" fn fault_illegal() -> ! {
    // SAFETY: Deliberately executes an invalid opcode. Never returns.
    unsafe { asm!("ud2", options(noreturn)) }
}

/// Divides by zero with `div`.
unsafe extern "C" fn fault_divide() -> ! {
    // SAFETY: Deliberately divides by zero. Never returns.
    unsafe {
        asm!("xor edx, edx", "mov eax, 1", "div ecx", in("ecx") 0_u32, out("eax") _, out("edx") _);
        _exit(1)
    }
}

/// Executes `int3`, which traps to the breakpoint vector.
unsafe extern "C" fn fault_breakpoint() -> ! {
    // SAFETY: Deliberately executes a breakpoint. Never returns.
    unsafe { asm!("int3", options(noreturn)) }
}

/// The sibling sleeps in 2 ms steps across the parent's faults, then exits with a known status.
fn sibling() -> ! {
    let delay = [0_i64, 2_000_000];
    for _ in 0..20 {
        // SAFETY: nanosleep reads one timespec from a readable array.
        unsafe { syscall(NANOSLEEP, delay.as_ptr(), 0 as c_long) };
    }
    // SAFETY: Ends this child only.
    unsafe { _exit(SIBLING_STATUS) }
}

/// Forks a child that takes `fault`, and checks that `wait4` reports death by `signal` only.
fn fault_survives(fault: unsafe extern "C" fn() -> !, signal: c_int) -> bool {
    // SAFETY: The child calls only the fault routine, which never returns.
    let child = unsafe { fork() };
    if child == 0 {
        // SAFETY: fault never returns.
        unsafe { fault() }
    }
    if child < 0 {
        return false;
    }
    let mut status: c_int = -1;
    // SAFETY: wait4 receives a valid pid and writable status storage.
    let waited = unsafe { syscall(WAIT4, c_long::from(child), &raw mut status, 0 as c_long, 0 as c_long) };
    // Death by signal: the low seven bits name the signal, and no exit status is set.
    waited == c_long::from(child) && status & 0x7f == signal && status >> 8 == 0
}

#[unsafe(no_mangle)]
extern "C" fn main(_argc: c_int, _argv: *const *const c_char, _env: *const *const c_char) -> c_int {
    // SAFETY: fork creates the sibling; the child only sleeps and exits.
    let sibling_pid = unsafe { fork() };
    if sibling_pid == 0 {
        sibling();
    }
    let mut passed = sibling_pid > 0;
    passed &= fault_survives(fault_bad_address, SIGSEGV);
    passed &= fault_survives(fault_protection, SIGSEGV);
    passed &= fault_survives(fault_illegal, SIGILL);
    passed &= fault_survives(fault_divide, SIGFPE);
    passed &= fault_survives(fault_breakpoint, SIGTRAP);
    let mut status: c_int = -1;
    // SAFETY: wait4 receives the sibling's pid and writable status storage.
    let waited = unsafe { syscall(WAIT4, c_long::from(sibling_pid), &raw mut status, 0 as c_long, 0 as c_long) };
    passed &= waited == c_long::from(sibling_pid) && status == SIBLING_STATUS << 8;
    if passed {
        say(b"HATOS K1 fault survive: PASS\n");
        0
    } else {
        say(b"HATOS K1 fault survive: FAIL\n");
        1
    }
}

#[panic_handler]
fn panic(_: &PanicInfo<'_>) -> ! {
    say(b"HATOS K1 fault survive: panic\n");
    // SAFETY: Ends the whole fixture after a failed assertion.
    unsafe { _exit(2) }
}
