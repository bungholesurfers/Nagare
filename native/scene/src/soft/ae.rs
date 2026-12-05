//! Auto exposure on the CPU: `auto_exposure.rs`'s passes, as the GPU runs them - the frame metered into blocks of 8 x
//! 8 pixels (their peak and their mean light, 8 bits each, as the stages hold them), the blocks into zones for the
//! highlights' meter or into the average meter's histogram, and the one-texel controller that moves the boost on. The
//! perceived-brightness metric is a function of a pixel's colour alone, and costly: it is worked out in full once for
//! each 8-bit colour met and kept in a cache across frames, emptied as its knobs move. The window's frame holds 8-bit
//! colours, so metering it (aeSource's default) gives the GPU's values; the composite under a native tonemapper holds
//! finer ones, which are taken to their nearest 8-bit colour for the perceived metric. Unlike the GPU, a block is read
//! at one pixel of each 2 x 2 (`STEP`): its 16 samples tell a scene this smooth from its 64 to within a step, for a
//! quarter of the cost.

use super::fastmath as fm;
use super::post::Tonemap;
use super::{half, par};
use std::sync::atomic::{AtomicU64, Ordering};
use crate::auto_exposure::{cam_uniforms, mean_band, targets, zone_blocks, zone_split, Reading, BLOCK, GAIN};
use crate::settings::NativeSettings;

/// The pixels a block's samples lie apart, across and down.
const STEP: usize = 2;
const HIST_LO: f32 = -12.0;
const HIST_HI: f32 = 4.0;
// The perceived metric's cache: entries, direct-mapped by the colour's hash. Each holds, in one word, whether it is
// filled (bit 63), the colour (bits 32 to 55) and its value (an f32, bits 0 to 31): threads that race on an entry each
// leave a whole one.
const CACHE_BITS: u32 = 19;
// x^2.2's table, along sqrt(x) from 0 to 2 (x from 0 to 4).
const POW_N: usize = 4096;
const POW_SCALE: f32 = 2048.0;

pub struct Ae {
    boost: f32,
    peak: f32,
    slow: f32,
    /// Set to start again from no boost and no peak, on the next update.
    pub fresh: bool,
    /// The blocks: their peaks and means, 8 bits each.
    blocks: Vec<[u8; 2]>,
    /// The perceived metric's cache, its viewing conditions and the knobs it was made for.
    cache: Vec<AtomicU64>,
    cam: [[f32; 4]; 5],
    cache_key: Option<[u64; 3]>,
    pow: Vec<f32>,
}

impl Default for Ae {
    fn default() -> Self {
        Ae {
            boost: 0.0,
            peak: -1.0,
            slow: 0.0,
            fresh: false,
            blocks: Vec::new(),
            cache: Vec::new(),
            cam: [[0.0; 4]; 5],
            cache_key: None,
            pow: (0..=POW_N).map(|i| ((i as f64 / POW_SCALE as f64).powf(4.4)) as f32).collect(),
        }
    }
}

/// The frame AE meters: the window's frame (8 bits, before the particles) or the composite (`screen`, its values or,
/// under a native tonemapper, exposed light, which is metered as the curve shows it, times _Gamma).
pub enum Source<'a> {
    Canvas(&'a [[u8; 4]]),
    Screen(&'a [[f32; 4]], Option<(f32, &'a Tonemap)>),
}

