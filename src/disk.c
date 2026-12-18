/* SPDX-License-Identifier: MIT
 *
 * Device and image access.
 *
 * All filesystem I/O goes through disk_read()/disk_write(), which take
 * offsets relative to the start of the filesystem and handle alignment to
 * the device block size.  OS-specific parts live in platform_*.c.
 */
#include "xfdefrag.h"

#include <errno.h>
#include <fcntl.h>
#include <stdlib.h>
#include <string.h>
#include <sys/stat.h>
#include <unistd.h>

/* --fd N: use the descriptor the caller opened (the GUI gets it from
 * udisks) instead of opening DEVICE, after checking that it is DEVICE and
 * open as needed.  A copy is used (close-on-exec, like ours). */
static int adopt_fd(const disk_t *d, const struct stat *st, int mode)
{
	struct stat fs;
	if (fstat(g_fd, &fs) < 0) {
		errcode("fd_mismatch");
		errmsg("--fd %d: %s\n", g_fd, strerror(errno));
		return -1;
	}
	bool same = d->is_dev ? (S_ISBLK(fs.st_mode) || S_ISCHR(fs.st_mode)) &&
					fs.st_rdev == st->st_rdev
			      : S_ISREG(fs.st_mode) && fs.st_dev == st->st_dev &&
					fs.st_ino == st->st_ino;
	if (!same) {
		errcode("fd_mismatch");
		errmsg("--fd %d is not %s\n", g_fd, d->path);
		return -1;
	}
	int acc = fcntl(g_fd, F_GETFL) & O_ACCMODE;
	if (mode == DISK_RW ? acc != O_RDWR : acc == O_WRONLY) {
		errcode("fd_mismatch");
		errmsg("--fd %d is not open for %s\n", g_fd,
		       mode == DISK_RW ? "reading and writing" : "reading");
		return -1;
	}
	fcntl(g_fd, F_SETFD, FD_CLOEXEC); /* not for mount, udisksctl, ... */
	int fd = fcntl(g_fd, F_DUPFD_CLOEXEC, 3);
	if (fd < 0) {
		errcode("io");
		errmsg("--fd %d: %s\n", g_fd, strerror(errno));
	}
	return fd;
}

