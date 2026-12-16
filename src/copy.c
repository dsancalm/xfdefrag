/* SPDX-License-Identifier: MIT
 *
 * "xfdefrag copy": put a file onto the volume in one contiguous piece.
 *
 * Same crash-safety pattern as defragmentation: the data is written to
 * free clusters first, then a single commit (the new directory entry, or
 * the existing entry when overwriting) makes it visible.
 */
#include "xfdefrag.h"

#include <errno.h>
#include <fcntl.h>
#include <stdlib.h>
#include <string.h>
#include <sys/stat.h>
#include <time.h>
#include <unistd.h>

/* Run one journaled commit and wait for it to reach the media.  The data
 * written for it (vc: nvc pieces, if any) is read back before the commit.
 * MV_OK, MV_STOPPED (while reading back), MV_ERR, or MV_FATAL if the commit
 * write itself failed: whether it reached the disk is unknown, so, as in
 * defrag (move_range), nothing more is written and the volume is left to
 * 'xfdefrag recover' (commit_failed) instead of recovered right away. */
static int do_commit(vol_t *v, commit_t *c, uint32_t new_start, uint32_t new_len,
		     const extent_t *old, uint32_t nold, const vchunk_t *vc, uint32_t nvc)
{
	int rc = MV_ERR;
	if (v->j && journal_log(v->j, c, new_start, new_len, old, nold) < 0)
		goto out;
	if (vol_flush(v) < 0 || disk_sync(v->d) < 0)
		goto out;
	if (nvc && (rc = verify_chunks(v, vc, nvc)) != MV_OK)
		goto out;
	rc = MV_FATAL;
	if (commit_write(v, c) < 0 || disk_sync(v->d) < 0)
		goto out;
	rc = MV_OK;
out:
	commit_free(c);
	return rc;
}

/* ------------------------------------------------------------------ */
/* Timestamps                                                         */
/* ------------------------------------------------------------------ */

static uint32_t dos_stamp(time_t t, uint8_t *tenms, int8_t *tz15)
{
	struct tm tm;
	localtime_r(&t, &tm);
	if (tm.tm_year < 80) {
		tm.tm_year = 80;
		tm.tm_mon = 0;
		tm.tm_mday = 1;
		tm.tm_hour = tm.tm_min = tm.tm_sec = 0;
	} else if (tm.tm_year > 207) {
		/* DOS dates end in 2107; the 7-bit year would wrap */
		tm.tm_year = 207;
		tm.tm_mon = 11;
		tm.tm_mday = 31;
		tm.tm_hour = 23;
		tm.tm_min = 59;
		tm.tm_sec = 58;
	}
	if (tenms)
		*tenms = (uint8_t)((tm.tm_sec & 1) * 100);
	if (tz15)
		*tz15 = (int8_t)(tm.tm_gmtoff / 900);
	return (uint32_t)(tm.tm_year - 80) << 25 | (uint32_t)(tm.tm_mon + 1) << 21 |
	       (uint32_t)tm.tm_mday << 16 | (uint32_t)tm.tm_hour << 11 |
	       (uint32_t)tm.tm_min << 5 | (uint32_t)(tm.tm_sec / 2);
}

/* ------------------------------------------------------------------ */
/* Names                                                              */
/* ------------------------------------------------------------------ */

static bool valid_name(const uint16_t *u, size_t n)
{
	if (n == 0 || n > 255)
		return false;
	for (size_t i = 0; i < n; i++)
		if (u[i] < 0x20 || (u[i] < 128 && strchr("\"*/:<>?\\|", u[i])))
			return false;
	if (u[n - 1] == ' ' || u[n - 1] == '.')
		return false;
	if ((n == 1 && u[0] == '.') || (n == 2 && u[0] == '.' && u[1] == '.'))
		return false;
	return true;
}

static bool file_dir_or_journal(const node_t *c)
{
	return c->type == N_FILE || c->type == N_DIR ||
	       (c->type == N_SYS && is_journal_file(c->parent, c->name, false));
}

/* Child of 'dir' whose name equals u[0..n) case-insensitively (as
 * vol_find_path matches names). */
static uint32_t find_child(const vol_t *v, uint32_t dir, const uint16_t *u, size_t n)
{
	char u8[2048];
	size_t l = utf16_to_utf8(u, n, u8, sizeof u8);
	return vol_child_named(v, dir, u8, l, u, n, file_dir_or_journal);
}

static bool sfn_char(uint16_t c)
{
	return (c >= 'A' && c <= 'Z') || (c >= '0' && c <= '9') || strchr("!#$%&'()-@^_`{}~", c);
}

/* Basis 8.3 name.  *lossy: characters were dropped or replaced;
 * *exact: the long name is already a valid upper-case 8.3 name. */
static void sfn_basis(const uint16_t *u, size_t n, uint8_t out[11], bool *lossy, bool *exact)
{
	memset(out, ' ', 11);
	*lossy = false;
	*exact = true;
	size_t dot = n;
	for (size_t i = 0; i < n; i++)
		if (u[i] == '.')
			dot = i;
	if (dot == 0)
		dot = n; /* ".hidden": no extension */
	int bl = 0, el = 0;
	for (size_t i = 0; i < n; i++) {
		uint16_t c = u[i];
		bool ext = i > dot;
		if (i == dot)
			continue;
		if (c == ' ' || (c == '.' && !ext)) {
			*lossy = true;
			*exact = false;
			continue;
		}
		uint16_t uc = c >= 'a' && c <= 'z' ? (uint16_t)(c - 32) : c;
		if (uc != c)
			*exact = false;
		if (uc >= 128 || !sfn_char(uc)) {
			uc = '_';
			*lossy = true;
			*exact = false;
		}
		int *cnt = ext ? &el : &bl;
		if (*cnt < (ext ? 3 : 8)) {
			out[(ext ? 8 : 0) + (*cnt)++] = (uint8_t)uc;
		} else {
			*lossy = true;
			*exact = false;
		}
	}
	if (bl == 0) {
		out[0] = '_';
		*lossy = true;
		*exact = false;
	}
	if (out[0] == 0xE5)
		out[0] = 0x05;
}

static bool sfn_taken(const uint8_t *dirdata, uint64_t len, const uint8_t sfn[11])
{
	for (uint64_t o = 0; o + 32 <= len; o += 32) {
		const uint8_t *e = dirdata + o;
		if (e[0] == 0)
			break;
		if (e[0] == 0xE5 || (e[11] & 0x3F) == ATTR_LFN)
			continue;
		if (!memcmp(e, sfn, 11))
			return true;
	}
	return false;
}

