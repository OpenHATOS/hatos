#!/usr/bin/env python3
"""Build reproducible PE64 test fixtures for the HATOS wincompat Wine oracle."""

from __future__ import annotations

import argparse
import json
import os
import shutil
import subprocess
import sys
import tempfile
from pathlib import Path


def find_rust_lld() -> Path:
    res = subprocess.run(
        ["rustc", "--print", "sysroot"],
        capture_output=True,
        text=True,
        check=True,
    )
    sysroot = Path(res.stdout.strip())
    for p in sysroot.rglob("rust-lld"):
        if p.is_file():
            return p
    raise FileNotFoundError(f"rust-lld not found under {sysroot}")


def run(cmd: list[str], cwd: Path | None = None) -> None:
    res = subprocess.run(cmd, cwd=cwd, capture_output=True, text=True, check=False)
    if res.returncode != 0:
        raise RuntimeError(
            f"command failed ({res.returncode}): {' '.join(cmd)}\n"
            f"stdout:\n{res.stdout}\nstderr:\n{res.stderr}"
        )


HELLO_RS = r"""#![no_std]
#![no_main]

use core::arch::asm;

#[link(name = "kernel32", kind = "raw-dylib")]
unsafe extern "system" {
    fn GetStdHandle(nStdHandle: u32) -> usize;
    fn WriteFile(
        hFile: usize,
        lpBuffer: *const u8,
        nNumberOfBytesToWrite: u32,
        lpNumberOfBytesWritten: *mut u32,
        lpOverlapped: usize,
    ) -> i32;
    fn ExitProcess(uExitCode: u32) -> !;
}

#[panic_handler]
fn panic(_: &core::panic::PanicInfo) -> ! {
    unsafe { ExitProcess(99) }
}

fn write_stdout(s: &[u8]) {
    unsafe {
        let h = GetStdHandle((-11i32) as u32);
        let mut written = 0u32;
        WriteFile(h, s.as_ptr(), s.len() as u32, &mut written, 0);
    }
}

fn write_hex(mut v: u64) {
    let mut buf = [b'0'; 16];
    for i in (0..16).rev() {
        let d = (v & 0xF) as u8;
        buf[i] = if d < 10 { b'0' + d } else { b'a' + (d - 10) };
        v >>= 4;
    }
    write_stdout(b"0x");
    write_stdout(&buf);
}

static MSG_A: &[u8] = b"hello from PE64\n";
static MSG_B: &[u8] = b"reloc table ok\n";
static TABLE: [&[u8]; 2] = [MSG_A, MSG_B];

#[unsafe(no_mangle)]
pub extern "C" fn mainCRTStartup() -> ! {
    for msg in TABLE {
        write_stdout(msg);
    }
    let teb_self: u64;
    let peb: u64;
    let mut fp_cw: u16 = 0;
    unsafe {
        asm!("mov {}, gs:[0x30]", out(reg) teb_self);
        asm!("mov {}, gs:[0x60]", out(reg) peb);
        asm!("fnstcw [{}]", in(reg) &mut fp_cw);
    }
    write_stdout(b"teb_nonnull=");
    write_stdout(if teb_self != 0 { b"1" } else { b"0" });
    write_stdout(b" peb_nonnull=");
    write_stdout(if peb != 0 { b"1" } else { b"0" });
    write_stdout(b" x87cw=");
    write_hex(u64::from(fp_cw));
    write_stdout(b"\n");
    unsafe { ExitProcess(7) }
}
"""

