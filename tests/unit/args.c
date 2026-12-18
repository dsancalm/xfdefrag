/* SPDX-License-Identifier: MIT
 *
 * resolve_targets (args.c): every way of naming the drive and the files on
 * it must lead to the same device and paths within the volume, and a mix
 * that names two drives, or a copy whose source would vanish when the
 * destination is unmounted, must be refused before anything is opened.
 * The mounts are fake (fake_plat.c); the files are real, in a temporary
 * folder, because args.c looks at them with stat and realpath.
 */
#include "unit.h"

#include <fcntl.h>
#include <limits.h>
#include <stdlib.h>
#include <string.h>
#include <sys/stat.h>
#include <unistd.h>

static char T[PATH_MAX];      /* the temporary folder, resolved */
static char out[8192];        /* what the last call printed (--json events) */

static const char *P(const char *rel)
{
	static char buf[8][PATH_MAX + 64];
	static int k;
	char *b = buf[k++ % 8];
	snprintf(b, sizeof buf[0], "%s/%s", T, rel);
	return b;
}

static void touch(const char *rel)
{
	int fd = open(P(rel), O_CREAT | O_WRONLY, 0644);
	if (fd >= 0)
		close(fd);
}

/* resolve_targets with its output (errors as --json events) kept in out */
static int resolve(const char *cmd, const char **args, int nargs, const char **files,
		   int nfiles, targets_t *t)
{
	static const char *fbuf[16];
	memcpy(fbuf, files, (size_t)nfiles * sizeof *files);
	memset(t, 0, sizeof *t);
	t->files = fbuf;
	t->nfiles = nfiles;
	fflush(stdout);
	fflush(stderr);
	FILE *tmp = tmpfile();
	int o1 = dup(1), o2 = dup(2);
	dup2(fileno(tmp), 1);
	dup2(fileno(tmp), 2);
	g_json = true;
	int r = resolve_targets(cmd, args, nargs, t);
	g_json = false;
	fflush(stdout);
	fflush(stderr);
	dup2(o1, 1);
	dup2(o2, 2);
	close(o1);
	close(o2);
	rewind(tmp);
	size_t n = fread(out, 1, sizeof out - 1, tmp);
	out[n] = 0;
	fclose(tmp);
	return r;
}

#define REFUSED(r, code) \
	CHECK((r) == EXIT_USAGE && strstr(out, "\"code\":\"" code "\""), "got %d: %s", r, out)

static void defrag_cases(void)
{
	targets_t t;
	int r;

	/* a file as this computer shows it is the same as DEVICE + its path
	 * in the volume: what the GUI and a drag from Finder pass */
	r = resolve("defrag", (const char *[]){ P("usb/dir/a.txt") }, 1, NULL, 0, &t);
	CHECK(r == 0 && !strcmp(t.dev, "/dev/sdb1") && t.nfiles == 1 &&
		      !strcmp(t.files[0], "/dir/a.txt"),
	      "r=%d dev=%s n=%d", r, t.dev, t.nfiles);

	/* the mount point itself names the whole volume, no file selected */
	r = resolve("defrag", (const char *[]){ P("usb") }, 1, NULL, 0, &t);
	CHECK(r == 0 && !strcmp(t.dev, "/dev/sdb1") && t.nfiles == 0, "r=%d n=%d", r, t.nfiles);

	/* after a DEVICE, a path that is not on this computer is inside the volume */
	r = resolve("defrag", (const char *[]){ "/dev/sdb1", "/no/such/dir" }, 2, NULL, 0, &t);
	CHECK(r == 0 && !strcmp(t.dev, "/dev/sdb1") && t.nfiles == 1 &&
		      !strcmp(t.files[0], "/no/such/dir"),
	      "r=%d n=%d", r, t.nfiles);

	/* -f takes a path on this computer too, and gives the device */
	r = resolve("defrag", NULL, 0, (const char *[]){ P("usb/dir/a.txt") }, 1, &t);
	CHECK(r == 0 && !strcmp(t.dev, "/dev/sdb1") && !strcmp(t.files[0], "/dir/a.txt"),
	      "r=%d", r);

	/* the drive of a path, then the same drive by name: one device */
	r = resolve("defrag", (const char *[]){ P("usb/dir/a.txt"), "/dev/sdb1" }, 2, NULL, 0, &t);
	CHECK(r == 0 && !strcmp(t.dev, "/dev/sdb1") && t.nfiles == 1, "r=%d: %s", r, out);

	/* two drives in one command: refused, never half of it done */
	r = resolve("defrag", (const char *[]){ P("usb/dir/a.txt"), P("usb2/b.txt") }, 2, NULL, 0,
		    &t);
	REFUSED(r, "usage");
	r = resolve("defrag", (const char *[]){ "/dev/sdb1", "/dev/sdc1" }, 2, NULL, 0, &t);
	REFUSED(r, "usage");
	CHECK(strstr(out, "more than one device"), "%s", out);

	/* the whole disk, and a file on one of its partitions: the user must
	 * say which, or the disk's partition table would be read as a volume */
	r = resolve("defrag", (const char *[]){ "/dev/sdb", P("usb/dir/a.txt") }, 2, NULL, 0, &t);
	REFUSED(r, "usage");
	CHECK(strstr(out, "a partition of /dev/sdb"), "%s", out);
	r = resolve("defrag", (const char *[]){ P("usb/dir/a.txt"), "/dev/sdb" }, 2, NULL, 0, &t);
	CHECK(strstr(out, "a partition of /dev/sdb"), "%s", out);
	r = resolve("defrag", (const char *[]){ "/dev/sdb" }, 1, (const char *[]){ P("usb/dir/a.txt") },
		    1, &t);
	CHECK(strstr(out, "a partition of /dev/sdb"), "%s", out);

	/* a folder on a drive that is not FAT: said why, not "not found" later */
	r = resolve("check", (const char *[]){ P("home") }, 1, NULL, 0, &t);
	REFUSED(r, "not_fat");

	/* nothing that names a drive */
	r = resolve("check", (const char *[]){ "/no/such/file" }, 1, NULL, 0, &t);
	REFUSED(r, "usage");
	CHECK(strstr(out, "'check' needs a DEVICE"), "%s", out);
}

