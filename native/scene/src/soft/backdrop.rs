//! The backdrop on the CPU: `backdrop.rs`'s back_colours0 and back_colours1, line for line, into the 64 x 32 buffer,
//! eased in from a snapshot by _Alpha as `backdrop.rs` and `vk/scene.rs` ease them. The buffer holds half floats on the
//! GPU, and holds its values rounded to them here.

// The programs' constants as their text writes them, to be read against it.
#![allow(clippy::excessive_precision)]

use chrono::NaiveDateTime;

use super::half;
use crate::backdrop::{flat, uniforms, Ease, Moment, SHADER_FADE};
use crate::postprocess::{BACK_H, BACK_W};
use crate::settings::WaveSettings;

pub const W: usize = BACK_W as usize;
pub const H: usize = BACK_H as usize;

type Fit = [[f32; 3]; 10];

fn fit(channels: &[[f64; 10]; 3]) -> Fit {
    let f = flat(channels);
    std::array::from_fn(|i| [f[3 * i], f[3 * i + 1], f[3 * i + 2]])
}

/// The ease's state, as `backdrop.rs` keeps it.
pub struct Backdrop {
    shader: i32,
    date: Option<NaiveDateTime>,
    serial: Option<u64>,
    timer: f64,
    fade: f64,
    ease: Ease,
    days: Vec<Fit>,
    nights: Vec<Fit>,
    /// The firmware's month textures, when firmware.rs has them on, with its count of changes.
    months: (u64, Option<crate::firmware::Active>),
    /// The buffer and its snapshot, RGBA, rows bottom first.
    pub buffer: Vec<[f32; 4]>,
    snapshot: Vec<[f32; 4]>,
    /// Shows the first moment at once: this renderer takes over from another.
    pub settled: bool,
    /// Clears the buffer to black before the next ease, as at the app's start (`restart`).
    pub black: bool,
}

impl Default for Backdrop {
    fn default() -> Self {
        Backdrop {
            shader: 0,
            date: None,
            serial: None,
            timer: 0.0,
            fade: 0.0,
            ease: Ease::Smooth,
            days: crate::months::DAY.iter().map(fit).collect(),
            nights: crate::months::NIGHT.iter().map(fit).collect(),
            months: (0, None),
            buffer: vec![[0.0; 4]; W * H],
            snapshot: vec![[0.0; 4]; W * H],
            settled: false,
            black: false,
        }
    }
}

// The programs' functions, as CONSOLE_FS has them.
fn month(k: &Fit, st: [f32; 2]) -> [f32; 3] {
    let (u, v) = (st[0], st[1]);
    std::array::from_fn(|c| {
        (k[0][c] + k[1][c] * u + k[2][c] * v + k[3][c] * u * v + k[4][c] * u * u + k[5][c] * v * v + k[6][c] * u * u * u + k[7][c] * v * v * v
            + k[8][c] * u * u * v
            + k[9][c] * u * v * v)
            .clamp(0.0, 1.0)
    })
}

/// A month: its fit, or its texture from the firmware (RGBA8, the first row at v 0).
enum Month<'a> {
    Fit(&'a Fit),
    Texels(&'a [u8]),
}

impl Month<'_> {
    /// Read at `st`: the fit, or the texture linearly, clamped to its edges, as the GPU's texture units read it.
    fn at(&self, st: [f32; 2]) -> [f32; 3] {
        let px = match self {
            Month::Fit(k) => return month(k, st),
            Month::Texels(px) => px,
        };
        let (w, h) = (crate::firmware::MONTH_W, crate::firmware::MONTH_H);
        let x = (st[0] * w as f32 - 0.5).clamp(0.0, (w - 1) as f32);
        let y = (st[1] * h as f32 - 0.5).clamp(0.0, (h - 1) as f32);
        let (x0, y0) = (x.floor() as usize, y.floor() as usize);
        let (x1, y1) = ((x0 + 1).min(w - 1), (y0 + 1).min(h - 1));
        let (fx, fy) = (x - x0 as f32, y - y0 as f32);
        let texel = |x: usize, y: usize, c: usize| px[4 * (y * w + x) + c] as f32 / 255.0;
        std::array::from_fn(|c| {
            let top = texel(x0, y0, c) * (1.0 - fx) + texel(x1, y0, c) * fx;
            let bottom = texel(x0, y1, c) * (1.0 - fx) + texel(x1, y1, c) * fx;
            top * (1.0 - fy) + bottom * fy
        })
    }
}

