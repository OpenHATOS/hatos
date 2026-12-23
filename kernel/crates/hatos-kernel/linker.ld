ENTRY(_start)

PHYS_OFFSET = 0xffffff8000000000;

PHDRS
{
    text PT_LOAD FLAGS(5);   /* R + X */
    rodata PT_LOAD FLAGS(4); /* R */
    data PT_LOAD FLAGS(6);   /* R + W */
}

SECTIONS
{
    . = PHYS_OFFSET + 0x80000;
    __kernel_start = .;
    __kernel_start_pa = . - PHYS_OFFSET;

    .text : AT(ADDR(.text) - PHYS_OFFSET) ALIGN(4096) {
        KEEP(*(.text.boot))
        *(.text .text.*)
    } :text

    .rodata : AT(ADDR(.rodata) - PHYS_OFFSET) ALIGN(4096) {
        *(.rodata .rodata.*)
        . = ALIGN(8);
        __ex_table_start = .;
        KEEP(*(.ex_table))
        __ex_table_end = .;
    } :rodata

    .data : AT(ADDR(.data) - PHYS_OFFSET) ALIGN(4096) {
        *(.data .data.*)
    } :data

    .bss (NOLOAD) : AT(ADDR(.bss) - PHYS_OFFSET) ALIGN(4096) {
        __bss_start = .;
        __bss_start_pa = . - PHYS_OFFSET;
        *(.bss .bss.*)
        *(COMMON)
        . = ALIGN(16);
        __bss_end = .;
        __bss_end_pa = . - PHYS_OFFSET;
    } :data

    /* Static 4 KiB-aligned bootstrap page tables (1 L1 + 2 L2 = 12 KiB covering 0..2 GiB). */
    . = ALIGN(4096);
    __boot_pgt_l1 = .;
    __boot_pgt_l1_pa = . - PHYS_OFFSET;
    . += 4096;
    __boot_pgt_l2_0 = .;
    __boot_pgt_l2_0_pa = . - PHYS_OFFSET;
    . += 4096;
    __boot_pgt_l2_1 = .;
    __boot_pgt_l2_1_pa = . - PHYS_OFFSET;
    . += 4096;

    /* Core 0 boot stack (64 KiB) + Secondary cores 1..3 stacks (3 * 32 KiB). */
    . = ALIGN(4096);
    __boot_stack_bottom = .;
    . += 0x10000;
    __boot_stack_top = .;

    __secondary_stacks_bottom = .;
    . += 0x18000; /* 3 * 32 KiB */
    __secondary_stacks_top = .;

    . = ALIGN(4096);
    __kernel_end = .;
    __kernel_end_pa = . - PHYS_OFFSET;
    __kernel_image_size = __kernel_end - __kernel_start;

    /DISCARD/ : {
        *(.comment)
        *(.eh_frame*)
        *(.note*)
    }
}
