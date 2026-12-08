//! Other windows the scene's backdrop is drawn into (`monitors`): the other monitors', each behind its own icons as
//! the scene is behind the main monitor's, or a pretended one in a window of its own, to see it on one monitor. Each
//! draws the very scene - the backdrop at the clock's moment, the composite, the tone curve, the glare, the tonemapper
//! and the grain, with the exposure auto exposure has reached on the main one - and none of the wave, the particles,
//! maru-chan or the ball: a scene of its own, at the window's size, with the wave never shown. It shares the scene's
//! OpenGL context, or its Vulkan device (`vk::VkExtra`), and is drawn after the main frame, without waiting for the
//! display. `main.rs` opens and closes them as the setting, the wallpaper and the monitors ask.

use std::num::NonZeroU32;
use std::sync::Arc;

use glutin::config::Config;
use glutin::context::{PossiblyCurrentContext, PossiblyCurrentGlContext};
use glutin::display::{GetGlDisplay, GlDisplay};
use glutin::surface::{GlSurface, Surface, SwapInterval, WindowSurface};
use glutin_winit::GlWindow;
use winit::dpi::LogicalSize;
use winit::event::WindowEvent;
use winit::event_loop::ActiveEventLoop;
use winit::monitor::MonitorHandle;
use winit::window::{Window, WindowAttributes, WindowId};

use crate::spline::SplineLayer;

/// What draws into it: its OpenGL surface and a scene layer of its own, or its Vulkan ones.
#[allow(clippy::large_enum_variant)]
pub enum Part {
    Gl { surface: Surface<WindowSurface>, spline: SplineLayer },
    Vk(Box<crate::vk::VkExtra>),
}

pub struct Extra {
    pub part: Part,
    pub window: Window,
    /// The monitor it covers, by its position - behind its icons once `main.rs` has put it there - or None for the
    /// pretended one, a window like any other.
    pub monitor: Option<(i32, i32)>,
    #[cfg(windows)]
    pub wallpaper: Option<crate::wallpaper::Wallpaper>,
}

/// Its window's attributes: over the whole of `monitor`, without a frame and hidden until it is behind the icons; or,
/// pretended, a 16:9 window with a frame, made hidden too and shown black at once (`shown`, blank.rs).
pub fn attributes(monitor: Option<&MonitorHandle>) -> WindowAttributes {
    let base = Window::default_attributes().with_window_icon(crate::logo::window_icon(32)).with_theme(crate::blank::DARK);
    match monitor {
        Some(m) => base
            .with_title(format!("{} - another monitor", crate::PRODUCT))
            .with_position(m.position())
            .with_inner_size(m.size())
            .with_decorations(false)
            .with_resizable(false)
            .with_visible(false),
        None => base.with_title(format!("{} - a pretended monitor", crate::PRODUCT)).with_inner_size(LogicalSize::new(960.0, 540.0)).with_visible(false),
    }
}

/// A new window black before anything is drawn into it, and the pretended monitor's (no `monitor`) shown so.
fn shown(window: &Window, monitor: Option<&MonitorHandle>) {
    crate::blank::prepare(window);
    if monitor.is_none() {
        crate::blank::show(window);
    }
}

impl Extra {
    /// Opens one on the scene's OpenGL context; `main` is the scene's surface, made current again before returning.
    pub fn open_gl(
        event_loop: &ActiveEventLoop,
        config: &Config,
        context: &PossiblyCurrentContext,
        main: &Surface<WindowSurface>,
        gl: Arc<glow::Context>,
        monitor: Option<&MonitorHandle>,
    ) -> Result<Self, String> {
        let window = glutin_winit::finalize_window(event_loop, attributes(monitor), config).map_err(|e| e.to_string())?;
        shown(&window, monitor);
        let surface_attributes = window.build_surface_attributes(Default::default()).map_err(|e| e.to_string())?;
        let surface = unsafe { config.display().create_window_surface(config, &surface_attributes) }.map_err(|e| e.to_string())?;
        // Its swaps must not wait for the display: the scene's already do.
        context.make_current(&surface).map_err(|e| e.to_string())?;
        let _ = surface.set_swap_interval(context, SwapInterval::DontWait);
        let mut spline = SplineLayer::new(&gl);
        spline.wave_shown = false;
        spline.settle_backdrop();
        context.make_current(main).map_err(|e| e.to_string())?;
        Ok(Extra {
            part: Part::Gl { surface, spline },
            window,
            monitor: monitor.map(|m| (m.position().x, m.position().y)),
            #[cfg(windows)]
            wallpaper: None,
        })
    }

    /// Opens one on the scene's Vulkan device.
    pub fn open_vk(event_loop: &ActiveEventLoop, vk: &crate::vk::VkGfx, monitor: Option<&MonitorHandle>) -> Result<Self, String> {
        let window = event_loop.create_window(attributes(monitor)).map_err(|e| e.to_string())?;
        shown(&window, monitor);
        let part = vk.open_extra(event_loop, &window)?;
        Ok(Extra {
            part: Part::Vk(Box::new(part)),
            window,
            monitor: monitor.map(|m| (m.position().x, m.position().y)),
            #[cfg(windows)]
            wallpaper: None,
        })
    }

    pub fn id(&self) -> WindowId {
        self.window.id()
    }

    /// Hands it an event of its own: its OpenGL surface follows its size (the Vulkan one follows as it is drawn).
    /// Returns whether it asked to close.
    pub fn on_event(&mut self, context: Option<&PossiblyCurrentContext>, event: &WindowEvent) -> bool {
        if let (Part::Gl { surface, .. }, WindowEvent::Resized(size), Some(context)) = (&mut self.part, event, context) {
            if let (Some(w), Some(h)) = (NonZeroU32::new(size.width), NonZeroU32::new(size.height)) {
                surface.resize(context, w, h);
            }
        }
        matches!(event, WindowEvent::CloseRequested)
    }

    /// Closes it: taken out from behind the icons, hidden, and dropped. Under OpenGL its scene's objects stay with the
    /// context until that goes; under Vulkan its canvas is given back.
    pub fn close(self, vk: Option<&crate::vk::VkGfx>) {
        #[cfg(windows)]
        if let Some(w) = self.wallpaper {
            w.detach(false);
        }
        if let (Part::Vk(part), Some(vk)) = (self.part, vk) {
            vk.close_extra(*part);
        }
    }
}