int disk_open(disk_t *d, const char *spec, int mode, bool allow_unmount)
{
	memset(d, 0, sizeof *d);
	d->fd = -1;
	d->crash_after = -1;
	d->blksz = 512;
	snprintf(d->spec, sizeof d->spec, "%s", spec);
	snprintf(d->path, sizeof d->path, "%s", spec);
	d->writable = mode == DISK_RW;

	const char *ca = getenv("XFDEFRAG_CRASH_AFTER"); /* testing only */
	if (ca && *ca) {
		d->crash_after = atoll(ca);
		d->crash_torn = getenv("XFDEFRAG_CRASH_TORN") != NULL;
		warnmsg("XFDEFRAG_CRASH_AFTER is set: this run will stop after %lld writes "
			"(testing only)\n", d->crash_after);
	}
	const char *fr = getenv("XFDEFRAG_FAIL_READ_AT"); /* testing only */
	d->fail_read_at = -1;
	if (fr && *fr) {
		d->fail_read_at = atoll(fr);
		warnmsg("XFDEFRAG_FAIL_READ_AT is set: a read starting at byte %lld of the "
			"device will fail (testing only)\n", d->fail_read_at);
	}
	const char *fw = getenv("XFDEFRAG_FAIL_WRITE_AT"); /* testing only */
	d->fail_write_at = -1;
	if (fw && *fw) {
		d->fail_write_at = atoll(fw);
		warnmsg("XFDEFRAG_FAIL_WRITE_AT is set: a write starting at byte %lld of the "
			"device will fail (testing only)\n", d->fail_write_at);
	}
	const char *cr = getenv("XFDEFRAG_CORRUPT_READBACK"); /* testing only */
	if (cr && *cr) {
		d->corrupt_readback = true;
		warnmsg("XFDEFRAG_CORRUPT_READBACK is set: data read back to verify it will "
			"differ (testing only)\n");
	}

	plat_resolve(d);
	struct stat st;
	if (stat(d->path, &st) < 0) {
		errcode(errno == ENOENT || errno == ENOTDIR ? "not_found"
			: errno == EACCES || errno == EPERM ? "permission" : "io");
		errmsg("%s: %s\n", d->spec, strerror(errno));
		return -1;
	}
	d->is_dev = S_ISBLK(st.st_mode) || S_ISCHR(st.st_mode);
	if (!d->is_dev && !S_ISREG(st.st_mode)) {
		errcode("not_device");
		errmsg("%s: not a device or image file\n", d->spec);
		return -1;
	}

	/* asked before anything is unmounted, so that a refusal changes nothing */
	if (plat_authorize(d, mode) < 0)
		return -1;

	/* image files too: check and dry runs read a mounted one live, as a device */
	int mounted = plat_mountpoint(d, d->mountpoint, sizeof d->mountpoint);
	if (mounted < 0 && mode == DISK_RW) { /* macOS: 'hdiutil info' failed */
		if (!g_signalled) { /* else a Ctrl-C cut it short: the stop is reported */
			errcode("io");
			errmsg("cannot tell whether %s is attached (hdiutil info failed); detach it "
			       "in Finder or try again\n", d->spec);
		}
		return -1;
	}
	if (mounted && mode == DISK_RW) {
		/* an image (loop device or hdiutil), or the caller's --fd: the
		 * caller unmounts */
		if (!allow_unmount || !d->is_dev || g_fd >= 0) {
			errcode("mounted");
			errmsg("%s is mounted at %s; unmount it first\n", d->spec, d->mountpoint);
			return -1;
		}
		if (plat_unmount(d) < 0) {
			plat_remount(d); /* whatever was unmounted before the failure */
			return -1;
		}
	}

	if (g_fd >= 0) {
		d->fd = adopt_fd(d, &st, mode);
		if (d->fd < 0)
			return -1;
	} else {
		d->fd = plat_open(d, mode);
	}
	if (d->fd < 0) {
		int e = errno;
		errcode(e == EACCES || e == EPERM ? "permission" : e == EBUSY ? "busy" : "io");
		errmsg("cannot open %s: %s\n", d->path, strerror(e));
		if ((e == EACCES || e == EPERM) && d->is_dev && !g_signalled) /* a tty Ctrl-C kills authopen */
			fprintf(stderr, "       %s\n", plat_access_hint());
		if (e == EBUSY)
			fprintf(stderr, "       The device is in use (mounted?).\n");
		plat_remount(d); /* do not leave it unmounted */
		return -1;
	}

	if (d->is_dev) {
		plat_geometry(d);
		if (!d->size) {
			off_t e = lseek(d->fd, 0, SEEK_END);
			if (e > 0)
				d->size = (uint64_t)e;
		}
	} else {
		d->size = (uint64_t)st.st_size;
	}
	if (d->blksz < 512 || d->blksz > 65536 || (d->blksz & (d->blksz - 1)))
		d->blksz = 512;
	return 0;
}

void disk_close(disk_t *d)
{
	if (d->fd >= 0)
		close(d->fd);
	d->fd = -1;
	free(d->bounce);
	d->bounce = NULL;
	d->bounce_sz = 0;
}

int disk_remount(disk_t *d)
{
	return plat_remount(d);
}

const char *media_name(int media)
{
	return media == MEDIA_HDD ? "hdd" : media == MEDIA_SOLID ? "solid" : "unknown";
}

int disk_media(const disk_t *d)
{
	const char *e = getenv("XFDEFRAG_MEDIA"); /* testing only: hdd, solid or unknown */
	if (e && *e)
		return !strcmp(e, "hdd") ? MEDIA_HDD : !strcmp(e, "solid") ? MEDIA_SOLID : MEDIA_UNKNOWN;
	return plat_media(d);
}

/* ------------------------------------------------------------------ */
/* I/O                                                                */
/* ------------------------------------------------------------------ */

