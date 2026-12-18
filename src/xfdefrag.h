/* SPDX-License-Identifier: MIT
 *
 * xfdefrag - defragmenter for exFAT and FAT12/16/32 volumes (macOS, Linux)
 *
 * Shared definitions.
 */
#ifndef XFDEFRAG_H
#define XFDEFRAG_H

#include <signal.h>
#include <stdarg.h>
#include <stdbool.h>
#include <stddef.h>
#include <stdint.h>
#include <stdio.h>
#include <sys/types.h>

#define XFDEFRAG_NAME    "xfdefrag"
#define XFDEFRAG_VERSION "1.2.0-rc.4"

/* ------------------------------------------------------------------ */
/* Little-endian helpers                                              */
/* ------------------------------------------------------------------ */

static inline uint16_t rd16(const uint8_t *p)
{
	return (uint16_t)(p[0] | (uint16_t)p[1] << 8);
}

static inline uint32_t rd32(const uint8_t *p)
{
	return (uint32_t)p[0] | (uint32_t)p[1] << 8 | (uint32_t)p[2] << 16 |
	       (uint32_t)p[3] << 24;
}

static inline uint64_t rd64(const uint8_t *p)
{
	return (uint64_t)rd32(p) | (uint64_t)rd32(p + 4) << 32;
}

static inline void wr16(uint8_t *p, uint16_t v)
{
	p[0] = (uint8_t)v;
	p[1] = (uint8_t)(v >> 8);
}

static inline void wr32(uint8_t *p, uint32_t v)
{
	p[0] = (uint8_t)v;
	p[1] = (uint8_t)(v >> 8);
	p[2] = (uint8_t)(v >> 16);
	p[3] = (uint8_t)(v >> 24);
}

static inline void wr64(uint8_t *p, uint64_t v)
{
	wr32(p, (uint32_t)v);
	wr32(p + 4, (uint32_t)(v >> 32));
}

/* ------------------------------------------------------------------ */
/* Bitsets                                                            */
/* ------------------------------------------------------------------ */

static inline bool bit_get(const uint64_t *b, uint64_t i)
{
	return (b[i >> 6] >> (i & 63)) & 1;
}

static inline void bit_set(uint64_t *b, uint64_t i)
{
	b[i >> 6] |= 1ULL << (i & 63);
}

static inline void bit_clr(uint64_t *b, uint64_t i)
{
	b[i >> 6] &= ~(1ULL << (i & 63));
}

/* ------------------------------------------------------------------ */
/* util.c                                                             */
/* ------------------------------------------------------------------ */

extern int g_verbose;
extern bool g_quiet;
extern volatile sig_atomic_t g_stop; /* set by SIGINT: stop; the move in progress is
				      * abandoned (or finished if already committing) */
extern volatile sig_atomic_t g_signalled; /* the stop came from a signal (Ctrl-C, SIGTERM),
					   * not from "stop" with --json or a dead stdout */
/* what the first Ctrl-C says (main.c), or the live map's status line */
#define STOPPING_MSG \
	"Stopping; nothing is left half-moved (Ctrl-C twice more aborts at once)..."
extern volatile int g_ui_live; /* the live map is on screen */
extern volatile sig_atomic_t g_writing; /* the volume may be mid-change: an abort
					  * (Ctrl-C x3) leaves it for 'recover' */
extern volatile sig_atomic_t g_changed; /* this run has written to the volume
					  * (set with g_writing, never cleared) */
extern char g_abort_msg[512];  /* printed if the user aborts with Ctrl-C x3, or memory
				* runs out, while writing */
enum { EXIT_OK = 0, EXIT_ERR = 1, EXIT_USAGE = 2, EXIT_STOPPED = 3, EXIT_RECOVER = 4 };

void msg(const char *fmt, ...) __attribute__((format(printf, 1, 2)));
void vmsg(const char *fmt, ...) __attribute__((format(printf, 1, 2)));
void warnmsg(const char *fmt, ...) __attribute__((format(printf, 1, 2)));
void errmsg(const char *fmt, ...) __attribute__((format(printf, 1, 2)));
/* --json: the code ("mounted", "io", ...) of the next errmsg()/warnmsg(),
 * forgotten once used.  Without one, errors say "error" (or the code of the
 * enclosing errcode_scope()) and warnings say "warning". */
void errcode(const char *code);
const char *errcode_scope(const char *code); /* returns the previous one */
/* Writing stdout failed with err (errno, 0 if nothing was written).  Returns
 * true to try again: interrupted, or a full non-blocking stdout (waited for
 * here).  Otherwise stops the run like Ctrl-C, saying why unless nobody reads
 * stdout any more (EPIPE), and returns false.  Text output and --json share it. */
bool stdout_retry(int err);

void *xmalloc(size_t n);
void *xcalloc(size_t n, size_t m);
void *xrealloc(void *p, size_t n);
char *xstrdup(const char *s);
void *xmalloc_aligned(size_t n); /* page aligned; free() to release */

