//! Preemptive xv6-style SMP process/thread scheduler with eager `fork()`, `execve()`,
//! process groups, signal termination, and orphan reparenting to PID 1.
#![expect(
    unsafe_code,
    reason = "Context switching and raw TrapFrame/IrqSpinLock handoff across stacks require unsafe"
)]

use crate::{
    arch::{
        self,
        context::{CpuContext, child_ret_from_fork, read_fp_state, switch_context, write_fp_state},
        exceptions::TrapFrame,
        pmap, uaccess,
    },
    drivers, kprintln,
    mm::vm::VmSpace,
    sync::IrqSpinLock,
    vfs::{self, FdTable},
};
use alloc::{
    boxed::Box,
    collections::{BTreeMap, VecDeque},
    format,
    string::{String, ToString},
    sync::Arc,
    vec,
    vec::Vec,
};
use core::{
    cell::UnsafeCell,
    sync::atomic::{AtomicBool, AtomicU32, Ordering},
};
use kernel_core::{
    abi::{
        ITimerSpec, ITimerVal, KernelSigAction, RLimit64, SigEvent, SigInfo, clock_id, errno,
        itimer, prio, proc, rlimit, sched_policy, signal,
    },
    dtb::MAX_CPUS,
    jobctl::{self, WaitEventFlags},
    resource::{CpuAccounting, CpuLimitAction, ResourceLimits},
    sigframe::aarch64 as sigframe,
    timer::{ItimerState, PosixTimerTable, TimerNotify},
};

const KERNEL_STACK_BYTES: usize = 32 * 1024;

/// Lifecycle state of a kernel-scheduled task.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TaskState {
    Ready,
    Running(usize),
    Sleeping(u64),
    Stopped(u32),
    Zombie(i32),
    Dead,
}

/// A single schedulable process/thread owning a pinned kernel stack and `CpuContext`.
pub struct Task {
    pub pid: u32,
    pub tgid: u32,
    pub ppid: u32,
    pub pgid: u32,
    pub sid: u32,
    pub cred: kernel_core::cred::Credentials,
    umask: Arc<IrqSpinLock<u32>>,
    pub state: TaskState,
    pub ctx: CpuContext,
    _kernel_stack: Vec<u8>,
    pub vm: Option<Arc<IrqSpinLock<VmSpace>>>,
    ttbr0: u64,
    pub fds: Arc<IrqSpinLock<FdTable>>,
    pub root: Option<vfs::PathRef>,
    pub cwd: Option<vfs::PathRef>,
    pub exe_path: String,
    pub ctty: Option<u32>,
    pub pending_signals: u64,
    pub sig_queue: kernel_core::sigqueue::SignalQueue,
    pub shared_signals: Arc<IrqSpinLock<kernel_core::sigqueue::SharedSignalQueue>>,
    pub sig_mask: u64,
    /// Original signal mask saved during an atomic-sigmask wait (e.g. `pselect6`).
    pub saved_sigmask: Option<u64>,
    pub sig_actions: Arc<IrqSpinLock<[KernelSigAction; 64]>>,
    pub clear_child_tid: u64,
    /// Set (under the scheduler lock) when another thread's group exit killed
    /// this thread or published this leader's status. Its own exit then ends
    /// only this thread and leaves the published group status in place.
    pub group_exit: bool,
    pub wait_stopped: Option<u32>,
    pub wait_continued: bool,
    pub rlimits: Arc<IrqSpinLock<ResourceLimits>>,
    pub cpu_acct: CpuAccounting,
    pub last_acct_ns: u64,
    pub nice: i32,
    pub sched_policy: u32,
    pub quantum_left: u8,
    pub itimers: Arc<IrqSpinLock<ItimerState>>,
    pub posix_timers: Arc<IrqSpinLock<PosixTimerTable>>,
}

impl Task {
    fn alloc_stack_with_frame(frame: &TrapFrame) -> (Vec<u8>, u64) {
        let mut stack = vec![0u8; KERNEL_STACK_BYTES];
        let top = (stack.as_mut_ptr() as usize + KERNEL_STACK_BYTES) & !0xf;
        let frame_addr = top - core::mem::size_of::<TrapFrame>();
        // SAFETY: `frame_addr` lies cleanly inside the newly allocated 32 KiB `stack` and is 16-byte aligned.
        unsafe {
            (frame_addr as *mut TrapFrame).write(*frame);
        }
        (stack, frame_addr as u64)
    }
}

struct Scheduler {
    tasks: BTreeMap<u32, Box<Task>>,
    ready: VecDeque<u32>,
    next_pid: u32,
    empty_ttbr0: u64,
}

impl Scheduler {
    const fn new() -> Self {
        Self {
            tasks: BTreeMap::new(),
            ready: VecDeque::new(),
            next_pid: 1,
            empty_ttbr0: 0,
        }
    }

    fn wake_sleepers(&mut self, now_ns: u64) {
        self.poll_process_timers(now_ns);
        for task in self.tasks.values_mut() {
            if let TaskState::Sleeping(wake_ns) = task.state
                && (now_ns >= wake_ns || task_has_interrupting_signal(task))
            {
                task.state = TaskState::Ready;
                self.ready.push_back(task.pid);
            }
        }
    }

    fn poll_process_timers(&mut self, mono_ns: u64) {
        type LeaderTimers = (
            u32,
            Arc<IrqSpinLock<ItimerState>>,
            Arc<IrqSpinLock<PosixTimerTable>>,
        );
        let rt_ns = drivers::timer::realtime_ns();
        let mut group_cpu: BTreeMap<u32, (u64, u64)> = BTreeMap::new();
        let mut leaders: Vec<LeaderTimers> = Vec::new();
        for task in self.tasks.values() {
            if matches!(task.state, TaskState::Zombie(_) | TaskState::Dead) {
                continue;
            }
            let entry = group_cpu.entry(task.tgid).or_insert((0, 0));
            entry.0 = entry.0.saturating_add(task.cpu_acct.user_ns);
            entry.1 = entry.1.saturating_add(task.cpu_acct.sys_ns);
            if task.pid == task.tgid {
                leaders.push((task.tgid, task.itimers.clone(), task.posix_timers.clone()));
            }
        }

        let mut pending_sigs: Vec<(u32, u32)> = Vec::new();
        for (tgid, itimers, posix_timers) in leaders {
            let (user_ns, sys_ns) = group_cpu.get(&tgid).copied().unwrap_or((0, 0));
            let fired_it =
                itimers
                    .lock()
                    .poll_expired(mono_ns, user_ns, user_ns.saturating_add(sys_ns));
            for sig in fired_it.into_iter().flatten() {
                pending_sigs.push((tgid, sig));
            }
            posix_timers
                .lock()
                .poll_expired(rt_ns, mono_ns, |notify| match notify {
                    TimerNotify::None => {}
                    TimerNotify::ProcessSignal(sig) => pending_sigs.push((tgid, sig)),
                    TimerNotify::ThreadSignal { tid, sig } => pending_sigs.push((tid, sig)),
                });
        }
        for (target_pid, sig) in pending_sigs {
            if let Some(target) = self.tasks.get_mut(&target_pid)
                && !matches!(target.state, TaskState::Zombie(_) | TaskState::Dead)
            {
                target.pending_signals |= 1u64 << (sig - 1);
            }
        }
    }
}

struct CpuSchedSlot {
    sched_ctx: UnsafeCell<CpuContext>,
    current_pid: AtomicU32,
}

// SAFETY: Each `CpuSchedSlot` is accessed exclusively by its owning physical CPU core.
unsafe impl Sync for CpuSchedSlot {}

impl CpuSchedSlot {
    const fn new() -> Self {
        Self {
            sched_ctx: UnsafeCell::new(CpuContext::new()),
            current_pid: AtomicU32::new(0),
        }
    }
}

static SCHEDULER: IrqSpinLock<Scheduler> = IrqSpinLock::new(Scheduler::new());
static CPU_SLOTS: [CpuSchedSlot; MAX_CPUS] = [
    CpuSchedSlot::new(),
    CpuSchedSlot::new(),
    CpuSchedSlot::new(),
    CpuSchedSlot::new(),
];
static SCHED_READY: AtomicBool = AtomicBool::new(false);

fn first_deliverable_signal(task: &Task) -> Option<u32> {
    let pending = task.pending_signals | task.shared_signals.lock().pending_mask();
    let deliverable = (pending & !task.sig_mask) | (pending & jobctl::UNMASKABLE_SIGNAL_MASK);
    if deliverable == 0 {
        None
    } else {
        Some(deliverable.trailing_zeros() + 1)
    }
}

/// Return whether the calling task currently has any unmasked pending signal.
#[must_use]
pub fn has_deliverable_signal() -> bool {
    with_current(|task| first_deliverable_signal(task).is_some()).unwrap_or(false)
}

fn task_has_interrupting_signal(task: &Task) -> bool {
    let pending = task.pending_signals | task.shared_signals.lock().pending_mask();
    let actions = task.sig_actions.lock();
    (1..=64).any(|sig| {
        let bit = 1u64 << (sig - 1);
        kernel_core::retry::signal_interrupts(
            pending & bit != 0,
            task.sig_mask & bit != 0 && sig != proc::SIGKILL,
            actions[(sig - 1) as usize].handler,
            is_default_ignored(sig),
        )
    })
}

/// Return whether a pending signal has an interrupting disposition.
#[must_use]
pub fn has_interrupting_signal() -> bool {
    with_current(task_has_interrupting_signal).unwrap_or(false)
}

/// Format Linux `/proc/self/stat` including the controlling terminal device number (`tty_nr`).
#[must_use]
pub fn current_proc_stat() -> String {
    with_current(|t| {
        let comm = t
            .exe_path
            .rsplit('/')
            .next()
            .filter(|s| !s.is_empty())
            .unwrap_or("hatos");
        let tty_nr: u32 = t.ctty.map_or(0, |idx| (136 << 8) | (idx & 0xff));
        format!(
            "{} ({comm}) R {} {} {} {tty_nr} {} 0 0 0 0 0 0 0 0 0 20 0 1 0 0 0 0 0\n",
            t.tgid, t.ppid, t.pgid, t.sid, t.pgid
        )
    })
    .unwrap_or_else(|| String::from("0 (kernel) R 0 0 0 0 0 0 0 0 0 0 0 0 0 0 20 0 1 0 0 0 0 0\n"))
}

/// Attach a controlling PTY index (`TIOCSCTTY`) to the current process.
pub fn set_ctty(pty_idx: u32) {
    let _ = with_current_mut(|t| {
        t.ctty = Some(pty_idx);
    });
}

/// Initialize scheduler state with an empty fallback `TTBR0_EL1` page table.
pub fn init(empty_ttbr0: u64) {
    SCHEDULER.lock().empty_ttbr0 = empty_ttbr0;
}

/// Mark the scheduler ready so secondary CPUs 1..3 can begin picking up `Ready` tasks.
pub fn mark_ready() {
    SCHED_READY.store(true, Ordering::Release);
}

/// Return whether the scheduler has been started by CPU 0.
#[must_use]
pub fn is_ready() -> bool {
    SCHED_READY.load(Ordering::Acquire)
}

/// Return the PID of the currently running task on this CPU (or `0` if idle).
#[must_use]
pub fn current_pid() -> u32 {
    CPU_SLOTS[arch::cpu_id().min(MAX_CPUS - 1)]
        .current_pid
        .load(Ordering::Acquire)
}

/// Return the thread-group ID (POSIX process ID) of the currently running task.
#[must_use]
pub fn current_tgid() -> u32 {
    with_current(|t| t.tgid).unwrap_or_else(current_pid)
}