static int full_pread(int fd, void *buf, size_t len, uint64_t off)
{
	uint8_t *p = buf;
	while (len) {
		ssize_t r = pread(fd, p, len, (off_t)off);
		if (r < 0) {
			if (errno == EINTR)
				continue;
			return -1;
		}
		if (r == 0) {
			errno = EIO;
			return -1;
		}
		p += r;
		off += (uint64_t)r;
		len -= (size_t)r;
	}
	return 0;
}

static int full_pwrite(int fd, const void *buf, size_t len, uint64_t off)
{
	const uint8_t *p = buf;
	while (len) {
		ssize_t r = pwrite(fd, p, len, (off_t)off);
		if (r < 0) {
			if (errno == EINTR)
				continue;
			return -1;
		}
		if (r == 0) {
			errno = EIO;
			return -1;
		}
		p += r;
		off += (uint64_t)r;
		len -= (size_t)r;
	}
	return 0;
}

static uint8_t *bounce(disk_t *d, size_t n)
{
	if (d->bounce_sz < n) {
		free(d->bounce);
		d->bounce = xmalloc_aligned(n);
		d->bounce_sz = n;
	}
	return d->bounce;
}

/* disk_read without reporting anything: 0, -1 = read error or -2 = beyond
 * the end of the device (errno set) */
static int read_quiet(disk_t *d, uint64_t off, void *buf, size_t len)
{
	uint64_t abs = d->base + off;
	if (len == 0)
		return 0;
	if (abs < off || (d->size && (abs > d->size || len > d->size - abs))) {
		errno = EIO;
		return -2;
	}
	if (d->fail_read_at >= 0 && abs == (uint64_t)d->fail_read_at) {
		errno = EIO; /* simulated bad sector (testing) */
		return -1;
	}
	if (abs % d->blksz == 0 && len % d->blksz == 0) {
		if (full_pread(d->fd, buf, len, abs) == 0)
			return 0;
	} else {
		uint64_t a0 = abs / d->blksz * d->blksz;
		uint64_t a1 = (abs + len + d->blksz - 1) / d->blksz * d->blksz;
		uint8_t *b = bounce(d, (size_t)(a1 - a0));
		if (full_pread(d->fd, b, (size_t)(a1 - a0), a0) == 0) {
			memcpy(buf, b + (abs - a0), len);
			return 0;
		}
	}
	return -1;
}

int disk_read_quiet(disk_t *d, uint64_t off, void *buf, size_t len)
{
	return read_quiet(d, off, buf, len) < 0 ? -1 : 0;
}

int disk_read(disk_t *d, uint64_t off, void *buf, size_t len)
{
	int r = read_quiet(d, off, buf, len);
	if (r == 0)
		return 0;
	int e = errno;
	unsigned long long abs = d->base + off;
	errcode("io");
	if (r == -2)
		errmsg("read beyond end of device (offset %llu)\n", abs);
	else
		errmsg("read error at offset %llu: %s\n", abs, strerror(e));
	errno = e;
	return -1;
}

/* As read_quiet: -2 = beyond the end of the device, -3 = opened read-only
 * (a bug), -1 = errno */
static int write_quiet(disk_t *d, uint64_t off, const void *buf, size_t len)
{
	uint64_t abs = d->base + off;
	if (len == 0 || d->dry_run)
		return 0;
	if (!d->writable) {
		errno = EROFS;
		return -3;
	}
	if (abs < off || (d->size && (abs > d->size || len > d->size - abs))) {
		errno = EIO;
		return -2;
	}

	if (d->crash_after >= 0 && ++d->nwrites > d->crash_after) {
		/* Simulated power loss for crash-recovery testing. */
		if (d->crash_torn && len > d->blksz &&
		    abs % d->blksz == 0)
			full_pwrite(d->fd, buf, d->blksz, abs);
		fsync(d->fd);
		fprintf(stderr, "\n[test] simulated crash after %lld writes\n", d->crash_after);
		_exit(99);
	}
	if (d->fail_write_at >= 0 && abs == (uint64_t)d->fail_write_at) {
		errno = EIO; /* simulated bad sector (testing) */
		return -1;
	}

	if (abs % d->blksz == 0 && len % d->blksz == 0) {
		if (full_pwrite(d->fd, buf, len, abs) == 0)
			return 0;
	} else {
		uint64_t a0 = abs / d->blksz * d->blksz;
		uint64_t a1 = (abs + len + d->blksz - 1) / d->blksz * d->blksz;
		uint8_t *b = bounce(d, (size_t)(a1 - a0));
		if (full_pread(d->fd, b, (size_t)(a1 - a0), a0) == 0) {
			memcpy(b + (abs - a0), buf, len);
			if (full_pwrite(d->fd, b, (size_t)(a1 - a0), a0) == 0)
				return 0;
		}
	}
	return -1;
}

