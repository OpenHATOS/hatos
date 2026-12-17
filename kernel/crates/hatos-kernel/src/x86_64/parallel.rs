//! One active address space, many threads. The BSP is the sole kernel
//! dispatcher. APs borrow runnable siblings for one user quantum and return
//! their registers before the dispatcher may inspect memory or change tasks.
//! No AP touches the allocator, frame pool, run queue, VFS or device drivers.
use super::super::{
    fail,
    processors::{self, MAX_CPUS},
};
use super::{
    ACTIVE, Context, FloatingPointState, KernelStack, RUNNABLE, SyscallFrame, VFORK_PARENT, gate,
    load_tables, write_msr,
};
use core::{
    arch::{asm, naked_asm},
    cell::UnsafeCell,
    hint::spin_loop,
    mem::MaybeUninit,
    ptr::addr_of_mut,
    sync::atomic::{AtomicU8, Ordering},
};

const PARKED: u8 = 0;
const POSTED: u8 = 1;
const RUNNING: u8 = 2;
const RETURNED: u8 = 3;

/// Interrupt-stack-table slot of the NMI gate. An NMI that lands between
/// `SYSCALL` and the kernel stack switch still has a user RSP; IST makes the
/// CPU switch to [`NmiStack`] instead of pushing onto it.
const NMI_IST: u64 = 1;
/// Offset of IST1 in the 64-bit TSS.
const TSS_IST1: usize = 0x24;

/// Per-CPU NMI stack. `obs::nmi_entry` pushes nothing beyond the CPU's own
/// frame, so one page is ample.
#[repr(C, align(16))]
struct NmiStack([u8; 4096]);

#[repr(C)]
struct Local {
    top: usize,
    scratch: usize,
    index: usize,
    gdt: [u64; 7],
    tss: [u8; 104],
    stack: KernelStack,
    nmi: NmiStack,
}

static mut LOCAL: [Local; MAX_CPUS] = [const {
    Local {
        top: 0,
        scratch: 0,
        index: 0,
        gdt: [0; 7],
        tss: [0; 104],
        stack: KernelStack([0; 32768]),
        nmi: NmiStack([0; 4096]),
    }
}; MAX_CPUS];
static mut AP_IDT: [[u64; 2]; 256] = [[0; 2]; 256];

#[repr(C, align(16))]
#[derive(Clone, Copy)]
struct Transfer {
    frame: SyscallFrame,
    fp: FloatingPointState,
    fs: u64,
    gs: u64,
    position: usize,
}

struct Mailbox {
    state: AtomicU8,
    data: UnsafeCell<MaybeUninit<Transfer>>,
}

// SAFETY: Only the BSP accesses data while PARKED or RETURNED. The AP owns
// it between POSTED and RETURNED. Both handoffs use release/acquire.
unsafe impl Sync for Mailbox {}
static MAIL: [Mailbox; MAX_CPUS] = [const {
    Mailbox {
        state: AtomicU8::new(PARKED),
        data: UnsafeCell::new(MaybeUninit::uninit()),
    }
}; MAX_CPUS];
// The BSP alone reads and writes this count with interrupts masked.
static mut LOANED: usize = 0;

pub(in super::super) fn ap_stack(index: usize) -> usize {
    // SAFETY: Each processor receives a unique static, aligned stack.
    unsafe { addr_of_mut!(LOCAL[index].stack) as usize + size_of::<KernelStack>() }
}

pub(super) fn init_bsp() {
    // SAFETY: Before AP startup, initialize their shared read-only IDT.
    unsafe {
        AP_IDT[processors::KICK] = gate(kick);
        AP_IDT[255] = gate(spurious);
        AP_IDT[6] = gate(collect);
        AP_IDT[13] = gate(ap_fault);
        AP_IDT[14] = gate(ap_fault);
        // The panic path stops the other CPUs with an NMI, on the IST stack.
        AP_IDT[2] = nmi_gate();
        super::IDT[processors::TICK] = gate(super::timer_entry);
        super::IDT[255] = gate(spurious);
    }
    init_local(0, addr_of_mut!(super::IDT).cast());
    // SAFETY: The boot CPU alone writes its IDT during setup. The IST gate
    // goes in only now, after `init_local` loaded the TSS whose IST1 holds
    // the NMI stack: an NMI before this point uses the old gate, never an
    // IST slot that is still empty.
    unsafe { super::IDT[2] = nmi_gate() };
}

