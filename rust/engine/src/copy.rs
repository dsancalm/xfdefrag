//! copy.c: copying a file onto the volume in one piece, and the journal
//! file on the volume (U6).
//!
//! Same crash-safety pattern as defragmentation: the data is written to
//! free clusters first, then a single commit (the new directory entry, or
//! the existing entry when overwriting) makes it visible.

use std::fs::OpenOptions;
use std::os::unix::fs::{FileExt, MetadataExt, OpenOptionsExt};

use crate::defrag::{
    free_runs, io_chunk, largest_free_run, vchunk_add, FreeRun, VChunk, MV_ERR, MV_FATAL, MV_OK,
    MV_STOPPED,
};
use crate::disk::{disk_sync, disk_write};
use crate::exfat::{exfat_name_hash, exfat_set_checksum};
use crate::fat::{sfn_checksum, LFN_POS};
use crate::journal::{
    journal_abort, journal_attach_disk, journal_detach_disk, journal_fail, journal_finish,
    journal_header_at, journal_log, journal_note_disk, journal_start, JOURNAL_FILE_MAX,
    JOURNAL_FILE_MIN, JOURNAL_FILE_NAME, JOURNAL_FILE_SFN,
};
use crate::ntfs::{ntfs_journal_remove, ntfs_journal_setup};
use crate::out::{errcode, stopped as stop_requested, Event};
use crate::report::{ui_copy_begin, ui_copy_end, ui_copy_wrote};
use crate::util::{
    bit_clr, bit_set, human_size, strerror, utf16_to_utf8, utf8_to_utf16, wr16, wr32, wr64,
    AlignedBuf,
};
use crate::vol::{
    cl_busy, cl_off, cl_valid, dir_patch, fat_entry_clean, fat_eoc, fat_link_run, fat_set,
    fatlink_prepare, is_journal_file, node_append, node_cluster_at, node_new, node_read_data,
    nothing_more_changed, step_commit, vol_alloc, vol_child_named, vol_find_path, vol_free_count,
    vol_free_extents, vol_release, Commit, Extent, Node, Vol, ATTR_ARCHIVE, ATTR_HIDDEN, ATTR_LFN,
    ATTR_SYSTEM, EXFAT_DIR_MAX, EX_FILE, EX_FLAG_ALLOC, EX_FLAG_NOFATCHAIN, EX_NAME, EX_STREAM,
    FAT_DIR_MAX, FS_EXFAT, FS_NTFS, NF_NOFATCHAIN, N_DIR, N_FILE, N_ROOT, N_SYS, OWNER_NONE,
};
use crate::{errmsg, msg, warnmsg};

/// Journal one step whose data is already written, then step_commit it.
/// MV_FATAL (the commit write failed) is left to recovery (journal_fail)
/// instead of recovered right away.
fn do_commit(
    v: &mut Vol,
    c: &Commit,
    new_start: u32,
    new_len: u32,
    old: &[Extent],
    vc: &[VChunk],
) -> i32 {
    let mut rc = MV_ERR;
    if v.j.is_none() || journal_log(v, c, new_start, new_len, old) == 0 {
        rc = step_commit(v, c, vc);
    }
    rc
}

// ------------------------------------------------------------------
// Timestamps
// ------------------------------------------------------------------

/// The fields of `struct tm` that dos_stamp reads.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
struct Tm {
    year: i32,
    mon: i32,
    mday: i32,
    hour: i32,
    min: i32,
    sec: i32,
    gmtoff: i64,
}

/// `time(NULL)`; a clock before 1970 reads as 1970 (DOS dates start in 1980).
fn time_now() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs() as i64)
}

/// `localtime_r(&t, &tm)`; on failure the fields stay zero (C left them
/// undefined).
// tm_gmtoff is a C long (i64 on the 64-bit targets we build for)
#[allow(clippy::useless_conversion)]
fn local_tm(t: i64) -> Tm {
    let tt = t as libc::time_t;
    // SAFETY: an all-zero struct tm is valid (integers and a null tm_zone).
    let mut tm: libc::tm = unsafe { std::mem::zeroed() };
    // SAFETY: both pointers are to live locals; localtime_r is thread-safe.
    unsafe { libc::localtime_r(&tt, &mut tm) };
    Tm {
        year: tm.tm_year,
        mon: tm.tm_mon,
        mday: tm.tm_mday,
        hour: tm.tm_hour,
        min: tm.tm_min,
        sec: tm.tm_sec,
        gmtoff: i64::from(tm.tm_gmtoff),
    }
}

/// A DOS date and time (date << 16 | time), its 10 ms part and the UTC
/// offset in 15-minute steps.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
struct DosTime {
    stamp: u32,
    tenms: u8,
    tz15: i8,
}

/// `dos_stamp`: `t` in local time.
fn dos_stamp(t: i64) -> DosTime {
    dos_stamp_tm(local_tm(t))
}

/// The DOS date and time now (format: the FAT32 label's entry).
pub(crate) fn dos_now() -> u32 {
    dos_stamp(time_now()).stamp
}

/// dos_stamp after localtime_r.
fn dos_stamp_tm(mut tm: Tm) -> DosTime {
    if tm.year < 80 {
        tm.year = 80;
        tm.mon = 0;
        tm.mday = 1;
        tm.hour = 0;
        tm.min = 0;
        tm.sec = 0;
    } else if tm.year > 207 {
        // DOS dates end in 2107; the 7-bit year would wrap
        tm.year = 207;
        tm.mon = 11;
        tm.mday = 31;
        tm.hour = 23;
        tm.min = 59;
        tm.sec = 58;
    }
    DosTime {
        stamp: ((tm.year - 80) as u32) << 25
            | ((tm.mon + 1) as u32) << 21
            | (tm.mday as u32) << 16
            | (tm.hour as u32) << 11
            | (tm.min as u32) << 5
            | (tm.sec / 2) as u32,
        tenms: ((tm.sec & 1) * 100) as u8,
        tz15: (tm.gmtoff / 900) as i8,
    }
}

/// exFAT's UTC offset byte: valid, and the offset in 15-minute steps.
fn tz_byte(tz15: i8) -> u8 {
    0x80 | (tz15 as u8 & 0x7F)
}

// ------------------------------------------------------------------
// Names
// ------------------------------------------------------------------

pub fn valid_name(u: &[u16]) -> bool {
    let n = u.len();
    if n == 0 || n > 255 {
        return false;
    }
    for &c in u {
        if c < 0x20 || (c < 128 && b"\"*/:<>?\\|".contains(&(c as u8))) {
            return false;
        }
    }
    if u[n - 1] == u16::from(b' ') || u[n - 1] == u16::from(b'.') {
        return false;
    }
    if (n == 1 && u[0] == u16::from(b'.'))
        || (n == 2 && u[0] == u16::from(b'.') && u[1] == u16::from(b'.'))
    {
        return false;
    }
    true
}

fn file_dir_or_journal(c: &Node) -> bool {
    c.ntype == N_FILE
        || c.ntype == N_DIR
        || (c.ntype == N_SYS && is_journal_file(c.parent, c.name.as_deref(), false))
}

/// Child of `dir` whose name equals `u` case-insensitively (as
/// vol_find_path matches names).
fn find_child(v: &Vol, dir: u32, u: &[u16]) -> u32 {
    let u8 = utf16_to_utf8(u, 2048);
    vol_child_named(v, dir, &u8, u, file_dir_or_journal)
}

fn sfn_char(c: u16) -> bool {
    (u16::from(b'A')..=u16::from(b'Z')).contains(&c)
        || (u16::from(b'0')..=u16::from(b'9')).contains(&c)
        || (c < 128 && b"!#$%&'()-@^_`{}~".contains(&(c as u8)))
}

/// Basis 8.3 name, lossy and exact. lossy: characters were dropped or
/// replaced; exact: the long name is already a valid upper-case 8.3 name.
fn sfn_basis(u: &[u16]) -> ([u8; 11], bool, bool) {
    let mut out = [b' '; 11];
    let mut lossy = false;
    let mut exact = true;
    let n = u.len();
    let mut dot = n;
    for (i, &c) in u.iter().enumerate() {
        if c == u16::from(b'.') {
            dot = i;
        }
    }
    if dot == 0 {
        dot = n; // ".hidden": no extension
    }
    let mut bl = 0usize;
    let mut el = 0usize;
    for (i, &c) in u.iter().enumerate() {
        let ext = i > dot;
        if i == dot {
            continue;
        }
        if c == u16::from(b' ') || (c == u16::from(b'.') && !ext) {
            lossy = true;
            exact = false;
            continue;
        }
        let mut uc = if (u16::from(b'a')..=u16::from(b'z')).contains(&c) {
            c - 32
        } else {
            c
        };
        if uc != c {
            exact = false;
        }
        if uc >= 128 || !sfn_char(uc) {
            uc = u16::from(b'_');
            lossy = true;
            exact = false;
        }
        let (cnt, max, base) = if ext {
            (&mut el, 3, 8)
        } else {
            (&mut bl, 8, 0)
        };
        if *cnt < max {
            out[base + *cnt] = uc as u8;
            *cnt += 1;
        } else {
            lossy = true;
            exact = false;
        }
    }
    if bl == 0 {
        out[0] = b'_';
        lossy = true;
        exact = false;
    }
    if out[0] == 0xE5 {
        out[0] = 0x05;
    }
    (out, lossy, exact)
}

fn sfn_taken(dirdata: &[u8], sfn: &[u8; 11]) -> bool {
    let mut o = 0usize;
    while o + 32 <= dirdata.len() {
        let e = &dirdata[o..o + 32];
        o += 32;
        if e[0] == 0 {
            break;
        }
        if e[0] == 0xE5 || u16::from(e[11] & 0x3F) == ATTR_LFN {
            continue;
        }
        if e[..11] == sfn[..] {
            return true;
        }
    }
    false
}

