/*
 * HATOS open bootcode — LPDDR2 SDRAM bring-up.
 *
 * The register order and timing values here are hardware facts recovered from
 * the stock firmware's behaviour (disassembly) and cross-checked with the
 * public rpi-open-firmware / lk-overlay SDRAM sequences; the register and
 * field names come from the Broadcom VideoCore headers. This code is written
 * from scratch and is untested on hardware.
 *
 * Two phases, as the controller needs:
 *   1. slow clock from the oscillator, controller up, PVT calibration, and a
 *      read of the vendor and density mode registers;
 *   2. full speed from the PHY's DDR PLL (19.2 * 0x53 / 4 = 398.4 MHz) with
 *      the real timings, then a self test.
 *
 * We run from the L2 cache, so changing the SDRAM clock is safe here.
 *
 * SPDX-License-Identifier: MIT OR Apache-2.0
 */

#include "vc4.h"

/* SDRAM controller (SD_BASE = 0x7ee00000). */
#define SD_CS_OFF 0x00
#define SD_PT2_OFF 0x10
#define SD_PT1_OFF 0x14
#define SD_PHYC_OFF 0x60
#define SD_MRT_OFF 0x64
#define SD_MR_OFF 0x90
#define SD_SD_OFF 0x94
#define SD_SE_OFF 0x98
#define SD_SA_OFF 0x04
#define SD_SB_OFF 0x08
#define SD_SC_OFF 0x0c

/* SD_CS (0x7ee00000). */
#define SD_CS_RESTRT (1u << 0)
#define SD_CS_EN (1u << 1)
#define SD_CS_STBY (1u << 3)
#define SD_CS_STATEN (1u << 6)
#define SD_CS_STOP (1u << 7)
#define SD_CS_SDUP (1u << 15)
#define SD_CS_DEL_KEEP (1u << 18)
#define SD_CS_DPD (1u << 2)
#define SD_CS_ASHDN_T_LSB 19

/* SD_MR (0x7ee00090). */
#define SD_MR_DONE (1u << 31)
#define SD_MR_TIMEOUT (1u << 30)
#define SD_MR_HI_Z (1u << 29)
#define SD_MR_RW (1u << 28)
#define SD_MR_RDATA_MASK 0x00ff0000u
#define SD_MR_RDATA_LSB 16

/* Address/command PHY (0x7ee06000) and data PHY (0x7ee07000). */
#define APHY_DDR_PLL_GLOBAL_RESET 0x7ee06024
#define APHY_DDR_PLL_POST_DIV_RESET 0x7ee06028
#define APHY_DDR_PLL_VCO_FREQ_CNTRL0 0x7ee0602c
#define APHY_DDR_PLL_VCO_FREQ_CNTRL1 0x7ee06030
#define APHY_DDR_PLL_MDIV_VALUE 0x7ee06034
#define APHY_DDR_PLL_LOCK_STATUS 0x7ee06048
#define APHY_DDR_PLL_PWRDWN 0x7ee06058
#define APHY_GLBL_ADDR_DLL_RESET 0x7ee06004
#define APHY_GLBL_ADR_DLL_LOCK_STAT 0x7ee06020
#define APHY_ADDR_PAD_DRV_SLEW_CTRL 0x7ee06068
#define APHY_ADDR_PVT_COMP_CTRL 0x7ee06070
#define APHY_ADDR_PVT_COMP_STATUS 0x7ee06078
#define APHY_PHY_BIST_CNTRL_SPR 0x7ee06080

#define DPHY_GLBL_DQ_DLL_RESET 0x7ee07004
#define DPHY_GLBL_MSTR_DLL_LOCK_STAT 0x7ee07018
#define DPHY_BOOT_READ_DQS_GATE_CTRL 0x7ee07040
#define DPHY_DQ_PHY_MISC_CTRL 0x7ee07048
#define DPHY_DQ_PAD_DRV_SLEW_CTRL 0x7ee0704c
#define DPHY_DQ_PAD_MISC_CTRL 0x7ee07050
#define DPHY_DQ_PVT_COMP_CTRL 0x7ee07054
#define DPHY_DQ_PVT_COMP_STATUS 0x7ee0705c

