/* SPDX-License-Identifier: MIT
 *
 * The defragmentation engine.
 *
 * The only primitive that changes file data placement is move_range(): it
 * moves a run of a file's logical clusters to a contiguous run of free
 * clusters in a crash-safe way:
 *
 *   1. journal the intent (on the host)
 *   2. copy the data, write the new FAT chain, mark the clusters allocated
 *   3. barrier (device cache flush); optionally read back and compare
 *   4. commit: one directory entry or FAT entry now points at the copy
 *   5. barrier
 *   6. release the old clusters (written lazily with the next step)
 *
 * Before step 4 the old data is untouched and referenced; after it the new
 * copy is.  An interruption at any point leaves every file intact.
 *
 * On top of that primitive the planner:
 *   - places each fragmented file into the cheapest window that holds only
 *     free clusters and the file's own clusters (keeping pieces that are
 *     already in the right place where that saves copying);
 *   - if no such window exists, moves other files' clusters out of the
 *     cheapest one: pieces of fragmented files piece by piece, files in one
 *     piece only whole (never fragmenting them);
 *   - with -c, after defragmenting, packs files that are in one piece into
 *     gaps lower down ("consolidation").
 */
#include "xfdefrag.h"

#include <stdlib.h>
#include <string.h>

#define NF_PINNED 0x10 /* defragmented in this run; do not disturb */

#define PENALTY   ((uint64_t)1 << 20) /* cost of one commit, in bytes copied */

/* ------------------------------------------------------------------ */
/* Bit helpers                                                        */
/* ------------------------------------------------------------------ */

/* First index in [from, limit) whose bit equals want (or limit). */
static uint32_t find_bit(const uint64_t *b, uint32_t from, uint32_t limit, bool want)
{
	while (from < limit) {
		uint64_t w = b[from >> 6];
		if (!want)
			w = ~w;
		w &= ~0ULL << (from & 63);
		if (w) {
			uint32_t r = (from & ~63u) + (uint32_t)__builtin_ctzll(w);
			return r < limit ? r : limit;
		}
		from = (from & ~63u) + 64;
	}
	return limit;
}

uint32_t free_runs(const vol_t *v, run_t **out, uint32_t *largest)
{
	run_t *r = NULL;
	uint32_t n = 0, cap = 0, big = 0, i = 0;
	while (i < v->ncl) {
		uint32_t s = find_bit(v->busy, i, v->ncl, false);
		if (s >= v->ncl)
			break;
		uint32_t e = find_bit(v->busy, s, v->ncl, true);
		if (out) {
			if (n == cap) {
				cap = cap ? cap * 2 : 64;
				r = xrealloc(r, (size_t)cap * sizeof *r);
			}
			r[n].start = s + 2;
			r[n].len = e - s;
		}
		if (e - s > big)
			big = e - s;
		n++;
		i = e;
	}
	if (out)
		*out = r;
	if (largest)
		*largest = big;
	return n;
}

bool node_needs_flag(const vol_t *v, const node_t *n)
{
	return v->fs == FS_EXFAT && (n->flags & NF_MOVABLE) && n->next == 1 &&
	       !(n->flags & NF_NOFATCHAIN);
}

static void ui(vol_t *v, int ev, uint32_t start, uint32_t len)
{
	if (v->ui)
		v->ui(v, ev, start, len);
}

/* ------------------------------------------------------------------ */
/* Data copy and verification                                         */
/* ------------------------------------------------------------------ */

/* The data copy buffer, large enough for io_chunk(v) bytes. */
static uint8_t *chunk_buf(vol_t *v)
{
	size_t chunk = io_chunk(v);
	if (v->iobuf_sz < chunk) {
		free(v->iobuf);
		v->iobuf = xmalloc_aligned(chunk);
		v->iobuf_sz = chunk;
	}
	return v->iobuf;
}

static int copy_data(vol_t *v, uint32_t ni, const extent_t *old, uint32_t nold, uint32_t lidx,
		     uint32_t dst, vchunk_t **vcp, uint32_t *nvcp)
{
	const node_t *f = &v->nodes[ni];
	uint64_t valid_cl = (f->valid + v->cs - 1) / v->cs;
	size_t chunk = io_chunk(v);
	uint8_t *iobuf = chunk_buf(v);
	vchunk_t *vc = NULL;
	uint32_t nvc = 0, cap = 0;
	for (uint32_t i = 0; i < nold; i++) {
		uint32_t L = old[i].lstart, len = old[i].len;
		if (L >= valid_cl)
			continue; /* beyond the valid data: contents are undefined */
		if (L + (uint64_t)len > valid_cl)
			len = (uint32_t)(valid_cl - L);
		uint32_t sc = old[i].pstart, dc = dst + (L - lidx);
		uint32_t left = len;
		while (left) {
			if (g_stop) {
				free(vc);
				return MV_STOPPED;
			}
			uint32_t k = (uint32_t)(chunk / v->cs);
			if (k > left)
				k = left;
			size_t bytes = (size_t)k * v->cs;
			ui(v, EV_READ, sc, k);
			if (disk_read(v->d, cl_off(v, sc), iobuf, bytes) < 0) {
				free(vc);
				return MV_ERR;
			}
			ui(v, EV_WRITE, dc, k);
			if (disk_write(v->d, cl_off(v, dc), iobuf, bytes) < 0) {
				free(vc);
				return MV_ERR;
			}
			if (v->verify) {
				if (nvc == cap) {
					cap = cap ? cap * 2 : 16;
					vc = xrealloc(vc, (size_t)cap * sizeof *vc);
				}
				vc[nvc].off = cl_off(v, dc);
				vc[nvc].len = bytes;
				vc[nvc].h = hash64(iobuf, bytes, 0);
				nvc++;
			}
			if (v->stats)
				v->stats->bytes_copied += bytes;
			sc += k;
			dc += k;
			left -= k;
		}
	}
	*vcp = vc;
	*nvcp = nvc;
	return MV_OK;
}

