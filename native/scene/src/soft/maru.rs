//! maru-chan's pass on the CPU (maru.rs's MARU_FS, re-authored): the frame's triangles - the boat, its smoke and spray,
//! the lanterns, the star glints - drawn straight into the canvas in their order (far to near, as maru.rs sorts them),
//! premultiplied over it, the glass reading a copy of the canvas as it stood. The software renderer is a fallback
//! whose frame rate comes first, so what costs most is left out, its settings held: the supersampled tile, the motion
//! blur, the scene's light map (the boat lit plainly) and the reflection on the wave.

use super::raster::{self, Vert};
use crate::maru::{glass, Maru, FLOATS};

/// The varyings a corner carries: its normal and kind, its place in view space and seed, its colour.
const VARYINGS: usize = 12;

#[inline]
fn hash(x: f32, y: f32) -> f32 {
    let (mut px, mut py) = ((x * 443.897).fract(), (y * 441.423).fract());
    let d = px * (py + 19.19) + py * (px + 19.19);
    px += d;
    py += d;
    ((px + py) * px).fract().abs()
}

#[inline]
fn noise(x: f32, y: f32) -> f32 {
    let (ix, iy) = (x.floor(), y.floor());
    let (fx, fy) = (x - ix, y - iy);
    let (fx, fy) = (fx * fx * (3.0 - 2.0 * fx), fy * fy * (3.0 - 2.0 * fy));
    let (a, b, c, d) = (hash(ix, iy), hash(ix + 1.0, iy), hash(ix, iy + 1.0), hash(ix + 1.0, iy + 1.0));
    let top = a + (b - a) * fx;
    let bottom = c + (d - c) * fx;
    top + (bottom - top) * fy
}

#[inline]
fn normalize(v: [f32; 3]) -> [f32; 3] {
    let l = (v[0] * v[0] + v[1] * v[1] + v[2] * v[2]).sqrt().max(1e-12);
    [v[0] / l, v[1] / l, v[2] / l]
}

#[inline]
fn dot(a: [f32; 3], b: [f32; 3]) -> f32 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
}

/// `c` (premultiplied) over the pixel, covering `a` of it.
fn paint(px: &mut [u8; 4], c: [f32; 3], a: f32) {
    let keep = 1.0 - a.clamp(0.0, 1.0);
    for k in 0..3 {
        let d = px[k] as f32 * (1.0 / 255.0);
        px[k] = ((c[k] + d * keep).clamp(0.0, 1.0) * 255.0 + 0.5) as u8;
    }
}

