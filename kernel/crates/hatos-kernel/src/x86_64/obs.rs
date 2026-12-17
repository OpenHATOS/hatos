//! Kernel observability glue for x86-64: the event ring, the panic handler and
//! the cached panic target.
//!
//! The pure parts (record encoding, ring, panic-record assembly, frame walk,
//! x86 call-site check, screen layout, XRGB8888 pixels, UDP frame and the
//! cached link state) live in `kernel_core::obs` and are host tested. This
//! module only reads registers, stops CPUs and drives the UART and the GOP
//! framebuffer.
//!
//! # Panic order
//!
//! Serial first (QEMU and boards with a UART), then [`RING`], then the screen,
//! then the network: one UDP datagram through the boot NIC's polled
//! `panic_send` (`virtio_net` or `igc`) when the target and next hop are
//! known. The mini PC has no serial port, so the GOP framebuffer is the
//! channel that must always work: the panic path never waits on a UART that
//! does not drain, and it draws only through a geometry that `gop::discover`
//! validated and [`Xrgb8888Sink::new`] checks again.
//!
//! # Panic-path stack use
//!
//! The record buffer, the frame list and the Ethernet frame live in a static
//! [`Scratch`] that only the first panicking CPU uses (guarded by
//! [`PanicState::enter`]). The stack carries `build_panic_record`'s scratch
//! (about 1.4 KiB) plus small locals, well inside the smallest kernel stack
//! (the 32 KiB per-CPU `KernelStack`).

#![expect(
    unsafe_code,
    reason = "Panic handler reads RIP/RBP/RSP, walks raw stack memory, owns a static scratch buffer and draws to the GOP framebuffer"
)]

use super::{COM1_PRESENT, clock, gop, halt, processors, user, virtio_net, vm};
use core::{
    arch::{asm, naked_asm},
    cell::UnsafeCell,
    panic::PanicInfo,
    sync::atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicUsize, Ordering},
};
use kernel_core::obs::{
    budget::Budget,
    evring::EventRing,
    frame::MAX_FRAME,
    panicnet::{PanicNet, prepare_panic_datagram},
    panicpath::{Entry, PanicState, REENTRANT_LINE, build_panic_record},
    record::MAX_RECORD,
    screen,
    sink::Xrgb8888Sink,
    target::PanicTarget,
    testopt,
    unwind::{self, AddrRange, X86_CALL_WINDOW},
};

/// Kernel event ring (flight recorder), drained by userland in later phases.
pub(super) static RING: EventRing<256> = EventRing::new();

static PANIC: PanicState = PanicState::new();
/// Link state and target for the panic datagram (see `kernel_core::obs::panicnet`).
static NET: PanicNet = PanicNet::new();
/// Set by the panicking CPU before it sends the stop NMI.
static STOP: AtomicBool = AtomicBool::new(false);
/// Number of CPUs parked by the stop NMI.
static PARKED: AtomicUsize = AtomicUsize::new(0);
/// Set from `hatos.test=panic`; see [`test_panic_point`].
static TEST_PANIC: AtomicBool = AtomicBool::new(false);

/// GOP framebuffer geometry from boot; base 0 means none.
static FB_BASE: AtomicU64 = AtomicU64::new(0);
static FB_WIDTH: AtomicU32 = AtomicU32::new(0);
static FB_HEIGHT: AtomicU32 = AtomicU32::new(0);
static FB_PITCH: AtomicU32 = AtomicU32::new(0);
static FB_LENGTH: AtomicU32 = AtomicU32::new(0);

/// Bytes above the panic-time RSP that the frame walk may read: the size of
/// the per-CPU kernel stacks.
const STACK_SPAN: u64 = 32 * 1024;
/// How long the panicking CPU waits for the others to park.
const PARK_WAIT_NS: i128 = 50_000_000;
/// How long the NIC may take to send the panic datagram.
const SEND_WAIT_NS: i128 = 50_000_000;
/// Polls that stand in for a 50 ms wait when the clock is not calibrated:
/// about 50 ms of `pause` loops on current x86 cores, less on older ones.
const UNTIMED_POLLS: u32 = 1_000_000;
/// How long `hatos.test=panic` waits for DHCP and a next hop before it panics
/// when a target is set.
const TEST_ROUTE_WAIT_NS: i128 = 60_000_000_000;
/// Line-status polls per byte before the panic path gives up on COM1.
const UART_SPINS: u32 = 100_000;

