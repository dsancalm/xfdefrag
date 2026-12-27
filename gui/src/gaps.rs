// SPDX-License-Identifier: MIT
//! The drive's gaps (free runs of clusters), in disk order, as listed in the
//! engine's "gaps" event. This module keeps no state.

use std::ops::Range;

#[derive(Clone, Copy, PartialEq, Debug)]
pub struct Gap {
    /// first cluster
    pub start: u64,
    /// clusters
    pub len: u64,
}

/// The gaps in the engine's list: start, length, start, length…
pub fn from_runs(runs: &[u64]) -> Vec<Gap> {
    let (pairs, _) = runs.as_chunks();
    pairs
        .iter()
        .map(|&[start, len]| Gap { start, len })
        .collect()
}

/// The gaps that hold `n` clusters and overlap the clusters `within`, in disk
/// order. A file with no clusters needs none.
pub fn gaps_for(gaps: &[Gap], n: u64, within: Range<u64>) -> Vec<Gap> {
    gaps.iter()
        .filter(|g| n > 0 && g.len >= n && g.start < within.end && g.start + g.len > within.start)
        .copied()
        .collect()
}

/// The smallest of those gaps, or the first one if several have the same size
/// (the engine's own rule for a copy without --start).
pub fn smallest_gap(gaps: &[Gap], n: u64, within: Range<u64>) -> Option<Gap> {
    gaps_for(gaps, n, within).into_iter().min_by_key(|g| g.len)
}

/// The map cell of cluster `c` (clusters are numbered from 2), with `per`
/// clusters per cell.
pub fn cell_of(c: u64, per: u64) -> usize {
    ((c - 2) / per) as usize
}

/// The clusters of map cell `cell`.
pub fn clusters_of(cell: usize, per: u64) -> Range<u64> {
    let cell = cell as u64;
    2 + cell * per..2 + (cell + 1) * per
}
