//! Toro nagashi: paper lanterns set adrift on the wave - the native app's own. Nagare is a flow, and on Obon's nights
//! (13 to 16 August, by the scene's clock - the override's and Season Pass's months count) lanterns are what flows:
//! each a warm paper box on a wooden float, a candle flickering inside, set adrift beyond the screen's right edge
//! and riding the wave's surface out past its left, in `lanternCrossSec`; `lanternCount` of them afloat at once, one
//! more every `lanternEverySec` or so while they are due, the ones afloat finishing their drift once they are not.
//! `lanterns` says when: Obon's nights, every night, always, or never; **Float now** sets a fleet adrift whatever the
//! calendar.
//!
//! Built on maru-chan's kit (`maru.rs`): where each floats is read off the wave's lines as the boat's place is,
//! eased, with a slow bob and a slow turn; its triangles go into the same list of corners - the float and the lid
//! painted, the paper a kind of its own, lit by its candle and nothing else, with a soft halo and a glint on the
//! water below it, added over the scene - and both renderers draw them in maru-chan's pass, after the boat and its
//! smoke, so a frame with lanterns costs maru-chan's copy of the frame and little more.

use std::f32::consts::TAU;

use chrono::{Datelike, NaiveDateTime};

use crate::backdrop::hour_of;
use crate::maru::{add, cross, dot, mul, normalize, sub, Corner, Frame, Maru, P3, FLOATS, GLOW, HALO, PAINT};
use crate::settings::NativeSettings;
use crate::wave::{Wave, CAMERA};

/// The lanterns' colours: the float's wood, the lid, the paper lit from within, and its light in the air and on the
/// water.
const WOOD: [f32; 4] = [0.30, 0.19, 0.11, 1.0];
const LID: [f32; 4] = [0.13, 0.09, 0.07, 1.0];
/// The paper by the candle at the bottom, and at the top, away from it.
const PAPER_LOW: [f32; 3] = [1.0, 0.88, 0.62];
const PAPER_HIGH: [f32; 3] = [1.0, 0.66, 0.32];
const LIGHT: [f32; 3] = [1.0, 0.76, 0.46];
/// How far past the screen's edges a lantern is born and gone, in its own widths.
const MARGIN: f32 = 1.5;

struct Lantern {
    /// Across the screen, -1 to 1 under the console's camera, and how fast it drifts leftwards, in that a second.
    across: f32,
    speed: f32,
    /// Its size, a share of lanternSize; its turn and how fast it turns; its bob's phase; its seed.
    size: f32,
    yaw: f32,
    spin: f32,
    bob: f32,
    seed: f32,
    /// Where it floats, eased: the wave's surface under it and its distance, in the world.
    height: Option<f32>,
    depth: f32,
}

#[derive(Default)]
pub struct Lanterns {
    afloat: Vec<Lantern>,
    next: f64,
    /// Float now: due whatever the calendar until this moment.
    until: f64,
    rng: u32,
    /// The frame's triangles, `FLOATS` a corner, in maru-chan's layout: none while none is afloat.
    pub out: Vec<f32>,
}

/// Whether `hour` lies in the night from `from` to `to` o'clock, which may cross midnight.
fn at_night(hour: f64, from: f64, to: f64) -> bool {
    if from <= to {
        hour >= from && hour < to
    } else {
        hour >= from || hour < to
    }
}

/// Whether `date` is one of Obon's days, 13 to 16 August.
fn obon(date: &NaiveDateTime) -> bool {
    date.month() == 8 && (13..=16).contains(&date.day())
}

/// Whether lanterns are due at `date` under `s`: by `lanterns`, on Obon's nights, every night, always or never.
pub fn due(s: &NativeSettings, date: &NaiveDateTime) -> bool {
    let night = at_night(hour_of(date), s.lanterns_from_hour, s.lanterns_to_hour);
    match s.lanterns.round() as i32 {
        1 => obon(date) && night,
        2 => night,
        3 => true,
        _ => false,
    }
}

impl Lanterns {
    fn random(&mut self) -> f32 {
        if self.rng == 0 {
            self.rng = 0x9e37_79b9;
        }
        self.rng ^= self.rng << 13;
        self.rng ^= self.rng >> 17;
        self.rng ^= self.rng << 5;
        (self.rng >> 8) as f32 / (1u32 << 24) as f32
    }