/// Run a closure with immutable access to the current task's fields under the scheduler lock.
pub fn with_current<R>(f: impl FnOnce(&Task) -> R) -> Option<R> {
    let pid = current_pid();
    if pid == 0 {
        return None;
    }
    let sched = SCHEDULER.lock();
    let task = sched.tasks.get(&pid)?;
    Some(f(task))
}

/// Run a closure with mutable access to the current task's fields under the scheduler lock.
pub fn with_current_mut<R>(f: impl FnOnce(&mut Task) -> R) -> Option<R> {
    let pid = current_pid();
    if pid == 0 {
        return None;
    }
    let mut sched = SCHEDULER.lock();
    let task = sched.tasks.get_mut(&pid)?;
    Some(f(task))
}

/// Clone the current task's `VmSpace` handle without holding the scheduler lock.
#[must_use]
pub fn current_vm() -> Option<Arc<IrqSpinLock<VmSpace>>> {
    with_current(|t| t.vm.clone()).flatten()
}

/// Resolve a user translation or `CoW` fault (including lazy main-stack growth) and recheck access.
///
/// Frame allocation and any page-cache/swap/OOM reclaim happen outside `vm.lock()` so the
/// kernel never inverts `SCHEDULER -> VmSpace` or self-deadlocks on a shared VM (#50).
pub fn handle_user_fault(
    fault_va: u64,
    write: bool,
    execute: bool,
    sp_el0: u64,
) -> Result<bool, i64> {
    let Some(vm) = current_vm() else {
        return Ok(false);
    };
    let rlim_stack = current_rlimit(rlimit::RLIMIT_STACK).rlim_cur;
    for attempt in 0..2 {
        {
            let mut space = vm.lock();
            if space.is_sigbus_access(fault_va, write, execute) {
                return Err(-errno::EIO);
            }
            let needs_alloc = space.needs_frame(fault_va, write, execute)
                || (!execute && space.try_grow_stack(fault_va, sp_el0, rlim_stack)?)
                || (write && space.needs_cow_frame(fault_va));
            if !needs_alloc {
                return Ok(space.retry_user_fault(fault_va, write, execute));
            }
        }
        let pa = crate::mm::alloc_user_frame().ok_or(-errno::ENOMEM)?;
        let retry_after_reclaim = {
            let mut space = vm.lock();
            if space.is_sigbus_access(fault_va, write, execute) {
                crate::mm::free_frame(pa);
                return Err(-errno::EIO);
            }
            if space.needs_frame(fault_va, write, execute) {
                match space.install_page(fault_va, pa) {
                    Ok(true) => return Ok(space.retry_user_fault(fault_va, write, execute)),
                    Err(err) if err == -errno::ENOMEM && attempt == 0 => {
                        crate::mm::free_frame(pa);
                        true
                    }
                    outcome => {
                        crate::mm::free_frame(pa);
                        return outcome;
                    }
                }
            } else if write && space.needs_cow_frame(fault_va) {
                let (resolved, consumed) = space.resolve_cow_fault_with_frame(fault_va, pa);
                if !consumed {
                    crate::mm::free_frame(pa);
                }
                return Ok(resolved);
            } else {
                crate::mm::free_frame(pa);
                return Ok(space.retry_user_fault(fault_va, write, execute));
            }
        };
        if !retry_after_reclaim || !crate::mm::try_reclaim_frames(4) {
            return Err(-errno::ENOMEM);
        }
    }
    Err(-errno::ENOMEM)
}

/// Replace task roots and working directories that pointed at the old namespace root.
pub fn replace_root_paths(old_root: &kernel_core::mount::Loc, new_root: &vfs::PathRef) {
    for task in SCHEDULER.lock().tasks.values_mut() {
        if task
            .root
            .as_ref()
            .is_some_and(|path| &path.location == old_root)
        {
            task.root = Some(new_root.clone());
        }
        if task
            .cwd
            .as_ref()
            .is_some_and(|path| &path.location == old_root)
        {
            task.cwd = Some(new_root.clone());
        }
    }
}

pub fn task_root(pid: u32) -> Option<vfs::PathRef> {
    SCHEDULER
        .lock()
        .tasks
        .get(&pid)
        .and_then(|task| task.root.clone())
}

/// Clone the current task's `FdTable` handle without holding the scheduler lock.
#[must_use]
pub fn current_fds() -> Option<Arc<IrqSpinLock<FdTable>>> {
    with_current(|t| t.fds.clone())
}

/// Spawn PID 1 (`/init`) from ELF bytes in the embedded initramfs.
///
/// # Panics
/// Panics if PID 1 cannot be loaded or allocated.
pub fn spawn_init(path: &str, argv: &[&str], envp: &[&str]) {
    let elf_bytes = vfs::read_file_bytes(path).expect("init executable must exist in initramfs");
    let mut vm = VmSpace::new().expect("PID 1 VmSpace");
    let loaded = vm.load_elf(&elf_bytes).expect("valid PID 1 ELF64");
    let mut random16 = [0u8; 16];
    let deadline = drivers::timer::uptime_ns().saturating_add(2_000_000_000);
    while drivers::rng::fill_bytes(&mut random16).is_err() {
        if drivers::timer::uptime_ns() >= deadline {
            kprintln!("sched: hardware RNG unavailable after 2 seconds; cannot start PID 1");
            arch::halt_forever();
        }
        arch::wfe();
    }
    crate::net::retry_init();
    let sp = vm
        .setup_user_stack(argv, envp, loaded, random16)
        .expect("PID 1 initial stack");

    let frame = TrapFrame {
        regs: [0; 31],
        sp_el0: sp,
        elr_el1: loaded.entry,
        spsr_el1: 0, // EL0t, DAIF unmasked
        esr_el1: 0,
        far_el1: 0,
    };
    let (kernel_stack, frame_sp) = Task::alloc_stack_with_frame(&frame);
    let mut ctx = CpuContext::new();
    ctx.sp = frame_sp;
    ctx.gprs[11] = (child_ret_from_fork as *const () as usize) as u64;

    let root = vfs::root_location().expect("PID 1 root mount");
    let mut sched = SCHEDULER.lock();
    let pid = sched.next_pid;
    sched.next_pid += 1;
    let task = Box::new(Task {
        pid,
        tgid: pid,
        ppid: 0,
        pgid: pid,
        sid: pid,
        cred: kernel_core::cred::Credentials::root(),
        umask: Arc::new(IrqSpinLock::new(0o022)),
        state: TaskState::Ready,
        ctx,
        _kernel_stack: kernel_stack,
        ttbr0: vm.root_pa(),
        vm: Some(Arc::new(IrqSpinLock::new(vm))),
        fds: Arc::new(IrqSpinLock::new(FdTable::with_stdio())),
        cwd: Some(root.clone()),
        root: Some(root),
        exe_path: path.to_string(),
        ctty: None,
        pending_signals: 0,
        sig_queue: kernel_core::sigqueue::SignalQueue::new(),
        shared_signals: Arc::new(IrqSpinLock::new(
            kernel_core::sigqueue::SharedSignalQueue::new(),
        )),
        group_exit: false,
        sig_mask: 0,
        saved_sigmask: None,
        sig_actions: Arc::new(IrqSpinLock::new([KernelSigAction::default(); 64])),
        clear_child_tid: 0,
        wait_stopped: None,
        wait_continued: false,
        rlimits: Arc::new(IrqSpinLock::new(ResourceLimits::new())),
        cpu_acct: CpuAccounting::default(),
        last_acct_ns: 0,
        nice: 0,
        sched_policy: sched_policy::SCHED_OTHER,
        quantum_left: kernel_core::resource::nice_to_quantum_ticks(0),
        itimers: Arc::new(IrqSpinLock::new(ItimerState::default())),
        posix_timers: Arc::new(IrqSpinLock::new(PosixTimerTable::new())),
    });
    sched.tasks.insert(pid, task);
    sched.ready.push_back(pid);
}

/// `clone` syscall implementation supporting eager `fork()`, `vfork()`, and `CLONE_THREAD`.
///
/// # Errors
/// Returns `-ENOMEM` or `-ESRCH` on failure.
#[expect(
    clippy::too_many_lines,
    reason = "clone_current snapshots parent state and constructs child Task in one linear sequence"
)]
pub fn clone_current(
    parent_frame: &TrapFrame,
    flags: u64,
    child_stack: u64,
    parent_tid_va: u64,
    tls: u64,
    child_tid_va: u64,
) -> Result<u32, i64> {
    let caller_id = current_pid();
    let (
        parent_vm,
        parent_fds,
        inherited_tgid,
        inherited_ppid,
        inherited_group,
        inherited_session,
        parent_cred,
        inherited_creation_mask,
        parent_root,
        parent_cwd,
        parent_exe,
        parent_ctty,
        parent_mask,
        parent_actions,
        parent_shared_signals,
        parent_rlimits,
        parent_nice,
        parent_policy,
        parent_itimers,
        parent_posix_timers,
    ) = {
        let sched = SCHEDULER.lock();
        let parent = sched.tasks.get(&caller_id).ok_or(-errno::ESRCH)?;
        let parent_vm = parent.vm.clone().ok_or(-errno::ENOMEM)?;
        (
            parent_vm,
            parent.fds.clone(),
            parent.tgid,
            parent.ppid,
            parent.pgid,
            parent.sid,
            parent.cred,
            parent.umask.clone(),
            parent.root.clone(),
            parent.cwd.clone(),
            parent.exe_path.clone(),
            parent.ctty,
            parent.sig_mask,
            parent.sig_actions.clone(),
            parent.shared_signals.clone(),
            parent.rlimits.clone(),
            parent.nice,
            parent.sched_policy,
            parent.itimers.clone(),
            parent.posix_timers.clone(),
        )
    };

    let share_vm = (flags & proc::CLONE_THREAD) != 0;
    let child_vm = if share_vm {
        parent_vm.clone()
    } else {
        // Bind the first attempt before matching so `parent_vm.lock()` is released before
        // reclaim or retry runs (#50).
        let first_clone = parent_vm.lock().clone_cow();
        let cloned = match first_clone {
            Ok(vm) => vm,
            Err(crate::mm::vm::VmError::FrameExhausted) if crate::mm::try_reclaim_frames(128) => {
                parent_vm
                    .lock()
                    .clone_cow()
                    .map_err(crate::mm::vm::VmError::into_errno)?
            }
            Err(err) => return Err(err.into_errno()),
        };
        Arc::new(IrqSpinLock::new(cloned))
    };

    let child_umask = if flags & proc::CLONE_FS != 0 {
        inherited_creation_mask
    } else {
        Arc::new(IrqSpinLock::new(*inherited_creation_mask.lock()))
    };
    let child_fds = if share_vm {
        parent_fds
    } else {
        Arc::new(IrqSpinLock::new(parent_fds.lock().fork_clone()))
    };
    let child_actions = if share_vm {
        parent_actions
    } else {
        let copy = *parent_actions.lock();
        Arc::new(IrqSpinLock::new(copy))
    };
    let child_shared_signals = if share_vm {
        parent_shared_signals
    } else {
        Arc::new(IrqSpinLock::new(
            kernel_core::sigqueue::SharedSignalQueue::new(),
        ))
    };
    let child_rlimits = if share_vm {
        parent_rlimits
    } else {
        let copy = *parent_rlimits.lock();
        Arc::new(IrqSpinLock::new(copy))
    };
    let child_itimers = if share_vm {
        parent_itimers
    } else {
        Arc::new(IrqSpinLock::new(ItimerState::default()))
    };
    let child_posix_timers = if share_vm {
        parent_posix_timers
    } else {
        Arc::new(IrqSpinLock::new(PosixTimerTable::new()))
    };

    let mut child_frame = *parent_frame;
    child_frame.regs[0] = 0; // Child sees 0 from clone/fork.
    if child_stack != 0 {
        child_frame.sp_el0 = child_stack;
    }
    let (kernel_stack, frame_sp) = Task::alloc_stack_with_frame(&child_frame);

    let mut ctx = CpuContext::new();
    ctx.sp = frame_sp;
    ctx.gprs[11] = (child_ret_from_fork as *const () as usize) as u64;
    if (flags & proc::CLONE_SETTLS) != 0 {
        ctx.tpidr_el0 = tls;
    } else {
        ctx.tpidr_el0 = read_tpidr_el0();
    }

    let child_pid = {
        let mut sched = SCHEDULER.lock();
        let child_pid = sched.next_pid;
        sched.next_pid += 1;
        child_pid
    };
    let ttbr0 = child_vm.lock().root_pa();

    if (flags & proc::CLONE_PARENT_SETTID) != 0 && parent_tid_va != 0 {
        parent_vm
            .lock()
            .write_user_bytes(parent_tid_va, &child_pid.to_le_bytes())
            .ok_or(-errno::EFAULT)?;
    }
    if (flags & proc::CLONE_CHILD_SETTID) != 0 && child_tid_va != 0 {
        child_vm
            .lock()
            .write_user_bytes(child_tid_va, &child_pid.to_le_bytes())
            .ok_or(-errno::EFAULT)?;
    }

    let task = Box::new(Task {
        pid: child_pid,
        tgid: if share_vm { inherited_tgid } else { child_pid },
        ppid: if share_vm {
            inherited_ppid
        } else {
            inherited_tgid
        },
        pgid: inherited_group,
        sid: inherited_session,
        cred: parent_cred,
        umask: child_umask,
        state: TaskState::Ready,
        ctx,
        _kernel_stack: kernel_stack,
        vm: Some(child_vm),
        ttbr0,
        fds: child_fds,
        root: parent_root,
        cwd: parent_cwd,
        exe_path: parent_exe,
        ctty: parent_ctty,
        pending_signals: 0,
        sig_queue: kernel_core::sigqueue::SignalQueue::new(),
        shared_signals: child_shared_signals,
        group_exit: false,
        sig_mask: parent_mask,
        saved_sigmask: None,
        sig_actions: child_actions,
        clear_child_tid: if (flags & proc::CLONE_CHILD_CLEARTID) != 0 {
            child_tid_va
        } else {
            0
        },
        wait_stopped: None,
        wait_continued: false,
        rlimits: child_rlimits,
        cpu_acct: CpuAccounting::default(),
        last_acct_ns: 0,
        nice: parent_nice,
        sched_policy: parent_policy,
        quantum_left: kernel_core::resource::nice_to_quantum_ticks(parent_nice),
        itimers: child_itimers,
        posix_timers: child_posix_timers,
    });
    let mut sched = SCHEDULER.lock();
    if share_vm
        && sched
            .tasks
            .get(&current_pid())
            .is_none_or(|parent| parent.group_exit)
    {
        return Err(-errno::ESRCH);
    }
    sched.tasks.insert(child_pid, task);
    sched.ready.push_back(child_pid);
    Ok(child_pid)
}

