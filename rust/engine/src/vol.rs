//! vol.c: in-memory filesystem model shared by FAT32, exFAT and NTFS: FAT
//! and allocation bitmap caches, files as extent lists, cluster ownership
//! and the commits that make each change atomic.
//!
//! A `Vol` owns its `Disk` (`d`), its journal (`j`) and the defrag totals
//! (`stats`).

use crate::defrag::{verify_chunks, DfStats, MvRun, VChunk, MV_ERR, MV_FATAL, MV_OK};
use crate::disk::{disk_read, disk_read_quiet, disk_sync, disk_write, Disk};
use crate::errmsg;
use crate::exfat::{exfat_load, exfat_patch_first, exfat_set_dirty};
use crate::fat::{fat_load, fat_patch_first, fat_set_dirty, fat_update_fsinfo};
use crate::journal::{Journal, JOURNAL_FILE_NAME};
use crate::ntfs::{ntfs_check_use, ntfs_dirty, ntfs_load, ntfs_set_dirty, Nt};
use crate::out::{errcode, errcode_scope};
use crate::plat;
use crate::util::{
    bit_clr, bit_get, bit_set, rd16, rd32, rd64, sanitize_display, until_nul, utf8_to_utf16, wr32,
    AlignedBuf, Owners,
};

// ------------------------------------------------------------------
// Constants (xfdefrag.h)
// ------------------------------------------------------------------

/// `enum fstype` (`v.fs`, `Boot::fs`).
pub const FS_UNKNOWN: i32 = 0;
pub const FS_FAT12: i32 = 1;
pub const FS_FAT16: i32 = 2;
pub const FS_FAT32: i32 = 3;
pub const FS_EXFAT: i32 = 4;
pub const FS_NTFS: i32 = 5;

/// FAT[1]: set = clean (FAT32).
pub const FAT32_CLEAN_BIT: u32 = 0x0800_0000;
/// FAT boot sector state byte (after the drive number).
const BOOT_STATE_DIRTY: u8 = 0x01;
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
/// NTFS: only moved whole, to a place that is entirely free: a sparse or
/// compressed file, or one whose list of runs has no room to grow.
pub const NF_WHOLE: u8 = 0x04;
/// Chosen for processing (--file).
pub const NF_SELECTED: u8 = 0x08;
/// defrag: defragmented in this run; do not disturb.
pub const NF_PINNED: u8 = 0x10;
/// NTFS: its list of runs did not fit when it was going to be moved; no other
/// file counts on it leaving its place.
pub const NF_STUCK: u8 = 0x20;

/// C `sizeof v->label`: the most bytes of a label, with its NUL.
pub const LABEL_SZ: usize = 96;

/// Cluster without an owner (`Vol::owner`).
pub const OWNER_NONE: u32 = 0xFFFF_FFFF;

/// Most spans in one commit.
pub const MAX_SPANS: usize = 8;

macro_rules! repair_hint {
    () => {
        "macOS: Disk Utility > First Aid; Linux: fsck; NTFS: chkdsk in Windows"
    };
}

/// How to repair a volume.
pub const REPAIR_HINT: &str = repair_hint!();

/// The end of an error after "<what failed>; " (with errcode "io"); the
/// command then exits with 4.
pub const NEEDS_RECOVER: &str = "the volume needs repairing ('Repair now' in XFDefrag).\n";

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
    ").\n"
);

/// A write command that stops or is cancelled before touching the volume.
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
    /// The extents, in logical order (node_find_extent searches them).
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

/// `commit_t`: the spans of one step (at most MAX_SPANS).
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
    /// first cluster of the root folder
    pub root_cl: u32,
    pub heap: u64,
    pub fat_start: u64,
    pub fat_bytes: u64,
    pub vol_bytes: u64,
    /// 0 on a FAT volume without an extended boot record
    pub serial: u32,
    /// exFAT VolumeFlags, or the FAT state byte Linux sets
    pub marked_dirty: bool,
    /// NTFS: offsets of $MFT and of its copy, $MFTMirr, and bytes per record
    pub mft: u64,
    pub mirr: u64,
    pub rec: u32,
}

/// `vol_t`: the volume in memory, owner of its disk, journal and defrag
/// totals.
#[derive(Debug, Default)]
pub struct Vol {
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

    // FAT (FAT32 and exFAT)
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
    /// how many of those are free, only held for a file (copy --start)
    pub held: u32,

    // allocation bitmap (exFAT and NTFS)
    pub bmp: Vec<u8>,
    pub bmp_dirty: Vec<u8>,
    pub bmp_mem: u32,
    pub bmp_node: u32,

    /// exFAT up-case table, None until loaded (open_fs loads it right after
    /// vol_open; vol_child_named and exfat_name_hash use it).
    pub upcase: Option<Vec<u16>>,
    /// its N_SYS node; 0 = none on the volume
    pub upcase_node: u32,
    /// its TableChecksum
    pub upcase_sum: u32,

    /// FAT32 FSInfo sector (0 = none)
    pub fsinfo_sec: u32,

    /// NTFS: its file records
    pub nt: Nt,

    // dirty-flag handling
    pub was_dirty: bool,

    /// the tree; node 0 is the root
    pub nodes: Vec<Node>,
    /// per cluster: node index or OWNER_NONE
    pub owner: Owners,

    // statistics
    pub nfiles: u32,
    pub ndirs: u32,
    pub nlost: u32,
    pub nbad: u32,

    /// The run's journal while one is open.
    pub j: Option<Journal>,
    /// Defrag totals while defrag runs.
    pub stats: Option<DfStats>,
    /// what `place` is moving into the free part of the window
    pub round: Vec<MvRun>,
    /// data copy buffer (defrag)
    pub iobuf: AlignedBuf,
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
// Probing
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
        return FS_NTFS;
    }
    match fat_heap(b) {
        None => FS_UNKNOWN,
        Some((_, ncl)) if ncl < 4085 => FS_FAT12,
        Some((_, ncl)) if ncl < 65525 => FS_FAT16,
        Some(_) => FS_FAT32,
    }
}

/// A FAT BPB count: the 16-bit field at `at16`, or when it is 0 the 32-bit
/// one at `at32` (total sectors: 19/32; sectors per FAT: 22/36).
fn bpb_count(b: &[u8], at16: usize, at32: usize) -> u32 {
    match rd16(&b[at16..]) {
        0 => rd32(&b[at32..]),
        n => u32::from(n),
    }
}

/// The first data sector and the cluster count of a FAT boot sector, which
/// sets its FAT type (Microsoft's rule); None if the BPB makes no sense.
fn fat_heap(b: &[u8]) -> Option<(u64, u64)> {
    let bps = rd16(&b[11..]);
    let spc = b[13];
    let rsvd = rd16(&b[14..]);
    let nfats = b[16];
    if !(512..=4096).contains(&bps) || (bps & (bps - 1)) != 0 {
        return None;
    }
    if spc == 0 || (spc & (spc - 1)) != 0 || rsvd == 0 || nfats == 0 {
        return None;
    }
    let rootent = u32::from(rd16(&b[17..]));
    let tot = bpb_count(b, 19, 32);
    let fatsz = bpb_count(b, 22, 36);
    if tot == 0 || fatsz == 0 {
        return None;
    }
    let rootsec = (u64::from(rootent) * 32).div_ceil(u64::from(bps));
    let first = u64::from(rsvd) + u64::from(nfats) * u64::from(fatsz) + rootsec;
    if first >= u64::from(tot) {
        return None;
    }
    Some((first, (u64::from(tot) - first) / u64::from(spc)))
}

/// FAT12 and FAT16 are no longer handled (v1.5, ADR-016): says so with
/// errcode "old_fat" and returns true for them, false for anything else.
/// A FAT32 layout with too few clusters is FAT16 by count but refused as
/// v1.3 did, with "unsupported". `b` is the volume's boot sector.
pub fn old_fat_refused(spec: &str, b: &[u8]) -> bool {
    let fs = vol_probe(b);
    if fs != FS_FAT12 && fs != FS_FAT16 {
        return false;
    }
    if rd16(&b[17..]) == 0 && rd16(&b[22..]) == 0 {
        // laid out as FAT32, too few clusters for it: v1.3 refused it so
        errcode("unsupported");
        errmsg!(
            "FAT32 volume with only {} clusters (FAT32 needs at least 65525); this layout is \
             not supported\n",
            fat_heap(b).map_or(0, |(_, ncl)| ncl)
        );
        return true;
    }
    errcode("old_fat");
    errmsg!(
        "{}: this is a {} volume; XFDefrag does not handle FAT12 or FAT16 since version 1.5 \
         (XFDefrag 1.4 still does)\n",
        spec,
        if fs == FS_FAT12 { "FAT12" } else { "FAT16" }
    );
    true
}

/// `old_fat_refused` for the volume `disk_select_partition` picked, before
/// anything else reads it. A boot sector that cannot be read is left to
/// `vol_open`, which reports it.
pub fn disk_old_fat_refused(d: &mut Disk) -> bool {
    if d.fs != FS_FAT12 && d.fs != FS_FAT16 {
        return false;
    }
    let mut b = AlignedBuf::new(4096);
    disk_read_quiet(d, 0, b.as_mut_slice()).is_ok() && old_fat_refused(&d.spec, b.as_slice())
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
    if fs == FS_NTFS {
        // the last sector, with the copy of the boot sector, is not counted
        return (rd64(&b[40..]).saturating_add(1)).saturating_mul(u64::from(rd16(&b[11..])));
    }
    u64::from(bpb_count(b, 19, 32)) * u64::from(rd16(&b[11..]))
}

/// The NTFS part of `boot_parse`; None if a value makes no sense or is not
/// supported.
fn ntfs_boot(b: &[u8]) -> Option<Boot> {
    let ss = u32::from(rd16(&b[11..]));
    // up to 128 sectors, or a power of two as a negative number
    let spc = match b[13] {
        n @ 1..=0x80 => u32::from(n),
        n @ 0xF4.. => 1 << (256 - u32::from(n)),
        _ => return None,
    };
    let sectors = rd64(&b[40..]);
    if !(512..=4096).contains(&ss) || !ss.is_power_of_two() || !spc.is_power_of_two() {
        return None;
    }
    let cs = ss.checked_mul(spc).filter(|&cs| cs <= 2 << 20)?;
    let rec = match b[64] as i8 {
        n @ -12..=-9 => 1u32 << -n,
        n @ 1.. => cs.checked_mul(n as u32)?,
        _ => return None,
    };
    let ncl = u32::try_from(sectors / u64::from(spc)).ok()?;
    let (mft, mirr) = (rd64(&b[48..]), rd64(&b[56..]));
    let inside = |l: u64| l != 0 && l < u64::from(ncl);
    if !(1024..=4096).contains(&rec) || !rec.is_power_of_two() || ncl > u32::MAX - 16 {
        return None;
    }
    (inside(mft) && inside(mirr)).then(|| Boot {
        fs: FS_NTFS,
        ss,
        cs,
        ncl,
        nfats: 1,
        vol_bytes: vol_probe_bytes(b, FS_NTFS),
        serial: rd32(&b[72..]),
        mft: mft * u64::from(cs),
        mirr: mirr * u64::from(cs),
        rec,
        ..Boot::default()
    })
}

/// `boot_parse`: pure: reads nothing but the sector (4096 bytes). The
/// loaders still check the rest (fat_load, exfat_load) and say what is wrong.
pub fn boot_parse(b: &[u8]) -> Boot {
    let mut g = Boot {
        fs: vol_probe(b),
        nfats: 1,
        ..Boot::default()
    };
    if g.fs == FS_EXFAT && (b[108] < 9 || b[108] > 12 || b[109] > 25 - b[108]) {
        g.fs = FS_UNKNOWN; // exfat_load says why
    }
    if g.fs == FS_UNKNOWN || g.fs == FS_FAT12 || g.fs == FS_FAT16 {
        return g; // FAT12/16: old_fat_refused
    }
    if g.fs == FS_NTFS {
        // ntfs_load says that something is wrong
        return ntfs_boot(b).unwrap_or(Boot {
            fs: FS_UNKNOWN,
            ..g
        });
    }
    if g.fs == FS_EXFAT {
        g.ss = 1u32 << b[108];
        g.fat_start = u64::from(rd32(&b[80..])) * u64::from(g.ss);
        g.fat_bytes = u64::from(rd32(&b[84..])) * u64::from(g.ss);
        g.vol_bytes = vol_probe_bytes(b, g.fs);
        g.ncl = rd32(&b[92..]);
        g.cs = g.ss << b[109];
        g.heap = u64::from(rd32(&b[88..])) * u64::from(g.ss);
        g.root_cl = rd32(&b[96..]);
        g.serial = rd32(&b[100..]);
        g.marked_dirty = rd16(&b[106..]) & EXFAT_VOLFLAG_DIRTY != 0;
        return g;
    }
    // vol_probe said FAT32, so fat_heap makes sense of the BPB
    let Some((first, ncl)) = fat_heap(b) else {
        return g;
    };
    let ss = u32::from(rd16(&b[11..]));
    g.ss = ss;
    g.ncl = ncl as u32;
    g.cs = ss * u32::from(b[13]);
    g.heap = first * u64::from(ss);
    g.fat_start = u64::from(rd16(&b[14..])) * u64::from(ss);
    g.fat_bytes = u64::from(bpb_count(b, 22, 36)) * u64::from(ss);
    g.vol_bytes = vol_probe_bytes(b, g.fs);
    g.nfats = u32::from(b[16]);
    if (rd16(&b[40..]) & 0x80) != 0 {
        g.active = u32::from(rd16(&b[40..]) & 0x0F);
        g.one_fat = true;
    }
    g.root_cl = rd32(&b[44..]);
    let ext = &b[64..];
    if ext[2] == 0x29 || ext[2] == 0x28 {
        g.serial = rd32(&ext[3..]);
        g.marked_dirty = ext[1] & BOOT_STATE_DIRTY != 0;
    }
    g
}

/// `fat1_dirty`: FAT32: whether a FAT[1] entry has its "clean shutdown"
/// bit cleared.
pub fn fat1_dirty(fs: i32, f1: u32) -> bool {
    fs == FS_FAT32 && f1 & FAT32_CLEAN_BIT == 0
}

// ------------------------------------------------------------------
// FAT access
// ------------------------------------------------------------------