const char *human_size(uint64_t bytes, char buf[32]);
void sanitize_display(char *s); /* control chars -> '?' (untrusted names) */
size_t utf16_to_utf8(const uint16_t *in, size_t n, char *out, size_t outsz);
size_t utf8_to_utf16(const char *in, uint16_t *out, size_t outmax); /* returns units, 0 on error */
/* Next code point of the UTF-8 text at *p (before end), advancing *p.  An
 * invalid byte stands for itself, with UTF8_INVALID set (never equal to a
 * code point), and *p advances by one. */
#define UTF8_INVALID 0x80000000u
uint32_t utf8_decode(const unsigned char **p, const unsigned char *end);
bool ask_yes_no(const char *prompt, bool def);
/* Run a program (absolute path, no shell) and return its exit status, or -1. */
int run_cmd(const char *const argv[], bool quiet);
uint32_t crc32_update(uint32_t crc, const void *buf, size_t len);
uint64_t hash64(const void *buf, size_t len, uint64_t h);

/* Sort node indices without global state: by k1 descending, then k2
 * descending, then idx ascending. */
typedef struct sortkey {
	uint64_t k1, k2;
	uint32_t idx;
} sortkey_t;
void sort_keys(sortkey_t *k, size_t n);
double now_seconds(void);

/* ------------------------------------------------------------------ */
/* disk.c - raw device / image access                                 */
/* ------------------------------------------------------------------ */

typedef struct disk {
	int fd;
	char spec[1024];        /* what the user typed */
	char path[1024];        /* what was opened (raw device on macOS) */
	char bsd[64];           /* macOS BSD name (disk4s1) or "" */
	char mountpoint[1024];  /* where it was mounted before we started */
	bool is_dev;            /* block or character device */
	bool whole;             /* whole disk (has partition table) */
	bool writable;
	bool dry_run;           /* writes are silently dropped */
	bool we_unmounted;
	char was_mounted[8][64]; /* volumes to mount again afterwards (macOS: BSD
				  * name, Linux: device node) */
	int nwas_mounted;
	struct {                 /* Linux: how each one was mounted */
		char dir[512];
		char type[32];
		char opts[512];
		bool udisks;     /* unmounted through udisks (no root needed) */
	} mnt_info[8];
	uint64_t base;          /* byte offset of the filesystem */
	uint64_t size;          /* size of the device/file in bytes */
	uint32_t blksz;         /* device logical block size (I/O alignment) */
	long long crash_after;  /* testing: simulate power loss after N writes */
	long long nwrites;
	bool crash_torn;        /* testing: tear the crashing write */
	bool corrupt_readback;  /* testing: data read back differs from what was written */
	long long fail_read_at; /* testing: a read starting at this byte fails; -1 = none */
	long long fail_write_at; /* testing: a write starting at this byte fails; -1 = none */
	uint8_t *bounce;
	size_t bounce_sz;
} disk_t;

enum { DISK_RO = 0, DISK_RW = 1 };

int disk_open(disk_t *d, const char *spec, int mode, bool allow_unmount);
int disk_select_partition(disk_t *d, int partno); /* finds FAT/exFAT; sets base */
void disk_close(disk_t *d);
int disk_read(disk_t *d, uint64_t off, void *buf, size_t len);
int disk_read_quiet(disk_t *d, uint64_t off, void *buf, size_t len); /* -1: errno, no message */
int disk_write_quiet(disk_t *d, uint64_t off, const void *buf, size_t len); /* the same */
int disk_write(disk_t *d, uint64_t off, const void *buf, size_t len);
int disk_sync(disk_t *d);
void disk_drop_cache(disk_t *d, uint64_t off, uint64_t len);
int disk_remount(disk_t *d);
/* Is the drive one with moving heads?  MEDIA_SOLID only when sure (docs/json.md: info). */
enum { MEDIA_UNKNOWN, MEDIA_HDD, MEDIA_SOLID };
int disk_media(const disk_t *d);
const char *media_name(int media); /* "unknown", "hdd", "solid" */

/* platform_macos.c / platform_linux.c */
void plat_resolve(disk_t *d);            /* map user spec to the node to open */
int plat_mountpoint(const disk_t *d, char *mnt, size_t n); /* -1: cannot tell (a write) */
int plat_unmount(disk_t *d);
int plat_remount(disk_t *d);
/* Before a device that this user cannot open is touched (not even unmounted):
 * ask the system for permission, once.  macOS asks for the right to open it
 * (then plat_open hands that to authopen); Linux runs this command again as
 * root through pkexec and exits with its code.  0: go on (also when the
 * device can be opened, or there is no way to ask); -1: refused, reported. */
int plat_authorize(const disk_t *d, int mode);
/* --pkexec-env NAME=VALUE: set NAME if it is one the run as root keeps (Linux). */
void plat_set_kept_env(const char *name_value);
/* Linux: run this command again as root through pkexec and exit with its
 * code; 0 if that cannot be done, -1 if refused (reported).  macOS: 0. */
