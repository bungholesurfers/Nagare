//! The Vulkan renderer, through wgpu (on macOS, which has no Vulkan of its own, wgpu's Metal): `--renderer vulkan`, or
//! the Resources tab's renderer. It draws what the OpenGL renderer draws, with the same programs (`glsl.rs` rewrites
//! them for Vulkan, `programs.rs` lists them) and the same uniforms, worked out by the same functions, into a canvas laid
//! out in memory as OpenGL's framebuffer is; presenting turns it over onto the screen, then paints egui over it. Its own
//! addition is `wave_gpu.rs`: spline.elf's stages as compute passes, on the GPU as on the console's SPU.
//!
//! `main.rs` holds a `VkGfx` per scene window, in place of the OpenGL context, and calls it as it calls the OpenGL
//! layers: the frame begins, the scene and the particles are drawn, the blur is captured and laid, then `present`. A
//! frame is one command encoder, submitted as it is presented; GPU times come from timestamps, read back a few frames
//! late, and AE's readout the same way, so that nothing in a frame waits for the GPU.

pub mod blur;
pub mod egui;
pub mod glsl;
pub mod gpu;
pub mod particles;
pub mod programs;
pub mod scene;
pub mod particles_gpu;
pub mod wave_gpu;

use std::sync::atomic::{AtomicU8, Ordering};
use std::sync::Arc;

use winit::window::Window;

use crate::perf::{Pass, Perf, PASSES};
use crate::sim::Sim;
use gpu::{Draw, Gpu, Program, Sampling, Tex, Vertex};

// Frames of timestamps in flight, the most a frame writes, and each frame's room in the buffer they are resolved into,
// whose offsets must be multiples of 256.
const RING: usize = 4;
const STAMPS: u32 = 64;
const RESOLVE_STRIDE: u64 = 512;

/// One frame's timestamps: the intervals they bracket, by pass, and their readback.
struct Slot {
    intervals: Vec<(Pass, u32, u32)>,
    used: u32,
    read: wgpu::Buffer,
    /// 0 free, 1 mapping, 2 mapped, 3 failed.
    state: Arc<AtomicU8>,
    /// Its pipeline statistics (gpu::Stats): each query's pass, and their readback and its state.
    counted: Vec<Pass>,
    stats_read: Option<wgpu::Buffer>,
    stats_state: Arc<AtomicU8>,
}

/// A pipeline statistics query's results, in bytes: STATS_TYPES' four numbers.
const STATS_BYTES: u64 = 32;

/// Reads a slot's buffer once mapped, and frees it: `read` takes the mapped bytes.
fn take_mapped<T>(buffer: &wgpu::Buffer, state: &AtomicU8, read: impl FnOnce(&[u8]) -> T) -> Option<T> {
    let mut out = None;
    match state.load(Ordering::SeqCst) {
        2 => {
            if let Ok(data) = buffer.slice(..).get_mapped_range() {
                out = Some(read(&data));
            }
            buffer.unmap();
            state.store(0, Ordering::SeqCst);
        }
        3 => {
            buffer.unmap();
            state.store(0, Ordering::SeqCst);
        }
        _ => {}
    }
    out
}

/// The GPU's times per pass, from timestamps written between the passes; and the work each pass did, where the
/// device counts it (`gpu::Stats`).
struct Timer {
    set: wgpu::QuerySet,
    resolve: wgpu::Buffer,
    stats: Option<(std::rc::Rc<std::cell::RefCell<gpu::Stats>>, wgpu::Buffer)>,
    slots: Vec<Slot>,
    current: usize,
    /// Whether this frame is timed: the overlay or a report asks, and its slot was free.
    on: bool,
    open: Option<(Pass, u32)>,
    period_ns: f64,
}

impl Timer {
    fn new(gpu: &Gpu) -> Self {
        let d = &gpu.device;
        let total = RING as u32 * STAMPS;
        let buffer = |label, usage| d.create_buffer(&wgpu::BufferDescriptor { label: Some(label), size: (STAMPS * 8) as u64, usage, mapped_at_creation: false });
        let counts = d.features().contains(wgpu::Features::PIPELINE_STATISTICS_QUERY);
        let stats_size = gpu::STATS_PER_FRAME as u64 * STATS_BYTES;
        let stats = counts.then(|| {
            let recorder = std::rc::Rc::new(std::cell::RefCell::new(gpu::Stats {
                set: d.create_query_set(&wgpu::QuerySetDescriptor {
                    label: Some("pipeline statistics"),
                    ty: wgpu::QueryType::PipelineStatistics(gpu::STATS_TYPES),
                    count: RING as u32 * gpu::STATS_PER_FRAME,
                }),
                base: 0,
                used: 0,
                charged: Vec::new(),
                on: false,
                pass: None,
            }));
            *gpu.stats.borrow_mut() = Some(recorder.clone());
            let resolve = d.create_buffer(&wgpu::BufferDescriptor {
                label: Some("pipeline statistics"),
                size: RING as u64 * stats_size,
                usage: wgpu::BufferUsages::QUERY_RESOLVE | wgpu::BufferUsages::COPY_SRC,
                mapped_at_creation: false,
            });
            (recorder, resolve)
        });
        Timer {
            stats,
            set: d.create_query_set(&wgpu::QuerySetDescriptor { label: Some("timestamps"), ty: wgpu::QueryType::Timestamp, count: total }),
            resolve: d.create_buffer(&wgpu::BufferDescriptor {
                label: Some("timestamps"),
                size: RING as u64 * RESOLVE_STRIDE,
                usage: wgpu::BufferUsages::QUERY_RESOLVE | wgpu::BufferUsages::COPY_SRC,
                mapped_at_creation: false,
            }),
            slots: (0..RING)
                .map(|_| Slot {
                    intervals: Vec::new(),
                    used: 0,
                    read: buffer("timestamps read", wgpu::BufferUsages::MAP_READ | wgpu::BufferUsages::COPY_DST),
                    state: Arc::new(AtomicU8::new(0)),
                    counted: Vec::new(),
                    stats_read: counts.then(|| {
                        d.create_buffer(&wgpu::BufferDescriptor {
                            label: Some("pipeline statistics read"),
                            size: stats_size,
                            usage: wgpu::BufferUsages::MAP_READ | wgpu::BufferUsages::COPY_DST,
                            mapped_at_creation: false,
                        })
                    }),
                    stats_state: Arc::new(AtomicU8::new(0)),
                })
                .collect(),
            current: 0,
            on: false,
            open: None,
            period_ns: gpu.queue.get_timestamp_period() as f64,
        }
    }

    /// Moves to the next slot; returns the times of the frame it held, if they are in, and the work it counted.
    fn begin(&mut self, timing: bool) -> (Option<[f64; PASSES]>, Option<crate::perf::Work>) {
        self.current = (self.current + 1) % RING;
        let slot = &mut self.slots[self.current];
        let period_ns = self.period_ns;
        let times = take_mapped(&slot.read, &slot.state, |data| {
            let stamp = |i: u32| u64::from_ne_bytes(data[8 * i as usize..8 * i as usize + 8].try_into().unwrap());
            let mut t = [0.0; PASSES];
            for &(pass, a, b) in &slot.intervals {
                t[pass as usize] += stamp(b).saturating_sub(stamp(a)) as f64 * period_ns / 1e6;
            }
            t
        });
        let work = slot.stats_read.as_ref().and_then(|read| {
            take_mapped(read, &slot.stats_state, |data| {
                let mut w = [[0u64; 4]; PASSES];
                for (q, pass) in slot.counted.iter().enumerate() {
                    for (k, n) in w[*pass as usize].iter_mut().enumerate() {
                        let at = q * STATS_BYTES as usize + 8 * k;
                        *n += u64::from_ne_bytes(data[at..at + 8].try_into().unwrap());
                    }
                }
                w
            })
        });
        // A slot still being read back is left as it is - the frame goes untimed - or its times, once in, would be
        // read against no intervals: all nought.
        let slot = &mut self.slots[self.current];
        let free = slot.state.load(Ordering::SeqCst) == 0 && slot.stats_state.load(Ordering::SeqCst) == 0;
        self.on = timing && free;
        if free {
            slot.intervals.clear();
            slot.used = 0;
            slot.counted.clear();
        }
        if let Some((stats, _)) = &self.stats {
            let mut s = stats.borrow_mut();
            s.base = self.current as u32 * gpu::STATS_PER_FRAME;
            s.used = 0;
            s.charged.clear();
            s.on = self.on;
            s.pass = None;
        }
        self.open = None;
        (times, work)
    }

    /// Tells the pipeline statistics which pass is open.
    fn count_as(&self, pass: Option<Pass>) {
        if let Some((stats, _)) = &self.stats {
            stats.borrow_mut().pass = pass;
        }
    }

    fn stamp(&mut self, encoder: &mut wgpu::CommandEncoder) -> Option<u32> {
        let slot = &mut self.slots[self.current];
        if !self.on || slot.used >= STAMPS {
            return None;
        }
        let i = slot.used;
        slot.used += 1;
        encoder.write_timestamp(&self.set, self.current as u32 * STAMPS + i);
        Some(i)
    }

    fn begin_pass(&mut self, encoder: &mut wgpu::CommandEncoder, pass: Pass) {
        if self.open.is_none() {
            self.open = self.stamp(encoder).map(|i| (pass, i));
            self.count_as(Some(pass));
        }
    }

    fn end_pass(&mut self, encoder: &mut wgpu::CommandEncoder) {
        self.count_as(None);
        if let Some((pass, a)) = self.open.take() {
            if let Some(b) = self.stamp(encoder) {
                self.slots[self.current].intervals.push((pass, a, b));
            }
        }
    }

    /// Ends the open pass, if any, and begins `pass`: the marks between a frame's passes, one timestamp ending the one
    /// and beginning the other.
    fn switch(&mut self, encoder: &mut wgpu::CommandEncoder, pass: Pass) {
        self.count_as(Some(pass));
        match self.open.take() {
            Some((open, a)) => {
                self.open = self.stamp(encoder).map(|b| {
                    self.slots[self.current].intervals.push((open, a, b));
                    (pass, b)
                });
            }
            None => self.begin_pass(encoder, pass),
        }
    }

    /// Copies the frame's timestamps out, before it is submitted, and its counts.
    fn resolve(&mut self, encoder: &mut wgpu::CommandEncoder) {
        if let (true, Some((stats, resolve))) = (self.on, &self.stats) {
            let s = stats.borrow();
            let slot = &mut self.slots[self.current];
            if let (true, Some(read)) = (s.used > 0, &slot.stats_read) {
                let offset = self.current as u64 * gpu::STATS_PER_FRAME as u64 * STATS_BYTES;
                encoder.resolve_query_set(&s.set, s.base..s.base + s.used, resolve, offset);
                encoder.copy_buffer_to_buffer(resolve, offset, read, 0, s.used as u64 * STATS_BYTES);
                slot.counted.clone_from(&s.charged);
            }
        }
        let slot = &self.slots[self.current];
        if !self.on || slot.used == 0 {
            return;
        }
        let base = self.current as u32 * STAMPS;
        let offset = self.current as u64 * RESOLVE_STRIDE;
        encoder.resolve_query_set(&self.set, base..base + slot.used, &self.resolve, offset);
        encoder.copy_buffer_to_buffer(&self.resolve, offset, &slot.read, 0, slot.used as u64 * 8);
    }

    /// Maps them once the frame is submitted.
    fn submitted(&mut self) {
        let slot = &self.slots[self.current];
        if let (true, false, Some(read)) = (self.on, slot.counted.is_empty(), &slot.stats_read) {
            slot.stats_state.store(1, Ordering::SeqCst);
            let state = slot.stats_state.clone();
            read.slice(..).map_async(wgpu::MapMode::Read, move |r| state.store(if r.is_ok() { 2 } else { 3 }, Ordering::SeqCst));
        }
        if !self.on || slot.used == 0 {
            return;
        }
        slot.state.store(1, Ordering::SeqCst);
        let state = slot.state.clone();
        slot.read.slice(..).map_async(wgpu::MapMode::Read, move |r| state.store(if r.is_ok() { 2 } else { 3 }, Ordering::SeqCst));
    }
}

