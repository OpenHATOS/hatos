//! Minimal self-relocating `AArch64` UART chainloader for Raspberry Pi 3 B and QEMU `raspi3b`.
//!
//! Loaded by Raspberry Pi firmware (`start.elf` / `armstub8`) or QEMU at `0x80000` with the
//! hardware DTB physical address in `x0`. Relocates itself to `0x0400_0000`, announces
//! `HATOS-UARTBOOT v1`, accepts framed CRC32-verified binary uploads over PL011 UART0
//! (with optional dynamic baud rate switching and in-place DTB initrd patching), restores
//! `115200` baud, flushes the instruction cache, and jumps cleanly to the uploaded kernel
//! with the original `dtb_pa` in `x0`.
#![no_std]
#![no_main]
#![expect(
    unsafe_code,
    reason = "Bare-metal chainloader uses inline assembly, MMIO registers, and raw RAM loading"
)]

use core::{
    arch::{asm, global_asm},
    panic::PanicInfo,
};

const PL011_BASE: usize = 0x3f20_1000;
const DR: usize = 0x00;
const FR: usize = 0x18;
const IBRD: usize = 0x24;
const FBRD: usize = 0x28;
const LCRH: usize = 0x2c;
const CR: usize = 0x30;
const IMSC: usize = 0x38;
const ICR: usize = 0x44;

const FR_BUSY: u32 = 1 << 3;
const FR_RXFE: u32 = 1 << 4;
const FR_TXFF: u32 = 1 << 5;
const LCRH_FEN: u32 = 1 << 4;
const LCRH_WLEN_8: u32 = 0b11 << 5;
const CR_UARTEN: u32 = 1 << 0;
const CR_TXE: u32 = 1 << 8;
const CR_RXE: u32 = 1 << 9;

/// Default 115200 divisor on BCM2837's 48 MHz PL011 clock (`26 * 64 + 3 = 1667`).
const DEFAULT_DIV64_115200: u64 = (26 << 6) | 3;

const CHAINLOADER_START: u64 = 0x0400_0000;
const CHAINLOADER_END: u64 = 0x0410_0000;
const MAX_RAM_LIMIT: u64 = 0x3c00_0000;
const CHUNK_SIZE: usize = 4096;

const SYNC_MAGIC: [u8; 4] = *b"HBT1";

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
    /* Preserve firmware boot arguments (x0 = dtb_pa). */
    mov     x19, x0

    /* Only CPU 0 runs the chainloader; park any secondary cores cleanly. */
    mrs     x1, mpidr_el1
    and     x1, x1, #0xff
    cbz     x1, .Lcpu0_continue
.Lpark_secondary:
    wfe
    b       .Lpark_secondary

.Lcpu0_continue:
    msr     daifset, #0xf

    /* Relocate [current _start .. +copy_size) -> [__boot_start .. __boot_copy_end). */
    adr     x1, _start
    ldr     x2, =__boot_start
    ldr     x3, =__boot_copy_end
    cmp     x1, x2
    b.eq    .Lrelocated_entry
    sub     x4, x3, x2              /* byte length to copy */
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
    /* Zero .bss now that we are running at 0x0400_0000. */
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
    bl      uartboot_main
.Lhalt:
    wfe
    b       .Lhalt
"#
);

#[inline]
fn reg_read(offset: usize) -> u32 {
    // SAFETY: `PL011_BASE + offset` is a valid BCM2837 PL011 MMIO register (MMU off).
    unsafe { ((PL011_BASE + offset) as *const u32).read_volatile() }
}

#[inline]
fn reg_write(offset: usize, val: u32) {
    // SAFETY: `PL011_BASE + offset` is a valid BCM2837 PL011 MMIO register (MMU off).
    unsafe { ((PL011_BASE + offset) as *mut u32).write_volatile(val) }
}

#[inline]
fn dsb_sy() {
    // SAFETY: `dsb sy` is a pure memory barrier.
    unsafe {
        asm!("dsb sy", options(nostack, preserves_flags));
    }
}

#[inline]
fn cntpct() -> u64 {
    let val: u64;
    // SAFETY: Reading `CNTPCT_EL0` has no side effects.
    unsafe {
        asm!("mrs {0}, cntpct_el0", out(reg) val, options(nomem, nostack, preserves_flags));
    }
    val
}

