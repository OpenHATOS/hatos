//! Linux `AArch64` system call dispatch (`svc #0`, syscall number in `x8`, args in `x0..x5`).

mod fs;
mod ipc;
mod resource;
mod timer;

use crate::{
    arch::{self, exceptions::TrapFrame, uaccess},
    drivers, kprintln, sched, vfs,
};
use alloc::vec;
use kernel_core::{
    abi::{KernelSigAction, SigInfo, Timespec, UtsName, clock_id, errno, map_flags, nr, rlimit},
    jobctl::{self, WaitEventFlags},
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
    if syscall_nr == nr::RT_SIGRETURN {
        sched::sigreturn(frame);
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
        nr::PREADV => fs::sys_preadv(args[0], args[1], args[2], args[3], args[4]),
        nr::PWRITEV => fs::sys_pwritev(args[0], args[1], args[2], args[3], args[4]),
        nr::LSEEK => fs::sys_lseek(args[0], args[1], args[2]),
        nr::TRUNCATE => fs::sys_truncate(args[0], args[1]),
        nr::FTRUNCATE => fs::sys_ftruncate(args[0], args[1]),
        nr::FALLOCATE => fs::sys_fallocate(args[0], args[1], args[2], args[3]),
        nr::FSTAT => fs::sys_fstat(args[0], args[1]),
        nr::NEWFSTATAT => fs::sys_newfstatat(args[0], args[1], args[2], args[3]),
        nr::STATX | nr::SPLICE | nr::COPY_FILE_RANGE | nr::PIDFD_OPEN | nr::CHROOT => {
            -errno::ENOSYS
        }
        nr::STATFS => fs::sys_statfs(args[0], args[1]),
        nr::FSTATFS => fs::sys_fstatfs(args[0], args[1]),
        nr::GETDENTS64 => fs::sys_getdents64(args[0], args[1], args[2]),
        nr::MKNODAT => fs::sys_mknodat(args[0], args[1], args[2], args[3]),
        nr::MKDIRAT => fs::sys_mkdirat(args[0], args[1], args[2]),
        nr::UNLINKAT => fs::sys_unlinkat(args[0], args[1], args[2]),
        nr::SYMLINKAT => fs::sys_symlinkat(args[0], args[1], args[2]),
        nr::LINKAT => fs::sys_linkat(args[0], args[1], args[2], args[3], args[4]),
        nr::RENAMEAT => fs::sys_renameat(args[0], args[1], args[2], args[3], 0),
        nr::RENAMEAT2 => fs::sys_renameat(args[0], args[1], args[2], args[3], args[4]),
        nr::FACCESSAT | nr::FACCESSAT2 => fs::sys_faccessat(args[0], args[1]),
        nr::FCHMOD => fs::sys_fchmod(args[0], args[1]),
        nr::FCHMODAT => fs::sys_fchmodat(args[0], args[1], args[2]),
        nr::GETCWD => fs::sys_getcwd(args[0], args[1]),
        nr::CHDIR => fs::sys_chdir(args[0]),
        nr::FCHDIR => fs::sys_fchdir(args[0]),
        nr::READLINKAT => fs::sys_readlinkat(args[0], args[1], args[2], args[3]),
        nr::UMOUNT2 => fs::sys_umount2(args[0], args[1]),
        nr::PIVOT_ROOT => fs::sys_pivot_root(args[0], args[1]),
        nr::MOUNT => fs::sys_mount(args[0], args[1], args[2], args[3], args[4]),
        nr::DUP => fs::sys_dup(args[0]),
        nr::DUP3 => fs::sys_dup3(args[0], args[1], args[2]),
        nr::FCNTL => fs::sys_fcntl(args[0], args[1], args[2]),
        nr::IOCTL => fs::sys_ioctl(args[0], args[1], args[2]),
        nr::FLOCK => fs::sys_flock(args[0], args[1]),
        nr::PIPE2 => ipc::sys_pipe2(args[0], args[1]),
        nr::EVENTFD2 => ipc::sys_eventfd2(args[0], args[1]),
        nr::EPOLL_CREATE1 => ipc::sys_epoll_create1(args[0]),
        nr::EPOLL_CTL => ipc::sys_epoll_ctl(args[0], args[1], args[2], args[3]),
        nr::EPOLL_PWAIT => ipc::sys_epoll_pwait(args[0], args[1], args[2], args[3]),
        nr::PSELECT6 => ipc::sys_pselect6(args[0], args[1], args[2], args[3], args[4], args[5]),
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
        nr::SHUTDOWN => ipc::sys_shutdown(args[0], args[1]),
        nr::SENDMSG => ipc::sys_sendmsg(args[0], args[1], args[2]),
        nr::RECVMSG => ipc::sys_recvmsg(args[0], args[1], args[2]),
        nr::SENDMMSG => ipc::sys_sendmmsg(args[0], args[1], args[2], args[3]),
        nr::RECVMMSG => ipc::sys_recvmmsg(args[0], args[1], args[2], args[3], args[4]),
        nr::BRK => sys_brk(args[0]),
        nr::MMAP => sys_mmap(args[0], args[1], args[2], args[3], args[4], args[5]),
        nr::MUNMAP => sys_munmap(args[0], args[1]),
        nr::MREMAP => sys_mremap(args[0], args[1], args[2], args[3], args[4]),
        nr::MPROTECT => sys_mprotect(args[0], args[1], args[2]),
        nr::CLONE => sys_clone(frame, args[0], args[1], args[2], args[3], args[4]),
        nr::WAIT4 => sys_wait4(args[0], args[1], args[2]),
        nr::WAITID => sys_waitid(args[0], args[1], args[2], args[3]),
        nr::KILL => sys_kill(args[0], args[1]),
        nr::TKILL | nr::TGKILL => sys_tgkill(args[0], args[1]),
        nr::RT_SIGSUSPEND => sys_rt_sigsuspend(args[0], args[1]),
        nr::RT_SIGACTION => sys_rt_sigaction(args[0], args[1], args[2]),
        nr::RT_SIGPROCMASK => sys_rt_sigprocmask(args[0], args[1], args[2]),
        nr::RT_SIGPENDING => sys_rt_sigpending(args[0], args[1]),
        nr::RT_SIGTIMEDWAIT => sys_rt_sigtimedwait(args[0], args[1], args[2], args[3]),
        nr::RT_SIGQUEUEINFO => sys_rt_sigqueueinfo(args[0], args[1], args[2]),
        nr::RT_TGSIGQUEUEINFO => sys_rt_tgsigqueueinfo(args[0], args[1], args[2], args[3]),
        nr::SETPGID => sys_setpgid(args[0], args[1]),
        nr::GETPGID => sys_getpgid(args[0]),
        nr::SETSID => sched::setsid().map_or_else(|e| e, i64::from),
        nr::UNAME => sys_uname(args[0]),
        nr::SYSINFO => sys_sysinfo(args[0]),
        nr::GETPID => sched::with_current(|t| i64::from(t.tgid)).unwrap_or(0),
        nr::GETTID => i64::from(sched::current_pid()),
        nr::GETPPID => sched::with_current(|t| i64::from(t.ppid)).unwrap_or(0),
        nr::SET_TID_ADDRESS => sys_set_tid_address(args[0]),
        nr::NANOSLEEP => sys_nanosleep(args[0]),
        nr::GETITIMER => timer::sys_getitimer(args[0], args[1]),
        nr::SETITIMER => timer::sys_setitimer(args[0], args[1], args[2]),
        nr::TIMER_CREATE => timer::sys_timer_create(args[0], args[1], args[2]),
        nr::TIMER_GETTIME => timer::sys_timer_gettime(args[0], args[1]),
        nr::TIMER_GETOVERRUN => timer::sys_timer_getoverrun(args[0]),
        nr::TIMER_SETTIME => timer::sys_timer_settime(args[0], args[1], args[2], args[3]),
        nr::TIMER_DELETE => timer::sys_timer_delete(args[0]),
        nr::CLOCK_NANOSLEEP => sys_clock_nanosleep(args[1], args[2]),
        nr::CLOCK_SETTIME => sys_clock_settime(args[0], args[1]),
        nr::CLOCK_GETTIME => sys_clock_gettime(args[0], args[1]),
        nr::CLOCK_GETRES => timer::sys_clock_getres(args[0], args[1]),
        nr::FUTEX => sys_futex(args[0], args[1], args[2], args[3]),
        nr::SCHED_YIELD => {
            sched::yield_now();
            0
        }
        nr::SCHED_SETPARAM => resource::sys_sched_setparam(args[0], args[1]),
        nr::SCHED_SETSCHEDULER => resource::sys_sched_setscheduler(args[0], args[1], args[2]),
        nr::SCHED_GETSCHEDULER => resource::sys_sched_getscheduler(args[0]),
        nr::SCHED_GETPARAM => resource::sys_sched_getparam(args[0], args[1]),
        nr::SCHED_GETAFFINITY => sys_sched_getaffinity(args[1], args[2]),
        nr::SCHED_GET_PRIORITY_MAX => resource::sys_sched_get_priority_max(args[0]),
        nr::SCHED_GET_PRIORITY_MIN => resource::sys_sched_get_priority_min(args[0]),
        nr::SCHED_RR_GET_INTERVAL => resource::sys_sched_rr_get_interval(args[0], args[1]),
        nr::SETPRIORITY => resource::sys_setpriority(args[0], args[1], args[2]),
        nr::GETPRIORITY => resource::sys_getpriority(args[0], args[1]),
        nr::TIMES => resource::sys_times(args[0]),
        nr::GETRUSAGE => resource::sys_getrusage(args[0], args[1]),
        nr::PRLIMIT64 => resource::sys_prlimit64(args[0], args[1], args[2], args[3]),
        nr::GETRANDOM => sys_getrandom(args[0], args[1], args[2]),
        nr::UMASK => sched::set_umask(args[0]),
        nr::SYNC => {
            crate::vfs::sync_all();
            0
        }
        nr::FSYNC | nr::FDATASYNC | nr::SYNCFS => fs::sys_fsync(args[0]),
        nr::UTIMENSAT => fs::sys_utimensat(args[0], args[1], args[2], args[3]),
        nr::FCHOWN
        | nr::FCHOWNAT
        | nr::FADVISE64
        | nr::PRCTL
        | nr::MADVISE
        | nr::MLOCK
        | nr::MUNLOCK
        | nr::SET_ROBUST_LIST
        | nr::SIGALTSTACK => 0,
        nr::GETUID => i64::from(sched::current_cred().uid),
        nr::GETEUID => i64::from(sched::current_cred().euid),
        nr::GETGID => i64::from(sched::current_cred().gid),
        nr::GETEGID => i64::from(sched::current_cred().egid),
        nr::SETUID => sys_setuid(args[0]),
        nr::SETGID => sys_setgid(args[0]),
        nr::SETREUID => sys_setreuid(args[0], args[1]),
        nr::SETREGID => sys_setregid(args[0], args[1]),
        nr::SETRESUID => sys_setresuid(args[0], args[1], args[2]),
        nr::SETRESGID => sys_setresgid(args[0], args[1], args[2]),
        nr::GETRESUID => sys_getresuid(args[0], args[1], args[2]),
        nr::GETRESGID => sys_getresgid(args[0], args[1], args[2]),
        nr::SETFSUID => sys_setfsuid(args[0]),
        nr::SETFSGID => sys_setfsgid(args[0]),
        nr::GETGROUPS => sys_getgroups(args[0], args[1]),
        nr::SETGROUPS => sys_setgroups(args[0], args[1]),
        nr::EXIT => {
            #[expect(
                clippy::cast_possible_truncation,
                reason = "Linux exit status uses low 8 bits"
            )]
            let code = (args[0] as i32) & 0xff;
            sched::exit_current(code << 8)
        }
        nr::EXIT_GROUP => {
            #[expect(
                clippy::cast_possible_truncation,
                reason = "Linux exit status uses low 8 bits"
            )]
            let code = (args[0] as i32) & 0xff;
            sched::exit_group(code << 8)
        }
        nr::SWAPON => fs::sys_swapon(args[0], args[1]),
        nr::SWAPOFF => fs::sys_swapoff(args[0]),
        nr::REBOOT => {
            if sched::current_cred().is_privileged(kernel_core::cred::CAP_SYS_BOOT) {
                const LINUX_REBOOT_CMD_RESTART: u64 = 0x0123_4567;
                const LINUX_REBOOT_CMD_RESTART2: u64 = 0xa1b2_c3d4;
                const LINUX_REBOOT_CMD_POWER_OFF: u64 = 0x4321_fedc;
                crate::vfs::sync_all();
                let cmd = args[2] & 0xffff_ffff;
                if cmd == LINUX_REBOOT_CMD_RESTART || cmd == LINUX_REBOOT_CMD_RESTART2 {
                    kprintln!("HATOS-kernel: rebooting via BCM2835 watchdog");
                    drivers::watchdog::reboot()
                }
                if cmd == LINUX_REBOOT_CMD_POWER_OFF {
                    kprintln!("HATOS-kernel: powering off");
                    drivers::watchdog::poweroff();
                }
                kprintln!("HATOS-kernel: halt requested; halting");
                arch::halt_forever()
            }
            -errno::EPERM
        }
        _ => -errno::ENOSYS,
    };
    frame.regs[0] = ret.cast_unsigned();
}

