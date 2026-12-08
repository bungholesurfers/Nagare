//! The scene under Vulkan, pass for pass what `spline.rs`, `backdrop.rs`, `postprocess.rs` and `auto_exposure.rs` draw
//! under OpenGL, with the same programs (`programs.rs`) and the same uniforms, worked out by the same functions: the
//! backdrop into its 64 x 32 buffer, the wave's light into its own, the composite, the glare or the bloom, the display
//! pass - into the canvas, the frame `vk/mod.rs` turns over onto the screen - and AE. The wave is drawn from the mesh the
//! CPU built (`wave.rs`), or from the one `wave_gpu.rs` builds on the GPU.

use std::time::Instant;

use chrono::NaiveDateTime;

use crate::auto_exposure::{BLOCK, GAIN, READOUT_SEC};
use crate::backdrop::{self, flat, Ease, Moment, SHADER_FADE};
use crate::months;
use crate::perf::Pass;
use crate::postprocess::{
    self, bloom_weights, fill_noise, mid_grey_gain, Uniforms, BACK_H, BACK_W, BLOOM_MAX_OCTAVES, GLARE_H, GLARE_W, GRAIN_TILE,
    LEVELS, NOISE_SIZE, PRE_H,
};
use crate::settings::{NativeSettings, WaveSettings};
use crate::spline::{encode_texels, fresnel_texels, stitch, stripe_texels, ENCODE_SIDE, STRIPES_W};
use crate::vk::gpu::{as_bytes, Blend, Draw, Geometry, Gpu, Params, Program, Sampling, Tex, Vertex};
use crate::vk::programs;
use crate::vk::wave_gpu::WaveGpu;
use crate::wave::{self, Wave};

/// The tonemappers' uniforms, as `postprocess::set_tonemap` sets them.
fn set_tonemap(p: &mut Params, n: &NativeSettings, range: f32) {
    p.i("uTonemap", &[n.tonemap.round() as i32]);
    p.f("uTmLutMap", &crate::tonemap_gt7::lut_map());
    p.f("uTmRange", &[range]);
    p.f("uTmGain", &[n.tm_gain as f32]);
    p.f("uTmMatch", &[if n.tm_match != 0.0 { mid_grey_gain(n, range) as f32 } else { 1.0 }]);
    p.f("uTmSaturation", &[n.tm_saturation as f32]);
    p.i("uTmAgxLook", &[n.tm_agx_look.round() as i32]);
    p.f("uTmGt", &crate::postprocess::gt_uniforms(n, range));
    p.f("uTmHableWhite", &[n.tm_hable_white as f32]);
    p.f("uTmReinhardWhite", &[n.tm_reinhard_white as f32]);
}

/// A wave program's 4th Wall camera, as `spline::set_fourth_wall` sets it.
pub fn set_fourth_wall(p: &mut Params, view: Option<&crate::fourth_wall::View>, aspect: f64, dolly: f64) {
    match view {
        Some(v) => {
            p.f("uFourthWall", &v.clip_matrix(aspect, dolly));
            p.b("uFourthWallOn", true);
        }
        None => {
            let mut id = [0.0f32; 16];
            for i in 0..4 {
                id[i * 5] = 1.0;
            }
            p.f("uFourthWall", &id);
            p.b("uFourthWallOn", false);
        }
    }
}

/// The highlight desaturation's, as `postprocess::set_desaturate` sets them.
fn set_desaturate(p: &mut Params, n: &NativeSettings) {
    p.b("uDesatOn", n.desat_enabled != 0.0);
    p.f("uDesatStart", &[n.desat_start as f32]);
    p.f("uDesatRange", &[n.desat_range as f32]);
    p.f("uDesatWhiten", &[n.desat_whiten.clamp(0.0, 1.0) as f32]);
}

/// The backdrop's state, as `backdrop.rs` keeps it.
struct BackdropState {
    shader: i32,
    date: Option<NaiveDateTime>,
    serial: Option<u64>,
    timer: f64,
    fade: f64,
    ease: Ease,
}

struct Backdrop {
    console: Program,
    music: Program,
    copy: Program,
    months_day: Vec<Vec<f32>>,
    months_night: Vec<Vec<f32>>,
    /// `backdrop.rs`'s: the program over the firmware's textures and the textures, with firmware.rs's count.
    textured: Option<Program>,
    month_tex: (u64, Vec<Tex>),
    state: BackdropState,
    snapshot: Option<Tex>,
    /// Shows the first moment at once, as `backdrop.rs`'s does.
    settled: bool,
    /// Clears the buffer to black before the next ease, as at the app's start (`restart`).
    pub black: bool,
}

impl Backdrop {
    /// `backdrop.rs`'s: starts again as at the app's start, no moment had and the first eased in from black.
    fn restart(&mut self) {
        self.state = BackdropState { shader: 0, date: None, serial: None, timer: 0.0, fade: 0.0, ease: Ease::Smooth };
        self.black = true;
    }

    fn new(gpu: &Gpu) -> Self {
        Backdrop {
            console: gpu.program(programs::backdrop_console(), Vertex::Quad),
            music: gpu.program(programs::backdrop_music(), Vertex::Quad),
            copy: gpu.program(programs::backdrop_copy(), Vertex::Quad),
            months_day: months::DAY.iter().map(flat).collect(),
            months_night: months::NIGHT.iter().map(flat).collect(),
            textured: None,
            month_tex: (0, Vec::new()),
            state: BackdropState { shader: 0, date: None, serial: None, timer: 0.0, fade: 0.0, ease: Ease::Smooth },
            snapshot: None,
            settled: false,
            black: false,
        }
    }

