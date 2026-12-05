//! What lights the wave through its own shading - the native app's own. The console's wave program (`spline.rs`'s
//! lines1.vpo and lines1.fpo, re-authored) works out a light for each pixel and writes it as _Encode holds it; the
//! app's own lights on the wave - the sun's glint (`sunglint.rs`), the disco ball's spots (`disco.rs`), Nagare-maru's
//! wake (`maru.rs`) - can be drawn as a gain on that very light, so that they keep the wave's own look: its stripes,
//! its rim, its fade towards its edges, its tint, the tone curve and the glare, all of which a pass added over the
//! finished frame goes round.
//!
//! The program here is the console's with a few lines more, made from its text so that the two cannot drift apart:
//! the vertex program also hands on each vertex's place in the world, worked back from its clip space, and the
//! surface's normal there (`sunglint.rs` has how); the fragment program takes the light times one plus each light's
//! share. While none of them shines (`WaveLight::any`) the console's own program draws the wave, untouched, and this
//! one is not even compiled.

use crate::disco::{EYE_Z, TAN_HALF_FOV};
use crate::settings::NativeSettings;
use crate::spline::{WAVE_FS, WAVE_VS};
use crate::sunglint::{Clouds, SunGlint, SUN_SHADE, Z_OVER_W};

/// The uniforms the lit program has: the console's, then the lights'.
pub const UNIFORMS: &[&str] = &[
    "uStripes", "uFresLut", "uEncode", "uMipmapBias", "uBrightness", "uFresnel", "uSpacing", "uThinness", "uDolly", "uFourthWall", "uFourthWallOn",
    "uClip", "uSun", "uSunLook", "uGobo", "uBall", "uPX", "uPY", "uPZ", "uRange", "uSpots", "uWakeAt", "uWake",
    "uCloud", "uCloudLook", "uCaustic", "uCausticB", "uRippleA", "uRippleB", "uGlassLook",
];

// The clouds before the sun are worked out here, a vertex at a time: they are soft, and the mesh is fine.
const VS_DECLARED: &str = "uniform vec4 uClip;
out vec3 vWorld;
out vec3 vNormalW;
out float vShade;
SUN_SHADE";

fn vs_declared() -> String {
    VS_DECLARED.replace("SUN_SHADE", SUN_SHADE)
}

const VS_BODY: &str = "  vWorld = vec3(aPos.x * uClip.z / uClip.x, aPos.y / uClip.x, uClip.y - aPos.w);
  vNormalW = vec3(aNormal.x * uClip.x / uClip.z, aNormal.y * uClip.x, -aNormal.z * uClip.w);
  vShade = sunShade(vWorld);
";

// uClip: the camera's p11, the eye's z, the aspect, and the clip z's slope over w. uSun: the way to the sun; uSunLook:
// its gain, the sheen's sharpness, and how much the edge-on mist counts. The ball's pattern as the disco's lit wave
// reads it (uGobo through uBall, uPX..uPZ, uRange), uSpots.x its gain, the light's reach in it. uWakeAt: the boat's
// place in the world and its length; uWake: the wake's strength, the time, and how many boat lengths it trails.
// uCloud and uCloudLook: the clouds before the sun (sunglint.rs's SUN_SHADE). uCaustic: the
// caustics' strength, the size of their net, how deep the light is gathered and how much of a second net is
// blended in; uCausticB: how deep that second net's light is gathered; uRippleA and uRippleB: the six
// ripples' phases, and in their fourth parts the slant of the sun's rays (its x and y over its z). uGlassLook: whether the glass's depth is written, and how deep it may read edge on.
/// How much glass the fourth channel holds at its most, in the sheet's own thickness: two layers of the sheet seen
/// as far edge on as waveGlassEdge lets them read.
pub const GLASS_DEPTH_MOST: f32 = 24.0;