/// `fat_get`: FAT entry of cluster `c` (in memory). NTFS has no FAT: it only
/// tells the clusters marked bad.
pub fn fat_get(v: &Vol, c: u32) -> u32 {
    let f = &v.fat;
    match v.fs {
        FS_EXFAT => rd32(&f[c as usize * 4..]),
        FS_FAT32 => rd32(&f[c as usize * 4..]) & 0x0FFF_FFFF,
        FS_NTFS if v.nt.bad.binary_search(&c).is_ok() => fat_bad(v),
        _ => 0,
    }
}

/// `fat_mark`: the FAT sector holding entry `c` is (not) dirty. Entries are
/// 4 bytes at a multiple of 4: none straddles two sectors.
fn fat_mark(v: &mut Vol, c: u32, dirty: u8) {
    if v.fs == FS_NTFS {
        return; // no FAT
    }
    v.fat_dirty[c as usize * 4 / v.ss as usize] = dirty;
}

/// `fat_entry_clean`: entry c's FAT sector needs no flush: a commit has
/// just written it.
pub fn fat_entry_clean(v: &mut Vol, c: u32) {
    fat_mark(v, c, 0);
}

/// `fat_set`: set FAT entry `c` to `val` in memory and mark its sector
/// dirty. Nothing on NTFS, which has no FAT.
pub fn fat_set(v: &mut Vol, c: u32, val: u32) {
    if v.fs == FS_NTFS {
        return;
    }
    let off = c as usize * 4;
    let f = &mut v.fat;
    match v.fs {
        FS_EXFAT => wr32(&mut f[off..], val),
        FS_FAT32 => {
            let x = (rd32(&f[off..]) & 0xF000_0000) | (val & 0x0FFF_FFFF);
            wr32(&mut f[off..], x);
        }
        _ => {}
    }
    fat_mark(v, c, 1);
}

/// `fat_is_eoc`: is `x` an end-of-chain mark?
fn fat_is_eoc(v: &Vol, x: u32) -> bool {
    match v.fs {
        FS_EXFAT => x >= 0xFFFF_FFF8,
        _ => x >= 0x0FFF_FFF8,
    }
}

/// `fat_eoc`: the end-of-chain value of this FAT type.
pub fn fat_eoc(v: &Vol) -> u32 {
    match v.fs {
        FS_EXFAT => 0xFFFF_FFFF,
        _ => 0x0FFF_FFFF,
    }
}

/// `fat_bad`: the bad-cluster value of this FAT type.
pub fn fat_bad(v: &Vol) -> u32 {
    match v.fs {
        FS_EXFAT => 0xFFFF_FFF7,
        _ => 0x0FFF_FFF7,
    }
}

/// `fat_write_dirty`: write dirty FAT sectors to the active copy and/or the
/// mirrors (in that order), and forget that they are dirty when `done`.
fn fat_write_dirty(v: &mut Vol, active: bool, mirrors: bool, done: bool) -> i32 {
    let nsec = v.fat_mem / v.ss;
    let ss = v.ss as usize;
    let mut s = 0u32;
    while s < nsec {
        if v.fat_dirty[s as usize] == 0 {
            s += 1;
            continue;
        }
        let mut e = s;
        while e < nsec && v.fat_dirty[e as usize] != 0 {
            e += 1;
        }
        for k in 0..v.nfats {
            let copy = (v.fat_active + k) % v.nfats;
            let skip = if copy == v.fat_active {
                !active
            } else {
                !mirrors || !v.fat_mirror
            };
            if skip {
                continue;
            }
            let off = v.fat_off
                + u64::from(copy) * u64::from(v.fat_bytes)
                + u64::from(s) * u64::from(v.ss);
            if disk_write(&mut v.d, off, &v.fat[s as usize * ss..e as usize * ss]) < 0 {
                return -1;
            }
        }
        if done {
            v.fat_dirty[s as usize..e as usize].fill(0);
        }
        s = e;
    }
    0
}

/// `fat_flush`: write dirty FAT sectors, the active copy first, then the
/// mirrors, so a crash in between leaves the active FAT ahead (recovery
/// copies it over the mirrors). 0 or -1 (reported).
pub fn fat_flush(v: &mut Vol) -> i32 {
    fat_write_dirty(v, true, true, true)
}

/// `fat_flush_mirrors_first`: the mirrors, a barrier, then the active copy
/// (to mark the volume clean: however a crash cuts it, the active FAT
/// either still says "dirty" or every copy is written). 0 or -1.
pub fn fat_flush_mirrors_first(v: &mut Vol) -> i32 {
    if v.fat_mirror
        && v.nfats > 1
        && (fat_write_dirty(v, false, true, false) < 0 || disk_sync(&mut v.d) < 0)
    {
        return -1;
    }
    fat_write_dirty(v, true, false, true)
}

/// `fat_read_copy`: read FAT copy `copy` (fat_mem bytes) into `buf`. 0 or -1.
pub fn fat_read_copy(v: &mut Vol, copy: u32, buf: &mut [u8]) -> i32 {
    let off = v.fat_off + u64::from(copy) * u64::from(v.fat_bytes);
    disk_read(&mut v.d, off, &mut buf[..v.fat_mem as usize])
}

// ------------------------------------------------------------------
// Allocation
// ------------------------------------------------------------------

/// `bmp_mark`: the bitmap sector holding bit `idx` is dirty.
fn bmp_mark(v: &mut Vol, idx: u32) {
    v.bmp_dirty[((idx / 8) / v.ss) as usize] = 1;
}

/// Whether the volume has a map of the clusters in use (`bmp`).
fn has_bitmap(v: &Vol) -> bool {
    v.fs == FS_EXFAT || v.fs == FS_NTFS
}

/// `vol_alloc`: mark cluster `c` allocated (busy, and the volume's bitmap).
pub fn vol_alloc(v: &mut Vol, c: u32) {
    bit_set(&mut v.busy, u64::from(c - 2));
    if has_bitmap(v) {
        let i = c - 2;
        v.bmp[(i / 8) as usize] |= 1u8 << (i % 8);
        bmp_mark(v, i);
    }
}

/// `vol_release`: mark cluster `c` free. Its FAT entry is zeroed for exFAT
/// too (harmless, and keeps the FAT tidy for tools that look at it).
pub fn vol_release(v: &mut Vol, c: u32) {
    bit_clr(&mut v.busy, u64::from(c - 2));
    fat_set(v, c, 0);
    if has_bitmap(v) {
        let i = c - 2;
        v.bmp[(i / 8) as usize] &= !(1u8 << (i % 8));
        bmp_mark(v, i);
    }
}

/// `fat_link_run`: link clusters first..first+n-1 into one chain that ends
/// in `next` (in memory, like fat_set).
pub fn fat_link_run(v: &mut Vol, first: u32, n: u32, next: u32) {
    for k in 0..n {
        fat_set(v, first + k, if k + 1 < n { first + k + 1 } else { next });
    }
}

/// `vol_free_extents`: release the clusters of extents no file owns any more.
pub fn vol_free_extents(v: &mut Vol, e: &[Extent]) {
    for x in e {
        v.owner
            .fill(x.pstart as usize - 2, x.len as usize, OWNER_NONE);
        for k in 0..x.len {
            vol_release(v, x.pstart + k);
        }
    }
}

/// `bmp_flush`: write the dirty sectors of the allocation bitmap,
/// coalescing those adjacent on disk.
fn bmp_flush(v: &mut Vol) -> i32 {
    let nsec = v.bmp_mem / v.ss;
    let ss = v.ss as usize;
    let mut s = 0u32;
    while s < nsec {
        if v.bmp_dirty[s as usize] == 0 {
            s += 1;
            continue;
        }
        // coalesce sectors that are adjacent on disk
        let mut off = 0u64;
        if node_dir_disk_off(v, v.bmp_node, u64::from(s) * u64::from(v.ss), &mut off) < 0 {
            return -1;
        }
        let mut e = s + 1;
        while e < nsec && v.bmp_dirty[e as usize] != 0 {
            let mut o2 = 0u64;
            if node_dir_disk_off(v, v.bmp_node, u64::from(e) * u64::from(v.ss), &mut o2) < 0
                || o2 != off + u64::from(e - s) * u64::from(v.ss)
            {
                break;
            }
            e += 1;
        }
        if disk_write(&mut v.d, off, &v.bmp[s as usize * ss..e as usize * ss]) < 0 {
            return -1;
        }
        v.bmp_dirty[s as usize..e as usize].fill(0);
        s = e;
    }
    0
}

/// `vol_flush`: the FAT and the bitmap, whichever the volume has, to disk. 0 or -1.
pub fn vol_flush(v: &mut Vol) -> i32 {
    if fat_flush(v) < 0 {
        return -1;
    }
    if has_bitmap(v) && bmp_flush(v) < 0 {
        return -1;
    }
    0
}

/// `vol_set_dirty`: set or clear the volume's dirty mark. 0 or -1.
pub fn vol_set_dirty(v: &mut Vol, dirty: bool) -> i32 {
    if v.fs == FS_NTFS {
        let g = v.nt.g();
        ntfs_set_dirty(&mut v.d, &g, dirty)
    } else if v.fs == FS_EXFAT {
        exfat_set_dirty(v, dirty)
    } else {
        fat_set_dirty(v, dirty)
    }
}

/// `vol_dirty_mark_written`: did the mark vol_set_dirty(v, true) writes
/// reach the disk? Only that mark; true if it cannot be read.
pub fn vol_dirty_mark_written(v: &mut Vol) -> bool {
    if v.fs == FS_NTFS {
        let g = v.nt.g();
        return ntfs_dirty(&mut v.d, &g);
    }
    let mut b = AlignedBuf::new(v.ss as usize);
    let b = b.as_mut_slice();
    let mut dirty = true;
    if v.fs == FS_FAT32 {
        // FAT[1] of the active copy
        let off = v.fat_off + u64::from(v.fat_active) * u64::from(v.fat_bytes);
        if disk_read(&mut v.d, off, b) == 0 {
            dirty = fat1_dirty(v.fs, rd32(&b[4..]));
        }
    } else if disk_read(&mut v.d, 0, b) == 0 {
        // the boot sector
        dirty = (rd16(&b[106..]) & EXFAT_VOLFLAG_DIRTY) != 0;
    }
    dirty
}

/// `vol_mark_clean`: end of a run: mark the volume clean, unless it was
/// dirty before the run (--force): then it stays dirty. 0 or -1.
pub fn vol_mark_clean(v: &mut Vol, was_dirty: bool) -> i32 {
    if !was_dirty {
        return vol_set_dirty(v, false);
    }
    if v.fs == FS_FAT32 {
        fat_update_fsinfo(v); // free count still matters
    }
    0
}

/// `vol_free_count`: free clusters.
pub fn vol_free_count(v: &Vol) -> u32 {
    let words = (v.ncl as usize).div_ceil(64);
    let used: u32 = v.busy[..words].iter().map(|w| w.count_ones()).sum();
    v.ncl - used
}

// ------------------------------------------------------------------
// Nodes and extents
// ------------------------------------------------------------------

/// `node_new`: a new node (type N_*) under `parent`; its index. The name is
/// kept up to a NUL, as C's xstrdup did.
pub fn node_new(v: &mut Vol, parent: u32, ntype: u8, name: Option<&str>) -> u32 {
    v.nodes.push(Node {
        parent,
        ntype,
        name: name.map(|s| until_nul(s).to_string()),
        ..Node::default()
    });
    v.nnodes() - 1
}

/// `is_journal_file`: our own recovery journal file (root folder,
/// JOURNAL_FILE_NAME, any case)?
pub fn is_journal_file(parent: u32, name: Option<&str>, isdir: bool) -> bool {
    parent == 0
        && !isdir
        && name.is_some_and(|n| until_nul(n).eq_ignore_ascii_case(JOURNAL_FILE_NAME))
}

/// `is_journal_attr`: its directory entry's attributes, as
/// journal_file_setup writes them: system, and neither a folder nor a
/// label. A user's file of that name lacks them.
pub fn is_journal_attr(attr: u16) -> bool {
    (attr & (ATTR_DIR | ATTR_LABEL | ATTR_SYSTEM)) == ATTR_SYSTEM
}

/// `node_append`: add clusters pstart..pstart+len-1 at the end of the node,
/// merging with its last extent when adjacent.
pub fn node_append(n: &mut Node, pstart: u32, len: u32) {
    if len == 0 {
        return;
    }
    match n.ext.last_mut() {
        Some(last) if last.pstart.wrapping_add(last.len) == pstart => last.len += len,
        _ => n.ext.push(Extent {
            lstart: n.nclusters,
            pstart,
            len,
        }),
    }
    n.nclusters += len;
}

/// `node_find_extent`: index of the extent holding logical cluster `lidx`,
/// -1 if none.
pub fn node_find_extent(n: &Node, lidx: u32) -> i32 {
    use std::cmp::Ordering;
    n.ext
        .binary_search_by(|e| {
            if lidx < e.lstart {
                Ordering::Greater
            } else if lidx >= e.lstart.wrapping_add(e.len) {
                Ordering::Less
            } else {
                Ordering::Equal
            }
        })
        .map_or(-1, |i| i as i32)
}

/// `node_cluster_at`: physical cluster of logical cluster `lidx`, 0 if none.
pub fn node_cluster_at(n: &Node, lidx: u32) -> u32 {
    let i = node_find_extent(n, lidx);
    if i < 0 {
        return 0;
    }
    let e = &n.ext[i as usize];
    e.pstart + (lidx - e.lstart)
}

/// `push_merge`: append an extent, merging it with the last one when both
/// its logical and physical clusters follow on.
fn push_merge(a: &mut Vec<Extent>, l: u32, p: u32, len: u32) {
    if len == 0 {
        return;
    }
    if let Some(last) = a.last_mut() {
        if last.lstart.wrapping_add(last.len) == l && last.pstart.wrapping_add(last.len) == p {
            last.len += len;
            return;
        }
    }
    a.push(Extent {
        lstart: l,
        pstart: p,
        len,
    });
}

/// `node_replace`: logical clusters [lidx, lidx+cnt) now live at
/// [dst, dst+cnt).
pub fn node_replace(n: &mut Node, lidx: u32, cnt: u32, dst: u32) {
    let end = lidx + cnt;
    let mut ne: Vec<Extent> = Vec::with_capacity(n.ext.len() + 3);
    let mut placed = false;
    for e in &n.ext {
        let es = e.lstart;
        let ee = e.lstart + e.len;
        if es < lidx {
            push_merge(&mut ne, es, e.pstart, ee.min(lidx) - es);
        }
        if !placed && ee > lidx {
            push_merge(&mut ne, lidx, dst, cnt);
            placed = true;
        }
        if ee > end {
            let s = es.max(end);
            push_merge(&mut ne, s, e.pstart + (s - es), ee - s);
        }
    }
    if !placed {
        push_merge(&mut ne, lidx, dst, cnt);
    }
    n.ext = ne;
}

