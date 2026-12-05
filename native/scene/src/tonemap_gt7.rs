//! Gran Turismo 7's tone mapping, "GT7 Tone Mapping" (Kenichiro Yasutomi, Kentaro Suzuki and Hajime Uchimura, Polyphony
//! Digital, "Driving Toward Reality: Physically Based Tone Mapping and Perceptual Fidelity in Gran Turismo 7", SIGGRAPH
//! 2025), ported from the sample implementation published with the talk, `gt7_tone_mapping.cpp` 1.0 (2025-08-10),
//! under its licence:
//!
//! > MIT License
//! >
//! > Copyright (c) 2025 Polyphony Digital Inc.
//! >
//! > Permission is hereby granted, free of charge, to any person obtaining a copy of this software and associated
//! > documentation files (the "Software"), to deal in the Software without restriction, including without limitation
//! > the rights to use, copy, modify, merge, publish, distribute, sublicense, and/or sell copies of the Software, and
//! > to permit persons to whom the Software is furnished to do so, subject to the following conditions:
//! >
//! > The above copyright notice and this permission notice shall be included in all copies or substantial portions
//! > of the Software.
//! >
//! > THE SOFTWARE IS PROVIDED "AS IS", WITHOUT WARRANTY OF ANY KIND, EXPRESS OR IMPLIED, INCLUDING BUT NOT LIMITED
//! > TO THE WARRANTIES OF MERCHANTABILITY, FITNESS FOR A PARTICULAR PURPOSE AND NONINFRINGEMENT. IN NO EVENT SHALL
//! > THE AUTHORS OR COPYRIGHT HOLDERS BE LIABLE FOR ANY CLAIM, DAMAGES OR OTHER LIABILITY, WHETHER IN AN ACTION OF
//! > CONTRACT, TORT OR OTHERWISE, ARISING FROM, OUT OF OR IN CONNECTION WITH THE SOFTWARE OR THE USE OR OTHER
//! > DEALINGS IN THE SOFTWARE.
//!
//! The operator is a colour volume mapping, not a curve per channel: the light goes into ICtCp, a perceptually
//! uniform space, the curve (the GT curve with a convergent shoulder, the second version of Uchimura's) is run per
//! channel for its luminance, the input's chroma is kept - faded out towards the white - and the two are blended.
//! Each pixel takes three ICtCp conversions, six PQ encodings and decodings with their powers: too much to run per
//! pixel beside the other curves, and it couples the channels, so it cannot be a curve per channel either. It is a
//! pure function of the exposed light, so `bake` runs it into a 3D lookup table, `LUT_SIZE` to a side, indexed by
//! the light's logarithm between `LUT_LOG`'s stops, which the display pass and auto exposure's metering read with
//! one trilinear fetch; `lut_map` is what the shader needs to find a light in it. The table is baked again whenever
//! one of its knobs moves.
//!
//! The reference works in linear Rec. 2020; the console's light is Rec. 709's, taken there and back around it. In
//! SDR, as the reference's `initializeAsSDR`, the curve's peak is the paper white `white` (2.5, Gran Turismo's
//! 250 cd/m² against 100 for 1.0) and the result is divided by it, so that the paper white reaches the screen's.

/// The table's texels to a side, and the stops its first and last lie at.
pub const LUT_SIZE: usize = 48;
pub const LUT_LOG: (f32, f32) = (-12.0, 4.0);

/// The knobs: the paper white (in the console's light), the curve's peak (the paper white in SDR, the display's peak
/// over it in HDR, as `initializeAsHDR`), the blend towards the chroma-preserving result, the curve's contrast (alpha,
/// the shoulder's) and its toe's strength.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Params {
    pub white: f32,
    pub peak: f32,
    pub blend: f32,
    pub contrast: f32,
    pub toe: f32,
}

impl Params {
    /// A key that changes with any knob, for noticing a change.
    pub fn key(&self) -> [u32; 5] {
        [self.white.to_bits(), self.peak.to_bits(), self.blend.to_bits(), self.contrast.to_bits(), self.toe.to_bits()]
    }
}

// The reference's frame-buffer scale: 1.0 is 100 cd/m².
const REFERENCE_LUMINANCE: f32 = 100.0;
// The curve's other parameters, the reference's for GT7 (slightly different from GT Sport's).
const GRAY_POINT: f32 = 0.538;
const LINEAR_SECTION: f32 = 0.444;
// The chroma's fade, in the input's luminance over the target's.
const FADE_START: f32 = 0.98;
const FADE_END: f32 = 1.16;