fn build_exec_vm(
    elf_bytes: &[u8],
    arg_refs: &[&str],
    env_refs: &[&str],
    random16: [u8; 16],
) -> Result<(VmSpace, crate::mm::vm::LoadedElf, u64), crate::mm::vm::VmError> {
    let mut new_vm = VmSpace::new().ok_or(crate::mm::vm::VmError::FrameExhausted)?;
    let loaded = new_vm.load_elf(elf_bytes)?;
    let sp = new_vm.setup_user_stack(arg_refs, env_refs, loaded, random16)?;
    Ok((new_vm, loaded, sp))
}

/// Replace the current process image (`execve`), resetting its `TrapFrame` in place.
///
/// # Errors
/// Returns `-ENOENT`, `-ENOEXEC` (`-EINVAL`), `-E2BIG`, or `-ENOMEM`.
pub fn exec_current(
    frame: &mut TrapFrame,
    path: &vfs::PathRequest,
    argv: &[String],
    envp: &[String],
) -> Result<(), i64> {
    let (elf_bytes, resolved_path) = vfs::read_exec(path)?;
    let mut random16 = [0u8; 16];
    drivers::rng::fill_bytes(&mut random16)?;
    let arg_refs: Vec<&str> = argv.iter().map(String::as_str).collect();
    let env_refs: Vec<&str> = envp.iter().map(String::as_str).collect();

    let (new_vm, loaded, sp) = {
        let mut built = None;
        let mut last_err = -errno::ENOMEM;
        for attempt in 0..2 {
            match build_exec_vm(&elf_bytes, &arg_refs, &env_refs, random16) {
                Ok(res) => {
                    built = Some(res);
                    break;
                }
                Err(crate::mm::vm::VmError::FrameExhausted)
                    if attempt == 0 && crate::mm::try_reclaim_frames(256) =>
                {
                    last_err = -errno::ENOMEM;
                }
                Err(err) => return Err(err.into_errno()),
            }
        }
        built.ok_or(last_err)?
    };

    new_vm.activate();
    if let Some(fds) = current_fds() {
        fds.lock().close_cloexec();
    }
    let old_vm = with_current_mut(|task| {
        task.exe_path = resolved_path;
        task.clear_child_tid = 0;
        task.saved_sigmask = None;
        task.posix_timers.lock().clear_all();
        let mut actions = task.sig_actions.lock();
        for act in actions.iter_mut() {
            if act.handler >= 2 {
                *act = KernelSigAction::default();
            }
        }
        drop(actions);
        task.ttbr0 = new_vm.root_pa();
        task.vm.replace(Arc::new(IrqSpinLock::new(new_vm)))
    });
    drop(old_vm);

    write_tpidr_el0(0);
    frame.regs = [0; 31];
    frame.sp_el0 = sp;
    frame.elr_el1 = loaded.entry;
    frame.spsr_el1 = 0;
    Ok(())
}

/// Terminate the calling thread only (`exit`), or the whole process if it is the leader.
pub fn exit_current(wait_status: i32) -> ! {
    exit_impl(wait_status, false)
}

/// Terminate the entire thread group (`exit_group` / fatal signal), releasing all shared resources.
pub fn exit_group(wait_status: i32) -> ! {
    exit_impl(wait_status, true)
}

fn teardown_process_fds(tgid: u32) {
    crate::vfs::release_process_locks(tgid);
    if let Some(fds) = current_fds() {
        fds.lock().clear();
    }
}

fn exit_impl(wait_status: i32, whole_group: bool) -> ! {
    let pid = current_pid();
    let (tgid, is_subthread, clear_tid, group_killed) =
        with_current(|t| (t.tgid, t.pid != t.tgid, t.clear_child_tid, t.group_exit))
            .unwrap_or((pid, false, 0, false));
    // A thread killed by a group exit ends alone. Its SIGKILL must not start a
    // second group exit that replaces the leader's unreaped `Zombie(status)`
    // with `Zombie(SIGKILL)` (as Linux keeps the first `group_exit_code`).
    let whole_group = whole_group && !group_killed;
    if pid == 1 || (whole_group && tgid == 1) {
        kprintln!("HATOS-kernel: PID 1 attempted to exit (status={wait_status:#x}); halting");
        arch::halt_forever();
    }

    if clear_tid != 0
        && let Some(vm) = current_vm()
    {
        let _ = vm.lock().write_user_bytes(clear_tid, &0u32.to_le_bytes());
    }

    let teardown_process = whole_group || !is_subthread;
    if teardown_process {
        teardown_process_fds(tgid);
    }

    let empty_ttbr0 = SCHEDULER.lock().empty_ttbr0;
    if empty_ttbr0 != 0 {
        pmap::clear_boot_identity_map(empty_ttbr0);
    }

    let cpu_id = arch::cpu_id().min(MAX_CPUS - 1);
    let (sched_ptr, saved_daif) = SCHEDULER.lock_raw();
    // SAFETY: We hold `SCHEDULER` exclusively via `lock_raw()`.
    let sched = unsafe { &mut *sched_ptr };
    let mut notify_parent = None;
    let mut dropped_vms: Vec<Arc<IrqSpinLock<VmSpace>>> = Vec::new();

    // Recheck under the lock that serializes teardown: a concurrent group exit
    // may have marked this thread after the unlocked read above. Only the
    // first group exit to take the lock publishes the leader's status.
    let group_killed = sched.tasks.get(&pid).is_some_and(|t| t.group_exit);
    let teardown_process = teardown_process && !group_killed;
    if teardown_process {
        for task in sched.tasks.values_mut() {
            if task.ppid == tgid {
                task.ppid = 1;
            }
            if task.tgid == tgid && task.pid != pid {
                if task.pid == tgid {
                    // Subthread called exit_group: convert process leader into Zombie.
                    notify_parent = Some((task.ppid, task.cred.uid));
                    task.state = TaskState::Zombie(wait_status);
                    (task.root, task.cwd) = (None, None);
                    task.group_exit = true;
                    if let Some(vm) = task.vm.take() {
                        dropped_vms.push(vm);
                    }
                } else if let TaskState::Running(_) = task.state {
                    task.pending_signals |= 1u64 << (proc::SIGKILL - 1);
                    task.group_exit = true;
                } else {
                    task.state = TaskState::Dead;
                    (task.root, task.cwd) = (None, None);
                    if let Some(vm) = task.vm.take() {
                        dropped_vms.push(vm);
                    }
                }
            }
        }
    }

    let old_ctx = if let Some(task) = sched.tasks.get_mut(&pid) {
        let exited_sid = task.sid;
        let exited_acct = task.cpu_acct;
        (task.root, task.cwd) = (None, None);
        if let Some(vm) = task.vm.take() {
            dropped_vms.push(vm);
        }
        if is_subthread {
            task.state = TaskState::Dead;
        } else if group_killed && matches!(task.state, TaskState::Zombie(_)) {
            // A sibling's group exit already published this leader's status.
        } else {
            // Also when a marked leader lost `Zombie` (exec/scheduling races, #39):
            // the final exit must always leave the leader waitable.
            notify_parent = Some((task.ppid, task.cred.uid));
            task.state = TaskState::Zombie(wait_status);
        }
        let ctx_ptr = &raw mut task.ctx;
        if teardown_process {
            notify_orphaned_stopped_groups(sched, exited_sid);
        }
        if is_subthread && let Some(leader) = sched.tasks.get_mut(&tgid) {
            leader.cpu_acct.add_thread(&exited_acct);
        }
        ctx_ptr
    } else {
        // SAFETY: Releasing lock before halting.
        unsafe { SCHEDULER.unlock_raw(saved_daif) };
        drop(dropped_vms);
        arch::halt_forever()
    };

    if let Some((ppid, child_uid)) = notify_parent {
        let (si_code, si_status) = jobctl::wait_status_to_siginfo(wait_status);
        notify_parent_sigchld(
            sched,
            ppid,
            false,
            SigInfo::child(si_code, tgid.cast_signed(), child_uid, si_status),
        );
    }

    // Release `dropped_vms` via `drop` safely on this kernel stack before switching out.
    drop(dropped_vms);

    let sched_ctx = CPU_SLOTS[cpu_id].sched_ctx.get().cast_const();
    // SAFETY: `old_ctx` is pinned inside `Box<Task>` and `sched_ctx` is this CPU's scheduler context.
    unsafe {
        switch_context(old_ctx, sched_ctx);
    }
    arch::halt_forever()
}

fn notify_parent_sigchld(sched: &mut Scheduler, ppid: u32, is_jobctl: bool, info: SigInfo) {
    if ppid == 0 {
        return;
    }
    if let Some(parent) = sched.tasks.get_mut(&ppid) {
        let act = parent.sig_actions.lock()[usize::try_from(signal::SIGCHLD - 1).unwrap_or(0)];
        let ignored = act.handler == 1 || (is_jobctl && (act.flags & signal::SA_NOCLDSTOP) != 0);
        if !ignored {
            parent.shared_signals.lock().enqueue_best_effort(info);
            if matches!(parent.state, TaskState::Sleeping(_)) {
                parent.state = TaskState::Ready;
                sched.ready.push_back(ppid);
            }
        }
    }
}