IO_SYNC_REG_RS = r"""#![no_std]
#![no_main]

#[link(name = "kernel32", kind = "raw-dylib")]
unsafe extern "system" {
    fn GetStdHandle(nStdHandle: u32) -> usize;
    fn WriteFile(h: usize, buf: *const u8, len: u32, written: *mut u32, ov: usize) -> i32;
    fn ReadFile(h: usize, buf: *mut u8, len: u32, read: *mut u32, ov: usize) -> i32;
    fn CreateFileA(
        name: *const u8,
        access: u32,
        share: u32,
        sec: usize,
        disp: u32,
        flags: u32,
        tmpl: usize,
    ) -> usize;
    fn CloseHandle(h: usize) -> i32;
    fn GetProcessHeap() -> usize;
    fn HeapAlloc(heap: usize, flags: u32, size: usize) -> *mut u8;
    fn HeapFree(heap: usize, flags: u32, ptr: *mut u8) -> i32;
    fn TlsAlloc() -> u32;
    fn TlsSetValue(idx: u32, val: usize) -> i32;
    fn TlsGetValue(idx: u32) -> usize;
    fn CreateEventA(sec: usize, manual: i32, init: i32, name: *const u8) -> usize;
    fn SetEvent(h: usize) -> i32;
    fn WaitForSingleObject(h: usize, ms: u32) -> u32;
    fn ExitProcess(code: u32) -> !;
}

#[link(name = "advapi32", kind = "raw-dylib")]
unsafe extern "system" {
    fn RegCreateKeyExA(
        hkey: usize,
        sub: *const u8,
        res: u32,
        cls: *const u8,
        opts: u32,
        sam: u32,
        sec: usize,
        out: *mut usize,
        disp: *mut u32,
    ) -> i32;
    fn RegSetValueExA(
        hkey: usize,
        name: *const u8,
        res: u32,
        ty: u32,
        data: *const u8,
        cb: u32,
    ) -> i32;
    fn RegQueryValueExA(
        hkey: usize,
        name: *const u8,
        res: *mut u32,
        ty: *mut u32,
        data: *mut u8,
        cb: *mut u32,
    ) -> i32;
    fn RegCloseKey(hkey: usize) -> i32;
}

#[panic_handler]
fn panic(_: &core::panic::PanicInfo) -> ! {
    unsafe { ExitProcess(99) }
}

fn out(s: &[u8]) {
    unsafe {
        let h = GetStdHandle((-11i32) as u32);
        let mut w = 0u32;
        WriteFile(h, s.as_ptr(), s.len() as u32, &mut w, 0);
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn mainCRTStartup() -> ! {
    unsafe {
        // 1. Heap + TLS
        let heap = GetProcessHeap();
        let mem = HeapAlloc(heap, 8, 32);
        *mem = 0x41;
        let tls = TlsAlloc();
        TlsSetValue(tls, 0x1234);
        let got_tls = TlsGetValue(tls);
        out(if *mem == 0x41 && got_tls == 0x1234 { b"heap_tls=ok\n" } else { b"heap_tls=fail\n" });
        HeapFree(heap, 0, mem);

        // 2. File I/O in private workdir
        let fname = b"probe.txt\0";
        let fh = CreateFileA(fname.as_ptr(), 0x4000_0000, 0, 0, 2, 0x80, 0);
        let mut w = 0u32;
        WriteFile(fh, b"hatos-io".as_ptr(), 8, &mut w, 0);
        CloseHandle(fh);

        let fh2 = CreateFileA(fname.as_ptr(), 0x8000_0000, 1, 0, 3, 0x80, 0);
        let mut rbuf = [0u8; 8];
        let mut r = 0u32;
        ReadFile(fh2, rbuf.as_mut_ptr(), 8, &mut r, 0);
        CloseHandle(fh2);
        out(if r == 8 && &rbuf == b"hatos-io" { b"file_io=ok\n" } else { b"file_io=fail\n" });

        // 3. Sync Event
        let ev = CreateEventA(0, 0, 0, core::ptr::null());
        let w1 = WaitForSingleObject(ev, 0);
        SetEvent(ev);
        let w2 = WaitForSingleObject(ev, 50);
        CloseHandle(ev);
        out(if w1 == 0x102 && w2 == 0 { b"event=ok\n" } else { b"event=fail\n" });

        // 4. Registry
        let mut rk = 0usize;
        let rc1 = RegCreateKeyExA(
            0x8000_0001,
            b"Software\\HatosProbe\0".as_ptr(),
            0,
            core::ptr::null(),
            0,
            0xF003F,
            0,
            &mut rk,
            core::ptr::null_mut(),
        );
        let val: u32 = 1337;
        let rc2 = RegSetValueExA(rk, b"Val\0".as_ptr(), 0, 4, (&val as *const u32).cast(), 4);
        let mut out_val: u32 = 0;
        let mut cb: u32 = 4;
        let mut ty: u32 = 0;
        let rc3 = RegQueryValueExA(
            rk,
            b"Val\0".as_ptr(),
            core::ptr::null_mut(),
            &mut ty,
            (&mut out_val as *mut u32).cast(),
            &mut cb,
        );
        RegCloseKey(rk);
        out(if rc1 == 0 && rc2 == 0 && rc3 == 0 && out_val == 1337 {
            b"reg=ok\n"
        } else {
            b"reg=fail\n"
        });

        ExitProcess(0)
    }
}
"""

