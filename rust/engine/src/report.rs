//! report.c, the `--json` events only (U4): info, fragmentation, file,
//! map, progress. Text output and the terminal map are not ported (ADR-003).

use crate::vol::Vol;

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

/// `report_volume`: the `info` event.
pub fn report_volume(_v: &mut Vol) {
    todo!("U4")
}

/// `report_fragmentation`: the `fragmentation` event and up to
/// JSON_MAX_FILES `file` events.
pub fn report_fragmentation(_v: &mut Vol, _list_all: bool, _max_list: i32) {
    todo!("U4")
}

/// `map_print`: the `map` event (C also took the FILE and drew text).
pub fn map_print(_v: &Vol, _width: i32, _rows: i32) {
    todo!("U4")
}

/// `json_file`: the `file` event for node `ni`.
pub fn json_file(_v: &Vol, _ni: u32) {
    todo!("U4")
}

/// `ui_live_begin`: `map` once, then `progress` events with the same cells
/// (C also took the stats: they are `v.stats`).
pub fn ui_live_begin(_v: &Vol) {
    todo!("U4")
}

/// `ui_live_end`: the last `progress` (phase "done"); `r`: defrag_run's result.
pub fn ui_live_end(_v: &Vol, _r: i32) {
    todo!("U4")
}

/// `ui_cells`: mark clusters on the live map (EV_*); nothing when no map is
/// live. (C kept a pointer to the volume; Rust passes it.)
pub fn ui_cells(_v: &Vol, _ev: i32, _start: u32, _len: u32) {
    todo!("U4")
}

/// `ui_status`: the status text (not in the events) and a redraw when due.
pub fn ui_status(_v: &Vol, _status: &str) {
    todo!("U4")
}

/// `ui_live_active`: is the live map on?
pub fn ui_live_active() -> bool {
    todo!("U4")
}

/// `ui_phase`: what is being done now (`progress`'s phase, path, item, items).
pub fn ui_phase(_phase: &'static str, _path: Option<&str>, _item: u32, _items: u32) {
    todo!("U4")
}
