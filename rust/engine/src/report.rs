//! report.c, the `--json` events only: info, fragmentation, file,
//! map, progress. Text output and the terminal map are not ported (ADR-003).

use std::sync::atomic::Ordering;

use crate::defrag::{free_runs, node_needs_flag, pick_outside, self_shift};
use crate::disk::{disk_media, media_name};
use crate::out::{self, cut, Event};
use crate::util::{now_seconds, sort_keys, SortKey};
use crate::vol::{
    cl_busy, node_find_extent, node_path, vol_free_count, Node, Vol, NF_MOVABLE, N_DIR, N_ROOT,
    N_SYS, OWNER_NONE,
};

/// What `ui_cells` marks on the live map (not `--json` events).
pub const EV_READ: i32 = 1;
pub const EV_WRITE: i32 = 2;
pub const EV_DONE: i32 = 3;

/// At most this many `file` events per list (the counts say how many more).
pub const JSON_MAX_FILES: u32 = 500;

/// report.c's live state `L`, json part; it lives in `out::Run::live`
/// (ADR-006).
#[derive(Debug, Default)]
pub struct Live {
    pub active: bool,
    pub finished: bool,
    pub per: u32,
    pub ncells: u32,
    /// cells read or written since the last `progress`: C_READ, C_WRITE or 0
    pub hl: Vec<u8>,
    pub target: Option<Target>,
    pub step: Step,
    /// seconds between `progress` events (INTERVAL; 0 in tests: all)
    pub every: f64,
    pub last: f64,
    pub t0: f64,
    pub phase: &'static str,
    pub path: String,
    pub item: u32,
    pub items: u32,
    /// a copy: bytes written and bytes of the file (`progress` has these
    /// instead of the fields of defrag)
    pub copy: Option<(u64, u64)>,
    /// bytes read back and found equal to what was written
    pub verified: u64,
}

/// The file being put in one piece, and the cluster it will start at.
#[derive(Debug, Clone, Copy)]
pub struct Target {
    pub ni: u32,
    pub start: u32,
}

/// The step under way: where it copies to, clusters [start, end), with no
/// owner until it is done (a copy takes them only once all is written).
#[derive(Debug, Clone, Copy, Default)]
pub struct Step {
    /// the file it moves, from this cluster of it on
    pub ni: u32,
    pub lidx: u32,
    pub start: u32,
    pub end: u32,
    /// written so far: [start, written)
    pub written: u32,
    /// the class of what is written
    pub class: u8,
}

// ------------------------------------------------------------------
// Reports
// ------------------------------------------------------------------

/// `report_volume`: the `info` event.
pub fn report_volume(v: &Vol) {
    let nfree = vol_free_count(v);
    let runs = free_runs(v);
    let nruns = runs.len() as u32;
    let big = runs.iter().map(|r| r.len).max().unwrap_or(0);
    let total = u64::from(v.ncl) * u64::from(v.cs);
    let freeb = u64::from(nfree) * u64::from(v.cs);
    let media = disk_media(&v.d);
    Event::new("info")
        .str("device", &v.d.spec)
        .str("fs", v.fsname)
        .str("label", &v.label)
        .u64("cluster_size", u64::from(v.cs))
        .u64("clusters", u64::from(v.ncl))
        .u64("total_bytes", total)
        .u64("free_bytes", freeb)
        .u64("files", u64::from(v.nfiles))
        .u64("folders", u64::from(v.ndirs))
        .u64("free_pieces", if nfree != 0 { u64::from(nruns) } else { 0 })
        .u64("largest_free", u64::from(big) * u64::from(v.cs))
        .u64("lost_clusters", u64::from(v.nlost))
        .u64("bad_clusters", u64::from(v.nbad))
        .str("media", media_name(media))
        .emit();
}

/// `json_file`: the `file` event for node `ni`.
pub fn json_file(v: &Vol, ni: u32) {
    let n = &v.nodes[ni as usize];
    let p = node_path(v, ni);
    Event::new("file")
        .str("path", &p)
        .bool("folder", n.ntype == N_DIR)
        .u64("size", n.size)
        .u64("pieces", n.ext.len() as u64)
        .bool("movable", (n.flags & NF_MOVABLE) != 0)
        .bool("unflagged", node_needs_flag(v, n))
        .emit();
}

