// SPDX-License-Identifier: MIT
//! The cluster map, painted on images, with one image per row of cells so that
//! only the rows that change are drawn again. Each cell is one digit from the
//! engine's "map" and "progress" events: 0 free, 1 in use, 2 in pieces, 3
//! system, 4 reading, 5 writing. The warning and activity classes also have
//! their own shape, so that they do not depend on colour alone.

use crate::{AppWindow, Map, State, Theme, ThemeMode};
use slint::{ComponentHandle, Image, Model, ModelRc, Rgb8Pixel, Rgba8Pixel};
use slint::{SharedPixelBuffer, SharedString, Timer, TimerMode, VecModel, Weak};
use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::time::{Duration, Instant};

type Rgb = [u8; 3];

/// The --map-* colours of web/css/tokens.css, by the constants below.
const LIGHT: [Rgb; 9] = [
    [0xE9, 0xE6, 0xE0],
    [0xD9, 0xD4, 0xCA],
    [0x3A, 0x37, 0x33],
    [0xDB, 0x45, 0x27],
    [0x8A, 0x83, 0x78],
    [0xA8, 0x6F, 0x00],
    [0x22, 0xA0, 0x61],
    [0x1B, 0x6F, 0x44],
    [0x8E, 0x87, 0x7B],
];
const DARK: [Rgb; 9] = [
    [0x19, 0x18, 0x16],
    [0x2A, 0x28, 0x25],
    [0x6E, 0x67, 0x5D],
    [0xFF, 0x7A, 0x5C],
    [0x83, 0x7B, 0x70],
    [0xFF, 0xC9, 0x4D],
    [0x6E, 0xE0, 0xA6],
    [0x52, 0xC4, 0x8C],
    [0x75, 0x6E, 0x64],
];
const WELL: usize = 0;
const FREE: usize = 1;
const USED: usize = 2;
const FRAG: usize = 3;
const SYS: usize = 4;
const READ: usize = 5;
const WRITE: usize = 6;
const TARGET: usize = 7;
const EDGE: usize = 8;

/// The shapes a cell is made of.
#[derive(Clone, Copy)]
enum Shape {
    Full,
    /// a cell split in two
    Halves,
    /// the hatching
    Hatch,
    /// the part that makes it hollow
    Hole,
}
const SHAPES: usize = 4;

/// What each class of cell is painted with, bottom first.
const CLASSES: [&[(Shape, usize)]; 6] = [
    &[(Shape::Full, FREE)],
    &[(Shape::Full, USED)],
    &[(Shape::Halves, FRAG)],
    &[(Shape::Full, SYS), (Shape::Hatch, WELL)],
    &[(Shape::Full, READ), (Shape::Hole, WELL)],
    &[(Shape::Full, WRITE)],
];
/// How much of the target colour covers the other gaps where the file fits. A
/// light page needs more for them to stand out (3:1).
const MARK_ALPHA: [f64; 2] = [0.7, 0.45];
/// How much the front of the reading sweep lights up a cell.
const SCAN_ALPHA: [f64; 2] = [0.45, 0.7];
/// How much of the occupied cells is still visible while a gap is chosen. On a
/// big drive the gaps are specks among thousands of cells, and they have to
/// stand out. A dark page needs a higher value, or the occupied cells look like
/// free ones.
const ASIDE: [f64; 2] = [0.2, 0.35];

/// How long a cell takes to change, and how long a change of the whole map
/// takes to cross it (ms).
const CHANGE: f64 = 260.;
const SWEEP: f64 = 460.;
/// Duration of one pass of the reading sweep and of one beat of a cell at work
/// (ms).
const SCAN: f64 = 1500.;
const BEAT: f64 = 900.;
/// Number of beats that draw attention to the place of the file when it
/// changes.
const CALLS: f64 = 2.;
/// A reading shorter than this does not dim the map, because it would only
/// flash.
const PATIENCE: f64 = 150.;
/// How long the reading sweep takes to disappear once the drive is read (ms).
const LEAVE: f64 = 150.;
/// Limits for the columns. With fewer, a map of few cells would have huge ones,
/// and with more, the cells would be too small.
const COLS: [usize; 2] = [48, 128];

fn ease_out(v: f64) -> f64 {
    1. - (1. - v).powi(3)
}

/// Progress, from 0 to 1, of a fade that starts at `start`.
fn since(start: f64, now: f64) -> f64 {
    ease_out(((now - start) / CHANGE).clamp(0., 1.))
}

/// How much of pixel (px, py) is covered by a box with rounded corners.
fn cover(px: usize, py: usize, [x, y, w, h]: [f64; 4], r: f64) -> f64 {
    let r = r.min(w / 2.).min(h / 2.);
    let dx = (px as f64 + 0.5 - x - w / 2.).abs() - w / 2. + r;
    let dy = (py as f64 + 0.5 - y - h / 2.).abs() - h / 2. + r;
    let far = dx.max(0.).hypot(dy.max(0.)) + dx.max(dy).min(0.) - r;
    (0.5 - far).clamp(0., 1.)
}

/// How much of each pixel `shape` covers in a cell `side` pixels wide. The cell
/// is drawn `inset` pixels in on each side. `dpr` is the number of pixels per
/// unit on the screen.
fn mask(shape: Shape, side: usize, inset: f64, dpr: f64) -> Vec<u8> {
    let s = side as f64 - 2. * inset;
    let u = s / 8.;
    let r = u * 1.4;
    // sizes that are whole units on the screen, or at least one
    let units = |v: f64| v * dpr;
    let mut out = Vec::with_capacity(side * side);
    for i in 0..side * side {
        let (x, y) = (i % side, i / side);
        let boxed = |b: [f64; 4], r: f64| cover(x, y, b, r);
        out.push(match shape {
            Shape::Full => boxed([inset, inset, s, s], r),
            Shape::Halves => {
                // closer to each other than to the next cell, so that they look
                // like two halves of the same one, and on whole pixels, so that
                // they are not blurred
                let gap = (s * 0.11).round().max(1.);
                let h = ((s - gap) / 2.).floor().max(1.);
                let rest = s - h - gap;
                boxed([inset, inset, h, s], r / 2.)
                    + boxed([inset + h + gap, inset, rest, s], r / 2.)
            }
            Shape::Hatch => {
                let wide = units(1.).max(u * 1.2);
                let step = u * 3.2;
                // distance to the nearest line. The lines go up to the right
                // from the bottom left corner
                let d = (x as f64 + y as f64 + 1. - 2. * inset - s).rem_euclid(step);
                let far = d.min(step - d) / 2f64.sqrt();
                (wide / 2. + 0.5 - far).clamp(0., 1.) * boxed([inset, inset, s, s], 0.)
            }
            Shape::Hole => {
                let b = units(1.5).max(u * 2.2);
                boxed([inset + b, inset + b, s - 2. * b, s - 2. * b], r / 2.)
            }
        });
    }
    out.into_iter().map(|c| (c * 255.).round() as u8).collect()
}

/// `alpha` (0 to 256) of colour `c` over `px`.
fn over(px: &mut Rgb8Pixel, c: Rgb, alpha: u32) {
    let mix = |a: u8, b: u8| ((a as u32 * (256 - alpha) + b as u32 * alpha + 128) >> 8) as u8;
    *px = Rgb8Pixel::new(mix(px.r, c[0]), mix(px.g, c[1]), mix(px.b, c[2]));
}