int disk_write_quiet(disk_t *d, uint64_t off, const void *buf, size_t len)
{
	return write_quiet(d, off, buf, len) < 0 ? -1 : 0;
}

int disk_write(disk_t *d, uint64_t off, const void *buf, size_t len)
{
	int r = write_quiet(d, off, buf, len);
	if (r == 0)
		return 0;
	int e = errno;
	unsigned long long abs = d->base + off;
	if (r == -3) {
		errmsg("internal: write to read-only device\n");
	} else {
		errcode("io");
		if (r == -2)
			errmsg("write beyond end of device (offset %llu)\n", abs);
		else
			errmsg("write error at offset %llu: %s\n", abs, strerror(e));
	}
	errno = e;
	return -1;
}

/* Write barrier: everything written so far is on stable storage. */
int disk_sync(disk_t *d)
{
	if (d->dry_run || !d->writable)
		return 0;
	if (plat_sync(d) < 0) {
		errcode("io");
		errmsg("flushing %s failed: %s\n", d->path, strerror(errno));
		return -1;
	}
	return 0;
}

/* Make sure a subsequent read really comes from the media (verification). */
void disk_drop_cache(disk_t *d, uint64_t off, uint64_t len)
{
	if (d->corrupt_readback && len && !d->dry_run) {
		/* Simulated failing drive: it did not keep what was written.
		 * Only data read back for verification gets here. */
		uint64_t a0 = (d->base + off) / d->blksz * d->blksz;
		uint8_t *b = bounce(d, d->blksz);
		if (full_pread(d->fd, b, d->blksz, a0) == 0) {
			b[(d->base + off) - a0] ^= 0xFF;
			full_pwrite(d->fd, b, d->blksz, a0);
		}
	}
	plat_drop_cache(d, off, len);
}

/* ------------------------------------------------------------------ */
/* Partition tables                                                   */
/* ------------------------------------------------------------------ */

typedef struct {
	int no;
	uint64_t off, size;
	int fs;
	int err;  /* errno of a failed read of its boot sector, else 0 */
	bool esp; /* EFI system partition: FAT, but never what the user means */
} part_t;

/* C12A7328-F81F-11D2-BA4B-00A0C93EC93B as stored on disk */
static const uint8_t esp_guid[16] = { 0x28, 0x73, 0x2A, 0xC1, 0x1F, 0xF8, 0xD2, 0x11,
				      0xBA, 0x4B, 0x00, 0xA0, 0xC9, 0x3E, 0xC9, 0x3B };

/* Quiet: a read error sets *ioerr (if not yet set) to its errno, so that
 * the caller reports an unreadable drive as such, not as "not FAT".  Reads
 * beyond the end (a table pointing past it) are not read errors. */
static int read_abs(disk_t *d, uint64_t abs, void *buf, size_t len, int *ioerr)
{
	uint64_t save = d->base;
	d->base = 0;
	int r = read_quiet(d, abs, buf, len);
	d->base = save;
	if (r == -1 && !*ioerr)
		*ioerr = errno;
	return r < 0 ? -1 : 0;
}

/* The filesystem at 'off'; *vbytes (if not NULL) = the size its boot
 * sector claims for the volume. */
