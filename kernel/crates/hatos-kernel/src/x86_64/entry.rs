//! Experimental x86-64 UEFI kernel entry implementation.
#![expect(
    unsafe_code,
    reason = "x86-64 privileged instructions and UEFI firmware interfaces"
)]

use core::{
    arch::asm,
    panic::PanicInfo,
    ptr::{addr_of, addr_of_mut},
};

use alloc::vec;

#[path = "clock.rs"]
mod clock;
#[path = "disk.rs"]
mod disk;
#[path = "ethernet.rs"]
mod ethernet;
#[cfg(feature = "x86-hardware")]
#[path = "fb.rs"]
mod fb;
#[cfg(feature = "x86-hardware")]
use kernel_core::font;
#[path = "fs.rs"]
mod fs;
#[path = "gap_log.rs"]
mod gap_log;
#[path = "gop.rs"]
mod gop;
#[cfg(feature = "x86-hardware")]
#[path = "hda.rs"]
mod hda;
#[path = "heap.rs"]
mod heap;
#[cfg(feature = "x86-hardware")]
#[path = "hwprobe.rs"]
mod hwprobe;
#[cfg(feature = "x86-hardware")]
#[path = "igc.rs"]
mod igc;
#[path = "inotify.rs"]
mod inotify;
#[path = "lazy.rs"]
mod lazy;
#[path = "../net/mod.rs"]
mod net;
#[path = "notify.rs"]
mod notify;
#[cfg(feature = "x86-hardware")]
#[path = "nvme.rs"]
mod nvme;
#[path = "obs.rs"]
mod obs;
#[path = "pci.rs"]
mod pci;
#[cfg(feature = "x86-hardware")]
#[path = "pcicfg.rs"]
mod pcicfg;
#[path = "pcm.rs"]
mod pcm;
#[path = "processors.rs"]
mod processors;
#[path = "procself.rs"]
mod procself;
#[path = "ps2.rs"]
mod ps2;
#[path = "random.rs"]
mod random;
#[cfg(feature = "x86-hardware")]
#[path = "xhci.rs"]
mod xhci;

// The archive starts on a page boundary, so file data the packer page-aligned
// can be mapped into processes in place.
#[cfg(has_initramfs)]
core::arch::global_asm!(
    ".section .rdata,\"dr\"",
    ".balign 4096",
    ".global hatos_initramfs_start",
    "hatos_initramfs_start:",
    concat!(".incbin \"", env!("HATOS_INITRAMFS_CPIO"), "\""),
    ".global hatos_initramfs_end",
    "hatos_initramfs_end:",
    ".text",
);
#[cfg(has_initramfs)]
unsafe extern "C" {
    static hatos_initramfs_start: u8;
    static hatos_initramfs_end: u8;
}

#[cfg(has_initramfs)]
fn initramfs() -> &'static [u8] {
    // SAFETY: The assembler placed the archive between these two symbols in
    // the read-only data of the image.
    unsafe {
        let start = &raw const hatos_initramfs_start;
        let end = &raw const hatos_initramfs_end;
        core::slice::from_raw_parts(start, end.addr() - start.addr())
    }
}
#[cfg(not(has_initramfs))]
fn initramfs() -> &'static [u8] {
    &[]
}

fn early_cmdline() -> &'static [u8] {
    for entry in kernel_core::cpio::iter(initramfs()).flatten() {
        if entry.path.trim_start_matches('/') == "etc/hatos/x86-cmdline" {
            return entry.data;
        }
    }
    &[]
}

const INVALID_PARAMETER: usize = (1 << 63) | 2;
const FOUR_GIB: usize = 1 << 32;
const IDENTITY_DIRECTORIES: usize = vm::IDENTITY_END >> 30;

type AllocatePages = unsafe extern "efiapi" fn(u32, u32, usize, *mut u64) -> usize;
type GetMemoryMap =
    unsafe extern "efiapi" fn(*mut usize, *mut u8, *mut usize, *mut usize, *mut u32) -> usize;
type ExitBootServices = unsafe extern "efiapi" fn(usize, usize) -> usize;

#[repr(C, align(8))]
struct MemoryMap([u8; 65536]);

#[repr(C, align(4096))]
struct PageTables([[u64; 512]; 2 + IDENTITY_DIRECTORIES]);

