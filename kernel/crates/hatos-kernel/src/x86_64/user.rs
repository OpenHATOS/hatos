//! One active address space, serialized kernel dispatch and parallel user threads.
use super::{DescriptorTable, IDT, fail, serial, serial_hex, vm};
use alloc::{
    collections::{BTreeMap, VecDeque},
    format,
    string::String,
    vec::Vec,
};
use core::{
    arch::{asm, naked_asm},
    fmt::Write as _,
    ptr::{addr_of_mut, copy_nonoverlapping},
};
use kernel_core::abi::{ITimerVal, RUsage, SigInfo, auxv, clock_id, prio};
use kernel_core::advisory;
use kernel_core::gap_log::reason;
use kernel_core::interp_search;
use kernel_core::itimer::RealItimer;
use kernel_core::sigmask;
use kernel_core::thread_base;
use kernel_core::vmspace::{Placement, Prot};
use kernel_core::{
    abi::{CMsgHdr, IoVec, MsgHdr, StatFs, UCred, errno, sock},
    elf::ElfImage,
};
use kernel_core::{jobctl, resource, task_name};

use super::vm::{Space, USER_BASE, USER_END, USER_SIZE};

/// Start of the program break's span, as an offset from `USER_BASE`. The span is reserved
/// up front and costs nothing until the break grows into it (contract K3).
const BRK_BASE: usize = if cfg!(feature = "x86-desktop-memory") {
    744 * 1024 * 1024
} else {
    48 * 1024 * 1024
};
/// Most bytes the program break may span above `BRK_BASE`.
const BRK_SPAN: usize = 1 << 30;
/// Largest argument and environment block that `exec` accepts: the default soft `RLIMIT_STACK`
/// (8 MiB). The stack itself grows on fault up to the soft limit (contract K5).
const ARGUMENT_BYTES: usize = 8 * 1024 * 1024;
const PAGE_SIZE: usize = 4096;
/// Largest executable that `exec` reads and the loader accepts.
const IMAGE_BYTES: usize = if cfg!(feature = "x86-desktop-memory") {
    768 * 1024 * 1024
} else {
    64 * 1024 * 1024
};

#[repr(C, align(16))]
// HATOS: 64 KiB, not 32 KiB. The exec path reaches about 23 KiB of kernel stack before it
// loads the interpreter (issue #590). With 32 KiB the deeper frames ran past the bottom of the
// stack into the per-CPU TSS and GDT that share its block, which corrupted GDT entry 4 and reset
// the machine on the next IRETQ.
struct KernelStack([u8; 65536]);
// SYSCALL lacks the hardware frame an interrupt from ring 3 creates.
// Synthesize it on the CPU-local TSS stack. Both paths return with IRETQ.
macro_rules! syscall_stack {
    () => {
        "swapgs
        mov gs:[8], rsp
        mov rsp, gs:[0]
        push 0x1b
        push qword ptr gs:[8]
        swapgs
        push r11
        push 0x23
        push rcx"
    };
}
macro_rules! save_registers {
    () => {
        "push rax
        push r11
        push rcx
        push rbx
        push rbp
        push r12
        push r13
        push r14
        push r15
        push r9
        push r8
        push r10
        push rdx
        push rsi
        push rdi"
    };
}
macro_rules! restore_registers {
    () => {
        "pop rdi
        pop rsi
        pop rdx
        pop r10
        pop r8
        pop r9
        pop r15
        pop r14
        pop r13
        pop r12
        pop rbp
        pop rbx
        pop rcx
        pop r11
        pop rax
        iretq"
    };
}

#[path = "parallel.rs"]
mod parallel;
pub(super) use parallel::{ap_stack, init_ap, park};
#[path = "gs_base.rs"]
mod gs_base;

#[derive(Clone, Copy)]
pub(super) struct Entry {
    instruction: u64,
    stack: u64,
}

static mut CLEAR_CHILD_TID: u64 = 0;

/// The space of the process on this CPU. It is linked into the kernel's PML4 while it is the
/// active one, which is what lets the dispatcher use user addresses directly.
static mut ACTIVE_SPACE: Space = Space::EMPTY;

/// The active process's space.
fn active() -> &'static mut Space {
    // SAFETY: The dispatcher is the only user of the active space, on the one CPU that
    // runs it, and it never holds two references at once.
    unsafe { &mut *addr_of_mut!(ACTIVE_SPACE) }
}

/// Makes the active process's space the one the CPU walks for user addresses.
pub(super) fn refresh() {
    vm::install(active());
}

pub(super) fn load(elf: &[u8]) -> Entry {
    let image = validate_image(elf, USER_BASE, USER_BASE + BRK_BASE)
        .unwrap_or_else(|_| fail("expected a static x86-64 ELF"));
    if image.interpreter(elf).is_some() {
        fail("expected a static /init");
    }
    let mut space = Space::new().unwrap_or_else(|_| fail("no frame for the initial address space"));
    install_image(&mut space, elf, &image, None).unwrap_or_else(|_| fail("no memory for /init"));
    let credentials = current_credentials();
    let entry = initial_stack(
        &mut space,
        &image,
        None,
        "/init",
        &["/init"],
        &[],
        &credentials,
    )
    .unwrap_or_else(|_| fail("no memory for the initial stack"));
    // HATOS: K27. Pid 1 starts with its boot argument vector.
    // SAFETY: Boot is single-threaded, and no other code reads the command table yet.
    unsafe {
        (*addr_of_mut!(COMMAND_LINES)).insert(1, kernel_core::procfs::cmdline_bytes(["/init"]));
    }
    // SAFETY: Boot is single-threaded, and the placeholder owns no tables to release.
    unsafe { *addr_of_mut!(ACTIVE_SPACE) = space };
    entry
}

fn validate_image(elf: &[u8], base: usize, end: usize) -> Result<ElfImage, i64> {
    // HATOS: The window lies above the shared kernel-core bound, so the x86-64 loader names it.
    let image = kernel_core::elf::parse_with_bias_below(
        elf,
        kernel_core::elf::Machine::X86_64,
        base as u64,
        USER_END as u64,
    )
    .map_err(|_| -errno::ENOEXEC)?;
    if image.phdr_vaddr < base as u64
        || image.highest_vaddr > end as u64
        || image
            .segments()
            .iter()
            .any(|segment| segment.vaddr < base as u64)
        || !image.segments().iter().any(|segment| {
            segment.exec
                && (segment.vaddr..segment.vaddr + segment.memsz as u64).contains(&image.entry)
        })
    {
        return Err(-errno::ENOEXEC);
    }
    Ok(image)
}

/// Maps the segments of an executable and its interpreter into `space`, then the stack and the
/// span of the program break. A page is given its frame when it is first written, so a segment
/// costs only the pages its file bytes fill.
fn install_image(
    space: &mut Space,
    elf: &[u8],
    image: &ElfImage,
    interpreter: Option<(&[u8], &ElfImage)>,
) -> Result<(), i64> {
    map_segments(space, elf, image)?;
    if let Some((elf, image)) = interpreter {
        map_segments(space, elf, image)?;
    }
    // The stack commits only its top pages now; unmapped space below it grows on demand up to the
    // soft `RLIMIT_STACK` while keeping a 256-page guard gap above lower mappings (contract K5, #545).
    let initial = kernel_core::stack::INITIAL_COMMIT as usize;
    space.map(
        Placement::Fixed((USER_END - initial) as u64),
        initial as u64,
        Prot::READ_WRITE,
    )?;
    space.map(
        Placement::Fixed((USER_BASE + BRK_BASE) as u64),
        BRK_SPAN as u64,
        Prot::NONE,
    )?;
    space.program_break = USER_BASE + BRK_BASE;
    Ok(())
}

/// Maps the pages of `image`'s loadable segments, then writes their file bytes. A page that
/// several segments touch takes the union of their protections.
fn map_segments(space: &mut Space, elf: &[u8], image: &ElfImage) -> Result<(), i64> {
    let loaded = image.segments().iter().filter(|segment| segment.memsz != 0);
    let Some(first) = loaded
        .clone()
        .map(|segment| segment.vaddr as usize / PAGE_SIZE)
        .min()
    else {
        return Ok(());
    };
    let last = loaded
        .clone()
        .map(|segment| (segment.vaddr as usize + segment.memsz).div_ceil(PAGE_SIZE))
        .max()
        .unwrap_or(first);
    let mut protections = alloc::vec![0_u8; last - first];
    for segment in loaded {
        let bits = 1 | if segment.write { 2 } else { 0 } | if segment.exec { 4 } else { 0 };
        let from = segment.vaddr as usize / PAGE_SIZE - first;
        let to = (segment.vaddr as usize + segment.memsz).div_ceil(PAGE_SIZE) - first;
        for page in &mut protections[from..to] {
            *page |= bits;
        }
    }
    let mut page = 0;
    while page < protections.len() {
        let bits = protections[page];
        let run = protections[page..]
            .iter()
            .take_while(|&&other| other == bits)
            .count();
        if bits != 0 {
            let prot = Prot::from_bits(u64::from(bits)).ok_or(-errno::EINVAL)?;
            space.map(
                Placement::Fixed(((first + page) * PAGE_SIZE) as u64),
                (run * PAGE_SIZE) as u64,
                prot,
            )?;
        }
        page += run;
    }
    for segment in image.segments() {
        if segment.filesz == 0 || segment.memsz == 0 {
            continue;
        }
        let start = usize::try_from(segment.vaddr).map_err(|_| -errno::ENOEXEC)?;
        let bytes = elf
            .get(segment.offset..segment.offset + segment.filesz)
            .ok_or(-errno::ENOEXEC)?;
        space.write(start, bytes)?;
    }
    Ok(())
}

/// Writes the initial stack of a new program: its strings, `argv`, `envp` and auxiliary vector.
/// The credentials are the ones the program starts with, so `AT_UID` and friends are right.
fn initial_stack(
    space: &mut Space,
    image: &ElfImage,
    interpreter: Option<&ElfImage>,
    path: &str,
    argv: &[&str],
    env: &[&str],
    credentials: &kernel_core::cred::Credentials,
) -> Result<Entry, i64> {
    let random = USER_SIZE - 16;
    let mut entropy = [0_u8; 16];
    let has_entropy = super::random::fill(&mut entropy) == Ok(entropy.len());
    // Offsets from `USER_BASE`. The strings grow down from the top of the stack.
    let mut cursor = random;
    let mut push = |value: &str| -> Result<u64, i64> {
        cursor -= value.len() + 1;
        space.write(USER_BASE + cursor, value.as_bytes())?;
        Ok((USER_BASE + cursor) as u64)
    };
    let filename = push(path)?;
    let mut words = Vec::with_capacity(3 + argv.len() + env.len() + 26);
    words.push(argv.len() as u64);
    for arg in argv {
        words.push(push(arg)?);
    }
    words.push(0);
    for arg in env {
        words.push(push(arg)?);
    }
    words.push(0);
    words.extend([
        3,
        image.phdr_vaddr,
        4,
        u64::from(image.phentsize),
        5,
        u64::from(image.phnum),
        6,
        PAGE_SIZE as u64,
        7,
        interpreter.map_or(0, |loader| loader.load_bias),
        9,
        image.entry,
        auxv::AT_UID,
        u64::from(credentials.uid),
        auxv::AT_EUID,
        u64::from(credentials.euid),
        auxv::AT_GID,
        u64::from(credentials.gid),
        auxv::AT_EGID,
        u64::from(credentials.egid),
        auxv::AT_SECURE,
        u64::from(credentials.uid != credentials.euid || credentials.gid != credentials.egid),
        31,
        filename,
    ]);
    if has_entropy {
        words.extend([25, (USER_BASE + random) as u64]);
        space.write(USER_BASE + random, &entropy)?;
    }
    words.extend([0, 0]);
    let bytes: Vec<u8> = words.iter().flat_map(|word| word.to_ne_bytes()).collect();
    let rsp = (cursor - bytes.len()) & !15;
    space.write(USER_BASE + rsp, &bytes)?;
    Ok(Entry {
        instruction: interpreter.unwrap_or(image).entry,
        stack: (USER_BASE + rsp) as u64,
    })
}

fn flush_user_translations() {
    // SAFETY: Reload the current CR3 on the sole CPU after changing user mappings.
    unsafe {
        asm!("mov {root}, cr3", "mov cr3, {root}",
            root = out(reg) _, options(nostack, preserves_flags));
    }
}

pub(super) unsafe fn enable_nx() {
    let low: u32;
    let high: u32;
    // SAFETY: EFER is an architectural MSR on the x86-64 VM CPU.
    unsafe {
        asm!("rdmsr", in("ecx") 0xc000_0080_u32, out("eax") low, out("edx") high, options(nostack));
        write_msr(
            0xc000_0080,
            (u64::from(high) << 32) | u64::from(low) | 0x801,
        );
    }
}

pub(super) unsafe fn write_msr(register: u32, value: u64) {
    let halves = value.to_le_bytes();
    let low = u32::from_le_bytes([halves[0], halves[1], halves[2], halves[3]]);
    let high = u32::from_le_bytes([halves[4], halves[5], halves[6], halves[7]]);
    // SAFETY: Called at CPL0 with architectural syscall MSRs.
    unsafe {
        asm!("wrmsr", in("ecx") register, in("eax") low, in("edx") high, options(nostack));
    }
}

fn gate(handler: unsafe extern "C" fn()) -> [u64; 2] {
    let pc = handler as *const () as u64;
    [
        (pc & 0xffff) | (8 << 16) | (0x8e << 40) | ((pc & 0xffff_0000) << 32),
        pc >> 32,
    ]
}

/// Loads the kernel's GDT, TSS and IDT, and reloads the segment registers so
/// exception handlers can return.
///
/// # Safety
/// The kernel's page tables must be active and interrupts masked.
pub(super) unsafe fn install_descriptors() {
    // SAFETY: Installed before unmasking interrupts or starting APs.
    unsafe { super::signal::install_exception_gates() };
    parallel::init_bsp();
}

unsafe fn load_tables(gdt: *mut u64, tss: *mut u8, idt: *mut [u64; 2], top: usize) {
    let gdtr = DescriptorTable {
        limit: 55,
        base: gdt as u64,
    };
    let idtr = DescriptorTable {
        limit: 4095,
        base: idt as u64,
    };
    let base = tss as u64;
    let tss_low = 0x67 | ((base & 0x00ff_ffff) << 16) | (0x89 << 40) | ((base & 0xff00_0000) << 32);
    // SAFETY: All descriptor objects and the ring-0 stack live in the mapped
    // EFI image. The far return reloads CS with the kernel code selector.
    unsafe {
        gdt.add(1).write(0x00af_9a00_0000_ffff);
        gdt.add(2).write(0x00cf_9200_0000_ffff);
        gdt.add(3).write(0x00cf_f200_0000_ffff);
        gdt.add(4).write(0x00af_fa00_0000_ffff);
        gdt.add(5).write(tss_low);
        gdt.add(6).write(base >> 32);
        tss.add(4).cast::<u64>().write_unaligned(top as u64);
        tss.add(102).cast::<u16>().write_unaligned(104);
        asm!(
            "lgdt [{gdtr}]",
            "lidt [{idtr}]",
            "push 8",
            "lea {scratch}, [rip + 2f]",
            "push {scratch}",
            "retfq",
            "2:",
            "mov {scratch:e}, 0x10",
            "mov ss, {scratch:e}",
            "mov ds, {scratch:e}",
            "mov es, {scratch:e}",
            gdtr = in(reg) &raw const gdtr,
            idtr = in(reg) &raw const idtr,
            scratch = out(reg) _,
        );
        asm!("ltr ax", in("ax") 0x28_u16, options(nostack));
    }
}

pub(super) fn enter(program: Entry) -> ! {
    serial("HATOS x86 kernel: entering ring-3 ELF at ");
    serial_hex(program.instruction);
    serial("\r\n");

    super::processors::timer();
    // SAFETY: Descriptor tables, syscall MSRs, and the local timer are ready.
    // Only the user frame sets IF; kernel entries mask interrupts.
    unsafe {
        asm!(
            "push 0x1b",
            "push {user_stack}",
            "push 0x202",
            "push 0x23",
            "push {entry}",
            "xor edx, edx",
            "iretq",
            user_stack = in(reg) program.stack,
            entry = in(reg) program.instruction,
            options(noreturn),
        );
    }
}

#[repr(C, align(16))]
#[derive(Clone, Copy)]
pub(super) struct FloatingPointState(pub(super) [u8; 512]);

pub(super) static mut FLOATING_POINT_STATE: FloatingPointState = FloatingPointState([0; 512]);

// Stack layout shared by the timer, system calls and AP handoff. A timer
// may interrupt any instruction, so RCX/R11 are independent of RIP/RFLAGS.
#[repr(C)]
#[derive(Clone, Copy)]
pub(super) struct SyscallFrame {
    pub(super) args: [u64; 6],
    pub(super) r15: u64,
    pub(super) r14: u64,
    pub(super) r13: u64,
    pub(super) r12: u64,
    pub(super) rbp: u64,
    pub(super) rbx: u64,
    pub(super) rcx: u64,
    pub(super) r11: u64,
    pub(super) rax: i64,
    pub(super) instruction: u64,
    pub(super) cs: u64,
    pub(super) flags: u64,
    pub(super) stack: u64,
    pub(super) ss: u64,
}

const _: () = assert!(size_of::<SyscallFrame>() == 160);

#[derive(Clone, Copy)]
struct Identity {
    credentials: kernel_core::cred::Credentials,
    pid: i32,
    tgid: i32,
    parent: i32,
    group: i32,
    session: i32,
    parent_death_signal: u8,
    no_new_privileges: bool,
    /// The expedited `membarrier` commands this process registered for (contract K10). A
    /// fork copies it, and an exec clears it.
    membarrier: advisory::Registration,
    pending_control: u64,
    control_senders: [(i32, u32, i32); CONTROL_SIGNALS.len()],
    segv_sender: (i32, u32, i32),
    nofile: [u64; 2],
    /// The soft and hard `RLIMIT_STACK` (contract K5). The soft limit bounds the growth of the
    /// main-thread stack. A fork copies it, and an exec keeps it, as on Linux.
    stack: [u64; 2],
    comm: [u8; 16],
    /// The file creation mask (`umask`), its low nine bits (contract K21). Fork copies it.
    umask: u32,
    /// The nice value (`-20..=19`) that `setpriority` stored (contract K21). It is not yet used
    /// by the scheduler.
    nice: i32,
    /// The raw 16-bit I/O priority stored by `ioprio_set` (contract K28, #541). `0`
    /// (`IOPRIO_CLASS_NONE`, level 0) when unset. Fork/clone copy it; exec clears it.
    ioprio: u16,
    /// The user namespace this task is in (ADR 0011, stage 1). 0 is the initial namespace. Entering
    /// one never changes the credentials, so no global check passes because of it.
    userns: u32,
    /// The effective and permitted capabilities the task holds inside `userns`, and nowhere else.
    /// Entering a namespace fills them; `capset` and an `exec` by a user other than its root clear them.
    namespace_caps: [u64; 2],
}

/// The signals `kill`, `tkill` and `tgkill` deliver (contract K18): SIGHUP, SIGINT, SIGABRT,
/// SIGUSR1, SIGUSR2, SIGTERM and SIGRTMIN. Each has its own disposition in `SIGNALS`.
const CONTROL_SIGNALS: [u8; 7] = [1, 2, 6, 10, 12, 15, 34];
const SIGINT: u8 = 2;
const SIGKILL: u8 = 9;
const SIGSTOP: u8 = 19;

fn control_mask(signal: u8) -> u64 {
    if signal == 0 { 0 } else { 1 << (signal - 1) }
}

const SIGALRM: u8 = 14;
const SIGCHLD: u8 = 17;
const CHILD_MASK: u64 = 1 << (SIGCHLD - 1);
const ALARM_MASK: u64 = 1 << (SIGALRM - 1);

const SS_ONSTACK: u32 = 1;
pub(super) const SS_DISABLE: u32 = 2;
pub(super) const SS_AUTODISARM: u32 = 0x8000_0000;
const MIN_SIGNAL_STACK: u64 = 2048;

#[repr(C)]
#[derive(Clone, Copy)]
pub(super) struct SignalStack {
    pub(super) base: u64,
    pub(super) flags: u32,
    pub(super) padding: u32,
    pub(super) size: u64,
}

impl SignalStack {
    const DISABLED: Self = Self {
        base: 0,
        flags: SS_DISABLE,
        padding: 0,
        size: 0,
    };

    pub(super) fn contains(self, stack: u64) -> bool {
        stack > self.base && stack - self.base <= self.size
    }

    pub(super) fn status(mut self, stack: u64) -> Self {
        if self.flags & SS_AUTODISARM == 0 && self.contains(stack) {
            self.flags |= SS_ONSTACK;
        }
        self
    }
}

#[derive(Clone, Copy)]
struct UserSignals {
    alarm_action: [u64; 4],
    child_action: [u64; 4],
    control_actions: [[u64; 4]; CONTROL_SIGNALS.len()],
    child_exit: Option<ChildNotification>,
    stack: SignalStack,
    /// The mask a thread had when it entered `rt_sigsuspend`, while that call waits (contract
    /// K18). A signal frame records it, and `rt_sigreturn` restores it.
    suspended_mask: Option<u64>,
}

#[derive(Clone, Copy)]
struct ChildNotification {
    pid: i32,
    uid: u32,
    status: i32,
}

static mut SIGNALS: UserSignals = UserSignals {
    alarm_action: [0; 4],
    child_action: [0; 4],
    control_actions: [[0; 4]; CONTROL_SIGNALS.len()],
    child_exit: None,
    stack: SignalStack::DISABLED,
    suspended_mask: None,
};

#[derive(Clone, Copy)]
struct Context {
    id: Identity,
    frame: SyscallFrame,
    floating_point: FloatingPointState,
    fs_base: u64,
    gs_base: u64,
    clear_child_tid: u64,
    result: i64,
    signal_mask: u64,
    sigpipe: [u64; 4],
    signals: UserSignals,
    saved_handlers: [[u64; 4]; 65],
    wait_deadline: Option<i128>,
    readiness_restart: bool,
    futex: Option<FutexWait>,
}

type SharedMappings = BTreeMap<usize, super::gop::Mapping>;

struct Image {
    space: Space,
    shared: SharedMappings,
    handlers: [[u64; 4]; 65],
}

struct Task {
    context: Context,
    image: Option<Image>,
}

static mut ACTIVE: Identity = Identity {
    credentials: kernel_core::cred::Credentials::root(),
    pid: 1,
    tgid: 1,
    parent: 0,
    group: 1,
    session: 1,
    parent_death_signal: 0,
    no_new_privileges: false,
    membarrier: advisory::Registration::NONE,
    pending_control: 0,
    control_senders: [(0, 0, 0); CONTROL_SIGNALS.len()],
    segv_sender: (0, 0, 0),
    nofile: [super::fs::FD_LIMIT; 2],
    stack: [
        kernel_core::stack::DEFAULT_SOFT,
        kernel_core::abi::rlimit::RLIM_INFINITY,
    ],
    comm: *b"init\0\0\0\0\0\0\0\0\0\0\0\0",
    umask: 0o022,
    nice: 0,
    ioprio: kernel_core::ioprio::IOPRIO_DEFAULT,
    userns: 0,
    namespace_caps: [0; 2],
};
/// Every user namespace that was made by `unshare` or `clone` (ADR 0011).
static mut USERNS: kernel_core::userns::Table = kernel_core::userns::Table::new();
static mut SHARED_MAPPINGS: SharedMappings = BTreeMap::new();
static mut VFORK_PARENT: Option<Context> = None;
static mut RUNNABLE: VecDeque<Task> = VecDeque::new();
static mut NEXT_PID: i32 = 2;
static mut SIGNAL_MASK: u64 = 0;
static mut SIGPIPE_ACTION: [u64; 4] = [0; 4];
/// Dispositions of every signal in the process, indexed by signal number. Shared by the
/// threads of a process, copied at fork, reset to default at exec (contract K2).
static mut HANDLERS: [[u64; 4]; 65] = [[0; 4]; 65];
static mut WAIT_DEADLINE: Option<i128> = None;
static mut READINESS_RESTART: bool = false;

#[derive(Clone, Copy)]
struct FutexWait {
    address: u64,
    bitset: u32,
    deadline: Option<i128>,
    clock: u64,
    woken: bool,
}

static mut FUTEX_WAIT: Option<FutexWait> = None;

#[derive(Clone, Copy)]
struct ChildExit {
    id: Identity,
    status: i32,
}

// COSMIC starts several services and thread pools alongside the compositor. HATOS (#597): on the
// mini PC (12 CPUs) a logged-in COSMIC session left no room for a new process at 64 slots: every
// fork and exec returned `EAGAIN`, so the `hatos-sshd` shell (`brush`) crashed on each remote
// command. The COSMIC profile now allows 128 process groups and 1,024 queued tasks.
const PROCESS_SLOTS: usize = if cfg!(feature = "x86-cosmic-memory") {
    128
} else if cfg!(feature = "x86-desktop-memory") {
    64
} else {
    32
};
const RUNNABLE_LIMIT: usize = if cfg!(feature = "x86-cosmic-memory") {
    1024
} else if cfg!(feature = "x86-desktop-memory") {
    256
} else {
    64
};
/// Exited children that no parent has reaped yet, in exit order. HATOS: K20. They are not live
/// processes, so they do not count against `PROCESS_SLOTS` (as zombies do not count against the
/// task limit on Linux). Each costs one `ChildExit` of kernel heap until its parent waits for it.
/// Most exited children kept for their parents to reap: 4,096 entries of 440 bytes is about 1.8 MiB.
const EXITED_LIMIT: usize = 4096;
static mut EXITED_CHILDREN: Vec<ChildExit> = Vec::new();
/// The argument vector of each live process, as `/proc/<pid>/cmdline` returns it (contract K27),
/// keyed by process id. Boot and exec set it, fork copies it, and the process's end removes it.
static mut COMMAND_LINES: BTreeMap<i32, Vec<u8>> = BTreeMap::new();
/// Per-process `ITIMER_REAL` table keyed by thread-group ID (`tgid`, contract K29, #586).
/// Sized for every live process (`PROCESS_SLOTS` non-init groups + PID 1 + one `vfork` parent)
/// so arming a timer never allocates on the kernel heap. Disarmed entries stay `None`, so
/// `fork`/`vfork` children start disarmed and threads of one process share a single timer that
/// survives `execve` and individual thread exit.
const ITIMER_SLOTS: usize = PROCESS_SLOTS + 2;
static mut PROCESS_ITIMERS: [Option<(i32, RealItimer)>; ITIMER_SLOTS] = [None; ITIMER_SLOTS];

/// A new image with an empty address space, for a fork.
fn new_image() -> Result<Image, i64> {
    Ok(Image {
        space: Space::new()?,
        shared: BTreeMap::new(),
        handlers: [[0; 4]; 65],
    })
}

/// Swaps the active process's address space, framebuffer mappings and signal dispositions with
/// `image`'s, and links the new space into the kernel's PML4.
fn exchange_image(image: &mut Image) {
    // SAFETY: The dispatcher owns both images and the active state, and each swap moves whole
    // values, so no value is duplicated or lost.
    unsafe {
        core::mem::swap(active(), &mut image.space);
        let shared = &mut *addr_of_mut!(SHARED_MAPPINGS);
        update_shared_pages(shared, false);
        core::mem::swap(shared, &mut image.shared);
        core::ptr::swap(addr_of_mut!(HANDLERS), &raw mut image.handlers);
        update_shared_pages(shared, true);
    }
    vm::install(active());
}

pub(super) fn refresh_shared_pages() {
    // SAFETY: ftruncate runs exclusively on the CPU that owns these mappings.
    let mappings = unsafe { &*addr_of_mut!(SHARED_MAPPINGS) };
    update_shared_pages(mappings, true);
    flush_user_translations();
}

fn update_shared_pages(mappings: &SharedMappings, install: bool) {
    for (&offset, mapping) in mappings {
        // SAFETY: The caller reloads CR3 before the task resumes or accesses a user mapping.
        unsafe { super::gop::write_mapping(offset, mapping.length, install.then_some(mapping)) };
    }
}

fn reset_exec_address_space() {
    // SAFETY: Exec has committed and the single dispatcher owns the active state.
    let shared = unsafe {
        if SIGNALS.alarm_action[0] > 1 {
            SIGNALS.alarm_action = [0; 4];
        }
        if SIGNALS.child_action[0] > 1 {
            SIGNALS.child_action = [0; 4];
        }
        for action in &mut *addr_of_mut!(SIGNALS.control_actions) {
            if action[0] > 1 {
                *action = [0; 4];
            }
        }
        // K29: an interval timer is preserved across exec, as on Linux.
        SIGNALS.stack = SignalStack::DISABLED;
        // A caught signal returns to its default disposition at exec; ignored ones stay ignored.
        for action in &mut *addr_of_mut!(HANDLERS) {
            if action[0] > 1 {
                *action = [0; 4];
            }
        }
        &mut *addr_of_mut!(SHARED_MAPPINGS)
    };
    update_shared_pages(shared, false);
    flush_user_translations();
    shared.clear();
}

fn save_context(frame: &SyscallFrame, result: i64) -> Context {
    let (low, high): (u32, u32);
    // SAFETY: CPL0 can read the FS base MSR. Only this dispatcher changes task state.
    unsafe {
        asm!("rdmsr", in("ecx") 0xc000_0100_u32, out("eax") low, out("edx") high, options(nostack));
        Context {
            id: ACTIVE,
            frame: *frame,
            floating_point: FLOATING_POINT_STATE,
            fs_base: (u64::from(high) << 32) | u64::from(low),
            gs_base: gs_base::read(),
            clear_child_tid: CLEAR_CHILD_TID,
            result,
            signal_mask: SIGNAL_MASK,
            sigpipe: SIGPIPE_ACTION,
            signals: SIGNALS,
            saved_handlers: HANDLERS,
            wait_deadline: WAIT_DEADLINE,
            readiness_restart: READINESS_RESTART,
            futex: FUTEX_WAIT,
        }
    }
}

fn restore_context(frame: &mut SyscallFrame, context: &Context) -> i64 {
    *frame = context.frame;
    // SAFETY: Context originated from this dispatcher on the same CPU.
    unsafe {
        ACTIVE = context.id;
        FLOATING_POINT_STATE = context.floating_point;
        CLEAR_CHILD_TID = context.clear_child_tid;
        SIGNAL_MASK = context.signal_mask;
        SIGPIPE_ACTION = context.sigpipe;
        SIGNALS = context.signals;
        WAIT_DEADLINE = context.wait_deadline;
        READINESS_RESTART = context.readiness_restart;
        FUTEX_WAIT = context.futex;
        write_msr(0xc000_0100, context.fs_base);
        gs_base::write(context.gs_base);
    }
    context.result
}

fn switch_image(next: &mut Task, runnable: &mut VecDeque<Task>) -> Image {
    let group = next.context.id.tgid;
    let mut image = next
        .image
        .take()
        .or_else(|| {
            runnable
                .iter_mut()
                .find(|task| task.context.id.tgid == group && task.image.is_some())
                .and_then(|task| task.image.take())
        })
        .unwrap_or_else(|| fail("inactive process has no address space"));
    exchange_image(&mut image);
    image
}

fn schedule(frame: &mut SyscallFrame, result: i64) -> i64 {
    // SAFETY: The BSP owns the queue after the user-thread rendezvous.
    unsafe {
        if (*addr_of_mut!(VFORK_PARENT)).is_some() {
            return result;
        }
        let runnable = &mut *addr_of_mut!(RUNNABLE);
        let Some(mut next) = runnable.pop_front() else {
            return result;
        };
        let previous = save_context(frame, result);
        let image = if previous.id.tgid == next.context.id.tgid {
            None
        } else {
            super::fs::switch_task(previous.id.tgid, next.context.id.tgid, false);
            Some(switch_image(&mut next, runnable))
        };
        runnable.push_back(Task {
            context: previous,
            image,
        });
        restore_context(frame, &next.context)
    }
}

fn pid_arg(value: u64) -> i32 {
    let [a, b, c, d, ..] = value.to_le_bytes();
    i32::from_le_bytes([a, b, c, d])
}

pub(super) fn current_tid() -> i32 {
    // SAFETY: Only this CPU updates the active identity at dispatch boundaries.
    unsafe { ACTIVE.pid }
}

/// What `/proc/self` reports about the calling thread and its process (contract K6).
pub(super) struct ProcessInfo {
    /// The calling thread's id.
    pub(super) tid: i32,
    /// The process id, which is the thread group id.
    pub(super) tgid: i32,
    /// The parent process id.
    pub(super) parent: i32,
    /// The command name, NUL-padded.
    pub(super) comm: [u8; 16],
    /// The calling thread's credentials.
    pub(super) credentials: kernel_core::cred::Credentials,
    /// Whether `no_new_privs` is set.
    pub(super) no_new_privileges: bool,
    /// Every thread of the process, the calling thread first.
    pub(super) threads: Vec<i32>,
}

/// The identity of the calling thread, and the threads that share its process.
pub(super) fn process_info() -> ProcessInfo {
    // SAFETY: The dispatcher is the only writer of the active identity and the runnable queue,
    // and this is called from it.
    unsafe {
        let threads = core::iter::once(ACTIVE.pid)
            .chain(
                (*core::ptr::addr_of!(RUNNABLE))
                    .iter()
                    .filter(|task| task.context.id.tgid == ACTIVE.tgid)
                    .map(|task| task.context.id.pid),
            )
            .collect();
        ProcessInfo {
            tid: ACTIVE.pid,
            tgid: ACTIVE.tgid,
            parent: ACTIVE.parent,
            comm: ACTIVE.comm,
            credentials: ACTIVE.credentials,
            no_new_privileges: ACTIVE.no_new_privileges,
            threads,
        }
    }
}