/// The 8.3 alias of a new entry named `u` in the folder whose data is
/// `cur`: the name itself if it is a free upper-case 8.3 name, else
/// NAME~N.EXT with the first free N. Some((alias, lfn)) (lfn: long-name
/// entries are needed); None: no N up to 999999 is free.
fn sfn_alias(u: &[u16], cur: &[u8]) -> Option<([u8; 11], bool)> {
    let (basis, mut lossy, exact) = sfn_basis(u);
    let mut sfn = basis;
    let lfn = !exact || sfn_taken(cur, &sfn);
    let mut k: u32 = 1;
    while lfn && (lossy || sfn_taken(cur, &sfn)) {
        let tail = format!("~{k}");
        let tl = tail.len();
        let mut bl = 8usize;
        while bl > 0 && basis[bl - 1] == b' ' {
            bl -= 1;
        }
        bl = bl.min(8 - tl);
        sfn[..8].fill(b' ');
        sfn[..bl].copy_from_slice(&basis[..bl]);
        sfn[bl..bl + tl].copy_from_slice(tail.as_bytes());
        lossy = false;
        if k > 999_999 {
            return None;
        }
        k += 1;
    }
    Some((sfn, lfn))
}

// ------------------------------------------------------------------
// Entry building
// ------------------------------------------------------------------

/// What a new entry says besides its name.
#[derive(Debug, Clone, Copy, Default)]
struct EntryData {
    first: u32,
    size: u64,
    /// time(NULL) as dos_stamp gives it
    now: DosTime,
    /// the file's modification time
    modt: DosTime,
}

/// `build_exfat`: the entry set of a new file. nofat: mark the data
/// contiguous (NoFatChain); its FAT chain is written anyway.
fn build_exfat(v: &Vol, u: &[u16], first: u32, size: u64, mtime: i64, nofat: bool) -> Vec<u8> {
    let now = dos_stamp(time_now());
    let modt = dos_stamp(mtime);
    let hash = exfat_name_hash(v, u);
    let ed = EntryData {
        first,
        size,
        now,
        modt,
    };
    let mut f = exfat_entries(u, hash, nofat, &ed);
    let cks = exfat_set_checksum(&f);
    wr16(&mut f[2..], cks);
    f
}

/// build_exfat without the time, the name hash and the checksum.
fn exfat_entries(u: &[u16], hash: u16, nofat: bool, ed: &EntryData) -> Vec<u8> {
    let n = u.len();
    let nname = n.div_ceil(15);
    let count = 2 + nname;
    let mut f = vec![0u8; 32 * count];
    f[0] = EX_FILE;
    f[1] = (count - 1) as u8;
    wr16(&mut f[4..], ATTR_ARCHIVE);
    wr32(&mut f[8..], ed.now.stamp);
    wr32(&mut f[12..], ed.modt.stamp);
    wr32(&mut f[16..], ed.now.stamp);
    f[20] = ed.now.tenms;
    f[21] = ed.modt.tenms;
    f[22] = tz_byte(ed.now.tz15);
    f[24] = f[22];
    f[23] = tz_byte(ed.modt.tz15); // the offset in force at mtime
    let s = &mut f[32..64];
    s[0] = EX_STREAM;
    s[1] = EX_FLAG_ALLOC
        | if ed.first != 0 && nofat {
            EX_FLAG_NOFATCHAIN
        } else {
            0
        };
    s[3] = n as u8;
    wr16(&mut s[4..], hash);
    wr64(&mut s[8..], ed.size);
    wr32(&mut s[20..], ed.first);
    wr64(&mut s[24..], ed.size);
    for k in 0..nname {
        let e = &mut f[64 + 32 * k..96 + 32 * k];
        e[0] = EX_NAME;
        let mut i = 0;
        while i < 15 && k * 15 + i < n {
            wr16(&mut e[2 + 2 * i..], u[k * 15 + i]);
            i += 1;
        }
    }
    f
}

/// `build_fat`: the long-name entries (if lfn) and the short entry of a new
/// file.
fn build_fat(u: &[u16], sfn: &[u8; 11], lfn: bool, first: u32, size: u32, mtime: i64) -> Vec<u8> {
    let cks = sfn_checksum(sfn);
    let now = dos_stamp(time_now());
    let modt = dos_stamp(mtime);
    let ed = EntryData {
        first,
        size: u64::from(size),
        now,
        modt,
    };
    fat_entries(u, sfn, lfn, cks, &ed)
}

/// build_fat without the time and the checksum.
fn fat_entries(u: &[u16], sfn: &[u8; 11], lfn: bool, cks: u8, ed: &EntryData) -> Vec<u8> {
    let n = u.len();
    let nl = if lfn { n.div_ceil(13) } else { 0 };
    let mut p = vec![0u8; 32 * (nl + 1)];
    for i in 0..nl {
        let e = &mut p[32 * i..32 * i + 32];
        let ord = nl - i;
        e[0] = (ord | if i == 0 { 0x40 } else { 0 }) as u8;
        e[11] = ATTR_LFN as u8;
        e[13] = cks;
        for (k, &pos) in LFN_POS.iter().enumerate() {
            let idx = (ord - 1) * 13 + k;
            let ch = if idx < n {
                u[idx]
            } else if idx == n {
                0x0000
            } else {
                0xFFFF
            };
            wr16(&mut e[pos..], ch);
        }
    }
    let e = &mut p[32 * nl..32 * nl + 32];
    let now = ed.now.stamp;
    let modt = ed.modt.stamp;
    e[..11].copy_from_slice(sfn);
    e[11] = ATTR_ARCHIVE as u8;
    e[13] = ed.now.tenms;
    wr16(&mut e[14..], now as u16);
    wr16(&mut e[16..], (now >> 16) as u16);
    wr16(&mut e[18..], (now >> 16) as u16);
    wr16(&mut e[20..], (ed.first >> 16) as u16);
    wr16(&mut e[22..], modt as u16);
    wr16(&mut e[24..], (modt >> 16) as u16);
    wr16(&mut e[26..], ed.first as u16);
    wr32(&mut e[28..], ed.size as u32);
    p
}

/// `patch_copy`: the bytes become the new entries.
fn patch_copy(b: &mut [u8], ne: &[u8]) {
    let l = b.len().min(ne.len());
    b[..l].copy_from_slice(&ne[..l]);
}

#[derive(Debug, Clone, Copy, Default)]
struct Repl {
    first: u32,
    size: u64,
    mtime: i64,
    /// exFAT directory growth: no timestamps
    size_only: bool,
    nofat: bool,
}

/// `patch_replace`: rewrite an existing entry: new clusters, size and
/// modification time.
fn patch_replace(v: &Vol, e: &mut [u8], r: &Repl) {
    if v.fs == FS_EXFAT {
        let s = &mut e[32..];
        s[1] = EX_FLAG_ALLOC | if r.nofat { EX_FLAG_NOFATCHAIN } else { 0 };
        wr64(&mut s[8..], r.size);
        wr32(&mut s[20..], r.first);
        wr64(&mut s[24..], r.size);
        if !r.size_only {
            let t = dos_stamp(r.mtime);
            wr32(&mut e[12..], t.stamp);
            e[21] = t.tenms;
            e[23] = tz_byte(t.tz15);
        }
        let cks = exfat_set_checksum(e);
        wr16(&mut e[2..], cks);
    } else {
        let modt = dos_stamp(r.mtime).stamp;
        wr16(&mut e[20..], (r.first >> 16) as u16);
        wr16(&mut e[22..], modt as u16);
        wr16(&mut e[24..], (modt >> 16) as u16);
        wr16(&mut e[26..], r.first as u16);
        wr32(&mut e[28..], r.size as u32);
    }
}

// ------------------------------------------------------------------
// Directory slots and growth
// ------------------------------------------------------------------

/// `count` free entries in a row in folder `dir`: Ok(Some(their offset)),
/// Ok(None) = no room, Err (reported).
fn find_slots(v: &mut Vol, dir: u32, count: u32) -> Result<Option<u64>, ()> {
    let mut data = Vec::new();
    if node_read_data(v, dir, &mut data) < 0 {
        return Err(());
    }
    let len = data.len() as u64;
    let mut run: u32 = 0;
    let mut ended = false;
    let mut o: u64 = 0;
    while o + 32 <= len {
        let e0 = data[o as usize];
        if e0 == 0 {
            ended = true;
        }
        let fr = ended
            || if v.fs == FS_EXFAT {
                e0 & 0x80 == 0
            } else {
                e0 == 0xE5
            };
        run = if fr { run + 1 } else { 0 };
        if run == count {
            return Ok(Some(o + 32 - 32 * u64::from(count)));
        }
        o += 32;
    }
    Ok(None)
}

fn in_run(c: u32, r: FreeRun) -> bool {
    c >= r.start && c - r.start < r.len
}

/// The first free cluster after `after` (wrapping around), outside `keep`.
fn free_near(v: &Vol, after: u32, keep: FreeRun) -> u32 {
    let end = v.ncl + 2;
    let mut c = after.wrapping_add(1);
    while c < end {
        if !cl_busy(v, c) && !in_run(c, keep) {
            return c;
        }
        c += 1;
    }
    c = 2;
    while c <= after && c < end {
        if !cl_busy(v, c) && !in_run(c, keep) {
            return c;
        }
        c += 1;
    }
    0
}

/// Start of the smallest free run of at least n clusters, not counting the
/// clusters in `keep` (0 if there is none).
fn best_fit(v: &Vol, n: u32, keep: FreeRun) -> u32 {
    best_fit_in(&free_runs(v), n, keep)
}

/// best_fit over the free runs `fr`.
fn best_fit_in(fr: &[FreeRun], n: u32, keep: FreeRun) -> u32 {
    let mut best: u32 = 0;
    let mut blen: u32 = 0;
    for r in fr {
        let a = r.start;
        let b = a.wrapping_add(r.len);
        let mut part = [[a, b], [b, b]];
        if keep.len != 0 {
            // the parts before and after 'keep'
            part[0][1] = b.min(keep.start);
            let kend = keep.start.wrapping_add(keep.len);
            part[1][0] = a.max(kend);
        }
        for p in &part {
            let l = p[1].saturating_sub(p[0]);
            if l != 0 && l >= n && (best == 0 || l < blen) {
                best = p[0];
                blen = l;
            }
        }
    }
    best
}

