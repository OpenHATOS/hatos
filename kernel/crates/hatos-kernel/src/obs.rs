//! Kernel observability glue for `AArch64`: the event ring and the panic handler.
//!
//! The pure parts (record encoding, ring, panic-record assembly, frame walk,
//! screen layout and pixel conversion) live in `kernel_core::obs` and are host
//! tested; this module only reads registers, stops CPUs and drives devices.
//!
//! # Ordering against MMU and cache enable
//!
//! [`RING`] uses `ldxr`/`stxr` exclusives (`fetch_add`, `compare_exchange`),
//! which need cacheable Normal memory. `arch::boot` enables the MMU and the
//! D-cache (`.Lenable_mmu`) on every CPU before it branches to any Rust code
//! (`kmain`, `secondary_main`), and the boot tables map all kernel RAM,
//! including `.bss`, as Normal write-back (Attr0). So every Rust caller of
//! [`emit`] or [`panic()`] runs with the ring in cacheable memory and no
//! `READY` gate is needed. The existing PL011 TX lock already relies on the
//! same order from the first `kprintln!`.
//!
//! # Panic-path stack use
//!
//! The record buffer and the frame list live in a static [`Scratch`] that only
//! the first panicking CPU uses (guarded by [`PanicState::enter`]). The stack
//! then carries only `build_panic_record`'s scratch (about 1.4 KiB) plus small
//! locals. In the release build `obs::panic` (with the record builder and
//! `fb::draw_panic` inlined) uses a 0x670-byte frame plus 96 bytes of saved
//! registers, and `screen::glyph` and `screen::fill` add 96 and 64 bytes:
//! under 2 KiB in all. The smallest kernel stacks are 32 KiB (secondary boot
//! stacks and per-task kernel stacks; CPU 0's boot stack is 64 KiB), so a
//! panic with up to about 30 KiB of stack already in use still completes.

#![expect(
    unsafe_code,
    reason = "Panic handler reads SP/FP/PC registers, walks raw stack memory and owns a static scratch buffer"
)]

use crate::{arch, drivers, sched};
use core::{
    arch::asm,
    cell::UnsafeCell,
    panic::PanicInfo,
    sync::atomic::{AtomicBool, AtomicUsize, Ordering},
};
use kernel_core::obs::{
    buildid,
    evring::{EventRing, SLOT},
    panicpath::{Entry, PanicState, REENTRANT_LINE, build_panic_record},
    record::{self, MAX_RECORD, Record},
    unwind::{self, AddrRange},
};

/// Kernel event ring (flight recorder), drained by userland in later phases.
pub static RING: EventRing<256> = EventRing::new();

static PANIC: PanicState = PanicState::new();
/// Set by the panicking CPU; other CPUs park at their next IRQ.
static STOP: AtomicBool = AtomicBool::new(false);
/// Number of CPUs parked after [`STOP`].
static PARKED: AtomicUsize = AtomicUsize::new(0);

/// Bytes above the panic-time SP that the frame walk may read: the smallest
/// kernel stack size.
const STACK_SPAN: u64 = 32 * 1024;
/// End of RAM mapped Normal write-back by the boot tables (`arch::boot`).
const CACHED_RAM_END: u64 = 0x3c00_0000;
/// How long the panicking CPU waits for the others to park.
const PARK_WAIT_MS: u64 = 50;

/// Panic-only buffers, used by the first panicking CPU alone.
struct Scratch {
    out: [u8; MAX_RECORD],
    frames: [u64; 1 + unwind::MAX_FRAMES],
}

struct ScratchCell(UnsafeCell<Scratch>);

// SAFETY: only the CPU that wins `PANIC.enter()` ever touches the cell.
unsafe impl Sync for ScratchCell {}

static SCRATCH: ScratchCell = ScratchCell(UnsafeCell::new(Scratch {
    out: [0; MAX_RECORD],
    frames: [0; 1 + unwind::MAX_FRAMES],
}));

/// Encode `rec` and push it to [`RING`]. Never blocks or allocates.
///
/// Records longer than one ring slot are cut with the truncation marker.
#[expect(dead_code, reason = "first callers are the fault and stall records")]
pub fn emit(rec: &Record<'_>) {
    let mut buf = [0u8; SLOT];
    let n = record::encode(rec, &mut buf);
    if n > 0 {
        RING.push(&buf[..n]);
    }
}

/// Where a new reader of `/proc/hatos/events` starts.
pub fn events_start() -> u64 {
    kernel_core::procfs::events_start(&RING)
}

/// Whether a reader at `cursor` of `/proc/hatos/events` has data (`POLLIN`).
#[must_use]
pub fn events_pending(cursor: u64) -> bool {
    kernel_core::procfs::events_pending(&RING, cursor)
}

/// One read of `/proc/hatos/events` (see `kernel_core::procfs::read_event`).
///
/// # Errors
/// `-EINVAL` when `out` cannot hold the next record.
pub fn read_events(cursor: &mut u64, out: &mut [u8]) -> Result<usize, i64> {
    kernel_core::procfs::read_event(&RING, cursor, out)
}

/// Park this CPU if another CPU is panicking. Called on every IRQ.
pub fn park_if_stopping() {
    if STOP.load(Ordering::Acquire) {
        PARKED.fetch_add(1, Ordering::AcqRel);
        arch::halt_forever();
    }
}

