/* SPDX-License-Identifier: MIT
 *
 * macOS specifics: device names, unmount/remount through diskutil,
 * privilege escalation through Authorization Services and authopen(1),
 * disk ioctls and volume discovery through DiskArbitration.
 */
#include "xfdefrag.h"

#include <errno.h>
#include <fcntl.h>
#include <limits.h>
#include <stdlib.h>
#include <string.h>
#include <sys/disk.h>
#include <sys/ioctl.h>
#include <sys/mount.h>
#include <sys/param.h>
#include <sys/socket.h>
#include <sys/stat.h>
#include <sys/ucred.h>
#include <sys/uio.h>
#include <sys/wait.h>
#include <unistd.h>

#include <CoreFoundation/CoreFoundation.h>
#include <DiskArbitration/DiskArbitration.h>
#include <IOKit/IOBSD.h>
#include <IOKit/IOKitLib.h>
#include <IOKit/storage/IOMedia.h>
#include <Security/Authorization.h>
#include <Security/AuthorizationTags.h>

/* "disk4s1", "/dev/disk4s1", "/dev/rdisk4s1" -> "disk4s1" */
static bool bsd_name(const char *spec, char *bsd, size_t n)
{
	const char *p = spec;
	if (!strncmp(p, "/dev/", 5))
		p += 5;
	if (p[0] == 'r' && !strncmp(p + 1, "disk", 4))
		p++;
	if (strncmp(p, "disk", 4) != 0)
		return false;
	const char *q = p + 4;
	if (*q < '0' || *q > '9')
		return false;
	while (*q >= '0' && *q <= '9')
		q++;
	if (*q == 's') {
		q++;
		if (*q < '0' || *q > '9')
			return false;
		while (*q >= '0' && *q <= '9')
			q++;
	}
	if (*q)
		return false;
	snprintf(bsd, n, "%s", p);
	return true;
}

void plat_resolve(disk_t *d)
{
	char bsd[64];
	struct stat st;
	/* "disk4s1" without /dev/ is accepted unless such a file exists here */
	if (bsd_name(d->spec, bsd, sizeof bsd) &&
	    (!strncmp(d->spec, "/dev/", 5) || stat(d->spec, &st) != 0)) {
		snprintf(d->bsd, sizeof d->bsd, "%s", bsd);
		snprintf(d->path, sizeof d->path, "/dev/r%s", bsd); /* raw: uncached, fast */
		d->whole = strchr(bsd + 4, 's') == NULL;
	}
}

static bool same_file(CFTypeRef path, const struct stat *st)
{
	char p[PATH_MAX];
	struct stat s2;
	return path && CFGetTypeID(path) == CFStringGetTypeID() &&
	       CFStringGetFileSystemRepresentation((CFStringRef)path, p, sizeof p) &&
	       stat(p, &s2) == 0 && s2.st_dev == st->st_dev && s2.st_ino == st->st_ino;
}

/* 'hdiutil info' could not tell (it failed, or a Ctrl-C cut it short): -1
 * for a write, which disk_open refuses; a read goes ahead. */
static int image_unknown(bool writable)
{
	return writable ? -1 : 0;
}

/* An image file attached with hdiutil (Finder does it on a double-click):
 * is one of its volumes mounted?  Asks 'hdiutil info -plist'. */
