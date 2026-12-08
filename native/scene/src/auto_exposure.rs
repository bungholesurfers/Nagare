//! Auto exposure ("AE"), the native app's own and no part of the console's scene: a boost added to HDR.mnu's EXPOSURE
//! that rises while the screen's peak stays below a target, up to a set maximum, and falls back as the peak passes it.
//! The exposure setting itself is left to the scene's sets, which keep moving it; only the composite sees the sum.
//! `postprocess.rs` measures the screen the composite writes, before the glare and the particles, and draws the next
//! frame's composite with the boost. Its knobs are the native settings' `ae*` (`settings.rs`).
//!
//! It all runs on the GPU. Two passes take each pixel's brightness (its brightest channel, or its luminance) and the
//! brightest over 8 x 8 blocks of the screen, then over blocks of those, to cells of AE's size; a third, one texel,
//! takes the peak as a quantile of those cells, so that a few bright pixels need not hold the exposure down, and moves the boost on from the last frame's, which it reads from a 1 x 1 texture and
//! writes into the other of a pair. The composite reads the boost from there. Nothing is read back in the frame: a
//! driver that runs GL on a thread of its own (NVIDIA's threaded optimisation) has any read back wait for that thread,
//! which is itself waiting on the last swap, and the frame would lose the rest of the display's refresh. The panel's
//! and the overlay's readout reads the texel back, at most twice a second, and only while one of them shows it.

use std::time::Instant;

use glow::HasContext;

use crate::gl_util::{quad, Gl, Program, Target, FULLSCREEN_VS};
use crate::postprocess::{set_tonemap, TONEMAP_UNIFORMS};
use crate::settings::NativeSettings;

// The first pass's blocks; the second's make up the cell.
pub(crate) const BLOCK: i32 = 8;
// The boost's change per unit of the peak's error, over the rise or fall time.
pub(crate) const GAIN: f32 = 2.0;
/// The average meter's band of the histogram, as shares from the darkest: the low cut and the high, the high at least
/// a hundredth above the low.
pub fn mean_band(n: &NativeSettings) -> (f32, f32) {
    let low = (n.ae_mean_low / 100.0).clamp(0.0, 0.98) as f32;
    let high = (n.ae_mean_high / 100.0).clamp(0.0, 1.0) as f32;
    (low, high.max(low + 0.01))
}

/// The second pass's blocks to a cell's side: the zones' size, the screen's width over how many there are across
/// it, in the first pass's blocks.
pub(crate) fn zone_blocks(settings: &NativeSettings, width: i32) -> i32 {
    let zone = width.max(1) as f64 / settings.ae_zones.clamp(1.0, 256.0);
    ((zone / BLOCK as f64).round() as i32).clamp(1, 64)
}

/// The zones' pass split in two where a zone holds many blocks: the blocks to a middle cell's side, the largest
/// divisor of the zone's side up to 8, so that no fragment reads more than a hundred or so texels. With 4 zones across
/// at 1080p a zone holds 60 x 60 blocks, which one fragment read one after another for a third of a millisecond;
/// in two steps of 6 and 10 it costs what 15 across does. 1: one pass (a zone of 8 blocks or fewer, or a prime).
pub(crate) fn zone_split(block: i32) -> i32 {
    if block <= 8 {
        return 1;
    }
    (2..=8).rev().find(|f| block % f == 0).unwrap_or(1)
}

// Between readouts for the panel and the overlay, each of which waits for the GPU.
pub(crate) const READOUT_SEC: f64 = 0.5;

pub const REDUCE_FS: &str = "#version 330 core
uniform sampler2D uSrc;
uniform ivec2 uSize;
uniform int uBlock;
uniform int uMetric;
uniform vec4 uCamR;
uniform vec4 uCamG;
uniform vec4 uCamB;
uniform vec4 uCamK;
uniform vec4 uCamT;
uniform bool uSecond;
uniform bool uTonemapped;
uniform float uGamma;
uniform int uTonemap;
uniform float uTmGain;
uniform float uTmMatch;
uniform float uTmSaturation;
uniform int uTmAgxLook;
uniform float uTmGt[6];
uniform float uTmHableWhite;
uniform float uTmReinhardWhite;
uniform sampler3D uTmLut;
uniform vec4 uTmLutMap;
uniform float uTmRange;
out vec4 oColor;
TONEMAPPERS
PERCEIVED
void main() {
  ivec2 base = ivec2(gl_FragCoord.xy) * uBlock;
  float peak = 0.0;
  float sum = 0.0;
  for (int y = 0; y < uBlock; y++) {
    for (int x = 0; x < uBlock; x++) {
      vec3 c = texelFetch(uSrc, min(base + ivec2(x, y), uSize - 1), 0).rgb;
      // Under a native tonemapper the screen holds the exposed light: measured as the curve shows it.
      if (uTonemapped) c = uGamma * tonemapped(c);
      // The first pass meters the screen; the second takes the blocks' peaks and means as they are.
      float value = uSecond ? c.r : (uMetric == 1 ? dot(c, vec3(0.2126, 0.7152, 0.0722)) : uMetric == 2 ? perceived(c) : max(c.r, max(c.g, c.b)));
      peak = max(peak, value);
      sum += uSecond ? c.g : pow(value, 2.2);
    }
  }
  // The peak in red, which the next pass and the controller read; in green the mean of the linear light, for the
  // average meter's histogram (HIST_VS) and the metering overlay (metering.rs).
  oColor = vec4(peak, sum / float(uBlock * uBlock), peak, 1.0);
}";

