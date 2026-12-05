//! The passes after the wave on the CPU, as `postprocess.rs` draws them: the composite (LinesController), the console's
//! glare chain (GlareSourcePre, the levels, Gaussian, AccGlare) and the display pass (ToneApplyDisplay), with the
//! native tonemappers and the highlights' desaturation. Each reads its textures as the GPU samples them - bilinearly,
//! clamped to the edge - and writes what the GPU's targets hold: 8 bits a channel, rounded, or half floats.

// The programs' constants as their text writes them, to be read against it.
#![allow(clippy::excessive_precision)]

use super::fastmath as fm;
use super::{half, lanes, par, slots, Buffers, Lanes, BAND, LANES};
use crate::postprocess::{self, Uniforms, GLARE_H, GLARE_W, LEVELS, NOISE_SIZE, PRE_H};
use crate::settings::NativeSettings;

/// The tonemappers' settings, as TONEMAPPERS reads its uniforms, and their per-channel pieces tabulated: the light's
/// way into linear light, x^2.2 times the gain, and its way back, y^(1/2.2) - or, where the curve too works on each
/// channel alone (Gran Turismo's and Hable's), all three in one. The tables run along the square root of their input,
/// which keeps the steep foot of the curves as fine as the rest; between their entries a channel is read linearly, to
/// within a ten-millionth or so, and past the first table's end it is worked out in full.
pub struct Tonemap {
    /// The knobs it was made for.
    pub key: Vec<u64>,
    lin: Vec<f32>,
    enc: Vec<f32>,
    whole: Option<Vec<f32>>,
    mode: i32,
    gain: f32,
    matched: f32,
    saturation: f32,
    agx_look: i32,
    gt: [f32; 6],
    hable_white: f32,
    reinhard_white: f32,
    lut: Option<(Vec<f32>, [f32; 4])>,
}

// The first table's square roots: 0 to 8 (lights of 0 to 64), 1024 entries to each.
const LIN_SCALE: f32 = 1024.0;
const LIN_TOP: f32 = 64.0;
const LIN_N: usize = 8 * 1024;
// The second's: 0 to 1, 4096 entries.
const ENC_N: usize = 4096;

/// Reads a table at its fractional index `s`, which lies within it.
#[inline(always)]
fn read(t: &[f32], s: f32) -> f32 {
    let i = (s as usize).min(t.len() - 2);
    let f = s - i as f32;
    t[i] + (t[i + 1] - t[i]) * f
}

/// `read` across lanes, each `s` at least 0: the same numbers.
#[inline(always)]
fn read_lanes(t: &[f32], s: Lanes) -> Lanes {
    let last = (t.len() - 2) as i32;
    let (mut at, mut f) = ([0usize; LANES], [0.0f32; LANES]);
    for l in 0..LANES {
        let i = (s[l] as i32).min(last);
        at[l] = i as usize;
        f[l] = s[l] - i as f32;
    }
    let mut out = [0.0f32; LANES];
    for l in 0..LANES {
        // SAFETY: at is at most the table's length less 2.
        let (a, b) = unsafe { (*t.get_unchecked(at[l]), *t.get_unchecked(at[l] + 1)) };
        out[l] = a + (b - a) * f[l];
    }
    out
}

impl Tonemap {
    /// The knobs a tonemapper is made for, to tell when it must be made again.
    pub fn key_of(n: &NativeSettings) -> Vec<u64> {
        [n.tonemap, n.tm_gain, n.tm_match, n.tm_saturation, n.tm_agx_look, n.tm_gt_max, n.tm_gt_contrast, n.tm_gt_linear_start, n.tm_gt_linear_length, n.tm_gt_black, n.tm_gt_pedestal, n.tm_hable_white, n.tm_reinhard_white, n.tm_gt7_white, n.tm_gt7_blend, n.tm_gt7_contrast, n.tm_gt7_toe]
            .iter()
            .map(|v| v.to_bits())
            .collect()
    }

    pub fn new(n: &NativeSettings, lut: Option<&[f32]>) -> Self {
        let mut t = Tonemap {
            key: Self::key_of(n),
            lin: Vec::new(),
            enc: Vec::new(),
            whole: None,
            mode: n.tonemap.round() as i32,
            gain: n.tm_gain as f32,
            matched: if n.tm_match != 0.0 { postprocess::mid_grey_gain(n, 1.0) as f32 } else { 1.0 },
            saturation: n.tm_saturation as f32,
            agx_look: n.tm_agx_look.round() as i32,
            gt: [n.tm_gt_max, n.tm_gt_contrast, n.tm_gt_linear_start, n.tm_gt_linear_length, n.tm_gt_black, n.tm_gt_pedestal].map(|v| v as f32),
            hable_white: n.tm_hable_white as f32,
            reinhard_white: n.tm_reinhard_white as f32,
            lut: lut.map(|l| (l.to_vec(), crate::tonemap_gt7::lut_map())),
        };
        let k = t.gain as f64 * t.matched as f64;
        t.lin = (0..=LIN_N).map(|i| ((i as f64 / LIN_SCALE as f64).powi(2).powf(2.2) * k) as f32).collect();
        t.enc = (0..=ENC_N).map(|i| (i as f64 / ENC_N as f64).powi(2).powf(1.0 / 2.2) as f32).collect();
        if t.mode == 3 || t.mode == 4 {
            let white = hable(t.hable_white);
            let curve = |v: f32| if t.mode == 3 { gt(v, &t.gt) } else { hable(2.0 * v) / white };
            t.whole = Some(t.lin.iter().map(|&v| (curve(v).clamp(0.0, 1.0) as f64).powf(1.0 / 2.2) as f32).collect());
        }
        t
    }

    /// A channel into linear light, times the gain.
    #[inline(always)]
    fn lin(&self, x: f32) -> f32 {
        let x = x.max(0.0);
        if x < LIN_TOP {
            read(&self.lin, x.sqrt() * LIN_SCALE)
        } else {
            fm::pow(x, 2.2) * self.gain * self.matched
        }
    }

    /// A channel back, clamped to 0 to 1, to the display's 2.2.
    #[inline(always)]
    fn enc(&self, y: f32) -> f32 {
        read(&self.enc, y.clamp(0.0, 1.0).sqrt() * ENC_N as f32)
    }
}

const LUMA: [f32; 3] = [0.2126, 0.7152, 0.0722];

fn dot(a: [f32; 3], b: [f32; 3]) -> f32 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
}

/// A GLSL mat3, its columns as given, times v.
fn mat(m: [f32; 9], v: [f32; 3]) -> [f32; 3] {
    std::array::from_fn(|r| m[r] * v[0] + m[3 + r] * v[1] + m[6 + r] * v[2])
}

