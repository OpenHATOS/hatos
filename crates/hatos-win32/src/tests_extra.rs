#![allow(unsafe_code)]

use crate::api::resolve_builtin;
use crate::platform::{LinuxPlatform, MockPlatform, Platform, ProtFlags};
use crate::runtime::init_runtime;
use crate::seh::{WinContext, lookup_function_entry, register_function_table};
use crate::teb::{ProcessEnvBlock, init_fp_env};
use hatos_winsrv::WinSrvClient;

fn ensure_rt() {
    let _ = init_runtime(
        WinSrvClient::in_process(),
        "\"app.exe\" --ok".to_string(),
        vec![("HATOS_VAR".to_string(), "123".to_string())],
        &["app.exe".to_string(), "--ok".to_string()],
    );
}

#[test]
fn linux_platform_and_teb_methods() {
    let plat = LinuxPlatform;
    let addr = plat.mmap(None, 4096, false).expect("mmap 4k");
    plat.mprotect(addr, 4096, ProtFlags::R).expect("mprotect R");
    plat.munmap(addr, 4096).expect("munmap");
    assert!(plat.get_gs_base().is_ok());

    let mock = MockPlatform::new();
    let mut env = ProcessEnvBlock::allocate(&mock, 42, 7, "app.exe", "app.exe", &[]).unwrap();
    env.set_last_error(99);
    assert_eq!(env.last_error(), 99);
    env.set_tls_slot(3, 0xCAFE_BABE);
    assert_eq!(env.tls_slot(3), 0xCAFE_BABE);
    assert_eq!(env.tls_slot(99), 0);
    init_fp_env();
}

#[test]
fn seh_context_and_function_table() {
    #[repr(C)]
    struct StaticRf(u32, u32, u32);
    static RF: StaticRf = StaticRf(0x1000, 0x1040, 0x2000);
    let mut ctx = WinContext::default();
    for reg in 0..16u8 {
        ctx.set_gpr(reg, u64::from(reg) + 100);
        assert_eq!(ctx.gpr(reg), u64::from(reg) + 100);
    }
    assert_eq!(ctx.gpr(99), 0);

    // Register a static RuntimeFunction entry and look it up
    let base = (&raw const RF) as u64 - 0x1000;
    // Actually register_function_table expects pdata at image_base + pdata_rva
    let rva = 0x1000u32;
    register_function_table(base, 0x4000, rva, 12);
    let found = lookup_function_entry(base + 0x1010);
    assert!(found.is_some());
}

