/* SPDX-License-Identifier: MIT
 *
 * Reports, the cluster map and the live progress display.
 */
#include "xfdefrag.h"

#include <stdarg.h>
#include <stdlib.h>
#include <string.h>
#include <sys/ioctl.h>
#include <unistd.h>

/* ------------------------------------------------------------------ */
/* Text reports                                                       */
/* ------------------------------------------------------------------ */

void report_volume(vol_t *v)
{
	char a[32], b[32], c[32];
	uint32_t nfree = vol_free_count(v), big;
	uint32_t nruns = free_runs(v, NULL, &big);
	uint64_t total = (uint64_t)v->ncl * v->cs, freeb = (uint64_t)nfree * v->cs;
	msg("Volume:      %s (%s%s%s%s)\n", v->d->spec, v->fsname, v->label[0] ? ", \"" : "",
	    v->label, v->label[0] ? "\"" : "");
	msg("Capacity:    %s, %u clusters of %s\n", human_size(total, a), v->ncl,
	    human_size(v->cs, b));
	msg("Used:        %s (%.1f%%), free %s\n", human_size(total - freeb, a),
	    total ? 100.0 * (double)(total - freeb) / (double)total : 0.0, human_size(freeb, c));
	msg("Contents:    %u file%s, %u folder%s\n", v->nfiles, v->nfiles == 1 ? "" : "s",
	    v->ndirs, v->ndirs == 1 ? "" : "s");
	if (nfree)
		msg("Free space:  %u piece%s, largest %s\n", nruns, nruns == 1 ? "" : "s",
		    human_size((uint64_t)big * v->cs, a));
	if (v->nlost)
		msg("Note:        %u cluster%s marked in use but not part of any file (lost "
		    "clusters);\n             they are left alone. A repair can reclaim them\n"
		    "             (" REPAIR_HINT ").\n", v->nlost, v->nlost == 1 ? " is" : "s are");
	if (v->nbad)
		msg("Note:        %u bad cluster%s\n", v->nbad, v->nbad == 1 ? "" : "s");
	int media = disk_media(v->d);
	if (media == MEDIA_SOLID)
		msg("Note:        this drive has no moving parts (SSD, NVMe, SD card...), so\n"
		    "             fragmentation does not slow it down. Defragmenting it only\n"
		    "             helps when a file must be in one piece, such as a disk image\n"
		    "             for an emulator or a device that needs it.\n");
	if (g_json) {
		json_begin("info");
		json_str("device", v->d->spec);
		json_str("fs", v->fsname);
		json_str("label", v->label);
		json_u64("cluster_size", v->cs);
		json_u64("clusters", v->ncl);
		json_u64("total_bytes", total);
		json_u64("free_bytes", freeb);
		json_u64("files", v->nfiles);
		json_u64("folders", v->ndirs);
		json_u64("free_pieces", nfree ? nruns : 0);
		json_u64("largest_free", (uint64_t)big * v->cs);
		json_u64("lost_clusters", v->nlost);
		json_u64("bad_clusters", v->nbad);
		json_str("media", media_name(media));
		json_end();
	}
}

void json_file(vol_t *v, uint32_t ni)
{
	const node_t *n = &v->nodes[ni];
	char *p = node_path(v, ni);
	json_begin("file");
	json_str("path", p);
	json_bool("folder", n->type == N_DIR);
	json_u64("size", n->size);
	json_u64("pieces", n->next);
	json_bool("movable", (n->flags & NF_MOVABLE) != 0);
	json_bool("unflagged", node_needs_flag(v, n));
	json_end();
	free(p);
}


static void json_fragmentation(uint32_t ffiles, uint32_t fdirs, uint64_t fbytes, uint64_t fext,
			       uint32_t flag, uint32_t fixed_frag, uint32_t listed)
{
	json_begin("fragmentation");
	json_u64("files", ffiles);
	json_u64("folders", fdirs);
	json_u64("bytes", fbytes);
	json_u64("pieces", fext);
	json_u64("unflagged", flag);
	json_u64("left_in_place", fixed_frag);
	json_u64("listed", listed);
	json_end();
}

