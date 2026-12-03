//! Linux `AArch64` system call dispatch (`svc #0`, syscall number in `x8`, args in `x0..x5`).

use crate::{
    arch::{self, uaccess},
    drivers::{self, pl011::Console},
    kprintln,
    mm::vm::VmSpace,
    sync::IrqSpinLock,
};
use alloc::vec;
use kernel_core::abi::{IoVec, RLimit64, Timespec, errno, map_flags, nr};

/// Active EL0 address space (replaced by per-process scheduler state in Phase 2).
static ACTIVE_VM: IrqSpinLock<Option<VmSpace>> = IrqSpinLock::new(None);

/// Install the active user [`VmSpace`] before entering EL0.
pub fn install_active_vm(vm: VmSpace) {
    vm.activate();
    *ACTIVE_VM.lock() = Some(vm);
}

/// Dispatch an `AArch64` Linux syscall invoked from EL0.
pub fn dispatch(syscall_nr: u64, args: [u64; 6]) -> i64 {
    match syscall_nr {
        nr::WRITE => sys_write(args[0], args[1], args[2]),
        nr::WRITEV => sys_writev(args[0], args[1], args[2]),
        nr::PPOLL => sys_ppoll(args[0], args[1]),
        nr::IOCTL => -errno::ENOTTY,
        nr::BRK => sys_brk(args[0]),
        nr::MMAP => sys_mmap(args[0], args[1], args[2], args[3], args[4], args[5]),
        nr::MUNMAP => sys_munmap(args[0], args[1]),
        nr::MPROTECT => sys_mprotect(args[0], args[1], args[2]),
        nr::MADVISE
        | nr::SET_ROBUST_LIST
        | nr::RT_SIGACTION
        | nr::RT_SIGPROCMASK
        | nr::SIGALTSTACK
        | nr::GETPPID
        | nr::GETUID
        | nr::GETEUID
        | nr::GETGID
        | nr::GETEGID => 0,
        nr::SET_TID_ADDRESS | nr::GETPID | nr::GETTID => 1,
        nr::PRLIMIT64 => sys_prlimit64(args[0], args[1], args[2], args[3]),
        nr::SCHED_GETAFFINITY => sys_sched_getaffinity(args[1], args[2]),
        nr::CLOCK_GETTIME => sys_clock_gettime(args[0], args[1]),
        nr::GETRANDOM => sys_getrandom(args[0], args[1]),
        nr::EXIT | nr::EXIT_GROUP => {
            let status = args[0];
            kprintln!("el0: process exited with status {status}");
            if status == 0 {
                kprintln!("HATOS-kernel Phase 1B EL0 boot OK");
            }
            arch::halt_forever()
        }
        _ => {
            kprintln!(
                "syscall: unimplemented nr={syscall_nr} args=[{:#x}, {:#x}, {:#x}, {:#x}]",
                args[0],
                args[1],
                args[2],
                args[3]
            );
            -errno::ENOSYS
        }
    }
}

fn write_console_bytes(data: &[u8]) {
    let mut console = drivers::pl011::CONSOLE.lock();
    for &byte in data {
        if byte == b'\n' {
            console.write_byte(b'\r');
        }
        console.write_byte(byte);
    }
}

fn sys_write(fd: u64, buf_va: u64, count: u64) -> i64 {
    if fd != 1 && fd != 2 {
        return -errno::EBADF;
    }
    let len = usize::try_from(count).unwrap_or(usize::MAX).min(64 * 1024);
    let mut kernel_buf = vec![0u8; len];
    if let Err(err) = uaccess::copy_from_user(&mut kernel_buf, buf_va) {
        return err;
    }
    write_console_bytes(&kernel_buf);
    i64::try_from(len).unwrap_or(i64::MAX)
}

fn sys_writev(fd: u64, iov_va: u64, iovcnt: u64) -> i64 {
    if fd != 1 && fd != 2 {
        return -errno::EBADF;
    }
    let count = usize::try_from(iovcnt).unwrap_or(0).min(1024);
    let mut total = 0i64;
    for idx in 0..count {
        let entry_va = iov_va.saturating_add((idx * core::mem::size_of::<IoVec>()) as u64);
        let Ok(raw) = uaccess::read_user_bytes::<16>(entry_va) else {
            return -errno::EFAULT;
        };
        let iov = IoVec {
            base: u64::from_le_bytes(raw[0..8].try_into().unwrap_or_default()),
            len: u64::from_le_bytes(raw[8..16].try_into().unwrap_or_default()),
        };
        if iov.len == 0 {
            continue;
        }
        let written = sys_write(fd, iov.base, iov.len);
        if written < 0 {
            return written;
        }
        total = total.saturating_add(written);
    }
    total
}

