//! Static musl /init for the x86-64 UEFI smoke of contract K3
//! (specs/001-firefox-on-hatos/contracts/kernel-abi.md).
//!
//! `scripts/smoke-x86-rust-uefi.py` runs this with `HATOS_X86_SMOKE_CONTRACT=k3`. The
//! process reserves three 8 GiB `PROT_NONE` ranges with `MAP_NORESERVE` and checks that
//! they are disjoint. It commits 64 KiB of the first with `mprotect` and keeps its
//! contents, and commits a page inside the second with `MAP_FIXED`. `MAP_FIXED_NOREPLACE`
//! over a committed page must fail with `EEXIST`. A child that writes to an uncommitted
//! reserved page ends with SIGSEGV. Then the process commits the third reservation 16 MiB
//! at a time until `mprotect` fails with `ENOMEM` at its limit. The system must still
//! answer: a new reservation succeeds, `fork` and `waitpid` work, and releasing committed
//! memory lets a commit succeed again. The last commit uses `MAP_FIXED` over the released
//! chunk, because `mprotect` of an unmapped range fails with `ENOMEM` on Linux too.
//!
//! The kernel writes one failure record for the SIGSEGV child. The per-process space
//! (ADR 0005, T047) holds the 8 GiB reservations, so the fixture passes on the x86-64 kernel.
#![no_std]
#![no_main]

use core::{
    ffi::{c_char, c_int, c_void},
    panic::PanicInfo,
    ptr::{self, read_volatile, write_volatile},
};

#[link(name = "c")]
unsafe extern "C" {
    fn mmap(
        address: *mut c_void,
        length: usize,
        protection: c_int,
        flags: c_int,
        fd: c_int,
        offset: i64,
    ) -> *mut c_void;
    fn mprotect(address: *mut c_void, length: usize, protection: c_int) -> c_int;
    fn munmap(address: *mut c_void, length: usize) -> c_int;
    fn fork() -> c_int;
    fn waitpid(pid: c_int, status: *mut c_int, options: c_int) -> c_int;
    fn write(fd: c_int, data: *const u8, length: usize) -> isize;
    fn _exit(status: c_int) -> !;
    fn __errno_location() -> *mut c_int;
}

const PROT_NONE: c_int = 0;
const PROT_READ_WRITE: c_int = 3;
const MAP_PRIVATE_ANONYMOUS_NORESERVE: c_int = 0x4022;
const MAP_FIXED_ANONYMOUS: c_int = 0x32;
const MAP_FIXED_NOREPLACE_ANONYMOUS: c_int = 0x0010_0032;
const MAP_FAILED: usize = usize::MAX;
const EEXIST: c_int = 17;
const ENOMEM: c_int = 12;
const SIGSEGV: c_int = 11;
/// Exit status of a child that fork and waitpid must report back unchanged.
const CHILD_STATUS: c_int = 7;

const KIB: usize = 1 << 10;
const MIB: usize = 1 << 20;
const GIB: usize = 1 << 30;
const RESERVATION: usize = 8 * GIB;
const CHUNK: usize = 16 * MIB;

fn say(message: &[u8]) {
    // SAFETY: The buffer is readable for its whole length, and fd 1 is the console.
    unsafe { write(1, message.as_ptr(), message.len()) };
}

/// Prints `label` when a check fails, and returns the check's result.
fn check(label: &[u8], passed: bool) -> bool {
    if !passed {
        say(b"HATOS K3 failed: ");
        say(label);
        say(b"\n");
    }
    passed
}

fn errno() -> c_int {
    // SAFETY: __errno_location returns this thread's errno cell, which stays valid.
    unsafe { *__errno_location() }
}

/// Reserves 8 GiB without commit charge. Returns `None` when the kernel refuses.
fn reserve() -> Option<usize> {
    // SAFETY: A null hint and an anonymous mapping read no caller memory.
    let address = unsafe {
        mmap(
            ptr::null_mut(),
            RESERVATION,
            PROT_NONE,
            MAP_PRIVATE_ANONYMOUS_NORESERVE,
            -1,
            0,
        )
    } as usize;
    (address != MAP_FAILED).then_some(address)
}

/// Sets the protection of a range of this process's own mappings. Returns the errno on failure.
fn protect(address: usize, length: usize, protection: c_int) -> Result<(), c_int> {
    // SAFETY: The range lies inside this process's reservations. The call reports errors and does not touch the range.
    if unsafe { mprotect(address as *mut c_void, length, protection) } == 0 {
        Ok(())
    } else {
        Err(errno())
    }
}

/// Writes and reads back one byte at each end of a committed range.
fn round_trip(address: usize, length: usize) -> bool {
    let first = address as *mut u8;
    // SAFETY: The caller committed [address, address + length) for reading and writing.
    unsafe {
        write_volatile(first, 0x5a);
        write_volatile(first.add(length - 1), 0xa5);
        read_volatile(first) == 0x5a && read_volatile(first.add(length - 1)) == 0xa5
    }
}

/// A child that writes to an uncommitted reserved page must die with SIGSEGV.
fn reserved_page_faults(address: usize) -> bool {
    // SAFETY: fork has no arguments to validate. The child only writes and never returns.
    let child = unsafe { fork() };
    if child == 0 {
        // SAFETY: Deliberately faults. The page is PROT_NONE, so the write is refused.
        unsafe {
            write_volatile(address as *mut u8, 1);
            _exit(1)
        }
    }
    if child < 0 {
        return false;
    }
    let mut status: c_int = -1;
    // SAFETY: waitpid receives a child pid and writable status storage.
    let waited = unsafe { waitpid(child, &raw mut status, 0) };
    // Death by signal: the low seven bits name the signal, and no exit status is set.
    waited == child && status & 0x7f == SIGSEGV && status >> 8 == 0
}

