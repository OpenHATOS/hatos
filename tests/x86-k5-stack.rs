//! Static musl /init for the x86-64 UEFI smoke of contract K5
//! (specs/001-firefox-on-hatos/contracts/kernel-abi.md).
//!
//! `scripts/smoke-x86-rust-uefi.py` runs this with `HATOS_X86_SMOKE_CONTRACT=k5`. The
//! fixture checks four things:
//!
//! - `getrlimit(RLIMIT_STACK)` reports the 8 MiB soft limit and an unlimited hard limit, as Linux.
//! - The initial thread uses about 7 MiB of stack, touching every page, and the stack grows
//!   on demand to get there.
//! - A child that overflows its stack with a handler on the alternate stack (`SA_ONSTACK`)
//!   gets SIGSEGV on the alternate stack, and its handler runs there.
//! - A child that overflows its stack with no handler ends by SIGSEGV.
//! - A child that lowers the soft limit to 1 MiB still grows the stack inside the limit, and a
//!   write 2 MiB below the top ends by SIGSEGV.
//! - A child that raises the soft limit above 1 GiB (1 GiB + 128 MiB) grows the stack past 1 GiB
//!   (to 1 GiB + 64 MiB below the top), matching Linux (#545).
//! - A child with an unlimited soft limit places a 1-page mapping 16 MiB below the stack, grows
//!   the stack to 2 MiB above that mapping (above the 256-page guard gap), signals that
//!   checkpoint to the parent over a pipe, and then touches inside the 256-page (1 MiB) guard gap
//!   above the mapping, which ends by SIGSEGV on both HATOS and Linux (#545).
//! - A child that requests an advisory (non-fixed) `PROT_NONE` mapping immediately below the
//!   current stack is placed outside the stack's guard gap so normal stack growth still succeeds.
#![no_std]
#![no_main]

use core::{
    ffi::{c_char, c_int, c_long, c_void},
    hint::black_box,
    panic::PanicInfo,
    ptr,
    sync::atomic::{AtomicUsize, Ordering},
};

#[link(name = "c")]
unsafe extern "C" {
    fn syscall(number: c_long, ...) -> c_long;
    fn fork() -> c_int;
    fn read(fd: c_int, data: *mut u8, length: usize) -> isize;
    fn write(fd: c_int, data: *const u8, length: usize) -> isize;
    fn close(fd: c_int) -> c_int;
    fn _exit(status: c_int) -> !;
}

const MMAP: c_long = 9;
const RT_SIGACTION: c_long = 13;
const PIPE: c_long = 22;
const WAIT4: c_long = 61;
const GETRLIMIT: c_long = 97;
const SETRLIMIT: c_long = 160;
const SIGALTSTACK: c_long = 131;
const RLIMIT_STACK: c_long = 3;
const PROT_NONE: c_long = 0;
const PROT_READ_WRITE: c_long = 3;
const MAP_PRIVATE_ANON: c_long = 0x22;
const MAP_PRIVATE_ANON_FIXED_NOREPLACE: c_long = 0x10_0022;
const SIGSEGV: c_int = 11;
const SA_SIGINFO: u64 = 0x4;
const SA_ONSTACK: u64 = 0x0800_0000;
const SA_RESTORER: u64 = 0x0400_0000;
const RLIM_INFINITY: u64 = u64::MAX;
const PAGE_SIZE: usize = 4096;
const EIGHT_MIB: u64 = 8 << 20;
const ONE_MIB: usize = 1 << 20;
const HALF_MIB: usize = 512 << 10;
const ONE_GIB: usize = 1 << 30;
/// Bytes of stack used by one recursion frame in `touch_stack`.
const FRAME_BYTES: usize = 64 * 1024;
/// Frames that cover about 7 MiB, under the 8 MiB limit.
const TOUCH_FRAMES: usize = 112;
const ALT_STACK_SIZE: usize = 64 * 1024;

/// The kernel's `struct sigaction` for x86-64: handler, flags, restorer and a one-word mask.
#[repr(C)]
#[allow(dead_code, reason = "fields are read by the kernel through a pointer")]
struct SigAction {
    handler: usize,
    flags: u64,
    restorer: usize,
    mask: u64,
}

/// `stack_t`.
#[repr(C)]
#[allow(dead_code, reason = "fields are read by the kernel through a pointer")]
struct StackT {
    sp: *mut c_void,
    flags: c_int,
    size: usize,
}

/// `siginfo_t` as far as the handler reads it: `si_addr` is at offset 16.
#[repr(C)]
#[allow(dead_code, reason = "fields are read by the kernel through a pointer")]
struct SigInfo {
    signo: c_int,
    errno: c_int,
    code: c_int,
    padding: c_int,
    addr: usize,
}