/// The reduce pass's program, with the tonemappers and the perceived-brightness metric in.
pub fn reduce_fs() -> String {
    REDUCE_FS.replace("TONEMAPPERS", crate::postprocess::TONEMAPPERS).replace("PERCEIVED\n", PERCEIVED)
}

// aeMetering's Perceived brightness: how bright a pixel looks rather than how much light it sends, with the
// Helmholtz-Kohlrausch effect - a saturated colour looks brighter than a grey of the same luminance, red and blue the
// most, yellow the least - as Hellwig, Stolitzka and Fairchild model it (Color Res. Appl. 47, 2022, doi:10.1002/col.22793):
// J_HK = J + f(h) C^0.587, on Hellwig and Fairchild's revised CAM16 (Color Res. Appl. 47, 2022, doi:10.1002/col.22792),
// whose chroma it was fitted to - CAM16's own chroma is not it - as colour-science's hellwig2022.py implements them.
// What is metered is the luminance of a grey that looks as bright, so that a grey meters as Luminance does and the
// targets keep their meaning. uCamR/G/B: rows of linear sRGB to the adapted cone responses (CAT16 with the degree of
// adaptation, times 100), each row's sum in w (a grey's responses); uCamK: F_L / 100, c z, unused, A_w; uCamT: N_c,
// the H-K effect's strength (aePerceivedHk), unused, unused.
const PERCEIVED: &str = "vec3 camAdapt(vec3 x) {
  vec3 p = pow(uCamK.x * abs(x), vec3(0.42));
  return sign(x) * 400.0 * p / (p + 27.13) + 0.1;
}
float camA(vec3 ra) {
  return 2.0 * ra.r + ra.g + 0.05 * ra.b - 0.305;
}
float camJ(float a) {
  return 100.0 * pow(max(a / uCamK.w, 0.0), uCamK.y);
}
float perceived(vec3 c) {
  vec3 lin = pow(max(c, vec3(0.0)), vec3(2.2));
  float y = dot(lin, vec3(0.2126, 0.7152, 0.0722));
  if (y <= 1e-7) return 0.0;
  vec3 ra = camAdapt(vec3(dot(uCamR.xyz, lin), dot(uCamG.xyz, lin), dot(uCamB.xyz, lin)));
  float a = ra.r - 12.0 * ra.g / 11.0 + ra.b / 11.0;
  float b = (ra.r + ra.g - 2.0 * ra.b) / 9.0;
  float h = atan(b, a);
  float j = camJ(camA(ra));
  float et = 1.0 - 0.0582 * cos(h) - 0.0258 * cos(2.0 * h) - 0.1347 * cos(3.0 * h) + 0.0289 * cos(4.0 * h)
    - 0.1475 * sin(h) - 0.0308 * sin(2.0 * h) + 0.0385 * sin(3.0 * h) + 0.0096 * sin(4.0 * h);
  float chroma = 35.0 * 43.0 * uCamT.x * et * length(vec2(a, b)) / uCamK.w;
  float f = -0.160 * cos(h) + 0.132 * cos(2.0 * h) - 0.405 * sin(h) + 0.080 * sin(2.0 * h) + 0.792;
  float jhk = max(j + uCamT.y * f * pow(max(chroma, 0.0), 0.587), 1e-4);
  // The grey that looks as bright: Newton's steps on the grey's J against the log of its luminance, from the pixel's
  // own luminance. J goes as A^(c z), and each response's slope against the log of the light is the adaptation's own.
  for (int i = 0; i < 3; i++) {
    vec3 x = y * vec3(uCamR.w, uCamG.w, uCamB.w);
    vec3 p = pow(uCamK.x * x, vec3(0.42));
    vec3 g = 400.0 * p / (p + 27.13) + 0.1;
    vec3 gs = 400.0 * 0.42 * 27.13 * p / ((p + 27.13) * (p + 27.13));
    float ga = camA(g);
    float jg = camJ(ga);
    float slope = uCamK.y * (2.0 * gs.r + gs.g + 0.05 * gs.b) / max(ga, 1e-6);
    y *= exp(clamp(log(jhk / max(jg, 1e-4)) / max(slope, 0.05), -2.0, 2.0));
  }
  return pow(y, 1.0 / 2.2);
}
";

