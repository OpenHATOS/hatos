#![allow(unsafe_code)]

use crate::runtime::rt;
use crate::seh::{ExceptionRecord, WinContext, lookup_function_entry, rtl_unwind, rtl_unwind_ex};
use hatos_winsrv::Request;

extern "win64" fn rtl_lookup_function_entry(
    control_pc: u64,
    image_base: *mut u64,
    _history_table: u64,
) -> u64 {
    if let Some((base, _sz, rf)) = lookup_function_entry(control_pc) {
        if !image_base.is_null() {
            // SAFETY: Caller passed a valid out pointer for `ImageBase`.
            unsafe {
                *image_base = base;
            }
        }
        // Note: returns a synthetic pointer only if needed; most callers check non-null.
        let _ = rf;
        base
    } else {
        0
    }
}

extern "win64" fn rtl_add_function_table(
    function_table: u64,
    entry_count: u32,
    base_address: u64,
) -> u8 {
    let _ = (function_table, entry_count, base_address);
    1
}

extern "win64" fn rtl_capture_context(ctx: *mut WinContext) {
    if ctx.is_null() {
        return;
    }
    #[cfg(target_arch = "x86_64")]
    // SAFETY: Caller passed a valid `WinContext` buffer.
    unsafe {
        crate::seh::capture_context(&mut *ctx);
    }
}

extern "win64" fn rtl_raise_exception(rec: *mut ExceptionRecord) {
    if rec.is_null() {
        std::process::abort();
    }
    let mut ctx = WinContext::default();
    #[cfg(target_arch = "x86_64")]
    // SAFETY: Captures caller context for exception dispatch.
    unsafe {
        crate::seh::capture_context(&mut ctx);
    }
    // SAFETY: `rec` is non-null from caller.
    let rec_ref = unsafe { &mut *rec };
    if crate::seh::dispatch_exception(rec_ref, &mut ctx) {
        // SAFETY: Resumes modified context if handler returned ExceptionContinueExecution.
        unsafe { crate::seh::restore_context_and_jump(&ctx) }
    }
    std::process::exit(rec_ref.exception_code as i32);
}

extern "win64" fn nt_close(handle: u64) -> i32 {
    if handle >= 0x1000_0000 {
        let mut files = rt().files.lock().expect("files lock");
        if files.remove(&handle).is_some() {
            return 0;
        }
    }
    let _ = rt().winsrv.call(Request::CloseHandle { handle });
    0
}

extern "win64" fn nt_query_system_information(
    _info_class: u32,
    _buf: *mut u8,
    _len: u32,
    ret_len: *mut u32,
) -> i32 {
    if !ret_len.is_null() {
        // SAFETY: Caller-provided out pointer.
        unsafe {
            *ret_len = 0;
        }
    }
    0
}

extern "win64" fn rtl_get_version(ver_info: *mut u32) -> i32 {
    if !ver_info.is_null() {
        // SAFETY: `OSVERSIONINFOW` starts with dwOSVersionInfoSize, Major, Minor, Build, PlatformId.
        unsafe {
            *ver_info.add(1) = 10;
            *ver_info.add(2) = 0;
            *ver_info.add(3) = 19045;
            *ver_info.add(4) = 2;
        }
    }
    0
}

extern "win64" fn rtl_allocate_heap(_heap: u64, flags: u32, size: usize) -> *mut u8 {
    let alloc_sz = size.max(1);
    let mut buf = vec![0u8; alloc_sz];
    if (flags & 0x08) == 0 {
        // Still zero-initialized for determinism.
    }
    let ptr = buf.as_mut_ptr();
    rt().heaps
        .lock()
        .expect("heaps lock")
        .insert(ptr as u64, buf);
    ptr
}

extern "win64" fn rtl_free_heap(_heap: u64, _flags: u32, ptr: *mut u8) -> u8 {
    if !ptr.is_null() {
        rt().heaps.lock().expect("heaps lock").remove(&(ptr as u64));
    }
    1
}

/// Resolve an `ntdll.dll` export by name.
#[must_use]
pub fn resolve(name: &str) -> Option<u64> {
    let addr = match name {
        "RtlUnwind" => rtl_unwind as *const () as u64,
        "RtlUnwindEx" => rtl_unwind_ex as *const () as u64,
        "RtlRaiseException" => rtl_raise_exception as *const () as u64,
        "RtlCaptureContext" => rtl_capture_context as *const () as u64,
        "RtlLookupFunctionEntry" => rtl_lookup_function_entry as *const () as u64,
        "RtlAddFunctionTable" => rtl_add_function_table as *const () as u64,
        "NtClose" | "ZwClose" => nt_close as *const () as u64,
        "NtQuerySystemInformation" => nt_query_system_information as *const () as u64,
        "RtlGetVersion" => rtl_get_version as *const () as u64,
        "RtlAllocateHeap" => rtl_allocate_heap as *const () as u64,
        "RtlFreeHeap" => rtl_free_heap as *const () as u64,
        "__C_specific_handler" => crate::seh::c_specific_handler as *const () as u64,
        _ => return None,
    };
    Some(addr)
}

/// List of all exported `ntdll.dll` symbol names (for synthetic PE header).
pub const EXPORTS: &[&str] = &[
    "NtClose",
    "NtQuerySystemInformation",
    "RtlAddFunctionTable",
    "RtlAllocateHeap",
    "RtlCaptureContext",
    "RtlFreeHeap",
    "RtlGetVersion",
    "RtlLookupFunctionEntry",
    "RtlRaiseException",
    "RtlUnwind",
    "RtlUnwindEx",
    "ZwClose",
    "__C_specific_handler",
];
