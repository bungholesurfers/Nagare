//! The sun's light in the water behind the wave - the native app's own. The backdrop is taken as a volume of water,
//! lit from the sun as the wave is: the light the water's ripples gather and spread, which draws the caustics' net
//! on the wave (`wavelight.rs`), comes down through all of that water as shafts, and the clouds before the sun
//! (`sunglint.rs`) cut their shadows through it. Nothing of it is laid over the scene's own things - the wave, the
//! sparkles, Nagare-maru, the disco ball: it is a gain on the backdrop alone, taken in the composite before the
//! wave's light is added (`postprocess.rs`'s uVolume), so that it keeps each month's colours, fades with the scene,
//! and goes through the exposure, the tone curve and the glare as the backdrop does.
//!
//! Each pixel looks along its line of sight through the water, and gets the light of every place along it, less
//! what the water has taken on the way. That sum is worked out exactly rather than sampled, which is what keeps it
//! soft and still: the surface is a number of ripples, each a sine across the water; to first order a ripple makes
//! the light under it brighter and darker by its curvature, the same all the way down along the sun's rays; so along
//! a line of sight the light of one ripple is a sine of the distance, and its sum against the water's exponential
//! loss has a closed form - `(A l + B b) l / (l^2 + b^2)`, with `l` the loss over a unit of distance, `b` how fast
//! the line of sight crosses the ripple, and `A` and `B` the sine and cosine of the ripple's phase at the eye. Where
//! the eye looks along the sun's rays, `b` is nothing and the ripple's light shows whole; the faster a line of
//! sight crosses it, the more its bright and dark even out. On the screen that is a soft band through the sun's
//! place for each ripple, as wide as the water is clear, brightening, dimming and leaning from side to side as the
//! ripple runs: shafts fanning out from the sun, as they do seen from under water. Only the light is kept of them -
//! the dark between is the water as it was. The water takes the light with
//! the distance (sunShaftDepth) and with the depth below the top of the picture (sunShaftFall), so it is brighter
//! up towards the surface. The clouds are read at a few places along the line of sight. It is soft, so it is worked
//! out in a small buffer (sunShaftDetail lines high, whatever the screen's size) and read smoothly from it.

use crate::disco::{EYE_Z, TAN_HALF_FOV};
use crate::settings::NativeSettings;
use crate::sunglint::{Clouds, SunGlint, SHEET_HIGH, SUN_SHADE};
use crate::wavelight::net_scale;

/// How many ripples the water's surface is made of here.
pub const RIPPLES: usize = 12;
/// How many places along a line of sight the clouds are read at (the program's own count, which the test holds it to).
#[cfg(test)]
const CLOUD_TAPS: usize = 12;