#[cfg(test)]
fn encode(v: [f32; 3]) -> [f32; 3] {
    v.map(|x| fm::pow(x.clamp(0.0, 1.0), 1.0 / 2.2))
}

fn aces(v: [f32; 3]) -> [f32; 3] {
    const INTO: [f32; 9] = [0.59719, 0.07600, 0.02840, 0.35458, 0.90834, 0.13383, 0.04823, 0.01566, 0.83777];
    const BACK: [f32; 9] = [1.60475, -0.10208, -0.00327, -0.53108, 1.10813, -0.07276, -0.07367, -0.00605, 1.07602];
    let v = mat(INTO, v);
    let r = v.map(|v| (v * (v + 0.0245786) - 0.000090537) / (v * (0.983729 * v + 0.4329510) + 0.238081));
    mat(BACK, r)
}

fn agx(v: [f32; 3], look: i32) -> [f32; 3] {
    const INSET: [f32; 9] = [0.842479062253094, 0.0423282422610123, 0.0423756549057051, 0.0784335999999992, 0.878468636469772, 0.0784336, 0.0792237451477643, 0.0791661274605434, 0.879142973793104];
    const OUTSET: [f32; 9] = [1.19687900512017, -0.0528968517574562, -0.0529716355144438, -0.0980208811401368, 1.15190312990417, -0.0980434501171241, -0.0990297440797205, -0.0989611768448433, 1.15107367264116];
    let (lo, hi) = (-12.47393f32, 4.026069f32);
    let mut v = mat(INSET, v).map(|x| {
        let x = (fm::log2(x.max(1e-10)).clamp(lo, hi) - lo) / (hi - lo);
        let (x2, x4) = (x * x, x * x * x * x);
        15.5 * x4 * x2 - 40.14 * x4 * x + 31.96 * x4 - 6.868 * x2 * x + 0.4298 * x2 + 0.1191 * x - 0.00232
    });
    if look != 0 {
        let slope = if look == 1 { [1.0, 0.9, 0.5] } else { [1.0; 3] };
        let power = if look == 1 { 0.8 } else { 1.35 };
        let sat = if look == 1 { 0.8 } else { 1.4 };
        let l = dot(v, LUMA);
        v = std::array::from_fn(|c| fm::pow((v[c] * slope[c]).max(0.0), power));
        v = v.map(|x| l + sat * (x - l));
    }
    mat(OUTSET, v)
}

fn gt(x: f32, k: &[f32; 6]) -> f32 {
    let [p, a, m, l, c, b] = *k;
    let l0 = ((p - m) * l) / a;
    let s0 = m + l0;
    let s1 = m + a * l0;
    let c2 = (a * p) / (p - s1).max(1e-5);
    let cp = -c2 / p;
    let smooth = |e0: f32, e1: f32, x: f32| {
        let t = ((x - e0) / (e1 - e0)).clamp(0.0, 1.0);
        t * t * (3.0 - 2.0 * t)
    };
    let w0 = 1.0 - smooth(0.0, m, x);
    let w2 = if x < m + l0 { 0.0 } else { 1.0 };
    let w1 = 1.0 - w0 - w2;
    // Each piece worked out only where its weight is not 0.
    let t = if w0 != 0.0 { m * fm::pow(x.max(0.0) / m.max(1e-5), c) + b } else { 0.0 };
    let s = if w2 != 0.0 { p - (p - s1) * fm::exp(cp * (x - s0)) } else { 0.0 };
    let lin = m + a * (x - m);
    t * w0 + lin * w1 + s * w2
}

fn hable(x: f32) -> f32 {
    ((x * (0.15 * x + 0.05) + 0.004) / (x * (0.15 * x + 0.5) + 0.06)) - 0.02 / 0.3
}

/// Gran Turismo 7's table, read trilinearly as the GPU reads its 3D texture (`tonemap_gt7.rs`'s layout: red fastest).
fn gt7(v: [f32; 3], lut: &[f32], map: [f32; 4]) -> [f32; 3] {
    let n = crate::tonemap_gt7::LUT_SIZE;
    let u = v.map(|x| ((fm::log2(x.max(1e-7)) - map[0]) * map[1]).clamp(0.0, 1.0) * map[2] + map[3]);
    let p = u.map(|x| (x * n as f32 - 0.5).clamp(0.0, (n - 1) as f32));
    let i = p.map(|x| (x.floor() as usize).min(n - 2));
    let f: [f32; 3] = std::array::from_fn(|c| p[c] - i[c] as f32);
    let at = |r: usize, g: usize, b: usize, c: usize| lut[((b * n + g) * n + r) * 4 + c];
    std::array::from_fn(|c| {
        let mut s = 0.0;
        for k in 0..8 {
            let (dr, dg, db) = (k & 1, (k >> 1) & 1, k >> 2);
            let w = (if dr == 1 { f[0] } else { 1.0 - f[0] }) * (if dg == 1 { f[1] } else { 1.0 - f[1] }) * (if db == 1 { f[2] } else { 1.0 - f[2] });
            s += w * at(i[0] + dr, i[1] + dg, i[2] + db, c);
        }
        s
    })
}

impl Tonemap {
    /// TONEMAPPERS' `tonemapped`, at a range of 1 (no HDR under the software renderer), from the tables.
    pub fn apply(&self, x: [f32; 3]) -> [f32; 3] {
        let o = match (&self.whole, self.mode) {
            (Some(whole), _) => x.map(|x| {
                let x = x.max(0.0);
                if x < LIN_TOP {
                    read(whole, x.sqrt() * LIN_SCALE)
                } else {
                    let v = fm::pow(x, 2.2) * self.gain * self.matched;
                    let c = if self.mode == 3 { gt(v, &self.gt) } else { hable(2.0 * v) / hable(self.hable_white) };
                    fm::pow(c.clamp(0.0, 1.0), 1.0 / 2.2)
                }
            }),
            (None, 1) => aces(x.map(|x| self.lin(x))).map(|y| self.enc(y)),
            (None, 2) => agx(x.map(|x| self.lin(x)), self.agx_look).map(|x| x.clamp(0.0, 1.0)),
            (None, 6) => match &self.lut {
                Some((lut, map)) => gt7(x.map(|x| self.lin(x)), lut, *map).map(|y| self.enc(y)),
                None => x.map(|x| self.enc(self.lin(x))),
            },
            (None, _) => {
                let v = x.map(|x| self.lin(x));
                let l = dot(v, LUMA);
                let w2 = self.reinhard_white * self.reinhard_white;
                let lo = l * (1.0 + l / w2) / (1.0 + l);
                v.map(|x| self.enc(x * (lo / l.max(1e-6))))
            }
        };
        let l = dot(o, LUMA);
        o.map(|x| (l + self.saturation * (x - l)).max(0.0))
    }