/* Clock manager and power. */
#define CM_SDCCTL 0x7e1011a8
#define CM_SDCDIV 0x7e1011ac
#define CM_SDCCTL_ACCPT (1u << 16)
#define CM_SDCCTL_UPDATE (1u << 17)
#define CM_SDCCTL_CTRL_MASK 0xf000u
#define CM_SDCCTL_CTRL_LSB 12
#define CM_SDCCTL_BUSY (1u << 7)
#define CM_SDCCTL_ENAB (1u << 4)
#define CM_SDCCTL_SRC_LSB 0

#define PM_SMPS 0x7e10006c
#define A2W_SMPS_LDO0 0x7e1020d0
#define A2W_SMPS_LDO1 0x7e1020d4

/* Crystal oscillator control. */
#define A2W_XOSC_CTRL_DDREN (1u << 4)

#define ALIAS_UNCACHED 0xc0000000u
#define VC_MEM 0x02000000u /* 32 MB for the VideoCore */

/* LPDDR2 mode-register indices. */
#define MR_DEVICE_FEATURE_2 2
#define MR_IO_CONFIG 3
#define MR_MANUFACTURER_ID 5
#define MR_METRICS 8
#define MR_CALIBRATION 10

/* Bounded wait helper: microseconds. */
#define WAIT_US 100000u

uint32_t g_ram_bytes;
uint32_t g_arm_mem;

static uint32_t sd(uint32_t off) {
	return VC4_MMIO(SD_BASE + off);
}

static void sd_set(uint32_t off, uint32_t value) {
	VC4_MMIO(SD_BASE + off) = value;
}

/* Wait for a register to satisfy `ok`, up to WAIT_US, polling `mask`. */
static bool wait_masked(uint32_t addr, uint32_t mask, bool want_set) {
	for (uint32_t waited = 0; waited < WAIT_US; waited += 10) {
		bool set = (VC4_MMIO(addr) & mask) != 0;
		if (set == want_set) {
			return true;
		}
		udelay(10);
	}
	return false;
}

static void clkman_update_begin(void) {
	VC4_MMIO(CM_SDCCTL) |= CM_PASSWORD | CM_SDCCTL_UPDATE;
	(void)wait_masked(CM_SDCCTL, CM_SDCCTL_ACCPT, true);
}

static void clkman_update_end(void) {
	VC4_MMIO(CM_SDCCTL) = CM_PASSWORD | (VC4_MMIO(CM_SDCCTL) & ~CM_SDCCTL_UPDATE);
	(void)wait_masked(CM_SDCCTL, CM_SDCCTL_ACCPT, false);
}

static bool reset_phy_dll(void) {
	VC4_MMIO(APHY_PHY_BIST_CNTRL_SPR) = 0x30;
	VC4_MMIO(DPHY_GLBL_DQ_DLL_RESET) = 0x1;
	VC4_MMIO(APHY_GLBL_ADDR_DLL_RESET) = 0x1;

	/* a few reads as a short stall */
	(void)sd(SD_CS_OFF);
	(void)sd(SD_CS_OFF);
	(void)sd(SD_CS_OFF);
	(void)sd(SD_CS_OFF);

	VC4_MMIO(DPHY_GLBL_DQ_DLL_RESET) = 0x0;
	VC4_MMIO(APHY_GLBL_ADDR_DLL_RESET) = 0x0;

	return wait_masked(DPHY_GLBL_MSTR_DLL_LOCK_STAT, 0xffffu, true);
}

static void switch_to_cprman_clock(uint32_t source, uint32_t div) {
	VC4_MMIO(CM_SDCDIV) = CM_PASSWORD | (div << 12);
	VC4_MMIO(CM_SDCCTL) = CM_PASSWORD | (VC4_MMIO(CM_SDCCTL) & ~0xfu) | source;
	VC4_MMIO(CM_SDCCTL) |= CM_PASSWORD | CM_SDCCTL_ENAB;
	(void)wait_masked(CM_SDCCTL, CM_SDCCTL_BUSY, true);
}

static void init_clkman(void) {
	clkman_update_begin();
	VC4_MMIO(CM_SDCCTL) = CM_PASSWORD | (VC4_MMIO(CM_SDCCTL) & ~CM_SDCCTL_CTRL_MASK);
	clkman_update_end();
}