const FS_DECLARED: &str = "in vec3 vWorld;
in vec3 vNormalW;
in float vShade;
uniform vec4 uClip;
uniform vec3 uSun;
uniform vec4 uSunLook;
uniform sampler2D uGobo;
uniform vec3 uBall;
uniform vec3 uPX;
uniform vec3 uPY;
uniform vec3 uPZ;
uniform vec4 uRange;
uniform vec2 uSpots;
uniform vec4 uWakeAt;
uniform vec4 uWake;
uniform vec4 uCaustic;
uniform vec4 uCausticB;
uniform vec4 uRippleA;
uniform vec4 uRippleB;
uniform vec4 uGlassLook;
uniform vec4 uCloud;
uniform vec4 uCloudLook;
CAUSTIC
float glassHash(vec2 p) {
  p = fract(p * vec2(0.1031, 0.1030));
  p += dot(p, p.yx + 33.33);
  return fract((p.x + p.y) * p.x);
}
float wakeHash(vec2 p) {
  p = fract(p * vec2(443.897, 441.423));
  p += dot(p, p.yx + 19.19);
  return fract((p.x + p.y) * p.x);
}
float wakeNoise(vec2 p) {
  vec2 i = floor(p);
  vec2 f = fract(p);
  f = f * f * (3.0 - 2.0 * f);
  return mix(mix(wakeHash(i), wakeHash(i + vec2(1.0, 0.0)), f.x), mix(wakeHash(i + vec2(0.0, 1.0)), wakeHash(i + vec2(1.0, 1.0)), f.x), f.y);
}
";

/// The lit fragment program's declarations, the caustics' functions put in.
fn fs_declared() -> String {
    FS_DECLARED.replace("CAUSTIC\n", CAUSTIC)
}

/// The caustics' functions, which the light in the water behind the wave (shafts.rs) shares: it needs uCaustic,
/// uCausticB, uRippleA and uRippleB declared before it.
pub const CAUSTIC: &str = "// The caustics (sunCaustics): the light under a rippled surface. Each ripple's slope bends the sun's rays a little,
// and where neighbouring rays are bent together the light gathers into bright lines: the light at a place is one
// over how far the rays that land there were spread, the determinant of where they land against where they left.
// The place a ray left is found by a step back from where it landed; g is the surface's slope and hs its curvature
// (xx, yy, xy), the five ripples' summed, their ways a golden angle apart and each finer than the last.
void ripple(vec2 d, float k, float phase, vec2 q, inout vec2 g, inout vec3 hs) {
  float ph = dot(d, q) * k + phase;
  g += d * (cos(ph) / k);
  hs -= sin(ph) * vec3(d.x * d.x, d.y * d.y, d.x * d.y);
}
vec3 ripples(vec2 q, out vec2 g) {
  g = vec2(0.0);
  vec3 hs = vec3(0.0);
  ripple(vec2(0.764842, 0.644218), 1.000000, uRippleA.x, q, g, hs);
  ripple(vec2(-0.999134, 0.041618), 1.410000, uRippleA.y, q, g, hs);
  ripple(vec2(0.708618, -0.705593), 1.820000, uRippleA.z, q, g, hs);
  ripple(vec2(-0.045891, 0.998946), 2.230000, uRippleB.x, q, g, hs);
  ripple(vec2(-0.640940, -0.767591), 2.640000, uRippleB.y, q, g, hs);
  return hs;
}
// The light at a place, its rays gathered from a step focus back along the slope g0 found there.
float gathered(vec2 at, vec2 g0, float focus) {
  vec2 g;
  vec3 hs = ripples(at - focus * g0, g);
  float det = (1.0 + focus * hs.x) * (1.0 + focus * hs.y) - focus * focus * hs.z * hs.z;
  return min(inversesqrt(det * det + 0.04) / 1.17, 4.0);
}
// The net, and blended into it as far as sunCausticBlend says a second one gathered at another depth: the same
// ripples' light, thin bright lines over broad soft ones, as the light lies at two depths at once.
float caustic(vec2 at) {
  vec2 g;
  ripples(at, g);
  float c = gathered(at, g, uCaustic.z);
  if (uCaustic.w > 0.0) {
    c = mix(c, gathered(at, g, uCausticB.x), uCaustic.w);
  }
  return c;
}
";