BASE_DLL_RS = r"""#![no_std]

core::arch::global_asm!(
    ".global _fltused",
    "_fltused:",
    "    .long 0",
);

#[link(name = "kernel32", kind = "raw-dylib")]
unsafe extern "system" {
    fn GetTickCount() -> u32;
}

#[panic_handler]
fn panic(_: &core::panic::PanicInfo) -> ! {
    loop {}
}

static mut ATTACH_COUNT: u32 = 0;

#[unsafe(export_name = "DllMainEntry")]
pub extern "system" fn dll_main(_hinst: usize, reason: u32, _reserved: usize) -> i32 {
    if reason == 1 {
        unsafe { ATTACH_COUNT = 10; }
    }
    1
}

#[unsafe(no_mangle)]
pub extern "system" fn base_add(a: i32, b: i32) -> i32 {
    let _ = unsafe { GetTickCount() };
    unsafe { a + b + (ATTACH_COUNT as i32) }
}
"""

TOP_DLL_RS = r"""#![no_std]

core::arch::global_asm!(
    ".global _fltused",
    "_fltused:",
    "    .long 0",
);

#[link(name = "base_dll", kind = "raw-dylib")]
unsafe extern "system" {
    fn base_add(a: i32, b: i32) -> i32;
}

#[panic_handler]
fn panic(_: &core::panic::PanicInfo) -> ! {
    loop {}
}

static mut TOP_STATE: i32 = 0;

#[unsafe(export_name = "DllMainEntry")]
pub extern "system" fn dll_main(_hinst: usize, reason: u32, _reserved: usize) -> i32 {
    if reason == 1 {
        unsafe { TOP_STATE += 5; }
    }
    1
}

#[unsafe(no_mangle)]
pub extern "system" fn top_compute(x: i32) -> i32 {
    unsafe { base_add(x, TOP_STATE) }
}
"""

DLL_HOST_RS = r"""#![no_std]
#![no_main]

#[link(name = "kernel32", kind = "raw-dylib")]
unsafe extern "system" {
    fn GetStdHandle(nStdHandle: u32) -> usize;
    fn WriteFile(h: usize, buf: *const u8, len: u32, written: *mut u32, ov: usize) -> i32;
    fn ExitProcess(code: u32) -> !;
}

#[link(name = "top_dll", kind = "raw-dylib")]
unsafe extern "system" {
    fn top_compute(x: i32) -> i32;
}

#[panic_handler]
fn panic(_: &core::panic::PanicInfo) -> ! {
    unsafe { ExitProcess(99) }
}

#[unsafe(no_mangle)]
pub extern "C" fn mainCRTStartup() -> ! {
    let res = unsafe { top_compute(27) }; // 27 + 5 (top DllMain) + 10 (base DllMain) = 42
    unsafe {
        let h = GetStdHandle((-11i32) as u32);
        let mut w = 0u32;
        if res == 42 {
            WriteFile(h, b"cross_dll=42\n".as_ptr(), 13, &mut w, 0);
            ExitProcess(0);
        } else {
            WriteFile(h, b"cross_dll=fail\n".as_ptr(), 15, &mut w, 0);
            ExitProcess(1);
        }
    }
}
"""

