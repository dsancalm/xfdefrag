/* SPDX-License-Identifier: MIT
 *
 * In-memory filesystem model shared by FAT12/16/32 and exFAT:
 * FAT and allocation bitmap caches, files as extent lists, cluster
 * ownership and the "commit" records used to make each change atomic.
 */
#include "xfdefrag.h"

#include <errno.h>
#include <stdlib.h>
#include <string.h>
#include <strings.h>

/* ------------------------------------------------------------------ */
/* Probing                                                            */
/* ------------------------------------------------------------------ */

int vol_probe(const uint8_t *b)
{
	if (!memcmp(b + 3, "EXFAT   ", 8))
		return FS_EXFAT;
	if (b[510] != 0x55 || b[511] != 0xAA)
		return FS_UNKNOWN;
	if (b[0] != 0xEB && b[0] != 0xE9)
		return FS_UNKNOWN;
	if (!memcmp(b + 3, "NTFS    ", 8))
		return FS_UNKNOWN;
	uint16_t bps = rd16(b + 11);
	uint8_t spc = b[13];
	uint16_t rsvd = rd16(b + 14);
	uint8_t nfats = b[16];
	if (bps < 512 || bps > 4096 || (bps & (bps - 1)))
		return FS_UNKNOWN;
	if (!spc || (spc & (spc - 1)) || !rsvd || !nfats)
		return FS_UNKNOWN;
	uint32_t rootent = rd16(b + 17);
	uint32_t tot = rd16(b + 19) ? rd16(b + 19) : rd32(b + 32);
	uint32_t fatsz = rd16(b + 22) ? rd16(b + 22) : rd32(b + 36);
	if (!tot || !fatsz)
		return FS_UNKNOWN;
	uint64_t rootsec = ((uint64_t)rootent * 32 + bps - 1) / bps;
	uint64_t first = rsvd + (uint64_t)nfats * fatsz + rootsec;
	if (first >= tot)
		return FS_UNKNOWN;
	uint64_t ncl = (tot - first) / spc;
	if (ncl < 4085)
		return FS_FAT12;
	if (ncl < 65525)
		return FS_FAT16;
	return FS_FAT32;
}

uint64_t vol_probe_bytes(const uint8_t *b, int fs)
{
	if (fs == FS_EXFAT) {
		uint64_t len = rd64(b + 72);
		return b[108] > 12 || len > UINT64_MAX >> b[108] ? UINT64_MAX : len << b[108];
	}
	return (uint64_t)(rd16(b + 19) ? rd16(b + 19) : rd32(b + 32)) * rd16(b + 11);
}

void boot_parse(const uint8_t *b, boot_t *g)
{
	memset(g, 0, sizeof *g);
	g->fs = vol_probe(b);
	g->nfats = 1;
	if (g->fs == FS_EXFAT && (b[108] < 9 || b[108] > 12 || b[109] > 25 - b[108]))
		g->fs = FS_UNKNOWN; /* exfat_load says why */
	if (g->fs == FS_UNKNOWN)
		return;
	if (g->fs == FS_EXFAT) {
		g->ss = 1u << b[108];
		g->fat_start = (uint64_t)rd32(b + 80) * g->ss;
		g->fat_bytes = (uint64_t)rd32(b + 84) * g->ss;
		g->vol_bytes = vol_probe_bytes(b, g->fs);
		g->ncl = rd32(b + 92);
		g->cs = g->ss << b[109];
		g->heap = (uint64_t)rd32(b + 88) * g->ss;
		g->root_cl = rd32(b + 96);
		g->serial = rd32(b + 100);
		g->marked_dirty = rd16(b + 106) & EXFAT_VOLFLAG_DIRTY;
		return;
	}
	uint32_t ss = rd16(b + 11), spc = b[13], rsvd = rd16(b + 14), nf = b[16];
	uint32_t rootent = rd16(b + 17);
	uint32_t tot = rd16(b + 19) ? rd16(b + 19) : rd32(b + 32);
	uint32_t fatsz = rd16(b + 22) ? rd16(b + 22) : rd32(b + 36);
	uint64_t first = rsvd + (uint64_t)nf * fatsz + (rootent * 32 + ss - 1) / ss;
	g->ss = ss;
	g->ncl = (uint32_t)((tot - first) / spc);
	g->cs = ss * spc;
	g->heap = first * ss;
	g->fat_start = (uint64_t)rsvd * ss;
	g->fat_bytes = (uint64_t)fatsz * ss;
	g->vol_bytes = vol_probe_bytes(b, g->fs);
	g->nfats = nf;
	if (g->fs == FS_FAT32 && (rd16(b + 40) & 0x80)) {
		g->active = rd16(b + 40) & 0x0F;
		g->one_fat = true;
	}
	if (g->fs == FS_FAT32) {
		g->root_cl = rd32(b + 44);
	} else {
		g->root_off = g->fat_start + (uint64_t)nf * g->fat_bytes;
		g->root_len = (uint64_t)rootent * 32;
	}
	const uint8_t *ext = g->fs == FS_FAT32 ? b + 64 : b + 36;
	bool has_ext = ext[2] == 0x29 || ext[2] == 0x28;
	if (has_ext) {
		g->serial = rd32(ext + 3);
		g->marked_dirty = ext[1] & BOOT_STATE_DIRTY;
	}
	g->dirty_unknown = g->fs == FS_FAT12 && !has_ext;
}

