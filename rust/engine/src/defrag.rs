//! defrag.c: the defragmentation engine (U5).

use std::ops::Range;

use crate::disk::{disk_drop_cache, disk_read, disk_sync, disk_write};
use crate::journal::{journal_log, journal_maybe_checkpoint};
use crate::out::{self, Event};
use crate::report::{ui_cells, ui_phase, ui_status, EV_DONE, EV_READ, EV_WRITE};
use crate::util::{hash64, human_size, sort_keys, SortKey};
use crate::vol::{
    cl_busy, cl_off, cl_valid, commit_free, dirent_prepare, fat_entry_clean, fat_eoc, fat_link_run,
    fat_set, fatlink_prepare, node_cluster_at, node_find_extent, node_path, node_replace,
    step_commit, vol_alloc, vol_flush, vol_free_count, vol_free_extents, vol_release, Commit,
    Extent, Node, Vol, FS_EXFAT, NF_MOVABLE, NF_NOFATCHAIN, NF_PINNED, NF_SELECTED, OWNER_NONE,
};
use crate::{errmsg, vmsg, warnmsg};

/// `dfopts_t`
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct DfOpts {
    /// also pack files to consolidate free space
    pub consolidate: bool,
    /// restrict to NF_SELECTED nodes
    pub only_selected: bool,
}

/// `dfstats_t`
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct DfStats {
    pub bytes_copied: u64,
    pub moves: u32,
    pub files_fixed: u32,
    pub files_failed: u32,
    pub flags_set: u32,
    pub files_packed: u32,
}

/// Results of the engine (move_range, defrag_run, copy_into, journal_start).
pub const MV_OK: i32 = 0;
/// Stopped (g_stop) between steps.
pub const MV_STOPPED: i32 = 1;
pub const MV_ERR: i32 = -1;
/// Placement only.
pub const MV_NOSPACE: i32 = -2;
/// A step may be half done: the volume needs 'xfdefrag recover'.
pub const MV_FATAL: i32 = -9;
/// Recovery after a failure found that 'recover' cannot do it either: the
/// volume needs fsck (said already).
pub const MV_UNRECOVERABLE: i32 = -10;

/// Data is copied and read back in pieces of at most CHUNK bytes.
pub const CHUNK: usize = 8 << 20;

/// `io_chunk`: CHUNK in whole clusters (at least one).
pub fn io_chunk(v: &Vol) -> usize {
    let cs = v.cs as usize;
    if CHUNK < cs {
        cs
    } else {
        CHUNK / cs * cs
    }
}

/// `vchunk_t`: a piece of copied data and the hash of what was written.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct VChunk {
    pub off: u64,
    pub len: usize,
    pub h: u64,
}

/// `run_t`: a free run (start cluster, length).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct FreeRun {
    pub start: u32,
    pub len: u32,
}

// ------------------------------------------------------------------
// Bit helpers
// ------------------------------------------------------------------

/// `PENALTY`: cost of one commit, in bytes copied.
const PENALTY: u64 = 1 << 20;

/// `find_bit`: first index in [from, limit) whose bit equals `want` (or
/// limit).
fn find_bit(b: &[u64], mut from: u32, limit: u32, want: bool) -> u32 {
    while from < limit {
        let mut w = b[(from >> 6) as usize];
        if !want {
            w = !w;
        }
        w &= !0u64 << (from & 63);
        if w != 0 {
            let r = (from & !63u32) + w.trailing_zeros();
            return if r < limit { r } else { limit };
        }
        from = (from & !63u32).wrapping_add(64);
    }
    limit
}

/// `free_runs`: the free runs (into `out` when Some) and the largest (into
/// `largest`); returns how many.
pub fn free_runs(v: &Vol, out: Option<&mut Vec<FreeRun>>, largest: Option<&mut u32>) -> u32 {
    let want = out.is_some();
    let mut r: Vec<FreeRun> = Vec::new();
    let (mut n, mut big, mut i) = (0u32, 0u32, 0u32);
    while i < v.ncl {
        let s = find_bit(&v.busy, i, v.ncl, false);
        if s >= v.ncl {
            break;
        }
        let e = find_bit(&v.busy, s, v.ncl, true);
        if want {
            r.push(FreeRun {
                start: s + 2,
                len: e - s,
            });
        }
        if e - s > big {
            big = e - s;
        }
        n += 1;
        i = e;
    }
    if let Some(o) = out {
        *o = r;
    }
    if let Some(l) = largest {
        *l = big;
    }
    n
}

/// `node_needs_flag`: exFAT: a contiguous file that could have NoFatChain set.
pub fn node_needs_flag(v: &Vol, n: &Node) -> bool {
    v.fs == FS_EXFAT
        && n.flags & NF_MOVABLE != 0
        && n.ext.len() == 1
        && n.flags & NF_NOFATCHAIN == 0
}

// ------------------------------------------------------------------
// Data copy and verification
// ------------------------------------------------------------------

/// Alignment of the data copy buffer (C: xmalloc_aligned).
const ALIGN: usize = 4096;

/// `chunk_buf`: the data copy buffer, io_chunk(v) bytes, as the range of
/// `v.iobuf` it occupies. `Vol::iobuf` is a `Vec<u8>`: it is allocated
/// ALIGN - 1 bytes larger and the range starts page aligned, as
/// `util::AlignedBuf` does (C: v->iobuf from xmalloc_aligned, v->iobuf_sz
/// = its length less the slack).
fn chunk_buf(v: &mut Vol) -> Range<usize> {
    let chunk = io_chunk(v);
    if v.iobuf.len().saturating_sub(ALIGN - 1) < chunk {
        v.iobuf = Vec::new();
        v.iobuf = vec![0u8; chunk + ALIGN - 1];
    }
    let addr = v.iobuf.as_ptr() as usize;
    let off = (ALIGN - addr % ALIGN) % ALIGN;
    off..off + chunk
}

/// `copy_data`: copy the old pieces of node `ni` (logical clusters from
/// lidx on) to dst.., only what holds valid data; the pieces written go to
/// `vcp` when `v.verify`. MV_OK, MV_STOPPED or MV_ERR.
fn copy_data(
    v: &mut Vol,
    ni: u32,
    old: &[Extent],
    lidx: u32,
    dst: u32,
    vcp: &mut Vec<VChunk>,
) -> i32 {
    let f = &v.nodes[ni as usize];
    let cs = u64::from(v.cs);
    let valid_cl = f.valid.wrapping_add(cs - 1) / cs;
    let chunk = io_chunk(v);
    let buf = chunk_buf(v);
    let mut vc: Vec<VChunk> = Vec::new();
    for e in old {
        let l = e.lstart;
        let mut len = e.len;
        if u64::from(l) >= valid_cl {
            continue; // beyond the valid data: contents are undefined
        }
        if u64::from(l) + u64::from(len) > valid_cl {
            len = (valid_cl - u64::from(l)) as u32;
        }
        let mut sc = e.pstart;
        let mut dc = dst.wrapping_add(l.wrapping_sub(lidx));
        let mut left = len;
        while left != 0 {
            if out::stopped() {
                return MV_STOPPED;
            }
            let mut k = (chunk / v.cs as usize) as u32;
            if k > left {
                k = left;
            }
            let bytes = k as usize * v.cs as usize;
            let b = buf.start..buf.start + bytes;
            ui_cells(v, EV_READ, sc, k);
            let off = cl_off(v, sc);
            if disk_read(&mut v.d, off, &mut v.iobuf[b.clone()]) < 0 {
                return MV_ERR;
            }
            ui_cells(v, EV_WRITE, dc, k);
            let off = cl_off(v, dc);
            if disk_write(&mut v.d, off, &v.iobuf[b.clone()]) < 0 {
                return MV_ERR;
            }
            if v.verify {
                vchunk_add(&mut vc, off, &v.iobuf[b]);
            }
            if let Some(st) = v.stats.as_mut() {
                st.bytes_copied += bytes as u64;
            }
            sc = sc.wrapping_add(k);
            dc = dc.wrapping_add(k);
            left -= k;
        }
    }
    *vcp = vc;
    MV_OK
}

