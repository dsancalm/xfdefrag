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
 * repaired and mounted since (flag clear), the journal is applied all the
 * same (macOS clears the flag when it mounts the drive again and the drive
 * is unmounted), unless it is of a run recovered elsewhere (its copy on the
 * volume is gone).  The step cut short is then rolled back only if its
 * sectors are exactly as the run left them.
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

/* When running under sudo (or pkexec, see plat_authorize), keep files
 * owned by the invoking user so that later runs without sudo can still use
 * them.  The state directory is in that user's home, so never follow
 * symbolic links here: a planted link must not make root chown (or
 * truncate) another file. */
static bool sudo_ids(uid_t *uid, gid_t *gid)
{
	if (geteuid() != 0)
		return false;
	const char *u = getenv("SUDO_UID"), *g = getenv("SUDO_GID");
	char *e1, *e2;
	if (u && g && *u && *g) {
		unsigned long a = strtoul(u, &e1, 10), b = strtoul(g, &e2, 10);
		if (*e1 || *e2)
			return false;
		*uid = (uid_t)a;
		*gid = (gid_t)b;
		return true;
	}
	/* pkexec gives only the user; the group is that user's own */
	u = getenv("PKEXEC_UID");
	if (!u || !*u)
		return false;
	unsigned long a = strtoul(u, &e1, 10);
	struct passwd *pw = *e1 ? NULL : getpwuid((uid_t)a);
	if (!pw)
		return false;
	*uid = (uid_t)a;
	*gid = pw->pw_gid;
	return true;
}

/* The journal lives in ~/.xfdefrag on Linux and macOS alike.  Under sudo
 * (or pkexec) that is the home of the user who ran it, not root's: sudo may
 * or may not reset HOME, and either way the journal stays in one place. */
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
	/* a trailing "/" would have the loop make the leaf 0755 */
	for (size_t n = strlen(tmp); n > 1 && tmp[n - 1] == '/'; n--)
		tmp[n - 1] = 0;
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

/* Open the journal directory d.  Under sudo the default directory is in
 * the invoking user's home, so a link there could make root create or
 * delete journal files anywhere: it is used only if it is a real directory
 * that only its owner (that user or root) can write to.  The test is made
 * on the open directory, and its files are then reached through it
 * (openat, unlinkat), so a link swapped in after the test is never
 * followed.  Returns the descriptor, -1 on error (errno), -2 if unsafe. */
static int open_journal_dir(const char *d, const char *dir)
{
	uid_t u;
	gid_t g;
	bool check = !dir_chosen(dir) && sudo_ids(&u, &g);
	int fd = open(d, O_RDONLY | O_DIRECTORY | O_CLOEXEC | (check ? O_NOFOLLOW : 0));
	if (fd < 0)
		return check && (errno == ELOOP || errno == ENOTDIR) ? -2 : -1;
	struct stat st;
	if (check && (fstat(fd, &st) < 0 || !S_ISDIR(st.st_mode) ||
		      (st.st_uid != 0 && st.st_uid != u) || (st.st_mode & 022))) {
		close(fd);
		return -2;
	}
	return fd;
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
	/* it must pass open_journal_dir's test (only made under sudo) */
	bool safe = true, found;
	uid_t u;
	gid_t g;
	if (sudo_ids(&u, &g)) {
		int fd = open_journal_dir(d, NULL);
		safe = fd >= 0;
		found = false;
		if (fd >= 0) {
			struct stat st;
			found = fstatat(fd, strrchr(out, '/') + 1, &st, AT_SYMLINK_NOFOLLOW) == 0;
			close(fd);
		} else if (fd == -2) {
			warnmsg("not reading journal directory " UNSAFE_DIR_MSG, d);
		} else if (errno != ENOENT) {
			warnmsg("cannot open journal directory %s: %s\n", d, strerror(errno));
		}
	} else {
		found = access(out, F_OK) == 0;
	}
	if (safe && found)
		return;
	plat_old_state_dir(d, sizeof d);
	int fd = open_journal_dir(d, dir); /* the same test as the default one */
	if (fd >= 0) {
		close(fd);
		path_for(id, d, old, sizeof old);
		snprintf(out, outsz, "%s", old);
		return;
	}
	if (fd == -2)
		warnmsg("not reading journal directory " UNSAFE_DIR_MSG, d);
	if (!safe)
		out[0] = 0; /* no journal */
}

/* The directory of a journal file find_journal found, opened through
 * open_journal_dir (checked unless the user chose it); *name: the file's
 * name in it.  -1 if it cannot be opened. */
static int journal_dir_of(const char *dir, const char *path, char *d, size_t dsz,
			  const char **name)
{
	snprintf(d, dsz, "%s", path);
	char *slash = strrchr(d, '/');
	if (!slash)
		return -1;
	*slash = 0;
	*name = slash + 1;
	return open_journal_dir(d, dir);
}

