#![allow(unsafe_code)]

/// Call a PE executable entry point using the Microsoft x64 ABI (`extern "win64"`).
///
/// # Safety
/// `entry_addr` must point to a valid mapped, executable x86-64 PE entry point, and the
/// thread's `GS` base must already point to a valid `TEB`.
#[must_use]
pub unsafe fn call_exe_entry(entry_addr: u64) -> u32 {
    #[cfg(target_arch = "x86_64")]
    {
        // SAFETY: Caller guarantees `entry_addr` is valid executable win64 code.
        unsafe {
            let f: extern "win64" fn() -> u32 = core::mem::transmute(entry_addr as usize);
            f()
        }
    }
    #[cfg(not(target_arch = "x86_64"))]
    {
        let _ = entry_addr;
        0
    }
}

/// Call a PE DLL's `DllMain(hinstDLL, fdwReason, lpvReserved)` using the `win64` ABI.
///
/// # Safety
/// `entry_addr` must point to a valid mapped, executable x86-64 `DllMain`.
#[must_use]
pub unsafe fn call_dll_main(entry_addr: u64, hinst: u64, reason: u32, reserved: u64) -> u32 {
    #[cfg(target_arch = "x86_64")]
    {
        // SAFETY: Caller guarantees `entry_addr` is valid executable win64 DllMain.
        unsafe {
            let f: extern "win64" fn(u64, u32, u64) -> u32 =
                core::mem::transmute(entry_addr as usize);
            f(hinst, reason, reserved)
        }
    }
    #[cfg(not(target_arch = "x86_64"))]
    {
        let _ = (entry_addr, hinst, reason, reserved);
        1
    }
}

/// Call a PE TLS callback `(DllHandle, Reason, Reserved)` using the `win64` ABI.
///
/// # Safety
/// `cb_addr` must point to a valid mapped, executable x86-64 TLS callback.
pub unsafe fn call_tls_callback(cb_addr: u64, hinst: u64, reason: u32, reserved: u64) {
    #[cfg(target_arch = "x86_64")]
    {
        // SAFETY: Caller guarantees `cb_addr` is valid executable win64 TLS callback.
        unsafe {
            let f: extern "win64" fn(u64, u32, u64) = core::mem::transmute(cb_addr as usize);
            f(hinst, reason, reserved);
        }
    }
    #[cfg(not(target_arch = "x86_64"))]
    {
        let _ = (cb_addr, hinst, reason, reserved);
    }
}