fn smooth_step(x: f32, edge0: f32, edge1: f32) -> f32 {
    if x < edge0 {
        return 0.0;
    }
    if x > edge1 {
        return 1.0;
    }
    let t = (x - edge0) / (edge1 - edge0);
    t * t * (3.0 - 2.0 * t)
}

fn chroma_curve(x: f32, a: f32, b: f32) -> f32 {
    1.0 - smooth_step(x, a, b)
}

/// "GT Tone Mapping" curve with convergent shoulder (GTToneMappingCurveV2).
struct Curve {
    peak: f32,
    mid: f32,
    linear: f32,
    toe: f32,
    k_a: f32,
    k_b: f32,
    k_c: f32,
}

impl Curve {
    fn new(peak: f32, alpha: f32, gray: f32, linear: f32, toe: f32) -> Self {
        let k = (linear - 1.0) / (alpha - 1.0);
        Curve { peak, mid: gray, linear, toe, k_a: peak * linear + peak * k, k_b: -peak * k * (linear / k).exp(), k_c: -1.0 / (k * peak) }
    }

    fn eval(&self, x: f32) -> f32 {
        if x < 0.0 {
            return 0.0;
        }
        let weight_linear = smooth_step(x, 0.0, self.mid);
        let weight_toe = 1.0 - weight_linear;
        let shoulder = self.k_a + self.k_b * (x * self.k_c).exp();
        if x < self.linear * self.peak {
            let toe = self.mid * (x / self.mid).powf(self.toe);
            weight_toe * toe + weight_linear * x
        } else {
            shoulder
        }
    }
}

// SMPTE ST 2084 (PQ), the EOTF from a normalised signal to frame-buffer light and its inverse.
const M1: f32 = 2610.0 / 4096.0 / 4.0;
const M2: f32 = 2523.0 / 4096.0 * 128.0;
const C1: f32 = 3424.0 / 4096.0;
const C2: f32 = 2413.0 / 4096.0 * 32.0;
const C3: f32 = 2392.0 / 4096.0 * 32.0;
const PQ_C: f32 = 10000.0;

fn eotf_st2084(n: f32) -> f32 {
    let n = n.clamp(0.0, 1.0);
    let np = n.powf(1.0 / M2);
    let l = (np - C1).max(0.0) / (C2 - C3 * np);
    l.powf(1.0 / M1) * PQ_C / REFERENCE_LUMINANCE
}

fn inverse_eotf_st2084(v: f32) -> f32 {
    let y = v * REFERENCE_LUMINANCE / PQ_C;
    let ym = y.powf(M1);
    (M2 * ((C1 + C2 * ym).log2() - (1.0 + C3 * ym).log2())).exp2()
}

/// ICtCp from linear Rec. 2020 (ITU-T T.302).
fn rgb_to_ictcp(rgb: [f32; 3]) -> [f32; 3] {
    let l = (rgb[0] * 1688.0 + rgb[1] * 2146.0 + rgb[2] * 262.0) / 4096.0;
    let m = (rgb[0] * 683.0 + rgb[1] * 2951.0 + rgb[2] * 462.0) / 4096.0;
    let s = (rgb[0] * 99.0 + rgb[1] * 309.0 + rgb[2] * 3688.0) / 4096.0;
    let (l, m, s) = (inverse_eotf_st2084(l), inverse_eotf_st2084(m), inverse_eotf_st2084(s));
    [(2048.0 * l + 2048.0 * m) / 4096.0, (6610.0 * l - 13613.0 * m + 7003.0 * s) / 4096.0, (17933.0 * l - 17390.0 * m - 543.0 * s) / 4096.0]
}

/// Linear Rec. 2020 from ICtCp.
fn ictcp_to_rgb(c: [f32; 3]) -> [f32; 3] {
    let l = c[0] + 0.00860904 * c[1] + 0.11103 * c[2];
    let m = c[0] - 0.00860904 * c[1] - 0.11103 * c[2];
    let s = c[0] + 0.560031 * c[1] - 0.320627 * c[2];
    let (l, m, s) = (eotf_st2084(l), eotf_st2084(m), eotf_st2084(s));
    [
        (3.43661 * l - 2.50645 * m + 0.0698454 * s).max(0.0),
        (-0.79133 * l + 1.9836 * m - 0.192271 * s).max(0.0),
        (-0.0259499 * l - 0.0989137 * m + 1.12486 * s).max(0.0),
    ]
}