static int image_mountpoint(const char *path, bool writable, char *mnt, size_t n)
{
	struct stat st;
	if (stat(path, &st) < 0)
		return 0;
	FILE *f = popen("/usr/bin/hdiutil info -plist 2>/dev/null", "r");
	if (!f)
		return image_unknown(writable);
	CFMutableDataRef data = CFDataCreateMutable(NULL, 0);
	uint8_t buf[4096];
	size_t k;
	while ((k = fread(buf, 1, sizeof buf, f)) > 0)
		CFDataAppendBytes(data, buf, (CFIndex)k);
	bool ok = !ferror(f);
	if (pclose(f) != 0)
		ok = false;
	CFPropertyListRef pl = ok ? CFPropertyListCreateWithData(NULL, data,
								 kCFPropertyListImmutable, NULL, NULL)
				  : NULL;
	CFRelease(data);
	if (!pl || CFGetTypeID(pl) != CFDictionaryGetTypeID()) {
		if (pl)
			CFRelease(pl);
		return image_unknown(writable);
	}
	int found = 0;
	CFTypeRef imgs = CFDictionaryGetValue((CFDictionaryRef)pl, CFSTR("images"));
	CFIndex ni = imgs && CFGetTypeID(imgs) == CFArrayGetTypeID()
			     ? CFArrayGetCount((CFArrayRef)imgs) : 0;
	for (CFIndex i = 0; i < ni && !found; i++) {
		CFTypeRef im = CFArrayGetValueAtIndex((CFArrayRef)imgs, i);
		if (CFGetTypeID(im) != CFDictionaryGetTypeID() ||
		    !same_file(CFDictionaryGetValue((CFDictionaryRef)im, CFSTR("image-path")), &st))
			continue;
		CFTypeRef ents = CFDictionaryGetValue((CFDictionaryRef)im, CFSTR("system-entities"));
		CFIndex ne = ents && CFGetTypeID(ents) == CFArrayGetTypeID()
				     ? CFArrayGetCount((CFArrayRef)ents) : 0;
		for (CFIndex e = 0; e < ne && !found; e++) {
			CFTypeRef en = CFArrayGetValueAtIndex((CFArrayRef)ents, e);
			CFTypeRef mp = CFGetTypeID(en) == CFDictionaryGetTypeID()
					       ? CFDictionaryGetValue((CFDictionaryRef)en, CFSTR("mount-point"))
					       : NULL;
			if (mp && CFGetTypeID(mp) == CFStringGetTypeID()) {
				if (mnt && n && !CFStringGetCString((CFStringRef)mp, mnt, (CFIndex)n,
								    kCFStringEncodingUTF8))
					snprintf(mnt, n, "?");
				found = 1;
			}
		}
	}
	CFRelease(pl);
	return found;
}

int plat_mountpoint(const disk_t *d, char *mnt, size_t n)
{
	if (mnt && n)
		mnt[0] = 0;
	if (!d->bsd[0])
		return d->is_dev ? 0 : image_mountpoint(d->path, d->writable, mnt, n);
	struct statfs *fs;
	int cnt = getmntinfo(&fs, MNT_NOWAIT);
	size_t bl = strlen(d->bsd);
	for (int i = 0; i < cnt; i++) {
		const char *from = fs[i].f_mntfromname;
		if (strncmp(from, "/dev/", 5) != 0)
			continue;
		from += 5;
		if (!strcmp(from, d->bsd) || (d->whole && !strncmp(from, d->bsd, bl) && from[bl] == 's')) {
			if (mnt)
				snprintf(mnt, n, "%s", fs[i].f_mntonname);
			return 1;
		}
	}
	return 0;
}

/* Remember which volumes of this disk are mounted, so that exactly those
 * (and not, say, a hidden EFI partition) are mounted again afterwards. */
static void note_mounted(disk_t *d)
{
	struct statfs *fs;
	int cnt = getmntinfo(&fs, MNT_NOWAIT);
	size_t bl = strlen(d->bsd);
	d->nwas_mounted = 0;
	for (int i = 0; i < cnt && d->nwas_mounted < 8; i++) {
		const char *from = fs[i].f_mntfromname;
		if (strncmp(from, "/dev/", 5) != 0)
			continue;
		from += 5;
		if (!strcmp(from, d->bsd) || (d->whole && !strncmp(from, d->bsd, bl) && from[bl] == 's'))
			snprintf(d->was_mounted[d->nwas_mounted++], sizeof d->was_mounted[0], "%s", from);
	}
}

static bool is_mounted_bsd(const char *bsd, char *mnt, size_t n)
{
	struct statfs *fs;
	int cnt = getmntinfo(&fs, MNT_NOWAIT);
	for (int i = 0; i < cnt; i++)
		if (!strncmp(fs[i].f_mntfromname, "/dev/", 5) && !strcmp(fs[i].f_mntfromname + 5, bsd)) {
			snprintf(mnt, n, "%s", fs[i].f_mntonname);
			return true;
		}
	return false;
}