int verify_chunks(vol_t *v, const vchunk_t *vc, uint32_t nvc)
{
	uint8_t *iobuf = chunk_buf(v);
	for (uint32_t i = 0; i < nvc; i++) {
		if (g_stop)
			return MV_STOPPED; /* the step is rolled back; nothing changes */
		disk_drop_cache(v->d, vc[i].off, vc[i].len);
		if (disk_read(v->d, vc[i].off, iobuf, vc[i].len) < 0)
			return MV_ERR;
		if (hash64(iobuf, vc[i].len, 0) != vc[i].h) {
			errcode("io");
			errmsg("verification failed: data read back from offset %llu differs from what "
			       "was written.\n       The drive may be failing; nothing was changed for "
			       "this file.\n", (unsigned long long)vc[i].off);
			return MV_ERR;
		}
	}
	return MV_OK;
}

/* ------------------------------------------------------------------ */
/* Atomic operations                                                  */
/* ------------------------------------------------------------------ */

static void fat_entry_clean(vol_t *v, uint32_t c)
{
	size_t off, w;
	switch (v->fs) {
	case FS_EXFAT:
	case FS_FAT32: off = (size_t)c * 4; w = 4; break;
	case FS_FAT16: off = (size_t)c * 2; w = 2; break;
	default: off = (size_t)c + c / 2; w = 2; break;
	}
	for (size_t s = off / v->ss; s <= (off + w - 1) / v->ss; s++)
		v->fat_dirty[s] = 0;
}

static int maybe_checkpoint(vol_t *v)
{
	if (!v->j || !journal_wants_checkpoint(v->j))
		return 0;
	if (vol_flush(v) < 0 || disk_sync(v->d) < 0)
		return -1;
	return journal_checkpoint(v->j);
}

/* exFAT: switch a contiguous file between "NoFatChain" and FAT-chain mode.
 * The FAT chain is always written first, so either state is valid. */
static int set_chain_mode(vol_t *v, uint32_t ni, bool nofat)
{
	node_t *f = &v->nodes[ni];
	if (f->next != 1) {
		errmsg("internal error: changing the chain mode of a file in %u pieces\n", f->next);
		return MV_ERR;
	}
	uint32_t first = f->ext[0].pstart, n = f->nclusters;
	for (uint32_t k = 0; k < n; k++)
		fat_set(v, first + k, k + 1 < n ? first + k + 1 : fat_eoc(v));
	if (!v->d->dry_run) {
		commit_t c;
		memset(&c, 0, sizeof c);
		if (vol_flush(v) < 0 || disk_sync(v->d) < 0)
			return MV_ERR;
		if (dirent_prepare(v, ni, first, nofat, &c) < 0) {
			commit_free(&c);
			return MV_ERR;
		}
		if (v->j && journal_log(v->j, &c, 0, 0, NULL, 0) < 0) {
			commit_free(&c);
			return MV_ERR;
		}
		if (commit_write(v, &c) < 0 || disk_sync(v->d) < 0) {
			commit_free(&c);
			return MV_FATAL;
		}
		commit_free(&c);
	}
	if (nofat)
		f->flags |= NF_NOFATCHAIN;
	else
		f->flags &= (uint8_t)~NF_NOFATCHAIN;
	if (maybe_checkpoint(v) < 0)
		return MV_FATAL;
	return MV_OK;
}

