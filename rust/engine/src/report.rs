//! report.c, the `--json` events only (U4): info, fragmentation, file,
//! map, progress. Text output and the terminal map are not ported (ADR-003).

use std::sync::atomic::Ordering;

use crate::defrag::{free_runs, node_needs_flag, MV_OK, MV_STOPPED};
use crate::disk::{disk_media, media_name};
use crate::out::{self, json_text, Event};
use crate::util::{now_seconds, sort_keys, SortKey};
use crate::vol::{
    cl_busy, node_path, vol_free_count, Vol, NF_MOVABLE, N_DIR, N_ROOT, N_SYS, OWNER_NONE,
};

/// Live map events (`ui_cells`).
pub const EV_READ: i32 = 1;
pub const EV_WRITE: i32 = 2;
pub const EV_DONE: i32 = 3;

/// At most this many `file` events per list (the counts say how many more).
pub const JSON_MAX_FILES: u32 = 500;

/// report.c's live state `L`, json part; it lives in `out::Run::live`
/// (ADR-006). U4 decides its fields.
#[derive(Debug, Default)]
pub struct Live {
    pub active: bool,
    pub drawn: bool,
    pub finished: bool,
    pub per: u32,
    pub ncells: u32,
    pub hl: Vec<u8>,
    pub last: f64,
    pub t0: f64,
    pub interval: f64,
    pub status: String,
    pub phase: &'static str,
    pub path: String,
    pub item: u32,
    pub items: u32,
}

// ------------------------------------------------------------------
// Reports
// ------------------------------------------------------------------

