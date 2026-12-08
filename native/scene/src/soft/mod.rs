//! Nagare's own software renderer: the console's scene drawn on the CPU, a fallback for machines whose GPU draws
//! nothing - no graphics device is used at all (src/softgfx.rs). It draws what OpenGL and Vulkan draw of the scene, program for program
//! from the same uniforms, worked out by the same functions: the backdrop (`backdrop.rs`), the wave's light
//! (`wave.rs`, on `raster.rs`) with the app's lights on and through it (`sun.rs`'s `Lit`) and the light in the
//! water (`sun.rs`'s `Volume`), the composite, the sun's own light under the exposure (`sun.rs`, `sunglare.rs`), the
//! console's glare or the bloom and the display pass (`post.rs`), the particles (`particles.rs`), the disco ball's
//! spots (`disco.rs`), the ball itself and its sprites (`ball.rs`), maru-chan and the lanterns (`maru.rs`) and the
//! 4th Wall tab's wireframe (`wire.rs`) - with the app's auto exposure (`ae.rs`) and grain (`grain.rs`), into an
//! 8-bit canvas, rows bottom first, which `window_frame` stretches into the window's buffer; the panel and the overlays
//! are painted over that on the CPU too (`ui.rs`). What it leaves out - HDR, the passes over the finished frame, the
//! blur, maru-chan's reflection - is held while it draws (src/main.rs, `SOFTWARE_UNDRAWN`).
//!
//! The work is shared between a pool of threads made once (`par`): Windows takes tens of microseconds to make a thread,
//! too many for every pass of every frame.

mod ae;
mod backdrop;
mod ball;
mod fastmath;
mod grain;
mod logo;
mod maru;
mod particles;
mod post;
mod raster;
mod disco;
mod sun;
mod sunglare;
pub mod ui;
mod wave;
mod wire;

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Condvar, Mutex, OnceLock};

use crate::backdrop::Moment;
use crate::postprocess::{self, fill_noise, GLARE_H, GLARE_W, LEVELS, NOISE_SIZE, PRE_H};
use crate::settings::{NativeSettings, WaveSettings};

/// How many pixels the passes' kernels take at once (`lanes!`): eight, a 256-bit register of f32s.
pub(crate) const LANES: usize = 8;
pub(crate) type Lanes = [f32; LANES];

/// Whether the CPU runs AVX2, which the kernels are compiled for a second time (`lanes!`); NAGARE_SOFT_SCALAR set
/// keeps to the first, to compare the two.
#[inline]
#[cfg_attr(not(target_arch = "x86_64"), allow(dead_code))]
pub fn avx2() -> bool {
    static AVX2: OnceLock<bool> = OnceLock::new();
    *AVX2.get_or_init(|| {
        #[cfg(target_arch = "x86_64")]
        let avx2 = std::is_x86_feature_detected!("avx2");
        #[cfg(not(target_arch = "x86_64"))]
        let avx2 = false;
        avx2 && std::env::var_os("NAGARE_SOFT_SCALAR").is_none()
    })
}