    /// `backdrop.rs`'s draw: the ease's snapshot, then the program over it by _Alpha.
    fn draw(&mut self, gpu: &Gpu, encoder: &mut wgpu::CommandEncoder, s: &WaveSettings, moment: &Moment, dt_sec: f64, target: &Tex) {
        let (count, months) = crate::firmware::active();
        if count != self.month_tex.0 {
            let (w, h) = (crate::firmware::MONTH_W as u32, crate::firmware::MONTH_H as u32);
            let tex = |px: &Vec<u8>| gpu.texture(w, h, wgpu::TextureFormat::Rgba8Unorm, Sampling::LINEAR, Some(px));
            self.month_tex = (count, months.as_ref().and_then(|a| a.months()).map(|m| m.day.iter().chain(&m.night).map(tex).collect()).unwrap_or_default());
            if !self.month_tex.1.is_empty() && self.textured.is_none() {
                self.textured = Some(gpu.program(programs::backdrop_console_tex(), Vertex::Quad));
            }
        }
        let shader = if s.colour_shader.round() == 1.0 { 1 } else { 0 };
        let st = &mut self.state;
        if st.date.is_none() {
            st.shader = shader;
        }
        if Some(moment.serial) != st.serial {
            st.serial = Some(moment.serial);
            st.date = Some(moment.date);
            st.fade = moment.seconds;
            st.ease = moment.ease;
            st.timer = 0.0;
            if self.settled {
                self.settled = false;
                st.timer = st.fade;
            }
        }
        if shader != st.shader {
            st.shader = shader;
            st.fade = SHADER_FADE;
            st.ease = Ease::Smooth;
            st.timer = 0.0;
        }
        if self.snapshot.is_none() {
            let float = target.format == wgpu::TextureFormat::Rgba16Float;
            self.snapshot = Some(gpu.target(target.width, target.height, float, Sampling::NEAREST));
        }
        let shot = self.snapshot.as_ref().unwrap();
        let copy = self.copy.params();
        if self.state.timer == 0.0 {
            if std::mem::take(&mut self.black) {
                let source = [("uSrc", target)];
                let clear = Draw { clear: Some([0.0, 0.0, 0.0, 1.0]), mask: wgpu::ColorWrites::empty(), ..Draw::quad(shot.target(), &source) };
                gpu.draw(encoder, &self.copy, &copy, &clear);
            } else {
                gpu.draw(encoder, &self.copy, &copy, &Draw::quad(shot.target(), &[("uSrc", target)]));
            }
        }
        gpu.draw(encoder, &self.copy, &copy, &Draw::quad(target.target(), &[("uSrc", shot)]));

        let st = &self.state;
        let alpha = if st.timer == st.fade { 1.0 } else { st.ease.at(st.fade, st.timer) };
        let u = backdrop::uniforms(s, st.date.as_ref().unwrap(), shader);
        let draw = Draw { blend: Blend::Alpha, ..Draw::quad(target.target(), &[]) };
        if shader == 1 {
            let mut p = self.music.params();
            p.f("uDayTime", &[u.day_time as f32]).f("uAlpha", &[alpha as f32]);
            gpu.draw(encoder, &self.music, &p, &draw);
        } else {
            let t = &self.month_tex.1;
            let (program, bound) = match &self.textured {
                Some(p) if !t.is_empty() => (p, vec![("uDay1", &t[u.this_month]), ("uDay2", &t[u.next_month]), ("uNight1", &t[12 + u.this_month]), ("uNight2", &t[12 + u.next_month])]),
                _ => (&self.console, Vec::new()),
            };
            let mut p = program.params();
            if bound.is_empty() {
                p.f("uDay1", &self.months_day[u.this_month]);
                p.f("uDay2", &self.months_day[u.next_month]);
                p.f("uNight1", &self.months_night[u.this_month]);
                p.f("uNight2", &self.months_night[u.next_month]);
            }
            let draw = Draw { blend: Blend::Alpha, ..Draw::quad(target.target(), &bound) };
            p.f("uDayTime", &[u.day_time as f32]);
            p.f("uNightTime", &[u.night_time as f32]);
            p.f("uMonthTime", &[u.month_time as f32]);
            p.f("uNightBrightness", &[u.night_brightness as f32]);
            p.f("uNightDayBlend", &[u.night_day_blend as f32]);
            p.f("uAlpha", &[alpha as f32]);
            gpu.draw(encoder, program, &p, &draw);
        }
        let st = &mut self.state;
        if st.timer < 1.5 * st.fade {
            st.timer += dt_sec;
        }
    }
}

/// `auto_exposure.rs`'s passes. The state's texel pair is read back for the readout without waiting: a copy is asked
/// for, at most every half second, and read once the GPU has made it.
pub struct AutoExposure {
    reduce: Program,
    hist: Program,
    /// The average meter's histogram, 64 bins by 1.
    hist_tex: Tex,
    control: Program,
    stages: Option<(Tex, Tex)>,
    /// The middle step between the blocks and the zones, where a zone holds many blocks (auto_exposure::zone_split).
    mid: Option<Tex>,
    stages_float: bool,
    state: [Tex; 2],
    current: usize,
    /// Set to start again from no boost and no peak, as at the start, on the next update.
    pub fresh: bool,
    readback: wgpu::Buffer,
    pending: Option<std::sync::Arc<std::sync::atomic::AtomicU8>>,
    read_at: Option<Instant>,
    reading: crate::auto_exposure::Reading,
    /// The metering overlay (metering.rs): whether it wants the stages read back, the buffer such a read goes into
    /// with its layout (the stages' sizes and padded rows, and whether they hold halves), its map's flag, and the
    /// last snapshot taken.
    pub metering: bool,
    meter: Option<wgpu::Buffer>,
    meter_layout: ([u32; 2], u32, [u32; 2], u32, bool),
    /// The cells' side in blocks and the screen's size, as last metered, for the snapshot.
    meter_block: u32,
    meter_screen: [u32; 2],
    meter_pending: Option<std::sync::Arc<std::sync::atomic::AtomicU8>>,
    snapshot: Option<crate::metering::Snapshot>,
}

impl AutoExposure {
    /// `format` is the state's: 32-bit floats where the device filters them, half floats otherwise.
    fn new(gpu: &Gpu, format: wgpu::TextureFormat) -> Self {
        let first = |f: wgpu::TextureFormat| -> Vec<u8> {
            if f == wgpu::TextureFormat::Rgba32Float {
                as_bytes(&[0.0f32, -1.0, 0.0, 1.0]).to_vec()
            } else {
                // Half floats: 0, -1, 0, 1.
                as_bytes(&[0u16, 0xbc00, 0, 0x3c00]).to_vec()
            }
        };
        let state = [0, 1].map(|_| gpu.texture(1, 1, format, Sampling::NEAREST, Some(&first(format))));
        AutoExposure {
            reduce: gpu.program(programs::ae_reduce(), Vertex::Quad),
            hist: gpu.program(programs::ae_hist(), Vertex::Points),
            hist_tex: gpu.target(64, 1, true, Sampling::NEAREST),
            control: gpu.program(programs::ae_control(), Vertex::Quad),
            stages: None,
            mid: None,
            stages_float: false,
            state,
            current: 0,
            fresh: false,
            readback: gpu.device.create_buffer(&wgpu::BufferDescriptor {
                label: Some("ae readback"),
                size: 256,
                usage: wgpu::BufferUsages::MAP_READ | wgpu::BufferUsages::COPY_DST,
                mapped_at_creation: false,
            }),
            pending: None,
            read_at: None,
            reading: crate::auto_exposure::Reading::default(),
            metering: false,
            meter: None,
            meter_layout: ([0, 0], 0, [0, 0], 0, false),
            meter_block: 1,
            meter_screen: [1, 1],
            meter_pending: None,
            snapshot: None,
        }
    }

    /// The last snapshot of the stages the metering overlay asked for, with the latest reading.
    pub fn take_snapshot(&mut self) -> Option<crate::metering::Snapshot> {
        let mut s = self.snapshot.take()?;
        s.reading = self.reading;
        Some(s)
    }

    pub fn boost_texture(&self) -> &Tex {
        &self.state[self.current]
    }

