/* SPDX-License-Identifier: MIT
 *
 * journal_decide is the one place that says what happens to a volume's
 * journals: 'recover' acts on it and 'check' (journal_status) warns from
 * it, so both always agree.  Each case below is a situation a user can
 * reach; the comment says why the answer protects their files.
 */
#include "unit.h"

static const char *name(int a)
{
	static const char *n[] = { "NONE",       "DISCARD",           "UNREADABLE", "STALE",
				   "INCOMPLETE", "INCOMPLETE_CLEAN", "APPLY_HOST", "APPLY_DRIVE" };
	return a >= 0 && a < (int)(sizeof n / sizeof *n) ? n[a] : "?";
}

#define DECIDE(want, want_older, ...)                                              \
	do {                                                                       \
		jfacts_t f = { __VA_ARGS__ };                                      \
		bool older = !(want_older);                                        \
		int got = journal_decide(&f, &older);                              \
		CHECK(got == (want) && older == (want_older), "got %s%s, want %s%s", \
		      name(got), older ? " (older host)" : "", name(want),       \
		      (want_older) ? " (older host)" : "");                        \
	} while (0)

void test_journal_decide(void)
{
	/* no journal anywhere: nothing to do, dirty or not */
	DECIDE(JD_NONE, false, .dirty = true);
	DECIDE(JD_NONE, false, .dirty = false);

	/* A run that never had a copy on the drive (FAT12, root folder full):
	 * its journal here is applied, also once macOS marked the volume
	 * clean, or the half-done step would stay. */
	DECIDE(JD_APPLY_HOST, false, .host = true, .hgen = 3, .dirty = true);
	DECIDE(JD_APPLY_HOST, false, .host = true, .hgen = 3, .dirty = false);

	/* The run kept a copy on the drive, and it is gone: another computer
	 * recovered the run.  Clean: the old journal here is thrown away.
	 * Dirty: the volume was written since by a run only that computer can
	 * recover, and applying this journal would mark its step clean. */
	DECIDE(JD_DISCARD, false, .host = true, .hflags = JH_FLAG_HAD_DISK, .dirty = false);
	DECIDE(JD_STALE, false, .host = true, .hflags = JH_FLAG_HAD_DISK, .dirty = true);

	/* The drive's copy could not be read: it may still be there, so the
	 * journal here is neither refused nor applied ('recover' may work
	 * later), dirty or not. */
	DECIDE(JD_UNREADABLE, false, .host = true, .hflags = JH_FLAG_HAD_DISK,
	       .drive_unreadable = true, .dirty = true);
	DECIDE(JD_UNREADABLE, false, .host = true, .hflags = JH_FLAG_HAD_DISK,
	       .drive_unreadable = true, .dirty = false);
	/* a read error says nothing when the run never kept a copy there */
	DECIDE(JD_APPLY_HOST, false, .host = true, .drive_unreadable = true, .dirty = true);
	DECIDE(JD_NONE, false, .drive_unreadable = true, .dirty = true);

	/* Only the drive's copy (the run was cut off on another computer): it
	 * is applied, so this computer can finish the recovery. */
	DECIDE(JD_APPLY_DRIVE, false, .drive = true, .dgen = 1, .dirty = true);
	DECIDE(JD_APPLY_DRIVE, false, .drive = true, .dgen = 1, .dirty = false);

	/* Only the drive's copy, and the last step did not fit in it: applying
	 * it would leave that step half done.  Dirty: a repair is needed, and
	 * 'check' must say so instead of sending the user to 'recover'.
	 * Clean: whoever marked it clean may have repaired it already; asking
	 * for a repair forever would not help. */
	DECIDE(JD_INCOMPLETE, false, .drive = true, .dflags = JH_FLAG_INCOMPLETE, .dgen = 1,
	       .dirty = true);
	DECIDE(JD_INCOMPLETE_CLEAN, false, .drive = true, .dflags = JH_FLAG_INCOMPLETE, .dgen = 1,
	       .dirty = false);

	/* Both copies of the same run: the one here is used, as it is never
	 * incomplete. */
	DECIDE(JD_APPLY_HOST, false, .host = true, .hgen = 7, .hflags = JH_FLAG_HAD_DISK,
	       .drive = true, .dgen = 7, .dflags = JH_FLAG_INCOMPLETE, .dirty = true);

	/* The drive's copy one generation ahead: the same run, cut off in a
	 * checkpoint; its (empty) copy on the drive is the current one. */
	DECIDE(JD_APPLY_DRIVE, false, .host = true, .hgen = 7, .hflags = JH_FLAG_HAD_DISK,
	       .drive = true, .dgen = 8, .dirty = true);

	/* Any other generation: the journal here is from an older run,
	 * recovered elsewhere; the drive's copy is used (and the user told). */
	DECIDE(JD_APPLY_DRIVE, true, .host = true, .hgen = 7, .drive = true, .dgen = 2,
	       .dirty = true);
	DECIDE(JD_INCOMPLETE, true, .host = true, .hgen = 7, .drive = true, .dgen = 2,
	       .dflags = JH_FLAG_INCOMPLETE, .dirty = true);
	/* generations wrap around like the 32-bit counters they are */
	DECIDE(JD_APPLY_DRIVE, false, .host = true, .hgen = 0xFFFFFFFFu, .drive = true, .dgen = 0,
	       .dirty = true);
}
