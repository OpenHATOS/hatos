//! Linux `AArch64` system call dispatch (`svc #0`, syscall number in `x8`, args in `x0..x5`).

mod fs;
mod ipc;

use crate::{
    arch::{self, exceptions::TrapFrame, uaccess},
    drivers, kprintln, sched,
};
use alloc::vec;
use kernel_core::{
    abi::{RLimit64, Timespec, errno, map_flags, nr, proc},
    vfs::normalize_path,
};

/// Dispatch an `AArch64` Linux syscall invoked from EL0, writing the return value into `frame.regs[0]`.
#[expect(
    clippy::too_many_lines,
    reason = "Flat Linux syscall dispatch table is clearest as a single match"
)]
pub fn dispatch(frame: &mut TrapFrame) {
    let syscall_nr = frame.regs[8];
    let args = [
        frame.regs[0],
        frame.regs[1],
        frame.regs[2],
        frame.regs[3],
        frame.regs[4],
        frame.regs[5],
    ];

    if syscall_nr == nr::EXECVE {
        if let Err(err) = sys_execve(frame, args[0], args[1], args[2]) {
            frame.regs[0] = err.cast_unsigned();
        }
        return;
    }

    let ret = match syscall_nr {
        nr::OPENAT => fs::sys_openat(args[0], args[1], args[2], args[3]),
        nr::CLOSE => fs::sys_close(args[0]),
        nr::READ => fs::sys_read(args[0], args[1], args[2]),
        nr::WRITE => fs::sys_write(args[0], args[1], args[2]),
        nr::READV => fs::sys_readv(args[0], args[1], args[2]),
        nr::WRITEV => fs::sys_writev(args[0], args[1], args[2]),
        nr::PREAD64 => fs::sys_pread64(args[0], args[1], args[2], args[3]),
        nr::PWRITE64 => fs::sys_pwrite64(args[0], args[1], args[2], args[3]),
        nr::LSEEK => fs::sys_lseek(args[0], args[1], args[2]),
        nr::FTRUNCATE => fs::sys_ftruncate(args[0], args[1]),
        nr::FSTAT => fs::sys_fstat(args[0], args[1]),
        nr::NEWFSTATAT => fs::sys_newfstatat(args[0], args[1], args[2], args[3]),
        nr::STATX => -errno::ENOSYS,
        nr::STATFS => fs::sys_statfs(args[0], args[1]),
        nr::GETDENTS64 => fs::sys_getdents64(args[0], args[1], args[2]),
        nr::MKDIRAT => fs::sys_mkdirat(args[0], args[1], args[2]),
        nr::UNLINKAT => fs::sys_unlinkat(args[0], args[1], args[2]),
        nr::FCHMODAT => fs::sys_fchmodat(args[0], args[1], args[2]),
        nr::GETCWD => fs::sys_getcwd(args[0], args[1]),
        nr::CHDIR => fs::sys_chdir(args[0]),
        nr::READLINKAT => fs::sys_readlinkat(args[0], args[1], args[2], args[3]),
        nr::MOUNT => fs::sys_mount(args[0], args[1], args[2], args[3], args[4]),
        nr::DUP => fs::sys_dup(args[0]),
        nr::DUP3 => fs::sys_dup3(args[0], args[1], args[2]),
        nr::FCNTL => fs::sys_fcntl(args[0], args[1], args[2]),
        nr::IOCTL => fs::sys_ioctl(args[0], args[1], args[2]),
        nr::PIPE2 => ipc::sys_pipe2(args[0], args[1]),
        nr::PPOLL => ipc::sys_ppoll(args[0], args[1], args[2]),
        nr::SOCKET => ipc::sys_socket(args[0], args[1]),
        nr::SOCKETPAIR => ipc::sys_socketpair(args[0], args[1], args[3]),
        nr::BIND => ipc::sys_bind(args[0], args[1], args[2]),
        nr::LISTEN => ipc::sys_listen(args[0]),
        nr::ACCEPT => ipc::sys_accept4(args[0], args[1], args[2], 0),
        nr::ACCEPT4 => ipc::sys_accept4(args[0], args[1], args[2], args[3]),
        nr::CONNECT => ipc::sys_connect(args[0], args[1], args[2]),
        nr::GETSOCKNAME => ipc::sys_getsockname(args[0], args[1], args[2]),
        nr::GETPEERNAME => ipc::sys_getpeername(args[0], args[1], args[2]),
        nr::SENDTO => ipc::sys_sendto(args[0], args[1], args[2], args[3], args[4], args[5]),
        nr::RECVFROM => ipc::sys_recvfrom(args[0], args[1], args[2], args[3], args[4], args[5]),
        nr::SETSOCKOPT => ipc::sys_setsockopt(args[0], args[1], args[2], args[3], args[4]),
        nr::GETSOCKOPT => ipc::sys_getsockopt(args[0], args[1], args[2], args[3], args[4]),
        nr::SHUTDOWN => ipc::sys_shutdown(args[0]),
        nr::BRK => sys_brk(args[0]),
        nr::MMAP => sys_mmap(args[0], args[1], args[2], args[3]),
        nr::MUNMAP => sys_munmap(args[0], args[1]),
        nr::MPROTECT => sys_mprotect(args[0], args[1], args[2]),
        nr::CLONE => sys_clone(frame, args[0], args[1], args[2], args[3], args[4]),
        nr::WAIT4 => sys_wait4(args[0], args[1], args[2]),
        nr::KILL => sys_kill(args[0], args[1]),
        nr::TKILL | nr::TGKILL => sys_tgkill(args[0], args[1]),
        nr::SETPGID => sys_setpgid(args[0], args[1]),
        nr::GETPGID => sys_getpgid(args[0]),
        nr::SETSID => sched::setsid().map_or_else(|e| e, i64::from),
        nr::GETPID => sched::with_current(|t| i64::from(t.tgid)).unwrap_or(0),
        nr::GETTID => i64::from(sched::current_pid()),
        nr::GETPPID => sched::with_current(|t| i64::from(t.ppid)).unwrap_or(0),
        nr::SET_TID_ADDRESS => sys_set_tid_address(args[0]),
        nr::NANOSLEEP => sys_nanosleep(args[0]),
        nr::CLOCK_NANOSLEEP => sys_clock_nanosleep(args[1], args[2]),
        nr::CLOCK_SETTIME => sys_clock_settime(args[0], args[1]),
        nr::CLOCK_GETTIME => sys_clock_gettime(args[0], args[1]),
        nr::FUTEX => sys_futex(args[0], args[1], args[2], args[3]),
        nr::SCHED_YIELD => {
            sched::yield_now();
            0
        }
        nr::SCHED_GETAFFINITY => sys_sched_getaffinity(args[1], args[2]),
        nr::PRLIMIT64 => sys_prlimit64(args[1], args[3]),
        nr::GETRANDOM => sys_getrandom(args[0], args[1]),
        nr::UMASK => 0o022,
        nr::FCHMOD
        | nr::SYNC
        | nr::PRCTL
        | nr::MADVISE
        | nr::SET_ROBUST_LIST
        | nr::RT_SIGACTION
        | nr::RT_SIGPROCMASK
        | nr::SIGALTSTACK
        | nr::GETUID
        | nr::GETEUID
        | nr::GETGID
        | nr::GETEGID => 0,
        nr::EXIT | nr::EXIT_GROUP => {
            #[expect(
                clippy::cast_possible_truncation,
                reason = "Linux exit status uses low 8 bits"
            )]
            let code = (args[0] as i32) & 0xff;
            sched::exit_current(code << 8)
        }
        nr::REBOOT => {
            const LINUX_REBOOT_CMD_RESTART: u64 = 0x0123_4567;
            const LINUX_REBOOT_CMD_RESTART2: u64 = 0xa1b2_c3d4;
            let cmd = args[2] & 0xffff_ffff;
            if cmd == LINUX_REBOOT_CMD_RESTART || cmd == LINUX_REBOOT_CMD_RESTART2 {
                kprintln!("HATOS-kernel: rebooting via BCM2835 watchdog");
                drivers::watchdog::reboot()
            }
            kprintln!("HATOS-kernel: poweroff/halt requested; halting");
            arch::halt_forever()
        }
        _ => {
            kprintln!(
                "syscall: unimplemented pid={} nr={syscall_nr} args=[{:#x}, {:#x}, {:#x}, {:#x}]",
                sched::current_pid(),
                args[0],
                args[1],
                args[2],
                args[3]
            );
            -errno::ENOSYS
        }
    };
    frame.regs[0] = ret.cast_unsigned();
}

