/*
 * HATOS open bootcode — SD card reads through the SDHOST controller.
 *
 * Read-only. The card sits on GPIO 48-53 (where the Boot ROM read
 * `bootcode.bin` from). The command sequence is the SD Physical Layer
 * specification's identification and read path; register and field names come
 * from the Broadcom SDHOST header. This code is written from scratch and is
 * untested on hardware.
 *
 * Scope: SD and SDHC, 4-bit bus, single- and multi-block reads. The
 * high-speed (CMD6) switch is not implemented, so the bus stays at the
 * default speed.
 *
 * SPDX-License-Identifier: MIT OR Apache-2.0
 */

#include "vc4.h"

/* SDHOST registers (SDHOST_BASE = 0x7e202000). */
#define SH_CMD (SDHOST_BASE + 0x00)
#define SH_ARG (SDHOST_BASE + 0x04)
#define SH_TOUT (SDHOST_BASE + 0x08)
#define SH_CDIV (SDHOST_BASE + 0x0c)
#define SH_HSTS (SDHOST_BASE + 0x20)
#define SH_VDD (SDHOST_BASE + 0x30)
#define SH_EDM (SDHOST_BASE + 0x34)
#define SH_HCFG (SDHOST_BASE + 0x38)
#define SH_HBCT (SDHOST_BASE + 0x3c)
#define SH_DATA (SDHOST_BASE + 0x40)
#define SH_HBLC (SDHOST_BASE + 0x50)

/* GPIO for the SD pins (48-53). */
#define GP_FSEL4 0x7e200010
#define GP_FSEL5 0x7e200014
#define GP_PUD 0x7e200094
#define GP_PUDCLK1 0x7e20009c

/* SH_CMD flags. */
#define CMD_NEW (1u << 15)
#define CMD_FAIL (1u << 14)
#define CMD_BUSY (1u << 11)
#define CMD_NO_RESP (1u << 10)
#define CMD_LONG_RESP (1u << 9)
#define CMD_READ (1u << 6)
#define CMD_INDEX_MASK 0x3fu

/* SH_HSTS bits. */
#define HSTS_DATA (1u << 0)
#define HSTS_ERRORS 0x000000f8u /* FIFO, CRC7/16, command and response timeouts */

#define EDM_FIFO_MASK 0x1f0u
#define EDM_FIFO_SHIFT 4

#define HCFG_SLOW (1u << 3)
#define HCFG_WIDE_INT (1u << 1)
#define HCFG_WIDE_EXT (1u << 2)

/* ~750 kHz identification clock from a 250 MHz core. */
#define CDIV_IDENT 0x148u

/* SD command indices. */
#define CMD0_GO_IDLE 0
#define CMD2_ALL_SEND_CID 2
#define CMD3_SET_RCA 3
#define CMD7_SELECT 7
#define CMD8_SEND_IF_COND 8
#define CMD9_SEND_CSD 9
#define CMD12_STOP 12
#define CMD16_SET_BLOCKLEN 16
#define CMD18_READ_MULTIPLE 18
#define CMD55_APP 55
#define ACMD6_SET_BUS_WIDTH 6
#define ACMD41_OP_COND 41

#define OCR_READY (1u << 31)
#define OCR_HCS (1u << 30)
#define OCR_3V3 (1u << 21)

struct sd_card g_sd;
uint32_t g_vpu_hz;

static uint32_t resp[4];

/* bits start..start+len-1 of a 128-bit response, bit 0 = resp[0] bit 0. */
static uint32_t rbits(unsigned start, unsigned len) {
	uint32_t value = 0;
	for (unsigned i = 0; i < len; i++) {
		unsigned bit = start + i;
		value |= ((resp[bit / 32] >> (bit % 32)) & 1u) << i;
	}
	return value;
}

static bool cmd_wait(void) {
	for (uint32_t t = 0; t < 100000; t++) {
		if ((VC4_MMIO(SH_CMD) & CMD_NEW) == 0) {
			return true;
		}
		udelay(10);
	}
	return false;
}

