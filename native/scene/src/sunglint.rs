//! The sun's glint on the wave - the native app's own. The backdrop's sun, the small glow that goes round once a day
//! where the clock puts it (`backdrop.rs`: up the left in the morning, over the top at noon, down the right in the
//! evening and under the screen at night), is taken as a far light behind the scene through that place, as the disco
//! ball takes it (`disco.rs`), and lights a sheen on the wave where the sheet's face bisects the way to the sun and
//! the way to the eye. With the sun behind the wave, that lies along the folds' edges that face it, the crests' sun
//! side, as the sun lights a sheer curtain; and the thin misty sheet shows more of it seen edge on, as the disco's
//! spots do.
//!
//! It is drawn two ways, `sunGlintThroughWave` saying how much of each. Through the wave's own shading
//! (`wavelight.rs`), the sheen is a gain on the light the console's program works out, so that it has the wave's own
//! look - its stripes and rim, its fade at its edges, its tint, the tone curve and the glare - and none of a second
//! material's. Over the wave, the wave's mesh is drawn again and the sheen added in the sun's own colour, reddening
//! as it nears the screen's bottom; that one goes round the wave's shading, and shows the mesh's edges.
//!
//! All that is added - that share of the sheen, the star glints, the flakes and the glare - is the scene's light, not
//! the screen's: it is drawn onto the composite as that pass leaves it, under the camera's exposure
//! (`postprocess.rs`'s EXPOSED), before the glare is taken from it and the tone curve drawn. So a low exposure dims
//! it with all else, auto exposure moves it, and the bloom spreads it (`Under`, `SunGl`).
//!
//! The face is the surface's own normal, which spline.elf writes beside each vertex as the cross product of its
//! slopes in clip space: the world is a linear map of clip x, y and w, and clip z is affine in w, so that normal
//! becomes the world's by a scaling of each axis (`world_normal`), smooth across the mesh where one taken from the
//! pixels' differences would show its triangles.
//!
//! The sun moves as the backdrop does (`SunEase`): each moment the scene hands the backdrop is eased in over its
//! seconds, by the scene's smoothstep, from where the sun stood. Star glints (`Stars`) flash on the wave where the
//! sheen is brightest, as the disco ball's do on its tiles, and one on Nagare-maru (`maru.rs`). Flakes in the sheet
//! glint as a car's paint does (`Flakes`), and clouds pass before the sun (`Clouds`), taking its light for a moment
//! from all of these. The glint goes with the sun, gone once it is under the screen, with the scene's fade, and with
//! the wave's own brightness as the music moves it. On by default (`sunGlint`); off is the
//! console's look.

use glow::HasContext;

use crate::backdrop::Moment;
use crate::disco::{set, EYE_Z, TAN_HALF_FOV};
use crate::gl_util::{Gl, Program, Target};
use crate::postprocess::{Expose, EXPOSED};
use crate::maru::{self, add, cross, dot, mul, normalize, sub, P3, FLOATS, STAR};
use crate::settings::NativeSettings;
use crate::wave::{Wave, CAMERA, MESH};

/// The clip z's slope over the clip w under the wave's camera: z = Z_OVER_W w + b, w being -z in the view (the
/// projection's (far + near) / (far - near)).
pub(crate) const Z_OVER_W: f32 = ((CAMERA.far + CAMERA.near) / (CAMERA.far - CAMERA.near)) as f32;

/// Each vertex's place in the world from its clip space (uClip: the camera's p11 - its p00 that over the aspect - the
/// eye's z, the aspect, and the clip z's slope over w), and the surface's normal in the world from the clip-space one
/// spline.elf writes (`world_normal`), then the console's clip position with the eye's move and the 4th Wall's camera.
/// And how much of the sun's light the clouds let through there (SUN_SHADE): worked out a vertex at a time, the
/// clouds being soft and the mesh fine.
pub const GLINT_VS: &str = "#version 330 core
in vec4 aPos;
in vec4 aNormal;
in vec2 aUv;
uniform vec4 uClip;
uniform vec2 uDolly;
uniform mat4 uFourthWall;
uniform bool uFourthWallOn;
out vec3 vWorld;
out vec3 vNormal;
out float vEdge;
out float vShade;
SUN_SHADE
void main() {
  float p11 = uClip.x;
  vEdge = aUv.y;
  vWorld = vec3(aPos.x * uClip.z / p11, aPos.y / p11, uClip.y - aPos.w);
  vNormal = vec3(aNormal.x * p11 / uClip.z, aNormal.y * p11, -aNormal.z * uClip.w);
  vShade = sunShade(vWorld);
  vec4 pos = vec4(aPos.xy, aPos.z + uDolly.x, aPos.w - uDolly.y);
  gl_Position = uFourthWallOn ? uFourthWall * pos : pos;
}";

/// The sheen: the half way between the way to the sun and the way to the eye against the surface's normal, either
/// side alike, raised to uLook.x; the edge-on mist by uLook.y; the colour (the strength and the fade in it) times that.
pub const GLINT_FS: &str = "#version 330 core
in vec3 vWorld;
in vec3 vNormal;
in float vShade;
out vec4 oColor;
uniform vec3 uSun;
uniform vec3 uColour;
uniform vec4 uClip;
uniform vec2 uLook;
EXPOSED
void main() {
  vec3 n = normalize(vNormal);
  vec3 v = normalize(vec3(0.0, 0.0, uClip.y) - vWorld);
  vec3 h = normalize(uSun + v + vec3(0.0, 1e-4, 0.0));
  float sheen = pow(abs(dot(n, h)), uLook.x);
  float mist = mix(1.0, clamp(0.6 / max(abs(dot(n, v)), 0.05), 1.0, 3.0), uLook.y);
  oColor = exposed(uColour * sheen * mist * vShade);
}";

/// A program's text with the shared parts put in: the camera's exposure (postprocess.rs) and the clouds.
pub fn full(source: &str) -> String {
    source.replace("EXPOSED\n", EXPOSED).replace("SUN_SHADE\n", SUN_SHADE)
}

// The clouds before the sun (sunClouds): how much of its light reaches a place in the world, 1 under a clear sky.
// Their shadows fall from above onto the sheet, which lies flat - across the world and into it - and drift across;
// soft patches of three octaves of noise on a lattice that repeats every 256 cells, so that the drift can be kept
// within it. uCloud: how much a cloud takes, the cover, one over the shadows' size, and how far they have drifted;
// uCloudLook: how much the wave's own light dims under a cloud.
pub const SUN_SHADE: &str = "uniform vec4 uCloud;
uniform vec4 uCloudLook;
float cloudHash(vec2 p) {
  p = fract(mod(p, 256.0) * vec2(0.1031, 0.1030));
  p += dot(p, p.yx + 33.33);
  return fract((p.x + p.y) * p.x);
}
float cloudNoise(vec2 p) {
  vec2 i = floor(p);
  vec2 f = fract(p);
  f = f * f * (3.0 - 2.0 * f);
  return mix(mix(cloudHash(i), cloudHash(i + vec2(1.0, 0.0)), f.x), mix(cloudHash(i + vec2(0.0, 1.0)), cloudHash(i + vec2(1.0, 1.0)), f.x), f.y);
}
float sunShade(vec3 p) {
  if (uCloud.x <= 0.0) return 1.0;
  vec2 q = p.xz * uCloud.z - vec2(uCloud.w, 0.0);
  float n = 0.6 * cloudNoise(q) + 0.3 * cloudNoise(q * 2.0 + 7.0) + 0.1 * cloudNoise(q * 4.0 + 3.0);
  float edge = mix(0.75, 0.25, uCloud.y);
  return 1.0 - uCloud.x * smoothstep(edge - 0.22, edge + 0.22, n);
}
";

/// The screen's height in the world where the wave lies, about: the sheet is 6 to 10 from the eye, and the screen is
/// 2 TAN_HALF_FOV of that high there. What sizes given "in the screen's height" are taken against on the sheet.
pub const SHEET_HIGH: f32 = 8.0;

/// The clouds before the sun this frame: how much of its light one takes (0: a clear sky), how much of the sky they
/// cover, one over their shadows' size in the world, how far they have drifted, in the lattice's cells, and how much
/// the wave's own light dims under one.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Clouds {
    pub amount: f32,
    pub cover: f32,
    pub scale: f32,
    pub drift: f32,
    pub shade: f32,
}

impl Clouds {
    /// The clouds at `now` seconds of the scene's clock: a clear sky with them off.
    pub fn new(s: &NativeSettings, now: f64) -> Self {
        let amount = s.sun_clouds.clamp(0.0, 1.0) as f32;
        if amount <= 0.0 {
            return Clouds::default();
        }
        // A shadow is about two of the lattice's cells across.
        let scale = 2.0 / (s.sun_cloud_size.max(0.01) * SHEET_HIGH as f64);
        // The drift in cells, kept within the lattice's repeat in doubles.
        let drift = (now * s.sun_cloud_speed.max(0.0) * SHEET_HIGH as f64 * scale) % 256.0;
        Clouds { amount, cover: s.sun_cloud_cover.clamp(0.0, 1.0) as f32, scale: scale as f32, drift: drift as f32, shade: s.sun_cloud_shade.clamp(0.0, 1.0) as f32 }
    }

