/*
 * HATOS open bootcode — shared declarations and clock/power constants.
 *
 * Register addresses come from vc4/regs.h (generated from the Rust map). The
 * clock-control field values are the BCM2837 clock-manager layout.
 *
 * SPDX-License-Identifier: MIT OR Apache-2.0
 */

#pragma once

#include <stdint.h>

#include "regs.h"

/* The clock and power managers require this password in bits 24..31. */
#define CM_PASSWORD 0x5a000000u

/* CM_*CTL source-select field (bits 0..3). */
#define CM_SRC_OSC 0x1u
#define CM_SRC_PLLC 0x5u
#define CM_SRC_PLLD 0x6u

/* CM_*CTL misc bits. */
#define CM_ENAB (1u << 4)     /* clock enable */
#define CM_FRAC_SET (1u << 5) /* MASH/divider accept */

/* clock.c */
void clock_init(void);

/* timer.c */
uint32_t timer_us(void);
void udelay(uint32_t us);

/* uart.c */
void uart_init(void);
void uart_putc(char c);
void uart_puts(const char *s);
void uart_put_hex32(uint32_t value);

/* main.c */
void panic(const char *msg);
