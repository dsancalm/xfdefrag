// SPDX-License-Identifier: MIT
//! The copy queue, which decides what files go, in what order, where each one
//! fits and what prevents it. These are plain functions, without the window or
//! the engine.

use crate::flow::Problem;
use crate::gaps::Gap;
use icu_normalizer::ComposingNormalizerBorrowed;
use std::collections::HashSet;
use xfdefrag_engine::{copy::valid_name, plat::plat_composed};

/// A file on this computer, to copy onto the drive.
#[derive(Clone, PartialEq, Debug)]
pub struct CopySource {
    pub path: String,
    pub name: String,
    pub dir: String,
    pub size: u64,
    /// why the last attempt did not copy it
    pub problem: Option<Problem>,
    /// it replaces the existing one, and the user was asked about this file
    pub replace: bool,
}

/// Why a file of the queue cannot be copied in the current state.
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Obstacle {
    BadName,
    /// a folder of the drive has the same name
    Folder,
    SameName,
    TooLarge,
    NoSpace,
}

/// Where a file of the queue would go. It takes `len` clusters from `start`
/// (none if it is empty), or it has a problem that prevents it.
#[derive(Clone, Copy, PartialEq, Debug)]
pub struct Place {
    pub start: u64,
    pub len: u64,
    pub obstacle: Option<Obstacle>,
}

/// FAT and exFAT do not distinguish upper from lower case, and they convert one
/// letter into one letter, so ß is not SS.
pub fn key(name: &str) -> String {
    let upper = |c: char| {
        let mut to = c.to_uppercase();
        match to.len() {
            1 => to.next().unwrap(),
            _ => c,
        }
    };
    let name = ComposingNormalizerBorrowed::new_nfc().normalize(name);
    name.chars().map(upper).collect()
}

/// The queue with `picked` added, largest first. Each file takes the smallest
/// gap where it fits, and in that order the small files do not use up the gaps
/// the large ones need. A file already in the queue is not added twice.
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

/// Where each file goes when they are copied in this order into the free
/// `gaps`. A folder that grows may still take one of those clusters. All the
/// files share a destination folder, so if several have the same name only the
/// first can be copied. `taken` says whether a folder there has that name.
pub fn place_queue(
    queue: &[CopySource],
    gaps: &[Gap],
    cluster: u64,
    fat32: bool,
    taken: impl Fn(&str) -> bool,
) -> Vec<Place> {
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
            let name: Vec<u16> = plat_composed(&f.name).encode_utf16().collect();
            if !valid_name(&name) {
                return place(0, Some(Obstacle::BadName));
            }
            if taken(&key(&f.name)) {
                return place(0, Some(Obstacle::Folder));
            }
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

/// The engine's errors that affect only that file. The drive is unchanged and
/// the rest of the queue can continue.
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

#[cfg(test)]
mod tests {
    use super::*;

    const KB: u64 = 1024;
    const GIB: u64 = 1 << 30;
    fn in_dir(name: &str, size: u64, dir: &str) -> CopySource {
        CopySource {
            path: format!("{dir}/{name}"),
            name: name.into(),
            dir: dir.into(),
            size,
            problem: None,
            replace: false,
        }
    }
    fn file(name: &str, size: u64) -> CopySource {
        in_dir(name, size, "/home/ana")
    }
    /// From (start, length).
    fn gaps(g: &[(u64, u64)]) -> Vec<Gap> {
        g.iter().map(|&(start, len)| Gap { start, len }).collect()
    }
    fn obstacles(q: &[CopySource], g: &[Gap]) -> Vec<Option<Obstacle>> {
        let places = place_queue(q, g, KB, false, |_| false);
        places.iter().map(|p| p.obstacle).collect()
    }
    fn problem(code: &str) -> Problem {
        Problem {
            code: code.into(),
            message: String::new(),
        }
    }

    #[test]
    fn largest_first_small_files_do_not_use_up_the_gaps_the_large_ones_need() {
        // gaps of 10 and 8 clusters hold 8 + (5 + 5). In the order picked, the
        // first 5 would take the gap of 8 and the last file would not fit
        let g = gaps(&[(2, 10), (20, 8)]);
        let picked = vec![file("a", 5 * KB), file("b", 8 * KB), file("c", 5 * KB)];
        let no = Some(Obstacle::NoSpace);
        assert_eq!(obstacles(&picked, &g), [None, None, no]);
        let queue = add_to_queue(vec![], picked);
        let at = |start, len| Place {
            start,
            len,
            obstacle: None,
        };
        let places = place_queue(&queue, &g, KB, false, |_| false);
        assert_eq!(places, [at(20, 8), at(2, 5), at(7, 5)]);
    }

    #[test]
    fn files_that_fit_one_by_one_may_not_fit_together_and_the_queue_says_which() {
        let g = gaps(&[(2, 10)]);
        let queue = [file("a", 6 * KB), file("b", 6 * KB), file("c", 4 * KB)];
        let no = Some(Obstacle::NoSpace);
        assert_eq!(obstacles(&queue, &g), [None, no, None]);
        assert_eq!(g, gaps(&[(2, 10)]), "the analysis was changed");
    }

    #[test]
    fn two_files_of_one_name_cannot_go_to_one_folder_the_second_would_replace_the_first() {
        let same = [None, Some(Obstacle::SameName)];
        let g = gaps(&[(2, 10)]);
        let other = in_dir("DISCO.ISO", KB, "/home/ana/otra");
        assert_eq!(obstacles(&[file("Disco.iso", KB), other], &g), same);
        // é as one character (Linux) and as e + accent (macOS) are the same
        // name
        let mac = in_dir("cafe\u{301}", KB, "/otra");
        assert_eq!(obstacles(&[file("caf\u{e9}", KB), mac], &g), same);
        // and ß is not SS, because the drives convert one letter into one
        // letter
        let ss = in_dir("STRASSE", KB, "/otra");
        assert_eq!(obstacles(&[file("stra\u{df}e", KB), ss], &g), [None; 2]);
    }

    #[test]
    fn four_gib_is_the_limit_of_fat32_only() {
        let g = gaps(&[(2, 8 * 1024 * 1024)]);
        let stop =
            |size, fat32| place_queue(&[file("a", size)], &g, KB, fat32, |_| false)[0].obstacle;
        assert_eq!(stop(4 * GIB, true), Some(Obstacle::TooLarge));
        assert_eq!(stop(4 * GIB - 1, true), None);
        assert_eq!(stop(4 * GIB, false), None);
    }

    #[test]
    fn an_empty_file_needs_no_room_also_on_a_full_drive() {
        assert_eq!(obstacles(&[file("vacio", 0)], &[]), [None]);
    }

    #[test]
    fn picking_a_file_again_does_not_queue_it_twice_and_forgets_its_last_error() {
        let failed = CopySource {
            problem: Some(problem("exists")),
            ..file("a", KB)
        };
        let queue = add_to_queue(vec![failed], vec![file("a", KB)]);
        assert_eq!(queue, [file("a", KB)]);
    }

    #[test]
    fn only_a_problem_of_the_file_itself_lets_the_queue_go_on() {
        assert!(only_that_file(&[problem("exists")]));
        assert!(!only_that_file(&[problem("io")]));
        // the file failed and so did undoing it, so the drive needs repair
        assert!(!only_that_file(&[problem("source_io"), problem("io")]));
        // it crashed without any error
        assert!(!only_that_file(&[]));
    }
}
