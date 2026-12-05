//! The disco ball on the CPU (disco.rs's BALL_FS and SPRITE_FS, re-authored): its sprites under it - the beams through
//! the haze and the spots in the air - then the ball, its cable and cap shaded pixel by pixel over its box, reading a
//! copy of the canvas for its mirrors, then its glints and glow. The spots on the wave are the pattern's (disco.rs
//! here). One sample a pixel: discoBallSupersample is held under the software renderer.

use super::raster::{self, Vert};
use super::{par, slots};
use crate::disco::Disco;
use crate::maru::FLOATS;

const PI: f32 = std::f32::consts::PI;
const ASKEW: f32 = 0.03;
const GROUT: f32 = 0.09;

type V3 = [f32; 3];

#[inline]
fn dot(a: V3, b: V3) -> f32 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
}

#[inline]
fn normalize(v: V3) -> V3 {
    let l = dot(v, v).sqrt().max(1e-12);
    [v[0] / l, v[1] / l, v[2] / l]
}

#[inline]
fn rot_x(a: f32, v: V3) -> V3 {
    let (s, c) = a.sin_cos();
    [v[0], c * v[1] - s * v[2], s * v[1] + c * v[2]]
}

#[inline]
fn rot_y(a: f32, v: V3) -> V3 {
    let (s, c) = a.sin_cos();
    [c * v[0] + s * v[2], v[1], -s * v[0] + c * v[2]]
}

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
    let top = hash(ix, iy) + (hash(ix + 1.0, iy) - hash(ix, iy)) * fx;
    let bottom = hash(ix, iy + 1.0) + (hash(ix + 1.0, iy + 1.0) - hash(ix, iy + 1.0)) * fx;
    top + (bottom - top) * fy
}

#[inline]
fn smoothstep(a: f32, b: f32, x: f32) -> f32 {
    let t = ((x - a) / (b - a)).clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

/// The copy of the canvas, read at (u, v) in its 0..1, nearest, clamped.
struct Copy<'a> {
    px: &'a [[u8; 4]],
    w: usize,
    h: usize,
}

impl Copy<'_> {
    #[inline]
    fn rgb(&self, u: f32, v: f32) -> V3 {
        let x = ((u * self.w as f32) as isize).clamp(0, self.w as isize - 1) as usize;
        let y = ((v * self.h as f32) as isize).clamp(0, self.h as isize - 1) as usize;
        let p = self.px[y * self.w + x];
        [p[0] as f32 / 255.0, p[1] as f32 / 255.0, p[2] as f32 / 255.0]
    }
}

/// What a tile sees along `r`: the frame and the frame upside down, mixed; looking down, the dance floor besides.
fn seen(scene: &Copy, floor: [f32; 4], r: V3) -> V3 {
    let (u, v) = ((0.5 + r[0] * 0.42).clamp(0.0, 1.0), (0.5 + r[1] * 0.42).clamp(0.0, 1.0));
    let (a, b) = (scene.rgb(u, v), scene.rgb(u, 1.0 - v));
    let mut c = [0.5 * (a[0] + b[0]), 0.5 * (a[1] + b[1]), 0.5 * (a[2] + b[2])];
    let down = smoothstep(0.02, 0.3, -r[1]);
    if down > 0.0 && floor[1] > 0.0 {
        let t = 1.0 / (-r[1]).max(0.05);
        let (ax, ay) = (r[0] * t * 1.6, r[2] * t * 1.6 + 3.0);
        let (cx, cy) = (ax.floor(), ay.floor());
        let inside = ((ax - cx - 0.5).abs()).max((ay - cy - 0.5).abs());
        let on = if hash(cx + floor[0] * 0.618, cy + floor[0] * 0.618) >= 0.52 { 1.0 } else { 0.0 };
        let hh = hash(cx + 7.1, cy + 7.1);
        let edge = smoothstep(0.5, 0.42, inside);
        let k = (0.08 + 0.92 * on) * edge * (-t * 0.12).exp() * floor[1] * down;
        for (i, o) in [0.0, 0.33, 0.67].into_iter().enumerate() {
            c[i] += (0.55 + 0.45 * (6.2832 * (hh + o)).cos()) * k;
        }
    }
    c
}

