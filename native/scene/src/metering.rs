//! The metering overlay: auto exposure's logic laid over the frame, as a camera's meter shows its own. Apart from
//! the perf overlay in what it shows and in its switch, drawn through the same egui context (`perf.rs`), so both can
//! be on at once.
//!
//! What it shows is exactly what `auto_exposure.rs` works on, read back from its stages at a few times a second:
//!
//! - the **zones**, AE's cells over the whole frame, each tinted by its brightest pixel in a false colour against
//!   the target (blue below it, green at it, amber between the target and the pull, red where the highlights clip),
//!   the cells that make the quantile (at or above the peak AE settled on) outlined, and each cell's value in it
//!   where it fits, in nits under HDR;
//! - a **histogram** of what AE metered: the brightest pixel of each 8-pixel block, filled, and each block's mean,
//!   as a line, over the display's range, with the target, the pull, the peak, the paper white and the display's
//!   peak marked, and the axis in nits under HDR;
//! - a **readout** of the controller: the peak and which quantile of how many zones it is, the target and what the
//!   long-term stage moved it by, the boost against its limits, the phase AE is in (off at the start, building up,
//!   pushing, holding, giving a push back, pulling, at a limit);
//! - a **strip** of the last half minute: the boost and the peak over time, with the target, so that the push's
//!   slowness and the pull's speed can be seen.
//!
//! The snapshot's values are over the paper white: 1 is the console's white, and under HDR they run up to the
//! display's peak over it (`hdr.rs`).

use std::collections::VecDeque;

use egui::{Align2, Color32, FontId, Pos2, Rect, Stroke, StrokeKind};

use crate::auto_exposure::Reading;

/// What auto exposure saw, read back from its stages: the zones, each the brightest pixel in it, and the 8-pixel
/// blocks, each its brightest pixel and its mean, all over the paper white.
#[derive(Clone, Debug, Default)]
pub struct Snapshot {
    pub cells: Vec<f32>,
    /// Each cell's mean of the linear light.
    pub cells_mean: Vec<f32>,
    pub cells_w: usize,
    pub cells_h: usize,
    pub blocks_max: Vec<f32>,
    pub blocks_mean: Vec<f32>,
    pub blocks_w: usize,
    pub blocks_h: usize,
    /// A cell's side in the metered frame's pixels, and that frame's size: the last column and row of cells are what
    /// is left over.
    pub cell_px: u32,
    pub screen: [u32; 2],
    pub reading: Reading,
}

/// The knobs as AE ran them this frame, and the frame's HDR, for the overlay to read its snapshot against.
#[derive(Clone, Debug, PartialEq)]
pub struct Look {
    pub enabled: bool,
    /// The target the controller aimed at (under HDR, the brightness applied), and the settings' own.
    pub target: f32,
    pub base_target: f32,
    /// Where a pull begins, over the paper white (the setting times the range).
    pub pull_above: f32,
    pub quantile: f32,
    pub max_push: f32,
    pub max_pull: f32,
    pub long_range: f32,
    /// How far over the paper white the frame may reach, in the encoded scale AE meters in (`Hdr::top`): 1 in SDR.
    pub range: f32,
    /// The paper white and the display's peak in nits, under HDR or its preview.
    pub nits: Option<(f32, f32)>,
    /// What a pixel is metered as (aeMetering), as the readout names it.
    pub metric: &'static str,
    pub zones_across: f32,
    /// The start's phase, if AE is not yet at full speed: what the overlay says instead of a verdict.
    pub phase: Option<String>,
    /// The meter: 0 the highlights', 1 the average's, with the average's band of the histogram (shares from the
    /// darkest), its centre weight and its deadband.
    pub meter: i32,
    pub mean_low: f32,
    pub mean_high: f32,
    pub centre_weight: f32,
    pub deadband: f32,
}

/// The display's encoded value of a linear light, as the meters report it.
pub fn encode(lin: f32) -> f32 {
    lin.max(0.0).powf(1.0 / 2.2)
}