    fn resize(&mut self, gpu: &Gpu, width: u32, height: u32, block: u32, float: bool) {
        let b = BLOCK as u32;
        let (w1, h1) = (width.div_ceil(b), height.div_ceil(b));
        let (w2, h2) = (w1.div_ceil(block), h1.div_ceil(block));
        let f = crate::auto_exposure::zone_split(block as i32) as u32;
        let (wm, hm) = (w1.div_ceil(f), h1.div_ceil(f));
        let mid_fits = match &self.mid {
            Some(m) => f > 1 && m.width == wm && m.height == hm,
            None => f == 1,
        };
        if self.stages_float == float && mid_fits && self.stages.as_ref().is_some_and(|(a, b)| a.width == w1 && a.height == h1 && b.width == w2 && b.height == h2) {
            return;
        }
        if let Some((a, b)) = self.stages.take() {
            gpu.release(a);
            gpu.release(b);
        }
        if let Some(m) = self.mid.take() {
            gpu.release(m);
        }
        self.stages = Some((gpu.target(w1, h1, float, Sampling::NEAREST), gpu.target(w2, h2, float, Sampling::NEAREST)));
        self.mid = (f > 1).then(|| gpu.target(wm, hm, float, Sampling::NEAREST));
        self.stages_float = float;
    }

    #[allow(clippy::too_many_arguments)]
    fn update(&mut self, gpu: &Gpu, encoder: &mut wgpu::CommandEncoder, settings: &NativeSettings, screen: &Tex, dt_sec: f64, tonemapped: Option<f64>, gt7: &Tex, hdr: Option<&crate::hdr::Hdr>) {
        let enabled = settings.ae_enabled != 0.0;
        let range = hdr.map_or(1.0, |h| h.range());
        let top = hdr.map_or(1.0, |h| h.top());
        let (target, meter) = crate::auto_exposure::targets(settings, hdr);
        let block = crate::auto_exposure::zone_blocks(settings, screen.width as i32) as u32;
        self.meter_block = block;
        self.meter_screen = [screen.width, screen.height];
        self.resize(gpu, screen.width, screen.height, block, range > 1.0);
        let (a, b) = self.stages.as_ref().unwrap();
        if enabled {
            // The screen to blocks; then, for the highlights' controller and the metering overlay, the blocks to zones -
            // in two steps where a zone holds many (zone_split). The average meter reads the blocks alone.
            let mut passes = vec![(screen, a, BLOCK, settings.ae_metering.round().clamp(0.0, 2.0) as i32)];
            if meter == 0 || self.metering {
                match &self.mid {
                    Some(m) => {
                        let f = crate::auto_exposure::zone_split(block as i32);
                        passes.push((a, m, f, 0));
                        passes.push((m, b, block as i32 / f, 0));
                    }
                    None => passes.push((a, b, block as i32, 0)),
                }
            }
            let cam = crate::auto_exposure::cam_uniforms(settings);
            for (src, dst, size, metric) in passes {
                let mut p = self.reduce.params();
                p.f("uGamma", &[tonemapped.unwrap_or(1.0) as f32]);
                set_tonemap(&mut p, settings, range);
                p.i("uSize", &[src.width as i32, src.height as i32]);
                p.i("uBlock", &[size]);
                p.i("uMetric", &[metric]);
                for (name, v) in ["uCamR", "uCamG", "uCamB", "uCamK", "uCamT"].into_iter().zip(cam) {
                    p.f(name, &v);
                }
                p.b("uTonemapped", tonemapped.is_some() && std::ptr::eq(src, screen));
                p.b("uSecond", !std::ptr::eq(src, screen));
                gpu.draw(encoder, &self.reduce, &p, &Draw::quad(dst.target(), &[("uSrc", src), ("uTmLut", gt7)]));
            }
            if meter == 1 {
                // The average meter's histogram: the blocks scattered into its bins, added up.
                let mut h = self.hist.params();
                h.i("uSize", &[a.width as i32, a.height as i32]);
                h.f("uCentre", &[settings.ae_centre_weight.clamp(0.0, 1.0) as f32]);
                let textures = [("uBlocks", a)];
                let draw = Draw {
                    target: self.hist_tex.target(),
                    clear: Some([0.0; 4]),
                    viewport: None,
                    blend: Blend::Add,
                    mask: wgpu::ColorWrites::ALL,
                    textures: &textures,
                    geometry: Geometry::Points { count: a.width * a.height },
                };
                gpu.draw(encoder, &self.hist, &h, &draw);
            }
        }
        // Starting again: the state as it was made.
        if std::mem::take(&mut self.fresh) {
            gpu.clear(encoder, self.state[self.current].target(), [0.0, -1.0, 0.0, 1.0]);
            self.reading = crate::auto_exposure::Reading::default();
        }
        let next = 1 - self.current;
        let mut p = self.control.params();
        p.i("uSize", &[b.width as i32, b.height as i32]);
        p.b("uEnabled", enabled);
        p.f("uTarget", &[target]);
        p.f("uMax", &[settings.ae_max_push as f32]);
        p.f("uMaxPull", &[settings.ae_max_pull as f32]);
        p.f("uPullAbove", &[settings.ae_pull_above as f32 * top]);
        p.f("uDt", &[dt_sec as f32]);
        p.f("uQuantile", &[settings.ae_percentile.clamp(0.0, 1.0) as f32]);
        p.f("uRise", &[settings.ae_push_time.max(0.01) as f32]);
        p.f("uFall", &[settings.ae_pull_time.max(0.01) as f32]);
        p.f("uGain", &[GAIN]);
        p.f("uLongTime", &[(settings.ae_long_minutes * 60.0) as f32]);
        p.f("uLongRange", &[settings.ae_long_range as f32]);
        p.f("uRange", &[top]);
        p.i("uMeter", &[meter]);
        let (low, high) = crate::auto_exposure::mean_band(settings);
        p.f("uMeanLow", &[low]);
        p.f("uMeanHigh", &[high]);
        p.f("uDeadband", &[settings.ae_mean_deadband.max(0.0) as f32]);
        let textures = [("uBlocks", b), ("uState", &self.state[self.current]), ("uHist", &self.hist_tex)];
        gpu.draw(encoder, &self.control, &p, &Draw::quad(self.state[next].target(), &textures));
        self.current = next;
        self.ask_readout(gpu, encoder);
    }