static int probe_at(disk_t *d, uint64_t off, uint64_t *vbytes, int *ioerr)
{
	uint8_t *b = xmalloc_aligned(4096);
	int fs = FS_UNKNOWN;
	if ((!d->size || (off <= d->size && d->size - off >= 4096)) &&
	    read_abs(d, off, b, 4096, ioerr) == 0)
		fs = vol_probe(b);
	if (vbytes && fs != FS_UNKNOWN)
		*vbytes = vol_probe_bytes(b, fs);
	free(b);
	return fs;
}

/* Does MBR entry (lba, cnt), read with 'sc'-byte LBAs, hold the filesystem
 * 'fs' of vbytes bytes found at its start, all inside the image file? */
static bool mbr_entry_fits(const disk_t *d, uint64_t lba, uint64_t cnt, uint64_t sc, int fs,
			   uint64_t vbytes)
{
	return fs != FS_UNKNOWN && (lba + cnt) * sc <= d->size && vbytes <= cnt * sc;
}

/* An MBR partition type that holds FAT or exFAT (0x07: exFAT or NTFS). */
static bool mbr_fat_type(uint8_t t)
{
	return t == 0x01 || t == 0x04 || t == 0x06 || t == 0x07 || t == 0x0B || t == 0x0C ||
	       t == 0x0E || t == 0xEF;
}

/* Convert an inclusive LBA range to bytes without wrapping. Partition tables
 * are untrusted: an overflowing LBA must never alias an unrelated offset in
 * the device. When its size is known, keep the whole range inside it too. */
static bool lba_range(const disk_t *d, uint64_t first, uint64_t last, uint32_t lb,
		      uint64_t *off, uint64_t *size)
{
	if (!lb || last < first || first > UINT64_MAX / lb)
		return false;
	uint64_t sectors = last - first;
	if (sectors == UINT64_MAX || ++sectors > UINT64_MAX / lb)
		return false;
	uint64_t start = first * lb, bytes = sectors * lb;
	if (bytes > UINT64_MAX - start ||
	    (d->size && (start > d->size || bytes > d->size - start)))
		return false;
	if (off)
		*off = start;
	if (size)
		*size = bytes;
	return true;
}

/* *ioerr: a failed read of the table itself; each entry's own read error
 * is in its 'err'.  *ext: an MBR extended partition was skipped. */
