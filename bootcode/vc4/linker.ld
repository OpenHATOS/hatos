/*
 * HATOS open bootcode — VideoCore IV (VPU) stage-1 link script.
 *
 * The image runs from the 128 KiB L2 cache window at 0x80000000, with the
 * stack top just below the exception vector table at 0x8001b000.
 *
 * SPDX-License-Identifier: MIT OR Apache-2.0
 */

ENTRY(_start)

MEMORY
{
	l2 (rwx) : ORIGIN = 0x80000000, LENGTH = 0x20000
}

SECTIONS
{
	.text : {
		KEEP(*(.text.start))
		*(.text .text.*)
	} > l2

	.rodata : { *(.rodata .rodata.*) } > l2

	.data : { *(.data .data.*) } > l2

	.bss (NOLOAD) : {
		. = ALIGN(4);
		*(.bss .bss.* COMMON)
		. = ALIGN(4);
	} > l2

	/DISCARD/ : { *(.comment) *(.note*) *(.eh_frame*) }
}
