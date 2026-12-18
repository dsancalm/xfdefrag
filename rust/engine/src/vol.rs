//! vol.c: in-memory filesystem model shared by FAT12/16/32 and exFAT: FAT
//! and allocation bitmap caches, files as extent lists, cluster ownership
//! and the commits that make each change atomic.
//!
//! Ownership (U0): a `Vol` owns its `Disk` (`d`), its journal (`j`) and the
//! defrag totals (`stats`). Counts the C kept next to arrays are the Vec
//! lengths (`nnodes` = `nodes.len()`, a node's `next` = `ext.len()`).

use crate::defrag::{DfStats, VChunk};
use crate::disk::Disk;
use crate::journal::Journal;
use crate::util::{bit_get, rd16, rd32, rd64};

// ------------------------------------------------------------------
// Constants (xfdefrag.h)
// ------------------------------------------------------------------

/// `enum fstype` (`v.fs`, `Boot::fs`).
pub const FS_UNKNOWN: i32 = 0;
pub const FS_FAT12: i32 = 1;
pub const FS_FAT16: i32 = 2;
pub const FS_FAT32: i32 = 3;
pub const FS_EXFAT: i32 = 4;

/// FAT[1]: set = clean (FAT16).
pub const FAT16_CLEAN_BIT: u32 = 0x8000;
/// FAT[1]: set = clean (FAT32).
pub const FAT32_CLEAN_BIT: u32 = 0x0800_0000;
/// FAT boot sector state byte (after the drive number).
pub const BOOT_STATE_DIRTY: u8 = 0x01;
/// exFAT VolumeFlags (boot sector offset 106).
pub const EXFAT_VOLFLAG_DIRTY: u16 = 0x0002;

/// Directory entry attributes (FAT and exFAT; exFAT has no label bit).
pub const ATTR_HIDDEN: u16 = 0x02;
pub const ATTR_SYSTEM: u16 = 0x04;
pub const ATTR_LABEL: u16 = 0x08;
pub const ATTR_DIR: u16 = 0x10;
pub const ATTR_ARCHIVE: u16 = 0x20;
/// FAT long-name entry (with the 0x3F mask).
pub const ATTR_LFN: u16 = 0x0F;

/// The largest folder FAT allows, in bytes: 65,536 * 32 (Microsoft, "FAT:
/// General Overview of On-Disk Format" v1.02).
pub const FAT_DIR_MAX: u64 = 65536 * 32;
/// The largest folder exFAT allows: 256 MB (exFAT specification 7.6.7, 9.5).
pub const EXFAT_DIR_MAX: u64 = 256 << 20;

/// exFAT directory entry types.
pub const EX_FILE: u8 = 0x85;
pub const EX_STREAM: u8 = 0xC0;
pub const EX_NAME: u8 = 0xC1;
/// exFAT stream extension flags.
pub const EX_FLAG_ALLOC: u8 = 0x01;
pub const EX_FLAG_NOFATCHAIN: u8 = 0x02;

/// `enum nodetype` (`Node::ntype`).
pub const N_ROOT: u8 = 0;
pub const N_DIR: u8 = 1;
pub const N_FILE: u8 = 2;
pub const N_SYS: u8 = 3;

/// We may relocate its clusters.
pub const NF_MOVABLE: u8 = 0x01;
/// exFAT: contiguous, FAT chain not used.
pub const NF_NOFATCHAIN: u8 = 0x02;
/// FAT12/16 root directory region.
pub const NF_FIXEDROOT: u8 = 0x04;
/// Chosen for processing (--file).
pub const NF_SELECTED: u8 = 0x08;
/// defrag: defragmented in this run; do not disturb.
pub const NF_PINNED: u8 = 0x10;

/// Cluster without an owner (`Vol::owner`).
pub const OWNER_NONE: u32 = 0xFFFF_FFFF;

/// Most spans in one commit.
pub const MAX_SPANS: usize = 8;

macro_rules! repair_hint {
    () => {
        "macOS: Disk Utility > First Aid; Linux: fsck"
    };
}

/// How to repair a volume.
pub const REPAIR_HINT: &str = repair_hint!();

