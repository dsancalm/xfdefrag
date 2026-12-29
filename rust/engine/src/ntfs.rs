//! NTFS (ADR-032): the master file table, the streams of each file as nodes,
//! the changes to their lists of runs, the dirty mark and the log.
//!
//! What the rest of the engine sees is the same as with exFAT. Cluster `c` of
//! the engine is cluster `c - 2` of NTFS. Every stream or attribute that has
//! clusters of its own is a node, because each one moves by itself, and its
//! logical clusters are only those that exist: the holes of sparse and
//! compressed files are kept in the list of runs, but they are not counted.
//!
//! Written from the public documentation of the format (Windows Internals, the
//! documentation of the Linux drivers) and from volumes made by Windows; there
//! is no code from ntfs-3g or mkntfs here, since their licence does not allow
//! it.

use std::collections::hash_map::{Entry, HashMap};
use std::collections::HashSet;

use crate::defrag::{MV_ERR, MV_NOSPACE, MV_OK, MV_STOPPED};
use crate::disk::{disk_in_use, disk_read, disk_read_quiet, disk_sync, disk_write, Disk};
use crate::errmsg;
use crate::out::{errcode, stopped};
use crate::util::{bit_set, rd16, rd32, rd64, sanitize_display, utf16_to_utf8, wr16, wr32, Owners};
use crate::vol::{
    boot_parse, cl_busy, cl_off, commit_add_span, node_append, node_new, node_path, vol_free_count,
    Boot, Commit, Extent, Node, Vol, FS_NTFS, NF_MOVABLE, NF_WHOLE, N_DIR, N_FILE, N_ROOT, N_SYS,
    OWNER_NONE,
};

/// Attribute types.
const AT_LIST: u32 = 0x20;
const AT_NAME: u32 = 0x30;
const AT_LABEL: u32 = 0x60;
const AT_VOLINFO: u32 = 0x70;
const AT_DATA: u32 = 0x80;
const AT_INDEX: u32 = 0xA0;
const AT_END: u32 = 0xFFFF_FFFF;

/// Attribute flags: compressed, sparse.
const AF_COMPRESSED: u16 = 0x00FF;
const AF_SPARSE: u16 = 0x8000;

/// File records with a fixed number.
const R_MIRROR: u64 = 1;
const R_LOG: u64 = 2;
const R_VOLUME: u64 = 3;
const R_ROOT: u32 = 5;
const R_BITMAP: u32 = 6;
const R_BADCLUS: u32 = 8;
const R_EXTEND: u32 = 11;
/// The first record that is not the system's. Windows only uses 16 to 23 for
/// files it makes while checking a volume.
const R_USER: u32 = 16;

/// $VOLUME_INFORMATION: the volume must be checked.
const VOL_DIRTY: u16 = 0x0001;
/// What Windows still has to do on the volume: check it, change the size of
/// the log, upgrade it, delete the change journal, finish a check.
const VOL_PENDING: u16 = 0x4017;

/// Files with the copies of a volume that Windows keeps ("previous versions")
/// have this at the end of their names, after the identifier of the copy.
const SNAPSHOT: &str = "{3808876b-c176-4e48-b7ae-04046e6cc752}";

/// The stretch of a stream's list of runs that one file record keeps.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Piece {
    /// the file record, and the number of the attribute in it
    rec: u32,
    id: u16,
    /// logical clusters [first, first+n) of the node
    first: u32,
    n: u32,
    /// bytes that its list of runs may take in the record
    room: u32,
}

/// Places of the volume, in order: (offset, bytes).
type Places = Vec<(u64, u64)>;

/// What `Vol` keeps of an NTFS volume.
#[derive(Debug, Default)]
pub struct Nt {
    g: Boot,
    /// where $MFT is
    mft: Places,
    /// how many of its first records are repeated in $MFTMirr
    mirrored: u32,
    /// per node, in logical order
    pieces: Vec<Vec<Piece>>,
    /// clusters marked bad, sorted
    pub bad: Vec<u32>,
    /// why nothing can be written on this volume: error code and message
    pub refused: Option<Refusal>,
    /// files marked NF_STUCK so far
    pub stuck: u32,
}

impl Nt {
    pub fn g(&self) -> Boot {
        self.g
    }
}

// ------------------------------------------------------------------
// Records and attributes
// ------------------------------------------------------------------

/// The numbers at the end of each 512 bytes of a record tell whether all of
/// it was written. Puts back the bytes they replace; false if they do not
/// match.
fn unprotect(r: &mut [u8]) -> bool {
    let at = usize::from(rd16(&r[4..]));
    let n = usize::from(rd16(&r[6..]));
    if n < 2 || at % 2 != 0 || at + 2 * n > 510 || (n - 1) * 512 > r.len() {
        return false;
    }
    let usn = [r[at], r[at + 1]];
    for k in 1..n {
        let e = k * 512 - 2;
        if r[e..e + 2] != usn {
            return false;
        }
        r[e] = r[at + 2 * k];
        r[e + 1] = r[at + 2 * k + 1];
    }
    true
}

/// The opposite of `unprotect`, with the next number.
pub fn protect(r: &mut [u8]) {
    let at = usize::from(rd16(&r[4..]));
    let n = usize::from(rd16(&r[6..]));
    let usn = match rd16(&r[at..]) {
        0xFFFE.. => 1,
        u => u + 1,
    };
    wr16(&mut r[at..], usn);
    for k in 1..n {
        let e = k * 512 - 2;
        r[at + 2 * k] = r[e];
        r[at + 2 * k + 1] = r[e + 1];
        wr16(&mut r[e..], usn);
    }
}

/// A run of the list: clusters of NTFS from `lcn` on (None: a hole).
pub type Run = (Option<u64>, u64);

/// An attribute inside a record.
struct Attr<'a> {
    /// where it starts in the record
    at: usize,
    ty: u32,
    b: &'a [u8],
}

impl<'a> Attr<'a> {
    fn resident(&self) -> bool {
        self.b[8] == 0
    }
    fn id(&self) -> u16 {
        rd16(&self.b[14..])
    }
    fn flags(&self) -> u16 {
        rd16(&self.b[12..])
    }
    fn name(&self) -> Option<String> {
        let at = usize::from(rd16(&self.b[10..]));
        Some(utf16(self.b.get(at..at + 2 * usize::from(self.b[9]))?))
    }
    fn value(&self) -> Option<&'a [u8]> {
        let at = usize::from(rd16(&self.b[20..]));
        self.b
            .get(at..at.checked_add(rd32(&self.b[16..]) as usize)?)
    }
    /// The virtual clusters a non-resident one covers: [first, end).
    fn span(&self) -> (u64, u64) {
        (rd64(&self.b[16..]), rd64(&self.b[24..]).wrapping_add(1))
    }
    fn runs(&self) -> Option<Vec<Run>> {
        let (lo, end) = self.span();
        decode_runs(
            self.b.get(usize::from(rd16(&self.b[32..]))..)?,
            end.checked_sub(lo)?,
        )
    }
}

fn utf16(b: &[u8]) -> String {
    let u: Vec<u16> = b.as_chunks::<2>().0.iter().map(|c| rd16(c)).collect();
    utf16_to_utf8(&u, 1024)
}

/// The attributes of a record; None if it makes no sense.
fn attrs(r: &[u8]) -> Option<Vec<Attr<'_>>> {
    let mut at = usize::from(rd16(&r[20..]));
    let used = rd32(&r[24..]) as usize;
    if used > r.len() || at < 42 || !at.is_multiple_of(8) {
        return None;
    }
    let mut out = Vec::new();
    loop {
        if at + 4 > used {
            return None;
        }
        let ty = rd32(&r[at..]);
        if ty == AT_END {
            return Some(out);
        }
        if at + 24 > used {
            return None;
        }
        let len = rd32(&r[at + 4..]) as usize;
        if len < 24 || !len.is_multiple_of(8) || len > used - at {
            return None;
        }
        let b = &r[at..at + len];
        if b[8] != 0 && len < 64 {
            return None;
        }
        out.push(Attr { at, ty, b });
        at += len;
    }
}

/// The list of runs in `b`, which has to cover `n` clusters. None if it does
/// not.
fn decode_runs(b: &[u8], n: u64) -> Option<Vec<Run>> {
    let mut out = Vec::new();
    let (mut at, mut lcn, mut total) = (0usize, 0i64, 0u64);
    loop {
        let h = *b.get(at)?;
        if h == 0 {
            return (total == n).then_some(out);
        }
        let (nl, no) = (usize::from(h & 15), usize::from(h >> 4));
        if nl == 0 || nl > 8 || no > 8 {
            return None;
        }
        let num = |b: &[u8]| {
            let mut x = [if b[b.len() - 1] & 0x80 != 0 { 0xFF } else { 0 }; 8];
            x[..b.len()].copy_from_slice(b);
            i64::from_le_bytes(x)
        };
        let len = num(b.get(at + 1..at + 1 + nl)?);
        if len <= 0 {
            return None;
        }
        total = total.checked_add(len as u64)?;
        if no == 0 {
            out.push((None, len as u64));
        } else {
            lcn = lcn.checked_add(num(b.get(at + 1 + nl..at + 1 + nl + no)?))?;
            out.push((Some(u64::try_from(lcn).ok()?), len as u64));
        }
        at += 1 + nl + no;
    }
}

/// The opposite of `decode_runs`.
pub fn encode_runs(runs: &[Run]) -> Vec<u8> {
    fn num(out: &mut Vec<u8>, x: i64) -> u8 {
        let b = x.to_le_bytes();
        let n = (1..8).find(|&n| {
            let sh = 64 - 8 * n as u32;
            x << sh >> sh == x
        });
        let n = n.unwrap_or(8);
        out.extend_from_slice(&b[..n]);
        n as u8
    }
    let mut out = Vec::new();
    let mut last = 0i64;
    for &(lcn, len) in runs {
        let h = out.len();
        out.push(0);
        let nl = num(&mut out, len as i64);
        let no = lcn.map_or(0, |l| {
            let d = l as i64 - last;
            last = l as i64;
            num(&mut out, d)
        });
        out[h] = no << 4 | nl;
    }
    out.push(0);
    out
}

// ------------------------------------------------------------------
// Straight from the disk (boot sector and records 0 to 3)
// ------------------------------------------------------------------

/// The parts of [off, off+len) of a stream that is at `p`; None past its end.
fn places(p: &[(u64, u64)], mut off: u64, mut len: u64) -> Option<Places> {
    let mut out = Vec::new();
    for &(at, n) in p {
        if off >= n {
            off -= n;
            continue;
        }
        let l = (n - off).min(len);
        out.push((at + off, l));
        len -= l;
        off = 0;
        if len == 0 {
            return Some(out);
        }
    }
    None
}

/// How a part of the disk is read; None: it failed.
type Reader<'a> = &'a mut dyn FnMut(&mut Disk, u64, &mut [u8]) -> Option<()>;

fn quiet(d: &mut Disk, o: u64, b: &mut [u8]) -> Option<()> {
    disk_read_quiet(d, o, b).ok()
}