/// The clusters set aside for a file of ncl clusters while a folder grows
/// ({0,0} if none fits): the end of the run best_fit gives the file, so the
/// folder can still grow in place into the start of that run.
fn file_reserve(v: &Vol, ncl: u32) -> FreeRun {
    let mut e = if ncl != 0 {
        best_fit(v, ncl, FreeRun::default())
    } else {
        0
    };
    if e == 0 {
        return FreeRun::default();
    }
    while cl_valid(v, e) && !cl_busy(v, e) {
        e += 1;
    }
    FreeRun {
        start: e - ncl,
        len: ncl,
    }
}

fn zero_clusters(v: &mut Vol, c: u32, n: u32) -> i32 {
    let z = vec![0u8; v.cs as usize];
    let mut rc = 0;
    let mut i = 0;
    while i < n && rc == 0 {
        let off = cl_off(v, c + i);
        rc = disk_write(&mut v.d, off, &z);
        i += 1;
    }
    rc
}

/// The first cluster of node `d` (0 if it has none).
fn first_cluster(d: &Node) -> u32 {
    d.ext.first().map_or(0, |e| e.pstart)
}

/// Link one zeroed cluster after the last one of directory `dir`, as a
/// single atomic commit. An exFAT sub-directory's size lives in its own
/// entry: it is updated in the same commit, which also clears NoFatChain.
/// MV_OK, MV_ERR or MV_FATAL (do_commit).
fn grow_chain(v: &mut Vol, dir: u32, last: u32, keep: FreeRun) -> i32 {
    let mut c = Commit::default();
    let nc = free_near(v, last, keep);
    if nc == 0 {
        errcode("no_space");
        errmsg!("no free cluster to grow the directory\n");
        return MV_ERR;
    }
    if zero_clusters(v, nc, 1) < 0 {
        return MV_ERR;
    }
    vol_alloc(v, nc);
    let eoc = fat_eoc(v);
    fat_set(v, nc, eoc);
    let d = &v.nodes[dir as usize];
    let (dflags, dfirst, dncl, dtype, dparent, dentry_off, dnentries) = (
        d.flags,
        first_cluster(d),
        d.nclusters,
        d.ntype,
        d.parent,
        d.entry_off,
        d.nentries,
    );
    // a NoFatChain folder's FAT chain is ignored until the commit
    if dflags & NF_NOFATCHAIN != 0 {
        let eoc = fat_eoc(v);
        fat_link_run(v, dfirst, dncl, eoc);
    }
    let r = Repl {
        first: dfirst,
        size: u64::from(dncl + 1) * u64::from(v.cs),
        mtime: 0,
        size_only: true,
        nofat: false,
    };
    if fatlink_prepare(v, last, nc, &mut c) < 0
        || (v.fs == FS_EXFAT
            && dtype != N_ROOT
            && dir_patch(
                v,
                dparent,
                dentry_off,
                32 * usize::from(dnentries),
                &mut |v: &Vol, e: &mut [u8]| patch_replace(v, e, &r),
                &mut c,
            ) < 0)
    {
        return MV_ERR;
    }
    let cr = do_commit(v, &c, nc, 1, &[], &[]);
    if cr != MV_OK {
        return cr;
    }
    fat_set(v, last, nc);
    let cs = v.cs;
    let d = &mut v.nodes[dir as usize];
    d.flags &= !NF_NOFATCHAIN;
    node_append(d, nc, 1);
    let size = u64::from(d.nclusters) * u64::from(cs);
    d.size = size;
    d.valid = size;
    v.owner[(nc - 2) as usize] = dir;
    MV_OK
}

/// Would one more cluster make directory d larger than its format allows?
fn dir_at_max(v: &Vol, d: &Node) -> bool {
    u64::from(d.nclusters + 1) * u64::from(v.cs)
        > if v.fs == FS_EXFAT {
            EXFAT_DIR_MAX
        } else {
            FAT_DIR_MAX
        }
}

/// Add one zeroed cluster to a directory, as a single atomic commit. The
/// clusters in `keep` (set aside for the file being copied) are not used,
/// except to grow an exFAT folder in place while the file fits elsewhere.
/// MV_OK, MV_STOPPED (while a moved folder was read back), MV_ERR or
/// MV_FATAL (do_commit).
fn grow_dir(v: &mut Vol, dir: u32, keep: FreeRun) -> i32 {
    let mut c = Commit::default();
    let d = &v.nodes[dir as usize];
    if dir_at_max(v, d) {
        errcode("no_space");
        errmsg!("the folder is full (it has the largest size the file system allows)\n");
        return MV_ERR;
    }
    let last = node_cluster_at(d, d.nclusters.wrapping_sub(1));

    if v.fs != FS_EXFAT || d.ntype == N_ROOT {
        return grow_chain(v, dir, last, keep);
    }

    // exFAT sub-directory: its size lives in its own entry, so it is grown
    // contiguously (in place or by relocating it) and the entry is updated
    // in one commit. With no room for that, it takes a cluster anywhere
    // instead.
    let n = d.nclusters;
    let dflags = d.flags;
    let dnext = d.ext.len();
    let dfirst = first_cluster(d);
    let first: u32;
    let mut old: Vec<Extent> = Vec::new();
    let mut vc: Vec<VChunk> = Vec::new();
    // --keep-chains: never set NoFatChain, but keep it where it already is
    let nofat = !v.keep_chains || dflags & NF_NOFATCHAIN != 0;
    // in place, the link of a folder that uses its FAT chain is part of the
    // commit: written before it, a crash would leave the chain longer than
    // the size in the entry
    let mut link = false;
    let next = last.wrapping_add(1);
    if dnext == 1
        && cl_valid(v, next)
        && !cl_busy(v, next)
        && (!in_run(next, keep)
            || best_fit(
                v,
                keep.len,
                FreeRun {
                    start: next,
                    len: 1,
                },
            ) != 0)
    {
        first = dfirst;
        if zero_clusters(v, next, 1) < 0 {
            return MV_ERR;
        }
        vol_alloc(v, next);
        link = dflags & NF_NOFATCHAIN == 0;
    } else {
        first = best_fit(v, n + 1, keep);
        if first == 0 {
            return grow_chain(v, dir, last, keep);
        }
        let mut data = Vec::new();
        if node_read_data(v, dir, &mut data) < 0 {
            return MV_ERR;
        }
        let off = cl_off(v, first);
        let r = disk_write(&mut v.d, off, &data);
        if r == 0 && v.verify {
            // read back before the commit, as for file data
            let chunk = io_chunk(v);
            let len = data.len();
            let mut o = 0usize;
            while o < len {
                let l = (len - o).min(chunk);
                vchunk_add(&mut vc, off + o as u64, &data[o..o + l]);
                o += chunk;
            }
        }
        drop(data);
        if r < 0 || zero_clusters(v, first + n, 1) < 0 {
            return MV_ERR;
        }
        for i in 0..=n {
            vol_alloc(v, first + i);
        }
        old = v.nodes[dir as usize].ext.clone();
    }
    for i in 0..=n {
        if !link || i != n.wrapping_sub(1) {
            let val = if i < n { first + i + 1 } else { fat_eoc(v) };
            fat_set(v, first + i, val);
        }
    }
    let r = Repl {
        first,
        size: u64::from(n + 1) * u64::from(v.cs),
        mtime: 0,
        size_only: true,
        nofat,
    };
    let d = &v.nodes[dir as usize];
    let (dparent, dentry_off, dnentries) = (d.parent, d.entry_off, d.nentries);
    if (link && fatlink_prepare(v, last, next, &mut c) < 0)
        || dir_patch(
            v,
            dparent,
            dentry_off,
            32 * usize::from(dnentries),
            &mut |v: &Vol, e: &mut [u8]| patch_replace(v, e, &r),
            &mut c,
        ) < 0
    {
        return MV_ERR;
    }
    let cr = do_commit(v, &c, first, n + 1, &old, &vc);
    if cr != MV_OK {
        return cr;
    }
    if link {
        fat_set(v, last, next);
        fat_entry_clean(v, last);
    }
    vol_free_extents(v, &old);
    let cs = v.cs;
    let d = &mut v.nodes[dir as usize];
    d.ext.clear();
    d.nclusters = 0;
    node_append(d, first, n + 1);
    if nofat {
        d.flags |= NF_NOFATCHAIN;
    }
    let size = u64::from(n + 1) * u64::from(cs);
    d.size = size;
    d.valid = size;
    for i in 0..=n {
        v.owner[(first + i - 2) as usize] = dir;
    }
    MV_OK
}

// ------------------------------------------------------------------
// The journal file on the volume
// ------------------------------------------------------------------

fn journal_node(v: &mut Vol) -> u32 {
    for i in 1..v.nnodes() {
        let n = &v.nodes[i as usize];
        if n.ntype == N_SYS && is_journal_file(n.parent, n.name.as_deref(), false) {
            // a user's own system file of that name is not ours
            if n.ext.is_empty() {
                return 0;
            }
            let off = cl_off(v, n.ext[0].pstart);
            return if journal_header_at(&mut v.d, off) {
                i
            } else {
                0
            };
        }
    }
    0
}

/// `patch_delete`: the entries become free.
fn patch_delete(v: &Vol, e: &mut [u8]) {
    let mut o = 0usize;
    while o + 32 <= e.len() {
        if v.fs == FS_EXFAT {
            e[o] &= 0x7F; // clear InUse
        } else {
            e[o] = 0xE5;
        }
        o += 32;
    }
}

