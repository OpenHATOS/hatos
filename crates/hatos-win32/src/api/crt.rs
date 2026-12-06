#![allow(unsafe_code)]

use std::io::Write;
use std::sync::Mutex;

use crate::runtime::{read_cstr, rt};

static ERRNO_VAL: Mutex<i32> = Mutex::new(0);

extern "win64" fn crt_malloc(size: usize) -> *mut u8 {
    let mut buf = vec![0u8; size.max(1)];
    let ptr = buf.as_mut_ptr();
    rt().heaps
        .lock()
        .expect("heaps lock")
        .insert(ptr as u64, buf);
    ptr
}

extern "win64" fn crt_calloc(nmemb: usize, size: usize) -> *mut u8 {
    let total = nmemb.saturating_mul(size);
    crt_malloc(total)
}

extern "win64" fn crt_realloc(ptr: *mut u8, size: usize) -> *mut u8 {
    if ptr.is_null() {
        return crt_malloc(size);
    }
    if size == 0 {
        crt_free(ptr);
        return core::ptr::null_mut();
    }
    let mut heaps = rt().heaps.lock().expect("heaps lock");
    let mut new_buf = vec![0u8; size];
    if let Some(old) = heaps.remove(&(ptr as u64)) {
        let copy_len = old.len().min(size);
        new_buf[..copy_len].copy_from_slice(&old[..copy_len]);
    }
    let new_ptr = new_buf.as_mut_ptr();
    heaps.insert(new_ptr as u64, new_buf);
    new_ptr
}

extern "win64" fn crt_free(ptr: *mut u8) {
    if !ptr.is_null() {
        rt().heaps.lock().expect("heaps lock").remove(&(ptr as u64));
    }
}

extern "win64" fn crt_memcpy(dst: *mut u8, src: *const u8, n: usize) -> *mut u8 {
    if !dst.is_null() && !src.is_null() && n > 0 {
        // SAFETY: Caller guarantees non-overlapping `n` bytes at `dst` and `src`.
        unsafe {
            core::ptr::copy_nonoverlapping(src, dst, n);
        }
    }
    dst
}

extern "win64" fn crt_memmove(dst: *mut u8, src: *const u8, n: usize) -> *mut u8 {
    if !dst.is_null() && !src.is_null() && n > 0 {
        // SAFETY: Caller guarantees valid `n` bytes at `dst` and `src`.
        unsafe {
            core::ptr::copy(src, dst, n);
        }
    }
    dst
}

extern "win64" fn crt_memset(dst: *mut u8, c: i32, n: usize) -> *mut u8 {
    if !dst.is_null() && n > 0 {
        // SAFETY: Caller guarantees writable `n` bytes at `dst`.
        unsafe {
            core::ptr::write_bytes(dst, c as u8, n);
        }
    }
    dst
}

extern "win64" fn crt_strlen(s: *const u8) -> usize {
    if s.is_null() {
        return 0;
    }
    let mut i = 0usize;
    // SAFETY: Caller passes NUL-terminated C string.
    unsafe {
        while *s.add(i) != 0 {
            i += 1;
        }
    }
    i
}

extern "win64" fn crt_strcmp(a: *const u8, b: *const u8) -> i32 {
    // SAFETY: Caller passes NUL-terminated C strings.
    unsafe {
        let sa = read_cstr(a);
        let sb = read_cstr(b);
        match sa.cmp(&sb) {
            core::cmp::Ordering::Less => -1,
            core::cmp::Ordering::Equal => 0,
            core::cmp::Ordering::Greater => 1,
        }
    }
}

extern "win64" fn crt_puts(s: *const u8) -> i32 {
    // SAFETY: Caller passes NUL-terminated C string.
    let text = unsafe { read_cstr(s) };
    let mut out = std::io::stdout().lock();
    let _ = out.write_all(text.as_bytes());
    let _ = out.write_all(b"\n");
    let _ = out.flush();
    0
}

extern "win64" fn crt_exit(code: i32) -> ! {
    std::process::exit(code)
}

extern "win64" fn crt_abort() -> ! {
    std::process::abort()
}