/// The masks of the cells of one size. A cell that appears grows by up to a
/// quarter of its side. Steps of a quarter of a pixel are as fine as the eye
/// can see, and few enough to keep them all.
#[derive(Default)]
struct Masks {
    side: usize,
    dpr: f64,
    made: Vec<Option<Vec<u8>>>,
}
impl Masks {
    fn new(side: usize, dpr: f64) -> Self {
        let made = vec![None; SHAPES * (side + 1)];
        Self { side, dpr, made }
    }
    /// `inset`, in quarters of a pixel.
    fn get(&mut self, shape: Shape, inset: usize) -> &[u8] {
        let (side, dpr) = (self.side, self.dpr);
        self.made[shape as usize * (side + 1) + inset]
            .get_or_insert_with(|| mask(shape, side, inset as f64 / 4., dpr))
    }
}

type Pixels = SharedPixelBuffer<Rgb8Pixel>;

/// A row of cells.
struct Row {
    wide: usize,
    high: usize,
    /// The window keeps the image it shows, and painting on that one would copy
    /// it in every frame, so two images take turns. The second is not created
    /// until something moves.
    images: [Option<Pixels>; 2],
    shown: usize,
    /// what joins the cells of a target into one block: x, y, width, height and
    /// whether it was there before the last change
    joins: Vec<([usize; 4], bool)>,
}

/// Progress, from 0 to 1, of the fades that cross the whole map in a frame.
struct Levels {
    shown: f64,
    /// the marks, or the ones that are disappearing
    marks: f64,
    /// how visible the cells that are not free still are
    rest: f64,
}

#[derive(Clone, Default, PartialEq)]
pub struct Shown {
    pub cells: Vec<u8>,
    /// first and last cell of each stretch where a file goes (copy)
    pub targets: Vec<(usize, usize)>,
    /// cells to mark: 1 (copy: the gaps where the file fits)
    pub marks: Option<Vec<u8>>,
    /// the drive is being read, so a sweep crosses the map over the previous
    /// cells
    pub scan: bool,
    /// work in progress: a cell changes when the drive does, never later in a
    /// sweep
    pub live: bool,
}

/// A map. A cell that changes fades from the old class to the new one, and a
/// change of many cells crosses the map from corner to corner. While a drive is
/// worked on, the cells change at once and only the moving ones are painted,
/// because this runs next to the engine for hours. Times are in ms.
struct MapView {
    cols: usize,
    shown: Shown,
    motion: bool,
    dark: bool,
    /// the previous class of each cell, and when its change starts
    was: Vec<u8>,
    start: Vec<f64>,
    /// how long the last change takes to cross the map
    spread: f64,
    /// in how many images of its row (0 to 2) the cell is not yet at rest
    moving: Vec<u8>,
    targets_start: f64,
    /// the ones that were already there, which stay as they are
    kept: Vec<(usize, usize)>,
    /// the targets have not been painted at rest yet
    targets_moving: bool,
    /// when the rest of the map started to dim because a gap is being chosen or
    /// the drive is being read again
    aside: bool,
    aside_start: f64,
    /// how dimmed it was at that moment, 0 to 1
    aside_from: f64,
    marks_start: f64,
    /// the previous marks, while they disappear
    unmarked: Option<Vec<u8>>,
    /// the map has not been painted at rest yet after one of the two
    turning: bool,
    scan_start: f64,
    scan_end: f64,
    /// width on the screen, and pixels per unit of it
    width: f64,
    dpr: f64,
    /// pixels from one cell to the next, and the pixels left over on the left.
    /// They are all whole numbers, because otherwise some cells would be closer
    /// to each other than the rest
    pitch: usize,
    left: usize,
    masks: Masks,
    rows: Vec<Row>,
    /// cells painted so far (tests)
    painted: usize,
}

impl Shown {
    /// A gap is being chosen, so only the gaps matter.
    pub fn choosing(&self) -> bool {
        !self.live && (self.marks.is_some() || !self.targets.is_empty())
    }
}

impl MapView {
    fn new(cols: usize, cells: Vec<u8>) -> Self {
        Self {
            cols,
            was: vec![],
            start: vec![],
            spread: 0.,
            moving: vec![],
            shown: Shown {
                cells,
                ..Default::default()
            },
            motion: false,
            dark: false,
            targets_start: f64::NEG_INFINITY,
            kept: vec![],
            targets_moving: false,
            aside: false,
            aside_start: f64::NEG_INFINITY,
            aside_from: 0.,
            marks_start: f64::NEG_INFINITY,
            unmarked: None,
            turning: false,
            scan_start: 0.,
            scan_end: f64::NEG_INFINITY,
            width: 0.,
            dpr: 1.,
            pitch: 1,
            left: 0,
            masks: Masks::default(),
            rows: vec![],
            painted: 0,
        }
    }

    fn set(&mut self, now: f64, mut new: Shown, motion: bool) {
        let n = new.cells.len();
        let mut old = std::mem::take(&mut self.shown);
        // more than the cells changed, so everything is painted again
        let mut all = self.rows.is_empty() || !motion;
        if old.cells.len() != n {
            old.cells = vec![0; n];
            all = true;
        }
        if self.start.len() != n {
            self.was = vec![0; n];
            self.start = vec![-CHANGE; n];
            self.moving = vec![0; n];
        }
        if motion {
            let changed = |i: &usize| new.cells[*i] != old.cells[*i];
            let many = (0..n).filter(changed).count() > n / 20;
            self.spread = if many && !new.live { SWEEP } else { 0. };
            for i in (0..n).filter(changed) {
                self.was[i] = old.cells[i];
                self.start[i] = now + self.spread * self.along(i, n);
                // until it is painted, because a hidden window has no frames
                // and the change may be over by the next one
                self.moving[i] = 2;
            }
        } else {
            self.start.fill(-CHANGE);
            self.moving.fill(0);
        }
        let start = if motion { now } else { f64::NEG_INFINITY };
        if new.targets != old.targets {
            self.targets_start = start;
            self.targets_moving = true;
            self.kept = old.targets.clone();
            all = true;
        }
        if new.marks != old.marks {
            self.marks_start = start;
            self.turning = true;
            self.unmarked = old.marks.take().filter(|_| new.marks.is_none());
        }
        let aside = new.scan && !new.live || new.choosing();
        if aside != self.aside {
            self.aside_from = self.stands_aside(now);
            let wait = if new.scan { PATIENCE } else { 0. };
            (self.aside, self.aside_start) = (aside, start + wait);
            self.turning = true;
        }
        if new.scan && !old.scan {
            self.scan_start = now;
        }
        if old.scan && !new.scan {
            self.scan_end = start;
        }
        std::mem::swap(&mut self.shown, &mut new);
        self.motion = motion;
        if all {
            self.fit(self.width, self.dpr, self.dark);
        }
    }

    /// How dimmed the map is, from 0 to 1.
    fn stands_aside(&self, now: f64) -> f64 {
        let to = if self.aside { 1. } else { 0. };
        self.aside_from + (to - self.aside_from) * since(self.aside_start, now)
    }

    /// The number of columns that gives the largest cells within `room`, the
    /// height available for the map, and leaves the least space at the sides.
    fn columns(&self, width: f64, room: f64, dpr: f64) -> usize {
        let (wide, room) = ((width * dpr) as usize, (room * dpr) as usize);
        let n = self.shown.cells.len();
        let [few, many] = COLS;
        let fit = |cols: &usize| n.div_ceil(*cols) * (wide / cols) <= room;
        let cols = (few..many).find(fit).unwrap_or(many);
        (wide / (wide / cols).max(1)).clamp(cols, many)
    }

    /// Changes the number of columns. A change that is crossing the map
    /// continues across the new ones.
    fn lay(&mut self, cols: usize) {
        let n = self.shown.cells.len();
        let old: Vec<_> = (0..n).map(|i| self.along(i, n)).collect();
        self.cols = cols;
        for (i, old) in old.into_iter().enumerate() {
            if self.moving.get(i).is_some_and(|m| *m > 0) {
                self.start[i] += self.spread * (self.along(i, n) - old);
            }
        }
    }

