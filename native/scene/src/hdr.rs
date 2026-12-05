//! HDR: the frame beyond the console's 8 bits. The console's scene is SDR through and through: its passes write an
//! 8-bit screen, 1.0 the display's white, and the monitor decides how bright that is. An HDR display takes light in
//! nits instead. Windows offers it as an scRGB surface - half floats, linear, sRGB's primaries, 1.0 being 80 nits and
//! anything above it allowed - which the Vulkan renderer can draw to (`vk/mod.rs`, when `hdrOutput` asks and the
//! display has it); the compositor maps that to the display.
//!
//! What changes under HDR is small and happens at two places. The tone curve is allowed past the paper white: Gran
//! Turismo 7's runs with its peak at the display's (as Polyphony's `initializeAsHDR`), so the highlights roll off
//! towards the display's peak instead of clipping at white, and the display pass encodes them as it does the rest -
//! the canvas is half floats then, and the particles, maru-chan and the ball add over it as before, within the
//! paper white. The other curves and the console's own stay within white, which is right for curves made for SDR.
//! Auto exposure still aims at its target below the paper white, but pulls only once the highlights reach the
//! display's peak. Then the last pass to the screen undoes the display's encoding and scales the paper white to its
//! nits over 80: that is what scRGB wants.
//!
//! The same machinery previews an HDR display on an SDR one (the 4th Wall tab): the curve runs for the chosen peak,
//! and the last pass either leaves the paper white at the screen's white - the highlights above it clip, which shows
//! what the display would add - or scales the peak down to the screen's white, which dims the picture but shows how
//! the highlights roll off. Neither is the HDR picture; both are honest views of what the display would be sent.

use crate::settings::NativeSettings;

/// How the last pass writes the frame: as it is (SDR, or an HDR preview clipping above the paper white), as linear
/// scRGB for an HDR display, or scaled down so the HDR peak lands on the SDR white.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Out {
    Sdr,
    ScRgb,
    SdrScaled,
}

/// The HDR look of a frame: the display's peak and the paper white (the console's white), in nits, and the way out.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Hdr {
    pub peak_nits: f32,
    pub white_nits: f32,
    pub out: Out,
    /// How far over the paper white auto exposure places the highlights (`hdrBrightness`).
    pub brightness: f32,
}

/// scRGB's unit: 1.0 is 80 nits.
pub const SCRGB_WHITE_NITS: f32 = 80.0;

impl Hdr {
    /// The brightest the tone curve may reach, over the paper white (1 in SDR).
    pub fn range(&self) -> f32 {
        (self.peak_nits / self.white_nits).max(1.0)
    }

    /// The last pass's way out, as its `uOutMode`: 0 as it is, 1 linear scRGB, 2 scaled and encoded again.
    pub fn out_mode(&self) -> i32 {
        match self.out {
            Out::Sdr => 0,
            Out::ScRgb => 1,
            Out::SdrScaled => 2,
        }
    }

    /// What the last pass multiplies the linear light by: the paper white in scRGB's units, or the peak brought down
    /// to the SDR white.
    pub fn out_scale(&self) -> f32 {
        match self.out {
            Out::Sdr => 1.0,
            Out::ScRgb => self.white_nits / SCRGB_WHITE_NITS,
            Out::SdrScaled => self.white_nits / self.peak_nits.max(self.white_nits),
        }
    }

    /// Auto exposure's target over the paper white: `target` times the brightness, kept under the peak.
    pub fn ae_target(&self, target: f32) -> f32 {
        (target * self.brightness.max(1.0)).min(self.range() * 0.95).max(target)
    }

    pub fn describe(&self) -> String {
        let way = match self.out {
            Out::Sdr => "previewed, the paper white at the screen's white",
            Out::ScRgb => "scRGB out",
            Out::SdrScaled => "previewed, the peak at the screen's white",
        };
        format!("HDR {} nits peak, paper white {} nits, {way}", self.peak_nits.round(), self.white_nits.round())
    }
}

/// What the settings ask for: None for the console's SDR frame. `display_peak` is the display's reported peak while
/// it runs HDR, and `output` whether the renderer has an HDR surface to draw to this frame.
pub fn look(n: &NativeSettings, display_peak: Option<f32>, output: bool) -> Option<Hdr> {
    let white = n.hdr_paper_white.clamp(80.0, 1000.0) as f32;
    let brightness = n.hdr_brightness.clamp(1.0, 8.0) as f32;
    if n.hdr_output != 0.0 && output {
        let peak = if n.hdr_peak > 0.0 { n.hdr_peak as f32 } else { display_peak.unwrap_or(1000.0) };
        return Some(Hdr { peak_nits: peak.max(white), white_nits: white, out: Out::ScRgb, brightness });
    }
    let out = match n.fourth_wall_hdr_preview.round() as i32 {
        1 => Out::Sdr,
        2 => Out::SdrScaled,
        _ => return None,
    };
    Some(Hdr { peak_nits: (n.fourth_wall_preview_peak as f32).max(white), white_nits: white, out, brightness })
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
        // The highlights sit at twice the paper white by default, never past 95% of the peak.
        assert!((h.ae_target(0.9) - 1.8).abs() < 1e-6);
        assert!((Hdr { peak_nits: 300.0, ..h }.ae_target(0.9) - 1.425).abs() < 1e-6);
        assert!((h.range() - 6.0).abs() < 1e-6);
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
    }
}