/// A kernel compiled twice - as it is, and for AVX2, where the compiler takes its loops over `Lanes` eight at a time
/// into a register - and run as the CPU allows. The same code either way, and Rust never fuses a multiply and an add
/// on its own, so both give the same numbers to the bit. `lanes!(fn name(args) { body })` makes `name`.
macro_rules! lanes {
    ($(#[$m:meta])* $v:vis fn $name:ident$(<$($lt:lifetime),*>)?($($arg:ident: $ty:ty),* $(,)?) $(-> $ret:ty)? $body:block) => {
        $(#[$m])*
        $v fn $name$(<$($lt),*>)?($($arg: $ty),*) $(-> $ret)? {
            #[inline(always)]
            fn any$(<$($lt),*>)?($($arg: $ty),*) $(-> $ret)? $body
            #[cfg(target_arch = "x86_64")]
            #[target_feature(enable = "avx2")]
            fn avx2$(<$($lt),*>)?($($arg: $ty),*) $(-> $ret)? {
                any($($arg),*)
            }
            #[cfg(target_arch = "x86_64")]
            if $crate::soft::avx2() {
                // SAFETY: the CPU was asked whether it runs AVX2.
                return unsafe { avx2($($arg),*) };
            }
            any($($arg),*)
        }
    };
}
pub(crate) use lanes;

/// The rows a task draws: the rasteriser's bins and the full-screen passes go a band of them at a time.
pub const BAND: usize = 8;

pub(crate) fn threads() -> usize {
    std::thread::available_parallelism().map_or(4, |n| n.get())
}

type Task = &'static (dyn Fn(usize) + Sync);

/// The renderer's threads, made once and kept. Each job's tasks are taken by whichever thread is free next, the
/// caller's among them.
struct Pool {
    job: Mutex<(u64, usize, Option<Task>)>,
    wake: Condvar,
    busy: Mutex<usize>,
    done: Condvar,
    next: AtomicUsize,
    workers: usize,
    one: Mutex<()>,
}

impl Pool {
    fn run(&self, tasks: usize, f: Task) {
        loop {
            let i = self.next.fetch_add(1, Ordering::Relaxed);
            if i >= tasks {
                break;
            }
            f(i);
        }
    }

    fn work(&self) {
        let mut seen = 0;
        loop {
            let (tasks, f) = {
                let mut job = self.job.lock().unwrap();
                while job.0 == seen {
                    job = self.wake.wait(job).unwrap();
                }
                seen = job.0;
                (job.1, job.2.unwrap())
            };
            self.run(tasks, f);
            let mut busy = self.busy.lock().unwrap();
            *busy -= 1;
            if *busy == 0 {
                self.done.notify_all();
            }
        }
    }
}

fn pool() -> &'static Pool {
    static POOL: OnceLock<&'static Pool> = OnceLock::new();
    POOL.get_or_init(|| {
        let workers = threads().saturating_sub(1);
        let pool: &'static Pool = Box::leak(Box::new(Pool {
            job: Mutex::new((0, 0, None)),
            wake: Condvar::new(),
            busy: Mutex::new(0),
            done: Condvar::new(),
            next: AtomicUsize::new(0),
            workers,
            one: Mutex::new(()),
        }));
        for i in 0..workers {
            let _ = std::thread::Builder::new().name(format!("nagare-soft-{i}")).spawn(move || pool.work());
        }
        pool
    })
}

/// Runs `f` for each of 0..`tasks` on the pool, returning when all are done. A panic in a task is a bug; it takes the
/// process down rather than leave the pool waiting.
fn par(tasks: usize, f: &(dyn Fn(usize) + Sync)) {
    if tasks <= 1 {
        for i in 0..tasks {
            f(i);
        }
        return;
    }
    let pool = pool();
    let _one = pool.one.lock().unwrap();
    let guard = |i: usize| {
        if std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| f(i))).is_err() {
            std::process::abort();
        }
    };
    let guard: &(dyn Fn(usize) + Sync) = &guard;
    // SAFETY: `guard` is used only until every worker has checked out of this job, which is waited for below, and the
    // job forgets it before this returns; a panic inside it aborts, so it cannot unwind past the wait.
    let task: Task = unsafe { std::mem::transmute::<&(dyn Fn(usize) + Sync), Task>(guard) };
    pool.next.store(0, Ordering::Relaxed);
    *pool.busy.lock().unwrap() = pool.workers;
    {
        let mut job = pool.job.lock().unwrap();
        job.0 += 1;
        job.1 = tasks;
        job.2 = Some(task);
    }
    pool.wake.notify_all();
    pool.run(tasks, task);
    let mut busy = pool.busy.lock().unwrap();
    while *busy > 0 {
        busy = pool.done.wait(busy).unwrap();
    }
    drop(busy);
    pool.job.lock().unwrap().2 = None;
}

/// A buffer cut into runs of `n`, each for one task to take.
fn slots<T>(buf: &mut [T], n: usize) -> Vec<Mutex<Option<&mut [T]>>> {
    buf.chunks_mut(n.max(1)).map(|c| Mutex::new(Some(c))).collect()
}

