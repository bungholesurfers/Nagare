//! HDR: the frame beyond the console's 8 bits. The console's scene is SDR through and through: its passes write an
//! 8-bit screen, 1.0 the display's white, and the monitor decides how bright that is. An HDR display takes light in
//! nits instead. Windows offers it as an scRGB surface - half floats, linear, sRGB's primaries, 1.0 being 80 nits and
//! anything above it allowed - which the Vulkan and Direct3D 12 renderers can draw to (`vk/mod.rs`, when `hdrOutput` asks and the
//! display has it); the compositor maps that to the display.
//!
//! What changes under HDR is small and happens at two places. The tone curve is allowed past the paper white, so that
//! the highlights roll off towards the display's peak instead of at white, and the display pass encodes them as it
//! does the rest (lifting the brightest of them further towards the peak, as `hdrHighlights` asks: `highlights`) - the canvas is half floats then, and the particles, maru-chan and the ball add over it as before,
//! within the paper white. The scene itself stays where SDR has it: the mid-tones keep their place, only what SDR
//! squeezed into its last stretch below white is let out. Gran Turismo 7's curve runs with its peak at the display's
//! (as Polyphony's `initializeAsHDR`), and Uchimura's Gran Turismo with its maximum brightness P there, as he made it
//! for HDR - its toe and its straight middle untouched, its shoulder further up; the other SDR curves are stretched
//! to the peak, their mid-grey matched again. The console's own stays within white. Auto exposure aims as in SDR
//! (`hdrBrightness` 1), and pulls only once the highlights reach the display's peak. Then the last pass to the screen
//! undoes the display's encoding and scales the paper white to its nits over 80: that is what scRGB wants.
//!
//! The same machinery previews an HDR display on an SDR one (the 4th Wall tab): the curve runs for the chosen peak,
//! and the last pass either leaves the paper white at the screen's white - the highlights above it clip, which shows
//! what the display would add - or scales the peak down to the screen's white, which dims the picture but shows how
//! the highlights roll off, or paints the light as a heatmap of nits: grey up to the paper white, then blue, cyan,
//! green, yellow and red as it climbs towards the peak, magenta at it. None is the HDR picture; each is an honest view
//! of what the display would be sent.

use crate::settings::NativeSettings;

/// How the last pass writes the frame: as it is (SDR, or an HDR preview clipping above the paper white), as linear
/// scRGB for an HDR display, scaled down so the HDR peak lands on the SDR white, or as a heatmap of its nits.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Out {
    Sdr,
    ScRgb,
    SdrScaled,
    Heatmap,
}

/// The HDR look of a frame: the display's peak and the paper white (the console's white), in nits, and the way out.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Hdr {
    pub peak_nits: f32,
    pub white_nits: f32,
    pub out: Out,
    /// How far over the paper white auto exposure places the highlights (`hdrBrightness`).
    pub brightness: f32,
    /// The highlights' lift (`highlights`): how far towards the peak (`hdrHighlights`), where it begins, in paper
    /// whites (`hdrHighlightKnee`), and the brightest it takes anything, in nits, 0 the peak (`hdrHighlightMaxNits`).
    pub lift: f32,
    pub knee: f32,
    pub lift_max_nits: f32,
}

/// Where the scene's brightest light sits after its tone curve, in paper whites: the sun's glints and the wave's
/// brightest folds, measured at about 2.2 by day and at night, in the real scRGB frame and the previews alike.
/// `hdrHighlights` is how far towards the peak it takes them from here.
pub const HIGHLIGHT_REF: f32 = 2.0;

/// The highlights' lift on one pixel's linear light, in paper whites, as the last pass does it (`highlights`'s
/// uniforms; vk/programs.rs, antialias.rs and sharpen.rs): above the knee the brightest channel is raised to the
/// power 1 + `pow`, eased in over the first stop above it, the others in step so the hue is kept, and nothing past
/// `top`.
pub fn lift(rgb: [f32; 3], [knee, pow, top]: [f32; 3]) -> [f32; 3] {
    let m = rgb[0].max(rgb[1]).max(rgb[2]);
    if pow <= 0.0 || m <= knee {
        return rgb;
    }
    let u = (m / knee).log2();
    let x = u.clamp(0.0, 1.0);
    let lifted = (m * (pow * x * x * (3.0 - 2.0 * x) * u).exp2()).min(top);
    rgb.map(|c| c * lifted / m)
}

/// scRGB's unit: 1.0 is 80 nits.
pub const SCRGB_WHITE_NITS: f32 = 80.0;

impl Hdr {
    /// The brightest the tone curve may reach, over the paper white (1 in SDR): in light.
    pub fn range(&self) -> f32 {
        (self.peak_nits / self.white_nits).max(1.0)
    }

