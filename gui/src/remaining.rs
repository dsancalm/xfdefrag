// SPDX-License-Identifier: MIT
//! Estimates how long the work in progress will still take (ADR-025). It is
//! plain arithmetic, without the window or the engine.

/// An amount of work, made of bytes written, bytes read back to check them, and
/// steps (moves, files marked or files opened). Each step takes a while
/// whatever its size.
#[derive(Clone, Copy, Default, Debug)]
pub struct Work {
    pub written: f64,
    pub verified: f64,
    pub steps: f64,
}
/// The same values as an array, to go over the three kinds.
type Each = [f64; 3];
const STEPS: usize = 2;
impl Work {
    fn each(self) -> Each {
        [self.written, self.verified, self.steps]
    }
}
fn sum(f: impl FnMut(usize) -> f64) -> f64 {
    (0..3).map(f).sum()
}

/// Initial cost of each kind relative to a byte written, used until it is
/// measured.
const GUESS: Each = [1.0, 0.5, 2.0 * 1024.0 * 1024.0];
/// The speed is measured over the last seconds, about this many.
const MEMORY: f64 = 30.0;
/// No estimate is given until this many seconds have been measured.
const ENOUGH: f64 = 3.0;
/// Once the speed is measured, a piece counts at most this many times what it
/// should have taken. A drive that stops for a while says nothing about the
/// rest of the work.
const HICCUP: f64 = 3.0;
/// The time shown counts down on its own until it is off by more than this
/// fraction of what is left. Otherwise it would go up and down all the time.
const SLACK: f64 = 0.1;

#[derive(Default)]
pub struct Remaining {
    total: Each,
    /// seconds spent on each kind, and the work done in them
    spent: Each,
    made: Each,
    last: Option<(f64, Each)>,
    /// when the work will end, according to the last estimate
    end: f64,
}

impl Remaining {
    pub fn new(total: Work) -> Self {
        Self {
            total: total.each(),
            ..Self::default()
        }
    }

    /// The work ends earlier, with this much done. The measured speed is kept.
    pub fn ends_at(&mut self, total: Work) {
        self.total = total.each();
    }

    /// The seconds left with `done` done at second `t`. None while they cannot
    /// be estimated.
    pub fn at(&mut self, t: f64, done: Work) -> Option<f64> {
        let done = done.each();
        if self
            .last
            .is_none_or(|(t0, before)| self.measure(t - t0, done, before))
        {
            self.last = Some((t, done));
        }
        if self.measured() < ENOUGH {
            return None;
        }
        let pace = self.pace();
        let left = sum(|k| (self.total[k] - done[k]).max(0.0) * pace[k]);
        if (t + left - self.end).abs() > left * SLACK {
            self.end = t + left;
        }
        (left > 0.0).then_some(self.end - t)
    }

    /// The work done jumps before the next `at` (a file is left out). That jump
    /// must not count as speed.
    pub fn jump(&mut self) {
        self.last = None;
    }

    fn measured(&self) -> f64 {
        sum(|k| self.spent[k])
    }

    /// Going from `before` to `done` took `secs`. There is no record of how
    /// much of them went to each kind, so they are shared out according to what
    /// each should have taken. Returns false if nothing new was done, and that
    /// time is added to what comes next.
    fn measure(&mut self, secs: f64, done: Each, before: Each) -> bool {
        let pace = self.pace();
        let made = |k: usize| (done[k] - before[k]).max(0.0);
        let all = sum(|k| made(k) * pace[k]);
        if all == 0.0 {
            return false;
        }
        // the first step is not treated as a pause, because the real time can
        // be far from the initial estimate
        let new_step = made(STEPS) > 0.0 && self.spent[STEPS] == 0.0;
        let counted = if self.measured() >= ENOUGH && !new_step {
            secs.min(HICCUP * all)
        } else {
            secs
        };
        for (k, pace) in pace.iter().enumerate() {
            let share = made(k) * pace / all;
            // compared with the whole time, because otherwise a drive that has
            // become much slower would be treated as one that pauses
            let fade = (-share * secs.min(MEMORY) / MEMORY).exp();
            self.spent[k] = self.spent[k] * fade + share * counted;
            self.made[k] = self.made[k] * fade + made(k);
        }
        true
    }

