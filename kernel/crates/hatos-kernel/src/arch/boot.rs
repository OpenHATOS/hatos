//! `AArch64` early boot assembly with a standard 64-byte ARM64 Linux `Image` header.
//!
//! Supports entering at EL3, EL2, or EL1 so the same binary boots cleanly under
//! QEMU `-M raspi3b` and physical Raspberry Pi 3 B firmware (`kernel8.img`).

use core::arch::global_asm;

global_asm!(
    r#"
    .section .text.boot, "ax"
    .global _start
    .type _start, %function
_start:
    /* Standard 64-byte ARM64 Linux Image header (Documentation/arch/arm64/booting.rst) */
    b       _start_entry            /* 0x00: code0 */
    nop                             /* 0x04: code1 */
    .quad   0x80000                 /* 0x08: text_offset (512 KiB) */
    .quad   __kernel_image_size     /* 0x10: image_size */
    .quad   0x2                     /* 0x18: flags (little-endian, 4 KiB pages) */
    .quad   0                       /* 0x20: res2 */
    .quad   0                       /* 0x28: res3 */
    .quad   0                       /* 0x30: res4 */
    .word   0x644d5241              /* 0x38: magic "ARM\x64" */
    .word   0                       /* 0x3c: res5 */

_start_entry:
    /* Preserve physical DTB pointer passed in x0 across EL transitions. */
    mov     x19, x0

    /* Park any secondary CPU that enters _start directly. */
    mrs     x1, mpidr_el1
    and     x1, x1, #0xff
    cbnz    x1, .Lpark_core

    /* Check CurrentEL (bits [3:2]) and step down to EL1h cleanly. */
    mrs     x1, CurrentEL
    lsr     x1, x1, #2
    cmp     x1, #3
    b.eq    .Lfrom_el3
    cmp     x1, #2
    b.eq    .Lfrom_el2
    b       .Lel1_entry

.Lfrom_el3:
    /* SCR_EL3: RW=1 (AArch64 lower EL), HCE=1, NS=1, RES1 bits 4..5 */
    mov     x2, #0x5b1
    msr     scr_el3, x2
    /* SPSR_EL3: DAIF masked (0x3c0) | EL2h (0x9) */
    mov     x2, #0x3c9
    msr     spsr_el3, x2
    adr     x2, .Lfrom_el2
    msr     elr_el3, x2
    eret

.Lfrom_el2:
    /* Allow EL1/EL0 access to physical counter and physical timer. */
    mrs     x2, cnthctl_el2
    orr     x2, x2, #3
    msr     cnthctl_el2, x2
    msr     cntvoff_el2, xzr

    /* HCR_EL2: RW=1 (EL1 runs in AArch64). */
    mov     x2, #(1 << 31)
    msr     hcr_el2, x2

    /* Disable FP/SIMD traps to EL2. */
    msr     cptr_el2, xzr

    /* SPSR_EL2: DAIF masked (0x3c0) | EL1h (0x5) */
    mov     x2, #0x3c5
    msr     spsr_el2, x2
    adr     x2, .Lel1_entry
    msr     elr_el2, x2
    eret

.Lel1_entry:
    /* Load primary boot stack pointer. */
    adrp    x2, __boot_stack_top
    add     x2, x2, :lo12:__boot_stack_top
    mov     sp, x2

    /* Zero .bss (linker aligns __bss_start and __bss_end to 16 bytes). */
    adrp    x2, __bss_start
    add     x2, x2, :lo12:__bss_start
    adrp    x3, __bss_end
    add     x3, x3, :lo12:__bss_end
.Lzero_bss:
    cmp     x2, x3
    b.hs    .Lbss_done
    stp     xzr, xzr, [x2], #16
    b       .Lzero_bss

.Lbss_done:
    mov     x0, x19
    bl      kmain

.Lpark_core:
    wfe
    b       .Lpark_core
"#
);