static void cmd_send(uint32_t cmd, uint32_t arg) {
	(void)cmd_wait();
	uint32_t sts = VC4_MMIO(SH_HSTS);
	if ((sts & HSTS_ERRORS) != 0) {
		VC4_MMIO(SH_HSTS) = sts;
	}
	VC4_MMIO(SH_ARG) = arg;
	VC4_MMIO(SH_CMD) = cmd | CMD_NEW;
}

static bool cmd_done(void) {
	if (!cmd_wait()) {
		return false;
	}
	resp[0] = VC4_MMIO(SH_CMD + 0x4);
	resp[1] = VC4_MMIO(SH_CMD + 0x8);
	resp[2] = VC4_MMIO(SH_CMD + 0xc);
	resp[3] = VC4_MMIO(SH_CMD + 0x10);
	return (VC4_MMIO(SH_CMD) & CMD_FAIL) == 0;
}

static bool cmd(uint32_t index, uint32_t arg) {
	cmd_send(index & CMD_INDEX_MASK, arg);
	return cmd_done();
}

static void sd_clock_update(void) {
	if (g_sd.khz == 0 || g_vpu_hz == 0) {
		return;
	}
	uint32_t div = (g_vpu_hz + g_sd.khz - 1) / g_sd.khz;
	VC4_MMIO(SH_CDIV) = div < 2 ? 0 : div - 2;
}

static void pins_and_reset(void) {
	/* GPIO 48-53 to ALT0 (SDHOST), pull-ups on. */
	VC4_MMIO(GP_FSEL4) = (VC4_MMIO(GP_FSEL4) & 0x00ffffffu) | 0x24000000u;
	VC4_MMIO(GP_FSEL5) = (VC4_MMIO(GP_FSEL5) & ~0xfffu) | 0x924u;
	VC4_MMIO(GP_PUD) = 2;
	udelay(500);
	VC4_MMIO(GP_PUDCLK1) = 0x003f0000u;
	udelay(500);
	VC4_MMIO(GP_PUD) = 0;
	VC4_MMIO(GP_PUDCLK1) = 0;

	VC4_MMIO(SH_VDD) = 0;
	VC4_MMIO(SH_CMD) = 0;
	VC4_MMIO(SH_ARG) = 0;
	VC4_MMIO(SH_TOUT) = 0xf00000;
	VC4_MMIO(SH_CDIV) = 0;
	VC4_MMIO(SH_HSTS) = 0x7f8;
	VC4_MMIO(SH_HCFG) = 0;
	VC4_MMIO(SH_HBCT) = 0;
	VC4_MMIO(SH_HBLC) = 0;
	uint32_t edm = VC4_MMIO(SH_EDM) & ~(EDM_FIFO_MASK | (EDM_FIFO_MASK << 9));
	VC4_MMIO(SH_EDM) = edm | (4u << EDM_FIFO_SHIFT) | (4u << 9);
	udelay(300);
	VC4_MMIO(SH_VDD) = 1; /* power on */
	udelay(300);
	VC4_MMIO(SH_HCFG) = HCFG_SLOW | HCFG_WIDE_INT;
	VC4_MMIO(SH_CDIV) = CDIV_IDENT;
	udelay(300);
}

static void drain_fifo(void) {
	(void)cmd_wait();
	while ((VC4_MMIO(SH_HSTS) & HSTS_DATA) != 0) {
		(void)VC4_MMIO(SH_DATA);
	}
}

static bool read_run(uint32_t lba, uint32_t n, uint32_t *buf) {
	drain_fifo();
	VC4_MMIO(SH_HBCT) = 512;
	VC4_MMIO(SH_HBLC) = n;
	cmd_send(CMD18_READ_MULTIPLE | CMD_READ, g_sd.high_capacity ? lba : lba << 9);

	uint32_t err = 0;
	uint32_t left = n * 128;
	uint32_t t0 = timer_us();
	while (left != 0) {
		uint32_t cnt = (VC4_MMIO(SH_EDM) & EDM_FIFO_MASK) >> EDM_FIFO_SHIFT;
		if (cnt == 0) {
			err = VC4_MMIO(SH_HSTS) & HSTS_ERRORS;
			if (err != 0) {
				break;
			}
			if (timer_us() - t0 > 100000) {
				err = 0xffffffffu;
				break;
			}
			continue;
		}
		if (cnt > left) {
			cnt = left;
		}
		left -= cnt;
		while (cnt-- != 0) {
			uint32_t word = VC4_MMIO(SH_DATA);
			if (buf != 0) {
				*buf++ = word;
			}
		}
		t0 = timer_us();
	}
	if (err == 0) {
		err = VC4_MMIO(SH_HSTS) & HSTS_ERRORS;
	}
	cmd_send(CMD12_STOP | CMD_BUSY, 0);
	(void)cmd_wait();
	return err == 0;
}