    /// `apply` across lanes, red, green and blue each a row of them: the same numbers. The tables' tonemappers, Gran
    /// Turismo's and Hable's, go by lanes while every light is within the table; the rest, a pixel at a time.
    #[inline(always)]
    pub fn apply_lanes(&self, x: [Lanes; 3]) -> [Lanes; 3] {
        let mut within = true;
        for c in &x {
            for &v in c {
                within &= v < LIN_TOP;
            }
        }
        let mut o = [[0.0f32; LANES]; 3];
        match &self.whole {
            Some(whole) if within => {
                for k in 0..3 {
                    let mut s = [0.0f32; LANES];
                    for l in 0..LANES {
                        s[l] = x[k][l].max(0.0).sqrt() * LIN_SCALE;
                    }
                    o[k] = read_lanes(whole, s);
                }
            }
            _ => {
                let mut o = [[0.0; LANES]; 3];
                for l in 0..LANES {
                    let p = self.apply([x[0][l], x[1][l], x[2][l]]);
                    for k in 0..3 {
                        o[k][l] = p[k];
                    }
                }
                return o;
            }
        }
        for i in 0..LANES {
            let l = o[0][i] * LUMA[0] + o[1][i] * LUMA[1] + o[2][i] * LUMA[2];
            for c in &mut o {
                c[i] = (l + self.saturation * (c[i] - l)).max(0.0);
            }
        }
        o
    }

    /// The same, worked out in full, as the GPU does: what the tables are checked against.
    #[cfg(test)]
    pub fn exact(&self, x: [f32; 3]) -> [f32; 3] {
        let v = x.map(|x| fm::pow(x.max(0.0), 2.2) * self.gain * self.matched);
        let o = match self.mode {
            1 => encode(aces(v)),
            2 => agx(v, self.agx_look).map(|x| x.clamp(0.0, 1.0)),
            3 => encode(v.map(|x| gt(x, &self.gt))),
            4 => {
                let white = hable(self.hable_white);
                encode(v.map(|x| hable(2.0 * x) / white))
            }
            6 => match &self.lut {
                Some((lut, map)) => encode(gt7(v, lut, *map)),
                None => encode(v),
            },
            _ => {
                let l = dot(v, LUMA);
                let w2 = self.reinhard_white * self.reinhard_white;
                let lo = l * (1.0 + l / w2) / (1.0 + l);
                encode(v.map(|x| x * (lo / l.max(1e-6))))
            }
        };
        let l = dot(o, LUMA);
        o.map(|x| (l + self.saturation * (x - l)).max(0.0))
    }
}

/// DESATURATE's.
pub struct Desat {
    pub on: bool,
    start: f32,
    range: f32,
    whiten: f32,
}

impl Desat {
    pub fn new(n: &NativeSettings) -> Self {
        Desat { on: n.desat_enabled != 0.0, start: n.desat_start as f32, range: n.desat_range as f32, whiten: n.desat_whiten.clamp(0.0, 1.0) as f32 }
    }

    #[inline(always)]
    pub fn apply_lanes(&self, c: [Lanes; 3]) -> [Lanes; 3] {
        let mut o = c;
        for l in 0..LANES {
            let p = self.apply([c[0][l], c[1][l], c[2][l]]);
            for k in 0..3 {
                o[k][l] = p[k];
            }
        }
        o
    }

    #[inline(always)]
    pub fn apply(&self, c: [f32; 3]) -> [f32; 3] {
        let peak = c[0].max(c[1].max(c[2]));
        let t = ((peak - self.start) / self.range.max(1e-4)).clamp(0.0, 1.0);
        let t = t * t * (3.0 - 2.0 * t);
        let l = dot(c, LUMA);
        let grey = l + (peak - l) * self.whiten;
        c.map(|x| x + (grey - x) * t)
    }
}

/// An 8-bit target's value: clamped and rounded to the nearest step.
#[inline]
fn unorm(x: f32) -> f32 {
    fm::unorm8(x) as f32 * (1.0 / 255.0)
}

/// A bilinear read of a `w` x `h` buffer at normalised (s, t), clamped to the edge.
#[inline]
pub fn sample<const C: usize>(buf: &[[f32; C]], w: usize, h: usize, s: f32, t: f32) -> [f32; C] {
    let x = (s * w as f32 - 0.5).clamp(0.0, (w - 1) as f32);
    let y = (t * h as f32 - 0.5).clamp(0.0, (h - 1) as f32);
    let (x0, y0) = (x as usize, y as usize);
    let (fx, fy) = (x - x0 as f32, y - y0 as f32);
    let (x1, y1) = ((x0 + 1).min(w - 1), (y0 + 1).min(h - 1));
    let (a, b, c, d) = (&buf[y0 * w + x0], &buf[y0 * w + x1], &buf[y1 * w + x0], &buf[y1 * w + x1]);
    std::array::from_fn(|k| {
        let top = a[k] + (b[k] - a[k]) * fx;
        let bottom = c[k] + (d[k] - c[k]) * fx;
        top + (bottom - top) * fy
    })
}

/// What the composite's other programs add (postprocess.rs's composite_fs): the light in the water's buffer, a gain on
/// the backdrop, and the wave as tinted glass (uGlass and uGlassOwn, from `WaveLight::glass_uniform`).
#[derive(Clone, Copy, Default)]
pub struct Extras<'a> {
    pub volume: Option<&'a super::sun::Volume>,
    pub glass: Option<[[f32; 4]; 2]>,
}

/// GLASS_READ's: the backdrop behind the wave taken down by the glass the eye looks through there, `depth` of all
/// the channel holds, its colour its own or the wave's (`own`, what the composite is about to make of the pixel).
#[inline(always)]
fn through_glass(back: [f32; 3], own: [f32; 3], depth: f32, glass: &[[f32; 4]; 2]) -> [f32; 3] {
    let top = own[0].max(own[1].max(own[2]));
    std::array::from_fn(|c| {
        let own = ((own[c] + 0.004) / (top + 0.004)).max(0.01);
        back[c] * fm::exp((glass[1][0] * fm::log2(own) * std::f32::consts::LN_2 - glass[0][c]) * depth)
    })
}

