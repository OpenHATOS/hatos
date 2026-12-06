//! Bare-metal `AArch64` entry point for `hatos-boot`.
//!
//! Loaded by Raspberry Pi 3 B firmware (`start.elf` / `armstub8`) or QEMU `raspi3b`
//! at `0x80000` with the Flattened Device Tree physical address in `x0`. Relocates
//! itself to `0x0400_0000`, initializes PL011 UART0, parses the DTB via `kernel-core`,
//! and runs the interactive `hatos-boot>` serial console.
#![cfg_attr(target_os = "none", no_std)]
#![cfg_attr(target_os = "none", no_main)]
#![cfg_attr(
    target_os = "none",
    expect(
        unsafe_code,
        reason = "Bare-metal bootloader uses inline assembly, MMIO registers, and raw DTB reads"
    )
)]

#[cfg(not(target_os = "none"))]
fn main() {
    println!("{}", hatos_boot::BANNER);
}

#[cfg(target_os = "none")]
mod bare_metal {
    use core::{
        alloc::{GlobalAlloc, Layout},
        arch::{asm, global_asm},
        cell::UnsafeCell,
        fmt::{self, Write},
        panic::PanicInfo,
        ptr::NonNull,
    };

    use hatos_boot::{
        BANNER,
        cmd::{BuiltinCmd, MAX_ARGS, MAX_LINE_LEN, expand_vars, split_statements, tokenize},
        env::EnvStore,
    };
    use kernel_core::dtb::{BoardInfo, DEFAULT_PL011_BASE, DEFAULT_PM_BASE};
    use linked_list_allocator::Heap;

    struct BootAllocator(UnsafeCell<Heap>);

    // SAFETY: `hatos-boot` runs strictly single-core on CPU 0 with IRQs masked.
    unsafe impl Sync for BootAllocator {}

    impl BootAllocator {
        const fn empty() -> Self {
            Self(UnsafeCell::new(Heap::empty()))
        }

        /// # Safety
        /// Must be called once before any heap allocation with a valid static buffer.
        unsafe fn init(&self, bottom: *mut u8, size: usize) {
            // SAFETY: Single-core bootloader initializes heap once during early startup.
            unsafe { (*self.0.get()).init(bottom, size) };
        }
    }

    // SAFETY: Delegates to `linked_list_allocator::Heap` under single-core execution.
    unsafe impl GlobalAlloc for BootAllocator {
        unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
            // SAFETY: Single-core bootloader with IRQs masked has exclusive access to `Heap`.
            unsafe { (*self.0.get()).allocate_first_fit(layout) }
                .map_or(core::ptr::null_mut(), NonNull::as_ptr)
        }

        unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
            if let Some(nn) = NonNull::new(ptr) {
                // SAFETY: `ptr` was allocated by this allocator with `layout`.
                unsafe { (*self.0.get()).deallocate(nn, layout) };
            }
        }
    }

    #[global_allocator]
    static ALLOCATOR: BootAllocator = BootAllocator::empty();

    const HEAP_SIZE: usize = 256 * 1024;
    static mut BOOT_HEAP: [u8; HEAP_SIZE] = [0; HEAP_SIZE];

    const UART_DR: usize = 0x00;
    const UART_FR: usize = 0x18;
    const UART_IBRD: usize = 0x24;
    const UART_FBRD: usize = 0x28;
    const UART_LCRH: usize = 0x2c;
    const UART_CR: usize = 0x30;
    const UART_IMSC: usize = 0x38;
    const UART_ICR: usize = 0x44;

    const FR_BUSY: u32 = 1 << 3;
    const FR_RXFE: u32 = 1 << 4;
    const FR_TXFF: u32 = 1 << 5;
    const LCRH_FEN: u32 = 1 << 4;
    const LCRH_WLEN_8: u32 = 0b11 << 5;
    const CR_UARTEN: u32 = 1 << 0;
    const CR_TXE: u32 = 1 << 8;
    const CR_RXE: u32 = 1 << 9;

    const PM_RSTC: usize = 0x1c;
    const PM_WDOG: usize = 0x24;
    const PM_PASSWORD: u32 = 0x5a00_0000;
    const PM_RSTC_FULLRST: u32 = 0x0000_0020;

    global_asm!(
        r#"
        .section .text.boot, "ax"
        .global _start
    _start:
        /* Standard 64-byte ARM64 Linux Image header so Pi 3 firmware and QEMU load us at 0x80000. */
        b       _start_entry
        .word   0
        .quad   0x80000                 /* text_offset */
        .quad   __boot_image_size       /* image_size */
        .quad   0x0a                    /* flags: LE, 4K pages, place anywhere */
        .quad   0
        .quad   0
        .quad   0
        .ascii  "ARM\x64"               /* magic */
        .word   0

    _start_entry:
        mov     x19, x0                 /* preserve dtb_pa */

        /* Only CPU 0 runs the bootloader; park secondary cores cleanly. */
        mrs     x1, mpidr_el1
        and     x1, x1, #0xff
        cbz     x1, .Lcpu0_continue
    .Lpark_secondary:
        wfe
        b       .Lpark_secondary

    .Lcpu0_continue:
        msr     daifset, #0xf

        /* Self-relocate to __boot_start (0x0400_0000). */
        adr     x1, _start
        ldr     x2, =__boot_start
        ldr     x3, =__boot_copy_end
        cmp     x1, x2
        b.eq    .Lrelocated_entry
        sub     x4, x3, x2
        mov     x5, #0
    .Lcopy_loop:
        cmp     x5, x4
        b.hs    .Lcopy_done
        ldr     x6, [x1, x5]
        str     x6, [x2, x5]
        add     x5, x5, #8
        b       .Lcopy_loop
    .Lcopy_done:
        dsb     sy
        ic      iallu
        dsb     sy
        isb
        ldr     x7, =.Lrelocated_entry
        br      x7

    .Lrelocated_entry:
        ldr     x1, =__bss_start
        ldr     x2, =__bss_end
    .Lbss_loop:
        cmp     x1, x2
        b.hs    .Lbss_done
        str     xzr, [x1], #8
        b       .Lbss_loop
    .Lbss_done:
        ldr     x1, =__boot_stack_top
        mov     sp, x1
        mov     x0, x19
        bl      boot_main
    .Lhalt:
        wfe
        b       .Lhalt
    "#
    );

    struct Pl011 {
        base: usize,
    }

    impl Pl011 {
        const fn new(base: usize) -> Self {
            Self { base }
        }

        fn init(&self) {
            self.write_reg(UART_CR, 0);
            while (self.read_reg(UART_FR) & FR_BUSY) != 0 {
                core::hint::spin_loop();
            }
            self.write_reg(UART_ICR, 0x7ff);
            self.write_reg(UART_IMSC, 0);
            // 115200 baud on BCM2837's 48 MHz PL011 clock: IBRD = 26, FBRD = 3.
            self.write_reg(UART_IBRD, 26);
            self.write_reg(UART_FBRD, 3);
            self.write_reg(UART_LCRH, LCRH_FEN | LCRH_WLEN_8);
            self.write_reg(UART_CR, CR_UARTEN | CR_TXE | CR_RXE);
        }

        fn putc(&self, byte: u8) {
            while (self.read_reg(UART_FR) & FR_TXFF) != 0 {
                core::hint::spin_loop();
            }
            self.write_reg(UART_DR, u32::from(byte));
        }

        fn getc(&self) -> u8 {
            while (self.read_reg(UART_FR) & FR_RXFE) != 0 {
                core::hint::spin_loop();
            }
            (self.read_reg(UART_DR) & 0xff) as u8
        }

        fn read_reg(&self, offset: usize) -> u32 {
            // SAFETY: PL011 MMIO registers are identity-mapped at `self.base`.
            unsafe { core::ptr::read_volatile((self.base + offset) as *const u32) }
        }

        fn write_reg(&self, offset: usize, val: u32) {
            // SAFETY: PL011 MMIO registers are identity-mapped at `self.base`.
            unsafe { core::ptr::write_volatile((self.base + offset) as *mut u32, val) }
        }
    }

    impl Write for Pl011 {
        fn write_str(&mut self, s: &str) -> fmt::Result {
            for &b in s.as_bytes() {
                if b == b'\n' {
                    self.putc(b'\r');
                }
                self.putc(b);
            }
            Ok(())
        }
    }

    fn reset_board(pm_base: usize) -> ! {
        // SAFETY: BCM2837 PM_WDOG and PM_RSTC trigger an immediate hardware reset.
        unsafe {
            core::ptr::write_volatile((pm_base + PM_WDOG) as *mut u32, PM_PASSWORD | 0x000a);
            core::ptr::write_volatile(
                (pm_base + PM_RSTC) as *mut u32,
                PM_PASSWORD | PM_RSTC_FULLRST,
            );
        }
        loop {
            // SAFETY: Halt until the watchdog resets the SoC.
            unsafe { asm!("wfe", options(nomem, nostack)) };
        }
    }

    fn parse_dtb_from_pa(dtb_pa: u64) -> Option<BoardInfo> {
        if dtb_pa == 0 {
            return None;
        }
        // SAFETY: Read the 8-byte FDT header (magic + totalsize) at firmware-supplied `dtb_pa`.
        let header = unsafe { core::slice::from_raw_parts(dtb_pa as *const u8, 8) };
        let magic = u32::from_be_bytes([header[0], header[1], header[2], header[3]]);
        let total_size = u32::from_be_bytes([header[4], header[5], header[6], header[7]]) as usize;
        if magic != 0xd00d_feed || !(64..=0x0020_0000).contains(&total_size) {
            return None;
        }
        // SAFETY: `total_size` was validated to be within [64, 2 MiB] with valid FDT magic.
        let blob = unsafe { core::slice::from_raw_parts(dtb_pa as *const u8, total_size) };
        kernel_core::dtb::parse_dtb(blob).ok()
    }

    fn read_line(uart: &mut Pl011, buf: &mut [u8; 256]) -> usize {
        let mut len = 0;
        loop {
            let ch = uart.getc();
            match ch {
                b'\r' | b'\n' => {
                    let _ = writeln!(uart);
                    return len;
                }
                0x08 | 0x7f => {
                    if len > 0 {
                        len -= 1;
                        let _ = write!(uart, "\x08 \x08");
                    }
                }
                0x20..=0x7e if len < buf.len() => {
                    buf[len] = ch;
                    len += 1;
                    uart.putc(ch);
                }
                _ => {}
            }
        }
    }

    fn run_command(
        uart: &mut Pl011,
        env: &mut EnvStore,
        board: Option<&BoardInfo>,
        dtb_pa: u64,
        pm_base: usize,
        stmt: &str,
    ) {
        let mut expanded = [0u8; MAX_LINE_LEN];
        let Ok(line) = expand_vars(stmt, env, &mut expanded) else {
            let _ = writeln!(uart, "error: variable expansion failed");
            return;
        };
        let mut args = [""; MAX_ARGS];
        let Ok(count) = tokenize(line, &mut args) else {
            let _ = writeln!(uart, "error: command syntax error");
            return;
        };
        if count == 0 {
            return;
        }

        match BuiltinCmd::parse(args[0]) {
            Some(BuiltinCmd::Help) => {
                for cmd in [
                    BuiltinCmd::Help,
                    BuiltinCmd::Version,
                    BuiltinCmd::Bdinfo,
                    BuiltinCmd::Printenv,
                    BuiltinCmd::Setenv,
                    BuiltinCmd::Saveenv,
                    BuiltinCmd::Run,
                    BuiltinCmd::Boot,
                    BuiltinCmd::Booti,
                    BuiltinCmd::Go,
                    BuiltinCmd::Wdt,
                    BuiltinCmd::Mmc,
                    BuiltinCmd::Ext4Load,
                    BuiltinCmd::FatLoad,
                    BuiltinCmd::Fdt,
                    BuiltinCmd::Md,
                    BuiltinCmd::Mw,
                    BuiltinCmd::Reset,
                ] {
                    let _ = writeln!(uart, "  {}", cmd.summary());
                }
            }
            Some(BuiltinCmd::Version) => {
                let _ = writeln!(uart, "{BANNER}");
            }
            Some(BuiltinCmd::Bdinfo) => {
                let _ = writeln!(uart, "dtb_pa      = {dtb_pa:#010x}");
                if let Some(info) = board {
                    let _ = writeln!(uart, "model       = {}", info.model.as_str());
                    let _ = writeln!(uart, "cpus        = {}", info.cpu_count);
                    let _ = writeln!(uart, "pl011_base  = {:#010x}", info.pl011_base);
                    for region in &info.memory_regions[..info.memory_region_count] {
                        let _ = writeln!(
                            uart,
                            "ram         = {:#010x}..{:#010x}",
                            region.base,
                            region.base + region.size
                        );
                    }
                } else {
                    let _ = writeln!(uart, "dtb         = (unavailable)");
                }
            }
            Some(BuiltinCmd::Printenv) => {
                if count == 1 {
                    for (k, v) in env.iter() {
                        let _ = writeln!(uart, "{k}={v}");
                    }
                } else {
                    let key = args[1];
                    if let Some(val) = env.get(key) {
                        let _ = writeln!(uart, "{key}={val}");
                    } else {
                        let _ = writeln!(uart, "## Error: \"{key}\" not defined");
                    }
                }
            }
            Some(BuiltinCmd::Setenv) => {
                if count < 2 {
                    let _ = writeln!(uart, "usage: setenv <name> [value]");
                } else if count == 2 {
                    let _ = env.unset(args[1]);
                } else if let Err(err) = env.set(args[1], args[2]) {
                    let _ = writeln!(uart, "setenv failed: {err:?}");
                }
            }
            Some(BuiltinCmd::Reset) => {
                let _ = writeln!(uart, "resetting...");
                reset_board(pm_base);
            }
            Some(_) => {
                let _ = writeln!(uart, "{}: not yet implemented in Phase 0", args[0]);
            }
            None => {
                let _ = writeln!(uart, "Unknown command '{}' - try 'help'", args[0]);
            }
        }
    }

    #[unsafe(no_mangle)]
    extern "C" fn boot_main(dtb_pa: u64) -> ! {
        // SAFETY: Called once on CPU 0 after `.bss` is zeroed and before any allocation.
        unsafe {
            ALLOCATOR.init(core::ptr::addr_of_mut!(BOOT_HEAP).cast::<u8>(), HEAP_SIZE);
        }

        let board = parse_dtb_from_pa(dtb_pa);
        let uart_base =
            usize::try_from(board.map_or(DEFAULT_PL011_BASE, |b| b.pl011_base)).unwrap_or(0);
        let pm_base = usize::try_from(board.map_or(DEFAULT_PM_BASE, |b| b.pm_base)).unwrap_or(0);

        let mut uart = Pl011::new(uart_base);
        uart.init();

        let _ = writeln!(uart, "\n{BANNER}");
        if let Some(info) = &board {
            let _ = writeln!(uart, "Model: {}", info.model.as_str());
        }
        let _ = writeln!(uart, "DTB:   {dtb_pa:#010x}");

        let mut env = EnvStore::new();
        let _ = env.set("kernel_addr_r", "0x00080000");
        let _ = env.set("fdt_addr_r", "0x02600000");
        let _ = env.set("ramdisk_addr_r", "0x08000000");
        let _ = env.set("hatos_confirmed_slot", "a");

        let mut line_buf = [0u8; 256];
        loop {
            let _ = write!(uart, "hatos-boot> ");
            let len = read_line(&mut uart, &mut line_buf);
            if let Ok(line) = core::str::from_utf8(&line_buf[..len]) {
                let mut stmts = [""; MAX_ARGS];
                let count = split_statements(line, &mut stmts);
                for stmt in &stmts[..count] {
                    run_command(&mut uart, &mut env, board.as_ref(), dtb_pa, pm_base, stmt);
                }
            }
        }
    }

    #[panic_handler]
    fn panic(info: &PanicInfo) -> ! {
        let mut uart = Pl011::new(usize::try_from(DEFAULT_PL011_BASE).unwrap_or(0));
        let _ = writeln!(uart, "\nhatos-boot panic: {info}");
        loop {
            // SAFETY: Halt CPU on unrecoverable bootloader panic.
            unsafe { asm!("wfe", options(nomem, nostack)) };
        }
    }
}
