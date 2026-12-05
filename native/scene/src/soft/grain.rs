//! The composite's noise on the CPU, as `postprocess.rs` draws it: AlexaGrain's film grain, its 1024 x 1024 tile baked
//! as GRAIN_BAKE_FS bakes it (half floats, as the GPU's target holds them) and read as COMPOSITE_FS reads it, and the
//! sensor's noise. The sRGB curves the noise is added through are read from tables, finer than a ten-thousandth of an
//! 8-bit step.

use super::{half, par, slots};
use crate::postprocess::{grain_uniforms, GRAIN_TILE};
use crate::settings::NativeSettings;

const TILE: usize = GRAIN_TILE as usize;

/// GLSL's hash, as the programs write it.
#[inline(always)]
pub fn hash(mut x: u32) -> u32 {
    x ^= x >> 16;
    x = x.wrapping_mul(0x7feb_352d);
    x ^= x >> 15;
    x = x.wrapping_mul(0x846c_a68b);
    x ^= x >> 16;
    x
}

/// sin and cos of an angle from 0 to 2 pi, to a few ten-millionths - finer than the GPU's own, and than the half floats
/// the tile is kept in: about pi, then the nearest quarter turn, then their series over the eighth of a turn left.
#[inline(always)]
fn sin_cos(angle: f32) -> (f32, f32) {
    use std::f32::consts::{FRAC_PI_2, PI};
    let x = angle - PI;
    let k = super::fastmath::round(x * (1.0 / FRAC_PI_2));
    let r = (x - k * FRAC_PI_2) as f64;
    let r2 = r * r;
    let s = r * (1.0 - r2 / 6.0 * (1.0 - r2 / 20.0 * (1.0 - r2 / 42.0 * (1.0 - r2 / 72.0))));
    let c = 1.0 - r2 / 2.0 * (1.0 - r2 / 12.0 * (1.0 - r2 / 30.0 * (1.0 - r2 / 56.0 * (1.0 - r2 / 90.0))));
    let (s, c) = (s as f32, c as f32);
    // The quarter turns, then the half turn taken off first.
    let (s, c) = match (k as i32).rem_euclid(4) {
        0 => (s, c),
        1 => (c, -s),
        2 => (-s, -c),
        _ => (-c, s),
    };
    (-s, -c)
}

/// An octave of GRAIN_BAKE_FS's noise: its turn, its cells across the tile, the reciprocal of its lattice's period,
/// c (a^2 + b^2), and its salt.
struct Octave {
    ab: [i32; 2],
    c: i32,
    inv_d: f64,
    salt: u32,
}

/// GRAIN_BAKE_FS's `wrap`: a lattice point into the tile's period. Its floor divisions by the multiplication with the
/// period's reciprocal, in doubles: exact for the lattice's whole numbers, which lie far within their precision.
#[inline(always)]
fn wrap(q: [i32; 2], o: &Octave) -> [i32; 2] {
    let (a, b, c) = (o.ab[0], o.ab[1], o.c);
    let kx = ((a * q[0] + b * q[1]) as f64 * o.inv_d).floor() as i32;
    let ky = ((a * q[1] - b * q[0]) as f64 * o.inv_d).floor() as i32;
    [q[0] - c * (a * kx - b * ky), q[1] - c * (b * kx + a * ky)]
}

/// GRAIN_BAKE_FS's `gnoise`.
#[inline(always)]
fn gnoise(t: [f32; 2], o: &Octave) -> f32 {
    let (a, b) = (o.ab[0] as f32, o.ab[1] as f32);
    let (tx, ty) = (t[0] * o.c as f32, t[1] * o.c as f32);
    let p = [a * tx - b * ty, b * tx + a * ty];
    let i = p.map(super::fastmath::floor);
    let f = [p[0] - i[0], p[1] - i[1]];
    let base = i.map(|v| v as i32);
    let u = f.map(|f| f * f * f * (f * (f * 6.0 - 15.0) + 10.0));
    let g: [f32; 4] = std::array::from_fn(|k| {
        let (dx, dy) = ((k & 1) as i32, (k >> 1) as i32);
        let w = wrap([base[0] + dx, base[1] + dy], o);
        let q = w.map(|v| (v + 65536) as u32);
        let angle = hash(q[0].wrapping_mul(0x8da6_b343) ^ hash(q[1].wrapping_mul(0xd816_3841) ^ o.salt)) as f32 * (6.283_185_3 / 4_294_967_296.0);
        let (s, co) = sin_cos(angle);
        co * (f[0] - dx as f32) + s * (f[1] - dy as f32)
    });
    let top = g[0] + (g[1] - g[0]) * u[0];
    let bottom = g[2] + (g[3] - g[2]) * u[0];
    top + (bottom - top) * u[1]
}

