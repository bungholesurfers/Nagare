//! egui on the CPU, for the software renderer: the panel, the cards and the overlays painted by Nagare's rasteriser
//! (`raster.rs`) over the window's frame, a buffer of 0RGB pixels, rows top first - as egui-wgpu paints them, but
//! blended in the display's own scale rather than in linear light, which is close enough for a fallback. Every
//! primitive's triangles go through the rasteriser as one list, in their order, so that each pixel blends them as egui
//! laid them; a triangle carries which primitive it belongs to (its clip and its texture). The panel and the cards are
//! painted into a layer of their own, again only when what egui laid out changes, and the layer laid over each frame.

use std::collections::HashMap;
use std::hash::Hasher;

use super::raster::{self, Vert};
use super::{par, slots, BAND};

/// A texture as egui handed it: premultiplied RGBA, and whether it is read between texels.
struct Texture {
    w: usize,
    h: usize,
    pixels: Vec<[u8; 4]>,
    linear: bool,
}

impl Texture {
    /// The texel at (u, v), clamped to the edge: between texels where the texture asks for it.
    #[inline]
    fn sample(&self, u: f32, v: f32) -> [f32; 4] {
        let (w, h) = (self.w, self.h);
        if !self.linear {
            let x = ((u * w as f32) as isize).clamp(0, w as isize - 1) as usize;
            let y = ((v * h as f32) as isize).clamp(0, h as isize - 1) as usize;
            return self.pixels[y * w + x].map(f32::from);
        }
        let x = (u * w as f32 - 0.5).clamp(0.0, (w - 1) as f32);
        let y = (v * h as f32 - 0.5).clamp(0.0, (h - 1) as f32);
        let (x0, y0) = (x as usize, y as usize);
        let (fx, fy) = (x - x0 as f32, y - y0 as f32);
        let (x1, y1) = ((x0 + 1).min(w - 1), (y0 + 1).min(h - 1));
        let (a, b, c, d) = (self.pixels[y0 * w + x0], self.pixels[y0 * w + x1], self.pixels[y1 * w + x0], self.pixels[y1 * w + x1]);
        std::array::from_fn(|k| {
            let top = a[k] as f32 + (b[k] as f32 - a[k] as f32) * fx;
            let bottom = c[k] as f32 + (d[k] as f32 - c[k] as f32) * fx;
            top + (bottom - top) * fy
        })
    }
}

/// egui's textures, kept as it sets and frees them.
#[derive(Default)]
pub struct Painter {
    textures: HashMap<egui::TextureId, Texture>,
}

impl Painter {
    /// Takes in `delta`'s textures, paints `primitives` over `out` (`w` x `h`, 0RGB, rows top first) at
    /// `pixels_per_point`, then frees what `delta` frees.
    pub fn paint(&mut self, out: &mut [u32], w: usize, h: usize, pixels_per_point: f32, primitives: &[egui::ClippedPrimitive], delta: &egui::TexturesDelta) {
        for (id, deltas) in &delta.set {
            for d in deltas {
                self.set(*id, d);
            }
        }
        if w > 0 && h > 0 && out.len() >= w * h {
            // Straight onto the frame: each primitive over what is there.
            self.draw(&mut out[..w * h], w, h, pixels_per_point, primitives, |src, a, px: &mut u32| {
                let d = *px;
                let keep = 1.0 - a.min(1.0);
                let mix = |k: usize, shift: u32| {
                    let dst = ((d >> shift) & 255) as f32;
                    ((src[k] + dst * keep + 0.5) as u32).min(255) << shift
                };
                *px = mix(0, 16) | mix(1, 8) | mix(2, 0);
            });
        }
        for id in &delta.free {
            self.textures.remove(id);
        }
    }

