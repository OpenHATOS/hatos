#![allow(unsafe_code)]

use std::fs::OpenOptions;
use std::io::{Read, Seek, SeekFrom, Write};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use hatos_winsrv::{Request, Response, WaitStatus};

use crate::runtime::{
    HANDLE_STDERR, HANDLE_STDIN, HANDLE_STDOUT, INVALID_HANDLE_VALUE, STD_ERROR_HANDLE,
    STD_INPUT_HANDLE, STD_OUTPUT_HANDLE, read_cstr, read_wstr, rt, set_last_error,
    win_path_to_host,
};
#[cfg(not(target_arch = "x86_64"))]
use crate::seh::{ExceptionRecord, WinContext, dispatch_exception, restore_context_and_jump};

const ERROR_FILE_NOT_FOUND: u32 = 2;
const ERROR_INVALID_HANDLE: u32 = 6;
const ERROR_NOT_ENOUGH_MEMORY: u32 = 8;
const ERROR_ENVVAR_NOT_FOUND: u32 = 203;

static UNHANDLED_FILTER: AtomicU64 = AtomicU64::new(0);

extern "win64" fn exit_process(code: u32) -> ! {
    std::process::exit(code as i32)
}

extern "win64" fn terminate_process(_proc_handle: u64, code: u32) -> i32 {
    std::process::exit(code as i32)
}

extern "win64" fn get_current_process() -> u64 {
    u64::MAX
}

extern "win64" fn get_current_process_id() -> u32 {
    std::process::id()
}

extern "win64" fn get_current_thread() -> u64 {
    u64::MAX - 1
}

extern "win64" fn get_current_thread_id() -> u32 {
    1
}

extern "win64" fn get_last_error() -> u32 {
    *rt().last_error.lock().expect("last_error")
}

extern "win64" fn k32_set_last_error(err: u32) {
    set_last_error(err);
}

extern "win64" fn get_std_handle(which: u32) -> u64 {
    match which {
        STD_INPUT_HANDLE => HANDLE_STDIN,
        STD_OUTPUT_HANDLE => HANDLE_STDOUT,
        STD_ERROR_HANDLE => HANDLE_STDERR,
        _ => INVALID_HANDLE_VALUE,
    }
}

extern "win64" fn get_file_type(handle: u64) -> u32 {
    match handle {
        HANDLE_STDIN | HANDLE_STDOUT | HANDLE_STDERR => 2, // FILE_TYPE_CHAR
        _ if handle >= 0x1000_0000 => 1,                   // FILE_TYPE_DISK
        _ => 0,
    }
}

extern "win64" fn get_console_mode(handle: u64, mode: *mut u32) -> i32 {
    if matches!(handle, HANDLE_STDIN | HANDLE_STDOUT | HANDLE_STDERR) {
        if !mode.is_null() {
            // SAFETY: Caller-provided out pointer.
            unsafe {
                *mode = 0x0007;
            }
        }
        1
    } else {
        set_last_error(ERROR_INVALID_HANDLE);
        0
    }
}

extern "win64" fn write_file(
    handle: u64,
    buf: *const u8,
    len: u32,
    written: *mut u32,
    _overlapped: u64,
) -> i32 {
    if buf.is_null() {
        return 0;
    }
    // SAFETY: Caller guarantees `buf` has `len` readable bytes.
    let slice = unsafe { core::slice::from_raw_parts(buf, len as usize) };
    let res = match handle {
        HANDLE_STDOUT => {
            let mut out = std::io::stdout().lock();
            out.write_all(slice)
                .and_then(|()| out.flush())
                .map(|()| slice.len())
        }
        HANDLE_STDERR => {
            let mut err = std::io::stderr().lock();
            err.write_all(slice)
                .and_then(|()| err.flush())
                .map(|()| slice.len())
        }
        _ => {
            let mut files = rt().files.lock().expect("files lock");
            let Some(f) = files.get_mut(&handle) else {
                set_last_error(ERROR_INVALID_HANDLE);
                return 0;
            };
            f.write(slice)
        }
    };
    match res {
        Ok(n) => {
            if !written.is_null() {
                // SAFETY: Caller-provided out pointer.
                unsafe {
                    *written = u32::try_from(n).unwrap_or(u32::MAX);
                }
            }
            1
        }
        Err(_) => {
            set_last_error(ERROR_INVALID_HANDLE);
            0
        }
    }
}

extern "win64" fn write_console_a(
    handle: u64,
    buf: *const u8,
    chars: u32,
    written: *mut u32,
    _reserved: u64,
) -> i32 {
    write_file(handle, buf, chars, written, 0)
}

