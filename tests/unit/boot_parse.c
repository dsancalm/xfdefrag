/* SPDX-License-Identifier: MIT
 *
 * boot_parse reads where everything is from the boot sector alone.  The
 * loaders build on it, and so does 'recover', which cannot trust anything
 * past the boot sector after a cut: a wrong offset there writes the wrong
 * sectors, and a missed dirty mark throws a journal away.
 */
#include <string.h>

#include "unit.h"

static uint8_t b[4096];

static void fat_common(uint16_t bps, uint8_t spc, uint16_t rsvd, uint8_t nf, uint16_t rootent)
{
	memset(b, 0, sizeof b);
	b[0] = 0xEB;
	b[510] = 0x55;
	b[511] = 0xAA;
	wr16(b + 11, bps);
	b[13] = spc;
	wr16(b + 14, rsvd);
	b[16] = nf;
	wr16(b + 17, rootent);
}

/* 32 MiB FAT16: 4 sectors per cluster, 2 FATs of 64 sectors, 512 root entries */
static void fat16(void)
{
	fat_common(512, 4, 1, 2, 512);
	wr32(b + 32, 65536);
	wr16(b + 22, 64);
}

void test_boot_parse(void)
{
	boot_t g;

	fat16();
	boot_parse(b, &g);
	CHECK(g.fs == FS_FAT16, "fs %d", g.fs);
	/* reserved sector, two FATs, then the fixed root folder, then cluster 2 */
	CHECK(g.fat_start == 512 && g.fat_bytes == 64 * 512, "fat %llu+%llu",
	      (unsigned long long)g.fat_start, (unsigned long long)g.fat_bytes);
	CHECK(g.root_off == 512 + 2 * 64 * 512 && g.root_len == 512 * 32, "root %llu+%llu",
	      (unsigned long long)g.root_off, (unsigned long long)g.root_len);
	CHECK(g.heap == (1 + 128 + 32) * 512ull && g.cs == 2048, "heap %llu cs %u",
	      (unsigned long long)g.heap, g.cs);
	CHECK(g.ncl == (65536 - 161) / 4 && g.vol_bytes == 65536ull * 512, "ncl %u", g.ncl);
	CHECK(!g.marked_dirty && !g.dirty_unknown && g.serial == 0, "no extended boot record");

	/* the state byte Linux sets while mounted counts as dirty: a journal
	 * is never thrown away on a volume someone is using */
	b[38] = 0x29;
	wr32(b + 39, 0x1234ABCD);
	b[37] = BOOT_STATE_DIRTY;
	boot_parse(b, &g);
	CHECK(g.marked_dirty && g.serial == 0x1234ABCD, "dirty %d serial %x", g.marked_dirty,
	      g.serial);

	/* FAT12 without a state byte cannot say: recover keeps the journal */
	fat_common(512, 1, 1, 2, 224);
	wr16(b + 19, 4096);
	wr16(b + 22, 12);
	boot_parse(b, &g);
	CHECK(g.fs == FS_FAT12 && g.dirty_unknown && !g.marked_dirty, "fs %d unknown %d", g.fs,
	      g.dirty_unknown);

	/* FAT32 with mirroring off: only the active copy is read and marked,
	 * and the root folder is a cluster chain, not a fixed area */
	fat_common(512, 1, 32, 2, 0);
	wr32(b + 32, 200000);
	wr32(b + 36, 1024);
	wr16(b + 40, 0x81);
	wr32(b + 44, 2);
	b[66] = 0x29;
	wr32(b + 67, 77);
	boot_parse(b, &g);
	CHECK(g.fs == FS_FAT32 && g.one_fat && g.active == 1 && g.nfats == 2, "fs %d one %d act %u",
	      g.fs, g.one_fat, g.active);
	CHECK(g.root_cl == 2 && g.root_len == 0 && g.serial == 77, "root %u serial %u", g.root_cl,
	      g.serial);
	CHECK(g.heap == (32 + 2048) * 512ull && g.ncl == 200000 - 2080, "heap %llu ncl %u",
	      (unsigned long long)g.heap, g.ncl);

	/* exFAT: sizes are powers of two given as shifts */
	memset(b, 0, sizeof b);
	memcpy(b + 3, "EXFAT   ", 8);
	wr64(b + 72, 9000);
	wr32(b + 80, 128);
	wr32(b + 84, 64);
	wr32(b + 88, 256);
	wr32(b + 92, 1000);
	wr32(b + 96, 4);
	wr32(b + 100, 0xCAFE);
	wr16(b + 106, EXFAT_VOLFLAG_DIRTY);
	b[108] = 9;
	b[109] = 3;
	boot_parse(b, &g);
	CHECK(g.fs == FS_EXFAT && g.ss == 512 && g.cs == 4096 && g.nfats == 1, "fs %d ss %u cs %u",
	      g.fs, g.ss, g.cs);
	CHECK(g.fat_start == 128 * 512 && g.heap == 256 * 512 && g.root_cl == 4 &&
		      g.vol_bytes == 9000ull * 512,
	      "geometry");
	CHECK(g.marked_dirty && g.serial == 0xCAFE, "dirty %d", g.marked_dirty);
	/* a sector size past 4 KiB is not a boot sector to trust */
	b[108] = 13;
	boot_parse(b, &g);
	CHECK(g.fs == FS_UNKNOWN, "fs %d", g.fs);

	/* FAT[1]'s clean-shutdown bit: only FAT16 and FAT32 have one */
	CHECK(fat1_dirty(FS_FAT16, 0xFFFF & ~FAT16_CLEAN_BIT) && !fat1_dirty(FS_FAT16, 0xFFFF),
	      "FAT16");
	CHECK(fat1_dirty(FS_FAT32, 0x0FFFFFFF & ~FAT32_CLEAN_BIT) &&
		      !fat1_dirty(FS_FAT32, 0x0FFFFFFF),
	      "FAT32");
	CHECK(!fat1_dirty(FS_FAT12, 0) && !fat1_dirty(FS_EXFAT, 0), "FAT12/exFAT");
}