fn within_rlimit_as(vm: &crate::mm::vm::VmSpace, growth_bytes: u64) -> bool {
    let limit = sched::current_rlimit(rlimit::RLIMIT_AS).rlim_cur;
    if limit == rlimit::RLIM_INFINITY {
        return true;
    }
    let current_bytes = (vm.reserved_page_count() as u64).saturating_mul(4096);
    current_bytes.saturating_add(growth_bytes) <= limit
}

fn within_rlimit_as_for_range(
    vm: &crate::mm::vm::VmSpace,
    base: u64,
    end: u64,
    placement: kernel_core::pmap::MmapPlacement,
) -> bool {
    let aligned_len = end.saturating_sub(base);
    let replaced_bytes = if matches!(placement, kernel_core::pmap::MmapPlacement::Fixed) {
        (vm.count_pages_in(base, end) as u64).saturating_mul(4096)
    } else {
        0
    };
    within_rlimit_as(vm, aligned_len.saturating_sub(replaced_bytes))
}

fn sys_brk(addr: u64) -> i64 {
    let Some(vm) = sched::current_vm() else {
        return -errno::ENOMEM;
    };
    let mut vm_guard = vm.lock();
    let cur = vm_guard.set_brk(0);
    if addr > cur {
        let aligned_new = addr.checked_next_multiple_of(4096).unwrap_or(addr);
        if !within_rlimit_as(&vm_guard, aligned_new.saturating_sub(cur)) {
            return cur.cast_signed();
        }
    }
    vm_guard.set_brk(addr).cast_signed()
}