extern "win64" fn write_console_w(
    handle: u64,
    buf: *const u16,
    chars: u32,
    written: *mut u32,
    _reserved: u64,
) -> i32 {
    if buf.is_null() {
        return 0;
    }
    // SAFETY: Caller guarantees `buf` has `chars` UTF-16 code units.
    let units = unsafe { core::slice::from_raw_parts(buf, chars as usize) };
    let text = String::from_utf16_lossy(units);
    let bytes = text.as_bytes();
    let ok = write_file(
        handle,
        bytes.as_ptr(),
        u32::try_from(bytes.len()).unwrap_or(u32::MAX),
        core::ptr::null_mut(),
        0,
    );
    if ok != 0 && !written.is_null() {
        // SAFETY: Caller-provided out pointer.
        unsafe {
            *written = chars;
        }
    }
    ok
}

extern "win64" fn read_file(
    handle: u64,
    buf: *mut u8,
    len: u32,
    read_out: *mut u32,
    _overlapped: u64,
) -> i32 {
    if buf.is_null() {
        return 0;
    }
    // SAFETY: Caller guarantees `buf` has `len` writable bytes.
    let slice = unsafe { core::slice::from_raw_parts_mut(buf, len as usize) };
    let res = if handle == HANDLE_STDIN {
        std::io::stdin().read(slice)
    } else {
        let mut files = rt().files.lock().expect("files lock");
        let Some(f) = files.get_mut(&handle) else {
            set_last_error(ERROR_INVALID_HANDLE);
            return 0;
        };
        f.read(slice)
    };
    match res {
        Ok(n) => {
            if !read_out.is_null() {
                // SAFETY: Caller-provided out pointer.
                unsafe {
                    *read_out = u32::try_from(n).unwrap_or(u32::MAX);
                }
            }
            1
        }
        Err(_) => {
            set_last_error(ERROR_INVALID_HANDLE);
            0
        }
    }
}

extern "win64" fn create_file_a(
    filename: *const u8,
    access: u32,
    _share: u32,
    _sec: u64,
    disposition: u32,
    _flags: u32,
    _template: u64,
) -> u64 {
    // SAFETY: Caller passes NUL-terminated path.
    let path = unsafe { read_cstr(filename) };
    create_file_common(&path, access, disposition)
}

extern "win64" fn create_file_w(
    filename: *const u16,
    access: u32,
    _share: u32,
    _sec: u64,
    disposition: u32,
    _flags: u32,
    _template: u64,
) -> u64 {
    // SAFETY: Caller passes NUL-terminated UTF-16 path.
    let path = unsafe { read_wstr(filename) };
    create_file_common(&path, access, disposition)
}

fn create_file_common(win_path: &str, access: u32, disposition: u32) -> u64 {
    if win_path.eq_ignore_ascii_case("CONOUT$") {
        return HANDLE_STDOUT;
    }
    if win_path.eq_ignore_ascii_case("CONIN$") {
        return HANDLE_STDIN;
    }
    let host_path = win_path_to_host(win_path);
    let read = (access & 0x8000_0000) != 0 || (access & 0x1000_0000) != 0 || access == 0;
    let write = (access & 0x4000_0000) != 0 || (access & 0x1000_0000) != 0;

    let mut opts = OpenOptions::new();
    opts.read(read || write);
    if write {
        opts.write(true);
    }
    match disposition {
        1 => {
            opts.create_new(true);
        }
        2 => {
            opts.create(true).truncate(true);
        }
        3 => {} // OPEN_EXISTING
        4 => {
            opts.create(true);
        }
        5 => {
            opts.truncate(true);
        }
        _ => {}
    }

    match opts.open(&host_path) {
        Ok(file) => {
            let mut next = rt().next_file_handle.lock().expect("next_file_handle");
            let h = *next;
            *next += 4;
            rt().files.lock().expect("files lock").insert(h, file);
            set_last_error(0);
            h
        }
        Err(_) => {
            set_last_error(ERROR_FILE_NOT_FOUND);
            INVALID_HANDLE_VALUE
        }
    }
}

extern "win64" fn set_file_pointer_ex(
    handle: u64,
    dist: i64,
    new_pos: *mut i64,
    method: u32,
) -> i32 {
    let mut files = rt().files.lock().expect("files lock");
    let Some(f) = files.get_mut(&handle) else {
        set_last_error(ERROR_INVALID_HANDLE);
        return 0;
    };
    let seek = match method {
        0 => SeekFrom::Start(dist.max(0) as u64),
        1 => SeekFrom::Current(dist),
        2 => SeekFrom::End(dist),
        _ => return 0,
    };
    match f.seek(seek) {
        Ok(pos) => {
            if !new_pos.is_null() {
                // SAFETY: Caller-provided out pointer.
                unsafe {
                    *new_pos = pos as i64;
                }
            }
            1
        }
        Err(_) => 0,
    }
}