/// What `f` finds with a reader that reports what it cannot read. Ok(None): it
/// makes no sense; Err: a read failed (reported) or was stopped.
fn reported<T>(f: impl FnOnce(Reader<'_>) -> Option<T>) -> Result<Option<T>, ()> {
    let mut failed = false;
    let r = f(&mut |d, o, b| {
        failed |= disk_read(d, o, b) < 0;
        (!failed).then_some(())
    });
    if failed {
        Err(())
    } else {
        Ok(r)
    }
}

/// A record from the disk, checked; None if it cannot be read or was not
/// completely written.
fn raw_record(
    d: &mut Disk,
    p: &[(u64, u64)],
    no: u64,
    rec: u32,
    read: Reader<'_>,
) -> Option<Vec<u8>> {
    let mut r = vec![0u8; rec as usize];
    let mut at = 0;
    for (o, l) in places(p, no * u64::from(rec), u64::from(rec))? {
        read(d, o, &mut r[at..at + l as usize])?;
        at += l as usize;
    }
    (r.starts_with(b"FILE") && unprotect(&mut r)).then_some(r)
}

/// One of the first records: $MFT always begins with 16 of them together
/// (`load_mft` checks it).
fn first_record(d: &mut Disk, g: &Boot, no: u64, read: Reader<'_>) -> Option<Vec<u8>> {
    raw_record(d, &[(g.mft, 16 * u64::from(g.rec))], no, g.rec, read)
}

/// Where the runs of a non-resident attribute are.
fn attr_places(g: &Boot, a: &Attr) -> Option<Places> {
    let cs = u64::from(g.cs);
    a.runs()?
        .iter()
        .map(|&(lcn, n)| {
            let l = lcn?;
            (l.checked_add(n)? <= u64::from(g.ncl)).then_some((l * cs, n * cs))
        })
        .collect()
}

/// The offset of the volume's flags in record 3 of the table at `base`: $MFT or
/// $MFTMirr.
fn flag_place(d: &mut Disk, g: &Boot, base: u64, read: Reader<'_>) -> Option<u64> {
    let r = raw_record(d, &[(base, 4 * u64::from(g.rec))], R_VOLUME, g.rec, read)?;
    let a = attrs(&r)?;
    let a = a.iter().find(|a| a.ty == AT_VOLINFO && a.resident())?;
    (a.value()?.len() >= 12).then_some(())?;
    let at = a.at + usize::from(rd16(&a.b[20..])) + 10;
    Some(base + R_VOLUME * u64::from(g.rec) + at as u64)
}

/// Whether the volume is marked dirty; true if that cannot be read.
pub fn ntfs_dirty(d: &mut Disk, g: &Boot) -> bool {
    let mut b = [0u8; 2];
    let Some(at) = flag_place(d, g, g.mft, &mut quiet) else {
        return true;
    };
    disk_read_quiet(d, at, &mut b).is_err() || rd16(&b) & VOL_DIRTY != 0
}

/// Sets or clears the dirty mark. Only two bytes change, always in the same
/// sector, so a cut cannot leave the record half written, and that is why it
/// needs no journal. The record in $MFT is the one that counts: it is the
/// first to say "dirty" and the last to say "clean". 0 or -1 (reported).
pub fn ntfs_set_dirty(d: &mut Disk, g: &Boot, dirty: bool) -> i32 {
    let first = match reported(|read| flag_place(d, g, g.mft, read)) {
        Ok(Some(at)) => at,
        Ok(None) => {
            errcode("inconsistent");
            errmsg!("the record with the state of the volume ($Volume) is damaged\n");
            return -1;
        }
        Err(()) => return -1,
    };
    let mut at = [Some(first), flag_place(d, g, g.mirr, &mut quiet)];
    if !dirty {
        at.reverse();
    }
    for at in at.into_iter().flatten() {
        let mut b = [0u8; 2];
        if disk_read(d, at, &mut b) < 0 {
            return -1;
        }
        let f = rd16(&b);
        wr16(&mut b, if dirty { f | VOL_DIRTY } else { f & !VOL_DIRTY });
        if disk_write(d, at, &b) < 0 || disk_sync(d) < 0 {
            return -1;
        }
    }
    0
}

/// Whether $MFT and $MFTMirr differ only in the dirty mark, which is in the first
/// one, as a cut between the two writes of `ntfs_set_dirty` leaves them, and
/// Windows is not using the volume. ntfs-3g does not mount it like that. The Linux
/// driver also marks $MFT first, but it writes the whole record, with another
/// update sequence number: that volume is only dirty.
pub fn ntfs_half_marked(d: &mut Disk, g: &Boot) -> bool {
    let Some(at) = flag_place(d, g, g.mft, &mut quiet) else {
        return false;
    };
    let at = (at - g.mft) as usize;
    let mut first = vec![0u8; 4 * g.rec as usize];
    let mut copy = first.clone();
    if disk_read_quiet(d, g.mft, &mut first).is_err()
        || disk_read_quiet(d, g.mirr, &mut copy).is_err()
    {
        return false;
    }
    let f = rd16(&first[at..]);
    wr16(&mut first[at..], f & !VOL_DIRTY);
    f & VOL_DIRTY != 0 && first == copy && matches!(ntfs_in_use(d, g), Ok(None))
}

// ------------------------------------------------------------------
// $LogFile
// ------------------------------------------------------------------
//
// Windows writes there what it is about to change, as our journal does. Before
// a run, once it is known that nothing is pending in it, it is filled with
// 0xFF, which is how a log that has not been used yet looks: what it said is
// about files that will no longer be in the same place. During the run, our
// journal goes in the second half of that space, so the volume needs no file
// for it. If Windows opens the volume before 'recover' does, it writes a log
// again, and that is how it is known that the journal is no longer there.
// ntfs-3g leaves an empty log as it is, so then 'recover' goes by what the
// records say, as on exFAT.

/// The state of the log.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Log {
    /// closed by Windows, with nothing pending
    Closed,
    /// filled with 0xFF, or a run was cut while doing it
    Empty,
    /// in use, or in a version that only Windows can finish
    Open,
    Damaged,
    /// a read failed (reported)
    Unreadable,
}

/// The first bytes of the log have both of its restart pages.
const LOG_HEAD: u64 = 64 << 10;
/// What is read of a restart page.
const LOG_PAGE: usize = 4096;

/// Where $LogFile is, from its record.
fn log_places(d: &mut Disk, g: &Boot, read: Reader<'_>) -> Option<Places> {
    let r = first_record(d, g, R_LOG, read)?;
    let a = attrs(&r)?;
    let a = a.iter().find(|a| a.ty == AT_DATA && a.b[9] == 0)?;
    if a.resident() || a.span().0 != 0 || a.span().1 * u64::from(g.cs) < rd64(&a.b[48..]) {
        return None;
    }
    let p = attr_places(g, a)?;
    (p.iter().map(|x| x.1).sum::<u64>() >= 2 * LOG_HEAD).then_some(p)
}

/// The state of the log, and where in it is the restart page that says so.
fn log_state(d: &mut Disk, p: &[(u64, u64)]) -> (Log, u64) {
    let mut b = vec![0u8; LOG_HEAD as usize];
    let mut at = 0;
    for (o, l) in places(p, 0, LOG_HEAD).unwrap_or_default() {
        if disk_read(d, o, &mut b[at..at + l as usize]) < 0 {
            return (Log::Unreadable, 0);
        }
        at += l as usize;
    }
    // the most recent of the two restart pages; the second one comes after
    // the first, whose size is in its header
    let mut best: Option<(u64, bool, usize)> = None;
    for at in [0, 4096, 8192, 16384, 32768] {
        let page = &mut b[at..at + LOG_PAGE];
        if !(page.starts_with(b"RSTR") || page.starts_with(b"CHKD")) || !unprotect(page) {
            continue;
        }
        let area = usize::from(rd16(&page[24..]));
        let version = (rd16(&page[28..]), rd16(&page[26..]));
        let Some(a) = page.get(area..area + 16) else {
            continue;
        };
        let closed = rd16(&a[12..]) == 0xFFFF || rd16(&a[14..]) & 0x0002 != 0;
        let lsn = rd64(a);
        if best.is_none_or(|(l, ..)| lsn > l) {
            best = Some((lsn, closed && version == (1, 1), at));
        }
    }
    match best {
        Some((_, true, at)) => (Log::Closed, at as u64),
        Some((_, false, at)) => (Log::Open, at as u64),
        // the page that counts goes last (log_empty): if a cut left it half
        // written, the other one was already empty
        None if b[..8192]
            .chunks(LOG_PAGE)
            .any(|p| p.iter().all(|&x| x == 0xFF)) =>
        {
            (Log::Empty, 0)
        }
        None => (Log::Damaged, 0),
    }
}

/// Where the log is, and its state. Err: a read failed (reported).
fn log_now(d: &mut Disk, g: &Boot) -> Result<(Places, Log), ()> {
    let Some(p) = reported(|read| log_places(d, g, read))? else {
        return Ok((Vec::new(), Log::Damaged));
    };
    match log_state(d, &p).0 {
        Log::Unreadable => Err(()),
        s => Ok((p, s)),
    }
}

/// Fills the whole log with 0xFF, the page that says that nothing is pending
/// last. 0 or -1.
fn log_empty(d: &mut Disk, p: &[(u64, u64)]) -> i32 {
    let size = p.iter().map(|x| x.1).sum();
    let at = log_state(d, p).1;
    let end = at + LOG_PAGE as u64;
    for (from, to) in [(0, at), (end, size), (at, end)] {
        if log_fill(d, p, from, to) < 0 {
            return -1;
        }
    }
    0
}

/// Fills [from, to) of the log with 0xFF. 0 or -1.
fn log_fill(d: &mut Disk, p: &[(u64, u64)], from: u64, to: u64) -> i32 {
    let ff = vec![0xFFu8; 1 << 20];
    for (mut o, mut l) in places(p, from, to - from).unwrap_or_default() {
        while l != 0 {
            let k = l.min(1 << 20);
            if disk_write(d, o, &ff[..k as usize]) < 0 {
                return -1;
            }
            o += k;
            l -= k;
        }
    }
    disk_sync(d)
}

/// The place for the journal: the largest piece of the log that is together
/// on the disk and leaves free the places where a driver looks for the start
/// of a log (its beginning and every power of two). (offset in the log, bytes)
fn log_room(p: &[(u64, u64)], want: u64) -> Option<(u64, u64)> {
    let size: u64 = p.iter().map(|x| x.1).sum();
    let mut best = (0, 0);
    let mut lo = LOG_HEAD;
    while lo < size {
        let (from, to) = (lo + LOG_HEAD, (2 * lo).min(size));
        let mut at = 0;
        for &(_, n) in p {
            let (a, b) = (from.max(at), to.min(at + n));
            at += n;
            if a < b && b - a > best.1 {
                best = (a, b - a);
            }
        }
        lo *= 2;
    }
    (best.1 >= 64 << 10).then_some((best.0, best.1.min(want)))
}

/// The bytes the journal takes on a volume of this size, as on exFAT.
fn journal_bytes(vol_bytes: u64) -> u64 {
    (vol_bytes / 128 / 4096 * 4096).clamp(256 << 10, 4 << 20)
}

/// Empties the log and says where our journal goes: offset in the volume and
/// bytes; (0, 0) if there is no room for it. None: it could not be written.
pub fn ntfs_journal_setup(d: &mut Disk, g: &Boot) -> Option<(u64, u32)> {
    let p = log_places(d, g, &mut quiet)?;
    if log_empty(d, &p) < 0 {
        return None;
    }
    Some(journal_place(&p, g).unwrap_or_default())
}

fn journal_place(p: &[(u64, u64)], g: &Boot) -> Option<(u64, u32)> {
    let (at, len) = log_room(p, journal_bytes(g.vol_bytes))?;
    Some((places(p, at, len)?[0].0, len as u32))
}

/// Removes our journal from the log: `all`, the whole log is emptied again,
/// because the run may have been cut while doing it. 0 or -1.
pub fn ntfs_journal_remove(d: &mut Disk, g: &Boot, all: bool) -> i32 {
    let Some(p) = log_places(d, g, &mut quiet) else {
        return -1;
    };
    if all {
        return log_empty(d, &p);
    }
    match log_room(&p, journal_bytes(g.vol_bytes)) {
        Some((at, len)) => log_fill(d, &p, at, at + len),
        None => 0,
    }
}

/// The bytes of the journal kept in the log, if nobody has opened the volume
/// since. `rerr`: they could not be read.
pub fn ntfs_disk_journal(d: &mut Disk, g: &Boot, rerr: &mut bool) -> Option<Vec<u8>> {
    let Ok((p, state)) = log_now(d, g) else {
        *rerr = true;
        return None;
    };
    if state != Log::Empty {
        return None;
    }
    let (at, len) = journal_place(&p, g)?;
    let mut b = vec![0u8; len as usize];
    if disk_read(d, at, &mut b) < 0 {
        *rerr = true;
        return None;
    }
    Some(b)
}

// ------------------------------------------------------------------
// Loading
// ------------------------------------------------------------------

/// The part of an attribute with clusters that one record keeps.
struct Frag {
    ty: u32,
    name: String,
    rec: u32,
    id: u16,
    flags: u16,
    lo: u64,
    end: u64,
    /// (size, initialized size); only the first part has them
    size: (u64, u64),
    runs: Vec<Run>,
    /// as in Piece
    room: u32,
}

/// What is read from the records of a file.
#[derive(Default)]
struct File {
    seq: u16,
    dir: bool,
    /// parent folder's record and name
    name: Option<(u32, String)>,
    /// that name is the short one for DOS
    dos: bool,
    /// its attributes are in other records too
    list: bool,
    /// size of the data kept in the record itself
    small: u64,
    frags: Vec<Frag>,
}

/// Reads the attributes of record `no` into `f`; None if it makes no sense.
fn read_attrs(r: &[u8], no: u32, f: &mut File) -> Option<()> {
    let all = attrs(r)?;
    // what is free in the record is shared by the lists that can grow
    let lists = all.iter().filter(|a| !a.resident()).count().max(1);
    let free = (r.len() - rd32(&r[24..]) as usize) / lists / 8 * 8;
    for a in all {
        if a.resident() {
            let v = a.value()?;
            match a.ty {
                AT_LIST => f.list = true,
                AT_DATA if a.b[9] == 0 => f.small = v.len() as u64,
                AT_NAME => {
                    let n = v.get(66..66 + 2 * usize::from(*v.get(64)?))?;
                    // the short DOS name, only if there is no other
                    if v[65] != 2 || f.name.is_none() {
                        f.name = Some((rd32(v), utf16(n)));
                        f.dos = v[65] == 2;
                    }
                }
                _ => {}
            }
            continue;
        }
        if a.ty == AT_LIST {
            f.list = true;
        }
        let (lo, end) = a.span();
        f.frags.push(Frag {
            ty: a.ty,
            name: a.name()?,
            rec: no,
            id: a.id(),
            flags: a.flags(),
            lo,
            end,
            size: (rd64(&a.b[48..]), rd64(&a.b[56..])),
            runs: a.runs()?,
            room: (a.b.len() - usize::from(rd16(&a.b[32..])) + free) as u32,
        });
    }
    Some(())
}

/// The longest list of attributes of a record that is read.
const LIST_MAX: u64 = 1 << 20;

/// Where $MFT is: its list of runs may be in several records of $MFT itself,
/// each one in the part that the previous ones tell. None if it makes no
/// sense.
fn load_mft(d: &mut Disk, g: &Boot, read: Reader<'_>) -> Option<(Places, u64)> {
    let r = first_record(d, g, 0, read)?;
    let all = attrs(&r)?;
    let a = all.iter().find(|a| a.ty == AT_DATA && !a.resident())?;
    if a.span().0 != 0 || a.b[9] != 0 {
        return None;
    }
    let mut p = attr_places(g, a)?;
    let size = rd64(&a.b[56..]);
    let mut next = a.span().1;
    if p.first()?.0 != g.mft || places(&p, 0, 16 * u64::from(g.rec))?.len() != 1 {
        return None;
    }
    if let Some(l) = all.iter().find(|a| a.ty == AT_LIST) {
        let list = if l.resident() {
            l.value()?.to_vec()
        } else {
            let p = attr_places(g, l)?;
            let size = rd64(&l.b[48..]);
            if size > LIST_MAX {
                return None;
            }
            let mut b = vec![0; size as usize];
            let mut o = 0;
            for (at, n) in places(&p, 0, size)? {
                read(d, at, &mut b[o..o + n as usize])?;
                o += n as usize;
            }
            b
        };
        let mut e = &list[..];
        while e.len() >= 26 {
            let len = usize::from(rd16(&e[4..]));
            if len < 26 || len > e.len() {
                return None;
            }
            if rd32(e) == AT_DATA && e[6] == 0 && rd64(&e[8..]) != 0 {
                let no = rd64(&e[16..]) & 0xFFFF_FFFF_FFFF;
                let r = raw_record(d, &p, no, g.rec, read)?;
                let id = rd16(&e[24..]);
                let all = attrs(&r)?;
                let a = all.iter().find(|a| a.ty == AT_DATA && a.id() == id)?;
                if a.resident() || a.span().0 != next || rd64(&r[32..]) & 0xFFFF_FFFF_FFFF != 0 {
                    return None;
                }
                p.extend(attr_places(g, a)?);
                next = a.span().1;
            }
            e = &e[len..];
        }
    }
    (p.iter().map(|x| x.1).sum::<u64>() >= size).then_some((p, size))
}