/// The viewing conditions CAM16 sees the screen under, from the perceived metric's knobs: the luminance the eye
/// adapts to in cd/m² (aePerceivedAdapt) and the room around the screen (aePerceivedSurround: dark, dim, average),
/// the background's relative luminance 20, the white the screen's D65. Returns uCamR, uCamG, uCamB, uCamK and uCamT.
pub fn cam_uniforms(n: &NativeSettings) -> [[f32; 4]; 5] {
    let la = n.ae_perceived_adapt.clamp(1.0, 1000.0);
    let (f, c, nc) = match n.ae_perceived_surround.round() as i32 {
        0 => (0.8, 0.525, 0.8),
        2 => (1.0, 0.69, 1.0),
        _ => (0.9, 0.59, 0.9),
    };
    const M16: [[f64; 3]; 3] = [[0.401288, 0.650173, -0.051461], [-0.250268, 1.204414, 0.045854], [-0.002079, 0.048952, 0.953127]];
    const SRGB: [[f64; 3]; 3] = [[0.4124, 0.3576, 0.1805], [0.2126, 0.7152, 0.0722], [0.0193, 0.1192, 0.9505]];
    const WHITE: [f64; 3] = [95.047, 100.0, 108.883];
    let mul = |m: &[[f64; 3]; 3], v: [f64; 3]| std::array::from_fn::<f64, 3, _>(|i| m[i][0] * v[0] + m[i][1] * v[1] + m[i][2] * v[2]);
    let rgb_w = mul(&M16, WHITE);
    let d = (f * (1.0 - (1.0 / 3.6) * ((-la - 42.0) / 92.0).exp())).clamp(0.0, 1.0);
    let dc: [f64; 3] = std::array::from_fn(|i| d * 100.0 / rgb_w[i] + 1.0 - d);
    let k = 1.0 / (5.0 * la + 1.0);
    let fl = 0.2 * k.powi(4) * 5.0 * la + 0.1 * (1.0 - k.powi(4)).powi(2) * (5.0 * la).cbrt();
    let nn: f64 = 20.0 / 100.0;
    let z = 1.48 + nn.sqrt();
    let adapt = |x: f64| {
        let p = (fl * x.abs() / 100.0).powf(0.42);
        x.signum() * 400.0 * p / (p + 27.13) + 0.1
    };
    let ra_w: [f64; 3] = std::array::from_fn(|i| adapt(rgb_w[i] * dc[i]));
    let aw = 2.0 * ra_w[0] + ra_w[1] + 0.05 * ra_w[2] - 0.305;
    // Linear sRGB (0 to 1) to the adapted cone responses: diag(D) M16 SRGB, times 100; and each row's sum.
    let rows: [[f32; 4]; 3] = std::array::from_fn(|i| {
        let row: [f64; 3] = std::array::from_fn(|j| (0..3).map(|k| M16[i][k] * SRGB[k][j]).sum::<f64>() * dc[i] * 100.0);
        [row[0] as f32, row[1] as f32, row[2] as f32, row.iter().sum::<f64>() as f32]
    });
    let hk = n.ae_perceived_hk.clamp(0.0, 4.0);
    [
        rows[0],
        rows[1],
        rows[2],
        [(fl / 100.0) as f32, (c * z) as f32, 0.0, aw as f32],
        [nc as f32, hk as f32, 0.0, 0.0],
    ]
}

// The average meter's histogram: a point per block of the first stage, scattered into one of 64 bins by the log of the
// block's mean light, between HIST_LO and HIST_HI stops, its weight the centre's share of the frame (as the eye's
// fovea counts for more), added up in a 64 x 1 float target.
pub const HIST_VS: &str = "#version 330 core
uniform sampler2D uBlocks;
uniform ivec2 uSize;
uniform float uCentre;
out float vWeight;
const float HIST_LO = -12.0;
const float HIST_HI = 4.0;
void main() {
  int i = int(gl_VertexID);
  ivec2 at = ivec2(i % uSize.x, i / uSize.x);
  float m = texelFetch(uBlocks, at, 0).g;
  float t = clamp((log2(max(m, 1e-6)) - HIST_LO) / (HIST_HI - HIST_LO), 0.0, 0.9999);
  float bin = floor(t * 64.0);
  gl_Position = vec4((bin + 0.5) / 64.0 * 2.0 - 1.0, 0.0, 0.0, 1.0);
  vec2 c = (vec2(at) + 0.5) / vec2(uSize) - 0.5;
  float d2 = dot(c, c) * 4.0;
  // A sixty-fourth each, so that the sums stay well within half floats.
  vWeight = mix(1.0, exp(-d2 * 1.5), uCentre) / 64.0;
}";

pub const HIST_FS: &str = "#version 330 core
in float vWeight;
out vec4 oColor;
void main() {
  oColor = vec4(vWeight, 0.0, 0.0, 1.0);
}";