    pub fn uniforms(&self) -> [(&'static str, Vec<f32>); 2] {
        [("uCloud", vec![self.amount, self.cover, self.scale, self.drift]), ("uCloudLook", vec![self.shade, 0.0, 0.0, 0.0])]
    }
}

/// The sheen as a gain on the wave's own light, against the sheen added over the frame: the wave's light is faint just
/// where the sheen is brightest, at the folds' edges, so that it takes this much to show as well.
const THROUGH_GAIN: f32 = 10.0;
/// sunGlintStrength as the sheen takes it: 0.5, the default, is a quiet glint, and the knob runs far past that.
const STRENGTH: f32 = 0.2;
/// The glint's warm white, high up, and the red it goes to low down (sunGlintSunset).
const WARM: [f32; 3] = [1.0, 0.95, 0.86];
const RED: [f32; 3] = [1.0, 0.45, 0.2];
/// Over how much of the screen's height above the horizon the sun's low colour gives way to the high one.
const LOW: f32 = 0.5;

fn smoothstep(x: f32) -> f32 {
    let x = x.clamp(0.0, 1.0);
    x * x * (3.0 - 2.0 * x)
}

/// A vertex's place in the world from its clip position under the wave's camera, a frame `aspect` wide for its height:
/// what GLINT_VS works out.
pub fn world(p: [f32; 4], aspect: f32) -> [f32; 3] {
    let p11 = 1.0 / TAN_HALF_FOV;
    [p[0] * aspect / p11, p[1] / p11, EYE_Z - p[3]]
}

/// The surface's normal in the world from the clip-space one beside each vertex (the cross product of the clip
/// slopes, x, y and z): the world's tangents are the clip ones scaled by aspect / p11, 1 / p11 and -1 / Z_OVER_W (clip
/// z = Z_OVER_W w + b, the world's z = eye - w), so the normal scales by each one's inverse. Not a unit.
pub fn world_normal(n: [f32; 3], aspect: f32) -> [f32; 3] {
    let p11 = 1.0 / TAN_HALF_FOV;
    [n[0] * p11 / aspect, n[1] * p11, -n[2] * Z_OVER_W]
}

/// The sun as the glint takes it: where the backdrop's clock puts it, eased in as the backdrop's own picture is
/// (`backdrop.rs`) - each moment the scene hands over taking its seconds, by the scene's smoothstep, from where the
/// sun stood as it was handed over; the first shown at once.
#[derive(Default)]
pub struct SunEase {
    serial: Option<u64>,
    from: [f32; 2],
    to: [f32; 2],
    timer: f64,
    fade: f64,
    ease: crate::backdrop::Ease,
}

impl SunEase {
    /// The sun on the screen this frame, `dt` seconds after the last: `to` is where `moment`, the one last handed
    /// the backdrop, puts it.
    pub fn update(&mut self, moment: &Moment, to: [f32; 2], dt: f64) -> [f32; 2] {
        let shown = self.shown();
        if Some(moment.serial) != self.serial {
            let first = self.serial.is_none();
            self.serial = Some(moment.serial);
            self.from = if first { to } else { shown };
            self.to = to;
            self.fade = moment.seconds.max(0.0);
            self.ease = moment.ease;
            self.timer = if first { self.fade } else { 0.0 };
        }
        let shown = self.shown();
        self.timer = (self.timer + dt.max(0.0)).min(self.fade);
        shown
    }

    fn shown(&self) -> [f32; 2] {
        let alpha = if self.timer >= self.fade { 1.0 } else { self.ease.at(self.fade, self.timer) as f32 };
        [self.from[0] + (self.to[0] - self.from[0]) * alpha, self.from[1] + (self.to[1] - self.from[1]) * alpha]
    }
}

/// A frame's glint: the way to the sun and its colour there, how strong the glint is (the sun's height in it), the
/// scene's fade, the share drawn through the wave's own shading, the sheen's look, and the frame's aspect.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SunGlint {
    pub sun: [f32; 3],
    pub tint: [f32; 3],
    pub level: f32,
    /// How far the sun is up, 0 to 1: its height against sunGlintHorizon and sunGlintDawn.
    pub up: f32,
    pub fade: f32,
    pub through: f32,
    pub sharpness: f32,
    pub edge: f32,
    pub aspect: f32,
}

impl SunGlint {
    /// The glint for a frame `aspect` wide for its height, the sun at `sun` on the screen (0..1 from the bottom left,
    /// off it when under) and the scene at `fade`: None with the glint off, or the sun gone under sunGlintHorizon.
    pub fn new(s: &NativeSettings, sun: [f32; 2], aspect: f32, fade: f32) -> Option<Self> {
        let strength = s.sun_glint_strength.max(0.0) as f32;
        let above = sun[1] - s.sun_glint_horizon as f32;
        let up = smoothstep(above / s.sun_glint_dawn.max(0.01) as f32);
        if s.sun_glint.round() != 1.0 || up <= 0.0 || fade <= 0.0 || !aspect.is_finite() || aspect <= 0.0 {
            return None;
        }
        let low = (1.0 - smoothstep(above / LOW)) * s.sun_glint_sunset.clamp(0.0, 1.0) as f32;
        // The sun, far behind the scene, through its place on the screen (the disco's).
        let d = [(2.0 * sun[0] - 1.0) * TAN_HALF_FOV * aspect, (2.0 * sun[1] - 1.0) * TAN_HALF_FOV, -1.0];
        Some(SunGlint {
            sun: normalize(d),
            tint: [0, 1, 2].map(|i| WARM[i] + (RED[i] - WARM[i]) * low),
            level: strength * STRENGTH * up,
            up,
            fade,
            through: s.sun_glint_through_wave.clamp(0.0, 1.0) as f32,
            sharpness: s.sun_glint_sharpness.max(1.0) as f32,
            edge: s.sun_glint_edge.max(0.0) as f32,
            aspect,
        })
    }

    /// The share added over the wave: its colour, the strength and the fade in it; None when all of the glint goes
    /// through the wave's shading.
    pub fn over(&self) -> Option<[f32; 3]> {
        let gain = self.level * self.fade * (1.0 - self.through);
        (gain > 0.0).then(|| self.tint.map(|c| c * gain))
    }

    /// The share drawn through the wave's own shading (wavelight.rs), which the renderer's fade already takes down.
    pub fn through_wave(&self) -> Option<crate::wavelight::Sun> {
        let gain = self.level * self.through * THROUGH_GAIN;
        (gain > 0.0).then_some(crate::wavelight::Sun { dir: self.sun, gain, sharpness: self.sharpness, edge: self.edge })
    }

    /// The sun as Nagare-maru takes it for a star glint of its own (maru.rs), by sunGlintMaru: None at 0.
    pub fn on_maru(&self, s: &NativeSettings) -> Option<maru::SunLight> {
        let strength = s.sun_glint_maru.max(0.0) as f32 * self.up * self.fade;
        (strength > 0.0).then(|| maru::SunLight { dir: self.sun, colour: self.tint, strength, size: star_size(s), sharpness: s.sun_glint_star_sharpness.max(1.0) as f32 })
    }

    /// The flakes' layers (sunFlakeLayer1 to 3): each None while it is off or at nothing. As bright as the sun is up,
    /// the scene is faded in, and the wave's own brightness stands.
    pub fn flakes(&self, s: &NativeSettings) -> [Option<Flakes>; FLAKE_LAYERS] {
        let subframes = crate::wave::subframes();
        let wave_gain = (subframes.iter().map(|s| s.1).sum::<f64>() / subframes.len().max(1) as f64) as f32;
        let layers = [
            (s.sun_flake_layer1, s.sun_flakes * s.sun_flakes_opacity.clamp(0.0, 1.0), s.sun_flake_density, s.sun_flake_size, s.sun_flake_sharpness, s.sun_flake_spread, s.sun_flake_colour),
            (s.sun_flake_layer2, s.sun_flakes2 * s.sun_flakes_opacity2.clamp(0.0, 1.0), s.sun_flake_density2, s.sun_flake_size2, s.sun_flake_sharpness2, s.sun_flake_spread2, s.sun_flake_colour2),
            (s.sun_flake_layer3, s.sun_flakes3 * s.sun_flakes_opacity3.clamp(0.0, 1.0), s.sun_flake_density3, s.sun_flake_size3, s.sun_flake_sharpness3, s.sun_flake_spread3, s.sun_flake_colour3),
        ];
        let mut out = [None; FLAKE_LAYERS];
        for (layer, (on, strength, density, size, sharpness, spread, colour)) in layers.into_iter().enumerate() {
            let gain = if on != 0.0 { strength.max(0.0) as f32 * self.up * self.fade * wave_gain * FLAKE_GAIN } else { 0.0 };
            out[layer] = (gain > 0.0).then(|| Flakes {
                colour: self.tint.map(|c| c * gain),
                stray: colour.clamp(0.0, 1.0) as f32,
                density: density.clamp(1.0, MAX_FLAKE_DENSITY) as f32,
                size: size.max(0.0) as f32,
                sharpness: sharpness.max(1.0) as f32,
                spread: spread.clamp(0.0, 1.0) as f32,
                layer: layer as u32,
            });
        }
        out
    }

    /// The glare (sunGlintGlare): None with it off.
    pub fn glare(&self, s: &NativeSettings) -> Option<Glare> {
        let gain = s.sun_glint_glare.max(0.0) as f32 * self.up * self.fade;
        let breadth = s.sun_glint_glare_breadth.clamp(0.0, 0.95) as f32;
        (gain > 0.0).then(|| Glare {
            sun: self.sun,
            colour: self.tint.map(|c| c * gain),
            sharpness: s.sun_glint_glare_sharpness.max(1.0) as f32,
            cut: [breadth, (breadth + 0.25).min(1.0)],
            length: s.sun_glint_glare_length.clamp(0.5, 60.0) as f32 / 100.0,
            lines: (s.sun_glint_glare_rays.round() / 2.0).clamp(2.0, 8.0) as f32,
            aspect: self.aspect,
            resolution: s.sun_glint_glare_resolution.clamp(0.25, 4.0) as f32,
        })
    }

    /// The pass over the frame's uniforms, with the eye's move (`wave::dolly_clip`), for either renderer.
    pub fn uniforms(&self, dolly: [f32; 2]) -> Vec<(&'static str, Vec<f32>)> {
        vec![
            ("uSun", self.sun.to_vec()),
            ("uColour", self.over().unwrap_or([0.0; 3]).to_vec()),
            ("uClip", vec![1.0 / TAN_HALF_FOV, EYE_Z, self.aspect, Z_OVER_W]),
            ("uDolly", dolly.to_vec()),
            ("uLook", vec![self.sharpness, self.edge]),
        ]
    }

}

/// A star's half-width on the screen, in its height's halves (NDC): sunGlintStarSize percent of the height across.
fn star_size(s: &NativeSettings) -> f32 {
    s.sun_glint_star_size.max(0.0) as f32 / 100.0
}

/// The stars' grid over the mesh: every STAR_STEP-th vertex each way; how far from the mesh's edges, in vertices, a
/// star keeps; and how bright a place has to be to show one at all.
const STAR_STEP: usize = 3;
const STAR_MARGIN: usize = 8;
const STAR_LEAST: f32 = 0.02;
/// The lobe under which a place counts as unlit, and is not spread to its neighbours.
const STAR_DARK: f32 = 1e-5;
/// A star at its brightest, against the sprite's own light: its core is small, and has to carry.
const STAR_GAIN: f32 = 3.0;
/// How many of the grid's places each way a place's light is taken with: the breadth of highlight a star answers to.
const STAR_REACH: i32 = 3;