/// How the screen's frames are paced: waiting for the display, or not.
fn present_mode(modes: &[wgpu::PresentMode], vsync: bool) -> wgpu::PresentMode {
    if vsync {
        return wgpu::PresentMode::Fifo;
    }
    [wgpu::PresentMode::Immediate, wgpu::PresentMode::Mailbox].into_iter().find(|m| modes.contains(m)).unwrap_or(wgpu::PresentMode::Fifo)
}

/// The surface's format: 8 bits a channel, not sRGB - as OpenGL's framebuffer is here, its values written as they are.
fn surface_format(formats: &[wgpu::TextureFormat]) -> wgpu::TextureFormat {
    [wgpu::TextureFormat::Bgra8Unorm, wgpu::TextureFormat::Rgba8Unorm]
        .into_iter()
        .find(|f| formats.contains(f))
        .unwrap_or_else(|| formats.first().copied().unwrap_or(wgpu::TextureFormat::Bgra8Unorm).remove_srgb_suffix())
}

/// The scene window's renderer.
pub struct VkGfx {
    // Dropped in this order: what draws, then the surface, then the device.
    pub egui: egui::Egui,
    overlay: egui::Painter,
    scene: scene::Scene,
    particles: particles::Particles,
    blur: blur::Blur,
    wave: Option<wave_gpu::WaveGpu>,
    wave_error: Option<String>,
    /// `particles.elf`'s update task on the GPU (gpuParticles); the CPU still emits and keeps the free list.
    particle_gpu: Option<particles_gpu::ParticlesGpu>,
    present: Program,
    sharpen: Program,
    maru: Program,
    /// Maru-chan's triangles, grown as they need, and the copy of the frame its glass reads.
    maru_vertices: Option<wgpu::Buffer>,
    maru_scene: Option<Tex>,
    /// Maru-chan's supersampled tile, and the pass that brings it down onto the canvas.
    maru_tile: Option<Tex>,
    /// Motion-blurred, the tile each place is drawn into before it is added into the first.
    maru_scratch: Option<Tex>,
    maru_down: Program,
    /// The pass that lays the boat's reflection on the wave, from its tile.
    maru_reflect: Program,
    /// The scene's light map for maru-chan, and the pass that takes it from the frame.
    maru_probe: Program,
    maru_light: Option<Tex>,
    /// The boot logo's program, made the first time it draws, and its textures at the levels last drawn of them, for
    /// the scene they were read from (`bootlogo.rs`).
    logo: Option<Program>,
    logo_textures: Vec<Option<(Tex, usize)>>,
    logo_raf: Option<Arc<crate::raf::Raf>>,
    /// The disco ball's programs, its sprites' buffer and the copy of the frame its mirrors show.
    disco_ball: Program,
    disco_sprites: Program,
    disco_vertices: Option<wgpu::Buffer>,
    disco_scene: Option<Tex>,
    /// The wave lit by the ball, and the pattern the ball projects: its target, its program, its quad's corners and its
    /// instances, the tiles, with the version they hold.
    disco_lit: Program,
    /// The sun's glint on the wave (sunglint.rs): the wave drawn again.
    sun_glint: Program,
    /// Its glare: the source, the cut, the cells, the streaks and the pass that adds them over the frame, and their
    /// buffers, the cells' apart.
    sun_glare: [Program; 7],
    sun_glare_targets: Option<[Tex; 3]>,
    /// The rows, the cells and the coarse level (`sunglint::brightest_sizes`).
    sun_glare_cells: Option<[Tex; 3]>,
    /// The star glints' sprites and their program; the flakes', made when first they glint.
    sun_stars: Program,
    sun_star_vertices: Option<wgpu::Buffer>,
    sun_flakes: Option<Program>,
    disco_gobo: Option<Tex>,
    /// Whether `bake_disco` drew the pattern this frame.
    disco_baked: bool,
    disco_gobo_program: Program,
    disco_corners: wgpu::Buffer,
    disco_instances: Option<wgpu::Buffer>,
    disco_instances_version: u64,
    /// Whether the GPU built the wave last drawn.
    wave_built: bool,
    fxaa: Program,
    /// FXAA's result, which the sharpening or the copy onto the screen then reads.
    smoothed: Option<Tex>,
    /// The canvas's size over the window's: supersampling (`antialias.rs`).
    pub supersample: f32,
    canvas: Option<Tex>,
    timer: Option<Timer>,
    encoder: Option<wgpu::CommandEncoder>,
    surface: wgpu::Surface<'static>,
    config: wgpu::SurfaceConfiguration,
    modes: Vec<wgpu::PresentMode>,
    /// Whether the screen's frames can be copied, for a screenshot with the panel on it.
    copyable: bool,
    /// Whether the surface is scRGB half floats (hdr.rs): HDR asked for, and the display and the driver giving it.
    pub hdr_output: bool,
    /// Under HDR, the layer the panel and the overlays are drawn into, 8 bits as egui draws, and the program that
    /// puts it on the frame through the paper white's scale.
    ui_layer: Option<Tex>,
    ui_composite: Program,
    /// The paper white over 80 nits as the scene last drew (hdr.rs), for the settings window's composite.
    ui_scale: f32,
    /// The format AE's stages take (scene::Scene::new), for another window's scene too.
    ae_format: wgpu::TextureFormat,
    failure: Arc<std::sync::Mutex<Option<String>>>,
    pub gpu: Gpu,
    adapter: wgpu::Adapter,
    instance: wgpu::Instance,
    pub api: String,
    pub renderer: String,
    /// Whether the GPU builds the wave in double precision.
    pub double: bool,
}

/// The GPU's instance, adapter and device, which need no window: made on a thread of their own as the app starts -
/// the driver takes a few tenths of a second to load - while the window and the simulations are made, and handed to
/// `VkGfx::new` for its first window.
pub struct Prepared {
    backend: Backend,
    instance: wgpu::Instance,
    adapter: wgpu::Adapter,
    device: wgpu::Device,
    queue: wgpu::Queue,
}

/// The graphics API under wgpu: Vulkan (on macOS, Metal), or Direct3D 12 on Windows - the same renderer, the same
/// programs, naga translating them for either.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Backend {
    Vulkan,
    D3d12,
}

impl Backend {
    fn backends(self) -> wgpu::Backends {
        match self {
            Backend::Vulkan if cfg!(target_os = "macos") => wgpu::Backends::METAL,
            Backend::Vulkan => wgpu::Backends::VULKAN,
            Backend::D3d12 => wgpu::Backends::DX12,
        }
    }

    fn name(self) -> &'static str {
        match self {
            Backend::Vulkan if cfg!(target_os = "macos") => "Metal",
            Backend::Vulkan => "Vulkan",
            Backend::D3d12 => "Direct3D 12",
        }
    }
}

/// Starts making the GPU's device for the first window, with `backend`.
pub fn prepare(backend: Backend) -> std::thread::JoinHandle<Result<Prepared, String>> {
    std::thread::spawn(move || {
        let instance = instance(backend);
        let adapter = pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions {
            power_preference: wgpu::PowerPreference::HighPerformance,
            force_fallback_adapter: false,
            compatible_surface: None,
            apply_limit_buckets: false,
        }))
        .map_err(|e| e.to_string())?;
        let (device, queue) = device(&adapter)?;
        Ok(Prepared { backend, instance, adapter, device, queue })
    })
}

fn instance(backend: Backend) -> wgpu::Instance {
    wgpu::Instance::new(wgpu::InstanceDescriptor {
        backends: backend.backends(),
        flags: wgpu::InstanceFlags::empty().with_env(),
        ..wgpu::InstanceDescriptor::new_without_display_handle()
    })
}

/// The device, with what it is wanted for that the adapter has.
fn device(adapter: &wgpu::Adapter) -> Result<(wgpu::Device, wgpu::Queue), String> {
    use wgpu::Features as F;
    let wanted = F::TIMESTAMP_QUERY | F::TIMESTAMP_QUERY_INSIDE_ENCODERS | F::SHADER_F64 | F::FLOAT32_FILTERABLE | F::PIPELINE_STATISTICS_QUERY;
    pollster::block_on(adapter.request_device(&wgpu::DeviceDescriptor {
        label: Some("scene"),
        required_features: adapter.features() & wanted,
        required_limits: wgpu::Limits::default().using_resolution(adapter.limits()),
        // Small blocks of memory, at a little cost in allocations: the app means to be a good neighbour.
        memory_hints: wgpu::MemoryHints::Manual { suballocated_device_memory_block_size: (1 << 20)..(4 << 20) },
        trace: wgpu::Trace::Off,
        experimental_features: wgpu::ExperimentalFeatures::disabled(),
    }))
    .map_err(|e| e.to_string())
}

/// The surface's frame, if it gave one - a suboptimal one too, as wgpu's frames were before they said so.
fn frame_of(texture: wgpu::CurrentSurfaceTexture) -> Option<wgpu::SurfaceTexture> {
    match texture {
        wgpu::CurrentSurfaceTexture::Success(frame) | wgpu::CurrentSurfaceTexture::Suboptimal(frame) => Some(frame),
        _ => None,
    }
}

/// The last pass onto the screen, with what it takes.
enum Last {
    Fxaa((f32, f32)),
    Sharpen((f32, f32)),
}