/// `x` as a half-float target holds it: rounded to the nearest of 11 significant bits, held to the largest half. Values
/// below the halves' normal range keep their f32 precision, which is finer than the GPU's but far below a step of the
/// screen.
#[inline]
fn half(x: f32) -> f32 {
    let bits = x.to_bits();
    let rounded = f32::from_bits((bits.wrapping_add(0x0fff + ((bits >> 13) & 1))) & !0x1fff);
    if rounded.is_finite() {
        rounded.clamp(-65504.0, 65504.0)
    } else {
        x
    }
}

/// The frame's buffers, sized for the canvas, rows bottom first.
pub(crate) struct Buffers {
    w: usize,
    h: usize,
    /// The wave's light, `_Encode`'s red and green, added up (sub-frames together), and the glass's depth third.
    wave: Vec<[u16; 3]>,
    subframes: usize,
    /// The composite: 8-bit values, or exposed light in half floats under a native tonemapper; the glare's mask fourth.
    screen: Vec<[f32; 4]>,
    pre: Vec<[f32; 3]>,
    levels: Vec<Vec<[f32; 3]>>,
    down: Vec<Vec<[f32; 3]>>,
    acc: Vec<[f32; 3]>,
    /// The exponential bloom's octaves, while it is on.
    bloom: Vec<post::Octave>,
    /// preexpose_Noise's red, a channel's (all three alike).
    noise: Vec<u8>,
    canvas: Vec<[u8; 4]>,
}

/// The software renderer: its buffers and the state its passes keep from frame to frame.
pub struct Soft {
    b: Buffers,
    backdrop: backdrop::Backdrop,
    wave: wave::Textures,
    particles: particles::Particles,
    noise_count: u32,
    noise_rgba: Vec<u8>,
    gt7: Option<([u32; 5], Vec<f32>)>,
    tonemap: Option<post::Tonemap>,
    ae: ae::Ae,
    grain: grain::Grain,
    /// The light in the water's buffer, while it is on.
    volume: sun::Volume,
    /// The sun glare's buffers, while it is on.
    sun_glare: sunglare::SunGlare,
    /// The wireframe's lines, while it is on.
    wire: wire::Wire,
    /// The disco ball's pattern, while it throws spots.
    gobo: disco::Gobo,
    /// The copy of the canvas maru-chan's glass reads.
    maru_scene: Vec<[u8; 4]>,
    /// The copy of the canvas the disco ball's mirrors read.
    ball_scene: Vec<[u8; 4]>,
    /// Frames drawn, which picks the noise's frame.
    frame: u32,
}

impl Default for Soft {
    fn default() -> Self {
        Self::new()
    }
}

impl Soft {
    pub fn new() -> Self {
        let (gw, gh) = (GLARE_W as usize, GLARE_H as usize);
        Soft {
            b: Buffers {
                w: 0,
                h: 0,
                wave: Vec::new(),
                subframes: 1,
                screen: Vec::new(),
                pre: vec![[0.0; 3]; gw * PRE_H as usize],
                levels: vec![Vec::new(); LEVELS],
                down: vec![Vec::new(); LEVELS],
                acc: vec![[0.0; 3]; gw * gh],
                bloom: Vec::new(),
                noise: vec![0; NOISE_SIZE * NOISE_SIZE],
                canvas: Vec::new(),
            },
            backdrop: backdrop::Backdrop::default(),
            wave: wave::Textures::default(),
            particles: particles::Particles::default(),
            noise_count: 0,
            noise_rgba: vec![0; NOISE_SIZE * NOISE_SIZE * 4],
            gt7: None,
            tonemap: None,
            ae: ae::Ae::default(),
            grain: grain::Grain::default(),
            volume: sun::Volume::new(),
            sun_glare: sunglare::SunGlare::default(),
            wire: wire::Wire::default(),
            gobo: disco::Gobo::default(),
            maru_scene: Vec::new(),
            ball_scene: Vec::new(),
            frame: 0,
        }
    }