    /// Seconds per unit of each kind. A kind not measured yet is estimated from
    /// the others.
    fn pace(&self) -> Each {
        let made = sum(|k| self.made[k] * GUESS[k]);
        let spent = self.measured();
        let unit = if made > 0.0 && spent > 0.0 {
            spent / made
        } else {
            1.0
        };
        std::array::from_fn(|k| {
            if self.spent[k] > 0.0 {
                self.spent[k] / self.made[k]
            } else {
                unit * GUESS[k]
            }
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const MB: f64 = 1e6;
    /// How long a drive takes, in seconds, for a MB written, a MB read back and
    /// a step.
    const DISK: Each = [0.06, 0.03, 0.11];
    const STICK: Each = [0.2, 0.04, 0.3];

    fn work([written, verified, steps]: Each) -> Work {
        Work {
            written,
            verified,
            steps,
        }
    }
    fn written(mb: f64) -> Work {
        work([mb * MB, 0.0, 0.0])
    }

    struct Said {
        t: f64,
        left: Option<f64>,
        /// the time that was really left
        real: f64,
    }

    /// Moves files of these sizes (MB), one step each, on `drive`. For each
    /// thing done, returns the estimated time left and the real one.
    fn run(sizes: &[f64], drive: Each) -> Vec<Said> {
        let all: f64 = sizes.iter().sum();
        let mut r = Remaining::new(work([all * MB, all * MB, sizes.len() as f64]));
        let mut done = [0.0; 3];
        let mut t = 0.0;
        let mut said = vec![(0.0, r.at(0.0, work(done)))];
        let mut add = |what: usize, n: f64, secs: f64| {
            done[what] += n;
            t += secs;
            said.push((t, r.at(t, work(done))));
        };
        for size in sizes {
            // in pieces, as the engine does
            for (what, takes) in drive.iter().enumerate().take(2) {
                for _ in 0..10 {
                    add(what, size * MB / 10.0, size * takes / 10.0);
                }
            }
            add(STEPS, 1.0, drive[STEPS]);
        }
        let end = said.last().unwrap().0;
        let of = |(t, left)| Said {
            t,
            left,
            real: end - t,
        };
        said.into_iter().map(of).collect()
    }

    /// The average error, relative to the length of the work.
    fn off(said: &[Said]) -> f64 {
        let known: Vec<f64> = said
            .iter()
            .filter_map(|s| Some((s.left? - s.real).abs()))
            .collect();
        assert!(known.len() > said.len() / 2, "it is hardly ever said");
        known.iter().sum::<f64>() / known.len() as f64 / said[0].real
    }

    #[test]
    fn large_files_first_and_then_thousands_of_small_ones_the_small_ones_are_not_free() {
        // the order the engine follows. Counting only bytes, it would seem
        // nearly finished after the large files, with most of the time still
        // ahead
        let sizes = [vec![50.0; 20], vec![0.02; 5000]].concat();
        for drive in [DISK, STICK] {
            let off = off(&run(&sizes, drive));
            assert!(off < 0.1, "{off}");
        }
    }

    #[test]
    fn a_drive_that_takes_seconds_to_open_each_file_known_from_the_first_one_on() {
        let sizes = [vec![500.0], vec![1.0; 60]].concat();
        let said = run(&sizes, [DISK[0], DISK[1], 4.0]);
        let third = said.iter().find(|s| s.t > 60.0).unwrap();
        let (left, real) = (third.left.unwrap(), third.real);
        assert!((left - real).abs() < real * 0.2, "{left} s, not {real}");
    }

    #[test]
    fn a_drive_that_slows_down_in_a_few_minutes_the_time_left_is_that_of_now() {
        let mut r = Remaining::new(written(20_000.0));
        let mut left = None;
        let mut done = 0.0;
        for t in 0..=300 {
            left = r.at(t as f64, written(done));
            done += if t < 100 { 80.0 } else { 4.0 }; // its cache is full
        }
        let now = (20_000.0 - done) / 4.0;
        let left = left.unwrap();
        assert!((left - now).abs() < now * 0.15, "{left} s, not {now}");
    }

    #[test]
    fn nothing_is_said_before_there_is_something_to_go_by_nor_once_the_plan_is_used_up() {
        let mut r = Remaining::new(written(10.0));
        let mut at = |t, mb| r.at(t, written(mb));
        assert_eq!(at(0.0, 0.0), None);
        assert_eq!(at(60.0, 0.0), None, "nothing has been done yet");
        assert!(at(61.0, 5.0).is_some());
        assert_eq!(at(70.0, 10.0), None);
        // more than planned, so it is not over and the time left is unknown
        assert_eq!(at(80.0, 12.0), None);
    }

    #[test]
    fn time_in_which_nothing_is_done_makes_it_longer() {
        let mut r = Remaining::new(written(100.0));
        let mut at = |t, mb| r.at(t, written(mb));
        at(0.0, 0.0);
        let before = at(10.0, 50.0).unwrap();
        at(20.0, 50.0); // the drive is writing what it received
        assert!(at(21.0, 51.0).unwrap() > before);
    }

    #[test]
    fn a_drive_that_stops_for_a_while_is_not_a_slow_drive_the_time_left_does_not_go_to_hours() {
        let mut r = Remaining::new(written(20_000.0));
        let before = 15_000.0 / 20.0;
        let mut t = 0.0;
        for mb in (0..20_000).step_by(5) {
            let left = r.at(t, written(mb as f64));
            if mb > 5000 {
                assert!(left.unwrap() < before * 1.1, "{left:?} s at {t}");
            }
            // 20 MB per second, with one minute without events
            t += if mb == 5000 { 60.0 } else { 0.25 };
        }
    }

    #[test]
    fn the_time_left_counts_down_it_does_not_go_up_and_down_with_every_piece() {
        let mut r = Remaining::new(written(4000.0));
        let mut t = 0.0;
        let mut last = f64::INFINITY;
        let mut ups = 0;
        for i in 0..4000 {
            if let Some(left) = r.at(t, written(i as f64)) {
                ups += (left > last) as i32;
                last = left;
            }
            t += if i % 2 == 1 { 0.1 } else { 0.3 }; // no two pieces take the same time
        }
        assert!(ups < 5, "{ups} times up");
    }
}
