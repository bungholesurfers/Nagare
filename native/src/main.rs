//! Nagare, a recreation of the PS3 XMB's background wave and particles as a native app; the counterpart of
//! `ps3xmbwave/index.html`: owns the window, the OpenGL 3.3 context, the settings panel (egui) and the frame loop. Each
//! frame advances one clock, has `scene.rs` write the scene's sets into both layers' settings, draws the backdrop, the
//! wave and the passes after it (`spline.rs`), then the particles emitted from the wave just drawn (`particles.rs`),
//! then the panel and the perf overlay (`perf.rs`). On Windows it starts behind the desktop icons as a live wallpaper
//! (`wallpaper.rs`), with a tray icon (`tray.rs`), the mouse read from the desktop, and right-clicking the desktop
//! showing a gear that opens the settings in a window of their own (`settings_window.rs`). What was changed in the
//! panel is kept in a config file (`config.rs`), loaded at start-up and saved as it changes. The music scene can follow
//! the system's media sessions (`media.rs`).

#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]
// The ports keep the page's arithmetic as it stands: its literals (6.28 is the shader's, not tau), its NaN-aware
// negated comparisons and its indexed loops.
#![allow(clippy::approx_constant, clippy::neg_cmp_op_on_partial_ord, clippy::needless_range_loop)]

pub use nagare_scene::{
    antialias, audio, auto_exposure, backdrop, blur, bootlogo, cpu, disco, fourth_wall, gl_util, hdr, input, intro, lantern, maru, metering, months, particles,
    particles_sim, perf, postprocess, scene, settings, sharpen, sim, spline, state, steamboat, sunglint, vk, warning, wave, wavelight,
    write_png,
};
mod autostart;
mod blank;
mod boot_image;
mod boot_sound;
mod config;
mod display;
mod extra;
mod firmware;
mod media;
mod logo;
mod machine;
mod neighbour;
mod net;
mod panel;
#[cfg(windows)]
mod presence;
mod settings_window;
mod softgfx;
mod shield;
mod signing;
mod single;
mod state_publish;
mod ui_sound;
mod update;
mod version;
#[cfg(windows)]
mod tray;
#[cfg(windows)]
mod wallpaper;
mod watchdog;

use std::num::NonZeroU32;
use std::sync::Arc;
use std::time::{Duration, Instant};

use chrono::NaiveDateTime;
use glow::HasContext;
use glutin::config::{ConfigTemplateBuilder, GlConfig};
use glutin::context::{
    ContextApi, ContextAttributesBuilder, GlProfile, NotCurrentGlContext, PossiblyCurrentContext, PossiblyCurrentGlContext, Version,
};
use glutin::display::{GetGlDisplay, GlDisplay};
use glutin::surface::{GlSurface, Surface, SwapInterval, WindowSurface};
use glutin_winit::{DisplayBuilder, GlWindow};
use raw_window_handle::HasWindowHandle;
use winit::application::ApplicationHandler;
use winit::event::{ElementState, MouseButton, WindowEvent};
use winit::event_loop::{ActiveEventLoop, ControlFlow, EventLoop};
use winit::keyboard::{Key, NamedKey};
use winit::window::{Window, WindowId};

use crate::blur::{Blur, Look};
use crate::input::XmbInput;
use crate::media::MediaWatch;
use crate::panel::Panel;
use crate::particles::ParticlesLayer;
use crate::particles_sim::SimOptions;
use crate::perf::{Pass, Perf, Stage};
use crate::scene::SceneThemes;
use crate::settings::{NativeSettings, ParticleSettings, Scene, WaveSettings};
use crate::settings_window::SettingsWindow;
use crate::sim::{Later, Sim};
use crate::spline::SplineLayer;

/// The product's name: not the console's, whose names are used only to say what this recreates.
const PRODUCT: &str = "Nagare";

const USAGE: &str = "Nagare - a recreation of the PS3 XMB's background wave and particles

nagare [--wallpaper | --window] [--no-ui | --ui] [--fps N] [--perf-overlay N] [--ae] [--settings] [--tab NAME]
       [--renderer vulkan | d3d12 | opengl | software] [--first-start]
       [--no-save] [--config FILE]
       [--test] [--test-date T] [--test-dt S] [--size WxH] [--set KEY=VALUE]...
       [--shot SEC=FILE.png]... [--exit-after SEC] [--report FILE.json] [--warmup SEC]

  --wallpaper        start behind the desktop icons, on the primary monitor (the default on Windows)
  --window           start as a window instead
  --no-ui            start the window with the settings panel hidden; H shows it
  --fps N            draw at most N frames a second (the console draws 60); otherwise as the display refreshes
  --perf-overlay N   show the perf overlay: 1 the frame time and rate, 2 each stage's cost, 3 with a graph
  --metering-overlay show the metering overlay: auto exposure's zones, histogram, readout and history
  --pretend-monitor  open the pretended monitor's window at start: the scene as another monitor shows it
  --renderer API     draw with Vulkan (the default; on macOS, Metal), Direct3D 12 (Windows), OpenGL or software this run, over the Resources tab's
  --ae               start with auto exposure on (and keep it on: it is saved like the panel's AE button)
  --settings         start with the settings open (their own window, behind the icons)
  --tab NAME         start the settings on a tab: Scene, Input, Backdrop, Wave, Post, Particles, Panel, Resources,
                     Maru-time
  --ui               show the panel even with --test
  --no-save          read the config but never write it
  --no-watchdog      start no watchdog (nagare-watchdog.exe, which starts the app again should it crash)
  --config FILE      use FILE as the config for this run, in place of the usual one
  --firmware DIR     read the firmware in DIR (an RPCS3 folder or a dev_flash) where it lies, with --test too
  --first-start      play the first start's intro this run: the benchmark, the epilepsy warning and the card (with
                     --test too; it saves the benchmark's result unless --no-save)
  --update-fetch URL fetch URL as Software Update fetches its files (HTTPS to GitHub alone, each redirect checked),
                     say what came, and exit

Testing and profiling:
  --test             a repeatable run: a 1280 x 720 window (unless --wallpaper), no panel (unless --ui), every
                     setting at its default (the config is neither read nor written), the particles seeded, autoMusic
                     off, the conditions of the Resources tab ignored, and a clock that moves exactly --test-dt a
                     frame from --test-date, whatever the wall clock does. Frames are drawn as fast as they come,
                     unless --fps caps them.
  --test-date T      the date and time the scene starts at (default 2026-06-15T20:30:00)
  --test-dt S        the seconds each frame moves the clock on (default 1/60)
  --size WxH         the window's size in pixels
  --set KEY=VALUE    sets any numeric setting, by its panel name (glareMode=0, tonemap=2, exposure=1.2)
  --set-at SEC:KEY=VALUE  sets one when the run reaches SEC seconds, as the panel would (renderer=1
                     switches to Vulkan mid-run; sequence=N starts a boot sequence, N its place in the Sequence
                     dropdown, 1 the XMB's start); may be given again
  --shot SEC=FILE    saves the frame drawn when the run reaches SEC seconds as a PNG (the scene, and the
                     panel if it shows, without the overlay); may be given again for more shots
  --dump-wave SEC=FILE
                     saves the wave mesh (raw f32: the CPU program's, or the GPU's when gpuWave built it) when the
                     run reaches SEC; compared CPU-vs-GPU by `cargo xtask wavediff`
  --exit-after SEC   exits once the run reaches SEC seconds (the scene's own clock starts again with the XMB's
                     start played again, after the warning or the intro)
  --report FILE      on exit, writes each stage's CPU time and each pass's GPU time (mean, median, 95th and 99th
                     percentile, worst), and each pass's GPU work a frame as the pipeline statistics count it, as
                     JSON, and prints a summary
  --warmup SEC       the seconds left out of the report at the start (default 1)

Keys: H toggles the panel, the arrows send D-pad steps, dragging shakes the virtual Sixaxis.
Poking the scene (or the desktop, behind the icons) - clicking it quickly, pokesToOpen times - opens the settings;
with logoOnRightClick, right-clicking shows a logo that opens them.
Ctrl+Alt+Shift+W or the tray icon's menu puts the scene behind the desktop icons, or brings it back as a window
(Windows).";

struct Options {
    wallpaper: bool,
    ui: bool,
    max_fps: Option<f64>,
    perf_overlay: u8,
    metering_overlay: bool,
    /// Open the pretended monitor's window at start (extra.rs).
    pretend_monitor: bool,
    ae: bool,
    renderer: Option<Api>,
    /// The arguments as typed, for the window's title, the panel and the overlay.
    args: String,
    test: Option<Test>,
    size: Option<(u32, u32)>,
    /// `--at X,Y`: where the window opens, its top-left corner in the desktop's pixels - on another monitor, for one.
    at: Option<(i32, i32)>,
    sets: Vec<(String, f64)>,
    /// The settings to set as the run reaches a time, soonest first.
    sets_at: Vec<(f64, String, f64)>,
    /// The scene times to save a frame at, with where, soonest first.
    shots: Vec<(f64, std::path::PathBuf)>,
    /// The scene times to dump the wave mesh at (raw f32: the CPU program's, or the GPU's when gpuWave built it), with
    /// where, soonest first - for the raw CPU-vs-GPU comparison (`cargo xtask wavediff`).
    dump_wave: Vec<(f64, std::path::PathBuf)>,
    /// The scene times to dump the particle pool at (raw f32, slot-indexed), with where - the CPU-vs-GPU comparison
    /// for gpuParticles (`cargo xtask wavediff --particles`).
    dump_particles: Vec<(f64, std::path::PathBuf)>,
    exit_after: Option<f64>,
    report: Option<std::path::PathBuf>,
    warmup: f64,
    /// Open the settings at start; the tab to show; whether the config is written.
    settings: bool,
    tab: Option<String>,
    save: bool,
    /// Start the watchdog, unless one runs; the arguments as given, which it starts the app with again.
    watchdog: bool,
    raw_args: Vec<String>,
    /// Play the first start's intro, whatever was seen before.
    first_start: bool,
    /// Windows started the app at sign-in (the `Run` value's flag), or the watchdog or an update started it again:
    /// what the boot sound goes by (boot_sound.rs).
    startup: bool,
    restarted: bool,
    /// --firmware: read the firmware there, in place, whatever the config says - with --test too.
    firmware: Option<std::path::PathBuf>,
}

/// A repeatable run's clock: the date it starts at, and the seconds each frame moves it on.
struct Test {
    date: NaiveDateTime,
    dt: f64,
}

/// The config's keys for the process watches' lists: limitFps's, stopTransition's and stopTransitionUrgent's.
const PROCESS_KEYS: [&str; 3] = ["processesLimit", "processesStop", "processesUrgent"];

/// The process watches' lists as the config keeps them; a config from before them has one list, `processes`, which
/// goes to the watch of the action whenProcessRunning gave it - limiting to limitFps's, pausing or stopping to
/// stopTransitionUrgent's, which stopped for it last - or nowhere, kept as it is, if it did nothing.
fn load_processes(saved: Option<&serde_json::Value>, n: &NativeSettings) -> [String; 3] {
    let text = |v: &serde_json::Value| v.as_str().map(str::to_string);
    let mut lists: [Option<String>; 3] = PROCESS_KEYS.map(|k| saved.and_then(|v| text(&v[k])));
    if lists.iter().all(Option::is_none) {
        if let Some(old) = saved.and_then(|v| text(&v["processes"])).filter(|t| !t.trim().is_empty()) {
            match n.when_process.round() as u8 {
                0 => {}
                1 => lists[0] = Some(old),
                _ => lists[2] = Some(old),
            }
        }
    }
    lists.map(Option::unwrap_or_default)
}

/// The benchmark's maru-chan crosses the screen in this many seconds, a little longer than the benchmark's 10 (half,
/// in the 5 of the short one).
const BENCH_MARU_SEC: f64 = 13.0;
/// The benchmark's scene comes in by the XMB's fade, the background shown again, over these milliseconds: the short
/// run's, then the long one's - nearly the whole of the measuring.
const BENCH_FADE_MS: [f64; 2] = [4500.0, 9000.0];

/// The moment the benchmark draws: midnight on New Year's Day, 2007.
/// The smallest blur the settings' blur draws, in points: what one pass at half the size blurs, however small the
/// radius asked for.
const BLUR_FLOOR: f64 = 3.0;

/// What a click on a card's button does.
#[derive(Clone, Copy, Debug, PartialEq)]
enum CardHit {
    /// Software Update's question: OK (or ×), and No.
    Yes,
    No,
    /// The update card: Install now, Later (or ×), Skip this version, and What's new (or, for a copy that cannot
    /// install, the release page).
    Install,
    Later,
    Skip,
    Notes,
}

/// The update card's version, and the installer's size in bytes once downloaded (None: out, but not to be installed
/// by this copy).
struct UpdateCard {
    version: String,
    size: Option<u64>,
}

/// The installer's glass box (installer/theme, nagare-customize's), which the cards about Software Update show.
const UPDATE_LOGO: &[u8] = include_bytes!("../installer/theme/box-128.png");

/// A card at the top of the scene, in the middle: the installer's box beside a title, words and a row of buttons, the
/// first of them stressed, and a × doing what `close` does. Returns where its buttons and × lie, in the window's
/// pixels at `scale`, for `card_click`, which catches their clicks as the poke tip's × is caught.
fn card(
    ctx: &egui::Context,
    scale: f64,
    logo: Option<&egui::TextureHandle>,
    title: &str,
    body: &str,
    buttons: &[(&str, CardHit)],
    close: CardHit,
) -> Vec<(CardHit, (f64, f64, f64, f64))> {
    let ink = |a: u8| egui::Color32::from_white_alpha(a);
    let rect = |r: egui::Rect| {
        let r = r.expand(3.0);
        (r.min.x as f64 * scale, r.min.y as f64 * scale, r.max.x as f64 * scale, r.max.y as f64 * scale)
    };
    let button = |ui: &mut egui::Ui, text: &str, strong: bool| {
        egui::Frame::new()
            .fill(egui::Color32::from_white_alpha(if strong { 60 } else { 28 }))
            .corner_radius(5.0)
            .inner_margin(egui::Margin::symmetric(14, 5))
            .show(ui, |ui| ui.label(egui::RichText::new(text).size(13.0).color(ink(235))))
            .response
            .rect
    };
    egui::Area::new(egui::Id::unique(title))
        .anchor(egui::Align2::CENTER_TOP, egui::vec2(0.0, 24.0))
        .order(egui::Order::Foreground)
        .interactable(false)
        .show(ctx, |ui| {
            egui::Frame::new()
                .fill(egui::Color32::from_black_alpha(200))
                .corner_radius(8.0)
                .inner_margin(egui::Margin { left: 12, right: 8, top: 8, bottom: 12 })
                .show(ui, |ui| {
                    ui.horizontal_top(|ui| {
                        if let Some(logo) = logo {
                            ui.add(egui::Image::new(logo).fit_to_exact_size(egui::vec2(64.0, 64.0)));
                            ui.add_space(6.0);
                        }
                        ui.vertical(|ui| {
                            ui.set_max_width(430.0);
                            let x = ui
                                .horizontal(|ui| {
                                    ui.label(egui::RichText::new(title).size(14.0).strong().color(ink(240)));
                                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                                        ui.label(egui::RichText::new("×").size(21.0).color(ink(220))).rect
                                    })
                                    .inner
                                })
                                .inner;
                            ui.label(egui::RichText::new(body).size(12.5).color(ink(220)));
                            ui.add_space(6.0);
                            let mut hits = vec![(close, rect(x))];
                            ui.horizontal(|ui| {
                                for (i, (text, hit)) in buttons.iter().enumerate() {
                                    hits.push((*hit, rect(button(ui, text, i == 0))));
                                }
                            });
                            hits
                        })
                        .inner
                    })
                    .inner
                })
                .inner
        })
        .inner
}

/// Software Update: how long into the XMB's start the card asking about it waits, what it says, and the random
/// waits, in seconds: before a run's first check, between checks, and after a check that failed.
const CONSENT_AFTER: f64 = 8.0;
const CONSENT_TEXT: &str = "Nagare checks GitHub for a newer version every day or two and downloads it, then asks you before installing it. Nothing about you or your PC is sent, only the request itself. You can turn this off at any time in the settings, under Software Update.";
const UPDATE_FIRST: (f64, f64) = (60.0, 3600.0);
/// How long the update card's Later puts it away for, in seconds: a few days, so that a PC started every day is not
/// asked every day.
const UPDATE_LATER: f64 = 3.0 * 24.0 * 3600.0;
const UPDATE_EVERY: (f64, f64) = (24.0 * 3600.0, 48.0 * 3600.0);
const UPDATE_RETRY: (f64, f64) = (2.0 * 3600.0, 6.0 * 3600.0);

/// How long into the XMB's start the pokes' tip waits before it shows.
const TIP_AFTER: f64 = 30.0;

/// The first start's notification, pointing at the tray icon, this long into the XMB's start after the card.
const NORB_SEC: f64 = 13.0;
#[cfg(windows)]
const NORB_TITLE: &str = "You have earned a trophy.";
#[cfg(windows)]
const NORB_BUTTON: &str = "Legally-distinct X/O button to dismiss this message";
#[cfg(windows)]
const NORB_TEXT: &str = "Click the Nagare Orb (Norb) in your system tray to ponder your settings.";

fn bench_date() -> NaiveDateTime {
    chrono::NaiveDate::from_ymd_opt(2007, 1, 1).and_then(|d| d.and_hms_opt(0, 0, 0)).expect("a valid date")
}

/// tripleBuffering's Auto: off under TRIPLE_OFF frames a second, on again from TRIPLE_ON.
const TRIPLE_OFF: f64 = 20.0;
const TRIPLE_ON: f64 = 30.0;

/// How often the display drivers are looked at, and how often a scene fallen back from its renderer tries it again.
const DRIVERS_EVERY: f64 = 10.0;
const RETRY_EVERY: f64 = 300.0;

/// Whether NAGARE_FAIL=lostonce has lost its device.
static LOST_ONCE: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// RETRY_EVERY, or NAGARE_RETRY_SEC's seconds, to try the renderer's return sooner.
fn retry_every() -> f64 {
    std::env::var("NAGARE_RETRY_SEC").ok().and_then(|v| v.parse().ok()).unwrap_or(RETRY_EVERY)
}

/// What the benchmark's result says: at the first start, what it reached and the cap that chose; after it (`short`),
/// only what changed - the renderer got back, if it was, and the frame cap: `old` before, Auto's `cap` now, unless the
/// cap was chosen by hand (`auto` false).
/// `software`, under the software renderer, is what was decided for it (`software_decisions`), said after the cap.
fn describe_benchmark(fps: f64, cap: f64, short: bool, old: Option<f64>, auto: bool, recovered: Option<&str>, software: Option<&str>) -> String {
    if !short {
        let more = software.map(|s| format!("\n{s}")).unwrap_or_default();
        return format!("Reached {fps:.0} FPS, uncapped.\nNagare will draw at up to {cap:.0} FPS.{more}\n\nYou can change the cap any time in Settings, under Frame rate.");
    }
    let mut lines = vec![format!("Reached {fps:.0} FPS, uncapped.")];
    lines.extend(recovered.map(str::to_string));
    if let Some(s) = software {
        lines.push(s.to_string());
    }
    lines.push(match (auto, old) {
        (true, Some(o)) if (o - cap).abs() < 0.5 => format!("Frame rate cap unchanged: {cap:.0} FPS."),
        (true, Some(o)) => format!("Frame rate cap: {cap:.0} FPS, was {o:.0}."),
        (true, None) => format!("Frame rate cap: {cap:.0} FPS."),
        (false, Some(o)) => format!("Your frame rate cap of {o:.0} FPS is kept; Auto would pick {cap:.0}."),
        (false, None) => format!("No frame rate cap, as you set it; Auto would pick {cap:.0}."),
    });
    lines.join("\n")
}

/// What the software renderer (Nagare's own, on the CPU) does not draw, and the value each is held at while it draws:
/// the panel marks them, their values kept for the other renderers.
pub const SOFTWARE_UNDRAWN: &[(&str, f64)] = &[
    // HDR's surface and its preview, and the pretended display, are Vulkan's.
    ("hdrOutput", 0.0),
    ("fourthWallHdrPreview", 0.0),
    ("fourthWallDisplayWidth", 0.0),
    ("fourthWallDisplayHeight", 0.0),
    // maru-chan is drawn plainly: no supersampled tile, motion blur, scene light or reflection.
    ("maruSupersample", 1.0),
    ("maruMotionBlur", 0.0),
    ("maruSceneLight", 0.0),
    ("maruReflection", 0.0),
    // The disco ball at one sample a pixel.
    ("discoBallSupersample", 1.0),
    // The passes over the finished frame, and supersampling: the frame is stretched straight into the window.
    ("antiAlias", 0.0),
    ("sharpen", 0.0),
    ("supersample", 1.0),
    // The panel's blur, and the settings window's materials, which need a surface with alpha: both over a plain
    // background instead.
    ("blurEnabled", 0.0),
    ("windowBackdrop", 0.0),
    // The other monitors' scenes, and the GPU's own wave and particles.
    ("monitors", 0.0),
    ("gpuWave", 0.0),
    ("gpuParticles", 0.0),
    ("tripleBuffering", 0.0),
    ("tripleBufferingMusicOff", 0.0),
];

/// How long the software renderer's CPU share is measured over before its cap moves (`govern_software`).
const SOFT_WINDOW_SEC: f64 = 2.0;

/// The render scale the software renderer draws at most, under softwareLite.
const SOFTWARE_SCALE: f64 = 0.5;
/// The settings window's background under the software renderer, which has no blur or material behind it: 0RGB.
const SOFT_WINDOW_BACKGROUND: u32 = 0x00_1c_1c_22;

/// The scene's size against the window's, renderScale held to its range.
fn render_scale(n: &NativeSettings) -> f64 {
    n.render_scale.clamp(0.25, 1.0)
}

/// `width` x `height` at `scale`, at least a pixel each way.
fn scaled(width: i32, height: i32, scale: f64) -> (i32, i32) {
    if scale >= 1.0 {
        return (width, height);
    }
    (((width as f64 * scale).round() as i32).max(1), ((height as f64 * scale).round() as i32).max(1))
}

// The frame cap when the config keeps none.
const DEFAULT_FPS: f64 = 60.0;
// How often the config is compared with what was last saved, and saved if it differs.
const SAVE_EVERY_SEC: f64 = 0.5;
// The gear right-clicking shows: its size in logical pixels, its gap from the pointer, and how long it stays.
const GEAR_SIZE: f64 = 40.0;
const GEAR_GAP: f64 = 4.0;
const GEAR_SEC: f64 = 5.0;
// The logo shows in it, at the size it is drawn at on a display of up to three times the usual density.
const GEAR_LOGO: u32 = 128;
// Poking: the longest gap between two clicks that still counts them together, how long the hint stays after the
// last, and how many pokes before it shows.
const POKE_GAP: f64 = 0.8;
const POKE_HINT_SEC: f64 = 1.5;
const POKE_HINT_FROM: u32 = 3;

/// Clicks on the scene counted towards opening the settings: how many in a row, when the last was, and where, in the
/// scene window's pixels, for the hint; where the run's first was, which the rest must land near; and how far the last
/// one bounces the camera.
#[derive(Default)]
struct Poke {
    count: u32,
    last: f64,
    at: (f64, f64),
    from: (f64, f64),
    bounce: f64,
}

/// How frames are paced. Without a cap, each waits for the display's next refresh. With one that divides the refresh
/// rate (60 on a 240 Hz display), each waits for that many refreshes, which keeps every frame the same length. Any
/// other cap is kept by a timer, vsync off: a deadline a period after the last one, slept towards and then spun for.
enum Pacing {
    Vsync { hz: Option<f64> },
    Divided { every: u32, hz: f64 },
    Timer { period: f64, next: Option<Instant> },
    /// A test's frames, as fast as they come.
    Free,
}

impl Pacing {
    fn divided_every(&self) -> Option<u32> {
        match self {
            Pacing::Divided { every, .. } => Some(*every),
            _ => None,
        }
    }

    fn describe(&self) -> String {
        match self {
            Pacing::Free => "none, vsync off (test)".to_string(),
            Pacing::Vsync { hz: Some(hz) } => format!("vsync, every refresh of {hz:.0} Hz"),
            Pacing::Vsync { hz: None } => "vsync, every refresh".to_string(),
            Pacing::Divided { every, hz } => format!("vsync, every {every} refreshes of {hz:.0} Hz ({:.1} fps)", hz / *every as f64),
            Pacing::Timer { period, .. } => format!("timer, {:.1} fps, vsync off", 1.0 / period),
        }
    }
}

/// Sleeps until `deadline`: the system's sleep for all but the last 1.5 ms, which it may overshoot, then a spin.
fn sleep_until(deadline: Instant) {
    let mut spun = Duration::ZERO;
    loop {
        let now = Instant::now();
        if now >= deadline {
            break;
        }
        let rest = deadline - now;
        if rest > SPIN_MARGIN + Duration::from_micros(100) {
            std::thread::sleep(rest - SPIN_MARGIN);
        } else {
            std::thread::yield_now();
            spun += now.elapsed();
        }
    }
    SPUN_NS.fetch_add(spun.as_nanos() as u64, std::sync::atomic::Ordering::Relaxed);
}

/// Where the backdrop's sun is, on the screen's 0..1 from the bottom left, at the moment the backdrop shows: the small
/// glow back_colours0 sends round an ellipse once a day (docs/background/program.md), at angle (`_DayTime` - 600) pi /
/// 1200 - up the left in the morning, over the top at 1200, down the right in the evening, below the screen at night.
/// The day's clock is worked out as the backdrop's, whatever the backdrop draws (the music's draws no sun).
fn backdrop_sun(s: &WaveSettings, date: &NaiveDateTime) -> [f32; 2] {
    let c = backdrop::uniforms(s, date, 0).day_time;
    let theta = (c - 600.0) * std::f64::consts::PI / 1200.0;
    [(0.5 - 0.8 * theta.cos()) as f32, (0.99 * theta.sin()) as f32]
}

/// How far before a deadline `sleep_until` stops sleeping and spins: std's sleep is a high-resolution waitable timer on
/// Windows, which woke at most about 0.6 ms late here whatever the system timer resolution (measured 2026-10-28, the
/// resolution at its coarsest 15.6 ms); the spin covers that. It was 1.5 ms, spinning from 2 ms out.
const SPIN_MARGIN: Duration = Duration::from_micros(800);

/// How long `sleep_until` has spun since the overlay last took it, in nanoseconds.
static SPUN_NS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// The system's timer resolution now, and its finest, in milliseconds (NtQueryTimerResolution); None elsewhere.
#[cfg(windows)]
fn timer_resolution() -> Option<(f64, f64)> {
    #[link(name = "ntdll", kind = "raw-dylib")]
    extern "system" {
        fn NtQueryTimerResolution(coarsest: *mut u32, finest: *mut u32, current: *mut u32) -> i32;
    }
    let (mut coarsest, mut finest, mut current) = (0u32, 0u32, 0u32);
    let status = unsafe { NtQueryTimerResolution(&mut coarsest, &mut finest, &mut current) };
    (status >= 0).then(|| (f64::from(current) / 1e4, f64::from(finest) / 1e4))
}

#[cfg(not(windows))]
fn timer_resolution() -> Option<(f64, f64)> {
    None
}

/// The gear right-clicking shows, at the pointer's top left, where the desktop's own menu does not open: where it was
/// asked for, in the scene's window's pixels and on the screen, and when.
struct Gear {
    x: f64,
    y: f64,
    #[cfg_attr(not(windows), allow(dead_code))]
    screen: Option<(i32, i32)>,
    at: f64,
}

impl Gear {
    /// Its square, in the window's pixels: its bottom right corner just above and left of the pointer.
    fn rect(&self, scale: f64) -> (f64, f64, f64) {
        let size = GEAR_SIZE * scale;
        let x1 = (self.x - GEAR_GAP * scale).max(size);
        let y1 = (self.y - GEAR_GAP * scale).max(size);
        (x1 - size, y1 - size, size)
    }

    fn hit(&self, x: f64, y: f64, scale: f64) -> bool {
        let (x0, y0, size) = self.rect(scale);
        x >= x0 && y >= y0 && x < x0 + size && y < y0 + size
    }
}

/// What the boot logo's scene is made of: the firmware's scene (its place), the image's write time, the alignment.
type BootLogoKey = (usize, Option<std::time::SystemTime>, nagare_scene::raf::Align);

/// Where a button went down: in the window's pixels, and on the screen when it was read off the desktop.
type Press = (f64, f64, Option<(i32, i32)>);

/// The PNG's pixels, as egui takes them.
fn decode_png(bytes: &[u8]) -> Option<egui::ColorImage> {
    let mut decoder = png::Decoder::new(std::io::Cursor::new(bytes));
    decoder.set_transformations(png::Transformations::normalize_to_color8() | png::Transformations::ALPHA);
    let mut reader = decoder.read_info().ok()?;
    let mut buf = vec![0; reader.output_buffer_size()?];
    let info = reader.next_frame(&mut buf).ok()?;
    (info.color_type == png::ColorType::Rgba).then(|| {
        egui::ColorImage::from_rgba_unmultiplied([info.width as usize, info.height as usize], &buf[..info.buffer_size()])
    })
}

/// Saves the window's frame as drawn so far (the back buffer) as an opaque PNG.
/// Writes a wave mesh (a flat `f32` array, position then normal per vertex) as raw little-endian f32 bytes, for the
/// raw CPU-vs-GPU comparison `cargo xtask wavediff` reads back.
fn dump_wave_mesh(mesh: &[f32], path: &std::path::Path) -> Result<(), String> {
    let mut bytes = Vec::with_capacity(mesh.len() * 4);
    for f in mesh {
        bytes.extend_from_slice(&f.to_le_bytes());
    }
    std::fs::write(path, bytes).map_err(|e| format!("{}: {e}", path.display()))
}

fn screenshot(gl: &glow::Context, width: i32, height: i32, path: &std::path::Path) -> Result<(), String> {
    let (w, h) = (width.max(0) as usize, height.max(0) as usize);
    let mut pixels = vec![0u8; w * h * 4];
    unsafe {
        gl.bind_framebuffer(glow::FRAMEBUFFER, None);
        gl.read_buffer(glow::BACK);
        gl.pixel_store_i32(glow::PACK_ALIGNMENT, 1);
        gl.read_pixels(0, 0, width, height, glow::RGBA, glow::UNSIGNED_BYTE, glow::PixelPackData::Slice(Some(&mut pixels)));
    }
    // GL's rows run from the bottom up.
    let mut image = Vec::with_capacity(pixels.len());
    for row in pixels.chunks_exact(w * 4).rev() {
        image.extend(row.as_chunks::<4>().0.iter().flat_map(|p| [p[0], p[1], p[2], 255]));
    }
    write_png(path, w as u32, h as u32, &image)
}

/// The frame cap as the config keeps it: the rate, or 0 for none.
fn fps_json(fps: Option<f64>) -> serde_json::Value {
    serde_json::Value::from(fps.unwrap_or(0.0))
}

/// Puts the config's own renderer back into `value`, the config to save, while --renderer overrides it.
fn keep_renderer(value: &mut serde_json::Value, saved: &Option<serde_json::Value>) {
    let Some(saved) = saved else { return };
    let Some(changed) = value["native"]["changed"].as_object_mut() else { return };
    if saved.is_null() {
        changed.remove("renderer");
    } else {
        changed.insert("renderer".to_string(), saved.clone());
    }
}

/// What the app is doing for other programs, by the Resources tab's conditions.
#[derive(Clone, Copy, PartialEq, Debug)]
enum Activity {
    Running,
    /// Nothing drawn, the last frame held.
    Paused,
    /// Playing stopTransition, or stopTransitionUrgent when `urgent` (0 the game launch, 1 the background fade), since a
    /// moment on the wall clock; `memory` when it is for the GPU's memory.
    Stopping { since: f64, how: u8, memory: bool, urgent: bool },
    /// The context dropped and the GPU's memory freed; `memory` when it was for the GPU's memory.
    Stopped { memory: bool },
}

/// The strongest action the conditions ask for, why, whether it is for the GPU's memory, and whether it is urgent (the
/// GPU's memory, a listed program), which stopTransitionUrgent stops for.
struct Want {
    action: u8,
    why: String,
    memory: bool,
    urgent: bool,
}

/// The graphics API the scene is drawn with.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Api {
    OpenGl,
    Vulkan,
    /// Nagare's own renderer, on the CPU, with no graphics device (softgfx.rs).
    Software,
    /// The Vulkan renderer through Direct3D 12 (Windows): DXGI's swapchain, which takes HDR on any display Windows runs
    /// in HDR, where a Vulkan driver may offer it only on the displays it drives.
    D3d12,
}

impl Api {
    /// The renderers in the order they are tried: the one asked for first, then these.
    const ORDER: [Api; 4] = [Api::Vulkan, Api::D3d12, Api::OpenGl, Api::Software];

    /// The Resources tab's renderer setting.
    fn from_setting(value: f64) -> Api {
        match value.round() as i32 {
            1 => Api::Vulkan,
            2 => Api::Software,
            3 if cfg!(windows) => Api::D3d12,
            3 => Api::Vulkan,
            _ => Api::OpenGl,
        }
    }

    fn setting(self) -> f64 {
        match self {
            Api::OpenGl => 0.0,
            Api::Vulkan => 1.0,
            Api::Software => 2.0,
            Api::D3d12 => 3.0,
        }
    }

    fn name(self) -> &'static str {
        match self {
            Api::OpenGl => "OpenGL",
            Api::Vulkan => "Vulkan",
            Api::Software => "software rendering",
            Api::D3d12 => "Direct3D 12",
        }
    }

    /// NAGARE_FAIL's name for it.
    fn id(self) -> &'static str {
        match self {
            Api::OpenGl => "opengl",
            Api::Vulkan => "vulkan",
            Api::Software => "software",
            Api::D3d12 => "d3d12",
        }
    }

    /// Whether this platform has it: Direct3D 12 is Windows'.
    fn available(self) -> bool {
        self != Api::D3d12 || cfg!(windows)
    }

    /// wgpu's backend, for the two renderers that are wgpu's.
    fn backend(self) -> Option<vk::Backend> {
        match self {
            Api::Vulkan => Some(vk::Backend::Vulkan),
            Api::D3d12 => Some(vk::Backend::D3d12),
            Api::OpenGl | Api::Software => None,
        }
    }

    /// The renderer that takes over when this one stops working: the next in ORDER that this platform has.
    fn next(self) -> Api {
        let at = Api::ORDER.iter().position(|&a| a == self).unwrap_or(0);
        Api::ORDER[at + 1..].iter().copied().find(|a| a.available()).unwrap_or(Api::Software)
    }
}