/// `vchunk_add`: add the piece written from `buf` at `off` to `vc`.
pub fn vchunk_add(vc: &mut Vec<VChunk>, off: u64, buf: &[u8]) {
    vc.push(VChunk {
        off,
        len: buf.len(),
        h: hash64(buf, 0),
    });
}

/// `verify_chunks`: read the pieces back and compare. MV_OK, MV_STOPPED or
/// MV_ERR.
pub fn verify_chunks(v: &mut Vol, vc: &[VChunk]) -> i32 {
    let buf = chunk_buf(v);
    for c in vc {
        if out::stopped() {
            return MV_STOPPED; // the step is rolled back; nothing changes
        }
        disk_drop_cache(&mut v.d, c.off, c.len as u64);
        // INFALLIBLE: pieces are at most io_chunk bytes (copy_data and copy.c
        // cut them so), as the C's buffer of io_chunk bytes needs
        let b = buf.start..buf.start + c.len;
        if disk_read(&mut v.d, c.off, &mut v.iobuf[b.clone()]) < 0 {
            return MV_ERR;
        }
        if hash64(&v.iobuf[b], 0) != c.h {
            out::errcode("io");
            errmsg!(
                "verification failed: data read back from offset {} differs from what was \
                 written.\n       The drive may be failing; nothing was changed for this \
                 file.\n",
                c.off
            );
            return MV_ERR;
        }
    }
    MV_OK
}

// ------------------------------------------------------------------
// Atomic operations
// ------------------------------------------------------------------

/// `set_chain_mode`: exFAT: switch a contiguous file between "NoFatChain"
/// and FAT-chain mode. The FAT chain is always written first, so either
/// state is valid.
fn set_chain_mode(v: &mut Vol, ni: u32, nofat: bool) -> i32 {
    let f = &v.nodes[ni as usize];
    if f.ext.len() != 1 {
        errmsg!(
            "internal error: changing the chain mode of a file in {} pieces\n",
            f.ext.len()
        );
        return MV_ERR;
    }
    let first = f.ext[0].pstart;
    let ncl = f.nclusters;
    let eoc = fat_eoc(v);
    fat_link_run(v, first, ncl, eoc);
    if !v.d.dry_run {
        // the chain goes out before the step's record: it is valid either way
        if vol_flush(v) < 0 || disk_sync(&mut v.d) < 0 {
            return MV_ERR;
        }
        let mut c = Commit::default();
        let mut rc = MV_ERR;
        if dirent_prepare(v, ni, first, nofat, &mut c) == 0
            && (v.j.is_none() || journal_log(v, &c, 0, 0, &[]) == 0)
        {
            rc = step_commit(v, &c, &[]);
        }
        commit_free(&mut c);
        if rc != MV_OK {
            return rc;
        }
    }
    let f = &mut v.nodes[ni as usize];
    if nofat {
        f.flags |= NF_NOFATCHAIN;
    } else {
        f.flags &= !NF_NOFATCHAIN;
    }
    if journal_maybe_checkpoint(v) < 0 {
        return MV_FATAL;
    }
    MV_OK
}

/// `move_range`: move logical clusters [lidx, lidx+n) of node `ni` to `dst`
/// as one journaled step. MV_*.
pub fn move_range(v: &mut Vol, ni: u32, lidx: u32, n: u32, dst: u32) -> i32 {
    let f = &v.nodes[ni as usize];
    if n == 0 || lidx.wrapping_add(n) > f.nclusters || f.flags & NF_MOVABLE == 0 {
        errmsg!(
            "internal error: invalid move of clusters {}+{} of a file of {}\n",
            lidx,
            n,
            f.nclusters
        );
        return MV_ERR;
    }
    for k in 0..n {
        let c = dst.wrapping_add(k);
        if !cl_valid(v, c) || cl_busy(v, c) {
            errmsg!("internal error: destination cluster {} is not free\n", c);
            return MV_ERR;
        }
    }
    let whole = lidx == 0 && n == f.nclusters;
    if out::verbose() >= 2 {
        let p = node_path(v, ni);
        vmsg!(
            "  move {}: clusters {}..{} ({}) -> {}\n",
            p,
            lidx,
            lidx.wrapping_add(n).wrapping_sub(1),
            n,
            dst
        );
    }
    if v.fs == FS_EXFAT && v.nodes[ni as usize].flags & NF_NOFATCHAIN != 0 && !whole {
        let r = set_chain_mode(v, ni, false);
        if r != MV_OK {
            return r;
        }
    }

    // the physical pieces being moved, in logical order
    let f = &v.nodes[ni as usize];
    let mut old: Vec<Extent> = Vec::with_capacity(f.ext.len() + 1);
    {
        let mut i = node_find_extent(f, lidx);
        let mut l = lidx;
        let end = lidx.wrapping_add(n);
        while l < end && i >= 0 && (i as usize) < f.ext.len() {
            let e = &f.ext[i as usize];
            let o = l - e.lstart;
            let len = if e.len - o < end - l {
                e.len - o
            } else {
                end - l
            };
            old.push(Extent {
                lstart: l,
                pstart: e.pstart.wrapping_add(o),
                len,
            });
            l += len;
            i += 1;
        }
    }
    let next = if lidx.wrapping_add(n) < f.nclusters {
        node_cluster_at(f, lidx + n)
    } else {
        fat_eoc(v)
    };
    let prev = if lidx != 0 {
        node_cluster_at(f, lidx - 1)
    } else {
        0
    };
    // --keep-chains: never set NoFatChain, but keep it where it already is
    let nofat = v.fs == FS_EXFAT && whole && (!v.keep_chains || f.flags & NF_NOFATCHAIN != 0);

    for k in 0..n {
        vol_alloc(v, dst.wrapping_add(k));
    }
    fat_link_run(v, dst, n, next);

    let mut c = Commit::default();
    let mut vc: Vec<VChunk> = Vec::new();
    let mut rc = MV_ERR;
    // C: goto rollback (true) / fall through (false); goto out returns
    let rollback = 'step: {
        if !v.d.dry_run {
            let pr = if lidx == 0 {
                dirent_prepare(v, ni, dst, nofat, &mut c)
            } else {
                fatlink_prepare(v, prev, dst, &mut c)
            };
            if pr < 0 {
                break 'step true;
            }
            if v.j.is_some() && journal_log(v, &c, dst, n, &old) < 0 {
                break 'step true;
            }
            rc = copy_data(v, ni, &old, lidx, dst, &mut vc);
            if rc != MV_OK {
                break 'step true;
            }
            rc = step_commit(v, &c, &vc);
            if rc == MV_FATAL {
                commit_free(&mut c);
                return rc; // the caller says what to do
            }
            if rc != MV_OK {
                break 'step true;
            }
        } else if let Some(st) = v.stats.as_mut() {
            for e in &old {
                st.bytes_copied += u64::from(e.len) * u64::from(v.cs);
            }
        }
        false
    };

    if rollback {
        for k in 0..n {
            vol_release(v, dst.wrapping_add(k));
        }
        ui_cells(v, EV_DONE, dst, n);
        commit_free(&mut c);
        return rc;
    }

    // the commit is on disk: update the in-memory model to match
    if lidx == 0 {
        let f = &mut v.nodes[ni as usize];
        if nofat {
            f.flags |= NF_NOFATCHAIN;
        } else {
            f.flags &= !NF_NOFATCHAIN;
        }
    } else {
        fat_set(v, prev, dst);
        if !v.d.dry_run {
            fat_entry_clean(v, prev);
        }
    }
    node_replace(&mut v.nodes[ni as usize], lidx, n, dst);
    for k in 0..n {
        v.owner[(dst.wrapping_add(k) - 2) as usize] = ni;
    }
    vol_free_extents(v, &old);
    ui_cells(v, EV_DONE, dst, n);
    if let Some(st) = v.stats.as_mut() {
        st.moves += 1;
    }
    rc = if journal_maybe_checkpoint(v) < 0 {
        MV_FATAL
    } else {
        MV_OK
    };
    commit_free(&mut c);
    rc
}

