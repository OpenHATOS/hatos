/*
 * HATOS open bootcode — shared declarations and clock/power constants.
 *
 * Register addresses come from vc4/regs.h (generated from the Rust map). The
 * clock-control field values are the BCM2837 clock-manager and PLL layout
 * (field positions from the Broadcom VideoCore headers).
 *
 * SPDX-License-Identifier: MIT OR Apache-2.0
 */

#pragma once

#include <stdbool.h>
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

/* CM_VPUCTL (0x7e101008). */
#define CM_VPUCTL_FRAC (1u << 9)
#define CM_VPUCTL_BUSY (1u << 7)
#define CM_VPUCTL_GATE (1u << 6)

/* A2W_XOSC_CTRL (0x7e102190). */
#define A2W_XOSC_CTRL_PLLCEN (1u << 0)
#define A2W_XOSC_CTRL_PLLCOK (1u << 12)

/* A2W_PLLC_CTRL (0x7e102120). */
#define A2W_PLLC_CTRL_NDIV_MASK 0x3ffu
#define A2W_PLLC_CTRL_PDIV_SHIFT 12
#define A2W_PLLC_CTRL_PRSTN (1u << 17)

/* CM_PLLC (0x7e101108). */
#define CM_PLLC_DIGRST (1u << 9)
#define CM_PLLC_ANARST (1u << 8)
#define CM_PLLC_HOLDPER (1u << 7)
#define CM_PLLC_LOADPER (1u << 6)
#define CM_PLLC_HOLDCORE2 (1u << 5)
#define CM_PLLC_LOADCORE2 (1u << 4)
#define CM_PLLC_HOLDCORE1 (1u << 3)
#define CM_PLLC_LOADCORE1 (1u << 2)
#define CM_PLLC_HOLDCORE0 (1u << 1)
#define CM_PLLC_LOADCORE0 (1u << 0)

/* clock.c: returns true when the VPU PLL (PLLC) locked and took over. */
bool clock_init(void);

/* timer.c */
uint32_t timer_us(void);
void udelay(uint32_t us);

/* uart.c */
void uart_init(void);
void uart_putc(char c);
void uart_puts(const char *s);
void uart_put_u32(uint32_t value);
void uart_put_hex32(uint32_t value);

/* sdram.c */
extern uint32_t g_ram_bytes;
extern uint32_t g_arm_mem;
bool sdram_init(uint32_t cpuid);

/* sd.c */
#define SD_RUN_MAX 2048u
struct sd_card {
	bool ready;
	bool high_capacity;
	bool wide;
	uint32_t mb;
	uint32_t khz;
	char name[6];
};
extern struct sd_card g_sd;
extern uint32_t g_vpu_hz;
bool sd_init(void);
bool sd_read(uint32_t lba, uint32_t *buf);
bool sd_read_blocks(uint32_t lba, uint32_t n, uint32_t *buf);

/* fat.c */
bool fat_mount(void);
bool fat_list(void);
int32_t fat_load(const char *name, uint32_t addr, uint32_t max);
int32_t fat_size(const char *name);

/* main.c */
void panic(const char *msg);