/// The cable, its cap and the ball at the point `px` (the frame's pixels from the bottom left), premultiplied.
fn shade(d: &Disco, scene: &Copy, px: [f32; 2]) -> [f32; 4] {
    let Some(b) = d.ball else { return [0.0; 4] };
    let l = &d.lights;
    let mut o = [0.0f32; 4];
    let over = |o: &mut [f32; 4], c: V3, cover: f32| {
        let keep = 1.0 - cover;
        *o = [c[0] * cover + o[0] * keep, c[1] * cover + o[1] * keep, c[2] * cover + o[2] * keep, cover + o[3] * keep];
    };
    let pearl = [0.78, 0.8, 0.88];
    // The cable.
    let ab = [b.centre[0] - b.anchor[0], b.centre[1] - b.anchor[1]];
    let len = (ab[0] * ab[0] + ab[1] * ab[1]).sqrt().max(1.0);
    let rel = [px[0] - b.anchor[0], px[1] - b.anchor[1]];
    let along = ((rel[0] * ab[0] + rel[1] * ab[1]) / (len * len)).clamp(0.0, 1.0);
    let off = [rel[0] - ab[0] * along, rel[1] - ab[1] * along];
    let side = [-ab[1] / len, ab[0] / len];
    let width = (b.radius * 0.04).max(2.0);
    let across = (off[0] * side[0] + off[1] * side[1]) / width;
    let cable = (width - (off[0] * off[0] + off[1] * off[1]).sqrt() + 0.5).clamp(0.0, 1.0);
    if cable > 0.0 {
        let s = across.clamp(-1.0, 1.0);
        let facing = (1.0 - s * s).max(0.0).sqrt();
        let rim = (1.0 - facing).powi(3);
        let sign = if l.key[0] + 1e-4 >= 0.0 { 1.0 } else { -1.0 };
        let shine = (-((s - 0.38 * sign) / 0.2).powi(2)).exp();
        let tube: V3 = std::array::from_fn(|k| {
            let rainbow = 0.75 + 0.25 * (6.2832 * (s * 0.6 + along * 2.0 + [0.0, 0.33, 0.67][k])).cos();
            pearl[k] * (0.2 + 0.22 * facing) + pearl[k] * rainbow * rim * 0.9 + l.key_colour[k] * shine * 0.85
        });
        o = [tube[0] * cable, tube[1] * cable, tube[2] * cable, cable];
    }
    // The cap.
    let up = normalize([b.anchor[0] - b.centre[0], b.anchor[1] - b.centre[1], 0.0]);
    let cap = [b.centre[0] + up[0] * b.radius, b.centre[1] + up[1] * b.radius];
    let cap_r = b.radius * 0.085;
    let to = [(px[0] - cap[0]) / cap_r, (px[1] - cap[1]) / cap_r];
    let k = (to[0] * to[0] + to[1] * to[1]).sqrt();
    if k < 1.2 {
        let cover = ((1.0 - k) * cap_r + 0.5).clamp(0.0, 1.0);
        let facing = (1.0 - k * k).max(0.0).sqrt();
        let (dx, dy) = (to[0] + 0.35, to[1] - 0.35);
        let shine = (-(dx * dx + dy * dy) * 9.0).exp();
        let dome: V3 = std::array::from_fn(|i| pearl[i] * (0.12 + 0.2 * facing) + pearl[i] * (1.0 - facing).powi(3) * 0.7 + l.key_colour[i] * shine * 0.7);
        over(&mut o, dome, cover);
    }
    // The ball.
    let q = [(px[0] - b.centre[0]) / b.radius, (px[1] - b.centre[1]) / b.radius];
    let r2 = q[0] * q[0] + q[1] * q[1];
    if r2 < 1.0 {
        let n = [q[0], q[1], (1.0 - r2).sqrt()];
        let bn = rot_y(-b.spin, rot_x(-b.tilt, n));
        let lat = bn[1].clamp(-1.0, 1.0).asin();
        let lon = bn[2].atan2(bn[0]);
        let rows = b.rows;
        let fy = (lat / PI + 0.5) * rows;
        let row = fy.floor().min(rows - 1.0);
        let latc = ((row + 0.5) / rows - 0.5) * PI;
        let cols = (rows * 2.0 * latc.cos() + 0.5).floor().max(4.0);
        let fx = (lon / (2.0 * PI) + 0.5) * cols;
        let col = fx.floor();
        let lonc = ((col + 0.5) / cols - 0.5) * 2.0 * PI;
        let tile = [latc.cos() * lonc.cos(), latc.sin(), latc.cos() * lonc.sin()];
        let askew = [hash(row + 1.3, col) - 0.5, hash(row, col + 2.9) - 0.5, hash(row + 4.1, col + 1.7) - 0.5];
        let tile = normalize([tile[0] + askew[0] * 2.0 * ASKEW, tile[1] + askew[1] * 2.0 * ASKEW, tile[2] + askew[2] * 2.0 * ASKEW]);
        let fnorm = rot_x(b.tilt, rot_y(b.spin, tile));
        let r = [2.0 * fnorm[2] * fnorm[0], 2.0 * fnorm[2] * fnorm[1], -1.0 + 2.0 * fnorm[2] * fnorm[2]];
        let h = hash(row + 0.37, col + 0.37);
        let in_tile = [fx - col, fy - fy.floor()];
        let tile_px = PI * b.radius / rows * n[2].max(0.15);
        let pixel = 1.0 / tile_px.max(0.5);
        let edge = 0.5 - (in_tile[0] - 0.5).abs().max((in_tile[1] - 0.5).abs());
        let env = seen(scene, l.floor, r);
        let smudge = 1.0 + 0.05 * (noise(in_tile[0] * 3.0 + row * 5.3, in_tile[1] * 3.0 + col * 5.3) - 0.5);
        let lit = |dir: V3, colour: V3, gain: f32| {
            let s = dot(r, dir).max(0.0).powi(60) * gain;
            colour.map(|c| c * s)
        };
        let (k1, k2, k3) = (lit(l.key, l.key_colour, 2.6), lit(l.side, l.side_colour, 2.2), lit(l.sun, l.sun_colour, 2.6));
        let bevel = smoothstep(GROUT * 0.5 + 0.12, GROUT * 0.5, edge) * (0.05 + 0.25 * dot(fnorm, l.key).max(0.0));
        let grout = 1.0 - smoothstep(GROUT * 0.5 - 0.5 * pixel, GROUT * 0.5 + 0.5 * pixel, edge);
        let darken = 0.5 + 0.5 * n[2].sqrt();
        let graze = (1.0 - n[2]).powi(4);
        let qn = normalize([q[0] + 1e-4, q[1] + 1e-4, 0.0]);
        let kn = normalize([l.key[0] + 1e-4, l.key[1] + 1e-4, 0.0]);
        let sheen = b.sheen * graze * (0.25 + 0.35 * (qn[0] * kn[0] + qn[1] * kn[1]).max(0.0));
        let c: V3 = std::array::from_fn(|i| {
            let mut glass = env[i] * (0.62 + 0.5 * h) * smudge + 0.06 + 0.07 * h + k1[i] + k2[i] + k3[i];
            glass += bevel * (0.4 + l.key_colour[i] * 0.3);
            let glass = glass.max(0.0).powf(b.glass[1]) * b.glass[0];
            let adhesive = [0.035, 0.035, 0.045][i] + env[i] * 0.07;
            (glass + (adhesive - glass) * grout) * darken + sheen * (1.0 + (l.key_colour[i] - 1.0) * 0.4)
        });
        let cover = ((1.0 - r2.sqrt()) * b.radius + 0.5).clamp(0.0, 1.0);
        over(&mut o, c, cover);
    }
    o
}