fn resume_stopped_tgids(sched: &mut Scheduler, resumed_tgids: &[u32], wake_list: &mut Vec<u32>) {
    if resumed_tgids.is_empty() {
        return;
    }
    // Also resume any sibling threads in the same thread group.
    for task in sched.tasks.values_mut() {
        if resumed_tgids.contains(&task.tgid) {
            task.wait_stopped = None;
            if task.pid == task.tgid {
                task.wait_continued = true;
            }
            if matches!(task.state, TaskState::Stopped(_)) {
                task.state = TaskState::Ready;
                wake_list.push(task.pid);
            }
        }
    }
    let parents: Vec<(u32, u32, u32)> = resumed_tgids
        .iter()
        .filter_map(|&tgid| sched.tasks.get(&tgid).map(|t| (t.ppid, tgid, t.cred.uid)))
        .collect();
    for (ppid, tgid, child_uid) in parents {
        notify_parent_sigchld(
            sched,
            ppid,
            true,
            SigInfo::child(
                signal::CLD_CONTINUED,
                tgid.cast_signed(),
                child_uid,
                signal::SIGCONT.cast_signed(),
            ),
        );
    }
}

fn notify_orphaned_stopped_groups(sched: &mut Scheduler, session_id: u32) {
    let live_procs: Vec<(u32, u32, u32, u32)> = sched
        .tasks
        .values()
        .filter(|t| t.pid == t.tgid && !matches!(t.state, TaskState::Zombie(_) | TaskState::Dead))
        .map(|t| (t.tgid, t.ppid, t.pgid, t.sid))
        .collect();
    let mut orphaned_stopped_pgids = Vec::new();
    for task in sched.tasks.values() {
        if task.sid == session_id
            && matches!(task.state, TaskState::Stopped(_))
            && !orphaned_stopped_pgids.contains(&task.pgid)
            && jobctl::is_orphaned_pgrp(task.pgid, session_id, &live_procs)
        {
            orphaned_stopped_pgids.push(task.pgid);
        }
    }
    if orphaned_stopped_pgids.is_empty() {
        return;
    }
    let mut wake_list = Vec::new();
    for task in sched.tasks.values_mut() {
        if task.sid == session_id
            && orphaned_stopped_pgids.contains(&task.pgid)
            && !matches!(task.state, TaskState::Zombie(_) | TaskState::Dead)
        {
            for sig in [signal::SIGHUP, signal::SIGCONT] {
                let info = SigInfo::new(sig.cast_signed(), signal::SI_USER, 0, 0, 0);
                task.sig_queue
                    .enqueue_best_effort(&mut task.pending_signals, info);
                if sig == signal::SIGCONT {
                    task.shared_signals
                        .lock()
                        .cancel_mask(jobctl::STOP_SIGNAL_MASK);
                }
            }
            if matches!(task.state, TaskState::Stopped(_) | TaskState::Sleeping(_)) {
                task.state = TaskState::Ready;
                wake_list.push(task.pid);
            }
            task.wait_stopped = None;
        }
    }
    for pid in wake_list {
        sched.ready.push_back(pid);
    }
}

/// Reap (or peek if `nowait`) an exited, stopped, or continued child matching `target_pid`.
///
/// # Errors
/// Returns `-ECHILD` if no matching children exist, or `-EINTR` if interrupted by a signal.
pub fn wait4(target_pid: i32, flags: WaitEventFlags) -> Result<Option<(u32, i32)>, i64> {
    wait4_ex(target_pid, flags)
}

/// Extended `wait4`/`waitid` supporting `WEXITED`, `WUNTRACED`/`WSTOPPED`, `WCONTINUED`, and `WNOWAIT`.
///
/// # Errors
/// Returns `-ECHILD` if no matching children exist, or `-EINTR` if interrupted by a signal.
pub fn wait4_ex(target_pid: i32, flags: WaitEventFlags) -> Result<Option<(u32, i32)>, i64> {
    let parent_tgid = with_current(|t| t.tgid).unwrap_or_else(current_pid);
    loop {
        check_pending_signals();
        let result = {
            let mut sched = SCHEDULER.lock();
            let mut has_child = false;
            let mut found: Option<(u32, i32, WaitHitKind)> = None;
            for task in sched.tasks.values() {
                if task.ppid != parent_tgid || task.pid != task.tgid {
                    continue;
                }
                let matches = match target_pid {
                    -1 | 0 => true,
                    p if p > 0 => i32::try_from(task.pid).ok() == Some(p),
                    neg => neg
                        .checked_neg()
                        .is_some_and(|g| i32::try_from(task.pgid).ok() == Some(g)),
                };
                if matches {
                    has_child = true;
                    if flags.exited
                        && let TaskState::Zombie(status) = task.state
                    {
                        found = Some((task.pid, status, WaitHitKind::Zombie));
                        break;
                    }
                    if flags.stopped
                        && let Some(sig) = task.wait_stopped
                    {
                        found = Some((
                            task.pid,
                            jobctl::encode_wait_stopped(sig),
                            WaitHitKind::Stopped,
                        ));
                        break;
                    }
                    if flags.continued && task.wait_continued {
                        found = Some((
                            task.pid,
                            jobctl::encode_wait_continued(),
                            WaitHitKind::Continued,
                        ));
                        break;
                    }
                }
            }
            if let Some((cpid, status, kind)) = found {
                if !flags.nowait {
                    match kind {
                        WaitHitKind::Zombie => {
                            if let Some(reaped_task) = sched.tasks.remove(&cpid)
                                && let Some(parent) = sched.tasks.get_mut(&parent_tgid)
                            {
                                parent.cpu_acct.add_child(&reaped_task.cpu_acct);
                            }
                        }
                        WaitHitKind::Stopped => {
                            if let Some(t) = sched.tasks.get_mut(&cpid) {
                                t.wait_stopped = None;
                            }
                        }
                        WaitHitKind::Continued => {
                            if let Some(t) = sched.tasks.get_mut(&cpid) {
                                t.wait_continued = false;
                            }
                        }
                    }
                }
                Ok(Some((cpid, status)))
            } else if !has_child {
                Err(-errno::ECHILD)
            } else {
                Ok(None)
            }
        };

        match result {
            Ok(Some(reaped)) => return Ok(Some(reaped)),
            Err(e) => return Err(e),
            Ok(None) if flags.wnohang => return Ok(None),
            Ok(None) => {
                if has_deliverable_signal() {
                    return Err(-errno::EINTR);
                }
                sleep_ns(2_000_000);
            }
        }
    }
}

enum WaitHitKind {
    Zombie,
    Stopped,
    Continued,
}

/// Deliver signal `sig` to a process (`target > 0`) or process group (`target < -1`).
///
/// # Errors
/// Returns `-ESRCH`, `-EPERM`, or `-EINVAL`.
pub fn kill(target: i32, sig: u32) -> Result<(), i64> {
    kill_inner(target, sig, false)
}

/// Deliver signal `sig` directly to thread `tid` (`tkill` / `tgkill`).
///
/// # Errors
/// Returns `-ESRCH`, `-EPERM`, or `-EINVAL`.
pub fn tkill(tid: i32, sig: u32) -> Result<(), i64> {
    if tid <= 0 {
        return Err(-errno::EINVAL);
    }
    kill_inner(tid, sig, true)
}

fn kill_inner(target: i32, sig: u32, thread_directed: bool) -> Result<(), i64> {
    // `i32::MIN` cannot be negated to a process-group id.
    if sig > 64 || target == i32::MIN {
        return Err(-errno::EINVAL);
    }
    let caller = current_pid();
    let mut sched = SCHEDULER.lock();
    let (caller_cred, caller_tgid) = sched.tasks.get(&caller).map_or_else(
        || (kernel_core::cred::Credentials::root(), caller),
        |t| (t.cred, t.tgid),
    );
    let mut matched = false;
    let mut permitted = false;
    let mut targeted_tgids = Vec::new();
    let mut wake_list = Vec::new();
    let mut resumed_tgids = Vec::new();
    let info = SigInfo::new(
        sig.cast_signed(),
        if thread_directed {
            signal::SI_TKILL
        } else {
            signal::SI_USER
        },
        caller_tgid.cast_signed(),
        caller_cred.uid,
        0,
    );
    for task in sched.tasks.values_mut() {
        if matches!(task.state, TaskState::Zombie(_) | TaskState::Dead) {
            continue;
        }
        let hit = if target > 0 {
            i32::try_from(task.pid).ok() == Some(target)
        } else if !thread_directed && target < -1 {
            i32::try_from(task.pgid).ok() == Some(-target)
        } else {
            false
        };
        if hit {
            matched = true;
            if !caller_cred.can_signal(&task.cred) {
                continue;
            }
            permitted = true;
            if sig > 0 && task.pid != 1 {
                if thread_directed {
                    task.sig_queue
                        .enqueue_best_effort(&mut task.pending_signals, info);
                    if sig == signal::SIGCONT {
                        task.shared_signals
                            .lock()
                            .cancel_mask(jobctl::STOP_SIGNAL_MASK);
                    } else if jobctl::is_stop_signal(sig) {
                        task.shared_signals
                            .lock()
                            .cancel_mask(1u64 << (signal::SIGCONT - 1));
                    }
                    let wake_for_sig = sig == signal::SIGCONT || sig == proc::SIGKILL;
                    let was_stopped = matches!(task.state, TaskState::Stopped(_));
                    if matches!(task.state, TaskState::Sleeping(_)) || (wake_for_sig && was_stopped)
                    {
                        task.state = TaskState::Ready;
                        wake_list.push(task.pid);
                    }
                    if sig == signal::SIGCONT && was_stopped && !resumed_tgids.contains(&task.tgid)
                    {
                        resumed_tgids.push(task.tgid);
                    }
                } else if !targeted_tgids.contains(&task.tgid) {
                    targeted_tgids.push(task.tgid);
                    task.shared_signals.lock().enqueue_best_effort(info);
                }
            }
        }
    }
    for &tgid in &targeted_tgids {
        if wake_group_for_shared_signal(&mut sched, tgid, sig, &mut wake_list) {
            resumed_tgids.push(tgid);
        }
    }
    if sig == signal::SIGCONT {
        resume_stopped_tgids(&mut sched, &resumed_tgids, &mut wake_list);
    }
    for pid in wake_list {
        if !sched.ready.contains(&pid) {
            sched.ready.push_back(pid);
        }
    }
    if !matched {
        Err(-errno::ESRCH)
    } else if !permitted {
        Err(-errno::EPERM)
    } else {
        Ok(())
    }
}

/// Inspect or update a signal handler (`rt_sigaction`).
///
/// # Errors
/// Returns `-EINVAL` for invalid signal numbers.
pub fn rt_sigaction(sig: u32, new_act: Option<KernelSigAction>) -> Result<KernelSigAction, i64> {
    if sig == 0 || sig > 64 {
        return Err(-errno::EINVAL);
    }
    let idx = (sig - 1) as usize;
    let actions = with_current(|t| t.sig_actions.clone()).ok_or(-errno::ESRCH)?;
    let mut table = actions.lock();
    let old = table[idx];
    if let Some(act) = new_act {
        if sig == proc::SIGKILL || sig == signal::SIGSTOP {
            return Err(-errno::EINVAL);
        }
        table[idx] = act;
    }
    Ok(old)
}

