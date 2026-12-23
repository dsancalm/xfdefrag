// SPDX-License-Identifier: MIT
//! How long the work under way will still take (ADR-025). Plain arithmetic,
//! without the window or the engine.

/// An amount of work: bytes written, bytes read back to check them, and
/// steps: moves, files marked or files opened, each of which takes a while
/// whatever its size.
#[derive(Clone, Copy, Default, Debug)]
pub struct Work {
    pub written: f64,
    pub verified: f64,
    pub steps: f64,
}
/// The same, to go over its three kinds.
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

/// What each costs, next to a byte written, until it is measured.
const GUESS: Each = [1.0, 0.5, 2.0 * 1024.0 * 1024.0];
/// The pace is that of the last seconds, about this many.
const MEMORY: f64 = 30.0;
/// Nothing is said before measuring for this many seconds.
const ENOUGH: f64 = 3.0;
/// Once measured, a piece counts at most this many times what it should have
/// taken: the drive stopping for a while says nothing about the rest.
const HICCUP: f64 = 3.0;
/// What was said counts down by itself until it is off by more than this
/// part of what is left: otherwise it would go up and down all the time.
const SLACK: f64 = 0.1;

#[derive(Default)]
pub struct Remaining {
    total: Each,
    /// seconds spent on each kind, and what was done of it in them
    spent: Each,
    made: Each,
    last: Option<(f64, Each)>,
    /// when the work will be over, as last said
    end: f64,
}

impl Remaining {
    pub fn new(total: Work) -> Self {
        Self {
            total: total.each(),
            ..Self::default()
        }
    }

    /// The seconds left with `done` done at second `t`; None while they cannot
    /// be told.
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
        (left > 0.0).then(|| self.end - t)
    }

    /// What is done jumps before the next `at` (a file is left out): that is
    /// not to be taken for speed.
    pub fn jump(&mut self) {
        self.last = None;
    }

    fn measured(&self) -> f64 {
        sum(|k| self.spent[k])
    }

    /// `secs` took it from `before` to `done`. Nobody says how much of them
    /// went to each kind: they are shared out by what each should have taken.
    /// False if nothing new was done: that time goes with what comes next.
    fn measure(&mut self, secs: f64, done: Each, before: Each) -> bool {
        let pace = self.pace();
        let made = |k: usize| (done[k] - before[k]).max(0.0);
        let all = sum(|k| made(k) * pace[k]);
        if all == 0.0 {
            return false;
        }
        // the first step is no hiccup: what one takes can be far from the guess
        let new_step = made(STEPS) > 0.0 && self.spent[STEPS] == 0.0;
        let counted = if self.measured() >= ENOUGH && !new_step {
            secs.min(HICCUP * all)
        } else {
            secs
        };
        for (k, pace) in pace.iter().enumerate() {
            let share = made(k) * pace / all;
            // by the whole time, or a drive now far slower would be taken for one that hiccups
            let fade = (-share * secs.min(MEMORY) / MEMORY).exp();
            self.spent[k] = self.spent[k] * fade + share * counted;
            self.made[k] = self.made[k] * fade + made(k);
        }
        true
    }

    /// Seconds per unit of each kind; one not seen yet costs what is guessed
    /// from the others.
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
