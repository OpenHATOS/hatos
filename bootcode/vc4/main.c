/*
 * HATOS open bootcode — VideoCore IV (VPU) stage-1 main.
 *
 * What this cut does: reads the VPU version, brings up the system timer and
 * the PL011 UART, and prints a banner with a microsecond timestamp.
 *
 * Not implemented yet: the VPU PLL (PLLC), LPDDR2 SDRAM, the SD card and FAT,
 * and the hand-off to the ARM (`armstub8` + kernel). Those are the next steps;
 * see README.md and ../build/pi3-firmware/analysis/bootcode-entry-annotated.md.
 *
 * SPDX-License-Identifier: MIT OR Apache-2.0
 */

#include "vc4.h"

void panic(const char *msg) {
	uart_puts("\nPANIC: ");
	uart_puts(msg);
	uart_puts("\n");
	for (;;) {
	}
}

/* `version r0`, taken from start.S before the call. */
static uint32_t vpu_version;

void bootcode_main(uint32_t version) {
	vpu_version = version;

	clock_init();
	uart_init();

	uart_puts("\nHATOS open bootcode — VPU stage 1\n");
	uart_puts("vpu version ");
	uart_put_hex32(vpu_version);
	uart_puts(" (revision field ");
	uart_put_hex32((vpu_version >> 4) & 0xfffu);
	uart_puts(")\n");
	uart_puts("timer ");
	uart_put_hex32(timer_us());
	uart_puts(" us\n");
	uart_puts("clock/PLL, SDRAM, SD/FAT and the ARM hand-off are not implemented yet\n");

	for (;;) {
		udelay(1000000);
		uart_puts("alive ");
		uart_put_hex32(timer_us());
		uart_puts(" us\n");
	}
}
