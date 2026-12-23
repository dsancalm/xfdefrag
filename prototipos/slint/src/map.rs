//! El mapa de bloques, pintado en una imagen: lo que hace gui/src/lib/map.ts en el canvas.
//! Solo se repintan las celdas que cambian; con el mapa quieto no se pide ningún cuadro.
use slint::{Rgba8Pixel, SharedPixelBuffer};
use std::time::{Duration, Instant};

const COLS: usize = 64;
const CHANGE: f32 = 0.26;
const BEAT: f32 = 0.9;
type Rgb = [u8; 3];

/// well, libre, en uso, en piezas, sistema, leyendo, escribiendo
const LIGHT: [Rgb; 7] = [[0xE9, 0xE6, 0xE0], [0xD9, 0xD4, 0xCA], [0x3A, 0x37, 0x33], [0xDB, 0x45, 0x27], [0x8A, 0x83, 0x78], [0xA8, 0x6F, 0], [0x22, 0xA0, 0x61]];
const DARK: [Rgb; 7] = [[0x19, 0x18, 0x16], [0x2A, 0x28, 0x25], [0x6E, 0x67, 0x5D], [0xFF, 0x7A, 0x5C], [0x83, 0x7B, 0x70], [0xFF, 0xC9, 0x4D], [0x6E, 0xE0, 0xA6]];

pub struct Map {
    pub cells: Vec<u8>,
    was: Vec<u8>,
    start: Vec<Option<Instant>>,
    buf: SharedPixelBuffer<Rgba8Pixel>,
    pitch: usize,
    tiles: Vec<Vec<Rgb>>,
}

/// Un cuadrado redondeado: cuánto cubre cada píxel (4 × 4 muestras).
fn cover(px: usize, py: usize, x: f32, y: f32, w: f32, h: f32, r: f32) -> f32 {
    let mut n = 0;
    for i in 0..16 {
        let (sx, sy) = (px as f32 + (i % 4) as f32 / 4. + 0.125, py as f32 + (i / 4) as f32 / 4. + 0.125);
        if sx < x || sy < y || sx > x + w || sy > y + h {
            continue;
        }
        let (dx, dy) = ((x + r - sx).max(sx - (x + w - r)).max(0.), (y + r - sy).max(sy - (y + h - r)).max(0.));
        n += (dx * dx + dy * dy <= r * r) as i32;
    }
    n as f32 / 16.
}
fn mix(a: Rgb, b: Rgb, k: f32) -> Rgb {
    std::array::from_fn(|i| (a[i] as f32 + (b[i] as f32 - a[i] as f32) * k) as u8)
}

impl Map {
    pub fn new() -> Self {
        Self { cells: vec![0; 2048], was: vec![0; 2048], start: vec![None; 2048], buf: SharedPixelBuffer::new(1, 1), pitch: 0, tiles: vec![] }
    }
    /// `width`: ancho en píxeles físicos.
    pub fn resize(&mut self, width: u32, dark: bool) {
        self.pitch = (width as usize / COLS).max(4);
        let (p, col) = (self.pitch, if dark { DARK } else { LIGHT });
        let s = (p as f32 * 0.82).round();
        let (u, r) = (s / 8., s / 8. * 1.4);
        self.tiles = (0..6)
            .map(|cls| {
                let mut t = vec![col[0]; p * p];
                for y in 0..p {
                    for x in 0..p {
                        let c = &mut t[y * p + x];
                        let full = cover(x, y, 0., 0., s, s, r);
                        *c = match cls {
                            2 => {
                                let gap = (u * 1.5).round().max(1.);
                                let h = (s - gap) / 2.;
                                mix(*c, col[3], cover(x, y, 0., 0., h, s, r / 2.) + cover(x, y, h + gap, 0., h, s, r / 2.))
                            }
                            3 => {
                                let d = (x as f32 + y as f32 + 1. - s).rem_euclid(u * 3.2);
                                mix(*c, if d < u * 1.7 { col[0] } else { col[4] }, full)
                            }
                            4 => {
                                let b = (u * 2.2).max(1.5);
                                mix(mix(*c, col[5], full), col[0], cover(x, y, b, b, s - 2. * b, s - 2. * b, r / 2.))
                            }
                            _ => mix(*c, col[[1, 2, 0, 0, 0, 6][cls]], full),
                        }
                    }
                }
                t
            })
            .collect();
        self.buf = SharedPixelBuffer::new((p * COLS) as u32, (p * self.cells.len().div_ceil(COLS)) as u32);
        for i in 0..self.cells.len() {
            self.start[i] = None;
            self.paint(i, 1., 1.);
        }
    }
    pub fn set(&mut self, cells: &str) {
        let now = Instant::now();
        for (i, c) in cells.bytes().map(|b| b - b'0').enumerate().take(self.cells.len()) {
            if self.cells[i] != c {
                self.was[i] = self.cells[i];
                self.cells[i] = c;
                self.start[i] = Some(now);
            }
        }
    }
    /// Pinta lo que se mueve; true si queda algo por mover.
    pub fn frame(&mut self) -> bool {
        let mut more = false;
        for i in 0..self.cells.len() {
            let Some(t0) = self.start[i] else { continue };
            let t = t0.elapsed().as_secs_f32();
            let k = 1. - (1. - (t / CHANGE).min(1.)).powi(3);
            let beats = self.cells[i] >= 4;
            let glow = if beats && t >= CHANGE { 0.8 + 0.2 * ((t - CHANGE) / BEAT * std::f32::consts::TAU).cos() } else { 1. };
            self.paint(i, k, glow);
            if t >= CHANGE && !beats {
                self.start[i] = None;
            } else {
                more = true;
            }
        }
        more
    }
    fn paint(&mut self, i: usize, k: f32, glow: f32) {
        let (p, w) = (self.pitch, self.buf.width() as usize);
        let (a, b, well) = (&self.tiles[self.was[i] as usize], &self.tiles[self.cells[i] as usize], self.tiles[0][p * p - 1]);
        let (x0, y0) = (i % COLS * p, i / COLS * p);
        let px = self.buf.make_mut_slice();
        for y in 0..p {
            for x in 0..p {
                let j = y * p + x;
                let c = mix(well, if k < 1. { mix(a[j], b[j], k) } else { b[j] }, glow);
                px[(y0 + y) * w + x0 + x] = Rgba8Pixel { r: c[0], g: c[1], b: c[2], a: 255 };
            }
        }
    }
    pub fn image(&self) -> slint::Image {
        slint::Image::from_rgba8(self.buf.clone())
    }
}
/// Entre cuadros, como PACE en map.ts.
pub const PACE: Duration = Duration::from_millis(60);