/// The centre weight of a place in the frame, 0 to 1 across each way, as the histogram's points carry it.
fn centre_weight(x: f32, y: f32, weight: f32) -> f32 {
    let (cx, cy) = (x - 0.5, y - 0.5);
    let d2 = (cx * cx + cy * cy) * 4.0;
    1.0 + ((-d2 * 1.5).exp() - 1.0) * weight
}

/// The overlay's state: on or off, the last snapshot, and the last half minute of readings.
#[derive(Default)]
pub struct Metering {
    pub on: bool,
    pub snapshot: Option<Snapshot>,
    /// (seconds, boost, peak) at each reading.
    history: VecDeque<(f64, f32, Option<f32>)>,
    /// The panel's height as last laid out, to place it above the frame's bottom edge.
    panel_height: std::cell::Cell<f32>,
}

const HISTORY_SEC: f64 = 30.0;
/// How often the overlay reads the stages back while it is on: ten times a second.
pub const READOUT_SEC: f64 = 0.1;
const BINS: usize = 64;

impl Metering {
    pub fn new(on: bool) -> Self {
        Metering { on, ..Default::default() }
    }

    /// Takes a snapshot read back this frame, at `now` seconds.
    pub fn take(&mut self, now: f64, snapshot: Snapshot) {
        let r = &snapshot.reading;
        if self.history.back().is_none_or(|h| now - h.0 >= 0.05) {
            self.history.push_back((now, r.boost as f32, r.peak.map(|p| p as f32)));
        }
        while self.history.front().is_some_and(|h| now - h.0 > HISTORY_SEC) {
            self.history.pop_front();
        }
        self.snapshot = Some(snapshot);
    }

    /// Lays the overlay out over a frame `width` x `height` points, the panel kept clear of `inset` at the frame's
    /// left, top, right and bottom (the taskbar, in wallpaper mode).
    pub fn ui(&self, ctx: &egui::Context, width: f32, height: f32, inset: [f32; 4], look: &Look) {
        let Some(s) = &self.snapshot else {
            self.panel(ctx, height, inset, look, None);
            return;
        };
        self.zones(ctx, width, height, look, s);
        self.panel(ctx, height, inset, look, Some(s));
    }

    /// The zones over the frame.
    fn zones(&self, ctx: &egui::Context, width: f32, height: f32, look: &Look, s: &Snapshot) {
        if s.cells_w == 0 || s.cells_h == 0 || s.cells.len() < s.cells_w * s.cells_h {
            return;
        }
        let painter = ctx.layer_painter(egui::LayerId::new(egui::Order::Background, egui::Id::unique("metering zones")));
        let peak = s.reading.peak.map(|p| p as f32);
        // Counted as AE counts: on its 255 levels over the range, which the peak is one of.
        let level = |v: f32| (v / look.range.max(1.0) * 255.0).round();
        // The cells are squares of cell_px in the metered frame, the last column and row what is left over; the frame
        // is scaled onto the overlay's points.
        let (sx, sy) = (width / s.screen[0].max(1) as f32, height / s.screen[1].max(1) as f32);
        let cell = s.cell_px.max(1) as f32;
        let font = FontId::monospace((cell * sx * 0.16).clamp(8.0, 14.0));
        let show_text = cell * sx >= 44.0 && cell * sy >= 20.0;
        let average = look.meter == 1 && s.cells_mean.len() >= s.cells_w * s.cells_h;
        for iy in 0..s.cells_h {
            for ix in 0..s.cells_w {
                let i = iy * s.cells_w + ix;
                // The highlights meter reads each cell's peak; the average's, its mean, shown encoded, and weighted
                // by the centre as the histogram weighs it.
                let v = if average { encode(s.cells_mean[i]) } else { s.cells[i] };
                let (x0, y0) = (ix as f32 * cell, iy as f32 * cell);
                let (cw, ch) = (cell.min(s.screen[0] as f32 - x0).max(0.0) * sx, cell.min(s.screen[1] as f32 - y0).max(0.0) * sy);
                let rect = Rect::from_min_size(Pos2::new(x0 * sx, y0 * sy), egui::vec2(cw, ch));
                let colour = false_colour(v, look);
                let weight = if average { centre_weight((x0 + cell * 0.5) / s.screen[0] as f32, (y0 + cell * 0.5) / s.screen[1] as f32, look.centre_weight) } else { 1.0 };
                // The tint in a patch at the cell's centre, a fifth of its size, so that the picture shows around it.
                let patch = Rect::from_center_size(rect.center(), rect.size() * 0.2);
                painter.rect_filled(patch, 3.0, colour.gamma_multiply(0.45 * (0.3 + 0.7 * weight)));
                let counted = !average && peak.is_some_and(|p| level(v) >= level(p));
                let stroke = if counted { Stroke::new(2.0, colour) } else { Stroke::new(1.0, Color32::from_white_alpha(40)) };
                painter.rect_stroke(rect.shrink(if counted { 1.0 } else { 0.5 }), 0.0, stroke, StrokeKind::Inside);
                if show_text {
                    let text = value_text(v, look);
                    painter.text(rect.left_top() + egui::vec2(4.0, 3.0), Align2::LEFT_TOP, text, font.clone(), Color32::from_white_alpha(if counted { 240 } else { 170 }));
                }
            }
        }
    }