/// The end of an error after "<what failed>; " (with errcode "io"); the
/// command then exits with 4 (C: NEEDS_RECOVER with %s = the device).
pub fn needs_recover(dev: &str) -> String {
    format!("the volume needs 'xfdefrag recover {dev}'.\n")
}

/// A run on a volume that was dirty before it (--force) ends.
pub const DIRTY_KEPT: &str = concat!(
    "the volume was marked dirty before XFDefrag started and stays marked dirty: repair it (",
    repair_hint!(),
    ").\n"
);

/// vol_open without force, on a volume marked dirty.
pub const DIRTY_REFUSED: &str = concat!(
    "the volume is marked as not cleanly unmounted (dirty).\n",
    "       Repair it first (",
    repair_hint!(),
    "),\n",
    "       or use --force if you are sure it is consistent.\n"
);

/// A write command that stops or is cancelled before touching the volume
/// (C: NOTHING_MORE_CHANGED(verb), which reads g_changed).
pub fn nothing_more_changed(verb: &str) -> String {
    if crate::out::changed() {
        format!("{verb}; nothing more was changed (the interrupted run was repaired).\n")
    } else {
        format!("{verb}; nothing was changed.\n")
    }
}

// ------------------------------------------------------------------
// Types
// ------------------------------------------------------------------

/// `extent_t`: a contiguous piece of a file.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Extent {
    /// logical cluster index within the file
    pub lstart: u32,
    /// physical cluster number
    pub pstart: u32,
    pub len: u32,
}

/// `node_t`: a file, folder, the root or a system object.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Node {
    /// UTF-8; None for the root.
    pub name: Option<String>,
    /// index of the parent folder's node
    pub parent: u32,
    /// C `type`: N_*.
    pub ntype: u8,
    /// NF_*
    pub flags: u8,
    /// exFAT: entries in its set; FAT: LFN entries + 1
    pub nentries: u16,
    /// offset of the primary (exFAT) / short (FAT) entry in the parent
    pub entry_off: u64,
    /// data length in bytes
    pub size: u64,
    /// bytes that contain data (exFAT ValidDataLength)
    pub valid: u64,
    pub nclusters: u32,
    /// The extents (C: ext[0..next), cap).
    pub ext: Vec<Extent>,
}

/// `span_t`: bytes of metadata before and after a step, written at once.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Span {
    /// filesystem-relative byte offset
    pub off: u64,
    pub len: u32,
    pub before: Vec<u8>,
    pub after: Vec<u8>,
}

/// `commit_t`: the spans of one step (at most MAX_SPANS; C: n = s.len()).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Commit {
    pub s: Vec<Span>,
}

/// `struct first_fix`: dirent_prepare's patch context: a node's first
/// cluster cur -> first.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct FirstFix {
    pub cur: u32,
    pub first: u32,
    /// exFAT: the new NoFatChain flag
    pub nofatchain: bool,
    pub fat32: bool,
    /// the entry on disk is not the one we read
    pub changed: bool,
}

/// `boot_t`: where things are on a volume, and its dirty marks, from its
/// boot sector alone. Offsets and sizes in bytes.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Boot {
    /// FS_*; FS_UNKNOWN: not a usable boot sector
    pub fs: i32,
    pub ss: u32,
    pub cs: u32,
    pub ncl: u32,
    /// FAT copies (1 on exFAT)
    pub nfats: u32,
    /// the copy in use
    pub active: u32,
    /// FAT32 with mirroring off: only the active copy is used
    pub one_fat: bool,
    /// first cluster of the root folder (exFAT, FAT32)
    pub root_cl: u32,
    /// else (FAT12/16): where the fixed root folder is
    pub root_off: u64,
    pub root_len: u64,
    pub heap: u64,
    pub fat_start: u64,
    pub fat_bytes: u64,
    pub vol_bytes: u64,
    /// 0 on a FAT volume without an extended boot record
    pub serial: u32,
    /// exFAT VolumeFlags, or the FAT state byte Linux sets
    pub marked_dirty: bool,
    /// FAT12 without a state byte: it cannot tell
    pub dirty_unknown: bool,
}