const FS_BODY: &str = "  // The native app's lights, each a gain on the console's own light (wavelight.rs).
  vec3 nw = normalize(vNormalW);
  vec3 vw = normalize(vec3(0.0, 0.0, uClip.y) - vWorld);
  float mist = clamp(0.6 / max(abs(dot(nw, vw)), 0.05), 1.0, 3.0);
  float gain = 1.0;
  // How much of the sun's light gets through the clouds here (sunClouds): 1 under a clear sky.
  float shade = vShade;
  if (uSunLook.x > 0.0) {
    // The sun's glint: a sheen where the sheet's face bisects the way to the sun and the way to the eye.
    vec3 h = normalize(uSun + vw + vec3(0.0, 1e-4, 0.0));
    gain += uSunLook.x * pow(abs(dot(nw, h)), uSunLook.y) * mix(1.0, mist, uSunLook.z) * shade;
  }
  if (uSpots.x > 0.0) {
    // The disco ball's spots: its pattern through its frustum, falling off as the square of the distance, the sheet
    // scattering it back and letting it through, as the lit wave's pass has it (disco.rs).
    vec3 toP = vWorld - uBall;
    float d2 = max(dot(toP, toP), 0.04);
    vec3 l = toP * inversesqrt(d2);
    float z = dot(l, uPZ);
    if (z > 0.02) {
      vec2 uv = (vec2(dot(l, uPX), dot(l, uPY)) / z - uRange.xy) / (uRange.zw - uRange.xy);
      if (all(greaterThanEqual(uv, vec2(0.0))) && all(lessThanEqual(uv, vec2(1.0)))) {
        vec3 g = textureLod(uGobo, uv, 0.0).rgb;
        vec3 glow = vec3(0.0);
        for (int i = 0; i < 16; i++) {
          float a = float(i) * 2.39996;
          glow += textureLod(uGobo, uv + vec2(cos(a), sin(a)) * sqrt((float(i) + 0.5) / 16.0) * (12.0 / 1024.0), 0.0).rgb;
        }
        g += glow * (0.5 / 16.0);
        float back = abs(dot(nw, l));
        float through = pow(max(dot(l, vw), 0.0), 6.0);
        gain += dot(g, vec3(0.2126, 0.7152, 0.0722)) * (uSpots.x / d2) * (0.6 * back + 0.9 * through) * mist;
      }
    }
  }
  if (uWake.x > 0.0) {
    // Nagare-maru's wake, as a ship's is made up. Two arms open behind the stern at a ship's angle, short crests
    // feathering along them, and a fainter pair inside them; between the arms the transverse waves follow the boat,
    // bowed back towards its track; straight behind lies the churned water, broken up and flecked with foam that
    // drifts back and thins; and at the bow a small wave stands. All of it fades with the distance. In boat
    // lengths, behind the boat's middle and to the side; the water under the boat, which its glass shows, is left
    // as it is.
    vec3 rel = (vWorld - uWakeAt.xyz) / uWakeAt.w;
    float behind = -rel.x;
    float side = abs(rel.z);
    float t = uWake.y;
    float wake = 0.0;
    if (behind > 0.25) {
      float s = max(behind - 0.45, 0.0);
      float open = smoothstep(0.25, 0.7, behind);
      float fade = exp(-s / uWake.z) * open;
      float edge = 0.36 * s + 0.16;
      float arm = exp(-pow((side - edge) / (0.10 + 0.05 * s), 2.0));
      float feather = pow(0.5 + 0.5 * cos(6.2832 * (1.6 * s - 2.2 * side) - t * 5.0), 2.0);
      float inner = exp(-pow((side - 0.19 * s - 0.11) / (0.06 + 0.03 * s), 2.0));
      float within = 1.0 - smoothstep(0.55 * edge, edge, side);
      float across = pow(0.5 + 0.5 * cos(6.2832 * (1.25 * s + 0.9 * side * side / (s + 0.6)) - t * 4.0), 3.0);
      float track = exp(-side * side * 30.0);
      float rough = wakeNoise(vec2(s * 7.0 - t * 1.6, rel.z * 16.0)) * 0.65 + wakeNoise(vec2(s * 17.0 - t * 2.7, rel.z * 37.0 + 3.1)) * 0.35;
      float churn = track * exp(-s * 0.9) * (0.35 + 1.1 * rough);
      float foam = smoothstep(0.72, 0.9, wakeNoise(vec2(s * 26.0 - t * 3.3, rel.z * 55.0 + 7.7))) * exp(-side * side * 14.0) * exp(-s * 0.6);
      wake = fade * (1.5 * arm * (0.45 + 0.55 * feather) + 0.45 * inner + 0.3 * within * across * exp(-s * 0.35) + 0.5 * churn + 0.7 * foam);
    } else if (behind < -0.3) {
      float ahead = -behind;
      wake = 0.55 * exp(-pow((ahead - 0.5 - 0.5 * side) / 0.07, 2.0)) * exp(-side * side * 5.0) * smoothstep(0.3, 0.42, ahead);
    }
    gain += uWake.x * wake;
  }
  light *= gain;
  if (uCaustic.x > 0.0) {
    // The sun's light through rippled water, along its rays - a place and all behind it along a ray share the net's
    // light: a little more of the wave's light along the net's lines, a little less between them. (Laid on the sheet
    // from above, the net would be drawn out into strokes: the sheet lies flat and is seen nearly edge on.)
    vec2 slant = vec2(uRippleA.w, uRippleB.w);
    light *= max(1.0 + uCaustic.x * shade * (caustic((vWorld.xy - slant * vWorld.z) * uCaustic.y) - 1.0), 0.0);
  }
  if (uCloud.x > 0.0) {
    // And the wave's own light under a cloud, as far as sunCloudShade says.
    light *= mix(1.0, shade, uCloudLook.x);
  }
