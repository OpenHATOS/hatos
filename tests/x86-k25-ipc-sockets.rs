//! Static musl /init for the x86-64 UEFI smoke of contract K25
//! (specs/001-firefox-on-hatos/contracts/kernel-abi.md).
//!
//! `scripts/smoke-x86-rust-uefi.py` runs this with `HATOS_X86_SMOKE_CONTRACT=k25`. Firefox's
//! IPC channels (Chromium's `ipc_channel_posix`) are AF_UNIX socket pairs. Before K25 they failed
//! with `Unable to determine pipe buffer size` (`getsockopt(SO_SNDBUF)` refused with ENOPROTOOPT)
//! and `pipe error: Not supported` (a `sendmsg` carrying a descriptor refused with EOPNOTSUPP).
//! The fixture checks, with Linux's values:
//!
//! - `SO_SNDBUF` and `SO_RCVBUF` read back 212992 (the Linux default for AF_UNIX) on a fresh
//!   SOCK_STREAM and SOCK_SEQPACKET socket.
//! - A value set with `setsockopt` reads back doubled, as on Linux, and a value above the
//!   212992 limit is capped there before it is doubled, so reads back 425984.
//! - A SOCK_SEQPACKET socket can be sent over SCM_RIGHTS, with `MSG_NOSIGNAL | MSG_DONTWAIT` on
//!   the `sendmsg`. The received descriptor writes to the socket's peer. A SOCK_STREAM socket is
//!   sent the same way as a control.

#![no_std]
#![no_main]

use core::{
    ffi::{c_char, c_int, c_void},
    panic::PanicInfo,
};

#[link(name = "c")]
unsafe extern "C" {
    fn socketpair(domain: c_int, kind: c_int, protocol: c_int, pair: *mut c_int) -> c_int;
    fn setsockopt(fd: c_int, level: c_int, name: c_int, value: *const c_void, length: u32) -> c_int;
    fn getsockopt(fd: c_int, level: c_int, name: c_int, value: *mut c_void, length: *mut u32) -> c_int;
    fn sendmsg(fd: c_int, message: *const MsgHdr, flags: c_int) -> isize;
    fn recvmsg(fd: c_int, message: *mut MsgHdr, flags: c_int) -> isize;
    fn read(fd: c_int, buffer: *mut c_void, length: usize) -> isize;
    fn write(fd: c_int, data: *const u8, length: usize) -> isize;
    fn close(fd: c_int) -> c_int;
    fn _exit(status: c_int) -> !;
}

const AF_UNIX: c_int = 1;
const SOCK_STREAM: c_int = 1;
const SOCK_SEQPACKET: c_int = 5;
const SOL_SOCKET: c_int = 1;
const SO_SNDBUF: c_int = 7;
const SO_RCVBUF: c_int = 8;
const SCM_RIGHTS: c_int = 1;
const MSG_DONTWAIT: c_int = 0x40;
const MSG_NOSIGNAL: c_int = 0x4000;
/// The Linux default for AF_UNIX send and receive buffers (`wmem_default` and `rmem_default`).
const DEFAULT_BUFFER: c_int = 212_992;
/// Linux caps a requested buffer at `wmem_max` and `rmem_max`, which default to 212992, then
/// doubles it. The largest value a read can return is therefore twice the cap.
const MAXIMUM_BUFFER: c_int = 2 * DEFAULT_BUFFER;
/// The byte sent with a descriptor, and the byte written through the received descriptor.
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

/// One SCM_RIGHTS control record carrying one descriptor. Its size is CMSG_SPACE(4) = 24 bytes.
#[repr(C)]
struct RightsRecord {
    length: usize,
    level: c_int,
    kind: c_int,
    descriptor: c_int,
    padding: c_int,
}

/// The space the control record occupies in the message, and the length its header records.
const RIGHTS_SPACE: usize = 24;
const RIGHTS_LENGTH: usize = 20;

fn say(message: &[u8]) {
    // SAFETY: The buffer is readable for its whole length, and fd 1 is the console.
    unsafe { write(1, message.as_ptr(), message.len()) };
}

