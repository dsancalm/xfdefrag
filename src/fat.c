/* SPDX-License-Identifier: MIT
 *
 * FAT12 / FAT16 / FAT32 support (Microsoft FAT specification, 2005).
 */
#include "xfdefrag.h"

#include <stdlib.h>
#include <string.h>

#define ATTR_LFN   0x0F
#define ATTR_LABEL 0x08
#define ATTR_DIR   0x10

static const uint16_t cp437_high[128] = {
	0x00C7, 0x00FC, 0x00E9, 0x00E2, 0x00E4, 0x00E0, 0x00E5, 0x00E7, 0x00EA, 0x00EB, 0x00E8,
	0x00EF, 0x00EE, 0x00EC, 0x00C4, 0x00C5, 0x00C9, 0x00E6, 0x00C6, 0x00F4, 0x00F6, 0x00F2,
	0x00FB, 0x00F9, 0x00FF, 0x00D6, 0x00DC, 0x00A2, 0x00A3, 0x00A5, 0x20A7, 0x0192, 0x00E1,
	0x00ED, 0x00F3, 0x00FA, 0x00F1, 0x00D1, 0x00AA, 0x00BA, 0x00BF, 0x2310, 0x00AC, 0x00BD,
	0x00BC, 0x00A1, 0x00AB, 0x00BB, 0x2591, 0x2592, 0x2593, 0x2502, 0x2524, 0x2561, 0x2562,
	0x2556, 0x2555, 0x2563, 0x2551, 0x2557, 0x255D, 0x255C, 0x255B, 0x2510, 0x2514, 0x2534,
	0x252C, 0x251C, 0x2500, 0x253C, 0x255E, 0x255F, 0x255A, 0x2554, 0x2569, 0x2566, 0x2560,
	0x2550, 0x256C, 0x2567, 0x2568, 0x2564, 0x2565, 0x2559, 0x2558, 0x2552, 0x2553, 0x256B,
	0x256A, 0x2518, 0x250C, 0x2588, 0x2584, 0x258C, 0x2590, 0x2580, 0x03B1, 0x00DF, 0x0393,
	0x03C0, 0x03A3, 0x03C3, 0x00B5, 0x03C4, 0x03A6, 0x0398, 0x03A9, 0x03B4, 0x221E, 0x03C6,
	0x03B5, 0x2229, 0x2261, 0x00B1, 0x2265, 0x2264, 0x2320, 0x2321, 0x00F7, 0x2248, 0x00B0,
	0x2219, 0x00B7, 0x221A, 0x207F, 0x00B2, 0x25A0, 0x00A0,
};

uint8_t sfn_checksum(const uint8_t *name)
{
	uint8_t s = 0;
	for (int i = 0; i < 11; i++)
		s = (uint8_t)(((s & 1) << 7) + (s >> 1) + name[i]);
	return s;
}

static void sfn_to_utf8(const uint8_t *e, char *out, size_t outsz)
{
	uint16_t u[13];
	size_t n = 0;
	int last = 7;
	while (last >= 0 && e[last] == ' ')
		last--;
	for (int i = 0; i <= last; i++) {
		uint8_t c = (i == 0 && e[0] == 0x05) ? 0xE5 : e[i];
		if ((e[12] & 0x08) && c >= 'A' && c <= 'Z')
			c += 32;
		u[n++] = c < 0x80 ? c : cp437_high[c - 0x80];
	}
	int elast = 10;
	while (elast >= 8 && e[elast] == ' ')
		elast--;
	if (elast >= 8) {
		u[n++] = '.';
		for (int i = 8; i <= elast; i++) {
			uint8_t c = e[i];
			if ((e[12] & 0x10) && c >= 'A' && c <= 'Z')
				c += 32;
			u[n++] = c < 0x80 ? c : cp437_high[c - 0x80];
		}
	}
	utf16_to_utf8(u, n, out, outsz);
}

/* Volume label (11 OEM bytes, boot sector or root folder entry) as UTF-8;
 * "NO NAME" means none. */