impl VkGfx {
    /// Opens the device for `window`, which must outlive it: the GPU's, through `backend`. Every resource
    /// is made under an error scope, so that a device that cannot run the programs fails here, for the app to draw with
    /// something else.
    /// `prepared`, from `prepare`, is used where it can draw into the window; otherwise the device is made here.
    pub fn new(
        event_loop: &winit::event_loop::ActiveEventLoop,
        window: &Window,
        prepared: Option<Prepared>,
        backend: Backend,
        hdr: bool,
    ) -> Result<Self, String> {
        let (instance, prepared) = match prepared.filter(|p| p.backend == backend) {
            Some(p) => (p.instance, Some((p.adapter, p.device, p.queue))),
            None => (instance(backend), None),
        };
        let target = unsafe { wgpu::SurfaceTargetUnsafe::from_display_and_window(window, window) }.map_err(|e| e.to_string())?;
        let surface = unsafe { instance.create_surface_unsafe(target) }.map_err(|e| e.to_string())?;
        let (adapter, device, queue) = match prepared.filter(|(adapter, ..)| adapter.is_surface_supported(&surface)) {
            Some(made) => made,
            None => {
                let adapter = pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions {
                    power_preference: wgpu::PowerPreference::HighPerformance,
                    force_fallback_adapter: false,
                    compatible_surface: Some(&surface),
                    apply_limit_buckets: false,
                }))
                .map_err(|e| format!("no {} adapter: {e}", backend.name()))?;
                let (device, queue) = device(&adapter)?;
                (adapter, device, queue)
            }
        };
        use wgpu::Features as F;
        let features = device.features();
        // Errors outside a scope - a frame's commands the device refused, the device lost - leave the frames broken:
        // they are kept, and `main.rs` draws with something else.
        let failure = Arc::new(std::sync::Mutex::new(None::<String>));
        let f = failure.clone();
        device.on_uncaptured_error(Arc::new(move |e: wgpu::Error| {
            eprintln!("vulkan: {e}");
            if let Ok(mut f) = f.lock() {
                f.get_or_insert_with(|| e.to_string());
            }
        }));
        let f = failure.clone();
        device.set_device_lost_callback(move |reason, message| {
            if let Ok(mut f) = f.lock() {
                f.get_or_insert_with(|| format!("device lost ({reason:?}): {message}"));
            }
        });
        let info = adapter.get_info();
        let api = format!("{} (wgpu 30), {} {}", backend.name(), info.driver, info.driver_info).trim().to_string();
        let caps = surface.get_capabilities(&adapter);
        if std::env::var_os("NAGARE_DEBUG_CAPS").is_some() {
            for f in &caps.format_capabilities {
                eprintln!("surface format {:?}: {:?}", f.format, f.color_spaces);
            }
        }
        // HDR: the scRGB surface, half floats in linear light, where the driver offers it: Direct3D 12's on any display
        // Windows runs in HDR, a Vulkan driver's perhaps only on the displays it drives (NVIDIA's lists none for a
        // display another driver presents).
        let hdr_output = hdr
            && caps.format_capabilities.iter().any(|f| f.format == wgpu::TextureFormat::Rgba16Float && f.color_spaces.contains(wgpu::SurfaceColorSpaces::EXTENDED_SRGB_LINEAR));
        let format = if hdr_output { wgpu::TextureFormat::Rgba16Float } else { surface_format(&caps.formats) };
        // What egui draws into: the frame, or under HDR an 8-bit layer composited onto it after.
        let ui_format = if hdr_output { wgpu::TextureFormat::Rgba8Unorm } else { format };
        let api = if hdr_output { format!("{api} · HDR scRGB") } else { api };
        let size = window.inner_size();
        let copyable = caps.usages.contains(wgpu::TextureUsages::COPY_SRC);
        let usage = if copyable { wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC } else { wgpu::TextureUsages::RENDER_ATTACHMENT };
        let config = wgpu::SurfaceConfiguration {
            usage,
            format,
            width: size.width.max(1),
            height: size.height.max(1),
            present_mode: wgpu::PresentMode::Fifo,
            desired_maximum_frame_latency: 2,
            alpha_mode: wgpu::CompositeAlphaMode::Auto,
            view_formats: vec![],
            color_space: if hdr_output { wgpu::SurfaceColorSpace::ExtendedSrgbLinear } else { wgpu::SurfaceColorSpace::Auto },
        };
        let double = features.contains(F::SHADER_F64);
        let ae_format = if features.contains(F::FLOAT32_FILTERABLE) { wgpu::TextureFormat::Rgba32Float } else { wgpu::TextureFormat::Rgba16Float };
        let timed = features.contains(F::TIMESTAMP_QUERY | F::TIMESTAMP_QUERY_INSIDE_ENCODERS);
        let gpu = Gpu::new(device, queue);
        let scope = |gpu: &Gpu| {
            let memory = gpu.device.push_error_scope(wgpu::ErrorFilter::OutOfMemory);
            (memory, gpu.device.push_error_scope(wgpu::ErrorFilter::Validation))
        };
        let unscope = |(memory, validation): (wgpu::ErrorScopeGuard, wgpu::ErrorScopeGuard)| -> Option<String> {
            let validation = pollster::block_on(validation.pop());
            let memory = pollster::block_on(memory.pop());
            validation.or(memory).map(|e| e.to_string())
        };
        let scoped = scope(&gpu);
        surface.configure(&gpu.device, &config);
        let made = (
            egui::Egui::new(event_loop, &gpu, ui_format, window.scale_factor() as f32),
            egui::Painter::new(&gpu, ui_format),
            scene::Scene::new(&gpu, ae_format),
            particles::Particles::new(&gpu, crate::sim::POOL),
            blur::Blur::new(&gpu),
            gpu.program(programs::present(), Vertex::Quad),
            gpu.program(programs::sharpen(), Vertex::Quad),
            gpu.program(programs::maru(), Vertex::Maru),
            gpu.program(programs::fxaa(), Vertex::Quad),
            (gpu.program(programs::maru_down(), Vertex::Quad), gpu.program(programs::maru_reflect(), Vertex::Wave)),
            gpu.program(programs::maru_probe(), Vertex::Quad),
            (gpu.program(programs::disco_ball(), Vertex::Quad), gpu.program(programs::disco_sprites(), Vertex::Maru), gpu.program(programs::disco_lit(), Vertex::Wave), gpu.program(programs::disco_gobo(), Vertex::Particles), (gpu.program(programs::sun_glint(), Vertex::Wave), [gpu.program(programs::sun_glare_source(), Vertex::Wave), gpu.program(programs::sun_glare_cut(), Vertex::Quad), gpu.program(programs::sun_glare_rows(), Vertex::Quad), gpu.program(programs::sun_glare_cells(), Vertex::Quad), gpu.program(programs::sun_glare_coarse(), Vertex::Quad), gpu.program(programs::sun_glare_streak(), Vertex::Quad), gpu.program(programs::sun_glare_add(), Vertex::Quad)], gpu.program(programs::sun_stars(), Vertex::Maru))),
            timed.then(|| Timer::new(&gpu)),
        );
        if let Some(e) = unscope(scoped) {
            return Err(e);
        }
        let (egui, overlay, scene, particles, blur, present, sharpen, maru, fxaa, (maru_down, maru_reflect), maru_probe, (disco_ball, disco_sprites, disco_lit, disco_gobo_program, (sun_glint, sun_glare, gpu_sun_stars)), timer) = made;
        let disco_corners = gpu.buffer("disco corners", gpu::as_bytes(&crate::disco::STRIP), wgpu::BufferUsages::VERTEX);
        // spline.elf on the GPU, apart: where it cannot run, the CPU builds the wave, as under OpenGL.
        let scoped = scope(&gpu);
        let wave = wave_gpu::WaveGpu::new(&gpu, double);
        let wave_error = unscope(scoped);
        let wave = if wave_error.is_none() { Some(wave) } else { None };
        // The particle update task on the GPU: its shader compiles in single precision too, so it is made regardless of
        // f64 support (unlike the wave). The pool starts at the XMB's size; run_frame resizes it to particleLimit.
        let particle_gpu = Some(particles_gpu::ParticlesGpu::new(&gpu, double, crate::sim::POOL));
        let ui_composite = gpu.program(programs::ui_composite(), Vertex::Quad);
        Ok(VkGfx {
            egui,
            overlay,
            scene,
            particles,
            blur,
            wave,
            wave_error,
            particle_gpu,
            present,
            sharpen,
            maru,
            maru_vertices: None,
            maru_scene: None,
            maru_tile: None,
            maru_scratch: None,
            maru_down,
            maru_reflect,
            maru_probe,
            maru_light: None,
            logo: None,
            logo_textures: Vec::new(),
            logo_raf: None,
            disco_ball,
            disco_sprites,
            disco_vertices: None,
            disco_scene: None,
            disco_lit,
            sun_glint,
            sun_glare,
            sun_glare_targets: None,
            sun_glare_cells: None,
            sun_stars: gpu_sun_stars,
            sun_star_vertices: None,
            sun_flakes: None,
            disco_gobo: None,
            disco_baked: false,
            disco_gobo_program,
            disco_corners,
            disco_instances: None,
            disco_instances_version: 0,
            wave_built: false,
            fxaa,
            smoothed: None,
            supersample: 1.0,
            canvas: None,
            timer,
            encoder: None,
            surface,
            config,
            modes: caps.present_modes,
            copyable,
            hdr_output,
            ui_layer: None,
            ui_composite,
            ui_scale: 1.0,
            ae_format,
            failure,
            gpu,
            adapter,
            instance,
            api,
            renderer: info.name,
            double,
        })
    }

    /// Why the frames cannot be trusted any more, if they cannot: an error the device reported outside a scope, or the
    /// device lost.
    pub fn failure(&self) -> Option<String> {
        self.failure.lock().ok().and_then(|f| f.clone())
    }

    /// Reports the device as failed, as if it were lost.
    pub fn fail(&self, why: &str) {
        if let Ok(mut f) = self.failure.lock() {
            f.get_or_insert_with(|| why.to_string());
        }
    }

    /// Leaves spline.elf to the CPU, as if the GPU could not run it.
    pub fn fail_wave(&mut self, why: &str) {
        self.wave = None;
        self.wave_error = Some(why.to_string());
    }

    /// Whether spline.elf can run on this GPU, or why not.
    pub fn wave_error(&self) -> Option<&str> {
        self.wave_error.as_deref()
    }

    /// The GPU-built wave mesh read back (`VERTICES * RECORD` floats), if the GPU actually built it this frame - for the
    /// raw CPU-vs-GPU comparison (`--dump-wave`). None when the CPU built the wave (gpuWave off or fallen back).
    pub fn wave_mesh_gpu(&self) -> Option<Vec<f32>> {
        if self.wave_built {
            self.wave.as_ref().map(|w| w.read_mesh(&self.gpu))
        } else {
            None
        }
    }

    /// A `GpuTask` over the particle backend for this frame, or None if the GPU particle task isn't available (so the
    /// CPU runs it). The simulation drives it through the `GpuTask` seam, staying renderer-independent.
    pub fn particle_task(&mut self) -> Option<particles_gpu::ParticleTask<'_>> {
        let gpu = &self.gpu;
        let backend = self.particle_gpu.as_mut()?;
        Some(particles_gpu::ParticleTask { gpu, backend })
    }

    /// Whether the GPU holds a particle pool uploaded whole and run since - one worth reading back before this
    /// backend goes.
    pub fn particles_resident(&self) -> bool {
        self.particle_gpu.as_ref().is_some_and(|p| p.resident())
    }

    pub fn resize(&mut self, width: u32, height: u32) {
        if width == 0 || height == 0 || (width, height) == (self.config.width, self.config.height) {
            return;
        }
        self.config.width = width;
        self.config.height = height;
        self.surface.configure(&self.gpu.device, &self.config);
    }

    /// The frames the display may queue ahead of the one it shows: 2, triple buffering, or 1.
    pub fn set_frame_latency(&mut self, frames: u32) {
        if frames != self.config.desired_maximum_frame_latency {
            self.config.desired_maximum_frame_latency = frames;
            self.surface.configure(&self.gpu.device, &self.config);
        }
    }

    /// Waits for the display, or not.
    pub fn set_vsync(&mut self, vsync: bool) {
        let mode = present_mode(&self.modes, vsync);
        if mode != self.config.present_mode {
            self.config.present_mode = mode;
            self.surface.configure(&self.gpu.device, &self.config);
        }
    }

    /// Starts a frame of `width` x `height`: hands `perf` what the GPU timed a few frames back.
    /// Begins a frame for a window `width` x `height`, the scene drawn into a canvas of `scene`'s size (the window's,
    /// or a pretended display's: fourth_wall.rs) times the supersampling, in half floats under HDR (hdr.rs).
    pub fn begin_frame(&mut self, perf: &mut Perf, width: u32, height: u32, scene: (u32, u32), float: bool) {
        let _ = self.gpu.device.poll(wgpu::PollType::Poll);
        let timing = perf.timing();
        if let Some(t) = &mut self.timer {
            if let (Some(times), work) = t.begin(timing) {
                perf.deliver_gpu(times, work);
            }
        }
        self.resize(width, height);
        // Supersampled, the scene is drawn into a canvas larger than the window, which the screen gets filtered down.
        let (width, height) = ((scene.0 as f32 * self.supersample).round() as u32, (scene.1 as f32 * self.supersample).round() as u32);
        let format = if float { wgpu::TextureFormat::Rgba16Float } else { wgpu::TextureFormat::Rgba8Unorm };
        if self.canvas.as_ref().is_none_or(|c| (c.width, c.height, c.format) != (width, height, format)) {
            if let Some(c) = self.canvas.take() {
                self.gpu.release(c);
            }
            self.canvas = Some(self.gpu.target(width, height, float, Sampling::LINEAR));
        }
        self.encoder = Some(self.gpu.device.create_command_encoder(&wgpu::CommandEncoderDescriptor { label: Some("frame") }));
    }

    pub fn gpu_begin(&mut self, pass: Pass) {
        if let (Some(t), Some(e)) = (&mut self.timer, &mut self.encoder) {
            t.begin_pass(e, pass);
        }
    }

    pub fn gpu_end(&mut self) {
        if let (Some(t), Some(e)) = (&mut self.timer, &mut self.encoder) {
            t.end_pass(e);
        }
    }

    /// Draws the backdrop, the wave - built on the GPU with `gpu_wave`, from `sim`'s frame - and the passes after it.
    #[allow(clippy::too_many_arguments)]
    pub fn draw_scene(
        &mut self,
        sim: &Sim,
        gpu_wave: bool,
        settings: &crate::settings::WaveSettings,
        dt_sec: f64,
        moment: &crate::backdrop::Moment,
        gamma: f64,
        native: &crate::settings::NativeSettings,
        hdr: Option<&crate::hdr::Hdr>,
        light: &crate::wavelight::WaveLight,
        under: &crate::sunglint::Under,
    ) {
        // What the sun's own light needs before the frame's commands are recorded: the glare's buffers, sized for
        // the canvas and freed while it is off; the stars' vertices; the flakes' program.
        let Some((cw, ch)) = self.canvas.as_ref().map(|c| (c.width, c.height)) else { return };
        match under.glare.map(|g| g.size(cw as i32, ch as i32)) {
            Some((w, h)) => {
                if self.sun_glare_targets.as_ref().is_some_and(|t| (t[0].width, t[0].height) != (w as u32, h as u32)) {
                    self.release_sun_glare();
                }
                if self.sun_glare_targets.is_none() {
                    self.sun_glare_targets = Some(std::array::from_fn(|_| self.gpu.target(w as u32, h as u32, true, Sampling::LINEAR)));
                    self.sun_glare_cells = Some(crate::sunglint::brightest_sizes(w, h).map(|(x, y)| self.gpu.target(x as u32, y as u32, true, Sampling::NEAREST)));
                }
            }
            None => self.release_sun_glare(),
        }
        if !under.stars.is_empty() {
            let bytes = std::mem::size_of_val(under.stars) as u64;
            if self.sun_star_vertices.as_ref().is_none_or(|b| b.size() < bytes) {
                self.sun_star_vertices = Some(self.gpu.device.create_buffer(&wgpu::BufferDescriptor {
                    label: Some("sun stars"),
                    size: bytes.next_power_of_two(),
                    usage: wgpu::BufferUsages::VERTEX | wgpu::BufferUsages::COPY_DST,
                    mapped_at_creation: false,
                }));
            }
            self.gpu.queue.write_buffer(self.sun_star_vertices.as_ref().unwrap(), 0, gpu::as_bytes(under.stars));
        }
        if under.flakes.iter().any(Option::is_some) && self.sun_flakes.is_none() {
            self.sun_flakes = Some(self.gpu.program(programs::sun_flakes(), Vertex::Wave));
        }
        let (sun_glint, sun_flakes, sun_stars, sun_glare) = (&self.sun_glint, self.sun_flakes.as_ref(), &self.sun_stars, &self.sun_glare);
        let (glare_targets, glare_cells, star_vertices) = (self.sun_glare_targets.as_ref(), self.sun_glare_cells.as_ref(), self.sun_star_vertices.as_ref());
        let mut draw_under = |gpu: &Gpu, encoder: &mut wgpu::CommandEncoder, screen: &Tex, boost: &Tex, expose: &crate::postprocess::Expose, mesh: scene::MeshRef| {
            use crate::disco::{EYE_Z, TAN_HALF_FOV};
            let aspect = screen.width as f64 / screen.height.max(1) as f64;
            let view = crate::fourth_wall::view(native, aspect);
            let dolly = crate::wave::subframes().last().map_or(0.0, |s| s.0);
            let clip = crate::wave::dolly_clip(dolly);
            let geometry = || gpu::Geometry::Indexed { vertices: mesh.0, indices: mesh.1, count: mesh.2 };
            let exposure = [("uBoost", boost)];
            let lit = |p: &mut gpu::Params| {
                for (name, v) in expose.uniforms().into_iter().chain(under.clouds.uniforms()) {
                    p.f(name, &v);
                }
            };
            // The share of the sheen over the wave, and the flakes: the mesh again, each.
            if let Some(glint) = &under.over {
                let mut p = sun_glint.params();
                for (name, v) in glint.uniforms(clip) {
                    p.f(name, &v);
                }
                lit(&mut p);
                scene::set_fourth_wall(&mut p, view.as_ref(), aspect, dolly);
                gpu.draw(encoder, sun_glint, &p, &Draw { blend: gpu::Blend::Add, geometry: geometry(), ..Draw::quad(screen.target(), &exposure) });
            }
            // Each layer of the flakes, the mesh again.
            for (flakes, program) in under.flakes.iter().flatten().filter_map(|f| sun_flakes.map(|p| (f, p))) {
                let mut p = program.params();
                for (name, v) in flakes.uniforms(screen.height as f32) {
                    p.f(name, &v);
                }
                p.f("uSun", &under.sun);
                p.f("uClip", &[1.0 / TAN_HALF_FOV, EYE_Z, aspect as f32, crate::sunglint::Z_OVER_W]);
                p.f("uDolly", &clip);
                lit(&mut p);
                scene::set_fourth_wall(&mut p, view.as_ref(), aspect, dolly);
                gpu.draw(encoder, program, &p, &Draw { blend: gpu::Blend::Add, geometry: geometry(), ..Draw::quad(screen.target(), &exposure) });
            }
            // The stars' sprites.
            if let (false, Some(vertices)) = (under.stars.is_empty(), star_vertices) {
                let mut p = sun_stars.params();
                lit(&mut p);
                let count = (under.stars.len() / crate::maru::FLOATS) as u32;
                gpu.draw(encoder, sun_stars, &p, &Draw { blend: gpu::Blend::Add, geometry: gpu::Geometry::List { vertices, first: 0, count }, ..Draw::quad(screen.target(), &exposure) });
            }
            // The glare: its source from the wave's mesh, the cut, the streaks, then the result added.
            if let (Some(glare), Some(targets), Some(cells)) = (&under.glare, glare_targets, glare_cells) {
                let [source, cut, rows, cell, coarse, streak, add] = sun_glare;
                let (w, h) = (targets[0].width, targets[0].height);
                let texel = [1.0 / w as f32, 1.0 / h as f32];
                let mut p = source.params();
                for (name, v) in glare.source_uniforms(clip) {
                    p.f(name, &v);
                }
                for (name, v) in under.clouds.uniforms() {
                    p.f(name, &v);
                }
                scene::set_fourth_wall(&mut p, view.as_ref(), aspect, dolly);
                gpu.draw(encoder, source, &p, &Draw { clear: Some([0.0; 4]), blend: gpu::Blend::Add, geometry: geometry(), ..Draw::quad(targets[0].target(), &[]) });
                let mut p = cut.params();
                p.f("uTexel", &glare.cut_texel(texel));
                p.f("uCut", &glare.cut);
                let from = [("uSrc", &targets[0])];
                gpu.draw(encoder, cut, &p, &Draw::quad(targets[1].target(), &from));
                // The cells' brightest: the rows, the cells, the coarse level.
                let (cw, ch) = (cells[1].width, cells[1].height);
                for (i, (program, from)) in [(rows, &targets[1]), (cell, &cells[0]), (coarse, &cells[1])].into_iter().enumerate() {
                    let mut p = program.params();
                    if i < 2 {
                        p.f("uSize", &[w as f32, h as f32]);
                    } else {
                        p.f("uCount", &[cw as f32, ch as f32]);
                    }
                    gpu.draw(encoder, program, &p, &Draw::quad(cells[i].target(), &[("uSrc", from)]));
                }
                let mut p = streak.params();
                p.f("uTexel", &texel);
                for (name, v) in glare.streak_uniforms(w as i32, h as i32) {
                    p.f(name, &v);
                }
                let from = [("uSrc", &targets[1]), ("uCells", &cells[1]), ("uCoarse", &cells[2])];
                gpu.draw(encoder, streak, &p, &Draw::quad(targets[2].target(), &from));
                let mut p = add.params();
                for (name, v) in expose.uniforms() {
                    p.f(name, &v);
                }
                let from = [("uSrc", &targets[2]), ("uBoost", boost)];
                gpu.draw(encoder, add, &p, &Draw { blend: gpu::Blend::Add, ..Draw::quad(screen.target(), &from) });
            }
        };
        let (Some(encoder), Some(canvas)) = (self.encoder.as_mut(), self.canvas.as_ref()) else { return };
        let gobo = self.disco_gobo.as_ref().filter(|_| self.disco_baked && light.spots.is_some());
        let timer = &mut self.timer;
        let mut mark = |e: &mut wgpu::CommandEncoder, pass: Pass| {
            if let Some(t) = timer.as_mut() {
                t.switch(e, pass);
            }
        };
        self.wave_built = gpu_wave && self.wave.is_some();
        let built = match (&mut self.wave, gpu_wave) {
            (Some(w), true) => {
                mark(encoder, Pass::Spline);
                w.build(&self.gpu, encoder, &sim.wave);
                Some(&*w)
            }
            _ => None,
        };
        let hook = under.any().then_some(&mut draw_under as scene::Under);
        self.scene.draw(&self.gpu, encoder, canvas, &sim.wave, built, sim.fade.value, settings, dt_sec, moment, gamma, native, hdr, light, gobo, hook, &mut mark);
        if let Some(t) = timer.as_mut() {
            t.end_pass(encoder);
        }
    }

    pub fn draw_particles(&mut self, system: &crate::particles_sim::System, palette: &[u32], gamma: f64, gpu_particles: bool, native: &crate::settings::NativeSettings) {
        let (Some(encoder), Some(canvas)) = (self.encoder.as_mut(), self.canvas.as_ref()) else { return };
        // When the GPU ran the sim this frame, draw straight from its buffers (indirect count), no vertex upload.
        let gpu_source = if gpu_particles { self.particle_gpu.as_ref().map(|p| (&p.verts, &p.args)) } else { None };
        let view = crate::fourth_wall::view(native, canvas.width as f64 / canvas.height.max(1) as f64);
        self.particles.draw(&self.gpu, encoder, canvas, system, palette, gamma, gpu_source, view.as_ref());
    }

    /// The canvas's size, as the frame made it.
    pub fn canvas_size(&self) -> Option<(u32, u32)> {
        self.canvas.as_ref().map(|c| (c.width, c.height))
    }

    /// The boot logo's `frame` of `raf` over the canvas (`bootlogo.rs`): each actor's plane, its texture at the level
    /// the frame asks for, white blended by `sce01`'s alpha.
    pub fn draw_boot_logo(&mut self, raf: &Arc<crate::raf::Raf>, frame: &crate::raf::Frame) {
        if self.logo_raf.as_ref().is_none_or(|r| !Arc::ptr_eq(r, raf)) {
            self.release_boot_logo();
            self.logo_textures = (0..raf.textures.len()).map(|_| None).collect();
            self.logo_raf = Some(raf.clone());
        }
        if self.logo.is_none() {
            self.logo = Some(self.gpu.program(programs::boot_logo(), Vertex::Quad));
        }
        let repeat = Sampling { linear: true, repeat_u: true, repeat_v: true };
        for d in &frame.draws {
            let held = &mut self.logo_textures[d.texture];
            if held.as_ref().is_none_or(|(_, level)| *level != d.level) {
                if let Some((t, _)) = held.take() {
                    self.gpu.release(t);
                }
                let level = &raf.textures[d.texture].levels[d.level];
                let format = if level.channels == 4 { wgpu::TextureFormat::Rgba8Unorm } else { wgpu::TextureFormat::R8Unorm };
                *held = Some((self.gpu.texture(level.width as u32, level.height as u32, format, repeat, Some(&level.texels)), d.level));
            }
        }
        let (Some(encoder), Some(canvas), Some(program)) = (self.encoder.as_mut(), self.canvas.as_ref(), self.logo.as_ref()) else { return };
        for d in &frame.draws {
            let Some((tex, _)) = &self.logo_textures[d.texture] else { continue };
            let mut p = program.params();
            for (name, v) in crate::bootlogo::uniforms(frame, d) {
                p.f(name, if name == "uAlpha" || name == "uRgba" { &v[..1] } else { &v });
            }
            let textures = [("uColorMap", tex)];
            let draw = Draw { blend: gpu::Blend::Alpha, ..Draw::quad(canvas.target(), &textures) };
            self.gpu.draw(encoder, program, &p, &draw);
        }
    }

    /// Frees the boot logo's textures, while nothing plays.
    pub fn release_boot_logo(&mut self) {
        for (t, _) in self.logo_textures.drain(..).flatten() {
            self.gpu.release(t);
        }
        self.logo_raf = None;
    }

    /// The 4th Wall tab's wireframe over the canvas (`scene::Scene::draw_wireframe`).
    pub fn draw_wireframe(&mut self, native: &crate::settings::NativeSettings) {
        let (Some(encoder), Some(canvas)) = (self.encoder.as_mut(), self.canvas.as_ref()) else { return };
        let built = self.wave.as_ref().filter(|_| self.wave_built).map(|g| &g.mesh);
        self.scene.draw_wireframe(&self.gpu, encoder, canvas, built, native);
    }

    /// Draws maru-chan's triangles (`maru.rs`) over the canvas, at the scene's `fade`.
    /// `factor`, above 1, draws the boat into a tile that many times the canvas's pixels (`maru.rs`).
    pub fn draw_maru(&mut self, maru: &crate::maru::Maru, factor: i32, fade: f32, native: &crate::settings::NativeSettings) {
        let vertices = &maru.out[..];
        if vertices.is_empty() {
            return;
        }
        let bytes = std::mem::size_of_val(vertices) as u64;
        if self.maru_vertices.as_ref().is_none_or(|b| b.size() < bytes) {
            self.maru_vertices = Some(self.gpu.device.create_buffer(&wgpu::BufferDescriptor {
                label: Some("maru"),
                size: bytes.next_power_of_two(),
                usage: wgpu::BufferUsages::VERTEX | wgpu::BufferUsages::COPY_DST,
                mapped_at_creation: false,
            }));
        }
        let Some((w, h, float)) = self.canvas.as_ref().map(|c| (c.width, c.height, c.format == wgpu::TextureFormat::Rgba16Float)) else { return };
        let format = if float { wgpu::TextureFormat::Rgba16Float } else { wgpu::TextureFormat::Rgba8Unorm };
        let blurred = maru.shifts.len() > 1;
        let factor = factor.max(1);
        let tile = maru.bounds.filter(|_| factor > 1 || blurred || maru.reflect.is_some()).and_then(|b| crate::maru::tile(b, w as i32, h as i32));
        if let Some((px, _)) = tile {
            let (need_w, need_h) = ((px[2] * factor).min(4096) as u32, (px[3] * factor).min(4096) as u32);
            if self.maru_tile.as_ref().is_none_or(|t| t.width < need_w || t.height < need_h || t.format != format) {
                if let Some(t) = self.maru_tile.take() {
                    self.gpu.release(t);
                }
                let (w, h) = crate::maru::tile_size(need_w as i32, need_h as i32);
                self.maru_tile = Some(self.gpu.target(w as u32, h as u32, float, Sampling::LINEAR));
                if let Some(t) = self.maru_scratch.take() {
                    self.gpu.release(t);
                }
            }
            if blurred && self.maru_scratch.is_none() {
                let (w, h) = self.maru_tile.as_ref().map(|t| (t.width, t.height)).unwrap();
                self.maru_scratch = Some(self.gpu.target(w, h, float, Sampling::LINEAR));
            }
        }
        if self.maru_scene.as_ref().is_none_or(|t| (t.width, t.height, t.format) != (w, h, format)) {
            if let Some(t) = self.maru_scene.take() {
                self.gpu.release(t);
            }
            self.maru_scene = Some(self.gpu.target(w, h, float, Sampling::LINEAR));
        }
        if self.maru_light.is_none() {
            let (pw, ph) = crate::maru::PROBE;
            // Half floats, as OpenGL's (`maru.rs`).
            self.maru_light = Some(self.gpu.target(pw as u32, ph as u32, true, Sampling::LINEAR));
        }
        let (Some(encoder), Some(canvas), Some(buffer), Some(scene), Some(light)) =
            (self.encoder.as_mut(), self.canvas.as_ref(), self.maru_vertices.as_ref(), self.maru_scene.as_ref(), self.maru_light.as_ref())
        else {
            return;
        };
        self.gpu.queue.write_buffer(buffer, 0, gpu::as_bytes(vertices));
        // The copy of the frame, for the glass, and the scene's light from it, eased into the map - only while
        // something in the list reads them.
        if maru.reads_frame {
            encoder.copy_texture_to_texture(
                canvas.texture.as_image_copy(),
                scene.texture.as_image_copy(),
                wgpu::Extent3d { width: w, height: h, depth_or_array_layers: 1 },
            );
            let mut p = self.maru_probe.params();
            p.f("uKeep", &[maru.light[0]]);
            p.f("uFade", &[fade]);
            let source = [("uSrc", scene)];
            self.gpu.draw(encoder, &self.maru_probe, &p, &Draw { blend: gpu::Blend::Alpha, ..Draw::quad(light.target(), &source) });
        }
        let around = maru.around();
        let (refract, fog, aberration) = crate::maru::glass(w as i32, h as i32);
        let corners = (vertices.len() / crate::maru::FLOATS) as u32;
        let params = |remap: Option<[f32; 4]>, shift: [f32; 2], weight: f32| {
            let mut p = self.maru.params();
            p.f("uShift", &shift);
            p.f("uWeight", &[weight]);
            p.f("uFade", &[fade]);
            p.f("uRefract", &[refract]);
            p.f("uFog", &fog);
            p.f("uAberration", &[aberration]);
            p.f("uRect", &remap.unwrap_or([0.0, 0.0, 1.0, 1.0]));
            p.f("uRemap", &[if remap.is_some() { 1.0 } else { 0.0 }]);
            p.f("uLit", &[maru.light[1]]);
            p.f("uTint", &[maru.light[2]]);
            p.f("uAround", &around);
            p
        };
        let textures = [("uScene", scene), ("uLight", light)];
        let mut first = 0;
        if let (Some((px, rect)), Some(t)) = (tile, self.maru_tile.as_ref()) {
            // The boat into its tile, cleared, then the tile down onto the canvas over its box; the smoke after.
            let (tw, th) = ((px[2] * factor).min(4096) as f32, (px[3] * factor).min(4096) as f32);
            match (blurred, self.maru_scratch.as_ref()) {
                // Each place drawn whole into the scratch tile - its parts covering one another - then added into
                // the tile at its share.
                (true, Some(scratch)) => {
                    let share = 1.0 / maru.shifts.len() as f32;
                    for (k, shift) in maru.shifts.iter().enumerate() {
                        let boat = Draw {
                            clear: Some([0.0; 4]),
                            viewport: Some([0.0, 0.0, tw, th]),
                            blend: gpu::Blend::Premultiplied,
                            geometry: gpu::Geometry::List { vertices: buffer, first: 0, count: maru.boat as u32 },
                            ..Draw::quad(scratch.target(), &textures)
                        };
                        self.gpu.draw(encoder, &self.maru, &params(Some(rect), *shift, 1.0), &boat);
                        let mut p = self.maru_down.params();
                        p.f("uTexel", &[1.0 / scratch.width as f32, 1.0 / scratch.height as f32]);
                        p.f("uScale", &[1.0, 1.0]);
                        p.f("uFactor", &[1.0]);
                        p.f("uGain", &[share]);
                        let source = [("uSrc", scratch)];
                        let add = Draw {
                            clear: (k == 0).then_some([0.0; 4]),
                            blend: gpu::Blend::Add,
                            ..Draw::quad(t.target(), &source)
                        };
                        self.gpu.draw(encoder, &self.maru_down, &p, &add);
                    }
                }
                _ => {
                    let boat = Draw {
                        clear: Some([0.0; 4]),
                        viewport: Some([0.0, 0.0, tw, th]),
                        blend: gpu::Blend::Premultiplied,
                        geometry: gpu::Geometry::List { vertices: buffer, first: 0, count: maru.boat as u32 },
                        ..Draw::quad(t.target(), &textures)
                    };
                    self.gpu.draw(encoder, &self.maru, &params(Some(rect), [0.0, 0.0], 1.0), &boat);
                }
            }
            // Its reflection, laid on the wave's mesh, from the tile; the boat goes over it.
            if let Some(uniforms) = maru.reflection(rect) {
                let aspect = w as f64 / h.max(1) as f64;
                let dolly = crate::wave::subframes().last().map_or(0.0, |s| s.0);
                let view = crate::fourth_wall::view(native, aspect);
                let mut p = self.maru_reflect.params();
                p.f("uScale", &[tw / t.width as f32, th / t.height as f32]);
                for (name, v) in uniforms {
                    p.f(name, &v);
                }
                p.f("uClip", &[crate::maru::p11_of_camera(), crate::wave::CAMERA.eye[2] as f32, aspect as f32, 0.0]);
                p.f("uDolly", &crate::wave::dolly_clip(dolly));
                scene::set_fourth_wall(&mut p, view.as_ref(), aspect, dolly);
                let built = self.wave.as_ref().filter(|_| self.wave_built).map(|g| &g.mesh);
                let source = [("uSrc", t)];
                let draw = Draw {
                    blend: gpu::Blend::Premultiplied,
                    geometry: self.scene.wave_geometry(built),
                    ..Draw::quad(canvas.target(), &source)
                };
                self.gpu.draw(encoder, &self.maru_reflect, &p, &draw);
            }
            let mut p = self.maru_down.params();
            p.f("uTexel", &[1.0 / t.width as f32, 1.0 / t.height as f32]);
            p.f("uScale", &[tw / t.width as f32, th / t.height as f32]);
            p.f("uFactor", &[factor as f32]);
            p.f("uGain", &[1.0]);
            let source = [("uSrc", t)];
            let down = Draw {
                viewport: Some(px.map(|v| v as f32)),
                blend: gpu::Blend::Premultiplied,
                ..Draw::quad(canvas.target(), &source)
            };
            self.gpu.draw(encoder, &self.maru_down, &p, &down);
            first = maru.boat as u32;
        }
        if corners > first {
            let draw = Draw {
                blend: gpu::Blend::Premultiplied,
                geometry: gpu::Geometry::List { vertices: buffer, first, count: corners - first },
                ..Draw::quad(canvas.target(), &textures)
            };
            self.gpu.draw(encoder, &self.maru, &params(None, [0.0, 0.0], 1.0), &draw);
        }
    }

    /// Frees the glare's buffers while it is off.
    pub fn release_sun_glare(&mut self) {
        if let Some(targets) = self.sun_glare_targets.take() {
            for t in targets {
                self.gpu.release(t);
            }
        }
        if let Some(targets) = self.sun_glare_cells.take() {
            for t in targets {
                self.gpu.release(t);
            }
        }
    }

    /// Bakes the pattern the disco ball projects (disco.rs), a light at a time over every tile: before the wave is
    /// drawn, which the pattern may light through its own shading (wavelight.rs), as the lit wave's pass does after.
    pub fn bake_disco(&mut self, disco: &crate::disco::Disco) {
        self.disco_baked = false;
        if disco.ball.is_none() || disco.projector.is_none() || disco.gobo_lights.is_empty() || disco.instances.is_empty() {
            return;
        }
        let bytes = std::mem::size_of_val(&disco.instances[..]) as u64;
        if self.disco_instances.as_ref().is_none_or(|b| b.size() < bytes) {
            self.disco_instances = Some(self.gpu.device.create_buffer(&wgpu::BufferDescriptor {
                label: Some("disco instances"),
                size: bytes.next_power_of_two(),
                usage: wgpu::BufferUsages::VERTEX | wgpu::BufferUsages::COPY_DST,
                mapped_at_creation: false,
            }));
            self.disco_instances_version = 0;
        }
        let instances = self.disco_instances.as_ref().unwrap();
        if self.disco_instances_version != disco.instances_version {
            self.disco_instances_version = disco.instances_version;
            self.gpu.queue.write_buffer(instances, 0, gpu::as_bytes(&disco.instances));
        }
        let Some(encoder) = self.encoder.as_mut() else { return };
        let size = crate::disco::GOBO as u32;
        let gobo = &*self.disco_gobo.get_or_insert_with(|| self.gpu.target(size, size, true, Sampling::LINEAR));
        for k in 0..disco.gobo_lights.len() {
            let mut bake = self.disco_gobo_program.params();
            for (name, v) in disco.gobo_uniforms(k) {
                bake.f(name, &v);
            }
            let draw = Draw {
                clear: (k == 0).then_some([0.0; 4]),
                blend: gpu::Blend::Add,
                geometry: gpu::Geometry::Instanced { vertices: [&self.disco_corners, instances], instances: disco.instances.len() as u32 },
                ..Draw::quad(gobo.target(), &[])
            };
            self.gpu.draw(encoder, &self.disco_gobo_program, &bake, &draw);
        }
        self.disco_baked = true;
    }

    /// Draws the disco ball (`disco.rs`) and its light over the canvas, at the scene's `fade`: the beams and the spots,
    /// the ball over them, then its glints and glow.
    pub fn draw_disco(&mut self, disco: &crate::disco::Disco, fade: f32, native: &crate::settings::NativeSettings) {
        let Some(ball) = disco.ball else { return };
        let Some((w, h, float)) = self.canvas.as_ref().map(|c| (c.width, c.height, c.format == wgpu::TextureFormat::Rgba16Float)) else { return };
        let format = if float { wgpu::TextureFormat::Rgba16Float } else { wgpu::TextureFormat::Rgba8Unorm };
        let view = crate::fourth_wall::view(native, w as f64 / h.max(1) as f64);
        let vertices = &disco.out[..];
        let bytes = std::mem::size_of_val(vertices).max(64) as u64;
        if self.disco_vertices.as_ref().is_none_or(|b| b.size() < bytes) {
            self.disco_vertices = Some(self.gpu.device.create_buffer(&wgpu::BufferDescriptor {
                label: Some("disco"),
                size: bytes.next_power_of_two(),
                usage: wgpu::BufferUsages::VERTEX | wgpu::BufferUsages::COPY_DST,
                mapped_at_creation: false,
            }));
        }
        if self.disco_scene.as_ref().is_none_or(|t| (t.width, t.height, t.format) != (w, h, format)) {
            if let Some(t) = self.disco_scene.take() {
                self.gpu.release(t);
            }
            self.disco_scene = Some(self.gpu.target(w, h, float, Sampling::LINEAR));
        }
        let (Some(encoder), Some(canvas), Some(buffer), Some(scene), Some((wave, wave_scale))) =
            (self.encoder.as_mut(), self.canvas.as_ref(), self.disco_vertices.as_ref(), self.disco_scene.as_ref(), self.scene.wave_light())
        else {
            return;
        };
        encoder.copy_texture_to_texture(
            canvas.texture.as_image_copy(),
            scene.texture.as_image_copy(),
            wgpu::Extent3d { width: w, height: h, depth_or_array_layers: 1 },
        );
        if !vertices.is_empty() {
            self.gpu.queue.write_buffer(buffer, 0, gpu::as_bytes(vertices));
        }
        let corners = (vertices.len() / crate::maru::FLOATS) as u32;
        let spots = disco.under as u32;
        // The wave lit by the pattern the ball projects, which `bake_disco` drew before the wave: the share of it not
        // drawn through the wave's own shading.
        if let (true, Some(gobo)) = (self.disco_baked && disco.through < 1.0, self.disco_gobo.as_ref()) {
            let mut lit = self.disco_lit.params();
            let dolly = crate::wave::subframes().last().map_or(0.0, |s| s.0);
            for (name, v) in disco.lit_uniforms(fade, crate::disco::LIT_GAIN * (1.0 - disco.through), crate::wave::dolly_clip(dolly)) {
                lit.f(name, &v);
            }
            scene::set_fourth_wall(&mut lit, view.as_ref(), w as f64 / h.max(1) as f64, dolly);
            let built = self.wave.as_ref().filter(|_| self.wave_built).map(|g| &g.mesh);
            let textures = [("uGobo", gobo)];
            let draw = Draw {
                blend: gpu::Blend::Premultiplied,
                geometry: self.scene.wave_geometry(built),
                ..Draw::quad(canvas.target(), &textures)
            };
            self.gpu.draw(encoder, &self.disco_lit, &lit, &draw);
        }
        let mut sprites = self.disco_sprites.params();
        for (name, v) in disco.sprite_uniforms(fade, w as f32, h as f32) {
            sprites.f(name, &v);
        }
        // The wave's light under each spot; the scene fills the canvas, supersampled or not.
        sprites.f("uWaveScale", &[wave_scale]);
        sprites.f("uWaveUv", &[1.0]);
        let none = [("uWave", wave)];
        if spots > 0 {
            let draw = Draw {
                blend: gpu::Blend::Premultiplied,
                geometry: gpu::Geometry::List { vertices: buffer, first: 0, count: spots },
                ..Draw::quad(canvas.target(), &none)
            };
            self.gpu.draw(encoder, &self.disco_sprites, &sprites, &draw);
        }
        let [x, y, bw, bh] = ball.area;
        if bw > 0 && bh > 0 {
            let mut p = self.disco_ball.params();
            for (name, v) in disco.ball_uniforms(fade) {
                p.f(name, &v);
            }
            let textures = [("uScene", scene)];
            let draw = Draw {
                viewport: Some([x as f32, y as f32, bw as f32, bh as f32]),
                blend: gpu::Blend::Premultiplied,
                ..Draw::quad(canvas.target(), &textures)
            };
            self.gpu.draw(encoder, &self.disco_ball, &p, &draw);
        }
        if corners > spots {
            let draw = Draw {
                blend: gpu::Blend::Premultiplied,
                geometry: gpu::Geometry::List { vertices: buffer, first: spots, count: corners - spots },
                ..Draw::quad(canvas.target(), &none)
            };
            self.gpu.draw(encoder, &self.disco_sprites, &sprites, &draw);
        }
    }

    pub fn auto_exposure(&mut self) -> crate::auto_exposure::Reading {
        self.scene.auto_exposure()
    }

    pub fn set_metering(&mut self, on: bool) {
        self.scene.set_metering(on);
    }

    pub fn take_snapshot(&mut self) -> Option<crate::metering::Snapshot> {
        self.scene.take_snapshot()
    }

    /// Shows the backdrop's first moment at once: this renderer takes over from another.
    pub fn settle_backdrop(&mut self) {
        self.scene.settle_backdrop();
    }

    /// The scene started over for the XMB's start played again: the backdrop, auto exposure, the noise and the grain
    /// start again as at the app's start.
    pub fn restart(&mut self) {
        self.scene.restart();
    }

    /// Copies the frame drawn so far and blurs it, as far as `radius` pixels reach.
    pub fn blur_capture(&mut self, radius: f32) {
        let (Some(encoder), Some(canvas)) = (self.encoder.as_mut(), self.canvas.as_ref()) else { return };
        self.blur.capture(&self.gpu, encoder, canvas, radius);
    }

    pub fn blur_have(&self) -> bool {
        self.blur.have
    }

    pub fn blur_release(&mut self) {
        self.blur.release(&self.gpu);
    }

    /// Lays the blur on the frame over `place`, GL's way round (`blur::Blur::draw`).
    pub fn blur_draw(&mut self, place: [i32; 4], source: [f32; 4], capture: bool, look: &crate::blur::Look) {
        let (Some(encoder), Some(canvas)) = (self.encoder.as_mut(), self.canvas.as_ref()) else { return };
        // The place is the window's pixels; a supersampled canvas has more.
        let k = canvas.width as f32 / self.config.width.max(1) as f32;
        let place = place.map(|v| (v as f32 * k).round() as i32);
        self.blur.draw(&self.gpu, encoder, canvas.target(), place, source, capture, look);
    }

    /// Uploads the panel's frame, laid out by `egui.run`, for `present` to paint.
    pub fn prepare_ui(&mut self, size: [u32; 2]) {
        let Some(encoder) = self.encoder.as_mut() else { return };
        self.egui.prepare(&self.gpu, encoder, size);
    }

    /// Uploads the perf overlay, for `present` to paint.
    pub fn prepare_overlay(&mut self, size: [u32; 2], overlay: crate::perf::Overlay) {
        let Some(encoder) = self.encoder.as_mut() else { return };
        self.overlay.prepare(&self.gpu, encoder, size, overlay.pixels_per_point, overlay.primitives, overlay.textures);
    }

    /// Shows the frame: the canvas turned over onto the screen - through the sharpening, with `sharpen`'s peak weight
    /// and strength (`sharpen.rs`) - the panel and the overlay painted over it, then submitted and presented. With
    /// `shot`, the frame as it stands before the overlay is saved there as a PNG, which waits for the GPU.
    /// Puts the canvas on the screen: through FXAA or the sharpening, or a plain copy; the way out `hdr`'s (hdr.rs);
    /// fitted whole with bars where the canvas's shape is not the window's (a pretended display), unless `stretch`.
    pub fn present(&mut self, shot: Option<&std::path::Path>, sharpen: Option<(f32, f32)>, fxaa: Option<(f32, f32)>, hdr: Option<crate::hdr::Hdr>, stretch: bool) -> Result<(), String> {
        let Some(mut encoder) = self.encoder.take() else { return Ok(()) };
        let (out_mode, out_scale, range) = hdr.map_or((0, 1.0, 1.0), |h| (h.out_mode(), h.out_scale(), h.range()));
        let [hi_knee, hi_pow, hi_top] = hdr.map_or([0.0; 3], |h| h.highlights());
        self.ui_scale = hdr.map_or(1.0, |h| h.white_nits / crate::hdr::SCRGB_WHITE_NITS);
        // Under HDR output the shot is the frame's half floats, as the display is sent them (`save`): it can only be
        // copied from the screen.
        let shot = if shot.is_some() && self.hdr_output && !self.copyable {
            eprintln!("--shot: no shot under HDR output, the screen's frames not being copyable here");
            None
        } else {
            shot
        };
        // With both, the sharpening first, from the canvas into a target of its own, and FXAA from that onto the
        // screen: FXAA last, so that what it smooths is not sharpened back.
        let both = sharpen.is_some() && fxaa.is_some();
        if let (true, Some((peak, strength)), Some((w, h))) = (both, sharpen, self.canvas.as_ref().map(|c| (c.width, c.height))) {
            let float = self.canvas.as_ref().is_some_and(|c| c.format == wgpu::TextureFormat::Rgba16Float);
            let format = if float { wgpu::TextureFormat::Rgba16Float } else { wgpu::TextureFormat::Rgba8Unorm };
            if self.smoothed.as_ref().is_none_or(|t| (t.width, t.height, t.format) != (w, h, format)) {
                if let Some(t) = self.smoothed.take() {
                    self.gpu.release(t);
                }
                self.smoothed = Some(self.gpu.target(w, h, float, Sampling::LINEAR));
            }
            if let (Some(canvas), Some(smoothed)) = (&self.canvas, &self.smoothed) {
                if let Some(t) = &mut self.timer {
                    t.begin_pass(&mut encoder, Pass::Sharpen);
                }
                let mut p = self.sharpen.params();
                p.f("uTexel", &[1.0 / w as f32, 1.0 / h as f32]);
                p.f("uFlip", &[0.0]);
                p.f("uPeak", &[peak]);
                p.f("uStrength", &[strength]);
                p.i("uOutMode", &[0]);
                p.f("uOutScale", &[1.0]);
                p.f("uOutRange", &[range]);
                self.gpu.draw(&mut encoder, &self.sharpen, &p, &Draw::quad(smoothed.target(), &[("uSrc", canvas)]));
                if let Some(t) = &mut self.timer {
                    t.end_pass(&mut encoder);
                }
            }
        }
        let source = if both { self.smoothed.as_ref() } else { self.canvas.as_ref() };
        // What goes onto the screen last: FXAA, else the sharpening, else the plain copy.
        let last = if fxaa.is_some() { fxaa.map(Last::Fxaa) } else { sharpen.map(Last::Sharpen) };
        let frame = match self.surface.get_current_texture() {
            wgpu::CurrentSurfaceTexture::Outdated | wgpu::CurrentSurfaceTexture::Lost => {
                self.surface.configure(&self.gpu.device, &self.config);
                frame_of(self.surface.get_current_texture())
            }
            other => frame_of(other),
        };
        let mut readback = None;
        if let (Some(frame), Some(canvas)) = (&frame, source) {
            let view = frame.texture.create_view(&wgpu::TextureViewDescriptor::default());
            let target = gpu::View { view: &view, format: self.config.format, width: self.config.width, height: self.config.height };
            // A canvas of another shape than the window's - a pretended display - fitted whole, bars around it.
            let (cw, ch) = (canvas.width as f32 / self.supersample, canvas.height as f32 / self.supersample);
            let (ww, wh) = (self.config.width as f32, self.config.height as f32);
            let s = (ww / cw).min(wh / ch);
            let (vw, vh) = ((cw * s).round(), (ch * s).round());
            let fitted = !stretch && ((vw - ww).abs() >= 1.0 || (vh - wh).abs() >= 1.0);
            let viewport = fitted.then_some([((ww - vw) / 2.0).floor(), ((wh - vh) / 2.0).floor(), vw, vh]);

            // The canvas onto the screen: the last of the scene's display, or FXAA or the sharpening in its place.
            match last {
                Some(Last::Fxaa((steps, subpix))) => {
                    if let Some(t) = &mut self.timer {
                        t.begin_pass(&mut encoder, Pass::Fxaa);
                    }
                    let mut p = self.fxaa.params();
                    p.f("uTexel", &[1.0 / canvas.width as f32, 1.0 / canvas.height as f32]);
                    p.f("uFlip", &[1.0]);
                    p.f("uSteps", &[steps]);
                    p.f("uSubpix", &[subpix]);
                    p.i("uOutMode", &[out_mode]);
                    p.f("uOutScale", &[out_scale]); p.f("uHiKnee", &[hi_knee]).f("uHiPow", &[hi_pow]).f("uHiTop", &[hi_top]);
                    let textures = [("uSrc", canvas)];
                    self.gpu.draw(&mut encoder, &self.fxaa, &p, &Draw { viewport, clear: fitted.then_some([0.0, 0.0, 0.0, 1.0]), ..Draw::quad(target, &textures) });
                }
                Some(Last::Sharpen((peak, strength))) => {
                    if let Some(t) = &mut self.timer {
                        t.begin_pass(&mut encoder, Pass::Sharpen);
                    }
                    let mut p = self.sharpen.params();
                    p.f("uTexel", &[1.0 / canvas.width as f32, 1.0 / canvas.height as f32]);
                    p.f("uFlip", &[1.0]);
                    p.f("uPeak", &[peak]);
                    p.f("uStrength", &[strength]);
                    p.i("uOutMode", &[out_mode]);
                    p.f("uOutScale", &[out_scale]); p.f("uHiKnee", &[hi_knee]).f("uHiPow", &[hi_pow]).f("uHiTop", &[hi_top]);
                    p.f("uOutRange", &[range]);
                    let textures = [("uSrc", canvas)];
                    self.gpu.draw(&mut encoder, &self.sharpen, &p, &Draw { viewport, clear: fitted.then_some([0.0, 0.0, 0.0, 1.0]), ..Draw::quad(target, &textures) });
                }
                None => {
                    if let Some(t) = &mut self.timer {
                        t.begin_pass(&mut encoder, Pass::Display);
                    }
                    let mut p = self.present.params();
                    p.i("uOutMode", &[out_mode]);
                    p.f("uOutScale", &[out_scale]); p.f("uHiKnee", &[hi_knee]).f("uHiPow", &[hi_pow]).f("uHiTop", &[hi_top]);
                    let textures = [("uSrc", canvas)];
                    self.gpu.draw(&mut encoder, &self.present, &p, &Draw { viewport, clear: fitted.then_some([0.0, 0.0, 0.0, 1.0]), ..Draw::quad(target, &textures) });
                }
            }
            if let Some(t) = &mut self.timer {
                t.end_pass(&mut encoder);
            }
            // Under HDR the panel and the overlays go into an 8-bit layer, cleared to nothing, and onto the frame after,
            // through the paper white's scale (hdr.rs); otherwise straight onto the frame.
            let ui_view = if self.hdr_output {
                let (w, h) = (self.config.width, self.config.height);
                if self.ui_layer.as_ref().is_none_or(|t| (t.width, t.height) != (w, h)) {
                    if let Some(t) = self.ui_layer.take() {
                        self.gpu.release(t);
                    }
                    self.ui_layer = Some(self.gpu.target(w, h, false, Sampling::LINEAR));
                }
                let layer = self.ui_layer.as_ref().unwrap();
                self.gpu.clear(&mut encoder, layer.target(), [0.0; 4]);
                Some(layer.texture.create_view(&wgpu::TextureViewDescriptor::default()))
            } else {
                None
            };
            let ui_target = ui_view.as_ref().unwrap_or(&view);
            if self.egui.painter.ready() {
                if let Some(t) = &mut self.timer {
                    t.begin_pass(&mut encoder, Pass::Panel);
                }
                self.egui.painter.render(&self.gpu, &mut encoder, ui_target);
                if let Some(t) = &mut self.timer {
                    t.end_pass(&mut encoder);
                }
            }
            if let Some(path) = shot {
                let source = if self.copyable { (&frame.texture, true) } else { (&canvas.texture, false) };
                readback = Some((self.copy_out(&mut encoder, source.0), path.to_path_buf(), source.1));
            }
            if self.overlay.ready() {
                if let Some(t) = &mut self.timer {
                    t.begin_pass(&mut encoder, Pass::Overlay);
                }
                self.overlay.render(&self.gpu, &mut encoder, ui_target);
                if let Some(t) = &mut self.timer {
                    t.end_pass(&mut encoder);
                }
            }
            if let (true, Some(layer)) = (self.hdr_output, self.ui_layer.as_ref()) {
                let mut p = self.ui_composite.params();
                p.f("uScale", &[hdr.map_or(1.0, |h| h.white_nits / crate::hdr::SCRGB_WHITE_NITS)]);
                let textures = [("uSrc", layer)];
                let onto = gpu::View { view: &view, format: self.config.format, width: self.config.width, height: self.config.height };
                self.gpu.draw(&mut encoder, &self.ui_composite, &p, &Draw { blend: gpu::Blend::Premultiplied, ..Draw::quad(onto, &textures) });
            }
        }
        if let Some(t) = &mut self.timer {
            t.resolve(&mut encoder);
        }
        self.gpu.flush();
        self.gpu.queue.submit([encoder.finish()]);
        if let Some(frame) = frame {
            self.gpu.queue.present(frame);
        }
        self.scene.submitted();
        match readback {
            Some(((buffer, width, height, padded), path, from_screen)) => self.save(&buffer, width, height, padded, &path, from_screen),
            None => Ok(()),
        }
    }

    /// The frame's commands are all submitted - the scene's, the settings window's and the other monitors' - so the
    /// frame's timestamps can be read: after the last of them, every frame.
    pub fn frame_done(&mut self) {
        if let Some(t) = &mut self.timer {
            t.submitted();
        }
    }

    /// Copies `texture` into a buffer that can be read, rows padded to 256 bytes.
    fn copy_out(&self, encoder: &mut wgpu::CommandEncoder, texture: &wgpu::Texture) -> (wgpu::Buffer, u32, u32, u32) {
        let (width, height) = (texture.width(), texture.height());
        let bytes = if texture.format() == wgpu::TextureFormat::Rgba16Float { 8 } else { 4 };
        let padded = (width * bytes).div_ceil(256) * 256;
        let buffer = self.gpu.device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("shot"),
            size: (padded * height) as u64,
            usage: wgpu::BufferUsages::MAP_READ | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        encoder.copy_texture_to_buffer(
            texture.as_image_copy(),
            wgpu::TexelCopyBufferInfo {
                buffer: &buffer,
                layout: wgpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(padded), rows_per_image: Some(height) },
            },
            wgpu::Extent3d { width, height, depth_or_array_layers: 1 },
        );
        (buffer, width, height, padded)
    }

    /// Waits for a copy and writes it as an opaque PNG: the screen's, its rows from the top, in its own channel order,
    /// or the canvas's, GL's way round. Under HDR output the screen holds scRGB's half floats, which a PNG cannot: they
    /// go to a PFM beside it instead (`path` with .pfm), linear light as the display is sent it, 1.0 being 80 nits.
    fn save(&self, buffer: &wgpu::Buffer, width: u32, height: u32, padded: u32, path: &std::path::Path, from_screen: bool) -> Result<(), String> {
        let slice = buffer.slice(..);
        let (tx, rx) = std::sync::mpsc::channel();
        slice.map_async(wgpu::MapMode::Read, move |r| {
            let _ = tx.send(r);
        });
        let _ = self.gpu.device.poll(wgpu::PollType::wait_indefinitely());
        rx.recv().map_err(|e| e.to_string())?.map_err(|e| e.to_string())?;
        let data = slice.get_mapped_range().map_err(|e| e.to_string())?;
        if from_screen && self.config.format == wgpu::TextureFormat::Rgba16Float {
            // PFM: a header, then the rows from the bottom, each pixel three little-endian f32s.
            let mut pfm = format!("PF\n{width} {height}\n-1.0\n").into_bytes();
            for row in (0..height).rev() {
                let line = &data[(row * padded) as usize..(row * padded + width * 8) as usize];
                for p in line.as_chunks::<8>().0 {
                    for c in 0..3 {
                        pfm.extend_from_slice(&half_to_f32(u16::from_le_bytes([p[2 * c], p[2 * c + 1]])).to_le_bytes());
                    }
                }
            }
            drop(data);
            buffer.unmap();
            let path = path.with_extension("pfm");
            return std::fs::write(&path, pfm).map_err(|e| format!("{}: {e}", path.display()));
        }
        let bgra = from_screen && matches!(self.config.format, wgpu::TextureFormat::Bgra8Unorm | wgpu::TextureFormat::Bgra8UnormSrgb);
        let mut image = Vec::with_capacity((width * height * 4) as usize);
        for r in 0..height {
            let row = if from_screen { r } else { height - 1 - r };
            let line = &data[(row * padded) as usize..(row * padded + width * 4) as usize];
            for p in line.as_chunks::<4>().0 {
                if bgra {
                    image.extend_from_slice(&[p[2], p[1], p[0], 255]);
                } else {
                    image.extend_from_slice(&[p[0], p[1], p[2], 255]);
                }
            }
        }
        drop(data);
        buffer.unmap();
        crate::write_png(path, width, height, &image)
    }

    /// A black frame, shown before the renderer is dropped for a stop.
    pub fn black(&mut self) {
        let Some(frame) = frame_of(self.surface.get_current_texture()) else { return };
        let view = frame.texture.create_view(&wgpu::TextureViewDescriptor::default());
        let mut encoder = self.gpu.device.create_command_encoder(&wgpu::CommandEncoderDescriptor { label: Some("black") });
        let target = gpu::View { view: &view, format: self.config.format, width: self.config.width, height: self.config.height };
        self.gpu.clear(&mut encoder, target, [0.0, 0.0, 0.0, 1.0]);
        self.gpu.queue.submit([encoder.finish()]);
        self.gpu.queue.present(frame);
        let _ = self.gpu.device.poll(wgpu::PollType::wait_indefinitely());
    }

    /// A surface for the settings window, on this device.
    /// Another window the scene's backdrop is drawn into (extra.rs): its surface, never scRGB, and a scene of its own
    /// with the wave never shown, its backdrop settled at once.
    pub fn open_extra(&self, event_loop: &winit::event_loop::ActiveEventLoop, window: &Window) -> Result<VkExtra, String> {
        let window = self.open_window_as(event_loop, window, false)?;
        let mut scene = scene::Scene::new(&self.gpu, self.ae_format);
        scene.wave_shown = false;
        scene.settle_backdrop();
        Ok(VkExtra { window, scene, canvas: None })
    }

    /// Draws the scene into the extra window `x`, at its size: the backdrop and the passes after the wave, with the
    /// settings given (the exposure with auto exposure's boost added, auto exposure itself off), then onto its surface.
    #[allow(clippy::too_many_arguments)]
    pub fn draw_extra(
        &mut self,
        x: &mut VkExtra,
        window: &Window,
        sim: &Sim,
        settings: &crate::settings::WaveSettings,
        dt_sec: f64,
        moment: &crate::backdrop::Moment,
        gamma: f64,
        native: &crate::settings::NativeSettings,
    ) {
        let size = window.inner_size();
        if size.width == 0 || size.height == 0 {
            return;
        }
        x.window.resize(&self.gpu, size.width, size.height);
        if x.canvas.as_ref().is_none_or(|c| (c.width, c.height) != (size.width, size.height)) {
            if let Some(c) = x.canvas.take() {
                self.gpu.release(c);
            }
            x.canvas = Some(self.gpu.target(size.width, size.height, false, Sampling::LINEAR));
        }
        let canvas = x.canvas.as_ref().unwrap();
        let Some(frame) = frame_of(x.window.surface.get_current_texture()) else { return };
        let view = frame.texture.create_view(&wgpu::TextureViewDescriptor::default());
        let mut encoder = self.gpu.device.create_command_encoder(&wgpu::CommandEncoderDescriptor { label: Some("extra") });
        x.scene.draw(&self.gpu, &mut encoder, canvas, &sim.wave, None, sim.fade.value, settings, dt_sec, moment, gamma, native, None, &crate::wavelight::WaveLight::default(), None, None, &mut |_, _| {});
        let screen = gpu::View { view: &view, format: x.window.config.format, width: x.window.config.width, height: x.window.config.height };
        let mut p = self.present.params();
        p.i("uOutMode", &[0]);
        p.f("uOutScale", &[1.0]);
        let textures = [("uSrc", canvas)];
        self.gpu.draw(&mut encoder, &self.present, &p, &Draw::quad(screen, &textures));
        self.gpu.flush();
        self.gpu.queue.submit([encoder.finish()]);
        self.gpu.queue.present(frame);
        x.scene.submitted();
    }

    pub fn close_extra(&self, x: VkExtra) {
        if let Some(c) = x.canvas {
            self.gpu.release(c);
        }
    }

    pub fn open_window(&self, event_loop: &winit::event_loop::ActiveEventLoop, window: &Window) -> Result<VkWindow, String> {
        self.open_window_as(event_loop, window, true)
    }

    /// A surface on `window`: scRGB with `hdr`, where the scene's is and the window is opaque.
    fn open_window_as(&self, event_loop: &winit::event_loop::ActiveEventLoop, window: &Window, hdr: bool) -> Result<VkWindow, String> {
        let target = unsafe { wgpu::SurfaceTargetUnsafe::from_display_and_window(window, window) }.map_err(|e| e.to_string())?;
        let surface = unsafe { self.instance.create_surface_unsafe(target) }.map_err(|e| e.to_string())?;
        if !self.adapter.is_surface_supported(&surface) {
            return Err("the GPU cannot draw into the settings window".into());
        }
        let caps = surface.get_capabilities(&self.adapter);
        // The system's materials show through where the window is clear, if its surface's alpha reaches the
        // compositor.
        let alpha = [wgpu::CompositeAlphaMode::PreMultiplied, wgpu::CompositeAlphaMode::PostMultiplied]
            .into_iter()
            .find(|m| caps.alpha_modes.contains(m));
        // Under HDR an opaque settings window takes an scRGB surface as the scene's, its UI through a layer and the
        // paper white's scale (hdr.rs); a window over a system material stays SDR, as the material is.
        let hdr = hdr
            && self.hdr_output
            && alpha.is_none()
            && caps.format_capabilities.iter().any(|f| f.format == wgpu::TextureFormat::Rgba16Float && f.color_spaces.contains(wgpu::SurfaceColorSpaces::EXTENDED_SRGB_LINEAR));
        let format = if hdr { wgpu::TextureFormat::Rgba16Float } else { surface_format(&caps.formats) };
        let size = window.inner_size();
        let config = wgpu::SurfaceConfiguration {
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT,
            format,
            width: size.width.max(1),
            height: size.height.max(1),
            // Its frames must not wait for the display: the scene's already do.
            present_mode: present_mode(&caps.present_modes, false),
            desired_maximum_frame_latency: 2,
            alpha_mode: alpha.unwrap_or(wgpu::CompositeAlphaMode::Auto),
            view_formats: vec![],
            color_space: if hdr { wgpu::SurfaceColorSpace::ExtendedSrgbLinear } else { wgpu::SurfaceColorSpace::Auto },
        };
        surface.configure(&self.gpu.device, &config);
        Ok(VkWindow {
            egui: egui::Egui::new(event_loop, &self.gpu, if hdr { wgpu::TextureFormat::Rgba8Unorm } else { format }, window.scale_factor() as f32),
            surface,
            config,
            transparent: alpha.is_some(),
            hdr,
            layer: None,
        })
    }

    /// Draws the settings window `w`: cleared (to nothing over a system material), its background - the scene's blur,
    /// `source` its part of the capture, GL's way round, or only the tint - then the panel `ui` lays out.
    pub fn draw_window(
        &mut self,
        w: &mut VkWindow,
        window: &Window,
        system: bool,
        background: Option<(Option<[f32; 4]>, crate::blur::Look)>,
        ui: impl FnMut(&mut ::egui::Ui),
    ) {
        let size = window.inner_size();
        if size.width == 0 || size.height == 0 {
            return;
        }
        w.resize(&self.gpu, size.width, size.height);
        let Some(frame) = frame_of(w.surface.get_current_texture()) else { return };
        let view = frame.texture.create_view(&wgpu::TextureViewDescriptor::default());
        let mut encoder = self.gpu.device.create_command_encoder(&wgpu::CommandEncoderDescriptor { label: Some("settings") });
        if let Some(t) = &mut self.timer {
            t.begin_pass(&mut encoder, Pass::Window);
        }
        let screen = gpu::View { view: &view, format: w.config.format, width: w.config.width, height: w.config.height };
        // Under HDR everything is drawn into the window's 8-bit layer, then onto its scRGB surface through the paper
        // white's scale; otherwise straight onto the surface.
        if w.hdr && w.layer.as_ref().is_none_or(|t| (t.width, t.height) != (w.config.width, w.config.height)) {
            if let Some(t) = w.layer.take() {
                self.gpu.release(t);
            }
            w.layer = Some(self.gpu.target(w.config.width, w.config.height, false, Sampling::LINEAR));
        }
        let layer_view = w.layer.as_ref().filter(|_| w.hdr).map(|t| t.texture.create_view(&wgpu::TextureViewDescriptor::default()));
        let target = match (&layer_view, w.layer.as_ref()) {
            (Some(lv), Some(t)) => gpu::View { view: lv, format: t.format, width: t.width, height: t.height },
            _ => screen,
        };
        let clear = if system && w.transparent { [0.0; 4] } else { [0.08, 0.08, 0.09, 1.0] };
        self.gpu.clear(&mut encoder, target, clear);
        w.egui.run(window, ui);
        if let Some((source, look)) = background {
            // The screen shows its first row at the top: the capture's part is read the other way up.
            let source = source.map(|[u0, v0, u1, v1]| [u0, v1, u1, v0]);
            let (wd, ht) = (size.width as i32, size.height as i32);
            self.blur.draw(&self.gpu, &mut encoder, target, [0, 0, wd, ht], source.unwrap_or([0.0; 4]), source.is_some(), &look);
        }
        w.egui.prepare(&self.gpu, &mut encoder, [size.width, size.height]);
        w.egui.painter.render(&self.gpu, &mut encoder, target.view);
        if let (true, Some(layer)) = (w.hdr, w.layer.as_ref()) {
            self.gpu.clear(&mut encoder, screen, [0.0, 0.0, 0.0, 1.0]);
            let mut p = self.ui_composite.params();
            p.f("uScale", &[self.ui_scale]);
            let textures = [("uSrc", layer)];
            self.gpu.draw(&mut encoder, &self.ui_composite, &p, &Draw { blend: gpu::Blend::Premultiplied, ..Draw::quad(screen, &textures) });
        }
        // Its pass's stamps go with the frame's: resolved again, the frame's read buffer not yet mapped (frame_done).
        if let Some(t) = &mut self.timer {
            t.end_pass(&mut encoder);
            t.resolve(&mut encoder);
        }
        self.gpu.flush();
        self.gpu.queue.submit([encoder.finish()]);
        self.gpu.queue.present(frame);
    }
}