bool fat1_dirty(int fs, uint32_t f1)
{
	return (fs == FS_FAT16 && !(f1 & FAT16_CLEAN_BIT)) ||
	       (fs == FS_FAT32 && !(f1 & FAT32_CLEAN_BIT));
}

/* ------------------------------------------------------------------ */
/* FAT access                                                         */
/* ------------------------------------------------------------------ */

static void fat_entry_pos(const vol_t *v, uint32_t c, size_t *off, size_t *w)
{
	switch (v->fs) {
	case FS_EXFAT:
	case FS_FAT32:
		*off = (size_t)c * 4;
		*w = 4;
		break;
	case FS_FAT16:
		*off = (size_t)c * 2;
		*w = 2;
		break;
	default:
		*off = (size_t)c + c / 2;
		*w = 2;
		break;
	}
}

uint32_t fat_get(const vol_t *v, uint32_t c)
{
	const uint8_t *f = v->fat;
	switch (v->fs) {
	case FS_EXFAT:
		return rd32(f + (size_t)c * 4);
	case FS_FAT32:
		return rd32(f + (size_t)c * 4) & 0x0FFFFFFF;
	case FS_FAT16:
		return rd16(f + (size_t)c * 2);
	case FS_FAT12: {
		uint16_t x = rd16(f + c + c / 2);
		return (c & 1) ? x >> 4 : x & 0xFFF;
	}
	}
	return 0;
}

static void fat_mark(vol_t *v, size_t off, size_t w, uint8_t dirty)
{
	for (size_t s = off / v->ss; s <= (off + w - 1) / v->ss; s++)
		v->fat_dirty[s] = dirty;
}

void fat_entry_clean(vol_t *v, uint32_t c)
{
	size_t off, w;
	fat_entry_pos(v, c, &off, &w);
	fat_mark(v, off, w, 0);
}

void fat_set(vol_t *v, uint32_t c, uint32_t val)
{
	uint8_t *f = v->fat;
	size_t off, w;
	fat_entry_pos(v, c, &off, &w);
	switch (v->fs) {
	case FS_EXFAT:
		wr32(f + off, val);
		break;
	case FS_FAT32:
		wr32(f + off, (rd32(f + off) & 0xF0000000) | (val & 0x0FFFFFFF));
		break;
	case FS_FAT16:
		wr16(f + off, (uint16_t)val);
		break;
	case FS_FAT12: {
		uint16_t x = rd16(f + off);
		if (c & 1)
			x = (uint16_t)((x & 0x000F) | (val & 0xFFF) << 4);
		else
			x = (uint16_t)((x & 0xF000) | (val & 0xFFF));
		wr16(f + off, x);
		break;
	}
	}
	fat_mark(v, off, w, 1);
}

bool fat_is_eoc(const vol_t *v, uint32_t x)
{
	switch (v->fs) {
	case FS_EXFAT: return x >= 0xFFFFFFF8u;
	case FS_FAT32: return x >= 0x0FFFFFF8u;
	case FS_FAT16: return x >= 0xFFF8u;
	default: return x >= 0xFF8u;
	}
}

uint32_t fat_eoc(const vol_t *v)
{
	switch (v->fs) {
	case FS_EXFAT: return 0xFFFFFFFFu;
	case FS_FAT32: return 0x0FFFFFFFu;
	case FS_FAT16: return 0xFFFFu;
	default: return 0xFFFu;
	}
}

uint32_t fat_bad(const vol_t *v)
{
	switch (v->fs) {
	case FS_EXFAT: return 0xFFFFFFF7u;
	case FS_FAT32: return 0x0FFFFFF7u;
	case FS_FAT16: return 0xFFF7u;
	default: return 0xFF7u;
	}
}

/* Write dirty FAT sectors to the active copy and/or the mirrors (in that
 * order), and forget that they are dirty when 'done'. */