pub(in super::super) fn init_ap(index: usize) {
    init_local(index, addr_of_mut!(AP_IDT).cast());
}

/// The vector 2 gate: `obs::nmi_entry` on IST slot [`NMI_IST`].
fn nmi_gate() -> [u64; 2] {
    let [low, high] = gate(super::super::obs::nmi_entry);
    [low | NMI_IST << 32, high]
}

fn init_local(index: usize, idt: *mut [u64; 2]) {
    let top = ap_stack(index);
    // SAFETY: Only this CPU initializes its descriptor tables and kernel GS
    // pointer. GS is swapped in on SYSCALL, never borrowed from userspace.
    unsafe {
        let local = addr_of_mut!(LOCAL[index]);
        (*local).top = top;
        (*local).index = index;
        // IST1 is the NMI stack. Set before `load_tables` loads the IDT, so
        // an NMI never finds the IST gate with an empty slot.
        let nmi_top = addr_of_mut!((*local).nmi) as usize + size_of::<NmiStack>();
        addr_of_mut!((*local).tss)
            .cast::<u8>()
            .add(TSS_IST1)
            .cast::<u64>()
            .write_unaligned(nmi_top as u64);
        load_tables(
            addr_of_mut!((*local).gdt).cast(),
            addr_of_mut!((*local).tss).cast(),
            idt,
            top,
        );
        write_msr(0xc000_0101, 0);
        write_msr(0xc000_0102, local as u64);
        write_msr(0xc000_0081, (0x13 << 48) | (8 << 32));
        let entry = if index == 0 {
            super::syscall_entry
        } else {
            ap_syscall
        };
        write_msr(0xc000_0082, entry as *const () as u64);
        write_msr(0xc000_0084, 0x40700); // AC, DF, IF, TF
    }
    super::gs_base::forbid_user_writes();
}

fn post(index: usize, position: usize, context: &Context) {
    let mailbox = &MAIL[index];
    let mut frame = context.frame;
    frame.rax = context.result;
    // SAFETY: This AP is parked; the previous loan ended at rendezvous.
    unsafe {
        (*mailbox.data.get()).write(Transfer {
            frame,
            fp: context.floating_point,
            fs: context.fs_base,
            gs: context.gs_base,
            position,
        })
    };
    mailbox.state.store(POSTED, Ordering::Release);
    processors::kick(index);
}

/// Last step of a timer dispatch. Do not touch userspace after this point.
pub(super) fn launch() {
    let count = processors::count();
    // SAFETY: Interrupts are masked. Only this dispatcher sees the queue;
    // it stays in place while APs use copies of their task's registers.
    unsafe {
        if count == 1 || (*addr_of_mut!(VFORK_PARENT)).is_some() {
            return;
        }
        for (position, task) in (*addr_of_mut!(RUNNABLE)).iter().enumerate() {
            let context = &task.context;
            if context.id.tgid == ACTIVE.tgid
                && context.futex.is_none()
                && !context.readiness_restart
                && context.wait_deadline.is_none()
                && context.id.pending_control == 0
            {
                LOANED += 1;
                post(LOANED, position, context);
                if LOANED + 1 == count {
                    break;
                }
            }
        }
    }
}