/// `node_path`: "/a/b" of node `ni` ("/" for the root), sanitized for
/// display; at most 256 levels, as the C.
pub fn node_path(v: &Vol, ni: u32) -> String {
    let mut parts: Vec<&str> = Vec::new();
    let mut cur = ni;
    while cur != 0 && parts.len() < 256 {
        let n = &v.nodes[cur as usize];
        parts.push(n.name.as_deref().unwrap_or("?"));
        cur = n.parent;
    }
    let mut s = String::new();
    if parts.is_empty() {
        s.push('/');
    }
    for p in parts.iter().rev() {
        s.push('/');
        s.push_str(p);
    }
    sanitize_display(&mut s);
    s
}

/// `node_dir_disk_off`: byte offset `off` within node `ni`'s data ->
/// filesystem offset in `*out`. 0, or -1 past its end.
fn node_dir_disk_off(v: &Vol, ni: u32, off: u64, out: &mut u64) -> i32 {
    let n = &v.nodes[ni as usize];
    let li = off / u64::from(v.cs);
    if li >= u64::from(n.nclusters) {
        return -1;
    }
    *out = cl_off(v, node_cluster_at(n, li as u32)) + off % u64::from(v.cs);
    0
}

/// `node_read_data`: all of node `ni`'s clusters into `buf`. 0, or -1
/// (reported).
pub fn node_read_data(v: &mut Vol, ni: u32, buf: &mut Vec<u8>) -> i32 {
    let n = &v.nodes[ni as usize];
    let total = u64::from(n.nclusters) * u64::from(v.cs);
    let mut b = vec![0u8; total as usize];
    let cs = u64::from(v.cs);
    for i in 0..v.nodes[ni as usize].ext.len() {
        let e = v.nodes[ni as usize].ext[i];
        let at = (u64::from(e.lstart) * cs) as usize;
        let len = (u64::from(e.len) * cs) as usize;
        let off = cl_off(v, e.pstart);
        if disk_read(&mut v.d, off, &mut b[at..at + len]) < 0 {
            return -1;
        }
    }
    *buf = b;
    0
}

/// `name_eq`: FAT and exFAT names are case-insensitive. Fast path: ASCII
/// case folding; other names go to plat_names_equal, which on macOS also
/// ignores Unicode composition (it hands out "é" as "e" + accent).
fn name_eq(a: &str, b: &str) -> bool {
    if !(a.is_ascii() && b.is_ascii()) {
        return plat::plat_names_equal(a, b);
    }
    a.eq_ignore_ascii_case(b)
}

/// `upcase_names_equal`: exFAT: does `name` equal `u` under the volume's
/// up-case table (loaded)?
fn upcase_names_equal(up: &[u16], name: &str, u: &[u16]) -> bool {
    let w = utf8_to_utf16(name, 600);
    if w.len() != u.len() {
        return false;
    }
    w.iter()
        .zip(u)
        .all(|(&x, &y)| up[usize::from(x)] == up[usize::from(y)])
}

/// `vol_child_named`: the first child of `dir` that `keep` accepts whose
/// name is `s` (`u` the same in UTF-16, or empty), ignoring case like the
/// file system does (exFAT: its up-case table), or OWNER_NONE; only if none
/// matches that way: the platform's wider rule, plat_names_equal.
pub fn vol_child_named(v: &Vol, dir: u32, s: &str, u: &[u16], keep: fn(&Node) -> bool) -> u32 {
    // pass 0: the file system's own rule, which keeps names that differ
    // only in Unicode composition apart; pass 1: name_eq, for names macOS
    // hands out decomposed
    for pass in 0..2 {
        for i in 1..v.nnodes() {
            let n = &v.nodes[i as usize];
            let Some(name) = n.name.as_deref() else {
                continue;
            };
            if n.parent != dir || !keep(n) {
                continue;
            }
            let eq = if pass != 0 {
                name_eq(s, name)
            } else if v.fs != FS_EXFAT {
                s.eq_ignore_ascii_case(name)
            } else {
                match v.upcase.as_deref() {
                    Some(up) if !u.is_empty() => upcase_names_equal(up, name, u),
                    _ => false,
                }
            };
            if eq {
                return i;
            }
        }
    }
    OWNER_NONE
}

/// Folders and files (not the root or system objects).
fn file_or_dir(n: &Node) -> bool {
    n.ntype == N_DIR || n.ntype == N_FILE
}

/// `vol_find_path`: 0 = found (`*out`), -1 = not found; names match as in
/// vol_child_named.
pub fn vol_find_path(v: &Vol, path: &str, out: &mut u32) -> i32 {
    let path = until_nul(path);
    let mut cur = 0u32;
    let mut p = path;
    while !p.is_empty() {
        p = p.trim_start_matches('/');
        if p.is_empty() {
            break;
        }
        let l = p.find('/').unwrap_or(p.len());
        let seg = &p[..l];
        let mut u: Vec<u16> = Vec::new();
        if v.fs == FS_EXFAT && l < 2048 {
            u = utf8_to_utf16(seg, 600);
        }
        let found = vol_child_named(v, cur, seg, &u, file_or_dir);
        if found == OWNER_NONE {
            return -1;
        }
        cur = found;
        p = &p[l..];
    }
    *out = cur;
    0
}

/// `walk_chain`: follow the FAT chain from `first` into node `ni`'s extents.
/// `expect`: the exact number of clusters (0: a folder's, any number up to
/// the most its format allows, so that a chain looped or linked into a
/// large file stops early). `what` names it in errors; None = silent. 0 or
/// -1.
pub fn walk_chain(v: &mut Vol, first: u32, expect: u32, ni: u32, what: Option<&str>) -> i32 {
    let mut c = first;
    let mut count: u32 = 0;
    let dir_max = (if v.fs == FS_EXFAT {
        EXFAT_DIR_MAX
    } else {
        FAT_DIR_MAX
    }) / u64::from(v.cs);
    loop {
        if !cl_valid(v, c) {
            if let Some(w) = what {
                errmsg!("{}: invalid cluster number {} in its cluster chain\n", w, c);
            }
            return -1;
        }
        count += 1;
        if count > v.ncl || (expect != 0 && count > expect) {
            if let Some(w) = what {
                errmsg!(
                    "{}: cluster chain is longer than expected{}\n",
                    w,
                    if expect != 0 {
                        " (larger than the file size)"
                    } else {
                        " (loop?)"
                    }
                );
            }
            return -1;
        }
        if expect == 0 && u64::from(count) > dir_max {
            if let Some(w) = what {
                errmsg!(
                    "{}: folder is larger than {} allows; repair the volume first\n",
                    w,
                    if v.fs == FS_EXFAT { "exFAT" } else { "FAT" }
                );
            }
            return -1;
        }
        node_append(&mut v.nodes[ni as usize], c, 1);
        let nx = fat_get(v, c);
        if fat_is_eoc(v, nx) {
            break;
        }
        if nx == fat_bad(v) || nx < 2 {
            if let Some(w) = what {
                errmsg!(
                    "{}: cluster chain contains a {} cluster\n",
                    w,
                    if nx < 2 { "free" } else { "bad" }
                );
            }
            return -1;
        }
        c = nx;
    }
    if expect != 0 && count != expect {
        if let Some(w) = what {
            errmsg!(
                "{}: cluster chain is shorter than the file size ({} of {} clusters)\n",
                w,
                count,
                expect
            );
        }
        return -1;
    }
    0
}

/// `vol_claim`: record node `ni` as owner of its clusters; -1 (reported) if one
/// is outside the volume or cross-linked.
fn vol_claim(v: &mut Vol, ni: u32) -> i32 {
    for i in 0..v.nodes[ni as usize].ext.len() {
        let e = v.nodes[ni as usize].ext[i];
        for k in 0..e.len {
            let c = e.pstart.wrapping_add(k);
            if !cl_valid(v, c) {
                let p = node_path(v, ni);
                errmsg!("{}: cluster {} is outside the volume\n", p, c);
                return -1;
            }
            let o = v.owner[(c - 2) as usize];
            // on NTFS, not even twice in the same file; walk_chain looks at
            // that on the others
            if o != OWNER_NONE && (o != ni || v.fs == FS_NTFS) {
                let p1 = node_path(v, ni);
                let p2 = node_path(v, o);
                errmsg!(
                    "cross-linked cluster {} is used by both {} and {}\n",
                    c,
                    p1,
                    p2
                );
                return -1;
            }
        }
        v.owner.fill(e.pstart as usize - 2, e.len as usize, ni);
    }
    0
}

/// `vol_claim_dir`: while the tree loads, a folder's clusters are claimed
/// as soon as its chain is known: folders never share clusters in a sound
/// volume, so one already claimed means a folder is (directly or not) its
/// own sub-folder, or cross-linked with another. Stop there instead of
/// reading the same folders over and over. -1 (reported) then.
pub fn vol_claim_dir(v: &mut Vol, ni: u32, what: &str) -> i32 {
    for i in 0..v.nodes[ni as usize].ext.len() {
        let e = v.nodes[ni as usize].ext[i];
        for k in 0..e.len {
            let c = e.pstart + k;
            if v.owner[(c - 2) as usize] != OWNER_NONE {
                errmsg!(
                    "{}: folder structure loops back on itself (cross-linked folders); repair \
                     the volume first\n",
                    what
                );
                return -1;
            }
            v.owner[(c - 2) as usize] = ni;
        }
    }
    0
}

// ------------------------------------------------------------------
// Open
// ------------------------------------------------------------------

/// `vol_open`: load the volume on `v.d` (set by Vol::new). Errors are
/// "inconsistent" unless they say otherwise; a dirty volume is refused
/// without `force`. 0, or -1 (reported; the model is freed, `v.d` kept).
pub fn vol_open(v: &mut Vol, force: bool) -> i32 {
    let prev = errcode_scope(Some("inconsistent"));
    let r = vol_load(v, force);
    errcode_scope(prev);
    r
}

/// `vol_load`: vol_open without the errcode scope.
fn vol_load(v: &mut Vol, force: bool) -> i32 {
    vol_close(v);
    let mut b = AlignedBuf::new(4096);
    if disk_read(&mut v.d, 0, b.as_mut_slice()) < 0 {
        return -1;
    }
    let b = b.as_slice();
    let fs = vol_probe(b);
    let r = if fs == FS_EXFAT {
        exfat_load(v, b)
    } else if fs == FS_FAT32 {
        fat_load(v, b)
    } else if fs == FS_NTFS {
        ntfs_load(v, b)
    } else if old_fat_refused(&v.d.spec, b) {
        -1
    } else {
        errcode("not_fat");
        errmsg!("{}: no FAT, exFAT or NTFS filesystem found\n", v.d.spec);
        -1
    };
    if r < 0 || vol_check(v, force) < 0 {
        vol_close(v); // free what the failed load allocated
        return -1;
    }
    0
}

/// The end of vol_load: ownership, allocation marks and the dirty mark.
fn vol_check(v: &mut Vol, force: bool) -> i32 {
    // Ownership: every cluster belongs to at most one object...
    for i in 0..v.nnodes() {
        if vol_claim(v, i) < 0 {
            return -1;
        }
    }
    // ...and every owned cluster must be marked allocated.
    if v.fs == FS_NTFS {
        if ntfs_check_use(v) < 0 {
            return -1;
        }
    } else if fat_check_use(v) < 0 {
        return -1;
    }
    if v.was_dirty && !force {
        errcode("dirty");
        crate::out::errmsg_str(DIRTY_REFUSED);
        return -1;
    }
    0
}

/// Every cluster of a FAT32 or exFAT volume: marked as its owner needs, lost
/// or bad. 0 or -1 (reported).
fn fat_check_use(v: &mut Vol) -> i32 {
    let bad = fat_bad(v);
    for c in 2..v.ncl.wrapping_add(2) {
        let o = v.owner[(c - 2) as usize];
        let busy = cl_busy(v, c);
        let allocated = if has_bitmap(v) {
            (v.bmp[((c - 2) / 8) as usize] >> ((c - 2) % 8)) & 1 != 0
        } else {
            fat_get(v, c) != 0
        };
        if o != OWNER_NONE && !allocated {
            let p = node_path(v, o);
            errmsg!("{} uses cluster {}, which is marked free\n", p, c);
            return -1;
        }
        if o != OWNER_NONE && fat_get(v, c) == bad && v.nodes[o as usize].flags & NF_NOFATCHAIN == 0
        {
            let p = node_path(v, o);
            errmsg!("{} uses cluster {}, which is marked bad\n", p, c);
            return -1;
        }
        if busy && o == OWNER_NONE {
            if fat_get(v, c) == bad {
                v.nbad += 1;
            } else {
                v.nlost += 1;
            }
        }
    }
    0
}

/// `vol_close`: free the model. Everything but the disk goes back to
/// `Vol::new`'s state.
pub fn vol_close(v: &mut Vol) {
    let d = std::mem::take(&mut v.d);
    *v = Vol::new(d);
}

// ------------------------------------------------------------------
// Commits
// ------------------------------------------------------------------

/// `commit_add_span`: add a span (len = before.len() = after.len()) to `c`;
/// -1 (reported, "internal") past MAX_SPANS.
pub fn commit_add_span(c: &mut Commit, off: u64, before: &[u8], after: &[u8]) -> i32 {
    if c.s.len() >= MAX_SPANS {
        errmsg!("internal: too many changes in one step\n");
        return -1;
    }
    let len = before.len();
    c.s.push(Span {
        off,
        len: len as u32,
        before: before.to_vec(),
        after: after[..len].to_vec(),
    });
    0
}

