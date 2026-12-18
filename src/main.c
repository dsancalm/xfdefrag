/* SPDX-License-Identifier: MIT
 *
 * xfdefrag - defragment exFAT and FAT12/16/32 volumes on macOS and Linux.
 */
#include "xfdefrag.h"

#include <errno.h>
#include <fcntl.h>
#include <getopt.h>
#include <limits.h>
#include <sys/stat.h>
#include <signal.h>
#include <stdlib.h>
#include <string.h>
#include <unistd.h>

typedef struct opts {
	const char *cmd;
	const char *dev;
	const char *src;      /* copy */
	const char *dst;      /* copy: path on the volume */
	const char **files;
	int nfiles;
	bool dry_run, yes, consolidate, keep_chains, no_verify, no_remount, force, map,
	     no_map, all, overwrite;
	int partition;
	const char *jdir;
} opts_t;

static void usage(FILE *f)
{
	fprintf(f,
"XFDefrag %s - defragment FAT and exFAT drives, partitions and images\n"
"\n"
"Usage:\n"
"  xfdefrag                           interactive: pick a drive and defragment\n"
"  xfdefrag list                      list FAT/exFAT volumes\n"
"  xfdefrag check   DEVICE [-f PATH]  report fragmentation (read-only)\n"
"  xfdefrag map     DEVICE            show a map of the volume\n"
"  xfdefrag defrag  DEVICE [-f PATH]  defragment (everything, or only PATH)\n"
"  xfdefrag copy    FILE DEST         copy a file onto the volume in one piece\n"
"  xfdefrag recover DEVICE            repair after an interrupted run\n"
"  xfdefrag FILE... or DEVICE         the same as 'xfdefrag defrag ...'\n"
"\n"
"DEVICE is a partition (macOS: /dev/disk4s1 or disk4s1, Linux: /dev/sdb1,\n"
"/dev/mmcblk0p1), a whole disk with one FAT/exFAT partition, or an image file.\n"
"Use 'diskutil list' (macOS) or 'lsblk' (Linux) to find it.\n"
"\n"
"Files and folders can also be given as they appear on the mounted drive\n"
"(macOS: /Volumes/MYDRIVE, Linux: /media/USER/MYDRIVE); the drive is then found\n"
"automatically (you can drag them in from Finder or the file manager):\n"
"  xfdefrag defrag /Volumes/MYDRIVE/disk.img\n"
"  xfdefrag defrag -f /Volumes/MYDRIVE/a.img -f /Volumes/MYDRIVE/b.img\n"
"  xfdefrag copy image.iso /Volumes/MYDRIVE/   (DEST may also be DEVICE:/PATH)\n"
"Paths inside the volume work too:\n"
"  xfdefrag defrag disk4s1 -f \"/Disk Images/a.img\"\n"
"\n"
"Options:\n"
"  -f, --file PATH     this file or folder (repeatable); other files in the way\n"
"                      may be moved (fragmented ones are defragmented too)\n"
"  -n, --dry-run       show what would be done; change nothing\n"
"  -y, --yes           do not ask for confirmation\n"
"  -c, --consolidate   also pack files together so free space is in one piece;\n"
"                      moves files across the whole volume, also with -f\n"
"  -v, --verbose       more detail (-vv for even more)\n"
"  -q, --quiet         only errors and warnings\n"
"      --map           with check: also draw the cluster map\n"
"      --no-map        no live map while defragmenting\n"
"      --keep-chains   exFAT: don't set the contiguous flag (NoFatChain)\n"
"      --no-verify     don't read copied data back to verify it\n"
"      --no-remount    leave the volume unmounted afterwards\n"
"      --partition N   use partition N of a partitioned disk or image\n"
"      --force         work on a volume marked dirty (it stays dirty: repair it!)\n"
"      --overwrite     copy: replace an existing file\n"
"      --all           list: also show internal (non-removable) volumes\n"
"      --journal-dir D where to keep the crash-recovery journal (~/.xfdefrag)\n"
"      --json          output for programs: JSON Lines on stdout (docs/json.md);\n"
"                      the line \"stop\" on stdin stops like Ctrl-C\n"
"      --fd N          use open file descriptor N for DEVICE instead of opening it\n"
"  -h, --help, -V, --version\n"
"\n"
"Make a backup first. XFDefrag never leaves a file half-moved, but drives fail.\n",
		XFDEFRAG_VERSION);
}

/* ------------------------------------------------------------------ */
/* signals                                                            */
/* ------------------------------------------------------------------ */

/* What an abort says when the volume is not mid-change: [g_changed] */
static char abort_msg[2][192];

static void on_signal(int sig)
{
	(void)sig;
	static const char m1[] = "\n" STOPPING_MSG "\n";
	g_stop++;
	g_signalled = 1;
	if (g_stop == 1 && !g_ui_live) { /* the live map shows it in its status line */
		ssize_t r = write(STDERR_FILENO, m1, sizeof m1 - 1);
		(void)r;
	} else if (g_stop >= 3) {
		ssize_t r = write(STDERR_FILENO, "\033[?25h", 6);
		if (g_writing) {
			r = write(STDERR_FILENO, g_abort_msg, strlen(g_abort_msg));
			(void)r;
			_exit(EXIT_RECOVER);
		}
		const char *m = abort_msg[g_changed != 0];
		r = write(STDERR_FILENO, m, strlen(m));
		(void)r;
		_exit(EXIT_STOPPED);
	}
}

/* Called before the volume is opened (a Ctrl-C while it is unmounted or at
 * the macOS password dialog then stops instead of killing xfdefrag), and
 * again once it is open, to know whether it was unmounted. */
static void install_signals(bool unmounted, const char *dev)
{
	const char *um = unmounted
				 ? "The drive was left unmounted; mount it again or reconnect it.\n"
				 : "";
	snprintf(abort_msg[0], sizeof abort_msg[0], "\nAborted; nothing was changed.\n%s", um);
	snprintf(abort_msg[1], sizeof abort_msg[1],
		 "\nAborted after changing the volume; nothing is left half-moved.\n%s", um);
	snprintf(g_abort_msg, sizeof g_abort_msg,
		 "\nAborted. Your files are intact. To tidy up the unfinished step, run:\n"
		 "    xfdefrag recover %s\n"
		 "(XFDefrag also does this by itself the next time it is used on this drive.)\n",
		 dev);
	struct sigaction sa;
	memset(&sa, 0, sizeof sa);
	sa.sa_handler = on_signal;
	sigemptyset(&sa.sa_mask);
	sigaction(SIGINT, &sa, NULL);
	sigaction(SIGTERM, &sa, NULL);
	sigaction(SIGHUP, &sa, NULL);
}

/* ------------------------------------------------------------------ */
/* helpers                                                            */
/* ------------------------------------------------------------------ */

/* Finishes an interrupted run on this volume, if there is one (journal_recover).
 * On macOS a volume that such a run left unmounted is mounted again at the end
 * of this command (with --fd, mounting is the caller's business). */