bool sd_read_blocks(uint32_t lba, uint32_t n, uint32_t *buf) {
	if (!g_sd.ready || n == 0 || n > SD_RUN_MAX) {
		return false;
	}
	/* On an error halve the data clock and retry the whole run. */
	for (int attempt = 0; attempt < 4; attempt++) {
		if (read_run(lba, n, buf)) {
			return true;
		}
		if (VC4_MMIO(SH_CDIV) >= CDIV_IDENT) {
			break;
		}
		VC4_MMIO(SH_CDIV) = (VC4_MMIO(SH_CDIV) + 2) * 2 - 2;
	}
	return false;
}

bool sd_read(uint32_t lba, uint32_t *buf) {
	return sd_read_blocks(lba, 1, buf);
}

bool sd_init(void) {
	g_sd.ready = false;
	g_sd.high_capacity = false;
	g_sd.wide = false;
	pins_and_reset();

	cmd_send(CMD0_GO_IDLE | CMD_NO_RESP, 0);
	(void)cmd_wait();

	bool v2 = cmd(CMD8_SEND_IF_COND, 0x1aau) && resp[0] == 0x1aau;
	uint32_t ocr = OCR_3V3 | (v2 ? OCR_HCS : 0);

	uint32_t ocr_value = 0;
	for (int i = 0; i < 10000; i++) {
		(void)cmd(CMD55_APP, 0);
		cmd_send(ACMD41_OP_COND | CMD_NO_RESP, ocr);
		if (!cmd_done()) {
			return false;
		}
		ocr_value = resp[0];
		if ((ocr_value & OCR_READY) != 0) {
			break;
		}
		udelay(100);
	}
	if ((ocr_value & OCR_READY) == 0) {
		return false;
	}
	g_sd.high_capacity = (ocr_value & OCR_HCS) != 0;

	cmd_send(CMD2_ALL_SEND_CID | CMD_LONG_RESP, 0);
	if (!cmd_done()) {
		return false;
	}
	for (int i = 0; i < 5; i++) {
		g_sd.name[i] = (char)rbits(96 - 8 * (unsigned)i, 8);
	}
	g_sd.name[5] = '\0';

	if (!cmd(CMD3_SET_RCA, 0)) {
		return false;
	}
	uint32_t rca = resp[0] >> 16;

	cmd_send(CMD9_SEND_CSD | CMD_LONG_RESP, rca << 16);
	if (!cmd_done()) {
		return false;
	}
	uint32_t csdver = rbits(126, 2);
	if (csdver == 1) {
		/* CSD v2 (SDHC): (C_SIZE + 1) * 512 KiB. */
		g_sd.mb = (rbits(48, 22) + 1) / 2;
		g_sd.khz = 25000;
	} else {
		uint32_t blocks = (rbits(62, 12) + 1) << (rbits(47, 3) + 2);
		g_sd.mb = (blocks >> 11) << rbits(80, 4) >> 9;
		g_sd.khz = 12500;
	}

	(void)cmd(CMD7_SELECT, rca << 16);
	if (csdver != 1) {
		(void)cmd(CMD16_SET_BLOCKLEN, 512);
	}

	/* 4-bit bus; keep 1 bit if the card refuses. */
	if (cmd(CMD55_APP, rca << 16) && cmd(ACMD6_SET_BUS_WIDTH, 2)) {
		VC4_MMIO(SH_HCFG) |= HCFG_WIDE_EXT;
		g_sd.wide = true;
	}

	sd_clock_update();
	g_sd.ready = true;

	/* three dummy reads, as the reference does */
	for (int i = 0; i < 3; i++) {
		(void)sd_read(0, 0);
	}
	return true;
}