    /// What auto exposure reads now.
    pub fn auto_exposure(&self) -> crate::auto_exposure::Reading {
        self.ae.reading()
    }

    /// Shows the backdrop's first moment at once: this renderer takes over from another.
    pub fn settle_backdrop(&mut self) {
        self.backdrop.settled = true;
    }

    /// The scene started over for the XMB's start played again: the backdrop, auto exposure, the noise and the grain
    /// start again as at the app's start.
    pub fn restart(&mut self) {
        self.backdrop.restart();
        self.ae.fresh = true;
        self.noise_count = 0;
        self.frame = 0;
    }

    /// The canvas as drawn: `w` x `h` RGBA, 8 bits a channel, rows bottom first.
    pub fn canvas(&self) -> (&[u8], usize, usize) {
        let c = &self.b.canvas;
        // SAFETY: [u8; 4] is four bytes with no padding.
        let bytes = unsafe { std::slice::from_raw_parts(c.as_ptr().cast::<u8>(), c.len() * 4) };
        (bytes, self.b.w, self.b.h)
    }

    /// The finished frame for a window of `w` x `h`, into `out` (0RGB, rows top first, as softbuffer takes it): the
    /// canvas stretched to it - bilinearly, clamped to the edge, with weights in 256ths. At the canvas's own size it is
    /// the canvas turned over.
    pub fn window_frame(&self, out: &mut [u32], w: usize, h: usize) {
        let (cw, ch) = (self.b.w, self.b.h);
        if cw == 0 || ch == 0 || w == 0 || h == 0 || out.len() < w * h {
            return;
        }
        // Each window column's two canvas texels and the second's weight.
        let cols: Vec<(u32, u32, u32)> = (0..w)
            .map(|i| {
                let x = ((i as f32 + 0.5) / w as f32 * cw as f32 - 0.5).clamp(0.0, (cw - 1) as f32);
                let x0 = x as usize;
                (x0 as u32, (x0 + 1).min(cw - 1) as u32, ((x - x0 as f32) * 256.0 + 0.5) as u32)
            })
            .collect();
        let same = (cw, ch) == (w, h);
        let bands = slots(&mut out[..w * h], BAND * w);
        par(bands.len(), &|k| {
            let band = bands[k].lock().unwrap().take().unwrap();
            let mut mid = vec![[0u16; 4]; cw];
            for (j, row) in band.chunks_mut(w).enumerate() {
                self.frame_row(row, &mut mid, &cols, same, k * BAND + j, h);
            }
        });
    }

    /// The window's row `top` of `window_frame`, into `row`: `cols` holds each column's two canvas texels and the
    /// second's weight, `same` that the canvas is the window's size; `mid`, a canvas row's room, holds the two canvas
    /// rows blended. In whole numbers throughout, so the order of the two blends changes nothing.
    fn frame_row(&self, row: &mut [u32], mid: &mut [[u16; 4]], cols: &[(u32, u32, u32)], same: bool, top: usize, h: usize) {
        let (cw, ch) = (self.b.w, self.b.h);
        let canvas = &self.b.canvas;
        if same {
            let src = &canvas[(ch - 1 - top) * cw..(ch - top) * cw];
            for (o, p) in row.iter_mut().zip(src) {
                *o = (p[0] as u32) << 16 | (p[1] as u32) << 8 | p[2] as u32;
            }
            return;
        }
        // The canvas's rows run from the bottom: the window's row `top` lies 1 - t up it.
        let y = ((1.0 - (top as f32 + 0.5) / h as f32) * ch as f32 - 0.5).clamp(0.0, (ch - 1) as f32);
        let y0 = y as usize;
        let fy = ((y - y0 as f32) * 256.0 + 0.5) as u16;
        let y1 = (y0 + 1).min(ch - 1);
        let (r0, r1) = (&canvas[y0 * cw..(y0 + 1) * cw], &canvas[y1 * cw..(y1 + 1) * cw]);
        // Down the canvas first, in 256ths (at most 255 x 256, which a u16 holds), then across.
        for ((m, a), b) in mid.iter_mut().zip(r0).zip(r1) {
            for k in 0..4 {
                m[k] = a[k] as u16 * (256 - fy) + b[k] as u16 * fy;
            }
        }
        for (o, &(x0, x1, fx)) in row.iter_mut().zip(cols) {
            let (a, b) = (mid[x0 as usize], mid[x1 as usize]);
            let v = |k: usize| (a[k] as u32 * (256 - fx) + b[k] as u32 * fx + 32768) >> 16;
            *o = v(0) << 16 | v(1) << 8 | v(2);
        }
    }