";

// After the console's last line: how much glass the eye looks through here (waveGlass), in the fourth channel - the
// sheet's thickness over how square it faces the eye, thinning towards its edges as its light does, as deep edge on
// as uGlassLook.y lets it read; dithered, since 8 bits step coarsely over a smooth slope.
const FS_TAIL: &str = "  if (uGlassLook.x > 0.0) {
    float depth = vParams.w * min(1.0 / max(abs(dot(nw, vw)), 1e-3), uGlassLook.y) / uGlassLook.z;
    oColor.a = max(depth + (glassHash(gl_FragCoord.xy) - 0.5) / 255.0, 0.0);
  }
";

/// The lit program's vertex program: the console's, handing on each vertex's place and normal in the world.
pub fn vs() -> String {
    let declared = vs_declared();
    WAVE_VS.replacen("out vec4 vParams;\n", &format!("out vec4 vParams;\n{declared}"), 1).replacen("  vec4 pos = vec4(aPos.xy,", &format!("{VS_BODY}  vec4 pos = vec4(aPos.xy,"), 1)
}

/// The lit program's fragment program: the console's, its light taken times the lights' gain before it is encoded.
pub fn fs() -> String {
    let declared = fs_declared();
    let fs = WAVE_FS.replacen("out vec4 oColor;\n", &format!("{declared}out vec4 oColor;\n"), 1).replacen("  int n = int(clamp(floor(light * 4096.0)", &format!("{FS_BODY}  int n = int(clamp(floor(light * 4096.0)"), 1);
    let end = fs.rfind('}').expect("the program's last brace");
    format!("{}{FS_TAIL}{}", &fs[..end], &fs[end..])
}

