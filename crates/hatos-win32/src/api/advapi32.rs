#![allow(unsafe_code)]

use crate::runtime::{read_cstr, read_wstr, rt};
use hatos_winsrv::{RegValue, Request, Response};

extern "win64" fn reg_open_key_ex_a(
    hkey: u64,
    subkey: *const u8,
    _opts: u32,
    _sam: u32,
    phk_result: *mut u64,
) -> i32 {
    // SAFETY: Caller passes valid C string or null.
    let sub = unsafe { read_cstr(subkey) };
    reg_open_common(hkey, &sub, false, phk_result)
}

extern "win64" fn reg_open_key_ex_w(
    hkey: u64,
    subkey: *const u16,
    _opts: u32,
    _sam: u32,
    phk_result: *mut u64,
) -> i32 {
    // SAFETY: Caller passes valid UTF-16 string or null.
    let sub = unsafe { read_wstr(subkey) };
    reg_open_common(hkey, &sub, false, phk_result)
}

extern "win64" fn reg_create_key_ex_w(
    hkey: u64,
    subkey: *const u16,
    _reserved: u32,
    _class: *const u16,
    _opts: u32,
    _sam: u32,
    _sec: u64,
    phk_result: *mut u64,
    _disp: *mut u32,
) -> i32 {
    // SAFETY: Caller passes valid UTF-16 string or null.
    let sub = unsafe { read_wstr(subkey) };
    reg_open_common(hkey, &sub, true, phk_result)
}

extern "win64" fn reg_create_key_ex_a(
    hkey: u64,
    subkey: *const u8,
    _reserved: u32,
    _class: *const u8,
    _opts: u32,
    _sam: u32,
    _sec: u64,
    phk_result: *mut u64,
    _disp: *mut u32,
) -> i32 {
    // SAFETY: Caller passes valid C string or null.
    let sub = unsafe { read_cstr(subkey) };
    reg_open_common(hkey, &sub, true, phk_result)
}

fn reg_open_common(hkey: u64, sub: &str, create: bool, phk_result: *mut u64) -> i32 {
    match rt().winsrv.call(Request::RegOpenKey {
        root: hkey,
        subkey: sub.to_string(),
        create,
    }) {
        Ok(Response::Handle { handle, .. }) => {
            if !phk_result.is_null() {
                // SAFETY: Caller-provided out pointer.
                unsafe {
                    *phk_result = handle;
                }
            }
            0
        }
        Ok(Response::Error(e)) => e as i32,
        _ => 6,
    }
}

extern "win64" fn reg_set_value_ex_w(
    hkey: u64,
    name: *const u16,
    _reserved: u32,
    val_type: u32,
    data: *const u8,
    cb_data: u32,
) -> i32 {
    // SAFETY: Caller passes valid UTF-16 name or null.
    let key_name = unsafe { read_wstr(name) };
    let val = decode_raw_reg_value(val_type, data, cb_data, true);
    match rt().winsrv.call(Request::RegSetValue {
        key: hkey,
        name: key_name,
        value: val,
    }) {
        Ok(Response::Bool(true)) => 0,
        Ok(Response::Error(e)) => e as i32,
        _ => 6,
    }
}

extern "win64" fn reg_set_value_ex_a(
    hkey: u64,
    name: *const u8,
    _reserved: u32,
    val_type: u32,
    data: *const u8,
    cb_data: u32,
) -> i32 {
    // SAFETY: Caller passes valid C string or null.
    let key_name = unsafe { read_cstr(name) };
    let val = decode_raw_reg_value(val_type, data, cb_data, false);
    match rt().winsrv.call(Request::RegSetValue {
        key: hkey,
        name: key_name,
        value: val,
    }) {
        Ok(Response::Bool(true)) => 0,
        Ok(Response::Error(e)) => e as i32,
        _ => 6,
    }
}

fn decode_raw_reg_value(val_type: u32, data: *const u8, cb_data: u32, wide: bool) -> RegValue {
    if data.is_null() || cb_data == 0 {
        return RegValue::Binary(Vec::new());
    }
    // SAFETY: Caller guarantees `data` has `cb_data` readable bytes.
    let slice = unsafe { core::slice::from_raw_parts(data, cb_data as usize) };
    match val_type {
        1 | 2 => {
            let s = if wide {
                let units: Vec<u16> = slice
                    .as_chunks::<2>()
                    .0
                    .iter()
                    .map(|c| u16::from_le_bytes([c[0], c[1]]))
                    .take_while(|&u| u != 0)
                    .collect();
                String::from_utf16_lossy(&units)
            } else {
                let nul = slice.iter().position(|&b| b == 0).unwrap_or(slice.len());
                String::from_utf8_lossy(&slice[..nul]).into_owned()
            };
            if val_type == 1 {
                RegValue::Sz(s)
            } else {
                RegValue::ExpandSz(s)
            }
        }
        4 if slice.len() >= 4 => {
            RegValue::Dword(u32::from_le_bytes([slice[0], slice[1], slice[2], slice[3]]))
        }
        11 if slice.len() >= 8 => RegValue::Qword(u64::from_le_bytes([
            slice[0], slice[1], slice[2], slice[3], slice[4], slice[5], slice[6], slice[7],
        ])),
        _ => RegValue::Binary(slice.to_vec()),
    }
}