fn sys_brk(addr: u64) -> i64 {
    let Some(vm) = sched::current_vm() else {
        return -errno::ENOMEM;
    };
    vm.lock().set_brk(addr).cast_signed()
}

fn sys_mmap(addr: u64, len: u64, prot: u64, flags: u64) -> i64 {
    if (flags & map_flags::ANONYMOUS) == 0 {
        return -errno::ENOSYS;
    }
    let fixed = (flags & map_flags::FIXED) != 0;
    let Some(vm) = sched::current_vm() else {
        return -errno::ENOMEM;
    };
    vm.lock()
        .mmap_anon(addr, len, prot, fixed)
        .map_or(-errno::ENOMEM, u64::cast_signed)
}

fn sys_munmap(addr: u64, len: u64) -> i64 {
    if let Some(vm) = sched::current_vm() {
        vm.lock().munmap(addr, len);
    }
    0
}

fn sys_mprotect(addr: u64, len: u64, prot: u64) -> i64 {
    if let Some(vm) = sched::current_vm() {
        vm.lock().mprotect(addr, len, prot);
    }
    0
}

fn sys_clone(frame: &TrapFrame, flags: u64, stack: u64, ptid: u64, tls: u64, ctid: u64) -> i64 {
    sched::clone_current(frame, flags, stack, ptid, tls, ctid).map_or_else(|e| e, i64::from)
}