SEH_C = r"""
#include <stdint.h>

__declspec(dllimport) void* __stdcall GetStdHandle(uint32_t nStdHandle);
__declspec(dllimport) int __stdcall WriteFile(void* h, const void* buf, uint32_t len, uint32_t* written, void* ov);
__declspec(dllimport) __declspec(noreturn) void __stdcall ExitProcess(uint32_t code);
__declspec(dllimport) void __stdcall RaiseException(uint32_t code, uint32_t flags, uint32_t nargs, const uint64_t* args);

static void print(const char* s, uint32_t len) {
    uint32_t w = 0;
    WriteFile(GetStdHandle((uint32_t)-11), s, len, &w, 0);
}

static int inner_finally_ran = 0;

__attribute__((noinline))
static void do_null_write(void) {
    volatile int* p = (volatile int*)0;
    *p = 123;
}

__attribute__((noinline))
static int do_div_zero(void) {
    volatile int z = 0;
    return 42 / z;
}

__attribute__((noinline))
static void trigger_fault(void) {
    __try {
        do_null_write();
    } __finally {
        inner_finally_ran = 1;
    }
}

static int filter_av(unsigned long code) {
    return (code == 0xC0000005UL) ? 1 : 0;
}

void mainCRTStartup(void) {
    int caught_av = 0;
    __try {
        trigger_fault();
    } __except (filter_av(_exception_code())) {
        caught_av = 1;
    }

    int caught_raise = 0;
    __try {
        RaiseException(0xE0001234U, 0, 0, 0);
    } __except (_exception_code() == 0xE0001234U ? 1 : 0) {
        caught_raise = 1;
    }

    int caught_div0 = 0;
    __try {
        volatile int q = do_div_zero();
        (void)q;
    } __except (_exception_code() == 0xC0000094UL ? 1 : 0) {
        caught_div0 = 1;
    }

    if (caught_av && inner_finally_ran && caught_raise && caught_div0) {
        print("seh=ok\n", 7);
        ExitProcess(0);
    } else {
        print("seh=fail\n", 9);
        ExitProcess(1);
    }
}
"""