#[test]
fn kernel32_file_heap_tls_sync_time_and_strings() {
    ensure_rt();
    // SAFETY: Calling our own win64 thunks with valid stack/heap pointers.
    unsafe {
        let get_pid: extern "win64" fn() -> u32 = core::mem::transmute(
            resolve_builtin("kernel32.dll", "GetCurrentProcessId").unwrap() as usize,
        );
        assert_eq!(get_pid(), std::process::id());

        let get_tid: extern "win64" fn() -> u32 = core::mem::transmute(
            resolve_builtin("kernel32.dll", "GetCurrentThreadId").unwrap() as usize,
        );
        assert_eq!(get_tid(), 1);

        let set_err: extern "win64" fn(u32) =
            core::mem::transmute(resolve_builtin("kernel32.dll", "SetLastError").unwrap() as usize);
        let get_err: extern "win64" fn() -> u32 =
            core::mem::transmute(resolve_builtin("kernel32.dll", "GetLastError").unwrap() as usize);
        set_err(55);
        assert_eq!(get_err(), 55);

        let get_std: extern "win64" fn(u32) -> u64 =
            core::mem::transmute(resolve_builtin("kernel32.dll", "GetStdHandle").unwrap() as usize);
        let get_ft: extern "win64" fn(u64) -> u32 =
            core::mem::transmute(resolve_builtin("kernel32.dll", "GetFileType").unwrap() as usize);
        let get_cm: extern "win64" fn(u64, *mut u32) -> i32 = core::mem::transmute(
            resolve_builtin("kernel32.dll", "GetConsoleMode").unwrap() as usize,
        );
        let h_out = get_std((-11i32) as u32);
        assert_eq!(get_ft(h_out), 2);
        let mut mode = 0u32;
        assert_eq!(get_cm(h_out, &raw mut mode), 1);

        // HeapAlloc / ReAlloc / Size / Free
        let get_heap: extern "win64" fn() -> u64 = core::mem::transmute(
            resolve_builtin("kernel32.dll", "GetProcessHeap").unwrap() as usize,
        );
        let h_alloc: extern "win64" fn(u64, u32, usize) -> *mut u8 =
            core::mem::transmute(resolve_builtin("kernel32.dll", "HeapAlloc").unwrap() as usize);
        let h_realloc: extern "win64" fn(u64, u32, *mut u8, usize) -> *mut u8 =
            core::mem::transmute(resolve_builtin("kernel32.dll", "HeapReAlloc").unwrap() as usize);
        let h_size: extern "win64" fn(u64, u32, *const u8) -> usize =
            core::mem::transmute(resolve_builtin("kernel32.dll", "HeapSize").unwrap() as usize);
        let h_free: extern "win64" fn(u64, u32, *mut u8) -> i32 =
            core::mem::transmute(resolve_builtin("kernel32.dll", "HeapFree").unwrap() as usize);
        let heap = get_heap();
        let p = h_alloc(heap, 8, 16);
        assert_eq!(h_size(heap, 0, p), 16);
        let p2 = h_realloc(heap, 0, p, 32);
        assert_eq!(h_size(heap, 0, p2), 32);
        assert_eq!(h_free(heap, 0, p2), 1);

        // VirtualAlloc / VirtualFree
        let v_alloc: extern "win64" fn(u64, usize, u32, u32) -> u64 =
            core::mem::transmute(resolve_builtin("kernel32.dll", "VirtualAlloc").unwrap() as usize);
        let v_free: extern "win64" fn(u64, usize, u32) -> i32 =
            core::mem::transmute(resolve_builtin("kernel32.dll", "VirtualFree").unwrap() as usize);
        let va = v_alloc(0, 4096, 0x3000, 0x04);
        assert_ne!(va, 0);
        assert_eq!(v_free(va, 4096, 0x8000), 1);

        // File I/O in /tmp
        let tmp_path = format!("/tmp/hatos-win32-test-{}.txt\0", std::process::id());
        let create_a: extern "win64" fn(*const u8, u32, u32, u64, u32, u32, u64) -> u64 =
            core::mem::transmute(resolve_builtin("kernel32.dll", "CreateFileA").unwrap() as usize);
        let write_f: extern "win64" fn(u64, *const u8, u32, *mut u32, u64) -> i32 =
            core::mem::transmute(resolve_builtin("kernel32.dll", "WriteFile").unwrap() as usize);
        let read_f: extern "win64" fn(u64, *mut u8, u32, *mut u32, u64) -> i32 =
            core::mem::transmute(resolve_builtin("kernel32.dll", "ReadFile").unwrap() as usize);
        let seek_ex: extern "win64" fn(u64, i64, *mut i64, u32) -> i32 = core::mem::transmute(
            resolve_builtin("kernel32.dll", "SetFilePointerEx").unwrap() as usize,
        );
        let size_ex: extern "win64" fn(u64, *mut i64) -> i32 = core::mem::transmute(
            resolve_builtin("kernel32.dll", "GetFileSizeEx").unwrap() as usize,
        );
        let flush_f: extern "win64" fn(u64) -> i32 = core::mem::transmute(
            resolve_builtin("kernel32.dll", "FlushFileBuffers").unwrap() as usize,
        );
        let close_h: extern "win64" fn(u64) -> i32 =
            core::mem::transmute(resolve_builtin("kernel32.dll", "CloseHandle").unwrap() as usize);
        let del_a: extern "win64" fn(*const u8) -> i32 =
            core::mem::transmute(resolve_builtin("kernel32.dll", "DeleteFileA").unwrap() as usize);

        let fh = create_a(tmp_path.as_ptr(), 0xC000_0000, 0, 0, 2, 0x80, 0);
        let mut wr = 0u32;
        assert_eq!(write_f(fh, b"abcde".as_ptr(), 5, &raw mut wr, 0), 1);
        assert_eq!(flush_f(fh), 1);
        let mut fsz = 0i64;
        assert_eq!(size_ex(fh, &raw mut fsz), 1);
        assert_eq!(fsz, 5);
        let mut npos = 0i64;
        assert_eq!(seek_ex(fh, 0, &raw mut npos, 0), 1);
        let mut rbuf = [0u8; 5];
        let mut rd = 0u32;
        assert_eq!(read_f(fh, rbuf.as_mut_ptr(), 5, &raw mut rd, 0), 1);
        assert_eq!(&rbuf, b"abcde");
        assert_eq!(close_h(fh), 1);
        assert_eq!(del_a(tmp_path.as_ptr()), 1);

        // Env / Cmdline / CWD / TLS / FLS / Time / Encoding
        let get_env: extern "win64" fn(*const u8, *mut u8, u32) -> u32 = core::mem::transmute(
            resolve_builtin("kernel32.dll", "GetEnvironmentVariableA").unwrap() as usize,
        );
        let mut ebuf = [0u8; 16];
        assert_eq!(
            get_env(c"HATOS_VAR".as_ptr().cast(), ebuf.as_mut_ptr(), 16),
            3
        );
        assert_eq!(&ebuf[..3], b"123");

        let tls_a: extern "win64" fn() -> u32 =
            core::mem::transmute(resolve_builtin("kernel32.dll", "TlsAlloc").unwrap() as usize);
        let tls_s: extern "win64" fn(u32, u64) -> i32 =
            core::mem::transmute(resolve_builtin("kernel32.dll", "TlsSetValue").unwrap() as usize);
        let tls_g: extern "win64" fn(u32) -> u64 =
            core::mem::transmute(resolve_builtin("kernel32.dll", "TlsGetValue").unwrap() as usize);
        let idx = tls_a();
        assert_eq!(tls_s(idx, 777), 1);
        assert_eq!(tls_g(idx), 777);

        let fls_a: extern "win64" fn(u64) -> u32 =
            core::mem::transmute(resolve_builtin("kernel32.dll", "FlsAlloc").unwrap() as usize);
        let fls_s: extern "win64" fn(u32, u64) -> i32 =
            core::mem::transmute(resolve_builtin("kernel32.dll", "FlsSetValue").unwrap() as usize);
        let fls_g: extern "win64" fn(u32) -> u64 =
            core::mem::transmute(resolve_builtin("kernel32.dll", "FlsGetValue").unwrap() as usize);
        let fls_f: extern "win64" fn(u32) -> i32 =
            core::mem::transmute(resolve_builtin("kernel32.dll", "FlsFree").unwrap() as usize);
        let fidx = fls_a(0);
        assert_eq!(fls_s(fidx, 888), 1);
        assert_eq!(fls_g(fidx), 888);
        assert_eq!(fls_f(fidx), 1);

        let mb2wc: extern "win64" fn(u32, u32, *const u8, i32, *mut u16, i32) -> i32 =
            core::mem::transmute(
                resolve_builtin("kernel32.dll", "MultiByteToWideChar").unwrap() as usize,
            );
        let wc2mb: extern "win64" fn(
            u32,
            u32,
            *const u16,
            i32,
            *mut u8,
            i32,
            *const u8,
            *mut i32,
        ) -> i32 = core::mem::transmute(
            resolve_builtin("kernel32.dll", "WideCharToMultiByte").unwrap() as usize,
        );
        let mut wbuf = [0u16; 8];
        let wn = mb2wc(65001, 0, c"hi".as_ptr().cast(), -1, wbuf.as_mut_ptr(), 8);
        assert_eq!(wn, 3);
        let mut mbuf = [0u8; 8];
        let mn = wc2mb(
            65001,
            0,
            wbuf.as_ptr(),
            -1,
            mbuf.as_mut_ptr(),
            8,
            core::ptr::null(),
            core::ptr::null_mut(),
        );
        assert_eq!(mn, 3);

        let mut qpc = 0i64;
        let qpc_fn: extern "win64" fn(*mut i64) -> i32 = core::mem::transmute(
            resolve_builtin("kernel32.dll", "QueryPerformanceCounter").unwrap() as usize,
        );
        let qpf_fn: extern "win64" fn(*mut i64) -> i32 = core::mem::transmute(
            resolve_builtin("kernel32.dll", "QueryPerformanceFrequency").unwrap() as usize,
        );
        let ft_fn: extern "win64" fn(*mut u64) = core::mem::transmute(
            resolve_builtin("kernel32.dll", "GetSystemTimeAsFileTime").unwrap() as usize,
        );
        assert_eq!(qpc_fn(&raw mut qpc), 1);
        let mut qpf = 0i64;
        assert_eq!(qpf_fn(&raw mut qpf), 1);
        assert_eq!(qpf, 1_000_000_000);
        let mut ft = 0u64;
        ft_fn(&raw mut ft);
        assert_ne!(ft, 0);
    }
}