static void label_to_utf8(const uint8_t *b, char *out, size_t outsz)
{
	uint16_t u[11];
	size_t n = 0;
	while (n < 11 && b[n])
		n++;
	while (n > 0 && b[n - 1] == ' ')
		n--;
	if (n == 7 && !memcmp(b, "NO NAME", 7))
		n = 0;
	for (size_t i = 0; i < n; i++)
		u[i] = b[i] < 0x80 ? b[i] : cp437_high[b[i] - 0x80];
	utf16_to_utf8(u, n, out, outsz);
	sanitize_display(out);
}

static void push_queue(uint32_t **q, uint32_t *n, uint32_t *cap, uint32_t v)
{
	if (*n == *cap) {
		*cap = *cap ? *cap * 2 : 64;
		*q = xrealloc(*q, *cap * sizeof(uint32_t));
	}
	(*q)[(*n)++] = v;
}

static int parse_dir(vol_t *v, uint32_t dni, uint32_t **queue, uint32_t *qn, uint32_t *qcap,
		     uint64_t *dircl)
{
	uint8_t *data;
	uint64_t len;
	if (node_read_data(v, dni, &data, &len) < 0)
		return -1;
	bool is_root = v->nodes[dni].type == N_ROOT;
	int rc = -1;

	uint16_t lfn[20 * 13 + 1];
	int lfn_next = 0; /* next expected ordinal; 0 = complete, -1 = none */
	int lfn_count = 0;
	uint8_t lfn_cks = 0;
	lfn_next = -1;
	bool label_seen = false;

	for (uint64_t off = 0; off + 32 <= len; off += 32) {
		const uint8_t *e = data + off;
		if (e[0] == 0x00)
			break;
		if (e[0] == 0xE5) {
			lfn_next = -1;
			continue;
		}
		uint8_t attr = e[11];
		if ((attr & 0x3F) == ATTR_LFN) {
			int ord = e[0] & 0x1F;
			if (e[0] & 0x40) {
				if (ord < 1 || ord > 20) {
					lfn_next = -1;
					continue;
				}
				for (int i = 0; i < 20 * 13 + 1; i++)
					lfn[i] = 0;
				lfn_cks = e[13];
				lfn_count = 0;
			} else if (lfn_next <= 0 || ord != lfn_next || e[13] != lfn_cks) {
				lfn_next = -1;
				continue;
			}
			int base = (ord - 1) * 13;
			static const int pos[13] = { 1, 3, 5, 7, 9, 14, 16, 18, 20, 22, 24, 28, 30 };
			for (int i = 0; i < 13; i++)
				lfn[base + i] = rd16(e + pos[i]);
			lfn_count++;
			lfn_next = ord - 1;
			continue;
		}
		if (attr & ATTR_LABEL) {
			/* the root folder's label entry wins over the boot sector's
			 * copy, as for libblkid (LABEL) and Windows */
			if (is_root && !label_seen) {
				label_to_utf8(e, v->label, sizeof v->label);
				label_seen = true;
			}
			lfn_next = -1;
			continue;
		}
		if (e[0] == '.' && (e[1] == ' ' || (e[1] == '.' && e[2] == ' '))) {
			lfn_next = -1;
			continue;
		}

		char name[1024];
		int nentries = 1;
		if (lfn_next == 0 && lfn_cks == sfn_checksum(e)) {
			size_t n = 0;
			while (n < 20 * 13 && lfn[n] != 0x0000 && lfn[n] != 0xFFFF)
				n++;
			utf16_to_utf8(lfn, n, name, sizeof name);
			nentries += lfn_count;
		} else {
			sfn_to_utf8(e, name, sizeof name);
		}
		lfn_next = -1;

		uint32_t fc = rd16(e + 26);
		if (v->fs == FS_FAT32)
			fc |= (uint32_t)rd16(e + 20) << 16;
		uint32_t size = rd32(e + 28);
		bool isdir = attr & ATTR_DIR;

		uint32_t ni = node_new(v, dni, isdir ? N_DIR : N_FILE, name);
		node_t *n = &v->nodes[ni];
		n->entry_off = off;
		n->nentries = (uint16_t)nentries;
		char *path = node_path(v, ni);
		if (isdir) {
			/* Directories are left in place: moving one would also require
			 * rewriting the ".." entries of its subdirectories. */
			if (fc == 0 || walk_chain(v, fc, 0, n, path) < 0) {
				if (fc == 0)
					errmsg("%s: directory without clusters\n", path);
				free(path);
				goto out;
			}
			n = &v->nodes[ni];
			n->size = n->valid = (uint64_t)n->nclusters * v->cs;
			/* folders never share clusters in a sound volume; more than
			 * the volume holds means a folder contains itself */
			*dircl += n->nclusters;
			if (*dircl > v->ncl) {
				errmsg("%s: folder structure loops back on itself (cross-linked "
				       "folders); repair the volume first\n", path);
				free(path);
				goto out;
			}
			v->ndirs++;
			push_queue(queue, qn, qcap, ni);
		} else {
			/* ours carries the system attribute; a user's file of that name is not ours */
			bool jf = is_journal_file(dni, name, false) && (attr & 0x04);
			n->size = n->valid = size;
			n->flags = jf ? 0 : NF_MOVABLE;
			if (jf)
				n->type = N_SYS; /* ours: never moved, not reported */
			uint32_t cnt = (uint32_t)(((uint64_t)size + v->cs - 1) / v->cs);
			if (cnt == 0 && fc != 0) {
				errmsg("%s: empty file has clusters allocated\n", path);
				free(path);
				goto out;
			}
			if (cnt && (fc == 0 || walk_chain(v, fc, cnt, n, path) < 0)) {
				if (fc == 0)
					errmsg("%s: file has a size but no clusters\n", path);
				free(path);
				goto out;
			}
			if (!jf)
				v->nfiles++;
		}
		free(path);
	}
	rc = 0;
out:
	free(data);
	return rc;
}

