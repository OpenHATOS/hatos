//! Static musl /init for the x86-64 UEFI smoke of contract K4
//! (specs/001-firefox-on-hatos/contracts/kernel-abi.md, research R5).
//!
//! `scripts/smoke-x86-rust-uefi.py` runs this with `HATOS_X86_SMOKE_CONTRACT=k4`. The process
//! checks shared memory through memfd:
//!
//! - `memfd_create` with an unimplemented flag returns EINVAL, and a valid call succeeds.
//! - A `MAP_SHARED` mapping of the memfd writes bytes that a second mapping at another offset
//!   reads back.
//! - `open("/proc/self/fd/N", O_RDONLY | O_CLOEXEC)` returns a new descriptor of the same
//!   object. It reads the bytes written through the first descriptor, `write` on it fails with
//!   EBADF, and `mmap(MAP_SHARED, PROT_WRITE)` on it fails with EACCES. Read-only
//!   `MAP_SHARED` mappings of it work at offset zero and at a non-zero offset.
//! - `MAP_SHARED` with an address hint succeeds, and the bytes it writes are visible through
//!   the first mapping.
//! - A descriptor for the memfd passes to a forked child over `SCM_RIGHTS`. The child maps it,
//!   reads the parent's bytes, and writes its own bytes. The parent, after the child's
//!   acknowledgement, reads those bytes through its own mapping, and the child exits with 7.
//!
//! The fixture passes on the x86-64 kernel when shared memfd mappings, the `/proc/self/fd`
//! reopen and descriptor passing work together. Linux passes it too, as the control run.
#![no_std]
#![no_main]

use core::{
    ffi::{c_char, c_int, c_long, c_void},
    mem::size_of,
    panic::PanicInfo,
    ptr::{null_mut, read_volatile, write_volatile},
};

#[link(name = "c")]
unsafe extern "C" {
    fn syscall(number: c_long, ...) -> c_long;
    fn open(path: *const c_char, flags: c_int, ...) -> c_int;
    fn close(fd: c_int) -> c_int;
    fn read(fd: c_int, buffer: *mut c_void, count: usize) -> isize;
    fn write(fd: c_int, data: *const c_void, count: usize) -> isize;
    fn ftruncate(fd: c_int, length: i64) -> c_int;
    fn mmap(
        address: *mut c_void,
        length: usize,
        protection: c_int,
        flags: c_int,
        fd: c_int,
        offset: i64,
    ) -> *mut c_void;
    fn mount(
        source: *const c_char,
        target: *const c_char,
        kind: *const c_char,
        flags: usize,
        data: *const c_void,
    ) -> c_int;
    fn socketpair(domain: c_int, kind: c_int, protocol: c_int, pair: *mut c_int) -> c_int;
    fn sendmsg(socket: c_int, message: *const MsgHdr, flags: c_int) -> isize;
    fn recvmsg(socket: c_int, message: *mut MsgHdr, flags: c_int) -> isize;
    fn fork() -> c_int;
    fn waitpid(pid: c_int, status: *mut c_int, options: c_int) -> c_int;
    fn _exit(status: c_int) -> !;
    fn __errno_location() -> *mut c_int;
}

const SYS_MEMFD_CREATE: c_long = 319;
const MFD_CLOEXEC: c_long = 1;
const MFD_ALLOW_SEALING: c_long = 2;
/// A flag bit `memfd_create` does not implement.
const UNIMPLEMENTED_MFD_FLAG: c_long = 0x80;
const O_RDONLY: c_int = 0;
const O_CLOEXEC: c_int = 0o2000000;
const PROT_READ: c_int = 1;
const PROT_READ_WRITE: c_int = 3;
const MAP_SHARED: c_int = 1;
const MAP_FAILED: usize = usize::MAX;
/// An address hint in the middle of the 47-bit user space. A hint is advisory (K3).
const HINT: usize = 0x2000_0000_0000;
const AF_UNIX: c_int = 1;
const SOCK_STREAM: c_int = 1;
const SOL_SOCKET: c_int = 1;
const SCM_RIGHTS: c_int = 1;
/// `CMSG_LEN` of one descriptor: the 16-byte header and a 4-byte `int`.
const CMSG_LEN_ONE_FD: usize = 20;
const EBADF: c_int = 9;
const EACCES: c_int = 13;
const EINVAL: c_int = 22;
/// Exit status of the child that must come back unchanged through `waitpid`.
const CHILD_STATUS: c_int = 7;
const PAGE: usize = 4096;
const OBJECT_PAGES: usize = 3;
const OBJECT_BYTES: usize = OBJECT_PAGES * PAGE;

