//! Static musl /init for the heavy-stack UEFI smoke of contract K5
//! (specs/001-firefox-on-hatos/contracts/kernel-abi.md), reproducing the stall of issue #567.
//!
//! `scripts/smoke-x86-rust-uefi.py` runs this with `HATOS_X86_SMOKE_CONTRACT=k5-heavy`. The
//! fixture does what a large native program does on its stack, one step at a time. Each step
//! prints its name before it starts, so a stall leaves the name of the step that hangs as the
//! last line of the serial log:
//!
//! - `frame-256k`: a 256 KiB local array, written from its top page down.
//! - `frame-2m`: a 2 MiB local array, written from its bottom page up.
//! - `recursion-1m`: recursion that uses about 1 MiB of stack, touching every page.
//! - `kernel-buffers`: `write` and `read` through a pipe, with 8 KiB buffers far below the
//!   lowest committed stack page, so the kernel must grow the stack to reach them.
//! - `thread-stacks`: three pthreads with 2 MiB `mmap` stacks, each using 1 MiB of stack.
//! - `signal-deep`: a signal raised deep in the stack, so its frame is written below the
//!   committed stack and the handler runs there.
//! - `fork-exec`: a child that `execve`s `/exec-child` with the `heavy` argument and repeats
//!   the frame and buffer steps, so the limit is checked after exec.
//!
//! Each step must pass. The fixture prints `HATOS K5 stack heavy: PASS` only when all do.
#![no_std]
#![no_main]

use core::{
    ffi::{c_char, c_int, c_void},
    hint::black_box,
    panic::PanicInfo,
    ptr,
    sync::atomic::{AtomicUsize, Ordering},
};

#[link(name = "c")]
unsafe extern "C" {
    fn fork() -> c_int;
    fn write(fd: c_int, data: *const u8, length: usize) -> isize;
    fn read(fd: c_int, data: *mut u8, length: usize) -> isize;
    fn pipe(fds: *mut c_int) -> c_int;
    fn raise(signal: c_int) -> c_int;
    fn signal(signal: c_int, handler: extern "C" fn(c_int)) -> usize;
    fn waitpid(pid: c_int, status: *mut c_int, options: c_int) -> c_int;
    fn execve(path: *const c_char, argv: *const *const c_char, envp: *const *const c_char) -> c_int;
    fn pthread_attr_init(attr: *mut PthreadAttr) -> c_int;
    fn pthread_attr_setstacksize(attr: *mut PthreadAttr, size: usize) -> c_int;
    fn pthread_attr_destroy(attr: *mut PthreadAttr) -> c_int;
    fn pthread_create(
        thread: *mut usize,
        attr: *const PthreadAttr,
        start: extern "C" fn(*mut c_void) -> *mut c_void,
        arg: *mut c_void,
    ) -> c_int;
    fn pthread_join(thread: usize, value: *mut *mut c_void) -> c_int;
    fn _exit(status: c_int) -> !;
}

/// `pthread_attr_t` on musl x86-64 is 56 bytes. Eight words hold it with room to spare.
#[repr(C, align(16))]
struct PthreadAttr([u64; 8]);

const SIGUSR1: c_int = 10;
const KIB: usize = 1024;
const MIB: usize = 1024 * 1024;
const PAGE: usize = 4096;
/// Frames of this size make the recursion steps cross many pages quickly.
const FRAME_BYTES: usize = 64 * KIB;
const BUFFER_BYTES: usize = 8 * KIB;
const PIPE_HALF: usize = 8 * KIB;
const THREAD_STACK: usize = 2 * MIB;

static SIGNALLED: AtomicUsize = AtomicUsize::new(0);
static HANDLER_AT: AtomicUsize = AtomicUsize::new(0);

fn say(message: &[u8]) {
    // SAFETY: The buffer is readable for its whole length, and fd 1 is the console.
    unsafe { write(1, message.as_ptr(), message.len()) };
}

/// Prints `value` as sixteen hex digits, so a serial log shows where a frame lands.
fn say_hex(value: usize) {
    let mut digits = [b'0'; 16];
    for (index, digit) in digits.iter_mut().enumerate() {
        let nibble = (value >> (60 - 4 * index)) & 0xf;
        *digit = b"0123456789abcdef"[nibble];
    }
    say(&digits);
}

fn step(name: &[u8]) {
    say(b"HATOS K5 heavy: step ");
    say(name);
    say(b"\n");
}

/// A 256 KiB array written from its top page down.
#[inline(never)]
fn frame_256k() -> u64 {
    let mut frame = [0_u8; 256 * KIB];
    for offset in (0..frame.len()).step_by(PAGE).rev() {
        // SAFETY: The offset is inside the array.
        unsafe { ptr::write_volatile(frame.as_mut_ptr().add(offset), 1) };
    }
    u64::from(black_box(frame[PAGE]))
}

/// A 2 MiB array written from its bottom page up.
#[inline(never)]
fn frame_2m() -> u64 {
    let mut frame = [0_u8; 2 * MIB];
    for offset in (0..frame.len()).step_by(PAGE) {
        // SAFETY: The offset is inside the array.
        unsafe { ptr::write_volatile(frame.as_mut_ptr().add(offset), 2) };
    }
    u64::from(black_box(frame[frame.len() - PAGE]))
}