int fat_load(vol_t *v, const uint8_t *b)
{
	uint32_t ss = rd16(b + 11), spc = b[13], rsvd = rd16(b + 14), nfats = b[16];
	uint32_t rootent = rd16(b + 17), fatsz16 = rd16(b + 22);
	uint32_t tot = rd16(b + 19) ? rd16(b + 19) : rd32(b + 32);
	uint32_t fatsz = fatsz16 ? fatsz16 : rd32(b + 36);
	uint32_t rootsec = (rootent * 32 + ss - 1) / ss;
	uint64_t first = rsvd + (uint64_t)nfats * fatsz + rootsec;

	v->fs = vol_probe(b);
	if ((uint64_t)fatsz * ss > UINT32_MAX) {
		errmsg("FAT size in the boot sector is out of range\n");
		return -1;
	}
	v->fsname = v->fs == FS_FAT12 ? "FAT12" : v->fs == FS_FAT16 ? "FAT16" : "FAT32";
	v->ss = ss;
	v->cs = ss * spc;
	v->ncl = (uint32_t)((tot - first) / spc);
	v->nfats = nfats;
	v->fat_off = (uint64_t)rsvd * ss;
	v->fat_bytes = fatsz * ss;
	v->heap_off = first * ss;
	v->vol_bytes = (uint64_t)tot * ss;
	v->fat_mirror = true;
	v->fat_active = 0;

	const uint8_t *ext = b + 36; /* FAT12/16 extended BPB */
	uint32_t root_cluster = 0;
	if (v->fs == FS_FAT32) {
		if (rootent != 0 || fatsz16 != 0 || rd16(b + 42) != 0) {
			errcode("unsupported");
			errmsg("unsupported FAT32 variant\n");
			return -1;
		}
		uint16_t xf = rd16(b + 40);
		if (xf & 0x80) {
			v->fat_mirror = false;
			v->fat_active = xf & 0x0F;
			if (v->fat_active >= nfats) {
				errmsg("invalid active FAT number\n");
				return -1;
			}
		}
		root_cluster = rd32(b + 44);
		uint16_t fsi = rd16(b + 48);
		if (fsi >= 1 && fsi < rsvd)
			v->fsinfo_sec = fsi;
		ext = b + 64;
	} else {
		v->root_off = (rsvd + (uint64_t)nfats * fatsz) * ss;
		v->root_bytes = rootent * 32;
		if (!rootent) {
			if (!fatsz16) /* FAT32 layout, but FAT type is set by the cluster count */
				errmsg("FAT32 volume with only %u clusters (FAT32 needs at least 65525); "
				       "this layout is not supported\n", v->ncl);
			else
				errmsg("FAT12/16 volume without root directory entries\n");
			return -1;
		}
	}
	/* one commit holds a span per FAT copy written (commit_add_span) */
	if (v->fat_mirror && nfats > MAX_SPANS && (v->d->writable || v->d->dry_run)) {
		errcode("unsupported");
		errmsg("volumes with more than %d FAT copies are not supported\n", MAX_SPANS);
		return -1;
	}
	bool has_ext = ext[2] == 0x29 || ext[2] == 0x28;
	if (has_ext)
		v->serial = rd32(ext + 3);
	if (ext[2] == 0x29)
		label_to_utf8(ext + 7, v->label, sizeof v->label);

	uint64_t need = v->fs == FS_FAT32 ? ((uint64_t)v->ncl + 2) * 4
		      : v->fs == FS_FAT16 ? ((uint64_t)v->ncl + 2) * 2
					  : (((uint64_t)v->ncl + 2) * 3 + 1) / 2;
	if (v->fs == FS_FAT32 && v->ncl > 0x0FFFFFF5u) {
		/* higher cluster numbers collide with the bad/end-of-chain markers */
		errmsg("too many clusters for FAT32\n");
		return -1;
	}
	if (need > v->fat_bytes) {
		errmsg("FAT is too small for the number of clusters\n");
		return -1;
	}
	if (v->d->size && v->vol_bytes > v->d->size - v->d->base) {
		errmsg("the filesystem is larger than the device (truncated image?)\n");
		return -1;
	}
	v->fat_mem = (uint32_t)((need + 1 + ss - 1) / ss * ss);
	if (v->fat_mem > v->fat_bytes)
		v->fat_mem = v->fat_bytes;
	v->fat = xmalloc_aligned(v->fat_mem);
	v->fat_dirty = xcalloc(v->fat_mem / ss, 1);
	if (fat_read_copy(v, v->fat_active, v->fat) < 0)
		return -1;

	/* dirty state: FAT[1] "clean shutdown" bit (FAT16/32) and the boot
	 * sector state byte that Linux sets while mounted */
	uint32_t f1 = fat_get(v, 1);
	if (v->fs == FS_FAT16 && !(f1 & 0x8000))
		v->was_dirty = true;
	if (v->fs == FS_FAT32 && !(f1 & 0x08000000))
		v->was_dirty = true;
	if (has_ext && (ext[1] & 0x01))
		v->was_dirty = true;
	if ((v->fs == FS_FAT16 && !(f1 & 0x4000)) || (v->fs == FS_FAT32 && !(f1 & 0x04000000)))
		warnmsg("the volume reports disk I/O errors from a previous mount\n");

	v->busy = xcalloc((v->ncl + 63) / 64, sizeof(uint64_t));
	v->owner = xmalloc((size_t)v->ncl * sizeof(uint32_t));
	memset(v->owner, 0xFF, (size_t)v->ncl * sizeof(uint32_t));
	for (uint32_t c = 2; c < v->ncl + 2; c++)
		if (fat_get(v, c) != 0)
			bit_set(v->busy, c - 2);

	uint32_t r = node_new(v, 0, N_ROOT, NULL);
	if (v->fs == FS_FAT32) {
		if (walk_chain(v, root_cluster, 0, &v->nodes[r], "root directory") < 0)
			return -1;
		v->nodes[r].size = (uint64_t)v->nodes[r].nclusters * v->cs;
	} else {
		v->nodes[r].flags |= NF_FIXEDROOT;
		v->nodes[r].size = v->root_bytes;
	}

	uint32_t *queue = NULL, qn = 0, qcap = 0;
	uint64_t dircl = v->nodes[r].nclusters;
	push_queue(&queue, &qn, &qcap, r);
	for (uint32_t qi = 0; qi < qn; qi++) {
		if (parse_dir(v, queue[qi], &queue, &qn, &qcap, &dircl) < 0) {
			free(queue);
			return -1;
		}
	}
	free(queue);
	return 0;
}