    /// `paint`, into `layer` rather than over a frame: cleared, then each primitive over what is there, its alpha
    /// gathered with its colour (premultiplied, alpha in the top byte), for `Layer::over` to lay over a frame.
    fn paint_layer(&mut self, layer: &mut Layer, pixels_per_point: f32, primitives: &[egui::ClippedPrimitive], delta: &egui::TexturesDelta) {
        for (id, deltas) in &delta.set {
            for d in deltas {
                self.set(*id, d);
            }
        }
        let (w, h) = (layer.w, layer.h);
        layer.pixels.fill(0);
        if w > 0 && h > 0 {
            self.draw(&mut layer.pixels, w, h, pixels_per_point, primitives, |src, a, px: &mut u32| {
                let d = *px;
                let keep = 1.0 - a.min(1.0);
                let mix = |v: f32, shift: u32| {
                    let dst = ((d >> shift) & 255) as f32;
                    ((v + dst * keep + 0.5) as u32).min(255) << shift
                };
                *px = mix(a.min(1.0) * 255.0, 24) | mix(src[0], 16) | mix(src[1], 8) | mix(src[2], 0);
            });
        }
        for id in &delta.free {
            self.textures.remove(id);
        }
    }

    fn set(&mut self, id: egui::TextureId, d: &egui::epaint::ImageDelta) {
        let egui::ImageData::Color(image) = &d.image;
        let [iw, ih] = image.size;
        let pixels: Vec<[u8; 4]> = image.pixels.iter().map(|c| c.to_array()).collect();
        let linear = d.options.magnification == egui::TextureFilter::Linear;
        match (d.pos, self.textures.get_mut(&id)) {
            (Some([px, py]), Some(t)) => {
                for y in 0..ih.min(t.h.saturating_sub(py)) {
                    let n = iw.min(t.w.saturating_sub(px));
                    t.pixels[(py + y) * t.w + px..(py + y) * t.w + px + n].copy_from_slice(&pixels[y * iw..y * iw + n]);
                }
                t.linear = linear;
            }
            _ => {
                self.textures.insert(id, Texture { w: iw, h: ih, pixels, linear });
            }
        }
    }

    /// Rasterises `primitives` into `out` (`w` x `h`, rows top first), handing `blend` each pixel's premultiplied colour
    /// (0 to 255) and its alpha (0 to 1) to lay over it.
    fn draw<T: Send>(&self, out: &mut [T], w: usize, h: usize, ppp: f32, primitives: &[egui::ClippedPrimitive], blend: impl Fn([f32; 3], f32, &mut T) + Sync) {
        // Each primitive's clip in pixels and its texture; its triangles' corners carry its number.
        let mut parts: Vec<([f32; 4], Option<&Texture>)> = Vec::new();
        let mut verts: Vec<Vert<7>> = Vec::new();
        let mut tris: Vec<[u32; 3]> = Vec::new();
        let (sx, sy) = (2.0 * ppp / w as f32, 2.0 * ppp / h as f32);
        for p in primitives {
            let egui::epaint::Primitive::Mesh(mesh) = &p.primitive else { continue };
            let c = p.clip_rect;
            let clip = [c.min.x * ppp, c.min.y * ppp, c.max.x * ppp, c.max.y * ppp];
            if clip[2] <= 0.0 || clip[3] <= 0.0 || clip[0] >= w as f32 || clip[1] >= h as f32 || clip[0] >= clip[2] || clip[1] >= clip[3] {
                continue;
            }
            let part = parts.len() as f32;
            parts.push((clip, self.textures.get(&mesh.texture_id)));
            let base = verts.len() as u32;
            for v in &mesh.vertices {
                let [r, g, b, a] = v.color.to_array();
                // Rows top first: the clip space's y runs down the window, so that the rasteriser's first row is the
                // window's top one.
                verts.push(Vert::new([v.pos.x * sx - 1.0, v.pos.y * sy - 1.0, 0.0, 1.0], [v.uv.x, v.uv.y, r as f32, g as f32, b as f32, a as f32, part], w, h));
            }
            tris.extend(mesh.indices.as_chunks::<3>().0.iter().map(|t| [base + t[0], base + t[1], base + t[2]]));
        }
        if tris.is_empty() {
            return;
        }
        raster::draw(&verts, &tris, w, h, out, |v, px, x, y| {
            let (clip, texture) = parts[(v[6] + 0.5) as usize];
            let (fx, fy) = (x as f32 + 0.5, y as f32 + 0.5);
            if fx < clip[0] || fx >= clip[2] || fy < clip[1] || fy >= clip[3] {
                return;
            }
            let t = texture.map_or([255.0; 4], |t| t.sample(v[0], v[1]));
            let a = v[5] * t[3] * (1.0 / 65025.0);
            if a <= 0.0 && v[2] * t[0] + v[3] * t[1] + v[4] * t[2] <= 0.0 {
                return;
            }
            let src = [v[2] * t[0] * (1.0 / 255.0), v[3] * t[1] * (1.0 / 255.0), v[4] * t[2] * (1.0 / 255.0)];
            blend(src, a, px);
        });
    }
}