/// Ask the other CPUs to park, and wait briefly until they have.
///
/// There is no IPI path yet: each CPU parks from its next IRQ (the per-CPU
/// timer ticks every few milliseconds). A CPU spinning with IRQs masked does
/// not park; after [`PARK_WAIT_MS`] the panic continues without it.
fn stop_other_cpus() {
    STOP.store(true, Ordering::Release);
    arch::dsb_sy();
    let others = arch::smp::online_count().saturating_sub(1);
    let freq = arch::cntfrq_el0().max(1);
    let deadline = arch::cntpct_el0().saturating_add(freq * PARK_WAIT_MS / 1000);
    while PARKED.load(Ordering::Acquire) < others && arch::cntpct_el0() < deadline {
        core::hint::spin_loop();
    }
}

/// PC, frame pointer and SP of the caller (inlined so they are the caller's).
#[expect(
    clippy::inline_always,
    reason = "the registers must be read in the panic handler's own frame"
)]
#[inline(always)]
fn registers() -> (u64, u64, u64) {
    let (pc, fp, sp): (u64, u64, u64);
    // SAFETY: reads the current PC, frame pointer and stack pointer only.
    unsafe {
        asm!(
            "adr {pc}, .",
            "mov {fp}, x29",
            "mov {sp}, sp",
            pc = out(reg) pc,
            fp = out(reg) fp,
            sp = out(reg) sp,
            options(nomem, nostack, preserves_flags),
        );
    }
    (pc, fp, sp)
}

/// Kernel text, where every return address in the frame chain must point.
fn kernel_text() -> AddrRange {
    unsafe extern "C" {
        static __kernel_start: u8;
        static __text_end: u8;
    }
    AddrRange {
        lo: (&raw const __kernel_start) as u64,
        hi: (&raw const __text_end) as u64,
    }
}

/// A plausible return address: 4-byte aligned, in kernel text, and right
/// after a `BL`/`BLR`. Rejects stack data that only looks like a code address.
fn is_return_address(ret: u64) -> bool {
    let text = kernel_text();
    if !ret.is_multiple_of(4) || !text.contains(ret) || ret - 4 < text.lo {
        return false;
    }
    // SAFETY: `ret - 4` is 4-byte aligned and inside the mapped kernel text.
    let insn = unsafe { ((ret - 4) as *const u32).read_volatile() };
    unwind::is_call_insn(insn)
}

/// Read one stack word if it lies in cached kernel RAM.
fn read_stack_word(addr: u64) -> Option<u64> {
    if !addr.is_multiple_of(8) || addr < crate::mm::PHYS_OFFSET {
        return None;
    }
    let phys = crate::mm::virt_to_phys(addr);
    if phys.saturating_add(8) > CACHED_RAM_END {
        return None;
    }
    // SAFETY: `addr` is 8-byte aligned (checked above) and inside RAM that
    // the boot tables map Normal write-back.
    Some(unsafe { (addr as *const u64).read_volatile() })
}

fn mono_ns() -> u64 {
    let freq = u128::from(arch::cntfrq_el0().max(1));
    let ns = u128::from(arch::cntpct_el0()) * 1_000_000_000 / freq;
    u64::try_from(ns).unwrap_or(u64::MAX)
}

/// The kernel panic path: one structured record to serial, ring and screen.
///
/// Masks IRQs, then takes the once-only guard: a second entry (a panic inside
/// this handler, or a second CPU) writes [`REENTRANT_LINE`] to the UART and
/// halts. The first entry stops the other CPUs, records the PC and walks the
/// frame-pointer chain (bounded and checked, see `kernel_core::obs::unwind`;
/// the kernel has no frame pointers yet, so frames after the PC are call
/// sites found from whatever `x29` holds and may be stale), then writes the
/// record to the UART, to [`RING`], and to the framebuffer when one is
/// initialised. Ring before screen: a fault while drawing cannot lose the
/// ring copy. It never allocates and takes no lock it could wait on forever.
pub fn panic(info: &PanicInfo<'_>) -> ! {
    let _ = arch::irq_save_disable();
    let (pc, fp, sp) = registers();
    if PANIC.enter() == Entry::Reentrant {
        drivers::pl011::panic_write(REENTRANT_LINE);
        // With IRQs masked this CPU never reaches `park_if_stopping`; count
        // it here so the first panicking CPU does not wait the full
        // `PARK_WAIT_MS` for it. (On the first CPU itself, re-entering, the
        // count no longer matters.)
        PARKED.fetch_add(1, Ordering::AcqRel);
        arch::halt_forever();
    }
    stop_other_cpus();

    // SAFETY: this CPU won `PANIC.enter()`, so it is the only user of SCRATCH.
    let scratch = unsafe { &mut *SCRATCH.0.get() };
    scratch.frames[0] = pc;
    let walked = unwind::walk(
        fp,
        AddrRange::above(sp, STACK_SPAN),
        is_return_address,
        read_stack_word,
        &mut scratch.frames[1..],
    );
    let cpu = u8::try_from(arch::cpu_id()).unwrap_or(u8::MAX);
    let n = build_panic_record(
        &mut scratch.out,
        cpu,
        sched::current_pid(),
        mono_ns(),
        b"kernel",
        buildid::build_id(),
        &format_args!("{}", info.message()),
        info.location().map(|l| (l.file(), l.line())),
        &scratch.frames[..=walked],
    );
    let text = &scratch.out[..n];
    drivers::pl011::panic_write(text);
    if !text.ends_with(b"\n") {
        drivers::pl011::panic_write(b"\n");
    }
    RING.push(text);
    drivers::fb::draw_panic(text);
    arch::halt_forever()
}
