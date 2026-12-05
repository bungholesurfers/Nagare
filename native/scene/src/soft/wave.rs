//! The wave's light on the CPU: `spline.rs`'s lines1 program (WAVE_VS and WAVE_FS), drawn from the CPU's mesh into the
//! wave's buffer, `_Encode`'s red and green added up - once a sub-frame, each with its eye and its brightness, as
//! `vk/scene.rs` draws them. While any of the app's lights shines on it, `wavelight.rs`'s lit program instead
//! (`sun.rs`), which also writes the glass's depth into the third channel.

use super::raster::{self, Vert};
use super::sun::{Lit, VARYINGS};
use super::fastmath as fm;
use super::{par, slots, Lanes, LANES};
use crate::settings::WaveSettings;
use crate::spline::{encode_texels, fresnel_texels, stitch, stripe_texels, ENCODE_SIDE, STRIPES_W};
use crate::wave::{self, Wave};

/// The program's textures, as `spline.rs` makes them, and the mesh's static parts.
pub struct Textures {
    stripes: Vec<u8>,
    fresnel: Vec<u8>,
    encode: Vec<[u8; 2]>,
    pub(super) texcoords: Vec<f32>,
    pub(super) tris: Vec<[u32; 3]>,
}

impl Default for Textures {
    fn default() -> Self {
        // The strips as triangles, the degenerate ones that join them left out (they draw nothing).
        let idx = stitch(&wave::indices());
        let tris = (2..idx.len())
            .map(|k| [idx[k - 2] as u32, idx[k - 1] as u32, idx[k] as u32])
            .filter(|[a, b, c]| a != b && b != c && a != c)
            .collect();
        let encode = encode_texels();
        Textures {
            stripes: stripe_texels(),
            fresnel: fresnel_texels(),
            encode: (0..ENCODE_SIDE * ENCODE_SIDE).map(|n| [encode[2 * n], encode[2 * n + 1]]).collect(),
            texcoords: wave::texcoords(),
            tris,
        }
    }
}

/// The share of the sun's sheen over the wave (`sunglint::Under`'s `over`): GLINT_VS and GLINT_FS, the mesh drawn
/// again with the last sub-frame's eye onto `screen` under the exposure.
#[allow(clippy::too_many_arguments)]
pub fn draw_over(t: &Textures, wave: &Wave, view: Option<&crate::fourth_wall::View>, glint: &crate::sunglint::SunGlint, clouds: &crate::sunglint::Clouds, ex: &super::sun::Exposed, w: usize, h: usize, screen: &mut [[f32; 4]]) {
    let Some(colour) = glint.over() else { return };
    let dolly = wave::subframes().last().map_or(0.0, |s| s.0);
    let clip = wave::dolly_clip(dolly);
    let m4 = view.map(|v| v.clip_matrix(w as f64 / h as f64, dolly));
    let lit = Lit::for_glint(glint, *clouds);
    let mesh = &wave.mesh;
    let mut verts = vec![Vert::<7>::default(); wave::VERTICES];
    const RUN: usize = 1024;
    let runs = slots(&mut verts, RUN);
    par(runs.len(), &|c| {
        let part = runs[c].lock().unwrap().take().unwrap();
        for (k, vert) in part.iter_mut().enumerate() {
            let i = c * RUN + k;
            let r = &mesh[i * wave::RECORD..(i + 1) * wave::RECORD];
            let p = [r[0], r[1], r[2], r[3]];
            let pos = [p[0], p[1], p[2] + clip[0], p[3] - clip[1]];
            let pos = match &m4 {
                Some(m) => std::array::from_fn(|r| m[r] * pos[0] + m[4 + r] * pos[1] + m[8 + r] * pos[2] + m[12 + r] * pos[3]),
                None => pos,
            };
            *vert = Vert::new(pos, lit.vertex(p, [r[4], r[5], r[6], r[7]]), w, h);
        }
    });
    drop(runs);
    raster::draw(&verts, &t.tris, w, h, screen, |v, px, _, _| ex.add(super::sun::sheen(glint, colour, v), px));
}