/// Inspect or update the current thread's signal mask (`rt_sigprocmask`).
///
/// # Errors
/// Returns `-EINVAL` for unknown `how`.
pub fn rt_sigprocmask(how: u64, new_set: Option<u64>) -> Result<u64, i64> {
    let unmaskable = jobctl::UNMASKABLE_SIGNAL_MASK;
    with_current_mut(|task| {
        let old = task.sig_mask;
        if let Some(set) = new_set {
            match how {
                signal::SIG_BLOCK => task.sig_mask |= set,
                signal::SIG_UNBLOCK => task.sig_mask &= !set,
                signal::SIG_SETMASK => task.sig_mask = set,
                _ => return Err(-errno::EINVAL),
            }
            task.sig_mask &= !unmaskable;
        }
        Ok(old)
    })
    .unwrap_or(Err(-errno::ESRCH))
}

/// Install a temporary signal mask for an atomic-sigmask syscall (`pselect6`),
/// saving the caller's previous mask until [`restore_saved_sigmask`] or signal delivery.
pub fn set_temporary_sigmask(new_mask: u64) {
    let _ = with_current_mut(|task| {
        kernel_core::select::install_temporary_sigmask(
            &mut task.sig_mask,
            &mut task.saved_sigmask,
            new_mask,
        );
    });
}

/// Restore the signal mask saved by [`set_temporary_sigmask`], if still active.
pub fn restore_saved_sigmask() {
    let _ = with_current_mut(|task| {
        kernel_core::select::restore_saved_sigmask(&mut task.sig_mask, &mut task.saved_sigmask);
    });
}

/// Return the calling thread's pending, currently blocked signal bitmask (`rt_sigpending`).
#[must_use]
pub fn rt_sigpending() -> u64 {
    with_current(|task| {
        (task.pending_signals | task.shared_signals.lock().pending_mask()) & task.sig_mask
    })
    .unwrap_or(0)
}

/// Dequeue one pending signal matching `wait_mask` (`rt_sigtimedwait`).
#[must_use]
pub fn dequeue_pending_signal(wait_mask: u64) -> Option<SigInfo> {
    with_current_mut(|task| {
        task.sig_queue
            .dequeue(&mut task.pending_signals, wait_mask)
            .or_else(|| task.shared_signals.lock().dequeue(wait_mask))
    })
    .flatten()
}

fn find_siginfo_target(sched: &Scheduler, tgid_u32: u32, thread_id: Option<i32>) -> Option<u32> {
    let is_live_in_group =
        |t: &Task| t.tgid == tgid_u32 && !matches!(t.state, TaskState::Zombie(_) | TaskState::Dead);
    if let Some(tid) = thread_id {
        let thread_u32 = tid.cast_unsigned();
        return sched
            .tasks
            .get(&thread_u32)
            .filter(|t| is_live_in_group(t))
            .map(|t| t.pid);
    }
    if sched
        .tasks
        .get(&tgid_u32)
        .is_some_and(|t| is_live_in_group(t))
    {
        return Some(tgid_u32);
    }
    sched
        .tasks
        .values()
        .find(|t| is_live_in_group(t))
        .map(|t| t.pid)
}

fn wake_group_for_shared_signal(
    sched: &mut Scheduler,
    tgid_u32: u32,
    sig: u32,
    wake_list: &mut Vec<u32>,
) -> bool {
    let cancel_bits = if sig == signal::SIGCONT {
        jobctl::STOP_SIGNAL_MASK
    } else if jobctl::is_stop_signal(sig) {
        1u64 << (signal::SIGCONT - 1)
    } else {
        0
    };
    let wake_for_sig = sig == signal::SIGCONT || sig == proc::SIGKILL;
    let mut resume_group = false;
    for task in sched.tasks.values_mut() {
        if task.tgid != tgid_u32 || matches!(task.state, TaskState::Zombie(_) | TaskState::Dead) {
            continue;
        }
        if cancel_bits != 0 {
            task.sig_queue
                .cancel_mask(&mut task.pending_signals, cancel_bits);
        }
        let was_stopped = matches!(task.state, TaskState::Stopped(_));
        if matches!(task.state, TaskState::Sleeping(_)) || (wake_for_sig && was_stopped) {
            task.state = TaskState::Ready;
            wake_list.push(task.pid);
        }
        if sig == signal::SIGCONT && was_stopped {
            resume_group = true;
        }
    }
    resume_group
}

/// Queue a signal with `SigInfo` to a process (`thread_id == None`) or thread (`thread_id == Some(tid)`).
///
/// # Errors
/// Returns `-EINVAL`, `-ESRCH`, `-EPERM`, or `-EAGAIN` when the RT queue is full.
pub fn queue_siginfo(
    proc_id: i32,
    thread_id: Option<i32>,
    sig: u32,
    mut info: SigInfo,
) -> Result<(), i64> {
    if sig > 64 || proc_id <= 0 || thread_id.is_some_and(|tid| tid <= 0) {
        return Err(-errno::EINVAL);
    }
    let caller_pid = current_pid();
    let mut sched = SCHEDULER.lock();
    let (caller_cred, caller_tgid) = sched.tasks.get(&caller_pid).map_or_else(
        || (kernel_core::cred::Credentials::root(), 0),
        |t| (t.cred, t.tgid),
    );
    let tgid_u32 = proc_id.cast_unsigned();
    let Some(dest_pid) = find_siginfo_target(&sched, tgid_u32, thread_id) else {
        return Err(-errno::ESRCH);
    };

    let mut wake_list = Vec::new();
    let mut resume_group = false;
    {
        let task = sched.tasks.get_mut(&dest_pid).ok_or(-errno::ESRCH)?;
        if !caller_cred.can_signal(&task.cred) {
            return Err(-errno::EPERM);
        }
        kernel_core::sigqueue::validate_sigqueueinfo(info.si_code, task.tgid == caller_tgid)?;
        if sig > 0 && task.pid != 1 {
            info.si_signo = sig.cast_signed();
            if thread_id.is_some() {
                task.sig_queue.enqueue(&mut task.pending_signals, info)?;
                if sig == signal::SIGCONT {
                    task.shared_signals
                        .lock()
                        .cancel_mask(jobctl::STOP_SIGNAL_MASK);
                } else if jobctl::is_stop_signal(sig) {
                    task.shared_signals
                        .lock()
                        .cancel_mask(1u64 << (signal::SIGCONT - 1));
                }
                let wake_for_sig = sig == signal::SIGCONT || sig == proc::SIGKILL;
                let was_stopped = matches!(task.state, TaskState::Stopped(_));
                if matches!(task.state, TaskState::Sleeping(_)) || (wake_for_sig && was_stopped) {
                    task.state = TaskState::Ready;
                    wake_list.push(dest_pid);
                }
                if sig == signal::SIGCONT && was_stopped {
                    resume_group = true;
                }
            } else {
                task.shared_signals.lock().enqueue(info)?;
            }
        }
    }

    if sig > 0 && dest_pid != 1 && thread_id.is_none() {
        resume_group = wake_group_for_shared_signal(&mut sched, tgid_u32, sig, &mut wake_list);
    }

    if resume_group {
        resume_stopped_tgids(&mut sched, &[tgid_u32], &mut wake_list);
    }
    for wake_pid in wake_list {
        if !sched.ready.contains(&wake_pid) {
            sched.ready.push_back(wake_pid);
        }
    }
    Ok(())
}

/// Terminate the current task if an unmasked fatal signal with default action is pending.
pub fn check_pending_signals() {
    let sig = with_current(|task| {
        let s = first_deliverable_signal(task)?;
        let act = task.sig_actions.lock()[(s - 1) as usize];
        (act.handler == 0 && !is_default_ignored(s) && !jobctl::is_stop_signal(s)).then_some(s)
    })
    .flatten();
    if let Some(s) = sig {
        let status = i32::try_from(s & 0x7f).unwrap_or(9);
        exit_group(status);
    }
}

const fn is_default_ignored(sig: u32) -> bool {
    jobctl::is_default_ignored(sig)
}

fn stop_current_group(sig: u32) {
    let pid = current_pid();
    let tgid = with_current(|t| t.tgid).unwrap_or(pid);
    {
        let mut sched = SCHEDULER.lock();
        let mut parent_pid = 0;
        let mut child_uid = 0;
        let sigcont_bit = 1u64 << (signal::SIGCONT - 1);
        for task in sched.tasks.values_mut() {
            if task.tgid == tgid && !matches!(task.state, TaskState::Zombie(_) | TaskState::Dead) {
                task.sig_queue
                    .cancel_mask(&mut task.pending_signals, sigcont_bit);
                if task.pid == task.tgid {
                    parent_pid = task.ppid;
                    child_uid = task.cred.uid;
                    task.wait_stopped = Some(sig);
                    task.wait_continued = false;
                    task.shared_signals.lock().cancel_mask(sigcont_bit);
                }
                if task.pid != pid && !matches!(task.state, TaskState::Stopped(_)) {
                    task.state = TaskState::Stopped(sig);
                }
            }
        }
        notify_parent_sigchld(
            &mut sched,
            parent_pid,
            true,
            SigInfo::child(
                signal::CLD_STOPPED,
                tgid.cast_signed(),
                child_uid,
                sig.cast_signed(),
            ),
        );
    }
    let _ = switch_out_inner(TaskState::Stopped(sig), false);
}

/// Deliver one pending unmasked signal right before returning to EL0 (`handle_el0_sync`/`irq`).
pub fn deliver_pending_signals(frame: &mut TrapFrame) {
    loop {
        let next = with_current_mut(|task| {
            let sigkill_bit = 1u64 << (proc::SIGKILL - 1);
            let mut deliverable = !task.sig_mask | sigkill_bit;
            let dequeue_any = |task: &mut Task, mask: u64| {
                task.sig_queue
                    .dequeue(&mut task.pending_signals, mask)
                    .or_else(|| task.shared_signals.lock().dequeue(mask))
            };
            let info = if let Some(si) = dequeue_any(task, deliverable) {
                si
            } else {
                kernel_core::select::restore_saved_sigmask(
                    &mut task.sig_mask,
                    &mut task.saved_sigmask,
                );
                deliverable = !task.sig_mask | sigkill_bit;
                dequeue_any(task, deliverable)?
            };
            let sig = u32::try_from(info.si_signo).ok()?;
            let mut actions = task.sig_actions.lock();
            let act = actions[(sig - 1) as usize];
            if (act.flags & signal::SA_RESETHAND) != 0 && act.handler >= 2 {
                actions[(sig - 1) as usize] = KernelSigAction::default();
            }
            drop(actions);
            let old_mask = if act.handler >= 2 && sig != signal::SIGSTOP {
                kernel_core::select::deliver_handler_sigmask(
                    &mut task.sig_mask,
                    &mut task.saved_sigmask,
                    sig,
                    act.mask,
                    (act.flags & signal::SA_NODEFER) != 0,
                )
            } else {
                task.sig_mask
            };
            Some((sig, info, act, old_mask))
        })
        .flatten();

        let Some((sig, info, act, old_mask)) = next else {
            return;
        };
        if sig == signal::SIGSTOP || (act.handler == 0 && jobctl::is_stop_signal(sig)) {
            stop_current_group(sig);
            continue;
        }
        if act.handler == 1 {
            // SIG_IGN
            continue;
        }
        if act.handler == 0 {
            if is_default_ignored(sig) {
                continue;
            }
            let status = i32::try_from(sig & 0x7f).unwrap_or(9);
            exit_group(status);
        }

        deliver_signal_frame(frame, sig, info, act, old_mask, 0);
        return;
    }
}

/// End the process with `SIGSEGV` because no signal frame fits below `sp`. Prints one line,
/// as the process cannot report this itself.
fn kill_bad_signal_stack(sp: u64, errno: i64) -> ! {
    kprintln!(
        "HATOS-kernel: bad signal stack (pid {}, sp_el0 {:#x}, errno {})",
        current_pid(),
        sp,
        errno
    );
    exit_group(11)
}