fn sys_execve(frame: &mut TrapFrame, path_va: u64, argv_va: u64, envp_va: u64) -> Result<(), i64> {
    let raw_path = uaccess::read_cstr(path_va, 4096)?;
    let cwd = sched::with_current(|t| t.cwd.clone()).unwrap_or_else(|| "/".into());
    let abs = normalize_path(&cwd, &raw_path);
    let argv = uaccess::read_cstr_array(argv_va, 64, 4096)?;
    let envp = uaccess::read_cstr_array(envp_va, 64, 4096)?;
    sched::exec_current(frame, &abs, &argv, &envp)
}

fn sys_wait4(pid: u64, wstatus_va: u64, options: u64) -> i64 {
    #[expect(
        clippy::cast_possible_truncation,
        reason = "Linux wait4 pid is a signed 32-bit int"
    )]
    let target = pid as i32;
    let wnohang = (options & proc::WNOHANG) != 0;
    match sched::wait4(target, wnohang) {
        Ok(Some((child_pid, status))) => {
            if wstatus_va != 0
                && let Err(err) = uaccess::copy_to_user(wstatus_va, &status.to_le_bytes())
            {
                return err;
            }
            i64::from(child_pid)
        }
        Ok(None) => 0,
        Err(e) => e,
    }
}

fn sys_kill(pid: u64, sig: u64) -> i64 {
    #[expect(
        clippy::cast_possible_truncation,
        reason = "Linux kill pid/sig are 32-bit values"
    )]
    let (target, sig_u32) = (pid as i32, sig as u32);
    sched::kill(target, sig_u32).map_or_else(|e| e, |()| 0)
}

fn sys_tgkill(tid: u64, sig: u64) -> i64 {
    #[expect(
        clippy::cast_possible_truncation,
        reason = "Linux tid/sig are 32-bit values"
    )]
    let (target, sig_u32) = (tid as i32, sig as u32);
    sched::kill(target, sig_u32).map_or_else(|e| e, |()| 0)
}

fn sys_setpgid(target: u64, group: u64) -> i64 {
    #[expect(
        clippy::cast_possible_truncation,
        reason = "Linux pid/pgid are 32-bit values"
    )]
    let (t, g) = (target as u32, group as u32);
    sched::setpgid(t, g).map_or_else(|e| e, |()| 0)
}

fn sys_getpgid(pid: u64) -> i64 {
    #[expect(
        clippy::cast_possible_truncation,
        reason = "Linux pid is a 32-bit value"
    )]
    let p = pid as u32;
    sched::getpgid(p).map_or_else(|e| e, i64::from)
}

fn sys_set_tid_address(tidptr: u64) -> i64 {
    sched::with_current_mut(|t| t.clear_child_tid = tidptr);
    i64::from(sched::current_pid())
}

fn sys_nanosleep(req_va: u64) -> i64 {
    let Ok(raw) = uaccess::read_user_bytes::<16>(req_va) else {
        return -errno::EFAULT;
    };
    let sec = i64::from_le_bytes(raw[0..8].try_into().unwrap_or_default());
    let nsec = i64::from_le_bytes(raw[8..16].try_into().unwrap_or_default());
    if sec < 0 || !(0..1_000_000_000).contains(&nsec) {
        return -errno::EINVAL;
    }
    let dur = sec
        .cast_unsigned()
        .saturating_mul(1_000_000_000)
        .saturating_add(nsec.cast_unsigned());
    sched::sleep_ns(dur);
    0
}

fn sys_clock_nanosleep(flags: u64, req_va: u64) -> i64 {
    let Ok(raw) = uaccess::read_user_bytes::<16>(req_va) else {
        return -errno::EFAULT;
    };
    let sec = i64::from_le_bytes(raw[0..8].try_into().unwrap_or_default());
    let nsec = i64::from_le_bytes(raw[8..16].try_into().unwrap_or_default());
    if sec < 0 || !(0..1_000_000_000).contains(&nsec) {
        return -errno::EINVAL;
    }
    let target = sec
        .cast_unsigned()
        .saturating_mul(1_000_000_000)
        .saturating_add(nsec.cast_unsigned());
    let dur = if (flags & 1) != 0 {
        // TIMER_ABSTIME
        target.saturating_sub(drivers::timer::uptime_ns())
    } else {
        target
    };
    if dur > 0 {
        sched::sleep_ns(dur);
    }
    0
}