static int fat_write_dirty(vol_t *v, bool active, bool mirrors, bool done)
{
	uint32_t nsec = v->fat_mem / v->ss;
	for (uint32_t s = 0; s < nsec;) {
		if (!v->fat_dirty[s]) {
			s++;
			continue;
		}
		uint32_t e = s;
		while (e < nsec && v->fat_dirty[e])
			e++;
		for (uint32_t k = 0; k < v->nfats; k++) {
			uint32_t copy = (v->fat_active + k) % v->nfats;
			if (copy == v->fat_active ? !active : (!mirrors || !v->fat_mirror))
				continue;
			uint64_t off = v->fat_off + (uint64_t)copy * v->fat_bytes + (uint64_t)s * v->ss;
			if (disk_write(v->d, off, v->fat + (size_t)s * v->ss, (size_t)(e - s) * v->ss) < 0)
				return -1;
		}
		if (done)
			memset(v->fat_dirty + s, 0, e - s);
		s = e;
	}
	return 0;
}

/* The active copy first, then the mirrors, so a crash in between leaves the
 * active FAT ahead (recovery copies it over the mirrors). */
int fat_flush(vol_t *v)
{
	return fat_write_dirty(v, true, true, true);
}

/* The other way round, with a barrier in between: used to mark the volume
 * clean, so that however a crash cuts it the active FAT either still says
 * "dirty" (and recovery re-syncs the copies) or every copy is written. */
int fat_flush_mirrors_first(vol_t *v)
{
	if (v->fat_mirror && v->nfats > 1 &&
	    (fat_write_dirty(v, false, true, false) < 0 || disk_sync(v->d) < 0))
		return -1;
	return fat_write_dirty(v, true, false, true);
}

int fat_read_copy(vol_t *v, uint32_t copy, uint8_t *buf)
{
	return disk_read(v->d, v->fat_off + (uint64_t)copy * v->fat_bytes, buf, v->fat_mem);
}

/* ------------------------------------------------------------------ */
/* Allocation                                                         */
/* ------------------------------------------------------------------ */

static void bmp_mark(vol_t *v, uint32_t idx)
{
	v->bmp_dirty[(idx / 8) / v->ss] = 1;
}

void vol_alloc(vol_t *v, uint32_t c)
{
	bit_set(v->busy, c - 2);
	if (v->fs == FS_EXFAT) {
		uint32_t i = c - 2;
		v->bmp[i / 8] |= (uint8_t)(1u << (i % 8));
		bmp_mark(v, i);
	}
}

/* Mark a cluster free.  The FAT entry is zeroed for exFAT too (harmless,
 * and keeps the FAT tidy for tools that look at it). */
void vol_release(vol_t *v, uint32_t c)
{
	bit_clr(v->busy, c - 2);
	fat_set(v, c, 0);
	if (v->fs == FS_EXFAT) {
		uint32_t i = c - 2;
		v->bmp[i / 8] &= (uint8_t)~(1u << (i % 8));
		bmp_mark(v, i);
	}
}

uint32_t vol_free_count(const vol_t *v)
{
	uint32_t used = 0, words = (v->ncl + 63) / 64;
	for (uint32_t i = 0; i < words; i++)
		used += (uint32_t)__builtin_popcountll(v->busy[i]);
	return v->ncl - used;
}

static int bmp_flush(vol_t *v)
{
	uint32_t nsec = v->bmp_mem / v->ss;
	for (uint32_t s = 0; s < nsec; s++) {
		if (!v->bmp_dirty[s])
			continue;
		/* coalesce sectors that are adjacent on disk */
		uint64_t off;
		if (node_dir_disk_off(v, v->bmp_node, (uint64_t)s * v->ss, &off) < 0)
			return -1;
		uint32_t e = s + 1;
		while (e < nsec && v->bmp_dirty[e]) {
			uint64_t o2;
			if (node_dir_disk_off(v, v->bmp_node, (uint64_t)e * v->ss, &o2) < 0 ||
			    o2 != off + (uint64_t)(e - s) * v->ss)
				break;
			e++;
		}
		if (disk_write(v->d, off, v->bmp + (size_t)s * v->ss, (size_t)(e - s) * v->ss) < 0)
			return -1;
		memset(v->bmp_dirty + s, 0, e - s);
		s = e - 1;
	}
	return 0;
}

int vol_flush(vol_t *v)
{
	if (fat_flush(v) < 0)
		return -1;
	if (v->fs == FS_EXFAT && bmp_flush(v) < 0)
		return -1;
	return 0;
}

int vol_set_dirty(vol_t *v, bool dirty)
{
	return v->fs == FS_EXFAT ? exfat_set_dirty(v, dirty) : fat_set_dirty(v, dirty);
}