// uClip: the camera's p11, the eye's z and the aspect. uSun: the way to the sun. uShaft: the strength; how much of
// the clear water's own light is taken off again (1 less sunShaftHaze: at 1 only the shafts brighten the backdrop and
// only the clouds' shadows darken it); how much it gathers towards the sun; and how much of that is towards straight
// up instead (sunShaftSky). uShaftDepth: what the water takes
// over a unit of distance, what it takes over a unit going down, and the top of the picture in the world. uRay: a
// ripple's wave vector in the plane the sun's rays cross (two numbers), and its strength times the sine and the
// cosine of its phase at the eye.
pub const SHAFT_FS: &str = "#version 330 core
in vec2 vUv;
out vec4 oColor;
uniform vec4 uClip;
uniform vec3 uSun;
uniform vec4 uShaft;
uniform vec4 uShaftDepth;
uniform vec4 uRay[12];
SUN_SHADE
void main() {
  // The line of sight, a unit into the picture, and how far from the sun's it lies.
  vec2 ndc = vUv * 2.0 - 1.0;
  vec2 r = vec2(ndc.x * uClip.z / uClip.x, ndc.y / uClip.x);
  vec2 v = r + uSun.xy / uSun.z;
  // What the water takes over a unit along it: with the distance, and more going down, less going up.
  float rate = uShaftDepth.x;
  float loss = max(rate - r.y * uShaftDepth.y, 0.25 * rate);
  float clear = exp(-uShaftDepth.z * uShaftDepth.y) * rate / loss;
  float rays = 0.0;
  for (int i = 0; i < 12; i++) {
    float b = dot(uRay[i].xy, v);
    rays += (uRay[i].z * loss + uRay[i].w * b) * loss / (loss * loss + b * b);
  }
  // The clouds, at places that each hold as much of the line of sight's light as the next.
  float shade = 1.0;
  if (uCloud.x > 0.0) {
    shade = 0.0;
    for (int j = 0; j < 12; j++) {
      float z = -log(1.0 - (float(j) + 0.5) / 12.0) / loss;
      shade += sunShade(vec3(r * z, uClip.y - z));
    }
    shade /= 12.0;
  }
  // The light gathers towards the sun, and of sunShaftSky's share towards straight up: under water the whole sky
  // shows in a window overhead (Snell's), and the water glows brightest looking up, whatever the sun's way.
  vec3 look = normalize(vec3(r, -1.0));
  float toSun = pow(max(0.5 + 0.5 * dot(look, uSun), 0.0), uShaft.z);
  toSun = mix(toSun, pow(max(0.5 + 0.5 * look.y, 0.0), uShaft.z), uShaft.w);
  // Only the light the ripples gather is kept, the dark between let go by a soft knee: shafts are light, and their
  // dark halves would meet at the sun as dark spokes.
  rays = 0.5 * (rays + sqrt(rays * rays + 0.05));
  oColor = vec4(uShaft.x * toSun * clear * (shade * (1.0 + rays) - uShaft.y));
}";

/// The way to the sun the shafts fan out from: `sun`, the backdrop's sun, its place on the screen raised `lift` of
/// the way (sunShaftLift, 0 to 1) to `above` of the screen's heights over the top of the picture (sunShaftAbove) - as
/// the sun seen from under water stands higher than it is, the surface bending its light down. A sun higher than that
/// stays where it is, and it only rises: across, it stays the sun's. The screen's top lies at the same height whatever
/// its width, so at a lift of 1 the shafts' centre is above the picture on any screen. At a lift of 0 the sun itself,
/// to the bit. The sun, its glint and everything else of it stay where they are; only the shafts take this.
fn lifted(sun: [f32; 3], lift: f32, above: f32) -> [f32; 3] {
    if lift <= 0.0 || sun[2] >= 0.0 {
        return sun;
    }
    let (x, y) = (sun[0] / -sun[2], sun[1] / -sun[2]);
    let to = TAN_HALF_FOV * (1.0 + 2.0 * above);
    if y >= to {
        return sun;
    }
    let y = y + lift * (to - y);
    let n = (x * x + y * y + 1.0).sqrt();
    [x / n, y / n, -1.0 / n]
}

/// The program's text with the clouds put in.
pub fn fs() -> String {
    SHAFT_FS.replace("SUN_SHADE\n", SUN_SHADE)
}

/// The program's uniforms: `uRay` is an array, set whole.
pub const UNIFORMS: &[&str] = &["uClip", "uSun", "uShaft", "uShaftDepth", "uRay", "uCloud", "uCloudLook"];

/// A frame's light in the water (sunShafts): how strong, how much of the clear water's light is taken off again,
/// how much it gathers towards the sun, the ripples (each its wave vector and its strength times the sine and the
/// cosine of its phase at the eye), the way to the sun, the distance the water takes the light over and what it
/// takes over a unit going down, the buffer's height in lines and the frame's aspect, and the clouds.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Shafts {
    pub strength: f32,
    pub base: f32,
    pub to_sun: f32,
    pub sky: f32,
    pub rays: [[f32; 4]; RIPPLES],
    pub sun: [f32; 3],
    pub depth: f32,
    pub fall: f32,
    pub lines: u32,
    pub aspect: f32,
    pub clouds: Clouds,
}