    /// Fits the images to a width, a scale and a theme. Everything is painted
    /// again.
    fn fit(&mut self, width: f64, dpr: f64, dark: bool) {
        (self.width, self.dpr, self.dark) = (width, dpr, dark);
        if width <= 0. {
            return;
        }
        // at least one pixel per column, because a tiled window can be that
        // narrow
        let wide = ((width * dpr).round() as usize).max(self.cols);
        self.pitch = (wide / self.cols).max(1);
        let gap = (self.pitch as f64 * 0.18).max(1.5 * dpr).round() as usize;
        let side = self.pitch.saturating_sub(gap).max(1);
        self.left = (wide + self.pitch - side).saturating_sub(self.pitch * self.cols) / 2;
        if self.masks.side != side || self.masks.dpr != dpr {
            self.masks = Masks::new(side, dpr);
        }
        let n = self.shown.cells.len().div_ceil(self.cols).max(1);
        self.rows = (0..n)
            .map(|_| Row {
                wide,
                high: self.pitch,
                images: [None, None],
                shown: 1,
                joins: vec![],
            })
            .collect();
        let mut last = None;
        for (a, b) in self.shown.targets.clone() {
            // two targets that share a cell are still two
            let from = if last == Some(a) { a + 1 } else { a };
            self.join(from, b, self.kept.contains(&(a, b)));
            last = Some(b);
        }
    }

    /// The first pixel of column `c`.
    fn px(&self, c: usize) -> usize {
        self.left + c * self.pitch
    }

    /// Position of cell i along the diagonal, from 0 to 1.
    fn along(&self, i: usize, n: usize) -> f64 {
        ((i % self.cols) as f64 / self.cols as f64 + i as f64 / n as f64) / 2.
    }

    /// The reading sweep, a band that lights up and fades behind its front.
    fn lit(&self, i: usize, now: f64) -> f64 {
        let left = 1. - ((now - self.scan_end) / LEAVE).clamp(0., 1.);
        let left = if self.shown.scan { 1. } else { left };
        if left == 0. || !self.motion {
            return 0.;
        }
        let front = (now - self.scan_start).rem_euclid(SCAN) / SCAN * 1.4;
        let behind = front - self.along(i, self.shown.cells.len());
        if (0. ..0.3).contains(&behind) {
            (1. - behind / 0.3) * SCAN_ALPHA[self.dark as usize] * left
        } else {
            0.
        }
    }

    fn beats(&self, i: usize) -> bool {
        self.motion && self.shown.cells[i] >= 4
    }

    /// Something is still moving, so another frame is needed.
    fn moves(&self) -> bool {
        self.targets_moving
            || self.turning
            || self.shown.scan && self.motion
            || self.moving.iter().any(|m| *m > 0)
            || self.motion && self.shown.cells.iter().any(|c| *c >= 4)
    }

    /// Paints what is pending. `each` receives the images that changed.
    fn frame(&mut self, now: f64, mut each: impl FnMut(usize, &Pixels)) {
        if self.width <= 0. {
            return;
        }
        // two beats, so that one cell among thousands is seen
        let beats = (now - self.targets_start) / BEAT;
        let calls = beats < CALLS;
        let fading = std::mem::replace(&mut self.targets_moving, calls);
        let shown = if calls {
            // never faint, because the frame closes in on it meanwhile
            since(self.targets_start, now) * (0.85 + 0.15 * (beats * std::f64::consts::TAU).cos())
        } else {
            1.
        };
        let marks = since(self.marks_start, now);
        let turns = since(self.aside_start, now) < 1. || marks < 1.;
        let turning = std::mem::replace(&mut self.turning, turns);
        if marks == 1. {
            self.unmarked = None;
        }
        let going = self.unmarked.is_some();
        let levels = Levels {
            shown,
            marks: if going { 1. - marks } else { marks },
            rest: 1. - self.stands_aside(now) * (1. - ASIDE[self.dark as usize]),
        };
        let n = self.shown.cells.len();
        for r in 0..self.rows.len() {
            let cells = r * self.cols..((r + 1) * self.cols).min(n);
            let any = cells.clone().any(|i| self.stirs(i, now));
            // a target spans several cells, so the whole row is painted with it
            let touches = |&(a, b): &(usize, usize)| a < cells.end && b >= cells.start;
            let joined = (any || fading) && self.shown.targets.iter().any(touches);
            let row = &mut self.rows[r];
            if !any && !joined && !turning && row.images[row.shown].is_some() {
                continue;
            }
            let (wide, high) = (row.wide, row.high);
            let last = row.shown;
            row.shown = 1 - last;
            let old = row.images[row.shown].take();
            let old = old.or_else(|| row.images[last].clone());
            let whole = joined || turning || old.is_none();
            if turning && !turns {
                row.images[last] = None; // painted before the end
            }
            let mut image = old.unwrap_or_else(|| Pixels::new(wide as u32, high as u32));
            let px = image.make_mut_slice();
            let col = if self.dark { &DARK } else { &LIGHT };
            if whole {
                px.fill(col[WELL].into());
            }
            for i in cells {
                if whole || self.stirs(i, now) {
                    self.cell(i, now, &levels, px, wide);
                }
            }
            let row = &mut self.rows[r];
            for &([x, y, w, h], kept) in row.joins.iter().filter(|_| whole) {
                let shown = if kept { 1. } else { shown };
                // it is painted over the same background as the cells, because
                // otherwise the middle would blink
                let marked = self.shown.marks.is_some() || self.unmarked.is_some();
                let under = if marked {
                    MARK_ALPHA[self.dark as usize] * levels.marks
                } else {
                    0.
                };
                for y in y..y + h {
                    for px in &mut px[y * wide + x..][..w] {
                        *px = col[FREE].into();
                        over(px, col[TARGET], (under * 256.) as u32);
                        over(px, col[TARGET], (shown * 256.) as u32);
                    }
                }
            }
            each(r, row.images[row.shown].insert(image));
        }
    }

    /// Whether cell i has to be painted in this frame.
    fn stirs(&self, i: usize, now: f64) -> bool {
        self.moving[i] > 0 || now - self.start[i] < CHANGE || self.beats(i) || self.lit(i, now) > 0.
    }