bool vol_dirty_mark_written(vol_t *v)
{
	uint8_t *b = xmalloc_aligned(v->ss);
	bool dirty = true;
	if (v->fs == FS_FAT16 || v->fs == FS_FAT32) { /* FAT[1] of the active copy */
		if (disk_read(v->d, v->fat_off + (uint64_t)v->fat_active * v->fat_bytes, b, v->ss) == 0)
			dirty = fat1_dirty(v->fs, v->fs == FS_FAT16 ? rd16(b + 2) : rd32(b + 4));
	} else if (disk_read(v->d, 0, b, v->ss) == 0) { /* the boot sector */
		dirty = v->fs == FS_EXFAT
				? (rd16(b + 106) & EXFAT_VOLFLAG_DIRTY) != 0
				: (b[38] == 0x29 || b[38] == 0x28) && (b[37] & BOOT_STATE_DIRTY);
	}
	free(b);
	return dirty;
}

int vol_mark_clean(vol_t *v, bool was_dirty)
{
	if (!was_dirty)
		return vol_set_dirty(v, false);
	if (v->fs != FS_EXFAT)
		fat_update_fsinfo(v); /* free count still matters */
	return 0;
}

/* ------------------------------------------------------------------ */
/* Nodes and extents                                                  */
/* ------------------------------------------------------------------ */

uint32_t node_new(vol_t *v, uint32_t parent, int type, const char *name)
{
	if (v->nnodes == v->capnodes) {
		v->capnodes = v->capnodes ? v->capnodes * 2 : 256;
		v->nodes = xrealloc(v->nodes, (size_t)v->capnodes * sizeof(node_t));
	}
	node_t *n = &v->nodes[v->nnodes];
	memset(n, 0, sizeof *n);
	n->parent = parent;
	n->type = (uint8_t)type;
	n->name = name ? xstrdup(name) : NULL;
	return v->nnodes++;
}

/* Append v to the folder queue q[0..*n) of the tree readers */
void push_queue(uint32_t **q, uint32_t *n, uint32_t *cap, uint32_t v)
{
	if (*n == *cap) {
		*cap = *cap ? *cap * 2 : 64;
		*q = xrealloc(*q, *cap * sizeof(uint32_t));
	}
	(*q)[(*n)++] = v;
}

bool is_journal_file(uint32_t parent, const char *name, bool isdir)
{
	return parent == 0 && !isdir && name && !strcasecmp(name, JOURNAL_FILE_NAME);
}

/* as journal_file_setup writes them: system, and neither a folder nor a label */
bool is_journal_attr(uint16_t attr)
{
	return (attr & (ATTR_DIR | ATTR_LABEL | ATTR_SYSTEM)) == ATTR_SYSTEM;
}

void node_append(node_t *n, uint32_t pstart, uint32_t len)
{
	if (!len)
		return;
	if (n->next && n->ext[n->next - 1].pstart + n->ext[n->next - 1].len == pstart) {
		n->ext[n->next - 1].len += len;
	} else {
		if (n->next == n->cap) {
			n->cap = n->cap ? n->cap * 2 : 2;
			n->ext = xrealloc(n->ext, (size_t)n->cap * sizeof(extent_t));
		}
		n->ext[n->next].lstart = n->nclusters;
		n->ext[n->next].pstart = pstart;
		n->ext[n->next].len = len;
		n->next++;
	}
	n->nclusters += len;
}

int node_find_extent(const node_t *n, uint32_t lidx)
{
	int lo = 0, hi = (int)n->next - 1;
	while (lo <= hi) {
		int mid = (lo + hi) / 2;
		const extent_t *e = &n->ext[mid];
		if (lidx < e->lstart)
			hi = mid - 1;
		else if (lidx >= e->lstart + e->len)
			lo = mid + 1;
		else
			return mid;
	}
	return -1;
}

uint32_t node_cluster_at(const node_t *n, uint32_t lidx)
{
	int i = node_find_extent(n, lidx);
	if (i < 0)
		return 0;
	return n->ext[i].pstart + (lidx - n->ext[i].lstart);
}

static void push_merge(extent_t *a, uint32_t *k, uint32_t l, uint32_t p, uint32_t len)
{
	if (!len)
		return;
	if (*k && a[*k - 1].lstart + a[*k - 1].len == l && a[*k - 1].pstart + a[*k - 1].len == p) {
		a[*k - 1].len += len;
		return;
	}
	a[*k].lstart = l;
	a[*k].pstart = p;
	a[*k].len = len;
	(*k)++;
}

/* Logical clusters [lidx, lidx+cnt) now live at [dst, dst+cnt). */
void node_replace(node_t *n, uint32_t lidx, uint32_t cnt, uint32_t dst)
{
	uint32_t end = lidx + cnt;
	uint32_t alloc = n->next + 3;
	extent_t *ne = xmalloc((size_t)alloc * sizeof *ne);
	uint32_t k = 0;
	bool placed = false;
	for (uint32_t i = 0; i < n->next; i++) {
		extent_t e = n->ext[i];
		uint32_t es = e.lstart, ee = e.lstart + e.len;
		if (es < lidx)
			push_merge(ne, &k, es, e.pstart, (ee < lidx ? ee : lidx) - es);
		if (!placed && ee > lidx) {
			push_merge(ne, &k, lidx, dst, cnt);
			placed = true;
		}
		if (ee > end) {
			uint32_t s = es > end ? es : end;
			push_merge(ne, &k, s, e.pstart + (s - es), ee - s);
		}
	}
	if (!placed)
		push_merge(ne, &k, lidx, dst, cnt);
	free(n->ext);
	n->ext = ne;
	n->next = k;
	n->cap = alloc;
}