/// PERCEIVED's `perceived`, from cam_uniforms' rows.
fn perceived(c: [f32; 3], cam: &[[f32; 4]; 5]) -> f32 {
    let [r, g, b, k, t] = cam;
    let lin = c.map(|x| fm::pow(x.max(0.0), 2.2));
    let y0 = lin[0] * 0.2126 + lin[1] * 0.7152 + lin[2] * 0.0722;
    if y0 <= 1e-7 {
        return 0.0;
    }
    let adapt = |x: f32| {
        let p = fm::pow(k[0] * x.abs(), 0.42);
        x.signum() * 400.0 * p / (p + 27.13) + 0.1
    };
    let cam_a = |ra: [f32; 3]| 2.0 * ra[0] + ra[1] + 0.05 * ra[2] - 0.305;
    let cam_j = |a: f32| 100.0 * fm::pow((a / k[3]).max(0.0), k[1]);
    let dot = |row: &[f32; 4], v: [f32; 3]| row[0] * v[0] + row[1] * v[1] + row[2] * v[2];
    let ra = [adapt(dot(r, lin)), adapt(dot(g, lin)), adapt(dot(b, lin))];
    let a = ra[0] - 12.0 * ra[1] / 11.0 + ra[2] / 11.0;
    let bb = (ra[0] + ra[1] - 2.0 * ra[2]) / 9.0;
    let h = bb.atan2(a);
    let j = cam_j(cam_a(ra));
    let (c1, s1) = (h.cos(), h.sin());
    let (c2, s2) = (c1 * c1 - s1 * s1, 2.0 * s1 * c1);
    let (c3, s3) = (c2 * c1 - s2 * s1, s2 * c1 + c2 * s1);
    let (c4, s4) = (c2 * c2 - s2 * s2, 2.0 * s2 * c2);
    let et = 1.0 - 0.0582 * c1 - 0.0258 * c2 - 0.1347 * c3 + 0.0289 * c4 - 0.1475 * s1 - 0.0308 * s2 + 0.0385 * s3 + 0.0096 * s4;
    let chroma = 35.0 * 43.0 * t[0] * et * (a * a + bb * bb).sqrt() / k[3];
    let f = -0.160 * c1 + 0.132 * c2 - 0.405 * s1 + 0.080 * s2 + 0.792;
    let jhk = (j + t[1] * f * fm::pow(chroma.max(0.0), 0.587)).max(1e-4);
    let mut y = y0;
    for _ in 0..3 {
        let x = [y * r[3], y * g[3], y * b[3]];
        let p = x.map(|x| fm::pow(k[0] * x, 0.42));
        let gv = p.map(|p| 400.0 * p / (p + 27.13) + 0.1);
        let gs = p.map(|p| 400.0 * 0.42 * 27.13 * p / ((p + 27.13) * (p + 27.13)));
        let ga = cam_a(gv);
        let jg = cam_j(ga);
        let slope = k[1] * (2.0 * gs[0] + gs[1] + 0.05 * gs[2]) / ga.max(1e-6);
        y *= fm::exp(((jhk / jg.max(1e-4)).ln() / slope.max(0.05)).clamp(-2.0, 2.0));
    }
    fm::pow(y, 1.0 / 2.2)
}

impl Ae {
    /// What auto exposure reads now: the peak once it has measured one, the boost and the long-term stage.
    pub fn reading(&self) -> Reading {
        Reading { peak: (self.peak >= 0.0).then_some(self.peak as f64), boost: self.boost as f64, slow: self.slow as f64 }
    }

    /// The boost the composite adds to EXPOSURE.
    pub fn boost(&self) -> f32 {
        self.boost
    }

    /// Empties the cache as the perceived metric's knobs move.
    fn ready_cache(&mut self, n: &NativeSettings) {
        let key = [n.ae_perceived_adapt.to_bits(), n.ae_perceived_surround.to_bits(), n.ae_perceived_hk.to_bits()];
        if self.cache_key == Some(key) {
            return;
        }
        if self.cache.is_empty() {
            self.cache = (0..1usize << CACHE_BITS).map(|_| AtomicU64::new(0)).collect();
        } else {
            self.cache.iter().for_each(|e| e.store(0, Ordering::Relaxed));
        }
        self.cam = cam_uniforms(n);
        self.cache_key = Some(key);
    }

    /// The perceived metric of an 8-bit colour, from the cache or worked out and kept.
    #[inline]
    fn perceived(&self, c: [u8; 3]) -> f32 {
        let colour = (c[0] as u64) | (c[1] as u64) << 8 | (c[2] as u64) << 16;
        let slot = &self.cache[((colour as u32).wrapping_mul(0x9e37_79b1) >> (32 - CACHE_BITS)) as usize];
        let e = slot.load(Ordering::Relaxed);
        let tag = 1 << 63 | colour << 32;
        if e >> 32 == tag >> 32 {
            return f32::from_bits(e as u32);
        }
        let v = perceived(c.map(|v| v as f32 * (1.0 / 255.0)), &self.cam);
        slot.store(tag | v.to_bits() as u64, Ordering::Relaxed);
        v
    }

    /// x^2.2, from its table.
    #[inline(always)]
    fn pow22(&self, x: f32) -> f32 {
        let x = x.max(0.0);
        if x < 4.0 {
            let s = x.sqrt() * POW_SCALE;
            let i = (s as usize).min(POW_N - 1);
            let f = s - i as f32;
            self.pow[i] + (self.pow[i + 1] - self.pow[i]) * f
        } else {
            fm::pow(x, 2.2)
        }
    }