    /// Paints cell i on the image of its row, `wide` pixels across.
    fn cell(&mut self, i: usize, now: f64, l: &Levels, px: &mut [Rgb8Pixel], wide: usize) {
        self.painted += 1;
        let side = self.masks.side;
        let x = self.px(i % self.cols);
        let col = if self.dark { &DARK } else { &LIGHT };
        let t = ((now - self.start[i]) / CHANGE).clamp(0., 1.);
        let (beats, lit) = (self.beats(i), self.lit(i, now));
        // at rest it is painted once more, on the other image
        let still = self.moving[i].saturating_sub(1);
        self.moving[i] = if t < 1. || lit > 0. || beats {
            2
        } else {
            still
        };
        // these look the same whatever else a cell contains
        let holds = |&(a, b): &(usize, usize)| a <= i && i <= b;
        let target = self.shown.targets.iter().any(holds);
        let shown = if self.kept.iter().any(holds) {
            1.
        } else {
            l.shown
        };
        let marks = self.shown.marks.as_ref().or(self.unmarked.as_ref());
        let marked = (!target || shown < 1.) && marks.is_some_and(|m| m.get(i) == Some(&1));
        let cls = if target || marked && l.marks == 1. {
            0
        } else {
            self.shown.cells[i]
        };

        for y in 0..side {
            px[y * wide + x..][..side].fill(col[WELL].into());
        }
        let mut paint = |layers: &[(Shape, usize)], inset: usize, alpha: f64| {
            let alpha = (alpha * 256.).round() as u32;
            for &(shape, c) in layers {
                let mask = self.masks.get(shape, inset).chunks_exact(side);
                for (row, mask) in px.chunks_mut(wide).zip(mask) {
                    for (px, &m) in row[x..].iter_mut().zip(mask) {
                        if m > 0 {
                            over(px, col[c], (m as u32 * alpha).div_ceil(255));
                        }
                    }
                }
            }
        };
        // free cells are already discreet
        let rest = |cls: u8| if cls == 0 { 1. } else { l.rest };
        if t < 1. {
            let k = ease_out(t);
            let was = self.was[i];
            paint(CLASSES[was as usize], 0, (1. - k) * rest(was));
            paint(
                CLASSES[cls as usize],
                (side as f64 * (1. - k)) as usize,
                k * rest(cls),
            );
        } else if beats {
            let beat = (now - self.start[i] - CHANGE) / BEAT * std::f64::consts::TAU;
            paint(CLASSES[cls as usize], 0, 0.8 + 0.2 * beat.cos());
        } else {
            paint(CLASSES[cls as usize], 0, rest(cls));
        }
        if lit > 0. {
            paint(CLASSES[1], 0, lit);
        }
        if marked {
            paint(CLASSES[0], 0, l.marks);
            let much = MARK_ALPHA[self.dark as usize];
            paint(&[(Shape::Full, TARGET)], 0, much * l.marks);
        }
        if target {
            paint(&[(Shape::Full, TARGET)], 0, shown);
        }
    }

    /// Joins the cells from a to b into one block, so that files next to each
    /// other can be told apart.
    fn join(&mut self, a: usize, b: usize, kept: bool) {
        let (cols, side) = (self.cols, self.masks.side);
        for i in a..=b.min(self.shown.cells.len().saturating_sub(1)) {
            let (r, c) = (i / cols, i % cols);
            let (x, high) = (self.px(c), self.rows[r].high);
            let (right, below) = (i < b && c + 1 < cols, i + cols <= b);
            // from the middle of one cell to the middle of the next, covering
            // their corners
            let wide = if right { self.px(c + 1) - x } else { 0 };
            if right {
                self.rows[r]
                    .joins
                    .push(([x + side / 2, 0, wide, side], kept));
            }
            if below {
                let across = if right && i + cols < b { wide } else { side };
                self.rows[r]
                    .joins
                    .push(([x, side / 2, across, high - side / 2], kept));
                self.rows[r + 1]
                    .joins
                    .push(([x, 0, across, side / 2], kept));
            }
        }
    }
}

/// What a legend swatch shows: a cell class, the target or a marked cell.
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Swatch {
    Class(u8),
    Target,
    Mark,
}

/// A legend swatch, 10 units wide. With `aside`, it is drawn as the cells are
/// while a gap is chosen.
fn swatch(what: Swatch, aside: bool, dark: bool, dpr: f64) -> Image {
    let side = (10. * dpr).round() as usize;
    let col = if dark { &DARK } else { &LIGHT };
    let mut out = vec![[0f64; 4]; side * side]; // premultiplied
    let mut paint = |c: usize, alpha: f64, mask: &dyn Fn(usize, usize) -> f64| {
        for (i, px) in out.iter_mut().enumerate() {
            let a = mask(i % side, i / side) * alpha;
            for k in 0..4 {
                let v = if k < 3 { col[c][k] as f64 } else { 255. };
                px[k] = px[k] * (1. - a) + v * a;
            }
        }
    };
    let s = side as f64;
    let cell = |shape| {
        let m = mask(shape, side, 0., dpr);
        move |x: usize, y: usize| m[y * side + x] as f64 / 255.
    };
    let layers: &[_] = match what {
        Swatch::Class(c) => CLASSES[c as usize],
        Swatch::Target => &[],
        Swatch::Mark => CLASSES[0],
    };
    let aside = aside && !matches!(what, Swatch::Class(0) | Swatch::Mark);
    if aside {
        paint(WELL, 1., &cell(Shape::Full));
    }
    for &(shape, c) in layers {
        let rest = if aside { ASIDE[dark as usize] } else { 1. };
        paint(c, rest, &cell(shape));
    }
    if what == Swatch::Mark {
        paint(TARGET, MARK_ALPHA[dark as usize], &cell(Shape::Full));
    }
    if what == Swatch::Target {
        paint(TARGET, 1., &cell(Shape::Full));
    }
    if what == Swatch::Class(0) {
        // free cells have a rim, because a swatch on its own hardly shows on
        // the page
        paint(EDGE, 1., &|x, y| {
            let inner = [dpr, dpr, s - 2. * dpr, s - 2. * dpr];
            cover(x, y, [0., 0., s, s], 2. * dpr) - cover(x, y, inner, dpr)
        });
    }
    let px: Vec<Rgba8Pixel> = out
        .iter()
        .map(|p| {
            let [r, g, b, a] = p.map(|v| v.round() as u8);
            Rgba8Pixel::new(r, g, b, a)
        })
        .collect();
    let mut buf = SharedPixelBuffer::new(side as u32, side as u32);
    buf.make_mut_slice().copy_from_slice(&px);
    Image::from_rgba8_premultiplied(buf)
}

pub fn parse_cells(s: &str) -> Vec<u8> {
    s.bytes().map(|b| b.wrapping_sub(b'0').min(5)).collect()
}

/// The two small maps of "what XFDefrag does". They are an illustration, the
/// same on every computer (32 × 4 cells, fixed seed), and not data of a drive.
fn illustration() -> (Vec<u8>, Vec<u8>) {
    let mut s = 11u64;
    let mut r = move || {
        s = (s * 1664525 + 1013904223) % (1 << 32);
        s as f64 / 4294967296.
    };
    let mut before = vec![];
    while before.len() < 128 {
        let p = r();
        let (cls, len) = if p < 0.56 {
            (1, 3. + (r() * 14.).floor())
        } else if p < 0.76 {
            (0, 1. + (r() * 4.).floor())
        } else {
            (2, 2. + (r() * 6.).floor())
        };
        before.extend(std::iter::repeat_n(cls, len as usize));
    }
    before.truncate(128);
    let used = before.iter().filter(|c| **c != 0).count();
    let after = (0..128).map(|i| (i < used) as u8).collect();
    (before, after)
}

struct Panel {
    app: Weak<AppWindow>,
    t0: Instant,
    /// The map is kept from one screen to the next. The next one starts from
    /// what is painted, so only what changed on the drive moves.
    map: RefCell<MapView>,
    device: RefCell<String>,
    rows: Rc<VecModel<Image>>,
    demo: RefCell<[MapView; 2]>,
    /// the drive list, with the two small maps, is on the screen
    home: Cell<bool>,
    /// the small map has already gathered its pieces
    gathered: Cell<bool>,
    /// the screen has no map
    away: Cell<bool>,
    /// Whether the window has not drawn yet what was last painted. Until it
    /// does, another frame is wasted work. None if the window does not report
    /// it (tests).
    undrawn: Cell<Option<bool>>,
    /// when it was painted
    painted: Cell<f64>,
    gather: Timer,
    pick: RefCell<Box<dyn Fn(usize)>>,
    tell: RefCell<Box<dyn Fn(usize) -> SharedString>>,
}

/// The maps of the window.
#[derive(Clone)]
pub struct MapPanel(Rc<Panel>);