void report_fragmentation(vol_t *v, bool list_all, int max_list)
{
	uint32_t *fr = xmalloc(((size_t)v->nnodes + 1) * sizeof *fr), nf = 0;
	uint32_t ffiles = 0, fdirs = 0, flag = 0, fixed_frag = 0;
	uint64_t fbytes = 0, fext = 0;
	for (uint32_t i = 0; i < v->nnodes; i++) {
		node_t *n = &v->nodes[i];
		if (n->next > 1) {
			if (!(n->flags & NF_MOVABLE)) {
				fixed_frag++;
				continue;
			}
			fr[nf++] = i;
			if (n->type == N_DIR)
				fdirs++;
			else
				ffiles++;
			fbytes += n->size;
			fext += n->next;
		} else if (node_needs_flag(v, n)) {
			flag++;
		}
	}
	char a[32], what[96];
	if (ffiles && fdirs)
		snprintf(what, sizeof what, "%u file%s and %u folder%s", ffiles,
			 ffiles == 1 ? "" : "s", fdirs, fdirs == 1 ? "" : "s");
	else if (fdirs)
		snprintf(what, sizeof what, "%u folder%s", fdirs, fdirs == 1 ? "" : "s");
	else
		snprintf(what, sizeof what, "%u file%s", ffiles, ffiles == 1 ? "" : "s");
	msg("\n");
	if (nf == 0)
		msg("Fragmentation: none - every file is in one piece.\n");
	else
		msg("Fragmentation: %s in pieces (%s in %llu pieces)\n", what,
		    human_size(fbytes, a), (unsigned long long)fext);
	if (flag)
		msg("Not flagged:   %u contiguous file%s without the exFAT \"contiguous\" flag\n"
		    "               (some exFAT readers treat these as fragmented)\n", flag, flag == 1 ? "" : "s");
	if (fixed_frag)
		msg("Left in place: %u folder%s/system area%s in pieces (not moved by XFDefrag)\n",
		    fixed_frag, fixed_frag == 1 ? "" : "s", fixed_frag == 1 ? "" : "s");

	if (g_json && !nf)
		json_fragmentation(ffiles, fdirs, fbytes, fext, flag, fixed_frag, 0);
	if (nf) {
		/* most pieces first, then largest */
		sortkey_t *keys = xmalloc((size_t)nf * sizeof *keys);
		for (uint32_t k = 0; k < nf; k++)
			keys[k] = (sortkey_t){ v->nodes[fr[k]].next, v->nodes[fr[k]].size, fr[k] };
		sort_keys(keys, nf);
		for (uint32_t k = 0; k < nf; k++)
			fr[k] = keys[k].idx;
		free(keys);
		uint32_t show = list_all || max_list < 0 || nf <= (uint32_t)max_list ? nf : (uint32_t)max_list;
		if (g_json) {
			uint32_t jn = nf < JSON_MAX_FILES ? nf : JSON_MAX_FILES;
			json_fragmentation(ffiles, fdirs, fbytes, fext, flag, fixed_frag, jn);
			for (uint32_t i = 0; i < jn; i++)
				json_file(v, fr[i]);
		}
		msg("\n  Pieces  Size        Path\n");
		for (uint32_t i = 0; i < show; i++) {
			node_t *n = &v->nodes[fr[i]];
			char *p = node_path(v, fr[i]);
			msg("  %6u  %-10s  %s%s\n", n->next, human_size(n->size, a), p,
			    n->type == N_DIR ? "/" : "");
			free(p);
		}
		if (show < nf)
			msg("  ... and %u more (use -v to list all)\n", nf - show);
	}
	free(fr);
}

/* ------------------------------------------------------------------ */
/* Cluster map                                                        */
/* ------------------------------------------------------------------ */

enum { C_FREE, C_USED, C_FRAG, C_SYS, C_READ, C_WRITE };

static bool use_utf8(void)
{
	const char *vars[] = { "LC_ALL", "LC_CTYPE", "LANG" };
	for (int i = 0; i < 3; i++) {
		const char *s = getenv(vars[i]);
		if (s && *s)
			return strstr(s, "UTF-8") || strstr(s, "utf8") || strstr(s, "UTF8") ||
			       strstr(s, "utf-8");
	}
	return plat_utf8_default();
}

static bool use_color(FILE *f)
{
	const char *t = getenv("TERM");
	if (getenv("NO_COLOR"))
		return false;
	return isatty(fileno(f)) && t && strcmp(t, "dumb") != 0;
}