/// The bell a place's light is spread by, over the places within STAR_REACH of it each way: its weights, a row
/// after a row, adding up to 1. Worked out once.
fn star_bell() -> &'static [f32] {
    static BELL: std::sync::OnceLock<Vec<f32>> = std::sync::OnceLock::new();
    BELL.get_or_init(|| {
        let mut bell = Vec::new();
        for dj in -STAR_REACH..=STAR_REACH {
            for di in -STAR_REACH..=STAR_REACH {
                bell.push((-((di * di + dj * dj) as f32) / (0.5 * (STAR_REACH * STAR_REACH) as f32)).exp());
            }
        }
        let sum: f32 = bell.iter().sum();
        bell.iter().map(|w| w / sum).collect()
    })
}

/// How bright a star is for the share of the surface round it that turns the sun to the eye: none under
/// STAR_LEAST, rising steeply, full once an eighth of it does.
fn star_brightness(share: f32) -> f32 {
    let x = ((share - STAR_LEAST) / (0.125 - STAR_LEAST)).clamp(0.0, 1.0);
    x * x * (3.0 - 2.0 * x)
}

/// The star glints on the wave: where the surface turns the sun's light to the eye, a lens blooms the more the
/// bigger the patch that does. A face does it as far as it bisects the way to the sun and the way to the eye - how
/// near it comes to that, raised to sunGlintStarSharpness - and along a fold whole lines of faces do it exactly, so
/// that alone marks no place out; what does is how much of the surface round a place does it at once: a flat stretch
/// of a fold turned just so shows a broad highlight, a tight curl of it a hair's breadth. So each place's light is
/// taken with its neighbours', and a star sits where that is greatest for the places round it, as bright as it is.
/// Nothing of them is timed or kept from frame to frame: each frame the wave's surface is read anew - so that a star
/// comes as a fold flattens into the light, slides as the fold rolls, and goes as it curls or turns away, all of it
/// the wave's own motion and the sun's. At most sunGlintStarCount, the brightest; sunGlintStars bright,
/// sunGlintStarSize across - and as bright as the sun is up, the scene is faded in, and the wave's own brightness
/// stands (the music's gain on it). Their sprites (`out`, in maru-chan's layout: the corner's place, its place in the
/// sprite, the star's place in the world, and how bright) are drawn under the camera's exposure (`Under`).
#[derive(Default)]
pub struct Stars {
    /// The grid's places in the world and how bright each is, kept between frames only to spare the allocation.
    clip: Vec<[f32; 4]>,
    normals: Vec<[f32; 3]>,
    at: Vec<P3>,
    fades: Vec<f32>,
    lobe: Vec<f32>,
    bright: Vec<f32>,
    found: Vec<(f32, P3)>,
    pub out: Vec<f32>,
}

impl Stars {
    /// Lays out the frame's sprites in `out`: none without a glint, or with the stars off.
    pub fn update(&mut self, wave: &mut Wave, glint: Option<&SunGlint>, f: &maru::Frame) {
        self.out.clear();
        let s = f.settings;
        let most = s.sun_glint_star_count.round().max(0.0) as usize;
        let strength = s.sun_glint_stars.max(0.0) as f32;
        let size = star_size(s);
        let Some(glint) = glint.filter(|_| most > 0 && strength > 0.0 && size > 0.0 && f.width > 0 && f.height > 0) else { return };
        let aspect = f.width as f32 / f.height as f32;
        let sharp = s.sun_glint_star_sharpness.max(1.0) as f32;
        // The surface on the grid, read in one sweep (`Wave::grid`): each place in the world.
        let n = wave.grid(STAR_STEP, &mut self.clip, &mut self.normals);
        self.at.clear();
        self.at.extend(self.clip.iter().map(|&p| world(p, aspect)));
        // How bright each place is: its face against the half way between the sun and the eye; none near the mesh's
        // edges, where the wave fades out. The face is read from the neighbouring places of the grid - the lie of
        // the surface over a grid's step each way, which is the breadth a star answers to, rather than the normal
        // at the very point, which along a tight fold turns faster than a highlight can follow.
        let at = &self.at;
        let edge = |i: usize| {
            let v = (i * STAR_STEP).min(MESH - 1);
            smoothstep((v.min(MESH - 1 - v) as f32 - STAR_MARGIN as f32 * 0.5) / (STAR_MARGIN as f32 * 0.5))
        };
        // A place whose face is too far off to be lit at all - nearly every one, under a sharp lobe - is told so from
        // the squares alone, with no root taken and no power raised.
        let least = STAR_DARK.powf(1.0 / sharp);
        let least2 = least * least;
        let eye = [0.0, 0.0, EYE_Z];
        self.fades.clear();
        self.fades.extend((0..n).map(edge));
        let fades = &self.fades;
        self.lobe.clear();
        self.lobe.resize(n * n, 0.0);
        // The grid's outermost places are at the mesh's very edges, where nothing shows: left dark, and every other
        // place has a neighbour each way.
        for j in 1..n - 1 {
            if fades[j] <= 0.0 {
                continue;
            }
            let (below, row, above) = (&at[n * (j - 1)..n * j], &at[n * j..n * (j + 1)], &at[n * (j + 1)..n * (j + 2)]);
            let lobes = &mut self.lobe[n * j..n * (j + 1)];
            for i in 1..n - 1 {
                let fade = fades[i] * fades[j];
                if fade <= 0.0 {
                    continue;
                }
                let face = cross(sub(row[i + 1], row[i - 1]), sub(above[i], below[i]));
                // The half way between the sun and the eye, not yet a unit: the sun's way and the eye's are units.
                let to_eye = sub(eye, row[i]);
                let half = add(glint.sun, mul(to_eye, 1.0 / dot(to_eye, to_eye).sqrt()));
                let (d, f2, h2) = (dot(face, half), dot(face, face), dot(half, half));
                if d * d >= least2 * f2 * h2 {
                    lobes[i] = (d.abs() / (f2 * h2).sqrt()).powf(sharp) * fade;
                }
            }
        }
        // Each place's light with its neighbours': a bell over the places within STAR_REACH of it, so that the
        // breadth of the highlight counts, and the field is smooth enough to find its tops between the grid's places.
        // The bell is the same either way round, so each lit place is spread over its neighbours - and few are lit:
        // the dark ones, nearly all of them, cost nothing.
        let (lobe, bell) = (&self.lobe, star_bell());
        self.bright.clear();
        self.bright.resize(n * n, 0.0);
        let side = (2 * STAR_REACH + 1) as usize;
        for j in 0..n {
            for i in 0..n {
                let lit = lobe[n * j + i];
                if lit < STAR_DARK {
                    continue;
                }
                for dj in 0..side {
                    let y = j as i32 + dj as i32 - STAR_REACH;
                    if y < 0 || y >= n as i32 {
                        continue;
                    }
                    for di in 0..side {
                        let x = i as i32 + di as i32 - STAR_REACH;
                        if x >= 0 && x < n as i32 {
                            self.bright[n * y as usize + x as usize] += lit * bell[side * dj + di];
                        }
                    }
                }
            }
        }
        // The places brighter than all round them, each put where a curve through it and its neighbours peaks - between
        // the grid's places, so that a star slides rather than steps.
        let bright = &self.bright;
        self.found.clear();
        for j in 1..n - 1 {
            for i in 1..n - 1 {
                let b = bright[n * j + i];
                if b < STAR_LEAST {
                    continue;
                }
                let around = [(-1i32, -1i32), (0, -1), (1, -1), (-1, 0), (1, 0), (-1, 1), (0, 1), (1, 1)];
                let beaten = around.iter().any(|&(dx, dy)| {
                    let o = bright[n * (j as i32 + dy) as usize + (i as i32 + dx) as usize];
                    // A tie goes to the earlier place, so that a level ridge shows one star, not a row of them.
                    o > b || (o == b && (dy < 0 || (dy == 0 && dx < 0)))
                });
                if beaten {
                    continue;
                }
                let peak = |lo: f32, hi: f32| -> (f32, f32) {
                    let curve = lo - 2.0 * b + hi;
                    if curve >= -1e-9 {
                        return (0.0, 0.0);
                    }
                    let d = (0.5 * (lo - hi) / curve).clamp(-0.5, 0.5);
                    (d, -0.25 * (lo - hi) * d)
                };
                let (dx, more_x) = peak(bright[n * j + i - 1], bright[n * j + i + 1]);
                let (dy, more_y) = peak(bright[n * (j - 1) + i], bright[n * (j + 1) + i]);
                let p = at[n * j + i];
                let step_x = mul(sub(at[n * j + i + 1], at[n * j + i - 1]), 0.5 * dx);
                let step_y = mul(sub(at[n * (j + 1) + i], at[n * (j - 1) + i]), 0.5 * dy);
                self.found.push((star_brightness(b + more_x + more_y), add(add(p, step_x), step_y)));
            }
        }
        self.found.sort_unstable_by(|a, b| b.0.total_cmp(&a.0));
        self.found.truncate(most);
        // Their sprites, through the camera the scene is seen by, as the lanterns' are: the brighter the bigger.
        let p11 = 1.0 / (CAMERA.fovy as f32 * 0.5).tan();
        let p00 = p11 / aspect;
        let eye = [0.0, 0.0, (CAMERA.eye[2] - f.dolly) as f32];
        let view = crate::fourth_wall::view(s, aspect as f64);
        let (q00, q11) = view.map_or((p00, p11), |v| v.scales(aspect));
        // As bright as the wave itself stands this frame: its sub-frames' gain, the music's, 1 at rest.
        let subframes = crate::wave::subframes();
        let wave_gain = (subframes.iter().map(|s| s.1).sum::<f64>() / subframes.len().max(1) as f64) as f32;
        let gain = strength * glint.up * glint.fade * wave_gain;
        for &(b, p) in &self.found {
            let alpha = gain * b * STAR_GAIN;
            if alpha <= 1e-3 {
                continue;
            }
            let v = sub(p, eye);
            let v = view.map_or(v, |c| c.to_view(v));
            let clip = [q00 * v[0], q11 * v[1], 0.0, -v[2]];
            if clip[3] <= 1e-4 {
                continue;
            }
            let half = size * (0.45 + 0.55 * b.sqrt());
            for (dx, dy) in [(-1.0, -1.0), (1.0, -1.0), (1.0, 1.0), (-1.0, -1.0), (1.0, 1.0), (-1.0, 1.0)] {
                self.out.extend_from_slice(&[clip[0] + dx * half / aspect * clip[3], clip[1] + dy * half * clip[3], 0.0, clip[3]]);
                self.out.extend_from_slice(&[dx, dy, 0.0, STAR]);
                self.out.extend_from_slice(&[p[0], p[1], p[2], 0.0]);
                self.out.extend_from_slice(&[glint.tint[0], glint.tint[1], glint.tint[2], alpha]);
            }
        }
        debug_assert!(self.out.len().is_multiple_of(FLOATS));
    }
}