/* ------------------------------------------------------------------ */
/* Entry building                                                     */
/* ------------------------------------------------------------------ */

typedef struct newent {
	uint8_t set[32 * 22];
	size_t len;
} newent_t;

/* nofat: mark the data contiguous (NoFatChain); its FAT chain is written anyway */
static void build_exfat(vol_t *v, newent_t *ne, const uint16_t *u, size_t n, uint32_t first,
			uint64_t size, time_t mtime, bool nofat)
{
	size_t nname = (n + 14) / 15, count = 2 + nname;
	uint8_t *f = ne->set;
	memset(f, 0, 32 * count);
	uint8_t tm_now, tm_m;
	int8_t tz, tz_m;
	uint32_t now = dos_stamp(time(NULL), &tm_now, &tz);
	uint32_t mod = dos_stamp(mtime, &tm_m, &tz_m);
	f[0] = EX_FILE;
	f[1] = (uint8_t)(count - 1);
	wr16(f + 4, ATTR_ARCHIVE);
	wr32(f + 8, now);
	wr32(f + 12, mod);
	wr32(f + 16, now);
	f[20] = tm_now;
	f[21] = tm_m;
	f[22] = f[24] = (uint8_t)(0x80 | (tz & 0x7F));
	f[23] = (uint8_t)(0x80 | (tz_m & 0x7F)); /* the offset in force at mtime */
	uint8_t *s = f + 32;
	s[0] = EX_STREAM;
	s[1] = (uint8_t)(EX_FLAG_ALLOC | (first && nofat ? EX_FLAG_NOFATCHAIN : 0));
	s[3] = (uint8_t)n;
	wr16(s + 4, exfat_name_hash(v, u, n));
	wr64(s + 8, size);
	wr32(s + 20, first);
	wr64(s + 24, size);
	for (size_t k = 0; k < nname; k++) {
		uint8_t *e = f + 64 + 32 * k;
		e[0] = EX_NAME;
		for (size_t i = 0; i < 15 && k * 15 + i < n; i++)
			wr16(e + 2 + 2 * i, u[k * 15 + i]);
	}
	wr16(f + 2, exfat_set_checksum(f, 32 * count));
	ne->len = 32 * count;
}

static void build_fat(vol_t *v, newent_t *ne, const uint16_t *u, size_t n, const uint8_t sfn[11],
		      bool lfn, uint32_t first, uint32_t size, time_t mtime)
{
	size_t nl = lfn ? (n + 12) / 13 : 0;
	uint8_t *p = ne->set;
	memset(p, 0, 32 * (nl + 1));
	uint8_t cks = sfn_checksum(sfn);
	for (size_t i = 0; i < nl; i++) {
		uint8_t *e = p + 32 * i;
		size_t ord = nl - i;
		e[0] = (uint8_t)(ord | (i == 0 ? 0x40 : 0));
		e[11] = ATTR_LFN;
		e[13] = cks;
		for (int k = 0; k < 13; k++) {
			size_t idx = (ord - 1) * 13 + (size_t)k;
			uint16_t ch = idx < n ? u[idx] : idx == n ? 0x0000 : 0xFFFF;
			wr16(e + lfn_pos[k], ch);
		}
	}
	uint8_t *e = p + 32 * nl;
	uint8_t tenth;
	uint32_t now = dos_stamp(time(NULL), &tenth, NULL), mod = dos_stamp(mtime, NULL, NULL);
	memcpy(e, sfn, 11);
	e[11] = ATTR_ARCHIVE;
	e[13] = tenth;
	wr16(e + 14, (uint16_t)now);
	wr16(e + 16, (uint16_t)(now >> 16));
	wr16(e + 18, (uint16_t)(now >> 16));
	wr16(e + 20, v->fs == FS_FAT32 ? (uint16_t)(first >> 16) : 0);
	wr16(e + 22, (uint16_t)mod);
	wr16(e + 24, (uint16_t)(mod >> 16));
	wr16(e + 26, (uint16_t)first);
	wr32(e + 28, size);
	ne->len = 32 * (nl + 1);
}

static void patch_copy(vol_t *v, uint8_t *b, size_t len, void *ctx)
{
	(void)v;
	memcpy(b, ((newent_t *)ctx)->set, len);
}

typedef struct repl {
	uint32_t first;
	uint64_t size;
	time_t mtime;
	bool size_only; /* exFAT directory growth: no timestamps */
	bool nofat;
} repl_t;

/* Rewrite an existing entry: new clusters, size and modification time. */
static void patch_replace(vol_t *v, uint8_t *e, size_t len, void *ctx)
{
	const repl_t *r = ctx;
	if (v->fs == FS_EXFAT) {
		uint8_t *s = e + 32;
		s[1] = (uint8_t)(EX_FLAG_ALLOC | (r->nofat ? EX_FLAG_NOFATCHAIN : 0));
		wr64(s + 8, r->size);
		wr32(s + 20, r->first);
		wr64(s + 24, r->size);
		if (!r->size_only) {
			uint8_t t10;
			int8_t tz;
			wr32(e + 12, dos_stamp(r->mtime, &t10, &tz));
			e[21] = t10;
			e[23] = (uint8_t)(0x80 | (tz & 0x7F));
		}
		wr16(e + 2, exfat_set_checksum(e, len));
	} else {
		uint32_t mod = dos_stamp(r->mtime, NULL, NULL);
		wr16(e + 20, v->fs == FS_FAT32 ? (uint16_t)(r->first >> 16) : 0);
		wr16(e + 22, (uint16_t)mod);
		wr16(e + 24, (uint16_t)(mod >> 16));
		wr16(e + 26, (uint16_t)r->first);
		wr32(e + 28, (uint32_t)r->size);
	}
}

/* ------------------------------------------------------------------ */
/* Directory slots and growth                                         */
/* ------------------------------------------------------------------ */

static int find_slots(vol_t *v, uint32_t dir, uint32_t count, uint64_t *out)
{
	uint8_t *data;
	uint64_t len;
	if (node_read_data(v, dir, &data, &len) < 0)
		return -1;
	uint32_t run = 0;
	bool ended = false;
	for (uint64_t o = 0; o + 32 <= len; o += 32) {
		const uint8_t *e = data + o;
		if (e[0] == 0)
			ended = true;
		bool fr = ended || (v->fs == FS_EXFAT ? !(e[0] & 0x80) : e[0] == 0xE5);
		run = fr ? run + 1 : 0;
		if (run == count) {
			*out = o + 32 - 32ull * count;
			free(data);
			return 0;
		}
	}
	free(data);
	return 1; /* no room */
}

