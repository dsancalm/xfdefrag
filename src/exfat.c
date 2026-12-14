/* SPDX-License-Identifier: MIT
 *
 * exFAT support (Microsoft exFAT File System Specification, 2019).
 */
#include "xfdefrag.h"

#include <stdlib.h>
#include <string.h>

#define EX_END       0x00
#define EX_BITMAP    0x81
#define EX_UPCASE    0x82
#define EX_LABEL     0x83
#define EX_FILE      0x85
#define EX_STREAM    0xC0
#define EX_NAME      0xC1

#define EX_ATTR_DIR  0x10

#define EX_FLAG_ALLOC     0x01
#define EX_FLAG_NOFATCHAIN 0x02

uint16_t exfat_set_checksum(const uint8_t *set, size_t len)
{
	uint16_t c = 0;
	for (size_t i = 0; i < len; i++) {
		if (i == 2 || i == 3)
			continue;
		c = (uint16_t)(((c & 1) ? 0x8000 : 0) + (c >> 1) + set[i]);
	}
	return c;
}

static uint32_t boot_checksum(const uint8_t *s, uint32_t ss)
{
	uint32_t sum = 0;
	for (uint32_t i = 0; i < 11 * ss; i++) {
		if (i == 106 || i == 107 || i == 112)
			continue;
		sum = ((sum & 1) ? 0x80000000u : 0) + (sum >> 1) + s[i];
	}
	return sum;
}

/* Are clusters [fc, fc+cnt) all inside the volume?  (no overflow) */
static bool range_valid(const vol_t *v, uint32_t fc, uint64_t cnt)
{
	return cnt && cl_valid(v, fc) && cnt <= (uint64_t)v->ncl - (fc - 2);
}

/* Clusters of a system object (bitmap, up-case table, vendor data):
 * use the FAT chain if it is valid, otherwise assume contiguous. */
static int sys_object(vol_t *v, uint32_t parent, const char *name, uint32_t fc, uint64_t len,
		      bool nofatchain, uint32_t *out)
{
	uint32_t ni = node_new(v, parent, N_SYS, name);
	node_t *n = &v->nodes[ni];
	n->size = n->valid = len;
	if (out)
		*out = ni;
	if (!fc || !len)
		return 0;
	uint64_t cnt = (len + v->cs - 1) / v->cs;
	if (cnt > v->ncl) {
		errmsg("%s: size larger than the volume\n", name);
		return -1;
	}
	if (!nofatchain && walk_chain(v, fc, (uint32_t)cnt, n, NULL) == 0)
		return 0;
	n->next = 0;
	n->nclusters = 0;
	if (!range_valid(v, fc, cnt)) {
		errmsg("%s: invalid cluster range\n", name);
		return -1;
	}
	node_append(n, fc, (uint32_t)cnt);
	n->flags |= NF_NOFATCHAIN;
	return 0;
}