static ALT_LOW: AtomicUsize = AtomicUsize::new(0);
static ALT_HIGH: AtomicUsize = AtomicUsize::new(0);

fn say(message: &[u8]) {
    // SAFETY: The buffer is readable for its whole length, and fd 1 is the console.
    unsafe { write(1, message.as_ptr(), message.len()) };
}

/// Restorer: `rt_sigreturn`. Unused by this fixture, because the handler never returns.
#[unsafe(naked)]
unsafe extern "C" fn restorer() {
    core::arch::naked_asm!("mov eax, 15", "syscall")
}

/// Uses `depth` frames of `FRAME_BYTES` each, touching every page of each frame, and returns
/// the sum of the bytes written so the calls cannot be optimised away.
#[inline(never)]
fn touch_stack(depth: usize) -> u64 {
    let mut frame = [0_u8; FRAME_BYTES];
    for offset in (0..FRAME_BYTES).step_by(4096) {
        // SAFETY: The index is inside the frame array.
        unsafe { ptr::write_volatile(frame.as_mut_ptr().add(offset), depth as u8) };
    }
    let below = if depth == 0 { 0 } else { touch_stack(depth - 1) };
    below + u64::from(black_box(frame[0]))
}

/// Recurses until the stack overflows. Each frame is touched, so the access that overflows is
/// a real page fault.
#[inline(never)]
fn overflow_stack(depth: usize) -> u64 {
    let mut frame = [0_u8; FRAME_BYTES];
    // SAFETY: The index is inside the frame array.
    unsafe { ptr::write_volatile(frame.as_mut_ptr(), depth as u8) };
    // black_box keeps the recursion from being proven endless, which the compiler rejects.
    let below = if black_box(depth) == usize::MAX { 0 } else { overflow_stack(depth + 1) };
    below + u64::from(black_box(frame[0]))
}

/// Handler for the overflow child: checks that it runs on the alternate stack, then ends the child.
unsafe extern "C" fn overflow_handler(signal: c_int, info: *mut SigInfo, _: *mut c_void) {
    // SAFETY: The kernel passes a complete siginfo_t for this frame.
    let info = unsafe { &*info };
    let marker = 0_u8;
    let here = black_box(&marker) as *const u8 as usize;
    let on_alternate = here >= ALT_LOW.load(Ordering::Relaxed) && here < ALT_HIGH.load(Ordering::Relaxed);
    let code = if signal == SIGSEGV && on_alternate && info.addr != 0 { 0 } else { 3 };
    // SAFETY: Ends this child with a status that the parent checks.
    unsafe { _exit(code) }
}

/// Child that overflows with a handler on the alternate stack. It must exit with status 0.
fn child_overflow_with_handler() -> ! {
    let alternate = [0_u8; ALT_STACK_SIZE];
    let base = alternate.as_ptr() as *mut c_void;
    ALT_LOW.store(base as usize, Ordering::Relaxed);
    ALT_HIGH.store(base as usize + ALT_STACK_SIZE, Ordering::Relaxed);
    let stack = StackT {
        sp: base,
        flags: 0,
        size: ALT_STACK_SIZE,
    };
    let action = SigAction {
        handler: overflow_handler as *const () as usize,
        flags: SA_SIGINFO | SA_ONSTACK | SA_RESTORER,
        restorer: restorer as *const () as usize,
        mask: 0,
    };
    // SAFETY: Both records are complete and the buffer outlives the faulting call.
    let installed = unsafe {
        syscall(SIGALTSTACK, &raw const stack, ptr::null_mut::<StackT>()) == 0
            && syscall(RT_SIGACTION, c_long::from(SIGSEGV), &raw const action, ptr::null::<SigAction>(), 8 as c_long) == 0
    };
    if !installed {
        // SAFETY: Ends this child with a distinct failure status.
        unsafe { _exit(4) }
    }
    overflow_stack(0);
    // SAFETY: Reached only if the overflow did not fault.
    unsafe { _exit(5) }
}

/// Child that overflows with the default disposition. SIGSEGV must end it.
fn child_overflow_default() -> ! {
    overflow_stack(0);
    // SAFETY: Reached only if the overflow did not fault.
    unsafe { _exit(6) }
}

/// An address in the current frame, which is near the top of the stack.
#[inline(never)]
fn here() -> usize {
    let marker = 0_u8;
    black_box(&marker) as *const u8 as usize
}

/// Writes one byte at `address`. A write that the kernel refuses ends the process by SIGSEGV.
#[inline(never)]
fn touch(address: usize) {
    // SAFETY: The kernel either grows the stack to cover the address or refuses it. A refused
    // access raises SIGSEGV, which ends the child before this write returns.
    unsafe { ptr::write_volatile(address as *mut u8, 1) };
}