    /// The same, in the display's encoded scale (the light to the 1 / 2.2), which auto exposure meters in.
    pub fn top(&self) -> f32 {
        self.range().powf(1.0 / 2.2)
    }

    /// The last pass's way out, as its `uOutMode`: 0 as it is, 1 linear scRGB, 2 scaled and encoded again, 3 a
    /// heatmap.
    pub fn out_mode(&self) -> i32 {
        match self.out {
            Out::Sdr => 0,
            Out::ScRgb => 1,
            Out::SdrScaled => 2,
            Out::Heatmap => 3,
        }
    }

    /// What the last pass multiplies the linear light by: the paper white in scRGB's units, or the peak brought down
    /// to the SDR white (the heatmap's too: the paper white is then this far up its scale).
    pub fn out_scale(&self) -> f32 {
        match self.out {
            Out::Sdr => 1.0,
            Out::ScRgb => self.white_nits / SCRGB_WHITE_NITS,
            Out::SdrScaled | Out::Heatmap => self.white_nits / self.peak_nits.max(self.white_nits),
        }
    }

    /// Auto exposure's target over the paper white, in the display's encoded scale as `target` is: the light it asks
    /// for times the brightness - `brightness` to the 1 / 2.2 in that scale - kept under 95% of the peak.
    pub fn ae_target(&self, target: f32) -> f32 {
        (target * self.brightness.max(1.0).powf(1.0 / 2.2)).min((self.range() * 0.95).powf(1.0 / 2.2)).max(target)
    }

    /// The highlights' lift as the last pass's uHiKnee, uHiPow and uHiTop (`lift`): the power chosen so that
    /// HIGHLIGHT_REF lands `lift` of the way to the top - by ratio, so that one setting takes the same share of any
    /// display's headroom - the top being the peak, or `lift_max_nits` under it. [0, 0, 0], which leaves the light as
    /// the tone curve made it, where there is no lift or no headroom over HIGHLIGHT_REF.
    pub fn highlights(&self) -> [f32; 3] {
        let top = if self.lift_max_nits > 0.0 { self.range().min(self.lift_max_nits / self.white_nits) } else { self.range() };
        let amount = self.lift.clamp(0.0, 1.0);
        if amount <= 0.0 || top <= HIGHLIGHT_REF {
            return [0.0; 3];
        }
        let knee = self.knee.clamp(0.1, HIGHLIGHT_REF * 0.9);
        let target = HIGHLIGHT_REF.powf(1.0 - amount) * top.powf(amount);
        let u = (HIGHLIGHT_REF / knee).log2();
        let x = u.min(1.0);
        let ease = x * x * (3.0 - 2.0 * x);
        [knee, ((target / knee).log2() - u) / (ease * u), top]
    }

    pub fn describe(&self) -> String {
        let way = match self.out {
            Out::Sdr => "previewed, the paper white at the screen's white",
            Out::ScRgb => "scRGB out",
            Out::SdrScaled => "previewed, the peak at the screen's white",
            Out::Heatmap => "previewed as a heatmap of nits",
        };
        format!("HDR {} nits peak, paper white {} nits, {way}", self.peak_nits.round(), self.white_nits.round())
    }
}