static int classify(const vol_t *v, uint32_t c0, uint32_t c1)
{
	bool used = false, sys = false;
	for (uint32_t c = c0; c < c1; c++) {
		if (!cl_busy(v, c)) {
			/* skip free runs quickly */
			continue;
		}
		uint32_t o = v->owner[c - 2];
		if (o == OWNER_NONE) {
			sys = true;
			continue;
		}
		const node_t *n = &v->nodes[o];
		if (n->type == N_SYS || n->type == N_ROOT) {
			sys = true;
			continue;
		}
		if (n->next > 1 && (n->flags & NF_MOVABLE))
			return C_FRAG;
		used = true;
	}
	if (used)
		return C_USED;
	return sys ? C_SYS : C_FREE;
}

static void put_cell(FILE *f, int cls, int *last, bool color, bool utf8)
{
	static const char *ascii = ".#FXrw";
	static const int fg[] = { 238, 75, 196, 245, 226, 46 };
	if (color && cls != *last) {
		fprintf(f, "\033[38;5;%dm", fg[cls]);
		*last = cls;
	}
	if (utf8)
		fputs(cls == C_FREE ? "\xE2\x96\x91" : cls == C_SYS ? "\xE2\x96\x93" : "\xE2\x96\x88",
		      f);
	else
		fputc(ascii[cls], f);
}

/* On as many rows as it takes to stay within the map's width w (the live
 * map goes back up one row per line it printed); returns the rows. */
static int legend(FILE *f, bool color, bool utf8, int w)
{
	static const char *names[] = { "free", "in use", "fragmented", "unmovable", "reading",
				       "writing" };
	int last = -1, x = 0, rows = 1;
	fputs("  ", f);
	for (int i = 0; i < 6; i++) {
		int n = 2 + (int)strlen(names[i]); /* block, space, name */
		if (x > 0 && x + n > w) {
			fputs("\n  ", f);
			x = 0;
			rows++;
		}
		x += n + 2;
		put_cell(f, i, &last, color, utf8);
		if (color)
			fputs("\033[0m", f);
		last = -1;
		fprintf(f, " %s  ", names[i]);
	}
	fputs("\n", f);
	return rows;
}

static void geometry(const vol_t *v, int cols, int maxrows, int *w, int *h, uint32_t *per)
{
	*w = cols - 4;
	if (*w > 100)
		*w = 100;
	if (*w < 16)
		*w = 16;
	uint64_t cells = (uint64_t)*w * maxrows;
	*per = (uint32_t)((v->ncl + cells - 1) / cells);
	if (*per == 0)
		*per = 1;
	*h = (int)(((uint64_t)v->ncl + (uint64_t)*per * *w - 1) / ((uint64_t)*per * *w));
	if (*h < 1)
		*h = 1;
}

static int term_cols(int fd)
{
	struct winsize ws;
	if (ioctl(fd, TIOCGWINSZ, &ws) == 0 && ws.ws_col > 0)
		return ws.ws_col;
	return 80;
}

/* --json map: about JSON_CELLS cells of 'per' clusters each, as a string
 * of digits (the C_* classes; hl overrides a cell when not 0). */
#define JSON_CELLS 2048

static void json_geometry(const vol_t *v, uint32_t *per, uint32_t *ncells)
{
	*per = (uint32_t)(((uint64_t)v->ncl + JSON_CELLS - 1) / JSON_CELLS);
	if (*per == 0)
		*per = 1;
	*ncells = (uint32_t)(((uint64_t)v->ncl + *per - 1) / *per);
}

static void json_cells(vol_t *v, uint32_t per, uint32_t ncells, const uint8_t *hl)
{
	char *c = xmalloc((size_t)ncells + 1);
	for (uint32_t i = 0; i < ncells; i++) {
		uint64_t c0 = 2 + (uint64_t)i * per, c1 = c0 + per;
		if (c1 > (uint64_t)v->ncl + 2)
			c1 = (uint64_t)v->ncl + 2;
		int cls = hl && hl[i] ? hl[i] : classify(v, (uint32_t)c0, (uint32_t)c1);
		c[i] = (char)('0' + cls);
	}
	c[ncells] = 0;
	json_str("cells", c);
	free(c);
}

static void json_map(vol_t *v)
{
	uint32_t per, ncells;
	json_geometry(v, &per, &ncells);
	json_begin("map");
	json_u64("per", per);
	json_u64("cluster_size", v->cs);
	json_u64("clusters", v->ncl);
	json_cells(v, per, ncells, NULL);
	json_end();
}