/// The composite into `b.screen`: the backdrop under colours 1 and 2, the wave's light decoded under 3 and 4, through
/// the preexpose tables and the console's curve with the dither into 8 bits - or, under a native tonemapper, exposed and
/// left in half floats for the display pass - with the glare's mask in the fourth channel. `boost` is what auto
/// exposure adds to EXPOSURE, and `grain` the film grain or the sensor's noise, while it is on; `extras` what the
/// app's own composites add.
#[allow(clippy::too_many_arguments)]
pub fn composite(b: &mut Buffers, u: &Uniforms, back: &[[f32; 4]], tonemapped: bool, desat: &Desat, boost: f32, grain: Option<&super::grain::Frame>, extras: Extras) {
    let (w, h) = (b.w, b.h);
    let [c1, c2, c3, c4] = u.colours;
    let (exposure, wsr, threshold, gamma) = ((u.exposure as f32) + boost, u.white_sqr_rcp as f32, u.threshold as f32, u.gamma as f32);
    let tone = |x: f32| x * (1.0 + x * wsr) / (1.0 + x);
    let (bw, bh) = (super::backdrop::W, super::backdrop::H);
    // Each screen column's two backdrop texels and the weight of the second, and the horizontal gradient of colours 3
    // and 4 there.
    let cols: Vec<(usize, usize, f32, [f32; 3])> = (0..w)
        .map(|i| {
            let uu = (i as f32 + 0.5) / w as f32;
            let bx = (uu * bw as f32 - 0.5).clamp(0.0, (bw - 1) as f32);
            let a0 = bx as usize;
            (a0, (a0 + 1).min(bw - 1), bx - a0 as f32, std::array::from_fn(|c| c3[c] + (c4[c] - c3[c]) * uu))
        })
        .collect();
    // The wave's code, a texel's light: red's 1/32 and green's 1/2. One sub-frame's sum saturates as the console's 8
    // bits do before it is read; more than one are averaged and then held to 1, as the float buffer's are.
    let scale = 1.0 / b.subframes as f32;
    let single = b.subframes == 1;
    let code = |p: [u16; 3]| -> [f32; 3] {
        if single {
            p.map(|p| p.min(255) as f32 / 255.0)
        } else {
            p.map(|p| p as f32 / 255.0)
        }
    };
    // The light in the water's buffer read between its texels, as `sample` reads it: each screen column's two texels
    // and the second's weight.
    let volume_cols: Vec<(usize, usize, f32)> = match extras.volume {
        Some(vol) => (0..w)
            .map(|i| {
                let x = ((i as f32 + 0.5) / w as f32 * vol.w as f32 - 0.5).clamp(0.0, (vol.w - 1) as f32);
                let x0 = x as usize;
                (x0, (x0 + 1).min(vol.w - 1), x - x0 as f32)
            })
            .collect(),
        None => Vec::new(),
    };
    let (wave, noise) = (&b.wave, &b.noise);
    let screen = slots(&mut b.screen, BAND * w);
    par(screen.len(), &|k| {
        let band = screen[k].lock().unwrap().take().unwrap();
        let mut row_back = vec![[0.0f32; 3]; bw];
        let mut row_volume = vec![0.0f32; if extras.volume.is_some() { w } else { 0 }];
        for (j, row) in band.chunks_mut(w).enumerate() {
            let py = k * BAND + j;
            let v = (py as f32 + 0.5) / h as f32;
            let by = (v * bh as f32 - 0.5).clamp(0.0, (bh - 1) as f32);
            let b0 = by as usize;
            let (fy, b1) = (by - b0 as f32, (b0 + 1).min(bh - 1));
            for (x, out) in row_back.iter_mut().enumerate() {
                let (p, q) = (back[b0 * bw + x], back[b1 * bw + x]);
                *out = std::array::from_fn(|c| (p[c] + (q[c] - p[c]) * fy) * (c2[c] + (c1[c] - c2[c]) * v));
            }
            // The light in the water: VOLUME_BACK's gain on the backdrop, read between its texels.
            if let Some(vol) = extras.volume {
                let y = (v * vol.h as f32 - 0.5).clamp(0.0, (vol.h - 1) as f32);
                let y0 = y as usize;
                let (fy, y1) = (y - y0 as f32, (y0 + 1).min(vol.h - 1));
                let (r0, r1) = (&vol.texels[y0 * vol.w..(y0 + 1) * vol.w], &vol.texels[y1 * vol.w..(y1 + 1) * vol.w]);
                for (g, &(x0, x1, fx)) in row_volume.iter_mut().zip(&volume_cols) {
                    let top = r0[x0][0] + (r0[x1][0] - r0[x0][0]) * fx;
                    let bottom = r1[x0][0] + (r1[x1][0] - r1[x0][0]) * fx;
                    *g = (1.0 + (top + (bottom - top) * fy)).max(0.0);
                }
            }
            // The wave a quarter of a pixel up and right: 9/16, 3/16, 3/16, 1/16, clamped at the top and the right.
            let r1 = (py + 1).min(h - 1);
            let (w0, w1) = (&wave[py * w..(py + 1) * w], &wave[r1 * w..(r1 + 1) * w]);
            let nrow = &noise[(py % NOISE_SIZE) * NOISE_SIZE..(py % NOISE_SIZE + 1) * NOISE_SIZE];
            // Eight at a time, then what is left a pixel at a time.
            let volume = extras.volume.map(|_| row_volume.as_slice());
            let k = Composite { exposure, wsr, threshold, gamma, scale, single, tonemapped, desat, grain, volume, glass: extras.glass.as_ref() };
            let done = composite_lanes(row, &row_back, &cols, w0, w1, nrow, py, &k);
            for (i, (px, &(a0, a1, fx, grad))) in row.iter_mut().zip(&cols).enumerate().skip(done) {
                let i1 = (i + 1).min(w - 1);
                let (p00, p10, p01, p11) = (code(w0[i]), code(w0[i1]), code(w1[i]), code(w1[i1]));
                let lerp = |c: usize| {
                    let a = p00[c] + (p10[c] - p00[c]) * 0.25;
                    let b = p01[c] + (p11[c] - p01[c]) * 0.25;
                    ((a + (b - a) * 0.25) * scale).min(1.0)
                };
                let light = lerp(0) * 0.03125 + lerp(1) * 0.5;
                let mut x: [f32; 3] = if volume.is_none() && extras.glass.is_none() {
                    std::array::from_fn(|c| {
                        let back = row_back[a0][c] + (row_back[a1][c] - row_back[a0][c]) * fx;
                        let lit = back + light * grad[c];
                        (16.0 / 127.0) * (lit * 8.0 - 0.5).clamp(0.0, 127.0)
                    })
                } else {
                    let back = k.back(&row_back[a0], &row_back[a1], fx, light, grad, i, lerp(2));
                    std::array::from_fn(|c| (16.0 / 127.0) * ((back[c] + light * grad[c]) * 8.0 - 0.5).clamp(0.0, 127.0))
                };
                if let Some(grain) = grain {
                    x = grain.apply(x, i, py);
                }
                let top = tone(exposure * x[0].max(x[1].max(x[2])));
                let mask = if top > 0.0 { (top - threshold) * top / (8.0 * top.min(1.0)) } else { 0.0 };
                *px = if tonemapped {
                    [half(exposure * x[0]), half(exposure * x[1]), half(exposure * x[2]), half(mask.clamp(0.0, 1.0))]
                } else {
                    let mut y = x.map(|x| gamma * tone(exposure * x));
                    if desat.on {
                        y = desat.apply(y);
                    }
                    let n = nrow[i % NOISE_SIZE] as f32 / 255.0 * 0.125;
                    [unorm(y[0] + n), unorm(y[1] + n), unorm(y[2] + n), unorm(mask)]
                };
            }
        }
    });
}