const TURNS: [[i32; 2]; 6] = [[3, 4], [5, 12], [8, 15], [4, 3], [12, 5], [15, 8]];

/// GRAIN_BAKE_FS's `fbm`'s octaves, from `size` sensor pixels down to one.
fn octaves(size: f32, salt: u32, scale: f32) -> Vec<Octave> {
    let mut out = Vec::new();
    let mut period = size;
    for o in 0..6 {
        if period < 1.0 {
            break;
        }
        let ab = TURNS[(o + (salt & 3) as usize) % 6];
        let s = ((ab[0] * ab[0] + ab[1] * ab[1]) as f32).sqrt();
        let c = (1024.0 * scale / period / s + 0.5).floor().max(1.0) as i32;
        let d = c * (ab[0] * ab[0] + ab[1] * ab[1]);
        out.push(Octave { ab, c, inv_d: 1.0 / d as f64, salt: salt.wrapping_add((o as u32).wrapping_mul(0x9e37_79b9)) });
        period *= 0.5;
    }
    out
}

/// The grain's tile at `scale` sensor pixels a screen pixel, rows bottom first: some 12 CPU-seconds of work. In the
/// `foreground` on the renderer's threads; otherwise in the background, on half as many threads of the lowest
/// priority, so that the frames go on.
fn bake(scale: f32, foreground: bool) -> Vec<[f32; 4]> {
    let noises = [(2.0, 0x51ed_270b), (6.5, 0x68e3_1da4), (4.0, 0xb529_7a4d), (8.0, 0x1b56_c4e9)].map(|(size, salt)| octaves(size, salt, scale));
    let mut tile = vec![[0.0f32; 4]; TILE * TILE];
    let rows = slots(&mut tile, TILE * 8);
    let task = |k: usize| {
        let band = rows[k].lock().unwrap().take().unwrap();
        for (j, row) in band.chunks_mut(TILE).enumerate() {
            let y = (k * 8 + j) as f32 + 0.5;
            for (x, out) in row.iter_mut().enumerate() {
                let mut n = [0.0f32; 4];
                for s in 0..4 {
                    let p = [(x as f32 + 0.5 + (s & 1) as f32 * 0.5 - 0.25) / 1024.0, (y + (s >> 1) as f32 * 0.5 - 0.25) / 1024.0];
                    for (n, octaves) in n.iter_mut().zip(&noises) {
                        *n += octaves.iter().map(|o| gnoise(p, o)).sum::<f32>();
                    }
                }
                *out = n.map(|v| half(v * 0.25));
            }
        }
    };
    if foreground {
        par(rows.len(), &task);
    } else {
        let next = std::sync::atomic::AtomicUsize::new(0);
        std::thread::scope(|scope| {
            for _ in 0..(super::threads() / 2).max(1) {
                scope.spawn(|| {
                    crate::cpu::lowest_priority();
                    loop {
                        let k = next.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                        if k >= rows.len() {
                            break;
                        }
                        task(k);
                    }
                });
            }
        });
    }
    drop(rows);
    tile
}

/// The tile as the composite reads it: each texel's grain, the four noises (half floats, as the GPU's target holds
/// them) mixed into the three channels' as COMPOSITE_FS mixes them - which, being linear in the noises, gives the two
/// reads' grain as the sum of theirs - before the amount. In rows and again in columns: a frame that turns the tile
/// reads it down its columns, which in the rows alone would leap 16 KB a pixel.
struct Tile {
    rows: Vec<[f32; 4]>,
    cols: Vec<[f32; 4]>,
}