#[inline]
fn cntfrq() -> u64 {
    let val: u64;
    // SAFETY: Reading `CNTFRQ_EL0` has no side effects.
    unsafe {
        asm!("mrs {0}, cntfrq_el0", out(reg) val, options(nomem, nostack, preserves_flags));
    }
    val.max(1)
}

fn uart_wait_idle() {
    while (reg_read(FR) & FR_BUSY) != 0 {
        core::hint::spin_loop();
    }
}

fn uart_init() -> u64 {
    dsb_sy();
    uart_wait_idle();
    let ibrd = u64::from(reg_read(IBRD) & 0xffff);
    let fbrd = u64::from(reg_read(FBRD) & 0x3f);
    let base_div64 = if ibrd == 0 && fbrd == 0 {
        DEFAULT_DIV64_115200
    } else {
        (ibrd << 6) | fbrd
    };
    uart_set_div64(base_div64);
    base_div64
}

fn uart_set_div64(div64: u64) {
    let clamped = div64.clamp(64, (0xffff << 6) | 63);
    let ibrd = u32::try_from(clamped >> 6).unwrap_or(26);
    let fbrd = u32::try_from(clamped & 0x3f).unwrap_or(3);

    dsb_sy();
    uart_wait_idle();
    reg_write(CR, 0);
    reg_write(ICR, 0x7ff);
    reg_write(IMSC, 0);
    reg_write(IBRD, ibrd);
    reg_write(FBRD, fbrd);
    reg_write(LCRH, LCRH_FEN | LCRH_WLEN_8);
    reg_write(CR, CR_UARTEN | CR_TXE | CR_RXE);
    dsb_sy();

    // Drain any stale RX FIFO bytes / line glitch across the baud switch.
    while (reg_read(FR) & FR_RXFE) == 0 {
        let _ = reg_read(DR);
    }
}

fn uart_put_byte(b: u8) {
    while (reg_read(FR) & FR_TXFF) != 0 {
        core::hint::spin_loop();
    }
    reg_write(DR, u32::from(b));
}

fn uart_write(bytes: &[u8]) {
    for &b in bytes {
        uart_put_byte(b);
    }
}

fn uart_write_hex(val: u64) {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    uart_write(b"0x");
    let mut started = false;
    for shift in (0..16).rev() {
        let nibble = ((val >> (shift * 4)) & 0xf) as usize;
        if nibble != 0 || started || shift == 0 {
            started = true;
            uart_put_byte(HEX[nibble]);
        }
    }
}

fn uart_try_get_byte() -> Option<u8> {
    if (reg_read(FR) & FR_RXFE) != 0 {
        None
    } else {
        Some((reg_read(DR) & 0xff) as u8)
    }
}

fn uart_get_byte() -> u8 {
    loop {
        if let Some(b) = uart_try_get_byte() {
            return b;
        }
        core::hint::spin_loop();
    }
}

fn uart_read_exact(buf: &mut [u8]) {
    for slot in buf.iter_mut() {
        *slot = uart_get_byte();
    }
}

fn read_u32_le() -> u32 {
    let mut b = [0u8; 4];
    uart_read_exact(&mut b);
    u32::from_le_bytes(b)
}

fn read_u64_le() -> u64 {
    let mut b = [0u8; 8];
    uart_read_exact(&mut b);
    u64::from_le_bytes(b)
}

fn crc32_update(mut crc: u32, byte: u8) -> u32 {
    crc ^= u32::from(byte);
    for _ in 0..8 {
        let mask = (crc & 1).wrapping_neg();
        crc = (crc >> 1) ^ (0xedb8_8320 & mask);
    }
    crc
}

fn wait_for_sync() {
    let interval = cntfrq() / 2; // 500 ms beacon while idle
    let mut next_beacon = cntpct();
    let mut matched = 0usize;

    loop {
        if let Some(b) = uart_try_get_byte() {
            if b == SYNC_MAGIC[matched] {
                matched += 1;
                if matched == SYNC_MAGIC.len() {
                    return;
                }
            } else {
                matched = usize::from(b == SYNC_MAGIC[0]);
            }
            continue;
        }
        if matched == 0 && cntpct().wrapping_sub(next_beacon) < (u64::MAX / 2) {
            uart_write(b"BOOT>\r\n");
            next_beacon = cntpct().wrapping_add(interval);
        }
        core::hint::spin_loop();
    }
}

