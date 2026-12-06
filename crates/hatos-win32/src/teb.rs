#![allow(unsafe_code)]

use std::io;

use crate::platform::{Platform, ProtFlags};

/// x86-64 Windows `LIST_ENTRY` (16 bytes).
#[repr(C)]
#[derive(Debug, Clone, Copy, Default)]
pub struct ListEntry {
    pub flink: u64,
    pub blink: u64,
}

/// x86-64 Windows `UNICODE_STRING` (16 bytes).
#[repr(C)]
#[derive(Debug, Clone, Copy, Default)]
pub struct UnicodeString {
    pub length: u16,
    pub maximum_length: u16,
    pub pad: u32,
    pub buffer: u64,
}

/// Owns the page-aligned TEB, PEB, `PEB_LDR_DATA`, `RTL_USER_PROCESS_PARAMETERS`,
/// and UTF-16 string buffers for a guest process/thread (#155).
#[derive(Debug)]
pub struct ProcessEnvBlock {
    region_addr: u64,
    region_len: usize,
    pub teb_addr: u64,
    pub peb_addr: u64,
    pub ldr_addr: u64,
    pub params_addr: u64,
    ldr_entries_cursor: usize,
    utf16_cursor: usize,
}

const TEB_OFFSET: usize = 0x0000;
const TEB_SIZE: usize = 0x2000;
const PEB_OFFSET: usize = 0x2000;
const LDR_OFFSET: usize = 0x3000;
const PARAMS_OFFSET: usize = 0x4000;
const LDR_ENTRIES_OFFSET: usize = 0x5000;
const UTF16_POOL_OFFSET: usize = 0x8000;
const TOTAL_ENV_SIZE: usize = 0x2_0000; // 128 KiB

// TEB field offsets (x86-64 Windows)
const TEB_EXCEPTION_LIST: usize = 0x00;
const TEB_STACK_BASE: usize = 0x08;
const TEB_STACK_LIMIT: usize = 0x10;
const TEB_SELF: usize = 0x30;
const TEB_CLIENT_ID_PID: usize = 0x40;
const TEB_CLIENT_ID_TID: usize = 0x48;
const TEB_PEB: usize = 0x60;
const TEB_LAST_ERROR: usize = 0x68;
const TEB_TLS_SLOTS: usize = 0x1480;

// PEB field offsets (x86-64 Windows)
const PEB_IMAGE_BASE: usize = 0x10;
const PEB_LDR: usize = 0x18;
const PEB_PROCESS_PARAMETERS: usize = 0x20;
const PEB_PROCESS_HEAP: usize = 0x30;
const PEB_OS_MAJOR: usize = 0x118;
const PEB_OS_MINOR: usize = 0x11C;
const PEB_OS_BUILD: usize = 0x120;
const PEB_PLATFORM_ID: usize = 0x124;

// PEB_LDR_DATA offsets (x86-64 Windows)
const LDR_LENGTH: usize = 0x00;
const LDR_INITIALIZED: usize = 0x04;
const LDR_IN_LOAD_ORDER: usize = 0x10;
const LDR_IN_MEM_ORDER: usize = 0x20;
const LDR_IN_INIT_ORDER: usize = 0x30;

// LDR_DATA_TABLE_ENTRY offsets (x86-64 Windows)
const LDTE_IN_LOAD_LINKS: usize = 0x00;
const LDTE_IN_MEM_LINKS: usize = 0x10;
const LDTE_IN_INIT_LINKS: usize = 0x20;
const LDTE_DLL_BASE: usize = 0x30;
const LDTE_ENTRY_POINT: usize = 0x38;
const LDTE_SIZE_OF_IMAGE: usize = 0x40;
const LDTE_FULL_DLL_NAME: usize = 0x48;
const LDTE_BASE_DLL_NAME: usize = 0x58;
const LDTE_SIZE: usize = 0x120;

// RTL_USER_PROCESS_PARAMETERS offsets (x86-64 Windows)
const PARAMS_MAX_LEN: usize = 0x00;
const PARAMS_LEN: usize = 0x04;
const PARAMS_FLAGS: usize = 0x08;
const PARAMS_STD_INPUT: usize = 0x20;
const PARAMS_STD_OUTPUT: usize = 0x28;
const PARAMS_STD_ERROR: usize = 0x30;
const PARAMS_IMAGE_PATH_NAME: usize = 0x60;
const PARAMS_COMMAND_LINE: usize = 0x70;
const PARAMS_ENVIRONMENT: usize = 0x80;