static bool in_run(uint32_t c, run_t r)
{
	return c >= r.start && c - r.start < r.len;
}

/* The first free cluster after 'after' (wrapping around), outside 'keep'. */
static uint32_t free_near(const vol_t *v, uint32_t after, run_t keep)
{
	for (uint32_t c = after + 1; c < v->ncl + 2; c++)
		if (!cl_busy(v, c) && !in_run(c, keep))
			return c;
	for (uint32_t c = 2; c <= after && c < v->ncl + 2; c++)
		if (!cl_busy(v, c) && !in_run(c, keep))
			return c;
	return 0;
}

/* Start of the smallest free run of at least n clusters, not counting the
 * clusters in 'keep' (0 if there is none). */
static uint32_t best_fit(const vol_t *v, uint32_t n, run_t keep)
{
	run_t *fr;
	uint32_t nfr = free_runs(v, &fr, NULL), best = 0, blen = 0;
	for (uint32_t i = 0; i < nfr; i++) {
		uint32_t a = fr[i].start, b = a + fr[i].len;
		uint32_t part[2][2] = { { a, b }, { b, b } };
		if (keep.len) { /* the parts before and after 'keep' */
			part[0][1] = b < keep.start ? b : keep.start;
			part[1][0] = a > keep.start + keep.len ? a : keep.start + keep.len;
		}
		for (int p = 0; p < 2; p++) {
			uint32_t l = part[p][1] > part[p][0] ? part[p][1] - part[p][0] : 0;
			if (l && l >= n && (!best || l < blen)) {
				best = part[p][0];
				blen = l;
			}
		}
	}
	free(fr);
	return best;
}

/* The clusters set aside for a file of ncl clusters while a folder grows
 * ({0,0} if none fits): the end of the run best_fit gives the file, so the
 * folder can still grow in place into the start of that run. */
static run_t file_reserve(const vol_t *v, uint32_t ncl)
{
	uint32_t e = ncl ? best_fit(v, ncl, (run_t){ 0, 0 }) : 0;
	if (!e)
		return (run_t){ 0, 0 };
	while (cl_valid(v, e) && !cl_busy(v, e))
		e++;
	return (run_t){ e - ncl, ncl };
}

static int zero_clusters(vol_t *v, uint32_t c, uint32_t n)
{
	uint8_t *z = xcalloc(1, v->cs);
	int rc = 0;
	for (uint32_t i = 0; i < n && rc == 0; i++)
		rc = disk_write(v->d, cl_off(v, c + i), z, v->cs);
	free(z);
	return rc;
}

/* Link one zeroed cluster after the last one of directory 'dir', as a single
 * atomic commit.  An exFAT sub-directory's size lives in its own entry: it is
 * updated in the same commit, which also clears NoFatChain.  MV_OK, MV_ERR
 * or MV_FATAL (do_commit). */
static int grow_chain(vol_t *v, uint32_t dir, uint32_t last, run_t keep)
{
	node_t *d = &v->nodes[dir];
	commit_t c;
	memset(&c, 0, sizeof c);
	uint32_t nc = free_near(v, last, keep);
	if (!nc) {
		errcode("no_space");
		errmsg("no free cluster to grow the directory\n");
		return MV_ERR;
	}
	if (zero_clusters(v, nc, 1) < 0)
		return MV_ERR;
	vol_alloc(v, nc);
	fat_set(v, nc, fat_eoc(v));
	/* a NoFatChain folder's FAT chain is ignored until the commit */
	for (uint32_t k = 0; (d->flags & NF_NOFATCHAIN) && k < d->nclusters; k++)
		fat_set(v, d->ext[0].pstart + k,
			k + 1 < d->nclusters ? d->ext[0].pstart + k + 1 : fat_eoc(v));
	repl_t r = { d->ext[0].pstart, (uint64_t)(d->nclusters + 1) * v->cs, 0, true, false };
	if (fatlink_prepare(v, last, nc, &c) < 0 ||
	    (v->fs == FS_EXFAT && d->type != N_ROOT &&
	     dir_patch(v, d->parent, d->entry_off, 32u * d->nentries, patch_replace, &r, &c) < 0)) {
		commit_free(&c);
		return MV_ERR;
	}
	int cr = do_commit(v, &c, nc, 1, NULL, 0, NULL, 0);
	if (cr != MV_OK)
		return cr;
	fat_set(v, last, nc);
	d = &v->nodes[dir];
	d->flags &= (uint8_t)~NF_NOFATCHAIN;
	node_append(d, nc, 1);
	v->owner[nc - 2] = dir;
	d->size = d->valid = (uint64_t)d->nclusters * v->cs;
	return MV_OK;
}

/* Would one more cluster make directory d larger than its format allows? */
static bool dir_at_max(const vol_t *v, const node_t *d)
{
	return (uint64_t)(d->nclusters + 1) * v->cs > (v->fs == FS_EXFAT ? EXFAT_DIR_MAX : FAT_DIR_MAX);
}

/* Add one zeroed cluster to a directory, as a single atomic commit.  The
 * clusters in 'keep' (set aside for the file being copied) are not used,
 * except to grow an exFAT folder in place while the file fits elsewhere.
 * MV_OK, MV_STOPPED (while a moved folder was read back), MV_ERR or
 * MV_FATAL (do_commit). */
