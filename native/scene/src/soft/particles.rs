//! The particles on the CPU: `particles.rs`'s two passes, particles_quads (the lit flakes) then particles_second (their
//! glare), program for program, added (ONE, ONE) over the canvas - once a sub-frame, each with its eye and its share of
//! the light.

use super::raster::{self, Vert};
use super::fastmath as fm;
use super::{par, slots};
use crate::particles::{iridescent_image, Camera, IRIDESCENT_SIZE};
use crate::particles_sim::{self as sim, System, OUT_STRIDE};

/// The iridescent texture, built again as the palette changes, and the vertices' and triangles' buffers.
#[derive(Default)]
pub struct Particles {
    palette: Vec<u32>,
    firmware: u64,
    iridescent: Vec<[f32; 3]>,
    verts: Vec<Vert<N>>,
    tris: Vec<[u32; 3]>,
}

// The varyings: vUv (2), vBlur (2), vAlpha, vNormal (3), vWorld (3), vViewNormal (3).
const N: usize = 14;

type V3 = [f32; 3];

fn dot(a: V3, b: V3) -> f32 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
}

fn sub(a: V3, b: V3) -> V3 {
    [a[0] - b[0], a[1] - b[1], a[2] - b[2]]
}

fn normalize(a: V3) -> V3 {
    let l = dot(a, a).sqrt();
    a.map(|x| x / l)
}

fn axis_x(q: [f32; 4]) -> V3 {
    [1.0 - 2.0 * (q[1] * q[1] + q[2] * q[2]), 2.0 * (q[0] * q[1] + q[3] * q[2]), 2.0 * (q[0] * q[2] - q[3] * q[1])]
}

fn axis_y(q: [f32; 4]) -> V3 {
    [2.0 * (q[0] * q[1] - q[3] * q[2]), 1.0 - 2.0 * (q[0] * q[0] + q[2] * q[2]), 2.0 * (q[1] * q[2] + q[3] * q[0])]
}

fn axis_z(q: [f32; 4]) -> V3 {
    [2.0 * (q[0] * q[2] + q[3] * q[1]), 2.0 * (q[1] * q[2] - q[3] * q[0]), 1.0 - 2.0 * (q[0] * q[0] + q[1] * q[1])]
}

fn normalize4(q: [f32; 4]) -> [f32; 4] {
    let l = (q[0] * q[0] + q[1] * q[1] + q[2] * q[2] + q[3] * q[3]).sqrt();
    q.map(|x| x / l)
}

fn ramp(x: f32, a: f32, b: f32) -> f32 {
    ((x - a) / (b - a)).clamp(0.0, 1.0)
}

/// The programs' uniforms, as `particles.rs`'s `set_uniforms` sets them.
struct U {
    mvp: [f32; 16],
    model_view: [f32; 16],
    eye: V3,
    spot: V3,
    attn: V3,
    light: [f32; 4],
    spec_power: f32,
    focus: [f32; 4],
    curves: V3,
    size: V3,
    darkness: [f32; 2],
    near: [f32; 4],
    transparency: [f32; 2],
    glare: [f32; 4],
    iridescent_exp: f32,
    color_control: f32,
    color: f32,
    gamma: f32,
}

struct Lens {
    view: V3,
    near_blur: f32,
    far_blur: f32,
    near_curve: f32,
    far_curve: f32,
    size: f32,
    apparent: f32,
    band: f32,
    band_align: f32,
}

impl U {
    fn lens(&self, p: V3) -> Lens {
        let to_eye = sub(self.eye, p);
        let dist = dot(to_eye, to_eye).sqrt();
        let view = to_eye.map(|x| x / dist);
        let near_blur = 1.0 - ramp(dist, self.focus[0], self.focus[1]);
        let far_blur = ramp(dist, self.focus[2], self.focus[3]);
        let near_curve = fm::pow(near_blur.max(1e-10), self.curves[0]);
        let far_curve = fm::pow(far_blur.max(1e-10), self.curves[1]);
        let inner = self.size[0] + (self.size[1] - self.size[0]) * near_curve;
        let size = inner + (self.size[2] - inner) * far_curve;
        let apparent = 2.0 * (size / dist).atan() / self.curves[2];
        let ff = self.focus[2];
        let band = 1.0 + ramp(dist, ff - 0.2, ff) - ramp(dist, ff - 0.6, ff - 0.4);
        let band_align = ramp(dist, ff - 0.4, ff - 0.2);
        Lens { view, near_blur, far_blur, near_curve, far_curve, size, apparent, band, band_align }
    }

