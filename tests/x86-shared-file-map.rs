//! Static musl /init for the x86-64 UEFI smoke of shared, demand-paged file mappings
//! (issue #409, research R4, task T043).
//!
//! `scripts/smoke-x86-rust-uefi.py` runs this with `HATOS_X86_SMOKE_CONTRACT=shared-file-map`
//! on a disposable ext4 data volume. The volume holds `/data/shared/large.bin`, 32 MiB whose
//! little-endian 64-bit word at byte offset `o` is `(o ^ SALT) * MULT` (wrapping), so every
//! offset has a known value. The process checks that:
//!
//! 1. a read-only `MAP_SHARED` mapping of the file costs no frames until its pages are touched;
//! 2. every word of the mapping holds the pattern for its file offset;
//! 3. a forked child that maps the same file in its own space shares the frames: together the
//!    two mappings take one copy of the file, which `sysinfo` reports as free frames;
//! 4. a `MAP_SHARED` mapping at a file offset shows the bytes at that offset;
//! 5. a writable `MAP_SHARED` mapping of the read-only descriptor fails with `EACCES`;
//! 6. a `MAP_PRIVATE` write is visible only to its own mapping: the shared mappings and the file
//!    (read back with `pread`) keep the pattern.
//!
//! The child exits 0 when its own mapping matches, and the parent waits for it.
//!
//! Without shared file frames each mapping copies the file, so check 3 fails with three copies.
#![no_std]
#![no_main]

use core::{
    ffi::{c_char, c_int, c_long, c_ulong, c_void},
    panic::PanicInfo,
    ptr::{self, read_volatile, write_volatile},
};

#[link(name = "c")]
unsafe extern "C" {
    fn open(path: *const c_char, flags: c_int, ...) -> c_int;
    fn close(fd: c_int) -> c_int;
    fn pread(fd: c_int, buffer: *mut c_void, count: usize, offset: c_long) -> isize;
    fn read(fd: c_int, buffer: *mut c_void, count: usize) -> isize;
    fn write(fd: c_int, data: *const c_void, length: usize) -> isize;
    fn pipe(descriptors: *mut c_int) -> c_int;
    fn mmap(
        address: *mut c_void,
        length: usize,
        protection: c_int,
        flags: c_int,
        fd: c_int,
        offset: c_long,
    ) -> *mut c_void;
    fn munmap(address: *mut c_void, length: usize) -> c_int;
    fn mprotect(address: *mut c_void, length: usize, protection: c_int) -> c_int;
    fn madvise(address: *mut c_void, length: usize, advice: c_int) -> c_int;
    fn mremap(
        old: *mut c_void,
        old_length: usize,
        new_length: usize,
        flags: c_int,
        ...
    ) -> *mut c_void;
    fn fork() -> c_int;
    fn waitpid(pid: c_int, status: *mut c_int, options: c_int) -> c_int;
    fn sysinfo(info: *mut SysInfo) -> c_int;
    fn _exit(status: c_int) -> !;
    fn __errno_location() -> *mut c_int;
}

/// The layout of `struct sysinfo` on LP64 Linux and musl.
#[repr(C)]
struct SysInfo {
    uptime: c_ulong,
    loads: [c_ulong; 3],
    totalram: c_ulong,
    freeram: c_ulong,
    sharedram: c_ulong,
    bufferram: c_ulong,
    totalswap: c_ulong,
    freeswap: c_ulong,
    procs: u16,
    pad: u16,
    totalhigh: c_ulong,
    freehigh: c_ulong,
    mem_unit: u32,
    reserved: [u8; 4],
}

const O_RDONLY: c_int = 0;
const PROT_READ: c_int = 1;
const PROT_READ_WRITE: c_int = 3;
const MAP_SHARED: c_int = 1;
const MAP_PRIVATE: c_int = 2;
const MREMAP_MAYMOVE: c_int = 1;
const MADV_DONTNEED: c_int = 4;
const MAP_FAILED: usize = usize::MAX;
const EACCES: c_int = 13;