/// Sets the soft and hard `RLIMIT_STACK`, with the hard limit unlimited. Returns whether it worked.
fn set_stack_soft_limit(soft: u64) -> bool {
    let limit = [soft, RLIM_INFINITY];
    // SAFETY: setrlimit reads two 64-bit values from the complete array.
    unsafe { syscall(SETRLIMIT, RLIMIT_STACK, limit.as_ptr()) == 0 }
}

/// Lowers the soft limit to 1 MiB. A write 512 KiB below the top is inside the limit and grows the
/// stack. A write 2 MiB below the top is past the limit and must end the child by SIGSEGV.
fn child_lowered_limit() -> ! {
    if !set_stack_soft_limit(ONE_MIB as u64) {
        // SAFETY: Ends this child with a distinct failure status.
        unsafe { _exit(7) }
    }
    let base = here();
    touch(base - HALF_MIB);
    touch(base - 2 * ONE_MIB);
    // SAFETY: Reached only if the write past the limit did not fault.
    unsafe { _exit(8) }
}

/// Raises the soft limit above 1 GiB (to 1 GiB + 128 MiB) and writes 1 GiB + 64 MiB below the
/// stack, proving stack growth is not capped at 1 GiB (#545).
fn child_raised_limit_grows() -> ! {
    if !set_stack_soft_limit((ONE_GIB + 128 * ONE_MIB) as u64) {
        // SAFETY: Ends this child with a distinct failure status.
        unsafe { _exit(7) }
    }
    let target = (here() & !(PAGE_SIZE - 1)) - (ONE_GIB + 64 * ONE_MIB);
    touch(target);
    // SAFETY: The write above committed the page, so the address is readable.
    let value = unsafe { ptr::read_volatile(target as *const u8) };
    // SAFETY: Ends the child with the status that the parent checks.
    unsafe { _exit(if value == 1 { 0 } else { 9 }) }
}

/// Places a 1-page mapping 16 MiB below the stack under an unlimited soft limit, confirms growth
/// succeeds 2 MiB above that mapping (outside the 256-page guard gap), reports that checkpoint
/// over `checkpoint_fd`, and then writes 512 KiB above the mapping (inside the 256-page guard gap)
/// which must end by SIGSEGV on both HATOS and Linux (#545).
fn check_guard_gap() -> bool {
    let mut fds = [-1_i32; 2];
    // SAFETY: `fds` is a writable two-element array for `pipe`.
    if unsafe { syscall(PIPE, fds.as_mut_ptr()) } != 0 {
        return false;
    }
    // SAFETY: The child executes only the guard-gap probe and exits or faults.
    let child = unsafe { fork() };
    if child == 0 {
        // SAFETY: Closes unused read end in the child.
        unsafe { close(fds[0]) };
        if !set_stack_soft_limit(RLIM_INFINITY) {
            // SAFETY: Ends this child with a distinct failure status.
            unsafe { _exit(7) }
        }
        let anchor = (here() & !(PAGE_SIZE - 1)) - 16 * ONE_MIB;
        // SAFETY: Anonymous fixed mapping with MAP_FIXED_NOREPLACE at an unmapped page.
        let mapped = unsafe {
            syscall(
                MMAP,
                anchor as c_long,
                PAGE_SIZE as c_long,
                PROT_READ_WRITE,
                MAP_PRIVATE_ANON_FIXED_NOREPLACE,
                -1 as c_long,
                0 as c_long,
            )
        };
        if mapped != anchor as c_long {
            // SAFETY: Ends this child with a distinct failure status.
            unsafe { _exit(10) }
        }
        let anchor_end = anchor + PAGE_SIZE;
        // 2 MiB above the lower mapping is above the 256-page (1 MiB) guard gap and must grow.
        let safe_target = anchor_end + 2 * ONE_MIB;
        touch(safe_target);
        // SAFETY: The write above committed the page.
        if unsafe { ptr::read_volatile(safe_target as *const u8) } != 1 {
            // SAFETY: Ends this child with a distinct failure status.
            unsafe { _exit(11) }
        }
        let mark = b'G';
        // SAFETY: `mark` is a readable 1-byte buffer and `fds[1]` is the open pipe write end.
        let wrote = unsafe { write(fds[1], &raw const mark, 1) };
        // SAFETY: Closes write end before the deliberate guard-gap fault.
        unsafe { close(fds[1]) };
        if wrote != 1 {
            // SAFETY: Ends this child with a distinct failure status.
            unsafe { _exit(13) }
        }
        // 512 KiB (128 pages) above the lower mapping lies inside the 256-page guard gap: SIGSEGV.
        touch(anchor_end + 128 * PAGE_SIZE);
        // SAFETY: Reached only if the guard-gap write did not fault.
        unsafe { _exit(12) }
    }
    // SAFETY: Closes unused write end in the parent.
    unsafe { close(fds[1]) };
    if child < 0 {
        // SAFETY: Closes read end on fork failure.
        unsafe { close(fds[0]) };
        return false;
    }
    let mut byte = 0_u8;
    // SAFETY: `byte` is writable for 1 byte and `fds[0]` is the open pipe read end.
    let got = unsafe { read(fds[0], &raw mut byte, 1) };
    // SAFETY: Closes read end after reading the checkpoint.
    unsafe { close(fds[0]) };
    let mut status: c_int = -1;
    // SAFETY: wait4 receives a valid pid and writable status storage.
    let waited = unsafe { syscall(WAIT4, c_long::from(child), &raw mut status, 0 as c_long, 0 as c_long) };
    waited == c_long::from(child) && got == 1 && byte == b'G' && (status & 0x7f) == SIGSEGV
}

