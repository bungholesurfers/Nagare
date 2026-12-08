//! The boot logo's draw: what `raf::Player::frame` hands over, each actor's plane drawn as a quad through `sce01`,
//! re-authored, white blended over the frame by the alpha it works out (SRC_ALPHA, ONE_MINUS_SRC_ALPHA) - after the
//! particles, as raf.sprx draws over the XMB's frame, and before the app's own finishing passes, which take it as part
//! of the console's picture. OpenGL's here; Vulkan runs the same GLSL (`vk/`), the software renderer `raf::shade`
//! (`soft/logo.rs`).
//!
//! A plane's point at (a, b) is its corner plus a and b times its edges, in clip space, in the world and in its
//! texture: the GPU's perspective-correct interpolation gives each pixel its own. The texture is the one level of it
//! the console's sampler takes at this size (`raf::Draw::level`), filtered linearly, wrapping, as raf.sprx sets it.

use std::sync::Arc;

use glow::HasContext;

use crate::gl_util::{quad, Gl, Program};
use crate::raf::{Draw, Frame, Raf};

pub const VS: &str = "#version 330 core
in vec2 aPos;
// The plane's corner at (0, 0) and its edges along a and b: in clip space, in the world, in the texture.
uniform vec4 uClip0;
uniform vec4 uClipA;
uniform vec4 uClipB;
uniform vec4 uWorld0;
uniform vec4 uWorldA;
uniform vec4 uWorldB;
uniform vec4 uTex0;
uniform vec4 uTexA;
uniform vec4 uTexB;
out vec3 vWorld;
out vec2 vTex;
void main() {
  vec2 ab = aPos * 0.5 + 0.5;
  vWorld = uWorld0.xyz + ab.x * uWorldA.xyz + ab.y * uWorldB.xyz;
  vTex = uTex0.xy + ab.x * uTexA.xy + ab.y * uTexB.xy;
  gl_Position = uClip0 + ab.x * uClipA + ab.y * uClipB;
}";

// sce01.fpo, re-authored from its disassembly (tools/re/rsxfp.py) with raf.sprx's material as the captures hold it
// (raf.rs: TEX_WEIGHT, DIFFUSE, SPECULAR, POWER, SPEC_COLOUR). `_DiffuseWarp` is worked out rather than read: texel i
// of its 64 is i / 63 in 255ths, rounded down, filtered linearly and clamped. The colour map is a B8, its one channel
// standing in for all three - or, for an image of the user's own (raf::customised), RGBA: its alpha the texel lit and
// its colour drawn in place of the white (uRgba 1).
pub const FS: &str = "#version 330 core
in vec3 vWorld;
in vec2 vTex;
out vec4 oColor;
uniform sampler2D uColorMap;
uniform vec4 uEye;
uniform vec4 uNormal;
uniform vec4 uLight;
uniform vec4 uLightColour;
uniform vec4 uAtten;    // constant, linear, quadratic
uniform vec4 uAmbient;
uniform float uAlpha;   // _Material[3].x, the actor's colour's alpha
uniform float uRgba;    // 1 for an RGBA image of the user's own
const vec3 TEX_WEIGHT = vec3(1.0);
const float DIFFUSE = 1.0;
const float SPECULAR = 0.7;
const float POWER = 40.0;
const vec3 SPEC_COLOUR = vec3(1.0);
float rampTexel(float i) {
  return floor(clamp(i, 0.0, 63.0) * 255.0 / 63.0) / 255.0;
}
float warp(float x) {
  float p = clamp(x, 0.0, 1.0) * 64.0 - 0.5;
  float i = floor(p);
  return mix(rampTexel(i), rampTexel(i + 1.0), p - i);
}
void main() {
  vec3 lv = uLight.xyz - vWorld;
  float d2 = dot(lv, lv);
  float dist = sqrt(d2);
  vec3 v = normalize(uEye.xyz - vWorld);
  vec3 n = uNormal.xyz;
  float wrapped = dot(n, lv) / dist * 0.5 + 0.5;
  float w = warp(wrapped * wrapped);
  vec3 r = v - 2.0 * dot(v, n) * n;
  float facing = max(-dot(v, r), 0.0);
  float spec = facing > 0.0 ? exp2(log2(facing) * POWER) : 0.0;
  float atten = uAtten.x + uAtten.y * dist + uAtten.z * d2;
  vec4 tex = texture(uColorMap, vTex);
  float texel = mix(tex.r, tex.a, uRgba);
  vec3 lit = texel * TEX_WEIGHT * (uLightColour.rgb * w * DIFFUSE + uAmbient.rgb) + SPEC_COLOUR * spec * SPECULAR;
  lit /= atten;
  float a = clamp((lit.r + lit.g + lit.b) / 3.0, 0.0, 1.0) * texel * uAlpha;
  oColor = vec4(mix(vec3(1.0), tex.rgb, uRgba), a);
}";

pub const UNIFORMS: &[&str] = &[
    "uClip0", "uClipA", "uClipB", "uWorld0", "uWorldA", "uWorldB", "uTex0", "uTexA", "uTexB", "uColorMap", "uEye", "uNormal", "uLight", "uLightColour", "uAtten", "uAmbient", "uAlpha", "uRgba",
];