    /// Asks for a copy of the state's texel, if one is due and none is on its way.
    fn ask_readout(&mut self, gpu: &Gpu, encoder: &mut wgpu::CommandEncoder) {
        let every = if self.metering { crate::metering::READOUT_SEC } else { READOUT_SEC };
        if self.pending.is_some() || self.read_at.is_some_and(|t| t.elapsed().as_secs_f64() < every) {
            return;
        }
        self.read_at = Some(Instant::now());
        if let (true, None, Some((a, b))) = (self.metering, &self.meter_pending, self.stages.as_ref()) {
            // The stages, rows padded to 256 bytes as a copy to a buffer wants, the second after the first.
            let bpp = if self.stages_float { 8 } else { 4 };
            let row = |t: &Tex| (t.width * bpp).div_ceil(256) * 256;
            let (row_a, row_b) = (row(a), row(b));
            let size = (row_a * a.height + row_b * b.height) as u64;
            if self.meter.as_ref().is_none_or(|m| m.size() < size) {
                self.meter = Some(gpu.device.create_buffer(&wgpu::BufferDescriptor {
                    label: Some("ae stages readback"),
                    size,
                    usage: wgpu::BufferUsages::MAP_READ | wgpu::BufferUsages::COPY_DST,
                    mapped_at_creation: false,
                }));
            }
            let buffer = self.meter.as_ref().unwrap();
            for (t, offset, row) in [(a, 0u64, row_a), (b, (row_a * a.height) as u64, row_b)] {
                encoder.copy_texture_to_buffer(
                    t.texture.as_image_copy(),
                    wgpu::TexelCopyBufferInfo { buffer, layout: wgpu::TexelCopyBufferLayout { offset, bytes_per_row: Some(row), rows_per_image: Some(t.height) } },
                    wgpu::Extent3d { width: t.width, height: t.height, depth_or_array_layers: 1 },
                );
            }
            self.meter_layout = ([a.width, a.height], row_a, [b.width, b.height], row_b, self.stages_float);
            self.meter_pending = Some(std::sync::Arc::new(std::sync::atomic::AtomicU8::new(0)));
        }
        encoder.copy_texture_to_buffer(
            self.state[self.current].texture.as_image_copy(),
            wgpu::TexelCopyBufferInfo {
                buffer: &self.readback,
                layout: wgpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(256), rows_per_image: Some(1) },
            },
            wgpu::Extent3d { width: 1, height: 1, depth_or_array_layers: 1 },
        );
        self.pending = Some(std::sync::Arc::new(std::sync::atomic::AtomicU8::new(0)));
    }

    /// Once the frame that asked for a copy is submitted: maps it, and the stages' if asked.
    fn map_readout(&self) {
        for (flag, buffer) in [(&self.pending, Some(&self.readback)), (&self.meter_pending, self.meter.as_ref())] {
            if let (Some(flag), Some(buffer)) = (flag, buffer) {
                if flag.load(std::sync::atomic::Ordering::SeqCst) == 0 {
                    flag.store(1, std::sync::atomic::Ordering::SeqCst);
                    let flag = flag.clone();
                    buffer.slice(..).map_async(wgpu::MapMode::Read, move |r| {
                        flag.store(if r.is_ok() { 2 } else { 3 }, std::sync::atomic::Ordering::SeqCst);
                    });
                }
            }
        }
    }

    /// The peak, if AE has measured one, and the boost: the last copy read, which never waits for the GPU.
    pub fn readout(&mut self, format: wgpu::TextureFormat) -> crate::auto_exposure::Reading {
        // The stages' copy, once mapped: decoded by their format into a snapshot.
        let meter_state = self.meter_pending.as_ref().map(|f| f.load(std::sync::atomic::Ordering::SeqCst));
        if let (Some(2 | 3), Some(buffer)) = (meter_state, self.meter.as_ref()) {
            let mut snapshot = None;
            if let (Some(2), Ok(data)) = (meter_state, buffer.slice(..).get_mapped_range()) {
                let (a, row_a, b, row_b, halves) = self.meter_layout;
                let texel = |base: usize, w: u32, row: u32, x: u32, y: u32, channel: usize| -> f32 {
                    let _ = w;
                    let at = base + (y * row) as usize + if halves { (x * 8) as usize + channel * 2 } else { (x * 4) as usize + channel };
                    if halves {
                        half(u16::from_ne_bytes([data[at], data[at + 1]])) as f32
                    } else {
                        data[at] as f32 / 255.0
                    }
                };
                let grid = |base: usize, size: [u32; 2], row: u32, channel: usize| -> Vec<f32> {
                    (0..size[1]).flat_map(|y| (0..size[0]).map(move |x| (x, y))).map(|(x, y)| texel(base, size[0], row, x, y, channel)).collect()
                };
                let base_b = (row_a * a[1]) as usize;
                snapshot = Some(crate::metering::Snapshot {
                    blocks_max: grid(0, a, row_a, 0),
                    blocks_mean: grid(0, a, row_a, 1),
                    blocks_w: a[0] as usize,
                    blocks_h: a[1] as usize,
                    cells: grid(base_b, b, row_b, 0),
                    cells_mean: grid(base_b, b, row_b, 1),
                    cells_w: b[0] as usize,
                    cells_h: b[1] as usize,
                    cell_px: self.meter_block * BLOCK as u32,
                    screen: self.meter_screen,
                    reading: self.reading,
                });
                drop(data);
            }
            buffer.unmap();
            self.meter_pending = None;
            if snapshot.is_some() {
                self.snapshot = snapshot;
            }
        }
        let state = self.pending.as_ref().map(|f| f.load(std::sync::atomic::Ordering::SeqCst));
        if matches!(state, Some(2 | 3)) {
            if let (Some(2), Ok(data)) = (state, self.readback.slice(..).get_mapped_range()) {
                let f = |i: usize| -> f64 {
                    if format == wgpu::TextureFormat::Rgba32Float {
                        f32::from_ne_bytes(data[4 * i..4 * i + 4].try_into().unwrap()) as f64
                    } else {
                        half(u16::from_ne_bytes(data[2 * i..2 * i + 2].try_into().unwrap()))
                    }
                };
                let peak = f(1);
                self.reading = crate::auto_exposure::Reading { peak: (peak >= 0.0).then_some(peak), boost: f(0), slow: f(2) };
                drop(data);
            }
            self.readback.unmap();
            self.pending = None;
        }
        self.reading
    }
}

/// A half float's value.
fn half(h: u16) -> f64 {
    let sign = if h & 0x8000 != 0 { -1.0 } else { 1.0 };
    let exp = ((h >> 10) & 0x1f) as i32;
    let mant = (h & 0x3ff) as f64;
    sign * match exp {
        0 => mant * 2f64.powi(-24),
        31 => f64::INFINITY,
        _ => (1.0 + mant / 1024.0) * 2f64.powi(exp - 15),
    }
}

struct Bloom {
    down: Vec<Tex>,
    up: Vec<Tex>,
}

struct Glare {
    pre: Tex,
    pyramid: Vec<Tex>,
    across: Vec<Tex>,
    down: Vec<Tex>,
    acc: Tex,
}

/// The wave's mesh for a draw: its two vertex buffers, its indices and their count.
pub type MeshRef<'a> = ([&'a wgpu::Buffer; 2], &'a wgpu::Buffer, u32);

/// What is drawn after the composite, under its exposure (postprocess.rs's EXPOSED): given the screen the composite
/// wrote, auto exposure's texture, the exposure, and the wave's mesh.
pub type Under<'a> = &'a mut dyn FnMut(&Gpu, &mut wgpu::CommandEncoder, &Tex, &Tex, &postprocess::Expose, MeshRef);

/// The same within the passes, the renderer and the mesh already in hand.
type UnderPost<'a> = &'a mut dyn FnMut(&mut wgpu::CommandEncoder, &Tex, &Tex, &postprocess::Expose);

