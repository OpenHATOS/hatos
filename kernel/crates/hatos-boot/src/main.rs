//! Bare-metal `AArch64` entry point for `hatos-boot`.
//!
//! Loaded by Raspberry Pi 3 B firmware (`start.elf` / `armstub8`) or QEMU `raspi3b`
//! at `0x80000` with the Flattened Device Tree physical address in `x0`. Drops
//! `EL3`/`EL2` -> `EL1`, relocates itself to `0x0400_0000`, enables an identity-mapped
//! MMU with D-cache and I-cache, initializes PL011 UART0, parses the DTB via
//! `kernel-core`, and runs the interactive `hatos-boot>` serial console.
#![cfg_attr(target_os = "none", no_std)]
#![cfg_attr(target_os = "none", no_main)]
#![cfg_attr(
    target_os = "none",
    expect(
        unsafe_code,
        reason = "Bare-metal bootloader uses inline assembly, MMIO registers, MMU setup, and raw memory inspection"
    )
)]

#[cfg(not(target_os = "none"))]
fn main() {
    println!("{}", hatos_boot::BANNER);
}

#[cfg(target_os = "none")]
mod sdhost;

#[cfg(target_os = "none")]
mod bare_metal {
    extern crate alloc;

    use alloc::format;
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
        autoboot::{BootDelay, parse_bootdelay, slot_bootargs, slot_kernel_path},
        boot::{BootSlot, enter_firmware_bank, select_boot_slot},
        cmd::{
            BuiltinCmd, MAX_ARGS, MAX_LINE_LEN, expand_vars, parse_hex_or_dec, split_statements,
            tokenize,
        },
        env::EnvStore,
        fdt_edit::FdtEditor,
        fit::verify_fit_image,
        fs::{
            is_valid_load_range, list_partitions, parse_load_args, read_ext4_file, read_fat_file,
        },
        hbt::{CHUNK_SIZE, HbtLoadHeader, SYNC_MAGIC, verify_payload},
        image::{ARM64_IMAGE_HEADER_SIZE, Arm64ImageHeader},
        mem::{
            AccessWidth, BOOTLOADER_RESERVED_END, BOOTLOADER_RESERVED_START, RAM_END, parse_md,
            parse_mw,
        },
        mmc_env::{MmcEnvState, load_from_mmc, save_to_mmc},
        mmu::{MAIR_EL1_VALUE, TCR_EL1_IDENTITY, l1_table_entry, populate_identity_l2},
        wdt::{
            PM_PASSWORD, PM_RSTC, PM_RSTC_WRCFG_FULL_RESET, PM_RSTS, PM_WDOG, WdtAction,
            encode_boot_partition, encode_start_regs, encode_stop_rstc, parse_wdt_args,
            ticks_for_ms,
        },
    };
    use kernel_core::{
        block::{BlockDevice, is_ab2_layout, read_mbr_partitions},
        dtb::{BoardInfo, DEFAULT_PL011_BASE, DEFAULT_PM_BASE},
    };
    use linked_list_allocator::Heap;

    use crate::sdhost::SdHostDevice;

    const MAX_RUN_DEPTH: usize = 8;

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

    const HEAP_SIZE: usize = 512 * 1024;
    static mut BOOT_HEAP: [u8; HEAP_SIZE] = [0; HEAP_SIZE];

    #[repr(C, align(4096))]
    struct PageTable([u64; 512]);

    static mut BOOT_L1: PageTable = PageTable([0; 512]);
    static mut BOOT_L2_0: PageTable = PageTable([0; 512]);
    static mut BOOT_L2_1: PageTable = PageTable([0; 512]);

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

        /* Drop EL3 -> EL2 -> EL1 cleanly before relocation and MMU setup. */
        bl      .Ldrop_to_el1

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

    .Ldrop_to_el1:
        mov     x20, x30
        mrs     x1, CurrentEL
        lsr     x1, x1, #2
        cmp     x1, #3
        b.eq    .Lfrom_el3
        cmp     x1, #2
        b.eq    .Lfrom_el2
        b       .Lin_el1

    .Lfrom_el3:
        mov     x2, #0x5b1              /* SCR_EL3: RW=1, HCE=1, NS=1, RES1 */
        msr     scr_el3, x2
        mov     x2, #0x3c9              /* SPSR_EL3: DAIF masked | EL2h */
        msr     spsr_el3, x2
        adr     x2, .Lfrom_el2
        msr     elr_el3, x2
        eret

    .Lfrom_el2:
        mrs     x2, cnthctl_el2
        orr     x2, x2, #3              /* Allow EL1/EL0 physical timer & counter */
        msr     cnthctl_el2, x2
        msr     cntvoff_el2, xzr
        mov     x2, #(1 << 31)          /* HCR_EL2: RW=1 (AArch64 EL1) */
        msr     hcr_el2, x2
        msr     cptr_el2, xzr           /* Do not trap FP/SIMD to EL2 */
        mov     x2, #0x3c5              /* SPSR_EL2: DAIF masked | EL1h */
        msr     spsr_el2, x2
        adr     x2, .Lin_el1
        msr     elr_el2, x2
        eret

    .Lin_el1:
        mov     x2, #(3 << 20)          /* CPACR_EL1.FPEN = 0b11 */
        msr     cpacr_el1, x2
        isb
        ret     x20
    "#
    );

    fn enable_identity_mmu() {
        // SAFETY: Called once on CPU 0 in EL1 with IRQs masked after `.bss` is zeroed.
        unsafe {
            let l1 = &mut (*core::ptr::addr_of_mut!(BOOT_L1)).0;
            let l2_0 = &mut (*core::ptr::addr_of_mut!(BOOT_L2_0)).0;
            let l2_1 = &mut (*core::ptr::addr_of_mut!(BOOT_L2_1)).0;

            populate_identity_l2(l2_0, l2_1);
            l1[0] = l1_table_entry(core::ptr::addr_of!(BOOT_L2_0) as u64);
            l1[1] = l1_table_entry(core::ptr::addr_of!(BOOT_L2_1) as u64);

            let l1_pa = core::ptr::addr_of!(BOOT_L1) as u64;
            asm!(
                "msr mair_el1, {mair}",
                "msr tcr_el1, {tcr}",
                "msr ttbr0_el1, {l1}",
                "dsb ish",
                "tlbi vmalle1is",
                "dsb ish",
                "isb",
                "mrs {sctlr}, sctlr_el1",
                "orr {sctlr}, {sctlr}, #(1 << 0)",   // M: MMU enable
                "orr {sctlr}, {sctlr}, #(1 << 2)",   // C: D-cache enable
                "orr {sctlr}, {sctlr}, #(1 << 12)",  // I: I-cache enable
                "bic {sctlr}, {sctlr}, #(1 << 1)",   // A: no strict alignment fault
                "msr sctlr_el1, {sctlr}",
                "isb",
                mair = in(reg) MAIR_EL1_VALUE,
                tcr = in(reg) TCR_EL1_IDENTITY,
                l1 = in(reg) l1_pa,
                sctlr = out(reg) _,
                options(nostack),
            );
        }
    }

    fn current_el() -> u64 {
        let el: u64;
        // SAFETY: Reading `CurrentEL` is always valid in EL1.
        unsafe { asm!("mrs {}, CurrentEL", out(reg) el, options(nomem, nostack)) };
        (el >> 2) & 0b11
    }

    fn mmu_enabled() -> bool {
        let sctlr: u64;
        // SAFETY: Reading `SCTLR_EL1` is always valid in EL1.
        unsafe { asm!("mrs {}, sctlr_el1", out(reg) sctlr, options(nomem, nostack)) };
        (sctlr & 1) != 0
    }

    fn cntfrq_hz() -> u64 {
        let freq: u64;
        // SAFETY: Reading `CNTFRQ_EL0` is always valid after EL1 timer enable.
        unsafe { asm!("mrs {}, cntfrq_el0", out(reg) freq, options(nomem, nostack)) };
        freq
    }

    fn cntpct() -> u64 {
        let cnt: u64;
        // SAFETY: Reading `CNTPCT_EL0` is always valid after `CNTHCTL_EL2` setup.
        unsafe { asm!("mrs {}, cntpct_el0", out(reg) cnt, options(nomem, nostack)) };
        cnt
    }

    fn get_timer_ms() -> u64 {
        let freq = cntfrq_hz();
        if freq == 0 {
            return 0;
        }
        cntpct().saturating_mul(1_000) / freq
    }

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

        fn write_raw(&self, bytes: &[u8]) {
            for &b in bytes {
                self.putc(b);
            }
        }

        fn putc(&self, byte: u8) {
            while (self.read_reg(UART_FR) & FR_TXFF) != 0 {
                core::hint::spin_loop();
            }
            self.write_reg(UART_DR, u32::from(byte));
        }

        fn try_getc(&self) -> Option<u8> {
            if (self.read_reg(UART_FR) & FR_RXFE) != 0 {
                None
            } else {
                Some((self.read_reg(UART_DR) & 0xff) as u8)
            }
        }

        fn getc(&self) -> u8 {
            while (self.read_reg(UART_FR) & FR_RXFE) != 0 {
                core::hint::spin_loop();
            }
            (self.read_reg(UART_DR) & 0xff) as u8
        }

        fn flush_tx(&self) {
            while (self.read_reg(UART_FR) & FR_BUSY) != 0 {
                core::hint::spin_loop();
            }
        }

        fn read_reg(&self, offset: usize) -> u32 {
            // SAFETY: PL011 MMIO registers are identity-mapped Device-nGnRnE at `self.base`.
            unsafe { core::ptr::read_volatile((self.base + offset) as *const u32) }
        }

        fn write_reg(&self, offset: usize, val: u32) {
            // SAFETY: PL011 MMIO registers are identity-mapped Device-nGnRnE at `self.base`.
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

    fn wdt_start(pm_base: usize, ticks: u32) {
        // SAFETY: BCM2837 PM_RSTC and PM_WDOG are identity-mapped Device-nGnRnE MMIO.
        unsafe {
            let cur_rstc = core::ptr::read_volatile((pm_base + PM_RSTC) as *const u32);
            let (wdog, rstc) = encode_start_regs(cur_rstc, ticks);
            core::ptr::write_volatile((pm_base + PM_WDOG) as *mut u32, wdog);
            core::ptr::write_volatile((pm_base + PM_RSTC) as *mut u32, rstc);
        }
    }

    fn wdt_stop(pm_base: usize) {
        // SAFETY: BCM2837 PM_RSTC is identity-mapped Device-nGnRnE MMIO.
        unsafe {
            let cur_rstc = core::ptr::read_volatile((pm_base + PM_RSTC) as *const u32);
            let rstc = encode_stop_rstc(cur_rstc);
            core::ptr::write_volatile((pm_base + PM_RSTC) as *mut u32, rstc);
        }
    }

    fn set_reboot_partition(pm_base: usize, partition: u8) {
        // SAFETY: BCM2837 PM_RSTS is identity-mapped Device-nGnRnE MMIO.
        unsafe {
            let reg = (pm_base + PM_RSTS) as *mut u32;
            let current = core::ptr::read_volatile(reg);
            core::ptr::write_volatile(reg, encode_boot_partition(current, partition));
            asm!("dsb sy", options(nostack, preserves_flags));
        }
    }

    fn reset_board(pm_base: usize) -> ! {
        // SAFETY: BCM2837 PM_WDOG and PM_RSTC trigger an immediate hardware reset.
        unsafe {
            core::ptr::write_volatile((pm_base + PM_WDOG) as *mut u32, PM_PASSWORD | 0x000a);
            core::ptr::write_volatile(
                (pm_base + PM_RSTC) as *mut u32,
                PM_PASSWORD | PM_RSTC_WRCFG_FULL_RESET,
            );
        }
        loop {
            // SAFETY: Halt until the watchdog resets the SoC.
            unsafe { asm!("wfe", options(nomem, nostack)) };
        }
    }

    fn exec_md(uart: &mut Pl011, cmd_name: &str, args: &[&str]) {
        let Ok(req) = parse_md(cmd_name, args) else {
            let _ = writeln!(uart, "usage: md[.b|.w|.l|.q] <addr> [count]");
            return;
        };
        let step = req.width.bytes();
        let per_line = match req.width {
            AccessWidth::Byte => 16,
            AccessWidth::Word16 => 8,
            AccessWidth::Long32 => 4,
            AccessWidth::Quad64 => 2,
        };
        for i in 0..req.count {
            let addr = req.addr + (i as u64) * step;
            if i % per_line == 0 {
                if i > 0 {
                    let _ = writeln!(uart);
                }
                let _ = write!(uart, "{addr:08x}:");
            }
            let ptr = usize::try_from(addr).unwrap_or(0);
            match req.width {
                AccessWidth::Byte => {
                    // SAFETY: `parse_md` validated alignment and RAM/MMIO bounds.
                    let v = unsafe { core::ptr::read_volatile(ptr as *const u8) };
                    let _ = write!(uart, " {v:02x}");
                }
                AccessWidth::Word16 => {
                    // SAFETY: `parse_md` validated alignment and RAM/MMIO bounds.
                    let v = unsafe { core::ptr::read_volatile(ptr as *const u16) };
                    let _ = write!(uart, " {v:04x}");
                }
                AccessWidth::Long32 => {
                    // SAFETY: `parse_md` validated alignment and RAM/MMIO bounds.
                    let v = unsafe { core::ptr::read_volatile(ptr as *const u32) };
                    let _ = write!(uart, " {v:08x}");
                }
                AccessWidth::Quad64 => {
                    // SAFETY: `parse_md` validated alignment and RAM/MMIO bounds.
                    let v = unsafe { core::ptr::read_volatile(ptr as *const u64) };
                    let _ = write!(uart, " {v:016x}");
                }
            }
        }
        let _ = writeln!(uart);
    }

    fn exec_mw(uart: &mut Pl011, cmd_name: &str, args: &[&str]) {
        let Ok(req) = parse_mw(cmd_name, args) else {
            let _ = writeln!(uart, "usage: mw[.b|.w|.l|.q] <addr> <value> [count]");
            return;
        };
        let step = req.width.bytes();
        for i in 0..req.count {
            let addr = req.addr + (i as u64) * step;
            let ptr = usize::try_from(addr).unwrap_or(0);
            match req.width {
                AccessWidth::Byte => {
                    let v = u8::try_from(req.value).unwrap_or(0);
                    // SAFETY: `parse_mw` validated alignment, RAM/MMIO bounds, and bootloader protection.
                    unsafe { core::ptr::write_volatile(ptr as *mut u8, v) };
                }
                AccessWidth::Word16 => {
                    let v = u16::try_from(req.value).unwrap_or(0);
                    // SAFETY: `parse_mw` validated alignment, RAM/MMIO bounds, and bootloader protection.
                    unsafe { core::ptr::write_volatile(ptr as *mut u16, v) };
                }
                AccessWidth::Long32 => {
                    let v = u32::try_from(req.value).unwrap_or(0);
                    // SAFETY: `parse_mw` validated alignment, RAM/MMIO bounds, and bootloader protection.
                    unsafe { core::ptr::write_volatile(ptr as *mut u32, v) };
                }
                AccessWidth::Quad64 => {
                    // SAFETY: `parse_mw` validated alignment, RAM/MMIO bounds, and bootloader protection.
                    unsafe { core::ptr::write_volatile(ptr as *mut u64, req.value) };
                }
            }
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

    struct BootCtx<'a> {
        uart: &'a mut Pl011,
        env_state: &'a mut MmcEnvState,
        sd: &'a mut Option<SdHostDevice>,
        board: Option<&'a BoardInfo>,
        dtb_pa: u64,
        pm_base: usize,
    }

    fn run_line(ctx: &mut BootCtx<'_>, line: &str, depth: usize) {
        if depth > MAX_RUN_DEPTH {
            let _ = writeln!(ctx.uart, "error: max 'run' recursion depth exceeded");
            return;
        }
        let mut stmts = [""; MAX_ARGS];
        let count = split_statements(line, &mut stmts);
        for stmt in &stmts[..count] {
            run_command(ctx, stmt, depth);
        }
    }

    fn exec_bdinfo(ctx: &mut BootCtx<'_>) {
        let _ = writeln!(ctx.uart, "dtb_pa      = {:#010x}", ctx.dtb_pa);
        let _ = writeln!(
            ctx.uart,
            "arch_state  = EL{} mmu={} timer={}Hz uptime={}ms",
            current_el(),
            if mmu_enabled() { "on" } else { "off" },
            cntfrq_hz(),
            get_timer_ms()
        );
        if let Some(info) = ctx.board {
            let _ = writeln!(ctx.uart, "model       = {}", info.model.as_str());
            let _ = writeln!(ctx.uart, "cpus        = {}", info.cpu_count);
            let _ = writeln!(ctx.uart, "pl011_base  = {:#010x}", info.pl011_base);
            for region in &info.memory_regions[..info.memory_region_count] {
                let _ = writeln!(
                    ctx.uart,
                    "ram         = {:#010x}..{:#010x}",
                    region.base,
                    region.base + region.size
                );
            }
        } else {
            let _ = writeln!(ctx.uart, "dtb         = (unavailable)");
        }
    }

    fn exec_run(ctx: &mut BootCtx<'_>, vars: &[&str], depth: usize) {
        if vars.is_empty() {
            let _ = writeln!(ctx.uart, "usage: run <var>...");
            return;
        }
        for &var_name in vars {
            let mut copy = [0u8; MAX_LINE_LEN];
            let copied_len = ctx.env_state.env.get(var_name).map(|val| {
                let bytes = val.as_bytes();
                let len = bytes.len().min(copy.len());
                copy[..len].copy_from_slice(&bytes[..len]);
                len
            });
            if let Some(len) = copied_len {
                if let Ok(script) = core::str::from_utf8(&copy[..len]) {
                    run_line(ctx, script, depth + 1);
                }
            } else {
                let _ = writeln!(ctx.uart, "## Error: \"{var_name}\" not defined");
                break;
            }
        }
    }

    fn clean_dcache_range(start: u64, len: u64) {
        const CACHE_LINE: u64 = 64;
        let mut addr = start & !(CACHE_LINE - 1);
        let end = start.saturating_add(len);
        while addr < end {
            // SAFETY: `dc cvac` cleans the cache line covering `addr` to Point of Coherency.
            unsafe { asm!("dc cvac, {}", in(reg) addr, options(nostack)) };
            addr = addr.saturating_add(CACHE_LINE);
        }
        // SAFETY: Barrier ensures all cache cleans complete before subsequent operations.
        unsafe { asm!("dsb sy", options(nostack)) };
    }

    fn handoff_arm64(entry_pa: u64, dtb_pa: u64) -> ! {
        // SAFETY: Disables MMU and D-cache without touching stack/RAM, invalidates I-cache,
        // and branches to validated `entry_pa` with Linux ARM64 boot registers (x0 = dtb_pa).
        unsafe {
            asm!(
                "msr daifset, #0xf",
                "dsb sy",
                "mrs x9, sctlr_el1",
                "bic x9, x9, #(1 << 0)",
                "bic x9, x9, #(1 << 2)",
                "msr sctlr_el1, x9",
                "isb",
                "ic iallu",
                "dsb sy",
                "isb",
                "mov x0, {dtb}",
                "mov x1, xzr",
                "mov x2, xzr",
                "mov x3, xzr",
                "br {entry}",
                dtb = in(reg) dtb_pa,
                entry = in(reg) entry_pa,
                options(noreturn),
            );
        }
    }

    fn read_fdt_blob(dtb_pa: u64) -> Option<FdtEditor> {
        if dtb_pa == 0 || !is_valid_load_range(dtb_pa, 40) {
            return None;
        }
        let ptr = usize::try_from(dtb_pa).ok()? as *const u8;
        // SAFETY: `dtb_pa` is validated to lie within identity-mapped RAM.
        let header = unsafe { core::slice::from_raw_parts(ptr, 8) };
        let magic = u32::from_be_bytes([header[0], header[1], header[2], header[3]]);
        let total_size = u32::from_be_bytes([header[4], header[5], header[6], header[7]]) as usize;
        if magic != 0xd00d_feed
            || !(64..=0x0020_0000).contains(&total_size)
            || !is_valid_load_range(dtb_pa, total_size as u64)
        {
            return None;
        }
        // SAFETY: `dtb_pa..dtb_pa+total_size` was validated within usable RAM.
        let blob = unsafe { core::slice::from_raw_parts(ptr, total_size) };
        FdtEditor::from_blob(blob).ok()
    }

    fn write_fdt_blob(dtb_pa: u64, bytes: &[u8]) -> bool {
        if !is_valid_load_range(dtb_pa, bytes.len() as u64) {
            return false;
        }
        let Ok(ptr) = usize::try_from(dtb_pa) else {
            return false;
        };
        // SAFETY: `dtb_pa..dtb_pa+bytes.len()` is validated within RAM outside `hatos-boot`.
        unsafe {
            core::ptr::copy_nonoverlapping(bytes.as_ptr(), ptr as *mut u8, bytes.len());
        }
        clean_dcache_range(dtb_pa, bytes.len() as u64);
        true
    }

    fn exec_fdt(ctx: &mut BootCtx<'_>, args: &[&str]) {
        match args {
            ["addr", addr_s] => {
                if let Some(addr) = parse_hex_or_dec(addr_s)
                    && read_fdt_blob(addr).is_some()
                {
                    ctx.dtb_pa = addr;
                    let hex = format!("{addr:#010x}");
                    let _ = ctx.env_state.env.set("fdt_addr_r", &hex);
                    let _ = writeln!(ctx.uart, "fdt: active DTB at {addr:#010x}");
                } else {
                    let _ = writeln!(ctx.uart, "fdt: invalid DTB at '{addr_s}'");
                }
            }
            ["print", path, prop] => {
                let Some(editor) = read_fdt_blob(ctx.dtb_pa) else {
                    let _ = writeln!(ctx.uart, "fdt: no valid DTB at {:#010x}", ctx.dtb_pa);
                    return;
                };
                if let Some(val) = editor.get_prop(path, prop) {
                    let trimmed = val.strip_suffix(&[0]).unwrap_or(val);
                    if let Ok(text) = core::str::from_utf8(trimmed)
                        && text.bytes().all(|b| (0x20..=0x7e).contains(&b))
                    {
                        let _ = writeln!(ctx.uart, "{path}/{prop} = \"{text}\"");
                    } else {
                        let _ = write!(ctx.uart, "{path}/{prop} =");
                        for &b in val {
                            let _ = write!(ctx.uart, " {b:02x}");
                        }
                        let _ = writeln!(ctx.uart);
                    }
                } else {
                    let _ = writeln!(ctx.uart, "fdt: {path}/{prop} not found");
                }
            }
            ["set", path, prop, val] => {
                let Some(mut editor) = read_fdt_blob(ctx.dtb_pa) else {
                    let _ = writeln!(ctx.uart, "fdt: no valid DTB at {:#010x}", ctx.dtb_pa);
                    return;
                };
                let mut bytes = alloc::vec::Vec::with_capacity(val.len() + 1);
                bytes.extend_from_slice(val.as_bytes());
                bytes.push(0);
                if let Err(err) = editor.set_prop(path, prop, &bytes) {
                    let _ = writeln!(ctx.uart, "fdt set failed: {err:?}");
                    return;
                }
                let patched = editor.to_dtb();
                if write_fdt_blob(ctx.dtb_pa, &patched) {
                    let _ = writeln!(
                        ctx.uart,
                        "fdt: updated {path}/{prop} ({} bytes total)",
                        patched.len()
                    );
                } else {
                    let _ = writeln!(ctx.uart, "fdt: write out of bounds");
                }
            }
            _ => {
                let _ = writeln!(
                    ctx.uart,
                    "usage: fdt addr <addr> | fdt print <path> <prop> | fdt set <path> <prop> <val>"
                );
            }
        }
    }

    fn exec_booti(ctx: &mut BootCtx<'_>, args: &[&str]) {
        if args.len() < 2 || args.len() > 3 {
            let _ = writeln!(
                ctx.uart,
                "usage: booti <kernel_addr> <initrd[:size]|-> [fdt_addr]"
            );
            return;
        }
        let Some(kernel_addr) = parse_hex_or_dec(args[0]) else {
            let _ = writeln!(ctx.uart, "booti: invalid kernel address");
            return;
        };
        if !is_valid_load_range(kernel_addr, ARM64_IMAGE_HEADER_SIZE as u64) {
            let _ = writeln!(ctx.uart, "booti: kernel address out of bounds");
            return;
        }
        let hdr_ptr = usize::try_from(kernel_addr).unwrap_or(0) as *const u8;
        // SAFETY: `kernel_addr..kernel_addr+64` is validated inside identity-mapped RAM.
        let hdr_bytes = unsafe { core::slice::from_raw_parts(hdr_ptr, ARM64_IMAGE_HEADER_SIZE) };
        let Ok(hdr) = Arm64ImageHeader::parse(hdr_bytes) else {
            let _ = writeln!(
                ctx.uart,
                "booti: bad ARM64 Image header at {kernel_addr:#x}"
            );
            return;
        };
        let image_len = if hdr.image_size != 0 {
            hdr.image_size
        } else {
            ctx.env_state
                .env
                .get("filesize")
                .and_then(|s| u64::from_str_radix(s, 16).ok())
                .unwrap_or(0x0100_0000)
        };
        if !is_valid_load_range(kernel_addr, image_len) {
            let _ = writeln!(ctx.uart, "booti: kernel image overlaps reserved memory");
            return;
        }

        let initrd = if args[1] == "-" {
            None
        } else if let Some((addr_s, size_s)) = args[1].split_once(':') {
            let (Some(a), Some(sz)) = (parse_hex_or_dec(addr_s), parse_hex_or_dec(size_s)) else {
                let _ = writeln!(ctx.uart, "booti: invalid initrd spec '{}'", args[1]);
                return;
            };
            Some((a, a.saturating_add(sz)))
        } else {
            let _ = writeln!(ctx.uart, "booti: initrd must be '-' or '<addr>:<size>'");
            return;
        };

        let fdt_addr = if args.len() == 3 {
            let Some(a) = parse_hex_or_dec(args[2]) else {
                let _ = writeln!(ctx.uart, "booti: invalid fdt address");
                return;
            };
            a
        } else {
            ctx.dtb_pa
        };

        let mut dtb_len = 0u64;
        if let Some(mut editor) = read_fdt_blob(fdt_addr) {
            let mut modified = false;
            if let Some(bootargs) = ctx.env_state.env.get("bootargs") {
                if let Err(err) = editor.set_bootargs(bootargs) {
                    let _ = writeln!(ctx.uart, "booti: fdt bootargs failed: {err:?}");
                    return;
                }
                modified = true;
            }
            if let Some((start, end)) = initrd {
                if let Err(err) = editor.set_initrd(start, end) {
                    let _ = writeln!(ctx.uart, "booti: fdt initrd failed: {err:?}");
                    return;
                }
                modified = true;
            }
            if modified {
                let patched = editor.to_dtb();
                dtb_len = patched.len() as u64;
                if !write_fdt_blob(fdt_addr, &patched) {
                    let _ = writeln!(ctx.uart, "booti: failed writing patched DTB");
                    return;
                }
            }
        }

        let _ = writeln!(
            ctx.uart,
            "Starting kernel at {kernel_addr:#010x} (dtb={fdt_addr:#010x})..."
        );
        ctx.uart.flush_tx();

        clean_dcache_range(kernel_addr, image_len);
        if dtb_len > 0 {
            clean_dcache_range(fdt_addr, dtb_len);
        }
        if let Some((start, end)) = initrd {
            clean_dcache_range(start, end.saturating_sub(start));
        }
        handoff_arm64(kernel_addr, fdt_addr);
    }

    fn wait_autoboot(uart: &mut Pl011, delay: BootDelay) -> bool {
        match delay {
            BootDelay::Disabled => false,
            BootDelay::NoInterrupt => true,
            BootDelay::Immediate => uart.try_getc().is_none(),
            BootDelay::Seconds(secs) => {
                let _ = write!(uart, "Hit any key to stop autoboot: {secs}");
                for rem in (1..=secs).rev() {
                    if rem != secs {
                        let _ = write!(uart, "\rHit any key to stop autoboot: {rem} ");
                    }
                    let start = get_timer_ms();
                    while get_timer_ms().saturating_sub(start) < 1_000 {
                        if uart.try_getc().is_some() {
                            let _ = writeln!(uart, "\nautoboot stopped");
                            return false;
                        }
                        core::hint::spin_loop();
                    }
                }
                let _ = writeln!(uart, "\rHit any key to stop autoboot: 0 ");
                true
            }
        }
    }

    fn load_slot_kernel(
        sd: &mut SdHostDevice,
        partition: u8,
        kernel_addr: u64,
        kernel_path: &str,
    ) -> Result<usize, &'static str> {
        if kernel_addr >= BOOTLOADER_RESERVED_START {
            return Err("kernel_addr_r overlaps bootloader");
        }
        let max_len = usize::try_from(BOOTLOADER_RESERVED_START - kernel_addr).unwrap_or(0);
        let dst_ptr = usize::try_from(kernel_addr).unwrap_or(0) as *mut u8;
        // SAFETY: `kernel_addr..BOOTLOADER_RESERVED_START` is identity-mapped RAM outside `hatos-boot`.
        let dst = unsafe { core::slice::from_raw_parts_mut(dst_ptr, max_len) };
        let bytes =
            read_ext4_file(sd, partition, kernel_path, dst).map_err(|_| "ext4load failed")?;
        if bytes < ARM64_IMAGE_HEADER_SIZE {
            return Err("kernel image too short");
        }
        Arm64ImageHeader::parse(&dst[..ARM64_IMAGE_HEADER_SIZE])
            .map_err(|_| "invalid ARM64 Image header")?;
        Ok(bytes)
    }

    fn load_slot_with_fallback(
        ctx: &mut BootCtx<'_>,
        active_slot: &mut BootSlot,
        fallback: Option<BootSlot>,
        watchdog_ms: &mut Option<u32>,
        kernel_addr: u64,
        kernel_path: &str,
    ) -> Option<usize> {
        let first = ctx.sd.as_mut().ok_or("no SD card").and_then(|sd| {
            load_slot_kernel(sd, active_slot.mbr_partition(), kernel_addr, kernel_path)
        });
        match first {
            Ok(n) => Some(n),
            Err(err) => {
                let Some(fb) = fallback.filter(|&f| f != *active_slot) else {
                    let _ = writeln!(
                        ctx.uart,
                        "boot: slot {} failed ({err})",
                        active_slot.as_str()
                    );
                    return None;
                };
                let _ = writeln!(
                    ctx.uart,
                    "boot: slot {} failed ({err}); falling back to confirmed slot {}",
                    active_slot.as_str(),
                    fb.as_str()
                );
                *active_slot = fb;
                *watchdog_ms = None;
                match ctx.sd.as_mut().ok_or("no SD card").and_then(|sd| {
                    load_slot_kernel(sd, active_slot.mbr_partition(), kernel_addr, kernel_path)
                }) {
                    Ok(n) => Some(n),
                    Err(fb_err) => {
                        let _ = writeln!(ctx.uart, "boot: fallback slot failed ({fb_err})");
                        None
                    }
                }
            }
        }
    }

    fn exec_hatos_ab_boot(ctx: &mut BootCtx<'_>) {
        if ctx.sd.is_none() || ctx.env_state.active.is_none() {
            let _ = writeln!(ctx.uart, "boot: no valid MMC env; entering serial recovery");
            return;
        }
        let firmware_layout = ctx.env_state.env.get("hatos_layout") == Some("ab2");
        if firmware_layout {
            if !ctx.sd.as_mut().is_some_and(|card| {
                read_mbr_partitions(card).is_ok_and(|parts| is_ab2_layout(&parts))
            }) {
                let _ = writeln!(
                    ctx.uart,
                    "boot: invalid ab2 partition layout; entering serial recovery"
                );
                return;
            }
            exec_firmware_ab_boot(ctx);
            return;
        }

        let Ok(decision) = select_boot_slot(&mut ctx.env_state.env) else {
            let _ = writeln!(ctx.uart, "boot: slot selection failed");
            return;
        };

        let mut active_slot = decision.target;
        let mut watchdog_ms = decision.watchdog_ms;

        if decision.is_trial {
            let saved = ctx
                .sd
                .as_mut()
                .is_some_and(|sd| save_to_mmc(sd, ctx.env_state).is_ok());
            if saved {
                let _ = writeln!(
                    ctx.uart,
                    "boot: trial slot {} consumed (saved {:?} copy, flags={})",
                    active_slot.as_str(),
                    ctx.env_state.active,
                    ctx.env_state.env.flags()
                );
            } else if let Some(fb) = decision.fallback {
                let _ = writeln!(
                    ctx.uart,
                    "boot: failed saving trial state; falling back to slot {}",
                    fb.as_str()
                );
                active_slot = fb;
                watchdog_ms = None;
            } else {
                let _ = writeln!(ctx.uart, "boot: failed saving trial state");
                return;
            }
        }

        let kernel_addr = ctx
            .env_state
            .env
            .get("kernel_addr_r")
            .and_then(parse_hex_or_dec)
            .unwrap_or(0x0008_0000);
        let kernel_path = alloc::string::String::from(slot_kernel_path(&ctx.env_state.env));

        let Some(bytes) = load_slot_with_fallback(
            ctx,
            &mut active_slot,
            decision.fallback,
            &mut watchdog_ms,
            kernel_addr,
            &kernel_path,
        ) else {
            return;
        };

        let hex_size = format!("{bytes:x}");
        let _ = ctx.env_state.env.set("filesize", &hex_size);
        let extra = ctx
            .env_state
            .env
            .get("hatos_bootargs_extra")
            .map(alloc::string::String::from);
        let bootargs = slot_bootargs(active_slot, extra.as_deref());
        let _ = ctx.env_state.env.set("bootargs", &bootargs);
        let _ = writeln!(
            ctx.uart,
            "boot: loaded slot {} ({bytes} bytes from {kernel_path})",
            active_slot.as_str()
        );

        if let Some(ms) = watchdog_ms
            && let Ok(ticks) = ticks_for_ms(ms)
        {
            let _ = writeln!(
                ctx.uart,
                "boot: arming watchdog for {ms} ms ({ticks} ticks)"
            );
            ctx.uart.flush_tx();
            wdt_start(ctx.pm_base, ticks);
        }

        let k_str = format!("{kernel_addr:#010x}");
        let fdt_str = format!("{:#010x}", ctx.dtb_pa);
        exec_booti(ctx, &[&k_str, "-", &fdt_str]);
    }

    fn dispatch_firmware_bank(ctx: &mut BootCtx<'_>) {
        let Ok(decision) = select_boot_slot(&mut ctx.env_state.env) else {
            let _ = writeln!(ctx.uart, "boot: firmware bank selection failed");
            return;
        };
        let mut target = decision.target;
        if decision.is_trial {
            let saved = ctx
                .sd
                .as_mut()
                .is_some_and(|card| save_to_mmc(card, ctx.env_state).is_ok());
            if !saved {
                let Some(confirmed) = decision.fallback else {
                    return;
                };
                let _ = writeln!(
                    ctx.uart,
                    "boot: failed saving the trial; routing to confirmed bank"
                );
                target = confirmed;
            }
        }
        let _ = writeln!(
            ctx.uart,
            "boot: bootstrap routing to firmware bank {}",
            target.as_str()
        );
        ctx.uart.flush_tx();
        set_reboot_partition(ctx.pm_base, target.mbr_partition());
        reset_board(ctx.pm_base);
    }

    fn exec_firmware_ab_boot(ctx: &mut BootCtx<'_>) {
        let role = ctx.board.and_then(|board| {
            board
                .bootargs
                .as_str()
                .split_whitespace()
                .find_map(|arg| arg.strip_prefix("hatos.firmware="))
        });

        if role == Some("bootstrap") {
            dispatch_firmware_bank(ctx);
            return;
        }

        let Some(bank) = role.and_then(BootSlot::parse) else {
            let _ = writeln!(
                ctx.uart,
                "boot: missing ab2 firmware role; entering serial recovery"
            );
            return;
        };
        // A trial watchdog reset and normal kernel reboots return to the bootstrap.
        set_reboot_partition(ctx.pm_base, 0);
        let Some(decision) = enter_firmware_bank(&ctx.env_state.env, bank) else {
            let _ = writeln!(
                ctx.uart,
                "boot: firmware bank is neither confirmed nor an armed trial"
            );
            return;
        };

        let kernel_addr = ctx
            .env_state
            .env
            .get("kernel_addr_r")
            .and_then(parse_hex_or_dec)
            .unwrap_or(0x0008_0000);
        let kernel_path = alloc::string::String::from(slot_kernel_path(&ctx.env_state.env));
        let bytes = ctx.sd.as_mut().ok_or("no SD card").and_then(|card| {
            load_slot_kernel(card, 3 + bank.mbr_partition(), kernel_addr, &kernel_path)
        });
        if let Ok(bytes) = bytes {
            let _ = ctx.env_state.env.set("filesize", &format!("{bytes:x}"));
            let bootargs = slot_bootargs(bank, ctx.env_state.env.get("hatos_bootargs_extra"));
            let bootargs = if decision.is_trial {
                format!("{bootargs} hatos.layout=ab2 hatos.firmware_trial=1")
            } else {
                format!("{bootargs} hatos.layout=ab2")
            };
            if ctx.env_state.env.set("bootargs", &bootargs).is_err() {
                let _ = writeln!(
                    ctx.uart,
                    "boot: kernel command line exceeds environment limits"
                );
            } else {
                let _ = writeln!(
                    ctx.uart,
                    "boot: firmware bank {} loaded paired root kernel ({bytes} bytes)",
                    bank.as_str()
                );
                if let Some(ms) = decision.watchdog_ms
                    && let Ok(ticks) = ticks_for_ms(ms)
                {
                    ctx.uart.flush_tx();
                    wdt_start(ctx.pm_base, ticks);
                }
                let k_str = format!("{kernel_addr:#010x}");
                let fdt_str = format!("{:#010x}", ctx.dtb_pa);
                exec_booti(ctx, &[&k_str, "-", &fdt_str]);
            }
        } else if let Err(err) = bytes {
            let _ = writeln!(ctx.uart, "boot: paired root kernel failed ({err})");
        }

        if decision.is_trial {
            let _ = writeln!(
                ctx.uart,
                "boot: returning to bootstrap after failed firmware trial"
            );
            ctx.uart.flush_tx();
            reset_board(ctx.pm_base);
        }
    }

    fn exec_loadhbt(ctx: &mut BootCtx<'_>) {
        let _ = writeln!(ctx.uart, "loadhbt: waiting for HBT1 sync...");
        let mut matched = 0usize;
        while matched < SYNC_MAGIC.len() {
            let b = ctx.uart.getc();
            if b == SYNC_MAGIC[matched] {
                matched += 1;
            } else {
                matched = usize::from(b == SYNC_MAGIC[0]);
            }
        }
        ctx.uart.write_raw(b"OK\n");

        let cmd = ctx.uart.getc();
        if cmd != b'L' {
            ctx.uart.write_raw(b"NO\n");
            return;
        }
        let mut raw_hdr = [0u8; 16];
        for slot in &mut raw_hdr {
            *slot = ctx.uart.getc();
        }
        let hdr = HbtLoadHeader::from_le_bytes(&raw_hdr);
        if !hdr.is_valid() {
            ctx.uart.write_raw(b"NO\n");
            return;
        }
        let Ok(base) = usize::try_from(hdr.addr) else {
            ctx.uart.write_raw(b"NO\n");
            return;
        };
        ctx.uart.write_raw(b"OK\n");

        let total = hdr.len as usize;
        // SAFETY: `hdr.is_valid()` verified `addr..addr+len` lies in RAM outside `hatos-boot`.
        let dst = unsafe { core::slice::from_raw_parts_mut(base as *mut u8, total) };
        let mut offset = 0;
        while offset < total {
            let chunk = (total - offset).min(CHUNK_SIZE);
            for slot in &mut dst[offset..offset + chunk] {
                *slot = ctx.uart.getc();
            }
            offset += chunk;
            ctx.uart.putc(b'K');
        }

        let (ok, actual_crc) = verify_payload(hdr, dst);
        if ok {
            ctx.uart.write_raw(b"OK\n");
            let hex_size = format!("{total:x}");
            let _ = ctx.env_state.env.set("filesize", &hex_size);
        } else {
            ctx.uart.write_raw(b"ER\n");
        }
        ctx.uart.write_raw(&actual_crc.to_le_bytes());
    }

    fn exec_bootm(ctx: &mut BootCtx<'_>, args: &[&str]) {
        if args.is_empty() || args.len() > 2 {
            let _ = writeln!(ctx.uart, "usage: bootm <fit_addr> [config]");
            return;
        }
        let Some(fit_addr) = parse_hex_or_dec(args[0]) else {
            let _ = writeln!(ctx.uart, "bootm: invalid FIT address");
            return;
        };
        if !is_valid_load_range(fit_addr, 40) {
            let _ = writeln!(ctx.uart, "bootm: FIT address out of bounds");
            return;
        }
        let ptr = usize::try_from(fit_addr).unwrap_or(0) as *const u8;
        // SAFETY: `fit_addr..fit_addr+8` is validated inside identity-mapped RAM.
        let hdr = unsafe { core::slice::from_raw_parts(ptr, 8) };
        let magic = u32::from_be_bytes([hdr[0], hdr[1], hdr[2], hdr[3]]);
        let total = u32::from_be_bytes([hdr[4], hdr[5], hdr[6], hdr[7]]) as usize;
        if magic != 0xd00d_feed
            || !(64..=0x0300_0000).contains(&total)
            || !is_valid_load_range(fit_addr, total as u64)
        {
            let _ = writeln!(ctx.uart, "bootm: invalid FIT header at {fit_addr:#x}");
            return;
        }
        // SAFETY: `fit_addr..fit_addr+total` is validated inside usable RAM.
        let blob = unsafe { core::slice::from_raw_parts(ptr, total) };
        let cfg = args.get(1).copied();
        let verified = match verify_fit_image(blob, cfg, true) {
            Ok(v) => v,
            Err(err) => {
                let _ = writeln!(ctx.uart, "bootm: FIT verification failed: {err:?}");
                return;
            }
        };

        let load_addr = verified.kernel_load.unwrap_or_else(|| {
            ctx.env_state
                .env
                .get("kernel_addr_r")
                .and_then(parse_hex_or_dec)
                .unwrap_or(0x0008_0000)
        });
        if !is_valid_load_range(load_addr, verified.kernel_data.len() as u64) {
            let _ = writeln!(ctx.uart, "bootm: kernel load range out of bounds");
            return;
        }
        let dst_ptr = usize::try_from(load_addr).unwrap_or(0) as *mut u8;
        // SAFETY: `load_addr..load_addr+len` is validated within usable RAM outside `hatos-boot`.
        unsafe {
            core::ptr::copy_nonoverlapping(
                verified.kernel_data.as_ptr(),
                dst_ptr,
                verified.kernel_data.len(),
            );
        }

        if let Some(fdt_bytes) = &verified.fdt_data
            && !write_fdt_blob(ctx.dtb_pa, fdt_bytes)
        {
            let _ = writeln!(ctx.uart, "bootm: failed installing FIT DTB");
            return;
        }

        let hex_size = format!("{:x}", verified.kernel_data.len());
        let _ = ctx.env_state.env.set("filesize", &hex_size);
        let _ = writeln!(
            ctx.uart,
            "bootm: FIT sha256 verified ({} bytes -> {load_addr:#010x})",
            verified.kernel_data.len()
        );
        let k_str = format!("{load_addr:#010x}");
        let fdt_str = format!("{:#010x}", ctx.dtb_pa);
        exec_booti(ctx, &[&k_str, "-", &fdt_str]);
    }

    fn exec_boot(ctx: &mut BootCtx<'_>, depth: usize) {
        if let Some(cmd) = ctx
            .env_state
            .env
            .get("bootcmd")
            .map(alloc::string::String::from)
        {
            run_line(ctx, &cmd, depth + 1);
        } else {
            exec_hatos_ab_boot(ctx);
        }
    }

    fn exec_go(ctx: &mut BootCtx<'_>, args: &[&str]) {
        if args.len() != 1 {
            let _ = writeln!(ctx.uart, "usage: go <addr>");
            return;
        }
        let Some(addr) = parse_hex_or_dec(args[0]) else {
            let _ = writeln!(ctx.uart, "go: invalid address");
            return;
        };
        if !addr.is_multiple_of(4) || !is_valid_load_range(addr, 4) {
            let _ = writeln!(ctx.uart, "go: misaligned or out-of-bounds address");
            return;
        }
        let _ = writeln!(ctx.uart, "Starting application at {addr:#010x}...");
        ctx.uart.flush_tx();
        clean_dcache_range(addr, 4096);
        handoff_arm64(addr, ctx.dtb_pa);
    }

    fn exec_mmc(ctx: &mut BootCtx<'_>, args: &[&str]) {
        let Some(sd) = ctx.sd.as_mut() else {
            let _ = writeln!(ctx.uart, "mmc: no SD card detected");
            return;
        };
        match args {
            ["info"] | [] => {
                let mib = (sd.sector_count() * 512) / (1024 * 1024);
                let _ = writeln!(
                    ctx.uart,
                    "mmc0: {} {} sectors ({} MiB) {}-bit {} Hz",
                    if sd.is_sdhc() { "SDHC" } else { "SDSC" },
                    sd.sector_count(),
                    mib,
                    sd.bus_width(),
                    sd.clock_hz()
                );
            }
            ["part"] => match list_partitions(sd) {
                Ok(parts) => {
                    for p in parts {
                        let _ = writeln!(
                            ctx.uart,
                            "  part {}: type={:#04x} start={} sectors={}",
                            p.index, p.part_type, p.start_lba, p.sector_count
                        );
                    }
                }
                Err(err) => {
                    let _ = writeln!(ctx.uart, "mmc part failed: {err:?}");
                }
            },
            _ => {
                let _ = writeln!(ctx.uart, "usage: mmc info | part");
            }
        }
    }

    fn exec_saveenv(ctx: &mut BootCtx<'_>) {
        let Some(sd) = ctx.sd.as_mut() else {
            let _ = writeln!(ctx.uart, "saveenv: no SD card detected");
            return;
        };
        match save_to_mmc(sd, ctx.env_state) {
            Ok(copy) => {
                let _ = writeln!(
                    ctx.uart,
                    "saveenv: wrote {copy:?} copy (flags={})",
                    ctx.env_state.env.flags()
                );
            }
            Err(err) => {
                let _ = writeln!(ctx.uart, "saveenv failed: {err:?}");
            }
        }
    }

    fn exec_fs_load(ctx: &mut BootCtx<'_>, args: &[&str], is_ext4: bool) {
        let Some(sd) = ctx.sd.as_mut() else {
            let _ = writeln!(ctx.uart, "load: no SD card detected");
            return;
        };
        let Ok(req) = parse_load_args(args) else {
            let _ = writeln!(
                ctx.uart,
                "usage: {} mmc 0:<part> <addr> <path>",
                if is_ext4 { "ext4load" } else { "fatload" }
            );
            return;
        };

        let limit = if req.addr < BOOTLOADER_RESERVED_START {
            BOOTLOADER_RESERVED_START
        } else if req.addr >= BOOTLOADER_RESERVED_END {
            RAM_END
        } else {
            let _ = writeln!(ctx.uart, "load: address overlaps hatos-boot");
            return;
        };
        let max_len = usize::try_from(limit.saturating_sub(req.addr)).unwrap_or(0);
        let dst_ptr = usize::try_from(req.addr).unwrap_or(0) as *mut u8;
        // SAFETY: `req.addr..req.addr+max_len` lies strictly inside identity-mapped RAM outside `hatos-boot`.
        let dst = unsafe { core::slice::from_raw_parts_mut(dst_ptr, max_len) };

        let result = if is_ext4 {
            read_ext4_file(sd, req.dev_part.part, req.path, dst)
        } else {
            read_fat_file(sd, req.dev_part.part, req.path, dst)
        };
        match result {
            Ok(bytes) => {
                let hex_size = format!("{bytes:x}");
                let _ = ctx.env_state.env.set("filesize", &hex_size);
                let _ = writeln!(ctx.uart, "{bytes} bytes read ({:#x})", req.addr);
            }
            Err(err) => {
                let _ = writeln!(ctx.uart, "load failed: {err:?}");
            }
        }
    }

    fn exec_wdt(ctx: &mut BootCtx<'_>, args: &[&str]) {
        match parse_wdt_args(args) {
            Ok(WdtAction::Start { ms, ticks }) => {
                let _ = writeln!(ctx.uart, "wdt: armed for {ms} ms ({ticks} ticks)");
                wdt_start(ctx.pm_base, ticks);
            }
            Ok(WdtAction::Stop) => {
                wdt_stop(ctx.pm_base);
                let _ = writeln!(ctx.uart, "wdt: stopped");
            }
            Ok(WdtAction::Expire) => {
                let _ = writeln!(ctx.uart, "wdt: expiring now...");
                reset_board(ctx.pm_base);
            }
            Err(err) => {
                let _ = writeln!(
                    ctx.uart,
                    "wdt error ({err:?}): usage: wdt start <ms> | stop | expire"
                );
            }
        }
    }

    fn run_command(ctx: &mut BootCtx<'_>, stmt: &str, depth: usize) {
        let mut expanded = [0u8; MAX_LINE_LEN];
        let Ok(line) = expand_vars(stmt, &ctx.env_state.env, &mut expanded) else {
            let _ = writeln!(ctx.uart, "error: variable expansion failed");
            return;
        };
        let mut args = [""; MAX_ARGS];
        let Ok(count) = tokenize(line, &mut args) else {
            let _ = writeln!(ctx.uart, "error: command syntax error");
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
                    BuiltinCmd::Bootm,
                    BuiltinCmd::Go,
                    BuiltinCmd::Wdt,
                    BuiltinCmd::Mmc,
                    BuiltinCmd::Ext4Load,
                    BuiltinCmd::FatLoad,
                    BuiltinCmd::Fdt,
                    BuiltinCmd::Md,
                    BuiltinCmd::Mw,
                    BuiltinCmd::Loadhbt,
                    BuiltinCmd::Reset,
                ] {
                    let _ = writeln!(ctx.uart, "  {}", cmd.summary());
                }
            }
            Some(BuiltinCmd::Version) => {
                let _ = writeln!(ctx.uart, "{BANNER}");
            }
            Some(BuiltinCmd::Bdinfo) => exec_bdinfo(ctx),
            Some(BuiltinCmd::Printenv) => {
                if count == 1 {
                    for (k, v) in ctx.env_state.env.iter() {
                        let _ = writeln!(ctx.uart, "{k}={v}");
                    }
                } else {
                    let key = args[1];
                    if let Some(val) = ctx.env_state.env.get(key) {
                        let _ = writeln!(ctx.uart, "{key}={val}");
                    } else {
                        let _ = writeln!(ctx.uart, "## Error: \"{key}\" not defined");
                    }
                }
            }
            Some(BuiltinCmd::Setenv) => {
                if count < 2 {
                    let _ = writeln!(ctx.uart, "usage: setenv <name> [value]");
                } else if count == 2 {
                    let _ = ctx.env_state.env.unset(args[1]);
                } else if let Err(err) = ctx.env_state.env.set(args[1], args[2]) {
                    let _ = writeln!(ctx.uart, "setenv failed: {err:?}");
                }
            }
            Some(BuiltinCmd::Saveenv) => exec_saveenv(ctx),
            Some(BuiltinCmd::Run) => exec_run(ctx, &args[1..count], depth),
            Some(BuiltinCmd::Boot) => exec_boot(ctx, depth),
            Some(BuiltinCmd::Booti) => exec_booti(ctx, &args[1..count]),
            Some(BuiltinCmd::Bootm) => exec_bootm(ctx, &args[1..count]),
            Some(BuiltinCmd::Go) => exec_go(ctx, &args[1..count]),
            Some(BuiltinCmd::Fdt) => exec_fdt(ctx, &args[1..count]),
            Some(BuiltinCmd::Wdt) => exec_wdt(ctx, &args[1..count]),
            Some(BuiltinCmd::Mmc) => exec_mmc(ctx, &args[1..count]),
            Some(BuiltinCmd::Ext4Load) => exec_fs_load(ctx, &args[1..count], true),
            Some(BuiltinCmd::FatLoad) => exec_fs_load(ctx, &args[1..count], false),
            Some(BuiltinCmd::Md) => exec_md(ctx.uart, args[0], &args[1..count]),
            Some(BuiltinCmd::Mw) => exec_mw(ctx.uart, args[0], &args[1..count]),
            Some(BuiltinCmd::Loadhbt) => exec_loadhbt(ctx),
            Some(BuiltinCmd::Reset) => {
                let _ = writeln!(ctx.uart, "resetting...");
                reset_board(ctx.pm_base);
            }
            None => {
                let _ = writeln!(ctx.uart, "Unknown command '{}' - try 'help'", args[0]);
            }
        }
    }

    #[unsafe(no_mangle)]
    extern "C" fn boot_main(dtb_pa: u64) -> ! {
        // SAFETY: Called once on CPU 0 after `.bss` is zeroed and before any allocation.
        unsafe {
            ALLOCATOR.init(core::ptr::addr_of_mut!(BOOT_HEAP).cast::<u8>(), HEAP_SIZE);
        }

        enable_identity_mmu();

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
        let _ = writeln!(
            uart,
            "DTB:   {dtb_pa:#010x} (EL{} mmu={})",
            current_el(),
            if mmu_enabled() { "on" } else { "off" }
        );

        let mut sd = SdHostDevice::probe();
        let mut env_state = if let Some(card) = sd.as_mut() {
            let mib = (card.sector_count() * 512) / (1024 * 1024);
            let _ = writeln!(
                uart,
                "MMC:   {} ({} MiB, {}-bit)",
                if card.is_sdhc() { "SDHC" } else { "SDSC" },
                mib,
                card.bus_width()
            );
            if let Ok(loaded) = load_from_mmc(card) {
                let _ = writeln!(
                    uart,
                    "Env:   loaded {:?} copy (flags={})",
                    loaded.active,
                    loaded.env.flags()
                );
                loaded
            } else {
                let _ = writeln!(uart, "Env:   no valid MMC env; using defaults");
                default_env_state()
            }
        } else {
            let _ = writeln!(uart, "MMC:   none");
            default_env_state()
        };

        let fdt_hex = format!("{dtb_pa:#010x}");
        if env_state.env.get("fdt_addr_r").is_none() || env_state.active.is_none() {
            let _ = env_state.env.set("fdt_addr_r", &fdt_hex);
        }

        // Autoboot only when a valid redundant MMC environment is present AND either
        // `bootcmd` or `hatos_autoboot=1` is configured. Invalid/absent MMC env enters recovery.
        let should_autoboot = env_state.active.is_some()
            && (env_state.env.get("bootcmd").is_some()
                || env_state.env.get("hatos_autoboot") == Some("1"));
        if should_autoboot {
            let delay = parse_bootdelay(&env_state.env);
            if wait_autoboot(&mut uart, delay) {
                let mut ctx = BootCtx {
                    uart: &mut uart,
                    env_state: &mut env_state,
                    sd: &mut sd,
                    board: board.as_ref(),
                    dtb_pa,
                    pm_base,
                };
                exec_boot(&mut ctx, 0);
            }
        }

        let mut line_buf = [0u8; 256];
        loop {
            let _ = write!(uart, "hatos-boot> ");
            let len = read_line(&mut uart, &mut line_buf);
            if let Ok(line) = core::str::from_utf8(&line_buf[..len]) {
                let mut ctx = BootCtx {
                    uart: &mut uart,
                    env_state: &mut env_state,
                    sd: &mut sd,
                    board: board.as_ref(),
                    dtb_pa,
                    pm_base,
                };
                run_line(&mut ctx, line, 0);
            }
        }
    }

    fn default_env_state() -> MmcEnvState {
        let mut env = EnvStore::new();
        let _ = env.set("kernel_addr_r", "0x00080000");
        let _ = env.set("fdt_addr_r", "0x02600000");
        let _ = env.set("ramdisk_addr_r", "0x08000000");
        let _ = env.set("hatos_confirmed_slot", "a");
        MmcEnvState::new(env)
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