static int repair(const opts_t *o, disk_t *d, bool ask)
{
	g_writing = 1; /* until it has finished: an abort leaves it for 'recover' */
	int r = journal_recover(d, o->jdir, ask);
	if (r >= 0)
		g_writing = 0;
	if (r == JR_DONE)
		g_changed = 1;
	if (r == JR_DONE && d->bsd[0] && !d->mountpoint[0] && !d->we_unmounted && g_fd < 0) {
		d->we_unmounted = true;
		d->nwas_mounted = 1;
		snprintf(d->was_mounted[0], sizeof d->was_mounted[0], "%s", d->bsd);
	}
	return r;
}

/* Mounts again what this command unmounted, except a volume that needs
 * 'recover' or failed its re-check after writing (bad): mounting it could
 * let the OS check or write it first.  How to repair a bad one was said
 * with its error. */
static void remount_unless_recover(const opts_t *o, disk_t *d, bool recover, bool bad)
{
	if ((recover || bad) && d->we_unmounted) {
		const char *until = recover ? "'xfdefrag recover' repairs it" : "it is repaired (see above)";
		if (g_json) { /* the GUI says why the drive is gone */
			errcode("left_unmounted");
			warnmsg("the volume was left unmounted until %s\n", until);
		} else {
			msg("The volume was left unmounted until %s.\n", until);
		}
	} else if (!o->no_remount)
		disk_remount(d);
}

static int open_volume(const opts_t *o, disk_t *d, int mode, bool unmount)
{
	if (disk_open(d, o->dev, mode, unmount) < 0)
		return -1;
	if (disk_select_partition(d, o->partition) < 0) {
		disk_close(d);
		disk_remount(d); /* if it was unmounted for us, mount it again */
		return -1;
	}
	return 0;
}

/* open_volume failed after a signal (Ctrl-C, SIGTERM): a terminal's Ctrl-C
 * reaches the whole process group, so it kills the unmount helper and
 * authopen, and can cut 'hdiutil info' short; the failure is reported as the
 * stop.  A SIGTERM to xfdefrag alone kills no helper, so the failure may be
 * real, but it is still reported as the stop.  "stop" with --json kills
 * nothing: the open failed for a real reason. */
static int stopped_at_open(void)
{
	msg(NOTHING_MORE_CHANGED("Stopped"));
	return EXIT_STOPPED;
}

/* A command that may write (defrag, copy, recover): the device it opened,
 * and how the command ends.  rc is its exit code; recover and bad keep the
 * volume unmounted (remount_unless_recover). */
typedef struct {
	disk_t d;
	int rc;
	bool recover, bad;
} session_t;

/* Releases the device, then mounts the volume again unless it needs
 * 'recover' or fsck.  s->rc. */
static int session_close(session_t *s, const opts_t *o)
{
	disk_close(&s->d); /* release the device before asking the OS to mount it */
	remount_unless_recover(o, &s->d, s->recover || s->rc == EXIT_RECOVER, s->bad);
	return s->rc;
}

/* Opens the device, read-write if write (unmounted either way), and with
 * fix finishes an interrupted run on it first (repair).  false: the command
 * ends now with s->rc, the device closed already. */
static bool session_open(session_t *s, const opts_t *o, bool write, bool fix)
{
	s->rc = EXIT_ERR;
	s->recover = s->bad = false;
	install_signals(false, o->dev);
	if (open_volume(o, &s->d, write ? DISK_RW : DISK_RO, true) < 0) {
		s->rc = g_signalled ? stopped_at_open() : EXIT_ERR;
		return false;
	}
	s->d.dry_run = !write;
	install_signals(s->d.we_unmounted, o->dev); /* a stop from here on still mounts the volume again */
	if (!fix)
		return true;
	int rr = repair(o, &s->d, !o->yes);
	if (rr >= 0)
		return true;
	if (rr == JR_NEEDS_FSCK) {
		s->bad = true; /* 'recover' cannot do it: rc stays EXIT_ERR */
	} else {
		s->recover = true;
		s->rc = rr == JR_UNCONFIRMED ? EXIT_USAGE : EXIT_RECOVER;
	}
	session_close(s, o);
	return false;
}

/* An engine result (MV_*) that ends the run early: MV_FATAL needs
 * 'recover', MV_UNRECOVERABLE needs fsck; otherwise rc stays EXIT_ERR. */
static void session_failed(session_t *s, int mv)
{
	if (mv == MV_FATAL)
		s->rc = EXIT_RECOVER;
	else if (mv == MV_UNRECOVERABLE)
		s->bad = true;
}

/* Mark the given paths and everything below them.  Children lists are
 * built once, so this is linear in the number of nodes (it used to scan
 * every node for every folder: quadratic on large volumes), and the walk
 * uses an explicit stack instead of recursion.  A path that is not there
 * is reported, or with missing, only stored in *missing for the caller. */
static int select_files(vol_t *v, const opts_t *o, const char **missing)
{
	uint32_t nn = v->nnodes;
	uint32_t *first = xmalloc(((size_t)nn + 1) * sizeof *first);
	uint32_t *next = xmalloc(((size_t)nn + 1) * sizeof *next);
	uint32_t *stack = xmalloc(((size_t)nn + 1) * sizeof *stack);
	for (uint32_t i = 0; i < nn; i++)
		first[i] = OWNER_NONE;
	for (uint32_t i = nn; i-- > 1;) { /* keep children in index order */
		uint32_t p = v->nodes[i].parent;
		if (p == i || p >= nn)
			continue;
		next[i] = first[p];
		first[p] = i;
	}
	int rc = 0;
	for (int k = 0; k < o->nfiles && rc == 0; k++) {
		uint32_t ni;
		if (vol_find_path(v, o->files[k], &ni) < 0) {
			if (missing) {
				*missing = o->files[k];
			} else {
				errcode("no_such_file");
				errmsg("%s: no such file or folder on the volume\n", o->files[k]);
			}
			rc = -1;
			break;
		}
		uint32_t sp = 0;
		stack[sp++] = ni;
		while (sp) {
			uint32_t x = stack[--sp];
			if (v->nodes[x].flags & NF_SELECTED)
				continue; /* already done (overlapping -f paths) */
			v->nodes[x].flags |= NF_SELECTED;
			if (v->nodes[x].type != N_DIR && v->nodes[x].type != N_ROOT)
				continue;
			for (uint32_t c = first[x]; c != OWNER_NONE; c = next[c])
				if (!(v->nodes[c].flags & NF_SELECTED))
					stack[sp++] = c;
		}
	}
	free(first);
	free(next);
	free(stack);
	return rc;
}