/// What `/proc/<pid>` reports about one live process (contract K27).
pub(super) struct ProcessView {
    /// The parent process id.
    pub(super) parent: i32,
    /// The command name of the process's main thread, NUL-padded.
    pub(super) comm: [u8; 16],
    /// The main thread's credentials.
    pub(super) credentials: kernel_core::cred::Credentials,
    /// Whether `no_new_privs` is set for the main thread.
    pub(super) no_new_privileges: bool,
    /// The threads in the process.
    pub(super) threads: u32,
    /// Whether this is the calling process.
    pub(super) running: bool,
    /// The argument vector, as `/proc/<pid>/cmdline` returns it.
    pub(super) cmdline: Vec<u8>,
}

/// The ids of the live processes, each once, in ascending order (contract K27).
pub(super) fn live_process_ids() -> Vec<i32> {
    let mut ids: Vec<i32> = live_identities().iter().map(|id| id.tgid).collect();
    ids.sort_unstable();
    ids.dedup();
    ids
}

/// What `/proc/<pid>` reports for the live process `pid`, or `None` when no thread of it is live
/// (contract K27). The main thread gives the parent, the command and the credentials.
pub(super) fn process_view(pid: i32) -> Option<ProcessView> {
    let ids = live_identities();
    let threads = ids.iter().filter(|id| id.tgid == pid).count();
    if threads == 0 {
        return None;
    }
    let main = ids
        .iter()
        .find(|id| id.tgid == pid && id.pid == pid)
        .or_else(|| ids.iter().find(|id| id.tgid == pid))?;
    // SAFETY: The dispatcher is the only writer of the command table, and it calls this.
    let cmdline = unsafe {
        (*core::ptr::addr_of!(COMMAND_LINES))
            .get(&pid)
            .cloned()
            .unwrap_or_default()
    };
    // SAFETY: The dispatcher owns the active identity, and this only reads it.
    let running = unsafe { ACTIVE.tgid } == pid;
    Some(ProcessView {
        parent: main.parent,
        comm: main.comm,
        credentials: main.credentials,
        no_new_privileges: main.no_new_privileges,
        threads: u32::try_from(threads).unwrap_or(u32::MAX),
        running,
        cmdline,
    })
}

/// Gives the child process `child` a copy of its parent's argument vector, as fork does (contract
/// K27). Fails with `ENOMEM`, and leaves the table as it was, when the copy cannot be reserved.
fn inherit_command_line(parent: i32, child: i32) -> Result<(), i64> {
    // SAFETY: The dispatcher is the only writer of the command table, and it calls this.
    unsafe {
        let lines = &mut *addr_of_mut!(COMMAND_LINES);
        let Some(source) = lines.get(&parent) else {
            return Ok(());
        };
        let mut copy = Vec::new();
        copy.try_reserve_exact(source.len())
            .map_err(|_| -errno::ENOMEM)?;
        copy.extend_from_slice(source);
        lines.insert(child, copy);
    }
    Ok(())
}

/// One range of the calling process's address space, for `/proc/self/maps`. `prot` holds the
/// `PROT_*` bits.
pub(super) struct MappedRange {
    pub(super) start: u64,
    pub(super) end: u64,
    pub(super) prot: u64,
    pub(super) shared: bool,
    pub(super) offset: u64,
}

/// Every range the calling process maps: the regions of its window, then the shared mappings
/// in the framebuffer aperture, in address order.
pub(super) fn mapped_ranges() -> Vec<MappedRange> {
    let mut ranges: Vec<MappedRange> = active()
        .regions()
        .map(|region| MappedRange {
            start: region.start,
            end: region.end,
            prot: region.prot.bits(),
            shared: false,
            offset: 0,
        })
        .collect();
    // SAFETY: The dispatcher is the only reader and writer of the shared mappings, and it is
    // the caller here.
    let shared = unsafe { &*core::ptr::addr_of!(SHARED_MAPPINGS) };
    for (&start, mapping) in shared.iter() {
        let first = (super::gop::USER_FB_BASE + start) as u64;
        ranges.push(MappedRange {
            start: first,
            end: first + mapping.length as u64,
            prot: if mapping.writable { 3 } else { 1 },
            shared: true,
            offset: mapping.offset as u64,
        });
    }
    ranges.sort_by_key(|range| range.start);
    ranges
}

pub(super) fn current_pid() -> i32 {
    // SAFETY: The single CPU dispatches syscalls synchronously.
    unsafe { ACTIVE.tgid }
}

fn process_group_or_session(number: u64, argument: u64) -> i64 {
    let pid = if number == 111 { 0 } else { pid_arg(argument) };
    let value = |identity: Identity| {
        i64::from(if number == 124 {
            identity.session
        } else {
            identity.group
        })
    };
    // SAFETY: The process records belong to the synchronous dispatcher.
    unsafe {
        if pid == 0 || pid == ACTIVE.pid {
            return value(ACTIVE);
        }
        if pid == 1 {
            return 1;
        }
        (*addr_of_mut!(RUNNABLE))
            .iter()
            .map(|task| task.context.id)
            .chain(
                (*addr_of_mut!(VFORK_PARENT))
                    .iter()
                    .map(|context| context.id),
            )
            .chain(
                (*addr_of_mut!(EXITED_CHILDREN))
                    .iter()
                    .map(|child| child.id),
            )
            .find(|id| id.pid == pid)
            .map_or(-errno::ESRCH, value)
    }
}

fn setpgid(pid: i32, group: i32) -> i64 {
    use kernel_core::abi::errno;
    if group < 0 {
        return -errno::EINVAL;
    }
    let current = current_pid();
    if pid != 0 && pid != current {
        return if pid == 1 {
            -errno::EPERM
        } else {
            -errno::ESRCH
        };
    }
    // SAFETY: The active identity belongs to this dispatcher.
    if unsafe { ACTIVE.session } == current {
        return -errno::EPERM;
    }
    let group = if group == 0 { current } else { group };
    // SAFETY: The process records belong to the synchronous dispatcher.
    unsafe {
        if group != current
            && group != 1
            && !(*addr_of_mut!(EXITED_CHILDREN))
                .iter()
                .any(|child| child.id.group == group)
            && !(*addr_of_mut!(RUNNABLE))
                .iter()
                .any(|task| task.context.id.group == group)
        {
            return -errno::EPERM;
        }
        ACTIVE.group = group;
    }
    0
}

// VT 1 is the only graphical console on the x86 guest.
static mut CONSOLE_SESSION: Option<i32> = None;

pub(super) fn current_terminal_session() -> (i32, bool) {
    // SAFETY: Only the dispatcher updates the active identity and console owner.
    unsafe { (ACTIVE.session, CONSOLE_SESSION == Some(ACTIVE.session)) }
}

fn claim_console(fd: u64, force: u64) -> Result<i64, i64> {
    // SAFETY: The synchronous dispatcher exclusively owns the console session.
    unsafe {
        let caller = ACTIVE;
        let can_claim = caller.tgid == caller.session && CONSOLE_SESSION != Some(caller.session);
        match super::fs::claim_pty(fd, caller.session, caller.group, can_claim) {
            Err(error) if error == -errno::ENOTTY => {}
            result => return result,
        }
        super::fs::require_virtual_console(fd)?;
        if super::fs::session_has_pty(caller.session) {
            return Err(-errno::EPERM);
        }
        let owner = CONSOLE_SESSION;
        if owner == Some(caller.session) {
            return Ok(0);
        }
        let may_steal = force == 1
            && caller
                .credentials
                .is_privileged(kernel_core::cred::CAP_SYS_ADMIN);
        if caller.tgid != caller.session || (owner.is_some() && !may_steal) {
            return Err(-errno::EPERM);
        }
        CONSOLE_SESSION = Some(caller.session);
    }
    Ok(0)
}

fn setsid() -> i64 {
    // SAFETY: Only the synchronous dispatcher reads and updates task identities.
    unsafe {
        let pid = ACTIVE.pid;
        if ACTIVE.group == pid
            || (*addr_of_mut!(RUNNABLE))
                .iter()
                .any(|task| task.context.id.group == pid)
        {
            return -errno::EPERM;
        }
        ACTIVE.session = pid;
        ACTIVE.group = pid;
        i64::from(pid)
    }
}

/// Why a new process cannot be made now, if it cannot (contract K20). The runnable queue (threads
/// and processes) is at `RUNNABLE_LIMIT`, or the live process groups in it reach `PROCESS_SLOTS`.
/// Exited children that are not reaped yet do not count: they are not live (K20).
fn slot_refusal(runnable: &VecDeque<Task>) -> Option<&'static str> {
    if runnable.len() >= RUNNABLE_LIMIT {
        return Some(reason::RUNNABLE_LIMIT);
    }
    // HATOS: Exited children hold their status until a parent reaps them, so a parent that forks and
    // never waits must not grow the kernel heap without bound. Linux bounds this with the pid limit.
    // SAFETY: The only dispatcher reads the exited-children list.
    if unsafe { (*addr_of_mut!(EXITED_CHILDREN)).len() } >= EXITED_LIMIT {
        return Some(reason::EXITED_LIMIT);
    }
    // SAFETY: The only dispatcher reads the active identity.
    let active = unsafe { ACTIVE.tgid };
    let mut groups = [0; PROCESS_SLOTS];
    let mut count = 0;
    for group in core::iter::once(active).chain(runnable.iter().map(|task| task.context.id.tgid)) {
        if group != 1 && !groups[..count].contains(&group) {
            groups[count] = group;
            count += 1;
        }
        if count >= PROCESS_SLOTS {
            return Some(reason::PROCESS_SLOTS);
        }
    }
    None
}

/// Logs a refused fork, clone or execve with its reason class and the counts it was measured
/// against (contract K20). `error` is the negative errno the call returns, which is returned.
fn refuse(number: u64, class: &str, error: i64, runnable: &VecDeque<Task>) -> i64 {
    super::gap_log::refused(number, class, error, || census(runnable));
    error
}

/// The counts behind a refusal: the runnable queue and the process groups it holds, the exited
/// children not reaped, whether a vfork child is pending, and the frame pool.
fn census(runnable: &VecDeque<Task>) -> String {
    // SAFETY: The dispatcher owns these statics on this CPU, and the census only reads them.
    let (active, exited, vfork) = unsafe {
        (
            ACTIVE.tgid,
            &*addr_of_mut!(EXITED_CHILDREN),
            (*addr_of_mut!(VFORK_PARENT)).is_some(),
        )
    };
    let mut groups: Vec<i32> = Vec::new();
    for group in core::iter::once(active).chain(runnable.iter().map(|task| task.context.id.tgid)) {
        if group != 1 && !groups.contains(&group) {
            groups.push(group);
        }
    }
    // The unreaped exits, counted by the parent that has not waited for them.
    let mut holders: Vec<(i32, usize)> = Vec::new();
    for child in exited {
        match holders
            .iter_mut()
            .find(|(parent, _)| *parent == child.id.parent)
        {
            Some((_, count)) => *count += 1,
            None => holders.push((child.id.parent, 1)),
        }
    }
    let mut by_parent = String::new();
    for (parent, count) in &holders {
        if !by_parent.is_empty() {
            by_parent.push(',');
        }
        // Writing to a String cannot fail.
        let _ = write!(by_parent, "{parent}:{count}");
    }
    let (frames, used) = super::lazy::usage();
    format!(
        "runnable={} runnable_limit={RUNNABLE_LIMIT} groups={} process_slots={PROCESS_SLOTS} exited={} exited_by_parent={by_parent} vfork_pending={vfork} frames_used={used} frames_total={frames}",
        runnable.len(),
        groups.len(),
        exited.len(),
    )
}

/// The namespaces that a new process starts in, if not its parent's (ADR 0011).
#[derive(Clone, Copy, Default)]
struct NewNamespaces {
    user: Option<u32>,
    /// The user namespace that owns the new mount namespace.
    mount_owner: Option<u32>,
}

/// `fork` (57), and `clone(SIGCHLD, stack)` (56, contract K28). `number` names the call for the
/// refusal log. A non-zero `stack` is the child's stack pointer, as Linux's `clone` gives it.
fn fork_child(
    frame: &SyscallFrame,
    number: u64,
    stack: Option<u64>,
    namespaces: NewNamespaces,
) -> Result<i64, i64> {
    // SAFETY: The dispatcher owns the task records and address space on this CPU.
    unsafe {
        let runnable = &mut *addr_of_mut!(RUNNABLE);
        if (*addr_of_mut!(VFORK_PARENT)).is_some() {
            return Err(refuse(
                number,
                reason::VFORK_PENDING,
                -errno::EAGAIN,
                runnable,
            ));
        }
        if let Some(class) = slot_refusal(runnable) {
            return Err(refuse(number, class, -errno::EAGAIN, runnable));
        }
        let Some(next) = NEXT_PID.checked_add(1) else {
            return Err(refuse(number, reason::PID_SPACE, -errno::EAGAIN, runnable));
        };
        runnable
            .try_reserve(1)
            .map_err(|_| refuse(number, reason::RESERVE, -errno::ENOMEM, runnable))?;
        let mut image =
            new_image().map_err(|error| refuse(number, reason::SPACE, error, runnable))?;
        image
            .space
            .copy_from(active())
            .map_err(|error| refuse(number, reason::COPY, error, runnable))?;
        image.shared.clone_from(&*addr_of_mut!(SHARED_MAPPINGS));
        image.handlers = HANDLERS;

        let pid = NEXT_PID;
        let mut context = save_context(frame, 0);
        if let Some(stack) = stack {
            context.frame.stack = stack;
        }
        context.id.pid = pid;
        context.id.parent_death_signal = 0;
        context.signals.child_exit = None;
        context.signals.suspended_mask = None;
        context.id.pending_control = 0;
        context.id.control_senders = [(0, 0, 0); CONTROL_SIGNALS.len()];
        context.id.segv_sender = (0, 0, 0);
        context.id.tgid = pid;
        if let Some(namespace) = namespaces.user {
            context.id.userns = namespace;
            context.id.namespace_caps = [kernel_core::userns::ALL_CAPS; 2];
        }
        context.id.parent = ACTIVE.tgid;
        context.clear_child_tid = 0;
        context.futex = None;
        context.wait_deadline = None;
        inherit_command_line(ACTIVE.tgid, pid)
            .map_err(|error| refuse(number, reason::RESERVE, error, runnable))?;
        super::fs::queue_child(pid, namespaces.mount_owner)
            .map_err(|error| refuse(number, reason::FILES, error, runnable))?;
        runnable.push_back(Task {
            context,
            image: Some(image),
        });
        super::gap_log::forked(ACTIVE.tgid, pid);
        NEXT_PID = next;
        Ok(i64::from(pid))
    }
}

const PTHREAD_FLAGS: u64 = 0x003d_0f00;
const CLONE_DETACHED: u64 = 0x0040_0000;

fn clone_thread(frame: &SyscallFrame) -> Result<i64, i64> {
    let [_, stack, parent_tid, child_tid, tls, ..] = frame.args;
    // SAFETY: The dispatcher owns the run queue on this CPU, and this refusal only reads it.
    let bad_address = || unsafe {
        refuse(
            56,
            reason::ADDRESS,
            -errno::EFAULT,
            &*addr_of_mut!(RUNNABLE),
        )
    };
    if stack
        .checked_sub(8)
        .and_then(|bottom| user_buffer(bottom, 8, true))
        .is_none()
        || user_buffer(tls, 8, false).is_none()
        || user_buffer(child_tid, 4, true).is_none()
    {
        return Err(bad_address());
    }
    let parent_tid = user_buffer(parent_tid, 4, true).ok_or_else(bad_address)?;
    // SAFETY: Thread creation runs on the sole dispatcher. All pointers used
    // here were checked in the parent address space that the thread shares.
    unsafe {
        let runnable = &mut *addr_of_mut!(RUNNABLE);
        if (*addr_of_mut!(VFORK_PARENT)).is_some() {
            return Err(refuse(56, reason::VFORK_PENDING, -errno::EAGAIN, runnable));
        }
        if runnable.len() >= RUNNABLE_LIMIT {
            return Err(refuse(56, reason::RUNNABLE_LIMIT, -errno::EAGAIN, runnable));
        }
        let tid = NEXT_PID;
        let Some(next) = tid.checked_add(1) else {
            return Err(refuse(56, reason::PID_SPACE, -errno::EAGAIN, runnable));
        };
        runnable
            .try_reserve(1)
            .map_err(|_| refuse(56, reason::RESERVE, -errno::ENOMEM, runnable))?;
        let mut context = save_context(frame, 0);
        context.id.pid = tid;
        context.id.parent_death_signal = 0;
        context.signals.child_exit = None;
        context.signals.stack = SignalStack::DISABLED;
        context.signals.suspended_mask = None;
        context.id.pending_control = 0;
        context.id.control_senders = [(0, 0, 0); CONTROL_SIGNALS.len()];
        context.id.segv_sender = (0, 0, 0);
        context.frame.stack = stack;
        context.fs_base = tls;
        context.clear_child_tid = child_tid;
        context.wait_deadline = None;
        context.futex = None;
        parent_tid.cast::<i32>().write_unaligned(tid);
        runnable.push_back(Task {
            context,
            image: None,
        });
        NEXT_PID = next;
        Ok(i64::from(tid))
    }
}

fn clone_child(frame: &mut SyscallFrame) -> i64 {
    use kernel_core::abi::{errno, proc};
    let [flags, stack, ..] = frame.args;
    if flags & !CLONE_DETACHED == PTHREAD_FLAGS {
        return clone_thread(frame).unwrap_or_else(|error| error);
    }
    // `clone(CLONE_NEWUSER|CLONE_NEWNS|SIGCHLD, stack)`, with either flag or both: a fork whose child
    // is in new namespaces (ADR 0011).
    let namespaces =
        flags & (kernel_core::userns::CLONE_NEWUSER | kernel_core::userns::CLONE_NEWNS);
    if namespaces != 0 && flags & !namespaces == u64::from(proc::SIGCHLD) {
        let stack = (stack != 0).then_some(stack);
        return new_namespaces(namespaces)
            .and_then(|namespaces| fork_child(frame, 56, stack, namespaces))
            .unwrap_or_else(|error| error);
    }
    // `clone(SIGCHLD, stack)` is `fork` (contract K28): the child is a copy, on `stack` if one is
    // given. The vfork form below keeps its own checks.
    if flags == u64::from(proc::SIGCHLD) {
        let stack = (stack != 0).then_some(stack);
        return fork_child(frame, 56, stack, NewNamespaces::default())
            .unwrap_or_else(|error| error);
    }
    // SAFETY: These globals are private to the synchronous dispatcher on one CPU. The refusals
    // read the run queue only, and no mutable reference to it is live here.
    unsafe {
        let runnable = &*addr_of_mut!(RUNNABLE);
        if flags != proc::CLONE_VM | proc::CLONE_VFORK | u64::from(proc::SIGCHLD) {
            return refuse(56, reason::FLAGS, -errno::ENOSYS, runnable);
        }
        if stack
            .checked_sub(8)
            .and_then(|bottom| user_buffer(bottom, 8, true))
            .is_none()
        {
            return refuse(56, reason::ADDRESS, -errno::EFAULT, runnable);
        }
        if (*addr_of_mut!(VFORK_PARENT)).is_some() {
            return refuse(56, reason::VFORK_PENDING, -errno::EAGAIN, runnable);
        }
        if let Some(class) = slot_refusal(runnable) {
            return refuse(56, class, -errno::EAGAIN, runnable);
        }
        let Some(next) = NEXT_PID.checked_add(1) else {
            return refuse(56, reason::PID_SPACE, -errno::EAGAIN, runnable);
        };
        let previous = ACTIVE;
        if let Err(error) = inherit_command_line(previous.tgid, NEXT_PID) {
            return refuse(56, reason::RESERVE, error, runnable);
        }
        if let Err(error) = super::fs::begin_child(previous.tgid) {
            return refuse(56, reason::FILES, error, runnable);
        }
        VFORK_PARENT = Some(save_context(frame, i64::from(NEXT_PID)));
        ACTIVE = Identity {
            pid: NEXT_PID,
            tgid: NEXT_PID,
            parent: previous.tgid,
            parent_death_signal: 0,
            pending_control: 0,
            control_senders: [(0, 0, 0); CONTROL_SIGNALS.len()],
            segv_sender: (0, 0, 0),
            ..previous
        };
        super::gap_log::forked(previous.tgid, ACTIVE.tgid);
        NEXT_PID = next;
        WAIT_DEADLINE = None;
        CLEAR_CHILD_TID = 0;
        FUTEX_WAIT = None;
    }
    frame.stack = stack;
    0
}

fn exec_vector(address: u64) -> Result<Vec<String>, i64> {
    let mut strings = Vec::new();
    if address == 0 {
        return Ok(strings);
    }
    for offset in (0..128 * 8).step_by(8) {
        let entry = address.checked_add(offset).ok_or(-errno::EFAULT)?;
        let input = user_buffer(entry, 8, false).ok_or(-errno::EFAULT)?;
        // SAFETY: The argument pointer occupies the validated input bytes.
        let pointer = unsafe { input.cast::<u64>().read_unaligned() };
        if pointer == 0 {
            return Ok(strings);
        }
        strings.push(read_path(pointer)?);
    }
    Err(-errno::E2BIG)
}

/// The interpreter for a program at `program` (its resolved path). The absolute `PT_INTERP` path
/// is used when it exists. Only `ENOENT` from it starts the fallback search beside the program
/// (ADR 0008, contract K24).
fn load_interpreter(
    image: &ElfImage,
    elf: &[u8],
    program: &str,
) -> Result<Option<(super::fs::Executable, ElfImage)>, i64> {
    let Some(path) = image.interpreter(elf) else {
        return Ok(None);
    };
    let base = usize::try_from(image.highest_vaddr)
        .map_err(|_| -errno::ENOEXEC)?
        .checked_next_multiple_of(PAGE_SIZE)
        .ok_or(-errno::ENOEXEC)?;
    let end = USER_BASE + BRK_BASE;
    let room = end.checked_sub(base).ok_or(-errno::ENOEXEC)?;
    let path = core::str::from_utf8(&path[..path.len() - 1]).map_err(|_| -errno::ENOEXEC)?;
    let interpreter = match super::fs::executable(path, room) {
        Ok(found) => found,
        Err(error) if error == -errno::ENOENT => beside_program(path, program, room)?,
        Err(error) => return Err(error),
    };
    let loader = validate_image(&interpreter.bytes, base, end)?;
    if loader.interpreter(&interpreter.bytes).is_some() {
        return Err(-errno::ENOEXEC);
    }
    Ok(Some((interpreter, loader)))
}

/// The first candidate beside `program` (ADR 0008) that exists as a regular file. Other errors
/// from a candidate stop the search, so a broken loader is reported rather than skipped.
fn beside_program(
    interpreter: &str,
    program: &str,
    room: usize,
) -> Result<super::fs::Executable, i64> {
    for candidate in interp_search::fallback_candidates(program, interpreter) {
        match super::fs::interpreter_candidate(&candidate, room) {
            Err(error) if error == -errno::ENOENT => {}
            result => return result,
        }
    }
    Err(-errno::ENOENT)
}

fn exec_child(frame: &mut SyscallFrame) -> Result<i64, i64> {
    // SAFETY: Only this dispatcher changes the runnable queue and identities. This shared view is
    // used only for the refusals below, before the queue is changed.
    let (threaded, runnable) = unsafe {
        let runnable = &*addr_of_mut!(RUNNABLE);
        (
            runnable
                .iter()
                .any(|task| task.context.id.tgid == ACTIVE.tgid),
            runnable,
        )
    };
    if current_pid() == 1 {
        return Err(refuse(59, reason::PID_ONE, -errno::ENOSYS, runnable));
    }
    if threaded {
        return Err(refuse(59, reason::THREADED, -errno::ENOSYS, runnable));
    }
    let [path, argv, env, ..] = frame.args;
    let path = read_path(path).map_err(|error| refuse(59, reason::ARGUMENTS, error, runnable))?;
    let argv = exec_vector(argv).map_err(|error| refuse(59, reason::ARGUMENTS, error, runnable))?;
    let env = exec_vector(env).map_err(|error| refuse(59, reason::ARGUMENTS, error, runnable))?;
    let stack_bytes =
        argv.iter().chain(&env).map(|s| s.len() + 9).sum::<usize>() + path.len() + 512;
    if stack_bytes > ARGUMENT_BYTES {
        return Err(refuse(59, reason::ARGUMENTS, -errno::E2BIG, runnable));
    }
    let argv: Vec<&str> = argv.iter().map(String::as_str).collect();
    let env: Vec<&str> = env.iter().map(String::as_str).collect();
    let (program, executable) = super::fs::read_program(&path, IMAGE_BYTES)
        .map_err(|error| refuse(59, reason::LOAD, error, runnable))?;
    let elf = program.bytes;
    let image = validate_image(&elf, USER_BASE, USER_BASE + BRK_BASE)
        .map_err(|error| refuse(59, reason::LOAD, error, runnable))?;
    let interpreter = load_interpreter(&image, &elf, &executable)
        .map_err(|error| refuse(59, reason::LOAD, error, runnable))?;
    let set_group = program.set_group.filter(|_| {
        // A task in a user namespace can mount its own files over the ones that a set-group-ID
        // program reads, so the program gets no group there (ADR 0011).
        // SAFETY: Exec is the sole dispatcher operating on this identity.
        !unsafe { ACTIVE.no_new_privileges || ACTIVE.userns != 0 }
            && interpreter
                .as_ref()
                .is_none_or(|(loader, _)| loader.trusted)
    });
    let interpreter = interpreter
        .as_ref()
        .map(|(loader, image)| (loader.bytes.as_slice(), image));

    // The credentials the new program starts with. As on Linux, every exec copies the effective
    // IDs to the saved IDs, so a program cannot regain an identity its caller dropped before exec.
    // SAFETY: Exec is the sole dispatcher operating on this identity.
    let credentials = unsafe {
        let mut credentials = ACTIVE.credentials;
        if let Some(group) = set_group {
            credentials.egid = group;
            credentials.fsgid = group;
        }
        credentials.suid = credentials.euid;
        credentials.sgid = credentials.egid;
        credentials
    };
    // Build the whole new address space before anything changes, so a failure leaves the caller
    // as it was.
    let mut space = Space::new().map_err(|error| refuse(59, reason::SPACE, error, runnable))?;
    install_image(&mut space, &elf, &image, interpreter)
        .map_err(|error| refuse(59, reason::LOAD, error, runnable))?;
    let entry = initial_stack(
        &mut space,
        &image,
        interpreter.map(|(_, image)| image),
        &path,
        &argv,
        &env,
        &credentials,
    )
    .map_err(|error| refuse(59, reason::LOAD, error, runnable))?;

    // A vfork child runs on its parent's space, which the parent keeps until the child execs.
    // SAFETY: Only syscall dispatch on this CPU can change the parent context.
    let mut parent = if unsafe { (*addr_of_mut!(VFORK_PARENT)).is_some() } {
        Some(Image {
            space: Space::EMPTY,
            shared: BTreeMap::new(),
            // SAFETY: This CPU owns the inherited disposition for the active child.
            handlers: unsafe { HANDLERS },
        })
    } else {
        None
    };
    if let Some(parent) = &mut parent {
        exchange_image(parent);
    }
    reset_exec_address_space();
    let mut next = Image {
        space,
        shared: BTreeMap::new(),
        // SAFETY: The dispatcher owns the handler table after the reset above.
        handlers: unsafe { HANDLERS },
    };
    exchange_image(&mut next);
    // SAFETY: The dispatcher now owns the active task's state, and the exec has succeeded.
    unsafe {
        install_credentials(&credentials);
        // As on Linux, only the root of a user namespace keeps its powers there over an exec.
        if !(*addr_of_mut!(USERNS)).is_root_in(ACTIVE.userns, credentials.euid) {
            ACTIVE.namespace_caps = [0; 2];
        }
        // Exec clears the expedited membarrier registrations, as on Linux (contract K10).
        ACTIVE.membarrier = advisory::Registration::NONE;
        // Exec clears the stored I/O priority (#541).
        ACTIVE.ioprio = kernel_core::ioprio::IOPRIO_DEFAULT;
        *frame = SyscallFrame {
            args: [0; 6],
            instruction: entry.instruction,
            flags: 0x202,
            r15: 0,
            r14: 0,
            r13: 0,
            r12: 0,
            rbp: 0,
            rbx: 0,
            stack: entry.stack,
            rcx: 0,
            r11: 0,
            rax: 0,
            cs: 0x23,
            ss: 0x1b,
        };
        let mut state = FloatingPointState([0; 512]);
        state.0[..2].copy_from_slice(&0x037f_u16.to_le_bytes());
        state.0[24..28].copy_from_slice(&0x1f80_u32.to_le_bytes());
        FLOATING_POINT_STATE = state;
        CLEAR_CHILD_TID = 0;
        FUTEX_WAIT = None;
        WAIT_DEADLINE = None;
        write_msr(0xc000_0100, 0);
        // Exec starts the image with the default GS base, as it does the FS base (ADR 0007).
        gs_base::write(0);
    }
    // The previous space of a process that exec replaced is released here. A vfork child's
    // previous space is the empty placeholder.
    drop(next);
    super::fs::finish_exec(executable);
    super::gap_log::exec_image(path.as_bytes());
    // SAFETY: The dispatcher owns the active identity, and the exec has succeeded.
    unsafe { ACTIVE.comm = comm_of(path.as_bytes()) };
    // HATOS: K27. The new image's argument vector is what `/proc/<pid>/cmdline` returns.
    // SAFETY: The dispatcher owns the command table and the active identity, and the exec has succeeded.
    unsafe {
        (*addr_of_mut!(COMMAND_LINES)).insert(
            ACTIVE.tgid,
            kernel_core::procfs::cmdline_bytes(argv.iter().copied()),
        );
    }
    if let Some(mut parent) = parent {
        let child = save_context(frame, 0);
        // SAFETY: This is the vfork parent observed before the address-space swap.
        let parent_context = unsafe { (*addr_of_mut!(VFORK_PARENT)).take() }
            .unwrap_or_else(|| fail("missing vfork parent"));
        super::fs::switch_task(child.id.tgid, parent_context.id.tgid, false);
        exchange_image(&mut parent);
        // SAFETY: Only this dispatcher restores the vfork parent and queues the child.
        unsafe {
            HANDLERS = parent_context.saved_handlers;
            (*addr_of_mut!(RUNNABLE)).push_back(Task {
                context: child,
                image: Some(parent),
            });
        };
        Ok(restore_context(frame, &parent_context))
    } else {
        Ok(0)
    }
}

fn exit_child(frame: &mut SyscallFrame, status: i32) -> Option<i64> {
    if current_pid() == 1 {
        return None;
    }
    // SAFETY: Only the synchronous dispatcher manages task state.
    unsafe {
        let exiting = ACTIVE.tgid;
        if CONSOLE_SESSION == Some(exiting) {
            CONSOLE_SESSION = None;
        }
        if ACTIVE.session == exiting {
            super::fs::release_pty_session(exiting);
        }
        let parent_pid = ACTIVE.parent;
        let notice = ChildNotification {
            pid: exiting,
            uid: ACTIVE.credentials.uid,
            status,
        };
        let runnable = &mut *addr_of_mut!(RUNNABLE);
        let eligible = |task: &&mut Task| {
            task.context.id.tgid == parent_pid
                && (task.context.signals.child_action[0] > 1
                    || task.context.signal_mask & CHILD_MASK != 0)
        };
        let receiver = runnable
            .iter_mut()
            .filter(eligible)
            .find(|task| task.context.signal_mask & CHILD_MASK == 0);
        if let Some(task) = receiver {
            task.context.signals.child_exit.get_or_insert(notice);
        } else if let Some(task) = runnable.iter_mut().find(eligible) {
            task.context.signals.child_exit.get_or_insert(notice);
        }
        for task in runnable {
            if task.context.id.parent == exiting {
                task.context.id.parent = 1;
                task.context.id.pending_control |=
                    control_mask(task.context.id.parent_death_signal);
            }
        }
        let exited = &mut *addr_of_mut!(EXITED_CHILDREN);
        for child in exited.iter_mut() {
            if child.id.parent == exiting {
                child.id.parent = 1;
            }
        }
        if exited.try_reserve(1).is_err() {
            fail("child exit record was not allocated");
        }
        exited.push(ChildExit {
            id: Identity {
                pid: ACTIVE.tgid,
                ..ACTIVE
            },
            status,
        });
        if let Some(mut parent) = (*addr_of_mut!(VFORK_PARENT)).take() {
            if parent.signals.child_action[0] > 1 {
                parent.signals.child_exit.get_or_insert(notice);
            }
            super::fs::switch_task(ACTIVE.tgid, parent.id.tgid, true);
            super::fs::reap_after_exit();
            HANDLERS = parent.saved_handlers;
            return Some(restore_context(frame, &parent));
        }
        let runnable = &mut *addr_of_mut!(RUNNABLE);
        let mut next = runnable
            .pop_front()
            .unwrap_or_else(|| fail("no runnable task after child exit"));
        super::fs::switch_task(ACTIVE.tgid, next.context.id.tgid, true);
        drop(switch_image(&mut next, runnable));
        super::fs::reap_after_exit();
        Some(restore_context(frame, &next.context))
    }
}