/// `postprocess.rs`'s passes.
struct Post {
    noise: Vec<u8>,
    noise_count: u32,
    frame: u32,
    noise_tex: Tex,
    back: Tex,
    glare: Glare,
    wave: Option<Tex>,
    /// The wave's sub-frames, added up in floats, while there are more than one, and how many there are this frame.
    wave_sum: Option<Tex>,
    subframes: usize,
    screen: Option<Tex>,
    hdr: Option<Tex>,
    bloom: Option<Bloom>,
    composite: Program,
    /// The composite with the wave as tinted glass (waveGlass), with the light in the water (sunShafts) or with
    /// both, each made when first it draws.
    composite_more: [Option<Program>; 3],
    /// The light in the water's pass and its small buffer, while it is on (shafts.rs).
    shafts: Option<Program>,
    volume: Option<Tex>,
    grain: Option<(Tex, f32)>,
    grain_bake: Program,
    source: Program,
    copy: Program,
    gaussian: Program,
    accumulate: Program,
    display: Program,
    bloom_down: Program,
    bloom_up: Program,
    ae: AutoExposure,
    /// Gran Turismo 7's table, which the display pass and AE's metering read, and the knobs it was baked for.
    gt7: Tex,
    gt7_key: Option<[u32; 5]>,
}

impl Post {
    /// The scene started over for the XMB's start played again: auto exposure from nothing, and the noise's and the
    /// grain's counters back to where the renderer starts them, as at the app's start.
    fn restart(&mut self) {
        self.ae.fresh = true;
        self.noise_count = 0;
        self.frame = 0;
    }

    fn new(gpu: &Gpu, ae_format: wgpu::TextureFormat) -> Self {
        let noise = vec![0u8; NOISE_SIZE * NOISE_SIZE * 4];
        let noise_sampling = Sampling { linear: false, repeat_u: true, repeat_v: true };
        let n = NOISE_SIZE as u32;
        let noise_tex = gpu.texture(n, n, wgpu::TextureFormat::Rgba8Unorm, noise_sampling, Some(&noise));
        let float = |w: i32, h: i32| gpu.target(w as u32, h as u32, true, Sampling::LINEAR);
        let glare = Glare {
            pre: float(GLARE_W, PRE_H),
            pyramid: (0..LEVELS).map(|l| float(GLARE_W >> l, GLARE_H >> l)).collect(),
            across: (0..LEVELS).map(|l| float(GLARE_W >> l, GLARE_H >> l)).collect(),
            down: (0..LEVELS).map(|l| float(GLARE_W >> l, GLARE_H >> l)).collect(),
            acc: float(GLARE_W, GLARE_H),
        };
        let p = |s| gpu.program(s, Vertex::Quad);
        Post {
            noise,
            noise_count: 0,
            frame: 0,
            noise_tex,
            back: float(BACK_W, BACK_H),
            glare,
            wave: None,
            wave_sum: None,
            subframes: 1,
            screen: None,
            hdr: None,
            bloom: None,
            composite: p(programs::composite()),
            composite_more: [None, None, None],
            shafts: None,
            volume: None,
            grain: None,
            grain_bake: p(programs::grain_bake()),
            source: p(programs::glare_source()),
            copy: p(programs::glare_copy()),
            gaussian: p(programs::gaussian()),
            accumulate: p(programs::accumulate()),
            display: p(programs::display()),
            bloom_down: p(programs::bloom_down()),
            bloom_up: p(programs::bloom_up()),
            ae: AutoExposure::new(gpu, ae_format),
            gt7: gpu.cube(1, wgpu::TextureFormat::Rgba16Float, Sampling::LINEAR, Some(&[0, 0, 0, 0, 0, 0, 0, 0x3c])),
            gt7_key: None,
        }
    }

    /// Bakes Gran Turismo 7's table again if it is the curve and its knobs moved.
    fn update_gt7(&mut self, gpu: &Gpu, n: &NativeSettings, range: f32) {
        if n.tonemap.round() != 6.0 {
            return;
        }
        let p = postprocess::gt7_params(n, range);
        if self.gt7_key != Some(p.key()) {
            let halves: Vec<u16> = crate::tonemap_gt7::bake(&p).iter().map(|&v| crate::tonemap_gt7::to_half(v)).collect();
            let old = std::mem::replace(&mut self.gt7, gpu.cube(crate::tonemap_gt7::LUT_SIZE as u32, wgpu::TextureFormat::Rgba16Float, Sampling::LINEAR, Some(as_bytes(&halves))));
            gpu.release(old);
            self.gt7_key = Some(p.key());
        }
    }

    fn resize(&mut self, gpu: &Gpu, width: u32, height: u32) {
        if self.wave.as_ref().is_some_and(|w| w.width == width && w.height == height) {
            return;
        }
        for t in [self.wave.take(), self.wave_sum.take(), self.screen.take(), self.hdr.take()].into_iter().flatten() {
            gpu.release(t);
        }
        if let Some(b) = self.bloom.take() {
            b.down.into_iter().chain(b.up).for_each(|t| gpu.release(t));
        }
        self.wave = Some(gpu.target(width, height, false, Sampling::LINEAR));
        self.screen = Some(gpu.target(width, height, false, Sampling::LINEAR));
    }