/// The flakes (`sunglint::Under`'s `flakes`): FLAKE_VS and FLAKE_FS, the mesh drawn again with the last sub-frame's
/// eye onto `screen` under the exposure.
#[allow(clippy::too_many_arguments)]
pub fn draw_flakes(t: &Textures, wave: &Wave, view: Option<&crate::fourth_wall::View>, look: &super::sun::FlakeLook, clouds: &crate::sunglint::Clouds, ex: &super::sun::Exposed, w: usize, h: usize, screen: &mut [[f32; 4]]) {
    let dolly = wave::subframes().last().map_or(0.0, |s| s.0);
    let clip = wave::dolly_clip(dolly);
    let aspect = w as f32 / h as f32;
    let m4 = view.map(|v| v.clip_matrix(w as f64 / h as f64, dolly));
    let mut lit = Lit::camera(*clouds);
    lit.aspect = aspect;
    let mesh = &wave.mesh;
    let mut verts = vec![Vert::<9>::default(); wave::VERTICES];
    const RUN: usize = 1024;
    let runs = slots(&mut verts, RUN);
    par(runs.len(), &|c| {
        let part = runs[c].lock().unwrap().take().unwrap();
        for (k, vert) in part.iter_mut().enumerate() {
            let i = c * RUN + k;
            let r = &mesh[i * wave::RECORD..(i + 1) * wave::RECORD];
            let p = [r[0], r[1], r[2], r[3]];
            let pos = [p[0], p[1], p[2] + clip[0], p[3] - clip[1]];
            let pos = match &m4 {
                Some(m) => std::array::from_fn(|r| m[r] * pos[0] + m[4 + r] * pos[1] + m[8 + r] * pos[2] + m[12 + r] * pos[3]),
                None => pos,
            };
            // The place, the normal and the shade, as the lit program's; the sheet's fade times the shade.
            let more = lit.vertex(p, [r[4], r[5], r[6], r[7]]);
            let edge = t.texcoords[2 * i + 1] * more[6];
            let v = [(i % 128) as f32, (i / 128) as f32, more[0], more[1], more[2], more[3], more[4], more[5], edge];
            *vert = Vert::new(pos, v, w, h);
        }
    });
    drop(runs);
    raster::draw_derived(&verts, &t.tris, w, h, screen, |v, ddx, ddy, px, _, _| ex.add(look.light(v, ddx, ddy), px));
}