int plat_run_as_root(const char *what);
/* The last list_volumes() skipped devices this user cannot read (Linux). */
bool plat_list_denied(void);
int plat_open(disk_t *d, int mode);
const char *plat_access_hint(void);
void plat_geometry(disk_t *d);           /* block size and device size */
int plat_sync(disk_t *d);                /* write barrier incl. device cache */
void plat_drop_cache(disk_t *d, uint64_t off, uint64_t len);
int plat_fsync_file(int fd);             /* durable fsync for the journal */
void plat_old_state_dir(char *out, size_t n); /* journal dir of earlier versions */
bool plat_utf8_default(void);
const char *plat_list_hint(void);       /* NULL if none */
/* If 'path' is on a mounted FAT/exFAT volume: its device node, mount point and
 * the folder of the volume mounted there ("/" unless a folder is bind-mounted). */
bool plat_volume_of(const char *path, char *dev, size_t devsz, char *mnt, size_t mntsz,
		    char *root, size_t rootsz);
/* The device node of the mounted volume holding 'path', whatever its file system. */
bool plat_device_of(const char *path, char *dev, size_t devsz);
/* Is the device node 'part' a partition of the whole-disk node 'disk'? */
bool plat_partition_of(const char *part, const char *disk);
/* Filesystem type name ("apfs", "ntfs", ...) of the volume holding 'path'. */
bool plat_fstype_of(const char *path, char *out, size_t n);
/* File names equal, ignoring case (and, on macOS, Unicode composition: é vs e + ́)? */
bool plat_names_equal(const char *a, size_t alen, const char *b);
/* MEDIA_*: what the drive holding the device 'd' is made of; images are MEDIA_UNKNOWN. */
int plat_media(const disk_t *d);

/* Volume listing (platform_*.c) */
typedef struct volinfo {
	char dev[128];      /* /dev/disk4s1, /dev/sdb1 */
	char fstype[16];    /* "exFAT" or "FAT" (docs/json.md: list) */
	char label[128];
	char mount[512];
	uint64_t size;
	bool removable;     /* removable / external media */
	bool internal;
} volinfo_t;

int list_volumes(volinfo_t **out, bool all);

/* ------------------------------------------------------------------ */
/* vol.c - in-memory filesystem model (common to FAT and exFAT)       */
/* ------------------------------------------------------------------ */

enum fstype { FS_UNKNOWN = 0, FS_FAT12, FS_FAT16, FS_FAT32, FS_EXFAT };

/* the on-disk "not cleanly unmounted" marks */
#define FAT16_CLEAN_BIT     0x8000     /* FAT[1]: set = clean */
#define FAT32_CLEAN_BIT     0x08000000 /* FAT[1]: set = clean */
#define BOOT_STATE_DIRTY    0x01       /* FAT boot sector state byte (after the drive number) */
#define EXFAT_VOLFLAG_DIRTY 0x0002     /* exFAT VolumeFlags (boot sector offset 106) */

/* directory entry attributes (FAT and exFAT; exFAT has no label bit) */
#define ATTR_HIDDEN  0x02
#define ATTR_SYSTEM  0x04
#define ATTR_LABEL   0x08
#define ATTR_DIR     0x10
#define ATTR_ARCHIVE 0x20
#define ATTR_LFN     0x0F /* FAT long-name entry (with the 0x3F mask) */

/* The largest folder each format allows, in bytes.  FAT: 65,536 * 32 bytes
 * (Microsoft, "FAT: General Overview of On-Disk Format" v1.02, "Other Notes
 * Relating to FAT Directories").  exFAT: 256MB (Microsoft, exFAT File System
 * Specification, 7.6.7 "DataLength Field" and 9.5 "Directory Size Limits"). */
#define FAT_DIR_MAX   ((uint64_t)65536 * 32)
#define EXFAT_DIR_MAX ((uint64_t)256 << 20)

/* byte offsets of the 13 name characters in a FAT long-name entry (fat.c) */
extern const int lfn_pos[13];

/* exFAT directory entry types and stream extension flags */
#define EX_FILE      0x85
#define EX_STREAM    0xC0
#define EX_NAME      0xC1

#define EX_FLAG_ALLOC      0x01
#define EX_FLAG_NOFATCHAIN 0x02

typedef struct extent {
	uint32_t lstart; /* logical cluster index within the file */
	uint32_t pstart; /* physical cluster number */
	uint32_t len;
} extent_t;

enum nodetype { N_ROOT, N_DIR, N_FILE, N_SYS };

#define NF_MOVABLE    0x01 /* we may relocate its clusters */
#define NF_NOFATCHAIN 0x02 /* exFAT: contiguous, FAT chain not used */
#define NF_FIXEDROOT  0x04 /* FAT12/16 root directory region */
#define NF_SELECTED   0x08 /* chosen for processing (--file) */
#define NF_PINNED     0x10 /* defrag.c: defragmented in this run; do not disturb */

typedef struct node {
	char *name;          /* UTF-8; NULL for root */
	uint32_t parent;     /* index of parent directory node */
	uint8_t type;
	uint8_t flags;
	uint16_t nentries;   /* exFAT: entries in set; FAT: LFN entries + 1 */
	uint64_t entry_off;  /* offset of primary (exFAT) / short (FAT) entry in parent */
	uint64_t size;       /* data length in bytes */
	uint64_t valid;      /* bytes that contain data (exFAT ValidDataLength) */
	uint32_t nclusters;
	uint32_t next;       /* number of extents */
	uint32_t cap;
	extent_t *ext;
} node_t;

