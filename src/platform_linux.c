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
#include <linux/magic.h>
#include <mntent.h>
#include <signal.h>
#include <spawn.h>
#include <stdlib.h>
#include <string.h>
#include <strings.h>
#include <sys/ioctl.h>
#include <sys/mount.h>
#include <sys/stat.h>
#include <sys/statfs.h>
#include <sys/sysmacros.h>
#include <sys/wait.h>
#include <unistd.h>

extern char **environ;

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

/* Is a device mounted, or one stacked on it (kpartx/device-mapper)? */
static int dev_or_holder_mounted(const char *name, char *mnt, size_t n)
{
	char p[PATH_MAX];
	snprintf(p, sizeof p, "/dev/%s", name);
	if (mountpoint_of(p, mnt, n))
		return 1;
	snprintf(p, sizeof p, "/sys/block/%s/holders", name);
	DIR *dir = opendir(p);
	if (!dir)
		return 0;
	int found = 0;
	struct dirent *de;
	while (!found && (de = readdir(dir)))
		if (de->d_name[0] != '.')
			found = dev_or_holder_mounted(de->d_name, mnt, n);
	closedir(dir);
	return found;
}

/* An image file: mounted through a loop device (or something stacked on
 * it), or directly by a driver that names the file as its source (FUSE)? */
static int image_mountpoint(const char *path, char *mnt, size_t n)
{
	struct stat st, s2;
	if (mnt && n)
		mnt[0] = 0;
	if (stat(path, &st) < 0)
		return 0;
	int found = 0;
	FILE *mf = setmntent("/proc/self/mounts", "r");
	struct mntent *me;
	while (mf && !found && (me = getmntent(mf)))
		if (me->mnt_fsname[0] == '/' && stat(me->mnt_fsname, &s2) == 0 &&
		    S_ISREG(s2.st_mode) && s2.st_dev == st.st_dev && s2.st_ino == st.st_ino) {
			if (mnt)
				snprintf(mnt, n, "%s", me->mnt_dir);
			found = 1;
		}
	if (mf)
		endmntent(mf);
	DIR *dir = opendir("/sys/block");
	if (!dir)
		return found;
	struct dirent *de;
	while (!found && (de = readdir(dir))) {
		if (strncmp(de->d_name, "loop", 4) != 0)
			continue;
		char p[PATH_MAX], back[PATH_MAX];
		snprintf(p, sizeof p, "/sys/block/%s/loop/backing_file", de->d_name);
		FILE *f = fopen(p, "r");
		if (!f)
			continue;
		bool ok = fgets(back, sizeof back, f) != NULL;
		fclose(f);
		if (!ok)
			continue;
		back[strcspn(back, "\n")] = 0;
		if (stat(back, &s2) == 0 && s2.st_dev == st.st_dev && s2.st_ino == st.st_ino)
			found = dev_or_holder_mounted(de->d_name, mnt, n);
	}
	closedir(dir);
	return found;
}

int plat_mountpoint(const disk_t *d, char *mnt, size_t n)
{
	return d->is_dev ? mountpoint_of(d->path, mnt, n) : image_mountpoint(d->path, mnt, n);
}

/* ------------------------------------------------------------------ */
/* Unmounting and mounting again                                      */
/* ------------------------------------------------------------------ */

/* First of the candidate paths that is an executable file. */
static const char *find_tool(const char *const *cands)
{
	for (int i = 0; cands[i]; i++)
		if (access(cands[i], X_OK) == 0)
			return cands[i];
	return NULL;
}

static const char *udisksctl_path(void)
{
	static const char *const c[] = { "/usr/bin/udisksctl", "/bin/udisksctl", NULL };
	return find_tool(c);
}

static const char *mount_path(void)
{
	static const char *const c[] = { "/usr/bin/mount", "/bin/mount", "/usr/sbin/mount",
					  "/sbin/mount", NULL };
	return find_tool(c);
}