    /// Meters `src` (`w` x `h`) and moves the boost on by `dt_sec`, for the next frame's composite: the GPU's update.
    pub fn update(&mut self, n: &NativeSettings, src: Source, w: usize, h: usize, dt_sec: f64) {
        let enabled = n.ae_enabled != 0.0;
        let (target, meter) = targets(n, None);
        let metric = n.ae_metering.round().clamp(0.0, 2.0) as i32;
        let block = BLOCK as usize;
        let (w1, h1) = (w.div_ceil(block), h.div_ceil(block));
        let mut level = None;
        if enabled {
            if metric == 2 {
                self.ready_cache(n);
            }
            // The screen to blocks: each sample's value, the blocks' peak and the mean of the values' linear light; a
            // block past the edge reads the edge's pixels again.
            self.blocks.resize(w1 * h1, [0, 0]);
            let me = &*self;
            let rows: Vec<std::sync::Mutex<Vec<[u8; 2]>>> = (0..h1).map(|_| std::sync::Mutex::new(Vec::new())).collect();
            par(h1, &|by| {
                let mut out = Vec::with_capacity(w1);
                for bx in 0..w1 {
                    let (mut peak, mut sum) = (0.0f32, 0.0f32);
                    for y in (0..block).step_by(STEP) {
                        let py = (by * block + y).min(h - 1);
                        for x in (0..block).step_by(STEP) {
                            let i = py * w + (bx * block + x).min(w - 1);
                            let c = match &src {
                                Source::Canvas(c) => [c[i][0], c[i][1], c[i][2]].map(|v| v as f32 * (1.0 / 255.0)),
                                Source::Screen(s, None) => [s[i][0], s[i][1], s[i][2]],
                                Source::Screen(s, Some((gamma, tm))) => tm.apply([s[i][0], s[i][1], s[i][2]]).map(|v| gamma * v),
                            };
                            let value = match metric {
                                2 => match &src {
                                    Source::Canvas(px) => me.perceived([px[i][0], px[i][1], px[i][2]]),
                                    _ => me.perceived(c.map(fm::unorm8)),
                                },
                                1 => c[0] * 0.2126 + c[1] * 0.7152 + c[2] * 0.0722,
                                _ => c[0].max(c[1].max(c[2])),
                            };
                            let linear = me.pow22(value);
                            peak = peak.max(value);
                            sum += linear;
                        }
                    }
                    out.push([fm::unorm8(peak), fm::unorm8(sum / (block.div_ceil(STEP) * block.div_ceil(STEP)) as f32)]);
                }
                *rows[by].lock().unwrap() = out;
            });
            for (by, row) in rows.into_iter().enumerate() {
                self.blocks[by * w1..(by + 1) * w1].copy_from_slice(&row.into_inner().unwrap());
            }
            level = Some(if meter == 1 { self.average(n, w1, h1) } else { self.highlights(n, w, w1, h1) });
        }
        if std::mem::take(&mut self.fresh) {
            (self.boost, self.peak, self.slow) = (0.0, -1.0, 0.0);
        }
        self.control(n, level, target, meter, dt_sec as f32);
    }

    /// The average meter: the blocks' means into the histogram, as the GPU adds them up, and its log-mean between two percentiles, encoded.
    fn average(&self, n: &NativeSettings, w1: usize, h1: usize) -> f32 {
        let centre = n.ae_centre_weight.clamp(0.0, 1.0) as f32;
        let mut hist = [0.0f32; 64];
        for (i, b) in self.blocks.iter().enumerate() {
            let (x, y) = (i % w1, i / w1);
            let m = b[1] as f32 / 255.0;
            let t = ((fm::log2(m.max(1e-6)) - HIST_LO) / (HIST_HI - HIST_LO)).clamp(0.0, 0.9999);
            let bin = (t * 64.0) as usize;
            let c = [(x as f32 + 0.5) / w1 as f32 - 0.5, (y as f32 + 0.5) / h1 as f32 - 0.5];
            let d2 = (c[0] * c[0] + c[1] * c[1]) * 4.0;
            // Blended, a point at a time in the blocks' order, into the GPU's half-float bins: each weight and each sum
            // rounded to a half, so that a full bin stops growing as the GPU's does.
            let weight = half((1.0 + (fm::exp(-d2 * 1.5) - 1.0) * centre) / 64.0);
            hist[bin] = half(hist[bin] + weight);
        }
        let (low, high) = mean_band(n);
        let total: f32 = hist.iter().sum();
        let (lo, hi) = (total * low, total * high);
        let (mut acc, mut kept, mut logs) = (0.0f32, 0.0f32, 0.0f32);
        for (i, &w) in hist.iter().enumerate() {
            let before = acc;
            acc += w;
            let keep = (acc.min(hi) - before.max(lo)).clamp(0.0, w);
            kept += keep;
            logs += keep * (HIST_LO + (i as f32 + 0.5) / 64.0 * (HIST_HI - HIST_LO));
        }
        let avg = if kept > 0.0 { logs / kept } else { HIST_LO };
        fm::pow(fm::exp2(avg), 1.0 / 2.2)
    }