char *node_path(const vol_t *v, uint32_t ni)
{
	const char *parts[256];
	int np = 0;
	size_t len = 1;
	uint32_t cur = ni;
	while (cur != 0 && np < 256) {
		parts[np++] = v->nodes[cur].name ? v->nodes[cur].name : "?";
		len += strlen(parts[np - 1]) + 1;
		cur = v->nodes[cur].parent;
	}
	char *s = xmalloc(len + 1);
	size_t o = 0;
	if (np == 0)
		s[o++] = '/';
	for (int i = np - 1; i >= 0; i--) {
		s[o++] = '/';
		size_t l = strlen(parts[i]);
		memcpy(s + o, parts[i], l);
		o += l;
	}
	s[o] = 0;
	sanitize_display(s);
	return s;
}

/* Byte offset within a node's data -> filesystem offset. */
int node_dir_disk_off(const vol_t *v, uint32_t ni, uint64_t off, uint64_t *out)
{
	const node_t *n = &v->nodes[ni];
	if (n->flags & NF_FIXEDROOT) {
		if (off >= v->root_bytes)
			return -1;
		*out = v->root_off + off;
		return 0;
	}
	uint64_t li = off / v->cs;
	if (li >= n->nclusters)
		return -1;
	*out = cl_off(v, node_cluster_at(n, (uint32_t)li)) + off % v->cs;
	return 0;
}

int node_read_data(vol_t *v, uint32_t ni, uint8_t **buf, uint64_t *len)
{
	const node_t *n = &v->nodes[ni];
	uint64_t total = (n->flags & NF_FIXEDROOT) ? v->root_bytes : (uint64_t)n->nclusters * v->cs;
	uint8_t *b = xmalloc_aligned((size_t)(total ? total : v->ss));
	if (n->flags & NF_FIXEDROOT) {
		if (disk_read(v->d, v->root_off, b, (size_t)total) < 0)
			goto fail;
	} else {
		for (uint32_t i = 0; i < n->next; i++) {
			const extent_t *e = &n->ext[i];
			if (disk_read(v->d, cl_off(v, e->pstart), b + (uint64_t)e->lstart * v->cs,
				      (size_t)e->len * v->cs) < 0)
				goto fail;
		}
	}
	*buf = b;
	*len = total;
	return 0;
fail:
	free(b);
	return -1;
}

/* ASCII case folding; any other byte must be the same */
static bool ascii_fold_eq(const char *a, size_t alen, const char *b)
{
	size_t i = 0;
	for (; i < alen && b[i]; i++) {
		unsigned char x = (unsigned char)a[i], y = (unsigned char)b[i];
		if (x >= 'a' && x <= 'z')
			x -= 32;
		if (y >= 'a' && y <= 'z')
			y -= 32;
		if (x != y)
			return false;
	}
	return i == alen && b[i] == 0;
}

static bool name_eq(const char *a, size_t alen, const char *b)
{
	/* FAT and exFAT names are case-insensitive.  Fast path: ASCII case
	 * folding; other names go to plat_names_equal, which on macOS also
	 * ignores Unicode composition (it hands out "é" as "e" + accent). */
	bool ascii = true;
	for (size_t k = 0; k < alen; k++)
		ascii &= (unsigned char)a[k] < 0x80;
	for (const char *q = b; *q && ascii; q++)
		ascii &= (unsigned char)*q < 0x80;
	if (!ascii)
		return plat_names_equal(a, alen, b);
	return ascii_fold_eq(a, alen, b);
}

/* exFAT: does 'name' equal u[0..n) under the volume's up-case table (loaded)? */
static bool upcase_names_equal(const vol_t *v, const char *name, const uint16_t *u, size_t n)
{
	uint16_t w[600];
	if (utf8_to_utf16(name, w, 600) != n)
		return false;
	for (size_t k = 0; k < n; k++)
		if (v->upcase[w[k]] != v->upcase[u[k]])
			return false;
	return true;
}