/// `journal_file_remove`: delete the journal file from the volume, if
/// there is one. 0, MV_ERR, or MV_FATAL.
pub fn journal_file_remove(v: &mut Vol) -> i32 {
    if v.fs == FS_NTFS {
        // after a cut (recover), the log may not even be all empty
        let run = v.j.as_mut().is_some_and(|j| {
            let there = j.doff != 0;
            journal_detach_disk(j);
            there
        });
        let g = v.nt.g();
        return ntfs_journal_remove(&mut v.d, &g, !run);
    }
    let ni = journal_node(v);
    if ni == 0 {
        return 0;
    }
    let n = &v.nodes[ni as usize];
    let mut off = n.entry_off;
    let len = 32 * usize::from(n.nentries);
    if v.fs != FS_EXFAT {
        // FAT: long-name entries come before the short one
        off = off.wrapping_sub(u64::from(
            32u32.wrapping_mul(u32::from(n.nentries).wrapping_sub(1)),
        ));
    }
    let parent = n.parent;
    let ext = n.ext.clone();
    let mut c = Commit::default();
    let r = if dir_patch(v, parent, off, len, &mut patch_delete, &mut c) < 0 {
        MV_ERR
    } else {
        do_commit(v, &c, 0, 0, &ext, &[])
    };
    if r != MV_OK {
        return r;
    }
    if let Some(j) = v.j.as_mut() {
        journal_detach_disk(j);
    }
    for e in &ext {
        for k in 0..e.len {
            let cl = e.pstart + k;
            if cl_valid(v, cl) && v.owner[(cl - 2) as usize] == ni {
                v.owner[(cl - 2) as usize] = OWNER_NONE;
                vol_release(v, cl);
            }
        }
    }
    let n = &mut v.nodes[ni as usize];
    n.name = None;
    n.ext.clear();
    n.nclusters = 0;
    n.size = 0;
    n.valid = 0;
    0
}

/// At the very end of the highest free run that can hold the journal (0 if
/// none can): the defragmenter fills free space from the start of the
/// volume, so the end is the space it is least likely to want. The run it
/// lands in (or another one) must still leave `keep` free clusters in one
/// piece for the largest file being defragmented (when no run is that
/// large, the largest one untouched).
fn journal_space(v: &Vol, ncl: u32, keep: u32) -> u32 {
    journal_space_in(&free_runs(v), ncl, keep)
}

/// journal_space over the free runs `fr`.
fn journal_space_in(fr: &[FreeRun], ncl: u32, keep: u32) -> u32 {
    let mut big1: u32 = 0;
    let mut big2: u32 = 0;
    let mut bigi = usize::MAX;
    for (i, r) in fr.iter().enumerate() {
        if r.len > big1 {
            big2 = big1;
            big1 = r.len;
            bigi = i;
        } else if r.len > big2 {
            big2 = r.len;
        }
    }
    let mut best = usize::MAX;
    for (i, r) in fr.iter().enumerate() {
        if r.len < ncl {
            continue;
        }
        let mut rest = if i == bigi { big2 } else { big1 };
        if r.len - ncl > rest {
            rest = r.len - ncl;
        }
        if rest < keep.min(big1) {
            continue;
        }
        if best == usize::MAX || r.start > fr[best].start {
            best = i;
        }
    }
    if best == usize::MAX {
        0
    } else {
        fr[best].start + fr[best].len - ncl
    }
}

/// Whether journal file n, left in place, leaves the room journal_space
/// asks of a new one: counted against the largest free run there would be
/// without it.
fn journal_leaves_room(v: &Vol, n: &Node, keep: u32) -> bool {
    let big = largest_free_run(v);
    let mut a = first_cluster(n);
    let mut b = a + n.nclusters;
    while a > 2 && !cl_busy(v, a - 1) {
        a -= 1;
    }
    while cl_valid(v, b) && !cl_busy(v, b) {
        b += 1;
    }
    let without = (b - a).max(big);
    big >= keep.min(without)
}

/// `journal_file_invalidate`: wipe the header of a journal file an earlier
/// run left on the volume. Call before marking the volume dirty. 0 or -1.
pub fn journal_file_invalidate(v: &mut Vol) -> i32 {
    if v.fs == FS_NTFS {
        // before a run (v.j) the log is still the one Windows left
        return if v.j.is_some() {
            0
        } else {
            journal_file_remove(v)
        };
    }
    // else a crash before journal_file_setup rewrites it would leave
    // recovery a dirty volume and this stale copy, which it takes for the
    // current one
    let ni = journal_node(v);
    if ni == 0 {
        return 0;
    }
    let z = [0u8; 512]; // the magic stays: see journal_header_at
    let off = cl_off(v, first_cluster(&v.nodes[ni as usize])) + 8;
    if disk_write(&mut v.d, off, &z[..504]) < 0 || disk_sync(&mut v.d) < 0 {
        -1
    } else {
        0
    }
}

/// journal_file_setup found no place for the copy on the volume: the run
/// goes on, but only this computer can recover it.
fn host_journal_only(why: &str) -> i32 {
    warnmsg!(
        "keeping the recovery journal on this computer only ({})\n",
        why
    );
    0
}

/// `journal_file_setup`: create (or reuse) the hidden journal file on the
/// volume and attach it to `v.j`; `keep` free clusters must stay available
/// in one run. 0 also when there is no room; MV_ERR, or MV_FATAL.
pub fn journal_file_setup(v: &mut Vol, keep: u32) -> i32 {
    if v.j.is_none() || v.d.dry_run {
        return 0;
    }
    if v.fs == FS_NTFS {
        let g = v.nt.g();
        return match ntfs_journal_setup(&mut v.d, &g) {
            None => MV_ERR,
            Some((0, _)) => host_journal_only("the log of the volume is in many pieces"),
            Some((off, cap)) => {
                if journal_attach_disk(v, off, cap) < 0 || journal_note_disk(v, true) < 0 {
                    MV_ERR
                } else {
                    MV_OK
                }
            }
        };
    }
    let cs = u64::from(v.cs);
    let mut want = v.vol_bytes / 128;
    want = want.clamp(256u64 << 10, 4u64 << 20);
    let mut ncl = want.div_ceil(cs) as u32;
    let mut cap = u64::from(ncl) * cs;
    if cap > JOURNAL_FILE_MAX {
        // huge clusters: one is enough
        ncl = 1;
        cap = JOURNAL_FILE_MAX;
    }

    // left over from an interrupted run that was recovered: reuse it
    let ni = journal_node(v);
    if ni != 0 {
        let n = &v.nodes[ni as usize];
        if n.ext.len() == 1
            && n.size >= u64::from(JOURNAL_FILE_MIN)
            && n.size <= JOURNAL_FILE_MAX
            && journal_leaves_room(v, n, keep)
        {
            let off = cl_off(v, n.ext[0].pstart);
            let size = n.size as u32;
            return if journal_attach_disk(v, off, size) < 0 || journal_note_disk(v, true) < 0 {
                MV_ERR
            } else {
                MV_OK
            };
        }
        let r = journal_file_remove(v);
        if r < 0 {
            return r;
        }
    }
    let u = utf8_to_utf16(JOURNAL_FILE_NAME, 16);
    if find_child(v, 0, &u) != OWNER_NONE {
        return host_journal_only(&format!(
            "the root folder already has an entry named {JOURNAL_FILE_NAME}"
        ));
    }
    if u64::from(vol_free_count(v) + v.held) < 4 * u64::from(ncl) {
        return host_journal_only("not enough free space on the volume");
    }
    if journal_space(v, ncl, keep) == 0 {
        return host_journal_only("no suitable free space on the volume");
    }

    // the directory entry's slot first: growing the root folder takes a
    // cluster, which must not come out of the space chosen below, nor out
    // of the 'keep' clusters set aside for the largest file
    let kr = file_reserve(v, keep);
    let count = if v.fs == FS_EXFAT { 3 } else { 1 };
    let slot = loop {
        match find_slots(v, 0, count) {
            Ok(Some(o)) => break o,
            Ok(None) => {}
            Err(()) => return MV_ERR,
        }
        if dir_at_max(v, &v.nodes[0]) {
            return host_journal_only("the root folder is full");
        }
        // a failure here may have left the step half done (on disk and in
        // memory): stop, and let recovery finish it (the root grows by a
        // FAT link only: nothing is read back, no MV_STOPPED)
        let gr = grow_dir(v, 0, kr);
        if gr != MV_OK {
            return if gr == MV_FATAL { MV_FATAL } else { MV_ERR };
        }
    };

    let first = journal_space(v, ncl, keep);
    if first == 0 {
        return host_journal_only("no suitable free space on the volume");
    }

    for k in 0..ncl {
        vol_alloc(v, first + k);
    }
    let eoc = fat_eoc(v);
    fat_link_run(v, first, ncl, eoc);
    let ne = if v.fs == FS_EXFAT {
        let mut ne = build_exfat(v, &u, first, cap, time_now(), !v.keep_chains);
        wr16(&mut ne[4..], ATTR_ARCHIVE | ATTR_SYSTEM | ATTR_HIDDEN);
        let cks = exfat_set_checksum(&ne);
        wr16(&mut ne[2..], cks);
        ne
    } else {
        let sfn: [u8; 11] = *JOURNAL_FILE_SFN;
        let mut ne = build_fat(&u, &sfn, false, first, cap as u32, time_now());
        ne[11] = (ATTR_ARCHIVE | ATTR_SYSTEM | ATTR_HIDDEN) as u8;
        ne
    };
    // Data before the entry, as for any file: the header goes into the
    // clusters first, so the file never exists without a valid journal.
    // The step itself is journaled like any other: if it is cut short,
    // recovery frees the clusters again.
    let mut c = Commit::default();
    let off = cl_off(v, first);
    let cr = if journal_attach_disk(v, off, cap as u32) < 0
        || dir_patch(
            v,
            0,
            slot,
            ne.len(),
            &mut |_: &Vol, b: &mut [u8]| patch_copy(b, &ne),
            &mut c,
        ) < 0
    {
        MV_ERR
    } else {
        do_commit(v, &c, first, ncl, &[], &[])
    };
    if cr != MV_OK {
        if let Some(j) = v.j.as_mut() {
            journal_detach_disk(j);
        }
        for k in 0..ncl {
            vol_release(v, first + k);
        }
        return cr;
    }
    let ni = node_new(v, 0, N_SYS, Some(JOURNAL_FILE_NAME));
    let exfat_nofat = v.fs == FS_EXFAT && !v.keep_chains;
    let jn = &mut v.nodes[ni as usize];
    jn.entry_off = slot;
    jn.nentries = (ne.len() / 32) as u16;
    jn.size = cap;
    jn.valid = cap;
    if exfat_nofat {
        jn.flags |= NF_NOFATCHAIN;
    }
    node_append(jn, first, ncl);
    for k in 0..ncl {
        v.owner[(first + k - 2) as usize] = ni;
    }
    // only now that the file exists (see journal_recover)
    journal_note_disk(v, true)
}

