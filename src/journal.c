/* SPDX-License-Identifier: Unlicense
 *
 * Crash-recovery journal.
 *
 * Every change tinydefrag makes to a volume is a "move": file data is copied to
 * free clusters, then a single commit (a directory entry or FAT entry write)
 * switches the file over, then the old clusters are freed.  Before a move
 * touches the disk, a record is appended to a journal file on the host:
 *
 *   - the commit sectors' contents before and after the commit,
 *   - the clusters being allocated and the clusters being released.
 *
 * After an interruption (power loss, cable pulled) recovery
 *   1. rolls back the last commit if it was only partly written,
 *   2. frees any journaled cluster that no file owns any more,
 *   3. re-syncs FAT mirrors and marks the volume clean.
 *
 * The volume's dirty flag is set for the whole run.  If the volume has been
 * repaired and mounted since (flag clear), the journal is stale and is
 * discarded rather than applied.
 */
#include "tinydefrag.h"

#include <errno.h>
#include <fcntl.h>
#include <stdlib.h>
#include <string.h>
#include <sys/stat.h>
#include <unistd.h>

#define J_MAGIC     "TDFRAGJ1"
#define J_HDR_SIZE  64
#define J_REC_MAGIC 0x4345524Au /* "JREC" */

typedef struct ident {
	uint32_t fs, serial, ncl, cs;
	uint64_t heap_off;
} ident_t;

static void ident_of(const vol_t *v, ident_t *id)
{
	id->fs = (uint32_t)v->fs;
	id->serial = v->serial;
	id->ncl = v->ncl;
	id->cs = v->cs;
	id->heap_off = v->heap_off;
}

static void default_dir(char *out, size_t n)
{
	const char *e = getenv("TINYDEFRAG_STATE_DIR");
	if (e && *e) {
		snprintf(out, n, "%s", e);
		return;
	}
	plat_state_dir(out, n);
}

/* When running under sudo, keep files owned by the invoking user so that
 * later runs without sudo can still use them.  The state directory is
 * usually in that user's home, so never follow symbolic links here: a
 * planted link must not make root chown (or truncate) another file. */
static bool sudo_ids(uid_t *uid, gid_t *gid)
{
	if (geteuid() != 0)
		return false;
	const char *u = getenv("SUDO_UID"), *g = getenv("SUDO_GID");
	if (!u || !g || !*u || !*g)
		return false;
	char *e1, *e2;
	unsigned long a = strtoul(u, &e1, 10), b = strtoul(g, &e2, 10);
	if (*e1 || *e2)
		return false;
	*uid = (uid_t)a;
	*gid = (gid_t)b;
	return true;
}

static void fix_owner(const char *path)
{
	uid_t u;
	gid_t g;
	if (sudo_ids(&u, &g) && lchown(path, u, g) < 0) {
		/* not fatal */
	}
}

static void fix_owner_fd(int fd)
{
	uid_t u;
	gid_t g;
	if (sudo_ids(&u, &g) && fchown(fd, u, g) < 0) {
		/* not fatal */
	}
}

static int mkdirs(const char *dir)
{
	char tmp[1024];
	snprintf(tmp, sizeof tmp, "%s", dir);
	for (char *p = tmp + 1; *p; p++) {
		if (*p != '/')
			continue;
		*p = 0;
		if (mkdir(tmp, 0755) == 0)
			fix_owner(tmp);
		*p = '/';
	}
	if (mkdir(tmp, 0700) == 0)
		fix_owner(tmp);
	struct stat st;
	return stat(tmp, &st) == 0 && S_ISDIR(st.st_mode) ? 0 : -1;
}

static int path_for(const ident_t *id, const char *dir, char *out, size_t outsz)
{
	char d[900];
	if (dir && *dir)
		snprintf(d, sizeof d, "%s", dir);
	else
		default_dir(d, sizeof d);
	static const char *names[] = { "unknown", "fat12", "fat16", "fat32", "exfat" };
	snprintf(out, outsz, "%s/%s-%08X-%u.journal", d, names[id->fs < 5 ? id->fs : 0],
		 id->serial, id->ncl);
	return 0;
}

int journal_path(const vol_t *v, const char *dir, char *out, size_t outsz)
{
	ident_t id;
	ident_of(v, &id);
	return path_for(&id, dir, out, outsz);
}

static int full_sync(int fd)
{
	return plat_fsync_file(fd);
}