extern "win64" fn get_file_size_ex(handle: u64, size_out: *mut i64) -> i32 {
    let files = rt().files.lock().expect("files lock");
    let Some(f) = files.get(&handle) else {
        set_last_error(ERROR_INVALID_HANDLE);
        return 0;
    };
    match f.metadata() {
        Ok(meta) => {
            if !size_out.is_null() {
                // SAFETY: Caller-provided out pointer.
                unsafe {
                    *size_out = meta.len() as i64;
                }
            }
            1
        }
        Err(_) => 0,
    }
}

extern "win64" fn flush_file_buffers(handle: u64) -> i32 {
    if handle == HANDLE_STDOUT {
        let _ = std::io::stdout().flush();
        return 1;
    }
    if handle == HANDLE_STDERR {
        let _ = std::io::stderr().flush();
        return 1;
    }
    let mut files = rt().files.lock().expect("files lock");
    if let Some(f) = files.get_mut(&handle) {
        let _ = f.flush();
        1
    } else {
        0
    }
}

extern "win64" fn delete_file_a(filename: *const u8) -> i32 {
    // SAFETY: Caller passes NUL-terminated path.
    let path = win_path_to_host(&unsafe { read_cstr(filename) });
    i32::from(std::fs::remove_file(path).is_ok())
}

extern "win64" fn delete_file_w(filename: *const u16) -> i32 {
    // SAFETY: Caller passes NUL-terminated UTF-16 path.
    let path = win_path_to_host(&unsafe { read_wstr(filename) });
    i32::from(std::fs::remove_file(path).is_ok())
}

extern "win64" fn close_handle(handle: u64) -> i32 {
    if matches!(handle, HANDLE_STDIN | HANDLE_STDOUT | HANDLE_STDERR) {
        return 1;
    }
    if handle >= 0x1000_0000 {
        return i32::from(
            rt().files
                .lock()
                .expect("files lock")
                .remove(&handle)
                .is_some(),
        );
    }
    match rt().winsrv.call(Request::CloseHandle { handle }) {
        Ok(Response::Bool(b)) => i32::from(b),
        _ => 0,
    }
}

extern "win64" fn get_process_heap() -> u64 {
    0x0001_0000
}

extern "win64" fn heap_alloc(_heap: u64, _flags: u32, size: usize) -> *mut u8 {
    let mut buf = vec![0u8; size.max(1)];
    let ptr = buf.as_mut_ptr();
    rt().heaps
        .lock()
        .expect("heaps lock")
        .insert(ptr as u64, buf);
    ptr
}

extern "win64" fn heap_realloc(_heap: u64, _flags: u32, ptr: *mut u8, size: usize) -> *mut u8 {
    if ptr.is_null() {
        return heap_alloc(0, 0, size);
    }
    let mut heaps = rt().heaps.lock().expect("heaps lock");
    let mut new_buf = vec![0u8; size.max(1)];
    if let Some(old) = heaps.remove(&(ptr as u64)) {
        let copy_len = old.len().min(size);
        new_buf[..copy_len].copy_from_slice(&old[..copy_len]);
    }
    let new_ptr = new_buf.as_mut_ptr();
    heaps.insert(new_ptr as u64, new_buf);
    new_ptr
}

extern "win64" fn heap_free(_heap: u64, _flags: u32, ptr: *mut u8) -> i32 {
    if ptr.is_null() {
        return 1;
    }
    rt().heaps.lock().expect("heaps lock").remove(&(ptr as u64));
    1
}

extern "win64" fn heap_size(_heap: u64, _flags: u32, ptr: *const u8) -> usize {
    rt().heaps
        .lock()
        .expect("heaps lock")
        .get(&(ptr as u64))
        .map_or(usize::MAX, Vec::len)
}

extern "win64" fn virtual_alloc(addr: u64, size: usize, _alloc_type: u32, prot: u32) -> u64 {
    let sz = size.max(4096);
    #[cfg(unix)]
    // SAFETY: Maps anonymous RW memory (or requested protection) for guest VirtualAlloc.
    unsafe {
        let libc_prot = if (prot & 0xF0) != 0 {
            libc::PROT_READ | libc::PROT_WRITE | libc::PROT_EXEC
        } else {
            libc::PROT_READ | libc::PROT_WRITE
        };
        let p = libc::mmap(
            addr as *mut libc::c_void,
            sz,
            libc_prot,
            libc::MAP_PRIVATE | libc::MAP_ANONYMOUS,
            -1,
            0,
        );
        if p == libc::MAP_FAILED {
            set_last_error(ERROR_NOT_ENOUGH_MEMORY);
            return 0;
        }
        p as u64
    }
    #[cfg(not(unix))]
    {
        let _ = (addr, sz, prot);
        0
    }
}

extern "win64" fn virtual_free(addr: u64, size: usize, free_type: u32) -> i32 {
    if addr == 0 || (free_type & 0x8000) == 0 {
        return 1;
    }
    #[cfg(unix)]
    // SAFETY: Unmaps memory allocated via `virtual_alloc`.
    unsafe {
        let _ = libc::munmap(addr as *mut libc::c_void, size.max(4096));
    }
    let _ = size;
    1
}

