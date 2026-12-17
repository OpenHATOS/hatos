//! `AArch64` kernel entry point and initialization.

use crate::{KERNEL_VERSION, arch, drivers, kprintln, mm, net, sched, vfs};
use core::{panic::PanicInfo, sync::atomic::Ordering};
use kernel_core::dtb::{self, BoardInfo, DEFAULT_PL011_BASE, PhysRange};

#[cfg(has_initramfs)]
static INITRAMFS: &[u8] = include_bytes!(env!("HATOS_INITRAMFS_CPIO"));

#[cfg(not(has_initramfs))]
static INITRAMFS: &[u8] = &[];

#[expect(
    unsafe_code,
    reason = "Linker symbols and DTB physical address cross the assembly boot boundary"
)]
fn kernel_phys_range() -> PhysRange {
    unsafe extern "C" {
        static __kernel_start: u8;
        static __kernel_end: u8;
    }
    let start = mm::virt_to_phys((&raw const __kernel_start) as u64);
    let end = mm::virt_to_phys((&raw const __kernel_end) as u64);
    PhysRange {
        base: start,
        size: end.saturating_sub(start),
    }
}

#[expect(
    unsafe_code,
    reason = "Reading firmware-provided DTB from the higher-half direct PhysMap"
)]
fn read_dtb_slice(dtb_phys: usize) -> Option<&'static [u8]> {
    if dtb_phys == 0 || !dtb_phys.is_multiple_of(4) {
        return None;
    }
    let dtb_virt = mm::phys_to_virt(dtb_phys as u64);
    // SAFETY: `dtb_phys` was passed in x0 by QEMU or Pi firmware and is mapped in PhysMap.
    let header = unsafe { core::slice::from_raw_parts(dtb_virt as *const u8, 8) };
    let magic = u32::from_be_bytes([header[0], header[1], header[2], header[3]]);
    if magic != 0xd00d_feed {
        return None;
    }
    let total_size = u32::from_be_bytes([header[4], header[5], header[6], header[7]]) as usize;
    if !(40..=2 * 1024 * 1024).contains(&total_size) {
        return None;
    }
    // SAFETY: Header validated magic and bounded `total_size` for the firmware DTB.
    Some(unsafe { core::slice::from_raw_parts(dtb_virt as *const u8, total_size) })
}

#[expect(
    unsafe_code,
    reason = "Reading firmware-loaded initrd from the higher-half direct PhysMap"
)]
fn read_initrd_slice(initrd: PhysRange) -> Option<&'static [u8]> {
    if initrd.base == 0 || initrd.size == 0 || initrd.size > 128 * 1024 * 1024 {
        return None;
    }
    let virt = mm::phys_to_virt(initrd.base);
    let len = usize::try_from(initrd.size).ok()?;
    // SAFETY: `initrd` range came from DTB `/chosen/linux,initrd-*`, was reserved in `mm::init`,
    // and is mapped in PhysMap.
    Some(unsafe { core::slice::from_raw_parts(virt as *const u8, len) })
}

