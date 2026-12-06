/*
 * HATOS open bootcode — VideoCore IV (VPU) stage-1 entry.
 *
 * The on-chip Boot ROM loads this image to 0x80000000 (the L2 cache is used
 * as RAM before SDRAM is up) and enters at 0x80000200, so the first 0x200
 * bytes are a zero gap. The 0x200 gap and entry address are the hardware ABI;
 * everything else here is ours.
 *
 * SPDX-License-Identifier: MIT OR Apache-2.0
 */

.section .text.start, "ax"

	.space 0x200

.globl _start
_start:
	di                          /* interrupts off; nothing here uses them */
	version r0                  /* r0 = VPU version/CPU id (revision field) */
	mov sp, 0x8001b000          /* stack grows down from just below vectors */
	bl bootcode_main            /* r0 = version, the first argument */
1:	b 1b