/// `ntfs_load`: the volume whose boot sector is `b` into the model. 0 or -1
/// (reported).
pub fn ntfs_load(v: &mut Vol, b: &[u8]) -> i32 {
    let g = boot_parse(b);
    if g.fs != FS_NTFS {
        errcode("unsupported");
        errmsg!("the NTFS boot sector has values that are not supported\n");
        return -1;
    }
    if v.d.size != 0 && g.vol_bytes - u64::from(g.ss) > v.d.size.wrapping_sub(v.d.base) {
        errmsg!("the NTFS file system is larger than its partition\n");
        return -1;
    }
    v.fs = FS_NTFS;
    v.fsname = "NTFS";
    (v.ss, v.cs, v.ncl, v.serial, v.vol_bytes) = (g.ss, g.cs, g.ncl, g.serial, g.vol_bytes);
    v.nfats = 1;
    v.nt.g = g;
    let (mft, bytes) = match reported(|read| load_mft(&mut v.d, &g, read)) {
        Ok(Some(m)) => m,
        Ok(None) => {
            errmsg!("{}", BAD_MFT.1);
            return -1;
        }
        Err(()) => return -1,
    };
    v.nt.mft = mft;
    let nrec = bytes / u64::from(g.rec);
    if nrec > u64::from(u32::MAX) || nrec < u64::from(R_USER) {
        errmsg!("the master file table ($MFT) has a size that makes no sense\n");
        return -1;
    }
    v.busy = vec![0u64; (g.ncl as usize).div_ceil(64)];
    v.owner = Owners::new(g.ncl as usize, OWNER_NONE);
    node_new(v, 0, N_ROOT, None);
    v.nt.pieces.push(Vec::new());

    // record number -> node; the parent of each node is a record number
    // until all are read
    let mut node_of = vec![OWNER_NONE; nrec as usize];
    // files with attributes in several records
    let mut spread: HashMap<u32, File> = HashMap::new();
    let mut extra: Vec<(u32, u16, File)> = Vec::new();
    let rs = g.rec as usize;
    let chunk = (4 << 20) / rs;
    let mut buf = Vec::new();
    let mut no = 0u32;
    while u64::from(no) < nrec {
        let n = chunk.min(nrec as usize - no as usize);
        buf.resize(n * rs, 0);
        let mut at = 0;
        let all = places(&v.nt.mft, u64::from(no) * rs as u64, (n * rs) as u64);
        // INFALLIBLE: load_mft checked that the places cover all the records
        for (o, l) in all.unwrap_or_default() {
            if disk_read(&mut v.d, o, &mut buf[at..at + l as usize]) < 0 {
                return -1;
            }
            at += l as usize;
        }
        for r in buf.chunks_exact_mut(rs) {
            let me = no;
            no += 1;
            let file = r.starts_with(b"FILE");
            if !r.starts_with(b"BAAD") && (!file || rd16(&r[22..]) & 1 == 0) {
                continue;
            }
            let mut f = File {
                seq: rd16(&r[16..]),
                dir: rd16(&r[22..]) & 2 != 0,
                ..File::default()
            };
            if !file || !unprotect(r) || read_attrs(r, me, &mut f).is_none() {
                errmsg!("file record {} of the $MFT is damaged\n", me);
                return -1;
            }
            // 0: a file of its own. The records of $MFT, which is number 0, have
            // its sequence number.
            let base = rd64(&r[32..]);
            if base != 0 {
                extra.push((base as u32, (base >> 48) as u16, f));
            } else if f.list {
                spread.insert(me, f);
            } else if add_file(v, me, f, &mut node_of) < 0 {
                return -1;
            }
            if u64::from(me) == R_VOLUME && read_volume(v, r).is_none() {
                errmsg!("the record with the state of the volume ($Volume) is damaged\n");
                return -1;
            }
        }
    }
    for (base, seq, f) in extra {
        let Some(b) = spread.get_mut(&base).filter(|b| b.seq == seq) else {
            errmsg!(
                "a file record belongs to another one that does not exist ({})\n",
                base
            );
            return -1;
        };
        b.frags.extend(f.frags);
        if f.name.is_some() && (b.name.is_none() || b.dos && !f.dos) {
            (b.name, b.dos) = (f.name, f.dos);
        }
        b.small = b.small.max(f.small);
    }
    let mut spread: Vec<(u32, File)> = spread.into_iter().collect();
    spread.sort_unstable_by_key(|x| x.0);
    for (no, f) in spread {
        if add_file(v, no, f, &mut node_of) < 0 {
            return -1;
        }
    }
    if set_parents(v, &node_of) < 0 || load_bitmap(v, &node_of) < 0 {
        return -1;
    }
    v.nt.mirrored = {
        let m = node_of[R_MIRROR as usize];
        let n = v.nodes.get(m as usize);
        if n.and_then(|n| n.ext.first()).map(|e| cl_off(v, e.pstart)) != Some(g.mirr) {
            errmsg!("the copy of the first file records ($MFTMirr) is not where it should be\n");
            return -1;
        }
        n.map_or(0, |n| (n.size / u64::from(g.rec)) as u32)
    };
    match refusal(v) {
        Ok(r) => v.nt.refused = r,
        Err(()) => return -1,
    }
    0
}

/// Label, version and flags, from record 3.
fn read_volume(v: &mut Vol, r: &[u8]) -> Option<()> {
    let all = attrs(r)?;
    let value = |ty| all.iter().find(|a| a.ty == ty).and_then(Attr::value);
    v.label = utf16(value(AT_LABEL).unwrap_or(&[]));
    sanitize_display(&mut v.label);
    let i = value(AT_VOLINFO).filter(|i| i.len() >= 12)?;
    v.was_dirty = rd16(&i[10..]) & VOL_PENDING != 0;
    if i[8] != 3 {
        v.nt.refused = Some((
            "unsupported",
            "this NTFS volume is from a version of Windows older than 2000; only NTFS 3.x can be \
             changed\n",
        ));
    }
    Some(())
}

/// The nodes of file `no`: its data (or the index of a folder) and every other
/// attribute with clusters. 0 or -1 (reported).
fn add_file(v: &mut Vol, no: u32, mut f: File, node_of: &mut [u32]) -> i32 {
    let system = no < R_USER && no != R_ROOT;
    let unnamed = f.name.is_none();
    let (parent, name) = f.name.unwrap_or((R_ROOT, format!("#{no}")));
    // what a file is called when it has no name, or a system one with DOS's
    let main_name = |ty: u32, n: &str| {
        if f.dir {
            ty == AT_INDEX && n == "$I30"
        } else {
            ty == AT_DATA && n.is_empty()
        }
    };
    let ni = if no == R_ROOT {
        0
    } else {
        let ty = if system || unnamed {
            N_SYS
        } else if f.dir {
            N_DIR
        } else {
            N_FILE
        };
        let ni = node_new(v, parent, ty, Some(&name));
        v.nt.pieces.push(Vec::new());
        ni
    };
    node_of[no as usize] = ni;
    v.nodes[ni as usize].size = f.small;
    v.nodes[ni as usize].valid = f.small;
    let movable = no >= R_USER && !unnamed && !name.to_ascii_lowercase().ends_with(SNAPSHOT);
    let ntype = v.nodes[ni as usize].ntype;
    if movable {
        v.nodes[ni as usize].flags |= NF_MOVABLE;
    }

    f.frags
        .sort_by(|a, b| (a.ty, &a.name, a.lo).cmp(&(b.ty, &b.name, b.lo)));
    for part in f.frags.chunk_by(|a, b| (a.ty, &a.name) == (b.ty, &b.name)) {
        let first = &part[0];
        let (ty, stream) = (first.ty, first.name.as_str());
        if no == R_BADCLUS && ty == AT_DATA {
            if stream == "$Bad" {
                bad_clusters(v, part);
            }
            continue;
        }
        let target = if main_name(ty, stream) {
            ni
        } else {
            let full = if ty == AT_DATA {
                format!("{name}:{stream}")
            } else {
                format!("{name}:{stream}:{}", type_name(ty))
            };
            let ntype = match ntype {
                N_ROOT | N_SYS => N_SYS,
                _ => N_FILE,
            };
            let x = node_new(v, if ni == 0 { R_ROOT } else { parent }, ntype, Some(&full));
            v.nt.pieces.push(Vec::new());
            if movable {
                v.nodes[x as usize].flags |= NF_MOVABLE;
            }
            x
        };
        if add_runs(v, target, part).is_none() {
            let p = v.nodes[target as usize].name.clone().unwrap_or_default();
            errmsg!(
                "{}: its list of clusters is damaged (file record {})\n",
                p,
                no
            );
            return -1;
        }
    }
    0
}

fn type_name(ty: u32) -> &'static str {
    match ty {
        AT_LIST => "$ATTRIBUTE_LIST",
        0x50 => "$SECURITY_DESCRIPTOR",
        AT_INDEX => "$INDEX_ALLOCATION",
        0xB0 => "$BITMAP",
        0xC0 => "$REPARSE_POINT",
        0xE0 => "$EA",
        0x100 => "$LOGGED_UTILITY_STREAM",
        _ => "$ATTRIBUTE",
    }
}

fn bad_clusters(v: &mut Vol, part: &[Frag]) {
    let ncl = u64::from(v.ncl);
    for &(lcn, n) in part.iter().flat_map(|p| &p.runs) {
        let Some(l) = lcn else { continue };
        v.nt.bad
            .extend((l.min(ncl)..(l + n).min(ncl)).map(|c| c as u32 + 2));
    }
    v.nt.bad.sort_unstable();
}

/// The clusters of one attribute into node `ni`; None if its parts do not
/// follow each other or are not inside the volume.
fn add_runs(v: &mut Vol, ni: u32, part: &[Frag]) -> Option<()> {
    let ncl = u64::from(v.ncl);
    let cs = u64::from(v.cs);
    let n = &mut v.nodes[ni as usize];
    let mut vcn = 0;
    for p in part {
        if p.lo != vcn {
            return None;
        }
        vcn = p.end;
        let first = n.nclusters;
        for &(lcn, len) in &p.runs {
            let Some(l) = lcn else { continue };
            if l.checked_add(len)? > ncl || u64::from(n.nclusters) + len > ncl {
                return None;
            }
            node_append(n, l as u32 + 2, len as u32);
        }
        v.nt.pieces[ni as usize].push(Piece {
            rec: p.rec,
            id: p.id,
            first,
            n: n.nclusters - first,
            room: p.room,
        });
    }
    let holes = part[0].flags & (AF_COMPRESSED | AF_SPARSE) != 0;
    (n.size, n.valid) = part[0].size;
    if holes {
        // the engine counts what holds data in clusters that exist
        n.valid = u64::from(n.nclusters) * cs;
        n.flags |= NF_WHOLE;
    } else if u64::from(n.nclusters) != vcn || n.size.div_ceil(cs) > vcn || n.valid > n.size {
        return None;
    } else if n.ext.len() > 1 && ntfs_spare(v, ni) < LEAST_SPARE {
        v.nodes[ni as usize].flags |= NF_WHOLE;
    }
    Some(())
}

/// Node numbers instead of record numbers as parents. What is under $Extend is
/// the system's. 0 or -1 (reported).
fn set_parents(v: &mut Vol, node_of: &[u32]) -> i32 {
    for i in 1..v.nodes.len() {
        let p = v.nodes[i].parent;
        let pn = node_of.get(p as usize).copied().unwrap_or(OWNER_NONE);
        let folder = pn == 0
            || v.nodes
                .get(pn as usize)
                .is_some_and(|n| n.ntype == N_DIR || p == R_EXTEND);
        if !folder {
            let name = v.nodes[i].name.clone().unwrap_or_default();
            errmsg!("{}: the folder it says it is in does not exist\n", name);
            return -1;
        }
        v.nodes[i].parent = pn;
    }
    // 0: not known yet; 1: the user's; 2: the system's; 3: being looked at
    let mut kind = vec![0u8; v.nodes.len()];
    kind[0] = 1;
    let ext = node_of[R_EXTEND as usize];
    if let Some(k) = kind.get_mut(ext as usize) {
        *k = 2;
    }
    let mut path = Vec::new();
    for i in 1..v.nodes.len() {
        let mut cur = i;
        while kind[cur] == 0 {
            kind[cur] = 3;
            path.push(cur);
            cur = v.nodes[cur].parent as usize;
        }
        if kind[cur] == 3 {
            errmsg!(
                "{}: this folder is inside itself\n",
                node_path(v, cur as u32)
            );
            return -1;
        }
        let k = kind[cur];
        for x in path.drain(..) {
            kind[x] = k;
            let n = &mut v.nodes[x];
            if k != 2 || n.ntype == N_SYS {
                continue;
            }
            n.ntype = N_SYS;
            n.flags &= !NF_MOVABLE;
        }
    }
    // each file once, even if it has several streams
    for n in node_of.iter().filter_map(|&ni| v.nodes.get(ni as usize)) {
        match n.ntype {
            N_DIR => v.ndirs += 1,
            N_FILE => v.nfiles += 1,
            _ => {}
        }
    }
    0
}