static void report_selected(vol_t *v)
{
	char a[32];
	if (g_json) {
		uint32_t items = 0, listed = 0;
		for (uint32_t i = 1; i < v->nnodes; i++)
			if ((v->nodes[i].flags & NF_SELECTED) &&
			    (v->nodes[i].type == N_FILE || v->nodes[i].type == N_DIR))
				items++;
		json_begin("selection");
		json_u64("items", items);
		json_u64("listed", items < JSON_MAX_FILES ? items : JSON_MAX_FILES);
		json_end();
		for (uint32_t i = 1; i < v->nnodes && listed < JSON_MAX_FILES; i++)
			if ((v->nodes[i].flags & NF_SELECTED) &&
			    (v->nodes[i].type == N_FILE || v->nodes[i].type == N_DIR)) {
				json_file(v, i);
				listed++;
			}
	}
	msg("\n  Pieces  Size        Path\n");
	for (uint32_t i = 1; i < v->nnodes; i++) {
		node_t *n = &v->nodes[i];
		if (!(n->flags & NF_SELECTED) || (n->type != N_FILE && n->type != N_DIR))
			continue;
		char *p = node_path(v, i);
		const char *note = "";
		if (n->next > 1 && !(n->flags & NF_MOVABLE))
			note = "  (folder; left in place)";
		else if (node_needs_flag(v, n))
			note = "  (contiguous, not flagged)";
		msg("  %6u  %-10s  %s%s%s\n", n->next, human_size(n->size, a), p,
		    n->type == N_DIR ? "/" : "", note);
		if (g_verbose && n->next > 1) {
			for (uint32_t k = 0; k < n->next; k++)
				msg("            clusters %u-%u (%u)\n", n->ext[k].pstart,
				    n->ext[k].pstart + n->ext[k].len - 1, n->ext[k].len);
		}
		free(p);
	}
}

/* true when it warned that 'recover' is due.  Asked of recover itself
 * (journal_status), so that both always agree: this computer's journal, or
 * the copy on the volume (a run cut short on another computer), on a volume
 * still marked dirty (or that cannot tell) or marked clean since
 * (interrupted_clean: macOS does that when it mounts the drive again and
 * the drive is unmounted).  One that recover refuses asks for a repair. */
static bool journal_hint(vol_t *v, const opts_t *o)
{
	jstatus_t st;
	journal_status(v->d, o->jdir, &st);
	switch (st.act) {
	case JD_STALE:
		errcode("inconsistent");
		warnmsg("the journal on this computer is from a run that was recovered elsewhere,\n"
			"         and the volume was changed since: 'xfdefrag recover' cannot apply it.\n"
			"         Run it on the computer that last ran XFDefrag on this volume, or\n"
			"         repair the volume (" REPAIR_HINT ").\n");
		return false;
	case JD_INCOMPLETE:
		errcode("journal");
		warnmsg("the journal kept on the drive is incomplete (the interrupted step was too\n"
			"         large for it) and the one on the computer that ran it is not here:\n"
			"         'xfdefrag recover' cannot apply it. Run XFDefrag on that computer, or\n"
			"         repair the volume (" REPAIR_HINT ").\n");
		return false;
	case JD_APPLY_HOST:
	case JD_APPLY_DRIVE:
		break;
	default:
		return false;
	}
	if (st.dirty) {
		errcode("interrupted_run");
		warnmsg("an interrupted XFDefrag run was recorded for this volume.\n"
			"         Your files are intact; run 'xfdefrag recover %s' to tidy up.\n",
			o->dev);
	} else {
		errcode("interrupted_clean");
		warnmsg("an XFDefrag run on this volume was interrupted, and the volume has been\n"
			"         marked clean since (the system checked or mounted it). Run\n"
			"         'xfdefrag recover %s' to finish tidying up.\n",
			o->dev);
	}
	return true;
}

/* The volume could not be read (open_fs said why).  A step torn by an
 * interrupted run can do that, and recover rolls it back: then say so as
 * journal_hint would (the app goes to its repair screen on these codes). */
static void journal_hint_unreadable(disk_t *d, const opts_t *o)
{
	jstatus_t st;
	journal_status(d, o->jdir, &st);
	if (st.act != JD_APPLY_HOST && st.act != JD_APPLY_DRIVE)
		return;
	errcode(st.dirty ? "interrupted_run" : "interrupted_clean");
	warnmsg("an interrupted XFDefrag run was recorded for this volume, which may be\n"
		"         why it cannot be read. Run 'xfdefrag recover %s' first.\n",
		o->dev);
}

/* ------------------------------------------------------------------ */
/* commands                                                           */
/* ------------------------------------------------------------------ */

/* vol_open, and on exFAT the up-case table checked as well, before anything
 * is written: every command that reads names or writes the volume gets the
 * same answer about a damaged table ('recover' never needs it) */
static int open_fs(vol_t *v, disk_t *d, bool force)
{
	if (vol_open(v, d, force) < 0)
		return -1;
	if (v->fs == FS_EXFAT && exfat_load_upcase(v) < 0) {
		vol_close(v);
		return -1;
	}
	return 0;
}

/* A dry run opens a dirty volume to tell first whether 'recover' is due,
 * then refuses it unmounted without --force (mounted, "dirty" is normal). */
static int open_dry(vol_t *v, disk_t *d, const opts_t *o)
{
	if (open_fs(v, d, true) < 0) {
		journal_hint_unreadable(d, o);
		return -1;
	}
	bool pending = journal_hint(v, o);
	if (v->was_dirty && !o->force && !d->mountpoint[0]) {
		errcode("dirty");
		if (pending)
			errmsg("the volume is marked dirty; run 'xfdefrag recover %s' first\n", o->dev);
		else
			errmsg(DIRTY_REFUSED);
		vol_close(v);
		return -1;
	}
	return 0;
}

static int cmd_check(const opts_t *o, bool map_only)
{
	disk_t d;
	if (open_volume(o, &d, DISK_RO, false) < 0)
		return EXIT_ERR;
	if (d.mountpoint[0])
		msg("Note: %s is mounted at %s; reading it live (results may lag slightly).\n",
		    o->dev, d.mountpoint);
	vol_t v;
	if (open_fs(&v, &d, true) < 0) {
		journal_hint_unreadable(&d, o);
		disk_close(&d);
		return EXIT_ERR;
	}
	bool pending = journal_hint(&v, o);
	if (v.was_dirty && !d.mountpoint[0]) { /* mounted, "dirty" is normal */
		errcode("dirty");
		if (pending)
			warnmsg("the volume is marked dirty; run 'xfdefrag recover %s' before "
				"defragmenting\n", o->dev);
		else
			warnmsg("the volume is marked dirty (not cleanly unmounted); repair it "
				"before defragmenting\n");
	}
	report_volume(&v);
	if (!map_only) {
		if (o->nfiles) {
			if (select_files(&v, o, NULL) < 0) {
				vol_close(&v);
				disk_close(&d);
				return EXIT_ERR;
			}
			report_selected(&v);
		} else {
			report_fragmentation(&v, g_verbose > 0, 25);
		}
		/* --json: the folders, to choose where 'copy' puts a file */
		for (uint32_t i = 1; g_json && i < v.nnodes; i++) {
			if (v.nodes[i].type != N_DIR)
				continue;
			char *p = node_path(&v, i);
			json_begin("folder");
			json_str("path", p);
			json_end();
			free(p);
		}
	}
	if (o->map || map_only)
		map_print(&v, stdout, 0, map_only ? 24 : 16);
	vol_close(&v);
	disk_close(&d);
	return EXIT_OK;
}

static uint32_t count_work(vol_t *v, const opts_t *o, uint32_t *flags)
{
	uint32_t frag = 0;
	*flags = 0;
	for (uint32_t i = 1; i < v->nnodes; i++) {
		node_t *n = &v->nodes[i];
		if (o->nfiles && !(n->flags & NF_SELECTED))
			continue;
		if (!(n->flags & NF_MOVABLE))
			continue;
		if (n->next > 1)
			frag++;
		else if (!o->keep_chains && node_needs_flag(v, n))
			(*flags)++;
	}
	return frag;
}