extern "win64" fn get_command_line_a() -> *const u8 {
    rt().cmdline_utf8.as_ptr()
}

extern "win64" fn get_command_line_w() -> *const u16 {
    rt().cmdline_utf16.as_ptr()
}

extern "win64" fn get_environment_strings_a() -> *const u8 {
    rt().env_block_utf8.as_ptr()
}

extern "win64" fn get_environment_strings_w() -> *const u16 {
    rt().env_block_utf16.as_ptr()
}

extern "win64" fn free_environment_strings(_ptr: u64) -> i32 {
    1
}

extern "win64" fn get_environment_variable_a(name: *const u8, buf: *mut u8, size: u32) -> u32 {
    // SAFETY: Caller passes NUL-terminated variable name.
    let key = unsafe { read_cstr(name) };
    let Some((_, val)) = rt()
        .env_vars
        .iter()
        .find(|(k, _)| k.eq_ignore_ascii_case(&key))
    else {
        set_last_error(ERROR_ENVVAR_NOT_FOUND);
        return 0;
    };
    let need = val.len() + 1;
    if (size as usize) < need || buf.is_null() {
        return u32::try_from(need).unwrap_or(0);
    }
    // SAFETY: Caller guarantees `buf` has `size >= need` bytes.
    unsafe {
        core::ptr::copy_nonoverlapping(val.as_ptr(), buf, val.len());
        *buf.add(val.len()) = 0;
    }
    u32::try_from(val.len()).unwrap_or(0)
}

extern "win64" fn get_module_handle_a(name: *const u8) -> u64 {
    let mods = rt().modules.lock().expect("modules lock");
    if name.is_null() {
        return mods.first().map_or(0, |m| m.base_addr);
    }
    // SAFETY: Caller passes NUL-terminated module name.
    let needle = unsafe { read_cstr(name) };
    find_module_base(&mods, &needle)
}

extern "win64" fn get_module_handle_w(name: *const u16) -> u64 {
    let mods = rt().modules.lock().expect("modules lock");
    if name.is_null() {
        return mods.first().map_or(0, |m| m.base_addr);
    }
    // SAFETY: Caller passes NUL-terminated UTF-16 module name.
    let needle = unsafe { read_wstr(name) };
    find_module_base(&mods, &needle)
}

fn find_module_base(mods: &[crate::runtime::LoadedModule], needle: &str) -> u64 {
    let norm = needle.trim_end_matches(".dll").trim_end_matches(".DLL");
    for m in mods {
        let m_norm = m.name.trim_end_matches(".dll").trim_end_matches(".DLL");
        if m.name.eq_ignore_ascii_case(needle) || m_norm.eq_ignore_ascii_case(norm) {
            return m.base_addr;
        }
    }
    0
}

extern "win64" fn get_proc_address(hmodule: u64, proc_name: *const u8) -> u64 {
    let mods = rt().modules.lock().expect("modules lock");
    let Some(m) = mods.iter().find(|m| m.base_addr == hmodule) else {
        return 0;
    };
    let addr_val = proc_name as u64;
    if addr_val <= 0xFFFF {
        return m
            .exports_by_ord
            .get(&(addr_val as u32))
            .copied()
            .unwrap_or(0);
    }
    // SAFETY: Caller passes NUL-terminated export name.
    let sym = unsafe { read_cstr(proc_name) };
    m.exports_by_name.get(&sym).copied().unwrap_or(0)
}

extern "win64" fn get_module_file_name_a(hmodule: u64, buf: *mut u8, size: u32) -> u32 {
    let mods = rt().modules.lock().expect("modules lock");
    let name = if hmodule == 0 {
        mods.first().map_or("app.exe", |m| m.name.as_str())
    } else {
        mods.iter()
            .find(|m| m.base_addr == hmodule)
            .map_or("", |m| m.name.as_str())
    };
    if buf.is_null() || size == 0 {
        return 0;
    }
    let bytes = name.as_bytes();
    let copy_len = bytes.len().min((size as usize).saturating_sub(1));
    // SAFETY: Caller guarantees `buf` has `size` bytes.
    unsafe {
        core::ptr::copy_nonoverlapping(bytes.as_ptr(), buf, copy_len);
        *buf.add(copy_len) = 0;
    }
    u32::try_from(copy_len).unwrap_or(0)
}