/// Whether NAGARE_FAIL names `what`, which then fails on purpose: a renderer, spline.elf on the GPU (gpuwave), the
/// Vulkan device two seconds in (lost), or the whole app three seconds in (panic, for the watchdog).
fn forced_failure(what: &str) -> bool {
    let what = what.split_whitespace().next().unwrap_or(what).to_ascii_lowercase();
    std::env::var("NAGARE_FAIL").is_ok_and(|v| v.to_ascii_lowercase().split(',').any(|f| f.trim() == what))
}

/// `NAGARE_STOP=SEC[,SEC...]`: scene seconds at each of which the scene stops as the GPU's memory running out stops
/// it (the renderer dropped, the simulations kept) and comes back in the same tick, through resumeTransition: to test,
/// headlessly and to the frame under --test, what has to cross that, the particle pool the GPU ran, say. How long a
/// real stop lasts changes nothing of that. Unset: none.
fn forced_stops() -> Vec<f64> {
    let mut at: Vec<f64> = std::env::var("NAGARE_STOP").map(|v| v.split(',').filter_map(|s| s.trim().parse().ok()).collect()).unwrap_or_default();
    at.sort_by(f64::total_cmp);
    at
}

/// A panic's message, from its payload.
fn panic_message(payload: &(dyn std::any::Any + Send)) -> String {
    payload
        .downcast_ref::<&str>()
        .map(|s| s.to_string())
        .or_else(|| payload.downcast_ref::<String>().cloned())
        .unwrap_or_else(|| "a panic".to_string())
}

/// The OpenGL renderer: the window's configuration, surface and context, egui's painters - the panel's and the
/// overlay's - and the layers.
struct GlBack {
    config: glutin::config::Config,
    surface: Surface<WindowSurface>,
    context: PossiblyCurrentContext,
    gl: Arc<glow::Context>,
    egui: egui_glow::EguiGlow,
    overlay: egui_glow::Painter,
    spline: SplineLayer,
    particles: ParticlesLayer,
    blur: Blur,
    sharpen: sharpen::Sharpen,
    fxaa: antialias::Fxaa,
    upscale: antialias::Upscale,
    maru: maru::MaruGl,
    disco: disco::DiscoGl,
    sun: sunglint::SunGl,
    /// The boot logo's program and textures, made the first time it plays.
    logo: Option<bootlogo::BootLogo>,
}

/// What draws into the scene's window.
enum Back {
    Gl(Box<GlBack>),
    Vk(Box<vk::VkGfx>),
    /// The software renderer: Nagare's own, on the CPU, with no graphics device (softgfx.rs).
    Soft(Box<softgfx::SoftBack>),
}

/// The window and everything that draws into it, made once the event loop runs. The renderer goes before the window.
struct Gfx {
    back: Back,
    /// The API it draws with.
    kind: Api,
    window: Window,
    gear: Option<egui::TextureHandle>,
    /// The installer's glass box, which the cards about Software Update show.
    update_logo: Option<egui::TextureHandle>,
    perf: Perf,
    api: String,
    /// The API's own description, which `api` adds where the wave is built to.
    api_base: String,
    renderer: String,
}

/// A scene window behind the icons that a new renderer's window is replacing: kept up, its last frame in it and its
/// renderer idle, until the new one has drawn its first frame - otherwise the desktop's own wallpaper would show for
/// the second or two a renderer takes to start - or RETIRE_AFTER has gone by.
#[cfg(windows)]
struct Retiring {
    gfx: Gfx,
    wallpaper: wallpaper::Wallpaper,
    since: Instant,
}

/// The longest a retiring window waits for the new one: a new renderer that never draws (a stop, a locked session)
/// must not leave the old scene standing still behind the icons.
#[cfg(windows)]
const RETIRE_AFTER: Duration = Duration::from_secs(10);

/// What a stop keeps while the renderer is dropped: the window, and under OpenGL its configuration and surface.
struct Stash {
    window: Window,
    gl: Option<(glutin::config::Config, Surface<WindowSurface>)>,
}

/// A frame's clock and what the scene hands the renderer, whichever API draws.
struct FrameAt {
    /// The scene's clock: seconds since its start, which the XMB's start played again starts over.
    now: f64,
    /// The app's: seconds since the run began, which the interface goes by.
    wall: f64,
    dt: f64,
    date: NaiveDateTime,
    fade: Option<scene::Sent>,
    gamma: f64,
    moment: backdrop::Moment,
    width: i32,
    height: i32,
    scale: f64,
    /// The frame's HDR look, if any (hdr.rs): a real HDR surface, or a preview of one.
    hdr: Option<hdr::Hdr>,
}

struct App {
    /// The display the scene window is on, as Windows reports it (display.rs): read as each renderer is made.
    display: Option<display::Display>,
    /// Why HDR output, asked for, is not drawn though Windows runs the display in HDR (`finish_gfx`), for the panel.
    hdr_unmet: Option<&'static str>,
    /// Whether HDR output was asked for when last looked at, so that a change makes the window again; None until then.
    hdr_wanted: Option<bool>,
    /// shaderChecks as the renderer drawing was made with it.
    shader_checks: bool,
    /// The metering overlay (metering.rs): its switch, its last snapshot of AE's stages and its history.
    metering: metering::Metering,
    options: Options,
    gfx: Option<Gfx>,
    /// The wave, the renderer's fade and the particles, which outlive the renderer; made beside the window.
    sim: Later<Sim>,
    scene: Scene,
    particle_settings: ParticleSettings,
    wave_settings: WaveSettings,
    native_settings: NativeSettings,
    themes: SceneThemes,
    panel: Panel,
    input: XmbInput,
    /// The config as last saved or loaded, when it was last compared, and how that went, for the panel.
    config_saved: String,
    config_checked: f64,
    config_status: String,
    /// Whether this copy is installed and starts with Windows, read again every 2 s while the settings show.
    autostart: autostart::State,
    autostart_checked: f64,
    config_writer: config::Writer,
    time_override: Option<NaiveDateTime>,
    /// The frame cap in force, where it came from, and the one the config keeps: --fps sets the first for the run
    /// without touching the last; the panel sets both.
    max_fps: Option<f64>,
    fps_source: &'static str,
    saved_fps: Option<f64>,
    /// The software renderer's caps (`govern_software`): the one in force, its CPU share's, the window being measured
    /// (when, the process's CPU seconds, the frames), the share last measured, and why, for the panel.
    soft_cap: Option<f64>,
    soft_share_cap: Option<f64>,
    soft_sample: Option<(Instant, f64, u64)>,
    soft_share: Option<f64>,
    soft_warm: bool,
    soft_why: String,
    /// Whether the settings show over a scene the software renderer holds below softwareSettingsFps: the frames then
    /// come at that rate and the scene is drawn at its own (`soft_scene_due`), the clock gathered since it last was.
    soft_panel: bool,
    soft_scene_dt: f64,
    pacing: Pacing,
    /// The frame wait's spin a frame, eased, for the overlay.
    spin_ms: f64,
    start: Instant,
    /// Frames begun, which a test's clock counts in.
    frames: u64,
    /// Asked to exit once the frame is out: --exit-after reached.
    exit: bool,
    last: Option<f64>,
    /// When the last frame began by the wall clock, which a test's frames are timed by.
    wall_last: Option<Instant>,
    time: f64,
    fps: f64,
    /// The frame rate as the grain's shutter reads it: smoothed over grainShutterSmooth (shutter_rate).
    shutter_fps: f64,
    steps: (u64, u64),
    ui_visible: bool,
    cursor: (f64, f64),
    gear: Option<Gear>,
    poke: Poke,
    /// Where the right button went down, in the window's pixels and on the screen: the gear shows there once it comes
    /// up. And, behind the icons, a left press the gear took, which the drag it would start leaves alone.
    right_press: Option<Press>,
    #[cfg(windows)]
    left_taken: bool,
    /// The settings window, how many have been opened, and a request to open one (near a point on the screen) or close
    /// it, which waits for the event loop.
    settings_window: Option<SettingsWindow>,
    /// The other monitors' windows and the pretended one (extra.rs), and whether the pretended one is wanted.
    extras: Vec<extra::Extra>,
    pretend: bool,
    /// Whether drawing is paused because no one can see the scene (the session locked, or its display off).
    #[cfg_attr(not(windows), allow(dead_code))]
    paused: bool,
    /// Whether a frame of the scene has been put on the screen yet; until one has, while no one can see it - the
    /// session locked as Nagare started in it - the window shows black (`darkness`) and nothing else begins.
    seen: bool,
    #[cfg_attr(not(windows), allow(dead_code))]
    darkened: bool,
    settings_count: u64,
    settings_request: Option<Option<(i32, i32)>>,
    close_settings: bool,
    /// The media sessions, once autoMusic has asked for them; until when the music scene they started holds; and what
    /// the panel says of them.
    media: Option<MediaWatch>,
    music_until: f64,
    media_text: String,
    /// Listening to the output while the music holds the scene, what the scene makes of it, and the line saying so.
    audio: Option<audio::AudioWatch>,
    audio_response: audio::Response,
    audio_text: String,
    /// What the overlay's steamboat and table show of it, while the watch is there and the overlay shows them.
    audio_mood: Option<audio::Mood>,
    overlay_music: bool,
    /// The panel's maru-time: Nagare-maru in the perf overlay, at every level; kept in the config.
    maru_time: bool,
    /// The epilepsy warning, how it shows this frame, and whether it has ever been shown (kept in the config); and the
    /// XMB's start to begin on the next frame, the warning before it gone.
    warning: warning::Warning,
    warning_look: Option<warning::Look>,
    warning_seen: bool,
    restart_start: bool,
    /// The simulations made ahead for the scene's next start over (`restart_scene`), while one is coming.
    spare_sim: Option<Later<Sim>>,
    /// The app's clock when the scene last started over: the scene's clock is the app's less this. In a test, the
    /// frame it started over on.
    epoch: f64,
    epoch_frame: u64,
    /// The boot sound readied, until its cue: the XMB's start begun with nothing over it (boot_sound.rs).
    boot_sound: Option<boot_sound::Cue>,
    /// The user's own firmware (firmware.rs), which the renderers draw from while its settings ask.
    firmware: firmware::Firmware,
    /// What the interface's sounds last saw: the settings showing, the firmware's notice and the update's.
    sounded: (bool, u8, u8),
    /// The first start's intro (the benchmark, the card), made at the first frame; whether the card is to play at
    /// this start, and whether it has ever played (kept in the config).
    intro: Option<intro::Intro>,
    intro_card: bool,
    /// The tip on the scene saying how many pokes open the settings, TIP_AFTER into the XMB's start, until its × puts
    /// it away for good, or the pokes open the settings (the config keeps `pokeTipDismissed`); where its × was last
    /// laid out, in the window's pixels; and when the XMB's start last began.
    poke_tip: bool,
    tip_close: Option<(f64, f64, f64, f64)>,
    xmb_at: f64,
    /// NAGARE_STOP's stops still to come, in scene seconds, soonest first.
    forced_stops: Vec<f64>,
    /// Software Update (update.rs): the updater; whether the user has agreed to its checks (None until asked, by the
    /// card on the scene), whether it checks by itself, when it next does (seconds since 1970, kept in the config),
    /// whether the last finished check has set that, and where the card's buttons were laid out (true for OK and ×).
    updater: update::Updater,
    update_consent: Option<bool>,
    update_auto: bool,
    /// The Network settings as the panel edits them; what requests follow is the last committed (net::follow).
    network: net::Network,
    update_next: f64,
    update_scheduled: bool,
    update_tidied: bool,
    /// NAGARE_UPDATE_NOW=force: the run's first check is a forced one, as the panel's Reinstall makes.
    update_force_first: bool,
    /// The cards on the scene - Software Update's question, and the update ready to install - and where their buttons
    /// were last laid out, in the window's pixels; the version whose card Later put away, and until when (unix
    /// seconds); and the version Skip this version passed over. Both kept in the config.
    card_hits: Vec<(CardHit, (f64, f64, f64, f64))>,
    update_later: Option<(String, f64)>,
    update_skip: Option<String>,
    /// The version the tray's notification has told of: once a version, kept in the config (Windows' tray only).
    #[cfg_attr(not(windows), allow(dead_code))]
    update_notified: Option<String>,
    /// The poke shield (shield.rs) while it has a part to play, and on which window: the settings window's (true) or
    /// the scene's own, with the panel; and whether the pokes just asked for the settings window, which takes the
    /// shield as it opens. Where the pointer lies in the settings window, in its pixels.
    shield: Option<(bool, shield::Shield)>,
    shield_pending: bool,
    settings_cursor: (f64, f64),
    intro_seen: bool,
    /// The first start: nothing saved yet, or --first-start. Read on Windows alone, where the windows are minimized.
    #[cfg_attr(not(windows), allow(dead_code))]
    first_ever: bool,
    /// The first start's word on the tray icon, NORB_SEC after the XMB's start that follows the card: whether it is
    /// still to come, and when it is due.
    norb_due: bool,
    norb_at: Option<f64>,
    /// What the benchmark found under which drivers (`machine.json`), and the frame cap following it, as the panel's
    /// Auto chooses.
    machine: machine::Machine,
    fps_auto: bool,
    /// The refresh rate of the monitor the window is on, as the pacing last found it.
    refresh_hz: Option<f64>,
    /// Getting back to the best renderer: when the drivers were last looked at, when the scene last drew as the
    /// Resources tab asks (its renderer, and its wave on the GPU) and when that was last tried again; a try asked for,
    /// with whether the drivers changed; and what the try brought back, which the benchmark's result says.
    drivers_checked: f64,
    best_at: Option<f64>,
    /// The scene's clock this frame, for what is worked out from it outside the frame's own steps.
    frame_now: f64,
    /// Whether the benchmark's own scene showed last frame.
    bench_shown: bool,
    /// Season Pass: the backdrop's tour of the months, and what the panel says of it.
    season_pass: scene::SeasonPass,
    season_text: String,
    season_month: Option<u32>,
    retried_at: f64,
    recover: Option<bool>,
    recovered: Option<String>,
    /// The settings as this frame draws with them: the panel's, with what the software renderer leaves out held off
    /// (softwareLite) - and those settings' names, which the panel marks.
    drawn: NativeSettings,
    held: Vec<&'static str>,
    /// The scene started over (`restart_scene`): the renderer's own state that runs on with it - the backdrop's eases,
    /// auto exposure - to start again on its next frame, as at the app's start.
    restart_render: bool,
    /// The boot logo, raf.sprx playing the firmware's coldboot.raf over the XMB's start (raf.rs): the start it plays
    /// over, on the scene's clock, and the player while it has anything left to show.
    boot_logo: Option<(f64, Option<nagare_scene::raf::Player>)>,
    /// The boot logo as played: the firmware's scene moved to bootLogoAlign and, with bootLogoImage Yours, the user's
    /// image in its place (`raf::customised`); built again when the firmware, the image or the settings change.
    boot_logo_custom: Option<(BootLogoKey, Arc<nagare_scene::raf::Raf>)>,
    /// Scene's Boot logo: the file picker while it is open, and the line the panel shows of the image.
    boot_image_pick: Option<std::sync::mpsc::Receiver<Option<std::path::PathBuf>>>,
    boot_image_text: String,
    /// Maru-chan, the boat in the scene, and what the music's listening gives it.
    maru_chan: maru::Maru,
    maru_heard: maru::Heard,
    /// The lanterns adrift on the wave (lantern.rs), drawn in maru-chan's pass.
    lanterns: lantern::Lanterns,
    /// The disco ball, which heavy bass brings down.
    disco: disco::Disco,
    /// The sun's glint on the wave this frame, if any (sunglint.rs); the sun eased as the backdrop is, for it; its
    /// star glints on the wave; and what lights the wave through its own shading this frame (wavelight.rs).
    sun_glint: Option<sunglint::SunGlint>,
    sun_ease: sunglint::SunEase,
    stars: sunglint::Stars,
    /// The clouds before the sun this frame (sunClouds): a clear sky with the sun down.
    clouds: sunglint::Clouds,
    wave_light: wavelight::WaveLight,
    music_on: bool,
    /// Publishes Nagare's live state to a memory-mapped file so other programs can read what it is showing and doing
    /// (aegis-nagare for lock-screen continuity, a shell mod for taskbar reactions). None under --test or when off.
    state_pub: Option<state_publish::Publisher>,
    /// The published state, kept and updated in place so publishing allocates nothing per frame (the palette and theme
    /// buffers are reused, rewritten only when they change).
    published: state::State,
    /// The desktop's mouse as last read, while the scene is the wallpaper: the buttons, and whether it was over the
    /// desktop.
    #[cfg(windows)]
    desktop: (bool, bool, bool),
    #[cfg(windows)]
    wallpaper: Option<wallpaper::Wallpaper>,
    #[cfg(windows)]
    tray: Option<tray::Tray>,
    /// The window, and under OpenGL its configuration and surface, kept while the scene is stopped and its renderer
    /// dropped.
    stash: Option<Stash>,
    /// The window behind the icons a new renderer's is replacing, until that one has drawn (`retire`).
    #[cfg(windows)]
    retiring: Option<Retiring>,
    /// The API drawing, or to draw; the one the Resources tab last asked for (--renderer goes over it at launch); why
    /// it is not the one asked for, if it is not; and a count of the renderers made, for the panel's textures.
    api: Api,
    api_setting: Api,
    api_note: String,
    generation: u64,
    /// The config's own renderer (null for none), while --renderer overrides it.
    renderer_saved: Option<serde_json::Value>,
    /// What became of the watchdog, which a thread of its own looks for and starts.
    watchdog: Arc<std::sync::Mutex<String>>,
    /// Under Vulkan, the deadline the last frame of a divided rate was held to.
    vk_next: Option<Instant>,
    /// The GPU's device, made on a thread as the app starts, for the first window under Vulkan.
    vk_prepared: Option<std::thread::JoinHandle<Result<vk::Prepared, String>>>,
    /// Where a window made again for another API goes, and its size: the old one's.
    place: Option<(winit::dpi::PhysicalPosition<i32>, winit::dpi::PhysicalSize<u32>)>,
    /// Where the window was, while a stop has it shrunk and hidden.
    #[cfg(windows)]
    shrunk: Option<windows_sys::Win32::Foundation::RECT>,
    /// What the app does for other programs (the Resources tab): the watcher, where the app stands, the frame rate it
    /// limits the scene to, the background it hides for a fade, a fade to start from black, the GPU's name (kept while
    /// its context is dropped), the programs to look for, and what the panel and the overlay say of it.
    neighbour: Option<neighbour::Watch>,
    /// The screen recorder seen running, which puts the panel in streamer mode.
    recorder: Option<String>,
    activity: Activity,
    limit: Option<f64>,
    neighbour_hidden: bool,
    snap_black: bool,
    /// Whether the scene draws frame after frame, as about_to_wait last found: each frame then asks for the next.
    drawing: bool,
    /// The scene coming in by the XMB's own fade, the background hidden and shown again - the benchmark's, or the start's
    /// with startTransition's Background fade: over how many milliseconds (the benchmark's BENCH_FADE_MS, short or long,
    /// or backgroundFadeMs), and whether the black it starts from has been sent.
    bench_fade: Option<(f64, bool)>,
    renderer: String,
    processes: [String; 3],
    process_lists: [Vec<String>; 3],
    /// The programs of each list running now, for the panel.
    process_running: [Vec<String>; 3],
    resources: Vec<String>,
    /// Under Vulkan, the frames the display may queue: 2 (triple buffering) or 1, as tripleBuffering asks.
    frame_latency: u32,
    /// The same, as the overlay's table has them: a label and its value.
    resource_rows: Vec<(&'static str, String)>,
    /// Where the threads run (`cpu.rs`): the CPU, the choice last applied and what it came to, and what the threads did.
    cpu_topology: cpu::Topology,
    cpu_choice: Option<cpu::Choice>,
    cpu_applied: cpu::Applied,
    cpu_watch: cpu::Watch,
}

impl App {
    fn new(options: Options) -> Self {
        let mut scene = Scene::default();
        let mut particle_settings = ParticleSettings::default();
        let mut wave_settings = WaveSettings::default();
        let mut native_settings = NativeSettings::default();
        let mut themes = SceneThemes::new();
        let mut panel = Panel::new(
            &particle_settings,
            &wave_settings,
            &native_settings,
            &scene,
            [themes.lockable(0), themes.lockable(1)],
        );
        // The config's scene comes first, so that the first write is its theme's. A test reads none.
        let mut nothing_saved = false;
        let (saved, mut config_status) = match config::load() {
            _ if options.test.is_some() => (None, "not used: --test".to_string()),
            Ok(Some(v)) => (Some(v), "loaded".to_string()),
            Ok(None) => {
                nothing_saved = true;
                (None, "nothing saved yet".to_string())
            }
            Err(e) => {
                eprintln!("config: {e}");
                (None, format!("could not load: {e}"))
            }
        };
        if let Some(v) = &saved {
            panel.apply_json(&serde_json::json!({ "scene": v["scene"] }), &mut scene, &mut particle_settings, &mut wave_settings, &mut native_settings);
        }
        // The app opens as the console does, with the XMB's start - or, with startTransition's Background fade, with the
        // background shown again, faded in from black. It is set after the panel is made, so the setting's default
        // stays None, and the first sync plays it; whichever it is, the config's or --set's, is known before then.
        let start_fade = options.sets.iter().rev().find(|(k, _)| k == "startTransition").map(|(_, v)| *v).or_else(|| {
            saved.as_ref().and_then(|v| v["native"]["changed"]["startTransition"].as_f64())
        });
        let start_fade = start_fade.unwrap_or(native_settings.start_transition).round() == 1.0;
        // The boot sound (boot_sound.rs), by the same reading: the file is read and readied on a thread of its own,
        // which the first frame need not wait for, and played as the background is first seen (`frame`'s cue).
        let early = |key: &str, default: f64| {
            let set = options.sets.iter().rev().find(|(k, _)| k == key).map(|(_, v)| *v);
            set.or_else(|| saved.as_ref().and_then(|v| v["native"]["changed"][key].as_f64())).unwrap_or(default)
        };
        let boot_sound = boot_sound::wanted(early("bootSound", native_settings.boot_sound), options.startup, options.restarted, options.test.is_some())
            .then(|| boot_sound::prepare(early("bootSoundVolume", native_settings.boot_sound_volume)));
        let firmware = firmware::Firmware::new(saved.as_ref().map(|v| &v["firmware"]), options.test.is_some(), options.firmware.clone());
        // The proxy, before anything goes online: the updater's first check, the firmware's download.
        let network = net::load(options.test.is_some());
        net::follow(&network);
        // An entry for Start with Windows written before the start told the app so is given the flag.
        if options.test.is_none() {
            autostart::refresh();
        }
        if !start_fade {
            scene.sequence = "coldboot";
        }
        let start = Instant::now();
        let date = options.test.as_ref().map_or_else(|| chrono::Local::now().naive_local(), |t| t.date);
        let writers = themes.apply(&mut scene, &mut particle_settings, &mut wave_settings, panel.locked(), 0.0, date);
        panel.refresh(&particle_settings, &wave_settings, writers);
        // Then the values changed by hand and the locks, over what the theme wrote, which Reset returns to.
        if let Some(v) = &saved {
            panel.apply_json(v, &mut scene, &mut particle_settings, &mut wave_settings, &mut native_settings);
        }
        if options.ae {
            panel.set_native("aeEnabled", 1.0, &mut native_settings);
        }
        // --renderer, for the run: the Resources tab shows it, and the config keeps what it had.
        if let Some(api) = options.renderer {
            native_settings.renderer = api.setting();
        }
        // A test leaves the system's media out, and takes the settings --set gives, as if from the panel.
        if options.test.is_some() {
            panel.set_native("autoMusic", 0.0, &mut native_settings);
        }
        for (key, value) in &options.sets {
            // The scene's music, as the panel's Music sets it (the config's musicPlaying), for a run with the music theme
            // playing - and what plays under it, the disco ball and maru-chan's music.
            if key == "musicPlaying" {
                scene.music_playing = *value != 0.0;
                continue;
            }
            if !panel.set_any(key, *value, &mut particle_settings, &mut wave_settings, &mut native_settings) {
                eprintln!("--set: no setting {key}");
            }
        }
        if let Some(tab) = &options.tab {
            if !panel.set_tab(tab) {
                eprintln!("--tab: no tab {tab}");
            }
        }
        // The frame cap the config keeps: a rate, or 0 for none; without one, 60 - none in a test, whose frames come as
        // fast as they can.
        let config_fps = saved.as_ref().and_then(|v| v["fps"].as_f64()).filter(|f| f.is_finite() && *f >= 0.0);
        let default_fps = if options.test.is_some() { None } else { Some(DEFAULT_FPS) };
        let saved_fps = config_fps.map_or(default_fps, |f| (f > 0.0).then_some(f.max(panel::MIN_FPS)));
        let mut config_saved = panel.to_json(&scene, &particle_settings, &wave_settings, &native_settings);
        config_saved["fps"] = fps_json(saved_fps);
        let processes = load_processes(saved.as_ref(), &native_settings);
        for (key, text) in PROCESS_KEYS.iter().zip(&processes) {
            config_saved[*key] = text.clone().into();
        }
        // On in a new config.
        let maru = saved.as_ref().and_then(|v| v["maruTime"].as_bool()).unwrap_or(true);
        config_saved["maruTime"] = maru.into();
        config_saved["firmware"] = firmware.to_json();
        // The live-state channel: publish Nagare's state to a memory-mapped file for other programs to read. On in a
        // new config; never under --test (no file writes, determinism). The file sits beside config.json.
        let state_channel = saved.as_ref().and_then(|v| v["stateChannel"].as_bool()).unwrap_or(true);
        config_saved["stateChannel"] = state_channel.into();
        let state_pub = (options.test.is_none() && state_channel)
            .then(config::dir)
            .flatten()
            .map(|d| state_publish::Publisher::open(&d.join("state.v1.bin")));
        // The epilepsy warning, at the first start ever - a test's counts as a later one - or at every start.
        let warning_seen = saved.as_ref().and_then(|v| v["epilepsyWarningSeen"].as_bool()).unwrap_or(false) || options.test.is_some();
        config_saved["epilepsyWarningSeen"] = warning_seen.into();
        // The intro's card, at the first start ever, unless it is off; a test's only with --first-start.
        let intro_seen = saved.as_ref().and_then(|v| v["introSeen"].as_bool()).unwrap_or(false);
        let first_ever = options.first_start || nothing_saved;
        let intro_card = options.first_start || (options.test.is_none() && !intro_seen && native_settings.intro != 0.0);
        config_saved["introSeen"] = (intro_seen || intro_card).into();
        // The frame cap's Auto, the benchmark's choice, unless a cap was chosen by hand since it came.
        // The pokes' tip, until dismissed; a test's frames show none.
        let poke_tip = !saved.as_ref().and_then(|v| v["pokeTipDismissed"].as_bool()).unwrap_or(false) && options.test.is_none();
        let scroll_hint = !saved.as_ref().and_then(|v| v["scrollHintDismissed"].as_bool()).unwrap_or(false) && options.test.is_none();
        config_saved["scrollHintDismissed"] = (!scroll_hint && options.test.is_none()).into();
        panel.scroll_hint = scroll_hint;
        config_saved["pokeTipDismissed"] = (!poke_tip && options.test.is_none()).into();
        // Software Update: asked about once; on unless the answer was no; the first check of a run a random 1 to 60
        // minutes in, and never before the one the last run set (NAGARE_UPDATE_NOW=1: 5 s in, asked or not, to try it;
        // =force: the same, forced, as Reinstall).
        let update_consent = saved.as_ref().and_then(|v| v["updateConsent"].as_bool());
        let update_auto = saved.as_ref().and_then(|v| v["updateAuto"].as_bool()).unwrap_or(update_consent != Some(false));
        let update_now = std::env::var("NAGARE_UPDATE_NOW").is_ok_and(|v| v == "1" || v == "force");
        let update_next = if update_now {
            update::unix_now() + 5.0
        } else {
            let saved_next = saved.as_ref().and_then(|v| v["updateNext"].as_f64()).unwrap_or(0.0);
            saved_next.max(update::unix_now() + update::random_secs(UPDATE_FIRST.0, UPDATE_FIRST.1))
        };
        let update_consent = if update_now { Some(true) } else { update_consent };
        let fps_auto = saved.as_ref().and_then(|v| v["fpsAuto"].as_bool()).unwrap_or(true);
        config_saved["fpsAuto"] = fps_auto.into();
        let machine = machine::load();
        let warning_mode = native_settings.epilepsy_warning.round().clamp(0.0, 2.0) as u8;
        let warning_mode = if native_settings.epilepsy_warning_every != 0.0 || !warning_seen { warning_mode } else { 0 };
        // A test's frames show none, but with --first-start or a --set that asks for one.
        let asked = options.sets.iter().any(|(k, _)| k == "epilepsyWarning");
        let warning_mode = if options.test.is_some() && !options.first_start && !asked { 0 } else { warning_mode };
        // Whether the title has ever been clicked: its gags come at random from then on.
        let title_clicked = saved.as_ref().and_then(|v| v["titleRandom"].as_bool()).unwrap_or(false);
        panel.title = panel::Title::new(title_clicked);
        config_saved["titleRandom"] = title_clicked.into();
        // What the config held for the renderer, kept in it while --renderer has the run draw with another.
        let renderer_saved = options.renderer.map(|_| saved.as_ref().map_or(serde_json::Value::Null, |v| v["native"]["changed"]["renderer"].clone()));
        keep_renderer(&mut config_saved, &renderer_saved);
        let config_saved = config_saved.to_string();
        if config::file().is_none() {
            config_status = "not saved: no home folder".to_string();
        }
        // The frame cap: --fps over the config's.
        let (max_fps, fps_source) = match (options.max_fps, saved_fps) {
            (Some(f), _) => (Some(f), "from --fps"),
            (None, _) if fps_auto && options.test.is_none() => (Some(machine.cap()), ""),
            (None, Some(f)) if config_fps.is_some() => (Some(f), "from the config"),
            (None, f) => (f, ""),
        };
        let api_setting = Api::from_setting(native_settings.renderer);
        let api = api_setting;
        let ui_visible = options.ui && !options.wallpaper;
        let cpu_topology = cpu::topology();
        let cpu_watch = cpu::Watch::new(cpu_topology.clone());
        // A test's particles are seeded, so that each run emits the same.
        let seed = options.test.as_ref().map(|_| 1);
        let sim = Later::spawn("simulations' start", move || Sim::new(seed));
        let start_fade_ms = start_fade.then_some((particle_settings.background_fade_ms, false));
        let metering_on = options.metering_overlay;
        let pretend = options.pretend_monitor;
        App {
            options,
            gfx: None,
            display: None,
            hdr_unmet: None,
            hdr_wanted: None,
            shader_checks: native_settings.shader_checks != 0.0,
            metering: metering::Metering::new(metering_on),
            sim,
            scene,
            particle_settings,
            wave_settings,
            native_settings,
            themes,
            panel,
            input: XmbInput::new(),
            config_saved,
            config_checked: 0.0,
            config_status,
            autostart: autostart::state(),
            autostart_checked: 0.0,
            config_writer: config::Writer::start(),
            time_override: None,
            max_fps,
            fps_source,
            saved_fps,
            soft_cap: None,
            soft_share_cap: None,
            soft_sample: None,
            soft_share: None,
            soft_warm: false,
            soft_why: String::new(),
            soft_panel: false,
            soft_scene_dt: 0.0,
            pacing: Pacing::Vsync { hz: None },
            spin_ms: 0.0,
            start,
            frames: 0,
            exit: false,
            last: None,
            wall_last: None,
            time: 0.0,
            fps: 0.0,
            shutter_fps: 0.0,
            steps: (0, 0),
            ui_visible,
            cursor: (0.0, 0.0),
            gear: None,
            poke: Poke::default(),
            right_press: None,
            #[cfg(windows)]
            left_taken: false,
            settings_window: None,
            extras: Vec::new(),
            pretend,
            paused: false,
            seen: false,
            darkened: false,
            settings_count: 0,
            settings_request: None,
            close_settings: false,
            media: None,
            music_until: f64::NEG_INFINITY,
            media_text: String::new(),
            audio: None,
            audio_response: audio::Response::default(),
            audio_text: String::new(),
            audio_mood: None,
            overlay_music: false,
            maru_time: maru,
            warning: warning::Warning::new(warning_mode),
            warning_look: None,
            warning_seen: warning_seen || warning_mode != 0,
            restart_start: false,
            spare_sim: None,
            epoch: 0.0,
            epoch_frame: 0,
            boot_sound,
            firmware,
            sounded: (false, 0, 0),
            intro: None,
            intro_card,
            intro_seen: intro_seen || intro_card,
            first_ever,
            norb_due: intro_card,
            norb_at: None,
            drawn: NativeSettings::default(),
            held: Vec::new(),
            machine,
            fps_auto,
            poke_tip,
            tip_close: None,
            xmb_at: 0.0,
            forced_stops: forced_stops(),
            updater: update::Updater::new(),
            update_consent,
            update_auto: update_auto || update_now,
            network,
            update_next,
            update_scheduled: true,
            update_tidied: false,
            update_force_first: std::env::var("NAGARE_UPDATE_NOW").is_ok_and(|v| v == "force"),
            card_hits: Vec::new(),
            update_later: saved.as_ref().and_then(|v| Some((v["updateLater"]["version"].as_str()?.to_string(), v["updateLater"]["until"].as_f64()?))),
            update_skip: saved.as_ref().and_then(|v| v["updateSkip"].as_str().map(str::to_string)),
            update_notified: saved.as_ref().and_then(|v| v["updateNotified"].as_str().map(str::to_string)),
            shield: None,
            shield_pending: false,
            settings_cursor: (0.0, 0.0),
            refresh_hz: None,
            drivers_checked: 0.0,
            best_at: None,
            frame_now: 0.0,
            bench_shown: false,
            season_pass: scene::SeasonPass::default(),
            season_text: String::new(),
            season_month: None,
            retried_at: 0.0,
            recover: None,
            recovered: None,
            restart_render: false,
            boot_logo: None,
            boot_logo_custom: None,
            boot_image_pick: None,
            boot_image_text: String::new(),
            maru_chan: maru::Maru::default(),
            maru_heard: maru::Heard::default(),
            lanterns: lantern::Lanterns::default(),
            disco: disco::Disco::default(),
            sun_glint: None,
            sun_ease: sunglint::SunEase::default(),
            stars: sunglint::Stars::default(),
            clouds: sunglint::Clouds::default(),
            wave_light: wavelight::WaveLight::default(),
            music_on: false,
            state_pub,
            published: state::State::default(),
            #[cfg(windows)]
            desktop: (false, false, false),
            #[cfg(windows)]
            wallpaper: None,
            #[cfg(windows)]
            tray: None,
            stash: None,
            #[cfg(windows)]
            retiring: None,
            api,
            api_setting,
            api_note: String::new(),
            generation: 0,
            renderer_saved,
            place: None,
            vk_next: None,
            vk_prepared: api.backend().map(vk::prepare),
            watchdog: Arc::new(std::sync::Mutex::new("starting".to_string())),
            #[cfg(windows)]
            shrunk: None,
            neighbour: None,
            recorder: None,
            activity: Activity::Running,
            limit: None,
            neighbour_hidden: false,
            snap_black: false,
            drawing: false,
            bench_fade: start_fade_ms,
            renderer: String::new(),
            process_lists: processes.each_ref().map(|t| neighbour::parse_processes(t)),
            process_running: Default::default(),
            processes,
            frame_latency: 2,
            resources: Vec::new(),
            resource_rows: Vec::new(),
            cpu_topology,
            cpu_choice: None,
            cpu_applied: cpu::Applied::default(),
            cpu_watch,
        }
    }