int plat_unmount(disk_t *d)
{
	char dev[80];
	snprintf(dev, sizeof dev, "/dev/%s", d->bsd);
	note_mounted(d);
	msg("Unmounting %s (%s)...\n", dev, d->mountpoint);
	const char *argv[] = { "/usr/sbin/diskutil", d->whole ? "unmountDisk" : "unmount", dev,
			       NULL };
	if (run_cmd(argv, false) != 0 || plat_mountpoint(d, NULL, 0)) {
		errcode("unmount_failed");
		/* a terminal Ctrl-C also kills diskutil (same process group): then no advice */
		errmsg("could not unmount %s.%s\n", dev,
		       g_signalled ? "" : " Close any files or apps using it and try again.");
		/* mount again what did go ('unmountDisk' can fail halfway) */
		char mnt[1024];
		int k = 0;
		for (int i = 0; i < d->nwas_mounted; i++)
			if (!is_mounted_bsd(d->was_mounted[i], mnt, sizeof mnt)) {
				if (k != i)
					memcpy(d->was_mounted[k], d->was_mounted[i],
					       sizeof d->was_mounted[0]);
				k++;
			}
		d->nwas_mounted = k;
		d->we_unmounted = k > 0;
		return -1;
	}
	d->we_unmounted = true;
	return 0;
}

int plat_remount(disk_t *d)
{
	if (!d->we_unmounted)
		return 0;
	d->we_unmounted = false;
	int rc = 0;
	for (int k = 0; k < d->nwas_mounted; k++) {
		char dev[80], mnt[1024];
		snprintf(dev, sizeof dev, "/dev/%s", d->was_mounted[k]);
		bool whole = strchr(d->was_mounted[k] + 4, 's') == NULL;
		const char *argv[] = { "/usr/sbin/diskutil", whole ? "mountDisk" : "mount", dev, NULL };
		bool ok = false;
		/* diskutil can report success before the volume appears */
		for (int attempt = 0; attempt < 5 && !ok; attempt++) {
			if (run_cmd(argv, true) == 0)
				for (int i = 0; i < 10 && !ok; i++) {
					ok = is_mounted_bsd(d->was_mounted[k], mnt, sizeof mnt);
					if (!ok)
						usleep(200000);
				}
			if (!ok)
				sleep(1);
		}
		if (ok) {
			msg("Remounted %s at %s.\n", dev, mnt);
		} else {
			errcode("remount_failed");
			warnmsg("could not remount %s; eject and reconnect the drive\n", dev);
			rc = -1;
		}
	}
	return rc;
}

/* The right to open the device, granted by plat_authorize: authopen is
 * handed it (-extauth) and so asks nothing itself. */
static AuthorizationRef g_auth;
static bool g_auth_rw; /* g_auth holds the readwrite right too */

void plat_set_kept_env(const char *name_value)
{
	(void)name_value; /* only the Linux run as root needs it */
}

int plat_run_as_root(const char *what)
{
	(void)what; /* Linux only: here the right to open is asked for instead */
	return 0;
}

bool plat_list_denied(void)
{
	return false; /* DiskArbitration lists without opening the devices */
}

/* The system's administrator window, with this program's name, once,
 * before the device is unmounted: a refusal then changes nothing.  When no
 * window can be shown (ssh), authopen is left to try as before. */