/// `vol_t`: the volume in memory, owner of its disk, journal and defrag
/// totals.
#[derive(Debug, Default)]
pub struct Vol {
    /// C: `disk_t *d`; the Vol owns it.
    pub d: Disk,
    /// FS_*
    pub fs: i32,
    pub fsname: &'static str,
    pub label: String,
    pub serial: u32,
    /// bytes per sector
    pub ss: u32,
    /// bytes per cluster
    pub cs: u32,
    /// cluster count; valid cluster numbers are 2..ncl+1
    pub ncl: u32,
    /// byte offset of cluster 2
    pub heap_off: u64,
    /// size of the filesystem
    pub vol_bytes: u64,

    // FAT (all types)
    /// offset of FAT #0
    pub fat_off: u64,
    /// size of one FAT on disk
    pub fat_bytes: u32,
    /// bytes of the FAT held in memory (sector multiple)
    pub fat_mem: u32,
    pub nfats: u32,
    /// FAT copy we read
    pub fat_active: u32,
    /// write all copies
    pub fat_mirror: bool,
    pub fat: Vec<u8>,
    /// one byte per FAT sector
    pub fat_dirty: Vec<u8>,

    /// allocation: bit (c-2) set if allocated or bad
    pub busy: Vec<u64>,

    // exFAT allocation bitmap
    pub bmp: Vec<u8>,
    pub bmp_dirty: Vec<u8>,
    pub bmp_mem: u32,
    pub bmp_node: u32,

    /// exFAT up-case table, None until loaded (open_fs loads it right after
    /// vol_open; vol_child_named needs it).
    pub upcase: Option<Vec<u16>>,
    /// its N_SYS node; 0 = none on the volume
    pub upcase_node: u32,
    /// its TableChecksum
    pub upcase_sum: u32,

    /// FAT32 FSInfo sector (0 = none)
    pub fsinfo_sec: u32,

    // FAT12/16 fixed root directory
    pub root_off: u64,
    pub root_bytes: u32,

    // dirty-flag handling
    pub was_dirty: bool,
    /// FAT12 without a state byte: cannot tell
    pub dirty_unknown: bool,

    /// the tree (C: nodes[0..nnodes))
    pub nodes: Vec<Node>,
    /// per cluster: node index or OWNER_NONE
    pub owner: Vec<u32>,

    // statistics
    pub nfiles: u32,
    pub ndirs: u32,
    pub nlost: u32,
    pub nbad: u32,

    /// The run's journal while one is open (C: `journal_t *j`).
    pub j: Option<Journal>,
    /// Defrag totals while defrag runs (C: `dfstats_t *stats`, NULL = None).
    pub stats: Option<DfStats>,
    /// data copy buffer (defrag)
    pub iobuf: Vec<u8>,
    /// read back moved data
    pub verify: bool,
    /// exFAT: never set NoFatChain (--keep-chains)
    pub keep_chains: bool,
}

impl Vol {
    /// A volume not loaded yet on `d` (vol_open fills it).
    pub fn new(d: Disk) -> Vol {
        Vol {
            d,
            ..Vol::default()
        }
    }

    /// C `v->nnodes`.
    pub fn nnodes(&self) -> u32 {
        self.nodes.len() as u32
    }
}

/// `cl_valid`: is `c` a cluster number of the volume?
pub fn cl_valid(v: &Vol, c: u32) -> bool {
    c >= 2 && c - 2 < v.ncl
}

/// `cl_busy`: is cluster `c` allocated or bad?
pub fn cl_busy(v: &Vol, c: u32) -> bool {
    bit_get(&v.busy, u64::from(c - 2))
}

/// `cl_off`: filesystem offset of cluster `c`.
pub fn cl_off(v: &Vol, c: u32) -> u64 {
    v.heap_off + u64::from(c - 2) * u64::from(v.cs)
}

// ------------------------------------------------------------------
// Probing (implemented in U0: disk.rs needs them)
// ------------------------------------------------------------------