void map_print(vol_t *v, FILE *f, int width, int rows)
{
	if (g_json) {
		json_map(v);
		return;
	}
	/* without colour the letters keep the classes apart; the blocks would not */
	bool color = use_color(f), utf8 = color && use_utf8();
	int w, h;
	uint32_t per;
	geometry(v, width > 0 ? width : term_cols(fileno(f)), rows > 0 ? rows : 20, &w, &h, &per);
	char a[32];
	fprintf(f, "\nCluster map (each block = %u cluster%s, %s)\n", per, per == 1 ? "" : "s",
		human_size((uint64_t)per * v->cs, a));
	for (int r = 0; r < h; r++) {
		int last = -1;
		fputs("  ", f);
		for (int x = 0; x < w; x++) {
			uint64_t c0 = 2 + ((uint64_t)r * w + x) * per;
			if (c0 >= (uint64_t)v->ncl + 2)
				break;
			uint64_t c1 = c0 + per;
			if (c1 > (uint64_t)v->ncl + 2)
				c1 = (uint64_t)v->ncl + 2;
			put_cell(f, classify(v, (uint32_t)c0, (uint32_t)c1), &last, color, utf8);
		}
		if (color)
			fputs("\033[0m", f);
		fputc('\n', f);
	}
	legend(f, color, utf8, w);
}

/* ------------------------------------------------------------------ */
/* Live display                                                       */
/* ------------------------------------------------------------------ */

static struct {
	bool active, drawn, color, utf8, finished;
	vol_t *v;
	const dfstats_t *st;
	int w, h, lines;
	uint32_t per;
	uint8_t *hl;
	uint32_t ncells;
	double last, t0, interval;
	char status[512];
	/* --json: what is being done now */
	const char *phase;
	char path[1024];
	uint32_t item, items;
} L;

bool ui_live_active(void)
{
	return L.active;
}

static void mark(uint32_t start, uint32_t len, uint8_t what)
{
	if (!len)
		return;
	uint32_t a = (start - 2) / L.per, b = (start - 2 + len - 1) / L.per;
	for (uint32_t i = a; i <= b && i < L.ncells; i++)
		L.hl[i] = what;
}

static void draw_json(double t)
{
	json_begin("progress");
	json_str("phase", L.finished ? "done" : L.phase);
	json_str("path", L.finished ? "" : L.path);
	json_u64("item", L.finished ? 0 : L.item);
	json_u64("items", L.finished ? 0 : L.items);
	json_u64("bytes_copied", L.st ? L.st->bytes_copied : 0);
	json_u64("files_done", L.st ? L.st->files_fixed : 0);
	json_u64("files_packed", L.st ? L.st->files_packed : 0);
	json_u64("steps", L.st ? L.st->moves : 0);
	json_num("elapsed", t - L.t0);
	json_bool("stopping", g_stop && !L.finished);
	json_cells(L.v, L.per, L.ncells, L.hl);
	json_end();
}

static void draw(bool force)
{
	double t = now_seconds();
	if (!force && L.drawn && t - L.last < L.interval)
		return;
	L.last = t;
	if (g_json) {
		draw_json(t);
		L.drawn = true;
		return;
	}
	vol_t *v = L.v;
	FILE *f = stderr;
	if (L.drawn)
		fprintf(f, "\r\033[%dA", L.lines);
	int lines = 0;
	for (int r = 0; r < L.h; r++) {
		int last = -1;
		fputs("\r  ", f);
		for (int x = 0; x < L.w; x++) {
			uint32_t cell = (uint32_t)(r * L.w + x);
			uint64_t c0 = 2 + (uint64_t)cell * L.per;
			if (c0 >= (uint64_t)v->ncl + 2)
				break;
			uint64_t c1 = c0 + L.per;
			if (c1 > (uint64_t)v->ncl + 2)
				c1 = (uint64_t)v->ncl + 2;
			int cls = L.hl[cell] ? L.hl[cell] : classify(v, (uint32_t)c0, (uint32_t)c1);
			put_cell(f, cls, &last, L.color, L.utf8);
		}
		if (L.color)
			fputs("\033[0m", f);
		fputs("\033[K\n", f);
		lines++;
	}
	lines += legend(f, L.color, L.utf8, L.w);
	if (g_stop && !L.finished)
		fprintf(f, "\r  %.*s\033[K\n", L.w, STOPPING_MSG);
	else
		fprintf(f, "\r  %.*s\033[K\n", L.w, L.status);
	lines++;
	if (L.st) {
		char a[32], b[32], rs[48] = "", line[192];
		double el = t - L.t0;
		double rate = el > 0.5 ? (double)L.st->bytes_copied / el : 0;
		if (rate > 0)
			snprintf(rs, sizeof rs, " at %s/s", human_size((uint64_t)rate, b));
		/* No wider than the map, like the lines above: a line that wraps
		 * takes two rows and the next redraw, which goes up one row per
		 * line, would start too low.  The rate goes first (copied and
		 * elapsed tell it), then the Ctrl-C hint, then the line is cut. */
		for (int i = 0; i < 3; i++) {
			int n = snprintf(line, sizeof line, "Copied %s%s, %u file%s done, elapsed %d:%02d%s",
					 human_size(L.st->bytes_copied, a), i ? "" : rs, L.st->files_fixed,
					 L.st->files_fixed == 1 ? "" : "s", (int)el / 60, (int)el % 60,
					 L.finished || i == 2 ? "" : "   (Ctrl-C stops safely)");
			if (n <= L.w)
				break;
		}
		fprintf(f, "\r  %.*s\033[K\n", L.w, line);
		lines++;
	}
	fflush(f);
	L.lines = lines;
	L.drawn = true;
}