/// Push a Linux `rt_sigframe` onto the EL0 stack and redirect `frame` to `act.handler`.
///
/// `fault_address` is `sigcontext.fault_address`: the faulting address, or 0.
fn deliver_signal_frame(
    frame: &mut TrapFrame,
    sig: u32,
    info: SigInfo,
    act: KernelSigAction,
    old_mask: u64,
    fault_address: u64,
) {
    let mut cpu = sigframe::Machine {
        regs: frame.regs,
        sp: frame.sp_el0,
        pc: frame.elr_el1,
        pstate: frame.spsr_el1,
    };
    let Some(layout) = sigframe::frame_layout(cpu.sp) else {
        kill_bad_signal_stack(cpu.sp, errno::EFAULT);
    };
    let uframe = sigframe::build_frame(
        info.to_bytes(),
        &cpu,
        fault_address,
        old_mask,
        &read_fp_state(),
    );
    // The `{ x29, x30 }` record lets unwinders step from the handler into the interrupted code.
    let record = [cpu.regs[29], cpu.regs[30]];
    if let Err(error) = uaccess::write_pod(layout.frame, &uframe)
        .and_then(|()| uaccess::write_pod(layout.record, &record))
    {
        kill_bad_signal_stack(cpu.sp, -error);
    }
    sigframe::enter_handler(
        &mut cpu,
        layout,
        sig,
        &act,
        crate::mm::vm::SIGRETURN_TRAMPOLINE_VA,
    );
    frame.regs = cpu.regs;
    frame.sp_el0 = cpu.sp;
    frame.elr_el1 = cpu.pc;
}

/// Synchronously deliver `SIGBUS` (`7`) to the current process, consulting any installed
/// `rt_sigaction` handler when `SIGBUS` is unblocked and falling back to default termination (#47).
pub fn deliver_sync_sigbus(frame: &mut TrapFrame, fault_addr: u64) {
    const SIGBUS: u32 = signal::SIGBUS;
    let sig_bit = 1u64 << (SIGBUS - 1);
    let delivery = with_current_mut(|task| {
        if (task.sig_mask & sig_bit) != 0 {
            return None;
        }
        let mut actions = task.sig_actions.lock();
        let act = actions[(SIGBUS - 1) as usize];
        if act.handler < 2 {
            return None;
        }
        if (act.flags & signal::SA_RESETHAND) != 0 {
            actions[(SIGBUS - 1) as usize] = KernelSigAction::default();
        }
        drop(actions);
        let old_mask = kernel_core::select::deliver_handler_sigmask(
            &mut task.sig_mask,
            &mut task.saved_sigmask,
            SIGBUS,
            act.mask,
            (act.flags & signal::SA_NODEFER) != 0,
        );
        Some((act, old_mask))
    })
    .flatten();

    let Some((act, old_mask)) = delivery else {
        exit_group(SIGBUS.cast_signed());
    };
    let addr_bytes = fault_addr.to_le_bytes();
    let info = SigInfo {
        si_signo: SIGBUS.cast_signed(),
        si_errno: 0,
        si_code: signal::BUS_ADRERR,
        // Linux 64-bit siginfo_t places `_sigfault._addr` at byte offset 16 (overlapping `si_pid`/`si_uid`).
        si_pid: i32::from_le_bytes([addr_bytes[0], addr_bytes[1], addr_bytes[2], addr_bytes[3]]),
        si_uid: u32::from_le_bytes([addr_bytes[4], addr_bytes[5], addr_bytes[6], addr_bytes[7]]),
        ..SigInfo::default()
    };
    deliver_signal_frame(frame, SIGBUS, info, act, old_mask, fault_addr);
}

/// Restore the interrupted registers, FP/NEON state and signal mask on `rt_sigreturn`.
///
/// A frame that fails a check ends the thread with `SIGSEGV`.
pub fn sigreturn(frame: &mut TrapFrame) {
    let Some((cpu, fp, sigmask)) = read_signal_frame(frame.sp_el0) else {
        exit_current(11);
    };
    frame.regs = cpu.regs;
    frame.sp_el0 = cpu.sp;
    frame.elr_el1 = cpu.pc;
    frame.spsr_el1 = cpu.pstate;
    write_fp_state(&fp);
    let _ = with_current_mut(|task| {
        task.sig_mask = kernel_core::select::sanitize_sigreturn_mask(sigmask);
    });
}

/// Read and check the signal frame at `sp`. Everything is read and checked before the caller
/// changes a register, because the frame lives in EL0-writable memory.
fn read_signal_frame(sp: u64) -> Option<(sigframe::Machine, sigframe::FpState, u64)> {
    // Stateless validation matching Linux `arch/arm64/kernel/signal.c` (#46): `sp` must be a
    // 16-byte-aligned user address covering the whole `rt_sigframe`.
    kernel_core::sigframe::validate_frame_pointer(sp, sigframe::FRAME_SIZE, uaccess::USER_VA_LIMIT)
        .ok()?;
    let saved =
        uaccess::read_pod::<sigframe::CpuRegs>(sp + sigframe::MCONTEXT_OFFSET as u64).ok()?;
    // Never ERET to an attacker-chosen PSTATE/PC/SP.
    kernel_core::sigframe::validate_user_context(
        saved.pstate,
        saved.pc,
        saved.sp,
        uaccess::USER_VA_LIMIT,
    )
    .ok()?;
    let sigmask_va = sp + core::mem::offset_of!(sigframe::SigFrame, uc_sigmask) as u64;
    let sigmask = uaccess::read_pod::<u64>(sigmask_va).ok()?;
    let records = sp + sigframe::RESERVED_OFFSET as u64;
    let fpsimd = sigframe::find_fpsimd(|offset| {
        uaccess::read_pod::<sigframe::CtxHead>(records + offset as u64).ok()
    })
    .ok()?;
    let fp = uaccess::read_pod::<sigframe::FpsimdContext>(records + fpsimd as u64)
        .ok()?
        .state();
    let cpu = sigframe::Machine {
        regs: saved.regs,
        sp: saved.sp,
        pc: saved.pc,
        pstate: saved.pstate,
    };
    Some((cpu, fp, sigmask))
}

/// Yield the calling task back to the ready queue.
pub fn yield_now() {
    let _ = switch_out_inner(TaskState::Ready, false);
}

/// Put the calling task to sleep for at least `duration_ns` nanoseconds.
pub fn sleep_ns(duration_ns: u64) {
    let wake = drivers::timer::uptime_ns().saturating_add(duration_ns);
    let _ = switch_out_inner(TaskState::Sleeping(wake), false);
}

/// Put the calling task to sleep for at most `duration_ns` nanoseconds, returning `true`
/// immediately without sleeping if an interrupting signal is already pending.
#[must_use]
pub fn sleep_interruptible_ns(duration_ns: u64) -> bool {
    let wake = drivers::timer::uptime_ns().saturating_add(duration_ns);
    switch_out_inner(TaskState::Sleeping(wake), true)
}

/// Account elapsed user-mode nanoseconds for the current task and enforce `RLIMIT_CPU`.
pub fn account_user_time() {
    let now = drivers::timer::uptime_ns();
    let pid = current_pid();
    if pid == 0 {
        return;
    }
    let mut sched = SCHEDULER.lock();
    let Some((tgid, rlimits, delta)) = sched.tasks.get_mut(&pid).map(|task| {
        let delta = if task.last_acct_ns != 0 {
            now.saturating_sub(task.last_acct_ns)
        } else {
            0
        };
        task.last_acct_ns = now;
        task.cpu_acct.record_user(delta);
        (task.tgid, task.rlimits.clone(), delta)
    }) else {
        return;
    };
    if delta == 0 {
        return;
    }
    let total_ns = sched
        .tasks
        .values()
        .filter(|t| t.tgid == tgid)
        .fold(0u64, |acc, t| acc.saturating_add(t.cpu_acct.total_ns()));
    let cpu_acct = CpuAccounting {
        user_ns: total_ns,
        ..CpuAccounting::default()
    };
    let limit = rlimits.lock().get(rlimit::RLIMIT_CPU).unwrap_or(RLimit64 {
        rlim_cur: rlimit::RLIM_INFINITY,
        rlim_max: rlimit::RLIM_INFINITY,
    });
    let action = cpu_acct.check_cpu_limit(limit);
    if let Some(task) = sched.tasks.get_mut(&pid) {
        match action {
            CpuLimitAction::Ok => {}
            CpuLimitAction::SoftExceeded => {
                task.pending_signals |= 1u64 << (proc::SIGXCPU - 1);
            }
            CpuLimitAction::HardExceeded => {
                task.pending_signals |= 1u64 << (proc::SIGKILL - 1);
            }
        }
    }
}

/// Account elapsed kernel-mode nanoseconds for the current task.
pub fn account_sys_time() {
    let now = drivers::timer::uptime_ns();
    let pid = current_pid();
    if pid == 0 {
        return;
    }
    let _ = with_current_mut(|task| {
        if task.last_acct_ns != 0 {
            task.cpu_acct
                .record_sys(now.saturating_sub(task.last_acct_ns));
        }
        task.last_acct_ns = now;
    });
}

/// Called from `handle_el0_irq` when a 100 Hz timer tick fires while in EL0.
pub fn on_timer_tick() {
    let pid = current_pid();
    if pid == 0 {
        return;
    }
    account_user_time();
    let should_yield = with_current_mut(|task| {
        if task.quantum_left > 1 {
            task.quantum_left -= 1;
            false
        } else {
            task.quantum_left = kernel_core::resource::nice_to_quantum_ticks(task.nice);
            true
        }
    })
    .unwrap_or(false);
    if should_yield {
        yield_now();
    }
}

fn switch_out_inner(next_state: TaskState, check_signals: bool) -> bool {
    let cpu_id = arch::cpu_id().min(MAX_CPUS - 1);
    let pid = CPU_SLOTS[cpu_id].current_pid.load(Ordering::Acquire);
    if pid == 0 {
        return false;
    }

    let (sched_ptr, saved_daif) = SCHEDULER.lock_raw();
    // SAFETY: We hold `SCHEDULER` exclusively via `lock_raw()`.
    let sched = unsafe { &mut *sched_ptr };
    let old_ctx = if let Some(task) = sched.tasks.get_mut(&pid) {
        if check_signals && task_has_interrupting_signal(task) {
            // SAFETY: Releasing lock before returning without sleeping.
            unsafe { SCHEDULER.unlock_raw(saved_daif) };
            return true;
        }
        let now = drivers::timer::uptime_ns();
        if task.last_acct_ns != 0 {
            task.cpu_acct
                .record_sys(now.saturating_sub(task.last_acct_ns));
        }
        task.last_acct_ns = now;
        task.state = next_state;
        if next_state == TaskState::Ready {
            sched.ready.push_back(pid);
        }
        &raw mut task.ctx
    } else {
        // SAFETY: Releasing lock before returning.
        unsafe { SCHEDULER.unlock_raw(saved_daif) };
        return false;
    };

    let sched_ctx = CPU_SLOTS[cpu_id].sched_ctx.get().cast_const();
    // SAFETY: Both `old_ctx` and `sched_ctx` are pinned; lock remains held across the switch.
    unsafe {
        switch_context(old_ctx, sched_ctx);
    }
    // SAFETY: `run_scheduler_loop` acquired `SCHEDULER` via `lock_raw()` before switching to us;
    // restore this task's own `saved_daif`, never the scheduler's.
    unsafe {
        SCHEDULER.unlock_raw(saved_daif);
    }
    false
}

