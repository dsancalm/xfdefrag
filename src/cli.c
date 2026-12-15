/* SPDX-License-Identifier: MIT
 *
 * Command-line parsing, usage help and path-to-volume resolution.
 */
#include "xfdefrag.h"

#include <errno.h>
#include <getopt.h>
#include <limits.h>
#include <stdlib.h>
#include <string.h>
#include <sys/stat.h>
#include <unistd.h>

void cli_usage(FILE *f)
{
	fprintf(f,
"xfdefrag %s - defragment FAT and exFAT drives, partitions and images\n"
"\n"
"Usage:\n"
"  xfdefrag                           interactive: pick a drive and defragment\n"
"  xfdefrag list                      list FAT/exFAT volumes\n"
"  xfdefrag check   DEVICE [-f PATH]  report fragmentation (read-only)\n"
"  xfdefrag map     DEVICE            show a map of the volume\n"
"  xfdefrag defrag  DEVICE [-f PATH]  defragment (everything, or only PATH)\n"
"  xfdefrag copy    FILE DEST         copy a file onto the volume in one piece\n"
"  xfdefrag recover DEVICE            repair after an interrupted run\n"
"  xfdefrag FILE... or DEVICE         the same as 'xfdefrag defrag ...'\n"
"\n"
"DEVICE is a partition (macOS: /dev/disk4s1 or disk4s1, Linux: /dev/sdb1,\n"
"/dev/mmcblk0p1), a whole disk with one FAT/exFAT partition, or an image file.\n"
"Use 'diskutil list' (macOS) or 'lsblk' (Linux) to find it.\n"
"\n"
"Files and folders can also be given as they appear on the mounted drive;\n"
"the drive is then found automatically (you can drag them in from Finder):\n"
"  xfdefrag defrag /Volumes/MYDRIVE/disk.img\n"
"  xfdefrag defrag -f /Volumes/MYDRIVE/a.img -f /Volumes/MYDRIVE/b.img\n"
"  xfdefrag copy image.iso /Volumes/MYDRIVE/   (DEST may also be DEVICE:/PATH)\n"
"Paths inside the volume work too:\n"
"  xfdefrag defrag disk4s1 -f \"/Disk Images/a.img\"\n"
"\n"
"Options:\n"
"  -f, --file PATH     only this file or folder (repeatable)\n"
"  -n, --dry-run       show what would be done; change nothing\n"
"  -y, --yes           do not ask for confirmation\n"
"  -c, --consolidate   also pack files together so free space is in one piece\n"
"  -v, --verbose       more detail (-vv for even more)\n"
"  -q, --quiet         only errors\n"
"      --map           with check: also draw the cluster map\n"
"      --no-map        no live map while defragmenting\n"
"      --keep-chains   exFAT: don't set the contiguous flag (NoFatChain)\n"
"      --no-verify     don't read copied data back to verify it\n"
"      --no-remount    leave the volume unmounted afterwards\n"
"      --partition N   use partition N of a partitioned disk or image\n"
"      --force         work on a volume marked dirty (it stays dirty: repair it!)\n"
"      --overwrite     copy: replace an existing file\n"
"      --journal-dir D where to keep the crash-recovery journal (~/.xfdefrag)\n"
"      --json          output for programs: JSON Lines on stdout (docs/json.md);\n"
"                      the line \"stop\" on stdin stops like Ctrl-C\n"
"      --fd N          use open file descriptor N for DEVICE instead of opening it\n"
"  -h, --help, -V, --version\n"
"\n"
"Make a backup first. xfdefrag never leaves a file half-moved, but drives fail.\n",
		XFDEFRAG_VERSION);
}

static char *opt_own(opts_t *o, const char *s)
{
	if (o->nowned == o->capowned) {
		o->capowned = o->capowned ? o->capowned * 2 : 16;
		o->owned = xrealloc(o->owned, (size_t)o->capowned * sizeof *o->owned);
	}
	char *dup = xstrdup(s);
	o->owned[o->nowned++] = dup;
	return dup;
}

static void opt_add_file(opts_t *o, const char *s)
{
	if (o->nfiles + 1 >= o->capfiles) {
		o->capfiles = o->capfiles ? o->capfiles * 2 : 16;
		o->files = xrealloc(o->files, (size_t)o->capfiles * sizeof *o->files);
	}
	o->files[o->nfiles++] = s;
	o->files[o->nfiles] = NULL;
}

void cli_free_opts(opts_t *o)
{
	for (int i = 0; i < o->nowned; i++)
		free(o->owned[i]);
	free(o->owned);
	free(o->files);
	memset(o, 0, sizeof *o);
}