// ------------------------------------------------------------------
// Planning
// ------------------------------------------------------------------

/// `INF`
const INF: u64 = u64::MAX;

/// `planner_t` (C also kept the volume; Rust passes it).
#[derive(Debug, Default)]
struct Planner {
    /// per node: generation mark used while costing a window
    seen: Vec<u32>,
    gen: u32,
    /// nodes fragmented by evictions, to be fixed afterwards
    rq: Vec<u32>,
    /// second chance: finished files may be moved, but only whole
    relax: bool,
    /// contiguous files larger than this cannot be moved whole
    whole_limit: u32,
}

/// `requeue`
fn requeue(p: &mut Planner, ni: u32) {
    if p.rq.contains(&ni) {
        return;
    }
    p.rq.push(ni);
}

/// `self_shift`: does piece e, when moved to target t, overlap its own
/// current location? Returns the shift (0 if no overlap).
fn self_shift(e: &Extent, t: u32) -> u32 {
    let a0 = e.pstart;
    let a1 = e.pstart.wrapping_add(e.len);
    let b0 = t;
    let b1 = t.wrapping_add(e.len);
    if a0 < b1 && b0 < a1 && a0 != b0 {
        return a0.abs_diff(b0);
    }
    0
}

/// `self_cost`: cost of getting f's own clusters into window s: data copied
/// plus commits. A piece that has to shift by a small amount either slides
/// (one commit per shift) or hops out and back (twice the copying); take
/// the cheaper.
fn self_cost(v: &Vol, f: &Node, s: u32) -> u64 {
    let mut cost: u64 = 0;
    let mut group = false;
    for e in &f.ext {
        let t = s.wrapping_add(e.lstart);
        if t == e.pstart {
            group = false;
            continue;
        }
        cost += u64::from(e.len) * u64::from(v.cs);
        let g = self_shift(e, t);
        if g != 0 {
            let slide = u64::from(e.len).div_ceil(u64::from(g)) * PENALTY;
            let hop = u64::from(e.len) * u64::from(v.cs) + 2 * PENALTY;
            cost += if slide < hop { slide } else { hop };
            group = false;
        } else if !group {
            cost += PENALTY;
            group = true;
        }
    }
    cost
}

/// `window_cost`: cost of making f contiguous at [s, s+n). Other files'
/// clusters in the window must be moved out: a contiguous file is moved
/// whole (cost: its size), pieces of fragmented files are moved piecewise.
/// Immovable or already-defragmented ("pinned") clusters make the window
/// impossible.
fn window_cost(p: &mut Planner, v: &Vol, ni: u32, s: u32, limit: u64) -> u64 {
    let f = &v.nodes[ni as usize];
    let n = f.nclusters;
    if s < 2 || u64::from(s) + u64::from(n) > u64::from(v.ncl) + 2 {
        return INF;
    }
    let mut cost = self_cost(v, f, s);
    if cost >= limit {
        return INF;
    }
    let end = s + n;
    let mut c = s;
    p.gen = p.gen.wrapping_add(1);
    while c < end {
        if !cl_busy(v, c) {
            c = find_bit(&v.busy, c - 2, end - 2, true) + 2;
            continue;
        }
        let o = v.owner[(c - 2) as usize];
        if o == ni {
            while c < end && v.owner[(c - 2) as usize] == ni {
                c += 1;
            }
            continue;
        }
        if o == OWNER_NONE {
            return INF;
        }
        let g = &v.nodes[o as usize];
        let pinned = g.flags & NF_PINNED != 0;
        if g.flags & NF_MOVABLE == 0 || (pinned && (!p.relax || g.ext.len() != 1)) {
            return INF;
        }
        if g.ext.len() == 1 {
            // a file in one piece is only ever moved whole, so there must
            // plausibly be room for it somewhere
            if g.nclusters > p.whole_limit {
                return INF;
            }
            if p.seen[o as usize] != p.gen {
                p.seen[o as usize] = p.gen;
                // moving an already finished file is a last resort
                cost +=
                    u64::from(g.nclusters) * u64::from(v.cs) * if pinned { 2 } else { 1 } + PENALTY;
            }
            c = g.ext[0].pstart.wrapping_add(g.nclusters);
        } else {
            let mut run: u32 = 0;
            while c < end && v.owner[(c - 2) as usize] == o {
                c += 1;
                run += 1;
            }
            cost += u64::from(run) * u64::from(v.cs) + PENALTY;
        }
        if cost >= limit {
            return INF;
        }
    }
    cost
}

/// `best_window`: the cheapest window for file ni (into `out`); false if
/// none is possible.
fn best_window(p: &mut Planner, v: &Vol, ni: u32, out: &mut u32) -> bool {
    let f = &v.nodes[ni as usize];
    let n = f.nclusters;
    let mut best = INF;
    // room a displaced whole file could get: the largest gap, plus the
    // largest piece of f that will be vacated
    let mut big = 0u32;
    let mut piece = 0u32;
    free_runs(v, None, Some(&mut big));
    for e in &f.ext {
        if e.len > piece {
            piece = e.len;
        }
    }
    p.whole_limit = big.wrapping_add(piece);
    let mut bs = 0u32;
    let mut bfit = u32::MAX;
    // C: the EVAL macro
    let eval = |p: &mut Planner, s: u32, best: &mut u64, bs: &mut u32, bfit: &mut u32| {
        let c = window_cost(p, v, ni, s, *best);
        if c < *best {
            *best = c;
            *bs = s;
            *bfit = u32::MAX;
        }
    };

    // windows that keep one of the pieces where it is
    for e in &f.ext {
        if e.pstart >= e.lstart.wrapping_add(2) {
            eval(p, e.pstart - e.lstart, &mut best, &mut bs, &mut bfit);
        }
    }

    let mut fr: Vec<FreeRun> = Vec::new();
    free_runs(v, Some(&mut fr), None);
    // entirely free windows: everything copied once, one commit; best fit
    let fresh = u64::from(n) * u64::from(v.cs) + PENALTY;
    for r in &fr {
        if r.len >= n && (fresh < best || (fresh == best && r.len < bfit)) {
            best = fresh;
            bs = r.start;
            bfit = r.len;
        }
    }
    // windows starting or ending at a gap, overlapping other files
    for r in &fr {
        if r.len >= n {
            continue;
        }
        eval(p, r.start, &mut best, &mut bs, &mut bfit);
        if r.start.wrapping_add(r.len) >= n.wrapping_add(2) {
            eval(p, r.start + r.len - n, &mut best, &mut bs, &mut bfit);
        }
    }
    eval(p, 2, &mut best, &mut bs, &mut bfit);
    *out = bs;
    best != INF
}