    /// How many are afloat.
    pub fn afloat(&self) -> usize {
        self.afloat.len()
    }

    /// Sets a fleet adrift now, whatever the calendar: due from now until the first has crossed.
    pub fn float_now(&mut self, now: f64, s: &NativeSettings) {
        self.until = now + s.lantern_cross_sec.max(1.0) * 1.1;
        self.next = now;
    }

    /// Moves them on, sets more adrift while they are due, and lays out the frame's triangles in `out`, which go
    /// after maru-chan's. `date` is the scene's moment.
    pub fn update(&mut self, wave: &mut Wave, f: &Frame, date: &NaiveDateTime) {
        let s = f.settings;
        self.out.clear();
        if f.width <= 0 || f.height <= 0 {
            return;
        }
        if s.lanterns.round() as i32 == 0 && f.now >= self.until {
            self.afloat.clear();
            return;
        }
        let dt = f.dt.clamp(0.0, 0.1) as f32;
        let aspect = f.width as f32 / f.height as f32;
        let p11 = 1.0 / (CAMERA.fovy as f32 * 0.5).tan();
        let p00 = p11 / aspect;
        let eye = [0.0, 0.0, (CAMERA.eye[2] - f.dolly) as f32];
        // Its height in pixels: its share of the screen's height, so a fixed size in the scene under the console's
        // projection, as maru-chan is.
        let size_px = (s.lantern_size.max(0.1) as f32 / 100.0 * f.height as f32).max(3.0);
        let margin = size_px / f.width as f32 * 2.0 * MARGIN;
        let due = due(s, date) || f.now < self.until;
        let wanted = s.lantern_count.round().clamp(0.0, 64.0) as usize;
        if due && self.afloat.len() < wanted && f.now >= self.next {
            let (r1, r2, r3, r4, r5) = (self.random(), self.random(), self.random(), self.random(), self.random());
            let cross = s.lantern_cross_sec.max(1.0) as f32;
            self.afloat.push(Lantern {
                across: 1.0 + margin,
                speed: (2.0 + 2.0 * margin) / cross * (0.85 + 0.3 * r1),
                size: 0.8 + 0.4 * r2,
                yaw: TAU * r3,
                spin: (0.04 + 0.08 * r4) * if r5 < 0.5 { -1.0 } else { 1.0 },
                bob: TAU * r5,
                seed: r1 * 0.7 + r4 * 0.3,
                height: None,
                depth: 0.0,
            });
            // The next a while after, give or take, so that they come singly.
            self.next = f.now + s.lantern_every_sec.max(0.0) * (0.6 + 0.8 * self.random() as f64);
        }
        for l in &mut self.afloat {
            l.across -= l.speed * dt;
            l.yaw = (l.yaw + l.spin * dt) % TAU;
        }
        self.afloat.retain(|l| l.across > -1.0 - margin);
        if self.afloat.is_empty() {
            return;
        }
        let ride = s.lantern_ride_depth.clamp(0.0, 1.0) as f32;
        let glow = s.lantern_glow.max(0.0) as f32;
        let t = f.now as f32;
        let ease = |v: f32, to: f32, rate: f32| v + (to - v) * (1.0 - (-dt * rate).exp());
        let view = crate::fourth_wall::view(s, aspect as f64);
        let (q00, q11) = view.map_or((p00, p11), |v| v.scales(aspect));
        let into = |v: P3| view.map_or(v, |c| c.to_view(v));
        let project = |v: P3| {
            let v = into(v);
            [q00 * v[0], q11 * v[1], 0.0, -v[2]]
        };
        let mut corners: Vec<(f32, [Corner; 3])> = Vec::with_capacity(self.afloat.len() * 24);
        let mut sprites: Vec<(f32, P3, [f32; 2], [f32; 4])> = Vec::with_capacity(self.afloat.len() * 2);
        for l in &mut self.afloat {
            if let Some((top, depth)) = Maru::read_wave(wave, l.across, p00, p11, ride) {
                match l.height {
                    None => {
                        l.height = Some(top);
                        l.depth = depth;
                    }
                    Some(h) => {
                        l.height = Some(ease(h, top, 1.5));
                        l.depth = ease(l.depth, depth, 0.8);
                    }
                }
            }
            let Some(height) = l.height else { continue };
            let distance = (eye[2] - l.depth).max(0.2);
            // Its height in the world, so that it is `size_px` high on the screen.
            let scale = size_px * l.size * 2.0 * distance / (p00 * f.width as f32);
            let bob = 0.05 * scale * (0.8 * t + l.bob).sin();
            let place = [l.across * distance / p00, height - 0.02 * scale + bob, l.depth];
            // The candle: a flicker of two slow waves, its own.
            let flicker = glow * (0.86 + 0.09 * (6.1 * t + l.seed * 31.0).sin() + 0.05 * (13.7 * t + l.seed * 17.0).sin());
            // Turned about its own axis, upright.
            let (sy, cy) = l.yaw.sin_cos();
            let axes: [P3; 3] = [[cy, 0.0, sy], [0.0, 1.0, 0.0], [-sy, 0.0, cy]];
            let turn = |p: P3| -> P3 { add(add(mul(axes[0], p[0]), mul(axes[1], p[1])), mul(axes[2], p[2])) };
            let to_view = |p: P3| sub(add(mul(turn(p), scale), place), eye);
            let mut model: Vec<[Corner; 3]> = Vec::with_capacity(24);
            // The float: a slab of wood, a little wider than the lantern.
            slab(&mut model, [-0.5, 0.0, -0.5], [0.5, 0.07, 0.5], WOOD, PAINT, 1.0);
            // The paper, lit from within: four sides from the float to the lid, a little wider at the top, brighter
            // towards the candle at the bottom.
            let (b, tp, y0, y1) = (0.30, 0.34, 0.07, 0.94);
            let paper = |bright: f32| {
                let k = 1.0 - bright;
                [PAPER_LOW[0] + (PAPER_HIGH[0] - PAPER_LOW[0]) * k, PAPER_LOW[1] + (PAPER_HIGH[1] - PAPER_LOW[1]) * k, PAPER_LOW[2] + (PAPER_HIGH[2] - PAPER_LOW[2]) * k, flicker * (0.75 + 0.4 * bright)]
            };
            for i in 0..4 {
                let (a0, a1) = (TAU * i as f32 / 4.0 + TAU / 8.0, TAU * (i + 1) as f32 / 4.0 + TAU / 8.0);
                let (c0, s0, c1, s1) = (a0.cos() * 1.4142, a0.sin() * 1.4142, a1.cos() * 1.4142, a1.sin() * 1.4142);
                let p = [[b * c0, y0, b * s0], [b * c1, y0, b * s1], [tp * c1, y1, tp * s1], [tp * c0, y1, tp * s0]];
                let n = normalize(cross(sub(p[1], p[0]), sub(p[3], p[0])));
                let k = |p: P3, bright: f32| Corner { p, n, c: paper(bright), kind: GLOW };
                model.push([k(p[0], 1.0), k(p[1], 1.0), k(p[2], 0.0)]);
                model.push([k(p[0], 1.0), k(p[2], 0.0), k(p[3], 0.0)]);
            }
            // The lid.
            slab(&mut model, [-0.38, 0.94, -0.38], [0.38, 1.0, 0.38], LID, PAINT, 1.0);
            // Into view, the faces turned away left out, sorted far to near with the others'.
            for tri in &model {
                let v: [P3; 3] = [to_view(tri[0].p), to_view(tri[1].p), to_view(tri[2].p)];
                let centre = mul(add(add(v[0], v[1]), v[2]), 1.0 / 3.0);
                let n = normalize(turn(tri[0].n));
                if dot(n, centre) >= 0.0 {
                    continue;
                }
                let depth = centre[2];
                let corner = |i: usize| Corner { p: v[i], n, c: tri[i].c, kind: tri[i].kind };
                corners.push((depth, [corner(0), corner(1), corner(2)]));
            }
            // Its light: a halo about the paper, and a glint on the water below it, both added over the scene.
            let centre = sub(add(place, [0.0, 0.5 * scale, 0.0]), eye);
            sprites.push((centre[2] + 0.01 * scale, centre, [1.6 * scale, 1.5 * scale], [LIGHT[0], LIGHT[1], LIGHT[2], 0.55 * flicker]));
            let below = sub(add(place, [0.0, -0.6 * scale, 0.0]), eye);
            sprites.push((below[2] - 0.01 * scale, below, [0.5 * scale, 1.2 * scale], [LIGHT[0], LIGHT[1], LIGHT[2], 0.4 * flicker]));
        }
        corners.sort_unstable_by(|a, b| a.0.total_cmp(&b.0));
        sprites.sort_unstable_by(|a, b| a.0.total_cmp(&b.0));
        let out = &mut self.out;
        out.reserve((corners.len() * 3 + sprites.len() * 6) * FLOATS);
        for (_, tri) in &corners {
            for c in tri {
                out.extend_from_slice(&project(c.p));
                out.extend_from_slice(&[c.n[0], c.n[1], c.n[2], c.kind]);
                out.extend_from_slice(&[c.p[0], c.p[1], c.p[2], 0.0]);
                out.extend_from_slice(&c.c);
            }
        }
        for (_, v, size, colour) in sprites {
            for (dx, dy) in [(-1.0f32, -1.0f32), (1.0, -1.0), (1.0, 1.0), (-1.0, -1.0), (1.0, 1.0), (-1.0, 1.0)] {
                out.extend_from_slice(&project(add(v, [dx * size[0], dy * size[1], 0.0])));
                out.extend_from_slice(&[dx, dy, 0.0, HALO]);
                out.extend_from_slice(&[v[0], v[1], v[2], 0.0]);
                out.extend_from_slice(&colour);
            }
        }
    }
}