fn sys_futex(uaddr: u64, op: u64, val: u64, timeout_va: u64) -> i64 {
    let cmd = op & 0x7f;
    match cmd {
        0 | 9 => {
            // FUTEX_WAIT / FUTEX_WAIT_BITSET
            let Ok(raw) = uaccess::read_user_bytes::<4>(uaddr) else {
                return -errno::EFAULT;
            };
            let expected = val & 0xffff_ffff;
            if u64::from(u32::from_le_bytes(raw)) != expected {
                return -errno::EAGAIN;
            }
            let deadline = if timeout_va != 0
                && let Ok(t) = uaccess::read_user_bytes::<16>(timeout_va)
            {
                let sec = i64::from_le_bytes(t[0..8].try_into().unwrap_or_default());
                let nsec = i64::from_le_bytes(t[8..16].try_into().unwrap_or_default());
                let dur = sec
                    .max(0)
                    .cast_unsigned()
                    .saturating_mul(1_000_000_000)
                    .saturating_add(nsec.max(0).cast_unsigned());
                Some(if cmd == 9 {
                    dur
                } else {
                    drivers::timer::uptime_ns().saturating_add(dur)
                })
            } else {
                None
            };
            loop {
                sched::check_pending_signals();
                let Ok(now_raw) = uaccess::read_user_bytes::<4>(uaddr) else {
                    return -errno::EFAULT;
                };
                if u64::from(u32::from_le_bytes(now_raw)) != expected {
                    return 0;
                }
                if let Some(end) = deadline
                    && drivers::timer::uptime_ns() >= end
                {
                    return -errno::ETIMEDOUT;
                }
                sched::sleep_ns(2_000_000);
            }
        }
        1 | 10 => 1, // FUTEX_WAKE / FUTEX_WAKE_BITSET
        _ => -errno::ENOSYS,
    }
}

fn sys_prlimit64(resource: u64, old_limit_va: u64) -> i64 {
    if old_limit_va == 0 {
        return 0;
    }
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
    uaccess::write_pod(old_limit_va, &limit).map_or_else(|e| e, |()| 0)
}

fn sys_sched_getaffinity(cpusetsize: u64, mask_va: u64) -> i64 {
    if usize::try_from(cpusetsize).unwrap_or(0) < 8 {
        return -errno::EINVAL;
    }
    let online = arch::smp::online_count().clamp(1, 64);
    let mask = (1u64 << online) - 1;
    uaccess::copy_to_user(mask_va, &mask.to_le_bytes()).map_or_else(|e| e, |()| 8)
}

fn sys_clock_settime(clock_id: u64, tp_va: u64) -> i64 {
    let Ok(raw) = uaccess::read_user_bytes::<16>(tp_va) else {
        return -errno::EFAULT;
    };
    let sec = i64::from_le_bytes(raw[0..8].try_into().unwrap_or_default());
    let nsec = i64::from_le_bytes(raw[8..16].try_into().unwrap_or_default());
    if sec < 0 || !(0..1_000_000_000).contains(&nsec) {
        return -errno::EINVAL;
    }
    if clock_id == 0 {
        let unix_ns = sec
            .cast_unsigned()
            .saturating_mul(1_000_000_000)
            .saturating_add(nsec.cast_unsigned());
        drivers::timer::set_realtime_ns(unix_ns);
    }
    0
}

fn sys_clock_gettime(clock_id: u64, tp_va: u64) -> i64 {
    let ns = if clock_id == 0 {
        drivers::timer::realtime_ns()
    } else {
        drivers::timer::uptime_ns()
    };
    let ts = Timespec {
        tv_sec: (ns / 1_000_000_000).cast_signed(),
        tv_nsec: (ns % 1_000_000_000).cast_signed(),
    };
    uaccess::write_pod(tp_va, &ts).map_or_else(|e| e, |()| 0)
}

fn sys_getrandom(buf_va: u64, len: u64) -> i64 {
    let count = usize::try_from(len).unwrap_or(0).min(4096);
    let mut tmp = vec![0u8; count];
    drivers::rng::fill_bytes(&mut tmp);
    uaccess::copy_to_user(buf_va, &tmp)
        .map_or_else(|e| e, |()| i64::try_from(count).unwrap_or(i64::MAX))
}