fn sys_mmap(addr: u64, len: u64, prot: u64, flags: u64, fd: u64, offset: u64) -> i64 {
    if let Err(e) = kernel_core::pmap::validate_mmap_stack_flags(flags) {
        return e;
    }
    let fixed = (flags & map_flags::FIXED) != 0;
    let Some(vm) = sched::current_vm() else {
        return -errno::ENOMEM;
    };
    if (flags & map_flags::ANONYMOUS) != 0 {
        let mut vm_guard = vm.lock();
        let aligned_len = len
            .max(1)
            .checked_next_multiple_of(4096)
            .unwrap_or(u64::MAX);
        let placement = if (flags & map_flags::FIXED_NOREPLACE) != 0 {
            kernel_core::pmap::MmapPlacement::FixedNoReplace
        } else if fixed {
            kernel_core::pmap::MmapPlacement::Fixed
        } else {
            kernel_core::pmap::MmapPlacement::Free { hint: addr }
        };
        if let Ok((base, end)) = vm_guard.validate_file_mmap_placement(addr, aligned_len, placement)
            && !within_rlimit_as_for_range(&vm_guard, base, end, placement)
        {
            return -errno::ENOMEM;
        }
        return vm_guard
            .mmap_anon(addr, len, prot, flags)
            .map_or_else(|e| e, u64::cast_signed);
    }
    let Ok(fd_i32) = i32::try_from(fd) else {
        return -errno::EBADF;
    };
    let Some(fds) = sched::current_fds() else {
        return -errno::EBADF;
    };
    let Some(file) = fds.lock().get(fd_i32).map(|entry| entry.file.clone()) else {
        return -errno::EBADF;
    };
    let backing = match vfs::mmap_backing(&file) {
        Ok(b) => b,
        Err(err) => return err,
    };
    match backing {
        vfs::MmapBacking::Framebuffer => {
            let Some(fb) = drivers::fb::info() else {
                return -errno::ENOENT;
            };
            if (offset & 0xfff) != 0 || len == 0 {
                return -errno::EINVAL;
            }
            let fb_pages_bytes = fb.size.next_multiple_of(4096) as u64;
            if offset.saturating_add(len) > fb_pages_bytes {
                return -errno::EINVAL;
            }
            for attempt in 0..2 {
                let result =
                    vm.lock()
                        .mmap_device(addr, len, fb.phys_addr + offset, prot, fixed, true);
                match result {
                    Ok(mapped) => return mapped.cast_signed(),
                    Err(crate::mm::vm::VmError::FrameExhausted)
                        if attempt == 0 && crate::mm::try_reclaim_frames(64) => {}
                    Err(err) => return err.into_errno(),
                }
            }
            -errno::ENOMEM
        }
        vfs::MmapBacking::Regular { size } => {
            sys_mmap_private_file(&vm, &file, addr, len, prot, flags, offset, size)
        }
    }
}