static int write_all(int fd, const void *buf, size_t len, off_t off)
{
	const uint8_t *p = buf;
	while (len) {
		ssize_t r = pwrite(fd, p, len, off);
		if (r < 0 && errno == EINTR)
			continue;
		if (r <= 0)
			return -1;
		p += r;
		len -= (size_t)r;
		off += r;
	}
	return 0;
}

static void encode_header(uint8_t *h, const ident_t *id)
{
	memset(h, 0, J_HDR_SIZE);
	memcpy(h, J_MAGIC, 8);
	wr32(h + 8, 1);
	wr32(h + 12, id->fs);
	wr32(h + 16, id->serial);
	wr32(h + 20, id->ncl);
	wr32(h + 24, id->cs);
	wr64(h + 28, id->heap_off);
	wr32(h + 60, crc32_update(0, h, 60));
}

int journal_begin(journal_t *j, vol_t *v, const char *dir)
{
	memset(j, 0, sizeof *j);
	j->fd = -1;
	ident_t id;
	ident_of(v, &id);
	path_for(&id, dir, j->path, sizeof j->path);
	char d[1024];
	snprintf(d, sizeof d, "%s", j->path);
	char *slash = strrchr(d, '/');
	if (slash)
		*slash = 0;
	if (mkdirs(d) < 0) {
		errmsg("cannot create journal directory %s: %s\n", d, strerror(errno));
		return -1;
	}
	/* Any older journal has been dealt with by recovery.  Remove it and
	 * create a fresh file exclusively: opening an existing path with
	 * O_TRUNC would follow a planted symlink or hard link. */
	if (unlink(j->path) < 0 && errno != ENOENT) {
		errmsg("cannot replace journal %s: %s\n", j->path, strerror(errno));
		return -1;
	}
	j->fd = open(j->path, O_RDWR | O_CREAT | O_EXCL | O_NOFOLLOW | O_CLOEXEC, 0600);
	if (j->fd < 0) {
		errmsg("cannot create journal %s: %s\n", j->path, strerror(errno));
		return -1;
	}
	fix_owner_fd(j->fd);
	uint8_t h[J_HDR_SIZE];
	encode_header(h, &id);
	if (write_all(j->fd, h, sizeof h, 0) < 0 || full_sync(j->fd) < 0) {
		errmsg("cannot write journal %s: %s\n", j->path, strerror(errno));
		return -1;
	}
	int dfd = open(d, O_RDONLY);
	if (dfd >= 0) {
		fsync(dfd);
		close(dfd);
	}
	v->j = j;
	return 0;
}

int journal_log(journal_t *j, const commit_t *c, uint32_t new_start, uint32_t new_len,
		const extent_t *old, uint32_t nold)
{
	size_t len = 32;
	for (int i = 0; i < c->n; i++)
		len += 16 + 2 * (size_t)c->s[i].len;
	len += 8 * (size_t)nold + 4;
	uint8_t *r = xmalloc(len);
	uint8_t *p = r;
	wr32(p, J_REC_MAGIC);
	wr32(p + 4, (uint32_t)len);
	wr32(p + 8, ++j->seq);
	wr32(p + 12, (uint32_t)c->n);
	wr32(p + 16, new_start);
	wr32(p + 20, new_len);
	wr32(p + 24, nold);
	wr32(p + 28, 0);
	p += 32;
	for (int i = 0; i < c->n; i++) {
		wr64(p, c->s[i].off);
		wr32(p + 8, c->s[i].len);
		wr32(p + 12, 0);
		p += 16;
		memcpy(p, c->s[i].before, c->s[i].len);
		p += c->s[i].len;
		memcpy(p, c->s[i].after, c->s[i].len);
		p += c->s[i].len;
	}
	for (uint32_t i = 0; i < nold; i++) {
		wr32(p, old[i].pstart);
		wr32(p + 4, old[i].len);
		p += 8;
	}
	wr32(p, crc32_update(0, r, len - 4));
	off_t end = lseek(j->fd, 0, SEEK_END);
	int rc = 0;
	if (end < 0 || write_all(j->fd, r, len, end) < 0 || full_sync(j->fd) < 0) {
		errmsg("cannot write journal: %s\n", strerror(errno));
		rc = -1;
	}
	free(r);
	j->since_reset++;
	return rc;
}

/* All logged moves are complete on disk: forget them. */
int journal_checkpoint(journal_t *j)
{
	if (j->fd < 0)
		return 0;
	if (ftruncate(j->fd, J_HDR_SIZE) < 0 || full_sync(j->fd) < 0) {
		errmsg("cannot truncate journal: %s\n", strerror(errno));
		return -1;
	}
	j->since_reset = 0;
	return 0;
}