static void recheck_event(bool consistent, uint32_t fragmented)
{
	if (!g_json)
		return;
	json_begin("recheck");
	json_bool("consistent", consistent);
	json_u64("fragmented", fragmented);
	json_end();
}

static void result_event(bool dry_run, bool stopped, const dfstats_t *st, double el)
{
	if (!g_json)
		return;
	json_begin("result");
	json_bool("dry_run", dry_run);
	json_bool("stopped", stopped);
	json_u64("defragmented", st->files_fixed);
	json_u64("failed", st->files_failed);
	json_u64("bytes_copied", st->bytes_copied);
	json_u64("steps", st->moves);
	json_u64("packed", st->files_packed);
	json_u64("marked_contiguous", st->flags_set);
	json_num("elapsed", el);
	json_end();
}

static int cmd_defrag(const opts_t *o)
{
	session_t s;
	bool write = !o->dry_run;
	if (!session_open(&s, o, write, write))
		return s.rc;

	/* a dry run reads the volume while mounted, where "dirty" is normal */
	bool live = !write && s.d.mountpoint[0];
	if (live)
		msg("Note: %s is mounted at %s; reading it live for the dry run.\n", o->dev,
		    s.d.mountpoint);
	vol_t v;
	if ((write ? open_fs(&v, &s.d, o->force) : open_dry(&v, &s.d, o)) < 0)
		goto out_disk;
	v.verify = !o->no_verify;
	v.keep_chains = o->keep_chains;
	report_volume(&v);
	if (o->nfiles) {
		if (select_files(&v, o, NULL) < 0)
			goto out_vol;
		report_selected(&v);
	} else {
		report_fragmentation(&v, g_verbose > 0, 15);
	}

	uint32_t flags, frag = count_work(&v, o, &flags);
	uint32_t nruns = free_runs(&v, NULL, NULL);
	/* defragmenting frees the old pieces, so with -c there is then free
	 * space to pack even if it is in one piece now */
	bool pack = o->consolidate && (nruns > 1 || frag);
	if (g_json) {
		json_begin("plan");
		json_u64("defragment", frag);
		json_u64("mark_contiguous", flags);
		json_bool("consolidate", pack);
		json_bool("nothing_to_do", !frag && !flags && !pack);
		json_bool("dry_run", o->dry_run);
		json_end();
	}
	if (!frag && !flags && !pack) {
		msg("\nNothing to do.\n");
		s.rc = EXIT_OK;
		goto out_vol;
	}
	msg("\nPlan: ");
	if (frag)
		msg("defragment %u item%s", frag, frag == 1 ? "" : "s");
	if (flags)
		msg("%smark %u contiguous file%s as contiguous", frag ? "; " : "", flags,
		    flags == 1 ? "" : "s");
	if (pack)
		msg("%sconsolidate free space", frag || flags ? "; " : "");
	msg(".\n");

	if (write && !o->yes && !g_stop) {
		if (!isatty(STDIN_FILENO)) {
			errcode("usage");
			errmsg("not running interactively; add --yes to confirm\n");
			s.rc = EXIT_USAGE;
			goto out_vol;
		}
		fprintf(stderr, "\nThis will modify %s. Make sure you have a backup.\n", o->dev);
		if (!ask_yes_no("Defragment now?", false) && !g_stop) { /* Ctrl-C there stops */
			msg(NOTHING_MORE_CHANGED("Cancelled"));
			s.rc = EXIT_OK;
			goto out_vol;
		}
	}

	if (write && g_stop) { /* before the volume is touched, or at the question */
		msg(NOTHING_MORE_CHANGED("Stopped"));
		dfstats_t none;
		memset(&none, 0, sizeof none);
		result_event(false, true, &none, 0);
		s.rc = EXIT_STOPPED;
		goto out_vol;
	}
	journal_t j;
	if (write) {
		/* a copy of the journal on the volume itself, placed so that the
		 * largest file to defragment still fits in one free run (when no
		 * free run is that large, the largest one is left untouched) */
		uint32_t keep = 0;
		for (uint32_t i = 1; i < v.nnodes; i++) {
			const node_t *n = &v.nodes[i];
			if ((n->flags & NF_MOVABLE) && n->next > 1 && n->nclusters > keep &&
			    (!o->nfiles || (n->flags & NF_SELECTED)))
				keep = n->nclusters;
		}
		int jr = journal_start(&v, &j, o->jdir, true, keep);
		if (jr != MV_OK) {
			session_failed(&s, jr);
			goto out_vol;
		}
	}
	dfopts_t dfo = {
		.consolidate = o->consolidate,
		.only_selected = o->nfiles > 0,
	};
	dfstats_t st;
	memset(&st, 0, sizeof st);
	double t0 = now_seconds();
	if (!o->no_map || g_json) /* --json: progress events are not drawn */
		ui_live_begin(&v, &st);
	int r = defrag_run(&v, &dfo, &st);
	ui_live_end(r);

	if (r == MV_FATAL) {
		errcode("io");
		errmsg("stopped because of a write error; " NEEDS_RECOVER, o->dev);
		v.j = NULL;
		journal_end(&j, false);
		s.rc = EXIT_RECOVER;
		goto out_vol;
	}
	if (write && journal_finish(&v, &j) != MV_OK) {
		s.rc = EXIT_RECOVER;
		goto out_vol;
	}

	char a[32];
	double el = now_seconds() - t0;
	msg("\n%s %u item%s, %s %s in %u step%s (%.0f s)%s.\n",
	    o->dry_run ? "Would defragment" : "Defragmented", st.files_fixed,
	    st.files_fixed == 1 ? "" : "s", o->dry_run ? "would copy" : "copied",
	    human_size(st.bytes_copied, a), st.moves, st.moves == 1 ? "" : "s", el,
	    r == MV_STOPPED ? " - stopped early" : "");
	if (st.files_packed)
		msg("Moved %u file%s to consolidate free space.\n", st.files_packed,
		    st.files_packed == 1 ? "" : "s");
	if (st.flags_set)
		msg("Marked %u file%s as contiguous.\n", st.flags_set, st.flags_set == 1 ? "" : "s");
	if (st.files_failed)
		msg("%u item%s could not be defragmented (see above).\n", st.files_failed,
		    st.files_failed == 1 ? "" : "s");
	result_event(o->dry_run, r == MV_STOPPED, &st, el);
	s.rc = r == MV_OK ? EXIT_OK : r == MV_STOPPED ? EXIT_STOPPED : EXIT_ERR;

	if (write) {
		/* Re-read everything from disk and check it again. */
		bool was_dirty = v.was_dirty;
		vol_close(&v);
		if (open_fs(&v, &s.d, was_dirty) < 0) {
			recheck_event(false, 0);
			errcode("inconsistent");
			errmsg("the volume failed its consistency check after defragmenting!\n"
			       "       Repair it (" REPAIR_HINT ").\n");
			s.rc = EXIT_ERR;
			s.bad = true;
			goto out_disk;
		}
		/* open_fs rebuilt the nodes; defragmenting renames and removes
		 * nothing, so a selected path that is gone now means damage */
		const char *gone = NULL;
		if (o->nfiles && select_files(&v, o, &gone) < 0) {
			recheck_event(false, 0);
			errcode("inconsistent");
			errmsg("the volume failed its consistency check after defragmenting!\n"
			       "       %s is no longer on it. Repair it (" REPAIR_HINT ").\n",
			       gone);
			s.rc = EXIT_ERR;
			s.bad = true;
			goto out_vol;
		}
		msg("Re-checked the volume: consistent.");
		uint32_t fl2, fr2 = count_work(&v, o, &fl2);
		if (fr2)
			msg(" %u item%s still fragmented.", fr2, fr2 == 1 ? "" : "s");
		msg("\n");
		recheck_event(true, fr2);
		if (was_dirty) {
			errcode("dirty_kept");
			warnmsg(DIRTY_KEPT);
		}
	}
out_vol:
	vol_close(&v);
out_disk:
	return session_close(&s, o);
}