    /// Whether the benchmark's own scene shows - its moment and its maru-chan - from its start until its screen is
    /// black again.
    fn bench_scene(&self) -> bool {
        self.intro.as_ref().is_some_and(|i| i.bench_scene(self.frame_now))
    }

    /// Whether the benchmark last measured the CPU while the scene now draws on a GPU.
    fn measured_on_cpu(&self) -> bool {
        self.machine.software && self.gfx.as_ref().is_some_and(|g| g.kind != Api::Software)
    }

    /// Whether the benchmark is drawing: frames uncapped.
    fn benchmarking(&self) -> bool {
        self.intro.as_ref().is_some_and(|i| i.uncapped())
    }

    /// Whether the intro covers the scene this frame.
    fn intro_showing(&self) -> bool {
        self.intro.as_ref().is_some_and(|i| i.running())
    }

    /// Whether the card asking about Software Update shows: on Windows, until answered, CONSENT_AFTER into the XMB's
    /// start, once nothing else has the screen - the intro, the epilepsy warning. A test's frames show none.
    fn consent_showing(&self) -> bool {
        cfg!(windows)
            && self.options.test.is_none()
            && self.update_consent.is_none()
            && self.frame_now - self.xmb_at >= CONSENT_AFTER
            && !self.intro_showing()
            && self.warning_look.is_none()
    }

    /// A click at (x, y), in the window's pixels, on a card's button: the question's OK or × (yes) or No, the answer
    /// kept - yes checks a random 1 to 60 minutes later, no turns Auto-check off; or the update card's Install now,
    /// Later (or ×: the card goes for UPDATE_LATER), Skip this version (no card or notification for it again; the
    /// panel and the tray still offer it) and What's new.
    fn card_click(&mut self, x: f64, y: f64) -> bool {
        if !self.consent_showing() && self.update_card().is_none() {
            return false;
        }
        let hit = self.card_hits.iter().find(|(_, (x0, y0, x1, y1))| x >= *x0 && y >= *y0 && x < *x1 && y < *y1).map(|(h, _)| *h);
        let Some(hit) = hit else { return false };
        match hit {
            CardHit::Yes | CardHit::No => {
                let yes = hit == CardHit::Yes;
                self.update_consent = Some(yes);
                self.update_auto = yes;
                if yes {
                    self.update_next = update::unix_now() + update::random_secs(UPDATE_FIRST.0, UPDATE_FIRST.1);
                }
            }
            CardHit::Install => self.install_update(),
            CardHit::Later => self.update_later = self.update_card().map(|c| (c.version, update::unix_now() + UPDATE_LATER)),
            CardHit::Skip => self.update_skip = self.update_card().map(|c| c.version),
            CardHit::Notes => {
                if let Some(c) = self.update_card() {
                    update::open_page(&update::release_page(&c.version));
                }
            }
        }
        self.card_hits.clear();
        true
    }

    /// The card about an update neither put away for now (Later) nor skipped, while nothing else has the screen: a
    /// downloaded update waiting to be installed, or, for a copy that cannot install one, a version that is out.
    fn update_card(&self) -> Option<UpdateCard> {
        if !cfg!(windows) || self.options.test.is_some() || self.intro_showing() || self.warning_look.is_some() || self.consent_showing() {
            return None;
        }
        let card = match self.updater.status() {
            update::Status::Ready { version, path } => {
                // Installing by itself, it shows no card (update_tick installs it).
                if self.native_settings.update_auto_install != 0.0 {
                    return None;
                }
                let size = std::fs::metadata(&path).map_or(0, |m| m.len());
                UpdateCard { version, size: Some(size) }
            }
            update::Status::Available { version } => UpdateCard { version, size: None },
            _ => return None,
        };
        let later = self.update_later.as_ref().is_some_and(|(v, until)| *v == card.version && update::unix_now() < *until);
        (!later && self.update_skip.as_ref() != Some(&card.version)).then_some(card)
    }

    /// The tray's part in Software Update: the menu's update item while an update waits - Install, or the release page
    /// for a copy that cannot install it - and a notification, once for each version, none for one skipped.
    #[cfg(windows)]
    fn tray_update(&mut self) {
        let auto = self.native_settings.update_auto_install != 0.0;
        let installable = self.update_installable();
        let Some(tray) = &mut self.tray else { return };
        let (label, news) = match self.updater.status() {
            update::Status::Ready { version, .. } if !auto && installable => (
                Some(format!("Install Nagare {version}")),
                Some((version.clone(), format!("Nagare {version} is ready to install"), "Downloaded and checked. Install it from this icon's menu, or from the card on your desktop.".to_string())),
            ),
            update::Status::Available { version } => (
                Some(format!("Nagare {version} is out: open its page")),
                Some((version.clone(), format!("Nagare {version} is out"), "This copy can't update itself: this icon's menu opens the new version's page.".to_string())),
            ),
            _ => (None, None),
        };
        tray.set_update(label.as_deref());
        if let Some((version, title, text)) = news {
            if self.update_notified.as_deref() != Some(&version) && self.update_skip.as_deref() != Some(&version) {
                self.update_notified = Some(version);
                if let Err(e) = tray.notify(&title, &text, None, tray::Picture::UpdateBox(UPDATE_LOGO)) {
                    eprintln!("tray: could not tell of the update: {e}");
                }
            }
        }
    }

    /// Installs the downloaded update now, as the user asked: the card's or the panel's Install now.
    fn install_update(&mut self) {
        if let update::Status::Ready { version, path } = self.updater.status() {
            if self.update_installable() {
                eprintln!("update: installing {version} from {}, as asked", path.display());
                self.updater.set(match update::install(&path, &version) {
                    Ok(()) => update::Status::Installing { version },
                    Err(e) => update::Status::Failed(e),
                });
            }
        }
    }

    /// Whether this copy can install an update itself: one the installer installed. Another hears of a new version
    /// and points at the releases' page.
    fn update_installable(&self) -> bool {
        cfg!(windows) && self.autostart.installed.is_some()
    }

    /// Starts a check now, if none is under way: `automatic` for Auto-check's, which leaves alone a version whose
    /// installer ran before without taking; Check now tries it again. `force` is Reinstall's: the stable version is
    /// downloaded and installed even when this copy already is it, or newer.
    fn check_for_update(&mut self, automatic: bool, force: bool) {
        if !self.updater.status().busy() {
            self.update_scheduled = false;
            self.updater.start(self.update_installable(), automatic, force, self.native_settings.update_channel != 0.0);
        }
    }

    /// Software Update's part of each wait: a finished check sets when the next is due (24 to 48 hours on, or 2 to 6
    /// after a failure), Auto-check checks when it is, and a downloaded installer runs - once nothing is full screen,
    /// so that a game is not interrupted.
    fn update_tick(&mut self) {
        if !cfg!(windows) || self.options.test.is_some() {
            return;
        }
        let now = update::unix_now();
        let status = self.updater.status();
        if let (Some(ok), false) = (status.finished(), self.update_scheduled) {
            self.update_scheduled = true;
            let (low, high) = if ok { UPDATE_EVERY } else { UPDATE_RETRY };
            self.update_next = now + update::random_secs(low, high);
        }
        let waiting = matches!(status, update::Status::Ready { .. });
        if self.update_consent == Some(true) && self.update_auto && now >= self.update_next && !status.busy() && !waiting {
            let force = std::mem::take(&mut self.update_force_first);
            self.check_for_update(!force, force);
        }
        // A minute in, what a finished update left behind goes (the installer that started this Nagare is done by then).
        if !self.update_tidied && self.frame_now > 60.0 {
            self.update_tidied = true;
            update::tidy();
        }
        // By itself only with updateAutoInstall; otherwise the card (or the panel) asks first.
        if let (update::Status::Ready { version, path }, true) = (status, self.native_settings.update_auto_install != 0.0) {
            let full_screen = self.neighbour.as_ref().is_some_and(|n| n.seen().fullscreen.is_some());
            if self.update_installable() && !full_screen {
                eprintln!("update: installing {version} from {}", path.display());
                self.updater.set(match update::install(&path, &version) {
                    Ok(()) => update::Status::Installing { version },
                    Err(e) => update::Status::Failed(e),
                });
            }
        }
    }

    /// What the panel says of Software Update, and whether it links the releases' page.
    fn update_text(&self) -> (String, bool) {
        use update::Status;
        let current = version::CURRENT;
        let (text, link) = match self.updater.status() {
            Status::Idle if self.update_consent.is_none() => (format!("Nagare {current} · Not checked yet"), false),
            Status::Idle => (format!("Nagare {current}"), false),
            Status::Checking => (format!("Nagare {current} · Checking GitHub..."), false),
            Status::UpToDate { .. } => (format!("Nagare {current} · Up to date"), false),
            Status::Available { version } => (format!("Nagare {version} is out. This copy wasn't installed by the installer: get it from"), true),
            Status::Downloading { version, done, total } => {
                (format!("Nagare {current} · Downloading {version}: {:.0}%", done as f64 / total.max(1) as f64 * 100.0), false)
            }
            Status::Ready { version, .. } if self.native_settings.update_auto_install != 0.0 => {
                (format!("Nagare {current} · {version} is ready, and installs once nothing is full screen"), false)
            }
            Status::Ready { version, .. } => (format!("Nagare {current} · {version} is ready to install"), false),
            Status::Installing { version } => (format!("Installing Nagare {version}. Nagare starts again by itself"), false),
            Status::Stuck { version } => (format!("Nagare {version} didn't install last time. Check Now tries again, or get it from"), true),
            Status::Failed(e) => (format!("Nagare {current} · The check failed: {e}"), false),
        };
        let next = self.update_next - update::unix_now();
        let when = if self.update_consent == Some(true) && self.update_auto && !self.updater.status().busy() && next > 0.0 {
            let (h, m) = ((next / 3600.0).floor(), ((next % 3600.0) / 60.0).ceil());
            if h >= 1.0 { format!(" · Next check in {h:.0} h {m:.0} min") } else { format!(" · Next check in {m:.0} min") }
        } else {
            String::new()
        };
        (if link { text } else { text + &when }, link)
    }

    /// Whether the pokes' tip shows: from TIP_AFTER into the XMB's start until dismissed, while pokes open the settings
    /// and nothing else has the screen - the settings, the intro, the epilepsy warning.
    fn tip_showing(&self) -> bool {
        self.poke_tip
            && !self.consent_showing()
            && self.update_card().is_none()
            && self.frame_now - self.xmb_at >= TIP_AFTER
            && self.native_settings.pokes_to_open.round() >= 1.0
            && !self.settings_open()
            && !self.intro_showing()
            && self.warning_look.is_none()
    }

    /// Whether a click at (x, y), in the window's pixels, lands on the pokes' tip's ×, which puts the tip away for good.
    fn tip_dismissed_by(&mut self, x: f64, y: f64) -> bool {
        let hit = self.tip_showing() && self.tip_close.is_some_and(|(x0, y0, x1, y1)| x >= x0 && y >= y0 && x < x1 && y < y1);
        if hit {
            self.poke_tip = false;
            self.tip_close = None;
        }
        hit
    }

    /// The frame cap Auto chooses: the benchmark's, and no more than 30 while the software renderer draws.
    fn auto_cap(&self) -> f64 {
        let software = self.gfx.as_ref().map_or(self.api, |g| g.kind) == Api::Software;
        if software { self.machine.cap().min(machine::CAP_LOW) } else { self.machine.cap() }
    }

    /// Keeps the cap at Auto's choice while Auto is on - not over --fps, nor in a test.
    fn follow_auto_cap(&mut self) {
        if !self.fps_auto || self.options.max_fps.is_some() || self.options.test.is_some() {
            return;
        }
        let want = Some(self.auto_cap());
        if self.max_fps != want {
            self.max_fps = want;
            self.saved_fps = want;
            self.fps_source = "";
            self.choose_pacing();
        }
    }

    /// Starts the intro now, `wall` seconds on the app's clock: the benchmark with `bench`, the card with `card`; the
    /// scene's start held under it, and played from its beginning after. The intro goes by the app's clock, maru-chan's
    /// voyage by the scene's.
    fn start_intro(&mut self, wall: f64, bench: bool, short: bool, card: bool) {
        let intro = intro::Intro::new(bench, short, false, card, wall);
        if bench {
            let at = self.scene_clock(wall);
            self.maru_chan.sail_now(at);
        }
        if intro.running() {
            self.scene.sequence = "none";
            self.intro = Some(intro);
            self.choose_pacing();
        }
    }

    /// The intro, at the first frame made, then moved on a frame: the benchmark when the display drivers are new to
    /// Nagare (the first start's too), the warning in its turn, the card at the first start ever.
    fn run_intro(&mut self, now: f64) {
        if self.intro.is_none() {
            let renderer = self.gfx.as_ref().map_or(String::new(), |g| g.renderer.clone());
            let drivers = machine::drivers(&renderer);
            let new_drivers = drivers != self.machine.drivers || self.machine.fps.is_none();
            let bench = self.options.first_start || (self.options.test.is_none() && (new_drivers || self.measured_on_cpu()));
            // The warning takes its turn within the intro when it shows before the start, now.
            let warning = self.warning.pending() && self.native_settings.epilepsy_warning.round() == 1.0 && (bench || self.intro_card);
            let short = !self.options.first_start && self.machine.fps.is_some();
            let intro = intro::Intro::new(bench, short, warning, self.intro_card, now);
            if intro.running() {
                if bench {
                    self.maru_chan.sail_now(self.scene_clock(now));
                    self.machine.drivers = drivers;
                    // The benchmark has the screen: a window's settings wait until it is over.
                    self.ui_visible = false;
                    // The first start begins on a clear desktop, the scene black behind the icons - only the first:
                    // a benchmark for new drivers leaves the windows as they are.
                    #[cfg(windows)]
                    if self.wallpaper.is_some() && self.options.test.is_none() && self.first_ever {
                        wallpaper::minimize_all();
                    }
                }
                self.scene.sequence = "none";
            }
            self.intro = Some(intro);
            self.choose_pacing();
        }
        self.watch_renderer(now);
        // Back on a GPU after a benchmark on the CPU - Resources' renderer changed, or a fallback recovered - it runs
        // again, short, so that the CPU's frame rate does not hold Auto's cap down.
        if self.options.test.is_none() && self.measured_on_cpu() && !self.intro.as_ref().is_some_and(|i| i.running()) {
            self.start_intro(now, true, true, false);
        }
        if self.intro.is_none() {
            return;
        }
        let machine_cap = |fps: f64| machine::Machine { fps: Some(fps), ..Default::default() }.cap();
        let software = self.gfx.as_ref().is_some_and(|g| g.kind == Api::Software);
        let (old, auto, recovered) = (self.max_fps, self.fps_auto && self.options.max_fps.is_none(), self.recovered.clone());
        let decisions = software.then(|| self.software_decisions());
        let Some(intro) = &mut self.intro else { return };
        let step = intro.update(now, |fps, short| {
            let cap = if software { machine_cap(fps).min(machine::CAP_LOW) } else { machine_cap(fps) };
            describe_benchmark(fps, cap, short, old, auto, recovered.as_deref(), decisions.as_deref())
        });
        self.warning.held = intro.holds_warning();
        // Maru-chan's voyage was the benchmark's: once its screen is black again, off the screen, the next as the
        // settings have it.
        let shown = intro.bench_scene(now);
        if shown && !self.bench_shown {
            self.themes.settle();
            self.bench_fade = Some((if intro.short() { BENCH_FADE_MS[0] } else { BENCH_FADE_MS[1] }, false));
        }
        if self.bench_shown && !shown {
            // On the scene's clock, which maru-chan goes by.
            let since = (self.native_settings.maru_chan != 0.0).then_some(self.scene_clock(now));
            self.maru_chan.dock(since);
        }
        self.bench_shown = shown;
        if let Some(fps) = step.measured {
            eprintln!("benchmark: {fps:.1} frames a second, uncapped");
            self.recovered = None;
            self.machine.fps = Some(fps);
            self.machine.renderer = self.gfx.as_ref().map_or(String::new(), |g| g.api_base.clone());
            self.machine.software = self.gfx.as_ref().is_some_and(|g| g.kind == Api::Software);
            if self.options.save {
                if let Err(e) = machine::save(&self.machine) {
                    eprintln!("machine.json: {e}");
                }
            }
            self.choose_pacing();
        }
        if step.finished {
            self.scene.sequence = "none";
            self.restart_start = true;
            self.choose_pacing();
        }
    }

    /// Whether the scene draws as the Resources tab asks: its renderer, and under Vulkan its wave on the GPU if
    /// gpuWave says so - not a renderer or a wave fallen back to.
    fn drawing_best(&self) -> bool {
        let Some(gfx) = &self.gfx else { return true };
        let wave_ok = match &gfx.back {
            Back::Vk(v) => self.native_settings.gpu_wave == 0.0 || gfx.kind.backend().is_none() || v.wave_error().is_none(),
            Back::Gl(_) | Back::Soft(_) => true,
        };
        gfx.kind == self.api_setting && wave_ok
    }

    /// Keeps the scene on the best renderer it can have: every DRIVERS_EVERY seconds the display drivers are looked at
    /// (Windows), and new ones - a GPU come or gone, a driver installed - ask for the renderer the Resources tab names to
    /// be tried again, and the benchmark run again, short; and a scene fallen back from one that worked in this run
    /// tries it again every RETRY_EVERY seconds.
    fn watch_renderer(&mut self, now: f64) {
        if self.options.test.is_some() || self.intro.as_ref().is_some_and(|i| i.running()) {
            return;
        }
        if self.drawing_best() {
            self.best_at = Some(now);
        }
        if now - self.drivers_checked < DRIVERS_EVERY {
            return;
        }
        self.drivers_checked = now;
        #[cfg(windows)]
        {
            let drivers = machine::drivers("");
            if !self.machine.drivers.is_empty() && drivers != self.machine.drivers {
                eprintln!("display drivers changed: {drivers}");
                self.machine.drivers = drivers;
                self.recover = Some(true);
                return;
            }
        }
        if !self.drawing_best() && self.best_at.is_some() && now - self.retried_at >= retry_every() && !self.settings_showing() {
            self.retried_at = now;
            self.recover = Some(false);
        }
    }

    /// What Season Pass is doing, a line for the panel: the month shown and what comes next, the fade under way, or
    /// what holds the colours instead.
    fn season_status(&self, now: f64) -> String {
        const NAMES: [&str; 12] =
            ["January", "February", "March", "April", "May", "June", "July", "August", "September", "October", "November", "December"];
        let name = |m: u32| NAMES[(m.clamp(1, 12) - 1) as usize];
        let Some(s) = self.season_pass.status(&self.native_settings, now) else { return String::new() };
        if let Some(why) = self.themes.season_held(&self.scene) {
            return format!("Holding: {why}. Next up when it lets go: {}.", name(s.next));
        }
        let shown = match self.themes.season_fading(now) {
            Some(left) => format!("Fading into {} ({left:.0} s left)", name(s.month)),
            None => format!("Showing {} (its 1st, at the clock's hour)", name(s.month)),
        };
        let left = s.left.round() as i64;
        let wait = if left >= 60 { format!("{} min {:02} s", left / 60, left % 60) } else { format!("{left} s") };
        if s.next == s.month {
            format!("{shown}, the only month picked.")
        } else {
            format!("{shown}; {} in {wait}.", name(s.next))
        }
    }

    /// The settings this frame draws with: under the software renderer, what it does not draw (`SOFTWARE_UNDRAWN`) and,
    /// unless softwareLite is off, the heavier features held off - their settings untouched - and their names kept for
    /// the panel's marks.
    fn hold_for_software(&mut self, software: bool) {
        self.drawn.clone_from(&self.native_settings);
        self.held.clear();
        // The benchmark's own: maru-chan out, across the screen in BENCH_MARU_SEC - half that in the short one - music
        // or not, until its screen is black again.
        if self.bench_scene() {
            let short = self.intro.as_ref().is_some_and(|i| i.short());
            let d = &mut self.drawn;
            let cross = if short { BENCH_MARU_SEC / 2.0 } else { BENCH_MARU_SEC };
            (d.maru_chan, d.maru_music_only, d.maru_cross_sec, d.maru_at) = (1.0, 0.0, cross, -1.0);
        }
        if !software {
            return;
        }
        // Marked whatever their values, since the renderer has nothing to draw them with.
        for &(key, held) in SOFTWARE_UNDRAWN {
            if let Some(value) = crate::settings::Params::get_mut(&mut self.drawn, key) {
                *value = held;
                self.held.push(key);
            }
        }
        if self.native_settings.software_lite == 0.0 {
            return;
        }
        let d = &mut self.drawn;
        // Each held at its value, or - a cap - only brought down to it.
        let steam = self.native_settings.software_lite_steam.max(0.0);
        let holds: [(&'static str, &mut f64, f64, bool); 14] = [
            ("motionBlur", &mut d.motion_blur, 0.0, false),
            ("discoBeams", &mut d.disco_beams, 0.0, false),
            ("discoFloor", &mut d.disco_floor, 0.0, false),
            // The spots' 1024-square bake and their two 16-tap passes, every frame the ball is out.
            ("discoSpots", &mut d.disco_spots, 0.0, false),
            ("renderScale", &mut d.render_scale, SOFTWARE_SCALE, true),
            // The sun's glare redraws the whole mesh into its source, which a CPU's rasteriser pays for by the triangle,
            // and the bloom blurs from half the canvas down: the console's glare
            // instead, out of its 128 x 64 buffer.
            ("sunGlintGlare", &mut d.sun_glint_glare, 0.0, false),
            ("glareMode", &mut d.glare_mode, 0.0, false),
            // The flakes redraw the mesh, finer than a pixel at half scale; the caustics, some twenty sines a pixel.
            ("sunFlakeLayer1", &mut d.sun_flake_layer1, 0.0, false),
            ("sunFlakeLayer2", &mut d.sun_flake_layer2, 0.0, false),
            ("sunFlakeLayer3", &mut d.sun_flake_layer3, 0.0, false),
            ("sunCaustics", &mut d.sun_caustics, 0.0, false),
            // The light in the water's buffer is in lines of the screen, not of the canvas, so renderScale spares it.
            ("sunShaftDetail", &mut d.sun_shaft_detail, 128.0, true),
            // maru-chan's smoke, a sprite a puff: fewer, and plain puffs rather than two and a half times as many
            // swirling wisps.
            ("maruSteam", &mut d.maru_steam, steam, true),
            ("maruSmoke", &mut d.maru_smoke, 0.0, false),
        ];
        for (key, value, held, cap) in holds {
            let over = if cap { *value > held } else { *value != held };
            if over {
                *value = held;
                if !self.held.contains(&key) {
                    self.held.push(key);
                }
            }
        }
    }

    /// Applies the Resources tab's CPU choices, when they change.
    fn apply_cpu(&mut self) {
        let n = &self.native_settings;
        let choice = cpu::Choice {
            placement: n.cpu_placement.round().clamp(0.0, 2.0) as u8,
            eco_qos: n.cpu_eco_qos != 0.0,
            // Auto: below normal only while another program has the keyboard - not Nagare, nor the desktop.
            below_normal: match n.cpu_priority.round() as u8 {
                0 => false,
                1 => true,
                _ => self.neighbour.as_ref().is_some_and(|w| w.seen().focused.is_some()),
            },
        };
        if self.cpu_choice != Some(choice) {
            self.cpu_choice = Some(choice);
            self.cpu_applied = cpu::apply(&self.cpu_topology, choice);
            let a = &self.cpu_applied;
            eprintln!("CPU: {}; {}; {}; priority {}", a.topology, a.placement, a.qos, a.priority);
        }
    }

    /// The frame cap in force: the panel's, under the limit a condition sets.
    fn cap(&self) -> Option<f64> {
        if self.benchmarking() {
            return None;
        }
        let cap = match (self.max_fps, self.limit) {
            (Some(a), Some(b)) => Some(a.min(b)),
            (a, b) => a.or(b),
        };
        // While the settings show, the frames come at their rate; the scene keeps to the software cap.
        let soft = match (self.soft_cap, self.soft_panel) {
            (Some(c), true) => Some(c.max(self.native_settings.software_settings_fps)),
            (c, _) => c,
        };
        match (cap, soft) {
            (Some(a), Some(b)) => Some(a.min(b)),
            (a, b) => a.or(b),
        }
    }

    /// Whether this frame draws the software renderer's scene, and if so the clock gathered since it last did: every
    /// frame, but while the settings show over a scene held below their rate (`soft_panel`), only once the scene's own
    /// period has come round (to within half a frame), the frames between showing its last picture.
    fn soft_scene_due(&mut self, dt: f64) -> Option<f64> {
        self.soft_scene_dt += dt;
        let due = match (self.soft_panel, self.soft_cap) {
            (true, Some(scene)) => {
                let frame = 1.0 / self.cap().unwrap_or(60.0).max(1.0);
                self.soft_scene_dt + 0.5 * frame >= 1.0 / scene.max(0.1)
            }
            _ => true,
        };
        due.then(|| std::mem::take(&mut self.soft_scene_dt))
    }

    /// What was decided for the software renderer, for the benchmark to say: why it draws, its caps, and what it leaves
    /// out.
    fn software_decisions(&self) -> String {
        let n = &self.native_settings;
        let why = if self.api_setting == Api::Software {
            "Drawing on the CPU with Nagare's software renderer, as Resources asks.".to_string()
        } else {
            // "Vulkan could not start (why); OpenGL could not start (why); drawing with ..." as "Vulkan: why; OpenGL: why".
            let reasons: Vec<String> = self
                .api_note
                .split("; ")
                .filter_map(|r| r.split_once(" could not start (").map(|(api, why)| format!("{api}: {}", why.strip_suffix(')').unwrap_or(why))))
                .collect();
            let reasons = if reasons.is_empty() { "neither Vulkan nor OpenGL".to_string() } else { reasons.join("; ") };
            format!("No GPU renderer could start - {reasons} - so Nagare draws on the CPU, a fallback.")
        };
        let hz = self.refresh_hz.filter(|h| *h > 1.0).unwrap_or(60.0);
        let lowest = n.software_min_fps.max(0.5);
        let k = (hz / n.software_battery_fps.max(lowest)).ceil().clamp(1.0, (hz / lowest).floor().max(1.0));
        let battery = self.neighbour.as_ref().is_some_and(|w| w.seen().battery);
        let rate = hz / k;
        let rate = if (rate - rate.round()).abs() < 0.05 { format!("{rate:.0}") } else { format!("{rate:.1}") };
        let battery = if battery { format!("on battery now, it's at most {rate} FPS") } else { format!("on a battery, it's at most {rate} FPS") };
        format!(
            "{why}\nThe frame rate drops when needed to stay within {:.0}% of the CPU; {battery}.\nSome features aren't drawn on the CPU, such as HDR, anti-aliasing and sharpening. Settings marks each one.",
            n.software_cpu_share
        )
    }

    /// The software renderer's own cap, kept in `soft_cap`: on mains, the highest divisor of the refresh rate at which
    /// the app takes no more than softwareCpuShare of the whole CPU - its own CPU time over the wall's, measured every
    /// SOFT_WINDOW_SEC, stepping down at once when over and up one divisor at a time when the next would still fit;
    /// on a battery, the divisor at most softwareBatteryFps. Never under a test or the benchmark, nor below
    /// softwareMinFps.
    fn govern_software(&mut self) {
        let software = self.gfx.as_ref().is_some_and(|g| g.kind == Api::Software) && self.options.test.is_none() && !self.benchmarking();
        if !software {
            self.soft_sample = None;
            self.soft_share = None;
            self.soft_warm = false;
            self.soft_panel = false;
            if self.soft_cap.take().is_some() || self.soft_share_cap.take().is_some() {
                self.soft_why.clear();
                self.choose_pacing();
            }
            return;
        }
        // While the settings show over a scene held below their rate, the frames come at that rate and the scene at its
        // own. The caps stand as they were meanwhile: the share measured then would be the settings', not the scene's,
        // so the measuring starts again once they are put away.
        let panel = self.settings_showing() && self.soft_cap.is_some_and(|c| self.native_settings.software_settings_fps > c);
        if panel != self.soft_panel {
            self.soft_panel = panel;
            self.soft_sample = None;
            self.soft_scene_dt = 0.0;
            self.choose_pacing();
        }
        if panel {
            if let Some(c) = self.soft_cap {
                let shown = self.cap().unwrap_or(c);
                self.soft_why = format!("software renderer: the scene at {c:.1} fps, the settings at {shown:.0} while they show (softwareSettingsFps)");
            }
            return;
        }
        let n = &self.native_settings;
        let hz = self.refresh_hz.filter(|h| *h > 1.0).unwrap_or(60.0);
        let lowest = n.software_min_fps.max(0.5);
        // The highest of hz, hz/2, hz/3... at most `fps`, and not under the lowest allowed.
        let divisor_at_most = |fps: f64| -> f64 {
            let floor = (hz / lowest).floor().max(1.0);
            let k = (hz / fps.max(1e-3)).ceil().clamp(1.0, floor);
            hz / k
        };
        let battery = self.neighbour.as_ref().is_some_and(|w| w.seen().battery);
        let battery_cap = battery.then(|| divisor_at_most(n.software_battery_fps.max(lowest)));
        let budget = (n.software_cpu_share / 100.0).clamp(0.01, 1.0);
        let cores = std::thread::available_parallelism().map_or(1, |c| c.get()) as f64;
        let now = Instant::now();
        if let Some(cpu) = nagare_scene::perf::process_cpu_seconds() {
            match self.soft_sample {
                Some((at, ..)) if now.duration_since(at).as_secs_f64() >= SOFT_WINDOW_SEC && !self.soft_warm => {
                    // The first window after the renderer starts holds its making and the particles' pre-warm.
                    self.soft_warm = true;
                    self.soft_sample = Some((now, cpu, self.frames));
                }
                Some((at, before, frames)) if now.duration_since(at).as_secs_f64() >= SOFT_WINDOW_SEC => {
                    let wall = now.duration_since(at).as_secs_f64();
                    let share = ((cpu - before) / (wall * cores)).max(0.0);
                    let fps = (self.frames - frames) as f64 / wall;
                    self.soft_share = Some(share);
                    self.soft_sample = Some((now, cpu, self.frames));
                    // The rate the others allow (the panel's cap, a condition's limit), which this one never goes over.
                    let others = match (self.max_fps, self.limit) {
                        (Some(a), Some(b)) => a.min(b),
                        (a, b) => a.or(b).unwrap_or(hz),
                    };
                    let current = self.soft_share_cap.unwrap_or(others).min(others);
                    let next = if share > budget * 1.05 && fps > 0.0 {
                        // Over: straight to the divisor the share says, the frames' cost taken as the same.
                        Some(divisor_at_most((fps * budget / share).min(current * 0.999)))
                    } else if share < budget * 0.8 && self.soft_share_cap.is_some() {
                        // Under: up to the divisor the share says would still fit with a margin, at most twice the
                        // rate a window, and none once the others cap.
                        let fits = if share > 0.0 { fps * budget * 0.9 / share } else { f64::INFINITY };
                        let up = divisor_at_most(fits.min(current * 2.0).min(hz));
                        match (up > current, up >= others) {
                            (true, true) => None,
                            (true, false) => Some(up),
                            (false, _) => self.soft_share_cap,
                        }
                    } else {
                        self.soft_share_cap
                    };
                    self.soft_share_cap = next.filter(|r| *r < others);
                }
                Some(_) => {}
                None => self.soft_sample = Some((now, cpu, self.frames)),
            }
        }
        let cap = match (self.soft_share_cap, battery_cap) {
            (Some(a), Some(b)) => Some(a.min(b)),
            (a, b) => a.or(b),
        };
        let pct = |s: f64| s * 100.0;
        self.soft_why = match (battery_cap, self.soft_share_cap, self.soft_share) {
            (Some(b), _, _) if cap == Some(b) => format!("software renderer on a battery: {b:.1} fps at most (softwareBatteryFps)"),
            (_, Some(c), Some(s)) => format!("software renderer: {c:.1} fps at most, to keep to {:.0}% of the CPU (now {:.0}%, softwareCpuShare)", pct(budget), pct(s)),
            (_, None, Some(s)) => format!("software renderer: {:.0}% of the CPU, under its {:.0}% (softwareCpuShare)", pct(s), pct(budget)),
            _ => String::new(),
        };
        if cap != self.soft_cap {
            if let Some(c) = cap {
                eprintln!("{} ({c:.1} fps)", self.soft_why);
            }
            self.soft_cap = cap;
            // The next window measures the new rate, from now.
            self.soft_sample = None;
            self.choose_pacing();
        }
    }

    /// The interface's sounds that are no one widget's: the settings opening (the option menu's) and closing (cancel's),
    /// and, while they show, the system's ok or no as the firmware is read or not, and as an update is found or fails.
    fn sound_notices(&mut self) {
        use ui_sound::{play, Ui};
        let showing = self.settings_showing();
        let fw = self.firmware.notice();
        let up = match self.updater.status() {
            update::Status::Ready { .. } | update::Status::Available { .. } => 2,
            update::Status::Failed(_) => 3,
            _ => 0,
        };
        let (was_showing, was_fw, was_up) = std::mem::replace(&mut self.sounded, (showing, fw, up));
        if showing != was_showing {
            play(if showing { Ui::Open } else { Ui::Close });
        }
        if !showing {
            return;
        }
        let notice = |now: u8| match now {
            2 => play(Ui::Done),
            3 => play(Ui::Fail),
            _ => {}
        };
        if was_fw == 1 && fw != 1 {
            notice(fw);
        }
        if up != was_up {
            notice(up);
        }
    }

    /// Whether the settings show, in the scene's window or their own: the scene then keeps drawing, at most limited.
    fn settings_showing(&self) -> bool {
        self.ui_visible || self.settings_window.is_some() || self.settings_request.is_some()
    }

    /// The strongest action the Resources tab's conditions ask for now. The window's conditions count only while the
    /// scene is the wallpaper, which they hide; once the app's GPU memory is freed for it, the GPU's must fall ten
    /// points under the threshold before it comes back, room for what the app will take again.
    fn wanted(&self) -> Want {
        let mut want = Want { action: 0, why: String::new(), memory: false, urgent: false };
        let Some(watch) = &self.neighbour else { return want };
        let seen = watch.seen();
        let n = &self.native_settings;
        let wallpaper = self.is_wallpaper();
        let mut hold = |setting: f64, applies: bool, why: String, memory: bool, urgent: bool| {
            let action = setting.round().clamp(0.0, 3.0) as u8;
            if applies && action > want.action {
                want = Want { action, why, memory, urgent };
            }
        };
        if let Some(p) = &seen.fullscreen {
            hold(n.when_fullscreen, wallpaper, format!("{p} fills the screen"), false, false);
        }
        if let Some(p) = &seen.maximized {
            hold(n.when_maximized, wallpaper, format!("{p} is maximized"), false, false);
        }
        if let Some(p) = &seen.focused {
            hold(n.when_focused, wallpaper, format!("{p} has the focus"), false, false);
        }
        // The process watches: a listed program running limits the frame rate, stops through stopTransition, or stops
        // through stopTransitionUrgent, as its list says.
        for (list, (action, urgent)) in self.process_lists.iter().zip([(1.0, false), (3.0, false), (3.0, true)]) {
            let running: Vec<&str> = seen.processes.iter().filter(|p| list.contains(p)).map(String::as_str).collect();
            if !running.is_empty() {
                hold(action, true, format!("{} running", running.join(", ")), false, urgent);
            }
        }
        if seen.battery {
            hold(n.when_battery, true, "on battery".to_string(), false, false);
        }
        if let Some(g) = seen.gpu {
            let freed_for_it = matches!(self.activity, Activity::Stopped { memory: true });
            let threshold = if freed_for_it { n.gpu_memory_threshold - 10.0 } else { n.gpu_memory_threshold };
            let holds = g.percent() >= threshold;
            hold(n.when_gpu_memory, holds, format!("GPU memory {:.0}% full", g.percent()), true, true);
        }
        want
    }

    /// Follows the conditions: limits, pauses, stops (through stopTransition, then freeing the GPU's memory) and brings
    /// the scene back (through resumeTransition). While the settings show, the scene only limits its frame rate, so
    /// that they can be used. Returns whether frames are to be drawn.
    fn give_way(&mut self, event_loop: &ActiveEventLoop) -> bool {
        // NAGARE_STOP: the stop the GPU's memory running out would bring, and the return, in one tick - a test's too.
        if self.forced_stops.first().is_some_and(|&at| self.frame_now >= at) && self.gfx.is_some() {
            let at = self.forced_stops.remove(0);
            self.stop_now(true);
            self.rebuild_gfx(event_loop);
            self.resume(true);
            eprintln!("NAGARE_STOP: stopped and resumed at {at} s (frame {})", self.frames);
        }
        if self.options.test.is_some() {
            return true;
        }
        let now = self.start.elapsed().as_secs_f64();
        let want = self.wanted();
        self.process_running = match &self.neighbour {
            Some(watch) => {
                let seen = watch.seen();
                self.recorder = seen.processes.iter().find(|p| neighbour::RECORDERS.contains(&p.as_str())).cloned();
                self.process_lists.each_ref().map(|list| seen.processes.iter().filter(|p| list.contains(p)).cloned().collect())
            }
            None => Default::default(),
        };
        let action = if self.settings_showing() { want.action.min(1) } else { want.action };
        let limit = (action == 1).then(|| self.native_settings.limit_fps.max(1.0));
        if limit != self.limit {
            self.limit = limit;
            self.choose_pacing();
        }
        match (self.activity, action) {
            (Activity::Stopped { .. }, 0 | 1) => {
                self.rebuild_gfx(event_loop);
                self.resume(true);
            }
            (Activity::Stopping { .. }, 0 | 1) => self.resume(false),
            (Activity::Paused, 0 | 1) => {
                self.activity = Activity::Running;
                self.last = None;
                self.wall_last = None;
            }
            (Activity::Running, 2) => self.activity = Activity::Paused,
            (Activity::Running | Activity::Paused, 3) => self.begin_stop(now, want.memory, want.urgent),
            // An urgent condition while a calmer stop plays takes it over, through its own transition.
            (Activity::Stopping { urgent: false, .. }, 3) if want.urgent => self.begin_stop(now, want.memory, true),
            (Activity::Stopping { since, how, memory, .. }, _) => {
                let done = match how {
                    0 => self.scene.sequence != "gameboot" || now - since > 5.0,
                    _ => now - since >= self.particle_settings.background_fade_ms.max(0.0) / 1000.0 + 0.25,
                };
                if done {
                    self.stop_now(memory);
                }
            }
            _ => {}
        }
        let state = match (self.activity, self.limit) {
            (Activity::Running, Some(limit)) => format!("limited to {limit:.0} fps"),
            (Activity::Running, None) => "running".to_string(),
            (Activity::Paused, _) => "paused".to_string(),
            (Activity::Stopping { .. }, _) => "stopping".to_string(),
            (Activity::Stopped { .. }, _) => "stopped, GPU memory freed".to_string(),
        };
        let mut doing = if want.action > 0 { format!("{state}: {}", want.why) } else { state };
        if want.action > action {
            doing += " (only limited while the settings show)";
        }
        // Each line under its label: the panel shows them as lines, the overlay as a table.
        let mut rows = vec![("doing", doing)];
        if let Some(watch) = &self.neighbour {
            let seen = watch.seen();
            if let Some(g) = seen.gpu {
                let gb = |b: u64| b as f64 / (1u64 << 30) as f64;
                let ours = g.ours.map_or(String::new(), |o| format!(" · this app {:4.0} MB", o as f64 / (1u64 << 20) as f64));
                rows.push(("GPU memory", format!("{:.1} / {:.1} GB ({:2.0}%){ours}", gb(g.used), gb(g.total), g.percent())));
            } else if let Some(e) = &seen.gpu_error {
                rows.push(("GPU memory", e.clone()));
            }
        }
        let a = &self.cpu_applied;
        rows.push(("CPU", a.topology.clone()));
        rows.push(("placement", a.placement.clone()));
        rows.push(("QoS", format!("{} · priority {}", a.qos, a.priority)));
        rows.push(("watchdog", self.watchdog.lock().map(|s| s.clone()).unwrap_or_default()));
        self.resources = rows
            .iter()
            .map(|(label, value)| match *label {
                "doing" | "QoS" => value.clone(),
                "GPU memory" => format!("GPU memory {value}"),
                _ => format!("{label}: {value}"),
            })
            .collect();
        self.resource_rows = rows;
        matches!(self.activity, Activity::Running | Activity::Stopping { .. })
    }

    /// Starts to stop: through stopTransition, or stopTransitionUrgent for an urgent condition (the GPU's memory, a
    /// listed program); at once when the one it goes through says so.
    fn begin_stop(&mut self, now: f64, memory: bool, urgent: bool) {
        let n = &self.native_settings;
        let how = if urgent { n.stop_transition_urgent } else { n.stop_transition }.round() as u8;
        if how >= 2 || self.gfx.is_none() {
            self.stop_now(memory);
            return;
        }
        if how == 0 {
            self.scene.sequence = "gameboot";
        } else {
            self.neighbour_hidden = true;
        }
        self.activity = Activity::Stopping { since: now, how, memory, urgent };
        self.last = None;
        self.wall_last = None;
    }

    /// Frees the GPU's memory now, the scene black.
    fn stop_now(&mut self, memory: bool) {
        // The launch handed over to the XMB's start, which the return plays again if it is to.
        if matches!(self.scene.sequence, "gameboot" | "coldboot") {
            self.scene.sequence = "none";
        }
        // For the GPU's memory, the window's buffers go too.
        self.free_gfx(memory || self.native_settings.stop_hide_window != 0.0);
        self.activity = Activity::Stopped { memory };
        eprintln!("stopped: GPU memory freed");
    }

    /// Brings the scene back through resumeTransition: `rebuilt` when its context was made again, the scene starting
    /// over.
    fn resume(&mut self, rebuilt: bool) {
        if self.scene.sequence == "gameboot" {
            self.scene.sequence = "none";
        }
        match self.native_settings.resume_transition.round() as u8 {
            0 => {
                self.scene.sequence = "coldboot";
                self.neighbour_hidden = false;
            }
            1 if rebuilt => {
                self.neighbour_hidden = true;
                self.snap_black = true;
            }
            _ => self.neighbour_hidden = false,
        }
        self.activity = Activity::Running;
        self.last = None;
        self.wall_last = None;
        if rebuilt {
            eprintln!("resumed: drawing again");
        }
    }

    /// Makes the scene drawable again if it is stopped, for a request that needs it: the settings, the wallpaper's
    /// toggle.
    fn wake(&mut self, event_loop: &ActiveEventLoop) {
        if self.stash.is_some() {
            self.rebuild_gfx(event_loop);
            self.resume(true);
        }
    }

    /// The scene window's attributes: always hidden, and dark-titled. `try_gfx` shows it black (blank.rs) - unless it
    /// is to go behind the icons, where it is shown only once it is there. A window made again in another's place takes
    /// its position and size.
    fn window_attributes(&self) -> winit::window::WindowAttributes {
        let attributes = Window::default_attributes()
            .with_title(if self.options.args.is_empty() {
                PRODUCT.to_string()
            } else {
                format!("{PRODUCT} - {}", self.options.args)
            })
            .with_inner_size::<winit::dpi::Size>(match (self.place, self.options.size) {
                (Some((_, size)), _) => size.into(),
                (None, Some((w, h))) => winit::dpi::PhysicalSize::new(w, h).into(),
                (None, None) => winit::dpi::LogicalSize::new(1280.0, 720.0).into(),
            })
            .with_resizable(self.options.size.is_none())
            .with_window_icon(logo::window_icon(32))
            .with_theme(blank::DARK)
            .with_visible(false);
        match (self.place, self.options.at) {
            (Some((position, _)), _) => attributes.with_position(position),
            (None, Some((x, y))) => attributes.with_position(winit::dpi::PhysicalPosition::new(x, y)),
            (None, None) => attributes,
        }
    }

    /// Makes the scene's window and its renderer, with the API asked for - or, where it cannot be had, the next that
    /// can, which the panel then says.
    fn create_gfx(&mut self, event_loop: &ActiveEventLoop, visible: bool) -> Gfx {
        // The API asked for first, then the others: Vulkan, Direct3D 12 (Windows), OpenGL, and Nagare's software
        // renderer last.
        let mut order = vec![self.api];
        for api in Api::ORDER {
            if api.available() && !order.contains(&api) {
                order.push(api);
            }
        }
        let mut failed = Vec::new();
        for api in order {
            match self.try_gfx(event_loop, api, visible) {
                Ok(gfx) => {
                    if !failed.is_empty() {
                        self.api_note = format!("{}; drawing with {}", failed.join("; "), api.name());
                        eprintln!("{}", self.api_note);
                    }
                    self.api = api;
                    return gfx;
                }
                Err(e) => failed.push(format!("{} could not start ({e})", api.name())),
            }
        }
        panic!("nothing could draw: {}", failed.join("; "));
    }

    /// The window and its renderer with `api`, or why it could not be made. A panic while making it - a driver that
    /// takes no program - is caught and counts as a failure.
    fn try_gfx(&mut self, event_loop: &ActiveEventLoop, api: Api, visible: bool) -> Result<Gfx, String> {
        // NAGARE_FAIL (opengl, vulkan, d3d12, software, gpuwave) makes them fail, to try the fallbacks.
        if forced_failure(api.id()) {
            return Err("failed on purpose (NAGARE_FAIL)".into());
        }
        // Made hidden, then shown black before the renderer starts, which takes a second or two (blank.rs).
        let shown = |window: &Window| {
            blank::prepare(window);
            if visible {
                blank::show(window);
            }
        };
        let made = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| -> Result<Gfx, String> {
            if api == Api::Software {
                let window = event_loop.create_window(self.window_attributes()).map_err(|e| e.to_string())?;
                shown(&window);
                return self.build_soft(event_loop, window);
            }
            if api.backend().is_some() {
                let window = event_loop.create_window(self.window_attributes()).map_err(|e| e.to_string())?;
                shown(&window);
                return self.build_vk(event_loop, window, api);
            }
            let template = ConfigTemplateBuilder::new().with_alpha_size(8);
            let (window, config) = DisplayBuilder::new()
                .with_window_attributes(Some(self.window_attributes()))
                .build(event_loop, template, |configs| {
                    // A hardware one - Windows also offers its OpenGL 1.1 software renderer - and, as the page's canvas,
                    // without multisampling where it can.
                    configs.min_by_key(|c| (!c.hardware_accelerated(), c.num_samples())).unwrap()
                })
                .map_err(|e| format!("no OpenGL configuration: {e}"))?;
            let window = window.ok_or("no window")?;
            shown(&window);
            let surface_attributes = window.build_surface_attributes(Default::default()).map_err(|e| e.to_string())?;
            let surface =
                unsafe { config.display().create_window_surface(&config, &surface_attributes) }.map_err(|e| e.to_string())?;
            Ok(self.build_gl(event_loop, window, config, surface))
        }));
        made.unwrap_or_else(|p| Err(panic_message(&*p)))
    }

