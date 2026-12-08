//! The settings panel, an egui counterpart of `settings-panels.js`: one window over both settings objects, in tabs -
//! Scene, Input, Backdrop, Wave, Post, Particles - a slider for each numeric setting its layout lists, with a tooltip
//! from its meta's help, per-row Reset, a padlock for the settings the scene's sets write, and the marks the page
//! uses: amber for a value changed here, lilac for the theme, teal for a sequence, pink for the music. A third source,
//! the native app's own settings (auto exposure, the glare's mode), sits on the Post tab, and holds the app's own tabs,
//! Panel (the settings' blurred background and size) and Resources (what the app does for other programs, and where
//! its threads run). Above the tabs, the app's own
//! controls (`Header`): the graphics API, the clock and its override, the perf overlay, AE, the arguments the app was
//! launched with and where its config is kept. Drawn by `main.rs`, which hands it the live settings and calls
//! `refresh` whenever `scene.rs` reports a write. `to_json` and `apply_json` are what `config.rs` saves and loads:
//! the values changed here, the locks, the scene's state and the tab, so that the theme keeps writing the rest.

use std::collections::{BTreeMap, HashMap, HashSet};

use chrono::{Datelike, NaiveDate, NaiveDateTime, Timelike};
use egui::{Color32, RichText};
use serde_json::{json, Value};

use crate::particles::{iridescent_preview, IRIDESCENT_SIZE};
use crate::scene::Writer;
use crate::settings::{
    meta_of, Meta, NativeSettings, ParticleSettings, Params, Scene, Section, WaveSettings, APP_TABS, GROUPED, NATIVE_LAYOUT,
    NATIVE_META, PARTICLE_LAYOUT, PARTICLE_META, SEQUENCE_OPTIONS, THEME_OPTIONS, WAVE_LAYOUT, WAVE_META,
};

const TABS: [&str; 10] = ["Scene", "Input", "Backdrop", "Wave", "Post", "Particles", "Panel", "Resources", "Maru-time", "4th Wall"];
// The label column's width, in points: the longest names (aeHighlightTarget) fit.
const LABEL_WIDTH: f32 = 168.0;
// The scroll hint: how many scrolls down put it away, and how far apart in time two must be to count as two.
const SCROLL_GESTURES: u32 = 1;
const SCROLL_GAP: f64 = 0.6;
// The lowest frame cap the panel and --fps take.
pub const MIN_FPS: f64 = 6.0;
const AMBER: Color32 = Color32::from_rgb(0xff, 0xb3, 0x47);
const LILAC: Color32 = Color32::from_rgb(0xc8, 0xa2, 0xff);
const TEAL: Color32 = Color32::from_rgb(0x4f, 0xd1, 0xc5);
const PINK: Color32 = Color32::from_rgb(0xff, 0x8f, 0xc8);
// What the native app's own sections are titled with, apart from Sony's.
const ENHANCEMENT: &str = "[Enhancement] ";

/// A row's state: what Reset returns to, the value last seen (anything else moving it is a write from outside), and
/// who changed it last.
struct Row {
    default: f64,
    reset: f64,
    seen: f64,
    by_hand: bool,
    writer: Option<Writer>,
}

/// Whether a value is the one Reset returns to, but for a slider's rounding: what decides a row's mark.
fn same(value: f64, reset: f64) -> bool {
    (value - reset).abs() <= 1e-6 * reset.abs().max(1.0)
}

/// One settings object's rows and locks.
struct Source {
    rows: HashMap<&'static str, Row>,
    locked: HashSet<&'static str>,
    lockable: HashSet<&'static str>,
}

impl Source {
    fn new<P: Params>(settings: &P, lockable: &[&'static str]) -> Self {
        let rows = P::keys()
            .iter()
            .map(|&k| {
                let v = settings.get(k).unwrap();
                (k, Row { default: v, reset: v, seen: v, by_hand: false, writer: None })
            })
            .collect();
        Source { rows, locked: HashSet::new(), lockable: lockable.iter().copied().collect() }
    }

    /// The controls of the settings something else wrote catch up, and the values they land on become what Reset
    /// returns to, marked by the writer where they differ from the defaults; a setting changed here and not written
    /// since keeps its mark and its Reset value.
    fn refresh<P: Params>(&mut self, settings: &P, writer: Writer) {
        for (k, row) in self.rows.iter_mut() {
            let v = settings.get(k).unwrap();
            if v == row.seen {
                continue;
            }
            row.seen = v;
            row.reset = v;
            row.by_hand = false;
            row.writer = (v != row.default).then_some(writer);
        }
    }

    /// Sets a value from outside the sliders - a button elsewhere, the config, the command line - as if by hand.
    fn set<P: Params>(&mut self, key: &str, value: f64, settings: &mut P) {
        if let (Some(row), Some(slot)) = (self.rows.get_mut(key), settings.get_mut(key)) {
            *slot = value;
            row.seen = value;
            row.by_hand = !same(value, row.reset);
        }
    }

    /// The values changed here and the locks, for the config.
    fn to_json<P: Params>(&self, settings: &P) -> Value {
        let changed: BTreeMap<&str, f64> =
            self.rows.iter().filter(|(_, r)| r.by_hand).map(|(k, _)| (*k, settings.get(k).unwrap())).collect();
        let mut locked: Vec<&str> = self.locked.iter().copied().collect();
        locked.sort_unstable();
        json!({ "changed": changed, "locked": locked })
    }

    /// Puts back what `to_json` saved, skipping keys this build does not have.
    fn apply_json<P: Params>(&mut self, v: &Value, settings: &mut P) {
        if let Some(changed) = v["changed"].as_object() {
            for (key, value) in changed {
                let key = crate::settings::current_name(key);
                if let Some(value) = value.as_f64().filter(|x| x.is_finite()) {
                    // A value saved equal to the default (or the theme's) is no change: it is not marked, and the
                    // next save leaves it out.
                    self.set(key, value, settings);
                }
            }
        }
        if let Some(locked) = v["locked"].as_array() {
            for key in locked.iter().filter_map(|k| k.as_str()) {
                if let Some(&key) = self.lockable.get(key) {
                    self.locked.insert(key);
                }
            }
        }
    }

    fn changed(&self, keys: &[&str]) -> usize {
        keys.iter().filter(|k| self.rows.get(*k).is_some_and(|r| r.by_hand)).count()
    }
}

/// What the panel asks of the app beyond the settings it edits.
#[derive(Default)]
pub struct Actions {
    pub hide_ui: bool,
    pub wallpaper: bool,
    pub reveal_config: bool,
    /// Start with Windows, switched on or off.
    pub autostart: Option<bool>,
    /// Maru-chan set sail at once: the maru-time tab's Sail now.
    pub maru_now: bool,
    /// The disco ball lowered at once: the maru-time tab's Drop now.
    pub disco_now: bool,
    /// A fleet of lanterns set adrift at once: the maru-time tab's Float now.
    pub lanterns_now: bool,
    /// The pretended monitor's window opened, or closed: the 4th Wall tab's button.
    pub pretend_monitor: bool,
    /// The epilepsy warning shown at once: Scene's Show it now.
    pub warning_now: bool,
    /// The boot sound played at once: Scene's Start, Play the boot sound.
    pub boot_sound_now: bool,
    /// Scene's Boot logo: the file picker opened, and the image removed.
    pub boot_image_choose: bool,
    pub boot_image_remove: bool,
    /// Scene's Firmware: the folder picker, Look again, Forget.
    pub firmware_choose: bool,
    pub firmware_find: bool,
    pub firmware_forget: bool,
    /// The Firmware block's Download from Sony, and its Update File.
    pub firmware_download: bool,
    pub firmware_update_file: bool,
    /// The Network settings changed, for requests to follow and network.json to keep.
    pub network_commit: bool,
    /// The benchmark run again (Resources' Graphics) - Some(true) the 5-second one, Some(false) the 10-second one - and
    /// the intro's card played now (Scene's First start).
    pub benchmark: Option<bool>,
    pub intro_now: bool,
    /// Software Update's Check now, and its Reinstall, which installs the stable version whatever this one is.
    pub check_update: bool,
    pub reinstall_update: bool,
    /// The downloaded update installed now: the status line's Install now.
    pub install_update: bool,
    /// Where the panel's window lies, in points, for the blur under it.
    pub window: Option<egui::Rect>,
}

impl Actions {
    /// Takes in what the settings window's panel asked for, but closing, which closes that window.
    pub fn merge(&mut self, other: Actions) {
        self.wallpaper |= other.wallpaper;
        self.reveal_config |= other.reveal_config;
        self.autostart = self.autostart.or(other.autostart);
        self.maru_now |= other.maru_now;
        self.warning_now |= other.warning_now;
        self.boot_sound_now |= other.boot_sound_now;
        self.firmware_choose |= other.firmware_choose;
        self.firmware_find |= other.firmware_find;
        self.firmware_forget |= other.firmware_forget;
        self.firmware_download |= other.firmware_download;
        self.firmware_update_file |= other.firmware_update_file;
        self.network_commit |= other.network_commit;
        self.disco_now |= other.disco_now;
        self.lanterns_now |= other.lanterns_now;
        self.pretend_monitor |= other.pretend_monitor;
        self.benchmark = self.benchmark.or(other.benchmark);
        self.intro_now |= other.intro_now;
        self.check_update |= other.check_update;
        self.reinstall_update |= other.reinstall_update;
        self.install_update |= other.install_update;
    }
}

/// The app's own state the panel shows and edits at its top, beside the scene's settings: the graphics API, the clock
/// the scene reads and its override, the perf overlay, auto exposure, the launch arguments and the config.
pub struct Header<'a> {
    pub fps: f64,
    pub wallpaper_available: bool,
    /// The API and its version, as the driver reports them, and the renderer.
    pub api: &'a str,
    pub renderer: &'a str,
    /// What the scene's clock reads this frame: the local time, or the override.
    pub clock: NaiveDateTime,
    /// The moment the backdrop was last handed, which Theme Settings' Colour and the boot sequences hold.
    pub shows: NaiveDateTime,
    pub time_override: &'a mut Option<NaiveDateTime>,
    pub perf_level: &'a mut u8,
    /// Nagare-maru in the perf overlay, at every level.
    pub maru: &'a mut bool,
    /// The frame cap (None: as the display refreshes), where it came from, and how frames are paced under it.
    pub fps_cap: &'a mut Option<f64>,
    /// Whether the cap follows the benchmark (Auto), what Auto chooses now, and what the benchmark measured.
    pub fps_auto: &'a mut bool,
    /// The display's refresh rate, which the cap's buttons divide.
    pub refresh_hz: Option<f64>,
    pub auto_cap: f64,
    pub benchmark: &'a str,
    pub fps_source: &'a str,
    pub pacing: &'a str,
    /// Auto exposure's last peak, and what it adds to the exposure now.
    pub ae_state: crate::auto_exposure::Reading,
    /// The display the scene is on, as Windows reports it (display.rs), and whether the renderer is Vulkan's, for the
    /// knobs only it has.
    pub display: String,
    pub vulkan: bool,
    /// Why HDR output, asked for, is not drawn on this HDR display: the renderer had no HDR surface for it.
    pub hdr_unmet: Option<&'static str>,
    /// Whether the software renderer draws, which has no metering overlay.
    pub software: bool,
    /// The metering overlay (metering.rs), on or off.
    pub metering: &'a mut bool,
    /// Whether the pretended monitor's window is open (extra.rs), and how many other monitors' windows are.
    pub pretend_open: bool,
    pub other_monitors: usize,
    /// Auto exposure's knobs as it runs them this frame (metering.rs's Look), and what it saw, while the metering
    /// overlay reads it back: the feedback under its knobs.
    pub ae_look: Option<crate::metering::Look>,
    pub ae_snapshot: Option<&'a crate::metering::Snapshot>,
    /// The command line's arguments, as typed.
    pub args: &'a str,
    /// Where the config is kept, the home directory written as %APPDATA% or ~, and how its last save went.
    pub config_path: &'a str,
    pub config_status: &'a str,
    /// What the system's media sessions say, for the Music section.
    pub media: &'a str,
    /// The user's own firmware, as found and read (firmware.rs).
    pub firmware: &'a crate::firmware::Firmware,
    /// Scene's Boot logo: the line shown of the user's image (empty for none read yet), and whether its picker is open.
    pub boot_image: &'a str,
    pub boot_image_picking: bool,
    /// What listening to the music hears, a line.
    pub audio: &'a str,
    /// Whether the scene is behind the desktop icons, and whether the panel fills a settings window of its own.
    pub is_wallpaper: bool,
    pub standalone: bool,
    /// Which egui context draws the panel: 0 the scene's window, then each settings window opened, counted.
    pub surface: u64,
    /// The process watches' lists, as typed (limitFps's, stopTransition's, stopTransitionUrgent's), and what the Resources tab says of the app's resources, a
    /// line each: what it is doing for other programs, the GPU's memory, then the CPU.
    pub processes: &'a mut [String; 3],
    /// Each list's programs running now.
    pub process_running: &'a [Vec<String>; 3],
    pub resources: &'a [String],
    /// Why the renderer is not the one asked for, if it is not.
    pub api_note: &'a str,
    /// Whether this copy is installed and starts with Windows.
    pub autostart: &'a crate::autostart::State,
    /// What Season Pass is doing, a line; empty while it is off.
    pub season: &'a str,
    /// The month Season Pass shows now (January 1), while its colours show.
    pub season_month: Option<u32>,
    /// The screen recorder's program that puts the panel in streamer mode, if one runs.
    pub recorder: &'a str,
    /// Software Update: whether it checks by itself, what it is doing, and whether that names the releases' page,
    /// for a copy that cannot install an update itself.
    pub update_auto: &'a mut bool,
    /// updateChannel: 0 the stable tag, 1 the newest release.
    pub update_channel: u8,
    /// The Network settings, as the panel edits them (net.rs).
    pub network: &'a mut crate::net::Network,
    pub update_status: &'a str,
    pub update_link: bool,
    /// The version downloaded and checked, waiting for Install now, if one is.
    pub update_ready: Option<String>,
    /// The highlights of the version found, from its signed manifest: shown under the status while it waits.
    pub update_notes: Vec<String>,
}

/// What the header's own buttons ask for.
#[derive(Default)]
struct HeaderActions {
    ae: bool,
    /// The AE row's target knob moved, and its Go to AE settings pressed.
    ae_target: Option<f64>,
    go_ae: bool,
    /// The perf overlay's controls clicked (its level, or maru-time), and the metering overlay's.
    lock_perf: bool,
    lock_metering: bool,
    reveal_gpu: bool,
    reveal_config: bool,
    autostart: Option<bool>,
    /// Software Update's channel, picked.
    update_channel: Option<u8>,
}

pub struct Panel {
    tab: usize,
    particles: Source,
    wave: Source,
    native: Source,
    palette_default: Vec<u32>,
    // The palette's preview, and the egui context it was made in (the scene's window, or a settings window by its count).
    preview: Option<(Vec<u32>, egui::TextureHandle, u64)>,
    surface: u64,
    /// The title and its gags.
    pub title: Title,
    /// The app's settings the software renderer leaves out this frame (softwareLite), which the panel marks.
    pub held: Vec<&'static str>,
    /// Season Pass's month swatches, and the egui context they were made in.
    month_swatches: Option<(Vec<egui::TextureHandle>, u64)>,
    /// Streamer mode: a screen recorder's program runs (`main.rs` sets it), so the GPU's model hides behind a button,
    /// until the button reveals it - for as long as the recorder keeps running.
    pub streamer: bool,
    gpu_revealed: bool,
    /// The hint at the panel's foot that more knobs lie below, until the panel has been scrolled down SCROLL_GESTURES
    /// times (`main.rs` keeps its dismissal in the config, `scrollHintDismissed`); the scroll offset last seen, the
    /// scrolls down counted, and when the last one moved it.
    pub scroll_hint: bool,
    /// How wide Software Update's controls were last laid out, in points: they share the top row while it has room.
    scroll_last: f32,
    /// Scrolling since the cursor's last tick, in points, and the offset it was measured from (ui_sound.rs).
    tick_scroll: f32,
    tick_from: Option<f32>,
    tick_moved: Option<std::time::Instant>,
    /// Whether the settings scrolled at the last frame: a scroll moving at every frame never starts again.
    tick_was_moving: bool,
    scroll_gestures: u32,
    scroll_at: f64,
    /// The link clicked, whose prompt asks whether to open it in the browser, copy it, or neither (`link`).
    link_asked: Option<String>,
    /// The tab shown last frame, None while the panel was not on screen; the overlays a tab switched on
    /// (tab_overlays); and the control to glow, 1 the metering overlay's, 2 the perf overlay's, since when.
    seen: Option<usize>,
    auto: Option<AutoOverlays>,
    /// The tab whose overlay opens overlayTabDelayMs after it was shown, and since when.
    pending: Option<(std::time::Instant, usize)>,
    /// The perf overlay and the metering overlay locked as chosen: clicked on while the Post or Resources tab showed,
    /// so that neither tab touches them, until each is turned off.
    locked: (bool, bool),
    highlight: Option<(std::time::Instant, u8)>,
    /// A section to scroll to as its tab is laid out, once: Go to AE settings.
    scroll_to: Option<&'static str>,
}