/// Panic-only buffers, used by the first panicking CPU alone.
struct Scratch {
    out: [u8; MAX_RECORD],
    frames: [u64; 1 + unwind::MAX_FRAMES],
    tx: [u8; MAX_FRAME],
}

struct ScratchCell(UnsafeCell<Scratch>);

// SAFETY: only the CPU that wins `PANIC.enter()` ever touches the cell.
unsafe impl Sync for ScratchCell {}

static SCRATCH: ScratchCell = ScratchCell(UnsafeCell::new(Scratch {
    out: [0; MAX_RECORD],
    frames: [0; 1 + unwind::MAX_FRAMES],
    tx: [0; MAX_FRAME],
}));

/// Remember the GOP framebuffer so the panic screen can be drawn on it.
pub(super) fn set_framebuffer(fb: gop::Framebuffer) {
    FB_WIDTH.store(fb.width, Ordering::Relaxed);
    FB_HEIGHT.store(fb.height, Ordering::Relaxed);
    FB_PITCH.store(fb.pitch, Ordering::Relaxed);
    FB_LENGTH.store(fb.length, Ordering::Relaxed);
    FB_BASE.store(fb.base, Ordering::Release);
}

/// Read the panic options from the kernel command line: the target from
/// `hatos.panic=IP:PORT` and the `hatos.test=panic` test switch.
pub(super) fn configure(cmdline: &[u8]) {
    let text = core::str::from_utf8(cmdline).unwrap_or("");
    if let Some(target) = kernel_core::obs::target::from_cmdline(text) {
        set_target(target);
    }
    TEST_PANIC.store(testopt::panic_requested(text), Ordering::Relaxed);
}

/// Set where panic records are sent.
pub(super) fn set_target(target: PanicTarget) {
    NET.set_target(target);
}

/// Record the interface MAC, the leased IPv4 address and the default gateway
/// (called when DHCP configures `eth0`).
pub(super) fn set_link(local_mac: [u8; 6], local_ip: [u8; 4], gateway: Option<[u8; 4]>) {
    NET.set_link(local_mac, local_ip, gateway);
}

/// Forget the lease (link down or DHCP deconfigured).
pub(super) fn clear_link() {
    NET.clear_link();
}

/// Learn next-hop MAC addresses from a received Ethernet frame.
pub(super) fn learn_frame(frame: &[u8]) {
    NET.learn(frame);
}

/// Test only: panic here when the command line has `hatos.test=panic`
/// (`just smoke-x86-rust-panic`). The record's `loc=` names the caller.
///
/// With a `hatos.panic=` target it first polls the network stack (at most
/// [`TEST_ROUTE_WAIT_NS`]) until DHCP has given a lease and a next hop is
/// known, so the smoke test can receive the datagram.
#[track_caller]
pub(super) fn test_panic_point() {
    if !TEST_PANIC.load(Ordering::Relaxed) {
        return;
    }
    if NET.target().is_some() {
        wait_for_route();
    }
    panic!("{}", testopt::TEST_PANIC);
}

/// Poll the network until a panic datagram could be built, or time runs out.
fn wait_for_route() {
    let mut probe = [0u8; 64];
    let mut budget = Budget::new(mono_ns(), TEST_ROUTE_WAIT_NS, 0);
    while prepare_panic_datagram(&NET, b"x", &mut probe).is_none() && budget.more(mono_ns()) {
        super::net::poll_now();
        core::hint::spin_loop();
    }
}

/// Send one finished panic frame on the boot NIC without locks or interrupts,
/// waiting at most [`SEND_WAIT_NS`] (or [`UNTIMED_POLLS`] polls) for it to
/// complete. Returns whether the NIC reported it sent.
fn transmit_panic_frame(frame: &[u8]) -> bool {
    let mut budget = Budget::new(mono_ns(), SEND_WAIT_NS, UNTIMED_POLLS);
    let mut more = || budget.more(mono_ns());
    if virtio_net::panic_send(frame, &mut more) {
        return true;
    }
    #[cfg(feature = "x86-hardware")]
    if super::igc::panic_send(frame, &mut more) {
        return true;
    }
    false
}