impl Shafts {
    /// The light in the water under `glint`'s sun at `now` seconds of the scene's clock: None with it off. It goes
    /// with the sun's height; the scene's fade is in the backdrop it is a gain on.
    pub fn new(s: &NativeSettings, glint: &SunGlint, clouds: Clouds, now: f64) -> Option<Self> {
        let strength = s.sun_shafts.max(0.0) as f32 * glint.up;
        if strength <= 0.0 {
            return None;
        }
        // The water's ripples: the size of the caustics' net (times sunShaftSize) and their pace. Their ways lie a
        // golden angle apart, each finer than the last, each running at its own rate; a ripple's phase at the eye
        // is its phase where the sun's ray through the eye meets the surface, worked out in doubles and kept within
        // a turn, so that days of running cost the floats nothing.
        let scale = net_scale(s.sun_caustic_size * s.sun_shaft_size.max(0.01)) as f64;
        let t = now * s.sun_caustic_speed.max(0.0);
        let sun = lifted(glint.sun, s.sun_shaft_lift.clamp(0.0, 1.0) as f32, s.sun_shaft_above.clamp(0.0, 8.0) as f32);
        let slant = [sun[0] as f64 / sun[2] as f64, sun[1] as f64 / sun[2] as f64];
        let eye = [-slant[0] * EYE_Z as f64 * scale, -slant[1] * EYE_Z as f64 * scale];
        // Their strengths: finer ripples count less, and together they move the light by about a half each way.
        let weight = |i: usize| 1.0 / (1.0 + 0.25 * i as f64).sqrt();
        let norm = 0.7 / (0..RIPPLES).map(|i| 0.5 * weight(i) * weight(i)).sum::<f64>().sqrt();
        let rays = std::array::from_fn(|i| {
            let a = i as f64 * 2.399963;
            let k = (1.0 + 0.25 * i as f64) * scale;
            let (kx, ky) = (k * a.cos(), k * a.sin());
            let phase = (kx * eye[0] + ky * eye[1] + t * (0.7 + 0.31 * i as f64) + 1.7 * i as f64) % std::f64::consts::TAU;
            let amp = norm * weight(i);
            [kx as f32, ky as f32, (amp * phase.sin()) as f32, (amp * phase.cos()) as f32]
        });
        Some(Shafts {
            strength,
            base: 1.0 - s.sun_shaft_haze.clamp(0.0, 1.0) as f32,
            to_sun: s.sun_shaft_to_sun.clamp(0.0, 64.0) as f32,
            sky: s.sun_shaft_sky.clamp(0.0, 1.0) as f32,
            rays,
            sun,
            depth: s.sun_shaft_depth.clamp(0.05, 50.0) as f32 * SHEET_HIGH,
            fall: s.sun_shaft_fall.clamp(0.0, 20.0) as f32 / SHEET_HIGH,
            lines: s.sun_shaft_detail.round().clamp(16.0, 2160.0) as u32,
            aspect: glint.aspect,
            clouds,
        })
    }

    /// The buffer's size: `lines` high, as wide as the frame is for that.
    pub fn size(&self) -> (u32, u32) {
        (((self.lines as f32 * self.aspect).round() as u32).clamp(1, 8192), self.lines)
    }

    /// The program's uniforms but the ripples', for either renderer.
    pub fn uniforms(&self) -> Vec<(&'static str, Vec<f32>)> {
        let [cloud, cloud_look] = self.clouds.uniforms();
        vec![
            ("uClip", vec![1.0 / TAN_HALF_FOV, EYE_Z, self.aspect.max(1e-3), 0.0]),
            ("uSun", self.sun.to_vec()),
            ("uShaft", vec![self.strength, self.base, self.to_sun, self.sky]),
            ("uShaftDepth", vec![1.0 / self.depth, self.fall, 0.5 * SHEET_HIGH, 0.0]),
            cloud,
            cloud_look,
        ]
    }

