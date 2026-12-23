ENTRY(_start)

PHDRS
{
    text PT_LOAD FLAGS(5);   /* R + X */
    rodata PT_LOAD FLAGS(4); /* R */
    data PT_LOAD FLAGS(6);   /* R + W */
}

SECTIONS
{
    /* Linked at 64 MiB so the chainloader relocates itself completely out of the way of
     * loaded kernels (0x80000..32 MiB), QEMU DTB (0x2600000), initramfs (0x8000000),
     * and Raspberry Pi 3 B DTB (0x2eff7400).
     */
    . = 0x04000000;
    __boot_start = .;

    .text : ALIGN(4096) {
        KEEP(*(.text.boot))
        *(.text .text.*)
    } :text

    .rodata : ALIGN(4096) {
        *(.rodata .rodata.*)
    } :rodata

    .data : ALIGN(4096) {
        *(.data .data.*)
    } :data

    . = ALIGN(8);
    __boot_copy_end = .;

    .bss (NOLOAD) : ALIGN(4096) {
        __bss_start = .;
        *(.bss .bss.*)
        *(COMMON)
        . = ALIGN(16);
        __bss_end = .;
    } :data

    . = ALIGN(4096);
    __boot_stack_bottom = .;
    . += 0x8000; /* 32 KiB stack */
    __boot_stack_top = .;

    . = ALIGN(4096);
    __boot_end = .;
    __boot_image_size = __boot_end - __boot_start;

    /DISCARD/ : {
        *(.comment)
        *(.eh_frame*)
        *(.note*)
    }
}
