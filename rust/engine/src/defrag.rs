//! defrag.c: the defragmentation engine (U5).

use crate::disk::{disk_drop_cache, disk_read, disk_sync, disk_write, Disk};
use crate::journal::{journal_log, journal_maybe_checkpoint};
use crate::ntfs::{
    ntfs_all_fit, ntfs_nodes_fit, ntfs_prepare, ntfs_same_record, ntfs_spare, ntfs_split,
    ntfs_too_far,
};
use crate::out::{self, Event};
use crate::report::{
    ui_cells, ui_phase, ui_redraw, ui_step, ui_target, ui_verified, Step, Target, EV_DONE, EV_READ,
    EV_WRITE,
};
use crate::util::{bit_clr, bit_set, hash64, human_size, sort_keys, AlignedBuf, SortKey};
use crate::vol::{
    cl_busy, cl_off, cl_valid, dirent_prepare, fat_entry_clean, fat_eoc, fat_link_run, fat_set,
    fatlink_prepare, node_cluster_at, node_find_extent, node_path, node_replace, step_commit,
    vol_alloc, vol_flush, vol_free_count, vol_free_extents, vol_release, Commit, Extent, Node, Vol,
    FS_EXFAT, FS_NTFS, NF_MOVABLE, NF_NOFATCHAIN, NF_PINNED, NF_SELECTED, NF_STUCK, NF_WHOLE,
    OWNER_NONE,
};
use crate::{errmsg, vmsg, warnmsg};
use std::collections::BTreeSet;
use std::time::{Duration, Instant};

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct DfOpts {
    /// also pack files to consolidate free space
    pub consolidate: bool,
    /// restrict to NF_SELECTED nodes
    pub only_selected: bool,
}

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
/// Asked to stop: stopped between steps.
pub const MV_STOPPED: i32 = 1;
pub const MV_ERR: i32 = -1;
/// No room to make the file contiguous (only `place` returns it), or, on
/// NTFS, for its list of runs (`move_range`).
pub const MV_NOSPACE: i32 = -2;
/// A step may be half done: the volume needs recovery.
pub const MV_FATAL: i32 = -9;
/// Recovery after a failure found that 'recover' cannot do it either: the
/// volume needs fsck (already reported).
pub const MV_UNRECOVERABLE: i32 = -10;

/// Data is copied and read back in pieces of at most CHUNK bytes.
pub const CHUNK: usize = 8 << 20;

/// `io_chunk`: CHUNK in whole clusters (at least one).
pub fn io_chunk(v: &Vol) -> usize {
    let cs = v.cs as usize;
    (CHUNK / cs).max(1) * cs
}

/// A piece of copied data and the hash of what was written.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct VChunk {
    pub off: u64,
    pub len: usize,
    pub h: u64,
}

/// A free run (start cluster, length).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct FreeRun {
    pub start: u32,
    pub len: u32,
}

// ------------------------------------------------------------------
// Free space
// ------------------------------------------------------------------

/// `find_bit`: first index in [from, limit) whose bit equals `want` (or
/// limit).
pub fn find_bit(b: &[u64], mut from: u32, limit: u32, want: bool) -> u32 {
    while from < limit {
        let mut w = b[(from >> 6) as usize];
        if !want {
            w = !w;
        }
        w &= !0u64 << (from & 63);
        if w != 0 {
            let r = (from & !63u32) + w.trailing_zeros();
            return r.min(limit);
        }
        from = (from & !63u32).wrapping_add(64);
    }
    limit
}

/// `free_runs`: the free runs, in cluster order.
pub fn free_runs(v: &Vol) -> Vec<FreeRun> {
    let mut r: Vec<FreeRun> = Vec::new();
    let mut i = 0u32;
    while i < v.ncl {
        let s = find_bit(&v.busy, i, v.ncl, false);
        if s >= v.ncl {
            break;
        }
        let e = find_bit(&v.busy, s, v.ncl, true);
        r.push(FreeRun {
            start: s + 2,
            len: e - s,
        });
        i = e;
    }
    r
}

/// The length of the largest free run (0 if none).
pub fn largest_free_run(v: &Vol) -> u32 {
    free_runs(v).iter().map(|r| r.len).max().unwrap_or(0)
}

// ------------------------------------------------------------------
// Data copy and verification
// ------------------------------------------------------------------