// ------------------------------------------------------------------
// copy
// ------------------------------------------------------------------

/// Whether the n clusters from `c` on exist and are all free.
fn run_free(v: &Vol, c: u32, n: u64) -> bool {
    free_runs(v)
        .iter()
        .any(|r| in_run(c, *r) && n <= u64::from(r.len - (c - r.start)))
}

/// Keep clusters c..c+n-1 out of every allocation (`held`), or give them
/// back. Only in `v.busy`: nothing of it reaches the exFAT bitmap or the FAT.
fn hold(v: &mut Vol, c: u32, n: u32, held: bool) {
    v.held = if held { n } else { 0 };
    for k in 0..n {
        let i = u64::from(c + k - 2);
        if held {
            bit_set(&mut v.busy, i);
        } else {
            bit_clr(&mut v.busy, i);
        }
    }
}

/// Where a file of ncl clusters goes: at cluster `start` if given, else in
/// the smallest free run that holds it. Its first cluster (0 when ncl is
/// 0), or None (reported).
fn pick_space(v: &Vol, ncl: u64, size: u64, start: Option<u32>) -> Option<u32> {
    if ncl == 0 {
        return Some(0);
    }
    if let Some(c) = start {
        if run_free(v, c, ncl) {
            return Some(c);
        }
        errcode("gap_taken");
        errmsg!("no free space for {} at cluster {}\n", human_size(size), c);
        return None;
    }
    let nfree = vol_free_count(v);
    let first = if ncl <= u64::from(nfree) {
        best_fit(v, ncl as u32, FreeRun::default())
    } else {
        0
    };
    if first == 0 {
        let largest = largest_free_run(v);
        errcode("no_space");
        if ncl > u64::from(nfree) {
            // consolidating free space cannot help
            errmsg!(
                "not enough free space for {} (largest free piece: {}, {} free in all).\n       Free up some space on the volume first.\n",
                human_size(size),
                human_size(u64::from(largest) * u64::from(v.cs)),
                human_size(u64::from(nfree) * u64::from(v.cs))
            );
        } else {
            errmsg!(
                "no contiguous free space for {} (largest free piece: {}).\n       Defragment the drive with 'Also gather the free space' first.\n",
                human_size(size),
                human_size(u64::from(largest) * u64::from(v.cs))
            );
        }
        return None;
    }
    Some(first)
}

fn copy_event(src: &str, dst: &str, size: u64, first: u32, ncl: u32, replace: bool, dry_run: bool) {
    Event::new("copy")
        .str("source", src)
        .str("dest", dst)
        .u64("size", size)
        .u64("first_cluster", u64::from(if ncl != 0 { first } else { 0 }))
        .u64("clusters", u64::from(ncl))
        .bool("replace", replace)
        .bool("dry_run", dry_run)
        .emit();
}

/// The C `char[2048]` that copy_into builds paths in: `s` cut to fit
/// (at most 2047 bytes, on a character boundary), and whether it was cut.
fn fit_path(s: &str) -> (String, bool) {
    if s.len() < 2048 {
        return (s.to_string(), false);
    }
    let mut l = 2047;
    while !s.is_char_boundary(l) {
        l -= 1;
    }
    (s[..l].to_string(), true)
}

/// `copy_into`: copy the file `src` onto the volume as `dst_path` in one
/// piece, at cluster `start` if given (see pick_space). MV_OK, MV_STOPPED
/// (not copied; a folder may have grown by one cluster), MV_FATAL, MV_UNRECOVERABLE or MV_ERR.
pub fn copy_into(
    v: &mut Vol,
    src: &str,
    dst_path: &str,
    dry_run: bool,
    overwrite: bool,
    jdir: Option<&str>,
    start: Option<u32>,
) -> i32 {
    if v.fs == FS_NTFS {
        errcode("ntfs_copy");
        errmsg!("copying files onto an NTFS volume is not supported\n");
        return MV_ERR;
    }
    let sfd = match OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NONBLOCK)
        .open(src)
    {
        Ok(f) => f,
        Err(e) => {
            let errno = e.raw_os_error().unwrap_or(0);
            errcode(if errno == libc::ENOENT || errno == libc::ENOTDIR {
                "no_such_file"
            } else if errno == libc::EACCES || errno == libc::EPERM {
                "source_permission"
            } else {
                "source_io"
            });
            errmsg!("{}: {}\n", src, strerror(errno));
            return MV_ERR;
        }
    };
    let st = match sfd.metadata() {
        Ok(m) => m,
        Err(e) => {
            errcode("source_io");
            errmsg!("{}: {}\n", src, strerror(e.raw_os_error().unwrap_or(0)));
            return MV_ERR;
        }
    };
    if !st.file_type().is_file() {
        errcode("no_such_file");
        errmsg!("{}: not a regular file\n", src);
        return MV_ERR;
    }
    let size = st.len();
    let mtime = st.mtime();
    if v.fs != FS_EXFAT && size > 0xFFFF_FFFF {
        errcode("too_large");
        errmsg!(
            "{} is larger than 4 GiB, the limit for FAT; use exFAT\n",
            src
        );
        return MV_ERR;
    }

    // destination: parent folder and name; a folder (or a path ending in
    // '/') keeps the source file's name
    let (mut path, mut too_long) = fit_path(dst_path);
    let mut dst = dst_path.to_string();
    let mut folder = path.ends_with('/');
    while path.len() > 1 && path.ends_with('/') {
        path.pop();
    }
    let mut dir: u32 = 0;
    let fr = if folder {
        -1
    } else {
        vol_find_path(v, &path, &mut dir)
    };
    if fr == 0 {
        let t = v.nodes[dir as usize].ntype;
        folder = t == N_DIR || t == N_ROOT;
    }
    if folder {
        let pl = path.len();
        let base = match src.rfind('/') {
            Some(i) => &src[i + 1..],
            None => src,
        };
        let sep = if pl > 1 { "/" } else { "" };
        too_long |= sep.len() + base.len() >= 2048 - pl;
        let (p, _) = fit_path(&format!("{path}{sep}{base}"));
        path = p;
        dst = path.clone();
    }
    if too_long {
        errcode("invalid_name");
        errmsg!("destination path too long\n");
        return MV_ERR;
    }
    let (parent, name) = match path.rfind('/') {
        Some(i) => (&path[..i], &path[i + 1..]),
        None => ("", path.as_str()),
    };
    let u = utf8_to_utf16(&crate::plat::plat_composed(name), 600);
    if !valid_name(&u) {
        errcode("invalid_name");
        errmsg!("'{}' is not a valid file name on FAT/exFAT\n", name);
        return MV_ERR;
    }
    let pname = if parent.is_empty() { "/" } else { parent };
    let fr = vol_find_path(v, pname, &mut dir);
    if fr < 0 || !matches!(v.nodes[dir as usize].ntype, N_DIR | N_ROOT) {
        errcode("no_such_file");
        errmsg!("folder '{}' does not exist on the volume\n", pname);
        return MV_ERR;
    }
    let existing = find_child(v, dir, &u);
    if existing != OWNER_NONE {
        let t = v.nodes[existing as usize].ntype;
        if t == N_DIR {
            errcode("exists");
            errmsg!("{} is a folder on the volume\n", dst);
            return MV_ERR;
        }
        if t == N_SYS {
            errcode("exists");
            errmsg!(
                "{} is XFDefrag's recovery journal; choose another name\n",
                dst
            );
            return MV_ERR;
        }
        if !overwrite {
            errcode("exists");
            errmsg!(
                "{} already exists on the volume (use --overwrite to replace it)\n",
                dst
            );
            return MV_ERR;
        }
    }

    // 64 bits: an exFAT file can need more clusters than a u32 holds
    let ncl64 = size.div_ceil(u64::from(v.cs));
    let Some(mut first) = pick_space(v, ncl64, size, start) else {
        return MV_ERR;
    };
    let ncl = ncl64 as u32; // pick_space checked it fits in the free space
    let last_cl = if ncl != 0 { first + ncl - 1 } else { 0 };
    if dry_run {
        copy_event(src, &dst, size, first, ncl, existing != OWNER_NONE, true);
        msg!(
            "Would copy {} ({}) to {} as one piece at clusters {}-{}.\n",
            src,
            human_size(size),
            dst,
            first,
            last_cl
        );
        return MV_OK;
    }

    if stop_requested() {
        // before the volume is touched
        msg!("{}", nothing_more_changed("Stopped"));
        return MV_STOPPED;
    }
    // a file copied to the journal's own name: keep the journal on the host
    // only, so the root never holds two entries of that name
    let own_name = dir == 0 && is_journal_file(0, Some(name), false);
    // a place that was asked for is held until the folder and the journal
    // have theirs, so no other clusters need setting aside for the file
    let (held, want) = if start.is_some() { (ncl, 0) } else { (0, ncl) };
    hold(v, first, held, true);
    let jr = journal_start(v, jdir, !own_name, want);
    if jr != MV_OK {
        return jr;
    }
    let mut stopped = false;
    let mut c = Commit::default();

    let rc = 'out: {
        // 1. a place for the directory entry (may grow the folder first)
        if existing == OWNER_NONE {
            let mut sfn = [0u8; 11];
            let mut lfn = true;
            let count = if v.fs == FS_EXFAT {
                2 + u.len().div_ceil(15) as u32
            } else {
                let mut cur = Vec::new();
                if node_read_data(v, dir, &mut cur) < 0 {
                    break 'out MV_ERR;
                }
                match sfn_alias(&u, &cur) {
                    Some(a) => (sfn, lfn) = a,
                    None => {
                        errcode("exists");
                        errmsg!("cannot generate a unique short name\n");
                        break 'out MV_ERR;
                    }
                }
                (if lfn { u.len().div_ceil(13) as u32 } else { 0 }) + 1
            };
            // growing the folder must not take the space the file will need
            let mut keep = file_reserve(v, want);
            let slot = loop {
                match find_slots(v, dir, count) {
                    Ok(Some(o)) => break o,
                    Ok(None) => {}
                    Err(()) => break 'out MV_ERR,
                }
                let gr = grow_dir(v, dir, keep);
                if gr == MV_STOPPED {
                    msg!("\nStopped. The file was not copied.\n");
                    stopped = true;
                }
                if gr != MV_OK {
                    break 'out if gr == MV_FATAL { MV_FATAL } else { MV_ERR };
                }
                keep = file_reserve(v, want);
            };
            hold(v, first, held, false);
            match pick_space(v, u64::from(ncl), size, start) {
                Some(f) => first = f,
                None => break 'out MV_ERR,
            }
            let ne = if v.fs == FS_EXFAT {
                build_exfat(v, &u, first, size, mtime, !v.keep_chains)
            } else {
                build_fat(&u, &sfn, lfn, first, size as u32, mtime)
            };
            if dir_patch(
                v,
                dir,
                slot,
                ne.len(),
                &mut |_: &Vol, b: &mut [u8]| patch_copy(b, &ne),
                &mut c,
            ) < 0
            {
                break 'out MV_ERR;
            }
        } else {
            hold(v, first, held, false);
            match pick_space(v, u64::from(ncl), size, start) {
                Some(f) => first = f,
                None => break 'out MV_ERR,
            }
            let e = &v.nodes[existing as usize];
            let r = Repl {
                first,
                size,
                mtime,
                size_only: false,
                nofat: v.fs == FS_EXFAT && ncl > 0 && !v.keep_chains,
            };
            let (eparent, eoff) = (e.parent, e.entry_off);
            let elen = 32
                * if v.fs == FS_EXFAT {
                    usize::from(e.nentries)
                } else {
                    1
                };
            if dir_patch(
                v,
                eparent,
                eoff,
                elen,
                &mut |v: &Vol, b: &mut [u8]| patch_replace(v, b, &r),
                &mut c,
            ) < 0
            {
                break 'out MV_ERR;
            }
        }

        let last_cl = if ncl != 0 { first + ncl - 1 } else { 0 };
        copy_event(src, &dst, size, first, ncl, existing != OWNER_NONE, false);
        msg!(
            "Copying {} ({}) to {} at clusters {}-{} (one piece)\n",
            src,
            human_size(size),
            dst,
            first,
            last_cl
        );

        // 2. journal, then the data
        let old: Vec<Extent> = if existing != OWNER_NONE {
            v.nodes[existing as usize].ext.clone()
        } else {
            Vec::new()
        };
        if journal_log(v, &c, first, ncl, &old) < 0 {
            break 'out MV_ERR;
        }
        {
            let chunk = io_chunk(v);
            let mut buf = AlignedBuf::new(chunk);
            let mut done: u64 = 0;
            let mut vc: Vec<VChunk> = Vec::new();
            let cs = u64::from(v.cs);
            ui_copy_begin(v, first, ncl, size);
            while done < size {
                if stop_requested() {
                    msg!("\nStopped. The file was not copied.\n");
                    stopped = true;
                    break 'out MV_ERR;
                }
                let want = (size - done).min(chunk as u64) as usize;
                let b = buf.as_mut_slice();
                let mut got = 0usize;
                while got < want {
                    match sfd.read_at(&mut b[got..want], done + got as u64) {
                        Ok(0) => {
                            errcode("source_io");
                            errmsg!("reading {}: the file shrank during the copy\n", src);
                            break 'out MV_ERR;
                        }
                        Ok(r) => got += r,
                        Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                        Err(e) => {
                            errcode("source_io");
                            errmsg!(
                                "reading {}: {}\n",
                                src,
                                strerror(e.raw_os_error().unwrap_or(0))
                            );
                            break 'out MV_ERR;
                        }
                    }
                }
                let wl = ((got as u64).div_ceil(cs) * cs) as usize;
                b[got..wl].fill(0);
                let off = cl_off(v, first) + done;
                if disk_write(&mut v.d, off, &b[..wl]) < 0 {
                    break 'out MV_ERR;
                }
                if v.verify {
                    vchunk_add(&mut vc, off, &b[..wl]);
                }
                let cl = first + (done / cs) as u32;
                done += got as u64;
                ui_copy_wrote(v, cl, (wl as u64 / cs) as u32, done);
            }
            drop(buf);
            // still being downloaded, or saved meanwhile: a mix of versions
            let same = |m: std::fs::Metadata| {
                (m.len(), m.mtime(), m.mtime_nsec()) == (size, mtime, st.mtime_nsec())
            };
            if !sfd.metadata().is_ok_and(same) {
                errcode("source_io");
                errmsg!("reading {}: the file changed during the copy\n", src);
                break 'out MV_ERR;
            }
            for k in 0..ncl {
                vol_alloc(v, first + k);
            }
            let eoc = fat_eoc(v);
            fat_link_run(v, first, ncl, eoc);
            // 3. commit: the entry now points at the data
            let vr = step_commit(v, &c, &vc);
            if vr == MV_STOPPED {
                msg!("\nStopped. The file was not copied.\n");
                stopped = true;
            }
            if vr == MV_FATAL {
                break 'out MV_FATAL;
            }
            if vr != MV_OK {
                break 'out MV_ERR;
            }
        }

        if existing != OWNER_NONE {
            let ext = v.nodes[existing as usize].ext.clone();
            vol_free_extents(v, &ext);
        }
        MV_OK
    };
    ui_copy_end();
    // on failure the newly allocated clusters (if any) are released again by
    // recovery; on success the old ones were freed above
    if rc == MV_OK {
        if journal_finish(v) != MV_OK {
            return MV_FATAL;
        }
        msg!("Done: {} is in one piece.\n", dst);
        return MV_OK;
    }
    if rc == MV_FATAL {
        return journal_fail(v);
    }
    // undo in-memory allocations and finish cleanly via recovery
    let rc = journal_abort(v, jdir);
    if rc == MV_ERR && stopped {
        MV_STOPPED
    } else {
        rc
    }
}