#define OWNER_NONE 0xFFFFFFFFu

typedef struct span {
	uint64_t off;     /* filesystem-relative byte offset */
	uint32_t len;
	uint8_t *before;
	uint8_t *after;
} span_t;

#define MAX_SPANS 8

typedef struct commit {
	int n;
	span_t s[MAX_SPANS];
} commit_t;

struct journal;
struct vol;
struct dfstats;

/* live map events (ui_cells) */
enum { EV_READ = 1, EV_WRITE = 2, EV_DONE = 3 };

typedef struct vol {
	disk_t *d;
	int fs;
	const char *fsname;
	char label[96];
	uint32_t serial;
	uint32_t ss;          /* bytes per sector */
	uint32_t cs;          /* bytes per cluster */
	uint32_t ncl;         /* cluster count; valid cluster numbers are 2..ncl+1 */
	uint64_t heap_off;    /* byte offset of cluster 2 */
	uint64_t vol_bytes;   /* size of the filesystem */

	/* FAT (all types) */
	uint64_t fat_off;     /* offset of FAT #0 */
	uint32_t fat_bytes;   /* size of one FAT on disk */
	uint32_t fat_mem;     /* bytes of the FAT held in memory (sector multiple) */
	uint32_t nfats;
	uint32_t fat_active;  /* FAT copy we read */
	bool fat_mirror;      /* write all copies */
	uint8_t *fat;
	uint8_t *fat_dirty;   /* one byte per FAT sector */

	/* allocation: bit (c-2) set if allocated or bad */
	uint64_t *busy;

	/* exFAT allocation bitmap */
	uint8_t *bmp;
	uint8_t *bmp_dirty;
	uint32_t bmp_mem;
	uint32_t bmp_node;

	/* exFAT up-case table (loaded by open_fs (main.c) right after vol_open;
	 * vol_child_named needs it) */
	uint16_t *upcase;
	uint32_t upcase_node;   /* its N_SYS node; 0 = none on the volume */
	uint32_t upcase_sum;    /* its TableChecksum */

	/* FAT32 FSInfo sector (0 = none) */
	uint32_t fsinfo_sec;

	/* FAT12/16 fixed root directory */
	uint64_t root_off;
	uint32_t root_bytes;

	/* dirty-flag handling */
	bool was_dirty;
	bool dirty_unknown;  /* FAT12 without a state byte: cannot tell */

	/* the tree */
	node_t *nodes;
	uint32_t nnodes, capnodes;
	uint32_t *owner;      /* per cluster: node index or OWNER_NONE */

	/* statistics */
	uint32_t nfiles, ndirs, nlost, nbad;

	struct journal *j;
	struct dfstats *stats; /* defrag statistics, or NULL */
	uint8_t *iobuf;       /* data copy buffer (defrag) */
	size_t iobuf_sz;
	bool verify;          /* read back moved data */
	bool keep_chains;     /* exFAT: never set NoFatChain (--keep-chains) */
} vol_t;

static inline bool cl_valid(const vol_t *v, uint32_t c)
{
	return c >= 2 && c - 2 < v->ncl;
}

static inline bool cl_busy(const vol_t *v, uint32_t c)
{
	return bit_get(v->busy, c - 2);
}

static inline uint64_t cl_off(const vol_t *v, uint32_t c)
{
	return v->heap_off + (uint64_t)(c - 2) * v->cs;
}

int vol_open(vol_t *v, disk_t *d, bool force);
void vol_close(vol_t *v);
int vol_probe(const uint8_t *sec0); /* returns FS_* type of a boot sector */
/* The volume size in bytes that a boot sector of type 'fs' (not FS_UNKNOWN)
 * claims; UINT64_MAX if out of range */
uint64_t vol_probe_bytes(const uint8_t *sec0, int fs);
/* Where things are on a volume, and its dirty marks, from its boot sector
 * alone (boot_parse).  Offsets and sizes in bytes. */
typedef struct boot {
	int fs;                 /* FS_*; FS_UNKNOWN: not a usable boot sector */
	uint32_t ss, cs, ncl;
	uint32_t nfats, active; /* FAT copies (1 on exFAT); the one in use */
	bool one_fat;           /* FAT32 with mirroring off: only the active copy is used */
	uint32_t root_cl;            /* first cluster of the root folder (exFAT, FAT32) */
	uint64_t root_off, root_len; /* else (FAT12/16): where the fixed root folder is */
	uint64_t heap, fat_start, fat_bytes, vol_bytes;
	uint32_t serial;        /* 0 on a FAT volume without an extended boot record */
	bool marked_dirty;      /* exFAT VolumeFlags, or the FAT state byte Linux sets */
	bool dirty_unknown;     /* FAT12 without a state byte: it cannot tell */
} boot_t;
/* Pure: reads nothing but the sector (4096 bytes).  The loaders still
 * check the rest (fat_load, exfat_load) and say what is wrong. */