/// A box from `lo` to `hi`, its six faces outward, each corner coloured `colour` at `bright`.
fn slab(out: &mut Vec<[Corner; 3]>, lo: P3, hi: P3, colour: [f32; 4], kind: f32, bright: f32) {
    let c = [colour[0], colour[1], colour[2], colour[3] * bright];
    let at = |i: usize| [if i & 1 == 0 { lo[0] } else { hi[0] }, if i & 2 == 0 { lo[1] } else { hi[1] }, if i & 4 == 0 { lo[2] } else { hi[2] }];
    // Each face: its four corners' bits, in order round it, and its normal.
    let faces: [([usize; 4], P3); 6] = [
        ([0, 4, 6, 2], [-1.0, 0.0, 0.0]),
        ([1, 3, 7, 5], [1.0, 0.0, 0.0]),
        ([0, 1, 5, 4], [0.0, -1.0, 0.0]),
        ([2, 6, 7, 3], [0.0, 1.0, 0.0]),
        ([0, 2, 3, 1], [0.0, 0.0, -1.0]),
        ([4, 5, 7, 6], [0.0, 0.0, 1.0]),
    ];
    for (q, n) in faces {
        let k = |i: usize| Corner { p: at(q[i]), n, c, kind };
        out.push([k(0), k(1), k(2)]);
        out.push([k(0), k(2), k(3)]);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn obon_nights() {
        let s = NativeSettings::default();
        let at = |m: u32, d: u32, h: u32| chrono::NaiveDate::from_ymd_opt(2007, m, d).unwrap().and_hms_opt(h, 0, 0).unwrap();
        assert!(due(&s, &at(8, 13, 22)));
        assert!(due(&s, &at(8, 16, 2)));
        assert!(!due(&s, &at(8, 12, 22)), "the night before");
        assert!(!due(&s, &at(8, 14, 12)), "Obon's noon");
        assert!(!due(&s, &at(8, 11, 1)), "the test date: no lanterns in the shots");
        let mut every = NativeSettings::default();
        every.lanterns = 2.0;
        assert!(due(&every, &at(3, 1, 23)));
        assert!(!due(&every, &at(3, 1, 9)));
        every.lanterns = 0.0;
        assert!(!due(&every, &at(8, 14, 23)));
    }

    #[test]
    fn night_crosses_midnight() {
        assert!(at_night(23.5, 19.0, 5.0));
        assert!(at_night(1.0, 19.0, 5.0));
        assert!(!at_night(12.0, 19.0, 5.0));
        assert!(at_night(12.0, 10.0, 14.0));
    }
}