/// One sprite's light at a pixel (SPRITE_FS), added. `wave` reads the wave's light where the pixel is, 0..1.
#[allow(clippy::too_many_arguments)]
fn sprite(v: &[f32; 12], d: &Disco, fade: f32, frame: [f32; 2], wave: &dyn Fn(f32, f32) -> f32, fog_scale: f32, at: (usize, usize)) -> V3 {
    let (uv, kind, fall, screen) = ([v[0], v[1]], v[2], v[3], [v[4], v[5]]);
    let colour = [v[8], v[9], v[10]];
    let strength = v[11] * fade;
    let r = (uv[0] * uv[0] + uv[1] * uv[1]).sqrt();
    let c = if !(0.5..=3.5).contains(&kind) {
        // A tile's square, soft at its edges.
        let (qx, qy) = (uv[0].abs(), uv[1].abs());
        let dd = (qx.powi(6) + qy.powi(6)).powf(1.0 / 6.0);
        let soft = 0.12;
        let a = (1.0 - smoothstep(1.0 - soft, 1.0, dd)) * (0.85 + 0.15 * smoothstep(0.3, 0.9, dd));
        let m = d.maru;
        let boat = if m[2] > 0.0 {
            let (bx, by) = ((screen[0] - m[0]) / m[2], (screen[1] - m[1]) / m[3]);
            smoothstep(1.0, 0.75, (bx * bx + by * by).sqrt())
        } else {
            0.0
        };
        let receiver = if kind < 0.5 {
            (0.45 + 0.55 * wave(screen[0] / frame[0], screen[1] / frame[1])).max(boat)
        } else {
            d.air + (1.0 - d.air) * boat
        };
        colour.map(|c| c * a * receiver)
    } else if kind < 1.5 {
        // A glint.
        let core = (-r * r * 70.0).exp() * 2.2;
        let halo = (-r * 5.5).exp() * 0.2;
        let (qx, qy) = (uv[0].abs(), uv[1].abs());
        let rays = (-qy * 60.0).exp() * (1.0 - qx).max(0.0).powf(1.3) + (-qx * 60.0).exp() * (1.0 - qy).max(0.0).powf(1.3);
        let s = core + halo + rays;
        colour.map(|c| c * s)
    } else if kind < 2.5 {
        let s = (-r * r * 4.5).exp() * smoothstep(1.0, 0.75, r);
        colour.map(|c| c * s)
    } else {
        // A beam through the haze, its fog drifting.
        let along = uv[0];
        let body = (-uv[1] * uv[1] * 3.0).exp() * smoothstep(1.0, 0.7, uv[1].abs());
        let falling = (-along * fall).exp() * smoothstep(0.0, 0.05, along) * smoothstep(1.0, 0.8, along);
        let t = d.lights.time;
        let (fx, fy) = (screen[0] / fog_scale, screen[1] / fog_scale);
        let mut fog = 0.35 + 0.45 * noise(fx + t * 0.06, fy + t * 0.02) + 0.2 * noise(fx * 2.3 - t * 0.09, fy * 2.3);
        fog *= 0.86 + 0.28 * hash((at.0 as f32 * 0.5).floor() + (t * 7.31).fract() * 113.0, (at.1 as f32 * 0.5).floor() + (t * 7.31).fract() * 113.0);
        let s = body * falling * fog;
        colour.map(|c| c * s)
    };
    c.map(|c| c * strength)
}