#[test]
fn advapi32_crt_ntdll_and_ws2_thunks() {
    ensure_rt();
    // SAFETY: Calling our own win64 thunks with valid stack/heap pointers.
    unsafe {
        // advapi32
        let reg_create_w: extern "win64" fn(
            u64,
            *const u16,
            u32,
            *const u16,
            u32,
            u32,
            u64,
            *mut u64,
            *mut u32,
        ) -> i32 = core::mem::transmute(
            resolve_builtin("advapi32.dll", "RegCreateKeyExW").unwrap() as usize,
        );
        let reg_set_w: extern "win64" fn(u64, *const u16, u32, u32, *const u8, u32) -> i32 =
            core::mem::transmute(
                resolve_builtin("advapi32.dll", "RegSetValueExW").unwrap() as usize
            );
        let reg_query_w: extern "win64" fn(
            u64,
            *const u16,
            *mut u32,
            *mut u32,
            *mut u8,
            *mut u32,
        ) -> i32 = core::mem::transmute(
            resolve_builtin("advapi32.dll", "RegQueryValueExW").unwrap() as usize,
        );
        let reg_close: extern "win64" fn(u64) -> i32 =
            core::mem::transmute(resolve_builtin("advapi32.dll", "RegCloseKey").unwrap() as usize);
        let rtl_rand: extern "win64" fn(*mut u8, u32) -> u8 = core::mem::transmute(
            resolve_builtin("advapi32.dll", "SystemFunction036").unwrap() as usize,
        );

        let sub: Vec<u16> = "Software\\UnitTest\0".encode_utf16().collect();
        let vname: Vec<u16> = "S\0".encode_utf16().collect();
        let sval: Vec<u16> = "ok\0".encode_utf16().collect();
        let mut hk = 0u64;
        assert_eq!(
            reg_create_w(
                0x8000_0001,
                sub.as_ptr(),
                0,
                core::ptr::null(),
                0,
                0,
                0,
                &raw mut hk,
                core::ptr::null_mut()
            ),
            0
        );
        assert_eq!(
            reg_set_w(
                hk,
                vname.as_ptr(),
                0,
                1,
                sval.as_ptr().cast(),
                (sval.len() * 2) as u32
            ),
            0
        );
        let mut qbuf = [0u8; 16];
        let mut qcb = 16u32;
        let mut qty = 0u32;
        assert_eq!(
            reg_query_w(
                hk,
                vname.as_ptr(),
                core::ptr::null_mut(),
                &raw mut qty,
                qbuf.as_mut_ptr(),
                &raw mut qcb
            ),
            0
        );
        assert_eq!(qty, 1);
        assert_eq!(reg_close(hk), 0);
        let mut rbytes = [0u8; 8];
        assert_eq!(rtl_rand(rbytes.as_mut_ptr(), 8), 1);

        // crt
        let c_malloc: extern "win64" fn(usize) -> *mut u8 =
            core::mem::transmute(resolve_builtin("ucrtbase.dll", "malloc").unwrap() as usize);
        let c_calloc: extern "win64" fn(usize, usize) -> *mut u8 =
            core::mem::transmute(resolve_builtin("ucrtbase.dll", "calloc").unwrap() as usize);
        let c_realloc: extern "win64" fn(*mut u8, usize) -> *mut u8 =
            core::mem::transmute(resolve_builtin("ucrtbase.dll", "realloc").unwrap() as usize);
        let c_free: extern "win64" fn(*mut u8) =
            core::mem::transmute(resolve_builtin("ucrtbase.dll", "free").unwrap() as usize);
        let c_memcpy: extern "win64" fn(*mut u8, *const u8, usize) -> *mut u8 =
            core::mem::transmute(resolve_builtin("ucrtbase.dll", "memcpy").unwrap() as usize);
        let c_memset: extern "win64" fn(*mut u8, i32, usize) -> *mut u8 =
            core::mem::transmute(resolve_builtin("ucrtbase.dll", "memset").unwrap() as usize);
        let c_strlen: extern "win64" fn(*const u8) -> usize =
            core::mem::transmute(resolve_builtin("ucrtbase.dll", "strlen").unwrap() as usize);
        let c_strcmp: extern "win64" fn(*const u8, *const u8) -> i32 =
            core::mem::transmute(resolve_builtin("ucrtbase.dll", "strcmp").unwrap() as usize);

        let m = c_malloc(8);
        c_memset(m, i32::from(b'A'), 4);
        let m2 = c_calloc(2, 4);
        c_memcpy(m2, m, 4);
        let m3 = c_realloc(m2, 16);
        assert_eq!(c_strlen(m3), 4);
        assert_eq!(c_strcmp(m3, c"AAAA".as_ptr().cast()), 0);
        c_free(m);
        c_free(m3);

        // ntdll
        let rtl_ver: extern "win64" fn(*mut u32) -> i32 =
            core::mem::transmute(resolve_builtin("ntdll.dll", "RtlGetVersion").unwrap() as usize);
        let mut ver = [0u32; 8];
        assert_eq!(rtl_ver(ver.as_mut_ptr()), 0);
        assert_eq!(ver[1], 10);

        let nt_alloc: extern "win64" fn(u64, u32, usize) -> *mut u8 =
            core::mem::transmute(resolve_builtin("ntdll.dll", "RtlAllocateHeap").unwrap() as usize);
        let nt_free: extern "win64" fn(u64, u32, *mut u8) -> u8 =
            core::mem::transmute(resolve_builtin("ntdll.dll", "RtlFreeHeap").unwrap() as usize);
        let np = nt_alloc(0, 8, 16);
        assert_eq!(nt_free(0, 0, np), 1);

        // ws2_32
        let wsa_start: extern "win64" fn(u16, *mut u8) -> i32 =
            core::mem::transmute(resolve_builtin("ws2_32.dll", "WSAStartup").unwrap() as usize);
        let wsa_clean: extern "win64" fn() -> i32 =
            core::mem::transmute(resolve_builtin("ws2_32.dll", "WSACleanup").unwrap() as usize);
        let htons_fn: extern "win64" fn(u16) -> u16 =
            core::mem::transmute(resolve_builtin("ws2_32.dll", "htons").unwrap() as usize);
        let htonl_fn: extern "win64" fn(u32) -> u32 =
            core::mem::transmute(resolve_builtin("ws2_32.dll", "htonl").unwrap() as usize);
        let mut wsadata = [0u8; 32];
        assert_eq!(wsa_start(0x0202, wsadata.as_mut_ptr()), 0);
        assert_eq!(htons_fn(0x1234), 0x1234u16.to_be());
        assert_eq!(htonl_fn(0x1234_5678), 0x1234_5678u32.to_be());
        assert_eq!(wsa_clean(), 0);
    }
}

