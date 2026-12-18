/* SPDX-License-Identifier: MIT
 *
 * What the arguments of a command name: the DEVICE (or image), and the files
 * or the copy destination on it, given in any of the ways the user may: a
 * device node, an image, DEVICE:/PATH, or paths on a mounted drive as this
 * computer shows them.  The system is asked through plat_volume_of,
 * plat_device_of, plat_partition_of and plat_fstype_of only, so the rules
 * are tested against a fake platform (tests/unit/args.c).
 */
#include "xfdefrag.h"

#include <errno.h>
#include <limits.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/stat.h>
#include <unistd.h>

/* "/Volumes/MYDRIVE/a/b.img" (or a relative path) on a mounted FAT/exFAT
 * volume -> its device node and "/a/b.img".  With may_not_exist the last
 * component need not exist yet (copy destinations). */
static bool on_mounted_volume(const char *path, bool may_not_exist, char *dev, size_t devsz,
			      char *rel, size_t relsz)
{
	char real[PATH_MAX], mnt[PATH_MAX], root[PATH_MAX], rp[PATH_MAX];
	const char *probe = real; /* the nearest existing ancestor */
	if (!strncmp(path, "/dev/", 5))
		return false;
	if (!realpath(path, real)) {
		if (!may_not_exist || errno != ENOENT)
			return false;
		/* the nearest folder that exists, then the missing rest as given
		 * (copy_into then says which folder is missing) */
		char parent[PATH_MAX];
		snprintf(parent, sizeof parent, "%s", path);
		const char *rest;
		for (;;) {
			char *slash = strrchr(parent, '/');
			rest = path + (slash ? slash - parent + 1 : 0);
			if (slash == parent)
				parent[1] = 0;
			else if (slash)
				*slash = 0;
			else
				snprintf(parent, sizeof parent, ".");
			if (realpath(parent, rp))
				break;
			if (errno != ENOENT || !slash || slash == parent)
				return false;
		}
		size_t rl = strlen(rp);
		const char *sep = rp[rl - 1] == '/' ? "" : "/";
		if ((size_t)snprintf(real, sizeof real, "%s%s%s", rp, sep, rest) >= sizeof real)
			return false;
		probe = rp;
	}
	if (!plat_volume_of(probe, dev, devsz, mnt, sizeof mnt, root, sizeof root))
		return false;
	size_t ml = strlen(mnt);
	if (strncmp(real, mnt, ml) != 0 || (real[ml] && real[ml] != '/'))
		return false;
	/* a folder of the volume mounted there (bind mount): the path goes through it */
	if (strcmp(root, "/"))
		return (size_t)snprintf(rel, relsz, "%s%s", root, real + ml) < relsz;
	snprintf(rel, relsz, "%s", real[ml] ? real + ml : "/");
	return true;
}

/* A path that exists on this computer but not on a FAT/exFAT volume, and is
 * not a disk image either: explain instead of failing obscurely later. */
static bool not_fat_hint(const char *path)
{
	struct stat st;
	char fst[64];
	if (!strncmp(path, "/dev/", 5) || stat(path, &st) != 0)
		return false;
	if (S_ISREG(st.st_mode)) {
		uint8_t b[4096];
		FILE *f = fopen(path, "rb");
		size_t got = f ? fread(b, 1, sizeof b, f) : 0;
		if (f)
			fclose(f);
		if (got == sizeof b && (vol_probe(b) != FS_UNKNOWN || (b[510] == 0x55 && b[511] == 0xAA)))
			return false; /* a disk image */
	} else if (!S_ISDIR(st.st_mode)) {
		return false;
	}
	if (!plat_fstype_of(path, fst, sizeof fst))
		return false;
	bool fat = !strcmp(fst, "vfat") || !strcmp(fst, "msdos") || !strcmp(fst, "exfat");
	errcode(fat ? "usage" : "not_fat"); /* on FAT, the fix is to give its DEVICE */
	if (fat)
		errmsg("%s is on a FAT/exFAT drive mounted in a way XFDefrag cannot use; give its "
		       "DEVICE instead (see xfdefrag list)\n", path);
	else if (S_ISREG(st.st_mode))
		errmsg("%s is not a FAT/exFAT disk image, and the drive it is on is formatted "
		       "\"%s\".\n       XFDefrag works only on FAT and exFAT drives.\n", path, fst);
	else
		errmsg("%s is on a drive formatted \"%s\"; XFDefrag works only on FAT and exFAT "
		       "drives.\n", path, fst);
	return true;
}