impl Tile {
    fn new(texels: Vec<[f32; 4]>) -> Self {
        // gains (0.035 n.x + weights n.yzw), with the two reads' 1/sqrt(2) taken in.
        let (gains, weights) = ([1.6f32, 2.0, 3.0], [0.03f32, 0.01, 0.022]);
        let rows: Vec<[f32; 4]> = texels.iter().map(|n| {
            let g: [f32; 3] = std::array::from_fn(|k| gains[k] * (0.035 * n[0] + weights[k] * n[k + 1]) * 0.707_106_8);
            [g[0], g[1], g[2], 0.0]
        }).collect();
        // `grain_at` reads both unchecked, by this.
        assert!(rows.len() == TILE * TILE && TILE == 1024, "the grain's tile is 1024 x 1024");
        let mut cols = vec![[0.0f32; 4]; TILE * TILE];
        for (y, row) in rows.chunks(TILE).enumerate() {
            for (x, t) in row.iter().enumerate() {
                cols[x * TILE + y] = *t;
            }
        }
        Tile { rows, cols }
    }
}

// The sRGB curves' tables: into linear light along x from 0 to 16 (the composite's x reaches 16), and back along the
// square root of the light, from 0 to 32 (lights to 1024).
const TO_N: usize = 16384;
const TO_TOP: f32 = 16.0;
const FROM_N: usize = 16384;
const FROM_TOP: f32 = 32.0;

fn srgb_to_linear(x: f64) -> f64 {
    let x = x.max(0.0);
    if x >= 0.04045 {
        ((x + 0.055) / 1.055).powf(2.4)
    } else {
        x / 12.92
    }
}

fn linear_to_srgb(l: f64) -> f64 {
    if l >= 0.0031308 {
        1.055 * l.powf(1.0 / 2.4) - 0.055
    } else {
        l * 12.92
    }
}

#[inline(always)]
fn read(t: &[f32], s: f32) -> f32 {
    let i = (s as usize).min(t.len() - 2);
    let f = s - i as f32;
    t[i] + (t[i + 1] - t[i]) * f
}

pub struct Grain {
    /// The tile and the scale it was baked at, kept once baked; and the one being baked in the background for a new
    /// scale.
    tile: Option<(Tile, f32)>,
    pending: Option<(f32, std::thread::JoinHandle<Tile>)>,
    to_linear: Vec<f32>,
    to_srgb: Vec<f32>,
    /// The film grain's curves along the encoded light, as the to_linear table runs: the linear light, and each
    /// channel's response at the ISO's exposure, taken back by it; and the ISO's stops they were made for.
    curves: Vec<[f32; 4]>,
    curves_iso: Option<u32>,
}

// The camera's response curves' keys, a channel's: x, y and the slope at each.
const RESPONSE: [[[f32; 3]; 3]; 3] = [
    [[0.003, 0.137336, 1.0], [0.136245, 0.488903, 1.239727], [2.6263, 2.0, 0.45]],
    [[0.0, 0.135157, 1.0], [0.110608, 0.519154, 1.144214], [3.0228, 1.5, 0.4]],
    [[0.0, 0.128118, 1.0], [0.103234, 0.324876, 1.0], [1.7300, 0.8968, 0.7742]],
];

impl Default for Grain {
    fn default() -> Self {
        Grain {
            tile: None,
            pending: None,
            to_linear: (0..=TO_N).map(|i| srgb_to_linear(i as f64 * TO_TOP as f64 / TO_N as f64) as f32).collect(),
            to_srgb: (0..=FROM_N).map(|i| linear_to_srgb((i as f64 * FROM_TOP as f64 / FROM_N as f64).powi(2)) as f32).collect(),
            curves: Vec::new(),
            curves_iso: None,
        }
    }
}

/// What the composite adds its noise with this frame.
pub struct Frame<'a> {
    grain: &'a Grain,
    film: bool,
    /// The film grain's two reads' turns and places, the frame's own.
    reads: [u32; 2],
    amount: f32,
    /// The ISO's exposure, down and back up.
    down: f32,
    up: f32,
    frame: u32,
    read_noise: f32,
    shot: f32,
    chroma: f32,
    size: f32,
}

