//! One active address space, serialized kernel dispatch and parallel user threads.
use super::{DescriptorTable, FOUR_GIB, IDT, fail, serial, serial_hex};
use alloc::{
    collections::{BTreeMap, VecDeque},
    string::String,
    vec::Vec,
};
use core::{
    arch::{asm, naked_asm},
    mem::MaybeUninit,
    ptr::{addr_of_mut, copy_nonoverlapping},
};
use kernel_core::abi::{auxv, clock_id};
use kernel_core::{
    abi::{CMsgHdr, IoVec, MsgHdr, StatFs, UCred, errno, sock},
    elf::ElfImage,
};

/// Start of the user window and end of the identity map, so also the highest
/// physical address the kernel can use: 256 GiB for the desktop profiles.
pub(super) const USER_BASE: usize = if cfg!(feature = "x86-desktop-memory") {
    64 * FOUR_GIB
} else {
    FOUR_GIB
};
pub(super) const USER_SIZE: usize = if cfg!(feature = "x86-desktop-memory") {
    768 * 1024 * 1024
} else {
    64 * 1024 * 1024
};
const BRK_BASE: usize = if cfg!(feature = "x86-desktop-memory") {
    744 * 1024 * 1024
} else {
    48 * 1024 * 1024
};
const STACK_SIZE: usize = 256 * 1024;
const PAGE_SIZE: usize = 4096;
const HUGE_PAGE_SIZE: usize = 2 * 1024 * 1024;
const NX: u64 = 1 << 63;
const PRESENT: u64 = 1;
const WRITE: u64 = 2;
const USER_ACCESS: u64 = 4;
const PAGE_COUNT: usize = USER_SIZE / PAGE_SIZE;
pub(super) const USER_LEAF_TABLES: usize = USER_SIZE / HUGE_PAGE_SIZE;

#[cfg(not(feature = "x86-desktop-memory"))]
#[repr(C, align(4096))]
struct Backing([u8; USER_SIZE]);

#[repr(C, align(16))]
struct KernelStack([u8; 32768]);

#[cfg(not(feature = "x86-desktop-memory"))]
static mut USER: Backing = Backing([0; USER_SIZE]);
#[cfg(feature = "x86-desktop-memory")]
static mut INITIAL_BACKING: *mut u8 = core::ptr::null_mut();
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

#[derive(Clone, Copy)]
pub(super) struct Entry {
    instruction: u64,
    stack: u64,
}

static mut RIGHTS: [u64; PAGE_COUNT] = [0; PAGE_COUNT];
static mut USER_PAGES: *mut u64 = core::ptr::null_mut();
static mut MAPPING_FLOOR: usize = 0;
static mut NEXT_MAPPING: usize = 0;
static mut PROGRAM_BREAK: usize = BRK_BASE;
static mut CLEAR_CHILD_TID: u64 = 0;

/// Allocates PID 1's image from the heap.
#[cfg(feature = "x86-desktop-memory")]
pub(super) fn allocate_initial_backing() {
    let layout = core::alloc::Layout::from_size_align(USER_SIZE, PAGE_SIZE)
        .unwrap_or_else(|_| fail("invalid user image layout"));
    // SAFETY: The layout is not empty. ELF loading initializes the image pages
    // and stack before installing user mappings.
    unsafe {
        let address = alloc::alloc::alloc(layout);
        if address.is_null() {
            fail("could not reserve initial userspace");
        }
        INITIAL_BACKING = address;
    }
}

/// The user page-table entry for a backing page: empty until the page has a
/// frame, so the first access faults and `page_fault_handler` fills it in.
fn user_entry(walker: &mut super::lazy::Walker, pointer: *const u8, flags: u64) -> u64 {
    if flags == 0 {
        return 0;
    }
    // A shared file page stays read-only until a write fault copies it.
    walker.lookup(pointer).map_or(0, |(physical, shared)| {
        physical | if shared { flags & !WRITE } else { flags }
    })
}

/// Makes `length` bytes of kernel memory read as zero, releasing whole
/// demand-paged pages. Pages of the active user image that lose their frame
/// leave the user page tables too.
///
/// # Safety
/// The range must be writable memory that no reference covers.
unsafe fn zero_backing(pointer: *mut u8, length: usize) {
    let backing = active_backing() as usize;
    // SAFETY: Per the function contract. The user tables and backing belong to
    // the active task on this CPU.
    unsafe {
        super::lazy::zero(pointer, length, |page| {
            if !USER_PAGES.is_null() && (backing..backing + USER_SIZE).contains(&page) {
                let offset = page - backing;
                USER_PAGES.add(offset / PAGE_SIZE).write(0);
                asm!("invlpg [{}]", in(reg) USER_BASE + offset, options(nostack, preserves_flags));
            }
        });
    }
}

/// Installs the active image's pages in the user window.
pub(super) fn refresh() {
    refresh_user_pages();
}

pub(super) fn load(elf: &[u8]) -> Entry {
    let image = validate_image(elf, USER_BASE, USER_BASE + BRK_BASE)
        .unwrap_or_else(|_| fail("expected a static x86-64 ELF"));
    if image.interpreter(elf).is_some() {
        fail("expected a static /init");
    }
    install_image(elf, &image, None);
    initial_stack(&image, None, "/init", &["/init"], &[])
}

fn validate_image(elf: &[u8], base: usize, end: usize) -> Result<ElfImage, i64> {
    let image =
        kernel_core::elf::parse_with_bias(elf, kernel_core::elf::Machine::X86_64, base as u64)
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

fn install_image(elf: &[u8], image: &ElfImage, interpreter: Option<(&[u8], &ElfImage)>) {
    let backing = active_backing();
    let rights = addr_of_mut!(RIGHTS).cast::<u64>();
    // SAFETY: The dispatcher exclusively owns the active page rights table.
    unsafe {
        rights.write_bytes(0, PAGE_COUNT);
    }
    populate_segments(elf, image, backing, rights);
    let end = interpreter.map_or(image.highest_vaddr, |(elf, image)| {
        populate_segments(elf, image, backing, rights);
        image.highest_vaddr
    });
    // SAFETY: Image ranges are below the stack. Only this CPU modifies the
    // active rights table and allocation cursor.
    unsafe {
        zero_backing(backing.add(USER_SIZE - STACK_SIZE), STACK_SIZE);
        for index in (USER_SIZE - STACK_SIZE) / PAGE_SIZE..PAGE_COUNT {
            rights.add(index).write(PRESENT | USER_ACCESS | WRITE | NX);
        }
        let end = usize::try_from(end)
            .unwrap_or_else(|_| fail("ELF address exceeds native pointer width"));
        MAPPING_FLOOR = (end - USER_BASE).div_ceil(PAGE_SIZE) * PAGE_SIZE;
        NEXT_MAPPING = MAPPING_FLOOR;
        PROGRAM_BREAK = BRK_BASE;
    }
}

fn populate_segments(elf: &[u8], image: &ElfImage, backing: *mut u8, rights: *mut u64) {
    for segment in image.segments() {
        let offset = usize::try_from(segment.vaddr)
            .ok()
            .and_then(|address| address.checked_sub(USER_BASE))
            .unwrap_or_else(|| fail("ELF segment precedes bring-up address space"));
        if segment.memsz == 0 {
            continue;
        }
        // SAFETY: The common parser bounds segment file ranges and sizes, and
        // this function bounds virtual addresses within the user backing.
        unsafe {
            let end = offset + segment.memsz;
            for index in offset / PAGE_SIZE..end.div_ceil(PAGE_SIZE) {
                let page = rights.add(index);
                let previous = page.read();
                if previous == 0 {
                    zero_backing(backing.add(index * PAGE_SIZE), PAGE_SIZE);
                }
                let mut flags = PRESENT | USER_ACCESS;
                if segment.write || previous & WRITE != 0 {
                    flags |= WRITE;
                }
                if !segment.exec && (previous == 0 || previous & NX != 0) {
                    flags |= NX;
                }
                page.write(flags);
            }
            copy_nonoverlapping(
                elf.as_ptr().add(segment.offset),
                backing.add(offset),
                segment.filesz,
            );
        }
    }
}

fn initial_stack(
    image: &ElfImage,
    interpreter: Option<&ElfImage>,
    path: &str,
    argv: &[&str],
    env: &[&str],
) -> Entry {
    let backing = active_backing();
    let random = USER_SIZE - 16;
    let mut entropy = [0_u8; 16];
    let has_entropy = super::random::fill(&mut entropy) == Ok(entropy.len());
    let mut cursor = random;
    let mut push = |value: &str| {
        cursor -= value.len() + 1;
        // SAFETY: The caller bounded the combined stack strings. The cleared
        // backing supplies the trailing NUL.
        unsafe { copy_nonoverlapping(value.as_ptr(), backing.add(cursor), value.len()) };
        (USER_BASE + cursor) as u64
    };
    let filename = push(path);
    let mut words = Vec::with_capacity(3 + argv.len() + env.len() + 26);
    words.push(argv.len() as u64);
    words.extend(argv.iter().map(|arg| push(arg)));
    words.push(0);
    words.extend(env.iter().map(|arg| push(arg)));
    words.push(0);
    let credentials = current_credentials();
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
        // SAFETY: The top sixteen bytes are reserved for AT_RANDOM.
        unsafe { copy_nonoverlapping(entropy.as_ptr(), backing.add(random), entropy.len()) };
    }
    words.extend([0, 0]);
    let bytes = size_of_val(words.as_slice());
    let rsp = (cursor - bytes) & !15;
    // SAFETY: Stack strings and words fit in the reserved stack.
    unsafe {
        copy_nonoverlapping(words.as_ptr().cast::<u8>(), backing.add(rsp), bytes);
    }
    Entry {
        instruction: interpreter.unwrap_or(image).entry,
        stack: (USER_BASE + rsp) as u64,
    }
}

