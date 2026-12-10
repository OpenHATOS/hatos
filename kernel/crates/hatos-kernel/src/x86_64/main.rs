//! Experimental single-process x86-64 UEFI kernel entry.
#![no_std]
#![no_main]
#![expect(
    unsafe_code,
    reason = "x86-64 privileged instructions and UEFI firmware interfaces"
)]

extern crate alloc;

use core::{
    arch::asm,
    panic::PanicInfo,
    ptr::{addr_of, addr_of_mut},
};

struct KernelHeap(core::cell::UnsafeCell<linked_list_allocator::Heap>);

// SAFETY: The kernel runs on a single CPU and no interrupt or exception path
// allocates, so accesses to the heap never overlap.
unsafe impl Sync for KernelHeap {}

// SAFETY: Allocation requests are forwarded to the heap, which returns null on
// failure, and `deallocate` only receives pointers this allocator returned.
unsafe impl core::alloc::GlobalAlloc for KernelHeap {
    unsafe fn alloc(&self, layout: core::alloc::Layout) -> *mut u8 {
        // SAFETY: Single CPU, see the `Sync` impl.
        unsafe { (*self.0.get()).allocate_first_fit(layout) }
            .map_or(core::ptr::null_mut(), core::ptr::NonNull::as_ptr)
    }

    unsafe fn dealloc(&self, pointer: *mut u8, layout: core::alloc::Layout) {
        if let Some(pointer) = core::ptr::NonNull::new(pointer) {
            // SAFETY: Single CPU, and the pointer came from `alloc` above.
            unsafe { (*self.0.get()).deallocate(pointer, layout) };
        }
    }
}

#[global_allocator]
static ALLOCATOR: KernelHeap = KernelHeap(core::cell::UnsafeCell::new(
    linked_list_allocator::Heap::empty(),
));

const EFI_CONVENTIONAL_MEMORY: u32 = 7;
/// Keep clear of the legacy low megabytes and the firmware's early structures.
const HEAP_FLOOR: u64 = 32 << 20;
const HEAP_LIMIT: u64 = 3 << 30;
const HEAP_MAX: u64 = 256 << 20;

/// Gives the allocator the largest free region of the UEFI memory map that the
/// identity map covers. Returns its size in bytes, or zero when none exists.
fn init_heap(entries: usize, entry_size: usize) -> u64 {
    let mut best = (0u64, 0u64);
    for index in 0..entries {
        // SAFETY: GetMemoryMap filled `entries` descriptors of `entry_size` bytes
        // in MEMORY_MAP, and the buffer is only read here.
        let (kind, start, pages) = unsafe {
            let descriptor = addr_of!(MEMORY_MAP).cast::<u8>().add(index * entry_size);
            (
                descriptor.cast::<u32>().read(),
                descriptor.add(8).cast::<u64>().read_unaligned(),
                descriptor.add(24).cast::<u64>().read_unaligned(),
            )
        };
        if kind != EFI_CONVENTIONAL_MEMORY {
            continue;
        }
        let begin = start.max(HEAP_FLOOR);
        let end = (start + pages * 4096).min(HEAP_LIMIT);
        if end > begin && end - begin > best.1 - best.0 {
            best = (begin, end);
        }
    }
    let size = (best.1 - best.0).min(HEAP_MAX);
    if size < (1 << 20) {
        return 0;
    }
    // SAFETY: The region is firmware-reported conventional memory inside the
    // identity map, not used by the image, its stack, or any table, and is
    // handed to the allocator exactly once.
    unsafe { (*ALLOCATOR.0.get()).init(best.0 as *mut u8, size as usize) };
    size
}

#[cfg(has_initramfs)]
static INITRAMFS: &[u8] = include_bytes!(env!("HATOS_INITRAMFS_CPIO"));
#[cfg(not(has_initramfs))]
static INITRAMFS: &[u8] = &[];

const INVALID_PARAMETER: usize = (1 << 63) | 2;
const FOUR_GIB: usize = 1 << 32;

type GetMemoryMap =
    unsafe extern "efiapi" fn(*mut usize, *mut u8, *mut usize, *mut usize, *mut u32) -> usize;
type ExitBootServices = unsafe extern "efiapi" fn(usize, usize) -> usize;

#[repr(C, align(8))]
struct MemoryMap([u8; 65536]);

#[repr(C, align(4096))]
struct PageTables([[u64; 512]; 14]);

#[repr(C, packed)]
struct DescriptorTable {
    limit: u16,
    base: u64,
}

static mut MEMORY_MAP: MemoryMap = MemoryMap([0; 65536]);
static mut TABLES: PageTables = PageTables([[0; 512]; 14]);
static mut IDT: [[u64; 2]; 256] = [[0; 2]; 256];
mod fb;
mod font;
mod igc;
mod pci;
mod user;
mod xhci;

