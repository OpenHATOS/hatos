//! Static musl /init for the x86-64 UEFI smoke of contract K24
//! (specs/001-firefox-on-hatos/contracts/kernel-abi.md; ADR 0008).
//!
//! `scripts/smoke-x86-rust-uefi.py` runs this with `HATOS_X86_SMOKE_CONTRACT=k24`. The harness puts
//! four helper programs in the initramfs (`tests/x86-k24-interp-helpers.rs`) and lays out the
//! directories below. A program asks the kernel for its `PT_INTERP`, and the loader beside it or in
//! the sibling `lib` directory is used when the absolute path does not exist. Each case forks and
//! execs one program, then waits for it. The child reports `errno` when `execve` returns, so each
//! case has an expected status:
//!
//! | Case | Program | Loader that exists | Expected status | Why |
//! |---|---|---|---|---|
//! | A | `/k24/a/prog` | `/k24/a/ld-k24.so.1` beside it | 0 | beside the program; `/proc/self/exe` is the program |
//! | B | `/k24/b/bin/prog` | `/k24/b/lib/ld-k24.so.1` | 0 | the sibling `lib` directory |
//! | C | `/k24/c/prog-abs` | `/k24/abs/ld-k24.so.1` (poison) and `/k24/c/ld-k24.so.1` (good) | 42 | the absolute path exists, so it wins |
//! | D | `/k24/d/prog` | none | 2 (`ENOENT`) | missing everywhere |
//! | E | `/k24/e/prog` | a symbolic link beside it | 2 (`ENOENT`) | a final symbolic link is not followed |
//! | F | `/k24/f/x/y/prog` | `/k24/f/lib/ld-k24.so.1`, two levels up | 2 (`ENOENT`) | the search goes up one level only |
//!
//! A program exits 0 only when `/proc/self/exe` reads the path it was given as its argument.
//! The loader exits 42 without running the program, so 42 means the absolute path was used.
//!
//! Linux refuses case A, B and E with `ENOENT`, because it has no fallback. That difference is
//! deliberate and is recorded in ADR 0008 and in K24.

#![no_std]
#![no_main]

use core::{
    ffi::{c_char, c_int, c_long},
    panic::PanicInfo,
};

#[link(name = "c")]
unsafe extern "C" {
    fn syscall(number: c_long, ...) -> c_long;
    fn execve(path: *const c_char, argv: *const *const c_char, envp: *const *const c_char) -> c_int;
    fn waitpid(pid: c_int, status: *mut c_int, options: c_int) -> c_int;
    fn write(fd: c_int, data: *const u8, length: usize) -> isize;
    fn __errno_location() -> *mut c_int;
    fn _exit(status: c_int) -> !;
    fn mount(
        source: *const c_char,
        target: *const c_char,
        kind: *const c_char,
        flags: c_long,
        data: *const u8,
    ) -> c_int;
}

const SYS_FORK: c_long = 57;
const ZERO: c_long = 0;
const ENOENT: c_int = 2;

/// One case: the program to exec, its argument (the path it must see in `/proc/self/exe`, which is
/// passed as argv[1]), and the status that the child must exit with.
struct Case {
    name: &'static [u8],
    program: &'static [u8],
    expected: &'static [u8],
    status: c_int,
}

const CASES: [Case; 6] = [
    Case {
        name: b"A: beside the program",
        program: b"/k24/a/prog\0",
        expected: b"/k24/a/prog\0",
        status: 0,
    },
    Case {
        name: b"B: sibling lib directory",
        program: b"/k24/b/bin/prog\0",
        expected: b"/k24/b/bin/prog\0",
        status: 0,
    },
    Case {
        name: b"C: absolute path wins",
        program: b"/k24/c/prog-abs\0",
        expected: b"/k24/c/prog-abs\0",
        status: 42,
    },
    Case {
        name: b"D: missing everywhere",
        program: b"/k24/d/prog\0",
        expected: b"/k24/d/prog\0",
        status: ENOENT,
    },
    Case {
        name: b"E: symbolic link not followed",
        program: b"/k24/e/prog\0",
        expected: b"/k24/e/prog\0",
        status: ENOENT,
    },
    Case {
        name: b"F: two levels up is not searched",
        program: b"/k24/f/x/y/prog\0",
        expected: b"/k24/f/x/y/prog\0",
        status: ENOENT,
    },
];