/// What egui laid out, painted on its own (`Painter::paint_layer`): premultiplied, alpha in the top byte, rows top
/// first, and what it was painted from, to tell when it must be painted again.
#[derive(Default)]
struct Layer {
    w: usize,
    h: usize,
    pixels: Vec<u32>,
    key: Option<u64>,
}

impl Layer {
    /// Lays the layer over `out` (0RGB, the layer's size): its colour, and what it lets through of the frame.
    fn over(&self, out: &mut [u32]) {
        let (w, h) = (self.w, self.h);
        if w == 0 || h == 0 || out.len() < w * h {
            return;
        }
        let bands = slots(&mut out[..w * h], BAND * w);
        par(bands.len(), &|k| {
            let band = bands[k].lock().unwrap().take().unwrap();
            let layer = &self.pixels[k * BAND * w..k * BAND * w + band.len()];
            for (o, &p) in band.iter_mut().zip(layer) {
                if p == 0 {
                    continue;
                }
                let keep = 255 - (p >> 24);
                let d = *o;
                let ch = |shift: u32| (((p >> shift) & 255) + (((d >> shift) & 255) * keep + 127) / 255).min(255) << shift;
                *o = ch(16) | ch(8) | ch(0);
            }
        });
    }
}

/// A quick hash of what egui laid out, to tell a frame's from the last: FxHash's step over whole words.
#[derive(Default)]
struct Fx(u64);

impl Hasher for Fx {
    fn finish(&self) -> u64 {
        self.0
    }
    fn write(&mut self, bytes: &[u8]) {
        for b in bytes {
            self.write_u64(*b as u64);
        }
    }
    fn write_u32(&mut self, v: u32) {
        self.write_u64(v as u64);
    }
    fn write_u64(&mut self, v: u64) {
        self.0 = (self.0.rotate_left(5) ^ v).wrapping_mul(0x517c_c1b7_2722_0a95);
    }
}

/// The hash of `primitives` at `ppp` on a `w` x `h` window: their clips, their textures, their vertices and their
/// triangles.
fn key(primitives: &[egui::ClippedPrimitive], ppp: f32, w: usize, h: usize) -> u64 {
    let mut f = Fx::default();
    f.write_u64(w as u64);
    f.write_u64(h as u64);
    f.write_u32(ppp.to_bits());
    for p in primitives {
        let c = p.clip_rect;
        for v in [c.min.x, c.min.y, c.max.x, c.max.y] {
            f.write_u32(v.to_bits());
        }
        let egui::epaint::Primitive::Mesh(mesh) = &p.primitive else {
            f.write_u64(u64::MAX);
            continue;
        };
        std::hash::Hash::hash(&mesh.texture_id, &mut f);
        for v in &mesh.vertices {
            f.write_u64((v.pos.x.to_bits() as u64) << 32 | v.pos.y.to_bits() as u64);
            f.write_u64((v.uv.x.to_bits() as u64) << 32 | v.uv.y.to_bits() as u64);
            f.write_u32(u32::from_ne_bytes(v.color.to_array()));
        }
        for t in mesh.indices.as_chunks::<2>().0 {
            f.write_u64((t[0] as u64) << 32 | t[1] as u64);
        }
        f.write_u64(mesh.indices.len() as u64);
    }
    f.finish()
}