/// `struct iovec`.
#[repr(C)]
struct IoVec {
    base: *mut c_void,
    length: usize,
}

/// `struct msghdr` for x86-64 (msg_namelen is a 32-bit field followed by padding).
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

/// One control message that carries a single descriptor, with the padding that
/// `CMSG_SPACE` adds.
#[repr(C)]
struct ControlFd {
    length: usize,
    level: c_int,
    kind: c_int,
    fd: c_int,
    padding: c_int,
}

const ZERO_CONTROL: ControlFd = ControlFd {
    length: 0,
    level: 0,
    kind: 0,
    fd: 0,
    padding: 0,
};

fn say(message: &[u8]) {
    // SAFETY: The buffer is readable for its whole length, and fd 1 is the console.
    unsafe { write(1, message.as_ptr().cast(), message.len()) };
}

/// Prints `label` when a check fails, and returns the check's result.
fn check(label: &[u8], passed: bool) -> bool {
    if !passed {
        say(b"HATOS K4 failed: ");
        say(label);
        say(b"\n");
    }
    passed
}

/// Mounts procfs on the empty `/proc` directory of the initramfs. The kernel does not mount it
/// before `/init` runs, as the base fixture does not either.
fn mount_proc() -> bool {
    // SAFETY: All three names are NUL-terminated static C strings, and no data is passed.
    let mounted = unsafe {
        mount(
            c"proc".as_ptr(),
            c"/proc".as_ptr(),
            c"proc".as_ptr(),
            0,
            core::ptr::null(),
        )
    };
    mounted == 0
}

fn errno() -> c_int {
    // SAFETY: musl returns a pointer to this thread's errno, which is always valid.
    unsafe { *__errno_location() }
}

/// Maps `length` bytes and returns the address, or the errno on failure.
fn map(
    address: *mut c_void,
    length: usize,
    protection: c_int,
    fd: c_int,
    offset: usize,
) -> Result<usize, c_int> {
    // SAFETY: mmap reads no caller memory. A non-null hint is advisory, and a fixed mapping is not requested.
    let mapped =
        unsafe { mmap(address, length, protection, MAP_SHARED, fd, offset as i64) } as usize;
    if mapped == MAP_FAILED {
        Err(errno())
    } else {
        Ok(mapped)
    }
}

/// Writes `bytes` at `address`, which must be readable and writable for their length.
fn put(address: usize, bytes: &[u8]) {
    for (index, byte) in bytes.iter().enumerate() {
        // SAFETY: The caller mapped at least `bytes.len()` writable bytes at `address`.
        unsafe { write_volatile((address + index) as *mut u8, *byte) };
    }
}

/// True when the bytes at `address` equal `expected`.
fn holds(address: usize, expected: &[u8]) -> bool {
    expected.iter().enumerate().all(|(index, byte)| {
        // SAFETY: The caller mapped at least `expected.len()` readable bytes at `address`.
        unsafe { read_volatile((address + index) as *const u8) == *byte }
    })
}

/// Writes the path `/proc/self/fd/<fd>` into `buffer` as a NUL-terminated string.
fn fd_path(fd: c_int, buffer: &mut [u8; 32]) -> *const c_char {
    let prefix = b"/proc/self/fd/";
    buffer[..prefix.len()].copy_from_slice(prefix);
    let mut digits = [0_u8; 10];
    let mut count = 0;
    let mut value = fd as u32;
    loop {
        digits[count] = b'0' + (value % 10) as u8;
        count += 1;
        value /= 10;
        if value == 0 {
            break;
        }
    }
    for index in 0..count {
        buffer[prefix.len() + index] = digits[count - 1 - index];
    }
    buffer[prefix.len() + count] = 0;
    buffer.as_ptr().cast()
}

/// Creates a sealable memfd, and checks that an unimplemented flag is refused with EINVAL.
fn create_memfd() -> Option<c_int> {
    // SAFETY: The name is a NUL-terminated string. The refused call creates no object.
    let refused = unsafe {
        syscall(
            SYS_MEMFD_CREATE,
            c"hatos-k4".as_ptr(),
            UNIMPLEMENTED_MFD_FLAG,
        )
    };
    if !check(
        b"unimplemented memfd flag returns EINVAL",
        refused == -1 && errno() == EINVAL,
    ) {
        return None;
    }
    // SAFETY: The name is a NUL-terminated string. The flags are the ones K4 requires.
    let fd = unsafe {
        syscall(
            SYS_MEMFD_CREATE,
            c"hatos-k4".as_ptr(),
            MFD_CLOEXEC | MFD_ALLOW_SEALING,
        )
    };
    if !check(
        b"memfd_create with MFD_CLOEXEC and MFD_ALLOW_SEALING",
        fd >= 0,
    ) {
        return None;
    }
    // SAFETY: fd is a descriptor this process just created, and ftruncate reads no memory.
    let sized = unsafe { ftruncate(fd as c_int, OBJECT_BYTES as i64) };
    check(b"ftruncate the memfd to three pages", sized == 0).then_some(fd as c_int)
}