// The controller, one texel: red the boost, green the peak (-1 before the first reading), blue the long-term stage.
// The blocks' peaks are 8 bits each, and the peak is the highest level that more than the allowed share of them
// reach, the quantile: found by halving the 256 levels eight times, counting the blocks at or above each. (A
// histogram of the levels would read them once, but an array of 256 counts in the program costs Vulkan's drivers
// scratch memory for every thread the GPU can hold, some 40 MB; the count is the same.)
//
// The boost is the eye's short-term adaptation, the pupil and the neural gain: seconds, within a set range. The
// long-term stage is the receptors' sensitivity, as Gran Turismo 7's auto exposure models it (Polyphony, SIGGRAPH
// 2025): tens of minutes, and it moves the goal the short-term stage aims at. It follows how far the boost sits in
// its range, from -1 (pulling as far as it may) to 1 (pushing as far as it may), and lowers the target by uLongRange
// times that: a scene that has needed pushing for a long while settles a little under the target, as the eye lets
// the night stay dark, and one that has needed pulling settles a little over it. (In the half-float state the Vulkan
// renderer falls back to on a GPU without filterable 32-bit floats, a step of a few millionths a frame is lost, and
// the stage barely moves: that fallback is not worth engineering around.)
pub const CONTROL_FS: &str = "#version 330 core
uniform sampler2D uBlocks;
uniform sampler2D uState;
uniform ivec2 uSize;
uniform bool uEnabled;
uniform float uTarget;
uniform float uMax;
uniform float uMaxPull;
uniform float uPullAbove;
uniform float uDt;
uniform float uQuantile;
uniform float uRise;
uniform float uFall;
uniform float uGain;
uniform float uLongTime;
uniform float uLongRange;
uniform float uRange;
uniform int uMeter;
uniform sampler2D uHist;
uniform float uMeanLow;
uniform float uMeanHigh;
uniform float uDeadband;
out vec4 oColor;
const float HIST_LO = -12.0;
const float HIST_HI = 4.0;
void main() {
  vec4 state = texelFetch(uState, ivec2(0), 0);
  float boost = state.r;
  float slow = state.b;
  if (!uEnabled) {
    boost -= boost * min(uDt / uFall, 1.0);
    slow -= slow * min(uDt / uFall, 1.0);
    oColor = vec4(boost, -1.0, slow, 1.0);
    return;
  }
  float peak;
  if (uMeter == 1) {
    // The average meter: the log-mean of the blocks' means between two percentiles of the histogram (HIST_VS), as the
    // eye adapts to the field's average, taken to the display's encoded value so that the target, the boost and the
    // readout mean what they mean for the highlights.
    float total = 0.0;
    for (int i = 0; i < 64; i++) {
      total += texelFetch(uHist, ivec2(i, 0), 0).r;
    }
    float lo = total * uMeanLow;
    float hi = total * uMeanHigh;
    float acc = 0.0;
    float kept = 0.0;
    float logs = 0.0;
    for (int i = 0; i < 64; i++) {
      float w = texelFetch(uHist, ivec2(i, 0), 0).r;
      float before = acc;
      acc += w;
      float keep = clamp(min(acc, hi) - max(before, lo), 0.0, w);
      kept += keep;
      logs += keep * (HIST_LO + (float(i) + 0.5) / 64.0 * (HIST_HI - HIST_LO));
    }
    float avg = kept > 0.0 ? logs / kept : HIST_LO;
    peak = pow(exp2(avg), 1.0 / 2.2);
  } else {
    int above = int(floor(float(uSize.x * uSize.y) * (1.0 - uQuantile)));
    int level = 0;
    int top = 255;
    while (level < top) {
      int mid = (level + top + 1) / 2;
      int reach = 0;
      for (int y = 0; y < uSize.y; y++) {
        for (int x = 0; x < uSize.x; x++) {
          int v = clamp(int(texelFetch(uBlocks, ivec2(x, y), 0).r / uRange * 255.0 + 0.5), 0, 255);
          reach += v >= mid ? 1 : 0;
        }
      }
      if (reach > above) {
        level = mid;
      } else {
        top = mid - 1;
      }
    }
    peak = float(level) / 255.0 * uRange;
  }
  // The long-term stage follows where the boost sits in its range, and moves the target.
  float demand = boost > 0.0 ? boost / max(uMax, 1e-3) : boost / max(uMaxPull, 1e-3);
  if (uLongTime > 0.0) slow += (clamp(demand, -1.0, 1.0) - slow) * min(uDt / uLongTime, 1.0);
  float target = uTarget - uLongRange * slow;
  // Below the target the exposure is pushed up (or a pull given back). Above it a push is given back, down to none;
  // only once the highlights clip, at uPullAbove, is the exposure pulled below the scene's own, down to uMaxPull.
  // Between the two, a pull holds.
  float error = target - peak;
  if (uMeter == 1) {
    // The average meter pushes and pulls alike, at the push's and the pull's pace, and not at all within the deadband.
    if (abs(error) < uDeadband) error = 0.0;
    boost += uGain * error * min(uDt / (error > 0.0 ? uRise : uFall), 1.0);
  } else if (error > 0.0) {
    boost += uGain * error * min(uDt / uRise, 1.0);
  } else if (peak >= uPullAbove) {
    boost += uGain * error * min(uDt / uFall, 1.0);
  } else if (boost > 0.0) {
    boost = max(boost + uGain * error * min(uDt / uFall, 1.0), 0.0);
  }
  oColor = vec4(clamp(boost, -max(uMaxPull, 0.0), max(uMax, 0.0)), peak, slow, 1.0);
}";

/// What auto exposure reads now, read back from the GPU: the peak once it has measured one, the boost it adds to the
/// exposure, and the long-term stage, from -1 (pulling as far as it may, for long) to 1 (pushing as far).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Reading {
    pub peak: Option<f64>,
    pub boost: f64,
    pub slow: f64,
}

/// A 1 x 1 RGBA32F texture and its framebuffer: no boost yet, and no peak.
struct Texel {
    tex: glow::Texture,
    fbo: glow::Framebuffer,
}

