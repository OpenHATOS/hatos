//! Per-thread GS base for `arch_prctl(2)` (contract K15, ADR 0007).
//!
//! While kernel code runs, `IA32_GS_BASE` holds the calling thread's user GS base.
//! `IA32_KERNEL_GS_BASE` holds the per-CPU pointer, and only the `swapgs` pairs in the entry
//! paths read it (`syscall_stack!` in `user.rs`, `finish` in `parallel.rs`). So the dispatcher
//! saves and restores the base as it does the FS base, and `iretq` returns it to user code.
//! User code cannot change the base directly, because `CR4.FSGSBASE` stays clear.

use super::{user_buffer, write_msr};
use core::arch::asm;
use kernel_core::{abi::errno, thread_base};

/// `IA32_GS_BASE`: the GS base that user code sees.
const IA32_GS_BASE: u32 = 0xc000_0101;
/// `CR4.FSGSBASE`: lets user code use `WRGSBASE`. Kept clear on every CPU.
const CR4_FSGSBASE: u64 = 1 << 16;

/// Reads the calling thread's GS base. Only kernel code calls it, where `IA32_GS_BASE` holds
/// that base (see the module comment).
pub(super) fn read() -> u64 {
    let (low, high): (u32, u32);
    // SAFETY: CPL0 reads an architectural MSR that every x86-64 CPU implements.
    unsafe {
        asm!("rdmsr", in("ecx") IA32_GS_BASE, out("eax") low, out("edx") high, options(nostack, nomem))
    };
    (u64::from(high) << 32) | u64::from(low)
}

/// Installs `base` as the GS base of the thread that this CPU runs next.
///
/// # Safety
///
/// `base` must be 0 or a canonical user address below `TASK_SIZE_MAX`. A non-canonical value
/// makes `WRMSR` fault in the kernel.
pub(super) unsafe fn write(base: u64) {
    // SAFETY: The caller passes a canonical address, so the MSR write cannot fault.
    unsafe { write_msr(IA32_GS_BASE, base) };
}

/// Clears `CR4.FSGSBASE` on this CPU. Then user code cannot change the GS base with `WRGSBASE`,
/// and only `arch_prctl` and the dispatcher's save and restore change it.
pub(super) fn forbid_user_writes() {
    let cr4: u64;
    // SAFETY: CPL0 reads and rewrites CR4 with only the FSGSBASE bit cleared. The other bits
    // keep their values, so paging and the other features are not affected.
    unsafe {
        asm!("mov {cr4}, cr4", cr4 = out(reg) cr4, options(nomem, nostack, preserves_flags));
        asm!("mov cr4, {cr4}", cr4 = in(reg) cr4 & !CR4_FSGSBASE, options(nomem, nostack));
    }
}

/// `arch_prctl(2)` for the GS base: `ARCH_SET_GS` and `ARCH_GET_GS`. The caller handles other
/// codes. A base at or above `TASK_SIZE_MAX` is `EPERM` (as in Linux), and the base is unchanged.
pub(super) fn arch_prctl(code: u64, address: u64) -> i64 {
    match code {
        thread_base::ARCH_SET_GS => {
            if !thread_base::gs_base_is_user(address) {
                return -errno::EPERM;
            }
            // SAFETY: The address is below TASK_SIZE_MAX, so it is canonical, as `write` requires.
            unsafe { write(address) };
            0
        }
        thread_base::ARCH_GET_GS => {
            let Some(output) = user_buffer(address, size_of::<u64>(), true) else {
                return -errno::EFAULT;
            };
            let base = read();
            // SAFETY: user_buffer checked that the eight bytes are writable in the active space.
            unsafe { output.cast::<u64>().write_unaligned(base) };
            0
        }
        _ => -errno::EINVAL,
    }
}
