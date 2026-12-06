#![allow(unsafe_code)]

use crate::runtime::set_last_error;

extern "win64" fn wsa_startup(_version_req: u16, wsa_data: *mut u8) -> i32 {
    if !wsa_data.is_null() {
        // SAFETY: `WSADATA` is ~408 bytes on x64; zero and set wVersion/wHighVersion = 0x0202.
        unsafe {
            core::ptr::write_bytes(wsa_data, 0, 16);
            wsa_data.cast::<u16>().write_unaligned(0x0202);
            wsa_data.cast::<u16>().add(1).write_unaligned(0x0202);
        }
    }
    0
}

extern "win64" fn wsa_cleanup() -> i32 {
    0
}

extern "win64" fn wsa_get_last_error() -> i32 {
    *crate::runtime::rt().last_error.lock().expect("last_error") as i32
}

extern "win64" fn wsa_socket(af: i32, sock_type: i32, protocol: i32) -> u64 {
    #[cfg(unix)]
    // SAFETY: Standard POSIX `socket(af, sock_type, protocol)`.
    unsafe {
        let fd = libc::socket(af, sock_type, protocol);
        if fd < 0 {
            set_last_error(10022);
            return u64::MAX;
        }
        fd as u64
    }
    #[cfg(not(unix))]
    {
        let _ = (af, sock_type, protocol);
        u64::MAX
    }
}

extern "win64" fn wsa_closesocket(s: u64) -> i32 {
    #[cfg(unix)]
    // SAFETY: Closes socket fd.
    unsafe {
        libc::close(s as libc::c_int)
    }
    #[cfg(not(unix))]
    {
        let _ = s;
        0
    }
}

extern "win64" fn wsa_send(s: u64, buf: *const u8, len: i32, flags: i32) -> i32 {
    if buf.is_null() || len < 0 {
        return -1;
    }
    #[cfg(unix)]
    // SAFETY: Valid buffer of `len` bytes.
    unsafe {
        libc::send(s as libc::c_int, buf.cast(), len as usize, flags) as i32
    }
    #[cfg(not(unix))]
    {
        let _ = (s, flags);
        -1
    }
}

extern "win64" fn wsa_recv(s: u64, buf: *mut u8, len: i32, flags: i32) -> i32 {
    if buf.is_null() || len < 0 {
        return -1;
    }
    #[cfg(unix)]
    // SAFETY: Valid writable buffer of `len` bytes.
    unsafe {
        libc::recv(s as libc::c_int, buf.cast(), len as usize, flags) as i32
    }
    #[cfg(not(unix))]
    {
        let _ = (s, flags);
        -1
    }
}

extern "win64" fn wsa_htons(hostshort: u16) -> u16 {
    hostshort.to_be()
}

extern "win64" fn wsa_htonl(hostlong: u32) -> u32 {
    hostlong.to_be()
}

/// Resolve a `ws2_32.dll` export by name.
#[must_use]
pub fn resolve(name: &str) -> Option<u64> {
    let addr = match name {
        "WSAStartup" => wsa_startup as *const () as u64,
        "WSACleanup" => wsa_cleanup as *const () as u64,
        "WSAGetLastError" => wsa_get_last_error as *const () as u64,
        "socket" => wsa_socket as *const () as u64,
        "closesocket" => wsa_closesocket as *const () as u64,
        "send" => wsa_send as *const () as u64,
        "recv" => wsa_recv as *const () as u64,
        "htons" | "ntohs" => wsa_htons as *const () as u64,
        "htonl" | "ntohl" => wsa_htonl as *const () as u64,
        _ => return None,
    };
    Some(addr)
}

pub const EXPORTS: &[&str] = &[
    "WSACleanup",
    "WSAGetLastError",
    "WSAStartup",
    "closesocket",
    "htonl",
    "htons",
    "ntohl",
    "ntohs",
    "recv",
    "send",
    "socket",
];