    /// The overlay and the report's timings, and the gear's image in the scene window's egui.
    fn finish_gfx(&mut self, back: Back, kind: Api, window: Window, gl: Option<Arc<glow::Context>>, api: String, renderer: String) -> Gfx {
        #[cfg(windows)]
        {
            self.display = Self::hwnd(&window).and_then(|h| display::of_window(h as isize));
        }
        let shown = self.display.as_ref().map(|d| format!("; display {}", d.describe())).unwrap_or_default();
        self.hdr_unmet = match &back {
            Back::Vk(v) if self.native_settings.hdr_output != 0.0 && !v.hdr_output && self.display.as_ref().is_some_and(|d| d.hdr) => {
                Some(if kind == Api::Vulkan && cfg!(windows) {
                    "Windows runs this display in HDR, but the Vulkan driver offers no HDR surface for it - only for the displays it drives itself. Switch to Direct3D 12 under Resources to draw HDR here."
                } else {
                    "Windows runs this display in HDR, but this renderer is offered no HDR surface for it, so the scene is drawn in SDR."
                })
            }
            _ => None,
        };
        eprintln!("{api}, {renderer}{shown}");
        let mut perf = Perf::new(self.options.perf_overlay, gl);
        if self.options.report.is_some() {
            perf.record(true);
        }
        let ctx = match &back {
            Back::Gl(g) => g.egui.egui_ctx.clone(),
            Back::Vk(v) => v.egui.ctx.clone(),
            Back::Soft(s) => s.egui.ctx.clone(),
        };
        let gear = decode_png(logo::png(GEAR_LOGO)).map(|image| ctx.load_texture("gear", image, egui::TextureOptions::LINEAR));
        let update_logo = decode_png(UPDATE_LOGO).map(|image| ctx.load_texture("update logo", image, egui::TextureOptions::LINEAR));
        self.generation += 1;
        Gfx { back, kind, window, gear, update_logo, perf, api_base: api.clone(), api, renderer }
    }

    /// Everything that draws into the window with OpenGL: the context and all it holds. Made with the window, and made
    /// again when the scene comes back from a stop, which drops it all to free the GPU's memory.
    fn build_gl(
        &mut self,
        event_loop: &ActiveEventLoop,
        window: Window,
        config: glutin::config::Config,
        surface: Surface<WindowSurface>,
    ) -> Gfx {
        let raw = window.window_handle().ok().map(|h| h.as_raw());
        let display = config.display();
        let context_attributes = ContextAttributesBuilder::new()
            .with_profile(GlProfile::Core)
            .with_context_api(ContextApi::OpenGl(Some(Version::new(3, 3))))
            .build(raw);
        let context = unsafe { display.create_context(&config, &context_attributes) }.expect("OpenGL 3.3 context");
        let context = context.make_current(&surface).expect("make current");
        let size = window.inner_size();
        if let (Some(w), Some(h)) = (NonZeroU32::new(size.width), NonZeroU32::new(size.height)) {
            surface.resize(&context, w, h);
        }
        let gl = Arc::new(unsafe { glow::Context::from_loader_function_cstr(|s| display.get_proc_address(s)) });
        let (api, renderer) = unsafe {
            let v = gl.version();
            let api = format!("OpenGL {}.{} core ({})", v.major, v.minor, gl.get_parameter_string(glow::VERSION));
            (api, gl.get_parameter_string(glow::RENDERER))
        };
        let egui = egui_glow::EguiGlow::new(event_loop, gl.clone(), None, Some(window.scale_factor() as f32), true);
        let spline = SplineLayer::new(&gl);
        let particles = ParticlesLayer::new(&gl, sim::POOL);
        let overlay = egui_glow::Painter::new(gl.clone(), "", None, false).expect("overlay painter");
        let blur = Blur::new(&gl);
        let sharpen = sharpen::Sharpen::new(&gl);
        let maru = maru::MaruGl::new(&gl);
        let disco = disco::DiscoGl::new(&gl);
        let sun = sunglint::SunGl::new(&gl);
        let fxaa = antialias::Fxaa::new(&gl);
        let upscale = antialias::Upscale::default();
        let back = Back::Gl(Box::new(GlBack { config, surface, context, gl: gl.clone(), egui, overlay, spline, particles, blur, sharpen, fxaa, upscale, maru, disco, sun, logo: None }));
        self.finish_gfx(back, Api::OpenGl, window, Some(gl), api, renderer)
    }

    /// Everything that draws into the window through wgpu: with `api`, Vulkan (Metal on macOS) or Direct3D 12.
    fn build_vk(&mut self, event_loop: &ActiveEventLoop, window: Window, api: Api) -> Result<Gfx, String> {
        let backend = api.backend().ok_or("not a wgpu renderer")?;
        // The device made as the app started, if it was; one that failed is made again here, to say why.
        let prepared = self.vk_prepared.take().and_then(|job| job.join().ok()?.ok());
        let mut vk = vk::VkGfx::new(event_loop, &window, prepared, backend, self.native_settings.hdr_output != 0.0)?;
        if forced_failure("gpuwave") {
            vk.fail_wave("failed on purpose (NAGARE_FAIL)");
        }
        let (name, renderer) = (vk.api.clone(), vk.renderer.clone());
        if let Some(e) = vk.wave_error() {
            eprintln!("the wave's program on the GPU: {e}; the CPU builds the wave");
        }
        Ok(self.finish_gfx(Back::Vk(Box::new(vk)), api, window, None, name, renderer))
    }

    /// The software renderer's window: Nagare's own renderer on the CPU, no graphics device (softgfx.rs).
    fn build_soft(&mut self, event_loop: &ActiveEventLoop, window: Window) -> Result<Gfx, String> {
        let back = softgfx::SoftBack::new(event_loop, &window)?;
        let (api, renderer) = softgfx::SoftBack::names();
        Ok(self.finish_gfx(Back::Soft(Box::new(back)), Api::Software, window, None, api, renderer))
    }

    /// Puts black on the scene's window and shows it, behind the icons, without drawing the scene: Nagare started in a
    /// session no one can see yet, and its first frame waits for its user. Black is what the XMB's start begins from.
    #[cfg(windows)]
    fn darkness(&mut self) {
        let Some(gfx) = &mut self.gfx else { return };
        match &mut gfx.back {
            Back::Gl(g) => unsafe {
                let size = gfx.window.inner_size();
                g.gl.bind_framebuffer(glow::FRAMEBUFFER, None);
                g.gl.viewport(0, 0, size.width as i32, size.height as i32);
                g.gl.disable(glow::SCISSOR_TEST);
                g.gl.clear_color(0.0, 0.0, 0.0, 1.0);
                g.gl.clear(glow::COLOR_BUFFER_BIT);
                let _ = g.surface.swap_buffers(&g.context);
            },
            Back::Vk(v) => v.black(),
            Back::Soft(s) => {
                if let Err(e) = s.blit.frame(&gfx.window, |buffer, w, h| buffer[..w * h].fill(0)) {
                    eprintln!("darkness: {e}");
                }
            }
        }
        if let Some(w) = &mut self.wallpaper {
            w.frame_presented();
        }
    }

    /// Stops drawing and frees what the GPU holds for the scene: a black frame is shown, then the renderer, and with it
    /// every texture, buffer and program, is dropped. The window stays, black, until `rebuild_gfx` - or, with `hide`
    /// (behind the icons only), goes too: shrunk to a pixel while the renderer still holds it, so that the driver
    /// gives up the buffers it held for it, then hidden.
    fn free_gfx(&mut self, hide: bool) {
        self.close_settings_now();
        self.close_extras();
        #[cfg(windows)]
        self.retire(true);
        let Some(gfx) = self.gfx.take() else { return };
        let Gfx { back, window, mut perf, .. } = gfx;
        #[cfg(not(windows))]
        let _ = hide;
        #[cfg(windows)]
        let shrink = hide && self.wallpaper.is_some();
        #[cfg(windows)]
        if shrink {
            if let Some(hwnd) = Self::hwnd(&window) {
                self.shrunk = wallpaper::shrink(hwnd);
            }
        }
        self.options.perf_overlay = perf.level;
        perf.destroy();
        match back {
            Back::Gl(mut g) => {
                #[cfg(windows)]
                if shrink {
                    let one = NonZeroU32::new(1).unwrap();
                    g.surface.resize(&g.context, one, one);
                }
                unsafe {
                    let size = window.inner_size();
                    g.gl.bind_framebuffer(glow::FRAMEBUFFER, None);
                    g.gl.viewport(0, 0, size.width as i32, size.height as i32);
                    g.gl.disable(glow::SCISSOR_TEST);
                    g.gl.clear_color(0.0, 0.0, 0.0, 1.0);
                    g.gl.clear(glow::COLOR_BUFFER_BIT);
                    g.gl.finish();
                }
                let _ = g.surface.swap_buffers(&g.context);
                g.overlay.destroy();
                g.egui.destroy();
                let GlBack { config, surface, context, .. } = *g;
                let _ = context.make_not_current();
                self.stash = Some(Stash { window, gl: Some((config, surface)) });
            }
            Back::Vk(mut v) => {
                // While gpuParticles runs the pool on the GPU the simulation holds only its life column: the whole pool
                // is read back before the backend goes, so that the next one is given the pool as the scene left off,
                // not the slots' states at birth. (One lost outright cannot be read; the next then starts from birth.)
                if self.drawn.gpu_particles != 0.0 && !forced_failure("gpuparticles") && v.particles_resident() {
                    if let Some(mut task) = v.particle_task() {
                        particles_sim::GpuTask::read_full(&mut task, self.sim.particles.pool_mut());
                    }
                }
                #[cfg(windows)]
                if shrink {
                    v.resize(1, 1);
                }
                v.black();
                drop(v);
                self.stash = Some(Stash { window, gl: None });
            }
            Back::Soft(s) => {
                drop(s);
                self.stash = Some(Stash { window, gl: None });
            }
        }
    }

    /// Takes the window a new renderer's replaced from behind the icons and drops its renderer: once the new one shows -
    /// it has drawn its first frame, or the scene is no longer the wallpaper - or after RETIRE_AFTER, or at once with
    /// `now` (a stop, another renderer, the end).
    #[cfg(windows)]
    fn retire(&mut self, now: bool) {
        let Some(r) = &self.retiring else { return };
        let shown = self.wallpaper.as_ref().is_none_or(|w| !w.hidden());
        if now || shown || r.since.elapsed() >= RETIRE_AFTER {
            let r = self.retiring.take().unwrap();
            let why = if shown { "the new one shows" } else if now { "at once" } else { "the new one never drew" };
            eprintln!("the window replaced behind the icons went after {:.2} s: {why}", r.since.elapsed().as_secs_f64());
            // While a scene window stands shown behind the icons in its place, the desktop's own wallpaper is left as
            // it is; otherwise - the scene no longer the wallpaper, or its new window never drawn - it is redrawn where
            // the old window was.
            if self.wallpaper.as_ref().is_some_and(|w| !w.hidden()) {
                r.wallpaper.withdraw();
            } else {
                r.wallpaper.detach(false);
            }
            drop(r.gfx);
        }
    }

    /// The scene's clock in the frame under way, `wall` seconds on the app's: the app's less when the scene last started
    /// over. A test's counts the frames since, so that its steps are the very ones a start without the warning takes.
    fn scene_clock(&self, wall: f64) -> f64 {
        match &self.options.test {
            Some(t) => self.frames.saturating_sub(1).saturating_sub(self.epoch_frame) as f64 * t.dt,
            None => (wall - self.epoch).max(0.0),
        }
    }

    /// Starts the scene over for the XMB's start played again, at `wall` on the app's clock: every simulation, clock and
    /// eased state made again as at the app's start - the wave's lines and lattice, the particles (seeded in a test),
    /// the scene's sets and moments, the music's response, the boot logo, maru-chan, the lanterns, the disco ball, the
    /// sun and its clouds, the pokes' bounce - and the scene's clock started again from 0, so that the start after the
    /// epilepsy warning, the intro or the benchmark is the very one a start without them shows (in a test, to the byte).
    /// The settings, their locks and what the theme last wrote, the input and the renderer stay; the renderer's own
    /// eased state starts again on its next frame (`restart_render`). The simulations' start takes a tenth of a second
    /// or so: they are made ahead, on a thread, while the warning or the intro stands (`spare_sim`), and if they are
    /// not done the scene's clock starts once they are, so the start loses none of its frames.
    fn restart_scene(&mut self, wall: f64, index: u64) {
        let made = Instant::now();
        let seed = self.options.test.as_ref().map(|_| 1);
        self.sim = self.spare_sim.take().unwrap_or_else(|| Later::spawn("simulations' start again", move || Sim::new(seed)));
        // Made, if the thread had not finished: the clock below waits for it.
        let _ = &*self.sim;
        self.themes.restart();
        self.time = 0.0;
        self.last = None;
        self.steps = (0, 0);
        self.poke = Poke::default();
        self.audio_response = audio::Response::default();
        self.season_pass = scene::SeasonPass::default();
        self.boot_logo = None;
        self.maru_chan = maru::Maru::default();
        self.maru_heard = maru::Heard::default();
        self.lanterns = lantern::Lanterns::default();
        self.disco = disco::Disco::default();
        self.sun_glint = None;
        self.sun_ease = sunglint::SunEase::default();
        self.stars = sunglint::Stars::default();
        self.clouds = sunglint::Clouds::default();
        self.wave_light = wavelight::WaveLight::default();
        self.restart_render = true;
        // A test's clock counts frames, which the making does not take; the wall's goes on meanwhile.
        let making = made.elapsed().as_secs_f64();
        self.epoch = wall + if self.options.test.is_none() { making } else { 0.0 };
        self.epoch_frame = index;
        eprintln!("the scene starts over at {wall:.3} s, for the XMB's start played again ({:.1} ms)", making * 1000.0);
    }

    /// Makes again what `free_gfx` dropped, with the API it had.
    fn rebuild_gfx(&mut self, event_loop: &ActiveEventLoop) {
        let Some(Stash { window, gl }) = self.stash.take() else { return };
        #[cfg(windows)]
        if let (Some(r), Some(hwnd)) = (self.shrunk.take(), Self::hwnd(&window)) {
            wallpaper::restore(hwnd, r);
        }
        let gfx = match gl {
            Some((config, surface)) => self.build_gl(event_loop, window, config, surface),
            None if self.api == Api::Software => match self.build_soft(event_loop, window) {
                Ok(gfx) => gfx,
                Err(e) => panic!("the software renderer could not start again: {e}"),
            },
            None => match self.build_vk(event_loop, window, self.api) {
                Ok(gfx) => gfx,
                Err(e) => {
                    eprintln!("{}: {e}", self.api.name());
                    self.api_note = format!("{} could not start again ({e})", self.api.name());
                    self.api = self.api.next();
                    self.remake_gfx(event_loop);
                    return;
                }
            },
        };
        self.gfx = Some(gfx);
        self.last = None;
        self.wall_last = None;
        self.choose_pacing();
    }

    /// Makes the window and its renderer afresh, with the API asked for, in the place of the old ones: behind the icons
    /// again if the scene was there, the settings window opened again if it was open.
    fn remake_gfx(&mut self, event_loop: &ActiveEventLoop) {
        let reopen = self.settings_window.is_some();
        self.close_settings_now();
        self.close_extras();
        #[cfg(windows)]
        self.retire(true);
        #[cfg(windows)]
        let mut old_wallpaper = self.wallpaper.take();
        #[cfg(windows)]
        let was_wallpaper = old_wallpaper.is_some();
        #[cfg(not(windows))]
        let was_wallpaper = false;
        if let Some(mut gfx) = self.gfx.take() {
            if !was_wallpaper {
                self.place = gfx.window.outer_position().ok().map(|p| (p, gfx.window.inner_size()));
            }
            self.options.perf_overlay = gfx.perf.level;
            gfx.perf.destroy();
            if let Back::Gl(g) = &mut gfx.back {
                g.overlay.destroy();
                g.egui.destroy();
            }
            // The particle pool the GPU ran goes on with the next renderer: read back, as `free_gfx` reads it.
            if let Back::Vk(v) = &mut gfx.back {
                if self.drawn.gpu_particles != 0.0 && !forced_failure("gpuparticles") && v.particles_resident() {
                    if let Some(mut task) = v.particle_task() {
                        particles_sim::GpuTask::read_full(&mut task, self.sim.particles.pool_mut());
                    }
                }
            }
            // Behind the icons the old window stays up, its last frame in it, until the new one has drawn its first:
            // its hotkey goes to the new one.
            #[cfg(windows)]
            if let Some(w) = old_wallpaper.take() {
                if let Some(hwnd) = Self::hwnd(&gfx.window) {
                    wallpaper::unregister_hotkey(hwnd);
                }
                self.retiring = Some(Retiring { gfx, wallpaper: w, since: Instant::now() });
            }
        }
        #[cfg(windows)]
        if let Some(w) = old_wallpaper {
            w.detach(false);
        }
        self.stash = None;
        #[cfg(windows)]
        {
            self.shrunk = None;
        }
        let mut gfx = self.create_gfx(event_loop, !was_wallpaper);
        self.place = None;
        // The backdrop goes on as it stood, rather than easing in from black.
        match &mut gfx.back {
            Back::Gl(g) => g.spline.settle_backdrop(),
            Back::Vk(v) => v.settle_backdrop(),
            Back::Soft(s) => s.scene.settle_backdrop(),
        }
        #[cfg(windows)]
        if let Some(hwnd) = Self::hwnd(&gfx.window).filter(|_| self.options.test.is_none()) {
            wallpaper::register_hotkey(hwnd);
        }
        self.gfx = Some(gfx);
        #[cfg(windows)]
        if was_wallpaper {
            self.toggle_wallpaper();
        }
        if reopen {
            self.settings_request = Some(None);
        }
        self.last = None;
        self.wall_last = None;
        self.choose_pacing();
    }

    /// Switches the scene to the API the Resources tab now asks for, if it is not the one drawing.
    fn follow_api(&mut self, event_loop: &ActiveEventLoop) {
        // Back to the best renderer, as `watch_renderer` asks: the window made again with the renderer asked for, then,
        // if that is what draws now or the drivers changed, the benchmark again, short.
        if let Some(drivers_changed) = self.recover.take() {
            let before = self.gfx.as_ref().map(|g| g.kind);
            let worse = !self.drawing_best();
            if worse {
                eprintln!("trying {} again", self.api_setting.name());
                self.api = self.api_setting;
                self.api_note.clear();
                self.remake_gfx(event_loop);
            }
            let better = worse && self.drawing_best();
            if better {
                let after = self.gfx.as_ref().map(|g| g.kind);
                self.recovered = Some(match (before, after) {
                    (Some(b), Some(a)) if a != b => format!("Drawing with {} again, in place of {}.", a.name(), b.name()),
                    _ => "Building the wave on the GPU again.".to_string(),
                });
            }
            if better || drivers_changed {
                let wall = self.start.elapsed().as_secs_f64();
                // Once the first start's has run, a benchmark is short.
                self.start_intro(wall, true, self.machine.fps.is_some(), false);
            }
            return;
        }
        // A wgpu device that stopped working - an error outside a scope, the device lost - gives way to the next.
        let failure = match self.gfx.as_ref().map(|g| &g.back) {
            Some(Back::Vk(v)) => v.failure(),
            _ => None,
        };
        if let Some(e) = failure {
            let from = self.api;
            self.api = from.next();
            eprintln!("{} failed ({e}); switching to {}", from.name(), self.api.name());
            self.remake_gfx(event_loop);
            self.api_note = format!("{} failed ({e}); drawing with {}", from.name(), self.api.name());
            return;
        }
        // HDR output on or off: the surface's format changes with it, so the window is made again.
        let want_hdr = self.native_settings.hdr_output != 0.0;
        match self.hdr_wanted {
            None => self.hdr_wanted = Some(want_hdr),
            Some(had) if had != want_hdr => {
                self.hdr_wanted = Some(want_hdr);
                if self.gfx.as_ref().is_some_and(|g| g.kind.backend().is_some()) {
                    eprintln!("HDR output {}: making the window again", if want_hdr { "on" } else { "off" });
                    self.remake_gfx(event_loop);
                }
            }
            _ => {}
        }
        // shaderChecks on or off: the programs are made with the renderer, so it is made again (vk/gpu.rs).
        let want_checks = self.native_settings.shader_checks != 0.0;
        if want_checks != self.shader_checks {
            self.shader_checks = want_checks;
            vk::gpu::set_shader_checks(want_checks);
            if self.gfx.as_ref().is_some_and(|g| g.kind.backend().is_some()) {
                eprintln!("shader checks {}: making the renderer again", if want_checks { "on" } else { "off" });
                self.remake_gfx(event_loop);
            }
        }
        let wanted = Api::from_setting(self.native_settings.renderer);
        if wanted == self.api_setting {
            return;
        }
        self.api_setting = wanted;
        // Chosen in the panel: the config keeps it now.
        self.renderer_saved = None;
        self.api = wanted;
        self.api_note.clear();
        if self.gfx.as_ref().is_some_and(|g| g.kind != wanted) {
            eprintln!("switching to {}", wanted.name());
            self.remake_gfx(event_loop);
        }
    }

