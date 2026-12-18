//! defrag.c: the defragmentation engine (U5).

use crate::vol::{Node, Vol};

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

/// `verify_chunks`: read the pieces back and compare. MV_OK, MV_STOPPED or
/// MV_ERR.
pub fn verify_chunks(_v: &mut Vol, _vc: &[VChunk]) -> i32 {
    todo!("U5")
}

/// `vchunk_add`: add the piece written from `buf` at `off` to `vc`.
pub fn vchunk_add(_vc: &mut Vec<VChunk>, _off: u64, _buf: &[u8]) {
    todo!("U5")
}

/// `move_range`: move logical clusters [lidx, lidx+n) of node `ni` to `dst`
/// as one journaled step. MV_*.
pub fn move_range(_v: &mut Vol, _ni: u32, _lidx: u32, _n: u32, _dst: u32) -> i32 {
    todo!("U5")
}

/// `defrag_run`: defragment (and with o.consolidate, pack). Totals go to
/// `v.stats` when it is Some (the caller sets it before and takes it after
/// ui_live_end; C: st, set as v->stats). MV_OK, MV_STOPPED, MV_ERR or MV_FATAL.
pub fn defrag_run(_v: &mut Vol, _o: &DfOpts) -> i32 {
    todo!("U5")
}

/// `node_needs_flag`: exFAT: a contiguous file that could have NoFatChain set.
pub fn node_needs_flag(_v: &Vol, _n: &Node) -> bool {
    todo!("U5")
}

/// `free_runs`: the free runs (into `out` when Some) and the largest (into
/// `largest`); returns how many.
pub fn free_runs(_v: &Vol, _out: Option<&mut Vec<FreeRun>>, _largest: Option<&mut u32>) -> u32 {
    todo!("U5")
}