impl MapPanel {
    pub fn new(app: &AppWindow) -> Self {
        let small = || MapView::new(32, vec![]);
        let panel = Self(Rc::new(Panel {
            app: app.as_weak(),
            t0: Instant::now(),
            map: RefCell::new(MapView::new(64, vec![0; 2048])),
            device: RefCell::default(),
            rows: Rc::default(),
            demo: RefCell::new([small(), small()]),
            home: Cell::new(false),
            gathered: Cell::new(false),
            away: Cell::new(false),
            undrawn: Cell::new(None),
            painted: Cell::new(0.),
            gather: Timer::default(),
            pick: RefCell::new(Box::new(|_| {})),
            tell: RefCell::new(Box::new(|_| SharedString::default())),
        }));
        let g = app.global::<Map>();
        g.set_rows(ModelRc::from(panel.0.rows.clone()));
        let p = panel.clone();
        g.on_frame(move || {
            if !p.waits() {
                p.paint();
            }
        });
        let p = panel.clone();
        g.on_resized(move || p.refresh());
        let p = panel.clone();
        g.on_moved(move |x, y| {
            let over = p.marked(x, y);
            let (app, tell) = (p.app(), p.0.tell.borrow());
            let g = app.global::<Map>();
            g.set_pointer(over.is_some());
            g.set_hint(over.map_or(SharedString::default(), &*tell));
        });
        let p = panel.clone();
        g.on_clicked(move |x, y| {
            if let Some(i) = p.marked(x, y) {
                (p.0.pick.borrow())(i);
            }
        });
        panel
    }

    /// What a click on a marked cell does. It is only for the mouse, because
    /// the screen has buttons that do the same.
    pub fn on_pick(&self, f: impl Fn(usize) + 'static) {
        *self.0.pick.borrow_mut() = Box::new(f);
    }

    /// What the pointer over a marked cell shows.
    pub fn on_tell(&self, f: impl Fn(usize) -> SharedString + 'static) {
        *self.0.tell.borrow_mut() = Box::new(f);
    }

    /// Called when the window draws.
    pub fn drawn(&self) {
        self.0.undrawn.set(Some(false));
    }

    /// The last frame has not been drawn yet. This has a limit, because the map
    /// must not stop halfway if the window draws without reporting it.
    fn waits(&self) -> bool {
        self.0.undrawn.get() == Some(true) && self.now() - self.0.painted.get() < 100.
    }

    /// Shows a screen without a map.
    pub fn hide(&self) {
        self.0.home.set(false);
        self.0.away.set(true);
        self.0.gather.stop();
        let app = self.app();
        app.global::<Map>().set_moving(false);
        app.global::<Map>().set_spot(false);
    }

    /// Shows the map of `device`, or the drive list with its two small maps for
    /// None.
    pub fn show(&self, shown: Option<(&str, Shown)>) {
        let motion = self.motion();
        let back = self.0.away.replace(false);
        let Some((device, mut shown)) = shown else {
            if !self.0.home.replace(true) {
                self.demo(motion);
                // the first screen reported its width before anything was
                // listening
                self.refresh();
            }
            return;
        };
        self.0.home.set(false);
        self.0.gather.stop();
        if shown.cells.is_empty() {
            shown.cells = vec![0; 2048];
        }
        let mut map = self.0.map.borrow_mut();
        if *self.0.device.borrow() != device {
            *self.0.device.borrow_mut() = device.into();
            map.shown.cells.fill(0);
            map.start.fill(-CHANGE);
            map.rows.clear();
        } else if map.shown == shown && map.motion == motion && !back {
            return self.app().global::<Map>().set_moving(map.moves());
        }
        let live = shown.live;
        let other = map.shown.cells.len() != shown.cells.len();
        map.set(self.now(), shown, motion);
        drop(map);
        if other {
            self.refresh(); // the columns depend on the number of cells
        } else {
            self.frame_target(true);
        }
        // the engine sends events more often than the window draws
        let coming = live && self.app().global::<Map>().get_moving();
        if !coming || !self.waits() {
            self.paint();
        }
    }

    /// The second map starts in pieces and gathers them a moment after the
    /// screen appears. This happens only once, because later it would say
    /// "after" over the pieces.
    fn demo(&self, motion: bool) {
        let motion = !self.0.gathered.replace(true) && motion;
        let (before, after) = illustration();
        let cells = |c: &[u8]| Shown {
            cells: c.to_vec(),
            ..Default::default()
        };
        let [a, b] = &mut *self.0.demo.borrow_mut();
        a.set(self.now(), cells(&before), false);
        b.set(
            self.now(),
            cells(if motion { &before } else { &after }),
            false,
        );
        if motion {
            let p = Rc::downgrade(&self.0);
            let gather = move || {
                let Some(p) = p.upgrade().map(MapPanel) else {
                    return;
                };
                let motion = p.motion();
                p.0.demo.borrow_mut()[1].set(p.now(), cells(&after), motion);
                p.paint();
            };
            self.0
                .gather
                .start(TimerMode::SingleShot, Duration::from_millis(900), gather);
        }
    }

    /// The width, the scale or the theme changed, or the system asks for more
    /// or less motion.
    pub fn refresh(&self) {
        let app = self.app();
        let g = app.global::<Map>();
        let (dpr, dark, motion) = (
            app.window().scale_factor() as f64,
            self.dark(),
            self.motion(),
        );
        let fit = |map: &mut MapView, width: f32, cols: usize| {
            let width = width as f64;
            if (map.width, map.cols, map.dpr, map.dark) != (width, cols, dpr, dark) {
                map.lay(cols);
                map.fit(width, dpr, dark);
            }
            if map.motion && !motion {
                let shown = map.shown.clone();
                map.set(self.now(), shown, false);
            }
        };
        {
            let mut map = self.0.map.borrow_mut();
            let cols = map.columns(g.get_width() as f64, g.get_room() as f64, dpr);
            fit(&mut map, g.get_width(), cols);
            g.set_pitch((map.pitch as f64 / dpr) as f32);
        }
        self.frame_target(false);
        for map in &mut *self.0.demo.borrow_mut() {
            fit(map, g.get_demo_width(), 32);
        }
        self.paint();
    }

    /// Frames the place of the file, if there is one. With `goes`, the frame
    /// moves from the previous place to this one. What was under the pointer
    /// may no longer be available.
    fn frame_target(&self, goes: bool) {
        let app = self.app();
        let (g, map) = (app.global::<Map>(), self.0.map.borrow());
        if map.shown.marks.is_none() {
            g.set_pointer(false);
            g.set_hint(SharedString::default());
        }
        if let ([(a, b)], false) = (&map.shown.targets[..], map.rows.is_empty()) {
            let (a, b) = framed(map.cols, *a, *b);
            let (top, last) = (a / map.cols, b / map.cols);
            let (left, right) = match top == last {
                true => (a % map.cols, b % map.cols),
                false => (0, map.cols - 1),
            };
            let on_screen = |px: usize| (px as f64 / map.dpr) as f32;
            let side = map.masks.side;
            let (x, y) = (on_screen(map.px(left)), on_screen(top * map.pitch));
            let wide = on_screen(map.px(right) + side - map.px(left));
            let high = on_screen((last - top) * map.pitch + side);
            let was = (
                g.get_spot_x(),
                g.get_spot_y(),
                g.get_spot_width(),
                g.get_spot_height(),
            );
            if was != (x, y, wide, high) {
                g.set_spot_goes(goes && g.get_spot());
                g.set_spot_x(x);
                g.set_spot_y(y);
                g.set_spot_width(wide);
                g.set_spot_height(high);
            }
        }
        g.set_spot(map.shown.targets.len() == 1);
    }