impl Grain {
    /// The noise for this frame, `frame` the frames drawn: None while it is off. The first tile is baked at once,
    /// which keeps a test's frames the same run after run; as the sensor's scale moves (grainSize, the window's width)
    /// the next is baked in the background, and the last one serves until it is ready.
    pub fn frame(&mut self, n: &NativeSettings, width: usize, frame: u32) -> Option<Frame<'_>> {
        let g = grain_uniforms(n, width as i32);
        let film = g.mode == 1;
        if n.noise_enabled != 0.0 && film {
            if self.pending.as_ref().is_some_and(|(_, h)| h.is_finished()) {
                let (scale, h) = self.pending.take().unwrap();
                if let Ok(tile) = h.join() {
                    self.tile = Some((tile, scale));
                }
            }
            match &self.tile {
                None => self.tile = Some((Tile::new(bake(g.scale, true)), g.scale)),
                Some((_, s)) if *s != g.scale && self.pending.is_none() => {
                    let scale = g.scale;
                    self.pending = std::thread::Builder::new().name("nagare-grain".into()).spawn(move || Tile::new(bake(scale, false))).ok().map(|h| (scale, h));
                }
                _ => {}
            }
        }
        if n.noise_enabled == 0.0 {
            return None;
        }
        if film && self.curves_iso != Some(g.iso_stops.to_bits()) {
            let (down, up) = (super::fastmath::exp2(-g.iso_stops), super::fastmath::exp2(g.iso_stops));
            self.curves = self
                .to_linear
                .iter()
                .map(|&lin| {
                    let r = RESPONSE.map(|[xs, ys, ms]| up * response(lin * down, xs, ys, ms));
                    [lin, r[0], r[1], r[2]]
                })
                .collect();
            self.curves_iso = Some(g.iso_stops.to_bits());
        }
        let h = hash(frame.wrapping_mul(0x2545_f491).wrapping_add(0x9e37_79b9));
        Some(Frame {
            grain: self,
            film,
            reads: [h, hash(h ^ 0x5bd1_e995)],
            amount: g.amount,
            down: super::fastmath::exp2(-g.iso_stops),
            up: super::fastmath::exp2(g.iso_stops),
            frame,
            read_noise: n.noise_read as f32,
            shot: n.noise_shot as f32,
            chroma: n.noise_chroma.clamp(0.0, 1.0) as f32,
            size: n.noise_size.round() as f32,
        })
    }

    #[inline(always)]
    fn to_linear(&self, x: f32) -> f32 {
        let x = x.max(0.0);
        if x < TO_TOP {
            read(&self.to_linear, x * (TO_N as f32 / TO_TOP))
        } else {
            srgb_to_linear(x as f64) as f32
        }
    }

    /// `to_srgb` across lanes, each at least 0: the same numbers.
    #[inline(always)]
    fn to_srgb_lanes(&self, v: super::Lanes) -> super::Lanes {
        let mut s = [0.0f32; super::LANES];
        let mut within = true;
        for l in 0..super::LANES {
            s[l] = v[l].sqrt();
            within &= s[l] < FROM_TOP;
        }
        if !within {
            return v.map(|v| self.to_srgb(v));
        }
        let t = &self.to_srgb;
        let last = (t.len() - 2) as i32;
        let (mut at, mut f) = ([0usize; super::LANES], [0.0f32; super::LANES]);
        for l in 0..super::LANES {
            let s = s[l] * (FROM_N as f32 / FROM_TOP);
            let i = (s as i32).min(last);
            at[l] = i as usize;
            f[l] = s - i as f32;
        }
        let mut out = [0.0f32; super::LANES];
        for l in 0..super::LANES {
            // SAFETY: at is at most the table's length less 2.
            let (a, b) = unsafe { (*t.get_unchecked(at[l]), *t.get_unchecked(at[l] + 1)) };
            out[l] = a + (b - a) * f[l];
        }
        out
    }

    #[inline(always)]
    fn to_srgb(&self, l: f32) -> f32 {
        let s = l.max(0.0).sqrt();
        if s < FROM_TOP {
            read(&self.to_srgb, s * (FROM_N as f32 / FROM_TOP))
        } else {
            linear_to_srgb(l as f64) as f32
        }
    }
}