static int grow_dir(vol_t *v, uint32_t dir, run_t keep)
{
	node_t *d = &v->nodes[dir];
	commit_t c;
	memset(&c, 0, sizeof c);
	if (d->flags & NF_FIXEDROOT) {
		errcode("no_space");
		errmsg("the root directory of this FAT12/16 volume is full\n");
		return MV_ERR;
	}
	if (dir_at_max(v, d)) {
		errcode("no_space");
		errmsg("the folder is full (it has the largest size the file system allows)\n");
		return MV_ERR;
	}
	uint32_t last = node_cluster_at(d, d->nclusters - 1);

	if (v->fs != FS_EXFAT || d->type == N_ROOT)
		return grow_chain(v, dir, last, keep);

	/* exFAT sub-directory: its size lives in its own entry, so it is
	 * grown contiguously (in place or by relocating it) and the entry
	 * is updated in one commit.  With no room for that, it takes a
	 * cluster anywhere instead. */
	uint32_t n = d->nclusters, first, nold = 0, nvc = 0, vcap = 0;
	extent_t *old = NULL;
	vchunk_t *vc = NULL;
	/* --keep-chains: never set NoFatChain, but keep it where it already is */
	bool nofat = !v->keep_chains || (d->flags & NF_NOFATCHAIN);
	/* in place, the link of a folder that uses its FAT chain is part of
	 * the commit: written before it, a crash would leave the chain longer
	 * than the size in the entry */
	bool link = false;
	if (d->next == 1 && cl_valid(v, last + 1) && !cl_busy(v, last + 1) &&
	    (!in_run(last + 1, keep) || best_fit(v, keep.len, (run_t){ last + 1, 1 }) != 0)) {
		first = d->ext[0].pstart;
		if (zero_clusters(v, last + 1, 1) < 0)
			return MV_ERR;
		vol_alloc(v, last + 1);
		link = !(d->flags & NF_NOFATCHAIN);
	} else {
		first = best_fit(v, n + 1, keep);
		if (!first)
			return grow_chain(v, dir, last, keep);
		uint8_t *data;
		uint64_t len;
		if (node_read_data(v, dir, &data, &len) < 0)
			return MV_ERR;
		int r = disk_write(v->d, cl_off(v, first), data, (size_t)len);
		if (r == 0 && v->verify) { /* read back before the commit, as for file data */
			size_t chunk = io_chunk(v);
			for (uint64_t o = 0; o < len; o += chunk) {
				size_t l = len - o < chunk ? (size_t)(len - o) : chunk;
				vchunk_add(&vc, &nvc, &vcap, cl_off(v, first) + o, data + o, l);
			}
		}
		free(data);
		if (r < 0 || zero_clusters(v, first + n, 1) < 0) {
			free(vc);
			return MV_ERR;
		}
		for (uint32_t i = 0; i <= n; i++)
			vol_alloc(v, first + i);
		old = xmalloc((size_t)d->next * sizeof *old);
		for (uint32_t i = 0; i < d->next; i++)
			old[nold++] = d->ext[i];
	}
	for (uint32_t i = 0; i <= n; i++)
		if (!link || i != n - 1)
			fat_set(v, first + i, i < n ? first + i + 1 : fat_eoc(v));
	repl_t r = { first, (uint64_t)(n + 1) * v->cs, 0, true, nofat };
	if ((link && fatlink_prepare(v, last, last + 1, &c) < 0) ||
	    dir_patch(v, d->parent, d->entry_off, 32u * d->nentries, patch_replace, &r, &c) < 0) {
		commit_free(&c);
		free(old);
		free(vc);
		return MV_ERR;
	}
	int cr = do_commit(v, &c, first, n + 1, old, nold, vc, nvc);
	free(vc);
	if (cr != MV_OK) {
		free(old);
		return cr;
	}
	if (link) {
		fat_set(v, last, last + 1);
		fat_entry_clean(v, last);
	}
	d = &v->nodes[dir];
	for (uint32_t i = 0; i < nold; i++)
		for (uint32_t k = 0; k < old[i].len; k++) {
			v->owner[old[i].pstart + k - 2] = OWNER_NONE;
			vol_release(v, old[i].pstart + k);
		}
	free(old);
	d->next = 0;
	d->nclusters = 0;
	node_append(d, first, n + 1);
	for (uint32_t i = 0; i <= n; i++)
		v->owner[first + i - 2] = dir;
	if (nofat)
		d->flags |= NF_NOFATCHAIN;
	d->size = d->valid = (uint64_t)(n + 1) * v->cs;
	return MV_OK;
}

/* ------------------------------------------------------------------ */
/* copy                                                               */
/* ------------------------------------------------------------------ */

/* Best-fit contiguous free run for ncl clusters. */
static int pick_space(vol_t *v, uint64_t ncl, uint64_t size, uint32_t *first)
{
	char a[32], b[32], c[32];
	*first = 0;
	if (!ncl)
		return 0;
	uint32_t nfree = vol_free_count(v);
	if (ncl <= nfree)
		*first = best_fit(v, (uint32_t)ncl, (run_t){ 0, 0 });
	if (!*first) {
		uint32_t largest;
		free_runs(v, NULL, &largest);
		errcode("no_space");
		if (ncl > nfree) /* consolidating free space cannot help */
			errmsg("not enough free space for %s (largest free piece: %s, %s free in "
			       "all).\n       Free up some space on the volume first.\n",
			       human_size(size, a), human_size((uint64_t)largest * v->cs, b),
			       human_size((uint64_t)nfree * v->cs, c));
		else
			errmsg("no contiguous free space for %s (largest free piece: %s).\n"
			       "       Run 'xfdefrag defrag -c %s' to consolidate free space first.\n",
			       human_size(size, a), human_size((uint64_t)largest * v->cs, b),
			       v->d->spec);
		return -1;
	}
	return 0;
}

/* ------------------------------------------------------------------ */
/* The journal file on the volume                                     */
/* ------------------------------------------------------------------ */

static uint32_t journal_node(const vol_t *v)
{
	for (uint32_t i = 1; i < v->nnodes; i++) {
		const node_t *n = &v->nodes[i];
		if (n->type == N_SYS && is_journal_file(n->parent, n->name, false))
			/* a user's own system file of that name is not ours */
			return n->next && journal_header_at(v->d, cl_off(v, n->ext[0].pstart)) ? i : 0;
	}
	return 0;
}

bool journal_file_present(const vol_t *v)
{
	/* one journal_file_invalidate wiped (but left in place) records no run */
	uint32_t ni = journal_node(v);
	return ni && journal_header_valid_at(v->d, cl_off(v, v->nodes[ni].ext[0].pstart));
}

static void patch_delete(vol_t *v, uint8_t *e, size_t len, void *ctx)
{
	(void)ctx;
	for (size_t o = 0; o + 32 <= len; o += 32) {
		if (v->fs == FS_EXFAT)
			e[o] &= 0x7F; /* clear InUse */
		else
			e[o] = 0xE5;
	}
}