struct fat_first_fix {
	uint32_t cur, first;
	bool fat32;
	bool changed; /* the entry on disk is not the one we read */
};

static void patch_fat_first(vol_t *v, uint8_t *e, size_t len, void *ctx)
{
	struct fat_first_fix *f = ctx;
	(void)v;
	(void)len;
	uint32_t cur = rd16(e + 26) | (f->fat32 ? (uint32_t)rd16(e + 20) << 16 : 0);
	if (e[0] == 0 || e[0] == 0xE5 || (e[11] & 0x3F) == ATTR_LFN || cur != f->cur) {
		f->changed = true;
		return;
	}
	wr16(e + 26, (uint16_t)f->first);
	if (f->fat32)
		wr16(e + 20, (uint16_t)(f->first >> 16));
}

int fat_dirent_prepare(vol_t *v, uint32_t ni, uint32_t first, commit_t *c)
{
	const node_t *n = &v->nodes[ni];
	struct fat_first_fix f = { n->next ? n->ext[0].pstart : 0, first, v->fs == FS_FAT32, false };
	if (dir_patch(v, n->parent, n->entry_off, 32, patch_fat_first, &f, c) < 0)
		return -1;
	if (f.changed) {
		char *p = node_path(v, ni);
		errmsg("%s: directory entry changed unexpectedly; aborting\n", p);
		free(p);
		return -1;
	}
	return 0;
}