    fn opacity(&self, p: V3, w: f32, l: &Lens, quad_normal: V3) -> f32 {
        let wall: V3 = std::array::from_fn(|c| (p[c] - sim::LIFE_MIN[c]).min(sim::LIFE_MAX[c] - p[c]));
        let s = (5.0 * wall[0].min(wall[1]).min(wall[2])).clamp(0.0, 1.0);
        let wall_fade = s * s * (3.0 - 2.0 * s);
        let facing = 1.0 - fm::pow((1.0 - dot(l.view, quad_normal).abs()).max(1e-10), self.transparency[0]);
        let far_dark = (l.far_blur * l.apparent * self.darkness[1]).clamp(0.0, 1.0);
        let near_dark = (l.near_blur * l.apparent * self.darkness[0]).clamp(0.0, 1.0);
        facing * self.transparency[1] * w * l.band * (1.0 - far_dark) * (1.0 - near_dark) * wall_fade
    }

    fn clip(&self, world: V3) -> [f32; 4] {
        let m = &self.mvp;
        std::array::from_fn(|r| m[r] * world[0] + m[4 + r] * world[1] + m[8 + r] * world[2] + m[12 + r])
    }

    fn view_normal(&self, n: V3) -> V3 {
        let m = &self.model_view;
        std::array::from_fn(|r| m[r] * n[0] + m[4 + r] * n[1] + m[8 + r] * n[2])
    }

    /// The four corners of a particle's quad in pass `glare` (0: the flake, 1: its glare).
    fn corners(&self, pos: [f32; 4], rot: [f32; 4], glare: bool, w: usize, h: usize) -> [Vert<N>; 4] {
        let p = [pos[0], pos[1], pos[2]];
        let q = normalize4(rot);
        let l = self.lens(p);
        let front = [0.0, 0.0, 0.0, 1.0];
        let (ax, ay, size, alpha, normal) = if glare {
            let n = axis_z(q);
            let to_spot = normalize(sub(self.spot, p));
            let hv = normalize([to_spot[0] + l.view[0], to_spot[1] + l.view[1], to_spot[2] + l.view[2]]);
            let glint = fm::pow(dot(n, hv).abs().max(1e-10), self.spec_power);
            (axis_x(front), axis_y(front), l.size * self.glare[1] * glint, self.opacity(p, pos[3], &l, axis_z(front)), n)
        } else {
            let align = (l.apparent * self.near[0] + l.near_curve * self.near[2] + l.band_align).clamp(0.0, 1.0);
            let qa = normalize4(std::array::from_fn(|c| q[c] + align * (front[c] - q[c])));
            (axis_x(qa), axis_y(qa), l.size, self.opacity(p, pos[3], &l, axis_z(qa)), axis_z(q))
        };
        let vn = self.view_normal(normal);
        // A flake or a glare whose opacity is 0 adds nothing.
        if alpha == 0.0 {
            return [Vert::default(); 4];
        }
        std::array::from_fn(|k| {
            let corner = [(k & 1) as f32, (k >> 1) as f32];
            let c = [corner[0] - 0.5, corner[1] - 0.5];
            let world: V3 = std::array::from_fn(|i| p[i] + (ax[i] * c[0] + ay[i] * c[1]) * size);
            let v = [corner[0], corner[1], l.near_curve, l.far_curve, alpha, normal[0], normal[1], normal[2], world[0], world[1], world[2], vn[0], vn[1], vn[2]];
            Vert::new(self.clip(world), v, w, h)
        })
    }
}

