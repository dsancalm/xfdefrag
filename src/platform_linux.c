/* SPDX-License-Identifier: MIT
 *
 * Linux specifics: mount detection through /proc, exclusive opens,
 * block device ioctls and volume discovery through sysfs.
 */
#include "xfdefrag.h"

#include <ctype.h>
#include <dirent.h>
#include <errno.h>
#include <fcntl.h>
#include <limits.h>
#include <linux/fs.h>
#include <mntent.h>
#include <stdlib.h>
#include <string.h>
#include <strings.h>
#include <sys/ioctl.h>
#include <sys/stat.h>
#include <unistd.h>

void plat_resolve(disk_t *d)
{
	(void)d; /* device paths are used as given */
}

/* Is 'name' a partition of the whole-disk node 'disk'?  The kernel names
 * partitions disk + N, or disk + "p" + N when the disk name ends in a digit
 * (nvme0n1p1, mmcblk0p1, loop0p1).  So /dev/loop10 is not part of /dev/loop1
 * and /dev/sdb10 is not part of /dev/sdb1. */
static bool partition_name_of(const char *name, const char *disk)
{
	size_t dl = strlen(disk);
	if (!dl || strncmp(name, disk, dl) != 0)
		return false;
	const char *p = name + dl;
	if (disk[dl - 1] >= '0' && disk[dl - 1] <= '9') {
		if (*p != 'p')
			return false;
		p++;
	}
	if (*p < '0' || *p > '9')
		return false;
	while (*p >= '0' && *p <= '9')
		p++;
	return *p == 0;
}

/* Is the device, or (for a whole disk) any of its partitions, mounted? */
static int mountpoint_of(const char *spec, char *mnt, size_t n)
{
	char real[PATH_MAX];
	struct stat st;
	if (mnt && n)
		mnt[0] = 0;
	if (!realpath(spec, real) || stat(real, &st) < 0)
		return 0;
	FILE *f = setmntent("/proc/self/mounts", "r");
	if (!f)
		return 0;
	struct mntent *me;
	int found = 0;
	while (!found && (me = getmntent(f))) {
		char r2[PATH_MAX];
		struct stat s2;
		if (strncmp(me->mnt_fsname, "/dev/", 5) != 0 || !realpath(me->mnt_fsname, r2))
			continue;
		bool same = S_ISBLK(st.st_mode) && stat(r2, &s2) == 0 && S_ISBLK(s2.st_mode) &&
			    s2.st_rdev == st.st_rdev;
		/* whole disk: /dev/sdb vs /dev/sdb1, /dev/mmcblk0 vs /dev/mmcblk0p1 */
		bool part = partition_name_of(r2, real);
		if (same || part) {
			if (mnt)
				snprintf(mnt, n, "%s", me->mnt_dir);
			found = 1;
		}
	}
	endmntent(f);
	return found;
}

int plat_mountpoint(const disk_t *d, char *mnt, size_t n)
{
	return mountpoint_of(d->path, mnt, n);
}

int plat_unmount(disk_t *d)
{
	errmsg("%s is mounted at %s.\n       Unmount it first:  sudo umount %s\n", d->spec,
	       d->mountpoint, d->mountpoint);
	return -1;
}

int plat_remount(disk_t *d)
{
	(void)d;
	return 0;
}

int plat_open(disk_t *d, int mode)
{
	struct stat st;
	int flags = (mode == DISK_RW ? O_RDWR : O_RDONLY) | O_CLOEXEC;
	/* O_EXCL on a block device fails with EBUSY while it is mounted */
	if (mode == DISK_RW && stat(d->path, &st) == 0 && S_ISBLK(st.st_mode))
		flags |= O_EXCL;
	return open(d->path, flags);
}

const char *plat_access_hint(void)
{
	return "Run with sudo, or add yourself to the 'disk' group.";
}

void plat_geometry(disk_t *d)
{
	int bs = 0;
	uint64_t sz = 0;
	if (ioctl(d->fd, BLKSSZGET, &bs) == 0 && bs > 0)
		d->blksz = (uint32_t)bs;
	if (ioctl(d->fd, BLKGETSIZE64, &sz) == 0)
		d->size = sz;
}

