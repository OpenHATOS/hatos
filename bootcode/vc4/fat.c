/*
 * HATOS open bootcode — read files from the SD card's first FAT partition.
 *
 * FAT16 and FAT32, 8.3 and ASCII long names, case-insensitive, paths with
 * subdirectories. Read-only. Written from Microsoft's FAT specification and
 * the MBR layout; uses sd.c for the sectors. Untested on hardware.
 *
 * SPDX-License-Identifier: MIT OR Apache-2.0
 */

#include "vc4.h"

static uint32_t sec[128]; /* one sector, word aligned */
static uint32_t fat_sec[128];
static uint32_t fat_cached;

static struct {
	bool ok;
	bool fat32;
	uint32_t part;      /* first sector of the partition */
	uint32_t spc;       /* sectors per cluster */
	uint32_t fat;       /* first FAT sector */
	uint32_t root;      /* FAT16: first root directory sector */
	uint32_t root_secs; /* FAT16: root directory sectors */
	uint32_t root_clus; /* FAT32: root directory cluster */
	uint32_t data;      /* first data sector (cluster 2) */
} v;

static uint32_t le16(const uint8_t *p) {
	return p[0] | ((uint32_t)p[1] << 8);
}

static uint32_t le32(const uint8_t *p) {
	return le16(p) | (le16(p + 2) << 16);
}

static char lower(char c) {
	return (c >= 'A' && c <= 'Z') ? (char)(c + 32) : c;
}

static bool name_eq(const char *a, const char *b) {
	while (*a != '\0' && *b != '\0') {
		if (lower(*a++) != lower(*b++)) {
			return false;
		}
	}
	return *a == *b;
}

static uint32_t clus_sec(uint32_t c) {
	return v.data + (c - 2) * v.spc;
}

static uint32_t next_clus(uint32_t c) {
	uint32_t off = c * (v.fat32 ? 4u : 2u);
	uint32_t s = v.fat + off / 512;
	if (s != fat_cached) {
		if (!sd_read(s, fat_sec)) {
			return 0;
		}
		fat_cached = s;
	}
	const uint8_t *b = (const uint8_t *)fat_sec + off % 512;
	uint32_t n = v.fat32 ? (le32(b) & 0x0fffffffu) : le16(b);
	if (n < 2 || n >= (v.fat32 ? 0x0ffffff8u : 0xfff8u)) {
		return 0;
	}
	return n;
}

bool fat_mount(void) {
	v.ok = false;
	fat_cached = 0xffffffffu;
	if (!g_sd.ready && !sd_init()) {
		return false;
	}
	if (!sd_read(0, sec)) {
		return false;
	}
	const uint8_t *b = (const uint8_t *)sec;
	if (b[510] != 0x55 || b[511] != 0xaa) {
		return false;
	}
	const uint8_t *pe = b + 446;
	v.part = le32(pe + 8);
	if (!sd_read(v.part, sec)) {
		return false;
	}
	uint32_t bps = le16(b + 11);
	uint32_t rsv = le16(b + 14);
	uint32_t nfat = b[16];
	uint32_t rootent = le16(b + 17);
	uint32_t fatsz = le16(b + 22) != 0 ? le16(b + 22) : le32(b + 36);
	v.spc = b[13];
	if (bps != 512 || v.spc == 0 || nfat == 0) {
		return false;
	}
	v.fat = v.part + rsv;
	v.root = v.fat + nfat * fatsz;
	v.root_secs = (rootent * 32 + 511) / 512;
	v.data = v.root + v.root_secs;
	v.fat32 = rootent == 0;
	v.root_clus = v.fat32 ? le32(b + 44) : 0;
	v.ok = true;
	return true;
}

typedef bool (*dir_fn)(const char *name, uint32_t clus, uint32_t size, bool dir, void *ctx);

