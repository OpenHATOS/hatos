/*
 * HATOS open bootcode — VPU PLL and peripheral clocks.
 *
 * The VPU starts on the 19.2 MHz crystal. `clock_init()` sets the system timer
 * (1 MHz) and PL011 UART clock (3 MHz) from the crystal, then switches the VPU
 * to PLLC (250 MHz).
 *
 * PLLC is brought up with a lock check: after the sequence runs we poll the
 * PLLC-locked bit for a bounded time, and if it never sets we put the VPU
 * control registers back and stay on the crystal, so a wrong analog sequence
 * cannot hang the boot.
 *
 * The divider and analog values below are hardware facts recovered from the
 * stock firmware's behaviour (disassembly); the register and field names come
 * from the Broadcom VideoCore headers. PLLC target:
 *
 *   19.2 MHz * (52 + 87380/2^20) * 2 = 2000 MHz
 *   A2W_PLLC_CORE0 = /2               = 1000 MHz
 *   CM_VPUDIV      = /4               =  250 MHz
 *
 * SPDX-License-Identifier: MIT OR Apache-2.0
 */

#include "vc4.h"

#define PLLC_NDIV 52u
#define PLLC_FRAC 87380u
#define PLLC_PDIV 1u
#define PLLC_CORE0_DIV 2u
#define VPU_DIV 4u

/* Bounded wait for the PLLC lock bit (microseconds). */
#define PLL_LOCK_TIMEOUT_US 100000u

static void timer_clock_init(void) {
	/* 1 MHz system timer; HATOS_CM_TIMERDIV is computed in the Rust `clock` module. */
	VC4_MMIO(CM_TIMERDIV) = CM_PASSWORD | HATOS_CM_TIMERDIV;
	VC4_MMIO(CM_TIMERCTL) = CM_PASSWORD | CM_SRC_OSC | CM_ENAB;
}

static void uart_clock_init(void) {
	/* 3 MHz UART clock; HATOS_CM_UARTDIV is computed in the Rust `clock` module. */
	VC4_MMIO(CM_UARTDIV) = CM_PASSWORD | HATOS_CM_UARTDIV;
	VC4_MMIO(CM_UARTCTL) = CM_PASSWORD | CM_SRC_OSC | CM_FRAC_SET | CM_ENAB;
}

static bool pllc_locked(void) {
	return (VC4_MMIO(A2W_XOSC_CTRL) & A2W_XOSC_CTRL_PLLCOK) != 0;
}

static bool vpu_pll_init(void) {
	uint32_t saved_ctl = VC4_MMIO(CM_VPUCTL);
	uint32_t saved_div = VC4_MMIO(CM_VPUDIV);
	uint32_t ctrl = CM_PASSWORD | PLLC_NDIV | (PLLC_PDIV << A2W_PLLC_CTRL_PDIV_SHIFT);

	/* Enable PLLC from the crystal and program the dividers. */
	VC4_MMIO(A2W_XOSC_CTRL) |= CM_PASSWORD | A2W_XOSC_CTRL_PLLCEN;
	VC4_MMIO(A2W_PLLC_FRAC) = CM_PASSWORD | PLLC_FRAC;
	VC4_MMIO(A2W_PLLC_CTRL) = ctrl;

	/* Analog and digital tuning. */
	VC4_MMIO(A2W_PLLC_ANA3) = CM_PASSWORD | 0x100u;
	VC4_MMIO(A2W_PLLC_ANA2) = CM_PASSWORD | 0x0u;
	VC4_MMIO(A2W_PLLC_ANA1) = CM_PASSWORD | 0x144000u;
	VC4_MMIO(A2W_PLLC_ANA0) = CM_PASSWORD | 0x0u;

	VC4_MMIO(CM_PLLC) = CM_PASSWORD | CM_PLLC_DIGRST;
	VC4_MMIO(CM_PLLC) = CM_PASSWORD | CM_PLLC_DIGRST | CM_PLLC_HOLDPER
	                    | CM_PLLC_HOLDCORE2 | CM_PLLC_HOLDCORE1 | CM_PLLC_HOLDCORE0;

	VC4_MMIO(A2W_PLLC_DIG3) = CM_PASSWORD | 0x0u;
	VC4_MMIO(A2W_PLLC_DIG2) = CM_PASSWORD | 0x400000u;
	VC4_MMIO(A2W_PLLC_DIG1) = CM_PASSWORD | 0x5u;
	VC4_MMIO(A2W_PLLC_DIG0) = CM_PASSWORD | PLLC_NDIV | 0x555000u;

	VC4_MMIO(A2W_PLLC_CTRL) = ctrl | A2W_PLLC_CTRL_PRSTN;

	VC4_MMIO(A2W_PLLC_DIG3) = CM_PASSWORD | 0x42u;
	VC4_MMIO(A2W_PLLC_DIG2) = CM_PASSWORD | 0x500401u;
	VC4_MMIO(A2W_PLLC_DIG1) = CM_PASSWORD | 0x4005u;
	VC4_MMIO(A2W_PLLC_DIG0) = CM_PASSWORD | PLLC_NDIV | 0x555000u;

	VC4_MMIO(A2W_PLLC_CORE0) = CM_PASSWORD | PLLC_CORE0_DIV;

	/* Load CORE0, then release the per-channel holds. */
	VC4_MMIO(CM_PLLC) = CM_PASSWORD | CM_PLLC_DIGRST | CM_PLLC_HOLDPER
	                    | CM_PLLC_HOLDCORE2 | CM_PLLC_HOLDCORE1 | CM_PLLC_HOLDCORE0
	                    | CM_PLLC_LOADCORE0;
	VC4_MMIO(CM_PLLC) = CM_PASSWORD | CM_PLLC_DIGRST | CM_PLLC_HOLDPER
	                    | CM_PLLC_HOLDCORE2 | CM_PLLC_HOLDCORE1 | CM_PLLC_HOLDCORE0;
	VC4_MMIO(CM_PLLC) = CM_PASSWORD | CM_PLLC_DIGRST | CM_PLLC_HOLDPER
	                    | CM_PLLC_HOLDCORE2 | CM_PLLC_HOLDCORE1;

	/* Switch the VPU to PLLC only once it has locked; otherwise stay on the crystal. */
	for (uint32_t waited = 0; waited < PLL_LOCK_TIMEOUT_US; waited += 100) {
		if (pllc_locked()) {
			/* Oscillator while the divider changes, then PLLC. */
			VC4_MMIO(CM_VPUCTL) = CM_PASSWORD | CM_VPUCTL_FRAC | CM_SRC_OSC | CM_VPUCTL_GATE;
			VC4_MMIO(CM_VPUDIV) = CM_PASSWORD | (VPU_DIV << 12);
			VC4_MMIO(CM_VPUCTL) = CM_PASSWORD | CM_SRC_PLLC | CM_VPUCTL_GATE;
			VC4_MMIO(CM_VPUCTL) = CM_PASSWORD | CM_SRC_PLLC | CM_VPUCTL_GATE | CM_ENAB;
			return true;
		}
		udelay(100);
	}

	/* Not locked: put the VPU control registers back. */
	VC4_MMIO(CM_VPUCTL) = saved_ctl;
	VC4_MMIO(CM_VPUDIV) = saved_div;
	return false;
}

bool clock_init(void) {
	timer_clock_init();
	uart_clock_init();
	bool locked = vpu_pll_init();
	g_vpu_hz = locked ? 250000000u : 19200000u;
	return locked;
}