    fn resize(&mut self, w: usize, h: usize) {
        if (self.b.w, self.b.h) == (w, h) {
            return;
        }
        self.b.w = w;
        self.b.h = h;
        self.b.wave = vec![[0; 3]; w * h];
        self.b.screen = vec![[0.0; 4]; w * h];
        self.b.canvas = vec![[0, 0, 0, 255]; w * h];
    }

    /// Draws the backdrop, the wave and the passes after it into the canvas, `w` x `h`: what `spline.rs` and
    /// `vk/scene.rs` draw, at the scene's `fade` and `gamma`, `dt_sec` after the last frame, with the app's `light`
    /// on and through the wave.
    #[allow(clippy::too_many_arguments)]
    pub fn draw_scene(&mut self, wave: &crate::wave::Wave, s: &WaveSettings, fade: f64, dt_sec: f64, moment: &Moment, gamma: f64, native: &NativeSettings, light: &crate::wavelight::WaveLight, under: &crate::sunglint::Under, w: usize, h: usize) {
        if w == 0 || h == 0 {
            return;
        }
        self.resize(w, h);
        let t0 = std::time::Instant::now();
        self.backdrop.draw(s, moment, dt_sec);
        let t1 = std::time::Instant::now();
        let view = crate::fourth_wall::view(native, w as f64 / h as f64);
        let lit = light.any().then(|| sun::Lit::new(light, Some(&self.gobo)));
        self.b.subframes = wave::draw(&self.wave, wave, s, view.as_ref(), lit.as_ref(), w, h, &mut self.b.wave);
        let tw = std::time::Instant::now();
        if let Some(sh) = &light.shafts {
            self.volume.draw(sh);
        }
        let t2 = std::time::Instant::now();
        let u = postprocess::uniforms(s, fade, gamma, 1.0);
        let tonemapped = native.tonemap.round() != 0.0;
        self.noise_count = fill_noise(&mut self.noise_rgba, self.noise_count, s.dither);
        for (n, rgba) in self.b.noise.iter_mut().zip(self.noise_rgba.chunks(4)) {
            *n = rgba[0];
        }
        // Gran Turismo 7's table, baked again as its knobs move.
        let lut = if native.tonemap.round() == 6.0 {
            let p = postprocess::gt7_params(native, 1.0);
            if self.gt7.as_ref().is_none_or(|(key, _)| *key != p.key()) {
                self.gt7 = Some((p.key(), crate::tonemap_gt7::bake(&p).into_iter().map(half).collect()));
            }
            self.gt7.as_ref().map(|(_, l)| l.as_slice())
        } else {
            None
        };
        // The tonemapper, made again as its knobs move.
        if self.tonemap.as_ref().is_none_or(|t| t.key != post::Tonemap::key_of(native)) {
            self.tonemap = Some(post::Tonemap::new(native, lut));
        }
        let tonemap = self.tonemap.as_ref().unwrap();
        let desat = post::Desat::new(native);
        let t3 = std::time::Instant::now();
        self.frame = self.frame.wrapping_add(1);
        let noise = self.grain.frame(native, w, self.frame);
        let extras = post::Extras { volume: light.shafts.as_ref().map(|_| &self.volume), glass: light.glass.map(|_| light.glass_uniform()) };
        post::composite(&mut self.b, &u, &self.backdrop.buffer, tonemapped, &desat, self.ae.boost(), noise.as_ref(), extras);
        let tc = std::time::Instant::now();
        // The sun's own light, under the exposure, onto the composite before the glare is taken from it.
        if under.any() {
            let ex = sun::Exposed::new(&postprocess::Expose::new(&u, tonemapped), self.ae.boost());
            if let Some(g) = &under.over {
                wave::draw_over(&self.wave, wave, view.as_ref(), g, &under.clouds, &ex, w, h, &mut self.b.screen);
            }
            for f in under.flakes.iter().flatten() {
                let look = sun::FlakeLook::new(f, under.sun, h as f32);
                wave::draw_flakes(&self.wave, wave, view.as_ref(), &look, &under.clouds, &ex, w, h, &mut self.b.screen);
            }
            sun::draw_stars(under.stars, &under.clouds, &ex, w, h, &mut self.b.screen);
            if let Some(g) = &under.glare {
                self.sun_glare.draw(g, &under.clouds, wave, &self.wave.tris, &self.wave.texcoords, view.as_ref(), &ex, w, h, &mut self.b.screen);
            }
        }
        if under.glare.is_none() {
            self.sun_glare.release();
        }
        let t4 = std::time::Instant::now();
        let bloom = native.glare_mode != 0.0;
        if bloom {
            post::bloom(&mut self.b, s, native);
        } else {
            self.b.bloom.clear();
            post::glare(&mut self.b, &u);
        }
        let t5 = std::time::Instant::now();
        post::display(&mut self.b, &u, tonemap, &desat, bloom);
        let t6 = std::time::Instant::now();
        // Auto exposure meters, for the next frame's composite, the frame as it goes to the window (before the
        // particles) or, as aeSource asks, the composite before the glare.
        let src = if native.ae_source != 0.0 {
            ae::Source::Canvas(&self.b.canvas)
        } else {
            ae::Source::Screen(&self.b.screen, tonemapped.then_some((u.gamma as f32, tonemap)))
        };
        self.ae.update(native, src, w, h, dt_sec);
        let t7 = std::time::Instant::now();
        if std::env::var_os("NAGARE_SOFT_TIMES").is_some() {
            let ms = |a: std::time::Instant, b: std::time::Instant| (b - a).as_secs_f64() * 1e3;
            eprintln!("soft: backdrop {:.2} wave {:.2} volume {:.2} setup {:.2} composite {:.2} sun {:.2} glare {:.2} display {:.2} ae {:.2}", ms(t0, t1), ms(t1, tw), ms(tw, t2), ms(t2, t3), ms(t3, tc), ms(tc, t4), ms(t4, t5), ms(t5, t6), ms(t6, t7));
        }
    }