    /// Works out the pacing from the cap and the refresh rate of the monitor the window is on, and sets the swap
    /// interval it needs - under Vulkan, whether frames wait for the display.
    fn choose_pacing(&mut self) {
        let cap = self.cap();
        let free = self.options.test.is_some() || self.benchmarking();
        let Some(gfx) = &mut self.gfx else { return };
        let hz = gfx.window.current_monitor().and_then(|m| m.refresh_rate_millihertz()).map(|mhz| mhz as f64 / 1000.0);
        self.refresh_hz = hz;
        self.pacing = match (cap, hz) {
            (None, _) if free => Pacing::Free,
            (None, hz) => Pacing::Vsync { hz },
            (Some(fps), Some(hz)) if (hz / fps).round() >= 1.0 && {
                let every = (hz / fps).round();
                (hz / every - fps).abs() <= fps * 0.02
            } =>
            {
                Pacing::Divided { every: (hz / fps).round() as u32, hz }
            }
            (Some(fps), _) => Pacing::Timer { period: 1.0 / fps, next: None },
        };
        match &mut gfx.back {
            Back::Gl(g) => {
                let interval = match self.pacing {
                    // Divided uses an ordinary every-refresh vsync and divides on the CPU (the deadline pacing below):
                    // drivers widely ignore swap intervals > 1, especially on high-refresh displays under DWM, which
                    // left the rate at period/0.9 (e.g. 66 fps for a 60 fps cap on 240 Hz).
                    Pacing::Vsync { .. } | Pacing::Divided { .. } => SwapInterval::Wait(NonZeroU32::new(1).unwrap()),
                    Pacing::Timer { .. } | Pacing::Free => SwapInterval::DontWait,
                };
                if let Err(e) = g.surface.set_swap_interval(&g.context, interval) {
                    eprintln!("swap interval: {e}");
                }
            }
            Back::Vk(v) => v.set_vsync(matches!(self.pacing, Pacing::Vsync { .. } | Pacing::Divided { .. })),
            // A blit waits for nothing: the clock paces it, at the refresh rate where no cap is set.
            Back::Soft(_) => {
                if let Pacing::Vsync { hz } = self.pacing {
                    self.pacing = Pacing::Timer { period: 1.0 / hz.unwrap_or(60.0), next: None };
                }
            }
        }
        // A rate held low enough that the simulations' four steps a frame would slow the scene runs as many as its
        // period holds, so that the scene keeps the clock's pace - under the software renderer, whose caps go so low.
        let software = matches!(gfx.back, Back::Soft(_));
        let steps = match (software, cap) {
            (true, Some(fps)) if fps > 0.0 => (60.0 / fps).ceil() + 1.0,
            _ => 0.0,
        };
        nagare_scene::sim::set_frame_steps(steps);
    }

    /// The frame's HDR look (hdr.rs): what the settings ask, given the display's peak and whether the renderer has an
    /// HDR surface. OpenGL draws into the window's 8 bits, so of the previews only the clipping one is possible there.
    fn hdr_look(&self, gfx: &Gfx) -> Option<hdr::Hdr> {
        let output = matches!(&gfx.back, Back::Vk(v) if v.hdr_output);
        let peak = self.display.as_ref().filter(|d| d.hdr).map(|d| d.max_nits);
        let look = hdr::look(&self.native_settings, peak, output)?;
        Some(if matches!(gfx.back, Back::Gl(_)) { hdr::Hdr { out: hdr::Out::Sdr, ..look } } else { look })
    }

    #[cfg(windows)]
    fn hwnd(window: &Window) -> Option<windows_sys::Win32::Foundation::HWND> {
        match window.window_handle().ok()?.as_raw() {
            raw_window_handle::RawWindowHandle::Win32(h) => Some(h.hwnd.get() as _),
            _ => None,
        }
    }

    /// Puts the scene behind the desktop icons, or brings it back as a window - with the panel in it, if the settings
    /// window was open.
    #[cfg(windows)]
    fn toggle_wallpaper(&mut self) {
        let Some(gfx) = &self.gfx else { return };
        self.gear = None;
        if let Some(w) = self.wallpaper.take() {
            w.detach(true);
            // winit's own idea of the window, hidden if it was made to go straight behind the icons, catches up.
            gfx.window.set_visible(true);
            gfx.window.focus_window();
            self.ui_visible = self.options.ui || self.settings_window.is_some();
            self.close_settings = true;
        } else if let Some(hwnd) = Self::hwnd(&gfx.window) {
            match wallpaper::Wallpaper::attach(hwnd, self.drawn.monitors.round() == 1.0) {
                Ok(w) => {
                    self.wallpaper = Some(w);
                    wallpaper::watch_clicks();
                    wallpaper::take_clicks();
                    self.right_press = None;
                    self.ui_visible = false;
                    self.input.blur();
                }
                Err(e) => {
                    eprintln!("wallpaper: {e}");
                    gfx.window.set_visible(true);
                    self.ui_visible = self.options.ui;
                }
            }
        }
        self.choose_pacing();
    }

    /// Opens or closes the settings: their own window while the scene is the wallpaper, the panel over the scene
    /// otherwise. `near` is where on the screen they were asked for.
    fn toggle_settings(&mut self, near: Option<(i32, i32)>) {
        if self.is_wallpaper() {
            if self.settings_window.is_some() {
                self.close_settings = true;
            } else {
                self.settings_request = Some(near);
            }
        } else {
            self.ui_visible = !self.ui_visible;
        }
    }

    /// Whether the settings are open, or about to be.
    fn settings_open(&self) -> bool {
        if self.is_wallpaper() {
            self.settings_window.is_some() || self.settings_request.is_some()
        } else {
            self.ui_visible
        }
    }

    /// How far from the run's first poke the others may land, in the window's pixels: the poke shield's radius, so
    /// that only clicks in one place count, never clicks and drags about the desktop. `scale` is the window's scale
    /// factor, handed in as the poke's size is.
    fn poke_reach(scale: f64) -> f64 {
        shield::RADIUS * scale
    }

    /// A click on the scene, at (x, y) in its window's pixels and `screen` on the screen, the window `size` pixels
    /// across and down at a scale factor of `scale`: counted with the ones just before it - quick enough, and near the
    /// run's first - it bounces the camera, and the pokesToOpen-th opens the settings. 0 pokes turns it off. The size
    /// and the scale are handed in because the desktop's clicks are heard inside the frame, while `gfx` is out of its
    /// slot for the drawing: looked up there, they would not be found.
    fn poke(&mut self, now: f64, x: f64, y: f64, screen: Option<(i32, i32)>, size: (u32, u32), scale: f64) {
        self.press_wave(x, y, size);
        let wanted = self.native_settings.pokes_to_open.round().max(0.0) as u32;
        if wanted == 0 || self.settings_open() {
            self.poke.count = 0;
            return;
        }
        let (fx, fy) = self.poke.from;
        if now - self.poke.last > POKE_GAP || (x - fx).hypot(y - fy) > Self::poke_reach(scale) {
            self.poke.count = 0;
        }
        let from = if self.poke.count == 0 { (x, y) } else { self.poke.from };
        // The bounce grows with the pokes: half of pokeBounce at the first, all of it from halfway to the last on.
        let count = self.poke.count + 1;
        let halfway = (wanted.saturating_sub(1) as f64 / 2.0).max(1.0);
        let grown = ((count - 1) as f64 / halfway).min(1.0);
        let bounce = self.native_settings.poke_bounce * (0.5 + 0.5 * grown);
        self.poke = Poke { count, last: now, at: (x, y), from, bounce };
        if self.poke.count >= wanted {
            self.poke.count = 0;
            // The clicks still coming must not land on the settings: a shield where the pointer is (shield.rs). In a
            // window the panel shows at once; behind the icons the settings window takes it as it opens.
            if self.is_wallpaper() {
                self.shield_pending = true;
            } else {
                self.shield = Some((false, shield::Shield::new(x, y, scale, self.start.elapsed().as_secs_f64())));
            }
            // Learnt: the tip saying so is put away for good.
            self.poke_tip = false;
            self.toggle_settings(screen);
        }
    }

    /// A poke's press on the wave: by pokePress, a dent under the pointer at (x, y), in the window's pixels, `size`
    /// across and down, going in over pokePressSec and let go over pokeReleaseSec (`Wave::press`), the surface read to
    /// the screen under the 4th Wall tab's camera when one is set.
    fn press_wave(&mut self, x: f64, y: f64, (width, height): (u32, u32)) {
        let n = &self.native_settings;
        let depth = n.poke_press.max(0.0);
        if depth <= 0.0 || width == 0 || height == 0 {
            return;
        }
        let at = [(2.0 * x / width as f64 - 1.0) as f32, (1.0 - 2.0 * y / height as f64) as f32];
        let aspect = width as f32 / height as f32;
        let view = fourth_wall::view(n, aspect as f64);
        let p11 = 1.0 / (wave::CAMERA.fovy as f32 * 0.5).tan();
        let p00 = p11 / aspect;
        let project = |v: [f32; 4]| -> Option<[f32; 2]> {
            match view {
                None => (v[3] > 1e-4).then(|| [v[0] / v[3], v[1] / v[3]]),
                Some(c) => {
                    // Into the console's view, then the other's, and projected by its scales.
                    let u = c.to_view([v[0] / p00, v[1] / p11, -v[3]]);
                    let (q00, q11) = c.scales(aspect);
                    (-u[2] > 1e-4).then(|| [q00 * u[0] / -u[2], q11 * u[1] / -u[2]])
                }
            }
        };
        self.sim.wave.press(at, depth, n.poke_press_radius, n.poke_press_sec, n.poke_release_sec, &project);
    }

    /// The left button up at (x, y), in the window's pixels (None: off the desktop), the window's scale factor
    /// `scale`: a press dragged away from the run's first poke was a drag, not a poke, and ends the run.
    fn poke_release(&mut self, at: Option<(f64, f64)>, scale: f64) {
        let (fx, fy) = self.poke.from;
        if self.poke.count > 0 && at.is_none_or(|(x, y)| (x - fx).hypot(y - fy) > Self::poke_reach(scale)) {
            self.poke.count = 0;
        }
    }

    /// The pokes still wanted, and how opaque the hint saying so is, while it shows.
    fn poke_hint(&self, now: f64) -> Option<(u32, f32)> {
        let wanted = self.native_settings.pokes_to_open.round().max(0.0) as u32;
        let since = now - self.poke.last;
        (self.poke.count >= POKE_HINT_FROM && self.poke.count < wanted && since < POKE_HINT_SEC)
            .then(|| (wanted - self.poke.count, ((POKE_HINT_SEC - since) / 0.4).clamp(0.0, 1.0) as f32))
    }

    /// How far forward the camera is, the last poke's bounce (pokeBounceSec): a damped spring's answer to a kick, there
    /// at once and eased back, swung past by pokeBounceRebound and settled.
    fn poke_dolly(&self, now: f64) -> f64 {
        let t = now - self.poke.last;
        let n = &self.native_settings;
        let sec = n.poke_bounce_sec.max(0.05);
        if self.poke.last == 0.0 || !(0.0..sec).contains(&t) {
            return 0.0;
        }
        self.poke.bounce * bounce_curve(t / sec, n.poke_bounce_rebound)
    }

    /// The frame's sub-frames: what the pokes and the music move - the eye's dolly and the wave's brightness - sampled
    /// at even moments across the frame, as many as bring it to motionBlurHz (at most wave::MAX_SUBFRAMES), the last at
    /// `now`; one, when nothing moves within the frame.
    fn subframes(&self, now: f64, dt: f64) -> Vec<(f64, f64)> {
        let n = &self.drawn;
        let count = wave::subframe_count(n.motion_blur != 0.0, n.motion_blur_hz, dt);
        let at = |t: f64| {
            let (gain, bounce) = self.audio_response.at(n, t);
            // The pokes are timed on the app's clock, the sub-frames on the scene's.
            (self.poke_dolly(t + self.epoch) + bounce, gain)
        };
        let subframes: Vec<(f64, f64)> = (0..count).map(|i| at(now - dt * (count - 1 - i) as f64 / count as f64)).collect();
        // NAGARE_SUBFRAMES=n draws n sub-frames, unmoved, whatever moves: a check that their sum, averaged, is the
        // frame drawn once.
        if let Some(forced) = std::env::var("NAGARE_SUBFRAMES").ok().and_then(|v| v.parse::<usize>().ok()).filter(|n| *n > 1) {
            return vec![subframes[count - 1]; forced.min(wave::MAX_SUBFRAMES)];
        }
        let last = subframes[count - 1];
        if subframes.iter().all(|s| *s == last) { vec![last] } else { subframes }
    }

    /// Listens to the output while the music holds the scene and something wants it, and lets what is heard move the
    /// wave's brightness and bounce the camera on the beat. Never under --test, whose frames must not depend on it.
    fn listen(&mut self, now: f64, dt: f64) {
        // The bass's flicker is held under half its rate (audio.rs), which the setting is kept to.
        let limit = 0.5 * self.native_settings.bass_rate;
        if self.native_settings.bass_flicker_depth > limit {
            self.native_settings.bass_flicker_depth = limit;
        }
        let n = &self.native_settings;
        let wanted = self.options.test.is_none() && self.music_on && (n.audio_reactive != 0.0 || n.tempo_bounce != 0.0 || n.sub_shake != 0.0 || n.kick_bounce != 0.0);
        if wanted && self.audio.is_none() {
            match audio::AudioWatch::start() {
                Ok(a) => self.audio = Some(a),
                Err(e) => self.audio_text = format!("audio: no thread ({e})"),
            }
        }
        let state = self.audio.as_ref().map(|a| {
            a.want(wanted, &self.native_settings);
            a.state()
        });
        self.audio_response.update(state.as_ref(), &self.native_settings, self.music_on, now, dt, Instant::now());
        if let Some(state) = &state {
            self.audio_text = audio::describe(state, &self.audio_response);
        }
        let r = &self.audio_response;
        self.maru_heard = match &state {
            Some(s) if s.running => maru::Heard {
                listening: true,
                kicks: s.kicks,
                bass: if s.bass_hz.is_some() { r.bass_level as f32 } else { 0.0 },
                bass_hz: s.bass_hz.map_or(0.0, |hz| hz as f32),
                shake_hz: r.shake_hz as f32,
                beat_phase: s.tempo.filter(|t| t.period > 0.0).map_or(0.0, |t| {
                    let now = Instant::now();
                    let since = match now.checked_duration_since(t.beat) {
                        Some(d) => d.as_secs_f64(),
                        None => -t.beat.duration_since(now).as_secs_f64(),
                    };
                    (since / t.period).rem_euclid(1.0) as f32
                }),
                beat_sure: s.tempo.filter(|t| t.period > 0.0).map_or(0.0, |t| t.confidence as f32),
            },
            _ => maru::Heard::default(),
        };
        self.audio_mood = state.as_ref().filter(|_| self.overlay_music).map(|s| audio::mood(s, &self.audio_response, Instant::now()));
    }

    /// While the scene is the wallpaper, reads the mouse off the desktop and hands it on as the window's own events
    /// would be: moves and the left button's drags, read each frame, and the clicks, heard as they happen
    /// (`wallpaper::watch_clicks`): a left click on the gear opens the settings, and a right click shows the gear where
    /// the button went down, once it comes up.
    #[cfg(windows)]
    fn desktop_pointer(&mut self, window: &Window, now: f64, width: f64, height: f64, scale: f64) {
        let Some(hwnd) = Self::hwnd(window) else { return };
        if self.wallpaper.is_none() {
            return;
        }
        let size = window.inner_size();
        for click in wallpaper::take_clicks() {
            let at = wallpaper::to_client(hwnd, click.screen).filter(|_| click.over_desktop);
            match (click.right, click.down) {
                (false, true) => {
                    if let Some((x, y)) = at {
                        if self.card_click(x, y) || self.tip_dismissed_by(x, y) {
                            self.left_taken = true;
                        } else if self.gear.as_ref().is_some_and(|g| g.hit(x, y, scale)) {
                            let near = self.gear.take().and_then(|g| g.screen);
                            self.toggle_settings(near);
                            self.left_taken = true;
                        } else {
                            self.gear = None;
                            // A click on an icon is the icon's, and breaks the run of pokes.
                            if click.on_icon {
                                self.poke.count = 0;
                            } else if click.over_desktop {
                                self.poke(now, x, y, Some(click.screen), (size.width, size.height), scale);
                            }
                        }
                    }
                }
                (true, true) => {
                    self.gear = None;
                    self.right_press = at.map(|(x, y)| (x, y, Some(click.screen)));
                }
                (true, false) => {
                    if let (Some((x, y, screen)), true) = (self.right_press.take(), click.over_desktop) {
                        if self.native_settings.logo_on_right_click != 0.0 {
                            self.gear = Some(Gear { x, y, screen, at: now });
                        }
                    }
                }
                (false, false) => self.poke_release(at, scale),
            }
        }
        let Some(p) = wallpaper::pointer(hwnd) else { return };
        let (was_left, _, was_over) = self.desktop;
        if p.over_desktop {
            self.input.moved(p.x, p.y, width, height, false);
        } else if was_over {
            self.input.left();
        }
        if p.left && !was_left && p.over_desktop && !self.left_taken {
            self.input.press(p.x, p.y);
        }
        if !p.left {
            if was_left {
                self.input.release();
            }
            self.left_taken = false;
        }
        self.desktop = (p.left, p.right, p.over_desktop);
    }

    /// Follows the system's media sessions for autoMusic: what they say, and whether the music scene should play.
    fn auto_music(&mut self, now: f64) -> bool {
        let mode = self.native_settings.auto_music.round() as i32;
        if mode == 0 {
            self.media_text = "Off".to_string();
            return false;
        }
        let watch = self.media.get_or_insert_with(MediaWatch::start);
        let (detected, text) = match watch.status() {
            Ok(s) if s.sessions == 0 => (false, "Media: no session".to_string()),
            Ok(s) => {
                let state = if s.playing { "playing" } else { "not playing" };
                (if mode == 1 { s.playing } else { true }, format!("Media: {state} ({}, {} session(s))", s.app, s.sessions))
            }
            Err(e) => (false, format!("Media: {e}")),
        };
        if detected {
            self.music_until = now + self.native_settings.auto_music_hold.max(0.0);
        }
        let on = detected || now < self.music_until;
        self.media_text = if on { format!("{text} - music scene on") } else { text };
        on
    }

    /// The panel, with the app's header, laid out in `ctx`: the scene's own window's (`standalone` false) or the
    /// settings window's.
    #[allow(clippy::too_many_arguments)]
    fn panel_ui(
        &mut self,
        ctx: &egui::Context,
        perf_level: &mut u8,
        api: &str,
        renderer: &str,
        clock: NaiveDateTime,
        shows: NaiveDateTime,
        ae_state: crate::auto_exposure::Reading,
        look: Option<metering::Look>,
        root: Option<&mut egui::Ui>,
    ) -> panel::Actions {
        let standalone = root.is_some();
        let is_wallpaper = self.is_wallpaper();
        let pacing = if self.soft_why.is_empty() { self.pacing.describe() } else { format!("{}; {}", self.pacing.describe(), self.soft_why) };
        let benchmark = match self.machine.fps {
            Some(fps) => format!("the benchmark measured {fps:.0} fps, uncapped{}", if self.machine.renderer.is_empty() { String::new() } else { format!(", with {}", self.machine.renderer) }),
            None => "the benchmark has not run yet".to_string(),
        };
        self.panel.held = self.held.clone();
        self.panel.streamer = self.recorder.is_some();
        let auto_cap = self.auto_cap();
        let (update_status, update_link) = self.update_text();
        let auto_before = self.update_auto;
        let update_ready = match self.updater.status() {
            update::Status::Ready { version, .. } if self.update_installable() => Some(version),
            _ => None,
        };
        let mut header = panel::Header {
            fps: self.fps,
            wallpaper_available: cfg!(windows),
            api,
            renderer,
            clock,
            shows,
            time_override: &mut self.time_override,
            perf_level,
            maru: &mut self.maru_time,
            fps_cap: &mut self.max_fps,
            fps_auto: &mut self.fps_auto,
            refresh_hz: self.refresh_hz,
            auto_cap,
            benchmark: &benchmark,
            fps_source: self.fps_source,
            pacing: &pacing,
            ae_state,
            display: self.display.as_ref().map_or_else(|| "display: not reported".to_string(), |d| format!("display: {}", d.describe())),
            vulkan: !api.starts_with("OpenGL"),
            hdr_unmet: self.hdr_unmet,
            software: api.starts_with("Software"),
            metering: &mut self.metering.on,
            pretend_open: self.extras.iter().any(|x| x.monitor.is_none()),
            other_monitors: self.extras.iter().filter(|x| x.monitor.is_some()).count(),
            ae_look: look,
            ae_snapshot: self.metering.snapshot.as_ref(),
            args: &self.options.args,
            config_path: &config::display_path(),
            config_status: &self.config_status,
            media: &self.media_text,
            firmware: &self.firmware,
            boot_image: &self.boot_image_text,
            boot_image_picking: self.boot_image_pick.is_some(),
            audio: &self.audio_text,
            is_wallpaper,
            standalone,
            // The settings window's egui and the scene's each hold their own textures.
            surface: if standalone { 2 * self.settings_count + 1 } else { 2 * self.generation },
            api_note: &self.api_note,
            processes: &mut self.processes,
            process_running: &self.process_running,
            resources: &self.resources,
            autostart: &self.autostart,
            season: &self.season_text,
            season_month: self.season_month,
            recorder: self.recorder.as_deref().unwrap_or(""),
            update_auto: &mut self.update_auto,
            update_channel: self.native_settings.update_channel.round() as u8,
            network: &mut self.network,
            update_status: &update_status,
            update_link,
            update_ready,
            update_notes: self.updater.notes(),
        };
        let actions = self.panel.ui(
            ctx,
            &mut self.scene,
            &mut self.particle_settings,
            &mut self.wave_settings,
            &mut self.native_settings,
            &mut header,
            root,
        );
        for (list, text) in self.process_lists.iter_mut().zip(&self.processes) {
            let parsed = neighbour::parse_processes(text);
            if *list != parsed {
                *list = parsed;
            }
        }
        if let Some((on, s)) = &self.shield {
            if *on == standalone {
                s.paint(ctx, f64::from(ctx.pixels_per_point()), self.start.elapsed().as_secs_f64());
            }
        }
        // Auto-check ticked or unticked is the answer the card asks for; ticked, the first check is a random 1 to 60
        // minutes away.
        if self.update_auto != auto_before {
            self.update_consent = Some(self.update_auto);
            if self.update_auto {
                self.update_next = update::unix_now() + update::random_secs(UPDATE_FIRST.0, UPDATE_FIRST.1);
            }
        }
        actions
    }

    /// Fills a `state::State` from this frame and publishes it to the live-state file - the appearance (so a reader
    /// needs nothing else) and the live moment (scene clock, fade, music/beat, Nagare-maru). Cheap: it only writes to a
    /// memory mapping. See `state_publish` and `nagare_scene::state`.
    fn publish_state(&mut self, date: chrono::NaiveDateTime, gamma: f64) {
        use chrono::{TimeZone, Timelike};
        let now_ms = state::now_unix_ms();
        // Nagare-maru's on-screen box gives both whether it's visible and roughly how far it has sailed.
        let (maru_sailing, maru_progress) = match self.maru_chan.bounds {
            Some([x0, _, x1, _]) => (true, (((x0 + x1) * 0.5 + 1.0) * 0.5).clamp(0.0, 1.0)),
            None => (false, 0.0),
        };
        let scene_unix_ms = chrono::Local
            .from_local_datetime(&date)
            .single()
            .map(|dt| dt.timestamp_millis().max(0) as u64)
            .unwrap_or(now_ms);
        // Update the kept record in place; the theme and palette buffers are rewritten only when they change, so a
        // steady frame allocates nothing here.
        let s = &mut self.published;
        s.pid = std::process::id();
        s.updated_unix_ms = now_ms;
        s.scene_unix_ms = scene_unix_ms;
        if s.theme != self.scene.theme {
            s.theme.clear();
            s.theme.push_str(self.scene.theme);
        }
        s.theme_brightness = self.scene.theme_brightness;
        s.theme_color = self.scene.theme_color;
        s.video_output = self.scene.video_output;
        s.season_pass = self.native_settings.season_pass as i32;
        s.season_pass_start = self.native_settings.season_pass_start as i32;
        s.season_pass_months = self.native_settings.season_pass_months as u32;
        if s.palette != self.scene.iridescent_palette {
            s.palette.clear();
            s.palette.extend_from_slice(&self.scene.iridescent_palette);
        }
        s.day_fraction = date.num_seconds_from_midnight() as f32 / 86_400.0;
        s.fade = self.sim.fade.value as f32;
        s.gamma = gamma as f32;
        s.music_level = (self.audio_response.activity as f32).clamp(0.0, 1.0);
        s.bass_level = (self.audio_response.bass_level as f32).clamp(0.0, 1.0);
        s.beat = (self.audio_response.bounce as f32).max(0.0);
        s.maru_progress = maru_progress;
        s.music_playing = self.music_on;
        s.maru_sailing = maru_sailing;
        if let Some(p) = &mut self.state_pub {
            p.publish(&self.published);
        }
    }

    fn frame(&mut self) {
        // The app's clock, `wall`: a test's moves on exactly its step a frame; otherwise it is the wall's. The interface,
        // the intro and the warning go by it; the scene by its own, `now`, which starts again from 0 with the XMB's
        // start played again (`restart_scene`).
        let index = self.frames;
        let wall = match &self.options.test {
            Some(t) => index as f64 * t.dt,
            None => self.start.elapsed().as_secs_f64(),
        };
        self.frames += 1;
        // The frame rate and the overlay go by the wall clock, a test's too.
        let begun = Instant::now();
        let wall_dt = self.wall_last.map_or(0.0, |l| (begun - l).as_secs_f64());
        self.wall_last = Some(begun);
        if wall_dt > 0.0 {
            self.fps += (1.0 / wall_dt - self.fps) * (1.0 - (-wall_dt / 0.5).exp());
            let smooth = self.drawn.grain_shutter_smooth.max(0.0);
            let weight = if smooth > 0.0 { 1.0 - (-wall_dt / smooth).exp() } else { 1.0 };
            self.shutter_fps += (1.0 / wall_dt - self.shutter_fps) * weight;
        }
        self.frame_now = wall;
        self.firmware.poll();
        self.poll_boot_image();
        let n = &self.native_settings;
        nagare_scene::firmware::set_active(self.firmware.active(n.firmware_months != 0.0, n.firmware_iridescent != 0.0, n.firmware_fonts != 0.0, n.firmware_boot_logo != 0.0));
        let (assets, silent) = self.firmware.interface();
        ui_sound::set(assets, silent, n);
        self.sound_notices();
        self.run_intro(wall);
        // The simulations the XMB's start played again starts from, made meanwhile on a thread of their own while the
        // warning or the intro stands before it, so that the scene starts over without holding a frame.
        if self.spare_sim.is_none() && (self.intro_showing() || self.warning.before_start()) {
            let seed = self.options.test.as_ref().map(|_| 1);
            self.spare_sim = Some(Later::spawn("simulations' start again", move || Sim::new(seed)));
        }
        // The XMB's start played again - after the epilepsy warning, the intro or the benchmark - starts the scene over.
        if self.restart_start {
            self.restart_scene(wall, index);
        }
        let now = self.scene_clock(wall);
        let dt = self.last.map_or(0.0, |l| (now - l).max(0.0));
        self.last = Some(now);
        self.time += dt;
        self.follow_auto_cap();
        self.govern_software();
        let fps_before = self.max_fps;
        let mut gfx = self.gfx.take().unwrap();
        self.hold_for_software(gfx.kind == Api::Software);
        gfx.perf.maru = self.maru_time;
        self.overlay_music = gfx.perf.wants_music();
        let size = gfx.window.inner_size();
        let (width, height) = (size.width as i32, size.height as i32);
        let scale = gfx.window.scale_factor();
        let hdr = self.hdr_look(&gfx);
        // A pretended display (fourth_wall.rs, the 4th Wall tab): the scene drawn at its size, fitted into the window
        // after. Vulkan's canvas can be any size; OpenGL draws into the window itself.
        let pretend = (self.native_settings.fourth_wall_display_width.round() as i32, self.native_settings.fourth_wall_display_height.round() as i32);
        let pretended = matches!(gfx.back, Back::Vk(_)) && pretend.0 >= 64 && pretend.1 >= 64;
        let (width, height) = if pretended { pretend } else { (width, height) };
        if let Back::Vk(vk) = &mut gfx.back {
            // Triple buffering - a frame queued ahead, which rides out a hitch shorter than a frame - while the frame
            // rate is high enough that the frame it adds to the latency is short; off below TRIPLE_OFF.
            let music_off = self.native_settings.triple_buffering_music_off != 0.0 && self.music_on;
            self.frame_latency = match self.native_settings.triple_buffering.round() as u8 {
                0 => 1,
                // While the music plays, a frame closer to what is heard (tripleBufferingMusicOff).
                _ if music_off => 1,
                1 => 2,
                _ if self.fps > 0.0 && self.fps < TRIPLE_OFF => 1,
                _ if self.fps >= TRIPLE_ON => 2,
                _ => self.frame_latency,
            };
            vk.set_frame_latency(self.frame_latency);
            vk.supersample = antialias::supersample(&self.drawn) * render_scale(&self.drawn) as f32;
            vk.begin_frame(&mut gfx.perf, size.width, size.height, (width as u32, height as u32), hdr.is_some());
        }
        gfx.perf.begin_frame(wall_dt);

        // The theme writes the firmware's own parameter sets into both layers' settings; on 'auto' it keeps up with the
        // clock. It leaves alone what is locked in the panel, and names who wrote, which the panel colours apart. The
        // music plays while the panel says so, or while autoMusic hears the system's media; under it the clock's
        // colours can stay (musicColourChoice's Normal color).
        // The benchmark draws its own moment, whatever the clock: midnight on New Year's Day, 2007.
        let date = if self.bench_scene() { bench_date() } else { self.time_override.unwrap_or_else(|| match &self.options.test {
            Some(t) => t.date + chrono::TimeDelta::microseconds((now * 1e6) as i64),
            None => chrono::Local::now().naive_local(),
        }) };
        while self.options.sets_at.first().is_some_and(|(at, _, _)| wall >= *at) {
            let (_, key, value) = self.options.sets_at.remove(0);
            // The scene's music too, as --set takes it.
            if key == "musicPlaying" {
                self.scene.music_playing = value != 0.0;
                continue;
            }
            // A boot sequence too, by its place in SEQUENCE_OPTIONS (1 the XMB's start), written as the panel writes
            // it by name. Starting one mid-run is how the GPU particle path's rebuild is exercised headlessly: the
            // readback then in flight belongs to the pool the start throws away.
            if key == "sequence" {
                match settings::SEQUENCE_OPTIONS.get(value.round().max(0.0) as usize) {
                    Some(&(name, _)) => self.scene.sequence = name,
                    None => eprintln!("--set-at: sequence {value} is not one of {} options", settings::SEQUENCE_OPTIONS.len()),
                }
                continue;
            }
            let (p, w, n) = (&mut self.particle_settings, &mut self.wave_settings, &mut self.native_settings);
            if !self.panel.set_any(&key, value, p, w, n) {
                eprintln!("--set-at: no setting {key}");
            }
        }
        // The epilepsy warning; before the start, the XMB's start plays again from its beginning as the warning goes:
        // the sequence let go for a frame, then started, so that the scene and the simulations each see it begin.
        if self.restart_start {
            // The XMB's start at last, after the first start's card: the tray icon's word comes a while into it.
            if self.norb_due && !self.intro.as_ref().is_some_and(|i| i.running()) {
                self.norb_due = false;
                self.norb_at = Some(wall + NORB_SEC);
            }
            if self.native_settings.start_transition.round() == 1.0 {
                self.bench_fade = Some((self.particle_settings.background_fade_ms, false));
            } else {
                self.scene.sequence = "coldboot";
            }
            self.xmb_at = wall;
            self.restart_start = false;
        }
        let (look, restart) = self.warning.update(wall, &self.native_settings);
        self.warning_look = look;
        // Within the intro, the warning hands over to the card, if it comes, which then starts the XMB's start.
        let restart = match &mut self.intro {
            // The card begins as the warning's black has gone.
            Some(intro) if restart && intro.running() => intro.warning_done(wall + self.native_settings.epilepsy_warning_fade_sec.max(0.0)).finished,
            _ => restart,
        };
        if restart {
            self.scene.sequence = "none";
            self.restart_start = true;
        }
        // The boot sound's cue, as the background is first seen: the XMB's start under way - not about to begin again -
        // with neither the intro (the benchmark, the card) nor the warning's black over it. A warning after the start
        // comes later, over the scene.
        if self.boot_sound.is_some()
            && !restart
            && !self.restart_start
            && !self.intro_showing()
            && !self.warning.held
            && self.warning_look.is_none_or(|l| l.cover <= 0.0)
        {
            if let Some(cue) = self.boot_sound.take() {
                cue.go();
            }
        }
        let auto_music = self.auto_music(wall);
        self.themes.music_clock =
            if self.native_settings.music_colour_choice != 0.0 { self.native_settings.music_colour_mix } else { 0.0 };
        // The benchmark's moment is its own: no music, no month held by Theme Settings' Colour nor its Brightness, no
        // Season Pass.
        let bench = self.bench_scene();
        let (by_hand, color, brightness) = (self.scene.music_playing, self.scene.theme_color, self.scene.theme_brightness);
        self.scene.music_playing = (by_hand || auto_music) && !bench;
        if bench {
            (self.scene.theme_color, self.scene.theme_brightness) = (0, 0);
        }
        self.music_on = self.scene.music_playing;
        let writers = self.themes.apply(
            &mut self.scene,
            &mut self.particle_settings,
            &mut self.wave_settings,
            self.panel.locked(),
            now,
            date,
        );
        self.scene.music_playing = by_hand;
        self.panel.refresh(&self.particle_settings, &self.wave_settings, writers);
        // The backdrop is handed the moment the scene's clock shows, and the scene's fade and _Gamma go to both layers
        // at once, as the console's do.
        // A stop's fade hides the background as the XMB's own does, without touching the setting; coming back by a
        // fade, the first frame stands at black, so that the next fades in from it.
        // The benchmark's scene, or the start's, comes in as the background shown again, from black, over its own time.
        let mut fade_ms = self.particle_settings.background_fade_ms;
        let mut bench_black = false;
        match self.bench_fade {
            Some((ms, false)) => {
                bench_black = true;
                self.snap_black = true;
                self.bench_fade = Some((ms, true));
            }
            Some((ms, true)) => {
                fade_ms = ms;
                self.bench_fade = None;
            }
            None => {}
        }
        let hidden_by_hand = self.scene.background_hidden;
        self.scene.background_hidden = hidden_by_hand || self.neighbour_hidden || bench_black;
        let fade = self.themes.scene_fade(&self.scene, fade_ms);
        self.scene.background_hidden = hidden_by_hand;
        let fade = if self.snap_black {
            self.snap_black = false;
            self.neighbour_hidden = false;
            fade.map(|s| scene::Sent { target: 0.0, seconds: 0.0, ..s })
        } else {
            fade
        };
        let gamma = scene::scene_gamma(&self.scene);
        let season = self.season_pass.month(&self.native_settings, now, date).filter(|_| !bench);
        let after_start = (self.native_settings.start_sun_sec, nagare_scene::backdrop::Ease::from_setting(self.native_settings.start_sun_curve));
        let moment = self.themes.backdrop_moment(&self.scene, now, date, season, after_start);
        (self.scene.theme_color, self.scene.theme_brightness) = (color, brightness);
        self.season_text = self.season_status(now);
        self.season_month = self.season_pass.status(&self.native_settings, now).filter(|_| self.themes.season_held(&self.scene).is_none()).map(|s| s.month);
        gfx.perf.lap(Stage::Scene);
        if self.gear.as_ref().is_some_and(|g| wall - g.at > GEAR_SEC) {
            self.gear = None;
        }
        self.listen(now, dt);
        let subframes = self.subframes(now, dt);
        wave::set_subframes(&subframes);
        gfx.perf.lap(Stage::Listen);

        let f = FrameAt { now, wall, dt, date, fade, gamma, moment, width, height, scale, hdr };
        let actions = match gfx.back {
            Back::Gl(_) => self.frame_gl(&mut gfx, &f),
            Back::Vk(_) => self.frame_vk(&mut gfx, &f),
            Back::Soft(_) => self.frame_soft(&mut gfx, &f),
        };

        // Publish this frame's state for other programs to read (never under --test; no-op when off).
        if self.state_pub.is_some() {
            self.publish_state(date, gamma);
        }

        if let Pacing::Timer { period, next } = &mut self.pacing {
            let period = Duration::from_secs_f64(*period);
            let now = Instant::now();
            let deadline = next.map_or(now, |n| (n + period).max(now));
            *next = Some(deadline);
            sleep_until(deadline);
        }
        // Vsync's own pacing, should the display stop giving it - a window wholly covered, a display gone - is held to
        // nine tenths of its period by the clock, which never waits while vsync does.
        let vsync_period = match self.pacing {
            Pacing::Vsync { hz: Some(hz) } => Some(1.0 / hz),
            Pacing::Divided { every, hz } => Some(every as f64 / hz),
            _ => None,
        };
        let vulkan = matches!(gfx.back, Back::Vk(_));
        match (vsync_period, self.pacing.divided_every()) {
            // A divided rate is kept by deadlines exactly its period apart, each frame then shown at the refresh after
            // it - on both backends. Vulkan presents without waiting; OpenGL uses an ordinary every-refresh vsync (its
            // swap interval > 1 is unreliable), so the CPU deadline does the dividing either way. The system's sleep
            // alone is enough - a spin every frame would cost a tenth of a core - since the refresh, not the sleep,
            // decides when the frame shows.
            (Some(period), Some(_)) => {
                let period = Duration::from_secs_f64(period);
                let now = Instant::now();
                let deadline = match self.vk_next {
                    Some(next) if next + period >= now => next + period,
                    _ => now,
                };
                self.vk_next = Some(deadline);
                if deadline > now {
                    std::thread::sleep(deadline - now);
                }
            }
            // Under Vulkan the display's wait comes as the next image is taken, so the guard is reached every frame:
            // the system's sleep alone there too.
            (Some(period), _) if vulkan => {
                self.vk_next = None;
                let deadline = begun + Duration::from_secs_f64(0.9 * period);
                let now = Instant::now();
                if deadline > now {
                    std::thread::sleep(deadline - now);
                }
            }
            (Some(period), _) => sleep_until(begun + Duration::from_secs_f64(0.9 * period)),
            _ => {}
        }
        gfx.perf.lap(Stage::Pacing);
        gfx.perf.end_frame();
        self.gfx = Some(gfx);
        self.seen = true;
        #[cfg(windows)]
        if let Some(w) = &mut self.wallpaper {
            w.frame_presented();
        }
        #[cfg(windows)]
        self.retire(false);

        if actions.hide_ui {
            self.ui_visible = false;
        }
        // A cap changed in the panel paces the next frame, as --fps would have, and is kept in the config.
        if self.max_fps != fps_before {
            self.saved_fps = self.max_fps;
            self.fps_source = "";
            self.choose_pacing();
        }
        if actions.wallpaper {
            #[cfg(windows)]
            self.toggle_wallpaper();
        }
        if let Some(on) = actions.autostart {
            let error = autostart::set(on).err();
            self.autostart = autostart::state();
            self.autostart.error = error.unwrap_or_default();
        }
        if actions.check_update {
            self.check_for_update(false, false);
        }
        if actions.reinstall_update {
            self.check_for_update(false, true);
        }
        if actions.install_update {
            self.install_update();
        }
        if actions.maru_now {
            self.maru_chan.sail_now(now);
        }
        if actions.lanterns_now {
            self.lanterns.float_now(now, &self.native_settings);
        }
        if actions.pretend_monitor {
            self.pretend = !self.pretend;
        }
        if actions.warning_now {
            self.warning.show_now(wall, &self.native_settings);
        }
        if actions.firmware_choose {
            self.firmware.pick();
        }
        if actions.firmware_find {
            self.firmware.find();
        }
        if actions.firmware_forget {
            self.firmware.forget();
        }
        if actions.firmware_download {
            self.firmware.download();
        }
        // The Network settings committed: followed from the next request on, and kept in network.json.
        if actions.network_commit {
            net::follow(&self.network);
            if self.options.test.is_none() {
                if let Err(e) = net::save(&self.network) {
                    eprintln!("network: {e}");
                }
            }
        }
        if actions.firmware_update_file {
            self.firmware.pick_update();
        }
        if actions.boot_image_choose && self.boot_image_pick.is_none() && self.options.test.is_none() {
            self.boot_image_pick = Some(boot_image::pick());
        }
        if actions.boot_image_remove {
            boot_image::remove();
            self.boot_image_text.clear();
        }
        if actions.boot_sound_now {
            boot_sound::play_now(self.native_settings.boot_sound_volume);
        }
        if actions.disco_now {
            self.disco.drop_now();
        }
        if actions.benchmark.is_some() || actions.intro_now {
            // The settings go, to let the benchmark or the card have the screen.
            if self.is_wallpaper() {
                self.close_settings = true;
            } else {
                self.ui_visible = false;
            }
            self.start_intro(wall, actions.benchmark.is_some(), actions.benchmark == Some(true), actions.intro_now);
        }
        if actions.reveal_config {
            if let Err(e) = config::reveal() {
                self.config_status = format!("could not open the folder: {e}");
            }
        }
        // Task Manager may have switched Start with Windows meanwhile: read again while the settings show.
        if self.settings_showing() && now - self.autostart_checked >= 2.0 {
            self.autostart_checked = now;
            let error = std::mem::take(&mut self.autostart.error);
            self.autostart = autostart::state();
            self.autostart.error = error;
        }
        if now - self.config_checked >= SAVE_EVERY_SEC {
            self.config_checked = now;
            self.save_config();
        }
    }