fn matches_child(caller: &Identity, pid: i32, id: &Identity) -> bool {
    if id.pid != id.tgid || id.parent != caller.tgid {
        return false;
    }
    match pid {
        -1 => true,
        0 => id.group == caller.group,
        1.. => id.pid == pid,
        _ => pid.checked_neg() == Some(id.group),
    }
}

fn wait_child(frame: &mut SyscallFrame) -> i64 {
    use kernel_core::abi::{errno, proc};
    const WAIT_FLAGS: u64 = proc::WNOHANG | proc::WUNTRACED | proc::WCONTINUED | 0xe000_0000;
    let [pid, status, flags, usage, ..] = frame.args;
    let pid = pid_arg(pid);
    if flags & u64::from(u32::MAX) & !WAIT_FLAGS != 0 {
        return -errno::EINVAL;
    }
    if flags & 0xc000_0000 == 0x8000_0000 {
        return -errno::ECHILD;
    }
    // SAFETY: Only the synchronous dispatcher accesses this child table.
    let (caller, exited) = unsafe { (ACTIVE, &mut *addr_of_mut!(EXITED_CHILDREN)) };
    let Some(index) = exited
        .iter()
        .position(|child| matches_child(&caller, pid, &child.id))
    else {
        // SAFETY: The run queue belongs to this synchronous dispatcher.
        if !unsafe {
            (*addr_of_mut!(RUNNABLE))
                .iter()
                .any(|task| matches_child(&caller, pid, &task.context.id))
        } {
            return -errno::ECHILD;
        }
        if flags & proc::WNOHANG != 0 {
            return 0;
        }
        // Reenter wait4 once this task is rescheduled, using the saved syscall arguments.
        frame.instruction -= 2;
        return schedule(frame, 61);
    };
    let child = exited[index];
    let status_out = if status == 0 {
        None
    } else {
        let Some(output) = user_buffer(status, size_of::<i32>(), true) else {
            return -errno::EFAULT;
        };
        Some(output)
    };
    if usage != 0 {
        const RUSAGE_BYTES: usize = 18 * size_of::<i64>();
        let Some(output) = user_buffer(usage, RUSAGE_BYTES, true) else {
            return -errno::EFAULT;
        };
        // SAFETY: The complete optional rusage output is writable.
        unsafe { output.write_bytes(0, RUSAGE_BYTES) };
    }
    if let Some(output) = status_out {
        // SAFETY: The optional status output was checked above.
        unsafe { output.cast::<i32>().write_unaligned(child.status) };
    }
    exited.remove(index);
    i64::from(child.id.pid)
}

#[unsafe(naked)]
unsafe extern "C" fn syscall_entry() {
    naked_asm!(
        syscall_stack!(), save_registers!(),
        "fxsave64 [rip + {fp}]",
        "mov rsi, rsp",
        "mov rdi, rax",
        "call {handler}",
        "mov [rsp + {rax}], rax",
        "fxrstor64 [rip + {fp}]",
        restore_registers!(),
        rax = const core::mem::offset_of!(SyscallFrame, rax),
        fp = sym FLOATING_POINT_STATE,
        handler = sym dispatch_syscall,
    );
}

#[unsafe(naked)]
unsafe extern "C" fn timer_entry() {
    naked_asm!(
        save_registers!(), "cld",
        "fxsave64 [rip + {fp}]",
        "mov rdi, rsp",
        "call {handler}",
        "fxrstor64 [rip + {fp}]",
        restore_registers!(),
        fp = sym FLOATING_POINT_STATE,
        handler = sym preempt,
    );
}

extern "sysv64" fn preempt(frame: &mut SyscallFrame) {
    super::processors::eoi();
    parallel::rendezvous();
    #[cfg(feature = "x86-hardware")]
    super::hda::poll();
    let result = schedule(frame, frame.rax);
    frame.rax = deliver_pending(frame, result);
    parallel::launch();
    super::processors::rearm();
}

pub(super) fn user_buffer(address: u64, len: usize, write: bool) -> Option<*mut u8> {
    if address >= super::gop::USER_FB_BASE as u64 {
        let offset = usize::try_from(address - super::gop::USER_FB_BASE as u64).ok()?;
        // SAFETY: This dispatcher is the sole owner of the active mappings.
        let shared = unsafe { &*addr_of_mut!(SHARED_MAPPINGS) };
        let (&start, mapping) = shared.range(..=offset).next_back()?;
        let relative = offset - start;
        if mapping.is_mmio()
            || write && !mapping.writable
            || relative.checked_add(len)? > mapping.length
        {
            return None;
        }
        return Some((mapping.base() + relative as u64) as *mut u8);
    }
    let start = usize::try_from(address).ok()?;
    let end = start.checked_add(len)?;
    if !vm::in_window(start) || end > USER_END {
        return None;
    }
    // The active space is installed, so the user address is valid for the kernel too. Every page
    // of the range gets its frame, and a shared page its private copy, before the caller uses it.
    if len != 0 && !active().prepare(start, len, write) {
        return None;
    }
    Some(start as *mut u8)
}

fn map_framebuffer(fd: u64, length: u64, writable: bool, offset: u64) -> Result<i64, i64> {
    let length = usize::try_from(length).map_err(|_| -errno::EINVAL)?;
    let dma = match super::fs::dma_buf(fd, writable) {
        Ok(buffer) => Some(buffer),
        Err(error) if error == -errno::ENODEV => None,
        Err(error) => return Err(error),
    };
    let (offset, backing) = if let Some(buffer) = dma {
        let start = usize::try_from(offset).map_err(|_| -errno::EINVAL)?;
        if !start.is_multiple_of(PAGE_SIZE)
            || length == 0
            || start
                .checked_add(length)
                .is_none_or(|end| end > buffer.size())
        {
            return Err(-errno::EINVAL);
        }
        (start, super::gop::Backing::Drm(buffer))
    } else if super::fs::is_drm_card(fd) {
        let buffer = super::fs::drm_card(fd, |card| card.mapping(offset, length, writable))?;
        (0, super::gop::Backing::Drm(buffer))
    } else {
        let start = usize::try_from(offset).map_err(|_| -errno::EINVAL)?;
        if let Some(lease) = super::fs::map_memfd(fd, start, length, writable)? {
            return install_shared_mapping(
                start,
                length,
                writable,
                super::gop::Backing::Memfd(lease),
            );
        }
        let fb = super::fs::framebuffer(fd, writable)?;
        if offset != 0 || length == 0 || length > fb.length as usize {
            return Err(-errno::EINVAL);
        }
        (0, super::gop::Backing::Mmio(fb.base))
    };
    install_shared_mapping(offset, length, writable, backing)
}

fn install_shared_mapping(
    backing_offset: usize,
    length: usize,
    writable: bool,
    backing: super::gop::Backing,
) -> Result<i64, i64> {
    let length = length
        .checked_next_multiple_of(PAGE_SIZE)
        .ok_or(-errno::ENOMEM)?;
    // SAFETY: The only CPU serializes changes to the active mapping table.
    let shared = unsafe { &mut *addr_of_mut!(SHARED_MAPPINGS) };
    let mut offset = 0;
    for (&start, mapping) in shared.iter() {
        if start - offset >= length {
            break;
        }
        offset = start + mapping.length;
    }
    if offset
        .checked_add(length)
        .is_none_or(|end| end > super::gop::APERTURE_BYTES)
    {
        return Err(-errno::ENOMEM);
    }
    let mapping = super::gop::Mapping {
        offset: backing_offset,
        length,
        writable,
        backing,
    };
    super::gop::set_mapping(offset, length, Some(&mapping));
    shared.insert(offset, mapping);
    i64::try_from(super::gop::USER_FB_BASE + offset).map_err(|_| -errno::EOVERFLOW)
}

fn unmap_framebuffer(address: u64, length: u64) -> Result<i64, i64> {
    let offset =
        usize::try_from(address - super::gop::USER_FB_BASE as u64).map_err(|_| -errno::EINVAL)?;
    let length = usize::try_from(length)
        .ok()
        .filter(|length| *length != 0)
        .and_then(|length| length.checked_next_multiple_of(PAGE_SIZE))
        .ok_or(-errno::EINVAL)?;
    let end = offset
        .checked_add(length)
        .filter(|end| *end <= super::gop::APERTURE_BYTES)
        .ok_or(-errno::EINVAL)?;
    if !offset.is_multiple_of(PAGE_SIZE) {
        return Err(-errno::EINVAL);
    }
    // SAFETY: This dispatcher is the sole owner of the active mappings.
    let shared = unsafe { &mut *addr_of_mut!(SHARED_MAPPINGS) };
    let mut retained = Vec::new();
    shared.retain(|&start, mapping| {
        let stop = start + mapping.length;
        if start >= end || stop <= offset {
            return true;
        }
        if start < offset {
            let mut prefix = mapping.clone();
            prefix.length = offset - start;
            retained.push((start, prefix));
        }
        if stop > end {
            let mut suffix = mapping.clone();
            suffix.offset += end - start;
            suffix.length = stop - end;
            retained.push((end, suffix));
        }
        let cleared = start.max(offset);
        super::gop::set_mapping(cleared, stop.min(end) - cleared, None);
        false
    });
    shared.extend(retained);
    Ok(0)
}

fn framebuffer_ioctl(fd: u64, request: u32, address: u64) -> Result<(), i64> {
    let fb = super::fs::framebuffer(fd, false)?;
    let copy = |bytes: &[u8]| {
        let output = user_buffer(address, bytes.len(), true).ok_or(-errno::EFAULT)?;
        // SAFETY: The validated output holds the entire structure.
        unsafe { copy_nonoverlapping(bytes.as_ptr(), output, bytes.len()) };
        Ok(())
    };
    if request == 0x4602 {
        copy(&fb.fixed())
    } else {
        let fields = fb.variable();
        // SAFETY: The populated ABI consists solely of native-endian u32 fields.
        let bytes = unsafe {
            core::slice::from_raw_parts(fields.as_ptr().cast::<u8>(), size_of_val(&fields))
        };
        copy(bytes)
    }
}

const MAP_SHARED: u64 = 1;
const MAP_PRIVATE: u64 = 2;
const MAP_FIXED: u64 = 0x10;
const MAP_FIXED_NOREPLACE: u64 = 0x10_0000;
const MAP_ANONYMOUS: u64 = 0x20;
const MAP_NORESERVE: u64 = 0x4000;
// Linux ignores these legacy mapping hints. The glibc loader still uses them.
const MAP_DENYWRITE: u64 = 0x0800;
const MAP_EXECUTABLE: u64 = 0x1000;
const MAP_STACK: u64 = 0x0002_0000;

/// The protection of a `PROT_*` argument. Unknown bits are `EINVAL`.
fn protection_of(protection: u64) -> Result<Prot, i64> {
    Prot::from_bits(protection).ok_or(-errno::EINVAL)
}

fn munmap(address: u64, length: u64) -> Result<i64, i64> {
    if address >= super::gop::USER_FB_BASE as u64 {
        return unmap_framebuffer(address, length);
    }
    if !address.is_multiple_of(PAGE_SIZE as u64) {
        return Err(-errno::EINVAL);
    }
    active().unmap(address, length)?;
    Ok(0)
}

/// Fills the pages of a file mapping from the file at `offset`, zero past its end. Whole pages of
/// a file in the boot archive are mapped in place and shared, and a write gives the page a
/// private copy.
fn populate_file(
    space: &mut Space,
    fd: u64,
    offset: usize,
    address: u64,
    length: usize,
) -> Result<(), i64> {
    let start = address as usize;
    let mut done = 0;
    if let Some(bytes) = super::fs::archive_file(fd)
        && offset.is_multiple_of(PAGE_SIZE)
        && bytes.as_ptr().addr().is_multiple_of(PAGE_SIZE)
    {
        let whole = bytes.len().saturating_sub(offset).min(length) / PAGE_SIZE * PAGE_SIZE;
        while done < whole
            && space.alias(
                start + done,
                bytes.as_ptr().addr() as u64 + (offset + done) as u64,
                Prot::READ_WRITE,
            )
        {
            done += PAGE_SIZE;
        }
    }
    let mut chunk = alloc::vec![0_u8; length.min(64 * 1024)];
    while done < length {
        let count = (length - done).min(chunk.len());
        let read = super::fs::pread(fd, &mut chunk[..count], offset + done);
        if read < 0 {
            return Err(read);
        }
        let populated = usize::try_from(read).map_err(|_| -errno::EIO)?;
        chunk[populated..count].fill(0);
        space.write(start + done, &chunk[..count])?;
        done += count;
    }
    Ok(())
}

/// `mmap(MAP_SHARED)` of a regular file outside the boot archive: read-only file pages, shared with
/// every other mapping of the file and read on first touch (research R4, #465). Supports advisory
/// hints, `MAP_FIXED`, and `MAP_FIXED_NOREPLACE`. A writable shared mapping is refused, because
/// the file is not written through the mapping.
fn map_shared_file(
    file: (kernel_core::filemap::FileId, bool),
    hint: u64,
    length: u64,
    protection: u64,
    flags: u64,
    offset: u64,
) -> Result<i64, i64> {
    if flags
        & !(MAP_SHARED
            | MAP_FIXED
            | MAP_FIXED_NOREPLACE
            | MAP_DENYWRITE
            | MAP_EXECUTABLE
            | MAP_STACK)
        != 0
    {
        return Err(-errno::EINVAL);
    }
    let prot = protection_of(protection)?;
    if prot.bits() & 2 != 0 {
        return Err(-errno::EACCES);
    }
    if prot.bits() & Prot::EXEC.bits() != 0 && file.1 {
        return Err(-errno::EPERM);
    }
    if length == 0 || !offset.is_multiple_of(PAGE_SIZE as u64) {
        return Err(-errno::EINVAL);
    }
    let length = length
        .checked_next_multiple_of(PAGE_SIZE as u64)
        .ok_or(-errno::ENOMEM)?;
    let placement = if flags & MAP_FIXED_NOREPLACE != 0 {
        Placement::FixedNoReplace(hint)
    } else if flags & MAP_FIXED != 0 {
        Placement::Fixed(hint)
    } else {
        Placement::Any {
            hint: (hint != 0).then_some(hint),
        }
    };
    let address = active().map_file(placement, length, prot, file, offset, true)?;
    i64::try_from(address).map_err(|_| -errno::EOVERFLOW)
}

fn private_mmap(arguments: &[u64; 6]) -> Result<i64, i64> {
    let [hint, length, protection, flags, fd, offset] = *arguments;
    if length == 0
        || flags & MAP_PRIVATE == 0
        || flags
            & !(MAP_PRIVATE
                | MAP_FIXED
                | MAP_FIXED_NOREPLACE
                | MAP_ANONYMOUS
                | MAP_DENYWRITE
                | MAP_EXECUTABLE
                | MAP_STACK)
            != 0
    {
        return Err(-errno::EINVAL);
    }
    let prot = protection_of(protection)?;
    let length = length
        .checked_next_multiple_of(PAGE_SIZE as u64)
        .ok_or(-errno::ENOMEM)?;
    let file_offset = usize::try_from(offset).map_err(|_| -errno::EOVERFLOW)?;
    if !file_offset.is_multiple_of(PAGE_SIZE) {
        return Err(-errno::EINVAL);
    }
    // MAP_FIXED replaces whatever is there. MAP_FIXED_NOREPLACE fails with EEXIST instead, and
    // any other hint is advisory (contract K3).
    // NOREPLACE is tested first: Linux callers may set MAP_FIXED with it, and it still means
    // "refuse an overlap".
    let placement = if flags & MAP_FIXED_NOREPLACE != 0 {
        Placement::FixedNoReplace(hint)
    } else if flags & MAP_FIXED != 0 {
        Placement::Fixed(hint)
    } else {
        Placement::Any {
            hint: (hint != 0).then_some(hint),
        }
    };
    let anonymous = flags & MAP_ANONYMOUS != 0;
    if !anonymous {
        // HATOS: Check the descriptor before the range is replaced, so a failed call (EBADF,
        // for one) leaves the previous mapping at the fixed address intact, as on Linux.
        let probe = super::fs::pread(fd, &mut [], 0);
        if probe < 0 {
            return Err(probe);
        }
        if prot.bits() & Prot::EXEC.bits() != 0 && super::fs::opened_noexec(fd) {
            return Err(-errno::EPERM);
        }
    }
    if !anonymous && let Some(file) = super::fs::mapped_file(fd)? {
        // A file outside the boot archive is mapped as file pages, read on first touch (research R4).
        let address =
            active().map_file(placement, length, prot, file, file_offset as u64, false)?;
        return i64::try_from(address).map_err(|_| -errno::EOVERFLOW);
    }
    // A file is written into the new pages before the mapping takes its protection, so a read-only
    // file mapping is mapped writable first.
    let initial = if anonymous { prot } else { Prot::READ_WRITE };
    let space = active();
    let address = space.map(placement, length, initial)?;
    if !anonymous {
        if let Err(error) = populate_file(space, fd, file_offset, address, length as usize) {
            let _ = space.unmap(address, length);
            return Err(error);
        }
        if prot != Prot::READ_WRITE {
            space.protect(address, length, prot)?;
        }
    }
    i64::try_from(address).map_err(|_| -errno::EOVERFLOW)
}

fn mmap(arguments: &[u64; 6]) -> i64 {
    let mut arguments = *arguments;
    // Commit is charged when a region is committed, so NORESERVE has no further effect.
    arguments[3] &= !MAP_NORESERVE;
    // HATOS: A hint is advisory for a shared mapping (contract K3), so a memfd or the framebuffer ignores it.
    let [hint, length, protection, flags, fd, offset] = arguments;
    if flags & MAP_SHARED != 0 && flags & MAP_PRIVATE == 0 && flags & MAP_ANONYMOUS == 0 {
        match super::fs::mapped_file(fd) {
            Ok(Some(file)) => {
                return map_shared_file(file, hint, length, protection, flags, offset)
                    .unwrap_or_else(|error| error);
            }
            Err(error) => return error,
            Ok(None) => {}
        }
        if matches!(protection, 1 | 3) && flags == MAP_SHARED {
            match map_framebuffer(fd, length, protection == 3, offset) {
                Err(error) if error == -errno::ENODEV && protection == 1 => {
                    // Read-only file consumers can use a snapshot of the RAM file.
                    let mut snapshot = arguments;
                    snapshot[3] = MAP_PRIVATE;
                    return private_mmap(&snapshot).unwrap_or_else(|error| error);
                }
                result => return result.unwrap_or_else(|error| error),
            }
        }
    }
    private_mmap(&arguments).unwrap_or_else(|error| error)
}

fn mprotect(address: u64, length: u64, protection: u64) -> Result<i64, i64> {
    let prot = protection_of(protection)?;
    if length == 0 {
        return Ok(0);
    }
    if !address.is_multiple_of(PAGE_SIZE as u64) {
        return Err(-errno::EINVAL);
    }
    let size = length
        .checked_next_multiple_of(PAGE_SIZE as u64)
        .ok_or(-errno::ENOMEM)?;
    active().protect(address, size, prot)?;
    Ok(0)
}

/// `mremap`: resizes or moves a mapping. Only the flags `MREMAP_MAYMOVE` and `MREMAP_FIXED` are
/// supported. `MREMAP_DONTUNMAP` is refused with `EINVAL`.
fn mremap(arguments: &[u64; 6]) -> Result<i64, i64> {
    let [old, old_length, new_length, flags, new_address, _] = *arguments;
    let may_move = flags & kernel_core::abi::mremap::MAYMOVE != 0;
    let fixed = flags & kernel_core::abi::mremap::FIXED != 0;
    if flags & !(kernel_core::abi::mremap::MAYMOVE | kernel_core::abi::mremap::FIXED) != 0
        || (fixed && !may_move)
        || !old.is_multiple_of(PAGE_SIZE as u64)
        || old_length == 0
        || new_length == 0
    {
        return Err(-errno::EINVAL);
    }
    if fixed && !new_address.is_multiple_of(PAGE_SIZE as u64) {
        return Err(-errno::EINVAL);
    }
    let address = active().remap(
        old,
        old_length,
        new_length,
        may_move,
        fixed.then_some(new_address),
    )?;
    i64::try_from(address).map_err(|_| -errno::EOVERFLOW)
}

/// `madvise`: `MADV_DONTNEED` and `MADV_FREE` return the range's frames, and the range reads as
/// zeros on its next access. The other advice values are accepted and change nothing, because
/// the kernel does not page anything out.
fn madvise(address: u64, length: u64, advice: u64) -> Result<i64, i64> {
    use kernel_core::abi::madv;
    if !address.is_multiple_of(PAGE_SIZE as u64) {
        return Err(-errno::EINVAL);
    }
    match advice {
        madv::NORMAL | madv::RANDOM | madv::SEQUENTIAL | madv::WILLNEED => Ok(0),
        madv::DONTNEED | madv::FREE => {
            if length == 0 {
                return Ok(0);
            }
            let size = length
                .checked_next_multiple_of(PAGE_SIZE as u64)
                .ok_or(-errno::ENOMEM)?;
            active().discard(address, size)?;
            Ok(0)
        }
        _ => Err(-errno::EINVAL),
    }
}

/// Moves the program break within its reserved span. Growing commits the pages, and shrinking
/// returns their frames. A failed commit leaves the break where it was.
fn brk(address: u64) -> i64 {
    let space = active();
    let current = space.program_break;
    let span = USER_BASE + BRK_BASE..=USER_BASE + BRK_BASE + BRK_SPAN;
    let Some(next) = usize::try_from(address)
        .ok()
        .filter(|next| span.contains(next))
    else {
        return i64::try_from(current).unwrap_or(-errno::EOVERFLOW);
    };
    let old_end = current.next_multiple_of(PAGE_SIZE);
    let new_end = next.next_multiple_of(PAGE_SIZE);
    let changed = if new_end > old_end {
        space.protect(old_end as u64, (new_end - old_end) as u64, Prot::READ_WRITE)
    } else if new_end < old_end {
        space.protect(new_end as u64, (old_end - new_end) as u64, Prot::NONE)
    } else {
        Ok(())
    };
    if changed.is_err() {
        return i64::try_from(current).unwrap_or(-errno::EOVERFLOW);
    }
    space.program_break = next;
    i64::try_from(next).unwrap_or(-errno::EOVERFLOW)
}

fn getcwd(address: u64, size: u64) -> i64 {
    use kernel_core::abi::errno;
    let path = match super::fs::cwd() {
        Ok(path) => path,
        Err(error) => return error,
    };
    let count = path.len() + 1;
    if size == 0 {
        return -errno::EINVAL;
    }
    if size < count as u64 {
        return -errno::ERANGE;
    }
    let Some(output) = user_buffer(address, count, true) else {
        return -errno::EFAULT;
    };
    // SAFETY: The output range includes the whole path and its terminator.
    unsafe {
        copy_nonoverlapping(path.as_ptr(), output, path.len());
        output.add(path.len()).write(0);
    }
    i64::try_from(count).unwrap_or(-errno::EOVERFLOW)
}

fn read_path_bytes(address: u64) -> Result<alloc::vec::Vec<u8>, i64> {
    let mut bytes = alloc::vec::Vec::new();
    for offset in 0..4096 {
        let Some(byte) = address
            .checked_add(offset)
            .and_then(|at| user_buffer(at, 1, false))
        else {
            return Err(-14);
        };
        // SAFETY: The preceding check covers this byte in the user backing.
        let byte = unsafe { byte.read() };
        if byte == 0 {
            return Ok(bytes);
        }
        bytes.push(byte);
    }
    Err(-36)
}

fn read_path(address: u64) -> Result<alloc::string::String, i64> {
    let bytes = read_path_bytes(address)?;
    alloc::string::String::from_utf8(bytes).map_err(|error| {
        super::gap_log::invalid_utf8_path(error.as_bytes());
        -22
    })
}

/// `gettimeofday` (96): the realtime clock as a `timeval`, and the zero timezone (contract K28).
/// Either pointer may be NULL; a bad pointer is `EFAULT`.
fn gettimeofday(tv: u64, tz: u64) -> Result<i64, i64> {
    use kernel_core::timeofday;
    if tv != 0 {
        let output = user_buffer(tv, size_of::<[i64; 2]>(), true).ok_or(-errno::EFAULT)?;
        let [seconds, nanoseconds] = super::clock::gettime(0)?;
        // SAFETY: user_buffer checked that the 16 bytes at `tv` are writable user memory, and the
        // write is unaligned, so the buffer needs no alignment.
        unsafe {
            output
                .cast::<[i64; 2]>()
                .write_unaligned(timeofday::timeval(seconds, nanoseconds))
        };
    }
    if tz != 0 {
        let output = user_buffer(tz, size_of::<[i32; 2]>(), true).ok_or(-errno::EFAULT)?;
        // SAFETY: user_buffer checked that the 8 bytes at `tz` are writable user memory, and the
        // write is unaligned.
        unsafe {
            output
                .cast::<[i32; 2]>()
                .write_unaligned(timeofday::UTC_ZONE)
        };
    }
    Ok(0)
}

/// Whether task `id` is selected by `(which, who)` for `ioprio_get` / `ioprio_set`.
/// Zero names the caller's own pid, process group, or real user ID.
fn ioprio_target(which: i32, who: i32, caller: &Identity, id: &Identity) -> bool {
    use kernel_core::ioprio::{IOPRIO_WHO_PGRP, IOPRIO_WHO_PROCESS};
    match which {
        IOPRIO_WHO_PROCESS => {
            let pid = if who == 0 { caller.pid } else { who };
            id.pid == pid
        }
        IOPRIO_WHO_PGRP => {
            let group = if who == 0 { caller.group } else { who };
            id.group == group
        }
        _ => {
            if who == -1 {
                return false;
            }
            let uid = if who == 0 {
                caller.credentials.uid
            } else {
                who.cast_unsigned()
            };
            id.credentials.uid == uid
        }
    }
}

/// `ioprio_set` (251): sets the per-task I/O priority for a process, group, or user (#541).
/// Validates the priority and target permissions before mutating any task.
fn ioprio_set(which: u64, who: u64, ioprio: u64) -> Result<i64, i64> {
    use kernel_core::cred::{CAP_SYS_ADMIN, CAP_SYS_NICE};
    use kernel_core::ioprio::{may_set_target, validate_ioprio, which_valid};
    let ids = live_identities();
    let caller = ids[0];
    let has_cap_sys_nice = caller.credentials.is_privileged(CAP_SYS_NICE);
    let can_set_rt = has_cap_sys_nice || caller.credentials.is_privileged(CAP_SYS_ADMIN);
    let value = validate_ioprio(pid_arg(ioprio), can_set_rt)?;
    let which = pid_arg(which);
    which_valid(which)?;
    let who = pid_arg(who);
    let mut targets = Vec::new();
    for id in ids
        .iter()
        .filter(|id| ioprio_target(which, who, &caller, id))
    {
        let (caller_permitted, target_permitted, has_ns_cap_sys_nice) = if id.userns == 0 {
            (
                caller.credentials.caps_permitted,
                id.credentials.caps_permitted,
                has_cap_sys_nice,
            )
        } else {
            let caller_ns_perm = if caller.userns == id.userns {
                caller.namespace_caps[1]
            } else {
                caller.credentials.caps_permitted
            };
            // SAFETY: Only the synchronous dispatcher accesses the user-namespace table.
            let holds_ns = unsafe { (*addr_of_mut!(USERNS)).holds_in(caller.userns, id.userns) };
            let ns_nice =
                has_cap_sys_nice || (caller.namespace_caps[0] & CAP_SYS_NICE != 0 && holds_ns);
            (caller_ns_perm, id.namespace_caps[1], ns_nice)
        };
        if !may_set_target(
            caller.credentials.uid,
            caller.credentials.euid,
            caller_permitted,
            id.credentials.uid,
            target_permitted,
            has_cap_sys_nice,
            has_ns_cap_sys_nice,
        ) {
            return Err(-errno::EPERM);
        }
        targets.push(id.pid);
    }
    if targets.is_empty() {
        return Err(-errno::ESRCH);
    }
    // SAFETY: Only the synchronous dispatcher modifies active and queued task identities.
    unsafe {
        for pid in targets {
            if ACTIVE.pid == pid {
                ACTIVE.ioprio = value;
            }
            if let Some(parent) = (*addr_of_mut!(VFORK_PARENT)).as_mut()
                && parent.id.pid == pid
            {
                parent.id.ioprio = value;
            }
            for task in (*addr_of_mut!(RUNNABLE)).iter_mut() {
                if task.context.id.pid == pid {
                    task.context.id.ioprio = value;
                }
            }
        }
    }
    Ok(0)
}

/// `ioprio_get` (252): the I/O priority of a process, group or user (contract K28, #541).
/// `IOPRIO_WHO_PROCESS` returns the raw stored value (`0` if unset); `IOPRIO_WHO_PGRP` and
/// `IOPRIO_WHO_USER` return the best effective priority among matching live tasks.
fn ioprio_get(which: u64, who: u64) -> Result<i64, i64> {
    use kernel_core::ioprio::{IOPRIO_WHO_PROCESS, aggregate_ioprio, which_valid};
    let which = pid_arg(which);
    which_valid(which)?;
    let who = pid_arg(who);
    let ids = live_identities();
    let caller = ids[0];
    if which == IOPRIO_WHO_PROCESS {
        return ids
            .iter()
            .find(|id| ioprio_target(which, who, &caller, id))
            .map(|id| i64::from(id.ioprio))
            .ok_or(-errno::ESRCH);
    }
    aggregate_ioprio(
        ids.iter()
            .filter(|id| ioprio_target(which, who, &caller, id))
            .map(|id| (id.ioprio, id.nice)),
    )
}

/// `fchownat` (260): the owner and group of a name relative to a directory descriptor (contract
/// K28). `AT_SYMLINK_NOFOLLOW` changes a final symbolic link itself. An empty name is allowed only
/// with `AT_EMPTY_PATH`, and then names the object the descriptor refers to.
fn fchownat([dir, path, uid, gid, flags, ..]: [u64; 6]) -> i64 {
    let (follow, empty_path) = match kernel_core::cred::fchownat_flags(flags) {
        Ok(flags) => flags,
        Err(error) => return error,
    };
    let uid = pid_arg(uid).cast_unsigned();
    let gid = pid_arg(gid).cast_unsigned();
    let name = match read_path(path) {
        Ok(name) => name,
        Err(error) => return error,
    };
    if name.is_empty() {
        if !empty_path {
            return -errno::ENOENT;
        }
        return match dirfd(dir) {
            Some(fd) => super::fs::fchown(fd, uid, gid),
            None => {
                super::fs::chown(None, ".", uid, gid, follow).map_or_else(|error| error, |()| 0)
            }
        };
    }
    super::fs::chown(dirfd(dir), &name, uid, gid, follow).map_or_else(|error| error, |()| 0)
}

fn link_call(number: u64, [a, b, c, d, flags, ..]: [u64; 6]) -> Result<(), i64> {
    use super::fs::{LinkSource, link};
    let follow = u64::from(kernel_core::abi::open_flags::AT_SYMLINK_FOLLOW);
    match number {
        86 => link(
            LinkSource::Hard(None, &read_path(a)?, false),
            None,
            &read_path(b)?,
        ),
        88 => link(LinkSource::Symbolic(&read_path(a)?), None, &read_path(b)?),
        265 if flags & !follow == 0 => link(
            LinkSource::Hard(dirfd(a), &read_path(b)?, flags != 0),
            dirfd(c),
            &read_path(d)?,
        ),
        266 => link(
            LinkSource::Symbolic(&read_path(a)?),
            dirfd(b),
            &read_path(c)?,
        ),
        _ => Err(-errno::EINVAL),
    }
}

fn utimensat([fd, path, times, flags, ..]: [u64; 6]) -> Result<(), i64> {
    use kernel_core::abi::Timespec;
    const NOFOLLOW: u64 = 0x100;
    const EMPTY_PATH: u64 = 0x1000;
    const NOW: i64 = (1 << 30) - 1;
    const OMIT: i64 = NOW - 1;
    if flags & !(NOFOLLOW | EMPTY_PATH) != 0 || (path == 0 && flags != 0) {
        return Err(-errno::EINVAL);
    }
    let [tv_sec, tv_nsec] = super::clock::gettime(0)?;
    let now = Timespec { tv_sec, tv_nsec };
    let mut stamps = [Some(now); 2];
    let mut current = true;
    if times != 0 {
        let input = user_buffer(times, size_of::<[Timespec; 2]>(), false).ok_or(-errno::EFAULT)?;
        // SAFETY: Both consecutive timespecs were checked for readable user memory.
        let raw = unsafe { input.cast::<[Timespec; 2]>().read_unaligned() };
        for (stamp, t) in stamps.iter_mut().zip(raw) {
            current &= t.tv_nsec == NOW;
            *stamp = match t.tv_nsec {
                NOW => Some(now),
                OMIT => None,
                0..=999_999_999 => Some(t),
                _ => return Err(-errno::EINVAL),
            };
        }
        if stamps == [None, None] {
            return Ok(());
        }
    }
    let name = if path == 0 {
        // libc implements futimens with a null pathname and a real descriptor.
        if dirfd(fd).is_none() {
            return Err(-errno::EBADF);
        }
        None
    } else {
        let name = read_path(path)?;
        (!name.is_empty() || flags & EMPTY_PATH == 0).then_some(name)
    };
    super::fs::set_times(
        dirfd(fd),
        name.as_deref(),
        flags & NOFOLLOW == 0,
        stamps,
        now,
        current,
    )
}

