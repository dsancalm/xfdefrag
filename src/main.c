/* SPDX-License-Identifier: MIT
 *
 * xfdefrag - defragment exFAT and FAT12/16/32 volumes on macOS and Linux.
 */
#include "xfdefrag.h"

#include <signal.h>
#include <stdlib.h>
#include <string.h>
#include <unistd.h>

/* ------------------------------------------------------------------ */
/* signals                                                            */
/* ------------------------------------------------------------------ */

static void on_signal(int sig)
{
	(void)sig;
	static const char m1[] = "\nStopping; nothing is left half-moved (press Ctrl-C twice "
				 "more to abort at once)...\n";
	g_stop++;
	if (g_stop == 1 && !g_ui_live) { /* the live map shows it in its status line */
		ssize_t r = write(STDERR_FILENO, m1, sizeof m1 - 1);
		(void)r;
	} else if (g_stop >= 3) {
		ssize_t r = write(STDERR_FILENO, "\033[?25h", 6);
		r = write(STDERR_FILENO, g_abort_msg, strlen(g_abort_msg));
		(void)r;
		_exit(EXIT_RECOVER);
	}
}

static void install_signals(const char *dev)
{
	snprintf(g_abort_msg, sizeof g_abort_msg,
		 "\nAborted. Your files are intact. To tidy up the unfinished step, run:\n"
		 "    xfdefrag recover %s\n"
		 "(xfdefrag also does this by itself the next time it is used on this drive.)\n",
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
	int r = journal_recover(d, o->jdir, ask);
	if (r == 1 && d->bsd[0] && !d->mountpoint[0] && !d->we_unmounted && g_fd < 0) {
		d->we_unmounted = true;
		d->nwas_mounted = 1;
		snprintf(d->was_mounted[0], sizeof d->was_mounted[0], "%s", d->bsd);
	}
	return r;
}

/* Mounts again what this command unmounted, except a volume that needs
 * 'recover': mounting it could let the OS check or write it first. */
static void remount_unless_recover(const opts_t *o, disk_t *d, int rc)
{
	if (rc == EXIT_RECOVER && d->we_unmounted)
		msg("The volume was left unmounted until 'xfdefrag recover' repairs it.\n");
	else if (!o->no_remount)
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

/* Mark the given paths and everything below them.  Children lists are
 * built once, so this is linear in the number of nodes (it used to scan
 * every node for every folder: quadratic on large volumes), and the walk
 * uses an explicit stack instead of recursion. */
static int select_files(vol_t *v, const opts_t *o)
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
			errcode("no_such_file");
			errmsg("%s: no such file or folder on the volume\n", o->files[k]);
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
		json_u64("listed", items < 500 ? items : 500);
		json_end();
		for (uint32_t i = 1; i < v->nnodes && listed < 500; i++)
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

static void journal_hint(vol_t *v, const opts_t *o)
{
	char jp[1024];
	journal_path(v, o->jdir, jp, sizeof jp);
	/* this computer's journal, or the copy on the volume (a run cut short
	 * on another computer) while the volume is still marked dirty */
	if (access(jp, F_OK) == 0 || (v->was_dirty && journal_file_present(v))) {
		errcode("interrupted_run");
		warnmsg("an interrupted xfdefrag run was recorded for this volume.\n"
			"         Your files are intact; run 'xfdefrag recover %s' to tidy up.\n",
			o->dev);
	}
}

/* ------------------------------------------------------------------ */
/* commands                                                           */
/* ------------------------------------------------------------------ */

static int cmd_check(const opts_t *o, bool map_only)
{
	disk_t d;
	if (open_volume(o, &d, DISK_RO, false) < 0)
		return EXIT_ERR;
	if (d.mountpoint[0])
		msg("Note: %s is mounted at %s; reading it live (results may lag slightly).\n",
		    o->dev, d.mountpoint);
	vol_t v;
	if (vol_open(&v, &d, true) < 0) {
		disk_close(&d);
		return EXIT_ERR;
	}
	if (v.was_dirty && !d.mountpoint[0]) { /* (always set while mounted) */
		errcode("dirty");
		warnmsg("the volume is marked dirty (not cleanly unmounted); repair it before "
			"defragmenting\n");
	}
	journal_hint(&v, o);
	report_volume(&v);
	if (!map_only) {
		if (o->nfiles) {
			if (select_files(&v, o) < 0) {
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

static int cmd_defrag(const opts_t *o)
{
	disk_t d;
	int rc = EXIT_ERR;
	bool write = !o->dry_run;
	if (open_volume(o, &d, write ? DISK_RW : DISK_RO, true) < 0)
		return EXIT_ERR;
	d.dry_run = o->dry_run;

	if (write && repair(o, &d, !o->yes) < 0)
		goto out_disk;

	/* a dry run reads the volume while mounted, where "dirty" is normal */
	bool live = !write && d.mountpoint[0];
	if (live)
		msg("Note: %s is mounted at %s; reading it live for the dry run.\n", o->dev,
		    d.mountpoint);
	vol_t v;
	if (vol_open(&v, &d, o->force || live) < 0)
		goto out_disk;
	v.verify = !o->no_verify;
	v.keep_chains = o->keep_chains;
	if (!write)
		journal_hint(&v, o);
	report_volume(&v);
	if (o->nfiles) {
		if (select_files(&v, o) < 0)
			goto out_vol;
		report_selected(&v);
	} else {
		report_fragmentation(&v, g_verbose > 0, 15);
	}

	uint32_t flags, frag = count_work(&v, o, &flags);
	uint32_t nruns = free_runs(&v, NULL, NULL);
	bool pack = o->consolidate && nruns > 1;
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
		rc = EXIT_OK;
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

	if (write && !o->yes) {
		if (!isatty(STDIN_FILENO)) {
			errcode("usage");
			errmsg("not running interactively; add --yes to confirm\n");
			goto out_vol;
		}
		fprintf(stderr, "\nThis will modify %s. Make sure you have a backup.\n", o->dev);
		if (!ask_yes_no("Defragment now?", false)) {
			msg("Cancelled; nothing was changed.\n");
			rc = EXIT_OK;
			goto out_vol;
		}
	}

	journal_t j;
	if (write) {
		if (journal_begin(&j, &v, o->jdir) < 0)
			goto out_vol;
		if (journal_file_invalidate(&v) < 0 || vol_set_dirty(&v, true) < 0 ||
		    disk_sync(&d) < 0) {
			journal_end(&j, true);
			goto out_vol;
		}
		/* a copy of the journal on the volume itself, placed so that the
		 * largest file to defragment still fits in one free run */
		uint32_t keep = 0;
		for (uint32_t i = 1; i < v.nnodes; i++) {
			const node_t *n = &v.nodes[i];
			if ((n->flags & NF_MOVABLE) && n->next > 1 && n->nclusters > keep &&
			    (!o->nfiles || (n->flags & NF_SELECTED)))
				keep = n->nclusters;
		}
		if (journal_file_setup(&v, keep) < 0) {
			errcode("journal");
			errmsg("could not set up the recovery journal on the volume; run "
			       "'xfdefrag recover %s'\n", o->dev);
			v.j = NULL;
			journal_end(&j, false);
			rc = EXIT_RECOVER;
			goto out_vol;
		}
	}
	install_signals(o->dev);
	dfopts_t dfo = {
		.dry_run = o->dry_run,
		.consolidate = o->consolidate,
		.set_contig_flag = !o->keep_chains,
		.only_selected = o->nfiles > 0,
	};
	dfstats_t st;
	memset(&st, 0, sizeof st);
	double t0 = now_seconds();
	if (!o->no_map || g_json) /* --json: progress events are not drawn */
		ui_live_begin(&v, &st);
	int r = defrag_run(&v, &dfo, &st);
	ui_live_end();

	if (r == -9) {
		errcode("io");
		errmsg("stopped because of a write error. The volume needs 'xfdefrag recover %s'.\n",
		       o->dev);
		v.j = NULL;
		journal_end(&j, false);
		rc = EXIT_RECOVER;
		goto out_vol;
	}
	if (write) {
		if (vol_flush(&v) < 0 || disk_sync(&d) < 0 || journal_file_remove(&v) < 0 ||
		    vol_flush(&v) < 0 || disk_sync(&d) < 0 ||
		    vol_mark_clean(&v, v.was_dirty) < 0 || disk_sync(&d) < 0) {
			errcode("io");
			errmsg("could not finish writing; run 'xfdefrag recover %s'\n", o->dev);
			v.j = NULL;
			journal_end(&j, false);
			rc = EXIT_RECOVER;
			goto out_vol;
		}
		v.j = NULL;
		journal_end(&j, true);
	}

	char a[32];
	double el = now_seconds() - t0;
	msg("\n%s %u item%s, %s %s in %u step%s (%.0f s)%s.\n",
	    o->dry_run ? "Would defragment" : "Defragmented", st.files_fixed,
	    st.files_fixed == 1 ? "" : "s", o->dry_run ? "would copy" : "copied",
	    human_size(st.bytes_copied, a), st.moves, st.moves == 1 ? "" : "s", el,
	    r == 1 ? " - stopped early" : "");
	if (st.files_packed)
		msg("Moved %u file%s to consolidate free space.\n", st.files_packed,
		    st.files_packed == 1 ? "" : "s");
	if (st.flags_set)
		msg("Marked %u file%s as contiguous.\n", st.flags_set, st.flags_set == 1 ? "" : "s");
	if (st.files_failed)
		msg("%u item%s could not be defragmented (see above).\n", st.files_failed,
		    st.files_failed == 1 ? "" : "s");
	if (g_json) {
		json_begin("result");
		json_bool("dry_run", o->dry_run);
		json_bool("stopped", r == 1);
		json_u64("defragmented", st.files_fixed);
		json_u64("failed", st.files_failed);
		json_u64("bytes_copied", st.bytes_copied);
		json_u64("steps", st.moves);
		json_u64("packed", st.files_packed);
		json_u64("marked_contiguous", st.flags_set);
		json_num("elapsed", el);
		json_end();
	}
	rc = r == 0 ? EXIT_OK : r == 1 ? EXIT_STOPPED : EXIT_ERR;

	if (write) {
		/* Re-read everything from disk and check it again. */
		bool was_dirty = v.was_dirty;
		vol_close(&v);
		if (vol_open(&v, &d, was_dirty) < 0) {
			recheck_event(false, 0);
			errcode("inconsistent");
			errmsg("the volume failed its consistency check after defragmenting!\n");
			rc = EXIT_ERR;
			goto out_disk;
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
	disk_close(&d); /* release the device before asking the OS to mount it */
	remount_unless_recover(o, &d, rc);
	return rc;
}

static int cmd_recover(const opts_t *o)
{
	disk_t d;
	if (open_volume(o, &d, DISK_RW, true) < 0)
		return EXIT_ERR;
	int r = repair(o, &d, false);
	if (r == 0) {
		vol_t v;
		if (vol_open(&v, &d, true) == 0) {
			if (g_json) {
				json_begin("recover");
				json_bool("found", false);
				json_bool("dirty", v.was_dirty);
				json_end();
			}
			if (v.was_dirty)
				msg("No interrupted xfdefrag run found. The volume is marked dirty: "
				    "repair it with Disk Utility First Aid or fsck.\n");
			else
				msg("No interrupted xfdefrag run found; the volume is clean.\n");
			vol_close(&v);
		}
	}
	disk_close(&d); /* release the device before asking the OS to mount it */
	if (!o->no_remount)
		disk_remount(&d);
	return r < 0 ? EXIT_ERR : EXIT_OK;
}

static int cmd_copy(const opts_t *o)
{
	disk_t d;
	int rc = EXIT_ERR;
	bool write = !o->dry_run;
	if (open_volume(o, &d, write ? DISK_RW : DISK_RO, true) < 0)
		return EXIT_ERR;
	d.dry_run = o->dry_run;
	if (write && repair(o, &d, !o->yes) < 0)
		goto out;
	vol_t v;
	if (vol_open(&v, &d, o->force || (!write && d.mountpoint[0])) < 0)
		goto out;
	install_signals(o->dev);
	int r = copy_into(&v, o->src, o->dst, o->dry_run, o->overwrite, o->jdir);
	if (r == 0)
		rc = EXIT_OK;
	else if (r == -2)
		rc = EXIT_STOPPED; /* nothing was changed, as with defrag */
	else if (r == -9)
		rc = EXIT_RECOVER;
	bool was_dirty = v.was_dirty;
	vol_close(&v);
	if (rc == EXIT_OK && write) {
		/* re-read everything from disk and check it again */
		if (vol_open(&v, &d, was_dirty) < 0) {
			recheck_event(false, 0);
			errcode("inconsistent");
			errmsg("the volume failed its consistency check after copying!\n");
			rc = EXIT_ERR;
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
	disk_close(&d); /* release the device before asking the OS to mount it */
	remount_unless_recover(o, &d, rc);
	return rc;
}

static int cmd_list(const opts_t *o)
{
	volinfo_t *vi;
	int n = list_volumes(&vi, o->all);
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
	printf("xfdefrag %s - defragment FAT and exFAT drives\n\n", XFDEFRAG_VERSION);
	if (n == 0) {
		printf("No removable FAT or exFAT volume found. Connect the drive and run xfdefrag "
		       "again,\nor run 'xfdefrag --help' for command-line use.\n");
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
	char dev[128];
	snprintf(dev, sizeof dev, "%s", vi[pick - 1].dev);
	free(vi);
	o->dev = dev;
	o->map = true;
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

/* ------------------------------------------------------------------ */

static int main_cmd(int argc, char **argv)
{
	opts_t o;
	int p = cli_parse(argc, argv, &o);
	int rc;
	if (p > 0)
		rc = EXIT_OK;
	else if (p < 0)
		rc = EXIT_USAGE;
	else if (!o.cmd)
		rc = interactive(&o);
	else if (!strcmp(o.cmd, "list"))
		rc = cmd_list(&o);
	else if (!strcmp(o.cmd, "copy"))
		rc = cmd_copy(&o);
	else {
		vmsg("Volume %s%s\n", o.dev, o.nfiles ? ", selected files only" : "");
		if (!strcmp(o.cmd, "check") || !strcmp(o.cmd, "analyze") ||
		    !strcmp(o.cmd, "status"))
			rc = cmd_check(&o, false);
		else if (!strcmp(o.cmd, "map"))
			rc = cmd_check(&o, true);
		else if (!strcmp(o.cmd, "defrag") || !strcmp(o.cmd, "run"))
			rc = cmd_defrag(&o);
		else if (!strcmp(o.cmd, "recover"))
			rc = cmd_recover(&o);
		else {
			errcode("usage");
			errmsg("unknown command '%s' (try --help)\n", o.cmd);
			rc = EXIT_USAGE;
		}
	}
	cli_free_opts(&o);
	return rc;
}

int main(int argc, char **argv)
{
	int rc = main_cmd(argc, argv);
	if (g_json) { /* always the last line */
		json_begin("done");
		json_u64("exit", (uint64_t)rc);
		json_end();
	}
	return rc;
}