#[test]
fn remaining_win32_thunks_and_loader_and_seh_walk() {
    ensure_rt();
    // SAFETY: Calling our own win64 thunks and loader/SEH helpers with valid buffers.
    unsafe {
        // kernel32 remaining thunks
        let cmd_a: extern "win64" fn() -> *const u8 = core::mem::transmute(
            resolve_builtin("kernel32.dll", "GetCommandLineA").unwrap() as usize,
        );
        let cmd_w: extern "win64" fn() -> *const u16 = core::mem::transmute(
            resolve_builtin("kernel32.dll", "GetCommandLineW").unwrap() as usize,
        );
        assert!(!cmd_a().is_null() && !cmd_w().is_null());

        let env_a: extern "win64" fn() -> *const u8 = core::mem::transmute(
            resolve_builtin("kernel32.dll", "GetEnvironmentStringsA").unwrap() as usize,
        );
        let env_w: extern "win64" fn() -> *const u16 = core::mem::transmute(
            resolve_builtin("kernel32.dll", "GetEnvironmentStringsW").unwrap() as usize,
        );
        let free_env: extern "win64" fn(u64) -> i32 = core::mem::transmute(
            resolve_builtin("kernel32.dll", "FreeEnvironmentStringsA").unwrap() as usize,
        );
        assert_eq!(free_env(env_a() as u64), 1);
        assert_eq!(free_env(env_w() as u64), 1);

        let cwd_fn: extern "win64" fn(u32, *mut u8) -> u32 = core::mem::transmute(
            resolve_builtin("kernel32.dll", "GetCurrentDirectoryA").unwrap() as usize,
        );
        let mut cwd = [0u8; 256];
        assert!(cwd_fn(256, cwd.as_mut_ptr()) > 0);

        let tick32: extern "win64" fn() -> u32 =
            core::mem::transmute(resolve_builtin("kernel32.dll", "GetTickCount").unwrap() as usize);
        let tick64: extern "win64" fn() -> u64 = core::mem::transmute(
            resolve_builtin("kernel32.dll", "GetTickCount64").unwrap() as usize,
        );
        let _ = tick32();
        assert!(tick64() > 0);

        let is_dbg: extern "win64" fn() -> i32 = core::mem::transmute(
            resolve_builtin("kernel32.dll", "IsDebuggerPresent").unwrap() as usize,
        );
        assert_eq!(is_dbg(), 0);

        let set_uhf: extern "win64" fn(u64) -> u64 = core::mem::transmute(
            resolve_builtin("kernel32.dll", "SetUnhandledExceptionFilter").unwrap() as usize,
        );
        let _ = set_uhf(0);

        // Event & Mutex thunks
        let ev_w: extern "win64" fn(u64, i32, i32, *const u16) -> u64 =
            core::mem::transmute(resolve_builtin("kernel32.dll", "CreateEventW").unwrap() as usize);
        let set_ev: extern "win64" fn(u64) -> i32 =
            core::mem::transmute(resolve_builtin("kernel32.dll", "SetEvent").unwrap() as usize);
        let rst_ev: extern "win64" fn(u64) -> i32 =
            core::mem::transmute(resolve_builtin("kernel32.dll", "ResetEvent").unwrap() as usize);
        let mtx_w: extern "win64" fn(u64, i32, *const u16) -> u64 =
            core::mem::transmute(resolve_builtin("kernel32.dll", "CreateMutexW").unwrap() as usize);
        let rel_mtx: extern "win64" fn(u64) -> i32 =
            core::mem::transmute(resolve_builtin("kernel32.dll", "ReleaseMutex").unwrap() as usize);
        let wait_one: extern "win64" fn(u64, u32) -> u32 = core::mem::transmute(
            resolve_builtin("kernel32.dll", "WaitForSingleObject").unwrap() as usize,
        );
        let close_h: extern "win64" fn(u64) -> i32 =
            core::mem::transmute(resolve_builtin("kernel32.dll", "CloseHandle").unwrap() as usize);

        let ev = ev_w(0, 1, 0, core::ptr::null());
        assert_eq!(wait_one(ev, 0), 0x102);
        assert_eq!(set_ev(ev), 1);
        assert_eq!(wait_one(ev, 0), 0);
        assert_eq!(rst_ev(ev), 1);
        assert_eq!(close_h(ev), 1);

        let mtx = mtx_w(0, 1, core::ptr::null());
        assert_eq!(rel_mtx(mtx), 1);
        assert_eq!(close_h(mtx), 1);

        // advapi32 A-variants
        let reg_create_a: extern "win64" fn(
            u64,
            *const u8,
            u32,
            *const u8,
            u32,
            u32,
            u64,
            *mut u64,
            *mut u32,
        ) -> i32 = core::mem::transmute(
            resolve_builtin("advapi32.dll", "RegCreateKeyExA").unwrap() as usize,
        );
        let reg_open_a: extern "win64" fn(u64, *const u8, u32, u32, *mut u64) -> i32 =
            core::mem::transmute(resolve_builtin("advapi32.dll", "RegOpenKeyExA").unwrap() as usize);
        let reg_set_a: extern "win64" fn(u64, *const u8, u32, u32, *const u8, u32) -> i32 =
            core::mem::transmute(
                resolve_builtin("advapi32.dll", "RegSetValueExA").unwrap() as usize
            );
        let reg_query_a: extern "win64" fn(
            u64,
            *const u8,
            *mut u32,
            *mut u32,
            *mut u8,
            *mut u32,
        ) -> i32 = core::mem::transmute(
            resolve_builtin("advapi32.dll", "RegQueryValueExA").unwrap() as usize,
        );
        let reg_close: extern "win64" fn(u64) -> i32 =
            core::mem::transmute(resolve_builtin("advapi32.dll", "RegCloseKey").unwrap() as usize);

        let mut hk = 0u64;
        assert_eq!(
            reg_create_a(
                0x8000_0001,
                c"Software\\A".as_ptr().cast(),
                0,
                core::ptr::null(),
                0,
                0,
                0,
                &raw mut hk,
                core::ptr::null_mut()
            ),
            0
        );
        assert_eq!(
            reg_set_a(
                hk,
                c"D".as_ptr().cast(),
                0,
                4,
                42u32.to_le_bytes().as_ptr(),
                4
            ),
            0
        );
        let mut qd = [0u8; 4];
        let mut qcb = 4u32;
        assert_eq!(
            reg_query_a(
                hk,
                c"D".as_ptr().cast(),
                core::ptr::null_mut(),
                core::ptr::null_mut(),
                qd.as_mut_ptr(),
                &raw mut qcb
            ),
            0
        );
        assert_eq!(u32::from_le_bytes(qd), 42);
        let mut hk2 = 0u64;
        assert_eq!(
            reg_open_a(
                0x8000_0001,
                c"Software\\A".as_ptr().cast(),
                0,
                0,
                &raw mut hk2
            ),
            0
        );
        assert_eq!(reg_close(hk2), 0);
        assert_eq!(reg_close(hk), 0);

        // crt remaining thunks
        let memmove_fn: extern "win64" fn(*mut u8, *const u8, usize) -> *mut u8 =
            core::mem::transmute(resolve_builtin("ucrtbase.dll", "memmove").unwrap() as usize);
        let mut buf = *b"abcdef";
        memmove_fn(buf.as_mut_ptr().add(1), buf.as_ptr(), 4);
        assert_eq!(&buf, b"aabcdf");

        let errno_fn: extern "win64" fn() -> *mut i32 =
            core::mem::transmute(resolve_builtin("ucrtbase.dll", "_errno").unwrap() as usize);
        assert_eq!(*errno_fn(), 0);
        let p_argc: extern "win64" fn() -> *mut i32 =
            core::mem::transmute(resolve_builtin("ucrtbase.dll", "__p___argc").unwrap() as usize);
        let p_argv: extern "win64" fn() -> *mut *mut *mut u8 =
            core::mem::transmute(resolve_builtin("ucrtbase.dll", "__p___argv").unwrap() as usize);
        assert!(*p_argc() >= 1);
        assert!(!(*p_argv()).is_null());

        let initterm: extern "win64" fn(*const u64, *const u64) =
            core::mem::transmute(resolve_builtin("ucrtbase.dll", "_initterm").unwrap() as usize);
        let initterm_e: extern "win64" fn(*const u64, *const u64) -> i32 =
            core::mem::transmute(resolve_builtin("ucrtbase.dll", "_initterm_e").unwrap() as usize);
        let tbl = [0u64, 0u64];
        initterm(tbl.as_ptr(), tbl.as_ptr().add(2));
        assert_eq!(initterm_e(tbl.as_ptr(), tbl.as_ptr().add(2)), 0);

        // ntdll & ws2_32 remaining
        let nt_qsi: extern "win64" fn(u32, *mut u8, u32, *mut u32) -> i32 = core::mem::transmute(
            resolve_builtin("ntdll.dll", "NtQuerySystemInformation").unwrap() as usize,
        );
        let mut rlen = 99u32;
        assert_eq!(nt_qsi(0, core::ptr::null_mut(), 0, &raw mut rlen), 0);
        assert_eq!(rlen, 0);

        let sock_fn: extern "win64" fn(i32, i32, i32) -> u64 =
            core::mem::transmute(resolve_builtin("ws2_32.dll", "socket").unwrap() as usize);
        let close_sock: extern "win64" fn(u64) -> i32 =
            core::mem::transmute(resolve_builtin("ws2_32.dll", "closesocket").unwrap() as usize);
        let s = sock_fn(libc::AF_INET, libc::SOCK_STREAM, 0);
        if s != u64::MAX {
            assert_eq!(close_sock(s), 0);
        }

        // Load a relocated stub PE DLL into LinuxPlatform + test GetModuleHandle/GetProcAddress
        let plat = LinuxPlatform;
        let mut env = ProcessEnvBlock::allocate(&plat, 1, 1, "app.exe", "app.exe", &[]).unwrap();
        let _ = crate::loader::register_builtin_modules(&plat, &mut env);
        let stub = hatos_pe::build_stub_pe("mod_test.dll", 0x1_8000_0000, &["Sym1", "Sym2"]);
        let loaded =
            crate::loader::load_pe_bytes(&plat, &mut env, "mod_test.dll", &stub, &[], true)
                .unwrap();
        assert_eq!(loaded.name, "mod_test.dll");

        let gmha: extern "win64" fn(*const u8) -> u64 = core::mem::transmute(
            resolve_builtin("kernel32.dll", "GetModuleHandleA").unwrap() as usize,
        );
        let gpa: extern "win64" fn(u64, *const u8) -> u64 = core::mem::transmute(
            resolve_builtin("kernel32.dll", "GetProcAddress").unwrap() as usize,
        );
        let h_k32 = gmha(c"kernel32.dll".as_ptr().cast());
        assert_ne!(h_k32, 0);
        assert_ne!(gpa(h_k32, c"ExitProcess".as_ptr().cast()), 0);
    }
}