/// `pick_outside`: a free run outside window [s, s+n): best fit for
/// `want`, else the largest.
fn pick_outside(v: &Vol, s: u32, n: u32, want: u32, dst: &mut u32, len: &mut u32) -> bool {
    let mut fr: Vec<FreeRun> = Vec::new();
    free_runs(v, Some(&mut fr), None);
    let (mut bs, mut bl, mut fit_s, mut fit_l) = (0u32, 0u32, 0u32, u32::MAX);
    let sn = s.wrapping_add(n);
    for r in &fr {
        let a = r.start;
        let b = r.start + r.len;
        let parts = [
            [a, if b < s { b } else { s }],
            [if a > sn { a } else { sn }, b],
        ];
        for [pa, pb] in parts {
            if pb <= pa {
                continue;
            }
            let l = pb - pa;
            if l > bl {
                bl = l;
                bs = pa;
            }
            if l >= want && l < fit_l {
                fit_l = l;
                fit_s = pa;
            }
        }
    }
    if fit_l != u32::MAX {
        *dst = fit_s;
        *len = fit_l;
        return true;
    }
    if bl == 0 {
        return false;
    }
    *dst = bs;
    *len = bl;
    true
}

/// `mvrun_t`: logical clusters [l, l+k) of a file.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct MvRun {
    l: u32,
    k: u32,
}

/// `fillable_runs`: logical runs of f that are misplaced and whose target
/// slots in window s are free. Pieces flagged in `skip` are left out.
fn fillable_runs(v: &Vol, f: &Node, s: u32, skip: Option<&[u8]>) -> Vec<MvRun> {
    let mut mv: Vec<MvRun> = Vec::new();
    let (mut cl, mut ck) = (0u32, 0u32);
    // C: the FLUSH macro
    fn flush(mv: &mut Vec<MvRun>, cl: u32, ck: &mut u32) {
        if *ck != 0 {
            mv.push(MvRun { l: cl, k: *ck });
            *ck = 0;
        }
    }
    for (i, e) in f.ext.iter().enumerate() {
        if e.pstart == s.wrapping_add(e.lstart) || skip.is_some_and(|k| k[i] != 0) {
            flush(&mut mv, cl, &mut ck);
            continue;
        }
        let t0 = s.wrapping_add(e.lstart).wrapping_sub(2);
        let t1 = t0.wrapping_add(e.len);
        let mut x = t0;
        while x < t1 {
            let a = find_bit(&v.busy, x, t1, false);
            if a > x {
                flush(&mut mv, cl, &mut ck);
            }
            if a >= t1 {
                break;
            }
            let b = find_bit(&v.busy, a, t1, true);
            let l = e.lstart + (a - t0);
            let k = b - a;
            if ck != 0 && cl.wrapping_add(ck) == l {
                ck += k;
            } else {
                flush(&mut mv, cl, &mut ck);
                cl = l;
                ck = k;
            }
            x = b;
        }
    }
    flush(&mut mv, cl, &mut ck);
    mv
}

/// `place`: make file ni contiguous at [s, s+n), moving other files'
/// clusters out of the way as needed.
fn place(p: &mut Planner, v: &mut Vol, ni: u32, s: u32) -> i32 {
    let n0 = v.nodes[ni as usize].nclusters;
    let mut guard: u64 = 0;
    loop {
        if out::stopped() {
            return MV_STOPPED;
        }
        if guard > 8 * u64::from(n0) + 256 {
            errmsg!("internal error: placement did not converge\n");
            return MV_ERR;
        }
        guard += 1; // C: the for loop's guard++, run on every continue
        let f = &v.nodes[ni as usize];
        let n = f.nclusters;
        let end = s.wrapping_add(n);

        let done = f.ext.iter().all(|e| e.pstart == s.wrapping_add(e.lstart));
        if done {
            return MV_OK;
        }

        // pieces that would have to slide a long way in small steps
        let (mut odst, mut oavail) = (0u32, 0u32);
        let have_out = pick_outside(v, s, n, n, &mut odst, &mut oavail);
        let mut heavy = vec![0u8; f.ext.len() + 1];
        let mut first_heavy: i32 = -1;
        for (i, e) in f.ext.iter().enumerate() {
            let g = self_shift(e, s.wrapping_add(e.lstart));
            if g != 0 && e.len.wrapping_add(g).wrapping_sub(1) / g > 4 && have_out && oavail > g {
                heavy[i] = 1;
                if first_heavy < 0 {
                    first_heavy = i as i32;
                }
            }
        }

        // 1. move misplaced pieces into free target slots
        let mut mv = fillable_runs(v, f, s, Some(&heavy));
        if mv.is_empty() && first_heavy >= 0 {
            // 2. hop a sliding piece out of the window; it comes back in
            //    one move on the next round
            let e = f.ext[first_heavy as usize];
            let t = s.wrapping_add(e.lstart);
            let (mut dst, mut avail) = (0u32, 0u32);
            if !pick_outside(v, s, n, e.len, &mut dst, &mut avail) {
                return MV_NOSPACE;
            }
            let k = if e.len < avail { e.len } else { avail };
            let l = if e.pstart > t {
                e.lstart
            } else {
                e.lstart + e.len - k
            };
            let rc = move_range(v, ni, l, k, dst);
            if rc != MV_OK {
                return rc;
            }
            continue;
        }
        if mv.is_empty() {
            mv = fillable_runs(v, f, s, None); // sliding after all
        }
        if !mv.is_empty() {
            let mut rc = MV_OK;
            for r in &mv {
                if rc != MV_OK {
                    break;
                }
                rc = move_range(v, ni, r.l, r.k, s.wrapping_add(r.l));
            }
            if rc != MV_OK {
                return rc;
            }
            continue;
        }

        // 3. every misplaced cluster's slot is taken: move the occupant of
        //    the first such slot out of the window
        let mut slot = 0u32;
        for e in &f.ext {
            if slot != 0 {
                break;
            }
            if e.pstart == s.wrapping_add(e.lstart) {
                continue;
            }
            let t0 = s.wrapping_add(e.lstart).wrapping_sub(2);
            let b = find_bit(&v.busy, t0, t0.wrapping_add(e.len), true);
            if b < t0.wrapping_add(e.len) {
                slot = b + 2;
            }
        }
        if slot == 0 {
            errmsg!("internal error: no occupied slot in the window\n");
            return MV_ERR;
        }
        let o = v.owner[(slot - 2) as usize];
        if o == OWNER_NONE {
            return MV_NOSPACE;
        }
        let g = &v.nodes[o as usize];
        if o != ni && g.flags & NF_MOVABLE == 0 {
            return MV_NOSPACE;
        }
        if o != ni && g.flags & NF_PINNED != 0 {
            // a finished file may only move whole, so it stays in one piece
            let (mut pd, mut pa) = (0u32, 0u32);
            if !p.relax
                || g.ext.len() != 1
                || !pick_outside(v, s, n, g.nclusters, &mut pd, &mut pa)
                || pa < g.nclusters
            {
                return MV_NOSPACE;
            }
            let gn = g.nclusters;
            let r = move_range(v, o, 0, gn, pd);
            if r != MV_OK {
                return r;
            }
            continue;
        }
        let Some(gi) = g
            .ext
            .iter()
            .position(|e| e.pstart <= slot && slot < e.pstart.wrapping_add(e.len))
        else {
            errmsg!(
                "internal error: cluster {} is not where its file says\n",
                slot
            );
            return MV_ERR;
        };
        let ge = g.ext[gi].pstart.wrapping_add(g.ext[gi].len);
        let j0 = g.ext[gi].lstart + (slot - g.ext[gi].pstart);
        let m = (if ge < end { ge } else { end }).wrapping_sub(slot);
        let (mut dst, mut avail) = (0u32, 0u32);
        let rc;
        if o != ni && g.ext.len() == 1 {
            // never split a file that is in one piece: move it whole
            let gn = g.nclusters;
            if !pick_outside(v, s, n, gn, &mut dst, &mut avail) || avail < gn {
                return MV_NOSPACE;
            }
            rc = move_range(v, o, 0, gn, dst);
        } else {
            if !pick_outside(v, s, n, m, &mut dst, &mut avail) {
                return MV_NOSPACE;
            }
            rc = move_range(v, o, j0, if m < avail { m } else { avail }, dst);
            if rc == MV_OK && o != ni && v.nodes[o as usize].ext.len() > 1 {
                requeue(p, o);
            }
        }
        if rc != MV_OK {
            return rc;
        }
    }
}