    /// The panel at the bottom left: the readout, the histogram, the strip.
    fn panel(&self, ctx: &egui::Context, height: f32, inset: [f32; 4], look: &Look, s: Option<&Snapshot>) {
        // Placed by hand above the bottom edge and the taskbar, at the height it had last frame: an anchored area would
        // need egui to remember its size, which a fresh id each frame denies it.
        let y = (height - inset[3] - self.panel_height.get() - 12.0).max(12.0 + inset[1]);
        egui::Area::new(egui::Id::unique("metering panel")).fixed_pos(Pos2::new(12.0 + inset[0], y)).constrain(false).order(egui::Order::Foreground).show(ctx, |ui| {
            let frame = egui::Frame::new().fill(Color32::from_black_alpha(190)).corner_radius(4.0).inner_margin(egui::Margin::same(8)).show(ui, |ui| {
                ui.set_width(520.0);
                let mono = |t: String, c: Color32| egui::RichText::new(t).monospace().size(11.0).color(c);
                ui.label(egui::RichText::new("Metering").strong().size(13.0).color(Color32::from_gray(230)));
                if !look.enabled {
                    ui.label(mono("auto exposure is off".into(), Color32::from_gray(170)));
                }
                let Some(s) = s else {
                    ui.label(mono("waiting for a reading...".into(), Color32::from_gray(170)));
                    return;
                };
                let r = &s.reading;
                let zones = s.cells_w * s.cells_h;
                let in_nits = |v: f32| match look.nits {
                    Some((white, _)) => format!("{:.0} nits", v.max(0.0).powf(2.2) * white),
                    None => format!("{v:.3}"),
                };
                match r.peak {
                    Some(p) if look.meter == 1 => {
                        let p = p as f32;
                        ui.label(mono(format!("mean {:.3} ({}, linear {:.3}): the log-mean of {} blocks' means between the {:.0}th and {:.0}th percentiles, centre weight {:.2}, {}", p, in_nits(p), p.powf(2.2), s.blocks_w * s.blocks_h, look.mean_low * 100.0, look.mean_high * 100.0, look.centre_weight, look.metric), Color32::from_gray(220)));
                    }
                    Some(p) => {
                        let p = p as f32;
                        let level = |v: f32| (v / look.range.max(1.0) * 255.0).round();
                        let counted = s.cells.iter().filter(|&&v| level(v) >= level(p)).count();
                        ui.label(mono(format!("peak {:.3} ({}): the {:.0}th percentile of {} zones ({} at or above), {} x {}, {}", p, in_nits(p), look.quantile * 100.0, zones, counted, s.cells_w, s.cells_h, look.metric), Color32::from_gray(220)));
                    }
                    None => {
                        ui.label(mono("no reading yet".into(), Color32::from_gray(170)));
                    }
                }
                let shift = -look.long_range * r.slow as f32;
                let aimed = look.target + shift;
                let tail = if look.meter == 1 { format!("deadband {:.3}", look.deadband) } else { format!("pull above {:.3}", look.pull_above) };
                ui.label(mono(format!("target {:.3} ({}){} · long-term {:+.2} → aiming at {:.3} · {tail}", look.target, in_nits(look.target), if (look.target - look.base_target).abs() > 1e-6 { format!(" = {:.2} x {:.0}% HDR", look.base_target, look.target / look.base_target * 100.0) } else { String::new() }, r.slow, aimed), Color32::from_gray(200)));
                let boost = r.boost as f32;
                let phase = match &look.phase {
                    Some(p) => p.clone(),
                    None => verdict(r, look, aimed),
                };
                let colour = match phase.as_str() {
                    p if p.starts_with("pushing") => Color32::from_rgb(120, 200, 255),
                    p if p.starts_with("pulling") => Color32::from_rgb(255, 120, 110),
                    p if p.starts_with("giving") => Color32::from_rgb(255, 200, 110),
                    p if p.starts_with("holding") => Color32::from_rgb(140, 230, 140),
                    _ => Color32::from_gray(190),
                };
                ui.label(mono(format!("boost {boost:+.3} of -{:.2}..+{:.2} · {phase}", look.max_pull, look.max_push), colour));
                if let Some((white, peak)) = look.nits {
                    ui.label(mono(format!("HDR: paper white {white:.0} nits, peak {peak:.0} nits = {:.2} x white", peak / white.max(1.0)), Color32::from_rgb(220, 190, 120)));
                }
                ui.add_space(4.0);
                Self::histogram(ui, look, s);
                ui.add_space(4.0);
                self.strip(ui, look);
            });
            self.panel_height.set(frame.response.rect.height());
        });
    }