int move_range(vol_t *v, uint32_t ni, uint32_t lidx, uint32_t n, uint32_t dst)
{
	disk_t *d = v->d;
	node_t *f = &v->nodes[ni];
	if (!n || lidx + n > f->nclusters || !(f->flags & NF_MOVABLE)) {
		errmsg("internal error: invalid move of clusters %u+%u of a file of %u\n", lidx, n,
		       f->nclusters);
		return MV_ERR;
	}
	for (uint32_t k = 0; k < n; k++) {
		if (!cl_valid(v, dst + k) || cl_busy(v, dst + k)) {
			errmsg("internal error: destination cluster %u is not free\n", dst + k);
			return MV_ERR;
		}
	}
	bool whole = lidx == 0 && n == f->nclusters;
	if (g_verbose >= 2) {
		char *p = node_path(v, ni);
		vmsg("  move %s: clusters %u..%u (%u) -> %u\n", p, lidx, lidx + n - 1, n, dst);
		free(p);
	}
	if (v->fs == FS_EXFAT && (f->flags & NF_NOFATCHAIN) && !whole) {
		int r = set_chain_mode(v, ni, false);
		if (r != MV_OK)
			return r;
		f = &v->nodes[ni];
	}

	/* the physical pieces being moved, in logical order */
	extent_t *old = xmalloc(((size_t)f->next + 1) * sizeof *old);
	uint32_t nold = 0;
	{
		int i = node_find_extent(f, lidx);
		uint32_t L = lidx, end = lidx + n;
		while (L < end && i >= 0 && (uint32_t)i < f->next) {
			const extent_t *e = &f->ext[i];
			uint32_t o = L - e->lstart;
			uint32_t len = e->len - o < end - L ? e->len - o : end - L;
			old[nold].lstart = L;
			old[nold].pstart = e->pstart + o;
			old[nold].len = len;
			nold++;
			L += len;
			i++;
		}
	}
	uint32_t next = lidx + n < f->nclusters ? node_cluster_at(f, lidx + n) : fat_eoc(v);
	uint32_t prev = lidx ? node_cluster_at(f, lidx - 1) : 0;
	/* --keep-chains: never set NoFatChain, but keep it where it already is */
	bool nofat = v->fs == FS_EXFAT && whole && (!v->keep_chains || (f->flags & NF_NOFATCHAIN));

	for (uint32_t k = 0; k < n; k++) {
		vol_alloc(v, dst + k);
		fat_set(v, dst + k, k + 1 < n ? dst + k + 1 : next);
	}

	commit_t c;
	memset(&c, 0, sizeof c);
	vchunk_t *vc = NULL;
	uint32_t nvc = 0;
	int rc = MV_ERR;
	if (!d->dry_run) {
		int pr = lidx == 0 ? dirent_prepare(v, ni, dst, nofat, &c)
				   : fatlink_prepare(v, prev, dst, &c);
		if (pr < 0)
			goto rollback;
		if (v->j && journal_log(v->j, &c, dst, n, old, nold) < 0)
			goto rollback;
		rc = copy_data(v, ni, old, nold, lidx, dst, &vc, &nvc);
		if (rc != MV_OK)
			goto rollback;
		rc = MV_ERR;
		if (vol_flush(v) < 0 || disk_sync(d) < 0)
			goto rollback;
		if (v->verify && (rc = verify_chunks(v, vc, nvc)) != MV_OK)
			goto rollback;
		if (commit_write(v, &c) < 0 || disk_sync(d) < 0) {
			rc = MV_FATAL; /* the caller says what to do */
			goto out;
		}
	} else if (v->stats) {
		for (uint32_t i = 0; i < nold; i++)
			v->stats->bytes_copied += (uint64_t)old[i].len * v->cs;
	}

	/* the commit is on disk: update the in-memory model to match */
	if (lidx == 0) {
		if (nofat)
			f->flags |= NF_NOFATCHAIN;
		else
			f->flags &= (uint8_t)~NF_NOFATCHAIN;
	} else {
		fat_set(v, prev, dst);
		if (!d->dry_run)
			fat_entry_clean(v, prev);
	}
	node_replace(f, lidx, n, dst);
	for (uint32_t k = 0; k < n; k++)
		v->owner[dst + k - 2] = ni;
	for (uint32_t i = 0; i < nold; i++) {
		for (uint32_t k = 0; k < old[i].len; k++) {
			uint32_t cl = old[i].pstart + k;
			v->owner[cl - 2] = OWNER_NONE;
			vol_release(v, cl);
		}
	}
	ui(v, EV_DONE, dst, n);
	if (v->stats)
		v->stats->moves++;
	rc = maybe_checkpoint(v) < 0 ? MV_FATAL : MV_OK;
	goto out;

rollback:
	for (uint32_t k = 0; k < n; k++)
		vol_release(v, dst + k);
	ui(v, EV_DONE, dst, n);
out:
	commit_free(&c);
	free(old);
	free(vc);
	return rc;
}

/* ------------------------------------------------------------------ */
/* Planning                                                           */
/* ------------------------------------------------------------------ */

#define INF UINT64_MAX

typedef struct planner {
	vol_t *v;
	uint32_t *seen; /* per node: generation mark used while costing a window */
	uint32_t gen;
	uint32_t *rq;   /* nodes fragmented by evictions, to be fixed afterwards */
	uint32_t nrq, caprq;
	bool relax;     /* second chance: finished files may be moved, but only whole */
	uint32_t whole_limit; /* contiguous files larger than this cannot be moved whole */
} planner_t;