/// $Bitmap, one bit per cluster. 0 or -1 (reported).
fn load_bitmap(v: &mut Vol, node_of: &[u32]) -> i32 {
    let ni = node_of[R_BITMAP as usize];
    let need = u64::from(v.ncl).div_ceil(8);
    let ok = v
        .nodes
        .get(ni as usize)
        .is_some_and(|n| n.nclusters != 0 && n.size >= need);
    if !ok {
        errmsg!("the map of clusters in use ($Bitmap) is damaged\n");
        return -1;
    }
    v.bmp_node = ni;
    v.bmp_mem = (need.div_ceil(u64::from(v.ss)) * u64::from(v.ss)) as u32;
    v.bmp = vec![0u8; v.bmp_mem as usize];
    v.bmp_dirty = vec![0u8; (v.bmp_mem / v.ss) as usize];
    let ext = v.nodes[ni as usize].ext.clone();
    for e in &ext {
        let at = u64::from(e.lstart) * u64::from(v.cs);
        let end = (at + u64::from(e.len) * u64::from(v.cs)).min(u64::from(v.bmp_mem));
        let off = cl_off(v, e.pstart);
        if at < end && disk_read(&mut v.d, off, &mut v.bmp[at as usize..end as usize]) < 0 {
            return -1;
        }
    }
    for (w, b) in v.busy.iter_mut().zip(v.bmp.chunks(8)) {
        let mut x = [0u8; 8];
        x[..b.len()].copy_from_slice(b);
        *w = u64::from_le_bytes(x);
    }
    if !v.ncl.is_multiple_of(64) {
        // the bits after the last cluster are set on the volume
        if let Some(w) = v.busy.last_mut() {
            *w &= (1u64 << (v.ncl % 64)) - 1;
        }
    }
    for i in 0..v.nt.bad.len() {
        bit_set(&mut v.busy, u64::from(v.nt.bad[i] - 2));
    }
    0
}

/// As fat_check_use, but only the clusters of each node are looked at: an NTFS
/// volume can have thousands of millions. 0 or -1 (reported).
pub fn ntfs_check_use(v: &mut Vol) -> i32 {
    let mut owned = 0u32;
    for (i, n) in v.nodes.iter().enumerate() {
        for e in &n.ext {
            owned += e.len;
            if let Some(c) = (e.pstart..e.pstart + e.len).find(|&c| !cl_busy(v, c)) {
                let p = node_path(v, i as u32);
                errmsg!("{} uses cluster {}, which is marked free\n", p, c);
                return -1;
            }
        }
    }
    for &c in &v.nt.bad {
        let o = v.owner[c as usize - 2];
        if o != OWNER_NONE {
            let p = node_path(v, o);
            errmsg!("{} uses cluster {}, which is marked bad\n", p, c);
            return -1;
        }
    }
    v.nbad = v.nt.bad.len() as u32;
    v.nlost = v.ncl - vol_free_count(v) - owned - v.nbad;
    0
}

/// An error code and its message.
pub type Refusal = (&'static str, &'static str);

const HIBERNATED: Refusal = (
    "hibernated",
    "Windows is hibernated on this drive, or it was turned off with fast startup, and it expects \
     to find everything as it left it. Start Windows and turn it off with the option Restart, or \
     hold Shift while choosing Shut down\n",
);
const BAD_MFT: Refusal = ("inconsistent", "the master file table ($MFT) is damaged\n");
const SNAPSHOTS: Refusal = (
    "snapshots",
    "this drive has restore points or previous versions of files made by Windows, and moving files \
     would damage them. Delete them in Windows (System Protection) first\n",
);
const UNFINISHED: Refusal = (
    "ntfs_log",
    "Windows did not finish with this drive: it was disconnected without ejecting it, or it is a \
     drive Windows starts from. Connect it to Windows and eject it, or turn that Windows off \
     completely\n",
);

/// Whether the file that Windows hibernates in, which is at `off`, is in use.
/// Once Windows has started from it, it says something else.
/// Err: it cannot be read (reported).
fn hibernated(d: &mut Disk, off: u64) -> Result<bool, ()> {
    let mut b = [0u8; 4];
    if disk_read(d, off, &mut b) < 0 {
        return Err(());
    }
    Ok(b.eq_ignore_ascii_case(b"hibr"))
}

/// Whether the file with this name keeps a restore point.
fn is_snapshot(name: &str) -> bool {
    name.len() > SNAPSHOT.len() && name.to_ascii_lowercase().ends_with(SNAPSHOT)
}

fn is_hiberfil(parent: u32, name: &str) -> bool {
    parent == R_ROOT && name.eq_ignore_ascii_case("hiberfil.sys")
}

/// Whether Windows is using the volume, for 'recover': as `refusal`, but a
/// record can be half written, so they are not all loaded. Err: a read failed
/// (reported).
pub(crate) fn ntfs_in_use(d: &mut Disk, g: &Boot) -> Result<Option<Refusal>, ()> {
    match log_now(d, g)?.1 {
        // nobody has opened it since the run emptied it
        Log::Empty => return Ok(None),
        Log::Closed => {}
        _ => return Ok(Some(UNFINISHED)),
    }
    let Some((mft, bytes)) = reported(|read| load_mft(d, g, read))? else {
        return Ok(Some(BAD_MFT));
    };
    // by file, as the name and the data can be in two of its records: those
    // that say whether Windows is using it, and where the data begin
    let (mut names, mut first) = (Vec::new(), HashMap::new());
    let rs = g.rec as usize;
    let (mut no, size) = (0, bytes / u64::from(g.rec) * u64::from(g.rec));
    let mut buf = vec![0u8; 1 << 20];
    while no * u64::from(g.rec) < size {
        let from = no * u64::from(g.rec);
        let n = (size - from).min(buf.len() as u64) as usize;
        let mut at = 0;
        // INFALLIBLE: load_mft checked that the places cover all the records
        for (o, l) in places(&mft, from, n as u64).unwrap_or_default() {
            if disk_read(d, o, &mut buf[at..at + l as usize]) < 0 {
                return Err(());
            }
            at += l as usize;
        }
        for r in buf[..n].chunks_exact_mut(rs) {
            let me = no;
            no += 1;
            let mut f = File::default();
            let used = r.starts_with(b"FILE") && rd16(&r[22..]) & 1 != 0 && unprotect(r);
            if !used || read_attrs(r, 0, &mut f).is_none() {
                continue;
            }
            let base = rd64(&r[32..]) & 0xFFFF_FFFF_FFFF;
            let file = if base != 0 { base } else { me };
            let named = f
                .name
                .filter(|(p, name)| is_snapshot(name) || is_hiberfil(*p, name));
            let data = f.frags.iter().find(|a| a.ty == AT_DATA && a.lo == 0);
            let data = data.and_then(|a| a.runs.first()?.0);
            if let Some(lcn) = data.filter(|_| base != 0 || f.list || named.is_some()) {
                first.insert(file, lcn);
            }
            names.extend(named.map(|(_, name)| (file, name)));
        }
    }
    let mut snapshots = false;
    for (file, name) in names {
        let Some(lcn) = first.get(&file) else {
            continue;
        };
        if is_snapshot(&name) {
            snapshots = true;
        } else if hibernated(d, lcn * u64::from(g.cs))? {
            return Ok(Some(HIBERNATED));
        }
    }
    Ok(snapshots.then_some(SNAPSHOTS))
}

/// Why nothing may be written on this volume, even if it can be read. Err: a
/// read failed (reported) or was stopped.
fn refusal(v: &mut Vol) -> Result<Option<Refusal>, ()> {
    if v.nt.refused.is_some() {
        return Ok(v.nt.refused);
    }
    let mut snapshots = false;
    let mut hiber = None;
    for n in v.nodes.iter().filter(|n| n.ntype == N_FILE) {
        let Some(name) = n.name.as_deref() else {
            continue;
        };
        snapshots |= n.nclusters != 0 && is_snapshot(name);
        if n.parent == 0 && is_hiberfil(R_ROOT, name) {
            hiber = n.ext.first().copied();
        }
    }
    if let Some(e) = hiber {
        let off = cl_off(v, e.pstart);
        if hibernated(&mut v.d, off)? {
            return Ok(Some(HIBERNATED));
        }
    }
    let g = v.nt.g;
    let log = log_now(&mut v.d, &g)?.1;
    // the system that has it mounted may be using the log
    if !matches!(log, Log::Closed | Log::Empty) && !disk_in_use(&v.d) {
        return Ok(Some(UNFINISHED));
    }
    Ok(snapshots.then_some(SNAPSHOTS))
}

// ------------------------------------------------------------------
// Moving
// ------------------------------------------------------------------

/// Logical clusters [lidx, lidx+n) of node `ni`, by the record that keeps
/// their place: each step changes one record.
pub fn ntfs_split(v: &Vol, ni: u32, lidx: u32, n: u32) -> Vec<(u32, u32)> {
    let end = lidx + n;
    v.nt.pieces[ni as usize]
        .iter()
        .map(|p| (lidx.max(p.first), end.min(p.first + p.n)))
        .filter(|(a, b)| a < b)
        .map(|(a, b)| (a, b - a))
        .collect()
}

/// A file whose list of runs cannot take this many more is only moved whole.
const LEAST_SPARE: u32 = 8;

/// How many more runs surely fit in the records of node `ni`, wherever they
/// are: moving part of a file can leave it in more pieces for a while.
pub fn ntfs_spare(v: &Vol, ni: u32) -> u32 {
    // the bytes of a number, with its sign
    let bytes = |x: u32| (33 - x.leading_zeros()).div_ceil(8);
    let ext = &v.nodes[ni as usize].ext;
    let spare = v.nt.pieces[ni as usize].iter().map(|p| {
        let from = ext.partition_point(|e| e.lstart + e.len <= p.first);
        let to = ext.partition_point(|e| e.lstart < p.first + p.n);
        let run = 1 + bytes(p.n) + bytes(v.ncl);
        (p.room.saturating_sub(1) / run).saturating_sub((to - from) as u32)
    });
    spare.min().unwrap_or(u32::MAX)
}

/// The part of the list of runs of node `ni` that has logical cluster `lidx`.
fn piece_of(v: &Vol, ni: u32, lidx: u32) -> Piece {
    // INFALLIBLE: move_range only asks for parts that ntfs_split gave
    v.nt.pieces[ni as usize]
        .iter()
        .find(|p| (p.first..p.first + p.n).contains(&lidx))
        .copied()
        .expect("a piece of the list of runs")
}

/// File record `no` as it is on the disk, and where it is; None if it cannot
/// be read (reported).
fn record_now(v: &mut Vol, no: u32) -> Option<(Places, Vec<u8>)> {
    let rs = u64::from(v.nt.g.rec);
    let mut r = vec![0u8; rs as usize];
    let at = places(&v.nt.mft, u64::from(no) * rs, rs).unwrap_or_default();
    let mut o = 0;
    for &(off, l) in &at {
        if disk_read(&mut v.d, off, &mut r[o..o + l as usize]) < 0 {
            return None;
        }
        o += l as usize;
    }
    Some((at, r))
}

/// Changes record `r`, already without its fixups, as `ntfs_prepare` says.
fn change_record(v: &Vol, r: &mut [u8], ni: u32, lidx: u32, n: u32, dst: u32) -> i32 {
    let p = piece_of(v, ni, lidx);
    match patch_runs(r, &p, &v.nodes[ni as usize], lidx, n, dst) {
        Some(true) => MV_OK,
        Some(false) => MV_NOSPACE,
        None => changed_record(v, ni),
    }
}

fn changed_record(v: &Vol, ni: u32) -> i32 {
    let p = node_path(v, ni);
    errcode("inconsistent");
    errmsg!("{}: its file record changed unexpectedly; aborting\n", p);
    MV_ERR
}

/// Whether all the `parts` of node `ni` (`ntfs_split`) can go to the clusters
/// from `dst` on: those in the same record share its room. As `ntfs_prepare`.
pub fn ntfs_all_fit(v: &mut Vol, ni: u32, parts: &[(u32, u32)], dst: u32) -> i32 {
    parts_fit(v, ni, parts, dst, &mut HashMap::new())
}

/// The same for whole nodes, moved one after another: `to` has each node and its
/// first cluster. The second value is the node that does not fit. MV_STOPPED if a
/// stop was requested.
pub fn ntfs_nodes_fit(v: &mut Vol, to: &[(u32, u32)]) -> (i32, u32) {
    // two streams of a file can share a record: only those records are kept
    let (mut seen, mut shared) = (HashSet::new(), HashSet::new());
    for p in to.iter().flat_map(|t| &v.nt.pieces[t.0 as usize]) {
        if !seen.insert(p.rec) {
            shared.insert(p.rec);
        }
    }
    let mut records = HashMap::new();
    for &(ni, dst) in to {
        if stopped() {
            return (MV_STOPPED, ni);
        }
        let parts = ntfs_split(v, ni, 0, v.nodes[ni as usize].nclusters);
        let r = parts_fit(v, ni, &parts, dst, &mut records);
        if r != MV_OK {
            return (r, ni);
        }
        records.retain(|no, _| shared.contains(no));
    }
    (MV_OK, 0)
}

/// Whether nodes `a` and `b`, two streams of a file, have a record in common.
pub fn ntfs_same_record(v: &Vol, a: u32, b: u32) -> bool {
    let (a, b) = (&v.nt.pieces[a as usize], &v.nt.pieces[b as usize]);
    a.iter().any(|p| b.iter().any(|q| p.rec == q.rec))
}