#[test]
fn seh_virtual_unwind_and_c_specific_handler() {
    use crate::seh::{
        DispatcherContext, EXCEPTION_CONTINUE_SEARCH, EXCEPTION_UNWINDING, ExceptionRecord,
        c_specific_handler, dispatch_exception, install_signal_handlers, virtual_unwind,
    };
    use hatos_pe::RuntimeFunction;

    install_signal_handlers();

    // Map a 1-page synthetic image with UNWIND_INFO + SCOPE_TABLE
    let plat = LinuxPlatform;
    let base = plat.mmap(None, 0x2000, false).unwrap();
    let img_ptr = base as *mut u8;
    // SAFETY: `base` is an RW-mapped 2-page region.
    unsafe {
        // Stack buffer to simulate guest stack during virtual_unwind
        let mut fake_stack = [
            0x1111u64, 0x2222, 0x3333, 0x4444, 0x5555, 0x6666, 0x7777, 0x8888,
        ];
        let mut ctx = WinContext {
            rip: base + 0x1020,
            rsp: fake_stack.as_mut_ptr() as u64,
            rbp: fake_stack.as_mut_ptr() as u64 + 16,
            ..WinContext::default()
        };

        // UNWIND_INFO at RVA 0x200: ver=1, flags=EHANDLER(1), prolog=20, codes=4, frame_reg=RBP(5)|off=1(16)
        let u_rva = 0x200u32;
        let u = img_ptr.add(u_rva as usize);
        *u = 1 | (1 << 3);
        *u.add(1) = 20;
        *u.add(2) = 4;
        *u.add(3) = (1 << 4) | 5;
        // code 0: off=1, PUSH_NONVOL RBX(3)
        *u.add(4) = 1;
        *u.add(5) = 3 << 4;
        // code 1: off=2, ALLOC_SMALL (8 bytes -> op_info=0)
        *u.add(6) = 2;
        *u.add(7) = 2;
        // code 2: off=3, SET_FPREG
        *u.add(8) = 3;
        *u.add(9) = 3;
        // code 3: off=4, EPILOG
        *u.add(10) = 4;
        *u.add(11) = 6;
        // Handler RVA at +12
        u.add(12).cast::<u32>().write_unaligned(0x100);

        let rf = RuntimeFunction {
            begin_address: 0x1000,
            end_address: 0x1100,
            unwind_info_address: u_rva,
        };
        let (est, h_va, hd_va) = virtual_unwind(base, 0x2000, rf, &mut ctx);
        assert_ne!(est, 0);
        assert_eq!(h_va, base + 0x100);
        assert_eq!(hd_va, base + u64::from(u_rva) + 16);

        // Test c_specific_handler during unwind with a real __finally scope (ret = 0xC3 at RVA 0x100)
        *img_ptr.add(0x100) = 0xC3;
        plat.mprotect(base, 0x1000, ProtFlags::RX).unwrap();
        let scope_rva = 0x1300usize;
        let sc = img_ptr.add(scope_rva).cast::<u32>();
        sc.write_unaligned(1);
        sc.add(1).write_unaligned(0x1000);
        sc.add(2).write_unaligned(0x1100);
        sc.add(3).write_unaligned(0x100);
        sc.add(4).write_unaligned(0); // jump_target == 0 -> __finally
        let mut rec = ExceptionRecord {
            exception_flags: EXCEPTION_UNWINDING,
            ..ExceptionRecord::default()
        };
        let mut disp = DispatcherContext {
            control_pc: base + 0x1010,
            image_base: base,
            handler_data: base + scope_rva as u64,
            ..DispatcherContext::default()
        };
        assert_eq!(
            c_specific_handler(&raw mut rec, est, &raw mut ctx, &raw mut disp),
            EXCEPTION_CONTINUE_SEARCH
        );
        // Normal dispatch with 0 scopes
        sc.write_unaligned(0);
        rec.exception_flags = 0;
        assert_eq!(
            c_specific_handler(&raw mut rec, est, &raw mut ctx, &raw mut disp),
            EXCEPTION_CONTINUE_SEARCH
        );
        // dispatch_exception with unmapped rip=0 returns false
        ctx.rip = 0;
        assert!(!dispatch_exception(&mut rec, &mut ctx));
    }
    plat.munmap(base, 0x2000).unwrap();
}