/// Release the `SCHEDULER` spinlock handed off across `switch_context` for a newly spawned/forked
/// task before `child_ret_from_fork` executes `eret` to EL0 (`SPSR_EL1 = 0`).
#[unsafe(no_mangle)]
pub extern "C" fn sched_after_switch() {
    const DAIF_IRQ_MASK: u64 = 1 << 7;
    // SAFETY: `run_scheduler_loop` acquired `SCHEDULER` via `lock_raw()` before switching to us;
    // keep IRQs masked until `child_ret_from_fork` runs `eret`.
    unsafe {
        SCHEDULER.unlock_raw(DAIF_IRQ_MASK);
    }
}

/// Per-CPU idle/scheduler loop entered by CPU 0 (after spawning PID 1) and CPUs 1..3.
static LAST_WAKE_NS: core::sync::atomic::AtomicU64 = core::sync::atomic::AtomicU64::new(0);
pub fn run_scheduler_loop(cpu_id: usize) -> ! {
    let slot = cpu_id.min(MAX_CPUS - 1);
    loop {
        let (sched_ptr, saved_daif) = SCHEDULER.lock_raw();
        // SAFETY: We hold `SCHEDULER` exclusively via `lock_raw()`.
        let sched = unsafe { &mut *sched_ptr };
        let now_ns = drivers::timer::uptime_ns();
        let last = LAST_WAKE_NS.load(core::sync::atomic::Ordering::Relaxed);
        // Throttle to ~1 kHz. Sleeper and timer granularity is millisecond-scale;
        // without this, the per-iteration scheduler loop on every CPU hammers the
        // per-task signal and timer locks.
        if now_ns.saturating_sub(last) >= 1_000_000
            && LAST_WAKE_NS
                .compare_exchange(
                    last,
                    now_ns,
                    core::sync::atomic::Ordering::Relaxed,
                    core::sync::atomic::Ordering::Relaxed,
                )
                .is_ok()
        {
            sched.wake_sleepers(now_ns);
        }

        let mut picked: Option<(u32, u64, *const CpuContext)> = None;
        while let Some(pid) = sched.ready.pop_front() {
            if let Some(task) = sched.tasks.get_mut(&pid)
                && task.state == TaskState::Ready
                && task.vm.is_some()
            {
                task.state = TaskState::Running(slot);
                task.last_acct_ns = drivers::timer::uptime_ns();
                let ttbr0 = task.ttbr0;
                let ctx_ptr: *const CpuContext = &raw const task.ctx;
                picked = Some((pid, ttbr0, ctx_ptr));
                break;
            }
        }

        if let Some((pid, ttbr0, next_ctx)) = picked {
            CPU_SLOTS[slot].current_pid.store(pid, Ordering::Release);
            // Switch TTBR0_EL1 to the chosen process's address space before switching stacks.
            pmap::clear_boot_identity_map(ttbr0);
            let sched_ctx = CPU_SLOTS[slot].sched_ctx.get();
            // SAFETY: `sched_ctx` and `next_ctx` are pinned; lock is released inside the resumed task.
            unsafe {
                switch_context(sched_ctx, next_ctx);
            }
            // Returned from `switch_out` / `exit_current` with `SCHEDULER` lock held!
            CPU_SLOTS[slot].current_pid.store(0, Ordering::Release);
            // Collect dead subthreads now that this CPU is safely back on `sched_ctx`.
            let dead_pids: Vec<u32> = sched
                .tasks
                .iter()
                .filter_map(|(&p, t)| (t.state == TaskState::Dead).then_some(p))
                .collect();
            let mut reaped = Vec::with_capacity(dead_pids.len());
            for dp in dead_pids {
                if let Some(t) = sched.tasks.remove(&dp) {
                    reaped.push(t);
                }
            }
            // SAFETY: The switched-out task handed `SCHEDULER` lock back to us;
            // restore the scheduler loop's own `saved_daif` (IRQs enabled), never the task's.
            unsafe {
                SCHEDULER.unlock_raw(saved_daif);
            }
            drop(reaped);
        } else {
            // SAFETY: No runnable task; release lock before polling net / idling.
            unsafe {
                SCHEDULER.unlock_raw(saved_daif);
            }
            if slot == 0 {
                crate::net::poll_periodic();
                crate::drivers::hid::poll_periodic();
                crate::drivers::audio::poll_periodic();
                crate::drivers::thermal::poll_periodic();
                crate::vfs::poll_periodic();
                // Keep CPU 0 executing while idle. Under QEMU TCG the virtual clock
                // (CNTPCT) advances only while a vCPU runs, so once every CPU enters
                // `wfi` the armed one-shot CNTP tick never fires. USB and network RX
                // are poll-only, so nothing else can wake the system and it stalls
                // until outside events happen to arrive. Spinning here keeps the tick
                // chain and every timed sleep alive; on real hardware the counter runs
                // regardless, so this only costs idle power on one core.
                core::hint::spin_loop();
            } else {
                arch::wfi();
            }
        }
    }
}

fn read_tpidr_el0() -> u64 {
    let val: u64;
    // SAFETY: Reading `TPIDR_EL0` in EL1 has no side effects.
    unsafe {
        core::arch::asm!("mrs {0}, tpidr_el0", out(reg) val, options(nomem, nostack, preserves_flags));
    }
    val
}

fn write_tpidr_el0(val: u64) {
    // SAFETY: Writing `TPIDR_EL0` sets the user-space TLS base pointer.
    unsafe {
        core::arch::asm!("msr tpidr_el0, {0}", in(reg) val, options(nomem, nostack, preserves_flags));
    }
}

/// Set the process group ID (`setpgid`) of `target_pid` (`0` = current process).
///
/// # Errors
/// Returns `-ESRCH` if the target process does not exist.
pub fn setpgid(target_pid: u32, group_id: u32) -> Result<(), i64> {
    let cur = current_pid();
    let resolved = if target_pid == 0 { cur } else { target_pid };
    let new_group = if group_id == 0 { resolved } else { group_id };
    let mut sched = SCHEDULER.lock();
    let task = sched.tasks.get_mut(&resolved).ok_or(-errno::ESRCH)?;
    let sid = task.sid;
    task.pgid = new_group;
    notify_orphaned_stopped_groups(&mut sched, sid);
    Ok(())
}

/// Create a new session and process group (`setsid`).
///
/// # Errors
/// Returns `-ESRCH` if no current task exists.
pub fn setsid() -> Result<u32, i64> {
    with_current_mut(|task| {
        task.sid = task.pid;
        task.pgid = task.pid;
        task.ctty = None;
        task.pid
    })
    .ok_or(-errno::ESRCH)
}

/// Get the process group ID (`getpgid`) of `target_pid` (`0` = current process).
///
/// # Errors
/// Returns `-ESRCH` if the target process does not exist.
pub fn getpgid(target_pid: u32) -> Result<u32, i64> {
    let pid = if target_pid == 0 {
        current_pid()
    } else {
        target_pid
    };
    let sched = SCHEDULER.lock();
    sched.tasks.get(&pid).map(|t| t.pgid).ok_or(-errno::ESRCH)
}

/// Snapshot the calling task's POSIX credentials (defaulting to root during early kernel boot).
#[must_use]
pub fn current_cred() -> kernel_core::cred::Credentials {
    with_current(|t| t.cred).unwrap_or_else(kernel_core::cred::Credentials::root)
}

/// Apply a fallible credential transition to the calling task (`setuid`, `setgid`, `setresuid`, `setresgid`).
///
/// # Errors
/// Returns `-EPERM`, `-EINVAL`, or `-ESRCH`.
pub fn update_current_cred<F>(f: F) -> Result<(), i64>
where
    F: FnOnce(&mut kernel_core::cred::Credentials) -> Result<(), i64>,
{
    update_current_cred_with(f)
}

/// Apply a credential transition to the calling task and return a value from it.
///
/// # Errors
/// Returns `-EPERM`, `-EINVAL`, or `-ESRCH`.
pub fn update_current_cred_with<T, F>(f: F) -> Result<T, i64>
where
    F: FnOnce(&mut kernel_core::cred::Credentials) -> Result<T, i64>,
{
    let pid = current_pid();
    let mut sched = SCHEDULER.lock();
    let task = sched.tasks.get_mut(&pid).ok_or(-errno::ESRCH)?;
    f(&mut task.cred)
}

/// Select the largest non-init task and queue `SIGKILL` (`9`) to relieve physical memory pressure.
#[must_use]
pub fn oom_kill_largest() -> Option<u32> {
    let caller = with_current(|task| task.tgid).unwrap_or_else(current_pid);
    let mut candidates = Vec::new();
    for (pid, vm) in live_address_spaces() {
        if pid == caller || pid <= 1 {
            continue;
        }
        let Some(vm) = vm.try_lock() else { continue };
        candidates.push(kernel_core::oom::OomCandidate {
            pid,
            rss_pages: vm.mapped_page_count(),
            oom_score_adj: 0,
            is_init: false,
        });
    }
    let victim_pid = kernel_core::oom::select_oom_victim(&candidates)?;
    let mut sched = SCHEDULER.lock();
    if let Some(victim) = sched.tasks.get_mut(&victim_pid)
        && !matches!(victim.state, TaskState::Zombie(_) | TaskState::Dead)
    {
        victim.pending_signals |= 1u64 << (9 - 1);
        if matches!(victim.state, TaskState::Sleeping(_)) {
            victim.state = TaskState::Ready;
            sched.ready.push_back(victim_pid);
        }
        return Some(victim_pid);
    }
    None
}

/// Snapshot the live task address spaces without taking any of their locks.
pub fn live_address_spaces() -> Vec<(u32, Arc<IrqSpinLock<VmSpace>>)> {
    SCHEDULER
        .lock()
        .tasks
        .values()
        .filter(|task| !matches!(task.state, TaskState::Zombie(_) | TaskState::Dead))
        .filter_map(|task| Some((task.tgid, task.vm.clone()?)))
        .collect()
}

pub fn current_umask() -> u32 {
    with_current(|task| task.umask.clone()).map_or(0o022, |mask| *mask.lock())
}

pub fn set_umask(value: u64) -> i64 {
    with_current(|task| task.umask.clone()).map_or(0o022, |mask| {
        i64::from(core::mem::replace(
            &mut *mask.lock(),
            u32::try_from(value & 0o777).unwrap_or(0),
        ))
    })
}

/// Queue signal `sig` on the currently running thread.
pub fn queue_signal_current(sig: u32) {
    if (1..=64).contains(&sig) {
        let _ = with_current_mut(|task| {
            task.pending_signals |= 1u64 << (sig - 1);
        });
    }
}

/// Read the calling process's current `RLimit64` for `resource`.
#[must_use]
pub fn current_rlimit(resource: usize) -> RLimit64 {
    with_current(|t| t.rlimits.clone())
        .and_then(|r| r.lock().get(resource).ok())
        .unwrap_or(RLimit64 {
            rlim_cur: rlimit::RLIM_INFINITY,
            rlim_max: rlimit::RLIM_INFINITY,
        })
}

/// Read or update `resource` limit for `target_pid` (`0` = current process).
///
/// # Errors
/// Returns `-ESRCH`, `-EINVAL`, or `-EPERM`.
pub fn prlimit64(
    target_pid: u32,
    resource: usize,
    new_limit: Option<RLimit64>,
) -> Result<RLimit64, i64> {
    let resolved = if target_pid == 0 {
        current_pid()
    } else {
        target_pid
    };
    let caller_cred = current_cred();
    let (rlimits, target_cred) = {
        let sched = SCHEDULER.lock();
        let target = sched.tasks.get(&resolved).ok_or(-errno::ESRCH)?;
        (target.rlimits.clone(), target.cred)
    };
    if let Some(new_lim) = new_limit {
        if resolved != current_pid()
            && !caller_cred.is_privileged(kernel_core::cred::CAP_SYS_RESOURCE)
            && caller_cred.euid != target_cred.uid
            && caller_cred.euid != target_cred.euid
        {
            return Err(-errno::EPERM);
        }
        let has_cap = caller_cred.is_privileged(kernel_core::cred::CAP_SYS_RESOURCE);
        rlimits.lock().set(resource, new_lim, has_cap)
    } else {
        rlimits.lock().get(resource)
    }
}