fn is_valid_load_range(addr: u64, len: u64) -> bool {
    if len == 0 || addr < 0x80000 {
        return false;
    }
    let Some(end) = addr.checked_add(len) else {
        return false;
    };
    if end > MAX_RAM_LIMIT {
        return false;
    }
    // Never overwrite the relocated chainloader itself.
    end <= CHAINLOADER_START || addr >= CHAINLOADER_END
}

fn handle_load() {
    let addr = read_u64_le();
    let len = read_u32_le();
    let expected_crc = read_u32_le();
    if !is_valid_load_range(addr, u64::from(len)) {
        uart_write(b"NO\n");
        return;
    }
    let Ok(base) = usize::try_from(addr) else {
        uart_write(b"NO\n");
        return;
    };
    uart_write(b"OK\n");

    let mut remaining = len as usize;
    let mut offset = 0usize;
    let mut crc = 0xffff_ffffu32;

    while remaining > 0 {
        let chunk = remaining.min(CHUNK_SIZE);
        for _ in 0..chunk {
            let byte = uart_get_byte();
            crc = crc32_update(crc, byte);
            // SAFETY: `[addr .. addr + len)` was validated to be in usable RAM outside chainloader.
            unsafe {
                ((base + offset) as *mut u8).write_volatile(byte);
            }
            offset += 1;
        }
        remaining -= chunk;
        uart_put_byte(b'K');
    }

    let actual_crc = !crc;
    if actual_crc == expected_crc {
        uart_write(b"OK\n");
    } else {
        uart_write(b"ER\n");
    }
    uart_write(&actual_crc.to_le_bytes());
}

fn write_be_prop(dst: &mut [u8], val: u64) -> bool {
    match dst.len() {
        4 => {
            if let Ok(v32) = u32::try_from(val) {
                dst.copy_from_slice(&v32.to_be_bytes());
                true
            } else {
                false
            }
        }
        8 => {
            dst.copy_from_slice(&val.to_be_bytes());
            true
        }
        _ => false,
    }
}

/// Patch existing `/chosen/linux,initrd-start` and `/chosen/linux,initrd-end` properties in place
/// inside the firmware DTB so an uploaded initramfs overrides the SD-loaded initramfs length.
fn patch_dtb_initrd(dtb_pa: u64, start: u64, end: u64) -> bool {
    const FDT_MAGIC: u32 = 0xd00d_feed;
    const FDT_BEGIN_NODE: u32 = 1;
    const FDT_END_NODE: u32 = 2;
    const FDT_PROP: u32 = 3;
    const FDT_NOP: u32 = 4;

    let Ok(base) = usize::try_from(dtb_pa) else {
        return false;
    };
    if base == 0 || !base.is_multiple_of(4) || end <= start {
        return false;
    }
    // SAFETY: `dtb_pa` is the firmware-provided 4-byte-aligned DTB header in RAM.
    let hdr = unsafe { core::slice::from_raw_parts(base as *const u8, 40) };
    if u32::from_be_bytes([hdr[0], hdr[1], hdr[2], hdr[3]]) != FDT_MAGIC {
        return false;
    }
    let total_size = u32::from_be_bytes([hdr[4], hdr[5], hdr[6], hdr[7]]) as usize;
    let off_struct = u32::from_be_bytes([hdr[8], hdr[9], hdr[10], hdr[11]]) as usize;
    let off_strings = u32::from_be_bytes([hdr[12], hdr[13], hdr[14], hdr[15]]) as usize;
    let size_struct = u32::from_be_bytes([hdr[36], hdr[37], hdr[38], hdr[39]]) as usize;
    if !(40..=2 * 1024 * 1024).contains(&total_size) || off_struct + size_struct > total_size {
        return false;
    }

    // SAFETY: DTB slice is bounded by validated `total_size`.
    let dtb = unsafe { core::slice::from_raw_parts_mut(base as *mut u8, total_size) };
    let (mut pos, struct_end) = (off_struct, off_struct + size_struct);
    let (mut depth, mut in_chosen) = (0usize, false);
    let (mut patched_start, mut patched_end) = (false, false);

    while pos + 4 <= struct_end {
        let token = u32::from_be_bytes([dtb[pos], dtb[pos + 1], dtb[pos + 2], dtb[pos + 3]]);
        pos += 4;
        match token {
            FDT_NOP => {}
            FDT_BEGIN_NODE => {
                let name_start = pos;
                while pos < struct_end && dtb[pos] != 0 {
                    pos += 1;
                }
                let entering_chosen = depth == 1 && &dtb[name_start..pos] == b"chosen";
                pos = (pos + usize::from(pos < struct_end) + 3) & !3;
                depth += 1;
                if entering_chosen {
                    in_chosen = true;
                }
            }
            FDT_END_NODE => {
                if depth == 2 {
                    in_chosen = false;
                }
                depth = depth.saturating_sub(1);
            }
            FDT_PROP => {
                if pos + 8 > struct_end {
                    break;
                }
                let len = u32::from_be_bytes([dtb[pos], dtb[pos + 1], dtb[pos + 2], dtb[pos + 3]])
                    as usize;
                let nameoff =
                    u32::from_be_bytes([dtb[pos + 4], dtb[pos + 5], dtb[pos + 6], dtb[pos + 7]])
                        as usize;
                let val_pos = pos + 8;
                pos = (val_pos + len + 3) & !3;
                if !in_chosen || pos > struct_end || off_strings + nameoff >= total_size {
                    continue;
                }
                let mut s_end = off_strings + nameoff;
                while s_end < total_size && dtb[s_end] != 0 {
                    s_end += 1;
                }
                match &dtb[off_strings + nameoff..s_end] {
                    b"linux,initrd-start" => {
                        patched_start = write_be_prop(&mut dtb[val_pos..val_pos + len], start);
                    }
                    b"linux,initrd-end" => {
                        patched_end = write_be_prop(&mut dtb[val_pos..val_pos + len], end);
                    }
                    _ => {}
                }
            }
            _ => break,
        }
    }
    patched_start && patched_end
}