uint32_t vol_child_named(const vol_t *v, uint32_t dir, const char *s, size_t slen,
			 const uint16_t *u, size_t un, bool (*keep)(const node_t *n))
{
	/* pass 0: the file system's own rule, which keeps names that differ
	 * only in Unicode composition apart; pass 1: name_eq, for names macOS
	 * hands out decomposed */
	for (int pass = 0; pass < 2; pass++) {
		for (uint32_t i = 1; i < v->nnodes; i++) {
			const node_t *n = &v->nodes[i];
			if (n->parent != dir || !n->name || !keep(n))
				continue;
			bool eq = pass ? name_eq(s, slen, n->name)
				  : v->fs != FS_EXFAT ? ascii_fold_eq(s, slen, n->name)
				  : un && v->upcase && upcase_names_equal(v, n->name, u, un);
			if (eq)
				return i;
		}
	}
	return OWNER_NONE;
}

static bool file_or_dir(const node_t *n)
{
	return n->type == N_DIR || n->type == N_FILE;
}

int vol_find_path(vol_t *v, const char *path, uint32_t *out)
{
	uint32_t cur = 0;
	const char *p = path;
	while (*p) {
		while (*p == '/')
			p++;
		if (!*p)
			break;
		const char *e = strchr(p, '/');
		size_t l = e ? (size_t)(e - p) : strlen(p);
		uint16_t u[600];
		size_t un = 0;
		if (v->fs == FS_EXFAT) {
			char seg[2048];
			if (l < sizeof seg) {
				memcpy(seg, p, l);
				seg[l] = 0;
				un = utf8_to_utf16(seg, u, 600);
			}
		}
		uint32_t found = vol_child_named(v, cur, p, l, u, un, file_or_dir);
		if (found == OWNER_NONE)
			return -1;
		cur = found;
		p += l;
	}
	*out = cur;
	return 0;
}

/* Follow a FAT chain.  'expect' is the exact number of clusters required
 * (0 = a folder's: any number up to the most its format allows, so that a
 * chain looped or linked into a large file stops early).  'what' names the
 * object for error messages; NULL = silent. */
int walk_chain(vol_t *v, uint32_t first, uint32_t expect, node_t *n, const char *what)
{
	uint32_t c = first, count = 0;
	uint64_t dir_max = (v->fs == FS_EXFAT ? EXFAT_DIR_MAX : FAT_DIR_MAX) / v->cs;
	for (;;) {
		if (!cl_valid(v, c)) {
			if (what)
				errmsg("%s: invalid cluster number %u in its cluster chain\n", what, c);
			return -1;
		}
		if (++count > v->ncl || (expect && count > expect)) {
			if (what)
				errmsg("%s: cluster chain is longer than expected%s\n", what,
				       expect ? " (larger than the file size)" : " (loop?)");
			return -1;
		}
		if (!expect && count > dir_max) {
			if (what)
				errmsg("%s: folder is larger than %s allows; repair the volume first\n",
				       what, v->fs == FS_EXFAT ? "exFAT" : "FAT");
			return -1;
		}
		node_append(n, c, 1);
		uint32_t nx = fat_get(v, c);
		if (fat_is_eoc(v, nx))
			break;
		if (nx == fat_bad(v) || nx < 2) {
			if (what)
				errmsg("%s: cluster chain contains a %s cluster\n", what,
				       nx < 2 ? "free" : "bad");
			return -1;
		}
		c = nx;
	}
	if (expect && count != expect) {
		if (what)
			errmsg("%s: cluster chain is shorter than the file size (%u of %u "
			       "clusters)\n", what, count, expect);
		return -1;
	}
	return 0;
}

int vol_claim(vol_t *v, uint32_t ni)
{
	const node_t *n = &v->nodes[ni];
	for (uint32_t i = 0; i < n->next; i++) {
		const extent_t *e = &n->ext[i];
		for (uint32_t k = 0; k < e->len; k++) {
			uint32_t c = e->pstart + k;
			if (!cl_valid(v, c)) {
				char *p = node_path(v, ni);
				errmsg("%s: cluster %u is outside the volume\n", p, c);
				free(p);
				return -1;
			}
			if (v->owner[c - 2] != OWNER_NONE && v->owner[c - 2] != ni) {
				char *p1 = node_path(v, ni), *p2 = node_path(v, v->owner[c - 2]);
				errmsg("cross-linked cluster %u is used by both %s and %s\n", c, p1, p2);
				free(p1);
				free(p2);
				return -1;
			}
			v->owner[c - 2] = ni;
		}
	}
	return 0;
}

/* While the tree loads, a folder's clusters are claimed as soon as its
 * chain is known: folders never share clusters in a sound volume, so one
 * already claimed means a folder is (directly or not) its own sub-folder,
 * or cross-linked with another.  Stop there instead of reading the same
 * folders over and over.  vol_load's vol_claim then skips them. */
