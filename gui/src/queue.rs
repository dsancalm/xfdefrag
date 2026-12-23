// SPDX-License-Identifier: MIT
//! The copy queue: which files go, in what order, where each one fits and
//! what stops it. Plain functions, without the window or the engine.

use crate::flow::Problem;
use crate::gaps::Gap;
use icu_normalizer::ComposingNormalizerBorrowed;
use std::collections::HashSet;

/// A file on this computer, to copy onto the drive.
#[derive(Clone, PartialEq, Debug)]
pub struct CopySource {
    pub path: String,
    pub name: String,
    pub dir: String,
    pub size: u64,
    /// why the last try did not copy it
    pub problem: Option<Problem>,
}

/// Why a file of the queue cannot be copied as things are.
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Obstacle {
    SameName,
    TooLarge,
    NoSpace,
}

/// Where a file of the queue would go: `len` clusters from `start` (0 of
/// them if it is empty), or what stops it.
#[derive(Clone, Copy, PartialEq, Debug)]
pub struct Place {
    pub start: u64,
    pub len: u64,
    pub obstacle: Option<Obstacle>,
}

/// FAT and exFAT do not tell upper from lower case.
fn key(name: &str) -> String {
    ComposingNormalizerBorrowed::new_nfc()
        .normalize(name)
        .to_uppercase()
}

/// The queue with `picked` added, largest first: each file takes the
/// smallest gap it fits in, and in that order the small ones do not use up
/// the gaps the large ones need. A file already in it is not added twice.
pub fn add_to_queue(mut queue: Vec<CopySource>, picked: Vec<CopySource>) -> Vec<CopySource> {
    for f in picked {
        match queue.iter_mut().find(|q| q.path == f.path) {
            Some(q) => *q = f,
            None => queue.push(f),
        }
    }
    queue.sort_by_key(|f| std::cmp::Reverse(f.size));
    queue
}

/// Where each file goes, copied in this order into the free `gaps`. A folder
/// that grows may still take one of those clusters. All of them share a
/// destination folder, so of several files of the same name only the first can
/// go.
pub fn place_queue(queue: &[CopySource], gaps: &[Gap], cluster: u64, fat32: bool) -> Vec<Place> {
    let mut free = gaps.to_vec();
    let mut names = HashSet::new();
    queue
        .iter()
        .map(|f| {
            let len = f.size.div_ceil(cluster);
            let place = |start, obstacle| Place {
                start,
                len,
                obstacle,
            };
            if !names.insert(key(&f.name)) {
                return place(0, Some(Obstacle::SameName));
            }
            if fat32 && f.size >= 4 << 30 {
                return place(0, Some(Obstacle::TooLarge));
            }
            if len == 0 {
                return place(0, None);
            }
            let fits = free.iter_mut().filter(|g| g.len >= len);
            let Some(best) = fits.min_by_key(|g| g.len) else {
                return place(0, Some(Obstacle::NoSpace));
            };
            let start = best.start;
            best.start += len;
            best.len -= len;
            place(start, None)
        })
        .collect()
}

/// The engine's errors that say something about that file alone: the drive
/// is as it was and the rest of the queue can go on.
const OF_THE_FILE: [&str; 8] = [
    "exists",
    "invalid_name",
    "no_space",
    "no_such_file",
    "source_io",
    "source_on_dest",
    "source_permission",
    "too_large",
];

pub fn only_that_file(errors: &[Problem]) -> bool {
    !errors.is_empty()
        && errors
            .iter()
            .all(|e| OF_THE_FILE.contains(&e.code.as_str()))
}