void boot_parse(const uint8_t *sec0, boot_t *g);
/* FAT16/32: whether a FAT[1] entry has its "clean shutdown" bit cleared */
bool fat1_dirty(int fs, uint32_t fat1);

uint32_t fat_get(const vol_t *v, uint32_t c);
void fat_set(vol_t *v, uint32_t c, uint32_t val);
/* Entry c's FAT sector(s) need no flush: a commit has just written them. */
void fat_entry_clean(vol_t *v, uint32_t c);
bool fat_is_eoc(const vol_t *v, uint32_t val);
uint32_t fat_eoc(const vol_t *v);
uint32_t fat_bad(const vol_t *v);
int fat_flush(vol_t *v);
int fat_flush_mirrors_first(vol_t *v);
int fat_read_copy(vol_t *v, uint32_t copy, uint8_t *buf);

void vol_alloc(vol_t *v, uint32_t c);
void vol_release(vol_t *v, uint32_t c);
/* Link clusters first..first+n-1 into one chain that ends in 'next' (in
 * memory, like fat_set) */
void fat_link_run(vol_t *v, uint32_t first, uint32_t n, uint32_t next);
/* Release the clusters of n extents, which no file owns any more */
void vol_free_extents(vol_t *v, const extent_t *e, uint32_t n);
int vol_flush(vol_t *v);
int vol_set_dirty(vol_t *v, bool dirty);
/* Did the mark vol_set_dirty(v, true) writes reach the disk?  Checks only
 * that mark (FAT12 without a state byte has none: false), not whether the
 * volume is dirty.  true if it cannot be read. */
bool vol_dirty_mark_written(vol_t *v);
/* End of a run: mark the volume clean, unless it was dirty before the run
 * (--force): it then stays dirty for the user's repair tool. */
int vol_mark_clean(vol_t *v, bool was_dirty);
#define REPAIR_HINT "macOS: Disk Utility > First Aid; Linux: fsck"
/* after "<what failed>; ", with errcode("io"); the command then exits with 4 */
#define NEEDS_RECOVER "the volume needs 'xfdefrag recover %s'.\n"
#define DIRTY_KEPT                                                                   \
	"the volume was marked dirty before XFDefrag started and stays marked dirty: " \
	"repair it (" REPAIR_HINT ").\n"
/* vol_open without force, on a volume marked dirty */
#define DIRTY_REFUSED                                              \
	"the volume is marked as not cleanly unmounted (dirty).\n"  \
	"       Repair it first (" REPAIR_HINT "),\n"              \
	"       or use --force if you are sure it is consistent.\n"
/* a write command that stops or is cancelled before touching the volume */
#define NOTHING_MORE_CHANGED(verb)                                                  \
	(g_changed ? verb "; nothing more was changed (the interrupted run was repaired).\n" \
		   : verb "; nothing was changed.\n")
uint32_t vol_free_count(const vol_t *v);

uint32_t node_new(vol_t *v, uint32_t parent, int type, const char *name);
void push_queue(uint32_t **q, uint32_t *n, uint32_t *cap, uint32_t v);
/* Our own recovery journal file (root folder, JOURNAL_FILE_NAME)? */
bool is_journal_file(uint32_t parent, const char *name, bool isdir);
/* Its directory entry's attributes?  (a user's file of that name lacks them) */
bool is_journal_attr(uint16_t attr);
void node_append(node_t *n, uint32_t pstart, uint32_t len);
uint32_t node_cluster_at(const node_t *n, uint32_t lidx);
int node_find_extent(const node_t *n, uint32_t lidx);
void node_replace(node_t *n, uint32_t lidx, uint32_t cnt, uint32_t dst);
char *node_path(const vol_t *v, uint32_t ni);
int node_dir_disk_off(const vol_t *v, uint32_t dir, uint64_t off, uint64_t *out);
int node_read_data(vol_t *v, uint32_t ni, uint8_t **buf, uint64_t *len);
/* 0 = found (*out), -1 = not found; names match as in vol_child_named */
int vol_find_path(vol_t *v, const char *path, uint32_t *out);
/* The first child of 'dir' that 'keep' accepts and whose name is s[0..slen)
 * (UTF-8; u[0..un) the same in UTF-16, or un = 0), ignoring case like the
 * file system does (exFAT: its up-case table, loaded), or OWNER_NONE.  Only
 * if none matches that way: the platform's wider rule, plat_names_equal. */
uint32_t vol_child_named(const vol_t *v, uint32_t dir, const char *s, size_t slen,
			 const uint16_t *u, size_t un, bool (*keep)(const node_t *n));

int walk_chain(vol_t *v, uint32_t first, uint32_t expect, node_t *n, const char *what);
int vol_claim(vol_t *v, uint32_t ni);
int vol_claim_dir(vol_t *v, uint32_t ni, const char *what);