void journal_end(journal_t *j, bool remove_file)
{
	if (j->fd >= 0)
		close(j->fd);
	j->fd = -1;
	if (remove_file && j->path[0])
		unlink(j->path);
}

/* ------------------------------------------------------------------ */
/* Recovery                                                           */
/* ------------------------------------------------------------------ */

typedef struct rec {
	int nspans;
	span_t s[MAX_SPANS];
	uint32_t new_start, new_len;
	uint32_t nold;
	extent_t *old;
} rec_t;

static uint8_t *read_file(const char *path, size_t *len)
{
	int fd = open(path, O_RDONLY | O_NOFOLLOW | O_CLOEXEC);
	if (fd < 0)
		return NULL;
	struct stat st;
	if (fstat(fd, &st) < 0 || !S_ISREG(st.st_mode) || st.st_size > (off_t)1 << 30) {
		close(fd);
		return NULL;
	}
	uint8_t *b = xmalloc((size_t)st.st_size + 1);
	size_t got = 0;
	while (got < (size_t)st.st_size) {
		ssize_t r = read(fd, b + got, (size_t)st.st_size - got);
		if (r < 0 && errno == EINTR)
			continue;
		if (r <= 0)
			break;
		got += (size_t)r;
	}
	close(fd);
	*len = got;
	return b;
}

static int parse_records(const uint8_t *b, size_t len, rec_t **out)
{
	int n = 0, cap = 0;
	rec_t *recs = NULL;
	size_t off = J_HDR_SIZE;
	while (off + 36 <= len) {
		const uint8_t *p = b + off;
		uint32_t rl = rd32(p + 4);
		if (rd32(p) != J_REC_MAGIC || rl < 36 || off + rl > len ||
		    crc32_update(0, p, rl - 4) != rd32(p + rl - 4))
			break; /* incomplete trailing record: that move never started */
		rec_t r;
		memset(&r, 0, sizeof r);
		uint32_t nspans = rd32(p + 12);
		r.new_start = rd32(p + 16);
		r.new_len = rd32(p + 20);
		r.nold = rd32(p + 24);
		if (nspans > MAX_SPANS)
			break;
		r.nspans = (int)nspans;
		const uint8_t *q = p + 32;
		bool ok = true;
		for (int i = 0; i < r.nspans && ok; i++) {
			/* span header, then before + after images, all before the CRC */
			if ((size_t)(q - p) + 16 + 4 > rl) {
				ok = false;
				break;
			}
			r.s[i].off = rd64(q);
			r.s[i].len = rd32(q + 8);
			q += 16;
			if ((size_t)(q - p) + 2 * (size_t)r.s[i].len + 4 > rl) {
				ok = false;
				break;
			}
			r.s[i].before = (uint8_t *)q;
			r.s[i].after = (uint8_t *)q + r.s[i].len;
			q += 2 * (size_t)r.s[i].len;
		}
		if (!ok || (size_t)(q - p) + 8 * (size_t)r.nold + 4 != rl)
			break;
		r.old = xmalloc(((size_t)r.nold + 1) * sizeof(extent_t));
		for (uint32_t i = 0; i < r.nold; i++) {
			r.old[i].pstart = rd32(q);
			r.old[i].len = rd32(q + 4);
			q += 8;
		}
		if (n == cap) {
			cap = cap ? cap * 2 : 16;
			recs = xrealloc(recs, (size_t)cap * sizeof(rec_t));
		}
		recs[n++] = r;
		off += rl;
	}
	*out = recs;
	return n;
}

static void free_cluster_range(vol_t *v, uint32_t start, uint32_t len, uint32_t *freed)
{
	for (uint32_t k = 0; k < len; k++) {
		uint32_t c = start + k;
		if (!cl_valid(v, c))
			continue;
		if (cl_busy(v, c) && v->owner[c - 2] == OWNER_NONE &&
		    fat_get(v, c) != fat_bad(v)) {
			vol_release(v, c);
			(*freed)++;
		}
	}
}