/// `vol_probe`: the FS_* type of a boot sector (at least 512 bytes).
pub fn vol_probe(b: &[u8]) -> i32 {
    if &b[3..11] == b"EXFAT   " {
        return FS_EXFAT;
    }
    if b[510] != 0x55 || b[511] != 0xAA {
        return FS_UNKNOWN;
    }
    if b[0] != 0xEB && b[0] != 0xE9 {
        return FS_UNKNOWN;
    }
    if &b[3..11] == b"NTFS    " {
        return FS_UNKNOWN;
    }
    let bps = rd16(&b[11..]);
    let spc = b[13];
    let rsvd = rd16(&b[14..]);
    let nfats = b[16];
    if !(512..=4096).contains(&bps) || (bps & (bps - 1)) != 0 {
        return FS_UNKNOWN;
    }
    if spc == 0 || (spc & (spc - 1)) != 0 || rsvd == 0 || nfats == 0 {
        return FS_UNKNOWN;
    }
    let rootent = u32::from(rd16(&b[17..]));
    let tot = if rd16(&b[19..]) != 0 {
        u32::from(rd16(&b[19..]))
    } else {
        rd32(&b[32..])
    };
    let fatsz = if rd16(&b[22..]) != 0 {
        u32::from(rd16(&b[22..]))
    } else {
        rd32(&b[36..])
    };
    if tot == 0 || fatsz == 0 {
        return FS_UNKNOWN;
    }
    let rootsec = (u64::from(rootent) * 32).div_ceil(u64::from(bps));
    let first = u64::from(rsvd) + u64::from(nfats) * u64::from(fatsz) + rootsec;
    if first >= u64::from(tot) {
        return FS_UNKNOWN;
    }
    let ncl = (u64::from(tot) - first) / u64::from(spc);
    if ncl < 4085 {
        FS_FAT12
    } else if ncl < 65525 {
        FS_FAT16
    } else {
        FS_FAT32
    }
}

/// `vol_probe_bytes`: the volume size in bytes that a boot sector of type
/// `fs` (not FS_UNKNOWN) claims; u64::MAX if out of range.
pub fn vol_probe_bytes(b: &[u8], fs: i32) -> u64 {
    if fs == FS_EXFAT {
        let len = rd64(&b[72..]);
        let sh = b[108];
        return if sh > 12 || len > u64::MAX >> sh {
            u64::MAX
        } else {
            len << sh
        };
    }
    let tot = if rd16(&b[19..]) != 0 {
        u32::from(rd16(&b[19..]))
    } else {
        rd32(&b[32..])
    };
    u64::from(tot) * u64::from(rd16(&b[11..]))
}

/// `boot_parse`: pure: reads nothing but the sector (4096 bytes). The
/// loaders still check the rest (fat_load, exfat_load) and say what is wrong.
pub fn boot_parse(_sec0: &[u8]) -> Boot {
    todo!("U2")
}

/// `fat1_dirty`: FAT16/32: whether a FAT[1] entry has its "clean shutdown"
/// bit cleared.
pub fn fat1_dirty(_fs: i32, _fat1: u32) -> bool {
    todo!("U2")
}

// ------------------------------------------------------------------
// FAT access
// ------------------------------------------------------------------

/// `fat_get`: FAT entry of cluster `c` (in memory).
pub fn fat_get(_v: &Vol, _c: u32) -> u32 {
    todo!("U2")
}

/// `fat_set`: set FAT entry `c` to `val` in memory and mark its sector(s)
/// dirty.
pub fn fat_set(_v: &mut Vol, _c: u32, _val: u32) {
    todo!("U2")
}

/// `fat_entry_clean`: entry c's FAT sector(s) need no flush: a commit has
/// just written them.
pub fn fat_entry_clean(_v: &mut Vol, _c: u32) {
    todo!("U2")
}

/// `fat_is_eoc`: is `val` an end-of-chain mark?
pub fn fat_is_eoc(_v: &Vol, _val: u32) -> bool {
    todo!("U2")
}

/// `fat_eoc`: the end-of-chain value of this FAT type.
pub fn fat_eoc(_v: &Vol) -> u32 {
    todo!("U2")
}

/// `fat_bad`: the bad-cluster value of this FAT type.
pub fn fat_bad(_v: &Vol) -> u32 {
    todo!("U2")
}

/// `fat_flush`: write dirty FAT sectors, the active copy first, then the
/// mirrors. 0 or -1 (said).
pub fn fat_flush(_v: &mut Vol) -> i32 {
    todo!("U2")
}

/// `fat_flush_mirrors_first`: the mirrors, a barrier, then the active copy
/// (to mark the volume clean). 0 or -1.
pub fn fat_flush_mirrors_first(_v: &mut Vol) -> i32 {
    todo!("U2")
}