/// The caustics on the wave (sunCaustics): how strong, the net's scale in the world, how deep the light is gathered,
/// how much of a second net is blended in and how deep its light is gathered, the six ripples' phases at this
/// moment, and the slant of the sun's rays.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Caustics {
    pub strength: f32,
    pub scale: f32,
    pub focus: f32,
    pub blend: f32,
    pub focus2: f32,
    pub phases: [f32; 6],
    pub slant: [f32; 2],
}

impl Caustics {
    /// The caustics under `glint`'s sun at `now` seconds of the scene's clock: None with them off. They go with the
    /// sun's height; the scene's fade is in the wave's light already.
    pub fn new(s: &NativeSettings, glint: &SunGlint, now: f64) -> Option<Self> {
        let strength = s.sun_caustics.clamp(0.0, 1.0) as f32 * glint.up;
        if strength <= 0.0 {
            return None;
        }
        let (scale, phases) = (net_scale(s.sun_caustic_size), ripple_phases(s, now));
        let (blend, focus2) = (s.sun_caustic_blend.clamp(0.0, 1.0) as f32, s.sun_caustic_focus2.clamp(0.05, 1.5) as f32);
        Some(Caustics { strength, scale, focus: focus(s, now) as f32, blend, focus2, phases, slant: [glint.sun[0] / glint.sun[2], glint.sun[1] / glint.sun[2]] })
    }
}

/// How deep the light is gathered at `now` seconds of the scene's clock: sunCausticFocus, moved toward
/// sunCausticFocus2 by sunCausticFocusMix - held there, or with sunCausticFocusSway swung out to it and back over
/// that many seconds, eased at both ends, the cycle's place kept in doubles. With the mix at 0 it is sunCausticFocus
/// to the bit.
fn focus(s: &NativeSettings, now: f64) -> f64 {
    let (a, b) = (s.sun_caustic_focus.clamp(0.05, 1.5), s.sun_caustic_focus2.clamp(0.05, 1.5));
    let mut mix = s.sun_caustic_focus_mix.clamp(0.0, 1.0);
    let sway = s.sun_caustic_focus_sway.max(0.0);
    if sway > 0.0 {
        mix *= 0.5 - 0.5 * (std::f64::consts::TAU * (now.max(0.0) % sway) / sway).cos();
    }
    a + (b - a) * mix
}

/// The net's scale in the world for cells `size` of the screen's height across where the wave lies: they are about
/// 3.8 of the ripples' own units across.
pub fn net_scale(size: f64) -> f32 {
    3.8 / (size.max(0.005) as f32 * crate::sunglint::SHEET_HIGH)
}

/// The ripples' phases at `now` seconds of the scene's clock (sunCausticSpeed): each runs at its own rate, and its
/// phase is kept within a turn here, in doubles, so that days of running cost the program's floats nothing. (Five
/// of them; the sixth place is spare.)
pub fn ripple_phases(s: &NativeSettings, now: f64) -> [f32; 6] {
    let t = now * s.sun_caustic_speed.max(0.0);
    std::array::from_fn(|i| ((t * (0.7 + 0.31 * i as f64) + 1.7 * i as f64) % std::f64::consts::TAU) as f32)
}

/// The wave as tinted glass (waveGlass): what each colour loses to a thickness of the sheet by the glass's own
/// colour, how many times the wave's own colour a thickness takes (waveGlassOwnColour; postprocess.rs has what that
/// colour is), and how many times deeper the sheet may read edge on.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Glass {
    pub absorb: [f32; 3],
    pub own: f32,
    pub edge: f32,
}