/* Delete a journal file find_journal found, through its directory. */
static void remove_journal(const char *dir, const char *path)
{
	char d[1024];
	const char *name;
	int dfd = journal_dir_of(dir, path, d, sizeof d, &name);
	if (dfd >= 0) {
		unlinkat(dfd, name, 0);
		close(dfd);
	}
}

static int full_sync(int fd)
{
	return plat_fsync_file(fd);
}

/* Make a new name in the journal directory survive a crash, as durably as
 * the file itself (full_sync).  A directory whose filesystem does not
 * support syncing it (EINVAL, ENOTSUP) is accepted as before: the file
 * itself was synced. */
static int sync_dir(int dfd)
{
	if (plat_fsync_file(dfd) < 0 && errno != EINVAL && errno != ENOTSUP)
		return -1;
	return 0;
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


/* On failure nothing is left open, and no file of this run behind. */
static int journal_begin(journal_t *j, vol_t *v, const char *dir)
{
	memset(j, 0, sizeof *j);
	j->fd = -1;
	j->dfd = -1;
	j->gen = random_gen(); /* records of other runs can never match */
	ident_t id;
	ident_of(v, &id);
	path_for(&id, dir, j->path, sizeof j->path);
	char d[1024];
	snprintf(d, sizeof d, "%s", j->path);
	char *slash = strrchr(d, '/'); /* path_for: always DIR/NAME */
	*slash = 0;
	const char *name = slash + 1;
	if (mkdirs(d) < 0) {
		errcode("journal");
		errmsg("cannot create journal directory %s: %s\n", d, strerror(errno));
		return -1;
	}
	j->dfd = open_journal_dir(d, dir);
	if (j->dfd < 0) {
		errcode("journal");
		if (j->dfd == -2)
			errmsg("not using journal directory " UNSAFE_DIR_MSG, d);
		else
			errmsg("cannot open journal directory %s: %s\n", d, strerror(errno));
		j->dfd = -1;
		return -1;
	}
	/* Any older journal has been dealt with by recovery.  Remove it and
	 * create a fresh file exclusively: opening an existing path with
	 * O_TRUNC would follow a planted symlink or hard link. */
	if (unlinkat(j->dfd, name, 0) < 0 && errno != ENOENT) {
		errcode("journal");
		errmsg("cannot replace journal %s: %s\n", j->path, strerror(errno));
		goto fail;
	}
	j->fd = openat(j->dfd, name, O_RDWR | O_CREAT | O_EXCL | O_NOFOLLOW | O_CLOEXEC, 0600);
	if (j->fd < 0) {
		errcode("journal");
		errmsg("cannot create journal %s: %s\n", j->path, strerror(errno));
		goto fail;
	}
	fix_owner_fd(j->fd);
	uint8_t h[J_HDR_SIZE];
	j->v = v;
	encode_header(h, &id, j->gen, v->was_dirty ? JH_FLAG_KEEP_DIRTY : 0);
	if (write_all(j->fd, h, sizeof h, 0) < 0 || full_sync(j->fd) < 0 || sync_dir(j->dfd) < 0) {
		errcode("journal");
		errmsg("cannot write journal %s: %s\n", j->path, strerror(errno));
		goto fail;
	}
	v->j = j;
	return 0;
fail:
	if (j->fd >= 0) {
		close(j->fd);
		j->fd = -1;
		unlinkat(j->dfd, name, 0);
	}
	close(j->dfd);
	j->dfd = -1;
	return -1;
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

/* The flags of the header of the journal on this computer. */
static uint32_t host_flags(const journal_t *j)
{
	return (j->v->was_dirty ? JH_FLAG_KEEP_DIRTY : 0) | (j->had_disk ? JH_FLAG_HAD_DISK : 0);
}

int journal_note_disk(journal_t *j, bool on)
{
	if (j->had_disk == on)
		return 0;
	j->had_disk = on;
	ident_t id;
	ident_of(j->v, &id);
	uint8_t h[J_HDR_SIZE];
	encode_header(h, &id, j->gen, host_flags(j));
	if (write_all(j->fd, h, sizeof h, 0) < 0 || full_sync(j->fd) < 0) {
		errcode("journal");
		errmsg("cannot write journal %s: %s\n", j->path, strerror(errno));
		return -1;
	}
	return 0;
}

int journal_attach_disk(journal_t *j, vol_t *v, uint64_t off, uint32_t cap)
{
	if (cap < JOURNAL_FILE_MIN)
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
static bool journal_wants_checkpoint(const journal_t *j)
{
	return j->since_reset >= 64 || (j->doff && (j->doverflow || j->dused > j->dcap / 2));
}

/* All logged moves are complete on disk: forget them. */
static int journal_checkpoint(journal_t *j)
{
	if (j->fd < 0)
		return 0;
	j->gen++;
	/* The copy on the volume first: cut off between the two writes, it is
	 * empty and the one here holds only complete steps, and recovery can
	 * use either.  The other way round, recovery would take the volume's
	 * older copy, maybe marked incomplete, for the current one. */
	if (j->doff) {
		j->doverflow = false;
		j->dused = J_HDR_SIZE;
		if (write_disk_header(j) < 0)
			return -1;
	}
	ident_t id;
	ident_of(j->v, &id);
	uint8_t h[J_HDR_SIZE];
	encode_header(h, &id, j->gen, host_flags(j));
	if (ftruncate(j->fd, J_HDR_SIZE) < 0 || write_all(j->fd, h, sizeof h, 0) < 0 ||
	    full_sync(j->fd) < 0) {
		errcode("journal");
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
	if (remove_file && j->dfd >= 0)
		unlinkat(j->dfd, strrchr(j->path, '/') + 1, 0);
	if (j->dfd >= 0)
		close(j->dfd);
	j->dfd = -1;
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

/* Read a journal file find_journal found, through its directory (as
 * remove_journal deletes it). */
static uint8_t *read_journal(const char *dir, const char *path, size_t *len)
{
	char d[1024];
	const char *name;
	int dfd = journal_dir_of(dir, path, d, sizeof d, &name);
	if (dfd < 0)
		return NULL;
	/* O_NONBLOCK: a FIFO put there must not block (it is rejected below) */
	int fd = openat(dfd, name, O_RDONLY | O_NOFOLLOW | O_NONBLOCK | O_CLOEXEC);
	close(dfd);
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

/* Mark the volume dirty straight on the disk, where vol_set_dirty would
 * (the FAT copies' FAT[1], else the boot sector). */
static int raw_set_dirty(disk_t *d, const boot_t *g, int fs)
{
	uint8_t e[4];
	if (fs == FS_EXFAT) {
		if (disk_read(d, 106, e, 2) < 0)
			return -1;
		wr16(e, (uint16_t)(rd16(e) | EXFAT_VOLFLAG_DIRTY));
		return disk_write(d, 106, e, 2);
	}
	if (fs == FS_FAT12) { /* the boot sector state byte, if there is one */
		if (disk_read(d, 37, e, 2) < 0)
			return -1;
		if (e[1] != 0x29 && e[1] != 0x28)
			return 0;
		e[0] |= BOOT_STATE_DIRTY;
		return disk_write(d, 37, e, 1);
	}
	for (uint32_t c = 0; c < g->nfats; c++) {
		if (g->one_fat && c != g->active)
			continue;
		uint64_t off = g->fat_start + (uint64_t)c * g->fat_bytes;
		if (fs == FS_FAT32) {
			if (disk_read(d, off + 4, e, 4) < 0)
				return -1;
			wr32(e, rd32(e) & ~(uint32_t)FAT32_CLEAN_BIT);
			if (disk_write(d, off + 4, e, 4) < 0)
				return -1;
		} else {
			if (disk_read(d, off + 2, e, 2) < 0)
				return -1;
			wr16(e, (uint16_t)(rd16(e) & ~FAT16_CLEAN_BIT));
			if (disk_write(d, off + 2, e, 2) < 0)
				return -1;
		}
	}
	return 0;
}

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
 * *rerr: a read failed, so a NULL result does not tell that there is none. */
static uint8_t *read_disk_journal(disk_t *d, const boot_t *g, int fs, size_t *outlen, bool *rerr)
{
	if (g->active >= g->nfats)
		return NULL;
	if (fs == FS_FAT12)
		return NULL; /* FAT12 volumes are too small to get a journal file */
	uint32_t cs = g->cs, ncl = g->ncl;
	uint64_t fat0 = g->fat_start + (uint64_t)g->active * g->fat_bytes;

	/* the root folder's bytes (at most JOURNAL_FILE_MAX) */
	uint8_t *rd = NULL;
	size_t rlen = 0;
	if (g->root_cl) {
		uint32_t c = g->root_cl;
		for (uint32_t k = 0; k < ncl && rlen < JOURNAL_FILE_MAX; k++) {
			if (c < 2 || c - 2 >= ncl)
				break;
			/* of a cluster larger than what is left: its start */
			size_t l = cs < JOURNAL_FILE_MAX - rlen ? cs : (size_t)(JOURNAL_FILE_MAX - rlen);
			rd = xrealloc(rd, rlen + l);
			if (disk_read(d, g->heap + (uint64_t)(c - 2) * cs, rd + rlen, l) < 0) {
				*rerr = true;
				break;
			}
			rlen += l;
			if (raw_fat_next(d, fs, fat0, c, &c) < 0) {
				*rerr = true;
				break;
			}
		}
	} else if (g->root_len && g->root_len <= JOURNAL_FILE_MAX) {
		rd = xmalloc((size_t)g->root_len);
		if (disk_read(d, g->root_off, rd, (size_t)g->root_len) == 0)
			rlen = (size_t)g->root_len;
		else
			*rerr = true;
	}

	uint32_t fc = 0;
	uint64_t size = 0;
	for (size_t o = 0; o + 32 <= rlen && !fc;) {
		const uint8_t *e = rd + o;
		if (e[0] == 0)
			break;
		if (fs == FS_EXFAT) {
			size_t step = 32;
			if (e[0] == EX_FILE) {
				uint8_t sc = e[1];
				step = 32u * (1u + sc);
				const uint8_t *s = e + 32;
				if (sc >= 2 && o + step <= rlen && s[0] == EX_STREAM && s[3] == 12 &&
				    e[64] == EX_NAME) {
					uint16_t u[15];
					for (int i = 0; i < 15; i++)
						u[i] = rd16(e + 66 + 2 * i);
					if (name_is_journal(u, 12) && is_journal_attr(rd16(e + 4)) &&
					    exfat_set_checksum(e, step) == rd16(e + 2)) {
						fc = rd32(s + 20);
						size = rd64(s + 24);
					}
				}
			}
			o += step;
		} else {
			if (e[0] != 0xE5 && (e[11] & 0x3F) != ATTR_LFN && is_journal_attr(e[11]) &&
			    !memcmp(e, JOURNAL_FILE_SFN, 11)) {
				fc = rd16(e + 26) | (fs == FS_FAT32 ? (uint32_t)rd16(e + 20) << 16 : 0);
				size = rd32(e + 28);
			}
			o += 32;
		}
	}
	free(rd);
	if (!fc || fc < 2 || fc - 2 >= ncl || size < J_HDR_SIZE || size > JOURNAL_FILE_MAX ||
	    (size + cs - 1) / cs > (uint64_t)ncl - (fc - 2))
		return NULL;
	uint8_t *jb = xmalloc((size_t)size);
	if (disk_read(d, g->heap + (uint64_t)(fc - 2) * cs, jb, (size_t)size) < 0) {
		*rerr = true;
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

/* The magic, and the CRC over the header's first 60 bytes. */
static bool header_ok(const uint8_t *b)
{
	return !memcmp(b, J_MAGIC, 8) && crc32_update(0, b, 60) == rd32(b + 60);
}

/* Header valid and for this volume?  Returns its generation, -1 if not. */
static int64_t check_header(const uint8_t *jb, size_t jlen, const ident_t *id, uint32_t *flags)
{
	if (jlen < J_HDR_SIZE || !header_ok(jb))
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

/* FAT sectors where a mirror on disk differs from the FAT in memory are
 * marked for writing (to all copies).  Returns how many. */
static uint32_t resync_mirrors(vol_t *v)
{
	uint32_t n = 0;
	if (v->fs == FS_EXFAT || !v->fat_mirror || v->nfats < 2)
		return 0;
	uint8_t *other = xmalloc_aligned(v->fat_mem);
	for (uint32_t k = 1; k < v->nfats; k++) {
		if (fat_read_copy(v, k, other) < 0)
			break;
		for (uint32_t s = 0; s < v->fat_mem / v->ss; s++) {
			if (memcmp(other + (size_t)s * v->ss, v->fat + (size_t)s * v->ss, v->ss)) {
				v->fat_dirty[s] = 1;
				n++;
			}
		}
	}
	free(other);
	return n;
}

/* Every record of the journal (on this computer or on the drive) has been
 * dealt with and the result is on the volume: make a fresh journal on this
 * computer, *out, with only a header (generation gen, flags), and open it
 * in j to journal the removal of the journal file on the volume like any
 * step.  Recovery cut off after that runs again with only that step to
 * check (the removal would make the earlier records look foreign, and takes
 * the drive's copy away) and frees the file's clusters if the removal was
 * done.  The file is written under another name and renamed into place:
 * an existing journal stays until the new one is complete, and a planted
 * link is replaced, never followed.  -1: not done (said). */
static int restart_journal(journal_t *j, vol_t *v, const char *dir, const ident_t *id,
			   uint32_t gen, uint32_t flags, char *out, size_t outsz)
{
	memset(j, 0, sizeof *j);
	j->fd = -1;
	j->dfd = -1;
	path_for(id, dir, out, outsz);
	char d[1024], tmp[300];
	snprintf(d, sizeof d, "%s", out);
	char *slash = strrchr(d, '/'); /* path_for: always DIR/NAME */
	*slash = 0;
	const char *name = slash + 1;
	snprintf(tmp, sizeof tmp, "%s.new", name);
	int dfd = mkdirs(d) < 0 ? -1 : open_journal_dir(d, dir);
	if (dfd < 0) {
		if (dfd == -2)
			warnmsg("not using journal directory " UNSAFE_DIR_MSG, d);
		else
			warnmsg("cannot open journal directory %s: %s\n", d, strerror(errno));
		return -1;
	}
	uint8_t h[J_HDR_SIZE];
	encode_header(h, id, gen, flags);
	unlinkat(dfd, tmp, 0);
	int fd = openat(dfd, tmp, O_WRONLY | O_CREAT | O_EXCL | O_NOFOLLOW | O_CLOEXEC, 0600);
	if (fd >= 0)
		fix_owner_fd(fd);
	if (fd < 0 || write_all(fd, h, sizeof h, 0) < 0 || full_sync(fd) < 0 ||
	    renameat(dfd, tmp, dfd, name) < 0 || sync_dir(dfd) < 0) {
		int e = errno;
		if (fd >= 0)
			close(fd);
		unlinkat(dfd, tmp, 0);
		close(dfd);
		warnmsg("cannot write journal %s: %s\n", out, strerror(e));
		return -1;
	}
	close(dfd);
	j->fd = fd;
	j->gen = gen;
	j->v = v;
	return 0;
}

/* Rewrite the header of a journal file find_journal found, in place. */
static int rewrite_header(const char *dir, const char *path, const ident_t *id, uint32_t gen,
			  uint32_t flags)
{
	char d[1024];
	const char *name;
	int dfd = journal_dir_of(dir, path, d, sizeof d, &name);
	if (dfd < 0)
		return -1;
	int fd = openat(dfd, name, O_WRONLY | O_NOFOLLOW | O_NONBLOCK | O_CLOEXEC);
	close(dfd);
	if (fd < 0)
		return -1;
	uint8_t h[J_HDR_SIZE];
	encode_header(h, id, gen, flags);
	struct stat st;
	int r = fstat(fd, &st) < 0 || !S_ISREG(st.st_mode) || write_all(fd, h, sizeof h, 0) < 0 ||
			full_sync(fd) < 0 ? -1 : 0;
	close(fd);
	return r;
}

/* Whether sector a equals b, but for the 'mask' bits of byte 'at' (-1: none). */
static bool same_sector(const uint8_t *a, const uint8_t *b, uint32_t len, int at, uint8_t mask)
{
	for (uint32_t k = 0; k < len; k++)
		if ((a[k] ^ b[k]) & ((int)k == at ? (uint8_t)~mask : 0xFF))
			return false;
	return true;
}

int journal_decide(const jfacts_t *f, bool *older_host)
{
	*older_host = false;
	if (!f->drive) {
		/* a read failed: the copy may still be there */
		if (f->drive_unreadable && f->host && (f->hflags & JH_FLAG_HAD_DISK))
			return JD_UNREADABLE;
		/* marked clean since, and the run's copy on the drive is gone: it
		 * was recovered elsewhere (a run that never had a copy cannot be
		 * told apart, and is applied: see step 1 of recover) */
		if (!f->dirty && (!f->host || (f->hflags & JH_FLAG_HAD_DISK)))
			return f->host ? JD_DISCARD : JD_NONE;
		/* The run that wrote the journal here kept a copy on the drive
		 * until it finished, and that copy is gone: the run was recovered
		 * elsewhere, and the volume (dirty) was written again since, by a
		 * run that only the other computer can recover.  Applying the old
		 * journal would mark that run's half-done step clean.  A run that
		 * had no copy on the drive (FAT12, root folder full, no space)
		 * cannot be told apart this way. */
		if (f->host && (f->hflags & JH_FLAG_HAD_DISK))
			return JD_STALE;
		return f->host ? JD_APPLY_HOST : JD_NONE;
	}
	/* Both copies of the same run carry the same generation: then the
	 * host copy is used (it is never incomplete).  A different one on
	 * the drive means the host journal is from an older run that was
	 * recovered elsewhere: the drive's copy is the current one.  One
	 * generation ahead, it is the same run, cut off in a checkpoint
	 * (journal_checkpoint): its empty copy on the drive is used. */
	if (f->host && f->dgen == f->hgen)
		return JD_APPLY_HOST;
	*older_host = f->host && f->dgen != f->hgen + 1;
	/* A record did not fit in the drive's copy.  Marked clean since:
	 * whoever did it (First Aid, fsck) may have repaired it, which cannot
	 * be told apart; asking for a repair again and again would not help. */
	if (f->dflags & JH_FLAG_INCOMPLETE)
		return f->dirty ? JD_INCOMPLETE : JD_INCOMPLETE_CLEAN;
	return JD_APPLY_DRIVE;
}

/* journal_recover; dry: only decides, without a word or a write.  *st, if
 * not NULL, gets journal_decide's answer and whether the volume is marked
 * dirty (JD_NONE when no volume or journal is found). */
static int recover(disk_t *d, const char *dir, bool interactive, bool dry, jstatus_t *st)
{
	if (st) {
		st->act = JD_NONE;
		st->dirty = false;
	}
	/* Identify the volume from its boot sector only: a torn directory
	 * entry would make a full scan fail. */
	uint8_t *b = xmalloc_aligned(4096);
	if (disk_read(d, 0, b, 4096) < 0) {
		free(b);
		return JR_ERR;
	}
	boot_t g;
	boot_parse(b, &g);
	int fs = g.fs;
	ident_t id;
	memset(&id, 0, sizeof id);
	id.serial = g.serial;
	bool dirty = g.marked_dirty;
	if (fs == FS_FAT12) {
		dirty |= g.dirty_unknown; /* cannot tell */
	} else if (fs == FS_FAT16 || fs == FS_FAT32) {
		if (g.active >= g.nfats) {
			dirty = true; /* damaged: keep the journal, never discard it */
		} else {
			uint8_t *fsec = xmalloc_aligned(g.ss);
			if (disk_read(d, g.fat_start + (uint64_t)g.active * g.fat_bytes, fsec, g.ss) == 0)
				dirty |= fat1_dirty(fs, fs == FS_FAT32 ? rd32(fsec + 4) : rd16(fsec + 2));
			else
				dirty = true; /* cannot tell: keep the journal */
			free(fsec);
		}
	}
	if (fs == FS_UNKNOWN) {
		free(b);
		return JR_NONE;
	}
	id.fs = (uint32_t)fs;
	id.ncl = g.ncl;
	id.cs = g.cs;
	id.heap_off = g.heap;

	/* The journal on this computer, else the copy on the volume (written
	 * by the same steps: it lets any computer finish the recovery). */
	char path[1024];
	find_journal(&id, dir, path, sizeof path);
	size_t jlen = 0;
	uint32_t jflags = 0;
	int64_t gen = -1;
	uint8_t *jb = read_journal(dir, path, &jlen);
	if (jb && (gen = check_header(jb, jlen, &id, &jflags)) < 0) {
		if (!dry)
			warnmsg("ignoring unreadable or foreign journal %s\n", path);
		free(jb);
		jb = NULL;
	}
	/* The copy on the drive: read here, judged with the host's by
	 * journal_decide (the single place that says what is applied). */
	jfacts_t f = { .host = jb != NULL, .dirty = dirty };
	if (jb) {
		f.hflags = jflags;
		f.hgen = (uint32_t)gen;
	}
	size_t dlen = 0;
	uint32_t dflags = 0;
	int64_t dgen = -1;
	uint8_t *db = read_disk_journal(d, &g, fs, &dlen, &f.drive_unreadable);
	if (db && (dgen = check_header(db, dlen, &id, &dflags)) < 0) {
		free(db);
		db = NULL;
	}
	if (db) {
		f.drive = true;
		f.dflags = dflags;
		f.dgen = (uint32_t)dgen;
	}
	free(b);
	bool older_host = false;
	int act = journal_decide(&f, &older_host);
	if (older_host && !dry)
		warnmsg("the journal on this computer is from an older run; using the "
			"one on the drive\n");
	bool on_disk = act == JD_APPLY_DRIVE || act == JD_INCOMPLETE || act == JD_INCOMPLETE_CLEAN;
	if (on_disk) {
		free(jb);
		jb = db;
		jlen = dlen;
		gen = dgen;
		jflags = dflags;
	} else {
		free(db);
	}
	if (st) {
		st->act = act;
		st->dirty = dirty;
	}
	switch (act) {
	case JD_UNREADABLE:
		/* a read failed: the copy may still be there, so the journal here
		 * is neither refused nor applied ('recover' may succeed later) */
		free(jb);
		return JR_ERR;
	case JD_DISCARD:
		if (!dry) {
			warnmsg("found an old journal for this volume, but the volume has been "
				"cleanly\n         unmounted since; discarding it (%s)\n", path);
			remove_journal(dir, path);
		}
		free(jb);
		return JR_NONE;
	case JD_STALE:
		if (!dry) {
			errcode("inconsistent");
			errmsg("the journal on this computer is from a run that was recovered elsewhere,\n"
			       "       and the volume was changed since, so the journal cannot be applied\n"
			       "       safely. Run xfdefrag recover on the computer that last ran it on this\n"
			       "       volume, or repair the volume (" REPAIR_HINT "). Journal: %s\n",
			       path);
		}
		free(jb);
		return JR_NEEDS_FSCK;
	case JD_INCOMPLETE_CLEAN:
		if (!dry)
			warnmsg("the journal kept on the drive is incomplete, and the volume has been\n"
				"         marked clean since; it is not applied. If files look wrong,\n"
				"         repair the volume (" REPAIR_HINT ").\n");
		free(jb);
		return JR_NONE;
	case JD_INCOMPLETE:
		if (!dry) {
			errcode("journal");
			errmsg("the journal kept on the drive is incomplete (the interrupted step was too\n"
			       "       large for it) and the one on the computer that ran it is not here.\n"
			       "       Run XFDefrag on that computer, or repair the volume\n"
			       "       (" REPAIR_HINT ").\n");
		}
		free(jb);
		return JR_NEEDS_FSCK;
	case JD_NONE:
		free(jb);
		return JR_NONE;
	}
	if (dry) {
		free(jb);
		return JR_DONE;
	}
	if (on_disk)
		msg("Using the recovery journal stored on the drive.\n");

	rec_t *recs = NULL;
	int nrec = parse_records(jb, jlen, (uint32_t)gen, &recs);

	msg("An interrupted XFDefrag run was found for this volume (%d pending step%s).\n",
	    nrec, nrec == 1 ? "" : "s");
	if (!dirty)
		msg("The volume has been marked clean since (the system checked or mounted it).\n");
	if (interactive && !ask_yes_no("Repair it now?", true)) {
		bool tty = !g_json && isatty(STDIN_FILENO); /* as ask_yes_no */
		if (!tty) {
			errcode("usage");
			errmsg("not running interactively; run 'xfdefrag recover' or add --yes\n");
		}
		for (int i = 0; i < nrec; i++)
			free(recs[i].old);
		free(recs);
		free(jb);
		return tty ? JR_ERR : JR_UNCONFIRMED;
	}

	int rc = JR_ERR;
	bool rolled_back = false, any_after = false, system_changed = false;
	/* marked clean since: dirty again before anything is written (a cut
	 * then leaves it to a check; marked clean at the end) */
	if (!dirty && (raw_set_dirty(d, &g, fs) < 0 || disk_sync(d) < 0))
		goto out;
	/* 1. The last commit may be torn (partly written): then undo it.
	 *
	 *    Directory sectors do not change between journaling and commit, so
	 *    each must match its before- or after-image; anything else means the
	 *    volume was modified since and the journal must not be applied
	 *    (on a volume marked clean since, the system did it: the step is
	 *    then left as it is, see below).
	 *    FAT sectors are judged on the active FAT copy only (mirrors are
	 *    re-synchronised from it below); before the commit they may also be
	 *    in a not-yet-flushed state, which is harmless: the old link is
	 *    still in place and the new clusters are freed as orphans. */
	if (nrec > 0) {
		rec_t *r = &recs[nrec - 1];
		bool all_after = true, foreign = false, fat_changed = false;
		const uint32_t ss = 512;
		for (int i = 0; i < r->nspans && !foreign; i++) {
			uint64_t off = r->s[i].off;
			/* commits only ever touch the FATs and folders: at least
			 * never write before the FAT or past the volume's end */
			if (off < g.fat_start || off > g.vol_bytes || !r->s[i].len ||
			    r->s[i].len > g.vol_bytes - off) {
				foreign = true;
				break;
			}
			bool is_fat = off >= g.fat_start && off < g.fat_start + g.fat_bytes * g.nfats;
			if (is_fat && g.fat_bytes && (off - g.fat_start) / g.fat_bytes != g.active)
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
					/* On a volume marked clean since, the system may also
					 * have written there (taken other clusters of the
					 * sector, which a rollback would undo): it is rolled
					 * back only as a whole before- or after-image.  FAT[1]'s
					 * clean and error bits are left out: whoever marked the
					 * volume clean changed them. */
					if (!dirty) {
						int at = -1;
						uint8_t mask = 0;
						if (off + o == g.fat_start + (uint64_t)g.active * g.fat_bytes) {
							at = fs == FS_FAT32 ? 7 : fs == FS_FAT16 ? 3 : -1;
							mask = fs == FS_FAT32 ? 0x0C : 0xC0; /* bits 27-26, 15-14 */
						}
						if (!same_sector(cur + o, r->s[i].after + o, l, at, mask) &&
						    !same_sector(cur + o, r->s[i].before + o, l, at, mask))
							fat_changed = true;
					}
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
				/* one the step does not change tells nothing about
				 * whether it was written (4 KiB sectors: most of a
				 * folder span), only whether someone else did */
				if (!memcmp(r->s[i].before + o, r->s[i].after + o, l)) {
					foreign |= !is_after;
					continue;
				}
				if (is_after)
					any_after = true;
				else
					all_after = false;
				if (!is_after && !is_before)
					foreign = true;
			}
			free(cur);
		}
		if (!dirty && (foreign || (fat_changed && any_after && !all_after))) {
			/* changed by the system since, where the step would be rolled
			 * back: it is left as it is (the full scan below checks the
			 * volume) */
			system_changed = true;
		} else if (foreign) {
			errcode("inconsistent");
			errmsg("the volume was changed after the interrupted run, so the journal\n"
			       "       cannot be applied safely. Repair the volume\n"
			       "       (" REPAIR_HINT "). Journal: %s\n",
			       on_disk ? "the copy stored on the drive (" JOURNAL_FILE_NAME ")" : path);
			rc = JR_NEEDS_FSCK;
			goto out;
		}
		if (!system_changed && any_after && !all_after) {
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
		errmsg("the volume could not be read%s.\n"
		       "       Repair it (" REPAIR_HINT ").\n",
		       rolled_back ? " after rolling back the last step" : "");
		rc = JR_NEEDS_FSCK;
		goto out;
	}
	/* FAT mirrors may be one write behind the active FAT: compared first,
	 * while the FAT in memory still equals the active copy on disk */
	uint32_t resynced = resync_mirrors(&v);
	uint32_t freed = 0;
	for (int i = 0; i < nrec; i++) {
		free_cluster_range(&v, recs[i].new_start, recs[i].new_len, &freed);
		for (uint32_t k = 0; k < recs[i].nold; k++)
			free_cluster_range(&v, recs[i].old[k].pstart, recs[i].old[k].len, &freed);
	}

	/* dirty before the run, but marked clean since: it stays clean */
	bool keep_dirty = (jflags & JH_FLAG_KEEP_DIRTY) && dirty;
	/* 3. the journal file goes last: cut off before that, recovery runs
	 *    again from the same journal (freeing only takes clusters no file
	 *    owns); its removal is journaled (restart_journal; without that
	 *    journal it is only invalidated, leaving the root folder as it is),
	 *    then the volume is marked clean */
	char jpath[1024] = "";
	bool fail = vol_flush(&v) < 0 || disk_sync(d) < 0;
	if (!fail) {
		journal_t jr;
		if (restart_journal(&jr, &v, dir, &id, (uint32_t)gen, jflags & JH_FLAG_KEEP_DIRTY,
				    jpath, sizeof jpath) == 0) {
			v.j = &jr;
			if (strcmp(path, jpath)) /* superseded: never to be found again */
				remove_journal(dir, path);
		} else {
			jpath[0] = 0;
			/* the journal here first stops claiming the copy it is
			 * about to wipe: cut off after that, recovery would take it
			 * for a run recovered elsewhere and refuse it.  If it
			 * cannot, as before (the copy is wiped all the same). */
			if (!on_disk && (jflags & JH_FLAG_HAD_DISK))
				rewrite_header(dir, path, &id, (uint32_t)gen,
					       jflags & ~(uint32_t)JH_FLAG_HAD_DISK);
		}
		fail = (v.j ? journal_file_remove(&v) : journal_file_invalidate(&v)) < 0;
		if (v.j) {
			v.j = NULL;
			journal_end(&jr, false);
		}
	}
	if (!fail)
		fail = vol_flush(&v) < 0 || disk_sync(d) < 0 || vol_mark_clean(&v, keep_dirty) < 0 ||
		       disk_sync(d) < 0;
	if (fail) {
		vol_close(&v);
		goto out;
	}
	vol_close(&v);
	remove_journal(dir, jpath[0] ? jpath : path);
	if (nrec == 0 && !freed && !resynced)
		msg("Recovered: no step was pending%s.\n",
		    keep_dirty ? "" : "; the volume is marked clean again");
	else
		msg("Recovered: %s; released %u orphaned cluster%s%s.\n",
		    system_changed ? "the system had changed the volume since the interruption, so "
				     "the interrupted step was left as it is (the volume checks out)"
		    : rolled_back ? "rolled back the interrupted step"
		    : nrec && !any_after ? "discarded the interrupted step (it had not been committed)"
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
		json_bool("system_changed", system_changed);
		json_bool("dirty", keep_dirty);
		json_end();
	}
	if (keep_dirty) {
		errcode("dirty_kept");
		warnmsg(DIRTY_KEPT);
	}
	rc = JR_DONE;
out:
	for (int i = 0; i < nrec; i++)
		free(recs[i].old);
	free(recs);
	free(jb);
	return rc;
}

int journal_recover(disk_t *d, const char *dir, bool interactive)
{
	return recover(d, dir, interactive, false, NULL);
}

void journal_status(disk_t *d, const char *dir, jstatus_t *st)
{
	recover(d, dir, false, true, st);
}

/* ------------------------------------------------------------------ */
/* A journaled run, start to end                                      */
/* ------------------------------------------------------------------ */

/* Something failed or was stopped after the volume may have been marked
 * dirty: keep the journal, and let recovery undo what was done and mark the
 * volume clean again.  MV_ERR, or MV_FATAL if that failed too, or
 * MV_UNRECOVERABLE if 'recover' cannot do it either (said already). */
int journal_abort(vol_t *v, journal_t *j, const char *jdir)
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
int journal_fail(vol_t *v, journal_t *j)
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
		return journal_abort(v, j, jdir);
	}
	int r = on_volume ? journal_file_setup(v, keep) : MV_OK;
	if (r == MV_FATAL)
		return journal_fail(v, j);
	if (r < 0) {
		errcode("journal");
		errmsg("could not set up the recovery journal on the volume\n");
		return journal_abort(v, j, jdir);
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

int journal_maybe_checkpoint(vol_t *v)
{
	if (!v->j || !journal_wants_checkpoint(v->j))
		return 0;
	if (vol_flush(v) < 0 || disk_sync(v->d) < 0)
		return -1;
	return journal_checkpoint(v->j);
}