/// `consolidate`: move contiguous files down into gaps until nothing more
/// can be packed.
fn consolidate(v: &mut Vol) -> i32 {
    for _pass in 0..256 {
        let mut fr: Vec<FreeRun> = Vec::new();
        let nfr = free_runs(v, Some(&mut fr), None);
        if nfr <= 1 {
            return MV_OK;
        }
        // candidates: files in one piece, largest (then highest) first
        let mut keys: Vec<SortKey> = Vec::with_capacity(v.nodes.len() + 1);
        for i in 1..v.nnodes() {
            let g = &v.nodes[i as usize];
            if g.flags & NF_MOVABLE != 0 && g.ext.len() == 1 {
                keys.push(SortKey {
                    k1: u64::from(g.nclusters),
                    k2: u64::from(g.ext[0].pstart),
                    idx: i,
                });
            }
        }
        sort_keys(&mut keys);
        let cand: Vec<u32> = keys.iter().map(|k| k.idx).collect();
        let nc = cand.len();
        let mut used = vec![0u8; nc + 1];
        let mut moved = false;
        let mut rc = MV_OK;
        for h in &fr {
            if rc != MV_OK {
                break;
            }
            let mut pos = h.start;
            let mut rem = h.len;
            while rem != 0 && rc == MV_OK {
                // first candidate that fits (sorted by size, descending)
                let (mut lo, mut hi) = (0usize, nc);
                while lo < hi {
                    let mid = (lo + hi) / 2;
                    if v.nodes[cand[mid] as usize].nclusters > rem {
                        lo = mid + 1;
                    } else {
                        hi = mid;
                    }
                }
                let mut pick = usize::MAX;
                for (k, &ci) in cand.iter().enumerate().skip(lo) {
                    let g = &v.nodes[ci as usize];
                    if used[k] == 0 && g.ext.len() == 1 && g.ext[0].pstart > pos {
                        pick = k;
                        break;
                    }
                }
                if pick == usize::MAX {
                    break;
                }
                if out::stopped() {
                    rc = MV_STOPPED;
                    break;
                }
                let gi = cand[pick];
                let gn = v.nodes[gi as usize].nclusters;
                let p = node_path(v, gi);
                ui_phase("consolidate", Some(&p), 0, 0);
                ui_status(v, &format!("Packing {p}"));
                rc = move_range(v, gi, 0, gn, pos);
                if rc != MV_OK {
                    break;
                }
                used[pick] = 1;
                pos += gn;
                rem -= gn;
                moved = true;
                if let Some(st) = v.stats.as_mut() {
                    st.files_packed += 1;
                }
            }
        }
        if rc != MV_OK {
            return rc;
        }
        if !moved {
            return MV_OK;
        }
    }
    MV_OK
}

// ------------------------------------------------------------------
// Driver
// ------------------------------------------------------------------

/// `st->field++` on the totals defrag_run keeps in `v.stats`.
fn count(v: &mut Vol, f: fn(&mut DfStats) -> &mut u32) {
    if let Some(st) = v.stats.as_mut() {
        *f(st) += 1;
    }
}

