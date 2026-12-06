#![allow(unsafe_code)]

use std::collections::HashMap;
use std::io;
use std::sync::Mutex;

/// Memory protection flags for mapped PE regions.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ProtFlags {
    pub read: bool,
    pub write: bool,
    pub exec: bool,
}

impl ProtFlags {
    pub const RW: Self = Self {
        read: true,
        write: true,
        exec: false,
    };
    pub const RX: Self = Self {
        read: true,
        write: false,
        exec: true,
    };
    pub const R: Self = Self {
        read: true,
        write: false,
        exec: false,
    };
    pub const NONE: Self = Self {
        read: false,
        write: false,
        exec: false,
    };

    #[cfg(unix)]
    #[must_use]
    pub const fn to_libc(self) -> libc::c_int {
        let mut p = 0;
        if self.read {
            p |= libc::PROT_READ;
        }
        if self.write {
            p |= libc::PROT_WRITE;
        }
        if self.exec {
            p |= libc::PROT_EXEC;
        }
        if p == 0 { libc::PROT_NONE } else { p }
    }
}

/// Thin OS abstraction so `hatos-win32` can be unit-tested with [`MockPlatform`].
pub trait Platform: Send + Sync {
    /// Allocate anonymous virtual memory of `len` bytes.
    /// If `preferred` is `Some(addr)` and `fixed_noreplace` is `true`, tries `MAP_FIXED_NOREPLACE`.
    ///
    /// # Errors
    /// Returns an `io::Error` if allocation fails.
    fn mmap(&self, preferred: Option<u64>, len: usize, fixed_noreplace: bool) -> io::Result<u64>;

    /// Change memory protection of `[addr, addr + len)`.
    ///
    /// # Errors
    /// Returns an `io::Error` if `mprotect` fails.
    fn mprotect(&self, addr: u64, len: usize, prot: ProtFlags) -> io::Result<()>;

    /// Unmap `[addr, addr + len)`.
    ///
    /// # Errors
    /// Returns an `io::Error` if `munmap` fails.
    fn munmap(&self, addr: u64, len: usize) -> io::Result<()>;

    /// Set the x86-64 `GS` segment base address for the current thread.
    ///
    /// # Errors
    /// Returns an `io::Error` if `arch_prctl` fails or is unsupported on this target.
    fn set_gs_base(&self, base: u64) -> io::Result<()>;

    /// Get the x86-64 `GS` segment base address for the current thread.
    ///
    /// # Errors
    /// Returns an `io::Error` if `arch_prctl` fails or is unsupported on this target.
    fn get_gs_base(&self) -> io::Result<u64>;
}

/// Real Linux `mmap`/`mprotect`/`arch_prctl` platform implementation.
#[derive(Debug, Default, Clone, Copy)]
pub struct LinuxPlatform;

impl Platform for LinuxPlatform {
    fn mmap(&self, preferred: Option<u64>, len: usize, fixed_noreplace: bool) -> io::Result<u64> {
        let hint = preferred.unwrap_or(0) as *mut libc::c_void;
        let mut flags = libc::MAP_PRIVATE | libc::MAP_ANONYMOUS;
        if fixed_noreplace && preferred.is_some() {
            #[cfg(target_os = "linux")]
            {
                flags |= libc::MAP_FIXED_NOREPLACE;
            }
        }
        // SAFETY: Anonymous private mapping with validated length; return checked against MAP_FAILED.
        let ptr =
            unsafe { libc::mmap(hint, len, libc::PROT_READ | libc::PROT_WRITE, flags, -1, 0) };
        if ptr == libc::MAP_FAILED {
            return Err(io::Error::last_os_error());
        }
        Ok(ptr as u64)
    }

    fn mprotect(&self, addr: u64, len: usize, prot: ProtFlags) -> io::Result<()> {
        // SAFETY: Caller passes page-aligned address and length obtained from `mmap`.
        let rc = unsafe { libc::mprotect(addr as *mut libc::c_void, len, prot.to_libc()) };
        if rc != 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    }