fn rename_call(number: u64, args: [u64; 6]) -> i64 {
    let (old_dir, old, new_dir, new) = if number == 82 {
        (None, args[0], None, args[1])
    } else {
        (dirfd(args[0]), args[1], dirfd(args[2]), args[3])
    };
    read_path(old)
        .and_then(|old| read_path(new).map(|new| super::fs::rename(old_dir, &old, new_dir, &new)))
        .unwrap_or_else(|error| error)
}

fn mkdir(fd: Option<u64>, address: u64, mode: u64) -> i64 {
    read_path(address).map_or_else(
        |error| error,
        |path| {
            super::fs::mkdir(
                fd,
                &path,
                u32::try_from(masked_creation_mode(mode & 0o7777)).unwrap_or(0),
            )
        },
    )
}

fn unlink_call(number: u64, args: [u64; 6]) -> i64 {
    let (fd, address, directory) = match number {
        84 => (None, args[0], true),
        87 => (None, args[0], false),
        _ => {
            let flags = args[2] & u64::from(u32::MAX);
            let removedir = u64::from(kernel_core::abi::open_flags::AT_REMOVEDIR);
            if flags != 0 && flags != removedir {
                return -22;
            }
            (dirfd(args[0]), args[1], flags == removedir)
        }
    };
    read_path(address).map_or_else(
        |error| error,
        |path| super::fs::unlink(fd, &path, directory),
    )
}

/// A path or word argument of `mount`, which may be a null pointer.
fn read_optional(address: u64) -> Result<String, i64> {
    if address == 0 {
        Ok(String::new())
    } else {
        read_path(address)
    }
}

fn mount(args: &[u64; 6]) -> i64 {
    let [source, target, kind, flags, data, _] = *args;
    let mount = || {
        let source = read_optional(source)?;
        let target = read_path(target)?;
        let kind = read_optional(kind)?;
        let data = read_optional(data)?;
        Ok(super::fs::mount(&source, &target, &kind, flags, &data))
    };
    mount().unwrap_or_else(|error| error)
}

fn read_file(fd: u64, address: u64, length: u64) -> i64 {
    let Ok(length) = usize::try_from(length) else {
        return -22;
    };
    if length == 0 {
        return super::fs::read(fd, &mut []);
    }
    let Some(output) = user_buffer(address, length, true) else {
        return -14;
    };
    // SAFETY: user_buffer validates the writable range, with one task running.
    super::fs::read(fd, unsafe {
        core::slice::from_raw_parts_mut(output, length)
    })
}

fn write_file(fd: u64, address: u64, length: u64) -> i64 {
    let Ok(length) = usize::try_from(length) else {
        return -22;
    };
    let input = if length == 0 {
        &[]
    } else {
        let Some(data) = user_buffer(address, length, false) else {
            return -14;
        };
        // SAFETY: The checked range is readable and there is only one task.
        unsafe { core::slice::from_raw_parts(data, length) }
    };
    super::fs::write(fd, input)
}

/// The signals that `kill` sends and that `deliver_signal` takes from a pending set, in the order
/// they are taken: the control signals, then SIGSEGV (contract K26).
fn kill_signals() -> impl Iterator<Item = u8> {
    CONTROL_SIGNALS
        .into_iter()
        .chain(core::iter::once(super::signal::SIGSEGV))
}

/// The disposition of a signal that `kill` sends: the control table's for a control signal, and
/// the process table's otherwise (contract K26).
fn delivered_action(signal: u8) -> [u64; 4] {
    match control_index(signal) {
        // SAFETY: The dispatcher owns the active thread's signal configuration, and the index is
        // one that `control_index` found in the table.
        Some(index) => unsafe { SIGNALS.control_actions[index] },
        None => handler_action(signal),
    }
}

fn control_index(signal: u8) -> Option<usize> {
    CONTROL_SIGNALS
        .iter()
        .position(|&supported| supported == signal)
}

fn kill_task(pid: i32, thread: Option<i32>, signal: i32) -> Result<i64, i64> {
    if pid <= 0 {
        return Err(-errno::EOPNOTSUPP);
    }
    let signal = u8::try_from(signal).map_err(|_| -errno::EINVAL)?;
    if signal > 64 {
        return Err(-errno::EINVAL);
    }
    // HATOS: K26. SIGSEGV is the one fault signal that `kill` delivers; its disposition is the
    // process table's, as a fault's is. SIGSTOP is checked after target lookup so PID 1 follows
    // Linux's SIGNAL_UNKILLABLE ignore rule while non-init targets still report EOPNOTSUPP (#573).
    if signal != 0
        && signal != SIGKILL
        && signal != SIGSTOP
        && signal != super::signal::SIGSEGV
        && control_index(signal).is_none()
    {
        return Err(-errno::EOPNOTSUPP);
    }
    let caller = current_credentials();
    let si_code = if thread.is_some() {
        sigmask::SI_TKILL
    } else {
        sigmask::SI_USER
    };
    let sender = (current_pid(), caller.uid, si_code);
    let matches = |id: &Identity| {
        if let Some(thread) = thread {
            id.pid == thread && id.tgid == pid
        } else {
            id.tgid == pid && id.pid == pid
        }
    };
    // SAFETY: Only the synchronous dispatcher can access active and queued tasks.
    unsafe {
        let active = &mut *addr_of_mut!(ACTIVE);
        let active_tgid = active.tgid;
        let is_active = matches(active);
        let (target_tgid, target_cred, target_mask, target_control_actions) = if is_active {
            (
                active.tgid,
                active.credentials,
                SIGNAL_MASK,
                SIGNALS.control_actions,
            )
        } else {
            let task = (*addr_of_mut!(RUNNABLE))
                .iter()
                .find(|task| matches(&task.context.id))
                .ok_or(-errno::ESRCH)?;
            (
                task.context.id.tgid,
                task.context.id.credentials,
                task.context.signal_mask,
                task.context.signals.control_actions,
            )
        };
        if !caller.can_signal(&target_cred) {
            return Err(-errno::EPERM);
        }
        if signal == 0 {
            return Ok(0);
        }
        let target_handler = if signal == SIGKILL || signal == SIGSTOP {
            0
        } else if let Some(index) = control_index(signal) {
            target_control_actions[index][0]
        } else if target_tgid == active_tgid {
            HANDLERS[usize::from(signal)][0]
        } else {
            (*addr_of_mut!(RUNNABLE))
                .iter()
                .find(|task| task.context.id.tgid == target_tgid && task.image.is_some())
                .and_then(|task| task.image.as_ref())
                .map_or(0, |img| img.handlers[usize::from(signal)][0])
        };
        if sigmask::send_ignored(target_tgid == 1, signal, target_handler, target_mask) {
            return Ok(0);
        }
        if signal == SIGSTOP {
            return Err(-errno::EOPNOTSUPP);
        }
        let target = if is_active {
            active
        } else {
            (*addr_of_mut!(RUNNABLE))
                .iter_mut()
                .find(|task| matches(&task.context.id))
                .map(|task| &mut task.context.id)
                .ok_or(-errno::ESRCH)?
        };
        if target.pending_control & control_mask(signal) == 0 {
            if let Some(index) = control_index(signal) {
                target.control_senders[index] = sender;
            } else if signal == super::signal::SIGSEGV {
                target.segv_sender = sender;
            }
        }
        target.pending_control |= control_mask(signal);
    }
    Ok(0)
}

pub(super) fn interrupt_pty_group(session: i32, group: u32) -> bool {
    if group == 0 {
        return false;
    }
    let eligible = |id: &Identity| id.session == session && id.group.cast_unsigned() == group;
    let mut signalled: Vec<i32> = Vec::new();
    // SAFETY: This runs synchronously during PTY input without dispatching or switching tasks.
    unsafe {
        let active = &mut *addr_of_mut!(ACTIVE);
        let targets = core::iter::once(active).chain(
            (*addr_of_mut!(RUNNABLE))
                .iter_mut()
                .map(|task| &mut task.context.id),
        );
        for id in targets {
            // One live recipient per process: a leaderless process must still
            // receive the terminal interrupt on a surviving thread.
            if eligible(id) && !signalled.contains(&id.tgid) {
                id.pending_control |= control_mask(SIGINT);
                signalled.push(id.tgid);
            }
        }
    }
    !signalled.is_empty()
}

fn pending_control_signal() -> Option<u8> {
    // SAFETY: The dispatcher owns the current signal state.
    let (pending, mask) = unsafe { (ACTIVE.pending_control, SIGNAL_MASK) };
    if pending & control_mask(SIGKILL) != 0 {
        return Some(SIGKILL);
    }
    kill_signals()
        .find(|&signal| pending & control_mask(signal) != 0 && mask & control_mask(signal) == 0)
}

pub(super) fn pending_signals(watched: u64) -> u64 {
    // SAFETY: The dispatcher owns the current task's pending signals and process timer table.
    let (control, child, timer) = unsafe {
        (
            ACTIVE.pending_control,
            SIGNALS.child_exit,
            process_itimer(ACTIVE.tgid),
        )
    };
    let alarm = itimer_now().is_ok_and(|now| timer.is_due(now));
    (control | (u64::from(child.is_some()) * CHILD_MASK) | (u64::from(alarm) * ALARM_MASK))
        & watched
}

pub(super) fn read_signals(watched: u64, output: &mut [u8]) -> Result<usize, i64> {
    const RECORD_SIZE: usize = 128;
    if output.len() < RECORD_SIZE {
        return Err(-errno::EINVAL);
    }
    let mut bytes = 0;
    for record in output.as_chunks_mut::<RECORD_SIZE>().0 {
        let pending = pending_signals(watched);
        if pending == 0 {
            break;
        }
        let signal = u8::try_from(pending.trailing_zeros() + 1).unwrap();
        let info = take_pending_signal_info(signal);
        let (code, pid, uid, status) = (info[2], info[4], info[5], info[6]);
        record.fill(0);
        for (offset, value) in [
            (0, u32::from(signal)),
            (8, code),
            (12, pid),
            (16, uid),
            (40, status),
        ] {
            record[offset..offset + 4].copy_from_slice(&value.to_ne_bytes());
        }
        bytes += RECORD_SIZE;
    }
    if bytes == 0 {
        Err(-errno::EAGAIN)
    } else {
        Ok(bytes)
    }
}

fn signalfd_call(number: u64, [fd, address, size, flags, ..]: [u64; 6]) -> Result<i64, i64> {
    if size != 8 {
        return Err(-errno::EINVAL);
    }
    let pointer = user_buffer(address, 8, false).ok_or(-errno::EFAULT)?;
    // SAFETY: The entire kernel signal mask was validated for reading.
    let mask = unsafe { pointer.cast::<u64>().read_unaligned() };
    let mask = mask & !control_mask(SIGKILL) & !control_mask(19);
    super::fs::signalfd(pid_arg(fd), mask, if number == 282 { 0 } else { flags })
}

fn sigaltstack(new: u64, old: u64, stack: u64) -> Result<i64, i64> {
    // SAFETY: The dispatcher exclusively owns the active thread's signal state.
    let current = unsafe { SIGNALS.stack }.status(stack);
    let next = if new == 0 {
        None
    } else {
        let input = user_buffer(new, size_of::<SignalStack>(), false).ok_or(-errno::EFAULT)?;
        // SAFETY: The complete userspace record is readable.
        let mut input = unsafe { input.cast::<SignalStack>().read_unaligned() };
        if current.flags & SS_ONSTACK != 0 {
            return Err(-errno::EPERM);
        }
        let flags = input.flags & !SS_AUTODISARM;
        match flags {
            SS_DISABLE => input = SignalStack::DISABLED,
            0 | SS_ONSTACK => {
                if input.size < MIN_SIGNAL_STACK {
                    return Err(-errno::ENOMEM);
                }
                input.flags &= SS_AUTODISARM;
                input.padding = 0;
            }
            _ => return Err(-errno::EINVAL),
        }
        Some(input)
    };
    if old != 0 {
        let output = user_buffer(old, size_of::<SignalStack>(), true).ok_or(-errno::EFAULT)?;
        // SAFETY: The complete userspace record is writable.
        unsafe { output.cast::<SignalStack>().write_unaligned(current) };
    }
    if let Some(next) = next {
        // SAFETY: The dispatcher owns the active thread's signal configuration.
        unsafe { SIGNALS.stack = next };
    }
    Ok(0)
}

fn sigaction(args: &[u64; 6]) -> i64 {
    let [signal, new, old, mask_size, ..] = *args;
    if mask_size != 8 || !(1..=64).contains(&signal) {
        return -errno::EINVAL;
    }
    if matches!(signal, 9 | 19) {
        return -errno::EINVAL;
    }
    let disposition = match (signal, mask_size) {
        (13, 8) => addr_of_mut!(SIGPIPE_ACTION),
        // SAFETY: Only the syscall dispatcher accesses this task-owned action.
        (14, 8) => unsafe { addr_of_mut!(SIGNALS.alarm_action) },
        // SAFETY: Only the syscall dispatcher accesses this task-owned action.
        (17, 8) => unsafe { addr_of_mut!(SIGNALS.child_action) },
        (1 | 2 | 6 | 10 | 12 | 15 | 34, 8) => {
            let index = control_index(u8::try_from(signal).unwrap()).unwrap();
            // SAFETY: The bounded index identifies an action owned by this dispatcher.
            unsafe {
                addr_of_mut!(SIGNALS.control_actions)
                    .cast::<[u64; 4]>()
                    .add(index)
            }
        }
        // Every other signal keeps its disposition in the process table. Fault signals
        // and the signals the kernel raises have a delivery path (contract K2).
        _ => {
            // SAFETY: `signal` is in 1..=64 and the table holds 65 entries, so the index is in
            // bounds; only the active process's dispatcher reaches this table.
            unsafe {
                addr_of_mut!(HANDLERS)
                    .cast::<[u64; 4]>()
                    .add(usize::try_from(signal).unwrap_or(0))
            }
        }
    };
    let mut next = None;
    if new != 0 {
        let Some(input) = user_buffer(new, 32, false) else {
            return -errno::EFAULT;
        };
        // SAFETY: The user range holds a complete Linux x86-64 sigaction.
        let action = unsafe { input.cast::<[u64; 4]>().read_unaligned() };
        if matches!(signal, 1 | 2 | 14 | 15 | 17 | 34)
            && action[0] > 1
            && (action[1] & 0x0400_0000 == 0 || action[2] == 0)
        {
            return -errno::EOPNOTSUPP;
        }
        if signal == 13 && action[0] > 1 {
            return -errno::EOPNOTSUPP;
        }
        next = Some(action);
    }
    if old != 0 {
        let Some(output) = user_buffer(old, 32, true) else {
            return -errno::EFAULT;
        };
        // SAFETY: The checked output is writable and task state is single-CPU.
        unsafe {
            output
                .cast::<[u64; 4]>()
                .write_unaligned(disposition.read());
        };
    }
    if let Some(action) = next {
        // SAFETY: Only the active task's signal state is installed.
        unsafe {
            disposition.write(action);
            if let Some(index) = u8::try_from(signal).ok().and_then(control_index) {
                for task in &mut *addr_of_mut!(RUNNABLE) {
                    if task.context.id.tgid == ACTIVE.tgid {
                        task.context.signals.control_actions[index] = action;
                    }
                }
            }
            if signal == u64::from(SIGALRM) {
                for task in &mut *addr_of_mut!(RUNNABLE) {
                    if task.context.id.tgid == ACTIVE.tgid {
                        task.context.signals.alarm_action = action;
                    }
                }
            }
            if signal == u64::from(SIGCHLD) {
                if action[0] <= 1 {
                    SIGNALS.child_exit = None;
                }
                for task in &mut *addr_of_mut!(RUNNABLE) {
                    if task.context.id.tgid == ACTIVE.tgid {
                        task.context.signals.child_action = action;
                        if action[0] <= 1 {
                            task.context.signals.child_exit = None;
                        }
                    }
                }
            }
        }
    }
    0
}

/// Monotonic time for the interval timer, in nanoseconds (contract K29).
fn itimer_now() -> Result<u64, i64> {
    u64::try_from(monotonic_ns()?).map_err(|_| -errno::EOVERFLOW)
}

/// Accepts `ITIMER_REAL` only. `ITIMER_VIRTUAL` and `ITIMER_PROF` are not implemented, so they are
/// refused with EINVAL, which the gap log names (contract K29).
fn real_timer(which: u64) -> Result<(), i64> {
    match usize::try_from(which) {
        Ok(kernel_core::abi::itimer::ITIMER_REAL) => Ok(()),
        _ => Err(-errno::EINVAL),
    }
}

/// Returns the process's `ITIMER_REAL`, or `RealItimer::DISARMED` when none is armed.
fn process_itimer(tgid: i32) -> RealItimer {
    // SAFETY: Only the synchronous syscall dispatcher accesses `PROCESS_ITIMERS`.
    unsafe {
        (*core::ptr::addr_of!(PROCESS_ITIMERS))
            .iter()
            .flatten()
            .find_map(|&(id, timer)| (id == tgid).then_some(timer))
            .unwrap_or(RealItimer::DISARMED)
    }
}

/// Removes any `ITIMER_REAL` slot owned by `tgid`.
fn clear_process_itimer(tgid: i32) {
    // SAFETY: Only the synchronous syscall dispatcher mutates `PROCESS_ITIMERS`.
    unsafe {
        for slot in &mut *addr_of_mut!(PROCESS_ITIMERS) {
            if matches!(*slot, Some((id, _)) if id == tgid) {
                *slot = None;
                return;
            }
        }
    }
}

/// Stores `timer` for `tgid` without heap allocation, freeing the slot when disarmed.
fn store_process_itimer(tgid: i32, timer: RealItimer) {
    if timer == RealItimer::DISARMED {
        clear_process_itimer(tgid);
        return;
    }
    // SAFETY: Only the synchronous syscall dispatcher mutates `PROCESS_ITIMERS`.
    unsafe {
        let timers = &mut *addr_of_mut!(PROCESS_ITIMERS);
        for slot in timers.iter_mut() {
            if matches!(*slot, Some((id, _)) if id == tgid) {
                *slot = Some((tgid, timer));
                return;
            }
        }
        if let Some(empty) = timers.iter_mut().find(|slot| slot.is_none()) {
            *empty = Some((tgid, timer));
        }
    }
}

/// The process's timer at `now`, copied out of the process timer table.
fn itimer_get(now: u64) -> ITimerVal {
    // SAFETY: The dispatcher owns the active identity.
    let tgid = unsafe { ACTIVE.tgid };
    process_itimer(tgid).get(now)
}

/// `getitimer(which, current)` (36, contract K29).
fn getitimer_call(which: u64, current: u64) -> Result<i64, i64> {
    real_timer(which)?;
    let value = itimer_get(itimer_now()?);
    write_itimerval(current, value)?;
    Ok(0)
}

/// `setitimer(which, new, old)` (38, contract K29). A null `new` is an all-zero value, which
/// disarms, as Linux accepts it. `new` is read before `which` is checked, as Linux does, and `old`
/// is written after the timer is set.
fn setitimer_call(which: u64, new: u64, old: u64) -> Result<i64, i64> {
    let value = if new == 0 {
        ITimerVal::default()
    } else {
        read_itimerval(new)?
    };
    real_timer(which)?;
    let now = itimer_now()?;
    // SAFETY: The dispatcher owns the active identity.
    let tgid = unsafe { ACTIVE.tgid };
    let mut timer = process_itimer(tgid);
    let previous = timer.set(now, value)?;
    store_process_itimer(tgid, timer);
    if old != 0 {
        write_itimerval(old, previous)?;
    }
    Ok(0)
}

/// `alarm(seconds)` (37, contract K29): arms `ITIMER_REAL` for `seconds`, or disarms it for zero,
/// and returns the whole seconds left before, rounded up.
fn alarm_call(seconds: u32) -> Result<i64, i64> {
    let now = itimer_now()?;
    // SAFETY: The dispatcher owns the active identity.
    let tgid = unsafe { ACTIVE.tgid };
    let mut timer = process_itimer(tgid);
    let previous = timer.alarm(now, seconds);
    store_process_itimer(tgid, timer);
    i64::try_from(previous).map_err(|_| -errno::EOVERFLOW)
}

/// Reads a user `struct itimerval` (32 bytes). An unreadable address is EFAULT.
fn read_itimerval(address: u64) -> Result<ITimerVal, i64> {
    let input = user_buffer(address, size_of::<ITimerVal>(), false).ok_or(-errno::EFAULT)?;
    // SAFETY: user_buffer checked that the 32 bytes at `address` are user memory, and the read is
    // unaligned, so the buffer needs no alignment.
    Ok(unsafe { input.cast::<ITimerVal>().read_unaligned() })
}

/// Writes a user `struct itimerval` (32 bytes). An unwritable address is EFAULT.
fn write_itimerval(address: u64, value: ITimerVal) -> Result<(), i64> {
    let output = user_buffer(address, size_of::<ITimerVal>(), true).ok_or(-errno::EFAULT)?;
    // SAFETY: user_buffer checked that the 32 bytes at `address` are writable user memory, and the
    // write is unaligned, so the buffer needs no alignment.
    unsafe { output.cast::<ITimerVal>().write_unaligned(value) };
    Ok(())
}

/// Records that the real-time alarm was taken: its signal was delivered or discarded (K29). A
/// periodic timer moves to the first point on its grid after now. If the clock cannot be read the
/// timer is disarmed, rather than left due, so a signal is never taken again and again.
fn take_alarm() {
    // SAFETY: The dispatcher owns the active identity.
    let tgid = unsafe { ACTIVE.tgid };
    match itimer_now() {
        Ok(now) => {
            let mut timer = process_itimer(tgid);
            timer.expire(now);
            store_process_itimer(tgid, timer);
        }
        Err(_) => store_process_itimer(tgid, RealItimer::DISARMED),
    }
}

/// Whether SIGALRM is ignored for the active task (`SIG_IGN`, or `SIG_DFL` in PID 1).
fn alarm_ignored() -> bool {
    // SAFETY: The dispatcher owns the active task's identity and signal configuration.
    let (is_init, handler) = unsafe { (ACTIVE.tgid == 1, SIGNALS.alarm_action[0]) };
    handler == 1 || (is_init && handler == 0)
}

/// Consumes one pending `signal` from the active thread and returns its `siginfo_t` words.
fn take_pending_signal_info(signal: u8) -> [u32; 7] {
    // SAFETY: Only the synchronous dispatcher consumes pending signals for the active thread.
    unsafe {
        if signal == SIGCHLD {
            let notice = SIGNALS.child_exit;
            SIGNALS.child_exit = None;
            signal_info(signal, notice, None)
        } else if signal == SIGALRM {
            take_alarm();
            signal_info(signal, None, None)
        } else {
            ACTIVE.pending_control &= !control_mask(signal);
            let sender = if let Some(index) = control_index(signal) {
                let recorded = ACTIVE.control_senders[index];
                ACTIVE.control_senders[index] = (0, 0, 0);
                (recorded.0 != 0).then_some(recorded)
            } else if signal == super::signal::SIGSEGV {
                let recorded = ACTIVE.segv_sender;
                ACTIVE.segv_sender = (0, 0, 0);
                (recorded.0 != 0).then_some(recorded)
            } else {
                None
            };
            signal_info(signal, None, sender)
        }
    }
}

/// Whether SIGALRM is pending for a thread that can take it: its disposition is not blocked and
/// the process timer is due. When the active process ignores SIGALRM (`SIG_IGN`, or `SIG_DFL` in
/// PID 1), an expired timer is consumed (advancing a periodic grid) and returns `false` so waits
/// are not spuriously interrupted with `EINTR`.
fn alarm_due() -> bool {
    // SAFETY: The active process timer, identity and mask are owned by the syscall dispatcher.
    let (timer, mask) = unsafe { (process_itimer(ACTIVE.tgid), SIGNAL_MASK) };
    if mask & ALARM_MASK != 0 || !itimer_now().is_ok_and(|now| timer.is_due(now)) {
        return false;
    }
    if alarm_ignored() {
        take_alarm();
        return false;
    }
    true
}

fn child_signal_due() -> bool {
    // SAFETY: The dispatcher exclusively owns the notification state.
    let (pending, action, mask) =
        unsafe { (SIGNALS.child_exit, SIGNALS.child_action, SIGNAL_MASK) };
    pending.is_some() && action[0] > 1 && mask & CHILD_MASK == 0
}

fn signal_info(
    signal: u8,
    notice: Option<ChildNotification>,
    sender: Option<(i32, u32, i32)>,
) -> [u32; 7] {
    let mut info = [0_u32; 7];
    info[0] = u32::from(signal);
    if let Some(child) = notice {
        let terminated = child.status & 0x7f;
        let (code, status) = if terminated == 0 {
            (1, child.status >> 8)
        } else {
            (2, terminated)
        };
        info[2] = code;
        info[4] = child.pid.cast_unsigned();
        info[5] = child.uid;
        info[6] = status.cast_unsigned();
    } else if let Some((pid, uid, si_code)) = sender {
        info[2] = si_code.cast_unsigned();
        info[4] = pid.cast_unsigned();
        info[5] = uid;
    } else {
        info[2] = sigmask::SI_KERNEL.cast_unsigned();
    }
    info
}

/// The process name for the failure record: `comm`, NUL-padded, for the active thread.
fn comm_of(path: &[u8]) -> [u8; 16] {
    let name = kernel_core::gap_log::comm_from_path(path);
    let mut comm = [0_u8; 16];
    let length = name.len().min(15);
    comm[..length].copy_from_slice(&name.as_bytes()[..length]);
    comm
}

/// The active thread's `comm`.
pub(super) fn current_command() -> [u8; 16] {
    // SAFETY: The dispatcher and the exception entry run on the one CPU that owns the active identity.
    unsafe { ACTIVE.comm }
}

/// The disposition of `signal` in this process.
pub(super) fn handler_action(signal: u8) -> [u64; 4] {
    // SAFETY: The handler table belongs to the active process, and signal is below 65.
    unsafe { HANDLERS[usize::from(signal)] }
}

/// Returns `signal` to its default disposition (`SA_RESETHAND`).
pub(super) fn reset_handler(signal: u8) {
    // SAFETY: The handler table belongs to the active process, and signal is below 65.
    unsafe { HANDLERS[usize::from(signal)] = [0; 4] };
}

/// Whether `signal` is blocked for the active thread.
pub(super) fn signal_blocked(signal: u8) -> bool {
    // SAFETY: The signal mask belongs to the active thread.
    unsafe { SIGNAL_MASK & (1 << (u32::from(signal) - 1)) != 0 }
}

/// The signal mask of the active thread.
pub(super) fn signal_mask() -> u64 {
    // SAFETY: The signal mask belongs to the active thread.
    unsafe { SIGNAL_MASK }
}

/// Sets the signal mask of the active thread. `SIGKILL` and `SIGSTOP` are never blocked.
pub(super) fn set_signal_mask(mask: u64) {
    // SAFETY: The signal mask belongs to the active thread.
    unsafe { SIGNAL_MASK = sigmask::sanitize(mask) };
}

/// The mask a signal frame records for `rt_sigreturn` to restore: the mask that `rt_sigsuspend`
/// replaced while its wait is in progress, and the current mask otherwise (contract K18).
pub(super) fn frame_mask() -> u64 {
    // SAFETY: The signal state belongs to the active thread.
    unsafe { sigmask::restore_mask(SIGNALS.suspended_mask, SIGNAL_MASK) }
}

/// Ends the `rt_sigsuspend` wait once a handler frame has recorded the mask to restore.
pub(super) fn end_suspension() {
    // SAFETY: The signal state belongs to the active thread.
    unsafe { SIGNALS.suspended_mask = None };
}

/// The alternate signal stack of the active thread.
pub(super) fn signal_stack() -> SignalStack {
    // SAFETY: The signal state belongs to the active thread.
    unsafe { SIGNALS.stack }
}

/// Restores the alternate signal stack from a signal frame (`rt_sigreturn`).
pub(super) fn restore_signal_stack(base: u64, flags: i32, size: u64) {
    // SAFETY: The signal state belongs to the active thread.
    unsafe {
        SIGNALS.stack = SignalStack {
            base,
            flags: flags.cast_unsigned(),
            padding: 0,
            size,
        };
    }
}

/// Records that a handler has been entered. The alternate stack disarms when the handler
/// asked for it (`SS_AUTODISARM`).
pub(super) fn enter_handler_state(disarm_stack: bool) {
    // SAFETY: The signal state belongs to the active thread.
    unsafe {
        if disarm_stack {
            SIGNALS.stack = SignalStack::DISABLED;
        }
    }
}

/// Ends the whole process by `signal` (the default action of a fault). The return value is the
/// result of the next runnable task, as for `exit`.
pub(super) fn end_faulted(frame: &mut SyscallFrame, signal: u8) -> i64 {
    finish_task(frame, i32::from(signal), true, u64::from(signal))
}

fn deliver_signal(frame: &mut SyscallFrame, result: i64, signal: u8) -> Result<(), i32> {
    // SAFETY: Signal state belongs to the active task, and the caller found a pending signal.
    let (action, info_words) = unsafe {
        let action = if signal == SIGCHLD {
            SIGNALS.child_action
        } else if signal == SIGALRM {
            SIGNALS.alarm_action
        } else {
            delivered_action(signal)
        };
        (action, take_pending_signal_info(signal))
    };
    let [handler, flags, _, _] = action;
    if handler <= 1 {
        return if sigmask::default_terminates(current_pid() == 1, signal, handler) {
            Err(i32::from(signal))
        } else {
            Ok(())
        };
    }
    let info = super::signal::siginfo_from_words(info_words);
    super::signal::enter_handler(
        frame,
        signal,
        action,
        info,
        result,
        super::signal::Trap::NONE,
    )
    .map_err(|()| i32::from(super::signal::SIGSEGV))?;
    // SAFETY: The dispatcher owns the active thread's signal configuration.
    unsafe {
        if flags & super::signal::SA_RESETHAND != 0 {
            if signal == SIGCHLD {
                SIGNALS.child_action = [0; 4];
            } else if signal == SIGALRM {
                SIGNALS.alarm_action = [0; 4];
                for task in &mut *addr_of_mut!(RUNNABLE) {
                    if task.context.id.tgid == ACTIVE.tgid {
                        task.context.signals.alarm_action = [0; 4];
                    }
                }
            } else if let Some(index) = control_index(signal) {
                SIGNALS.control_actions[index] = [0; 4];
                for task in &mut *addr_of_mut!(RUNNABLE) {
                    if task.context.id.tgid == ACTIVE.tgid {
                        task.context.signals.control_actions[index] = [0; 4];
                    }
                }
            } else {
                reset_handler(signal);
            }
        }
    }
    Ok(())
}

fn sigprocmask(args: &[u64; 6]) -> i64 {
    let [how, new, old, mask_size, ..] = *args;
    if mask_size != 8 {
        return -errno::EINVAL;
    }
    let next = if new == 0 {
        None
    } else {
        let Some(input) = user_buffer(new, 8, false) else {
            return -errno::EFAULT;
        };
        // SAFETY: The input holds one complete Linux signal mask.
        Some(unsafe { input.cast::<u64>().read_unaligned() })
    };
    let previous = if old == 0 {
        None
    } else {
        let Some(output) = user_buffer(old, 8, true) else {
            return -errno::EFAULT;
        };
        Some(output)
    };
    // SAFETY: All userspace pointers were checked. This CPU owns signal state.
    unsafe {
        let current = SIGNAL_MASK;
        if let Some(next) = next {
            SIGNAL_MASK = match sigmask::apply_how(pid_arg(how), current, next) {
                Ok(mask) => mask,
                Err(error) => return error,
            };
        }
        if let Some(output) = previous {
            output.cast::<u64>().write_unaligned(current);
        }
    }
    0
}

/// `pause` on x86-64 (issue #587).
const PAUSE: i64 = 34;

/// `rt_sigsuspend` on x86-64 (contract K18).
const RT_SIGSUSPEND: i64 = 130;

/// Drops any pending control/SIGSEGV signals that are currently unblocked and ignored so they
/// never interrupt a blocking wait or appear in `rt_sigpending` (#478).
fn discard_ignored_unblocked() {
    // SAFETY: The dispatcher owns the active thread's pending signals, mask and dispositions.
    unsafe {
        let is_init = ACTIVE.tgid == 1;
        let mut ignored = 0;
        for signal in kill_signals() {
            let handler = delivered_action(signal)[0];
            if handler == 1 || (is_init && handler == 0) {
                ignored |= control_mask(signal);
            }
        }
        let dropped = sigmask::discardable(ACTIVE.pending_control, SIGNAL_MASK, ignored);
        ACTIVE.pending_control &= !dropped;
        for (index, &signal) in CONTROL_SIGNALS.iter().enumerate() {
            if dropped & control_mask(signal) != 0 {
                ACTIVE.control_senders[index] = (0, 0, 0);
            }
        }
        if dropped & control_mask(super::signal::SIGSEGV) != 0 {
            ACTIVE.segv_sender = (0, 0, 0);
        }
    }
}

/// Whether the active thread has a deliverable signal that should wake a blocking syscall.
/// Pending signals that are ignored and unblocked are discarded first so they never cause `EINTR`.
fn has_deliverable_signal() -> bool {
    discard_ignored_unblocked();
    pending_control_signal().is_some() || alarm_due() || child_signal_due()
}