/// WAVE_FS's light, eight pixels at a time, from the console's six varyings' lanes: `tests::console_light`'s numbers. The places are held where both of a
/// read's texels are already the edge's, which changes nothing, so that they stay in range of the float rounding.
#[inline(always)]
fn console_lanes(t: &Textures, v: &[Lanes], spacing: f32, thin: f32) -> Lanes {
    const W: usize = STRIPES_W;
    const _: () = assert!(W == 16);
    let stripes: &[u8; W * 4] = t.stripes[..W * 4].try_into().unwrap();
    let fres: &[u8; 1024] = t.fresnel[..1024].try_into().unwrap();
    let span = 1.0 - thin;
    let (mut x0, mut y0, mut c0) = ([0i32; LANES], [0i32; LANES], [0i32; LANES]);
    let (mut fx, mut fy, mut fc) = ([0.0f32; LANES], [0.0f32; LANES], [0.0f32; LANES]);
    for l in 0..LANES {
        let along = v[0][l] * spacing;
        let s = if span > 0.0 { (along - fm::floor_lanes(along) - thin).clamp(0.0, 1.0) / span } else { 0.0 };
        let x = s * W as f32 - 0.5;
        let y = (v[1][l] * 4.0 - 0.5).clamp(-1.0, 5.0);
        let (xf, yf) = (fm::floor_lanes(x), fm::floor_lanes(y));
        (fx[l], fy[l]) = (x - xf, y - yf);
        (x0[l], y0[l]) = (xf as i32, yf as i32);
        let c = (v[4][l] * 512.0 - 0.5).clamp(-1.0, 513.0);
        let cf = fm::floor_lanes(c);
        fc[l] = c - cf;
        c0[l] = cf as i32;
    }
    let mut out = [0.0f32; LANES];
    for l in 0..LANES {
        let at = |x: i32, y: i32| stripes[y.clamp(0, 3) as usize * W + (x & (W as i32 - 1)) as usize] as f32 * (1.0 / 255.0);
        let (x, y) = (x0[l], y0[l]);
        let a = at(x, y) + (at(x + 1, y) - at(x, y)) * fx[l];
        let b = at(x, y + 1) + (at(x + 1, y + 1) - at(x, y + 1)) * fx[l];
        let stripe = a + (b - a) * fy[l];
        // The Fresnel table's one row, read above and below alike: its row's value.
        let (p, q) = (c0[l].clamp(0, 511) as usize, (c0[l] + 1).clamp(0, 511) as usize);
        let fr = fres[p * 2] as f32 * (1.0 / 255.0) + (fres[q * 2] as f32 * (1.0 / 255.0) - fres[p * 2] as f32 * (1.0 / 255.0)) * fc[l];
        let fg = fres[p * 2 + 1] as f32 * (1.0 / 255.0) + (fres[q * 2 + 1] as f32 * (1.0 / 255.0) - fres[p * 2 + 1] as f32 * (1.0 / 255.0)) * fc[l];
        out[l] = (fr * v[2][l] + fg * v[3][l] * stripe) * v[5][l];
    }
    out
}

/// Adds the light's _Encode texel into the pixel's red and green.
#[inline(always)]
fn add_light(t: &Textures, light: f32, px: &mut [u16; 3]) {
    let n = (light * 4096.0).clamp(0.0, 4095.0) as usize;
    let [r, g] = t.encode[n];
    px[0] = px[0].saturating_add(r as u16);
    px[1] = px[1].saturating_add(g as u16);
}