    #[allow(clippy::too_many_arguments)]
    fn present(
        &mut self,
        gpu: &Gpu,
        encoder: &mut wgpu::CommandEncoder,
        canvas: &Tex,
        s: &WaveSettings,
        fade: f64,
        gamma: f64,
        native: &NativeSettings,
        dt_sec: f64,
        hdr: Option<&crate::hdr::Hdr>,
        glass: [[f32; 4]; 2],
        shafts: Option<&crate::shafts::Shafts>,
        under: Option<UnderPost>,
        mark: &mut dyn FnMut(&mut wgpu::CommandEncoder, Pass),
    ) {
        mark(encoder, Pass::Composite);
        let range = hdr.map_or(1.0, |h| h.range());
        let (width, height) = (canvas.width, canvas.height);
        self.resize(gpu, width, height);
        let u = postprocess::uniforms(s, fade, gamma, native.glare_radius_factor());
        let octaves = native.bloom_octaves.round().clamp(1.0, BLOOM_MAX_OCTAVES as f64) as usize;
        if native.glare_mode != 0.0 && self.bloom.as_ref().is_none_or(|b| b.down.len() < octaves) {
            if let Some(b) = self.bloom.take() {
                b.down.into_iter().chain(b.up).for_each(|t| gpu.release(t));
            }
            let (mut w, mut h) = (width.div_ceil(2).max(1), height.div_ceil(2).max(1));
            let (mut down, mut up) = (Vec::new(), Vec::new());
            while down.len() < octaves {
                down.push(gpu.target(w, h, true, Sampling::LINEAR));
                up.push(gpu.target(w, h, true, Sampling::LINEAR));
                (w, h) = (w.div_ceil(2).max(1), h.div_ceil(2).max(1));
            }
            self.bloom = Some(Bloom { down, up });
        }
        self.frame = self.frame.wrapping_add(1);
        let tonemapped = native.tonemap.round() != 0.0;
        if tonemapped && self.hdr.is_none() {
            self.hdr = Some(gpu.target(width, height, true, Sampling::LINEAR));
        }
        self.noise_count = fill_noise(&mut self.noise, self.noise_count, s.dither);
        let n = NOISE_SIZE as u32;
        gpu.write(&self.noise_tex.texture, n, n, wgpu::TextureFormat::Rgba8Unorm, &self.noise);
        let grain = postprocess::grain_uniforms(native, width as i32);
        if native.noise_enabled != 0.0 && grain.mode == 1 {
            if self.grain.as_ref().is_none_or(|(_, scale)| *scale != grain.scale) {
                if let Some((t, _)) = self.grain.take() {
                    gpu.release(t);
                }
                let tile = gpu.target(GRAIN_TILE as u32, GRAIN_TILE as u32, true, Sampling::NEAREST);
                let mut p = self.grain_bake.params();
                p.f("uGrainScale", &[grain.scale]);
                gpu.draw(encoder, &self.grain_bake, &p, &Draw::quad(tile.target(), &[]));
                self.grain = Some((tile, grain.scale));
            }
        } else if let Some((t, _)) = self.grain.take() {
            gpu.release(t);
        }
        self.update_gt7(gpu, native, range);
        let screen = if tonemapped { self.hdr.as_ref().unwrap() } else { self.screen.as_ref().unwrap() };
        let wave = if self.subframes > 1 { self.wave_sum.as_ref().unwrap() } else { self.wave.as_ref().unwrap() };

        // The light in the water behind the wave: its small buffer, made as it comes on and freed as it goes, and
        // its pass.
        match shafts {
            Some(sh) => {
                let (w, h) = sh.size();
                if self.volume.as_ref().is_some_and(|t| (t.width, t.height) != (w, h)) {
                    gpu.release(self.volume.take().unwrap());
                }
                if self.volume.is_none() {
                    self.volume = Some(gpu.target(w, h, true, Sampling::LINEAR));
                }
                if self.shafts.is_none() {
                    self.shafts = Some(gpu.program(programs::shafts(), Vertex::Quad));
                }
                let (program, volume) = (self.shafts.as_ref().unwrap(), self.volume.as_ref().unwrap());
                let mut p = program.params();
                for (name, v) in sh.uniforms() {
                    p.f(name, &v);
                }
                p.f("uRay", &sh.rays());
                gpu.draw(encoder, program, &p, &Draw::quad(volume.target(), &[]));
            }
            None => {
                if let Some(t) = self.volume.take() {
                    gpu.release(t);
                }
            }
        }
        // The composite: the console's, or with the wave as tinted glass, the light in the water or both, each made
        // on its first use.
        let (glassy, lit_water) = (glass[0][3] > 0.0, shafts.is_some());
        let variant = postprocess::composite_variant(glassy, lit_water);
        if let Some(i) = variant.filter(|i| self.composite_more[*i].is_none()) {
            self.composite_more[i] = Some(gpu.program(programs::composite_more(glassy, lit_water), Vertex::Quad));
        }
        let composite = match variant {
            Some(i) => self.composite_more[i].as_ref().unwrap(),
            None => &self.composite,
        };
        let mut c = composite.params();
        c.f("uScreen", &[width as f32, height as f32]);
        c.f("uWaveScale", &[1.0 / self.subframes as f32]);
        for (i, name) in ["uColour1", "uColour2", "uColour3", "uColour4"].iter().enumerate() {
            c.f(name, &u.colours[i]);
        }
        c.f("uExposure", &[u.exposure as f32]);
        c.f("uWhiteSqrRcp", &[u.white_sqr_rcp as f32]);
        c.f("uThreshold", &[u.threshold as f32]);
        c.f("uGamma", &[u.gamma as f32]);
        c.b("uNoiseOn", native.noise_enabled != 0.0);
        c.f("uNoiseRead", &[native.noise_read as f32]);
        c.f("uNoiseShot", &[native.noise_shot as f32]);
        c.f("uNoiseChroma", &[native.noise_chroma.clamp(0.0, 1.0) as f32]);
        c.f("uNoiseSize", &[native.noise_size.round() as f32]);
        c.u("uNoiseFrame", self.frame);
        c.i("uNoiseMode", &[grain.mode]);
        c.f("uGrainAmount", &[grain.amount]);
        c.f("uGrainScale", &[grain.scale]);
        c.f("uGrainIso", &[grain.iso_stops]);
        set_desaturate(&mut c, native);
        c.i("uTonemap", &[native.tonemap.round() as i32]);
        if glassy {
            c.f("uGlass", &glass[0]);
            c.f("uGlassOwn", &glass[1]);
        }
        let grain_tex = self.grain.as_ref().map_or(&self.noise_tex, |(t, _)| t);
        let mut textures = vec![("uBack", &self.back), ("uWave", wave), ("uNoise", &self.noise_tex), ("uBoost", self.ae.boost_texture()), ("uGrainTex", grain_tex)];
        textures.extend(self.volume.as_ref().filter(|_| lit_water).map(|t| ("uVolume", t)));
        gpu.draw(encoder, composite, &c, &Draw::quad(screen.target(), &textures));
        // The app's own light under the exposure, onto the composite, before the glare is taken from it.
        if let Some(under) = under {
            mark(encoder, Pass::SunGlint);
            under(encoder, screen, self.ae.boost_texture(), &postprocess::Expose::new(&u, tonemapped));
        }

        mark(encoder, Pass::Glare);
        let glare = if native.glare_mode != 0.0 {
            self.draw_bloom(gpu, encoder, s, native, screen)
        } else {
            self.draw_console_glare(gpu, encoder, &u, screen)
        };

        mark(encoder, Pass::Display);
        let mut d = self.display.params();
        d.f("uScreen", &[width as f32, height as f32]);
        d.f("uGlareWeight", &[u.glare_weight as f32]);
        set_desaturate(&mut d, native);
        d.f("uGamma", &[u.gamma as f32]);
        set_tonemap(&mut d, native, range);
        let textures = [("uScreenTex", screen), ("uGlare", glare), ("uNoise", &self.noise_tex), ("uTmLut", &self.gt7)];
        gpu.draw(encoder, &self.display, &d, &Draw::quad(canvas.target(), &textures));

        // Auto exposure meters, for the next frame's, the composite the screen still holds - before the glare - or,
        // as aeSource asks, the frame as it goes to the window, before the particles.
        mark(encoder, Pass::Ae);
        if native.ae_source != 0.0 && native.ae_enabled != 0.0 {
            self.ae.update(gpu, encoder, native, canvas, dt_sec, None, &self.gt7, hdr);
        } else {
            self.ae.update(gpu, encoder, native, screen, dt_sec, tonemapped.then_some(u.gamma), &self.gt7, hdr);
        }
    }