/// `report_fragmentation`: the `fragmentation` event and up to
/// JSON_MAX_FILES `file` events, most pieces first, then largest.
pub fn report_fragmentation(v: &Vol) {
    let mut fr: Vec<u32> = Vec::new();
    let (mut ffiles, mut fdirs, mut flag, mut fixed_frag) = (0u32, 0u32, 0u32, 0u32);
    let (mut fbytes, mut fext) = (0u64, 0u64);
    for (i, n) in v.nodes.iter().enumerate() {
        if n.ext.len() > 1 {
            if n.flags & NF_MOVABLE == 0 {
                fixed_frag += 1;
                continue;
            }
            fr.push(i as u32);
            if n.ntype == N_DIR {
                fdirs += 1;
            } else {
                ffiles += 1;
            }
            fbytes += n.size;
            fext += n.ext.len() as u64;
        } else if node_needs_flag(v, n) {
            flag += 1;
        }
    }
    let listed = (fr.len() as u32).min(JSON_MAX_FILES);
    Event::new("fragmentation")
        .u64("files", u64::from(ffiles))
        .u64("folders", u64::from(fdirs))
        .u64("bytes", fbytes)
        .u64("pieces", fext)
        .u64("unflagged", u64::from(flag))
        .u64("left_in_place", u64::from(fixed_frag))
        .u64("listed", u64::from(listed))
        .emit();
    // most pieces first, then largest
    let mut keys: Vec<SortKey> = fr
        .iter()
        .map(|&i| {
            let n = &v.nodes[i as usize];
            SortKey {
                k1: n.ext.len() as u64,
                k2: n.size,
                idx: i,
            }
        })
        .collect();
    sort_keys(&mut keys);
    for k in &keys[..listed as usize] {
        json_file(v, k.idx);
    }
}

// ------------------------------------------------------------------
// Cluster map
// ------------------------------------------------------------------

/// Cell classes, as the digits of `cells`.
const C_FREE: u8 = 0;
const C_USED: u8 = 1;
const C_FRAG: u8 = 2;
const C_SYS: u8 = 3;
const C_READ: u8 = 4;
const C_WRITE: u8 = 5;

/// If cluster c of node ni is already where the work under way wants it:
/// the end of its piece, which is too.
fn in_place(v: &Vol, live: Option<&Live>, ni: u32, c: u32) -> Option<u32> {
    let t = live?.target.filter(|t| t.ni == ni && c >= t.start)?;
    let n = &v.nodes[ni as usize];
    let e = n.ext.get(node_find_extent(n, c - t.start) as usize)?;
    (e.pstart == t.start + e.lstart).then(|| e.pstart + e.len)
}

/// `classify`: the class of clusters [c0, c1): fragmented and movable wins,
/// then in use, then system, then free. On the live map what is in its final
/// place is in use, though its file still has pieces elsewhere, and the
/// room a step has taken is free until it is written.
fn classify(v: &Vol, live: Option<&Live>, c0: u32, c1: u32) -> u8 {
    let (mut used, mut sys) = (false, false);
    let step = live.map(|l| l.step);
    let mut next = c0;
    while next < c1 {
        let c = next;
        next += 1;
        if !cl_busy(v, c) {
            used |= step.is_some_and(|s| (s.start..s.written).contains(&c));
            continue;
        }
        let o = v.owner[(c - 2) as usize];
        if o == OWNER_NONE {
            match step {
                Some(s) if (s.start..s.written).contains(&c) => {
                    if s.class == C_FRAG {
                        return C_FRAG;
                    }
                    used = true;
                }
                Some(s) if (s.start..s.end).contains(&c) => {}
                _ => sys = true,
            }
            continue;
        }
        let n = &v.nodes[o as usize];
        if n.ntype == N_SYS || n.ntype == N_ROOT {
            sys = true;
            continue;
        }
        // whole pieces at once: a file can have millions of clusters, and the
        // live map is drawn between copies
        if n.ext.len() > 1 && (n.flags & NF_MOVABLE) != 0 {
            let Some(end) = in_place(v, live, o, c) else {
                return C_FRAG;
            };
            next = end;
        } else if let [e] = n.ext[..] {
            next = next.max(e.pstart + e.len);
        }
        used = true;
    }
    if used {
        C_USED
    } else if sys {
        C_SYS
    } else {
        C_FREE
    }
}

/// About this many cells in a `map` (the last may hold fewer clusters).
const JSON_CELLS: u64 = 2048;

/// `json_geometry`: clusters per cell and the number of cells.
fn json_geometry(v: &Vol) -> (u32, u32) {
    let mut per = u64::from(v.ncl).div_ceil(JSON_CELLS);
    if per == 0 {
        per = 1;
    }
    let ncells = u64::from(v.ncl).div_ceil(per);
    (per as u32, ncells as u32)
}

/// `json_cells`: the `cells` string, one digit per cell; on the live map a
/// non-zero `hl` entry overrides its cell.
fn json_cells(v: &Vol, per: u32, ncells: u32, live: Option<&Live>) -> String {
    let mut c = String::with_capacity(ncells as usize);
    for i in 0..ncells {
        let c0 = 2 + u64::from(i) * u64::from(per);
        let c1 = (c0 + u64::from(per)).min(u64::from(v.ncl) + 2);
        let h = live.map_or(0, |l| l.hl[i as usize]);
        let cls = if h != 0 {
            h
        } else {
            classify(v, live, c0 as u32, c1 as u32)
        };
        c.push(char::from(b'0' + cls));
    }
    c
}