    /// The particles' part of a frame, whichever API draws: behind the icons the mouse is read from the desktop, then
    /// the particles are emitted from the wave just built, sharing its clock.
    // `as_deref_mut` reborrows the `Option<&mut dyn>` so it can be used again after update_particles (for the dump
    // flush); clippy flags it as a no-op type-wise, but the reborrow is needed.
    #[allow(clippy::needless_option_as_deref)]
    fn run_particles(&mut self, window: &Window, f: &FrameAt, mut gpu: Option<&mut (dyn particles_sim::GpuTask + '_)>) {
        #[cfg(windows)]
        self.desktop_pointer(window, f.wall, f.width as f64, f.height as f64, f.scale);
        #[cfg(not(windows))]
        let _ = window;
        let poll = self.input.poll(f.dt, self.particle_settings.mouse_accel_to_g, self.particle_settings.mouse_yaw_gain);
        let opts = SimOptions {
            video_height: self.scene.video_output,
            whats_new_open: self.scene.whats_new_open,
            vertical_turn: self.scene.vertical_turn,
        };
        // The pool as large as particleLimit makes it: the XMB's own 2049 unless lifted.
        self.sim.particles.set_capacity(self.native_settings.particle_limit.clamp(1.0, 65536.0) as usize);
        self.sim.update_particles(
            &self.particle_settings,
            &opts,
            self.scene.sequence,
            Some(&poll),
            self.time,
            f.dt,
            f.width,
            f.height,
            f.fade.as_ref(),
            gpu.as_deref_mut(),
        );
        // Raw particle-pool dumps for the CPU-vs-GPU comparison.
        let dumps = self.due_particle_dumps(f.wall);
        if !dumps.is_empty() {
            // Read the whole GPU-resident pool into the CPU pool first, so the dump has the real positions/quaternions
            // (the per-step sync only carries the life column). Test-only; it waits on the GPU.
            if let Some(g) = gpu.as_deref_mut() {
                g.read_full(self.sim.particles.pool_mut());
            }
            for (at, path) in dumps {
                match dump_wave_mesh(self.sim.particles.pool(), &path) {
                    Ok(()) => println!("particle dump at {at} s (frame {}): {}", self.frames - 1, path.display()),
                    Err(e) => eprintln!("{e}"),
                }
            }
        }
    }

    /// After the particles: --exit-after, and the warm-up a report leaves out.
    fn after_particles(&mut self, perf: &mut Perf, now: f64) {
        if now > 3.0 && forced_failure("panic") {
            panic!("crashed on purpose (NAGARE_FAIL)");
        }
        if self.options.exit_after.is_some_and(|at| now >= at) {
            self.exit = true;
        }
        if now < self.options.warmup {
            perf.discard();
        }
    }

    /// Whether the settings' blur is wanted this frame: the panel shows, or the settings window shows the scene.
    fn blur_wanted(&self) -> bool {
        let window_shows_scene = self.drawn.window_backdrop.round() == 0.0;
        self.drawn.blur_enabled != 0.0 && (self.ui_visible || (self.settings_window.is_some() && window_shows_scene))
            || self.warning_blur() > 0.0
    }

    /// How the blur is laid, with corners of `radius`.
    fn blur_look(&self, radius: f32) -> Look {
        let n = &self.native_settings;
        Look { tint: n.backdrop_tint as f32, saturation: n.scene_blur_saturation as f32, noise: n.scene_blur_grain as f32, radius, alpha: 1.0 }
    }

    /// How far the blur reaches, in pixels at the window's `scale`: the epilepsy warning's while it blurs the scene,
    /// the panel's otherwise.
    fn blur_radius(&self, scale: f64) -> f32 {
        let n = &self.native_settings;
        // The warning's and the benchmark's grow and shrink with how far they are laid.
        let blur = self.warning_blur();
        let px = if blur > 0.0 { n.epilepsy_warning_blur_px * blur as f64 } else { n.scene_blur_radius };
        (px * scale) as f32
    }

    /// How far the epilepsy warning's blur is laid over the scene this frame.
    fn warning_blur(&self) -> f32 {
        // The benchmark's blur, while its screen lets the scene through at all.
        let intro = self.intro.as_ref().map_or(0.0, |i| match i.reveal(self.frame_now) {
            (through, blur) if through > 0.0 => blur,
            _ => 0.0,
        });
        self.warning_look.map_or(0.0, |l| l.blur).max(intro)
    }

    /// The epilepsy warning's blur over the whole scene, as far as it is laid, at the window's `scale`. Its radius
    /// grows and shrinks with it (`blur_radius`), at full strength; but the blur's passes blur at least a couple of
    /// pixels however small the radius, so the last BLUR_FLOOR pixels of it are faded in and out instead - the blur
    /// shrinking all the way, rather than standing at its smallest and fading.
    fn warning_blur_look(&self, scale: f64) -> Look {
        let alpha = (self.blur_radius(scale) / (BLUR_FLOOR * scale) as f32).min(1.0);
        Look { tint: 0.0, saturation: 1.0, noise: 0.0, radius: 0.0, alpha }
    }

    /// The settings window's backdrop of `kind`, with its shade, corners and tint from the settings.
    fn window_look(&self, kind: u8) -> settings_window::Backdrop {
        let n = &self.native_settings;
        settings_window::Backdrop {
            kind,
            light: n.window_theme.round() == 1.0,
            corners: n.window_corners.round().clamp(0.0, 3.0) as u8,
            opacity: (n.acrylic_opacity.clamp(0.0, 1.0) * 255.0).round() as u8,
        }
    }

    /// The panel's window, where egui laid it out, as GL counts pixels - from the bottom left - and its part of the
    /// frame, for the blur under it.
    fn panel_place(ctx: &egui::Context, rect: egui::Rect, width: i32, height: i32) -> ([i32; 4], [f32; 4], f32) {
        let ppp = ctx.pixels_per_point();
        let corner = ctx.global_style().visuals.window_corner_radius.nw as f32 * ppp;
        let (x0, x1) = ((rect.min.x * ppp).round() as i32, (rect.max.x * ppp).round() as i32);
        let (y0, y1) = (height - (rect.max.y * ppp).round() as i32, height - (rect.min.y * ppp).round() as i32);
        let (w, h) = (width.max(1) as f32, height.max(1) as f32);
        let source = [x0 as f32 / w, y0 as f32 / h, x1 as f32 / w, y1 as f32 / h];
        ([x0, y0, x1 - x0, y1 - y0], source, corner)
    }

    /// The panel and the gear, laid out in `ctx`, the scene window's.
    #[allow(clippy::type_complexity)]
    fn scene_ui(
        &mut self,
        ctx: &egui::Context,
        perf_level: &mut u8,
        gfx_info: (&str, &str, Option<&egui::TextureHandle>, Option<&egui::TextureHandle>),
        f: &FrameAt,
        ae_state: crate::auto_exposure::Reading,
    ) -> panel::Actions {
        let (api, renderer, tex, update_logo) = gfx_info;
        let mut actions = panel::Actions::default();
        if let Some(intro) = &self.intro {
            intro.paint(ctx, f.wall, &self.native_settings);
        }
        if let Some(look) = self.warning_look {
            warning::paint(ctx, &look, &self.native_settings);
        }
        if self.ui_visible {
            actions = self.panel_ui(ctx, perf_level, api, renderer, f.date, f.moment.date, ae_state, Some(self.ae_look(f)), None);
        }
        let now = f.wall;
        if let Some((left, alpha)) = self.poke_hint(now) {
            let s = f.scale as f32;
            let (x, y) = self.poke.at;
            let text = format!("Poke {left} more time{} to show settings...", if left == 1 { "" } else { "s" });
            egui::Area::new(egui::Id::unique("poke"))
                .fixed_pos(egui::pos2(x as f32 / s + 14.0, y as f32 / s + 18.0))
                .order(egui::Order::Foreground)
                .interactable(false)
                .show(ctx, |ui| {
                    egui::Frame::new()
                        .fill(egui::Color32::from_black_alpha((alpha * 170.0) as u8))
                        .corner_radius(6.0)
                        .inner_margin(egui::Margin::symmetric(8, 4))
                        .show(ui, |ui| {
                            ui.label(egui::RichText::new(text).color(egui::Color32::from_white_alpha((alpha * 230.0) as u8)));
                        });
                });
        }
        // The cards about Software Update, at the top, in the middle - the question first - their buttons' clicks caught
        // as the tip's × is, behind the icons too.
        if self.consent_showing() {
            self.card_hits = card(ctx, f.scale, update_logo, "Software Update", CONSENT_TEXT, &[("OK", CardHit::Yes), ("No, don't check", CardHit::No)], CardHit::Yes);
        } else if let Some(c) = self.update_card() {
            // The release's highlights first, as its signed manifest gives them, then what installing does.
            let notes: String = self.updater.notes().iter().map(|n| format!("•  {n}\n")).collect();
            let notes = if notes.is_empty() { notes } else { notes + "\n" };
            let (title, body, buttons): (String, String, &[(&str, CardHit)]) = match c.size {
                Some(size) => (
                    format!("Nagare {} is ready to install", c.version),
                    format!(
                        "{notes}Downloaded and checked: {:.1} MB, signed with Nagare's release key. Installing closes Nagare for a few seconds, then starts it again; your settings stay as they are.",
                        size as f64 / 1_000_000.0
                    ),
                    &[("Install now", CardHit::Install), ("Later", CardHit::Later), ("Skip this version", CardHit::Skip), ("What's new", CardHit::Notes)],
                ),
                None => (
                    format!("Nagare {} is out", c.version),
                    format!("{notes}This copy was not installed by the installer, so it cannot update itself: get the new version from its release page."),
                    &[("Open the release page", CardHit::Notes), ("Later", CardHit::Later), ("Skip this version", CardHit::Skip)],
                ),
            };
            self.card_hits = card(ctx, f.scale, update_logo, &title, &body, buttons, CardHit::Later);
        }
        // The pokes' tip, at the top, in the middle, with its ×; the click on the × is caught as the gear's is.
        if self.tip_showing() {
            let s = f.scale;
            let wanted = self.native_settings.pokes_to_open.round().max(1.0) as u32;
            let times = if wanted == 1 { "once".to_string() } else { format!("{wanted} times") };
            let text = format!("Tip: poke (click) the background {times} to show the settings.");
            let close = egui::Area::new(egui::Id::unique("poke tip"))
                .anchor(egui::Align2::CENTER_TOP, egui::vec2(0.0, 24.0))
                .order(egui::Order::Foreground)
                .interactable(false)
                .show(ctx, |ui| {
                    egui::Frame::new()
                        .fill(egui::Color32::from_black_alpha(170))
                        .corner_radius(6.0)
                        .inner_margin(egui::Margin { left: 10, right: 4, top: 4, bottom: 4 })
                        .show(ui, |ui| {
                            ui.horizontal(|ui| {
                                ui.label(egui::RichText::new(text).size(12.5).color(egui::Color32::from_white_alpha(230)));
                                ui.add_space(4.0);
                                ui.label(egui::RichText::new("×").size(21.0).color(egui::Color32::from_white_alpha(220))).rect
                            })
                            .inner
                        })
                        .inner
                })
                .inner;
            // The ×, grown a little to be easy to hit.
            let r = close.expand(5.0);
            self.tip_close = Some((r.min.x as f64 * s, r.min.y as f64 * s, r.max.x as f64 * s, r.max.y as f64 * s));
        }
        let gear = self.gear.as_ref().map(|g| (g.rect(f.scale), (GEAR_SEC - (now - g.at)).clamp(0.0, 0.5) * 2.0));
        if let (Some(((x, y, size), alpha)), Some(tex)) = (gear, tex) {
            let s = f.scale as f32;
            egui::Area::new(egui::Id::unique("gear"))
                .fixed_pos(egui::pos2(x as f32 / s, y as f32 / s))
                .order(egui::Order::Foreground)
                .interactable(false)
                .show(ctx, |ui| {
                    let size = size as f32 / s;
                    ui.add(
                        egui::Image::new(tex)
                            .fit_to_exact_size(egui::vec2(size, size))
                            .tint(egui::Color32::from_white_alpha((alpha * 255.0) as u8)),
                    );
                });
        }
        actions
    }

    /// The settings the renderers draw with `now` seconds after the start: auto exposure off for its first
    /// aeStartDelaySec, so that the start shows the scene at its own brightness, then its speed building up over
    /// aeBuildUpSec - its times divided by how far the build-up has come - to the panel's. The panel's settings
    /// themselves are untouched.
    /// The metering overlay's knobs this frame (metering.rs), while it is on: auto exposure's as the frame ran
    /// them, the HDR look, and the start's phase if AE is not yet at full speed.
    fn metering_look(&self, f: &FrameAt) -> Option<metering::Look> {
        self.metering.on.then(|| self.ae_look(f))
    }

    /// Auto exposure's knobs as it runs them this frame (metering.rs's Look): the overlay's, and the panel's for the
    /// feedback under the knobs.
    fn ae_look(&self, f: &FrameAt) -> metering::Look {
        let n = &self.drawn;
        let hdr = f.hdr.as_ref();
        let top = hdr.map_or(1.0, |h| h.top());
        let (base, meter) = auto_exposure::targets(n, None);
        let (target, _) = auto_exposure::targets(n, hdr);
        let (mean_low, mean_high) = auto_exposure::mean_band(n);
        let (delay, build) = (n.ae_start_delay.max(0.0), n.ae_build_up.max(0.0));
        let phase = if n.ae_enabled == 0.0 || self.bench_shown {
            None
        } else if f.now < delay {
            Some(format!("off at the start: {:.0} s to go", delay - f.now))
        } else if f.now < delay + build {
            Some(format!("building up: at {:.0}% of its speed", ((f.now - delay) / build.max(1e-6) * 100.0).clamp(2.0, 100.0)))
        } else {
            None
        };
        metering::Look {
            enabled: n.ae_enabled != 0.0,
            target,
            base_target: base,
            pull_above: n.ae_pull_above as f32 * top,
            quantile: n.ae_percentile.clamp(0.0, 1.0) as f32,
            max_push: n.ae_max_push.max(0.0) as f32,
            max_pull: n.ae_max_pull.max(0.0) as f32,
            long_range: n.ae_long_range as f32,
            range: top,
            nits: hdr.map(|h| (h.white_nits, h.peak_nits)),
            metric: match n.ae_metering.round() as i32 { 0 => "brightest channel", 2 => "perceived brightness", _ => "luminance" },
            zones_across: n.ae_zones as f32,
            phase,
            meter,
            mean_low,
            mean_high,
            centre_weight: n.ae_centre_weight.clamp(0.0, 1.0) as f32,
            deadband: n.ae_mean_deadband.max(0.0) as f32,
        }
    }

    fn ae_at_start(&self, now: f64) -> std::borrow::Cow<'_, NativeSettings> {
        let n = &self.drawn;
        let (delay, build) = (n.ae_start_delay.max(0.0), n.ae_build_up.max(0.0));
        // The start's own delay keeps AE off so the XMB start from black shows the scene's true brightness - but the
        // benchmark's scene is not the start, so it runs AE at full strength whenever it plays (early at first start, or
        // later from the panel), rather than bright at first start and dim later.
        if n.ae_enabled == 0.0 || self.bench_shown || now >= delay + build {
            return std::borrow::Cow::Borrowed(n);
        }
        let mut s = n.clone();
        if now < delay {
            s.ae_enabled = 0.0;
        } else {
            let built = ((now - delay) / build).clamp(0.02, 1.0);
            s.ae_push_time /= built;
            s.ae_pull_time /= built;
        }
        std::borrow::Cow::Owned(s)
    }

    /// Moves on what sails and shines on the wave, once the wave is built and before it is drawn: maru-chan and its
    /// frame's triangles (nothing while it is not out), the lanterns, the sun's glint and its stars, the disco ball -
    /// and what of them lights the wave through its own shading this frame (`wave_light`).
    fn sail(&mut self, f: &FrameAt) {
        let dolly = wave::subframes().last().map_or(0.0, |s| s.0);
        let aspect = f.width as f32 / f.height.max(1) as f32;
        // The sun: where the backdrop's clock puts it, for the disco ball; and eased as the backdrop's picture is,
        // for the glint.
        let sun = backdrop_sun(&self.wave_settings, &f.moment.date);
        let shown = self.sun_ease.update(&f.moment, sun, f.dt);
        self.sun_glint = sunglint::SunGlint::new(&self.drawn, shown, aspect, self.sim.fade.value as f32);
        let frame = maru::Frame {
            now: f.now,
            dt: f.dt,
            settings: &self.drawn,
            music: self.music_on,
            heard: self.maru_heard,
            width: f.width,
            height: f.height,
            dolly,
            sun: self.sun_glint.as_ref().and_then(|g| g.on_maru(&self.drawn)),
        };
        self.maru_chan.update(&mut self.sim.wave, &frame);
        // The lanterns go after the boat and its smoke in its own list, and both renderers draw them with it.
        self.lanterns.update(&mut self.sim.wave, &frame, &f.moment.date);
        self.maru_chan.out.extend_from_slice(&self.lanterns.out);
        // The boat, its smoke and spray and the lanterns read the frame or are lit by it.
        self.maru_chan.reads_frame = !self.maru_chan.out.is_empty();
        // The sun's star glints on the wave, drawn under the camera's exposure with the rest of the sun's own light
        // (`sunglint::Under`), and the clouds before the sun.
        self.stars.update(&mut self.sim.wave, self.sun_glint.as_ref(), &frame);
        self.clouds = if self.sun_glint.is_some() { sunglint::Clouds::new(&self.drawn, f.now) } else { sunglint::Clouds::default() };
        let frame = disco::Frame {
            now: f.now,
            dt: f.dt,
            settings: &self.drawn,
            music: self.music_on,
            heard: self.maru_heard,
            width: f.width,
            height: f.height,
            palette: &self.scene.iridescent_palette,
            sun,
            spot_light: [self.particle_settings.spot_pos_x as f32, self.particle_settings.spot_pos_y as f32, self.particle_settings.spot_pos_z as f32],
            maru: self.maru_chan.bounds,
        };
        self.disco.update(&frame, &mut self.sim.wave);
        self.wave_light = wavelight::WaveLight {
            aspect,
            sun: self.sun_glint.as_ref().and_then(|g| g.through_wave()),
            spots: self.disco.spots_through(),
            wake: self.maru_chan.wake,
            caustics: self.sun_glint.as_ref().and_then(|g| wavelight::Caustics::new(&self.drawn, g, f.now)),
            clouds: self.clouds,
            glass: wavelight::Glass::new(&self.drawn),
            shafts: self.sun_glint.as_ref().and_then(|g| nagare_scene::shafts::Shafts::new(&self.drawn, g, self.clouds, f.now)),
        };
    }