/// `rt_sigpending` (127, issue #478): writes the thread's pending-and-blocked signal mask.
fn rt_sigpending(set_address: u64, size: u64) -> Result<i64, i64> {
    if size != 8 {
        return Err(-errno::EINVAL);
    }
    let output = user_buffer(set_address, 8, true).ok_or(-errno::EFAULT)?;
    discard_ignored_unblocked();
    // SAFETY: `SIGNAL_MASK` belongs to the active thread; `output` was validated for 8 bytes.
    let pending = pending_signals(unsafe { SIGNAL_MASK });
    unsafe { output.cast::<u64>().write_unaligned(pending) };
    Ok(0)
}

/// `rt_sigtimedwait` (128, issue #478): waits for one of the signals in `uthese` (typically
/// blocked), consumes it, optionally writes its `siginfo_t` to `uinfo`, and returns the signal
/// number. Returns `EAGAIN` on timeout expiration and `EINTR` if an unblocked non-watched signal
/// interrupts the wait.
fn rt_sigtimedwait(frame: &mut SyscallFrame) -> Result<i64, i64> {
    let result = rt_sigtimedwait_inner(frame);
    // Preserve `WAIT_DEADLINE` only when yielding for a syscall restart; clear it on every
    // terminal return or error so a subsequent wait cannot inherit a stale deadline.
    // SAFETY: The dispatcher owns `READINESS_RESTART` and `WAIT_DEADLINE`.
    unsafe {
        if !READINESS_RESTART {
            WAIT_DEADLINE = None;
        }
    }
    result
}

fn rt_sigtimedwait_inner(frame: &mut SyscallFrame) -> Result<i64, i64> {
    let [uthese, uinfo, uts, sigsetsize, ..] = frame.args;
    if sigsetsize != 8 {
        return Err(-errno::EINVAL);
    }
    let set_in = user_buffer(uthese, 8, false).ok_or(-errno::EFAULT)?;
    // SAFETY: `set_in` was validated for 8 readable bytes.
    let watched = sigmask::sanitize(unsafe { set_in.cast::<u64>().read_unaligned() });
    let info_out = if uinfo == 0 {
        None
    } else {
        Some(
            user_buffer(
                uinfo,
                size_of::<kernel_core::sigframe::x86_64::SigInfo>(),
                true,
            )
            .ok_or(-errno::EFAULT)?,
        )
    };
    // Validate the timeout upfront (matching Linux) and reuse any deadline saved across restarts.
    // SAFETY: The dispatcher owns `WAIT_DEADLINE` for the active thread.
    let saved_deadline = unsafe { WAIT_DEADLINE };
    let (has_timeout, immediate_poll, deadline) = if uts == 0 {
        (false, false, None)
    } else if let Some(deadline) = saved_deadline {
        (true, false, Some(deadline))
    } else {
        let ts_in = user_buffer(uts, size_of::<[i64; 2]>(), false).ok_or(-errno::EFAULT)?;
        // SAFETY: `ts_in` was validated for two `i64` fields.
        let [seconds, nanos] = unsafe { ts_in.cast::<[i64; 2]>().read_unaligned() };
        let duration = sigmask::validate_sigtimedwait_timeout(seconds, nanos)?;
        if duration == 0 {
            (true, true, None)
        } else {
            let now = monotonic_ns()?;
            let dl = now.saturating_add(duration);
            // SAFETY: The dispatcher owns `WAIT_DEADLINE`.
            unsafe { WAIT_DEADLINE = Some(dl) };
            (true, false, Some(dl))
        }
    };
    loop {
        discard_ignored_unblocked();
        if let Some(signal) = sigmask::next_matching_signal(pending_signals(u64::MAX), watched) {
            let info = super::signal::siginfo_from_words(take_pending_signal_info(signal));
            // SAFETY: `info_out` was validated above.
            if let Some(output) = info_out {
                unsafe {
                    output
                        .cast::<kernel_core::sigframe::x86_64::SigInfo>()
                        .write_unaligned(info);
                }
            }
            return Ok(i64::from(signal));
        }
        if has_timeout
            && (immediate_poll
                || deadline.is_some_and(|dl| monotonic_ns().is_ok_and(|now| now >= dl)))
        {
            return Err(-errno::EAGAIN);
        }
        if has_deliverable_signal() {
            return Err(-errno::EINTR);
        }
        // SAFETY: Only the dispatcher reads and schedules tasks.
        unsafe {
            if (*addr_of_mut!(VFORK_PARENT)).is_none() && !(*addr_of_mut!(RUNNABLE)).is_empty() {
                READINESS_RESTART = true;
                frame.instruction -= 2;
                return Ok(schedule(frame, 128));
            }
        }
        core::hint::spin_loop();
    }
}

/// Suspends the active thread until `has_deliverable_signal` finds a deliverable signal, yielding
/// to runnable tasks by restarting `syscall_number`.
fn suspend_wait(frame: &mut SyscallFrame, syscall_number: i64) -> Result<i64, i64> {
    loop {
        if has_deliverable_signal() {
            return Err(-errno::EINTR);
        }
        // SAFETY: Only the dispatcher reads and changes the run queue and the vfork state.
        unsafe {
            if (*addr_of_mut!(VFORK_PARENT)).is_none() && !(*addr_of_mut!(RUNNABLE)).is_empty() {
                READINESS_RESTART = true;
                frame.instruction -= 2;
                return Ok(schedule(frame, syscall_number));
            }
        }
        core::hint::spin_loop();
    }
}

/// `pause` (34, issue #587). Waits with the caller's existing signal mask until a signal is
/// delivered that either runs a handler (returning `EINTR` afterwards) or terminates the process.
fn pause_task(frame: &mut SyscallFrame) -> Result<i64, i64> {
    suspend_wait(frame, PAUSE)
}

/// `rt_sigsuspend` (contract K18). The thread runs with the set at `args[0]` as its mask and
/// waits until `suspend_wake` finds a signal for it. The wait ends in one of two ways. A
/// handler is entered: its frame records the mask from before the call, so `rt_sigreturn`
/// restores it, and the call returns `EINTR`. Or the signal's default action ends the process.
/// A thread that waits gives up the processor like a readiness wait does: it restarts this
/// call when it is scheduled again, and the mask it installed is kept across the restart.
fn sigsuspend(frame: &mut SyscallFrame) -> Result<i64, i64> {
    let [address, size, ..] = frame.args;
    if size != 8 {
        return Err(-errno::EINVAL);
    }
    // SAFETY: The signal state belongs to the active thread. The `Option` is copied out, so no
    // reference to the static is made.
    let waiting = unsafe { SIGNALS.suspended_mask }.is_some();
    if !waiting {
        // Read once, on the first entry. A restart keeps the mask that this entry installed.
        let input = user_buffer(address, 8, false).ok_or(-errno::EFAULT)?;
        // SAFETY: The checked range holds one complete signal set.
        let next = unsafe { input.cast::<u64>().read_unaligned() };
        // SAFETY: The signal state and the mask belong to the active thread.
        unsafe {
            SIGNALS.suspended_mask = Some(SIGNAL_MASK);
            SIGNAL_MASK = sigmask::sanitize(next);
        }
    }
    suspend_wait(frame, RT_SIGSUSPEND)
}

#[repr(C)]
struct PollFd {
    fd: i32,
    events: i16,
    revents: i16,
}

fn monotonic_ns() -> Result<i128, i64> {
    super::clock::time_ns(clock_id::CLOCK_MONOTONIC)
}

#[expect(
    clippy::cast_ptr_alignment,
    reason = "The Linux poll array uses unaligned reads and writes"
)]
fn poll_task(frame: &mut SyscallFrame, number: u64) -> Result<i64, i64> {
    let [address, count, timeout, signal_mask, ..] = frame.args;
    if number == 271 && signal_mask != 0 {
        return Err(-errno::EOPNOTSUPP);
    }
    let duration = readiness_timeout(number, timeout)?;
    let count = usize::try_from(count).map_err(|_| -errno::EINVAL)?;
    if count > 128 {
        return Err(-errno::EINVAL);
    }
    let fds = if count == 0 {
        core::ptr::null_mut()
    } else {
        user_buffer(address, count * size_of::<PollFd>(), true).ok_or(-errno::EFAULT)?
    };
    loop {
        let mut ready = 0;
        for index in 0..count {
            // SAFETY: The complete array is checked and remains in the active image.
            unsafe {
                let slot = fds.add(index * size_of::<PollFd>()).cast::<PollFd>();
                let mut fd = slot.read_unaligned();
                fd.revents = u64::try_from(fd.fd)
                    .map_or(0, |fd_number| super::fs::poll(fd_number, fd.events));
                ready += i64::from(fd.revents != 0);
                slot.write_unaligned(fd);
            }
        }
        if let Some(result) = readiness_wait(
            frame,
            i64::try_from(number).unwrap_or(7),
            duration,
            ready,
            || 0,
        )? {
            // A client that repeatedly polls with no timeout must let the
            // processes that can produce its events run.
            return Ok(if ready == 0 && duration == Some(0) {
                schedule(frame, result)
            } else {
                result
            });
        }
        core::hint::spin_loop();
    }
}

fn readiness_wait(
    frame: &mut SyscallFrame,
    number: i64,
    duration: Option<i128>,
    ready: i64,
    expired: impl FnOnce() -> i64,
) -> Result<Option<i64>, i64> {
    // SAFETY: Deadline and queue belong to the active syscall dispatcher.
    unsafe {
        if ready != 0 || duration == Some(0) {
            WAIT_DEADLINE = None;
            return Ok(Some(ready));
        }
        if has_deliverable_signal() {
            WAIT_DEADLINE = None;
            return Err(-errno::EINTR);
        }
        if let Some(duration) = duration {
            let now = monotonic_ns()?;
            let deadline = (*addr_of_mut!(WAIT_DEADLINE)).get_or_insert(now + duration);
            if now >= *deadline {
                WAIT_DEADLINE = None;
                return Ok(Some(expired()));
            }
        }
        if (*addr_of_mut!(VFORK_PARENT)).is_none() && !(*addr_of_mut!(RUNNABLE)).is_empty() {
            READINESS_RESTART = true;
            frame.instruction -= 2;
            return Ok(Some(schedule(frame, number)));
        }
    }
    Ok(None)
}

fn epoll_control(args: &[u64; 6]) -> Result<i64, i64> {
    let [epfd, op, fd, address, ..] = *args;
    let [events, data] = if op == kernel_core::abi::epoll::EPOLL_CTL_DEL {
        [0, 0]
    } else {
        let input = user_buffer(address, 12, false).ok_or(-errno::EFAULT)?;
        // SAFETY: Linux x86 epoll_event is packed into twelve readable bytes.
        let bytes = unsafe { input.cast::<[u8; 12]>().read() };
        [
            u64::from(u32::from_le_bytes(
                bytes[..4].try_into().unwrap_or_default(),
            )),
            u64::from_le_bytes(bytes[4..].try_into().unwrap_or_default()),
        ]
    };
    Ok(super::fs::epoll_ctl(
        epfd,
        op,
        fd,
        u32::try_from(events).unwrap_or(0),
        data,
    ))
}

fn readiness_timeout(number: u64, value: u64) -> Result<Option<i128>, i64> {
    if !matches!(number, 271 | 441) {
        let millis = pid_arg(value);
        return Ok((millis >= 0).then(|| i128::from(millis) * 1_000_000));
    }
    if value == 0 {
        return Ok(None);
    }
    let input = user_buffer(value, 16, false).ok_or(-errno::EFAULT)?;
    // SAFETY: The user pointer covers both Linux timespec fields.
    let [seconds, nanos] = unsafe { input.cast::<[i64; 2]>().read_unaligned() };
    if seconds < 0 || !(0..1_000_000_000).contains(&nanos) {
        return Err(-errno::EINVAL);
    }
    Ok(Some(
        i128::from(seconds) * 1_000_000_000 + i128::from(nanos),
    ))
}

fn epoll_wait_task(number: u64, frame: &mut SyscallFrame) -> Result<i64, i64> {
    let [fd, address, count, timeout, signal_mask, signal_size] = frame.args;
    let count = usize::try_from(pid_arg(count)).map_err(|_| -errno::EINVAL)?;
    if count == 0 {
        return Err(-errno::EINVAL);
    }
    let length = count.min(128) * 12;
    let buffer = user_buffer(address, length, true).ok_or(-errno::EFAULT)?;
    let duration = readiness_timeout(number, timeout)?;
    // epoll_pwait (281) waits with the set at `signal_mask` (contract K21). The first entry
    // installs it and keeps the caller's mask in `suspended_mask`, as rt_sigsuspend does, so a
    // restarted call keeps that mask. epoll_wait (232) has no mask argument.
    // SAFETY: The signal state belongs to the active thread.
    if number == 281 && signal_mask != 0 && unsafe { SIGNALS.suspended_mask }.is_none() {
        if signal_size != 8 {
            return Err(-errno::EINVAL);
        }
        let input = user_buffer(signal_mask, 8, false).ok_or(-errno::EFAULT)?;
        // SAFETY: The checked range holds one complete signal set.
        let next = unsafe { input.cast::<u64>().read_unaligned() };
        // SAFETY: The signal state and the mask belong to the active thread.
        unsafe {
            SIGNALS.suspended_mask = Some(SIGNAL_MASK);
            SIGNAL_MASK = sigmask::sanitize(next);
        }
    }
    loop {
        // SAFETY: The event output stays valid in the active image until the
        // readiness check yields or completes, and is not retained across a switch.
        let output = unsafe { core::slice::from_raw_parts_mut(buffer, length) };
        let ready = super::fs::epoll_wait(fd, output);
        if let Some(result) = readiness_wait(
            frame,
            i64::try_from(number).unwrap_or(232),
            duration,
            ready,
            || 0,
        )? {
            return Ok(result);
        }
        core::hint::spin_loop();
    }
}

struct IoVectors {
    ranges: Vec<(*mut u8, usize)>,
    length: usize,
}

fn io_vectors(address: u64, count: u64, writable: bool) -> Result<IoVectors, i64> {
    const IOV_MAX: u64 = 1024;
    if count > IOV_MAX {
        return Err(-errno::EINVAL);
    }
    let mut ranges = Vec::new();
    let mut length = 0_usize;
    if count != 0 {
        let count = usize::try_from(count).map_err(|_| -errno::EINVAL)?;
        let vector_bytes = size_of::<[u64; 2]>();
        let vectors = user_buffer(address, count * vector_bytes, false).ok_or(-errno::EFAULT)?;
        ranges
            .try_reserve_exact(count)
            .map_err(|_| -errno::ENOMEM)?;
        for index in 0..count {
            // SAFETY: Each entry lies inside the validated iovec table.
            let [base, size] = unsafe {
                vectors
                    .add(index * vector_bytes)
                    .cast::<[u64; 2]>()
                    .read_unaligned()
            };
            let size = usize::try_from(size).map_err(|_| -errno::EINVAL)?;
            if size != 0 {
                let data = user_buffer(base, size, writable).ok_or(-errno::EFAULT)?;
                length = length
                    .checked_add(size)
                    .filter(|size| *size <= USER_SIZE)
                    .ok_or(-errno::EINVAL)?;
                ranges.push((data, size));
            }
        }
    }
    Ok(IoVectors { ranges, length })
}

fn writev(fd: u64, address: u64, count: u64) -> Result<i64, i64> {
    let IoVectors { ranges, length } = io_vectors(address, count, false)?;
    let mut bytes = Vec::new();
    bytes
        .try_reserve_exact(length)
        .map_err(|_| -errno::ENOMEM)?;
    for (data, size) in ranges {
        // SAFETY: Each range was validated as readable for this dispatch.
        bytes.extend_from_slice(unsafe { core::slice::from_raw_parts(data, size) });
    }
    Ok(super::fs::write(fd, &bytes))
}

/// `pwritev2` (328, contract K19): `writev` at a byte offset, or at the file position when the
/// position is -1 (the position then advances). The argument rules are in `kernel_core::vectored`.
/// The high half of the position is ignored, as on Linux x86-64.
fn pwritev2(args: &[u64; 6]) -> Result<i64, i64> {
    use kernel_core::vectored::{WriteAt, pwritev2_request};
    let [fd, address, count, position, _position_high, flags] = *args;
    match pwritev2_request(position, flags)? {
        WriteAt::CurrentPosition => writev(fd, address, count),
        WriteAt::Offset(offset) => {
            let IoVectors { ranges, length } = io_vectors(address, count, false)?;
            let mut bytes = Vec::new();
            bytes
                .try_reserve_exact(length)
                .map_err(|_| -errno::ENOMEM)?;
            for (data, size) in ranges {
                // SAFETY: Each range was validated as readable for this dispatch.
                bytes.extend_from_slice(unsafe { core::slice::from_raw_parts(data, size) });
            }
            Ok(super::fs::pwrite(fd, &bytes, offset))
        }
    }
}

fn readv(fd: u64, address: u64, count: u64) -> Result<i64, i64> {
    let IoVectors { ranges, length } = io_vectors(address, count, true)?;
    let mut bytes = Vec::new();
    bytes
        .try_reserve_exact(length)
        .map_err(|_| -errno::ENOMEM)?;
    bytes.resize(length, 0);
    // Read once so a datagram or other record is consumed only once.
    let result = super::fs::read(fd, &mut bytes);
    if result > 0 {
        let received = usize::try_from(result).map_err(|_| -errno::EOVERFLOW)?;
        let mut start = 0;
        for (data, size) in ranges {
            let end = start + size.min(received - start);
            // SAFETY: The destination is a validated user range, distinct from the kernel buffer.
            unsafe {
                core::ptr::copy_nonoverlapping(bytes[start..end].as_ptr(), data, end - start);
            };
            start = end;
            if start == received {
                break;
            }
        }
    }
    Ok(result)
}

fn file_offset(offset: u64) -> Result<usize, i64> {
    let signed = i64::from_ne_bytes(offset.to_ne_bytes());
    usize::try_from(signed).map_err(|_| -errno::EINVAL)
}

fn read_task(number: i64, frame: &mut SyscallFrame) -> i64 {
    loop {
        let [fd, address, count, ..] = frame.args;
        let result = if number == 19 {
            readv(fd, address, count).unwrap_or_else(|error| error)
        } else {
            file_io(0, &frame.args)
        };
        if result != -errno::EAGAIN || !super::fs::blocking_reader(frame.args[0]) {
            return result;
        }
        if has_deliverable_signal() {
            return -errno::EINTR;
        }
        // SAFETY: Only this CPU can schedule x86 tasks.
        unsafe {
            if (*addr_of_mut!(VFORK_PARENT)).is_none() && !(*addr_of_mut!(RUNNABLE)).is_empty() {
                READINESS_RESTART = true;
                frame.instruction -= 2;
                return schedule(frame, number);
            }
        }
        core::hint::spin_loop();
    }
}

fn file_io(number: u64, args: &[u64; 6]) -> i64 {
    let [fd, address, length, ..] = *args;
    match number {
        0 => read_file(fd, address, length),
        1 => write_file(fd, address, length),
        77 => {
            file_offset(address).map_or_else(|error| error, |size| super::fs::ftruncate(fd, size))
        }
        _ => positioned_io(number, args).unwrap_or_else(|error| error),
    }
}

fn positioned_io(number: u64, args: &[u64; 6]) -> Result<i64, i64> {
    let [fd, address, length, offset, ..] = *args;
    let offset = file_offset(offset)?;
    let length = usize::try_from(length).map_err(|_| -errno::EINVAL)?;
    if length == 0 {
        return Ok(if number == 17 {
            super::fs::pread(fd, &mut [], offset)
        } else {
            super::fs::pwrite(fd, &[], offset)
        });
    }
    let reading = number == 17;
    let buffer = user_buffer(address, length, reading).ok_or(-errno::EFAULT)?;
    // SAFETY: The supplied range has the requested access and stays mapped
    // throughout the synchronous read or write.
    Ok(unsafe {
        if reading {
            super::fs::pread(fd, core::slice::from_raw_parts_mut(buffer, length), offset)
        } else {
            super::fs::pwrite(fd, core::slice::from_raw_parts(buffer, length), offset)
        }
    })
}

fn input_ioctl(fd: u64, request: u32, address: u64) -> Result<i64, i64> {
    let input = super::fs::input_device(fd)?;
    let code = request & 0xff;
    let len = ((request >> 16) & 0x3fff) as usize;
    if request >> 30 != 2 || !matches!(code, 1 | 2 | 6..=9 | 0x18..=0x1b | 0x20..=0x3f) {
        return Err(-errno::ENOTTY);
    }
    if (code == 1 && len != 4) || (code == 2 && len != 8) {
        return Err(-errno::EINVAL);
    }
    if len == 0 {
        return Ok(0);
    }
    let ptr = user_buffer(address, len, true).ok_or(-errno::EFAULT)?;
    // SAFETY: The kernel validated the writable userspace range above.
    let output = unsafe { core::slice::from_raw_parts_mut(ptr, len) };
    match code {
        1 => output.copy_from_slice(&0x0001_0001_u32.to_le_bytes()),
        2 => {
            for (slot, value) in output.as_chunks_mut::<2>().0.iter_mut().zip(input.id()) {
                slot.copy_from_slice(&value.to_le_bytes());
            }
        }
        6 | 7 => {
            let value = if code == 6 {
                input.name()
            } else {
                input.physical_path()
            };
            let copied = len.min(value.len());
            output[..copied].copy_from_slice(&value.as_bytes()[..copied]);
            if copied < len {
                output[copied] = 0;
            }
            return Ok(i64::try_from(len.min(value.len() + 1)).unwrap());
        }
        8 => return Err(-errno::ENOENT),
        9 => input.properties(output),
        0x18 => input.pressed(output),
        0x19..=0x1b => output.fill(0),
        _ => input.capabilities(u16::try_from(code - 0x20).unwrap(), output),
    }
    Ok(if code > 2 {
        i64::try_from(len).unwrap()
    } else {
        0
    })
}

fn virtual_console_ioctl(fd: u64, request: u32, arg: u64) -> Result<i64, i64> {
    super::fs::require_virtual_console(fd)?;
    match request {
        0x5603 => {
            let output = user_buffer(arg, 6, true).ok_or(-errno::EFAULT)?;
            // SAFETY: Linux vt_stat contains three consecutive u16 fields.
            unsafe { output.cast::<[u16; 3]>().write_unaligned([1, 0, 3]) };
        }
        0x5606 | 0x5607 if arg == 1 => {}
        0x5606 | 0x5607 => return Err(-errno::ENXIO),
        0x5602 | 0x560f => {
            let combined = request == 0x560f;
            let input =
                user_buffer(arg, if combined { 12 } else { 8 }, false).ok_or(-errno::EFAULT)?;
            // SAFETY: The validated buffer holds vt_mode or vt_setactivate.
            let (vt, mode) = unsafe {
                if combined {
                    (input.cast::<u32>().read_unaligned(), input.add(4).read())
                } else {
                    (1, input.read())
                }
            };
            if vt != 1 {
                return Err(-errno::ENXIO);
            }
            if mode != 0 {
                return Err(-errno::EINVAL);
            }
        }
        _ => return Err(-errno::ENOTTY),
    }
    Ok(0)
}

fn pty_foreground(fd: u64, address: u64, query: bool) -> Result<i64, i64> {
    let (session, _) = current_terminal_session();
    let buffer = user_buffer(address, 4, query).ok_or(-errno::EFAULT)?;
    if query {
        let group = super::fs::pty_foreground(fd, session, None)?;
        // SAFETY: The user range was checked for a writable process group ID.
        unsafe { buffer.cast::<u32>().write_unaligned(group) };
    } else {
        // SAFETY: The checked input contains a single process group ID.
        let group = unsafe { buffer.cast::<i32>().read_unaligned() };
        if group <= 0 {
            return Err(-errno::EINVAL);
        }
        // SAFETY: The synchronous dispatcher owns the current and queued identities.
        let owner = unsafe {
            if ACTIVE.group == group {
                Some(ACTIVE.session)
            } else {
                (*addr_of_mut!(RUNNABLE))
                    .iter()
                    .find(|task| task.context.id.group == group)
                    .map(|task| task.context.id.session)
            }
        }
        .ok_or(-errno::ESRCH)?;
        if owner != session {
            return Err(-errno::EPERM);
        }
        super::fs::pty_foreground(fd, session, Some(group.cast_unsigned()))?;
    }
    Ok(0)
}

fn pty_attributes(fd: u64, request: u32, address: u64) -> Result<i64, i64> {
    use kernel_core::abi::{Termios, WinSize};
    fn attributes<T: Copy>(value: &mut T, address: u64, query: bool) -> Result<i64, i64> {
        let buffer = user_buffer(address, size_of::<T>(), query).ok_or(-errno::EFAULT)?;
        // SAFETY: The user range contains the ABI value and is writable for queries.
        unsafe {
            if query {
                buffer.cast::<T>().write_unaligned(*value);
            } else {
                *value = buffer.cast::<T>().read_unaligned();
            }
        }
        Ok(0)
    }

    super::fs::pty_pair(fd, |pair| match request {
        0x5401..=0x5404 => attributes::<Termios>(&mut pair.termios, address, request == 0x5401),
        0x5413 | 0x5414 => attributes::<WinSize>(&mut pair.winsize, address, request == 0x5413),
        _ => Err(-errno::ENOTTY),
    })
}

fn ioctl(fd: u64, request: u64, address: u64) -> i64 {
    let [a, b, c, d, ..] = request.to_le_bytes();
    let request = u32::from_le_bytes([a, b, c, d]);
    if matches!(request, 0xc00c_642d | 0xc00c_642e) && super::fs::is_drm_card(fd) {
        return super::drm::prime_ioctl(fd, request, address).map_or_else(|error| error, |()| 0);
    }
    if request == 0x4008_6200 {
        return super::drm::dma_buf_sync(fd, address).map_or_else(|error| error, |()| 0);
    }
    if super::fs::is_drm_card(fd) {
        return super::fs::drm_card(fd, |card| super::drm::ioctl(card, request, address))
            .map_or_else(|error| error, |()| 0);
    }
    match request {
        0x4004_45a0 => {
            let Some(input) = user_buffer(address, 4, false) else {
                return -errno::EFAULT;
            };
            // SAFETY: The validated buffer holds the evdev clock ID.
            super::fs::input_clock(fd, unsafe { input.cast::<i32>().read_unaligned() })
        }
        _ if (request >> 8) & 0xff == 0x45 => {
            input_ioctl(fd, request, address).unwrap_or_else(|error| error)
        }
        0x4600 | 0x4602 => {
            framebuffer_ioctl(fd, request, address).map_or_else(|error| error, |()| 0)
        }
        super::fs::TIOCGPTN => {
            let Some(output) = user_buffer(address, 4, true) else {
                return -14;
            };
            match super::fs::pty_ioctl(fd, request, 0) {
                Ok(index) => {
                    // SAFETY: Four writable bytes were validated above.
                    unsafe { output.cast::<u32>().write_unaligned(index) };
                    0
                }
                Err(error) => error,
            }
        }
        super::fs::TIOCSPTLCK => {
            let Some(input) = user_buffer(address, 4, false) else {
                return -14;
            };
            // SAFETY: Four readable bytes were validated above.
            let value = unsafe { input.cast::<u32>().read_unaligned() };
            super::fs::pty_ioctl(fd, request, value).map_or_else(|error| error, |_| 0)
        }
        0x5401..=0x5404 | 0x5413 | 0x5414 => {
            pty_attributes(fd, request, address).unwrap_or_else(|error| error)
        }
        0x5441 => super::fs::open_pty_peer(fd, address).unwrap_or_else(|error| error),
        0x540f | 0x5410 => {
            pty_foreground(fd, address, request == 0x540f).unwrap_or_else(|error| error)
        }
        0x540e => claim_console(fd, address).unwrap_or_else(|error| error),
        0x4b3a | 0x4b45 => super::fs::console_ioctl(fd, request, address),
        0x5602 | 0x5603 | 0x5606 | 0x5607 | 0x560f => {
            virtual_console_ioctl(fd, request, address).unwrap_or_else(|error| error)
        }
        0x5421 => {
            let Some(input) = user_buffer(address, 4, false) else {
                return -14;
            };
            // SAFETY: The four-byte integer lies within validated user memory.
            let enabled = unsafe { input.cast::<i32>().read_unaligned() } != 0;
            super::fs::set_nonblocking(fd, enabled)
        }
        _ => -25,
    }
}

const UNIX_ADDRESS_BYTES: usize = 110;

fn inet_address(address: u64, len: u64) -> Result<super::net::Ipv4Endpoint, i64> {
    if len < 16 {
        return Err(-errno::EINVAL);
    }
    let ptr = user_buffer(address, 16, false).ok_or(-errno::EFAULT)?;
    // SAFETY: Checked a full sockaddr_in. Arrays have byte alignment.
    let bytes = unsafe { ptr.cast::<[u8; 16]>().read() };
    if bytes[..2] != (sock::AF_INET as u16).to_ne_bytes() {
        return Err(-errno::EAFNOSUPPORT);
    }
    Ok((
        [bytes[4], bytes[5], bytes[6], bytes[7]],
        u16::from_be_bytes([bytes[2], bytes[3]]),
    ))
}

fn encode_inet((ip, port): super::net::Ipv4Endpoint) -> [u8; 16] {
    let mut bytes = [0; 16];
    bytes[..2].copy_from_slice(&(sock::AF_INET as u16).to_ne_bytes());
    bytes[2..4].copy_from_slice(&port.to_be_bytes());
    bytes[4..8].copy_from_slice(&ip);
    bytes
}

// Validate before consuming a datagram or accepting a client. Keep raw pointers
// until the data borrow ends: the user's address and payload may overlap.
struct InetOutput {
    len: *mut u32,
    bytes: *mut u8,
    count: usize,
}

impl InetOutput {
    fn new(address: u64, len: u64) -> Result<Self, i64> {
        let len = user_buffer(len, 4, true)
            .ok_or(-errno::EFAULT)?
            .cast::<u32>();
        // SAFETY: socklen_t is four readable and writable bytes.
        let count = unsafe { len.read_unaligned() }.min(16) as usize;
        let bytes = if count == 0 {
            core::ptr::null_mut()
        } else {
            user_buffer(address, count, true).ok_or(-errno::EFAULT)?
        };
        Ok(Self { len, bytes, count })
    }

    fn write(self, endpoint: super::net::Ipv4Endpoint) {
        // SAFETY: new validated both output ranges in this syscall.
        unsafe {
            if self.count != 0 {
                copy_nonoverlapping(encode_inet(endpoint).as_ptr(), self.bytes, self.count);
            }
            self.len.write_unaligned(16);
        }
    }
}

fn inet_option([fd, level, option, address, length, _]: [u64; 6]) -> Result<i64, i64> {
    match (level, option) {
        (6, 1) => {
            // IPPROTO_TCP, TCP_NODELAY
            if length < 4 {
                return Err(-errno::EINVAL);
            }
            let ptr = user_buffer(address, 4, false).ok_or(-errno::EFAULT)?;
            // SAFETY: The option is a readable, possibly unaligned Linux int.
            let enabled = unsafe { ptr.cast::<i32>().read_unaligned() } != 0;
            super::fs::inet(fd, |s| s.set_nodelay(enabled))?;
        }
        (sock::SOL_SOCKET, sock::SO_REUSEADDR) => {
            // Tokio and the Rust standard library set this before every TCP
            // listener bind. The stack never refuses a port held by another
            // socket, so reuse is already allowed and the flag changes nothing.
            if length < 4 {
                return Err(-errno::EINVAL);
            }
            user_buffer(address, 4, false).ok_or(-errno::EFAULT)?;
            super::fs::inet(fd, |_| Ok(()))?;
        }
        (sock::SOL_SOCKET, sock::SO_RCVTIMEO | sock::SO_SNDTIMEO) => {
            if length < 16 {
                return Err(-errno::EINVAL);
            }
            let ptr = user_buffer(address, 16, false).ok_or(-errno::EFAULT)?;
            // SAFETY: Checked the two native signed longs of an x86-64 timeval.
            let [seconds, micros] = unsafe { ptr.cast::<[i64; 2]>().read_unaligned() };
            if seconds < 0 || !(0..1_000_000).contains(&micros) {
                return Err(-errno::EINVAL);
            }
            let nanos = (seconds as u64)
                .saturating_mul(1_000_000_000)
                .saturating_add(micros as u64 * 1000);
            let timeout = (nanos != 0).then_some(nanos);
            super::fs::inet(fd, |s| {
                let socket = s.transport()?;
                if option == sock::SO_RCVTIMEO {
                    socket.rcv_timeout_ns = timeout;
                } else {
                    socket.snd_timeout_ns = timeout;
                }
                Ok(())
            })?;
        }
        _ => return Err(-errno::ENOPROTOOPT),
    }
    Ok(0)
}