fn jump_to_kernel(entry: u64, dtb_pa: u64) -> ! {
    // SAFETY: Sync writes, invalidate I-cache, and jump to validated AArch64 kernel entry point.
    unsafe {
        asm!(
            "dsb sy",
            "ic iallu",
            "dsb sy",
            "isb",
            "mov x0, {dtb}",
            "mov x1, xzr",
            "mov x2, xzr",
            "mov x3, xzr",
            "br {entry}",
            dtb = in(reg) dtb_pa,
            entry = in(reg) entry,
            options(noreturn),
        );
    }
}

#[unsafe(no_mangle)]
extern "C" fn uartboot_main(dtb_pa: u64) -> ! {
    let base_div64 = uart_init();
    uart_write(b"\r\nHATOS-UARTBOOT v1 dtb=");
    uart_write_hex(dtb_pa);
    uart_write(b" div64=");
    uart_write_hex(base_div64);
    uart_write(b"\r\n");

    wait_for_sync();
    uart_write(b"RDY\n");

    loop {
        match uart_get_byte() {
            b'P' => uart_write(b"OK\n"),
            b'B' => {
                let target_baud = u64::from(read_u32_le());
                if !(9_600..=3_000_000).contains(&target_baud) {
                    uart_write(b"NO\n");
                    continue;
                }
                uart_write(b"OK\n");
                let new_div64 = (base_div64 * 115_200 + target_baud / 2) / target_baud;
                uart_set_div64(new_div64);
            }
            b'L' => handle_load(),
            b'I' => {
                let start = read_u64_le();
                let end = read_u64_le();
                if patch_dtb_initrd(dtb_pa, start, end) {
                    uart_write(b"OK\n");
                } else {
                    uart_write(b"NO\n");
                }
            }
            b'G' => {
                let entry = read_u64_le();
                if !is_valid_load_range(entry, 64) {
                    uart_write(b"NO\n");
                    continue;
                }
                uart_write(b"GO\n");
                uart_set_div64(base_div64);
                jump_to_kernel(entry, dtb_pa);
            }
            _ => uart_write(b"??\n"),
        }
    }
}

#[panic_handler]
fn panic(_info: &PanicInfo<'_>) -> ! {
    uart_write(b"UARTBOOT PANIC\r\n");
    loop {
        // SAFETY: `wfe` halts the core cleanly on panic.
        unsafe {
            asm!("wfe", options(nomem, nostack, preserves_flags));
        }
    }
}