fn refresh_user_pages() {
    let backing = active_backing();
    let rights = addr_of_mut!(RIGHTS).cast::<u64>();
    // SAFETY: This runs after paging initialization. The only active userspace
    // mappings correspond to these backing pages and per-page permissions.
    unsafe {
        let mut walker = super::lazy::Walker::new();
        for page in 0..PAGE_COUNT {
            let flags = rights.add(page).read();
            let entry = user_entry(&mut walker, backing.add(page * PAGE_SIZE), flags);
            USER_PAGES.add(page).write(entry);
        }
    }
    flush_user_translations();
}

fn flush_user_translations() {
    // SAFETY: Reload the current CR3 on the sole CPU after changing user mappings.
    unsafe {
        asm!("mov {root}, cr3", "mov cr3, {root}",
            root = out(reg) _, options(nostack, preserves_flags));
    }
}

/// Map the probe's fixed ring-3 region, with supervisor-only kernel leaves.
pub(super) unsafe fn map(root: *mut u64) {
    let backing = active_backing();
    // SAFETY: The caller allocated the identity map, one user directory and
    // USER_LEAF_TABLES pages for the private user window.
    unsafe {
        let directory = root.add(super::USER_DIRECTORY * 512);
        root.add(512 + super::IDENTITY_DIRECTORIES)
            .write(directory as u64 | 7);
        let pages = root.add(super::USER_TABLE_START * 512);
        USER_PAGES = pages;
        super::gop::init_pages(directory);
        let rights = addr_of_mut!(RIGHTS).cast::<u64>();
        for index in 0..USER_LEAF_TABLES {
            directory
                .add(index)
                .write(pages.add(index * 512) as u64 | 7);
        }
        let mut walker = super::lazy::Walker::new();
        for page in 0..PAGE_COUNT {
            let flags = rights.add(page).read();
            if flags != 0 {
                pages.add(page).write(user_entry(
                    &mut walker,
                    backing.add(page * PAGE_SIZE),
                    flags,
                ));
            }
        }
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
    unsafe {
        IDT[6] = gate(no_code_fault);
        IDT[13] = gate(protection_fault);
        IDT[14] = gate(page_fault);
    }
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
struct FloatingPointState([u8; 512]);

static mut FLOATING_POINT_STATE: FloatingPointState = FloatingPointState([0; 512]);

// Stack layout shared by the timer, system calls and AP handoff. A timer
// may interrupt any instruction, so RCX/R11 are independent of RIP/RFLAGS.
#[repr(C)]
#[derive(Clone, Copy)]
struct SyscallFrame {
    args: [u64; 6],
    r15: u64,
    r14: u64,
    r13: u64,
    r12: u64,
    rbp: u64,
    rbx: u64,
    rcx: u64,
    r11: u64,
    rax: i64,
    instruction: u64,
    cs: u64,
    flags: u64,
    stack: u64,
    ss: u64,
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
    pending_control: u64,
    control_senders: [(i32, u32); CONTROL_SIGNALS.len()],
    nofile: [u64; 2],
}

const CONTROL_SIGNALS: [u8; 5] = [1, 2, 6, 15, 34];
const SIGINT: u8 = 2;
const SIGKILL: u8 = 9;

fn control_mask(signal: u8) -> u64 {
    if signal == 0 { 0 } else { 1 << (signal - 1) }
}

const SIGALRM: u8 = 14;
const SIGCHLD: u8 = 17;
const CHILD_MASK: u64 = 1 << (SIGCHLD - 1);
const ALARM_MASK: u64 = 1 << (SIGALRM - 1);
const SECONDS_NS: i128 = 1_000_000_000;

const SA_ONSTACK: u64 = 0x0800_0000;
const SS_ONSTACK: u32 = 1;
const SS_DISABLE: u32 = 2;
const SS_AUTODISARM: u32 = 0x8000_0000;
const MIN_SIGNAL_STACK: u64 = 2048;

#[repr(C)]
#[derive(Clone, Copy)]
struct SignalStack {
    base: u64,
    flags: u32,
    padding: u32,
    size: u64,
}

impl SignalStack {
    const DISABLED: Self = Self {
        base: 0,
        flags: SS_DISABLE,
        padding: 0,
        size: 0,
    };

    fn contains(self, stack: u64) -> bool {
        stack > self.base && stack - self.base <= self.size
    }

    fn status(mut self, stack: u64) -> Self {
        if self.flags & SS_AUTODISARM == 0 && self.contains(stack) {
            self.flags |= SS_ONSTACK;
        }
        self
    }

    fn frame_address(self, current: u64, flags: u64) -> Option<u64> {
        let on_alternate = self.contains(current);
        let switch = flags & SA_ONSTACK != 0 && self.size != 0 && !on_alternate;
        let top = if switch {
            self.base.checked_add(self.size)?
        } else {
            current.checked_sub(128)?
        };
        // Return address, 304-byte ucontext and 128-byte siginfo.
        // Align for a userspace call and preserve the current stack's red zone.
        let stack = (top.checked_sub(440)? & !15).checked_sub(8)?;
        (!(switch || on_alternate) || self.contains(stack)).then_some(stack)
    }
}

#[derive(Clone, Copy)]
struct SignalReturn {
    frame: SyscallFrame,
    floating_point: FloatingPointState,
    mask: u64,
    signal_stack: SignalStack,
    result: i64,
    stack: u64,
}

#[derive(Clone, Copy)]
struct UserSignals {
    alarm_action: [u64; 4],
    child_action: [u64; 4],
    control_actions: [[u64; 4]; CONTROL_SIGNALS.len()],
    child_exit: Option<ChildNotification>,
    deadline: Option<i128>,
    saved: Option<SignalReturn>,
    stack: SignalStack,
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
    deadline: None,
    saved: None,
    stack: SignalStack::DISABLED,
};

#[derive(Clone, Copy)]
struct Context {
    id: Identity,
    frame: SyscallFrame,
    floating_point: FloatingPointState,
    fs_base: u64,
    clear_child_tid: u64,
    result: i64,
    signal_mask: u64,
    sigpipe: [u64; 4],
    signals: UserSignals,
    saved_sigbus: [u64; 4],
    saved_sigsegv: [u64; 4],
    wait_deadline: Option<i128>,
    readiness_restart: bool,
    futex: Option<FutexWait>,
}

type SharedMappings = BTreeMap<usize, super::gop::Mapping>;

struct Image {
    memory: Option<Vec<MaybeUninit<u8>>>,
    rights: Vec<u64>,
    mapping_floor: usize,
    next_mapping: usize,
    program_break: usize,
    shared: SharedMappings,
    sigbus: [u64; 4],
    sigsegv: [u64; 4],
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
    pending_control: 0,
    control_senders: [(0, 0); CONTROL_SIGNALS.len()],
    nofile: [super::fs::FD_LIMIT; 2],
};
static mut ACTIVE_MEMORY: Option<Vec<MaybeUninit<u8>>> = None;
static mut SHARED_MAPPINGS: SharedMappings = BTreeMap::new();
static mut VFORK_PARENT: Option<Context> = None;
static mut RUNNABLE: VecDeque<Task> = VecDeque::new();
static mut NEXT_PID: i32 = 2;
static mut SIGNAL_MASK: u64 = 0;
static mut SIGPIPE_ACTION: [u64; 4] = [0; 4];
static mut SIGBUS_ACTION: [u64; 4] = [0; 4];
static mut SIGSEGV_ACTION: [u64; 4] = [0; 4];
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

// COSMIC starts several services and thread pools alongside the compositor.
const PROCESS_SLOTS: usize = if cfg!(feature = "x86-desktop-memory") {
    64
} else {
    32
};
const RUNNABLE_LIMIT: usize = if cfg!(feature = "x86-cosmic-memory") {
    512
} else if cfg!(feature = "x86-desktop-memory") {
    256
} else {
    64
};
static mut EXITED_CHILDREN: [Option<ChildExit>; PROCESS_SLOTS] = [None; PROCESS_SLOTS];

fn active_backing() -> *mut u8 {
    // SAFETY: Image ownership changes only at a syscall boundary on this CPU.
    unsafe {
        (*addr_of_mut!(ACTIVE_MEMORY)).as_mut().map_or_else(
            || {
                #[cfg(feature = "x86-desktop-memory")]
                {
                    INITIAL_BACKING
                }
                #[cfg(not(feature = "x86-desktop-memory"))]
                {
                    addr_of_mut!(USER).cast::<u8>()
                }
            },
            |memory| {
                let p = memory.as_mut_ptr().cast::<u8>();
                p.add(p.align_offset(PAGE_SIZE))
            },
        )
    }
}

fn new_image() -> Result<Image, i64> {
    let mut memory = Vec::new();
    memory
        .try_reserve_exact(USER_SIZE + PAGE_SIZE)
        .map_err(|_| -errno::ENOMEM)?;
    // ELF loading, mmap and brk initialize pages before exposing them.
    memory.resize(USER_SIZE + PAGE_SIZE, MaybeUninit::uninit());
    let mut rights = Vec::new();
    rights
        .try_reserve_exact(PAGE_COUNT)
        .map_err(|_| -errno::ENOMEM)?;
    rights.resize(PAGE_COUNT, 0);
    Ok(Image {
        memory: Some(memory),
        rights,
        mapping_floor: 0,
        next_mapping: 0,
        program_break: BRK_BASE,
        shared: BTreeMap::new(),
        sigbus: [0; 4],
        sigsegv: [0; 4],
    })
}

fn exchange_image(image: &mut Image) {
    // SAFETY: The dispatcher owns both images. The rights vector has one
    // entry per page and the two allocations cannot overlap.
    unsafe {
        core::ptr::swap(addr_of_mut!(ACTIVE_MEMORY), &raw mut image.memory);
        core::ptr::swap_nonoverlapping(
            addr_of_mut!(RIGHTS).cast::<u64>(),
            image.rights.as_mut_ptr(),
            PAGE_COUNT,
        );
        core::ptr::swap(addr_of_mut!(MAPPING_FLOOR), &raw mut image.mapping_floor);
        core::ptr::swap(addr_of_mut!(NEXT_MAPPING), &raw mut image.next_mapping);
        core::ptr::swap(addr_of_mut!(PROGRAM_BREAK), &raw mut image.program_break);
        let shared = &mut *addr_of_mut!(SHARED_MAPPINGS);
        update_shared_pages(shared, false);
        core::mem::swap(shared, &mut image.shared);
        core::ptr::swap(addr_of_mut!(SIGBUS_ACTION), &raw mut image.sigbus);
        core::ptr::swap(addr_of_mut!(SIGSEGV_ACTION), &raw mut image.sigsegv);
        update_shared_pages(shared, true);
    }
    refresh_user_pages();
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
        SIGNALS.saved = None;
        SIGNALS.stack = SignalStack::DISABLED;
        if SIGBUS_ACTION[0] > 1 {
            SIGBUS_ACTION = [0; 4];
        }
        if SIGSEGV_ACTION[0] > 1 {
            SIGSEGV_ACTION = [0; 4];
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
            clear_child_tid: CLEAR_CHILD_TID,
            result,
            signal_mask: SIGNAL_MASK,
            sigpipe: SIGPIPE_ACTION,
            signals: SIGNALS,
            saved_sigbus: SIGBUS_ACTION,
            saved_sigsegv: SIGSEGV_ACTION,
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

fn current_tid() -> i32 {
    // SAFETY: Only this CPU updates the active identity at dispatch boundaries.
    unsafe { ACTIVE.pid }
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
                    .flatten()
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
                .flatten()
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

fn process_slots_full(runnable: &VecDeque<Task>) -> bool {
    if runnable.len() >= RUNNABLE_LIMIT {
        return true;
    }
    // SAFETY: The only dispatcher reads the active identity and exit records.
    let (active, exited) = unsafe { (ACTIVE.tgid, &*addr_of_mut!(EXITED_CHILDREN)) };
    let limit = PROCESS_SLOTS - exited.iter().flatten().count();
    let mut groups = [0; PROCESS_SLOTS];
    let mut count = 0;
    for group in core::iter::once(active).chain(runnable.iter().map(|task| task.context.id.tgid)) {
        if group != 1 && !groups[..count].contains(&group) {
            groups[count] = group;
            count += 1;
        }
        if count >= limit {
            return true;
        }
    }
    false
}

fn fork_child(frame: &SyscallFrame) -> Result<i64, i64> {
    // SAFETY: The dispatcher owns the task records and address space on this CPU.
    unsafe {
        let runnable = &mut *addr_of_mut!(RUNNABLE);
        if (*addr_of_mut!(VFORK_PARENT)).is_some() || process_slots_full(runnable) {
            return Err(-errno::EAGAIN);
        }
        let next = NEXT_PID.checked_add(1).ok_or(-errno::EAGAIN)?;
        runnable.try_reserve(1).map_err(|_| -errno::ENOMEM)?;
        let mut image = new_image()?;
        let memory = image
            .memory
            .as_mut()
            .ok_or(-errno::ENOMEM)?
            .as_mut_ptr()
            .cast::<u8>();
        let target = memory.add(memory.align_offset(PAGE_SIZE));
        let source = active_backing();
        let rights = addr_of_mut!(RIGHTS).cast::<u64>();
        copy_nonoverlapping(rights, image.rights.as_mut_ptr(), PAGE_COUNT);
        let mut walker = super::lazy::Walker::new();
        for (page, &flags) in image.rights.iter().enumerate() {
            if flags != 0 {
                let offset = page * PAGE_SIZE;
                // A parent page without a frame reads as zero, and so does the
                // child's once any stale frame is released.
                match walker.lookup(source.add(offset)) {
                    // A shared file page stays shared with the child.
                    Some((physical, true)) if super::lazy::alias(target.add(offset), physical) => {}
                    Some(_) => {
                        copy_nonoverlapping(source.add(offset), target.add(offset), PAGE_SIZE);
                    }
                    None => super::lazy::zero(target.add(offset), PAGE_SIZE, |_| {}),
                }
            }
        }
        image.mapping_floor = MAPPING_FLOOR;
        image.next_mapping = NEXT_MAPPING;
        image.program_break = PROGRAM_BREAK;
        image.shared.clone_from(&*addr_of_mut!(SHARED_MAPPINGS));
        image.sigbus = SIGBUS_ACTION;
        image.sigsegv = SIGSEGV_ACTION;

        let pid = NEXT_PID;
        let mut context = save_context(frame, 0);
        context.id.pid = pid;
        context.id.parent_death_signal = 0;
        context.signals.deadline = None;
        context.signals.child_exit = None;
        context.id.pending_control = 0;
        context.id.control_senders = [(0, 0); CONTROL_SIGNALS.len()];
        context.id.tgid = pid;
        context.id.parent = ACTIVE.tgid;
        context.clear_child_tid = 0;
        context.futex = None;
        context.wait_deadline = None;
        super::fs::queue_child(pid)?;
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
    if stack
        .checked_sub(8)
        .and_then(|bottom| user_buffer(bottom, 8, true))
        .is_none()
        || user_buffer(tls, 8, false).is_none()
        || user_buffer(child_tid, 4, true).is_none()
    {
        return Err(-errno::EFAULT);
    }
    let parent_tid = user_buffer(parent_tid, 4, true).ok_or(-errno::EFAULT)?;
    // SAFETY: Thread creation runs on the sole dispatcher. All pointers used
    // here were checked in the parent address space that the thread shares.
    unsafe {
        let runnable = &mut *addr_of_mut!(RUNNABLE);
        if (*addr_of_mut!(VFORK_PARENT)).is_some() || runnable.len() >= RUNNABLE_LIMIT {
            return Err(-errno::EAGAIN);
        }
        let tid = NEXT_PID;
        let next = tid.checked_add(1).ok_or(-errno::EAGAIN)?;
        runnable.try_reserve(1).map_err(|_| -errno::ENOMEM)?;
        let mut context = save_context(frame, 0);
        context.id.pid = tid;
        context.id.parent_death_signal = 0;
        context.signals.deadline = None;
        context.signals.child_exit = None;
        context.signals.stack = SignalStack::DISABLED;
        context.id.pending_control = 0;
        context.id.control_senders = [(0, 0); CONTROL_SIGNALS.len()];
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
    if flags != proc::CLONE_VM | proc::CLONE_VFORK | u64::from(proc::SIGCHLD) {
        return -errno::ENOSYS;
    }
    if stack
        .checked_sub(8)
        .and_then(|bottom| user_buffer(bottom, 8, true))
        .is_none()
    {
        return -errno::EFAULT;
    }
    // SAFETY: These globals are private to the synchronous dispatcher on one CPU.
    unsafe {
        if (*addr_of_mut!(VFORK_PARENT)).is_some() || process_slots_full(&*addr_of_mut!(RUNNABLE)) {
            return -errno::EAGAIN;
        }
        let Some(next) = NEXT_PID.checked_add(1) else {
            return -errno::EAGAIN;
        };
        let previous = ACTIVE;
        if let Err(error) = super::fs::begin_child(previous.tgid) {
            return error;
        }
        VFORK_PARENT = Some(save_context(frame, i64::from(NEXT_PID)));
        ACTIVE = Identity {
            pid: NEXT_PID,
            tgid: NEXT_PID,
            parent: previous.tgid,
            parent_death_signal: 0,
            pending_control: 0,
            control_senders: [(0, 0); CONTROL_SIGNALS.len()],
            ..previous
        };
        SIGNALS.deadline = None;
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

fn new_vfork_image() -> Result<Image, i64> {
    let mut image = new_image()?;
    // SAFETY: This CPU owns the inherited disposition for the active child.
    image.sigbus = unsafe { SIGBUS_ACTION };
    image.sigsegv = unsafe { SIGSEGV_ACTION };
    Ok(image)
}

fn load_interpreter(
    image: &ElfImage,
    elf: &[u8],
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
    let interpreter = super::fs::executable(path, room)?;
    let loader = validate_image(&interpreter.bytes, base, end)?;
    if loader.interpreter(&interpreter.bytes).is_some() {
        return Err(-errno::ENOEXEC);
    }
    Ok(Some((interpreter, loader)))
}

fn exec_child(frame: &mut SyscallFrame) -> Result<i64, i64> {
    // SAFETY: Only this dispatcher changes the runnable queue and identities.
    let threaded = unsafe {
        (*addr_of_mut!(RUNNABLE))
            .iter()
            .any(|task| task.context.id.tgid == ACTIVE.tgid)
    };
    if current_pid() == 1 || threaded {
        return Err(-errno::ENOSYS);
    }
    let [path, argv, env, ..] = frame.args;
    let path = read_path(path)?;
    let argv = exec_vector(argv)?;
    let env = exec_vector(env)?;
    let stack_bytes =
        argv.iter().chain(&env).map(|s| s.len() + 9).sum::<usize>() + path.len() + 512;
    if stack_bytes > STACK_SIZE {
        return Err(-errno::E2BIG);
    }
    let argv: Vec<&str> = argv.iter().map(String::as_str).collect();
    let env: Vec<&str> = env.iter().map(String::as_str).collect();
    let (program, executable) = super::fs::read_program(&path, USER_SIZE)?;
    let elf = program.bytes;
    let image = validate_image(&elf, USER_BASE, USER_BASE + BRK_BASE)?;
    let interpreter = load_interpreter(&image, &elf)?;
    let set_group = program.set_group.filter(|_| {
        // SAFETY: Exec is the sole dispatcher operating on this identity.
        !unsafe { ACTIVE.no_new_privileges }
            && interpreter
                .as_ref()
                .is_none_or(|(loader, _)| loader.trusted)
    });
    let interpreter = interpreter
        .as_ref()
        .map(|(loader, image)| (loader.bytes.as_slice(), image));

    // Allocate a private image before changing the vfork shared mapping.
    // SAFETY: Only syscall dispatch on this CPU can change the parent context.
    let mut previous_image = if unsafe { (*addr_of_mut!(VFORK_PARENT)).is_some() } {
        Some(new_vfork_image()?)
    } else {
        None
    };
    if let Some(image) = &mut previous_image {
        exchange_image(image);
    }
    // SAFETY: The dispatcher now owns the active task's private image.
    unsafe {
        reset_exec_address_space();
        install_image(&elf, &image, interpreter);
        refresh_user_pages();
        // As on Linux, every exec copies the effective IDs to the saved IDs,
        // so a program cannot regain an identity its caller dropped before exec.
        let mut credentials = ACTIVE.credentials;
        if let Some(group) = set_group {
            credentials.egid = group;
            credentials.fsgid = group;
        }
        credentials.suid = credentials.euid;
        credentials.sgid = credentials.egid;
        install_credentials(&credentials);
        let entry = initial_stack(
            &image,
            interpreter.map(|(_, image)| image),
            &path,
            &argv,
            &env,
        );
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
    }
    super::fs::finish_exec(executable);
    super::gap_log::exec_image(path.as_bytes());
    if let Some(mut image) = previous_image {
        let child = save_context(frame, 0);
        // SAFETY: This is the vfork parent observed before the address-space swap.
        let parent = unsafe { (*addr_of_mut!(VFORK_PARENT)).take() }
            .unwrap_or_else(|| fail("missing vfork parent"));
        super::fs::switch_task(child.id.tgid, parent.id.tgid, false);
        exchange_image(&mut image);
        // SAFETY: Only this dispatcher restores the vfork parent and queues the child.
        unsafe {
            SIGBUS_ACTION = parent.saved_sigbus;
            SIGSEGV_ACTION = parent.saved_sigsegv;
            (*addr_of_mut!(RUNNABLE)).push_back(Task {
                context: child,
                image: Some(image),
            });
        };
        Ok(restore_context(frame, &parent))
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
        for child in exited.iter_mut().flatten() {
            if child.id.parent == exiting {
                child.id.parent = 1;
            }
        }
        let slot = exited
            .iter_mut()
            .find(|slot| slot.is_none())
            .unwrap_or_else(|| fail("child exit slot was not reserved"));
        *slot = Some(ChildExit {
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
            SIGBUS_ACTION = parent.saved_sigbus;
            SIGSEGV_ACTION = parent.saved_sigsegv;
            return Some(restore_context(frame, &parent));
        }
        let runnable = &mut *addr_of_mut!(RUNNABLE);
        let mut next = runnable
            .pop_front()
            .unwrap_or_else(|| fail("no runnable task after child exit"));
        super::fs::switch_task(ACTIVE.tgid, next.context.id.tgid, true);
        switch_image(&mut next, runnable);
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
    let Some(slot) = exited
        .iter_mut()
        .find(|slot| slot.is_some_and(|child| matches_child(&caller, pid, &child.id)))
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
    let Some(child) = *slot else {
        return -errno::ECHILD;
    };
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
    *slot = None;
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
    let start = usize::try_from(address).ok()?.checked_sub(USER_BASE)?;
    let end = start.checked_add(len)?;
    if end > USER_SIZE || start >= USER_SIZE {
        return None;
    }
    let rights = addr_of_mut!(RIGHTS).cast::<u64>();
    if len != 0 {
        for page in start / PAGE_SIZE..end.div_ceil(PAGE_SIZE) {
            // SAFETY: The range limits every page index and this is the only CPU.
            let flags = unsafe { rights.add(page).read() };
            if flags & PRESENT == 0 || (write && flags & WRITE == 0) {
                return None;
            }
        }
    }
    // SAFETY: The validated range is within the static backing allocation.
    Some(unsafe { active_backing().add(start) })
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
const MAP_ANONYMOUS: u64 = 0x20;
const MAP_NORESERVE: u64 = 0x4000;
// Linux ignores these legacy mapping hints. The glibc loader still uses them.
const MAP_DENYWRITE: u64 = 0x0800;
const MAP_EXECUTABLE: u64 = 0x1000;
const MAP_STACK: u64 = 0x0002_0000;

fn page_flags(protection: u64) -> Result<u64, i64> {
    if protection & !7 != 0 {
        return Err(-errno::EINVAL);
    }
    let mut flags = if protection == 0 {
        NX
    } else {
        PRESENT | USER_ACCESS
    };
    if protection & 2 != 0 {
        flags |= WRITE;
    }
    if protection & 4 == 0 {
        flags |= NX;
    }
    Ok(flags)
}

fn aligned_page_range(address: u64, length: usize) -> Option<core::ops::Range<usize>> {
    let start = usize::try_from(address).ok()?.checked_sub(USER_BASE)?;
    let end = start.checked_add(length)?;
    (start.is_multiple_of(PAGE_SIZE) && end <= USER_SIZE).then_some(start..end)
}

// SAFETY: The caller owns the current address space, and the aligned range
// must be contained in its private backing and page tables.
unsafe fn set_user_pages(range: core::ops::Range<usize>, flags: u64) {
    let rights = addr_of_mut!(RIGHTS).cast::<u64>();
    let backing = active_backing();
    let mut walker = super::lazy::Walker::new();
    for offset in range.step_by(PAGE_SIZE) {
        let page = offset / PAGE_SIZE;
        // SAFETY: The caller bounded the range and only this CPU changes these tables.
        unsafe {
            rights.add(page).write(flags);
            USER_PAGES
                .add(page)
                .write(user_entry(&mut walker, backing.add(offset), flags));
            asm!("invlpg [{}]", in(reg) USER_BASE + offset, options(nostack, preserves_flags));
        }
    }
}

fn free_mapping_start(size: usize) -> usize {
    let rights = addr_of_mut!(RIGHTS).cast::<u64>();
    // SAFETY: These limits describe the active process, and every page in
    // the scan is within its rights table. Only the dispatcher modifies it.
    unsafe {
        let mut start = MAPPING_FLOOR;
        for offset in (MAPPING_FLOOR..NEXT_MAPPING).step_by(PAGE_SIZE) {
            if rights.add(offset / PAGE_SIZE).read() != 0 {
                start = offset + PAGE_SIZE;
            } else if offset + PAGE_SIZE - start >= size {
                return start;
            }
        }
        start
    }
}

fn munmap(address: u64, length: u64) -> Result<i64, i64> {
    if address >= super::gop::USER_FB_BASE as u64 {
        return unmap_framebuffer(address, length);
    }
    let size = usize::try_from(length)
        .ok()
        .filter(|len| *len != 0)
        .and_then(|len| len.checked_next_multiple_of(PAGE_SIZE))
        .ok_or(-errno::EINVAL)?;
    let range = aligned_page_range(address, size).ok_or(-errno::EINVAL)?;
    // SAFETY: The single dispatcher owns the active mapping range and page table.
    unsafe {
        if range.start < MAPPING_FLOOR || range.end > BRK_BASE {
            return Err(-errno::EINVAL);
        }
        // Return the frames to the pool; a later mapping starts from zero.
        zero_backing(active_backing().add(range.start), range.len());
        set_user_pages(range, 0);
    }
    Ok(0)
}

fn private_mmap(arguments: &[u64; 6]) -> Result<i64, i64> {
    let [hint, length, protection, flags, fd, offset] = *arguments;
    if length == 0
        || flags & MAP_PRIVATE == 0
        || flags
            & !(MAP_PRIVATE
                | MAP_FIXED
                | MAP_ANONYMOUS
                | MAP_DENYWRITE
                | MAP_EXECUTABLE
                | MAP_STACK)
            != 0
    {
        return Err(-errno::EINVAL);
    }
    let rights = page_flags(protection)?;
    let length = usize::try_from(length).map_err(|_| -errno::ENOMEM)?;
    let size = length
        .checked_next_multiple_of(PAGE_SIZE)
        .ok_or(-errno::ENOMEM)?;
    let file_offset = usize::try_from(offset).map_err(|_| -errno::EOVERFLOW)?;
    if !file_offset.is_multiple_of(PAGE_SIZE) {
        return Err(-errno::EINVAL);
    }
    let fixed = flags & MAP_FIXED != 0;
    // SAFETY: The current task owns these cursors on the sole active CPU.
    let range = unsafe {
        if fixed {
            let range = aligned_page_range(hint, size).ok_or(-errno::EINVAL)?;
            if range.start < MAPPING_FLOOR || range.end > NEXT_MAPPING {
                return Err(-errno::EINVAL);
            }
            range
        } else {
            let start = free_mapping_start(size);
            let end = start
                .checked_add(size)
                .filter(|end| *end <= BRK_BASE)
                .ok_or(-errno::ENOMEM)?;
            start..end
        }
    };
    let address = USER_BASE + range.start;
    // SAFETY: The task owns the full destination range. pread returns before
    // touching it if the regular file or descriptor cannot be read.
    unsafe {
        let backing = active_backing();
        let start = backing.add(range.start);
        if flags & MAP_ANONYMOUS != 0 {
            zero_backing(start, size);
        } else {
            // Initialize holes before creating the slice passed to pread.
            // Leave existing pages intact if a fixed file mapping fails.
            let page_rights = addr_of_mut!(RIGHTS).cast::<u64>();
            for offset in range.clone().step_by(PAGE_SIZE) {
                if page_rights.add(offset / PAGE_SIZE).read() == 0 {
                    zero_backing(backing.add(offset), PAGE_SIZE);
                }
            }
            // Whole pages of a file in the boot archive are mapped in place and
            // shared; a write gives the page a private copy.
            let mut shared = 0;
            if let Some(bytes) = super::fs::archive_file(fd)
                && file_offset.is_multiple_of(PAGE_SIZE)
                && bytes.as_ptr().addr().is_multiple_of(PAGE_SIZE)
            {
                let whole =
                    bytes.len().saturating_sub(file_offset).min(size) / PAGE_SIZE * PAGE_SIZE;
                while shared < whole
                    && super::lazy::alias(
                        start.add(shared),
                        bytes.as_ptr().add(file_offset + shared) as u64,
                    )
                {
                    shared += PAGE_SIZE;
                }
            }
            let output = core::slice::from_raw_parts_mut(start.add(shared), size - shared);
            let count = super::fs::pread(fd, output, file_offset + shared);
            if count < 0 {
                return Err(count);
            }
            let populated = usize::try_from(count).map_err(|_| -errno::EIO)?;
            output[populated..].fill(0);
        }
        if !fixed {
            NEXT_MAPPING = NEXT_MAPPING.max(range.end);
        }
        set_user_pages(range, rights);
    }
    i64::try_from(address).map_err(|_| -errno::EOVERFLOW)
}

fn mmap(arguments: &[u64; 6]) -> i64 {
    // The backing is already accounted for in the fixed per-process window.
    let mut arguments = *arguments;
    arguments[3] &= !MAP_NORESERVE;
    let [hint, length, protection, flags, fd, offset] = arguments;
    if hint == 0 && matches!(protection, 1 | 3) && flags == MAP_SHARED {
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
    private_mmap(&arguments).unwrap_or_else(|error| error)
}

fn mprotect(address: u64, length: u64, protection: u64) -> Result<i64, i64> {
    let flags = page_flags(protection)?;
    let length = usize::try_from(length).map_err(|_| -errno::ENOMEM)?;
    let size = length
        .checked_next_multiple_of(PAGE_SIZE)
        .ok_or(-errno::ENOMEM)?;
    let range = aligned_page_range(address, size).ok_or(-errno::EINVAL)?;
    let rights = addr_of_mut!(RIGHTS).cast::<u64>();
    // SAFETY: Every index is within the current task's page rights table.
    unsafe {
        if range
            .clone()
            .step_by(PAGE_SIZE)
            .any(|offset| rights.add(offset / PAGE_SIZE).read() == 0)
        {
            return Err(-errno::ENOMEM);
        }
        set_user_pages(range, flags);
    }
    Ok(0)
}

fn brk(address: u64) -> i64 {
    // SAFETY: Only the current task's memory and page tables are active.
    unsafe {
        let current = PROGRAM_BREAK;
        let Some(next) = usize::try_from(address)
            .ok()
            .and_then(|address| address.checked_sub(USER_BASE))
            .filter(|next| (BRK_BASE..=USER_SIZE - STACK_SIZE).contains(next))
        else {
            return i64::try_from(USER_BASE + current).unwrap_or(-errno::EOVERFLOW);
        };
        let old_page = current.div_ceil(PAGE_SIZE);
        let new_page = next.div_ceil(PAGE_SIZE);
        let backing = active_backing();
        let rights = addr_of_mut!(RIGHTS).cast::<u64>();
        for page in old_page.min(new_page)..old_page.max(new_page) {
            let offset = page * PAGE_SIZE;
            let flags = if next > current {
                PRESENT | USER_ACCESS | WRITE | NX
            } else {
                0
            };
            // Growing: the new page reads as zero. Shrinking: the page's
            // frame goes back to the pool. Either way the page has no frame
            // afterwards, and the first access gives it one.
            zero_backing(backing.add(offset), PAGE_SIZE);
            let entry = user_entry(&mut super::lazy::Walker::new(), backing.add(offset), flags);
            rights.add(page).write(flags);
            USER_PAGES.add(page).write(entry);
            asm!("invlpg [{}]", in(reg) USER_BASE + offset, options(nostack, preserves_flags));
        }
        PROGRAM_BREAK = next;
        i64::try_from(address).unwrap_or(-errno::EOVERFLOW)
    }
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

fn read_path(address: u64) -> Result<alloc::string::String, i64> {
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
            return alloc::string::String::from_utf8(bytes).map_err(|_| -22);
        }
        bytes.push(byte);
    }
    Err(-36)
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
        |path| super::fs::mkdir(fd, &path, u32::try_from(mode & 0o7777).unwrap_or(0)),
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

fn mount(args: &[u64; 6]) -> i64 {
    let [source, target, kind, flags, data, _] = *args;
    let mount = || {
        let source = read_path(source)?;
        let target = read_path(target)?;
        let kind = read_path(kind)?;
        let data = if data == 0 {
            alloc::string::String::new()
        } else {
            read_path(data)?
        };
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
    if signal != 0 && signal != SIGKILL && control_index(signal).is_none() {
        return Err(-errno::EOPNOTSUPP);
    }
    let caller = current_credentials();
    let sender = (current_pid(), caller.uid);
    let same_group_thread = thread.is_some() && pid == current_pid();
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
        let target = if matches(active) {
            active
        } else {
            (*addr_of_mut!(RUNNABLE))
                .iter_mut()
                .find(|task| matches(&task.context.id))
                .map(|task| &mut task.context.id)
                .ok_or(-errno::ESRCH)?
        };
        if !caller.can_signal(&target.credentials)
            || (target.pid == 1 && signal != 0 && !(signal == 34 && same_group_thread))
        {
            return Err(-errno::EPERM);
        }
        if let Some(index) = control_index(signal)
            && target.pending_control & control_mask(signal) == 0
        {
            target.control_senders[index] = sender;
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
    let (pending, mask, saved) = unsafe { (ACTIVE.pending_control, SIGNAL_MASK, SIGNALS.saved) };
    if pending & control_mask(SIGKILL) != 0 {
        return Some(SIGKILL);
    }
    CONTROL_SIGNALS.into_iter().find(|&signal| {
        saved.is_none() && pending & control_mask(signal) != 0 && mask & control_mask(signal) == 0
    })
}

pub(super) fn pending_signals(watched: u64) -> u64 {
    // SAFETY: The dispatcher owns the current task's pending signals.
    let (control, child, deadline) =
        unsafe { (ACTIVE.pending_control, SIGNALS.child_exit, SIGNALS.deadline) };
    let alarm = deadline.is_some_and(|end| monotonic_ns().is_ok_and(|now| now >= end));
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
        // SAFETY: Reads consume only signals belonging to the current task.
        let (code, pid, uid, status) = unsafe {
            if signal == SIGCHLD {
                let notice = SIGNALS.child_exit.unwrap();
                SIGNALS.child_exit = None;
                let info = signal_info(signal, Some(notice));
                (info[2], info[4], info[5], info[6])
            } else if signal == SIGALRM {
                SIGNALS.deadline = None;
                (128, 0, 0, 0)
            } else {
                ACTIVE.pending_control &= !control_mask(signal);
                let index = control_index(signal).unwrap();
                let (pid, uid) = ACTIVE.control_senders[index];
                ACTIVE.control_senders[index] = (0, 0);
                (if pid == 0 { 128 } else { 0 }, pid.cast_unsigned(), uid, 0)
            }
        };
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
        (7, 8) => addr_of_mut!(SIGBUS_ACTION),
        (11, 8) => addr_of_mut!(SIGSEGV_ACTION),
        (13, 8) => addr_of_mut!(SIGPIPE_ACTION),
        // SAFETY: Only the syscall dispatcher accesses this task-owned action.
        (14, 8) => unsafe { addr_of_mut!(SIGNALS.alarm_action) },
        // SAFETY: Only the syscall dispatcher accesses this task-owned action.
        (17, 8) => unsafe { addr_of_mut!(SIGNALS.child_action) },
        (1 | 2 | 6 | 15 | 34, 8) => {
            let index = control_index(u8::try_from(signal).unwrap()).unwrap();
            // SAFETY: The bounded index identifies an action owned by this dispatcher.
            unsafe {
                addr_of_mut!(SIGNALS.control_actions)
                    .cast::<[u64; 4]>()
                    .add(index)
            }
        }
        // Every other signal can hold the default disposition. The kernel has no
        // delivery path for a real handler on them yet, and no code raises them.
        _ => {
            if new != 0 {
                let Some(input) = user_buffer(new, 32, false) else {
                    return -errno::EFAULT;
                };
                // SAFETY: The user range holds a complete Linux x86-64 sigaction.
                let action = unsafe { input.cast::<[u64; 4]>().read_unaligned() };
                if action[0] > 1 {
                    return -errno::EOPNOTSUPP;
                }
            }
            if old != 0 {
                let Some(output) = user_buffer(old, 32, true) else {
                    return -errno::EFAULT;
                };
                // SAFETY: The checked output is writable; the default disposition
                // has no handler, flags or mask.
                unsafe { output.cast::<[u64; 4]>().write_unaligned([0; 4]) };
            }
            return 0;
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

fn set_alarm(seconds: u32) -> Result<i64, i64> {
    let now = monotonic_ns()?;
    // SAFETY: The dispatcher owns the task's timer.
    let previous = unsafe {
        let previous = SIGNALS.deadline;
        SIGNALS.deadline = (seconds != 0).then_some(now + i128::from(seconds) * SECONDS_NS);
        previous
    };
    let remaining = previous.map_or(0, |deadline| (deadline - now).max(0));
    i64::try_from((remaining + SECONDS_NS - 1) / SECONDS_NS).map_err(|_| -errno::EOVERFLOW)
}

fn alarm_due() -> bool {
    // SAFETY: The active timer and mask are owned by the syscall dispatcher.
    let (deadline, mask, saved) = unsafe { (SIGNALS.deadline, SIGNAL_MASK, SIGNALS.saved) };
    mask & ALARM_MASK == 0
        && saved.is_none()
        && deadline.is_some_and(|end| monotonic_ns().is_ok_and(|now| now >= end))
}

fn child_signal_due() -> bool {
    // SAFETY: The dispatcher exclusively owns the notification state.
    let (pending, action, mask, saved) = unsafe {
        (
            SIGNALS.child_exit,
            SIGNALS.child_action,
            SIGNAL_MASK,
            SIGNALS.saved,
        )
    };
    pending.is_some() && action[0] > 1 && mask & CHILD_MASK == 0 && saved.is_none()
}

fn signal_info(signal: u8, notice: Option<ChildNotification>) -> [u32; 7] {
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
    } else {
        info[2] = 128;
    }
    info
}

fn deliver_signal(frame: &mut SyscallFrame, result: i64, signal: u8) -> Result<(), i32> {
    // SAFETY: Signal state belongs to the active task, and the caller found a pending signal.
    let (action, notice) = unsafe {
        if signal == SIGCHLD {
            let notice = SIGNALS.child_exit;
            SIGNALS.child_exit = None;
            (SIGNALS.child_action, notice)
        } else if signal == SIGALRM {
            SIGNALS.deadline = None;
            (SIGNALS.alarm_action, None)
        } else {
            ACTIVE.pending_control &= !control_mask(signal);
            if let Some(index) = control_index(signal) {
                ACTIVE.control_senders[index] = (0, 0);
            }
            (
                control_index(signal).map_or([0; 4], |index| SIGNALS.control_actions[index]),
                None,
            )
        }
    };
    let [handler, flags, restorer, mask] = action;
    if handler <= 1 {
        return if handler == 0 && signal != SIGCHLD {
            Err(i32::from(signal))
        } else {
            Ok(())
        };
    }
    if user_buffer(handler, 1, false).is_none() || user_buffer(restorer, 1, false).is_none() {
        return Err(11);
    }
    // SAFETY: The dispatcher owns the active thread's signal configuration.
    let alternate = unsafe { SIGNALS.stack };
    let stack = alternate.frame_address(frame.stack, flags).ok_or(11)?;
    let output = user_buffer(stack, 440, true).ok_or(11)?;
    // SAFETY: The complete user frame is writable. Register and mask state is owned by this CPU.
    unsafe {
        output.write_bytes(0, 440);
        output.cast::<u64>().write_unaligned(restorer);
        output
            .add(24)
            .cast::<SignalStack>()
            .write_unaligned(alternate.status(frame.stack));
        let registers = [
            frame.args[4],
            frame.args[5],
            frame.args[3],
            frame.r11,
            frame.r12,
            frame.r13,
            frame.r14,
            frame.r15,
            frame.args[0],
            frame.args[1],
            frame.rbp,
            frame.rbx,
            frame.args[2],
            result.cast_unsigned(),
            frame.rcx,
            frame.stack,
            frame.instruction,
            frame.flags,
            0x001b_0000_0000_0023,
        ];
        core::ptr::copy_nonoverlapping(
            registers.as_ptr().cast::<u8>(),
            output.add(48),
            size_of::<[u64; 19]>(),
        );
        output.add(304).cast::<u64>().write_unaligned(SIGNAL_MASK);
        let info = signal_info(signal, notice);
        core::ptr::copy_nonoverlapping(
            info.as_ptr().cast::<u8>(),
            output.add(312),
            size_of::<[u32; 7]>(),
        );
        SIGNALS.saved = Some(SignalReturn {
            frame: *frame,
            floating_point: FLOATING_POINT_STATE,
            mask: SIGNAL_MASK,
            signal_stack: alternate,
            result,
            stack,
        });
        if alternate.flags & SS_AUTODISARM != 0 {
            SIGNALS.stack = SignalStack::DISABLED;
        }
        SIGNAL_MASK = (SIGNAL_MASK | mask | (1 << (signal - 1))) & !((1 << 8) | (1 << 18));
        if flags & 0x8000_0000 != 0 {
            if signal == SIGCHLD {
                SIGNALS.child_action = [0; 4];
            } else if let Some(index) = control_index(signal) {
                SIGNALS.control_actions[index] = [0; 4];
            } else {
                SIGNALS.alarm_action = [0; 4];
            }
        }
    }
    frame.stack = stack;
    frame.instruction = handler;
    frame.args[..3].copy_from_slice(&[u64::from(signal), stack + 312, stack + 8]);
    Ok(())
}

fn return_from_signal(frame: &mut SyscallFrame) -> i64 {
    // SAFETY: The kernel-owned context is restored only for the active handler.
    unsafe {
        let Some(saved) = SIGNALS.saved else {
            return -errno::EINVAL;
        };
        if frame.stack != saved.stack + 8 {
            return -errno::EINVAL;
        }
        SIGNALS.saved = None;
        *frame = saved.frame;
        FLOATING_POINT_STATE = saved.floating_point;
        SIGNAL_MASK = saved.mask;
        SIGNALS.stack = saved.signal_stack;
        saved.result
    }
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
            const UNBLOCKABLE: u64 = (1 << 8) | (1 << 18);
            SIGNAL_MASK = match pid_arg(how) {
                0 => current | next,
                1 => current & !next,
                2 => next,
                _ => return -errno::EINVAL,
            } & !UNBLOCKABLE;
        }
        if let Some(output) = previous {
            output.cast::<u64>().write_unaligned(current);
        }
    }
    0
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
        if alarm_due() || child_signal_due() || pending_control_signal().is_some() {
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
    let [fd, address, count, timeout, signal_mask, ..] = frame.args;
    if number != 232 && signal_mask != 0 {
        return Err(-errno::EOPNOTSUPP);
    }
    let count = usize::try_from(pid_arg(count)).map_err(|_| -errno::EINVAL)?;
    if count == 0 {
        return Err(-errno::EINVAL);
    }
    let length = count.min(128) * 12;
    let buffer = user_buffer(address, length, true).ok_or(-errno::EFAULT)?;
    let duration = readiness_timeout(number, timeout)?;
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
        if alarm_due() || child_signal_due() || pending_control_signal().is_some() {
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
                Ok(fs::inet(fd, |s| s.send(bytes, dest))? as i64)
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
        return super::fs::inet(fd, |s| s.send(&bytes, dest)).map(|n| n as i64);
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

fn uevent_option(&[fd, level, option, address, length, _]: &[u64; 6]) -> Result<i64, i64> {
    if length != 4 {
        return Err(-errno::EINVAL);
    }
    let value = user_buffer(address, 4, false).ok_or(-errno::EFAULT)?;
    // SAFETY: The option value is four readable bytes.
    super::fs::uevent_option(fd, level, option, unsafe {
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
        54 => uevent_option(args).unwrap_or_else(|error| error),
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
            || !super::fs::blocking_datagram_pair(fd)
        {
            return result;
        }
        // SAFETY: Only the current CPU can schedule x86 tasks.
        if unsafe {
            (*addr_of_mut!(VFORK_PARENT)).is_none() && !(*addr_of_mut!(RUNNABLE)).is_empty()
        } {
            frame.instruction -= 2;
            return schedule(frame, 45);
        }
        core::hint::spin_loop();
    }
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
            if pending_control_signal().is_some() || child_signal_due() {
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

fn finish_task(frame: &mut SyscallFrame, wait_status: i32, group_exit: bool, status: u64) -> i64 {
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
        if pending_control_signal().is_some() || alarm_due() || child_signal_due() {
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
    Ok(super::fs::open(dirfd(directory), &path, flags, mode))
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
    // Contract K8: copy the arguments and pid only when the diagnostic option is on.
    let logged = super::gap_log::enabled().then_some((frame.args, current_pid()));
    let result = dispatch(frame, number);
    if let Some((args, pid)) = logged {
        super::gap_log::observe(number, args, result, pid, read_path);
    }
    deliver_pending(frame, result)
}

fn deliver_pending(frame: &mut SyscallFrame, mut result: i64) -> i64 {
    loop {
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
            |path| super::fs::open(None, &path, args[1], args[2]),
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
        47 => receive_message(args[0], args[1], args[2]).unwrap_or_else(|error| error),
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
        84 | 87 | 263 => unlink_call(number, args),
        90 => read_path(args[0]).map_or_else(
            |error| error,
            |path| super::fs::chmod(&path, u32::try_from(args[1] & 0o7777).unwrap_or(0)),
        ),
        91 => super::fs::fchmod(args[0], u32::try_from(args[1] & 0o7777).unwrap_or(0)),
        165 => mount(&args),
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
        10 => mprotect(args[0], args[1], args[2]).unwrap_or_else(|error| error),
        11 => munmap(args[0], args[1]).unwrap_or_else(|error| error),
        12 => brk(args[0]),
        13 => sigaction(&args),
        14 => sigprocmask(&args),
        15 => return_from_signal(frame),
        131 => sigaltstack(args[0], args[1], frame.stack).unwrap_or_else(|error| error),
        37 => set_alarm(pid_arg(args[0]).cast_unsigned()).unwrap_or_else(|error| error),
        20 => writev(args[0], args[1], args[2]).unwrap_or_else(|error| error),
        21 | 269 | 439 => access(number, args).unwrap_or_else(|error| error),
        32 => super::fs::fcntl(args[0], kernel_core::abi::fcntl::F_DUPFD, 0),
        33 => super::fs::dup2(args[0], args[1]),
        39 => i64::from(current_pid()),
        63 => uname(args[0]),
        186 => i64::from(current_tid()),
        // SAFETY: Parent identity changes only at a syscall boundary.
        110 => i64::from(unsafe { ACTIVE.parent }),
        56 => clone_child(frame),
        57 => fork_child(frame).unwrap_or_else(|error| error),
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
        158 => -22,
        218 => {
            // SAFETY: The single CPU stores this pointer for revalidation at exit.
            unsafe { CLEAR_CHILD_TID = args[0] };
            i64::from(current_tid())
        }
        _ => remaining_syscall(number, args),
    }
}

pub(super) fn descriptor_limit() -> u64 {
    // SAFETY: Only the dispatcher owns the active task limits.
    unsafe { ACTIVE.nofile[0] }
}

fn fd_resource_limit(
    number: u64,
    [first, second, third, fourth, ..]: [u64; 6],
) -> Result<i64, i64> {
    let (resource, new, old) = match number {
        97 if second != 0 => (first, 0, second),
        160 if second != 0 => (first, second, 0),
        97 | 160 => return Err(-errno::EFAULT),
        _ if first == 0 || pid_arg(first) == current_pid() => (second, third, fourth),
        _ => return Err(-errno::ESRCH),
    };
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

#[unsafe(naked)]
unsafe extern "C" fn no_code_fault() {
    naked_asm!("mov edi, 6", "xor esi, esi", "mov rdx, [rsp]", "and rsp, -16", "call {report}", "ud2", report = sym fault);
}

#[unsafe(naked)]
unsafe extern "C" fn protection_fault() {
    naked_asm!("mov edi, 13", "mov rsi, [rsp]", "mov rdx, [rsp + 8]", "and rsp, -16", "call {report}", "ud2", report = sym fault);
}

// Saves the registers a Rust call may change, and the floating-point state
// (the interrupted kernel code may be using it), then returns to the faulting
// instruction if the handler gave the page a frame. The CPU leaves the stack
// 16-byte aligned below the error code; nine pushes and 520 bytes keep it so.
#[unsafe(naked)]
unsafe extern "C" fn page_fault() {
    naked_asm!(
        "push rax",
        "push rcx",
        "push rdx",
        "push rsi",
        "push rdi",
        "push r8",
        "push r9",
        "push r10",
        "push r11",
        "sub rsp, 520",
        "fxsave64 [rsp]",
        "mov rdi, cr2",
        "mov rsi, [rsp + 592]",
        "mov rdx, [rsp + 600]",
        "cld",
        "call {handler}",
        "fxrstor64 [rsp]",
        "add rsp, 520",
        "pop r11",
        "pop r10",
        "pop r9",
        "pop r8",
        "pop rdi",
        "pop rsi",
        "pop rdx",
        "pop rcx",
        "pop rax",
        "add rsp, 8",
        "iretq",
        handler = sym page_fault_handler,
    );
}

/// Backs a demand-paged kernel page, or a page of the user window whose
/// backing page had no frame yet. Any other page fault is fatal.
extern "sysv64" fn page_fault_handler(address: u64, code: u64, pc: u64) {
    if code & 4 != 0 {
        parallel::rendezvous();
    }
    let address = address as usize;
    let (present, write) = (code & 1 != 0, code & 2 != 0);
    if super::lazy::contains(address) {
        // SAFETY: The active task's user tables belong to this CPU.
        unsafe {
            if !present {
                super::lazy::resolve(address as *const u8);
                return;
            }
            if write && super::lazy::copy_on_write(address) {
                // The user window still maps the shared frame; drop that entry
                // so the next access takes the private copy.
                let backing = active_backing() as usize;
                if !USER_PAGES.is_null() && (backing..backing + USER_SIZE).contains(&address) {
                    let offset = (address - backing) & !(PAGE_SIZE - 1);
                    USER_PAGES.add(offset / PAGE_SIZE).write(0);
                    asm!("invlpg [{}]", in(reg) USER_BASE + offset, options(nostack, preserves_flags));
                }
                return;
            }
        }
    } else if let Some(offset) = address
        .checked_sub(USER_BASE)
        .filter(|offset| *offset < USER_SIZE)
    {
        // SAFETY: The active task's rights table and user tables belong to
        // this CPU; the page index is inside both.
        unsafe {
            let page = offset / PAGE_SIZE;
            let flags = addr_of_mut!(RIGHTS).cast::<u64>().add(page).read();
            let backing = active_backing().add(page * PAGE_SIZE);
            let allowed = flags & PRESENT != 0 && !USER_PAGES.is_null();
            if allowed && !present {
                let (physical, shared) = super::lazy::resolve_shared(backing);
                let flags = if shared { flags & !WRITE } else { flags };
                USER_PAGES.add(page).write(physical | flags);
                return;
            }
            if allowed
                && write
                && flags & WRITE != 0
                && super::lazy::copy_on_write(backing as usize)
            {
                USER_PAGES
                    .add(page)
                    .write(super::lazy::resolve(backing) | flags);
                asm!("invlpg [{}]", in(reg) address, options(nostack, preserves_flags));
                return;
            }
        }
    }
    fault(14, code, pc)
}

extern "sysv64" fn fault(vector: u64, code: u64, pc: u64) -> ! {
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
