/* SPDX-License-Identifier: MIT
 *
 * A fake platform for the unit tests, linked instead of platform_*.c.  The
 * questions args.c asks the system are answered from a table of mounts that
 * a test sets up (fake_mount); everything else must not be reached.
 */
#include "unit.h"

#include <limits.h>
#include <stdlib.h>
#include <string.h>

static struct {
	char mnt[PATH_MAX], dev[64], fstype[16];
} mounts[8];
static int nmounts;

void fake_mount(const char *mnt, const char *dev, const char *fstype)
{
	snprintf(mounts[nmounts].mnt, sizeof mounts[0].mnt, "%s", mnt);
	snprintf(mounts[nmounts].dev, sizeof mounts[0].dev, "%s", dev);
	snprintf(mounts[nmounts].fstype, sizeof mounts[0].fstype, "%s", fstype);
	nmounts++;
}

/* The mount holding path: the longest mount point it starts with. */
static int mount_of(const char *path)
{
	int best = -1;
	size_t bl = 0;
	for (int i = 0; i < nmounts; i++) {
		size_t l = strlen(mounts[i].mnt);
		if (!strncmp(path, mounts[i].mnt, l) && (!path[l] || path[l] == '/') && l > bl) {
			best = i;
			bl = l;
		}
	}
	return best;
}

static bool is_fat(int m)
{
	return !strcmp(mounts[m].fstype, "vfat") || !strcmp(mounts[m].fstype, "exfat");
}

bool plat_volume_of(const char *path, char *dev, size_t devsz, char *mnt, size_t mntsz,
		    char *root, size_t rootsz)
{
	int m = mount_of(path);
	if (m < 0 || !is_fat(m))
		return false;
	snprintf(dev, devsz, "%s", mounts[m].dev);
	snprintf(mnt, mntsz, "%s", mounts[m].mnt);
	snprintf(root, rootsz, "/");
	return true;
}

bool plat_device_of(const char *path, char *dev, size_t devsz)
{
	char real[PATH_MAX];
	int m = realpath(path, real) ? mount_of(real) : -1;
	if (m < 0)
		return false;
	snprintf(dev, devsz, "%s", mounts[m].dev);
	return true;
}

/* /dev/sdb1 is a partition of /dev/sdb */
bool plat_partition_of(const char *part, const char *disk)
{
	size_t l = strlen(disk);
	return !strncmp(part, disk, l) && part[l] >= '1' && part[l] <= '9';
}

bool plat_fstype_of(const char *path, char *out, size_t n)
{
	char real[PATH_MAX];
	int m = realpath(path, real) ? mount_of(real) : -1;
	if (m < 0)
		return false;
	snprintf(out, n, "%s", mounts[m].fstype);
	return true;
}

/* Not used by the code under test. */
void plat_resolve(disk_t *d) { (void)d; abort(); }
int plat_mountpoint(const disk_t *d, char *mnt, size_t n) { (void)d; (void)mnt; (void)n; abort(); }
int plat_unmount(disk_t *d) { (void)d; abort(); }
int plat_remount(disk_t *d) { (void)d; abort(); }
int plat_authorize(const disk_t *d, int mode) { (void)d; (void)mode; abort(); }
int plat_open(disk_t *d, int mode) { (void)d; (void)mode; abort(); }
const char *plat_access_hint(void) { abort(); }
void plat_geometry(disk_t *d) { (void)d; abort(); }
int plat_sync(disk_t *d) { (void)d; abort(); }
void plat_drop_cache(disk_t *d, uint64_t off, uint64_t len) { (void)d; (void)off; (void)len; abort(); }
int plat_fsync_file(int fd) { (void)fd; abort(); }
void plat_old_state_dir(char *out, size_t n) { (void)out; (void)n; abort(); }
bool plat_utf8_default(void) { abort(); }
bool plat_names_equal(const char *a, size_t alen, const char *b) { (void)a; (void)alen; (void)b; abort(); }
int plat_media(const disk_t *d) { (void)d; abort(); }
