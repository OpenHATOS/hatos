//! Discover enabled processors before ExitBootServices and start them after
//! takeover. The low trampoline belongs to the loader, never to the frame pool.
use super::{AllocatePages, clock, fail, serial, serial_hex, user};
use core::{
    arch::{asm, global_asm},
    hint::spin_loop,
    ptr,
    sync::atomic::{AtomicUsize, Ordering},
};

pub(super) const MAX_CPUS: usize = 64;
const APIC_BASE: u32 = 0x1b;
const EXTENDED: u64 = 1 << 10;
const ENABLED: u64 = 1 << 11;
const ICR: usize = 0x300;
const TIMER: usize = 0x320;
pub(super) const TICK: usize = 0xe0;
pub(super) const KICK: usize = 0xe1;
static ONLINE: AtomicUsize = AtomicUsize::new(1);
// The BSP alone admits CPUs. An AP which reports ready after the deadline
// stays parked and cannot change the affinity mask or receive work.
static READY: AtomicUsize = AtomicUsize::new(0);
static QUANTUM: AtomicUsize = AtomicUsize::new(0);
static mut IDS: [u32; MAX_CPUS] = [0; MAX_CPUS];

pub(super) fn count() -> usize {
    ONLINE.load(Ordering::Acquire)
}

pub(super) fn mask() -> u64 {
    u64::MAX >> (MAX_CPUS - count())
}

fn msr(index: u32) -> u64 {
    let (lo, hi): (u32, u32);
    // SAFETY: Only architectural APIC and PAT registers are used at CPL0.
    unsafe { asm!("rdmsr", in("ecx") index, out("eax") lo, out("edx") hi, options(nostack)) };
    u64::from(hi) << 32 | u64::from(lo)
}

#[derive(Clone, Copy)]
struct Apic(u64);

impl Apic {
    fn local() -> Self {
        Self(msr(APIC_BASE))
    }

    fn read(self, offset: usize) -> u32 {
        if self.0 & EXTENDED != 0 {
            return msr(0x800 + (offset >> 4) as u32) as u32;
        }
        // SAFETY: The enabled xAPIC page is identity mapped and uncached.
        unsafe { ptr::read_volatile(((self.0 as usize & !0xfff) + offset) as *const u32) }
    }

    fn write(self, offset: usize, value: u32) {
        // SAFETY: The caller uses writable local APIC registers only, via
        // either the x2APIC MSRs or the uncached xAPIC mapping.
        unsafe {
            if self.0 & EXTENDED != 0 {
                user::write_msr(0x800 + (offset >> 4) as u32, u64::from(value));
            } else {
                ptr::write_volatile(((self.0 as usize & !0xfff) + offset) as *mut u32, value);
            }
        }
    }

    fn id(self) -> u32 {
        let id = self.read(0x20);
        if self.0 & EXTENDED != 0 { id } else { id >> 24 }
    }

    fn send(self, id: u32, message: u32) {
        if self.0 & EXTENDED != 0 {
            // SAFETY: The x2APIC ICR is a single 64-bit MSR.
            unsafe { user::write_msr(0x830, u64::from(id) << 32 | u64::from(message)) };
        } else {
            let limit = now() + 100_000_000;
            while self.read(ICR) & (1 << 12) != 0 {
                if now() >= limit {
                    fail("APIC delivery stalled");
                }
                spin_loop();
            }
            self.write(ICR + 16, id << 24);
            self.write(ICR, message);
        }
    }

    fn enable(self) {
        self.write(0x80, 0); // task priority
        self.write(0x350, 1 << 16); // mask legacy LINT0 and LINT1
        self.write(0x360, 1 << 16);
        self.write(TIMER, 1 << 16);
        self.write(0xf0, 0x1ff); // software enable, spurious vector 255
    }
}

pub(super) fn eoi() {
    Apic::local().write(0xb0, 0);
}

/// ICR: NMI delivery, level assert, to all processors excluding self.
const NMI_OTHERS: u32 = (3 << 18) | (1 << 14) | (4 << 8);
/// xAPIC delivery-status polls before the panic path gives up on the ICR.
const ICR_SPINS: u32 = 1_000_000;

/// Panic only: send an NMI to every other CPU. Never fails the boot and never
/// waits without bound. Returns whether the NMI was sent.
pub(super) fn nmi_others() -> bool {
    if count() <= 1 {
        return false;
    }
    let apic = Apic::local();
    if apic.0 & EXTENDED != 0 {
        // SAFETY: The x2APIC ICR is a single 64-bit MSR; the shorthand needs
        // no destination.
        unsafe { user::write_msr(0x830, u64::from(NMI_OTHERS)) };
        return true;
    }
    for _ in 0..ICR_SPINS {
        if apic.read(ICR) & (1 << 12) == 0 {
            apic.write(ICR + 16, 0);
            apic.write(ICR, NMI_OTHERS);
            return true;
        }
        spin_loop();
    }
    false
}