// A star glint's sprite, as the disco ball's and Nagare-maru's (maru.rs): a bright core and a soft glow, four long
// rays with a rainbow's fringe and four brief ones between them, turned a little, as a lens's blades are rarely square
// to the frame. In the scene's light, under the clouds where the star lies.
pub const STAR_VS: &str = "#version 330 core
in vec4 aPos;
in vec4 aNormal;
in vec4 aView;
in vec4 aColor;
out vec2 vCorner;
out vec4 vColor;
SUN_SHADE
void main() {
  gl_Position = aPos;
  vCorner = aNormal.xy;
  vColor = vec4(aColor.rgb, aColor.a * sunShade(aView.xyz));
}";

pub const STAR_FS: &str = "#version 330 core
in vec2 vCorner;
in vec4 vColor;
out vec4 oColor;
EXPOSED
void main() {
  vec2 uv = mat2(0.9659, -0.2588, 0.2588, 0.9659) * vCorner;
  float r = length(uv);
  float core = exp(-r * r * 110.0) * 2.4;
  float halo = 0.22 / (1.0 + 60.0 * r * r) * smoothstep(1.0, 0.5, r);
  vec2 q = abs(uv);
  float rays = exp(-q.y * 85.0) * pow(max(1.0 - q.x, 0.0), 2.2) + exp(-q.x * 85.0) * pow(max(1.0 - q.y, 0.0), 2.2);
  vec2 dg = abs(mat2(0.7071, -0.7071, 0.7071, 0.7071) * uv);
  float brief = exp(-dg.y * 130.0) * pow(max(1.0 - dg.x * 2.2, 0.0), 2.4) + exp(-dg.x * 130.0) * pow(max(1.0 - dg.y * 2.2, 0.0), 2.4);
  vec3 fringe = 0.5 + 0.5 * cos(6.2832 * (r * 1.3 + vec3(0.0, 0.33, 0.67)));
  vec3 star = vColor.rgb * (core + halo) + vColor.rgb * mix(vec3(1.0), fringe, 0.3 * smoothstep(0.15, 0.7, r)) * rays + vColor.rgb * 0.35 * brief;
  oColor = exposed(star * vColor.a);
}";

// The flakes (sunFlakes): tiny mirrors fixed in the sheet, as the flakes in a car's paint, each with a lie of its own
// - the sheet's own face, turned by sunFlakeSpread towards any way at all - glinting as far as it bisects the way to
// the sun and the way to the eye. They are laid out in the sheet's own coordinates (the vertex's place in the mesh,
// from its index), one to a cell, so that they move with the sheet and turn as it turns: all their twinkling is the
// wave's motion and the sun's. The cells are sized for the screen - about sunFlakeDensity of them across its height,
// however near or edge on the sheet is, two sizes of them fading into one another as it comes nearer - and each
// glint is a round dot of the screen, sunFlakeSize across, where a flake squashed edge on would be a sliver too thin
// to draw. The wave's mesh drawn again, added to the scene's light under the clouds.
pub const FLAKE_VS: &str = "#version 330 core
in vec4 aPos;
in vec4 aNormal;
in vec2 aUv;
uniform vec4 uClip;
uniform vec2 uDolly;
uniform mat4 uFourthWall;
uniform bool uFourthWallOn;
out vec3 vWorld;
out vec3 vNormal;
out float vEdge;
out vec2 vSheet;
SUN_SHADE
void main() {
  float p11 = uClip.x;
  vSheet = vec2(float(gl_VertexID % 128), float(gl_VertexID / 128));
  vWorld = vec3(aPos.x * uClip.z / p11, aPos.y / p11, uClip.y - aPos.w);
  // The sheet's fade towards its edges, and the clouds' shade, as one.
  vEdge = aUv.y * sunShade(vWorld);
  vNormal = vec3(aNormal.x * p11 / uClip.z, aNormal.y * p11, -aNormal.z * uClip.w);
  vec4 pos = vec4(aPos.xy, aPos.z + uDolly.x, aPos.w - uDolly.y);
  gl_Position = uFourthWallOn ? uFourthWall * pos : pos;
}";

// uFlake: a cell's size on the screen in pixels, a glint's radius there, the sharpness, the spread. uFlakeColour: the
// sun's colour with the strength in it, and how far a flake's own colour strays. uFlakeLayer: which layer, 0 to 2, so
// that each lays its flakes out apart from the others' - the first as the flakes always were.
pub const FLAKE_FS: &str = "#version 330 core
in vec3 vWorld;
in vec3 vNormal;
in float vEdge;
in vec2 vSheet;
out vec4 oColor;
uniform vec3 uSun;
uniform vec4 uClip;
uniform vec4 uFlake;
uniform vec4 uFlakeColour;
uniform float uFlakeLayer;
EXPOSED
// A cell's four numbers, 0 to 1, from whole numbers alone, so that every renderer and driver draws the same flakes.
uint flakeBits(uint x) {
  x ^= x >> 16; x *= 0x7feb352du; x ^= x >> 15; x *= 0x846ca68bu; x ^= x >> 16;
  return x;
}
vec4 flakeHash(vec2 cell, float cells) {
  uint h = flakeBits(uint(cell.x) ^ flakeBits(uint(cell.y) ^ flakeBits(uint(cells) + uint(uFlakeLayer) * 0x9e3779b9u)));
  uint i = flakeBits(h + 1u);
  return vec4(float(h & 0xffffu), float(h >> 16), float(i & 0xffffu), float(i >> 16)) / 65535.0;
}
// The flakes of one size of cell, `cells` to a line of the mesh: the light of the one in this pixel's cell. `a` and
// `b` are the sheet's coordinates' change over a pixel to the right and one up.
vec3 flakes(float cells, vec2 a, vec2 b, vec3 n, vec3 t1, vec3 t2, vec3 h) {
  vec2 g = vSheet * cells;
  vec2 cell = floor(g);
  vec2 f = g - cell;
  vec4 r = flakeHash(cell, cells);
  // Its lie: any way at all, in the sheet's own frame, and the sheet's own face, by the spread. Nearly every flake
  // is turned away from the light, and is left here.
  vec3 loose = normalize((r.z - 0.5) * t1 + (r.w - 0.5) * t2 + (fract(r.z * 5.3 + r.w * 9.7) - 0.5) * n + 1e-4 * n);
  vec3 lie = normalize(mix(n, loose, uFlake.w));
  float lit = pow(abs(dot(lie, h)), uFlake.z);
  if (lit < 0.004) return vec3(0.0);
  // From the flake's middle to this pixel, in the sheet's coordinates, then in pixels.
  vec2 d = (f - (0.3 + 0.4 * r.xy)) / cells;
  float det = a.x * b.y - a.y * b.x;
  vec2 px = vec2(d.x * b.y - d.y * b.x, a.x * d.y - a.y * d.x) / (abs(det) > 1e-12 ? det : 1e-12);
  float dot2 = exp(-dot(px, px) / (uFlake.y * uFlake.y));
  // Faded out at the cell's rim, so that a dot the cell is too small for is not cut off square.
  float rim = min(min(f.x, 1.0 - f.x), min(f.y, 1.0 - f.y));
  dot2 *= smoothstep(0.0, 0.12, rim);
  vec3 hue = 0.5 + 0.5 * cos(6.2832 * (fract(r.x * 7.31 + r.y * 3.17) + vec3(0.0, 0.33, 0.67)));
  return mix(vec3(1.0), 2.0 * hue, uFlakeColour.a) * (lit * dot2);
}
void main() {
  vec3 n = normalize(vNormal);
  vec3 v = normalize(vec3(0.0, 0.0, uClip.y) - vWorld);
  vec3 h = normalize(uSun + v + vec3(0.0, 1e-4, 0.0));
  // The sheet's frame: along its lines, which run across the world, and square to that in the sheet.
  vec3 t1 = normalize(cross(n, vec3(0.0, 0.0, 1.0)) + vec3(1e-5, 0.0, 0.0));
  vec3 t2 = cross(n, t1);
  vec2 a = dFdx(vSheet);
  vec2 b = dFdy(vSheet);
  // Flakes lying flat in the sheet (no spread) turn the sun to the eye in every cell as the sheet does: where that
  // is short of `flakes`' least, with a margin for the rounding, none here is lit, and nothing would be added.
  if (uFlake.w == 0.0 && pow(abs(dot(n, h)), uFlake.z) < 0.00396) {
    discard;
  }
  // The cells' size: uFlake.x pixels along the way the sheet is most squeezed on the screen, taken down to a power
  // of two of the mesh's lines, and the next size down fading in as the sheet comes nearer.
  float squeeze = max(max(length(a), length(b)), 1e-6);
  float level = -log2(uFlake.x * squeeze);
  float whole = floor(level);
  float part = level - whole;
  float cells = exp2(whole);
  vec3 light = flakes(cells, a, b, n, t1, t2, h) * (1.0 - part) + flakes(cells * 2.0, a, b, n, t1, t2, h) * part;
  oColor = exposed(uFlakeColour.rgb * light * vEdge);
}";

/// A flake at its brightest, against sunFlakes: a point a pixel or two across has to carry.
const FLAKE_GAIN: f32 = 3.0;

/// The flakes' layers, each a set of its own (sunFlakeLayer1 to 3).
pub const FLAKE_LAYERS: usize = 3;

/// The most flakes across the screen's height: ten to a pixel at 2160 lines, past which nothing more can be seen.
const MAX_FLAKE_DENSITY: f64 = 20000.0;