static void live_cb(vol_t *v, int ev, uint32_t start, uint32_t len)
{
	(void)v;
	if (ev == EV_READ)
		mark(start, len, C_READ);
	else if (ev == EV_WRITE)
		mark(start, len, C_WRITE);
	else if (ev == EV_DONE)
		memset(L.hl, 0, L.ncells);
	draw(false);
}

void ui_live_begin(vol_t *v, const dfstats_t *st)
{
	if (g_json) {
		/* "map" once, then "progress" with the same cells; g_ui_live stays 0
		 * because nothing is drawn on the terminal */
		memset(&L, 0, sizeof L);
		L.v = v;
		L.st = st;
		L.phase = "start";
		json_geometry(v, &L.per, &L.ncells);
		L.hl = xcalloc(L.ncells, 1);
		L.t0 = now_seconds();
		L.interval = 0.25;
		L.active = true;
		v->ui = live_cb;
		json_map(v);
		draw(true);
		return;
	}
	/* the display moves the cursor: it needs a terminal, not colour */
	const char *term = getenv("TERM");
	if (g_quiet || !isatty(STDERR_FILENO) || !term || !strcmp(term, "dumb"))
		return;
	memset(&L, 0, sizeof L);
	L.v = v;
	L.st = st;
	L.color = use_color(stderr);
	L.utf8 = L.color && use_utf8();
	geometry(v, term_cols(STDERR_FILENO), 16, &L.w, &L.h, &L.per);
	L.ncells = (uint32_t)(L.w * L.h);
	L.hl = xcalloc(L.ncells, 1);
	L.t0 = now_seconds();
	/* keep redraw cost modest on very large volumes */
	L.interval = v->ncl > 4000000 ? 0.5 : v->ncl > 1000000 ? 0.25 : 0.1;
	L.active = true;
	g_ui_live = 1;
	v->ui = live_cb;
	fputs("\033[?25l", stderr);
	fputc('\n', stderr);
	draw(true);
}

void ui_clear_region(void)
{
	if (g_json || !L.active || !L.drawn)
		return;
	fprintf(stderr, "\r\033[%dA\033[J", L.lines);
	fflush(stderr);
	L.drawn = false;
}

void ui_live_end(int r)
{
	if (!L.active)
		return;
	memset(L.hl, 0, L.ncells);
	snprintf(L.status, sizeof L.status, "%s",
		 r == MV_OK ? "Done." : r == MV_STOPPED ? "Stopped." : "Failed.");
	L.finished = true;
	draw(true);
	if (!g_json) {
		fputs("\033[?25h", stderr);
		fflush(stderr);
	}
	L.v->ui = NULL;
	free(L.hl);
	L.hl = NULL;
	L.active = false;
	g_ui_live = 0;
}

void ui_phase(const char *phase, const char *path, uint32_t item, uint32_t items)
{
	L.phase = phase;
	snprintf(L.path, sizeof L.path, "%s", path ? path : "");
	L.item = item;
	L.items = items;
}

void ui_status(const char *fmt, ...)
{
	if (!L.active)
		return;
	va_list ap;
	va_start(ap, fmt);
	vsnprintf(L.status, sizeof L.status, fmt, ap);
	va_end(ap);
	draw(false);
}