impl ProcessEnvBlock {
    /// Allocate and initialize TEB, PEB, `PEB_LDR_DATA`, and `RTL_USER_PROCESS_PARAMETERS`.
    ///
    /// # Errors
    /// Returns an `io::Error` if virtual memory allocation fails.
    pub fn allocate(
        plat: &dyn Platform,
        pid: u64,
        tid: u64,
        image_path: &str,
        command_line: &str,
        env_vars: &[(String, String)],
    ) -> io::Result<Self> {
        let region_addr = plat.mmap(None, TOTAL_ENV_SIZE, false)?;
        plat.mprotect(region_addr, TOTAL_ENV_SIZE, ProtFlags::RW)?;

        let mut env = Self {
            region_addr,
            region_len: TOTAL_ENV_SIZE,
            teb_addr: region_addr + TEB_OFFSET as u64,
            peb_addr: region_addr + PEB_OFFSET as u64,
            ldr_addr: region_addr + LDR_OFFSET as u64,
            params_addr: region_addr + PARAMS_OFFSET as u64,
            ldr_entries_cursor: LDR_ENTRIES_OFFSET,
            utf16_cursor: UTF16_POOL_OFFSET,
        };

        // Initialize TEB
        env.write_u64(TEB_OFFSET + TEB_EXCEPTION_LIST, u64::MAX);
        // Approximate stack bounds for CRT stack probes
        let mut stack_probe = 0u8;
        let approx_sp = std::ptr::addr_of_mut!(stack_probe) as u64;
        env.write_u64(TEB_OFFSET + TEB_STACK_BASE, (approx_sp + 0x1000) & !0xFFF);
        env.write_u64(
            TEB_OFFSET + TEB_STACK_LIMIT,
            approx_sp.saturating_sub(0x80_0000) & !0xFFF,
        );
        env.write_u64(TEB_OFFSET + TEB_SELF, env.teb_addr);
        env.write_u64(TEB_OFFSET + TEB_CLIENT_ID_PID, pid);
        env.write_u64(TEB_OFFSET + TEB_CLIENT_ID_TID, tid);
        env.write_u64(TEB_OFFSET + TEB_PEB, env.peb_addr);
        env.write_u32(TEB_OFFSET + TEB_LAST_ERROR, 0);

        // Initialize PEB
        env.write_u64(PEB_OFFSET + PEB_LDR, env.ldr_addr);
        env.write_u64(PEB_OFFSET + PEB_PROCESS_PARAMETERS, env.params_addr);
        env.write_u64(PEB_OFFSET + PEB_PROCESS_HEAP, 0x0001_0000);
        env.write_u32(PEB_OFFSET + PEB_OS_MAJOR, 10);
        env.write_u32(PEB_OFFSET + PEB_OS_MINOR, 0);
        env.write_u32(PEB_OFFSET + PEB_OS_BUILD, 19045);
        env.write_u32(PEB_OFFSET + PEB_PLATFORM_ID, 2); // VER_PLATFORM_WIN32_NT

        // Initialize PEB_LDR_DATA circular doubly-linked list heads
        env.write_u32(LDR_OFFSET + LDR_LENGTH, 0x58);
        env.write_u8(LDR_OFFSET + LDR_INITIALIZED, 1);
        for list_off in [LDR_IN_LOAD_ORDER, LDR_IN_MEM_ORDER, LDR_IN_INIT_ORDER] {
            let head_addr = env.ldr_addr + list_off as u64;
            env.write_u64(LDR_OFFSET + list_off, head_addr);
            env.write_u64(LDR_OFFSET + list_off + 8, head_addr);
        }

        // Initialize RTL_USER_PROCESS_PARAMETERS
        env.write_u32(PARAMS_OFFSET + PARAMS_MAX_LEN, 0x1000);
        env.write_u32(PARAMS_OFFSET + PARAMS_LEN, 0x400);
        env.write_u32(PARAMS_OFFSET + PARAMS_FLAGS, 1); // RTL_USER_PROC_PARAMS_NORMALIZED
        env.write_u64(PARAMS_OFFSET + PARAMS_STD_INPUT, 0x0000_0000_0000_0010);
        env.write_u64(PARAMS_OFFSET + PARAMS_STD_OUTPUT, 0x0000_0000_0000_0014);
        env.write_u64(PARAMS_OFFSET + PARAMS_STD_ERROR, 0x0000_0000_0000_0018);

        let img_us = env.alloc_unicode_string(image_path);
        env.write_unicode_string(PARAMS_OFFSET + PARAMS_IMAGE_PATH_NAME, img_us);

        let cmd_us = env.alloc_unicode_string(command_line);
        env.write_unicode_string(PARAMS_OFFSET + PARAMS_COMMAND_LINE, cmd_us);

        let env_block_addr = env.alloc_env_block(env_vars);
        env.write_u64(PARAMS_OFFSET + PARAMS_ENVIRONMENT, env_block_addr);

        Ok(env)
    }