static bool reset_phy(void) {
	sd_set(SD_PHYC_OFF, 1); /* PHYRST */
	udelay(64);
	sd_set(SD_PHYC_OFF, 0);

	VC4_MMIO(DPHY_DQ_PHY_MISC_CTRL) = 0x7;
	VC4_MMIO(DPHY_DQ_PAD_MISC_CTRL) = 0x0;
	VC4_MMIO(DPHY_BOOT_READ_DQS_GATE_CTRL) = 0x11;

	bool ok = reset_phy_dll();
	VC4_MMIO(APHY_PHY_BIST_CNTRL_SPR) = 0x0;
	return ok;
}

static uint32_t read_mr(uint32_t addr) {
	uint32_t deadline = timer_us() + WAIT_US;
	while ((sd(SD_MR_OFF) & SD_MR_DONE) != SD_MR_DONE) {
		if (timer_us() > deadline) {
			return 0;
		}
	}
	sd_set(SD_MR_OFF, addr & 0xffu);
	uint32_t v;
	deadline = timer_us() + WAIT_US;
	while (((v = sd(SD_MR_OFF)) & SD_MR_DONE) != SD_MR_DONE) {
		if (timer_us() > deadline) {
			return 0;
		}
	}
	return v;
}

static bool write_mr(uint32_t addr, uint32_t data, bool wait) {
	uint32_t deadline = timer_us() + WAIT_US;
	while ((sd(SD_MR_OFF) & SD_MR_DONE) != SD_MR_DONE) {
		if (timer_us() > deadline) {
			return false;
		}
	}
	sd_set(SD_MR_OFF, (addr & 0xffu) | ((data & 0xffu) << 8) | SD_MR_RW);
	if (!wait) {
		return true;
	}
	uint32_t v;
	deadline = timer_us() + WAIT_US;
	while (((v = sd(SD_MR_OFF)) & SD_MR_DONE) != SD_MR_DONE) {
		if (timer_us() > deadline) {
			return false;
		}
	}
	return (v & SD_MR_TIMEOUT) == 0;
}

struct lpddr2_timings {
	uint32_t t_rfsh;
	uint32_t t_rfcab, t_rrd, t_wr, t_wtr;
	uint32_t t_rpab, t_rc, t_xp, t_rasmin, t_rppb, t_rcd;
	uint32_t t_faw, t_rtp, t_xsr;
	uint32_t t_init1, t_init3, t_init5;
	uint32_t rowbits, colbits, banklow;
};

/* Values in DDR clocks at 400 MHz (hardware facts). */
static struct lpddr2_timings timings = {
	.t_rfsh = 3113, /* 7.8 us */
	.t_rfcab = 50, .t_rrd = 2, .t_wr = 7, .t_wtr = 4,
	.t_rpab = 7, .t_rc = 24, .t_xp = 1, .t_rasmin = 15, .t_rppb = 6, .t_rcd = 6,
	.t_faw = 18, .t_rtp = 1, .t_xsr = 54,
	.t_init1 = 40, .t_init3 = 79800, .t_init5 = 3990,
	.rowbits = 2, .colbits = 1, .banklow = 2,
};