extern "win64" fn get_module_file_name_w(hmodule: u64, buf: *mut u16, size: u32) -> u32 {
    let mods = rt().modules.lock().expect("modules lock");
    let name = if hmodule == 0 {
        mods.first().map_or("app.exe", |m| m.name.as_str())
    } else {
        mods.iter()
            .find(|m| m.base_addr == hmodule)
            .map_or("", |m| m.name.as_str())
    };
    if buf.is_null() || size == 0 {
        return 0;
    }
    let units: Vec<u16> = name.encode_utf16().collect();
    let copy_len = units.len().min((size as usize).saturating_sub(1));
    // SAFETY: Caller guarantees `buf` has `size` UTF-16 code units.
    unsafe {
        core::ptr::copy_nonoverlapping(units.as_ptr(), buf, copy_len);
        *buf.add(copy_len) = 0;
    }
    u32::try_from(copy_len).unwrap_or(0)
}

extern "win64" fn get_current_directory_a(len: u32, buf: *mut u8) -> u32 {
    let cwd = std::env::current_dir().map_or_else(
        |_| "Z:\\".to_string(),
        |p| format!("Z:{}", p.to_string_lossy().replace('/', "\\")),
    );
    let need = cwd.len() + 1;
    if buf.is_null() || (len as usize) < need {
        return u32::try_from(need).unwrap_or(0);
    }
    // SAFETY: Caller guarantees `buf` has `len >= need` bytes.
    unsafe {
        core::ptr::copy_nonoverlapping(cwd.as_ptr(), buf, cwd.len());
        *buf.add(cwd.len()) = 0;
    }
    u32::try_from(cwd.len()).unwrap_or(0)
}

extern "win64" fn tls_alloc() -> u32 {
    let mut next = rt().tls_next.lock().expect("tls_next");
    if *next >= 64 {
        return u32::MAX;
    }
    let idx = *next;
    *next += 1;
    idx
}

extern "win64" fn tls_get_value(idx: u32) -> u64 {
    set_last_error(0);
    if idx >= 64 {
        return 0;
    }
    rt().tls_slots.lock().expect("tls_slots")[idx as usize]
}

extern "win64" fn tls_set_value(idx: u32, val: u64) -> i32 {
    if idx >= 64 {
        return 0;
    }
    rt().tls_slots.lock().expect("tls_slots")[idx as usize] = val;
    1
}

extern "win64" fn tls_free(_idx: u32) -> i32 {
    1
}

extern "win64" fn fls_alloc(cb: u64) -> u32 {
    let mut fls = rt().fls_slots.lock().expect("fls_slots");
    let idx = u32::try_from(fls.len()).unwrap_or(u32::MAX);
    fls.push((0, if cb == 0 { None } else { Some(cb) }));
    idx
}

extern "win64" fn fls_get_value(idx: u32) -> u64 {
    let fls = rt().fls_slots.lock().expect("fls_slots");
    fls.get(idx as usize).map_or(0, |s| s.0)
}

extern "win64" fn fls_set_value(idx: u32, val: u64) -> i32 {
    let mut fls = rt().fls_slots.lock().expect("fls_slots");
    if let Some(slot) = fls.get_mut(idx as usize) {
        slot.0 = val;
        1
    } else {
        0
    }
}

extern "win64" fn fls_free(idx: u32) -> i32 {
    let mut fls = rt().fls_slots.lock().expect("fls_slots");
    if let Some(slot) = fls.get_mut(idx as usize) {
        slot.0 = 0;
        slot.1 = None;
        1
    } else {
        0
    }
}

extern "win64" fn noop_cs(_cs: u64) {}

extern "win64" fn init_cs_ret(_cs: u64, _spin: u32) -> i32 {
    1
}

extern "win64" fn create_event_w(
    _sec: u64,
    manual_reset: i32,
    initial_state: i32,
    name: *const u16,
) -> u64 {
    let name_opt = if name.is_null() {
        None
    } else {
        // SAFETY: Caller passes NUL-terminated UTF-16 name.
        Some(unsafe { read_wstr(name) })
    };
    match rt().winsrv.call(Request::CreateEvent {
        manual_reset: manual_reset != 0,
        initial_state: initial_state != 0,
        name: name_opt,
    }) {
        Ok(Response::Handle { handle, .. }) => handle,
        _ => 0,
    }
}

extern "win64" fn create_event_a(
    _sec: u64,
    manual_reset: i32,
    initial_state: i32,
    name: *const u8,
) -> u64 {
    let name_opt = if name.is_null() {
        None
    } else {
        // SAFETY: Caller passes NUL-terminated name.
        Some(unsafe { read_cstr(name) })
    };
    match rt().winsrv.call(Request::CreateEvent {
        manual_reset: manual_reset != 0,
        initial_state: initial_state != 0,
        name: name_opt,
    }) {
        Ok(Response::Handle { handle, .. }) => handle,
        _ => 0,
    }
}

extern "win64" fn set_event(handle: u64) -> i32 {
    i32::from(matches!(
        rt().winsrv.call(Request::SetEvent { handle }),
        Ok(Response::Bool(true))
    ))
}

extern "win64" fn reset_event(handle: u64) -> i32 {
    i32::from(matches!(
        rt().winsrv.call(Request::ResetEvent { handle }),
        Ok(Response::Bool(true))
    ))
}