    fn draw_console_glare<'t>(&'t self, gpu: &Gpu, encoder: &mut wgpu::CommandEncoder, u: &Uniforms, screen: &Tex) -> &'t Tex {
        let g = &self.glare;
        gpu.draw(encoder, &self.source, &self.source.params(), &Draw::quad(g.pre.target(), &[("uSrc", screen)]));
        let copy = self.copy.params();
        gpu.draw(encoder, &self.copy, &copy, &Draw::quad(g.pyramid[0].target(), &[("uSrc", &g.pre)]));
        for l in 1..LEVELS {
            gpu.draw(encoder, &self.copy, &copy, &Draw::quad(g.pyramid[l].target(), &[("uSrc", &g.pyramid[l - 1])]));
        }
        for l in 0..LEVELS {
            let t = &g.pyramid[l];
            let mut p = self.gaussian.params();
            p.f("uWeights", &u.gauss);
            p.i("uTaps", &[u.taps]);
            p.f("uStep", &[1.0 / t.width as f32, 0.0]);
            gpu.draw(encoder, &self.gaussian, &p, &Draw::quad(g.across[l].target(), &[("uSrc", t)]));
            p.f("uStep", &[0.0, 1.0 / t.height as f32]);
            gpu.draw(encoder, &self.gaussian, &p, &Draw::quad(g.down[l].target(), &[("uSrc", &g.across[l])]));
        }
        let mut a = self.accumulate.params();
        a.f("uWeight", &u.levels);
        let names = ["uLevel0", "uLevel1", "uLevel2", "uLevel3", "uLevel4", "uLevel5"];
        let textures: Vec<(&str, &Tex)> = names.iter().zip(&g.down).map(|(n, t)| (*n, t)).collect();
        gpu.draw(encoder, &self.accumulate, &a, &Draw::quad(g.acc.target(), &textures));
        &g.acc
    }

    fn draw_bloom<'t>(&'t self, gpu: &Gpu, encoder: &mut wgpu::CommandEncoder, s: &WaveSettings, native: &NativeSettings, screen: &'t Tex) -> &'t Tex {
        let bloom = self.bloom.as_ref().unwrap();
        let octaves = (native.bloom_octaves.round().clamp(1.0, BLOOM_MAX_OCTAVES as f64) as usize).min(bloom.down.len());
        let weights = bloom_weights(s, native, octaves);
        for l in 0..octaves {
            let src = if l == 0 { screen } else { &bloom.down[l - 1] };
            let mut p = self.bloom_down.params();
            p.f("uTexel", &[1.0 / src.width as f32, 1.0 / src.height as f32]);
            p.b("uSource", l == 0);
            gpu.draw(encoder, &self.bloom_down, &p, &Draw::quad(bloom.down[l].target(), &[("uSrc", src)]));
        }
        for l in (0..octaves).rev() {
            let coarser = (l + 1 < octaves).then(|| &bloom.up[l + 1]);
            let mut p = self.bloom_up.params();
            p.f("uWeight", &weights[l]);
            p.b("uHasCoarser", coarser.is_some());
            let texel = coarser.map_or([0.0, 0.0], |c| [1.0 / c.width as f32, 1.0 / c.height as f32]);
            p.f("uTexel", &texel);
            let textures = [("uOctave", &bloom.down[l]), ("uCoarser", coarser.unwrap_or(&bloom.down[l]))];
            gpu.draw(encoder, &self.bloom_up, &p, &Draw::quad(bloom.up[l].target(), &textures));
        }
        &bloom.up[0]
    }
}

/// The wave, its backdrop and the passes after it.
pub struct Scene {
    program: Program,
    /// The lit program (wavelight.rs): the console's with the app's lights as gain on its light, made when first one
    /// shines.
    lit: Option<Program>,
    mesh: wgpu::Buffer,
    uv: wgpu::Buffer,
    indices: wgpu::Buffer,
    index_count: u32,
    /// The 4th Wall tab's wireframe: its program and its lines over the mesh, the grid's edges then the diagonals,
    /// made for a step (0: not yet).
    wire: Program,
    lines: wgpu::Buffer,
    lines_step: usize,
    lines_grid: u32,
    lines_all: u32,
    stripes: Tex,
    fres_lut: Tex,
    encode: Tex,
    backdrop: Backdrop,
    /// Whether the wave is drawn: not into another monitor's window (extra.rs), which shows the backdrop alone.
    pub wave_shown: bool,
    post: Post,
    ae_format: wgpu::TextureFormat,
}