/// Draws the ball and its sprites over `canvas` (`w` x `h`, RGBA, rows bottom first), its frame laid out at `frame`'s
/// pixels; `copy` holds the canvas as it stood, for the mirrors; `wave` reads the wave's light, 0..1, at a place on
/// the screen in its 0..1.
#[allow(clippy::too_many_arguments)]
pub fn draw(d: &Disco, fade: f32, frame: [f32; 2], w: usize, h: usize, canvas: &mut [[u8; 4]], copy: &mut Vec<[u8; 4]>, wave: &(dyn Fn(f32, f32) -> f32 + Sync)) {
    let Some(ball) = d.ball else { return };
    if w == 0 || h == 0 || canvas.len() < w * h || frame[0] <= 0.0 || frame[1] <= 0.0 {
        return;
    }
    copy.clear();
    copy.extend_from_slice(&canvas[..w * h]);
    let fog_scale = (frame[1] * 0.09).max(8.0);
    let (corners, _) = d.out.as_chunks::<FLOATS>();
    let verts: Vec<Vert<12>> = corners.iter().map(|c| Vert::new([c[0], c[1], c[2], c[3]], [c[4], c[5], c[6], c[7], c[8], c[9], c[10], c[11], c[12], c[13], c[14], c[15]], w, h)).collect();
    let count = verts.len() as u32 / 3;
    let under = (d.under as u32 / 3).min(count);
    let add = |v: &[f32; 12], px: &mut [u8; 4], x: usize, y: usize| {
        let c = sprite(v, d, fade, frame, wave, fog_scale, (x, y));
        for k in 0..3 {
            px[k] = (px[k] as f32 + c[k].max(0.0) * 255.0 + 0.5).min(255.0) as u8;
        }
    };
    let tris = |from: u32, to: u32| -> Vec<[u32; 3]> { (from..to).map(|i| [3 * i, 3 * i + 1, 3 * i + 2]).collect() };
    let below = tris(0, under);
    if !below.is_empty() {
        raster::draw(&verts, &below, w, h, canvas, add);
    }
    // The ball over its box, in the canvas's pixels; shaded at the frame's.
    let (sx, sy) = (w as f32 / frame[0], h as f32 / frame[1]);
    let [bx, by, bw, bh] = ball.area;
    let x0 = ((bx as f32 * sx).floor().max(0.0) as usize).min(w);
    let y0 = ((by as f32 * sy).floor().max(0.0) as usize).min(h);
    let x1 = (((bx + bw) as f32 * sx).ceil().max(0.0) as usize).min(w);
    let y1 = (((by + bh) as f32 * sy).ceil().max(0.0) as usize).min(h);
    if x1 > x0 && y1 > y0 {
        let scene = Copy { px: copy, w, h };
        let rows = slots(&mut canvas[y0 * w..y1 * w], w);
        par(rows.len(), &|j| {
            let row = rows[j].lock().unwrap().take().unwrap();
            let y = y0 + j;
            for x in x0..x1 {
                let o = shade(d, &scene, [(x as f32 + 0.5) / sx, (y as f32 + 0.5) / sy]);
                if o[3] <= 0.0 {
                    continue;
                }
                let px = &mut row[x];
                let keep = 1.0 - o[3];
                for k in 0..3 {
                    px[k] = ((o[k] * fade + px[k] as f32 / 255.0 * keep).clamp(0.0, 1.0) * 255.0 + 0.5) as u8;
                }
            }
        });
    }
    let above = tris(under, count);
    if !above.is_empty() {
        raster::draw(&verts, &above, w, h, canvas, add);
    }
}
