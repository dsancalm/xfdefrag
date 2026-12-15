/* SPDX-License-Identifier: MIT
 *
 * Non-root C unit tests for core xfdefrag helpers and parsers.
 */
#include "../src/xfdefrag.h"

#include <stdio.h>
#include <stdlib.h>
#include <string.h>

#define CHECK(cond)                                                                                \
	do {                                                                                       \
		if (!(cond)) {                                                                     \
			fprintf(stderr, "FAIL %s:%d: %s\n", __FILE__, __LINE__, #cond);            \
			abort();                                                                   \
		}                                                                                  \
	} while (0)

static void make_fat_boot(uint8_t b[512], uint16_t bps, uint8_t spc, uint16_t rsvd, uint8_t nfats,
			  uint16_t rootent, uint32_t tot, uint32_t fatsz)
{
	memset(b, 0, 512);
	b[0] = 0xEB;
	b[1] = 0x58;
	b[2] = 0x90;
	memcpy(b + 3, "MSDOS5.0", 8);
	wr16(b + 11, bps);
	b[13] = spc;
	wr16(b + 14, rsvd);
	b[16] = nfats;
	wr16(b + 17, rootent);
	if (tot <= 0xFFFF && fatsz <= 0xFFFF && rootent != 0) {
		wr16(b + 19, (uint16_t)tot);
		wr16(b + 22, (uint16_t)fatsz);
	} else {
		wr32(b + 32, tot);
		wr32(b + 36, fatsz);
	}
	b[510] = 0x55;
	b[511] = 0xAA;
}

static void test_endian_and_bits(void)
{
	uint8_t buf[16] = { 0 };
	wr16(buf, 0xBEEFu);
	CHECK(rd16(buf) == 0xBEEFu);
	wr32(buf + 2, 0x12345678u);
	CHECK(rd32(buf + 2) == 0x12345678u);
	wr64(buf + 6, 0x0102030405060708ULL);
	CHECK(rd64(buf + 6) == 0x0102030405060708ULL);

	uint64_t bm[2] = { 0, 0 };
	bit_set(bm, 0);
	bit_set(bm, 63);
	bit_set(bm, 64);
	bit_set(bm, 127);
	CHECK(bit_get(bm, 0));
	CHECK(!bit_get(bm, 1));
	CHECK(bit_get(bm, 63));
	CHECK(bit_get(bm, 64));
	CHECK(bit_get(bm, 127));
	bit_clr(bm, 63);
	bit_clr(bm, 64);
	CHECK(!bit_get(bm, 63));
	CHECK(!bit_get(bm, 64));
}

static void test_crc_and_text(void)
{
	const char *vec = "123456789";
	CHECK(crc32_update(0, vec, 9) == 0xCBF43926u);

	char disp[] = "ab\x1b[31m\x7f\xc2\x9b" "cd";
	sanitize_display(disp);
	CHECK(strcmp(disp, "ab?[31m???cd") == 0);

	char hs[32];
	CHECK(strcmp(human_size(512, hs), "512 B") == 0);
	CHECK(strcmp(human_size(1024, hs), "1.00 KiB") == 0);
	CHECK(strcmp(human_size(10ULL << 20, hs), "10.0 MiB") == 0);

	const char *samples[] = {
		"hello.txt",
		"archivo espa\xc3\xb1ol \xc3\xbc\xc3\xb1.iso",
		"\xe2\x82\xac" "100",
		"emoji \xf0\x9f\x92\xbe.bin",
	};
	for (size_t i = 0; i < sizeof samples / sizeof samples[0]; i++) {
		uint16_t u16[64];
		char back[128];
		size_t nu = utf8_to_utf16(samples[i], u16, 64);
		CHECK(nu > 0);
		size_t nb = utf16_to_utf8(u16, nu, back, sizeof back);
		CHECK(nb == strlen(samples[i]));
		CHECK(strcmp(back, samples[i]) == 0);
	}
	uint16_t bad_u16[8];
	CHECK(utf8_to_utf16("\xff\xfe", bad_u16, 8) == 0);

	/* Lone surrogate in UTF-16 -> U+FFFD */
	uint16_t lone[2] = { 0xD800, 'A' };
	char u8[16];
	utf16_to_utf8(lone, 2, u8, sizeof u8);
	CHECK(strcmp(u8, "\xef\xbf\xbd" "A") == 0);
}

static void test_exfat_checksum_and_sort(void)
{
	uint8_t set[96];
	memset(set, 0, sizeof set);
	set[0] = 0x85;
	set[1] = 2;
	set[32] = 0xC0;
	set[64] = 0xC1;
	set[66] = 'a';
	uint16_t c1 = exfat_set_checksum(set, sizeof set);
	/* bytes 2..3 must be ignored by checksum */
	set[2] = 0xAA;
	set[3] = 0x55;
	CHECK(exfat_set_checksum(set, sizeof set) == c1);

	sortkey_t k[4] = {
		{ 10, 1, 3 },
		{ 20, 5, 1 },
		{ 20, 5, 0 },
		{ 20, 9, 2 },
	};
	sort_keys(k, 4);
	CHECK(k[0].idx == 2 && k[1].idx == 0 && k[2].idx == 1 && k[3].idx == 3);
}

static void test_vol_probe(void)
{
	uint8_t b[512];

	/* exFAT */
	memset(b, 0, sizeof b);
	memcpy(b + 3, "EXFAT   ", 8);
	CHECK(vol_probe(b) == FS_EXFAT);

	/* Zeroed / NTFS */
	memset(b, 0, sizeof b);
	CHECK(vol_probe(b) == FS_UNKNOWN);
	make_fat_boot(b, 512, 8, 1, 2, 0, 100000, 100);
	memcpy(b + 3, "NTFS    ", 8);
	CHECK(vol_probe(b) == FS_UNKNOWN);

	/* FAT12 / FAT16 / FAT32 boundaries (first = 1 + 2*1 + 1 = 4) */
	make_fat_boot(b, 512, 1, 1, 2, 16, 4 + 4084, 1);
	CHECK(vol_probe(b) == FS_FAT12);
	make_fat_boot(b, 512, 1, 1, 2, 16, 4 + 4085, 1);
	CHECK(vol_probe(b) == FS_FAT16);
	make_fat_boot(b, 512, 1, 1, 2, 16, 4 + 65524, 1);
	CHECK(vol_probe(b) == FS_FAT16);
	make_fat_boot(b, 512, 1, 1, 2, 0, 3 + 65525, 1);
	CHECK(vol_probe(b) == FS_FAT32);

	/* Invalid geometry */
	make_fat_boot(b, 513, 1, 1, 2, 16, 1000, 1); /* non-power-of-2 bps */
	CHECK(vol_probe(b) == FS_UNKNOWN);
	make_fat_boot(b, 512, 3, 1, 2, 16, 1000, 1); /* non-power-of-2 spc */
	CHECK(vol_probe(b) == FS_UNKNOWN);
	make_fat_boot(b, 512, 1, 0, 2, 16, 1000, 1); /* rsvd == 0 */
	CHECK(vol_probe(b) == FS_UNKNOWN);
	make_fat_boot(b, 512, 1, 1, 0, 16, 1000, 1); /* nfats == 0 */
	CHECK(vol_probe(b) == FS_UNKNOWN);
	make_fat_boot(b, 512, 1, 100, 2, 16, 50, 1); /* first >= tot */
	CHECK(vol_probe(b) == FS_UNKNOWN);
}

static void test_cli_many_files(void)
{
	/* > 64 -f paths must all be preserved and freed without leaking */
	enum { NFILES = 80 };
	int argc = 3 + 2 * NFILES + 2;
	char **argv = xcalloc((size_t)argc + 1, sizeof *argv);
	char paths[NFILES][32];
	int idx = 0;
	argv[idx++] = "xfdefrag";
	argv[idx++] = "check";
	argv[idx++] = "/dev/null";
	for (int i = 0; i < NFILES; i++) {
		snprintf(paths[i], sizeof paths[i], "/dir/file_%03d.bin", i);
		argv[idx++] = "-f";
		argv[idx++] = paths[i];
	}
	argv[idx++] = "--partition";
	argv[idx++] = "2";
	CHECK(idx == argc);

	opts_t o;
	int r = cli_parse(argc, argv, &o);
	CHECK(r == 0);
	CHECK(strcmp(o.cmd, "check") == 0);
	CHECK(strcmp(o.dev, "/dev/null") == 0);
	CHECK(o.partition == 2);
	CHECK(o.nfiles == NFILES);
	for (int i = 0; i < NFILES; i++)
		CHECK(strcmp(o.files[i], paths[i]) == 0);
	cli_free_opts(&o);
	free(argv);
}

int main(void)
{
	test_endian_and_bits();
	test_crc_and_text();
	test_exfat_checksum_and_sort();
	test_vol_probe();
	test_cli_many_files();
	printf("unit_test: all assertions passed\n");
	return 0;
}
