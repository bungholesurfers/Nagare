//! The sun's glare on the CPU (`sunglint.rs`'s sunGlintGlare): GLARE_SOURCE_FS from the wave's mesh into the glare's
//! buffer, GLARE_CUT_FS, GLARE_CELLS_FS, GLARE_STREAK_FS - passing over the same runs of dark taps - and GLARE_ADD_FS
//! onto the composite under the exposure, each buffer in half floats as its target holds them. The streaks pass over
//! dark runs of taps as the GPU's do, and first, whole texels with nothing lit within the streaks' reach of them (a
//! count of the cut's lit texels over each square, from a summed-area table): only taps that would read nothing but
//! zeros are passed over, so the sum is the same either way.

use super::fastmath as fm;
use super::post::sample;
use super::raster::{self, Vert};
use super::sun::{Exposed, Lit};
use super::{half, par, slots};
use crate::sunglint::{Clouds, Glare};
use crate::wave::{self, Wave};

/// The cells' side in the cut's texels, and how far round each its brightest reaches: a tap's four texels lie within a
/// texel and a half of where it lands (GLARE_CELLS_FS). A run of taps no longer than a cell lies within the four cells
/// round its ends.
const CELL: usize = 16;
const REACH: usize = 2;

/// The glare's buffers, kept from frame to frame while it is on: the source, the cut, its cells and the streaks.
#[derive(Default)]
pub struct SunGlare {
    w: usize,
    h: usize,
    source: Vec<[f32; 1]>,
    cut: Vec<[f32; 1]>,
    cells: Vec<f32>,
    /// How many of the cut's texels are lit, over the rectangle from the corner to each texel (one more each way).
    lit: Vec<u32>,
    streaks: Vec<[f32; 3]>,
}

impl SunGlare {
    pub fn release(&mut self) {
        *self = SunGlare::default();
    }

    /// The glare of the frame's `glare`, onto `screen` (`w` x `h`) under the exposure: `tris` the mesh's triangles and
    /// `texcoords` its coordinates (the sheet's fade in the second of each pair).
    #[allow(clippy::too_many_arguments)]
    pub fn draw(&mut self, glare: &Glare, clouds: &Clouds, wave: &Wave, tris: &[[u32; 3]], texcoords: &[f32], view: Option<&crate::fourth_wall::View>, ex: &Exposed, w: usize, h: usize, screen: &mut [[f32; 4]]) {
        let (gw, gh) = glare.size(w as i32, h as i32);
        let (gw, gh) = (gw as usize, gh as usize);
        let (cw, ch) = (gw.div_ceil(CELL), gh.div_ceil(CELL));
        if (self.w, self.h) != (gw, gh) {
            *self = SunGlare { w: gw, h: gh, source: vec![[0.0]; gw * gh], cut: vec![[0.0]; gw * gh], cells: vec![0.0; cw * ch], lit: vec![0; (gw + 1) * (gh + 1)], streaks: vec![[0.0; 3]; gw * gh] };
        }
        self.source(glare, clouds, wave, tris, texcoords, view, w, h);
        let texel = [1.0 / gw as f32, 1.0 / gh as f32];
        self.cut(glare, texel);
        self.cells(cw, ch);
        self.streaks(glare, texel, cw, ch);
        // GLARE_ADD_FS: the streaks read between their texels at each pixel, exposed, added on.
        let streaks = &self.streaks;
        let rows = slots(screen, super::BAND * w);
        par(rows.len(), &|k| {
            let part = rows[k].lock().unwrap().take().unwrap();
            for (j, row) in part.chunks_mut(w).enumerate() {
                let t = ((k * super::BAND + j) as f32 + 0.5) / h as f32;
                for (i, px) in row.iter_mut().enumerate() {
                    ex.add(sample(streaks, gw, gh, (i as f32 + 0.5) / w as f32, t), px);
                }
            }
        });
    }

