//! Kernel observability glue for x86-64: the event ring, the panic handler and
//! the cached panic target.
//!
//! # Panic target
//!
//! [`SOURCES`] keeps the target from each source: `hatos.panic=` on the
//! command line ([`configure`]), `/proc/hatos/panic-target`
//! ([`write_panic_target`], fed from `/etc/hatos/panic-target` by userland)
//! and DHCP option 224 ([`dhcp_configured`]). After every change the target
//! in effect (command line, then file, then DHCP) is copied to [`NET`] for
//! the panic path. A change of the target in effect writes a serial line and
//! a `log`/`info` record `msg=panic target IP:PORT source=SOURCE` to [`RING`].
//! When the first lease arrives with no target from any source, one
//! `log`/`warn` record `msg=no panic target` goes to [`RING`].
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
    buildid,
    evring::{EventRing, SLOT},
    frame::MAX_FRAME,
    panicnet::{PanicNet, prepare_panic_datagram},
    panicpath::{Entry, PanicState, REENTRANT_LINE, build_panic_record},
    record::{self, Kind, MAX_RECORD, Record, Severity},
    screen,
    sink::Xrgb8888Sink,
    target::{PanicTarget, Source, TargetSources},
    testopt,
    unwind::{self, AddrRange, X86_CALL_WINDOW},
};

/// Kernel event ring (flight recorder), drained by userland in later phases.
pub(super) static RING: EventRing<256> = EventRing::new();

static PANIC: PanicState = PanicState::new();
/// Link state and target for the panic datagram (see `kernel_core::obs::panicnet`).
static NET: PanicNet = PanicNet::new();
/// The panic target from each source; the one in effect is copied to [`NET`].
static SOURCES: TargetSources = TargetSources::new();
/// A DHCP lease has been configured at least once.
static DHCP_DONE: AtomicBool = AtomicBool::new(false);
/// The "no panic target" record has been written.
static NO_TARGET_WARNED: AtomicBool = AtomicBool::new(false);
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
/// Hard poll cap of the panic waits (about a second of `pause` loops): ends
/// a wait whose clock reads but does not move.
const PANIC_HARD_POLLS: u32 = 20 * UNTIMED_POLLS;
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
    set_target(
        Source::Cmdline,
        kernel_core::obs::target::from_cmdline(text),
    );
    TEST_PANIC.store(testopt::panic_requested(text), Ordering::Relaxed);
}

/// Set (or forget) the panic target from one source, then apply the one in
/// effect. Logs a serial line and an `info` record when the target in effect
/// changes.
pub(super) fn set_target(source: Source, target: Option<PanicTarget>) {
    SOURCES.set(source, target);
    apply_target();
}

/// Copy the target in effect to [`NET`].
fn apply_target() {
    let before = NET.target();
    let Some((target, source)) = SOURCES.effective_source() else {
        NET.clear_target();
        if before.is_some() {
            super::serial("panic target: none\r\n");
        }
        return;
    };
    NET.set_target(target);
    if before != Some(target) {
        let [a, b, c, d] = target.ip;
        let line = alloc::format!(
            "panic target {a}.{b}.{c}.{d}:{} source={}",
            target.port,
            source.as_str()
        );
        super::serial(&alloc::format!("{line}\r\n"));
        emit(Severity::Info, alloc::format!("msg={line}").as_bytes());
    }
}

/// A DHCP lease was configured or renewed; `option` is the panic target from
/// its option 224. The first lease with no target from any source writes
/// one `msg=no panic target` warning record.
pub(super) fn dhcp_configured(option: Option<PanicTarget>) {
    set_target(Source::Dhcp, option);
    DHCP_DONE.store(true, Ordering::Release);
    if SOURCES.effective().is_none() && !NO_TARGET_WARNED.swap(true, Ordering::AcqRel) {
        super::serial("panic target: none (no hatos.panic=, file or DHCP option 224)\r\n");
        emit(Severity::Warn, b"msg=no panic target");
    }
}

/// Apply one write to `/proc/hatos/panic-target` (see
/// `kernel_core::procfs::panic_target_write`). Returns the bytes accepted.
pub(super) fn write_panic_target(data: &[u8]) -> Result<usize, i64> {
    kernel_core::procfs::panic_target_write(&SOURCES, data)?;
    apply_target();
    Ok(data.len())
}

/// Encode a kernel `log` record and push it to [`RING`]. Never blocks.
fn emit(severity: Severity, body: &[u8]) {
    let mut buf = [0u8; SLOT];
    let n = record::encode(
        &Record {
            kind: Kind::Log,
            severity,
            cpu: u8::try_from(processors::current()).unwrap_or(u8::MAX),
            pid: 0,
            tid: 0,
            mono_ns: mono_ns().and_then(|ns| u64::try_from(ns).ok()).unwrap_or(0),
            comm: b"kernel",
            body,
        },
        &mut buf,
    );
    if n > 0 {
        RING.push(&buf[..n]);
    }
}