static int cmd_recover(const opts_t *o)
{
	session_t s;
	if (!session_open(&s, o, true, false))
		return s.rc;
	int r = repair(o, &s.d, false);
	s.recover = r < 0 && r != JR_NEEDS_FSCK;
	s.bad = r == JR_NEEDS_FSCK;
	if (r == JR_NONE) {
		vol_t v;
		if (vol_open(&v, &s.d, true) == 0) {
			if (g_json) {
				json_begin("recover");
				json_bool("found", false);
				json_bool("dirty", v.was_dirty);
				json_end();
			}
			if (v.was_dirty)
				msg("No interrupted XFDefrag run found. The volume is marked dirty: "
				    "repair it (" REPAIR_HINT ").\n");
			else
				msg("No interrupted XFDefrag run found; the volume is clean.\n");
			vol_close(&v);
		} else {
			r = JR_ERR;
		}
	}
	s.rc = s.recover ? EXIT_RECOVER : r < 0 ? EXIT_ERR : EXIT_OK;
	return session_close(&s, o);
}

static int cmd_copy(const opts_t *o)
{
	session_t s;
	bool write = !o->dry_run;
	if (!session_open(&s, o, write, write))
		return s.rc;
	vol_t v;
	if ((write ? open_fs(&v, &s.d, o->force) : open_dry(&v, &s.d, o)) < 0)
		goto out;
	v.verify = !o->no_verify;
	v.keep_chains = o->keep_chains;
	int r = copy_into(&v, o->src, o->dst, o->dry_run, o->overwrite, o->jdir);
	if (r == MV_OK)
		s.rc = EXIT_OK;
	else if (r == MV_STOPPED)
		s.rc = EXIT_STOPPED; /* the file was not copied */
	else
		session_failed(&s, r);
	bool was_dirty = v.was_dirty;
	vol_close(&v);
	if (s.rc == EXIT_OK && write) {
		/* re-read everything from disk and check it again */
		if (open_fs(&v, &s.d, was_dirty) < 0) {
			recheck_event(false, 0);
			errcode("inconsistent");
			errmsg("the volume failed its consistency check after copying!\n"
			       "       Repair it (" REPAIR_HINT ").\n");
			s.rc = EXIT_ERR;
			s.bad = true;
		} else {
			msg("Re-checked the volume: consistent.\n");
			recheck_event(true, 0);
			if (was_dirty) {
				errcode("dirty_kept");
				warnmsg(DIRTY_KEPT);
			}
			vol_close(&v);
		}
	}
out:
	return session_close(&s, o);
}

static int cmd_list(const opts_t *o)
{
	volinfo_t *vi;
	int n = list_volumes(&vi, o->all);
	/* drives this user cannot read are missing: list them as root; if that
	 * is refused, list what this user can read */
	if (plat_list_denied())
		plat_run_as_root("the drives");
	if (n == 0) {
		msg("No %sFAT or exFAT volumes found.\n", o->all ? "" : "removable ");
		if (geteuid() != 0 && plat_list_hint())
			msg("(%s)\n", plat_list_hint());
		free(vi);
		return EXIT_OK;
	}
	char a[32];
	for (int i = 0; i < n; i++) {
		sanitize_display(vi[i].label);
		sanitize_display(vi[i].mount);
		if (g_json) {
			json_begin("volume");
			json_str("device", vi[i].dev);
			json_str("fs", vi[i].fstype);
			json_str("label", vi[i].label);
			json_str("mounted_at", vi[i].mount);
			json_u64("size", vi[i].size);
			json_bool("removable", vi[i].removable);
			json_bool("internal", vi[i].internal);
			json_end();
		}
	}
	msg("  %-16s %-6s %-10s %-20s %s\n", "DEVICE", "TYPE", "SIZE", "NAME", "MOUNTED AT");
	for (int i = 0; i < n; i++)
		msg("  %-16s %-6s %-10s %-20s %s\n", vi[i].dev, vi[i].fstype,
		    human_size(vi[i].size, a), vi[i].label[0] ? vi[i].label : "-",
		    vi[i].mount[0] ? vi[i].mount : "-");
	free(vi);
	return EXIT_OK;
}

static int interactive(opts_t *o)
{
	volinfo_t *vi;
	int n = list_volumes(&vi, false);
	/* drives this user cannot read are missing: start again as root, which
	 * then needs no more permission for the drive chosen */
	if (plat_list_denied() && plat_run_as_root("the drives") < 0) {
		free(vi);
		return EXIT_ERR;
	}
	printf("XFDefrag %s - defragment FAT and exFAT drives\n\n", XFDEFRAG_VERSION);
	if (n == 0) {
		printf("No removable FAT or exFAT volume found. Connect the drive and run xfdefrag "
		       "again,\nor run 'xfdefrag --help' for command-line use.\n");
		if (geteuid() != 0 && plat_list_hint())
			printf("(%s)\n", plat_list_hint());
		free(vi);
		return EXIT_OK;
	}
	char a[32], line[64];
	for (int i = 0; i < n; i++)
		sanitize_display(vi[i].label);
	for (int i = 0; i < n; i++)
		printf("  %d) %-14s %-6s %-10s %s\n", i + 1, vi[i].dev, vi[i].fstype,
		       human_size(vi[i].size, a), vi[i].label[0] ? vi[i].label : "");
	int pick = 0;
	while (pick < 1 || pick > n) {
		printf("\nWhich one? [1-%d, q to quit] ", n);
		fflush(stdout);
		if (!fgets(line, sizeof line, stdin) || line[0] == 'q' || line[0] == 'Q') {
			free(vi);
			return EXIT_OK;
		}
		pick = atoi(line);
	}
	static char dev[128];
	snprintf(dev, sizeof dev, "%s", vi[pick - 1].dev);
	free(vi);
	o->dev = dev;
	o->map = true;
	/* run again as root (plat_authorize): the same steps, as one command */
	static char *again[] = { "xfdefrag", "defrag", "--map", NULL, NULL };
	again[3] = dev;
	g_cmdline = again;
	g_ask_rw = true;
	printf("\n");
	int rc = cmd_check(o, false);
	if (rc != EXIT_OK)
		return rc;
	printf("\n");
	if (!ask_yes_no("Defragment this volume now? (it will be unmounted while working)",
			false))
		return EXIT_OK;
	o->yes = true;
	return cmd_defrag(o);
}