/// A 1 MiB array, for the threads, whose stacks cannot grow.
#[inline(never)]
fn frame_1m() -> u64 {
    let mut frame = [0_u8; MIB];
    for offset in (0..frame.len()).step_by(PAGE) {
        // SAFETY: The offset is inside the array.
        unsafe { ptr::write_volatile(frame.as_mut_ptr().add(offset), 3) };
    }
    u64::from(black_box(frame[0]))
}

/// Recurses `depth` frames of `FRAME_BYTES`, touching every page of each.
#[inline(never)]
fn recurse(depth: usize) -> u64 {
    let mut frame = [0_u8; FRAME_BYTES];
    for offset in (0..FRAME_BYTES).step_by(PAGE) {
        // SAFETY: The offset is inside the frame.
        unsafe { ptr::write_volatile(frame.as_mut_ptr().add(offset), depth as u8) };
    }
    let below = if black_box(depth) == 0 { 0 } else { recurse(depth - 1) };
    below + u64::from(black_box(frame[0]))
}

/// Recurses `depth` frames, then does pipe I/O with buffers on the deepest frame. The buffers lie
/// below the lowest committed stack page when the recursion is deeper than what is committed.
#[inline(never)]
fn deep_io(depth: usize, fds: [c_int; 2]) -> bool {
    let mut frame = [0_u8; FRAME_BYTES];
    // SAFETY: The offset is inside the frame.
    unsafe { ptr::write_volatile(frame.as_mut_ptr(), 4) };
    if black_box(depth) > 0 {
        return deep_io(depth - 1, fds) && black_box(frame[0]) == 4;
    }
    let out = [0x5a_u8; BUFFER_BYTES];
    let mut back = [0_u8; BUFFER_BYTES];
    // SAFETY: Both buffers are readable or writable for their whole length, and the pipe ends
    // are open. The write is below the pipe capacity, so it does not block.
    unsafe {
        write(fds[1], out.as_ptr(), PIPE_HALF) == PIPE_HALF as isize
            && read(fds[0], back.as_mut_ptr(), PIPE_HALF) == PIPE_HALF as isize
            && back[..PIPE_HALF] == out[..PIPE_HALF]
    }
}

/// Runs `deep_io` with a 1.5 MiB recursion, which is deeper than the stack committed so far.
fn kernel_buffers() -> bool {
    let mut fds: [c_int; 2] = [0; 2];
    // SAFETY: pipe writes two descriptors into the complete array.
    if unsafe { pipe(fds.as_mut_ptr()) } != 0 {
        return false;
    }
    deep_io(24, fds)
}

extern "C" fn thread_body(argument: *mut c_void) -> *mut c_void {
    let value = frame_1m();
    // SAFETY: The argument is the address of a usize owned by the joining thread.
    unsafe { (argument as *mut usize).write(value as usize) };
    argument
}

/// Three pthreads with `mmap` stacks, each using 1 MiB of its own stack.
fn thread_stacks() -> bool {
    let mut attr = PthreadAttr([0; 8]);
    // SAFETY: The attribute object is complete, and it is initialised before use.
    unsafe {
        if pthread_attr_init(&raw mut attr) != 0
            || pthread_attr_setstacksize(&raw mut attr, THREAD_STACK) != 0
        {
            return false;
        }
    }
    let mut passed = true;
    for _ in 0..3 {
        let mut thread = 0_usize;
        let mut result = 0_usize;
        // SAFETY: The thread receives the address of `result`, which the join below waits for.
        unsafe {
            passed &= pthread_create(&raw mut thread, &raw const attr, thread_body,
                (&raw mut result).cast::<c_void>()) == 0;
            let mut value: *mut c_void = ptr::null_mut();
            passed &= pthread_join(thread, &raw mut value) == 0;
        }
        passed &= result == 3;
    }
    // SAFETY: The attribute was initialised above and is not used after this call.
    unsafe { pthread_attr_destroy(&raw mut attr) };
    passed
}

extern "C" fn on_signal(_signal: c_int) {
    let marker = 0_u8;
    let here = black_box(&marker) as *const u8 as usize;
    HANDLER_AT.store(here, Ordering::Relaxed);
    SIGNALLED.store(1, Ordering::Relaxed);
}

/// Raises SIGUSR1 from the bottom of a recursion of `depth` frames. The signal frame is written
/// below the bottom frame, and the handler returns to the recursion. Each level checks its frame.
#[inline(never)]
fn raise_at(depth: usize) -> bool {
    let mut frame = [0_u8; FRAME_BYTES];
    // SAFETY: The offset is inside the frame.
    unsafe { ptr::write_volatile(frame.as_mut_ptr(), 5) };
    if black_box(depth) > 0 {
        let below = raise_at(depth - 1);
        return below && black_box(frame[0]) == 5;
    }
    let marker = 0_u8;
    let raised_at = black_box(&marker) as *const u8 as usize;
    SIGNALLED.store(0, Ordering::Relaxed);
    // SAFETY: raise delivers SIGUSR1 to this thread, whose handler `on_signal` is installed.
    unsafe { raise(SIGUSR1) };
    let handled = SIGNALLED.load(Ordering::Relaxed) == 1;
    say(b"HATOS K5 heavy: signal raised at ");
    say_hex(raised_at);
    say(b" handler at ");
    say_hex(HANDLER_AT.load(Ordering::Relaxed));
    say(if handled { b" handled\n" } else { b" NOT HANDLED\n" });
    handled
}

