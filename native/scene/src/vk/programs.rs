//! Every program the Vulkan renderer runs, from the OpenGL renderers' own sources - the same text, put together as
//! each GL module puts it together - plus the one pass of Vulkan's own, which turns the finished frame over onto the
//! screen (`vk/glsl.rs` says why).

use crate::gl_util::FULLSCREEN_VS;
use crate::{auto_exposure, backdrop, blur, particles, postprocess, spline};

/// A program's two stages and its vertex inputs, in the order the GL module binds them.
pub struct Source {
    pub name: &'static str,
    pub vs: String,
    pub fs: String,
    pub attributes: &'static [&'static str],
}

const QUAD: &[&str] = &["aPos"];

fn fullscreen(name: &'static str, fs: &str) -> Source {
    Source { name, vs: FULLSCREEN_VS.to_string(), fs: fs.to_string(), attributes: QUAD }
}

/// A pass of `postprocess.rs`, which puts its shared parts in as it links them.
fn post(name: &'static str, fs: &str) -> Source {
    fullscreen(name, &fs.replace("DESATURATE", postprocess::DESATURATE).replace("TONEMAPPERS", postprocess::TONEMAPPERS))
}

// The finished frame, turned over onto the screen: the screen shows an image's first row at its top, where OpenGL's
// shows it at its bottom.
const PRESENT_FS: &str = "#version 330 core
uniform sampler2D uSrc;
// How the frame leaves for the screen (hdr.rs): as it is; in linear scRGB, the display's encoding undone and the
// paper white scaled to its nits over 80; or scaled in linear light and encoded again, a preview of an HDR display's
// picture on an SDR one.
uniform int uOutMode;
uniform float uOutScale;
// The heatmap of nits (hdr.rs, uOutMode 3; uOutScale is then the paper white over the peak): the luminance in grey
// up to the paper white, then blue, cyan, green, yellow and red, evenly by ratio, towards the peak, and magenta at it.
vec3 heat(vec3 l) {
  float y = dot(l, vec3(0.2126, 0.7152, 0.0722));
  float w = uOutScale;
  if (y <= w) return vec3(pow(y / w, 1.0 / 2.2) * 0.8);
  float t = clamp(log(y / w) / max(log(1.0 / w), 1e-4), 0.0, 1.0);
  if (t > 0.98) return vec3(1.0, 0.0, 1.0);
  return t < 0.25 ? mix(vec3(0.0, 0.3, 1.0), vec3(0.0, 1.0, 1.0), t * 4.0)
    : t < 0.5 ? mix(vec3(0.0, 1.0, 1.0), vec3(0.0, 1.0, 0.0), t * 4.0 - 1.0)
    : t < 0.75 ? mix(vec3(0.0, 1.0, 0.0), vec3(1.0, 1.0, 0.0), t * 4.0 - 2.0)
    : mix(vec3(1.0, 1.0, 0.0), vec3(1.0, 0.0, 0.0), t * 4.0 - 3.0);
}
// The highlights' lift (hdr.rs's `lift`, `highlights`): over uHiKnee, in paper whites, the brightest channel raised to
// the power 1 + uHiPow, eased in over the first stop above it, the others in step so the hue is kept; never past
// uHiTop. uHiPow 0 leaves the light as it is.
uniform float uHiKnee;
uniform float uHiPow;
uniform float uHiTop;
vec3 highlights(vec3 l) {
  float m = max(max(l.r, l.g), l.b);
  if (uHiPow <= 0.0 || m <= uHiKnee) return l;
  float u = log2(m / uHiKnee);
  return l * (min(m * exp2(uHiPow * smoothstep(0.0, 1.0, u) * u), uHiTop) / m);
}
vec4 toScreen(vec4 c) {
  if (uOutMode == 0 && uHiPow <= 0.0) return c;
  vec3 l = highlights(pow(max(c.rgb, 0.0), vec3(2.2)));
  if (uOutMode == 0) return vec4(pow(l, vec3(1.0 / 2.2)), c.a);
  l *= uOutScale;
  if (uOutMode == 1) return vec4(l, c.a);
  if (uOutMode == 3) return vec4(heat(l), c.a);
  return vec4(pow(clamp(l, 0.0, 1.0), vec3(1.0 / 2.2)), c.a);
}
in vec2 vUv;
out vec4 oColor;
void main() {
  oColor = toScreen(texture(uSrc, vec2(vUv.x, 1.0 - vUv.y)));
}";