fn say(message: &[u8]) {
    // SAFETY: The buffer is readable for its whole length, and fd 1 is the console.
    unsafe { write(1, message.as_ptr(), message.len()) };
}

fn errno() -> c_int {
    // SAFETY: musl returns a pointer to this thread's errno, which is always valid.
    unsafe { *__errno_location() }
}

/// Mounts procfs on the empty `/proc` of the initramfs. The kernel does not mount it before
/// `/init` runs, and the helper programs read `/proc/self/exe`.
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

/// Forks, execs `case.program` with `case.expected` as its argument, and returns the child's exit
/// status, or `-1` when the child ended some other way. A failed `execve` makes the child exit with
/// its `errno`.
fn run_case(case: &Case) -> c_int {
    let argv: [*const c_char; 3] = [
        case.program.as_ptr().cast(),
        case.expected.as_ptr().cast(),
        core::ptr::null(),
    ];
    let envp: [*const c_char; 1] = [core::ptr::null()];
    // SAFETY: fork takes no pointers. The child only calls execve and _exit, and the parent only
    // calls waitpid, so the child never returns into this function.
    let pid = unsafe { syscall(SYS_FORK, ZERO, ZERO, ZERO, ZERO, ZERO, ZERO) } as c_int;
    if pid == 0 {
        // SAFETY: Each pointer refers to a NUL-terminated string or a NULL-terminated array that
        // lives in this frame until execve returns.
        unsafe { execve(argv[0], argv.as_ptr(), envp.as_ptr()) };
        // SAFETY: _exit ends this child without running any more of the fixture.
        unsafe { _exit(errno()) }
    }
    if pid < 0 {
        return -1;
    }
    let mut status: c_int = 0;
    // SAFETY: status is writable, and waitpid writes one int to it.
    let reaped = unsafe { waitpid(pid, &raw mut status, 0) };
    if reaped != pid || status & 0x7f != 0 {
        return -1;
    }
    (status >> 8) & 0xff
}

fn check(failures: &mut u32, case: &Case) {
    let status = run_case(case);
    if status == case.status {
        return;
    }
    say(b"HATOS K24 interp fallback: FAIL case ");
    say(case.name);
    say(b" status=");
    say_number(status);
    say(b" expected=");
    say_number(case.status);
    say(b"\n");
    *failures += 1;
}

/// Writes a small signed number in decimal.
fn say_number(value: c_int) {
    let mut digits = [0_u8; 12];
    let mut length = 0;
    let mut rest = value.unsigned_abs();
    loop {
        digits[length] = b'0' + (rest % 10) as u8;
        length += 1;
        rest /= 10;
        if rest == 0 {
            break;
        }
    }
    if value < 0 {
        say(b"-");
    }
    while length > 0 {
        length -= 1;
        say(&digits[length..=length]);
    }
}

#[unsafe(no_mangle)]
extern "C" fn main(_argc: c_int, _argv: *const *const c_char, _env: *const *const c_char) -> c_int {
    let mut failures = 0_u32;
    if !mount_proc() {
        say(b"HATOS K24 interp fallback: FAIL mount procfs\n");
        return 1;
    }
    for case in &CASES {
        check(&mut failures, case);
    }
    if failures == 0 {
        say(b"HATOS K24 interp fallback: PASS\n");
        0
    } else {
        say(b"HATOS K24 interp fallback: FAIL\n");
        1
    }
}

#[panic_handler]
fn panic(_: &PanicInfo<'_>) -> ! {
    say(b"HATOS K24 interp fallback: panic\n");
    // SAFETY: Ends the whole fixture after a failed assertion.
    unsafe { _exit(2) }
}