/* Remember every mounted volume of this device (or of its partitions). */
static void note_mounted(disk_t *d)
{
	char real[PATH_MAX];
	struct stat st;
	d->nwas_mounted = 0;
	if (!realpath(d->path, real) || stat(real, &st) < 0)
		return;
	FILE *f = setmntent("/proc/self/mounts", "r");
	if (!f)
		return;
	struct mntent *me;
	while (d->nwas_mounted < 8 && (me = getmntent(f))) {
		char r2[PATH_MAX];
		struct stat s2;
		if (strncmp(me->mnt_fsname, "/dev/", 5) != 0 || !realpath(me->mnt_fsname, r2))
			continue;
		bool same = S_ISBLK(st.st_mode) && stat(r2, &s2) == 0 && S_ISBLK(s2.st_mode) &&
			    s2.st_rdev == st.st_rdev;
		if (!same && !partition_name_of(r2, real))
			continue;
		if (strlen(r2) >= sizeof d->was_mounted[0] ||
		    strlen(me->mnt_dir) >= sizeof d->mnt_info[0].dir ||
		    strlen(me->mnt_type) >= sizeof d->mnt_info[0].type ||
		    strlen(me->mnt_opts) >= sizeof d->mnt_info[0].opts)
			continue; /* cannot be remembered exactly: left for the user */
		int k = d->nwas_mounted++;
		/* lengths checked above */
		memcpy(d->was_mounted[k], r2, strlen(r2) + 1);
		memcpy(d->mnt_info[k].dir, me->mnt_dir, strlen(me->mnt_dir) + 1);
		memcpy(d->mnt_info[k].type, me->mnt_type, strlen(me->mnt_type) + 1);
		memcpy(d->mnt_info[k].opts, me->mnt_opts, strlen(me->mnt_opts) + 1);
		d->mnt_info[k].udisks = false;
	}
	endmntent(f);
}

/* Is this entry noted by note_mounted (device as realpath, directory) still mounted? */
static bool mounted_at(const char *dev, const char *dir)
{
	FILE *f = setmntent("/proc/self/mounts", "r");
	if (!f)
		return false;
	struct mntent *me;
	bool found = false;
	while (!found && (me = getmntent(f))) {
		char r2[PATH_MAX];
		found = !strcmp(me->mnt_dir, dir) && realpath(me->mnt_fsname, r2) &&
			!strcmp(r2, dev);
	}
	endmntent(f);
	return found;
}

/* After a failed unmount: mount again only what did go, as on macOS. */
static void keep_unmounted(disk_t *d)
{
	int n = 0;
	for (int k = 0; k < d->nwas_mounted; k++)
		if (!mounted_at(d->was_mounted[k], d->mnt_info[k].dir)) {
			if (n != k) {
				memcpy(d->was_mounted[n], d->was_mounted[k], sizeof d->was_mounted[0]);
				memcpy(&d->mnt_info[n], &d->mnt_info[k], sizeof d->mnt_info[0]);
			}
			n++;
		}
	d->nwas_mounted = n;
	d->we_unmounted = n > 0;
}

/* Unmount every volume of the device, the way macOS does with diskutil.
 * As root this uses umount(2); as a normal user it asks udisks (the
 * desktop's automounter), which allows it for removable drives. */