/// Reopens the memfd through `/proc/self/fd/N` read-only, and checks the new description.
fn reopen_read_only(fd: c_int) -> Option<c_int> {
    let mut path = [0_u8; 32];
    let path = fd_path(fd, &mut path);
    // SAFETY: path is a NUL-terminated string that lives for the call.
    let reopened = unsafe { open(path, O_RDONLY | O_CLOEXEC) };
    if !check(b"open /proc/self/fd/N read-only", reopened >= 0) {
        return None;
    }
    let mut buffer = [0_u8; 8];
    // SAFETY: buffer is writable for its length, and reopened is a descriptor from open.
    let count = unsafe { read(reopened, buffer.as_mut_ptr().cast(), buffer.len()) };
    if !check(
        b"read through the reopened descriptor",
        count == 8 && &buffer == b"parent-0",
    ) {
        return None;
    }
    // SAFETY: The byte is readable. A read-only descriptor refuses it, so no byte is written.
    let written = unsafe { write(reopened, b"x".as_ptr().cast(), 1) };
    if !check(
        b"write to the read-only descriptor fails with EBADF",
        written == -1 && errno() == EBADF,
    ) {
        return None;
    }
    let writable = map(null_mut(), PAGE, PROT_READ_WRITE, reopened, 0);
    if !check(
        b"writable MAP_SHARED of the read-only descriptor fails with EACCES",
        writable == Err(EACCES),
    ) {
        return None;
    }
    let readable = map(null_mut(), PAGE, PROT_READ, reopened, 0);
    if !check(
        b"read-only MAP_SHARED of the reopened descriptor",
        readable.is_ok_and(|address| holds(address, b"parent-0")),
    ) {
        return None;
    }
    Some(reopened)
}

/// Maps at a non-zero offset, a hinted address, and checks that writes are shared between them.
fn check_offsets_and_hints(fd: c_int, first: usize, reopened: c_int) -> bool {
    // The read-only descriptor sees the bytes written through the first mapping at page 2.
    let second = map(null_mut(), PAGE, PROT_READ, reopened, 2 * PAGE);
    if !check(
        b"read-only MAP_SHARED at offset 2 pages",
        second.is_ok_and(|address| holds(address, b"parent-2")),
    ) {
        return false;
    }
    // A hinted MAP_SHARED of page 1 writes through to the first mapping.
    let hinted = map(HINT as *mut c_void, PAGE, PROT_READ_WRITE, fd, PAGE);
    let Ok(hinted) = hinted else {
        check(b"MAP_SHARED with an address hint", false);
        return false;
    };
    put(hinted, b"hint-1");
    check(
        b"write through a hinted mapping is visible through the first mapping",
        holds(first + PAGE, b"hint-1"),
    )
}

/// Sends `fd` over `socket` as an `SCM_RIGHTS` control message. Returns true when the byte goes.
fn send_fd(socket: c_int, fd: c_int) -> bool {
    let mut byte = *b"k";
    let mut iov = IoVec {
        base: byte.as_mut_ptr().cast(),
        length: 1,
    };
    let mut control = ControlFd {
        length: CMSG_LEN_ONE_FD,
        level: SOL_SOCKET,
        kind: SCM_RIGHTS,
        fd,
        padding: 0,
    };
    let message = MsgHdr {
        name: null_mut(),
        name_length: 0,
        iov: &raw mut iov,
        iov_count: 1,
        control: (&raw mut control).cast(),
        control_length: size_of::<ControlFd>(),
        flags: 0,
    };
    // SAFETY: Every pointer in the message names a live local of this frame for the call.
    unsafe { sendmsg(socket, &raw const message, 0) == 1 }
}