/// Draws the wave's light into `out` (`w` x `h`), cleared first, lit by `lit` while any of the app's lights shines;
/// returns the sub-frames drawn, whose sum it holds.
#[allow(clippy::too_many_arguments)]
pub fn draw(t: &Textures, wave: &Wave, s: &WaveSettings, view: Option<&crate::fourth_wall::View>, lit: Option<&Lit>, w: usize, h: usize, out: &mut [[u16; 3]]) -> usize {
    out.fill([0, 0, 0]);
    let mesh = &wave.mesh;
    let (bias, fres) = (s.mipmap_bias as f32, s.fresnel as f32);
    let (spacing, thin) = (s.spacing as f32, s.thinness as f32);
    let aspect = w as f64 / h as f64;
    let subframes = wave::subframes();
    let mut verts = vec![Vert::<6>::default(); if lit.is_some() { 0 } else { wave::VERTICES }];
    let mut lit_verts = vec![Vert::<VARYINGS>::default(); if lit.is_some() { wave::VERTICES } else { 0 }];
    for &(dolly, gain) in &subframes {
        let bright = (s.brightness * gain) as f32;
        let clip = wave::dolly_clip(dolly);
        let m4 = view.map(|v| v.clip_matrix(aspect, dolly));
        // WAVE_VS, the vertices shared out in runs.
        let vertex = |i: usize| {
            let r = &mesh[i * wave::RECORD..(i + 1) * wave::RECORD];
            let (p, n) = ([r[0], r[1], r[2], r[3]], [r[4], r[5], r[6]]);
            let inv_len = 1.0 / (p[0] * p[0] + p[1] * p[1] + p[2] * p[2]).max(1e-10).sqrt();
            let e = [p[0] * inv_len, p[1] * inv_len, p[2] * inv_len];
            let nl = 1.0 / (n[0] * n[0] + n[1] * n[1] + n[2] * n[2]).max(1e-10).sqrt();
            let nn = [n[0] * nl, n[1] * nl, n[2] * nl];
            let m = (e[0] * n[0] + e[1] * n[1] + e[2] * n[2]).abs() * inv_len * bias;
            let uv = [t.texcoords[2 * i], t.texcoords[2 * i + 1]];
            let varyings = [uv[0], m, fres * m, bright * m, (e[0] * nn[0] + e[1] * nn[1] + e[2] * nn[2]).abs() * m, uv[1]];
            let pos = [p[0], p[1], p[2] + clip[0], p[3] - clip[1]];
            let pos = match &m4 {
                Some(m) => std::array::from_fn(|r| m[r] * pos[0] + m[4 + r] * pos[1] + m[8 + r] * pos[2] + m[12 + r] * pos[3]),
                None => pos,
            };
            (pos, varyings, p, [r[4], r[5], r[6], r[7]])
        };
        const RUN: usize = 1024;
        match lit {
            None => {
                let runs = slots(&mut verts, RUN);
                par(runs.len(), &|c| {
                    let part = runs[c].lock().unwrap().take().unwrap();
                    for (k, vert) in part.iter_mut().enumerate() {
                        let (pos, varyings, ..) = vertex(c * RUN + k);
                        *vert = Vert::new(pos, varyings, w, h);
                    }
                });
                drop(runs);
                // WAVE_FS, added (ONE, ONE) into red and green: the order does not matter, so fragments are packed.
                raster::draw_packed(
                    &verts,
                    &t.tris,
                    w,
                    h,
                    out,
                    |v, _, _, _| console_lanes(t, v, spacing, thin),
                    |light, px| add_light(t, light, px),
                );
            }
            Some(lit) => {
                let runs = slots(&mut lit_verts, RUN);
                par(runs.len(), &|c| {
                    let part = runs[c].lock().unwrap().take().unwrap();
                    for (k, vert) in part.iter_mut().enumerate() {
                        let (pos, console, p, n) = vertex(c * RUN + k);
                        let more = lit.vertex(p, n);
                        let varyings: [f32; VARYINGS] = std::array::from_fn(|i| if i < 6 { console[i] } else { more[i - 6] });
                        *vert = Vert::new(pos, varyings, w, h);
                    }
                });
                drop(runs);
                // The lit program: its light, and the glass's depth added into the third channel as an 8-bit target
                // takes it.
                let glass = lit.glass();
                raster::draw_packed(
                    &lit_verts,
                    &t.tris,
                    w,
                    h,
                    out,
                    |v, _, xs, ys| {
                        let light = console_lanes(t, v, spacing, thin);
                        let (light, depth) = super::sun::fragment_lanes(lit, light, v, xs, ys);
                        std::array::from_fn(|l| (light[l], depth[l]))
                    },
                    |(light, depth): (f32, f32), px: &mut [u16; 3]| {
                        add_light(t, light, px);
                        if glass {
                            px[2] = px[2].saturating_add(fm::unorm8(depth) as u16);
                        }
                    },
                );
            }
        }
    }
    subframes.len().max(1)
}

#[cfg(test)]
mod tests {
    use super::*;

    // WAVE_FS's light a pixel at a time, as the program reads its textures: what `console_lanes` is held to.