def build_all(out_dir: Path) -> None:
    out_dir.mkdir(parents=True, exist_ok=True)
    lld = find_rust_lld()

    with tempfile.TemporaryDirectory() as tmp_s:
        tmp = Path(tmp_s)
        lld_link = tmp / "lld-link"
        lld_link.symlink_to(lld)

        # 1. hello.exe
        (tmp / "hello.rs").write_text(HELLO_RS, encoding="utf-8")
        run([
            "rustc", "--edition", "2024", "--target", "x86_64-pc-windows-msvc",
            "-C", f"linker={lld_link}",
            "-C", "panic=abort", "-C", "opt-level=s",
            "-C", "link-arg=/NODEFAULTLIB", "-C", "link-arg=/ENTRY:mainCRTStartup",
            "-C", "link-arg=/SUBSYSTEM:CONSOLE",
            "-o", str(out_dir / "hello.exe"), str(tmp / "hello.rs"),
        ])

        # 2. io_sync_reg.exe
        (tmp / "io_sync_reg.rs").write_text(IO_SYNC_REG_RS, encoding="utf-8")
        run([
            "rustc", "--edition", "2024", "--target", "x86_64-pc-windows-msvc",
            "-C", f"linker={lld_link}",
            "-C", "panic=abort", "-C", "opt-level=s",
            "-C", "link-arg=/NODEFAULTLIB", "-C", "link-arg=/ENTRY:mainCRTStartup",
            "-C", "link-arg=/SUBSYSTEM:CONSOLE",
            "-o", str(out_dir / "io_sync_reg.exe"), str(tmp / "io_sync_reg.rs"),
        ])

        # 3. #157 DLL chain: base_dll.dll -> top_dll.dll -> dll_host.exe (with .def export control)
        (tmp / "base_dll.def").write_text("LIBRARY base_dll\nEXPORTS\n    base_add\n", encoding="utf-8")
        (tmp / "base_dll.rs").write_text(BASE_DLL_RS, encoding="utf-8")
        run([
            "rustc", "--edition", "2024", "--crate-type", "cdylib",
            "--target", "x86_64-pc-windows-msvc",
            "-C", f"linker={lld_link}",
            "-C", "panic=abort", "-C", "opt-level=s",
            "-C", "link-arg=/NODEFAULTLIB", "-C", "link-arg=/ENTRY:DllMainEntry",
            "-C", f"link-arg=/DEF:{tmp / 'base_dll.def'}",
            "-C", f"link-arg=/IMPLIB:{tmp / 'base_dll.lib'}",
            "-o", str(out_dir / "base_dll.dll"), str(tmp / "base_dll.rs"),
        ])

        (tmp / "top_dll.def").write_text("LIBRARY top_dll\nEXPORTS\n    top_compute\n", encoding="utf-8")
        (tmp / "top_dll.rs").write_text(TOP_DLL_RS, encoding="utf-8")
        run([
            "rustc", "--edition", "2024", "--crate-type", "cdylib",
            "--target", "x86_64-pc-windows-msvc",
            "-C", f"linker={lld_link}",
            "-C", "panic=abort", "-C", "opt-level=s",
            "-C", "link-arg=/NODEFAULTLIB", "-C", "link-arg=/ENTRY:DllMainEntry",
            "-C", f"link-arg=/DEF:{tmp / 'top_dll.def'}",
            "-C", f"link-arg=/IMPLIB:{tmp / 'top_dll.lib'}",
            "-L", f"native={tmp}",
            "-o", str(out_dir / "top_dll.dll"), str(tmp / "top_dll.rs"),
        ])

        (tmp / "dll_host.rs").write_text(DLL_HOST_RS, encoding="utf-8")
        run([
            "rustc", "--edition", "2024", "--target", "x86_64-pc-windows-msvc",
            "-C", f"linker={lld_link}",
            "-C", "panic=abort", "-C", "opt-level=s",
            "-C", "link-arg=/NODEFAULTLIB", "-C", "link-arg=/ENTRY:mainCRTStartup",
            "-C", "link-arg=/SUBSYSTEM:CONSOLE",
            "-L", f"native={tmp}",
            "-o", str(out_dir / "dll_host.exe"), str(tmp / "dll_host.rs"),
        ])

        # ARM64 DLL artifact for #157 verification
        run([
            "rustc", "--edition", "2024", "--crate-type", "cdylib",
            "--target", "aarch64-pc-windows-msvc",
            "-C", f"linker={lld_link}",
            "-C", "panic=abort", "-C", "opt-level=s",
            "-C", "link-arg=/NODEFAULTLIB", "-C", "link-arg=/ENTRY:DllMainEntry",
            "-C", f"link-arg=/DEF:{tmp / 'base_dll.def'}",
            "-o", str(out_dir / "base_arm64.dll"), str(tmp / "base_dll.rs"),
        ])

        # 4. #156 SEH clang fixture
        clang_bin = "/usr/bin/clang" if Path("/usr/bin/clang").exists() else "clang"
        (tmp / "seh.c").write_text(SEH_C, encoding="utf-8")
        run([
            clang_bin, "-fms-extensions", "--target=x86_64-pc-windows-msvc",
            "-O0", "-c", str(tmp / "seh.c"), "-o", str(tmp / "seh.obj"),
        ])
        # Build minimal kernel32.lib + ntdll.lib import libraries using rustc or lld-link
        # Create a tiny .def for kernel32 & ntdll symbols used by seh.c
        (tmp / "k32_stub.def").write_text(
            "LIBRARY kernel32\nEXPORTS\n    GetStdHandle\n    WriteFile\n    ExitProcess\n    RaiseException\n",
            encoding="utf-8",
        )
        (tmp / "ntdll_stub.def").write_text(
            "LIBRARY ntdll\nEXPORTS\n    __C_specific_handler\n",
            encoding="utf-8",
        )
        run([str(lld), "-flavor", "link", "/DEF:" + str(tmp / "k32_stub.def"), "/MACHINE:X64", "/OUT:" + str(tmp / "k32.lib")])
        run([str(lld), "-flavor", "link", "/DEF:" + str(tmp / "ntdll_stub.def"), "/MACHINE:X64", "/OUT:" + str(tmp / "nt.lib")])
        run([
            str(lld), "-flavor", "link",
            "/NODEFAULTLIB", "/ENTRY:mainCRTStartup", "/SUBSYSTEM:CONSOLE",
            str(tmp / "seh.obj"), str(tmp / "k32.lib"), str(tmp / "nt.lib"),
            f"/OUT:{out_dir / 'seh_clang.exe'}",
        ])

    cases = [
        {"name": "hello", "exe": "hello.exe", "args": []},
        {"name": "io_sync_reg", "exe": "io_sync_reg.exe", "args": []},
        {"name": "dll_host", "exe": "dll_host.exe", "args": []},
        {"name": "seh_clang", "exe": "seh_clang.exe", "args": []},
    ]
    (out_dir.parent / "cases.json").write_text(
        json.dumps(cases, indent=2) + "\n", encoding="utf-8"
    )
    print(f"Built {len(cases)} fixtures into {out_dir}")


def main() -> int:
    parser = argparse.ArgumentParser()
    parser.add_argument("--out", default="build/wincompat-oracle/corpus")
    args = parser.parse_args()
    build_all(Path(args.out))
    return 0


if __name__ == "__main__":
    sys.exit(main())