/// The overlays a tab switched on as it was shown, and what to put back as it is left: the values before, and the
/// ones set, so that a change by hand in between is kept instead.
struct AutoOverlays {
    before: (u8, bool, bool),
    set: (u8, bool, bool),
    /// Which it switched on: 1 the metering overlay (Post), 2 the perf overlay with maru-time (Resources).
    which: u8,
}

/// How long the glow around a control a tab switched on lasts.
const GLOW_SEC: f32 = 3.0;

/// The AE row's target knob: the target of the meter in use, with its meta's range and help.
struct AeKnob {
    key: &'static str,
    value: f64,
    min: f64,
    max: f64,
    step: f64,
    help: &'static str,
}

fn ae_knob(native: &NativeSettings) -> Option<AeKnob> {
    let key = if native.ae_meter.round() == 1.0 {
        "aeMeanTarget"
    } else if native.ae_metering == 0.0 {
        "aeHighlightTarget"
    } else {
        "aeLuminanceTarget"
    };
    let m = meta_of(NATIVE_META, key)?;
    Some(AeKnob { key, value: native.get(key)?, min: m.min, max: m.max, step: m.step, help: m.help })
}

/// Auto exposure as it runs this frame, for the feedback under its knobs: what it read, its knobs as the overlay
/// reads them (metering.rs), and what it saw, while the metering overlay has it.
struct Live<'a> {
    reading: crate::auto_exposure::Reading,
    look: &'a crate::metering::Look,
    snapshot: Option<&'a crate::metering::Snapshot>,
    /// The frame rate as the grain's shutter reads it, and its stops at it (postprocess.rs).
    fps: f32,
    stops: f32,
}