fn check_address_space() -> bool {
    let reserved = [reserve(), reserve(), reserve()];
    if !check(b"three 8 GiB reservations", reserved.iter().all(Option::is_some)) {
        return false;
    }
    let [first, second, third] = reserved.map(|address| address.unwrap_or(0));
    let mut starts = [first, second, third];
    starts.sort_unstable();
    if !check(
        b"reservations are disjoint",
        starts[1] >= starts[0] + RESERVATION && starts[2] >= starts[1] + RESERVATION,
    ) {
        return false;
    }

    // Commit by mprotect inside the first reservation, and keep the contents.
    if !check(b"mprotect commits a reserved range", protect(first, 64 * KIB, PROT_READ_WRITE).is_ok()) {
        return false;
    }
    if !check(b"committed pages keep their contents", round_trip(first, 64 * KIB)) {
        return false;
    }

    // Commit by MAP_FIXED inside the second reservation.
    let fixed = second + MIB;
    // SAFETY: MAP_FIXED replaces pages inside this process's own reservation.
    let mapped = unsafe {
        mmap(
            fixed as *mut c_void,
            4 * KIB,
            PROT_READ_WRITE,
            MAP_FIXED_ANONYMOUS,
            -1,
            0,
        )
    } as usize;
    if !check(b"MAP_FIXED commits inside a reservation", mapped == fixed) {
        return false;
    }
    if !check(b"MAP_FIXED pages are read and written", round_trip(fixed, 4 * KIB)) {
        return false;
    }

    // MAP_FIXED_NOREPLACE refuses to cover the committed first pages.
    // SAFETY: The hint lies over a mapping that this process owns, and NOREPLACE must refuse it.
    let refused = unsafe {
        mmap(
            first as *mut c_void,
            4 * KIB,
            PROT_READ_WRITE,
            MAP_FIXED_NOREPLACE_ANONYMOUS,
            -1,
            0,
        )
    } as usize;
    if !check(
        b"MAP_FIXED_NOREPLACE over a mapping fails with EEXIST",
        refused == MAP_FAILED && errno() == EEXIST,
    ) {
        return false;
    }

    // A reserved page that was never committed is not accessible.
    if !check(b"write to an uncommitted reservation ends with SIGSEGV", reserved_page_faults(third)) {
        return false;
    }

    // Commit the third reservation 16 MiB at a time until the process limit refuses.
    let mut committed = 0;
    let mut refusal = None;
    for round in 0..RESERVATION / CHUNK {
        match protect(third + round * CHUNK, CHUNK, PROT_READ_WRITE) {
            Ok(()) => committed += CHUNK,
            Err(error) => {
                refusal = Some(error);
                break;
            }
        }
    }
    if !check(
        b"commit stops with ENOMEM at the limit",
        refusal == Some(ENOMEM) && committed > 0,
    ) {
        return false;
    }

    // After ENOMEM the system still answers: a reservation costs no commit charge.
    if !check(b"a reservation succeeds after ENOMEM", reserve().is_some()) {
        return false;
    }
    // fork and waitpid still work, and the child's status comes back intact.
    // SAFETY: The child only exits with a known status.
    let child = unsafe { fork() };
    if child == 0 {
        // SAFETY: Ends this child only.
        unsafe { _exit(CHILD_STATUS) }
    }
    let mut status: c_int = -1;
    // SAFETY: waitpid receives the child pid and writable status storage.
    let waited = unsafe { waitpid(child, &raw mut status, 0) };
    if !check(
        b"fork and waitpid work after ENOMEM",
        child > 0 && waited == child && status == CHILD_STATUS << 8,
    ) {
        return false;
    }

    // Releasing committed memory gives back its charge, so a commit succeeds again. The range
    // is unmapped after munmap, and mprotect of an unmapped range fails with ENOMEM, so the
    // commit is made by MAP_FIXED over the released chunk.
    // SAFETY: The range is the first chunk that this process committed.
    let released = unsafe { munmap(third as *mut c_void, CHUNK) };
    // SAFETY: MAP_FIXED replaces pages inside this process's own reservation.
    let recommitted = unsafe {
        mmap(
            third as *mut c_void,
            CHUNK,
            PROT_READ_WRITE,
            MAP_FIXED_ANONYMOUS,
            -1,
            0,
        )
    } as usize
        == third;
    check(
        b"releasing committed memory lets a commit succeed",
        released == 0 && recommitted,
    )
}

#[unsafe(no_mangle)]
extern "C" fn main(_argc: c_int, _argv: *const *const c_char, _env: *const *const c_char) -> c_int {
    if check_address_space() {
        say(b"HATOS K3 address space: PASS\n");
        0
    } else {
        say(b"HATOS K3 address space: FAIL\n");
        1
    }
}

#[panic_handler]
fn panic(_: &PanicInfo<'_>) -> ! {
    say(b"HATOS K3 address space: FAIL\n");
    // SAFETY: Exiting is the only action left after a panic.
    unsafe { _exit(2) }
}