int dirent_prepare(vol_t *v, uint32_t ni, uint32_t first, bool nofatchain, commit_t *c);
int fatlink_prepare(vol_t *v, uint32_t cl, uint32_t val, commit_t *c);
void commit_free(commit_t *c);
int commit_add_span(commit_t *c, uint64_t off, uint32_t len, const uint8_t *before,
		    const uint8_t *after);
/* Prepare a commit rewriting bytes [off, off+len) of directory 'dir'.
 * fn() modifies the bytes in place; one span per run of changed sectors
 * that are adjacent on disk. */
typedef void (*patch_fn)(vol_t *v, uint8_t *bytes, size_t len, void *ctx);
int dir_patch(vol_t *v, uint32_t dir, uint64_t off, size_t len, patch_fn fn, void *ctx,
	      commit_t *c);
/* dirent_prepare's patch_fn context: a node's first cluster cur -> first */
struct first_fix {
	uint32_t cur, first;
	bool nofatchain; /* exFAT: the new NoFatChain flag */
	bool fat32;
	bool changed; /* the entry on disk is not the one we read */
};

/* exfat.c */
int exfat_load(vol_t *v, const uint8_t *boot);
uint16_t exfat_set_checksum(const uint8_t *set, size_t len);
void exfat_patch_first(vol_t *v, uint8_t *set, size_t len, void *ctx); /* struct first_fix */
int exfat_set_dirty(vol_t *v, bool dirty);
int exfat_load_upcase(vol_t *v); /* checks it too; main.c loads it right after vol_open */
uint16_t exfat_name_hash(const vol_t *v, const uint16_t *name, size_t n);

/* fat.c */
int fat_load(vol_t *v, const uint8_t *boot);
void fat_patch_first(vol_t *v, uint8_t *e, size_t len, void *ctx); /* struct first_fix */
int fat_set_dirty(vol_t *v, bool dirty);
void fat_update_fsinfo(vol_t *v); /* failures are only warnings */
uint8_t sfn_checksum(const uint8_t *name); /* of an 8.3 name, for its long-name entries */

/* ------------------------------------------------------------------ */
/* journal.c                                                          */
/* ------------------------------------------------------------------ */

typedef struct journal {
	int fd;
	int dfd;              /* its directory: the file is created and deleted through it */
	char path[1024];
	uint32_t seq;
	uint32_t since_reset;
	uint32_t gen;         /* bumped at each checkpoint; records carry it */
	struct vol *v;
	/* copy kept in a hidden file on the volume itself (JOURNAL_FILE_NAME),
	 * so that another computer can recover too */
	disk_t *d;
	uint64_t doff;        /* filesystem offset of that file's data, 0 = none */
	uint32_t dcap, dused;
	bool doverflow;       /* a record did not fit: the copy is incomplete */
	bool had_disk;        /* the header here says the run keeps that copy */
} journal_t;

#define JOURNAL_FILE_NAME "XFDEFRAG.JNL" /* in the root folder, hidden + system */
#define JOURNAL_FILE_SFN "XFDEFRAGJNL" /* its FAT short name, as stored (11 bytes) */
#define JOURNAL_FILE_MAX ((uint64_t)16 << 20) /* its size cap; recovery looks no further */
#define JOURNAL_FILE_MIN 4096 /* its smallest usable size */

int journal_log(journal_t *j, const commit_t *c, uint32_t new_start, uint32_t new_len,
		const extent_t *old, uint32_t nold);
/* Start keeping the copy on the volume, in cap bytes at offset off. */
int journal_attach_disk(journal_t *j, vol_t *v, uint64_t off, uint32_t cap);
void journal_detach_disk(journal_t *j);
/* Say in the header of the journal on this computer whether the run keeps
 * the copy on the volume (see journal_recover).  0 or -1 (said). */
int journal_note_disk(journal_t *j, bool on);
/* Does the data at 'off' start with the journal magic (ours, not a user's
 * file)?  Wiping a journal keeps the magic, so it stays recognisable. */
bool journal_header_at(disk_t *d, uint64_t off);
void journal_end(journal_t *j, bool remove_file);
/* Results of journal_recover: JR_NONE: nothing to do; JR_DONE: recovered;
 * JR_ERR: error ('recover' may succeed later); JR_UNCONFIRMED: not confirmed
 * because stdin is not a terminal (a usage error: exit 2); JR_NEEDS_FSCK:
 * 'recover' cannot do it: the volume needs fsck (said already). */
enum { JR_NONE = 0, JR_DONE = 1, JR_ERR = -1, JR_UNCONFIRMED = -2, JR_NEEDS_FSCK = -3 };
int journal_recover(disk_t *d, const char *dir, bool interactive);

/* Journal header flags */
#define JH_FLAG_INCOMPLETE 0x01 /* on-volume copy: a record did not fit */
#define JH_FLAG_KEEP_DIRTY 0x02 /* the volume was dirty before the run (--force) */
#define JH_FLAG_HAD_DISK   0x04 /* journal on this computer: the run keeps the copy on the
				 * volume (set once it exists, cleared before its removal) */

/* What journal_recover finds for a volume: the journal on this computer
 * (host) and the copy on the drive, each when valid and for this volume. */