/* "/Volumes/MYDRIVE/a/b.img" (or a relative path) on a mounted FAT/exFAT
 * volume -> its device node and "/a/b.img".  With may_not_exist the last
 * component need not exist yet (copy destinations). */
static bool on_mounted_volume(const char *path, bool may_not_exist, char *dev, size_t devsz,
			      char *rel, size_t relsz)
{
	char real[PATH_MAX], mnt[PATH_MAX], root[PATH_MAX], rp[PATH_MAX];
	const char *probe = real; /* the nearest existing ancestor */
	if (!strncmp(path, "/dev/", 5))
		return false;
	if (!realpath(path, real)) {
		if (!may_not_exist || errno != ENOENT)
			return false;
		/* the nearest folder that exists, then the missing rest as given
		 * (copy_into then says which folder is missing) */
		char parent[PATH_MAX];
		snprintf(parent, sizeof parent, "%s", path);
		const char *rest;
		for (;;) {
			char *slash = strrchr(parent, '/');
			rest = path + (slash ? slash - parent + 1 : 0);
			if (slash == parent)
				parent[1] = 0;
			else if (slash)
				*slash = 0;
			else
				snprintf(parent, sizeof parent, ".");
			if (realpath(parent, rp))
				break;
			if (errno != ENOENT || !slash || slash == parent)
				return false;
		}
		size_t rl = strlen(rp);
		const char *sep = rp[rl - 1] == '/' ? "" : "/";
		if ((size_t)snprintf(real, sizeof real, "%s%s%s", rp, sep, rest) >= sizeof real)
			return false;
		probe = rp;
	}
	if (!plat_volume_of(probe, dev, devsz, mnt, sizeof mnt, root, sizeof root))
		return false;
	size_t ml = strlen(mnt);
	if (strncmp(real, mnt, ml) != 0 || (real[ml] && real[ml] != '/'))
		return false;
	/* a folder of the volume mounted there (bind mount): the path goes through it */
	if (strcmp(root, "/"))
		return (size_t)snprintf(rel, relsz, "%s%s", root, real + ml) < relsz;
	snprintf(rel, relsz, "%s", real[ml] ? real + ml : "/");
	return true;
}

/* A path that exists on this computer but not on a FAT/exFAT volume, and is
 * not a disk image either: explain instead of failing obscurely later. */
static bool not_fat_hint(const char *path)
{
	struct stat st;
	char fst[64];
	if (!strncmp(path, "/dev/", 5) || stat(path, &st) != 0)
		return false;
	if (S_ISREG(st.st_mode)) {
		uint8_t b[4096];
		FILE *f = fopen(path, "rb");
		size_t got = f ? fread(b, 1, sizeof b, f) : 0;
		if (f)
			fclose(f);
		if (got == sizeof b && (vol_probe(b) != FS_UNKNOWN || (b[510] == 0x55 && b[511] == 0xAA)))
			return false; /* a disk image */
	} else if (!S_ISDIR(st.st_mode)) {
		return false;
	}
	if (!plat_fstype_of(path, fst, sizeof fst))
		return false;
	bool fat = !strcmp(fst, "vfat") || !strcmp(fst, "msdos") || !strcmp(fst, "exfat");
	errcode(fat ? "usage" : "not_fat"); /* on FAT, the fix is to give its DEVICE */
	if (fat)
		errmsg("%s is on a FAT/exFAT drive mounted in a way XFDefrag cannot use; give its "
		       "DEVICE instead (see xfdefrag list)\n", path);
	else if (S_ISREG(st.st_mode))
		errmsg("%s is not a FAT/exFAT disk image, and the drive it is on is formatted "
		       "\"%s\".\n       XFDefrag works only on FAT and exFAT drives.\n", path, fst);
	else
		errmsg("%s is on a drive formatted \"%s\"; XFDefrag works only on FAT and exFAT "
		       "drives.\n", path, fst);
	return true;
}

/* Could this argument be the DEVICE (a device node, an image file, or a
 * macOS name like disk4s1)?  Otherwise it is a path inside the volume. */
static bool device_like(const char *a)
{
	struct stat st;
	if (!strncmp(a, "/dev/", 5) || stat(a, &st) == 0)
		return true;
	if (a[0] == 'r')
		a++;
	return !strncmp(a, "disk", 4) && a[4] >= '0' && a[4] <= '9';
}

/* "/dev/rdisk4s1", "/dev/disk4s1" and "disk4s1" name the same device, and
 * so do two nodes of one device (/dev/disk/by-label/USB and /dev/sdb1) */
static bool same_device(const char *a, const char *b)
{
	struct stat sa, sb;
	if (stat(a, &sa) == 0 && stat(b, &sb) == 0 &&
	    ((S_ISBLK(sa.st_mode) && S_ISBLK(sb.st_mode)) ||
	     (S_ISCHR(sa.st_mode) && S_ISCHR(sb.st_mode))) &&
	    sa.st_rdev == sb.st_rdev)
		return true;
	if (!strncmp(a, "/dev/", 5))
		a += 5;
	if (!strncmp(b, "/dev/", 5))
		b += 5;
	if (a[0] == 'r' && !strncmp(a + 1, "disk", 4))
		a++;
	if (b[0] == 'r' && !strncmp(b + 1, "disk", 4))
		b++;
	return !strcmp(a, b);
}

/* A host path on a partition of the whole disk given as DEVICE */
static int on_partition(const char *path, const char *part, const char *disk)
{
	errcode("usage");
	errmsg("%s is on %s, a partition of %s; give that partition or the path inside the "
	       "volume\n", path, part, disk);
	return EXIT_USAGE;
}

/* "-f -n FILE" is accepted and means "-n -f FILE".  Rather than undoing
 * getopt's work halfway (stepping optind back relies on internals that
 * differ between glibc and the BSD getopt of macOS), reorder the arguments
 * first: options that sit between -f and its PATH are moved before -f,
 * together with the argument of an option that takes one. */
static void reorder_file_args(int argc, char **argv)
{
	for (int i = 1; i < argc - 1; i++) {
		if (!strcmp(argv[i], "--"))
			return;
		if (strcmp(argv[i], "-f") && strcmp(argv[i], "--file"))
			continue;
		int k = i + 1; /* first token after -f */
		while (k < argc && argv[k][0] == '-' && argv[k][1] && strcmp(argv[k], "--") &&
		       access(argv[k], F_OK) != 0) {
			bool takes_arg = !strcmp(argv[k], "--partition") ||
					 !strcmp(argv[k], "--journal-dir") || !strcmp(argv[k], "--fd") ||
					 !strcmp(argv[k], "--pkexec-cwd") ||
					 !strcmp(argv[k], "--pkexec-env") ||
					 !strcmp(argv[k], "-f") || !strcmp(argv[k], "--file");
			k += takes_arg && k + 1 < argc ? 2 : 1;
		}
		if (k == i + 1 || k > argc)
			continue;
		/* rotate argv[i .. k-1] so that the -f goes last */
		char *f = argv[i];
		memmove(&argv[i], &argv[i + 1], (size_t)(k - i - 1) * sizeof *argv);
		argv[k - 1] = f;
		i = k - 1;
	}
}