/* Parse one directory's entries, creating child nodes. */
static int parse_dir(vol_t *v, uint32_t dni, uint32_t **queue, uint32_t *qn, uint32_t *qcap,
		     uint64_t *dircl)
{
	uint8_t *data;
	uint64_t len;
	if (node_read_data(v, dni, &data, &len) < 0)
		return -1;
	if (v->nodes[dni].type != N_ROOT && v->nodes[dni].size < len)
		len = v->nodes[dni].size;
	bool is_root = v->nodes[dni].type == N_ROOT;
	char *dpath = node_path(v, dni);
	int rc = -1;

	for (uint64_t off = 0; off + 32 <= len;) {
		const uint8_t *e = data + off;
		uint8_t t = e[0];
		if (t == EX_END)
			break;
		if (!(t & 0x80)) { /* unused / deleted */
			off += 32;
			continue;
		}
		if (t == EX_BITMAP || t == EX_UPCASE || t == EX_LABEL) {
			if (!is_root) {
				errmsg("%s: unexpected system entry 0x%02X outside the root directory\n",
				       dpath, t);
				goto out;
			}
			if (t == EX_BITMAP) {
				if (e[1] & 1) {
					errcode("unsupported");
					errmsg("second allocation bitmap (TexFAT) is not supported\n");
					goto out;
				}
				if (v->bmp_node) {
					errmsg("more than one allocation bitmap\n");
					goto out;
				}
				if (sys_object(v, dni, "$AllocationBitmap", rd32(e + 20), rd64(e + 24),
					       false, &v->bmp_node) < 0)
					goto out;
			} else if (t == EX_UPCASE) {
				if (sys_object(v, dni, "$UpCase", rd32(e + 20), rd64(e + 24), false,
					       NULL) < 0)
					goto out;
			} else {
				uint8_t cnt = e[1] > 11 ? 11 : e[1];
				uint16_t name[11];
				for (int i = 0; i < cnt; i++)
					name[i] = rd16(e + 2 + 2 * i);
				utf16_to_utf8(name, cnt, v->label, sizeof v->label);
				sanitize_display(v->label);
			}
			off += 32;
			continue;
		}
		if (t != EX_FILE) {
			if ((t & 0x40) == 0 && (t & 0x20)) {
				/* benign primary (GUID, TexFAT padding, ...): may own clusters */
				uint8_t sc = e[1];
				if (rd16(e + 4) & EX_FLAG_ALLOC) {
					if (sys_object(v, dni, "<vendor data>", rd32(e + 20), rd64(e + 24),
						       rd16(e + 4) & EX_FLAG_NOFATCHAIN, NULL) < 0)
						goto out;
				}
				off += 32ull * (1 + sc);
				continue;
			}
			errcode("unsupported");
			errmsg("%s: unknown %s directory entry type 0x%02X; refusing to modify "
			       "this volume\n", dpath, (t & 0x40) ? "secondary" : "critical", t);
			goto out;
		}

		/* File directory entry set */
		uint8_t sc = e[1];
		if (sc < 2 || sc > 18 || off + 32ull * (1 + sc) > len) {
			errmsg("%s: corrupt directory entry set at offset %llu\n", dpath,
			       (unsigned long long)off);
			goto out;
		}
		size_t setlen = 32u * (1u + sc);
		if (exfat_set_checksum(e, setlen) != rd16(e + 2)) {
			errmsg("%s: directory entry checksum mismatch at offset %llu\n", dpath,
			       (unsigned long long)off);
			goto out;
		}
		const uint8_t *s = e + 32;
		if (s[0] != EX_STREAM) {
			errmsg("%s: missing stream extension entry at offset %llu\n", dpath,
			       (unsigned long long)off);
			goto out;
		}
		uint8_t sflags = s[1];
		uint8_t namelen = s[3];
		uint64_t vdl = rd64(s + 8);
		uint32_t fc = rd32(s + 20);
		uint64_t dlen = rd64(s + 24);
		uint16_t attrs = rd16(e + 4);
		uint32_t nname = (namelen + 14u) / 15u;
		if (namelen == 0 || nname + 1 > sc) {
			errmsg("%s: invalid name length in entry at offset %llu\n", dpath,
			       (unsigned long long)off);
			goto out;
		}
		uint16_t uname[255 + 15];
		for (uint32_t k = 0; k < nname; k++) {
			const uint8_t *ne = e + 32u * (2 + k);
			if (ne[0] != EX_NAME) {
				errmsg("%s: missing file name entry at offset %llu\n", dpath,
				       (unsigned long long)off);
				goto out;
			}
			for (int i = 0; i < 15; i++)
				uname[k * 15 + i] = rd16(ne + 2 + 2 * i);
		}
		char name[1024];
		utf16_to_utf8(uname, namelen, name, sizeof name);

		bool isdir = attrs & EX_ATTR_DIR;
		bool jf = is_journal_file(dni, name, isdir) && (attrs & 0x04); /* system: see fat.c */
		uint32_t ni = node_new(v, dni, isdir ? N_DIR : jf ? N_SYS : N_FILE, name);
		node_t *n = &v->nodes[ni];
		n->entry_off = off;
		n->nentries = (uint16_t)(1 + sc);
		n->size = dlen;
		n->valid = isdir ? dlen : vdl;
		n->flags = jf ? 0 : NF_MOVABLE; /* our journal file is never moved */
		char *path = node_path(v, ni);

		/* extra secondary entries (vendor extensions) */
		for (uint32_t k = 2 + nname; k <= sc; k++) {
			const uint8_t *x = e + 32u * k;
			if (!(x[0] & 0x80))
				continue;
			if (!(x[0] & 0x20)) {
				errcode("unsupported");
				errmsg("%s: unknown critical entry type 0x%02X; refusing to modify "
				       "this volume\n", path, x[0]);
				free(path);
				goto out;
			}
			if (x[1] & EX_FLAG_ALLOC) {
				if (sys_object(v, ni, "<vendor allocation>", rd32(x + 20), rd64(x + 24),
					       x[1] & EX_FLAG_NOFATCHAIN, NULL) < 0) {
					free(path);
					goto out;
				}
				n = &v->nodes[ni];
			}
		}

		if (vdl > dlen) {
			errmsg("%s: valid data length exceeds the file size\n", path);
			free(path);
			goto out;
		}
		if (!(sflags & EX_FLAG_ALLOC) || fc == 0) {
			if (fc != 0 || dlen != 0) {
				errmsg("%s: inconsistent allocation (cluster %u, size %llu)\n", path, fc,
				       (unsigned long long)dlen);
				free(path);
				goto out;
			}
		} else {
			uint64_t cnt = (dlen + v->cs - 1) / v->cs;
			if (cnt == 0 || cnt > v->ncl) {
				errmsg("%s: invalid size %llu for allocated file\n", path,
				       (unsigned long long)dlen);
				free(path);
				goto out;
			}
			if (sflags & EX_FLAG_NOFATCHAIN) {
				if (!range_valid(v, fc, cnt)) {
					errmsg("%s: clusters outside the volume\n", path);
					free(path);
					goto out;
				}
				node_append(n, fc, (uint32_t)cnt);
				n->flags |= NF_NOFATCHAIN;
			} else if (walk_chain(v, fc, (uint32_t)cnt, n, path) < 0) {
				free(path);
				goto out;
			}
		}
		free(path);
		if (isdir) {
			/* In a sound volume folders never share clusters, so their
			 * total is bounded by the cluster count.  More means a folder
			 * is (directly or not) its own sub-folder: stop instead of
			 * looping forever. */
			*dircl += n->nclusters;
			if (*dircl > v->ncl) {
				errmsg("%s: folder structure loops back on itself (cross-linked "
				       "folders); repair the volume first\n", dpath);
				goto out;
			}
			v->ndirs++;
			if (*qn == *qcap) {
				*qcap = *qcap ? *qcap * 2 : 64;
				*queue = xrealloc(*queue, *qcap * sizeof(uint32_t));
			}
			(*queue)[(*qn)++] = ni;
		} else if (!jf) {
			v->nfiles++;
		}
		off += setlen;
	}
	rc = 0;
out:
	free(dpath);
	free(data);
	return rc;
}