/// Receives one descriptor sent with `send_fd`, or returns `None`.
fn receive_fd(socket: c_int) -> Option<c_int> {
    let mut byte = [0_u8; 1];
    let mut iov = IoVec {
        base: byte.as_mut_ptr().cast(),
        length: 1,
    };
    let mut control = ZERO_CONTROL;
    let mut message = MsgHdr {
        name: null_mut(),
        name_length: 0,
        iov: &raw mut iov,
        iov_count: 1,
        control: (&raw mut control).cast(),
        control_length: size_of::<ControlFd>(),
        flags: 0,
    };
    // SAFETY: Every pointer in the message names a live local of this frame for the call.
    let received = unsafe { recvmsg(socket, &raw mut message, 0) };
    if received != 1
        || control.length != CMSG_LEN_ONE_FD
        || control.level != SOL_SOCKET
        || control.kind != SCM_RIGHTS
    {
        return None;
    }
    Some(control.fd)
}

/// Passes the memfd to a child over `SCM_RIGHTS`, and checks the child's write.
fn check_descriptor_passing(fd: c_int, first: usize) -> bool {
    let mut pair = [0 as c_int; 2];
    // SAFETY: pair has room for the two descriptors that socketpair writes.
    let made = unsafe { socketpair(AF_UNIX, SOCK_STREAM, 0, pair.as_mut_ptr()) };
    if !check(b"socketpair for descriptor passing", made == 0) {
        return false;
    }
    // SAFETY: fork has no arguments to validate. The child only runs the code below and exits.
    let child = unsafe { fork() };
    if child == 0 {
        // SAFETY: The child closes its copy of the parent's end and keeps its own.
        unsafe { close(pair[0]) };
        let Some(received) = receive_fd(pair[1]) else {
            // SAFETY: Ends the child, which owns no state the parent needs.
            unsafe { _exit(1) }
        };
        let Ok(mine) = map(null_mut(), OBJECT_BYTES, PROT_READ_WRITE, received, 0) else {
            // SAFETY: Ends the child, which owns no state the parent needs.
            unsafe { _exit(2) }
        };
        if !holds(mine, b"parent-0") {
            // SAFETY: Ends the child, which owns no state the parent needs.
            unsafe { _exit(3) }
        }
        put(mine + PAGE, b"child-1");
        // SAFETY: The acknowledgement byte is readable, and pair[1] is the child's socket.
        unsafe { write(pair[1], b"a".as_ptr().cast(), 1) };
        // SAFETY: Ends the child with the status the parent checks.
        unsafe { _exit(CHILD_STATUS) }
    }
    // SAFETY: The parent's copy of the child's end is closed, so the child's exit ends the read.
    unsafe { close(pair[1]) };
    if !check(b"fork for descriptor passing", child > 0) {
        return false;
    }
    let sent = send_fd(pair[0], fd);
    let mut acknowledgement = [0_u8; 1];
    // SAFETY: The buffer is writable for its one byte, and pair[0] is the parent's socket.
    let acknowledged = unsafe { read(pair[0], acknowledgement.as_mut_ptr().cast(), 1) };
    if !check(
        b"descriptor passed over SCM_RIGHTS and acknowledged",
        sent && acknowledged == 1,
    ) {
        return false;
    }
    if !check(
        b"child write is visible through the parent's mapping",
        holds(first + PAGE, b"child-1"),
    ) {
        return false;
    }
    let mut status: c_int = -1;
    // SAFETY: waitpid receives the child's pid and writable status storage.
    let waited = unsafe { waitpid(child, &raw mut status, 0) };
    check(
        b"child exits with its status",
        waited == child && status & 0x7f == 0 && (status >> 8) & 0xff == CHILD_STATUS,
    )
}

#[unsafe(no_mangle)]
extern "C" fn main(_argc: c_int, _argv: *const *const c_char, _env: *const *const c_char) -> c_int {
    let passed = mount_proc()
        && (|| {
            let fd = create_memfd()?;
            let first = map(null_mut(), OBJECT_BYTES, PROT_READ_WRITE, fd, 0).ok()?;
            put(first, b"parent-0");
            put(first + 2 * PAGE, b"parent-2");
            let reopened = reopen_read_only(fd)?;
            check_offsets_and_hints(fd, first, reopened).then_some((fd, first))
        })()
        .is_some_and(|(fd, first)| check_descriptor_passing(fd, first));
    if passed {
        say(b"HATOS K4 shared memory: PASS\n");
        // SAFETY: Ends the fixture.
        unsafe { _exit(0) }
    }
    say(b"HATOS K4 shared memory: FAIL\n");
    // SAFETY: Ends the fixture.
    unsafe { _exit(1) }
}

#[panic_handler]
fn panic(_: &PanicInfo<'_>) -> ! {
    say(b"HATOS K4 shared memory: panic\n");
    // SAFETY: Ends the whole fixture after a failed assertion.
    unsafe { _exit(2) }
}