#[test]
fn load_and_execute_synthetic_pe_exe() {
    ensure_rt();
    let plat = LinuxPlatform;
    let mut env = ProcessEnvBlock::allocate(&plat, 1, 1, "syn.exe", "syn.exe", &[]).unwrap();
    crate::loader::register_builtin_modules(&plat, &mut env).unwrap();

    // Build a stub PE, clear IMAGE_FILE_DLL, and set entry to `mov eax, 42; ret`
    let mut exe_bytes = hatos_pe::build_stub_pe("syn.exe", 0x1_4000_0000, &[]);
    // Clear IMAGE_FILE_DLL (0x2000) in COFF Characteristics (0x40 + 4 + 18)
    let chars = u16::from_le_bytes([exe_bytes[0x56], exe_bytes[0x57]]) & !0x2000;
    exe_bytes[0x56..0x58].copy_from_slice(&chars.to_le_bytes());
    // Replace .text entry (file offset 0x200) with `mov eax, 42; ret`
    exe_bytes[0x200..0x206].copy_from_slice(&[0xB8, 0x2A, 0x00, 0x00, 0x00, 0xC3]);

    let syn_path = std::env::temp_dir().join(format!("hatos-syn-{}.exe", std::process::id()));
    std::fs::write(&syn_path, &exe_bytes).unwrap();
    let loaded =
        crate::loader::load_pe_path(&plat, &mut env, &syn_path, &[std::env::temp_dir()], true)
            .unwrap();
    let _ = std::fs::remove_file(&syn_path);
    let code = crate::loader::execute_loaded_exe(&plat, &env, &loaded).unwrap();
    assert_eq!(code, 42);

    // SAFETY: Calling remaining ntdll/kernel32 thunks with valid buffers.
    unsafe {
        let nt_close: extern "win64" fn(u64) -> i32 =
            core::mem::transmute(resolve_builtin("ntdll.dll", "NtClose").unwrap() as usize);
        assert_eq!(nt_close(0), 0);
        let rtl_add: extern "win64" fn(u64, u32, u64) -> u8 = core::mem::transmute(
            resolve_builtin("ntdll.dll", "RtlAddFunctionTable").unwrap() as usize,
        );
        assert_eq!(rtl_add(0, 0, 0), 1);
        let rtl_lfe: extern "win64" fn(u64, *mut u64, u64) -> u64 = core::mem::transmute(
            resolve_builtin("ntdll.dll", "RtlLookupFunctionEntry").unwrap() as usize,
        );
        let mut ib = 0u64;
        assert_eq!(rtl_lfe(0, &raw mut ib, 0), 0);

        let init_cs: extern "win64" fn(u64) = core::mem::transmute(
            resolve_builtin("kernel32.dll", "InitializeCriticalSection").unwrap() as usize,
        );
        let init_cs_spin: extern "win64" fn(u64, u32) -> i32 = core::mem::transmute(
            resolve_builtin("kernel32.dll", "InitializeCriticalSectionAndSpinCount").unwrap()
                as usize,
        );
        init_cs(0);
        assert_eq!(init_cs_spin(0, 100), 1);

        let set_app: extern "win64" fn(i32) = core::mem::transmute(
            resolve_builtin("ucrtbase.dll", "_set_app_type").unwrap() as usize,
        );
        let cfg_argv: extern "win64" fn(i32) -> i32 = core::mem::transmute(
            resolve_builtin("ucrtbase.dll", "_configure_narrow_argv").unwrap() as usize,
        );
        let init_env: extern "win64" fn() -> i32 = core::mem::transmute(
            resolve_builtin("ucrtbase.dll", "_initialize_narrow_environment").unwrap() as usize,
        );
        set_app(1);
        assert_eq!(cfg_argv(1), 0);
        assert_eq!(init_env(), 0);
    }
}