impl Scene {
    pub fn new(gpu: &Gpu, ae_format: wgpu::TextureFormat) -> Self {
        let indices = stitch(&wave::indices());
        use wgpu::BufferUsages as U;
        let mesh = gpu.device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("wave mesh"),
            size: (wave::VERTICES * wave::RECORD * 4) as u64,
            usage: U::VERTEX | U::COPY_DST,
            mapped_at_creation: false,
        });
        let stripes_sampling = Sampling { linear: true, repeat_u: true, repeat_v: false };
        Scene {
            program: gpu.program(programs::wave(), Vertex::Wave),
            lit: None,
            wire: gpu.program(programs::wireframe(), Vertex::WaveLines),
            lines: gpu.buffer("wave lines", &vec![0u8; 2 * crate::fourth_wall::WAVE_EDGES_MOST], wgpu::BufferUsages::INDEX | wgpu::BufferUsages::COPY_DST),
            lines_step: 0,
            lines_grid: 0,
            lines_all: 0,
            mesh,
            uv: gpu.buffer("wave uv", as_bytes(&wave::texcoords()), U::VERTEX),
            indices: gpu.buffer("wave indices", as_bytes(&indices), U::INDEX),
            index_count: indices.len() as u32,
            stripes: gpu.texture(STRIPES_W as u32, 4, wgpu::TextureFormat::R8Unorm, stripes_sampling, Some(&stripe_texels())),
            fres_lut: gpu.texture(512, 1, wgpu::TextureFormat::Rg8Unorm, Sampling::LINEAR, Some(&fresnel_texels())),
            encode: gpu.texture(ENCODE_SIDE as u32, ENCODE_SIDE as u32, wgpu::TextureFormat::Rg8Unorm, Sampling::LINEAR, Some(&encode_texels())),
            backdrop: Backdrop::new(gpu),
            wave_shown: true,
            post: Post::new(gpu, ae_format),
            ae_format,
        }
    }

    /// `spline.rs`'s draw, into `canvas`: the wave from `built`, the GPU's mesh, or else the CPU's in `wave`; `light`
    /// the app's lights on it through its own shading (wavelight.rs), and `gobo` the disco ball's pattern for them;
    /// `under` draws the app's own light under the camera's exposure.
    #[allow(clippy::too_many_arguments)]
    pub fn draw(
        &mut self,
        gpu: &Gpu,
        encoder: &mut wgpu::CommandEncoder,
        canvas: &Tex,
        wave: &Wave,
        built: Option<&WaveGpu>,
        fade: f64,
        settings: &WaveSettings,
        dt_sec: f64,
        moment: &Moment,
        gamma: f64,
        native: &NativeSettings,
        hdr: Option<&crate::hdr::Hdr>,
        light: &crate::wavelight::WaveLight,
        gobo: Option<&Tex>,
        under: Option<Under>,
        mark: &mut dyn FnMut(&mut wgpu::CommandEncoder, Pass),
    ) {
        mark(encoder, Pass::Backdrop);
        self.backdrop.draw(gpu, encoder, settings, moment, dt_sec, &self.post.back);
        let post = &mut self.post;
        post.resize(gpu, canvas.width, canvas.height);
        let mesh = match built {
            Some(g) => &g.mesh,
            None if self.wave_shown => {
                gpu.queue.write_buffer(&self.mesh, 0, as_bytes(&wave.mesh));
                &self.mesh
            }
            None => &self.mesh,
        };
        let lit = self.wave_shown && light.any();
        if lit && self.lit.is_none() {
            self.lit = Some(gpu.program(programs::wave_lit(), Vertex::Wave));
        }
        let program = match (&self.lit, lit) {
            (Some(p), true) => p,
            _ => &self.program,
        };
        let mut p = program.params();
        if lit {
            for (name, v) in light.uniforms() {
                p.f(name, &v);
            }
        }
        p.f("uMipmapBias", &[settings.mipmap_bias as f32]);
        p.f("uFresnel", &[settings.fresnel as f32]);
        p.f("uSpacing", &[settings.spacing as f32]);
        p.f("uThinness", &[settings.thinness as f32]);
        // Once a sub-frame, each with its eye and its brightness; more than one add up in a float buffer, which the
        // composite averages.
        let subframes = crate::wave::subframes();
        let aspect = canvas.width as f64 / canvas.height.max(1) as f64;
        let view = crate::fourth_wall::view(native, aspect);
        post.subframes = subframes.len();
        if post.subframes > 1 && post.wave_sum.is_none() {
            post.wave_sum = Some(gpu.target(canvas.width, canvas.height, true, Sampling::LINEAR));
        }
        let target = if post.subframes > 1 { post.wave_sum.as_ref().unwrap() } else { post.wave.as_ref().unwrap() };
        mark(encoder, Pass::Wave);
        let console = [("uStripes", &self.stripes), ("uFresLut", &self.fres_lut), ("uEncode", &self.encode)];
        let lights = [console[0], console[1], console[2], ("uGobo", gobo.unwrap_or(&self.encode))];
        let textures: &[(&str, &Tex)] = if lit { &lights } else { &console };
        if !self.wave_shown {
            gpu.clear(encoder, target.target(), [0.0; 4]);
        }
        for (i, &(dolly, gain)) in subframes.iter().enumerate().filter(|_| self.wave_shown) {
            p.f("uBrightness", &[(settings.brightness * gain) as f32]);
            p.f("uDolly", &crate::wave::dolly_clip(dolly));
            set_fourth_wall(&mut p, view.as_ref(), aspect, dolly);
            let draw = Draw {
                target: target.target(),
                clear: (i == 0).then_some([0.0; 4]),
                viewport: None,
                blend: Blend::Add,
                // Its light in red and green; with the glass, how much of it the eye looks through in the fourth.
                mask: if lit && light.glass.is_some() { wgpu::ColorWrites::RED | wgpu::ColorWrites::GREEN | wgpu::ColorWrites::ALPHA } else { wgpu::ColorWrites::RED | wgpu::ColorWrites::GREEN },
                textures,
                geometry: Geometry::Indexed { vertices: [mesh, &self.uv], indices: &self.indices, count: self.index_count },
            };
            gpu.draw(encoder, program, &p, &draw);
        }

        let glass = if lit { light.glass_uniform() } else { [[0.0; 4]; 2] };
        let geometry: MeshRef = ([mesh, &self.uv], &self.indices, self.index_count);
        let mut hook = under.map(|f| move |e: &mut wgpu::CommandEncoder, screen: &Tex, boost: &Tex, expose: &postprocess::Expose| f(gpu, e, screen, boost, expose, geometry));
        let hook = hook.as_mut().map(|h| h as UnderPost);
        post.present(gpu, encoder, canvas, settings, fade, gamma, native, dt_sec, hdr, glass, light.shafts.as_ref(), hook, mark);
    }

    /// Shows the backdrop's first moment at once: this renderer takes over from another.
    pub fn settle_backdrop(&mut self) {
        self.backdrop.settled = true;
    }

    /// The scene started over for the XMB's start played again: the backdrop, auto exposure, the noise and the grain
    /// start again as at the app's start.
    pub fn restart(&mut self) {
        self.backdrop.restart();
        self.post.restart();
    }

    /// Once the frame is submitted: maps the AE readout asked for in it.
    pub fn submitted(&self) {
        self.post.ae.map_readout();
    }

    /// The wave's light buffer as the composite reads it - the sub-frames' sum while motion-blurred - and its scale, one
    /// over the sub-frames, for the disco ball's spots.
    pub fn wave_light(&self) -> Option<(&Tex, f32)> {
        let wave = if self.post.subframes > 1 { self.post.wave_sum.as_ref() } else { self.post.wave.as_ref() };
        wave.map(|w| (w, 1.0 / self.post.subframes as f32))
    }

    /// The wave's mesh as it was last drawn - `built`, the GPU's, or the CPU's - for the disco ball's light.
    pub fn wave_geometry<'a>(&'a self, built: Option<&'a wgpu::Buffer>) -> Geometry<'a> {
        Geometry::Indexed { vertices: [built.unwrap_or(&self.mesh), &self.uv], indices: &self.indices, count: self.index_count }
    }

    /// The 4th Wall tab's wireframe (fourth_wall.rs) over `canvas`: the mesh's lines through the tab's camera, over
    /// the frame as drawn so far, or on their own over black.
    pub fn draw_wireframe(&mut self, gpu: &Gpu, encoder: &mut wgpu::CommandEncoder, canvas: &Tex, built: Option<&wgpu::Buffer>, native: &NativeSettings) {
        let Some(wire) = crate::fourth_wall::wireframe(native) else { return };
        if self.lines_step != wire.step {
            let (edges, grid) = crate::fourth_wall::wave_edges(wire.step);
            gpu.queue.write_buffer(&self.lines, 0, as_bytes(&edges));
            self.lines_step = wire.step;
            self.lines_grid = grid as u32;
            self.lines_all = edges.len() as u32;
        }
        let aspect = canvas.width as f64 / canvas.height.max(1) as f64;
        let view = crate::fourth_wall::view(native, aspect);
        let dolly = crate::wave::subframes().last().map_or(0.0, |s| s.0);
        let mut p = self.wire.params();
        p.f("uDolly", &crate::wave::dolly_clip(dolly));
        set_fourth_wall(&mut p, view.as_ref(), aspect, dolly);
        p.f("uColour", &wire.colour);
        let draw = Draw {
            target: canvas.target(),
            clear: wire.solo.then_some([0.0, 0.0, 0.0, 1.0]),
            viewport: None,
            blend: Blend::Alpha,
            mask: wgpu::ColorWrites::ALL,
            textures: &[],
            geometry: Geometry::Indexed {
                vertices: [built.unwrap_or(&self.mesh), &self.uv],
                indices: &self.lines,
                count: if wire.diagonals { self.lines_all } else { self.lines_grid },
            },
        };
        gpu.draw(encoder, &self.wire, &p, &draw);
    }

    /// AE's last peak and boost, as read back.
    pub fn auto_exposure(&mut self) -> crate::auto_exposure::Reading {
        self.post.ae.readout(self.ae_format)
    }

    /// Whether the metering overlay wants AE's stages read back (metering.rs), and the last snapshot of them.
    pub fn set_metering(&mut self, on: bool) {
        self.post.ae.metering = on;
    }

    pub fn take_snapshot(&mut self) -> Option<crate::metering::Snapshot> {
        self.post.ae.take_snapshot()
    }
}