/// What the composite's pixels share: the exposure, the curve's white, the glare's threshold, the gamma, the wave's
/// sub-frames, and whether it is tonemapped, desaturated and grained.
struct Composite<'a> {
    exposure: f32,
    wsr: f32,
    threshold: f32,
    gamma: f32,
    scale: f32,
    single: bool,
    tonemapped: bool,
    desat: &'a Desat,
    grain: Option<&'a super::grain::Frame<'a>>,
    /// The row's gains of the light in the water, and the glass's uniforms.
    volume: Option<&'a [f32]>,
    glass: Option<&'a [[f32; 4]; 2]>,
}

impl Composite<'_> {
    /// Pixel `i`'s backdrop under the app's own composites: between `p` and `q` by `fx`, times the light in the water,
    /// through the glass of `depth` (the wave's third channel, as read).
    #[allow(clippy::too_many_arguments)]
    #[inline(always)]
    fn back(&self, p: &[f32; 3], q: &[f32; 3], fx: f32, light: f32, grad: [f32; 3], i: usize, depth: f32) -> [f32; 3] {
        let mut back: [f32; 3] = std::array::from_fn(|c| p[c] + (q[c] - p[c]) * fx);
        if let Some(v) = self.volume {
            back = back.map(|b| b * v[i]);
        }
        // No glass, no change: exp(0) is 1 to the bit.
        if let Some(glass) = self.glass.filter(|_| depth > 0.0) {
            let own = std::array::from_fn(|c| back[c] + light * grad[c]);
            back = through_glass(back, own, depth, glass);
        }
        back
    }
}

lanes! {
    /// The composite's pixels of row `py` eight at a time, as many as come in eights, as `composite` draws them a pixel at
    /// a time: the same numbers. Returns how many it drew.
    #[allow(clippy::too_many_arguments)]
    fn composite_lanes(row: &mut [[f32; 4]], row_back: &[[f32; 3]], cols: &[(usize, usize, f32, [f32; 3])], w0: &[[u16; 3]], w1: &[[u16; 3]], nrow: &[u8], py: usize, k: &Composite) -> usize {
        let w = row.len();
        // The last pixel reads the one past it clamped: left to the pixel-at-a-time loop.
        let n = (w - 1) / LANES * LANES;
        let code = |v: u16| if k.single { v.min(255) as f32 / 255.0 } else { v as f32 / 255.0 };
        let tone = |x: f32| x * (1.0 + x * k.wsr) / (1.0 + x);
        let last = row_back.len() - 1;
        for at in (0..n).step_by(LANES) {
            // The eight pixels' pieces, each checked once: the wave's two rows a pixel further on.
            let (w0, w1): (&[[u16; 3]; LANES + 1], &[[u16; 3]; LANES + 1]) = (w0[at..at + LANES + 1].try_into().unwrap(), w1[at..at + LANES + 1].try_into().unwrap());
            let cols: &[(usize, usize, f32, [f32; 3]); LANES] = cols[at..at + LANES].try_into().unwrap();
            let lerp = |c: usize, l: usize| {
                let (p00, p10, p01, p11) = (code(w0[l][c]), code(w0[l + 1][c]), code(w1[l][c]), code(w1[l + 1][c]));
                let a = p00 + (p10 - p00) * 0.25;
                let b = p01 + (p11 - p01) * 0.25;
                ((a + (b - a) * 0.25) * k.scale).min(1.0)
            };
            let mut light = [0.0f32; LANES];
            for (l, light) in light.iter_mut().enumerate() {
                *light = lerp(0, l) * 0.03125 + lerp(1, l) * 0.5;
            }
            let mut x = [[0.0f32; LANES]; 3];
            if k.volume.is_none() && k.glass.is_none() {
                for l in 0..LANES {
                    let (a0, a1, fx, grad) = cols[l];
                    // SAFETY: the backdrop's columns are its own, at most its last.
                    let (p, q) = unsafe { (row_back.get_unchecked(a0.min(last)), row_back.get_unchecked(a1.min(last))) };
                    for c in 0..3 {
                        let back = p[c] + (q[c] - p[c]) * fx;
                        let lit = back + light[l] * grad[c];
                        x[c][l] = (16.0 / 127.0) * (lit * 8.0 - 0.5).clamp(0.0, 127.0);
                    }
                }
            } else {
                // `Composite::back`, a step at a time over the eight.
                let mut back = [[0.0f32; LANES]; 3];
                for l in 0..LANES {
                    let (a0, a1, fx, _) = cols[l];
                    // SAFETY: as above.
                    let (p, q) = unsafe { (row_back.get_unchecked(a0.min(last)), row_back.get_unchecked(a1.min(last))) };
                    for c in 0..3 {
                        back[c][l] = p[c] + (q[c] - p[c]) * fx;
                    }
                }
                if let Some(v) = k.volume {
                    let v: &[f32; LANES] = v[at..at + LANES].try_into().unwrap();
                    for c in 0..3 {
                        for l in 0..LANES {
                            back[c][l] *= v[l];
                        }
                    }
                }
                if let Some(glass) = k.glass {
                    let mut depth = [0.0f32; LANES];
                    for (l, depth) in depth.iter_mut().enumerate() {
                        *depth = lerp(2, l);
                    }
                    let mut under = true;
                    for &d in &depth {
                        under &= d > 0.0;
                    }
                    if under {
                        // All eight under the wave: `through_glass` a step at a time over them.
                        let mut own = [[0.0f32; LANES]; 3];
                        let mut top = [0.0f32; LANES];
                        for l in 0..LANES {
                            let grad = cols[l].3;
                            for c in 0..3 {
                                own[c][l] = back[c][l] + light[l] * grad[c];
                            }
                            top[l] = own[0][l].max(own[1][l].max(own[2][l]));
                        }
                        for c in 0..3 {
                            for l in 0..LANES {
                                let o = ((own[c][l] + 0.004) / (top[l] + 0.004)).max(0.01);
                                back[c][l] *= fm::exp((glass[1][0] * fm::log2(o) * std::f32::consts::LN_2 - glass[0][c]) * depth[l]);
                            }
                        }
                    } else {
                        for l in 0..LANES {
                            let depth = depth[l];
                            if depth > 0.0 {
                            let grad = cols[l].3;
                            let b = [back[0][l], back[1][l], back[2][l]];
                            let own = std::array::from_fn(|c| b[c] + light[l] * grad[c]);
                            let b = through_glass(b, own, depth, glass);
                            for c in 0..3 {
                                back[c][l] = b[c];
                            }
                            }
                        }
                    }
                }
                for l in 0..LANES {
                    let grad = cols[l].3;
                    for c in 0..3 {
                        x[c][l] = (16.0 / 127.0) * ((back[c][l] + light[l] * grad[c]) * 8.0 - 0.5).clamp(0.0, 127.0);
                    }
                }
            }
            if let Some(grain) = k.grain {
                x = grain.apply_lanes(x, at, py);
            }
            let row: &mut [[f32; 4]; LANES] = (&mut row[at..at + LANES]).try_into().unwrap();
            for l in 0..LANES {
                let i = at + l;
                let top = tone(k.exposure * x[0][l].max(x[1][l].max(x[2][l])));
                let mask = if top > 0.0 { (top - k.threshold) * top / (8.0 * top.min(1.0)) } else { 0.0 };
                row[l] = if k.tonemapped {
                    [half(k.exposure * x[0][l]), half(k.exposure * x[1][l]), half(k.exposure * x[2][l]), half(mask.clamp(0.0, 1.0))]
                } else {
                    let mut y = [x[0][l], x[1][l], x[2][l]].map(|x| k.gamma * tone(k.exposure * x));
                    if k.desat.on {
                        y = k.desat.apply(y);
                    }
                    let n = nrow[i % NOISE_SIZE] as f32 / 255.0 * 0.125;
                    [unorm(y[0] + n), unorm(y[1] + n), unorm(y[2] + n), unorm(mask)]
                };
            }
        }
        n
    }
}