fn smooth_coord(uv: [f32; 2]) -> [f32; 2] {
    let size = [64.0f32, 32.0];
    std::array::from_fn(|c| {
        let t = uv[c] * size[c] + 0.5;
        let i = t.floor();
        let f = t - i;
        (i + f * f * f * (f * (f * 6.0 - 15.0) + 10.0) - 0.5) / size[c]
    })
}

fn rgb2hsv(c: [f32; 3]) -> [f32; 3] {
    let mx = c[0].max(c[1].max(c[2]));
    let mn = c[0].min(c[1].min(c[2]));
    if mx == mn {
        return [0.0, 0.0, mx];
    }
    let d: [f32; 3] = std::array::from_fn(|i| (mx - c[i]) / (6.0 * (mx - mn)) + 0.5);
    let mut h = if c[0] == mx {
        d[2] - d[1]
    } else if c[1] == mx {
        1.0 / 3.0 + d[0] - d[2]
    } else {
        2.0 / 3.0 + d[1] - d[0]
    };
    if h < 0.0 {
        h += 1.0;
    }
    if h > 1.0 {
        h -= 1.0;
    }
    [h, (mx - mn) / mx, mx]
}

fn hsv2rgb(hsv: [f32; 3]) -> [f32; 3] {
    let (v, s) = (hsv[2], hsv[1]);
    if s == 0.0 {
        return [v; 3];
    }
    let h6 = (hsv[0] - 0.0001).clamp(0.0, 1.0) * 6.0;
    let f = h6 - h6.floor();
    let (p, q, t) = (v * (1.0 - s), v * (1.0 - s * f), v * (1.0 - s * (1.0 - f)));
    if h6 < 1.0 {
        [v, t, p]
    } else if h6 < 2.0 {
        [q, v, p]
    } else if h6 < 3.0 {
        [p, v, t]
    } else if h6 < 4.0 {
        [p, q, v]
    } else if h6 < 5.0 {
        [t, p, v]
    } else {
        [v, p, q]
    }
}

fn rise(k: f32) -> f32 {
    let e = (2.0 * k.clamp(-10.0, 10.0)).exp();
    0.5 + 0.5 * (e - 1.0) / (e + 1.0)
}

fn light_window(clock: f32, a: f32, b: f32) -> f32 {
    rise(a * (clock - 600.0)) * rise(b * (1800.0 - clock))
}

fn glow(clock: f32, uv: [f32; 2]) -> f32 {
    let a = (clock - 600.0) * 3.14159265 / 1200.0;
    let dx = uv[0] - 0.5 - 0.4 * a.cos();
    let broad = 4.0 * (uv[1] - 0.05) * (uv[1] - 0.05) + dx * dx / (1.0 + (-0.008 * (clock - 1200.0) * (clock - 1200.0)).exp());
    let ex = uv[0] - 0.5 + 0.8 * a.cos();
    let ey = uv[1] - 0.99 * a.sin();
    0.2 * (-4.0 * broad).exp() + 0.19 * (-8.0 * (1.25 * ey * ey + ex * ex)).exp()
}

fn mix3(a: [f32; 3], b: [f32; 3], t: f32) -> [f32; 3] {
    std::array::from_fn(|c| a[c] + (b[c] - a[c]) * t)
}

impl Backdrop {
    /// `backdrop.rs`'s: starts again as at the app's start, no moment had and the first eased in from black.
    pub fn restart(&mut self) {
        (self.shader, self.date, self.serial, self.timer, self.fade, self.ease) = (0, None, None, 0.0, 0.0, Ease::Smooth);
        self.black = true;
    }

