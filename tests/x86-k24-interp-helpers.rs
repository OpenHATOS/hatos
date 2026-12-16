//! Helper programs for the K24 fixture (`tests/x86-k24-interp-fallback.rs`; ADR 0008).
//!
//! `scripts/smoke-x86-rust-uefi.py` compiles this file once per role with `--cfg`, and links it
//! with `ld` directly, so that no C runtime is added and the `PT_INTERP` of each program is exact:
//!
//! - `k24_program`: a program. It reads `/proc/self/exe` and exits 0 when the link equals argv[1],
//!   3 when it differs, 4 when the call fails, and 2 when argv[1] is missing.
//! - `k24_loader`: a loader. It finds `AT_ENTRY` in the auxiliary vector and jumps to it with the
//!   stack the kernel built, as a dynamic loader does. A program with this loader runs.
//! - `k24_poison`: a loader that exits 42 without running the program. A run that exits 42 used
//!   this loader.
//!
//! The entry point is `_start` and nothing from libc is used, so every role starts with the
//! kernel's stack (argc at `rsp`).
#![no_std]
#![no_main]

use core::{arch::asm, arch::naked_asm, panic::PanicInfo};

const SYS_EXIT: usize = 60;
#[cfg(k24_program)]
const SYS_READLINK: usize = 89;
#[cfg(k24_program)]
const PATH_BUFFER: usize = 4096;
#[cfg(k24_program)]
const PROC_SELF_EXE: &[u8] = b"/proc/self/exe\0";
#[cfg(k24_loader)]
const AT_ENTRY: usize = 9;

/// Exits the whole process with `status` through the exit system call.
fn exit(status: usize) -> ! {
    // SAFETY: The exit system call does not return. The status is passed in rdi, as the ABI says.
    unsafe { asm!("syscall", in("rax") SYS_EXIT, in("rdi") status, options(noreturn)) }
}

#[panic_handler]
fn panic(_: &PanicInfo<'_>) -> ! {
    exit(101)
}

/// Entry point. The kernel leaves argc at `rsp`, and the stack is aligned here before the call.
///
/// # Safety
/// Only the kernel calls this, as the process entry point, with the stack it built.
#[unsafe(naked)]
#[unsafe(no_mangle)]
unsafe extern "C" fn _start() -> ! {
    naked_asm!("mov rdi, rsp", "and rsp, -16", "call {main}", "ud2", main = sym start_main)
}

/// Compares `/proc/self/exe` with the argument. Used by the program role.
///
/// The buffer is not zeroed, and the comparison reads only the bytes the kernel wrote, so the
/// role links without any C library and has no bounds-check path.
#[cfg(k24_program)]
extern "C" fn start_main(sp: *const usize) -> ! {
    use core::mem::MaybeUninit;
    // SAFETY: sp is the kernel's initial stack, so sp[0] is argc and sp[1..] are argv then NULL.
    let argc = unsafe { *sp };
    if argc < 2 {
        exit(2);
    }
    // SAFETY: argc >= 2, so sp[2] is argv[1], a pointer the kernel wrote before the NULL.
    let expected = unsafe { *sp.add(2) } as *const u8;
    let mut buffer = MaybeUninit::<[u8; PATH_BUFFER]>::uninit();
    let base = buffer.as_mut_ptr().cast::<u8>();
    let read: isize;
    // SAFETY: The path is NUL-terminated, and the buffer is writable for PATH_BUFFER bytes. The
    // kernel writes at most that many bytes and returns the count, or a negative errno.
    unsafe {
        asm!(
            "syscall",
            inlateout("rax") SYS_READLINK as isize => read,
            in("rdi") PROC_SELF_EXE.as_ptr(),
            in("rsi") base,
            in("rdx") PATH_BUFFER,
            lateout("rcx") _,
            lateout("r11") _,
            options(nostack),
        );
    }
    if read < 0 || read as usize > PATH_BUFFER {
        exit(4);
    }
    let read = read as usize;
    let mut index = 0;
    loop {
        // SAFETY: argv[1] is NUL-terminated. The loop stops at its NUL, because a NUL cannot equal
        // a byte of the link, and at index == read it stops before reading past the link.
        let want = unsafe { *expected.add(index) };
        if index == read {
            exit(if want == 0 { 0 } else { 3 });
        }
        // SAFETY: index < read <= PATH_BUFFER, and the kernel wrote the first read bytes.
        let got = unsafe { base.add(index).read() };
        if got != want {
            exit(3);
        }
        index += 1;
    }
}

/// Jumps to the program's entry point with the kernel's stack. Used by the good loader role.
#[cfg(k24_loader)]
extern "C" fn start_main(sp: *const usize) -> ! {
    // SAFETY: sp is the kernel's initial stack: argc, argc pointers, NULL, the environment pointers,
    // NULL, then (key, value) pairs ended by AT_NULL. Each step below moves within that block.
    let entry = unsafe {
        let argc = *sp;
        let mut pointer = sp.add(argc + 1);
        // pointer is the NULL after argv. Skip it and the environment up to its NULL.
        pointer = pointer.add(1);
        while *pointer != 0 {
            pointer = pointer.add(1);
        }
        pointer = pointer.add(1);
        loop {
            let key = *pointer;
            if key == 0 {
                exit(5);
            }
            if key == AT_ENTRY {
                break *pointer.add(1);
            }
            pointer = pointer.add(2);
        }
    };
    // SAFETY: entry is the program's entry point from the auxiliary vector, and sp is the stack the
    // program expects. The jump does not return, and rbp is cleared as the ABI expects at entry.
    unsafe {
        asm!(
            "mov rsp, {stack}",
            "xor ebp, ebp",
            "jmp {entry}",
            stack = in(reg) sp,
            entry = in(reg) entry,
            options(noreturn),
        )
    }
}

/// Exits 42 without running the program. Used by the poison loader role.
#[cfg(k24_poison)]
extern "C" fn start_main(_sp: *const usize) -> ! {
    exit(42)
}