/// One of the exponential bloom's octaves: its size, going down, and the sum of it and the coarser ones, coming up.
pub(crate) struct Octave {
    w: usize,
    h: usize,
    down: Vec<[f32; 3]>,
    up: Vec<[f32; 3]>,
}

/// BLOOM_DOWN_FS from `src` (`sw` x `sh`) into `out` (`ow` x `oh`): thirteen taps read between texels, the
/// first octave's from the screen times its glare mask times 8.
fn bloom_down<const C: usize>(src: &[[f32; C]], sw: usize, sh: usize, out: &mut [[f32; 3]], ow: usize, oh: usize) {
    let (tx, ty) = (1.0 / sw as f32, 1.0 / sh as f32);
    let rows = slots(out, 4 * ow);
    par(rows.len(), &|k| {
        let part = rows[k].lock().unwrap().take().unwrap();
        for (jj, row) in part.chunks_mut(ow).enumerate() {
            let v = ((k * 4 + jj) as f32 + 0.5) / oh as f32;
            for (i, px) in row.iter_mut().enumerate() {
                let u = (i as f32 + 0.5) / ow as f32;
                let tap = |x: f32, y: f32| -> [f32; 3] {
                    let s = sample(src, sw, sh, u + x * tx, v + y * ty);
                    if C == 4 {
                        std::array::from_fn(|c| s[c] * s[3] * 8.0)
                    } else {
                        std::array::from_fn(|c| s[c])
                    }
                };
                let sum4 = |a: [f32; 3], b: [f32; 3], c: [f32; 3], d: [f32; 3]| -> [f32; 3] { std::array::from_fn(|k| a[k] + b[k] + c[k] + d[k]) };
                let centre = tap(0.0, 0.0);
                let near = sum4(tap(-1.0, 1.0), tap(1.0, 1.0), tap(-1.0, -1.0), tap(1.0, -1.0));
                let corners = sum4(tap(-2.0, 2.0), tap(2.0, 2.0), tap(-2.0, -2.0), tap(2.0, -2.0));
                let sides = sum4(tap(0.0, 2.0), tap(-2.0, 0.0), tap(2.0, 0.0), tap(0.0, -2.0));
                *px = std::array::from_fn(|c| half(centre[c] * 0.125 + near[c] * 0.125 + corners[c] * 0.03125 + sides[c] * 0.0625));
            }
        }
    });
}

/// The exponential bloom (glareMode), in the console glare's place: its octaves down from the screen, then back up,
/// each octave times its weight added to the coarser ones' sum read through a tent (BLOOM_DOWN_FS, BLOOM_UP_FS). The
/// display pass adds the finest sum.
pub fn bloom(b: &mut Buffers, s: &crate::settings::WaveSettings, n: &crate::settings::NativeSettings) {
    let octaves = n.bloom_octaves.round().clamp(1.0, crate::postprocess::BLOOM_MAX_OCTAVES as f64) as usize;
    let first = (b.w.div_ceil(2), b.h.div_ceil(2));
    if b.bloom.len() != octaves || b.bloom.first().is_some_and(|o| (o.w, o.h) != first) {
        b.bloom.clear();
        let (mut w, mut h) = (first.0.max(1), first.1.max(1));
        while b.bloom.len() < octaves {
            b.bloom.push(Octave { w, h, down: vec![[0.0; 3]; w * h], up: vec![[0.0; 3]; w * h] });
            (w, h) = (w.div_ceil(2).max(1), h.div_ceil(2).max(1));
        }
    }
    let weights = crate::postprocess::bloom_weights(s, n, octaves);
    for l in 0..octaves {
        let (done, rest) = b.bloom.split_at_mut(l);
        let o = &mut rest[0];
        match done.last() {
            None => bloom_down(&b.screen, b.w, b.h, &mut o.down, o.w, o.h),
            Some(p) => bloom_down(&p.down, p.w, p.h, &mut o.down, o.w, o.h),
        }
    }
    for l in (0..octaves).rev() {
        let (here, coarser) = b.bloom.split_at_mut(l + 1);
        let o = &mut here[l];
        let coarser = coarser.first();
        let (ow, oh, weight) = (o.w, o.h, weights[l]);
        let down = &o.down;
        let rows = slots(&mut o.up, 4 * ow);
        par(rows.len(), &|k| {
            let part = rows[k].lock().unwrap().take().unwrap();
            for (jj, row) in part.chunks_mut(ow).enumerate() {
                let v = ((k * 4 + jj) as f32 + 0.5) / oh as f32;
                for (i, px) in row.iter_mut().enumerate() {
                    let u = (i as f32 + 0.5) / ow as f32;
                    let own = sample(down, ow, oh, u, v);
                    let mut c: [f32; 3] = std::array::from_fn(|k| own[k] * weight[k]);
                    if let Some(q) = coarser {
                        let (tx, ty) = (1.0 / q.w as f32, 1.0 / q.h as f32);
                        let at = |x: f32, y: f32| sample(&q.up, q.w, q.h, u + x * tx, v + y * ty);
                        let (m, r, l, t, bo) = (at(0.0, 0.0), at(1.0, 0.0), at(-1.0, 0.0), at(0.0, 1.0), at(0.0, -1.0));
                        let (d0, d1, d2, d3) = (at(1.0, 1.0), at(-1.0, -1.0), at(1.0, -1.0), at(-1.0, 1.0));
                        for k in 0..3 {
                            let mut t4 = m[k] * 4.0;
                            t4 += (r[k] + l[k] + t[k] + bo[k]) * 2.0;
                            t4 += d0[k] + d1[k] + d2[k] + d3[k];
                            c[k] += t4 / 16.0;
                        }
                    }
                    *px = c.map(half);
                }
            }
        });
    }
}