/// The first cluster, up to `end`, that is too far for the whole of node `ni`: in
/// one piece, its list of runs only grows with the bytes that its place takes. Or
/// MV_ERR (reported), or MV_STOPPED.
pub fn ntfs_too_far(v: &mut Vol, ni: u32, end: u32) -> Result<u32, i32> {
    let parts = ntfs_split(v, ni, 0, v.nodes[ni as usize].nclusters);
    let (mut lo, mut hi) = (2, end);
    while lo < hi {
        if stopped() {
            return Err(MV_STOPPED);
        }
        let mid = lo + (hi - lo) / 2;
        match ntfs_all_fit(v, ni, &parts, mid) {
            MV_OK => lo = mid + 1,
            MV_NOSPACE => hi = mid,
            r => return Err(r),
        }
    }
    Ok(lo)
}

/// `ntfs_all_fit`, with the `records` that were already changed.
fn parts_fit(
    v: &mut Vol,
    ni: u32,
    parts: &[(u32, u32)],
    dst: u32,
    records: &mut HashMap<u32, Vec<u8>>,
) -> i32 {
    for &(l, k) in parts {
        let no = piece_of(v, ni, l).rec;
        let r = match records.entry(no) {
            Entry::Occupied(e) => e.into_mut(),
            Entry::Vacant(e) => {
                let Some((_, mut r)) = record_now(v, no) else {
                    return MV_ERR;
                };
                if !(r.starts_with(b"FILE") && unprotect(&mut r)) {
                    return changed_record(v, ni);
                }
                e.insert(r)
            }
        };
        let rc = change_record(v, r, ni, l, k, dst + (l - parts[0].0));
        if rc != MV_OK {
            return rc;
        }
    }
    MV_OK
}

/// Prepares the change of [lidx, lidx+n) of node `ni`, inside one of the
/// parts of `ntfs_split`, to the clusters from `dst` on: the new list of runs,
/// in its record. MV_OK; MV_NOSPACE if the list does not fit there any more;
/// MV_ERR (reported).
pub fn ntfs_prepare(v: &mut Vol, ni: u32, lidx: u32, n: u32, dst: u32, c: &mut Commit) -> i32 {
    let p = piece_of(v, ni, lidx);
    let g = v.nt.g;
    let rs = u64::from(g.rec);
    let at = u64::from(p.rec) * rs;
    let Some((mut to, mut old)) = record_now(v, p.rec) else {
        return MV_ERR;
    };
    let mut new = old.clone();
    if !(new.starts_with(b"FILE") && unprotect(&mut new)) {
        return changed_record(v, ni);
    }
    let rc = change_record(v, &mut new, ni, lidx, n, dst);
    if rc != MV_OK {
        return rc;
    }
    protect(&mut new);
    if p.rec < v.nt.mirrored {
        // what it has now, which may not be the same as in $MFT
        old.resize(2 * rs as usize, 0);
        new.extend_from_within(..);
        if disk_read(&mut v.d, g.mirr + at, &mut old[rs as usize..]) < 0 {
            return MV_ERR;
        }
        to.push((g.mirr + at, rs));
    }
    let mut o = 0;
    for (off, l) in to {
        let r = o..o + l as usize;
        if commit_add_span(c, off, &old[r.clone()], &new[r]) < 0 {
            return MV_ERR;
        }
        o += l as usize;
    }
    MV_OK
}

/// Changes the list of runs of piece `p` in record `r`. Some(false) if it does
/// not fit; None if the record is not as it was read.
fn patch_runs(r: &mut [u8], p: &Piece, node: &Node, lidx: u32, n: u32, dst: u32) -> Option<bool> {
    let all = attrs(r)?;
    let a = all.iter().find(|a| a.id() == p.id && !a.resident())?;
    let (at, len) = (a.at, a.b.len());
    let mp = usize::from(rd16(&a.b[32..]));
    let mut now = Vec::new();
    let mut new: Vec<Run> = Vec::new();
    let mut put = |lcn: Option<u64>, k: u64| match new.last_mut() {
        Some((None, x)) if lcn.is_none() => *x += k,
        Some((Some(l), x)) if lcn == Some(*l + *x) => *x += k,
        _ => new.push((lcn, k)),
    };
    let mut l = p.first;
    for (lcn, k) in a.runs()? {
        let Some(lcn) = lcn else {
            put(None, k);
            continue;
        };
        let end = l + k as u32;
        push_extent(&mut now, l, lcn as u32 + 2, k as u32);
        // before, inside and after what moves
        for (s, e, moved) in [
            (l, end.min(lidx), false),
            (l.max(lidx), end.min(lidx + n), true),
            (l.max(lidx + n), end, false),
        ] {
            if s < e {
                let from = if moved {
                    u64::from(dst - 2) + u64::from(s - lidx)
                } else {
                    lcn + u64::from(s - l)
                };
                put(Some(from), u64::from(e - s));
            }
        }
        l = end;
    }
    let mut known = Vec::new();
    for e in &node.ext {
        let (s, t) = (e.lstart.max(p.first), (e.lstart + e.len).min(p.first + p.n));
        if s < t {
            push_extent(&mut known, s, e.pstart + (s - e.lstart), t - s);
        }
    }
    if now != known {
        return None;
    }
    let list = encode_runs(&new);
    let newlen = (mp + list.len()).next_multiple_of(8);
    let used = rd32(&r[24..]) as usize;
    if used - len + newlen > r.len() {
        return Some(false);
    }
    r.copy_within(at + len..used, at + newlen);
    r[at + mp..at + newlen].fill(0);
    r[at + mp..at + mp + list.len()].copy_from_slice(&list);
    let end = used - len + newlen;
    if end < used {
        r[end..used].fill(0);
    }
    wr32(&mut r[at + 4..], newlen as u32);
    wr32(&mut r[24..], end as u32);
    Some(true)
}