impl Texel {
    fn new(gl: &Gl) -> Self {
        unsafe {
            let tex = gl.create_texture().unwrap();
            gl.bind_texture(glow::TEXTURE_2D, Some(tex));
            gl.tex_image_2d(glow::TEXTURE_2D, 0, glow::RGBA32F as i32, 1, 1, 0, glow::RGBA, glow::FLOAT, glow::PixelUnpackData::Slice(None));
            gl.tex_parameter_i32(glow::TEXTURE_2D, glow::TEXTURE_MIN_FILTER, glow::NEAREST as i32);
            gl.tex_parameter_i32(glow::TEXTURE_2D, glow::TEXTURE_MAG_FILTER, glow::NEAREST as i32);
            let fbo = gl.create_framebuffer().unwrap();
            gl.bind_framebuffer(glow::FRAMEBUFFER, Some(fbo));
            gl.framebuffer_texture_2d(glow::FRAMEBUFFER, glow::COLOR_ATTACHMENT0, glow::TEXTURE_2D, Some(tex), 0);
            gl.clear_color(0.0, -1.0, 0.0, 1.0);
            gl.clear(glow::COLOR_BUFFER_BIT);
            gl.bind_framebuffer(glow::FRAMEBUFFER, None);
            Texel { tex, fbo }
        }
    }
}

/// The target the controller aims at this frame, as the display's encoded value over the paper white, and the meter
/// it runs (0 the highlights', 1 the average's): the highlights' target, or the average's mid-grey encoded, each
/// lifted under HDR by the brightness (hdr.rs).
pub fn targets(n: &NativeSettings, hdr: Option<&crate::hdr::Hdr>) -> (f32, i32) {
    if n.ae_meter.round() as i32 == 1 {
        // The mid-grey in the display's own scale, as the highlight targets are, so that the knob, the overlay's mean
        // and the boost all read alike; past 1 only HDR can follow.
        let t = n.ae_mean_target.clamp(0.0, 4.0) as f32;
        (hdr.map_or(t, |h| h.ae_target(t)), 1)
    } else {
        let t = n.ae_target() as f32;
        (hdr.map_or(t, |h| h.ae_target(t)), 0)
    }
}

pub struct AutoExposure {
    quad: glow::VertexArray,
    /// A vertex array with nothing in it, for the histogram's points, which take their place from gl_VertexID.
    bare: glow::VertexArray,
    reduce: Program,
    hist: Program,
    /// The average meter's histogram, 64 bins by 1.
    hist_target: Target,
    control: Program,
    stages: Option<(Target, Target)>,
    /// The middle step between the blocks and the zones, where a zone holds many blocks (zone_split).
    mid: Option<Target>,
    /// Whether the stages hold floats: they must, once the frame reaches past the paper white (hdr.rs).
    stages_float: bool,
    state: [Texel; 2],
    current: usize,
    /// Set to start again from no boost and no peak, as at the start, on the next update.
    pub fresh: bool,
    read_at: Option<Instant>,
    reading: Reading,
    /// The readout's buffer, and the fence of a read into it not yet taken.
    pack: Option<glow::Buffer>,
    pending: Option<glow::Fence>,
    /// The metering overlay (metering.rs): whether it wants the stages read back, the buffer and fence of such a
    /// read with the stages' sizes, and the last snapshot taken.
    pub metering: bool,
    meter_pack: Option<glow::Buffer>,
    meter_pending: Option<(glow::Fence, [i32; 4])>,
    snapshot: Option<crate::metering::Snapshot>,
    /// The cells' side in blocks and the screen's size, as last metered, for the snapshot.
    meter_block: i32,
    meter_screen: [i32; 2],
}

impl AutoExposure {
    pub fn new(gl: &Gl) -> Self {
        AutoExposure {
            quad: quad(gl),
            reduce: Program::new(
                gl,
                FULLSCREEN_VS,
                &reduce_fs(),
                &["aPos"],
                &[&["uSrc", "uSize", "uBlock", "uMetric", "uCamR", "uCamG", "uCamB", "uCamK", "uCamT", "uSecond", "uTonemapped", "uGamma"][..], &TONEMAP_UNIFORMS[..]].concat(),
            ),
            bare: unsafe { gl.create_vertex_array().unwrap() },
            hist: Program::new(gl, HIST_VS, HIST_FS, &[], &["uBlocks", "uSize", "uCentre"]),
            hist_target: Target::new(gl, 64, 1, true, glow::NEAREST),
            control: Program::new(
                gl,
                FULLSCREEN_VS,
                CONTROL_FS,
                &["aPos"],
                &["uBlocks", "uState", "uSize", "uEnabled", "uTarget", "uMax", "uMaxPull", "uPullAbove", "uDt", "uQuantile", "uRise", "uFall", "uGain", "uLongTime", "uLongRange", "uRange", "uMeter", "uHist", "uMeanLow", "uMeanHigh", "uDeadband"],
            ),
            stages: None,
            mid: None,
            stages_float: false,
            state: [Texel::new(gl), Texel::new(gl)],
            current: 0,
            fresh: false,
            read_at: None,
            reading: Reading::default(),
            pack: None,
            pending: None,
            metering: false,
            meter_pack: None,
            meter_pending: None,
            snapshot: None,
            meter_block: 1,
            meter_screen: [1, 1],
        }
    }

    /// The last snapshot of the stages the metering overlay asked for, with the latest reading.
    pub fn take_snapshot(&mut self) -> Option<crate::metering::Snapshot> {
        let mut s = self.snapshot.take()?;
        s.reading = self.reading;
        Some(s)
    }

