//! The 4th Wall tab's wireframe (fourth_wall.rs) for Nagare's renderer: the wave's mesh as lines through the tab's
//! camera, WIRE_VS and WIRE_FS, blended over the canvas by their opacity, or drawn on their own over black. Lines are
//! clipped at the near plane as GPUs clip them and drawn a pixel wide (`line`).

use super::{fastmath as fm, par, slots};
use crate::settings::NativeSettings;
use crate::wave::{self, Wave};

/// Rows a thread draws at a time: each band draws every line's part in it, in the lines' order, so the canvas comes
/// out the same as drawn by one thread.
const ROWS: usize = 16;

/// The lines' indices for the step they were last made for, and how many of them the grid's lines take.
#[derive(Default)]
pub struct Wire {
    step: usize,
    edges: Vec<u16>,
    grid: usize,
}

impl Wire {
    /// Draws the wireframe over `canvas` (`w` x `h`, rows bottom first), when the tab has it on.
    pub fn draw(&mut self, wave: &Wave, native: &NativeSettings, w: usize, h: usize, canvas: &mut [[u8; 4]]) {
        let Some(wire) = crate::fourth_wall::wireframe(native) else {
            self.edges = Vec::new();
            self.step = 0;
            return;
        };
        if w == 0 || h == 0 {
            return;
        }
        if self.step != wire.step {
            (self.edges, self.grid) = crate::fourth_wall::wave_edges(wire.step);
            self.step = wire.step;
        }
        if wire.solo {
            canvas.fill([0, 0, 0, 255]);
        }
        let aspect = w as f64 / h as f64;
        let view = crate::fourth_wall::view(native, aspect);
        let dolly = wave::subframes().last().map_or(0.0, |s| s.0);
        let clip = wave::dolly_clip(dolly);
        let m4 = view.map(|v| v.clip_matrix(aspect, dolly));
        let mesh = &wave.mesh;
        let at = |i: u16| -> [f32; 4] {
            let r = &mesh[i as usize * wave::RECORD..];
            let p = [r[0], r[1], r[2] + clip[0], r[3] - clip[1]];
            match &m4 {
                Some(m) => std::array::from_fn(|k| m[k] * p[0] + m[4 + k] * p[1] + m[8 + k] * p[2] + m[12 + k] * p[3]),
                None => p,
            }
        };
        let [r, g, b, a] = wire.colour;
        let (colour, a) = ([r, g, b], a);
        let count = if wire.diagonals { self.edges.len() } else { self.grid };
        let screen = |c: [f32; 4]| [(c[0] / c[3] * 0.5 + 0.5) * w as f32, (c[1] / c[3] * 0.5 + 0.5) * h as f32];
        let lines: Vec<([f32; 2], [f32; 2])> = self.edges[..count]
            .as_chunks::<2>()
            .0
            .iter()
            .filter_map(|pair| near_clip(at(pair[0]), at(pair[1])))
            .map(|(p, q)| (screen(p), screen(q)))
            .collect();
        let bands = slots(canvas, ROWS * w);
        par(bands.len(), &|k| {
            let band = bands[k].lock().unwrap().take().unwrap();
            let rows = (k * ROWS, k * ROWS + band.len() / w);
            let (lo, hi) = (rows.0 as f32 - 1.0, rows.1 as f32 + 1.0);
            let mut put = |x: usize, y: usize| {
                let px = &mut band[(y - rows.0) * w + x];
                for c in 0..3 {
                    let d = px[c] as f32 / 255.0;
                    px[c] = fm::unorm8(d + (colour[c] - d) * a);
                }
                let d = px[3] as f32 / 255.0;
                px[3] = fm::unorm8(d + (a - d) * a);
            };
            for &(p, q) in &lines {
                if p[1].max(q[1]) >= lo && p[1].min(q[1]) <= hi {
                    line(p, q, w, rows, &mut put);
                }
            }
        });
    }
}

/// The part of the line from `p` to `q` in front of the near plane (z >= -w), or None when it all lies behind.
fn near_clip(p: [f32; 4], q: [f32; 4]) -> Option<([f32; 4], [f32; 4])> {
    if !p.iter().chain(&q).all(|c| c.is_finite()) {
        return None;
    }
    let (dp, dq) = (p[2] + p[3], q[2] + q[3]);
    if dp < 0.0 && dq < 0.0 {
        return None;
    }
    let cut = |a: [f32; 4], b: [f32; 4], t: f32| -> [f32; 4] { std::array::from_fn(|k| a[k] + (b[k] - a[k]) * t) };
    let (p, q) = match (dp < 0.0, dq < 0.0) {
        (true, _) => (cut(p, q, dp / (dp - dq)), q),
        (_, true) => (p, cut(p, q, dp / (dp - dq))),
        _ => (p, q),
    };
    (p[3] > 1e-6 && q[3] > 1e-6).then_some((p, q))
}

/// A line a pixel wide from `a` to `b` (in pixels), as a rectangle a pixel across with square ends: every pixel
/// whose centre lies inside it, the end itself left out - how the GPUs Nagare draws on rasterise lines, so a column
/// may take two pixels where the line steps across a row, and a pixel where two lines meet may take both.
/// Only rows `rows.0` up to `rows.1` are drawn.
fn line(a: [f32; 2], b: [f32; 2], w: usize, rows: (usize, usize), put: &mut impl FnMut(usize, usize)) {
    let (dx, dy) = (b[0] - a[0], b[1] - a[1]);
    let len = (dx * dx + dy * dy).sqrt();
    if len == 0.0 || len > 1e6 {
        return;
    }
    let (ux, uy) = (dx / len, dy / len);
    let major = if dx.abs() >= dy.abs() { 0 } else { 1 };
    // The long axis's pixels and the other's that are drawn, first and last.
    let (size, other) = if major == 0 { ((0, w as i64 - 1), (rows.0 as i64, rows.1 as i64 - 1)) } else { ((rows.0 as i64, rows.1 as i64 - 1), (0, w as i64 - 1)) };
    let along = if major == 0 { ux } else { uy };
    let slope = if major == 0 { dy / dx } else { dx / dy };
    // How far across the long axis the rectangle reaches either side of the line: half a pixel over the cosine.
    let reach = 0.5 / along.abs();
    let (lo, hi) = (a[major].min(b[major]), a[major].max(b[major]));
    let first = ((lo - 0.5).floor() as i64 - 1).max(size.0);
    let last = ((hi + 0.5).ceil() as i64 + 1).min(size.1);
    for c in first..=last {
        let centre = c as f32 + 0.5;
        let m = a[1 - major] + (centre - a[major]) * slope;
        let r0 = ((m - reach - 0.5).floor() as i64).max(other.0);
        let r1 = ((m + reach - 0.5).ceil() as i64).min(other.1);
        for r in r0..=r1 {
            let (px, py) = if major == 0 { (centre, r as f32 + 0.5) } else { (r as f32 + 0.5, centre) };
            let (ox, oy) = (px - a[0], py - a[1]);
            let t = ox * ux + oy * uy;
            let s = ox * uy - oy * ux;
            if (0.0..len).contains(&t) && s.abs() < 0.5 {
                put(px as usize, py as usize);
            }
        }
    }
}