/// Adds an extent, together with the previous one if it follows it.
fn push_extent(a: &mut Vec<Extent>, lstart: u32, pstart: u32, len: u32) {
    match a.last_mut() {
        Some(e) if e.lstart + e.len == lstart && e.pstart + e.len == pstart => e.len += len,
        _ => a.push(Extent {
            lstart,
            pstart,
            len,
        }),
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::format::tests::{codes, engine, ev};
    use crate::format_ntfs::tests::{content, volume, TestFile};
    use std::path::PathBuf;

    /// Marks all the attributes with holes of a record as sparse.
    pub fn mark_sparse(r: &mut [u8]) {
        assert!(unprotect(r));
        let holes: Vec<usize> = attrs(r)
            .unwrap()
            .iter()
            .filter(|a| !a.resident() && a.runs().unwrap().iter().any(|x| x.0.is_none()))
            .map(|a| a.at)
            .collect();
        for at in holes {
            wr16(&mut r[at + 12..], AF_SPARSE);
        }
        protect(r);
    }

    const UNIT: u32 = 4096;

    fn save(tag: &str, img: &[u8]) -> PathBuf {
        let p =
            std::env::temp_dir().join(format!("xfdefrag-ntfs-{}-{tag}.img", std::process::id()));
        std::fs::write(&p, img).unwrap();
        p
    }

    fn record(img: &[u8], no: usize) -> Vec<u8> {
        let mft = rd64(&img[48..]) as usize * UNIT as usize;
        let mut r = img[mft + no * 1024..][..1024].to_vec();
        assert!(unprotect(&mut r));
        r
    }

    /// The runs of every stream of record `no`.
    fn runs(img: &[u8], no: usize) -> Vec<Vec<Run>> {
        attrs(&record(img, no))
            .unwrap()
            .iter()
            .filter(|a| !a.resident())
            .map(|a| a.runs().unwrap())
            .collect()
    }

    /// The bytes of a stream; None in its holes.
    fn read(img: &[u8], runs: &[Run]) -> Vec<Option<Vec<u8>>> {
        let u = UNIT as usize;
        let one = |l: u64| img[l as usize * u..][..u].to_vec();
        runs.iter()
            .flat_map(|&(l, n)| (0..n).map(move |i| l.map(|l| one(l + i))))
            .collect()
    }

    #[test]
    fn lists_of_runs_are_read_and_written_as_windows_does() {
        // The first two are from the Linux documentation of NTFS (data runs).
        for (b, runs) in [
            (&[0x21, 0x18, 0x34, 0x56, 0][..], vec![(Some(0x5634), 0x18)]),
            (
                &[
                    0x31, 0x38, 0x73, 0x25, 0x34, 0x32, 0x14, 0x01, 0xE5, 0x11, 0x02, 0x31, 0x42,
                    0xAA, 0x00, 0x03, 0,
                ],
                vec![
                    (Some(0x34_2573), 0x38),
                    (Some(0x36_3758), 0x114),
                    (Some(0x39_3802), 0x42),
                ],
            ),
            // backwards, with a hole, and a length that needs a zero in front
            (
                &[0x11, 0x08, 0x40, 0x01, 0x10, 0x12, 0x80, 0x00, 0xE0, 0][..],
                vec![(Some(0x40), 8), (None, 0x10), (Some(0x20), 0x80)],
            ),
        ] {
            let n = runs.iter().map(|r| r.1).sum();
            assert_eq!(decode_runs(b, n), Some(runs.clone()));
            assert_eq!(encode_runs(&runs), b);
            // a list that covers more or less than it should is damaged
            assert_eq!(decode_runs(b, n + 1), None);
            assert_eq!(decode_runs(&b[..b.len() - 1], n), None);
        }
    }

    #[test]
    fn a_record_that_was_half_written_is_not_used() {
        let mut r = volume(16 << 20, 512, UNIT, &[]);
        let at = rd64(&r[48..]) as usize * UNIT as usize;
        let old = r[at..at + 1024].to_vec();
        let r = &mut r[at..at + 1024];
        assert!(unprotect(r));
        protect(r);
        assert_ne!(r, &old[..], "each write has a number of its own");
        // its second half is still the previous one
        r[512..].copy_from_slice(&old[512..]);
        assert!(!unprotect(r));
    }

    fn files() -> Vec<TestFile> {
        let one = |l| (Some(l), 1);
        vec![
            TestFile {
                name: "whole.bin",
                streams: vec![("", vec![(Some(3000), 10)])],
            },
            TestFile {
                name: "pieces.bin",
                streams: vec![
                    ("", vec![one(2000), one(2002), one(2004), one(1998)]),
                    ("more", vec![one(2010), one(2020)]),
                ],
            },
            TestFile {
                name: "holes.bin",
                streams: vec![(
                    "",
                    vec![one(2200), (None, 16), one(2100), (None, 5), one(2300)],
                )],
            },
        ]
    }

    #[test]
    fn a_run_joins_the_pieces_and_keeps_what_they_hold() {
        let before = volume(32 << 20, 512, UNIT, &files());
        let p = save("run", &before);
        let img = p.to_str().unwrap();
        let (rc, evs) = engine(&["check", img]);
        assert_eq!(rc, 0, "{evs:?}");
        assert_eq!(ev(&evs, "info")["files"], 3);
        // the extra stream is one more, because it moves on its own
        assert_eq!(ev(&evs, "fragmentation")["files"], 3);

        let (rc, evs) = engine(&["defrag", "-y", img]);
        assert_eq!(rc, 0, "{evs:?}");
        let after = std::fs::read(&p).unwrap();
        for no in 32..35 {
            for (old, new) in runs(&before, no).iter().zip(runs(&after, no)) {
                assert_eq!(read(&before, old), read(&after, &new), "record {no}");
                let used: Vec<Run> = new.iter().filter(|r| r.0.is_some()).copied().collect();
                assert!(
                    used.windows(2)
                        .all(|w| w[0].0.map(|l| l + w[0].1) == w[1].0),
                    "record {no}: {new:?}"
                );
            }
        }
        assert_eq!(
            read(&after, &[(Some(3000), 1)])[0],
            Some(content(3000, UNIT))
        );
        // the records that Windows uses if the first ones are damaged
        let (mft, mirr) = (rd64(&after[48..]) as usize, rd64(&after[56..]) as usize);
        let u = UNIT as usize;
        assert_eq!(after[mft * u..][..4096], after[mirr * u..][..4096]);
        // left clean, and with the log empty
        let (rc, evs) = engine(&["check", img]);
        assert_eq!(rc, 0, "{evs:?}");
        assert_eq!(ev(&evs, "fragmentation")["files"], 0);
        assert!(!evs.iter().any(|e| e["event"] == "warning"), "{evs:?}");
        let mut d = crate::disk::tests::open(&p, crate::disk::DISK_RW);
        let g = boot_parse(&after[..4096]);
        assert!(!ntfs_dirty(&mut d, &g));
        let log = log_places(&mut d, &g, &mut quiet).unwrap();
        assert_eq!(log_state(&mut d, &log).0, Log::Empty);
        assert_eq!(
            ntfs_disk_journal(&mut d, &g, &mut false).map(|b| b[0]),
            Some(0xFF)
        );
        std::fs::remove_file(&p).unwrap();
    }

    #[test]
    fn a_volume_that_windows_has_not_finished_with_is_left_alone() {
        // Windows would write what it had pending over the moved files.
        let hibernated = [TestFile {
            name: "hiberfil.sys",
            streams: vec![("", vec![(Some(2000), 2)])],
        }];
        let mut img = volume(16 << 20, 512, UNIT, &hibernated);
        img[2000 * UNIT as usize..][..4].copy_from_slice(b"HIBR");
        let mut log = volume(16 << 20, 512, UNIT, &files()[1..2]);
        let g = boot_parse(&log[..4096]);
        let r = record(&log, R_LOG as usize);
        let at = attr_places(&g, attrs(&r).unwrap().last().unwrap()).unwrap()[0].0 as usize;
        log[at..at + 4096].copy_from_slice(&restart_page(0));
        for (img, code) in [(img, "hibernated"), (log, "ntfs_log")] {
            let p = save(code, &img);
            let (rc, evs) = engine(&["defrag", "-y", p.to_str().unwrap()]);
            assert_eq!((rc, codes(&evs)), (1, vec![code.to_string()]), "{evs:?}");
            assert!(std::fs::read(&p).unwrap() == img, "{code}: it was changed");
            // it can still be looked at
            assert_eq!(engine(&["check", p.to_str().unwrap()]).0, 0);
            // mounted, the log is in use by the system, but the rest is said
            let d = crate::disk::tests::open(&p, crate::disk::DISK_RO);
            let mut v = Vol::new(d);
            v.d.mountpoint = std::env::temp_dir().to_str().unwrap().to_string();
            assert_eq!(crate::vol::vol_open(&mut v, true), 0);
            let said = (code == "hibernated").then_some(code);
            assert_eq!(v.nt.refused.map(|r| r.0), said);
            std::fs::remove_file(&p).unwrap();
        }
    }

    /// A restart page of a log in use, or closed if `flags` is 2.
    fn restart_page(flags: u16) -> Vec<u8> {
        let mut b = vec![0u8; 4096];
        b[..4].copy_from_slice(b"RSTR");
        for (at, x) in [(4, 30), (6, 9), (24, 48), (26, 1), (28, 1), (62, flags)] {
            wr16(&mut b[at..], x);
        }
        protect(&mut b);
        b
    }

    #[test]
    fn the_journal_leaves_free_the_places_where_a_log_may_start() {
        // ntfs-3g and Windows look for a restart page at every power of two
        for size in [2u64 << 20, 4 << 20, 64 << 20] {
            let (at, len) = log_room(&[(1 << 30, size)], 4 << 20).unwrap();
            assert!(at >= 2 * LOG_HEAD && at + len <= size);
            let mut p = LOG_HEAD;
            while p < size {
                assert!(
                    p + LOG_HEAD <= at || p >= at + len,
                    "{size}: {at} {len} {p}"
                );
                p *= 2;
            }
        }
        assert_eq!(log_room(&[(1 << 30, 128 << 10)], 4 << 20), None);
    }

    #[test]
    fn the_dirty_mark_is_in_both_copies() {
        let img = volume(16 << 20, 512, UNIT, &[]);
        let p = save("dirty", &img);
        let g = boot_parse(&img[..4096]);
        let mut d = crate::disk::tests::open(&p, crate::disk::DISK_RW);
        assert!(!ntfs_dirty(&mut d, &g));
        assert_eq!(ntfs_set_dirty(&mut d, &g, true), 0);
        assert!(ntfs_dirty(&mut d, &g));
        let now = std::fs::read(&p).unwrap();
        // one byte in $MFT and one in $MFTMirr
        assert_eq!(now.iter().zip(&img).filter(|(a, b)| a != b).count(), 2);
        assert_eq!(ntfs_set_dirty(&mut d, &g, false), 0);
        assert!(std::fs::read(&p).unwrap() == img);
        std::fs::remove_file(&p).unwrap();
    }

    /// Changes record `no` with `f`, which receives it and where its
    /// attributes of type `ty` are.
    fn patch(img: &mut [u8], no: usize, ty: u32, f: impl FnOnce(&mut [u8], &[usize])) {
        let at = boot_parse(&img[..4096]).mft as usize + no * 1024;
        let r = &mut img[at..at + 1024];
        assert!(unprotect(r));
        let all = attrs(r).unwrap();
        let of: Vec<usize> = all.iter().filter(|a| a.ty == ty).map(|a| a.at).collect();
        f(r, &of);
        protect(r);
    }

    fn open(p: &std::path::Path) -> Vol {
        let mut v = Vol::new(crate::disk::tests::open(p, crate::disk::DISK_RW));
        assert_eq!(crate::vol::vol_open(&mut v, true), 0);
        v
    }

    #[test]
    fn a_file_of_the_system_is_not_counted_whatever_it_has() {
        // The change journal of Windows has two streams with clusters.
        let journal = TestFile {
            name: "$UsnJrnl",
            streams: vec![
                ("$J", vec![(Some(2500), 2)]),
                ("$Max", vec![(Some(2510), 1)]),
            ],
        };
        let mut all = files();
        all.push(journal);
        let mut img = volume(32 << 20, 512, UNIT, &all);
        patch(&mut img, 35, AT_NAME, |r, at| {
            let v = at[0] + usize::from(rd16(&r[at[0] + 20..]));
            wr32(&mut r[v..], R_EXTEND);
        });
        let p = save("extend", &img);
        let (rc, evs) = engine(&["check", p.to_str().unwrap()]);
        assert_eq!(rc, 0, "{evs:?}");
        assert_eq!(ev(&evs, "info")["files"], 3);
        std::fs::remove_file(&p).unwrap();
    }

    #[test]
    fn clusters_that_a_file_has_twice_stop_the_run() {
        // The first move would free clusters that are still in use.
        let twice = [TestFile {
            name: "twice.bin",
            streams: vec![("", vec![(Some(2000), 4), (Some(1900), 2), (Some(2002), 4)])],
        }];
        let img = volume(16 << 20, 512, UNIT, &twice);
        let p = save("twice", &img);
        let (rc, evs) = engine(&["defrag", "-y", p.to_str().unwrap()]);
        assert_eq!((rc, codes(&evs)), (1, vec!["inconsistent".to_string()]));
        assert!(std::fs::read(&p).unwrap() == img);
        std::fs::remove_file(&p).unwrap();
    }

    /// A volume with a file whose list of runs is in two parts, of 4 and 10
    /// clusters, in a record without free space.
    fn in_two_parts(second: u64) -> Vec<u8> {
        let parts = [TestFile {
            name: "parts.bin",
            streams: vec![("", vec![(Some(2000), 4)]), ("", vec![(Some(second), 10)])],
        }];
        let mut img = volume(16 << 20, 512, UNIT, &parts);
        patch(&mut img, 32, AT_DATA, |r, at| {
            r[at[1] + 16..at[1] + 24].copy_from_slice(&4u64.to_le_bytes());
            r[at[1] + 24..at[1] + 32].copy_from_slice(&13u64.to_le_bytes());
            // the first part has the size of the whole file
            for size in [40, 48, 56] {
                r[at[0] + size..at[0] + size + 8].copy_from_slice(&(14u64 << 12).to_le_bytes());
            }
            wr32(&mut r[24..], 1024);
        });
        img
    }

    fn node(v: &Vol, name: &str) -> u32 {
        (1..v.nnodes())
            .find(|&i| v.nodes[i as usize].name.as_deref() == Some(name))
            .unwrap()
    }

    #[test]
    fn a_stop_does_not_leave_in_two_a_file_that_was_in_one_piece() {
        let img = in_two_parts(2004);
        let p = save("stop", &img);
        let (mut before, mut during) = (0, 0);
        for at in 0.. {
            std::fs::write(&p, &img).unwrap();
            let mut v = open(&p);
            v.verify = true;
            let ni = node(&v, "parts.bin");
            crate::out::install(crate::out::Run::default());
            crate::out::with_run(|r| r.stop_at_read = Some(at));
            let r = crate::defrag::move_range(&mut v, ni, 0, 14, 3000);
            let stopped = crate::out::stopped();
            // it does not wait for more data, only for the records
            let late = crate::out::uninstall().unwrap().read_late;
            assert!(late < 2 * u64::from(UNIT), "stopped at read {at}: {late}");
            let ext = &v.nodes[ni as usize].ext;
            assert_eq!(ext.len(), 1, "stopped at read {at}: {ext:?}");
            if !stopped {
                break; // it ended before that read
            }
            assert_eq!(ext[0].pstart, if r == MV_OK { 3000 } else { 2002 });
            *(if r == MV_OK { &mut during } else { &mut before }) += 1;
        }
        assert!(before > 0 && during > 0, "{before} {during}");
        std::fs::remove_file(&p).unwrap();
    }

    #[test]
    fn a_file_in_two_parts_moves_whole_or_not_at_all() {
        // The second part needs a longer list to move only its first half.
        let img = in_two_parts(2100);
        let p = save("parts", &img);
        let mut v = open(&p);
        let ni = node(&v, "parts.bin");
        assert_eq!(ntfs_split(&v, ni, 0, 9), [(0, 4), (4, 5)]);
        let r = crate::defrag::move_range(&mut v, ni, 0, 9, 3002);
        assert_eq!(r, MV_NOSPACE);
        assert!(std::fs::read(&p).unwrap() == img, "nothing was moved");
        // no other file counts on its leaving its place
        assert_ne!(v.nodes[ni as usize].flags & crate::vol::NF_STUCK, 0);
        // what does fit moves
        assert_eq!(crate::defrag::move_range(&mut v, ni, 0, 14, 3002), MV_OK);

        drop(v);

        // each part needs 8 bytes more, and there are only 8 for both
        let mut img = in_two_parts(2100);
        patch(&mut img, 32, AT_DATA, |r, _| wr32(&mut r[24..], 1016));
        std::fs::write(&p, &img).unwrap();
        for (lidx, n, fits) in [(2, 7, false), (2, 2, true)] {
            let mut v = open(&p);
            let r = crate::defrag::move_range(&mut v, ni, lidx, n, 3002);
            assert_eq!(r, if fits { MV_OK } else { MV_NOSPACE });
            assert_eq!(std::fs::read(&p).unwrap() == img, !fits);
        }
        std::fs::remove_file(&p).unwrap();
    }

    #[test]
    fn a_cut_while_the_log_is_emptied_leaves_it_closed_or_empty() {
        // Otherwise, 'recover' would send the user to Windows for nothing.
        let mut img = volume(16 << 20, 512, UNIT, &[]);
        let g = boot_parse(&img[..4096]);
        let r = record(&img, R_LOG as usize);
        let at = attr_places(&g, attrs(&r).unwrap().last().unwrap()).unwrap()[0].0 as usize;
        let page = restart_page(2);
        for (first, second, state) in [
            // (sectors already emptied of each page)
            (0, 0, Log::Closed),
            (0, 3, Log::Closed),
            (0, 8, Log::Closed),
            (3, 8, Log::Empty),
            (8, 8, Log::Empty),
            (8, 3, Log::Empty),
            // the two at once: not something that a run does
            (3, 3, Log::Damaged),
        ] {
            for (i, done) in [(0, first), (4096, second)] {
                let b = &mut img[at + i..at + i + 4096];
                b.copy_from_slice(&page);
                b[..done * 512].fill(0xFF);
            }
            let p = save("log", &img);
            let mut d = crate::disk::tests::open(&p, crate::disk::DISK_RW);
            let log = log_places(&mut d, &g, &mut quiet).unwrap();
            assert_eq!(log_state(&mut d, &log).0, state, "{first} {second}");
            assert_eq!(log_empty(&mut d, &log), 0);
            assert_eq!(log_state(&mut d, &log).0, Log::Empty);
            std::fs::remove_file(&p).unwrap();
        }
    }

    const LONG: &str = "{a}{3808876b-c176-4e48-b7ae-04046e6cc752}";

    /// Record 33 becomes the other one of file 32, with its data.
    fn into_two_records(img: &mut [u8]) {
        let seq = rd16(&record(img, 32)[16..]);
        patch(img, 33, AT_NAME, |r, _| {
            let base = 32 | u64::from(seq) << 48;
            r[32..40].copy_from_slice(&base.to_le_bytes());
        });
        patch(img, 32, AT_DATA, |r, at| {
            // an empty list, in the place of the data
            let len = rd32(&r[at[0] + 4..]);
            r[at[0]..at[0] + len as usize].fill(0);
            for (o, x) in [(0, AT_LIST), (4, len), (20, 24)] {
                wr32(&mut r[at[0] + o..], x);
            }
        });
    }

    #[test]
    fn recovery_writes_nothing_if_windows_needs_the_volume_as_it_is() {
        use crate::journal::{JR_ERR, JR_NEEDS_FSCK};
        // The file where Windows hibernates, or a restore point, may have
        // appeared after the cut, and there may be a bad sector.
        let file = |name, at| TestFile {
            name,
            streams: vec![("", vec![(Some(at), 2)])],
        };
        let hiber = || vec![file("hiberfil.sys", 2000)];
        let two = vec![file("hiberfil.sys", 2010), file("other", 2000)];
        type Then = fn(&mut [u8], usize);
        let hibernate: Then = |b, _| b[2000 * UNIT as usize..][..4].copy_from_slice(b"HIBR");
        let cases: [(_, _, Then, _, _); 5] = [
            ("since-one", hiber(), hibernate, false, JR_NEEDS_FSCK),
            ("since-list", two, hibernate, false, JR_NEEDS_FSCK),
            (
                "point",
                vec![file(LONG, 2000)],
                |_, _| (),
                false,
                JR_NEEDS_FSCK,
            ),
            (
                "since-mft",
                vec![],
                |b, mft| b[mft] = 0,
                false,
                JR_NEEDS_FSCK,
            ),
            ("since-sector", vec![], |_, _| (), true, JR_ERR),
        ];
        for (tag, files, then, bad_sector, want) in cases {
            let mut img = volume(16 << 20, 512, UNIT, &files);
            if files.len() == 2 {
                into_two_records(&mut img);
            }
            let p = save(tag, &img);
            let dir = p.with_extension("d");
            std::fs::create_dir_all(&dir).unwrap();
            let mut v = open(&p);
            assert_eq!(
                crate::journal::journal_start(&mut v, dir.to_str(), false, 0),
                MV_OK
            );
            // a step that was half written when it was cut
            let at = 2600 * u64::from(UNIT);
            let mut c = Commit::default();
            assert_eq!(commit_add_span(&mut c, at, &[1; 1024], &[2; 1024]), 0);
            assert_eq!(crate::journal::journal_log(&mut v, &c, 0, 0, &[]), 0);
            img[at as usize..][..512].fill(2);
            img[at as usize + 512..][..512].fill(1);
            drop(v);
            // since then, Windows used it and closed its log
            let g = boot_parse(&img[..4096]);
            let r = record(&img, R_LOG as usize);
            let at = attr_places(&g, attrs(&r).unwrap().last().unwrap()).unwrap()[0].0 as usize;
            img[at..at + 4096].copy_from_slice(&restart_page(2));
            then(&mut img, g.mft as usize);
            let mut d = crate::disk::tests::open(&save(tag, &img), crate::disk::DISK_RW);
            if bad_sector {
                d.fail_read_at = g.mft as i64;
            }
            assert_eq!(
                crate::journal::journal_recover(&mut d, dir.to_str(), false),
                want,
                "{tag}"
            );
            assert!(std::fs::read(&p).unwrap() == img, "{tag}");
            std::fs::remove_file(&p).unwrap();
            std::fs::remove_dir_all(&dir).unwrap();
        }
    }

    #[test]
    fn a_volume_that_cannot_be_read_is_not_taken_for_a_damaged_one() {
        // chkdsk would be the wrong advice for a drive that is failing.
        let img = volume(16 << 20, 512, UNIT, &[]);
        let p = save("sector0", &img);
        let g = boot_parse(&img[..4096]);
        let mut d = crate::disk::tests::open(&p, crate::disk::DISK_RO);
        d.fail_read_at = (g.mft + R_VOLUME * u64::from(g.rec)) as i64;
        crate::out::install(crate::out::Run::default());
        assert!(ntfs_set_dirty(&mut d, &g, false) < 0);
        let evs = crate::out::uninstall().unwrap().events();
        assert_eq!(codes(&evs), ["io"], "{evs:?}");
        d.fail_read_at = g.mft as i64;
        crate::out::install(crate::out::Run::default());
        assert!(crate::vol::vol_open(&mut Vol::new(d), true) < 0);
        let evs = crate::out::uninstall().unwrap().events();
        assert_eq!(codes(&evs), ["io"], "{evs:?}");
        std::fs::remove_file(&p).unwrap();
    }

    #[test]
    fn a_volume_that_goes_past_the_end_of_its_partition_is_refused() {
        // Its free clusters there cannot be written.
        let img = volume(16 << 20, 512, UNIT, &[]);
        let whole = boot_parse(&img[..4096]).vol_bytes as usize;
        for (cut, opens) in [(0, true), (8 << 10, false)] {
            let mut disk = vec![0u8; 1 << 20];
            disk.extend_from_slice(&img[..whole - 512 - cut]);
            let p = save("partition", &disk);
            let mut d = crate::disk::tests::open(&p, crate::disk::DISK_RO);
            d.base = 1 << 20;
            let r = crate::vol::vol_open(&mut Vol::new(d), true);
            assert_eq!(r == 0, opens, "{cut}");
            std::fs::remove_file(&p).unwrap();
        }
    }

    #[test]
    fn the_journal_keeps_what_each_copy_of_a_record_really_had() {
        // Recovery refuses a volume with anything else in the place of a step.
        // With clusters of 64 KiB, $MFTMirr has records of the user's files.
        let unit = 64 << 10;
        let file = [TestFile {
            name: "a.bin",
            streams: vec![("", vec![(Some(300), 1), (Some(310), 1)])],
        }];
        let mut img = volume(32 << 20, 512, unit, &file);
        let mirr = (rd64(&img[56..]) * u64::from(unit)) as usize;
        img[mirr + 32 * 1024 + 200] ^= 1;
        let p = save("mirror", &img);
        let mut v = open(&p);
        assert_eq!(v.nt.mirrored, 64);
        let (ni, mut c) = (node(&v, "a.bin"), Commit::default());
        assert_eq!(ntfs_prepare(&mut v, ni, 0, 2, 402, &mut c), MV_OK);
        assert_eq!(c.s.len(), 2);
        for s in &c.s {
            assert!(s.before == img[s.off as usize..][..1024], "at {}", s.off);
        }
        assert!(c.s[0].after == c.s[1].after);
        std::fs::remove_file(&p).unwrap();
    }

    #[test]
    fn damaged_values_are_reported_before_anything_is_moved() {
        // With a data size like this one, a file would be moved without its data.
        let img = volume(16 << 20, 512, UNIT, &files()[..1]);
        for (no, ty, at, value) in [(32, AT_DATA, 56, u64::MAX), (32, AT_DATA, 56, 40961)] {
            let mut img = img.clone();
            patch(&mut img, no, ty, |r, a| {
                r[a[0] + at..][..8].copy_from_slice(&value.to_le_bytes());
            });
            let p = save("damaged", &img);
            let (rc, evs) = engine(&["check", p.to_str().unwrap()]);
            assert_eq!((rc, codes(&evs)), (1, vec!["inconsistent".to_string()]));
            std::fs::remove_file(&p).unwrap();
        }
        // half a letter in the label is left out
        assert_eq!(utf16(b"A\0B\0C"), "AB");
    }

    #[test]
    fn a_windows_that_has_started_since_it_hibernated_is_not_hibernated() {
        // Otherwise the drive could never be defragmented.
        let hiber = [TestFile {
            name: "hiberfil.sys",
            streams: vec![("", vec![(Some(2000), 2)])],
        }];
        let mut img = volume(16 << 20, 512, UNIT, &hiber);
        for (b, refused) in [
            (b"RSTR", None),
            (b"wake", None),
            (b"hibr", Some("hibernated")),
        ] {
            img[2000 * UNIT as usize..][..4].copy_from_slice(b);
            let p = save("started", &img);
            assert_eq!(open(&p).nt.refused.map(|r| r.0), refused);
            std::fs::remove_file(&p).unwrap();
        }
    }

    #[test]
    fn the_file_table_may_be_in_pieces_itself() {
        // On an old and full drive, its list of runs needs more records. They
        // say that they belong to record 0, which is also the number that the
        // records of the other files have there.
        // (a size of its own: the journals of two equal volumes are the same)
        let mut img = volume(40 << 20, 512, UNIT, &files());
        let mft = rd64(&img[48..]) as usize * UNIT as usize;
        let old = record(&img, 0);
        let all = attrs(&old).unwrap();
        let data = all.iter().find(|a| a.ty == AT_DATA).unwrap();
        let [(Some(lcn), n)] = data.runs().unwrap()[..] else {
            panic!("$MFT is not in one piece");
        };
        let half = n / 2;
        // the attribute with [lo, end) of the runs
        let part = |lo: u64, end: u64| {
            let mut b = data.b[..64].to_vec();
            b[16..24].copy_from_slice(&lo.to_le_bytes());
            b[24..32].copy_from_slice(&(end - 1).to_le_bytes());
            wr16(&mut b[32..], 64);
            b.extend(encode_runs(&[(Some(lcn + lo), end - lo)]));
            b.resize(b.len().next_multiple_of(8), 0);
            let len = b.len() as u32;
            wr32(&mut b[4..], len);
            b
        };
        // $ATTRIBUTE_LIST, only with the second part: in record 24
        let mut list = vec![0u8; 24 + 32];
        for (at, x) in [(0, AT_LIST), (4, 56), (16, 32), (24, AT_DATA)] {
            wr32(&mut list[at..], x);
        }
        for (at, x) in [(14, 99), (20, 24), (28, 32), (40, 24), (46, 1), (48, 7)] {
            wr16(&mut list[at..], x);
        }
        list[31] = 26;
        list[32..40].copy_from_slice(&half.to_le_bytes());
        let build = |img: &mut [u8], no: usize, base: u64, body: &[Vec<u8>]| {
            let start = usize::from(rd16(&old[20..]));
            let mut r = old[..start].to_vec();
            r[32..40].copy_from_slice(&base.to_le_bytes());
            body.iter().for_each(|b| r.extend(b));
            r.extend(AT_END.to_le_bytes());
            r.resize(r.len().next_multiple_of(8), 0);
            let used = r.len() as u32;
            wr32(&mut r[24..], used);
            r.resize(1024, 0);
            protect(&mut r);
            img[mft + no * 1024..][..1024].copy_from_slice(&r);
        };
        let mut second = part(half, n);
        wr16(&mut second[14..], 7);
        build(&mut img, 24, 1 << 48, &[second]);
        let mut first: Vec<Vec<u8>> = Vec::new();
        for a in &all {
            first.push(if a.ty == AT_DATA {
                part(0, half)
            } else {
                a.b.to_vec()
            });
        }
        first.insert(1, list.clone());
        build(&mut img, 0, 0, &first);
        let p = save("mft", &img);
        for args in [&["check"][..], &["defrag", "-y"], &["check"]] {
            let args = [args, &[p.to_str().unwrap()]].concat();
            let (rc, evs) = engine(&args);
            assert_eq!(rc, 0, "{args:?}: {evs:?}");
            assert_eq!(ev(&evs, "info")["files"], 3);
        }
        // that list may also be out of the record, but a damaged one is not
        // read: its size can be that of the whole drive
        let g = boot_parse(&img[..4096]);
        for (size, found) in [(32u64, true), (30 << 20, false)] {
            let mut out = data.b[..64].to_vec();
            wr32(&mut out, AT_LIST);
            wr16(&mut out[32..], 64);
            out[24..32].copy_from_slice(&8191u64.to_le_bytes());
            out[48..56].copy_from_slice(&size.to_le_bytes());
            out.extend(encode_runs(&[(Some(1000), 8192)]));
            out.resize(out.len().next_multiple_of(8), 0);
            let len = out.len() as u32;
            wr32(&mut out[4..], len);
            first[1] = out;
            build(&mut img, 0, 0, &first);
            let mut now = img.clone();
            // after that one, attributes that say nothing of $MFT
            let at = 1000 * UNIT as usize;
            for e in now[at..][..30 << 20].as_chunks_mut::<32>().0 {
                e.fill(0);
                e[4] = 32;
            }
            now[at..][..32].copy_from_slice(&list[24..]);
            let p = save("list", &now);
            let mut d = crate::disk::tests::open(&p, crate::disk::DISK_RO);
            let r = reported(|read| load_mft(&mut d, &g, read)).unwrap();
            assert_eq!(r.map(|x| x.0.len()), found.then_some(2));
            std::fs::remove_file(&p).unwrap();
        }
    }

    /// Every file and its pieces, as (LCN, clusters), by its name.
    fn places_of(p: &std::path::Path) -> Vec<(String, Vec<(u32, u32)>)> {
        let v = open(p);
        let mut all: Vec<_> = v.nodes[1..]
            .iter()
            .filter(|n| n.ntype == N_FILE)
            .map(|n| {
                let ext = n.ext.iter().map(|e| (e.pstart - 2, e.len)).collect();
                (n.name.clone().unwrap_or_default(), ext)
            })
            .collect();
        all.sort();
        all
    }

    #[test]
    fn nothing_leaves_its_place_for_a_file_that_cannot_take_it() {
        // Past cluster 32767 a run takes one more byte. A full record has no room
        // for it, be it the one of the sparse file, whose only window is there, or
        // the one of a file in the way, whose only other place is there.
        let file = |name, runs| TestFile {
            name,
            streams: vec![("", runs)],
        };
        let one = |name, from, to: u64| file(name, vec![(Some(from), to - from)]);
        let (at, hole) = (|l, n| (Some(l), n), |n| (None, n));
        let itself = vec![
            file(
                "holes",
                vec![
                    at(32000, 100),
                    hole(5),
                    at(32110, 20),
                    hole(5),
                    at(32140, 1000),
                ],
            ),
            one("wall0", 3500, 32000),
            one("wall1", 32100, 32110),
            one("wall2", 32130, 32140),
            one("wall3", 33140, 37000),
            // 1000 free
            one("next", 38000, 38600),
            one("wall4", 38600, 40955),
        ];
        let short = |l| vec![at(l, 1), hole(5), at(l + 1, 1), hole(200), at(l + 2, 1)];
        let other = vec![
            TestFile {
                name: "full",
                streams: vec![("", short(31520)), ("more", short(31523))],
            },
            file("holes", vec![at(33000, 263), hole(5), at(33400, 263)]),
            one("wall0", 2717, 31000),
            // 500 free
            one("next", 31500, 31520),
            one("wall1", 31526, 33000),
            one("wall2", 33263, 33400),
            one("wall3", 33663, 39000),
            // 30 free
            one("wall4", 39030, 40955),
        ];
        // the window starts at 32780, in the middle of the other stream; both
        // lists of runs end where one more byte takes eight
        let long = vec![
            at(31000, 130),
            hole(200),
            at(31500, 30),
            hole(200),
            at(31540, 30),
            hole(5),
            at(31580, 20),
        ];
        let both = vec![
            TestFile {
                name: "both",
                streams: vec![("", long), ("more", vec![at(32760, 30), hole(200)])],
            },
            one("wall0", 2717, 31000),
            one("wall1", 31130, 31500),
            one("wall2", 31530, 31540),
            one("wall5", 31570, 31580),
            one("wall6", 31600, 32760),
            // 200 free
            one("wall3", 32990, 39000),
            // 30 free
            one("wall4", 39030, 40955),
        ];
        for (all, room) in [
            (&itself, Some(0)),
            (&itself, None),
            (&other, Some(0)),
            // for one of its two streams, but not for both
            (&other, Some(8)),
            (&other, None),
            (&both, Some(8)),
            (&both, None),
        ] {
            let mut img = volume(40 << 20, 512, 1024, all);
            if let Some(room) = room {
                patch(&mut img, 32, AT_DATA, |r, _| {
                    wr32(&mut r[24..], 1024 - room)
                });
            }
            let p = save("nothing", &img);
            let before = places_of(&p);
            let mut v = open(&p);
            let o = crate::defrag::DfOpts {
                consolidate: false,
                only_selected: false,
            };
            assert_eq!(crate::defrag::defrag_run(&mut v, &o), MV_OK);
            drop(v);
            let after = places_of(&p);
            if room.is_some() {
                assert_eq!(after, before);
            } else {
                assert!(after.iter().all(|f| f.1.len() == 1), "{after:?}");
            }
            std::fs::remove_file(&p).unwrap();
        }
    }

    #[test]
    fn a_full_record_does_not_hide_the_gap_that_it_can_take() {
        // The smallest gaps are all past cluster 32767, where the list of runs
        // takes one more byte. There are many, and the last one to try is not.
        let file = |name: &'static str, runs| TestFile {
            name,
            streams: vec![("", runs)],
        };
        let mut all = vec![
            file(
                "holes",
                vec![
                    (Some(32000), 1),
                    (None, 5),
                    (Some(32010), 1),
                    (None, 200),
                    (Some(32020), 1),
                ],
            ),
            // 5 free
            file("wall0", vec![(Some(2722), 32000 - 2722)]),
            file("wall1", vec![(Some(32001), 9)]),
            file("wall2", vec![(Some(32011), 9)]),
            file("wall3", vec![(Some(32021), 979)]),
        ];
        for i in 0..40 {
            // 3 free before each
            let at = 33003 + i * 100;
            let to = if i == 39 { 40955 } else { at + 97 };
            let name = Box::leak(format!("far{i}").into_boxed_str());
            all.push(file(name, vec![(Some(at), to - at)]));
        }
        let mut img = volume(40 << 20, 512, 1024, &all);
        patch(&mut img, 32, AT_DATA, |r, _| wr32(&mut r[24..], 1024));
        let p = save("hidden", &img);
        let mut v = open(&p);
        let o = crate::defrag::DfOpts {
            consolidate: false,
            only_selected: false,
        };
        assert_eq!(crate::defrag::defrag_run(&mut v, &o), MV_OK);
        let holes = &v.nodes[node(&v, "holes") as usize].ext;
        assert_eq!((holes.len(), holes[0].pstart), (1, 2717 + 2));
        std::fs::remove_file(&p).unwrap();
    }

    #[test]
    fn a_window_whose_file_does_not_fit_elsewhere_is_left_for_another() {
        // The smallest gap where the file in the way fits is past cluster
        // 32767, which takes one more byte, and its record is full. There is
        // also a free gap for the whole target.
        let one = |l| (Some(l), 1);
        let file = |name, runs| TestFile {
            name,
            streams: vec![("", runs)],
        };
        let all = [
            file("target.bin", vec![(Some(38000), 3), (Some(32003), 2000)]),
            file(
                "full.bin",
                vec![one(32000), (None, 5), one(32001), (None, 200), one(32002)],
            ),
            file("wall1", vec![(Some(34003), 3997)]),
            file("wall2", vec![(Some(38003), 997)]),
            file("wall3", vec![(Some(39003), 7)]),
        ];
        let mut img = volume(40 << 20, 512, 1024, &all);
        patch(&mut img, 33, AT_DATA, |r, _| wr32(&mut r[24..], 1024));
        let p = save("window", &img);
        let before = places_of(&p);
        let mut v = open(&p);
        let (target, full) = (node(&v, "target.bin"), node(&v, "full.bin"));
        let mut planner = crate::defrag::Planner::new(v.nnodes());
        let r = crate::defrag::fix(&mut planner, &mut v, target);
        assert_eq!((r, v.nt.stuck), (MV_OK, 1));
        assert_ne!(v.nodes[full as usize].flags & crate::vol::NF_STUCK, 0);
        drop(v);
        let after = places_of(&p);
        assert_eq!(after[0], before[0], "full.bin");
        assert_eq!(after[1].1.len(), 1, "target.bin");
        std::fs::remove_file(&p).unwrap();
    }

    #[test]
    fn a_sparse_file_goes_where_what_is_in_the_way_has_another_place() {
        // It only moves whole. Next to the first gap is the cheapest window, but
        // the file there has no other place. The two next to the second one do.
        let file = |name, runs| TestFile {
            name,
            streams: vec![("", runs)],
        };
        let one = |name, from, to: u64| file(name, vec![(Some(from), to - from)]);
        let all = [
            one("wall0", 680, 1200),
            file("holes", vec![(Some(1200), 5), (None, 3), (Some(2000), 5)]),
            one("wall1", 1205, 2000),
            one("wall2", 2005, 2500),
            // 6 free
            one("stays", 2506, 2511),
            one("wall3", 2511, 3000),
            // 4 free
            one("goes1", 3004, 3007),
            one("goes2", 3007, 3010),
            one("wall4", 3010, 4095),
        ];
        let p = save("place", &volume(16 << 20, 512, UNIT, &all));
        let mut v = open(&p);
        let stays = node(&v, "stays") as usize;
        let before = v.nodes[stays].ext.clone();
        let o = crate::defrag::DfOpts {
            consolidate: false,
            only_selected: false,
        };
        assert_eq!(crate::defrag::defrag_run(&mut v, &o), MV_OK);
        let left: Vec<_> = v.nodes.iter().filter(|n| n.ext.len() > 1).collect();
        assert!(left.is_empty(), "{left:?}");
        assert_eq!(v.nodes[stays].ext, before);
        std::fs::remove_file(&p).unwrap();
    }

    #[test]
    fn joining_a_file_is_not_left_halfway_for_lack_of_room_in_its_record() {
        // Drives without a gap for the whole file, and records with room for
        // a few pieces more. It would end in more pieces than it had.
        let mut x = 1u64;
        let mut rnd = |n: u64| {
            x = x.wrapping_mul(6364136223846793005).wrapping_add(1);
            (x >> 33) % n
        };
        let mut fixed = 0;
        for round in 0..12 {
            let mut all: Vec<TestFile> = Vec::new();
            let mut at = 1200;
            let mut big = [Vec::new(), Vec::new(), Vec::new()];
            while at < 3900 {
                let n = 1 + rnd(if round % 2 == 0 { 12 } else { 60 });
                match rnd(8) {
                    0..3 => big[rnd(3) as usize].push((Some(at), n)),
                    _ if all.len() < 180 => all.push(TestFile {
                        name: Box::leak(format!("f{:03}", all.len()).into_boxed_str()),
                        streams: vec![("", vec![(Some(at), n)])],
                    }),
                    _ => {}
                }
                at += n + rnd(3);
            }
            for (i, runs) in big.into_iter().enumerate().filter(|b| !b.1.is_empty()) {
                all.push(TestFile {
                    name: ["big0", "big1", "big2"][i],
                    streams: vec![("", runs)],
                });
            }
            // all the rest is taken
            all.push(TestFile {
                name: "wall",
                streams: vec![("", vec![(Some(700), 480), (Some(3990), 60)])],
            });
            let mut img = volume(16 << 20, 512, UNIT, &all);
            for no in 32..32 + all.len() {
                let spare = 8 * rnd(12) as usize;
                patch(&mut img, no, AT_DATA, |r, _| {
                    let used = rd32(&r[24..]) as usize;
                    wr32(&mut r[24..], used.max(1024 - spare) as u32);
                });
            }
            let p = save("pieces", &img);
            let mut v = open(&p);
            let o = crate::defrag::DfOpts {
                consolidate: true,
                only_selected: false,
            };
            assert_eq!(crate::defrag::defrag_run(&mut v, &o), MV_OK);
            fixed += v.stats.unwrap().files_fixed;
            for n in v.nodes.iter().filter(|n| n.ext.len() > 1) {
                let stuck = n.flags & crate::vol::NF_STUCK != 0;
                assert!(!stuck, "{round}: {:?} {:?}", n.name, n.ext);
            }
            std::fs::remove_file(&p).unwrap();
        }
        assert!(fixed > 0);
    }

    #[test]
    fn a_half_written_record_is_put_back_after_windows_opened_the_drive() {
        // Windows writes its log over the drive's copy of the journal, but the
        // one on this computer still has what the record said. The mark stays,
        // as it may be from something later. If chkdsk took it off, there is
        // nothing to put back.
        for dirty in [true, false] {
            let img = volume(16 << 20, 512, UNIT, &files()[..1]);
            let p = save("torn", &img);
            let dir = p.with_extension("d");
            std::fs::create_dir_all(&dir).unwrap();
            let mut v = open(&p);
            assert_eq!(
                crate::journal::journal_start(&mut v, dir.to_str(), true, 0),
                MV_OK
            );
            let (ni, mut c) = (node(&v, "whole.bin"), Commit::default());
            assert_eq!(ntfs_prepare(&mut v, ni, 0, 10, 3502, &mut c), MV_OK);
            let old = v.nodes[ni as usize].ext.clone();
            assert_eq!(crate::journal::journal_log(&mut v, &c, 3502, 10, &old), 0);
            let g = v.nt.g;
            drop(v);
            // only its first sector was written
            let mut d = crate::disk::tests::open(&p, crate::disk::DISK_RW);
            assert_eq!(disk_write(&mut d, c.s[0].off, &c.s[0].after[..512]), 0);
            let log = log_places(&mut d, &g, &mut quiet).unwrap();
            assert_eq!(disk_write(&mut d, log[0].0, &restart_page(2)), 0);
            assert_eq!(ntfs_set_dirty(&mut d, &g, dirty), 0);
            let before = std::fs::read(&p).unwrap();
            assert_eq!(
                crate::journal::journal_recover(&mut d, dir.to_str(), false),
                if dirty {
                    crate::journal::JR_DONE
                } else {
                    crate::journal::JR_NONE
                }
            );
            assert_eq!(ntfs_dirty(&mut d, &g), dirty);
            crate::disk::disk_close(&mut d);
            if dirty {
                let now = std::fs::read(&p).unwrap();
                assert_eq!(runs(&now, 32), [[(Some(3000), 10)]]);
                assert_eq!(engine(&["check", p.to_str().unwrap()]).0, 0);
            } else {
                assert!(std::fs::read(&p).unwrap() == before);
            }
            std::fs::remove_file(&p).unwrap();
            std::fs::remove_dir_all(&dir).unwrap();
        }
    }

    #[test]
    fn a_dirty_mark_that_was_half_written_is_completed_without_a_journal() {
        // The other computer has it, and ntfs-3g does not mount a volume whose
        // two copies of the mark are not equal.
        use crate::journal::{journal_recover, JR_DONE, JR_NONE};
        let img = volume(16 << 20, 512, UNIT, &files()[..1]);
        let p = save("half", &img);
        let dir = p.with_extension("d");
        let g = boot_parse(&img[..4096]);
        let mut d = crate::disk::tests::open(&p, crate::disk::DISK_RW);
        let first = flag_place(&mut d, &g, g.mft, &mut quiet).unwrap();
        assert_eq!(disk_write(&mut d, first, &VOL_DIRTY.to_le_bytes()), 0);
        assert!(ntfs_half_marked(&mut d, &g));
        crate::disk::disk_close(&mut d);
        let (_, evs) = engine(&["check", p.to_str().unwrap()]);
        let said = |c: &str| evs.iter().any(|e| e["code"] == c);
        assert!(said("interrupted_run"), "{evs:?}");
        let mut d = crate::disk::tests::open(&p, crate::disk::DISK_RW);
        assert_eq!(journal_recover(&mut d, dir.to_str(), false), JR_DONE);
        let now = std::fs::read(&p).unwrap();
        let four = |at: u64| &now[at as usize..][..4 * 1024];
        assert!(four(g.mft) == four(g.mirr));
        assert!(ntfs_dirty(&mut d, &g));
        // it is only another dirty volume now
        assert_eq!(journal_recover(&mut d, dir.to_str(), false), JR_NONE);
        // Linux writes the whole record 3 with another sequence number, and its
        // files may not be intact: that is not a run of XFDefrag
        crate::disk::disk_close(&mut d);
        std::fs::write(&p, &img).unwrap();
        let mut d = crate::disk::tests::open(&p, crate::disk::DISK_RW);
        let rec = g.mft + 3 * u64::from(g.rec);
        let usa = rec + u64::from(rd16(&img[rec as usize + 4..]));
        let usn = rd16(&img[usa as usize..]).wrapping_add(1).to_le_bytes();
        for at in [usa, rec + 510, rec + 1022] {
            assert_eq!(disk_write(&mut d, at, &usn), 0);
        }
        assert_eq!(disk_write(&mut d, first, &VOL_DIRTY.to_le_bytes()), 0);
        assert!(ntfs_dirty(&mut d, &g) && !ntfs_half_marked(&mut d, &g));
        std::fs::remove_file(&p).unwrap();
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_long_name_counts_even_if_it_is_in_another_record() {
        // Snapshots are known by their long name, and moving what they
        // describe would damage them.
        let runs = |l| vec![("", vec![(Some(l), 2)])];
        let all = [
            TestFile {
                name: "{38088~1",
                streams: runs(2000),
            },
            TestFile {
                name: LONG,
                streams: runs(2010),
            },
        ];
        let mut img = volume(16 << 20, 512, UNIT, &all);
        into_two_records(&mut img);
        patch(&mut img, 32, AT_NAME, |r, at| {
            let v = at[0] + usize::from(rd16(&r[at[0] + 20..]));
            r[v + 65] = 2;
        });
        let p = save("snapshot", &img);
        let v = open(&p);
        assert_eq!(v.nt.refused.map(|r| r.0), Some("snapshots"));
        assert_eq!(v.nodes[node(&v, LONG) as usize].flags & NF_MOVABLE, 0);
        std::fs::remove_file(&p).unwrap();
    }

    #[test]
    fn a_stop_while_it_is_read_says_nothing_of_windows() {
        let hiber = [TestFile {
            name: "hiberfil.sys",
            streams: vec![("", vec![(Some(2000), 2)])],
        }];
        let img = volume(16 << 20, 512, UNIT, &hiber);
        let p = save("cut", &img);
        let args = ["check".to_string(), p.to_str().unwrap().to_string()];
        for at in 0.. {
            crate::out::install(crate::out::Run::default());
            crate::out::with_run(|r| (r.stop_at_read, r.stop_reading) = (Some(at), true));
            let rc = crate::commands::main_cmd(&args);
            let evs = crate::out::uninstall().unwrap_or_default().events();
            let said = |e: &str| evs.iter().any(|v| v["event"] == e);
            assert!(!said("error") && !said("warning"), "read {at}: {evs:?}");
            if rc == 0 {
                assert!(at > 5);
                break; // all of it was read
            }
            assert_eq!(rc, 3, "read {at}: {evs:?}");
        }
        std::fs::remove_file(&p).unwrap();
    }
}