typedef struct jfacts {
	bool host, drive;
	uint32_t hflags, dflags;
	uint32_t hgen, dgen;
	bool drive_unreadable; /* reading the drive's copy failed */
	bool dirty;            /* the volume is marked dirty, or cannot tell */
} jfacts_t;
/* What it does with them.  JD_NONE: nothing to do; JD_DISCARD: the host's
 * journal is of a run recovered elsewhere, and the volume is clean: removed;
 * JD_UNREADABLE: the drive's copy could not be read (try again later);
 * JD_STALE: the host's journal is of a run recovered elsewhere, and the
 * volume was changed since: refused, it needs a repair; JD_INCOMPLETE(_CLEAN):
 * only the drive's copy, which misses the last step: refused (a repair on a
 * dirty volume, nothing on a clean one); JD_APPLY_HOST/DRIVE: applied. */
enum { JD_NONE, JD_DISCARD, JD_UNREADABLE, JD_STALE, JD_INCOMPLETE, JD_INCOMPLETE_CLEAN,
       JD_APPLY_HOST, JD_APPLY_DRIVE };
/* The one decision: pure.  *older_host: the host's journal is of an older
 * run than the drive's copy (said when applying). */
int journal_decide(const jfacts_t *f, bool *older_host);
typedef struct jstatus {
	int act;    /* journal_decide's answer */
	bool dirty; /* the volume is marked dirty, or cannot tell */
} jstatus_t;
/* What journal_recover would do with this volume, without a word or a write. */
void journal_status(disk_t *d, const char *dir, jstatus_t *st);

/* ------------------------------------------------------------------ */
/* defrag.c                                                           */
/* ------------------------------------------------------------------ */

typedef struct dfopts {
	bool consolidate;     /* also pack files to consolidate free space */
	bool only_selected;   /* restrict to NF_SELECTED nodes */
} dfopts_t;

typedef struct dfstats {
	uint64_t bytes_copied;
	uint32_t moves;
	uint32_t files_fixed;
	uint32_t files_failed;
	uint32_t flags_set;
	uint32_t files_packed;
} dfstats_t;

/* Results of the engine (move_range, defrag_run, copy_into, journal_start).
 * MV_STOPPED: stopped (g_stop) between steps; MV_NOSPACE: placement only;
 * MV_FATAL: a step may be half done: the volume needs 'xfdefrag recover'.
 * MV_UNRECOVERABLE: recovery after a failure found that 'recover' cannot do
 * it either: the volume needs fsck (said already). */
enum { MV_OK = 0, MV_STOPPED = 1, MV_ERR = -1, MV_NOSPACE = -2, MV_FATAL = -9,
       MV_UNRECOVERABLE = -10 };

/* Data is copied and read back in pieces of at most CHUNK bytes (whole clusters). */
#define CHUNK ((size_t)8 << 20)
static inline size_t io_chunk(const vol_t *v)
{
	return CHUNK < v->cs ? v->cs : CHUNK / v->cs * v->cs;
}

/* A piece of copied data and the hash of what was written there. */
typedef struct vchunk {
	uint64_t off;
	size_t len;
	uint64_t h;
} vchunk_t;
/* Read the pieces back and compare.  MV_OK, MV_STOPPED or MV_ERR. */
int verify_chunks(vol_t *v, const vchunk_t *vc, uint32_t n);
/* The end of every journaled step (move, chain mode, folder growth, copy):
 * once its record is in the journal (journal_log), what the step wrote
 * (FAT, bitmap, the data in vc) reaches the media and is read back, then
 * the commit c is written.  MV_OK; MV_ERR or MV_STOPPED: nothing of the
 * step is visible, undo it; MV_FATAL: the commit write failed and whether
 * it reached the disk is unknown, so nothing more is written and the volume
 * is left to 'xfdefrag recover'. */
int step_commit(vol_t *v, const commit_t *c, const vchunk_t *vc, uint32_t nvc);
/* Add the piece of len bytes written from buf at off to *vc (*n pieces,
 * room for *cap). */
void vchunk_add(vchunk_t **vc, uint32_t *n, uint32_t *cap, uint64_t off, const void *buf,
		size_t len);

int move_range(vol_t *v, uint32_t ni, uint32_t lidx, uint32_t n, uint32_t dst);
/* MV_OK, MV_STOPPED, MV_ERR or MV_FATAL. */
int defrag_run(vol_t *v, const dfopts_t *o, dfstats_t *st);
bool node_needs_flag(const vol_t *v, const node_t *n);

/* free-run helpers */
typedef struct run {
	uint32_t start, len;
} run_t;
uint32_t free_runs(const vol_t *v, run_t **out, uint32_t *largest);

/* ------------------------------------------------------------------ */
/* report.c / ui                                                      */
/* ------------------------------------------------------------------ */

void report_volume(vol_t *v);
void report_fragmentation(vol_t *v, bool list_all, int max_list);
void map_print(vol_t *v, FILE *f, int width, int rows);