fn sys_ppoll(fds_va: u64, nfds: u64) -> i64 {
    // Each `struct pollfd` is 8 bytes: { fd: i32, events: i16, revents: i16 }.
    let count = usize::try_from(nfds).unwrap_or(0).min(1024);
    let mut ready = 0i64;
    for idx in 0..count {
        let entry_va = fds_va.saturating_add((idx * 8) as u64);
        let Ok(mut raw) = uaccess::read_user_bytes::<8>(entry_va) else {
            return -errno::EFAULT;
        };
        let fd = i32::from_le_bytes(raw[0..4].try_into().unwrap_or_default());
        let events = i16::from_le_bytes(raw[4..6].try_into().unwrap_or_default());
        let revents: i16 = if (0..=2).contains(&fd) {
            events & 0x0004 // POLLOUT ready on stdio
        } else {
            0x0020 // POLLNVAL for closed descriptors
        };
        if revents != 0 {
            ready += 1;
        }
        raw[6..8].copy_from_slice(&revents.to_le_bytes());
        if let Err(err) = uaccess::copy_to_user(entry_va, &raw) {
            return err;
        }
    }
    ready
}

fn sys_brk(addr: u64) -> i64 {
    let mut guard = ACTIVE_VM.lock();
    let Some(vm) = guard.as_mut() else {
        return -errno::ENOMEM;
    };
    vm.set_brk(addr).cast_signed()
}

fn sys_mmap(addr: u64, len: u64, prot: u64, flags: u64, _fd: u64, _off: u64) -> i64 {
    if (flags & map_flags::ANONYMOUS) == 0 {
        return -errno::ENOSYS;
    }
    let fixed = (flags & map_flags::FIXED) != 0;
    let mut guard = ACTIVE_VM.lock();
    let Some(vm) = guard.as_mut() else {
        return -errno::ENOMEM;
    };
    vm.mmap_anon(addr, len, prot, fixed)
        .map_or(-errno::ENOMEM, u64::cast_signed)
}

fn sys_munmap(addr: u64, len: u64) -> i64 {
    if let Some(vm) = ACTIVE_VM.lock().as_mut() {
        vm.munmap(addr, len);
    }
    0
}

fn sys_mprotect(addr: u64, len: u64, prot: u64) -> i64 {
    if let Some(vm) = ACTIVE_VM.lock().as_mut() {
        vm.mprotect(addr, len, prot);
    }
    0
}

fn sys_prlimit64(_pid: u64, resource: u64, _new_limit: u64, old_limit_va: u64) -> i64 {
    if old_limit_va == 0 {
        return 0;
    }
    // RLIMIT_STACK = 3 (256 KiB), RLIMIT_NOFILE = 7 (1024), others generous default.
    let limit = match resource {
        3 => RLimit64 {
            rlim_cur: 256 * 1024,
            rlim_max: 8 * 1024 * 1024,
        },
        7 => RLimit64 {
            rlim_cur: 1024,
            rlim_max: 4096,
        },
        _ => RLimit64 {
            rlim_cur: u64::MAX,
            rlim_max: u64::MAX,
        },
    };
    let mut bytes = [0u8; 16];
    bytes[0..8].copy_from_slice(&limit.rlim_cur.to_le_bytes());
    bytes[8..16].copy_from_slice(&limit.rlim_max.to_le_bytes());
    uaccess::copy_to_user(old_limit_va, &bytes).map_or_else(|e| e, |()| 0)
}

fn sys_sched_getaffinity(cpusetsize: u64, mask_va: u64) -> i64 {
    let size = usize::try_from(cpusetsize).unwrap_or(0);
    if size < 8 {
        return -errno::EINVAL;
    }
    let online = arch::smp::online_count().clamp(1, 64);
    let mask = (1u64 << online) - 1;
    let mut buf = [0u8; 8];
    buf.copy_from_slice(&mask.to_le_bytes());
    uaccess::copy_to_user(mask_va, &buf).map_or_else(|e| e, |()| 8)
}

fn sys_clock_gettime(_clock_id: u64, tp_va: u64) -> i64 {
    let ns = drivers::timer::uptime_ns();
    let ts = Timespec {
        tv_sec: (ns / 1_000_000_000).cast_signed(),
        tv_nsec: (ns % 1_000_000_000).cast_signed(),
    };
    let mut bytes = [0u8; 16];
    bytes[0..8].copy_from_slice(&ts.tv_sec.to_le_bytes());
    bytes[8..16].copy_from_slice(&ts.tv_nsec.to_le_bytes());
    uaccess::copy_to_user(tp_va, &bytes).map_or_else(|e| e, |()| 0)
}

fn sys_getrandom(buf_va: u64, len: u64) -> i64 {
    let count = usize::try_from(len).unwrap_or(0).min(4096);
    let mut tmp = vec![0u8; count];
    drivers::rng::fill_bytes(&mut tmp);
    uaccess::copy_to_user(buf_va, &tmp)
        .map_or_else(|e| e, |()| i64::try_from(count).unwrap_or(i64::MAX))
}