static int collect_partitions(disk_t *d, part_t *p, int max, int *ioerr, bool *ext)
{
	uint8_t *s = xmalloc_aligned(4096);
	int n = 0;
	if (read_abs(d, 0, s, 4096, ioerr) < 0 || s[510] != 0x55 || s[511] != 0xAA) {
		free(s);
		return 0;
	}
	bool gpt = false;
	for (int i = 0; i < 4; i++)
		if (s[446 + 16 * i + 4] == 0xEE)
			gpt = true;
	if (!gpt) {
		uint64_t vb512[4] = { 0 };
		for (int i = 0; i < 4 && n < max; i++) {
			const uint8_t *e = s + 446 + 16 * i;
			uint32_t lba = rd32(e + 8), cnt = rd32(e + 12);
			if (!e[4] || !lba || !cnt)
				continue;
			if (e[4] == 0x05 || e[4] == 0x0F || e[4] == 0x85) {
				*ext = true; /* extended partitions are not supported */
				continue;
			}
			p[n].no = i + 1;
			/* LBAs count the drive's logical sectors (4096 bytes on 4Kn) */
			p[n].off = (uint64_t)lba * d->blksz;
			p[n].size = (uint64_t)cnt * d->blksz;
			p[n].err = 0;
			p[n].fs = probe_at(d, p[n].off, &vb512[n], &p[n].err);
			p[n].esp = e[4] == 0xEF;
			n++;
		}
		/* An image file of a 4Kn drive (its block size is not known): use
		 * 4096-byte LBAs for the whole table when more entries hold a
		 * FAT/exFAT filesystem that fits them (and the file) at 4096 than
		 * at 512, or when no entry holds one at 512 and some entry does at
		 * 4096.  At the wrong scale an entry can point at another
		 * partition's filesystem, which is then larger than the entry.  On
		 * a tie the entries' types decide: the scale at which more of the
		 * fitting entries have a FAT/exFAT type wins, else 512 stays. */
		if (!d->is_dev && d->blksz == 512) {
			int fs4k[4], err4k[4] = { 0 };
			int fit512 = 0, fit4k = 0, typed512 = 0, typed4k = 0;
			bool any512 = false, any4k = false;
			for (int i = 0; i < n; i++) {
				const uint8_t *e = s + 446 + 16 * (p[i].no - 1);
				uint64_t lba = rd32(e + 8), cnt = rd32(e + 12), vb4k = 0;
				fs4k[i] = probe_at(d, lba * 4096, &vb4k, &err4k[i]);
				any512 |= p[i].fs != FS_UNKNOWN;
				any4k |= fs4k[i] != FS_UNKNOWN;
				bool f512 = mbr_entry_fits(d, lba, cnt, 512, p[i].fs, vb512[i]);
				bool f4k = mbr_entry_fits(d, lba, cnt, 4096, fs4k[i], vb4k);
				fit512 += f512;
				fit4k += f4k;
				typed512 += f512 && mbr_fat_type(e[4]);
				typed4k += f4k && mbr_fat_type(e[4]);
			}
			bool use4k = fit4k > fit512 || (fit4k == fit512 && typed4k > typed512) ||
				     (!any512 && any4k);
			for (int i = 0; use4k && i < n; i++) {
				const uint8_t *e = s + 446 + 16 * (p[i].no - 1);
				p[i].off = (uint64_t)rd32(e + 8) * 4096;
				p[i].size = (uint64_t)rd32(e + 12) * 4096;
				p[i].fs = fs4k[i];
				p[i].err = err4k[i];
			}
		}
		free(s);
		return n;
	}
	/* GPT: the header is in LBA 1; try 512 and 4096 byte sectors. */
	uint32_t lbs[2] = { 512, 4096 };
	for (int t = 0; t < 2 && n == 0; t++) {
		uint32_t lb = lbs[t];
		if (read_abs(d, lb, s, 4096, ioerr) < 0 || memcmp(s, "EFI PART", 8) != 0)
			continue;
		uint32_t hsz = rd32(s + 12);
		uint64_t current = rd64(s + 24), first_usable = rd64(s + 40), last_usable = rd64(s + 48);
		uint64_t elba = rd64(s + 72);
		uint32_t ecnt = rd32(s + 80), esz = rd32(s + 84);
		if (hsz < 92 || hsz > lb || current != 1 ||
		    !lba_range(d, first_usable, last_usable, lb, NULL, NULL) ||
		    esz < 128 || esz > 4096 || (esz & 7) || !ecnt || ecnt > 1024)
			continue;
		uint64_t bytes = (uint64_t)ecnt * esz;
		uint64_t abytes = (bytes + 4095) / 4096 * 4096;
		uint64_t table_off;
		/* The primary partition array must not be in the protective MBR or
		 * GPT header. Check its byte offset before multiplying: a corrupt LBA
		 * can wrap back into the image. Like Linux, its place relative to
		 * the usable range is not checked. */
		if (elba > UINT64_MAX / lb)
			continue;
		table_off = elba * lb;
		if (elba <= 1 || abytes > UINT64_MAX - table_off ||
		    (d->size && (table_off > d->size || abytes > d->size - table_off)))
			continue;
		uint8_t *tab = xmalloc_aligned((size_t)abytes);
		if (read_abs(d, table_off, tab, (size_t)abytes, ioerr) == 0) {
			for (uint32_t i = 0; i < ecnt && n < max; i++) {
				const uint8_t *e = tab + (uint64_t)i * esz;
				bool used = false;
				for (int k = 0; k < 16; k++)
					used |= e[k] != 0;
				if (!used)
					continue;
				uint64_t first = rd64(e + 32), last = rd64(e + 40), off, size;
				/* Like Linux, an entry outside the usable range is
				 * kept as long as it is inside the device. */
				if (!lba_range(d, first, last, lb, &off, &size))
					continue;
				p[n].no = (int)i + 1;
				p[n].off = off;
				p[n].size = size;
				p[n].err = 0;
				p[n].fs = probe_at(d, p[n].off, NULL, &p[n].err);
				p[n].esp = !memcmp(e, esp_guid, 16);
				n++;
			}
		}
		free(tab);
	}
	free(s);
	return n;
}

