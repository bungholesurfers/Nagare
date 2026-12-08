//! Sharpening - the native app's own: Contrast Adaptive Sharpening, AMD FidelityFX's CAS (published under the MIT
//! licence), re-authored here from its algorithm. One pass over the finished frame - the scene and the particles,
//! before the panel and the overlay - reading each pixel and its eight neighbours: it sharpens by a weight that falls
//! where the neighbourhood's contrast is already high, so soft detail is lifted while edges near black or white are
//! left alone, without the halos an unsharp mask rings around them.
//!
//! Under OpenGL the frame, drawn straight into the window, is copied into a texture and drawn back sharpened; under
//! Vulkan (`vk/`) the canvas, which the frame is drawn into anyway, is drawn onto the screen through this pass in
//! place of the plain copy. Both run the same GLSL.

use glow::HasContext;

use crate::gl_util::{quad, Gl, Program, Target, FULLSCREEN_VS};
use crate::settings::NativeSettings;

// `uPeak` is CAS's negative peak weight, from the sharpness; `uStrength` scales what the pass adds, past 1 further than
// CAS goes. `uFlip` reads the source upside down: Vulkan's canvas lies in memory as GL's, turned over on the screen.
// The neighbours are read in `main`, as the Vulkan translation of the GLSL takes them.
pub const SHARPEN_FS: &str = "#version 330 core
in vec2 vUv;
out vec4 oColor;
uniform sampler2D uSrc;
uniform vec2 uTexel;
uniform float uFlip;
uniform float uOutRange;  // how far over 1 the frame may reach (hdr.rs); 0 for 1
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
uniform float uPeak;
uniform float uStrength;
void main() {
  vec2 uv = vec2(vUv.x, uFlip > 0.5 ? 1.0 - vUv.y : vUv.y);
  vec2 t = uTexel;
  vec3 a = texture(uSrc, uv + vec2(-t.x, -t.y)).rgb;
  vec3 b = texture(uSrc, uv + vec2(0.0, -t.y)).rgb;
  vec3 c = texture(uSrc, uv + vec2(t.x, -t.y)).rgb;
  vec3 d = texture(uSrc, uv + vec2(-t.x, 0.0)).rgb;
  vec4 centre = texture(uSrc, uv);
  vec3 e = centre.rgb;
  vec3 f = texture(uSrc, uv + vec2(t.x, 0.0)).rgb;
  vec3 g = texture(uSrc, uv + vec2(-t.x, t.y)).rgb;
  vec3 h = texture(uSrc, uv + vec2(0.0, t.y)).rgb;
  vec3 i = texture(uSrc, uv + vec2(t.x, t.y)).rgb;
  // The cross's and the whole neighbourhood's extremes, summed, as CAS softens them.
  vec3 lo = min(min(min(d, e), min(f, b)), h);
  lo += min(lo, min(min(a, c), min(g, i)));
  vec3 hi = max(max(max(d, e), max(f, b)), h);
  hi += max(hi, max(max(a, c), max(g, i)));
  // How far the neighbourhood is from black and from white: the room to sharpen in.
  vec3 amp = sqrt(clamp(min(lo, 2.0 - hi) / max(hi, vec3(1e-5)), 0.0, 1.0));
  vec3 w = amp * uPeak;
  vec3 sharp = clamp((b * w + d * w + f * w + h * w + e) / (1.0 + 4.0 * w), 0.0, 1.0);
  oColor = toScreen(vec4(clamp(e + (sharp - e) * uStrength, 0.0, max(1.0, uOutRange)), centre.a));
}";

/// Whether it runs, and what the pass gets: CAS's peak weight, from `sharpenAmount` (0 the softest, 1 the most), and
/// `sharpenStrength`.
pub fn uniforms(settings: &NativeSettings) -> Option<(f32, f32)> {
    (settings.sharpen != 0.0).then(|| {
        let amount = settings.sharpen_amount.clamp(0.0, 1.0) as f32;
        (-1.0 / (8.0 + (5.0 - 8.0) * amount), settings.sharpen_strength.max(0.0) as f32)
    })
}

/// OpenGL's: the copy of the window's frame, and the pass that draws it back.
pub struct Sharpen {
    program: Program,
    quad: glow::VertexArray,
    copy: Option<Target>,
}

impl Sharpen {
    pub fn new(gl: &Gl) -> Self {
        let uniforms = &["uSrc", "uTexel", "uFlip", "uPeak", "uStrength"];
        Sharpen { program: Program::new(gl, FULLSCREEN_VS, SHARPEN_FS, &["aPos"], uniforms), quad: quad(gl), copy: None }
    }

    /// Sharpens the window's frame as drawn so far, `width` x `height`, in place.
    pub fn draw(&mut self, gl: &Gl, width: i32, height: i32, (peak, strength): (f32, f32)) {
        if width <= 0 || height <= 0 {
            return;
        }
        if self.copy.as_ref().is_none_or(|c| (c.width, c.height) != (width, height)) {
            if let Some(c) = self.copy.take() {
                c.release(gl);
            }
            self.copy = Some(Target::new(gl, width, height, false, glow::NEAREST));
        }
        let copy = self.copy.as_ref().unwrap();
        let p = &self.program;
        unsafe {
            gl.bind_framebuffer(glow::READ_FRAMEBUFFER, None);
            gl.read_buffer(glow::BACK);
            gl.bind_framebuffer(glow::DRAW_FRAMEBUFFER, Some(copy.fbo));
            gl.blit_framebuffer(0, 0, width, height, 0, 0, width, height, glow::COLOR_BUFFER_BIT, glow::NEAREST);
            gl.bind_framebuffer(glow::FRAMEBUFFER, None);
            gl.viewport(0, 0, width, height);
            gl.disable(glow::BLEND);
            gl.disable(glow::SCISSOR_TEST);
            gl.bind_vertex_array(Some(self.quad));
            gl.use_program(Some(p.prog));
            gl.active_texture(glow::TEXTURE0);
            gl.bind_texture(glow::TEXTURE_2D, Some(copy.tex));
            gl.uniform_1_i32(p.u("uSrc"), 0);
            gl.uniform_2_f32(p.u("uTexel"), 1.0 / width as f32, 1.0 / height as f32);
            gl.uniform_1_f32(p.u("uFlip"), 0.0);
            gl.uniform_1_f32(p.u("uPeak"), peak);
            gl.uniform_1_f32(p.u("uStrength"), strength);
            gl.draw_arrays(glow::TRIANGLE_STRIP, 0, 4);
            gl.bind_vertex_array(None);
        }
    }
}