/// Snapshot CPU time accounting for `RUSAGE_SELF`, `RUSAGE_CHILDREN`, or `RUSAGE_THREAD`.
///
/// # Errors
/// Returns `-EINVAL` if `who` is not a supported `RUSAGE_*` constant.
pub fn get_cpu_acct(who: i32) -> Result<CpuAccounting, i64> {
    use kernel_core::abi::rusage;
    match who {
        rusage::RUSAGE_THREAD => Ok(with_current(|t| t.cpu_acct).unwrap_or_default()),
        rusage::RUSAGE_SELF | rusage::RUSAGE_CHILDREN => {
            let tgid = with_current(|t| t.tgid).unwrap_or_else(current_pid);
            let sched = SCHEDULER.lock();
            let mut sum = CpuAccounting::default();
            for task in sched.tasks.values().filter(|t| t.tgid == tgid) {
                sum.user_ns = sum.user_ns.saturating_add(task.cpu_acct.user_ns);
                sum.sys_ns = sum.sys_ns.saturating_add(task.cpu_acct.sys_ns);
                sum.child_user_ns = sum
                    .child_user_ns
                    .saturating_add(task.cpu_acct.child_user_ns);
                sum.child_sys_ns = sum.child_sys_ns.saturating_add(task.cpu_acct.child_sys_ns);
            }
            Ok(sum)
        }
        _ => Err(-errno::EINVAL),
    }
}

/// Total CPU nanoseconds consumed by the calling thread (`CLOCK_THREAD_CPUTIME_ID`).
#[must_use]
pub fn thread_cputime_ns() -> u64 {
    with_current(|t| t.cpu_acct.total_ns()).unwrap_or(0)
}

/// Total CPU nanoseconds consumed by the calling process (`CLOCK_PROCESS_CPUTIME_ID`).
#[must_use]
pub fn process_cputime_ns() -> u64 {
    get_cpu_acct(kernel_core::abi::rusage::RUSAGE_SELF).map_or(0, |acct| acct.total_ns())
}

/// `getpriority(which, who)` returning Linux raw value `20 - nice` (`1..=40`).
///
/// # Errors
/// Returns `-EINVAL` for invalid `which` or `-ESRCH` if no matching process exists.
pub fn getpriority(which: u64, who: u32) -> Result<i64, i64> {
    let caller = current_pid();
    let sched = SCHEDULER.lock();
    let caller_task = sched.tasks.get(&caller).ok_or(-errno::ESRCH)?;
    let best_nice = match which {
        prio::PRIO_PROCESS => {
            let pid = if who == 0 { caller } else { who };
            sched.tasks.get(&pid).map(|t| t.nice).ok_or(-errno::ESRCH)?
        }
        prio::PRIO_PGRP => {
            let pgid = if who == 0 { caller_task.pgid } else { who };
            sched
                .tasks
                .values()
                .filter(|t| t.pgid == pgid)
                .map(|t| t.nice)
                .min()
                .ok_or(-errno::ESRCH)?
        }
        prio::PRIO_USER => {
            let uid = if who == 0 { caller_task.cred.uid } else { who };
            sched
                .tasks
                .values()
                .filter(|t| t.cred.uid == uid)
                .map(|t| t.nice)
                .min()
                .ok_or(-errno::ESRCH)?
        }
        _ => return Err(-errno::EINVAL),
    };
    Ok(kernel_core::resource::nice_to_linux_getpriority(best_nice))
}

/// `setpriority(which, who, niceval)` with POSIX permission checks.
///
/// # Errors
/// Returns `-EINVAL`, `-ESRCH`, `-EPERM`, or `-EACCES`.
pub fn setpriority(which: u64, who: u32, niceval: i32) -> Result<(), i64> {
    let caller = current_pid();
    let mut sched = SCHEDULER.lock();
    let caller_task = sched.tasks.get(&caller).ok_or(-errno::ESRCH)?;
    let caller_euid = caller_task.cred.euid;
    let has_cap = caller_task
        .cred
        .is_privileged(kernel_core::cred::CAP_SYS_NICE);
    let caller_pgid = caller_task.pgid;
    let real_uid = caller_task.cred.uid;

    let matching_pids: Vec<u32> = match which {
        prio::PRIO_PROCESS => {
            let pid = if who == 0 { caller } else { who };
            if sched.tasks.contains_key(&pid) {
                vec![pid]
            } else {
                return Err(-errno::ESRCH);
            }
        }
        prio::PRIO_PGRP => {
            let pgid = if who == 0 { caller_pgid } else { who };
            let pids: Vec<u32> = sched
                .tasks
                .values()
                .filter(|t| t.pgid == pgid)
                .map(|t| t.pid)
                .collect();
            if pids.is_empty() {
                return Err(-errno::ESRCH);
            }
            pids
        }
        prio::PRIO_USER => {
            let uid = if who == 0 { real_uid } else { who };
            let pids: Vec<u32> = sched
                .tasks
                .values()
                .filter(|t| t.cred.uid == uid)
                .map(|t| t.pid)
                .collect();
            if pids.is_empty() {
                return Err(-errno::ESRCH);
            }
            pids
        }
        _ => return Err(-errno::EINVAL),
    };

    let mut first_err = None;
    for pid in matching_pids {
        if let Some(task) = sched.tasks.get_mut(&pid) {
            match kernel_core::resource::validate_setpriority(
                task.nice,
                niceval,
                caller_euid,
                task.cred.uid,
                task.cred.euid,
                has_cap,
            ) {
                Ok(new_nice) => {
                    task.nice = new_nice;
                    task.quantum_left = kernel_core::resource::nice_to_quantum_ticks(new_nice);
                }
                Err(e) if first_err.is_none() => first_err = Some(e),
                Err(_) => {}
            }
        }
    }
    first_err.map_or(Ok(()), Err)
}

/// `sched_getscheduler(pid)`.
///
/// # Errors
/// Returns `-ESRCH` or `-EINVAL`.
pub fn getscheduler(pid: i32) -> Result<u32, i64> {
    if pid < 0 {
        return Err(-errno::EINVAL);
    }
    let resolved = if pid == 0 {
        current_pid()
    } else {
        pid.cast_unsigned()
    };
    SCHEDULER
        .lock()
        .tasks
        .get(&resolved)
        .map(|t| t.sched_policy)
        .ok_or(-errno::ESRCH)
}

/// `sched_setscheduler(pid, policy, priority)`.
///
/// # Errors
/// Returns `-ESRCH`, `-EINVAL`, or `-EPERM`.
pub fn setscheduler(pid: i32, policy: u32, priority: i32) -> Result<(), i64> {
    if pid < 0 {
        return Err(-errno::EINVAL);
    }
    let validated = kernel_core::resource::validate_sched_setscheduler(policy, priority)?;
    let resolved = if pid == 0 {
        current_pid()
    } else {
        pid.cast_unsigned()
    };
    let mut sched = SCHEDULER.lock();
    let task = sched.tasks.get_mut(&resolved).ok_or(-errno::ESRCH)?;
    task.sched_policy = validated;
    Ok(())
}

/// `sched_getparam(pid)` returning `sched_priority` (`0` for `SCHED_OTHER`).
///
/// # Errors
/// Returns `-ESRCH` or `-EINVAL`.
pub fn getparam(pid: i32) -> Result<i32, i64> {
    let _ = getscheduler(pid)?;
    Ok(0)
}

/// `sched_setparam(pid, priority)`.
///
/// # Errors
/// Returns `-ESRCH` or `-EINVAL`.
pub fn setparam(pid: i32, priority: i32) -> Result<(), i64> {
    let policy = getscheduler(pid)?;
    let _ = kernel_core::resource::validate_sched_setscheduler(policy, priority)?;
    Ok(())
}

fn itimer_now_ns(which: usize) -> Result<u64, i64> {
    match which {
        itimer::ITIMER_REAL => Ok(drivers::timer::uptime_ns()),
        itimer::ITIMER_VIRTUAL => Ok(get_cpu_acct(kernel_core::abi::rusage::RUSAGE_SELF)?.user_ns),
        itimer::ITIMER_PROF => Ok(get_cpu_acct(kernel_core::abi::rusage::RUSAGE_SELF)?.total_ns()),
        _ => Err(-errno::EINVAL),
    }
}

/// `getitimer(which)`.
///
/// # Errors
/// Returns `-EINVAL` or `-ESRCH`.
pub fn getitimer(which: usize) -> Result<ITimerVal, i64> {
    let now_ns = itimer_now_ns(which)?;
    let timers = with_current(|t| t.itimers.clone()).ok_or(-errno::ESRCH)?;
    let val = timers.lock().get(which, now_ns)?;
    Ok(val)
}

/// `setitimer(which, new_val)`.
///
/// # Errors
/// Returns `-EINVAL` or `-ESRCH`.
pub fn setitimer(which: usize, new_val: ITimerVal) -> Result<ITimerVal, i64> {
    let now_ns = itimer_now_ns(which)?;
    let timers = with_current(|t| t.itimers.clone()).ok_or(-errno::ESRCH)?;
    let prev = timers.lock().set(which, new_val, now_ns)?;
    Ok(prev)
}

fn posix_clock_now(clock: u64) -> u64 {
    if clock == clock_id::CLOCK_REALTIME {
        drivers::timer::realtime_ns()
    } else {
        drivers::timer::uptime_ns()
    }
}

/// `timer_create(clockid, sevp)`.
///
/// # Errors
/// Returns `-EINVAL`, `-EAGAIN`, or `-ESRCH`.
pub fn timer_create(clock: u64, ev: Option<SigEvent>) -> Result<i32, i64> {
    let table = with_current(|t| t.posix_timers.clone()).ok_or(-errno::ESRCH)?;
    let id = table.lock().create(clock, ev)?;
    Ok(id)
}

/// `timer_settime(timer_id, flags, new_spec)`.
///
/// # Errors
/// Returns `-EINVAL` or `-ESRCH`.
pub fn timer_settime(timer_id: i32, flags: u64, new_spec: ITimerSpec) -> Result<ITimerSpec, i64> {
    let table = with_current(|t| t.posix_timers.clone()).ok_or(-errno::ESRCH)?;
    let mut guard = table.lock();
    let clock = guard.clock_of(timer_id)?;
    let now_ns = posix_clock_now(clock);
    guard.settime(timer_id, flags, new_spec, now_ns)
}

/// `timer_gettime(timer_id)`.
///
/// # Errors
/// Returns `-EINVAL` or `-ESRCH`.
pub fn timer_gettime(timer_id: i32) -> Result<ITimerSpec, i64> {
    let table = with_current(|t| t.posix_timers.clone()).ok_or(-errno::ESRCH)?;
    let guard = table.lock();
    let clock = guard.clock_of(timer_id)?;
    let now_ns = posix_clock_now(clock);
    guard.gettime(timer_id, now_ns)
}

/// `timer_getoverrun(timer_id)`.
///
/// # Errors
/// Returns `-EINVAL` or `-ESRCH`.
pub fn timer_getoverrun(timer_id: i32) -> Result<i32, i64> {
    let table = with_current(|t| t.posix_timers.clone()).ok_or(-errno::ESRCH)?;
    let guard = table.lock();
    guard.getoverrun(timer_id)
}

/// `timer_delete(timer_id)`.
///
/// # Errors
/// Returns `-EINVAL` or `-ESRCH`.
pub fn timer_delete(timer_id: i32) -> Result<(), i64> {
    let table = with_current(|t| t.posix_timers.clone()).ok_or(-errno::ESRCH)?;
    let mut guard = table.lock();
    guard.delete(timer_id)
}