int plat_unmount(disk_t *d)
{
	note_mounted(d);
	if (d->nwas_mounted == 0) {
		errcode("unmount_failed");
		errmsg("%s is mounted at %s, but its mount entry could not be read.\n"
		       "       Unmount it first:  sudo umount %s\n", d->spec, d->mountpoint,
		       d->mountpoint);
		return -1;
	}
	const char *udisks = geteuid() != 0 ? udisksctl_path() : NULL;
	for (int k = 0; k < d->nwas_mounted; k++) {
		const char *dev = d->was_mounted[k], *dir = d->mnt_info[k].dir;
		msg("Unmounting %s (%s)...\n", dev, dir);
		int ok;
		if (udisks) {
			const char *argv[] = { udisks, "unmount", "--no-user-interaction", "-b", dev,
					       NULL };
			ok = run_cmd(argv, false) == 0;
			d->mnt_info[k].udisks = ok;
		} else {
			ok = umount(dir) == 0;
			if (!ok && errno == EPERM) {
				errcode("permission");
				errmsg("%s is mounted at %s.\n       Run xfdefrag with sudo, or "
				       "unmount it first:  sudo umount %s\n", d->spec, dir, dir);
				d->nwas_mounted = k; /* remount what was already unmounted */
				d->we_unmounted = k > 0;
				return -1;
			}
		}
		if (!ok) {
			errcode("unmount_failed");
			/* a terminal Ctrl-C also kills udisksctl (same process group): then
			 * no advice.  udisksctl's status cannot tell a busy drive from a
			 * polkit refusal, so its advice covers both */
			errmsg("could not unmount %s%s%s%s.%s\n", dev, udisks ? "" : " (",
			       udisks ? "" : strerror(errno), udisks ? "" : ")",
			       g_signalled ? ""
			       : udisks ? " Close any files or apps using it, or run xfdefrag with sudo."
			       : " Close any files or apps using it and try again.");
			/* udisks can finish the unmount of a killed udisksctl */
			d->nwas_mounted = k + 1;
			d->mnt_info[k].udisks = udisks != NULL;
			keep_unmounted(d);
			return -1;
		}
		d->we_unmounted = true;
	}
	/* FUSE drivers can take a moment to let go */
	for (int i = 0; i < 20 && mountpoint_of(d->path, NULL, 0); i++)
		usleep(100000);
	if (mountpoint_of(d->path, NULL, 0)) {
		errcode("unmount_failed");
		errmsg("%s is still mounted. Close any files or apps using it and try again.\n",
		       d->spec);
		keep_unmounted(d);
		return -1;
	}
	return 0;
}

/* Options to pass when mounting again: FUSE mounts list options of the
 * FUSE layer (user_id=, blksize=, ...) that the helper rejects, so keep
 * only ro/rw there. */
static void remount_opts(const char *type, const char *opts, char *out, size_t n)
{
	if (strcmp(type, "fuseblk") && strncmp(type, "fuse.", 5)) {
		snprintf(out, n, "%s", opts);
		return;
	}
	bool ro = !strncmp(opts, "ro", 2) && (opts[2] == ',' || !opts[2]);
	snprintf(out, n, "%s", ro ? "ro" : "rw");
}

static int mkdirs_for_mount(const char *dir)
{
	char tmp[PATH_MAX];
	if (snprintf(tmp, sizeof tmp, "%s", dir) >= (int)sizeof tmp)
		return -1;
	for (char *p = tmp + 1; *p; p++) {
		if (*p != '/')
			continue;
		*p = 0;
		mkdir(tmp, 0755);
		*p = '/';
	}
	mkdir(tmp, 0755);
	struct stat st;
	return stat(tmp, &st) == 0 && S_ISDIR(st.st_mode) ? 0 : -1;
}