    /// The ripples, as `uRay` takes them: four numbers each, one after another.
    pub fn rays(&self) -> Vec<f32> {
        self.rays.iter().flatten().copied().collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn glint(s: &NativeSettings) -> SunGlint {
        SunGlint::new(s, [0.6, 0.8], 16.0 / 9.0, 1.0).expect("the sun is up")
    }

    /// Off at 0, and nothing of it asked for; on, a buffer of the lines asked for and the frame's shape.
    #[test]
    fn off_at_zero() {
        let mut s = NativeSettings::default();
        let g = glint(&s);
        s.sun_shafts = 0.0;
        assert!(Shafts::new(&s, &g, Clouds::default(), 1.0).is_none());
        s.sun_shafts = 0.5;
        s.sun_shaft_detail = 90.0;
        let on = Shafts::new(&s, &g, Clouds::default(), 1.0).expect("on");
        assert_eq!(on.size(), (160, 90));
        assert_eq!(on.rays().len(), 4 * RIPPLES);
    }

    /// The program has the clouds in it, the loops' counts are the constants', and every uniform it is handed is
    /// there.
    #[test]
    fn program_is_whole() {
        let fs = fs();
        assert!(!fs.contains("SUN_SHADE\n") && fs.contains("float sunShade("));
        assert!(fs.contains(&format!("uRay[{RIPPLES}]")) && fs.contains(&format!("i < {RIPPLES};")) && fs.contains(&format!("j < {CLOUD_TAPS};")));
        let s = NativeSettings::default();
        let on = Shafts::new(&s, &glint(&s), Clouds::default(), 1.0).expect("on by default");
        for (name, _) in on.uniforms() {
            assert!(fs.contains(name) && UNIFORMS.contains(&name), "{name}");
        }
    }

    /// The shafts' centre: the sun itself at no lift; at a full one, above the top of the picture for a sun anywhere
    /// on the screen, on a screen of any shape, and a sun higher than that left where it is; half a lift half the way.
    #[test]
    fn lift_takes_the_centre_above_the_picture() {
        let mut s = NativeSettings::default();
        s.sun_glint_horizon = -1.0;
        let tan_y = |sun: [f32; 3]| sun[1] / -sun[2];
        for aspect in [4.0 / 3.0, 16.0 / 9.0, 32.0 / 9.0, 8.0] {
            for (x, y) in [(0.0, 0.01), (0.5, 0.5), (1.0, 1.0), (0.2, 0.9)] {
                let g = SunGlint::new(&s, [x, y], aspect, 1.0).expect("up");
                assert_eq!(lifted(g.sun, 0.0, 0.1), g.sun);
                let sun = lifted(g.sun, 1.0, 0.1);
                assert!((tan_y(sun) - 1.2 * TAN_HALF_FOV).abs() < 1e-5, "{aspect} ({x}, {y}): {}", tan_y(sun));
                assert!((sun[0] / -sun[2] - g.sun[0] / -g.sun[2]).abs() < 1e-5, "it only rises");
                let half = tan_y(lifted(g.sun, 0.5, 0.1));
                assert!((half - 0.5 * (tan_y(g.sun) + tan_y(sun))).abs() < 1e-5, "half the way");
            }
        }
        // A sun above the picture is higher than the place it would rise to.
        let high = SunGlint::new(&s, [0.5, 1.3], 16.0 / 9.0, 1.0).expect("up");
        assert_eq!(lifted(high.sun, 1.0, 0.1), high.sun);
    }

    /// The closed form is the sum it stands for: a ripple's light along a line of sight against the water's loss,
    /// added up in small steps.
    #[test]
    fn closed_form_is_the_sum() {
        let (loss, b, phase) = (0.07_f64, 0.31_f64, 1.1_f64);
        let step = 1e-3;
        let sum: f64 = (0..400_000).map(|n| (n as f64 + 0.5) * step).map(|z| (-loss * z).exp() * (phase + b * z).sin() * step).sum();
        // Against the clear water's own sum, 1 / loss.
        let closed = (phase.sin() * loss + phase.cos() * b) * loss / (loss * loss + b * b);
        assert!((sum * loss - closed).abs() < 1e-4, "{} against {closed}", sum * loss);
    }
}