#[expect(
    clippy::too_many_arguments,
    reason = "Direct mirror of Linux 6-arg mmap plus resolved VM, file handle, and file size"
)]
fn sys_mmap_private_file(
    vm: &alloc::sync::Arc<crate::sync::IrqSpinLock<crate::mm::vm::VmSpace>>,
    file: &alloc::sync::Arc<vfs::OpenFile>,
    addr: u64,
    len: u64,
    prot: u64,
    flags: u64,
    offset: u64,
    file_size: u64,
) -> i64 {
    let acc_mode = file.status_flags.lock().get() & kernel_core::abi::open_flags::O_ACCMODE;
    let plan = match kernel_core::pmap::validate_file_mmap(kernel_core::pmap::FileMmapRequest {
        addr_hint: addr,
        len,
        prot_bits: prot,
        flags,
        offset,
        page_size: kernel_core::frame::PAGE_SIZE as u64,
        open_acc_mode: acc_mode,
        file_size,
    }) {
        Ok(p) => p,
        Err(err) => return err,
    };
    // Fail fast on RLIMIT_AS or invalid/occupied placement before staging frames or reading I/O.
    {
        let vm_guard = vm.lock();
        let (base, end) =
            match vm_guard.validate_file_mmap_placement(addr, plan.aligned_len, plan.placement) {
                Ok(range) => range,
                Err(err) => return err,
            };
        if !within_rlimit_as_for_range(&vm_guard, base, end, plan.placement) {
            return -errno::ENOMEM;
        }
    }
    let Ok(offset_usize) = usize::try_from(offset) else {
        return -errno::EOVERFLOW;
    };
    let staged = match crate::mm::vm::stage_file_frames(
        plan.total_pages,
        plan.populated_pages,
        plan.populated_bytes,
        prot,
        |sink| vfs::read_regular_into(file, offset_usize, plan.populated_bytes, sink),
    ) {
        Ok(frames) => frames,
        Err(err) => return err,
    };
    for attempt in 0..2 {
        let result = {
            let mut vm_guard = vm.lock();
            let placement_check = vm_guard
                .validate_file_mmap_placement(addr, plan.aligned_len, plan.placement)
                .map_err(crate::mm::vm::VmError::Errno);
            match placement_check {
                Err(err) => Err(err),
                Ok((base, end))
                    if !within_rlimit_as_for_range(&vm_guard, base, end, plan.placement) =>
                {
                    Err(crate::mm::vm::VmError::Errno(-errno::ENOMEM))
                }
                Ok(_) => vm_guard.publish_private_file_pages(
                    addr,
                    plan.aligned_len,
                    prot,
                    plan.placement,
                    &staged,
                ),
            }
        };
        match result {
            Ok(mapped) => return mapped.cast_signed(),
            Err(crate::mm::vm::VmError::FrameExhausted)
                if attempt == 0 && crate::mm::try_reclaim_frames(256) => {}
            Err(err) => {
                crate::mm::vm::free_staged_frames(&staged);
                return err.into_errno();
            }
        }
    }
    crate::mm::vm::free_staged_frames(&staged);
    -errno::ENOMEM
}

