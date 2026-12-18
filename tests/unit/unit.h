/* SPDX-License-Identifier: MIT
 *
 * Unit tests of xfdefrag's pure modules: no disk, no root, no mount.
 * Run with 'make check-unit'.
 */
#ifndef UNIT_H
#define UNIT_H

#include <stdio.h>

#include "../../src/xfdefrag.h"

extern int unit_failed, unit_run;

#define CHECK(cond, ...)                                                    \
	do {                                                                \
		unit_run++;                                                 \
		if (!(cond)) {                                              \
			unit_failed++;                                      \
			fprintf(stderr, "%s:%d: %s: ", __FILE__, __LINE__, #cond); \
			fprintf(stderr, __VA_ARGS__);                       \
			fputc('\n', stderr);                                \
		}                                                           \
	} while (0)

void test_journal_decide(void);
void test_boot_parse(void);
void test_args(void);

/* fake_plat.c: a mounted volume, for plat_volume_of and the like */
void fake_mount(const char *mnt, const char *dev, const char *fstype);

#endif