/// Stop-NMI entry for every CPU (vector 2 in both IDTs).
///
/// While a panic is in progress it counts the CPU in [`PARKED`] and halts it
/// with NMIs still blocked (no `iretq`), so nothing else draws or runs. Any
/// other NMI returns at once.
#[unsafe(naked)]
pub(super) unsafe extern "C" fn nmi_entry() {
    naked_asm!(
        "cmp byte ptr [rip + {stop}], 0",
        "je 4f",
        "lock inc qword ptr [rip + {parked}]",
        "3:",
        "cli",
        "hlt",
        "jmp 3b",
        "4:",
        "iretq",
        stop = sym STOP,
        parked = sym PARKED,
    );
}

fn mono_ns() -> Option<i128> {
    clock::time_ns(1).ok()
}

/// Stop the other CPUs with an NMI and wait briefly until they have parked.
///
/// The NMI reaches a CPU even with interrupts masked. A CPU that does not
/// park within [`PARK_WAIT_NS`] (or [`UNTIMED_POLLS`] polls when the clock is
/// not calibrated) is left running and the panic goes on.
fn stop_other_cpus() {
    STOP.store(true, Ordering::Release);
    let others = processors::count().saturating_sub(1);
    if others == 0 || !processors::nmi_others() {
        return;
    }
    let mut budget = Budget::new(mono_ns(), PARK_WAIT_NS, UNTIMED_POLLS);
    while PARKED.load(Ordering::Acquire) < others && budget.more(mono_ns()) {
        core::hint::spin_loop();
    }
}

/// RIP, RBP and RSP of the caller (inlined so they are the caller's).
#[expect(
    clippy::inline_always,
    reason = "the registers must be read in the panic handler's own frame"
)]
#[inline(always)]
fn registers() -> (u64, u64, u64) {
    let (pc, fp, sp): (u64, u64, u64);
    // SAFETY: reads the current instruction pointer, RBP and RSP only.
    unsafe {
        asm!(
            "lea {pc}, [rip]",
            "mov {fp}, rbp",
            "mov {sp}, rsp",
            pc = out(reg) pc,
            fp = out(reg) fp,
            sp = out(reg) sp,
            options(nomem, nostack, preserves_flags),
        );
    }
    (pc, fp, sp)
}

/// The loaded kernel image: every return address must point inside it.
fn image() -> AddrRange {
    unsafe extern "C" {
        static __ImageBase: u8;
    }
    let base = &raw const __ImageBase;
    // SAFETY: the UEFI loader copies the PE headers to the image base, and
    // the first section starts a page later, so this page is image memory.
    let headers = unsafe { core::slice::from_raw_parts(base, 4096) };
    let size = kernel_core::uefi::pe_image_size(headers).unwrap_or(0);
    let lo = base as u64;
    AddrRange {
        lo,
        hi: lo.saturating_add(u64::from(size)),
    }
}

/// A plausible return address: inside the image, right after a `CALL`.
fn is_return_address(image: AddrRange, ret: u64) -> bool {
    let window = X86_CALL_WINDOW as u64;
    if !image.contains(ret) || ret - image.lo < window {
        return false;
    }
    // SAFETY: the window lies inside the loaded image, which stays mapped.
    let before = unsafe { ((ret - window) as *const [u8; X86_CALL_WINDOW]).read_unaligned() };
    unwind::is_x86_call_site(&before)
}

/// Read one stack word if it lies in identity-mapped memory.
fn read_stack_word(addr: u64) -> Option<u64> {
    if !addr.is_multiple_of(8) || addr.checked_add(8)? > vm::IDENTITY_END as u64 {
        return None;
    }
    // SAFETY: `addr` is 8-byte aligned and below `IDENTITY_END`, which the
    // kernel tables map with present 2 MiB pages in every address space.
    Some(unsafe { (addr as *const u64).read_volatile() })
}

/// Write to COM1 without waiting forever: a UART that does not drain within
/// [`UART_SPINS`] polls is abandoned. Skips the GOP text mirror (`fb::put`).
fn serial_write(bytes: &[u8]) {
    if !COM1_PRESENT.load(Ordering::Relaxed) {
        return;
    }
    for &byte in bytes {
        if (byte == b'\n' && !uart_put(b'\r')) || !uart_put(byte) {
            COM1_PRESENT.store(false, Ordering::Relaxed);
            return;
        }
    }
}