fn inet_call(number: u64, args: &[u64; 6], nonblocking: bool) -> Result<i64, i64> {
    use super::fs;
    let [fd, address, length, flags, peer, peer_len] = *args;
    match number {
        0 => Ok(read_file(fd, address, length)),
        1 => Ok(write_file(fd, address, length)),
        19 => readv(fd, address, length),
        20 => writev(fd, address, length),
        54 => inet_option(*args),
        42 | 49 => {
            let ep = inet_address(address, length)?;
            fs::inet(fd, |s| {
                if number == 42 {
                    s.connect(ep, nonblocking, current_tid())
                } else {
                    s.transport()?.bind(ep.0, ep.1)
                }
            })?;
            Ok(0)
        }
        43 | 288 => {
            let out = (address != 0)
                .then(|| InetOutput::new(address, length))
                .transpose()?;
            let client = fs::accept(fd, if number == 288 { flags } else { 0 });
            if client >= 0
                && let Some(out) = out
            {
                out.write(fs::inet(client as u64, |s| s.address(true))?);
            }
            Ok(client)
        }
        44 | 45 => {
            let sending = number == 44;
            let allowed = sock::MSG_DONTWAIT | if sending { 0x4000 } else { 0 };
            if flags & !allowed != 0 {
                return Err(-errno::EOPNOTSUPP);
            }
            let len = length as usize;
            let ptr = if len == 0 {
                core::ptr::NonNull::<u8>::dangling().as_ptr()
            } else {
                user_buffer(address, len, !sending).ok_or(-errno::EFAULT)?
            };
            if sending {
                let dest = (peer != 0)
                    .then(|| inet_address(peer, peer_len))
                    .transpose()?;
                // SAFETY: The input range is readable while userspace is suspended.
                let bytes = unsafe { core::slice::from_raw_parts(ptr, len) };
                Ok(fs::inet_send(fd, bytes, dest)? as i64)
            } else {
                let out = (peer != 0)
                    .then(|| InetOutput::new(peer, peer_len))
                    .transpose()?;
                // SAFETY: The validated payload borrow ends before the address copy.
                let bytes = unsafe { core::slice::from_raw_parts_mut(ptr, len) };
                let (n, from, _) = fs::inet_recv(fd, bytes)?;
                if let Some((out, from)) = out.zip(from) {
                    out.write(from);
                }
                Ok(n as i64)
            }
        }
        46 => send_message(fd, address, length),
        47 => receive_message(fd, address, length),
        51 | 52 => {
            let out = InetOutput::new(address, length)?;
            out.write(fs::inet(fd, |s| s.address(number == 52))?);
            Ok(0)
        }
        _ => Err(-errno::ENOSYS),
    }
}

fn inet_task(number: u64, frame: &mut SyscallFrame, nonblocking: bool) -> i64 {
    let nowait = nonblocking
        || match number {
            44 | 45 => frame.args[3] & sock::MSG_DONTWAIT != 0,
            46 | 47 => frame.args[2] & sock::MSG_DONTWAIT != 0,
            _ => false,
        };
    loop {
        let result = inet_call(number, &frame.args, nonblocking).unwrap_or_else(|error| error);
        if result != -errno::EAGAIN || nowait {
            // SAFETY: Only this task uses its saved deadline during dispatch.
            unsafe { WAIT_DEADLINE = None };
            return result;
        }
        let timeout = super::fs::inet(frame.args[0], |s| {
            let socket = s.transport()?;
            Ok(match number {
                1 | 20 | 42 | 44 | 46 => socket.snd_timeout_ns,
                0 | 19 | 43 | 45 | 47 | 288 => socket.rcv_timeout_ns,
                _ => None,
            })
        })
        .ok()
        .flatten()
        .map(i128::from);
        let fd = frame.args[0];
        match readiness_wait(frame, number as i64, timeout, 0, || {
            if number == 42 {
                super::fs::inet(fd, |s| s.connect_timeout()).unwrap_or_else(|error| error)
            } else {
                -errno::EAGAIN
            }
        }) {
            Ok(None) => core::hint::spin_loop(),
            Ok(Some(value)) => return value,
            Err(error) => return error,
        }
    }
}

fn unix_name(address: u64, length: u64) -> Result<Vec<u8>, i64> {
    let length = usize::try_from(length).map_err(|_| -22)?;
    if !(3..=UNIX_ADDRESS_BYTES).contains(&length) {
        return Err(-22);
    }
    let input = user_buffer(address, length, false).ok_or(-14)?;
    // SAFETY: The entire address was checked and userspace is suspended.
    let bytes = unsafe { core::slice::from_raw_parts(input, length) };
    if bytes[..2] != 1_u16.to_le_bytes() {
        return Err(-97);
    }
    let name = &bytes[2..];
    if name[0] == 0 {
        return Ok(name.to_vec());
    }
    let end = name
        .iter()
        .position(|&byte| byte == 0)
        .unwrap_or(name.len());
    Ok(name[..end].to_vec())
}

fn unix_path(address: u64, length: u64) -> Result<String, i64> {
    let name = unix_name(address, length)?;
    if name.first() == Some(&0) {
        return Err(-errno::EOPNOTSUPP);
    }
    String::from_utf8(name).map_err(|_| -errno::EINVAL)
}

fn accept_socket(fd: u64, address: u64, address_len: u64, flags: u64) -> i64 {
    let peer = if address == 0 {
        None
    } else {
        let Some(size) = user_buffer(address_len, 4, true) else {
            return -errno::EFAULT;
        };
        // SAFETY: The input and output socklen_t occupies four validated bytes.
        let bytes =
            usize::try_from(unsafe { size.cast::<u32>().read_unaligned() }.min(2)).unwrap_or(0);
        let output = if bytes == 0 {
            core::ptr::null_mut()
        } else {
            let Some(output) = user_buffer(address, bytes, true) else {
                return -errno::EFAULT;
            };
            output
        };
        Some((size, output, bytes))
    };
    let result = super::fs::accept(fd, flags);
    if result >= 0
        && let Some((size, output, bytes)) = peer
    {
        // SAFETY: The accepted client has an unnamed AF_UNIX address. The
        // validated user ranges accept the family and returned length.
        unsafe {
            if bytes != 0 {
                copy_nonoverlapping(1_u16.to_le_bytes().as_ptr(), output, bytes);
            }
            size.cast::<u32>().write_unaligned(2);
        }
    }
    result
}

pub(super) fn current_credentials() -> kernel_core::cred::Credentials {
    // SAFETY: The current identity is owned by the synchronous syscall dispatcher.
    unsafe { ACTIVE.credentials }
}

pub(super) fn check_process_root_access(pid: i32) -> Result<(), i64> {
    let leader = |identity: &Identity| identity.pid == pid && identity.tgid == pid;
    // SAFETY: The synchronous dispatcher exclusively owns live task identities.
    let target = unsafe {
        let active = &*addr_of_mut!(ACTIVE);
        if leader(active) {
            Some(active)
        } else {
            (*addr_of_mut!(VFORK_PARENT))
                .as_ref()
                .map(|parent| &parent.id)
                .filter(|identity| leader(identity))
                .or_else(|| {
                    (*addr_of_mut!(RUNNABLE))
                        .iter()
                        .find(|task| leader(&task.context.id))
                        .map(|task| &task.context.id)
                })
        }
    }
    .ok_or(-errno::ENOENT)?
    .credentials;
    let caller = current_credentials();
    if caller.euid == 0
        || ([target.uid, target.euid, target.suid] == [caller.fsuid; 3]
            && [target.gid, target.egid, target.sgid] == [caller.fsgid; 3])
    {
        Ok(())
    } else {
        Err(-errno::EACCES)
    }
}

fn socket_credentials() -> kernel_core::abi::UCred {
    let credentials = current_credentials();
    kernel_core::abi::UCred {
        pid: current_pid(),
        uid: credentials.euid,
        gid: credentials.egid,
    }
}

fn credentials_query(number: u64, [first, second, third, ..]: [u64; 6]) -> Result<i64, i64> {
    let credentials = current_credentials();
    let ids = match number {
        102 => return Ok(i64::from(credentials.uid)),
        104 => return Ok(i64::from(credentials.gid)),
        107 => return Ok(i64::from(credentials.euid)),
        108 => return Ok(i64::from(credentials.egid)),
        115 => {
            let capacity = pid_arg(first);
            let groups = credentials.groups();
            let count = i32::try_from(groups.len()).unwrap();
            if capacity < 0 || (capacity != 0 && capacity < count) {
                return Err(-errno::EINVAL);
            }
            if capacity != 0 && count != 0 {
                let length = core::mem::size_of_val(groups);
                let output = user_buffer(second, length, true).ok_or(-errno::EFAULT)?;
                // SAFETY: The destination is writable for the full group list.
                unsafe { copy_nonoverlapping(groups.as_ptr().cast::<u8>(), output, length) };
            }
            return Ok(i64::from(count));
        }
        118 => [credentials.uid, credentials.euid, credentials.suid],
        120 => [credentials.gid, credentials.egid, credentials.sgid],
        _ => return Err(-errno::ENOSYS),
    };
    let outputs = [first, second, third].map(|address| user_buffer(address, 4, true));
    let [Some(real), Some(effective), Some(saved)] = outputs else {
        return Err(-errno::EFAULT);
    };
    for (output, id) in [real, effective, saved].into_iter().zip(ids) {
        // SAFETY: Each address is validated for one writable u32.
        unsafe { output.cast::<u32>().write_unaligned(id) };
    }
    Ok(0)
}

/// `capget` (125) and `capset` (126), contract K28. `capget` reports the effective and permitted
/// sets of the credentials, and `capset` can only drop them (`kernel_core::caps`). HATOS (#600):
/// glycin in gdk-pixbuf 2.44 reads its capabilities at startup and failed on `ENOSYS`.
fn process_capabilities(number: u64, [header, data, ..]: [u64; 6]) -> Result<i64, i64> {
    use kernel_core::caps;
    let head = user_buffer(header, 8, true).ok_or(-errno::EFAULT)?;
    // SAFETY: The buffer was checked for 8 bytes, and the header is two 32-bit fields.
    let (version, pid) = unsafe {
        (
            head.cast::<u32>().read_unaligned(),
            head.add(4).cast::<i32>().read_unaligned(),
        )
    };
    let Some(words) = caps::data_words(version) else {
        // SAFETY: The same 8-byte buffer. Linux tells the caller which version it prefers.
        unsafe { head.cast::<u32>().write_unaligned(caps::VERSION_3) };
        // A probe with no data buffer succeeds, as on Linux.
        return if data == 0 && number == 125 {
            Ok(0)
        } else {
            Err(-errno::EINVAL)
        };
    };
    if pid < 0 {
        return Err(-errno::EINVAL);
    }
    if pid != 0 && pid != current_pid() {
        return Err(-errno::ESRCH);
    }
    let len = words * caps::DATA_BYTES;
    let credentials = current_credentials();
    // Inside a user namespace the call is about the capabilities held there.
    // SAFETY: The current identity is owned by the synchronous syscall dispatcher.
    let (namespaced, [old_effective, old_permitted]) = unsafe {
        if ACTIVE.userns == 0 {
            (
                false,
                [credentials.caps_effective, credentials.caps_permitted],
            )
        } else {
            (true, ACTIVE.namespace_caps)
        }
    };
    if number == 125 {
        if data != 0 {
            let output = user_buffer(data, len, true)
                .ok_or(-errno::EFAULT)?
                .cast::<u32>();
            for index in 0..words {
                // SAFETY: The buffer was checked for `len` bytes: three words per entry.
                unsafe {
                    output
                        .add(index * 3)
                        .write_unaligned(caps::word(old_effective, index));
                    output
                        .add(index * 3 + 1)
                        .write_unaligned(caps::word(old_permitted, index));
                    output.add(index * 3 + 2).write_unaligned(0);
                }
            }
        }
        return Ok(0);
    }
    let input = user_buffer(data, len, false)
        .ok_or(-errno::EFAULT)?
        .cast::<u32>();
    let mut sets = [[0_u32; 3]; 2];
    for (index, entry) in sets.iter_mut().enumerate().take(words) {
        for (field, slot) in entry.iter_mut().enumerate() {
            // SAFETY: The buffer was checked for `len` bytes: three words per entry.
            *slot = unsafe { input.add(index * 3 + field).read_unaligned() };
        }
    }
    let effective = caps::set_from_words(sets[0][0], sets[1][0]);
    let permitted = caps::set_from_words(sets[0][1], sets[1][1]);
    let inheritable = caps::set_from_words(sets[0][2], sets[1][2]);
    if !caps::capset_allowed(old_permitted, effective, permitted, inheritable) {
        return Err(-errno::EPERM);
    }
    // SAFETY: The current identity is owned by the synchronous syscall dispatcher.
    unsafe {
        if namespaced {
            // A capability dropped here is dropped globally too. None is ever gained.
            ACTIVE.namespace_caps = [effective, permitted];
            ACTIVE.credentials.caps_effective &= effective;
            ACTIVE.credentials.caps_permitted &= permitted;
        } else {
            ACTIVE.credentials.caps_effective = effective;
            ACTIVE.credentials.caps_permitted = permitted;
        }
    }
    Ok(0)
}

/// The user namespace of live process `pid`, or `None` when no thread of it is live.
fn userns_of(pid: i32) -> Option<u32> {
    live_identities()
        .iter()
        .find(|id| id.tgid == pid)
        .map(|id| id.userns)
}

/// The text of `/proc/<pid>/uid_map`, `gid_map` or `setgroups` (ADR 0011). A task in the initial
/// namespace reports the identity map, as Linux does.
pub(super) fn userns_file_text(pid: i32, file: &str) -> Option<String> {
    let namespace = userns_of(pid)?;
    // SAFETY: The synchronous dispatcher owns the namespace table.
    let table = unsafe { &*addr_of_mut!(USERNS) };
    let line = |extent: Option<kernel_core::userns::Extent>| {
        extent.map_or_else(String::new, |e| {
            alloc::format!("{:>10} {:>10} {:>10}\n", e.inner, e.outer, e.count)
        })
    };
    match (file, table.get(namespace)) {
        ("uid_map" | "gid_map", None) => Some(String::from("         0          0 4294967295\n")),
        ("uid_map", Some(space)) => Some(line(space.uid_map)),
        ("gid_map", Some(space)) => Some(line(space.gid_map)),
        ("setgroups", Some(space)) => Some(String::from(if space.setgroups_denied {
            "deny\n"
        } else {
            "allow\n"
        })),
        ("setgroups", None) => Some(String::from("allow\n")),
        _ => None,
    }
}

/// A write to `/proc/<pid>/uid_map`, `gid_map` or `setgroups` (ADR 0011). The target must be in a
/// user namespace other than the initial one. The writer must be in that namespace or in its
/// parent. Without `CAP_SETUID` (`CAP_SETGID`) held globally, the writer must be the namespace's
/// owner, and the map is limited to its own id.
pub(super) fn userns_file_write(pid: i32, file: &str, text: &str) -> Result<(), i64> {
    use kernel_core::cred::{CAP_SETGID, CAP_SETUID};
    let namespace = userns_of(pid).ok_or(-errno::ESRCH)?;
    // SAFETY: The synchronous dispatcher owns the namespace table and the active identity.
    unsafe {
        let table = &mut *addr_of_mut!(USERNS);
        let space = *table.get(namespace).ok_or(-errno::EPERM)?;
        let me = ACTIVE.userns;
        if me != namespace && me != space.parent {
            return Err(-errno::EPERM);
        }
        let credentials = ACTIVE.credentials;
        if file == "setgroups" {
            if credentials.euid != space.owner_euid && !credentials.is_privileged(CAP_SETGID) {
                return Err(-errno::EPERM);
            }
            return table.write_setgroups(namespace, text);
        }
        let gid = file == "gid_map";
        let (needed, writer) = if gid {
            (CAP_SETGID, credentials.egid)
        } else {
            (CAP_SETUID, credentials.euid)
        };
        let privileged = credentials.is_privileged(needed);
        if !privileged && credentials.euid != space.owner_euid {
            return Err(-errno::EPERM);
        }
        table.write_map(namespace, gid, writer, privileged, text)
    }
}

/// A new user namespace below the caller's, owned by the caller's effective uid. Namespaces that no
/// live task is in are reclaimed first, so a loop of `unshare` cannot fill the table (ADR 0011).
fn new_user_namespace() -> Result<u32, i64> {
    // SAFETY: The synchronous dispatcher owns the task records and the namespace table.
    unsafe {
        let runnable = &*addr_of_mut!(RUNNABLE);
        let mut live: Vec<u32> = Vec::new();
        live.try_reserve(runnable.len() + 2)
            .map_err(|_| -errno::ENOMEM)?;
        live.push(ACTIVE.userns);
        if let Some(parent) = &*addr_of_mut!(VFORK_PARENT) {
            live.push(parent.id.userns);
        }
        live.extend(runnable.iter().map(|task| task.context.id.userns));
        let table = &mut *addr_of_mut!(USERNS);
        table.retain_live(&live);
        table.create(ACTIVE.userns, ACTIVE.credentials.euid)
    }
}

/// Unmaps cached PTEs for `file` at file byte offsets `>= first_byte_offset` across every live
/// address space after a truncate shrinks the file (#465).
pub(super) fn invalidate_file_pages_from(
    file: kernel_core::filemap::FileId,
    first_byte_offset: u64,
) {
    active().invalidate_file_pages_from(file, first_byte_offset);
    // SAFETY: The synchronous dispatcher owns the run queue and every inactive address space.
    let runnable = unsafe { &mut *addr_of_mut!(RUNNABLE) };
    for task in runnable.iter_mut() {
        if let Some(image) = task.image.as_mut() {
            image
                .space
                .invalidate_file_pages_from(file, first_byte_offset);
        }
    }
}

/// Whether a file on `filesystem` is mapped in any process. Every inactive address space is in the
/// run queue, except while a switch is under way.
pub(super) fn maps_filesystem(filesystem: kernel_core::mount::FsId) -> bool {
    // SAFETY: The synchronous dispatcher owns the run queue and the active space.
    let runnable = unsafe { &*addr_of_mut!(RUNNABLE) };
    active().uses_filesystem(filesystem)
        || runnable
            .iter()
            .filter_map(|task| task.image.as_ref())
            .any(|image| image.space.uses_filesystem(filesystem))
}

/// The user namespace of the caller. 0 is the initial one.
pub(super) fn current_userns() -> u32 {
    // SAFETY: The synchronous dispatcher owns the active identity.
    unsafe { ACTIVE.userns }
}

/// Whether the caller may change a mount tree that user namespace `owner` owns: it holds
/// `CAP_SYS_ADMIN` globally, or it is in that namespace and holds it there (ADR 0011).
pub(super) fn holds_mount_admin(owner: u32) -> bool {
    use kernel_core::cred::CAP_SYS_ADMIN;
    // SAFETY: The synchronous dispatcher owns the namespace table and the active identity.
    unsafe {
        let credentials = ACTIVE.credentials;
        credentials.is_privileged(CAP_SYS_ADMIN)
            || (ACTIVE.namespace_caps[0] & CAP_SYS_ADMIN != 0
                && (*addr_of_mut!(USERNS)).holds_in(ACTIVE.userns, owner))
    }
}

/// Makes the namespaces that `flags` (`CLONE_NEWUSER`, `CLONE_NEWNS`) ask for, or says who will own
/// them. A new mount namespace needs `CAP_SYS_ADMIN` in the user namespace that owns it, which is the
/// new one if both are asked for. The caller is not moved.
fn new_namespaces(flags: u64) -> Result<NewNamespaces, i64> {
    use kernel_core::userns::{CLONE_NEWNS, CLONE_NEWUSER};
    let user = if flags & CLONE_NEWUSER != 0 {
        Some(new_user_namespace()?)
    } else {
        None
    };
    let mount_owner = if flags & CLONE_NEWNS != 0 {
        let owner = user.unwrap_or_else(current_userns);
        if user.is_none() && !holds_mount_admin(owner) {
            return Err(-errno::EPERM);
        }
        Some(owner)
    } else {
        None
    };
    Ok(NewNamespaces { user, mount_owner })
}

/// `unshare` (272). `CLONE_NEWUSER` and `CLONE_NEWNS` are implemented (ADR 0011, stages 1 and 2). The
/// task keeps its credentials, so entering a namespace gives no power over any global resource.
fn process_unshare([flags, ..]: [u64; 6]) -> Result<i64, i64> {
    use kernel_core::userns::{ALL_CAPS, CLONE_NEW_OTHER, CLONE_NEWNS, CLONE_NEWUSER};
    if flags & !(CLONE_NEWUSER | CLONE_NEWNS | CLONE_NEW_OTHER) != 0 {
        return Err(-errno::EINVAL);
    }
    if flags & CLONE_NEW_OTHER != 0 {
        return Err(-errno::ENOSYS);
    }
    // The mount tree and the working directory belong to the process here, not to a thread.
    // SAFETY: The synchronous dispatcher owns the task records.
    let threaded = unsafe {
        (*addr_of_mut!(RUNNABLE))
            .iter()
            .any(|task| task.context.id.tgid == ACTIVE.tgid)
    };
    if flags != 0 && threaded {
        return Err(-errno::EINVAL);
    }
    let namespaces = new_namespaces(flags)?;
    if let Some(owner) = namespaces.mount_owner {
        super::fs::unshare_mounts(owner)?;
    }
    if let Some(namespace) = namespaces.user {
        // SAFETY: The current identity is owned by the synchronous syscall dispatcher.
        unsafe {
            ACTIVE.userns = namespace;
            ACTIVE.namespace_caps = [ALL_CAPS; 2];
        }
    }
    Ok(0)
}

fn process_prctl([option, value, third, fourth, fifth, _]: [u64; 6]) -> Result<i64, i64> {
    match option {
        1 => {
            let signal = pid_arg(value);
            if !(0..=64).contains(&signal) {
                return Err(-errno::EINVAL);
            }
            if !matches!(signal, 0 | 9 | 15) {
                return Err(-errno::EOPNOTSUPP);
            }
            // SAFETY: The dispatcher exclusively owns active task state.
            unsafe { ACTIVE.parent_death_signal = u8::try_from(signal).unwrap() };
        }
        2 => {
            let output = user_buffer(value, 4, true).ok_or(-errno::EFAULT)?;
            // SAFETY: The active identity is owned by this dispatcher, and the buffer was checked.
            unsafe {
                output
                    .cast::<i32>()
                    .write_unaligned(i32::from(ACTIVE.parent_death_signal));
            };
        }
        38 | 39 => {
            if third != 0 || fourth != 0 || fifth != 0 || value != u64::from(option == 38) {
                return Err(-errno::EINVAL);
            }
            // SAFETY: This flag belongs to the current task and can only be set.
            unsafe {
                if option == 38 {
                    ACTIVE.no_new_privileges = true;
                } else {
                    return Ok(i64::from(ACTIVE.no_new_privileges));
                }
            }
        }
        // PR_SET_NAME and PR_GET_NAME name the calling thread (contract K21).
        task_name::PR_SET_NAME => {
            let name = read_user_string(value, task_name::TASK_COMM_LEN)?;
            // SAFETY: The dispatcher owns the active identity.
            unsafe { ACTIVE.comm = task_name::comm_from_name(&name) };
        }
        task_name::PR_GET_NAME => {
            let output =
                user_buffer(value, task_name::TASK_COMM_LEN, true).ok_or(-errno::EFAULT)?;
            // SAFETY: The active identity is read only by this dispatcher, and the copy of the
            // name is written to the checked buffer, which holds its 16 bytes.
            let comm = unsafe { ACTIVE.comm };
            unsafe { output.copy_from(comm.as_ptr(), task_name::TASK_COMM_LEN) };
        }
        // PR_SET_VMA names anonymous memory. HATOS keeps no mapping names, so the call checks
        // its arguments and the mapping, and then succeeds (contract K21).
        task_name::PR_SET_VMA => {
            task_name::vma_name_arguments(value, third)?;
            if fifth != 0 {
                let name = read_user_string(fifth, task_name::VMA_NAME_MAX + 1)?;
                task_name::vma_name_length(name.len())?;
            }
            let length = usize::try_from(fourth).map_err(|_| -errno::ENOMEM)?;
            user_buffer(third, length, false).ok_or(-errno::ENOMEM)?;
        }
        // PR_SET_PTRACER names the process that may trace the caller. HATOS has no ptrace, so only
        // the pid is checked, with Yama's rule (contract K28).
        kernel_core::ptracer::PR_SET_PTRACER => {
            let live = live_process_ids();
            kernel_core::ptracer::check(pid_arg(value), |pid| live.binary_search(&pid).is_ok())?;
        }
        // PR_SET_SECCOMP: no filter mode exists, so the call is refused (contract K7).
        22 => return Err(-errno::EINVAL),
        // PR_CAPBSET_READ: HATOS has no bounding-set drop, so every defined capability is raised
        // and any capability beyond CAP_LAST_CAP (including negative values) is EINVAL (#542).
        kernel_core::cred::PR_CAPBSET_READ => return kernel_core::cred::capbset_read(value),
        _ => return Err(-errno::ENOSYS),
    }
    Ok(0)
}

fn install_credentials(cred: &kernel_core::cred::Credentials) {
    // SAFETY: Only the synchronous dispatcher changes task credentials.
    unsafe {
        let old = ACTIVE.credentials;
        if (old.euid, old.egid, old.fsuid, old.fsgid)
            != (cred.euid, cred.egid, cred.fsuid, cred.fsgid)
        {
            ACTIVE.parent_death_signal = 0;
        }
        // Leaving the root of a user namespace drops the capabilities held there, as globally.
        ACTIVE.namespace_caps = (*addr_of_mut!(USERNS)).caps_after_uid_change(
            ACTIVE.userns,
            ACTIVE.namespace_caps,
            [old.uid, old.euid, old.suid],
            [cred.uid, cred.euid, cred.suid],
        );
        ACTIVE.credentials = *cred;
    }
}

fn credentials_update(number: u64, [first, second, third, ..]: [u64; 6]) -> Result<i64, i64> {
    use kernel_core::cred::NGROUPS_MAX;

    let mut cred = current_credentials();
    let [id, effective, saved] = [first, second, third].map(|raw| pid_arg(raw).cast_unsigned());
    match number {
        105 => cred.setuid(id)?,
        106 => cred.setgid(id)?,
        113 => cred.setreuid(id, effective)?,
        114 => cred.setregid(id, effective)?,
        116 => {
            let count = usize::try_from(id).map_err(|_| -errno::EINVAL)?;
            let mut groups = [0_u32; NGROUPS_MAX];
            let groups = groups.get_mut(..count).ok_or(-errno::EINVAL)?;
            if !groups.is_empty() {
                let length = core::mem::size_of_val(groups);
                let input = user_buffer(second, length, false).ok_or(-errno::EFAULT)?;
                // SAFETY: Both nonoverlapping ranges hold the same number of bytes.
                unsafe { copy_nonoverlapping(input, groups.as_mut_ptr().cast::<u8>(), length) };
            }
            cred.setgroups(groups)?;
        }
        117 => cred.setresuid(id, effective, saved)?,
        119 => cred.setresgid(id, effective, saved)?,
        122 | 123 => {
            let previous = if number == 122 {
                cred.setfsuid(id)
            } else {
                cred.setfsgid(id)
            };
            install_credentials(&cred);
            return Ok(i64::from(previous));
        }
        _ => return Err(-errno::ENOSYS),
    }
    install_credentials(&cred);
    Ok(0)
}

const MAX_MESSAGE_BYTES: usize = 64 * 1024;
const MAX_RIGHTS: usize = 253;
type UserBuffers = Vec<(*mut u8, usize)>;

fn message_vectors(message: &MsgHdr, writable: bool) -> Result<(UserBuffers, usize), i64> {
    let count = usize::try_from(message.msg_iovlen).map_err(|_| -errno::EINVAL)?;
    if count > 1024 {
        return Err(-errno::EINVAL);
    }
    let mut buffers = Vec::new();
    if count == 0 {
        return Ok((buffers, 0));
    }
    let entry = size_of::<IoVec>();
    let vectors = user_buffer(message.msg_iov, count * entry, false).ok_or(-errno::EFAULT)?;
    let mut total = 0_usize;
    for index in 0..count {
        // SAFETY: The entire packed user iovec array was validated.
        let vector = unsafe { vectors.add(index * entry).cast::<IoVec>().read_unaligned() };
        let length = usize::try_from(vector.len).map_err(|_| -errno::EINVAL)?;
        if length != 0 {
            let pointer = user_buffer(vector.base, length, writable).ok_or(-errno::EFAULT)?;
            buffers.push((pointer, length));
            total = total.checked_add(length).ok_or(-errno::EINVAL)?;
        }
    }
    Ok((buffers, total.min(MAX_MESSAGE_BYTES)))
}

fn message_descriptors(message: &MsgHdr) -> Result<Vec<i32>, i64> {
    let mut descriptors = Vec::new();
    let length = usize::try_from(message.msg_controllen).map_err(|_| -errno::EINVAL)?;
    if length == 0 {
        return Ok(descriptors);
    }
    if !(size_of::<CMsgHdr>()..=4096).contains(&length) {
        return Err(-errno::EINVAL);
    }
    let input = user_buffer(message.msg_control, length, false).ok_or(-errno::EFAULT)?;
    let mut offset = 0;
    let header = size_of::<CMsgHdr>();
    while length - offset >= header {
        // SAFETY: The remaining validated input covers a control header.
        let record = unsafe { input.add(offset).cast::<CMsgHdr>().read_unaligned() };
        let size = usize::try_from(record.cmsg_len).map_err(|_| -errno::EINVAL)?;
        if size < header || size > length - offset || !(size - header).is_multiple_of(4) {
            return Err(-errno::EINVAL);
        }
        if u64::try_from(record.cmsg_level) != Ok(sock::SOL_SOCKET) {
            return Err(-errno::EOPNOTSUPP);
        }
        match record.cmsg_type {
            sock::SCM_RIGHTS => {
                for byte in (header..size).step_by(4) {
                    if descriptors.len() == MAX_RIGHTS {
                        return Err(-errno::EINVAL);
                    }
                    // SAFETY: The complete i32 falls within the validated control record.
                    descriptors
                        .push(unsafe { input.add(offset + byte).cast::<i32>().read_unaligned() });
                }
            }
            sock::SCM_CREDENTIALS => {
                if size - header != size_of::<UCred>() {
                    return Err(-errno::EINVAL);
                }
                // SAFETY: The validated record covers a complete ucred.
                let supplied =
                    unsafe { input.add(offset + header).cast::<UCred>().read_unaligned() };
                let own = current_credentials();
                if supplied.pid != current_pid()
                    || ![own.uid, own.euid, own.suid].contains(&supplied.uid)
                    || ![own.gid, own.egid, own.sgid].contains(&supplied.gid)
                {
                    return Err(-errno::EPERM);
                }
                // Linux only delivers these records to receivers using SO_PASSCRED.
                // This kernel exposes connection credentials through SO_PEERCRED.
            }
            _ => return Err(-errno::EOPNOTSUPP),
        }
        offset += size.next_multiple_of(8).min(length - offset);
    }
    Ok(descriptors)
}

fn send_message(fd: u64, address: u64, flags: u64) -> Result<i64, i64> {
    if flags & !(sock::MSG_DONTWAIT | 0x4000) != 0 {
        return Err(-errno::EOPNOTSUPP);
    }
    let input = user_buffer(address, size_of::<MsgHdr>(), false).ok_or(-errno::EFAULT)?;
    // SAFETY: The user range holds the complete x86-64 message header.
    let message = unsafe { input.cast::<MsgHdr>().read_unaligned() };
    let inet = super::fs::inet_nonblocking(fd).is_some();
    let dest = if message.msg_name == 0 {
        None
    } else if inet {
        Some(inet_address(
            message.msg_name,
            u64::from(message.msg_namelen),
        )?)
    } else {
        return Err(-errno::EOPNOTSUPP);
    };
    let descriptors = message_descriptors(&message)?;
    let (vectors, length) = message_vectors(&message, false)?;
    let mut bytes = Vec::with_capacity(length);
    for (pointer, size) in vectors {
        let count = size.min(length - bytes.len());
        // SAFETY: Each iovec was validated for the full size.
        bytes.extend_from_slice(unsafe { core::slice::from_raw_parts(pointer, count) });
    }
    if inet {
        if !descriptors.is_empty() {
            return Err(-errno::EOPNOTSUPP);
        }
        return super::fs::inet_send(fd, &bytes, dest).map(|n| n as i64);
    }
    Ok(super::fs::sendmsg(fd, &bytes, &descriptors))
}