/// `chunk_buf`: make `v.iobuf`, the data copy buffer, at least
/// io_chunk(v) bytes.
fn chunk_buf(v: &mut Vol) {
    let chunk = io_chunk(v);
    if v.iobuf.as_slice().len() < chunk {
        v.iobuf = AlignedBuf::default(); // the old one goes first
        v.iobuf = AlignedBuf::new(chunk);
    }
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
    chunk_buf(v);
    let mut vc: Vec<VChunk> = Vec::new();
    for e in old {
        let l = e.lstart;
        if u64::from(l) >= valid_cl {
            continue; // beyond the valid data: contents are undefined
        }
        let mut sc = e.pstart;
        let mut dc = dst.wrapping_add(l.wrapping_sub(lidx));
        let mut left = u64::from(e.len).min(valid_cl - u64::from(l)) as u32;
        while left != 0 {
            if out::stopped() {
                return MV_STOPPED;
            }
            let k = ((chunk / v.cs as usize) as u32).min(left);
            let bytes = k as usize * v.cs as usize;
            ui_cells(v, EV_READ, sc, k);
            let off = cl_off(v, sc);
            if disk_read(&mut v.d, off, &mut v.iobuf.as_mut_slice()[..bytes]) < 0 {
                return MV_ERR;
            }
            ui_cells(v, EV_WRITE, dc, k);
            let off = cl_off(v, dc);
            let b = &v.iobuf.as_slice()[..bytes];
            if disk_write(&mut v.d, off, b) < 0 {
                return MV_ERR;
            }
            if v.verify {
                vchunk_add(&mut vc, off, b);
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
    chunk_buf(v);
    for c in vc {
        if out::stopped() {
            return MV_STOPPED; // the step is rolled back; nothing changes
        }
        let cl = 2 + ((c.off - v.heap_off) / u64::from(v.cs)) as u32;
        ui_cells(v, EV_READ, cl, (c.len as u32).div_ceil(v.cs));
        disk_drop_cache(&mut v.d, c.off, c.len as u64);
        // INFALLIBLE: pieces are at most io_chunk bytes (copy_data, copy_into
        // and grow_dir cut them so), and the buffer is at least that
        let b = &mut v.iobuf.as_mut_slice()[..c.len];
        if disk_read(&mut v.d, c.off, b) < 0 {
            return MV_ERR;
        }
        if hash64(b, 0) != c.h {
            out::errcode("io");
            errmsg!(
                "verification failed: data read back from offset {} differs from what was \
                 written.\n       The drive may be failing; nothing was changed for this \
                 file.\n",
                c.off
            );
            return MV_ERR;
        }
        ui_verified(v, c.len as u64);
    }
    MV_OK
}

// ------------------------------------------------------------------
// Atomic operations
// ------------------------------------------------------------------

/// `node_needs_flag`: exFAT: a contiguous file that could have NoFatChain set.
pub fn node_needs_flag(v: &Vol, n: &Node) -> bool {
    v.fs == FS_EXFAT
        && n.flags & NF_MOVABLE != 0
        && n.ext.len() == 1
        && n.flags & NF_NOFATCHAIN == 0
}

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
/// as one journaled step, or on NTFS as one per file record that says where
/// they are, with all the data copied before the first of them. MV_*;
/// MV_NOSPACE only on NTFS, when the new list of runs does not fit in its record.
pub fn move_range(v: &mut Vol, ni: u32, lidx: u32, n: u32, dst: u32) -> i32 {
    if v.fs != FS_NTFS {
        return move_step(v, ni, lidx, n, dst, false);
    }
    let parts = ntfs_split(v, ni, lidx, n);
    let copied = parts.len() > 1 && !v.d.dry_run;
    if copied {
        // all or none: with only some of them moved, the file would be in more
        // pieces than before
        let r = ntfs_all_fit(v, ni, &parts, dst);
        if r == MV_NOSPACE {
            stuck(v, ni);
        }
        if r != MV_OK {
            return r;
        }
        // the copy is what takes long: a stop leaves the file where it was
        if !range_free(v, dst, n) {
            return MV_ERR;
        }
        ui_step(v, ni, lidx, n, dst);
        let old = pieces(&v.nodes[ni as usize], lidx, n);
        let mut vc = Vec::new();
        let mut r = copy_data(v, ni, &old, lidx, dst, &mut vc);
        if r == MV_OK && !vc.is_empty() {
            r = if disk_sync(&mut v.d) < 0 {
                MV_ERR
            } else {
                verify_chunks(v, &vc)
            };
        }
        if r != MV_OK {
            ui_cells(v, EV_DONE, dst, n);
            return r;
        }
    }
    let mut r = MV_OK;
    for (l, k) in parts {
        r = move_step(v, ni, l, k, dst + (l - lidx), copied);
        if r == MV_NOSPACE {
            stuck(v, ni);
        }
        if r != MV_OK {
            break;
        }
    }
    r
}

/// The new list of runs of node `ni` did not fit in its record.
fn stuck(v: &mut Vol, ni: u32) {
    let f = &mut v.nodes[ni as usize].flags;
    v.nt.stuck += u32::from(*f & NF_STUCK == 0);
    *f |= NF_WHOLE | NF_STUCK;
}

/// Whether nothing is using [dst, dst+n) (reported if not).
fn range_free(v: &Vol, dst: u32, n: u32) -> bool {
    for k in 0..n {
        let c = dst.wrapping_add(k);
        if !cl_valid(v, c) || cl_busy(v, c) {
            errmsg!("internal error: destination cluster {} is not free\n", c);
            return false;
        }
    }
    true
}

/// The physical pieces with the clusters [lidx, lidx+n) of `f`, in logical
/// order.
fn pieces(f: &Node, lidx: u32, n: u32) -> Vec<Extent> {
    let mut old: Vec<Extent> = Vec::with_capacity(f.ext.len() + 1);
    let mut i = node_find_extent(f, lidx);
    let mut l = lidx;
    let end = lidx.wrapping_add(n);
    while l < end && i >= 0 && (i as usize) < f.ext.len() {
        let e = &f.ext[i as usize];
        let o = l - e.lstart;
        let len = (e.len - o).min(end - l);
        old.push(Extent {
            lstart: l,
            pstart: e.pstart.wrapping_add(o),
            len,
        });
        l += len;
        i += 1;
    }
    old
}

/// One step of `move_range`; copied: the data are already in `dst`.
fn move_step(v: &mut Vol, ni: u32, lidx: u32, n: u32, dst: u32, copied: bool) -> i32 {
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
    if !range_free(v, dst, n) {
        return MV_ERR;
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

    let f = &v.nodes[ni as usize];
    let old = pieces(f, lidx, n);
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
    ui_step(v, ni, lidx, n, dst);

    let mut c = Commit::default();
    let mut vc: Vec<VChunk> = Vec::new();
    let mut rc = MV_ERR;
    // true: roll the step back
    let rollback = 'step: {
        if !v.d.dry_run {
            let pr = if v.fs == FS_NTFS {
                rc = ntfs_prepare(v, ni, lidx, n, dst, &mut c);
                rc
            } else if lidx == 0 {
                dirent_prepare(v, ni, dst, nofat, &mut c)
            } else {
                fatlink_prepare(v, prev, dst, &mut c)
            };
            if pr < 0 {
                break 'step true;
            }
            rc = MV_ERR;
            if v.j.is_some() && journal_log(v, &c, dst, n, &old) < 0 {
                break 'step true;
            }
            if !copied {
                rc = copy_data(v, ni, &old, lidx, dst, &mut vc);
                if rc != MV_OK {
                    break 'step true;
                }
            }
            rc = step_commit(v, &c, &vc);
            if rc == MV_FATAL {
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
    v.owner.fill(dst as usize - 2, n as usize, ni);
    vol_free_extents(v, &old);
    ui_cells(v, EV_DONE, dst, n);
    count(v, |t| &mut t.moves);
    if journal_maybe_checkpoint(v) < 0 {
        MV_FATAL
    } else {
        MV_OK
    }
}

// ------------------------------------------------------------------
// Planning
// ------------------------------------------------------------------

const INF: u64 = u64::MAX;
/// Cost of one commit, in bytes copied.
const PENALTY: u64 = 1 << 20;

#[derive(Debug, Default)]
pub(crate) struct Planner {
    /// per node: generation mark used while costing a window
    seen: Vec<u32>,
    gen: u32,
    /// nodes fragmented by evictions, to be fixed afterwards
    rq: Vec<u32>,
    /// second chance: finished files may be moved, but only whole
    relax: bool,
    /// contiguous files larger than this cannot be moved whole
    whole_limit: u32,
    /// how many more pieces the file being placed can be in (NTFS)
    spare: u32,
    /// windows from this cluster on do not fit in the record of the file being
    /// placed (NTFS)
    too_far: Option<u32>,
    /// files that cannot leave their place for it (NTFS)
    stay: Vec<u32>,
}

impl Planner {
    pub fn new(nnodes: u32) -> Planner {
        Planner {
            seen: vec![0u32; nnodes as usize + 1],
            ..Planner::default()
        }
    }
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
            cost += slide.min(hop);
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
    let whole = f.flags & NF_WHOLE != 0;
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
    let mut stretches = 0u32;
    while c < end {
        // what goes to each stretch of the window can leave a piece before it
        // and another one after it
        stretches += 1;
        if stretches > p.spare / 2 {
            return INF;
        }
        if !cl_busy(v, c) {
            c = find_bit(&v.busy, c - 2, end - 2, true) + 2;
            continue;
        }
        let o = v.owner[(c - 2) as usize];
        if o == ni {
            if whole {
                return INF;
            }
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
        if g.flags & NF_STUCK != 0
            || p.stay.contains(&o)
            || (g.ext.len() > 1 && (whole || g.flags & NF_WHOLE != 0))
        {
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

/// `best_window`: the cheapest window for file ni; None if none is
/// possible.
fn best_window(p: &mut Planner, v: &Vol, ni: u32) -> Option<u32> {
    let f = &v.nodes[ni as usize];
    let n = f.nclusters;
    let mut best = INF;
    // room a displaced whole file could get: the largest gap, plus the
    // largest piece of f that will be vacated
    let whole = f.flags & NF_WHOLE != 0;
    let vacated = f.ext.iter().filter(|_| !whole).map(|e| e.len).max();
    p.whole_limit = largest_free_run(v).wrapping_add(vacated.unwrap_or(0));
    p.spare = if v.fs == FS_NTFS && !whole {
        ntfs_spare(v, ni)
    } else {
        u32::MAX
    };
    let mut bs = 0u32;
    let mut bfit = u32::MAX;
    let fr = free_runs(v);
    let mut gaps = BTreeSet::new();
    if whole && p.relax {
        gaps = fr.iter().map(|r| (r.len, r.start)).collect();
    }
    let mut eval = |p: &mut Planner, s: u32, best: &mut u64, bs: &mut u32, bfit: &mut u32| {
        if p.too_far.is_some_and(|t| s >= t) || (whole && out::stopped()) {
            return;
        }
        let c = window_cost(p, v, ni, s, *best);
        if c < *best && (!whole || all_outside(v, &fr, &mut gaps, s, n).is_some()) {
            *best = c;
            *bs = s;
            *bfit = u32::MAX;
        }
    };

    // windows that keep one of the pieces where it is
    for e in f.ext.iter().filter(|_| !whole) {
        if e.pstart >= e.lstart.wrapping_add(2) {
            eval(p, e.pstart - e.lstart, &mut best, &mut bs, &mut bfit);
        }
    }

    // entirely free windows: everything copied once, one commit; best fit
    let fresh = u64::from(n) * u64::from(v.cs) + PENALTY;
    for r in &fr {
        let better = fresh < best || (fresh == best && r.len < bfit);
        if r.len >= n && better && p.too_far.is_none_or(|t| r.start < t) {
            best = fresh;
            bs = r.start;
            bfit = r.len;
        }
    }
    // nothing makes room for one that can only move whole until the others have
    // had their turn
    if whole && (best != INF || !p.relax) {
        return (best != INF).then_some(bs);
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
    (best != INF).then_some(bs)
}

/// Where each of the files in window [s, s+n), which are in one piece, would go,
/// as (node, cluster); None if there is no room outside for one of them. A file
/// that can only move whole vacates nothing until they are all out. `fr` are the
/// free runs, and `gaps` the same as (length, start), which is left as it was.
fn all_outside(
    v: &Vol,
    fr: &[FreeRun],
    gaps: &mut BTreeSet<(u32, u32)>,
    s: u32,
    n: u32,
) -> Option<Vec<(u32, u32)>> {
    let end = s + n;
    // what is changed in `gaps`: true if it was added
    let mut log: Vec<(bool, (u32, u32))> = Vec::new();
    let mut set = |gaps: &mut BTreeSet<(u32, u32)>, add: bool, len: u32, start: u32| {
        if len != 0 {
            let g = (len, start);
            let _ = if add { gaps.insert(g) } else { gaps.remove(&g) };
            log.push((add, g));
        }
    };
    let first = fr.partition_point(|r| r.start + r.len < s);
    for r in fr[first..].iter().take_while(|r| r.start < end) {
        let e = r.start + r.len;
        set(gaps, false, r.len, r.start);
        set(gaps, true, e.min(s).saturating_sub(r.start), r.start);
        set(gaps, true, e.saturating_sub(end), end);
    }
    let mut to = Some(Vec::new());
    let mut c = s;
    while let Some(list) = &mut to {
        c = find_bit(&v.busy, c - 2, end - 2, true) + 2;
        if c >= end {
            break;
        }
        let o = v.owner[(c - 2) as usize];
        let g = &v.nodes[o as usize];
        let (at, gn) = (g.ext[0].pstart, g.nclusters);
        // the first one that fits is the one of pick_outside
        let Some(&(len, start)) = gaps.range((gn, 0)..).next() else {
            to = None;
            break;
        };
        list.push((o, start));
        set(gaps, false, len, start);
        set(gaps, true, len - gn, start + gn);
        // what it had before the window is free for the next ones, with the gap
        // before it; only the first one can have it
        if at < s {
            let mut from = at;
            let i = fr.partition_point(|r| r.start < at);
            if let Some(r) = fr[..i].last().filter(|r| r.start + r.len == at) {
                from = if r.start == start {
                    start + gn
                } else {
                    r.start
                };
                set(gaps, false, at - from, from);
            }
            set(gaps, true, s - from, from);
        }
        c = at + gn;
    }
    for (add, g) in log.into_iter().rev() {
        let _ = if add { gaps.remove(&g) } else { gaps.insert(g) };
    }
    to
}

/// `pick_outside`: a free run outside window [s, s+n), as (start, length):
/// best fit for `want`, else the largest.
fn pick_outside(v: &Vol, s: u32, n: u32, want: u32) -> Option<(u32, u32)> {
    let (mut bs, mut bl, mut fit_s, mut fit_l) = (0u32, 0u32, 0u32, u32::MAX);
    let sn = s.wrapping_add(n);
    for r in &free_runs(v) {
        let a = r.start;
        let b = r.start + r.len;
        let parts = [[a, b.min(s)], [a.max(sn), b]];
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
        return Some((fit_s, fit_l));
    }
    (bl != 0).then_some((bs, bl))
}

/// Logical clusters [l, l+k) of a file.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MvRun {
    l: u32,
    k: u32,
}

/// `fillable_runs`: logical runs of f that are misplaced and whose target
/// slots in window s are free. Pieces flagged in `skip` are left out.
fn fillable_runs(v: &Vol, f: &Node, s: u32, skip: Option<&[bool]>) -> Vec<MvRun> {
    let mut mv: Vec<MvRun> = Vec::new();
    let (mut cl, mut ck) = (0u32, 0u32);
    fn flush(mv: &mut Vec<MvRun>, cl: u32, ck: &mut u32) {
        if *ck != 0 {
            mv.push(MvRun { l: cl, k: *ck });
            *ck = 0;
        }
    }
    for (i, e) in f.ext.iter().enumerate() {
        if e.pstart == s.wrapping_add(e.lstart) || skip.is_some_and(|k| k[i]) {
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

/// `move_range`, or `rehearse_move`.
type Move<'a> = &'a mut dyn FnMut(&mut Vol, u32, u32, u32, u32) -> i32;

/// `place`: make file ni contiguous at [s, s+n), moving other files'
/// clusters out of the way as needed.
fn place(p: &mut Planner, v: &mut Vol, ni: u32, s: u32, move_range: Move<'_>) -> i32 {
    let n0 = v.nodes[ni as usize].nclusters;
    let mut guard: u64 = 0;
    v.round.clear();
    loop {
        if out::stopped() {
            return MV_STOPPED;
        }
        if guard > 8 * u64::from(n0) + 256 {
            errmsg!("internal error: placement did not converge\n");
            return MV_ERR;
        }
        guard += 1;
        let f = &v.nodes[ni as usize];
        let n = f.nclusters;
        let end = s.wrapping_add(n);

        let done = f.ext.iter().all(|e| e.pstart == s.wrapping_add(e.lstart));
        if done {
            return MV_OK;
        }

        // what can only move whole waits until the others are out of its window
        let mut slot = 0u32;
        if f.flags & NF_WHOLE != 0 {
            let mut c = s;
            while slot == 0 && c < end {
                c = find_bit(&v.busy, c - 2, end - 2, true) + 2;
                if c < end && v.owner[(c - 2) as usize] != ni {
                    slot = c;
                }
                c += 1;
            }
        }

        // pieces that would have to slide a long way in small steps
        let oavail = pick_outside(v, s, n, n).map(|(_, l)| l);
        let heavy: Vec<bool> = f
            .ext
            .iter()
            .map(|e| {
                let g = self_shift(e, s.wrapping_add(e.lstart));
                g != 0
                    && e.len.wrapping_add(g).wrapping_sub(1) / g > 4
                    && oavail.is_some_and(|a| a > g)
            })
            .collect();
        let first_heavy = heavy.iter().position(|&h| h);

        // 1. move misplaced pieces into free target slots
        let mut mv = Vec::new();
        if slot == 0 {
            mv = fillable_runs(v, f, s, Some(&heavy));
        }
        if let (true, Some(h)) = (mv.is_empty(), first_heavy) {
            // 2. hop a sliding piece out of the window; it comes back in
            // one move on the next round
            let e = f.ext[h];
            let t = s.wrapping_add(e.lstart);
            let Some((dst, avail)) = pick_outside(v, s, n, e.len) else {
                return MV_NOSPACE;
            };
            let k = e.len.min(avail);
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
        if mv.is_empty() && slot == 0 {
            mv = fillable_runs(v, f, s, None); // sliding after all
        }
        if !mv.is_empty() {
            let mut rc = MV_OK;
            v.round.clone_from(&mv);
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
            let gn = g.nclusters;
            if !p.relax || g.ext.len() != 1 {
                return MV_NOSPACE;
            }
            let Some((pd, _)) = pick_outside(v, s, n, gn).filter(|&(_, a)| a >= gn) else {
                return MV_NOSPACE;
            };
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
        let m = ge.min(end).wrapping_sub(slot);
        let rc;
        if o != ni && g.ext.len() == 1 {
            // never split a file that is in one piece: move it whole
            let gn = g.nclusters;
            let Some((dst, _)) = pick_outside(v, s, n, gn).filter(|&(_, a)| a >= gn) else {
                return MV_NOSPACE;
            };
            rc = move_range(v, o, 0, gn, dst);
        } else {
            let Some((dst, avail)) = pick_outside(v, s, n, m) else {
                return MV_NOSPACE;
            };
            rc = move_range(v, o, j0, m.min(avail), dst);
            if rc == MV_OK && o != ni && v.nodes[o as usize].ext.len() > 1 && !p.rq.contains(&o) {
                p.rq.push(o);
            }
        }
        if rc != MV_OK {
            return rc;
        }
    }
}

/// The bytes a step writes: only what holds data is copied.
fn step_bytes(v: &Vol, ni: u32, lidx: u32, n: u32) -> u64 {
    let data = v.nodes[ni as usize].valid.div_ceil(u64::from(v.cs));
    data.saturating_sub(u64::from(lidx)).min(u64::from(n)) * u64::from(v.cs)
}

/// What `move_range` does to the parts of the model `place` looks at, and to
/// the totals.
fn rehearse_move(v: &mut Vol, ni: u32, lidx: u32, n: u32, dst: u32) -> i32 {
    let bytes = step_bytes(v, ni, lidx, n);
    if let Some(st) = v.stats.as_mut() {
        st.bytes_copied += bytes;
        st.moves += 1;
    }
    let f = &mut v.nodes[ni as usize];
    for e in &f.ext {
        let (a, b) = (e.lstart.max(lidx), (e.lstart + e.len).min(lidx + n));
        if a >= b {
            continue;
        }
        let i = e.pstart + (a - e.lstart) - 2;
        for k in i..i + (b - a) {
            bit_clr(&mut v.busy, u64::from(k));
        }
        v.owner.fill(i as usize, (b - a) as usize, OWNER_NONE);
    }
    for i in dst - 2..dst - 2 + n {
        bit_set(&mut v.busy, u64::from(i));
    }
    v.owner.fill(dst as usize - 2, n as usize, ni);
    node_replace(f, lidx, n, dst);
    MV_OK
}

/// Limits of what `rehearse` calculates at once, in steps and in time. A file
/// in thousands of pieces can need many more, and nothing is copied meanwhile.
const REHEARSED: u32 = 2000;
const REHEARSING: Duration = Duration::from_secs(1);

/// The bytes that will be copied and the steps needed once `step`, if there is
/// one in progress, is over and the file of `target` is in its place, and
/// whether the whole calculation was completed. It works on a copy of the
/// model, so the result is what `place` will do. Past REHEARSED or REHEARSING,
/// the rest is estimated from what was done. None if that put nothing in its
/// place.
pub fn rehearse(v: &Vol, target: Option<Target>, step: &Step) -> (Option<(u64, u64)>, bool) {
    let now = v.stats.unwrap_or_default();
    let (mut bytes, mut moves) = (now.bytes_copied, u64::from(now.moves));
    let n = step.end - step.start;
    if n != 0 {
        bytes = step.before + step_bytes(v, step.ni, step.lidx, n);
        moves += 1;
    }
    let Some(t) = target else {
        return (Some((bytes, moves)), true);
    };
    let mut m = Vol::new(Disk::default());
    (m.cs, m.ncl) = (v.cs, v.ncl);
    (m.busy, m.owner) = (v.busy.clone(), v.owner.clone());
    let node = |f: &Node| Node {
        flags: f.flags,
        valid: f.valid,
        nclusters: f.nclusters,
        ext: f.ext.clone(),
        ..Node::default()
    };
    m.nodes = v.nodes.iter().map(node).collect();
    if n != 0 {
        rehearse_move(&mut m, step.ni, step.lidx, n, step.start);
    }
    m.stats = Some(DfStats::default());
    let to_go = |m: &Vol| {
        let away = |e: &&Extent| e.pstart != t.start + e.lstart;
        let f = &m.nodes[t.ni as usize];
        f.ext.iter().filter(away).map(|e| e.len).sum::<u32>()
    };
    let all = to_go(&m);
    let began = Instant::now();
    let mut go = |m: &mut Vol, ni, lidx, n, dst| {
        if m.stats.is_some_and(|st| st.moves >= REHEARSED) || began.elapsed() > REHEARSING {
            return MV_STOPPED;
        }
        rehearse_move(m, ni, lidx, n, dst)
    };
    for r in &v.round {
        if node_cluster_at(&m.nodes[t.ni as usize], r.l) != t.start + r.l {
            go(&mut m, t.ni, r.l, r.k, t.start + r.l);
        }
    }
    let mut p = Planner {
        relax: true, // the window has already been chosen
        ..Planner::default()
    };
    let whole = place(&mut p, &mut m, t.ni, t.start, &mut go) != MV_STOPPED;
    let placed = all - to_go(&m);
    if !whole && placed == 0 {
        return (None, false);
    }
    let times = if whole {
        1.0
    } else {
        f64::from(all) / f64::from(placed)
    };
    let st = m.stats.unwrap_or_default();
    bytes += (st.bytes_copied as f64 * times) as u64;
    moves += (f64::from(st.moves) * times) as u64;
    (Some((bytes, moves)), whole)
}

/// Whether file ni, which can only move whole, can go to the window that starts at
/// `start`: if there is room in the records for the new lists of runs, its own and
/// those of what is there. Nothing is moved before that is known. With MV_NOSPACE,
/// `p` says what not to try again.
fn records_fit(p: &mut Planner, v: &mut Vol, ni: u32, start: u32) -> i32 {
    let fr = free_runs(v);
    let mut gaps = fr.iter().map(|r| (r.len, r.start)).collect();
    let n = v.nodes[ni as usize].nclusters;
    let Some(mut to) = all_outside(v, &fr, &mut gaps, start, n) else {
        errmsg!("internal error: a window without room for what is in it\n");
        return MV_ERR;
    };
    to.push((ni, start));
    let (r, no) = ntfs_nodes_fit(v, &to);
    if r != MV_NOSPACE {
        return r;
    }
    if no != ni {
        p.stay.push(no);
        return r;
    }
    let far = match ntfs_too_far(v, ni, start + 1) {
        Ok(at) => at,
        Err(r) => return r,
    };
    if far <= start {
        p.too_far = Some(far);
    } else {
        // it fits, but not with what the others take from its record
        for &(o, _) in to.iter().filter(|t| t.0 != ni) {
            if ntfs_same_record(v, o, ni) {
                p.stay.push(o);
            }
        }
    }
    r
}

/// Makes file ni contiguous in the cheapest window, if there is one.
pub(crate) fn fix(p: &mut Planner, v: &mut Vol, ni: u32) -> i32 {
    p.too_far = None;
    p.stay.clear();
    loop {
        let Some(start) = best_window(p, v, ni) else {
            return if out::stopped() {
                MV_STOPPED
            } else {
                MV_NOSPACE
            };
        };
        if v.nodes[ni as usize].flags & NF_WHOLE != 0 && !v.d.dry_run {
            let r = records_fit(p, v, ni, start);
            if r == MV_NOSPACE {
                continue;
            }
            if r != MV_OK {
                return r;
            }
        }
        let before = v.nt.stuck;
        ui_target(Some(Target { ni, start }));
        let rc = place(p, v, ni, start, &mut move_range);
        ui_target(None);
        // NTFS: a file turned out not to be movable, so there may be a better
        // window without it
        if rc != MV_NOSPACE || v.nt.stuck == before {
            return rc;
        }
    }
}

/// `consolidate`: move contiguous files down into gaps until nothing more
/// can be packed.
fn consolidate(v: &mut Vol) -> i32 {
    for _pass in 0..256 {
        let fr = free_runs(v);
        if fr.len() <= 1 {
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
        let mut used = vec![false; cand.len()];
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
                let lo = cand.partition_point(|&c| v.nodes[c as usize].nclusters > rem);
                let Some(pick) = (lo..cand.len()).find(|&k| {
                    let g = &v.nodes[cand[k] as usize];
                    !used[k] && g.ext.len() == 1 && g.ext[0].pstart > pos
                }) else {
                    break;
                };
                if out::stopping() {
                    rc = MV_STOPPED;
                    break;
                }
                let gi = cand[pick];
                let gn = v.nodes[gi as usize].nclusters;
                let p = node_path(v, gi);
                ui_phase("consolidate", Some(&p), 0, 0);
                ui_redraw(v);
                rc = move_range(v, gi, 0, gn, pos);
                if rc == MV_NOSPACE {
                    // NTFS: it stays where it is
                    used[pick] = true;
                    rc = MV_OK;
                    continue;
                }
                if rc != MV_OK {
                    break;
                }
                used[pick] = true;
                pos += gn;
                rem -= gn;
                moved = true;
                count(v, |t| &mut t.files_packed);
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

/// One more in a total defrag_run keeps in `v.stats`.
fn count(v: &mut Vol, f: fn(&mut DfStats) -> &mut u32) {
    if let Some(st) = v.stats.as_mut() {
        *f(st) += 1;
    }
}

/// File ni is in one piece: it stays put from now on, and a target counts
/// as fixed once.
fn pin(v: &mut Vol, target: &mut [u8], ni: u32) {
    v.nodes[ni as usize].flags |= NF_PINNED;
    if target[ni as usize] == 1 {
        count(v, |t| &mut t.files_fixed);
        target[ni as usize] = 2;
    }
}

/// `defrag_run`: defragment (and with o.consolidate, pack). The totals
/// start at zero in `v.stats` and stay there for the caller, who reads them
/// after ui_live_end. MV_OK, MV_STOPPED, MV_ERR or MV_FATAL.
pub fn defrag_run(v: &mut Vol, o: &DfOpts) -> i32 {
    v.stats = Some(DfStats::default());
    let nnodes = v.nnodes();
    let mut p = Planner::new(nnodes);

    let mut q: Vec<u32> = Vec::new();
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
    q = keys.iter().map(|k| k.idx).collect();
    let ntargets = q.len() as u32;

    let mut rc = MV_OK;
    let mut qi = 0usize;
    while qi < q.len() && rc == MV_OK {
        let ni = q[qi];
        let item = (qi as u32).saturating_add(1).min(ntargets);
        qi += 1;
        if out::stopping() {
            rc = MV_STOPPED;
            break;
        }
        let f = &v.nodes[ni as usize];
        if f.ext.len() <= 1 {
            pin(v, &mut target, ni);
            continue;
        }
        tries[ni as usize] = tries[ni as usize].wrapping_add(1);
        let pieces = f.ext.len();
        let path = node_path(v, ni);
        ui_phase("defragment", Some(&path), item, ntargets);
        ui_redraw(v);
        vmsg!("Defragmenting {} ({} pieces)\n", path, pieces);
        let r = fix(&mut p, v, ni);
        if r == MV_OK {
            pin(v, &mut target, ni);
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
        if out::stopping() {
            rc = MV_STOPPED;
            break;
        }
        tries[ni as usize] = tries[ni as usize].wrapping_add(1);
        let path = node_path(v, ni);
        ui_phase("make_room", Some(&path), 0, 0);
        ui_redraw(v);
        vmsg!("Second attempt for {}\n", path);
        let r = fix(&mut p, v, ni);
        if r == MV_OK {
            pin(v, &mut target, ni);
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
            let cs = u64::from(v.cs);
            let need = u64::from(v.nodes[ii].nclusters) * cs;
            let big = u64::from(largest_free_run(v)) * cs;
            let nfree = u64::from(vol_free_count(v)) * cs;
            count(v, |t| &mut t.files_failed);
            out::errcode("not_defragmented");
            if v.fs == FS_NTFS && big >= need {
                warnmsg!(
                    "could not defragment {}: its file record has no room for the new list of \
                     clusters.\n         Copy the file off the drive and back.\n",
                    path
                );
            } else {
                warnmsg!(
                    "could not defragment {}: it needs {} in one piece, but the largest free \
                     piece is {}\n         ({} free in all). Free up some space, or copy the \
                     file off the drive and back{}.\n",
                    path,
                    human_size(need),
                    human_size(big),
                    human_size(nfree),
                    if v.fs == FS_NTFS {
                        "" // it takes no copies
                    } else {
                        " with 'Copy a file in one piece'"
                    }
                );
            }
            Event::new("not_defragmented")
                .str("path", &path)
                .u64("needs", need)
                .u64("largest_free", big)
                .u64("free_bytes", nfree)
                .emit();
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
        ui_redraw(v);
        rc = consolidate(v);
    }
    if rc == MV_OK && !v.keep_chains && v.fs == FS_EXFAT {
        let selected = |n: &Node| !o.only_selected || n.flags & NF_SELECTED != 0;
        let nodes = &v.nodes[1..nnodes as usize];
        let all = nodes
            .iter()
            .filter(|n| selected(n) && node_needs_flag(v, n));
        let all = all.count() as u32;
        let mut done = 0u32;
        let mut i = 1u32;
        while i < nnodes && rc == MV_OK {
            let n = &v.nodes[i as usize];
            let ni = i;
            i += 1;
            if selected(n) && node_needs_flag(v, n) {
                if out::stopping() {
                    rc = MV_STOPPED;
                    break;
                }
                done += 1;
                ui_phase("mark_contiguous", None, done, all);
                ui_redraw(v);
                rc = set_chain_mode(v, ni, true);
                if rc == MV_OK {
                    count(v, |t| &mut t.flags_set);
                }
            }
        }
    }
    v.iobuf = AlignedBuf::default();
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
    use crate::report::ui_live_begin;
    use crate::util::{bit_get, bit_set, rd32, wr32, Owners};
    use crate::vol::{FS_FAT32, N_FILE, N_ROOT};
    use std::fmt::Write as _;
    use std::sync::atomic::Ordering;

    /// A volume of `ncl` clusters with the given busy clusters (no owner).
    fn vol_with(ncl: u32, busy: &[u32]) -> Vol {
        let mut v = Vol::new(Disk::default());
        v.ncl = ncl;
        v.cs = 4096;
        v.busy = vec![0; ncl.div_ceil(64) as usize];
        v.owner = Owners::new(ncl as usize, OWNER_NONE);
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
        let want = [(2, 2), (6, 3), (10, 2)];
        let got: Vec<(u32, u32)> = free_runs(&v).iter().map(|r| (r.start, r.len)).collect();
        assert_eq!(got, want);
        assert_eq!(largest_free_run(&v), 3);
    }

    #[test]
    fn free_runs_crosses_bitmap_words() {
        // a gap spanning the 64-bit word boundary is one run, not two
        let busy: Vec<u32> = (2..2 + 130).filter(|c| !(60..140).contains(c)).collect();
        let v = vol_with(130, &busy);
        assert_eq!(free_runs(&v), vec![FreeRun { start: 60, len: 72 }]);
        assert_eq!(largest_free_run(&v), 72);
        // a full volume has none
        let full: Vec<u32> = (2..2 + 130).collect();
        let v = vol_with(130, &full);
        assert!(free_runs(&v).is_empty());
        assert_eq!(largest_free_run(&v), 0);
    }

    /// `all_outside`, which also has to leave the gaps as they were.
    fn outside(v: &Vol, s: u32, n: u32) -> Option<Vec<(u32, u32)>> {
        let fr = free_runs(v);
        let was: BTreeSet<_> = fr.iter().map(|r| (r.len, r.start)).collect();
        let mut gaps = was.clone();
        let to = all_outside(v, &fr, &mut gaps, s, n);
        assert_eq!(gaps, was);
        to
    }

    #[test]
    fn a_file_that_only_moves_whole_gets_its_room_from_the_others() {
        // The clusters of a sparse NTFS file cannot be moved one piece at a time.
        // No gap has room for its four, but one has once file 2 leaves, and there
        // is another gap for file 2: "free up some space" would be bad advice.
        let mut v = vol_with(16, &[2, 3, 4, 5, 8, 9, 12, 13, 14, 15]);
        v.fs = FS_NTFS;
        let ext = |lstart, pstart| Extent {
            lstart,
            pstart,
            len: 2,
        };
        v.nodes = vec![Node::default(); 3];
        v.nodes[1].flags = NF_MOVABLE | NF_WHOLE;
        v.nodes[1].nclusters = 4;
        v.nodes[1].ext = vec![ext(0, 4), ext(2, 14)];
        v.nodes[2].flags = NF_MOVABLE;
        v.nodes[2].nclusters = 2;
        v.nodes[2].ext = vec![ext(0, 8)];
        for (at, ni) in [(4, 1), (14, 1), (8, 2)] {
            v.owner.fill(at - 2, 2, ni);
        }
        let mut p = Planner::new(3);
        p.relax = true;
        let s = best_window(&mut p, &v, 1).unwrap();
        assert_eq!(s, 6);
        assert!(outside(&v, s, 4).is_some());
        // file 2 stays if it would only be moved for nothing
        let busy = v.busy.clone();
        bit_set(&mut v.busy, 10 - 2);
        assert!(outside(&v, s, 4).is_some());
        bit_set(&mut v.busy, 16 - 2);
        assert!(outside(&v, s, 4).is_none());
        v.busy = busy;
        let mut moves = Vec::new();
        let mut go = |v: &mut Vol, ni, l, n, dst| {
            assert!((dst..dst + n).all(|c| !cl_busy(v, c)));
            moves.push((ni, l, n));
            rehearse_move(v, ni, l, n, dst)
        };
        assert_eq!(place(&mut p, &mut v, 1, s, &mut go), MV_OK);
        assert_eq!(moves, [(2, 0, 2), (1, 0, 4)]);
        assert_eq!(v.nodes[1].ext.len(), 1);
    }

    #[test]
    fn what_a_file_leaves_before_the_window_is_room_for_the_next_one() {
        // The window is 7 to 9. File 1 goes to 12 and leaves 5 and 6 to file 2.
        let mut v = vol_with(16, &[2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 15, 16, 17]);
        v.nodes = vec![Node::default(); 3];
        for (ni, pstart, len) in [(1, 5, 3), (2, 8, 2)] {
            v.nodes[ni].nclusters = len;
            v.nodes[ni].ext = vec![Extent {
                lstart: 0,
                pstart,
                len,
            }];
            v.owner.fill(pstart as usize - 2, len as usize, ni as u32);
        }
        assert_eq!(outside(&v, 7, 3), Some(vec![(1, 12), (2, 5)]));
        bit_set(&mut v.busy, 14 - 2);
        assert_eq!(outside(&v, 7, 3), None);
    }

    #[test]
    fn the_places_planned_for_the_others_are_the_ones_they_go_to() {
        // The records are checked for those places: with any other, a file could
        // turn out not to fit after others were moved.
        let mut x = 1u64;
        let mut rnd = |n: u64| {
            x = x.wrapping_mul(6364136223846793005).wrapping_add(1);
            ((x >> 33) % n) as u32
        };
        let (mut some, mut none) = (0, 0);
        for _ in 0..4000 {
            let mut v = vol_with(60, &[]);
            v.fs = FS_NTFS;
            v.nodes = vec![Node::default(); 2];
            let mut c = 2 + rnd(3);
            // file 1 is in two pieces, after the rest
            while c < 48 {
                let len = 1 + rnd(5);
                let pstart = c;
                v.nodes.push(Node {
                    flags: NF_MOVABLE,
                    nclusters: len,
                    ext: vec![Extent {
                        lstart: 0,
                        pstart,
                        len,
                    }],
                    ..Node::default()
                });
                c += len + rnd(5);
            }
            let half = 1 + rnd(4);
            v.nodes[1] = Node {
                flags: NF_MOVABLE | NF_WHOLE,
                nclusters: 2 * half,
                ext: [(0, 62 - 2 * half - 1), (half, 62 - half)]
                    .map(|(lstart, pstart)| Extent {
                        lstart,
                        pstart,
                        len: half,
                    })
                    .to_vec(),
                ..Node::default()
            };
            for i in 1..v.nodes.len() {
                for e in v.nodes[i].ext.clone() {
                    for c in e.pstart..e.pstart + e.len {
                        assert!(!cl_busy(&v, c));
                        bit_set(&mut v.busy, u64::from(c - 2));
                    }
                    v.owner
                        .fill(e.pstart as usize - 2, e.len as usize, i as u32);
                }
            }
            let (n, s) = (2 * half, 2 + rnd(40));
            if s + n > v.nodes[1].ext[0].pstart {
                continue;
            }
            let plan = outside(&v, s, n);
            let mut p = Planner::new(v.nnodes());
            let mut moves = Vec::new();
            let mut go = |v: &mut Vol, ni, l, n, dst| {
                moves.push((ni, dst));
                rehearse_move(v, ni, l, n, dst)
            };
            let r = place(&mut p, &mut v, 1, s, &mut go);
            if let Some(mut plan) = plan {
                plan.push((1, s));
                assert_eq!((r, moves), (MV_OK, plan));
                some += 1;
            } else {
                assert_eq!(r, MV_NOSPACE);
                none += 1;
            }
        }
        assert!(some > 100 && none > 100, "{some} {none}");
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
        chunk_buf(&mut v);
        assert_eq!(v.iobuf.as_slice().as_ptr() as usize % 4096, 0);
        assert!(v.iobuf.as_slice().len() >= io_chunk(&v));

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
        v.owner = Owners::new(v.ncl as usize, OWNER_NONE);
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
        let fr = free_runs(&v);
        let (nfr, big) = (fr.len(), largest_free_run(&v));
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
            let w = best_window(&mut p, &v, i);
            let s = w.unwrap_or(0);
            let _ = writeln!(
                o,
                "B {i} ok={} s={s} wl={}",
                u8::from(w.is_some()),
                p.whole_limit
            );
            if w.is_some() {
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
            let po = pick_outside(&v, s, f.nclusters, want);
            let (dst, len) = po.unwrap_or((0, 0));
            let _ = writeln!(o, "O {want} {} {dst} {len}", u8::from(po.is_some()));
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
    fn dry_runs_leave_every_file_where_the_c_does() {
        out::install(Run::default());
        check_against_c("dry", dry);
        out::uninstall();
    }

    #[test]
    fn the_live_map_fills_in_where_each_step_wrote() {
        // a file in three pieces, 10-13, 20-23 and 30-33. The first stays and
        // the others go after it in two steps. The rest is occupied
        out::install(Run::default());
        let (mut v, _) = gen(1, FS_FAT32, true);
        v.ncl = 40;
        v.busy = vec![0; 1];
        v.owner = Owners::new(40, OWNER_NONE);
        v.fat = vec![0; v.fat.len().max(42 * 4)];
        let ext = |lstart, pstart| Extent {
            lstart,
            pstart,
            len: 4,
        };
        let file = |flags, ext: Vec<Extent>| Node {
            ntype: N_FILE,
            flags,
            nclusters: 4 * ext.len() as u32,
            ext,
            ..Node::default()
        };
        v.nodes.truncate(1);
        v.nodes
            .push(file(NF_MOVABLE, vec![ext(0, 10), ext(4, 20), ext(8, 30)]));
        v.nodes.push(file(0, vec![ext(0, 2), ext(4, 24)]));
        v.nodes.push(file(0, vec![ext(0, 34), ext(4, 38)]));
        for (ni, n) in v.nodes.iter().enumerate().skip(1) {
            for c in n.ext.iter().flat_map(|e| e.pstart..e.pstart + e.len) {
                bit_set(&mut v.busy, u64::from(c - 2));
                v.owner[(c - 2) as usize] = ni as u32;
            }
        }
        ui_live_begin(&v);
        out::with_run(|r| r.live.every = 0.0);
        assert_eq!(defrag_run(&mut v, &DfOpts::default()), MV_OK);
        let run = out::uninstall().unwrap();
        let f: Vec<String> = run
            .captured
            .iter()
            .filter_map(|o| match o {
                Out::Event(e) if e["event"] == "progress" => {
                    Some(e["cells"].as_str().unwrap().to_string())
                }
                _ => None,
            })
            .collect();
        // each step marks as 1 what it wrote, right there, and nothing changes
        // class where no work is being done when the file is finished
        assert_eq!(
            f[1..],
            [
                "1111000022220000002222111100222211111111",
                "1111000011111111110000111100002211111111",
                "1111000011111111111100111100000011111111",
            ]
        );
    }

    /// A volume of `ncl` clusters with one file, in these pieces.
    fn vol_of(ncl: u32, pieces: &[(u32, u32)]) -> Vol {
        let (mut v, _) = gen(1, FS_FAT32, true);
        v.ncl = ncl;
        v.busy = vec![0; ncl.div_ceil(64) as usize];
        v.owner = Owners::new(ncl as usize, OWNER_NONE);
        v.fat = vec![0; ncl as usize * 4 + 8];
        v.fat_dirty = vec![0; v.fat.len().div_ceil(v.ss as usize)];
        v.nodes.truncate(1);
        let mut f = Node {
            flags: NF_MOVABLE,
            ..Node::default()
        };
        for &(pstart, len) in pieces {
            f.ext.push(Extent {
                lstart: f.nclusters,
                pstart,
                len,
            });
            f.nclusters += len;
            for c in pstart..pstart + len {
                bit_set(&mut v.busy, u64::from(c - 2));
                v.owner[c as usize - 2] = 1;
            }
        }
        f.valid = u64::from(f.nclusters) * u64::from(v.cs);
        v.nodes.push(f);
        v
    }

    /// `move_range`, with a `progress` halfway that calculates again what is
    /// left.
    fn watched_move(v: &mut Vol, ni: u32, lidx: u32, n: u32, dst: u32) -> i32 {
        (dst..dst + n).for_each(|c| vol_alloc(v, c));
        ui_step(v, ni, lidx, n, dst);
        out::with_run(|r| r.live.again = 0.0);
        ui_cells(v, EV_WRITE, dst, 1);
        (dst..dst + n).for_each(|c| vol_release(v, c));
        move_range(v, ni, lidx, n, dst)
    }

    /// Puts file `ni` in one piece at `start`, with a stop requested after it,
    /// and checks what each step reported as left. Returns the steps.
    fn check_told(v: &mut Vol, ni: u32, start: u32, what: &str) -> u64 {
        v.stats = Some(DfStats::default());
        out::install(Run::default());
        ui_live_begin(v);
        out::with_run(|r| {
            r.live.every = 0.0;
            r.stop_after_file.store(true, Ordering::SeqCst);
        });
        ui_target(Some(Target { ni, start }));
        let mut p = Planner {
            relax: true,
            ..Planner::default()
        };
        let rc = place(&mut p, v, ni, start, &mut watched_move);
        let run = out::uninstall().unwrap_or_default();
        assert!(rc == MV_OK || rc == MV_NOSPACE, "{what}");
        let st = v.stats.unwrap_or_default();
        for e in run.events() {
            let of = |k: &str| e[k].as_u64().unwrap_or_default();
            if e["stop_steps"].is_u64() {
                let bytes = of("bytes_copied") + of("stop_bytes");
                assert_eq!(bytes, st.bytes_copied, "{what}");
                assert_eq!(
                    of("steps") + of("stop_steps"),
                    u64::from(st.moves),
                    "{what}"
                );
            }
        }
        st.moves.into()
    }

    // The time left to stop comes from these values. With a file in pieces, an
    // estimate said 15 s when it took 24, and with the drive almost full, 115
    // when it took 14.
    #[test]
    fn what_is_left_of_the_file_is_what_it_takes() {
        // out of the way and back, in a gap as big as the piece or smaller
        for gap in [100, 60, 40] {
            let mut v = vol_of(151 + gap, &[(2, 100), (103, 50)]);
            check_told(&mut v, 1, 2, &format!("gap of {gap}"));
        }
        let mut steps = 0;
        for seed in 0..500 {
            let (mut v, _) = gen(seed, FS_FAT32, true);
            let cs = u64::from(v.cs);
            v.nodes
                .iter_mut()
                .for_each(|f| f.valid = u64::from(f.nclusters) * cs);
            for ni in 1..v.nnodes() {
                let f = &v.nodes[ni as usize];
                if f.ext.len() <= 1 || f.flags & NF_MOVABLE == 0 {
                    continue;
                }
                let mut p = Planner {
                    seen: vec![0; v.nodes.len() + 1],
                    relax: true,
                    ..Planner::default()
                };
                if let Some(start) = best_window(&mut p, &v, ni) {
                    steps += check_told(&mut v, ni, start, &format!("seed {seed}, file {ni}"));
                }
            }
        }
        assert!(steps > 1000, "{steps}");
    }

    // With thousands of steps, calculating all of them at once would stop the
    // copy for minutes.
    #[test]
    fn what_is_left_of_a_file_in_very_many_pieces_is_worked_out_bit_by_bit() {
        let pieces: Vec<_> = (0..300).map(|i| (4 + 102 * i, 100)).collect();
        let mut v = vol_of(300 * 102 + 2, &pieces);
        v.stats = Some(DfStats::default());
        let target = Target { ni: 1, start: 2 };
        let (ends, whole) = rehearse(&v, Some(target), &Step::default());
        assert!(!whole);
        let (_, steps) = ends.unwrap_or_default();
        let mut p = Planner::default();
        assert_eq!(place(&mut p, &mut v, 1, 2, &mut move_range), MV_OK);
        let real = f64::from(v.stats.unwrap_or_default().moves);
        assert!(real > 2.0 * f64::from(REHEARSED), "{real}");
        assert!((steps as f64 / real - 1.0).abs() < 0.4, "{steps} of {real}");
    }

    #[test]
    fn marking_contiguous_files_says_how_many_are_left() {
        // on a slow drive it takes longer than the moves, which may be none
        out::install(Run::default());
        let (mut v, _) = gen(3, FS_EXFAT, true);
        v.keep_chains = false;
        ui_live_begin(&v);
        out::with_run(|r| r.live.every = 0.0);
        assert_eq!(defrag_run(&mut v, &DfOpts::default()), MV_OK);
        let set = u64::from(v.stats.unwrap().flags_set);
        let run = out::uninstall().unwrap();
        let said: Vec<(u64, u64)> = run
            .captured
            .iter()
            .filter_map(|o| match o {
                Out::Event(e) if e["phase"] == "mark_contiguous" => {
                    Some((e["item"].as_u64().unwrap(), e["items"].as_u64().unwrap()))
                }
                _ => None,
            })
            .collect();
        assert!(set > 1, "a volume with files to mark");
        assert_eq!(said, (1..=set).map(|i| (i, set)).collect::<Vec<_>>());
    }
}