extern "win64" fn crt_initterm(begin: *const u64, end: *const u64) {
    if begin.is_null() || end.is_null() {
        return;
    }
    let mut p = begin;
    while p < end {
        // SAFETY: `begin..end` is a table of `extern "win64" fn()` pointers in `.CRT$X*`.
        let fn_addr = unsafe { p.read_unaligned() };
        if fn_addr != 0 {
            // SAFETY: Non-null initializer pointer from CRT table.
            unsafe {
                let f: extern "win64" fn() = core::mem::transmute(fn_addr as usize);
                f();
            }
        }
        // SAFETY: Advance to next pointer in table.
        p = unsafe { p.add(1) };
    }
}

extern "win64" fn crt_initterm_e(begin: *const u64, end: *const u64) -> i32 {
    if begin.is_null() || end.is_null() {
        return 0;
    }
    let mut p = begin;
    while p < end {
        // SAFETY: `begin..end` is a table of `extern "win64" fn() -> i32` pointers.
        let fn_addr = unsafe { p.read_unaligned() };
        if fn_addr != 0 {
            // SAFETY: Non-null initializer pointer.
            let rc = unsafe {
                let f: extern "win64" fn() -> i32 = core::mem::transmute(fn_addr as usize);
                f()
            };
            if rc != 0 {
                return rc;
            }
        }
        // SAFETY: Advance to next pointer in table.
        p = unsafe { p.add(1) };
    }
    0
}

extern "win64" fn crt_errno() -> *mut i32 {
    let mut guard = ERRNO_VAL.lock().expect("errno lock");
    &raw mut *guard
}

extern "win64" fn crt_p_argc() -> *mut i32 {
    static ARGC: Mutex<i32> = Mutex::new(0);
    let mut g = ARGC.lock().expect("argc lock");
    *g = i32::try_from(rt().argv_storage.lock().expect("argv").len()).unwrap_or(0);
    &raw mut *g
}

extern "win64" fn crt_p_argv() -> *mut *mut *mut u8 {
    static ARGV_PTR: Mutex<usize> = Mutex::new(0);
    let mut ptrs = rt().argv_ptrs.lock().expect("argv_ptrs");
    let mut g = ARGV_PTR.lock().expect("argv_ptr");
    *g = ptrs.as_mut_ptr() as usize;
    (&raw mut *g).cast()
}

extern "win64" fn crt_set_app_type(_t: i32) {}

extern "win64" fn crt_configure_narrow_argv(_mode: i32) -> i32 {
    0
}

extern "win64" fn crt_initialize_narrow_environment() -> i32 {
    0
}

/// Resolve a CRT (`msvcrt`, `ucrtbase`, `api-ms-win-crt-*`) export by name.
#[must_use]
pub fn resolve(name: &str) -> Option<u64> {
    let addr = match name {
        "malloc" => crt_malloc as *const () as u64,
        "calloc" => crt_calloc as *const () as u64,
        "realloc" => crt_realloc as *const () as u64,
        "free" => crt_free as *const () as u64,
        "memcpy" => crt_memcpy as *const () as u64,
        "memmove" => crt_memmove as *const () as u64,
        "memset" => crt_memset as *const () as u64,
        "strlen" => crt_strlen as *const () as u64,
        "strcmp" => crt_strcmp as *const () as u64,
        "puts" => crt_puts as *const () as u64,
        "exit" | "_exit" | "_Exit" => crt_exit as *const () as u64,
        "abort" => crt_abort as *const () as u64,
        "_initterm" => crt_initterm as *const () as u64,
        "_initterm_e" => crt_initterm_e as *const () as u64,
        "_errno" => crt_errno as *const () as u64,
        "__p___argc" => crt_p_argc as *const () as u64,
        "__p___argv" => crt_p_argv as *const () as u64,
        "_set_app_type" => crt_set_app_type as *const () as u64,
        "_configure_narrow_argv" => crt_configure_narrow_argv as *const () as u64,
        "_initialize_narrow_environment" => crt_initialize_narrow_environment as *const () as u64,
        _ => return None,
    };
    Some(addr)
}

pub const EXPORTS: &[&str] = &[
    "_Exit",
    "__p___argc",
    "__p___argv",
    "_configure_narrow_argv",
    "_errno",
    "_exit",
    "_initialize_narrow_environment",
    "_initterm",
    "_initterm_e",
    "_set_app_type",
    "abort",
    "calloc",
    "exit",
    "free",
    "malloc",
    "memcpy",
    "memmove",
    "memset",
    "puts",
    "strcmp",
    "strlen",
];