/* Keep the FAT32 FSInfo free-cluster count accurate (fsck checks it). */
int fat_update_fsinfo(vol_t *v)
{
	if (v->fs != FS_FAT32 || !v->fsinfo_sec)
		return 0;
	uint8_t *b = xmalloc_aligned(v->ss);
	int rc = 0;
	if (disk_read(v->d, (uint64_t)v->fsinfo_sec * v->ss, b, v->ss) < 0) {
		/* the count is only advisory: do not fail the run over it */
		warnmsg("could not read the FSInfo sector; its free-cluster count was not updated\n");
	} else {
		uint32_t nfree = vol_free_count(v);
		if (rd32(b) == 0x41615252 && rd32(b + 484) == 0x61417272 &&
		    rd32(b + 488) != nfree) {
			wr32(b + 488, nfree);
			rc = disk_write(v->d, (uint64_t)v->fsinfo_sec * v->ss, b, v->ss);
		}
	}
	free(b);
	return rc;
}

int fat_set_dirty(vol_t *v, bool dirty)
{
	if (!dirty && fat_update_fsinfo(v) < 0)
		return -1;
	if (v->fs == FS_FAT16 || v->fs == FS_FAT32) {
		uint32_t bit = v->fs == FS_FAT16 ? 0x8000 : 0x08000000;
		/* anything else still pending goes out in the normal order first */
		if (!dirty && fat_flush(v) < 0)
			return -1;
		uint32_t f1 = fat_get(v, 1);
		fat_set(v, 1, dirty ? (f1 & ~bit) : (f1 | bit));
		return dirty ? fat_flush(v) : fat_flush_mirrors_first(v);
	}
	/* FAT12: use the boot sector state byte (as Linux does) */
	uint8_t *b = xmalloc_aligned(v->ss);
	int rc = -1;
	if (disk_read(v->d, 0, b, v->ss) == 0) {
		if (b[38] == 0x29 || b[38] == 0x28) {
			b[37] = dirty ? (uint8_t)(b[37] | 1) : (uint8_t)(b[37] & ~1);
			rc = disk_write(v->d, 0, b, v->ss);
		} else {
			rc = 0;
		}
	}
	free(b);
	return rc;
}