fn sys_munmap(addr: u64, len: u64) -> i64 {
    if let Some(vm) = sched::current_vm() {
        return vm.lock().munmap(addr, len).map_or_else(|e| e, |()| 0);
    }
    0
}

fn sys_mremap(old_addr: u64, old_size: u64, new_size: u64, flags: u64, new_addr: u64) -> i64 {
    let Some(vm) = sched::current_vm() else {
        return -errno::ENOMEM;
    };
    for attempt in 0..2 {
        let result = {
            let mut vm_guard = vm.lock();
            if new_size > old_size
                && !within_rlimit_as(&vm_guard, new_size.saturating_sub(old_size))
            {
                return -errno::ENOMEM;
            }
            vm_guard.mremap(old_addr, old_size, new_size, flags, new_addr)
        };
        match result {
            Ok(addr) => return addr.cast_signed(),
            Err(crate::mm::vm::VmError::FrameExhausted)
                if attempt == 0 && crate::mm::try_reclaim_frames(256) => {}
            Err(err) => return err.into_errno(),
        }
    }
    -errno::ENOMEM
}

fn sys_mprotect(addr: u64, len: u64, prot: u64) -> i64 {
    if let Some(vm) = sched::current_vm() {
        return vm
            .lock()
            .mprotect(addr, len, prot)
            .map_or_else(|e| e, |()| 0);
    }
    0
}

fn sys_clone(frame: &TrapFrame, flags: u64, stack: u64, ptid: u64, tls: u64, ctid: u64) -> i64 {
    sched::clone_current(frame, flags, stack, ptid, tls, ctid).map_or_else(|e| e, i64::from)
}

fn sys_execve(frame: &mut TrapFrame, path_va: u64, argv_va: u64, envp_va: u64) -> Result<(), i64> {
    let raw_path = uaccess::read_cstr(path_va, 4096)?;
    let path = fs::current_path(raw_path);
    let argv = uaccess::read_cstr_array(argv_va, 64, 4096)?;
    let envp = uaccess::read_cstr_array(envp_va, 64, 4096)?;
    sched::exec_current(frame, &path, &argv, &envp)
}

fn sys_wait4(pid: u64, wstatus_va: u64, options: u64) -> i64 {
    #[expect(
        clippy::cast_possible_truncation,
        reason = "Linux wait4 pid is a signed 32-bit int"
    )]
    let target = pid as i32;
    let flags = WaitEventFlags::from_wait4_options(options);
    match sched::wait4(target, flags) {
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

fn sys_waitid(idtype: u64, id: u64, infop_va: u64, options: u64) -> i64 {
    #[expect(
        clippy::cast_possible_truncation,
        reason = "Linux waitid PID/PGID fits in signed 32 bits"
    )]
    let target = match idtype {
        0 => -1i32,               // P_ALL
        1 => id as i32,           // P_PID
        2 => -(id as i32).max(1), // P_PGID
        _ => return -errno::EINVAL,
    };
    let flags = match WaitEventFlags::from_waitid_options(options) {
        Ok(f) => f,
        Err(e) => return e,
    };
    match sched::wait4_ex(target, flags) {
        Ok(Some((child_pid, status))) => {
            if infop_va != 0 {
                let mut siginfo = [0u8; 128];
                let (si_code, si_status) = jobctl::wait_status_to_siginfo(status);
                siginfo[0..4].copy_from_slice(&17i32.to_le_bytes()); // SIGCHLD
                siginfo[8..12].copy_from_slice(&si_code.to_le_bytes());
                siginfo[16..20].copy_from_slice(&child_pid.to_le_bytes());
                siginfo[24..28].copy_from_slice(&si_status.to_le_bytes());
                if let Err(err) = uaccess::copy_to_user(infop_va, &siginfo) {
                    return err;
                }
            }
            0
        }
        Ok(None) => {
            if infop_va != 0 {
                let _ = uaccess::copy_to_user(infop_va, &[0u8; 128]);
            }
            0
        }
        Err(e) => e,
    }
}