    fn munmap(&self, addr: u64, len: usize) -> io::Result<()> {
        // SAFETY: Caller passes address and length previously returned by `mmap`.
        let rc = unsafe { libc::munmap(addr as *mut libc::c_void, len) };
        if rc != 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    }

    fn set_gs_base(&self, base: u64) -> io::Result<()> {
        #[cfg(all(target_os = "linux", target_arch = "x86_64"))]
        {
            const ARCH_SET_GS: libc::c_long = 0x1001;
            // SAFETY: `arch_prctl(ARCH_SET_GS, base)` sets the calling thread's GS base MSR.
            let rc = unsafe { libc::syscall(libc::SYS_arch_prctl, ARCH_SET_GS, base) };
            if rc != 0 {
                return Err(io::Error::last_os_error());
            }
            Ok(())
        }
        #[cfg(not(all(target_os = "linux", target_arch = "x86_64")))]
        {
            let _ = base;
            Err(io::Error::new(
                io::ErrorKind::Unsupported,
                "ARCH_SET_GS requires x86-64 Linux",
            ))
        }
    }

    fn get_gs_base(&self) -> io::Result<u64> {
        #[cfg(all(target_os = "linux", target_arch = "x86_64"))]
        {
            const ARCH_GET_GS: libc::c_long = 0x1004;
            let mut val: u64 = 0;
            // SAFETY: `val` is a valid stack u64 pointer for `ARCH_GET_GS`.
            let rc = unsafe {
                libc::syscall(
                    libc::SYS_arch_prctl,
                    ARCH_GET_GS,
                    std::ptr::addr_of_mut!(val),
                )
            };
            if rc != 0 {
                return Err(io::Error::last_os_error());
            }
            Ok(val)
        }
        #[cfg(not(all(target_os = "linux", target_arch = "x86_64")))]
        {
            Err(io::Error::new(
                io::ErrorKind::Unsupported,
                "ARCH_GET_GS requires x86-64 Linux",
            ))
        }
    }
}

/// Safe in-memory mock platform for unit tests.
#[derive(Debug, Default)]
pub struct MockPlatform {
    regions: Mutex<HashMap<u64, Vec<u8>>>,
    gs_base: Mutex<u64>,
    pub fail_mprotect: Mutex<bool>,
}

impl MockPlatform {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }
}

impl Platform for MockPlatform {
    fn mmap(&self, preferred: Option<u64>, len: usize, fixed_noreplace: bool) -> io::Result<u64> {
        let mut map = self.regions.lock().expect("mock platform lock");
        let mut buf = vec![0u8; len];
        let ptr = buf.as_mut_ptr() as u64;
        if fixed_noreplace
            && let Some(pref) = preferred
            && map.values().any(|v| (v.as_ptr() as u64) == pref)
        {
            return Err(io::Error::new(io::ErrorKind::AlreadyExists, "EEXIST"));
        }
        let _ = preferred;
        map.insert(ptr, buf);
        Ok(ptr)
    }

    fn mprotect(&self, addr: u64, _len: usize, _prot: ProtFlags) -> io::Result<()> {
        if *self.fail_mprotect.lock().expect("mock platform lock") {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "mock mprotect",
            ));
        }
        let map = self.regions.lock().expect("mock platform lock");
        if map.contains_key(&addr) || map.keys().any(|&base| addr >= base) {
            Ok(())
        } else {
            Err(io::Error::new(io::ErrorKind::InvalidInput, "unmapped"))
        }
    }

    fn munmap(&self, addr: u64, _len: usize) -> io::Result<()> {
        let mut map = self.regions.lock().expect("mock platform lock");
        map.remove(&addr);
        Ok(())
    }

    fn set_gs_base(&self, base: u64) -> io::Result<()> {
        *self.gs_base.lock().expect("mock platform lock") = base;
        Ok(())
    }

    fn get_gs_base(&self) -> io::Result<u64> {
        Ok(*self.gs_base.lock().expect("mock platform lock"))
    }
}