static void requeue(planner_t *P, uint32_t ni)
{
	for (uint32_t i = 0; i < P->nrq; i++)
		if (P->rq[i] == ni)
			return;
	if (P->nrq == P->caprq) {
		P->caprq = P->caprq ? P->caprq * 2 : 16;
		P->rq = xrealloc(P->rq, (size_t)P->caprq * sizeof *P->rq);
	}
	P->rq[P->nrq++] = ni;
}

/* Does piece e, when moved to target t, overlap its own current location?
 * Returns the shift (0 if no overlap). */
static uint32_t self_shift(const extent_t *e, uint32_t t)
{
	uint32_t a0 = e->pstart, a1 = e->pstart + e->len, b0 = t, b1 = t + e->len;
	if (a0 < b1 && b0 < a1 && a0 != b0)
		return a0 > b0 ? a0 - b0 : b0 - a0;
	return 0;
}

/* Cost of getting f's own clusters into window s: data copied plus commits.
 * A piece that has to shift by a small amount either slides (one commit
 * per shift) or hops out and back (twice the copying); take the cheaper. */
static uint64_t self_cost(const vol_t *v, const node_t *f, uint32_t s)
{
	uint64_t cost = 0;
	bool group = false;
	for (uint32_t i = 0; i < f->next; i++) {
		const extent_t *e = &f->ext[i];
		uint32_t t = s + e->lstart;
		if (t == e->pstart) {
			group = false;
			continue;
		}
		cost += (uint64_t)e->len * v->cs;
		uint32_t g = self_shift(e, t);
		if (g) {
			uint64_t slide = ((uint64_t)e->len + g - 1) / g * PENALTY;
			uint64_t hop = (uint64_t)e->len * v->cs + 2 * PENALTY;
			cost += slide < hop ? slide : hop;
			group = false;
		} else if (!group) {
			cost += PENALTY;
			group = true;
		}
	}
	return cost;
}

/* Cost of making f contiguous at [s, s+n).  Other files' clusters in the
 * window must be moved out: a contiguous file is moved whole (cost: its
 * size), pieces of fragmented files are moved piecewise.  Immovable or
 * already-defragmented ("pinned") clusters make the window impossible. */
static uint64_t window_cost(planner_t *P, uint32_t ni, uint32_t s, uint64_t limit)
{
	vol_t *v = P->v;
	const node_t *f = &v->nodes[ni];
	uint32_t n = f->nclusters;
	if (s < 2 || (uint64_t)s + n > (uint64_t)v->ncl + 2)
		return INF;
	uint64_t cost = self_cost(v, f, s);
	if (cost >= limit)
		return INF;
	uint32_t end = s + n, c = s;
	P->gen++;
	while (c < end) {
		if (!cl_busy(v, c)) {
			c = find_bit(v->busy, c - 2, end - 2, true) + 2;
			continue;
		}
		uint32_t o = v->owner[c - 2];
		if (o == ni) {
			while (c < end && v->owner[c - 2] == ni)
				c++;
			continue;
		}
		if (o == OWNER_NONE)
			return INF;
		const node_t *g = &v->nodes[o];
		bool pinned = g->flags & NF_PINNED;
		if (!(g->flags & NF_MOVABLE) || (pinned && (!P->relax || g->next != 1)))
			return INF;
		if (g->next == 1) {
			/* a file in one piece is only ever moved whole, so there must
			 * plausibly be room for it somewhere */
			if (g->nclusters > P->whole_limit)
				return INF;
			if (P->seen[o] != P->gen) {
				P->seen[o] = P->gen;
				/* moving an already finished file is a last resort */
				cost += (uint64_t)g->nclusters * v->cs * (pinned ? 2 : 1) + PENALTY;
			}
			c = g->ext[0].pstart + g->nclusters;
		} else {
			uint32_t run = 0;
			while (c < end && v->owner[c - 2] == o) {
				c++;
				run++;
			}
			cost += (uint64_t)run * v->cs + PENALTY;
		}
		if (cost >= limit)
			return INF;
	}
	return cost;
}