    /// The highlights' meter: the blocks into zones (in two steps where a zone holds many), and the level more than
    /// the allowed share of the zones reach.
    fn highlights(&self, n: &NativeSettings, w: usize, w1: usize, h1: usize) -> f32 {
        let block = zone_blocks(n, w as i32) as usize;
        let reduce = |src: &[[u8; 2]], sw: usize, sh: usize, f: usize| -> (Vec<[u8; 2]>, usize, usize) {
            let (dw, dh) = (sw.div_ceil(f), sh.div_ceil(f));
            let mut out = vec![[0u8; 2]; dw * dh];
            for y in 0..dh {
                for x in 0..dw {
                    let (mut peak, mut sum) = (0.0f32, 0.0f32);
                    for j in 0..f {
                        for i in 0..f {
                            let s = src[(y * f + j).min(sh - 1) * sw + (x * f + i).min(sw - 1)];
                            peak = peak.max(s[0] as f32 / 255.0);
                            sum += s[1] as f32 / 255.0;
                        }
                    }
                    out[y * dw + x] = [fm::unorm8(peak), fm::unorm8(sum / (f * f) as f32)];
                }
            }
            (out, dw, dh)
        };
        let split = zone_split(block as i32) as usize;
        let (zones, zw, zh) = if split > 1 {
            let (mid, mw, mh) = reduce(&self.blocks, w1, h1, split);
            reduce(&mid, mw, mh, block / split)
        } else {
            reduce(&self.blocks, w1, h1, block)
        };
        let quantile = n.ae_percentile.clamp(0.0, 1.0) as f32;
        let above = ((zw * zh) as f32 * (1.0 - quantile)).floor() as usize;
        let (mut level, mut top) = (0usize, 255usize);
        while level < top {
            let mid = (level + top).div_ceil(2);
            let reach = zones.iter().filter(|z| z[0] as usize >= mid).count();
            if reach > above {
                level = mid;
            } else {
                top = mid - 1;
            }
        }
        level as f32 / 255.0
    }

    /// CONTROL_FS: the boost moved on towards the target, and the long-term stage; with AE off, both eased back.
    fn control(&mut self, n: &NativeSettings, level: Option<f32>, target: f32, meter: i32, dt: f32) {
        let fall = n.ae_pull_time.max(0.01) as f32;
        let rise = n.ae_push_time.max(0.01) as f32;
        let Some(peak) = level else {
            self.boost -= self.boost * (dt / fall).min(1.0);
            self.slow -= self.slow * (dt / fall).min(1.0);
            self.peak = -1.0;
            return;
        };
        let (max, max_pull) = (n.ae_max_push as f32, n.ae_max_pull as f32);
        let demand = if self.boost > 0.0 { self.boost / max.max(1e-3) } else { self.boost / max_pull.max(1e-3) };
        let long = (n.ae_long_minutes * 60.0) as f32;
        if long > 0.0 {
            self.slow += (demand.clamp(-1.0, 1.0) - self.slow) * (dt / long).min(1.0);
        }
        let target = target - n.ae_long_range as f32 * self.slow;
        let mut error = target - peak;
        let mut boost = self.boost;
        if meter == 1 {
            if error.abs() < n.ae_mean_deadband.max(0.0) as f32 {
                error = 0.0;
            }
            boost += GAIN * error * (dt / if error > 0.0 { rise } else { fall }).min(1.0);
        } else if error > 0.0 {
            boost += GAIN * error * (dt / rise).min(1.0);
        } else if peak >= n.ae_pull_above as f32 {
            boost += GAIN * error * (dt / fall).min(1.0);
        } else if boost > 0.0 {
            boost = (boost + GAIN * error * (dt / fall).min(1.0)).max(0.0);
        }
        self.boost = boost.clamp(-max_pull.max(0.0), max.max(0.0));
        self.peak = peak;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// x^2.2's table against the power worked out in full, over the values the blocks meter, in steps of the 8-bit
    /// stage that keeps the blocks' linear means.
    #[test]
    fn pow_table_matches() {
        let ae = Ae::default();
        let mut worst = 0.0f64;
        for i in 0..400_000 {
            let x = i as f32 * 1e-5;
            worst = worst.max((ae.pow22(x) as f64 - (x as f64).powf(2.2)).abs() * 255.0);
        }
        assert!(worst < 0.01, "worst {worst} steps");
    }

    /// The cache gives back what it was given, colour by colour, past the races of filling it.
    #[test]
    fn cache_returns_the_metric() {
        let n = NativeSettings::default();
        let mut ae = Ae::default();
        ae.ready_cache(&n);
        let cam = cam_uniforms(&n);
        for pass in 0..2 {
            for r in (0..256).step_by(17) {
                for g in (0..256).step_by(13) {
                    for b in (0..256).step_by(11) {
                        let c = [r as u8, g as u8, b as u8];
                        assert_eq!(ae.perceived(c), perceived(c.map(|v| v as f32 * (1.0 / 255.0)), &cam), "pass {pass} at {c:?}");
                    }
                }
            }
        }
    }

}