fn sys_sysinfo(buf_va: u64) -> i64 {
    let mut info = [0u8; 112];
    let uptime = (drivers::timer::uptime_ns() / 1_000_000_000).cast_signed();
    let (total, free) = crate::mm::memory_bytes();
    info[0..8].copy_from_slice(&uptime.to_le_bytes());
    info[32..40].copy_from_slice(&total.to_le_bytes());
    info[40..48].copy_from_slice(&free.to_le_bytes());
    info[80..82].copy_from_slice(&8u16.to_le_bytes());
    info[104..108].copy_from_slice(&1u32.to_le_bytes()); // mem_unit = 1 byte
    uaccess::copy_to_user(buf_va, &info).map_or_else(|e| e, |()| 0)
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
    sched::tkill(target, sig_u32).map_or_else(|e| e, |()| 0)
}

fn sys_rt_sigaction(sig: u64, act_va: u64, oldact_va: u64) -> i64 {
    #[expect(
        clippy::cast_possible_truncation,
        reason = "Linux signal number is 1..=64"
    )]
    let sig_u32 = sig as u32;
    let new_act = if act_va != 0 {
        match uaccess::read_pod::<KernelSigAction>(act_va) {
            Ok(a) => Some(a),
            Err(e) => return e,
        }
    } else {
        None
    };
    let old = match sched::rt_sigaction(sig_u32, new_act) {
        Ok(o) => o,
        Err(e) => return e,
    };
    if oldact_va != 0
        && let Err(e) = uaccess::write_pod(oldact_va, &old)
    {
        return e;
    }
    0
}

fn sys_rt_sigprocmask(how: u64, set_va: u64, oldset_va: u64) -> i64 {
    let new_set = if set_va != 0 {
        match uaccess::read_user_bytes::<8>(set_va) {
            Ok(raw) => Some(u64::from_le_bytes(raw)),
            Err(e) => return e,
        }
    } else {
        None
    };
    let old = match sched::rt_sigprocmask(how, new_set) {
        Ok(o) => o,
        Err(e) => return e,
    };
    if oldset_va != 0
        && let Err(e) = uaccess::copy_to_user(oldset_va, &old.to_le_bytes())
    {
        return e;
    }
    0
}

fn sys_rt_sigpending(set_va: u64, sigsetsize: u64) -> i64 {
    if sigsetsize != 8 {
        return -errno::EINVAL;
    }
    let pending = sched::rt_sigpending();
    uaccess::copy_to_user(set_va, &pending.to_le_bytes()).map_or_else(|e| e, |()| 0)
}

fn sys_rt_sigsuspend(mask_va: u64, sigsetsize: u64) -> i64 {
    if sigsetsize != 8 {
        return -errno::EINVAL;
    }
    let new_mask = match uaccess::read_user_bytes::<8>(mask_va) {
        Ok(raw) => u64::from_le_bytes(raw),
        Err(e) => return e,
    };
    sched::set_temporary_sigmask(new_mask);
    loop {
        if sched::has_interrupting_signal() {
            return -errno::EINTR;
        }
        sched::sleep_ns(1_000_000);
    }
}