/// Reports a check that failed by name, so a failing run says which request was refused.
fn check(name: &[u8], passed: bool) -> bool {
    if !passed {
        say(b"HATOS K25 check failed: ");
        say(name);
        say(b"\n");
    }
    passed
}

/// Makes a connected AF_UNIX pair of the given type, or `None` when socketpair refuses it.
fn pair(kind: c_int) -> Option<[c_int; 2]> {
    let mut fds = [-1 as c_int; 2];
    // SAFETY: `fds` holds the two descriptors that socketpair writes.
    (unsafe { socketpair(AF_UNIX, kind, 0, fds.as_mut_ptr()) } == 0).then_some(fds)
}

/// Closes each descriptor once, after its last use.
fn close_all(fds: &[c_int]) {
    for &fd in fds {
        // SAFETY: Each descriptor was returned by socketpair or recvmsg and is closed once.
        unsafe { close(fd) };
    }
}

/// Reads a buffer size with getsockopt. Returns the value, or `None` when the call fails.
fn buffer_size(fd: c_int, option: c_int) -> Option<c_int> {
    let mut value: c_int = 0;
    let mut length: u32 = 4;
    // SAFETY: The output is a writable c_int and `length` holds its size.
    let result = unsafe {
        getsockopt(fd, SOL_SOCKET, option, (&raw mut value).cast(), &raw mut length)
    };
    (result == 0 && length == 4).then_some(value)
}

/// Sets a buffer size with setsockopt. Returns whether the call succeeded.
fn set_buffer_size(fd: c_int, option: c_int, value: c_int) -> bool {
    // SAFETY: The option value is a readable c_int of the stated length.
    unsafe { setsockopt(fd, SOL_SOCKET, option, (&raw const value).cast(), 4) == 0 }
}

/// Both buffer sizes of a fresh socket of this type read back as the Linux default.
fn default_buffers(kind: c_int) -> bool {
    let Some(fds) = pair(kind) else {
        return false;
    };
    let passed = buffer_size(fds[0], SO_SNDBUF) == Some(DEFAULT_BUFFER)
        && buffer_size(fds[0], SO_RCVBUF) == Some(DEFAULT_BUFFER);
    close_all(&fds);
    passed
}

/// A set value reads back doubled, for both buffer sizes of this socket type.
fn set_doubles(kind: c_int) -> bool {
    let Some(fds) = pair(kind) else {
        return false;
    };
    let passed = set_buffer_size(fds[0], SO_SNDBUF, 4096)
        && buffer_size(fds[0], SO_SNDBUF) == Some(8192)
        && set_buffer_size(fds[0], SO_RCVBUF, 4096)
        && buffer_size(fds[0], SO_RCVBUF) == Some(8192);
    close_all(&fds);
    passed
}

/// A value above the limit is capped at 212992, then doubled, so it reads back 425984.
fn set_caps(kind: c_int) -> bool {
    let Some(fds) = pair(kind) else {
        return false;
    };
    let passed = set_buffer_size(fds[0], SO_SNDBUF, c_int::MAX)
        && buffer_size(fds[0], SO_SNDBUF) == Some(MAXIMUM_BUFFER)
        && set_buffer_size(fds[0], SO_RCVBUF, c_int::MAX)
        && buffer_size(fds[0], SO_RCVBUF) == Some(MAXIMUM_BUFFER);
    close_all(&fds);
    passed
}

/// Sends `socket`'s payload with one descriptor, `passed`, in an SCM_RIGHTS record.
fn send_descriptor(socket: c_int, passed: c_int) -> bool {
    let payload = [PAYLOAD];
    let mut iov = IoVec {
        base: payload.as_ptr().cast_mut().cast(),
        length: 1,
    };
    let mut record = RightsRecord {
        length: RIGHTS_LENGTH,
        level: SOL_SOCKET,
        kind: SCM_RIGHTS,
        descriptor: passed,
        padding: 0,
    };
    let message = MsgHdr {
        name: core::ptr::null_mut(),
        name_length: 0,
        iov: &raw mut iov,
        iov_count: 1,
        control: (&raw mut record).cast(),
        control_length: RIGHTS_SPACE,
        flags: 0,
    };
    // SAFETY: Every pointer in the message names a live local that outlives the call.
    unsafe { sendmsg(socket, &raw const message, MSG_NOSIGNAL | MSG_DONTWAIT) == 1 }
}