    /// What the overlay shows besides the timings.
    /// None while the overlay is off: nothing is gathered for it then, and the threads' sampler stops.
    /// What the overlays keep clear of: in wallpaper mode the window covers the monitor, and the taskbar lies where
    /// the desktop's work area stops short of it (left, top, right, bottom, in pixels); nothing in a window.
    #[cfg(windows)]
    fn work_insets(&self, window: &Window) -> [f32; 4] {
        use windows_sys::Win32::Graphics::Gdi::{GetMonitorInfoW, MonitorFromWindow, MONITORINFO, MONITOR_DEFAULTTONEAREST};
        if !self.is_wallpaper() {
            return [0.0; 4];
        }
        let Some(hwnd) = Self::hwnd(window) else { return [0.0; 4] };
        unsafe {
            let monitor = MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST);
            let mut info: MONITORINFO = std::mem::zeroed();
            info.cbSize = std::mem::size_of::<MONITORINFO>() as u32;
            if monitor.is_null() || GetMonitorInfoW(monitor, &mut info) == 0 {
                return [0.0; 4];
            }
            let (m, w) = (info.rcMonitor, info.rcWork);
            [(w.left - m.left).max(0) as f32, (w.top - m.top).max(0) as f32, (m.right - w.right).max(0) as f32, (m.bottom - w.bottom).max(0) as f32]
        }
    }

    #[cfg(not(windows))]
    fn work_insets(&self, _window: &Window) -> [f32; 4] {
        [0.0; 4]
    }

    fn overlay_info(&mut self, width: i32, height: i32, perf: &Perf, ae: Option<crate::auto_exposure::Reading>, look: Option<metering::Look>, inset: [f32; 4]) -> Option<perf::Info> {
        if perf.level == 0 && look.is_none() {
            self.cpu_watch.rest();
            return None;
        }
        self.cpu_watch.frame(perf.detailed());
        let mut resources = self.resource_rows.clone();
        resources.push(("main thread", format!("ran on CPUs {}", self.cpu_watch.shown_cpus)));
        let (particles, particle_steps) = self.sim.particle_stats();
        let wave_steps = self.sim.wave.steps;
        let info = perf::Info {
            metering: look,
            ae_average: self.drawn.ae_meter.round() == 1.0,
            inset,
            width,
            height,
            pacing: self.pacing.describe(),
            timer: {
                // The spin a frame, eased over half a second or so, and the resolution beside it.
                let spun = SPUN_NS.swap(0, std::sync::atomic::Ordering::Relaxed) as f64 / 1e6;
                self.spin_ms += (spun - self.spin_ms) * 0.05;
                let resolution = timer_resolution().map_or("unknown".to_string(), |(now, finest)| format!("{now:.3} ms (finest {finest:.3})"));
                format!("{resolution} · waits spin {:.2} ms a frame", self.spin_ms)
            },
            wave_steps: wave_steps.saturating_sub(self.steps.0),
            particle_steps: particle_steps.saturating_sub(self.steps.1),
            particles,
            ae,
            right: self.is_wallpaper(),
            args: self.options.args.clone(),
            graphics: String::new(),
            disco: self.disco.out().then_some((self.disco.down, self.disco.spin)),
            resources,
            threads: self.cpu_watch.shown_threads.clone(),
            audio: self.audio_mood.clone(),
        };
        self.steps = (wave_steps, particle_steps);
        Some(info)
    }

    /// The shots due by now, soonest first.
    fn due_shots(&mut self, now: f64) -> Vec<(f64, std::path::PathBuf)> {
        let due = self.options.shots.iter().take_while(|(at, _)| now >= *at).count();
        self.options.shots.drain(..due).collect()
    }

    /// The wave-mesh dumps due by now, soonest first.
    fn due_dumps(&mut self, now: f64) -> Vec<(f64, std::path::PathBuf)> {
        let due = self.options.dump_wave.iter().take_while(|(at, _)| now >= *at).count();
        self.options.dump_wave.drain(..due).collect()
    }

    /// The particle-pool dumps due by now, soonest first.
    fn due_particle_dumps(&mut self, now: f64) -> Vec<(f64, std::path::PathBuf)> {
        let due = self.options.dump_particles.iter().take_while(|(at, _)| now >= *at).count();
        self.options.dump_particles.drain(..due).collect()
    }

    /// The settings window's background, from the scene's capture: its part of the scene, as GL counts it, when the
    /// window shows the scene, lies over the scene window on the screen, and the blur is on.
    fn window_source(&self, scene: &Window, window: &Window, size: winit::dpi::PhysicalSize<u32>) -> Option<[f32; 4]> {
        let backdrop = self.native_settings.window_backdrop.round() as u8;
        if self.native_settings.blur_enabled == 0.0 || backdrop != 0 {
            return None;
        }
        let (Ok(s), Ok(p)) = (scene.inner_position(), window.inner_position()) else { return None };
        let ss = scene.inner_size();
        let (sw, sh) = (ss.width.max(1) as f32, ss.height.max(1) as f32);
        let (w, h) = (size.width as i32, size.height as i32);
        let u0 = (p.x - s.x) as f32 / sw;
        let u1 = (p.x + w - s.x) as f32 / sw;
        let v0 = 1.0 - (p.y + h - s.y) as f32 / sh;
        let v1 = 1.0 - (p.y - s.y) as f32 / sh;
        Some([u0, v0, u1, v1])
    }

    /// The frame under OpenGL.
    fn frame_gl(&mut self, gfx: &mut Gfx, f: &FrameAt) -> panel::Actions {
        crate::postprocess::set_frame_rate(self.shutter_rate(f.dt));
        let Back::Gl(g) = &mut gfx.back else { unreachable!() };
        let (width, height, scale, now, dt) = (f.width, f.height, f.scale, f.now, f.dt);
        let gl = &*g.gl.clone();
        unsafe {
            // What egui leaves behind.
            gl.disable(glow::SCISSOR_TEST);
            gl.disable(glow::CULL_FACE);
            gl.disable(glow::FRAMEBUFFER_SRGB);
            gl.color_mask(true, true, true, true);
        }
        if std::mem::take(&mut self.restart_render) {
            g.spline.restart();
        }
        self.sim.update_wave(&self.wave_settings, dt, width, height, self.scene.sequence, f.fade.as_ref(), true);
        gfx.perf.lap(Stage::WaveSim);
        // What sails and shines on the wave, before it is drawn: some of it lights the wave through its own shading.
        self.sail(f);
        gfx.perf.lap(Stage::Maru);
        // The disco ball's pattern, which the wave may be lit by as it is drawn, and its lit pass is after.
        let mut gobo = None;
        if self.disco.ball.is_some() {
            gfx.perf.gpu_begin(Pass::Disco);
            gobo = g.disco.bake(gl, &self.disco);
            gfx.perf.gpu_end();
        }
        // Below the full render scale, the scene is drawn into the frame's lower left, that much smaller, and stretched
        // over it all before the panel (`antialias::Upscale`).
        let (full_width, full_height) = (width, height);
        let (width, height) = scaled(width, height, render_scale(&self.drawn));
        let (wave, fade_value) = (&self.sim.wave, self.sim.fade.value);
        let perf = &mut gfx.perf;
        let native = self.ae_at_start(f.now);
        // The sun's own light, drawn under the camera's exposure: onto the composite, before the glare is taken.
        let under = sunglint::Under::new(self.sun_glint.as_ref(), &self.drawn, &self.stars.out, self.clouds);
        let view = fourth_wall::view(&self.drawn, width as f64 / height.max(1) as f64);
        let (mesh, sun_gl) = (g.spline.wave_mesh(), &mut g.sun);
        let mut draw_under = |screen: &gl_util::Target, expose: &postprocess::Expose, boost: glow::Texture| sun_gl.draw(gl, &under, screen, expose, boost, mesh, view.as_ref());
        let hook = under.any().then_some(&mut draw_under as postprocess::Under);
        g.spline.draw(gl, wave, fade_value, &self.wave_settings, dt, width, height, &f.moment, f.gamma, &native, f.hdr.as_ref(), &self.wave_light, gobo.filter(|_| self.wave_light.spots.is_some()), hook, &mut |p| {
            perf.gpu_switch(p)
        });
        if under.glare.is_none() {
            g.sun.release_glare(gl);
        }
        gfx.perf.gpu_end();
        gfx.perf.lap(Stage::WaveDraw);

        self.run_particles(&gfx.window, f, None);
        gfx.perf.lap(Stage::ParticleSim);
        gfx.perf.gpu_begin(Pass::Particles);
        let view = fourth_wall::view(&self.drawn, width as f64 / height.max(1) as f64);
        g.particles.draw(gl, &self.sim.particles, &self.scene.iridescent_palette, width, height, f.gamma, view.as_ref());
        gfx.perf.gpu_end();
        gfx.perf.lap(Stage::ParticleDraw);
        if self.disco.ball.is_some() {
            gfx.perf.gpu_begin(Pass::Disco);
            // The wave's light buffer, for the spots; the scene is drawn into renderScale's share of it.
            if let Some((wave, scale)) = g.spline.wave_light() {
                let share = render_scale(&self.drawn) as f32;
                g.disco.draw(gl, &self.disco, width, height, self.sim.fade.value as f32, (wave, scale, share), g.spline.wave_mesh(), view.as_ref());
            }
            gfx.perf.gpu_end();
        }
        if !self.maru_chan.out.is_empty() {
            gfx.perf.gpu_begin(Pass::Maru);
            let factor = self.drawn.maru_supersample.round() as i32;
            g.maru.draw(gl, &self.maru_chan, factor, width, height, self.sim.fade.value as f32, g.spline.wave_mesh(), view.as_ref());
            gfx.perf.gpu_end();
        }
        g.spline.draw_wireframe(gl, &self.drawn, width, height);
        if let Some((raf, frame)) = self.boot_logo_frame(now, width as u32, height as u32) {
            g.logo.get_or_insert_with(|| bootlogo::BootLogo::new(gl)).draw(gl, &raf, &frame, width, height);
        } else if let Some(logo) = g.logo.as_mut() {
            logo.release(gl);
        }
        gfx.perf.lap(Stage::Maru);
        // The sharpening, then FXAA: last, so that what it smooths is not sharpened back.
        if let Some(look) = sharpen::uniforms(&self.drawn) {
            gfx.perf.gpu_begin(Pass::Sharpen);
            g.sharpen.draw(gl, width, height, look);
            gfx.perf.gpu_end();
        }
        if let Some(look) = antialias::fxaa(&self.drawn) {
            gfx.perf.gpu_begin(Pass::Fxaa);
            g.fxaa.draw(gl, width, height, look);
            gfx.perf.gpu_end();
        }
        if (width, height) != (full_width, full_height) {
            gfx.perf.gpu_begin(Pass::Display);
            g.upscale.draw(gl, width, height, full_width, full_height);
            gfx.perf.gpu_end();
        } else {
            g.upscale.release(gl);
        }
        let (width, height) = (full_width, full_height);
        gfx.perf.lap(Stage::Sharpen);
        self.after_particles(&mut gfx.perf, f.wall);

        // The scene as drawn, blurred for the settings' background: the panel's, or the settings window's when it shows
        // the scene. Its copies are freed while nothing shows it.
        let blur_on = self.drawn.blur_enabled != 0.0;
        if self.blur_wanted() {
            // The settings window's, when it alone shows the scene.
            gfx.perf.gpu_begin(if self.ui_visible { Pass::Panel } else { Pass::Window });
            g.blur.capture(gl, width, height, self.blur_radius(scale));
            gfx.perf.gpu_end();
        } else if g.blur.have {
            g.blur.release(gl);
        }

        // The panel over the scene, and the gear, which fades in its last half second.
        let ae_on = self.native_settings.ae_enabled != 0.0;
        let showing_ae = self.ui_visible || self.settings_window.is_some();
        if !showing_ae {
            // A tab left: the overlays it switched on put back (panel.rs).
            self.panel.not_showing(&mut gfx.perf.level, &mut self.maru_time, &mut self.metering.on);
        }
        g.spline.set_metering(self.metering.on || showing_ae);
        let ae_state = if ae_on && (showing_ae || self.metering.on || !self.extras.is_empty()) { g.spline.auto_exposure(gl) } else { crate::auto_exposure::Reading::default() };
        if self.metering.on || showing_ae {
            if let Some(s) = g.spline.take_snapshot() {
                self.metering.take(f.wall, s);
            }
        }
        let mut actions = panel::Actions::default();
        if self.ui_visible || self.gear.is_some() || self.poke_hint(f.wall).is_some() || self.warning_look.is_some() || self.intro_showing() || self.tip_showing() || self.consent_showing() || self.update_card().is_some() {
            let level = &mut gfx.perf.level;
            g.egui.run(&gfx.window, |ui| {
                actions = self.scene_ui(ui.ctx(), level, (&gfx.api, &gfx.renderer, gfx.gear.as_ref(), gfx.update_logo.as_ref()), f, ae_state);
            });
            // Opened after the layout, which keeps the GPU idle and would be timed as its work.
            gfx.perf.gpu_begin(Pass::Panel);
            // The epilepsy warning's blur over the whole scene, then the panel's under its window, where egui laid it
            // out, before egui paints.
            if self.warning_blur() > 0.0 {
                g.blur.draw(gl, [0, 0, width, height], [0.0, 0.0, 1.0, 1.0], true, &self.warning_blur_look(scale));
            }
            if let (Some(rect), true) = (actions.window, blur_on) {
                let (place, source, corner) = Self::panel_place(&g.egui.egui_ctx, rect, width, height);
                g.blur.draw(gl, place, source, true, &self.blur_look(corner));
            }
            g.egui.paint(&gfx.window);
            gfx.perf.gpu_end();
            gfx.perf.lap(Stage::Panel);
        }

        // The shots due by now, before the overlay: the scene, and the panel where it shows.
        for (at, path) in self.due_shots(f.wall) {
            match screenshot(gl, width, height, &path) {
                Ok(()) => println!("shot at {at} s (frame {}): {}", self.frames - 1, path.display()),
                Err(e) => eprintln!("shot {}: {e}", path.display()),
            }
        }
        // Wave-mesh dumps (OpenGL always builds the wave on the CPU).
        for (at, path) in self.due_dumps(f.wall) {
            match dump_wave_mesh(&self.sim.wave.mesh, &path) {
                Ok(()) => println!("wave dump at {at} s (frame {}, CPU): {}", self.frames - 1, path.display()),
                Err(e) => eprintln!("{e}"),
            }
        }
        let ae = (ae_on && gfx.perf.detailed()).then(|| g.spline.auto_exposure(gl));
        let look = self.metering_look(f);
        let inset = self.work_insets(&gfx.window);
        let info = self.overlay_info(width, height, &gfx.perf, ae, look, inset).map(|mut i| {
            i.graphics = gfx.api.clone();
            i
        });
        let size = [width as u32, height as u32];
        if let Some(mut o) = info.and_then(|info| gfx.perf.overlay(size, scale as f32, &info, self.metering.on.then_some(&self.metering))) {
            gfx.perf.gpu_begin(Pass::Overlay);
            g.overlay.paint_and_update_textures(size, o.pixels_per_point, &o.primitives, &mut o.textures);
            gfx.perf.gpu_end();
            gfx.perf.lap(Stage::Overlay);
        }

        g.surface.swap_buffers(&g.context).ok();
        gfx.perf.lap(Stage::Present);

        // The settings window, if open, after the scene's frame is out, without waiting for the display.
        if let Some(mut sw) = self.settings_window.take() {
            let mut window_actions = panel::Actions::default();
            // Its background: the scene's blur where the window lies over the scene on the screen, or the system's
            // material under a tint, or nothing.
            let backdrop = if blur_on { self.drawn.window_backdrop.round() as u8 } else { 0 };
            sw.set_backdrop(self.window_look(if blur_on { backdrop } else { 255 }));
            let source = if backdrop == 0 { self.window_source(&gfx.window, &sw.window, sw.window.inner_size()) } else { None };
            let look = self.blur_look(0.0);
            let blur = &mut g.blur;
            let background = |gl: &glow::Context, w: i32, h: i32| {
                if blur_on {
                    blur.draw(gl, [0, 0, w, h], source.unwrap_or([0.0; 4]), source.is_some(), &look);
                }
            };
            let mut level = gfx.perf.level;
            let perf = &mut gfx.perf;
            let (api, renderer) = (gfx.api.as_str(), gfx.renderer.as_str());
            sw.draw(
                gl,
                &g.context,
                &g.surface,
                background,
                |ui| {
                    window_actions = self.panel_ui(&ui.ctx().clone(), &mut level, api, renderer, f.date, f.moment.date, ae_state, Some(self.ae_look(f)), Some(ui));
                },
                |drawn| if drawn { perf.gpu_end() } else { perf.gpu_begin(Pass::Window) },
            );
            gfx.perf.level = level;
            gfx.perf.lap(Stage::Window);
            self.settings_window = Some(sw);
            if window_actions.hide_ui {
                self.close_settings = true;
            }
            actions.merge(window_actions);
        }
        self.draw_extras(gfx, f, ae_state.boost);
        gfx.perf.lap(Stage::Extras);
        actions
    }

    /// The frame under Vulkan: the same steps, recorded into the frame's commands, which `present` submits.
    fn frame_vk(&mut self, gfx: &mut Gfx, f: &FrameAt) -> panel::Actions {
        crate::postprocess::set_frame_rate(self.shutter_rate(f.dt));
        let Back::Vk(vk) = &mut gfx.back else { unreachable!() };
        let (width, height, scale, now, dt) = (f.width, f.height, f.scale, f.now, f.dt);
        // spline.elf on the GPU, as the Resources tab asks (it is the CPU's under OpenGL).
        let gpu_wave = self.drawn.gpu_wave != 0.0 && vk.wave_error().is_none();
        // Where the wave is built, as the panel says: the CPU builds it in double precision, as the console's program
        // works it out; the GPU in double precision where it has it, in single otherwise.
        let wave_at = match (vk.wave_error(), gpu_wave, vk.double) {
            (Some(_), _, _) if self.drawn.gpu_wave != 0.0 => "spline mesh on CPU (the GPU could not build it)",
            (_, false, _) => "spline mesh on CPU (f64)",
            (_, true, true) => "spline mesh on GPU (f64)",
            (_, true, false) => "spline mesh on GPU (f32)",
        };
        // particles.elf's update task on the GPU (gpuParticles), as the Resources tab asks; `NAGARE_FAIL=gpuparticles`
        // forces it back to the CPU, the gpuWave analog, so the fallback can be tested.
        let gpu_particles = self.drawn.gpu_particles != 0.0 && !forced_failure("gpuparticles");
        let particle_at = if self.drawn.gpu_particles != 0.0 && forced_failure("gpuparticles") {
            " · particles on CPU (forced)"
        } else if gpu_particles {
            " · particles on GPU"
        } else {
            ""
        };
        let api_at = format!("{wave_at}{particle_at}");
        if !gfx.api.ends_with(&api_at) {
            gfx.api = format!("{} · {api_at}", gfx.api_base);
        }
        // `lostonce` loses the first device only, so that the renderer's return can be tried.
        let lost_once = || forced_failure("lostonce") && !LOST_ONCE.swap(true, std::sync::atomic::Ordering::Relaxed);
        if f.wall > 2.0 && (forced_failure("lost") || lost_once()) {
            vk.fail("lost on purpose (NAGARE_FAIL)");
        }
        if std::mem::take(&mut self.restart_render) {
            vk.restart();
        }
        self.sim.update_wave(&self.wave_settings, dt, width, height, self.scene.sequence, f.fade.as_ref(), !gpu_wave);
        gfx.perf.lap(Stage::WaveSim);
        // What sails and shines on the wave, before it is drawn: some of it lights the wave through its own shading -
        // the disco ball's pattern among it, baked first.
        self.sail(f);
        gfx.perf.lap(Stage::Maru);
        if self.disco.ball.is_some() {
            vk.gpu_begin(Pass::Disco);
            vk.bake_disco(&self.disco);
            vk.gpu_end();
        }
        // The sun's own light, drawn under the camera's exposure: onto the composite, before the glare is taken.
        let under = sunglint::Under::new(self.sun_glint.as_ref(), &self.drawn, &self.stars.out, self.clouds);
        vk.draw_scene(&self.sim, gpu_wave, &self.wave_settings, dt, &f.moment, f.gamma, &self.ae_at_start(f.now), f.hdr.as_ref(), &self.wave_light, &under);
        gfx.perf.lap(Stage::WaveDraw);

        // The particle update task on the GPU (gpuParticles), or the CPU. Built per frame over vk's backend.
        let mut particle_task = gpu_particles.then(|| vk.particle_task()).flatten();
        self.run_particles(&gfx.window, f, particle_task.as_mut().map(|t| t as &mut dyn particles_sim::GpuTask));
        gfx.perf.lap(Stage::ParticleSim);
        vk.gpu_begin(Pass::Particles);
        vk.draw_particles(&self.sim.particles, &self.scene.iridescent_palette, f.gamma, gpu_particles, &self.drawn);
        vk.gpu_end();
        gfx.perf.lap(Stage::ParticleDraw);
        if self.disco.ball.is_some() {
            vk.gpu_begin(Pass::Disco);
            vk.draw_disco(&self.disco, self.sim.fade.value as f32, &self.drawn);
            vk.gpu_end();
        }
        if !self.maru_chan.out.is_empty() {
            vk.gpu_begin(Pass::Maru);
            let factor = self.drawn.maru_supersample.round() as i32;
            vk.draw_maru(&self.maru_chan, factor, self.sim.fade.value as f32, &self.drawn);
            vk.gpu_end();
        }
        vk.draw_wireframe(&self.drawn);
        let logo = vk.canvas_size().and_then(|(w, h)| self.boot_logo_frame(now, w, h));
        match logo {
            Some((raf, frame)) => vk.draw_boot_logo(&raf, &frame),
            None => vk.release_boot_logo(),
        }
        gfx.perf.lap(Stage::Maru);
        self.after_particles(&mut gfx.perf, f.wall);

        let blur_on = self.drawn.blur_enabled != 0.0;
        if self.blur_wanted() {
            // The settings window's, when it alone shows the scene.
            vk.gpu_begin(if self.ui_visible { Pass::Panel } else { Pass::Window });
            vk.blur_capture(self.blur_radius(scale));
            vk.gpu_end();
        } else if vk.blur_have() {
            vk.blur_release();
        }

        let ae_on = self.native_settings.ae_enabled != 0.0;
        let showing_ae = self.ui_visible || self.settings_window.is_some();
        if !showing_ae {
            // A tab left: the overlays it switched on put back (panel.rs).
            self.panel.not_showing(&mut gfx.perf.level, &mut self.maru_time, &mut self.metering.on);
        }
        vk.set_metering(self.metering.on || showing_ae);
        let ae_state = if ae_on && (showing_ae || self.metering.on || !self.extras.is_empty()) { vk.auto_exposure() } else { crate::auto_exposure::Reading::default() };
        if self.metering.on || showing_ae {
            if let Some(s) = vk.take_snapshot() {
                self.metering.take(f.wall, s);
            }
        }
        let mut actions = panel::Actions::default();
        let size = [width as u32, height as u32];
        if self.ui_visible || self.gear.is_some() || self.poke_hint(f.wall).is_some() || self.warning_look.is_some() || self.intro_showing() || self.tip_showing() || self.consent_showing() || self.update_card().is_some() {
            let level = &mut gfx.perf.level;
            vk.egui.run(&gfx.window, |ui| {
                actions = self.scene_ui(ui.ctx(), level, (&gfx.api, &gfx.renderer, gfx.gear.as_ref(), gfx.update_logo.as_ref()), f, ae_state);
            });
            if self.warning_blur() > 0.0 {
                vk.gpu_begin(Pass::Panel);
                vk.blur_draw([0, 0, width, height], [0.0, 0.0, 1.0, 1.0], true, &self.warning_blur_look(scale));
                vk.gpu_end();
            }
            if let (Some(rect), true) = (actions.window, blur_on) {
                let (place, source, corner) = Self::panel_place(&vk.egui.ctx, rect, width, height);
                vk.gpu_begin(Pass::Panel);
                vk.blur_draw(place, source, true, &self.blur_look(corner));
                vk.gpu_end();
            }
            // The panel and the overlay are drawn over the window, whatever size the scene was drawn at.
            let window_size = { let s = gfx.window.inner_size(); [s.width, s.height] };
            vk.prepare_ui(window_size);
            gfx.perf.lap(Stage::Panel);
        }

        let shots = self.due_shots(f.wall);
        let ae = (ae_on && gfx.perf.detailed()).then(|| vk.auto_exposure());
        let look = self.metering_look(f);
        let inset = self.work_insets(&gfx.window);
        let info = self.overlay_info(width, height, &gfx.perf, ae, look, inset).map(|mut i| {
            i.graphics = gfx.api.clone();
            i
        });
        if let Some(o) = info.and_then(|info| gfx.perf.overlay(size, scale as f32, &info, self.metering.on.then_some(&self.metering))) {
            vk.prepare_overlay({ let s = gfx.window.inner_size(); [s.width, s.height] }, o);
            gfx.perf.lap(Stage::Overlay);
        }

        // The shot, if one is due, is taken as the frame is presented, before the overlay is painted.
        if let Err(e) = vk.present(shots.first().map(|(_, p)| p.as_path()), sharpen::uniforms(&self.drawn), antialias::fxaa(&self.drawn), f.hdr, self.drawn.fourth_wall_display_fit != 0.0) {
            eprintln!("shot: {e}");
        }
        for (i, (at, path)) in shots.iter().enumerate() {
            if i > 0 {
                let _ = std::fs::copy(&shots[0].1, path);
            }
            println!("shot at {at} s (frame {}): {}", self.frames - 1, path.display());
        }
        // Wave-mesh dumps: the GPU's mesh, read back, when gpuWave built it this frame; otherwise the CPU's.
        for (at, path) in self.due_dumps(f.wall) {
            let (mesh, src) = match vk.wave_mesh_gpu() {
                Some(m) => (m, "GPU"),
                None => (self.sim.wave.mesh.clone(), "CPU"),
            };
            match dump_wave_mesh(&mesh, &path) {
                Ok(()) => println!("wave dump at {at} s (frame {}, {src}): {}", self.frames - 1, path.display()),
                Err(e) => eprintln!("{e}"),
            }
        }
        gfx.perf.lap(Stage::Present);

        if let Some(mut sw) = self.settings_window.take() {
            let mut window_actions = panel::Actions::default();
            let backdrop = if blur_on { self.drawn.window_backdrop.round() as u8 } else { 0 };
            // The system's material only where the window's surface lets it through; otherwise the scene's blur.
            let backdrop = if backdrop != 0 && !sw.transparent() { 0 } else { backdrop };
            sw.set_backdrop(self.window_look(if blur_on { backdrop } else { 255 }));
            let source = if backdrop == 0 { self.window_source(&gfx.window, &sw.window, sw.window.inner_size()) } else { None };
            let background = blur_on.then(|| (source, self.blur_look(0.0)));
            let level = &mut gfx.perf.level;
            let (api, renderer) = (gfx.api.as_str(), gfx.renderer.as_str());
            if let settings_window::Part::Vk(part) = &mut sw.part {
                vk.draw_window(part, &sw.window, backdrop != 0, background, |ui| {
                    window_actions = self.panel_ui(&ui.ctx().clone(), level, api, renderer, f.date, f.moment.date, ae_state, Some(self.ae_look(f)), Some(ui));
                });
            }
            gfx.perf.lap(Stage::Window);
            self.settings_window = Some(sw);
            if window_actions.hide_ui {
                self.close_settings = true;
            }
            actions.merge(window_actions);
        }
        self.draw_extras(gfx, f, ae_state.boost);
        if let Back::Vk(vk) = &mut gfx.back {
            vk.frame_done();
        }
        gfx.perf.lap(Stage::Extras);
        actions
    }

    /// The software renderer's frame: Nagare's own renderer draws the scene on the CPU and the panel over it, and the
    /// frame is blitted to the window (softgfx.rs). What it does not draw is held off (`hold_for_software`).
    fn frame_soft(&mut self, gfx: &mut Gfx, f: &FrameAt) -> panel::Actions {
        crate::postprocess::set_frame_rate(self.shutter_rate(f.dt));
        let Back::Soft(sb) = &mut gfx.back else { unreachable!() };
        let (width, height, scale, now, dt) = (f.width, f.height, f.scale, f.now, f.dt);
        if std::mem::take(&mut self.restart_render) {
            sb.scene.restart();
        }
        self.sim.update_wave(&self.wave_settings, dt, width, height, self.scene.sequence, f.fade.as_ref(), true);
        gfx.perf.lap(Stage::WaveSim);
        self.sail(f);
        gfx.perf.lap(Stage::Maru);
        // The simulations run every frame, so that they keep the clock's pace; the scene is drawn when it is due
        // (`soft_scene_due`), and otherwise its last picture shows under the settings.
        let scene_dt = self.soft_scene_due(dt);
        if let Some(scene_dt) = scene_dt {
            sb.scene.bake_disco(&self.disco);
            let under = sunglint::Under::new(self.sun_glint.as_ref(), &self.drawn, &self.stars.out, self.clouds);
            // The scene's canvas: the window's size times renderScale.
            let render_scale = self.drawn.render_scale.clamp(0.25, 1.0);
            let (cw, ch) = (((width as f64 * render_scale).round() as usize).max(1), ((height as f64 * render_scale).round() as usize).max(1));
            sb.scene.draw_scene(&self.sim.wave, &self.wave_settings, self.sim.fade.value, scene_dt, &f.moment, f.gamma, &self.ae_at_start(f.now), &self.wave_light, &under, cw, ch);
        }
        gfx.perf.lap(Stage::WaveDraw);
        self.run_particles(&gfx.window, f, None);
        gfx.perf.lap(Stage::ParticleSim);
        if scene_dt.is_some() {
            sb.scene.draw_particles(&self.sim.particles, &self.scene.iridescent_palette, f.gamma, &self.drawn);
            if self.disco.ball.is_some() {
                sb.scene.draw_disco(&self.disco, &self.sim.wave, self.sim.fade.value as f32, &self.drawn, [width as f32, height as f32]);
            }
        }
        gfx.perf.lap(Stage::ParticleDraw);
        if scene_dt.is_some() {
            sb.scene.draw_maru(&self.maru_chan, self.sim.fade.value as f32);
            sb.scene.draw_wireframe(&self.sim.wave, &self.drawn);
            let (_, cw, ch) = sb.scene.canvas();
            if let Some((raf, frame)) = self.boot_logo_frame(now, cw as u32, ch as u32) {
                sb.scene.draw_boot_logo(&raf, &frame);
            }
        }
        gfx.perf.lap(Stage::Maru);
        self.after_particles(&mut gfx.perf, f.wall);

        let ae_on = self.native_settings.ae_enabled != 0.0;
        let showing_ae = self.ui_visible || self.settings_window.is_some();
        if !showing_ae {
            self.panel.not_showing(&mut gfx.perf.level, &mut self.maru_time, &mut self.metering.on);
        }
        let ae_state = if ae_on { sb.scene.auto_exposure() } else { crate::auto_exposure::Reading::default() };
        let mut actions = panel::Actions::default();
        let size = [width as u32, height as u32];
        let ui = self.ui_visible || self.gear.is_some() || self.poke_hint(f.wall).is_some() || self.warning_look.is_some() || self.intro_showing() || self.tip_showing() || self.consent_showing() || self.update_card().is_some();
        if ui {
            let level = &mut gfx.perf.level;
            sb.egui.run(&gfx.window, |ui| {
                actions = self.scene_ui(ui.ctx(), level, (&gfx.api, &gfx.renderer, gfx.gear.as_ref(), gfx.update_logo.as_ref()), f, ae_state);
            });
            gfx.perf.lap(Stage::Panel);
        }

        let shots = self.due_shots(f.wall);
        let ae = (ae_on && gfx.perf.detailed()).then(|| sb.scene.auto_exposure());
        let look = self.metering_look(f);
        let inset = self.work_insets(&gfx.window);
        let info = self.overlay_info(width, height, &gfx.perf, ae, look, inset).map(|mut i| {
            i.graphics = gfx.api.clone();
            i
        });
        let overlay = info.and_then(|info| gfx.perf.overlay(size, scale as f32, &info, None));
        if overlay.is_some() {
            gfx.perf.lap(Stage::Overlay);
        }
        if let Err(e) = sb.present(&gfx.window, scene_dt.is_some(), ui, overlay, shots.first().map(|(_, p)| p.as_path())) {
            eprintln!("software renderer: {e}");
        }
        for (i, (at, path)) in shots.iter().enumerate() {
            if i > 0 {
                let _ = std::fs::copy(&shots[0].1, path);
            }
            println!("shot at {at} s (frame {}): {}", self.frames - 1, path.display());
        }
        for (at, path) in self.due_dumps(f.wall) {
            match dump_wave_mesh(&self.sim.wave.mesh, &path) {
                Ok(()) => println!("wave dump at {at} s (frame {}, CPU): {}", self.frames - 1, path.display()),
                Err(e) => eprintln!("{e}"),
            }
        }
        gfx.perf.lap(Stage::Present);

        if let Some(mut sw) = self.settings_window.take() {
            let mut window_actions = panel::Actions::default();
            let level = &mut gfx.perf.level;
            let (api, renderer) = (gfx.api.as_str(), gfx.renderer.as_str());
            if let settings_window::Part::Soft(part) = &mut sw.part {
                part.draw(&sw.window, SOFT_WINDOW_BACKGROUND, |ui| {
                    window_actions = self.panel_ui(&ui.ctx().clone(), level, api, renderer, f.date, f.moment.date, ae_state, Some(self.ae_look(f)), Some(ui));
                });
            }
            gfx.perf.lap(Stage::Window);
            self.settings_window = Some(sw);
            if window_actions.hide_ui {
                self.close_settings = true;
            }
            actions.merge(window_actions);
        }
        gfx.perf.lap(Stage::Extras);
        actions
    }

    /// The scene the boot logo plays: the firmware's own, or - aligned elsewhere, or with the user's image - the one
    /// `raf::customised` makes of it, kept while nothing it is made of changes. With bootLogoImage Yours and no image,
    /// or one that will not read, the console's logo, aligned.
    fn boot_logo_scene(&mut self, raf: Arc<nagare_scene::raf::Raf>) -> Arc<nagare_scene::raf::Raf> {
        let align = nagare_scene::raf::Align::from_setting(self.drawn.boot_logo_align);
        // Under --test, only an image NAGARE_BOOT_IMAGE names: never the user's own.
        let wanted = self.drawn.boot_logo_image != 0.0 && (self.options.test.is_none() || std::env::var_os("NAGARE_BOOT_IMAGE").is_some());
        let stamp = if wanted { boot_image::stamp() } else { None };
        if align == nagare_scene::raf::Align::Right && stamp.is_none() {
            self.boot_logo_custom = None;
            return raf;
        }
        let key = (Arc::as_ptr(&raf) as usize, stamp, align);
        if let Some((k, custom)) = &self.boot_logo_custom {
            if *k == key {
                return custom.clone();
            }
        }
        let image = stamp.and_then(|_| match boot_image::load() {
            Ok(image) => {
                self.boot_image_text = format!("{}, {} × {}", boot_image::FILE, image.width, image.height);
                Some(image)
            }
            Err(e) => {
                self.boot_image_text = format!("{}: {e}", boot_image::FILE);
                None
            }
        });
        let custom = Arc::new(nagare_scene::raf::customised(&raf, image.as_ref(), align));
        self.boot_logo_custom = Some((key, custom.clone()));
        custom
    }

    /// Takes in the file the boot image's picker returned, copying it beside the config.
    fn poll_boot_image(&mut self) {
        let Some(rx) = &self.boot_image_pick else { return };
        match rx.try_recv() {
            Ok(picked) => {
                self.boot_image_pick = None;
                if let Some(p) = picked {
                    match boot_image::import(&p) {
                        Ok(()) => {
                            self.boot_image_text.clear();
                            self.boot_logo_custom = None;
                            // Through the panel, as if by hand: so it is marked, and kept in the config.
                            if self.native_settings.boot_logo_image == 0.0 {
                                let (p, w, n) = (&mut self.particle_settings, &mut self.wave_settings, &mut self.native_settings);
                                self.panel.set_any("bootLogoImage", 1.0, p, w, n);
                            }
                        }
                        Err(e) => self.boot_image_text = format!("Not used: {e}"),
                    }
                }
            }
            Err(std::sync::mpsc::TryRecvError::Disconnected) => self.boot_image_pick = None,
            Err(_) => {}
        }
    }

    /// The boot logo's frame at `now`, drawn `width` x `height`, while it plays (raf.rs): raf.sprx starts coldboot.raf
    /// with the XMB's start, its script on the video output's resolution and the frame's aspect, and plays it to its
    /// end, which the start's own end does not cut short. A new start plays it again; the setting off, or no firmware,
    /// puts it away.
    fn boot_logo_frame(&mut self, now: f64, width: u32, height: u32) -> Option<(Arc<nagare_scene::raf::Raf>, nagare_scene::raf::Frame)> {
        let raf = nagare_scene::firmware::active().1.and_then(|a| a.boot_logo().cloned());
        let Some(raf) = raf else {
            self.boot_logo = None;
            self.boot_logo_custom = None;
            return None;
        };
        let raf = self.boot_logo_scene(raf);
        if let Some(start) = self.themes.boot_started() {
            if self.boot_logo.as_ref().is_none_or(|(s, _)| *s != start) {
                let lines = self.scene.video_output;
                let resolution = match lines {
                    480 => [720.0, 480.0],
                    720 => [1280.0, 720.0],
                    _ => [1920.0, 1080.0],
                };
                let aspect = width as f32 / height.max(1) as f32;
                let player = nagare_scene::raf::Player::new(raf.clone(), resolution, aspect).map_err(|e| eprintln!("boot logo: {e}")).ok();
                self.boot_logo = Some((start, player));
            }
        }
        let (start, slot) = self.boot_logo.as_mut()?;
        let player = slot.as_mut()?;
        if !Arc::ptr_eq(player.raf(), &raf) {
            *slot = None;
            return None;
        }
        let t = (now - *start).max(0.0);
        player.designed = self.drawn.boot_logo_curve != 0.0;
        match player.frame(t, width, height) {
            Ok(frame) if !frame.draws.is_empty() || player.playing(t) => Some((raf, frame)),
            Ok(_) => {
                *slot = None;
                None
            }
            Err(e) => {
                eprintln!("boot logo: {e}");
                *slot = None;
                None
            }
        }
    }

    /// The frame rate the grain's shutter follows (postprocess.rs): the rate observed, smoothed over
    /// grainShutterSmooth - or, under --test, the test clock's, rounded, so that a frame stays the same to the byte.
    fn shutter_rate(&self, dt: f64) -> f32 {
        if self.options.test.is_some() {
            (1.0 / dt.max(1e-6)).round() as f32
        } else {
            self.shutter_fps.max(1.0) as f32
        }
    }

    /// Opens and closes the extra windows (extra.rs) as the monitors setting, the wallpaper and the monitors ask: one
    /// behind each other monitor's icons under The backdrop on the others while the scene is the wallpaper, and the
    /// pretended one while it is wanted. Covers every monitor, or this one again, as the setting changes.
    fn extras_requests(&mut self, event_loop: &ActiveEventLoop) {
        let Some(gfx) = &self.gfx else { return };
        let mode = self.drawn.monitors.round() as u8;
        #[cfg(windows)]
        if let Some(w) = &mut self.wallpaper {
            if w.span() != (mode == 1) {
                w.cover(mode == 1);
            }
        }
        // The other monitors, by position, while the scene is the wallpaper; the one it is on left out.
        let mut wanted: Vec<Option<winit::monitor::MonitorHandle>> = Vec::new();
        if mode == 2 && self.is_wallpaper() {
            let own = gfx.window.current_monitor().map(|m| m.position());
            wanted.extend(event_loop.available_monitors().filter(|m| Some(m.position()) != own).map(Some));
        }
        if self.pretend {
            wanted.push(None);
        }
        let key = |m: &Option<winit::monitor::MonitorHandle>| m.as_ref().map(|m| (m.position().x, m.position().y));
        // Those no longer wanted go; those missing open.
        let keep: Vec<Option<(i32, i32)>> = wanted.iter().map(key).collect();
        let mut i = 0;
        while i < self.extras.len() {
            if keep.contains(&self.extras[i].monitor) {
                i += 1;
            } else {
                let x = self.extras.remove(i);
                x.close(match &gfx.back {
                    Back::Vk(v) => Some(v),
                    Back::Gl(_) | Back::Soft(_) => None,
                });
            }
        }
        for m in &wanted {
            if self.extras.iter().any(|x| x.monitor == key(m)) {
                continue;
            }
            let opened = match &gfx.back {
                Back::Gl(g) => extra::Extra::open_gl(event_loop, &g.config, &g.context, &g.surface, g.gl.clone(), m.as_ref()),
                Back::Vk(v) => extra::Extra::open_vk(event_loop, v, m.as_ref()),
                Back::Soft(_) => Err("not under the software renderer".to_string()),
            };
            match opened {
                Ok(x) => {
                    #[cfg(windows)]
                    let mut x = x;
                    #[cfg(windows)]
                    if x.monitor.is_some() {
                        match Self::hwnd(&x.window).ok_or_else(|| "no window handle".to_string()).and_then(|h| wallpaper::Wallpaper::attach(h, false)) {
                            Ok(w) => x.wallpaper = Some(w),
                            Err(e) => {
                                eprintln!("another monitor: {e}");
                                continue;
                            }
                        }
                    }
                    self.extras.push(x);
                }
                Err(e) => {
                    eprintln!("another monitor: {e}");
                    if m.is_none() {
                        self.pretend = false;
                    }
                }
            }
        }
    }

    /// Draws the extra windows (extra.rs) after the main frame: the scene without its wave, at the exposure auto
    /// exposure reached here (`boost`, read back), auto exposure itself off in them.
    fn draw_extras(&mut self, gfx: &mut Gfx, f: &FrameAt, boost: f64) {
        if self.extras.is_empty() {
            return;
        }
        let mut wave = self.wave_settings.clone();
        wave.exposure += boost;
        let mut native = self.ae_at_start(f.now).into_owned();
        native.ae_enabled = 0.0;
        let (sim, extras) = (&self.sim, &mut self.extras);
        match &mut gfx.back {
            Back::Gl(g) => {
                let gl = &*g.gl;
                for x in extras.iter_mut() {
                    let extra::Part::Gl { surface, spline } = &mut x.part else { continue };
                    let size = x.window.inner_size();
                    if size.width == 0 || size.height == 0 || g.context.make_current(surface).is_err() {
                        continue;
                    }
                    unsafe {
                        gl.disable(glow::SCISSOR_TEST);
                        gl.disable(glow::CULL_FACE);
                        gl.disable(glow::FRAMEBUFFER_SRGB);
                        gl.color_mask(true, true, true, true);
                        gl.bind_framebuffer(glow::FRAMEBUFFER, None);
                        gl.viewport(0, 0, size.width as i32, size.height as i32);
                    }
                    spline.draw(gl, &sim.wave, sim.fade.value, &wave, f.dt, size.width as i32, size.height as i32, &f.moment, f.gamma, &native, None, &wavelight::WaveLight::default(), None, None, &mut |_| {});
                    let _ = surface.swap_buffers(&g.context);
                    #[cfg(windows)]
                    if let Some(w) = &mut x.wallpaper {
                        w.frame_presented();
                    }
                }
                let _ = g.context.make_current(&g.surface);
            }
            Back::Vk(v) => {
                for x in extras.iter_mut() {
                    let extra::Part::Vk(part) = &mut x.part else { continue };
                    v.draw_extra(part, &x.window, sim, &wave, f.dt, &f.moment, f.gamma, &native);
                    #[cfg(windows)]
                    if let Some(w) = &mut x.wallpaper {
                        w.frame_presented();
                    }
                }
            }
            Back::Soft(_) => {}
        }
    }

    /// Closes every extra window: the renderer goes, or the app does.
    fn close_extras(&mut self) {
        let vk = match self.gfx.as_ref().map(|g| &g.back) {
            Some(Back::Vk(v)) => Some(&**v),
            _ => None,
        };
        for x in self.extras.drain(..) {
            x.close(vk);
        }
    }

    /// Opens or closes the settings window as asked, now that the event loop is at hand.
    fn settings_window_requests(&mut self, event_loop: &ActiveEventLoop) {
        if self.gfx.is_none() {
            return;
        }
        if self.close_settings {
            self.close_settings = false;
            self.close_settings_now();
        }
        let Some(gfx) = &self.gfx else { return };
        if let Some(near) = self.settings_request.take() {
            if self.settings_window.is_some() {
                return;
            }
            let title = format!("{PRODUCT} - Settings");
            let opened = match &gfx.back {
                Back::Gl(g) => SettingsWindow::open(event_loop, &g.config, &g.context, &g.surface, g.gl.clone(), &title, near),
                Back::Vk(v) => SettingsWindow::open_vk(event_loop, v, &title, near),
                Back::Soft(_) => SettingsWindow::open_soft(event_loop, &title, near),
            };
            match opened {
                Ok(sw) => {
                    self.settings_count += 1;
                    if std::mem::take(&mut self.shield_pending) {
                        self.shield = Self::shield_at_pointer(&sw.window, self.start.elapsed().as_secs_f64()).map(|s| (true, s));
                    }
                    self.settings_window = Some(sw);
                }
                Err(e) => eprintln!("settings window: {e}"),
            }
        }
    }

    /// The poke shield for a settings window just opened: where the pointer is, in the window's pixels.
    #[cfg(windows)]
    fn shield_at_pointer(window: &Window, now: f64) -> Option<shield::Shield> {
        use windows_sys::Win32::Foundation::POINT;
        use windows_sys::Win32::UI::WindowsAndMessaging::GetCursorPos;
        let mut p = POINT { x: 0, y: 0 };
        if unsafe { GetCursorPos(&mut p) } == 0 {
            return None;
        }
        let at = window.inner_position().ok()?;
        Some(shield::Shield::new(f64::from(p.x - at.x), f64::from(p.y - at.y), window.scale_factor(), now))
    }

    #[cfg(not(windows))]
    fn shield_at_pointer(_window: &Window, _now: f64) -> Option<shield::Shield> {
        None
    }

    /// Whether the poke shield on the settings window (`settings`) or the scene's refuses this left-button event at
    /// (x, y), in the window's pixels: a press inside it while it holds, and that press's release.
    fn shielded(&mut self, settings: bool, pressed: bool, x: f64, y: f64) -> bool {
        let now = self.start.elapsed().as_secs_f64();
        match &mut self.shield {
            Some((on, s)) if *on == settings => {
                if pressed {
                    s.press(x, y, now)
                } else {
                    s.release()
                }
            }
            _ => false,
        }
    }

    /// Closes the settings window now, if it is open, and forgets a request to open one.
    fn close_settings_now(&mut self) {
        self.settings_request = None;
        let Some(sw) = self.settings_window.take() else { return };
        let gl = self.gfx.as_ref().and_then(|g| match &g.back {
            Back::Gl(g) => Some((&g.context, &g.surface)),
            Back::Vk(_) | Back::Soft(_) => None,
        });
        sw.close(gl);
    }

    /// Saves the config if it differs from what was last saved or loaded.
    fn save_config(&mut self) {
        if let Some(status) = self.config_writer.take_status() {
            self.config_status = status;
        }
        if !self.options.save {
            return;
        }
        let mut value = self.panel.to_json(&self.scene, &self.particle_settings, &self.wave_settings, &self.native_settings);
        // Which version wrote it, so that a later one knows what to carry over (config::carry_over).
        value["writtenBy"] = env!("CARGO_PKG_VERSION").into();
        value["fps"] = fps_json(self.saved_fps);
        for (key, text) in PROCESS_KEYS.iter().zip(&self.processes) {
            value[*key] = text.clone().into();
        }
        value["maruTime"] = self.maru_time.into();
        value["firmware"] = self.firmware.to_json();
        value["epilepsyWarningSeen"] = self.warning_seen.into();
        value["introSeen"] = self.intro_seen.into();
        value["fpsAuto"] = self.fps_auto.into();
        value["pokeTipDismissed"] = (!self.poke_tip).into();
        value["scrollHintDismissed"] = (!self.panel.scroll_hint).into();
        value["updateConsent"] = self.update_consent.map_or(serde_json::Value::Null, |c| c.into());
        value["updateAuto"] = self.update_auto.into();
        value["updateNext"] = self.update_next.round().into();
        value["updateLater"] = self.update_later.as_ref().map_or(serde_json::Value::Null, |(v, until)| serde_json::json!({ "version": v, "until": until.round() }));
        value["updateSkip"] = self.update_skip.as_ref().map_or(serde_json::Value::Null, |v| v.as_str().into());
        value["updateNotified"] = self.update_notified.as_ref().map_or(serde_json::Value::Null, |v| v.as_str().into());
        value["titleRandom"] = self.panel.title.remembered.into();
        keep_renderer(&mut value, &self.renderer_saved);
        let text = value.to_string();
        if text == self.config_saved || config::file().is_none() {
            return;
        }
        let pretty = serde_json::to_string_pretty(&value).unwrap_or(text.clone());
        self.config_writer.write(pretty);
        self.config_saved = text;
    }

    fn is_wallpaper(&self) -> bool {
        #[cfg(windows)]
        return self.wallpaper.is_some();
        #[cfg(not(windows))]
        false
    }

    /// Writes the report --report asks for, and prints its summary.
    fn write_report(&mut self) {
        let (Some(path), Some(gfx)) = (self.options.report.take(), &self.gfx) else { return };
        let mut report = gfx.perf.report();
        report["args"] = self.options.args.clone().into();
        report["renderer"] = gfx.renderer.clone().into();
        report["api"] = gfx.api.clone().into();
        let size = gfx.window.inner_size();
        report["size"] = serde_json::json!([size.width, size.height]);
        report["pacing"] = self.pacing.describe().into();
        // Each thread's CPU time over the whole run, the busiest first: the app's own, the driver's, the system's.
        let mut threads = cpu::threads(self.cpu_watch.main_thread());
        threads.sort_by(|a, b| b.seconds.total_cmp(&a.seconds));
        report["threads"] = threads
            .iter()
            .map(|t| serde_json::json!({ "id": t.id, "name": if t.main { "main" } else { t.name.as_str() }, "cpu_seconds": t.seconds }))
            .collect();
        let a = &self.cpu_applied;
        report["cpu"]["topology"] = a.topology.clone().into();
        report["cpu"]["placement"] = a.placement.clone().into();
        report["cpu"]["qos"] = a.qos.clone().into();
        report["cpu"]["priority"] = a.priority.clone().into();
        println!("{}", perf::summary(&report));
        for t in threads.iter().take(6) {
            println!("thread {:>8}  {:7.3} s  {}", t.id, t.seconds, if t.main { "main" } else { &t.name });
        }
        let text = serde_json::to_string_pretty(&report).unwrap_or_default();
        if let Err(e) = std::fs::write(&path, text) {
            eprintln!("report {}: {e}", path.display());
        }
    }

    fn shutdown(&mut self) {
        self.write_report();
        self.save_config();
        self.config_writer.finish();
        #[cfg(windows)]
        self.retire(true);
        #[cfg(windows)]
        if let Some(w) = self.wallpaper.take() {
            w.detach(false);
        }
        self.close_settings_now();
        self.close_extras();
        if let Some(gfx) = &mut self.gfx {
            gfx.perf.destroy();
            if let Back::Gl(g) = &mut gfx.back {
                g.overlay.destroy();
                g.egui.destroy();
            }
        }
    }
}