    /// The texture whose red is the boost the composite draws with this frame.
    pub fn boost_texture(&self) -> glow::Texture {
        self.state[self.current].tex
    }

    /// The two passes' targets, for a screen of `width` x `height` and cells of `cell` = `BLOCK` x `block` pixels.
    fn resize(&mut self, gl: &Gl, width: i32, height: i32, block: i32, float: bool) {
        let w1 = (width + BLOCK - 1) / BLOCK;
        let h1 = (height + BLOCK - 1) / BLOCK;
        let w2 = (w1 + block - 1) / block;
        let h2 = (h1 + block - 1) / block;
        let f = zone_split(block);
        let (wm, hm) = ((w1 + f - 1) / f, (h1 + f - 1) / f);
        let mid_fits = match &self.mid {
            Some(m) => f > 1 && m.width == wm && m.height == hm,
            None => f == 1,
        };
        if self.stages_float == float && mid_fits && self.stages.as_ref().is_some_and(|(a, b)| a.width == w1 && a.height == h1 && b.width == w2 && b.height == h2) {
            return;
        }
        if let Some((a, b)) = self.stages.take() {
            a.release(gl);
            b.release(gl);
        }
        if let Some(m) = self.mid.take() {
            m.release(gl);
        }
        self.stages = Some((Target::new(gl, w1, h1, float, glow::NEAREST), Target::new(gl, w2, h2, float, glow::NEAREST)));
        self.mid = (f > 1).then(|| Target::new(gl, wm, hm, float, glow::NEAREST));
        self.stages_float = float;
    }

