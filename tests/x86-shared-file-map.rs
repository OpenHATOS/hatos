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
//!    (read back with `pread`) keep the pattern;
//! 7. `pwrite(2)` and `fallocate(FALLOC_FL_PUNCH_HOLE | FALLOC_FL_KEEP_SIZE)` are immediately
//!    coherent with live `MAP_SHARED` mappings (#465);
//! 8. shrinking a mapped file with `ftruncate(2)` invalidates cached pages past EOF so touching
//!    them raises `SIGBUS`, and touching a fresh page past EOF raises `SIGBUS` while the partial
//!    tail page reads zeros (#465);
//! 9. `MAP_SHARED` accepts an advisory hint, `MAP_FIXED`, and `MAP_FIXED_NOREPLACE` (#465);
//! 10. unlinking and recreating files on ext4 never serves stale cached pages after inode reuse (#465).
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
    fn unlink(path: *const c_char) -> c_int;
    fn ftruncate(fd: c_int, length: c_long) -> c_int;
    fn pread(fd: c_int, buffer: *mut c_void, count: usize, offset: c_long) -> isize;
    fn pwrite(fd: c_int, buffer: *const c_void, count: usize, offset: c_long) -> isize;
    fn read(fd: c_int, buffer: *mut c_void, count: usize) -> isize;
    fn write(fd: c_int, data: *const c_void, length: usize) -> isize;
    fn syscall(number: c_long, ...) -> c_long;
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
const O_RDWR: c_int = 2;
const O_CREAT: c_int = 0o100;
const O_TRUNC: c_int = 0o1000;
const PROT_NONE: c_int = 0;
const PROT_READ: c_int = 1;
const PROT_READ_WRITE: c_int = 3;
const MAP_SHARED: c_int = 1;
const MAP_PRIVATE: c_int = 2;
const MAP_FIXED: c_int = 0x10;
const MAP_ANONYMOUS: c_int = 0x20;
const MAP_FIXED_NOREPLACE: c_int = 0x10_0000;
const MREMAP_MAYMOVE: c_int = 1;
const MADV_DONTNEED: c_int = 4;
const SYS_FALLOCATE: c_long = 285;
const FALLOC_FL_KEEP_SIZE: c_int = 1;
const FALLOC_FL_PUNCH_HOLE: c_int = 2;
const SIGBUS: c_int = 7;
const MAP_FAILED: usize = usize::MAX;
const EACCES: c_int = 13;

const PATH: &[u8] = b"/data/shared/large.bin\0";
const COHERENT_PATH: &[u8] = b"/data/shared/coherent.bin\0";
const PARTIAL_PATH: &[u8] = b"/data/shared/partial.bin\0";
const REUSE_A_PATH: &[u8] = b"/data/shared/reuse_a.bin\0";
const REUSE_B_PATH: &[u8] = b"/data/shared/reuse_b.bin\0";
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
    if !check(
        b"child did not match its mapping or exit 0",
        released && waited == pid && status == 0,
    ) {
        return false;
    }
    check_coherence_sigbus_fixed_and_reuse()
}