/// Primary CPU kernel entry point invoked from `arch::boot` after enabling higher-half MMU.
///
/// # Panics
/// Panics if early memory allocation, initramfs unpacking, or PID 1 loading fails.
#[expect(
    unsafe_code,
    reason = "Kernel entry point symbol is invoked directly by arch::boot assembly"
)]
#[unsafe(no_mangle)]
pub extern "C" fn kmain(dtb_pa: usize) -> ! {
    drivers::pl011::init_console(mm::phys_to_virt(DEFAULT_PL011_BASE));

    kprintln!("{KERNEL_VERSION}");
    kprintln!(
        "boot: cpu={} EL={} cntfrq={} Hz dtb={:#x}",
        arch::cpu_id(),
        arch::current_el(),
        arch::cntfrq_el0(),
        dtb_pa
    );

    let (board, dtb_size) = if let Some(dtb_bytes) = read_dtb_slice(dtb_pa) {
        match dtb::parse_dtb(dtb_bytes) {
            Ok(board) => {
                if board.pl011_base != DEFAULT_PL011_BASE {
                    drivers::pl011::init_console(mm::phys_to_virt(board.pl011_base));
                }
                (board, dtb_bytes.len() as u64)
            }
            Err(error) => {
                kprintln!("dtb: parse error: {error:?}");
                (BoardInfo::default(), 0)
            }
        }
    } else {
        kprintln!("dtb: not present or invalid magic at {dtb_pa:#x}");
        (BoardInfo::default(), 0)
    };

    log_board(&board);
    init_memory(&board, dtb_pa as u64, dtb_size);

    let empty_ttbr0 = mm::alloc_zeroed_frame().expect("empty ttbr0 frame");
    arch::pmap::clear_boot_identity_map(empty_ttbr0);

    arch::exceptions::init();
    arch::smp::init_cpu(0);
    drivers::irq::init(board.local_intc_base, board.armctrl_intc_base);
    drivers::timer::init_global();
    drivers::timer::init_cpu(0);
    drivers::pl011::init_rx();
    arch::irq_enable();

    drivers::rng::init(board.rng_base);
    drivers::watchdog::init(board.pm_base);
    let extra_cmdline = option_env!("HATOS_EXTRA_CMDLINE").unwrap_or("");
    let full_cmdline = merge_bootargs(board.bootargs.as_str(), extra_cmdline);
    drivers::watchdog::takeover(&full_cmdline);
    init_network_stack(&board, &full_cmdline);
    arch::smp::boot_secondary_cpus(&board);
    kprintln!(
        "smp: online_cpus={} ticks=[{}, {}, {}, {}]",
        arch::smp::online_count(),
        arch::smp::cpu(0).timer_ticks.load(Ordering::Relaxed),
        arch::smp::cpu(1).timer_ticks.load(Ordering::Relaxed),
        arch::smp::cpu(2).timer_ticks.load(Ordering::Relaxed),
        arch::smp::cpu(3).timer_ticks.load(Ordering::Relaxed)
    );
    // Test only: `hatos.test=panic` exercises the panic record (smoke-rust-panic).
    assert!(
        !kernel_core::obs::testopt::panic_requested(&full_cmdline),
        "{}",
        kernel_core::obs::testopt::TEST_PANIC
    );

    let prepared = stage_verified_netboot_initramfs(&full_cmdline);
    let initramfs_bytes = if prepared.is_some() {
        &[]
    } else if let Some(ext) = read_initrd_slice(board.initrd) {
        kprintln!(
            "vfs: using external initrd at {:#x} ({} KiB)",
            board.initrd.base,
            board.initrd.size / 1024
        );
        ext
    } else {
        if !INITRAMFS.is_empty() {
            kprintln!("vfs: using embedded boot initramfs");
            drivers::recovery::init(&full_cmdline);
        }
        INITRAMFS
    };
    let entries = vfs::init(initramfs_bytes, &full_cmdline, prepared);
    vfs::register_legacy_data();
    kprintln!("vfs: unpacked {} initramfs entries", entries);

    // Initialize onboard CYW43438 Wi-Fi after VFS unpacks `/lib/firmware/brcm/*`.
    drivers::cyw43::init();

    sched::init(empty_ttbr0);
    sched::spawn_init("/init", &["/init"], &["PATH=/bin"]);
    sched::mark_ready();
    kprintln!("sched: starting PID 1 (/init)");
    sched::run_scheduler_loop(0)
}

/// True only when the build opted in to insecure (unauthenticated) HTTP netboot.
fn netboot_allowed(flag: Option<&str>) -> bool {
    matches!(flag, Some("1" | "true"))
}

fn stage_verified_netboot_initramfs(cmdline: &str) -> Option<(kernel_core::vfs::MemFs, usize)> {
    // Netboot downloads an unauthenticated initramfs that becomes PID 1's filesystem, so it is
    // compiled in only when the build explicitly sets `HATOS_ALLOW_INSECURE_NETBOOT=1`.
    let net_initrd = if netboot_allowed(option_env!("HATOS_ALLOW_INSECURE_NETBOOT")) {
        net::fetch_http_initramfs(cmdline)
    } else {
        if cmdline
            .split_whitespace()
            .any(|tok| tok.starts_with("hatos.net_initrd="))
        {
            kprintln!(
                "netboot: ignored hatos.net_initrd (build lacks HATOS_ALLOW_INSECURE_NETBOOT=1)"
            );
        }
        None
    };
    let bytes = net_initrd?;
    let prepared = kernel_core::cpio::prepare_verified_boot_archive(
        &bytes,
        Some(64 * 1024 * 1024),
        kernel_core::elf::Machine::Aarch64,
    );
    if prepared.is_err() {
        kprintln!("netboot: invalid or oversized initramfs, falling back to local image");
    }
    prepared.ok()
}

fn merge_bootargs(base: &str, extra: &str) -> alloc::string::String {
    if extra.is_empty() {
        return alloc::string::String::from(base);
    }
    if base.is_empty() {
        return alloc::string::String::from(extra);
    }
    let override_keys: alloc::vec::Vec<&str> = extra
        .split_whitespace()
        .filter_map(|tok| tok.split_once('=').map(|(k, _)| k))
        .collect();
    let mut out = alloc::string::String::new();
    for tok in base.split_whitespace() {
        if let Some((k, _)) = tok.split_once('=')
            && override_keys.contains(&k)
        {
            continue;
        }
        if !out.is_empty() {
            out.push(' ');
        }
        out.push_str(tok);
    }
    for tok in extra.split_whitespace() {
        if !out.is_empty() {
            out.push(' ');
        }
        out.push_str(tok);
    }
    out
}