/* Could this argument be the DEVICE (a device node, an image file, or a
 * macOS name like disk4s1)?  Otherwise it is a path inside the volume. */
static bool device_like(const char *a)
{
	struct stat st;
	if (!strncmp(a, "/dev/", 5) || stat(a, &st) == 0)
		return true;
	if (a[0] == 'r')
		a++;
	return !strncmp(a, "disk", 4) && a[4] >= '0' && a[4] <= '9';
}

/* "/dev/rdisk4s1", "/dev/disk4s1" and "disk4s1" name the same device, and
 * so do two nodes of one device (/dev/disk/by-label/USB and /dev/sdb1) */
static bool same_device(const char *a, const char *b)
{
	struct stat sa, sb;
	if (stat(a, &sa) == 0 && stat(b, &sb) == 0 &&
	    ((S_ISBLK(sa.st_mode) && S_ISBLK(sb.st_mode)) ||
	     (S_ISCHR(sa.st_mode) && S_ISCHR(sb.st_mode))) &&
	    sa.st_rdev == sb.st_rdev)
		return true;
	if (!strncmp(a, "/dev/", 5))
		a += 5;
	if (!strncmp(b, "/dev/", 5))
		b += 5;
	if (a[0] == 'r' && !strncmp(a + 1, "disk", 4))
		a++;
	if (b[0] == 'r' && !strncmp(b + 1, "disk", 4))
		b++;
	return !strcmp(a, b);
}

/* A host path on a partition of the whole disk given as DEVICE */
static int on_partition(const char *path, const char *part, const char *disk)
{
	errcode("usage");
	errmsg("%s is on %s, a partition of %s; give that partition or the path inside the "
	       "volume\n", path, part, disk);
	return EXIT_USAGE;
}