#[unsafe(no_mangle)]
extern "efiapi" fn efi_main(image: usize, system_table: *const usize) -> usize {
    serial_init();
    serial("HATOS x86 kernel: UEFI entry\r\n");

    // SAFETY: OVMF supplies a valid 64-bit EFI_SYSTEM_TABLE. Its BootServices
    // field is at byte 96. EFI_BOOT_SERVICES has a 24-byte header followed by
    // pointers in specification order (GetMemoryMap index 4, ExitBootServices index 26).
    let (get_map, exit_boot_services) = unsafe {
        let boot_services = system_table.add(12).read() as *const usize;
        (
            core::mem::transmute::<usize, GetMemoryMap>(boot_services.add(7).read()),
            core::mem::transmute::<usize, ExitBootServices>(boot_services.add(29).read()),
        )
    };

    // SAFETY: boot services are still live until ExitBootServices succeeds.
    unsafe { fb::init(system_table.add(12).read() as *const usize) };
    serial("HATOS x86 kernel: framebuffer console enabled if GOP was found\r\n");

    for _ in 0..3 {
        let (mut size, mut key, mut entry_size, mut version) = (65536, 0, 0, 0);
        // SAFETY: The caller owns the writable map buffer and all output slots.
        // Its static backing remains in the loaded image after boot services exit.
        let status = unsafe {
            get_map(
                &raw mut size,
                addr_of_mut!(MEMORY_MAP).cast(),
                &raw mut key,
                &raw mut entry_size,
                &raw mut version,
            )
        };
        if status != 0 || size == 0 || entry_size == 0 {
            fail("GetMemoryMap failed or returned an empty map");
        }
        // SAFETY: The map key is from the latest successful GetMemoryMap call.
        let status = unsafe { exit_boot_services(image, key) };
        if status == 0 {
            // SAFETY: The VM now owns the boot-services memory map. Disable
            // maskable interrupts before replacing firmware CPU tables.
            unsafe { asm!("cli", options(nomem, nostack)) };
            serial("HATOS x86 kernel: ExitBootServices succeeded, map entries=");
            serial_hex((size / entry_size) as u64);
            serial("\r\n");
            let heap = init_heap(size / entry_size, entry_size);
            serial("HATOS x86 kernel: heap bytes=");
            serial_hex(heap);
            serial("\r\n");
            if heap != 0 {
                let probe = alloc::vec![0xa5_u8; 1 << 20];
                serial("HATOS x86 kernel: heap probe sum=");
                serial_hex(probe.iter().map(|byte| u64::from(*byte)).sum());
                serial("\r\n");
            }
            pci::scan(|found| {
                serial("pci ");
                serial_hex(
                    u64::from(found.bus) << 16
                        | u64::from(found.device) << 8
                        | u64::from(found.function),
                );
                serial(" ");
                serial_hex(u64::from(found.vendor) << 16 | u64::from(found.id));
                serial(" class=");
                serial_hex(u64::from(found.class));
                serial("\r\n");
                if let Some(report) = xhci::probe(found) {
                    serial("xhci ");
                    serial_hex(u64::from(report.location));
                    serial(" version=");
                    serial_hex(u64::from(report.version));
                    serial(" ports=");
                    serial_hex(u64::from(report.ports));
                    serial(" connected=");
                    serial_hex(u64::from(report.connected));
                    serial(if report.reset_ok {
                        " reset=ok"
                    } else {
                        " reset=FAILED"
                    });
                    serial(if report.noop_ok {
                        " noop+slot=ok"
                    } else {
                        " noop+slot=FAILED"
                    });
                    for word in report.detail {
                        serial(" ");
                        serial_hex(u64::from(word));
                    }
                    serial(" dev=");
                    for word in report.device {
                        serial_hex(u64::from(word));
                        serial(" ");
                    }
                    serial("\r\n");
                }
                if let Some(report) = igc::probe(found) {
                    serial("igc ");
                    serial_hex(u64::from(report.location));
                    serial(" bar=");
                    serial_hex(u64::from(report.base));
                    serial(" status=");
                    serial_hex(u64::from(report.status));
                    serial(" mac=");
                    serial_hex(u64::from(report.mac[1]));
                    serial_hex(u64::from(report.mac[0]));
                    serial(" dhcp=");
                    for word in report.dhcp {
                        serial_hex(u64::from(word));
                        serial(" ");
                    }
                    serial("\r\n");
                }
            });
            enter_kernel();
        }
        if status != INVALID_PARAMETER {
            fail("ExitBootServices failed");
        }
    }
    fail("memory map key kept changing");
}