/// egui's context and the window's input, with the CPU painter: as `vk::egui::Egui` runs them under Vulkan.
pub struct Egui {
    pub ctx: egui::Context,
    state: egui_winit::State,
    viewport_info: egui::ViewportInfo,
    shapes: Vec<egui::epaint::ClippedShape>,
    pixels_per_point: f32,
    textures: egui::TexturesDelta,
    painter: Painter,
    layer: Layer,
}

impl Egui {
    pub fn new(event_loop: &winit::event_loop::ActiveEventLoop, pixels_per_point: f32) -> Self {
        let ctx = egui::Context::default();
        let state = egui_winit::State::new(ctx.clone(), egui::ViewportId::ROOT, event_loop, Some(pixels_per_point), event_loop.system_theme(), Some(8192));
        Egui { ctx, state, viewport_info: Default::default(), shapes: Vec::new(), pixels_per_point, textures: Default::default(), painter: Painter::default(), layer: Layer::default() }
    }

    pub fn on_window_event(&mut self, window: &winit::window::Window, event: &winit::event::WindowEvent) -> egui_winit::EventResponse {
        self.state.on_window_event(window, event)
    }

    /// Lays the frame's UI out, to be painted by `paint`.
    pub fn run(&mut self, window: &winit::window::Window, run_ui: impl FnMut(&mut egui::Ui)) {
        let raw_input = self.state.take_egui_input(window);
        let egui::FullOutput { platform_output, textures_delta, shapes, pixels_per_point, viewport_output } = self.ctx.run_ui(raw_input, run_ui);
        for (_, egui::ViewportOutput { commands, .. }) in viewport_output {
            let mut requested = Default::default();
            egui_winit::process_viewport_commands(&self.ctx, &mut self.viewport_info, commands, window, &mut requested);
        }
        self.state.handle_platform_output(window, platform_output);
        self.shapes = shapes;
        self.pixels_per_point = pixels_per_point;
        self.textures.append(textures_delta);
    }

    /// Whether `run` laid something out that `paint` has yet to paint.
    pub fn ready(&self) -> bool {
        !self.shapes.is_empty() || !self.textures.is_empty()
    }

    /// Makes ready what `run` laid out, for a `w` x `h` window: painted into the layer again only if it differs from
    /// what the layer holds (or a texture changed). Whether it did.
    pub fn prepare(&mut self, w: usize, h: usize) -> bool {
        let shapes = std::mem::take(&mut self.shapes);
        let textures = std::mem::take(&mut self.textures);
        let primitives = self.ctx.tessellate(shapes, self.pixels_per_point);
        let key = key(&primitives, self.pixels_per_point, w, h);
        if self.layer.key == Some(key) && textures.is_empty() {
            return false;
        }
        if (self.layer.w, self.layer.h) != (w, h) {
            (self.layer.w, self.layer.h) = (w, h);
            self.layer.pixels = vec![0; w * h];
        }
        self.painter.paint_layer(&mut self.layer, self.pixels_per_point, &primitives, &textures);
        self.layer.key = Some(key);
        true
    }

    /// Lays what `prepare` made ready over `out` (`w` x `h`, 0RGB, rows top first).
    pub fn over(&self, out: &mut [u32], w: usize, h: usize) {
        if (self.layer.w, self.layer.h) == (w, h) {
            self.layer.over(out);
        }
    }

    /// `prepare`, then `over`.
    pub fn paint(&mut self, out: &mut [u32], w: usize, h: usize) {
        self.prepare(w, h);
        self.over(out, w, h);
    }
}
