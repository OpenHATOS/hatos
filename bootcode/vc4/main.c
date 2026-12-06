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

	bool pll_locked = clock_init();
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
	uart_puts("vpu pll ");
	uart_puts(pll_locked ? "locked (250 MHz)" : "not locked, still on the crystal");
	uart_puts("\n");

	uart_puts("sdram ");
	if (sdram_init(version)) {
		uart_puts("ready, ");
		uart_put_hex32(g_ram_bytes);
		uart_puts(" bytes, arm ");
		uart_put_hex32(g_arm_mem);
		uart_puts("\n");
	} else {
		uart_puts("bring-up failed\n");
	}

	uart_puts("sd ");
	if (sd_init()) {
		uart_puts(g_sd.name);
		uart_puts(" ");
		uart_put_u32(g_sd.mb);
		uart_puts(" MB ");
		uart_puts(g_sd.high_capacity ? "SDHC" : "SDSC");
		uart_puts(g_sd.wide ? " 4-bit\n" : " 1-bit\n");
		uart_puts("fat ");
		if (fat_mount()) {
			uart_puts("mounted, root:\n");
			(void)fat_list();
		} else {
			uart_puts("mount failed\n");
		}
	} else {
		uart_puts("init failed\n");
	}

	uart_puts("the ARM hand-off is not implemented yet\n");

	for (;;) {
		udelay(1000000);
		uart_puts("alive ");
		uart_put_hex32(timer_us());
		uart_puts(" us\n");
	}
}