fn init_network_stack(board: &BoardInfo, cmdline: &str) {
    drivers::mailbox::init(board.mailbox_base);
    if let (Some(cur_hz), Some(max_hz)) = (
        drivers::mailbox::get_clock_rate(drivers::mailbox::CLOCK_ARM),
        drivers::mailbox::get_max_clock_rate(drivers::mailbox::CLOCK_ARM),
    ) {
        let boosted = if max_hz > cur_hz {
            drivers::mailbox::set_clock_rate(drivers::mailbox::CLOCK_ARM, max_hz, false)
                .unwrap_or(cur_hz)
        } else {
            cur_hz
        };
        let vc_mb = drivers::mailbox::get_vc_memory().map_or(0, |(_, sz)| sz / (1024 * 1024));
        kprintln!(
            "mbox: arm_clk={}->{} MHz vc_mem={} MiB",
            cur_hz / 1_000_000,
            boosted / 1_000_000,
            vc_mb
        );
    }
    drivers::thermal::init();
    let _ = drivers::mailbox::set_gpio_expander(drivers::mailbox::EXPGPIO_ACT_LED, true);
    drivers::fb::init();
    drivers::vchiq::init();
    drivers::hdmi_audio::init();
    drivers::mmal::init();
    drivers::camera::init();
    drivers::v3d::init();
    drivers::audio::init();
    drivers::bt_hci::init();
    drivers::sdhost::init(kernel_core::block::has_explicit_root(cmdline));
    drivers::i2c::init();
    drivers::spi::init();
    let mac = drivers::mailbox::get_board_mac();
    let temp_mc = drivers::mailbox::get_temperature_millicelsius();
    let usb_pwr = drivers::mailbox::set_power_state(drivers::mailbox::POWER_DEVICE_USB_HCD, true);
    if let Some(m) = mac {
        kprintln!(
            "mbox: mac={:02x}:{:02x}:{:02x}:{:02x}:{:02x}:{:02x} temp={}mC usb_pwr={:?}",
            m[0],
            m[1],
            m[2],
            m[3],
            m[4],
            m[5],
            temp_mc.unwrap_or(0),
            usb_pwr
        );
    } else {
        kprintln!(
            "mbox: mac=none temp={}mC usb_pwr={:?}",
            temp_mc.unwrap_or(0),
            usb_pwr
        );
    }
    drivers::dwc2::init(board.dwc2_base);
    drivers::hid::init();
    drivers::smsc95xx::init(mac);
    drivers::cdc_ecm::init();
    drivers::usb_storage::init();
    drivers::usb_audio::init();
    net::init();
}

fn log_board(board: &BoardInfo) {
    kprintln!("dtb: model=\"{}\"", board.model.as_str());
    kprintln!("dtb: bootargs=\"{}\"", board.bootargs.as_str());
    kprintln!(
        "dtb: cpus={} pl011={:#x} local_intc={:#x} armctrl={:#x} rng={:#x}",
        board.cpu_count,
        board.pl011_base,
        board.local_intc_base,
        board.armctrl_intc_base,
        board.rng_base
    );
}

fn init_memory(board: &BoardInfo, dtb_pa: u64, dtb_size: u64) {
    let mut reserved = [PhysRange::default(); 24];
    let mut count = 0usize;
    for &r in board.reserved() {
        if count < reserved.len() - 4 {
            reserved[count] = r;
            count += 1;
        }
    }
    // Always protect low 512 KiB (Pi 3 armstub8.bin + spin-table mailboxes at 0xd8..0xf0).
    reserved[count] = PhysRange {
        base: 0,
        size: 0x80000,
    };
    count += 1;
    reserved[count] = kernel_phys_range();
    count += 1;
    if dtb_size > 0 {
        reserved[count] = PhysRange {
            base: dtb_pa,
            size: dtb_size,
        };
        count += 1;
    }
    if board.initrd.size > 0 {
        reserved[count] = board.initrd;
        count += 1;
    }

    let default_mem = [PhysRange {
        base: 0,
        size: 0x3c00_0000,
    }];
    let memory = if board.memory().is_empty() {
        &default_mem[..]
    } else {
        board.memory()
    };

    mm::init(memory, &reserved[..count]);
    let (total, free) = mm::memory_bytes();
    kprintln!(
        "mm: frames total={} MiB free={} MiB heap={} MiB",
        total / (1024 * 1024),
        free / (1024 * 1024),
        mm::KERNEL_HEAP_BYTES / (1024 * 1024)
    );
}

#[panic_handler]
fn panic(info: &PanicInfo<'_>) -> ! {
    crate::obs::panic(info)
}