// Rec. 709's primaries to Rec. 2020's, both linear, and back.
const TO_2020: [[f32; 3]; 3] = [[0.627404, 0.329283, 0.043313], [0.069097, 0.919540, 0.011362], [0.016391, 0.088013, 0.895595]];
const TO_709: [[f32; 3]; 3] = [[1.660491, -0.587641, -0.07285], [-0.12455, 1.1329, -0.008349], [-0.018151, -0.100579, 1.11873]];

fn mul(m: &[[f32; 3]; 3], v: [f32; 3]) -> [f32; 3] {
    [
        m[0][0] * v[0] + m[0][1] * v[1] + m[0][2] * v[2],
        m[1][0] * v[0] + m[1][1] * v[1] + m[1][2] * v[2],
        m[2][0] * v[0] + m[2][1] * v[1] + m[2][2] * v[2],
    ]
}

/// The operator, set up for its knobs (GT7ToneMapping, as `initializeAsSDR` with the paper white a knob).
pub struct ToneMapping {
    sdr_correction: f32,
    target: f32,
    target_ucs: f32,
    curve: Curve,
    blend: f32,
}

impl ToneMapping {
    pub fn new(p: &Params) -> Self {
        let white = p.white.max(0.01);
        let target = p.peak.max(white);
        let curve = Curve::new(target, p.contrast.clamp(0.01, 0.99), GRAY_POINT, LINEAR_SECTION, p.toe.max(0.01));
        let target_ucs = rgb_to_ictcp([target; 3])[0];
        ToneMapping { sdr_correction: 1.0 / white, target, target_ucs, curve, blend: p.blend.clamp(0.0, 1.0) }
    }

    /// Linear Rec. 2020 light in, the display's linear light out over the paper white: 0 to 1 in SDR, up to the
    /// peak over the white in HDR (applyToneMapping, with the SDR correction the paper white's).
    fn apply(&self, rgb: [f32; 3]) -> [f32; 3] {
        let ucs = rgb_to_ictcp(rgb);
        let skewed = [self.curve.eval(rgb[0]), self.curve.eval(rgb[1]), self.curve.eval(rgb[2])];
        let skewed_ucs = rgb_to_ictcp(skewed);
        let chroma = chroma_curve(ucs[0] / self.target_ucs, FADE_START, FADE_END);
        let scaled = ictcp_to_rgb([skewed_ucs[0], ucs[1] * chroma, ucs[2] * chroma]);
        let mut out = [0.0; 3];
        for i in 0..3 {
            let blended = (1.0 - self.blend) * skewed[i] + self.blend * scaled[i];
            out[i] = self.sdr_correction * blended.min(self.target);
        }
        out
    }

    /// The console's light (linear, Rec. 709) in, the display's linear light out, 0 to 1.
    pub fn map(&self, rgb: [f32; 3]) -> [f32; 3] {
        let out = mul(&TO_709, self.apply(mul(&TO_2020, rgb.map(|v| v.max(0.0)))));
        let range = self.target * self.sdr_correction;
        out.map(|v| v.clamp(0.0, range))
    }

    /// A grey through the operator, as `postprocess::tonemap_grey` wants it.
    pub fn grey(&self, v: f32) -> f32 {
        let out = self.map([v; 3]);
        0.2126 * out[0] + 0.7152 * out[1] + 0.0722 * out[2]
    }
}

/// The light a table index stands for.
fn light_at(i: usize) -> f32 {
    let t = i as f32 / (LUT_SIZE - 1) as f32;
    (LUT_LOG.0 + t * (LUT_LOG.1 - LUT_LOG.0)).exp2()
}

/// The table, `LUT_SIZE`³ RGBA texels of f32, red fastest, the light's logarithm along each axis; alpha 1.
pub fn bake(p: &Params) -> Vec<f32> {
    let tm = ToneMapping::new(p);
    let lights: Vec<f32> = (0..LUT_SIZE).map(light_at).collect();
    let mut out = Vec::with_capacity(LUT_SIZE * LUT_SIZE * LUT_SIZE * 4);
    for &b in &lights {
        for &g in &lights {
            for &r in &lights {
                let o = tm.map([r, g, b]);
                out.extend_from_slice(&[o[0], o[1], o[2], 1.0]);
            }
        }
    }
    out
}

/// What the shader finds a light's texel with: the first stop, one over the stops' span, and the scale and offset
/// that put 0 to 1 on the texels' centres.
pub fn lut_map() -> [f32; 4] {
    let n = LUT_SIZE as f32;
    [LUT_LOG.0, 1.0 / (LUT_LOG.1 - LUT_LOG.0), (n - 1.0) / n, 0.5 / n]
}