/// Checks handled `raise(SIGUSR1)` directly in PID 1 (#573) and deep in a forked child's stack.
fn signal_checks() -> bool {
    // SAFETY: The handler is a plain function, and it is installed before the raise.
    unsafe { signal(SIGUSR1, on_signal) };
    let pid1_shallow = verdict(b"signal-pid1", raise_at(0));
    // SAFETY: fork has no pointer arguments.
    let child = unsafe { fork() };
    if child == 0 {
        // SAFETY: The handler is a plain function, and it is installed before the raise.
        unsafe { signal(SIGUSR1, on_signal) };
        let shallow = verdict(b"signal-shallow", raise_at(0));
        let deep = verdict(b"signal-deep", raise_at(24));
        // SAFETY: Ends the forked child with the status that its parent checks.
        unsafe { _exit(if shallow & deep { 0 } else { 10 }) }
    }
    if child < 0 {
        return false;
    }
    let mut status: c_int = -1;
    // SAFETY: waitpid receives a valid pid and writable status storage.
    let waited = unsafe { waitpid(child, &raw mut status, 0) };
    pid1_shallow && waited == child && status == 0
}

fn is_heavy(argument: *const c_char) -> bool {
    // SAFETY: argv[1] of an exec'd program is a NUL-terminated string.
    unsafe {
        let bytes = b"heavy\0";
        (0..bytes.len()).all(|index| *argument.cast::<u8>().add(index) == bytes[index])
    }
}

/// Prints the verdict of one step, and returns it.
fn verdict(name: &[u8], passed: bool) -> bool {
    say(b"HATOS K5 heavy: ");
    say(name);
    say(if passed { b" pass\n" } else { b" FAIL\n" });
    passed
}

/// The body run by the exec'd child: the frame and buffer steps, which must pass after exec.
fn heavy_body() -> bool {
    step(b"child frame-2m");
    let frames = verdict(b"child frame-2m", frame_2m() == 2 && frame_256k() == 1);
    step(b"child kernel-buffers");
    frames & verdict(b"child kernel-buffers", kernel_buffers())
}

#[unsafe(no_mangle)]
extern "C" fn main(argc: c_int, argv: *const *const c_char, envp: *const *const c_char) -> c_int {
    if argc > 1 {
        // SAFETY: The kernel passes argc strings in argv.
        if is_heavy(unsafe { *argv.add(1) }) {
            // SAFETY: Ends the exec'd child with the status that its parent checks.
            unsafe { _exit(if heavy_body() { 0 } else { 7 }) };
        }
    }
    let mut passed = true;
    step(b"frame-256k");
    passed &= verdict(b"frame-256k", frame_256k() == 1);
    step(b"frame-2m");
    passed &= verdict(b"frame-2m", frame_2m() == 2);
    step(b"recursion-1m");
    passed &= verdict(b"recursion-1m", recurse(15) != 0);
    step(b"kernel-buffers");
    passed &= verdict(b"kernel-buffers", kernel_buffers());
    step(b"thread-stacks");
    passed &= verdict(b"thread-stacks", thread_stacks());
    step(b"signal-deep");
    passed &= signal_checks();
    step(b"fork-exec");
    passed &= verdict(b"fork-exec", fork_exec(envp));
    if passed {
        say(b"HATOS K5 stack heavy: PASS\n");
        0
    } else {
        say(b"HATOS K5 stack heavy: FAIL\n");
        1
    }
}

/// Forks a child that execs this program with `heavy`, and waits for it to pass.
fn fork_exec(envp: *const *const c_char) -> bool {
    let path = b"/exec-child\0";
    let heavy = b"heavy\0";
    let argv: [*const c_char; 3] = [
        path.as_ptr().cast::<c_char>(),
        heavy.as_ptr().cast::<c_char>(),
        ptr::null(),
    ];
    // SAFETY: fork has no pointer arguments.
    let child = unsafe { fork() };
    if child == 0 {
        // SAFETY: The arrays are NUL-terminated and outlive the call, and envp is the kernel's.
        unsafe {
            execve(path.as_ptr().cast::<c_char>(), argv.as_ptr(), envp);
            _exit(9)
        }
    }
    if child < 0 {
        return false;
    }
    let mut status: c_int = -1;
    // SAFETY: waitpid receives a valid pid and writable status storage.
    let waited = unsafe { waitpid(child, &raw mut status, 0) };
    waited == child && status == 0
}

#[panic_handler]
fn panic(_: &PanicInfo<'_>) -> ! {
    say(b"HATOS K5 stack heavy: panic\n");
    // SAFETY: Ends the whole fixture after a failed assertion.
    unsafe { _exit(2) }
}