    /// Measures `screen`, the composite just drawn, and moves the boost on by `dt_sec`, for the next frame's composite.
    /// Once AE is off the boost eases back to nothing. Leaves no vertex array bound and an offscreen target bound.
    /// `tonemapped`, under a native tonemapper, is _Gamma: the screen holds the exposed light, which is measured as the
    /// curve shows it.
    /// Under `hdr` (hdr.rs) the frame reaches past the paper white: the stages hold floats, the peak is quantised over
    /// the whole range - the encoded scale's, `Hdr::top` - the target sits where the HDR brightness puts it, and the
    /// pull waits for the highlights to reach the display's peak, since in HDR they are meant to pass the white.
    #[allow(clippy::too_many_arguments)]
    pub fn update(&mut self, gl: &Gl, settings: &NativeSettings, screen: &Target, dt_sec: f64, tonemapped: Option<f64>, gt7: &crate::postprocess::Gt7Lut, hdr: Option<&crate::hdr::Hdr>) {
        let enabled = settings.ae_enabled != 0.0;
        let range = hdr.map_or(1.0, |h| h.range());
        let top = hdr.map_or(1.0, |h| h.top());
        let (target, meter) = targets(settings, hdr);
        let block = zone_blocks(settings, screen.width);
        self.meter_block = block;
        self.meter_screen = [screen.width, screen.height];
        self.resize(gl, screen.width, screen.height, block, range > 1.0);
        let (a, b) = self.stages.as_ref().unwrap();
        unsafe {
            gl.disable(glow::BLEND);
            gl.bind_vertex_array(Some(self.quad));
            gl.active_texture(glow::TEXTURE0);
            if enabled {
                let r = &self.reduce;
                gl.use_program(Some(r.prog));
                gl.uniform_1_i32(r.u("uSrc"), 0);
                gl.uniform_1_f32(r.u("uGamma"), tonemapped.unwrap_or(1.0) as f32);
                set_tonemap(gl, r, settings, gt7, range);
                for (name, v) in ["uCamR", "uCamG", "uCamB", "uCamK", "uCamT"].into_iter().zip(cam_uniforms(settings)) {
                    gl.uniform_4_f32(r.u(name), v[0], v[1], v[2], v[3]);
                }
                // The screen to blocks; then, for the highlights' controller and the metering overlay, the blocks to
                // zones - in two steps where a zone holds many (zone_split). The average meter reads the blocks alone.
                let mut passes = vec![(screen, a, BLOCK, settings.ae_metering.round().clamp(0.0, 2.0) as i32)];
                if meter == 0 || self.metering {
                    match &self.mid {
                        Some(m) => {
                            let f = zone_split(block);
                            passes.push((a, m, f, 0));
                            passes.push((m, b, block / f, 0));
                        }
                        None => passes.push((a, b, block, 0)),
                    }
                }
                for (src, dst, size, metric) in passes {
                    dst.bind(gl);
                    gl.uniform_2_i32(r.u("uSize"), src.width, src.height);
                    gl.uniform_1_i32(r.u("uBlock"), size);
                    gl.uniform_1_i32(r.u("uMetric"), metric);
                    // Only the first pass reads the screen; the second reads its peaks and means.
                    gl.uniform_1_i32(r.u("uTonemapped"), (tonemapped.is_some() && std::ptr::eq(src, screen)) as i32);
                    gl.uniform_1_i32(r.u("uSecond"), (!std::ptr::eq(src, screen)) as i32);
                    gl.bind_texture(glow::TEXTURE_2D, Some(src.tex));
                    gl.draw_arrays(glow::TRIANGLE_STRIP, 0, 4);
                }
                if meter == 1 {
                    // The average meter's histogram: the blocks scattered into its bins, added up.
                    let h = &self.hist;
                    self.hist_target.bind(gl);
                    gl.clear_color(0.0, 0.0, 0.0, 0.0);
                    gl.clear(glow::COLOR_BUFFER_BIT);
                    gl.enable(glow::BLEND);
                    gl.blend_func(glow::ONE, glow::ONE);
                    gl.use_program(Some(h.prog));
                    gl.uniform_1_i32(h.u("uBlocks"), 0);
                    gl.uniform_2_i32(h.u("uSize"), a.width, a.height);
                    gl.uniform_1_f32(h.u("uCentre"), settings.ae_centre_weight.clamp(0.0, 1.0) as f32);
                    gl.bind_texture(glow::TEXTURE_2D, Some(a.tex));
                    gl.bind_vertex_array(Some(self.bare));
                    gl.draw_arrays(glow::POINTS, 0, a.width * a.height);
                    gl.disable(glow::BLEND);
                    gl.bind_vertex_array(Some(self.quad));
                }
            }
            // Starting again: the state as Texel::new leaves it.
            if std::mem::take(&mut self.fresh) {
                gl.bind_framebuffer(glow::FRAMEBUFFER, Some(self.state[self.current].fbo));
                gl.viewport(0, 0, 1, 1);
                gl.clear_color(0.0, -1.0, 0.0, 1.0);
                gl.clear(glow::COLOR_BUFFER_BIT);
                self.reading = Reading::default();
            }
            let c = &self.control;
            let next = 1 - self.current;
            gl.bind_framebuffer(glow::FRAMEBUFFER, Some(self.state[next].fbo));
            gl.viewport(0, 0, 1, 1);
            gl.use_program(Some(c.prog));
            gl.uniform_1_i32(c.u("uBlocks"), 0);
            gl.uniform_1_i32(c.u("uState"), 1);
            gl.uniform_2_i32(c.u("uSize"), b.width, b.height);
            gl.uniform_1_i32(c.u("uEnabled"), enabled as i32);
            gl.uniform_1_f32(c.u("uTarget"), target);
            gl.uniform_1_f32(c.u("uMax"), settings.ae_max_push as f32);
            gl.uniform_1_f32(c.u("uMaxPull"), settings.ae_max_pull as f32);
            gl.uniform_1_f32(c.u("uPullAbove"), settings.ae_pull_above as f32 * top);
            gl.uniform_1_f32(c.u("uDt"), dt_sec as f32);
            gl.uniform_1_f32(c.u("uQuantile"), settings.ae_percentile.clamp(0.0, 1.0) as f32);
            gl.uniform_1_f32(c.u("uRise"), settings.ae_push_time.max(0.01) as f32);
            gl.uniform_1_f32(c.u("uFall"), settings.ae_pull_time.max(0.01) as f32);
            gl.uniform_1_f32(c.u("uGain"), GAIN);
            gl.uniform_1_f32(c.u("uLongTime"), (settings.ae_long_minutes * 60.0) as f32);
            gl.uniform_1_f32(c.u("uLongRange"), settings.ae_long_range as f32);
            gl.uniform_1_f32(c.u("uRange"), top);
            gl.uniform_1_i32(c.u("uMeter"), meter);
            gl.uniform_1_i32(c.u("uHist"), 2);
            let (low, high) = mean_band(settings);
            gl.uniform_1_f32(c.u("uMeanLow"), low);
            gl.uniform_1_f32(c.u("uMeanHigh"), high);
            gl.uniform_1_f32(c.u("uDeadband"), settings.ae_mean_deadband.max(0.0) as f32);
            gl.active_texture(glow::TEXTURE2);
            gl.bind_texture(glow::TEXTURE_2D, Some(self.hist_target.tex));
            gl.active_texture(glow::TEXTURE0);
            gl.bind_texture(glow::TEXTURE_2D, Some(b.tex));
            gl.active_texture(glow::TEXTURE1);
            gl.bind_texture(glow::TEXTURE_2D, Some(self.state[self.current].tex));
            gl.draw_arrays(glow::TRIANGLE_STRIP, 0, 4);
            gl.active_texture(glow::TEXTURE0);
            gl.bind_vertex_array(None);
            self.current = next;
        }
    }

