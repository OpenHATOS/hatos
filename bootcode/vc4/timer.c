/*
 * HATOS open bootcode — system timer.
 *
 * After `clock_init()` the BCM2837 system timer runs at 1 MHz, so `ST_CLO`
 * counts microseconds and wraps about every 71 minutes.
 *
 * SPDX-License-Identifier: MIT OR Apache-2.0
 */

#include "vc4.h"

uint32_t timer_us(void) {
	return VC4_MMIO(ST_CLO);
}

void udelay(uint32_t us) {
	uint32_t start = timer_us();
	while (timer_us() - start < us) {
		/* spin */
	}
}