/// Index of the calling CPU in the online set (0 for the boot CPU, before
/// the APs start, and for an AP whose startup timed out).
pub(super) fn current() -> usize {
    let online = count();
    if online <= 1 {
        return 0;
    }
    let id = Apic::local().id();
    // SAFETY: `start` writes each AP's APIC ID before it publishes the online
    // count, and nothing changes them afterwards. The boot CPU has no entry.
    (1..online).find(|&i| unsafe { IDS[i] } == id).unwrap_or(0)
}

pub(super) fn kick(index: usize) {
    // SAFETY: Only the boot CPU sends work, after publishing the online set.
    let id = unsafe { IDS[index] };
    Apic::local().send(id, KICK as u32);
}

pub(super) fn now() -> i128 {
    clock::time_ns(1).unwrap_or_else(|_| fail("APIC requires a calibrated clock"))
}

fn delay(us: i128) {
    let end = now() + us * 1000;
    while now() < end {
        spin_loop();
    }
}

pub(super) fn timer() {
    let apic = Apic::local();
    apic.write(0x3e0, 3); // divide by 16
    apic.write(0x380, u32::MAX);
    delay(10_000);
    let ticks = u32::MAX - apic.read(0x390);
    if ticks == 0 {
        fail("local APIC timer did not advance");
    }
    QUANTUM.store(ticks as usize, Ordering::Relaxed);
    apic.write(TIMER, TICK as u32);
    rearm();
}

// Start a fresh user quantum after switching the active mappings. Otherwise
// a slow switch can consume every tick before the new thread executes.
pub(super) fn rearm() {
    Apic::local().write(0x380, QUANTUM.load(Ordering::Relaxed) as u32);
}

// EFI_MP_SERVICES_PROTOCOL. The first two methods give us the firmware's
// enabled processor set and hardware APIC IDs, including noncontiguous IDs.
const MP_GUID: [u8; 16] = [
    0x05, 0xa6, 0xdd, 0x3f, 0x6e, 0xa7, 0x46, 0x4f, 0xad, 0x29, 0x12, 0xf4, 0x53, 0x1b, 0x3d, 0x08,
];
type Locate = unsafe extern "efiapi" fn(*const u8, usize, *mut *const Mp) -> usize;
#[repr(C)]
struct Mp {
    count: unsafe extern "efiapi" fn(*const Mp, *mut usize, *mut usize) -> usize,
    info: unsafe extern "efiapi" fn(*const Mp, usize, *mut Info) -> usize,
}
#[repr(C)]
#[derive(Default)]
struct Info {
    id: u64,
    status: u32,
    location: [u32; 3],
    extended: [u32; 6],
}

pub(super) struct Boot {
    page: usize,
    ids: [u32; MAX_CPUS],
    len: usize,
}

pub(super) fn prepare(services: *const usize, allocate: AllocatePages) -> Option<Boot> {
    let mut mp = ptr::null();
    let mut total = 0;
    let mut enabled = 0;
    // SAFETY: EFI boot services are live; LocateProtocol is slot 37 after
    // the table header. The returned interface remains valid until exit.
    unsafe {
        let locate: Locate = core::mem::transmute(services.add(40).read());
        if locate(MP_GUID.as_ptr(), 0, &raw mut mp) != 0
            || mp.is_null()
            || ((*mp).count)(mp, &raw mut total, &raw mut enabled) != 0
            || enabled < 2
        {
            return None;
        }
        let mut result = Boot {
            page: 0,
            ids: [0; MAX_CPUS],
            len: 0,
        };
        for index in 0..total {
            let mut info = Info::default();
            if ((*mp).info)(mp, index, &raw mut info) == 0
                && info.status & 7 == 6 // healthy, enabled, not the BSP
                && let Ok(id) = u32::try_from(info.id)
                && !result.ids[..result.len].contains(&id)
            {
                result.ids[result.len] = id;
                result.len += 1;
                if result.len == MAX_CPUS - 1 {
                    break;
                }
            }
        }
        let mut page = 0x9ffff;
        if result.len == 0
            || allocate(1, 2, 2, &raw mut page) != 0
            || !(0x1000..0x9f000).contains(&page)
        {
            return None;
        }
        result.page = page as usize;
        Some(result)
    }
}

