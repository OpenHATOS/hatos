//! Static musl /init for the x86-64 UEFI smoke of contract K14
//! (specs/001-firefox-on-hatos/contracts/kernel-abi.md).
//!
//! `scripts/smoke-x86-rust-uefi.py` runs this with `HATOS_X86_SMOKE_CONTRACT=k14`. A receive on
//! a blocking AF_UNIX stream socket with no data waits for the peer, as on Linux. The fixture
//! forks a child that receives with `read`, `recv` and `recvmsg` before the parent sends.
//! The parent yields to the child several times before it writes the byte. The child exits 0
//! only when it received that byte. Before the fix the child gets EAGAIN at once and exits 1.
#![no_std]
#![no_main]

use core::{
    ffi::{c_char, c_int, c_void},
    panic::PanicInfo,
};

#[link(name = "c")]
unsafe extern "C" {
    fn socketpair(domain: c_int, kind: c_int, protocol: c_int, pair: *mut c_int) -> c_int;
    fn fork() -> c_int;
    fn waitpid(pid: c_int, status: *mut c_int, options: c_int) -> c_int;
    fn sched_yield() -> c_int;
    fn recv(fd: c_int, buffer: *mut c_void, length: usize, flags: c_int) -> isize;
    fn read(fd: c_int, buffer: *mut c_void, length: usize) -> isize;
    fn recvmsg(fd: c_int, message: *mut MsgHdr, flags: c_int) -> isize;
    fn close(fd: c_int) -> c_int;
    fn write(fd: c_int, data: *const u8, length: usize) -> isize;
    fn _exit(status: c_int) -> !;
}

const AF_UNIX: c_int = 1;
const SOCK_STREAM: c_int = 1;
/// How many times the parent yields to the child before it sends the byte.
const YIELDS_BEFORE_SEND: usize = 200;
/// The byte the parent sends. The child must receive exactly this byte.
const PAYLOAD: u8 = b'k';

#[repr(C)]
struct IoVec {
    base: *mut c_void,
    length: usize,
}

#[repr(C)]
struct MsgHdr {
    name: *mut c_void,
    name_length: u32,
    iov: *mut IoVec,
    iov_count: usize,
    control: *mut c_void,
    control_length: usize,
    flags: c_int,
}

#[derive(Clone, Copy)]
enum Receive {
    Read,
    Recv,
    RecvMsg,
}

fn say(message: &[u8]) {
    // SAFETY: The buffer is readable for its whole length, and fd 1 is the console.
    unsafe { write(1, message.as_ptr(), message.len()) };
}

/// Reports a check that failed by name, so a failing run says which receive was refused.
fn check(name: &[u8], passed: bool) -> bool {
    if !passed {
        say(b"HATOS K14 check failed: ");
        say(name);
        say(b"\n");
    }
    passed
}

/// Receives one byte on `socket` with the given call, and reports whether it is `PAYLOAD`.
fn receive_payload(socket: c_int, how: Receive) -> bool {
    let mut byte = [0_u8; 1];
    match how {
        Receive::Read => {
            // SAFETY: The buffer is writable for its one byte.
            let count = unsafe { read(socket, byte.as_mut_ptr().cast(), 1) };
            count == 1 && byte[0] == PAYLOAD
        }
        Receive::Recv => {
            // SAFETY: The buffer is writable for its one byte.
            let count = unsafe { recv(socket, byte.as_mut_ptr().cast(), 1, 0) };
            count == 1 && byte[0] == PAYLOAD
        }
        Receive::RecvMsg => {
            let mut iov = IoVec {
                base: byte.as_mut_ptr().cast(),
                length: 1,
            };
            let mut message = MsgHdr {
                name: core::ptr::null_mut(),
                name_length: 0,
                iov: &raw mut iov,
                iov_count: 1,
                control: core::ptr::null_mut(),
                control_length: 0,
                flags: 0,
            };
            // SAFETY: Every pointer in the message names a live local for the call.
            let count = unsafe { recvmsg(socket, &raw mut message, 0) };
            count == 1 && byte[0] == PAYLOAD
        }
    }
}

/// A child blocks in `how` on one end of a stream pair; the parent sends the byte later.
fn blocking_receive_waits(how: Receive) -> bool {
    let mut pair = [-1 as c_int; 2];
    // SAFETY: `pair` holds the two descriptors that socketpair writes.
    if unsafe { socketpair(AF_UNIX, SOCK_STREAM, 0, pair.as_mut_ptr()) } != 0 {
        return false;
    }
    // SAFETY: fork has no arguments to validate. The child only receives and exits.
    let child = unsafe { fork() };
    if child == 0 {
        // SAFETY: The child closes the parent's end and keeps its own.
        unsafe { close(pair[0]) };
        let passed = receive_payload(pair[1], how);
        // SAFETY: Ends the child, which owns no state the parent needs.
        unsafe { _exit(if passed { 0 } else { 1 }) }
    }
    // SAFETY: The parent's copy of the child's end is closed, so the child's receive
    // sees only the parent's byte.
    unsafe { close(pair[1]) };
    if child < 0 {
        return false;
    }
    for _ in 0..YIELDS_BEFORE_SEND {
        // SAFETY: sched_yield takes no arguments.
        unsafe { sched_yield() };
    }
    let payload = [PAYLOAD];
    // SAFETY: The payload is readable for its one byte, and pair[0] is the parent's socket.
    let sent = unsafe { write(pair[0], payload.as_ptr(), 1) } == 1;
    let mut status: c_int = -1;
    // SAFETY: `status` is writable for the child's exit status.
    let reaped = unsafe { waitpid(child, &raw mut status, 0) } == child;
    // SAFETY: Closes the parent's socket, which the child no longer needs.
    unsafe { close(pair[0]) };
    // A normal exit with status 0 has zero low byte and zero exit code.
    sent && reaped && status == 0
}

#[unsafe(no_mangle)]
extern "C" fn main(_argc: c_int, _argv: *const *const c_char, _env: *const *const c_char) -> c_int {
    let mut passed = true;
    passed &= check(
        b"read blocks until the peer sends on a stream socket",
        blocking_receive_waits(Receive::Read),
    );
    passed &= check(
        b"recv blocks until the peer sends on a stream socket",
        blocking_receive_waits(Receive::Recv),
    );
    passed &= check(
        b"recvmsg blocks until the peer sends on a stream socket",
        blocking_receive_waits(Receive::RecvMsg),
    );
    if passed {
        say(b"HATOS K14 blocking receive: PASS\n");
        0
    } else {
        say(b"HATOS K14 blocking receive: FAIL\n");
        1
    }
}

#[panic_handler]
fn panic(_: &PanicInfo<'_>) -> ! {
    loop {
        core::hint::spin_loop();
    }
}