    /// Set `PEB.ImageBaseAddress` once the primary executable is mapped.
    pub fn set_image_base(&mut self, base: u64) {
        self.write_u64(PEB_OFFSET + PEB_IMAGE_BASE, base);
    }

    /// Set `TEB.LastErrorValue`.
    pub fn set_last_error(&mut self, err: u32) {
        self.write_u32(TEB_OFFSET + TEB_LAST_ERROR, err);
    }

    /// Read `TEB.LastErrorValue`.
    #[must_use]
    pub fn last_error(&self) -> u32 {
        self.read_u32(TEB_OFFSET + TEB_LAST_ERROR)
    }

    /// Write a TLS slot (`0..64`) into `TEB.TlsSlots`.
    pub fn set_tls_slot(&mut self, idx: usize, val: u64) {
        if idx < 64 {
            self.write_u64(TEB_OFFSET + TEB_TLS_SLOTS + idx * 8, val);
        }
    }

    /// Read a TLS slot (`0..64`) from `TEB.TlsSlots`.
    #[must_use]
    pub fn tls_slot(&self, idx: usize) -> u64 {
        if idx < 64 {
            self.read_u64(TEB_OFFSET + TEB_TLS_SLOTS + idx * 8)
        } else {
            0
        }
    }

    /// Register a loaded module in `PEB.Ldr` (`InLoadOrder`, `InMemoryOrder`, `InInitializationOrder`).
    pub fn add_ldr_module(
        &mut self,
        dll_base: u64,
        entry_point: u64,
        size_of_image: u32,
        full_name: &str,
        base_name: &str,
    ) {
        if self.ldr_entries_cursor + LDTE_SIZE > UTF16_POOL_OFFSET {
            return;
        }
        let entry_off = self.ldr_entries_cursor;
        self.ldr_entries_cursor += LDTE_SIZE;
        let entry_addr = self.region_addr + entry_off as u64;

        self.write_u64(entry_off + LDTE_DLL_BASE, dll_base);
        self.write_u64(entry_off + LDTE_ENTRY_POINT, entry_point);
        self.write_u32(entry_off + LDTE_SIZE_OF_IMAGE, size_of_image);

        let full_us = self.alloc_unicode_string(full_name);
        let base_us = self.alloc_unicode_string(base_name);
        self.write_unicode_string(entry_off + LDTE_FULL_DLL_NAME, full_us);
        self.write_unicode_string(entry_off + LDTE_BASE_DLL_NAME, base_us);

        self.link_tail(LDR_IN_LOAD_ORDER, entry_addr + LDTE_IN_LOAD_LINKS as u64);
        self.link_tail(LDR_IN_MEM_ORDER, entry_addr + LDTE_IN_MEM_LINKS as u64);
        self.link_tail(LDR_IN_INIT_ORDER, entry_addr + LDTE_IN_INIT_LINKS as u64);
    }

    /// Verify TEB size constant is respected.
    #[must_use]
    pub const fn teb_size() -> usize {
        TEB_SIZE
    }

    fn link_tail(&mut self, ldr_head_off: usize, node_link_addr: u64) {
        let head_addr = self.ldr_addr + ldr_head_off as u64;
        let old_blink = self.read_u64(LDR_OFFSET + ldr_head_off + 8);
        let node_off = usize::try_from(node_link_addr - self.region_addr).unwrap_or(0);
        // node->Flink = head; node->Blink = old_blink
        self.write_u64(node_off, head_addr);
        self.write_u64(node_off + 8, old_blink);
        // old_blink->Flink = node
        let old_blink_off = usize::try_from(old_blink - self.region_addr).unwrap_or(0);
        self.write_u64(old_blink_off, node_link_addr);
        // head->Blink = node
        self.write_u64(LDR_OFFSET + ldr_head_off + 8, node_link_addr);
    }

    fn alloc_unicode_string(&mut self, s: &str) -> UnicodeString {
        let units: Vec<u16> = s.encode_utf16().collect();
        let byte_len = units.len() * 2;
        let need = byte_len + 2;
        if self.utf16_cursor + need > self.region_len {
            return UnicodeString::default();
        }
        let off = self.utf16_cursor;
        let addr = self.region_addr + off as u64;
        for (i, u) in units.iter().enumerate() {
            self.write_u16(off + i * 2, *u);
        }
        self.write_u16(off + byte_len, 0);
        self.utf16_cursor = (off + need + 7) & !7;
        UnicodeString {
            length: u16::try_from(byte_len).unwrap_or(u16::MAX),
            maximum_length: u16::try_from(need).unwrap_or(u16::MAX),
            pad: 0,
            buffer: addr,
        }
    }