int plat_sync(disk_t *d)
{
	/* for block devices this also flushes the device's write cache */
	return fsync(d->fd);
}

void plat_drop_cache(disk_t *d, uint64_t off, uint64_t len)
{
	posix_fadvise(d->fd, (off_t)(d->base + off), (off_t)len, POSIX_FADV_DONTNEED);
}

int plat_fsync_file(int fd)
{
	return fsync(fd);
}

void plat_state_dir(char *out, size_t n)
{
	const char *xdg = getenv("XDG_STATE_HOME"), *home = getenv("HOME");
	if (xdg && *xdg)
		snprintf(out, n, "%s/xfdefrag", xdg);
	else if (home && *home)
		snprintf(out, n, "%s/.local/state/xfdefrag", home);
	else
		snprintf(out, n, "/var/lib/xfdefrag");
}

bool plat_volume_of(const char *path, char *dev, size_t devsz, char *mnt, size_t mntsz)
{
	struct stat st, s2;
	if (stat(path, &st) != 0)
		return false;
	FILE *f = setmntent("/proc/self/mounts", "r");
	if (!f)
		return false;
	struct mntent *me;
	bool found = false;
	while (!found && (me = getmntent(f))) {
		if (strcmp(me->mnt_type, "vfat") && strcmp(me->mnt_type, "exfat") &&
		    strcmp(me->mnt_type, "msdos") && strcmp(me->mnt_type, "fuseblk"))
			continue;
		if (strncmp(me->mnt_fsname, "/dev/", 5) || stat(me->mnt_dir, &s2) != 0 ||
		    s2.st_dev != st.st_dev)
			continue;
		snprintf(dev, devsz, "%s", me->mnt_fsname);
		snprintf(mnt, mntsz, "%s", me->mnt_dir);
		found = true;
	}
	endmntent(f);
	return found;
}

bool plat_fstype_of(const char *path, char *out, size_t n)
{
	struct stat st, s2;
	if (stat(path, &st) != 0)
		return false;
	FILE *f = setmntent("/proc/self/mounts", "r");
	if (!f)
		return false;
	struct mntent *me;
	bool found = false;
	while (!found && (me = getmntent(f))) {
		if (stat(me->mnt_dir, &s2) == 0 && s2.st_dev == st.st_dev) {
			snprintf(out, n, "%s", me->mnt_type);
			found = true;
		}
	}
	endmntent(f);
	return found;
}

bool plat_names_equal(const char *a, size_t alen, const char *b)
{
	/* ASCII case folding only; names are compared byte for byte otherwise */
	return strlen(b) == alen && !strncasecmp(a, b, alen);
}

const char *plat_list_hint(void)
{
	return "run with sudo to see devices you cannot read";
}

bool plat_utf8_default(void)
{
	return false;
}

/* ------------------------------------------------------------------ */
/* Volume discovery                                                   */
/* ------------------------------------------------------------------ */

static bool read_line(const char *path, char *buf, size_t n)
{
	FILE *f = fopen(path, "r");
	if (!f)
		return false;
	bool ok = fgets(buf, (int)n, f) != NULL;
	fclose(f);
	if (ok)
		buf[strcspn(buf, "\n")] = 0;
	return ok;
}

/* EFI system partitions are FAT but never what the user means; udev
 * records the partition type GUID. */
static bool is_esp(const char *name)
{
	char p[PATH_MAX], dev[32], line[256];
	snprintf(p, sizeof p, "/sys/class/block/%s/dev", name);
	if (!read_line(p, dev, sizeof dev))
		return false;
	snprintf(p, sizeof p, "/run/udev/data/b%s", dev);
	FILE *f = fopen(p, "r");
	if (!f)
		return false;
	bool esp = false;
	while (fgets(line, sizeof line, f))
		if (!strncasecmp(line, "E:ID_PART_ENTRY_TYPE=c12a7328-f81f-11d2-ba4b-00a0c93ec93b",
				 57) ||
		    !strncmp(line, "E:ID_PART_ENTRY_TYPE=0xef", 25))
			esp = true;
	fclose(f);
	return esp;
}