extern "win64" fn reg_query_value_ex_w(
    hkey: u64,
    name: *const u16,
    _reserved: *mut u32,
    lp_type: *mut u32,
    lp_data: *mut u8,
    lpcb_data: *mut u32,
) -> i32 {
    // SAFETY: Caller passes valid UTF-16 name or null.
    let key_name = unsafe { read_wstr(name) };
    reg_query_common(hkey, &key_name, lp_type, lp_data, lpcb_data, true)
}

extern "win64" fn reg_query_value_ex_a(
    hkey: u64,
    name: *const u8,
    _reserved: *mut u32,
    lp_type: *mut u32,
    lp_data: *mut u8,
    lpcb_data: *mut u32,
) -> i32 {
    // SAFETY: Caller passes valid C string or null.
    let key_name = unsafe { read_cstr(name) };
    reg_query_common(hkey, &key_name, lp_type, lp_data, lpcb_data, false)
}

fn reg_query_common(
    hkey: u64,
    key_name: &str,
    lp_type: *mut u32,
    lp_data: *mut u8,
    lpcb_data: *mut u32,
    wide: bool,
) -> i32 {
    let val = match rt().winsrv.call(Request::RegQueryValue {
        key: hkey,
        name: key_name.to_string(),
    }) {
        Ok(Response::RegValue(v)) => v,
        Ok(Response::Error(e)) => return e as i32,
        _ => return 2,
    };

    if !lp_type.is_null() {
        // SAFETY: Caller-provided out pointer.
        unsafe {
            *lp_type = val.type_id();
        }
    }

    let raw_bytes: Vec<u8> = match val {
        RegValue::Sz(s) | RegValue::ExpandSz(s) => {
            if wide {
                let mut out = Vec::with_capacity((s.len() + 1) * 2);
                for u in s.encode_utf16() {
                    out.extend_from_slice(&u.to_le_bytes());
                }
                out.extend_from_slice(&0u16.to_le_bytes());
                out
            } else {
                let mut out = s.into_bytes();
                out.push(0);
                out
            }
        }
        RegValue::Dword(v) => v.to_le_bytes().to_vec(),
        RegValue::Qword(v) => v.to_le_bytes().to_vec(),
        RegValue::Binary(b) => b,
        RegValue::MultiSz(_) => vec![0, 0],
    };

    let need = u32::try_from(raw_bytes.len()).unwrap_or(u32::MAX);
    if lpcb_data.is_null() {
        return 0;
    }
    // SAFETY: Caller-provided size pointer.
    let cap = unsafe { *lpcb_data };
    // SAFETY: Caller-provided size pointer.
    unsafe {
        *lpcb_data = need;
    }
    if lp_data.is_null() {
        return 0;
    }
    if cap < need {
        return 234; // ERROR_MORE_DATA
    }
    // SAFETY: Caller guarantees `lp_data` has at least `cap >= need` bytes.
    unsafe {
        core::ptr::copy_nonoverlapping(raw_bytes.as_ptr(), lp_data, raw_bytes.len());
    }
    0
}

extern "win64" fn reg_close_key(hkey: u64) -> i32 {
    let _ = rt().winsrv.call(Request::CloseHandle { handle: hkey });
    0
}

extern "win64" fn system_function_036(buf: *mut u8, len: u32) -> u8 {
    // RtlGenRandom
    if buf.is_null() || len == 0 {
        return 1;
    }
    #[cfg(unix)]
    {
        let total = len as usize;
        let mut filled = 0usize;
        if let Ok(mut f) = std::fs::File::open("/dev/urandom") {
            use std::io::Read;
            // SAFETY: Caller guarantees `buf` is writable for `len` bytes.
            let slice = unsafe { core::slice::from_raw_parts_mut(buf, total) };
            if f.read_exact(slice).is_ok() {
                filled = total;
            }
        }
        if filled < total {
            for i in 0..total {
                // SAFETY: Caller guarantees `buf` is writable for `len` bytes.
                unsafe {
                    *buf.add(i) = (i as u8).wrapping_mul(0x9E).wrapping_add(0x37);
                }
            }
        }
    }
    1
}

/// Resolve an `advapi32.dll` export by name.
#[must_use]
pub fn resolve(name: &str) -> Option<u64> {
    let addr = match name {
        "RegOpenKeyExA" => reg_open_key_ex_a as *const () as u64,
        "RegOpenKeyExW" => reg_open_key_ex_w as *const () as u64,
        "RegCreateKeyExA" => reg_create_key_ex_a as *const () as u64,
        "RegCreateKeyExW" => reg_create_key_ex_w as *const () as u64,
        "RegQueryValueExA" => reg_query_value_ex_a as *const () as u64,
        "RegQueryValueExW" => reg_query_value_ex_w as *const () as u64,
        "RegSetValueExA" => reg_set_value_ex_a as *const () as u64,
        "RegSetValueExW" => reg_set_value_ex_w as *const () as u64,
        "RegCloseKey" => reg_close_key as *const () as u64,
        "SystemFunction036" => system_function_036 as *const () as u64,
        _ => return None,
    };
    Some(addr)
}

pub const EXPORTS: &[&str] = &[
    "RegCloseKey",
    "RegCreateKeyExA",
    "RegCreateKeyExW",
    "RegOpenKeyExA",
    "RegOpenKeyExW",
    "RegQueryValueExA",
    "RegQueryValueExW",
    "RegSetValueExA",
    "RegSetValueExW",
    "SystemFunction036",
];
