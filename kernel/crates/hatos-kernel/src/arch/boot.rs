//! `AArch64` early boot assembly with a 64-byte ARM64 Linux `Image` header,
//! higher-half `TTBR1_EL1` MMU bootstrap, and secondary-CPU spin-table entry.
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

    /* Drop EL3 -> EL2 -> EL1 cleanly. */
    bl      .Ldrop_to_el1

    /* Zero .bss + boot page tables using PC-relative physical addresses. */
    adrp    x2, __bss_start
    add     x2, x2, :lo12:__bss_start
    adrp    x3, __boot_stack_bottom
    add     x3, x3, :lo12:__boot_stack_bottom
.Lzero_bss:
    cmp     x2, x3
    b.hs    .Lbss_done
    stp     xzr, xzr, [x2], #16
    b       .Lzero_bss

.Lbss_done:
    /* Build 3-level 39-bit VA bootstrap page tables (4 KiB granule, 2 MiB L2 blocks):
     *   L1[0] -> L2_0 covering 0x0000_0000..0x3fff_ffff (1 GiB):
     *     [0..480)   0x0000_0000..0x3c00_0000 : Attr0 Normal-WB-WA (960 MiB RAM)
     *     [480..504) 0x3c00_0000..0x3f00_0000 : Attr2 Normal-NC (64 MiB VideoCore/FB)
     *     [504..512) 0x3f00_0000..0x4000_0000 : Attr1 Device-nGnRnE (16 MiB BCM2837 MMIO)
     *   L1[1] -> L2_1 covering 0x4000_0000..0x7fff_ffff:
     *     [0..8)     0x4000_0000..0x4100_0000 : Attr1 Device-nGnRnE (ARM Local Peripherals)
     */
    adrp    x0, __boot_pgt_l1
    add     x0, x0, :lo12:__boot_pgt_l1
    adrp    x1, __boot_pgt_l2_0
    add     x1, x1, :lo12:__boot_pgt_l2_0
    adrp    x2, __boot_pgt_l2_1
    add     x2, x2, :lo12:__boot_pgt_l2_1

    orr     x3, x1, #3              /* L1[0] = L2_0 | TABLE | VALID */
    str     x3, [x0, #0]
    orr     x3, x2, #3              /* L1[1] = L2_1 | TABLE | VALID */
    str     x3, [x0, #8]

    /* Fill L2_0[0..480): Normal-WB-WA (Attr0, ISH, AF=1, UXN=1) */
    mov     x3, #0                  /* current physical address */
    mov     x4, #0                  /* index */
    ldr     x5, =0x0040000000000701 /* UXN | AF | SH=ISH | Attr0 | Block | Valid */
.Lmap_ram:
    cmp     x4, #480
    b.hs    .Lmap_fb
    orr     x6, x3, x5
    str     x6, [x1, x4, lsl #3]
    add     x3, x3, #0x200000       /* +2 MiB */
    add     x4, x4, #1
    b       .Lmap_ram

    /* Fill L2_0[480..504): Normal-NC (Attr2, ISH, AF=1, PXN=1, UXN=1) */
.Lmap_fb:
    ldr     x5, =0x0060000000000709 /* UXN | PXN | AF | SH=ISH | Attr2 | Block | Valid */
.Lmap_fb_loop:
    cmp     x4, #504
    b.hs    .Lmap_mmio0
    orr     x6, x3, x5
    str     x6, [x1, x4, lsl #3]
    add     x3, x3, #0x200000
    add     x4, x4, #1
    b       .Lmap_fb_loop

    /* Fill L2_0[504..512): Device-nGnRnE (Attr1, OSH, AF=1, PXN=1, UXN=1) */
.Lmap_mmio0:
    ldr     x5, =0x0060000000000605 /* UXN | PXN | AF | SH=OSH | Attr1 | Block | Valid */
.Lmap_mmio0_loop:
    cmp     x4, #512
    b.hs    .Lmap_mmio1
    orr     x6, x3, x5
    str     x6, [x1, x4, lsl #3]
    add     x3, x3, #0x200000
    add     x4, x4, #1
    b       .Lmap_mmio0_loop

    /* Fill L2_1[0..8): ARM Local Peripherals 0x4000_0000..0x4100_0000 */
.Lmap_mmio1:
    mov     x4, #0
.Lmap_mmio1_loop:
    cmp     x4, #8
    b.hs    .Lenable_mmu_primary
    orr     x6, x3, x5
    str     x6, [x2, x4, lsl #3]
    add     x3, x3, #0x200000
    add     x4, x4, #1
    b       .Lmap_mmio1_loop

.Lenable_mmu_primary:
    bl      .Lenable_mmu
    ldr     x2, =.Lprimary_high
    br      x2

.Lprimary_high:
    ldr     x2, =__boot_stack_top
    mov     sp, x2
    mov     x0, x19
    bl      kmain
    b       .Lpark_core

    /* Entry point for secondary CPUs released via spin-table mailboxes. */
    .global secondary_entry
    .type secondary_entry, %function
secondary_entry:
    bl      .Ldrop_to_el1
    bl      .Lenable_mmu
    ldr     x2, =.Lsecondary_high
    br      x2

.Lsecondary_high:
    mrs     x0, mpidr_el1
    and     x0, x0, #0xff
    /* Each secondary core (1..3) gets a 32 KiB stack slice in __secondary_stacks. */
    sub     x1, x0, #1
    lsl     x1, x1, #15             /* * 32 KiB */
    add     x1, x1, #0x8000         /* top of slice */
    ldr     x2, =__secondary_stacks_bottom
    add     x2, x2, x1
    mov     sp, x2
    bl      secondary_main
    b       .Lpark_core

/* Helper: step down EL3 -> EL2 -> EL1h, enabling EL1/EL0 timer & FP/SIMD. Preserves x30. */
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
    /* Enable FP/SIMD for EL1 and EL0 (CPACR_EL1.FPEN = 0b11). */
    mov     x2, #(3 << 20)
    msr     cpacr_el1, x2
    isb
    ret     x20

/* Helper: configure MAIR_EL1, TCR_EL1, TTBR0/1_EL1, and enable MMU + caches. */
.Lenable_mmu:
    adrp    x0, __boot_pgt_l1
    add     x0, x0, :lo12:__boot_pgt_l1

    /* MAIR_EL1: Attr0=0xFF (Normal-WB), Attr1=0x00 (Device-nGnRnE), Attr2=0x44 (Normal-NC) */
    ldr     x1, =0x00000000004400ff
    msr     mair_el1, x1

    /* TCR_EL1: 39-bit VA (T0SZ=25, T1SZ=25), 4 KiB granule (TG0=00, TG1=10),
     * WB-WA inner/outer cacheable, ISH, 40-bit IPS (0b010).
     */
    ldr     x1, =0x00000002b5193519
    msr     tcr_el1, x1

    msr     ttbr0_el1, x0
    msr     ttbr1_el1, x0
    dsb     ish
    tlbi    vmalle1is
    dsb     ish
    isb

    mrs     x1, sctlr_el1
    orr     x1, x1, #(1 << 0)       /* M: MMU enable */
    orr     x1, x1, #(1 << 2)       /* C: D-cache enable */
    orr     x1, x1, #(1 << 12)      /* I: I-cache enable */
    orr     x1, x1, #(1 << 15)      /* UCT: allow EL0 CTR_EL0 reads */
    orr     x1, x1, #(1 << 26)      /* UCI: allow EL0 DC CVAU / IC IVAU */
    bic     x1, x1, #(1 << 1)       /* A: disable strict alignment fault */
    bic     x1, x1, #(1 << 25)      /* EE: little-endian EL1 */
    bic     x1, x1, #(1 << 24)      /* E0E: little-endian EL0 */
    msr     sctlr_el1, x1
    isb
    ret

.Lpark_core:
    wfe
    b       .Lpark_core
"#
);