/// `report_volume`: the `info` event. (The text report is not ported,
/// ADR-003.)
pub fn report_volume(v: &mut Vol) {
    let nfree = vol_free_count(v);
    let mut big: u32 = 0;
    let nruns = free_runs(v, None, Some(&mut big));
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

/// `json_fragmentation`: the `fragmentation` event.
fn json_fragmentation(
    ffiles: u32,
    fdirs: u32,
    fbytes: u64,
    fext: u64,
    flag: u32,
    fixed_frag: u32,
    listed: u32,
) {
    Event::new("fragmentation")
        .u64("files", u64::from(ffiles))
        .u64("folders", u64::from(fdirs))
        .u64("bytes", fbytes)
        .u64("pieces", fext)
        .u64("unflagged", u64::from(flag))
        .u64("left_in_place", u64::from(fixed_frag))
        .u64("listed", u64::from(listed))
        .emit();
}

/// `report_fragmentation`: the `fragmentation` event and up to
/// JSON_MAX_FILES `file` events, most pieces first, then largest.
/// `list_all` and `max_list` only shaped the text list (not ported,
/// ADR-003).
pub fn report_fragmentation(v: &mut Vol, _list_all: bool, _max_list: i32) {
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
    let nf = fr.len() as u32;
    if nf == 0 {
        json_fragmentation(ffiles, fdirs, fbytes, fext, flag, fixed_frag, 0);
        return;
    }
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
    let jn = nf.min(JSON_MAX_FILES);
    json_fragmentation(ffiles, fdirs, fbytes, fext, flag, fixed_frag, jn);
    for k in &keys[..jn as usize] {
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

/// `classify`: the class of clusters [c0, c1): fragmented and movable wins,
/// then in use, then system, then free.
fn classify(v: &Vol, c0: u32, c1: u32) -> u8 {
    let (mut used, mut sys) = (false, false);
    for c in c0..c1 {
        if !cl_busy(v, c) {
            continue;
        }
        let o = v.owner[(c - 2) as usize];
        if o == OWNER_NONE {
            sys = true;
            continue;
        }
        let n = &v.nodes[o as usize];
        if n.ntype == N_SYS || n.ntype == N_ROOT {
            sys = true;
            continue;
        }
        if n.ext.len() > 1 && (n.flags & NF_MOVABLE) != 0 {
            return C_FRAG;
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

/// `json_cells`: the `cells` string, one digit per cell; a non-zero `hl`
/// entry overrides its cell.
fn json_cells(v: &Vol, per: u32, ncells: u32, hl: Option<&[u8]>) -> String {
    let mut c = String::with_capacity(ncells as usize);
    for i in 0..ncells {
        let c0 = 2 + u64::from(i) * u64::from(per);
        let c1 = (c0 + u64::from(per)).min(u64::from(v.ncl) + 2);
        let h = hl.map_or(0, |h| h[i as usize]);
        let cls = if h != 0 {
            h
        } else {
            classify(v, c0 as u32, c1 as u32)
        };
        c.push(char::from(b'0' + cls));
    }
    c
}

/// `json_map`: the `map` event.
fn json_map(v: &Vol) {
    let (per, ncells) = json_geometry(v);
    Event::new("map")
        .u64("per", u64::from(per))
        .u64("cluster_size", u64::from(v.cs))
        .u64("clusters", u64::from(v.ncl))
        .str("cells", &json_cells(v, per, ncells, None))
        .emit();
}

/// `map_print`: the `map` event (C also took the FILE, and drew text
/// without --json; `width` and `rows` only shaped that).
pub fn map_print(v: &Vol, _width: i32, _rows: i32) {
    json_map(v);
}

// ------------------------------------------------------------------
// Live map: `progress` events
// ------------------------------------------------------------------

/// What `snprintf(buf, size, "%s", s)` keeps: at most size - 1 bytes (a
/// cut character becomes U+FFFD, as json.c prints it).
fn cut(s: &str, size: usize) -> String {
    let b = s.as_bytes();
    json_text(&b[..b.len().min(size - 1)])
}

/// `ui_live_active`: is the live map on?
pub fn ui_live_active() -> bool {
    out::with_run(|r| r.live.active)
}

/// `mark`: cells of clusters start..start+len-1 get class `what`.
fn mark(l: &mut Live, start: u32, len: u32, what: u8) {
    if len == 0 {
        return;
    }
    let a = start.wrapping_sub(2) / l.per;
    let b = start.wrapping_sub(2).wrapping_add(len).wrapping_sub(1) / l.per;
    let mut i = a;
    while i <= b && i < l.ncells {
        l.hl[i as usize] = what;
        i += 1;
    }
}

/// `draw_json`: the `progress` event at time `t`.
fn draw_json(l: &Live, v: &Vol, t: f64, stop: bool) -> Event {
    // C: L.st, always set with --json; its fields read 0 without it
    let st = v.stats.unwrap_or_default();
    Event::new("progress")
        .str("phase", if l.finished { "done" } else { l.phase })
        .str("path", if l.finished { "" } else { &l.path })
        .u64("item", if l.finished { 0 } else { u64::from(l.item) })
        .u64("items", if l.finished { 0 } else { u64::from(l.items) })
        .u64("bytes_copied", st.bytes_copied)
        .u64("files_done", u64::from(st.files_fixed))
        .u64("files_packed", u64::from(st.files_packed))
        .u64("steps", u64::from(st.moves))
        .num("elapsed", t - l.t0)
        .bool("stopping", stop && !l.finished)
        .str("cells", &json_cells(v, l.per, l.ncells, Some(&l.hl)))
}

/// `draw`: a `progress` event, unless one went out less than `interval`
/// ago (`force`: always).
fn draw(v: &Vol, force: bool) {
    let t = now_seconds();
    let ev = out::with_run(|r| {
        let stop = r.stop.load(Ordering::SeqCst);
        let l = &mut r.live;
        if !force && l.drawn && t - l.last < l.interval {
            return None;
        }
        l.last = t;
        let ev = draw_json(l, v, t, stop);
        l.drawn = true;
        Some(ev)
    });
    if let Some(ev) = ev {
        ev.emit();
    }
}

/// `ui_live_begin`: `map` once, then `progress` events with the same cells
/// (C also took the stats: they are `v.stats`).
pub fn ui_live_begin(v: &Vol) {
    let (per, ncells) = json_geometry(v);
    out::with_run(|r| {
        r.live = Live {
            phase: "start",
            per,
            ncells,
            hl: vec![0; ncells as usize],
            t0: now_seconds(),
            interval: 0.25,
            active: true,
            ..Live::default()
        };
    });
    json_map(v);
    draw(v, true);
}

/// `ui_live_end`: the last `progress` (phase "done"); `r`: defrag_run's result.
pub fn ui_live_end(v: &Vol, r: i32) {
    let active = out::with_run(|run| {
        let l = &mut run.live;
        if !l.active {
            return false;
        }
        l.hl.fill(0);
        l.status = if r == MV_OK {
            "Done."
        } else if r == MV_STOPPED {
            "Stopped."
        } else {
            "Failed."
        }
        .to_string();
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
/// live. (C kept a pointer to the volume; Rust passes it.)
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
        } else if ev == EV_DONE {
            l.hl.fill(0);
        }
        true
    });
    if active {
        draw(v, false);
    }
}

/// `ui_status`: the status text (not in the events) and a redraw when due.
pub fn ui_status(v: &Vol, status: &str) {
    let active = out::with_run(|r| {
        let l = &mut r.live;
        if l.active {
            l.status = cut(status, 512);
        }
        l.active
    });
    if active {
        draw(v, false);
    }
}

/// `ui_phase`: what is being done now (`progress`'s phase, path, item, items).
pub fn ui_phase(phase: &'static str, path: Option<&str>, item: u32, items: u32) {
    out::with_run(|r| {
        let l = &mut r.live;
        l.phase = phase;
        l.path = cut(path.unwrap_or(""), 1024);
        l.item = item;
        l.items = items;
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::defrag::DfStats;
    use crate::disk::Disk;
    use crate::out::{Out, Run};
    use crate::util::bit_set;
    use crate::vol::{Extent, Node, N_FILE};
    use serde_json::{json, Value};

    fn events(r: &Run) -> Vec<Value> {
        r.captured
            .iter()
            .filter_map(|o| match o {
                Out::Event(v) => Some(v.clone()),
                Out::Log(_) => None,
            })
            .collect()
    }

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
        assert_eq!(json_cells(&v, 2, 5, Some(&[0, 5, 0, 4, 0])), "25241");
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
        map_print(&small_vol(), 0, 24);
        let r = out::uninstall().unwrap_or_default();
        assert_eq!(
            events(&r),
            vec![
                json!({"v":1,"event":"map","per":1,"cluster_size":512,"clusters":10,
                        "cells":"3211201310"})
            ]
        );
        let keys: Vec<String> = events(&r)[0]
            .as_object()
            .map(|m| m.keys().cloned().collect())
            .unwrap_or_default();
        assert_eq!(
            keys,
            ["v", "event", "per", "cluster_size", "clusters", "cells"]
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
        assert!(!ui_live_active());
        ui_live_begin(&v);
        assert!(ui_live_active());
        ui_phase("defragment", Some("/a"), 1, 3);
        // within 0.25 s of the last event: marked, not sent
        ui_cells(&v, EV_READ, 3, 1);
        ui_cells(&v, EV_WRITE, 7, 1);
        ui_status(&v, "Defragmenting /a (1 of 3)");
        std::thread::sleep(std::time::Duration::from_millis(300));
        v.stats = Some(DfStats {
            bytes_copied: 512,
            moves: 1,
            files_fixed: 1,
            ..DfStats::default()
        });
        ui_cells(&v, EV_WRITE, 8, 1); // due now
        ui_cells(&v, EV_DONE, 7, 2); // highlights cleared; not due
        ui_live_end(&v, MV_OK);
        assert!(!ui_live_active());
        ui_cells(&v, EV_WRITE, 3, 1); // nothing once the map is off
        let r = out::uninstall().unwrap_or_default();
        let ev = events(&r);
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
                "files_done",
                "files_packed",
                "steps",
                "elapsed",
                "stopping",
                "cells"
            ]
        );
    }

    #[test]
    fn stopping_shows_until_the_last_progress() {
        out::install(Run::default());
        let v = small_vol(); // no stats: their fields read 0
        ui_live_begin(&v);
        out::set_stop();
        std::thread::sleep(std::time::Duration::from_millis(300));
        ui_status(&v, "Packing /b");
        ui_live_end(&v, MV_STOPPED);
        let r = out::uninstall().unwrap_or_default();
        let ev = events(&r);
        assert_eq!(ev.len(), 4);
        assert_eq!(ev[1]["stopping"], false);
        assert_eq!(ev[2]["stopping"], true);
        assert_eq!(ev[2]["bytes_copied"], 0);
        assert_eq!(ev[3]["stopping"], false);
        assert_eq!(ev[3]["phase"], "done");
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