/// Receives one payload byte and one descriptor from `socket`. Returns the descriptor.
fn receive_descriptor(socket: c_int) -> Option<c_int> {
    let mut payload = [0_u8; 1];
    let mut iov = IoVec {
        base: payload.as_mut_ptr().cast(),
        length: 1,
    };
    let mut record = RightsRecord {
        length: 0,
        level: 0,
        kind: 0,
        descriptor: -1,
        padding: 0,
    };
    let mut message = MsgHdr {
        name: core::ptr::null_mut(),
        name_length: 0,
        iov: &raw mut iov,
        iov_count: 1,
        control: (&raw mut record).cast(),
        control_length: RIGHTS_SPACE,
        flags: 0,
    };
    // SAFETY: Every pointer in the message names a live local that outlives the call.
    let count = unsafe { recvmsg(socket, &raw mut message, 0) };
    (count == 1 && payload[0] == PAYLOAD && record.kind == SCM_RIGHTS && record.descriptor >= 0)
        .then_some(record.descriptor)
}

/// A descriptor of the given socket type can be sent over a carrier pair of the same type, and
/// the received copy writes to the other end of its own pair.
fn passes_descriptor(kind: c_int) -> bool {
    let (Some(carrier), Some(target)) = (pair(kind), pair(kind)) else {
        return false;
    };
    let mut passed = false;
    if send_descriptor(carrier[0], target[1]) {
        if let Some(received) = receive_descriptor(carrier[1]) {
            let payload = [PAYLOAD];
            // SAFETY: The payload is readable for its one byte, and `received` is open.
            let sent = unsafe { write(received, payload.as_ptr(), 1) } == 1;
            let mut byte = [0_u8; 1];
            // SAFETY: The buffer is writable for its one byte, and the peer end is open.
            let got = unsafe { read(target[0], byte.as_mut_ptr().cast(), 1) } == 1;
            passed = sent && got && byte[0] == PAYLOAD;
            close_all(&[received]);
        }
    }
    close_all(&carrier);
    close_all(&target);
    passed
}

#[unsafe(no_mangle)]
extern "C" fn main(_argc: c_int, _argv: *const *const c_char, _env: *const *const c_char) -> c_int {
    let passed = check(b"SO_SNDBUF and SO_RCVBUF default on SOCK_STREAM", default_buffers(SOCK_STREAM))
        & check(b"SO_SNDBUF and SO_RCVBUF default on SOCK_SEQPACKET", default_buffers(SOCK_SEQPACKET))
        & check(b"set buffer size reads back doubled on SOCK_STREAM", set_doubles(SOCK_STREAM))
        & check(b"set buffer size reads back doubled on SOCK_SEQPACKET", set_doubles(SOCK_SEQPACKET))
        & check(b"buffer size is capped at 212992 before doubling on SOCK_SEQPACKET", set_caps(SOCK_SEQPACKET))
        & check(b"SOCK_STREAM descriptor passes over SCM_RIGHTS", passes_descriptor(SOCK_STREAM))
        & check(b"SOCK_SEQPACKET descriptor passes over SCM_RIGHTS", passes_descriptor(SOCK_SEQPACKET));
    if passed {
        say(b"HATOS K25 IPC sockets: PASS\n");
        // SAFETY: Ends the fixture.
        unsafe { _exit(0) }
    }
    say(b"HATOS K25 IPC sockets: FAIL\n");
    // SAFETY: Ends the fixture.
    unsafe { _exit(1) }
}

#[panic_handler]
fn panic(_: &PanicInfo<'_>) -> ! {
    say(b"HATOS K25 IPC sockets: panic\n");
    // SAFETY: Ends the whole fixture after a failed assertion.
    unsafe { _exit(2) }
}