    pub fn swatch(&self, what: Swatch, aside: bool) -> Image {
        let dpr = self.app().window().scale_factor() as f64;
        swatch(what, aside, self.dark(), dpr)
    }

    fn paint(&self) {
        if self.0.away.get() {
            return;
        }
        if self.0.undrawn.get().is_some() {
            self.0.undrawn.set(Some(true));
            self.0.painted.set(self.now());
        }
        let app = self.app();
        let g = app.global::<Map>();
        let now = self.now();
        if self.0.home.get() {
            let demo = &mut *self.0.demo.borrow_mut();
            for (k, map) in demo.iter_mut().enumerate() {
                let mut changed = false;
                map.frame(now, |_, _| changed = true);
                if changed {
                    let image = whole(&map.rows);
                    if k == 0 {
                        g.set_demo_before(image)
                    } else {
                        g.set_demo_after(image)
                    }
                }
            }
            return g.set_moving(demo.iter().any(MapView::moves));
        }
        let mut map = self.0.map.borrow_mut();
        let rows = &self.0.rows;
        if rows.row_count() != map.rows.len() {
            rows.set_vec(vec![Image::default(); map.rows.len()]);
        }
        map.frame(now, |r, buf| {
            rows.set_row_data(r, Image::from_rgb8(buf.clone()))
        });
        g.set_moving(map.moves());
    }

    /// The marked cell at a point of the map.
    fn marked(&self, x: f32, y: f32) -> Option<usize> {
        let map = self.0.map.borrow();
        // the space left over at the sides belongs to the cells next to it
        let at = |v: f32, left: usize| {
            ((v as f64 * map.dpr - left as f64) / map.pitch as f64).max(0.) as usize
        };
        if x < 0. || y < 0. {
            return None;
        }
        let i = at(y, 0) * map.cols + at(x, map.left).min(map.cols - 1);
        (map.shown.marks.as_ref()?.get(i) == Some(&1)).then_some(i)
    }

    fn app(&self) -> AppWindow {
        // INFALLIBLE: only the window's callbacks and timers, on its thread,
        // get here
        self.0.app.unwrap()
    }
    fn now(&self) -> f64 {
        self.0.t0.elapsed().as_secs_f64() * 1000.
    }
    fn motion(&self) -> bool {
        !self.app().global::<State>().get_reduced_motion()
    }
    fn dark(&self) -> bool {
        self.app().global::<Theme>().get_mode() == ThemeMode::Dark
    }
}

/// The rows of a small map as one image.
fn whole(rows: &[Row]) -> Image {
    let (wide, high) = (rows[0].wide, rows.iter().map(|r| r.high).sum::<usize>());
    let mut out = Pixels::new(wide as u32, high as u32);
    let mut left = out.make_mut_slice();
    for image in rows.iter().flat_map(|r| &r.images[r.shown]) {
        let (top, rest) = left.split_at_mut(image.as_slice().len());
        top.copy_from_slice(image.as_slice());
        left = rest;
    }
    Image::from_rgb8(out)
}

