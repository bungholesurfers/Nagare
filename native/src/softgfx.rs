//! The software renderer's way to the screen: no graphics device at all. Nagare's own renderer draws the scene on the
//! CPU (`nagare_scene::soft`), its frame is stretched straight into the window's buffer, which softbuffer blits to the
//! window (on Windows a GDI DIB section, so nothing is copied on the way), and the panel, the cards and the overlays are
//! painted over it on the CPU too (`soft::ui`). What that renderer does not draw is held off while it draws, and the
//! panel greys it out (`main.rs`'s `hold_for_software`).

use std::num::NonZeroU32;

use nagare_scene::soft::{ui, Soft};
use raw_window_handle::{DisplayHandle, HandleError, HasDisplayHandle, HasWindowHandle, RawDisplayHandle, RawWindowHandle, WindowHandle};
use winit::window::Window;

/// A window's handles, for a surface that must not borrow the window it draws into.
#[derive(Clone, Copy)]
pub struct Handle {
    window: RawWindowHandle,
    display: RawDisplayHandle,
}

impl Handle {
    /// SAFETY of its use: whoever holds a surface made from it drops that surface before the window.
    fn of(window: &Window) -> Result<Self, String> {
        let w = window.window_handle().map_err(|e| e.to_string())?.as_raw();
        let d = window.display_handle().map_err(|e| e.to_string())?.as_raw();
        Ok(Handle { window: w, display: d })
    }
}

impl HasWindowHandle for Handle {
    fn window_handle(&self) -> Result<WindowHandle<'_>, HandleError> {
        // SAFETY: the window outlives every surface made from its handle (`Handle::of`).
        Ok(unsafe { WindowHandle::borrow_raw(self.window) })
    }
}

impl HasDisplayHandle for Handle {
    fn display_handle(&self) -> Result<DisplayHandle<'_>, HandleError> {
        // SAFETY: as above.
        Ok(unsafe { DisplayHandle::borrow_raw(self.display) })
    }
}

/// A window's buffer, which softbuffer blits to it, and its size.
pub struct Blit {
    surface: softbuffer::Surface<Handle, Handle>,
    _context: softbuffer::Context<Handle>,
    size: (u32, u32),
}

impl Blit {
    pub fn new(window: &Window) -> Result<Self, String> {
        let handle = Handle::of(window)?;
        let context = softbuffer::Context::new(handle).map_err(|e| e.to_string())?;
        let surface = softbuffer::Surface::new(&context, handle).map_err(|e| e.to_string())?;
        Ok(Blit { surface, _context: context, size: (0, 0) })
    }

    /// Draws a frame of the window's size with `draw` (the buffer, 0RGB, rows top first, and its width and height) and
    /// blits it. Nothing while the window has no size.
    pub fn frame(&mut self, window: &Window, draw: impl FnOnce(&mut [u32], usize, usize)) -> Result<(), String> {
        let size = window.inner_size();
        let (Some(w), Some(h)) = (NonZeroU32::new(size.width), NonZeroU32::new(size.height)) else { return Ok(()) };
        if self.size != (size.width, size.height) {
            self.surface.resize(w, h).map_err(|e| e.to_string())?;
            self.size = (size.width, size.height);
        }
        let mut buffer = self.surface.buffer_mut().map_err(|e| e.to_string())?;
        draw(&mut buffer, size.width as usize, size.height as usize);
        buffer.present().map_err(|e| e.to_string())
    }
}

/// Everything that draws the scene's window under the software renderer.
pub struct SoftBack {
    pub blit: Blit,
    pub scene: Box<Soft>,
    pub egui: ui::Egui,
    overlay: ui::Painter,
    /// What the window last showed: its size and whether egui's layer was on it.
    shown: Option<((u32, u32), bool)>,
}

impl SoftBack {
    pub fn new(event_loop: &winit::event_loop::ActiveEventLoop, window: &Window) -> Result<Self, String> {
        let blit = Blit::new(window)?;
        Ok(SoftBack { blit, scene: Box::default(), egui: ui::Egui::new(event_loop, window.scale_factor() as f32), overlay: ui::Painter::default(), shown: None })
    }

    /// The renderer's names, as the panel shows them: the API and what does the drawing.
    pub fn names() -> (String, String) {
        let threads = std::thread::available_parallelism().map_or(1, |n| n.get());
        let simd = if nagare_scene::soft::avx2() { "AVX2" } else { "SSE2" };
        ("Software (Nagare's renderer)".to_string(), format!("the CPU, {threads} threads, {simd}"))
    }

    /// Puts the frame on the window: the scene stretched to it, the panel painted over it when `ui`, the shot (if one
    /// is due) taken, then the overlay painted over it.
    /// Puts the frame on the window: the scene's canvas stretched over it (`drawn`: drawn again since the last), egui's
    /// layer if `ui`, then the overlay; saved to `shot` before the overlay. Nothing is put on the window when nothing
    /// would change - the scene not drawn again, egui laying out what its layer holds, no overlay and no shot.
    pub fn present(&mut self, window: &Window, drawn: bool, ui: bool, overlay: Option<nagare_scene::perf::Overlay>, shot: Option<&std::path::Path>) -> Result<(), String> {
        let size = window.inner_size();
        let size = (size.width, size.height);
        let changed = ui && self.egui.prepare(size.0 as usize, size.1 as usize);
        if !drawn && !changed && overlay.is_none() && shot.is_none() && self.shown == Some((size, ui)) {
            return Ok(());
        }
        self.shown = Some((size, ui));
        let (scene, egui, painter) = (&self.scene, &self.egui, &mut self.overlay);
        let mut shot_error = None;
        self.blit.frame(window, |buffer, w, h| {
            scene.window_frame(buffer, w, h);
            if ui {
                egui.over(buffer, w, h);
            }
            if let Some(path) = shot {
                let rgba: Vec<u8> = buffer[..w * h].iter().flat_map(|p| [(p >> 16) as u8, (p >> 8) as u8, *p as u8, 255]).collect();
                shot_error = nagare_scene::write_png(path, w as u32, h as u32, &rgba).err();
            }
            if let Some(o) = &overlay {
                painter.paint(buffer, w, h, o.pixels_per_point, &o.primitives, &o.textures);
            }
        })?;
        shot_error.map_or(Ok(()), Err)
    }
}

/// The settings window's part under the software renderer: its own buffer and egui, over a plain background.
pub struct WindowPart {
    blit: Blit,
    pub egui: ui::Egui,
    /// The size the window was last drawn at.
    shown: Option<(u32, u32)>,
}

impl WindowPart {
    pub fn new(event_loop: &winit::event_loop::ActiveEventLoop, window: &Window) -> Result<Self, String> {
        Ok(WindowPart { blit: Blit::new(window)?, egui: ui::Egui::new(event_loop, window.scale_factor() as f32), shown: None })
    }

    /// Lays the panel out with `run_ui` and puts it on the window over `background` (0RGB) - unless the window shows
    /// just that already.
    pub fn draw(&mut self, window: &Window, background: u32, run_ui: impl FnMut(&mut egui::Ui)) {
        self.egui.run(window, run_ui);
        let size = window.inner_size();
        let size = (size.width, size.height);
        if !self.egui.prepare(size.0 as usize, size.1 as usize) && self.shown == Some(size) {
            return;
        }
        self.shown = Some(size);
        let egui = &self.egui;
        if let Err(e) = self.blit.frame(window, |buffer, w, h| {
            buffer[..w * h].fill(background);
            egui.over(buffer, w, h);
        }) {
            eprintln!("settings window: {e}");
        }
    }
}