fn uart_put(byte: u8) -> bool {
    for _ in 0..UART_SPINS {
        let status: u8;
        // SAFETY: COM1 line status, then transmit holding register, at CPL0.
        unsafe {
            asm!("in al, dx", in("dx") 0x3fd_u16, out("al") status, options(nomem, nostack, preserves_flags));
            if status & 0x20 != 0 {
                asm!("out dx, al", in("dx") 0x3f8_u16, in("al") byte, options(nomem, nostack, preserves_flags));
                return true;
            }
        }
        core::hint::spin_loop();
    }
    false
}

/// Draw the panic screen on the GOP framebuffer, if boot found one.
fn draw(text: &[u8]) {
    let base = FB_BASE.load(Ordering::Acquire);
    let Ok(length) = usize::try_from(FB_LENGTH.load(Ordering::Relaxed)) else {
        return;
    };
    if base == 0 || length == 0 {
        return;
    }
    // SAFETY: `gop::discover` checked that `base..base + length` is the
    // XRGB8888 framebuffer and lies below `IDENTITY_END`, which every address
    // space identity maps. The other CPUs are stopped or halted.
    let buf = unsafe { core::slice::from_raw_parts_mut(base as *mut u8, length) };
    if let Some(mut sink) = Xrgb8888Sink::new(
        buf,
        FB_WIDTH.load(Ordering::Relaxed),
        FB_HEIGHT.load(Ordering::Relaxed),
        FB_PITCH.load(Ordering::Relaxed),
        32,
    ) {
        screen::draw_panic(&mut sink, text);
        // SAFETY: a store fence only. Firmware may map the framebuffer
        // write-combining; drain those buffers before the CPU halts.
        unsafe { asm!("sfence", options(nostack, preserves_flags)) };
    }
}

/// The kernel panic path: one structured record to serial, ring, screen and
/// the network.
///
/// Masks interrupts, then takes the once-only guard: a second entry (a panic
/// inside this handler, or a second CPU) writes [`REENTRANT_LINE`] to COM1
/// and halts. The first entry stops the other CPUs, records RIP and walks the
/// RBP chain (bounded and checked, see `kernel_core::obs::unwind`; the kernel
/// is not built with frame pointers, so frames after RIP are call sites found
/// from whatever RBP holds), then writes the record to COM1, to [`RING`], to
/// the GOP framebuffer, and sends the panic datagram when the target and the
/// next hop are known. It never allocates and takes no lock.
pub(super) fn panic(info: &PanicInfo<'_>) -> ! {
    // SAFETY: masking interrupts on this CPU; it never unmasks them again.
    unsafe { asm!("cli", options(nomem, nostack)) };
    let (pc, fp, sp) = registers();
    if PANIC.enter() == Entry::Reentrant {
        serial_write(REENTRANT_LINE);
        halt();
    }
    stop_other_cpus();

    // SAFETY: this CPU won `PANIC.enter()`, so it is the only user of SCRATCH.
    let scratch = unsafe { &mut *SCRATCH.0.get() };
    scratch.frames[0] = pc;
    let image = image();
    let mut stack = AddrRange::above(sp, STACK_SPAN);
    if image.contains(sp) {
        // Per-CPU kernel stacks are image statics: do not read past the image.
        stack.hi = stack.hi.min(image.hi);
    }
    let walked = unwind::walk(
        fp,
        stack,
        |ret| is_return_address(image, ret),
        read_stack_word,
        &mut scratch.frames[1..],
    );
    let cpu = u8::try_from(processors::current()).unwrap_or(u8::MAX);
    let pid = u32::try_from(user::current_pid()).unwrap_or(0);
    let now = mono_ns().and_then(|ns| u64::try_from(ns).ok()).unwrap_or(0);
    let n = build_panic_record(
        &mut scratch.out,
        cpu,
        pid,
        now,
        b"kernel",
        &format_args!("{}", info.message()),
        info.location().map(|l| (l.file(), l.line())),
        &scratch.frames[..=walked],
    );
    let text = &scratch.out[..n];
    serial_write(text);
    if !text.ends_with(b"\n") {
        serial_write(b"\n");
    }
    RING.push(text);
    draw(text);
    if let Some(len) = prepare_panic_datagram(&NET, text, &mut scratch.tx) {
        let _ = transmit_panic_frame(&scratch.tx[..len]);
    }
    halt()
}