/// Checks #465: `pwrite` + `PUNCH_HOLE` coherence, `ftruncate` + EOF `SIGBUS`, `MAP_SHARED`
/// hints/`MAP_FIXED`/`MAP_FIXED_NOREPLACE`, and ext4 inode reuse generation isolation.
fn check_coherence_sigbus_fixed_and_reuse() -> bool {
    // 1. Coherence with pwrite(2) and fallocate(PUNCH_HOLE), then ftruncate -> SIGBUS.
    // SAFETY: NUL-terminated path with O_CREAT|O_TRUNC|O_RDWR.
    let cfd = unsafe { open(COHERENT_PATH.as_ptr().cast(), O_RDWR | O_CREAT | O_TRUNC, 0o644) };
    if !check(b"open coherent.bin failed", cfd >= 0) {
        return false;
    }
    let page_a = [0xaa_u8; PAGE];
    let page_b = [0xbb_u8; PAGE];
    let page_c = [0xcc_u8; PAGE];
    // SAFETY: Buffers are valid for PAGE bytes.
    let wrote_ok = unsafe {
        pwrite(cfd, page_a.as_ptr().cast(), PAGE, 0) == PAGE as isize
            && pwrite(cfd, page_b.as_ptr().cast(), PAGE, PAGE as c_long) == PAGE as isize
            && pwrite(cfd, page_c.as_ptr().cast(), PAGE, (2 * PAGE) as c_long) == PAGE as isize
    };
    if !check(b"initial pwrite coherent.bin failed", wrote_ok) {
        unsafe { close(cfd) };
        return false;
    }
    let Ok(cmap) = map_file(cfd, 0, 3 * PAGE, PROT_READ, MAP_SHARED) else {
        unsafe { close(cfd) };
        return check(b"mmap coherent.bin failed", false);
    };
    // Fault all three pages into the cache before mutating the file.
    // SAFETY: `cmap` maps 3 * PAGE readable bytes of `coherent.bin`.
    let initial_ok = unsafe {
        read_volatile(cmap as *const u8) == 0xaa
            && read_volatile((cmap + PAGE) as *const u8) == 0xbb
            && read_volatile((cmap + 2 * PAGE) as *const u8) == 0xcc
    };
    if !check(b"initial coherent.bin read mismatch", initial_ok) {
        unsafe {
            munmap(cmap as *mut c_void, 3 * PAGE);
            close(cfd);
        }
        return false;
    }
    // Self-overlapping pwrite from the live mapping itself: [A, B, C] -> [A, A, B], NOT [A, A, A].
    // SAFETY: `cmap` is readable for 2 * PAGE bytes.
    let self_wrote =
        unsafe { pwrite(cfd, cmap as *const c_void, 2 * PAGE, PAGE as c_long) == (2 * PAGE) as isize };
    let self_ok = self_wrote
        && unsafe {
            read_volatile(cmap as *const u8) == 0xaa
                && read_volatile((cmap + PAGE) as *const u8) == 0xaa
                && read_volatile((cmap + 2 * PAGE) as *const u8) == 0xbb
        };
    if !check(b"self-overlapping pwrite corrupted cached pages", self_ok) {
        unsafe {
            munmap(cmap as *mut c_void, 3 * PAGE);
            close(cfd);
        }
        return false;
    }
    let patch = b"HATOS465";
    // SAFETY: `patch` is readable for 8 bytes.
    let patched = unsafe { pwrite(cfd, patch.as_ptr().cast(), patch.len(), 16) == 8 };
    let mut seen_patch = [0_u8; 8];
    for (i, slot) in seen_patch.iter_mut().enumerate() {
        // SAFETY: `cmap + 16 + i` is inside the 3-page readable mapping.
        *slot = unsafe { read_volatile((cmap + 16 + i) as *const u8) };
    }
    if !check(b"pwrite not coherent with live MAP_SHARED", patched && &seen_patch == patch) {
        unsafe {
            munmap(cmap as *mut c_void, 3 * PAGE);
            close(cfd);
        }
        return false;
    }
    // SAFETY: `fallocate(PUNCH_HOLE | KEEP_SIZE)` on page 0.
    let punched = unsafe {
        syscall(
            SYS_FALLOCATE,
            c_long::from(cfd),
            c_long::from(FALLOC_FL_PUNCH_HOLE | FALLOC_FL_KEEP_SIZE),
            0 as c_long,
            PAGE as c_long,
        ) == 0
    };
    // SAFETY: `cmap + 16` is inside the 3-page readable mapping.
    let zeroed = unsafe { read_volatile((cmap + 16) as *const u8) == 0 };
    if !check(b"PUNCH_HOLE not coherent with live MAP_SHARED", punched && zeroed) {
        unsafe {
            munmap(cmap as *mut c_void, 3 * PAGE);
            close(cfd);
        }
        return false;
    }
    // Shrink to 1 page: previously cached page 1 must now raise SIGBUS when touched.
    // SAFETY: `cfd` is an open writable descriptor.
    let shrunk = unsafe { ftruncate(cfd, PAGE as c_long) == 0 };
    if !check(b"ftruncate coherent.bin failed", shrunk) {
        unsafe {
            munmap(cmap as *mut c_void, 3 * PAGE);
            close(cfd);
        }
        return false;
    }
    let trunc_bus = expect_sigbus(cmap, PAGE, 0);
    unsafe {
        munmap(cmap as *mut c_void, 3 * PAGE);
        close(cfd);
    }
    if !check(b"touching truncated cached page did not raise SIGBUS", trunc_bus) {
        return false;
    }

    // 2. Partial tail page reads zeros; fresh page past EOF raises SIGBUS.
    // SAFETY: NUL-terminated path with O_CREAT|O_TRUNC|O_RDWR.
    let pfd = unsafe { open(PARTIAL_PATH.as_ptr().cast(), O_RDWR | O_CREAT | O_TRUNC, 0o644) };
    if !check(b"open partial.bin failed", pfd >= 0) {
        return false;
    }
    let head = [0x5a_u8; 100];
    // SAFETY: `head` is valid for 100 bytes.
    let wrote_head = unsafe { pwrite(pfd, head.as_ptr().cast(), head.len(), 0) == 100 };
    let Ok(pmap) = map_file(pfd, 0, 2 * PAGE, PROT_READ, MAP_SHARED) else {
        unsafe { close(pfd) };
        return check(b"mmap partial.bin failed", false);
    };
    // SAFETY: Page 0 covers byte 99 (0x5a) and tail byte 100 (0).
    let tail_ok = wrote_head
        && unsafe {
            read_volatile((pmap + 99) as *const u8) == 0x5a
                && read_volatile((pmap + 100) as *const u8) == 0
        };
    let eof_bus = tail_ok && expect_sigbus(pmap, PAGE, 0);
    unsafe {
        munmap(pmap as *mut c_void, 2 * PAGE);
        close(pfd);
    }
    if !check(b"partial tail page or beyond-EOF SIGBUS failed", tail_ok && eof_bus) {
        return false;
    }

    // 3. MAP_SHARED with advisory hint, MAP_FIXED_NOREPLACE, and MAP_FIXED.
    // SAFETY: Open existing read-only fixture file.
    let lfd = unsafe { open(PATH.as_ptr().cast(), O_RDONLY) };
    if !check(b"reopen large.bin failed", lfd >= 0) {
        return false;
    }
    // Reserve a 2-page PROT_NONE window, free page 0 for FIXED_NOREPLACE, replace page 1 with FIXED.
    // SAFETY: Anonymous PROT_NONE reservation.
    let slot = unsafe {
        mmap(
            ptr::null_mut(),
            2 * PAGE,
            PROT_NONE,
            MAP_PRIVATE | MAP_ANONYMOUS,
            -1,
            0,
        )
    } as usize;
    if !check(b"reserve slot failed", slot != MAP_FAILED) {
        unsafe { close(lfd) };
        return false;
    }
    // SAFETY: Unmaps page 0 of our reservation.
    unsafe { munmap(slot as *mut c_void, PAGE) };
    // SAFETY: MAP_SHARED | MAP_FIXED_NOREPLACE into freed `slot`.
    let fixed_nr = unsafe {
        mmap(
            slot as *mut c_void,
            PAGE,
            PROT_READ,
            MAP_SHARED | MAP_FIXED_NOREPLACE,
            lfd,
            0,
        )
    } as usize;
    // SAFETY: MAP_SHARED | MAP_FIXED replacing `slot + PAGE`.
    let fixed_rep = unsafe {
        mmap(
            (slot + PAGE) as *mut c_void,
            PAGE,
            PROT_READ,
            MAP_SHARED | MAP_FIXED,
            lfd,
            PAGE as c_long,
        )
    } as usize;
    // SAFETY: MAP_SHARED with an advisory hint.
    let hinted = unsafe {
        mmap(
            (slot + 4 * PAGE) as *mut c_void,
            PAGE,
            PROT_READ,
            MAP_SHARED,
            lfd,
            (2 * PAGE) as c_long,
        )
    } as usize;
    let fixed_ok = fixed_nr == slot
        && fixed_rep == slot + PAGE
        && hinted != MAP_FAILED
        && verify(fixed_nr, 0, PAGE)
        && verify(fixed_rep, PAGE as u64, PAGE)
        && verify(hinted, (2 * PAGE) as u64, PAGE);
    unsafe {
        if fixed_nr != MAP_FAILED {
            munmap(fixed_nr as *mut c_void, PAGE);
        }
        if fixed_rep != MAP_FAILED {
            munmap(fixed_rep as *mut c_void, PAGE);
        }
        if hinted != MAP_FAILED {
            munmap(hinted as *mut c_void, PAGE);
        }
        close(lfd);
    }
    if !check(b"MAP_SHARED hint / MAP_FIXED / MAP_FIXED_NOREPLACE failed", fixed_ok) {
        return false;
    }

    // 4. Inode reuse on ext4 must not serve stale cached pages (#465).
    // SAFETY: Create, map, unlink, and recreate files on ext4.
    let rfd_a = unsafe { open(REUSE_A_PATH.as_ptr().cast(), O_RDWR | O_CREAT | O_TRUNC, 0o644) };
    if !check(b"open reuse_a.bin failed", rfd_a >= 0) {
        return false;
    }
    let fill_a = [0x11_u8; PAGE];
    let fill_b = [0x22_u8; PAGE];
    let wrote_a = unsafe { pwrite(rfd_a, fill_a.as_ptr().cast(), PAGE, 0) == PAGE as isize };
    let Ok(map_a) = map_file(rfd_a, 0, PAGE, PROT_READ, MAP_SHARED) else {
        unsafe { close(rfd_a) };
        return check(b"mmap reuse_a.bin failed", false);
    };
    let read_a = wrote_a && unsafe { read_volatile(map_a as *const u8) == 0x11 };
    unsafe {
        unlink(REUSE_A_PATH.as_ptr().cast());
        close(rfd_a);
        munmap(map_a as *mut c_void, PAGE);
    }
    let rfd_b = unsafe { open(REUSE_B_PATH.as_ptr().cast(), O_RDWR | O_CREAT | O_TRUNC, 0o644) };
    if !check(b"open reuse_b.bin failed", read_a && rfd_b >= 0) {
        return false;
    }
    let wrote_b = unsafe { pwrite(rfd_b, fill_b.as_ptr().cast(), PAGE, 0) == PAGE as isize };
    let Ok(map_b) = map_file(rfd_b, 0, PAGE, PROT_READ, MAP_SHARED) else {
        unsafe { close(rfd_b) };
        return check(b"mmap reuse_b.bin failed", false);
    };
    let read_b = wrote_b && unsafe { read_volatile(map_b as *const u8) == 0x22 };
    unsafe {
        munmap(map_b as *mut c_void, PAGE);
        close(rfd_b);
        unlink(REUSE_B_PATH.as_ptr().cast());
    }
    check(b"reused inode served stale cached page", read_b)
}

