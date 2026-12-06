/*
 * HATOS open bootcode — VPU and peripheral clocks.
 *
 * The VPU starts on the 19.2 MHz crystal. Only the clocks this stage needs are
 * set up here: the system timer (1 MHz) and the PL011 UART (3 MHz), both from
 * the crystal, so the stage runs without touching the PLLs.
 *
 * The VPU PLL (PLLC) and the SDRAM clock are not set up yet; see
 * `vpu_pll_init()` for the plan and the register map.
 *
 * Register values are derived from the crystal frequency, not copied:
 *   timer: 19.2 MHz / (19 + 819/4096) = 1.000 MHz
 *   uart:  19.2 MHz / (6  + 26214/4096) = 3.000 MHz
 *
 * SPDX-License-Identifier: MIT OR Apache-2.0
 */

#include "vc4.h"

#define XOSC_HZ 19200000u

static void timer_clock_init(void) {
	/* 1 MHz system timer: integer 19, fraction 819 (819/4096 = 0.2). */
	VC4_MMIO(CM_TIMERDIV) = CM_PASSWORD | (19u << 12) | 819u;
	VC4_MMIO(CM_TIMERCTL) = CM_PASSWORD | CM_SRC_OSC | CM_ENAB;
}

static void uart_clock_init(void) {
	/* 3 MHz UART clock: integer 6, fraction 26214 (26214/4096 = 6.4). */
	VC4_MMIO(CM_UARTDIV) = CM_PASSWORD | (6u << 12) | 26214u;
	VC4_MMIO(CM_UARTCTL) = CM_PASSWORD | CM_SRC_OSC | CM_FRAC_SET | CM_ENAB;
}

/*
 * Plan for the VPU PLL (PLLC), not implemented yet:
 *
 *   1. Enable PLLC from the crystal (`A2W_XOSC_CTRL`).
 *   2. Program `A2W_PLLC_CTRL` (NDIV) and `A2W_PLLC_FRAC` so that
 *      PLLC = 19.2 MHz * (52 + 87380/2^20) * 2 = 2000 MHz, and the
 *      analog/digital registers (`A2W_PLLC_ANA*`, `A2W_PLLC_DIG*`).
 *   3. Reset and release the channels through `CM_PLLC`, set the CORE0
 *      divider (`A2W_PLLC_CORE0`) to /2 (1000 MHz).
 *   4. Switch the VPU clock: `CM_VPUCTL` to the oscillator while changing
 *      `CM_VPUDIV` (4), then `CM_VPUCTL` to PLLC (250 MHz).
 *
 * The analog register values are the part still to be recovered from the
 * disassembly; until then the VPU stays on the crystal.
 */
static void vpu_pll_init(void) {
	/* Deliberately a no-op: the bring-up below is safe on the crystal. */
}

void clock_init(void) {
	(void)XOSC_HZ;
	timer_clock_init();
	uart_clock_init();
	vpu_pll_init();
}