/// What the settings ask for: None for the console's SDR frame. `display_peak` is the display's reported peak while
/// it runs HDR, and `output` whether the renderer has an HDR surface to draw to this frame.
pub fn look(n: &NativeSettings, display_peak: Option<f32>, output: bool) -> Option<Hdr> {
    let white = n.hdr_paper_white.clamp(80.0, 1000.0) as f32;
    let brightness = n.hdr_brightness.clamp(1.0, 8.0) as f32;
    let (lift, knee, lift_max_nits) = (n.hdr_highlights as f32, n.hdr_highlight_knee as f32, n.hdr_highlight_max_nits as f32);
    if n.hdr_output != 0.0 && output {
        let peak = if n.hdr_peak > 0.0 { n.hdr_peak as f32 } else { display_peak.unwrap_or(1000.0) };
        return Some(Hdr { peak_nits: peak.max(white), white_nits: white, out: Out::ScRgb, brightness, lift, knee, lift_max_nits });
    }
    let out = match n.fourth_wall_hdr_preview.round() as i32 {
        1 => Out::Sdr,
        2 => Out::SdrScaled,
        3 => Out::Heatmap,
        _ => return None,
    };
    Some(Hdr { peak_nits: (n.fourth_wall_preview_peak as f32).max(white), white_nits: white, out, brightness, lift, knee, lift_max_nits })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_defaults_are_sdr() {
        let n = NativeSettings::default();
        assert!(look(&n, Some(1000.0), true).is_none());
    }

    #[test]
    fn output_wants_a_surface_and_takes_the_displays_peak() {
        let mut n = NativeSettings::default();
        n.hdr_output = 1.0;
        assert!(look(&n, Some(1000.0), false).is_none());
        let h = look(&n, Some(1200.0), true).unwrap();
        assert_eq!((h.peak_nits, h.white_nits, h.out), (1200.0, 200.0, Out::ScRgb));
        // Exposed as in SDR by default.
        assert_eq!(h.ae_target(0.9), 0.9);
        // At a brightness of 2 the light is twice the paper white's: 2 to the 1 / 2.2 in the encoded scale, and never
        // past 95% of the peak.
        let b = Hdr { brightness: 2.0, ..h };
        assert!((b.ae_target(0.9).powf(2.2) - 2.0 * 0.9f32.powf(2.2)).abs() < 1e-4);
        let low = Hdr { peak_nits: 300.0, ..b };
        assert!((low.ae_target(0.9) - (1.5f32 * 0.95).powf(1.0 / 2.2)).abs() < 1e-6);
        assert!((h.range() - 6.0).abs() < 1e-6);
        assert!((h.top() - 6.0f32.powf(1.0 / 2.2)).abs() < 1e-6);
        assert!((h.out_scale() - 2.5).abs() < 1e-6);
        n.hdr_peak = 600.0;
        assert_eq!(look(&n, Some(1200.0), true).unwrap().peak_nits, 600.0);
    }

    #[test]
    fn the_preview_runs_on_any_screen() {
        let mut n = NativeSettings::default();
        n.fourth_wall_hdr_preview = 2.0;
        n.fourth_wall_preview_peak = 2000.0;
        let h = look(&n, None, false).unwrap();
        assert_eq!(h.out, Out::SdrScaled);
        assert!((h.range() - 10.0).abs() < 1e-6);
        assert!((h.out_scale() - 0.1).abs() < 1e-6);
        n.fourth_wall_hdr_preview = 1.0;
        assert_eq!(look(&n, None, false).unwrap().out_mode(), 0);
        n.fourth_wall_hdr_preview = 3.0;
        let h = look(&n, None, false).unwrap();
        assert_eq!((h.out_mode(), h.out_scale()), (3, 0.1));
    }

    #[test]
    fn the_highlights_lift_by_the_displays_headroom() {
        let mut n = NativeSettings::default();
        n.hdr_output = 1.0;
        let at = |n: &NativeSettings, peak: f32| look(n, Some(peak), true).unwrap();
        let grey = |l: f32| [l, l, l];
        // At 1 HIGHLIGHT_REF reaches the peak, at 0.5 halfway by ratio, at 0 it stays; the same on any display.
        for peak in [600.0, 1000.0, 2000.0] {
            n.hdr_highlights = 1.0;
            let h = at(&n, peak);
            assert!((lift(grey(HIGHLIGHT_REF), h.highlights())[0] - h.range()).abs() < 1e-3 * h.range());
            n.hdr_highlights = 0.5;
            let h = at(&n, peak);
            let half = (HIGHLIGHT_REF * h.range()).sqrt();
            assert!((lift(grey(HIGHLIGHT_REF), h.highlights())[0] - half).abs() < 1e-3 * half);
        }
        n.hdr_highlights = 0.0;
        assert_eq!(at(&n, 1000.0).highlights(), [0.0; 3]);
        // No headroom over the reference, no lift.
        n.hdr_highlights = 1.0;
        assert_eq!(at(&n, 300.0).highlights(), [0.0; 3]);
        // Under the knee nothing moves; over it the curve climbs without a step, the hue is kept, the top holds.
        let h = at(&n, 1000.0).highlights();
        assert_eq!(lift([0.5, 0.3, 0.1], h), [0.5, 0.3, 0.1]);
        let mut last = 0.0;
        for i in 1..4000 {
            let l = i as f32 * 0.001;
            let o = lift(grey(l), h)[0];
            assert!(o >= last - 1e-5 && o <= h[2] + 1e-5, "{l}: {o} after {last}");
            last = o;
        }
        let just = lift(grey(h[0] * 1.001), h)[0];
        assert!((just - h[0] * 1.001).abs() < 1e-4);
        let c = lift([1.6, 0.8, 0.4], h);
        assert!((c[1] / c[0] - 0.5).abs() < 1e-6 && (c[2] / c[0] - 0.25).abs() < 1e-6);
        // A ceiling under the peak is the top.
        n.hdr_highlight_max_nits = 600.0;
        assert!((at(&n, 1000.0).highlights()[2] - 3.0).abs() < 1e-6);
    }
}