/// The seed a layer adds to its cells' hash (`flakeBits` in FLAKE_FS, `FlakeLook::one` on the CPU): the golden ratio's
/// bits, so that the layers' cells fall apart; 0 for the first, whose flakes are as they always were.
pub const FLAKE_LAYER_SEED: u32 = 0x9e37_79b9;

/// A frame's flakes, a layer of them: the sun's colour with their strength in it, how far a flake's own colour strays,
/// how many cells there are across the screen's height, a glint's breadth in percent of it, the sharpness, the spread
/// and which layer it is.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Flakes {
    pub colour: [f32; 3],
    pub stray: f32,
    pub density: f32,
    pub size: f32,
    pub sharpness: f32,
    pub spread: f32,
    pub layer: u32,
}

impl Flakes {
    /// The uniforms for a frame `height` pixels high: the cells' and the glints' sizes in its pixels.
    pub fn uniforms(&self, height: f32) -> [(&'static str, Vec<f32>); 3] {
        let cell = height / self.density.max(1.0);
        let radius = (0.5 * self.size / 100.0 * height).max(0.6);
        [
            ("uFlake", vec![cell, radius, self.sharpness, self.spread]),
            ("uFlakeColour", vec![self.colour[0], self.colour[1], self.colour[2], self.stray]),
            ("uFlakeLayer", vec![self.layer as f32]),
        ]
    }
}

/// What of the sun's is drawn under the camera's exposure this frame, onto the composite before the glare is taken
/// from it (postprocess.rs): the share of the sheen added over the wave, the flakes, the star glints' sprites, and
/// the glare; the clouds over them all.
#[derive(Clone, Copy, Debug)]
pub struct Under<'a> {
    /// The way to the sun; any way while it is down, when nothing here is drawn.
    pub sun: [f32; 3],
    pub over: Option<SunGlint>,
    pub flakes: [Option<Flakes>; FLAKE_LAYERS],
    pub stars: &'a [f32],
    pub glare: Option<Glare>,
    pub clouds: Clouds,
}

impl<'a> Under<'a> {
    /// The frame's, from its glint, if the sun is up, its stars' sprites, and its clouds.
    pub fn new(glint: Option<&SunGlint>, s: &NativeSettings, stars: &'a [f32], clouds: Clouds) -> Self {
        Under {
            sun: glint.map_or([0.0, 1.0, 0.0], |g| g.sun),
            over: glint.copied().filter(|g| g.over().is_some()),
            flakes: glint.map_or([None; FLAKE_LAYERS], |g| g.flakes(s)),
            stars,
            glare: glint.and_then(|g| g.glare(s)),
            clouds,
        }
    }

    pub fn any(&self) -> bool {
        self.over.is_some() || self.flakes.iter().any(Option::is_some) || !self.stars.is_empty() || self.glare.is_some()
    }
}

// The glare (sunGlintGlare): a lens's star made from the picture of the highlight itself, rather than laid where the
// surface says one belongs. Four passes, the first three in a small buffer:
//   1. the source: the wave's mesh drawn again, each pixel as bright as its face turns the sun to the eye (its nearness
//      to that raised to sunGlintGlareSharpness), thinning with the sheet towards its edges, the sheet's layers adding;
//   2. the cut: that, spread over the pixels round each, and kept only where enough of them are lit - a broad patch of
//      highlight stays, a hair-thin line of it along a fold goes (sunGlintGlareBreadth);
//   3. the streaks: what is left drawn out along the lens's lines through each pixel - two to eight of them,
//      turned a little - fading along their length, their tips tinged as a rainbow, the patch itself kept as the core;
//      the taps that would read only nothing are passed over, as the cells' brightest says (GLARE_CELLS_FS), and a
//      pixel with nothing lit within the streaks' reach, as the coarse level says, keeps its core alone;
//   4. the result added to the scene's light, in the sun's colour, under the camera's exposure.
// So a star is as big and as bright as the highlight that makes it, comes and goes with it, and a long thin highlight
// makes a long thin glare: nothing is placed, counted or timed.
pub const GLARE_SOURCE_FS: &str = "#version 330 core
in vec3 vWorld;
in vec3 vNormal;
in float vEdge;
in float vShade;
out vec4 oColor;
uniform vec3 uSun;
uniform vec4 uClip;
uniform vec2 uLook;
void main() {
  vec3 n = normalize(vNormal);
  vec3 v = normalize(vec3(0.0, 0.0, uClip.y) - vWorld);
  vec3 h = normalize(uSun + v + vec3(0.0, 1e-4, 0.0));
  oColor = vec4(pow(abs(dot(n, h)), uLook.x) * vEdge * vShade);
}";

pub const GLARE_CUT_FS: &str = "#version 330 core
in vec2 vUv;
out vec4 oColor;
uniform sampler2D uSrc;
uniform vec2 uTexel;
uniform vec2 uCut;
void main() {
  float lit = 0.0;
  float weight = 0.0;
  for (int j = -2; j <= 2; j++) {
    for (int i = -2; i <= 2; i++) {
      float w = exp(-float(i * i + j * j) / 3.0);
      lit += w * min(textureLod(uSrc, vUv + vec2(float(i), float(j)) * uTexel, 0.0).r, 1.0);
      weight += w;
    }
  }
  lit /= weight;
  oColor = vec4(lit * smoothstep(uCut.x, uCut.y, lit));
}";

// The cut's cells, GLARE_CELL texels square, each the brightest of the cut over it and two texels round it: a tap
// reads its four texels round where it lands, so one landing in a cell that holds nothing reads nothing. Taken in two
// passes, as the brightest of a square is the brightest of its rows' brightest: first each row's over a cell's width
// and two texels either side (GLARE_ROWS_FS, a cell wide and the cut's height), then each cell's over as many of
// those rows (GLARE_CELLS_FS) - the same texels, clamped to the cut's edges, as a pass reading the whole square would
// read, without a long run of reads in each of a few hundred pixels. uSize: the cut's size in texels.
pub const GLARE_ROWS_FS: &str = "#version 330 core
out vec4 oColor;
uniform sampler2D uSrc;
uniform vec2 uSize;
void main() {
  ivec2 at = ivec2(gl_FragCoord.xy);
  int most = int(uSize.x) - 1;
  float m = 0.0;
  for (int i = -2; i < 18; i++) {
    m = max(m, texelFetch(uSrc, ivec2(clamp(at.x * 16 + i, 0, most), at.y), 0).r);
  }
  oColor = vec4(m);
}";

pub const GLARE_CELLS_FS: &str = "#version 330 core
out vec4 oColor;
uniform sampler2D uSrc;
uniform vec2 uSize;
void main() {
  ivec2 at = ivec2(gl_FragCoord.xy);
  int most = int(uSize.y) - 1;
  float m = 0.0;
  for (int j = -2; j < 18; j++) {
    m = max(m, texelFetch(uSrc, ivec2(at.x, clamp(at.y * 16 + j, 0, most)), 0).r);
  }
  oColor = vec4(m);
}";

// The coarse level: each texel the brightest of GLARE_COARSE x GLARE_COARSE cells (uCount, the cells' count).
pub const GLARE_COARSE_FS: &str = "#version 330 core
out vec4 oColor;
uniform sampler2D uSrc;
uniform vec2 uCount;
void main() {
  ivec2 at = ivec2(gl_FragCoord.xy) * 4;
  ivec2 most = ivec2(uCount) - 1;
  float m = 0.0;
  for (int j = 0; j < 4; j++) {
    for (int i = 0; i < 4; i++) {
      m = max(m, texelFetch(uSrc, min(at + ivec2(i, j), most), 0).r);
    }
  }
  oColor = vec4(m);
}";

/// The cells' side in the cut's texels, and how far round each its brightest reaches: a tap's four texels lie within
/// a texel and a half of where it lands, the half texel more for the hardware's rounding (GLARE_CELLS_FS).
const GLARE_CELL: i32 = 16;

/// The coarse level's side in cells (GLARE_COARSE_FS).
const GLARE_COARSE: i32 = 4;

// uLook: the streaks' length in the buffer's texels, how many lines, their turn, and how fast they fade along; uTaps:
// how many taps each way, one a texel. A run of taps no longer than a cell, both ways, is passed over where the cells
// round its ends hold nothing (uCells, of uCount cells; uSize, the cut's size in texels): it would add nothing but
// zeros, so the sum is the same to the bit. And where the coarse level (uCoarse) holds nothing over every cell a run
// could read - those within the streaks' length and a texel of this one, clamped to the cells as `brightest` clamps
// them - every run would be passed over, so the core is all there is, as it would have been.
pub const GLARE_STREAK_FS: &str = "#version 330 core
in vec2 vUv;
out vec4 oColor;
uniform sampler2D uSrc;
uniform sampler2D uCells;
uniform sampler2D uCoarse;
uniform vec2 uTexel;
uniform vec2 uSize;
uniform vec2 uCount;
uniform vec4 uLook;
uniform vec3 uColour;
uniform float uTaps;
bool unlit() {
  vec2 p = vUv * uSize;
  float reach = uLook.x + 1.0;
  ivec2 lo = ivec2(clamp(floor((p - reach) / 16.0), vec2(0.0), uCount - 1.0)) / 4;
  ivec2 hi = ivec2(clamp(floor((p + reach) / 16.0), vec2(0.0), uCount - 1.0)) / 4;
  if (hi.x - lo.x > 7 || hi.y - lo.y > 7) {
    return false;
  }
  for (int j = 0; j < 8; j++) {
    if (lo.y + j > hi.y) {
      break;
    }
    for (int i = 0; i < 8; i++) {
      if (lo.x + i > hi.x) {
        break;
      }
      if (texelFetch(uCoarse, lo + ivec2(i, j), 0).r != 0.0) {
        return false;
      }
    }
  }
  return true;
}
float brightest(vec2 a, vec2 b) {
  vec2 ca = floor(a * uSize / 16.0);
  vec2 cb = floor(b * uSize / 16.0);
  ivec2 lo = ivec2(clamp(min(ca, cb), vec2(0.0), uCount - 1.0));
  ivec2 hi = ivec2(clamp(max(ca, cb), vec2(0.0), uCount - 1.0));
  return max(max(texelFetch(uCells, lo, 0).r, texelFetch(uCells, ivec2(hi.x, lo.y), 0).r),
             max(texelFetch(uCells, ivec2(lo.x, hi.y), 0).r, texelFetch(uCells, hi, 0).r));
}
void main() {
  vec3 sum = vec3(textureLod(uSrc, vUv, 0.0).r) * 0.5;
  if (unlit()) {
    oColor = vec4(uColour * sum, 0.0);
    return;
  }
  int taps = int(uTaps);
  int run = max(1, int(16.0 * uTaps / uLook.x));
  for (int k = 0; k < 8; k++) {
    if (float(k) >= uLook.y) {
      break;
    }
    float a = uLook.z + 3.14159265 * float(k) / uLook.y;
    vec2 along = vec2(cos(a), sin(a)) * uTexel * uLook.x;
    int i = 1;
    while (i <= taps) {
      int last = min(i + run - 1, taps);
      vec2 first = along * (float(i) / uTaps);
      vec2 end = along * (float(last) / uTaps);
      if (brightest(vUv + first, vUv + end) == 0.0 && brightest(vUv - first, vUv - end) == 0.0) {
        i = last + 1;
        continue;
      }
      for (; i <= last; i++) {
        float t = float(i) / uTaps;
        float w = pow(1.0 - t, uLook.w) * (8.0 / uTaps);
        vec3 fringe = mix(vec3(1.0), 0.5 + 0.5 * cos(6.2832 * (t * 1.3 + vec3(0.0, 0.33, 0.67))), 0.35 * t);
        sum += fringe * w * (textureLod(uSrc, vUv + along * t, 0.0).r + textureLod(uSrc, vUv - along * t, 0.0).r);
      }
    }
  }
  oColor = vec4(uColour * sum, 0.0);
}";