impl Panel {
    pub fn new(
        particles: &ParticleSettings,
        wave: &WaveSettings,
        native: &NativeSettings,
        scene: &Scene,
        lockable: [&[&'static str]; 2],
    ) -> Self {
        Panel {
            // A new user's first look is the Backdrop tab; the config keeps the tab last chosen.
            tab: 2,
            particles: Source::new(particles, lockable[0]),
            wave: Source::new(wave, lockable[1]),
            native: Source::new(native, &[]),
            palette_default: scene.iridescent_palette.clone(),
            preview: None,
            surface: 0,
            title: Title::new(false),
            held: Vec::new(),
            month_swatches: None,
            link_asked: None,
            seen: None,
            pending: None,
            auto: None,
            locked: (false, false),
            highlight: None,
            scroll_to: None,
            streamer: false,
            gpu_revealed: false,
            scroll_hint: true,
            scroll_last: 0.0,
            tick_scroll: 0.0,
            tick_from: None,
            tick_moved: None,
            tick_was_moving: false,
            scroll_gestures: 0,
            scroll_at: f64::NEG_INFINITY,
        }
    }

    /// The overlays a tab switches on as it is shown - Post the metering overlay, Resources the perf overlay at 3 with
    /// Nagare-maru - and puts back as it is left; `showing` false while the panel is not on screen at all, which is
    /// leaving too. A value changed by hand in between is kept, and nothing put back. The tab left's overlay closes at
    /// once, and the new one's opens `delay` later, with its sound; until then, the time left, for a repaint.
    fn tab_overlays(&mut self, showing: bool, delay: std::time::Duration, perf_level: &mut u8, maru: &mut bool, metering: &mut bool) -> Option<std::time::Duration> {
        let tab = showing.then_some(self.tab);
        if tab != self.seen {
            self.seen = tab;
            if let Some(a) = self.auto.take() {
                // Puts back what the tab switched on, where it still stands as set and was not locked meanwhile.
                match a.which {
                    1 if !self.locked.1 && *metering == a.set.2 => *metering = a.before.2,
                    2 if !self.locked.0 && (*perf_level, *maru) == (a.set.0, a.set.1) => (*perf_level, *maru) = (a.before.0, a.before.1),
                    _ => {}
                }
            }
            self.pending = tab.filter(|&t| matches!(TABS[t], "Post" | "Resources")).map(|t| (std::time::Instant::now(), t));
        }
        let (since, tab) = self.pending?;
        let left = delay.saturating_sub(since.elapsed());
        if !left.is_zero() {
            return Some(left);
        }
        self.pending = None;
        let before = (*perf_level, *maru, *metering);
        let (set, which) = match TABS[tab] {
            "Post" if !self.locked.1 => ((before.0, before.1, true), 1),
            "Resources" if !self.locked.0 => ((3, true, before.2), 2),
            _ => return None,
        };
        if set == before {
            return None;
        }
        (*perf_level, *maru, *metering) = set;
        self.auto = Some(AutoOverlays { before, set, which });
        self.highlight = Some((std::time::Instant::now(), which));
        crate::ui_sound::play(crate::ui_sound::Ui::Overlay);
        None
    }

    /// The overlays' locks (tab_overlays): a click on the perf overlay's controls or the metering overlay's while the
    /// Post or Resources tab shows locks that overlay as chosen; turning it off unlocks it.
    fn lock_overlays(&mut self, pressed: &HeaderActions, perf_level: u8, metering: bool) {
        if matches!(TABS[self.tab], "Post" | "Resources") {
            self.locked.0 |= pressed.lock_perf;
            self.locked.1 |= pressed.lock_metering;
        }
        if perf_level == 0 {
            self.locked.0 = false;
        }
        if !metering {
            self.locked.1 = false;
        }
    }

    /// While the panel is not on screen anywhere: a tab left (tab_overlays), its overlays put back.
    pub fn not_showing(&mut self, perf_level: &mut u8, maru: &mut bool, metering: &mut bool) {
        self.tab_overlays(false, std::time::Duration::ZERO, perf_level, maru, metering);
    }

    /// The cursor's tick as a scroll begins - the panel moving after uiSoundScrollIdleMs still - then for every
    /// uiSoundScrollPt points it goes on, by the wheel, the bar or a jump.
    fn scroll_tick<R>(&mut self, out: &egui::scroll_area::ScrollAreaOutput<R>) {
        let offset = out.state.clamped_offset().y;
        let from = self.tick_from.replace(offset).unwrap_or(offset);
        let Some((step, idle)) = crate::ui_sound::scroll_step() else { return };
        let moved = (offset - from).abs();
        // A scroll starts after a still frame at least, and uiSoundScrollIdleMs: at a low frame rate a frame alone can
        // outlast the idle time, and a scroll still moving at every frame goes on, however far apart the frames.
        let still = !std::mem::replace(&mut self.tick_was_moving, moved > 0.0);
        if moved <= 0.0 {
            return;
        }
        let now = std::time::Instant::now();
        if self.tick_moved.replace(now).is_none_or(|t| still && now - t >= idle) {
            self.tick_scroll = 0.0;
            crate::ui_sound::play(crate::ui_sound::Ui::Scroll);
            return;
        }
        self.tick_scroll += moved;
        if self.tick_scroll >= step {
            self.tick_scroll %= step;
            crate::ui_sound::play(crate::ui_sound::Ui::Scroll);
        }
    }

    /// The hint at the panel's foot, "Scroll down to see more knobs!", for new users: a plain dark pill, bobbing to catch
    /// the eye, its arrow bouncing, while there are knobs below. Scrolling down - by the wheel or the bar - SCROLL_GESTURES
    /// times (once: that shows the user knows), each a scroll apart from the last by SCROLL_GAP, puts it away for good.
    fn scroll_hint<R>(&mut self, ui: &egui::Ui, out: &egui::scroll_area::ScrollAreaOutput<R>) {
        if !self.scroll_hint {
            return;
        }
        let t = ui.input(|i| i.time);
        let offset = out.state.clamped_offset().y;
        if offset > self.scroll_last + 1.0 {
            if t - self.scroll_at > SCROLL_GAP {
                self.scroll_gestures += 1;
            }
            self.scroll_at = t;
        }
        self.scroll_last = offset;
        if self.scroll_gestures >= SCROLL_GESTURES {
            self.scroll_hint = false;
            return;
        }
        let view = out.inner_rect;
        if out.content_size.y - view.height() - offset < 40.0 {
            return;
        }
        let bob = ((t * 3.2).sin() * 3.0) as f32;
        let painter = ui.painter();
        let galley = painter.layout_no_wrap("Scroll down to see more knobs!".into(), egui::FontId::proportional(13.0), Color32::WHITE);
        // Room for the arrow after the words, a chevron drawn (the panel's fonts have no arrows).
        let size = galley.size() + egui::vec2(32.0 + 16.0, 12.0);
        let rect = egui::Rect::from_center_size(egui::pos2(view.center().x, view.bottom() - 26.0 + bob), size);
        let alpha = |a: f32| (a * 255.0) as u8;
        // A plain dark pill, a faint edge about it.
        painter.rect(rect, rect.height() / 2.0, Color32::from_black_alpha(190), egui::Stroke::new(1.0, Color32::from_white_alpha(40)), egui::StrokeKind::Inside);
        let text = egui::pos2(rect.center().x - (galley.size().x + 16.0) / 2.0, rect.center().y - galley.size().y / 2.0);
        let arrow = egui::pos2(text.x + galley.size().x + 10.0, rect.center().y + ((t * 6.4).sin() * 1.5) as f32);
        painter.galley(text, galley, Color32::from_white_alpha(alpha(1.0)));
        let stroke = egui::Stroke::new(1.8, Color32::from_white_alpha(alpha(1.0)));
        painter.line_segment([arrow + egui::vec2(-4.5, -2.5), arrow + egui::vec2(0.0, 2.5)], stroke);
        painter.line_segment([arrow + egui::vec2(0.0, 2.5), arrow + egui::vec2(4.5, -2.5)], stroke);
        ui.ctx().request_repaint();
    }

    /// Whether `key`, an app setting, is held off this frame (softwareLite).
    fn is_held(&self, key: &str) -> bool {
        self.held.contains(&key)
    }

    /// The settings locked on each layer, which `scene.rs` leaves alone.
    pub fn locked(&self) -> [&HashSet<&'static str>; 2] {
        [&self.particles.locked, &self.wave.locked]
    }

    /// Sets one of the native settings as if from the panel (the command line's --ae).
    pub fn set_native(&mut self, key: &str, value: f64, native: &mut NativeSettings) {
        self.native.set(key, value, native);
    }

    /// Shows a tab, by its name (the command line's --tab); false if there is none.
    pub fn set_tab(&mut self, name: &str) -> bool {
        match TABS.iter().position(|t| t.eq_ignore_ascii_case(name)) {
            Some(i) => {
                self.tab = i;
                true
            }
            None => false,
        }
    }

    /// Sets any numeric setting by its name, the native app's first, as if from the panel (the command line's --set),
    /// and locks it if the theme writes it, so that it holds. Returns false if no settings object has it.
    pub fn set_any(
        &mut self,
        key: &str,
        value: f64,
        particles: &mut ParticleSettings,
        wave: &mut WaveSettings,
        native: &mut NativeSettings,
    ) -> bool {
        let key = crate::settings::current_name(key);
        if native.get(key).is_some() {
            self.native.set(key, value, native);
        } else if wave.get(key).is_some() {
            self.wave.set(key, value, wave);
            // One the theme writes is locked too, as its padlock would: the theme writes every frame it moves, and
            // would have the value back before it was drawn.
            if let Some(k) = self.wave.lockable.get(key).copied() {
                self.wave.locked.insert(k);
            }
        } else if particles.get(key).is_some() {
            self.particles.set(key, value, particles);
            if let Some(k) = self.particles.lockable.get(key).copied() {
                self.particles.locked.insert(k);
            }
        } else {
            return false;
        }
        true
    }

    /// What the config keeps: the tab, the scene's state, and for each settings object the values changed here and the
    /// locks.
    pub fn to_json(&self, scene: &Scene, particles: &ParticleSettings, wave: &WaveSettings, native: &NativeSettings) -> Value {
        let palette = (scene.iridescent_palette != self.palette_default)
            .then(|| scene.iridescent_palette.iter().map(|c| format!("#{c:06x}")).collect::<Vec<_>>());
        json!({
            "version": 1,
            "tab": TABS[self.tab],
            "scene": {
                "theme": scene.theme,
                "musicPlaying": scene.music_playing,
                "themeBrightness": scene.theme_brightness,
                "themeColor": scene.theme_color,
                "videoOutput": scene.video_output,
                "backgroundHidden": scene.background_hidden,
                "verticalTurn": scene.vertical_turn,
                "iridescentPalette": palette,
            },
            "wave": self.wave.to_json(wave),
            "particles": self.particles.to_json(particles),
            "native": self.native.to_json(native),
        })
    }

    /// Puts back what `to_json` saved. Called after the scene's first write, so that the theme's values are what Reset
    /// returns to. Values out of their options are skipped.
    pub fn apply_json(
        &mut self,
        v: &Value,
        scene: &mut Scene,
        particles: &mut ParticleSettings,
        wave: &mut WaveSettings,
        native: &mut NativeSettings,
    ) {
        if let Some(i) = v["tab"].as_str().and_then(|t| TABS.iter().position(|x| *x == t)) {
            self.tab = i;
        }
        let sc = &v["scene"];
        if let Some((theme, _)) = sc["theme"].as_str().and_then(|t| THEME_OPTIONS.iter().find(|(k, _)| *k == t)) {
            scene.theme = theme;
        }
        let int = |key: &str, ok: &dyn Fn(i64) -> bool| sc[key].as_i64().filter(|x| ok(*x)).map(|x| x as i32);
        if let Some(x) = sc["musicPlaying"].as_bool() {
            scene.music_playing = x;
        }
        if let Some(x) = int("themeBrightness", &|x| (0..=5).contains(&x)) {
            scene.theme_brightness = x;
        }
        if let Some(x) = int("themeColor", &|x| (0..=12).contains(&x)) {
            scene.theme_color = x;
        }
        if let Some(x) = int("videoOutput", &|x| [480, 720, 1080].contains(&x)) {
            scene.video_output = x;
        }
        if let Some(x) = sc["backgroundHidden"].as_bool() {
            scene.background_hidden = x;
        }
        if let Some(x) = sc["verticalTurn"].as_bool() {
            scene.vertical_turn = x;
        }
        if let Some(list) = sc["iridescentPalette"].as_array() {
            let colours: Vec<u32> = list
                .iter()
                .filter_map(|c| c.as_str()?.strip_prefix('#').and_then(|h| u32::from_str_radix(h, 16).ok()))
                .filter(|c| *c <= 0xffffff)
                .collect();
            if colours.len() == list.len() && (3..=32).contains(&colours.len()) {
                scene.iridescent_palette = colours;
            }
        }
        self.wave.apply_json(&v["wave"], wave);
        self.particles.apply_json(&v["particles"], particles);
        self.native.apply_json(&v["native"], native);
    }

    pub fn refresh(&mut self, particles: &ParticleSettings, wave: &WaveSettings, writers: [Option<Writer>; 2]) {
        if let Some(w) = writers[0] {
            self.particles.refresh(particles, w);
        }
        if let Some(w) = writers[1] {
            self.wave.refresh(wave, w);
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub fn ui(
        &mut self,
        ctx: &egui::Context,
        scene: &mut Scene,
        particles: &mut ParticleSettings,
        wave: &mut WaveSettings,
        native: &mut NativeSettings,
        header: &mut Header,
        root: Option<&mut egui::Ui>,
    ) -> Actions {
        let (fps, wallpaper_available) = (header.fps, header.wallpaper_available);
        let (standalone, is_wallpaper) = (header.standalone, header.is_wallpaper);
        self.surface = header.surface;
        let (ae_look, ae_snapshot, ae_state) = (header.ae_look.clone(), header.ae_snapshot, header.ae_state);
        let shutter_fps = crate::postprocess::frame_rate();
        let live = ae_look.as_ref().map(|look| Live { reading: ae_state, look, snapshot: ae_snapshot, fps: shutter_fps, stops: crate::postprocess::shutter_stops(native, shutter_fps) });
        let blur = native.blur_enabled != 0.0 && !self.is_held("blurEnabled");
        style(ctx, native.ui_scale);
        let held = self.held.clone();
        let mut actions = Actions::default();
        // The panel's body: in an egui window over the scene's own window, or filling the settings window of its own
        // that opens over the desktop while the scene is the wallpaper.
        // One scroll bar for the whole panel, its top too: the header's widgets stay on the page with the tabs' settings.
        let body = |ui: &mut egui::Ui| {
            // NAGARE_PANEL_SCROLL=points holds the panel scrolled that far down, to see a part of it in a shot.
            let mut scroll = egui::ScrollArea::vertical().auto_shrink([false, false]);
            if let Some(y) = std::env::var("NAGARE_PANEL_SCROLL").ok().and_then(|v| v.parse::<f32>().ok()) {
                scroll = scroll.vertical_scroll_offset(y);
            }
            let out = scroll.show(ui, |ui| {
                brand(ui, &mut self.title, &mut self.link_asked);
                ui.add_space(6.0);
                ui.horizontal(|ui| {
                    let (label, hint) = if is_wallpaper {
                        ("Back to a Window", "Takes the scene from behind the desktop icons, back into a window.\nCtrl+Alt+Shift+W does it too.")
                    } else {
                        ("Set as Wallpaper", "Puts the scene behind the desktop icons, on this window's monitor.\nCtrl+Alt+Shift+W brings it back as a window.")
                    };
                    if wallpaper_available && ui.button(label).on_hover_text(hint).clicked() {
                        actions.wallpaper = true;
                    }
                    let hide = if standalone {
                        egui::Button::new("Close")
                    } else {
                        egui::Button::new("Hide").shortcut_text(RichText::new("H").weak())
                    };
                    let hint = if standalone {
                        "Closes the settings. Right-click the desktop and pick the gear to open them again"
                    } else {
                        "Hides the settings. H, or right-clicking the scene and picking the gear, brings them back"
                    };
                    if ui.add(hide).on_hover_text(hint).clicked() {
                        actions.hide_ui = true;
                    }
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        ui.label(RichText::new(format!("{fps:.0} fps")).weak()).on_hover_text("Frames drawn in the last second");
                        if let Some(version) = &header.update_ready {
                            ui.add_space(8.0);
                            link(ui, "What's New", &crate::update::release_page(version), &mut self.link_asked);
                            if ui
                                .button(RichText::new(format!("Install Nagare {version}")).strong())
                                .on_hover_text("Nagare closes for a few seconds, then starts again, settings and all")
                                .clicked()
                            {
                                actions.install_update = true;
                            }
                        }
                    });
                });
                ui.separator();
                let exposure = wave.exposure;
                if !self.streamer {
                    self.gpu_revealed = false;
                }
                let hide_gpu = self.streamer && !self.gpu_revealed;
                // The overlays the tab shown switches on (tab_overlays), before the header draws them.
                let delay = std::time::Duration::from_secs_f64(native.overlay_tab_delay_ms.max(0.0) / 1000.0);
                if let Some(left) = self.tab_overlays(true, delay, &mut *header.perf_level, &mut *header.maru, &mut *header.metering) {
                    ui.ctx().request_repaint_after(left);
                }
                let knob = ae_knob(native);
                let pressed = header_controls(ui, header, native.ae_enabled != 0.0, hide_gpu, knob.as_ref(), self.highlight, self.locked, live.as_ref(), &mut actions, &mut self.link_asked);
                if let Some(p) = pressed.update_channel {
                    self.native.set("updateChannel", p as f64, native);
                }
                self.lock_overlays(&pressed, *header.perf_level, *header.metering);
                self.gpu_revealed |= pressed.reveal_gpu;
                if let (Some(v), Some(k)) = (pressed.ae_target, &knob) {
                    self.native.set(k.key, v, native);
                }
                if pressed.go_ae {
                    self.tab = TABS.iter().position(|t| *t == "Post").unwrap_or(self.tab);
                    self.scroll_to = Some("Auto exposure (AE)");
                }
                if pressed.ae {
                    let on = if native.ae_enabled != 0.0 { 0.0 } else { 1.0 };
                    self.native.set("aeEnabled", on, native);
                }
                actions.reveal_config = pressed.reveal_config;
                actions.autostart = pressed.autostart;
                if !held.is_empty() {
                    let undrawn = held.iter().filter(|k| crate::SOFTWARE_UNDRAWN.iter().any(|(u, _)| u == *k)).count();
                    let lite = held.len() - undrawn;
                    let text = if lite > 0 {
                        format!("The software renderer: {undrawn} settings it does not draw and {lite} heavier ones (Resources' softwareLite) are held off, struck through, their values kept")
                    } else {
                        format!("The software renderer: {undrawn} settings it does not draw are held off, struck through, their values kept")
                    };
                    ui.add(egui::Label::new(RichText::new(text).color(AMBER).small()).wrap());
                }
                ui.separator();
                self.departures(ui, native, particles, wave, matches!(header.firmware.status, crate::firmware::Status::Found(..)));
                // The tabs: in Rodin with the firmware's fonts, else Segoe UI Semibold where Windows has it, each in
                // a faint square frame, the chosen one lit.
                let rodin = nagare_scene::firmware::font_family(ui.ctx(), nagare_scene::firmware::Weight::Regular);
                let tab_font = rodin.or_else(|| crate::warning::system_font(ui.ctx(), Some(TAB_FONT)));
                ui.horizontal_wrapped(|ui| {
                    for (i, name) in TABS.iter().enumerate() {
                        let changed = self.tab_changes(name);
                        // Maru-chan's tab holds more than maru-chan: the disco ball, and the like.
                        let shown = if *name == "Maru-time" { "Maru-time, etc." } else { name };
                        let label = if changed > 0 { format!("{shown} ({changed})") } else { shown.to_string() };
                        let mut text = if changed > 0 { RichText::new(label).color(AMBER) } else { RichText::new(label).strong() };
                        if let Some(family) = &tab_font {
                            text = text.family(family.clone());
                        }
                        // Maru-chan's tab wears its boat, in egui's own font, which has it; its name stays plain, for
                        // --tab and the config.
                        let mut job = egui::text::LayoutJob::default();
                        let style = ui.style().clone();
                        if *name == "Maru-time" {
                            RichText::new("⛵ ").strong().append_to(&mut job, &style, egui::FontSelection::Default, egui::Align::Center);
                        }
                        text.append_to(&mut job, &style, egui::FontSelection::Default, egui::Align::Center);
                        if ui.add(egui::Button::new(job).selected(self.tab == i).frame(true)).clicked() {
                            if self.tab != i {
                                crate::ui_sound::play(crate::ui_sound::Ui::Tab);
                            }
                            self.tab = i;
                        }
                    }
                });
                ui.separator();
                {
                    let tab = TABS[self.tab];
                    let app_tab = APP_TABS.contains(&tab);
                    // The native app's enhancements first, apart from the console's settings below them - but on the
                    // Scene tab, whose console state comes first, after them; each setting shows only while the ones its
                    // meta's `when` names allow it. The app's own tabs hold nothing else, and need neither heading.
                    let enhancements: Vec<&Section> = NATIVE_LAYOUT.iter().filter(|s| s.tab == tab && s.section != crate::settings::FROM_FIRMWARE).collect();
                    let console_first = tab == "Scene" && !enhancements.is_empty();
                    if tab == "Scene" {
                        firmware_status(ui, header.firmware, &mut actions);
                        if let (Some(section), crate::firmware::Status::Found(..)) = (NATIVE_LAYOUT.iter().find(|s| s.section == crate::settings::FROM_FIRMWARE), &header.firmware.status) {
                            sliders(ui, section, "", NATIVE_META, &mut self.native, native, &held, live.as_ref(), &mut self.scroll_to);
                        }
                        ui.add_space(10.0);
                        ui.separator();
                    }
                    if console_first {
                        console_heading(ui);
                        self.console_knobs(ui, ctx, tab, scene, particles, wave);
                        ui.add_space(10.0);
                        ui.separator();
                    }
                    if !enhancements.is_empty() {
                        if !app_tab {
                            ui.add_space(4.0);
                            ui.label(RichText::new("Enhancements").size(20.0).strong()).on_hover_text(
                                "Nagare's own additions, none of them the console's. Most are off by default - the glare, the tone curve and the grain are on; with all of them off the scene is drawn as the console draws it",
                            );
                        }
                        for section in enhancements {
                            let prefix = if app_tab { "" } else { ENHANCEMENT };
                            sliders(ui, section, prefix, NATIVE_META, &mut self.native, native, &held, live.as_ref(), &mut self.scroll_to);
                            if section.keys[0] == "aeEnabled" {
                                ae_readout(ui, native.ae_enabled != 0.0, header.ae_state, exposure);
                            }
                            if section.keys[0] == "hdrOutput" {
                                ui.label(RichText::new(&header.display).weak().monospace());
                                if !header.vulkan {
                                    ui.label(RichText::new("Vulkan and Direct3D 12 only: the OpenGL renderer draws into the window's 8 bits").weak().small());
                                }
                                if let Some(why) = header.hdr_unmet {
                                    ui.label(RichText::new(why).color(AMBER).small());
                                }
                            }
                            if section.keys[0] == "fourthWallDisplayWidth" && !header.vulkan {
                                ui.label(RichText::new("Vulkan and Direct3D 12 only, but for the first preview: the OpenGL renderer draws straight into the window, so it cannot draw another display's size, nor bring an HDR peak down to this screen's white").weak().small());
                            }
                            if section.keys[0] == "noiseEnabled" && native.noise_enabled != 0.0 && native.noise_mode.round() == 1.0 {
                                ui.horizontal_wrapped(|ui| {
                                    ui.spacing_mut().item_spacing.x = 0.0;
                                    ui.label(RichText::new("Naive take of ").weak().small());
                                    let url = "https://www.nukepedia.com/tools/gizmos/draw/alexagrain/";
                                    link(ui, RichText::new(url).small(), url, &mut self.link_asked);
                                    ui.label(RichText::new(", Riley Gray's AlexaGrain gizmo for Nuke").weak().small());
                                });
                            }
                            if section.keys[0] == "autoMusic" {
                                ui.label(RichText::new(header.media).weak().small());
                            }
                            if section.keys[0] == "audioReactive" && !header.audio.is_empty() {
                                ui.add(egui::Label::new(RichText::new(header.audio).weak().small()).wrap());
                            }
                            if section.keys[0] == "monitors" {
                                ui.horizontal(|ui| {
                                    let label = if header.pretend_open { "Close the pretended monitor" } else { "Pretend another monitor" };
                                    if ui.button(label).on_hover_text("Opens a window drawn as another monitor would be under The backdrop on the others: the same scene without its wave, particles, maru-chan or ball. Any size; close it here or by its own button").clicked() {
                                        actions.pretend_monitor = true;
                                    }
                                    let others = header.other_monitors;
                                    let text = match (native.monitors.round() as u8, header.is_wallpaper) {
                                        (2, true) if others > 0 => format!("{others} other monitor{} drawn", if others == 1 { "" } else { "s" }),
                                        (2, true) => "no other monitor".to_string(),
                                        (1, true) => "spanning every monitor".to_string(),
                                        (_, true) => String::new(),
                                        (_, false) => "as the wallpaper; in a window, only the pretended one".to_string(),
                                    };
                                    ui.label(RichText::new(text).weak().small());
                                });
                            }
                            if section.keys[0] == "maruChan" {
                                ui.add_space(4.0);
                                if ui.button("Sail now").on_hover_text("Sends maru-chan across the screen now, whatever the schedule").clicked() {
                                    actions.maru_now = true;
                                }
                            }
                            if section.keys[0] == "lanterns" {
                                ui.add_space(4.0);
                                if ui.button("Float now").on_hover_text("Sets a fleet of lanterns adrift now, whatever the calendar: as many as lanternCount, one after another").clicked() {
                                    actions.lanterns_now = true;
                                }
                            }
                            if section.keys[0] == "bootLogoImage" {
                                ui.add_space(4.0);
                                let there = crate::boot_image::present();
                                ui.horizontal(|ui| {
                                    let label = if there { "Choose Another..." } else { "Choose an Image..." };
                                    let hint = "A PNG, transparent wherever it should show nothing. Nagare keeps its own copy, beside the config";
                                    if ui.add_enabled(!header.boot_image_picking, egui::Button::new(label)).on_hover_text(hint).clicked() {
                                        actions.boot_image_choose = true;
                                    }
                                    if there && ui.button("Remove").on_hover_text("Deletes Nagare's copy. The console's logo plays again").clicked() {
                                        actions.boot_image_remove = true;
                                    }
                                });
                                let line = match (there, header.boot_image.is_empty()) {
                                    (_, false) => header.boot_image.to_string(),
                                    (true, true) => crate::boot_image::FILE.to_string(),
                                    (false, true) => "No image chosen".to_string(),
                                };
                                ui.label(RichText::new(line).weak().small());
                                if !matches!(header.firmware.status, crate::firmware::Status::Found(..)) {
                                    ui.label(RichText::new("Needs your firmware: the scene, its light and its timing are coldboot.raf's").weak().small());
                                }
                            }
                            if section.keys[0] == "startTransition" {
                                ui.add_space(4.0);
                                let there = crate::boot_sound::present();
                                let where_ = crate::boot_sound::path().map_or_else(|| "beside the config".to_string(), |p| p.display().to_string());
                                let hint = if there {
                                    format!("Plays the boot sound now, at bootSoundVolume, whatever bootSound says: {where_}")
                                } else {
                                    format!("No boot sound to play: Nagare ships none. Put your own at {where_} (cargo xtask boot-sound makes it from your own copy of the firmware's coldboot_stereo.ac3)")
                                };
                                if play_button(ui, there, "Play the boot sound").on_hover_text(&hint).on_disabled_hover_text(&hint).clicked() {
                                    actions.boot_sound_now = true;
                                }
                            }
                            if section.keys[0] == "epilepsyWarning" {
                                ui.add_space(4.0);
                                if ui.button("Show it now").on_hover_text("Shows the warning now, as set: before the start, the XMB's start plays again after it").clicked() {
                                    actions.warning_now = true;
                                }
                            }
                            if section.keys[0] == "intro" {
                                ui.add_space(4.0);
                                if ui.button("Play it now").on_hover_text("Plays the card now; the XMB's start plays again after it").clicked() {
                                    actions.intro_now = true;
                                }
                            }
                            if section.keys[0] == "renderer" {
                                ui.add_space(4.0);
                                ui.horizontal(|ui| {
                                    let hint = "Draws the scene uncapped under the console's dialog for that long, and sets the frame rate's Auto from the frames it counted; the XMB's start plays again after it. The longer one counts more frames, for a steadier figure";
                                    for (label, short) in [("Benchmark (5 sec)", true), ("Benchmark (10 sec)", false)] {
                                        if ui.button(label).on_hover_text(hint).clicked() {
                                            actions.benchmark = Some(short);
                                        }
                                    }
                                });
                            }
                            if section.keys[0] == "seasonPass" {
                                season_months(ui, ctx, &mut self.month_swatches, self.surface, &mut self.native, native, header.season, header.season_month);
                            }
                            if section.keys[0] == "discoBall" {
                                ui.add_space(4.0);
                                if ui.button("Drop now").on_hover_text("Lowers the disco ball now, whatever the bass; it stays until the music next ends").clicked() {
                                    actions.disco_now = true;
                                }
                            }
                            if section.keys[0] == "whenOtherFocused" {
                                neighbour_extras(ui, header);
                            }
                            if section.keys[0] == "cpuPlacement" {
                                readout(ui, header.resources.iter().skip_while(|l| !l.starts_with("CPU:")));
                            }
                        }
                        if !app_tab && !console_first {
                            ui.add_space(10.0);
                            ui.separator();
                            console_heading(ui);
                        }
                    }
                    if !console_first {
                        self.console_knobs(ui, ctx, tab, scene, particles, wave);
                    }
                }
            });
            self.scroll_hint(ui, &out);
            self.scroll_tick(&out);
        };
        // Over the blur, the frames are left clear: the blur lays its own tint.
        if standalone {
            let mut frame = egui::Frame::central_panel(&ctx.global_style()).inner_margin(egui::Margin::symmetric(14, 10));
            if blur {
                frame = frame.fill(Color32::TRANSPARENT);
            }
            match root {
                Some(root) => {
                    egui::CentralPanel::default().frame(frame).show(root, body);
                }
                None => {
                    ctx.root_ui(|root| egui::CentralPanel::default().frame(frame).show(root, body));
                }
            }
        } else {
            let mut frame = egui::Frame::window(&ctx.global_style()).inner_margin(egui::Margin::symmetric(14, 10));
            if blur {
                frame = frame.fill(Color32::TRANSPARENT).shadow(egui::Shadow::NONE);
            }
            // egui sizes a window from outside its frame and title bar, and fills the title bar of the window on top:
            // the sizes take those in, and the title bar is left clear, as the frame's own.
            let screen = ctx.content_rect();
            let open_fill = ctx.global_style().visuals.widgets.open.weak_bg_fill;
            ctx.global_style_mut(|s| s.visuals.widgets.open.weak_bg_fill = Color32::TRANSPARENT);
            let shown = egui::Window::new("Settings")
                .frame(frame)
                .anchor(egui::Align2::RIGHT_TOP, [-12.0, 12.0])
                .default_width(760.0)
                .max_width(screen.width() - 24.0)
                .default_height(screen.height() * 0.8 + 64.0)
                .resizable(true)
                .collapsible(true)
                .show(ctx, body);
            ctx.global_style_mut(|s| s.visuals.widgets.open.weak_bg_fill = open_fill);
            actions.window = shown.map(|r| r.response.rect);
        }
        self.link_prompt(ctx);
        text_shadows(ctx);
        actions
    }

    /// The prompt over everything for the link clicked (`link`): its address, and whether to open it in the browser,
    /// copy it, or neither - Escape or a click beside it being No.
    fn link_prompt(&mut self, ctx: &egui::Context) {
        let Some(url) = self.link_asked.clone() else { return };
        let mut done = false;
        let shown = egui::Modal::new(egui::Id::unique("link-prompt")).show(ctx, |ui| {
            ui.set_max_width(480.0);
            ui.label(RichText::new("Open this page in your web browser?").strong());
            ui.add_space(6.0);
            ui.add(egui::Label::new(RichText::new(&url).monospace()).wrap());
            ui.add_space(10.0);
            ui.horizontal(|ui| {
                if ui.button("Yes").clicked() {
                    ctx.open_url(egui::OpenUrl::new_tab(&url));
                    done = true;
                }
                if ui.button("Copy to clipboard").on_hover_text("Copy the address, and open nothing").clicked() {
                    ctx.copy_text(url.clone());
                    done = true;
                }
                if ui.button("No").clicked() {
                    done = true;
                }
            });
        });
        if done || shown.should_close() {
            self.link_asked = None;
        }
    }

    /// Every way the picture departs from the console's now: the enhancements that act (`settings::departures`), then
    /// the console's own settings changed by hand. Each names its setting and value, and takes the panel there.
    fn departures(&mut self, ui: &mut egui::Ui, native: &NativeSettings, particles: &ParticleSettings, wave: &WaveSettings, firmware: bool) {
        let mut rows: Vec<(String, &'static str, &'static str)> = Vec::new();
        // Without a firmware the backdrop and the sparkles are Nagare's fits of its textures.
        if !firmware {
            rows.push(("no firmware: fitted backdrop and sparkles, no boot logo".to_string(), "Scene", ""));
        }
        let place = |layout: &'static [Section], key: &str| layout.iter().find(|s| s.keys.contains(&key)).map(|s| (s.tab, s.section));
        let shown = |meta: Option<&Meta>, v: f64| match meta.and_then(|m| m.options.and_then(|o| o.iter().find(|(x, _)| (x - v).abs() < 1e-9))) {
            Some((_, label)) => label.to_string(),
            None => format!("{}", (v * 1e4).round() / 1e4),
        };
        for (d, v) in crate::settings::departures(native) {
            if let Some((tab, section)) = place(NATIVE_LAYOUT, d.key) {
                rows.push((format!("{}: {}", d.key, shown(meta_of(NATIVE_META, d.key), v)), tab, section));
            }
        }
        let by_hand = |layout: &'static [Section], src: &Source, get: &dyn Fn(&str) -> Option<f64>, meta: &'static [Meta], rows: &mut Vec<(String, &'static str, &'static str)>| {
            for s in layout {
                for k in s.keys.iter().filter(|k| src.rows.get(*k).is_some_and(|r| r.by_hand)) {
                    if let Some(v) = get(k) {
                        rows.push((format!("{k}: {}", shown(meta_of(meta, k), v)), s.tab, s.section));
                    }
                }
            }
        };
        let enhancements = rows.len();
        by_hand(WAVE_LAYOUT, &self.wave, &|k| wave.get(k), WAVE_META, &mut rows);
        by_hand(PARTICLE_LAYOUT, &self.particles, &|k| particles.get(k), PARTICLE_META, &mut rows);
        let title = if rows.is_empty() { "Drawn as the console draws it".to_string() } else { format!("Departures from the console: {}", rows.len()) };
        egui::CollapsingHeader::new(RichText::new(title).strong())
            .id_salt("departures")
            .default_open(false)
            .show(ui, |ui| {
                if rows.is_empty() {
                    ui.label(RichText::new("Every enhancement is off and no console setting is changed.").weak());
                    return;
                }
                // Two groups, each a run of chips: the enhancements, then the console's settings changed by hand.
                for (heading, group) in [("Nagare's enhancements", &rows[..enhancements]), ("Console settings changed by hand", &rows[enhancements..])] {
                    if group.is_empty() {
                        continue;
                    }
                    ui.label(RichText::new(heading).weak().small());
                    ui.horizontal_wrapped(|ui| {
                        ui.spacing_mut().item_spacing = egui::vec2(4.0, 4.0);
                        for (text, tab, section) in group {
                            let response = ui.add(egui::Button::new(RichText::new(text).small())).on_hover_text(if section.is_empty() { format!("Go to {tab}") } else { format!("Go to {tab}, {section}") });
                            if response.clicked() {
                                if let Some(t) = TABS.iter().position(|t| t == tab) {
                                    if self.tab != t {
                                        crate::ui_sound::play(crate::ui_sound::Ui::Tab);
                                    }
                                    self.tab = t;
                                }
                                self.scroll_to = Some(*section).filter(|s| !s.is_empty());
                            }
                        }
                    });
                }
            });
    }

    fn tab_changes(&self, tab: &str) -> usize {
        let count = |layout: &[Section], src: &Source| -> usize {
            layout.iter().filter(|s| s.tab == tab).map(|s| src.changed(s.keys)).sum()
        };
        count(PARTICLE_LAYOUT, &self.particles) + count(WAVE_LAYOUT, &self.wave) + count(NATIVE_LAYOUT, &self.native)
    }

    /// The iridescent palette: a swatch per colour, each opening a colour picker, + to add a colour between the last
    /// and the first, - to take the last away, within 3 to 32 colours, beside the texture it builds as the screen
    /// sees it.
    /// A tab's console-original settings: the scene's state on the Scene tab, the arrows' on Input, then the
    /// particles' and the wave's sections.
    #[allow(clippy::too_many_arguments)]
    fn console_knobs(
        &mut self,
        ui: &mut egui::Ui,
        ctx: &egui::Context,
        tab: &str,
        scene: &mut Scene,
        particles: &mut ParticleSettings,
        wave: &mut WaveSettings,
    ) {
        if tab == "Scene" {
            scene_controls(ui, scene);
        }
        if tab == "Input" {
            ui.horizontal(|ui| {
                ui.label("Up and down").on_hover_text(
                    "What the up and down arrows do. Turn: they turn the whole field up or down, as left and right do sideways. Scroll: as on the console, they only scroll the selected category's unseen items.\nPage setting: the arrow keys stand in for the D-pad",
                );
                ui.radio_value(&mut scene.vertical_turn, true, "Turn the field");
                ui.radio_value(&mut scene.vertical_turn, false, "Scroll items");
            });
        }
        for section in PARTICLE_LAYOUT.iter().filter(|s| s.tab == tab) {
            sliders(ui, section, "", PARTICLE_META, &mut self.particles, particles, &[], None, &mut None);
            if section.section == "Iridescence" {
                self.palette(ui, ctx, scene);
            }
        }
        for section in WAVE_LAYOUT.iter().filter(|s| s.tab == tab) {
            sliders(ui, section, "", WAVE_META, &mut self.wave, wave, &[], None, &mut None);
        }
    }

    fn palette(&mut self, ui: &mut egui::Ui, ctx: &egui::Context, scene: &mut Scene) {
        let palette = &mut scene.iridescent_palette;
        let changed = *palette != self.palette_default;
        let label = RichText::new("Iridescent palette");
        ui.label(if changed { label.color(AMBER) } else { label }).on_hover_text(
            "The colours the glint runs through, in a loop: a flake takes its colour from the way it tilts, as the disc shows, its top for a flake facing up.\nproc_iridescent.tga, fitted: a periodic Catmull-Rom loop through 16 colours",
        );
        ui.horizontal(|ui| {
            let surface = self.surface;
            if self.preview.as_ref().is_none_or(|(p, _, s)| p != palette || *s != surface) {
                let image = egui::ColorImage::from_rgba_unmultiplied(
                    [IRIDESCENT_SIZE, IRIDESCENT_SIZE],
                    &iridescent_preview(palette),
                );
                let tex = ctx.load_texture("iridescent", image, egui::TextureOptions::LINEAR);
                self.preview = Some((palette.clone(), tex, surface));
            }
            let (_, tex, _) = self.preview.as_ref().unwrap();
            ui.add(egui::Image::new(tex).fit_to_exact_size(egui::vec2(96.0, 96.0)));
            ui.vertical(|ui| {
                ui.horizontal_wrapped(|ui| {
                    for colour in palette.iter_mut() {
                        let mut rgb = [(*colour >> 16) as u8, (*colour >> 8) as u8, *colour as u8];
                        if ui.color_edit_button_srgb(&mut rgb).changed() {
                            *colour = (rgb[0] as u32) << 16 | (rgb[1] as u32) << 8 | rgb[2] as u32;
                        }
                    }
                });
                ui.horizontal(|ui| {
                    if ui.add_enabled(palette.len() < 32, egui::Button::new("+")).clicked() {
                        let (a, b) = (palette[palette.len() - 1], palette[0]);
                        let mid = |s: u32| ((((a >> s) & 255) + ((b >> s) & 255)) / 2) << s;
                        palette.push(mid(16) | mid(8) | mid(0));
                    }
                    if ui.add_enabled(palette.len() > 3, egui::Button::new("-")).clicked() {
                        palette.pop();
                    }
                    if ui.add_enabled(changed, egui::Button::new("Reset")).clicked() {
                        *palette = self.palette_default.clone();
                    }
                });
            });
        });
    }
}

/// The words Claude Code's spinner shows as it works, which the title's last gag runs through.
const SPINNER: &[&str] = &[
    "Accomplishing", "Actioning", "Actualizing", "Baking", "Booping", "Brewing", "Calculating", "Cerebrating",
    "Channelling", "Churning", "Clauding", "Coalescing", "Cogitating", "Computing", "Concocting", "Conjuring",
    "Considering", "Contemplating", "Cooking", "Crafting", "Creating", "Crunching", "Deciphering", "Deliberating",
    "Determining", "Discombobulating", "Divining", "Doing", "Effecting", "Elucidating", "Enchanting", "Envisioning",
    "Finagling", "Flibbertigibbeting", "Forging", "Forming", "Frolicking", "Generating", "Germinating", "Hatching",
    "Herding", "Honking", "Hustling", "Ideating", "Imagining", "Incubating", "Inferring", "Jiving", "Manifesting",
    "Marinating", "Meandering", "Moseying", "Mulling", "Mustering", "Musing", "Noodling", "Percolating", "Perusing",
    "Philosophising", "Pondering", "Pontificating", "Processing", "Puttering", "Puzzling", "Reticulating",
    "Ruminating", "Scheming", "Schlepping", "Shimmying", "Shucking", "Simmering", "Smooshing", "Spelunking",
    "Spinning", "Stewing", "Sussing", "Synthesizing", "Thinking", "Tinkering", "Transmuting", "Unfurling",
    "Unravelling", "Vibing", "Wandering", "Whirring", "Wibbling", "Wizarding", "Working", "Wrangling",
];

/// The title's gags: clicking it shows them. The first time ever, in order - a growing Naga-reeee, two from Office
/// Space, Nagatoro, a legally distinct spline, then Claude Code's spinner words, then the name again - and once that
/// round is done (or, in a later run, from the first click) in rounds at random: each gag once, shuffled, then the name. The config keeps that it has
/// been clicked (`titleRandom`).
pub struct Title {
    /// What shows: 0 the name, 1 to 6 the gags.
    shown: usize,
    /// When it changed, on egui's clock.
    since: f64,
    /// Whether clicks pick at random: the round in order is over. At random they still come in rounds - every gag
    /// once, shuffled, then the name - and `round` is what is left of this one.
    random: bool,
    round: Vec<usize>,
    /// Whether the config is to say it has been clicked: it was, this run or before.
    pub remembered: bool,
    seed: u64,
    /// The greeting as the settings appear: a gag for GREET_HOLD, then the name sliding up into its place over
    /// GREET_SLIDE; and when the title was last drawn, to tell a new appearance from the next frame.
    greet: Option<(usize, std::time::Instant)>,
    last_drawn: Option<std::time::Instant>,
}

/// The greeting: how long the gag shows, how long the slide takes, and how long the title must have been away for its
/// return to count as the settings appearing.
const GREET_HOLD: f64 = 2.0;
const GREET_SLIDE: f64 = 0.55;
const GREET_AWAY: f64 = 0.5;

const GAGS: usize = 7;

impl Title {
    /// `clicked_before`: what the config says.
    pub fn new(clicked_before: bool) -> Self {
        let seed = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(1, |d| d.as_nanos() as u64) | 1;
        Title { shown: 0, since: 0.0, random: clicked_before, round: Vec::new(), remembered: clicked_before, seed, greet: None, last_drawn: None }
    }

    fn click(&mut self, now: f64) {
        self.remembered = true;
        self.since = now;
        if self.random {
            // A new round when the last is done: the gags shuffled (Fisher-Yates, xorshift), then the name.
            if self.round.is_empty() {
                let mut gags: Vec<usize> = (1..GAGS).collect();
                for i in (1..gags.len()).rev() {
                    self.seed ^= self.seed << 13;
                    self.seed ^= self.seed >> 7;
                    self.seed ^= self.seed << 17;
                    gags.swap(i, (self.seed % (i as u64 + 1)) as usize);
                }
                gags.push(0);
                gags.reverse();
                self.round = gags;
            }
            self.shown = self.round.pop().unwrap_or(0);
        } else {
            self.shown = (self.shown + 1) % GAGS;
            // Back at the name: the round in order is done, and from now on it is chance.
            self.random = self.shown == 0;
        }
    }

    fn text(&self, now: f64) -> String {
        Self::text_of(self.shown, (now - self.since).max(0.0))
    }

    /// What `shown` reads, `t` seconds after it came.
    fn text_of(shown: usize, t: f64) -> String {
        match shown {
            1 => format!("Naga-r{}", "e".repeat(2 + ((t * 2.4) as usize).min(14))),
            2 => "Nagheenanajar".into(),
            3 => "Naga... ...Naganna work here anymore! HAH".into(),
            4 => "Nagatoro".into(),
            5 => "Legally-distinct spline mesh".into(),
            6 => format!("{}…", SPINNER[(t / 0.5) as usize % SPINNER.len()]),
            _ => "Nagare".into(),
        }
    }

    /// A gag at random, as the greeting's.
    fn pick_gag(&mut self) -> usize {
        self.seed ^= self.seed << 13;
        self.seed ^= self.seed >> 7;
        self.seed ^= self.seed << 17;
        1 + (self.seed % (GAGS as u64 - 1)) as usize
    }

    fn show(&mut self, ui: &mut egui::Ui) {
        let now = ui.input(|i| i.time);
        // The settings appearing - the title drawn again after a while away - greet with a gag, unless one shows anyway.
        let real = std::time::Instant::now();
        let away = self.last_drawn.is_none_or(|l| real.duration_since(l).as_secs_f64() > GREET_AWAY);
        self.last_drawn = Some(real);
        if away && self.shown == 0 {
            self.greet = Some((self.pick_gag(), real));
        }
        if let Some((gag, at)) = self.greet {
            let e = real.duration_since(at).as_secs_f64();
            if e >= GREET_HOLD + GREET_SLIDE {
                self.greet = None;
            } else {
                if self.greeting(ui, gag, e) {
                    self.greet = None;
                    self.click(now);
                }
                ui.ctx().request_repaint();
                return;
            }
        }
        let title = ui
            .add(egui::Label::new(RichText::new(self.text(now)).size(30.0).strong()).selectable(false).sense(egui::Sense::click()))
            .on_hover_cursor(egui::CursorIcon::PointingHand);
        if title.clicked() {
            self.click(now);
        }
        // The growing name and the spinner's words move on their own.
        if matches!(self.shown, 1 | 6) {
            ui.ctx().request_repaint_after(std::time::Duration::from_millis(100));
        }
    }
}

impl Title {
    /// The greeting, `e` seconds in: the gag alone for GREET_HOLD, then the gag sliding up out of the title's line as
    /// the name slides up into it from below, on a sharp ease-in - slow to start, then quick. Returns whether it was
    /// clicked, which, as on the name, brings the next gag.
    fn greeting(&self, ui: &mut egui::Ui, gag: usize, e: f64) -> bool {
        let font = egui::FontId::proportional(30.0);
        let colour = ui.visuals().strong_text_color();
        let galley = |text: String| ui.painter().layout_no_wrap(text, font.clone(), colour);
        let (from, to) = (galley(Self::text_of(gag, e)), galley(Self::text_of(0, 0.0)));
        let size = egui::vec2(from.size().x.max(to.size().x), from.size().y.max(to.size().y));
        let (rect, response) = ui.allocate_exact_size(size, egui::Sense::click());
        let response = response.on_hover_cursor(egui::CursorIcon::PointingHand);
        let p = ((e - GREET_HOLD) / GREET_SLIDE).clamp(0.0, 1.0) as f32;
        let lift = p.powi(4) * size.y;
        let painter = ui.painter_at(rect);
        painter.galley(rect.min - egui::vec2(0.0, lift), from, colour);
        painter.galley(rect.min + egui::vec2(0.0, size.y - lift), to, colour);
        response.clicked()
    }
}

/// The console's settings' heading.
/// The Scene tab's Firmware: which of the user's own firmware Nagare reads, where it came from, and the buttons that
/// change it.
fn firmware_status(ui: &mut egui::Ui, f: &crate::firmware::Firmware, actions: &mut Actions) {
    use crate::firmware::{is_download, is_update_file, show, Status};
    ui.add_space(4.0);
    ui.label(RichText::new("Firmware").size(20.0).strong()).on_hover_text(
        "The console's own files, from Sony's system software update or the one you installed in RPCS3. Nagare keeps the few it uses in its local app data, in the firmware's own folders, and reads them there. Nothing is uploaded or shared, and Sony's servers are asked for nothing until you click Download from Sony",
    );
    let pitch = "Give Nagare the console's own files and it draws with them: the month backdrops, the sparkles, the boot logo, Rodin and the system sounds.";
    let found = matches!(f.status, Status::Found(..));
    match &f.status {
        Status::Found(fw, from) => {
            let version = fw.version.as_deref().map_or_else(|| "System software, version unstated".to_string(), |v| format!("System software {v}"));
            ui.horizontal(|ui| {
                ui.label(RichText::new(version).strong());
                // Once Sony has been asked: whether this is what it offers now.
                match f.latest() {
                    Some(latest) if fw.version.as_deref() == Some(latest.as_str()) => ui.label(RichText::new("Up to date").weak()),
                    Some(latest) => ui.label(RichText::new(format!("Sony offers {latest}")).weak()),
                    None => ui.label(""),
                };
            });
            let copy = crate::firmware::store().map_or_else(String::new, |p| show(&p));
            // Where it came from, when the config knows; where Nagare keeps it, always.
            let text = match from {
                Some(p) if is_download(p) => format!("Downloaded from Sony, kept in {copy}"),
                Some(p) if is_update_file(p) => format!("Taken from {}, kept in {copy}", show(p)),
                Some(p) => format!("Copied from {}, kept in {copy}", show(p)),
                None => format!("Kept in {copy}"),
            };
            ui.label(RichText::new(text).weak().small());
        }
        Status::Working => {
            ui.horizontal(|ui| {
                ui.spinner();
                ui.label(f.progress().unwrap_or_else(|| "Reading your firmware...".into()));
            });
        }
        Status::Missing => {
            ui.label(RichText::new("No firmware yet.").strong());
            ui.label(RichText::new(pitch).weak());
        }
        Status::Off => {
            ui.label(RichText::new("Not reading any firmware.").strong());
            ui.label(RichText::new(pitch).weak());
        }
        Status::Broken(p, e) if is_download(p) => {
            ui.label(RichText::new("The download didn't work.").strong());
            ui.label(RichText::new(capitalised(e)).weak().small());
        }
        Status::Broken(p, e) => {
            ui.label(RichText::new("No firmware Nagare can read there.").strong());
            ui.label(RichText::new(format!("{}: {e}", show(p))).weak().small());
        }
    }
    ui.add_space(2.0);
    ui.horizontal(|ui| {
        ui.add_enabled_ui(!f.working() && !f.picking(), |ui| {
            let (label, hint) = if found {
                ("Update from Sony", "Asks Sony's update server for the current PS3 system software, and downloads it if yours is another version: about 206 MB, held in memory and never written to disk. Nagare checks it is the very file Sony published, and keeps only the dozen files it uses")
            } else {
                ("Download from Sony", "Fetches the current PS3 system software update, free from Sony's update server: about 206 MB, held in memory and never written to disk. Nagare checks it is the very file Sony published, and keeps only the dozen files it uses")
            };
            if ui.button(label).on_hover_text(hint).clicked() {
                actions.firmware_download = true;
            }
            ui.menu_button("Other Sources", |ui| {
                if ui.button("Update File...").on_hover_text("A PS3UPDAT.PUP you already have, of any version").clicked() {
                    actions.firmware_update_file = true;
                    ui.close();
                }
                if ui.button("RPCS3 Folder...").on_hover_text("Your RPCS3 folder, or its dev_flash").clicked() {
                    actions.firmware_choose = true;
                    ui.close();
                }
                if ui.button("Look for RPCS3 Again").on_hover_text("Looks where RPCS3 usually lives, and copies what Nagare uses afresh").clicked() {
                    actions.firmware_find = true;
                    ui.close();
                }
            });
            if found && ui.button("Forget").on_hover_text("Deletes Nagare's copy; the scene goes back to Nagare's own fits").clicked() {
                actions.firmware_forget = true;
            }
        });
    });
}

/// `text` with its first letter a capital: an error, as a sentence.
fn capitalised(text: &str) -> String {
    let mut c = text.chars();
    c.next().map_or_else(String::new, |first| first.to_uppercase().chain(c).collect())
}

fn console_heading(ui: &mut egui::Ui) {
    ui.label(RichText::new("Console-original knobs").size(20.0).strong())
        .on_hover_text("The console's own parameters, as its files and code hold them, which the scene's sets write");
}

/// A link in the panel, drawn as egui's hyperlinks are, its address in its tooltip; a click only asks first, in the
/// panel's prompt (`link_asked`), whether to open it in the browser.
fn link(ui: &mut egui::Ui, text: impl Into<egui::WidgetText>, url: &str, asked: &mut Option<String>) {
    if ui.link(text).on_hover_text(url).clicked() {
        *asked = Some(url.to_string());
    }
}

/// The app's name - its gags, as clicks on it bring them - what it is, where it lives, and whose work it stands on.
fn brand(ui: &mut egui::Ui, title: &mut Title, asked: &mut Option<String>) {
    title.show(ui);
    ui.label(RichText::new("The PlayStation 3 VSH background, reverse-engineered, and slightly enhanced.").weak());
    let small = |text: &str| RichText::new(text).small();
    // Small lines, as close as the text's own: no row as tall as a button's.
    ui.scope(|ui| {
        ui.spacing_mut().interact_size.y = 0.0;
        ui.horizontal_wrapped(|ui| {
            ui.spacing_mut().item_spacing.x = 0.0;
            ui.label(small("Nagare's home - its source, releases and issues: "));
            link(ui, small("github.com/bungholesurfers/Nagare"), "https://github.com/bungholesurfers/Nagare", asked);
        });
        ui.horizontal_wrapped(|ui| {
            ui.spacing_mut().item_spacing.x = 0.0;
            ui.label(small("A rusty desktop port, based on the breakthrough research of "));
            link(ui, small("faquino/PlayStation-3-XMB"), "https://github.com/faquino/PlayStation-3-XMB", asked);
            ui.label(small(" and "));
            link(ui, small("linkev/PlayStation-3-XMB"), "https://github.com/linkev/PlayStation-3-XMB", asked);
            ui.label(small(". Without them, Nagare would be nada!"));
        });
    });
}

const MONTH_NAMES: [&str; 12] =
    ["January", "February", "March", "April", "May", "June", "July", "August", "September", "October", "November", "December"];

/// The panel's top: the graphics API, the clock the scene reads, with its override, the perf overlay's levels, the AE
/// toggle, the launch arguments and the config's place.
#[allow(clippy::too_many_arguments)]
fn header_controls(
    ui: &mut egui::Ui,
    h: &mut Header,
    ae_on: bool,
    hide_gpu: bool,
    knob: Option<&AeKnob>,
    highlight: Option<(std::time::Instant, u8)>,
    locked: (bool, bool),
    live: Option<&Live>,
    actions: &mut Actions,
    asked: &mut Option<String>,
) -> HeaderActions {
    let mut pressed = HeaderActions::default();
    egui::Grid::new("header").num_columns(2).spacing([10.0, 4.0]).show(ui, |ui| {
        ui.label("Graphics");
        // Streamer mode: the renderer's line, which names the GPU, behind a button.
        if hide_gpu {
            ui.label(RichText::new(h.api).strong());
            ui.end_row();
            ui.label("");
            let button = ui.button(RichText::new("Streamer mode ON: Click here to reveal your GPU model").small());
            pressed.reveal_gpu = button
                .on_hover_text(format!("A screen recorder seems to run ({}), so the GPU's model is hidden from the recording", h.recorder))
                .clicked();
        } else {
            ui.label(RichText::new(h.api).strong()).on_hover_text(h.renderer);
            ui.end_row();
            ui.label("");
            ui.label(RichText::new(h.renderer).weak().small());
        }
        ui.end_row();
        if !h.api_note.is_empty() {
            ui.label("");
            ui.label(RichText::new(h.api_note).color(AMBER).small());
            ui.end_row();
        }

        ui.label("Clock").on_hover_text(
            "The time the scene's clock reads: the theme's day cycle (Auto) and the backdrop's month and hour follow it.\nThe local time, unless overridden",
        );
        ui.vertical(|ui| {
            let source = if h.time_override.is_some() { "override" } else { "local" };
            ui.label(RichText::new(format!("{}  ({source})", h.clock.format("%Y-%m-%d %H:%M:%S"))).monospace());
            ui.label(RichText::new(format!("backdrop shows {}", h.shows.format("%b %-d, %H:%M:%S"))).weak().small()).on_hover_text(
                "The moment last handed to the backdrop: the clock's, a second at a time, unless Theme Settings' Colour holds a month, the XMB's start shows 10:00, or the music holds the clock",
            );
        });
        ui.end_row();

        ui.label("");
        ui.vertical(|ui| {
            let mut on = h.time_override.is_some();
            if ui.checkbox(&mut on, "Override the time").changed() {
                *h.time_override = on.then_some(h.clock);
            }
            if let Some(at) = h.time_override.as_mut() {
                time_override(ui, at);
            }
        });
        ui.end_row();

        ui.label("Frame rate").on_hover_text(
            "The most frames a second the scene draws: off draws one per display refresh. A rate that divides the refresh rate (60 on 240 Hz) is kept by the display, every frame the same length; any other by a timer. --fps N sets it at launch, over the config, and it can still be changed here",
        );
        ui.vertical(|ui| {
            ui.horizontal(|ui| {
                let cap_before = *h.fps_cap;
                let auto = format!("Auto ({:.0})", h.auto_cap);
                if ui.selectable_label(*h.fps_auto, auto).on_hover_text(
                    "The cap the benchmark chose: 60, or 30 for a PC that could not draw 60 with room to spare - and 30 while the software renderer draws. The benchmark runs at the first start and whenever the display drivers change; Resources' Run the benchmark again runs it now",
                ).clicked() {
                    *h.fps_auto = true;
                    *h.fps_cap = Some(h.auto_cap);
                }
                let mut capped = h.fps_cap.is_some();
                if ui.checkbox(&mut capped, "Cap at").changed() {
                    *h.fps_cap = capped.then_some(h.fps_cap.unwrap_or(60.0));
                }
                let mut fps = h.fps_cap.unwrap_or(60.0);
                let drag = ui.add_enabled(capped, egui::DragValue::new(&mut fps).range(MIN_FPS..=1000.0).speed(0.5).max_decimals(1).suffix(" fps"));
                if drag.changed() && capped {
                    *h.fps_cap = Some(fps);
                }
                // A cap chosen by hand leaves Auto.
                if *h.fps_cap != cap_before && *h.fps_cap != Some(h.auto_cap) {
                    *h.fps_auto = false;
                }
                ui.label(RichText::new(h.fps_source).weak().small());
            });
            ui.horizontal(|ui| {
                let cap_before = *h.fps_cap;
                ui.label(RichText::new("Suggestions:").weak());
                for preset in fps_presets(h.refresh_hz) {
                    let label = if preset.fract() == 0.0 { format!("{preset:.0}") } else { format!("{preset:.1}") };
                    let hint = match h.refresh_hz {
                        Some(hz) => format!("{label} fps: the display's {hz:.0} Hz divided by {:.0}, every frame the same length", hz / preset),
                        None => format!("{label} fps"),
                    };
                    if ui.small_button(label).on_hover_text(hint).clicked() {
                        *h.fps_cap = Some(preset);
                    }
                }
                if *h.fps_cap != cap_before {
                    *h.fps_auto = false;
                }
            });
            ui.label(RichText::new(h.pacing).weak().small());
            ui.label(RichText::new(h.benchmark).weak().small());
        });
        ui.end_row();

        ui.label("Overlays").on_hover_text("Perf: 1 frame time and rate, 2 each stage's CPU and GPU time, the pacing and the simulations, 3 a graph of the last frames - the overlay's own cost shown with it, and the settings window's as a solid band; --perf-overlay N sets it at launch. Metering: auto exposure's.\nThe Post tab switches the metering overlay on while it is open, and Resources the perf overlay at 3 with Nagare-maru; each puts back what was set when it is left. Clicking either while one of those tabs shows locks it as chosen, shown as Locked, so that neither tab touches it until it is turned off");
        ui.horizontal(|ui| {
            let lock_hint = "Locked as chosen: clicked while the Post or Resources tab showed, so neither tab switches it or puts it back. Turning it off unlocks it";
            let perf = ui
                .horizontal(|ui| {
                    ui.label("Perf");
                    for (level, label) in [(0u8, "Off"), (1, "1"), (2, "2"), (3, "3")] {
                        pressed.lock_perf |= ui.selectable_value(h.perf_level, level, label).clicked();
                    }
                    pressed.lock_perf |= ui
                        .checkbox(h.maru, "maru-time")
                        .on_hover_text(
                            "Nagare-maru, the little steamboat that rides the music - its waves the bass, its nods the kicks - in the perf overlay at every level, with what drawing it takes. Kept in the config",
                        )
                        .clicked();
                    if locked.0 && *h.perf_level != 0 {
                        ui.label(RichText::new("Locked").color(AMBER).small()).on_hover_text(lock_hint);
                    }
                })
                .response
                .rect;
            ui.separator();
            let metering = ui
                .horizontal(|ui| {
                    let hint = if h.software {
                        "Not under the software renderer, which does not draw the metering overlay."
                    } else {
                        "The metering overlay: auto exposure's zones over the frame in a false colour against its target, a histogram of what it metered, its readout and verdict, and the last half minute of its boost. Apart from the perf overlay; both can be on. --metering-overlay switches it on at launch"
                    };
                    pressed.lock_metering |= ui
                        .add_enabled(!h.software, egui::Checkbox::new(h.metering, "Metering (AE, histogram)"))
                        .on_hover_text(hint)
                        .on_disabled_hover_text(hint)
                        .clicked();
                    if locked.1 && *h.metering {
                        ui.label(RichText::new("Locked").color(AMBER).small()).on_hover_text(lock_hint);
                    }
                })
                .response
                .rect;
            glow(ui, highlight, 2, perf);
            glow(ui, highlight, 1, metering);
        });
        ui.end_row();

        ui.label("AE").on_hover_text(
            "Auto exposure: moves the exposure so that what it meters - the picture's average, or its highlights - sits at its target, within its limits. The exposure setting itself is left to the scene. The target knob here is the meter's own; the rest are on the Post tab",
        );
        ui.horizontal(|ui| {
            let mut on = ae_on;
            if ui.checkbox(&mut on, "On").changed() {
                pressed.ae = true;
            }
            if ae_on {
                ui.label(RichText::new(format!("{:+.3}", h.ae_state.boost)).weak().monospace()).on_hover_text("What auto exposure adds to the exposure now");
            }
            if let Some(k) = knob {
                ui.label(RichText::new(k.key).weak()).on_hover_text(k.help);
                let mut v = k.value;
                ui.spacing_mut().slider_width = 110.0;
                let slider = ui.add(egui::Slider::new(&mut v, k.min..=k.max).step_by(k.step).max_decimals(2).clamping(egui::SliderClamping::Never)).on_hover_text(k.help);
                if slider.changed() {
                    pressed.ae_target = Some(v);
                }
                if let Some(l) = live {
                    knob_strip(ui, &slider, k, l);
                }
            }
            if ui.button("Go to AE settings").on_hover_text("The Post tab, at auto exposure's knobs").clicked() {
                pressed.go_ae = true;
            }
        });
        ui.end_row();

        ui.label("Launched with").on_hover_text("The command line's arguments this run; nagare --help lists them");
        let args = if h.args.is_empty() { RichText::new("no arguments").weak() } else { RichText::new(h.args).monospace() };
        ui.add(egui::Label::new(args).truncate()).on_hover_text(h.args);
        ui.end_row();

        ui.label("Config").on_hover_text(
            "Saved on its own a moment after anything changes: the values changed here, the locks, the scene's state and the tab. The theme keeps writing everything else. Reset a value to stop keeping it; delete the file to start afresh",
        );
        ui.vertical(|ui| {
            ui.add(egui::Label::new(RichText::new(h.config_path).monospace().small()).truncate()).on_hover_text(h.config_path);
            ui.horizontal(|ui| {
                pressed.reveal_config = ui.button("Show in folder").on_hover_text("Open the config's folder in the file browser").clicked();
                ui.label(RichText::new(h.config_status).weak().small());
            });
        });
        ui.end_row();

        if cfg!(windows) {
            let a = h.autostart;
            ui.label("Start with Windows").on_hover_text(
                "Starts Nagare behind the desktop icons when you sign in. Offered only to an installed copy, so that a sign-in never starts one that has moved. Task Manager's Startup apps can turn it off too",
            );
            ui.vertical(|ui| {
                let mut on = a.on;
                let hint = match &a.installed {
                    Some(dir) => format!("Installed in {dir}"),
                    None => "Only for an installed copy: this one runs from a folder no installer put it in".to_string(),
                };
                if ui.add_enabled(a.installed.is_some(), egui::Checkbox::new(&mut on, "Start when I sign in")).on_hover_text(&hint).on_disabled_hover_text(&hint).changed() {
                    pressed.autostart = Some(on);
                }
                if a.installed.is_none() {
                    ui.label(RichText::new("only for an installed copy").weak().small());
                }
                if !a.error.is_empty() {
                    ui.label(RichText::new(&a.error).weak().small());
                }
            });
            ui.end_row();
        }
        // Software Update: where this copy stands, and how it updates.
        ui.label("Software Update").on_hover_text("Nagare's own updates, from its releases on GitHub. Only files signed with the release key install");
        ui.vertical(|ui| {
            ui.horizontal_wrapped(|ui| {
                ui.label(h.update_status);
                if h.update_link {
                    link(ui, "the releases' page", crate::update::RELEASES_PAGE, asked);
                }
            });
            if h.update_ready.is_some() || h.update_link {
                for note in &h.update_notes {
                    ui.label(RichText::new(format!("•  {note}")).weak());
                }
            }
            ui.horizontal(|ui| {
                if ui.button("Check Now").on_hover_text("Asks GitHub for a newer version now, and installs it if there is one").clicked() {
                    actions.check_update = true;
                }
                let mut picked = h.update_channel;
                egui::ComboBox::from_id_salt("update-channel")
                    .selected_text(if picked == 0 { "Stable releases" } else { "Every release" })
                    .show_ui(ui, |ui| {
                        ui.selectable_value(&mut picked, 0, "Stable releases");
                        ui.selectable_value(&mut picked, 1, "Every release");
                    })
                    .response
                    .on_hover_text("Stable releases: the version the repository's update/stable.txt names. Every release: the newest one published on GitHub, as soon as it's out");
                if picked != h.update_channel {
                    pressed.update_channel = Some(picked);
                }
                ui.checkbox(h.update_auto, "Keep up to date").on_hover_text(
                    "Asks GitHub for a newer version every day or two (the first time a while after Nagare starts), and installs it by itself. Nothing about you or your PC is sent: only the request",
                );
                ui.menu_button("More", |ui| {
                    if ui
                        .button("Reinstall")
                        .on_hover_text("Downloads the channel's version from GitHub and installs it now, even if this copy is that version or newer: a repair, or a way back. Only a copy the installer installed can do it")
                        .clicked()
                    {
                        actions.reinstall_update = true;
                        ui.close();
                    }
                });
            });
        });
        ui.end_row();
        // Network: directly, or through a SOCKS5 proxy, for what goes online.
        ui.label("Network").on_hover_text("How Nagare reaches GitHub, for its updates, and Sony, for the firmware: directly, or through a SOCKS5 proxy. Nothing else of Nagare's goes online");
        ui.vertical(|ui| {
            let n = &mut *h.network;
            let field = ui
                .add(egui::TextEdit::singleline(&mut n.proxy).hint_text("No proxy · e.g. socks5h://127.0.0.1:9050").desired_width(300.0))
                .on_hover_text("A SOCKS5 proxy. socks5h://host:port has the proxy look names up too (Tor's is socks5h://127.0.0.1:9050); socks5:// looks them up here. A user and password go before the host: socks5h://user:password@host:port.\nKept in network.json beside the config, never in config.json, and never in the log");
            if field.lost_focus() {
                actions.network_commit = true;
            }
            if !n.proxy.trim().is_empty() {
                if let Err(e) = crate::net::check(&n.proxy) {
                    ui.label(RichText::new(e).color(ui.visuals().warn_fg_color).small());
                }
                ui.horizontal(|ui| {
                    let hint = "Goes through the proxy, and only through it: if the proxy can't be reached, it fails rather than go without it";
                    actions.network_commit |= ui.checkbox(&mut n.updates, "Software Update").on_hover_text(hint).changed();
                    actions.network_commit |= ui.checkbox(&mut n.firmware, "Firmware downloads").on_hover_text(hint).changed();
                    actions.network_commit |= ui
                        .checkbox(&mut n.isolate, "A login of its own for each")
                        .on_hover_text("Each goes as a user and password made up for this run of Nagare, so Tor gives each a circuit of its own. An address with a login of its own keeps that one")
                        .changed();
                });
            }
        });
        ui.end_row();
    });
    pressed
}

/// The override's date and time: month, day and the time of day, the year kept.
fn time_override(ui: &mut egui::Ui, at: &mut NaiveDateTime) {
    let (year, mut month, mut day) = (at.year(), at.month(), at.day());
    let mut minutes = at.hour() * 60 + at.minute();
    ui.horizontal(|ui| {
        egui::ComboBox::from_id_salt("override month").width(96.0).selected_text(MONTH_NAMES[month as usize - 1]).show_ui(ui, |ui| {
            for (i, name) in MONTH_NAMES.iter().enumerate() {
                ui.selectable_value(&mut month, i as u32 + 1, *name);
            }
        });
        let days = days_in_month(year, month);
        day = day.min(days);
        ui.add(egui::DragValue::new(&mut day).range(1..=days).prefix("day "));
        if ui.button("Now").on_hover_text("Set the override to the local time").clicked() {
            let now = chrono::Local::now().naive_local();
            (month, day, minutes) = (now.month(), now.day(), now.hour() * 60 + now.minute());
        }
    });
    ui.add(
        egui::Slider::new(&mut minutes, 0..=1439)
            .custom_formatter(|m, _| format!("{:02}:{:02}", m as u32 / 60, m as u32 % 60))
            .custom_parser(|s| {
                let (h, m) = s.split_once(':')?;
                Some((h.trim().parse::<u32>().ok()? * 60 + m.trim().parse::<u32>().ok()?) as f64)
            })
            .text("time"),
    );
    if let Some(date) = NaiveDate::from_ymd_opt(year, month, day.min(days_in_month(year, month))) {
        *at = date.and_hms_opt(minutes / 60, minutes % 60, 0).unwrap();
    }
}

fn days_in_month(year: i32, month: u32) -> u32 {
    let next = if month == 12 { NaiveDate::from_ymd_opt(year + 1, 1, 1) } else { NaiveDate::from_ymd_opt(year, month + 1, 1) };
    next.and_then(|n| n.pred_opt()).map_or(28, |d| d.day())
}

/// What auto exposure reads now, under its knobs on the Post tab.
fn ae_readout(ui: &mut egui::Ui, enabled: bool, r: crate::auto_exposure::Reading, exposure: f64) {
    let (boost, slow) = (r.boost, r.slow);
    let reading = match r.peak {
        Some(p) => format!("peak {p:.2} · exposure {exposure:.3} {boost:+.3} · long-term {slow:+.2}"),
        None if enabled => "measuring...".to_string(),
        None => format!("exposure {exposure:.3} {boost:+.3}"),
    };
    ui.label(RichText::new(reading).weak().monospace());
}

fn combo<T: PartialEq + Copy>(ui: &mut egui::Ui, label: &str, help: &str, value: &mut T, options: &[(T, &str)]) {
    ui.horizontal(|ui| {
        ui.label(label).on_hover_text(help);
        let current = options.iter().find(|(v, _)| v == value).map_or("?", |(_, l)| *l);
        egui::ComboBox::from_id_salt(label).selected_text(current).show_ui(ui, |ui| {
            for (v, l) in options {
                ui.selectable_value(value, *v, *l);
            }
        });
    });
}

/// The scene's state: the theme, the boot sequence, the music, Theme Settings and the display.
fn scene_controls(ui: &mut egui::Ui, scene: &mut Scene) {
    ui.heading("Scene");
    combo(ui, "Theme", "Which parameter set the scene runs on, the particles and the wave alike: one of the firmware's theme sets, Base for PARTICLES.mnu and LINE1.mnu themselves, or Auto, which blends dawn, day, dusk and night with the clock.\nFirmware override sets, played by scene.rs", &mut scene.theme, THEME_OPTIONS);
    combo(ui, "Sequence", "Plays one of the XMB's boot sequences over the theme: its start, a game's launch or another content's. It goes back to None when it is over. The XMB's start begins the wave's lines afresh, and the app opens with it.\nThe scene's own .rco animations, played by scene.rs", &mut scene.sequence, SEQUENCE_OPTIONS);
    combo(ui, "Music", "Music playing in the XMB, its visualizer showing the scene: the particles and the wave go to the music set and hold it whatever the hour. When it stops they go to the base set over 5.5 s, then back to the theme over 1 s.\nConsole state: the scene's music event (event 4)", &mut scene.music_playing, &[(false, "Stopped"), (true, "Playing")]);
    ui.heading("Theme Settings");
    let levels: Vec<(i32, String)> =
        (0..=5).map(|i| (i, if i == 0 { "Normal".to_string() } else { format!("-{i}") })).collect();
    let levels: Vec<(i32, &str)> = levels.iter().map(|(i, s)| (*i, s.as_str())).collect();
    combo(ui, "Brightness", "Theme Settings' Brightness: each step below Normal takes another 15% off the scene's brightness, fading over 1 s.\nConsole state: Theme Settings", &mut scene.theme_brightness, &levels);
    const MONTHS: [(i32, &str); 13] = [
        (0, "Original"), (1, "January"), (2, "February"), (3, "March"), (4, "April"), (5, "May"), (6, "June"),
        (7, "July"), (8, "August"), (9, "September"), (10, "October"), (11, "November"), (12, "December"),
    ];
    combo(ui, "Colour", "Theme Settings' Colour: a month stops the scene's clock at noon on the 1st of that month, whatever the date and hour. Original lets the clock run.\nConsole state: Theme Settings (registry key 0x5f)", &mut scene.theme_color, &MONTHS);
    ui.heading("Display");
    combo(ui, "Video output", "Not Nagare's resolution - it always draws at your window's or screen's full size. This is which video output the PS3 itself is set to, which changes how the XMB draws its scene: below 1080p the flakes in focus are drawn bigger and all the particles fainter, and on SD the whole scene is drawn darker, at 0.8. 1080p is how most remember it.\nConsole state: PARTICLES_SPE.mnu's second factor, and paf's colour on SD (_Gamma)", &mut scene.video_output, &[(1080, "1080p"), (720, "720p"), (480, "SD")]);
    combo(ui, "Background", "Hidden stands for another module taking the screen, as a video, the browser or the Store do: the whole scene fades to black over Background Fade Ms.\nConsole state: the XMB's background", &mut scene.background_hidden, &[(false, "Shown"), (true, "Hidden")]);
}

/// Whether a setting shows: its meta's `when`, if any, holds, and so does the setting it names, and so on up.
fn visible<P: Params>(metas: &'static [Meta], settings: &P, key: &str) -> bool {
    let Some(m) = meta_of(metas, key) else { return true };
    [m.when, m.when2].into_iter().flatten().all(|(on, values)| settings.get(on).is_some_and(|v| values.contains(&v)) && visible(metas, settings, on))
}

/// When the music theme comes on by itself, under its section.
const MUSIC_NOTE: &str = "When this works (Windows only): once a second it asks Windows' media sessions - the Global \
    System Media Transport Controls (GSMTC), the apps the volume flyout and the lock screen show controls for - \
    whether one is Playing (While playing) or is there at all (While controls show). Spotify, browsers playing a tab, \
    Media Player and most music apps open a session; an app that does not (many games, emulators, older players, a \
    DAW) is not seen, and the Music setting further down, under Console-original knobs, turns the theme on by hand.";

/// What the visualizer hears, under its section.
const VISUALIZER_NOTE: &str = "When this works (Windows only): only while the music theme is on, either way. It \
    captures the default playback device (the Console role's) through WASAPI loopback, so it hears everything that \
    device plays - system sounds and voice chat too - and nothing played on another one. What it hears is analysed \
    in memory as it comes, never kept or sent anywhere.";

/// A section's note, at its top, under its title: small and faint.
fn note(ui: &mut egui::Ui, section: &str) {
    let text = match section {
        "Automatic Music Theme" => MUSIC_NOTE,
        crate::settings::VISUALIZER => VISUALIZER_NOTE,
        "Highlight desaturation (deprecated)" => "It sux, not recommended.",
        _ => return,
    };
    ui.add(egui::Label::new(RichText::new(text).weak().small()).wrap());
    ui.add_space(4.0);
}

/// A section's sliders, in a grid: the label, in its mark's colour, with the meta's help; the slider; the padlock, for
/// a setting the scene's sets write; Reset. Under auto exposure's knobs, with `live`, what it is doing (ae_feedback);
/// `scroll_to` names a section to bring to the top as it is laid out, once.
#[allow(clippy::too_many_arguments)]
fn sliders<P: Params>(
    ui: &mut egui::Ui,
    section: &Section,
    prefix: &str,
    metas: &'static [Meta],
    src: &mut Source,
    settings: &mut P,
    held: &[&'static str],
    live: Option<&Live>,
    scroll_to: &mut Option<&'static str>,
) {
    let keys: Vec<&'static str> = section
        .keys
        .iter()
        .copied()
        .filter(|k| meta_of(metas, k).is_none_or(|m| m.hidden.is_none()) && visible(metas, &*settings, k))
        .collect();
    if keys.is_empty() {
        return;
    }
    ui.add_space(4.0);
    let title = RichText::new(format!("{prefix}{}", section.section)).size(15.0).strong();
    let shown = egui::CollapsingHeader::new(title).id_salt(section.section).default_open(true).show(ui, |ui| {
    note(ui, section.section);
    // The slider takes what the label, its value, the padlock and Reset leave.
    // The labels' column as wide as the section's longest name, never narrower than LABEL_WIDTH, so that none is cut.
    let label_width = keys
        .iter()
        .map(|k| egui::WidgetText::from(*k).into_galley(ui, Some(egui::TextWrapMode::Extend), f32::INFINITY, egui::TextStyle::Body).size().x + 6.0)
        .fold(LABEL_WIDTH, f32::max);
    ui.spacing_mut().slider_width = (ui.available_width() - label_width - 190.0).clamp(100.0, 420.0);
    // In a grouped section each group's grid sizes its columns itself: the controls take one width in them all, so
    // that the padlocks and Resets stand in one column.
    let grouped = GROUPED.contains(&section.section);
    let control_width = if grouped { (ui.spacing().slider_width + 70.0).max(230.0) } else { 0.0 };
    // A grouped section's settings in a grid each by their names' first word (audioRise, tempoGate: audio, tempo),
    // a little space between; the others in one.
    let word = |k: &str| k.split(|c: char| c.is_ascii_uppercase()).next().unwrap_or(k).to_string();
    let groups: Vec<&[&'static str]> =
        if grouped { keys.chunk_by(|a, b| word(a) == word(b)).collect() } else { vec![&keys[..]] };
    for (g, group) in groups.into_iter().enumerate() {
    if g > 0 {
        ui.add_space(10.0);
    }
    egui::Grid::new((section.section, g)).num_columns(4).min_col_width(20.0).spacing([8.0, 5.0]).striped(true).show(ui, |ui| {
        for &key in group {
            let meta = meta_of(metas, key);
            let row = src.rows.get_mut(key).unwrap();
            let value = settings.get_mut(key).unwrap();
            let colour = if row.by_hand {
                Some(AMBER)
            } else {
                row.writer.map(|w| match w {
                    Writer::Theme => LILAC,
                    Writer::Sequence => TEAL,
                    Writer::Music => PINK,
                })
            };
            let mut text = RichText::new(key);
            if let Some(c) = colour {
                text = text.color(c);
            }
            let held = held.contains(&key);
            if held {
                text = text.strikethrough().weak();
            }
            let label = ui
                .allocate_ui_with_layout(
                    egui::vec2(label_width, 20.0),
                    egui::Layout::left_to_right(egui::Align::Center),
                    |ui| {
                        ui.set_min_width(label_width);
                        ui.add(egui::Label::new(text).truncate())
                    },
                )
                .inner;
            if let Some(m) = meta {
                if held && crate::SOFTWARE_UNDRAWN.iter().any(|(u, _)| *u == key) {
                    label.on_hover_text(format!("Not in effect: the software renderer does not draw it, the value kept for the others.\n\n{}", m.help));
                } else if held {
                    label.on_hover_text(format!("Not in effect: the software renderer draws without it (Resources' softwareLite), the value kept for the others.\n\n{}", m.help));
                } else {
                    label.on_hover_text(m.help);
                }
            }
            let before = *value;
            // Two choices with long names stack: the first in the setting's row, the second in a row of its own under it.
            let stacked = meta.and_then(|m| m.options).is_some_and(|o| o.len() == 2 && o.iter().map(|(_, l)| l.len()).sum::<usize>() > 40);
            let control = egui::Layout::left_to_right(egui::Align::Center);
            ui.allocate_ui_with_layout(egui::vec2(control_width, 20.0), control, |ui| {
            ui.set_min_width(control_width);
            match meta.and_then(|m| m.options) {
                // Two choices are radio buttons, as the page's, side by side - or, stacked, the first here.
                Some(options) if options.len() <= 2 => {
                    ui.horizontal(|ui| {
                        // On one line each: the cell gives them no width of its own to wrap to.
                        ui.style_mut().wrap_mode = Some(egui::TextWrapMode::Extend);
                        for (v, l) in options.iter().take(if stacked { 1 } else { 2 }) {
                            ui.radio_value(&mut *value, *v, *l);
                        }
                    });
                }
                Some(options) => {
                    let current = options.iter().find(|(v, _)| v == value).map_or("?", |(_, l)| *l);
                    egui::ComboBox::from_id_salt(key)
                        .width(ui.spacing().slider_width.min(220.0))
                        .selected_text(current)
                        .show_ui(ui, |ui| {
                            for (v, l) in options {
                                ui.selectable_value(value, *v, *l);
                            }
                        });
                }
                None => {
                    let (min, max, step, dec, log) = match meta {
                        Some(m) => (m.min, m.max, m.step, m.decimals, m.log),
                        None => {
                            let span = before.abs().max(1.0) * 2.0;
                            (-span, span, 0.0, 4, false)
                        }
                    };
                    ui.add(
                        egui::Slider::new(value, min..=max)
                            .step_by(step)
                            .logarithmic(log)
                            .smallest_positive(if step > 0.0 { step } else { 1e-6 })
                            .max_decimals(dec.max(2))
                            .clamping(egui::SliderClamping::Never),
                    );
                }
            }
            // A reason's volume plays its sound beside it, at that volume.
            if let Some(reason) = crate::ui_sound::Ui::of_key(key) {
                if play_button(ui, true, "").on_hover_text("Play it").clicked() {
                    crate::ui_sound::preview(reason);
                }
            }
            });
            if *value != before {
                // Changed by hand, unless brought back to what Reset gives.
                row.by_hand = !same(*value, row.reset);
                row.seen = *value;
            }
            if src.lockable.contains(key) {
                let locked = src.locked.contains(key);
                let icon = if locked { "🔒" } else { "🔓" };
                let r = ui.selectable_label(locked, icon).on_hover_text(if locked {
                    "Locked: the theme and the sequences leave this value alone"
                } else {
                    "Lock this value against the theme and the sequences"
                });
                if r.clicked() {
                    if locked {
                        src.locked.remove(key);
                    } else {
                        src.locked.insert(key);
                    }
                }
            } else {
                ui.label("");
            }
            let row = src.rows.get_mut(key).unwrap();
            let reset = ui
                .add_enabled(row.by_hand, egui::Button::new("↺").small())
                .on_hover_text(format!("Reset to {}", trim_number(row.reset)))
                .on_disabled_hover_text("Unchanged");
            if reset.clicked() {
                *settings.get_mut(key).unwrap() = row.reset;
                row.seen = row.reset;
                row.by_hand = false;
            }
            ui.end_row();
            if let Some(l) = live {
                ae_feedback(ui, key, l, ui.spacing().slider_width);
            }
            // A stacked pair's second choice, under the first.
            if let (true, Some(&(v, l))) = (stacked, meta.and_then(|m| m.options).and_then(|o| o.get(1))) {
                ui.label("");
                let value = settings.get_mut(key).unwrap();
                ui.horizontal(|ui| {
                    ui.style_mut().wrap_mode = Some(egui::TextWrapMode::Extend);
                    if ui.radio_value(value, v, l).changed() {
                        let row = src.rows.get_mut(key).unwrap();
                        row.by_hand = !same(v, row.reset);
                        row.seen = v;
                    }
                });
                ui.label("");
                ui.label("");
                ui.end_row();
            }
            // Buttons for the meta's presets, under the slider, as if dragged there.
            if let Some(presets) = meta.and_then(|m| m.presets) {
                ui.label("");
                ui.horizontal(|ui| {
                    for &p in presets {
                        if ui.small_button(trim_number(p)).clicked() {
                            *settings.get_mut(key).unwrap() = p;
                            let row = src.rows.get_mut(key).unwrap();
                            row.by_hand = !same(p, row.reset);
                            row.seen = p;
                        }
                    }
                });
                ui.end_row();
            }
        }
    });
    }
    });
    if *scroll_to == Some(section.section) {
        shown.header_response.scroll_to_me(Some(egui::Align::TOP));
        *scroll_to = None;
    }
}

/// A play button, `text` after its symbol: the XMB's own play symbol from the firmware (audioplayer_plugin.rco's
/// `tex_cp_play`), or a drawn ▶ without one. Alone, the symbol takes most of the button's height; beside text, a
/// little more than the text's.
fn play_button(ui: &mut egui::Ui, enabled: bool, text: &str) -> egui::Response {
    let height = ui.text_style_height(&egui::TextStyle::Button) * if text.is_empty() { 0.9 } else { 0.62 };
    let ppp = ui.ctx().pixels_per_point();
    let icon = crate::ui_sound::firmware().and_then(|assets| {
        let image = assets.play_icon.as_ref()?;
        let bounds = lit_bounds(image)?;
        let aspect = (bounds.2 - bounds.0) as f32 / (bounds.3 - bounds.1) as f32;
        // Made at the very pixels it is drawn at, so the GPU never shrinks it: 70 texels to a dozen alias.
        let (w, h) = (((height * aspect * ppp).round() as usize).max(1), ((height * ppp).round() as usize).max(1));
        let id = egui::Id::unique(format!("play symbol {:p} {w}x{h}", std::sync::Arc::as_ptr(&assets)));
        let ctx = ui.ctx().clone();
        let texture = ctx.data(|d| d.get_temp::<egui::TextureHandle>(id)).unwrap_or_else(|| {
            let t = ctx.load_texture("play symbol", resample(image, bounds, w, h), egui::TextureOptions::LINEAR);
            ctx.data_mut(|d| d.insert_temp(id, t.clone()));
            t
        });
        Some((texture, egui::vec2(w as f32, h as f32) / ppp))
    });
    match icon {
        Some((texture, size)) => {
            // Lit as the text is.
            let symbol = egui::Image::new(egui::load::SizedTexture::new(texture.id(), size)).tint(ui.visuals().text_color());
            let button = if text.is_empty() { egui::Button::image(symbol) } else { egui::Button::image_and_text(symbol, text) };
            ui.add_enabled(enabled, button)
        }
        None if text.is_empty() => {
            // ▶, drawn rather than set in type, so that it takes the size the firmware's would.
            let size = egui::vec2(height * 0.87, height);
            let response = ui.add_enabled(enabled, egui::Button::new("").min_size(size + 2.0 * ui.spacing().button_padding));
            let mut color = ui.style().interact(&response).text_color();
            if !enabled {
                color = color.gamma_multiply(0.5);
            }
            let r = egui::Rect::from_center_size(response.rect.center(), size);
            let points = vec![r.left_top(), egui::pos2(r.right(), r.center().y), r.left_bottom()];
            ui.painter().add(egui::Shape::convex_polygon(points, color, egui::Stroke::NONE));
            response
        }
        None => ui.add_enabled(enabled, egui::Button::new(format!("▶ {text}"))),
    }
}

/// The box around what of `image` shows: its pixels more than faintly opaque, as (x0, y0, x1, y1), the ends past.
fn lit_bounds(image: &nagare_scene::firmware::Image) -> Option<(usize, usize, usize, usize)> {
    let (w, h) = (image.width, image.height);
    let (mut x0, mut y0, mut x1, mut y1) = (w, h, 0, 0);
    for y in 0..h {
        for x in (0..w).filter(|&x| image.rgba[(y * w + x) * 4 + 3] > 8) {
            (x0, y0, x1, y1) = (x0.min(x), y0.min(y), x1.max(x + 1), y1.max(y + 1));
        }
    }
    (x1 > x0 && y1 > y0).then_some((x0, y0, x1, y1))
}

/// `bounds` of `image` taken to `w` × `h` by area: each pixel the mean of the source it covers, weighted by how much of
/// each source pixel it covers, its colour weighted by its alpha (premultiplied) so the clear margin brings in no grey.
fn resample(image: &nagare_scene::firmware::Image, bounds: (usize, usize, usize, usize), w: usize, h: usize) -> egui::ColorImage {
    let (x0, y0, x1, y1) = bounds;
    let (sx, sy) = ((x1 - x0) as f64 / w as f64, (y1 - y0) as f64 / h as f64);
    // The source pixels a span covers, with how much of each.
    let spans = |start: f64, step: f64| -> Vec<(usize, f64)> {
        let end = start + step;
        (start.floor() as usize..end.ceil() as usize).map(|i| (i, (end.min(i as f64 + 1.0) - start.max(i as f64)).max(0.0))).collect()
    };
    let mut pixels = Vec::with_capacity(w * h);
    for oy in 0..h {
        let rows = spans(y0 as f64 + oy as f64 * sy, sy);
        for ox in 0..w {
            let cols = spans(x0 as f64 + ox as f64 * sx, sx);
            let (mut sum, mut weight) = ([0.0f64; 4], 0.0);
            for &(y, wy) in &rows {
                for &(x, wx) in &cols {
                    let p = &image.rgba[(y.min(image.height - 1) * image.width + x.min(image.width - 1)) * 4..][..4];
                    let (a, k) = (p[3] as f64 / 255.0, wx * wy);
                    for c in 0..3 {
                        sum[c] += p[c] as f64 * a * k;
                    }
                    sum[3] += p[3] as f64 * k;
                    weight += k;
                }
            }
            let v = |c: usize| (sum[c] / weight.max(1e-9)).round().clamp(0.0, 255.0) as u8;
            pixels.push(egui::Color32::from_rgba_premultiplied(v(0), v(1), v(2), v(3)));
        }
    }
    egui::ColorImage::new([w, h], pixels)
}

/// A pulsing frame around a control for a few seconds: what a tab just switched on (tab_overlays).
fn glow(ui: &egui::Ui, highlight: Option<(std::time::Instant, u8)>, which: u8, rect: egui::Rect) {
    let Some((since, w)) = highlight else { return };
    let t = since.elapsed().as_secs_f32();
    if w != which || t > GLOW_SEC {
        return;
    }
    let a = (0.55 + 0.45 * (t * 7.0).sin()) * (1.0 - t / GLOW_SEC);
    ui.painter().rect_stroke(rect.expand(3.0), 4.0, egui::Stroke::new(2.0, AMBER.gamma_multiply(a)), egui::StrokeKind::Outside);
    ui.ctx().request_repaint();
}

/// What auto exposure is doing, under the knob it concerns, in the metering overlay's terms (metering.rs): a row of
/// the section's grid under the knob's - the target's bar and verdict, the boost in its limits, the band's histogram,
/// the deadband's hold, the long-term shift, the pull.
fn ae_feedback(ui: &mut egui::Ui, key: &str, l: &Live, width: f32) {
    use crate::metering;
    let (r, look) = (&l.reading, l.look);
    let mono = |s: String| RichText::new(s).weak().monospace().small();
    if key == "grainShutter" {
        ui.label("");
        ui.label(mono(format!("at {:.0} fps: {:+.2} stops over the base rate, the dark's grain x{:.2}", l.fps, l.stops, 2f32.powf(l.stops))));
        ui.label("");
        ui.label("");
        ui.end_row();
        return;
    }
    if !look.enabled {
        return;
    }
    let aimed = look.target - look.long_range * r.slow as f32;
    let what = if look.meter == 1 { "mean" } else { "peak" };
    let row = |ui: &mut egui::Ui, body: &mut dyn FnMut(&mut egui::Ui)| {
        ui.label("");
        ui.vertical(|ui| body(ui));
        ui.label("");
        ui.label("");
        ui.end_row();
    };
    match key {
        "aeMeanTarget" | "aeHighlightTarget" | "aeLuminanceTarget" => row(ui, &mut |ui| {
            ui.set_min_width(width);
            ui.set_max_width(width);
            match l.snapshot {
                Some(s) => metering::Metering::histogram(ui, look, s),
                None => {
                    ui.label(mono("waiting for a reading...".into()));
                }
            }
            target_bar(ui, width, look, r, l.snapshot);
            let text = match r.peak {
                Some(p) => format!("{what} {p:.3} · aiming at {aimed:.3} · {}", metering::verdict(r, look, aimed)),
                None => "measuring...".into(),
            };
            ui.label(mono(text));
        }),
        "aeMaxPull" => row(ui, &mut |ui| {
            boost_bar(ui, width, look, r);
            let b = r.boost as f32;
            let share = if b >= 0.0 { b / look.max_push.max(1e-3) } else { -b / look.max_pull.max(1e-3) };
            ui.label(mono(format!("boost {b:+.3}: {:.0} % of the {}", share * 100.0, if b >= 0.0 { "push" } else { "pull" })));
        }),
        "aeMeanDeadband" => row(ui, &mut |ui| {
            let text = match r.peak {
                Some(p) => {
                    let e = aimed - p as f32;
                    if e.abs() < look.deadband {
                        format!("the mean is {e:+.3} from the target: within the deadband, holding")
                    } else {
                        format!("the mean is {e:+.3} from the target: outside the deadband, moving")
                    }
                }
                None => "measuring...".into(),
            };
            ui.label(mono(text));
        }),
        "aeLongTermRange" => row(ui, &mut |ui| {
            ui.label(mono(format!("long-term stage {:+.2}: the target moved by {:+.3}, to {aimed:.3}", r.slow, aimed - look.target)));
        }),
        "aePullAbove" => row(ui, &mut |ui| {
            let text = match r.peak {
                Some(p) if (p as f32) >= look.pull_above => format!("peak {p:.3}: past the pull, pulling"),
                Some(p) => format!("peak {p:.3}: {:.3} under the pull", look.pull_above - p as f32),
                None => "measuring...".into(),
            };
            ui.label(mono(text));
        }),
        _ => {}
    }
}

/// The AE row's target knob wearing the meter's picture, small: the knob's scale along the rail in the overlay's false
/// colour, the band the average is taken over shaded, the target and the reading as ticks, and the handle drawn again
/// over it all.
fn knob_strip(ui: &egui::Ui, slider: &egui::Response, k: &AeKnob, l: &Live) {
    use egui::{Pos2, Rect, Stroke};
    let (look, r) = (l.look, &l.reading);
    if !look.enabled {
        return;
    }
    // The slider's response spans its value box too: the rail is the slider's width at the left, as tall as egui's
    // body text or its interact height, whichever is more.
    let thickness = ui.text_style_height(&egui::TextStyle::Body).max(ui.spacing().interact_size.y);
    let rect = Rect::from_center_size(Pos2::new(slider.rect.left() + ui.spacing().slider_width / 2.0, slider.rect.center().y), egui::vec2(ui.spacing().slider_width, thickness));
    // egui's slider: the handle's radius is the height over 2.5, and the rail runs between the handle's end places.
    let radius = rect.height() / 2.5;
    let (x0, x1) = (rect.left() + radius, rect.right() - radius);
    let x_of = |v: f64| x0 + (((v - k.min) / (k.max - k.min)).clamp(0.0, 1.0) as f32) * (x1 - x0);
    let half = (ui.spacing().slider_rail_height / 2.0).max(1.5);
    let rail = Rect::from_min_max(Pos2::new(rect.left(), rect.center().y - half), Pos2::new(rect.right(), rect.center().y + half));
    let p = ui.painter();
    let steps = 40;
    for i in 0..steps {
        let v0 = k.min + (k.max - k.min) * i as f64 / steps as f64;
        let v1 = k.min + (k.max - k.min) * (i + 1) as f64 / steps as f64;
        let c = crate::metering::false_colour(((v0 + v1) * 0.5) as f32, look).gamma_multiply(0.7);
        p.rect_filled(Rect::from_min_max(Pos2::new(x_of(v0), rail.top()), Pos2::new(x_of(v1), rail.bottom())), 0.0, c);
    }
    if look.meter == 1 {
        if let Some(s) = l.snapshot.filter(|s| !s.blocks_mean.is_empty()) {
            let mut sorted: Vec<f32> = s.blocks_mean.iter().map(|&v| crate::metering::encode(v)).collect();
            sorted.sort_by(|a, b| a.total_cmp(b));
            let at = |share: f32| sorted[((share * (sorted.len() - 1) as f32).round() as usize).min(sorted.len() - 1)] as f64;
            p.rect_filled(Rect::from_min_max(Pos2::new(x_of(at(look.mean_low)), rail.top() - 1.0), Pos2::new(x_of(at(look.mean_high)), rail.bottom() + 1.0)), 0.0, Color32::from_white_alpha(70));
        }
    }
    let aimed = k.value - (look.long_range * r.slow as f32) as f64;
    let tick = |v: f64, c: Color32| p.line_segment([Pos2::new(x_of(v), rect.top() + 2.0), Pos2::new(x_of(v), rect.bottom() - 2.0)], Stroke::new(2.0, c));
    tick(aimed, Color32::from_rgb(140, 230, 140));
    if let Some(m) = r.peak {
        tick(m, Color32::from_rgb(255, 200, 110));
    }
    let visuals = ui.style().interact(slider);
    p.circle(Pos2::new(x_of(k.value), rect.center().y), radius + visuals.expansion, visuals.bg_fill, visuals.fg_stroke);
}

/// A bar of the display's scale, 0 to the range, in the overlay's false colour against the target: the band the
/// average is taken over (from the snapshot) and the deadband about the target under Average, the pull under
/// Highlights, the target's mark (green) and the metered mark (amber).
fn target_bar(ui: &mut egui::Ui, width: f32, look: &crate::metering::Look, r: &crate::auto_exposure::Reading, s: Option<&crate::metering::Snapshot>) {
    use egui::{Pos2, Rect, Stroke};
    let (rect, _) = ui.allocate_exact_size(egui::vec2(width, 16.0), egui::Sense::hover());
    let p = ui.painter_at(rect);
    p.rect_filled(rect, 2.0, Color32::from_black_alpha(120));
    let range = look.range.max(1.0);
    let x = |v: f32| rect.left() + (v / range).clamp(0.0, 1.0) * rect.width();
    let steps = 48;
    for i in 0..steps {
        let (v0, v1) = (i as f32 / steps as f32 * range, (i + 1) as f32 / steps as f32 * range);
        let c = crate::metering::false_colour((v0 + v1) * 0.5, look).gamma_multiply(0.55);
        p.rect_filled(Rect::from_min_max(Pos2::new(x(v0), rect.bottom() - 5.0), Pos2::new(x(v1), rect.bottom() - 1.0)), 0.0, c);
    }
    let aimed = look.target - look.long_range * r.slow as f32;
    let band = |a: f32, b: f32, c: Color32| p.rect_filled(Rect::from_min_max(Pos2::new(x(a), rect.top() + 1.0), Pos2::new(x(b), rect.bottom() - 6.0)), 0.0, c);
    if look.meter == 1 {
        if let Some(s) = s.filter(|s| !s.blocks_mean.is_empty()) {
            let mut sorted: Vec<f32> = s.blocks_mean.iter().map(|&v| crate::metering::encode(v)).collect();
            sorted.sort_by(|a, b| a.total_cmp(b));
            let at = |share: f32| sorted[((share * (sorted.len() - 1) as f32).round() as usize).min(sorted.len() - 1)];
            band(at(look.mean_low), at(look.mean_high), Color32::from_white_alpha(36));
        }
        band(aimed - look.deadband, aimed + look.deadband, Color32::from_rgba_unmultiplied(140, 230, 140, 50));
    }
    let line = |v: f32, c: Color32, w: f32| p.line_segment([Pos2::new(x(v), rect.top() + 1.0), Pos2::new(x(v), rect.bottom() - 1.0)], Stroke::new(w, c));
    if look.meter == 0 {
        line(look.pull_above, Color32::from_rgb(255, 120, 110), 1.0);
    }
    line(aimed, Color32::from_rgb(140, 230, 140), 2.0);
    if let Some(m) = r.peak {
        line(m as f32, Color32::from_rgb(255, 200, 110), 2.0);
    }
}

/// The boost within its limits, -aeMaxPull to +aeMaxPush: 0 marked, the boost filled from it, green a push, red a pull.
fn boost_bar(ui: &mut egui::Ui, width: f32, look: &crate::metering::Look, r: &crate::auto_exposure::Reading) {
    use egui::{Pos2, Rect, Stroke};
    let (rect, _) = ui.allocate_exact_size(egui::vec2(width, 12.0), egui::Sense::hover());
    let p = ui.painter_at(rect);
    p.rect_filled(rect, 2.0, Color32::from_black_alpha(120));
    let span = (look.max_push + look.max_pull).max(1e-3);
    let x = |v: f32| rect.left() + ((v + look.max_pull) / span).clamp(0.0, 1.0) * rect.width();
    let b = r.boost as f32;
    let (x0, x1) = (x(0.0), x(b));
    let colour = if b >= 0.0 { Color32::from_rgb(140, 230, 140) } else { Color32::from_rgb(255, 120, 110) };
    p.rect_filled(Rect::from_min_max(Pos2::new(x0.min(x1), rect.top() + 2.0), Pos2::new(x0.max(x1), rect.bottom() - 2.0)), 0.0, colour.gamma_multiply(0.8));
    p.line_segment([Pos2::new(x0, rect.top() + 1.0), Pos2::new(x0, rect.bottom() - 1.0)], Stroke::new(1.0, Color32::from_white_alpha(160)));
}

/// Season Pass's months: a swatch of each month's backdrop - its day's texture over its night's, as the fits in
/// `months.rs` give them - with its name under it, a toggle kept in seasonPassMonths as bits, January the lowest (at
/// least one stays); the one showing glowing white as it breathes, a play mark on it; and what the tour is doing, a line
/// under them.
#[allow(clippy::too_many_arguments)]
fn season_months(
    ui: &mut egui::Ui,
    ctx: &egui::Context,
    swatches: &mut Option<(Vec<egui::TextureHandle>, u64)>,
    surface: u64,
    src: &mut Source,
    native: &mut NativeSettings,
    status: &str,
    showing: Option<u32>,
) {
    const NAMES: [&str; 12] = ["Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec"];
    const SIZE: [usize; 2] = [44, 30];
    if swatches.as_ref().is_none_or(|(_, s)| *s != surface) {
        let made = (0..12).map(|m| ctx.load_texture(format!("season-{m}"), month_swatch(m, SIZE), egui::TextureOptions::LINEAR)).collect();
        *swatches = Some((made, surface));
    }
    let Some((textures, _)) = swatches.as_ref() else { return };
    let mask = native.season_pass_months.round().clamp(0.0, 4095.0) as u32;
    ui.add_space(4.0);
    // Two rows of six: January to June, then July to December.
    for half in 0..2 {
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing = egui::vec2(6.0, 6.0);
        for (i, name) in NAMES.iter().enumerate().skip(half * 6).take(6) {
            let on = mask & (1 << i) != 0;
            let clicked = ui
                .vertical(|ui| {
                    let tint = if on { Color32::WHITE } else { Color32::from_white_alpha(60) };
                    let image = egui::Image::new(&textures[i]).fit_to_exact_size(egui::vec2(SIZE[0] as f32, SIZE[1] as f32)).tint(tint).corner_radius(4.0);
                    // The month showing glows, behind its swatch: a place kept for it before the swatch is drawn.
                    let glow = (showing == Some(i as u32 + 1)).then(|| ui.painter().add(egui::Shape::Noop));
                    let swatch = ui.add(image.sense(egui::Sense::click())).on_hover_text(format!("{}: the day's backdrop over the night's. Click to {} the tour", month_name(name), if on { "leave it out of" } else { "take it into" }));
                    if let Some(glow) = glow {
                        // Breathing: the glow comes up over a second and dies down over the next.
                        let breath = (0.5 - 0.5 * (ui.input(|i| i.time) * std::f64::consts::PI).cos()) as f32;
                        let shadow = egui::epaint::Shadow { offset: [0, 0], blur: 12, spread: 2, color: Color32::from_white_alpha((255.0 * breath) as u8) };
                        ui.painter().set(glow, shadow.as_shape(swatch.rect, 4.0));
                        // A play mark in its middle, outlined to read on the pale months too.
                        let c = swatch.rect.center();
                        let s = 7.0;
                        let play = vec![c + egui::vec2(-0.45 * s, -0.6 * s), c + egui::vec2(0.65 * s, 0.0), c + egui::vec2(-0.45 * s, 0.6 * s)];
                        ui.painter().add(egui::Shape::convex_polygon(play, Color32::from_white_alpha(235), egui::Stroke::new(1.0, Color32::from_black_alpha(150))));
                        ui.ctx().request_repaint();
                    }
                    let label = ui.selectable_label(on, RichText::new(*name).small());
                    swatch.clicked() || label.clicked()
                })
                .inner;
            if clicked {
                let next = mask ^ (1 << i);
                if next != 0 {
                    src.set("seasonPassMonths", next as f64, native);
                }
            }
        }
    });
    }
    ui.horizontal(|ui| {
        if ui.small_button("All").on_hover_text("Every month into the tour").clicked() {
            src.set("seasonPassMonths", 4095.0, native);
        }
        if !status.is_empty() {
            ui.add(egui::Label::new(RichText::new(status).weak().small()).wrap());
        }
    });
}

/// A month's short name in full, as the status line has it.
fn month_name(short: &str) -> &'static str {
    const FULL: [&str; 12] =
        ["January", "February", "March", "April", "May", "June", "July", "August", "September", "October", "November", "December"];
    const SHORT: [&str; 12] = ["Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec"];
    SHORT.iter().position(|s| *s == short).map_or("", |i| FULL[i])
}

/// Month `m`'s swatch (January 0): its day texture's fit over the top two thirds, its night's under it, as the fits
/// give them across (u) and down (v).
fn month_swatch(m: usize, [w, h]: [usize; 2]) -> egui::ColorImage {
    let eval = |fit: &[[f64; 10]; 3], u: f64, v: f64| -> [u8; 3] {
        let terms = [1.0, u, v, u * v, u * u, v * v, u * u * u, v * v * v, u * u * v, u * v * v];
        std::array::from_fn(|c| (fit[c].iter().zip(terms).map(|(a, t)| a * t).sum::<f64>().clamp(0.0, 1.0) * 255.0).round() as u8)
    };
    let split = h * 2 / 3;
    let mut pixels = Vec::with_capacity(w * h);
    for y in 0..h {
        for x in 0..w {
            let u = (x as f64 + 0.5) / w as f64;
            let (fit, v) = if y < split {
                (&crate::months::DAY[m], (y as f64 + 0.5) / split as f64)
            } else {
                (&crate::months::NIGHT[m], (y - split) as f64 / (h - split) as f64)
            };
            let [r, g, b] = eval(fit, u, v);
            pixels.push(Color32::from_rgb(r, g, b));
        }
    }
    egui::ColorImage { size: [w, h], pixels, source_size: egui::vec2(w as f32, h as f32) }
}

/// The frame caps the panel suggests: the display's refresh rate divided by 2, 3, 4 and 8, those of 24 and up - each
/// kept by the display, every frame the same length, and none as high as the rate itself; 30 and 60 where the rate is
/// not known.
fn fps_presets(hz: Option<f64>) -> Vec<f64> {
    let Some(hz) = hz.filter(|h| *h >= 48.0) else { return vec![30.0, 60.0] };
    let hz = (hz * 10.0).round() / 10.0;
    let mut v: Vec<f64> = [8.0, 4.0, 3.0, 2.0].iter().map(|k| (hz / k * 10.0).round() / 10.0).filter(|f| *f >= 24.0).collect();
    v.dedup();
    v
}

/// A value as Reset's tooltip shows it: no trailing zeros.
fn trim_number(v: f64) -> String {
    let s = format!("{v:.6}");
    s.trim_end_matches('0').trim_end_matches('.').to_string()
}

/// The tabs' font, in Windows' fonts folder: Segoe UI Semibold.
const TAB_FONT: &str = "seguisb.ttf";

/// What egui fills a chosen button, a selectable label or selected text with - an odd grey no other shape is filled
/// with, so that `text_shadows` finds them and paints the PSP's highlight over them instead: a pale bar, lighter at
/// its top, with a fine light edge, its corners square.
const SELECTION: Color32 = Color32::from_rgba_premultiplied(91, 93, 98, 97);

/// The PSP's highlight over `rect`.
fn psp_highlight(rect: egui::Rect) -> egui::Shape {
    let mut mesh = egui::Mesh::default();
    let (top, bottom) = (Color32::from_white_alpha(118), Color32::from_white_alpha(78));
    for (pos, colour) in [(rect.left_top(), top), (rect.right_top(), top), (rect.right_bottom(), bottom), (rect.left_bottom(), bottom)] {
        mesh.colored_vertex(pos, colour);
    }
    mesh.add_triangle(0, 1, 2);
    mesh.add_triangle(0, 2, 3);
    let edge = egui::Stroke::new(1.0_f32, Color32::from_white_alpha(150));
    let shine = egui::Stroke::new(1.0_f32, Color32::from_white_alpha(210));
    egui::Shape::Vec(vec![
        egui::Shape::mesh(mesh),
        egui::Shape::rect_stroke(rect, 0.0, edge, egui::StrokeKind::Inside),
        egui::Shape::line_segment([rect.left_top() + egui::vec2(1.0, 0.5), rect.right_top() + egui::vec2(-1.0, 0.5)], shine),
    ])
}

/// The panel's look, for whichever context draws it: dark, roomier than egui's own, its buttons square as the PSP's,
/// at the Panel tab's size.
fn style(ctx: &egui::Context, scale: f64) {
    let zoom = scale.clamp(0.5, 3.0) as f32;
    if (ctx.zoom_factor() - zoom).abs() > 1e-3 {
        ctx.set_zoom_factor(zoom);
    }
    // Rodin, the firmware's, for all but the monospace while its fonts are on; egui's own otherwise.
    let family = nagare_scene::firmware::font_family(ctx, nagare_scene::firmware::Weight::Regular).unwrap_or(egui::FontFamily::Proportional);
    ctx.global_style_mut(|s| {
        for style in [egui::TextStyle::Small, egui::TextStyle::Body, egui::TextStyle::Button, egui::TextStyle::Heading] {
            if let Some(font) = s.text_styles.get_mut(&style) {
                font.family = family.clone();
            }
        }
        s.spacing.item_spacing = egui::vec2(8.0, 6.0);
        s.spacing.button_padding = egui::vec2(8.0, 3.0);
        s.spacing.interact_size.y = 22.0;
        let v = &mut s.visuals;
        v.window_corner_radius = egui::CornerRadius::same(12);
        v.menu_corner_radius = egui::CornerRadius::same(8);
        v.window_stroke = egui::Stroke::new(1.0_f32, Color32::from_white_alpha(28));
        v.striped = true;
        v.faint_bg_color = Color32::from_white_alpha(6);
        v.extreme_bg_color = Color32::from_black_alpha(90);
        for w in [&mut v.widgets.inactive, &mut v.widgets.hovered, &mut v.widgets.active, &mut v.widgets.open] {
            w.corner_radius = egui::CornerRadius::ZERO;
        }
        v.widgets.inactive.weak_bg_fill = Color32::from_white_alpha(14);
        v.widgets.inactive.bg_fill = Color32::from_white_alpha(18);
        // Hovered, a fine light edge; pressed, paler; chosen, the PSP's highlight (SELECTION), its words white.
        v.widgets.hovered.weak_bg_fill = Color32::from_white_alpha(26);
        v.widgets.hovered.bg_fill = Color32::from_white_alpha(30);
        v.widgets.hovered.bg_stroke = egui::Stroke::new(1.0_f32, Color32::from_white_alpha(70));
        v.widgets.active.weak_bg_fill = Color32::from_white_alpha(56);
        v.widgets.active.bg_fill = Color32::from_white_alpha(60);
        v.widgets.active.bg_stroke = egui::Stroke::new(1.0_f32, Color32::from_white_alpha(120));
        v.selection.bg_fill = SELECTION;
        v.selection.stroke = egui::Stroke::new(1.0_f32, Color32::WHITE);
        v.widgets.noninteractive.bg_stroke = egui::Stroke::new(1.0_f32, Color32::from_white_alpha(22));
        // Whiter text than egui's dark theme, which the shadows keep legible over a light backdrop.
        v.widgets.noninteractive.fg_stroke.color = Color32::from_gray(215);
        v.widgets.inactive.fg_stroke.color = Color32::from_gray(230);
        v.widgets.hovered.fg_stroke.color = Color32::from_gray(250);
    });
}

// The text's shadow: how far below it lies, in points, and how dark it is.
const SHADOW_OFFSET: f32 = 1.0;
const SHADOW_ALPHA: f32 = 0.55;

/// Lays a soft dark copy of every text the panel drew just below it, as a drop shadow: egui has none, so the shapes
/// the pass painted are rewritten, each text into the shadow and the text over it - and each chosen thing's fill into
/// the PSP's highlight (`psp_highlight`). The perf overlay has a context of
/// its own, which this never touches.
fn text_shadows(ctx: &egui::Context) {
    fn shadowed(shape: &mut egui::Shape) {
        match shape {
            egui::Shape::Text(text) => {
                let mut shadow = text.clone();
                shadow.pos.y += SHADOW_OFFSET;
                shadow.pos.x += SHADOW_OFFSET * 0.5;
                shadow.underline = egui::Stroke::NONE;
                shadow.override_text_color = Some(Color32::from_black_alpha((SHADOW_ALPHA * 255.0) as u8));
                let text = std::mem::replace(shape, egui::Shape::Noop);
                *shape = egui::Shape::Vec(vec![egui::Shape::Text(shadow), text]);
            }
            egui::Shape::Rect(rect) if rect.fill == SELECTION => *shape = psp_highlight(rect.rect),
            egui::Shape::Vec(shapes) => shapes.iter_mut().for_each(shadowed),
            _ => {}
        }
    }
    let layers: Vec<egui::LayerId> = ctx.memory(|m| m.layer_ids().collect());
    ctx.graphics_mut(|g| {
        for layer in layers {
            if let Some(list) = g.get_mut(layer) {
                for i in 0..list.next_idx().0 {
                    list.mutate_shape(egui::layers::ShapeIdx(i), |c| shadowed(&mut c.shape));
                }
            }
        }
    });
}

/// Lines of a readout, weak and small.
fn readout<'a>(ui: &mut egui::Ui, lines: impl Iterator<Item = &'a String>) {
    for line in lines {
        ui.add(egui::Label::new(RichText::new(line).weak().small()).wrap());
    }
}