    /// Draws the backdrop `dt_sec` after the last frame, at the last `moment` handed over: `backdrop.rs`'s draw.
    pub fn draw(&mut self, s: &WaveSettings, moment: &Moment, dt_sec: f64) {
        let shader = if s.colour_shader.round() == 1.0 { 1 } else { 0 };
        if self.date.is_none() {
            self.shader = shader;
        }
        if Some(moment.serial) != self.serial {
            self.serial = Some(moment.serial);
            self.date = Some(moment.date);
            self.fade = moment.seconds;
            self.ease = moment.ease;
            self.timer = 0.0;
            if self.settled {
                self.settled = false;
                self.timer = self.fade;
            }
        }
        if shader != self.shader {
            self.shader = shader;
            self.fade = SHADER_FADE;
            self.ease = Ease::Smooth;
            self.timer = 0.0;
        }
        if self.timer == 0.0 {
            if std::mem::take(&mut self.black) {
                self.snapshot.fill([0.0, 0.0, 0.0, 1.0]);
            } else {
                self.snapshot.copy_from_slice(&self.buffer);
            }
        }
        let alpha = if self.timer == self.fade { 1.0 } else { self.ease.at(self.fade, self.timer) } as f32;
        let u = uniforms(s, self.date.as_ref().unwrap(), shader);
        let (day_time, night_time, month_time) = (u.day_time as f32, u.night_time as f32, u.month_time as f32);
        let (night_brightness, blend) = (u.night_brightness as f32, u.night_day_blend as f32);
        let (count, months) = crate::firmware::active();
        if count != self.months.0 {
            self.months = (count, months);
        }
        let [d1, d2, n1, n2] = match self.months.1.as_ref().and_then(|a| a.months()) {
            Some(m) => [&m.day[u.this_month], &m.day[u.next_month], &m.night[u.this_month], &m.night[u.next_month]].map(|t| Month::Texels(t)),
            None => [&self.days[u.this_month], &self.days[u.next_month], &self.nights[u.this_month], &self.nights[u.next_month]].map(Month::Fit),
        };
        for j in 0..H {
            for i in 0..W {
                let uv = [(i as f32 + 0.5) / W as f32, (j as f32 + 0.5) / H as f32];
                let c = if shader == 1 {
                    let (u, v) = (uv[0], uv[1]);
                    let far = (-0.5 * ((u - 1.5) * (u - 1.5) + (v - 1.5) * (v - 1.5))).exp();
                    let low = (u - 0.4) * (u - 0.4) / 6.0 + (v - 0.1) * (v - 0.1);
                    let pulse = 1.0 + 0.5 * day_time.cos();
                    let c = [
                        0.4 * (-0.4 * (1.0 - v)).exp() + 0.6 * (-16.0 * pulse * low).exp() + 0.375 * far,
                        0.3 * (-0.2 * (1.0 - v)).exp() + 0.25 * (-12.0 * low).exp() + 0.3 * far,
                        0.5 * (-0.1 * (1.0 - v)).exp() + 0.45 * (-8.0 * low).exp() + 0.6 * far,
                    ];
                    let e = (2.0 * (2.5 * (v - 0.2 * u - 0.4)).clamp(-10.0, 10.0)).exp();
                    c.map(|x| x * 0.4 * (1.0 + (e - 1.0) / (e + 1.0)))
                } else {
                    let st = smooth_coord(uv);
                    let day_glow = glow(day_time, uv);
                    let mid = (-0.01 * (month_time - 15.0) * (month_time - 15.0)).exp();
                    let value = light_window(day_time, 0.005, 0.01) * (-6.4 * uv[1] * (1.0 - light_window(day_time, 0.005, 0.005))).exp() * (day_glow + 0.6);
                    let saturation = (2.0 - (-6.4 * uv[1] * (1.0 - light_window(day_time, 0.01, 0.01))).exp() - 0.25 * mid) * (0.9 - day_glow);
                    let h1 = rgb2hsv(d1.at(st));
                    let h2 = rgb2hsv(d2.at(st));
                    let day1 = hsv2rgb([h1[0], h1[1] * saturation, h1[2] * value]).map(|x| x.clamp(0.0, 1.0));
                    let day2 = hsv2rgb([h2[0], h2[1] * saturation, h2[2] * value]).map(|x| x.clamp(0.0, 1.0));
                    let m = month_time;
                    let edge = ((uv[1] + 1.0 - 0.1 * m) * (0.1 + (0.4 / 9.0) * (m - 15.0) * (m - 15.0))).clamp(-10.0, 10.0);
                    let next = 1.0 - rise(edge);
                    let day = mix3(day1, day2, next);
                    let level = light_window(night_time, 0.005, 0.01) * (-6.4 * uv[1] * (1.0 - light_window(night_time, 0.005, 0.005))).exp() * (glow(night_time, uv) + 0.6);
                    let level = level.max(night_brightness).clamp(0.0, 1.0);
                    let night = mix3(n1.at(st), n2.at(st), next).map(|x| level * x);
                    mix3(night, day, blend)
                };
                // The snapshot, and the program over it by _Alpha (SRC_ALPHA, ONE_MINUS_SRC_ALPHA), into half floats.
                let under = self.snapshot[j * W + i];
                let out = &mut self.buffer[j * W + i];
                for k in 0..3 {
                    out[k] = half(c[k] * alpha + under[k] * (1.0 - alpha));
                }
                out[3] = half(alpha * alpha + under[3] * (1.0 - alpha));
            }
        }
        if self.timer < 1.5 * self.fade {
            self.timer += dt_sec;
        }
    }
}