    fn alloc_env_block(&mut self, vars: &[(String, String)]) -> u64 {
        let start = self.utf16_cursor;
        let addr = self.region_addr + start as u64;
        for (k, v) in vars {
            let line = format!("{k}={v}");
            for u in line.encode_utf16() {
                if self.utf16_cursor + 4 > self.region_len {
                    break;
                }
                self.write_u16(self.utf16_cursor, u);
                self.utf16_cursor += 2;
            }
            if self.utf16_cursor + 2 <= self.region_len {
                self.write_u16(self.utf16_cursor, 0);
                self.utf16_cursor += 2;
            }
        }
        // Double-NUL terminator
        if self.utf16_cursor + 2 <= self.region_len {
            self.write_u16(self.utf16_cursor, 0);
            self.utf16_cursor += 2;
        }
        self.utf16_cursor = (self.utf16_cursor + 7) & !7;
        addr
    }

    fn write_unicode_string(&mut self, off: usize, us: UnicodeString) {
        self.write_u16(off, us.length);
        self.write_u16(off + 2, us.maximum_length);
        self.write_u32(off + 4, 0);
        self.write_u64(off + 8, us.buffer);
    }

    fn write_u8(&mut self, off: usize, val: u8) {
        // SAFETY: `off < self.region_len` within our RW-mapped allocation.
        unsafe {
            let p = (self.region_addr as *mut u8).add(off);
            p.write(val);
        }
    }

    fn write_u16(&mut self, off: usize, val: u16) {
        // SAFETY: `off + 2 <= self.region_len` within our RW-mapped allocation.
        unsafe {
            let p = (self.region_addr as *mut u8).add(off).cast::<u16>();
            p.write_unaligned(val);
        }
    }

    fn write_u32(&mut self, off: usize, val: u32) {
        // SAFETY: `off + 4 <= self.region_len` within our RW-mapped allocation.
        unsafe {
            let p = (self.region_addr as *mut u8).add(off).cast::<u32>();
            p.write_unaligned(val);
        }
    }

    fn write_u64(&mut self, off: usize, val: u64) {
        // SAFETY: `off + 8 <= self.region_len` within our RW-mapped allocation.
        unsafe {
            let p = (self.region_addr as *mut u8).add(off).cast::<u64>();
            p.write_unaligned(val);
        }
    }

    fn read_u32(&self, off: usize) -> u32 {
        // SAFETY: `off + 4 <= self.region_len` within our RW-mapped allocation.
        unsafe {
            let p = (self.region_addr as *const u8).add(off).cast::<u32>();
            p.read_unaligned()
        }
    }

    fn read_u64(&self, off: usize) -> u64 {
        // SAFETY: `off + 8 <= self.region_len` within our RW-mapped allocation.
        unsafe {
            let p = (self.region_addr as *const u8).add(off).cast::<u64>();
            p.read_unaligned()
        }
    }
}

/// Initialize Windows x86-64 floating-point control state (x87 CW = `0x027F`, MXCSR = `0x1F80`).
pub fn init_fp_env() {
    #[cfg(target_arch = "x86_64")]
    // SAFETY: `fldcw` and `ldmxcsr` load standard non-trapping 64-bit Windows FP control words.
    unsafe {
        let cw: u16 = 0x027F;
        let mxcsr: u32 = 0x1F80;
        core::arch::asm!(
            "fldcw [{cw}]",
            "ldmxcsr [{mxcsr}]",
            cw = in(reg) &raw const cw,
            mxcsr = in(reg) &raw const mxcsr,
            options(nostack)
        );
    }
}

/// RAII guard that installs a guest `GS` base on entry and restores the previous `GS` on drop.
pub struct GsGuard<'a> {
    plat: &'a dyn Platform,
    prev_gs: u64,
}

impl<'a> GsGuard<'a> {
    /// Save the current `GS` base and switch to `guest_teb`.
    ///
    /// # Errors
    /// Returns an `io::Error` if `arch_prctl` fails.
    pub fn enter(plat: &'a dyn Platform, guest_teb: u64) -> io::Result<Self> {
        let prev_gs = plat.get_gs_base()?;
        plat.set_gs_base(guest_teb)?;
        Ok(Self { plat, prev_gs })
    }
}

impl Drop for GsGuard<'_> {
    fn drop(&mut self) {
        let _ = self.plat.set_gs_base(self.prev_gs);
    }
}