int journal_recover(disk_t *d, const char *dir, bool force, bool interactive)
{
	/* Identify the volume from its boot sector only: a torn directory
	 * entry would make a full scan fail. */
	uint8_t *b = xmalloc_aligned(4096);
	if (disk_read(d, 0, b, 4096) < 0) {
		free(b);
		return -1;
	}
	int fs = vol_probe(b);
	ident_t id;
	memset(&id, 0, sizeof id);
	bool dirty = false;
	uint64_t fat_start = 0, fat_bytes = 0;
	uint32_t nfats = 1, active = 0;
	if (fs == FS_EXFAT && (b[108] < 9 || b[108] > 12 || b[109] > 25 - b[108]))
		fs = FS_UNKNOWN; /* not a usable exFAT boot sector (exfat_load says why) */
	if (fs == FS_EXFAT) {
		uint32_t ss = 1u << b[108];
		fat_start = (uint64_t)rd32(b + 80) * ss;
		fat_bytes = (uint64_t)rd32(b + 84) * ss;
		id.fs = FS_EXFAT;
		id.serial = rd32(b + 100);
		id.ncl = rd32(b + 92);
		id.cs = ss << b[109];
		id.heap_off = (uint64_t)rd32(b + 88) * ss;
		dirty = rd16(b + 106) & 2;
	} else if (fs != FS_UNKNOWN) {
		/* geometry, serial number and dirty bits only */
		uint32_t ss = rd16(b + 11), spc = b[13], rsvd = rd16(b + 14), nf = b[16];
		uint32_t rootent = rd16(b + 17);
		uint32_t tot = rd16(b + 19) ? rd16(b + 19) : rd32(b + 32);
		uint32_t fatsz = rd16(b + 22) ? rd16(b + 22) : rd32(b + 36);
		uint64_t first = rsvd + (uint64_t)nf * fatsz + (rootent * 32 + ss - 1) / ss;
		id.fs = (uint32_t)fs;
		id.ncl = (uint32_t)((tot - first) / spc);
		id.cs = ss * spc;
		id.heap_off = first * ss;
		fat_start = (uint64_t)rsvd * ss;
		fat_bytes = (uint64_t)fatsz * ss;
		nfats = nf;
		if (fs == FS_FAT32 && (rd16(b + 40) & 0x80))
			active = rd16(b + 40) & 0x0F;
		const uint8_t *ext = fs == FS_FAT32 ? b + 64 : b + 36;
		bool has_ext = ext[2] == 0x29 || ext[2] == 0x28;
		if (has_ext) {
			id.serial = rd32(ext + 3);
			if (ext[1] & 1)
				dirty = true;
		}
		if (fs != FS_FAT12) {
			uint8_t *fsec = xmalloc_aligned(ss);
			if (disk_read(d, (uint64_t)rsvd * ss + (uint64_t)active * fatsz * ss, fsec, ss) == 0) {
				uint32_t f1 = fs == FS_FAT32 ? rd32(fsec + 4) & 0x0FFFFFFF : rd16(fsec + 2);
				if (fs == FS_FAT16 && !(f1 & 0x8000))
					dirty = true;
				if (fs == FS_FAT32 && !(f1 & 0x08000000))
					dirty = true;
			}
			free(fsec);
		} else if (!has_ext) {
			dirty = true; /* FAT12 without a state byte: cannot tell */
		}
	}
	free(b);
	if (fs == FS_UNKNOWN)
		return 0;

	char path[1024];
	path_for(&id, dir, path, sizeof path);
	size_t jlen;
	uint8_t *jb = read_file(path, &jlen);
	if (!jb)
		return 0;

	ident_t jid;
	memset(&jid, 0, sizeof jid);
	if (jlen < J_HDR_SIZE || memcmp(jb, J_MAGIC, 8) ||
	    crc32_update(0, jb, 60) != rd32(jb + 60)) {
		warnmsg("ignoring unreadable journal %s\n", path);
		free(jb);
		return 0;
	}
	jid.fs = rd32(jb + 12);
	jid.serial = rd32(jb + 16);
	jid.ncl = rd32(jb + 20);
	jid.cs = rd32(jb + 24);
	jid.heap_off = rd64(jb + 28);
	if (memcmp(&jid, &id, sizeof id) != 0) {
		free(jb);
		return 0;
	}

	rec_t *recs = NULL;
	int nrec = parse_records(jb, jlen, &recs);

	(void)force; /* a journal is never applied to a volume that was cleanly unmounted */
	if (!dirty) {
		warnmsg("found an old journal for this volume, but the volume has been cleanly\n"
			"         unmounted since; discarding it (%s)\n", path);
		unlink(path);
		for (int i = 0; i < nrec; i++)
			free(recs[i].old);
		free(recs);
		free(jb);
		return 0;
	}

	msg("An interrupted tinydefrag run was found for this volume (%d pending step%s).\n",
	    nrec, nrec == 1 ? "" : "s");
	if (interactive && !ask_yes_no("Repair it now?", true)) {
		for (int i = 0; i < nrec; i++)
			free(recs[i].old);
		free(recs);
		free(jb);
		return -1;
	}

	int rc = -1;
	bool rolled_back = false;
	/* 1. The last commit may be torn (partly written): then undo it.
	 *
	 *    Directory sectors do not change between journaling and commit, so
	 *    each must match its before- or after-image; anything else means the
	 *    volume was modified since and the journal must not be applied.
	 *    FAT sectors are judged on the active FAT copy only (mirrors are
	 *    re-synchronised from it below); before the commit they may also be
	 *    in a not-yet-flushed state, which is harmless: the old link is
	 *    still in place and the new clusters are freed as orphans. */
	if (nrec > 0) {
		rec_t *r = &recs[nrec - 1];
		bool any_after = false, all_after = true, foreign = false;
		const uint32_t ss = 512;
		for (int i = 0; i < r->nspans && !foreign; i++) {
			uint64_t off = r->s[i].off;
			bool is_fat = off >= fat_start && off < fat_start + fat_bytes * nfats;
			if (is_fat && fat_bytes && (off - fat_start) / fat_bytes != active)
				continue;
			uint8_t *cur = xmalloc_aligned(r->s[i].len);
			if (disk_read(d, off, cur, r->s[i].len) < 0) {
				free(cur);
				goto out;
			}
			for (uint32_t o = 0; o < r->s[i].len; o += ss) {
				uint32_t l = r->s[i].len - o < ss ? r->s[i].len - o : ss;
				bool is_after = !memcmp(cur + o, r->s[i].after + o, l);
				bool is_before = !memcmp(cur + o, r->s[i].before + o, l);
				if (is_after)
					any_after = true;
				else
					all_after = false;
				if (!is_fat && !is_after && !is_before)
					foreign = true;
			}
			free(cur);
		}
		if (foreign) {
			errmsg("the volume was changed after the interrupted run, so the journal\n"
			       "       cannot be applied safely. Repair the volume with Disk Utility\n"
			       "       First Aid (macOS) or fsck (Linux). Journal: %s\n", path);
			goto out;
		}
		if (any_after && !all_after) {
			for (int i = 0; i < r->nspans; i++)
				if (disk_write(d, r->s[i].off, r->s[i].before, r->s[i].len) < 0)
					goto out;
			if (disk_sync(d) < 0)
				goto out;
			rolled_back = true;
		}
	}

	/* 2. full scan, then free journaled clusters nobody owns */
	vol_t v;
	if (vol_open(&v, d, true) < 0) {
		errmsg("the volume could not be read after rolling back the last step.\n"
		       "       Run Disk Utility First Aid (macOS) or fsck (Linux).\n");
		goto out;
	}
	uint32_t freed = 0;
	for (int i = 0; i < nrec; i++) {
		free_cluster_range(&v, recs[i].new_start, recs[i].new_len, &freed);
		for (uint32_t k = 0; k < recs[i].nold; k++)
			free_cluster_range(&v, recs[i].old[k].pstart, recs[i].old[k].len, &freed);
	}

	/* 3. FAT mirrors may be one write behind the active FAT */
	uint32_t resynced = 0;
	if (v.fs != FS_EXFAT && v.fat_mirror && v.nfats > 1) {
		uint8_t *other = xmalloc_aligned(v.fat_mem);
		for (uint32_t k = 1; k < v.nfats; k++) {
			if (fat_read_copy(&v, k, other) < 0)
				break;
			for (uint32_t s = 0; s < v.fat_mem / v.ss; s++) {
				if (memcmp(other + (size_t)s * v.ss, v.fat + (size_t)s * v.ss, v.ss)) {
					v.fat_dirty[s] = 1;
					resynced++;
				}
			}
		}
		free(other);
	}

	if (vol_flush(&v) < 0 || disk_sync(d) < 0 || vol_set_dirty(&v, false) < 0 ||
	    disk_sync(d) < 0) {
		vol_close(&v);
		goto out;
	}
	vol_close(&v);
	unlink(path);
	if (nrec == 0 && !freed && !resynced)
		msg("Recovered: nothing had been changed yet; the volume is marked clean again.\n");
	else
		msg("Recovered: %s; released %u orphaned cluster%s%s.\n",
		    rolled_back ? "rolled back the interrupted step" : "the last step had completed",
		    freed, freed == 1 ? "" : "s",
		    resynced ? "; re-synchronised the FAT copies" : "");
	rc = 1;
out:
	for (int i = 0; i < nrec; i++)
		free(recs[i].old);
	free(recs);
	free(jb);
	return rc;
}