extern "win64" fn create_mutex_w(_sec: u64, initial_owner: i32, name: *const u16) -> u64 {
    let name_opt = if name.is_null() {
        None
    } else {
        // SAFETY: Caller passes NUL-terminated UTF-16 name.
        Some(unsafe { read_wstr(name) })
    };
    match rt().winsrv.call(Request::CreateMutex {
        initial_owner: initial_owner != 0,
        tid: 1,
        name: name_opt,
    }) {
        Ok(Response::Handle { handle, .. }) => handle,
        _ => 0,
    }
}

extern "win64" fn release_mutex(handle: u64) -> i32 {
    i32::from(matches!(
        rt().winsrv.call(Request::ReleaseMutex { handle, tid: 1 }),
        Ok(Response::Bool(true))
    ))
}

extern "win64" fn wait_for_single_object(handle: u64, timeout_ms: u32) -> u32 {
    match rt().winsrv.call(Request::WaitSingle {
        handle,
        tid: 1,
        timeout_ms,
    }) {
        Ok(Response::Wait(st, _)) => st as u32,
        _ => WaitStatus::Failed as u32,
    }
}

extern "win64" fn sleep_ms(ms: u32) {
    std::thread::sleep(std::time::Duration::from_millis(u64::from(ms)));
}

extern "win64" fn get_tick_count_64() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as u64)
}

extern "win64" fn get_tick_count() -> u32 {
    get_tick_count_64() as u32
}

extern "win64" fn query_performance_counter(lp_count: *mut i64) -> i32 {
    if !lp_count.is_null() {
        let ns = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos() as i64);
        // SAFETY: Caller-provided out pointer.
        unsafe {
            *lp_count = ns;
        }
    }
    1
}

extern "win64" fn query_performance_frequency(lp_freq: *mut i64) -> i32 {
    if !lp_freq.is_null() {
        // SAFETY: Caller-provided out pointer.
        unsafe {
            *lp_freq = 1_000_000_000;
        }
    }
    1
}

extern "win64" fn get_system_time_as_file_time(ft: *mut u64) {
    if !ft.is_null() {
        // Windows FILETIME epoch is 1601-01-01 (11644473600 seconds before 1970-01-01).
        let unix_100ns = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0u64, |d| (d.as_nanos() / 100) as u64);
        let win_100ns = unix_100ns + 116_444_736_000_000_000;
        // SAFETY: Caller-provided out pointer.
        unsafe {
            *ft = win_100ns;
        }
    }
}

extern "win64" fn multi_byte_to_wide_char(
    _cp: u32,
    _flags: u32,
    mb: *const u8,
    mb_len: i32,
    wc: *mut u16,
    wc_len: i32,
) -> i32 {
    if mb.is_null() {
        return 0;
    }
    let text = if mb_len < 0 {
        // SAFETY: NUL-terminated string.
        let mut s = unsafe { read_cstr(mb) };
        s.push('\0');
        s
    } else {
        // SAFETY: `mb` has `mb_len` bytes.
        let slice = unsafe { core::slice::from_raw_parts(mb, mb_len as usize) };
        String::from_utf8_lossy(slice).into_owned()
    };
    let units: Vec<u16> = text.encode_utf16().collect();
    if wc.is_null() || wc_len == 0 {
        return i32::try_from(units.len()).unwrap_or(0);
    }
    let copy_len = units.len().min(wc_len as usize);
    // SAFETY: Caller guarantees `wc` has `wc_len` u16 elements.
    unsafe {
        core::ptr::copy_nonoverlapping(units.as_ptr(), wc, copy_len);
    }
    i32::try_from(copy_len).unwrap_or(0)
}

extern "win64" fn wide_char_to_multi_byte(
    _cp: u32,
    _flags: u32,
    wc: *const u16,
    wc_len: i32,
    mb: *mut u8,
    mb_len: i32,
    _def: *const u8,
    _used_def: *mut i32,
) -> i32 {
    if wc.is_null() {
        return 0;
    }
    let text = if wc_len < 0 {
        // SAFETY: NUL-terminated UTF-16 string.
        let mut s = unsafe { read_wstr(wc) };
        s.push('\0');
        s
    } else {
        // SAFETY: `wc` has `wc_len` UTF-16 code units.
        let slice = unsafe { core::slice::from_raw_parts(wc, wc_len as usize) };
        String::from_utf16_lossy(slice)
    };
    let bytes = text.as_bytes();
    if mb.is_null() || mb_len == 0 {
        return i32::try_from(bytes.len()).unwrap_or(0);
    }
    let copy_len = bytes.len().min(mb_len as usize);
    // SAFETY: Caller guarantees `mb` has `mb_len` bytes.
    unsafe {
        core::ptr::copy_nonoverlapping(bytes.as_ptr(), mb, copy_len);
    }
    i32::try_from(copy_len).unwrap_or(0)
}