/// `json_map`: the `map` event (C's map_print with --json).
pub fn json_map(v: &Vol) {
    let (per, ncells) = json_geometry(v);
    Event::new("map")
        .u64("per", u64::from(per))
        .u64("cluster_size", u64::from(v.cs))
        .u64("clusters", u64::from(v.ncl))
        .str("cells", &json_cells(v, per, ncells, None))
        .emit();
}

/// `json_gaps`: the `gaps` event: every free run as start, length, start,
/// length… in clusters and disk order.
pub fn json_gaps(v: &Vol) {
    let runs = free_runs(v).iter().flat_map(|r| [r.start, r.len]).collect();
    Event::new("gaps").nums("runs", runs).emit();
}

// ------------------------------------------------------------------
// Live map: `progress` events
// ------------------------------------------------------------------

/// `mark`: cells of clusters start..start+len-1 get class `what`; written
/// wins over read (each piece is read back once written).
fn mark(l: &mut Live, start: u32, len: u32, what: u8) {
    if len == 0 {
        return;
    }
    let a = start.wrapping_sub(2) / l.per;
    let b = start.wrapping_sub(2).wrapping_add(len).wrapping_sub(1) / l.per;
    let mut i = a;
    while i <= b && i < l.ncells {
        let h = &mut l.hl[i as usize];
        *h = what.max(*h);
        i += 1;
    }
}

/// How many of the `n` clusters of a file from `l` on hold data: the rest of an
/// exFAT file with room set aside is not copied (`copy_data`).
fn with_data(v: &Vol, f: &Node, l: u32, n: u32) -> u32 {
    let data = f.valid.div_ceil(u64::from(v.cs));
    data.saturating_sub(u64::from(l)).min(u64::from(n)) as u32
}

/// What is left until the file under way is in its place: clusters to write and
/// steps. An estimate of what `place` will do, piece by piece.
fn left_of_file(l: &Live, v: &Vol) -> (u64, u32) {
    let s = &l.step;
    let under_way = s.end > s.start;
    let moving = match v.nodes.get(s.ni as usize) {
        Some(f) => with_data(v, f, s.lidx, s.end - s.start),
        None => 0,
    };
    let mut left = u64::from((s.start + moving).saturating_sub(s.written));
    let mut steps = u32::from(under_way);
    let Some(t) = l.target else {
        return (left, steps);
    };
    let f = &v.nodes[t.ni as usize];
    // what the step takes is counted already, wherever it goes
    let mut taken = 0;
    if under_way && s.ni == t.ni {
        taken += u64::from(moving);
    }
    let mut from = 0..0; // where the step takes them
    let g = v.nodes.get(s.ni as usize);
    if let Some(e) = g.and_then(|g| g.ext.iter().rev().find(|e| e.lstart <= s.lidx)) {
        let at = e.pstart + (s.lidx - e.lstart);
        from = at..at + (s.end - s.start);
    }
    let mut after = 0;
    let mut room = None;
    let (mut run, mut whole) = (None, OWNER_NONE);
    let (mut gap, mut own) = (0, 0); // clusters of the last gap, and of its own since
    for e in &f.ext {
        let at = t.start + e.lstart;
        if e.pstart == at {
            run = None;
            continue;
        }
        let data = u64::from(with_data(v, f, e.lstart, e.len));
        after += data;
        // over itself: out and back if that takes fewer steps and there is room
        let shift = self_shift(e, at);
        let mut hops = false;
        if shift != 0 && e.len.div_ceil(shift) > 4 {
            let free = || pick_outside(v, t.start, f.nclusters, f.nclusters);
            let out = *room.get_or_insert_with(|| free().map_or(0, |r| r.1));
            hops = out > shift;
            if hops {
                after += data;
                steps += 2 * e.len.div_ceil(out);
            }
        }
        for c in at..at + e.len {
            if under_way && s.ni == t.ni && (s.start..s.end).contains(&c) {
                run = None;
                continue;
            }
            let o = v.owner[(c - 2) as usize];
            let new = run.replace(o) != Some(o);
            if new && o != t.ni {
                gap = 0;
            }
            if o == t.ni {
                // it goes as fast as the last gap lets it, one after another
                own = if new { 0 } else { own };
                let piece = [shift, gap].into_iter().filter(|&n| n > 0).min();
                steps += u32::from(!hops && own % piece.unwrap_or(u32::MAX) == 0);
                own += 1;
                continue;
            }
            gap += 1;
            steps += u32::from(new && !hops);
            if o == OWNER_NONE || from.contains(&c) {
                continue;
            }
            // what other files have there goes first: whole if in one piece
            let g = &v.nodes[o as usize];
            if g.ext.len() > 1 {
                after += 1;
                steps += u32::from(new);
            } else if whole != o {
                whole = o;
                after += u64::from(with_data(v, g, 0, g.nclusters));
                steps += 1;
            }
        }
    }
    left += after.saturating_sub(taken);
    (left, steps)
}