int plat_remount(disk_t *d)
{
	if (!d->we_unmounted)
		return 0;
	d->we_unmounted = false;
	int rc = 0;
	const char *mnt = mount_path(), *udisks = udisksctl_path();
	for (int k = 0; k < d->nwas_mounted; k++) {
		const char *dev = d->was_mounted[k], *dir = d->mnt_info[k].dir;
		const char *type = d->mnt_info[k].type;
		bool ok = false;
		char where[PATH_MAX] = "";
		if (d->mnt_info[k].udisks && udisks) {
			const char *argv[] = { udisks, "mount", "--no-user-interaction", "-b", dev,
					       NULL };
			ok = run_cmd(argv, true) == 0;
		} else if (mnt) {
			/* the automounter may have removed its mount point */
			char opts[512];
			remount_opts(type, d->mnt_info[k].opts, opts, sizeof opts);
			bool fuse = !strcmp(type, "fuseblk") || !strncmp(type, "fuse.", 5);
			if (mkdirs_for_mount(dir) == 0) {
				/* /proc/mounts says only "fuseblk" for FUSE drivers: let mount
				 * detect the type, then try the usual exFAT helpers */
				static const char *const fuse_types[] = { NULL, "exfat", "exfat-fuse" };
				for (int t = 0; t < (fuse ? 3 : 1) && !ok; t++) {
					const char *ty = fuse ? fuse_types[t] : type;
					const char *a1[] = { mnt, "-t", ty, "-o", opts, dev, dir, NULL };
					const char *a2[] = { mnt, "-o", opts, dev, dir, NULL };
					ok = run_cmd(ty ? a1 : a2, true) == 0;
				}
			}
		}
		if (ok)
			ok = mountpoint_of(dev, where, sizeof where) != 0;
		if (ok) {
			msg("Remounted %s at %s.\n", dev, where);
		} else {
			errcode("remount_failed");
			warnmsg("could not mount %s again; mount it yourself (or reconnect the "
				"drive)\n", dev);
			rc = -1;
		}
	}
	return rc;
}

static const char *pkexec_path(void)
{
	static const char *const c[] = { "/usr/bin/pkexec", "/bin/pkexec", NULL };
	return find_tool(c);
}

/* Variables the run as root keeps (pkexec starts it with almost none). */
static const char *const kept_env[] = { "XFDEFRAG_STATE_DIR", "NO_COLOR", "TERM",
					"LANG", "LC_ALL", "LC_CTYPE", NULL };

void plat_set_kept_env(const char *name_value)
{
	const char *eq = strchr(name_value, '=');
	if (!eq)
		return;
	for (int i = 0; kept_env[i]; i++)
		if (strlen(kept_env[i]) == (size_t)(eq - name_value) &&
		    !strncmp(kept_env[i], name_value, (size_t)(eq - name_value)))
			setenv(kept_env[i], eq + 1, 1);
}

/* Run this same command (g_cmdline) again as root with pkexec, which shows
 * polkit's password window (or asks on the terminal when there is no
 * desktop), and exit with its code; `what` names what needs it.  Not with
 * --json (stdin carries "stop" for this process; the app passes --fd) nor
 * as root.  pkexec starts the command in root's home with a bare
 * environment: the folder and the variables that matter go along as
 * --pkexec-cwd and --pkexec-env (main.c).  0 if it cannot be done (no
 * pkexec): the caller goes on as before; -1 if refused, reported. */