/// `fat_read_copy`: read FAT copy `copy` (fat_mem bytes) into `buf`. 0 or -1.
pub fn fat_read_copy(_v: &mut Vol, _copy: u32, _buf: &mut [u8]) -> i32 {
    todo!("U2")
}

// ------------------------------------------------------------------
// Allocation
// ------------------------------------------------------------------

/// `vol_alloc`: mark cluster `c` allocated (busy, and the exFAT bitmap).
pub fn vol_alloc(_v: &mut Vol, _c: u32) {
    todo!("U2")
}

/// `vol_release`: mark cluster `c` free; its FAT entry is zeroed (exFAT too).
pub fn vol_release(_v: &mut Vol, _c: u32) {
    todo!("U2")
}

/// `fat_link_run`: link clusters first..first+n-1 into one chain that ends
/// in `next` (in memory, like fat_set).
pub fn fat_link_run(_v: &mut Vol, _first: u32, _n: u32, _next: u32) {
    todo!("U2")
}

/// `vol_free_extents`: release the clusters of extents no file owns any more.
pub fn vol_free_extents(_v: &mut Vol, _e: &[Extent]) {
    todo!("U2")
}

/// `vol_flush`: the FAT and (exFAT) the bitmap to disk. 0 or -1.
pub fn vol_flush(_v: &mut Vol) -> i32 {
    todo!("U2")
}

/// `vol_set_dirty`: set or clear the volume's dirty mark. 0 or -1.
pub fn vol_set_dirty(_v: &mut Vol, _dirty: bool) -> i32 {
    todo!("U2")
}

/// `vol_dirty_mark_written`: did the mark vol_set_dirty(v, true) writes
/// reach the disk? Only that mark (FAT12 without a state byte: false);
/// true if it cannot be read.
pub fn vol_dirty_mark_written(_v: &mut Vol) -> bool {
    todo!("U2")
}

/// `vol_mark_clean`: end of a run: mark the volume clean, unless it was
/// dirty before the run (--force): then it stays dirty. 0 or -1.
pub fn vol_mark_clean(_v: &mut Vol, _was_dirty: bool) -> i32 {
    todo!("U2")
}

/// `vol_free_count`: free clusters.
pub fn vol_free_count(_v: &Vol) -> u32 {
    todo!("U2")
}

// ------------------------------------------------------------------
// Nodes and extents
// ------------------------------------------------------------------

/// `node_new`: a new node (type N_*) under `parent`; its index.
pub fn node_new(_v: &mut Vol, _parent: u32, _ntype: u8, _name: Option<&str>) -> u32 {
    todo!("U2")
}

/// `is_journal_file`: our own recovery journal file (root folder,
/// JOURNAL_FILE_NAME, any case)?
pub fn is_journal_file(_parent: u32, _name: Option<&str>, _isdir: bool) -> bool {
    todo!("U2")
}

/// `is_journal_attr`: its directory entry's attributes (system, neither a
/// folder nor a label)? A user's file of that name lacks them.
pub fn is_journal_attr(_attr: u16) -> bool {
    todo!("U2")
}

/// `node_append`: add clusters pstart..pstart+len-1 at the end of the node,
/// merging with its last extent when adjacent.
pub fn node_append(_n: &mut Node, _pstart: u32, _len: u32) {
    todo!("U2")
}

/// `node_cluster_at`: physical cluster of logical cluster `lidx`, 0 if none.
pub fn node_cluster_at(_n: &Node, _lidx: u32) -> u32 {
    todo!("U2")
}

/// `node_find_extent`: index of the extent holding logical cluster `lidx`,
/// -1 if none.
pub fn node_find_extent(_n: &Node, _lidx: u32) -> i32 {
    todo!("U2")
}

/// `node_replace`: logical clusters [lidx, lidx+cnt) now live at
/// [dst, dst+cnt).
pub fn node_replace(_n: &mut Node, _lidx: u32, _cnt: u32, _dst: u32) {
    todo!("U2")
}

/// `node_path`: "/a/b" of node `ni` ("/" for the root), sanitized for display.
pub fn node_path(_v: &Vol, _ni: u32) -> String {
    todo!("U2")
}