/* "/Volumes/MYDRIVE/a/b.img" (or a relative path) on a mounted FAT/exFAT
 * volume -> its device node and "/a/b.img".  With may_not_exist the last
 * component need not exist yet (copy destinations). */
static bool on_mounted_volume(const char *path, bool may_not_exist, char *dev, size_t devsz,
			      char *rel, size_t relsz)
{
	char real[PATH_MAX], mnt[PATH_MAX];
	if (!strncmp(path, "/dev/", 5))
		return false;
	if (!realpath(path, real)) {
		if (!may_not_exist || errno != ENOENT)
			return false;
		char parent[PATH_MAX];
		snprintf(parent, sizeof parent, "%s", path);
		char *slash = strrchr(parent, '/');
		const char *name = slash ? slash + 1 : path;
		if (slash == parent)
			snprintf(parent, sizeof parent, "/");
		else if (slash)
			*slash = 0;
		else
			snprintf(parent, sizeof parent, ".");
		char rp[PATH_MAX];
		if (!*name || !realpath(parent, rp) || strlen(rp) + 1 + strlen(name) >= sizeof real)
			return false;
		memcpy(real, rp, strlen(rp));
		real[strlen(rp)] = '/';
		memcpy(real + strlen(rp) + 1, name, strlen(name) + 1);
	}
	char probe[PATH_MAX];
	snprintf(probe, sizeof probe, "%s", real);
	struct stat st;
	while (stat(probe, &st) != 0) { /* nearest existing ancestor */
		char *slash = strrchr(probe, '/');
		if (!slash || slash == probe)
			return false;
		*slash = 0;
	}
	if (!plat_volume_of(probe, dev, devsz, mnt, sizeof mnt))
		return false;
	size_t ml = strlen(mnt);
	if (strncmp(real, mnt, ml) != 0 || (real[ml] && real[ml] != '/'))
		return false;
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
	errcode("not_fat");
	if (S_ISREG(st.st_mode))
		errmsg("%s is not a FAT/exFAT disk image, and the drive it is on is formatted "
		       "\"%s\".\n       xfdefrag works only on FAT and exFAT drives.\n", path, fst);
	else
		errmsg("%s is on a drive formatted \"%s\"; xfdefrag works only on FAT and exFAT "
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

/* "/dev/rdisk4s1", "/dev/disk4s1" and "disk4s1" name the same device */
static bool same_device(const char *a, const char *b)
{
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

/* "-f -n FILE" is accepted and means "-n -f FILE".  Rather than undoing
 * getopt's work halfway (stepping optind back relies on internals that
 * differ between glibc and the BSD getopt of macOS), reorder the arguments
 * first: options that sit between -f and its PATH are moved before -f,
 * together with the argument of an option that takes one. */
static void reorder_file_args(int argc, char **argv)
{
	for (int i = 1; i < argc - 1; i++) {
		if (!strcmp(argv[i], "--"))
			return;
		if (strcmp(argv[i], "-f") && strcmp(argv[i], "--file"))
			continue;
		int k = i + 1; /* first token after -f */
		while (k < argc && argv[k][0] == '-' && argv[k][1] && strcmp(argv[k], "--") &&
		       access(argv[k], F_OK) != 0) {
			bool takes_arg = !strcmp(argv[k], "--partition") ||
					 !strcmp(argv[k], "--journal-dir") || !strcmp(argv[k], "--fd") ||
					 !strcmp(argv[k], "-f") || !strcmp(argv[k], "--file");
			k += takes_arg && k + 1 < argc ? 2 : 1;
		}
		if (k == i + 1 || k > argc)
			continue;
		/* rotate argv[i .. k-1] so that the -f goes last */
		char *f = argv[i];
		memmove(&argv[i], &argv[i + 1], (size_t)(k - i - 1) * sizeof *argv);
		argv[k - 1] = f;
		i = k - 1;
	}
}

int cli_parse(int argc, char **argv, opts_t *o)
{
	memset(o, 0, sizeof *o);

	enum { O_MAP = 1000, O_NOMAP, O_KEEP, O_NOVERIFY, O_NOREMOUNT, O_PART, O_FORCE, O_JDIR,
	       O_ALL, O_OVERWRITE, O_JSON, O_FD };
	static const struct option lo[] = {
		{ "file", required_argument, 0, 'f' },
		{ "dry-run", no_argument, 0, 'n' },
		{ "yes", no_argument, 0, 'y' },
		{ "consolidate", no_argument, 0, 'c' },
		{ "verbose", no_argument, 0, 'v' },
		{ "quiet", no_argument, 0, 'q' },
		{ "help", no_argument, 0, 'h' },
		{ "version", no_argument, 0, 'V' },
		{ "map", no_argument, 0, O_MAP },
		{ "no-map", no_argument, 0, O_NOMAP },
		{ "keep-chains", no_argument, 0, O_KEEP },
		{ "no-verify", no_argument, 0, O_NOVERIFY },
		{ "no-remount", no_argument, 0, O_NOREMOUNT },
		{ "partition", required_argument, 0, O_PART },
		{ "force", no_argument, 0, O_FORCE },
		{ "journal-dir", required_argument, 0, O_JDIR },
		{ "all", no_argument, 0, O_ALL },
		{ "overwrite", no_argument, 0, O_OVERWRITE },
		{ "json", no_argument, 0, O_JSON },
		{ "fd", required_argument, 0, O_FD },
		{ 0, 0, 0, 0 },
	};
	reorder_file_args(argc, argv);
	/* allow options before and after the command and arguments */
	const char **pos = NULL;
	int npos = 0, cappos = 0;
	int rc = 0;
	/* -h, -V and errors end the parsing, the first one met wins; they are
	 * dealt with after the loop, once --json is known */
	enum { GO, HELP, VERSION, BAD_OPT, BAD_FD, BAD_PART } first = GO;
	for (;;) {
		int c = getopt_long(argc, argv, "-f:nycvqhV", lo, NULL);
		if (c == -1)
			break;
		switch (c) {
		case 1:
			if (npos == cappos) {
				cappos = cappos ? cappos * 2 : 16;
				pos = xrealloc(pos, (size_t)cappos * sizeof *pos);
			}
			pos[npos++] = optarg;
			break;
		case 'f':
			opt_add_file(o, optarg);
			break;
		case 'n': o->dry_run = true; break;
		case 'y': o->yes = true; break;
		case 'c': o->consolidate = true; break;
		case 'v': g_verbose++; break;
		case 'q': g_quiet = true; break;
		case 'h': first = first == GO ? HELP : first; break;
		case 'V': first = first == GO ? VERSION : first; break;
		case O_MAP: o->map = true; break;
		case O_NOMAP: o->no_map = true; break;
		case O_KEEP: o->keep_chains = true; break;
		case O_NOVERIFY: o->no_verify = true; break;
		case O_NOREMOUNT: o->no_remount = true; break;
		case O_PART: {
			char *end;
			errno = 0;
			long part = strtol(optarg, &end, 10);
			if (errno || end == optarg || *end || part < 1 || part > INT_MAX)
				first = first == GO ? BAD_PART : first;
			else
				o->partition = (int)part;
			break;
		}
		case O_FORCE: o->force = true; break;
		case O_JDIR: o->jdir = optarg; break;
		case O_ALL: o->all = true; break;
		case O_OVERWRITE: o->overwrite = true; break;
		case O_JSON: g_json = true; break;
		case O_FD: {
			char *end;
			errno = 0;
			long fd = strtol(optarg, &end, 10);
			if (errno || end == optarg || *end || fd < 0 || fd > INT_MAX)
				first = first == GO ? BAD_FD : first;
			else
				g_fd = (int)fd;
			break;
		}
		default: first = first == GO ? BAD_OPT : first; break;
		}
	}
	if (g_json)
		json_start(); /* as early as possible: "stop" may come at any time */
	if (first == BAD_OPT) {
		if (g_json) {
			errcode("usage");
			errmsg("invalid option (try --help)\n");
		} else {
			cli_usage(stderr);
		}
		rc = -1;
		goto out;
	}
	if (first == BAD_FD || first == BAD_PART) {
		errcode("usage");
		if (first == BAD_FD)
			errmsg("--fd needs a file descriptor number\n");
		else
			errmsg("--partition needs a positive partition number\n");
		rc = -1;
		goto out;
	}
	if (first == HELP) {
		cli_usage(g_json ? stderr : stdout);
		rc = 1;
		goto out;
	}
	if (first == VERSION) {
		if (g_json) {
			json_begin("version");
			json_str("version", XFDEFRAG_VERSION);
			json_end();
		} else {
			printf("xfdefrag %s\n", XFDEFRAG_VERSION);
		}
		rc = 1;
		goto out;
	}
	if (npos == 0 && !o->nfiles) {
		if (g_json) {
			errcode("usage");
			errmsg("--json needs a command (try --help)\n");
			rc = -1;
		}
		/* NULL o->cmd signals interactive mode */
		goto out;
	}

	/* The command word is optional: "xfdefrag FILE" or "xfdefrag disk4s1"
	 * means defrag (which shows the plan and asks before changing anything). */
	static const char *cmds[] = { "list", "check", "analyze", "status", "map", "defrag",
				      "run", "copy", "recover", NULL };
	int argi = 0;
	o->cmd = "defrag";
	for (int i = 0; npos && cmds[i]; i++)
		if (!strcmp(pos[0], cmds[i])) {
			o->cmd = pos[0];
			argi = 1;
		}
	const char **args = pos + argi;
	int nargs = npos - argi;
	/* --json reads "stop" from stdin, so it cannot ask for confirmation */
	if (g_json && !o->yes && !o->dry_run &&
	    (!strcmp(o->cmd, "defrag") || !strcmp(o->cmd, "run") || !strcmp(o->cmd, "copy"))) {
		errcode("usage");
		errmsg("--json needs --yes (or --dry-run) to change the volume\n");
		rc = -1;
		goto out;
	}

	if (!strcmp(o->cmd, "list"))
		goto out;

	if (!strcmp(o->cmd, "copy")) {
		if (nargs != 2) {
			errcode("usage");
			errmsg("usage: xfdefrag copy FILE DEVICE:/PATH   or   xfdefrag copy FILE "
			       "/Volumes/MYDRIVE/PATH\n");
			rc = -1;
			goto out;
		}
		char dev[1024], rel[PATH_MAX];
		const char *colon = strstr(args[1], ":/");
		if (on_mounted_volume(args[1], true, dev, sizeof dev, rel, sizeof rel)) {
			/* a folder on the volume: keep the source file's name */
			char hp[PATH_MAX];
			struct stat st;
			if (realpath(args[1], hp) && stat(hp, &st) == 0 && S_ISDIR(st.st_mode)) {
				const char *base = strrchr(args[0], '/');
				size_t l = strlen(rel);
				snprintf(rel + l, sizeof rel - l, "%s%s", l > 1 ? "/" : "",
					 base ? base + 1 : args[0]);
			}
			o->dst = opt_own(o, rel);
		} else if (colon) {
			snprintf(dev, sizeof dev, "%.*s", (int)(colon - args[1]), args[1]);
			o->dst = colon + 1;
		} else {
			not_fat_hint(args[1]);
			errcode("usage");
			errmsg("destination must be a path on a mounted FAT/exFAT drive "
			       "(/Volumes/MYDRIVE/...)\n       or look like DEVICE:/path/on/volume\n");
			rc = -1;
			goto out;
		}
		o->dev = opt_own(o, dev);
		o->src = args[0];
		goto out;
	}

	/* Arguments: one DEVICE (or image), and/or files and folders on a
	 * mounted drive, given as they appear on this computer (e.g. dragged in
	 * from Finder).  -f also takes paths within the volume. */
	char dev[1024] = "";
	int nuser = o->nfiles;
	char tdev[1024], rel[PATH_MAX];
	for (int i = 0; i < nargs; i++) {
		if (on_mounted_volume(args[i], false, tdev, sizeof tdev, rel, sizeof rel)) {
			if (dev[0] && !same_device(dev, tdev)) {
				errcode("usage");
				errmsg("%s is not on %s\n", args[i], dev);
				rc = -1;
				goto out;
			}
			snprintf(dev, sizeof dev, "%s", tdev);
			if (strcmp(rel, "/"))
				opt_add_file(o, opt_own(o, rel));
			continue;
		}
		if (!device_like(args[i])) {
			/* not a path on this computer: a path inside the volume */
			opt_add_file(o, args[i]);
			continue;
		}
		if (not_fat_hint(args[i])) {
			rc = -1;
			goto out;
		}
		if (dev[0]) {
			errcode("usage");
			errmsg("more than one device given (%s, %s)\n", dev, args[i]);
			rc = -1;
			goto out;
		}
		snprintf(dev, sizeof dev, "%s", args[i]);
	}
	for (int i = 0; i < nuser; i++) {
		if (!on_mounted_volume(o->files[i], false, tdev, sizeof tdev, rel, sizeof rel)) {
			if (o->files[i][0] == '/' && access(o->files[i], F_OK) == 0 &&
			    not_fat_hint(o->files[i])) {
				rc = -1;
				goto out;
			}
			continue; /* a path within the volume */
		}
		if (!dev[0]) {
			snprintf(dev, sizeof dev, "%s", tdev);
		} else if (!same_device(dev, tdev)) {
			errcode("usage");
			errmsg("%s is not on %s\n", o->files[i], dev);
			rc = -1;
			goto out;
		}
		o->files[i] = opt_own(o, rel);
	}
	if (!dev[0]) {
		errcode("usage");
		errmsg("'%s' needs a DEVICE, or a file on a mounted drive (try --help)\n", o->cmd);
		rc = -1;
		goto out;
	}
	o->dev = opt_own(o, dev);

out:
	free(pos);
	return rc;
}