#[test]
fn seh_virtual_unwind_extended_codes_and_wide_kernel32() {
    use crate::seh::virtual_unwind;
    use hatos_pe::RuntimeFunction;

    let plat = LinuxPlatform;
    let base = plat.mmap(None, 0x2000, false).unwrap();
    let img_ptr = base as *mut u8;
    // SAFETY: `base` is an RW-mapped 2-page region.
    unsafe {
        let mut fake_stack = [0x1111u64; 32];
        let mut ctx = WinContext {
            rip: base + 0x1050,
            rsp: fake_stack.as_mut_ptr() as u64,
            rbp: fake_stack.as_mut_ptr() as u64 + 16,
            ..WinContext::default()
        };
        // UNWIND_INFO at RVA 0x200 with 16 codes (32 bytes) + chained RF (12 bytes)
        let u = img_ptr.add(0x200);
        *u = 1 | (0x04 << 3); // CHAININFO
        *u.add(1) = 40;
        *u.add(2) = 15;
        *u.add(3) = 0;
        let c = u.add(4);
        // 0: ALLOC_LARGE(0) (2 slots)
        *c = 1;
        *c.add(1) = 1;
        c.add(2).cast::<u16>().write_unaligned(2);
        // 2: ALLOC_LARGE(1) (3 slots)
        *c.add(4) = 2;
        *c.add(5) = (1 << 4) | 1;
        c.add(6).cast::<u32>().write_unaligned(16);
        // 5: SAVE_NONVOL (2 slots)
        *c.add(10) = 3;
        *c.add(11) = (3 << 4) | 4;
        c.add(12).cast::<u16>().write_unaligned(1);
        // 7: SAVE_NONVOL_FAR (3 slots)
        *c.add(14) = 4;
        *c.add(15) = (6 << 4) | 5;
        c.add(16).cast::<u32>().write_unaligned(8);
        // 10: SAVE_XMM128 (2 slots)
        *c.add(20) = 5;
        *c.add(21) = 8;
        c.add(22).cast::<u16>().write_unaligned(1);
        // 12: SAVE_XMM128_FAR (3 slots)
        *c.add(24) = 6;
        *c.add(25) = 9;
        c.add(26).cast::<u32>().write_unaligned(16);
        // Chained RF at +4 + 32 = +36 -> points to RVA 0x300 (empty UNWIND_INFO)
        let ch = u.add(36).cast::<u32>();
        ch.write_unaligned(0x1000);
        ch.add(1).write_unaligned(0x1100);
        ch.add(2).write_unaligned(0x300);
        let u2 = img_ptr.add(0x300);
        *u2 = 1;
        *u2.add(1) = 0;
        *u2.add(2) = 0;
        *u2.add(3) = 0;

        let rf = RuntimeFunction {
            begin_address: 0x1000,
            end_address: 0x1100,
            unwind_info_address: 0x200,
        };
        let _ = virtual_unwind(base, 0x2000, rf, &mut ctx);
    }
    plat.munmap(base, 0x2000).unwrap();

    // Wide kernel32 file & module helpers
    ensure_rt();
    let mut env = ProcessEnvBlock::allocate(&plat, 1, 1, "app.exe", "app.exe", &[]).unwrap();
    let _ = crate::loader::register_builtin_modules(&plat, &mut env);
    // SAFETY: Calling our own win64 thunks with valid buffers.
    unsafe {
        let gmhw: extern "win64" fn(*const u16) -> u64 = core::mem::transmute(
            resolve_builtin("kernel32.dll", "GetModuleHandleW").unwrap() as usize,
        );
        let k32_w: Vec<u16> = "kernel32.dll\0".encode_utf16().collect();
        assert_ne!(gmhw(k32_w.as_ptr()), 0);
        let gmfa: extern "win64" fn(u64, *mut u8, u32) -> u32 = core::mem::transmute(
            resolve_builtin("kernel32.dll", "GetModuleFileNameA").unwrap() as usize,
        );
        let gmfw: extern "win64" fn(u64, *mut u16, u32) -> u32 = core::mem::transmute(
            resolve_builtin("kernel32.dll", "GetModuleFileNameW").unwrap() as usize,
        );
        let mut abuf = [0u8; 64];
        let mut wbuf = [0u16; 64];
        assert!(gmfa(0, abuf.as_mut_ptr(), 64) > 0);
        assert!(gmfw(0, wbuf.as_mut_ptr(), 64) > 0);

        let tmp_w: Vec<u16> = format!("/tmp/hatos-w-{}.txt\0", std::process::id())
            .encode_utf16()
            .collect();
        let create_w: extern "win64" fn(*const u16, u32, u32, u64, u32, u32, u64) -> u64 =
            core::mem::transmute(resolve_builtin("kernel32.dll", "CreateFileW").unwrap() as usize);
        let close_h: extern "win64" fn(u64) -> i32 =
            core::mem::transmute(resolve_builtin("kernel32.dll", "CloseHandle").unwrap() as usize);
        let del_w: extern "win64" fn(*const u16) -> i32 =
            core::mem::transmute(resolve_builtin("kernel32.dll", "DeleteFileW").unwrap() as usize);
        let fh = create_w(tmp_w.as_ptr(), 0xC000_0000, 0, 0, 2, 0x80, 0);
        assert_eq!(close_h(fh), 1);
        assert_eq!(del_w(tmp_w.as_ptr()), 1);
    }
}