/// Requests an advisory (non-fixed) `PROT_NONE` mapping 1 MiB below the initial stack (outside
/// the initial commit, inside the default 8 MiB `RLIMIT_STACK`) and confirms the kernel deflects
/// it away from the stack so normal stack growth through that address still succeeds.
fn child_advisory_hint_near_stack() -> ! {
    let low_hint = (here() & !(PAGE_SIZE - 1)) - ONE_MIB;
    // SAFETY: Advisory anonymous mapping with a near-stack hint.
    let mapped = unsafe {
        syscall(
            MMAP,
            low_hint as c_long,
            PAGE_SIZE as c_long,
            PROT_NONE,
            MAP_PRIVATE_ANON,
            -1 as c_long,
            0 as c_long,
        )
    };
    if mapped <= 0 || mapped == low_hint as c_long {
        // SAFETY: Ends this child with a distinct failure status.
        unsafe { _exit(14) }
    }
    // Stack growth under the default 8 MiB soft limit must still succeed through `low_hint`.
    touch(low_hint);
    // SAFETY: The write above committed the page.
    let value = unsafe { ptr::read_volatile(low_hint as *const u8) };
    // SAFETY: Ends this child with 0 on success.
    unsafe { _exit(if value == 1 { 0 } else { 15 }) }
}

/// Forks a child, runs `body`, and returns its wait status.
fn run_child(body: fn() -> !) -> Option<c_int> {
    // SAFETY: The child calls only `body`, which never returns.
    let child = unsafe { fork() };
    if child == 0 {
        body();
    }
    if child < 0 {
        return None;
    }
    let mut status: c_int = -1;
    // SAFETY: wait4 receives a valid pid and writable status storage.
    let waited = unsafe { syscall(WAIT4, c_long::from(child), &raw mut status, 0 as c_long, 0 as c_long) };
    (waited == c_long::from(child)).then_some(status)
}

#[unsafe(no_mangle)]
extern "C" fn main(_argc: c_int, _argv: *const *const c_char, _env: *const *const c_char) -> c_int {
    let mut limit = [0_u64; 2];
    // SAFETY: getrlimit writes two 64-bit values into the complete array.
    let limited = unsafe { syscall(GETRLIMIT, RLIMIT_STACK, limit.as_mut_ptr()) } == 0;
    let mut passed = limited && limit[0] == EIGHT_MIB && limit[1] == RLIM_INFINITY;
    // Run the near-stack advisory hint check before the parent commits 7 MiB of stack.
    passed &= matches!(run_child(child_advisory_hint_near_stack), Some(0));
    // The initial thread's stack grows to about 7 MiB, which is more than the boot-time reservation.
    let touched = touch_stack(TOUCH_FRAMES - 1);
    passed &= touched != 0;
    passed &= matches!(run_child(child_overflow_with_handler), Some(0));
    passed &= matches!(run_child(child_overflow_default), Some(status) if status & 0x7f == SIGSEGV && status >> 8 == 0);
    passed &= matches!(run_child(child_lowered_limit), Some(status) if status & 0x7f == SIGSEGV);
    passed &= matches!(run_child(child_raised_limit_grows), Some(0));
    passed &= check_guard_gap();
    if passed {
        say(b"HATOS K5 stack: PASS\n");
        0
    } else {
        say(b"HATOS K5 stack: FAIL\n");
        1
    }
}

#[panic_handler]
fn panic(_: &PanicInfo<'_>) -> ! {
    say(b"HATOS K5 stack: panic\n");
    // SAFETY: Ends the whole fixture after a failed assertion.
    unsafe { _exit(2) }
}