static bool reset_with_timing(const struct lpddr2_timings *t) {
	const uint32_t ctrl = 0x4;

	/* controller to standby, then clock off while we reconfigure */
	sd_set(SD_CS_OFF, (sd(SD_CS_OFF) & ~(SD_CS_DEL_KEEP | SD_CS_DPD | SD_CS_RESTRT)) | SD_CS_STBY);
	if (!wait_masked(SD_BASE + SD_CS_OFF, SD_CS_SDUP, false)) {
		return false;
	}

	clkman_update_begin();
	VC4_MMIO(CM_SDCCTL) = CM_PASSWORD | (VC4_MMIO(CM_SDCCTL) & ~(CM_SDCCTL_ENAB | CM_SDCCTL_CTRL_MASK));
	clkman_update_end();

	/* DDR PLL: 19.2 MHz * 0x53 / 4 = 398.4 MHz */
	VC4_MMIO(APHY_DDR_PLL_PWRDWN) = 0;
	VC4_MMIO(APHY_DDR_PLL_GLOBAL_RESET) = 0;
	VC4_MMIO(APHY_DDR_PLL_POST_DIV_RESET) = 0;
	VC4_MMIO(APHY_DDR_PLL_VCO_FREQ_CNTRL0) = (1u << 16) | 0x53u;
	VC4_MMIO(APHY_DDR_PLL_VCO_FREQ_CNTRL1) = 0;
	VC4_MMIO(APHY_DDR_PLL_MDIV_VALUE) = 0;
	VC4_MMIO(APHY_DDR_PLL_GLOBAL_RESET) = 1;
	if (!wait_masked(APHY_DDR_PLL_LOCK_STATUS, 1u << 16, true)) {
		return false;
	}
	VC4_MMIO(APHY_DDR_PLL_POST_DIV_RESET) = 1;

	clkman_update_begin();
	VC4_MMIO(CM_SDCCTL) = CM_PASSWORD | (ctrl << CM_SDCCTL_CTRL_LSB) | (VC4_MMIO(CM_SDCCTL) & ~CM_SDCCTL_CTRL_MASK);
	clkman_update_end();

	sd_set(SD_SA_OFF, (t->t_rfsh << 16) | 0x100u | 0x80u | 0x1u | 0x3214u);
	sd_set(SD_SB_OFF, 0x80u | (t->banklow << 5) | 0x10u | (t->rowbits << 2) | (t->colbits << 0));
	sd_set(SD_SC_OFF, (t->t_rfcab << 24) | (t->t_rrd << 20) | (t->t_wr << 8)
	                      | (t->t_wtr << 4) | (3u << 0));
	sd_set(SD_SD_OFF, (t->t_rpab << 28) | (t->t_rc << 20) | (t->t_xp << 16)
	                      | (t->t_rasmin << 8) | (t->t_rppb << 4) | (t->t_rcd << 0));
	sd_set(SD_SE_OFF, (1u << 28) | (4u << 20) | (t->t_faw << 12)
	                      | (t->t_rtp << 8) | (t->t_xsr << 0));
	sd_set(SD_PT1_OFF, (t->t_init3 << 8) | (t->t_init1 << 0));
	sd_set(SD_PT2_OFF, t->t_init5 << 0);
	sd_set(SD_MRT_OFF, 0x3u << 0);

	if (!reset_phy_dll()) {
		return false;
	}
	if (!wait_masked(APHY_GLBL_ADR_DLL_LOCK_STAT, 0x3u, true)) {
		return false;
	}
	VC4_MMIO(APHY_PHY_BIST_CNTRL_SPR) = 0x0;

	/* controller on */
	sd_set(SD_CS_OFF, (((4u << SD_CS_ASHDN_T_LSB) | SD_CS_STATEN | SD_CS_EN)
	                   & ~(SD_CS_STOP | SD_CS_STBY)) | SD_CS_RESTRT);
	return true;
}

static void calibrate_pvt_early(uint32_t cpuid) {
	/* chips whose VPU version ends in 0x14_ need a weaker DQ slew */
	bool st = ((cpuid >> 4) & 0xfffu) == 0x14u;
	uint32_t dq_slew = st ? 2u : 3u;

	(void)write_mr(0xffu, 0, true); /* the spec says not to use this register */
	(void)write_mr(MR_DEVICE_FEATURE_2, 4, true); /* RL = 6, WL = 3 */

	VC4_MMIO(APHY_ADDR_PAD_DRV_SLEW_CTRL) = 0x333;
	VC4_MMIO(DPHY_DQ_PAD_DRV_SLEW_CTRL) = (dq_slew << 8) | (dq_slew << 4) | 3u;

	VC4_MMIO(APHY_PHY_BIST_CNTRL_SPR) = 0x20; /* BIST_pvt */
	VC4_MMIO(APHY_ADDR_PVT_COMP_CTRL) = 0x1;
	(void)wait_masked(APHY_ADDR_PVT_COMP_STATUS, 0x2u, true);
	VC4_MMIO(DPHY_DQ_PVT_COMP_CTRL) = 0x1;
	(void)wait_masked(DPHY_DQ_PVT_COMP_STATUS, 0x2u, true);
	VC4_MMIO(APHY_PHY_BIST_CNTRL_SPR) = 0x0;

	/* ZQ calibration command to the chip */
	uint32_t old_mrt = sd(SD_MRT_OFF);
	sd_set(SD_MRT_OFF, 20);
	sd_set(SD_MR_OFF, (MR_CALIBRATION & 0xffu) | (0xffu << 8) | SD_MR_RW | SD_MR_HI_Z);
	(void)wait_masked(SD_BASE + SD_MR_OFF, SD_MR_DONE, true);
	sd_set(SD_MRT_OFF, old_mrt);

	(void)write_mr(MR_IO_CONFIG, st ? 3u : 2u, false);
}