/* The cheapest window for file ni. */
static bool best_window(planner_t *P, uint32_t ni, uint32_t *out)
{
	vol_t *v = P->v;
	const node_t *f = &v->nodes[ni];
	uint32_t n = f->nclusters;
	uint64_t best = INF;
	/* room a displaced whole file could get: the largest gap, plus the
	 * largest piece of f that will be vacated */
	uint32_t big, piece = 0;
	free_runs(v, NULL, &big);
	for (uint32_t i = 0; i < f->next; i++)
		if (f->ext[i].len > piece)
			piece = f->ext[i].len;
	P->whole_limit = big + piece;
	uint32_t bs = 0, bfit = UINT32_MAX;
#define EVAL(S_)                                                   \
	do {                                                       \
		uint32_t s_ = (S_);                                \
		uint64_t c_ = window_cost(P, ni, s_, best);        \
		if (c_ < best) {                                   \
			best = c_;                                 \
			bs = s_;                                   \
			bfit = UINT32_MAX;                         \
		}                                                  \
	} while (0)

	/* windows that keep one of the pieces where it is */
	for (uint32_t i = 0; i < f->next; i++)
		if (f->ext[i].pstart >= f->ext[i].lstart + 2)
			EVAL(f->ext[i].pstart - f->ext[i].lstart);

	run_t *fr;
	uint32_t nfr = free_runs(v, &fr, NULL);
	/* entirely free windows: everything copied once, one commit; best fit */
	uint64_t fresh = (uint64_t)n * v->cs + PENALTY;
	for (uint32_t i = 0; i < nfr; i++) {
		if (fr[i].len >= n && (fresh < best || (fresh == best && fr[i].len < bfit))) {
			best = fresh;
			bs = fr[i].start;
			bfit = fr[i].len;
		}
	}
	/* windows starting or ending at a gap, overlapping other files */
	for (uint32_t i = 0; i < nfr; i++) {
		if (fr[i].len >= n)
			continue;
		EVAL(fr[i].start);
		if (fr[i].start + fr[i].len >= n + 2)
			EVAL(fr[i].start + fr[i].len - n);
	}
	EVAL(2);
#undef EVAL
	free(fr);
	*out = bs;
	return best != INF;
}

/* A free run outside window [s, s+n): best fit for 'want', else the largest. */
static bool pick_outside(vol_t *v, uint32_t s, uint32_t n, uint32_t want, uint32_t *dst,
			 uint32_t *len)
{
	run_t *fr;
	uint32_t nfr = free_runs(v, &fr, NULL);
	uint32_t bs = 0, bl = 0, fit_s = 0, fit_l = UINT32_MAX;
	for (uint32_t i = 0; i < nfr; i++) {
		uint32_t a = fr[i].start, b = fr[i].start + fr[i].len;
		uint32_t parts[2][2] = { { a, b < s ? b : s }, { a > s + n ? a : s + n, b } };
		for (int p = 0; p < 2; p++) {
			uint32_t pa = parts[p][0], pb = parts[p][1];
			if (pb <= pa)
				continue;
			uint32_t l = pb - pa;
			if (l > bl) {
				bl = l;
				bs = pa;
			}
			if (l >= want && l < fit_l) {
				fit_l = l;
				fit_s = pa;
			}
		}
	}
	free(fr);
	if (fit_l != UINT32_MAX) {
		*dst = fit_s;
		*len = fit_l;
		return true;
	}
	if (!bl)
		return false;
	*dst = bs;
	*len = bl;
	return true;
}

typedef struct mvrun {
	uint32_t l, k;
} mvrun_t;

/* Logical runs of f that are misplaced and whose target slots in window s
 * are free.  Pieces flagged in 'skip' are left out. */
static uint32_t fillable_runs(vol_t *v, const node_t *f, uint32_t s, const uint8_t *skip,
			      mvrun_t **out)
{
	mvrun_t *mv = NULL;
	uint32_t nmv = 0, cap = 0, cl = 0, ck = 0;
#define FLUSH()                                                              \
	do {                                                                 \
		if (ck) {                                                    \
			if (nmv == cap) {                                    \
				cap = cap ? cap * 2 : 8;                     \
				mv = xrealloc(mv, (size_t)cap * sizeof *mv); \
			}                                                    \
			mv[nmv++] = (mvrun_t){ cl, ck };                     \
			ck = 0;                                              \
		}                                                            \
	} while (0)
	for (uint32_t i = 0; i < f->next; i++) {
		const extent_t *e = &f->ext[i];
		if (e->pstart == s + e->lstart || (skip && skip[i])) {
			FLUSH();
			continue;
		}
		uint32_t t0 = s + e->lstart - 2, t1 = t0 + e->len, x = t0;
		while (x < t1) {
			uint32_t a = find_bit(v->busy, x, t1, false);
			if (a > x)
				FLUSH();
			if (a >= t1)
				break;
			uint32_t b = find_bit(v->busy, a, t1, true);
			uint32_t l = e->lstart + (a - t0), k = b - a;
			if (ck && cl + ck == l) {
				ck += k;
			} else {
				FLUSH();
				cl = l;
				ck = k;
			}
			x = b;
		}
	}
	FLUSH();
#undef FLUSH
	*out = mv;
	return nmv;
}

/* Make file ni contiguous at [s, s+n), moving other files' clusters out of
 * the way as needed. */
