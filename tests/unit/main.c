/* SPDX-License-Identifier: MIT */
#include "unit.h"

int unit_failed, unit_run;

int main(void)
{
	test_journal_decide();
	test_boot_parse();
	test_args();
	printf("%d checks, %d failed\n", unit_run, unit_failed);
	return unit_failed ? 1 : 0;
}