/// `draw_json`: the `progress` event at time `t`. `last`: asked to stop after
/// the file under way.
fn draw_json(l: &Live, v: &Vol, t: f64, stop: bool, last: bool) -> Event {
    let cells = json_cells(v, l.per, l.ncells, Some(l));
    if let Some((done, total)) = l.copy {
        return bytes_progress(l.phase, done, total, t - l.t0, stop)
            // it is read back in whole clusters
            .u64("bytes_verified", l.verified.min(total))
            .str("cells", &cells);
    }
    // without stats, their fields read 0
    let st = v.stats.unwrap_or_default();
    let ev = Event::new("progress")
        .str("phase", if l.finished { "done" } else { l.phase })
        .str("path", if l.finished { "" } else { &l.path })
        .u64("item", if l.finished { 0 } else { u64::from(l.item) })
        .u64("items", if l.finished { 0 } else { u64::from(l.items) })
        .u64("bytes_copied", st.bytes_copied)
        .u64("bytes_verified", l.verified)
        .u64("files_done", u64::from(st.files_fixed))
        .u64("files_packed", u64::from(st.files_packed))
        .u64("steps", u64::from(st.moves))
        .num("elapsed", t - l.t0)
        .bool("stopping", stop && !l.finished)
        .str("cells", &cells);
    if !last || stop || l.finished {
        return ev;
    }
    let (left, steps) = left_of_file(l, v);
    ev.u64("stop_bytes", left * u64::from(v.cs))
        .u64("stop_steps", u64::from(steps))
}

/// The fields of the `progress` event of `copy` and `format`: `done` bytes of
/// `total`.
pub fn bytes_progress(phase: &str, done: u64, total: u64, elapsed: f64, stopping: bool) -> Event {
    Event::new("progress")
        .str("phase", phase)
        .u64("bytes_copied", done)
        .u64("bytes_total", total)
        .num("elapsed", elapsed)
        .bool("stopping", stopping)
}

/// At most one `progress` event per this many seconds, unless forced.
const INTERVAL: f64 = 0.25;

/// INTERVAL, or 0 (all of them) with a test hook (ADR-008): tests/run_tests.py
/// checks the map event by event.
fn interval() -> f64 {
    if std::env::var_os("XFDEFRAG_ALL_PROGRESS").is_some() {
        0.0
    } else {
        INTERVAL
    }
}

/// `draw`: a `progress` event, unless one went out less than INTERVAL ago
/// (`force`: always). Each shows what was read and written since the one
/// before, so nothing stays marked once the work is elsewhere.
fn draw(v: &Vol, force: bool) {
    let t = now_seconds();
    let ev = out::with_run(|r| {
        let stop = r.stop.load(Ordering::SeqCst);
        let last = r.stop_after_file.load(Ordering::SeqCst);
        let l = &mut r.live;
        if !force && t - l.last < l.every {
            return None;
        }
        let ev = draw_json(l, v, t, stop, last);
        l.hl.fill(0);
        // on a huge drive drawing takes a while, and nothing is copied meanwhile:
        // at most a tenth of the time
        l.last = now_seconds();
        if l.every > 0.0 {
            l.every = INTERVAL.max(9.0 * (l.last - t));
        }
        Some(ev)
    });
    if let Some(ev) = ev {
        ev.emit();
    }
}

/// `ui_live_begin`: `map` once, then `progress` events with the same cells.
pub fn ui_live_begin(v: &Vol) {
    let (per, ncells) = json_geometry(v);
    out::with_run(|r| {
        r.live = Live {
            phase: "start",
            per,
            ncells,
            hl: vec![0; ncells as usize],
            every: interval(),
            t0: now_seconds(),
            active: true,
            ..Live::default()
        };
    });
    json_map(v);
    draw(v, true);
}

/// The live map of a copy of `size` bytes to clusters [first, first+ncl):
/// `progress` events of phase "copy", then "verify" while it is read back.
pub fn ui_copy_begin(v: &Vol, first: u32, ncl: u32, size: u64) {
    let (per, ncells) = json_geometry(v);
    out::with_run(|r| {
        r.live = Live {
            phase: "copy",
            per,
            ncells,
            hl: vec![0; ncells as usize],
            step: Step {
                ni: OWNER_NONE,
                lidx: 0,
                start: first,
                end: first.wrapping_add(ncl),
                written: first,
                class: C_USED,
            },
            every: interval(),
            t0: now_seconds(),
            active: true,
            copy: Some((0, size)),
            ..Live::default()
        };
    });
    draw(v, true);
}