int resolve_targets(const char *cmd, const char **args, int nargs, targets_t *t)
{
	if (!strcmp(cmd, "copy")) {
		if (nargs != 2) {
			errcode("usage");
			errmsg("usage: xfdefrag copy FILE DEVICE:/PATH   or   xfdefrag copy FILE "
			       "/Volumes/MYDRIVE/PATH\n       (Linux: /media/USER/MYDRIVE/PATH)\n");
			return EXIT_USAGE;
		}
		static char dev[1024], rel[PATH_MAX];
		const char *colon = strstr(args[1], ":/");
		/* DEVICE:/PATH first: "disk4s1:/x" or "a.img:/x" is not a path that
		 * does not exist yet in the current folder */
		struct stat st;
		char pre[1024];
		bool dev_form = colon && (size_t)(colon - args[1]) < sizeof pre;
		if (dev_form) {
			snprintf(pre, sizeof pre, "%.*s", (int)(colon - args[1]), args[1]);
			dev_form = device_like(pre) && !(stat(pre, &st) == 0 && S_ISDIR(st.st_mode));
		}
		if (!dev_form && on_mounted_volume(args[1], true, dev, sizeof dev, rel, sizeof rel)) {
			t->dst = rel;
		} else if (colon) {
			snprintf(dev, sizeof dev, "%.*s", (int)(colon - args[1]), args[1]);
			t->dst = colon + 1;
		} else {
			if (not_fat_hint(args[1]))
				return EXIT_USAGE;
			errcode("usage");
			errmsg("destination must be a path on a mounted FAT/exFAT drive "
			       "(macOS: /Volumes/MYDRIVE/...,\n       Linux: /media/USER/MYDRIVE/...) "
			       "or look like DEVICE:/path/on/volume\n");
			return EXIT_USAGE;
		}
		/* the drive is unmounted before the source is read: every volume of
		 * it, whatever its file system */
		char sdev[1024], srel[PATH_MAX];
		if (plat_device_of(args[0], sdev, sizeof sdev) &&
		    (same_device(sdev, dev) || plat_partition_of(sdev, dev))) {
			errcode("source_on_dest");
			if (on_mounted_volume(args[0], false, sdev, sizeof sdev, srel, sizeof srel))
				errmsg("%s is on the destination drive; use xfdefrag defrag -f PATH to "
				       "put it in one piece\n", args[0]);
			else /* defrag -f takes only FAT/exFAT */
				errmsg("%s is on another partition of the destination drive, which is "
				       "unmounted before the copy; copy it to another drive first\n",
				       args[0]);
			return EXIT_USAGE;
		}
		t->dev = dev;
		t->src = args[0];
		return 0;
	}

	/* Arguments: one DEVICE (or image), and/or files and folders on a
	 * mounted drive, given as they appear on this computer (e.g. dragged in
	 * from Finder).  -f also takes paths within the volume. */
	static char dev[1024];
	dev[0] = 0;
	char (*rels)[PATH_MAX] = xcalloc((size_t)(nargs + t->nfiles) + 1, PATH_MAX);
	int nrel = 0, nuser = t->nfiles;
	char tdev[1024];
	bool dev_given = false; /* then -f paths not on it are inside the volume */
	const char *dev_path = NULL; /* the path dev was taken from */
	for (int i = 0; i < nargs; i++) {
		if (on_mounted_volume(args[i], false, tdev, sizeof tdev, rels[nrel], PATH_MAX)) {
			if (dev[0] && !same_device(dev, tdev)) {
				if (plat_partition_of(tdev, dev))
					return on_partition(args[i], tdev, dev);
				errcode("usage");
				errmsg("%s is not on %s\n", args[i], dev);
				return EXIT_USAGE;
			}
			if (!dev[0])
				dev_path = args[i];
			snprintf(dev, sizeof dev, "%s", tdev);
			if (strcmp(rels[nrel], "/"))
				t->files[t->nfiles++] = rels[nrel++];
			continue;
		}
		if (!device_like(args[i])) {
			/* not a path on this computer: a path inside the volume */
			t->files[t->nfiles++] = args[i];
			continue;
		}
		if (not_fat_hint(args[i]))
			return EXIT_USAGE;
		dev_given = true;
		if (dev[0]) {
			if (same_device(dev, args[i]))
				continue; /* the drive of a path given before it */
			if (dev_path && plat_partition_of(dev, args[i]))
				return on_partition(dev_path, dev, args[i]);
			errcode("usage");
			errmsg("more than one device given (%s, %s)\n", dev, args[i]);
			return EXIT_USAGE;
		}
		snprintf(dev, sizeof dev, "%s", args[i]);
	}
	for (int i = 0; i < nuser; i++) {
		bool on = on_mounted_volume(t->files[i], false, tdev, sizeof tdev, rels[nrel], PATH_MAX);
		if (on && dev_given && plat_partition_of(tdev, dev)) /* as the positional form */
			return on_partition(t->files[i], tdev, dev);
		if (!on || (dev_given && !same_device(dev, tdev))) {
			if (!dev_given && t->files[i][0] == '/' && access(t->files[i], F_OK) == 0 &&
			    not_fat_hint(t->files[i]))
				return EXIT_USAGE;
			continue; /* a path within the volume */
		}
		if (!dev[0]) {
			snprintf(dev, sizeof dev, "%s", tdev);
		} else if (!same_device(dev, tdev)) {
			errcode("usage");
			errmsg("%s is not on %s\n", t->files[i], dev);
			return EXIT_USAGE;
		}
		t->files[i] = rels[nrel++];
	}
	if (!dev[0]) {
		errcode("usage");
		errmsg("'%s' needs a DEVICE, or a file on a mounted drive (try --help)\n", cmd);
		return EXIT_USAGE;
	}
	t->dev = dev;
	return 0;
}