static bool walk_dir(uint32_t dir_clus, dir_fn fn, void *ctx) {
	char lfn[256];
	bool have_lfn = false;
	bool chain = v.fat32 || dir_clus != 0;
	uint32_t clus = dir_clus != 0 ? dir_clus : v.root_clus;
	uint32_t idx = 0;
	for (;;) {
		uint32_t s;
		if (chain) {
			if (idx == v.spc) {
				clus = next_clus(clus);
				if (clus == 0) {
					return false;
				}
				idx = 0;
			}
			s = clus_sec(clus) + idx;
		} else {
			if (idx == v.root_secs) {
				return false;
			}
			s = v.root + idx;
		}
		idx++;
		if (!sd_read(s, sec)) {
			return false;
		}
		for (int e = 0; e < 16; e++) {
			const uint8_t *d = (const uint8_t *)sec + e * 32;
			if (d[0] == 0) {
				return false; /* end of directory */
			}
			if (d[0] == 0xe5) {
				have_lfn = false;
				continue;
			}
			if (d[11] == 0x0f) { /* long-name part */
				uint32_t seq = d[0] & 0x1fu;
				if (seq == 0 || seq > 20) {
					continue;
				}
				if ((d[0] & 0x40) != 0) {
					for (int i = 0; i < 256; i++) {
						lfn[i] = 0;
					}
					have_lfn = true;
				}
				static const uint8_t pos[13] = { 1, 3, 5, 7, 9, 14, 16, 18, 20, 22, 24, 28, 30 };
				for (int i = 0; i < 13; i++) {
					uint32_t ch = le16(d + pos[i]);
					uint32_t at = (seq - 1) * 13 + (uint32_t)i;
					if (at < 255 && ch != 0xffff) {
						lfn[at] = ch < 0x80 ? (char)ch : '?';
					}
				}
				continue;
			}
			if ((d[11] & 0x08) != 0) { /* volume label */
				have_lfn = false;
				continue;
			}
			char shortn[13];
			int n = 0;
			for (int i = 0; i < 8 && d[i] != ' '; i++) {
				shortn[n++] = (char)d[i];
			}
			if (d[8] != ' ') {
				shortn[n++] = '.';
				for (int i = 8; i < 11 && d[i] != ' '; i++) {
					shortn[n++] = (char)d[i];
				}
			}
			shortn[n] = '\0';
			uint32_t c = le16(d + 26) | (v.fat32 ? le16(d + 20) << 16 : 0);
			bool dot = d[0] == '.';
			bool stop = !dot && fn(have_lfn ? lfn : shortn, c, le32(d + 28), (d[11] & 0x10) != 0, ctx);
			have_lfn = false;
			if (stop) {
				return true;
			}
		}
	}
}

static bool print_entry(const char *name, uint32_t clus, uint32_t size, bool dir, void *ctx) {
	(void)clus;
	(void)ctx;
	if (dir) {
		uart_puts("     <dir> ");
		uart_puts(name);
		uart_puts("/\n");
	} else {
		uart_put_u32(size);
		uart_puts(" ");
		uart_puts(name);
		uart_puts("\n");
	}
	return false;
}

bool fat_list(void) {
	if ((!v.ok || !g_sd.ready) && !fat_mount()) {
		return false;
	}
	(void)walk_dir(0, print_entry, 0);
	return true;
}

struct find {
	const char *name;
	uint32_t clus;
	uint32_t size;
	bool found;
	bool dir;
};

static bool find_entry(const char *name, uint32_t clus, uint32_t size, bool dir, void *ctx) {
	struct find *f = ctx;
	if (dir != f->dir || !name_eq(name, f->name)) {
		return false;
	}
	f->clus = clus;
	f->size = size;
	f->found = true;
	return true;
}

static bool lookup(const char *path, struct find *f) {
	uint32_t dir = 0;
	for (;;) {
		char part[64];
		uint32_t n = 0;
		while (path[n] != '\0' && path[n] != '/') {
			if (n == sizeof part - 1) {
				return false;
			}
			part[n] = path[n];
			n++;
		}
		part[n] = '\0';
		struct find g = { part, 0, 0, false, path[n] == '/' };
		(void)walk_dir(dir, find_entry, &g);
		if (!g.found) {
			return false;
		}
		if (!g.dir) {
			f->clus = g.clus;
			f->size = g.size;
			f->found = true;
			return true;
		}
		dir = g.clus;
		path += n + 1;
	}
}

int32_t fat_size(const char *name) {
	if ((!v.ok || !g_sd.ready) && !fat_mount()) {
		return -1;
	}
	struct find f = { name, 0, 0, false, false };
	return lookup(name, &f) ? (int32_t)f.size : -1;
}

int32_t fat_load(const char *name, uint32_t addr, uint32_t max) {
	if ((!v.ok || !g_sd.ready) && !fat_mount()) {
		return -1;
	}
	struct find f = { name, 0, 0, false, false };
	if (!lookup(name, &f)) {
		return -1;
	}
	if (f.size > max) {
		return -1;
	}
	uint8_t *dst = (uint8_t *)addr;
	uint32_t left = f.size;
	uint32_t clus = f.clus;
	bool aligned = ((uintptr_t)dst & 3u) == 0;
	while (left != 0) {
		if (clus < 2 || clus >= 0x0ffffff8u) {
			return -1; /* chain ends early */
		}
		uint32_t per = v.spc * 512;
		uint32_t want = left < per ? left : per;
		uint32_t ns = (want + 511) / 512;
		if (aligned) {
			if (!sd_read_blocks(clus_sec(clus), ns, (uint32_t *)dst)) {
				return -1;
			}
			dst += ns * 512;
		} else {
			for (uint32_t s = 0; s < ns && left != 0; s++) {
				if (!sd_read(clus_sec(clus) + s, sec)) {
					return -1;
				}
				uint32_t n = left < 512 ? left : 512;
				const uint8_t *src = (const uint8_t *)sec;
				for (uint32_t k = 0; k < n; k++) {
					*dst++ = src[k];
				}
				left -= n;
			}
		}
		left = left > ns * 512 ? left - ns * 512 : 0;
		if (left != 0) {
			clus = next_clus(clus);
		}
	}
	return (int32_t)f.size;
}