static int place(planner_t *P, uint32_t ni, uint32_t s)
{
	vol_t *v = P->v;
	uint32_t n0 = v->nodes[ni].nclusters;
	for (uint64_t guard = 0;; guard++) {
		if (g_stop)
			return MV_STOPPED;
		if (guard > 8ull * n0 + 256) {
			errmsg("internal error: placement did not converge\n");
			return MV_ERR;
		}
		node_t *f = &v->nodes[ni];
		uint32_t n = f->nclusters, end = s + n;

		bool done = true;
		for (uint32_t i = 0; i < f->next && done; i++)
			done = f->ext[i].pstart == s + f->ext[i].lstart;
		if (done)
			return MV_OK;

		/* pieces that would have to slide a long way in small steps */
		uint32_t odst = 0, oavail = 0;
		bool have_out = pick_outside(v, s, n, n, &odst, &oavail);
		uint8_t *heavy = xcalloc(f->next + 1, 1);
		int first_heavy = -1;
		for (uint32_t i = 0; i < f->next; i++) {
			const extent_t *e = &f->ext[i];
			uint32_t g = self_shift(e, s + e->lstart);
			if (g && (e->len + g - 1) / g > 4 && have_out && oavail > g) {
				heavy[i] = 1;
				if (first_heavy < 0)
					first_heavy = (int)i;
			}
		}

		/* 1. move misplaced pieces into free target slots */
		mvrun_t *mv;
		uint32_t nmv = fillable_runs(v, f, s, heavy, &mv);
		if (!nmv && first_heavy >= 0) {
			/* 2. hop a sliding piece out of the window; it comes back
			 *    in one move on the next round */
			const extent_t *e = &f->ext[first_heavy];
			uint32_t t = s + e->lstart, dst, avail;
			free(heavy);
			if (!pick_outside(v, s, n, e->len, &dst, &avail))
				return MV_NOSPACE;
			uint32_t k = e->len < avail ? e->len : avail;
			uint32_t l = e->pstart > t ? e->lstart : e->lstart + e->len - k;
			int rc = move_range(v, ni, l, k, dst);
			if (rc != MV_OK)
				return rc;
			continue;
		}
		free(heavy);
		if (!nmv)
			nmv = fillable_runs(v, f, s, NULL, &mv); /* sliding after all */
		if (nmv) {
			int rc = MV_OK;
			for (uint32_t i = 0; i < nmv && rc == MV_OK; i++)
				rc = move_range(v, ni, mv[i].l, mv[i].k, s + mv[i].l);
			free(mv);
			if (rc != MV_OK)
				return rc;
			continue;
		}
		free(mv);

		/* 3. every misplaced cluster's slot is taken: move the occupant
		 *    of the first such slot out of the window */
		f = &v->nodes[ni];
		uint32_t slot = 0;
		for (uint32_t i = 0; i < f->next && !slot; i++) {
			const extent_t *e = &f->ext[i];
			if (e->pstart == s + e->lstart)
				continue;
			uint32_t t0 = s + e->lstart - 2;
			uint32_t b = find_bit(v->busy, t0, t0 + e->len, true);
			if (b < t0 + e->len)
				slot = b + 2;
		}
		if (!slot) {
			errmsg("internal error: no occupied slot in the window\n");
			return MV_ERR;
		}
		uint32_t o = v->owner[slot - 2];
		if (o == OWNER_NONE)
			return MV_NOSPACE;
		node_t *g = &v->nodes[o];
		if (o != ni && !(g->flags & NF_MOVABLE))
			return MV_NOSPACE;
		if (o != ni && (g->flags & NF_PINNED)) {
			/* a finished file may only move whole, so it stays in one piece */
			uint32_t pd, pa;
			if (!P->relax || g->next != 1 ||
			    !pick_outside(v, s, n, g->nclusters, &pd, &pa) || pa < g->nclusters)
				return MV_NOSPACE;
			int r = move_range(v, o, 0, g->nclusters, pd);
			if (r != MV_OK)
				return r;
			continue;
		}
		int gi = -1;
		for (uint32_t i = 0; i < g->next && gi < 0; i++)
			if (g->ext[i].pstart <= slot && slot < g->ext[i].pstart + g->ext[i].len)
				gi = (int)i;
		if (gi < 0) {
			errmsg("internal error: cluster %u is not where its file says\n", slot);
			return MV_ERR;
		}
		uint32_t ge = g->ext[gi].pstart + g->ext[gi].len;
		uint32_t j0 = g->ext[gi].lstart + (slot - g->ext[gi].pstart);
		uint32_t m = (ge < end ? ge : end) - slot;
		uint32_t dst, avail;
		int rc;
		if (o != ni && g->next == 1) {
			/* never split a file that is in one piece: move it whole */
			if (!pick_outside(v, s, n, g->nclusters, &dst, &avail) ||
			    avail < g->nclusters)
				return MV_NOSPACE;
			rc = move_range(v, o, 0, g->nclusters, dst);
		} else {
			if (!pick_outside(v, s, n, m, &dst, &avail))
				return MV_NOSPACE;
			rc = move_range(v, o, j0, m < avail ? m : avail, dst);
			if (rc == MV_OK && o != ni && v->nodes[o].next > 1)
				requeue(P, o);
		}
		if (rc != MV_OK)
			return rc;
	}
}