/* ------------------------------------------------------------------ */

static int main_cmd(int argc, char **argv)
{
	opts_t o;
	memset(&o, 0, sizeof o);
	o.files = xcalloc((size_t)argc + 1, sizeof(char *));

	enum { O_MAP = 1000, O_NOMAP, O_KEEP, O_NOVERIFY, O_NOREMOUNT, O_PART, O_FORCE, O_JDIR,
	       O_ALL, O_OVERWRITE, O_JSON, O_FD, O_PKCWD, O_PKENV };
	static const struct option lo[] = {
		{ "file", required_argument, 0, 'f' },
		{ "dry-run", no_argument, 0, 'n' },
		{ "yes", no_argument, 0, 'y' },
		{ "consolidate", no_argument, 0, 'c' },
		{ "verbose", no_argument, 0, 'v' },
		{ "quiet", no_argument, 0, 'q' },
		{ "help", no_argument, 0, 'h' },
		{ "version", no_argument, 0, 'V' },
		{ "map", no_argument, 0, O_MAP },
		{ "no-map", no_argument, 0, O_NOMAP },
		{ "keep-chains", no_argument, 0, O_KEEP },
		{ "no-verify", no_argument, 0, O_NOVERIFY },
		{ "no-remount", no_argument, 0, O_NOREMOUNT },
		{ "partition", required_argument, 0, O_PART },
		{ "force", no_argument, 0, O_FORCE },
		{ "journal-dir", required_argument, 0, O_JDIR },
		{ "all", no_argument, 0, O_ALL },
		{ "overwrite", no_argument, 0, O_OVERWRITE },
		{ "json", no_argument, 0, O_JSON },
		{ "fd", required_argument, 0, O_FD },
		/* internal: the run as root that plat_authorize starts (Linux) */
		{ "pkexec-cwd", required_argument, 0, O_PKCWD },
		{ "pkexec-env", required_argument, 0, O_PKENV },
		{ 0, 0, 0, 0 },
	};
	reorder_file_args(argc, argv);
	/* allow options before and after the command and arguments */
	const char **pos = xcalloc((size_t)argc + 1, sizeof *pos);
	int npos = 0;
	/* -h, -V and errors end the parsing, the first one met wins; they are
	 * dealt with after the loop, once --json is known */
	enum { GO, HELP, VERSION, BAD_OPT, BAD_FD, BAD_PART } first = GO;
	const char *pkcwd = NULL;
	for (;;) {
		int c = getopt_long(argc, argv, "-f:nycvqhV", lo, NULL);
		if (c == -1)
			break;
		switch (c) {
		case 1:
			pos[npos++] = optarg;
			break;
		case 'f':
			o.files[o.nfiles++] = optarg;
			break;
		case 'n': o.dry_run = true; break;
		case 'y': o.yes = true; break;
		case 'c': o.consolidate = true; break;
		case 'v': g_verbose++; break;
		case 'q': g_quiet = true; break;
		case 'h': first = first == GO ? HELP : first; break;
		case 'V': first = first == GO ? VERSION : first; break;
		case O_MAP: o.map = true; break;
		case O_NOMAP: o.no_map = true; break;
		case O_KEEP: o.keep_chains = true; break;
		case O_NOVERIFY: o.no_verify = true; break;
		case O_NOREMOUNT: o.no_remount = true; break;
		case O_PART: {
			char *end;
			errno = 0;
			long n = strtol(optarg, &end, 10);
			if (errno || end == optarg || *end || n < 1 || n > INT_MAX)
				first = first == GO ? BAD_PART : first;
			else
				o.partition = (int)n;
			break;
		}
		case O_FORCE: o.force = true; break;
		case O_JDIR: o.jdir = optarg; break;
		case O_ALL: o.all = true; break;
		case O_OVERWRITE: o.overwrite = true; break;
		case O_JSON: g_json = true; break;
		case O_FD: {
			char *end;
			errno = 0;
			long fd = strtol(optarg, &end, 10);
			if (errno || end == optarg || *end || fd < 3 || fd > INT_MAX)
				first = first == GO ? BAD_FD : first;
			else
				g_fd = (int)fd;
			break;
		}
		case O_PKCWD: pkcwd = optarg; break;
		case O_PKENV: plat_set_kept_env(optarg); break;
		default: first = first == GO ? BAD_OPT : first; break;
		}
	}
	/* before any path is looked at: relative ones are the user's */
	if (pkcwd && chdir(pkcwd) != 0) {
		errcode("error");
		errmsg("cannot go to %s: %s\n", pkcwd, strerror(errno));
		return EXIT_ERR;
	}
	/* as early as possible: "stop" may come at any time */
	if (g_json && json_start() < 0) {
		errcode("error");
		errmsg("cannot watch stdin for 'stop'\n");
		return EXIT_ERR;
	}
	if (first == BAD_OPT) {
		if (g_json) {
			errcode("usage");
			errmsg("invalid option (try --help)\n");
		} else {
			usage(stderr);
		}
		return EXIT_USAGE;
	}
	if (first == BAD_FD || first == BAD_PART) {
		errcode("usage");
		if (first == BAD_FD)
			errmsg("--fd needs a file descriptor number (not 0, 1 or 2)\n");
		else
			errmsg("--partition needs a partition number\n");
		return EXIT_USAGE;
	}
	if (first == HELP) {
		usage(g_json ? stderr : stdout);
		return EXIT_OK;
	}
	if (first == VERSION) {
		if (g_json) {
			json_begin("version");
			json_str("version", XFDEFRAG_VERSION);
			json_end();
		} else {
			printf("XFDefrag %s\n", XFDEFRAG_VERSION);
		}
		return EXIT_OK;
	}
	if (npos == 0 && !o.nfiles) {
		if (g_json) {
			errcode("usage");
			errmsg("--json needs a command (try --help)\n");
			return EXIT_USAGE;
		}
		return interactive(&o);
	}

	/* The command word is optional: "xfdefrag FILE" or "xfdefrag disk4s1"
	 * means defrag (which shows the plan and asks before changing anything). */
	static const char *cmds[] = { "list", "check", "analyze", "status", "map", "defrag",
				      "run", "copy", "recover", NULL };
	int argi = 0;
	o.cmd = "defrag";
	for (int i = 0; npos && cmds[i]; i++)
		if (!strcmp(pos[0], cmds[i])) {
			o.cmd = pos[0];
			argi = 1;
		}
	const char **args = pos + argi;
	int nargs = npos - argi;
	/* --json reads "stop" from stdin, so it cannot ask for confirmation
	 * (copy does not ask; only an interrupted run to repair first would) */
	if (g_json && !o.yes && !o.dry_run && (!strcmp(o.cmd, "defrag") || !strcmp(o.cmd, "run"))) {
		errcode("usage");
		errmsg("--json needs --yes (or --dry-run) to change the volume\n");
		return EXIT_USAGE;
	}
	if (o.dry_run && !strcmp(o.cmd, "recover")) {
		errcode("usage");
		errmsg("recover has no --dry-run; 'xfdefrag check' tells whether a run was "
		       "interrupted\n");
		return EXIT_USAGE;
	}

	if (!strcmp(o.cmd, "list"))
		return cmd_list(&o);

	if (!strcmp(o.cmd, "copy")) {
		if (nargs != 2) {
			errcode("usage");
			errmsg("usage: xfdefrag copy FILE DEVICE:/PATH   or   xfdefrag copy FILE "
			       "/Volumes/MYDRIVE/PATH\n       (Linux: /media/USER/MYDRIVE/PATH)\n");
			return EXIT_USAGE;
		}
		static char dev[1024], rel[PATH_MAX];
		const char *colon = strstr(args[1], ":/");
		/* DEVICE:/PATH first: "disk4s1:/x" or "a.img:/x" is not a path that
		 * does not exist yet in the current folder */
		struct stat st;
		char pre[1024];
		bool dev_form = colon && (size_t)(colon - args[1]) < sizeof pre;
		if (dev_form) {
			snprintf(pre, sizeof pre, "%.*s", (int)(colon - args[1]), args[1]);
			dev_form = device_like(pre) && !(stat(pre, &st) == 0 && S_ISDIR(st.st_mode));
		}
		if (!dev_form && on_mounted_volume(args[1], true, dev, sizeof dev, rel, sizeof rel)) {
			o.dst = rel;
		} else if (colon) {
			snprintf(dev, sizeof dev, "%.*s", (int)(colon - args[1]), args[1]);
			o.dst = colon + 1;
		} else {
			if (not_fat_hint(args[1]))
				return EXIT_USAGE;
			errcode("usage");
			errmsg("destination must be a path on a mounted FAT/exFAT drive "
			       "(macOS: /Volumes/MYDRIVE/...,\n       Linux: /media/USER/MYDRIVE/...) "
			       "or look like DEVICE:/path/on/volume\n");
			return EXIT_USAGE;
		}
		/* the drive is unmounted before the source is read: every volume of
		 * it, whatever its file system */
		char sdev[1024], srel[PATH_MAX];
		if (plat_device_of(args[0], sdev, sizeof sdev) &&
		    (same_device(sdev, dev) || plat_partition_of(sdev, dev))) {
			errcode("source_on_dest");
			if (on_mounted_volume(args[0], false, sdev, sizeof sdev, srel, sizeof srel))
				errmsg("%s is on the destination drive; use xfdefrag defrag -f PATH to "
				       "put it in one piece\n", args[0]);
			else /* defrag -f takes only FAT/exFAT */
				errmsg("%s is on another partition of the destination drive, which is "
				       "unmounted before the copy; copy it to another drive first\n",
				       args[0]);
			return EXIT_USAGE;
		}
		o.dev = dev;
		o.src = args[0];
		return cmd_copy(&o);
	}

	/* Arguments: one DEVICE (or image), and/or files and folders on a
	 * mounted drive, given as they appear on this computer (e.g. dragged in
	 * from Finder).  -f also takes paths within the volume. */
	static char dev[1024];
	char (*rels)[PATH_MAX] = xcalloc((size_t)argc + 1, PATH_MAX);
	int nrel = 0, nuser = o.nfiles;
	char tdev[1024];
	bool dev_given = false; /* then -f paths not on it are inside the volume */
	const char *dev_path = NULL; /* the path dev was taken from */
	for (int i = 0; i < nargs; i++) {
		if (on_mounted_volume(args[i], false, tdev, sizeof tdev, rels[nrel], PATH_MAX)) {
			if (dev[0] && !same_device(dev, tdev)) {
				if (plat_partition_of(tdev, dev))
					return on_partition(args[i], tdev, dev);
				errcode("usage");
				errmsg("%s is not on %s\n", args[i], dev);
				return EXIT_USAGE;
			}
			if (!dev[0])
				dev_path = args[i];
			snprintf(dev, sizeof dev, "%s", tdev);
			if (strcmp(rels[nrel], "/"))
				o.files[o.nfiles++] = rels[nrel++];
			continue;
		}
		if (!device_like(args[i])) {
			/* not a path on this computer: a path inside the volume */
			o.files[o.nfiles++] = args[i];
			continue;
		}
		if (not_fat_hint(args[i]))
			return EXIT_USAGE;
		dev_given = true;
		if (dev[0]) {
			if (same_device(dev, args[i]))
				continue; /* the drive of a path given before it */
			if (dev_path && plat_partition_of(dev, args[i]))
				return on_partition(dev_path, dev, args[i]);
			errcode("usage");
			errmsg("more than one device given (%s, %s)\n", dev, args[i]);
			return EXIT_USAGE;
		}
		snprintf(dev, sizeof dev, "%s", args[i]);
	}
	for (int i = 0; i < nuser; i++) {
		bool on = on_mounted_volume(o.files[i], false, tdev, sizeof tdev, rels[nrel], PATH_MAX);
		if (on && dev_given && plat_partition_of(tdev, dev)) /* as the positional form */
			return on_partition(o.files[i], tdev, dev);
		if (!on || (dev_given && !same_device(dev, tdev))) {
			if (!dev_given && o.files[i][0] == '/' && access(o.files[i], F_OK) == 0 &&
			    not_fat_hint(o.files[i]))
				return EXIT_USAGE;
			continue; /* a path within the volume */
		}
		if (!dev[0]) {
			snprintf(dev, sizeof dev, "%s", tdev);
		} else if (!same_device(dev, tdev)) {
			errcode("usage");
			errmsg("%s is not on %s\n", o.files[i], dev);
			return EXIT_USAGE;
		}
		o.files[i] = rels[nrel++];
	}
	if (!dev[0]) {
		errcode("usage");
		errmsg("'%s' needs a DEVICE, or a file on a mounted drive (try --help)\n", o.cmd);
		return EXIT_USAGE;
	}
	o.dev = dev;
	vmsg("Volume %s%s\n", dev, o.nfiles ? ", selected files only" : "");
	if (!strcmp(o.cmd, "check") || !strcmp(o.cmd, "analyze") || !strcmp(o.cmd, "status"))
		return cmd_check(&o, false);
	if (!strcmp(o.cmd, "map"))
		return cmd_check(&o, true);
	if (!strcmp(o.cmd, "defrag") || !strcmp(o.cmd, "run"))
		return cmd_defrag(&o);
	if (!strcmp(o.cmd, "recover"))
		return cmd_recover(&o);
	errcode("usage");
	errmsg("unknown command '%s' (try --help)\n", o.cmd);
	return EXIT_USAGE;
}

int main(int argc, char **argv)
{
	/* a closed 0-2 would make the device the lowest free fd: then our own
	 * output would land on it (offset 0, the boot sector) */
	for (int fd = 0; fd < 3; fd++)
		if (fcntl(fd, F_GETFD) < 0 && errno == EBADF && open("/dev/null", O_RDWR) < 0)
			return EXIT_ERR;
	signal(SIGPIPE, SIG_IGN); /* a closed stdout then stops the run cleanly (util.c vout) */
	g_cmdline = argv;
	int rc = main_cmd(argc, argv);
	if (g_json) { /* always the last line */
		json_begin("done");
		json_u64("exit", (uint64_t)rc);
		json_end();
	}
	return rc;
}