/// `node_dir_disk_off`: byte offset `off` within node `ni`'s data ->
/// filesystem offset in `*out`. 0, or -1 past its end.
pub fn node_dir_disk_off(_v: &Vol, _ni: u32, _off: u64, _out: &mut u64) -> i32 {
    todo!("U2")
}

/// `node_read_data`: all of node `ni`'s clusters (or the fixed root) into
/// `buf` (its length is C's *len). 0, or -1 (said).
pub fn node_read_data(_v: &mut Vol, _ni: u32, _buf: &mut Vec<u8>) -> i32 {
    todo!("U2")
}

/// `vol_find_path`: 0 = found (`*out`), -1 = not found; names match as in
/// vol_child_named.
pub fn vol_find_path(_v: &Vol, _path: &str, _out: &mut u32) -> i32 {
    todo!("U2")
}

/// `vol_child_named`: the first child of `dir` that `keep` accepts whose
/// name is `s` (`u` the same in UTF-16, or empty), ignoring case like the
/// file system does (exFAT: its up-case table), or OWNER_NONE; only if none
/// matches that way: the platform's wider rule, plat_names_equal.
pub fn vol_child_named(_v: &Vol, _dir: u32, _s: &str, _u: &[u16], _keep: fn(&Node) -> bool) -> u32 {
    todo!("U2")
}

/// `walk_chain`: follow the FAT chain from `first` into node `ni`'s extents.
/// `expect`: the exact number of clusters (0: a folder's, up to what its
/// format allows). `what` names it in errors; None = silent. 0 or -1.
/// (C passes the node itself; it is always one of `v.nodes`.)
pub fn walk_chain(_v: &mut Vol, _first: u32, _expect: u32, _ni: u32, _what: Option<&str>) -> i32 {
    todo!("U2")
}

/// `vol_claim`: record node `ni` as owner of its clusters; -1 (said) if one
/// is outside the volume or cross-linked.
pub fn vol_claim(_v: &mut Vol, _ni: u32) -> i32 {
    todo!("U2")
}

/// `vol_claim_dir`: claim a folder's clusters while the tree loads; -1
/// (said) if one is already claimed (a loop).
pub fn vol_claim_dir(_v: &mut Vol, _ni: u32, _what: &str) -> i32 {
    todo!("U2")
}

// ------------------------------------------------------------------
// Open
// ------------------------------------------------------------------

/// `vol_open`: load the volume on `v.d` (set by Vol::new). Errors are
/// "inconsistent" unless they say otherwise; a dirty volume is refused
/// without `force`. 0, or -1 (said; the model is freed, `v.d` kept).
pub fn vol_open(_v: &mut Vol, _force: bool) -> i32 {
    todo!("U2")
}

/// `vol_close`: free the model. Everything but the disk goes back to
/// `Vol::new`'s state (C zeroed the struct, disk pointer included).
pub fn vol_close(v: &mut Vol) {
    let d = std::mem::take(&mut v.d);
    *v = Vol::new(d);
}

// ------------------------------------------------------------------
// Commits
// ------------------------------------------------------------------

/// `commit_add_span`: add a span (len = before.len() = after.len()) to `c`;
/// -1 (said, "internal") past MAX_SPANS.
pub fn commit_add_span(_c: &mut Commit, _off: u64, _before: &[u8], _after: &[u8]) -> i32 {
    todo!("U2")
}

/// `dir_patch`: prepare a commit rewriting bytes [off, off+len) of folder
/// `dir`: `f` changes the bytes in place (C: patch_fn and its ctx); one span
/// per run of changed sectors adjacent on disk. 0 or -1.
pub fn dir_patch(
    _v: &mut Vol,
    _dir: u32,
    _off: u64,
    _len: usize,
    _f: &mut dyn FnMut(&Vol, &mut [u8]),
    _c: &mut Commit,
) -> i32 {
    todo!("U2")
}

/// `commit_free`: forget the spans.
pub fn commit_free(_c: &mut Commit) {
    todo!("U2")
}

/// `step_commit`: the end of every journaled step: once its record is in
/// the journal, what it wrote (FAT, bitmap, the data in `vc`) reaches the
/// media and is read back, then `c` is written. MV_OK; MV_ERR or MV_STOPPED:
/// nothing visible, undo it; MV_FATAL: the commit write failed (recover).
pub fn step_commit(_v: &mut Vol, _c: &Commit, _vc: &[VChunk]) -> i32 {
    todo!("U2")
}

