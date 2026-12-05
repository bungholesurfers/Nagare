//! The disco ball's spots for Nagare's renderer (disco.rs): the pattern the ball projects, baked a light at a time
//! over every tile of the spots' tiling (GOBO_VS and GOBO_FS) into GOBO texels square of half floats, as its target
//! holds them; the wave lit by it (LIT_VS and LIT_FS), added over the canvas; and the pattern as the wave's own shading
//! reads it (wavelight.rs's spots, in `sun::Lit`).

use super::fastmath as fm;
use super::post::sample;
use super::raster::{self, Vert};
use super::half;
use crate::disco::{Disco, EYE_Z, GOBO, LIT_GAIN, STRIP, TAN_HALF_FOV};
use crate::wave::{self, Wave};

type V3 = [f32; 3];

fn dot(a: V3, b: V3) -> f32 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
}

fn smoothstep(e0: f32, e1: f32, x: f32) -> f32 {
    let t = ((x - e0) / (e1 - e0)).clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

/// The pattern, while the ball throws spots: GOBO texels square, rows bottom first.
#[derive(Default)]
pub struct Gobo {
    texels: Vec<[f32; 3]>,
    baked: bool,
}

/// What the pattern's program takes for one light (`Disco::gobo_uniforms`).
#[derive(Default)]
struct Bake {
    turn: [V3; 3],
    light: V3,
    colour: V3,
    which: f32,
    look: V3,
    axes: [V3; 3],
    range: [f32; 4],
}

impl Bake {
    fn new(uniforms: Vec<(&'static str, Vec<f32>)>) -> Self {
        let mut b = Bake::default();
        let v3 = |v: &[f32]| [v[0], v[1], v[2]];
        for (name, v) in uniforms {
            match name {
                "uTurnX" => b.turn[0] = v3(&v),
                "uTurnY" => b.turn[1] = v3(&v),
                "uTurnZ" => b.turn[2] = v3(&v),
                "uLight" => b.light = v3(&v),
                "uLightColour" => b.colour = v3(&v),
                "uWhich" => b.which = v[0],
                "uLook" => b.look = v3(&v),
                "uPX" => b.axes[0] = v3(&v),
                "uPY" => b.axes[1] = v3(&v),
                "uPZ" => b.axes[2] = v3(&v),
                "uRange" => b.range = [v[0], v[1], v[2], v[3]],
                _ => {}
            }
        }
        b
    }

    fn turn(&self, v: V3) -> V3 {
        let [x, y, z] = self.turn;
        std::array::from_fn(|k| x[k] * v[0] + y[k] * v[1] + z[k] * v[2])
    }

    /// Where a way out of the ball lands on the pattern, -1 to 1 across it, and how far along the frustum's axis it is.
    fn at(&self, d: V3) -> ([f32; 2], f32) {
        let z = dot(d, self.axes[2]);
        let r = self.range;
        let to = |a: f32, lo: f32, hi: f32| (a / z.max(1e-4) - lo) / (hi - lo) * 2.0 - 1.0;
        ([to(dot(d, self.axes[0]), r[0], r[2]), to(dot(d, self.axes[1]), r[1], r[3])], z)
    }

    /// GOBO_VS for one tile: its quad's four corners on the pattern and its colour, or None where it draws nowhere.
    fn tile(&self, t: &[f32; 8]) -> Option<([[f32; 2]; 4], V3)> {
        let n = self.turn([t[2], t[3], t[4]]);
        let lit = dot(n, self.light);
        let d: V3 = std::array::from_fn(|k| 2.0 * lit * n[k] - self.light[k]);
        let (mid, z) = self.at(d);
        if lit < 0.05 || z <= 0.02 || mid[0].abs() > 1.1 || mid[1].abs() > 1.1 {
            return None;
        }
        let (lat, lon) = (t[0], t[1]);
        let east = self.turn([-lon.sin(), 0.0, lon.cos()]);
        let north = self.turn([-lat.sin() * lon.cos(), lat.cos(), -lat.sin() * lon.sin()]);
        let across = |s: V3| -> V3 {
            let along = dot(s, d);
            let a: V3 = std::array::from_fn(|k| s[k] - d[k] * along);
            let l = dot(a, a).sqrt();
            let scale = (0.5 + 0.5 * l) * self.look[0] / l.max(1e-4);
            a.map(|c| c * scale)
        };
        let (a1, a2) = (across(east), across(north));
        let mut corners = [[0.0; 2]; 4];
        for (k, out) in corners.iter_mut().enumerate() {
            let (cx, cy) = (STRIP[2 * k], STRIP[2 * k + 1]);
            let c: V3 = std::array::from_fn(|i| d[i] + a1[i] * cx + a2[i] * cy);
            // A corner behind the frustum's apex is sent off the pattern on the GPU, which leaves its quad torn: a
            // tile that far round is left out whole.
            let (at, cz) = self.at(c);
            if cz <= 0.02 {
                return None;
            }
            *out = at;
        }
        let tint = if self.which < 0.5 { t[5] } else if self.which < 1.5 { t[6] } else { t[7] };
        let v = (tint + 0.5) as u32;
        let unpacked = [((v >> 16) & 255) as f32 / 255.0, ((v >> 8) & 255) as f32 / 255.0, (v & 255) as f32 / 255.0];
        let colour = std::array::from_fn(|k| (self.colour[k] + (unpacked[k] - self.colour[k]) * self.look[2]) * self.look[1] * lit.min(1.0));
        Some((corners, colour))
    }
}

/// The glow's taps round each read of the pattern: a spiral out to a square's width, the golden angle apart.
fn glow_taps() -> [[f32; 2]; 16] {
    std::array::from_fn(|i| {
        let a = i as f32 * 2.39996;
        let r = ((i as f32 + 0.5) / 16.0).sqrt() * (12.0 / 1024.0);
        [a.cos() * r, a.sin() * r]
    })
}

/// The frustum the pattern is seen through: the ball's place, its axes and its range.
#[derive(Clone, Copy)]
pub struct Frustum {
    pub ball: V3,
    pub axes: [V3; 3],
    pub range: [f32; 4],
}

impl Gobo {
    pub fn release(&mut self) {
        *self = Gobo::default();
    }

    /// Whether the pattern was baked this frame.
    pub fn baked(&self) -> bool {
        self.baked
    }

    /// Bakes the pattern for `disco`'s frame, a light at a time over every tile, as `bake_disco` does on the GPU.
    pub fn bake(&mut self, disco: &Disco) {
        self.baked = false;
        if disco.ball.is_none() || disco.projector.is_none() || disco.gobo_lights.is_empty() || disco.instances.is_empty() {
            return;
        }
        let side = GOBO as usize;
        if self.texels.len() != side * side {
            self.texels = vec![[0.0; 3]; side * side];
        } else {
            self.texels.fill([0.0; 3]);
        }
        for k in 0..disco.gobo_lights.len() {
            let bake = Bake::new(disco.gobo_uniforms(k));
            let mut verts: Vec<Vert<5>> = Vec::new();
            for t in &disco.instances {
                let Some((corners, colour)) = bake.tile(t) else { continue };
                for (k, at) in corners.iter().enumerate() {
                    verts.push(Vert::new([at[0], at[1], 0.0, 1.0], [STRIP[2 * k], STRIP[2 * k + 1], colour[0], colour[1], colour[2]], side, side));
                }
            }
            let tris: Vec<[u32; 3]> = (0..verts.len() as u32 / 4).flat_map(|q| [[4 * q, 4 * q + 1, 4 * q + 2], [4 * q + 2, 4 * q + 1, 4 * q + 3]]).collect();
            raster::draw_derived(&verts, &tris, side, side, &mut self.texels, |v, ddx, ddy, px, x, y| {
                // A tile's square, its corners a little rounded and its edges soft, a touch brighter towards its rim
                // (GOBO_FS); fwidth as the 2 x 2 quad's differences, the corner coordinates running straight across.
                let shape = |u: f32, v: f32| {
                    let (u3, v3) = (u.abs() * u * u, v.abs() * v * v);
                    fm::pow(u3 * u3 + v3 * v3, 1.0 / 6.0)
                };
                let d = shape(v[0], v[1]);
                if d >= 1.0 {
                    return;
                }
                let (fx, fy) = ((x & 1) as f32, (y & 1) as f32);
                let (bx, by) = ([v[0] - fx * ddx[0], v[1] - fx * ddx[1]], [v[0] - fy * ddy[0], v[1] - fy * ddy[1]]);
                let wide = (shape(bx[0] + ddx[0], bx[1] + ddx[1]) - shape(bx[0], bx[1])).abs() + (shape(by[0] + ddy[0], by[1] + ddy[1]) - shape(by[0], by[1])).abs();
                let soft = (wide * 1.5).max(0.12);
                let a = (1.0 - smoothstep(1.0 - soft, 1.0, d)) * (0.85 + 0.15 * smoothstep(0.3, 0.9, d));
                for c in 0..3 {
                    px[c] = half(px[c] + v[2 + c] * a);
                }
            });
        }
        self.baked = true;
    }

    /// The pattern at `uv` with the glow its mist carries round it, as LIT_FS and FS_BODY read it.
    fn read(&self, uv: [f32; 2], taps: &[[f32; 2]; 16]) -> V3 {
        let side = GOBO as usize;
        let mut g = sample(&self.texels, side, side, uv[0], uv[1]);
        let mut glow = [0.0f32; 3];
        for t in taps {
            let s = sample(&self.texels, side, side, uv[0] + t[0], uv[1] + t[1]);
            for c in 0..3 {
                glow[c] += s[c];
            }
        }
        for c in 0..3 {
            g[c] += glow[c] * (0.5 / 16.0);
        }
        g
    }

    /// The pattern's light at `world` through `f`: what reaches it, the way to it from the ball, and the distance's
    /// square; None outside the frustum.
    pub fn light(&self, f: &Frustum, world: V3, taps: &[[f32; 2]; 16]) -> Option<(V3, V3, f32)> {
        let to: V3 = std::array::from_fn(|k| world[k] - f.ball[k]);
        let d2 = dot(to, to).max(0.04);
        let l = to.map(|c| c / d2.sqrt());
        let z = dot(l, f.axes[2]);
        if z <= 0.02 {
            return None;
        }
        let r = f.range;
        let uv = [(dot(l, f.axes[0]) / z - r[0]) / (r[2] - r[0]), (dot(l, f.axes[1]) / z - r[1]) / (r[3] - r[1])];
        if !(0.0..=1.0).contains(&uv[0]) || !(0.0..=1.0).contains(&uv[1]) {
            return None;
        }
        Some((self.read(uv, taps), l, d2))
    }

    /// The wave lit by the pattern (LIT_VS and LIT_FS): the mesh drawn again with the last sub-frame's eye, each
    /// pixel's place in the world lit by the pattern, added over `canvas` (8 bits, rows bottom first) - the share of
    /// it not drawn through the wave's own shading.
    #[allow(clippy::too_many_arguments)]
    pub fn draw_lit(&self, disco: &Disco, tris: &[[u32; 3]], wave: &Wave, view: Option<&crate::fourth_wall::View>, fade: f32, w: usize, h: usize, canvas: &mut [[u8; 4]]) {
        let Some(p) = disco.projector.filter(|_| self.baked && disco.through < 1.0) else { return };
        let f = Frustum { ball: p.ball, axes: p.axes, range: [p.lo[0], p.lo[1], p.hi[0], p.hi[1]] };
        let gain = LIT_GAIN * (1.0 - disco.through) * p.reach * fade;
        let (p11, aspect) = (1.0 / TAN_HALF_FOV, disco.aspect);
        let dolly = wave::subframes().last().map_or(0.0, |s| s.0);
        let clip = wave::dolly_clip(dolly);
        let m4 = view.map(|v| v.clip_matrix(w as f64 / h as f64, dolly));
        let verts: Vec<Vert<3>> = wave
            .mesh
            .as_chunks::<{ wave::RECORD }>()
            .0
            .iter()
            .map(|r| {
                let pos = [r[0], r[1], r[2] + clip[0], r[3] - clip[1]];
                let pos = match &m4 {
                    Some(m) => std::array::from_fn(|k| m[k] * pos[0] + m[4 + k] * pos[1] + m[8 + k] * pos[2] + m[12 + k] * pos[3]),
                    None => pos,
                };
                Vert::new(pos, [r[0] * aspect / p11, r[1] / p11, EYE_Z - r[3]], w, h)
            })
            .collect();
        let taps = glow_taps();
        raster::draw_derived(&verts, tris, w, h, canvas, |world, ddx, ddy, px, _, _| {
            let Some((g, l, d2)) = self.light(&f, *world, &taps) else { return };
            let n = [ddx[1] * ddy[2] - ddx[2] * ddy[1], ddx[2] * ddy[0] - ddx[0] * ddy[2], ddx[0] * ddy[1] - ddx[1] * ddy[0]];
            let nl = dot(n, n).sqrt();
            let n = if nl > 0.0 { n.map(|c| c / nl) } else { [0.0; 3] };
            let v = [-world[0], -world[1], EYE_Z - world[2]];
            let v = v.map(|c| c / dot(v, v).sqrt());
            let back = dot(n, l).abs();
            let through = fm::pow(dot(l, v).max(0.0), 6.0);
            let mist = (0.6 / dot(n, v).abs().max(0.05)).clamp(1.0, 3.0);
            let k = gain / d2 * (0.6 * back + 0.9 * through) * mist;
            for c in 0..3 {
                px[c] = fm::unorm8(px[c] as f32 / 255.0 + g[c] * k);
            }
        });
    }
}

/// The glow's taps, for the wave's own shading.
pub fn taps() -> [[f32; 2]; 16] {
    glow_taps()
}