/// Where a new reader of `/proc/hatos/events` starts.
pub(super) fn events_start() -> u64 {
    kernel_core::procfs::events_start(&RING)
}

/// Whether a reader at `cursor` of `/proc/hatos/events` has data (`POLLIN`).
pub(super) fn events_pending(cursor: u64) -> bool {
    kernel_core::procfs::events_pending(&RING, cursor)
}

/// One read of `/proc/hatos/events` (see `kernel_core::procfs::read_event`).
pub(super) fn read_events(cursor: &mut u64, out: &mut [u8]) -> Result<usize, i64> {
    kernel_core::procfs::read_event(&RING, cursor, out)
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
/// With a target or a NIC it first polls the network stack (at most
/// [`TEST_ROUTE_WAIT_NS`]) until DHCP has given a lease and, when a target
/// is known (from any source, DHCP option 224 included), a next hop, so the
/// smoke test can receive the datagram.
#[track_caller]
pub(super) fn test_panic_point() {
    if !TEST_PANIC.load(Ordering::Relaxed) {
        return;
    }
    if NET.target().is_some() || super::net::has_eth0() {
        wait_for_route();
    }
    panic!("{}", testopt::TEST_PANIC);
}

/// Poll the network until a panic datagram could be built, or DHCP finished
/// without a target, or time runs out.
fn wait_for_route() {
    let mut probe = [0u8; 64];
    let mut budget = Budget::new(mono_ns(), TEST_ROUTE_WAIT_NS, 0);
    let ready = |probe: &mut [u8]| {
        prepare_panic_datagram(&NET, b"x", probe).is_some()
            || (DHCP_DONE.load(Ordering::Acquire) && NET.target().is_none())
    };
    while !ready(&mut probe) && budget.more(mono_ns()) {
        super::net::poll_now();
        core::hint::spin_loop();
    }
    if !ready(&mut probe) {
        super::serial(
            "hatos.test=panic: no route to the panic target in time; panicking anyway\r\n",
        );
    }
}

/// Send one finished panic frame on the boot NIC without locks or interrupts,
/// waiting at most [`SEND_WAIT_NS`] (or [`UNTIMED_POLLS`] polls) for it to
/// complete. Returns whether the NIC reported it sent.
///
/// One budget covers both drivers: only one of them has a device (each
/// returns at once when it was not opened), and the total wait stays
/// bounded by a single [`SEND_WAIT_NS`] even if both were tried.
fn transmit_panic_frame(frame: &[u8]) -> bool {
    let mut budget =
        Budget::new(mono_ns(), SEND_WAIT_NS, UNTIMED_POLLS).with_hard_cap(PANIC_HARD_POLLS);
    let mut more = || budget.more(mono_ns());
    let sent = virtio_net::panic_send(frame, &mut more);
    #[cfg(feature = "x86-hardware")]
    let sent = sent || super::igc::panic_send(frame, &mut more);
    sent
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
/// not calibrated) is left running and the panic goes on. Returns whether
/// every other CPU parked (always true on a single CPU).
fn stop_other_cpus() -> bool {
    STOP.store(true, Ordering::Release);
    let others = processors::count().saturating_sub(1);
    if others == 0 {
        return true;
    }
    if !processors::nmi_others() {
        return false;
    }
    let mut budget =
        Budget::new(mono_ns(), PARK_WAIT_NS, UNTIMED_POLLS).with_hard_cap(PANIC_HARD_POLLS);
    while PARKED.load(Ordering::Acquire) < others && budget.more(mono_ns()) {
        core::hint::spin_loop();
    }
    PARKED.load(Ordering::Acquire) >= others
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
    // space identity maps. No other Rust reference to the framebuffer exists:
    // the text console (`fb::put`) and the display path write through raw
    // pointers, and userland through its page mapping. A CPU that did not
    // park could still write pixels that way; the screen could then show
    // mixed pixels, which is the accepted cost of never waiting for it.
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
/// next hop are known and every other CPU parked (a CPU still running might
/// be inside the NIC driver's own send path). It never allocates and takes
/// no lock.
pub(super) fn panic(info: &PanicInfo<'_>) -> ! {
    // SAFETY: masking interrupts on this CPU; it never unmasks them again.
    unsafe { asm!("cli", options(nomem, nostack)) };
    let (pc, fp, sp) = registers();
    if PANIC.enter() == Entry::Reentrant {
        serial_write(REENTRANT_LINE);
        halt();
    }
    let all_parked = stop_other_cpus();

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
        buildid::build_id(),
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
    if !all_parked {
        serial_write(b"panic: a CPU did not stop; no panic datagram\n");
    } else if let Some(len) = prepare_panic_datagram(&NET, text, &mut scratch.tx) {
        let _ = transmit_panic_frame(&scratch.tx[..len]);
    }
    halt()
}