const PATH: &[u8] = b"/data/shared/large.bin\0";
const PAGE: usize = 4096;
const MIB: usize = 1 << 20;
/// Size of the file the data volume holds. Shared by the fixture and `smoke-x86-rust-uefi.py`.
const SIZE: usize = 32 * MIB;
/// Frames a mapping may take before any of its pages is touched.
const DEMAND_SLACK: u64 = MIB as u64;
/// Frames that two shared mappings may take beyond one copy of the file: page tables and the
/// kernel's own buffers for the read.
const SHARE_SLACK: u64 = 4 * MIB as u64;
/// Pattern constants: the file's word at offset `o` is `(o ^ SALT) * MULT`.
const SALT: u64 = 0x6a09_e667_f3bc_c908;
const MULT: u64 = 0x9e37_79b9_7f4a_7c15;

fn say(message: &[u8]) {
    // SAFETY: The buffer is readable for its whole length, and fd 1 is the console.
    unsafe { write(1, message.as_ptr().cast(), message.len()) };
}

/// Prints `label` when a check fails, and returns the check's result.
fn check(label: &[u8], passed: bool) -> bool {
    if !passed {
        say(b"HATOS shared file map failed: ");
        say(label);
        say(b"\n");
    }
    passed
}

fn errno() -> c_int {
    // SAFETY: __errno_location returns this thread's errno cell, which stays valid.
    unsafe { *__errno_location() }
}

/// The file's word at byte offset `offset`, which is 8-aligned.
fn word_at(offset: u64) -> u64 {
    (offset ^ SALT).wrapping_mul(MULT)
}

/// Maps `length` bytes of `fd` at file `offset`. Returns the address, or the errno.
fn map_file(
    fd: c_int,
    offset: c_long,
    length: usize,
    protection: c_int,
    flags: c_int,
) -> Result<usize, c_int> {
    // SAFETY: A null hint asks the kernel to choose the address. The mapping reads no caller memory.
    let address = unsafe { mmap(ptr::null_mut(), length, protection, flags, fd, offset) } as usize;
    if address == MAP_FAILED {
        Err(errno())
    } else {
        Ok(address)
    }
}

/// Whether `length` bytes at `address` (page aligned) hold the pattern for file offsets from `first`.
fn verify(address: usize, first: u64, length: usize) -> bool {
    let mut offset = 0;
    while offset < length {
        // SAFETY: The caller mapped [address, address + length) readable, and offset is 8-aligned
        // and below length, so the 8-byte read stays inside the mapping.
        let value = unsafe { read_volatile((address + offset) as *const u64) };
        if value != word_at(first + offset as u64) {
            return false;
        }
        offset += 8;
    }
    true
}

/// Frames the kernel reports free, in bytes. `None` if `sysinfo` fails.
fn free_bytes() -> Option<u64> {
    let mut info = SysInfo {
        uptime: 0,
        loads: [0; 3],
        totalram: 0,
        freeram: 0,
        sharedram: 0,
        bufferram: 0,
        totalswap: 0,
        freeswap: 0,
        procs: 0,
        pad: 0,
        totalhigh: 0,
        freehigh: 0,
        mem_unit: 0,
        reserved: [0; 4],
    };
    // SAFETY: `info` is a writable structure of the layout that sysinfo(2) fills.
    if unsafe { sysinfo(&raw mut info) } != 0 {
        return None;
    }
    Some(info.freeram.saturating_mul(u64::from(info.mem_unit.max(1))))
}

/// Sends one byte to a pipe. Returns whether the write succeeded.
fn signal(descriptor: c_int, byte: u8) -> bool {
    // SAFETY: The one-byte buffer is readable for its length.
    unsafe { write(descriptor, (&raw const byte).cast(), 1) == 1 }
}

/// Waits for one byte on a pipe. Returns it, or `None` at end of file or on error.
fn wait_for(descriptor: c_int) -> Option<u8> {
    let mut byte = 0_u8;
    // SAFETY: The one-byte buffer is writable for its length.
    (unsafe { read(descriptor, (&raw mut byte).cast(), 1) } == 1).then_some(byte)
}