pub const GLARE_ADD_FS: &str = "#version 330 core
in vec2 vUv;
out vec4 oColor;
uniform sampler2D uSrc;
EXPOSED
void main() {
  oColor = exposed(textureLod(uSrc, vUv, 0.0).rgb);
}";

/// The streaks' length in the glare's buffer, in its texels: the buffer is sized for it, so that the streaks' taps
/// lie close whatever their length on the screen.
const GLARE_TEXELS: f32 = 32.0;
/// How far the lens's lines are turned from square, in radians, and how fast a streak fades along its length.
const GLARE_TURN: f32 = 0.26;
const GLARE_FADE: f32 = 2.2;

/// A frame's glare: the way to the sun, its colour with the strength and the fade in it, how exactly a face has to
/// turn the sun to the eye to light the source, the share of the pixels round a place that have to be lit for it to
/// stay (from none of it to all of it), the streaks' length as a share of the screen's height, how many lines the
/// lens draws them along, the frame's aspect, and the buffer's resolution against the default (sunGlintGlareResolution).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Glare {
    pub sun: [f32; 3],
    pub colour: [f32; 3],
    pub sharpness: f32,
    pub cut: [f32; 2],
    pub length: f32,
    pub lines: f32,
    pub aspect: f32,
    pub resolution: f32,
}

impl Glare {
    /// The glare's buffer for a frame `width` x `height`: as high as puts the streaks' length at GLARE_TEXELS of its
    /// texels times the resolution, no bigger than half the frame at 1 (the whole of it from 2).
    pub fn size(&self, width: i32, height: i32) -> (i32, i32) {
        let most = ((height as f32 * 0.5 * self.resolution.max(1.0)).round() as i32).min(height).max(64);
        let h = ((GLARE_TEXELS * self.resolution / self.length.max(1e-3)).round() as i32).clamp(64, most);
        (((h as f32 * width as f32 / height.max(1) as f32).round() as i32).max(64), h)
    }

    /// The step between the cut's taps, for a buffer whose texel is `texel`: as many texels as the resolution, so that
    /// it gathers over the same share of the screen whatever the resolution.
    pub fn cut_texel(&self, texel: [f32; 2]) -> [f32; 2] {
        texel.map(|t| t * self.resolution)
    }

    /// How many taps each streak takes each way in a buffer `high` texels high: one a texel of its length, and no fewer
    /// than GLARE_TEXELS times the resolution.
    pub fn taps(&self, high: i32) -> f32 {
        (GLARE_TEXELS * self.resolution).max(self.length * high as f32).round().clamp(8.0, 128.0)
    }

    /// The source's uniforms but the camera's 4th Wall, with the eye's move (`wave::dolly_clip`).
    pub fn source_uniforms(&self, dolly: [f32; 2]) -> Vec<(&'static str, Vec<f32>)> {
        vec![
            ("uSun", self.sun.to_vec()),
            ("uClip", vec![1.0 / TAN_HALF_FOV, EYE_Z, self.aspect, Z_OVER_W]),
            ("uDolly", dolly.to_vec()),
            ("uLook", vec![self.sharpness, 0.0]),
        ]
    }

    /// The streaks' uniforms in a buffer `wide` x `high` texels: their length there, their lines, turn and fade, the
    /// colour, and the buffer's and its cells' sizes (`cells`).
    pub fn streak_uniforms(&self, wide: i32, high: i32) -> Vec<(&'static str, Vec<f32>)> {
        let (cw, ch) = cells(wide, high);
        vec![
            ("uLook", vec![self.length * high as f32, self.lines, GLARE_TURN, GLARE_FADE]),
            ("uColour", self.colour.to_vec()),
            ("uTaps", vec![self.taps(high)]),
            ("uSize", vec![wide as f32, high as f32]),
            ("uCount", vec![cw as f32, ch as f32]),
        ]
    }
}

/// The cells over a glare's buffer `wide` x `high` (GLARE_CELLS_FS), as many across and down as cover it.
pub fn cells(wide: i32, high: i32) -> (i32, i32) {
    ((wide + GLARE_CELL - 1) / GLARE_CELL, (high + GLARE_CELL - 1) / GLARE_CELL)
}

/// The glare's buffers of brightest values for a buffer `wide` x `high`: the rows (a cell wide, the buffer's height),
/// the cells, and the coarse level over them.
pub fn brightest_sizes(wide: i32, high: i32) -> [(i32, i32); 3] {
    let (cw, ch) = cells(wide, high);
    [(cw, high), (cw, ch), ((cw + GLARE_COARSE - 1) / GLARE_COARSE, (ch + GLARE_COARSE - 1) / GLARE_COARSE)]
}

/// OpenGL's drawing of the sun's own light under the exposure (`Under`): the share of the sheen over the wave, the
/// flakes, the stars and the glare - their programs, the glare's three buffers (the source, the cut and the streaks),
/// the stars' vertices, and the quad.
pub struct SunGl {
    glint: Program,
    flakes: Option<Program>,
    stars: Program,
    stars_vao: glow::VertexArray,
    stars_vbo: glow::Buffer,
    source: Program,
    cut: Program,
    rows: Program,
    cells: Program,
    coarse: Program,
    streak: Program,
    add: Program,
    targets: Option<[Target; 3]>,
    /// The rows, the cells and the coarse level (`brightest_sizes`).
    cell_targets: Option<[Target; 3]>,
    quad: glow::VertexArray,
}

const MESH_UNIFORMS: [&str; 5] = ["uSun", "uClip", "uDolly", "uFourthWall", "uFourthWallOn"];
const EXPOSE_UNIFORMS: [&str; 3] = ["uBoost", "uExpose", "uExposeMode"];
const CLOUD_UNIFORMS: [&str; 2] = ["uCloud", "uCloudLook"];