/// Another window the scene's backdrop is drawn into (extra.rs): its surface, a scene of its own at its size with
/// the wave never shown, and its canvas.
pub struct VkExtra {
    window: VkWindow,
    scene: scene::Scene,
    canvas: Option<Tex>,
}

/// The settings window's surface and egui, under Vulkan.
pub struct VkWindow {
    pub egui: egui::Egui,
    surface: wgpu::Surface<'static>,
    config: wgpu::SurfaceConfiguration,
    /// Whether its alpha reaches the compositor, for the system's materials to show through.
    pub transparent: bool,
    /// Whether its surface is scRGB (hdr.rs), its UI then drawn into `layer`, 8 bits, and composited through the
    /// paper white's scale.
    pub hdr: bool,
    layer: Option<Tex>,
}

impl VkWindow {
    fn resize(&mut self, gpu: &Gpu, width: u32, height: u32) {
        if (width, height) != (self.config.width, self.config.height) {
            self.config.width = width;
            self.config.height = height;
            self.surface.configure(&gpu.device, &self.config);
        }
    }
}

/// An IEEE half float's bits as an f32: the HDR shot's.
fn half_to_f32(h: u16) -> f32 {
    let sign = if h & 0x8000 != 0 { -1.0 } else { 1.0 };
    let exp = i32::from((h >> 10) & 0x1f);
    let frac = f32::from(h & 0x3ff);
    sign * match exp {
        0 => frac * (2.0f32).powi(-24),
        31 => if frac == 0.0 { f32::INFINITY } else { f32::NAN },
        _ => (1.0 + frac / 1024.0) * (2.0f32).powi(exp - 15),
    }
}