/// An f32 as a half float, rounded to nearest, for a half-float table.
pub fn to_half(v: f32) -> u16 {
    let bits = v.to_bits();
    let sign = ((bits >> 16) & 0x8000) as u16;
    let exp = ((bits >> 23) & 0xff) as i32;
    let mant = bits & 0x7f_ffff;
    if exp == 0xff {
        return sign | 0x7c00 | if mant != 0 { 0x200 } else { 0 };
    }
    let e = exp - 127 + 15;
    if e >= 0x1f {
        return sign | 0x7c00;
    }
    if e <= 0 {
        if e < -10 {
            return sign;
        }
        let m = (mant | 0x80_0000) >> (1 - e);
        let round = (m >> 13) + u32::from((m & 0x1fff) > 0x1000 || (m & 0x3fff) == 0x3000);
        return sign | round as u16;
    }
    let mut h = ((e as u32) << 10) | (mant >> 13);
    let rest = mant & 0x1fff;
    if rest > 0x1000 || (rest == 0x1000 && (h & 1) == 1) {
        h += 1;
    }
    sign | h as u16
}

#[cfg(test)]
mod tests {
    use super::*;

    const DEFAULTS: Params = Params { white: 2.5, peak: 2.5, blend: 0.6, contrast: 0.25, toe: 1.28 };

    #[test]
    fn an_hdr_peak_lets_the_highlights_past_the_white() {
        let sdr = ToneMapping::new(&DEFAULTS);
        let hdr = ToneMapping::new(&Params { peak: 2.5 * 5.0, ..DEFAULTS });
        assert!(hdr.grey(100.0) > 4.0 && hdr.grey(100.0) <= 5.0, "{}", hdr.grey(100.0));
        assert!(sdr.grey(100.0) <= 1.0);
        // Below the grey point the two agree: the toe and the linear section do not depend on the peak.
        assert!((hdr.grey(0.3) - sdr.grey(0.3)).abs() < 1e-5);
    }

    #[test]
    fn greys_rise_and_the_paper_white_reaches_the_screen() {
        let tm = ToneMapping::new(&DEFAULTS);
        let mut last = -1.0;
        for i in 0..200 {
            let v = (i as f32 / 10.0 - 12.0).exp2();
            let g = tm.grey(v);
            assert!(g >= last, "grey falls at {v}: {g} after {last}");
            assert!((0.0..=1.0).contains(&g));
            last = g;
        }
        assert!(tm.grey(0.0) < 1e-4);
        // The white clips at the peak, which the SDR correction puts at the screen's white.
        assert!(tm.grey(100.0) > 0.99, "{}", tm.grey(100.0));
        // The curve's grey point is where the linear section begins: through unchanged, give or take the blend.
        assert!((tm.grey(GRAY_POINT) - GRAY_POINT / 2.5).abs() < 0.02, "{}", tm.grey(GRAY_POINT));
    }

    #[test]
    fn the_reference_colour_spaces_round_trip() {
        for rgb in [[0.5, 1.23, 0.75], [0.01, 0.02, 0.03], [2.0, 2.0, 2.0]] {
            let back = ictcp_to_rgb(rgb_to_ictcp(rgb));
            for i in 0..3 {
                assert!((back[i] - rgb[i]).abs() < 2e-3 * rgb[i].max(0.1), "{rgb:?} -> {back:?}");
            }
            let back = mul(&TO_709, mul(&TO_2020, rgb));
            for i in 0..3 {
                assert!((back[i] - rgb[i]).abs() < 1e-4, "{rgb:?} -> {back:?}");
            }
        }
    }

    #[test]
    fn halves() {
        assert_eq!(to_half(0.0), 0);
        assert_eq!(to_half(1.0), 0x3c00);
        assert_eq!(to_half(-2.0), 0xc000);
        assert_eq!(to_half(0.5), 0x3800);
        assert_eq!(to_half(65504.0), 0x7bff);
        assert_eq!(to_half(1e-8), 0);
        assert_eq!(to_half(6.1035e-5), 0x0400);
    }

    #[test]
    fn the_table_is_laid_out_red_fastest() {
        let t = bake(&DEFAULTS);
        assert_eq!(t.len(), LUT_SIZE * LUT_SIZE * LUT_SIZE * 4);
        let tm = ToneMapping::new(&DEFAULTS);
        let at = |r: usize, g: usize, b: usize| ((b * LUT_SIZE + g) * LUT_SIZE + r) * 4;
        let i = at(40, 10, 20);
        let o = tm.map([light_at(40), light_at(10), light_at(20)]);
        assert_eq!(&t[i..i + 3], &o[..]);
        assert_eq!(t[i + 3], 1.0);
    }
}