int vol_claim_dir(vol_t *v, uint32_t ni, const char *what)
{
	const node_t *n = &v->nodes[ni];
	for (uint32_t i = 0; i < n->next; i++) {
		for (uint32_t k = 0; k < n->ext[i].len; k++) {
			uint32_t c = n->ext[i].pstart + k;
			if (v->owner[c - 2] != OWNER_NONE) {
				errmsg("%s: folder structure loops back on itself (cross-linked "
				       "folders); repair the volume first\n", what);
				return -1;
			}
			v->owner[c - 2] = ni;
		}
	}
	return 0;
}

/* ------------------------------------------------------------------ */
/* Open                                                               */
/* ------------------------------------------------------------------ */

static int vol_load(vol_t *v, disk_t *d, bool force);

/* Errors while reading the filesystem are "inconsistent" unless they say
 * otherwise (--json codes). */
int vol_open(vol_t *v, disk_t *d, bool force)
{
	const char *prev = errcode_scope("inconsistent");
	int r = vol_load(v, d, force);
	errcode_scope(prev);
	return r;
}

static int vol_load(vol_t *v, disk_t *d, bool force)
{
	memset(v, 0, sizeof *v);
	v->d = d;
	uint8_t *b = xmalloc_aligned(4096);
	if (disk_read(d, 0, b, 4096) < 0) {
		free(b);
		return -1;
	}
	int fs = vol_probe(b);
	int r;
	if (fs == FS_EXFAT) {
		r = exfat_load(v, b);
	} else if (fs != FS_UNKNOWN) {
		r = fat_load(v, b);
	} else {
		errcode("not_fat");
		errmsg("%s: no FAT or exFAT filesystem found\n", d->spec);
		r = -1;
	}
	free(b);
	if (r < 0)
		goto fail;

	/* Ownership: every cluster belongs to at most one object... */
	for (uint32_t i = 0; i < v->nnodes; i++)
		if (vol_claim(v, i) < 0)
			goto fail;
	/* ...and every owned cluster must be marked allocated. */
	for (uint32_t c = 2; c < v->ncl + 2; c++) {
		uint32_t o = v->owner[c - 2];
		bool busy = cl_busy(v, c);
		bool allocated = v->fs == FS_EXFAT ? (v->bmp[(c - 2) / 8] >> ((c - 2) % 8)) & 1
						   : fat_get(v, c) != 0;
		if (o != OWNER_NONE && !allocated) {
			char *p = node_path(v, o);
			errmsg("%s uses cluster %u, which is marked free\n", p, c);
			free(p);
			goto fail;
		}
		if (o != OWNER_NONE && fat_get(v, c) == fat_bad(v) &&
		    !(v->nodes[o].flags & NF_NOFATCHAIN)) {
			char *p = node_path(v, o);
			errmsg("%s uses cluster %u, which is marked bad\n", p, c);
			free(p);
			goto fail;
		}
		if (busy && o == OWNER_NONE) {
			if (fat_get(v, c) == fat_bad(v))
				v->nbad++;
			else
				v->nlost++;
		}
	}
	if (v->was_dirty && !force) {
		errcode("dirty");
		errmsg(DIRTY_REFUSED);
		goto fail;
	}
	return 0;
fail:
	vol_close(v); /* free what the failed load allocated */
	return -1;
}

void vol_close(vol_t *v)
{
	for (uint32_t i = 0; i < v->nnodes; i++) {
		free(v->nodes[i].name);
		free(v->nodes[i].ext);
	}
	free(v->nodes);
	free(v->owner);
	free(v->busy);
	free(v->fat);
	free(v->fat_dirty);
	free(v->bmp);
	free(v->bmp_dirty);
	free(v->upcase);
	free(v->iobuf);
	memset(v, 0, sizeof *v);
}

/* ------------------------------------------------------------------ */
/* Commits                                                            */
/* ------------------------------------------------------------------ */

int commit_add_span(commit_t *c, uint64_t off, uint32_t len, const uint8_t *before,
		    const uint8_t *after)
{
	if (c->n >= MAX_SPANS) {
		errmsg("internal: too many changes in one step\n");
		return -1;
	}
	span_t *s = &c->s[c->n++];
	s->off = off;
	s->len = len;
	s->before = xmalloc(len);
	s->after = xmalloc(len);
	memcpy(s->before, before, len);
	memcpy(s->after, after, len);
	return 0;
}