fn sys_rt_sigtimedwait(set_va: u64, info_va: u64, timeout_va: u64, sigsetsize: u64) -> i64 {
    if sigsetsize != 8 {
        return -errno::EINVAL;
    }
    let wait_mask = match uaccess::read_user_bytes::<8>(set_va) {
        Ok(raw) => u64::from_le_bytes(raw) & !jobctl::UNMASKABLE_SIGNAL_MASK,
        Err(e) => return e,
    };
    let deadline_ns = if timeout_va != 0 {
        let raw = match uaccess::read_user_bytes::<16>(timeout_va) {
            Ok(b) => b,
            Err(e) => return e,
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
        Some(drivers::timer::uptime_ns().saturating_add(dur))
    } else {
        None
    };

    loop {
        if let Some(si) = sched::dequeue_pending_signal(wait_mask) {
            if info_va != 0
                && let Err(e) = uaccess::write_pod(info_va, &si)
            {
                return e;
            }
            return i64::from(si.si_signo);
        }
        if sched::has_interrupting_signal() {
            return -errno::EINTR;
        }
        if let Some(dl) = deadline_ns
            && drivers::timer::uptime_ns() >= dl
        {
            return -errno::EAGAIN;
        }
        sched::sleep_ns(1_000_000);
    }
}

fn sys_rt_sigqueueinfo(pid: u64, sig: u64, info_va: u64) -> i64 {
    #[expect(
        clippy::cast_possible_truncation,
        reason = "Linux rt_sigqueueinfo pid/sig are 32-bit values"
    )]
    let (target, sig_u32) = (pid as i32, sig as u32);
    let info = match uaccess::read_pod::<SigInfo>(info_va) {
        Ok(si) => si,
        Err(e) => return e,
    };
    sched::queue_siginfo(target, None, sig_u32, info).map_or_else(|e| e, |()| 0)
}

fn sys_rt_tgsigqueueinfo(proc_arg: u64, thread_arg: u64, sig: u64, info_va: u64) -> i64 {
    #[expect(
        clippy::cast_possible_truncation,
        reason = "Linux rt_tgsigqueueinfo tgid/tid/sig are 32-bit values"
    )]
    let (proc_id, thread_id, sig_u32) = (proc_arg as i32, thread_arg as i32, sig as u32);
    let info = match uaccess::read_pod::<SigInfo>(info_va) {
        Ok(si) => si,
        Err(e) => return e,
    };
    sched::queue_siginfo(proc_id, Some(thread_id), sig_u32, info).map_or_else(|e| e, |()| 0)
}

fn sys_uname(buf_va: u64) -> i64 {
    let uts = UtsName::hatos(crate::KERNEL_VERSION, "aarch64");
    uaccess::write_pod(buf_va, &uts).map_or_else(|e| e, |()| 0)
}

fn sys_setuid(uid: u64) -> i64 {
    let Ok(u) = u32::try_from(uid & 0xffff_ffff) else {
        return -errno::EINVAL;
    };
    sched::update_current_cred(|c| c.setuid(u)).map_or_else(|e| e, |()| 0)
}

fn sys_setgid(gid: u64) -> i64 {
    let Ok(g) = u32::try_from(gid & 0xffff_ffff) else {
        return -errno::EINVAL;
    };
    sched::update_current_cred(|c| c.setgid(g)).map_or_else(|e| e, |()| 0)
}

#[expect(
    clippy::cast_possible_truncation,
    reason = "Linux 32-bit unsigned IDs (0xffff_ffff = unchanged)"
)]
fn sys_setresuid(ruid: u64, euid: u64, suid: u64) -> i64 {
    sched::update_current_cred(|c| c.setresuid(ruid as u32, euid as u32, suid as u32))
        .map_or_else(|e| e, |()| 0)
}

#[expect(
    clippy::cast_possible_truncation,
    reason = "Linux 32-bit unsigned IDs (0xffff_ffff = unchanged)"
)]
fn sys_setresgid(rgid: u64, egid: u64, sgid: u64) -> i64 {
    sched::update_current_cred(|c| c.setresgid(rgid as u32, egid as u32, sgid as u32))
        .map_or_else(|e| e, |()| 0)
}

fn sys_getresuid(rva: u64, eva: u64, sva: u64) -> i64 {
    let c = sched::current_cred();
    for (va, val) in [(rva, c.uid), (eva, c.euid), (sva, c.suid)] {
        if va != 0
            && let Err(e) = uaccess::copy_to_user(va, &val.to_le_bytes())
        {
            return e;
        }
    }
    0
}

fn sys_getresgid(rva: u64, eva: u64, sva: u64) -> i64 {
    let c = sched::current_cred();
    for (va, val) in [(rva, c.gid), (eva, c.egid), (sva, c.sgid)] {
        if va != 0
            && let Err(e) = uaccess::copy_to_user(va, &val.to_le_bytes())
        {
            return e;
        }
    }
    0
}

#[expect(
    clippy::cast_possible_truncation,
    reason = "Linux 32-bit unsigned IDs (0xffff_ffff = unchanged)"
)]
fn sys_setreuid(ruid: u64, euid: u64) -> i64 {
    sched::update_current_cred(|c| c.setreuid(ruid as u32, euid as u32)).map_or_else(|e| e, |()| 0)
}

#[expect(
    clippy::cast_possible_truncation,
    reason = "Linux 32-bit unsigned IDs (0xffff_ffff = unchanged)"
)]
fn sys_setregid(rgid: u64, egid: u64) -> i64 {
    sched::update_current_cred(|c| c.setregid(rgid as u32, egid as u32)).map_or_else(|e| e, |()| 0)
}