static uint32_t lpddr2_density_mb(uint32_t mr8) {
	switch (mr8) {
	case 0x58: return 1024;
	case 0x18: return 512;
	case 0x14: return 256;
	case 0x10: return 128;
	default: return 0;
	}
}

static bool verify_ram(uint32_t mb) {
	static const uint32_t pat[4] = { 0xaaaaaaaau, 0xff00aa00u, 0x99999999u, 0xaaaaaaaau };
	for (uint32_t base = 0; base < mb; base += 64) {
		for (uint32_t i = 0; i < 0x1000; i++) {
			volatile uint32_t *ram = (volatile uint32_t *)((base << 20) | ALIAS_UNCACHED);
			ram[i] = pat[i & 3] ^ (base << 20);
		}
		for (uint32_t i = 0; i < 0x1000; i++) {
			volatile uint32_t *ram = (volatile uint32_t *)((base << 20) | ALIAS_UNCACHED);
			uint32_t want = pat[i & 3] ^ (base << 20);
			if (ram[i] != want) {
				return false;
			}
		}
	}
	return true;
}

bool sdram_init(uint32_t cpuid) {
	/* power the SDRAM LDO and enable the DDR interface */
	VC4_MMIO(PM_SMPS) = CM_PASSWORD | 0x1u;
	VC4_MMIO(A2W_SMPS_LDO1) = CM_PASSWORD | 0x40000u;
	VC4_MMIO(A2W_SMPS_LDO0) = CM_PASSWORD | 0x0u;
	VC4_MMIO(A2W_XOSC_CTRL) |= CM_PASSWORD | A2W_XOSC_CTRL_DDREN;

	/* phase 1: slow clock, controller up, calibrate, size from MR8 */
	switch_to_cprman_clock(CM_SRC_OSC, 1);
	init_clkman();
	if (!reset_phy()) {
		return false;
	}

	sd_set(SD_SA_OFF, 0x006e3395u);
	sd_set(SD_SB_OFF, 0x0f9u);
	sd_set(SD_SC_OFF, 0x6000431u);
	sd_set(SD_SD_OFF, 0x10000011u);
	sd_set(SD_SE_OFF, 0x10106000u);
	sd_set(SD_PT1_OFF, 0x0af002u);
	sd_set(SD_PT2_OFF, 0x8cu);
	sd_set(SD_MRT_OFF, 0x3u);
	sd_set(SD_CS_OFF, 0x200042u);
	if (!wait_masked(SD_BASE + SD_CS_OFF, SD_CS_SDUP, true)) {
		return false;
	}

	(void)write_mr(MR_DEVICE_FEATURE_2, 4, false);
	calibrate_pvt_early(cpuid);

	uint32_t vendor = read_mr(MR_MANUFACTURER_ID);
	uint32_t mr8 = read_mr(MR_METRICS);
	if ((vendor & SD_MR_TIMEOUT) != 0 || (mr8 & SD_MR_TIMEOUT) != 0) {
		return false;
	}
	uint32_t mb = lpddr2_density_mb((mr8 & SD_MR_RDATA_MASK) >> SD_MR_RDATA_LSB);
	if (mb == 0) {
		return false;
	}

	/* phase 2: full speed from the DDR PLL with the real timings */
	if (mb == 1024) {
		timings.colbits = 3;
		timings.rowbits = 3;
		timings.banklow = 3;
	} else if (mb == 512) {
		timings.colbits = 2;
	}

	if (!reset_with_timing(&timings)) {
		return false;
	}
	if (!verify_ram(mb)) {
		return false;
	}

	g_ram_bytes = mb << 20;
	g_arm_mem = g_ram_bytes - VC_MEM;
	return true;
}