int journal_file_remove(vol_t *v)
{
	uint32_t ni = journal_node(v);
	if (!ni)
		return 0;
	node_t *n = &v->nodes[ni];
	uint64_t off = n->entry_off;
	size_t len = 32u * n->nentries;
	if (v->fs != FS_EXFAT) /* FAT: long-name entries come before the short one */
		off -= 32u * (n->nentries - 1u);
	commit_t c;
	memset(&c, 0, sizeof c);
	int r = MV_ERR;
	if (dir_patch(v, n->parent, off, len, patch_delete, NULL, &c) < 0 ||
	    (r = do_commit(v, &c, 0, 0, n->ext, n->next, NULL, 0)) != MV_OK) {
		commit_free(&c);
		return r;
	}
	if (v->j)
		journal_detach_disk(v->j);
	n = &v->nodes[ni];
	for (uint32_t i = 0; i < n->next; i++)
		for (uint32_t k = 0; k < n->ext[i].len; k++) {
			uint32_t cl = n->ext[i].pstart + k;
			if (cl_valid(v, cl) && v->owner[cl - 2] == ni) {
				v->owner[cl - 2] = OWNER_NONE;
				vol_release(v, cl);
			}
		}
	free(n->name);
	n->name = NULL;
	n->next = 0;
	n->nclusters = 0;
	n->size = n->valid = 0;
	return 0;
}

/* At the very end of the highest free run that can hold the journal (0 if
 * none can): the defragmenter fills free space from the start of the
 * volume, so the end is the space it is least likely to want.  The run it
 * lands in (or another one) must still leave 'keep' free clusters in one
 * piece for the largest file being defragmented (when no run is that large,
 * the largest one untouched). */
static uint32_t journal_space(const vol_t *v, uint32_t ncl, uint32_t keep)
{
	run_t *fr;
	uint32_t nfr = free_runs(v, &fr, NULL), big1 = 0, big2 = 0, bigi = UINT32_MAX;
	for (uint32_t i = 0; i < nfr; i++) {
		if (fr[i].len > big1) {
			big2 = big1;
			big1 = fr[i].len;
			bigi = i;
		} else if (fr[i].len > big2) {
			big2 = fr[i].len;
		}
	}
	uint32_t best = UINT32_MAX;
	for (uint32_t i = 0; i < nfr; i++) {
		if (fr[i].len < ncl)
			continue;
		uint32_t rest = i == bigi ? big2 : big1;
		if (fr[i].len - ncl > rest)
			rest = fr[i].len - ncl;
		if (rest < (keep < big1 ? keep : big1))
			continue;
		if (best == UINT32_MAX || fr[i].start > fr[best].start)
			best = i;
	}
	uint32_t first = best == UINT32_MAX ? 0 : fr[best].start + fr[best].len - ncl;
	free(fr);
	return first;
}

/* Whether journal file n, left in place, leaves the room journal_space asks
 * of a new one: counted against the largest free run there would be
 * without it. */
static bool journal_leaves_room(const vol_t *v, const node_t *n, uint32_t keep)
{
	uint32_t big, a = n->ext[0].pstart, b = a + n->nclusters;
	free_runs(v, NULL, &big);
	while (a > 2 && !cl_busy(v, a - 1))
		a--;
	while (cl_valid(v, b) && !cl_busy(v, b))
		b++;
	uint32_t without = b - a > big ? b - a : big;
	return big >= (keep < without ? keep : without);
}

int journal_file_invalidate(vol_t *v)
{
	/* else a crash before journal_file_setup rewrites it would leave recovery
	 * a dirty volume and this stale copy, which it takes for the current one */
	uint32_t ni = journal_node(v);
	if (!ni)
		return 0;
	uint8_t *z = xcalloc(1, 512); /* the magic stays: see journal_header_at */
	int r = disk_write(v->d, cl_off(v, v->nodes[ni].ext[0].pstart) + 8, z, 504) < 0 ||
			disk_sync(v->d) < 0 ? -1 : 0;
	free(z);
	return r;
}

/* journal_file_setup found no place for the copy on the volume: the run
 * goes on, but only this computer can recover it. */
static int host_journal_only(const char *why)
{
	warnmsg("keeping the recovery journal on this computer only (%s)\n", why);
	return 0;
}