extern "win64" fn set_unhandled_exception_filter(filter: u64) -> u64 {
    UNHANDLED_FILTER.swap(filter, Ordering::AcqRel)
}

#[cfg(not(target_arch = "x86_64"))]
extern "win64" fn raise_exception(code: u32, flags: u32, num_args: u32, args: *const u64) {
    let mut rec = ExceptionRecord {
        exception_code: code,
        exception_flags: flags,
        number_parameters: num_args.min(15),
        ..ExceptionRecord::default()
    };
    if !args.is_null() && rec.number_parameters > 0 {
        for i in 0..rec.number_parameters as usize {
            // SAFETY: Caller guarantees `args` has `num_args` u64 entries.
            rec.exception_information[i] = unsafe { args.add(i).read_unaligned() };
        }
    }
    let mut ctx = WinContext::default();
    #[cfg(target_arch = "x86_64")]
    // SAFETY: Captures caller context for SEH dispatch.
    unsafe {
        crate::seh::capture_context(&mut ctx);
    }
    rec.exception_address = ctx.rip;
    if dispatch_exception(&mut rec, &mut ctx) {
        // SAFETY: Handler requested ExceptionContinueExecution.
        unsafe { restore_context_and_jump(&ctx) }
    }
    std::process::exit(code as i32);
}

extern "win64" fn is_debugger_present() -> i32 {
    0
}

/// Resolve a `kernel32.dll` / `kernelbase.dll` export by name.
#[must_use]
#[allow(clippy::too_many_lines)]
pub fn resolve(name: &str) -> Option<u64> {
    let addr = match name {
        "ExitProcess" => exit_process as *const () as u64,
        "TerminateProcess" => terminate_process as *const () as u64,
        "GetCurrentProcess" => get_current_process as *const () as u64,
        "GetCurrentProcessId" => get_current_process_id as *const () as u64,
        "GetCurrentThread" => get_current_thread as *const () as u64,
        "GetCurrentThreadId" => get_current_thread_id as *const () as u64,
        "GetLastError" => get_last_error as *const () as u64,
        "SetLastError" => k32_set_last_error as *const () as u64,
        "GetStdHandle" => get_std_handle as *const () as u64,
        "GetFileType" => get_file_type as *const () as u64,
        "GetConsoleMode" => get_console_mode as *const () as u64,
        "WriteFile" => write_file as *const () as u64,
        "WriteConsoleA" => write_console_a as *const () as u64,
        "WriteConsoleW" => write_console_w as *const () as u64,
        "ReadFile" => read_file as *const () as u64,
        "CreateFileA" => create_file_a as *const () as u64,
        "CreateFileW" => create_file_w as *const () as u64,
        "SetFilePointerEx" => set_file_pointer_ex as *const () as u64,
        "GetFileSizeEx" => get_file_size_ex as *const () as u64,
        "FlushFileBuffers" => flush_file_buffers as *const () as u64,
        "DeleteFileA" => delete_file_a as *const () as u64,
        "DeleteFileW" => delete_file_w as *const () as u64,
        "CloseHandle" => close_handle as *const () as u64,
        "GetProcessHeap" => get_process_heap as *const () as u64,
        "HeapAlloc" => heap_alloc as *const () as u64,
        "HeapReAlloc" => heap_realloc as *const () as u64,
        "HeapFree" => heap_free as *const () as u64,
        "HeapSize" => heap_size as *const () as u64,
        "VirtualAlloc" => virtual_alloc as *const () as u64,
        "VirtualFree" => virtual_free as *const () as u64,
        "GetCommandLineA" => get_command_line_a as *const () as u64,
        "GetCommandLineW" => get_command_line_w as *const () as u64,
        "GetEnvironmentStrings" | "GetEnvironmentStringsA" => {
            get_environment_strings_a as *const () as u64
        }
        "GetEnvironmentStringsW" => get_environment_strings_w as *const () as u64,
        "FreeEnvironmentStringsA" | "FreeEnvironmentStringsW" => {
            free_environment_strings as *const () as u64
        }
        "GetEnvironmentVariableA" => get_environment_variable_a as *const () as u64,
        "GetModuleHandleA" => get_module_handle_a as *const () as u64,
        "GetModuleHandleW" => get_module_handle_w as *const () as u64,
        "GetProcAddress" => get_proc_address as *const () as u64,
        "GetModuleFileNameA" => get_module_file_name_a as *const () as u64,
        "GetModuleFileNameW" => get_module_file_name_w as *const () as u64,
        "GetCurrentDirectoryA" => get_current_directory_a as *const () as u64,
        "TlsAlloc" => tls_alloc as *const () as u64,
        "TlsGetValue" => tls_get_value as *const () as u64,
        "TlsSetValue" => tls_set_value as *const () as u64,
        "TlsFree" => tls_free as *const () as u64,
        "FlsAlloc" => fls_alloc as *const () as u64,
        "FlsGetValue" => fls_get_value as *const () as u64,
        "FlsSetValue" => fls_set_value as *const () as u64,
        "FlsFree" => fls_free as *const () as u64,
        "InitializeCriticalSection"
        | "EnterCriticalSection"
        | "LeaveCriticalSection"
        | "DeleteCriticalSection"
        | "InitializeSRWLock"
        | "AcquireSRWLockExclusive"
        | "ReleaseSRWLockExclusive"
        | "AcquireSRWLockShared"
        | "ReleaseSRWLockShared" => noop_cs as *const () as u64,
        "InitializeCriticalSectionAndSpinCount" | "InitializeCriticalSectionEx" => {
            init_cs_ret as *const () as u64
        }
        "CreateEventA" => create_event_a as *const () as u64,
        "CreateEventW" => create_event_w as *const () as u64,
        "SetEvent" => set_event as *const () as u64,
        "ResetEvent" => reset_event as *const () as u64,
        "CreateMutexW" => create_mutex_w as *const () as u64,
        "ReleaseMutex" => release_mutex as *const () as u64,
        "WaitForSingleObject" => wait_for_single_object as *const () as u64,
        "Sleep" => sleep_ms as *const () as u64,
        "GetTickCount" => get_tick_count as *const () as u64,
        "GetTickCount64" => get_tick_count_64 as *const () as u64,
        "QueryPerformanceCounter" => query_performance_counter as *const () as u64,
        "QueryPerformanceFrequency" => query_performance_frequency as *const () as u64,
        "GetSystemTimeAsFileTime" => get_system_time_as_file_time as *const () as u64,
        "MultiByteToWideChar" => multi_byte_to_wide_char as *const () as u64,
        "WideCharToMultiByte" => wide_char_to_multi_byte as *const () as u64,
        "SetUnhandledExceptionFilter" => set_unhandled_exception_filter as *const () as u64,
        "RaiseException" => {
            #[cfg(target_arch = "x86_64")]
            {
                crate::seh::hatos_win32_raise_exception_stub as *const () as u64
            }
            #[cfg(not(target_arch = "x86_64"))]
            {
                raise_exception as *const () as u64
            }
        }
        "IsDebuggerPresent" => is_debugger_present as *const () as u64,
        _ => return None,
    };
    Some(addr)
}

