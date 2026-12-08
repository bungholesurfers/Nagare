//! The app's light on and through the wave, on the CPU: `sunglint.rs`'s clouds (SUN_SHADE), `wavelight.rs`'s lines of
//! the lit wave program - the sun's sheen, Nagare-maru's wake, the caustics, the clouds and the glass's depth - and
//! `shafts.rs`'s light in the water (SHAFT_FS), and what of the sun's is drawn under the camera's exposure onto the
//! composite (`sunglint::Under`: the share of the sheen over the wave, in `wave.rs`, and the star glints' sprites,
//! through `postprocess.rs`'s EXPOSED), each from the same structs the other renderers' uniforms are made of.

use super::fastmath as fm;
use super::raster::{self, Vert};
use super::{half, lanes, par, slots, Lanes, LANES};
use crate::disco::{EYE_Z, TAN_HALF_FOV};
use crate::shafts::Shafts;
use crate::sunglint::{Clouds, SHEET_HIGH};
use crate::wavelight::{Caustics, Wake, WaveLight, GLASS_DEPTH_MOST};

type V3 = [f32; 3];

#[inline(always)]
fn dot(a: V3, b: V3) -> f32 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
}

#[inline(always)]
pub(super) fn normalize(a: V3) -> V3 {
    let r = 1.0 / dot(a, a).sqrt();
    a.map(|x| x * r)
}

#[inline(always)]
fn fract(x: f32) -> f32 {
    x - fm::floor(x)
}

