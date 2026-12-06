#![allow(unsafe_code)]

use std::collections::HashMap;
use std::fs::File;
use std::sync::{Mutex, OnceLock};

use hatos_winsrv::WinSrvClient;

/// Standard pseudo-handles & console handles.
pub const STD_INPUT_HANDLE: u32 = (-10i32) as u32;
pub const STD_OUTPUT_HANDLE: u32 = (-11i32) as u32;
pub const STD_ERROR_HANDLE: u32 = (-12i32) as u32;

pub const HANDLE_STDIN: u64 = 0x10;
pub const HANDLE_STDOUT: u64 = 0x14;
pub const HANDLE_STDERR: u64 = 0x18;
pub const INVALID_HANDLE_VALUE: u64 = u64::MAX;

/// A loaded module (either a real mapped PE or a builtin native-thunk DLL with synthetic PE headers).
#[derive(Debug, Clone)]
pub struct LoadedModule {
    pub name: String,
    pub base_addr: u64,
    pub size_of_image: u32,
    pub entry_point: u64,
    pub is_builtin: bool,
    pub exports_by_name: HashMap<String, u64>,
    pub exports_by_ord: HashMap<u32, u64>,
}

/// Process-wide Win32 runtime state.
pub struct RuntimeState {
    pub winsrv: WinSrvClient,
    pub last_error: Mutex<u32>,
    pub cmdline_utf8: String,
    pub cmdline_utf16: Vec<u16>,
    pub env_vars: Vec<(String, String)>,
    pub env_block_utf8: Vec<u8>,
    pub env_block_utf16: Vec<u16>,
    pub modules: Mutex<Vec<LoadedModule>>,
    pub files: Mutex<HashMap<u64, File>>,
    pub next_file_handle: Mutex<u64>,
    pub heaps: Mutex<HashMap<u64, Vec<u8>>>,
    pub tls_slots: Mutex<[u64; 64]>,
    pub tls_next: Mutex<u32>,
    pub fls_slots: Mutex<Vec<(u64, Option<u64>)>>,
    pub teb_addr: Mutex<u64>,
    pub argv_ptrs: Mutex<Vec<u64>>,
    pub argv_storage: Mutex<Vec<Vec<u8>>>,
}

static GLOBAL_RUNTIME: OnceLock<RuntimeState> = OnceLock::new();

/// Initialize the global [`RuntimeState`] for the current process.
pub fn init_runtime(
    winsrv: WinSrvClient,
    cmdline_utf8: String,
    env_vars: Vec<(String, String)>,
    args: &[String],
) -> &'static RuntimeState {
    GLOBAL_RUNTIME.get_or_init(|| {
        let mut cmdline_utf16: Vec<u16> = cmdline_utf8.encode_utf16().collect();
        cmdline_utf16.push(0);

        let mut env_block_utf8 = Vec::new();
        let mut env_block_utf16 = Vec::new();
        for (k, v) in &env_vars {
            let line = format!("{k}={v}");
            env_block_utf8.extend_from_slice(line.as_bytes());
            env_block_utf8.push(0);
            env_block_utf16.extend(line.encode_utf16());
            env_block_utf16.push(0);
        }
        env_block_utf8.push(0);
        env_block_utf16.push(0);

        let mut argv_storage = Vec::with_capacity(args.len());
        let mut argv_ptrs = Vec::with_capacity(args.len() + 1);
        for a in args {
            let mut bytes = a.as_bytes().to_vec();
            bytes.push(0);
            argv_ptrs.push(bytes.as_ptr() as u64);
            argv_storage.push(bytes);
        }
        argv_ptrs.push(0);

        RuntimeState {
            winsrv,
            last_error: Mutex::new(0),
            cmdline_utf8,
            cmdline_utf16,
            env_vars,
            env_block_utf8,
            env_block_utf16,
            modules: Mutex::new(Vec::new()),
            files: Mutex::new(HashMap::new()),
            next_file_handle: Mutex::new(0x1000_0000),
            heaps: Mutex::new(HashMap::new()),
            tls_slots: Mutex::new([0; 64]),
            tls_next: Mutex::new(0),
            fls_slots: Mutex::new(Vec::new()),
            teb_addr: Mutex::new(0),
            argv_ptrs: Mutex::new(argv_ptrs),
            argv_storage: Mutex::new(argv_storage),
        }
    })
}

/// Access the initialized global [`RuntimeState`].
///
/// # Panics
/// Panics if [`init_runtime`] has not been called yet.
#[must_use]
pub fn rt() -> &'static RuntimeState {
    GLOBAL_RUNTIME
        .get()
        .expect("hatos-win32 runtime not initialized")
}

/// Read a NUL-terminated UTF-8/ASCII C string from guest memory.
///
/// # Safety
/// `ptr` must point to a valid NUL-terminated string in guest memory.
#[must_use]
pub unsafe fn read_cstr(ptr: *const u8) -> String {
    if ptr.is_null() {
        return String::new();
    }
    let mut bytes = Vec::new();
    let mut i = 0usize;
    loop {
        // SAFETY: Caller guarantees `ptr` is NUL-terminated within mapped memory.
        let b = unsafe { *ptr.add(i) };
        if b == 0 || i >= 32768 {
            break;
        }
        bytes.push(b);
        i += 1;
    }
    String::from_utf8_lossy(&bytes).into_owned()
}

/// Read a NUL-terminated UTF-16LE string from guest memory.
///
/// # Safety
/// `ptr` must point to a valid NUL-terminated UTF-16 string in guest memory.
#[must_use]
pub unsafe fn read_wstr(ptr: *const u16) -> String {
    if ptr.is_null() {
        return String::new();
    }
    let mut units = Vec::new();
    let mut i = 0usize;
    loop {
        // SAFETY: Caller guarantees `ptr` is NUL-terminated within mapped memory.
        let u = unsafe { ptr.add(i).read_unaligned() };
        if u == 0 || i >= 32768 {
            break;
        }
        units.push(u);
        i += 1;
    }
    String::from_utf16_lossy(&units)
}

/// Convert a Windows path (e.g. `Z:\work\foo.txt` or `C:\...` or `foo.txt`) to a host path.
#[must_use]
pub fn win_path_to_host(win_path: &str) -> String {
    let trimmed = win_path.trim();
    let stripped = if let Some(rest) = trimmed.strip_prefix("\\\\?\\") {
        rest
    } else {
        trimmed
    };
    let unix_slashes = stripped.replace('\\', "/");
    if let Some(rest) = unix_slashes
        .strip_prefix("Z:/")
        .or_else(|| unix_slashes.strip_prefix("z:/"))
    {
        format!("/{rest}")
    } else if let Some(rest) = unix_slashes
        .strip_prefix("C:/")
        .or_else(|| unix_slashes.strip_prefix("c:/"))
    {
        format!("/{rest}")
    } else {
        unix_slashes
    }
}

/// Set `LastError` in both `RuntimeState` and `TEB.LastErrorValue`.
pub fn set_last_error(err: u32) {
    let r = rt();
    *r.last_error.lock().expect("last_error lock") = err;
    let teb = *r.teb_addr.lock().expect("teb_addr lock");
    if teb != 0 {
        // SAFETY: `teb + 0x68` is `TEB.LastErrorValue` in our RW TEB allocation.
        unsafe {
            ((teb + 0x68) as *mut u32).write_unaligned(err);
        }
    }
}