int dir_patch(vol_t *v, uint32_t dir, uint64_t off, size_t len, patch_fn fn, void *ctx,
	      commit_t *c)
{
	uint32_t ss = v->ss;
	uint64_t s0 = off / ss, s1 = (off + len - 1) / ss;
	uint32_t nsec = (uint32_t)(s1 - s0 + 1);
	if (nsec > MAX_SPANS)
		return -1;
	uint64_t offs[MAX_SPANS];
	uint8_t *buf = xmalloc((size_t)nsec * ss), *nb = xmalloc((size_t)nsec * ss);
	int rc = -1;
	for (uint32_t k = 0; k < nsec; k++)
		if (node_dir_disk_off(v, dir, (s0 + k) * ss, &offs[k]) < 0 ||
		    disk_read(v->d, offs[k], buf + (size_t)k * ss, ss) < 0)
			goto out;
	memcpy(nb, buf, (size_t)nsec * ss);
	fn(v, nb + (off - s0 * ss), len, ctx);
	for (uint32_t k = 0; k < nsec;) {
		if (!memcmp(buf + (size_t)k * ss, nb + (size_t)k * ss, ss)) {
			k++;
			continue;
		}
		uint32_t e = k + 1;
		while (e < nsec && offs[e] == offs[k] + (uint64_t)(e - k) * ss &&
		       memcmp(buf + (size_t)e * ss, nb + (size_t)e * ss, ss))
			e++;
		if (commit_add_span(c, offs[k], (e - k) * ss, buf + (size_t)k * ss,
				    nb + (size_t)k * ss) < 0)
			goto out;
		k = e;
	}
	rc = 0;
out:
	free(buf);
	free(nb);
	return rc;
}

void commit_free(commit_t *c)
{
	for (int i = 0; i < c->n; i++) {
		free(c->s[i].before);
		free(c->s[i].after);
	}
	c->n = 0;
}

static int commit_write(vol_t *v, const commit_t *c)
{
	for (int i = 0; i < c->n; i++)
		if (disk_write(v->d, c->s[i].off, c->s[i].after, c->s[i].len) < 0)
			return -1;
	return 0;
}

int step_commit(vol_t *v, const commit_t *c, const vchunk_t *vc, uint32_t nvc)
{
	if (vol_flush(v) < 0 || disk_sync(v->d) < 0)
		return MV_ERR;
	int rc;
	if (nvc && (rc = verify_chunks(v, vc, nvc)) != MV_OK)
		return rc;
	if (commit_write(v, c) < 0 || disk_sync(v->d) < 0)
		return MV_FATAL;
	return MV_OK;
}

void fat_link_run(vol_t *v, uint32_t first, uint32_t n, uint32_t next)
{
	for (uint32_t k = 0; k < n; k++)
		fat_set(v, first + k, k + 1 < n ? first + k + 1 : next);
}

void vol_free_extents(vol_t *v, const extent_t *e, uint32_t n)
{
	for (uint32_t i = 0; i < n; i++)
		for (uint32_t k = 0; k < e[i].len; k++) {
			v->owner[e[i].pstart + k - 2] = OWNER_NONE;
			vol_release(v, e[i].pstart + k);
		}
}

int dirent_prepare(vol_t *v, uint32_t ni, uint32_t first, bool nofatchain, commit_t *c)
{
	const node_t *n = &v->nodes[ni];
	bool ex = v->fs == FS_EXFAT;
	struct first_fix f = { n->next ? n->ext[0].pstart : 0, first, nofatchain, v->fs == FS_FAT32,
			       false };
	if (dir_patch(v, n->parent, n->entry_off, ex ? 32u * n->nentries : 32,
		      ex ? exfat_patch_first : fat_patch_first, &f, c) < 0)
		return -1;
	if (f.changed) {
		char *p = node_path(v, ni);
		errmsg("%s: directory entry changed unexpectedly; aborting\n", p);
		free(p);
		return -1;
	}
	return 0;
}

/* Prepare changing FAT entry 'cl' to 'val' in every FAT copy we write. */
int fatlink_prepare(vol_t *v, uint32_t cl, uint32_t val, commit_t *c)
{
	size_t off, w;
	fat_entry_pos(v, cl, &off, &w);
	uint32_t s0 = (uint32_t)(off / v->ss), s1 = (uint32_t)((off + w - 1) / v->ss);
	uint32_t len = (s1 - s0 + 1) * v->ss;
	uint8_t *before = xmalloc(len), *after = xmalloc(len);
	uint8_t dirty[2] = { v->fat_dirty[s0], v->fat_dirty[s1] };
	uint32_t old = fat_get(v, cl);
	memcpy(before, v->fat + (size_t)s0 * v->ss, len);
	fat_set(v, cl, val);
	memcpy(after, v->fat + (size_t)s0 * v->ss, len);
	fat_set(v, cl, old);
	v->fat_dirty[s0] = dirty[0];
	v->fat_dirty[s1] = dirty[1];
	int r = 0;
	for (uint32_t k = 0; k < v->nfats && r == 0; k++) {
		uint32_t copy = (v->fat_active + k) % v->nfats;
		if (!v->fat_mirror && copy != v->fat_active)
			continue;
		r = commit_add_span(c, v->fat_off + (uint64_t)copy * v->fat_bytes + (uint64_t)s0 * v->ss,
				    len, before, after);
	}
	free(before);
	free(after);
	return r;
}