pub fn wave() -> Source {
    Source { name: "wave", vs: spline::WAVE_VS.into(), fs: spline::WAVE_FS.into(), attributes: &["aPos", "aNormal", "aUv"] }
}
pub fn wave_lit() -> Source {
    Source { name: "wave lit", vs: crate::wavelight::vs(), fs: crate::wavelight::fs(), attributes: &["aPos", "aNormal", "aUv"] }
}
pub fn wireframe() -> Source {
    Source { name: "wireframe", vs: spline::WIRE_VS.into(), fs: spline::WIRE_FS.into(), attributes: &["aPos"] }
}
pub fn backdrop_console() -> Source {
    fullscreen("backdrop console", backdrop::CONSOLE_FS)
}
pub fn backdrop_console_tex() -> Source {
    fullscreen("backdrop console, firmware", &backdrop::console_tex_fs())
}
pub fn backdrop_music() -> Source {
    fullscreen("backdrop music", backdrop::MUSIC_FS)
}
pub fn backdrop_copy() -> Source {
    fullscreen("backdrop copy", backdrop::COPY_FS)
}
pub fn composite() -> Source {
    post("composite", postprocess::COMPOSITE_FS)
}
/// The composite with the wave as tinted glass, the light in the water, or both (postprocess.rs).
pub fn composite_more(glass: bool, volume: bool) -> Source {
    post("composite and more", &postprocess::composite_fs(glass, volume))
}
/// The sun's light in the water behind the wave (shafts.rs).
pub fn shafts() -> Source {
    fullscreen("shafts", &crate::shafts::fs())
}
pub fn grain_bake() -> Source {
    fullscreen("grain bake", postprocess::GRAIN_BAKE_FS)
}
pub fn glare_source() -> Source {
    post("glare source", postprocess::SOURCE_FS)
}
pub fn glare_copy() -> Source {
    post("glare copy", postprocess::COPY_FS)
}
pub fn gaussian() -> Source {
    post("gaussian", postprocess::GAUSSIAN_FS)
}
pub fn accumulate() -> Source {
    post("accumulate", postprocess::ACCUMULATE_FS)
}
pub fn display() -> Source {
    post("display", postprocess::DISPLAY_FS)
}
pub fn bloom_down() -> Source {
    post("bloom down", postprocess::BLOOM_DOWN_FS)
}
pub fn bloom_up() -> Source {
    post("bloom up", postprocess::BLOOM_UP_FS)
}
pub fn ae_reduce() -> Source {
    fullscreen("ae reduce", &auto_exposure::reduce_fs())
}
pub fn ae_control() -> Source {
    fullscreen("ae control", auto_exposure::CONTROL_FS)
}
pub fn ae_hist() -> Source {
    Source { name: "ae histogram", vs: auto_exposure::HIST_VS.into(), fs: auto_exposure::HIST_FS.into(), attributes: &[] }
}
pub fn blur_down() -> Source {
    fullscreen("blur down", blur::DOWN_FS)
}
pub fn blur_up() -> Source {
    fullscreen("blur up", blur::UP_FS)
}
pub fn blur_draw() -> Source {
    fullscreen("blur draw", blur::DRAW_FS)
}
pub fn particles_quads() -> Source {
    Source {
        name: "particles quads",
        vs: format!("{}{}", particles::VS_COMMON, particles::VS_QUADS),
        fs: format!("{}{}", particles::FS_COMMON, particles::FS_QUADS),
        attributes: &[],
    }
}
pub fn particles_glare() -> Source {
    Source {
        name: "particles glare",
        vs: format!("{}{}", particles::VS_COMMON, particles::VS_GLARE),
        fs: format!("{}{}", particles::FS_COMMON, particles::FS_GLARE),
        attributes: &[],
    }
}
pub fn present() -> Source {
    fullscreen("present", PRESENT_FS)
}
// The UI's layer - the panel, the overlays, the settings window - onto an scRGB frame (hdr.rs): egui drew it in the
// display's encoding over nothing, so each texel is its colour times its alpha; it is unpremultiplied, decoded, scaled
// to the paper white over 80 nits, and premultiplied again for the blend. It lies the screen's way up already.
const UI_FS: &str = "#version 330 core
in vec2 vUv;
uniform sampler2D uSrc;
uniform float uScale;
out vec4 oColor;
void main() {
  vec4 c = texture(uSrc, vUv);
  float a = max(c.a, 1e-5);
  oColor = vec4(pow(max(c.rgb / a, 0.0), vec3(2.2)) * uScale * c.a, c.a);
}";
pub fn ui_composite() -> Source {
    fullscreen("ui composite", UI_FS)
}
pub fn boot_logo() -> Source {
    Source { name: "boot logo", vs: crate::bootlogo::VS.into(), fs: crate::bootlogo::FS.into(), attributes: QUAD }
}
pub fn maru() -> Source {
    Source { name: "maru", vs: crate::maru::MARU_VS.into(), fs: crate::maru::MARU_FS.into(), attributes: &["aPos", "aNormal", "aView", "aColor"] }
}
pub fn maru_probe() -> Source {
    fullscreen("maru probe", crate::maru::PROBE_FS)
}
pub fn disco_ball() -> Source {
    fullscreen("disco ball", crate::disco::BALL_FS)
}
pub fn disco_sprites() -> Source {
    Source { name: "disco sprites", vs: crate::disco::SPRITE_VS.into(), fs: crate::disco::SPRITE_FS.into(), attributes: &["aPos", "aCorner", "aScreen", "aColor"] }
}
pub fn disco_gobo() -> Source {
    Source { name: "disco gobo", vs: crate::disco::GOBO_VS.into(), fs: crate::disco::GOBO_FS.into(), attributes: &["aCorner", "aTile", "aMore"] }
}
pub fn disco_lit() -> Source {
    Source { name: "disco lit", vs: crate::disco::LIT_VS.into(), fs: crate::disco::LIT_FS.into(), attributes: &["aPos", "aNormal", "aUv"] }
}
pub fn sun_glint() -> Source {
    Source { name: "sun glint", vs: crate::sunglint::full(crate::sunglint::GLINT_VS), fs: crate::sunglint::full(crate::sunglint::GLINT_FS), attributes: &["aPos", "aNormal", "aUv"] }
}
pub fn sun_stars() -> Source {
    Source { name: "sun stars", vs: crate::sunglint::full(crate::sunglint::STAR_VS), fs: crate::sunglint::full(crate::sunglint::STAR_FS), attributes: &["aPos", "aNormal", "aView", "aColor"] }
}
pub fn sun_flakes() -> Source {
    Source { name: "sun flakes", vs: crate::sunglint::full(crate::sunglint::FLAKE_VS), fs: crate::sunglint::full(crate::sunglint::FLAKE_FS), attributes: &["aPos", "aNormal", "aUv"] }
}
pub fn sun_glare_source() -> Source {
    Source { name: "glare source", vs: crate::sunglint::full(crate::sunglint::GLINT_VS), fs: crate::sunglint::full(crate::sunglint::GLARE_SOURCE_FS), attributes: &["aPos", "aNormal", "aUv"] }
}
pub fn sun_glare_cut() -> Source {
    fullscreen("glare cut", crate::sunglint::GLARE_CUT_FS)
}
pub fn sun_glare_rows() -> Source {
    fullscreen("glare rows", crate::sunglint::GLARE_ROWS_FS)
}
pub fn sun_glare_cells() -> Source {
    fullscreen("glare cells", crate::sunglint::GLARE_CELLS_FS)
}
pub fn sun_glare_coarse() -> Source {
    fullscreen("glare coarse", crate::sunglint::GLARE_COARSE_FS)
}
pub fn sun_glare_streak() -> Source {
    fullscreen("glare streak", crate::sunglint::GLARE_STREAK_FS)
}
pub fn sun_glare_add() -> Source {
    fullscreen("glare add", &crate::sunglint::full(crate::sunglint::GLARE_ADD_FS))
}
pub fn maru_reflect() -> Source {
    Source { name: "maru reflect", vs: crate::maru::REFLECT_VS.into(), fs: crate::maru::REFLECT_FS.into(), attributes: &["aPos", "aNormal", "aUv"] }
}
pub fn maru_down() -> Source {
    fullscreen("maru down", crate::maru::DOWN_FS)
}
pub fn fxaa() -> Source {
    fullscreen("fxaa", crate::antialias::FXAA_FS)
}
pub fn sharpen() -> Source {
    fullscreen("sharpen", crate::sharpen::SHARPEN_FS)
}

#[cfg(test)]
pub fn all() -> Vec<(&'static str, String, String, &'static [&'static str])> {
    [
        wave(),
        backdrop_console(),
        backdrop_music(),
        backdrop_copy(),
        composite(),
        composite_more(true, false),
        composite_more(false, true),
        composite_more(true, true),
        shafts(),
        grain_bake(),
        glare_source(),
        glare_copy(),
        gaussian(),
        accumulate(),
        display(),
        bloom_down(),
        bloom_up(),
        ae_reduce(),
        ae_control(),
        blur_down(),
        blur_up(),
        blur_draw(),
        sharpen(),
        maru(),
        boot_logo(),
        maru_down(),
        maru_probe(),
        disco_ball(),
        disco_sprites(),
        wave_lit(),
        sun_glint(),
        sun_stars(),
        sun_flakes(),
        sun_glare_source(),
        sun_glare_cut(),
        sun_glare_rows(),
        sun_glare_cells(),
        sun_glare_coarse(),
        sun_glare_streak(),
        sun_glare_add(),
        fxaa(),
        particles_quads(),
        particles_glare(),
        present(),
    ]
    .into_iter()
    .map(|s| (s.name, s.vs, s.fs, s.attributes))
    .collect()
}