int plat_authorize(const disk_t *d, int mode)
{
	bool rw = mode == DISK_RW || g_ask_rw;
	if (geteuid() == 0 || !d->is_dev || g_fd >= 0 || (g_auth && (g_auth_rw || !rw)))
		return 0;
	if (access(d->path, rw ? R_OK | W_OK : R_OK) == 0)
		return 0;
	/* readonly and readwrite are separate rights (authopen(1)) */
	char ro_right[PATH_MAX + 32], rw_right[PATH_MAX + 32], prompt[PATH_MAX + 96];
	snprintf(ro_right, sizeof ro_right, "sys.openfile.readonly.%s", d->path);
	snprintf(rw_right, sizeof rw_right, "sys.openfile.readwrite.%s", d->path);
	snprintf(prompt, sizeof prompt, "XFDefrag needs to open %s to %s it.", d->spec,
		 rw ? "defragment" : "read");
	AuthorizationItem items[2] = { { ro_right, 0, NULL, 0 }, { rw_right, 0, NULL, 0 } };
	AuthorizationRights rights = { rw ? 2 : 1, items };
	AuthorizationItem pitem = { kAuthorizationEnvironmentPrompt, strlen(prompt), prompt, 0 };
	AuthorizationEnvironment env = { 1, &pitem };
	AuthorizationRef a = g_auth; /* read only so far: extend it */
	if (!a && AuthorizationCreate(NULL, kAuthorizationEmptyEnvironment,
				      kAuthorizationFlagDefaults, &a) != errAuthorizationSuccess)
		return 0;
	msg("Requesting access to %s (you may be asked for an administrator password)...\n",
	    d->path);
	OSStatus st = AuthorizationCopyRights(
		a, &rights, &env,
		kAuthorizationFlagInteractionAllowed | kAuthorizationFlagExtendRights, NULL);
	if (st == errAuthorizationSuccess) {
		g_auth = a;
		g_auth_rw = rw;
		return 0;
	}
	if (a != g_auth)
		AuthorizationFree(a, kAuthorizationFlagDefaults);
	if (st != errAuthorizationCanceled && st != errAuthorizationDenied)
		return 0;
	errcode("permission");
	errmsg("not allowed to open %s (the password request was cancelled or refused)\n",
	       d->path);
	return -1;
}

/* Ask authopen(1) to open the device for us and hand back the descriptor
 * over a socket.  With the right from plat_authorize it gets that through
 * its stdin (-extauth); without, it shows its own administrator window. */
static int authopen_fd(const char *path, int flags)
{
	AuthorizationExternalForm ext;
	bool extauth = g_auth && AuthorizationMakeExternalForm(g_auth, &ext) ==
					 errAuthorizationSuccess;
	int sv[2], in[2] = { -1, -1 };
	if (socketpair(AF_UNIX, SOCK_STREAM, 0, sv) < 0)
		return -1;
	if (extauth && pipe(in) < 0) {
		close(sv[0]);
		close(sv[1]);
		return -1;
	}
	char fl[16];
	snprintf(fl, sizeof fl, "%d", flags);
	pid_t pid = fork();
	if (pid < 0) {
		close(sv[0]);
		close(sv[1]);
		if (extauth) {
			close(in[0]);
			close(in[1]);
		}
		return -1;
	}
	if (pid == 0) {
		close(sv[0]);
		dup2(sv[1], STDOUT_FILENO);
		close(sv[1]);
		if (extauth) {
			close(in[1]);
			dup2(in[0], STDIN_FILENO);
			close(in[0]);
			execl("/usr/libexec/authopen", "authopen", "-stdoutpipe", "-extauth", "-o",
			      fl, path, (char *)NULL);
		} else {
			execl("/usr/libexec/authopen", "authopen", "-stdoutpipe", "-o", fl, path,
			      (char *)NULL);
		}
		_exit(127);
	}
	close(sv[1]);
	if (extauth) {
		close(in[0]);
		/* 32 bytes: far below a pipe's buffer, so this never blocks */
		ssize_t w;
		do {
			w = write(in[1], &ext, sizeof ext);
		} while (w < 0 && errno == EINTR);
		close(in[1]);
	}
	int fd = -1;
	char data[64];
	struct iovec iov = { data, sizeof data };
	union {
		struct cmsghdr h;
		char buf[CMSG_SPACE(sizeof(int))];
	} u;
	struct msghdr m;
	memset(&m, 0, sizeof m);
	m.msg_iov = &iov;
	m.msg_iovlen = 1;
	m.msg_control = u.buf;
	m.msg_controllen = sizeof u.buf;
	ssize_t r;
	do {
		r = recvmsg(sv[0], &m, 0);
	} while (r < 0 && errno == EINTR);
	if (r > 0) {
		struct cmsghdr *c = CMSG_FIRSTHDR(&m);
		if (c && c->cmsg_level == SOL_SOCKET && c->cmsg_type == SCM_RIGHTS) {
			memcpy(&fd, CMSG_DATA(c), sizeof fd);
			fcntl(fd, F_SETFD, FD_CLOEXEC); /* like every other device fd */
		}
	}
	close(sv[0]);
	int st;
	while (waitpid(pid, &st, 0) < 0 && errno == EINTR)
		;
	if (fd < 0)
		errno = EACCES;
	return fd;
}

