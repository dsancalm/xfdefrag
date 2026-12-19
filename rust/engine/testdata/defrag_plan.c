/* SPDX-License-Identifier: MIT
 *
 * Expected values for the planner tests in rust/engine/src/defrag.rs, from
 * the v1.3.0 C engine (src/defrag.c, included whole so that its static
 * functions can be called). Builds random volumes in memory (no disk) with
 * a generator the Rust test repeats exactly, and prints the FNV-1a hash of
 * the text of each block of BLOCK seeds:
 *   pure: free_runs, node_needs_flag, best_window, self_cost, window_cost,
 *         fillable_runs and pick_outside on each fragmented file;
 *   dry:  defrag_run as a dry run (FAT32 or exFAT): its result, its totals
 *         and where every file ends up.
 * With an argument (a seed), prints that seed's blocks instead.
 *
 * Build from the root of a v1.3.0 checkout (src/ and tests/unit are gone
 * since v1.4), with this file copied to the same path there:
 *   cc -std=c11 -D_GNU_SOURCE -D_FILE_OFFSET_BITS=64 -Isrc -Itests/unit -pthread \
 *      -o /tmp/defrag_plan rust/engine/testdata/defrag_plan.c \
 *      $(ls src/[a-z]*.c | grep -v -e main.c -e defrag.c -e platform_) tests/unit/fake_plat.c
 *   /tmp/defrag_plan 2>/dev/null > rust/engine/testdata/defrag_plan.txt
 */
#include "../../../src/defrag.c"

#include <stdio.h>

#define NSEEDS 3000
#define BLOCK 100

static uint64_t rs;
static uint64_t rnext(void)
{
	rs ^= rs << 13;
	rs ^= rs >> 7;
	rs ^= rs << 17;
	return rs;
}
static uint32_t rnd(uint32_t n)
{
	return (uint32_t)(rnext() % n);
}

static char out[16 << 20];
static size_t olen;
static void put(const char *fmt, ...) __attribute__((format(printf, 1, 2)));
static void put(const char *fmt, ...)
{
	va_list ap;
	va_start(ap, fmt);
	olen += (size_t)vsnprintf(out + olen, sizeof out - olen, fmt, ap);
	va_end(ap);
}
static uint64_t fnv(void)
{
	uint64_t h = 0xcbf29ce484222325ull;
	for (size_t i = 0; i < olen; i++) {
		h ^= (uint8_t)out[i];
		h *= 0x100000001b3ull;
	}
	return h;
}

static disk_t dsk;

static void gen(vol_t *v, uint64_t seed, int fs)
{
	memset(v, 0, sizeof *v);
	rs = seed * 0x9E3779B97F4A7C15ull + 1;
	memset(&dsk, 0, sizeof dsk);
	dsk.dry_run = true;
	v->d = &dsk;
	v->fs = fs;
	v->ss = 512;
	v->ncl = 40 + rnd(220);
	v->cs = 1u << (9 + rnd(13));
	v->busy = xcalloc((v->ncl + 63) / 64, 8);
	v->owner = xmalloc((size_t)v->ncl * 4);
	for (uint32_t i = 0; i < v->ncl; i++)
		v->owner[i] = OWNER_NONE;
	v->fat_mem = ((v->ncl + 2) * 4 + v->ss - 1) / v->ss * v->ss;
	v->fat = xcalloc(v->fat_mem, 1);
	v->fat_dirty = xcalloc(v->fat_mem / v->ss, 1);
	v->bmp_mem = ((v->ncl + 7) / 8 + v->ss - 1) / v->ss * v->ss;
	v->bmp = xcalloc(v->bmp_mem, 1);
	v->bmp_dirty = xcalloc(v->bmp_mem / v->ss, 1);
	uint32_t nfiles = 1 + rnd(14);
	v->nnodes = nfiles + 1;
	v->nodes = xcalloc(v->nnodes, sizeof *v->nodes);
	v->nodes[0].type = N_ROOT;
	for (uint32_t i = 1; i <= nfiles; i++) {
		node_t *n = &v->nodes[i];
		char name[16];
		snprintf(name, sizeof name, "f%u", i);
		n->name = strdup(name);
		n->type = N_FILE;
		n->flags = rnd(8) == 0 ? 0 : NF_MOVABLE;
		if (rnd(6) == 0)
			n->flags |= NF_PINNED;
		bool nofat = rnd(4) == 0; /* only a contiguous file can be NoFatChain */
		n->ext = xcalloc(8, sizeof *n->ext);
		uint32_t np = 1 + rnd(5);
		for (uint32_t p = 0; p < np; p++) {
			uint32_t len = 1 + rnd(10), start = rnd(v->ncl), c0 = UINT32_MAX;
			for (uint32_t t = 0; t < v->ncl && c0 == UINT32_MAX; t++) {
				uint32_t c = (start + t) % v->ncl, k = 0;
				if (c + len > v->ncl)
					continue;
				while (k < len && !bit_get(v->busy, c + k))
					k++;
				if (k == len)
					c0 = c;
			}
			if (c0 == UINT32_MAX)
				continue;
			for (uint32_t k = 0; k < len; k++) {
				bit_set(v->busy, c0 + k);
				v->owner[c0 + k] = i;
				if (fs == FS_EXFAT)
					v->bmp[(c0 + k) / 8] |= (uint8_t)(1u << ((c0 + k) % 8));
			}
			extent_t *l = n->next ? &n->ext[n->next - 1] : NULL;
			if (l && l->pstart + l->len == c0 + 2)
				l->len += len;
			else
				n->ext[n->next++] = (extent_t){ n->nclusters, c0 + 2, len };
			n->nclusters += len;
		}
		if (nofat && n->next == 1)
			n->flags |= NF_NOFATCHAIN;
		n->size = n->valid = (uint64_t)n->nclusters * v->cs;
		/* the FAT chain, as vol_open would have read it */
		uint32_t prev = 0;
		for (uint32_t e = 0; e < n->next; e++)
			for (uint32_t k = 0; k < n->ext[e].len; k++) {
				if (prev)
					fat_set(v, prev, n->ext[e].pstart + k);
				prev = n->ext[e].pstart + k;
			}
		if (prev)
			fat_set(v, prev, fat_eoc(v));
	}
	uint32_t nbad = rnd(4);
	for (uint32_t b = 0; b < nbad; b++) {
		uint32_t c = rnd(v->ncl);
		if (!bit_get(v->busy, c)) {
			bit_set(v->busy, c);
			fat_set(v, c + 2, fat_bad(v));
		}
	}
	memset(v->fat_dirty, 0, v->fat_mem / v->ss);
	memset(v->bmp_dirty, 0, v->bmp_mem / v->ss);
}