int journal_file_setup(vol_t *v, uint32_t keep)
{
	journal_t *j = v->j;
	if (!j || v->fs == FS_FAT12 || v->d->dry_run)
		return 0;
	uint64_t want = v->vol_bytes / 128;
	if (want < ((uint64_t)256 << 10))
		want = (uint64_t)256 << 10;
	if (want > ((uint64_t)4 << 20))
		want = (uint64_t)4 << 20;
	uint32_t ncl = (uint32_t)((want + v->cs - 1) / v->cs);
	uint64_t cap = (uint64_t)ncl * v->cs;
	if (cap > JOURNAL_FILE_MAX) { /* huge clusters: one is enough */
		ncl = 1;
		cap = JOURNAL_FILE_MAX;
	}

	/* left over from an interrupted run that was recovered: reuse it */
	uint32_t ni = journal_node(v);
	if (ni) {
		node_t *n = &v->nodes[ni];
		if (n->next == 1 && n->size >= JOURNAL_FILE_MIN && n->size <= JOURNAL_FILE_MAX &&
		    journal_leaves_room(v, n, keep))
			return journal_attach_disk(j, v, cl_off(v, n->ext[0].pstart), (uint32_t)n->size) < 0 ||
				       journal_note_disk(j, true) < 0 ? MV_ERR : MV_OK;
		int r = journal_file_remove(v);
		if (r < 0)
			return r;
	}
	uint16_t u[16];
	size_t n = utf8_to_utf16(JOURNAL_FILE_NAME, u, 16);
	if (find_child(v, 0, u, n) != OWNER_NONE)
		return host_journal_only("the root folder already has an entry named "
					 JOURNAL_FILE_NAME);
	if ((uint64_t)vol_free_count(v) < 4ull * ncl)
		return host_journal_only("not enough free space on the volume");
	if (!journal_space(v, ncl, keep))
		return host_journal_only("no suitable free space on the volume");

	/* the directory entry's slot first: growing the root folder takes a
	 * cluster, which must not come out of the space chosen below, nor out
	 * of the 'keep' clusters set aside for the largest file */
	run_t kr = file_reserve(v, keep);
	uint32_t count = v->fs == FS_EXFAT ? 3 : 1;
	uint64_t slot;
	int fsr;
	while ((fsr = find_slots(v, 0, count, &slot)) == 1) {
		if ((v->nodes[0].flags & NF_FIXEDROOT) || dir_at_max(v, &v->nodes[0]))
			return host_journal_only("the root folder is full");
		/* a failure here may have left the step half done (on disk and
		 * in memory): stop, and let recovery finish it (the root grows
		 * by a FAT link only: nothing is read back, no MV_STOPPED) */
		int gr = grow_dir(v, 0, kr);
		if (gr != MV_OK)
			return gr == MV_FATAL ? MV_FATAL : MV_ERR;
	}
	if (fsr < 0)
		return MV_ERR;

	uint32_t first = journal_space(v, ncl, keep);
	if (!first)
		return host_journal_only("no suitable free space on the volume");

	for (uint32_t k = 0; k < ncl; k++) {
		vol_alloc(v, first + k);
		fat_set(v, first + k, k + 1 < ncl ? first + k + 1 : fat_eoc(v));
	}
	newent_t ne;
	if (v->fs == FS_EXFAT) {
		build_exfat(v, &ne, u, n, first, cap, time(NULL), !v->keep_chains);
		wr16(ne.set + 4, ATTR_ARCHIVE | ATTR_SYSTEM | ATTR_HIDDEN);
		wr16(ne.set + 2, exfat_set_checksum(ne.set, ne.len));
	} else {
		uint8_t sfn[11];
		memcpy(sfn, JOURNAL_FILE_SFN, 11);
		build_fat(v, &ne, u, n, sfn, false, first, (uint32_t)cap, time(NULL));
		ne.set[11] = ATTR_ARCHIVE | ATTR_SYSTEM | ATTR_HIDDEN;
	}
	/* Data before the entry, as for any file: the header goes into the
	 * clusters first, so the file never exists without a valid journal.
	 * The step itself is journaled like any other: if it is cut short,
	 * recovery frees the clusters again. */
	commit_t c;
	memset(&c, 0, sizeof c);
	int cr = MV_ERR;
	if (journal_attach_disk(j, v, cl_off(v, first), (uint32_t)cap) < 0 ||
	    dir_patch(v, 0, slot, ne.len, patch_copy, &ne, &c) < 0 ||
	    (cr = do_commit(v, &c, first, ncl, NULL, 0, NULL, 0)) != MV_OK) {
		journal_detach_disk(j);
		commit_free(&c);
		for (uint32_t k = 0; k < ncl; k++)
			vol_release(v, first + k);
		return cr;
	}
	ni = node_new(v, 0, N_SYS, JOURNAL_FILE_NAME);
	node_t *jn = &v->nodes[ni];
	jn->entry_off = slot;
	jn->nentries = (uint16_t)(ne.len / 32);
	jn->size = jn->valid = cap;
	if (v->fs == FS_EXFAT && !v->keep_chains)
		jn->flags |= NF_NOFATCHAIN;
	node_append(jn, first, ncl);
	for (uint32_t k = 0; k < ncl; k++)
		v->owner[first + k - 2] = ni;
	/* only now that the file exists (see journal_recover) */
	return journal_note_disk(j, true);
}

/* Something failed or was stopped after the volume may have been marked
 * dirty: keep the journal, and let recovery undo what was done and mark the
 * volume clean again.  MV_ERR, or MV_FATAL if that failed too, or
 * MV_UNRECOVERABLE if 'recover' cannot do it either (said already). */
static int recover_now(vol_t *v, journal_t *j, const char *jdir)
{
	v->j = NULL;
	journal_end(j, false);
	int r = journal_recover(v->d, jdir, false);
	if (r == JR_NEEDS_FSCK)
		return MV_UNRECOVERABLE;
	if (r < 0) {
		errcode("io");
		errmsg("automatic recovery failed; " NEEDS_RECOVER, v->d->spec);
		return MV_FATAL;
	}
	g_writing = 0;
	return MV_ERR;
}

/* A commit write failed (do_commit): keep the journal and leave the volume
 * to 'xfdefrag recover', as defrag does (main.c).  MV_FATAL. */
static int commit_failed(vol_t *v, journal_t *j)
{
	errcode("io");
	errmsg("failed while committing; " NEEDS_RECOVER, v->d->spec);
	v->j = NULL;
	journal_end(j, false);
	return MV_FATAL;
}

int journal_start(vol_t *v, journal_t *j, const char *jdir, bool on_volume, uint32_t keep)
{
	if (journal_begin(j, v, jdir) < 0)
		return MV_ERR;
	g_writing = 1;
	g_changed = 1;
	if (journal_file_invalidate(v) < 0) {
		/* the volume was not marked dirty yet: nothing to recover */
		g_writing = 0;
		v->j = NULL;
		journal_end(j, true);
		return MV_ERR;
	}
	if (vol_set_dirty(v, true) < 0 || disk_sync(v->d) < 0) {
		if (!v->was_dirty && !vol_dirty_mark_written(v)) {
			/* the mark never reached the disk: nothing to recover */
			g_writing = 0;
			v->j = NULL;
			journal_end(j, true);
			return MV_ERR;
		}
		return recover_now(v, j, jdir);
	}
	int r = on_volume ? journal_file_setup(v, keep) : MV_OK;
	if (r == MV_FATAL)
		return commit_failed(v, j);
	if (r < 0) {
		errcode("journal");
		errmsg("could not set up the recovery journal on the volume\n");
		return recover_now(v, j, jdir);
	}
	return MV_OK;
}

int journal_finish(vol_t *v, journal_t *j)
{
	int rc = MV_OK;
	/* the journal here stops claiming a copy on the drive before that copy
	 * goes: cut off after its removal, recovery must still accept it */
	if (vol_flush(v) < 0 || disk_sync(v->d) < 0 || journal_note_disk(j, false) < 0 ||
	    journal_file_remove(v) < 0 ||
	    vol_flush(v) < 0 || disk_sync(v->d) < 0 ||
	    vol_mark_clean(v, v->was_dirty) < 0 || disk_sync(v->d) < 0) {
		errcode("io");
		errmsg("could not finish writing; " NEEDS_RECOVER, v->d->spec);
		rc = MV_FATAL;
	}
	v->j = NULL;
	journal_end(j, rc == MV_OK);
	if (rc == MV_OK)
		g_writing = 0;
	return rc;
}

/* ------------------------------------------------------------------ */
/* copy                                                               */
/* ------------------------------------------------------------------ */

static void copy_event(const char *src, const char *dst, uint64_t size, uint32_t first,
		       uint32_t ncl, bool replace, bool dry_run)
{
	if (!g_json)
		return;
	json_begin("copy");
	json_str("source", src);
	json_str("dest", dst);
	json_u64("size", size);
	json_u64("first_cluster", ncl ? first : 0);
	json_u64("clusters", ncl);
	json_bool("replace", replace);
	json_bool("dry_run", dry_run);
	json_end();
}