int plat_run_as_root(const char *what)
{
	if (geteuid() == 0 || g_fd >= 0 || g_json || !g_cmdline)
		return 0;
	const char *pk = pkexec_path();
	char self[PATH_MAX], cwd[PATH_MAX];
	ssize_t n = readlink("/proc/self/exe", self, sizeof self - 1);
	if (!pk || n <= 0 || !getcwd(cwd, sizeof cwd))
		return 0; /* then the open fails as before, with the sudo hint */
	self[n] = 0;

	int nargs = 0;
	while (g_cmdline[nargs])
		nargs++;
	const char **argv = xcalloc((size_t)nargs + 2 * 7 + 5, sizeof *argv);
	char envs[7][PATH_MAX + 32];
	int k = 0, ne = 0;
	argv[k++] = pk;
	argv[k++] = self;
	argv[k++] = "--pkexec-cwd";
	argv[k++] = cwd;
	for (int i = 0; kept_env[i]; i++) {
		const char *v = getenv(kept_env[i]);
		if (!v || (size_t)snprintf(envs[ne], sizeof envs[ne], "%s=%s", kept_env[i], v) >=
				  sizeof envs[ne])
			continue;
		argv[k++] = "--pkexec-env";
		argv[k++] = envs[ne++];
	}
	for (int i = 1; i < nargs; i++)
		argv[k++] = g_cmdline[i];
	argv[k] = NULL;

	msg("Asking for permission to open %s...\n", what);
	fflush(stdout);
	fflush(stderr);
	posix_spawnattr_t attr;
	posix_spawnattr_init(&attr);
	sigset_t def;
	sigemptyset(&def);
	sigaddset(&def, SIGPIPE);
	sigaddset(&def, SIGINT);
	sigaddset(&def, SIGTERM);
	sigaddset(&def, SIGHUP);
	sigaddset(&def, SIGQUIT);
	posix_spawnattr_setsigdefault(&attr, &def);
	posix_spawnattr_setflags(&attr, POSIX_SPAWN_SETSIGDEF);
	pid_t pid;
	int rc = posix_spawn(&pid, pk, NULL, &attr, (char *const *)argv, environ);
	posix_spawnattr_destroy(&attr);
	free(argv);
	if (rc != 0)
		return 0;
	/* A Ctrl-C on the terminal reaches the run as root too, which stops
	 * cleanly; this process only waits for it (it may not signal root). */
	signal(SIGINT, SIG_IGN);
	signal(SIGQUIT, SIG_IGN);
	signal(SIGHUP, SIG_IGN);
	int st;
	while (waitpid(pid, &st, 0) < 0)
		if (errno != EINTR)
			exit(EXIT_ERR);
	if (WIFEXITED(st) && (WEXITSTATUS(st) == 126 || WEXITSTATUS(st) == 127)) {
		/* pkexec: 126 the window was dismissed, 127 not authorized (or failed) */
		errcode("permission");
		errmsg("not allowed to open %s (the password request was cancelled or "
		       "refused, or pkexec could not run xfdefrag)\n", what);
		return -1;
	}
	if (WIFSIGNALED(st))
		errmsg("the run as root was stopped (signal %d)\n", WTERMSIG(st));
	exit(WIFEXITED(st) ? WEXITSTATUS(st) : EXIT_ERR);
}