/// The uniforms of one actor's draw, by name, as four floats each (`uAlpha` and `uRgba` the first of their four).
pub fn uniforms(f: &Frame, d: &Draw) -> [(&'static str, [f32; 4]); 17] {
    let v3 = |v: [f32; 3]| [v[0], v[1], v[2], 0.0];
    let v2 = |v: [f32; 2]| [v[0], v[1], 0.0, 0.0];
    [
        ("uClip0", d.clip[0]),
        ("uClipA", d.clip[1]),
        ("uClipB", d.clip[2]),
        ("uWorld0", v3(d.world[0])),
        ("uWorldA", v3(d.world[1])),
        ("uWorldB", v3(d.world[2])),
        ("uTex0", v2(d.uv[0])),
        ("uTexA", v2(d.uv[1])),
        ("uTexB", v2(d.uv[2])),
        ("uEye", v3(f.eye)),
        ("uNormal", v3(d.normal)),
        ("uLight", v3(f.light)),
        ("uLightColour", v3(f.colour)),
        ("uAtten", v3(f.atten)),
        ("uAmbient", v3(f.ambient)),
        ("uAlpha", [d.alpha, 0.0, 0.0, 0.0]),
        ("uRgba", [if d.rgba { 1.0 } else { 0.0 }, 0.0, 0.0, 0.0]),
    ]
}

/// OpenGL's: the program, the quad, and each texture as the level last drawn of it.
pub struct BootLogo {
    program: Program,
    quad: glow::VertexArray,
    textures: Vec<Option<(glow::Texture, usize)>>,
    raf: Option<Arc<Raf>>,
}

impl BootLogo {
    pub fn new(gl: &Gl) -> Self {
        BootLogo { program: Program::new(gl, VS, FS, &["aPos"], UNIFORMS), quad: quad(gl), textures: Vec::new(), raf: None }
    }

    /// Draws `frame` of `raf` over the window's frame as drawn so far, `width` x `height`.
    pub fn draw(&mut self, gl: &Gl, raf: &Arc<Raf>, frame: &Frame, width: i32, height: i32) {
        if self.raf.as_ref().is_none_or(|r| !Arc::ptr_eq(r, raf)) {
            self.release(gl);
            self.textures = (0..raf.textures.len()).map(|_| None).collect();
            self.raf = Some(raf.clone());
        }
        let p = &self.program;
        unsafe {
            gl.bind_framebuffer(glow::FRAMEBUFFER, None);
            gl.viewport(0, 0, width, height);
            gl.disable(glow::SCISSOR_TEST);
            gl.disable(glow::DEPTH_TEST);
            gl.enable(glow::BLEND);
            gl.blend_equation(glow::FUNC_ADD);
            gl.blend_func(glow::SRC_ALPHA, glow::ONE_MINUS_SRC_ALPHA);
            gl.bind_vertex_array(Some(self.quad));
            gl.use_program(Some(p.prog));
            gl.active_texture(glow::TEXTURE0);
            gl.uniform_1_i32(p.u("uColorMap"), 0);
            for d in &frame.draws {
                let tex = Self::texture(gl, &mut self.textures[d.texture], raf, d);
                gl.bind_texture(glow::TEXTURE_2D, Some(tex));
                for (name, v) in uniforms(frame, d) {
                    if name == "uAlpha" || name == "uRgba" {
                        gl.uniform_1_f32(p.u(name), v[0]);
                    } else {
                        gl.uniform_4_f32(p.u(name), v[0], v[1], v[2], v[3]);
                    }
                }
                gl.draw_arrays(glow::TRIANGLE_STRIP, 0, 4);
            }
            gl.bind_vertex_array(None);
            gl.disable(glow::BLEND);
        }
    }

    /// The texture of `d` at its level, uploaded when the level differs from the one held.
    fn texture(gl: &Gl, held: &mut Option<(glow::Texture, usize)>, raf: &Raf, d: &Draw) -> glow::Texture {
        if let Some((t, level)) = *held {
            if level == d.level {
                return t;
            }
            unsafe { gl.delete_texture(t) };
        }
        let level = &raf.textures[d.texture].levels[d.level];
        unsafe {
            let t = gl.create_texture().unwrap();
            gl.bind_texture(glow::TEXTURE_2D, Some(t));
            gl.pixel_store_i32(glow::UNPACK_ALIGNMENT, 1);
            let (internal, format) = if level.channels == 4 { (glow::RGBA8, glow::RGBA) } else { (glow::R8, glow::RED) };
            gl.tex_image_2d(
                glow::TEXTURE_2D,
                0,
                internal as i32,
                level.width as i32,
                level.height as i32,
                0,
                format,
                glow::UNSIGNED_BYTE,
                glow::PixelUnpackData::Slice(Some(&level.texels)),
            );
            gl.pixel_store_i32(glow::UNPACK_ALIGNMENT, 4);
            gl.tex_parameter_i32(glow::TEXTURE_2D, glow::TEXTURE_MIN_FILTER, glow::LINEAR as i32);
            gl.tex_parameter_i32(glow::TEXTURE_2D, glow::TEXTURE_MAG_FILTER, glow::LINEAR as i32);
            gl.tex_parameter_i32(glow::TEXTURE_2D, glow::TEXTURE_WRAP_S, glow::REPEAT as i32);
            gl.tex_parameter_i32(glow::TEXTURE_2D, glow::TEXTURE_WRAP_T, glow::REPEAT as i32);
            *held = Some((t, d.level));
            t
        }
    }

    /// Frees the textures, while nothing plays.
    pub fn release(&mut self, gl: &Gl) {
        for (t, _) in self.textures.drain(..).flatten() {
            unsafe { gl.delete_texture(t) };
        }
        self.raf = None;
    }
}