/// Exclusive kernel phase: after the acquire loads, no user thread can
/// access the active mappings until the dispatcher explicitly releases it.
pub(super) fn rendezvous() {
    // SAFETY: Only the BSP calls this with interrupts masked. Nested kernel
    // faults cannot occur until all loans have been returned: mailboxes,
    // stacks and interrupt code are permanently identity mapped.
    let loans = unsafe { LOANED };
    if loans == 0 {
        return;
    }
    let deadline = processors::now() + 2_000_000_000;
    for (index, mailbox) in MAIL.iter().enumerate().take(loans + 1).skip(1) {
        while mailbox.state.load(Ordering::Acquire) == POSTED {
            if processors::now() > deadline {
                fail("AP did not accept context");
            }
            spin_loop();
        }
        if mailbox.state.load(Ordering::Acquire) == RUNNING {
            processors::kick(index);
        }
    }
    for mailbox in &MAIL[1..=loans] {
        while mailbox.state.load(Ordering::Acquire) != RETURNED {
            if processors::now() > deadline {
                fail("AP rendezvous timeout");
            }
            spin_loop();
        }
        // SAFETY: AP has released all register data. No queue mutation is
        // possible before the BSP has recovered every borrowed context.
        unsafe {
            let saved = (*mailbox.data.get()).assume_init_ref();
            let task = &mut (&mut *addr_of_mut!(RUNNABLE))[saved.position].context;
            task.frame = saved.frame;
            task.result = saved.frame.rax;
            task.floating_point = saved.fp;
        }
        mailbox.state.store(PARKED, Ordering::Relaxed);
    }
    // SAFETY: All APs have published their registers and left ring 3.
    unsafe { LOANED = 0 };
}

pub(in super::super) fn park(index: usize) -> ! {
    let mailbox = &MAIL[index];
    loop {
        // SAFETY: Only a wake IPI is unmasked. STI's shadow closes the gap
        // before HLT. A late stop IPI is harmless when no work is posted.
        unsafe { asm!("sti", "hlt", "cli", options(nostack)) };
        processors::eoi();
        if mailbox.state.load(Ordering::Acquire) == POSTED {
            // SAFETY: POSTED gives this CPU exclusive use of the transfer.
            // Flush translations after every address-space handoff.
            unsafe {
                let data = (*mailbox.data.get()).assume_init_ref();
                write_msr(0xc000_0100, data.fs);
                // SAFETY: `gs` was read from a context's base, which is 0 or canonical (ADR 0007).
                super::gs_base::write(data.gs);
                asm!("mov {tmp}, cr3", "mov cr3, {tmp}", tmp = out(reg) _, options(nostack));
                mailbox.state.store(RUNNING, Ordering::Release);
                asm!("fxrstor64 [{fp}]", "mov rsp, {frame}", restore_registers!(),
                    fp = in(reg) &data.fp, frame = in(reg) &data.frame, options(noreturn));
            }
        }
    }
}

#[unsafe(naked)]
unsafe extern "C" fn spurious() {
    naked_asm!("iretq");
}

#[unsafe(naked)]
unsafe extern "C" fn kick() {
    naked_asm!(
        "test byte ptr [rsp + 8], 3", "jnz 2f", "iretq",
        "2:", save_registers!(), "mov edx, 1", "jmp {finish}", finish = sym finish);
}

#[unsafe(naked)]
unsafe extern "C" fn ap_fault() {
    // Retry on the BSP, which alone resolves backing and user mappings.
    naked_asm!("add rsp, 8", "jmp {collect}", collect = sym collect);
}

#[unsafe(naked)]
unsafe extern "C" fn ap_syscall() {
    // Restart the two-byte SYSCALL on the dispatcher with its original RAX.
    naked_asm!(syscall_stack!(), "sub qword ptr [rsp], 2", "jmp {collect}", collect = sym collect);
}

#[unsafe(naked)]
unsafe extern "C" fn collect() {
    naked_asm!(save_registers!(), "xor edx, edx", "jmp {finish}", finish = sym finish);
}

#[unsafe(naked)]
unsafe extern "C" fn finish() {
    naked_asm!("cld", "swapgs", "mov rdi, gs:[16]", "swapgs", "mov rsi, rsp",
        "sub rsp, 512", "fxsave64 [rsp]", "mov rcx, rsp", "call {complete}", "ud2",
        complete = sym complete);
}

extern "sysv64" fn complete(
    index: usize,
    frame: &SyscallFrame,
    interrupt: u64,
    fp: &FloatingPointState,
) -> ! {
    if interrupt != 0 {
        processors::eoi();
    }
    let mailbox = &MAIL[index];
    // SAFETY: This CPU holds the loan until the release store. The next
    // ring transition starts at the top of its TSS stack, not this frame.
    unsafe {
        let saved = (*mailbox.data.get()).assume_init_mut();
        saved.frame = *frame;
        saved.fp = *fp;
    }
    mailbox.state.store(RETURNED, Ordering::Release);
    park(index)
}