#[cfg(test)]
mod tests {
    //! Reference values come from v1.3.0's copy.c: built with `make` and
    //! driven by a small C program that calls its static functions
    //! (`#include "src/copy.c"`), with TZ=UTC under
    //! `faketime -f "2024-03-04 05:06:07"` (rust/eq's clock).

    use super::*;
    use crate::out::{install, uninstall, Out, Run};
    use crate::vol::FS_FAT32;

    fn units(s: &str) -> Vec<u16> {
        s.encode_utf16().collect()
    }

    fn unhex(s: &str) -> Vec<u8> {
        (0..s.len())
            .step_by(2)
            .map(|i| u8::from_str_radix(&s[i..i + 2], 16).unwrap_or(0))
            .collect()
    }

    fn tm(year: i32, mon: i32, mday: i32, hour: i32, min: i32, sec: i32, gmtoff: i64) -> Tm {
        Tm {
            year: year - 1900,
            mon: mon - 1,
            mday,
            hour,
            min,
            sec,
            gmtoff,
        }
    }

    fn dt(stamp: u32, tenms: u8, tz15: i8) -> DosTime {
        DosTime { stamp, tenms, tz15 }
    }

    #[test]
    fn dos_stamp_matches_c_and_clamps_to_the_dos_range() {
        // (local time, C's dos_stamp for the same instant in that zone)
        let cases = [
            // 1709528767, UTC: rust/eq's frozen clock
            (tm(2024, 3, 4, 5, 6, 7, 0), dt(0x5864_28c3, 100, 0)),
            // 1700000000, UTC
            (tm(2023, 11, 14, 22, 13, 20, 0), dt(0x576e_b1aa, 0, 0)),
            // 1709528767 at UTC+5:30 and UTC-3:45: the offset in 15 minutes
            (tm(2024, 3, 4, 10, 36, 7, 19800), dt(0x5864_5483, 100, 22)),
            (tm(2024, 3, 4, 1, 21, 7, -13500), dt(0x5864_0aa3, 100, -15)),
            // before 1980 (0, UTC; 315532801 at UTC-3:45): 1980-01-01 00:00:00,
            // the odd second dropped too
            (tm(1970, 1, 1, 0, 0, 0, 0), dt(0x0021_0000, 0, 0)),
            (tm(1979, 12, 31, 20, 15, 1, -13500), dt(0x0021_0000, 0, -15)),
            // after 2107 (4354819200, UTC): the last DOS second, 2107-12-31 23:59:58
            (tm(2108, 1, 1, 0, 0, 0, 0), dt(0xff9f_bf7d, 0, 0)),
            // 4102444799, UTC: an odd second is 1 s in the 10 ms field
            (tm(2099, 12, 31, 23, 59, 59, 0), dt(0xef9f_bf7d, 100, 0)),
        ];
        for (t, want) in cases {
            assert_eq!(dos_stamp_tm(t), want, "{t:?}");
        }
        // the UTC offset byte: valid bit and the signed 7-bit offset
        assert_eq!(tz_byte(0), 0x80);
        assert_eq!(tz_byte(22), 0x96);
        assert_eq!(tz_byte(-15), 0xF1);
    }