    /// A bilinear read of an 8-bit texture's `channel`, `w` x `h` texels `stride` bytes apart, at (s, t): repeated in s
    /// or clamped, clamped in t.
    #[inline]
    #[allow(clippy::too_many_arguments)]
    fn bilinear(tex: &[u8], stride: usize, channel: usize, w: usize, h: usize, s: f32, t: f32, repeat_s: bool) -> f32 {
        let x = s * w as f32 - 0.5;
        let y = t * h as f32 - 0.5;
        let (x0f, y0f) = (fm::floor(x), fm::floor(y));
        let (fx, fy) = (x - x0f, y - y0f);
        let (x0, y0) = (x0f as i32, y0f as i32);
        let col = |x: i32| if repeat_s { x.rem_euclid(w as i32) as usize } else { x.clamp(0, w as i32 - 1) as usize };
        let row = |y: i32| y.clamp(0, h as i32 - 1) as usize;
        let at = |x: i32, y: i32| tex[(row(y) * w + col(x)) * stride + channel] as f32 * (1.0 / 255.0);
        let a = at(x0, y0) + (at(x0 + 1, y0) - at(x0, y0)) * fx;
        let b = at(x0, y0 + 1) + (at(x0 + 1, y0 + 1) - at(x0, y0 + 1)) * fx;
        a + (b - a) * fy
    }

    /// `bilinear`'s reads of the Fresnel table's two channels (512 x 1, clamped), its place worked out once: the same
    /// numbers.
    #[inline(always)]
    fn fresnel(tex: &[u8], s: f32, t: f32) -> [f32; 2] {
        const W: i32 = 512;
        let x = s * W as f32 - 0.5;
        let y = t - 0.5;
        let (x0f, y0f) = (fm::floor(x), fm::floor(y));
        let (fx, fy) = (x - x0f, y - y0f);
        let x0 = x0f as i32;
        let (c0, c1) = (x0.clamp(0, W - 1) as usize, (x0 + 1).clamp(0, W - 1) as usize);
        std::array::from_fn(|ch| {
            let at = |c: usize| tex[c * 2 + ch] as f32 * (1.0 / 255.0);
            // The one row, both above and below.
            let a = at(c0) + (at(c1) - at(c0)) * fx;
            let b = at(c0) + (at(c1) - at(c0)) * fx;
            a + (b - a) * fy
        })
    }

    /// WAVE_FS's light, from the console's six varyings.
    #[inline(always)]
    fn console_light(t: &Textures, v: &[f32], spacing: f32, thin: f32) -> f32 {
        let span = 1.0 - thin;
        let along = v[0] * spacing;
        let x = if span > 0.0 { (along - fm::floor(along) - thin).clamp(0.0, 1.0) / span } else { 0.0 };
        let stripe = bilinear(&t.stripes, 1, 0, STRIPES_W, 4, x, v[1], true);
        let [fr, fg] = fresnel(&t.fresnel, v[4], v[5]);
        (fr * v[2] + fg * v[3] * stripe) * v[5]
    }

    /// `console_lanes` against `console_light`, bit for bit, over the varyings' ranges and well past them.
    #[test]
    fn console_lanes_agrees() {
        let t = Textures::default();
        let mut seed = 0x2545_f491u32;
        let mut next = || {
            seed ^= seed << 13;
            seed ^= seed >> 17;
            seed ^= seed << 5;
            (seed >> 8) as f32 / 16_777_216.0
        };
        for round in 0..20_000 {
            let (spacing, thin) = [(1.0, 1.0), (24.0, 0.3), (7.5, 0.0), (3.0, 0.9)][round % 4];
            let mut v = [[0.0f32; LANES]; 6];
            for l in 0..LANES {
                v[0][l] = next() * 4.0;
                v[1][l] = next() * 3.0 - 1.0;
                v[2][l] = next();
                v[3][l] = next() * 2.0;
                v[4][l] = next() * 1.6 - 0.3;
                v[5][l] = next();
                if round % 16 == 0 {
                    // Far out of range: the places held at the edges.
                    v[1][l] = (next() - 0.5) * 1e9;
                    v[4][l] = (next() - 0.5) * 1e9;
                }
            }
            let lanes = console_lanes(&t, &v, spacing, thin);
            for l in 0..LANES {
                let one: [f32; 6] = std::array::from_fn(|i| v[i][l]);
                assert_eq!(lanes[l].to_bits(), console_light(&t, &one, spacing, thin).to_bits(), "round {round}, lane {l}");
            }
        }
    }
}