/// The child maps the file in its own space and reports when it has checked the contents.
/// It exits 0 when they match, after the parent releases it.
fn child(fd: c_int, to_parent: c_int, from_parent: c_int) -> ! {
    let mapped =
        map_file(fd, 0, SIZE, PROT_READ, MAP_SHARED).is_ok_and(|address| verify(address, 0, SIZE));
    let signalled = signal(to_parent, b'M');
    let released = wait_for(from_parent) == Some(b'G');
    // SAFETY: _exit ends the child without returning.
    unsafe { _exit(i32::from(!(mapped && signalled && released))) }
}

/// Runs every check of the fixture. Returns false at the first failure, after its label.
fn check_shared_file() -> bool {
    // SAFETY: open reads the path, which is a NUL terminated constant.
    let fd = unsafe { open(PATH.as_ptr().cast(), O_RDONLY) };
    if !check(b"could not open /data/shared/large.bin", fd >= 0) {
        return false;
    }
    let Some(before) = free_bytes() else {
        return check(b"sysinfo failed", false);
    };
    let Ok(first) = map_file(fd, 0, SIZE, PROT_READ, MAP_SHARED) else {
        return check(b"shared read-only mapping failed", false);
    };
    let Some(after_map) = free_bytes() else {
        return check(b"sysinfo failed", false);
    };
    if !check(
        b"mapping took frames before any page was touched",
        before.saturating_sub(after_map) <= DEMAND_SLACK,
    ) || !check(
        b"first mapping has the wrong contents",
        verify(first, 0, SIZE),
    ) {
        return false;
    }

    let mut to_parent = [0 as c_int; 2];
    let mut to_child = [0 as c_int; 2];
    // SAFETY: Each pipe call writes two descriptors into a two-element array.
    if !check(b"pipe failed", unsafe { pipe(to_parent.as_mut_ptr()) } == 0)
        || !check(b"pipe failed", unsafe { pipe(to_child.as_mut_ptr()) } == 0)
    {
        return false;
    }
    // SAFETY: fork takes no arguments. The child only maps, reads, writes and exits.
    let pid = unsafe { fork() };
    if pid == 0 {
        // SAFETY: The parent's end of each pipe is closed in the child, which uses the other ends.
        unsafe {
            close(to_parent[0]);
            close(to_child[1]);
        }
        child(fd, to_parent[1], to_child[0]);
    }
    if !check(b"fork failed", pid > 0) {
        return false;
    }
    // SAFETY: The child's ends are closed in the parent.
    unsafe {
        close(to_parent[1]);
        close(to_child[0]);
    }
    if !check(
        b"child did not report its mapping",
        wait_for(to_parent[0]) == Some(b'M'),
    ) {
        return false;
    }

    // The child holds its own mapping of the file, and so does the parent.
    let Ok(second) = map_file(fd, 0, SIZE, PROT_READ, MAP_SHARED) else {
        return check(b"second shared mapping failed", false);
    };
    let contents = verify(second, 0, SIZE);
    let Some(both) = free_bytes() else {
        return check(b"sysinfo failed", false);
    };
    if !check(b"second mapping has the wrong contents", contents)
        || !check(
            b"two shared mappings of one file took more than one copy",
            before.saturating_sub(both) <= SIZE as u64 + SHARE_SLACK,
        )
    {
        return false;
    }

    // A window at a file offset shows the bytes at that offset.
    let window_offset = 5 * MIB;
    let window = map_file(fd, window_offset as c_long, MIB, PROT_READ, MAP_SHARED);
    if !check(
        b"mapping at a file offset failed or has the wrong contents",
        window.is_ok_and(|address| verify(address, window_offset as u64, MIB)),
    ) {
        return false;
    }
    let window = window.unwrap_or(0);

    // mprotect cannot make a shared file mapping writable, as on Linux.
    // SAFETY: `second` is this process's mapping of SIZE bytes.
    let protected = unsafe { mprotect(second as *mut c_void, SIZE, PROT_READ_WRITE) };
    if !check(
        b"mprotect made a shared file mapping writable",
        protected == -1 && errno() == EACCES,
    ) {
        return false;
    }

    // MADV_DONTNEED drops the frames of the window. The next read gets the file's bytes again.
    // SAFETY: `window` is this process's mapping of MIB bytes.
    let advised = unsafe { madvise(window as *mut c_void, MIB, MADV_DONTNEED) };
    if !check(
        b"madvise(MADV_DONTNEED) of a file mapping failed",
        advised == 0,
    ) || !check(
        b"file pages did not read back after MADV_DONTNEED",
        verify(window, window_offset as u64, MIB),
    ) {
        return false;
    }

    // mremap moves the window and grows it. The grown part holds the file's next bytes.
    // SAFETY: `window` is this process's mapping of MIB bytes, which may move.
    let grown = unsafe { mremap(window as *mut c_void, MIB, 2 * MIB, MREMAP_MAYMOVE) } as usize;
    if !check(
        b"mremap of a file mapping failed or lost its pages",
        grown != MAP_FAILED && verify(grown, window_offset as u64, 2 * MIB),
    ) {
        return false;
    }
    let window = grown;

    // A writable shared mapping of a read-only descriptor is refused.
    let writable = map_file(fd, 0, PAGE, PROT_READ_WRITE, MAP_SHARED);
    if !check(
        b"writable MAP_SHARED of a read-only file was not refused with EACCES",
        writable == Err(EACCES),
    ) {
        return false;
    }

    // A private write is copied: only the writer sees it, and the file keeps its bytes.
    let Ok(private) = map_file(fd, 0, SIZE, PROT_READ_WRITE, MAP_PRIVATE) else {
        return check(b"private mapping failed", false);
    };
    let target = 3 * PAGE + 8;
    let original = word_at(target as u64).to_le_bytes()[0];
    let changed = original ^ 0xff;
    // SAFETY: `target` lies inside the private mapping of SIZE bytes, which is writable.
    unsafe { write_volatile((private + target) as *mut u8, changed) };
    // SAFETY: As above, the byte is readable.
    let seen = unsafe { read_volatile((private + target) as *const u8) };
    let mut stored = [0_u8; 8];
    // SAFETY: `stored` is writable for its eight bytes, and the offset is inside the file.
    let on_disk = unsafe { pread(fd, stored.as_mut_ptr().cast(), 8, target as c_long) };
    if !check(
        b"private write was not visible to its own mapping",
        seen == changed,
    ) || !check(
        b"private write reached the shared mapping",
        verify(second, 0, SIZE) && verify(first, 0, SIZE),
    ) || !check(
        b"private write changed the file",
        on_disk == 8 && stored == word_at(target as u64).to_le_bytes(),
    ) {
        return false;
    }

    for (address, length) in [(private, SIZE), (window, 2 * MIB), (second, SIZE)] {
        // SAFETY: Each address and length came from a successful mapping of this process.
        unsafe { munmap(address as *mut c_void, length) };
    }
    // SAFETY: The child reads its release byte and exits once the parent sends it.
    let released = signal(to_child[1], b'G');
    let mut status: c_int = -1;
    // SAFETY: waitpid receives the child's pid and writable status storage.
    let waited = unsafe { waitpid(pid, &raw mut status, 0) };
    // SAFETY: The descriptors are open and no longer used by this process.
    unsafe {
        close(to_parent[0]);
        close(to_child[1]);
        close(fd);
    }
    check(
        b"child did not match its mapping or exit 0",
        released && waited == pid && status == 0,
    )
}

#[unsafe(no_mangle)]
extern "C" fn main(_argc: c_int, _argv: *const *const c_char, _env: *const *const c_char) -> c_int {
    if check_shared_file() {
        say(b"HATOS shared file map: PASS\n");
        0
    } else {
        say(b"HATOS shared file map: FAIL\n");
        1
    }
}

#[panic_handler]
fn panic(_: &PanicInfo<'_>) -> ! {
    say(b"HATOS shared file map: FAIL\n");
    // SAFETY: Exiting is the only action left after a panic.
    unsafe { _exit(2) }
}