int exfat_load(vol_t *v, const uint8_t *b)
{
	v->fs = FS_EXFAT;
	v->fsname = "exFAT";
	for (int i = 11; i < 64; i++) {
		if (b[i]) {
			errmsg("invalid exFAT boot sector\n");
			return -1;
		}
	}
	uint64_t vol_len = rd64(b + 72);
	uint32_t fat_off = rd32(b + 80), fat_len = rd32(b + 84);
	uint32_t heap = rd32(b + 88), ncl = rd32(b + 92), root = rd32(b + 96);
	uint16_t rev = rd16(b + 104), flags = rd16(b + 106);
	uint8_t bps = b[108], spc = b[109], nfats = b[110];
	v->serial = rd32(b + 100);

	if (bps < 9 || bps > 12 || spc > 25 - bps || (rev >> 8) != 1 || rd16(b + 510) != 0xAA55) {
		errmsg("unsupported or corrupt exFAT boot sector\n");
		return -1;
	}
	if (nfats != 1) {
		errcode("unsupported");
		errmsg("exFAT volumes with %u FATs (TexFAT) are not supported\n", nfats);
		return -1;
	}
	if (flags & 1) {
		errcode("unsupported");
		errmsg("exFAT volume uses the second FAT; not supported\n");
		return -1;
	}
	v->was_dirty = flags & 2;
	if (flags & 4)
		warnmsg("the volume reports media failures (bad sectors)\n");
	v->ss = 1u << bps;
	v->cs = v->ss << spc;
	v->ncl = ncl;
	v->nfats = 1;
	v->fat_mirror = false;
	v->fat_off = (uint64_t)fat_off * v->ss;
	v->fat_bytes = fat_len * v->ss;
	v->heap_off = (uint64_t)heap * v->ss;
	v->vol_bytes = vol_len * v->ss;

	if (fat_off < 24 || (uint64_t)fat_len * v->ss < ((uint64_t)ncl + 2) * 4 ||
	    heap < (uint64_t)fat_off + fat_len || ncl < 1 || ncl > 0xFFFFFFF5u ||
	    vol_len <= heap || vol_len > (UINT64_MAX >> bps) ||
	    (uint64_t)ncl > ((vol_len - heap) >> spc) || root < 2 || root - 2 >= ncl) {
		errmsg("inconsistent exFAT geometry in boot sector\n");
		return -1;
	}
	if (v->d->size && v->vol_bytes > v->d->size - v->d->base) {
		errmsg("the filesystem is larger than the device (truncated image?)\n");
		return -1;
	}

	/* main boot region checksum */
	uint8_t *br = xmalloc_aligned(12u * v->ss);
	if (disk_read(v->d, 0, br, 12u * v->ss) < 0) {
		free(br);
		return -1;
	}
	uint32_t sum = boot_checksum(br, v->ss);
	for (uint32_t i = 0; i < v->ss / 4; i++) {
		if (rd32(br + 11u * v->ss + 4 * i) != sum) {
			free(br);
			errmsg("exFAT boot region checksum mismatch; repair the volume first\n");
			return -1;
		}
	}
	free(br);

	/* FAT */
	uint64_t need = ((uint64_t)ncl + 2) * 4;
	if (need > UINT32_MAX - v->ss) {
		/* the in-memory FAT is sized with 32-bit arithmetic */
		errcode("unsupported");
		errmsg("volumes with more than %u clusters are not supported\n",
		       (uint32_t)((UINT32_MAX - v->ss) / 4 - 2));
		return -1;
	}
	v->fat_mem = (uint32_t)((need + v->ss - 1) / v->ss * v->ss);
	v->fat = xmalloc_aligned(v->fat_mem);
	v->fat_dirty = xcalloc(v->fat_mem / v->ss, 1);
	if (disk_read(v->d, v->fat_off, v->fat, v->fat_mem) < 0)
		return -1;

	v->busy = xcalloc((ncl + 63) / 64, sizeof(uint64_t));
	v->owner = xmalloc((size_t)ncl * sizeof(uint32_t));
	memset(v->owner, 0xFF, (size_t)ncl * sizeof(uint32_t));

	/* tree */
	uint32_t r = node_new(v, 0, N_ROOT, NULL);
	if (walk_chain(v, root, 0, &v->nodes[r], "root directory") < 0)
		return -1;
	v->nodes[r].size = v->nodes[r].valid = (uint64_t)v->nodes[r].nclusters * v->cs;

	uint32_t *queue = NULL, qn = 0, qcap = 0;
	uint64_t dircl = v->nodes[r].nclusters;
	if (parse_dir(v, r, &queue, &qn, &qcap, &dircl) < 0) {
		free(queue);
		return -1;
	}
	for (uint32_t qi = 0; qi < qn; qi++) {
		if (parse_dir(v, queue[qi], &queue, &qn, &qcap, &dircl) < 0) {
			free(queue);
			return -1;
		}
	}
	free(queue);

	/* allocation bitmap */
	if (!v->bmp_node) {
		errmsg("no allocation bitmap found in the root directory\n");
		return -1;
	}
	node_t *bn = &v->nodes[v->bmp_node];
	uint64_t bbytes = ((uint64_t)ncl + 7) / 8;
	if (bn->size < bbytes || !bn->nclusters) {
		errmsg("allocation bitmap is too small\n");
		return -1;
	}
	v->bmp_mem = (uint32_t)((bbytes + v->ss - 1) / v->ss * v->ss);
	v->bmp = xmalloc_aligned(v->bmp_mem);
	v->bmp_dirty = xcalloc(v->bmp_mem / v->ss, 1);
	for (uint32_t s = 0; s < v->bmp_mem / v->ss; s++) {
		uint64_t off;
		if (node_dir_disk_off(v, v->bmp_node, (uint64_t)s * v->ss, &off) < 0 ||
		    disk_read(v->d, off, v->bmp + (size_t)s * v->ss, v->ss) < 0)
			return -1;
	}
	uint32_t bad = fat_bad(v);
	for (uint32_t i = 0; i < ncl; i++) {
		if ((v->bmp[i / 8] >> (i % 8)) & 1)
			bit_set(v->busy, i);
		else if (fat_get(v, i + 2) == bad)
			bit_set(v->busy, i); /* never use clusters marked bad */
	}
	return 0;
}