    /// The histogram of what AE metered: the blocks' peaks, filled, and their means, as a line, over the range.
    /// The histogram of the blocks' peaks and means, with the marks, as wide as `ui` is: the overlay's, and the
    /// panel's under the band's knobs.
    pub fn histogram(ui: &mut egui::Ui, look: &Look, s: &Snapshot) {
        let (w, h) = (ui.available_width(), 84.0);
        let (rect, _) = ui.allocate_exact_size(egui::vec2(w, h), egui::Sense::hover());
        let painter = ui.painter_at(rect);
        painter.rect_filled(rect, 2.0, Color32::from_black_alpha(120));
        let range = look.range.max(1.0);
        let plot = Rect::from_min_max(rect.left_top() + egui::vec2(2.0, 14.0), rect.right_bottom() - egui::vec2(2.0, 12.0));
        let bin_of = |v: f32| (((v / range).clamp(0.0, 1.0) * (BINS as f32 - 1.0)).round() as usize).min(BINS - 1);
        let mut maxes = [0u32; BINS];
        let mut means = [0u32; BINS];
        for &v in &s.blocks_max {
            maxes[bin_of(v)] += 1;
        }
        for &v in &s.blocks_mean {
            means[bin_of(encode(v))] += 1;
        }
        // The average meter's band: the blocks' means sorted, the cuts where the kept shares begin and end.
        if look.meter == 1 && !s.blocks_mean.is_empty() {
            let mut sorted: Vec<f32> = s.blocks_mean.iter().map(|&v| encode(v)).collect();
            sorted.sort_by(|a, b| a.total_cmp(b));
            let at = |share: f32| sorted[((share * (sorted.len() - 1) as f32).round() as usize).min(sorted.len() - 1)];
            let (lo, hi) = (at(look.mean_low), at(look.mean_high));
            let x = |v: f32| plot.left() + (v / range).clamp(0.0, 1.0) * plot.width();
            painter.rect_filled(Rect::from_min_max(Pos2::new(x(lo), plot.top()), Pos2::new(x(hi), plot.bottom())), 0.0, Color32::from_white_alpha(28));
        }
        let top = maxes.iter().chain(means.iter()).copied().max().unwrap_or(1).max(1) as f32;
        let height_of = |n: u32| (n as f32 + 1.0).ln() / (top + 1.0).ln() * plot.height();
        let bw = plot.width() / BINS as f32;
        for i in 0..BINS {
            let x = plot.left() + i as f32 * bw;
            let v = (i as f32 + 0.5) / BINS as f32 * range;
            let c = false_colour(v, look);
            let hm = height_of(maxes[i]);
            painter.rect_filled(Rect::from_min_max(Pos2::new(x, plot.bottom() - hm), Pos2::new(x + bw - 0.5, plot.bottom())), 0.0, c.gamma_multiply(0.8));
        }
        let mut last: Option<Pos2> = None;
        for i in 0..BINS {
            let p = Pos2::new(plot.left() + (i as f32 + 0.5) * bw, plot.bottom() - height_of(means[i]));
            if let Some(l) = last {
                painter.line_segment([l, p], Stroke::new(1.0, Color32::from_white_alpha(200)));
            }
            last = Some(p);
        }
        // The marks: the target, the pull, the peak AE settled on, the paper white and the display's peak.
        let x_of = |v: f32| plot.left() + (v / range).clamp(0.0, 1.0) * plot.width();
        let font = FontId::monospace(9.0);
        let placed: std::cell::RefCell<Vec<(f32, bool, f32)>> = std::cell::RefCell::new(Vec::new());
        let mark = |v: f32, label: &str, colour: Color32, above: bool| {
            let x = x_of(v);
            painter.line_segment([Pos2::new(x, plot.top()), Pos2::new(x, plot.bottom())], Stroke::new(1.0, colour));
            // The label kept inside the box, and off any label already there: the other row, else a line further out.
            let half = label.len() as f32 * 3.0;
            let lx = x.clamp(rect.left() + half + 2.0, rect.right() - half - 2.0);
            let mut placed = placed.borrow_mut();
            let clash = |row: bool, placed: &Vec<(f32, bool, f32)>| placed.iter().filter(|(px, prow, _)| *prow == row && (px - lx).abs() < half + 18.0).map(|(_, _, line)| *line).max_by(|a, b| a.total_cmp(b));
            let (row, line) = match (clash(above, &placed), clash(!above, &placed)) {
                (None, _) => (above, 0.0),
                (Some(_), None) => (!above, 0.0),
                (Some(l), Some(_)) => (above, l + 1.0),
            };
            placed.push((lx, row, line));
            let (y, align) = if row { (rect.top() + 1.0 + line * 10.0, Align2::CENTER_TOP) } else { (rect.bottom() - 1.0 - line * 10.0, Align2::CENTER_BOTTOM) };
            painter.text(Pos2::new(lx, y), align, label, font.clone(), colour);
        };
        mark(look.target, "target", Color32::from_rgb(140, 230, 140), true);
        mark(look.pull_above, "pull", Color32::from_rgb(255, 120, 110), true);
        if let Some(p) = s.reading.peak {
            mark(p as f32, if look.meter == 1 { "mean" } else { "peak" }, Color32::from_rgb(255, 200, 110), false);
        }
        if range > 1.0 {
            mark(1.0, "white", Color32::from_gray(220), true);
            mark(range, "display", Color32::from_rgb(220, 190, 120), true);
        }
        let axis = match look.nits {
            Some((white, _)) => format!("0 .. {:.0} nits", range.powf(2.2) * white),
            None => format!("0 .. {range:.0}"),
        };
        // The axis and the title inside the plot, clear of the marks' labels at the edges.
        painter.text(plot.left_bottom() + egui::vec2(3.0, -2.0), Align2::LEFT_BOTTOM, axis, font.clone(), Color32::from_gray(170));
        let title = if look.meter == 1 { "blocks' peaks (filled), means (line), the band kept" } else { "blocks' peaks (filled), means (line)" };
        painter.text(plot.right_top() + egui::vec2(-3.0, 2.0), Align2::RIGHT_TOP, title, font, Color32::from_gray(150));
    }