int plat_open(disk_t *d, int mode)
{
	int flags = (mode == DISK_RW ? O_RDWR : O_RDONLY) | O_CLOEXEC;
	int fd = open(d->path, flags);
	if (fd < 0 && (errno == EACCES || errno == EPERM) && d->is_dev) {
		if (!g_auth) /* else plat_authorize said it */
			msg("Requesting access to %s (you may be asked for an administrator "
			    "password)...\n", d->path);
		fd = authopen_fd(d->path, mode == DISK_RW ? O_RDWR : O_RDONLY);
	}
	if (fd >= 0 && !d->is_dev)
		(void)fcntl(fd, F_NOCACHE, 1); /* read-back verification reads the file */
	return fd;
}

const char *plat_access_hint(void)
{
	return "Try again and allow access, or run with sudo.";
}

void plat_geometry(disk_t *d)
{
	uint32_t bs = 0;
	uint64_t cnt = 0;
	if (ioctl(d->fd, DKIOCGETBLOCKSIZE, &bs) == 0 && bs)
		d->blksz = bs;
	if (ioctl(d->fd, DKIOCGETBLOCKCOUNT, &cnt) == 0)
		d->size = cnt * d->blksz;
}

int plat_sync(disk_t *d)
{
	if (!d->is_dev)
		return plat_fsync_file(d->fd);
	if (fsync(d->fd) < 0 && errno != ENOTSUP && errno != EINVAL && errno != ENOTTY)
		return -1;
	dk_synchronize_t s;
	memset(&s, 0, sizeof s);
	if (ioctl(d->fd, DKIOCSYNCHRONIZE, &s) < 0 && errno != ENOTTY && errno != ENOTSUP &&
	    errno != EINVAL)
		return -1;
	return 0;
}

void plat_drop_cache(disk_t *d, uint64_t off, uint64_t len)
{
	/* raw devices are not cached; image files are opened with F_NOCACHE
	 * (whether that also drops pages cached before the open is not
	 * verified) */
	(void)d;
	(void)off;
	(void)len;
}

int plat_fsync_file(int fd)
{
	if (fcntl(fd, F_FULLFSYNC) == 0)
		return 0;
	return fsync(fd);
}

/* Where earlier versions kept the journal: only read, to recover a run
 * interrupted before an update (the journal now lives in ~/.xfdefrag). */
void plat_old_state_dir(char *out, size_t n)
{
	const char *home = getenv("HOME");
	if (home && *home)
		snprintf(out, n, "%s/Library/Application Support/xfdefrag", home);
	else
		snprintf(out, n, "/var/db/xfdefrag");
}

bool plat_device_of(const char *path, char *dev, size_t devsz)
{
	struct statfs sf;
	if (statfs(path, &sf) != 0 || strncmp(sf.f_mntfromname, "/dev/disk", 9) != 0)
		return false;
	snprintf(dev, devsz, "%s", sf.f_mntfromname);
	return true;
}

bool plat_volume_of(const char *path, char *dev, size_t devsz, char *mnt, size_t mntsz,
		    char *root, size_t rootsz)
{
	struct statfs sf;
	if (statfs(path, &sf) != 0)
		return false;
	if (strcmp(sf.f_fstypename, "exfat") && strcmp(sf.f_fstypename, "msdos"))
		return false;
	if (strncmp(sf.f_mntfromname, "/dev/disk", 9) != 0)
		return false;
	snprintf(dev, devsz, "%s", sf.f_mntfromname);
	snprintf(mnt, mntsz, "%s", sf.f_mntonname);
	snprintf(root, rootsz, "/");
	return true;
}