    /// Draws `system`'s particles over the canvas, as `particles.rs` draws them.
    pub fn draw_particles(&mut self, system: &crate::particles_sim::System, palette: &[u32], gamma: f64, native: &NativeSettings) {
        let (w, h) = (self.b.w, self.b.h);
        if w == 0 || h == 0 {
            return;
        }
        let view = crate::fourth_wall::view(native, w as f64 / h as f64);
        self.particles.draw(system, palette, gamma, view.as_ref(), w, h, &mut self.b.canvas);
    }

    /// Bakes the pattern the disco ball projects, before the scene is drawn: the wave's own shading may read it.
    pub fn bake_disco(&mut self, disco: &crate::disco::Disco) {
        if disco.ball.is_none() {
            self.gobo.release();
        } else {
            self.gobo.bake(disco);
        }
    }

    /// The wave lit by the disco ball's pattern, then the ball and its sprites, over the canvas (disco.rs), its sprites
    /// laid out at `frame`'s pixels.
    pub fn draw_disco(&mut self, disco: &crate::disco::Disco, wave: &crate::wave::Wave, fade: f32, native: &NativeSettings, frame: [f32; 2]) {
        let (w, h) = (self.b.w, self.b.h);
        if w == 0 || h == 0 {
            return;
        }
        let view = crate::fourth_wall::view(native, w as f64 / h as f64);
        self.gobo.draw_lit(disco, &self.wave.tris, wave, view.as_ref(), fade, w, h, &mut self.b.canvas);
        // The ball and its sprites over the spots, its spots on the wave fainter where the wave's light is (the
        // sub-frames' codes averaged, as the GPU's buffer holds them).
        let b = &mut self.b;
        let (codes, n) = (&b.wave, b.subframes.max(1) as f32);
        let read = |u: f32, v: f32| -> f32 {
            if codes.len() < w * h {
                return 0.0;
            }
            let x = ((u * w as f32) as isize).clamp(0, w as isize - 1) as usize;
            let y = ((v * h as f32) as isize).clamp(0, h as isize - 1) as usize;
            let p = codes[y * w + x];
            let (r, g) = ((p[0] as f32 / n / 255.0).min(1.0), (p[1] as f32 / n / 255.0).min(1.0));
            ((r * 0.03125 + g * 0.5) * 7.0).clamp(0.0, 1.0)
        };
        ball::draw(disco, fade, frame, w, h, &mut b.canvas, &mut self.ball_scene, &read);
    }

