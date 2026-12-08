//! The boot logo on the CPU (`bootlogo.rs` draws it on the GPU): each actor's plane, every pixel it covers worked
//! back to its point of the plane (`raf::unproject`), its texel read from the level the console's sampler takes,
//! `sce01` worked out (`raf::shade`) and white (or an image's own colour) blended over the canvas by it, in bands of rows on the pool's threads.
//! The pixels where the texture holds nothing are passed by: they blend nothing.

use super::{par, slots, BAND};
use crate::raf::{sample, sample_colour, shade, unproject, Frame, Raf};

/// Draws `frame` of `raf` over `canvas`, `w` x `h`, its rows from the bottom.
pub fn draw(raf: &Raf, frame: &Frame, w: usize, h: usize, canvas: &mut [[u8; 4]]) {
    if w == 0 || h == 0 || canvas.len() < w * h {
        return;
    }
    for d in &frame.draws {
        // The rows the plane's corners span, the whole canvas's if any lies behind the eye.
        let corners = [(0.0, 0.0), (1.0, 0.0), (0.0, 1.0), (1.0, 1.0)].map(|(a, b): (f32, f32)| [0, 1, 2, 3].map(|k| d.clip[0][k] + a * d.clip[1][k] + b * d.clip[2][k]));
        let (lo, hi) = if corners.iter().all(|c| c[3] > 0.0) {
            let ys = corners.map(|c| (c[1] / c[3] * 0.5 + 0.5) * h as f32);
            let xs = corners.map(|c| (c[0] / c[3] * 0.5 + 0.5) * w as f32);
            let span = |v: [f32; 4], n: usize| (v.iter().copied().fold(f32::MAX, f32::min).floor().max(0.0) as usize, (v.iter().copied().fold(f32::MIN, f32::max).ceil().max(0.0) as usize).min(n));
            let (x0, x1) = span(xs, w);
            let (y0, y1) = span(ys, h);
            ((x0, y0), (x1, y1))
        } else {
            ((0, 0), (w, h))
        };
        if lo.0 >= hi.0 || lo.1 >= hi.1 {
            continue;
        }
        let level = &raf.textures[d.texture].levels[d.level];
        let bands = slots(&mut canvas[lo.1 * w..hi.1 * w], BAND * w);
        par(bands.len(), &|k| {
            let band = bands[k].lock().unwrap().take().unwrap();
            for (j, row) in band.chunks_mut(w).enumerate() {
                let y = lo.1 + k * BAND + j;
                let ny = (y as f32 + 0.5) / h as f32 * 2.0 - 1.0;
                for (x, px) in row.iter_mut().enumerate().take(hi.0).skip(lo.0) {
                    let nx = (x as f32 + 0.5) / w as f32 * 2.0 - 1.0;
                    let Some((a, b)) = unproject(d, [nx, ny]) else { continue };
                    let [u, v] = [0, 1].map(|k| d.uv[0][k] + a * d.uv[1][k] + b * d.uv[2][k]);
                    let texel = sample(level, u, v);
                    if texel <= 0.0 {
                        continue;
                    }
                    let world = [0, 1, 2].map(|k| d.world[0][k] + a * d.world[1][k] + b * d.world[2][k]);
                    let alpha = shade(frame, d, world, texel);
                    if alpha <= 0.0 {
                        continue;
                    }
                    let colour = if d.rgba { sample_colour(level, u, v) } else { [1.0; 3] };
                    for (c, k) in px[..3].iter_mut().zip(colour) {
                        *c = (255.0 * k * alpha + *c as f32 * (1.0 - alpha) + 0.5).min(255.0) as u8;
                    }
                    px[3] = (255.0 * alpha * alpha + px[3] as f32 * (1.0 - alpha) + 0.5).min(255.0) as u8;
                }
            }
        });
    }
}