bool plat_partition_of(const char *part, const char *disk)
{
	char p[64], w[64];
	if (!bsd_name(part, p, sizeof p) || !bsd_name(disk, w, sizeof w) || strchr(w + 4, 's'))
		return false;
	size_t wl = strlen(w);
	return !strncmp(p, w, wl) && p[wl] == 's'; /* disk4s1 of disk4 */
}

bool plat_fstype_of(const char *path, char *out, size_t n)
{
	struct statfs sf;
	if (statfs(path, &sf) != 0)
		return false;
	snprintf(out, n, "%s", sf.f_fstypename);
	return true;
}

bool plat_names_equal(const char *a, size_t alen, const char *b)
{
	CFStringRef x = CFStringCreateWithBytes(kCFAllocatorDefault, (const UInt8 *)a,
						(CFIndex)alen, kCFStringEncodingUTF8, false);
	CFStringRef y = CFStringCreateWithCString(kCFAllocatorDefault, b, kCFStringEncodingUTF8);
	bool eq = x && y &&
		  CFStringCompare(x, y, kCFCompareCaseInsensitive | kCFCompareNonliteral) ==
			  kCFCompareEqualTo;
	if (x)
		CFRelease(x);
	if (y)
		CFRelease(y);
	return eq;
}

const char *plat_list_hint(void)
{
	return NULL; /* DiskArbitration sees every disk */
}

bool plat_utf8_default(void)
{
	return true; /* Terminal.app and iTerm2 default to UTF-8 */
}

/* ------------------------------------------------------------------ */
/* Volume discovery                                                   */
/* ------------------------------------------------------------------ */

static void cfstr(CFTypeRef s, char *out, size_t n)
{
	out[0] = 0;
	if (s && CFGetTypeID(s) == CFStringGetTypeID())
		CFStringGetCString((CFStringRef)s, out, (CFIndex)n, kCFStringEncodingUTF8);
}

static bool cfbool(CFTypeRef b)
{
	return b && CFGetTypeID(b) == CFBooleanGetTypeID() && CFBooleanGetValue((CFBooleanRef)b);
}

/* A string from the first dictionary 'dict' found on the device or above it,
 * e.g. "Device Characteristics" / "Medium Type" (IOStorageDeviceCharacteristics.h). */
static void characteristic(io_object_t media, CFStringRef dict, CFStringRef key, char *out,
			   size_t n)
{
	CFTypeRef c = IORegistryEntrySearchCFProperty(media, kIOServicePlane, dict, kCFAllocatorDefault,
						      kIORegistryIterateRecursively |
							      kIORegistryIterateParents);
	out[0] = 0;
	if (c && CFGetTypeID(c) == CFDictionaryGetTypeID())
		cfstr(CFDictionaryGetValue((CFDictionaryRef)c, key), out, n);
	if (c)
		CFRelease(c);
}

/* The drive's "Medium Type" (Solid State / Rotational), and its interconnect:
 * an SD slot is flash, a "Virtual Interface" or a "File" is a disk image. */
int plat_media(const disk_t *d)
{
	if (!d->is_dev || !d->bsd[0])
		return MEDIA_UNKNOWN;
	io_object_t media = IOServiceGetMatchingService(MACH_PORT_NULL,
							IOBSDNameMatching(MACH_PORT_NULL, 0, d->bsd));
	if (!media)
		return MEDIA_UNKNOWN;
	char link[64], where[64], type[64];
	characteristic(media, CFSTR("Protocol Characteristics"), CFSTR("Physical Interconnect"), link,
		       sizeof link);
	characteristic(media, CFSTR("Protocol Characteristics"),
		       CFSTR("Physical Interconnect Location"), where, sizeof where);
	characteristic(media, CFSTR("Device Characteristics"), CFSTR("Medium Type"), type,
		       sizeof type);
	IOObjectRelease(media);
	if (!strcmp(link, "Virtual Interface") || !strcmp(where, "File"))
		return MEDIA_UNKNOWN;
	if (!strcmp(link, "Secure Digital") || !strcmp(type, "Solid State"))
		return MEDIA_SOLID;
	return !strcmp(type, "Rotational") ? MEDIA_HDD : MEDIA_UNKNOWN;
}