    /// GLINT_VS and GLARE_SOURCE_FS: the mesh again, each pixel as bright as its face turns the sun to the eye, the
    /// sheet's layers adding.
    #[allow(clippy::too_many_arguments)]
    fn source(&mut self, glare: &Glare, clouds: &Clouds, wave: &Wave, tris: &[[u32; 3]], texcoords: &[f32], view: Option<&crate::fourth_wall::View>, w: usize, h: usize) {
        let (gw, gh) = (self.w, self.h);
        self.source.fill([0.0]);
        let dolly = wave::subframes().last().map_or(0.0, |s| s.0);
        let clip = wave::dolly_clip(dolly);
        let m4 = view.map(|v| v.clip_matrix(w as f64 / h as f64, dolly));
        let mut lit = Lit::camera(*clouds);
        lit.aspect = glare.aspect;
        let mesh = &wave.mesh;
        let mut verts = vec![Vert::<8>::default(); wave::VERTICES];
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
                let m = lit.vertex(p, [r[4], r[5], r[6], r[7]]);
                *vert = Vert::new(pos, [m[0], m[1], m[2], m[3], m[4], m[5], m[6], texcoords[2 * i + 1]], gw, gh);
            }
        });
        drop(runs);
        let (sun, sharpness) = (glare.sun, glare.sharpness);
        raster::draw_lanes(&verts, tris, gw, gh, &mut self.source, |v, n, px, _, _| {
            let lit = super::sun::glare_source_lanes(v, sun, sharpness);
            for (px, lit) in px.iter_mut().zip(lit).take(n) {
                px[0] = half(px[0] + lit);
            }
        });
    }

    /// GLARE_CUT_FS: the source spread over the texels round each, kept where enough of them are lit.
    fn cut(&mut self, glare: &Glare, texel: [f32; 2]) {
        let (gw, gh) = (self.w, self.h);
        let step = glare.cut_texel(texel);
        let (lo, hi) = (glare.cut[0], glare.cut[1]);
        let source = &self.source;
        // Where the cut's taps would read nothing but zeros it is 0: the source's lit texels spread by the taps'
        // reach (two steps and the texel a read between texels takes in), across and then down.
        let reach = (2.0 * glare.resolution).ceil() as usize + 1;
        let mut across = vec![false; gw * gh];
        for (row, out) in source.chunks(gw).zip(across.chunks_mut(gw)) {
            for (i, _) in row.iter().enumerate().filter(|(_, s)| s[0] != 0.0) {
                out[i.saturating_sub(reach)..(i + reach + 1).min(gw)].fill(true);
            }
        }
        let mut near = vec![false; gw * gh];
        for j in 0..gh {
            for x in 0..gw {
                if across[j * gw + x] {
                    for y in j.saturating_sub(reach)..(j + reach + 1).min(gh) {
                        near[y * gw + x] = true;
                    }
                }
            }
        }
        let near = &near;
        let mut weights = [[0.0f32; 5]; 5];
        let mut total = 0.0;
        for j in -2i32..=2 {
            for i in -2i32..=2 {
                let w = fm::exp(-((i * i + j * j) as f32) / 3.0);
                weights[(j + 2) as usize][(i + 2) as usize] = w;
                total += w;
            }
        }
        let rows = slots(&mut self.cut, 4 * gw);
        par(rows.len(), &|k| {
            let part = rows[k].lock().unwrap().take().unwrap();
            for (jj, row) in part.chunks_mut(gw).enumerate() {
                let v = ((k * 4 + jj) as f32 + 0.5) / gh as f32;
                let y = k * 4 + jj;
                for (i, out) in row.iter_mut().enumerate() {
                    if !near[y * gw + i] {
                        *out = [0.0];
                        continue;
                    }
                    let u = (i as f32 + 0.5) / gw as f32;
                    let mut lit = 0.0;
                    for (j, ws) in weights.iter().enumerate() {
                        for (ii, &w) in ws.iter().enumerate() {
                            let s = sample(source, gw, gh, u + (ii as f32 - 2.0) * step[0], v + (j as f32 - 2.0) * step[1])[0];
                            lit += w * s.min(1.0);
                        }
                    }
                    lit /= total;
                    let t = ((lit - lo) / (hi - lo)).clamp(0.0, 1.0);
                    *out = [half(lit * (t * t * (3.0 - 2.0 * t)))];
                }
            }
        });
    }

    /// GLARE_CELLS_FS: each cell the brightest of the cut over it and REACH texels round it; and the summed-area table
    /// of the cut's lit texels.
    fn cells(&mut self, cw: usize, ch: usize) {
        let (gw, gh) = (self.w, self.h);
        let cut = &self.cut;
        let lit = &mut self.lit;
        for y in 0..gh {
            let mut row = 0u32;
            for x in 0..gw {
                row += (cut[y * gw + x][0] != 0.0) as u32;
                lit[(y + 1) * (gw + 1) + x + 1] = lit[y * (gw + 1) + x + 1] + row;
            }
        }
        for cy in 0..ch {
            for cx in 0..cw {
                let mut m = 0.0f32;
                let (x0, y0) = ((cx * CELL) as i64 - REACH as i64, (cy * CELL) as i64 - REACH as i64);
                for y in y0..y0 + (CELL + 2 * REACH) as i64 {
                    let y = y.clamp(0, gh as i64 - 1) as usize;
                    for x in x0..x0 + (CELL + 2 * REACH) as i64 {
                        m = m.max(cut[y * gw + x.clamp(0, gw as i64 - 1) as usize][0]);
                    }
                }
                self.cells[cy * cw + cx] = m;
            }
        }
    }

    /// GLARE_STREAK_FS: the cut drawn out along the lens's lines through each texel.
    fn streaks(&mut self, glare: &Glare, texel: [f32; 2], cw: usize, ch: usize) {
        let (gw, gh) = (self.w, self.h);
        let (cut, cell) = (&self.cut, &self.cells);
        let length = glare.length * gh as f32;
        let lines = glare.lines;
        let taps_f = glare.taps(gh as i32);
        let taps = taps_f as i32;
        let run = ((CELL as f32 * taps_f / length) as i32).max(1);
        let (size, count) = ([gw as f32, gh as f32], [cw as f32, ch as f32]);
        let brightest = |a: [f32; 2], b: [f32; 2]| {
            let ca = [fm::floor(a[0] * size[0] / CELL as f32), fm::floor(a[1] * size[1] / CELL as f32)];
            let cb = [fm::floor(b[0] * size[0] / CELL as f32), fm::floor(b[1] * size[1] / CELL as f32)];
            let lo = [ca[0].min(cb[0]).clamp(0.0, count[0] - 1.0) as usize, ca[1].min(cb[1]).clamp(0.0, count[1] - 1.0) as usize];
            let hi = [ca[0].max(cb[0]).clamp(0.0, count[0] - 1.0) as usize, ca[1].max(cb[1]).clamp(0.0, count[1] - 1.0) as usize];
            let at = |x: usize, y: usize| cell[y * cw + x];
            at(lo[0], lo[1]).max(at(hi[0], lo[1])).max(at(lo[0], hi[1]).max(at(hi[0], hi[1])))
        };
        // The lines' ways, a texel along the streak's length each.
        let alongs: Vec<[f32; 2]> = (0..8)
            .take_while(|&k| (k as f32) < lines)
            .map(|k| {
                let a = 0.26 + std::f32::consts::PI * k as f32 / lines;
                [a.cos() * texel[0] * length, a.sin() * texel[1] * length]
            })
            .collect();
        // Each tap's weight and fringe, the same for every texel.
        let weights: Vec<[f32; 3]> = (1..=taps.max(0))
            .map(|i| {
                let t = i as f32 / taps_f;
                let w = fm::pow(1.0 - t, 2.2) * (8.0 / taps_f);
                std::array::from_fn(|c| {
                    let fringe = 0.5 + 0.5 * (6.2832 * (t * 1.3 + [0.0, 0.33, 0.67][c])).cos();
                    (1.0 + (fringe - 1.0) * (0.35 * t)) * w
                })
            })
            .collect();
        let colour = glare.colour;
        // How far from a texel its taps read: the streak's length, and the texel and a half a read between texels takes
        // in.
        let reach = length.ceil() as usize + 2;
        let lit = &self.lit;
        let dark = |x: usize, y: usize| {
            let (x0, x1, y0, y1) = (x.saturating_sub(reach), (x + reach + 1).min(gw), y.saturating_sub(reach), (y + reach + 1).min(gh));
            let at = |x: usize, y: usize| lit[y * (gw + 1) + x];
            at(x1, y1) + at(x0, y0) == at(x0, y1) + at(x1, y0)
        };
        let rows = slots(&mut self.streaks, 4 * gw);
        par(rows.len(), &|k| {
            let part = rows[k].lock().unwrap().take().unwrap();
            for (jj, row) in part.chunks_mut(gw).enumerate() {
                let v = ((k * 4 + jj) as f32 + 0.5) / gh as f32;
                let y = k * 4 + jj;
                for (i, out) in row.iter_mut().enumerate() {
                    if dark(i, y) {
                        *out = [0.0; 3];
                        continue;
                    }
                    let uv = [(i as f32 + 0.5) / gw as f32, v];
                    let centre = sample(cut, gw, gh, uv[0], uv[1])[0] * 0.5;
                    let mut sum = [centre; 3];
                    for along in &alongs {
                        let mut i = 1;
                        while i <= taps {
                            let last = (i + run - 1).min(taps);
                            let (f, e) = (i as f32 / taps_f, last as f32 / taps_f);
                            let first = [along[0] * f, along[1] * f];
                            let end = [along[0] * e, along[1] * e];
                            let ahead = brightest([uv[0] + first[0], uv[1] + first[1]], [uv[0] + end[0], uv[1] + end[1]]);
                            let behind = brightest([uv[0] - first[0], uv[1] - first[1]], [uv[0] - end[0], uv[1] - end[1]]);
                            if ahead == 0.0 && behind == 0.0 {
                                i = last + 1;
                                continue;
                            }
                            while i <= last {
                                let t = i as f32 / taps_f;
                                let d = [along[0] * t, along[1] * t];
                                let s = sample(cut, gw, gh, uv[0] + d[0], uv[1] + d[1])[0] + sample(cut, gw, gh, uv[0] - d[0], uv[1] - d[1])[0];
                                let w = &weights[(i - 1) as usize];
                                for c in 0..3 {
                                    sum[c] += w[c] * s;
                                }
                                i += 1;
                            }
                        }
                    }
                    *out = std::array::from_fn(|c| half(colour[c] * sum[c]));
                }
            }
        });
    }
}
