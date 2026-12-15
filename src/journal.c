/* SPDX-License-Identifier: MIT
 *
 * Crash-recovery journal.
 *
 * Every change xfdefrag makes to a volume is a "move": file data is copied to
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
#include "xfdefrag.h"

#include <errno.h>
#include <fcntl.h>
#include <pwd.h>
#include <stdlib.h>
#include <string.h>
#include <sys/stat.h>
#include <time.h>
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

/* When running under sudo, keep files owned by the invoking user so that
 * later runs without sudo can still use them.  The state directory is
 * in that user's home, so never follow symbolic links here: a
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

/* The journal lives in ~/.xfdefrag on Linux and macOS alike.  Under sudo
 * that is the home of the user who ran sudo, not root's: sudo may or may
 * not reset HOME, and either way the journal stays in one place. */
static void default_dir(char *out, size_t n)
{
	const char *e = getenv("XFDEFRAG_STATE_DIR");
	if (e && *e) {
		snprintf(out, n, "%s", e);
		return;
	}
	uid_t u;
	gid_t g;
	struct passwd *pw;
	const char *home = NULL;
	if (sudo_ids(&u, &g) && (pw = getpwuid(u)) && pw->pw_dir && *pw->pw_dir)
		home = pw->pw_dir;
	else if ((e = getenv("HOME")) && *e)
		home = e;
	else if ((pw = getpwuid(geteuid())) && pw->pw_dir && *pw->pw_dir)
		home = pw->pw_dir;
	if (home)
		snprintf(out, n, "%s/.xfdefrag", home);
	else
		plat_old_state_dir(out, n);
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

static bool dir_chosen(const char *dir)
{
	const char *e = getenv("XFDEFRAG_STATE_DIR");
	return (dir && *dir) || (e && *e);
}

/* Under sudo the default directory is in the invoking user's home, so a
 * link there could make root create or delete journal files anywhere:
 * use it only if it is a real directory that only its owner (that user
 * or root) can write to. */
static bool default_dir_safe(const char *d)
{
	uid_t u;
	gid_t g;
	struct stat st;
	if (!sudo_ids(&u, &g))
		return true;
	return lstat(d, &st) == 0 && S_ISDIR(st.st_mode) && (st.st_uid == 0 || st.st_uid == u) &&
	       !(st.st_mode & 022);
}

#define UNSAFE_DIR_MSG "%s:\n" \
	"       it is a symbolic link, belongs to another user or others can write to\n" \
	"       it. Fix it, or choose one with --journal-dir.\n"

/* Where a pending journal for this volume is: in the journal directory,
 * else (when no directory was chosen) where earlier versions kept it,
 * so that a run interrupted before an update can still be recovered. */
static void find_journal(const ident_t *id, const char *dir, char *out, size_t outsz)
{
	path_for(id, dir, out, outsz);
	if (dir_chosen(dir))
		return;
	char d[900], old[1024];
	default_dir(d, sizeof d);
	struct stat st;
	if (default_dir_safe(d)) {
		if (access(out, F_OK) == 0)
			return;
	} else if (lstat(d, &st) == 0) {
		warnmsg("not reading journal directory " UNSAFE_DIR_MSG, d);
	}
	plat_old_state_dir(d, sizeof d);
	path_for(id, d, old, sizeof old);
	snprintf(out, outsz, "%s", old);
}

int journal_path(const vol_t *v, const char *dir, char *out, size_t outsz)
{
	ident_t id;
	ident_of(v, &id);
	find_journal(&id, dir, out, outsz);
	return 0;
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

#define JH_FLAG_INCOMPLETE 0x01 /* on-volume copy: a record did not fit */
#define JH_FLAG_KEEP_DIRTY 0x02 /* the volume was dirty before the run (--force) */

/* Header: magic, version, volume identity, generation, flags, CRC.  Only
 * records carrying the header's generation belong to it, so leftovers of
 * an earlier generation further on in the file are never replayed. */
/* A run identity: unpredictable, so a journal can tell its own records
 * from those another run left in the same place. */
static uint32_t random_gen(void)
{
	uint32_t g = 0;
	int fd = open("/dev/urandom", O_RDONLY | O_CLOEXEC);
	if (fd >= 0) {
		if (read(fd, &g, sizeof g) != (ssize_t)sizeof g)
			g = 0;
		close(fd);
	}
	if (!g) {
		struct timespec ts;
		clock_gettime(CLOCK_REALTIME, &ts);
		g = (uint32_t)ts.tv_nsec ^ (uint32_t)ts.tv_sec * 2654435761u ^ (uint32_t)getpid() << 16;
	}
	return g;
}

static void encode_header(uint8_t *h, const ident_t *id, uint32_t gen, uint32_t flags)
{
	memset(h, 0, J_HDR_SIZE);
	memcpy(h, J_MAGIC, 8);
	wr32(h + 8, 1);
	wr32(h + 12, id->fs);
	wr32(h + 16, id->serial);
	wr32(h + 20, id->ncl);
	wr32(h + 24, id->cs);
	wr64(h + 28, id->heap_off);
	wr32(h + 36, gen);
	wr32(h + 40, flags);
	wr32(h + 60, crc32_update(0, h, 60));
}


int journal_begin(journal_t *j, vol_t *v, const char *dir)
{
	memset(j, 0, sizeof *j);
	j->fd = -1;
	j->gen = random_gen(); /* records of other runs can never match */
	ident_t id;
	ident_of(v, &id);
	path_for(&id, dir, j->path, sizeof j->path);
	char d[1024];
	snprintf(d, sizeof d, "%s", j->path);
	char *slash = strrchr(d, '/');
	if (slash)
		*slash = 0;
	if (mkdirs(d) < 0) {
		errcode("journal");
		errmsg("cannot create journal directory %s: %s\n", d, strerror(errno));
		return -1;
	}
	if (!dir_chosen(dir) && !default_dir_safe(d)) {
		errcode("journal");
		errmsg("not using journal directory " UNSAFE_DIR_MSG, d);
		return -1;
	}
	/* Any older journal has been dealt with by recovery.  Remove it and
	 * create a fresh file exclusively: opening an existing path with
	 * O_TRUNC would follow a planted symlink or hard link. */
	if (unlink(j->path) < 0 && errno != ENOENT) {
		errcode("journal");
		errmsg("cannot replace journal %s: %s\n", j->path, strerror(errno));
		return -1;
	}
	j->fd = open(j->path, O_RDWR | O_CREAT | O_EXCL | O_NOFOLLOW | O_CLOEXEC, 0600);
	if (j->fd < 0) {
		errcode("journal");
		errmsg("cannot create journal %s: %s\n", j->path, strerror(errno));
		return -1;
	}
	fix_owner_fd(j->fd);
	uint8_t h[J_HDR_SIZE];
	j->v = v;
	encode_header(h, &id, j->gen, v->was_dirty ? JH_FLAG_KEEP_DIRTY : 0);
	if (write_all(j->fd, h, sizeof h, 0) < 0 || full_sync(j->fd) < 0) {
		errcode("journal");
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

static int write_disk_header(journal_t *j);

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
	wr32(p + 28, j->gen);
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
		errcode("journal");
		errmsg("cannot write journal: %s\n", strerror(errno));
		rc = -1;
	}
	if (rc == 0 && j->doff && !j->doverflow) {
		if (len <= j->dcap - j->dused) {
			/* the record must be on the media before the commit it
			 * describes: callers write the commit later */
			if (disk_write(j->d, j->doff + j->dused, r, len) < 0 || disk_sync(j->d) < 0)
				rc = -1;
			else
				j->dused += (uint32_t)len;
		} else {
			/* does not fit even after the last checkpoint: say so in the
			 * on-volume header; the host journal still has everything */
			j->doverflow = true;
			if (write_disk_header(j) < 0)
				rc = -1;
		}
	}
	free(r);
	j->since_reset++;
	return rc;
}

static int write_disk_header(journal_t *j)
{
	ident_t id;
	ident_of(j->v, &id);
	uint8_t h[J_HDR_SIZE];
	encode_header(h, &id, j->gen,
		      (j->doverflow ? JH_FLAG_INCOMPLETE : 0) |
		      (j->v->was_dirty ? JH_FLAG_KEEP_DIRTY : 0));
	if (disk_write(j->d, j->doff, h, sizeof h) < 0 || disk_sync(j->d) < 0)
		return -1;
	return 0;
}

int journal_attach_disk(journal_t *j, vol_t *v, uint64_t off, uint32_t cap)
{
	if (cap < 4096)
		return -1;
	j->d = v->d;
	j->doff = off;
	j->dcap = cap;
	j->dused = J_HDR_SIZE;
	j->doverflow = false;
	/* wipe what an earlier run left there (records of a run are also told
	 * apart by its generation, but stale bytes should not even look valid).
	 * The magic stays: a reused file cut off here is still known as ours. */
	uint8_t *z = xcalloc(1, 1 << 20);
	for (uint32_t o = 0; o < cap; o += 1u << 20) {
		uint32_t l = cap - o < (1u << 20) ? cap - o : 1u << 20;
		uint32_t skip = o ? 0 : 8;
		if (disk_write(j->d, off + o + skip, z, l - skip) < 0) {
			free(z);
			j->doff = 0;
			return -1;
		}
	}
	free(z);
	if (write_disk_header(j) < 0) {
		j->doff = 0;
		return -1;
	}
	return 0;
}

void journal_detach_disk(journal_t *j)
{
	j->doff = 0;
}

/* Checkpoint early when the on-volume copy is half full. */
bool journal_wants_checkpoint(const journal_t *j)
{
	return j->since_reset >= 64 || (j->doff && (j->doverflow || j->dused > j->dcap / 2));
}

/* All logged moves are complete on disk: forget them. */
int journal_checkpoint(journal_t *j)
{
	if (j->fd < 0)
		return 0;
	ident_t id;
	ident_of(j->v, &id);
	uint8_t h[J_HDR_SIZE];
	j->gen++;
	encode_header(h, &id, j->gen, j->v->was_dirty ? JH_FLAG_KEEP_DIRTY : 0);
	if (ftruncate(j->fd, J_HDR_SIZE) < 0 || write_all(j->fd, h, sizeof h, 0) < 0 ||
	    full_sync(j->fd) < 0) {
		errcode("journal");
		errmsg("cannot truncate journal: %s\n", strerror(errno));
		return -1;
	}
	if (j->doff) {
		j->doverflow = false;
		j->dused = J_HDR_SIZE;
		if (write_disk_header(j) < 0)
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

static int parse_records(const uint8_t *b, size_t len, uint32_t gen, rec_t **out)
{
	int n = 0, cap = 0;
	rec_t *recs = NULL;
	size_t off = J_HDR_SIZE;
	while (off + 36 <= len) {
		const uint8_t *p = b + off;
		uint32_t rl = rd32(p + 4);
		if (rd32(p) != J_REC_MAGIC || rl < 36 || off + rl > len ||
		    crc32_update(0, p, rl - 4) != rd32(p + rl - 4) || rd32(p + 28) != gen)
			break; /* incomplete trailing record (that move never started),
				* or one left over from before the last checkpoint */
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
	/* only the part inside the volume (the journal may be damaged) */
	uint64_t end = (uint64_t)start + len;
	if (end > (uint64_t)v->ncl + 2)
		end = (uint64_t)v->ncl + 2;
	for (uint64_t k = start < 2 ? 2 : start; k < end; k++) {
		uint32_t c = (uint32_t)k;
		if (!cl_valid(v, c))
			continue;
		if (cl_busy(v, c) && v->owner[c - 2] == OWNER_NONE &&
		    fat_get(v, c) != fat_bad(v)) {
			vol_release(v, c);
			(*freed)++;
		}
	}
}

/* ------------------------------------------------------------------ */
/* The copy of the journal kept on the volume                         */
/* ------------------------------------------------------------------ */

#define DJ_MAX ((uint64_t)16 << 20)

/* Next cluster in a FAT chain, read straight from the active FAT. */
static int raw_fat_next(disk_t *d, int fs, uint64_t fat0, uint32_t c, uint32_t *nx)
{
	uint8_t e[4];
	if (fs == FS_FAT16) {
		if (disk_read(d, fat0 + (uint64_t)c * 2, e, 2) < 0)
			return -1;
		*nx = rd16(e);
		*nx = *nx >= 0xFFF8u ? 0xFFFFFFFFu : *nx;
		return 0;
	}
	if (disk_read(d, fat0 + (uint64_t)c * 4, e, 4) < 0)
		return -1;
	*nx = rd32(e);
	if (fs == FS_FAT32) {
		*nx &= 0x0FFFFFFF;
		*nx = *nx >= 0x0FFFFFF8u ? 0xFFFFFFFFu : *nx;
	}
	return 0;
}

static bool name_is_journal(const uint16_t *u, size_t n)
{
	const char *want = JOURNAL_FILE_NAME;
	if (n != strlen(want))
		return false;
	for (size_t i = 0; i < n; i++) {
		uint16_t c = u[i] >= 'a' && u[i] <= 'z' ? (uint16_t)(u[i] - 32) : u[i];
		if (c != (uint8_t)want[i])
			return false;
	}
	return true;
}

/* Find the on-volume journal by reading the root folder directly (a full
 * scan of the volume may fail while a step is half done) and read it.
 * 'b' is the boot sector. */
static uint8_t *read_disk_journal(disk_t *d, const uint8_t *b, int fs, size_t *outlen)
{
	uint32_t ss, cs, ncl, root_cl = 0;
	uint64_t heap, fat0, root_off = 0, root_len = 0;
	if (fs == FS_EXFAT) {
		ss = 1u << b[108];
		cs = ss << b[109];
		ncl = rd32(b + 92);
		heap = (uint64_t)rd32(b + 88) * ss;
		fat0 = (uint64_t)rd32(b + 80) * ss;
		root_cl = rd32(b + 96);
	} else {
		ss = rd16(b + 11);
		uint32_t spc = b[13], rsvd = rd16(b + 14), nf = b[16], rootent = rd16(b + 17);
		uint32_t tot = rd16(b + 19) ? rd16(b + 19) : rd32(b + 32);
		uint32_t fatsz = rd16(b + 22) ? rd16(b + 22) : rd32(b + 36);
		uint64_t first = rsvd + (uint64_t)nf * fatsz + ((uint64_t)rootent * 32 + ss - 1) / ss;
		cs = ss * spc;
		ncl = (uint32_t)((tot - first) / spc);
		heap = first * ss;
		uint32_t active = fs == FS_FAT32 && (rd16(b + 40) & 0x80) ? rd16(b + 40) & 0x0F : 0;
		if (active >= nf)
			return NULL;
		fat0 = ((uint64_t)rsvd + (uint64_t)active * fatsz) * ss;
		if (fs == FS_FAT32) {
			root_cl = rd32(b + 44);
		} else {
			root_off = ((uint64_t)rsvd + (uint64_t)nf * fatsz) * ss;
			root_len = (uint64_t)rootent * 32;
		}
	}
	if (fs == FS_FAT12)
		return NULL; /* FAT12 volumes are too small to get a journal file */

	/* the root folder's bytes (at most DJ_MAX) */
	uint8_t *rd = NULL;
	size_t rlen = 0;
	if (root_cl) {
		uint32_t c = root_cl;
		for (uint32_t k = 0; k < ncl && rlen + cs <= DJ_MAX; k++) {
			if (c < 2 || c - 2 >= ncl)
				break;
			rd = xrealloc(rd, rlen + cs);
			if (disk_read(d, heap + (uint64_t)(c - 2) * cs, rd + rlen, cs) < 0)
				break;
			rlen += cs;
			if (raw_fat_next(d, fs, fat0, c, &c) < 0)
				break;
		}
	} else if (root_len && root_len <= DJ_MAX) {
		rd = xmalloc((size_t)root_len);
		if (disk_read(d, root_off, rd, (size_t)root_len) == 0)
			rlen = (size_t)root_len;
	}

	uint32_t fc = 0;
	uint64_t size = 0;
	for (size_t o = 0; o + 32 <= rlen && !fc;) {
		const uint8_t *e = rd + o;
		if (e[0] == 0)
			break;
		if (fs == FS_EXFAT) {
			size_t step = 32;
			if (e[0] == 0x85) {
				uint8_t sc = e[1];
				step = 32u * (1u + sc);
				const uint8_t *s = e + 32;
				if (sc >= 2 && o + step <= rlen && s[0] == 0xC0 && s[3] == 12 &&
				    e[64] == 0xC1) {
					uint16_t u[15];
					for (int i = 0; i < 15; i++)
						u[i] = rd16(e + 66 + 2 * i);
					if (name_is_journal(u, 12) && (rd16(e + 4) & 0x14) == 0x04 &&
					    exfat_set_checksum(e, step) == rd16(e + 2)) {
						fc = rd32(s + 20);
						size = rd64(s + 24);
					}
				}
			}
			o += step;
		} else {
			uint8_t sfn[12] = "XFDEFRAGJNL";
			if (e[0] != 0xE5 && (e[11] & 0x3F) != 0x0F && (e[11] & 0x1C) == 0x04 &&
			    !memcmp(e, sfn, 11)) {
				fc = rd16(e + 26) | (fs == FS_FAT32 ? (uint32_t)rd16(e + 20) << 16 : 0);
				size = rd32(e + 28);
			}
			o += 32;
		}
	}
	free(rd);
	if (!fc || fc < 2 || fc - 2 >= ncl || size < J_HDR_SIZE || size > DJ_MAX ||
	    (size + cs - 1) / cs > (uint64_t)ncl - (fc - 2))
		return NULL;
	uint8_t *jb = xmalloc((size_t)size);
	if (disk_read(d, heap + (uint64_t)(fc - 2) * cs, jb, (size_t)size) < 0) {
		free(jb);
		return NULL;
	}
	*outlen = (size_t)size;
	return jb;
}

bool journal_header_at(disk_t *d, uint64_t off)
{
	uint8_t *b = xmalloc_aligned(512);
	bool ok = disk_read(d, off, b, 512) == 0 && !memcmp(b, J_MAGIC, 8);
	free(b);
	return ok;
}

/* Header valid and for this volume?  Returns its generation, -1 if not. */
static int64_t check_header(const uint8_t *jb, size_t jlen, const ident_t *id, uint32_t *flags)
{
	if (jlen < J_HDR_SIZE || memcmp(jb, J_MAGIC, 8) || crc32_update(0, jb, 60) != rd32(jb + 60))
		return -1;
	ident_t jid;
	memset(&jid, 0, sizeof jid);
	jid.fs = rd32(jb + 12);
	jid.serial = rd32(jb + 16);
	jid.ncl = rd32(jb + 20);
	jid.cs = rd32(jb + 24);
	jid.heap_off = rd64(jb + 28);
	if (memcmp(&jid, id, sizeof jid) != 0)
		return -1;
	*flags = rd32(jb + 40);
	return rd32(jb + 36);
}

int journal_recover(disk_t *d, const char *dir, bool interactive)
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
	uint64_t fat_start = 0, fat_bytes = 0, vol_bytes = 0;
	uint32_t nfats = 1, active = 0;
	if (fs == FS_EXFAT && (b[108] < 9 || b[108] > 12 || b[109] > 25 - b[108]))
		fs = FS_UNKNOWN; /* not a usable exFAT boot sector (exfat_load says why) */
	if (fs == FS_EXFAT) {
		uint32_t ss = 1u << b[108];
		fat_start = (uint64_t)rd32(b + 80) * ss;
		fat_bytes = (uint64_t)rd32(b + 84) * ss;
		uint64_t vl = rd64(b + 72);
		vol_bytes = vl > (UINT64_MAX >> b[108]) ? UINT64_MAX : vl << b[108];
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
		vol_bytes = (uint64_t)tot * ss;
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
		if (active >= nf) {
			dirty = true; /* damaged: keep the journal, never discard it */
		} else if (fs != FS_FAT12) {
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
	if (fs == FS_UNKNOWN) {
		free(b);
		return 0;
	}

	/* The journal on this computer, else the copy on the volume (written
	 * by the same steps: it lets any computer finish the recovery). */
	char path[1024];
	find_journal(&id, dir, path, sizeof path);
	size_t jlen = 0;
	uint32_t jflags = 0;
	int64_t gen = -1;
	uint8_t *jb = read_file(path, &jlen);
	if (jb && (gen = check_header(jb, jlen, &id, &jflags)) < 0) {
		warnmsg("ignoring unreadable or foreign journal %s\n", path);
		free(jb);
		jb = NULL;
	}
	bool on_disk = false;
	if (dirty) {
		size_t dlen = 0;
		uint32_t dflags = 0;
		int64_t dgen = -1;
		uint8_t *db = read_disk_journal(d, b, fs, &dlen);
		if (db && (dgen = check_header(db, dlen, &id, &dflags)) < 0) {
			free(db);
			db = NULL;
		}
		/* Both copies of the same run carry the same generation: then the
		 * host copy is used (it is never incomplete).  A different one on
		 * the drive means the host journal is from an older run that was
		 * recovered elsewhere: the drive's copy is the current one. */
		if (db && (!jb || dgen != gen)) {
			if (jb)
				warnmsg("the journal on this computer is from an older run; using the "
					"one on the drive\n");
			free(jb);
			jb = db;
			jlen = dlen;
			gen = dgen;
			jflags = dflags;
			on_disk = true;
		} else {
			free(db);
		}
	}
	free(b);
	if (!jb)
		return 0;
	if (on_disk && (jflags & JH_FLAG_INCOMPLETE)) {
		errcode("journal");
		errmsg("the journal kept on the drive is incomplete (the interrupted step was too\n"
		       "       large for it) and the one on the computer that ran it is not here.\n"
		       "       Run xfdefrag on that computer, or repair the volume\n"
		       "       (" REPAIR_HINT ").\n");
		free(jb);
		return -1;
	}
	if (on_disk)
		msg("Using the recovery journal stored on the drive.\n");

	rec_t *recs = NULL;
	int nrec = parse_records(jb, jlen, (uint32_t)gen, &recs);

	/* a journal is never applied to a volume that was cleanly unmounted */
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

	msg("An interrupted xfdefrag run was found for this volume (%d pending step%s).\n",
	    nrec, nrec == 1 ? "" : "s");
	if (interactive && !ask_yes_no("Repair it now?", true)) {
		if (!isatty(STDIN_FILENO)) {
			errcode("usage");
			errmsg("not running interactively; run 'xfdefrag recover' or add --yes\n");
		}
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
			/* commits only ever touch the FATs and folders: at least
			 * never write before the FAT or past the volume's end */
			if (off < fat_start || off > vol_bytes || !r->s[i].len ||
			    r->s[i].len > vol_bytes - off) {
				foreign = true;
				break;
			}
			bool is_fat = off >= fat_start && off < fat_start + fat_bytes * nfats;
			if (is_fat && fat_bytes && (off - fat_start) / fat_bytes != active)
				continue;
			uint8_t *cur = xmalloc_aligned(r->s[i].len);
			if (disk_read(d, off, cur, r->s[i].len) < 0) {
				free(cur);
				goto out;
			}
			if (is_fat) {
				/* only the bits the commit changes: the rest of a FAT
				 * sector may change right after it (old clusters freed) */
				for (uint32_t o = 0; o < r->s[i].len; o += ss) {
					uint32_t l = r->s[i].len - o < ss ? r->s[i].len - o : ss;
					bool ch = false, is_after = true;
					for (uint32_t k = o; k < o + l; k++) {
						uint8_t m = r->s[i].before[k] ^ r->s[i].after[k];
						ch |= m != 0;
						is_after &= !((cur[k] ^ r->s[i].after[k]) & m);
					}
					if (!ch)
						continue;
					if (is_after)
						any_after = true;
					else
						all_after = false;
				}
				free(cur);
				continue;
			}
			for (uint32_t o = 0; o < r->s[i].len; o += ss) {
				uint32_t l = r->s[i].len - o < ss ? r->s[i].len - o : ss;
				bool is_after = !memcmp(cur + o, r->s[i].after + o, l);
				bool is_before = !memcmp(cur + o, r->s[i].before + o, l);
				if (is_after)
					any_after = true;
				else
					all_after = false;
				if (!is_after && !is_before)
					foreign = true;
			}
			free(cur);
		}
		if (foreign) {
			errcode("inconsistent");
			errmsg("the volume was changed after the interrupted run, so the journal\n"
			       "       cannot be applied safely. Repair the volume\n"
			       "       (" REPAIR_HINT "). Journal: %s\n",
			       on_disk ? "the copy stored on the drive (" JOURNAL_FILE_NAME ")" : path);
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
		errcode("inconsistent");
		errmsg("the volume could not be read after rolling back the last step.\n"
		       "       Repair it (" REPAIR_HINT ").\n");
		goto out;
	}
	uint32_t freed = 0;
	if (journal_file_remove(&v) < 0) {
		vol_close(&v);
		goto out;
	}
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

	bool keep_dirty = jflags & JH_FLAG_KEEP_DIRTY;
	if (vol_flush(&v) < 0 || disk_sync(d) < 0 || vol_mark_clean(&v, keep_dirty) < 0 ||
	    disk_sync(d) < 0) {
		vol_close(&v);
		goto out;
	}
	vol_close(&v);
	unlink(path);
	if (nrec == 0 && !freed && !resynced)
		msg("Recovered: nothing had been changed yet%s.\n",
		    keep_dirty ? "" : "; the volume is marked clean again");
	else
		msg("Recovered: %s; released %u orphaned cluster%s%s.\n",
		    rolled_back ? "rolled back the interrupted step"
		    : nrec ? "the last step had completed" : "no step had been started",
		    freed, freed == 1 ? "" : "s",
		    resynced ? "; re-synchronised the FAT copies" : "");
	if (g_json) {
		json_begin("recover");
		json_bool("found", true);
		json_u64("steps", (uint64_t)nrec);
		json_bool("rolled_back", rolled_back);
		json_u64("released_clusters", freed);
		json_bool("resynced", resynced != 0);
		json_bool("dirty", keep_dirty);
		json_end();
	}
	if (keep_dirty) {
		errcode("dirty_kept");
		warnmsg(DIRTY_KEPT);
	}
	rc = 1;
out:
	for (int i = 0; i < nrec; i++)
		free(recs[i].old);
	free(recs);
	free(jb);
	return rc;
}