int list_volumes(volinfo_t **out, bool all)
{
	volinfo_t *arr = NULL;
	int n = 0, cap = 0;
	*out = NULL;
	DASessionRef s = DASessionCreate(kCFAllocatorDefault);
	io_iterator_t it;
	if (!s)
		return 0;
	if (IOServiceGetMatchingServices(MACH_PORT_NULL, IOServiceMatching(kIOMediaClass), &it) !=
	    KERN_SUCCESS) {
		CFRelease(s);
		return 0;
	}
	io_object_t o;
	while ((o = IOIteratorNext(it))) {
		CFTypeRef bsd = IORegistryEntryCreateCFProperty(o, CFSTR(kIOBSDNameKey),
								kCFAllocatorDefault, 0);
		char name[64];
		cfstr(bsd, name, sizeof name);
		DADiskRef dk = name[0] ? DADiskCreateFromBSDName(kCFAllocatorDefault, s, name) : NULL;
		CFDictionaryRef d = dk ? DADiskCopyDescription(dk) : NULL;
		char kind[32] = "";
		if (d)
			cfstr(CFDictionaryGetValue(d, kDADiskDescriptionVolumeKindKey), kind,
			      sizeof kind);
		char content[64] = "";
		if (d)
			cfstr(CFDictionaryGetValue(d, kDADiskDescriptionMediaContentKey), content,
			      sizeof content);
		bool esp = !strcmp(content, "C12A7328-F81F-11D2-BA4B-00A0C93EC93B") ||
			   !strcmp(content, "EFI");
		if (!esp && (!strcmp(kind, "exfat") || !strcmp(kind, "msdos"))) {
			volinfo_t vi;
			memset(&vi, 0, sizeof vi);
			snprintf(vi.dev, sizeof vi.dev, "/dev/%s", name);
			snprintf(vi.fstype, sizeof vi.fstype, "%s",
				 !strcmp(kind, "exfat") ? "exFAT" : "FAT");
			cfstr(CFDictionaryGetValue(d, kDADiskDescriptionVolumeNameKey), vi.label,
			      sizeof vi.label);
			CFTypeRef sz = CFDictionaryGetValue(d, kDADiskDescriptionMediaSizeKey);
			if (sz && CFGetTypeID(sz) == CFNumberGetTypeID()) {
				long long x = 0;
				CFNumberGetValue((CFNumberRef)sz, kCFNumberLongLongType, &x);
				vi.size = (uint64_t)x;
			}
			CFTypeRef url = CFDictionaryGetValue(d, kDADiskDescriptionVolumePathKey);
			if (url && CFGetTypeID(url) == CFURLGetTypeID())
				CFURLGetFileSystemRepresentation((CFURLRef)url, true, (UInt8 *)vi.mount,
								 sizeof vi.mount);
			vi.internal = cfbool(CFDictionaryGetValue(d, kDADiskDescriptionDeviceInternalKey));
			vi.removable = !vi.internal ||
				       cfbool(CFDictionaryGetValue(d, kDADiskDescriptionMediaRemovableKey)) ||
				       cfbool(CFDictionaryGetValue(d, kDADiskDescriptionMediaEjectableKey));
			if (all || vi.removable) {
				if (n == cap) {
					cap = cap ? cap * 2 : 16;
					arr = xrealloc(arr, (size_t)cap * sizeof *arr);
				}
				arr[n++] = vi;
			}
		}
		if (d)
			CFRelease(d);
		if (dk)
			CFRelease(dk);
		if (bsd)
			CFRelease(bsd);
		IOObjectRelease(o);
	}
	IOObjectRelease(it);
	CFRelease(s);
	*out = arr;
	return n;
}