/// Forks a child that confirms `base + ok_offset` is readable (sending a pipe checkpoint) and then
/// reads `base + fault_offset`, verifying the child dies by `SIGBUS`.
fn expect_sigbus(base: usize, fault_offset: usize, ok_offset: usize) -> bool {
    let mut fds = [-1 as c_int; 2];
    // SAFETY: `fds` is a writable 2-element array for pipe(2).
    if unsafe { pipe(fds.as_mut_ptr()) } != 0 {
        return false;
    }
    // SAFETY: Child executes a bounded read and faults with SIGBUS.
    let pid = unsafe { fork() };
    if pid == 0 {
        // SAFETY: Close unused read end in child.
        unsafe { close(fds[0]) };
        // SAFETY: `base + ok_offset` is inside the valid first page of the mapping.
        let _ = unsafe { read_volatile((base + ok_offset) as *const u8) };
        let sent = signal(fds[1], b'B');
        // SAFETY: Close write end before deliberate SIGBUS read.
        unsafe { close(fds[1]) };
        if !sent {
            unsafe { _exit(20) };
        }
        // SAFETY: Deliberate read past EOF to trigger SIGBUS.
        let _ = unsafe { read_volatile((base + fault_offset) as *const u8) };
        unsafe { _exit(21) };
    }
    // SAFETY: Close unused write end in parent.
    unsafe { close(fds[1]) };
    if pid < 0 {
        unsafe { close(fds[0]) };
        return false;
    }
    let got = wait_for(fds[0]);
    unsafe { close(fds[0]) };
    let mut status: c_int = -1;
    // SAFETY: waitpid writes child exit status into `status`.
    let waited = unsafe { waitpid(pid, &raw mut status, 0) };
    waited == pid && got == Some(b'B') && (status & 0x7f) == SIGBUS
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