    /// The peak, if AE has measured one, and the boost, read back for the panel or the overlay at most every half
    /// second. The read goes into a pixel buffer, behind a fence, and is taken a later frame, once the GPU has passed
    /// the fence: nothing waits for it.
    pub fn readout(&mut self, gl: &Gl) -> Reading {
        unsafe {
            // The stages' read, once the GPU has passed its fence: the cells, and the blocks' peaks and means.
            if let (Some((fence, [w1, h1, w2, h2])), Some(pack)) = (self.meter_pending, self.meter_pack) {
                let state = gl.client_wait_sync(fence, 0, 0);
                if state == glow::ALREADY_SIGNALED || state == glow::CONDITION_SATISFIED {
                    let (n1, n2) = ((w1 * h1) as usize, (w2 * h2) as usize);
                    let mut bytes = vec![0u8; (n1 + n2) * 16];
                    gl.bind_buffer(glow::PIXEL_PACK_BUFFER, Some(pack));
                    gl.get_buffer_sub_data(glow::PIXEL_PACK_BUFFER, 0, &mut bytes);
                    gl.bind_buffer(glow::PIXEL_PACK_BUFFER, None);
                    let f = |i: usize| f32::from_ne_bytes(bytes[4 * i..4 * i + 4].try_into().unwrap());
                    self.snapshot = Some(crate::metering::Snapshot {
                        blocks_max: (0..n1).map(|i| f(4 * i)).collect(),
                        blocks_mean: (0..n1).map(|i| f(4 * i + 1)).collect(),
                        blocks_w: w1 as usize,
                        blocks_h: h1 as usize,
                        cells: (0..n2).map(|i| f(4 * (n1 + i))).collect(),
                        cells_mean: (0..n2).map(|i| f(4 * (n1 + i) + 1)).collect(),
                        cells_w: w2 as usize,
                        cells_h: h2 as usize,
                        cell_px: (self.meter_block * BLOCK) as u32,
                        screen: [self.meter_screen[0] as u32, self.meter_screen[1] as u32],
                        reading: self.reading,
                    });
                }
                if state != glow::TIMEOUT_EXPIRED {
                    gl.delete_sync(fence);
                    self.meter_pending = None;
                }
            }
            if let (Some(fence), Some(pack)) = (self.pending, self.pack) {
                let state = gl.client_wait_sync(fence, 0, 0);
                if state == glow::ALREADY_SIGNALED || state == glow::CONDITION_SATISFIED {
                    let mut texel = [0u8; 16];
                    gl.bind_buffer(glow::PIXEL_PACK_BUFFER, Some(pack));
                    gl.get_buffer_sub_data(glow::PIXEL_PACK_BUFFER, 0, &mut texel);
                    gl.bind_buffer(glow::PIXEL_PACK_BUFFER, None);
                    gl.delete_sync(fence);
                    self.pending = None;
                    let f = |i: usize| f32::from_ne_bytes(texel[4 * i..4 * i + 4].try_into().unwrap()) as f64;
                    let peak = f(1);
                    self.reading = Reading { peak: (peak >= 0.0).then_some(peak), boost: f(0), slow: f(2) };
                } else if state == glow::WAIT_FAILED {
                    gl.delete_sync(fence);
                    self.pending = None;
                }
            }
            let every = if self.metering { crate::metering::READOUT_SEC } else { READOUT_SEC };
            if self.pending.is_some() || self.read_at.is_some_and(|t| t.elapsed().as_secs_f64() < every) {
                return self.reading;
            }
            self.read_at = Some(Instant::now());
            if let (true, None, Some((a, b))) = (self.metering, self.meter_pending, self.stages.as_ref()) {
                let dims = [a.width, a.height, b.width, b.height];
                let size = (a.width * a.height + b.width * b.height) * 16;
                let pack = match self.meter_pack {
                    Some(p) => p,
                    None => {
                        let p = gl.create_buffer().unwrap();
                        self.meter_pack = Some(p);
                        p
                    }
                };
                gl.bind_buffer(glow::PIXEL_PACK_BUFFER, Some(pack));
                gl.buffer_data_size(glow::PIXEL_PACK_BUFFER, size, glow::STREAM_READ);
                gl.bind_framebuffer(glow::READ_FRAMEBUFFER, Some(a.fbo));
                gl.read_pixels(0, 0, a.width, a.height, glow::RGBA, glow::FLOAT, glow::PixelPackData::BufferOffset(0));
                gl.bind_framebuffer(glow::READ_FRAMEBUFFER, Some(b.fbo));
                gl.read_pixels(0, 0, b.width, b.height, glow::RGBA, glow::FLOAT, glow::PixelPackData::BufferOffset((a.width * a.height * 16) as u32));
                gl.bind_framebuffer(glow::READ_FRAMEBUFFER, None);
                gl.bind_buffer(glow::PIXEL_PACK_BUFFER, None);
                if let Ok(fence) = gl.fence_sync(glow::SYNC_GPU_COMMANDS_COMPLETE, 0) {
                    self.meter_pending = Some((fence, dims));
                }
            }
            let pack = match self.pack {
                Some(p) => p,
                None => {
                    let Ok(p) = gl.create_buffer() else { return self.reading };
                    gl.bind_buffer(glow::PIXEL_PACK_BUFFER, Some(p));
                    gl.buffer_data_size(glow::PIXEL_PACK_BUFFER, 16, glow::STREAM_READ);
                    self.pack = Some(p);
                    p
                }
            };
            gl.bind_buffer(glow::PIXEL_PACK_BUFFER, Some(pack));
            gl.bind_framebuffer(glow::READ_FRAMEBUFFER, Some(self.state[self.current].fbo));
            gl.read_pixels(0, 0, 1, 1, glow::RGBA, glow::FLOAT, glow::PixelPackData::BufferOffset(0));
            gl.bind_framebuffer(glow::READ_FRAMEBUFFER, None);
            gl.bind_buffer(glow::PIXEL_PACK_BUFFER, None);
            self.pending = gl.fence_sync(glow::SYNC_GPU_COMMANDS_COMPLETE, 0).ok();
        }
        self.reading
    }
}