static const char *fs_name(int fs)
{
	switch (fs) {
	case FS_FAT12: return "FAT12";
	case FS_FAT16: return "FAT16";
	case FS_FAT32: return "FAT32";
	case FS_EXFAT: return "exFAT";
	default: return "other";
	}
}

int disk_select_partition(disk_t *d, int partno)
{
	d->base = 0;
	int ioerr = 0;
	if (partno <= 0 && probe_at(d, 0, NULL, &ioerr) != FS_UNKNOWN)
		return 0;

	part_t p[128];
	bool ext = false;
	int n = collect_partitions(d, p, 128, &ioerr, &ext);
	int pick = -1, cand = 0, unread = 0;
	for (int i = 0; i < n; i++) {
		if (partno > 0 && p[i].no == partno)
			pick = i;
		if (partno <= 0 && p[i].fs != FS_UNKNOWN && !p[i].esp) {
			cand++;
			if (pick < 0)
				pick = i;
		}
		/* an unreadable entry may hold the FAT the user means */
		if (partno <= 0 && p[i].err && !p[i].esp) {
			unread++;
			if (!ioerr)
				ioerr = p[i].err;
		}
	}
	if (partno > 0 && pick >= 0 && p[pick].err)
		ioerr = p[pick].err;
	if (ioerr && (partno > 0 ? pick < 0 || p[pick].fs == FS_UNKNOWN : cand == 0)) {
		errcode("io");
		errmsg("cannot read %s: %s\n", d->spec, strerror(ioerr));
		return -1;
	}
	if (partno > 4 && ext) {
		errcode("not_fat");
		errmsg("partition %d of %s is a logical partition inside an extended partition, "
		       "which is not supported on a whole disk; use the partition's own device "
		       "(e.g. /dev/sdb5, disk4s5)\n", partno, d->spec);
		return -1;
	}
	if (n == 0 && !ext) {
		errcode("not_fat");
		errmsg("%s does not contain a FAT or exFAT filesystem\n", d->spec);
		return -1;
	}
	if (partno > 0 && (pick < 0 || p[pick].fs == FS_UNKNOWN)) {
		errcode("not_fat");
		errmsg("partition %d of %s is not a FAT/exFAT filesystem\n", partno, d->spec);
		return -1;
	}
	if (partno <= 0 && (cand != 1 || unread)) {
		errcode(cand == 0 ? "not_fat" : "several_partitions");
		if (cand == 0 && ext)
			errmsg("no FAT or exFAT partition found on %s\n"
			       "       Logical partitions inside an extended partition are not "
			       "supported on a whole disk; use the partition's own device "
			       "(e.g. /dev/sdb5, disk4s5)\n", d->spec);
		else if (cand == 0)
			errmsg("no FAT or exFAT partition found on %s\n", d->spec);
		else if (cand == 1)
			errmsg("%s has partitions that could not be read; choose one with "
			       "--partition N:\n", d->spec);
		else
			errmsg("%s has several FAT/exFAT partitions; choose one with "
			       "--partition N:\n", d->spec);
		for (int i = 0; i < n; i++) {
			char hs[32];
			fprintf(stderr, "    partition %d: %s, %s%s\n", p[i].no,
				p[i].err ? "unreadable" : fs_name(p[i].fs),
				human_size(p[i].size, hs), p[i].esp ? " (EFI system partition)" : "");
		}
		return -1;
	}
	d->base = p[pick].off;
	/* every read and write stays inside the partition, whatever the
	 * (untrusted) filesystem in it claims about its own size */
	if (p[pick].size && (!d->size || d->size - d->base > p[pick].size))
		d->size = d->base + p[pick].size;
	if (d->base % d->blksz)
		warnmsg("partition %d is not aligned to the device block size\n", p[pick].no);
	vmsg("Using partition %d (%s) at offset %llu\n", p[pick].no, fs_name(p[pick].fs),
	     (unsigned long long)d->base);
	return 0;
}