/// `dirent_prepare`: prepare changing node `ni`'s first cluster to `first`
/// (and exFAT's NoFatChain) in its directory entry. 0 or -1 (said if the
/// entry changed under us).
pub fn dirent_prepare(
    _v: &mut Vol,
    _ni: u32,
    _first: u32,
    _nofatchain: bool,
    _c: &mut Commit,
) -> i32 {
    todo!("U2")
}

/// `fatlink_prepare`: prepare changing FAT entry `cl` to `val` in every FAT
/// copy we write. 0 or -1.
pub fn fatlink_prepare(_v: &mut Vol, _cl: u32, _val: u32, _c: &mut Commit) -> i32 {
    todo!("U2")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fat_boot(spc: u8, rootent: u16, tot: u32, fatsz: u32) -> Vec<u8> {
        let mut b = vec![0u8; 4096];
        b[0] = 0xEB;
        b[510] = 0x55;
        b[511] = 0xAA;
        b[11..13].copy_from_slice(&512u16.to_le_bytes());
        b[13] = spc;
        b[14..16].copy_from_slice(&1u16.to_le_bytes());
        b[16] = 2;
        b[17..19].copy_from_slice(&rootent.to_le_bytes());
        b[32..36].copy_from_slice(&tot.to_le_bytes());
        b[36..40].copy_from_slice(&fatsz.to_le_bytes());
        b
    }

    #[test]
    fn probe_tells_fat_types_by_cluster_count() {
        // 4084 clusters is FAT12, 4085 FAT16, 65525 FAT32 (Microsoft's rule)
        let first = 1 + 2 + 32; // reserved + 2 FATs of 1 sector + 512 root entries
        assert_eq!(vol_probe(&fat_boot(1, 512, first + 4084, 1)), FS_FAT12);
        assert_eq!(vol_probe(&fat_boot(1, 512, first + 4085, 1)), FS_FAT16);
        assert_eq!(vol_probe(&fat_boot(1, 512, first + 65525, 1)), FS_FAT32);
        // nonsense geometry is not FAT
        let mut bad_bps = fat_boot(1, 512, 10000, 1);
        bad_bps[11..13].copy_from_slice(&500u16.to_le_bytes());
        assert_eq!(vol_probe(&bad_bps), FS_UNKNOWN);
        assert_eq!(vol_probe(&fat_boot(3, 512, 10000, 1)), FS_UNKNOWN);
        assert_eq!(vol_probe(&fat_boot(1, 512, 30, 1)), FS_UNKNOWN);
        let mut ntfs = fat_boot(1, 512, 10000, 1);
        ntfs[3..11].copy_from_slice(b"NTFS    ");
        assert_eq!(vol_probe(&ntfs), FS_UNKNOWN);
    }

    #[test]
    fn probe_bytes_refuses_overflowing_exfat_sizes() {
        let mut b = vec![0u8; 4096];
        b[3..11].copy_from_slice(b"EXFAT   ");
        b[72..80].copy_from_slice(&1000u64.to_le_bytes());
        b[108] = 9;
        assert_eq!(vol_probe(&b), FS_EXFAT);
        assert_eq!(vol_probe_bytes(&b, FS_EXFAT), 1000 << 9);
        b[108] = 13; // sectors above 4096 bytes
        assert_eq!(vol_probe_bytes(&b, FS_EXFAT), u64::MAX);
        b[108] = 12;
        b[72..80].copy_from_slice(&u64::MAX.to_le_bytes());
        assert_eq!(vol_probe_bytes(&b, FS_EXFAT), u64::MAX);
        let f = fat_boot(1, 512, 70000, 1);
        assert_eq!(vol_probe_bytes(&f, FS_FAT32), 70000 * 512);
    }

    #[test]
    fn vol_close_keeps_the_disk() {
        let mut d = Disk::default();
        d.spec = "img".into();
        let mut v = Vol::new(d);
        v.ncl = 9;
        v.nodes.push(Node::default());
        vol_close(&mut v);
        assert_eq!(v.d.spec, "img");
        assert_eq!(v.ncl, 0);
        assert!(v.nodes.is_empty());
    }
}