impl Particles {
    /// Draws `system` over `canvas` (`w` x `h`, rows bottom first).
    #[allow(clippy::too_many_arguments)]
    pub fn draw(&mut self, system: &System, palette: &[u32], gamma: f64, view: Option<&crate::fourth_wall::View>, w: usize, h: usize, canvas: &mut [[u8; 4]]) {
        let count = system.count;
        if count == 0 {
            return;
        }
        let firmware = crate::firmware::changes();
        if (palette != self.palette.as_slice() || firmware != self.firmware) && !palette.is_empty() {
            self.palette = palette.to_vec();
            self.firmware = firmware;
            self.iridescent = iridescent_image(palette).chunks(4).map(|t| [t[0], t[1], t[2]].map(|v| v as f32 / 255.0)).collect();
        }
        if self.iridescent.is_empty() {
            return;
        }
        if self.tris.len() != 2 * count {
            self.tris = (0..count as u32).flat_map(|i| [[4 * i, 4 * i + 1, 4 * i + 2], [4 * i + 1, 4 * i + 2, 4 * i + 3]]).collect();
        }
        self.verts.resize(4 * count, Vert::default());
        let s = &system.effective;
        let subframes = crate::wave::subframes();
        let share = 1.0 / subframes.len() as f64;
        let aspect = w as f64 / h as f64;
        let f = |v: f64| v as f32;
        let out = &system.output[..count * OUT_STRIDE];
        let irid = &self.iridescent;
        for &(dolly, _) in &subframes {
            let camera = Camera::new(aspect, dolly, view);
            let u = U {
                mvp: camera.mvp,
                model_view: camera.model_view,
                eye: camera.eye,
                spot: [f(s.spot_pos_x), f(s.spot_pos_y), f(s.spot_pos_z)],
                attn: [f(s.spot_attn_x), f(s.spot_attn_y), f(s.spot_attn_z)],
                light: [f(s.lambert_coeff), f(s.specular_coeff), f(s.exposure), f(s.specular_power)],
                spec_power: f(s.specular_power),
                focus: [f(s.near_focus), f(s.near_focus + s.near_focus_dist), f(s.far_focus), f(s.far_focus + s.far_focus_dist)],
                curves: [f(s.near_focus_pow), f(s.far_focus_pow), camera.fovy],
                size: [f(s.size_middle), f(s.size_near), f(s.size_far)],
                darkness: [f(s.near_darkness), f(s.far_darkness)],
                near: [f(s.size_align), f(s.near_fuzziness), f(s.near_align), 0.0],
                transparency: [f(s.fresnel), f(s.global_alpha)],
                glare: [f(s.glare), f(s.glare_scale), f(s.glare_p1), f(s.glare_p2)],
                iridescent_exp: f(s.iridescent_exp),
                color_control: f(s.color_control),
                color: f(system.color_fade.value * share),
                gamma: f(gamma),
            };
            for glare in [false, true] {
                const RUN: usize = 256;
                let runs = slots(&mut self.verts, 4 * RUN);
                par(runs.len(), &|c| {
                    let part = runs[c].lock().unwrap().take().unwrap();
                    for (k, quad) in part.chunks_mut(4).enumerate() {
                        let i = (c * RUN + k) * OUT_STRIDE;
                        let pos = [out[i], out[i + 1], out[i + 2], out[i + 3]];
                        let rot = [out[i + 4], out[i + 5], out[i + 6], out[i + 7]];
                        quad.copy_from_slice(&u.corners(pos, rot, glare, w, h));
                    }
                });
                drop(runs);
                let u = &u;
                raster::draw(&self.verts, &self.tris, w, h, canvas, |v, px, _, _| {
                    let (uv, blur, alpha) = ([v[0], v[1]], [v[2], v[3]], v[4]);
                    let normal = [v[5], v[6], v[7]];
                    let world = [v[8], v[9], v[10]];
                    // iridescence(): the texture by the normal as the camera sees it.
                    let t = super::post::sample(irid, IRIDESCENT_SIZE, IRIDESCENT_SIZE, v[11] * 0.5 + 0.5, v[12] * 0.5 + 0.5);
                    let irid = t.map(|c| fm::pow(1.0 + (c - 1.0) * u.color_control, u.iridescent_exp));
                    let to_spot = sub(u.spot, world);
                    let d = dot(to_spot, to_spot).sqrt();
                    let l = to_spot.map(|x| x / d);
                    let view = normalize(sub(u.eye, world));
                    let spec = fm::pow(dot(normal, normalize([l[0] + view[0], l[1] + view[1], l[2] + view[2]])).abs(), u.light[3]);
                    let attn = u.attn[0] + (u.attn[1] + u.attn[2] * d) * d;
                    let rho = ((uv[0] * 2.0 - 1.0).powi(2) + (uv[1] * 2.0 - 1.0).powi(2)).sqrt();
                    let colour: V3 = if glare {
                        let rho = rho.min(1.0);
                        let falloff = fm::exp(-u.glare[3] * fm::pow(rho, u.glare[2]));
                        let k = falloff * u.glare[0] * u.gamma * u.color;
                        irid.map(|c| (1.0 - fm::exp(-u.light[2] * (spec * u.light[1] * c / attn))) * alpha * k)
                    } else {
                        let lambert = dot(normal, l).abs() * u.light[0];
                        let b = (blur[0] + blur[1]).clamp(0.0, 1.0);
                        let e = ((rho - (0.45 - 0.6345 * b)) / (0.1 + 1.269 * b)).clamp(0.0, 1.0);
                        let disc = 1.0 - e * e * (3.0 - 2.0 * e);
                        let fuzz = 0.85 + (u.near[1] - 0.85) * blur[0];
                        let shape = disc + b * (1.0 - disc - fm::exp(-disc * fuzz));
                        irid.map(|c| (1.0 - fm::exp(-u.light[2] * ((lambert + spec * u.light[1] * c) / attn))) * (shape * alpha) * u.color * u.gamma)
                    };
                    // ONE, ONE onto 8 bits: the sum clamped and rounded.
                    for c in 0..3 {
                        px[c] = ((px[c] as f32 + colour[c] * 255.0).clamp(0.0, 255.0) + 0.5) as u8;
                    }
                });
            }
        }
    }
}