#[expect(
    clippy::cast_possible_truncation,
    reason = "Linux 32-bit unsigned fsuid"
)]
fn sys_setfsuid(fsuid: u64) -> i64 {
    sched::update_current_cred_with(|c| Ok(c.setfsuid(fsuid as u32))).map_or_else(|e| e, i64::from)
}

#[expect(
    clippy::cast_possible_truncation,
    reason = "Linux 32-bit unsigned fsgid"
)]
fn sys_setfsgid(fsgid: u64) -> i64 {
    sched::update_current_cred_with(|c| Ok(c.setfsgid(fsgid as u32))).map_or_else(|e| e, i64::from)
}

#[expect(
    clippy::cast_possible_truncation,
    reason = "Linux getgroups size argument is c_int"
)]
fn sys_getgroups(size: u64, list_va: u64) -> i64 {
    let size_i32 = size as i32;
    let Ok(size_usize) = usize::try_from(size_i32) else {
        return -errno::EINVAL;
    };
    let cred = sched::current_cred();
    let groups = cred.groups();
    let count = groups.len();
    if size_usize == 0 {
        return i64::try_from(count).unwrap_or(i64::MAX);
    }
    if size_usize < count {
        return -errno::EINVAL;
    }
    let mut bytes = [0u8; kernel_core::cred::NGROUPS_MAX * 4];
    for (idx, gid) in groups.iter().enumerate() {
        bytes[idx * 4..(idx + 1) * 4].copy_from_slice(&gid.to_le_bytes());
    }
    if let Err(e) = uaccess::copy_to_user(list_va, &bytes[..count * 4]) {
        return e;
    }
    i64::try_from(count).unwrap_or(i64::MAX)
}

fn sys_setgroups(size: u64, list_va: u64) -> i64 {
    let cred = sched::current_cred();
    if !cred.is_privileged(kernel_core::cred::CAP_SETGID) && cred.euid != 0 {
        return -errno::EPERM;
    }
    let Ok(count) = usize::try_from(size) else {
        return -errno::EINVAL;
    };
    if count > kernel_core::cred::NGROUPS_MAX {
        return -errno::EINVAL;
    }
    let mut gids = [0u32; kernel_core::cred::NGROUPS_MAX];
    if count > 0 {
        let mut bytes = [0u8; kernel_core::cred::NGROUPS_MAX * 4];
        if let Err(e) = uaccess::copy_from_user(&mut bytes[..count * 4], list_va) {
            return e;
        }
        for (idx, slot) in gids[..count].iter_mut().enumerate() {
            let chunk: [u8; 4] = [
                bytes[idx * 4],
                bytes[idx * 4 + 1],
                bytes[idx * 4 + 2],
                bytes[idx * 4 + 3],
            ];
            *slot = u32::from_le_bytes(chunk);
        }
    }
    sched::update_current_cred(|c| c.setgroups(&gids[..count])).map_or_else(|e| e, |()| 0)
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
                if sched::has_deliverable_signal() {
                    return -errno::EINTR;
                }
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

fn sys_clock_gettime(clock_id_val: u64, tp_va: u64) -> i64 {
    let ns = match clock_id_val {
        clock_id::CLOCK_REALTIME | clock_id::CLOCK_REALTIME_COARSE => drivers::timer::realtime_ns(),
        clock_id::CLOCK_PROCESS_CPUTIME_ID => sched::process_cputime_ns(),
        clock_id::CLOCK_THREAD_CPUTIME_ID => sched::thread_cputime_ns(),
        _ => drivers::timer::uptime_ns(),
    };
    let ts = Timespec {
        tv_sec: (ns / 1_000_000_000).cast_signed(),
        tv_nsec: (ns % 1_000_000_000).cast_signed(),
    };
    uaccess::write_pod(tp_va, &ts).map_or_else(|e| e, |()| 0)
}

fn sys_getrandom(buf_va: u64, len: u64, flags: u64) -> i64 {
    use kernel_core::retry::{RandomFillError, fill_with_retry, valid_random_flags, wait_until};
    if !valid_random_flags(flags) {
        return -errno::EINVAL;
    }
    let count = usize::try_from(len).unwrap_or(0).min(4096);
    let mut tmp = vec![0u8; count];
    let result = fill_with_retry(&mut tmp, flags, drivers::rng::fill_bytes, || {
        let deadline = drivers::timer::uptime_ns().saturating_add(2_000_000);
        wait_until(
            deadline,
            drivers::timer::uptime_ns,
            || {
                sched::check_pending_signals();
                sched::has_interrupting_signal()
            },
            sched::sleep_ns,
        )
    });
    match result {
        Err(RandomFillError::Again(e)) => return e,
        Err(RandomFillError::Interrupted) => return -errno::EINTR,
        Ok(()) => {}
    }
    uaccess::copy_to_user(buf_va, &tmp)
        .map_or_else(|e| e, |()| i64::try_from(count).unwrap_or(i64::MAX))
}