/// COMPOSITE_FS's `response`, a channel's.
#[inline(always)]
fn response(x: f32, xs: [f32; 3], ys: [f32; 3], ms: [f32; 3]) -> f32 {
    if x <= xs[0] {
        return ys[0];
    }
    if x >= xs[2] {
        return ys[2] + ms[2] * (x - xs[2]);
    }
    let k = (x > xs[1]) as usize;
    let (x0, x1, y0, y1, m0, m1) = (xs[k], xs[k + 1], ys[k], ys[k + 1], ms[k], ms[k + 1]);
    let h = x1 - x0;
    let t = (x - x0) / h;
    let (t2, t3) = (t * t, t * t * t);
    (2.0 * t3 - 3.0 * t2 + 1.0) * y0 + (t3 - 2.0 * t2 + t) * h * m0 + (-2.0 * t3 + 3.0 * t2) * y1 + (t3 - t2) * h * m1
}

impl Frame<'_> {
    /// The pixel (`x`, `y`, from the bottom left)'s light with the noise added, as COMPOSITE_FS adds it.
    #[inline]
    pub fn apply(&self, c: [f32; 3], x: usize, y: usize) -> [f32; 3] {
        if self.film {
            self.film(c, x as i32, y as i32)
        } else {
            self.sensor(c, x, y)
        }
    }

    /// `apply` across lanes, the pixels (`x` and on, `y`): the same numbers.
    #[inline(always)]
    pub fn apply_lanes(&self, c: [super::Lanes; 3], x: usize, y: usize) -> [super::Lanes; 3] {
        let mut o = c;
        match (&self.grain.tile, self.film) {
            (Some((tile, _)), true) => {
                let mut grain = [[0.0f32; super::LANES]; 3];
                for l in 0..super::LANES {
                    let (px, py) = ((x + l) as i32, y as i32);
                    let (a, b) = (Self::grain_at(tile, self.reads[0], px, py), Self::grain_at(tile, self.reads[1], px, py));
                    for k in 0..3 {
                        grain[k][l] = (a[k] + b[k]) * self.amount;
                    }
                }
                // Within the tables, every lane at once, with no branch; past their end, a pixel at a time.
                let mut within = true;
                for c in &c {
                    for &v in c {
                        within &= v < TO_TOP;
                    }
                }
                let t = &self.grain.curves;
                let (last, scale) = ((t.len() - 2) as i32, TO_N as f32 / TO_TOP);
                for k in 0..3 {
                    let mut v = [0.0f32; super::LANES];
                    if within {
                        let (mut at, mut f) = ([0usize; super::LANES], [0.0f32; super::LANES]);
                        for l in 0..super::LANES {
                            let s = c[k][l].max(0.0) * scale;
                            let i = (s as i32).min(last);
                            at[l] = i as usize;
                            f[l] = s - i as f32;
                        }
                        for l in 0..super::LANES {
                            // SAFETY: at is at most the table's length less 2.
                            let (a, b) = unsafe { (t.get_unchecked(at[l]), t.get_unchecked(at[l] + 1)) };
                            let (lin, r) = (a[0] + (b[0] - a[0]) * f[l], a[k + 1] + (b[k + 1] - a[k + 1]) * f[l]);
                            v[l] = (lin + grain[k][l] * r).max(0.0);
                        }
                    } else {
                        for l in 0..super::LANES {
                            let (lin, r) = self.curves(c[k][l], k);
                            v[l] = (lin + grain[k][l] * r).max(0.0);
                        }
                    }
                    o[k] = self.grain.to_srgb_lanes(v);
                }
            }
            (None, true) => {}
            _ => {
                for l in 0..super::LANES {
                    let p = self.sensor([c[0][l], c[1][l], c[2][l]], x + l, y);
                    for k in 0..3 {
                        o[k][l] = p[k];
                    }
                }
            }
        }
        o
    }

    /// A texel of the tile for this pixel, read from a place and turned one of eight ways as `h` picks.
    #[inline(always)]
    fn grain_at(tile: &Tile, h: u32, x: i32, y: i32) -> [f32; 4] {
        let (mut qx, mut qy) = (x, y);
        let turned = h & 0x10_0000 != 0;
        if turned {
            (qx, qy) = (qy, qx);
        }
        if h & 0x20_0000 != 0 {
            qx = -1 - qx;
        }
        if h & 0x40_0000 != 0 {
            qy = -1 - qy;
        }
        let qx = (qx + (h & 1023) as i32) & 1023;
        let qy = (qy + ((h >> 10) & 1023) as i32) & 1023;
        let (a, b) = if turned { (qx, qy) } else { (qy, qx) };
        let tiles = if turned { &tile.cols } else { &tile.rows };
        // SAFETY: both are masked to 0..1024, and the tile is 1024 x 1024 (Tile::new).
        unsafe { *tiles.get_unchecked(a as usize * TILE + b as usize) }
    }

    fn film(&self, c: [f32; 3], x: i32, y: i32) -> [f32; 3] {
        let Some((tile, _)) = &self.grain.tile else {
            return c;
        };
        let (a, b) = (Self::grain_at(tile, self.reads[0], x, y), Self::grain_at(tile, self.reads[1], x, y));
        let grain: [f32; 3] = std::array::from_fn(|k| (a[k] + b[k]) * self.amount);
        std::array::from_fn(|k| {
            let (lin, r) = self.curves(c[k], k);
            self.grain.to_srgb((lin + grain[k] * r).max(0.0))
        })
    }

    /// A channel's linear light and its response at the ISO, from the curves; past their end, worked out in full.
    #[inline(always)]
    fn curves(&self, x: f32, k: usize) -> (f32, f32) {
        let x = x.max(0.0);
        if x < TO_TOP {
            let t = &self.grain.curves;
            let s = x * (TO_N as f32 / TO_TOP);
            let i = (s as usize).min(t.len() - 2);
            let f = s - i as f32;
            let (a, b) = (t[i], t[i + 1]);
            (a[0] + (b[0] - a[0]) * f, a[k + 1] + (b[k + 1] - a[k + 1]) * f)
        } else {
            let lin = srgb_to_linear(x as f64) as f32;
            let [xs, ys, ms] = RESPONSE[k];
            (lin, self.up * response(lin * self.down, xs, ys, ms))
        }
    }

    /// The sensor's noise: four standard normals for the pixel's cell this frame, by Box-Muller.
    fn sensor(&self, c: [f32; 3], x: usize, y: usize) -> [f32; 3] {
        let s = self.size.max(1.0);
        let cell = [((x as f32 + 0.5) / s) as u32, ((y as f32 + 0.5) / s) as u32];
        let h = hash(cell[0] ^ hash(cell[1] ^ hash(self.frame)));
        let unit = |h: u32| ((h >> 8) as f32 + 0.5) / 16_777_216.0;
        let (u1, u2, u3, u4) = (unit(h), unit(hash(h.wrapping_add(1))), unit(hash(h.wrapping_add(2))), unit(hash(h.wrapping_add(3))));
        let (r1, r2) = ((-2.0 * u1.ln()).sqrt(), (-2.0 * u3.ln()).sqrt());
        let tau = std::f32::consts::TAU;
        let n = [r1 * (tau * u2).cos(), r1 * (tau * u2).sin(), r2 * (tau * u4).cos(), r2 * (tau * u4).sin()];
        let ch = self.chroma;
        let norm = ((1.0 - ch) * (1.0 - ch) + ch * ch).sqrt();
        let lin = c.map(|v| self.grain.to_linear(v));
        std::array::from_fn(|k| {
            let grain = (n[3] * (1.0 - ch) + n[k] * ch) / norm;
            let sigma = (self.read_noise * self.read_noise + self.shot * self.shot * lin[k]).sqrt();
            self.grain.to_srgb((lin[k] + sigma * grain).max(0.0))
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The sRGB tables against the curves worked out in full, in steps of the 8-bit screen.
    #[test]
    fn tables_match_the_curves() {
        let g = Grain::default();
        let (mut to, mut from) = (0.0f64, 0.0f64);
        for i in 0..160_000 {
            let x = i as f32 * 1e-4;
            to = to.max((g.to_linear(x) as f64 - srgb_to_linear(x as f64)).abs() / srgb_to_linear(x as f64).max(1e-3));
            let l = (i as f32 * 1e-4).powi(2);
            from = from.max((g.to_srgb(l) as f64 - linear_to_srgb(l as f64)).abs() * 255.0);
        }
        // Relative into linear light, whose kink at 0.04045 the table rounds off by a few ten-millionths; in steps of
        // the screen back.
        assert!(to < 2e-4 && from < 0.01, "to linear {to} (relative), to sRGB {from} steps");
    }

    #[test]
    fn sin_cos_and_wrap_match() {
        let mut worst = 0.0f32;
        for i in 0..100_000 {
            let a = i as f32 * (6.283_185_3 / 100_000.0);
            let (s, c) = sin_cos(a);
            worst = worst.max((s - a.sin()).abs()).max((c - a.cos()).abs());
        }
        assert!(worst < 1e-6, "sin_cos {worst}");
        let floordiv = |x: i32, d: i32| if x >= 0 { x / d } else { -((-x + d - 1) / d) };
        for o in octaves(8.0, 0x1b56_c4e9, 3.1) {
            for qx in (-5000..60000).step_by(37) {
                for qy in [-7, 0, 13, 999, 31337] {
                    let (a, b) = (o.ab[0], o.ab[1]);
                    let d = o.c * (a * a + b * b);
                    let kx = floordiv(a * qx + b * qy, d);
                    let ky = floordiv(a * qy - b * qx, d);
                    let want = [qx - o.c * (a * kx - b * ky), qy - o.c * (b * kx + a * ky)];
                    assert_eq!(wrap([qx, qy], &o), want);
                }
            }
        }
    }

    /// The film grain's curves against the response worked out in full, in steps of the screen: the light with grain of
    /// up to a tenth (several times the strongest the knobs give) added through each, and taken back to sRGB.
    #[test]
    fn curves_match_the_response() {
        let n = NativeSettings::default();
        let mut g = Grain::default();
        let f = g.frame(&n, 1280, 1).unwrap();
        let mut worst = 0.0f64;
        for i in 0..160_000 {
            let x = i as f32 * 1e-4;
            for k in 0..3 {
                let (lin, r) = f.curves(x, k);
                let exact_lin = srgb_to_linear(x as f64);
                let [xs, ys, ms] = RESPONSE[k];
                let exact_r = f.up as f64 * response((exact_lin as f32) * f.down, xs, ys, ms) as f64;
                for grain in [-0.1, -0.01, 0.01, 0.1] {
                    let a = linear_to_srgb((lin as f64 + grain * r as f64).max(0.0));
                    let b = linear_to_srgb((exact_lin + grain * exact_r).max(0.0));
                    worst = worst.max((a - b).abs() * 255.0);
                }
            }
        }
        assert!(worst < 0.01, "worst {worst} steps");
    }

    #[test]
    #[ignore]
    fn apply_time() {
        let n = NativeSettings::default();
        let mut g = Grain::default();
        let f = g.frame(&n, 1280, 7).unwrap();
        let mut sum = 0.0;
        let t = std::time::Instant::now();
        for y in 0..720 {
            for x in 0..1280 {
                let v = (x as f32) * 0.0004;
                sum += f.apply([v, v * 0.8, v * 1.1], x, y)[1];
            }
        }
        let t1 = t.elapsed();
        let t = std::time::Instant::now();
        for y in 0..720 {
            for x in 0..1280 {
                let v = (x as f32) * 0.0004;
                sum += f.grain.to_srgb(f.grain.to_linear(v + y as f32 * 1e-6));
            }
        }
        let t2 = t.elapsed();
        let tile = &f.grain.tile.as_ref().unwrap().0;
        let t = std::time::Instant::now();
        for y in 0..720 {
            for x in 0..1280 {
                sum += Frame::grain_at(tile, f.reads[0], x, y)[1] + Frame::grain_at(tile, f.reads[1], x, y)[2];
            }
        }
        println!("apply {t1:?} per frame, curves alone {t2:?}, reads alone {:?} ({sum})", t.elapsed());
    }

    #[test]
    #[ignore]
    fn bake_time() {
        let t = std::time::Instant::now();
        let tile = bake(3424.0 / 1280.0 / 1.5, true);
        println!("bake {:?} ({})", t.elapsed(), tile[12345][0]);
    }
}