impl Glass {
    /// None with the glass off: a thick piece lets waveGlassRed, Green and Blue through - or the wave's own colour,
    /// as far as waveGlassOwnColour says, the two mixed as glasses laid on one another are - and a thickness of the
    /// sheet that colour to the power waveGlass.
    pub fn new(s: &NativeSettings) -> Option<Self> {
        let strength = s.wave_glass.max(0.0) as f32;
        if strength <= 0.0 {
            return None;
        }
        let own = s.wave_glass_own_colour.clamp(0.0, 1.0) as f32;
        let absorb = [s.wave_glass_red, s.wave_glass_green, s.wave_glass_blue].map(|c| -(c.clamp(0.01, 1.0) as f32).ln() * strength * (1.0 - own));
        Some(Glass { absorb, own: own * strength, edge: (s.wave_glass_edge as f32).clamp(1.0, GLASS_DEPTH_MOST * 0.5) })
    }
}

/// The sun's glint through the wave's shading: the way to the sun, its gain, the sheen's sharpness, and how much the
/// sheet seen edge on shows more of it.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Sun {
    pub dir: [f32; 3],
    pub gain: f32,
    pub sharpness: f32,
    pub edge: f32,
}

/// The disco ball's spots through the wave's shading: the ball's place, the frustum its pattern is seen through (its
/// axes and the range across it), and the gain, the light's reach in it.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Spots {
    pub ball: [f32; 3],
    pub axes: [[f32; 3]; 3],
    pub range: [f32; 4],
    pub gain: f32,
}

/// Nagare-maru's wake: the boat's place in the world and its length there, the wake's strength, how many boat lengths
/// it trails, and the time its crests run by.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Wake {
    pub at: [f32; 3],
    pub length: f32,
    pub strength: f32,
    pub trail: f32,
    pub time: f32,
}

/// A frame's lights on the wave, drawn through its own shading: none of them, and the console's program draws it.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct WaveLight {
    pub aspect: f32,
    pub sun: Option<Sun>,
    pub spots: Option<Spots>,
    pub wake: Option<Wake>,
    pub caustics: Option<Caustics>,
    /// The clouds before the sun: they dim its sheen and the caustics, and the wave's own light as far as they are
    /// told to.
    pub clouds: Clouds,
    pub glass: Option<Glass>,
    /// Not the wave's: the sun's light in the water behind it (shafts.rs), which the composite takes as a gain on
    /// the backdrop. It needs nothing of the lit program.
    pub shafts: Option<crate::shafts::Shafts>,
}

impl WaveLight {
    pub fn any(&self) -> bool {
        self.sun.is_some() || self.spots.is_some() || self.wake.is_some() || self.caustics.is_some() || self.glass.is_some() || (self.clouds.amount > 0.0 && self.clouds.shade > 0.0)
    }

    /// The glass as the composite takes it (postprocess.rs's uGlass and uGlassOwn): what each colour loses to all
    /// the glass the fourth channel can hold, and whether there is any; and how many times the wave's own colour
    /// all that glass takes.
    pub fn glass_uniform(&self) -> [[f32; 4]; 2] {
        match self.glass {
            Some(g) => [[g.absorb[0] * GLASS_DEPTH_MOST, g.absorb[1] * GLASS_DEPTH_MOST, g.absorb[2] * GLASS_DEPTH_MOST, 1.0], [g.own * GLASS_DEPTH_MOST, 0.0, 0.0, 0.0]],
            None => [[0.0; 4]; 2],
        }
    }