#[inline(always)]
fn smoothstep(e0: f32, e1: f32, x: f32) -> f32 {
    let t = ((x - e0) / (e1 - e0)).clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

#[inline(always)]
fn mix(a: f32, b: f32, t: f32) -> f32 {
    a + (b - a) * t
}

/// The hashes the programs share the shape of: `k` the multipliers, `add` what the dot product is offset by.
#[inline(always)]
fn hash2(p: [f32; 2], k: [f32; 2], add: f32) -> f32 {
    let mut p = [fract(p[0] * k[0]), fract(p[1] * k[1])];
    let d = p[0] * (p[1] + add) + p[1] * (p[0] + add);
    p = [p[0] + d, p[1] + d];
    fract((p[0] + p[1]) * p[0])
}

/// A value noise over `hash`'s lattice, smoothed between its corners.
#[inline(always)]
fn noise(p: [f32; 2], hash: impl Fn([f32; 2]) -> f32) -> f32 {
    let i = [fm::floor(p[0]), fm::floor(p[1])];
    let f = [p[0] - i[0], p[1] - i[1]].map(|f| f * f * (3.0 - 2.0 * f));
    let a = mix(hash(i), hash([i[0] + 1.0, i[1]]), f[0]);
    let b = mix(hash([i[0], i[1] + 1.0]), hash([i[0] + 1.0, i[1] + 1.0]), f[0]);
    mix(a, b, f[1])
}

#[inline(always)]
fn cloud_hash(p: [f32; 2]) -> f32 {
    // GLSL's mod: what is left over the lattice's repeat, below it (a 256th is exact).
    let m = p.map(|x| x - 256.0 * fm::floor(x * (1.0 / 256.0)));
    hash2(m, [0.1031, 0.1030], 33.33)
}

/// SUN_SHADE's sunShade: how much of the sun's light reaches `p` in the world, 1 under a clear sky.
pub fn sun_shade(c: &Clouds, p: V3) -> f32 {
    if c.amount <= 0.0 {
        return 1.0;
    }
    clouded(c, p[0], p[2])
}

/// sunShade under clouds, at (x, z) in the world.
#[inline(always)]
fn clouded(c: &Clouds, x: f32, z: f32) -> f32 {
    let q = [x * c.scale - c.drift, z * c.scale];
    let n = 0.6 * noise(q, cloud_hash) + 0.3 * noise([q[0] * 2.0 + 7.0, q[1] * 2.0 + 7.0], cloud_hash) + 0.1 * noise([q[0] * 4.0 + 3.0, q[1] * 4.0 + 3.0], cloud_hash);
    let edge = mix(0.75, 0.25, c.cover);
    1.0 - c.amount * smoothstep(edge - 0.22, edge + 0.22, n)
}

// `clouded` across lanes, a step at a time, each step over all eight at once: the same numbers.
// (Loops rather than `array::from_fn`, which is not always inlined, and `floor_lanes`: both so that the AVX2 copy is
// AVX2 throughout.)
#[inline(always)]
fn each(a: Lanes, f: impl Fn(f32) -> f32) -> Lanes {
    let mut o = [0.0; LANES];
    for l in 0..LANES {
        o[l] = f(a[l]);
    }
    o
}

#[inline(always)]
fn each2(a: Lanes, b: Lanes, f: impl Fn(f32, f32) -> f32) -> Lanes {
    let mut o = [0.0; LANES];
    for l in 0..LANES {
        o[l] = f(a[l], b[l]);
    }
    o
}

#[inline(always)]
fn fract_lanes(x: f32) -> f32 {
    x - fm::floor_lanes(x)
}

#[inline(always)]
fn cloud_hash_lanes(x: Lanes, y: Lanes) -> Lanes {
    let p0 = each(x, |x| fract_lanes((x - 256.0 * fm::floor_lanes(x * (1.0 / 256.0))) * 0.1031));
    let p1 = each(y, |y| fract_lanes((y - 256.0 * fm::floor_lanes(y * (1.0 / 256.0))) * 0.1030));
    let d = each2(p0, p1, |a, b| a * (b + 33.33) + b * (a + 33.33));
    let (p0, p1) = (each2(p0, d, |a, d| a + d), each2(p1, d, |b, d| b + d));
    each2(p0, p1, |a, b| fract_lanes((a + b) * a))
}

#[inline(always)]
fn noise_lanes(x: Lanes, y: Lanes) -> Lanes {
    let (ix, iy) = (each(x, fm::floor_lanes), each(y, fm::floor_lanes));
    let fx = each2(x, ix, |x, i| {
        let f = x - i;
        f * f * (3.0 - 2.0 * f)
    });
    let fy = each2(y, iy, |y, i| {
        let f = y - i;
        f * f * (3.0 - 2.0 * f)
    });
    let (ix1, iy1) = (each(ix, |i| i + 1.0), each(iy, |i| i + 1.0));
    let (h00, h10, h01, h11) = (cloud_hash_lanes(ix, iy), cloud_hash_lanes(ix1, iy), cloud_hash_lanes(ix, iy1), cloud_hash_lanes(ix1, iy1));
    let mut o = [0.0; LANES];
    for l in 0..LANES {
        o[l] = mix(mix(h00[l], h10[l], fx[l]), mix(h01[l], h11[l], fx[l]), fy[l]);
    }
    o
}

lanes! {
    /// The clouds' shade along eight lines of sight (`r` their ways, a unit into the picture, and `loss` what the
    /// water takes along each), read at SHAFT_FS's twelve places: as the program sums it.
    fn shade_lanes(c: &Clouds, r: [Lanes; 2], loss: Lanes, taps: &[f32; 12]) -> Lanes {
        let mut shade = [0.0f32; LANES];
        let edge = mix(0.75, 0.25, c.cover);
        for &t in taps {
            let z = each(loss, |l| t / l);
            let qx = each2(r[0], z, |r, z| r * z * c.scale - c.drift);
            let qy = each(z, |z| (EYE_Z - z) * c.scale);
            let n0 = noise_lanes(qx, qy);
            let n1 = noise_lanes(each(qx, |q| q * 2.0 + 7.0), each(qy, |q| q * 2.0 + 7.0));
            let n2 = noise_lanes(each(qx, |q| q * 4.0 + 3.0), each(qy, |q| q * 4.0 + 3.0));
            for l in 0..LANES {
                let n = 0.6 * n0[l] + 0.3 * n1[l] + 0.1 * n2[l];
                shade[l] += 1.0 - c.amount * smoothstep(edge - 0.22, edge + 0.22, n);
            }
        }
        shade.map(|s| s / 12.0)
    }
}

/// The lit program's pieces, worked out once a frame from the frame's lights.
pub struct Lit<'a> {
    pub p11: f32,
    pub aspect: f32,
    pub clouds: Clouds,
    sun: Option<(V3, f32, f32, f32)>,
    wake: Option<Wake>,
    caustics: Option<Caustics>,
    glass: Option<f32>,
    /// The disco ball's spots: the frustum, the gain, the pattern and its glow's taps.
    spots: Option<(super::disco::Frustum, f32, &'a super::disco::Gobo, [[f32; 2]; 16])>,
}

/// How many varyings the lit vertex program hands on: the console's six, the place in the world and the normal there,
/// and the clouds' shade.
pub const VARYINGS: usize = 13;

impl<'a> Lit<'a> {
    /// The lights `l` shines, the disco ball's spots read from `gobo` when it was baked.
    pub fn new(l: &WaveLight, gobo: Option<&'a super::disco::Gobo>) -> Self {
        Lit {
            p11: 1.0 / TAN_HALF_FOV,
            aspect: l.aspect.max(1e-3),
            clouds: l.clouds,
            sun: l.sun.map(|s| (s.dir, s.gain, s.sharpness, s.edge)),
            wake: l.wake.filter(|w| w.strength > 0.0),
            caustics: l.caustics.filter(|c| c.strength > 0.0),
            glass: l.glass.map(|g| g.edge),
            spots: l.spots.zip(gobo.filter(|g| g.baked())).map(|(s, g)| (super::disco::Frustum { ball: s.ball, axes: s.axes, range: s.range }, s.gain, g, super::disco::taps())),
        }
    }

    /// Only the camera and the clouds, as GLINT_VS takes them: the glint's aspect.
    pub fn for_glint(g: &crate::sunglint::SunGlint, clouds: Clouds) -> Self {
        Lit { aspect: g.aspect, ..Self::camera(clouds) }
    }

    /// Only the clouds, the camera at a square aspect: for the passes that set their own.
    pub fn camera(clouds: Clouds) -> Self {
        Lit { p11: 1.0 / TAN_HALF_FOV, aspect: 1.0, clouds, sun: None, wake: None, caustics: None, glass: None, spots: None }
    }

    pub fn glass(&self) -> bool {
        self.glass.is_some()
    }

    /// VS_BODY's: the place in the world and the normal there, from the mesh's clip-space record, and the clouds' shade.
    #[inline(always)]
    pub fn vertex(&self, p: [f32; 4], n: [f32; 4]) -> [f32; 7] {
        let world = [p[0] * self.aspect / self.p11, p[1] / self.p11, EYE_Z - p[3]];
        let normal = [n[0] * self.p11 / self.aspect, n[1] * self.p11, -n[2] * crate::sunglint::Z_OVER_W];
        [world[0], world[1], world[2], normal[0], normal[1], normal[2], sun_shade(&self.clouds, world)]
    }

    /// FS_BODY's and FS_TAIL's: `light` the console's, `v` the varyings past the console's (the place, the normal and
    /// the shade), `edge` the console's fade towards the sheet's edges (vParams.w), and the pixel's centre. Returns
    /// the light and the glass's depth. A pixel at a time, as the programs read: what `fragment_lanes` is held to.
    #[cfg(test)]
    fn fragment(&self, mut light: f32, v: &[f32], edge: f32, at: [f32; 2]) -> (f32, f32) {
        let world = [v[0], v[1], v[2]];
        let nw = normalize([v[3], v[4], v[5]]);
        let vw = normalize([-world[0], -world[1], EYE_Z - world[2]]);
        let facing = dot(nw, vw);
        let mist = (0.6 / facing.abs().max(0.05)).clamp(1.0, 3.0);
        let mut gain = 1.0;
        let shade = v[6];
        if let Some((dir, g, sharpness, look)) = self.sun {
            let h = normalize([dir[0] + vw[0], dir[1] + vw[1] + 1e-4, dir[2] + vw[2]]);
            gain += g * fm::pow(dot(nw, h).abs(), sharpness) * mix(1.0, mist, look) * shade;
        }
        if let Some(w) = &self.wake {
            gain += w.strength * wake(w, world);
        }
        light *= gain;
        if let Some(c) = &self.caustics {
            let at = [(world[0] - c.slant[0] * world[2]) * c.scale, (world[1] - c.slant[1] * world[2]) * c.scale];
            light *= (1.0 + c.strength * shade * (caustic(c, at) - 1.0)).max(0.0);
        }
        if self.clouds.amount > 0.0 {
            light *= mix(1.0, shade, self.clouds.shade);
        }
        let glass = match self.glass {
            Some(most) => {
                let depth = edge * (1.0 / facing.abs().max(1e-3)).min(most) / GLASS_DEPTH_MOST;
                (depth + (hash2(at, [0.1031, 0.1030], 33.33) - 0.5) / 255.0).max(0.0)
            }
            None => 0.0,
        };
        (light, glass)
    }
}

/// Three lanes' vectors made units.
#[inline(always)]
fn unit_lanes(a: [Lanes; 3]) -> [Lanes; 3] {
    let mut o = a;
    for l in 0..LANES {
        let r = 1.0 / (a[0][l] * a[0][l] + a[1][l] * a[1][l] + a[2][l] * a[2][l]).sqrt();
        for k in 0..3 {
            o[k][l] = a[k][l] * r;
        }
    }
    o
}

#[inline(always)]
fn dot_lanes(a: &[Lanes; 3], b: &[Lanes; 3]) -> Lanes {
    let mut o = [0.0; LANES];
    for l in 0..LANES {
        o[l] = a[0][l] * b[0][l] + a[1][l] * b[1][l] + a[2][l] * b[2][l];
    }
    o
}

lanes! {
    /// `Lit::fragment` for eight pixels at once, a step at a time over all of them: `light` the console's, `v` the
    /// lit program's varyings, `x` the first pixel's column and `y` the row. The same numbers.
    pub fn fragment_lanes(lit: &Lit, light: Lanes, v: &[Lanes; VARYINGS], xs: &[usize; LANES], ys: &[usize; LANES]) -> (Lanes, Lanes) {
        let world = [v[6], v[7], v[8]];
        let nw = unit_lanes([v[9], v[10], v[11]]);
        let vw = unit_lanes([each(world[0], |x| -x), each(world[1], |y| -y), each(world[2], |z| EYE_Z - z)]);
        let facing = dot_lanes(&nw, &vw);
        let mist = each(facing, |f| (0.6 / f.abs().max(0.05)).clamp(1.0, 3.0));
        let shade = v[12];
        let mut gain = [1.0f32; LANES];
        if let Some((dir, g, sharpness, look)) = lit.sun {
            let h = unit_lanes([each(vw[0], |x| dir[0] + x), each(vw[1], |y| dir[1] + y + 1e-4), each(vw[2], |z| dir[2] + z)]);
            let nh = dot_lanes(&nw, &h);
            let p = fm::pow_lanes(each(nh, f32::abs), sharpness);
            for l in 0..LANES {
                gain[l] += g * p[l] * mix(1.0, mist[l], look) * shade[l];
            }
        }
        if let Some((f, s, gobo, taps)) = &lit.spots {
            // The disco ball's pattern, the sheet scattering it back and letting it through, as the lit wave's pass
            // has it (FS_BODY).
            for l in 0..LANES {
                let Some((g, to, d2)) = gobo.light(f, [world[0][l], world[1][l], world[2][l]], taps) else { continue };
                let (n, v) = ([nw[0][l], nw[1][l], nw[2][l]], [vw[0][l], vw[1][l], vw[2][l]]);
                let back = dot(n, to).abs();
                let through = fm::pow(dot(to, v).max(0.0), 6.0);
                gain[l] += (g[0] * 0.2126 + g[1] * 0.7152 + g[2] * 0.0722) * (s / d2) * (0.6 * back + 0.9 * through) * mist[l];
            }
        }
        if let Some(w) = &lit.wake {
            for l in 0..LANES {
                gain[l] += w.strength * wake(w, [world[0][l], world[1][l], world[2][l]]);
            }
        }
        let mut light = each2(light, gain, |a, g| a * g);
        if let Some(c) = &lit.caustics {
            for l in 0..LANES {
                let at = [(world[0][l] - c.slant[0] * world[2][l]) * c.scale, (world[1][l] - c.slant[1] * world[2][l]) * c.scale];
                light[l] *= (1.0 + c.strength * shade[l] * (caustic(c, at) - 1.0)).max(0.0);
            }
        }
        if lit.clouds.amount > 0.0 {
            light = each2(light, shade, |a, s| a * mix(1.0, s, lit.clouds.shade));
        }
        let mut glass = [0.0; LANES];
        if let Some(most) = lit.glass {
            // FS_TAIL's hash, at the pixels' centres, as `hash2` has it.
            for l in 0..LANES {
                let depth = v[5][l] * (1.0 / facing[l].abs().max(1e-3)).min(most) / GLASS_DEPTH_MOST;
                let p1 = fract_lanes((ys[l] as f32 + 0.5) * 0.1030);
                let p0 = fract_lanes((xs[l] as f32 + 0.5) * 0.1031);
                let d = p0 * (p1 + 33.33) + p1 * (p0 + 33.33);
                let (q0, q1) = (p0 + d, p1 + d);
                glass[l] = (depth + (fract_lanes((q0 + q1) * q0) - 0.5) / 255.0).max(0.0);
            }
        }
        (light, glass)
    }
}

fn wake_hash(p: [f32; 2]) -> f32 {
    hash2(p, [443.897, 441.423], 19.19)
}

/// The wake's light at `world`, as FS_BODY works it out, before its strength.
fn wake(w: &Wake, world: V3) -> f32 {
    let length = w.length.max(1e-4);
    let rel = [(world[0] - w.at[0]) / length, (world[1] - w.at[1]) / length, (world[2] - w.at[2]) / length];
    let behind = -rel[0];
    let side = rel[2].abs();
    let (t, trail) = (w.time, w.trail.max(0.05));
    let sq = |x: f32| x * x;
    if behind > 0.25 {
        let s = (behind - 0.45).max(0.0);
        let open = smoothstep(0.25, 0.7, behind);
        let fade = fm::exp(-s / trail) * open;
        let edge = 0.36 * s + 0.16;
        let arm = fm::exp(-sq((side - edge) / (0.10 + 0.05 * s)));
        let feather = sq(0.5 + 0.5 * (6.2832 * (1.6 * s - 2.2 * side) - t * 5.0).cos());
        let inner = fm::exp(-sq((side - 0.19 * s - 0.11) / (0.06 + 0.03 * s)));
        let within = 1.0 - smoothstep(0.55 * edge, edge, side);
        let a = 0.5 + 0.5 * (6.2832 * (1.25 * s + 0.9 * side * side / (s + 0.6)) - t * 4.0).cos();
        let across = a * a * a;
        let track = fm::exp(-side * side * 30.0);
        let rough = noise([s * 7.0 - t * 1.6, rel[2] * 16.0], wake_hash) * 0.65 + noise([s * 17.0 - t * 2.7, rel[2] * 37.0 + 3.1], wake_hash) * 0.35;
        let churn = track * fm::exp(-s * 0.9) * (0.35 + 1.1 * rough);
        let foam = smoothstep(0.72, 0.9, noise([s * 26.0 - t * 3.3, rel[2] * 55.0 + 7.7], wake_hash)) * fm::exp(-side * side * 14.0) * fm::exp(-s * 0.6);
        fade * (1.5 * arm * (0.45 + 0.55 * feather) + 0.45 * inner + 0.3 * within * across * fm::exp(-s * 0.35) + 0.5 * churn + 0.7 * foam)
    } else if behind < -0.3 {
        let ahead = -behind;
        0.55 * fm::exp(-sq((ahead - 0.5 - 0.5 * side) / 0.07)) * fm::exp(-side * side * 5.0) * smoothstep(0.3, 0.42, ahead)
    } else {
        0.0
    }
}

/// CAUSTIC's ripples: their ways and how fine each is.
const RIPPLE: [([f32; 2], f32); 5] =
    [([0.764842, 0.644218], 1.0), ([-0.999134, 0.041618], 1.41), ([0.708618, -0.705593], 1.82), ([-0.045891, 0.998946], 2.23), ([-0.640940, -0.767591], 2.64)];

/// ripples(): the surface's slope and its curvature (xx, yy, xy) at `q`.
fn ripples(c: &Caustics, q: [f32; 2]) -> ([f32; 2], V3) {
    let phases = [c.phases[0], c.phases[1], c.phases[2], c.phases[3], c.phases[4]];
    let (mut g, mut hs) = ([0.0f32; 2], [0.0f32; 3]);
    for ((d, k), phase) in RIPPLE.iter().zip(phases) {
        let ph = (d[0] * q[0] + d[1] * q[1]) * k + phase;
        let (s, co) = ph.sin_cos();
        g = [g[0] + d[0] * (co / k), g[1] + d[1] * (co / k)];
        hs = [hs[0] - s * d[0] * d[0], hs[1] - s * d[1] * d[1], hs[2] - s * d[0] * d[1]];
    }
    (g, hs)
}

fn gathered(c: &Caustics, at: [f32; 2], g0: [f32; 2], focus: f32) -> f32 {
    let (_, hs) = ripples(c, [at[0] - focus * g0[0], at[1] - focus * g0[1]]);
    let det = (1.0 + focus * hs[0]) * (1.0 + focus * hs[1]) - focus * focus * hs[2] * hs[2];
    (1.0 / (det * det + 0.04).sqrt() / 1.17).min(4.0)
}

fn caustic(c: &Caustics, at: [f32; 2]) -> f32 {
    let (g, _) = ripples(c, at);
    let mut v = gathered(c, at, g, c.focus);
    if c.blend > 0.0 {
        v = mix(v, gathered(c, at, g, c.focus2), c.blend);
    }
    v
}

/// EXPOSED: a light of the app's own in the composite's units, exposed as the composite exposed it, and added to the
/// screen it wrote (ONE, ONE) with its share of the glare's mask - into 8 bits, or half floats under a native
/// tonemapper.
#[derive(Clone, Copy)]
pub struct Exposed {
    exposure: f32,
    wsr: f32,
    threshold: f32,
    gamma: f32,
    tonemapped: bool,
}

impl Exposed {
    /// `boost` what auto exposure adds to EXPOSURE.
    pub fn new(e: &crate::postprocess::Expose, boost: f32) -> Self {
        Exposed { exposure: e.exposure + boost, wsr: e.white_sqr_rcp, threshold: e.threshold, gamma: e.gamma, tonemapped: e.tonemapped }
    }

    #[inline(always)]
    pub fn add(&self, light: V3, px: &mut [f32; 4]) {
        let x = light.map(|l| self.exposure * l.max(0.0));
        let t = x.map(|x| x * (1.0 + x * self.wsr) / (1.0 + x));
        let top = t[0].max(t[1].max(t[2]));
        let mask = if top > 0.0 { ((top - self.threshold) * top / (8.0 * top.min(1.0))).clamp(0.0, 1.0) } else { 0.0 };
        let add = if self.tonemapped { [x[0], x[1], x[2], mask] } else { [self.gamma * t[0], self.gamma * t[1], self.gamma * t[2], mask] };
        for k in 0..4 {
            px[k] = if self.tonemapped { half(px[k] + add[k]) } else { fm::unorm8(px[k] + add[k]) as f32 * (1.0 / 255.0) };
        }
    }
}

/// The star glints' sprites (`sunglint::Stars`'s `out`, in maru-chan's layout), STAR_VS and STAR_FS, onto `screen`.
pub fn draw_stars(stars: &[f32], clouds: &Clouds, ex: &Exposed, w: usize, h: usize, screen: &mut [[f32; 4]]) {
    const FLOATS: usize = crate::maru::FLOATS;
    let verts: Vec<Vert<6>> = stars
        .as_chunks::<FLOATS>()
        .0
        .iter()
        .map(|r| {
            let shade = sun_shade(clouds, [r[8], r[9], r[10]]);
            Vert::new([r[0], r[1], r[2], r[3]], [r[4], r[5], r[12], r[13], r[14], r[15] * shade], w, h)
        })
        .collect();
    let tris: Vec<[u32; 3]> = (0..verts.len() as u32 / 3).map(|k| [3 * k, 3 * k + 1, 3 * k + 2]).collect();
    raster::draw(&verts, &tris, w, h, screen, |v, px, _, _| {
        let uv = [0.9659 * v[0] + 0.2588 * v[1], -0.2588 * v[0] + 0.9659 * v[1]];
        let r = (uv[0] * uv[0] + uv[1] * uv[1]).sqrt();
        let core = fm::exp(-r * r * 110.0) * 2.4;
        let halo = 0.22 / (1.0 + 60.0 * r * r) * smoothstep(1.0, 0.5, r);
        let q = [uv[0].abs(), uv[1].abs()];
        let ray = |a: f32, b: f32, k: f32, along: f32, p: f32| fm::exp(-a * k) * fm::pow((1.0 - b * along).max(0.0), p);
        let rays = ray(q[1], q[0], 85.0, 1.0, 2.2) + ray(q[0], q[1], 85.0, 1.0, 2.2);
        let dg = [(0.7071 * uv[0] + 0.7071 * uv[1]).abs(), (-0.7071 * uv[0] + 0.7071 * uv[1]).abs()];
        let brief = ray(dg[1], dg[0], 130.0, 2.2, 2.4) + ray(dg[0], dg[1], 130.0, 2.2, 2.4);
        let fringe_mix = 0.3 * smoothstep(0.15, 0.7, r);
        let colour = [v[2], v[3], v[4]];
        let star: V3 = std::array::from_fn(|c| {
            let fringe = 0.5 + 0.5 * (6.2832 * (r * 1.3 + [0.0, 0.33, 0.67][c])).cos();
            colour[c] * (core + halo) + colour[c] * mix(1.0, fringe, fringe_mix) * rays + colour[c] * 0.35 * brief
        });
        ex.add(star.map(|s| s * v[5]), px);
    });
}

/// GLINT_FS's sheen at a place of the wave: `v` its place in the world, its normal there and the clouds' shade.
#[inline(always)]
pub fn sheen(g: &crate::sunglint::SunGlint, colour: V3, v: &[f32]) -> V3 {
    let n = normalize([v[3], v[4], v[5]]);
    let to_eye = normalize([-v[0], -v[1], EYE_Z - v[2]]);
    let h = normalize([g.sun[0] + to_eye[0], g.sun[1] + to_eye[1] + 1e-4, g.sun[2] + to_eye[2]]);
    let s = fm::pow(dot(n, h).abs(), g.sharpness);
    let mist = mix(1.0, (0.6 / dot(n, to_eye).abs().max(0.05)).clamp(1.0, 3.0), g.edge);
    colour.map(|c| c * s * mist * v[6])
}

#[inline(always)]
fn cross(a: V3, b: V3) -> V3 {
    [a[1] * b[2] - a[2] * b[1], a[2] * b[0] - a[0] * b[2], a[0] * b[1] - a[1] * b[0]]
}

/// FLAKE_FS's uniforms: a cell's size on the screen in pixels, a glint's radius there, the sharpness, the spread, the
/// sun's colour with the strength in it, how far a flake's own colour strays, and the way to the sun.
pub struct FlakeLook {
    cell: f32,
    radius: f32,
    sharpness: f32,
    spread: f32,
    colour: V3,
    stray: f32,
    sun: V3,
    /// The layer's seed in its cells' hash (`FLAKE_LAYER_SEED` times the layer).
    seed: u32,
}

impl FlakeLook {
    /// For a frame `height` pixels high, as `Flakes::uniforms` sizes them.
    pub fn new(f: &crate::sunglint::Flakes, sun: V3, height: f32) -> Self {
        FlakeLook {
            cell: height / f.density.max(1.0),
            radius: (0.5 * f.size / 100.0 * height).max(0.6),
            sharpness: f.sharpness,
            spread: f.spread,
            colour: f.colour,
            stray: f.stray,
            sun,
            seed: f.layer.wrapping_mul(crate::sunglint::FLAKE_LAYER_SEED),
        }
    }

    /// FLAKE_FS's light at a pixel: `v` the varyings (the sheet's coordinates, the place, the normal, the edge and
    /// the clouds' shade), `ddx` and `ddy` their derivatives.
    pub fn light(&self, v: &[f32; 9], ddx: &[f32; 9], ddy: &[f32; 9]) -> V3 {
        let n = normalize([v[5], v[6], v[7]]);
        let to_eye = normalize([-v[2], -v[3], EYE_Z - v[4]]);
        let h = normalize([self.sun[0] + to_eye[0], self.sun[1] + to_eye[1] + 1e-4, self.sun[2] + to_eye[2]]);
        let c = cross(n, [0.0, 0.0, 1.0]);
        let t1 = normalize([c[0] + 1e-5, c[1], c[2]]);
        let t2 = cross(n, t1);
        let (a, b) = ([ddx[0], ddx[1]], [ddy[0], ddy[1]]);
        let squeeze = (a[0] * a[0] + a[1] * a[1]).sqrt().max((b[0] * b[0] + b[1] * b[1]).sqrt()).max(1e-6);
        let level = -(fm::log2(self.cell * squeeze));
        let whole = fm::floor(level);
        let part = level - whole;
        let cells = fm::exp2(whole);
        let sheet = [v[0], v[1]];
        let one = self.one(cells, sheet, a, b, n, t1, t2, h);
        let two = self.one(cells * 2.0, sheet, a, b, n, t1, t2, h);
        std::array::from_fn(|k| self.colour[k] * (one[k] * (1.0 - part) + two[k] * part) * v[8])
    }

    /// flakes(): the light of the flake in this pixel's cell, `cells` to a line of the mesh.
    #[allow(clippy::too_many_arguments)]
    fn one(&self, cells: f32, sheet: [f32; 2], a: [f32; 2], b: [f32; 2], n: V3, t1: V3, t2: V3, h: V3) -> V3 {
        use super::grain::hash as bits;
        let g = [sheet[0] * cells, sheet[1] * cells];
        let cell = [fm::floor(g[0]), fm::floor(g[1])];
        let f = [g[0] - cell[0], g[1] - cell[1]];
        let hh = bits(cell[0] as u32 ^ bits(cell[1] as u32 ^ bits((cells as u32).wrapping_add(self.seed))));
        let i = bits(hh.wrapping_add(1));
        let r = [(hh & 0xffff) as f32, (hh >> 16) as f32, (i & 0xffff) as f32, (i >> 16) as f32].map(|x| x / 65535.0);
        let w = fract(r[2] * 5.3 + r[3] * 9.7) - 0.5;
        let loose = normalize(std::array::from_fn(|k| (r[2] - 0.5) * t1[k] + (r[3] - 0.5) * t2[k] + w * n[k] + 1e-4 * n[k]));
        let lie = normalize(std::array::from_fn(|k| mix(n[k], loose[k], self.spread)));
        let lit = fm::pow(dot(lie, h).abs(), self.sharpness);
        if lit < 0.004 {
            return [0.0; 3];
        }
        let d = [(f[0] - (0.3 + 0.4 * r[0])) / cells, (f[1] - (0.3 + 0.4 * r[1])) / cells];
        let det = a[0] * b[1] - a[1] * b[0];
        let det = if det.abs() > 1e-12 { det } else { 1e-12 };
        let px = [(d[0] * b[1] - d[1] * b[0]) / det, (a[0] * d[1] - a[1] * d[0]) / det];
        let rim = f[0].min(1.0 - f[0]).min(f[1].min(1.0 - f[1]));
        let glint = fm::exp(-(px[0] * px[0] + px[1] * px[1]) / (self.radius * self.radius)) * smoothstep(0.0, 0.12, rim);
        let hue = fract(r[0] * 7.31 + r[1] * 3.17);
        std::array::from_fn(|k| {
            let hue = 0.5 + 0.5 * (6.2832 * (hue + [0.0, 0.33, 0.67][k])).cos();
            mix(1.0, 2.0 * hue, self.stray) * (lit * glint)
        })
    }
}

lanes! {
    /// GLARE_SOURCE_FS for eight pixels at once: `v` the place, the normal, the clouds' shade and the sheet's fade.
    pub fn glare_source_lanes(v: &[Lanes; 8], sun: V3, sharpness: f32) -> Lanes {
        let n = unit_lanes([v[3], v[4], v[5]]);
        let to_eye = unit_lanes([each(v[0], |x| -x), each(v[1], |y| -y), each(v[2], |z| EYE_Z - z)]);
        let h = unit_lanes([each(to_eye[0], |x| sun[0] + x), each(to_eye[1], |y| sun[1] + y + 1e-4), each(to_eye[2], |z| sun[2] + z)]);
        let d = dot_lanes(&n, &h);
        let mut o = [0.0; LANES];
        for l in 0..LANES {
            o[l] = fm::pow(d[l].abs(), sharpness) * v[7][l] * v[6][l];
        }
        o
    }
}

/// The light in the water's small buffer (shafts.rs's SHAFT_FS), in half floats as its target holds them.
pub struct Volume {
    pub w: usize,
    pub h: usize,
    pub texels: Vec<[f32; 1]>,
}

impl Volume {
    pub fn new() -> Self {
        Volume { w: 0, h: 0, texels: Vec::new() }
    }

    /// Fills the buffer with `sh`'s light, sized as its pass sizes it.
    pub fn draw(&mut self, sh: &Shafts) {
        let (w, h) = sh.size();
        let (w, h) = (w as usize, h as usize);
        if (self.w, self.h) != (w, h) {
            (self.w, self.h) = (w, h);
            self.texels = vec![[0.0]; w * h];
        }
        let p11 = 1.0 / TAN_HALF_FOV;
        let aspect = sh.aspect.max(1e-3);
        let (rate, fall, top) = (1.0 / sh.depth, sh.fall, 0.5 * SHEET_HIGH);
        let slant = [sh.sun[0] / sh.sun[2], sh.sun[1] / sh.sun[2]];
        // The clouds' places along a line of sight, before the loss: each holds as much of its light as the next.
        let taps: [f32; 12] = std::array::from_fn(|j| -(1.0 - (j as f32 + 0.5) / 12.0).ln());
        const ROWS: usize = 4;
        let rows = slots(&mut self.texels, ROWS * w);
        let ray = |i: usize, ndc_y: f32| [((i as f32 + 0.5) / w as f32 * 2.0 - 1.0) * aspect / p11, ndc_y / p11];
        let loss_at = |r: [f32; 2]| (rate - r[1] * fall).max(0.25 * rate);
        par(rows.len(), &|k| {
            let part = rows[k].lock().unwrap().take().unwrap();
            let mut shades = vec![1.0f32; w.next_multiple_of(LANES)];
            for (jj, row) in part.chunks_mut(w).enumerate() {
                let ndc_y = ((k * ROWS + jj) as f32 + 0.5) / h as f32 * 2.0 - 1.0;
                // The clouds, eight lines of sight at a time (past the row's end, lines that are not drawn).
                if sh.clouds.amount > 0.0 {
                    for (at, s) in shades.as_chunks_mut::<LANES>().0.iter_mut().enumerate() {
                        let rs: [[f32; 2]; LANES] = std::array::from_fn(|l| ray(at * LANES + l, ndc_y));
                        let r = [rs.map(|r| r[0]), rs.map(|r| r[1])];
                        s.copy_from_slice(&shade_lanes(&sh.clouds, r, rs.map(loss_at), &taps));
                    }
                }
                for (i, out) in row.iter_mut().enumerate() {
                    let r = ray(i, ndc_y);
                    let v = [r[0] + slant[0], r[1] + slant[1]];
                    let loss = loss_at(r);
                    let clear = fm::exp(-top * fall) * rate / loss;
                    let mut rays = 0.0;
                    for ray in &sh.rays {
                        let b = ray[0] * v[0] + ray[1] * v[1];
                        rays += (ray[2] * loss + ray[3] * b) * loss / (loss * loss + b * b);
                    }
                    let shade = shades[i];
                    let look = normalize([r[0], r[1], -1.0]);
                    let to = |c: f32| fm::pow((0.5 + 0.5 * c).max(0.0), sh.to_sun);
                    let to_sun = mix(to(dot(look, sh.sun)), to(look[1]), sh.sky);
                    let rays = 0.5 * (rays + (rays * rays + 0.05).sqrt());
                    *out = [half(sh.strength * to_sun * clear * (shade * (1.0 + rays) - sh.base))];
                }
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The hash as GLSL writes it, step by step, against the one shape the three share.
    #[test]
    fn hash_is_the_programs() {
        for (x, y) in [(0.5f32, 0.5f32), (123.5, 77.5), (1919.5, 1079.5), (-3.25, 8.75)] {
            let mut p = [fract(x * 0.1031), fract(y * 0.1030)];
            let d = p[0] * (p[1] + 33.33) + p[1] * (p[0] + 33.33);
            p = [p[0] + d, p[1] + d];
            assert_eq!(fract((p[0] + p[1]) * p[0]), hash2([x, y], [0.1031, 0.1030], 33.33));
        }
    }

    /// The lit program's fragments eight at a time are the same, to the bit, as one at a time, with every light on.
    #[test]
    fn lanes_are_the_pixels() {
        use crate::wavelight::{Glass, Sun};
        let light = WaveLight {
            aspect: 16.0 / 9.0,
            sun: Some(Sun { dir: normalize([0.3, 0.5, -1.0]), gain: 1.5, sharpness: 16.0, edge: 1.0 }),
            spots: None,
            wake: Some(Wake { at: [0.2, -0.3, -6.0], length: 0.8, strength: 0.7, trail: 3.0, time: 12.5 }),
            caustics: Some(Caustics { strength: 0.3, scale: 0.9, focus: 0.6, blend: 0.4, focus2: 0.3, phases: [0.1, 1.2, 2.3, 3.4, 4.5, 0.0], slant: [0.2, -0.4] }),
            clouds: Clouds { amount: 1.0, cover: 0.5, scale: 0.2, drift: 3.0, shade: 0.1 },
            glass: Some(Glass { absorb: [0.1, 0.05, 0.02], own: 0.5, edge: 4.0 }),
            shafts: None,
        };
        let lit = Lit::new(&light, None);
        let mut seed = 1u32;
        let mut next = || {
            seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            (seed >> 8) as f32 / 16_777_216.0
        };
        for round in 0..200 {
            let v: [Lanes; VARYINGS] = std::array::from_fn(|i| {
                std::array::from_fn(|_| match i {
                    6 | 7 => next() * 4.0 - 2.0,
                    8 => -4.0 - next() * 6.0,
                    9..=11 => next() * 2.0 - 1.0,
                    _ => next(),
                })
            });
            let base: Lanes = std::array::from_fn(|_| next());
            let (x, y) = (round * 8 % 1900, round * 37 % 1080);
            let (xs, ys) = (std::array::from_fn(|l| x + l), [y; LANES]);
            let (lights, glass) = fragment_lanes(&lit, base, &v, &xs, &ys);
            for l in 0..LANES {
                let more: Vec<f32> = (6..VARYINGS).map(|i| v[i][l]).collect();
                let (a, g) = lit.fragment(base[l], &more, v[5][l], [(x + l) as f32 + 0.5, y as f32 + 0.5]);
                assert_eq!((a.to_bits(), g.to_bits()), (lights[l].to_bits(), glass[l].to_bits()), "round {round}, lane {l}");
            }
        }
    }

    #[test]
    fn clear_sky_shades_nothing() {
        assert_eq!(sun_shade(&Clouds::default(), [1.0, 2.0, 3.0]), 1.0);
        let c = Clouds { amount: 1.0, cover: 0.5, scale: 0.2, drift: 3.0, shade: 0.1 };
        for z in 0..50 {
            let s = sun_shade(&c, [z as f32 * 0.37, 0.0, z as f32 * -0.71]);
            assert!((0.0..=1.0).contains(&s));
        }
    }
}