/// The console's glare out of `b.screen`, into `b.acc` (128 x 64): the source at 128 x 540, the six levels each half
/// the one before, each blurred across and down by its Gaussian, and added up by their weights.
pub fn glare(b: &mut Buffers, u: &Uniforms) {
    let (gw, gh, ph) = (GLARE_W as usize, GLARE_H as usize, PRE_H as usize);
    let (w, h) = (b.w, b.h);
    // GlareSourcePre: the screen read between texels, times its mask, times 8.
    {
        let screen = &b.screen;
        let pre = slots(&mut b.pre, gw * 60);
        par(pre.len(), &|k| {
            let rows = pre[k].lock().unwrap().take().unwrap();
            for (j, row) in rows.chunks_mut(gw).enumerate() {
                let t = ((k * 60 + j) as f32 + 0.5) / ph as f32;
                for (i, px) in row.iter_mut().enumerate() {
                    let s = sample(screen, w, h, (i as f32 + 0.5) / gw as f32, t);
                    *px = std::array::from_fn(|c| half(s[c] * s[3] * 8.0));
                }
            }
        });
    }
    // Copy: 128 x 64 out of 128 x 540, then each level out of the one before.
    for l in 0..LEVELS {
        let (lw, lh) = (gw >> l, gh >> l);
        let (src, sw, sh) = if l == 0 { (&b.pre, gw, ph) } else { (&b.levels[l - 1], gw >> (l - 1), gh >> (l - 1)) };
        let mut out = vec![[0.0f32; 3]; lw * lh];
        for j in 0..lh {
            for i in 0..lw {
                let s = sample(src, sw, sh, (i as f32 + 0.5) / lw as f32, (j as f32 + 0.5) / lh as f32);
                out[j * lw + i] = s.map(half);
            }
        }
        b.levels[l] = out;
    }
    // Gaussian, across then down, each channel with its own weights; a tap past the edge reads the edge's texel.
    let taps = u.taps.max(1) as usize;
    let weight = |k: usize, c: usize| u.gauss[3 * k + c];
    // The rows shared out among the threads, ROWS at a time.
    const ROWS: usize = 4;
    for l in 0..LEVELS {
        let (lw, lh) = (gw >> l, gh >> l);
        let src = &b.levels[l];
        let mut across = vec![[0.0f32; 3]; lw * lh];
        {
            let rows = slots(&mut across, ROWS * lw);
            par(rows.len(), &|r| {
                let part = rows[r].lock().unwrap().take().unwrap();
                for (jj, row) in part.chunks_mut(lw).enumerate() {
                    let j = r * ROWS + jj;
                    for (i, out) in row.iter_mut().enumerate() {
                        let at = |d: isize| &src[j * lw + (i as isize + d).clamp(0, lw as isize - 1) as usize];
                        *out = std::array::from_fn(|c| {
                            let mut s = at(0)[c] * weight(0, c);
                            for k in 1..taps {
                                s += (at(k as isize)[c] + at(-(k as isize))[c]) * weight(k, c);
                            }
                            half(s)
                        });
                    }
                }
            });
        }
        let down = &mut b.down[l];
        down.resize(lw * lh, [0.0; 3]);
        let rows = slots(down, ROWS * lw);
        let across = &across;
        par(rows.len(), &|r| {
            let part = rows[r].lock().unwrap().take().unwrap();
            for (jj, row) in part.chunks_mut(lw).enumerate() {
                let j = r * ROWS + jj;
                for (i, out) in row.iter_mut().enumerate() {
                    let at = |d: isize| &across[(j as isize + d).clamp(0, lh as isize - 1) as usize * lw + i];
                    *out = std::array::from_fn(|c| {
                        let mut s = at(0)[c] * weight(0, c);
                        for k in 1..taps {
                            s += (at(k as isize)[c] + at(-(k as isize))[c]) * weight(k, c);
                        }
                        half(s)
                    });
                }
            }
        });
    }
    // AccGlare: the levels, each read between its texels at 128 x 64, times its weight.
    let down = &b.down;
    let rows = slots(&mut b.acc, ROWS * gw);
    par(rows.len(), &|r| {
        let part = rows[r].lock().unwrap().take().unwrap();
        for (jj, row) in part.chunks_mut(gw).enumerate() {
            let j = r * ROWS + jj;
            for (i, out) in row.iter_mut().enumerate() {
                let (s, t) = ((i as f32 + 0.5) / gw as f32, (j as f32 + 0.5) / gh as f32);
                let mut sum = [0.0f32; 3];
                for l in 0..LEVELS {
                    let v = sample(&down[l], gw >> l, gh >> l, s, t);
                    for c in 0..3 {
                        sum[c] += v[c] * u.levels[l];
                    }
                }
                *out = sum.map(half);
            }
        }
    });
}