    /// The lights' uniforms, for either renderer: each light's gain 0 while it is out.
    pub fn uniforms(&self) -> Vec<(&'static str, Vec<f32>)> {
        let sun = self.sun.unwrap_or(Sun { dir: [0.0, 1.0, 0.0], gain: 0.0, sharpness: 1.0, edge: 0.0 });
        let spots = self.spots.unwrap_or(Spots { ball: [0.0; 3], axes: [[1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]], range: [0.0, 0.0, 1.0, 1.0], gain: 0.0 });
        let wake = self.wake.unwrap_or(Wake { at: [0.0; 3], length: 1.0, strength: 0.0, trail: 1.0, time: 0.0 });
        let caustics = self.caustics.unwrap_or(Caustics { strength: 0.0, scale: 1.0, focus: 0.5, blend: 0.0, focus2: 0.5, phases: [0.0; 6], slant: [0.0; 2] });
        let [cloud, cloud_sun] = self.clouds.uniforms();
        let glass = self.glass.map_or([0.0, 1.0], |g| [1.0, g.edge]);
        vec![
            cloud,
            cloud_sun,
            ("uCaustic", vec![caustics.strength, caustics.scale, caustics.focus, caustics.blend]),
            ("uCausticB", vec![caustics.focus2, 0.0, 0.0, 0.0]),
            ("uRippleA", vec![caustics.phases[0], caustics.phases[1], caustics.phases[2], caustics.slant[0]]),
            ("uRippleB", vec![caustics.phases[3], caustics.phases[4], caustics.phases[5], caustics.slant[1]]),
            ("uGlassLook", vec![glass[0], glass[1], GLASS_DEPTH_MOST, 0.0]),
            ("uClip", vec![1.0 / TAN_HALF_FOV, EYE_Z, self.aspect.max(1e-3), Z_OVER_W]),
            ("uSun", sun.dir.to_vec()),
            ("uSunLook", vec![sun.gain, sun.sharpness, sun.edge, 0.0]),
            ("uBall", spots.ball.to_vec()),
            ("uPX", spots.axes[0].to_vec()),
            ("uPY", spots.axes[1].to_vec()),
            ("uPZ", spots.axes[2].to_vec()),
            ("uRange", spots.range.to_vec()),
            ("uSpots", vec![spots.gain, 0.0]),
            ("uWakeAt", vec![wake.at[0], wake.at[1], wake.at[2], wake.length.max(1e-4)]),
            ("uWake", vec![wake.strength, wake.time, wake.trail.max(0.05), 0.0]),
        ]
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The lit program is the console's with the lights' lines put in, each once, and nothing else changed.
    #[test]
    fn lit_program_is_the_consoles_and_more() {
        let (vs, fs) = (vs(), fs());
        assert_eq!(vs.replace(&vs_declared(), "").replace(VS_BODY, ""), WAVE_VS);
        let declared = vs_declared();
        let fs_declared = fs_declared();
        assert_eq!(fs.replace(&fs_declared, "").replace(FS_BODY, "").replace(FS_TAIL, ""), WAVE_FS);
        assert!(vs.contains(VS_BODY) && vs.contains(&declared) && fs.contains(FS_BODY) && fs.contains(&fs_declared) && fs.contains(FS_TAIL));
        for name in UNIFORMS {
            assert!(vs.contains(name) || fs.contains(name), "{name} is in the program");
        }
    }

    #[test]
    fn nothing_shines_by_default() {
        assert!(!WaveLight::default().any());
    }

    /// The focus's mix: none leaves sunCausticFocus as it is, a held mix sits between the two, and a sway runs from
    /// the first out to the mix's place at half its cycle and back.
    #[test]
    fn focus_mixes_between_two_depths() {
        let mut s = NativeSettings { sun_caustic_focus: 0.6, sun_caustic_focus2: 0.2, ..Default::default() };
        assert_eq!(focus(&s, 123.4), 0.6);
        s.sun_caustic_focus_mix = 0.5;
        assert!((focus(&s, 123.4) - 0.4).abs() < 1e-12);
        s.sun_caustic_focus_sway = 20.0;
        assert!((focus(&s, 40.0) - 0.6).abs() < 1e-12);
        assert!((focus(&s, 50.0) - 0.4).abs() < 1e-12);
        assert!(focus(&s, 45.0) < 0.6 && focus(&s, 45.0) > 0.4);
    }
}