/// `done` bytes of the copy are written, the last ones in the `n` clusters
/// from `cl` on.
pub fn ui_copy_wrote(v: &Vol, cl: u32, n: u32, done: u64) {
    let all = out::with_run(|r| {
        r.live.copy.as_mut().is_some_and(|c| {
            c.0 = done;
            c.0 == c.1
        })
    });
    ui_cells(v, EV_WRITE, cl, n);
    if all {
        // the flush comes first, and it may take a while
        out::with_run(|r| r.live.phase = "verify");
        draw(v, true);
    }
}

/// `n` more bytes were read back and are what was written: the next event
/// says so, and at once when they are the last of a copy, after which there
/// are no more.
pub fn ui_verified(v: &Vol, n: u64) {
    let all = out::with_run(|r| {
        let l = &mut r.live;
        l.verified += n;
        l.copy
            .is_some_and(|(_, size)| l.verified >= size && l.verified - n < size)
    });
    if all {
        draw(v, true);
    }
}

/// The copy is over, however it went: no event.
pub fn ui_copy_end() {
    out::with_run(|r| r.live = Live::default());
}

/// `ui_live_end`: the last `progress` (phase "done").
pub fn ui_live_end(v: &Vol) {
    let active = out::with_run(|run| {
        let l = &mut run.live;
        if !l.active {
            return false;
        }
        l.hl.fill(0);
        l.target = None;
        l.step = Step::default();
        l.finished = true;
        true
    });
    if !active {
        return;
    }
    draw(v, true);
    out::with_run(|run| {
        run.live.hl = Vec::new();
        run.live.active = false;
    });
}

/// `ui_cells`: mark clusters on the live map (EV_*); nothing when no map is
/// live.
pub fn ui_cells(v: &Vol, ev: i32, start: u32, len: u32) {
    let active = out::with_run(|r| {
        let l = &mut r.live;
        if !l.active {
            return false;
        }
        if ev == EV_READ {
            mark(l, start, len, C_READ);
        } else if ev == EV_WRITE {
            mark(l, start, len, C_WRITE);
            l.step.written = start.wrapping_add(len);
        } else if ev == EV_DONE {
            l.step = Step::default();
        }
        true
    });
    if active {
        draw(v, false);
    }
}

/// File `ni` is being put in one piece from cluster `start` on (None: that
/// ended, whether it could be done or not).
pub fn ui_target(target: Option<Target>) {
    out::with_run(|r| r.live.target = target);
}

/// A step begins: logical clusters [lidx, lidx+n) of node `ni` go to
/// dst.. (EV_DONE ends it).
pub fn ui_step(v: &Vol, ni: u32, lidx: u32, n: u32, dst: u32) {
    let whole = n == v.nodes[ni as usize].nclusters;
    out::with_run(|r| {
        let l = &mut r.live;
        let placed = l
            .target
            .is_some_and(|t| t.ni == ni && t.start.wrapping_add(lidx) == dst);
        l.step = Step {
            ni,
            lidx,
            start: dst,
            end: dst.wrapping_add(n),
            written: dst,
            class: if whole || placed { C_USED } else { C_FRAG },
        };
    });
}

/// `ui_redraw`: a `progress` event when one is due (C's ui_status, whose
/// status text no event carries).
pub fn ui_redraw(v: &Vol) {
    if out::with_run(|r| r.live.active) {
        draw(v, false);
    }
}