/// Under the conditions: the programs to look for, and what the app is doing now, with the GPU's memory.
fn neighbour_extras(ui: &mut egui::Ui, header: &mut Header) {
    readout(ui, header.resources.iter().take_while(|l| !l.starts_with("CPU:")));
    // The process watches, a section each: while a program on a list runs, whether or not it shows a window, its
    // action holds.
    let watches = [
        ("Process watch (limitFps)", "the frame rate is held to limitFps"),
        ("Process watch (stopTransition)", "the scene stops through stopTransition"),
        ("Process watch (stopTransitionUrgent)", "the scene stops through stopTransitionUrgent"),
    ];
    for (((title, action), text), running) in watches.iter().zip(header.processes.iter_mut()).zip(header.process_running) {
        ui.add_space(4.0);
        let heading = RichText::new(*title).size(15.0).strong();
        egui::CollapsingHeader::new(heading).id_salt(*title).default_open(true).show(ui, |ui| {
            ui.label("Programs").on_hover_text(format!(
                "While any of these programs runs, {action}. By their file's name, separated by commas or lines; a name without an extension is taken as .exe, and case does not matter. Of several conditions at once, the strongest action wins.\nWindows only"
            ));
            ui.add(
                egui::TextEdit::multiline(text)
                    .hint_text("crysis.exe, blender.exe, calc.exe, rpcs3.exe, shadps4.exe, etc...")
                    .desired_rows(2)
                    .desired_width(f32::INFINITY),
            );
            // What it does now; a stop waits while the settings are open, the scene only limited so they can be used.
            if !running.is_empty() {
                let stops = !title.ends_with("(limitFps)");
                let now = if stops { "the scene stops once the settings are closed (while they are open, it is only limited, so that they can be used)" } else { "the frame rate is held to limitFps" };
                ui.add(egui::Label::new(RichText::new(format!("{} running: {now}", running.join(", "))).color(AMBER).small()).wrap());
            }
        });
    }
}