    /// A name, and C's sfn_basis (basis, lossy, exact) and valid_name.
    type BasisCase = (Vec<u16>, &'static [u8; 11], bool, bool, bool);

    #[test]
    fn short_name_basis_and_validity_match_c() {
        let cases: Vec<BasisCase> = vec![
            (units("Hello World.txt"), b"HELLOWORTXT", true, false, true),
            (units("readme.md"), b"README  MD ", false, false, true),
            (units("FOO.BAR"), b"FOO     BAR", false, true, true),
            (units("ABCDEFGHIJ.TXT"), b"ABCDEFGHTXT", true, false, true),
            (units(".hidden"), b"HIDDEN     ", true, false, true),
            (units("a.b.c.d"), b"ABC     D  ", true, false, true),
            (units("Größe Datei.bin"), b"GR__EDATBIN", true, false, true),
            (units("x+y=z"), b"X_Y_Z      ", true, false, true),
            (
                units("LONGEXTENSION.html"),
                b"LONGEXTEHTM",
                true,
                false,
                true,
            ),
            (units("é"), b"_          ", true, false, true),
            (units("NAME"), b"NAME       ", false, true, true),
            (units("name"), b"NAME       ", false, false, true),
            (units("A B.C"), b"AB      C  ", true, false, true),
            (units("...x"), b"_       X  ", true, false, true),
            (units("abc."), b"ABC        ", false, false, false),
            (units("12345678.123"), b"12345678123", false, true, true),
            (
                vec![0xE5, u16::from(b'b'), u16::from(b'c')],
                b"_BC        ",
                true,
                false,
                true,
            ),
        ];
        for (u, basis, lossy, exact, valid) in cases {
            let (b, l, e) = sfn_basis(&u);
            assert_eq!(&b, basis, "{u:?}");
            assert_eq!((l, e, valid_name(&u)), (lossy, exact, valid), "{u:?}");
        }
        // what FAT and exFAT refuse
        for bad in [
            "", ".", "..", "a ", "a.", "a:b", "a\\b", "a?", "a*", "a|b", "a<b", "a\"b",
        ] {
            assert!(!valid_name(&units(bad)), "{bad:?}");
        }
        assert!(!valid_name(&[u16::from(b'a'), 0x1F]));
        assert!(!valid_name(&units(&"x".repeat(256))));
        assert!(valid_name(&units(&"x".repeat(255))));
        assert!(valid_name(&units(".a")));
    }

    #[test]
    fn short_name_alias_skips_names_in_use_as_c_does() {
        // a folder with HELLOW~1.TXT, README.MD, an LFN entry that looks
        // like HELLOW~2.TXT (not a name), a deleted FOO.BAR and NAME
        let mut dir = vec![0u8; 32 * 8];
        dir[0..11].copy_from_slice(b"HELLOW~1TXT");
        dir[11] = 0x20;
        dir[32..43].copy_from_slice(b"README  MD ");
        dir[43] = 0x20;
        dir[64..75].copy_from_slice(b"HELLOW~2TXT");
        dir[75] = 0x0F;
        dir[96..107].copy_from_slice(b"FOO     BAR");
        dir[96] = 0xE5;
        dir[107] = 0x20;
        dir[128..139].copy_from_slice(b"NAME       ");
        dir[139] = 0x20;
        let cases: [(&str, bool, &[u8; 11]); 7] = [
            ("Hello World.txt", true, b"HELLOW~2TXT"),
            // an exact 8.3 name already taken: a ~1 alias and a long name
            ("README.MD", true, b"README~1MD "),
            ("readme.md", true, b"README~1MD "),
            // a deleted entry's name is free again: no long name needed
            ("FOO.BAR", false, b"FOO     BAR"),
            ("NAME", true, b"NAME~1     "),
            ("name", true, b"NAME~1     "),
            ("x+y=z", true, b"X_Y_Z~1    "),
        ];
        for (name, lfn, sfn) in cases {
            assert_eq!(sfn_alias(&units(name), &dir), Some((*sfn, lfn)), "{name}");
        }
        // the end of the folder (a 0 entry) ends the search
        dir[0] = 0;
        assert_eq!(
            sfn_alias(&units("README.MD"), &dir),
            Some((*b"README  MD ", false))
        );
    }

    /// fat.c sfn_checksum (U2's), for building the expected entries here.
    fn sfn_checksum_ref(name: &[u8]) -> u8 {
        name[..11].iter().fold(0u8, |s, &c| {
            ((s & 1) << 7).wrapping_add(s >> 1).wrapping_add(c)
        })
    }

    /// exfat.c exfat_set_checksum (U2's).
    fn set_checksum_ref(set: &[u8]) -> u16 {
        let mut c: u16 = 0;
        for (i, &b) in set.iter().enumerate() {
            if i != 2 && i != 3 {
                c = (if c & 1 != 0 { 0x8000u16 } else { 0 })
                    .wrapping_add(c >> 1)
                    .wrapping_add(u16::from(b));
            }
        }
        c
    }

    /// exfat.c exfat_name_hash (U2's) with the harness's up-case table:
    /// a-z and U+00E0..U+00FE (but U+00F7) minus 32.
    fn name_hash_ref(u: &[u16]) -> u16 {
        let mut h: u16 = 0;
        for &c in u {
            let up = if (0x61..=0x7A).contains(&c) || ((0xE0..=0xFE).contains(&c) && c != 0xF7) {
                c - 32
            } else {
                c
            };
            for b in up.to_le_bytes() {
                h = (if h & 1 != 0 { 0x8000u16 } else { 0 })
                    .wrapping_add(h >> 1)
                    .wrapping_add(u16::from(b));
            }
        }
        h
    }

    fn rust_clock() -> EntryData {
        EntryData {
            first: 0,
            size: 0,
            // time(NULL) under faketime, and an mtime of 1700000000, both UTC
            now: dos_stamp_tm(tm(2024, 3, 4, 5, 6, 7, 0)),
            modt: dos_stamp_tm(tm(2023, 11, 14, 22, 13, 20, 0)),
        }
    }

    const FAT32: &str = concat!(
        "43780074000000ffffffff0f001bffffffffffffffffffffffff0000ffffffff",
        "02610020006c006f006e000f001b670020006e0061006d00650000002e007400",
        "01480065006c006c006f000f001b200057006f0072006c00640000002c002000",
        "48454c4c4f577e31545854200064c328645864581200aab16e575634e8030000",
    );
    const FAT32SHORT: &str = "524541444d4520204d4420200064c328645864580000aab16e574d0005000000";
    const EXFAT: &str = concat!(
        "8504b39920000000c3286458aab16e57c3286458640080808000000000000000",
        "c003002670d3000015cd5b070000000000000000efcdab0015cd5b0700000000",
        "c10047007200f600df00650020004400610074006500690020006d0069007400",
        "c1002000650069006e0065006d0020006c0061006e00670065006e0020004e00",
        "c10061006d0065006e002e00620069006e000000000000000000000000000000",
    );
    const EXFAT0: &str = concat!(
        "8504fda620000000c3286458aab16e57c3286458640080808000000000000000",
        "c001002670d30000000000000000000000000000000000000000000000000000",
        "c10047007200f600df00650020004400610074006500690020006d0069007400",
        "c1002000650069006e0065006d0020006c0061006e00670065006e0020004e00",
        "c10061006d0065006e002e00620069006e000000000000000000000000000000",
    );
    const EXFATREPL: &str = concat!(
        "8504866520000000c3286458aab16e57c3286458640080808000000000000000",
        "c003002670d30000001000000000000000000000785634000010000000000000",
        "c10047007200f600df00650020004400610074006500690020006d0069007400",
        "c1002000650069006e0065006d0020006c0061006e00670065006e0020004e00",
        "c10061006d0065006e002e00620069006e000000000000000000000000000000",
    );
    const EXFATGROW: &str = concat!(
        "85047df520000000c3286458aab16e57c3286458640080808000000000000000",
        "c001002670d30000000001000000000000000000785634000000010000000000",
        "c10047007200f600df00650020004400610074006500690020006d0069007400",
        "c1002000650069006e0065006d0020006c0061006e00670065006e0020004e00",
        "c10061006d0065006e002e00620069006e000000000000000000000000000000",
    );

    #[test]
    fn fat_entries_are_byte_for_byte_those_of_c() {
        // the image is compared byte for byte with v1.3.0's: the long-name
        // entries (order, checksum, 0x0000 then 0xFFFF padding), the short
        // entry's times and the high word of the cluster
        let u = units("Hello World, a long name.txt");
        let sfn = b"HELLOW~1TXT";
        let cks = sfn_checksum_ref(sfn);
        let ed = EntryData {
            first: 0x0012_3456,
            size: 1000,
            ..rust_clock()
        };
        assert_eq!(fat_entries(&u, sfn, true, cks, &ed), unhex(FAT32));
        let ed = EntryData {
            first: 77,
            size: 5,
            ..rust_clock()
        };
        let sfn = b"README  MD ";
        let got = fat_entries(&units("R"), sfn, false, sfn_checksum_ref(sfn), &ed);
        assert_eq!(got, unhex(FAT32SHORT));
    }

    #[test]
    fn exfat_entry_sets_are_byte_for_byte_those_of_c() {
        // name split over three name entries, NoFatChain only when there is
        // data, UTC offsets of creation and modification
        let u = units("Größe Datei mit einem langen Namen.bin");
        let hash = name_hash_ref(&u);
        for (first, size, want) in [(0x00AB_CDEF, 123_456_789, EXFAT), (0, 0, EXFAT0)] {
            let ed = EntryData {
                first,
                size,
                ..rust_clock()
            };
            let mut f = exfat_entries(&u, hash, true, &ed);
            let cks = set_checksum_ref(&f);
            wr16(&mut f[2..], cks);
            assert_eq!(f, unhex(want), "first {first}");
        }
    }

    #[test]
    fn growing_an_exfat_folder_rewrites_only_its_size_and_clusters() {
        // patch_replace with size_only (grow_dir): timestamps untouched
        let v = Vol {
            fs: FS_EXFAT,
            ..Vol::default()
        };
        let mut set = unhex(EXFATREPL);
        let r = Repl {
            first: 0x0034_5678,
            size: 65536,
            mtime: 1_700_000_000,
            size_only: true,
            nofat: false,
        };
        patch_replace(&v, &mut set, &r);
        assert_eq!(set, unhex(EXFATGROW));
    }

    fn runs() -> Vec<FreeRun> {
        [(2, 3), (10, 20), (40, 8), (60, 42)]
            .iter()
            .map(|&(start, len)| FreeRun { start, len })
            .collect()
    }

    const BEST_FIT: &[(u32, u32, u32, u32)] = &[
        (1, 0, 0, 2),
        (3, 0, 0, 2),
        (4, 0, 0, 40),
        (8, 0, 0, 40),
        (9, 0, 0, 10),
        (20, 0, 0, 10),
        (21, 0, 0, 60),
        (42, 0, 0, 60),
        (43, 0, 0, 0),
        (1, 12, 5, 10),
        (3, 12, 5, 2),
        (4, 12, 5, 40),
        (8, 12, 5, 40),
        (9, 12, 5, 17),
        (20, 12, 5, 60),
        (21, 12, 5, 60),
        (42, 12, 5, 60),
        (43, 12, 5, 0),
        (1, 60, 10, 2),
        (3, 60, 10, 2),
        (4, 60, 10, 40),
        (8, 60, 10, 40),
        (9, 60, 10, 10),
        (20, 60, 10, 10),
        (21, 60, 10, 70),
        (42, 60, 10, 0),
        (43, 60, 10, 0),
        (1, 95, 7, 2),
        (3, 95, 7, 2),
        (4, 95, 7, 40),
        (8, 95, 7, 40),
        (9, 95, 7, 10),
        (20, 95, 7, 10),
        (21, 95, 7, 60),
        (42, 95, 7, 0),
        (43, 95, 7, 0),
        (1, 2, 3, 40),
        (3, 2, 3, 40),
        (4, 2, 3, 40),
        (8, 2, 3, 40),
        (9, 2, 3, 10),
        (20, 2, 3, 10),
        (21, 2, 3, 60),
        (42, 2, 3, 60),
        (43, 2, 3, 0),
    ];
    const JOURNAL_SPACE: &[(u32, u32, u32)] = &[
        (1, 0, 101),
        (3, 0, 99),
        (4, 0, 98),
        (8, 0, 94),
        (9, 0, 93),
        (20, 0, 82),
        (21, 0, 81),
        (42, 0, 60),
        (43, 0, 0),
        (1, 3, 101),
        (3, 3, 99),
        (4, 3, 98),
        (8, 3, 94),
        (9, 3, 93),
        (20, 3, 82),
        (21, 3, 81),
        (42, 3, 60),
        (43, 3, 0),
        (1, 20, 101),
        (3, 20, 99),
        (4, 20, 98),
        (8, 20, 94),
        (9, 20, 93),
        (20, 20, 82),
        (21, 20, 81),
        (42, 20, 60),
        (43, 20, 0),
        (1, 30, 101),
        (3, 30, 99),
        (4, 30, 98),
        (8, 30, 94),
        (9, 30, 93),
        (20, 30, 10),
        (21, 30, 0),
        (42, 30, 0),
        (43, 30, 0),
        (1, 40, 101),
        (3, 40, 45),
        (4, 40, 44),
        (8, 40, 40),
        (9, 40, 21),
        (20, 40, 10),
        (21, 40, 0),
        (42, 40, 0),
        (43, 40, 0),
        (1, 42, 47),
        (3, 42, 45),
        (4, 42, 44),
        (8, 42, 40),
        (9, 42, 21),
        (20, 42, 10),
        (21, 42, 0),
        (42, 42, 0),
        (43, 42, 0),
        (1, 50, 47),
        (3, 50, 45),
        (4, 50, 44),
        (8, 50, 40),
        (9, 50, 21),
        (20, 50, 10),
        (21, 50, 0),
        (42, 50, 0),
        (43, 50, 0),
    ];
    const FREE_NEAR: &[(u32, u32, u32, u32)] = &[
        (2, 0, 0, 3),
        (4, 0, 0, 10),
        (9, 0, 0, 10),
        (29, 0, 0, 40),
        (47, 0, 0, 60),
        (100, 0, 0, 101),
        (101, 0, 0, 2),
        (2, 12, 5, 3),
        (4, 12, 5, 10),
        (9, 12, 5, 10),
        (29, 12, 5, 40),
        (47, 12, 5, 60),
        (100, 12, 5, 101),
        (101, 12, 5, 2),
        (2, 60, 10, 3),
        (4, 60, 10, 10),
        (9, 60, 10, 10),
        (29, 60, 10, 40),
        (47, 60, 10, 70),
        (100, 60, 10, 101),
        (101, 60, 10, 2),
        (2, 95, 7, 3),
        (4, 95, 7, 10),
        (9, 95, 7, 10),
        (29, 95, 7, 40),
        (47, 95, 7, 60),
        (100, 95, 7, 2),
        (101, 95, 7, 2),
        (2, 2, 3, 10),
        (4, 2, 3, 10),
        (9, 2, 3, 10),
        (29, 2, 3, 40),
        (47, 2, 3, 60),
        (100, 2, 3, 101),
        (101, 2, 3, 10),
    ];

    #[test]
    fn best_fit_takes_the_smallest_run_that_holds_the_file() {
        // smallest fit leaves big runs for big files; 'keep' (the file's
        // clusters while a folder grows) is never handed out
        let fr = runs();
        for &(n, ks, kl, want) in BEST_FIT {
            let keep = FreeRun { start: ks, len: kl };
            assert_eq!(best_fit_in(&fr, n, keep), want, "n {n} keep {keep:?}");
        }
    }

    #[test]
    fn journal_goes_last_in_the_highest_run_that_leaves_room() {
        // the defragmenter fills from the start, so the journal file takes
        // the end of the highest run that still leaves 'keep' clusters in
        // one piece (or the largest run untouched)
        let fr = runs();
        for &(ncl, keep, want) in JOURNAL_SPACE {
            assert_eq!(
                journal_space_in(&fr, ncl, keep),
                want,
                "ncl {ncl} keep {keep}"
            );
        }
        assert_eq!(journal_space_in(&[], 1, 0), 0);
    }

    #[test]
    fn a_folder_grows_into_the_next_free_cluster_wrapping_around() {
        let mut v = Vol {
            ncl: 100,
            busy: vec![0u64; 2],
            ..Vol::default()
        };
        for c in 2..102u32 {
            let free = c < 5 || (10..30).contains(&c) || (40..48).contains(&c) || c >= 60;
            if !free {
                bit_set(&mut v.busy, u64::from(c - 2));
            }
        }
        for &(after, ks, kl, want) in FREE_NEAR {
            let keep = FreeRun { start: ks, len: kl };
            assert_eq!(
                free_near(&v, after, keep),
                want,
                "after {after} keep {keep:?}"
            );
        }
    }

    fn errors(r: &Run) -> Vec<(String, String)> {
        r.captured
            .iter()
            .filter_map(|o| match o {
                Out::Event(e) if e["event"] == "error" => Some((
                    e["code"].as_str().unwrap_or("").to_string(),
                    e["message"].as_str().unwrap_or("").to_string(),
                )),
                _ => None,
            })
            .collect()
    }

    /// copy_into on a volume that is never reached: the source or the
    /// destination path is refused first.
    fn refused(fs: i32, src: &str, dst: &str) -> (i32, Vec<(String, String)>) {
        install(Run::default());
        let mut v = Vol {
            fs,
            cs: 4096,
            ..Vol::default()
        };
        let rc = copy_into(&mut v, src, dst, false, false, None, None);
        let r = uninstall().unwrap_or_default();
        (rc, errors(&r))
    }

    fn scratch(tag: &str) -> std::path::PathBuf {
        let p = std::env::temp_dir().join(format!("xfdefrag-copy-{}-{tag}", std::process::id()));
        let _ = std::fs::remove_dir_all(&p);
        let _ = std::fs::create_dir_all(&p);
        p
    }

    #[test]
    fn a_source_that_is_missing_or_not_a_file_is_refused_with_the_c_codes() {
        // the app shows these codes: they must be those of v1.3.0
        let d = scratch("src");
        let missing = d.join("nope");
        let missing = missing.to_str().unwrap_or("");
        let (rc, e) = refused(FS_FAT32, missing, "/X");
        assert_eq!(rc, MV_ERR);
        assert_eq!(
            e,
            vec![(
                "no_such_file".to_string(),
                format!("{missing}: No such file or directory")
            )]
        );
        let ds = d.to_str().unwrap_or("");
        let (rc, e) = refused(FS_FAT32, ds, "/X");
        assert_eq!(rc, MV_ERR);
        assert_eq!(
            e,
            vec![(
                "no_such_file".to_string(),
                format!("{ds}: not a regular file")
            )]
        );
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn fat_refuses_files_of_4_gib_and_more_but_exfat_does_not_stop_there() {
        let d = scratch("big");
        let big = d.join("big.bin");
        let f = std::fs::File::create(&big).ok();
        // sparse: takes no space
        let made = f.map(|f| f.set_len(0x1_0000_0000).is_ok()).unwrap_or(false);
        if made {
            let bs = big.to_str().unwrap_or("");
            let (rc, e) = refused(FS_FAT32, bs, "/B");
            assert_eq!(rc, MV_ERR);
            assert_eq!(
                e,
                vec![(
                    "too_large".to_string(),
                    format!("{bs} is larger than 4 GiB, the limit for FAT; use exFAT")
                )]
            );
            // exFAT goes on to the destination (here: a path too long)
            let long = format!("/{}/", "a".repeat(2045));
            let (rc, e) = refused(FS_EXFAT, bs, &long);
            assert_eq!(rc, MV_ERR);
            assert_eq!(e[0].0, "invalid_name");
        }
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn a_destination_path_past_2047_bytes_is_refused_as_c_does() {
        // C builds the path in a char[2048]: a folder path that fits, plus
        // the source's name that does not, is an error, not silently cut.
        // (A path already too long goes through vol_find_path first: U2.)
        let d = scratch("long");
        let src = d.join("f.bin");
        let _ = std::fs::write(&src, b"x");
        let s = src.to_str().unwrap_or("");
        let near = format!("/{}/", "a".repeat(2045));
        let (rc, e) = refused(FS_FAT32, s, &near);
        assert_eq!(rc, MV_ERR);
        assert_eq!(
            e,
            vec![(
                "invalid_name".to_string(),
                "destination path too long".to_string()
            )]
        );
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn fit_path_cuts_like_a_char_2048_buffer() {
        assert_eq!(fit_path("/a/b"), ("/a/b".to_string(), false));
        let s = "é".repeat(1024); // 2048 bytes
        let (p, cut) = fit_path(&s);
        assert!(cut);
        assert_eq!(p.len(), 2046); // not inside a character
        let s = "a".repeat(2047);
        assert_eq!(fit_path(&s), (s.clone(), false));
    }
}