/// `dir_patch`: prepare a commit rewriting bytes [off, off+len) of folder
/// `dir`: `f` changes the bytes in place; one span per run of changed
/// sectors adjacent on disk. 0 or -1.
pub fn dir_patch(
    v: &mut Vol,
    dir: u32,
    off: u64,
    len: usize,
    f: &mut dyn FnMut(&Vol, &mut [u8]),
    c: &mut Commit,
) -> i32 {
    let ss = u64::from(v.ss);
    let s0 = off / ss;
    let s1 = off.wrapping_add(len as u64).wrapping_sub(1) / ss;
    let nsec = s1.wrapping_sub(s0).wrapping_add(1) as u32;
    if nsec as usize > MAX_SPANS {
        return -1;
    }
    let ssz = v.ss as usize;
    let mut offs = [0u64; MAX_SPANS];
    let mut buf = vec![0u8; nsec as usize * ssz];
    for k in 0..nsec as usize {
        if node_dir_disk_off(v, dir, (s0 + k as u64) * ss, &mut offs[k]) < 0
            || disk_read(&mut v.d, offs[k], &mut buf[k * ssz..(k + 1) * ssz]) < 0
        {
            return -1;
        }
    }
    let mut nb = buf.clone();
    let at = (off - s0 * ss) as usize;
    f(v, &mut nb[at..at + len]);
    let nsec = nsec as usize;
    let mut k = 0;
    while k < nsec {
        if buf[k * ssz..(k + 1) * ssz] == nb[k * ssz..(k + 1) * ssz] {
            k += 1;
            continue;
        }
        let mut e = k + 1;
        while e < nsec
            && offs[e] == offs[k] + (e - k) as u64 * ss
            && buf[e * ssz..(e + 1) * ssz] != nb[e * ssz..(e + 1) * ssz]
        {
            e += 1;
        }
        if commit_add_span(c, offs[k], &buf[k * ssz..e * ssz], &nb[k * ssz..e * ssz]) < 0 {
            return -1;
        }
        k = e;
    }
    0
}

/// `commit_free`: forget the spans.
pub fn commit_free(c: &mut Commit) {
    c.s.clear();
}

/// `commit_write`: write the spans' new bytes.
fn commit_write(v: &mut Vol, c: &Commit) -> i32 {
    for s in &c.s {
        if disk_write(&mut v.d, s.off, &s.after[..s.len as usize]) < 0 {
            return -1;
        }
    }
    0
}

/// `step_commit`: the end of every journaled step: once its record is in
/// the journal, what it wrote (FAT, bitmap, the data in `vc`) reaches the
/// media and is read back, then `c` is written. MV_OK; MV_ERR or MV_STOPPED:
/// nothing visible, undo it; MV_FATAL: the commit write failed (recover).
pub fn step_commit(v: &mut Vol, c: &Commit, vc: &[VChunk]) -> i32 {
    if vol_flush(v) < 0 || disk_sync(&mut v.d) < 0 {
        return MV_ERR;
    }
    if !vc.is_empty() {
        let rc = verify_chunks(v, vc);
        if rc != MV_OK {
            return rc;
        }
    }
    if commit_write(v, c) < 0 || disk_sync(&mut v.d) < 0 {
        return MV_FATAL;
    }
    MV_OK
}

/// `dirent_prepare`: prepare changing node `ni`'s first cluster to `first`
/// (and exFAT's NoFatChain) in its directory entry. 0 or -1 (reported if the
/// entry changed under us).
pub fn dirent_prepare(v: &mut Vol, ni: u32, first: u32, nofatchain: bool, c: &mut Commit) -> i32 {
    let n = &v.nodes[ni as usize];
    let ex = v.fs == FS_EXFAT;
    let mut f = FirstFix {
        cur: n.ext.first().map_or(0, |e| e.pstart),
        first,
        nofatchain,
        changed: false,
    };
    let (parent, entry_off) = (n.parent, n.entry_off);
    let len = if ex { 32 * usize::from(n.nentries) } else { 32 };
    let mut patch = |_: &Vol, b: &mut [u8]| {
        if ex {
            exfat_patch_first(b, &mut f);
        } else {
            fat_patch_first(b, &mut f);
        }
    };
    if dir_patch(v, parent, entry_off, len, &mut patch, c) < 0 {
        return -1;
    }
    if f.changed {
        let p = node_path(v, ni);
        errmsg!("{}: directory entry changed unexpectedly; aborting\n", p);
        return -1;
    }
    0
}