/// The cells to frame for a file from `a` to `b`. If it takes only a little of
/// two rows, both are not framed whole, only the longer of its two parts.
fn framed(cols: usize, a: usize, b: usize) -> (usize, usize) {
    let next = (a / cols + 1) * cols; // the first cell of the row below
    match b >= next && b - a < cols {
        true if b + 1 - next > next - a => (next, b),
        true => (a, next - 1),
        false => (a, b),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // A desktop that tiles its windows can leave the map with fewer pixels than
    // columns. The app crashed, even in the middle of the work.
    #[test]
    fn a_map_narrower_than_its_columns_is_painted_all_the_same() {
        for width in [1., 23., 44., 63., 70., 130.] {
            for dpr in [1., 1.25, 2.] {
                let mut b = bench(full());
                b.map.fit(width, dpr, false);
                b.set(full(), |s| {
                    s.targets = vec![(60, 200)];
                    s.marks = Some(vec![1; 2048]);
                });
                b.run(5000.);
                let paints = |map: &MapView| map.rows.iter().all(|r| r.wide >= map.cols);
                assert!(paints(&b.map), "{width} {dpr}");
            }
        }
    }

    // A file of 5 KB that went from the end of a row to the start of the next
    // was framed as two whole rows, 128 cells instead of 2.
    #[test]
    fn a_small_file_across_two_rows_does_not_frame_them_whole() {
        assert_eq!(framed(64, 62, 64), (62, 63));
        assert_eq!(framed(64, 63, 70), (64, 70));
        assert_eq!(framed(64, 10, 20), (10, 20));
        assert_eq!(framed(64, 60, 200), (60, 200));
    }

    /// A map 640 units wide. The test asks for its frames, 16 ms apart, only
    /// while something moves (as the window does).
    struct Bench {
        map: MapView,
        now: f64,
        frames: usize,
        /// the images painted again
        rows: std::collections::BTreeSet<usize>,
    }
    fn bench(from: Vec<u8>) -> Bench {
        let mut map = MapView::new(64, from);
        map.fit(640., 1., false);
        Bench {
            map,
            now: 0.,
            frames: 0,
            rows: Default::default(),
        }
    }
    impl Bench {
        fn set(&mut self, cells: Vec<u8>, with: impl Fn(&mut Shown)) {
            let mut shown = Shown {
                cells,
                ..Default::default()
            };
            with(&mut shown);
            self.map.set(self.now, shown, true);
            self.frame();
        }
        fn frame(&mut self) {
            self.frames += 1;
            let rows = &mut self.rows;
            self.map.frame(self.now, |r, _| _ = rows.insert(r));
        }
        /// Runs frames until none is needed, or for `ms`, and returns how many.
        fn run(&mut self, ms: f64) -> usize {
            let (before, end) = (self.frames, self.now + ms);
            while self.map.moves() && self.now < end {
                self.now += 16.;
                self.frame();
            }
            self.frames - before
        }
        fn pixels(&self, r: usize) -> Vec<[u8; 3]> {
            let row = &self.map.rows[r];
            let px = row.images[row.shown].as_ref().unwrap().as_slice().iter();
            px.map(|p| [p.r, p.g, p.b]).collect()
        }
        fn all(&self) -> Vec<Vec<[u8; 3]>> {
            (0..self.map.rows.len()).map(|r| self.pixels(r)).collect()
        }
        /// The middle of cell i.
        fn colour(&self, i: usize) -> Rgb {
            self.pixels(i / 64)[4 * 640 + i % 64 * 10 + 4]
        }
    }
    /// What `cells` look like at rest.
    fn rest(cells: Vec<u8>) -> Vec<Vec<[u8; 3]>> {
        let mut b = bench(vec![]);
        b.map.set(
            0.,
            Shown {
                cells,
                ..Default::default()
            },
            false,
        );
        b.frame();
        b.all()
    }
    fn full() -> Vec<u8> {
        vec![1; 2048]
    }
    fn full_but(i: usize, cls: u8) -> Vec<u8> {
        let mut c = full();
        c[i] = cls;
        c
    }

    #[test]
    fn a_map_at_rest_asks_for_no_frames_an_open_window_must_not_use_the_processor() {
        let mut b = bench(vec![]);
        b.set(full(), |_| ());
        b.run(5000.);
        assert!(!b.map.moves());
        assert_eq!(b.run(5000.), 0);
    }

    #[test]
    fn while_a_drive_is_worked_on_only_the_cells_that_change_are_painted() {
        let mut b = bench(full());
        b.set(full(), |_| ());
        b.run(5000.);
        (b.map.painted, b.frames) = (0, 0);
        b.rows.clear();
        b.set(full_but(10, 0), |_| ());
        b.run(5000.);
        assert_eq!(b.map.painted, b.frames, "one cell in each frame");
        assert_eq!(b.rows, [0].into(), "one image");
        assert!(!b.map.moves());
        assert!(
            b.all() == rest(full_but(10, 0)),
            "the cell was left half faded"
        );
    }

    #[test]
    fn a_cell_that_is_done_stays_so_in_both_images_of_its_row() {
        let mut b = bench(full());
        b.set(full(), |_| ());
        b.run(5000.);
        b.set(full_but(10, 0), |_| ());
        b.run(32.);
        b.now += 1000.; // a late frame, when the previous one is far from the end
        b.run(5000.);
        let mut cells = full_but(10, 0);
        cells[20] = 5;
        b.set(cells, |_| ());
        for _ in 0..4 {
            b.run(16.);
            assert_eq!(b.colour(10), LIGHT[FREE]);
        }
    }

    // Up to v1.6.9 the map was limited to 16 frames a second, to leave the
    // processor to the engine. Now a cell at work moves as smoothly as the
    // screen allows. The cost stays low because each frame paints only that
    // cell, and there are no frames once it is done.
    #[test]
    fn a_cell_at_work_beats_at_the_pace_of_the_screen_and_nothing_else_is_painted() {
        let mut b = bench(full());
        b.set(full_but(10, 5), |_| ());
        b.run(1000.);
        b.map.painted = 0;
        b.rows.clear();
        assert_eq!(b.run(1000.), 63, "every frame of a second");
        assert_eq!(b.map.painted, 63);
        assert_eq!(b.rows, [0].into());
        assert!(b.map.moves());
        b.set(full(), |_| ());
        b.run(5000.);
        assert!(!b.map.moves());
        assert_eq!(b.run(5000.), 0);
    }

    #[test]
    fn with_less_motion_asked_for_the_new_map_is_there_at_once() {
        let mut b = bench(vec![]);
        let shown = |scan| Shown {
            cells: full_but(10, 5),
            scan,
            ..Default::default()
        };
        b.map.set(0., shown(true), false);
        b.frame();
        assert!(!b.map.moves());
        b.map.painted = 0;
        b.map.set(0., shown(false), false);
        b.frame();
        assert_eq!(b.map.painted, 2048);
        assert_eq!(b.colour(9), LIGHT[USED]);
        assert_eq!(b.colour(10), LIGHT[WRITE]);
        assert!(!b.map.moves());
    }

    #[test]
    fn less_motion_asked_for_in_the_middle_of_a_change_ends_it() {
        let mut b = bench(vec![]);
        b.set(full(), |_| ());
        b.run(100.);
        assert!(b.map.moves());
        b.map.set(
            b.now,
            Shown {
                cells: full(),
                ..Default::default()
            },
            false,
        );
        b.frame();
        assert!(!b.map.moves());
        assert!(b.all() == rest(full()));
    }

    #[test]
    fn a_new_map_crosses_the_window_when_its_first_cells_are_there_the_last_have_not_started() {
        let mut b = bench(vec![]);
        b.set(full(), |_| ());
        b.run(300.);
        assert_eq!(b.colour(0), LIGHT[USED]);
        assert_eq!(b.colour(2047), LIGHT[FREE]);
    }

    #[test]
    fn while_a_drive_is_worked_on_a_big_change_shows_at_once() {
        // if it were late, it would seem to happen where nothing is being done
        let mut b = bench(vec![]);
        b.set(full(), |s| s.live = true);
        b.run(400.);
        assert!(!b.map.moves());
        assert!(b.all() == rest(full()));
    }

    #[test]
    fn while_the_drive_is_read_the_sweep_goes_on_and_it_ends_with_the_reading() {
        let mut b = bench(vec![]);
        b.set(vec![0; 2048], |s| s.scan = true);
        b.run(3000.);
        assert!(b.run(1000.) > 0);
        assert!(b.map.moves());
        b.set(full(), |_| ());
        b.run(5000.);
        assert!(!b.map.moves());
        assert!(b.all() == rest(full()));
    }

    #[test]
    fn a_drive_read_again_keeps_its_map_in_the_background_and_the_sweep_goes_over_it() {
        // with the previous map standing still, the app still looked as if it
        // had hung
        let mut b = bench(full());
        b.run(400.);
        b.set(full(), |s| s.scan = true);
        b.run(1000.);
        assert!(b.map.moves());
        let used = |b: &Bench| (0..64).filter(|i| b.colour(*i) == LIGHT[USED]).count();
        assert_eq!(used(&b), 0);
        b.set(full(), |_| ());
        b.run(5000.);
        assert!(!b.map.moves());
        assert!(b.all() == rest(full()));
    }

    #[test]
    fn a_cell_that_changed_while_the_window_was_hidden_is_painted_when_it_is_back() {
        let mut b = bench(full());
        b.set(full(), |s| s.live = true);
        b.run(5000.);
        let cells = full_but(10, 0);
        let live = true;
        b.map.set(
            b.now,
            Shown {
                cells,
                live,
                ..Default::default()
            },
            true,
        );
        b.now += 1000.; // no frames
        assert!(b.run(5000.) > 0);
        assert!(b.all() == rest(full_but(10, 0)));
    }

    // A blurred edge reveals an image that was stretched to the screen.
    #[test]
    fn cells_have_sharp_edges_at_every_scale() {
        for dpr in [1., 1.25, 1.5, 2.] {
            let mut b = bench(vec![]);
            b.map.fit(607., dpr, false);
            b.map.set(
                0.,
                Shown {
                    cells: full(),
                    ..Default::default()
                },
                false,
            );
            b.frame();
            let wide = (607. * dpr).round() as usize;
            for (r, row) in b.map.rows.iter().enumerate() {
                assert_eq!(row.wide, wide);
                let px = b.pixels(r);
                let across = &px[row.high / 2 * wide..][..wide];
                assert!(across
                    .iter()
                    .all(|p| [LIGHT[USED], LIGHT[WELL]].contains(p)));
                // and all the gaps are the same size, because otherwise the map
                // shows stripes
                let runs = across.chunk_by(|a, b| a == b).map(|run| run.len());
                let runs: Vec<_> = runs.collect();
                let inner = &runs[1..runs.len() - 1];
                assert_eq!(inner.len(), 127, "at {dpr}");
                assert!(inner.iter().step_by(2).all(|cell| *cell == inner[0]));
                assert!(inner.iter().skip(1).step_by(2).all(|gap| *gap == inner[1]));
                assert!(runs[0].abs_diff(runs[128]) <= 1, "in the middle");
            }
        }
    }

    #[test]
    fn the_cells_are_as_big_as_the_window_lets_them_and_the_map_is_seen_whole() {
        let map = MapView::new(64, full());
        for (width, room) in [(700., 370.), (1200., 420.), (1500., 310.), (520., 310.)] {
            for dpr in [1., 1.25, 2.] {
                let cols = map.columns(width, room, dpr);
                let pitch = (width * dpr) as usize / cols;
                let high = 2048usize.div_ceil(cols) * pitch;
                assert!(high as f64 <= room * dpr, "{high} for {room} at {dpr}");
                let left = (width * dpr) as usize - cols * pitch;
                assert!(left <= pitch, "{left} left over of {width} at {dpr}");
            }
        }
    }

    // When a change started before the window had its size, the map was cut in
    // two and the wave went in a different direction in each part.
    #[test]
    fn other_columns_in_the_middle_of_a_change_do_not_break_the_wave() {
        let mut b = bench(vec![]);
        b.set(full(), |_| ());
        b.map.lay(80);
        for (i, start) in b.map.start.iter().enumerate() {
            let want = SWEEP * b.map.along(i, 2048);
            assert!((start - want).abs() < 0.01, "cell {i}");
        }
    }

    // On a drive with little free space, each gap is smaller than a cell. Up to
    // v1.7.0 the chosen one stayed as pale as in the first frame of its fade.
    #[test]
    fn a_target_of_one_cell_is_seen() {
        let mut b = bench(full());
        b.set(full(), |s| s.targets = vec![(70, 70)]);
        b.run(5000.);
        assert_eq!(b.colour(70), LIGHT[TARGET]);
        b.set(full(), |s| s.targets = vec![(300, 300)]);
        b.run(5000.);
        assert_eq!(b.colour(300), LIGHT[TARGET]);
        assert!(!b.map.moves());
    }

    #[test]
    fn files_one_after_the_other_are_told_apart() {
        let mut b = bench(full());
        // the second starts in the cell where the first ends
        b.set(full(), |s| s.targets = vec![(10, 13), (13, 16)]);
        b.run(5000.);
        let between = |i: usize| b.pixels(0)[4 * 640 + b.map.px(i) - 1];
        assert_eq!(between(13), LIGHT[TARGET], "one file");
        assert_eq!(between(14), LIGHT[WELL], "two files");
        assert_eq!(between(15), LIGHT[TARGET], "one file");
    }

    // When a block does not end at the end of its row, a notch hung from its
    // end.
    #[test]
    fn a_block_ends_where_its_last_cell_does() {
        let mut b = bench(full());
        b.set(full(), |s| s.targets = vec![(5, 74)]);
        b.run(5000.);
        let below = b.map.px(11) - 1; // between the last cell and the next
        assert!((0..10).all(|y| b.pixels(1)[y * 640 + below] == LIGHT[WELL]));
    }

    // A card is read again in 30 ms, and the map went pale after it was over.
    #[test]
    fn a_reading_that_is_over_at_once_does_not_make_the_map_flash() {
        let mut b = bench(full());
        b.run(5000.);
        b.set(full(), |s| s.scan = true);
        b.run(60.);
        b.set(full(), |_| ());
        while b.map.moves() {
            assert!(b.map.stands_aside(b.now) < 0.01);
            b.run(16.);
        }
        assert!(b.all() == rest(full()));
    }

    #[test]
    fn a_map_half_way_aside_comes_back_from_there() {
        let mut b = bench(full());
        b.set(full(), |s| s.scan = true);
        b.run(PATIENCE + 80.);
        let half = b.map.stands_aside(b.now);
        assert!((0.1..0.9).contains(&half));
        b.set(full(), |_| ());
        assert!((b.map.stands_aside(b.now) - half).abs() < 0.01);
    }

    #[test]
    fn the_gaps_that_are_no_longer_offered_fade_with_the_rest() {
        let mut b = bench(full());
        b.set(full(), |s| s.marks = Some(vec![1; 2048]));
        b.run(5000.);
        let offered = b.colour(100);
        b.set(full(), |_| ());
        assert_eq!(b.colour(100), offered);
        b.run(5000.);
        assert!(b.all() == rest(full()));
    }

    // At a fifth, on a dark page, the cells in use looked free.
    #[test]
    fn while_a_gap_is_chosen_what_is_in_use_does_not_look_free() {
        for dark in [false, true] {
            let mut b = bench(full_but(100, 0));
            b.map.fit(640., 1., dark);
            b.set(full_but(100, 0), |s| s.targets = vec![(0, 0)]);
            b.run(5000.);
            let (used, free) = (b.colour(99), b.colour(100));
            let apart = (0..3).map(|k| used[k].abs_diff(free[k])).max();
            assert!(apart >= Some(12), "{used:?} {free:?}");
        }
    }

    // The block spans several images. If only one of them were painted, the
    // block would be cut, or part of it would stay behind when it moves on.
    #[test]
    fn a_target_is_one_block_across_its_rows_and_leaves_nothing_behind() {
        let mut b = bench(full());
        b.set(full(), |s| s.targets = vec![(70, 200)]);
        b.run(5000.);
        let edge = |b: &Bench, r: usize| b.pixels(r).contains(&LIGHT[TARGET]);
        assert_eq!(
            (0..6).map(|r| edge(&b, r)).collect::<Vec<_>>(),
            [false, true, true, true, false, false]
        );
        assert!(!b.map.moves());
        b.set(full(), |_| ());
        b.run(5000.);
        assert!(b.all() == rest(full()));
    }

    // With each file added to the queue, all the places turned white and came
    // back, as if the earlier ones had been lost.
    #[test]
    fn another_target_leaves_the_ones_there_as_they_are() {
        let marks = |s: &mut Shown| s.marks = Some((0..2048).map(|i| (i == 200) as u8).collect());
        let mut b = bench(full());
        b.set(full(), |s| {
            s.targets = vec![(70, 72)];
            marks(s);
        });
        b.run(5000.);
        let (there, marked) = (b.colour(71), b.colour(200));
        b.set(full(), |s| {
            s.targets = vec![(70, 72), (200, 200)];
            marks(s);
        });
        assert_eq!(b.colour(200), marked, "from the gap it was, not from blank");
        while b.map.moves() {
            assert_eq!(b.colour(71), there);
            b.run(16.);
        }
        assert_eq!(b.colour(200), there);
    }

    // What joins the cells was painted on an empty background, so the block
    // appeared with a white middle.
    #[test]
    fn a_target_comes_in_all_of_one_colour() {
        let mut b = bench(full());
        let marks = |s: &mut Shown| s.marks = Some(vec![1; 2048]);
        b.set(full(), marks);
        b.run(5000.);
        b.set(full(), |s| {
            marks(s);
            s.targets = vec![(70, 72)];
        });
        while b.map.moves() {
            // between cell 70 and cell 71, and the middle of 71
            assert_eq!(b.pixels(1)[4 * 640 + 70 % 64 * 10 + 9], b.colour(71));
            b.run(16.);
        }
    }

    // On a fragmented 1 TB drive the gaps are specks among 2,000 bright cells.
    #[test]
    fn while_a_gap_is_chosen_only_the_gaps_stand_out_and_then_all_is_as_it_was() {
        let cells = || [vec![2; 1024], vec![1; 1024]].concat();
        let mut b = bench(cells());
        let apart = |a: Rgb, b: Rgb| (0..3).map(|k| a[k].abs_diff(b[k]) as u32).sum::<u32>();
        b.set(cells(), |s| {
            s.targets = vec![(10, 10)];
            s.marks = Some((0..2048).map(|i| (i % 500 == 10) as u8).collect());
        });
        b.run(5000.);
        assert!(!b.map.moves());
        assert_eq!(
            b.colour(510),
            b.colour(1510),
            "a gap is a gap, whatever is next to it"
        );
        for i in [12, 1500] {
            let rest = apart(b.colour(i), LIGHT[WELL]);
            assert!(apart(b.colour(510), LIGHT[WELL]) > 2 * rest, "cell {i}");
        }
        b.set(cells(), |_| ());
        b.run(5000.);
        assert!(b.all() == rest(cells()));
        // on the other image of each row, too
        b.set(cells(), |s| s.scan = true);
        b.run(16.);
        b.set(cells(), |_| ());
        b.run(5000.);
        assert!(b.all() == rest(cells()));
    }

    #[test]
    fn the_illustration_gathers_the_same_cells_it_starts_with() {
        let (before, after) = illustration();
        assert_eq!((before.len(), after.len()), (128, 128));
        assert!(before.contains(&2));
        let used = |c: &[u8]| c.iter().filter(|c| **c != 0).count();
        assert_eq!(used(&before), used(&after));
        assert!(
            after[..used(&after)].iter().all(|c| *c == 1),
            "no gaps left"
        );
    }
}