fn names(lists: &[&[&'static str]]) -> Vec<&'static str> {
    lists.iter().flat_map(|l| l.iter().copied()).collect()
}

impl SunGl {
    pub fn new(gl: &Gl) -> Self {
        let quad_vs = crate::gl_util::FULLSCREEN_VS;
        let mesh = ["aPos", "aNormal", "aUv"];
        unsafe {
            let stars_vao = gl.create_vertex_array().expect("vertex array");
            let stars_vbo = gl.create_buffer().expect("buffer");
            gl.bind_vertex_array(Some(stars_vao));
            gl.bind_buffer(glow::ARRAY_BUFFER, Some(stars_vbo));
            for i in 0..4 {
                gl.enable_vertex_attrib_array(i);
                gl.vertex_attrib_pointer_f32(i, 4, glow::FLOAT, false, (FLOATS * 4) as i32, (i * 16) as i32);
            }
            gl.bind_vertex_array(None);
            gl.bind_buffer(glow::ARRAY_BUFFER, None);
            SunGl {
                glint: Program::new(gl, &full(GLINT_VS), &full(GLINT_FS), &mesh, &names(&[&MESH_UNIFORMS, &["uColour", "uLook"], &EXPOSE_UNIFORMS, &CLOUD_UNIFORMS])),
                flakes: None,
                stars: Program::new(gl, &full(STAR_VS), &full(STAR_FS), &["aPos", "aNormal", "aView", "aColor"], &names(&[&EXPOSE_UNIFORMS, &CLOUD_UNIFORMS])),
                stars_vao,
                stars_vbo,
                source: Program::new(gl, &full(GLINT_VS), &full(GLARE_SOURCE_FS), &mesh, &names(&[&MESH_UNIFORMS, &["uLook"], &CLOUD_UNIFORMS])),
                cut: Program::new(gl, quad_vs, GLARE_CUT_FS, &["aPos"], &["uSrc", "uTexel", "uCut"]),
                rows: Program::new(gl, quad_vs, GLARE_ROWS_FS, &["aPos"], &["uSrc", "uSize"]),
                cells: Program::new(gl, quad_vs, GLARE_CELLS_FS, &["aPos"], &["uSrc", "uSize"]),
                coarse: Program::new(gl, quad_vs, GLARE_COARSE_FS, &["aPos"], &["uSrc", "uCount"]),
                streak: Program::new(gl, quad_vs, GLARE_STREAK_FS, &["aPos"], &["uSrc", "uCells", "uCoarse", "uTexel", "uSize", "uCount", "uLook", "uColour", "uTaps"]),
                add: Program::new(gl, quad_vs, &full(GLARE_ADD_FS), &["aPos"], &names(&[&["uSrc"], &EXPOSE_UNIFORMS])),
                targets: None,
                cell_targets: None,
                quad: crate::gl_util::quad(gl),
            }
        }
    }

    /// Frees the glare's buffers while it is off.
    pub fn release_glare(&mut self, gl: &Gl) {
        if let Some(targets) = self.targets.take() {
            for t in targets {
                t.release(gl);
            }
        }
        if let Some(targets) = self.cell_targets.take() {
            for t in targets {
                t.release(gl);
            }
        }
    }

    /// Draws the frame's `under` onto `target`, the screen the composite wrote, added to it: `expose` and `boost`
    /// the composite's exposure and auto exposure's texture (postprocess.rs's EXPOSED), `mesh` the wave's mesh as
    /// `spline.rs` draws it (its vertex array and index count), and `view` the 4th Wall's camera, if any.
    #[allow(clippy::too_many_arguments)]
    pub fn draw(&mut self, gl: &Gl, under: &Under, target: &Target, expose: &Expose, boost: glow::Texture, mesh: (glow::VertexArray, i32), view: Option<&crate::fourth_wall::View>) {
        let (width, height) = (target.width, target.height);
        if width <= 0 || height <= 0 || !under.any() {
            return;
        }
        let aspect = width as f64 / height as f64;
        let dolly = crate::wave::subframes().last().map_or(0.0, |s| s.0);
        let clip = crate::wave::dolly_clip(dolly);
        // The exposure's and the clouds' uniforms, auto exposure's texture on unit 1.
        let exposed = |p: &Program| unsafe {
            gl.uniform_1_i32(p.u("uBoost"), 1);
            set(gl, p, &expose.uniforms());
        };
        let clouded = |p: &Program| set(gl, p, &under.clouds.uniforms());
        let onto = |p: &Program| unsafe {
            target.bind(gl);
            gl.enable(glow::BLEND);
            gl.blend_equation(glow::FUNC_ADD);
            gl.blend_func(glow::ONE, glow::ONE);
            gl.use_program(Some(p.prog));
        };
        unsafe {
            gl.disable(glow::SCISSOR_TEST);
            gl.active_texture(glow::TEXTURE1);
            gl.bind_texture(glow::TEXTURE_2D, Some(boost));
            gl.active_texture(glow::TEXTURE0);
        }
        // The share of the sheen over the wave, and the flakes: the mesh again, each.
        if let Some(glint) = &under.over {
            let p = &self.glint;
            onto(p);
            set(gl, p, &glint.uniforms(clip));
            exposed(p);
            clouded(p);
            crate::spline::set_fourth_wall(gl, p.u("uFourthWall"), p.u("uFourthWallOn"), view, aspect, dolly);
            unsafe {
                gl.bind_vertex_array(Some(mesh.0));
                gl.draw_elements(glow::TRIANGLE_STRIP, mesh.1, glow::UNSIGNED_SHORT, 0);
            }
        }
        // Each layer of the flakes, the mesh again.
        for flakes in under.flakes.iter().flatten() {
            let p = self.flakes.get_or_insert_with(|| {
                Program::new(gl, &full(FLAKE_VS), &full(FLAKE_FS), &["aPos", "aNormal", "aUv"], &names(&[&MESH_UNIFORMS, &["uFlake", "uFlakeColour", "uFlakeLayer"], &EXPOSE_UNIFORMS, &CLOUD_UNIFORMS]))
            });
            onto(p);
            set(gl, p, &flakes.uniforms(height as f32));
            set(gl, p, &[("uSun", under.sun.to_vec()), ("uClip", vec![1.0 / TAN_HALF_FOV, EYE_Z, aspect as f32, Z_OVER_W]), ("uDolly", clip.to_vec())]);
            exposed(p);
            clouded(p);
            crate::spline::set_fourth_wall(gl, p.u("uFourthWall"), p.u("uFourthWallOn"), view, aspect, dolly);
            unsafe {
                gl.bind_vertex_array(Some(mesh.0));
                gl.draw_elements(glow::TRIANGLE_STRIP, mesh.1, glow::UNSIGNED_SHORT, 0);
            }
        }
        // The stars' sprites.
        if !under.stars.is_empty() {
            let p = &self.stars;
            onto(p);
            exposed(p);
            clouded(p);
            unsafe {
                gl.bind_vertex_array(Some(self.stars_vao));
                gl.bind_buffer(glow::ARRAY_BUFFER, Some(self.stars_vbo));
                gl.buffer_data_u8_slice(glow::ARRAY_BUFFER, crate::gl_util::as_bytes(under.stars), glow::STREAM_DRAW);
                gl.draw_arrays(glow::TRIANGLES, 0, (under.stars.len() / FLOATS) as i32);
                gl.bind_buffer(glow::ARRAY_BUFFER, None);
            }
        }
        // The glare, made from the highlight's own picture; its buffers are freed while it is off.
        match &under.glare {
            Some(glare) => self.draw_glare(gl, glare, under, target, expose, mesh, view),
            None => self.release_glare(gl),
        }
        unsafe {
            gl.disable(glow::BLEND);
            gl.bind_vertex_array(None);
        }
    }

    /// The glare: its source from the mesh, the cut and the streaks in its own buffers, then the result added onto
    /// `target` under the exposure.
    #[allow(clippy::too_many_arguments)]
    fn draw_glare(&mut self, gl: &Gl, glare: &Glare, under: &Under, target: &Target, expose: &Expose, mesh: (glow::VertexArray, i32), view: Option<&crate::fourth_wall::View>) {
        let (width, height) = (target.width, target.height);
        let (w, h) = glare.size(width, height);
        if self.targets.as_ref().is_some_and(|t| (t[0].width, t[0].height) != (w, h)) {
            self.release_glare(gl);
        }
        let targets = self.targets.get_or_insert_with(|| std::array::from_fn(|_| Target::new(gl, w, h, true, glow::LINEAR)));
        let (cw, ch) = cells(w, h);
        let cell_targets = self.cell_targets.get_or_insert_with(|| brightest_sizes(w, h).map(|(x, y)| Target::new(gl, x, y, true, glow::NEAREST)));
        let texel = [1.0 / w as f32, 1.0 / h as f32];
        unsafe {
            gl.active_texture(glow::TEXTURE0);
            // The source: the mesh, its layers adding.
            targets[0].bind(gl);
            gl.clear_color(0.0, 0.0, 0.0, 0.0);
            gl.clear(glow::COLOR_BUFFER_BIT);
            gl.enable(glow::BLEND);
            gl.blend_equation(glow::FUNC_ADD);
            gl.blend_func(glow::ONE, glow::ONE);
            let p = &self.source;
            gl.use_program(Some(p.prog));
            let dolly = crate::wave::subframes().last().map_or(0.0, |s| s.0);
            set(gl, p, &glare.source_uniforms(crate::wave::dolly_clip(dolly)));
            set(gl, p, &under.clouds.uniforms());
            crate::spline::set_fourth_wall(gl, p.u("uFourthWall"), p.u("uFourthWallOn"), view, width as f64 / height as f64, dolly);
            gl.bind_vertex_array(Some(mesh.0));
            gl.draw_elements(glow::TRIANGLE_STRIP, mesh.1, glow::UNSIGNED_SHORT, 0);
            // The cut, then the streaks.
            gl.disable(glow::BLEND);
            gl.bind_vertex_array(Some(self.quad));
            targets[1].bind(gl);
            let p = &self.cut;
            gl.use_program(Some(p.prog));
            gl.bind_texture(glow::TEXTURE_2D, Some(targets[0].tex));
            gl.uniform_1_i32(p.u("uSrc"), 0);
            let step = glare.cut_texel(texel);
            gl.uniform_2_f32(p.u("uTexel"), step[0], step[1]);
            gl.uniform_2_f32(p.u("uCut"), glare.cut[0], glare.cut[1]);
            gl.draw_arrays(glow::TRIANGLE_STRIP, 0, 4);
            // The cells' brightest: the rows, the cells, the coarse level.
            for (i, (p, from)) in [(&self.rows, targets[1].tex), (&self.cells, cell_targets[0].tex), (&self.coarse, cell_targets[1].tex)].into_iter().enumerate() {
                cell_targets[i].bind(gl);
                gl.use_program(Some(p.prog));
                gl.bind_texture(glow::TEXTURE_2D, Some(from));
                gl.uniform_1_i32(p.u("uSrc"), 0);
                if i < 2 {
                    gl.uniform_2_f32(p.u("uSize"), w as f32, h as f32);
                } else {
                    gl.uniform_2_f32(p.u("uCount"), cw as f32, ch as f32);
                }
                gl.draw_arrays(glow::TRIANGLE_STRIP, 0, 4);
            }
            targets[2].bind(gl);
            let p = &self.streak;
            gl.use_program(Some(p.prog));
            gl.bind_texture(glow::TEXTURE_2D, Some(targets[1].tex));
            gl.uniform_1_i32(p.u("uSrc"), 0);
            gl.active_texture(glow::TEXTURE2);
            gl.bind_texture(glow::TEXTURE_2D, Some(cell_targets[1].tex));
            gl.uniform_1_i32(p.u("uCells"), 2);
            gl.active_texture(glow::TEXTURE3);
            gl.bind_texture(glow::TEXTURE_2D, Some(cell_targets[2].tex));
            gl.uniform_1_i32(p.u("uCoarse"), 3);
            gl.active_texture(glow::TEXTURE0);
            gl.uniform_2_f32(p.u("uTexel"), texel[0], texel[1]);
            set(gl, p, &glare.streak_uniforms(w, h));
            gl.draw_arrays(glow::TRIANGLE_STRIP, 0, 4);
            gl.active_texture(glow::TEXTURE3);
            gl.bind_texture(glow::TEXTURE_2D, None);
            gl.active_texture(glow::TEXTURE2);
            gl.bind_texture(glow::TEXTURE_2D, None);
            gl.active_texture(glow::TEXTURE0);
            // Onto the scene's light.
            target.bind(gl);
            gl.enable(glow::BLEND);
            gl.blend_func(glow::ONE, glow::ONE);
            let p = &self.add;
            gl.use_program(Some(p.prog));
            gl.bind_texture(glow::TEXTURE_2D, Some(targets[2].tex));
            gl.uniform_1_i32(p.u("uSrc"), 0);
            gl.uniform_1_i32(p.u("uBoost"), 1);
            set(gl, p, &expose.uniforms());
            gl.draw_arrays(glow::TRIANGLE_STRIP, 0, 4);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::settings::WaveSettings;
    use chrono::NaiveDate;

    /// The glint goes with the sun: off, gone under the screen, in fully above its dawn, redder low than high.
    #[test]
    fn goes_with_the_sun() {
        let mut s = NativeSettings::default();
        s.sun_glint = 0.0;
        assert!(SunGlint::new(&s, [0.5, 0.8], 16.0 / 9.0, 1.0).is_none(), "none switched off");
        s.sun_glint = 1.0;
        assert!(SunGlint::new(&s, [0.5, -0.2], 16.0 / 9.0, 1.0).is_none(), "under the screen");
        let high = SunGlint::new(&s, [0.5, 0.9], 16.0 / 9.0, 1.0).expect("high up");
        let low = SunGlint::new(&s, [0.1, 0.1], 16.0 / 9.0, 1.0).expect("low, half in");
        assert!((high.up - 1.0).abs() < 1e-6 && (high.level - s.sun_glint_strength as f32 * STRENGTH).abs() < 1e-6, "in fully high up: {}", high.level);
        assert!(low.level < high.level && low.level > 0.0, "half in low: {}", low.level);
        assert!(low.tint[2] / low.tint[0] < high.tint[2] / high.tint[0], "redder low: {:?} {:?}", low.tint, high.tint);
        assert!(low.sun[0] < 0.0 && high.sun[1] > 0.0 && high.sun[2] < 0.0, "towards the sun, behind the scene: {:?}", high.sun);
    }

    /// The glare is off until asked for, sized so that its streaks are as many texels long whatever their length on
    /// the screen, and never bigger than half the frame.
    #[test]
    fn glare_is_sized_for_its_streaks() {
        let mut s = NativeSettings::default();
        let glint = SunGlint::new(&s, [0.5, 0.9], 16.0 / 9.0, 1.0).unwrap();
        s.sun_glint_glare = 0.0;
        assert!(glint.glare(&s).is_none(), "none at 0");
        s.sun_glint_glare = 1.0;
        for (length, width, height) in [(10.0, 1920, 1080), (3.0, 1920, 1080), (30.0, 3840, 2160)] {
            for resolution in [0.5, 1.0, 2.0, 4.0] {
                s.sun_glint_glare_length = length;
                s.sun_glint_glare_resolution = resolution;
                let glare = glint.glare(&s).unwrap();
                let (w, h) = glare.size(width, height);
                let most = if resolution > 1.0 { height } else { height / 2 };
                assert!(h <= most && w >= 64, "{w} x {h}");
                let texels = glare.streak_uniforms(w, h)[0].1[0];
                assert!(texels <= glare.taps(h) + 0.5, "its taps stay close at {length} %, {resolution}x: {texels} texels");
            }
        }
        s.sun_glint_glare_resolution = 1.0;
        s.sun_glint_glare_length = 10.0;
        assert_eq!(glint.glare(&s).unwrap().taps(320), GLARE_TEXELS, "the default's taps as they were");
    }

    /// All of it through the wave's shading leaves nothing to add over the frame, and the other way round.
    #[test]
    fn shares_between_the_two_ways() {
        let mut s = NativeSettings::default();
        s.sun_glint = 1.0;
        s.sun_glint_through_wave = 1.0;
        let all = SunGlint::new(&s, [0.5, 0.9], 16.0 / 9.0, 1.0).unwrap();
        assert!(all.over().is_none() && all.through_wave().is_some());
        s.sun_glint_through_wave = 0.0;
        let none = SunGlint::new(&s, [0.5, 0.9], 16.0 / 9.0, 1.0).unwrap();
        assert!(none.over().is_some() && none.through_wave().is_none());
    }

    /// The sun is eased as the backdrop is: shown at once at first, then each moment over its seconds, from where it
    /// stood, by the scene's smoothstep.
    #[test]
    fn sun_eases_as_the_backdrop_does() {
        let date = NaiveDate::from_ymd_opt(2026, 6, 15).unwrap().and_hms_opt(12, 0, 0).unwrap();
        let mut ease = SunEase::default();
        let first = Moment { date, seconds: 2.0, serial: 1, ease: Default::default() };
        assert_eq!(ease.update(&first, [0.2, 0.5], 0.1), [0.2, 0.5], "the first at once");
        let next = Moment { date, seconds: 2.0, serial: 2, ease: Default::default() };
        assert_eq!(ease.update(&next, [0.8, 0.5], 1.0), [0.2, 0.5], "a new moment starts from where the sun stood");
        let half = ease.update(&next, [0.8, 0.5], 1.0);
        assert!((half[0] - 0.5).abs() < 1e-6, "half way at half its seconds: {half:?}");
        assert_eq!(ease.update(&next, [0.8, 0.5], 1.0), [0.8, 0.5], "there at the end");
    }

    /// Stars come from the surface's angle to the sun alone: the same wave under the same sun shows the same stars
    /// whatever frames went before, they move with the sun, and there are none without the glint.
    #[test]
    fn stars_come_from_the_angle_alone() {
        let ws = WaveSettings::default();
        let mut wave = Wave::new();
        for _ in 0..60 {
            wave.update(&ws, 1.0 / 60.0, 16.0 / 9.0, true);
        }
        let mut s = NativeSettings::default();
        s.sun_glint = 1.0;
        s.sun_glint_star_sharpness = 20.0;
        let frame = maru::Frame { now: 0.0, dt: 1.0 / 60.0, settings: &s, music: false, heard: maru::Heard::default(), width: 1280, height: 720, dolly: 0.0, sun: None };
        let morning = SunGlint::new(&s, [0.1, 0.6], 16.0 / 9.0, 1.0).unwrap();
        let evening = SunGlint::new(&s, [0.9, 0.6], 16.0 / 9.0, 1.0).unwrap();
        let (mut fresh, mut used) = (Stars::default(), Stars::default());
        used.update(&mut wave, Some(&evening), &frame);
        used.update(&mut wave, Some(&morning), &frame);
        fresh.update(&mut wave, Some(&morning), &frame);
        assert!(!fresh.out.is_empty() && fresh.out.len().is_multiple_of(6 * FLOATS), "some star shows under a broad enough lobe");
        assert!(fresh.out.len() <= 6 * FLOATS * s.sun_glint_star_count as usize, "no more than asked");
        assert!(fresh.out == used.out, "the same wave and sun, the same stars: nothing is kept between frames");
        let mut other = Stars::default();
        other.update(&mut wave, Some(&evening), &frame);
        assert!(other.out != fresh.out, "they move with the sun");
        fresh.update(&mut wave, None, &frame);
        assert!(fresh.out.is_empty(), "none without the glint");
        let mut off = s.clone();
        off.sun_glint_stars = 0.0;
        let frame = maru::Frame { settings: &off, ..frame };
        fresh.update(&mut wave, Some(&morning), &frame);
        assert!(fresh.out.is_empty(), "none at sunGlintStars 0");
    }

    /// Nothing of the sun's is drawn with the sun down or its parts set to nothing, and each part comes with its knob.
    #[test]
    fn under_holds_what_the_knobs_ask() {
        let mut s = NativeSettings::default();
        let none = Under::new(None, &s, &[], Clouds::default());
        assert!(!none.any(), "nothing with the sun down");
        let glint = SunGlint::new(&s, [0.5, 0.9], 16.0 / 9.0, 1.0).unwrap();
        s.sun_glint_glare = 0.0;
        s.sun_flakes = 0.0;
        s.sun_flake_layer2 = 0.0;
        s.sun_flake_layer3 = 0.0;
        assert!(!Under::new(Some(&glint), &s, &[], Clouds::default()).any(), "nothing with the glare and the flakes off, and no stars");
        s.sun_flakes = 1.0;
        let under = Under::new(Some(&glint), &s, &[], Clouds::default());
        assert!(under.flakes[0].is_some() && under.flakes[1].is_none() && under.glare.is_none() && under.over.is_none());
        // Each layer by its own switch, and each laid out apart.
        s.sun_flake_layer1 = 0.0;
        s.sun_flake_layer3 = 1.0;
        let under = Under::new(Some(&glint), &s, &[], Clouds::default());
        assert!(under.flakes[0].is_none() && under.flakes[2].is_some_and(|f| f.layer == 2));
        s.sun_clouds = 0.0;
        assert_eq!(Clouds::new(&s, 100.0), Clouds::default(), "a clear sky with the clouds off");
        s.sun_clouds = 0.5;
        let (a, b) = (Clouds::new(&s, 100.0), Clouds::new(&s, 160.0));
        assert!(a.amount == 0.5 && a.drift != b.drift && (0.0..256.0).contains(&b.drift), "they drift, within the lattice");
    }

    /// The mesh's clip-space normal, taken into the world, is square to the surface there: to the slopes along the
    /// lines and across them, read from the neighbouring vertices' places in the world.
    #[test]
    fn normal_is_square_to_the_surface() {
        let s = WaveSettings::default();
        let mut wave = Wave::new();
        for _ in 0..60 {
            wave.update(&s, 1.0 / 60.0, 16.0 / 9.0, true);
        }
        let aspect = 16.0 / 9.0;
        let record = wave.mesh.len() / (MESH * MESH);
        let unit = |a: [f32; 3]| normalize(a);
        // And the wrong sign on z would not be, wherever the sheet slopes away in depth: somewhere among these.
        let mut told = false;
        for (ix, iy) in [(64, 64), (20, 40), (100, 90), (50, 110), (90, 30)] {
            let mut at = |ix: usize, iy: usize| world(wave.vertex(ix, iy), aspect);
            let (p, q) = (at(ix + 1, iy), at(ix - 1, iy));
            let along = unit(sub(p, q));
            let (p, q) = (at(ix, iy + 1), at(ix, iy - 1));
            let across = unit(sub(p, q));
            let v = record * (MESH * iy + ix);
            let n = unit(world_normal([wave.mesh[v + 4], wave.mesh[v + 5], wave.mesh[v + 6]], aspect));
            assert!(dot(n, along).abs() < 0.03, "square to the line at ({ix}, {iy}): {}", dot(n, along));
            assert!(dot(n, across).abs() < 0.03, "square across the lines at ({ix}, {iy}): {}", dot(n, across));
            let flipped = unit([n[0], n[1], -n[2]]);
            told |= dot(flipped, along).abs() > 0.03 || dot(flipped, across).abs() > 0.03;
        }
        assert!(told, "the z's sign tells somewhere");
    }
}