/// Draws `maru`'s frame over `canvas` (`w` x `h`, RGBA, rows bottom first) at the scene's `fade`; `scene` is kept for
/// the copy of the canvas the glass reads.
pub fn draw(maru: &Maru, fade: f32, w: usize, h: usize, canvas: &mut [[u8; 4]], scene: &mut Vec<[u8; 4]>) {
    if maru.out.is_empty() || w == 0 || h == 0 || canvas.len() < w * h {
        return;
    }
    if maru.reads_frame {
        scene.clear();
        scene.extend_from_slice(&canvas[..w * h]);
    }
    let behind: &[[u8; 4]] = scene;
    let (refract, fog, aberration) = glass(w as i32, h as i32);
    let (corners, _) = maru.out.as_chunks::<FLOATS>();
    let verts: Vec<Vert<VARYINGS>> = corners
        .iter()
        .map(|c| Vert::new([c[0], c[1], c[2], c[3]], [c[4], c[5], c[6], c[7], c[8], c[9], c[10], c[11], c[12], c[13], c[14], c[15]], w, h))
        .collect();
    let tris: Vec<[u32; 3]> = (0..verts.len() as u32 / 3).map(|i| [3 * i, 3 * i + 1, 3 * i + 2]).collect();
    // The copy, read at (u, v) in the canvas's 0..1, clamped to its edge, nearest: the frost's taps hide the steps.
    let read = |u: f32, v: f32, k: usize| -> f32 {
        if behind.len() < w * h {
            return 0.0;
        }
        let x = ((u * w as f32) as isize).clamp(0, w as isize - 1) as usize;
        let y = ((v * h as f32) as isize).clamp(0, h as isize - 1) as usize;
        behind[y * w + x][k] as f32 * (1.0 / 255.0)
    };
    raster::draw(&verts, &tris, w, h, canvas, |v, px, x, y| {
        let kind = v[3];
        let normal = [v[0], v[1], v[2]];
        let seed = v[7];
        let colour = [v[8], v[9], v[10]];
        let alpha = v[11];
        // What it puts over the canvas, premultiplied: its light and how much of what lies behind it covers.
        let (c, a): ([f32; 3], f32) = if kind > 0.5 && kind < 1.5 {
            // Smoke: a soft round sprite broken by three octaves of noise.
            let (ux, uy) = (normal[0], normal[1]);
            let r = (ux * ux + uy * uy).sqrt();
            let soft = (1.0 - r).clamp(0.0, 1.0);
            let soft = soft * soft * (3.0 - 2.0 * soft);
            if soft <= 0.0 {
                return;
            }
            let (qx, qy) = (ux * 1.3 + seed * 13.1, uy * 1.3 + seed * 7.3);
            let (q2x, q2y) = ((0.8 * qx + 0.6 * qy) * 2.1 + 3.7, (-0.6 * qx + 0.8 * qy) * 2.1 + 3.7);
            let (q3x, q3y) = ((0.8 * q2x + 0.6 * q2y) * 2.1 + 1.3, (-0.6 * q2x + 0.8 * q2y) * 2.1 + 1.3);
            let n = 0.62 + 0.24 * noise(qx, qy) + 0.1 * noise(q2x, q2y) + 0.04 * noise(q3x, q3y);
            let a = alpha * soft * n * fade;
            (colour.map(|c| c * a), a)
        } else if kind > 5.5 {
            // A drop of spray: a small bright bead, mostly light added.
            let r = (normal[0] * normal[0] + normal[1] * normal[1]).sqrt();
            let edge = ((1.0 - r) / 0.35).clamp(0.0, 1.0);
            let bead = (-r * r * 4.0).exp() * edge * edge * (3.0 - 2.0 * edge);
            let a = alpha * bead * fade;
            (colour.map(|c| c * a), a * 0.3)
        } else if kind > 4.5 {
            // A star glint: a core, a glow and four rays, added (the GPU's brief rays and fringe left out).
            let (ux, uy) = (0.9659 * normal[0] + 0.2588 * normal[1], -0.2588 * normal[0] + 0.9659 * normal[1]);
            let r2 = ux * ux + uy * uy;
            let core = (-r2 * 110.0).exp() * 2.4;
            let r = r2.sqrt();
            let edge = ((1.0 - r) / 0.5).clamp(0.0, 1.0);
            let halo = 0.22 / (1.0 + 60.0 * r2) * edge * edge * (3.0 - 2.0 * edge);
            let (qx, qy) = (ux.abs(), uy.abs());
            let rays = (-qy * 85.0).exp() * (1.0 - qx).max(0.0).powf(2.2) + (-qx * 85.0).exp() * (1.0 - qy).max(0.0).powf(2.2);
            let s = (core + halo + rays) * alpha * fade;
            (colour.map(|c| c * s), 0.0)
        } else if kind > 3.5 {
            // A lantern's light: a soft disc, added.
            let r = (normal[0] * normal[0] + normal[1] * normal[1]).sqrt();
            let soft = (1.0 - r).clamp(0.0, 1.0);
            let a = alpha * soft * soft * fade;
            (colour.map(|c| c * a), 0.0)
        } else {
            let n = normalize(normal);
            let view = normalize([-v[4], -v[5], -v[6]]);
            let l = normalize([-0.35, 0.8, 0.55]);
            let diffuse = dot(n, l).max(0.0);
            let half = normalize([l[0] + view[0], l[1] + view[1], l[2] + view[2]]);
            let spec = dot(n, half).max(0.0).powi(90);
            let sky = n[1].max(0.0).powi(4);
            let c = if kind > 2.5 {
                // A lantern's paper, lit from within.
                let s = alpha * (0.82 + 0.18 * dot(n, view).max(0.0));
                colour.map(|c| c * s)
            } else if kind > 1.5 {
                colour.map(|c| c * (0.45 + 0.65 * diffuse) + 0.9 * spec + 0.1 * sky)
            } else {
                // The glass: what lies behind, bent and frosted, each channel its own way.
                let rim = (1.0 - dot(n, view).max(0.0)).powi(3);
                let (u, vv) = ((x as f32 + 0.5) / w as f32, (y as f32 + 0.5) / h as f32);
                let (bx, by) = (n[0] * refract, n[1] * refract);
                let mut seen = [0.0f32; 3];
                for i in 0..7 {
                    let t = i as f32 * 0.8976 + seed;
                    let (ox, oy) = if i == 0 { (0.0, 0.0) } else { (fog[0] * t.cos(), fog[1] * t.sin()) };
                    seen[0] += read(u + bx * (1.0 + aberration) + ox, vv + by * (1.0 + aberration) + oy, 0);
                    seen[1] += read(u + bx + ox, vv + by + oy, 1);
                    seen[2] += read(u + bx * (1.0 - aberration) + ox, vv + by * (1.0 - aberration) + oy, 2);
                }
                let seen = seen.map(|s| s / 7.0);
                let rims = [0.8, 0.92, 1.0];
                // Its own light faded with the scene; what lies behind faded already.
                let glass: [f32; 3] = std::array::from_fn(|k| {
                    let lit = seen[k] * colour[k] * 1.4 + colour[k] * (0.5 + 0.4 * diffuse) * fade;
                    let glass = seen[k] + (lit - seen[k]) * alpha;
                    glass + (0.07 + 0.06 * n[1] + 1.2 * spec + 0.14 * sky + rims[k] * 0.6 * rim) * fade
                });
                return paint(px, glass.map(|c| c.clamp(0.0, 1.0)), 1.0);
            };
            (c.map(|c| c.clamp(0.0, 1.0) * fade), 1.0)
        };
        paint(px, c, a);
    });
}