#[repr(C, packed)]
struct DescriptorTable {
    limit: u16,
    base: u64,
}

static mut MEMORY_MAP: MemoryMap = MemoryMap([0; 65536]);
static mut TABLES: PageTables = PageTables([[0; 512]; 2 + IDENTITY_DIRECTORIES]);
static mut IDT: [[u64; 2]; 256] = [[0; 2]; 256];
#[path = "display.rs"]
mod display;
#[path = "drm.rs"]
mod drm;
#[path = "memfd.rs"]
mod memfd;
#[path = "signal.rs"]
mod signal;
#[path = "user.rs"]
mod user;
#[path = "virtio_block.rs"]
mod virtio_block;
#[path = "virtio_gpu.rs"]
mod virtio_gpu;
#[path = "virtio_mmio.rs"]
mod virtio_mmio;
#[path = "virtio_net.rs"]
mod virtio_net;
#[path = "virtio_pci.rs"]
mod virtio_pci;
#[path = "virtio_sound.rs"]
mod virtio_sound;
#[path = "vm.rs"]
mod vm;
#[path = "volume.rs"]
mod volume;

// The kernel image survives ExitBootServices, unlike the configuration array.
// Zero denotes firmware with no ACPI root pointer.
static ACPI_RSDP: core::sync::atomic::AtomicU64 = core::sync::atomic::AtomicU64::new(0);

/// # Safety
/// The caller must supply the live x64 EFI_SYSTEM_TABLE from firmware.
unsafe fn capture_acpi_root(system_table: *const usize) {
    use kernel_core::uefi::{ConfigurationTable, rsdp_address};

    // SAFETY: NumberOfTableEntries and ConfigurationTable are at offsets 104
    // and 112 respectively on x64. Firmware owns the array until boot exit.
    let (count, tables) = unsafe {
        (
            system_table.add(13).read(),
            system_table.add(14).read() as *const ConfigurationTable,
        )
    };
    if count == 0
        || tables.is_null()
        || !tables.is_aligned()
        || count > isize::MAX as usize / size_of::<ConfigurationTable>()
    {
        return;
    }
    // SAFETY: UEFI supplies count initialized entries at this aligned pointer.
    // Only the physical address is copied out. No firmware borrow escapes.
    let tables = unsafe { core::slice::from_raw_parts(tables, count) };
    if let Some(root) = rsdp_address(tables) {
        ACPI_RSDP.store(root.get(), core::sync::atomic::Ordering::Relaxed);
    }
}