    /// The last half minute: the boost and the peak over time.
    fn strip(&self, ui: &mut egui::Ui, look: &Look) {
        let (w, h) = (ui.available_width(), 44.0);
        let (rect, _) = ui.allocate_exact_size(egui::vec2(w, h), egui::Sense::hover());
        let painter = ui.painter_at(rect);
        painter.rect_filled(rect, 2.0, Color32::from_black_alpha(120));
        let Some(&(latest, ..)) = self.history.back() else { return };
        let x_of = |t: f64| rect.right() - ((latest - t) / HISTORY_SEC) as f32 * rect.width();
        // The boost from -max pull to +max push, the peak from 0 to the range, each over the whole height.
        let (lo, hi) = (-look.max_pull.max(0.01), look.max_push.max(0.01));
        let y_boost = |b: f32| rect.bottom() - ((b - lo) / (hi - lo)).clamp(0.0, 1.0) * rect.height();
        let y_peak = |p: f32| rect.bottom() - (p / look.range.max(1.0)).clamp(0.0, 1.0) * rect.height();
        let zero = y_boost(0.0);
        painter.line_segment([Pos2::new(rect.left(), zero), Pos2::new(rect.right(), zero)], Stroke::new(1.0, Color32::from_white_alpha(50)));
        let yt = y_peak(look.target);
        painter.line_segment([Pos2::new(rect.left(), yt), Pos2::new(rect.right(), yt)], Stroke::new(1.0, Color32::from_rgb(140, 230, 140).gamma_multiply(0.5)));
        let mut last_b: Option<Pos2> = None;
        let mut last_p: Option<Pos2> = None;
        for &(t, b, p) in &self.history {
            let x = x_of(t);
            let pb = Pos2::new(x, y_boost(b));
            if let Some(l) = last_b {
                painter.line_segment([l, pb], Stroke::new(1.5, Color32::from_rgb(120, 200, 255)));
            }
            last_b = Some(pb);
            if let Some(p) = p {
                let pp = Pos2::new(x, y_peak(p));
                if let Some(l) = last_p {
                    painter.line_segment([l, pp], Stroke::new(1.0, Color32::from_rgb(255, 200, 110)));
                }
                last_p = Some(pp);
            } else {
                last_p = None;
            }
        }
        let font = FontId::monospace(9.0);
        painter.text(rect.left_top() + egui::vec2(3.0, 1.0), Align2::LEFT_TOP, if look.meter == 1 { "boost (blue), mean (amber), last 30 s" } else { "boost (blue), peak (amber), last 30 s" }, font, Color32::from_gray(150));
    }
}