static void pure(uint64_t seed)
{
	vol_t v;
	gen(&v, seed, FS_FAT32);
	run_t *fr;
	uint32_t big = 0, nfr = free_runs(&v, &fr, &big);
	put("V %llu ncl=%u cs=%u nfr=%u big=%u runs=", (unsigned long long)seed, v.ncl, v.cs, nfr,
	    big);
	for (uint32_t i = 0; i < nfr; i++)
		put("%u:%u,", fr[i].start, fr[i].len);
	put("\n");
	free(fr);
	planner_t P;
	memset(&P, 0, sizeof P);
	P.v = &v;
	P.seen = xcalloc(v.nnodes + 1, sizeof *P.seen);
	for (uint32_t i = 1; i < v.nnodes; i++) {
		node_t *f = &v.nodes[i];
		v.fs = FS_EXFAT;
		put("N %u needs=%d\n", i, node_needs_flag(&v, f));
		v.fs = FS_FAT32;
		if (f->next <= 1 || !(f->flags & NF_MOVABLE))
			continue;
		P.relax = rnd(2);
		uint32_t s = 0;
		bool ok = best_window(&P, i, &s);
		put("B %u ok=%d s=%u wl=%u\n", i, ok, s, P.whole_limit);
		if (ok) {
			put("C %llu %llu\n", (unsigned long long)self_cost(&v, f, s),
			    (unsigned long long)window_cost(&P, i, s, INF));
			mvrun_t *mv;
			uint32_t nmv = fillable_runs(&v, f, s, NULL, &mv);
			put("F");
			for (uint32_t k = 0; k < nmv; k++)
				put(" %u:%u", mv[k].l, mv[k].k);
			put("\n");
			free(mv);
		}
		uint32_t want = 1 + rnd(f->nclusters), dst = 0, len = 0;
		bool po = pick_outside(&v, s, f->nclusters, want, &dst, &len);
		put("O %u %d %u %u\n", want, po, dst, len);
		uint32_t s2 = rnd(v.ncl + 4);
		put("W %u %llu\n", s2, (unsigned long long)window_cost(&P, i, s2, INF));
	}
}

static void dry(uint64_t seed)
{
	vol_t v;
	gen(&v, seed, seed & 1 ? FS_EXFAT : FS_FAT32);
	v.keep_chains = (seed >> 1) & 1;
	dfopts_t o = { .consolidate = (seed >> 2) & 1, .only_selected = false };
	dfstats_t st;
	int rc = defrag_run(&v, &o, &st);
	put("R %llu rc=%d moves=%u bytes=%llu fixed=%u failed=%u packed=%u flags=%u\n",
	    (unsigned long long)seed, rc, st.moves, (unsigned long long)st.bytes_copied,
	    st.files_fixed, st.files_failed, st.files_packed, st.flags_set);
	for (uint32_t i = 1; i < v.nnodes; i++) {
		node_t *n = &v.nodes[i];
		put("E %u %u", i, n->flags);
		for (uint32_t e = 0; e < n->next; e++)
			put(" %u:%u:%u", n->ext[e].lstart, n->ext[e].pstart, n->ext[e].len);
		put("\n");
	}
	uint32_t c;
	for (c = 2; c < v.ncl + 2; c++)
		put("%x,", fat_get(&v, c));
	put("\n");
}

int main(int argc, char **argv)
{
	if (argc > 1) {
		uint64_t s = strtoull(argv[1], NULL, 10);
		pure(s);
		dry(s);
		fwrite(out, 1, olen, stdout);
		return 0;
	}
	for (int k = 0; k < 2; k++)
		for (uint64_t b = 0; b < NSEEDS; b += BLOCK) {
			olen = 0;
			for (uint64_t s = b; s < b + BLOCK; s++)
				(k ? dry : pure)(s);
			printf("%s %llu %llu %016llx\n", k ? "dry" : "pure", (unsigned long long)b,
			       (unsigned long long)(b + BLOCK - 1), (unsigned long long)fnv());
		}
	return 0;
}