#[unsafe(no_mangle)]
extern "efiapi" fn efi_main(image: usize, system_table: *const usize) -> usize {
    serial_init();
    serial("HATOS x86 kernel: UEFI entry\r\n");

    // SAFETY: OVMF supplies a valid 64-bit EFI_SYSTEM_TABLE. Its BootServices
    // field is at byte 96. EFI_BOOT_SERVICES has a 24-byte header followed by
    // pointers in specification order (AllocatePages index 2, GetMemoryMap
    // index 4, and ExitBootServices index 26).
    let (allocate_pages, get_map, exit_boot_services) = unsafe {
        let boot_services = system_table.add(12).read() as *const usize;
        (
            core::mem::transmute::<usize, AllocatePages>(boot_services.add(5).read()),
            core::mem::transmute::<usize, GetMemoryMap>(boot_services.add(7).read()),
            core::mem::transmute::<usize, ExitBootServices>(boot_services.add(29).read()),
        )
    };

    // Device buffers need physical addresses below 4 GiB. AllocateMaxAddress (1)
    // reserves EfiLoaderData (2) before the final map. All other kernel memory
    // comes from the frame pool built from that map.
    let mut dma = (FOUR_GIB - 1) as u64;
    // SAFETY: Firmware receives a writable maximum-address slot.
    if unsafe { allocate_pages(1, 2, heap::DMA_BYTES / 4096, &raw mut dma) } != 0 {
        fail("could not reserve the device memory pool");
    }
    if dma > (FOUR_GIB - heap::DMA_BYTES) as u64 || !dma.is_multiple_of(4096) {
        fail("invalid device memory pool address");
    }

    // SAFETY: The firmware system table is still live before ExitBootServices.
    unsafe { capture_acpi_root(system_table) };
    clock::init(system_table);
    // SAFETY: The EFI boot services pointer is still live at this point.
    let processors = processors::prepare(
        unsafe { system_table.add(12).read() as *const usize },
        allocate_pages,
    );
    let default_policy = if cfg!(feature = "x86-hardware") {
        kernel_core::gop::ModePolicy::Largest
    } else {
        kernel_core::gop::ModePolicy::Firmware
    };
    let policy = kernel_core::gop::parse_mode_policy(early_cmdline(), default_policy);
    let framebuffer = gop::discover(system_table, policy);
    if let Some(fb) = framebuffer {
        obs::set_framebuffer(fb);
    }
    // SAFETY: OVMF supplies a valid system table whose BootServices pointer is at
    // byte 96. Boot services are still running.
    #[cfg(feature = "x86-hardware")]
    unsafe {
        fb::init(system_table.add(12).read() as *const usize)
    };
    if let Some(fb) = framebuffer {
        serial("HATOS x86 GOP: XRGB8888 base=");
        serial_hex(fb.base);
        serial(" width=");
        serial_hex(u64::from(fb.width));
        serial(" height=");
        serial_hex(u64::from(fb.height));
        serial(" pitch=");
        serial_hex(u64::from(fb.pitch));
        serial(" length=");
        serial_hex(u64::from(fb.length));
        serial("\r\n");
    }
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
            let root = early_paging();
            serial("HATOS x86 kernel: ACPI RSDP=");
            serial_hex(ACPI_RSDP.load(core::sync::atomic::Ordering::Relaxed));
            serial("\r\n");
            #[cfg(feature = "x86-hardware")]
            if let Some(framebuffer) = framebuffer {
                // SAFETY: The kernel's tables are active and identity map the
                // framebuffer, which `gop::discover` checked.
                unsafe { display::write_combine(framebuffer, root) };
            }
            let stack: u64;
            // SAFETY: Reading RSP has no side effects.
            unsafe {
                asm!("mov {}, rsp", out(reg) stack, options(nomem, nostack, preserves_flags))
            };
            // SAFETY: The map is final, the kernel's page tables are active and
            // the page-fault handler is installed. The pool leaves out the
            // range holding the firmware stack this function still runs on.
            unsafe {
                let map = core::slice::from_raw_parts(addr_of!(MEMORY_MAP).cast::<u8>(), size);
                lazy::init(map, entry_size, vm::IDENTITY_END as u64, stack, root);
                heap::init(dma);
            }
            serial("HATOS x86 kernel: RAM frames=");
            serial_hex(lazy::usage().0);
            serial("\r\n");
            #[cfg(feature = "x86-hardware")]
            hwprobe::run();

            processors::start(processors, root);
            ps2::init();
            #[cfg(feature = "x86-hardware")]
            ps2::attach_usb();
            enter_kernel(framebuffer);
        }
        if status != INVALID_PARAMETER {
            fail("ExitBootServices failed");
        }
    }
    fail("memory map key kept changing");
}

/// Installs the kernel's page tables and CPU tables, so the page-fault handler
/// can back the heap. Returns the PML4.
fn early_paging() -> *mut u64 {
    let root = addr_of_mut!(TABLES).cast::<u64>();
    let stack: usize;
    let cr4: u64;
    // SAFETY: Register reads have no side effects. This runs at CPL0 in OVMF.
    unsafe {
        asm!("mov {}, rsp", out(reg) stack, options(nomem, nostack, preserves_flags));
        asm!("mov {}, cr4", out(reg) cr4, options(nomem, nostack, preserves_flags));
    }
    if cr4 & (1 << 12) != 0
        || stack >= vm::IDENTITY_END
        || root as usize + size_of::<PageTables>() > vm::IDENTITY_END
        || enter_kernel as *const () as usize >= vm::IDENTITY_END
        || addr_of!(MEMORY_MAP) as usize >= vm::IDENTITY_END
        || addr_of!(IDT) as usize >= vm::IDENTITY_END
    {
        fail("requires OVMF four-level paging and a low-memory image and stack");
    }
    // SAFETY: TABLES occupies aligned writable pages in the identity-mapped
    // EFI image. The identity page directories cover the range below userspace with 2 MiB
    // supervisor pages. The checked code, stack, and tables stay mapped.
    unsafe {
        root.write(root.add(512) as u64 | 7);
        for directory in 0..IDENTITY_DIRECTORIES {
            let table = root.add((directory + 2) * 512);
            root.add(512 + directory).write(table as u64 | 7);
            for entry in 0..512 {
                let physical = ((directory * 512 + entry) as u64) << 21;
                let cache_flags = if directory == 3 { 0x18 } else { 0 };
                table.add(entry).write(physical | 0x83 | cache_flags);
            }
        }
        user::enable_nx();
        vm::init(root);
        gop::init_pages();
        asm!("mov cr3, {}", in(reg) root, options(nostack, preserves_flags));
        // CR0.WP: kernel writes to read-only pages fault, which is how a shared
        // file page gets its private copy.
        asm!("mov {scratch}, cr0", "bts {scratch}, 16", "mov cr0, {scratch}",
            scratch = out(reg) _, options(nostack));
        user::install_descriptors();
    }
    root
}