void ui_live_begin(vol_t *v, const dfstats_t *st);
void ui_live_end(int r); /* r: defrag_run's result */
void ui_clear_region(void);
/* mark clusters on the live map (EV_*); does nothing when no map is live */
void ui_cells(int ev, uint32_t start, uint32_t len);
void ui_status(const char *fmt, ...) __attribute__((format(printf, 1, 2)));
bool ui_live_active(void);

/* Live progress: what is being done now (--json "progress" events). */
void ui_phase(const char *phase, const char *path, uint32_t item, uint32_t items);
/* --json "file" event for a node; at most JSON_MAX_FILES of them per list
 * (the counts say how many more) */
#define JSON_MAX_FILES 500
void json_file(vol_t *v, uint32_t ni);

/* ------------------------------------------------------------------ */
/* json.c - --json output (JSON Lines on stdout, see docs/json.md)    */
/* ------------------------------------------------------------------ */

extern bool g_json;
extern int g_fd; /* --fd N, or -1 */
/* The command line to run again as root (plat_authorize on Linux): main()'s
 * arguments, or what the interactive mode chose; NULL-terminated. */
extern char **g_cmdline;
/* The interactive mode reads, then may write: the one permission request
 * (plat_authorize on macOS) covers both. */
extern bool g_ask_rw;

/* read "stop" from stdin in a thread; -1 if it cannot (main() ignores SIGPIPE) */
int json_start(void);
void json_begin(const char *event);
void json_str(const char *key, const char *val);
void json_u64(const char *key, uint64_t val);
void json_num(const char *key, double val);
void json_bool(const char *key, bool val);
void json_end(void);
void json_message(const char *event, const char *code, const char *fmt, va_list ap);
void json_oom(void);

/* copy.c */
/* Create (or reuse) the hidden journal file on the volume and attach it to
 * v->j.  'keep' free clusters must stay available in one run (when no free
 * run is that large, the largest one is left untouched).  Returns 0 also
 * when there is no room: the run then has only the host journal; MV_ERR, or
 * MV_FATAL if a commit write failed (see do_commit in copy.c). */
int journal_file_setup(vol_t *v, uint32_t keep);
/* Wipe the header of a journal file an earlier run left on the volume (it
 * was repaired by other tools since).  Call before marking the volume dirty. */
int journal_file_invalidate(vol_t *v);
/* Is there a journal file from a run on the volume? */
/* Delete the journal file from the volume, if there is one.  0, MV_ERR, or
 * MV_FATAL if the commit write failed (see do_commit in copy.c). */
int journal_file_remove(vol_t *v);
/* Start a journaled run: the journal on this computer, the volume marked
 * dirty, then (if on_volume) the journal file on the volume ('keep': see
 * journal_file_setup).  MV_OK; MV_ERR: it failed and the volume is as before
 * (recovered if it may have been marked dirty); MV_FATAL: it needs 'xfdefrag
 * recover' (said already); MV_UNRECOVERABLE: it needs fsck (said already). */
int journal_start(vol_t *v, journal_t *j, const char *jdir, bool on_volume, uint32_t keep);
/* End a journaled run whose steps are all complete: the journal file
 * removed, the volume marked clean, the journal on this computer deleted.
 * MV_OK or MV_FATAL (said already). */
int journal_finish(vol_t *v, journal_t *j);
/* Something failed or was stopped after journal_start: keep the journal and
 * let recovery undo the run now.  MV_ERR, or MV_FATAL if that failed too, or
 * MV_UNRECOVERABLE if 'recover' cannot do it either (said already). */
int journal_abort(vol_t *v, journal_t *j, const char *jdir);
/* A commit write failed (do_commit): keep the journal and leave the volume
 * to 'xfdefrag recover'.  MV_FATAL (said already). */
int journal_fail(vol_t *v, journal_t *j);
/* Between steps of a run: once the journal is long enough (or its copy on
 * the volume half full), flush the volume and forget the steps logged so
 * far.  0 or -1. */
int journal_maybe_checkpoint(vol_t *v);
/* Copy a file onto the volume in one piece.  MV_OK, MV_STOPPED (the file
 * was not copied; a folder may have grown by one cluster), MV_FATAL (the
 * volume needs 'xfdefrag recover'), MV_UNRECOVERABLE (it needs fsck) or
 * MV_ERR. */
int copy_into(vol_t *v, const char *src, const char *dst_path, bool dry_run, bool overwrite,
	      const char *jdir);

/* args.c: what the arguments of a command name. */
typedef struct {
	const char *dev;    /* the DEVICE or image */
	const char *src;    /* copy: the file to copy */
	const char *dst;    /* copy: the path on the volume */
	const char **files; /* in: the -f paths; out: those and the paths given as
			     * arguments, as paths within the volume */
	int nfiles;
} targets_t;
/* Resolve the arguments of cmd ("copy": FILE DEST; the others: a DEVICE and
 * paths).  files has room for nfiles + nargs.  0, or EXIT_USAGE (said
 * already).  The strings stay valid until the next call. */
int resolve_targets(const char *cmd, const char **args, int nargs, targets_t *t);

#endif /* XFDEFRAG_H */