static void label_for(const char *name, char *out, size_t n)
{
	out[0] = 0;
	DIR *d = opendir("/dev/disk/by-label");
	if (!d)
		return;
	struct dirent *e;
	while ((e = readdir(d))) {
		char p[PATH_MAX], t[PATH_MAX];
		if (e->d_name[0] == '.')
			continue;
		snprintf(p, sizeof p, "/dev/disk/by-label/%s", e->d_name);
		ssize_t l = readlink(p, t, sizeof t - 1);
		if (l <= 0)
			continue;
		t[l] = 0;
		const char *base = strrchr(t, '/');
		if (strcmp(base ? base + 1 : t, name))
			continue;
		size_t o = 0; /* udev escapes characters as \xNN */
		for (const char *s = e->d_name; *s && o + 1 < n; s++) {
			unsigned x;
			if (s[0] == '\\' && s[1] == 'x' && isxdigit((unsigned char)s[2]) &&
			    isxdigit((unsigned char)s[3]) && sscanf(s + 2, "%2x", &x) == 1) {
				out[o++] = (char)x;
				s += 3;
			} else {
				out[o++] = *s;
			}
		}
		out[o] = 0;
		sanitize_display(out);
		break;
	}
	closedir(d);
}

int list_volumes(volinfo_t **out, bool all)
{
	volinfo_t *arr = NULL;
	int n = 0, cap = 0;
	*out = NULL;
	DIR *d = opendir("/sys/class/block");
	if (!d)
		return 0;
	struct dirent *e;
	while ((e = readdir(d))) {
		const char *name = e->d_name;
		if (name[0] == '.' || !strncmp(name, "ram", 3) || !strncmp(name, "zram", 4) ||
		    !strncmp(name, "dm-", 3) || !strncmp(name, "sr", 2) ||
		    (!all && !strncmp(name, "loop", 4)))
			continue;
		char p[PATH_MAX], buf[64];
		if (strlen(name) + 5 >= sizeof ((volinfo_t *)0)->dev)
			continue; /* not a name the kernel gives block devices */
		volinfo_t vi;
		memset(&vi, 0, sizeof vi);
		snprintf(vi.dev, sizeof vi.dev, "/dev/%s", name);
		snprintf(p, sizeof p, "/sys/class/block/%s/size", name);
		if (read_line(p, buf, sizeof buf))
			vi.size = strtoull(buf, NULL, 10) * 512;
		if (!vi.size)
			continue;
		snprintf(p, sizeof p, "/sys/class/block/%s/removable", name);
		if (!read_line(p, buf, sizeof buf)) {
			snprintf(p, sizeof p, "/sys/class/block/%s/../removable", name);
			if (!read_line(p, buf, sizeof buf))
				buf[0] = '0';
		}
		vi.removable = buf[0] == '1' || !strncmp(name, "mmcblk", 6);
		vi.internal = !vi.removable;
		int fd = open(vi.dev, O_RDONLY | O_CLOEXEC);
		if (fd < 0)
			continue;
		uint8_t *b = xmalloc_aligned(4096);
		ssize_t r = pread(fd, b, 4096, 0);
		close(fd);
		int fs = r == 4096 ? vol_probe(b) : FS_UNKNOWN;
		free(b);
		if (fs == FS_UNKNOWN || is_esp(name))
			continue;
		snprintf(vi.fstype, sizeof vi.fstype, "%s", fs == FS_EXFAT ? "exFAT" : "FAT");
		label_for(name, vi.label, sizeof vi.label);
		mountpoint_of(vi.dev, vi.mount, sizeof vi.mount);
		if (all || vi.removable) {
			if (n == cap) {
				cap = cap ? cap * 2 : 16;
				arr = xrealloc(arr, (size_t)cap * sizeof *arr);
			}
			arr[n++] = vi;
		}
	}
	closedir(d);
	*out = arr;
	return n;
}