fn enter_kernel() -> ! {
    let root = addr_of_mut!(TABLES).cast::<u64>();
    let stack: usize;
    let cr4: u64;
    // SAFETY: Register reads have no side effects. This runs at CPL0 in OVMF.
    unsafe {
        asm!("mov {}, rsp", out(reg) stack, options(nomem, nostack, preserves_flags));
        asm!("mov {}, cr4", out(reg) cr4, options(nomem, nostack, preserves_flags));
    }
    for (name, value) in [
        ("cr4", cr4),
        ("stack", stack as u64),
        ("tables", root as u64),
        ("code", enter_kernel as *const () as u64),
        ("memmap", addr_of!(MEMORY_MAP) as u64),
        ("idt", addr_of!(IDT) as u64),
    ] {
        serial(name);
        serial("=");
        serial_hex(value);
        serial("\r\n");
    }
    if cr4 & (1 << 12) != 0
        || stack >= FOUR_GIB
        || root as usize + size_of::<PageTables>() > FOUR_GIB
        || enter_kernel as *const () as usize >= FOUR_GIB
        || addr_of!(MEMORY_MAP) as usize >= FOUR_GIB
        || addr_of!(IDT) as usize >= FOUR_GIB
    {
        fail("requires OVMF four-level paging and a low-memory image and stack");
    }

    let program = user::load(
        kernel_core::cpio::iter(INITRAMFS)
            .find_map(|entry| {
                let entry = entry.unwrap_or_else(|_| fail("invalid initramfs entry"));
                (entry.path.trim_start_matches('/') == "init"
                    && entry.mode & 0o170_000 == 0o100_000
                    && entry.mode & 0o111 != 0)
                    .then_some(entry.data)
            })
            .unwrap_or_else(|| fail("initramfs has no executable /init")),
    );
    serial("HATOS x86 kernel: before CR3 switch\r\n");
    // SAFETY: TABLES occupies aligned writable pages in the identity-mapped
    // EFI image. The four page directories cover the first 4 GiB with 2 MiB
    // supervisor pages. The checked code, stack, and tables stay mapped.
    unsafe {
        root.write(root.add(512) as u64 | 7);
        for directory in 0..4 {
            let table = root.add((directory + 2) * 512);
            root.add(512 + directory).write(table as u64 | 7);
            for entry in 0..512 {
                let physical = ((directory * 512 + entry) as u64) << 21;
                let cache_flags = if directory == 3 { 0x18 } else { 0 };
                table.add(entry).write(physical | 0x83 | cache_flags);
            }
        }
        user::enable_nx();
        user::map(root);
        asm!("mov cr3, {}", in(reg) root, options(nostack, preserves_flags));
    }
    let active: usize;
    // SAFETY: Reading CR3 at CPL0 leaves the page tables unchanged.
    unsafe { asm!("mov {}, cr3", out(reg) active, options(nomem, nostack, preserves_flags)) };
    if active != root as usize {
        fail("CR3 readback did not match probe table");
    }
    serial("HATOS x86 kernel: kernel CR3=");
    serial_hex(active as u64);
    serial("\r\n");
    user::enter(program)
}

unsafe fn outb(port: u16, value: u8) {
    // SAFETY: The caller selects a VM I/O device register and runs at CPL0.
    unsafe {
        asm!("out dx, al", in("dx") port, in("al") value, options(nomem, nostack, preserves_flags));
    };
}

fn serial_init() {
    // SAFETY: QEMU COM1 uses the standard 16550 I/O range.
    unsafe {
        outb(0x3f9, 0);
        outb(0x3fb, 0x80);
        outb(0x3f8, 1);
        outb(0x3f9, 0);
        outb(0x3fb, 3);
    }
}

fn serial(value: &str) {
    serial_bytes(value.as_bytes());
}

fn serial_bytes(value: &[u8]) {
    for &byte in value {
        // SAFETY: QEMU COM1 line status and transmit registers.
        unsafe {
            let mut status: u8;
            loop {
                asm!("in al, dx", in("dx") 0x3fd_u16, out("al") status, options(nomem, nostack, preserves_flags));
                if status & 0x20 != 0 {
                    break;
                }
            }
            outb(0x3f8, byte);
        }
        fb::put(byte);
    }
}

fn serial_hex(mut value: u64) {
    let mut ascii = [b'0'; 16];
    for digit in ascii.iter_mut().rev() {
        *digit = b"0123456789abcdef"[(value & 15) as usize];
        value >>= 4;
    }
    if let Ok(ascii) = core::str::from_utf8(&ascii) {
        serial(ascii);
    }
}

fn fail(message: &str) -> ! {
    serial("HATOS x86 probe failed: ");
    serial(message);
    serial("\r\n");
    halt()
}

fn halt() -> ! {
    loop {
        // SAFETY: Giving up the single VM CPU after reporting the result.
        unsafe { asm!("cli", "hlt", options(nomem, nostack)) };
    }
}

#[panic_handler]
fn panic(_: &PanicInfo<'_>) -> ! {
    fail("panic")
}