/// `ui_phase`: what is being done now (`progress`'s phase, path, item, items).
pub fn ui_phase(phase: &'static str, path: Option<&str>, item: u32, items: u32) {
    out::with_run(|r| {
        let l = &mut r.live;
        l.phase = phase;
        l.path = cut(path.unwrap_or("").as_bytes(), 1024);
        l.item = item;
        l.items = items;
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::defrag::DfStats;
    use crate::disk::Disk;
    use crate::out::Run;
    use crate::util::bit_set;
    use crate::vol::{Extent, N_FILE};
    use serde_json::{json, Value};

    fn node(ntype: u8, flags: u8, ext: &[(u32, u32)]) -> Node {
        let mut l = 0;
        Node {
            ntype,
            flags,
            ext: ext
                .iter()
                .map(|&(p, n)| {
                    let e = Extent {
                        lstart: l,
                        pstart: p,
                        len: n,
                    };
                    l += n;
                    e
                })
                .collect(),
            ..Node::default()
        }
    }

    /// 10 clusters (2..11): root at 2, a fragmented movable file at 3 and
    /// 6, a contiguous file at 4-5, a fragmented folder that stays (FAT) at
    /// 8 and 10, a lost cluster at 9; 7 and 11 free.
    fn small_vol() -> Vol {
        let mut v = Vol::new(Disk::default());
        v.ncl = 10;
        v.cs = 512;
        v.busy = vec![0; 1];
        v.owner = vec![OWNER_NONE; 10];
        v.nodes = vec![
            node(N_ROOT, 0, &[(2, 1)]),
            node(N_FILE, NF_MOVABLE, &[(3, 1), (6, 1)]),
            node(N_FILE, NF_MOVABLE, &[(4, 2)]),
            node(N_DIR, 0, &[(8, 1), (10, 1)]),
        ];
        for (ni, n) in v.nodes.clone().iter().enumerate() {
            for e in &n.ext {
                for c in e.pstart..e.pstart + e.len {
                    bit_set(&mut v.busy, u64::from(c - 2));
                    v.owner[(c - 2) as usize] = ni as u32;
                }
            }
        }
        bit_set(&mut v.busy, 9 - 2); // lost: busy, no owner
        v
    }

    #[test]
    fn cells_rank_fragmented_over_used_over_system_over_free() {
        let v = small_vol();
        // one cluster per cell: what each cluster is
        assert_eq!(json_cells(&v, 1, 10, None), "3211201310");
        // two per cell: the more important class of each pair wins
        // (2+3: sys+frag, 4+5: used, 6+7: frag+free, 8+9: used+sys, 10+11)
        assert_eq!(json_cells(&v, 2, 5, None), "21211");
        // the last cell may hold fewer clusters: [11, 12) only
        assert_eq!(json_cells(&v, 3, 4, None), "2210");
        // a highlight overrides its cell, 0 leaves it to the map
        let l = Live {
            hl: vec![0, 5, 0, 4, 0],
            ..Live::default()
        };
        assert_eq!(json_cells(&v, 2, 5, Some(&l)), "25241");
    }

    #[test]
    fn geometry_gives_about_2048_cells() {
        let mut v = Vol::new(Disk::default());
        for (ncl, per, ncells) in [
            (0, 1, 0),
            (10, 1, 10),
            (2048, 1, 2048),
            (2049, 2, 1025),
            (4039, 2, 2020),
            (u32::MAX, 2_097_152, 2048),
        ] {
            v.ncl = ncl;
            assert_eq!(json_geometry(&v), (per, ncells), "ncl {ncl}");
        }
    }

    #[test]
    fn map_event_has_the_contract_fields_in_order() {
        out::install(Run::default());
        json_map(&small_vol());
        let r = out::uninstall().unwrap_or_default();
        assert_eq!(
            r.events(),
            vec![
                json!({"v":1,"event":"map","per":1,"cluster_size":512,"clusters":10,
                        "cells":"3211201310"})
            ]
        );
        let keys: Vec<String> = r.events()[0]
            .as_object()
            .map(|m| m.keys().cloned().collect())
            .unwrap_or_default();
        assert_eq!(
            keys,
            ["v", "event", "per", "cluster_size", "clusters", "cells"]
        );
    }

    #[test]
    fn gaps_event_lists_every_free_run_in_disk_order() {
        // the app chooses where a copy goes from these: 7 and 11 are free
        out::install(Run::default());
        json_gaps(&small_vol());
        let r = out::uninstall().unwrap_or_default();
        assert_eq!(
            r.events(),
            vec![json!({"v":1,"event":"gaps","runs":[7, 1, 11, 1]})]
        );
    }

    fn progress(e: &Value) -> (String, String, u64, u64, bool, String) {
        (
            e["phase"].as_str().unwrap_or("?").to_string(),
            e["path"].as_str().unwrap_or("?").to_string(),
            e["item"].as_u64().unwrap_or(99),
            e["items"].as_u64().unwrap_or(99),
            e["stopping"].as_bool().unwrap_or(true),
            e["cells"].as_str().unwrap_or("?").to_string(),
        )
    }

    #[test]
    fn live_map_is_a_map_then_progress_paced_by_time() {
        out::install(Run::default());
        let mut v = small_vol();
        v.stats = Some(DfStats::default());
        ui_live_begin(&v);
        ui_phase("defragment", Some("/a"), 1, 3);
        // within 0.25 s of the last event: marked, not sent
        ui_cells(&v, EV_READ, 3, 1);
        ui_cells(&v, EV_WRITE, 7, 1);
        ui_redraw(&v);
        std::thread::sleep(std::time::Duration::from_millis(300));
        v.stats = Some(DfStats {
            bytes_copied: 512,
            moves: 1,
            files_fixed: 1,
            ..DfStats::default()
        });
        ui_cells(&v, EV_WRITE, 8, 1); // due now
        ui_cells(&v, EV_DONE, 7, 2); // not due
        ui_live_end(&v);
        ui_cells(&v, EV_WRITE, 3, 1); // nothing once the map is off
        let r = out::uninstall().unwrap_or_default();
        let ev = r.events();
        let names: Vec<&str> = ev
            .iter()
            .map(|e| e["event"].as_str().unwrap_or(""))
            .collect();
        assert_eq!(names, ["map", "progress", "progress", "progress"]);
        assert_eq!(
            progress(&ev[1]),
            ("start".into(), "".into(), 0, 0, false, "3211201310".into())
        );
        assert_eq!(
            progress(&ev[2]),
            (
                "defragment".into(),
                "/a".into(),
                1,
                3,
                false,
                "3411255310".into()
            )
        );
        assert_eq!(ev[2]["bytes_copied"], 512);
        assert_eq!(ev[2]["files_done"], 1);
        assert_eq!(ev[2]["steps"], 1);
        // the last one says "done", with nothing in progress
        assert_eq!(
            progress(&ev[3]),
            ("done".into(), "".into(), 0, 0, false, "3211201310".into())
        );
        let keys: Vec<String> = ev[3]
            .as_object()
            .map(|m| m.keys().cloned().collect())
            .unwrap_or_default();
        assert_eq!(
            keys,
            [
                "v",
                "event",
                "phase",
                "path",
                "item",
                "items",
                "bytes_copied",
                "bytes_verified",
                "files_done",
                "files_packed",
                "steps",
                "elapsed",
                "stopping",
                "cells"
            ]
        );
    }

    /// The cells of each `progress` sent.
    fn frames(r: &Run) -> Vec<String> {
        r.events()
            .iter()
            .filter(|e| e["event"] == "progress")
            .map(|e| progress(e).5)
            .collect()
    }

    #[test]
    fn what_was_written_turns_into_what_it_is_when_the_work_moves_on() {
        // the user follows the square being written: behind it must stay
        // what is there now, not a trail of squares still "writing"
        let mut v = small_vol();
        v.nodes[1].nclusters = 2;
        bit_set(&mut v.busy, 7 - 2); // taken by the step, no owner yet
        for (start, done) in [(6, "1"), (20, "2")] {
            out::install(Run::default());
            ui_live_begin(&v);
            out::with_run(|r| r.live.every = 0.0);
            ui_target(Some(Target { ni: 1, start }));
            ui_step(&v, 1, 1, 1, 7); // the second cluster of file 1, at 6 now
            ui_cells(&v, EV_READ, 6, 1);
            ui_cells(&v, EV_WRITE, 7, 1);
            ui_cells(&v, EV_READ, 3, 1);
            let f = frames(&out::uninstall().unwrap_or_default());
            // cluster 7 is free until it is written, then in use if that is
            // its place, or one more piece if it is only out of the way
            let seven: Vec<&str> = f[1..].iter().map(|c| &c[5..6]).collect();
            assert_eq!(seven, ["0", "5", done]);
            // and what was read before is no longer marked
            assert_eq!(&f[3][1..5], "4112");
        }
    }

    #[test]
    fn what_a_copy_wrote_stays_on_the_map_piece_after_piece() {
        // its clusters are free on the volume until the copy is over: a map
        // that only looked there would empty behind the square being written
        out::install(Run::default());
        let mut v = small_vol();
        v.busy = vec![0; 1];
        ui_copy_begin(&v, 5, 3, 1200);
        out::with_run(|r| r.live.every = 0.0);
        for (cl, done) in [(5, 512), (6, 1024), (7, 1200)] {
            ui_copy_wrote(&v, cl, 1, done);
        }
        ui_cells(&v, EV_READ, 5, 1);
        let run = out::uninstall().unwrap_or_default();
        let f: Vec<_> = frames(&run).iter().map(|c| c[3..6].to_string()).collect();
        assert_eq!(f, ["000", "500", "150", "115", "111", "411"]);
    }

    #[test]
    fn a_square_written_and_checked_in_one_event_shows_as_written() {
        // small files: written and read back in less than one event; if the
        // check won, the square being written would never be seen
        out::install(Run::default());
        let v = small_vol();
        ui_live_begin(&v);
        ui_cells(&v, EV_WRITE, 7, 1);
        ui_cells(&v, EV_READ, 7, 1);
        out::with_run(|r| r.live.every = 0.0);
        ui_redraw(&v);
        let f = frames(&out::uninstall().unwrap_or_default());
        assert_eq!(&f[1][5..6], "5");
    }

    #[test]
    fn what_was_read_back_of_a_copy_is_said_and_never_more_than_the_file() {
        // the app tells from it how long the check will still take, which on
        // a large file is minutes
        out::install(Run::default());
        let v = small_vol();
        ui_copy_begin(&v, 7, 2, 700); // two clusters of 512, the last one not full
        out::with_run(|r| r.live.every = 0.0);
        ui_copy_wrote(&v, 7, 2, 700);
        ui_verified(&v, 512);
        ui_cells(&v, EV_READ, 8, 1);
        ui_verified(&v, 512);
        ui_redraw(&v);
        let r = out::uninstall().unwrap_or_default();
        let said: Vec<u64> = r
            .events()
            .iter()
            .filter_map(|e| e["bytes_verified"].as_u64())
            .collect();
        assert_eq!(said, [0, 0, 0, 512, 700, 700]);
    }

    #[test]
    fn stopping_shows_until_the_last_progress() {
        out::install(Run::default());
        let v = small_vol(); // no stats: their fields read 0
        ui_live_begin(&v);
        out::set_stop();
        std::thread::sleep(std::time::Duration::from_millis(300));
        ui_redraw(&v);
        ui_live_end(&v);
        let r = out::uninstall().unwrap_or_default();
        let ev = r.events();
        assert_eq!(ev.len(), 4);
        assert_eq!(ev[1]["stopping"], false);
        assert_eq!(ev[2]["stopping"], true);
        assert_eq!(ev[2]["bytes_copied"], 0);
        assert_eq!(ev[3]["stopping"], false);
        assert_eq!(ev[3]["phase"], "done");
    }

    // The app counts down to the moment it can stop: what this file still needs,
    // not what the whole work does.
    #[test]
    fn asked_to_stop_after_the_file_it_says_what_is_left_of_it() {
        out::install(Run::default());
        let mut v = small_vol();
        // a file in pieces 10-13 and 20-23 that goes to 10-17, where another
        // one has 2 of its 3 clusters, 14-16 being in one piece
        v.ncl = 40;
        v.owner = vec![OWNER_NONE; 40];
        v.nodes.truncate(1);
        v.nodes.push(node(N_FILE, NF_MOVABLE, &[(10, 4), (20, 4)]));
        v.nodes.push(node(N_FILE, NF_MOVABLE, &[(14, 3)]));
        (v.nodes[1].nclusters, v.nodes[2].nclusters) = (8, 3);
        // the last cluster of the first one is only set aside: it is not copied
        (v.nodes[1].valid, v.nodes[2].valid) = (7 * 512 - 1, 3 * 512);
        for (c, o) in [(10..14, 1), (20..24, 1), (14..17, 2)] {
            c.for_each(|c: u32| v.owner[(c - 2) as usize] = o);
        }
        ui_live_begin(&v);
        out::with_run(|r| r.live.every = 0.0);
        ui_phase("defragment", Some("/a"), 1, 1);
        ui_target(Some(Target { ni: 1, start: 10 }));
        ui_redraw(&v); // not asked yet
        out::with_run(|r| r.stop_after_file.store(true, Ordering::SeqCst));
        ui_redraw(&v); // both files to move
        ui_step(&v, 2, 0, 3, 30);
        ui_cells(&v, EV_WRITE, 30, 2); // the other one is on its way out
        v.nodes[2].ext[0].pstart = 30;
        (14..17).for_each(|c: u32| v.owner[(c - 2) as usize] = OWNER_NONE);
        ui_cells(&v, EV_DONE, 30, 3);
        ui_step(&v, 1, 4, 4, 14);
        ui_cells(&v, EV_WRITE, 14, 3); // all written, not yet checked

        // each side of 13-14, in place, the other file has a piece: one leaves
        v.nodes[1] = node(N_FILE, NF_MOVABLE, &[(30, 3), (13, 2), (36, 3)]);
        v.nodes[2] = node(N_FILE, NF_MOVABLE, &[(10, 3), (15, 3)]);
        (v.nodes[1].nclusters, v.nodes[2].nclusters) = (8, 6);
        (v.nodes[1].valid, v.nodes[2].valid) = (8 * 512, 6 * 512);
        v.owner = vec![OWNER_NONE; 40];
        for (c, o) in [
            (10..13, 2),
            (13..15, 1),
            (15..18, 2),
            (30..33, 1),
            (36..39, 1),
        ] {
            c.for_each(|c: u32| v.owner[(c - 2) as usize] = o);
        }
        ui_step(&v, 2, 0, 3, 22);
        ui_cells(&v, EV_WRITE, 22, 1);
        ui_live_end(&v);
        let ev = out::uninstall().unwrap_or_default().events();
        let cs = u64::from(v.cs);
        let said: Vec<_> = ev[2..]
            .iter()
            .map(|e| {
                (
                    e["stop_bytes"].as_u64().map(|b| b / cs),
                    e["stop_steps"].as_u64(),
                )
            })
            .collect();
        let left = |cl, steps| (Some(cl), Some(steps));
        assert_eq!(
            said,
            [
                (None, None),
                left(6, 3), // 17, which is free, goes on its own
                left(4, 3),
                left(3, 1),
                left(0, 1),
                left(11, 4), // both pieces out, and in the two of the file
                (None, None)
            ]
        );
    }

    #[test]
    fn phase_path_is_cut_like_a_1024_byte_buffer() {
        out::install(Run::default());
        ui_phase("defragment", Some(&format!("/{}é", "x".repeat(1021))), 0, 0);
        let p = out::with_run(|r| r.live.path.clone());
        // 1023 bytes kept: the é is cut in half, and its first byte is
        // printed as U+FFFD, as json.c does
        assert_eq!(p, format!("/{}\u{FFFD}", "x".repeat(1021)));
        ui_phase("consolidate", None, 0, 0);
        assert_eq!(out::with_run(|r| r.live.path.clone()), "");
        out::uninstall();
    }
}