static void copy_cases(void)
{
	targets_t t;
	int r;

	/* the destination as this computer shows it, even a file that does
	 * not exist yet */
	r = resolve("copy", (const char *[]){ P("home/src.bin"), P("usb/dir/new.bin") }, 2, NULL, 0,
		    &t);
	CHECK(r == 0 && !strcmp(t.dev, "/dev/sdb1") && !strcmp(t.dst, "/dir/new.bin") &&
		      !strcmp(t.src, P("home/src.bin")),
	      "r=%d: %s", r, out);

	/* DEVICE:/PATH */
	r = resolve("copy", (const char *[]){ P("home/src.bin"), "/dev/sdc1:/x/y.bin" }, 2, NULL, 0,
		    &t);
	CHECK(r == 0 && !strcmp(t.dev, "/dev/sdc1") && !strcmp(t.dst, "/x/y.bin"), "r=%d: %s", r,
	      out);

	/* a folder named like DEVICE:/ in the current folder is a folder, not
	 * a device (img.img:/ would be an image) */
	r = resolve("copy", (const char *[]){ P("home/src.bin"), P("usb/dir:/z") }, 2, NULL, 0, &t);
	CHECK(r == 0 && !strcmp(t.dev, "/dev/sdb1") && !strcmp(t.dst, "/dir:/z"), "r=%d: %s", r, out);

	/* the source on the destination drive would be unmounted before it
	 * is read */
	r = resolve("copy", (const char *[]){ P("usb/dir/a.txt"), "/dev/sdb1:/a2.txt" }, 2, NULL, 0,
		    &t);
	REFUSED(r, "source_on_dest");
	CHECK(strstr(out, "defrag -f"), "%s", out);
	/* ... and so would one on another partition of the same disk */
	r = resolve("copy", (const char *[]){ P("other/f.bin"), "/dev/sdb:/f.bin" }, 2, NULL, 0, &t);
	REFUSED(r, "source_on_dest");
	CHECK(strstr(out, "another partition"), "%s", out);

	/* a destination that is neither on a FAT drive nor DEVICE:/PATH */
	r = resolve("copy", (const char *[]){ P("home/src.bin"), P("home") }, 2, NULL, 0, &t);
	REFUSED(r, "not_fat");
	r = resolve("copy", (const char *[]){ P("home/src.bin") }, 1, NULL, 0, &t);
	REFUSED(r, "usage");
}

void test_args(void)
{
	const char *tmp = getenv("TMPDIR");
	char tpl[PATH_MAX];
	snprintf(tpl, sizeof tpl, "%s/xfdefrag-unit-XXXXXX", tmp && *tmp ? tmp : "/tmp");
	if (!mkdtemp(tpl) || !realpath(tpl, T)) {
		CHECK(false, "cannot make a temporary folder");
		return;
	}
	const char *dirs[] = { "usb", "usb/dir", "usb2", "home", "other" };
	const char *files[] = { "usb/dir/a.txt", "usb2/b.txt", "home/src.bin", "other/f.bin" };
	for (size_t i = 0; i < sizeof dirs / sizeof *dirs; i++)
		mkdir(P(dirs[i]), 0755);
	for (size_t i = 0; i < sizeof files / sizeof *files; i++)
		touch(files[i]);
	fake_mount(P("usb"), "/dev/sdb1", "vfat");
	fake_mount(P("usb2"), "/dev/sdc1", "exfat");
	fake_mount(P("other"), "/dev/sdb2", "ext4");
	fake_mount(P("home"), "/dev/sda2", "ext4");

	defrag_cases();
	copy_cases();

	for (size_t i = 0; i < sizeof files / sizeof *files; i++)
		unlink(P(files[i]));
	for (size_t i = sizeof dirs / sizeof *dirs; i-- > 0;)
		rmdir(P(dirs[i]));
	rmdir(T);
}