pub const EXPORTS: &[&str] = &[
    "CloseHandle",
    "CreateEventA",
    "CreateEventW",
    "CreateFileA",
    "CreateFileW",
    "CreateMutexW",
    "DeleteCriticalSection",
    "DeleteFileA",
    "DeleteFileW",
    "EnterCriticalSection",
    "ExitProcess",
    "FlsAlloc",
    "FlsFree",
    "FlsGetValue",
    "FlsSetValue",
    "FlushFileBuffers",
    "FreeEnvironmentStringsA",
    "FreeEnvironmentStringsW",
    "GetCommandLineA",
    "GetCommandLineW",
    "GetConsoleMode",
    "GetCurrentDirectoryA",
    "GetCurrentProcess",
    "GetCurrentProcessId",
    "GetCurrentThread",
    "GetCurrentThreadId",
    "GetEnvironmentStrings",
    "GetEnvironmentStringsA",
    "GetEnvironmentStringsW",
    "GetEnvironmentVariableA",
    "GetFileSizeEx",
    "GetFileType",
    "GetLastError",
    "GetModuleFileNameA",
    "GetModuleFileNameW",
    "GetModuleHandleA",
    "GetModuleHandleW",
    "GetProcAddress",
    "GetProcessHeap",
    "GetStdHandle",
    "GetSystemTimeAsFileTime",
    "GetTickCount",
    "GetTickCount64",
    "HeapAlloc",
    "HeapFree",
    "HeapReAlloc",
    "HeapSize",
    "InitializeCriticalSection",
    "InitializeCriticalSectionAndSpinCount",
    "InitializeCriticalSectionEx",
    "IsDebuggerPresent",
    "LeaveCriticalSection",
    "MultiByteToWideChar",
    "QueryPerformanceCounter",
    "QueryPerformanceFrequency",
    "RaiseException",
    "ReadFile",
    "ReleaseMutex",
    "ResetEvent",
    "SetEvent",
    "SetFilePointerEx",
    "SetLastError",
    "SetUnhandledExceptionFilter",
    "Sleep",
    "TerminateProcess",
    "TlsAlloc",
    "TlsFree",
    "TlsGetValue",
    "TlsSetValue",
    "VirtualAlloc",
    "VirtualFree",
    "WaitForSingleObject",
    "WideCharToMultiByte",
    "WriteConsoleA",
    "WriteConsoleW",
    "WriteFile",
];