/* Move contiguous files down into gaps until nothing more can be packed. */
static int consolidate(vol_t *v)
{
	for (int pass = 0; pass < 256; pass++) {
		run_t *fr;
		uint32_t nfr = free_runs(v, &fr, NULL);
		if (nfr <= 1) {
			free(fr);
			return MV_OK;
		}
		/* candidates: files in one piece, largest (then highest) first */
		sortkey_t *keys = xmalloc(((size_t)v->nnodes + 1) * sizeof *keys);
		uint32_t nc = 0;
		for (uint32_t i = 1; i < v->nnodes; i++) {
			const node_t *g = &v->nodes[i];
			if ((g->flags & NF_MOVABLE) && g->next == 1)
				keys[nc++] = (sortkey_t){ g->nclusters, g->ext[0].pstart, i };
		}
		sort_keys(keys, nc);
		uint32_t *cand = xmalloc(((size_t)nc + 1) * sizeof *cand);
		for (uint32_t k = 0; k < nc; k++)
			cand[k] = keys[k].idx;
		free(keys);
		uint8_t *used = xcalloc(nc + 1, 1);
		bool moved = false;
		int rc = MV_OK;
		for (uint32_t h = 0; h < nfr && rc == MV_OK; h++) {
			uint32_t pos = fr[h].start, rem = fr[h].len;
			while (rem && rc == MV_OK) {
				/* first candidate that fits (sorted by size, descending) */
				uint32_t lo = 0, hi = nc;
				while (lo < hi) {
					uint32_t mid = (lo + hi) / 2;
					if (v->nodes[cand[mid]].nclusters > rem)
						lo = mid + 1;
					else
						hi = mid;
				}
				uint32_t pick = UINT32_MAX;
				for (uint32_t k = lo; k < nc; k++) {
					const node_t *g = &v->nodes[cand[k]];
					if (!used[k] && g->next == 1 && g->ext[0].pstart > pos) {
						pick = k;
						break;
					}
				}
				if (pick == UINT32_MAX)
					break;
				if (g_stop) {
					rc = MV_STOPPED;
					break;
				}
				uint32_t gi = cand[pick], gn = v->nodes[gi].nclusters;
				char *p = node_path(v, gi);
				ui_phase("consolidate", p, 0, 0);
				ui_status("Packing %s", p);
				free(p);
				rc = move_range(v, gi, 0, gn, pos);
				if (rc != MV_OK)
					break;
				used[pick] = 1;
				pos += gn;
				rem -= gn;
				moved = true;
				if (v->stats)
					v->stats->files_packed++;
			}
		}
		free(used);
		free(cand);
		free(fr);
		if (rc != MV_OK)
			return rc;
		if (!moved)
			return MV_OK;
	}
	return MV_OK;
}

/* ------------------------------------------------------------------ */
/* Driver                                                             */
/* ------------------------------------------------------------------ */