fn arrow(key: &Key) -> Option<usize> {
    match key {
        Key::Named(NamedKey::ArrowLeft) => Some(input::LEFT),
        Key::Named(NamedKey::ArrowRight) => Some(input::RIGHT),
        Key::Named(NamedKey::ArrowUp) => Some(input::UP),
        Key::Named(NamedKey::ArrowDown) => Some(input::DOWN),
        _ => None,
    }
}

impl ApplicationHandler for App {
    fn resumed(&mut self, event_loop: &ActiveEventLoop) {
        if self.gfx.is_some() {
            return;
        }
        vk::gpu::set_shader_checks(self.native_settings.shader_checks != 0.0);
        let gfx = self.create_gfx(event_loop, !self.options.wallpaper);
        #[cfg(windows)]
        if let Some(hwnd) = Self::hwnd(&gfx.window).filter(|_| self.options.test.is_none()) {
            if !wallpaper::register_hotkey(hwnd) {
                eprintln!("Ctrl+Alt+Shift+W is taken by another program; the wallpaper toggle is the panel's and the tray's");
            }
        }
        self.gfx = Some(gfx);
        if self.options.test.is_none() {
            self.neighbour = Some(neighbour::Watch::start());
        }
        let watchdog = if self.options.test.is_some() {
            Some("not started: --test".to_string())
        } else if !self.options.watchdog {
            Some("not started: --no-watchdog".to_string())
        } else {
            None
        };
        if let Some(status) = watchdog {
            eprintln!("watchdog: {status}");
            *self.watchdog.lock().unwrap() = status;
        } else {
            // Looking through the processes and starting one takes a few milliseconds, which the first frame need not
            // wait for.
            // What the watchdog starts the app with again: the arguments as given, but for the flags of this start.
            let args: Vec<String> = self.options.raw_args.iter().filter(|a| *a != boot_sound::STARTUP && *a != boot_sound::RESTARTED).cloned().collect();
            let shared = self.watchdog.clone();
            let spawned = std::thread::Builder::new().name("watchdog check".into()).spawn(move || {
                cpu::lowest_priority();
                let status = watchdog::ensure(&args);
                eprintln!("watchdog: {status}");
                if let Ok(mut s) = shared.lock() {
                    *s = status;
                }
            });
            if let Err(e) = spawned {
                *self.watchdog.lock().unwrap() = format!("not started: {e}");
            }
        }
        #[cfg(windows)]
        if self.options.test.is_none() {
            if let Err(e) = presence::start() {
                eprintln!("presence: {e}");
            }
            if presence::locked_at_start() {
                eprintln!("presence: the session was locked as Nagare started in it; waiting for its user");
            }
            match tray::Tray::new(PRODUCT) {
                Ok(t) => self.tray = Some(t),
                Err(e) => eprintln!("tray: {e}"),
            }
        }
        #[cfg(windows)]
        if self.options.wallpaper {
            self.toggle_wallpaper();
        }
        // --settings opens them: their own window behind the icons, the panel otherwise.
        if self.options.settings {
            if self.is_wallpaper() {
                self.settings_request = Some(None);
            } else {
                self.ui_visible = true;
            }
        }
        self.choose_pacing();
    }

    fn window_event(&mut self, event_loop: &ActiveEventLoop, id: WindowId, event: WindowEvent) {
        // While the scene is stopped, its window only closes.
        if self.gfx.is_none() && matches!(event, WindowEvent::CloseRequested) && self.stash.is_some() {
            self.shutdown();
            event_loop.exit();
            return;
        }
        let settings_window = self.settings_window.as_ref().is_some_and(|sw| sw.id() == id);
        // A window that is neither the scene's, the settings' nor another monitor's - one replaced behind the icons and
        // standing until its successor's first frame (`retire`), or gone since - answers for nothing: its events are
        // left alone, so that they do not move the scene in the new window.
        let scene_window = self.gfx.as_ref().is_some_and(|g| g.window.id() == id);
        if !scene_window && !settings_window && !self.extras.iter().any(|x| x.id() == id) {
            return;
        }
        // The poke shield follows the pointer - leaving its circle ends it - and takes its clicks before egui sees them.
        if let WindowEvent::CursorMoved { position, .. } = &event {
            let now = self.start.elapsed().as_secs_f64();
            if let Some((on, s)) = &mut self.shield {
                if *on == settings_window {
                    s.moved(position.x, position.y, now);
                }
            }
        }
        if let WindowEvent::MouseInput { state, button: MouseButton::Left, .. } = event {
            let (x, y) = if settings_window { self.settings_cursor } else { self.cursor };
            if self.shielded(settings_window, state == ElementState::Pressed, x, y) {
                return;
            }
        }
        let Some(gfx) = &mut self.gfx else { return };
        if let (true, WindowEvent::CursorMoved { position, .. }) = (settings_window, &event) {
            self.settings_cursor = (position.x, position.y);
        }
        // An extra window's own events (extra.rs): its size, and the pretended one closed by its button.
        if let Some(i) = self.extras.iter().position(|x| x.id() == id) {
            let context = match &gfx.back {
                Back::Gl(g) => Some(&g.context),
                Back::Vk(_) | Back::Soft(_) => None,
            };
            if self.extras[i].on_event(context, &event) {
                let x = self.extras.remove(i);
                if x.monitor.is_none() {
                    self.pretend = false;
                }
                x.close(match &gfx.back {
                    Back::Vk(v) => Some(v),
                    Back::Gl(_) | Back::Soft(_) => None,
                });
            }
            return;
        }
        // The settings window's own events: egui's, and closing it.
        if let Some(sw) = self.settings_window.as_mut().filter(|sw| sw.id() == id) {
            let context = match &gfx.back {
                Back::Gl(g) => Some(&g.context),
                Back::Vk(_) | Back::Soft(_) => None,
            };
            let consumed = sw.on_event(context, &event);
            match event {
                WindowEvent::CloseRequested => self.close_settings = true,
                WindowEvent::KeyboardInput { event, .. }
                    if !consumed && event.state == ElementState::Pressed && event.logical_key == Key::Named(NamedKey::Escape) =>
                {
                    self.close_settings = true
                }
                _ => {}
            }
            return;
        }
        let (consumed, ctx) = match &mut gfx.back {
            Back::Gl(g) => (self.ui_visible && g.egui.on_window_event(&gfx.window, &event).consumed, g.egui.egui_ctx.clone()),
            Back::Vk(v) => (self.ui_visible && v.egui.on_window_event(&gfx.window, &event).consumed, v.egui.ctx.clone()),
            Back::Soft(s) => (self.ui_visible && s.egui.on_window_event(&gfx.window, &event).consumed, s.egui.ctx.clone()),
        };
        let over_ui = self.ui_visible && (ctx.is_pointer_over_egui() || ctx.egui_is_using_pointer());
        let scale = gfx.window.scale_factor();
        let now = self.start.elapsed().as_secs_f64();
        match event {
            WindowEvent::CloseRequested => {
                self.shutdown();
                event_loop.exit();
            }
            WindowEvent::Resized(size) => match &mut gfx.back {
                Back::Gl(g) => {
                    if let (Some(w), Some(h)) = (NonZeroU32::new(size.width), NonZeroU32::new(size.height)) {
                        g.surface.resize(&g.context, w, h);
                    }
                }
                Back::Vk(v) => v.resize(size.width, size.height),
                // Its buffer follows the window's size as it is drawn.
                Back::Soft(_) => {}
            },
            // A window dragged to another monitor may have another refresh rate.
            WindowEvent::Moved(_) => {
                let hz = gfx.window.current_monitor().and_then(|m| m.refresh_rate_millihertz());
                let known = match self.pacing {
                    Pacing::Vsync { hz: h } => h,
                    Pacing::Divided { hz: h, .. } => Some(h),
                    Pacing::Timer { .. } | Pacing::Free => hz.map(|m| m as f64 / 1000.0),
                };
                if hz.map(|m| m as f64 / 1000.0) != known {
                    self.choose_pacing();
                }
            }
            WindowEvent::RedrawRequested => {
                let size = gfx.window.inner_size();
                if size.width == 0 || size.height == 0 {
                    std::thread::sleep(Duration::from_millis(50));
                    // Minimized, the wall's time is skipped; a test's clock counts frames and simply waits, so that the
                    // frame after is the same as without the minimizing (the wall's time in `last` would stop it).
                    if self.options.test.is_none() {
                        self.last = Some((self.start.elapsed().as_secs_f64() - self.epoch).max(0.0));
                    }
                } else {
                    self.frame();
                    // The next frame asked for here too, not only from about_to_wait: in Windows' modal loops - a window
                    // dragged, the tray icon's menu open, a caption button's tooltip - messages are still dispatched,
                    // but the loop never comes back to about_to_wait, and the scene would stand still.
                    if let (true, Some(gfx)) = (self.drawing, &self.gfx) {
                        gfx.window.request_redraw();
                    }
                }
            }
            WindowEvent::KeyboardInput { event, .. } if !consumed => {
                let pressed = event.state == ElementState::Pressed;
                if let Some(dir) = arrow(&event.logical_key) {
                    if pressed {
                        self.input.key_down(dir, event.repeat);
                    } else {
                        self.input.key_up(dir);
                    }
                } else if pressed && !event.repeat {
                    if let Key::Character(c) = &event.logical_key {
                        if c.eq_ignore_ascii_case("h") {
                            self.ui_visible = !self.ui_visible;
                        }
                    }
                }
            }
            WindowEvent::CursorMoved { position, .. } => {
                self.cursor = (position.x, position.y);
                let size = gfx.window.inner_size();
                self.input.moved(position.x, position.y, size.width as f64, size.height as f64, over_ui);
            }
            WindowEvent::CursorLeft { .. } => self.input.left(),
            WindowEvent::MouseInput { state, button: MouseButton::Left, .. } => match state {
                ElementState::Pressed if !over_ui && self.card_click(self.cursor.0, self.cursor.1) => {}
                ElementState::Pressed if !over_ui && self.tip_dismissed_by(self.cursor.0, self.cursor.1) => {}
                ElementState::Pressed if self.gear.as_ref().is_some_and(|g| g.hit(self.cursor.0, self.cursor.1, scale)) => {
                    self.gear = None;
                    self.toggle_settings(None);
                }
                ElementState::Pressed if !over_ui => {
                    self.gear = None;
                    self.input.press(self.cursor.0, self.cursor.1);
                    let size = self.gfx.as_ref().map_or((0, 0), |g| (g.window.inner_size().width, g.window.inner_size().height));
                    self.poke(now, self.cursor.0, self.cursor.1, None, size, scale);
                }
                ElementState::Released => {
                    self.input.release();
                    self.poke_release(Some(self.cursor), scale);
                }
                _ => {}
            },
            // Right-clicking the scene shows the gear where the button went down, as right-clicking the desktop does
            // behind the icons.
            WindowEvent::MouseInput { state: ElementState::Pressed, button: MouseButton::Right, .. } => {
                self.gear = None;
                self.right_press = (!over_ui).then_some((self.cursor.0, self.cursor.1, None));
            }
            WindowEvent::MouseInput { state: ElementState::Released, button: MouseButton::Right, .. } => {
                if let (Some((x, y, screen)), false) = (self.right_press.take(), over_ui) {
                    if self.native_settings.logo_on_right_click != 0.0 {
                        self.gear = Some(Gear { x, y, screen, at: now });
                    }
                }
            }
            WindowEvent::Focused(false) => self.input.blur(),
            _ => {}
        }
    }

    fn about_to_wait(&mut self, event_loop: &ActiveEventLoop) {
        if self.exit {
            self.shutdown();
            event_loop.exit();
            return;
        }
        self.apply_cpu();
        // A window replaced behind the icons whose successor has not drawn in RETIRE_AFTER.
        #[cfg(windows)]
        self.retire(false);
        // Nothing reaches out before the scene has been seen: started behind a lock, Nagare waits for its user.
        if self.seen || !self.paused {
            self.update_tick();
        }
        let now = self.start.elapsed().as_secs_f64();
        if self.shield.as_ref().is_some_and(|(on, s)| !s.alive(now) || (*on && self.settings_window.is_none())) {
            self.shield = None;
        }
        if self.gfx.is_some() {
            self.follow_api(event_loop);
        }
        #[cfg(windows)]
        {
            if let (Some(at), Some(tray)) = (self.norb_at, &self.tray) {
                if self.frame_now >= at {
                    self.norb_at = None;
                    match tray.notify(NORB_TITLE, NORB_TEXT, Some(NORB_BUTTON), tray::Picture::Logo) {
                        Ok(how) => eprintln!("tray: the first start's notification shown {how}"),
                        Err(e) => eprintln!("tray: could not show the first start's notification: {e}"),
                    }
                }
            }
            self.tray_update();
            let command = self.tray.as_ref().and_then(|t| t.take()).or_else(|| single::show_requested().then_some(tray::Command::Settings));
            let toggle = wallpaper::hotkey_pressed() || matches!(command, Some(tray::Command::ToggleWallpaper));
            // A stopped scene is made again for what needs it.
            if toggle || matches!(command, Some(tray::Command::Settings)) {
                self.wake(event_loop);
            }
            if toggle {
                self.toggle_wallpaper();
            }
            match command {
                Some(tray::Command::ToggleWallpaper) => {}
                Some(tray::Command::Update) => match self.updater.status() {
                    update::Status::Ready { .. } => self.install_update(),
                    update::Status::Available { version } => update::open_page(&update::release_page(&version)),
                    _ => {}
                },
                Some(tray::Command::Settings) => {
                    if self.is_wallpaper() {
                        if self.settings_window.is_none() {
                            self.settings_request = Some(None);
                        } else if let Some(sw) = &self.settings_window {
                            sw.window.focus_window();
                        }
                    } else if let Some(gfx) = &self.gfx {
                        self.ui_visible = true;
                        gfx.window.focus_window();
                    }
                }
                Some(tray::Command::Exit) => {
                    self.shutdown();
                    event_loop.exit();
                    return;
                }
                None => {}
            }
        }
        // What the conditions ask the watcher to look at, then what they ask of the scene.
        if let Some(watch) = &self.neighbour {
            let scene = self.gfx.as_ref().map(|g| &g.window).or(self.stash.as_ref().map(|s| &s.window));
            #[cfg(windows)]
            let hwnd = scene.and_then(Self::hwnd).map_or(0, |h| h as isize);
            #[cfg(not(windows))]
            let hwnd = scene.map_or(0, |_| 0);
            let shown = self.settings_showing() || self.gfx.as_ref().is_some_and(|g| g.perf.detailed());
            if let Some(gfx) = &self.gfx {
                if self.renderer != gfx.renderer {
                    self.renderer = gfx.renderer.clone();
                }
            }
            let mut all: Vec<String> = self.process_lists.concat();
            all.sort();
            all.dedup();
            watch.want(hwnd, &all, self.native_settings.when_gpu_memory != 0.0, shown, &self.renderer);
        }
        if self.settings_request.is_some() {
            self.wake(event_loop);
        }
        #[cfg_attr(not(windows), allow(unused_mut))]
        let mut draw = self.give_way(event_loop);
        self.settings_window_requests(event_loop);
        self.extras_requests(event_loop);
        // No frames while no one can see them: the loop waits for the next message - the unlock, the display coming
        // back - and looks again twice a second. The first frame after takes no time from the pause.
        #[cfg(windows)]
        {
            let unseen = presence::unseen() && self.options.test.is_none();
            if unseen != self.paused {
                self.paused = unseen;
                eprintln!("{}", if unseen { format!("paused: {}", presence::why()) } else { "resumed".to_string() });
                if !unseen {
                    self.last = None;
                    self.wall_last = None;
                }
            }
            draw &= !unseen;
            if unseen && !self.seen && !self.darkened {
                self.darkened = true;
                self.darkness();
            }
        }
        // Paused or stopped, the loop looks again four times a second. A window is sent no WM_PAINT while hidden, so the
        // scene's first frame behind the icons, drawn before it is shown, is drawn from here.
        #[cfg(windows)]
        let hidden = self.wallpaper.as_ref().is_some_and(|w| w.hidden());
        #[cfg(not(windows))]
        let hidden = false;
        self.drawing = draw && !hidden && self.gfx.is_some();
        match &self.gfx {
            Some(_) if draw && hidden => {
                event_loop.set_control_flow(ControlFlow::Poll);
                self.frame();
            }
            Some(gfx) if draw => {
                event_loop.set_control_flow(ControlFlow::Wait);
                gfx.window.request_redraw();
            }
            _ => event_loop.set_control_flow(ControlFlow::WaitUntil(Instant::now() + Duration::from_millis(250))),
        }
    }
}

/// A poke's bounce at `u` of its time, 1 at its peak: e^(-l u) sin(2 pi u), a spring's damped swing over one cycle,
/// l making the swing back `rebound` times the push (e^(-l/2)), and closed by 1 - u^6 so that it ends at rest, its
/// speed and all.
fn bounce_curve(u: f64, rebound: f64) -> f64 {
    use std::f64::consts::TAU;
    let l = -2.0 * rebound.clamp(0.01, 0.9).ln();
    let f = |u: f64| (-l * u).exp() * (TAU * u).sin() * (1.0 - u.powi(6));
    let peak = (TAU / l).atan() / TAU;
    f(u.clamp(0.0, 1.0)) / f(peak)
}

fn main() {
    watchdog::log_panics();
    let args: Vec<String> = std::env::args().skip(1).collect();
    let shown = args.iter().map(|a| if a.contains(' ') { format!("\"{a}\"") } else { a.clone() }).collect::<Vec<_>>().join(" ");
    let mut options = Options {
        wallpaper: cfg!(windows),
        ui: true,
        max_fps: None,
        perf_overlay: 0,
        metering_overlay: false,
        pretend_monitor: false,
        ae: false,
        renderer: None,
        args: shown,
        test: None,
        size: None,
        at: None,
        sets: Vec::new(),
        sets_at: Vec::new(),
        shots: Vec::new(),
        dump_wave: Vec::new(),
        dump_particles: Vec::new(),
        exit_after: None,
        report: None,
        warmup: 1.0,
        settings: false,
        tab: None,
        save: true,
        watchdog: true,
        raw_args: args.clone(),
        first_start: false,
        startup: false,
        restarted: false,
        firmware: None,
    };
    // What --test sets, unless given outright.
    let (mut ui_given, mut wallpaper_given) = (false, false);
    let mut test_date = NaiveDateTime::parse_from_str("2026-06-15T20:30:00", "%Y-%m-%dT%H:%M:%S").unwrap();
    let mut test_dt = 1.0 / 60.0;
    let mut test = false;
    let mut args = args.into_iter();
    let seconds = |s: Option<String>| s.and_then(|n| n.parse::<f64>().ok()).filter(|n| n.is_finite() && *n >= 0.0);
    while let Some(arg) = args.next() {
        let ok = match arg.as_str() {
            "--test" => {
                test = true;
                true
            }
            "--test-date" => match args.next().and_then(|d| NaiveDateTime::parse_from_str(&d, "%Y-%m-%dT%H:%M:%S").ok()) {
                Some(d) => {
                    test_date = d;
                    true
                }
                None => false,
            },
            "--test-dt" => match seconds(args.next()).filter(|s| *s > 0.0) {
                Some(s) => {
                    test_dt = s;
                    true
                }
                None => false,
            },
            "--at" => {
                options.at = args.next().and_then(|s| {
                    let (x, y) = s.split_once(',')?;
                    Some((x.trim().parse::<i32>().ok()?, y.trim().parse::<i32>().ok()?))
                });
                options.at.is_some()
            }
            "--size" => {
                options.size = args.next().and_then(|s| {
                    let (w, h) = s.split_once('x')?;
                    Some((w.parse::<u32>().ok()?, h.parse::<u32>().ok()?)).filter(|(w, h)| *w > 0 && *h > 0)
                });
                options.size.is_some()
            }
            "--set" => match args.next().and_then(|s| {
                let (k, v) = s.split_once('=')?;
                Some((k.to_string(), v.parse::<f64>().ok().filter(|v| v.is_finite())?))
            }) {
                Some(set) => {
                    options.sets.push(set);
                    true
                }
                None => false,
            },
            "--set-at" => match args.next().and_then(|s| {
                let (at, set) = s.split_once(':')?;
                let (k, v) = set.split_once('=')?;
                Some((seconds(Some(at.to_string()))?, k.to_string(), v.parse::<f64>().ok().filter(|v| v.is_finite())?))
            }) {
                Some(set) => {
                    options.sets_at.push(set);
                    true
                }
                None => false,
            },
            "--shot" => match args.next().and_then(|s| {
                let (at, path) = s.split_once('=')?;
                Some((seconds(Some(at.to_string()))?, std::path::PathBuf::from(path)))
            }) {
                Some(shot) => {
                    options.shots.push(shot);
                    true
                }
                None => false,
            },
            "--dump-wave" => match args.next().and_then(|s| {
                let (at, path) = s.split_once('=')?;
                Some((seconds(Some(at.to_string()))?, std::path::PathBuf::from(path)))
            }) {
                Some(dump) => {
                    options.dump_wave.push(dump);
                    true
                }
                None => false,
            },
            "--dump-particles" => match args.next().and_then(|s| {
                let (at, path) = s.split_once('=')?;
                Some((seconds(Some(at.to_string()))?, std::path::PathBuf::from(path)))
            }) {
                Some(dump) => {
                    options.dump_particles.push(dump);
                    true
                }
                None => false,
            },
            "--exit-after" => {
                options.exit_after = seconds(args.next());
                options.exit_after.is_some()
            }
            "--report" => {
                options.report = args.next().map(std::path::PathBuf::from);
                options.report.is_some()
            }
            "--warmup" => match seconds(args.next()) {
                Some(s) => {
                    options.warmup = s;
                    true
                }
                None => false,
            },
            "--fps" => {
                options.max_fps = args.next().and_then(|n| n.parse::<f64>().ok()).filter(|n| *n > 0.0).map(|n| n.max(panel::MIN_FPS));
                options.max_fps.is_some()
            }
            "--metering-overlay" => {
                options.metering_overlay = true;
                true
            }
            "--pretend-monitor" => {
                options.pretend_monitor = true;
                true
            }
            "--perf-overlay" => match args.next().and_then(|n| n.parse::<u8>().ok()).filter(|n| *n <= 3) {
                Some(level) => {
                    options.perf_overlay = level;
                    true
                }
                None => false,
            },
            "--wallpaper" => {
                options.wallpaper = true;
                wallpaper_given = true;
                true
            }
            "--window" => {
                options.wallpaper = false;
                wallpaper_given = true;
                true
            }
            "--no-ui" => {
                options.ui = false;
                ui_given = true;
                true
            }
            "--ui" => {
                options.ui = true;
                ui_given = true;
                true
            }
            "--settings" => {
                options.settings = true;
                true
            }
            "--tab" => {
                options.tab = args.next();
                options.tab.is_some()
            }
            "--no-save" => {
                options.save = false;
                true
            }
            #[cfg(windows)]
            "--update-fetch" => {
                let url = args.next().unwrap_or_default();
                // Through the proxy as Nagare would go: network.json's, or the one NAGARE_NETWORK points to.
                net::follow(&net::load(std::env::var_os("NAGARE_NETWORK").is_some()));
                match update::probe(&url) {
                    Ok(said) => println!("{said}"),
                    Err(e) => println!("refused or failed: {e}"),
                }
                std::process::exit(0);
            }
            "--no-watchdog" => {
                options.watchdog = false;
                true
            }
            "--config" => match args.next() {
                Some(path) => {
                    config::choose(std::path::PathBuf::from(path));
                    true
                }
                None => false,
            },
            "--ae" => {
                options.ae = true;
                true
            }
            "--firmware" => {
                options.firmware = args.next().map(std::path::PathBuf::from);
                options.firmware.is_some()
            }
            "--first-start" => {
                options.first_start = true;
                true
            }
            boot_sound::STARTUP => {
                options.startup = true;
                true
            }
            boot_sound::RESTARTED => {
                options.restarted = true;
                true
            }
            "--renderer" => {
                options.renderer = match args.next().map(|a| a.to_ascii_lowercase()).as_deref() {
                    Some("opengl" | "gl") => Some(Api::OpenGl),
                    Some("vulkan" | "vk" | "metal") => Some(Api::Vulkan),
                    Some("d3d12" | "dx12" | "direct3d" | "d3d") if cfg!(windows) => Some(Api::D3d12),
                    Some("software" | "warp") => Some(Api::Software),
                    _ => None,
                };
                options.renderer.is_some()
            }
            _ => false,
        };
        if !ok {
            println!("{USAGE}");
            return;
        }
    }
    if test {
        options.test = Some(Test { date: test_date, dt: test_dt });
        options.wallpaper &= wallpaper_given;
        options.ui &= ui_given;
        options.save = false;
        if !options.wallpaper {
            options.size.get_or_insert((1280, 720));
        }
    }
    options.shots.sort_by(|a, b| a.0.total_cmp(&b.0));
    options.dump_wave.sort_by(|a, b| a.0.total_cmp(&b.0));
    options.dump_particles.sort_by(|a, b| a.0.total_cmp(&b.0));
    options.sets_at.sort_by(|a, b| a.0.total_cmp(&b.0));
    // One Nagare per config: a second one asks the first to show its settings, and goes (single.rs). A test reads no
    // config, and runs beside anything.
    let _single = match (options.test.is_none(), config::file()) {
        (true, Some(file)) => match single::claim(&file) {
            single::Claim::First(guard) => Some(guard),
            single::Claim::Other => {
                eprintln!("Nagare already runs with {}: it shows its settings instead", file.display());
                return;
            }
        },
        _ => None,
    };
    let event_loop = EventLoop::new().expect("event loop");
    let mut app = App::new(options);
    event_loop.run_app(&mut app).expect("event loop");
}

#[cfg(test)]
mod tests {
    use super::bounce_curve;

    /// The poke's bounce starts and ends at rest, peaks at 1 early on, and swings back past rest by about the rebound (the close trims a little off it).
    #[test]
    fn bounce_kicks_and_settles() {
        for rebound in [0.05, 0.15, 0.3] {
            let samples: Vec<f64> = (0..=1000).map(|i| bounce_curve(i as f64 / 1000.0, rebound)).collect();
            let (peak_at, peak) = samples.iter().enumerate().fold((0, f64::MIN), |b, (i, v)| if *v > b.1 { (i, *v) } else { b });
            let low = samples.iter().cloned().fold(f64::MAX, f64::min);
            assert!(samples[0].abs() < 1e-12 && samples[1000].abs() < 1e-9);
            assert!((peak - 1.0).abs() < 0.01 && peak_at < 250, "peak {peak} at {peak_at}");
            assert!((-low - rebound).abs() < 0.04, "swing back {} for {rebound}", -low);
        }
    }
}