/* A user who cannot open the device: the same command as root (above). */
int plat_authorize(const disk_t *d, int mode)
{
	if (geteuid() == 0 || !d->is_dev || g_fd >= 0)
		return 0;
	if (access(d->path, mode == DISK_RW ? R_OK | W_OK : R_OK) == 0)
		return 0;
	return plat_run_as_root(d->path);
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

/* Where earlier versions kept the journal: only read, to recover a run
 * interrupted before an update (the journal now lives in ~/.xfdefrag). */
void plat_old_state_dir(char *out, size_t n)
{
	const char *xdg = getenv("XDG_STATE_HOME"), *home = getenv("HOME");
	if (xdg && *xdg)
		snprintf(out, n, "%s/xfdefrag", xdg);
	else if (home && *home)
		snprintf(out, n, "%s/.local/state/xfdefrag", home);
	else
		snprintf(out, n, "/var/lib/xfdefrag");
}

/* /proc/self/mountinfo escapes ' ', '\t', '\n' and '\\' as \NNN (octal). */
static void unescape_octal(char *s)
{
	char *o = s;
	for (; *s; s++) {
		if (s[0] == '\\' && s[1] >= '0' && s[1] <= '3' && s[2] >= '0' && s[2] <= '7' &&
		    s[3] >= '0' && s[3] <= '7') {
			*o++ = (char)((s[1] - '0') << 6 | (s[2] - '0') << 3 | (s[3] - '0'));
			s += 3;
		} else {
			*o++ = *s;
		}
	}
	*o = 0;
}

typedef struct minfo {
	unsigned maj, min;  /* the file system's device number */
	char root[PATH_MAX]; /* the folder of the file system mounted there ("/": all of it) */
	char dir[PATH_MAX], type[64], src[PATH_MAX];
} minfo_t;

/* The mount holding 'path'.  /proc/self/mountinfo gives each mount's device
 * number, so no mount point needs a stat() (which could set off an
 * automount, hang on a dead network server, or, for a mount hidden under
 * another one, give the device of the one on top).  Of the mounts of that
 * device, the last one listed (the topmost) whose mount point holds the
 * path is taken. */
static bool mount_of(const char *path, minfo_t *m)
{
	struct stat st;
	char real[PATH_MAX];
	if (stat(path, &st) != 0 || !realpath(path, real))
		return false;
	FILE *f = fopen("/proc/self/mountinfo", "r");
	if (!f)
		return false;
	char *line = NULL;
	size_t cap = 0;
	bool found = false;
	while (getline(&line, &cap, f) > 0) {
		/* ID PARENT MAJ:MIN ROOT DIR OPTIONS [OPTIONAL...] - TYPE SOURCE SUPEROPTIONS */
		char *fld[6], *sp = NULL, *t = NULL;
		int k = 0;
		while (k < 6 && (t = strtok_r(k ? NULL : line, " \n", &sp)))
			fld[k++] = t;
		if (k < 6)
			continue;
		while ((t = strtok_r(NULL, " \n", &sp)) && strcmp(t, "-"))
			; /* optional fields */
		char *type = t ? strtok_r(NULL, " \n", &sp) : NULL;
		char *src = type ? strtok_r(NULL, " \n", &sp) : NULL;
		unsigned ma, mi;
		if (!src || sscanf(fld[2], "%u:%u", &ma, &mi) != 2 || ma != major(st.st_dev) ||
		    mi != minor(st.st_dev))
			continue;
		unescape_octal(fld[4]);
		size_t dl = strlen(fld[4]);
		if (strncmp(real, fld[4], dl) || (dl > 1 && real[dl] && real[dl] != '/'))
			continue;
		unescape_octal(src);
		unescape_octal(fld[3]);
		m->maj = ma;
		m->min = mi;
		snprintf(m->root, sizeof m->root, "%s", fld[3]);
		snprintf(m->dir, sizeof m->dir, "%s", fld[4]);
		snprintf(m->type, sizeof m->type, "%s", type);
		snprintf(m->src, sizeof m->src, "%s", src);
		found = true;
	}
	free(line);
	fclose(f);
	return found;
}

/* The udev property 'key' of the block device 'majmin' ("8:17"), if udev
 * recorded it (the last one listed). */
static bool udev_prop(const char *majmin, const char *key, char *out, size_t n)
{
	char p[64], line[256];
	snprintf(p, sizeof p, "/run/udev/data/b%s", majmin);
	FILE *f = fopen(p, "r");
	if (!f)
		return false;
	size_t kl = strlen(key);
	bool known = false;
	while (fgets(line, sizeof line, f))
		if (!strncmp(line, "E:", 2) && !strncmp(line + 2, key, kl) && line[2 + kl] == '=') {
			line[strcspn(line, "\n")] = 0;
			known = true;
			snprintf(out, n, "%s", line + 3 + kl);
		}
	fclose(f);
	return known;
}

/* What udev says the device holds (ID_FS_TYPE), if it knows. */
static bool udev_fstype(const minfo_t *m, char *out, size_t n)
{
	char mm[24];
	snprintf(mm, sizeof mm, "%u:%u", m->maj, m->min);
	return udev_prop(mm, "ID_FS_TYPE", out, n);
}

/* What the start of the device holds (FS_*); FS_UNKNOWN if it cannot be read. */
static int probe_fs(const char *dev)
{
	int fd = open(dev, O_RDONLY | O_CLOEXEC);
	if (fd < 0)
		return FS_UNKNOWN;
	uint8_t *b = xmalloc_aligned(4096);
	ssize_t r = pread(fd, b, 4096, 0);
	close(fd);
	int fs = r == 4096 ? vol_probe(b) : FS_UNKNOWN;
	free(b);
	return fs;
}

/* A FUSE driver's mount says only "fuseblk", for exfat-fuse as for ntfs-3g:
 * ask udev what the device holds (in t), or else look at it.  NULL if
 * neither tells. */
static const char *fuseblk_type(const minfo_t *m, char *t, size_t n)
{
	if (udev_fstype(m, t, n) && t[0])
		return t;
	int fs = probe_fs(m->src);
	return fs == FS_UNKNOWN ? NULL : fs == FS_EXFAT ? "exfat" : "vfat";
}

static bool fuseblk_is_fat(const minfo_t *m)
{
	char t[256];
	const char *x = fuseblk_type(m, t, sizeof t);
	return x && (!strcmp(x, "vfat") || !strcmp(x, "exfat"));
}

bool plat_device_of(const char *path, char *dev, size_t devsz)
{
	minfo_t m;
	if (!mount_of(path, &m) || strncmp(m.src, "/dev/", 5))
		return false;
	snprintf(dev, devsz, "%s", m.src);
	return true;
}

bool plat_volume_of(const char *path, char *dev, size_t devsz, char *mnt, size_t mntsz,
		    char *root, size_t rootsz)
{
	minfo_t m;
	if (!mount_of(path, &m) || strncmp(m.src, "/dev/", 5))
		return false;
	if (strcmp(m.type, "vfat") && strcmp(m.type, "exfat") && strcmp(m.type, "msdos") &&
	    (strcmp(m.type, "fuseblk") || !fuseblk_is_fat(&m)))
		return false;
	snprintf(dev, devsz, "%s", m.src);
	snprintf(mnt, mntsz, "%s", m.dir);
	snprintf(root, rootsz, "%s", m.root);
	return true;
}

bool plat_partition_of(const char *part, const char *disk)
{
	char rp[PATH_MAX], rd[PATH_MAX];
	return realpath(part, rp) && realpath(disk, rd) && partition_name_of(rp, rd);
}

bool plat_fstype_of(const char *path, char *out, size_t n)
{
	minfo_t m;
	if (mount_of(path, &m)) {
		char t[256]; /* "fuseblk" says nothing: ntfs-3g, exfat-fuse, ... */
		const char *type = m.type;
		if (!strcmp(m.type, "fuseblk") && !(type = fuseblk_type(&m, t, sizeof t)))
			return false; /* cannot tell */
		snprintf(out, n, "%s", type);
		return true;
	}
	/* a device number no mount has (btrfs subvolumes): ask the file system
	 * of the path itself; no mount point is stat()ed (see mount_of) */
	struct statfs sf;
	if (statfs(path, &sf) != 0 || (uint32_t)sf.f_type != BTRFS_SUPER_MAGIC)
		return false;
	snprintf(out, n, "btrfs");
	return true;
}

/* Simple uppercase mapping for the scripts people name files in most
 * often: Latin-1, Latin Extended-A, Greek and Cyrillic. */
static uint32_t fold_upper(uint32_t c)
{
	if (c >= 'a' && c <= 'z')
		return c - 32;
	if (c < 0x80)
		return c;
	if (c >= 0xE0 && c <= 0xFE && c != 0xF7)
		return c - 32;
	if (c == 0xFF)
		return 0x178;
	if (c >= 0x100 && c <= 0x17F) {
		if (c == 0x131)
			return 'I';
		if (c == 0x17F)
			return 'S';
		if ((c >= 0x139 && c <= 0x148) || (c >= 0x179 && c <= 0x17E))
			return (c & 1) ? c : c - 1;
		if (c == 0x130 || c == 0x138 || c == 0x149 || c == 0x178)
			return c;
		return c & ~1u;
	}
	if (c == 0x3C2)
		return 0x3A3;
	if (c >= 0x3B1 && c <= 0x3CB)
		return c - 32;
	if (c == 0x3AC)
		return 0x386;
	if (c >= 0x3AD && c <= 0x3AF)
		return c - 37;
	if (c == 0x3CC)
		return 0x38C;
	if (c == 0x3CD || c == 0x3CE)
		return c - 63;
	if (c >= 0x430 && c <= 0x44F)
		return c - 32;
	if (c >= 0x450 && c <= 0x45F)
		return c - 80;
	return c;
}

bool plat_names_equal(const char *a, size_t alen, const char *b)
{
	/* Case-insensitive like the file systems themselves; Linux hands out
	 * names precomposed, so no Unicode normalization is needed. */
	const unsigned char *p = (const unsigned char *)a, *pe = p + alen;
	const unsigned char *q = (const unsigned char *)b, *qe = q + strlen(b);
	while (p < pe && q < qe)
		if (fold_upper(utf8_decode(&p, pe)) != fold_upper(utf8_decode(&q, qe)))
			return false;
	return p == pe && q == qe;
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

/* The kernel's queue/rotational of the whole disk, for real disks only (sd*,
 * hd*): loop, device-mapper, md, nbd, virtio... pass on the flag of whatever
 * is below them, which may be an image file on an SSD.  1 is not trusted over
 * USB, where flash sticks and card readers usually report 1 too. */
int plat_media(const disk_t *d)
{
	struct stat st;
	char p[PATH_MAX + 32], sys[PATH_MAX], buf[8];
	if (!d->is_dev || fstat(d->fd, &st) < 0 || !S_ISBLK(st.st_mode))
		return MEDIA_UNKNOWN;
	snprintf(p, sizeof p, "/sys/dev/block/%u:%u", major(st.st_rdev), minor(st.st_rdev));
	if (!realpath(p, sys))
		return MEDIA_UNKNOWN;
	snprintf(p, sizeof p, "%s/partition", sys);
	if (access(p, F_OK) == 0)
		*strrchr(sys, '/') = 0; /* the disk holding the partition */
	const char *name = strrchr(sys, '/') + 1;
	if (!strncmp(name, "mmcblk", 6) || !strncmp(name, "nvme", 4))
		return MEDIA_SOLID; /* SD card / eMMC, NVMe */
	if (strncmp(name, "sd", 2) != 0 && strncmp(name, "hd", 2) != 0)
		return MEDIA_UNKNOWN;
	snprintf(p, sizeof p, "%s/queue/rotational", sys);
	if (!read_line(p, buf, sizeof buf))
		return MEDIA_UNKNOWN;
	if (buf[0] == '0')
		return MEDIA_SOLID;
	return buf[0] == '1' && !strstr(sys, "/usb") ? MEDIA_HDD : MEDIA_UNKNOWN;
}

/* EFI system partitions are FAT but never what the user means; udev
 * records the partition type GUID. */
static bool is_esp(const char *name)
{
	char p[PATH_MAX], dev[32], t[64];
	snprintf(p, sizeof p, "/sys/class/block/%s/dev", name);
	if (!read_line(p, dev, sizeof dev) || !udev_prop(dev, "ID_PART_ENTRY_TYPE", t, sizeof t))
		return false;
	return !strncasecmp(t, "c12a7328-f81f-11d2-ba4b-00a0c93ec93b", 36) || !strncmp(t, "0xef", 4);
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

static bool list_denied;

bool plat_list_denied(void)
{
	return list_denied;
}

int list_volumes(volinfo_t **out, bool all)
{
	volinfo_t *arr = NULL;
	int n = 0, cap = 0;
	*out = NULL;
	list_denied = false;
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
		memcpy(vi.dev, "/dev/", 5); /* length checked above */
		memcpy(vi.dev + 5, name, strlen(name) + 1);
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
		/* USB disks whose removable bit is 0 (as udisks, see gui/src-tauri/src/udisks.rs) */
		char sys[PATH_MAX];
		snprintf(p, sizeof p, "/sys/class/block/%s", name);
		if (!vi.removable && realpath(p, sys) && strstr(sys, "/usb"))
			vi.removable = true;
		vi.internal = !vi.removable;
		int fs = probe_fs(vi.dev);
		if (fs == FS_UNKNOWN && (all || vi.removable) && access(vi.dev, R_OK) != 0 &&
		    (errno == EACCES || errno == EPERM))
			list_denied = true;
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