/// The controller's verdict this reading, as `auto_exposure.rs` decides it: below the target it pushes, above the
/// pull it pulls, between the two it gives a push back or holds.
/// What the controller is doing, a phrase: `aimed` is the target with the long-term stage's shift.
pub fn verdict(r: &Reading, look: &Look, aimed: f32) -> String {
    let Some(peak) = r.peak else { return "measuring".into() };
    let (peak, boost) = (peak as f32, r.boost as f32);
    let error = aimed - peak;
    if look.meter == 1 {
        return if error.abs() < look.deadband {
            format!("holding: {:.3} from the target, within the deadband", error.abs())
        } else if error > 0.0 && boost >= look.max_push - 1e-4 {
            format!("pushing, at the limit: {:.3} below the target", error)
        } else if error > 0.0 {
            format!("pushing: {:.3} below the target", error)
        } else if boost <= -look.max_pull + 1e-4 {
            format!("pulling, at the limit: {:.3} above the target", -error)
        } else {
            format!("pulling: {:.3} above the target", -error)
        };
    }
    if error > 0.0 {
        if boost >= look.max_push - 1e-4 {
            format!("pushing, at the limit: {:.3} short of the target", error)
        } else {
            format!("pushing: {:.3} below the target", error)
        }
    } else if peak >= look.pull_above {
        if boost <= -look.max_pull + 1e-4 {
            "pulling, at the limit: the highlights still clip".into()
        } else {
            format!("pulling: {:.3} past the pull", peak - look.pull_above)
        }
    } else if boost > 1e-4 {
        format!("giving the push back: {:.3} over the target", -error)
    } else {
        "holding: between the target and the pull".into()
    }
}

