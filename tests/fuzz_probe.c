/* SPDX-License-Identifier: MIT
 *
 * libFuzzer harness for untrusted boot-sector and UTF-16/checksum parsing.
 * Build with: make fuzz CC=clang
 */
#include "../src/xfdefrag.h"

#include <stddef.h>
#include <stdint.h>
#include <string.h>

int LLVMFuzzerTestOneInput(const uint8_t *data, size_t size)
{
	if (size >= 512) {
		uint8_t sec[512];
		memcpy(sec, data, 512);
		(void)vol_probe(sec);
	}
	if (size >= 32) {
		size_t n = size > 4096 ? 4096 : size;
		(void)exfat_set_checksum(data, n);
		(void)crc32_update(0, data, n);
	}
	if (size >= 2) {
		uint16_t u16[128];
		char u8[512];
		size_t nu = size / 2;
		if (nu > 128)
			nu = 128;
		memcpy(u16, data, nu * 2);
		utf16_to_utf8(u16, nu, u8, sizeof u8);
		u8[sizeof u8 - 1] = 0;
		utf8_to_utf16(u8, u16, 128);
	}
	return 0;
}