fn enter_kernel(framebuffer: Option<gop::Framebuffer>) -> ! {
    let root = addr_of_mut!(TABLES).cast::<u64>();
    let transport = pci::find_virtio_gpu();
    let sound = pci::find_virtio_sound();
    let (program, probe_gpu, probe_block, persistent_data, probe_sound) = load_init(framebuffer);
    let block = (probe_block || persistent_data)
        .then(pci::find_virtio_block)
        .flatten();
    let net = (!net::has_eth0()).then(pci::find_virtio_net).flatten();
    serial("HATOS x86 kernel: before CR3 switch\r\n");
    // SAFETY: The kernel's tables are active; device apertures are added to
    // them and the translations reloaded.
    unsafe {
        let probe = if probe_gpu {
            transport
                .as_ref()
                .and_then(|(_, transport)| virtio_gpu::map(root, transport))
        } else {
            None
        };
        let block_registers = block
            .as_ref()
            .and_then(|(_, transport)| virtio_block::map(root, transport));
        let net_registers = net
            .as_ref()
            .and_then(|(_, transport)| virtio_net::map(root, transport));
        let sound_config = sound
            .as_ref()
            .and_then(|(_, transport)| virtio_mmio::map_region(root, transport.device, 3));
        let sound_control = sound.as_ref().and_then(|(_, transport)| {
            Some((
                virtio_mmio::map_region(root, transport.common, 4)?,
                virtio_mmio::map_region(root, transport.notify, 5)?,
            ))
        });
        user::refresh();
        asm!("mov cr3, {}", in(reg) root, options(nostack, preserves_flags));
        if let Some(((function, transport), config)) = sound.as_ref().zip(sound_config) {
            virtio_sound::inspect(function, transport, config, sound_control, probe_sound);
        }

        if probe_block || persistent_data {
            if let Some((device, registers)) = block.as_ref().zip(block_registers) {
                device.0.enable_memory_dma();
                if probe_block {
                    virtio_block::probe(&registers)
                        .unwrap_or_else(|| fail("VirtIO block fixture failed"));
                    serial("HATOS x86 VirtIO block read/write/flush: PASS\r\n");
                } else {
                    let data = virtio_block::Device::open(&registers)
                        .unwrap_or_else(|| fail("could not initialize VirtIO data device"));
                    mount_data(disk::Device::Virtio(data));
                }
            } else {
                #[cfg(feature = "x86-hardware")]
                if persistent_data && nvme_data_selected() {
                    let disk = nvme::Device::open()
                        .unwrap_or_else(|| fail("could not initialize the NVMe data device"));
                    let data = disk::Device::Nvme(disk)
                        .data_partition()
                        .unwrap_or_else(|| fail("no HATOS data partition on the NVMe disk"));
                    mount_data(data);
                } else {
                    fail("data block device missing");
                }
                #[cfg(not(feature = "x86-hardware"))]
                fail("data block device missing");
            }
        }
        if let Some((function, registers)) = net.as_ref().zip(net_registers) {
            function.0.enable_memory_dma();
            if let Some((mac, device)) = virtio_net::open(&registers) {
                net::start(mac, device);
            } else {
                serial("HATOS x86 VirtIO net: initialization failed\r\n");
            }
        }
        if let Some((device, registers)) = transport.as_ref().zip(probe) {
            device.0.enable_memory_dma();
            virtio_gpu::report_display(&registers, device.0.identity());
        }
        #[cfg(feature = "x86-hardware")]
        if let Some(framebuffer) = framebuffer {
            display::use_gop(framebuffer);
        }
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
    obs::test_panic_point();
    user::enter(program)
}

/// Mounts the persistent data volume or stops the boot.
fn mount_data(device: disk::Device) {
    if let Err(error) = fs::mount_data(device) {
        serial("HATOS x86 ext4 /data mount errno=");
        serial_hex(error.unsigned_abs());
        fail("could not mount the data volume");
    }
    serial("HATOS x86 ext4 /data mounted\r\n");
}

/// Whether the kernel command line selects the NVMe disk for `/data`.
#[cfg(feature = "x86-hardware")]
fn nvme_data_selected() -> bool {
    early_cmdline()
        .split(|byte| byte.is_ascii_whitespace())
        .any(|arg| arg == b"hatos.nvme-data=1")
}

#[cfg(feature = "x86-installed")]
fn boot_volume() -> (volume::Volume, Option<disk::Device>, Option<disk::Updates>) {
    let device = nvme::Device::open().unwrap_or_else(|| fail("missing installed NVMe disk"));
    let installed = disk::Device::Nvme(device)
        .installed()
        .unwrap_or_else(|| fail("expected two system slots, one active, and a data partition"));
    if installed.trial {
        serial("HATOS x86 trial consumed: ");
        serial(installed.slot.as_str());
        serial("\r\n");
    }
    let root = volume::Volume::ext4(installed.root).unwrap_or_else(|error| {
        serial(&alloc::format!("ext4 root: {error}\r\n"));
        fail("cannot mount active NVMe slot")
    });
    serial("HATOS x86 ext4 root mounted read-only: hatos-system-");
    serial(installed.slot.as_str());
    serial("\r\n");
    (root, Some(installed.data), installed.updates)
}

#[cfg(not(feature = "x86-installed"))]
fn boot_volume() -> (volume::Volume, Option<disk::Device>) {
    let (root, entries) = kernel_core::cpio::prepare_embedded_boot_archive(initramfs())
        .unwrap_or_else(|_| fail("invalid executable initramfs"));
    serial("HATOS x86 kernel: unpacked initramfs entries=");
    serial_hex(entries as u64);
    serial("\r\n");
    (volume::Volume::Memory(root), None)
}

fn load_init(framebuffer: Option<gop::Framebuffer>) -> (user::Entry, bool, bool, bool, bool) {
    #[cfg(feature = "x86-installed")]
    let (root, data, updates) = boot_volume();
    #[cfg(not(feature = "x86-installed"))]
    let (root, data) = boot_volume();
    let init = root
        .lookup_nofollow("/init")
        .unwrap_or_else(|_| fail("boot volume has no /init"));
    let length = root
        .stat(init)
        .ok()
        .and_then(|stat| usize::try_from(stat.st_size).ok())
        .unwrap_or_else(|| fail("invalid /init file size"));
    let mut elf = vec![0; length];
    if root.read_at(init, 0, &mut elf) != Ok(length) {
        fail("could not read /init from the boot volume");
    }
    let program = user::load(&elf);
    let command =
        fs::boot_cmdline(&root).unwrap_or_else(|_| fail("invalid /etc/hatos/x86-cmdline"));
    #[cfg(feature = "x86-installed")]
    let command = if let Some(state) = &updates {
        let mut line = command;
        line.pop();
        line.extend_from_slice(b" hatos.nvme-slot=");
        line.extend_from_slice(state.running.as_str().as_bytes());
        line.push(b'\n');
        line
    } else {
        command
    };
    obs::configure(&command);
    let probe = |flag: &[u8]| {
        command
            .split(u8::is_ascii_whitespace)
            .any(|arg| arg == flag)
    };
    let gpu = probe(b"hatos.virtio-gpu-probe=1");
    #[cfg(feature = "x86-hardware")]
    if probe(b"hatos.firmware-display=1") {
        display::request_gop();
        if probe(b"hatos.gop-timing=1") {
            display::measure_copies();
        }
    }
    let block = probe(b"hatos.virtio-block-probe=1");
    let persistent = probe(b"hatos.virtio-data=1") || probe(b"hatos.nvme-data=1");
    if block && persistent {
        fail("select the VirtIO probe or the persistent data mount");
    }
    let sound = probe(b"hatos.virtio-sound-probe=1");
    // Contract K8: refused requests are logged to the serial console only when asked for.
    gap_log::enable(probe(b"hatos.syscall-log=1"));
    fs::init(
        root,
        command,
        framebuffer,
        #[cfg(feature = "x86-installed")]
        updates,
    );
    if let Some(data) = data {
        if persistent || block {
            fail("installed root already selects its data device");
        }
        mount_data(data);
        if fs::mount("tmpfs", "/tmp", "tmpfs", 0, "mode=1777") != 0 {
            fail("cannot mount /tmp on installed root");
        }
    }
    (program, gpu, block, persistent, sound)
}

unsafe fn outb(port: u16, value: u8) {
    // SAFETY: The caller selects a VM I/O device register and runs at CPL0.
    unsafe {
        asm!("out dx, al", in("dx") port, in("al") value, options(nomem, nostack, preserves_flags));
    };
}

/// Whether a 16550 answers at COM1. The mini PC has none, and its floating bus
/// reads as a UART that is always receiving and never ready to transmit.
static COM1_PRESENT: core::sync::atomic::AtomicBool = core::sync::atomic::AtomicBool::new(true);

fn serial_init() {
    // SAFETY: A 16550's scratch register (offset 7) keeps what is written to it.
    let present = unsafe {
        let mut echoed = true;
        for pattern in [0x5a_u8, 0xa5] {
            outb(0x3ff, pattern);
            let value: u8;
            asm!("in al, dx", in("dx") 0x3ff_u16, out("al") value, options(nomem, nostack, preserves_flags));
            echoed &= value == pattern;
        }
        echoed
    };
    COM1_PRESENT.store(present, core::sync::atomic::Ordering::Relaxed);
    if !present {
        return;
    }
    // SAFETY: QEMU COM1 uses the standard 16550 I/O range.
    unsafe {
        outb(0x3f9, 0);
        outb(0x3fb, 0x80);
        outb(0x3f8, 1);
        outb(0x3f9, 0);
        outb(0x3fb, 3);
        // Drain stale receive bytes. The mini PC's COM1 reports data ready for
        // ever, so a port that never empties is not a usable console.
        let mut stuck = true;
        for _ in 0..256 {
            let status: u8;
            asm!("in al, dx", in("dx") 0x3fd_u16, out("al") status, options(nomem, nostack, preserves_flags));
            if status & 1 == 0 {
                stuck = false;
                break;
            }
            let _discard: u8;
            asm!("in al, dx", in("dx") 0x3f8_u16, out("al") _discard, options(nomem, nostack, preserves_flags));
        }
        if stuck {
            COM1_PRESENT.store(false, core::sync::atomic::Ordering::Relaxed);
        }
    }
}

fn serial(value: &str) {
    serial_bytes(value.as_bytes());
}

fn serial_bytes(value: &[u8]) {
    let present = COM1_PRESENT.load(core::sync::atomic::Ordering::Relaxed);
    for &byte in value {
        if present {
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
        }
        #[cfg(feature = "x86-hardware")]
        fb::put(byte);
    }
}

/// COM1's line status, or 0 when there is no UART (see [`COM1_PRESENT`]).
fn serial_line_status() -> u8 {
    if !COM1_PRESENT.load(core::sync::atomic::Ordering::Relaxed) {
        return 0;
    }
    let status: u8;
    // SAFETY: COM1 line status is safe to inspect without consuming input.
    unsafe {
        asm!("in al, dx", in("dx") 0x3fd_u16, out("al") status, options(nomem, nostack, preserves_flags));
    }
    status
}

fn serial_input_ready() -> bool {
    serial_line_status() & 1 != 0
}

fn serial_read(output: &mut [u8]) -> usize {
    let mut count = 0;
    for slot in output {
        if !serial_input_ready() {
            break;
        }
        // SAFETY: This is the QEMU COM1 receive register.
        unsafe {
            asm!("in al, dx", in("dx") 0x3f8_u16, out("al") *slot, options(nomem, nostack, preserves_flags));
        }
        count += 1;
    }
    count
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
fn panic(info: &PanicInfo<'_>) -> ! {
    obs::panic(info)
}