/// `defrag_run`: defragment (and with o.consolidate, pack). The totals
/// start at zero in `v.stats` and stay there for the caller, who reads them
/// after ui_live_end (C: memset(st), v->stats = st, and v->stats = NULL at
/// the end while the caller kept st). MV_OK, MV_STOPPED, MV_ERR or MV_FATAL.
pub fn defrag_run(v: &mut Vol, o: &DfOpts) -> i32 {
    v.stats = Some(DfStats::default());
    let nnodes = v.nnodes();
    let mut p = Planner {
        seen: vec![0u32; nnodes as usize + 1],
        ..Planner::default()
    };

    let mut q: Vec<u32> = Vec::with_capacity(nnodes as usize + 1);
    let mut tries = vec![0u8; nnodes as usize + 1];
    let mut target = vec![0u8; nnodes as usize + 1];
    let mut was_frag = vec![false; nnodes as usize + 1];
    for i in 1..nnodes {
        let n = &mut v.nodes[i as usize];
        n.flags &= !NF_PINNED;
        was_frag[i as usize] = n.ext.len() > 1;
        if n.flags & NF_MOVABLE == 0 || (o.only_selected && n.flags & NF_SELECTED == 0) {
            continue;
        }
        if n.ext.len() > 1 {
            q.push(i);
            target[i as usize] = 1;
        }
    }
    {
        // largest first
        let mut keys: Vec<SortKey> = q
            .iter()
            .map(|&i| SortKey {
                k1: u64::from(v.nodes[i as usize].nclusters),
                k2: 0,
                idx: i,
            })
            .collect();
        sort_keys(&mut keys);
        for (k, key) in keys.iter().enumerate() {
            q[k] = key.idx;
        }
    }
    let ntargets = q.len() as u32;

    let mut rc = MV_OK;
    let mut qi = 0usize;
    while qi < q.len() && rc == MV_OK {
        let ni = q[qi];
        let item = if (qi as u32) < ntargets {
            qi as u32 + 1
        } else {
            ntargets
        };
        qi += 1;
        if out::stopped() {
            rc = MV_STOPPED;
            break;
        }
        let f = &mut v.nodes[ni as usize];
        if f.ext.len() <= 1 {
            f.flags |= NF_PINNED;
            if target[ni as usize] == 1 {
                count(v, |t| &mut t.files_fixed);
                target[ni as usize] = 2;
            }
            continue;
        }
        tries[ni as usize] = tries[ni as usize].wrapping_add(1);
        let pieces = f.ext.len();
        let path = node_path(v, ni);
        ui_phase("defragment", Some(&path), item, ntargets);
        ui_status(v, &format!("Defragmenting {path} ({item} of {ntargets})"));
        vmsg!("Defragmenting {} ({} pieces)\n", path, pieces);
        let mut s = 0u32;
        let mut r = MV_NOSPACE;
        if best_window(&mut p, v, ni, &mut s) {
            r = place(&mut p, v, ni, s);
        }
        if r == MV_OK {
            v.nodes[ni as usize].flags |= NF_PINNED;
            if target[ni as usize] == 1 {
                count(v, |t| &mut t.files_fixed);
                target[ni as usize] = 2;
            }
        } else if r != MV_NOSPACE {
            rc = r;
        }
        // files that our evictions broke into pieces get another turn
        for &x in &p.rq {
            if tries[x as usize] >= 3 || v.nodes[x as usize].ext.len() <= 1 {
                continue;
            }
            q.push(x);
        }
        p.rq.clear();
    }
    // second chance for what is left: finished files may now be moved out
    // of the way, but only whole
    p.relax = true;
    q.clear();
    for i in 1..nnodes {
        if v.nodes[i as usize].ext.len() > 1 && (target[i as usize] == 1 || tries[i as usize] != 0)
        {
            q.push(i);
        }
    }
    let mut qi = 0usize;
    while qi < q.len() && rc == MV_OK {
        let ni = q[qi];
        qi += 1;
        if v.nodes[ni as usize].ext.len() <= 1 || tries[ni as usize] >= 4 {
            continue;
        }
        if out::stopped() {
            rc = MV_STOPPED;
            break;
        }
        tries[ni as usize] = tries[ni as usize].wrapping_add(1);
        let path = node_path(v, ni);
        ui_phase("make_room", Some(&path), 0, 0);
        ui_status(v, &format!("Making room for {path}"));
        vmsg!("Second attempt for {}\n", path);
        let mut s = 0u32;
        let mut r = MV_NOSPACE;
        if best_window(&mut p, v, ni, &mut s) {
            r = place(&mut p, v, ni, s);
        }
        if r == MV_OK {
            v.nodes[ni as usize].flags |= NF_PINNED;
            if target[ni as usize] == 1 {
                count(v, |t| &mut t.files_fixed);
                target[ni as usize] = 2;
            }
        } else if r != MV_NOSPACE {
            rc = r;
        }
        for &x in &p.rq {
            if v.nodes[x as usize].ext.len() <= 1 || tries[x as usize] >= 4 {
                continue;
            }
            if tries[x as usize] == 0 {
                tries[x as usize] = 1; // collateral: report it if it stays split
            }
            q.push(x);
        }
        p.rq.clear();
    }
    let mut i = 1u32;
    while i < nnodes && rc == MV_OK {
        let ii = i as usize;
        i += 1;
        if v.nodes[ii].ext.len() <= 1 || (target[ii] == 0 && was_frag[ii]) {
            continue;
        }
        let path = node_path(v, ii as u32);
        if target[ii] != 0 {
            let mut largest = 0u32;
            free_runs(v, None, Some(&mut largest));
            let cs = u64::from(v.cs);
            let need = u64::from(v.nodes[ii].nclusters) * cs;
            let big = u64::from(largest) * cs;
            let nfree = u64::from(vol_free_count(v)) * cs;
            count(v, |t| &mut t.files_failed);
            out::errcode("not_defragmented");
            warnmsg!(
                "could not defragment {}: it needs {} in one piece, but the largest free \
                 piece is {}\n         ({} free in all). Free up some space, or copy the \
                 file off the drive and back with 'xfdefrag copy'.\n",
                path,
                human_size(need),
                human_size(big),
                human_size(nfree)
            );
            if out::json() {
                Event::new("not_defragmented")
                    .str("path", &path)
                    .u64("needs", need)
                    .u64("largest_free", big)
                    .u64("free_bytes", nfree)
                    .emit();
            }
        } else {
            // must not happen: files in one piece are only moved whole
            warnmsg!(
                "{} was split while making room and could not be put back together\n",
                path
            );
        }
    }

    if rc == MV_OK && o.consolidate {
        ui_phase("consolidate", None, 0, 0);
        ui_status(v, "Consolidating free space");
        rc = consolidate(v);
    }
    if rc == MV_OK && !v.keep_chains && v.fs == FS_EXFAT {
        ui_phase("mark_contiguous", None, 0, 0);
        let mut i = 1u32;
        while i < nnodes && rc == MV_OK {
            let n = &v.nodes[i as usize];
            let ni = i;
            i += 1;
            if o.only_selected && n.flags & NF_SELECTED == 0 {
                continue;
            }
            if node_needs_flag(v, n) {
                if out::stopped() {
                    rc = MV_STOPPED;
                    break;
                }
                rc = set_chain_mode(v, ni, true);
                if rc == MV_OK {
                    count(v, |t| &mut t.flags_set);
                }
            }
        }
    }
    // C: v->stats = NULL; the totals stay in v.stats for the caller (U0)
    v.iobuf = Vec::new();
    if rc == MV_OK || rc == MV_STOPPED || rc == MV_FATAL {
        rc
    } else {
        MV_ERR
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::disk::Disk;
    use crate::out::{Out, Run};
    use crate::util::{bit_get, bit_set, rd32, wr32};
    use crate::vol::{FS_FAT32, N_FILE, N_ROOT};
    use std::fmt::Write as _;

    /// A volume of `ncl` clusters with the given busy clusters (no owner).
    fn vol_with(ncl: u32, busy: &[u32]) -> Vol {
        let mut v = Vol::new(Disk::default());
        v.ncl = ncl;
        v.cs = 4096;
        v.busy = vec![0; ncl.div_ceil(64) as usize];
        v.owner = vec![OWNER_NONE; ncl as usize];
        for &c in busy {
            bit_set(&mut v.busy, u64::from(c - 2));
        }
        v
    }

    #[test]
    fn free_runs_lists_gaps_in_cluster_numbers() {
        // clusters are numbered from 2: the runs must say 2.., not 0..,
        // or every move would land two clusters off
        let v = vol_with(10, &[4, 5, 9]);
        let mut runs = Vec::new();
        let mut big = 0;
        assert_eq!(free_runs(&v, Some(&mut runs), Some(&mut big)), 3);
        let want = [(2, 2), (6, 3), (10, 2)];
        let got: Vec<(u32, u32)> = runs.iter().map(|r| (r.start, r.len)).collect();
        assert_eq!(got, want);
        assert_eq!(big, 3);
        // counting alone gives the same answer
        assert_eq!(free_runs(&v, None, None), 3);
    }

    #[test]
    fn free_runs_crosses_bitmap_words() {
        // a gap spanning the 64-bit word boundary is one run, not two
        let busy: Vec<u32> = (2..2 + 130).filter(|c| !(60..140).contains(c)).collect();
        let v = vol_with(130, &busy);
        let mut runs = Vec::new();
        let mut big = 0;
        assert_eq!(free_runs(&v, Some(&mut runs), Some(&mut big)), 1);
        assert_eq!((runs[0].start, runs[0].len), (60, 72));
        assert_eq!(big, 72);
        // a full volume has none
        let full: Vec<u32> = (2..2 + 130).collect();
        let v = vol_with(130, &full);
        assert_eq!(free_runs(&v, None, Some(&mut big)), 0);
        assert_eq!(big, 0);
    }

    #[test]
    fn node_needs_flag_only_for_contiguous_movable_exfat_files() {
        let mut v = vol_with(10, &[]);
        v.fs = FS_EXFAT;
        let one = Extent {
            lstart: 0,
            pstart: 2,
            len: 3,
        };
        let mut n = Node {
            flags: NF_MOVABLE,
            nclusters: 3,
            ext: vec![one],
            ..Node::default()
        };
        assert!(node_needs_flag(&v, &n));
        // already flagged: nothing to do
        n.flags |= NF_NOFATCHAIN;
        assert!(!node_needs_flag(&v, &n));
        // a system file we may not touch
        n.flags = 0;
        assert!(!node_needs_flag(&v, &n));
        // in two pieces the FAT chain is needed
        n.flags = NF_MOVABLE;
        n.ext.push(Extent {
            lstart: 3,
            pstart: 8,
            len: 1,
        });
        assert!(!node_needs_flag(&v, &n));
        // FAT has no such flag
        n.ext.pop();
        v.fs = FS_FAT32;
        assert!(!node_needs_flag(&v, &n));
    }

    #[test]
    fn vchunk_add_keeps_offset_length_and_hash_of_what_was_written() {
        let mut vc = Vec::new();
        vchunk_add(&mut vc, 4096, b"abcd");
        vchunk_add(&mut vc, 8192, b"");
        assert_eq!(
            vc,
            vec![
                VChunk {
                    off: 4096,
                    len: 4,
                    h: hash64(b"abcd", 0)
                },
                VChunk {
                    off: 8192,
                    len: 0,
                    h: hash64(b"", 0)
                },
            ]
        );
    }

    /// A volume on a temporary image file of `data`.
    fn vol_on_file(name: &str, data: &[u8]) -> (Vol, std::path::PathBuf) {
        let path = std::env::temp_dir().join(format!("xfdefrag-u5-{}-{name}", std::process::id()));
        std::fs::write(&path, data).unwrap();
        let f = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open(&path)
            .unwrap();
        let mut d = Disk::default();
        d.fd = Some(f);
        d.size = data.len() as u64;
        d.writable = true;
        let mut v = Vol::new(d);
        v.cs = 4096;
        (v, path)
    }

    #[test]
    fn verify_chunks_accepts_good_data_and_reports_what_differs() {
        let data: Vec<u8> = (0..16384u32).map(|i| (i * 7) as u8).collect();
        let (mut v, path) = vol_on_file("verify", &data);
        out::install(Run::default());
        let mut vc = Vec::new();
        vchunk_add(&mut vc, 0, &data[..4096]);
        vchunk_add(&mut vc, 8192, &data[8192..]);
        assert_eq!(verify_chunks(&mut v, &vc), MV_OK);
        // the copy buffer is page aligned, as C's xmalloc_aligned
        let r = chunk_buf(&mut v);
        assert_eq!(v.iobuf[r.clone()].as_ptr() as usize % ALIGN, 0);
        assert_eq!(r.len(), io_chunk(&v));

        // the drive did not keep what was written at 8192
        let mut bad = data.clone();
        bad[9000] ^= 1;
        std::fs::write(&path, &bad).unwrap();
        assert_eq!(verify_chunks(&mut v, &vc), MV_ERR);
        let run = out::uninstall().unwrap();
        let ev: Vec<_> = run
            .captured
            .iter()
            .filter_map(|o| match o {
                Out::Event(e) => Some(e.clone()),
                Out::Log(_) => None,
            })
            .collect();
        assert_eq!(ev.len(), 1);
        assert_eq!(ev[0]["code"], "io");
        assert_eq!(
            ev[0]["message"],
            "verification failed: data read back from offset 8192 differs from what was \
             written.\n       The drive may be failing; nothing was changed for this file."
        );
        // a stop between pieces abandons the step without reading
        out::install(Run::default());
        out::set_stop();
        assert_eq!(verify_chunks(&mut v, &vc), MV_STOPPED);
        out::uninstall();
        let _ = std::fs::remove_file(&path);
    }

    // --------------------------------------------------------------
    // Planner against the C (testdata/defrag_plan.c)
    // --------------------------------------------------------------

    /// The xorshift64 generator of defrag_plan.c.
    struct Rng(u64);

    impl Rng {
        fn rnd(&mut self, n: u32) -> u32 {
            self.0 ^= self.0 << 13;
            self.0 ^= self.0 >> 7;
            self.0 ^= self.0 << 17;
            (self.0 % u64::from(n)) as u32
        }
    }

    /// gen() of defrag_plan.c; with `fat`, the FAT (and exFAT bitmap)
    /// written as vol_open would have read them.
    fn gen(seed: u64, fs: i32, fat: bool) -> (Vol, Rng) {
        let mut r = Rng(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15).wrapping_add(1));
        let mut d = Disk::default();
        d.dry_run = true;
        let mut v = Vol::new(d);
        v.fs = fs;
        v.ss = 512;
        v.ncl = 40 + r.rnd(220);
        v.cs = 1 << (9 + r.rnd(13));
        v.busy = vec![0; v.ncl.div_ceil(64) as usize];
        v.owner = vec![OWNER_NONE; v.ncl as usize];
        v.fat_mem = ((v.ncl + 2) * 4).div_ceil(v.ss) * v.ss;
        v.fat = vec![0; v.fat_mem as usize];
        v.fat_dirty = vec![0; (v.fat_mem / v.ss) as usize];
        v.bmp_mem = v.ncl.div_ceil(8).div_ceil(v.ss) * v.ss;
        v.bmp = vec![0; v.bmp_mem as usize];
        v.bmp_dirty = vec![0; (v.bmp_mem / v.ss) as usize];
        let (eoc, bad, mask) = if fs == FS_EXFAT {
            (0xFFFF_FFFFu32, 0xFFFF_FFF7u32, 0xFFFF_FFFFu32)
        } else {
            (0x0FFF_FFFF, 0x0FFF_FFF7, 0x0FFF_FFFF)
        };
        let nfiles = 1 + r.rnd(14);
        v.nodes.push(Node {
            ntype: N_ROOT,
            ..Node::default()
        });
        for i in 1..=nfiles {
            let mut n = Node {
                name: Some(format!("f{i}")),
                ntype: N_FILE,
                ..Node::default()
            };
            n.flags = if r.rnd(8) == 0 { 0 } else { NF_MOVABLE };
            if r.rnd(6) == 0 {
                n.flags |= NF_PINNED;
            }
            let nofat = r.rnd(4) == 0;
            let np = 1 + r.rnd(5);
            for _ in 0..np {
                let len = 1 + r.rnd(10);
                let start = r.rnd(v.ncl);
                let mut c0 = u32::MAX;
                for t in 0..v.ncl {
                    let c = (start + t) % v.ncl;
                    if c + len > v.ncl {
                        continue;
                    }
                    if (0..len).all(|k| !bit_get(&v.busy, u64::from(c + k))) {
                        c0 = c;
                        break;
                    }
                }
                if c0 == u32::MAX {
                    continue;
                }
                for k in 0..len {
                    bit_set(&mut v.busy, u64::from(c0 + k));
                    v.owner[(c0 + k) as usize] = i;
                    if fs == FS_EXFAT {
                        v.bmp[((c0 + k) / 8) as usize] |= 1 << ((c0 + k) % 8);
                    }
                }
                match n.ext.last_mut() {
                    Some(l) if l.pstart + l.len == c0 + 2 => l.len += len,
                    _ => n.ext.push(Extent {
                        lstart: n.nclusters,
                        pstart: c0 + 2,
                        len,
                    }),
                }
                n.nclusters += len;
            }
            if nofat && n.ext.len() == 1 {
                n.flags |= NF_NOFATCHAIN;
            }
            n.size = u64::from(n.nclusters) * u64::from(v.cs);
            n.valid = n.size;
            if fat {
                let cl: Vec<u32> = n
                    .ext
                    .iter()
                    .flat_map(|e| e.pstart..e.pstart + e.len)
                    .collect();
                for (k, &c) in cl.iter().enumerate() {
                    let next = cl.get(k + 1).copied().unwrap_or(eoc);
                    wr32(&mut v.fat[c as usize * 4..], next & mask);
                }
            }
            v.nodes.push(n);
        }
        let nbad = r.rnd(4);
        for _ in 0..nbad {
            let c = r.rnd(v.ncl);
            if !bit_get(&v.busy, u64::from(c)) {
                bit_set(&mut v.busy, u64::from(c));
                if fat {
                    wr32(&mut v.fat[(c + 2) as usize * 4..], bad & mask);
                }
            }
        }
        (v, r)
    }

    /// pure() of defrag_plan.c.
    fn pure(seed: u64) -> String {
        let (mut v, mut r) = gen(seed, FS_FAT32, false);
        let mut o = String::new();
        let mut fr = Vec::new();
        let mut big = 0;
        let nfr = free_runs(&v, Some(&mut fr), Some(&mut big));
        let _ = write!(
            o,
            "V {seed} ncl={} cs={} nfr={nfr} big={big} runs=",
            v.ncl, v.cs
        );
        for x in &fr {
            let _ = write!(o, "{}:{},", x.start, x.len);
        }
        o.push('\n');
        let mut p = Planner {
            seen: vec![0; v.nodes.len() + 1],
            ..Planner::default()
        };
        for i in 1..v.nnodes() {
            v.fs = FS_EXFAT;
            let needs = node_needs_flag(&v, &v.nodes[i as usize]);
            v.fs = FS_FAT32;
            let _ = writeln!(o, "N {i} needs={}", u8::from(needs));
            let f = &v.nodes[i as usize];
            if f.ext.len() <= 1 || f.flags & NF_MOVABLE == 0 {
                continue;
            }
            p.relax = r.rnd(2) != 0;
            let mut s = 0;
            let ok = best_window(&mut p, &v, i, &mut s);
            let _ = writeln!(o, "B {i} ok={} s={s} wl={}", u8::from(ok), p.whole_limit);
            if ok {
                let sc = self_cost(&v, f, s);
                let wc = window_cost(&mut p, &v, i, s, INF);
                let _ = writeln!(o, "C {sc} {wc}");
                o.push('F');
                for m in fillable_runs(&v, f, s, None) {
                    let _ = write!(o, " {}:{}", m.l, m.k);
                }
                o.push('\n');
            }
            let want = 1 + r.rnd(f.nclusters);
            let (mut dst, mut len) = (0, 0);
            let po = pick_outside(&v, s, f.nclusters, want, &mut dst, &mut len);
            let _ = writeln!(o, "O {want} {} {dst} {len}", u8::from(po));
            let s2 = r.rnd(v.ncl + 4);
            let _ = writeln!(o, "W {s2} {}", window_cost(&mut p, &v, i, s2, INF));
        }
        o
    }

    /// dry() of defrag_plan.c.
    fn dry(seed: u64) -> String {
        let fs = if seed & 1 != 0 { FS_EXFAT } else { FS_FAT32 };
        let (mut v, _) = gen(seed, fs, true);
        v.keep_chains = (seed >> 1) & 1 != 0;
        let opts = DfOpts {
            consolidate: (seed >> 2) & 1 != 0,
            only_selected: false,
        };
        let rc = defrag_run(&mut v, &opts);
        let st = v.stats.unwrap_or_default();
        let mut o = String::new();
        let _ = writeln!(
            o,
            "R {seed} rc={rc} moves={} bytes={} fixed={} failed={} packed={} flags={}",
            st.moves,
            st.bytes_copied,
            st.files_fixed,
            st.files_failed,
            st.files_packed,
            st.flags_set
        );
        for (i, n) in v.nodes.iter().enumerate().skip(1) {
            let _ = write!(o, "E {i} {}", n.flags);
            for e in &n.ext {
                let _ = write!(o, " {}:{}:{}", e.lstart, e.pstart, e.len);
            }
            o.push('\n');
        }
        let mask = if fs == FS_EXFAT {
            u32::MAX
        } else {
            0x0FFF_FFFF
        };
        for c in 2..v.ncl + 2 {
            let _ = write!(o, "{:x},", rd32(&v.fat[c as usize * 4..]) & mask);
        }
        o.push('\n');
        o
    }

    fn fnv(s: &str) -> u64 {
        let mut h: u64 = 0xcbf2_9ce4_8422_2325;
        for &b in s.as_bytes() {
            h ^= u64::from(b);
            h = h.wrapping_mul(0x0100_0000_01b3);
        }
        h
    }

    /// Each `<kind> <first> <last> <hash>` line of testdata/defrag_plan.txt
    /// against what `f` prints for those seeds.
    fn check_against_c(kind: &str, f: fn(u64) -> String) {
        let want = include_str!("../testdata/defrag_plan.txt");
        let mut n = 0;
        for line in want.lines() {
            let w: Vec<&str> = line.split(' ').collect();
            if w[0] != kind {
                continue;
            }
            let (a, b): (u64, u64) = (w[1].parse().unwrap(), w[2].parse().unwrap());
            let got: String = (a..=b).map(f).collect();
            assert_eq!(
                format!("{:016x}", fnv(&got)),
                w[3],
                "{kind}: a seed in {a}..={b} differs from the C; testdata/defrag_plan.c \
                 <seed> prints the C's text of one seed"
            );
            n += b - a + 1;
        }
        assert_eq!(n, 3000);
    }

    #[test]
    fn planning_functions_choose_as_the_c() {
        // the bench compares images byte by byte: every window, run and
        // destination must be the one v1.3.0 picks, ties included
        check_against_c("pure", pure);
    }

    #[test]
    #[ignore = "needs U2 (vol_alloc, fat_link_run, node_replace...), U3 \
                (journal_maybe_checkpoint) and U4 (ui_*): run after integration"]
    fn dry_runs_leave_every_file_where_the_c_does() {
        out::install(Run::default());
        check_against_c("dry", dry);
        out::uninstall();
    }
}