/// A cell's or a bin's false colour against the target: blue below it, green at it, amber between the target and
/// the pull, red at the pull and past it.
pub fn false_colour(v: f32, look: &Look) -> Color32 {
    let t = look.target.max(1e-3);
    if v >= look.pull_above {
        Color32::from_rgb(255, 70, 60)
    } else if v >= t {
        let k = ((v - t) / (look.pull_above - t).max(1e-3)).clamp(0.0, 1.0);
        lerp(Color32::from_rgb(120, 230, 120), Color32::from_rgb(255, 190, 60), k)
    } else {
        let k = (v / t).clamp(0.0, 1.0);
        lerp(Color32::from_rgb(40, 60, 160), Color32::from_rgb(120, 230, 120), k * k)
    }
}

fn lerp(a: Color32, b: Color32, k: f32) -> Color32 {
    let c = |x: u8, y: u8| (x as f32 + (y as f32 - x as f32) * k).round() as u8;
    Color32::from_rgb(c(a.r(), b.r()), c(a.g(), b.g()), c(a.b(), b.b()))
}

fn value_text(v: f32, look: &Look) -> String {
    match look.nits {
        Some((white, _)) => format!("{:.0}", v * white),
        None => format!("{v:.2}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn look() -> Look {
        Look { enabled: true, target: 0.9, base_target: 0.9, pull_above: 0.99, quantile: 0.97, max_push: 0.99, max_pull: 0.3, long_range: 0.1, range: 1.0, nits: None, metric: "luminance", zones_across: 4.0, phase: None, meter: 0, mean_low: 0.1, mean_high: 0.9, centre_weight: 0.5, deadband: 0.02 }
    }

    #[test]
    fn the_verdict_follows_the_controller() {
        let l = look();
        let r = |peak: Option<f64>, boost: f64| Reading { peak, boost, slow: 0.0 };
        assert!(verdict(&r(None, 0.0), &l, 0.9).starts_with("measuring"));
        assert!(verdict(&r(Some(0.5), 0.2), &l, 0.9).starts_with("pushing:"));
        assert!(verdict(&r(Some(0.5), 0.99), &l, 0.9).starts_with("pushing, at the limit"));
        assert!(verdict(&r(Some(0.995), -0.1), &l, 0.9).starts_with("pulling:"));
        assert!(verdict(&r(Some(0.95), 0.2), &l, 0.9).starts_with("giving"));
        assert!(verdict(&r(Some(0.95), 0.0), &l, 0.9).starts_with("holding"));
        let a = Look { meter: 1, ..look() };
        assert!(verdict(&r(Some(0.89), 0.1), &a, 0.9).starts_with("holding"));
        assert!(verdict(&r(Some(0.5), 0.1), &a, 0.9).starts_with("pushing:"));
        assert!(verdict(&r(Some(0.95), 0.1), &a, 0.9).starts_with("pulling:"));
    }

    #[test]
    fn the_centre_counts_for_more() {
        assert!((centre_weight(0.5, 0.5, 1.0) - 1.0).abs() < 1e-6);
        assert!(centre_weight(0.0, 0.0, 1.0) < 0.1);
        assert!((centre_weight(0.0, 0.0, 0.0) - 1.0).abs() < 1e-6);
    }

    #[test]
    fn the_history_keeps_half_a_minute() {
        let mut m = Metering::default();
        for i in 0..400 {
            m.take(i as f64 * 0.1, Snapshot { reading: Reading { peak: Some(0.5), boost: 0.1, slow: 0.0 }, cell_px: 320, screen: [1280, 720], ..Default::default() });
        }
        let first = m.history.front().unwrap().0;
        let last = m.history.back().unwrap().0;
        assert!(last - first <= HISTORY_SEC && last - first > HISTORY_SEC - 1.0);
    }

    #[test]
    fn the_false_colours_run_blue_green_amber_red() {
        let l = look();
        assert_eq!(false_colour(1.0, &l), Color32::from_rgb(255, 70, 60));
        assert_eq!(false_colour(0.9, &l), Color32::from_rgb(120, 230, 120));
        assert_eq!(false_colour(0.0, &l), Color32::from_rgb(40, 60, 160));
        let amber = false_colour(0.945, &l);
        assert!(amber.r() > 120 && amber.g() > 190);
    }
}