    /// maru-chan, its smoke and spray, the lanterns and the star glints over the canvas, at the scene's `fade` (maru.rs).
    pub fn draw_maru(&mut self, maru: &crate::maru::Maru, fade: f32) {
        maru::draw(maru, fade, self.b.w, self.b.h, &mut self.b.canvas, &mut self.maru_scene);
    }

    /// The 4th Wall tab's wireframe over the canvas, when it is on (wire.rs).
    pub fn draw_wireframe(&mut self, wave: &crate::wave::Wave, native: &NativeSettings) {
        self.wire.draw(wave, native, self.b.w, self.b.h, &mut self.b.canvas);
    }

    /// The boot logo's `frame` of `raf` over the canvas (logo.rs).
    pub fn draw_boot_logo(&mut self, raf: &crate::raf::Raf, frame: &crate::raf::Frame) {
        logo::draw(raf, frame, self.b.w, self.b.h, &mut self.b.canvas);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The passes' times on their own, away from the app: `cargo test --release -p nagare-scene soft_times -- --ignored --nocapture`.
    #[test]
    #[ignore]
    fn soft_times() {
        let (w, h) = (1280, 720);
        let s = WaveSettings::default();
        let mut native = NativeSettings::default();
        let mut wave = crate::wave::Wave::new();
        for _ in 0..120 {
            wave.update(&s, 1.0 / 60.0, w as f64 / h as f64, true);
        }
        let moment = Moment { date: chrono::NaiveDate::from_ymd_opt(2007, 6, 15).unwrap().and_hms_opt(10, 0, 0).unwrap(), seconds: 0.0, serial: 1, ease: Default::default() };
        let mut soft = Soft::new();
        soft.settle_backdrop();
        let light = crate::wavelight::WaveLight::default();
        let under = crate::sunglint::Under::new(None, &native, &[], crate::sunglint::Clouds::default());
        soft.draw_scene(&wave, &s, 1.0, 1.0 / 60.0, &moment, 1.0, &native, &light, &under, 960, 540);
        for _ in 0..3 {
            let t = std::time::Instant::now();
            let mut out = vec![0u32; 1920 * 1080];
            soft.window_frame(&mut out, 1920, 1080);
            let n = out[100];
            let t1 = t.elapsed();
            let t = std::time::Instant::now();
            out.truncate(960 * 540);
            soft.window_frame(&mut out, 960, 540);
            let n2 = out[100];
            eprintln!("soft: stretch to 1080p {t1:?}, turned at 540p {:?} ({n} {n2})", t.elapsed());
        }
        for tonemap in [0.0, 3.0] {
            native.tonemap = tonemap;
            for _ in 0..5 {
                soft.draw_scene(&wave, &s, 1.0, 1.0 / 60.0, &moment, 1.0, &native, &light, &under, w, h);
            }
        }
    }
}