int defrag_run(vol_t *v, const dfopts_t *o, dfstats_t *st)
{
	memset(st, 0, sizeof *st);
	v->stats = st;
	planner_t P;
	memset(&P, 0, sizeof P);
	P.v = v;
	P.seen = xcalloc(v->nnodes + 1, sizeof *P.seen);

	uint32_t cap = v->nnodes + 1, nq = 0;
	uint32_t *q = xmalloc((size_t)cap * sizeof *q);
	uint8_t *tries = xcalloc(v->nnodes + 1, 1);
	uint8_t *target = xcalloc(v->nnodes + 1, 1);
	uint8_t *was_frag = xcalloc(v->nnodes + 1, 1);
	for (uint32_t i = 1; i < v->nnodes; i++) {
		node_t *n = &v->nodes[i];
		n->flags &= (uint8_t)~NF_PINNED;
		was_frag[i] = n->next > 1;
		if (!(n->flags & NF_MOVABLE) || (o->only_selected && !(n->flags & NF_SELECTED)))
			continue;
		if (n->next > 1) {
			q[nq++] = i;
			target[i] = 1;
		}
	}
	{ /* largest first */
		sortkey_t *keys = xmalloc(((size_t)nq + 1) * sizeof *keys);
		for (uint32_t k = 0; k < nq; k++)
			keys[k] = (sortkey_t){ v->nodes[q[k]].nclusters, 0, q[k] };
		sort_keys(keys, nq);
		for (uint32_t k = 0; k < nq; k++)
			q[k] = keys[k].idx;
		free(keys);
	}
	uint32_t ntargets = nq;

	int rc = MV_OK;
	for (uint32_t qi = 0; qi < nq && rc == MV_OK; qi++) {
		uint32_t ni = q[qi];
		if (g_stop) {
			rc = MV_STOPPED;
			break;
		}
		node_t *f = &v->nodes[ni];
		if (f->next <= 1) {
			f->flags |= NF_PINNED;
			if (target[ni] == 1) {
				st->files_fixed++;
				target[ni] = 2;
			}
			continue;
		}
		tries[ni]++;
		char *p = node_path(v, ni);
		ui_phase("defragment", p, qi < ntargets ? qi + 1 : ntargets, ntargets);
		ui_status("Defragmenting %s (%u of %u)", p, qi < ntargets ? qi + 1 : ntargets,
			  ntargets);
		vmsg("Defragmenting %s (%u pieces)\n", p, f->next);
		uint32_t s;
		int r = MV_NOSPACE;
		if (best_window(&P, ni, &s))
			r = place(&P, ni, s);
		if (r == MV_OK) {
			v->nodes[ni].flags |= NF_PINNED;
			if (target[ni] == 1) {
				st->files_fixed++;
				target[ni] = 2;
			}
		} else if (r != MV_NOSPACE) {
			rc = r;
		}
		free(p);
		/* files that our evictions broke into pieces get another turn */
		for (uint32_t k = 0; k < P.nrq; k++) {
			uint32_t x = P.rq[k];
			if (tries[x] >= 3 || v->nodes[x].next <= 1)
				continue;
			if (nq == cap) {
				cap *= 2;
				q = xrealloc(q, (size_t)cap * sizeof *q);
			}
			q[nq++] = x;
		}
		P.nrq = 0;
	}
	/* second chance for what is left: finished files may now be moved
	 * out of the way, but only whole */
	P.relax = true;
	nq = 0;
	for (uint32_t i = 1; i < v->nnodes; i++)
		if (v->nodes[i].next > 1 && (target[i] == 1 || tries[i]))
			q[nq++] = i;
	for (uint32_t qi = 0; qi < nq && rc == MV_OK; qi++) {
		uint32_t ni = q[qi];
		if (v->nodes[ni].next <= 1 || tries[ni] >= 4)
			continue;
		if (g_stop) {
			rc = MV_STOPPED;
			break;
		}
		tries[ni]++;
		char *p = node_path(v, ni);
		ui_phase("make_room", p, 0, 0);
		ui_status("Making room for %s", p);
		vmsg("Second attempt for %s\n", p);
		free(p);
		uint32_t s;
		int r = MV_NOSPACE;
		if (best_window(&P, ni, &s))
			r = place(&P, ni, s);
		if (r == MV_OK) {
			v->nodes[ni].flags |= NF_PINNED;
			if (target[ni] == 1) {
				st->files_fixed++;
				target[ni] = 2;
			}
		} else if (r != MV_NOSPACE) {
			rc = r;
		}
		for (uint32_t k = 0; k < P.nrq; k++) {
			uint32_t x = P.rq[k];
			if (v->nodes[x].next <= 1 || tries[x] >= 4)
				continue;
			if (!tries[x])
				tries[x] = 1; /* collateral: report it if it stays split */
			if (nq == cap) {
				cap *= 2;
				q = xrealloc(q, (size_t)cap * sizeof *q);
			}
			q[nq++] = x;
		}
		P.nrq = 0;
	}
	for (uint32_t i = 1; i < v->nnodes && rc == MV_OK; i++) {
		if (v->nodes[i].next <= 1 || (!target[i] && was_frag[i]))
			continue;
		char *p = node_path(v, i), hs[32], fs[32], ls[32];
		if (target[i]) {
			uint32_t largest = 0;
			free_runs(v, NULL, &largest);
			uint64_t need = (uint64_t)v->nodes[i].nclusters * v->cs,
				 big = (uint64_t)largest * v->cs, nfree = (uint64_t)vol_free_count(v) * v->cs;
			st->files_failed++;
			errcode("not_defragmented");
			warnmsg("could not defragment %s: it needs %s in one piece, but the largest "
				"free piece is %s\n         (%s free in all). Free up some space, or copy "
				"the file off the drive and back with 'xfdefrag copy'.\n", p,
				human_size(need, hs), human_size(big, ls), human_size(nfree, fs));
			if (g_json) {
				json_begin("not_defragmented");
				json_str("path", p);
				json_u64("needs", need);
				json_u64("largest_free", big);
				json_u64("free_bytes", nfree);
				json_end();
			}
		} else {
			/* must not happen: files in one piece are only moved whole */
			warnmsg("%s was split while making room and could not be put back "
				"together\n", p);
		}
		free(p);
	}
	free(q);
	free(tries);
	free(target);
	free(was_frag);
	free(P.seen);
	free(P.rq);

	if (rc == MV_OK && o->consolidate) {
		ui_phase("consolidate", NULL, 0, 0);
		ui_status("Consolidating free space");
		rc = consolidate(v);
	}
	if (rc == MV_OK && o->set_contig_flag && v->fs == FS_EXFAT) {
		ui_phase("mark_contiguous", NULL, 0, 0);
		for (uint32_t i = 1; i < v->nnodes && rc == MV_OK; i++) {
			node_t *n = &v->nodes[i];
			if (o->only_selected && !(n->flags & NF_SELECTED))
				continue;
			if (node_needs_flag(v, n)) {
				if (g_stop) {
					rc = MV_STOPPED;
					break;
				}
				rc = set_chain_mode(v, i, true);
				if (rc == MV_OK)
					st->flags_set++;
			}
		}
	}
	v->stats = NULL;
	free(v->iobuf);
	v->iobuf = NULL;
	v->iobuf_sz = 0;
	return rc == MV_OK || rc == MV_STOPPED || rc == MV_FATAL ? rc : MV_ERR;
}