// INIT/SIPI starts in 16-bit real mode with CS pointing at the copied page.
// No relocations or stack accesses before the far jump into 64-bit code.
global_asm!(
    r#"
    .text
    .balign 16
    .global ap_trampoline
ap_trampoline:
    .code16
    cli
    cld
    mov ax, cs
    mov ds, ax
    movzx ebx, ax
    shl ebx, 4
    lgdt [0x104]
    mov eax, 0x620
    mov cr4, eax
    mov eax, dword ptr [0x100]
    mov cr3, eax
    mov ecx, 0xc0000080
    rdmsr
    or eax, 0x901
    wrmsr
    mov eax, 0x80010033
    mov cr0, eax
    .byte 0x66, 0xff, 0x2e, 0x10, 0x01
    .code64
    .global ap_long
ap_long:
    mov rax, [rbx + 0x170]
    mov cr3, rax
    mov ax, 0x10
    mov ss, ax
    mov ds, ax
    mov es, ax
    mov rsp, [rbx + 0x120]
    mov rdi, [rbx + 0x130]
    call qword ptr [rbx + 0x128]
    ud2
    .global ap_end
ap_end:
"#
);
unsafe extern "C" {
    static ap_trampoline: u8;
    static ap_long: u8;
    static ap_end: u8;
}

pub(super) fn start(boot: Option<Boot>, root: *mut u64) {
    let apic = Apic::local();
    if apic.0 & ENABLED == 0 || apic.0 >> 32 != 0 {
        fail("unsupported APIC location");
    }
    // SAFETY: Mask the legacy PIC before allowing interrupts in userspace.
    unsafe {
        super::outb(0x21, 0xff);
        super::outb(0xa1, 0xff);
    }
    apic.enable();
    if let Some(boot) = boot {
        let page = boot.page as *mut u8;
        let source = &raw const ap_trampoline;
        let len = (&raw const ap_end).addr() - source.addr();
        assert!(len <= 0x100);
        // SAFETY: `page` is the reserved low page. Place the transition GDT,
        // CR3 and the far pointer outside the position-independent code.
        unsafe {
            ptr::copy_nonoverlapping(source, page, len);
            // Real mode can only load a 32-bit CR3. The second reserved
            // page mirrors the PML4 until long mode can load the full
            // kernel root, which can be above 4 GiB on desktop profiles.
            ptr::copy_nonoverlapping(root, page.add(4096).cast::<u64>(), 512);
            page.add(0x100).cast::<u32>().write(boot.page as u32 + 4096);
            page.add(0x170).cast::<usize>().write(root as usize);
            page.add(0x104).cast::<u16>().write(23);
            page.add(0x106)
                .cast::<u32>()
                .write_unaligned(boot.page as u32 + 0x140);
            let long = boot.page + ((&raw const ap_long).addr() - source.addr());
            page.add(0x110).cast::<u32>().write(long as u32);
            page.add(0x114).cast::<u16>().write(8);
            page.add(0x140).cast::<[u64; 3]>().write([
                0,
                0x00af_9a00_0000_ffff,
                0x00cf_9200_0000_ffff,
            ]);
            page.add(0x128)
                .cast::<usize>()
                .write(ap_main as *const () as usize);
            page.add(0x160).cast::<u64>().write(msr(0x277));
            page.add(0x168).cast::<u64>().write(apic.0 & EXTENDED);
        }
        'startup: for &id in &boot.ids[..boot.len] {
            if id == apic.id() || (id >= 255 && apic.0 & EXTENDED == 0) {
                continue;
            }
            let index = count();
            // SAFETY: Startup is serialized. The previous AP has published
            // readiness and no longer reads this page before we reuse it.
            unsafe {
                IDS[index] = id;
                page.add(0x120).cast::<usize>().write(user::ap_stack(index));
                page.add(0x130).cast::<usize>().write(boot.page);
                page.add(0x138).cast::<usize>().write(index);
            }
            apic.send(id, 0xc500);
            delay(10_000);
            let sipi = 0x4600 | (boot.page >> 12) as u32;
            apic.send(id, sipi);
            delay(200);
            if READY.load(Ordering::Acquire) != index {
                apic.send(id, sipi);
            }
            let deadline = now() + 1_000_000_000;
            while READY.load(Ordering::Acquire) != index {
                if now() > deadline {
                    // A late AP may still read the startup page or use its
                    // stack. Leave both reserved and never reuse this index.
                    serial("HATOS x86 CPU startup timed out, APIC ID=");
                    serial_hex(u64::from(id));
                    serial("\r\n");
                    break 'startup;
                }
                spin_loop();
            }
            ONLINE.store(index + 1, Ordering::Release);
        }
    }
    serial("HATOS x86 online CPUs=");
    serial_hex(count() as u64);
    serial("\r\n");
}

extern "sysv64" fn ap_main(page: *const u8) -> ! {
    // SAFETY: The boot CPU owns this page until the release store below.
    let index = unsafe {
        if page.add(0x168).cast::<u64>().read() != 0 {
            user::write_msr(APIC_BASE, msr(APIC_BASE) | EXTENDED);
        }
        user::write_msr(0x277, page.add(0x160).cast::<u64>().read());
        page.add(0x138).cast::<usize>().read()
    };
    user::init_ap(index);
    Apic::local().enable();
    READY.store(index, Ordering::Release);
    user::park(index)
}