fn receive_message(fd: u64, address: u64, flags: u64) -> Result<i64, i64> {
    if flags & !(sock::MSG_DONTWAIT | sock::MSG_CMSG_CLOEXEC) != 0 {
        return Err(-errno::EOPNOTSUPP);
    }
    let header = user_buffer(address, size_of::<MsgHdr>(), true).ok_or(-errno::EFAULT)?;
    // SAFETY: The writable user range is also readable and holds the entire header.
    let message = unsafe { header.cast::<MsgHdr>().read_unaligned() };
    let (vectors, length) = message_vectors(&message, true)?;
    let control_length = usize::try_from(message.msg_controllen).map_err(|_| -errno::EINVAL)?;
    let control = if control_length == 0 {
        core::ptr::null_mut()
    } else {
        user_buffer(message.msg_control, control_length, true).ok_or(-errno::EFAULT)?
    };
    let capacity = (control_length.saturating_sub(size_of::<CMsgHdr>()) / 4).min(MAX_RIGHTS);
    let mut bytes = alloc::vec![0; length];
    let mut name_len = 0;
    let (count, received, message_flags) = if super::fs::inet_nonblocking(fd).is_some() {
        let len = message.msg_namelen.min(16) as usize;
        let output = if message.msg_name != 0 && len != 0 {
            Some(user_buffer(message.msg_name, len, true).ok_or(-errno::EFAULT)?)
        } else {
            None
        };
        let (count, from, flags) = super::fs::inet_recv(fd, &mut bytes)?;
        if let Some(from) = from.filter(|_| message.msg_name != 0) {
            if let Some(output) = output {
                // SAFETY: The name range was checked for this prefix length.
                unsafe { copy_nonoverlapping(encode_inet(from).as_ptr(), output, len) };
            }
            name_len = 16;
        }
        (count, Vec::new(), flags)
    } else {
        super::fs::recvmsg(
            fd,
            &mut bytes,
            capacity,
            flags & sock::MSG_CMSG_CLOEXEC != 0,
        )?
    };
    let mut offset = 0;
    for (pointer, size) in vectors {
        let sent = size.min(count - offset);
        // SAFETY: The kernel buffer and validated writable iovec cannot overlap.
        unsafe { copy_nonoverlapping(bytes.as_ptr().add(offset), pointer, sent) };
        offset += sent;
    }
    // SAFETY: The control and header output ranges were validated above. The
    // recorded capacity bounds the number of installed descriptors.
    unsafe {
        let written = if received.is_empty() {
            0
        } else {
            let header_len = size_of::<CMsgHdr>();
            let payload_len = received.len() * size_of::<i32>();
            let size = header_len + payload_len;
            control.cast::<CMsgHdr>().write_unaligned(CMsgHdr {
                cmsg_len: size as u64,
                cmsg_level: 1,
                cmsg_type: sock::SCM_RIGHTS,
            });
            copy_nonoverlapping(
                received.as_ptr().cast::<u8>(),
                control.add(header_len),
                payload_len,
            );
            let aligned = size.next_multiple_of(8).min(control_length);
            control.add(size).write_bytes(0, aligned - size);
            aligned as u64
        };
        header
            .add(core::mem::offset_of!(MsgHdr, msg_controllen))
            .cast::<u64>()
            .write_unaligned(written);
        header
            .add(core::mem::offset_of!(MsgHdr, msg_namelen))
            .cast::<u32>()
            .write_unaligned(name_len);
        header
            .add(core::mem::offset_of!(MsgHdr, msg_flags))
            .cast::<i32>()
            .write_unaligned(message_flags);
    }
    i64::try_from(count).map_err(|_| -errno::EOVERFLOW)
}

fn getsockopt(args: &[u64; 6]) -> Result<i64, i64> {
    use kernel_core::abi::sock;
    let [fd, level, option, output, length, ..] = *args;
    let mut bytes = [0_u8; 12];
    let payload = match (level, option) {
        (sock::SOL_SOCKET, sock::SO_ERROR) => {
            bytes[..4].copy_from_slice(&super::fs::socket_error(fd)?.to_le_bytes());
            4
        }
        (sock::SOL_SOCKET, sock::SO_PASSCRED) => {
            bytes[..4].copy_from_slice(&i32::from(super::fs::pass_credentials(fd)?).to_le_bytes());
            4
        }
        // HATOS: buffer sizes as Linux stores them (contract K25).
        (sock::SOL_SOCKET, sock::SO_SNDBUF | sock::SO_RCVBUF) => {
            let size = super::fs::socket_buffer_size(fd, level, option)?;
            bytes[..4].copy_from_slice(&size.to_le_bytes());
            4
        }
        (sock::SOL_SOCKET, sock::SO_PEERCRED) => {
            let peer = super::fs::peer_credentials(fd)?;
            bytes[..4].copy_from_slice(&peer.pid.to_le_bytes());
            bytes[4..8].copy_from_slice(&peer.uid.to_le_bytes());
            bytes[8..].copy_from_slice(&peer.gid.to_le_bytes());
            12
        }
        _ => return Err(-errno::ENOPROTOOPT),
    };
    let size = user_buffer(length, 4, true).ok_or(-errno::EFAULT)?;
    // SAFETY: The checked socklen_t can be read and updated.
    let capacity = unsafe { size.cast::<u32>().read_unaligned() }.min(payload);
    let count = usize::try_from(capacity).unwrap_or(0);
    if count != 0 {
        let output = user_buffer(output, count, true).ok_or(-errno::EFAULT)?;
        // SAFETY: Both ranges cover the copied prefix of the requested socket option.
        unsafe { copy_nonoverlapping(bytes.as_ptr(), output, count) };
    }
    // SAFETY: The writable socklen_t was checked before copying the payload.
    unsafe { size.cast::<u32>().write_unaligned(capacity) };
    Ok(0)
}

fn uevent_bind(fd: u64, address: u64, length: u64) -> Result<i64, i64> {
    if length < 12 {
        return Err(-errno::EINVAL);
    }
    let input = user_buffer(address, 12, false).ok_or(-errno::EFAULT)?;
    // SAFETY: The checked range contains the three words of sockaddr_nl.
    let [family, pid, groups] = unsafe { input.cast::<[u32; 3]>().read_unaligned() };
    if family & 0xffff != 16 {
        return Err(-errno::EINVAL);
    }
    super::fs::uevent_bind(fd, [pid, groups], u32::try_from(current_pid()).unwrap_or(0))
}

fn socket_name(fd: u64, address: u64, length: u64) -> Result<i64, i64> {
    // A full pathname may require an extra byte for its trailing NUL.
    let mut name = [0_u8; UNIX_ADDRESS_BYTES + 1];
    let actual = if let Some([pid, groups]) = super::fs::uevent_address(fd) {
        name[..4].copy_from_slice(&16_u32.to_ne_bytes());
        name[4..8].copy_from_slice(&pid.to_ne_bytes());
        name[8..12].copy_from_slice(&groups.to_ne_bytes());
        12
    } else {
        super::fs::unix_socket_name(fd, &mut name)?
    };
    let amount = user_buffer(length, 4, true)
        .ok_or(-errno::EFAULT)?
        .cast::<[u8; 4]>();
    let actual = u32::try_from(actual).map_err(|_| -errno::EOVERFLOW)?;
    // SAFETY: The checked socklen_t may be unaligned.
    let count = u32::from_ne_bytes(unsafe { amount.read() }).min(actual) as usize;
    if count != 0 {
        let output = user_buffer(address, count, true).ok_or(-errno::EFAULT)?;
        // SAFETY: Both ranges cover the copied prefix of the socket address.
        unsafe { copy_nonoverlapping(name.as_ptr(), output, count) };
    }
    // SAFETY: The socklen_t was validated before copying the address.
    unsafe { amount.write(actual.to_ne_bytes()) };
    Ok(0)
}

/// `setsockopt` for the sockets that [`super::fs::socket_option`] handles.
fn setsockopt_call(&[fd, level, option, address, length, _]: &[u64; 6]) -> Result<i64, i64> {
    if length != 4 {
        return Err(-errno::EINVAL);
    }
    let value = user_buffer(address, 4, false).ok_or(-errno::EFAULT)?;
    // SAFETY: The option value is four readable bytes.
    super::fs::socket_option(fd, level, option, unsafe {
        value.cast::<u32>().read_unaligned()
    })
}

fn unix_socket_call(number: u64, args: &[u64; 6]) -> i64 {
    let [fd, address, length, flags, ..] = *args;
    match number {
        41 => super::fs::socket(fd, address, length),
        42 => unix_name(address, length).map_or_else(
            |error| error,
            |path| super::fs::connect(fd, &path, socket_credentials()),
        ),
        43 => accept_socket(fd, address, length, 0),
        49 if super::fs::uevent_address(fd).is_some() => {
            uevent_bind(fd, address, length).unwrap_or_else(|error| error)
        }
        51 => socket_name(fd, address, length).unwrap_or_else(|error| error),
        54 => setsockopt_call(args).unwrap_or_else(|error| error),
        49 => {
            unix_name(address, length).map_or_else(|error| error, |path| super::fs::bind(fd, &path))
        }
        50 => super::fs::listen(fd, pid_arg(address), socket_credentials()),
        55 => getsockopt(args).unwrap_or_else(|error| error),
        288 => accept_socket(fd, address, length, flags),
        _ => -errno::ENOSYS,
    }
}

fn descriptor_pair(address: u64, allocate: impl FnOnce() -> Result<[i32; 2], i64>) -> i64 {
    let Some(output) = user_buffer(address, size_of::<[i32; 2]>(), true) else {
        return -14;
    };
    match allocate() {
        Ok(descriptors) => {
            // SAFETY: The validated output holds two Linux int descriptors.
            unsafe { output.cast::<[i32; 2]>().write_unaligned(descriptors) };
            0
        }
        Err(error) => error,
    }
}

fn sendto(args: &[u64; 6]) -> i64 {
    const MSG_NOSIGNAL: u64 = 0x4000;
    let [fd, buffer, length, flags, address, address_len] = *args;
    if flags & !(kernel_core::abi::sock::MSG_DONTWAIT | MSG_NOSIGNAL) != 0 {
        return -95;
    }
    let Ok(length) = usize::try_from(length) else {
        return -22;
    };
    let bytes = if length == 0 {
        &[]
    } else {
        let Some(input) = user_buffer(buffer, length, false) else {
            return -14;
        };
        // SAFETY: The checked buffer is readable and userspace is suspended.
        unsafe { core::slice::from_raw_parts(input, length) }
    };
    if address == 0 {
        return super::fs::send_connected(fd, bytes);
    }
    unix_path(address, address_len)
        .map_or_else(|error| error, |path| super::fs::sendto(fd, &path, bytes))
}

fn recvfrom_task(frame: &mut SyscallFrame) -> i64 {
    let [fd, _, _, flags, ..] = frame.args;
    loop {
        let result = recvfrom(&frame.args);
        if result != -errno::EAGAIN
            || flags & kernel_core::abi::sock::MSG_DONTWAIT != 0
            || !blocks_until_peer_sends(fd)
        {
            return result;
        }
        if let Some(result) = wait_for_peer(frame, 45) {
            return result;
        }
    }
}

/// `recvmsg`: a receive on a blocking AF_UNIX socket with no data waits for the peer, as
/// `recvfrom` does (contract K14). Other sockets, and `MSG_DONTWAIT`, return EAGAIN at once.
fn recvmsg_task(frame: &mut SyscallFrame) -> i64 {
    let [fd, _, flags, ..] = frame.args;
    loop {
        let result = receive_message(frame.args[0], frame.args[1], frame.args[2])
            .unwrap_or_else(|error| error);
        if result != -errno::EAGAIN
            || flags & kernel_core::abi::sock::MSG_DONTWAIT != 0
            || !blocks_until_peer_sends(fd)
        {
            return result;
        }
        if let Some(result) = wait_for_peer(frame, 47) {
            return result;
        }
    }
}

/// True when a receive that finds no data on `fd` should wait for the peer.
fn blocks_until_peer_sends(fd: u64) -> bool {
    super::fs::blocking_datagram_pair(fd) || super::fs::blocking_stream_pair(fd)
}

/// Gives the CPU to another runnable task so the peer can send, and returns `Some` with the
/// syscall's result when the call must stop here. With nothing else to run, it returns `None`
/// after a spin so the caller retries the receive. `number` is the system call being retried.
fn wait_for_peer(frame: &mut SyscallFrame, number: u64) -> Option<i64> {
    // SAFETY: Only the current CPU can schedule x86 tasks.
    if unsafe { (*addr_of_mut!(VFORK_PARENT)).is_none() && !(*addr_of_mut!(RUNNABLE)).is_empty() } {
        frame.instruction -= 2;
        return Some(schedule(frame, number as i64));
    }
    core::hint::spin_loop();
    None
}

fn recvfrom(args: &[u64; 6]) -> i64 {
    let [fd, buffer, length, flags, address, address_len] = *args;
    if flags & !kernel_core::abi::sock::MSG_DONTWAIT != 0 {
        return -95;
    }
    let Ok(length) = usize::try_from(length) else {
        return -22;
    };
    let peer = if address == 0 {
        None
    } else {
        let Some(size) = user_buffer(address_len, 4, true) else {
            return -14;
        };
        let Some(input) = user_buffer(address_len, 4, false) else {
            return -14;
        };
        // SAFETY: Four readable bytes were checked even for an unaligned socklen_t.
        let capacity =
            (unsafe { input.cast::<u32>().read_unaligned() } as usize).min(UNIX_ADDRESS_BYTES);
        let output = if capacity == 0 {
            core::ptr::null_mut()
        } else {
            let Some(output) = user_buffer(address, capacity, true) else {
                return -14;
            };
            output
        };
        Some((size, output, capacity))
    };
    let bytes = if length == 0 {
        &mut []
    } else {
        let Some(output) = user_buffer(buffer, length, true) else {
            return -14;
        };
        // SAFETY: The range is writable. The peer address remains raw until
        // the borrow expires, so overlapping user buffers do not alias references.
        unsafe { core::slice::from_raw_parts_mut(output, length) }
    };
    let (count, sender) = match super::fs::recvfrom(fd, bytes) {
        Ok(received) => received,
        Err(error) => return error,
    };
    if let Some((size, output, capacity)) = peer {
        let mut encoded = [0_u8; UNIX_ADDRESS_BYTES];
        encoded[..2].copy_from_slice(&1_u16.to_le_bytes());
        let address_size = if let Some(sender) = sender {
            let path = sender.as_bytes();
            encoded[2..2 + path.len()].copy_from_slice(path);
            (3 + path.len()).min(UNIX_ADDRESS_BYTES)
        } else {
            2
        };
        // SAFETY: These copies use only validated writable ranges.
        unsafe {
            if capacity != 0 {
                copy_nonoverlapping(encoded.as_ptr(), output, address_size.min(capacity));
            }
            size.cast::<u32>()
                .write_unaligned(u32::try_from(address_size).unwrap_or(0));
        }
    }
    i64::try_from(count).unwrap_or(-22)
}

// The shared Stat layout matches AArch64. Linux x86-64 uses 144 bytes,
// with a 64-bit link count and block size and explicit padding.
fn stat_to_user(address: u64, stat: Result<kernel_core::abi::Stat, i64>) -> i64 {
    let stat = match stat {
        Ok(stat) => stat,
        Err(error) => return error,
    };
    let Some(output) = user_buffer(address, 144, true) else {
        return -14;
    };
    let fields = [
        stat.st_dev.to_le_bytes(),
        stat.st_ino.to_le_bytes(),
        u64::from(stat.st_nlink).to_le_bytes(),
        (u64::from(stat.st_mode) | (u64::from(stat.st_uid) << 32)).to_le_bytes(),
        u64::from(stat.st_gid).to_le_bytes(),
        stat.st_rdev.to_le_bytes(),
        stat.st_size.to_le_bytes(),
        i64::from(stat.st_blksize).to_le_bytes(),
        stat.st_blocks.to_le_bytes(),
        stat.st_atime.to_le_bytes(),
        stat.st_atime_nsec.to_le_bytes(),
        stat.st_mtime.to_le_bytes(),
        stat.st_mtime_nsec.to_le_bytes(),
        stat.st_ctime.to_le_bytes(),
        stat.st_ctime_nsec.to_le_bytes(),
        [0; 8],
        [0; 8],
        [0; 8],
    ];
    // SAFETY: The checked range is writable for all 144 bytes and the
    // kernel stack holding fields does not overlap with the user buffer.
    unsafe { copy_nonoverlapping(fields.as_ptr().cast::<u8>(), output, 144) };
    0
}

fn stat_path(address: u64, output: u64, follow: bool) -> i64 {
    stat_to_user(
        output,
        read_path(address).and_then(|path| super::fs::stat(&path, follow)),
    )
}

fn statfs_call(number: u64, input: u64, address: u64) -> i64 {
    let stats = if number == 137 {
        read_path(input).and_then(|path| super::fs::statfs(&path))
    } else {
        super::fs::fstatfs(input)
    };
    let stats = match stats {
        Ok(stats) => stats,
        Err(error) => return error,
    };
    let Some(output) = user_buffer(address, size_of::<StatFs>(), true) else {
        return -errno::EFAULT;
    };
    // SAFETY: The validated user range is writable for the complete statfs layout.
    unsafe { output.cast::<StatFs>().write_unaligned(stats) };
    0
}

fn newfstatat(args: &[u64; 6]) -> i64 {
    const AT_SYMLINK_NOFOLLOW: u64 = 0x100;
    const AT_NO_AUTOMOUNT: u64 = 0x800;
    const AT_EMPTY_PATH: u64 = 0x1000;
    let [fd, address, output, flags, ..] = *args;
    if flags & !(AT_SYMLINK_NOFOLLOW | AT_NO_AUTOMOUNT | AT_EMPTY_PATH) != 0 {
        return -22;
    }
    let cwd = fd & u64::from(u32::MAX) == 0xffff_ff9c;
    let stat = if address == 0 && flags & AT_EMPTY_PATH != 0 {
        if cwd {
            super::fs::stat(".", true)
        } else {
            super::fs::fstat(fd)
        }
    } else {
        read_path(address).and_then(|path| {
            if path.is_empty() && flags & AT_EMPTY_PATH != 0 {
                if cwd {
                    super::fs::stat(".", true)
                } else {
                    super::fs::fstat(fd)
                }
            } else {
                super::fs::stat_at(
                    (!cwd).then_some(fd),
                    &path,
                    flags & AT_SYMLINK_NOFOLLOW == 0,
                )
            }
        })
    };
    stat_to_user(output, stat)
}

fn getdents64(fd: u64, address: u64, length: u64) -> i64 {
    let length = usize::try_from(length.min(64 * 1024)).unwrap_or(0);
    if length == 0 {
        return super::fs::getdents64(fd, &mut []);
    }
    let Some(output) = user_buffer(address, length, true) else {
        return -14;
    };
    // SAFETY: The full output lies in writable user memory.
    super::fs::getdents64(fd, unsafe {
        core::slice::from_raw_parts_mut(output, length)
    })
}

fn timerfd_spec(number: u64, [fd, second, third, fourth, ..]: [u64; 6]) -> Result<i64, i64> {
    let setting = number == 286;
    let output = if setting { fourth } else { second };
    let output = if setting && output == 0 {
        None
    } else {
        Some(user_buffer(output, size_of::<[i64; 4]>(), true).ok_or(-errno::EFAULT)?)
    };
    let new = if setting {
        let input = user_buffer(third, size_of::<[i64; 4]>(), false).ok_or(-errno::EFAULT)?;
        // SAFETY: The complete input structure is in readable userspace.
        Some((second, unsafe { input.cast::<[i64; 4]>().read_unaligned() }))
    } else {
        None
    };
    let spec = super::fs::timer_spec(fd, new)?;
    if let Some(output) = output {
        // SAFETY: The current task's complete output range was validated above.
        unsafe { output.cast::<[i64; 4]>().write_unaligned(spec) };
    }
    Ok(0)
}

fn clock_gettime(clock: u64, address: u64) -> i64 {
    let time = match super::clock::gettime(clock) {
        Ok(time) => time,
        Err(error) => return error,
    };
    let Some(output) = user_buffer(address, size_of::<[i64; 2]>(), true) else {
        return -14;
    };
    // SAFETY: The validated user range can receive both timespec fields.
    unsafe { output.cast::<[i64; 2]>().write_unaligned(time) };
    0
}

fn read_clock(frame: &mut SyscallFrame) -> i64 {
    const READS_PER_YIELD: u32 = 64;
    static READ_COUNT: core::sync::atomic::AtomicU32 = core::sync::atomic::AtomicU32::new(0);

    let result = clock_gettime(frame.args[0], frame.args[1]);
    // Clock polling loops must let peers run, even when they never block.
    if READ_COUNT
        .fetch_add(1, core::sync::atomic::Ordering::Relaxed)
        .wrapping_add(1)
        .is_multiple_of(READS_PER_YIELD)
    {
        return schedule(frame, result);
    }
    result
}

fn getrandom(address: u64, length: u64, flags: u64) -> i64 {
    const GRND_RANDOM: u64 = 2;
    const GRND_INSECURE: u64 = 4;
    if flags & !7 != 0 || flags & (GRND_RANDOM | GRND_INSECURE) == (GRND_RANDOM | GRND_INSECURE) {
        return -errno::EINVAL;
    }
    if length == 0 {
        return 0;
    }
    let Ok(length) = usize::try_from(length) else {
        return -errno::EINVAL;
    };
    let Some(output) = user_buffer(address, length, true) else {
        return -errno::EFAULT;
    };
    // SAFETY: The checked buffer is writable and the task stays suspended.
    let output = unsafe { core::slice::from_raw_parts_mut(output, length) };
    super::random::fill(output).map_or_else(
        |error| error,
        |count| i64::try_from(count).unwrap_or(-errno::EOVERFLOW),
    )
}

fn memfd_create(address: u64, flags: u64) -> Result<i64, i64> {
    if read_path(address)?.len() > 249 {
        return Err(-errno::EINVAL);
    }
    super::fs::memfd_create(flags)
}

fn sched_getaffinity([pid, size, mask, ..]: [u64; 6]) -> Result<i64, i64> {
    let pid = pid_arg(pid);
    if pid != 0 && pid != current_tid() && pid != current_pid() {
        return Err(-errno::ESRCH);
    }
    if size < 8 {
        return Err(-errno::EINVAL);
    }
    let output = user_buffer(mask, 8, true).ok_or(-errno::EFAULT)?;
    // SAFETY: The caller supplied eight writable bytes. Only processors
    // which completed their initialization are in the affinity mask.
    unsafe {
        output
            .cast::<[u8; 8]>()
            .write(super::processors::mask().to_ne_bytes())
    };
    Ok(8)
}

fn wake_futex(address: u64, limit: u32, bitset: u32) -> u32 {
    let mut count = 0;
    // SAFETY: The run queue is owned by the sole dispatcher.
    unsafe {
        for task in &mut *addr_of_mut!(RUNNABLE) {
            if count == limit {
                break;
            }
            if task.context.id.tgid == ACTIVE.tgid
                && let Some(wait) = &mut task.context.futex
                && wait.address == address
                && !wait.woken
                && wait.bitset & bitset != 0
            {
                wait.woken = true;
                count += 1;
            }
        }
    }
    count
}

fn requeue_futex(
    source: u64,
    destination: u64,
    wake_limit: i32,
    move_limit: i32,
    comparison: Option<(*const u8, u32)>,
) -> Result<i64, i64> {
    if !destination.is_multiple_of(4) || wake_limit < 0 || move_limit < 0 {
        return Err(-errno::EINVAL);
    }
    user_buffer(destination, 4, false).ok_or(-errno::EFAULT)?;
    if let Some((word, expected)) = comparison {
        // SAFETY: The caller validated the source word and the CPU owns dispatch.
        if unsafe { word.cast::<u32>().read_unaligned() } != expected {
            return Err(-errno::EAGAIN);
        }
    }
    let woken = wake_futex(source, wake_limit.unsigned_abs(), u32::MAX);
    let mut moved = 0;
    // SAFETY: The sole dispatcher owns the run queue throughout wake and requeue.
    unsafe {
        for task in &mut *addr_of_mut!(RUNNABLE) {
            if moved == move_limit {
                break;
            }
            if task.context.id.tgid == ACTIVE.tgid
                && let Some(wait) = &mut task.context.futex
                && wait.address == source
                && !wait.woken
            {
                wait.address = destination;
                moved += 1;
            }
        }
    }
    Ok(i64::from(woken) + i64::from(moved))
}

fn futex_clock(clock: u64) -> Result<i128, i64> {
    let [seconds, nanos] = super::clock::gettime(clock)?;
    Ok(i128::from(seconds) * 1_000_000_000 + i128::from(nanos))
}

fn futex(frame: &mut SyscallFrame) -> Result<i64, i64> {
    let [
        address,
        operation,
        value,
        timeout,
        destination,
        requested_mask,
    ] = frame.args;
    if !address.is_multiple_of(4) {
        return Err(-errno::EINVAL);
    }
    let word = user_buffer(address, 4, false).ok_or(-errno::EFAULT)?;
    let low_word = |word| u32::try_from(word & u64::from(u32::MAX)).unwrap_or(0);
    let value = low_word(value);
    let operation = u64::from(low_word(operation));
    let command = operation & !(128 | 256);
    let bitset = if matches!(command, 9 | 10) {
        let mask = low_word(requested_mask);
        if mask == 0 {
            return Err(-errno::EINVAL);
        }
        mask
    } else {
        u32::MAX
    };
    let clock = if operation & 256 == 0 {
        kernel_core::abi::clock_id::CLOCK_MONOTONIC
    } else if command == 9 {
        kernel_core::abi::clock_id::CLOCK_REALTIME
    } else {
        return Err(-errno::ENOSYS);
    };
    match command {
        1 | 10 => return Ok(i64::from(wake_futex(address, value, bitset))),
        3 | 4 => {
            return requeue_futex(
                address,
                destination,
                i32::from_ne_bytes(value.to_ne_bytes()),
                pid_arg(timeout),
                (command == 4).then_some((word, low_word(requested_mask))),
            );
        }
        0 | 9 => {}
        // musl probes FUTEX_LOCK_PI before enabling priority inheritance.
        // Report the unsupported capability so callers can use ordinary mutexes.
        6 => return Err(-errno::EOPNOTSUPP),
        _ => return Err(-errno::ENOSYS),
    }
    // SAFETY: The dispatcher exclusively owns the active wait record.
    unsafe {
        if let Some(wait) = FUTEX_WAIT {
            if wait.woken {
                FUTEX_WAIT = None;
                return Ok(0);
            }
        } else {
            if word.cast::<u32>().read_unaligned() != value {
                return Err(-errno::EAGAIN);
            }
            let deadline = if timeout == 0 {
                None
            } else {
                let ts = user_buffer(timeout, 16, false).ok_or(-errno::EFAULT)?;
                let [seconds, nanos] = ts.cast::<[i64; 2]>().read_unaligned();
                if seconds < 0 || !(0..1_000_000_000).contains(&nanos) {
                    return Err(-errno::EINVAL);
                }
                let duration = i128::from(seconds) * 1_000_000_000 + i128::from(nanos);
                Some(if command == 0 {
                    monotonic_ns()? + duration
                } else {
                    duration
                })
            };
            FUTEX_WAIT = Some(FutexWait {
                address,
                bitset,
                deadline,
                clock,
                woken: false,
            });
        }
        loop {
            if has_deliverable_signal() {
                FUTEX_WAIT = None;
                return Err(-errno::EINTR);
            }
            if let Some(wait) = FUTEX_WAIT
                && let Some(deadline) = wait.deadline
                && futex_clock(wait.clock)? >= deadline
            {
                FUTEX_WAIT = None;
                return Err(-errno::ETIMEDOUT);
            }
            if (*addr_of_mut!(VFORK_PARENT)).is_none() && !(*addr_of_mut!(RUNNABLE)).is_empty() {
                READINESS_RESTART = true;
                frame.instruction -= 2;
                return Ok(schedule(frame, 202));
            }
            core::hint::spin_loop();
        }
    }
}

fn leave_thread(frame: &mut SyscallFrame, group_exit: bool) -> Option<i64> {
    // SAFETY: Switching and removing contexts is exclusive to this dispatcher.
    unsafe {
        let group = ACTIVE.tgid;
        let runnable = &mut *addr_of_mut!(RUNNABLE);
        if group_exit {
            runnable.retain(|task| task.context.id.tgid != group);
            return None;
        }
        if !runnable.iter().any(|task| task.context.id.tgid == group) {
            return None;
        }
        let mut next = runnable
            .pop_front()
            .unwrap_or_else(|| fail("missing runnable sibling"));
        if next.context.id.tgid != group {
            super::fs::switch_task(group, next.context.id.tgid, false);
            let image = switch_image(&mut next, runnable);
            let sibling = runnable
                .iter_mut()
                .find(|task| task.context.id.tgid == group)
                .unwrap_or_else(|| fail("missing address space owner"));
            sibling.image = Some(image);
        }
        Some(restore_context(frame, &next.context))
    }
}

fn exit_task(frame: &mut SyscallFrame, status: u64, group_exit: bool) -> i64 {
    let wait_status = i32::from(status.to_le_bytes()[0]) << 8;
    finish_task(frame, wait_status, group_exit, status)
}

pub(super) fn finish_task(
    frame: &mut SyscallFrame,
    wait_status: i32,
    group_exit: bool,
    status: u64,
) -> i64 {
    // SAFETY: The active task owns the pointer, which is checked again at exit.
    let clear_address = unsafe { CLEAR_CHILD_TID };
    if let Some(tid) = user_buffer(clear_address, 4, true) {
        // SAFETY: user_buffer checked four writable bytes.
        unsafe { tid.cast::<u32>().write_unaligned(0) };
        wake_futex(clear_address, 1, u32::MAX);
    }
    if let Some(result) = leave_thread(frame, group_exit) {
        return result;
    }
    // No sibling thread remains, so the process ends here (contract K8 count lines).
    super::gap_log::exited();
    // SAFETY: The dispatcher owns the command table and the active identity, and the process ends
    // here. The process id is copied out before the table is borrowed.
    unsafe {
        let tgid = ACTIVE.tgid;
        (*addr_of_mut!(COMMAND_LINES)).remove(&tgid);
    }
    clear_process_itimer(current_pid());
    if let Some(result) = exit_child(frame, wait_status) {
        return result;
    }
    serial("HATOS x86 kernel: /init exit=");
    serial_hex(status);
    serial("\r\n");
    super::halt()
}

fn sleep_task(
    frame: &mut SyscallFrame,
    number: i64,
    clock: u64,
    flags: u64,
    request: u64,
) -> Result<i64, i64> {
    if flags & !1 != 0 {
        return Err(-errno::EINVAL);
    }
    let absolute = flags == 1;
    let time_source = if absolute {
        clock
    } else {
        clock_id::CLOCK_MONOTONIC
    };
    // SAFETY: The deadline belongs to the active task and survives a syscall restart.
    let saved = unsafe { WAIT_DEADLINE };
    let deadline = if let Some(deadline) = saved {
        deadline
    } else {
        let input = user_buffer(request, size_of::<[i64; 2]>(), false).ok_or(-errno::EFAULT)?;
        // SAFETY: The validated user range contains both timespec fields.
        let request = unsafe { input.cast::<[i64; 2]>().read_unaligned() };
        super::clock::sleep_deadline(clock, absolute, request)?
    };
    loop {
        let remaining = deadline - super::clock::time_ns(time_source)?;
        if remaining <= 0 {
            break;
        }
        if has_deliverable_signal() {
            // SAFETY: The deadline belongs to the active task.
            unsafe { WAIT_DEADLINE = None };
            let output = if number == 35 {
                frame.args[1]
            } else {
                frame.args[3]
            };
            if !absolute && output != 0 {
                let buffer =
                    user_buffer(output, size_of::<[i64; 2]>(), true).ok_or(-errno::EFAULT)?;
                let seconds =
                    i64::try_from(remaining / 1_000_000_000).map_err(|_| -errno::EOVERFLOW)?;
                let nanos =
                    i64::try_from(remaining % 1_000_000_000).map_err(|_| -errno::EOVERFLOW)?;
                // SAFETY: The validated output contains both timespec fields.
                unsafe { buffer.cast::<[i64; 2]>().write_unaligned([seconds, nanos]) };
            }
            return Err(-errno::EINTR);
        }
        // SAFETY: Only this CPU can alter the active task and scheduler queue.
        unsafe {
            if (*addr_of_mut!(VFORK_PARENT)).is_none() && !(*addr_of_mut!(RUNNABLE)).is_empty() {
                WAIT_DEADLINE = Some(deadline);
                READINESS_RESTART = true;
                frame.instruction -= 2;
                return Ok(schedule(frame, number));
            }
        }
        core::hint::spin_loop();
    }
    // SAFETY: The deadline belongs to the active task.
    unsafe { WAIT_DEADLINE = None };
    Ok(schedule(frame, 0))
}

fn flock(frame: &mut SyscallFrame) -> Result<i64, i64> {
    use kernel_core::abi::flock_op::LOCK_NB;
    let [fd, operation, ..] = frame.args;
    let operation = u32::try_from(operation).map_err(|_| -errno::EINVAL)?;
    loop {
        match super::fs::flock(fd, operation) {
            Ok(()) => return Ok(0),
            Err(error) if error == -errno::EAGAIN && operation & LOCK_NB == 0 => {}
            Err(error) => return Err(error),
        }
        // SAFETY: Only this CPU can alter the cooperative scheduler state.
        if unsafe {
            (*addr_of_mut!(VFORK_PARENT)).is_none() && !(*addr_of_mut!(RUNNABLE)).is_empty()
        } {
            frame.instruction -= 2;
            return Ok(schedule(frame, 73));
        }
        core::hint::spin_loop();
    }
}

fn readlink(fd: Option<u64>, address: u64, output: u64, length: u64) -> Result<i64, i64> {
    let length = usize::try_from(length).map_err(|_| -errno::EINVAL)?;
    if length == 0 {
        return Err(-errno::EINVAL);
    }
    let path = read_path(address)?;
    let target = super::fs::readlink(fd, &path)?;
    let length = target.len().min(length);
    let output = user_buffer(output, length, true).ok_or(-errno::EFAULT)?;
    // SAFETY: The destination range is writable and distinct from the kernel string.
    unsafe { copy_nonoverlapping(target.as_ptr(), output, length) };
    i64::try_from(length).map_err(|_| -errno::EOVERFLOW)
}

fn readlink_call(number: u64, [first, second, third, fourth, ..]: [u64; 6]) -> i64 {
    let result = if number == 89 {
        readlink(None, first, second, third)
    } else {
        readlink(dirfd(first), second, third, fourth)
    };
    result.unwrap_or_else(|error| error)
}