int exfat_dirent_prepare(vol_t *v, uint32_t ni, uint32_t first, bool nofatchain, commit_t *c)
{
	const node_t *n = &v->nodes[ni];
	uint32_t ss = v->ss;
	uint64_t setlen = 32ull * n->nentries;
	uint64_t s0 = n->entry_off / ss, s1 = (n->entry_off + setlen - 1) / ss;
	uint32_t nsec = (uint32_t)(s1 - s0 + 1);
	uint64_t offs[8];
	if (nsec > 8)
		return -1;
	uint8_t *buf = xmalloc((size_t)nsec * ss), *nb = xmalloc((size_t)nsec * ss);
	int rc = -1;
	for (uint32_t k = 0; k < nsec; k++) {
		if (node_dir_disk_off(v, n->parent, (s0 + k) * ss, &offs[k]) < 0 ||
		    disk_read(v->d, offs[k], buf + (size_t)k * ss, ss) < 0)
			goto out;
	}
	uint8_t *set = buf + (n->entry_off - s0 * ss);
	uint32_t cur = n->next ? n->ext[0].pstart : 0;
	if (set[0] != EX_FILE || set[32] != EX_STREAM ||
	    exfat_set_checksum(set, (size_t)setlen) != rd16(set + 2) || rd32(set + 52) != cur) {
		char *p = node_path(v, ni);
		errmsg("%s: directory entry changed unexpectedly; aborting\n", p);
		free(p);
		goto out;
	}
	memcpy(nb, buf, (size_t)nsec * ss);
	uint8_t *ns = nb + (n->entry_off - s0 * ss);
	wr32(ns + 32 + 20, first);
	if (nofatchain)
		ns[33] |= EX_FLAG_NOFATCHAIN;
	else
		ns[33] &= (uint8_t)~EX_FLAG_NOFATCHAIN;
	wr16(ns + 2, exfat_set_checksum(ns, (size_t)setlen));

	/* one span per group of changed sectors that are adjacent on disk */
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

int exfat_set_dirty(vol_t *v, bool dirty)
{
	uint8_t *b = xmalloc_aligned(v->ss);
	int rc = -1;
	if (disk_read(v->d, 0, b, v->ss) == 0) {
		uint16_t f = rd16(b + 106);
		f = dirty ? (uint16_t)(f | 2) : (uint16_t)(f & ~2);
		wr16(b + 106, f);
		rc = disk_write(v->d, 0, b, v->ss);
	}
	free(b);
	return rc;
}

int exfat_load_upcase(vol_t *v)
{
	if (v->upcase)
		return 0;
	uint32_t ui = 0;
	for (uint32_t i = 1; i < v->nnodes; i++)
		if (v->nodes[i].type == N_SYS && v->nodes[i].name &&
		    !strcmp(v->nodes[i].name, "$UpCase"))
			ui = i;
	v->upcase = xmalloc(65536 * sizeof(uint16_t));
	for (uint32_t i = 0; i < 65536; i++)
		v->upcase[i] = (uint16_t)i;
	if (!ui) {
		for (uint32_t i = 'a'; i <= 'z'; i++)
			v->upcase[i] = (uint16_t)(i - 32);
		return 0;
	}
	uint8_t *data;
	uint64_t len;
	if (node_read_data(v, ui, &data, &len) < 0)
		return -1;
	if (len > v->nodes[ui].size)
		len = v->nodes[ui].size;
	uint32_t ch = 0;
	for (uint64_t i = 0; i + 1 < len && ch < 65536; i += 2) {
		uint16_t x = rd16(data + i);
		if (x == 0xFFFF && i + 3 < len) {
			ch += rd16(data + i + 2);
			i += 2;
		} else {
			v->upcase[ch++] = x;
		}
	}
	free(data);
	return 0;
}

uint16_t exfat_name_hash(const vol_t *v, const uint16_t *name, size_t n)
{
	uint16_t h = 0;
	for (size_t i = 0; i < n; i++) {
		uint16_t u = v->upcase[name[i]];
		uint8_t bytes[2] = { (uint8_t)u, (uint8_t)(u >> 8) };
		for (int k = 0; k < 2; k++)
			h = (uint16_t)(((h & 1) ? 0x8000 : 0) + (h >> 1) + bytes[k]);
	}
	return h;
}