/// The display pass into `b.canvas`: the screen and the glare stretched over it - through the console's sum, or under a
/// native tonemapper through its curve - with the dither, into 8 bits.
pub fn display(b: &mut Buffers, u: &Uniforms, tonemap: &Tonemap, desat: &Desat, bloom: bool) {
    let (w, h) = (b.w, b.h);
    // The glare drawn: the console's 128 x 64, or the bloom's finest sum.
    let (acc, gw, gh) = match b.bloom.first().filter(|_| bloom) {
        Some(o) => (&o.up, o.w, o.h),
        None => (&b.acc, GLARE_W as usize, GLARE_H as usize),
    };
    let (weight, gamma) = (u.glare_weight as f32, u.gamma as f32);
    let (screen, noise) = (&b.screen, &b.noise);
    // The glare read bilinearly, clamped: each screen column's two glare texels and the second's weight, and each
    // row's two glare rows blended into one, so that a pixel is one blend across.
    let cols: Vec<(usize, usize, f32)> = (0..w)
        .map(|i| {
            let x = ((i as f32 + 0.5) / w as f32 * gw as f32 - 0.5).clamp(0.0, (gw - 1) as f32);
            let x0 = x as usize;
            (x0, (x0 + 1).min(gw - 1), x - x0 as f32)
        })
        .collect();
    let canvas = slots(&mut b.canvas, BAND * w);
    par(canvas.len(), &|k| {
        let band = canvas[k].lock().unwrap().take().unwrap();
        let mut glare = vec![[0.0f32; 3]; gw];
        for (j, row) in band.chunks_mut(w).enumerate() {
            let py = k * BAND + j;
            let y = ((py as f32 + 0.5) / h as f32 * gh as f32 - 0.5).clamp(0.0, (gh - 1) as f32);
            let (y0, fy) = (y as usize, y - (y as usize) as f32);
            let y1 = (y0 + 1).min(gh - 1);
            for (x, out) in glare.iter_mut().enumerate() {
                let (a, c) = (acc[y0 * gw + x], acc[y1 * gw + x]);
                *out = std::array::from_fn(|k| (a[k] + (c[k] - a[k]) * fy) * weight);
            }
            let nrow = &noise[(py % NOISE_SIZE) * NOISE_SIZE..(py % NOISE_SIZE + 1) * NOISE_SIZE];
            let srow = &screen[py * w..(py + 1) * w];
            // Eight at a time, then what is left a pixel at a time.
            let done = display_lanes(row, srow, &glare, &cols, nrow, tonemap, desat, gamma);
            for (i, (px, &(x0, x1, fx))) in row.iter_mut().zip(&cols).enumerate().skip(done) {
                let s = srow[i];
                let (a, c) = (glare[x0], glare[x1]);
                let g: [f32; 3] = std::array::from_fn(|k| a[k] + (c[k] - a[k]) * fx);
                let n = nrow[i % NOISE_SIZE] as f32 / 255.0 * 0.125;
                let c = if tonemap.mode != 0 {
                    let mut c = tonemap.apply([s[0] + g[0], s[1] + g[1], s[2] + g[2]]).map(|x| gamma * x);
                    if desat.on {
                        c = desat.apply(c);
                    }
                    c.map(|x| x + n)
                } else {
                    let mut c: [f32; 3] = std::array::from_fn(|c| s[c] + (g[c] - n).clamp(0.0, 1.0));
                    if desat.on {
                        c = desat.apply(c);
                    }
                    c
                };
                *px = [fm::unorm8(c[0]), fm::unorm8(c[1]), fm::unorm8(c[2]), 255];
            }
        }
    });
}

lanes! {
    /// The display pass's pixels of a row eight at a time, as many as come in eights: the same numbers as a pixel at a
    /// time. Returns how many it drew.
    #[allow(clippy::too_many_arguments)]
    fn display_lanes(row: &mut [[u8; 4]], srow: &[[f32; 4]], glare: &[[f32; 3]], cols: &[(usize, usize, f32)], nrow: &[u8], tonemap: &Tonemap, desat: &Desat, gamma: f32) -> usize {
        let n = row.len() / LANES * LANES;
        for at in (0..n).step_by(LANES) {
            let (mut s, mut g) = ([[0.0f32; LANES]; 3], [[0.0f32; LANES]; 3]);
            for l in 0..LANES {
                let (p, (x0, x1, fx)) = (srow[at + l], cols[at + l]);
                let (a, c) = (glare[x0], glare[x1]);
                for k in 0..3 {
                    s[k][l] = p[k];
                    g[k][l] = a[k] + (c[k] - a[k]) * fx;
                }
            }
            let mut noise = [0.0f32; LANES];
            for l in 0..LANES {
                noise[l] = nrow[(at + l) % NOISE_SIZE] as f32 / 255.0 * 0.125;
            }
            let mut c = [[0.0f32; LANES]; 3];
            if tonemap.mode != 0 {
                for k in 0..3 {
                    for l in 0..LANES {
                        c[k][l] = s[k][l] + g[k][l];
                    }
                }
                c = tonemap.apply_lanes(c);
                for c in &mut c {
                    for v in c.iter_mut() {
                        *v *= gamma;
                    }
                }
                if desat.on {
                    c = desat.apply_lanes(c);
                }
                for c in &mut c {
                    for l in 0..LANES {
                        c[l] += noise[l];
                    }
                }
            } else {
                for k in 0..3 {
                    for l in 0..LANES {
                        c[k][l] = s[k][l] + (g[k][l] - noise[l]).clamp(0.0, 1.0);
                    }
                }
                if desat.on {
                    c = desat.apply_lanes(c);
                }
            }
            for l in 0..LANES {
                row[at + l] = [fm::unorm8(c[0][l]), fm::unorm8(c[1][l]), fm::unorm8(c[2][l]), 255];
            }
        }
        n
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The tables against the curves worked out in full, every tonemapper, over the lights the screen holds.
    #[test]
    fn tables_match_the_curves() {
        for mode in [1.0, 2.0, 3.0, 4.0, 5.0] {
            let mut n = NativeSettings::default();
            n.tonemap = mode;
            let tm = Tonemap::new(&n, None);
            let mut worst = 0.0f32;
            for i in 0..20000 {
                let x = (i as f32 * 0.0037).powi(2) * 0.05;
                let c = [x, x * 0.7, x * 1.3];
                let (a, b) = (tm.apply(c), tm.exact(c));
                for k in 0..3 {
                    worst = worst.max((a[k] - b[k]).abs());
                }
            }
            // A step of the 8-bit screen is 1/255; Hable bends hardest, near black, and comes closest.
            assert!(worst < 1e-4, "tonemap {mode}: worst {worst}");
        }
    }

    #[test]
    #[ignore]
    fn tonemap_cost() {
        let mut n = NativeSettings::default();
        n.tonemap = 3.0;
        let tm = Tonemap::new(&n, None);
        let t1 = std::time::Instant::now();
        let mut sum = 0.0;
        for i in 0..1_000_000 {
            let x = (i % 1000) as f32 * 0.002;
            sum += tm.apply([x, x * 0.9, x * 0.8])[0];
        }
        println!("apply {:?} per 1M ({sum})", t1.elapsed());
    }
}