/// `fatlink_prepare`: prepare changing FAT entry `cl` to `val` in every FAT
/// copy we write. 0 or -1.
pub fn fatlink_prepare(v: &mut Vol, cl: u32, val: u32, c: &mut Commit) -> i32 {
    // the one FAT sector holding the entry (see fat_mark)
    let ss = v.ss as usize;
    let s = cl as usize * 4 / ss;
    let at = s * ss;
    let dirty = v.fat_dirty[s];
    let old = fat_get(v, cl);
    let before = v.fat[at..at + ss].to_vec();
    fat_set(v, cl, val);
    let after = v.fat[at..at + ss].to_vec();
    fat_set(v, cl, old);
    v.fat_dirty[s] = dirty;
    let mut r = 0;
    let mut k = 0;
    while k < v.nfats && r == 0 {
        let copy = (v.fat_active + k) % v.nfats;
        k += 1;
        if !v.fat_mirror && copy != v.fat_active {
            continue;
        }
        let off = v.fat_off + u64::from(copy) * u64::from(v.fat_bytes) + at as u64;
        r = commit_add_span(c, off, &before, &after);
    }
    r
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
        assert_eq!(vol_probe(&ntfs), FS_NTFS);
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

/// U2 tests: what the rest of the engine builds on. The images built here
/// are small hand-made ones; `image_tests` checks real mkfs/mkimg images
/// against tests/fsinspect.py and the C v1.3 (ignored: external tools).
#[cfg(test)]
mod u2_tests {
    use super::*;
    use crate::defrag::{defrag_run, DfOpts};
    use crate::exfat::{exfat_name_hash, exfat_set_checksum};
    use crate::fat::{sfn_checksum, LFN_POS};
    use crate::out::{install, uninstall, with_run, Run};
    use crate::report::ui_live_begin;
    use crate::util::{wr16, wr64};
    use serde_json::Value;
    use std::fs::{File, OpenOptions};
    use std::io::Write;
    use std::path::{Path, PathBuf};

    /// The events this thread's run emitted.
    fn events() -> Vec<Value> {
        uninstall().unwrap_or_default().events()
    }

    // ---------------------------------------------------------------
    // boot_parse
    // ---------------------------------------------------------------

    fn fat_common(bps: u16, spc: u8, rsvd: u16, nf: u8, rootent: u16) -> Vec<u8> {
        let mut b = vec![0u8; 4096];
        b[0] = 0xEB;
        b[510] = 0x55;
        b[511] = 0xAA;
        wr16(&mut b[11..], bps);
        b[13] = spc;
        wr16(&mut b[14..], rsvd);
        b[16] = nf;
        wr16(&mut b[17..], rootent);
        b
    }

    // boot_parse reads where everything is from the boot sector alone.
    // The loaders build on it, and so does 'recover', which cannot trust
    // anything past the boot sector after a cut: a wrong offset there
    // writes the wrong sectors, and a missed dirty mark throws a journal
    // away.
    #[test]
    fn boot_parse_finds_the_layout_and_dirty_marks() {
        // FAT12 and FAT16 are only told apart by their cluster count (for
        // old_fat_refused): nothing else is taken from their boot sector
        let mut b = fat_common(512, 4, 1, 2, 512);
        wr32(&mut b[32..], 65536);
        wr16(&mut b[22..], 64);
        let old = |fs| Boot {
            fs,
            nfats: 1,
            ..Boot::default()
        };
        assert_eq!(boot_parse(&b), old(FS_FAT16));
        let mut b = fat_common(512, 1, 1, 2, 224);
        wr16(&mut b[19..], 4096);
        wr16(&mut b[22..], 12);
        assert_eq!(boot_parse(&b), old(FS_FAT12));

        // FAT32 with mirroring off: only the active copy is read and
        // marked, and the root folder is a cluster chain, not a fixed area
        let mut b = fat_common(512, 1, 32, 2, 0);
        wr32(&mut b[32..], 200_000);
        wr32(&mut b[36..], 1024);
        wr16(&mut b[40..], 0x81);
        wr32(&mut b[44..], 2);
        b[66] = 0x29;
        wr32(&mut b[67..], 77);
        let g = boot_parse(&b);
        assert_eq!(g.fs, FS_FAT32);
        assert!(g.one_fat && g.active == 1 && g.nfats == 2);
        assert_eq!((g.root_cl, g.serial), (2, 77));
        assert_eq!((g.heap, g.ncl), ((32 + 2048) * 512, 200_000 - 2080));
        assert_eq!((g.fat_start, g.fat_bytes), (32 * 512, 1024 * 512));
        assert!(!g.marked_dirty);
        // the state byte Linux sets while mounted counts as dirty: a
        // journal is never thrown away on a volume someone is using
        b[65] = BOOT_STATE_DIRTY;
        assert!(boot_parse(&b).marked_dirty);

        // exFAT: sizes are powers of two given as shifts
        let mut b = vec![0u8; 4096];
        b[3..11].copy_from_slice(b"EXFAT   ");
        wr64(&mut b[72..], 9000);
        wr32(&mut b[80..], 128);
        wr32(&mut b[84..], 64);
        wr32(&mut b[88..], 256);
        wr32(&mut b[92..], 1000);
        wr32(&mut b[96..], 4);
        wr32(&mut b[100..], 0xCAFE);
        wr16(&mut b[106..], EXFAT_VOLFLAG_DIRTY);
        b[108] = 9;
        b[109] = 3;
        let g = boot_parse(&b);
        assert_eq!((g.fs, g.ss, g.cs, g.nfats), (FS_EXFAT, 512, 4096, 1));
        assert_eq!(g.fat_start, 128 * 512);
        assert_eq!(g.heap, 256 * 512);
        assert_eq!(g.root_cl, 4);
        assert_eq!(g.vol_bytes, 9000 * 512);
        assert!(g.marked_dirty && g.serial == 0xCAFE);
        // a sector size past 4 KiB is not a boot sector to trust
        b[108] = 13;
        assert_eq!(boot_parse(&b).fs, FS_UNKNOWN);

        // FAT[1]'s clean-shutdown bit: only FAT32 has one
        assert!(
            fat1_dirty(FS_FAT32, 0x0FFF_FFFF & !FAT32_CLEAN_BIT)
                && !fat1_dirty(FS_FAT32, 0x0FFF_FFFF)
        );
        assert!(!fat1_dirty(FS_EXFAT, 0));
    }

    // ---------------------------------------------------------------
    // FAT entries
    // ---------------------------------------------------------------

    fn vol_with_fat(fs: i32, ncl: u32) -> Vol {
        let mut v = Vol {
            fs,
            ss: 512,
            ncl,
            ..Vol::default()
        };
        let bytes = 512 * 8;
        v.fat = vec![0u8; bytes];
        v.fat_mem = bytes as u32;
        v.fat_dirty = vec![0u8; 8];
        v
    }

    #[test]
    fn fat32_and_exfat_entries() {
        // FAT32: the top 4 bits are reserved and survive a set
        let mut v = vol_with_fat(FS_FAT32, 900);
        wr32(&mut v.fat[40..], 0xA000_0000);
        fat_set(&mut v, 10, 0xFFFF_FFFF);
        assert_eq!(rd32(&v.fat[40..]), 0xAFFF_FFFF);
        assert_eq!(fat_get(&v, 10), 0x0FFF_FFFF);
        assert!(fat_is_eoc(&v, 0x0FFF_FFF8) && !fat_is_eoc(&v, 0x0FFF_FFF7));
        assert_eq!((fat_eoc(&v), fat_bad(&v)), (0x0FFF_FFFF, 0x0FFF_FFF7));
        // entry 127 is the first sector's last: only that sector is dirty
        v.fat_dirty.fill(0);
        fat_set(&mut v, 127, 5);
        assert_eq!(v.fat_dirty[..2], [1, 0]);
        fat_entry_clean(&mut v, 127);
        assert_eq!(v.fat_dirty[0], 0);

        // exFAT: all 32 bits
        let mut v = vol_with_fat(FS_EXFAT, 900);
        fat_set(&mut v, 10, 0xFFFF_FFF7);
        assert_eq!(fat_get(&v, 10), 0xFFFF_FFF7);
        assert!(!fat_is_eoc(&v, 0xFFFF_FFF7) && fat_is_eoc(&v, 0xFFFF_FFF8));
        assert_eq!((fat_eoc(&v), fat_bad(&v)), (0xFFFF_FFFF, 0xFFFF_FFF7));
    }

    // fatlink_prepare must leave the FAT in memory as it found it (the
    // change goes to disk through the commit), dirty marks included.
    #[test]
    fn fatlink_prepare_changes_nothing_in_memory() {
        let mut v = vol_with_fat(FS_FAT32, 900);
        v.nfats = 2;
        v.fat_mirror = true;
        v.fat_bytes = 512 * 8;
        v.fat_off = 512;
        fat_set(&mut v, 7, 8);
        v.fat_dirty[0] = 0;
        let fat = v.fat.clone();
        let mut c = Commit::default();
        assert_eq!(fatlink_prepare(&mut v, 7, 0x0FFF_FFFF, &mut c), 0);
        assert_eq!(v.fat, fat);
        assert_eq!(v.fat_dirty[0], 0);
        // one span per FAT copy, the active one first
        assert_eq!(c.s.len(), 2);
        assert_eq!((c.s[0].off, c.s[1].off), (512, 512 + 4096));
        assert_eq!(c.s[0].before, fat[..512]);
        assert_eq!(rd32(&c.s[0].after[28..]), 0x0FFF_FFFF);
        // mirroring off (FAT32 with one active FAT): only that copy
        v.fat_mirror = false;
        v.fat_active = 1;
        let mut c = Commit::default();
        assert_eq!(fatlink_prepare(&mut v, 7, 0x0FFF_FFFF, &mut c), 0);
        assert_eq!(c.s.len(), 1);
        assert_eq!(c.s[0].off, 512 + 4096);
    }

    #[test]
    fn a_commit_holds_at_most_max_spans() {
        install(Run::default());
        let mut c = Commit::default();
        for i in 0..MAX_SPANS {
            assert_eq!(commit_add_span(&mut c, i as u64, &[1, 2], &[3, 4]), 0);
        }
        assert_eq!(commit_add_span(&mut c, 99, &[1], &[2]), -1);
        assert_eq!(c.s.len(), MAX_SPANS);
        assert_eq!(c.s[3].len, 2);
        let ev = events();
        assert_eq!(ev[0]["message"], "internal: too many changes in one step");
        commit_free(&mut c);
        assert!(c.s.is_empty());
    }

    // ---------------------------------------------------------------
    // Allocation
    // ---------------------------------------------------------------

    #[test]
    fn alloc_and_release_keep_busy_bitmap_and_fat_together() {
        let mut v = vol_with_fat(FS_EXFAT, 100);
        v.busy = vec![0u64; 2];
        v.bmp = vec![0u8; 512];
        v.bmp_dirty = vec![0u8; 1];
        v.owner = Owners::new(100, OWNER_NONE);
        assert_eq!(vol_free_count(&v), 100);
        vol_alloc(&mut v, 11); // bit 9
        assert!(cl_busy(&v, 11));
        assert_eq!(v.bmp[1], 0x02);
        assert_eq!(v.bmp_dirty[0], 1);
        assert_eq!(vol_free_count(&v), 99);
        fat_link_run(&mut v, 20, 3, 0xFFFF_FFFF);
        assert_eq!(
            [fat_get(&v, 20), fat_get(&v, 21), fat_get(&v, 22)],
            [21, 22, 0xFFFF_FFFF]
        );
        for c in 20..23 {
            vol_alloc(&mut v, c);
            v.owner[(c - 2) as usize] = 5;
        }
        vol_free_extents(
            &mut v,
            &[Extent {
                lstart: 0,
                pstart: 20,
                len: 3,
            }],
        );
        assert_eq!(fat_get(&v, 21), 0);
        assert_eq!(v.owner[19], OWNER_NONE);
        assert_eq!(vol_free_count(&v), 99);
        vol_release(&mut v, 11);
        assert_eq!(v.bmp[1], 0);
        assert_eq!(vol_free_count(&v), 100);
    }

    // ---------------------------------------------------------------
    // Extents
    // ---------------------------------------------------------------

    fn ext(n: &Node) -> Vec<(u32, u32, u32)> {
        n.ext.iter().map(|e| (e.lstart, e.pstart, e.len)).collect()
    }

    #[test]
    fn extents_merge_find_and_replace() {
        let mut n = Node::default();
        node_append(&mut n, 10, 2);
        node_append(&mut n, 12, 1); // follows on: merged
        node_append(&mut n, 50, 0); // nothing
        node_append(&mut n, 40, 3);
        assert_eq!(ext(&n), vec![(0, 10, 3), (3, 40, 3)]);
        assert_eq!(n.nclusters, 6);
        assert_eq!(node_find_extent(&n, 2), 0);
        assert_eq!(node_find_extent(&n, 3), 1);
        assert_eq!(node_find_extent(&n, 6), -1);
        assert_eq!(node_cluster_at(&n, 4), 41);
        assert_eq!(node_cluster_at(&n, 9), 0);
        // clusters 2..5 move to 100..103: split on both sides
        node_replace(&mut n, 2, 3, 100);
        assert_eq!(ext(&n), vec![(0, 10, 2), (2, 100, 3), (5, 42, 1)]);
        // moving the whole file next to nothing: one extent
        node_replace(&mut n, 0, 6, 200);
        assert_eq!(ext(&n), vec![(0, 200, 6)]);
        // a move that lands right after the previous piece merges with it
        let mut n = Node::default();
        node_append(&mut n, 10, 2);
        node_append(&mut n, 30, 2);
        node_replace(&mut n, 2, 2, 12);
        assert_eq!(ext(&n), vec![(0, 10, 4)]);
    }

    // ---------------------------------------------------------------
    // Names and paths
    // ---------------------------------------------------------------

    fn tree(fs: i32) -> Vol {
        let mut v = Vol {
            fs,
            ..Vol::default()
        };
        node_new(&mut v, 0, N_ROOT, None); // 0
        node_new(&mut v, 0, N_DIR, Some("Docs")); // 1
        node_new(&mut v, 1, N_FILE, Some("Café.TXT")); // 2
        node_new(&mut v, 1, N_FILE, Some("readme")); // 3
        node_new(&mut v, 0, N_SYS, Some("$UpCase")); // 4
        node_new(&mut v, 0, N_FILE, Some("bad\x1b[2Jname")); // 5
        node_new(&mut v, 0, N_FILE, Some("cut\0here")); // 6
        v
    }

    #[test]
    fn node_path_joins_names_and_neutralises_escapes() {
        let mut v = tree(FS_FAT32);
        assert_eq!(node_path(&v, 0), "/");
        assert_eq!(node_path(&v, 2), "/Docs/Café.TXT");
        // a name from the volume cannot drive the terminal
        assert_eq!(node_path(&v, 5), "/bad?[2Jname");
        // names end at a NUL, as C strings
        assert_eq!(v.nodes[6].name.as_deref(), Some("cut"));
        v.nodes[3].name = None;
        assert_eq!(node_path(&v, 3), "/Docs/?");
    }

    #[test]
    fn fat_paths_ignore_ascii_case_only() {
        let v = tree(FS_FAT32);
        let mut out = 0;
        assert_eq!(vol_find_path(&v, "/docs//CAFé.txt", &mut out), 0);
        assert_eq!(out, 2);
        assert_eq!(vol_find_path(&v, "DOCS/README/", &mut out), 0);
        assert_eq!(out, 3);
        assert_eq!(vol_find_path(&v, "/", &mut out), 0);
        assert_eq!(out, 0);
        // system objects are not files
        assert_eq!(vol_find_path(&v, "/$upcase", &mut out), -1);
        assert_eq!(vol_child_named(&v, 1, "README", &[], file_or_dir), 3);
        assert_eq!(
            vol_child_named(&v, 0, "readme", &[], file_or_dir),
            OWNER_NONE
        );
    }

    // exFAT compares names through the volume's up-case table, so "é"
    // and "É" are the same name there (and only there).
    #[test]
    fn exfat_paths_use_the_up_case_table() {
        let mut v = tree(FS_EXFAT);
        let mut up: Vec<u16> = (0..=u16::MAX).collect();
        for c in b'a'..=b'z' {
            up[usize::from(c)] = u16::from(c - 32);
        }
        up[0xE9] = 0xC9; // é -> É
        v.upcase = Some(up);
        let mut out = 0;
        assert_eq!(vol_find_path(&v, "/DOCS/CAFÉ.txt", &mut out), 0);
        assert_eq!(out, 2);
        assert_eq!(vol_find_path(&v, "/docs/README", &mut out), 0);
        assert_eq!(out, 3);
        // without the table nothing matches in the first pass; ASCII
        // names still do in the second (name_eq; other names go to
        // plat_names_equal there)
        v.upcase = None;
        assert_eq!(vol_find_path(&v, "/DOCS", &mut out), 0);
        assert_eq!(out, 1);
        // the name hash of the specification uses the same table
        v.upcase = Some((0..=u16::MAX).collect());
        let h = exfat_name_hash(&v, &utf8_to_utf16("ab", 600));
        // two code units, low byte then high byte, rotated right each time
        let mut e: u16 = 0;
        for b in [b'a', 0, b'b', 0] {
            e = (if e & 1 != 0 { 0x8000 } else { 0 }) + (e >> 1) + u16::from(b);
        }
        assert_eq!(h, e);
    }

    #[test]
    fn journal_file_is_ours_only_in_the_root_with_its_attributes() {
        assert!(is_journal_file(0, Some("xfdefrag.jnl"), false));
        assert!(!is_journal_file(1, Some("XFDEFRAG.JNL"), false));
        assert!(!is_journal_file(0, Some("XFDEFRAG.JNL"), true));
        assert!(!is_journal_file(0, None, false));
        assert!(is_journal_attr(ATTR_SYSTEM | ATTR_HIDDEN | ATTR_ARCHIVE));
        assert!(!is_journal_attr(ATTR_SYSTEM | ATTR_DIR));
        assert!(!is_journal_attr(ATTR_HIDDEN));
    }

    #[test]
    fn checksums_of_the_specifications() {
        // Microsoft FAT specification: the 8.3 name checksum
        let mut s: u8 = 0;
        for &c in b"FOO     BAR" {
            s = ((s & 1) << 7).wrapping_add(s >> 1).wrapping_add(c);
        }
        assert_eq!(sfn_checksum(b"FOO     BAR"), s);
        // exFAT SetChecksum skips its own two bytes
        let mut set = vec![0u8; 96];
        set[0] = 0x85;
        set[40] = 7;
        let c = exfat_set_checksum(&set);
        set[2] = 0x55;
        set[3] = 0xAA;
        assert_eq!(exfat_set_checksum(&set), c);
        set[41] = 1;
        assert_ne!(exfat_set_checksum(&set), c);
        assert_eq!(LFN_POS.len(), 13);
    }

    // ---------------------------------------------------------------
    // A small FAT32 volume made by hand
    // ---------------------------------------------------------------

    /// A temporary image, removed when dropped.
    pub(super) struct Img(pub(super) PathBuf);

    impl Drop for Img {
        fn drop(&mut self) {
            let _ = std::fs::remove_file(&self.0);
        }
    }

    pub(super) fn temp_img(tag: &str, bytes: &[u8]) -> Img {
        let p =
            std::env::temp_dir().join(format!("xfdefrag-u2-{}-{}.img", tag, std::process::id()));
        let mut f = File::create(&p).expect("create image");
        f.write_all(bytes).expect("write image");
        Img(p)
    }

    /// The image opened for writing, as disk_open would, without reading
    /// the environment's testing hooks.
    pub(super) fn disk_on(p: &Path) -> Disk {
        let f = OpenOptions::new()
            .read(true)
            .write(true)
            .open(p)
            .expect("open image");
        let mut d = Disk::default();
        d.size = f.metadata().map(|m| m.len()).unwrap_or(0);
        d.fd = Some(f);
        d.spec = p.display().to_string();
        d.path = d.spec.clone();
        d.writable = true;
        d
    }

    fn dirent(e: &mut [u8], sfn: &[u8; 11], attr: u8, fc: u16, size: u32) {
        e[..11].copy_from_slice(sfn);
        e[11] = attr;
        wr16(&mut e[26..], fc);
        wr32(&mut e[28..], size);
    }

    /// Where the hand-made FAT32 volume keeps things: 32 reserved
    /// sectors, two FATs of 512 sectors, then 65525 clusters (the fewest
    /// FAT32 may have) of one 512-byte sector.
    const F32_FAT: usize = 32 * 512;
    const F32_FAT_BYTES: usize = 512 * 512;
    const F32_HEAP: usize = F32_FAT + 2 * F32_FAT_BYTES;
    const F32_NCL: u32 = 65525;

    fn f32_cl(c: u32) -> usize {
        F32_HEAP + (c as usize - 2) * 512
    }

    /// FAT entry `c` = `x` in both FAT copies of a raw image.
    fn f32_set(img: &mut [u8], c: u32, x: u32) {
        for k in 0..2 {
            wr32(&mut img[F32_FAT + k * F32_FAT_BYTES + c as usize * 4..], x);
        }
    }

    /// The hand-made FAT32 volume:
    ///  /Café.txt  1100 bytes in clusters 2, 5, 6 (a long name)
    ///  /SUB       cluster 3, with A.TXT (cluster 4) and b.txt (empty, a
    ///             short name stored upper case with the lower-case flag)
    ///  cluster 9 allocated by nobody (lost), 10 marked bad, the root
    ///  folder in cluster 11 (16 entries)
    fn fat32_image() -> Vec<u8> {
        let mut img = vec![0u8; F32_HEAP + F32_NCL as usize * 512];
        let b = &mut img[..512];
        b[0] = 0xEB;
        b[3..11].copy_from_slice(b"MSDOS5.0");
        wr16(&mut b[11..], 512);
        b[13] = 1;
        wr16(&mut b[14..], 32);
        b[16] = 2;
        b[21] = 0xF8;
        wr32(&mut b[32..], (F32_HEAP / 512) as u32 + F32_NCL);
        wr32(&mut b[36..], (F32_FAT_BYTES / 512) as u32);
        wr32(&mut b[44..], 11);
        b[64] = 0x80;
        b[66] = 0x29;
        wr32(&mut b[67..], 0x1234_ABCD);
        b[71..82].copy_from_slice(b"BOOTLABEL  ");
        b[82..90].copy_from_slice(b"FAT32   ");
        b[510] = 0x55;
        b[511] = 0xAA;
        for (c, x) in [
            (0, 0x0FFF_FFF8),
            (1, 0x0FFF_FFFF),
            (2, 5),
            (5, 6),
            (6, 0x0FFF_FFFF),
            (3, 0x0FFF_FFFF),
            (4, 0x0FFF_FFFF),
            (9, 0x0FFF_FFFF),
            (10, 0x0FFF_FFF7),
            (11, 0x0FFF_FFFF),
        ] {
            f32_set(&mut img, c, x);
        }
        let root = &mut img[f32_cl(11)..f32_cl(12)];
        let sfn = *b"CAF~1   TXT";
        // the long name "Café.txt": one entry, NUL then 0xFFFF padding
        let name: Vec<u16> = "Café.txt".encode_utf16().collect();
        root[0] = 0x41;
        root[11] = 0x0F;
        root[13] = sfn_checksum(&sfn);
        for (i, &p) in LFN_POS.iter().enumerate() {
            let u = match i.cmp(&name.len()) {
                std::cmp::Ordering::Less => name[i],
                std::cmp::Ordering::Equal => 0,
                std::cmp::Ordering::Greater => 0xFFFF,
            };
            wr16(&mut root[p..], u);
        }
        dirent(&mut root[32..64], &sfn, 0x20, 2, 1100);
        dirent(&mut root[64..96], b"SUB        ", 0x10, 3, 0);
        dirent(&mut root[96..128], b"MYLABEL    ", 0x08, 0, 0);
        dirent(&mut root[128..160], b"\xE5ONE    TXT", 0x20, 7, 5);
        let sub = &mut img[f32_cl(3)..f32_cl(4)];
        dirent(&mut sub[..32], b".          ", 0x10, 3, 0);
        dirent(&mut sub[32..64], b"..         ", 0x10, 0, 0);
        dirent(&mut sub[64..96], b"A       TXT", 0x20, 4, 10);
        dirent(&mut sub[96..128], b"B       TXT", 0x20, 0, 0);
        sub[96 + 12] = 0x18; // base and extension in lower case
        img
    }

    /// (lstart, pstart, len) of each extent
    type Exts = Vec<(u32, u32, u32)>;

    fn paths(v: &Vol) -> Vec<(String, Exts)> {
        (1..v.nnodes())
            .map(|i| (node_path(v, i), ext(&v.nodes[i as usize])))
            .collect()
    }

    #[test]
    fn a_fat32_volume_loads_with_long_names_lost_and_bad_clusters() {
        install(Run::default());
        let img = temp_img("fat32", &fat32_image());
        let mut v = Vol::new(disk_on(&img.0));
        assert_eq!(vol_open(&mut v, false), 0);
        assert!(events().is_empty());
        assert_eq!((v.fs, v.fsname), (FS_FAT32, "FAT32"));
        // the root folder's label entry wins over the boot sector's copy
        assert_eq!(v.label, "MYLABEL");
        assert_eq!(
            (v.serial, v.ncl, v.cs, v.heap_off),
            (0x1234_ABCD, F32_NCL, 512, F32_HEAP as u64)
        );
        assert_eq!(
            (v.fat_off, v.fat_mem),
            (F32_FAT as u64, F32_FAT_BYTES as u32)
        );
        assert_eq!((v.nfiles, v.ndirs, v.nlost, v.nbad), (3, 1, 1, 1));
        assert!(!v.was_dirty);
        assert_eq!(ext(&v.nodes[0]), vec![(0, 11, 1)]);
        assert_eq!(
            paths(&v),
            vec![
                ("/Café.txt".to_string(), vec![(0, 2, 1), (1, 5, 2)]),
                ("/SUB".to_string(), vec![(0, 3, 1)]),
                ("/SUB/A.TXT".to_string(), vec![(0, 4, 1)]),
                ("/SUB/b.txt".to_string(), vec![]),
            ]
        );
        let cafe = &v.nodes[1];
        assert_eq!((cafe.nentries, cafe.entry_off, cafe.size), (2, 32, 1100));
        assert_eq!(cafe.flags, NF_MOVABLE);
        assert_eq!(v.owner[3], 1); // cluster 5
        assert_eq!(v.owner[7], OWNER_NONE); // lost cluster 9
        assert_eq!(vol_free_count(&v), F32_NCL - 8);
        let mut out = 0;
        assert_eq!(vol_find_path(&v, "/sub/B.TXT", &mut out), 0);
        assert_eq!(out, 4);
        assert_eq!(vol_find_path(&v, "/Café.txt", &mut out), 0);
        assert_eq!(out, 1);

        // a step: Café.txt's first cluster 2 -> 20, written by the commit
        let mut c = Commit::default();
        assert_eq!(dirent_prepare(&mut v, 1, 20, false, &mut c), 0);
        assert_eq!(fatlink_prepare(&mut v, 6, 0x0FFF_FFFF, &mut c), 0);
        assert_eq!(c.s.len(), 3);
        assert_eq!((c.s[0].off, c.s[0].len), (f32_cl(11) as u64, 512));
        assert_eq!(rd16(&c.s[0].after[32 + 26..]), 20);
        assert_eq!(step_commit(&mut v, &c, &[]), MV_OK);
        vol_close(&mut v);
        let disk = std::fs::read(&img.0).unwrap_or_default();
        assert_eq!(rd16(&disk[f32_cl(11) + 32 + 26..]), 20);
        // the entry is no longer the one the node was read from
        let mut d = Vol::new(disk_on(&img.0));
        assert_eq!(vol_open(&mut d, false), -1); // FAT[20] says free
        let ev = events();
        assert_eq!(ev[0]["code"], "inconsistent");
        assert_eq!(
            ev[0]["message"],
            "/Café.txt: cluster chain contains a free cluster"
        );
        assert!(d.nodes.is_empty());
    }

    // The dirty mark is what tells the next run (and fsck) that a run did
    // not end: setting it must reach the disk, a dirty volume is refused
    // without --force, and marking it clean removes the mark.
    #[test]
    fn the_live_map_shows_each_copy_while_it_is_made() {
        // Café.txt (2, 5-6) moved for real, its data read back to check it
        install(Run::default());
        let img = temp_img("live", &fat32_image());
        let mut v = Vol::new(disk_on(&img.0));
        assert_eq!(vol_open(&mut v, false), 0);
        v.verify = true;
        ui_live_begin(&v);
        with_run(|r| {
            // one square per cluster, for the first 20, and every event
            r.live.per = 1;
            r.live.ncells = 20;
            r.live.every = 0.0;
        });
        assert_eq!(defrag_run(&mut v, &DfOpts::default()), MV_OK);
        let f: Vec<Value> = events()
            .iter()
            .filter(|e| e["event"] == "progress")
            .map(|e| e["cells"].clone())
            .collect();
        // clusters 2 to 21: read (4), written (5) and then in use at the new
        // place (12-14), which is free until then. They are read back, and the
        // old ones become free
        assert_eq!(
            f[1..],
            [
                "21122003330000000000",
                "41122003330000000000",
                "21122003335000000000",
                "21144003331000000000",
                "21122003331550000000",
                "21122003334110000000",
                "21122003331440000000",
                "01100003331110000000",
            ]
        );
    }

    #[test]
    fn fat32_dirty_mark_is_fat1s_clean_bit() {
        install(Run::default());
        let img = temp_img("fat32dirty", &fat32_image());
        let mut v = Vol::new(disk_on(&img.0));
        assert_eq!(vol_open(&mut v, false), 0);
        assert!(!vol_dirty_mark_written(&mut v));
        assert_eq!(vol_set_dirty(&mut v, true), 0);
        assert!(vol_dirty_mark_written(&mut v));
        let disk = std::fs::read(&img.0).unwrap_or_default();
        for k in 0..2 {
            let f1 = rd32(&disk[F32_FAT + k * F32_FAT_BYTES + 4..]);
            assert_eq!(f1, 0x0FFF_FFFF & !FAT32_CLEAN_BIT, "FAT {k}");
        }
        assert_eq!(vol_open(&mut v, false), -1);
        let ev = events();
        assert_eq!(ev[0]["code"], "dirty");
        assert_eq!(ev[0]["message"], DIRTY_REFUSED.trim_end_matches('\n'));
        install(Run::default());
        assert_eq!(vol_open(&mut v, true), 0);
        assert!(v.was_dirty);
        assert_eq!(vol_mark_clean(&mut v, false), 0);
        assert!(!vol_dirty_mark_written(&mut v));
        assert!(std::fs::read(&img.0).unwrap_or_default() == fat32_image());
        assert!(events().is_empty());
    }

    #[test]
    fn broken_chains_are_reported_with_the_path() {
        let cases: [(u32, u32, &str); 4] = [
            (
                6,
                5,
                "/Café.txt: cluster chain is longer than expected (larger than the file size)",
            ),
            (5, 0, "/Café.txt: cluster chain contains a free cluster"),
            (
                5,
                0x0FFF_FFF7,
                "/Café.txt: cluster chain contains a bad cluster",
            ),
            (
                5,
                0x0FFF_FFFF,
                "/Café.txt: cluster chain is shorter than the file size (2 of 3 clusters)",
            ),
        ];
        for (c, x, want) in cases {
            install(Run::default());
            let mut raw = fat32_image();
            f32_set(&mut raw, c, x);
            let img = temp_img("chain", &raw);
            let mut v = Vol::new(disk_on(&img.0));
            assert_eq!(vol_open(&mut v, true), -1);
            let ev = events();
            assert_eq!(ev[0]["message"], want);
            assert_eq!(ev[0]["code"], "inconsistent");
        }
        // a folder whose chain loops back is stopped at the largest folder
        // FAT allows (65536 entries: 4096 clusters here)
        install(Run::default());
        let mut raw = fat32_image();
        f32_set(&mut raw, 3, 3);
        let img = temp_img("loop", &raw);
        let mut v = Vol::new(disk_on(&img.0));
        assert_eq!(vol_open(&mut v, true), -1);
        assert_eq!(
            events()[0]["message"],
            "/SUB: folder is larger than FAT allows; repair the volume first"
        );
        // FAT12/16: refused, not misread as FAT32
        for (spc, tot) in [(1u8, 4000u32), (1, 20000)] {
            install(Run::default());
            let mut raw = vec![0u8; tot as usize * 512];
            raw[0] = 0xEB;
            wr16(&mut raw[11..], 512);
            raw[13] = spc;
            wr16(&mut raw[14..], 1);
            raw[16] = 2;
            wr16(&mut raw[17..], 512);
            wr32(&mut raw[32..], tot);
            wr16(&mut raw[22..], 80);
            raw[510] = 0x55;
            raw[511] = 0xAA;
            let img = temp_img("old", &raw);
            let mut v = Vol::new(disk_on(&img.0));
            assert_eq!(vol_open(&mut v, true), -1);
            let ev = events();
            assert_eq!(ev[0]["code"], "old_fat");
            assert!(v.nodes.is_empty());
        }
        // not a FAT volume
        install(Run::default());
        let img = temp_img("zero", &[0u8; 8192]);
        let mut v = Vol::new(disk_on(&img.0));
        assert_eq!(vol_open(&mut v, true), -1);
        let ev = events();
        assert_eq!(ev[0]["code"], "not_fat");
        assert_eq!(
            ev[0]["message"],
            format!(
                "{}: no FAT, exFAT or NTFS filesystem found",
                img.0.display()
            )
        );
    }

    /// The smallest exFAT volume exfat_load accepts: 512-byte sectors and
    /// clusters, the FAT in sector 24, 64 clusters from sector 32, the
    /// allocation bitmap (`bmp_len` bytes) in cluster 2, the root folder in
    /// cluster 4, no up-case table.
    fn exfat_image(bmp_len: u64) -> Vec<u8> {
        let mut img = vec![0u8; 96 * 512];
        let b = &mut img[..512];
        b[3..11].copy_from_slice(b"EXFAT   ");
        wr64(&mut b[72..], 96);
        wr32(&mut b[80..], 24);
        wr32(&mut b[84..], 1);
        wr32(&mut b[88..], 32);
        wr32(&mut b[92..], 64);
        wr32(&mut b[96..], 4);
        wr16(&mut b[104..], 0x0100);
        b[108] = 9;
        b[110] = 1;
        b[510] = 0x55;
        b[511] = 0xAA;
        let sum = {
            let mut s: u32 = 0;
            for (i, &x) in img[..11 * 512].iter().enumerate() {
                if i != 106 && i != 107 && i != 112 {
                    s = s.rotate_right(1).wrapping_add(u32::from(x));
                }
            }
            s
        };
        for i in 0..128 {
            wr32(&mut img[11 * 512 + 4 * i..], sum);
        }
        for (c, x) in [
            (0, 0xFFFF_FFF8),
            (1, 0xFFFF_FFFF),
            (2, 0xFFFF_FFFF),
            (4, 0xFFFF_FFFF),
        ] {
            wr32(&mut img[24 * 512 + 4 * c..], x);
        }
        img[32 * 512] = 0x05; // clusters 2 and 4 in use
        let root = &mut img[34 * 512..35 * 512];
        root[0] = 0x81;
        wr32(&mut root[20..], 2);
        wr64(&mut root[24..], bmp_len);
        img
    }

    // A bitmap whose size is past anything the volume holds is refused
    // with a message: its cluster count must not wrap to 0, which would
    // follow the chain as if it were a folder's and fail without a message
    // (the app would show an error with no reason).
    #[test]
    fn an_exfat_bitmap_larger_than_the_volume_is_said() {
        install(Run::default());
        let img = temp_img("exfat", &exfat_image(8));
        let mut v = Vol::new(disk_on(&img.0));
        assert_eq!(vol_open(&mut v, false), 0);
        assert!(events().is_empty());
        assert_eq!((v.fs, v.ncl, vol_free_count(&v)), (FS_EXFAT, 64, 62));
        install(Run::default());
        let img = temp_img("exfat-bmp", &exfat_image(u64::MAX));
        let mut v = Vol::new(disk_on(&img.0));
        assert_eq!(vol_open(&mut v, true), -1);
        let ev = events();
        assert_eq!(ev[0]["code"], "inconsistent");
        assert_eq!(
            ev[0]["message"],
            "$AllocationBitmap: size larger than the volume"
        );
    }

    // ---------------------------------------------------------------
    // "Parar" while the volume is read (ADR-028)
    // ---------------------------------------------------------------

    /// One command as `run` executes it, with "Parar" during read number `at`.
    /// Returns the exit code, the events and the bytes read after the stop.
    fn stopped_at(args: &[&str], at: Option<u32>, reading: bool) -> (i32, Vec<Value>, u64) {
        install(Run::default());
        with_run(|r| (r.stop_at_read, r.stop_reading) = (at, reading));
        let args: Vec<String> = args.iter().map(|a| a.to_string()).collect();
        let rc = crate::commands::main_cmd(&args);
        let r = uninstall().unwrap_or_default();
        (rc, r.events(), r.read_late)
    }

    fn is(e: &Value, name: &str) -> bool {
        e["event"] == name
    }

    // Closing the app, or going back to the list, waits for this. With a large
    // drive on a slow port, the whole reading takes minutes. A half-read volume
    // is not a damaged one, so an error or a warning here would leave it
    // unmounted, or ask for a repair it does not need.
    #[test]
    fn a_stop_ends_the_first_reading_at_once_and_says_nothing_of_the_volume() {
        // 8 MiB of FAT, in one read were it not for the stop
        let img = temp_img("stop-read", &fat32_image());
        let f = OpenOptions::new().write(true).open(&img.0).expect("open");
        f.set_len(2 << 30).expect("grow");
        drop(f); // on Windows nobody else can have it open to write
        let p = img.0.to_str().unwrap_or("");
        let format = ["format", "-y", "--type", "exfat", "--unit", "1024", p];
        assert_eq!(stopped_at(&format, None, false).0, 0);
        for cmd in [&["check", "--map", "--gaps", p][..], &["defrag", "-n", p]] {
            let mut at = 0;
            loop {
                let (rc, ev, late) = stopped_at(cmd, Some(at), true);
                assert!(late <= 1 << 20, "{cmd:?}: {late} bytes after read {at}");
                assert!(
                    !ev.iter().any(|e| is(e, "error") || is(e, "warning")),
                    "{ev:?}"
                );
                if ev.iter().any(|e| is(e, "info")) {
                    break; // all of it was read
                }
                assert_eq!(rc, 3, "{cmd:?} stopped at read {at}: {ev:?}");
                at += 1;
            }
            assert!(at > 10, "{cmd:?}: only {at} reads");
        }
        // what xfdefrag-json does, as the v1.3.0 did (ADR-004)
        assert_eq!(stopped_at(&["check", p], Some(0), false).0, 0);
    }

    // Once something is written, the reads belong to the journal, the
    // verification and the last check. If one of those were interrupted, the
    // app would take a sound volume for a damaged one, or leave a step half
    // done.
    #[test]
    fn a_stop_at_any_read_of_a_defragmentation_leaves_a_sound_volume() {
        let raw = fat32_image();
        let img = temp_img("stop-defrag", &raw);
        let p = img.0.to_str().unwrap_or("");
        let jdir = std::env::temp_dir().join(format!("xfd-stop-{}", std::process::id()));
        let j = jdir.to_str().unwrap_or("");
        let (mut unwritten, mut written) = (0, 0);
        for at in 0.. {
            std::fs::write(&img.0, &raw).expect("write image");
            let args = ["defrag", "-y", "--journal-dir", j, p];
            let (rc, ev, _) = stopped_at(&args, Some(at), true);
            assert!(!ev.iter().any(|e| is(e, "error")), "read {at}: {ev:?}");
            let result = ev.iter().find(|e| is(e, "result")).expect("a result");
            match ev.iter().find(|e| is(e, "recheck")) {
                None => {
                    assert_eq!((rc, &result["stopped"]), (3, &true.into()), "read {at}");
                    let now = std::fs::read(&img.0).unwrap_or_default();
                    assert!(now == raw, "stopped at read {at}, it wrote");
                    unwritten += 1;
                }
                Some(e) => {
                    assert_eq!(e["consistent"], true, "read {at}: {ev:?}");
                    written += 1;
                }
            }
            let (rc, ev, _) = stopped_at(&["check", "--journal-dir", j, p], None, true);
            assert_eq!(rc, 0, "after a stop at read {at}: {ev:?}");
            assert!(!ev.iter().any(|e| is(e, "warning")), "read {at}: {ev:?}");
            if result["stopped"] == false {
                break; // it came too late to stop anything
            }
        }
        assert!(unwritten > 3 && written > 0, "{unwritten} and {written}");
        let _ = std::fs::remove_dir_all(&jdir);
    }

    // Gathering the free space begins with the largest files. When it was
    // stopped at 4 %, hours of copying were undone and the drive was as before.
    // A stop after the file in progress loses nothing, whenever it is
    // requested.
    #[test]
    fn a_stop_after_the_file_under_way_loses_nothing_of_what_was_copied() {
        for fs in ["exfat", "fat32"] {
            let img = temp_img(&format!("stop-after-{fs}"), &fat32_image());
            // on Windows nobody else can have it open to write during a run
            let open = || OpenOptions::new().write(true).open(&img.0).expect("open");
            open().set_len(72 << 20).expect("grow");
            let p = img.0.to_str().unwrap_or("");
            let jdir = std::env::temp_dir().join(format!("xfd-{fs}-{}", std::process::id()));
            let j = jdir.to_str().unwrap_or("");
            let ok = |args: &[&str]| {
                let (rc, ev, _) = stopped_at(args, None, true);
                assert_eq!(rc, 0, "{args:?}: {ev:?}");
            };
            ok(&["format", "-y", "--type", fs, "--unit", "1024", p]);
            // each one goes after a gap. None is in pieces, and they can be
            // gathered
            let src = temp_img("stop-after-src", &[7; 5 << 10]);
            for (name, start) in [("A", "3000"), ("B", "4000"), ("C", "5000")] {
                let to = format!("{p}:/{name}");
                let from = src.0.to_str().unwrap_or("");
                ok(&["copy", "--journal-dir", j, "--start", start, from, &to]);
            }
            // the space after them is free
            let raw = std::fs::read(&img.0).expect("read image")[..8 << 20].to_vec();
            let places = || {
                let mut v = Vol::new(disk_on(&img.0));
                assert_eq!(vol_open(&mut v, false), 0);
                paths(&v)
            };
            let before = places();
            let mut kept = std::collections::BTreeSet::new();
            for at in 0.. {
                crate::plat::plat_write_at(&open(), &raw, 0).expect("write image");
                install(Run::default());
                with_run(|r| (r.stop_at_read, r.stop_gently) = (Some(at), true));
                let args = ["defrag", "-y", "--consolidate", "--journal-dir", j, p];
                let rc = crate::commands::main_cmd(&args.map(String::from));
                let ev = uninstall().unwrap_or_default().events();
                assert!(!ev.iter().any(|e| is(e, "error")), "read {at}: {ev:?}");
                let result = ev.iter().find(|e| is(e, "result")).expect("a result");
                let stopped = result["stopped"] == true;
                assert_eq!(rc, if stopped { 3 } else { 0 }, "read {at}");
                let now = places();
                let moved = before.iter().filter(|f| !now.contains(f)).count() as u64;
                assert_eq!(result["steps"], moved, "{fs}, read {at}");
                assert_eq!(result["bytes_copied"], moved * (5 << 10), "{fs}, read {at}");
                assert!(now.iter().all(|f| f.1.len() <= 1), "read {at}: {now:?}");
                kept.insert(moved);
                if !stopped {
                    break;
                }
            }
            // before the first file, and after each of them
            assert_eq!(kept, (0..=3).collect(), "{fs}");
            let _ = std::fs::remove_dir_all(&jdir);
        }
    }
}

/// Real images (rust/eq/mkimg.py: mkfs.vfat + mtools, mkfs.exfat) loaded by
/// vol_open and compared with tests/fsinspect.py, and with the C v1.3 (its
/// vol.c, fat.c, exfat.c built from src/ with a small harness): the same
/// model, then the same bytes on disk after the same changes.
#[cfg(test)]
mod image_tests {
    use super::u2_tests::{disk_on, Img};
    use super::*;
    use crate::exfat::{exfat_load_upcase, exfat_name_hash};
    use crate::out::{install, uninstall, Run};
    use serde_json::Value;
    use std::path::{Path, PathBuf};
    use std::process::Command;

    /// The C side: prints what `dump` and `ops` print below, from src/.
    const HARNESS: &str = r#"
#include "xfdefrag.h"
#include <stdlib.h>
#include <string.h>
static void dump(vol_t *v)
{
	printf("fs=%d %s label=[%s] serial=%u ss=%u cs=%u ncl=%u heap=%llu vb=%llu fat=%llu+%u mem=%u nf=%u act=%u mir=%d bmp=%u/%u up=%u/%u fsi=%u root=%llu+%u dirty=%d unk=%d files=%u dirs=%u lost=%u bad=%u free=%u n=%u\n",
	       v->fs, v->fsname, v->label, v->serial, v->ss, v->cs, v->ncl,
	       (unsigned long long)v->heap_off, (unsigned long long)v->vol_bytes,
	       (unsigned long long)v->fat_off, v->fat_bytes, v->fat_mem, v->nfats, v->fat_active,
	       v->fat_mirror, v->bmp_mem, v->bmp_node, v->upcase_node, v->upcase_sum, v->fsinfo_sec,
	       (unsigned long long)v->root_off, v->root_bytes, v->was_dirty, v->dirty_unknown,
	       v->nfiles, v->ndirs, v->nlost, v->nbad, vol_free_count(v), v->nnodes);
	for (uint32_t i = 0; i < v->nnodes; i++) {
		node_t *n = &v->nodes[i];
		char *p = node_path(v, i);
		printf("%u p=%u t=%u f=%u ne=%u eo=%llu sz=%llu va=%llu nc=%u name=%s path=%s ext=", i,
		       n->parent, n->type, n->flags, n->nentries, (unsigned long long)n->entry_off,
		       (unsigned long long)n->size, (unsigned long long)n->valid, n->nclusters,
		       n->name ? n->name : "-", p);
		for (uint32_t k = 0; k < n->next; k++)
			printf("%u:%u:%u,", n->ext[k].lstart, n->ext[k].pstart, n->ext[k].len);
		printf("\n");
		free(p);
	}
}
static uint64_t fnv(const uint8_t *b, size_t n)
{
	uint64_t h = 1469598103934665603ull;
	for (size_t i = 0; i < n; i++)
		h = (h ^ b[i]) * 1099511628211ull;
	return h;
}
static void ops(vol_t *v)
{
	printf("set_dirty=%d\n", vol_set_dirty(v, true));
	printf("mark_written=%d\n", vol_dirty_mark_written(v));
	uint32_t ni = 0;
	for (uint32_t i = 1; i < v->nnodes; i++)
		if (v->nodes[i].type == N_FILE && v->nodes[i].nclusters && v->nodes[i].nclusters <= 4) {
			ni = i;
			break;
		}
	if (ni) {
		node_t *n = &v->nodes[ni];
		uint32_t cnt = n->nclusters, first = 0;
		for (uint32_t c = 2; c < v->ncl + 2 && !first; c++) {
			uint32_t k = 0;
			while (k < cnt && cl_valid(v, c + k) && !cl_busy(v, c + k))
				k++;
			if (k == cnt)
				first = c;
		}
		printf("move node=%u cnt=%u to=%u\n", ni, cnt, first);
		if (first) {
			commit_t c = { 0 };
			uint32_t last = n->ext[n->next - 1].pstart + n->ext[n->next - 1].len - 1;
			int r1 = dirent_prepare(v, ni, first, v->fs == FS_EXFAT, &c);
			int r2 = fatlink_prepare(v, last, first, &c);
			printf("prep=%d,%d spans=%d\n", r1, r2, c.n);
			for (int i = 0; i < c.n; i++)
				printf("span off=%llu len=%u b=%llx a=%llx\n", (unsigned long long)c.s[i].off,
				       c.s[i].len, (unsigned long long)fnv(c.s[i].before, c.s[i].len),
				       (unsigned long long)fnv(c.s[i].after, c.s[i].len));
			extent_t *old = malloc(n->next * sizeof *old);
			uint32_t nold = n->next;
			memcpy(old, n->ext, nold * sizeof *old);
			for (uint32_t k = 0; k < cnt; k++) {
				vol_alloc(v, first + k);
				v->owner[first + k - 2] = ni;
			}
			fat_link_run(v, first, cnt, fat_eoc(v));
			vol_free_extents(v, old, nold);
			node_replace(&v->nodes[ni], 0, cnt, first);
			free(old);
			printf("commit=%d free=%u\n", step_commit(v, &c, NULL, 0), vol_free_count(v));
			commit_free(&c);
		}
	}
	printf("mark_clean=%d\n", vol_mark_clean(v, false));
	printf("mark_written=%d\n", vol_dirty_mark_written(v));
}
int main(int argc, char **argv)
{
	disk_t d;
	vol_t v;
	const char *mode = argc > 2 ? argv[2] : "ops";
	if (disk_open(&d, argv[1], DISK_RW, false) < 0)
		return 10;
	if (vol_open(&v, &d, strcmp(mode, "noforce") != 0) < 0)
		return 11;
	if (v.fs == FS_EXFAT && exfat_load_upcase(&v) < 0)
		return 12;
	dump(&v);
	if (!strcmp(mode, "ops"))
		ops(&v);
	fflush(stdout);
	return 0;
}
"#;

    /// rust/eq/mkimg.py with, when asked, a quarter of the names accented.
    const MKIMG: &str = r#"
import random, sys
sys.path.insert(0, sys.argv[1])
sys.path.insert(0, sys.argv[2])
import mkimg
img, fs, size, spc, seed, fill, accents = sys.argv[3:10]
if accents == "1":
    base = mkimg.rname
    def rname(rnd, i):
        n = base(rnd, i)
        return {0: "Café %d.txt" % i, 1: "ÑANDÚ_%d.dat" % i, 2: "naïve-%d" % i}.get(i % 6, n)
    mkimg.rname = rname
rnd = random.Random(int(seed))
if fs == "exfat":
    mkimg.build_exfat(img, int(size), int(spc), rnd, float(fill))
else:
    mkimg.build_fat(img, fs, int(size), int(spc), rnd, float(fill))
"#;

    const FSINSPECT: &str = r#"
import json, sys
sys.path.insert(0, sys.argv[2])
import fsinspect
fs = fsinspect.FS(sys.argv[1])
print(json.dumps([[p, d, s, fsinspect.extents(cl), nf] for p, d, s, cl, nf in fs.files()]))
"#;

    fn repo() -> PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
    }

    /// The C of v1.3.0 (src/ is gone from the tree): `git archive` of the
    /// tag, or of 240a191 (1.3.0) where the tag is missing, as ref.sh does.
    fn c_v13_src(work: &Path) -> PathBuf {
        let tag = Command::new("git")
            .arg("-C")
            .arg(repo())
            .args(["rev-parse", "-q", "--verify", "refs/tags/v1.3.0"])
            .output()
            .is_ok_and(|o| o.status.success());
        let tar = work.join("c-v1.3.0.tar");
        run(Command::new("git")
            .arg("-C")
            .arg(repo())
            .args(["archive", "-o"])
            .arg(&tar)
            .arg(if tag { "v1.3.0" } else { "240a191" })
            .arg("src"));
        run(Command::new("tar").arg("-xf").arg(&tar).arg("-C").arg(work));
        work.join("src")
    }

    fn run(cmd: &mut Command) -> String {
        let o = cmd.output().expect("run a tool");
        assert!(
            o.status.success(),
            "{:?}: {}",
            cmd,
            String::from_utf8_lossy(&o.stderr)
        );
        String::from_utf8_lossy(&o.stdout).into_owned()
    }

    fn fnv(b: &[u8]) -> u64 {
        let mut h: u64 = 1_469_598_103_934_665_603;
        for &x in b {
            h = (h ^ u64::from(x)).wrapping_mul(1_099_511_628_211);
        }
        h
    }

    fn dump(v: &Vol) -> String {
        let mut s = format!(
            "fs={} {} label=[{}] serial={} ss={} cs={} ncl={} heap={} vb={} fat={}+{} mem={} \
             nf={} act={} mir={} bmp={}/{} up={}/{} fsi={} root={}+{} dirty={} unk={} \
             files={} dirs={} lost={} bad={} free={} n={}\n",
            v.fs,
            v.fsname,
            v.label,
            v.serial,
            v.ss,
            v.cs,
            v.ncl,
            v.heap_off,
            v.vol_bytes,
            v.fat_off,
            v.fat_bytes,
            v.fat_mem,
            v.nfats,
            v.fat_active,
            u8::from(v.fat_mirror),
            v.bmp_mem,
            v.bmp_node,
            v.upcase_node,
            v.upcase_sum,
            v.fsinfo_sec,
            0, // C's root_off and root_bytes: FAT12/16 only
            0,
            u8::from(v.was_dirty),
            0, // C's dirty_unknown: FAT12 only
            v.nfiles,
            v.ndirs,
            v.nlost,
            v.nbad,
            vol_free_count(v),
            v.nnodes()
        );
        for i in 0..v.nnodes() {
            let n = &v.nodes[i as usize];
            s += &format!(
                "{} p={} t={} f={} ne={} eo={} sz={} va={} nc={} name={} path={} ext=",
                i,
                n.parent,
                n.ntype,
                n.flags,
                n.nentries,
                n.entry_off,
                n.size,
                n.valid,
                n.nclusters,
                n.name.as_deref().unwrap_or("-"),
                node_path(v, i)
            );
            for e in &n.ext {
                s += &format!("{}:{}:{},", e.lstart, e.pstart, e.len);
            }
            s += "\n";
        }
        s
    }

    fn ops(v: &mut Vol) -> String {
        let mut s = format!("set_dirty={}\n", vol_set_dirty(v, true));
        s += &format!("mark_written={}\n", u8::from(vol_dirty_mark_written(v)));
        let ni = (1..v.nnodes())
            .find(|&i| {
                let n = &v.nodes[i as usize];
                n.ntype == N_FILE && n.nclusters != 0 && n.nclusters <= 4
            })
            .unwrap_or(0);
        if ni != 0 {
            let cnt = v.nodes[ni as usize].nclusters;
            let mut first = 0;
            let mut c = 2;
            while c < v.ncl + 2 && first == 0 {
                let mut k = 0;
                while k < cnt && cl_valid(v, c + k) && !cl_busy(v, c + k) {
                    k += 1;
                }
                if k == cnt {
                    first = c;
                }
                c += 1;
            }
            s += &format!("move node={ni} cnt={cnt} to={first}\n");
            if first != 0 {
                let mut cm = Commit::default();
                let old = v.nodes[ni as usize].ext.clone();
                let last = old[old.len() - 1].pstart + old[old.len() - 1].len - 1;
                let r1 = dirent_prepare(v, ni, first, v.fs == FS_EXFAT, &mut cm);
                let eoc = fat_eoc(v);
                let r2 = fatlink_prepare(v, last, first, &mut cm);
                s += &format!("prep={},{} spans={}\n", r1, r2, cm.s.len());
                for sp in &cm.s {
                    s += &format!(
                        "span off={} len={} b={:x} a={:x}\n",
                        sp.off,
                        sp.len,
                        fnv(&sp.before),
                        fnv(&sp.after)
                    );
                }
                for k in 0..cnt {
                    vol_alloc(v, first + k);
                    v.owner[(first + k - 2) as usize] = ni;
                }
                fat_link_run(v, first, cnt, eoc);
                vol_free_extents(v, &old);
                node_replace(&mut v.nodes[ni as usize], 0, cnt, first);
                let rc = step_commit(v, &cm, &[]);
                s += &format!("commit={} free={}\n", rc, vol_free_count(v));
                commit_free(&mut cm);
            }
        }
        s += &format!("mark_clean={}\n", vol_mark_clean(v, false));
        s += &format!("mark_written={}\n", u8::from(vol_dirty_mark_written(v)));
        s
    }

    /// Every file and folder against fsinspect: path, size, extents and
    /// (exFAT) NoFatChain.
    fn check_fsinspect(v: &Vol, img: &Path) {
        let out = run(Command::new("python3").args([
            "-c",
            FSINSPECT,
            &img.display().to_string(),
            &repo().join("tests").display().to_string(),
        ]));
        let want: Vec<Value> = serde_json::from_str(&out).expect("fsinspect json");
        let mut got = Vec::new();
        for i in 1..v.nnodes() {
            let n = &v.nodes[i as usize];
            if n.ntype != N_DIR && n.ntype != N_FILE {
                continue;
            }
            let isdir = n.ntype == N_DIR;
            // fsinspect gives a FAT folder the size in its entry (0)
            let size = if isdir && v.fs != FS_EXFAT { 0 } else { n.size };
            let ext: Vec<Value> = n
                .ext
                .iter()
                .map(|e| serde_json::json!([e.pstart, e.len]))
                .collect();
            got.push(serde_json::json!([
                node_path(v, i),
                isdir,
                size,
                ext,
                n.flags & NF_NOFATCHAIN != 0
            ]));
        }
        let key = |x: &Value| x[0].as_str().unwrap_or("").to_string();
        let mut want = want;
        want.sort_by_key(key);
        got.sort_by_key(key);
        assert_eq!(got.len(), want.len());
        for (g, w) in got.iter().zip(&want) {
            assert_eq!(g, w);
        }
    }

    /// Paths with their case changed find the same node; exFAT name hashes
    /// computed with the volume's up-case table are those on disk.
    fn check_names(v: &mut Vol) {
        for i in 1..v.nnodes() {
            let n = &v.nodes[i as usize];
            if n.ntype != N_DIR && n.ntype != N_FILE {
                continue;
            }
            let p = node_path(v, i);
            // FAT folds ASCII only; exFAT folds what its up-case table does
            let variants = if v.fs == FS_EXFAT {
                vec![p.to_uppercase(), p.to_lowercase()]
            } else {
                vec![p.to_ascii_uppercase(), p.to_ascii_lowercase()]
            };
            for q in variants {
                let mut out = 0;
                assert_eq!(vol_find_path(v, &q, &mut out), 0, "{q}");
                assert_eq!(out, i, "{q}");
            }
            if v.fs == FS_EXFAT {
                let (parent, eo) = (n.parent, n.entry_off);
                let name = utf8_to_utf16(n.name.as_deref().unwrap_or(""), 600);
                let mut off = 0;
                assert_eq!(node_dir_disk_off(v, parent, eo + 32 + 4, &mut off), 0);
                let mut h = [0u8; 2];
                assert_eq!(disk_read(&mut v.d, off, &mut h), 0);
                assert_eq!(exfat_name_hash(v, &name), u16::from_le_bytes(h), "{p}");
            }
        }
    }

    /// The C harness on `img` in `mode`: (exit code, stdout, stderr), with
    /// the texts that named the CLI as the engine says them now (rust/eq's
    /// NO_CLI_TEXTS).
    fn c_load(work: &Path, img: &Path, mode: &str) -> (i32, String, String) {
        let o = Command::new(work.join("harness"))
            .arg(img)
            .arg(mode)
            .output()
            .expect("harness");
        (
            o.status.code().unwrap_or(-1),
            String::from_utf8_lossy(&o.stdout).into_owned(),
            String::from_utf8_lossy(&o.stderr).replace(
                "),\n       or use --force if you are sure it is consistent.",
                ").",
            ),
        )
    }

    /// What the harness does in `mode`, in Rust: (exit code, stdout, the
    /// text C wrote to stderr).
    fn rs_load(img: &Path, force: bool) -> (i32, String, String) {
        install(Run::default());
        let mut v = Vol::new(disk_on(img));
        let rc = if vol_open(&mut v, force) < 0 {
            11
        } else if v.fs == FS_EXFAT && exfat_load_upcase(&mut v) < 0 {
            12
        } else {
            0
        };
        let out = if rc == 0 { dump(&v) } else { String::new() };
        let log = uninstall()
            .unwrap_or_default()
            .captured
            .into_iter()
            .filter_map(|o| match o {
                crate::out::Out::Log(t) => Some(t),
                crate::out::Out::Event(_) => None,
            })
            .collect();
        (rc, out, log)
    }

    /// Damage a copy of `img` in ways the loaders must refuse, and compare
    /// what C and Rust say.
    fn corruptions(work: &Path, tag: &str, img: &Path) {
        let mut v = Vol::new(disk_on(img));
        install(Run::default());
        assert_eq!(vol_open(&mut v, true), 0);
        drop(uninstall());
        let raw = std::fs::read(img).expect("image");
        let mut cases: Vec<(&str, Vec<u8>, &str)> = Vec::new();
        // a file's chain that runs into a free cluster
        let chained = (1..v.nnodes()).find(|&i| {
            let n = &v.nodes[i as usize];
            n.ntype == N_FILE && n.nclusters > 1 && n.flags & NF_NOFATCHAIN == 0
        });
        if let Some(ni) = chained {
            let c = v.nodes[ni as usize].ext[0].pstart;
            fat_set(&mut v, c, 0);
            let mut r = raw.clone();
            let ss = v.ss as usize;
            let s = c as usize * 4 / ss * ss;
            for k in 0..v.nfats {
                let at = (v.fat_off + u64::from(k) * u64::from(v.fat_bytes)) as usize + s;
                r[at..at + ss].copy_from_slice(&v.fat[s..s + ss]);
            }
            cases.push(("chain", r, "ops"));
        }
        // dirty, opened without --force
        let mut r = raw.clone();
        if v.fs == FS_EXFAT {
            r[106] |= 2;
            cases.push(("dirty", r, "noforce"));
        } else {
            let f1 = fat_get(&v, 1);
            fat_set(&mut v, 1, f1 & !FAT32_CLEAN_BIT);
            let at = (v.fat_off + u64::from(v.fat_active) * u64::from(v.fat_bytes)) as usize;
            r[at..at + 8].copy_from_slice(&v.fat[..8]);
            cases.push(("dirty", r, "noforce"));
        }
        if v.fs == FS_EXFAT {
            // the boot region checksum, and the up-case table's
            let mut r = raw.clone();
            r[200] ^= 0xFF;
            cases.push(("boot", r, "ops"));
            let up = &v.nodes[v.upcase_node as usize];
            let at = cl_off(&v, up.ext[0].pstart) as usize + 300;
            let mut r = raw.clone();
            r[at] ^= 0xFF;
            cases.push(("upcase", r, "ops"));
        }
        for (what, bytes, mode) in cases {
            let p = Img(work.join(format!("{tag}.{what}.img")));
            std::fs::write(&p.0, &bytes).expect("image");
            let c = c_load(work, &p.0, if mode == "ops" { "load" } else { mode });
            let rs = rs_load(&p.0, mode != "noforce");
            assert_ne!(c.0, 0, "{tag} {what}: C loaded it");
            assert_eq!(rs, c, "{tag} {what}");
            eprintln!("{tag} {what}: {}", c.2.trim_end());
        }
    }

    #[test]
    #[ignore = "needs git, python3, dosfstools, mtools, exfatprogs and cc (rust/eq/mkimg.py, \
                tests/fsinspect.py, the C of v1.3.0 from git)"]
    fn mkimg_images_load_like_fsinspect_and_the_c() {
        let work = std::env::temp_dir().join(format!("xfdefrag-u2-img-{}", std::process::id()));
        std::fs::create_dir_all(&work).expect("work dir");
        let src = c_v13_src(&work);
        std::fs::write(work.join("harness.c"), HARNESS).expect("harness.c");
        let mut cc = Command::new("cc");
        cc.args([
            "-std=c11",
            "-O1",
            "-D_FILE_OFFSET_BITS=64",
            "-D_DEFAULT_SOURCE",
            "-D_GNU_SOURCE",
            "-pthread",
            "-I",
        ])
        .arg(&src)
        .arg("-o")
        .arg(work.join("harness"))
        .arg(work.join("harness.c"));
        for e in std::fs::read_dir(&src).expect("src") {
            let p = e.expect("entry").path();
            let f = p.file_name().and_then(|f| f.to_str()).unwrap_or("");
            if f.ends_with(".c") && f != "main.c" && f != "platform_macos.c" {
                cc.arg(&p);
            }
        }
        run(&mut cc);

        // (fs, MB, sectors per cluster, seed, fill, accented names, FAT32
        // with mirroring off and FAT 1 active): rust/eq's FAT32 and exFAT, plus
        // accents and one-FAT variants (FAT12/16 are refused since v1.5)
        let cases: [(&str, u32, u32, u32, &str, bool, bool); 8] = [
            ("fat32", 64, 1, 5, "0.6", true, false),
            ("fat32", 40, 1, 6, "0.93", false, false),
            ("fat32", 40, 1, 6, "0.93", false, true),
            ("exfat", 16, 1, 7, "0.7", true, false),
            ("exfat", 32, 8, 8, "0.93", false, false),
            ("exfat", 64, 64, 9, "0.6", true, false),
            ("exfat", 8, 1, 10, "0.97", false, false),
            ("exfat", 8, 1, 11, "0.97", true, false),
        ];
        for (fs, mb, spc, seed, fill, accents, one_fat) in cases {
            let tag = format!("{fs}_{mb}_{spc}_{seed}_{fill}_{accents}_{one_fat}");
            let a = Img(work.join(format!("{tag}.c.img")));
            let b = Img(work.join(format!("{tag}.rs.img")));
            run(Command::new("python3")
                .env("LANG", "C.UTF-8")
                .args(["-c", MKIMG])
                .arg(repo().join("rust/eq"))
                .arg(repo().join("tests"))
                .arg(&a.0)
                .args([
                    fs,
                    &mb.to_string(),
                    &spc.to_string(),
                    &seed.to_string(),
                    fill,
                ])
                .arg(if accents { "1" } else { "0" }));
            if one_fat {
                let mut raw = std::fs::read(&a.0).expect("image");
                raw[40] = 0x81;
                std::fs::write(&a.0, raw).expect("image");
            }
            std::fs::copy(&a.0, &b.0).expect("copy image");

            install(Run::default());
            let mut v = Vol::new(disk_on(&b.0));
            assert_eq!(vol_open(&mut v, true), 0, "{tag}");
            if v.fs == FS_EXFAT {
                assert_eq!(exfat_load_upcase(&mut v), 0, "{tag}");
            }
            if one_fat {
                assert!(!v.fat_mirror && v.fat_active == 1, "{tag}");
            }
            check_fsinspect(&v, &b.0);
            check_names(&mut v);
            let rs = dump(&v) + &ops(&mut v);
            vol_close(&mut v);
            let captured = uninstall().unwrap_or_default().captured;
            assert!(captured.is_empty(), "{tag}: {captured:?}");

            let c = run(Command::new(work.join("harness")).arg(&a.0));
            assert_eq!(rs, c, "{tag}");
            let (ra, rb) = (std::fs::read(&a.0), std::fs::read(&b.0));
            assert!(
                ra.expect("C image") == rb.expect("Rust image"),
                "{tag}: images differ"
            );
            eprintln!(
                "{tag}: same as fsinspect and the C ({} lines)",
                rs.lines().count()
            );
            corruptions(&work, &tag, &a.0);
        }
        let _ = std::fs::remove_dir_all(&work);
    }
}