fn access(number: u64, [first, second, third, fourth, ..]: [u64; 6]) -> Result<i64, i64> {
    let (directory, address, mode, flags) = if number == 21 {
        (None, first, second, 0)
    } else {
        (
            dirfd(first),
            second,
            third,
            if number == 439 { fourth } else { 0 },
        )
    };
    if mode & !7 != 0 || flags & !0x300 != 0 {
        return Err(-errno::EINVAL);
    }
    let path = read_path(address)?;
    let file = super::fs::stat_at(directory, &path, flags & 0x100 == 0)?;
    // The x86 namespace still has a single effective root identity. Root
    // must still have at least one executable mode bit on regular files.
    if mode & 1 != 0
        && file.st_mode & 0o111 == 0
        && file.st_mode & kernel_core::abi::file_mode::S_IFMT
            == kernel_core::abi::file_mode::S_IFREG
    {
        return Err(-errno::EACCES);
    }
    Ok(0)
}

fn inotify_call(number: u64, [first, second, third, ..]: [u64; 6]) -> Result<i64, i64> {
    match number {
        253 => super::fs::inotify_init(0),
        254 => super::fs::inotify_add(
            first,
            &read_path(second)?,
            u32::try_from(third).map_err(|_| -errno::EINVAL)?,
        ),
        255 => super::fs::inotify_remove(first, pid_arg(second)),
        _ => super::fs::inotify_init(first),
    }
}

fn dirfd(fd: u64) -> Option<u64> {
    (fd & u64::from(u32::MAX) != 0xffff_ff9c).then_some(fd)
}

fn fcntl(fd: u64, command: u64, argument: u64) -> i64 {
    use kernel_core::abi::{
        Flock,
        fcntl::{F_GETLK, F_SETLK},
    };
    if !matches!(command, F_GETLK | F_SETLK) {
        return super::fs::fcntl(fd, command, argument);
    }
    let Some(pointer) = user_buffer(argument, 32, command == F_GETLK) else {
        return -errno::EFAULT;
    };
    // SAFETY: The user buffer contains 32 readable bytes and, for GETLK,
    // is writable. The x86-64 flock layout is little endian with padding.
    let input = unsafe { pointer.cast::<[u8; 32]>().read_unaligned() };
    let mut lock = Flock {
        l_type: i16::from_le_bytes([input[0], input[1]]),
        l_whence: i16::from_le_bytes([input[2], input[3]]),
        l_start: i64::from_le_bytes(input[8..16].try_into().unwrap()),
        l_len: i64::from_le_bytes(input[16..24].try_into().unwrap()),
        l_pid: i32::from_le_bytes(input[24..28].try_into().unwrap()),
    };
    if let Err(error) = super::fs::record_lock(fd, command, &mut lock) {
        return error;
    }
    if command == F_GETLK {
        let mut output = [0_u8; 32];
        output[0..2].copy_from_slice(&lock.l_type.to_le_bytes());
        output[2..4].copy_from_slice(&lock.l_whence.to_le_bytes());
        output[8..16].copy_from_slice(&lock.l_start.to_le_bytes());
        output[16..24].copy_from_slice(&lock.l_len.to_le_bytes());
        output[24..28].copy_from_slice(&lock.l_pid.to_le_bytes());
        // SAFETY: The GETLK user buffer was validated for a 32-byte write.
        unsafe { pointer.cast::<[u8; 32]>().write_unaligned(output) };
    }
    0
}

fn openat([directory, address, flags, mode, ..]: [u64; 6]) -> Result<i64, i64> {
    let path = read_path(address)?;
    Ok(super::fs::open(
        dirfd(directory),
        &path,
        flags,
        masked_creation_mode(mode),
    ))
}

extern "sysv64" fn dispatch_syscall(number: u64, frame: *mut SyscallFrame) -> i64 {
    parallel::rendezvous();
    // SAFETY: The entry shim saved a complete, aligned frame on the kernel stack.
    let frame = unsafe { &mut *frame };
    // SAFETY: This syscall has entered, so it no longer has a pending restart.
    unsafe { READINESS_RESTART = false };
    super::fs::poll_periodic();
    super::net::poll_periodic();
    #[cfg(feature = "x86-hardware")]
    super::hda::poll();
    // Contract K8: copy the arguments and thread only when the diagnostic option is on.
    let logged = super::gap_log::enabled().then_some((frame.args, current_tid()));
    let result = dispatch(frame, number);
    if let Some((args, tid)) = logged {
        super::gap_log::observe(number, args, result, tid, read_path_bytes);
    }
    let result = deliver_pending(frame, result);
    end_temporary_mask();
    result
}

fn deliver_pending(frame: &mut SyscallFrame, mut result: i64) -> i64 {
    loop {
        discard_ignored_unblocked();
        let control = pending_control_signal();
        // SAFETY: A scheduled readiness syscall must see EINTR on reentry.
        if unsafe { READINESS_RESTART } && control != Some(SIGKILL) {
            return result;
        }
        let signal = if let Some(signal) = control {
            signal
        } else if alarm_due() {
            SIGALRM
        } else if child_signal_due() {
            SIGCHLD
        } else {
            return result;
        };
        match deliver_signal(frame, result, signal) {
            Ok(()) => return result,
            Err(signal) => {
                // HATOS: K26. The signal ends the process, so it writes the process's failure record.
                super::signal::log_signal_death(frame, u8::try_from(signal).unwrap_or(0));
                result = finish_task(frame, signal, true, u64::try_from(signal).unwrap());
            }
        }
    }
}

/// Version text that `uname` reports.
const KERNEL_VERSION: &str = "HATOS-kernel 0.1.0 (x86_64-rust)";

fn uname(address: u64) -> i64 {
    let bytes = kernel_core::abi::UtsName::hatos(KERNEL_VERSION, "x86_64").as_bytes();
    let Some(output) = user_buffer(address, bytes.len(), true) else {
        return -errno::EFAULT;
    };
    // SAFETY: The checked user range is writable for the complete structure.
    unsafe { core::ptr::copy_nonoverlapping(bytes.as_ptr(), output, bytes.len()) };
    0
}

/// `sysinfo` (Linux x86-64 layout, 112 bytes): the frame pool's total and free bytes in `totalram`
/// and `freeram`, with `mem_unit` of 1. Every other field is zero.
fn sysinfo(address: u64) -> i64 {
    let (total, free) = super::lazy::memory_bytes();
    let mut info = [0_u8; 112];
    info[32..40].copy_from_slice(&total.to_le_bytes());
    info[40..48].copy_from_slice(&free.to_le_bytes());
    info[104..108].copy_from_slice(&1_u32.to_le_bytes());
    let Some(output) = user_buffer(address, info.len(), true) else {
        return -errno::EFAULT;
    };
    // SAFETY: The checked user range is writable for the complete structure.
    unsafe { core::ptr::copy_nonoverlapping(info.as_ptr(), output, info.len()) };
    0
}

fn notification_call(number: u64, args: [u64; 6]) -> Result<i64, i64> {
    match number {
        282 | 289 => signalfd_call(number, args),
        283 | 290 => super::fs::notification_create(number, args[0], args[1]),
        _ => timerfd_spec(number, args),
    }
}

fn dispatch(frame: &mut SyscallFrame, number: u64) -> i64 {
    let args = frame.args;
    if matches!(number, 0 | 1 | 19 | 20 | 42..=47 | 49 | 51 | 52 | 54 | 288)
        && let Some(nonblocking) = super::fs::inet_nonblocking(args[0])
    {
        return inet_task(number, frame, nonblocking);
    }
    match number {
        0 | 19 => read_task(i64::try_from(number).unwrap_or(0), frame),
        1 | 17 | 18 | 77 => file_io(number, &args),
        2 => read_path(args[0]).map_or_else(
            |error| error,
            |path| super::fs::open(None, &path, args[1], masked_creation_mode(args[2])),
        ),
        3 => super::fs::close(args[0]),
        4 => stat_path(args[0], args[1], true),
        5 => stat_to_user(args[1], super::fs::fstat(args[0])),
        6 => stat_path(args[0], args[1], false),
        137 | 138 => statfs_call(number, args[0], args[1]),
        282 | 283 | 286 | 287 | 289 | 290 => {
            notification_call(number, args).unwrap_or_else(|error| error)
        }
        253..=255 | 294 => inotify_call(number, args).unwrap_or_else(|error| error),
        262 => newfstatat(&args),
        41..=43 | 49..=51 | 54 | 55 | 288 => unix_socket_call(number, &args),
        44 => sendto(&args),
        45 => recvfrom_task(frame),
        48 => super::fs::shutdown(args[0], pid_arg(args[1])),
        46 => send_message(args[0], args[1], args[2]).unwrap_or_else(|error| error),
        47 => recvmsg_task(frame),
        22 => descriptor_pair(args[0], || super::fs::pipe(0)),
        293 => descriptor_pair(args[0], || super::fs::pipe(args[1])),
        53 => descriptor_pair(args[3], || {
            super::fs::socketpair(args[0], args[1], args[2], socket_credentials())
        }),
        72 => fcntl(args[0], args[1], args[2]),
        73 => flock(frame).unwrap_or_else(|error| error),
        74 | 75 => super::fs::sync_file(args[0]),
        89 | 267 => readlink_call(number, args),
        83 => mkdir(None, args[0], args[1]),
        79 => getcwd(args[0], args[1]),
        80 => read_path(args[0]).map_or_else(|error| error, |path| super::fs::chdir(&path)),
        82 | 264 => rename_call(number, args),
        86 | 88 | 265 | 266 => link_call(number, args).map_or_else(|e| e, |()| 0),
        95 => super::fs::umask(args[0]),
        96 => gettimeofday(args[0], args[1]).unwrap_or_else(|error| error),
        251 => ioprio_set(args[0], args[1], args[2]).unwrap_or_else(|error| error),
        252 => ioprio_get(args[0], args[1]).unwrap_or_else(|error| error),
        260 => fchownat(args),
        285 => super::fs::fallocate(args[0], args[1] as u32, args[2] as i64, args[3] as i64),
        280 => utimensat(args).map_or_else(|e| e, |()| 0),
        84 | 87 | 263 => unlink_call(number, args),
        90 => read_path(args[0]).map_or_else(
            |error| error,
            |path| super::fs::chmod(&path, u32::try_from(args[1] & 0o7777).unwrap_or(0)),
        ),
        91 => super::fs::fchmod(args[0], u32::try_from(args[1] & 0o7777).unwrap_or(0)),
        93 => super::fs::fchown(
            args[0],
            pid_arg(args[1]).cast_unsigned(),
            pid_arg(args[2]).cast_unsigned(),
        ),
        165 => mount(&args),
        166 => read_path(args[0])
            .and_then(|path| super::fs::umount(&path, args[1]))
            .map_or_else(|error| error, |()| 0),
        155 => read_path(args[0])
            .and_then(|new_root| super::fs::pivot_root(&new_root, &read_path(args[1])?))
            .map_or_else(|error| error, |()| 0),
        81 => super::fs::fchdir(args[0]).map_or_else(|error| error, |()| 0),
        258 => mkdir(dirfd(args[0]), args[1], args[2]),
        217 => getdents64(args[0], args[1], args[2]),
        228 => read_clock(frame),
        24 => schedule(frame, 0),
        204 => sched_getaffinity(args).unwrap_or_else(|error| error),
        35 => sleep_task(frame, 35, clock_id::CLOCK_MONOTONIC, 0, args[0])
            .unwrap_or_else(|error| error),
        230 => sleep_task(frame, 230, args[0], args[1], args[2]).unwrap_or_else(|error| error),
        257 => openat(args).unwrap_or_else(|error| error),
        16 => ioctl(args[0], args[1], args[2]),
        7 | 271 => poll_task(frame, number).unwrap_or_else(|error| error),
        291 => super::fs::epoll_create(args[0]),
        318 => getrandom(args[0], args[1], args[2]),
        319 => memfd_create(args[0], args[1]).unwrap_or_else(|error| error),
        233 => epoll_control(&args).unwrap_or_else(|error| error),
        232 | 281 | 441 => epoll_wait_task(number, frame).unwrap_or_else(|error| error),
        8 => super::fs::seek(args[0], args[1], args[2]),
        9 => mmap(&args),
        25 => mremap(&args).unwrap_or_else(|error| error),
        28 => madvise(args[0], args[1], args[2]).unwrap_or_else(|error| error),
        10 => mprotect(args[0], args[1], args[2]).unwrap_or_else(|error| error),
        11 => munmap(args[0], args[1]).unwrap_or_else(|error| error),
        12 => brk(args[0]),
        13 => sigaction(&args),
        14 => sigprocmask(&args),
        15 => super::signal::return_from_handler(frame),
        127 => rt_sigpending(args[0], args[1]).unwrap_or_else(|error| error),
        128 => rt_sigtimedwait(frame).unwrap_or_else(|error| error),
        130 => sigsuspend(frame).unwrap_or_else(|error| error),
        34 => pause_task(frame).unwrap_or_else(|error| error),
        131 => sigaltstack(args[0], args[1], frame.stack).unwrap_or_else(|error| error),
        36 => getitimer_call(args[0], args[1]).unwrap_or_else(|error| error),
        37 => alarm_call(pid_arg(args[0]).cast_unsigned()).unwrap_or_else(|error| error),
        38 => setitimer_call(args[0], args[1], args[2]).unwrap_or_else(|error| error),
        20 => writev(args[0], args[1], args[2]).unwrap_or_else(|error| error),
        328 => pwritev2(&args).unwrap_or_else(|error| error),
        21 | 269 | 439 => access(number, args).unwrap_or_else(|error| error),
        32 => super::fs::fcntl(args[0], kernel_core::abi::fcntl::F_DUPFD, 0),
        33 => super::fs::dup2(args[0], args[1]),
        39 => i64::from(current_pid()),
        63 => uname(args[0]),
        99 => sysinfo(args[0]),
        186 => i64::from(current_tid()),
        // SAFETY: Parent identity changes only at a syscall boundary.
        110 => i64::from(unsafe { ACTIVE.parent }),
        56 => clone_child(frame),
        57 => fork_child(frame, 57, None, NewNamespaces::default()).unwrap_or_else(|error| error),
        59 => exec_child(frame).unwrap_or_else(|error| error),
        61 => wait_child(frame),
        62 => kill_task(pid_arg(args[0]), None, pid_arg(args[1])).unwrap_or_else(|error| error),
        109 => setpgid(pid_arg(args[0]), pid_arg(args[1])),
        111 | 121 | 124 => process_group_or_session(number, args[0]),
        112 => setsid(),
        60 | 231 => exit_task(frame, args[0], number == 231),
        202 => futex(frame).unwrap_or_else(|error| error),
        158 if args[0] == 0x1002 && user_buffer(args[1], 8, false).is_some() => {
            // SAFETY: Userspace requested a checked, canonical FS base.
            unsafe { write_msr(0xc000_0100, args[1]) };
            0
        }
        158 if matches!(args[0], thread_base::ARCH_SET_GS | thread_base::ARCH_GET_GS) => {
            gs_base::arch_prctl(args[0], args[1])
        }
        158 => -22,
        218 => {
            // SAFETY: The single CPU stores this pointer for revalidation at exit.
            unsafe { CLEAR_CHILD_TID = args[0] };
            i64::from(current_tid())
        }
        187 => readahead(args[0]),
        324 => membarrier(&args),
        95 => umask(args[0]),
        98 => getrusage(args[0], args[1]).unwrap_or_else(|error| error),
        140 => getpriority(args[0], args[1]).unwrap_or_else(|error| error),
        141 => setpriority(args[0], args[1], args[2]).unwrap_or_else(|error| error),
        229 => clock_getres(args[0], args[1]).unwrap_or_else(|error| error),
        247 => waitid_task(frame).unwrap_or_else(|error| error),
        _ => remaining_syscall(number, args),
    }
}

/// `umask` (95, contract K21): stores the low nine bits of the request and returns the old mask.
fn umask(requested: u64) -> i64 {
    // SAFETY: The dispatcher owns the active identity.
    unsafe {
        let previous = ACTIVE.umask;
        ACTIVE.umask = resource::umask_from_request(requested);
        i64::from(previous)
    }
}

/// The mode a new file or directory is created with, after the active process's `umask`.
fn masked_creation_mode(mode: u64) -> u64 {
    // SAFETY: The dispatcher owns the active identity.
    resource::creation_mode(mode, unsafe { ACTIVE.umask })
}

/// `getrusage` (98, contract K21). HATOS keeps no CPU or fault accounting yet, so every field
/// is zero. The `who` values are checked as Linux checks them.
fn getrusage(who: u64, output: u64) -> Result<i64, i64> {
    let include_children = resource::rusage_who(pid_arg(who)).ok_or(-errno::EINVAL)?;
    let output = user_buffer(output, size_of::<RUsage>(), true).ok_or(-errno::EFAULT)?;
    let usage = resource::CpuAccounting::default().to_rusage(include_children);
    // SAFETY: The checked buffer holds one `struct rusage`.
    unsafe { output.cast::<RUsage>().write_unaligned(usage) };
    Ok(0)
}

/// The identities of the live tasks: the caller first, then a parent that waits for a `vfork`
/// child, then the queued tasks. The nice values come from these, and `/proc` (contract K27) reads
/// the live processes from them.
fn live_identities() -> Vec<Identity> {
    // SAFETY: Only the synchronous dispatcher reads and changes the active and queued tasks.
    unsafe {
        let mut ids = alloc::vec![ACTIVE];
        if let Some(parent) = &*addr_of_mut!(VFORK_PARENT) {
            ids.push(parent.id);
        }
        ids.extend((*addr_of_mut!(RUNNABLE)).iter().map(|task| task.context.id));
        ids
    }
}

/// Whether task `id` is one that `which` and `who` name. Zero names the caller's own process,
/// process group or user.
fn priority_target(which: u64, who: i32, caller: &Identity, id: &Identity) -> bool {
    match which {
        prio::PRIO_PROCESS => id.pid == if who == 0 { caller.pid } else { who },
        prio::PRIO_PGRP => id.group == if who == 0 { caller.group } else { who },
        _ => {
            id.credentials.uid
                == if who == 0 {
                    caller.credentials.uid
                } else {
                    who.cast_unsigned()
                }
        }
    }
}

/// `getpriority` (140, contract K21). The raw system call returns `20 - nice` for the task with
/// the highest priority that `which` and `who` name, and ESRCH when none exists.
fn getpriority(which: u64, who: u64) -> Result<i64, i64> {
    if !resource::priority_which_valid(which) {
        return Err(-errno::EINVAL);
    }
    let who = pid_arg(who);
    let ids = live_identities();
    let caller = ids[0];
    ids.iter()
        .filter(|id| priority_target(which, who, &caller, id))
        .map(|id| resource::nice_to_linux_getpriority(id.nice))
        .max()
        .ok_or(-errno::ESRCH)
}

/// `setpriority` (141, contract K21). The nice value is checked for every task that `which` and
/// `who` name, with the rules of `validate_setpriority`, before any of them changes. The value
/// is stored, and the scheduler does not use it yet.
fn setpriority(which: u64, who: u64, nice: u64) -> Result<i64, i64> {
    if !resource::priority_which_valid(which) {
        return Err(-errno::EINVAL);
    }
    let who = pid_arg(who);
    let requested = pid_arg(nice);
    let ids = live_identities();
    let caller = ids[0];
    let privileged = current_credentials().is_privileged(kernel_core::cred::CAP_SYS_NICE);
    let mut updates = Vec::new();
    for id in ids
        .iter()
        .filter(|id| priority_target(which, who, &caller, id))
    {
        let next = resource::validate_setpriority(
            id.nice,
            requested,
            caller.credentials.euid,
            id.credentials.uid,
            id.credentials.euid,
            privileged,
        )?;
        updates.push((id.pid, next));
    }
    if updates.is_empty() {
        return Err(-errno::ESRCH);
    }
    // SAFETY: Only the synchronous dispatcher changes the active and queued tasks.
    unsafe {
        for (pid, value) in updates {
            if ACTIVE.pid == pid {
                ACTIVE.nice = value;
            }
            if let Some(parent) = (*addr_of_mut!(VFORK_PARENT)).as_mut()
                && parent.id.pid == pid
            {
                parent.id.nice = value;
            }
            for task in (*addr_of_mut!(RUNNABLE)).iter_mut() {
                if task.context.id.pid == pid {
                    task.context.id.nice = value;
                }
            }
        }
    }
    Ok(0)
}

/// `clock_getres` (229, contract K21): one nanosecond for each clock that `clock_gettime` reads.
fn clock_getres(clock: u64, output: u64) -> Result<i64, i64> {
    let resolution = super::clock::resolution(clock)?;
    if output == 0 {
        return Ok(0);
    }
    let output = user_buffer(output, size_of::<[i64; 2]>(), true).ok_or(-errno::EFAULT)?;
    // SAFETY: The checked buffer holds one `struct timespec`.
    unsafe { output.cast::<[i64; 2]>().write_unaligned(resolution) };
    Ok(0)
}

/// `waitid` (247, contract K21). It selects children as `wait4` does, and reports one that has
/// exited. A child that stopped or continued is not reported: HATOS does not track stops, which
/// is also how `wait4` treats `WUNTRACED`.
fn waitid_task(frame: &mut SyscallFrame) -> Result<i64, i64> {
    const WAITID: i64 = 247;
    let [idtype, id, info, options, usage, _] = frame.args;
    if !jobctl::waitid_options_valid(options) {
        return Err(-errno::EINVAL);
    }
    let flags = jobctl::WaitEventFlags::from_waitid_options(options)?;
    let pid = jobctl::waitid_selector(idtype, id)?;
    // SAFETY: Only the synchronous dispatcher accesses this child table and the run queue.
    let caller = unsafe { ACTIVE };
    let exited = unsafe { &mut *addr_of_mut!(EXITED_CHILDREN) };
    let found = exited
        .iter()
        .position(|child| matches_child(&caller, pid, &child.id))
        .filter(|_| flags.exited);
    let Some(index) = found else {
        // SAFETY: As above.
        let live = unsafe {
            (*addr_of_mut!(RUNNABLE))
                .iter()
                .any(|task| matches_child(&caller, pid, &task.context.id))
        };
        if !live {
            return Err(-errno::ECHILD);
        }
        if flags.wnohang {
            if info != 0 {
                let output =
                    user_buffer(info, size_of::<[u8; 128]>(), true).ok_or(-errno::EFAULT)?;
                // SAFETY: The checked buffer holds one `siginfo_t`.
                unsafe { output.write_bytes(0, size_of::<[u8; 128]>()) };
            }
            return Ok(0);
        }
        // Reenter waitid once this task is rescheduled, using the saved syscall arguments.
        frame.instruction -= 2;
        return Ok(schedule(frame, WAITID));
    };
    let child = exited[index];
    let (code, status) = jobctl::wait_status_to_siginfo(child.status);
    let info_output = if info == 0 {
        None
    } else {
        Some(user_buffer(info, size_of::<[u8; 128]>(), true).ok_or(-errno::EFAULT)?)
    };
    let usage_output = if usage == 0 {
        None
    } else {
        Some(user_buffer(usage, size_of::<RUsage>(), true).ok_or(-errno::EFAULT)?)
    };
    if let Some(output) = info_output {
        let bytes = SigInfo::child(code, child.id.pid, child.id.credentials.uid, status).to_bytes();
        // SAFETY: The checked buffer holds the 128 bytes of the record.
        unsafe { output.copy_from(bytes.as_ptr(), bytes.len()) };
    }
    if let Some(output) = usage_output {
        // SAFETY: The checked buffer holds one `struct rusage`.
        unsafe { output.cast::<RUsage>().write_unaligned(RUsage::default()) };
    }
    if !flags.nowait {
        exited.remove(index);
    }
    Ok(0)
}

/// Reads the NUL-terminated string at `address`, up to `limit` bytes before the NUL. The bytes
/// are read one at a time, so no byte past the NUL is touched. An unreadable byte returns EFAULT.
fn read_user_string(address: u64, limit: usize) -> Result<Vec<u8>, i64> {
    let mut bytes = Vec::new();
    while bytes.len() < limit {
        let at = address
            .checked_add(bytes.len() as u64)
            .ok_or(-errno::EFAULT)?;
        let byte = user_buffer(at, 1, false).ok_or(-errno::EFAULT)?;
        // SAFETY: user_buffer validated this byte of the user window.
        let byte = unsafe { byte.read() };
        if byte == 0 {
            break;
        }
        bytes.push(byte);
    }
    Ok(bytes)
}

/// Ends a temporary mask that `epoll_pwait` or `rt_sigsuspend` installed, once the call has
/// returned. A restarting call keeps it. A signal frame that ran a handler has already recorded
/// the caller's mask and cleared the wait, so nothing is left to end then.
fn end_temporary_mask() {
    // SAFETY: The signal state belongs to the active thread, and this dispatcher reads it.
    unsafe {
        if READINESS_RESTART {
            return;
        }
        let pending = SIGNALS.suspended_mask;
        if let Some(mask) = pending {
            SIGNAL_MASK = mask;
            SIGNALS.suspended_mask = None;
        }
    }
}

/// `readahead(2)` (contract K10). Only the file's type is checked: nothing is prefetched, so
/// a regular file returns 0 and the errors are those of `kernel_core::advisory`.
fn readahead(fd: u64) -> i64 {
    match advisory::readahead_result(super::fs::fstat(fd).map(|stat| stat.st_mode)) {
        Ok(value) => value,
        Err(error) => error,
    }
}

/// `membarrier(2)` (contract K10). `dispatch_syscall` has already parked every sibling thread
/// that runs on another CPU (`parallel::rendezvous`), so the fence below orders this process's
/// memory against all of its threads before the call returns.
fn membarrier(args: &[u64; 6]) -> i64 {
    // SAFETY: The dispatcher is the only reader and writer of the active identity.
    let registration = unsafe { ACTIVE.membarrier };
    // `int cmd` and `unsigned int flags` are 32-bit arguments; the upper halves are ignored.
    let command = u64::from(args[0] as u32);
    let flags = u64::from(args[1] as u32);
    match advisory::membarrier(command, flags, registration) {
        Ok(outcome) => {
            // SAFETY: As above.
            unsafe { ACTIVE.membarrier = outcome.registration };
            if outcome.fence {
                // SAFETY: A full fence has no operands and touches no memory.
                unsafe { asm!("mfence", options(nostack, preserves_flags)) };
            }
            outcome.value
        }
        Err(error) => error,
    }
}

pub(super) fn descriptor_limit() -> u64 {
    // SAFETY: Only the dispatcher owns the active task limits.
    unsafe { ACTIVE.nofile[0] }
}

/// `RLIMIT_STACK` (contract K5). The soft limit starts at 8 MiB and the hard limit is unlimited,
/// as on Linux. A request sets both limits, lowers either one, or raises the hard limit with
/// `CAP_SYS_RESOURCE`. The soft limit bounds the growth of the main-thread stack from the next fault.
fn stack_resource_limit(new: u64, old: u64) -> Result<i64, i64> {
    // SAFETY: Only the dispatcher accesses the active task limits.
    let previous = unsafe { ACTIVE.stack };
    let next = if new == 0 {
        None
    } else {
        let input = user_buffer(new, 16, false).ok_or(-errno::EFAULT)?;
        // SAFETY: Both consecutive u64 values are readable.
        let limits = unsafe { input.cast::<[u64; 2]>().read_unaligned() };
        if limits[0] > limits[1] {
            return Err(-errno::EINVAL);
        }
        if limits[1] > previous[1]
            && !current_credentials().is_privileged(kernel_core::cred::CAP_SYS_RESOURCE)
        {
            return Err(-errno::EPERM);
        }
        Some(limits)
    };
    if old != 0 {
        let output = user_buffer(old, 16, true).ok_or(-errno::EFAULT)?;
        // SAFETY: The checked output holds both limits.
        unsafe { output.cast::<[u64; 2]>().write_unaligned(previous) };
    }
    if let Some(next) = next {
        // SAFETY: Only the dispatcher changes the active task limits.
        unsafe { ACTIVE.stack = next };
    }
    Ok(0)
}

/// The soft `RLIMIT_STACK` of the active process. It bounds how far the main-thread stack may grow
/// (contract K5).
pub(super) fn stack_soft_limit() -> u64 {
    // SAFETY: The fault and dispatch paths on this CPU are the only readers of the active limits.
    unsafe { ACTIVE.stack[0] }
}

fn fd_resource_limit(
    number: u64,
    [first, second, third, fourth, ..]: [u64; 6],
) -> Result<i64, i64> {
    const RLIMIT_STACK: u64 = 3;
    let (resource, new, old) = match number {
        97 if second != 0 => (first, 0, second),
        160 if second != 0 => (first, second, 0),
        97 | 160 => return Err(-errno::EFAULT),
        _ if first == 0 || pid_arg(first) == current_pid() => (second, third, fourth),
        _ => return Err(-errno::ESRCH),
    };
    if resource == RLIMIT_STACK {
        return stack_resource_limit(new, old);
    }
    if resource != 7 {
        return Err(-errno::EINVAL);
    }
    // SAFETY: Only the dispatcher accesses the active task limits.
    let previous = unsafe { ACTIVE.nofile };
    let next = if new == 0 {
        None
    } else {
        let input = user_buffer(new, 16, false).ok_or(-errno::EFAULT)?;
        // SAFETY: Both consecutive u64 values are readable.
        let limits = unsafe { input.cast::<[u64; 2]>().read_unaligned() };
        if limits[0] > limits[1] {
            return Err(-errno::EINVAL);
        }
        if limits[1] > super::fs::FD_LIMIT
            || (limits[1] > previous[1]
                && !current_credentials().is_privileged(kernel_core::cred::CAP_SYS_RESOURCE))
        {
            return Err(-errno::EPERM);
        }
        Some(limits)
    };
    if old != 0 {
        let output = user_buffer(old, 16, true).ok_or(-errno::EFAULT)?;
        // SAFETY: The checked output holds both limits.
        unsafe { output.cast::<[u64; 2]>().write_unaligned(previous) };
    }
    if let Some(next) = next {
        // SAFETY: Only the dispatcher changes the active task limits.
        unsafe { ACTIVE.nofile = next };
    }
    Ok(0)
}

fn remaining_syscall(number: u64, args: [u64; 6]) -> i64 {
    let result = match number {
        92 | 94 => read_path(args[0]).and_then(|path| {
            super::fs::chown(
                None,
                &path,
                pid_arg(args[1]).cast_unsigned(),
                pid_arg(args[2]).cast_unsigned(),
                number == 92,
            )
            .map(|()| 0)
        }),
        // Resident RAM backing and the absence of swap keep all user pages locked.
        200 => kill_task(current_pid(), Some(pid_arg(args[0])), pid_arg(args[1])),
        234 => kill_task(pid_arg(args[0]), Some(pid_arg(args[1])), pid_arg(args[2])),
        157 => process_prctl(args),
        272 => process_unshare(args),
        125 | 126 => process_capabilities(number, args),
        97 | 160 | 302 => fd_resource_limit(number, args),
        151 if args[0] & 3 != 0 && args[0] & !7 == 0 => Ok(0),
        151 => Err(-errno::EINVAL),
        152 => Ok(0),
        105 | 106 | 113 | 114 | 116 | 117 | 119 | 122 | 123 => credentials_update(number, args),
        _ => credentials_query(number, args),
    };
    match result {
        Ok(value) => value,
        Err(error) => {
            if error == -errno::ENOSYS {
                serial("HATOS x86 kernel: syscall unimplemented=");
                serial_hex(number);
                serial("\r\n");
            }
            error
        }
    }
}

/// Backs a demand-paged kernel page, or a page of the user window whose
/// backing page had no frame yet. Returns false for any other page fault,
/// which the caller then delivers as a signal or halts on.
/// Whether `address` lies in the user window or in a region backed on demand. Any other
/// address is unmapped to the process, whatever the P bit of the hardware error code says:
/// the kernel's own low mappings are present but supervisor-only (contract K1, `SEGV_MAPERR`).
pub(super) fn user_address(address: u64) -> bool {
    let address = address as usize;
    (USER_BASE..USER_BASE + USER_SIZE).contains(&address) || super::lazy::contains(address)
}

pub(super) fn resolve_page_fault(address: u64, code: u64) -> vm::FaultOutcome {
    if code & 4 != 0 {
        parallel::rendezvous();
    }
    let address = address as usize;
    let (present, write) = (code & 1 != 0, code & 2 != 0);
    if super::lazy::contains(address) {
        // The lazy region is the kernel's own memory, and this CPU owns its tables.
        if !present {
            super::lazy::resolve(address as *const u8);
            return vm::FaultOutcome::Resolved;
        }
        return if write && super::lazy::copy_on_write(address) {
            vm::FaultOutcome::Resolved
        } else {
            vm::FaultOutcome::Segv
        };
    }
    if vm::in_window(address) {
        // The active space is the one the faulting thread runs in, and only this CPU changes it.
        return active().fault(address, write, present);
    }
    vm::FaultOutcome::Segv
}

pub(super) extern "sysv64" fn fault(vector: u64, code: u64, pc: u64) -> ! {
    serial("HATOS x86 kernel: exception vector=");
    serial_hex(vector);
    serial(" code=");
    serial_hex(code);
    serial(" pc=");
    serial_hex(pc);
    if vector == 14 {
        let address: u64;
        // SAFETY: CR2 holds the linear address of this page fault.
        unsafe { asm!("mov {}, cr2", out(reg) address, options(nomem, nostack, preserves_flags)) };
        serial(" address=");
        serial_hex(address);
    }
    serial(" pid=");
    serial_hex(u64::try_from(current_pid()).unwrap_or(0));
    serial("\r\n");
    super::halt()
}