static void copy_progress(uint64_t done, uint64_t size, double elapsed)
{
	json_begin("progress");
	json_str("phase", "copy");
	json_u64("bytes_copied", done);
	json_u64("bytes_total", size);
	json_num("elapsed", elapsed);
	json_bool("stopping", g_stop != 0);
	json_end();
}

int copy_into(vol_t *v, const char *src, const char *dst_path, bool dry_run, bool overwrite,
	      const char *jdir)
{
	char a[32];
	int sfd = open(src, O_RDONLY | O_NONBLOCK | O_CLOEXEC);
	if (sfd < 0) {
		errcode(errno == ENOENT || errno == ENOTDIR ? "no_such_file"
			: errno == EACCES || errno == EPERM ? "source_permission" : "source_io");
		errmsg("%s: %s\n", src, strerror(errno));
		return MV_ERR;
	}
	struct stat st;
	if (fstat(sfd, &st) < 0) {
		errcode("source_io");
		errmsg("%s: %s\n", src, strerror(errno));
		close(sfd);
		return MV_ERR;
	}
	if (!S_ISREG(st.st_mode)) {
		errcode("no_such_file");
		errmsg("%s: not a regular file\n", src);
		close(sfd);
		return MV_ERR;
	}
	uint64_t size = (uint64_t)st.st_size;
	if (v->fs != FS_EXFAT && size > 0xFFFFFFFFull) {
		errcode("too_large");
		errmsg("%s is larger than 4 GiB, the limit for FAT; use exFAT\n", src);
		close(sfd);
		return MV_ERR;
	}

	/* destination: parent folder and name; a folder (or a path ending in
	 * '/') keeps the source file's name */
	char path[2048];
	bool too_long = snprintf(path, sizeof path, "%s", dst_path) >= (int)sizeof path;
	size_t pl = strlen(path);
	bool folder = pl && path[pl - 1] == '/';
	while (pl > 1 && path[pl - 1] == '/')
		path[--pl] = 0;
	uint32_t dir;
	int fr = folder ? -1 : vol_find_path(v, path, &dir);
	if (fr == 0)
		folder = v->nodes[dir].type == N_DIR || v->nodes[dir].type == N_ROOT;
	if (folder) {
		const char *base = strrchr(src, '/');
		too_long |= snprintf(path + pl, sizeof path - pl, "%s%s", pl > 1 ? "/" : "",
				     base ? base + 1 : src) >= (int)(sizeof path - pl);
		dst_path = path;
	}
	if (too_long) {
		errcode("invalid_name");
		errmsg("destination path too long\n");
		close(sfd);
		return MV_ERR;
	}
	char *slash = strrchr(path, '/');
	const char *name = slash ? slash + 1 : path;
	char parent[2048];
	snprintf(parent, sizeof parent, "%.*s", slash ? (int)(slash - path) : 0, path);
	uint16_t u[600];
	size_t n = utf8_to_utf16(name, u, 600);
	if (!valid_name(u, n)) {
		errcode("invalid_name");
		errmsg("'%s' is not a valid file name on FAT/exFAT\n", name);
		close(sfd);
		return MV_ERR;
	}
	fr = vol_find_path(v, parent[0] ? parent : "/", &dir);
	if (fr < 0 || (v->nodes[dir].type != N_DIR && v->nodes[dir].type != N_ROOT)) {
		errcode("no_such_file");
		errmsg("folder '%s' does not exist on the volume\n", parent[0] ? parent : "/");
		close(sfd);
		return MV_ERR;
	}
	uint32_t existing = find_child(v, dir, u, n);
	if (existing != OWNER_NONE) {
		if (v->nodes[existing].type == N_DIR) {
			errcode("exists");
			errmsg("%s is a folder on the volume\n", dst_path);
			close(sfd);
			return MV_ERR;
		}
		if (v->nodes[existing].type == N_SYS) {
			errcode("exists");
			errmsg("%s is XFDefrag's recovery journal; choose another name\n", dst_path);
			close(sfd);
			return MV_ERR;
		}
		if (!overwrite) {
			errcode("exists");
			errmsg("%s already exists on the volume (use --overwrite to replace it)\n",
			       dst_path);
			close(sfd);
			return MV_ERR;
		}
	}

	/* 64 bits: an exFAT file can need more clusters than a uint32_t holds */
	uint64_t ncl64 = (size + v->cs - 1) / v->cs;
	uint32_t first = 0;
	if (pick_space(v, ncl64, size, &first) < 0) {
		close(sfd);
		return MV_ERR;
	}
	uint32_t ncl = (uint32_t)ncl64; /* pick_space checked it fits in the free space */
	if (dry_run) {
		copy_event(src, dst_path, size, first, ncl, existing != OWNER_NONE, true);
		msg("Would copy %s (%s) to %s as one piece at clusters %u-%u.\n", src,
		    human_size(size, a), dst_path, first, ncl ? first + ncl - 1 : 0);
		close(sfd);
		return MV_OK;
	}

	if (g_stop) { /* before the volume is touched */
		msg(NOTHING_MORE_CHANGED("Stopped"));
		close(sfd);
		return MV_STOPPED;
	}
	journal_t j;
	/* a file copied to the journal's own name: keep the journal on the host only,
	 * so the root never holds two entries of that name */
	bool own_name = dir == 0 && is_journal_file(0, name, false);
	int jr = journal_start(v, &j, jdir, !own_name, ncl);
	if (jr != MV_OK) {
		close(sfd);
		return jr;
	}
	int rc = MV_ERR;
	bool stopped = false;
	commit_t c;
	memset(&c, 0, sizeof c);
	newent_t ne;
	uint64_t slot = 0;

	/* 1. a place for the directory entry (may grow the folder first) */
	if (existing == OWNER_NONE) {
		uint8_t sfn[11];
		bool lfn = true;
		uint32_t count;
		if (v->fs == FS_EXFAT) {
			count = 2 + (uint32_t)((n + 14) / 15);
		} else {
			/* 8.3 alias: the name itself if it is a free upper-case 8.3
			 * name, else NAME~N.EXT with the first free N */
			uint8_t *cur;
			uint64_t clen;
			if (node_read_data(v, dir, &cur, &clen) < 0)
				goto out;
			bool lossy, exact;
			uint8_t basis[11];
			sfn_basis(u, n, basis, &lossy, &exact);
			memcpy(sfn, basis, 11);
			lfn = !exact || sfn_taken(cur, clen, sfn);
			for (int k = 1; lfn && (lossy || sfn_taken(cur, clen, sfn)); k++) {
				char tail[12];
				int tl = snprintf(tail, sizeof tail, "~%d", k);
				int bl = 8;
				while (bl > 0 && basis[bl - 1] == ' ')
					bl--;
				if (bl > 8 - tl)
					bl = 8 - tl;
				memset(sfn, ' ', 8);
				memcpy(sfn, basis, (size_t)bl);
				memcpy(sfn + bl, tail, (size_t)tl);
				lossy = false;
				if (k > 999999) {
					free(cur);
					errcode("exists");
					errmsg("cannot generate a unique short name\n");
					goto out;
				}
			}
			free(cur);
			count = (lfn ? (uint32_t)((n + 12) / 13) : 0) + 1;
		}
		/* growing the folder must not take the space the file will need */
		run_t keep = file_reserve(v, ncl);
		int fs;
		while ((fs = find_slots(v, dir, count, &slot)) == 1) {
			int gr = grow_dir(v, dir, keep);
			if (gr == MV_STOPPED) {
				msg("\nStopped; the file was not copied.\n");
				stopped = true;
			}
			if (gr != MV_OK) {
				if (gr == MV_FATAL)
					rc = MV_FATAL;
				goto out;
			}
			keep = file_reserve(v, ncl);
		}
		if (fs < 0 || pick_space(v, ncl, size, &first) < 0)
			goto out;
		if (v->fs == FS_EXFAT) {
			build_exfat(v, &ne, u, n, first, size, st.st_mtime, !v->keep_chains);
		} else {
			build_fat(v, &ne, u, n, sfn, lfn, first, (uint32_t)size, st.st_mtime);
		}
		if (dir_patch(v, dir, slot, ne.len, patch_copy, &ne, &c) < 0)
			goto out;
	} else {
		if (pick_space(v, ncl, size, &first) < 0)
			goto out;
		node_t *e = &v->nodes[existing];
		repl_t r = { first, size, st.st_mtime, false,
			     v->fs == FS_EXFAT && ncl > 0 && !v->keep_chains };
		if (dir_patch(v, e->parent, e->entry_off, 32u * (v->fs == FS_EXFAT ? e->nentries : 1),
			      patch_replace, &r, &c) < 0)
			goto out;
	}

	copy_event(src, dst_path, size, first, ncl, existing != OWNER_NONE, false);
	msg("Copying %s (%s) to %s at clusters %u-%u (one piece)\n", src, human_size(size, a),
	    dst_path, first, ncl ? first + ncl - 1 : 0);

	/* 2. journal, then the data */
	const node_t *ex = existing != OWNER_NONE ? &v->nodes[existing] : NULL;
	if (journal_log(&j, &c, first, ncl, ex ? ex->ext : NULL, ex ? ex->next : 0) < 0)
		goto out;
	{
		size_t chunk = io_chunk(v);
		uint8_t *buf = xmalloc_aligned(chunk);
		uint64_t done = 0;
		vchunk_t *vc = NULL;
		uint32_t nvc = 0, vcap = 0;
		bool tty = !g_json && isatty(STDERR_FILENO) && !g_quiet;
		double t0 = now_seconds(), last = 0;
		while (done < size) {
			if (g_json && (done == 0 || now_seconds() - last >= 0.25)) {
				last = now_seconds();
				copy_progress(done, size, last - t0);
			}
			if (g_stop) {
				free(buf);
				free(vc);
				msg("\nStopped; the file was not copied.\n");
				stopped = true;
				goto out;
			}
			size_t want = size - done < chunk ? (size_t)(size - done) : chunk;
			size_t got = 0;
			while (got < want) {
				ssize_t r = pread(sfd, buf + got, want - got, (off_t)(done + got));
				if (r < 0 && errno == EINTR)
					continue;
				if (r <= 0) {
					errcode("source_io");
					errmsg("reading %s: %s\n", src,
					       r < 0 ? strerror(errno) : "the file shrank during the copy");
					free(buf);
					free(vc);
					goto out;
				}
				got += (size_t)r;
			}
			size_t wl = (got + v->cs - 1) / v->cs * v->cs;
			memset(buf + got, 0, wl - got);
			if (disk_write(v->d, cl_off(v, first) + done, buf, wl) < 0) {
				free(buf);
				free(vc);
				goto out;
			}
			if (v->verify)
				vchunk_add(&vc, &nvc, &vcap, cl_off(v, first) + done, buf, wl);
			done += got;
			if (tty)
				fprintf(stderr, "\r  %3d%%  %s", (int)(done * 100 / size),
					human_size(done, a));
		}
		if (tty && size)
			fputc('\n', stderr);
		free(buf);
		if (g_json)
			copy_progress(done, size, now_seconds() - t0);
		for (uint32_t k = 0; k < ncl; k++) {
			vol_alloc(v, first + k);
			fat_set(v, first + k, k + 1 < ncl ? first + k + 1 : fat_eoc(v));
		}
		int vr = vol_flush(v) < 0 || disk_sync(v->d) < 0 ? MV_ERR
			 : v->verify ? verify_chunks(v, vc, nvc) : MV_OK; /* read back */
		free(vc);
		if (vr == MV_STOPPED) {
			msg("\nStopped; the file was not copied.\n");
			stopped = true;
		}
		if (vr != MV_OK)
			goto out;
	}

	/* 3. commit: the entry now points at the data */
	if (commit_write(v, &c) < 0 || disk_sync(v->d) < 0) {
		rc = MV_FATAL;
		goto out;
	}
	if (existing != OWNER_NONE) {
		node_t *e = &v->nodes[existing];
		for (uint32_t i = 0; i < e->next; i++)
			for (uint32_t k = 0; k < e->ext[i].len; k++)
				vol_release(v, e->ext[i].pstart + k);
	}
	rc = MV_OK;
out:
	commit_free(&c);
	close(sfd);
	/* on failure the newly allocated clusters (if any) are released again
	 * by recovery; on success old clusters are freed here */
	if (rc == MV_OK) {
		if (journal_finish(v, &j) != MV_OK)
			return MV_FATAL;
		msg("Done: %s is in one piece.\n", dst_path);
		return MV_OK;
	}
	if (rc == MV_FATAL)
		return commit_failed(v, &j);
	/* undo in-memory allocations and finish cleanly via recovery */
	rc = recover_now(v, &j, jdir);
	return rc == MV_ERR && stopped ? MV_STOPPED : rc;
}
