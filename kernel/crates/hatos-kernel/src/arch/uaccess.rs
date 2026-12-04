//! Safe user-memory access (`copy_from_user` / `copy_to_user`) backed by `.ex_table` fault fixups.
#![expect(
    unsafe_code,
    reason = "Unprivileged EL0 memory transfers require ldtrb/sttrb inline assembly and .ex_table entries"
)]

use alloc::string::String;
use alloc::vec::Vec;
use core::arch::asm;
use kernel_core::abi::errno;

/// Exclusive upper bound of the 39-bit `TTBR0_EL1` user virtual address space.
pub const USER_VA_LIMIT: u64 = 0x0000_0080_0000_0000;

fn check_user_range(user_va: u64, len: usize) -> Result<(), i64> {
    let end = user_va.checked_add(len as u64).ok_or(-errno::EFAULT)?;
    if user_va >= USER_VA_LIMIT || end > USER_VA_LIMIT {
        return Err(-errno::EFAULT);
    }
    Ok(())
}

/// Copy `dst.len()` bytes from EL0 virtual address `user_va` into kernel slice `dst`.
///
/// # Errors
/// Returns `-EFAULT` if `user_va` lies outside user space or triggers a page fault.
pub fn copy_from_user(dst: &mut [u8], user_va: u64) -> Result<(), i64> {
    if dst.is_empty() {
        return Ok(());
    }
    check_user_range(user_va, dst.len())?;
    let rc: i64;
    // SAFETY: `dst` is valid writable kernel memory; `ldtrb` enforces EL0 read permissions
    // and any fault is caught by the `.ex_table` entry, returning `-EFAULT`.
    unsafe {
        asm!(
            "1:",
            "ldtrb {tmp:w}, [{src}]",
            "strb {tmp:w}, [{dst}], #1",
            "add {src}, {src}, #1",
            "subs {len}, {len}, #1",
            "b.ne 1b",
            "mov {rc}, #0",
            "b 3f",
            "2:",
            "mov {rc}, #-14",
            "3:",
            ".pushsection .ex_table, \"a\"",
            ".balign 8",
            ".quad 1b",
            ".quad 2b",
            ".popsection",
            dst = inout(reg) dst.as_mut_ptr() => _,
            src = inout(reg) user_va => _,
            len = inout(reg) dst.len() => _,
            tmp = out(reg) _,
            rc = out(reg) rc,
            options(nostack),
        );
    }
    if rc == 0 { Ok(()) } else { Err(rc) }
}

/// Copy `src` bytes from kernel memory into EL0 virtual address `user_va`.
///
/// # Errors
/// Returns `-EFAULT` if `user_va` lies outside user space or triggers a write fault.
pub fn copy_to_user(user_va: u64, src: &[u8]) -> Result<(), i64> {
    if src.is_empty() {
        return Ok(());
    }
    check_user_range(user_va, src.len())?;
    let rc: i64;
    // SAFETY: `src` is valid readable kernel memory; `sttrb` enforces EL0 write permissions
    // and a fault on the `sttrb` (label 1) is caught by the `.ex_table` entry, returning `-EFAULT`.
    unsafe {
        asm!(
            "4:",
            "ldrb {tmp:w}, [{src}], #1",
            "1:",
            "sttrb {tmp:w}, [{dst}]",
            "add {dst}, {dst}, #1",
            "subs {len}, {len}, #1",
            "b.ne 4b",
            "mov {rc}, #0",
            "b 3f",
            "2:",
            "mov {rc}, #-14",
            "3:",
            ".pushsection .ex_table, \"a\"",
            ".balign 8",
            ".quad 1b",
            ".quad 2b",
            ".popsection",
            dst = inout(reg) user_va => _,
            src = inout(reg) src.as_ptr() => _,
            len = inout(reg) src.len() => _,
            tmp = out(reg) _,
            rc = out(reg) rc,
            options(nostack),
        );
    }
    if rc == 0 { Ok(()) } else { Err(rc) }
}

/// Read a fixed-size byte array from EL0 virtual address `user_va`.
///
/// # Errors
/// Returns `-EFAULT` on invalid or unmapped user memory.
pub fn read_user_bytes<const N: usize>(user_va: u64) -> Result<[u8; N], i64> {
    let mut buf = [0u8; N];
    copy_from_user(&mut buf, user_va)?;
    Ok(buf)
}

/// Read a NUL-terminated UTF-8 string from EL0 virtual address `user_va`.
///
/// # Errors
/// Returns `-EFAULT` or `-EINVAL` if unreadable, unterminated, or invalid UTF-8.
pub fn read_cstr(user_va: u64, max_len: usize) -> Result<String, i64> {
    let mut bytes = Vec::new();
    for offset in 0..max_len {
        let mut ch = [0u8; 1];
        copy_from_user(
            &mut ch,
            user_va.checked_add(offset as u64).ok_or(-errno::EFAULT)?,
        )?;
        if ch[0] == 0 {
            return String::from_utf8(bytes).map_err(|_| -errno::EINVAL);
        }
        bytes.push(ch[0]);
    }
    Err(-errno::EINVAL)
}

/// Read a NULL-terminated array of C string pointers (`argv` / `envp`) from EL0.
///
/// # Errors
/// Returns `-EFAULT` or `-EINVAL` on invalid pointers or excessive counts.
pub fn read_cstr_array(
    array_va: u64,
    max_items: usize,
    max_str_len: usize,
) -> Result<Vec<String>, i64> {
    let mut out = Vec::new();
    if array_va == 0 {
        return Ok(out);
    }
    for idx in 0..max_items {
        let ptr_va = array_va
            .checked_add((idx * 8) as u64)
            .ok_or(-errno::EFAULT)?;
        let raw = read_user_bytes::<8>(ptr_va)?;
        let str_va = u64::from_le_bytes(raw);
        if str_va == 0 {
            return Ok(out);
        }
        out.push(read_cstr(str_va, max_str_len)?);
    }
    Err(-errno::EINVAL)
}

/// Copy a `#[repr(C)]` plain-old-data value into EL0 virtual address `user_va`.
///
/// # Errors
/// Returns `-EFAULT` on invalid or unmapped user memory.
pub fn write_pod<T: Copy>(user_va: u64, value: &T) -> Result<(), i64> {
    let len = core::mem::size_of::<T>();
    // SAFETY: `T: Copy` and `&T` points to `len` initialized bytes for the duration of `copy_to_user`.
    let bytes = unsafe { core::slice::from_raw_parts((&raw const *value).cast::<u8>(), len) };
    copy_to_user(user_va, bytes)
}

/// Read a `#[repr(C)]` plain-old-data value from EL0 virtual address `user_va`.
///
/// # Errors
/// Returns `-EFAULT` on invalid or unmapped user memory.
pub fn read_pod<T: Copy>(user_va: u64) -> Result<T, i64> {
    let mut uninit = core::mem::MaybeUninit::<T>::zeroed();
    let len = core::mem::size_of::<T>();
    // SAFETY: `uninit` is zeroed writable kernel storage of `len` bytes.
    let bytes = unsafe { core::slice::from_raw_parts_mut(uninit.as_mut_ptr().cast::<u8>(), len) };
    copy_from_user(bytes, user_va)?;
    // SAFETY: `T` is plain-old-data (`Copy`) and `bytes` was fully initialized from user memory.
    Ok(unsafe { uninit.assume_init() })
}
