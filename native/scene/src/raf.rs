//! RAF, the console's own scene format, and `raf.sprx`, the player that plays it: the boot logo, `coldboot.raf`,
//! read from the user's own firmware and played by its own script, as the console plays it before the XMB.
//!
//! `coldboot.raf` is `_RAF`, the inflated size and a zlib stream of a CXML document (`RAFO`): a scene (six actors,
//! a camera, a point light and an ambient one, a script), its model, materials, textures and files. Each actor is the
//! `plane` model under a texture of the logo, its glow or its footer, in an HD and an SD size; the script, VSMX
//! bytecode (`coldboot.jsx`), times what the player does: four one-shot timers move the actors' colours and the
//! light's place, colour and attenuation, linearly or along a bezier. This module reads all of it and runs the script
//! in an interpreter of the VSMX the script uses; a script that asks for anything else is refused whole, and nothing
//! is drawn, rather than guessed at.
//!
//! What raf.sprx adds of its own is here as the captures hold it: the `sce01` effect's material (`Material`, the
//! specular colour), and its two textures, the diffuse ramp and the specular map. Its bezier is its own, with its
//! fault: the routine at 0x14228 reads the second control point's x where its y belongs, so every bezier ends at the
//! slope of a line, and the logo's glow and fade follow that curve on the console - in 2.70, where raf.sprx first
//! appears, and in 4.93, the two versions read (`bezier`).
//!
//! The renderers draw what `Player::frame` hands them (`bootlogo.rs`); `shade` is `sce01`'s arithmetic on the CPU,
//! for the software renderer and the tests.

use std::sync::Arc;

/// A scene read out of a `.raf`.
#[derive(Clone)]
pub struct Raf {
    pub actors: Vec<Actor>,
    pub camera: Camera,
    pub lights: Vec<Light>,
    pub textures: Vec<Texture>,
    pub script: Vsmx,
}

/// An actor: the `plane` model, placed, under one of the textures.
#[derive(Clone)]
pub struct Actor {
    pub id: String,
    pub position: [f32; 3],
    pub scale: [f32; 3],
    pub rotation: [f32; 3],
    pub color: [f32; 4],
    pub uv_scale: [f32; 2],
    pub uv_offset: [f32; 2],
    pub texture: usize,
}

#[derive(Clone)]
pub struct Camera {
    pub id: String,
    pub position: [f32; 3],
    pub direction: [f32; 3],
    pub up: [f32; 3],
    pub yfov: f32,
    pub znear: f32,
    pub zfar: f32,
}

/// A light: type 0 a point light, type 2 the ambient light, whose colour alone counts.
#[derive(Clone)]
pub struct Light {
    pub id: String,
    pub kind: i32,
    pub color: [f32; 3],
    pub position: [f32; 3],
    pub attenuation: [f32; 3],
}

/// A texture with its mip levels, each packed tight, first row first: of one channel, the GTF's B8, as every texture
/// of the console's is - or of four, RGBA with its alpha straight, for an image of the user's own (`customised`).
#[derive(Clone)]
pub struct Texture {
    pub levels: Vec<Level>,
}

#[derive(Clone)]
pub struct Level {
    pub width: usize,
    pub height: usize,
    /// 1, or 4 (RGBA).
    pub channels: usize,
    pub texels: Vec<u8>,
}

/// The `plane` model, `plane.edge`: a 4 x 4 grid over -1..1 in x and z, its normal +y, u = (x + 1) / 2 and
/// v = (1 - z) / 2. The players draws it as the quad it is: a point of it is (2a - 1, 0, 1 - 2b) at (u, v) = (a, b).
const PLANE_EDGE_SIZE: usize = 708;

/// `sce01`'s material, as raf.sprx binds it (the captures' live uniforms): each colour channel's weight on the colour
/// map (`_Material[0..2].x`), the diffuse light's strength (`[0].y`), the specular's (`[1].y`) and its power (`[2].y`).
pub const TEX_WEIGHT: [f32; 3] = [1.0, 1.0, 1.0];
pub const DIFFUSE: f32 = 1.0;
pub const SPECULAR: f32 = 0.7;
pub const POWER: f32 = 40.0;
/// The specular colour (`_SpotLight[0..2].w`), which stays 1 while the light's own colour moves.
pub const SPEC_COLOUR: [f32; 3] = [1.0, 1.0, 1.0];

/// `_DiffuseWarp`, raf.sprx's 64 x 16 ramp, read at (N.L / 2 + 1/2) squared: texel i is i / 63 in 255ths, rounded
/// down, every row alike; filtered linearly, clamped to its edge. `_SpecularMap` is white.
pub fn warp(x: f32) -> f32 {
    let texel = |i: i32| ((i.clamp(0, 63) * 255) / 63) as f32 / 255.0;
    let p = x.clamp(0.0, 1.0) * 64.0 - 0.5;
    let i = p.floor();
    let f = p - i;
    texel(i as i32) * (1.0 - f) + texel(i as i32 + 1) * f
}

// ---------------------------------------------------------------------------------------------------------------------
// The containers

fn be32(b: &[u8], at: usize) -> Result<u32, String> {
    b.get(at..at + 4).map(|s| u32::from_be_bytes(s.try_into().unwrap())).ok_or_else(|| "cut short".to_string())
}

fn le32(b: &[u8], at: usize) -> Result<u32, String> {
    b.get(at..at + 4).map(|s| u32::from_le_bytes(s.try_into().unwrap())).ok_or_else(|| "cut short".to_string())
}

fn section(d: &[u8], at: usize, len: usize) -> Result<&[u8], String> {
    d.get(at..at + len).ok_or_else(|| "a section past the end".to_string())
}

fn cstr(b: &[u8], at: usize) -> Result<&str, String> {
    let s = b.get(at..).ok_or("a string past the end")?;
    let end = s.iter().position(|&c| c == 0).unwrap_or(s.len());
    std::str::from_utf8(&s[..end]).map_err(|_| "a string that is not UTF-8".to_string())
}

/// An attribute's value, CXML's types: 1 an int, 2 a float, 3 a string, 4 ints, 5 floats, 6 a file, 7 an id, 8 an id
/// referred to.
enum Value<'a> {
    Int(i32),
    Float(f32),
    Str(&'a str),
    Floats(Vec<f32>),
    File(&'a [u8]),
    Id(&'a str),
    Ref(&'a str),
    Other,
}

/// A CXML document: a header of section places (the tree, the ids, the strings, the int and float arrays, the files),
/// elements of seven words (name, attribute count, parent, previous, next, first child, last child) followed by their
/// 16-byte attributes (name, type, two words).
struct Cxml<'a> {
    tree: &'a [u8],
    ids: &'a [u8],
    strings: &'a [u8],
    floats: &'a [u8],
    files: &'a [u8],
}

struct Element<'a> {
    name: &'a str,
    attrs: Vec<(&'a str, Value<'a>)>,
    next: i32,
    first: i32,
}

impl<'a> Cxml<'a> {
    fn new(d: &'a [u8], magic: &[u8]) -> Result<Self, String> {
        if d.get(..4) != Some(magic) {
            return Err(format!("no {} in it", String::from_utf8_lossy(magic)));
        }
        let w = |i: usize| be32(d, 8 + 4 * i).map(|v| v as usize);
        Ok(Cxml {
            tree: section(d, w(0)?, w(1)?)?,
            ids: section(d, w(2)?, w(3)?)?,
            strings: section(d, w(4)?, w(5)?)?,
            floats: section(d, w(8)?, w(9)?)?,
            files: section(d, w(10)?, w(11)?)?,
        })
    }

    fn element(&self, at: i32) -> Result<Element<'a>, String> {
        let at = usize::try_from(at).map_err(|_| "an element before the tree")?;
        let word = |i: usize| be32(self.tree, at + 4 * i);
        let name = cstr(self.strings, word(0)? as usize)?;
        let count = word(1)? as usize;
        // Room for as many attributes as the tree holds after the element, whatever the count claims.
        let mut attrs = Vec::with_capacity(count.min(self.tree.len().saturating_sub(at + 28) / 16));
        for i in 0..count {
            let a = at + 28 + 16 * i;
            let (key, kind, v1, v2) = (be32(self.tree, a)?, be32(self.tree, a + 4)?, be32(self.tree, a + 8)?, be32(self.tree, a + 12)?);
            let value = match kind {
                1 => Value::Int(v1 as i32),
                2 => Value::Float(f32::from_bits(v1)),
                3 => Value::Str(cstr(self.strings, v1 as usize)?),
                5 => Value::Floats((0..v2 as usize).map(|k| be32(self.floats, 4 * (v1 as usize + k)).map(f32::from_bits)).collect::<Result<_, _>>()?),
                6 => Value::File(section(self.files, v1 as usize, v2 as usize)?),
                7 => Value::Id(cstr(self.ids, v1 as usize + 4)?),
                8 => Value::Ref(cstr(self.ids, v1 as usize + 4)?),
                _ => Value::Other,
            };
            attrs.push((cstr(self.strings, key as usize)?, value));
        }
        Ok(Element { name, attrs, next: be32(self.tree, at + 16)? as i32, first: be32(self.tree, at + 20)? as i32 })
    }

    fn children(&self, of: &Element<'a>) -> Result<Vec<Element<'a>>, String> {
        let mut out = Vec::new();
        let mut at = of.first;
        while at >= 0 && (at as usize) < self.tree.len() {
            let e = self.element(at)?;
            at = e.next;
            out.push(e);
            if out.len() > 4096 {
                return Err("a tree that loops".into());
            }
        }
        Ok(out)
    }
}

impl<'a> Element<'a> {
    fn get(&self, key: &str) -> Option<&Value<'a>> {
        self.attrs.iter().find(|(k, _)| *k == key).map(|(_, v)| v)
    }
    fn id(&self) -> Option<&'a str> {
        match self.get("id") {
            Some(Value::Id(s)) => Some(s),
            _ => None,
        }
    }
    fn refers(&self, key: &str) -> Result<&'a str, String> {
        match self.get(key) {
            Some(Value::Ref(s)) => Ok(s),
            _ => Err(format!("a {} with no {key}", self.name)),
        }
    }
    fn floats<const N: usize>(&self, key: &str, default: [f32; N]) -> Result<[f32; N], String> {
        match self.get(key) {
            Some(Value::Floats(v)) if v.len() == N => Ok(v.as_slice().try_into().unwrap()),
            Some(Value::Floats(_)) => Err(format!("a {} whose {key} is not {N} long", self.name)),
            _ => Ok(default),
        }
    }
    fn float(&self, key: &str, default: f32) -> f32 {
        match self.get(key) {
            Some(Value::Float(f)) => *f,
            _ => default,
        }
    }
    fn int(&self, key: &str, default: i32) -> i32 {
        match self.get(key) {
            Some(Value::Int(i)) => *i,
            _ => default,
        }
    }
}

/// A GTF holding one texture, as raf.sprx reads them: a header of three words, the texture's id, offset and size, and
/// its CellGcmTexture (format, mip levels, ..., width, height, ..., pitch). Only a linear B8 (format 0xa1) is read,
/// each level after the one before at the same pitch.
fn gtf(b: &[u8]) -> Result<Texture, String> {
    if be32(b, 8)? != 1 {
        return Err("not one texture".into());
    }
    let (offset, size) = (be32(b, 16)? as usize, be32(b, 20)? as usize);
    let t = b.get(24..48).ok_or("cut short")?;
    let (format, mips) = (t[0], t[1].max(1) as usize);
    if format != 0xa1 {
        return Err(format!("format {format:#x}, not a linear B8"));
    }
    let (width, height) = (u16::from_be_bytes([t[8], t[9]]) as usize, u16::from_be_bytes([t[10], t[11]]) as usize);
    let pitch = be32(t, 16)? as usize;
    let data = section(b, offset, size)?;
    if width == 0 || height == 0 || pitch < width {
        return Err("no texels".into());
    }
    let (mut at, mut levels) = (0, Vec::with_capacity(mips));
    let (mut w, mut h) = (width, height);
    for _ in 0..mips {
        let rows = section(data, at, pitch * h)?;
        let texels = rows.chunks(pitch).flat_map(|r| &r[..w]).copied().collect();
        levels.push(Level { width: w, height: h, channels: 1, texels });
        at += pitch * h;
        (w, h) = ((w / 2).max(1), (h / 2).max(1));
    }
    Ok(Texture { levels })
}

/// Reads a `.raf`: its scene, the textures its actors wear and its script. A scene of anything but the plane under
/// `sce01` is refused.
pub fn read(raw: &[u8]) -> Result<Raf, String> {
    if raw.get(..4) != Some(b"_RAF") {
        return Err("not a RAF".into());
    }
    let size = be32(raw, 4)? as usize;
    let d = miniz_oxide::inflate::decompress_to_vec_zlib_with_limit(&raw[8..], size.min(crate::firmware::INFLATED_MAX)).map_err(|e| format!("its stream does not inflate: {e:?}"))?;
    let x = Cxml::new(&d, b"RAFO")?;
    let root = x.element(0)?;
    let tables = x.children(&root)?;
    let table = |name: &str| -> Result<Vec<Element>, String> {
        let t = tables.iter().find(|e| e.name == name).ok_or_else(|| format!("no {name}"))?;
        x.children(t)
    };
    let by_id = |list: &[Element<'_>], id: &str| list.iter().position(|e| e.id() == Some(id)).ok_or_else(|| format!("no {id}"));
    let files = table("file-table")?;
    let file = |id: &str| -> Result<&[u8], String> {
        match files[by_id(&files, id)?].get("src") {
            Some(Value::File(f)) => Ok(*f),
            _ => Err(format!("{id} holds no file")),
        }
    };
    let models = table("model-table")?;
    let materials = table("material-table")?;
    let texture_table = table("texture-table")?;
    let mut textures = Vec::new();
    let mut texture_ids: Vec<&str> = Vec::new();
    let scene = table("scene")?;
    let (mut actors, mut lights, mut camera, mut script) = (Vec::new(), Vec::new(), None, None);
    for e in &scene {
        match e.name {
            "actor" => {
                let id = e.id().ok_or("an actor with no id")?;
                let model = &models[by_id(&models, e.refers("model")?)?];
                let geometry = x.children(model)?.into_iter().find(|g| g.name == "geometry").ok_or("a model with no geometry")?;
                if model.id() != Some("plane") || file(geometry.refers("fileref")?)?.len() != PLANE_EDGE_SIZE {
                    return Err(format!("{id}: a model other than the plane"));
                }
                let material = &materials[by_id(&materials, e.refers("material")?)?];
                if !matches!(material.get("effect"), Some(Value::Str("sce01"))) {
                    return Err(format!("{id}: an effect other than sce01"));
                }
                let texref = x.children(material)?.into_iter().find(|c| c.name == "_texture").ok_or("a material with no texture")?.refers("texref")?;
                let texture = match texture_ids.iter().position(|t| *t == texref) {
                    Some(i) => i,
                    None => {
                        let t = &texture_table[by_id(&texture_table, texref)?];
                        let name = t.refers("fileref")?;
                        textures.push(gtf(file(name)?).map_err(|e| format!("{name}: {e}"))?);
                        texture_ids.push(texref);
                        textures.len() - 1
                    }
                };
                actors.push(Actor {
                    id: id.to_string(),
                    position: e.floats("position", [0.0; 3])?,
                    scale: e.floats("scale", [1.0; 3])?,
                    rotation: e.floats("rotation", [0.0; 3])?,
                    color: e.floats("color", [1.0; 4])?,
                    uv_scale: e.floats("uv_scale", [1.0; 2])?,
                    uv_offset: e.floats("uv_offset", [0.0; 2])?,
                    texture,
                });
            }
            "camera" => {
                camera = Some(Camera {
                    id: e.id().unwrap_or("").to_string(),
                    position: e.floats("position", [0.0, 0.0, 4.0])?,
                    direction: e.floats("direction", [0.0, 0.0, -1.0])?,
                    up: e.floats("up", [0.0, 1.0, 0.0])?,
                    yfov: e.float("yfov", 0.92729),
                    znear: e.float("znear", 0.01),
                    zfar: e.float("zfar", 1000.0),
                })
            }
            "light" => lights.push(Light {
                id: e.id().unwrap_or("").to_string(),
                kind: e.int("type", 0),
                color: e.floats("color", [1.0; 3])?,
                position: e.floats("position", [0.0; 3])?,
                attenuation: e.floats("attenuation", [1.0, 0.0, 0.0])?,
            }),
            "script" => script = Some(file(e.refers("fileref")?)?),
            _ => {}
        }
    }
    let script = Vsmx::read(script.ok_or("no script")?)?;
    Ok(Raf { actors, camera: camera.ok_or("no camera")?, lights, textures, script })
}

// ---------------------------------------------------------------------------------------------------------------------
// The script

/// VSMX, compiled script: little-endian, a header of the code's and three tables' places (its strings, its attribute
/// names, its globals' names, each UTF-16 and ended by a zero), code of eight-byte instructions: an opcode byte, the
/// arguments' count, a byte unknown, the variables' count (or a vector's element), and a word.
#[derive(Clone)]
pub struct Vsmx {
    code: Vec<(u32, u32)>,
    text: Vec<String>,
    attrs: Vec<String>,
    globals: Vec<String>,
}

impl Vsmx {
    pub fn read(j: &[u8]) -> Result<Vsmx, String> {
        if j.get(..4) != Some(b"VSMX") {
            return Err("a script that is not VSMX".into());
        }
        let w = |i: usize| le32(j, 8 + 4 * i).map(|v| v as usize);
        let code = section(j, w(0)?, w(1)?)?.as_chunks::<8>().0.iter().map(|c| (le32(c, 0).unwrap(), le32(c, 4).unwrap())).collect();
        // Each table's offset, length and count of entries. coldboot.jsx's strings and attribute names are UTF-16, its
        // globals' names single bytes: the reading whose count agrees with the header's is the table's.
        let table = |at: usize, len: usize, count: usize| -> Result<Vec<String>, String> {
            let raw = section(j, at, len)?;
            let units: Vec<u16> = raw.as_chunks::<2>().0.iter().map(|c| u16::from_le_bytes(*c)).collect();
            let wide: Vec<String> = units.split(|&u| u == 0).map(String::from_utf16_lossy).collect();
            let narrow: Vec<String> = raw.split(|&b| b == 0).map(|s| String::from_utf8_lossy(s).into_owned()).collect();
            [wide, narrow].into_iter().map(|mut v| v.drain(..count.min(v.len())).collect::<Vec<_>>()).find(|v: &Vec<String>| v.len() == count && v.iter().all(|s| !s.is_empty())).ok_or_else(|| "a table of names that does not read".to_string())
        };
        Ok(Vsmx { code, text: table(w(2)?, w(3)?, w(4)?)?, attrs: table(w(5)?, w(6)?, w(7)?)?, globals: table(w(8)?, w(9)?, w(10)?)? })
    }
}

/// A host object of the player's, as the script holds it.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Obj {
    Actor(usize),
    Camera,
    Light(usize),
    System,
    /// `System.timer`, where a timer is put to run it.
    Timers,
    Timer(usize),
    Ctor(Ctor),
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Ctor {
    Actor,
    Camera,
    Light,
    OneShotTimer,
}

#[derive(Clone, Debug)]
enum Val {
    Undefined,
    Null,
    Bool(bool),
    Num(f32),
    Str(usize),
    Vec(Vec<f32>),
    Obj(Obj),
    /// A host object's method, taken with its object kept (GETATTR_KEEPOBJ).
    Method(usize),
    Func { at: usize, vars: usize },
    /// A variable's place on the stack, what ASSGN assigns to.
    Global(usize),
    Local(usize),
}

impl Val {
    fn truthy(&self) -> bool {
        match self {
            Val::Undefined | Val::Null => false,
            Val::Bool(b) => *b,
            Val::Num(n) => *n != 0.0,
            _ => true,
        }
    }
    fn num(&self) -> Result<f32, String> {
        match self {
            Val::Num(n) => Ok(*n),
            Val::Bool(b) => Ok(*b as i32 as f32),
            v => Err(format!("{v:?} where a number belongs")),
        }
    }
    fn vec(&self) -> Result<Vec<f32>, String> {
        match self {
            Val::Vec(v) => Ok(v.clone()),
            Val::Num(n) => Ok(vec![*n]),
            v => Err(format!("{v:?} where a vector belongs")),
        }
    }
}

/// How a property moves from where it stood to its target: linearly, or along raf.sprx's bezier.
#[derive(Clone, Copy, Debug)]
enum Curve {
    Linear,
    Bezier([f32; 4]),
}

/// raf.sprx's INTERPOLATION_BEZIER (0x14228), on its four numbers <B1.x, B1.y, B2.x, B2.y>: it solves the curve's
/// x(s) = t for s by Cardano's formula, x's control points B1.x and B2.x, then takes y(s) - with B1.y and B2.x again,
/// where B2.y belongs: B2.y is never read. In single precision, in the routine's order. Where the cubic has no single
/// real root the console's arithmetic runs to NaN; the player takes t itself there (modelled).
///
/// `designed` reads B2.y where it belongs: the curve the script's numbers describe, which the console does not draw
/// (bootLogoCurve's As designed).
pub fn bezier(t: f32, p: [f32; 4], designed: bool) -> f32 {
    let y2 = if designed { p[3] } else { p[2] };
    let c = p[0] * 3.0;
    let a = p[2] * -3.0 + c + 1.0;
    let b = p[0] * -6.0 + p[2] * 3.0;
    let (c, d, b) = (c / a, -t / a, b / a);
    let q = (d + (2.0 * (b * b * b)) / 27.0 + (b * c) / -3.0) * 0.5;
    let pp = c + (b * b) / -3.0;
    let disc = (q * q + (pp / 3.0) * (pp / 3.0) * (pp / 3.0)).sqrt();
    let s = (disc - q).cbrt() + (-q - disc).cbrt() + b / -3.0;
    let ay = y2 * -3.0 + p[1] * 3.0 + 1.0;
    let by = p[1] * -6.0 + y2 * 3.0;
    let cy = p[1] * 3.0;
    let y = cy * s + (ay * (s * s * s) + by * (s * s));
    if y.is_finite() { y } else { t }
}

/// A property of an actor, the camera or a light: where it stands, and where it is moving.
#[derive(Clone)]
struct Track {
    base: Vec<f32>,
    anim: Option<Anim>,
}

#[derive(Clone)]
struct Anim {
    from: Vec<f32>,
    to: Vec<f32>,
    start: f64,
    duration: f64,
    curve: Curve,
}

impl Track {
    fn new(v: &[f32]) -> Self {
        Track { base: v.to_vec(), anim: None }
    }
    /// Its value at `t`: the player's update (0x13f24) takes value = start + (target - start) * f(elapsed / duration).
    fn at(&self, t: f64, designed: bool) -> Vec<f32> {
        let Some(a) = &self.anim else { return self.base.clone() };
        if t >= a.start + a.duration {
            return a.to.clone();
        }
        let u = ((t - a.start) / a.duration).clamp(0.0, 1.0) as f32;
        let f = match a.curve {
            Curve::Linear => u,
            Curve::Bezier(p) => bezier(u, p, designed),
        };
        a.from.iter().zip(&a.to).map(|(s, e)| s + (e - s) * f).collect()
    }
    fn set(&mut self, v: Vec<f32>) {
        self.base = v;
        self.anim = None;
    }
    fn moving(&self, t: f64) -> bool {
        self.anim.as_ref().is_some_and(|a| t < a.start + a.duration)
    }
}

const ACTOR_PROPS: [&str; 6] = ["position", "scale", "rotation", "color", "uv_offset", "uv_scale"];
const LIGHT_PROPS: [&str; 3] = ["position", "color", "attenuation"];
const CAMERA_PROPS: [&str; 3] = ["position", "direction", "up"];

struct Timer {
    at: f64,
    func: Val,
    armed: bool,
    fired: bool,
}

/// raf.sprx playing a scene: its script run, its timers fired as their times come, its properties moving.
pub struct Player {
    raf: Arc<Raf>,
    globals: Vec<Val>,
    actors: Vec<[Track; 6]>,
    lights: Vec<[Track; 3]>,
    camera: [Track; 3],
    timers: Vec<Timer>,
    /// The video output's resolution, `System.resolution`, and the camera's aspect, `camera.aspect`, as the script
    /// sees them when it starts.
    resolution: [f32; 2],
    aspect: f32,
    now: f64,
    /// Its beziers as the script's numbers describe them rather than as raf.sprx draws them (`bezier`).
    pub designed: bool,
    /// The instructions left to the script's start, or to a frame's timers, of `STEPS`; and how deep its calls nest.
    steps: usize,
    depth: usize,
}

/// The most instructions the script runs at its start, or in a frame's timers, its calls' included, against a script
/// that loops.
const STEPS: usize = 1 << 20;
/// The deepest its calls nest, against a script that calls itself without end.
const DEPTH: usize = 32;
/// The most timers it makes - the boot logo's makes four - each fired once, so also the most a frame fires.
const TIMERS: usize = 64;
/// The most values its stack holds, and numbers a vector holds: the boot logo's vectors are of two to four.
const STACK: usize = 1024;
const VECTOR: usize = 16;

impl Player {
    /// Starts `raf`'s script on a video output of `resolution` and a camera of `aspect`; a script that does what the
    /// interpreter does not know is an error.
    pub fn new(raf: Arc<Raf>, resolution: [f32; 2], aspect: f32) -> Result<Player, String> {
        let globals = raf
            .script
            .globals
            .iter()
            .map(|g| match g.as_str() {
                "Actor" => Val::Obj(Obj::Ctor(Ctor::Actor)),
                "Camera" => Val::Obj(Obj::Ctor(Ctor::Camera)),
                "Light" => Val::Obj(Obj::Ctor(Ctor::Light)),
                "OneShotTimer" => Val::Obj(Obj::Ctor(Ctor::OneShotTimer)),
                "System" => Val::Obj(Obj::System),
                // raf.sprx's registered constants (0x33cfc).
                "INTERPOLATION_LINEAR" => Val::Num(1.0),
                "INTERPOLATION_BEZIER" => Val::Num(2.0),
                _ => Val::Undefined,
            })
            .collect();
        let actors = raf.actors.iter().map(|a| [&a.position[..], &a.scale, &a.rotation, &a.color, &a.uv_offset, &a.uv_scale].map(Track::new)).collect();
        let lights = raf.lights.iter().map(|l| [&l.position[..], &l.color, &l.attenuation].map(Track::new)).collect();
        let c = &raf.camera;
        let camera = [&c.position[..], &c.direction, &c.up].map(Track::new);
        let mut p = Player { raf, globals, actors, lights, camera, timers: Vec::new(), resolution, aspect, now: 0.0, designed: false, steps: STEPS, depth: 0 };
        p.run(0, Vec::new())?;
        Ok(p)
    }

    /// Runs the code from `pc` with `locals`, to HALT or the function's RET; its value.
    fn run(&mut self, mut pc: usize, mut locals: Vec<Val>) -> Result<Val, String> {
        let raf = self.raf.clone();
        let code = &raf.script.code;
        let mut stack: Vec<Val> = Vec::new();
        loop {
            self.steps = self.steps.checked_sub(1).ok_or("a script that does not end")?;
            if stack.len() > STACK {
                return Err(format!("a stack deeper than {STACK} at {pc}"));
            }
            let &(word, value) = code.get(pc).ok_or_else(|| format!("runs off the code at {pc}"))?;
            let (op, element) = (word & 0xff, (word >> 24) as usize);
            let here = pc;
            pc += 1;
            // What the stack holds, which no instruction takes more of than.
            let held = stack.len();
            let mut pop = || stack.pop().ok_or_else(|| format!("an empty stack at {here}"));
            match op {
                // ASSGN
                0x01 => {
                    let v = self.deref(pop()?, &locals)?;
                    match pop()? {
                        Val::Global(i) => *self.globals.get_mut(i).ok_or("no such global")? = v.clone(),
                        Val::Local(i) => *locals.get_mut(i).ok_or("no such local")? = v.clone(),
                        t => return Err(format!("an assignment to {t:?} at {here}")),
                    }
                    stack.push(v);
                }
                // ADD, SUB, MUL, DIV: numbers, or vectors element by element, or a vector and a number.
                0x02..=0x05 => {
                    let b = self.deref(pop()?, &locals)?;
                    let a = self.deref(pop()?, &locals)?;
                    let f = |x: f32, y: f32| match op {
                        0x02 => x + y,
                        0x03 => x - y,
                        0x04 => x * y,
                        _ => x / y,
                    };
                    stack.push(match (&a, &b) {
                        (Val::Num(x), Val::Num(y)) => Val::Num(f(*x, *y)),
                        (Val::Vec(x), Val::Vec(y)) if x.len() == y.len() => Val::Vec(x.iter().zip(y).map(|(x, y)| f(*x, *y)).collect()),
                        (Val::Vec(x), Val::Num(y)) => Val::Vec(x.iter().map(|x| f(*x, *y)).collect()),
                        (Val::Num(x), Val::Vec(y)) => Val::Vec(y.iter().map(|y| f(*x, *y)).collect()),
                        _ => return Err(format!("arithmetic on {a:?} and {b:?} at {here}")),
                    });
                }
                // TO_NUMBER, CSIGN, NOT
                0x07 => {
                    let v = self.deref(pop()?, &locals)?.num()?;
                    stack.push(Val::Num(v));
                }
                0x08 => {
                    let v = self.deref(pop()?, &locals)?;
                    stack.push(match v {
                        Val::Vec(x) => Val::Vec(x.iter().map(|x| -x).collect()),
                        v => Val::Num(-v.num()?),
                    });
                }
                0x09 => {
                    let v = self.deref(pop()?, &locals)?;
                    stack.push(Val::Bool(!v.truthy()));
                }
                // CMPEQ, CMPNEQ, CMPSEQ, CMPSNEQ, CMPLT, CMPLE, CMPGE, CMPGT
                0x0e..=0x15 => {
                    let b = self.deref(pop()?, &locals)?;
                    let a = self.deref(pop()?, &locals)?;
                    let r = match (&a, &b) {
                        (Val::Num(x), Val::Num(y)) => match op {
                            0x0e | 0x10 => x == y,
                            0x0f | 0x11 => x != y,
                            0x12 => x < y,
                            0x13 => x <= y,
                            0x14 => x >= y,
                            _ => x > y,
                        },
                        (Val::Bool(x), Val::Bool(y)) if op <= 0x11 => (x == y) == (op == 0x0e || op == 0x10),
                        (Val::Obj(x), Val::Obj(y)) if op <= 0x11 => (x == y) == (op == 0x0e || op == 0x10),
                        _ => return Err(format!("a comparison of {a:?} and {b:?} at {here}")),
                    };
                    stack.push(Val::Bool(r));
                }
                // COPY
                0x20 => {
                    let v = pop()?;
                    stack.push(v.clone());
                    stack.push(v);
                }
                // REMOVE: a statement's end.
                0x22 => {
                    pop()?;
                }
                0x23 => stack.push(Val::Undefined),
                0x24 => stack.push(Val::Null),
                0x25 => stack.push(Val::Bool(value != 0)),
                0x26 => stack.push(Val::Num(value as i32 as f32)),
                0x27 => stack.push(Val::Num(f32::from_bits(value))),
                0x28 => stack.push(Val::Str(value as usize)),
                // PUSH_FUNC: its body's first instruction, and its locals (the arguments' count and the variables').
                0x2a => stack.push(Val::Func { at: value as usize, vars: ((word >> 8) & 0xff) as usize + element }),
                0x2d => stack.push(Val::Local(value as usize)),
                0x2e => stack.push(Val::Global(value as usize)),
                // GETATTR, GETATTR_KEEPOBJ
                0x2f => {
                    let o = self.deref(pop()?, &locals)?;
                    stack.push(self.get(&o, value as usize)?);
                }
                0x30 => {
                    let o = self.deref(pop()?, &locals)?;
                    stack.push(o);
                    stack.push(Val::Method(value as usize));
                }
                // SETATTR
                0x31 => {
                    let v = self.deref(pop()?, &locals)?;
                    let o = self.deref(pop()?, &locals)?;
                    self.set(&o, value as usize, v.vec()?)?;
                    stack.push(v);
                }
                // GETITEM
                0x34 => {
                    let i = self.deref(pop()?, &locals)?.num()?;
                    let o = self.deref(pop()?, &locals)?;
                    stack.push(match o {
                        Val::Vec(v) => Val::Num(*v.get(i as usize).ok_or("an element past a vector's end")?),
                        o => return Err(format!("an item of {o:?} at {here}")),
                    });
                }
                // SETITEM: a timer put in System.timer runs.
                0x36 => {
                    let v = self.deref(pop()?, &locals)?;
                    let _ = self.deref(pop()?, &locals)?.num()?;
                    match (self.deref(pop()?, &locals)?, &v) {
                        (Val::Obj(Obj::Timers), Val::Obj(Obj::Timer(t))) => {
                            let timer = &mut self.timers[*t];
                            timer.armed = true;
                        }
                        (o, _) => return Err(format!("an item set on {o:?} at {here}")),
                    }
                    stack.push(v);
                }
                // JUMP, JUMPT, JUMPF
                0x39 => pc = value as usize,
                0x3a | 0x3b => {
                    let c = self.deref(pop()?, &locals)?.truthy();
                    if c == (op == 0x3a) {
                        pc = value as usize;
                    }
                }
                // CALL_FUNC, CALL_METHOD, CALL_CONSTRUCTOR: the arguments, `value` of them, above what is called.
                0x3c..=0x3e => {
                    let mut args = Vec::with_capacity((value as usize).min(held));
                    for _ in 0..value {
                        let a = pop()?;
                        args.push(self.deref(a, &locals)?);
                    }
                    args.reverse();
                    let callee = self.deref(pop()?, &locals)?;
                    let result = match (op, callee) {
                        (0x3c, f @ Val::Func { .. }) => self.call(&f, args)?,
                        (0x3d, Val::Method(m)) => {
                            let this = self.deref(pop()?, &locals)?;
                            self.method(&this, m, &args)?
                        }
                        (0x3e, Val::Obj(Obj::Ctor(c))) => self.construct(c, &args)?,
                        (_, c) => return Err(format!("a call of {c:?} at {here}")),
                    };
                    stack.push(result);
                }
                // RET
                0x3f => return self.deref(pop()?, &locals),
                // HALT
                0x45 => return Ok(Val::Undefined),
                // DEBUG_FILE, DEBUG_LINE
                0x46 | 0x47 => {}
                // PUSH_VECTOR: `value` numbers, the first deepest.
                0x49 => {
                    if value as usize > VECTOR {
                        return Err(format!("a vector of {value} numbers at {here}"));
                    }
                    let mut v = Vec::with_capacity((value as usize).min(held));
                    for _ in 0..value {
                        let a = pop()?;
                        v.push(self.deref(a, &locals)?.num()?);
                    }
                    v.reverse();
                    stack.push(Val::Vec(v));
                }
                // GET_VECTOR_ELEMENT
                0x4a => {
                    let v = self.deref(pop()?, &locals)?.vec()?;
                    stack.push(Val::Num(*v.get(value as usize).ok_or("an element past a vector's end")?));
                }
                // SETATTR_VECTOR_ELEMENT: the attribute's element `element` set.
                0x4d => {
                    let v = self.deref(pop()?, &locals)?;
                    let o = self.deref(pop()?, &locals)?;
                    let mut cur = self.get(&o, value as usize)?.vec()?;
                    *cur.get_mut(element).ok_or("an element past a vector's end")? = v.num()?;
                    self.set(&o, value as usize, cur)?;
                    stack.push(v);
                }
                op => return Err(format!("opcode {op:#x} at {here}, which the player does not know")),
            }
        }
    }

    fn deref(&self, v: Val, locals: &[Val]) -> Result<Val, String> {
        Ok(match v {
            Val::Global(i) => self.globals.get(i).ok_or("no such global")?.clone(),
            Val::Local(i) => locals.get(i).ok_or("no such local")?.clone(),
            v => v,
        })
    }

    fn call(&mut self, f: &Val, args: Vec<Val>) -> Result<Val, String> {
        let Val::Func { at, vars } = *f else { return Err(format!("a call of {f:?}")) };
        if self.depth >= DEPTH {
            return Err(format!("calls nested deeper than {DEPTH}"));
        }
        let mut locals = args;
        locals.resize(vars.max(locals.len()), Val::Undefined);
        self.depth += 1;
        let result = self.run(at, locals);
        self.depth -= 1;
        result
    }

    fn attr(&self, i: usize) -> Result<&str, String> {
        self.raf.script.attrs.get(i).map(String::as_str).ok_or_else(|| "no such attribute".to_string())
    }

    fn track(&mut self, o: &Obj, name: &str) -> Option<&mut Track> {
        match *o {
            Obj::Actor(a) => self.actors.get_mut(a)?.get_mut(ACTOR_PROPS.iter().position(|p| *p == name)?),
            Obj::Light(l) => self.lights.get_mut(l)?.get_mut(LIGHT_PROPS.iter().position(|p| *p == name)?),
            Obj::Camera => self.camera.get_mut(CAMERA_PROPS.iter().position(|p| *p == name)?),
            _ => None,
        }
    }

    fn get(&mut self, o: &Val, attr: usize) -> Result<Val, String> {
        let name = self.attr(attr)?.to_string();
        let Val::Obj(obj) = o else { return Err(format!("{name} of {o:?}")) };
        let (now, designed) = (self.now, self.designed);
        Ok(match (obj, name.as_str()) {
            (Obj::System, "resolution") => Val::Vec(self.resolution.to_vec()),
            (Obj::System, "timer") => Val::Obj(Obj::Timers),
            (Obj::Camera, "aspect") => Val::Num(self.aspect),
            (Obj::Camera, "yfov") => Val::Num(self.raf.camera.yfov),
            _ => Val::Vec(self.track(obj, &name).ok_or_else(|| format!("{name} of {obj:?}"))?.at(now, designed)),
        })
    }

    fn set(&mut self, o: &Val, attr: usize, v: Vec<f32>) -> Result<(), String> {
        let name = self.attr(attr)?.to_string();
        let Val::Obj(obj) = o else { return Err(format!("{name} set on {o:?}")) };
        let t = self.track(obj, &name).ok_or_else(|| format!("{name} set on {obj:?}"))?;
        if v.len() != t.base.len() {
            return Err(format!("{name} set to {} numbers", v.len()));
        }
        t.set(v);
        Ok(())
    }

    /// `setColor`, `setPosition`, `setAttenuation`...: (target, duration[, interpolation[, its four numbers]]) - the
    /// property moves from where it stands now to the target over the duration, linearly unless the third is
    /// INTERPOLATION_BEZIER, as RAF's script interface is documented.
    fn method(&mut self, this: &Val, m: usize, args: &[Val]) -> Result<Val, String> {
        let name = self.attr(m)?.to_string();
        let Val::Obj(obj) = this else { return Err(format!("{name} called on {this:?}")) };
        let prop = name.strip_prefix("set").map(|p| {
            let mut c = p.chars();
            c.next().map_or(String::new(), |f| f.to_lowercase().chain(c).collect())
        });
        let target = args.first().ok_or_else(|| format!("{name} with no target"))?.vec()?;
        let duration = args.get(1).map_or(Ok(0.0), Val::num)? as f64;
        let curve = match args.get(2).map(Val::num).transpose()? {
            None | Some(1.0) => Curve::Linear,
            Some(2.0) => {
                let p = args.get(3).ok_or("a bezier with no curve")?.vec()?;
                Curve::Bezier(p.try_into().map_err(|_| "a bezier of other than four numbers")?)
            }
            Some(k) => return Err(format!("interpolation {k}")),
        };
        let (now, designed) = (self.now, self.designed);
        let t = prop.as_deref().and_then(|p| self.track(obj, p)).ok_or_else(|| format!("{name} of {obj:?}"))?;
        if target.len() != t.base.len() {
            return Err(format!("{name} to {} numbers", target.len()));
        }
        if duration <= 0.0 {
            t.set(target);
        } else {
            let from = t.at(now, designed);
            t.anim = Some(Anim { from, to: target, start: now, duration, curve });
        }
        Ok(Val::Undefined)
    }

    fn construct(&mut self, c: Ctor, args: &[Val]) -> Result<Val, String> {
        let name = |i: usize| match args.get(i) {
            Some(Val::Str(s)) => self.raf.script.text.get(*s).cloned().ok_or_else(|| "no such string".to_string()),
            a => Err(format!("{a:?} where a name belongs")),
        };
        Ok(Val::Obj(match c {
            Ctor::Actor => {
                let n = name(0)?;
                Obj::Actor(self.raf.actors.iter().position(|a| a.id == n).ok_or_else(|| format!("no actor {n}"))?)
            }
            Ctor::Camera => Obj::Camera,
            Ctor::Light => {
                let n = name(0)?;
                Obj::Light(self.raf.lights.iter().position(|l| l.id == n).ok_or_else(|| format!("no light {n}"))?)
            }
            Ctor::OneShotTimer => {
                if self.timers.len() >= TIMERS {
                    return Err(format!("more than {TIMERS} timers"));
                }
                let at = self.now + args.first().ok_or("a timer with no time")?.num()? as f64;
                let func = args.get(1).cloned().filter(|f| matches!(f, Val::Func { .. })).ok_or("a timer with no function")?;
                self.timers.push(Timer { at, func, armed: false, fired: false });
                Obj::Timer(self.timers.len() - 1)
            }
        }))
    }

    /// Fires the timers due by `t`, each at its own time, in their order.
    fn advance(&mut self, t: f64) -> Result<(), String> {
        for _ in 0..TIMERS {
            let Some(i) = (0..self.timers.len()).filter(|&i| self.timers[i].armed && !self.timers[i].fired && self.timers[i].at <= t).min_by(|&a, &b| self.timers[a].at.total_cmp(&self.timers[b].at)) else {
                break;
            };
            self.timers[i].fired = true;
            self.now = self.timers[i].at;
            let f = self.timers[i].func.clone();
            self.call(&f, Vec::new())?;
        }
        self.now = self.now.max(t);
        Ok(())
    }

    /// Whether anything is still to come after `t`: a timer, or a property still moving.
    pub fn playing(&self, t: f64) -> bool {
        self.timers.iter().any(|x| x.armed && !x.fired && x.at > t)
            || self.actors.iter().flatten().chain(self.lights.iter().flatten()).chain(&self.camera).any(|k| k.moving(t))
    }

    /// The scene at `t` seconds into the script, drawn into a frame of `width` x `height`: what each actor of any
    /// alpha draws, in the scene's order, and the light.
    pub fn frame(&mut self, t: f64, width: u32, height: u32) -> Result<Frame, String> {
        self.steps = STEPS;
        self.advance(t)?;
        let designed = self.designed;
        let aspect = width as f32 / height.max(1) as f32;
        let cam = [0, 1, 2].map(|i| self.camera[i].at(t, designed));
        let c = &self.raf.camera;
        let view = look_at(v3(&cam[0]), add(v3(&cam[0]), v3(&cam[1])), v3(&cam[2]));
        let proj = perspective(c.yfov, aspect, c.znear, c.zfar);
        let pv = mul(&proj, &view);
        let mut draws = Vec::new();
        for (i, a) in self.raf.actors.iter().enumerate() {
            let k = &self.actors[i];
            let [position, scale, rotation, color, uv_offset, uv_scale] = [0, 1, 2, 3, 4, 5].map(|j| k[j].at(t, designed));
            let alpha = color[3];
            if alpha <= 0.0 {
                continue;
            }
            let model = model_matrix(v3(&position), v3(&rotation), v3(&scale));
            // The plane's point (2a - 1, 0, 1 - 2b): its corner at (a, b) = (0, 0) and its edges along a and b.
            let origin = transform(&model, [-1.0, 0.0, 1.0], 1.0);
            let ea = transform(&model, [2.0, 0.0, 0.0], 0.0);
            let eb = transform(&model, [0.0, 0.0, -2.0], 0.0);
            let clip = |p: [f32; 3], w: f32| clip4(&pv, p, w);
            let tex = &self.raf.textures[a.texture];
            let base = &tex.levels[0];
            let px = |c: [f32; 4]| [(c[0] / c[3] * 0.5 + 0.5) * width as f32, (c[1] / c[3] * 0.5 + 0.5) * height as f32];
            let (c0, ca, cb) = (clip(origin, 1.0), clip(ea, 0.0), clip(eb, 0.0));
            // The level the console's sampler takes - linear within a level, the nearest level (min linear, mip
            // nearest): the plane's texels to a pixel along each edge, at its corner; the plane faces the camera, and
            // the count holds across it.
            let at = |a: f32, b: f32| px([0, 1, 2, 3].map(|k| c0[k] + a * ca[k] + b * cb[k]));
            let (p0, pa, pb) = (at(0.0, 0.0), at(1.0, 0.0), at(0.0, 1.0));
            let len = |p: [f32; 2]| ((p[0] - p0[0]).powi(2) + (p[1] - p0[1]).powi(2)).sqrt().max(1e-6);
            let rho = (base.width as f32 * uv_scale[0].abs() / len(pa)).max(base.height as f32 * uv_scale[1].abs() / len(pb));
            let lod = rho.log2();
            let level = if lod <= 0.5 { 0 } else { ((lod + 0.5).floor() as usize).min(tex.levels.len() - 1) };
            draws.push(Draw {
                texture: a.texture,
                level,
                clip: [c0, ca, cb],
                world: [origin, ea, eb],
                uv: [[uv_offset[0], uv_offset[1]], [uv_scale[0], 0.0], [0.0, uv_scale[1]]],
                normal: normalize(transform(&model, [0.0, 1.0, 0.0], 0.0)),
                alpha,
                rgba: base.channels == 4,
            });
        }
        let point = self.raf.lights.iter().position(|l| l.kind == 0);
        let (light, colour, atten) = match point {
            Some(l) => {
                let k = &self.lights[l];
                (v3(&k[0].at(t, designed)), v3(&k[1].at(t, designed)), v3(&k[2].at(t, designed)))
            }
            None => ([0.0; 3], [0.0; 3], [1.0, 0.0, 0.0]),
        };
        let ambient = self.raf.lights.iter().position(|l| l.kind == 2).map_or([0.0; 3], |l| v3(&self.lights[l][1].at(t, designed)));
        Ok(Frame { draws, eye: v3(&cam[0]), light, colour, atten, ambient })
    }

    pub fn raf(&self) -> &Arc<Raf> {
        &self.raf
    }
}

/// What a frame of the scene draws: each actor's plane, and the light it is lit by.
#[derive(Clone, Debug)]
pub struct Frame {
    pub draws: Vec<Draw>,
    pub eye: [f32; 3],
    pub light: [f32; 3],
    pub colour: [f32; 3],
    /// The light's attenuation: constant, linear, quadratic.
    pub atten: [f32; 3],
    pub ambient: [f32; 3],
}

/// An actor's plane: its point at (a, b) in 0..1 is `x[0] + a x[1] + b x[2]` in clip space (homogeneous), in the world
/// and in its texture's coordinates (the console's, its first row at v 0, wrapping), read from `level` of `texture`.
#[derive(Clone, Debug)]
pub struct Draw {
    pub texture: usize,
    pub level: usize,
    pub clip: [[f32; 4]; 3],
    pub world: [[f32; 3]; 3],
    pub uv: [[f32; 2]; 3],
    pub normal: [f32; 3],
    /// Its colour's alpha, `_Material[3].x`.
    pub alpha: f32,
    /// Its texture is an image of the user's own (`customised`), RGBA: its alpha is the texel `sce01` lights, and its
    /// colour is drawn in place of the vertex colour's white.
    pub rgba: bool,
}

/// `sce01` at a point of the plane: the alpha it blends white over the frame with (SRC_ALPHA, ONE_MINUS_SRC_ALPHA),
/// from the colour map's texel there, its one channel standing in for all three. The fragment program's arithmetic,
/// re-authored (`rsxfp.py`): the diffuse light through the ramp at (N.L / 2 + 1/2) squared, a specular term of the view
/// alone (2 (V.N)^2 - 1, to the power), both summed and divided by the light's attenuation, then averaged, clamped and
/// taken by the texel and the actor's alpha. Its colour is the vertex colour, white.
pub fn shade(f: &Frame, d: &Draw, world: [f32; 3], texel: f32) -> f32 {
    let lv = sub(f.light, world);
    let d2 = dot(lv, lv);
    let dist = d2.sqrt();
    let v = normalize(sub(f.eye, world));
    let n = d.normal;
    let half = dot(n, lv) / dist * 0.5 + 0.5;
    let w = warp(half * half);
    let vn = dot(v, n);
    let r = sub(v, scale(n, 2.0 * vn));
    let facing = (-dot(v, r)).max(0.0);
    let spec = if facing > 0.0 { (facing.log2() * POWER).exp2() } else { 0.0 };
    let atten = f.atten[0] + f.atten[1] * dist + f.atten[2] * d2;
    let mut sum = 0.0;
    for c in 0..3 {
        let lit = texel * TEX_WEIGHT[c] * (f.colour[c] * w * DIFFUSE + f.ambient[c]) + SPEC_COLOUR[c] * spec * SPECULAR;
        sum += lit / atten;
    }
    (sum / 3.0).clamp(0.0, 1.0) * texel * d.alpha
}

/// A texel of `level`, filtered linearly, wrapping, at the console's (u, v): v 0 its first row. Of an RGBA level,
/// its alpha.
pub fn sample(level: &Level, u: f32, v: f32) -> f32 {
    let c = level.channels;
    sample_channel(level, u, v, if c == 4 { 3 } else { 0 })
}

/// An RGBA level's colour at (u, v), filtered as `sample` filters it; white for a level of one channel.
pub fn sample_colour(level: &Level, u: f32, v: f32) -> [f32; 3] {
    if level.channels != 4 {
        return [1.0; 3];
    }
    [0, 1, 2].map(|k| sample_channel(level, u, v, k))
}

fn sample_channel(level: &Level, u: f32, v: f32, k: usize) -> f32 {
    let (w, h, c) = (level.width as i32, level.height as i32, level.channels);
    let x = u * w as f32 - 0.5;
    let y = v * h as f32 - 0.5;
    let (x0, y0) = (x.floor(), y.floor());
    let (fx, fy) = (x - x0, y - y0);
    let at = |i: i32, j: i32| level.texels[(j.rem_euclid(h) * w + i.rem_euclid(w)) as usize * c + k] as f32 / 255.0;
    let (i, j) = (x0 as i32, y0 as i32);
    let top = at(i, j) * (1.0 - fx) + at(i + 1, j) * fx;
    let bottom = at(i, j + 1) * (1.0 - fx) + at(i + 1, j + 1) * fx;
    top * (1.0 - fy) + bottom * fy
}

/// Where the boot logo sits: on the right, as the console has it, centred, or on the left.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Align {
    Right,
    Centre,
    Left,
}

impl Align {
    /// bootLogoAlign's value: 0 right, 1 centre, 2 left.
    pub fn from_setting(v: f64) -> Align {
        match v.round() as i32 {
            1 => Align::Centre,
            2 => Align::Left,
            _ => Align::Right,
        }
    }
}

/// An image of the user's own: RGBA, straight alpha, first row first.
pub struct Image {
    pub width: usize,
    pub height: usize,
    pub rgba: Vec<u8>,
}

/// The scene `raf` with the logo moved to `align` and, given `image`, the user's image in its place: the actors moved
/// before the script starts, so that the light, which the script places by the logo, sweeps it where it now is; the
/// image on the logo's planes, RGBA, fitted into their 2:1 and set to the same side; its glow a blurred copy of its
/// shape, as the console's glow is of its logo; and the footer, the console's "PlayStation 3", drawn by nobody.
/// The script, the camera, the light and the timing are the firmware's, untouched.
pub fn customised(raf: &Raf, image: Option<&Image>, align: Align) -> Raf {
    let mut r = raf.clone();
    for a in &mut r.actors {
        a.position[0] = match align {
            Align::Right => a.position[0],
            Align::Centre => 0.0,
            Align::Left => -a.position[0],
        };
    }
    let Some(image) = image.filter(|i| i.width > 0 && i.height > 0 && i.rgba.len() >= i.width * i.height * 4) else {
        return r;
    };
    let (logo, glow) = fitted(image, align);
    let empty = Texture { levels: vec![Level { width: 1, height: 1, channels: 1, texels: vec![0] }] };
    let (logo_i, glow_i, empty_i) = (r.textures.len(), r.textures.len() + 1, r.textures.len() + 2);
    r.textures.extend([logo, glow, empty]);
    for a in &mut r.actors {
        if a.id.starts_with("logo") {
            a.texture = logo_i;
        } else if a.id.starts_with("blur") {
            a.texture = glow_i;
        } else if a.id.starts_with("footer") {
            a.texture = empty_i;
        }
    }
    r
}

/// The logo's planes are 2:1; the image is fitted into the middle 80% of their height and 90% of their width, its
/// aspect kept, to the side the logo sits on. Textures of 1024 x 512, with their levels down to one texel, as the
/// console's sampler picks among them; the colour bled into the clear texels around the image so that filtering never
/// darkens its edge.
const TEX_W: usize = 1024;
const TEX_H: usize = 512;

fn fitted(image: &Image, align: Align) -> (Texture, Texture) {
    let (bw, bh) = (TEX_W as f32 * 0.9, TEX_H as f32 * 0.8);
    let s = (bw / image.width as f32).min(bh / image.height as f32);
    let (w, h) = ((image.width as f32 * s).round().max(1.0) as usize, (image.height as f32 * s).round().max(1.0) as usize);
    let margin = (TEX_W - w) / 2;
    let x0 = match align {
        Align::Right => TEX_W - w - (TEX_W as f32 * 0.05) as usize,
        Align::Centre => margin,
        Align::Left => (TEX_W as f32 * 0.05) as usize,
    }
    .min(TEX_W - w);
    let y0 = (TEX_H - h) / 2;
    // Resampled by area: each texel the mean of the image's pixels under it, colour weighted by alpha.
    let mut base = vec![0u8; TEX_W * TEX_H * 4];
    let (iw, ih) = (image.width, image.height);
    for y in 0..h {
        let (sy0, sy1) = (y * ih / h, ((y + 1) * ih).div_ceil(h).max(y * ih / h + 1).min(ih));
        for x in 0..w {
            let (sx0, sx1) = (x * iw / w, ((x + 1) * iw).div_ceil(w).max(x * iw / w + 1).min(iw));
            let mut acc = [0.0f32; 4];
            let mut n = 0.0;
            for sy in sy0..sy1 {
                for sx in sx0..sx1 {
                    let p = &image.rgba[(sy * iw + sx) * 4..][..4];
                    let a = p[3] as f32;
                    for k in 0..3 {
                        acc[k] += p[k] as f32 * a;
                    }
                    acc[3] += a;
                    n += 1.0;
                }
            }
            let o = ((y0 + y) * TEX_W + x0 + x) * 4;
            if acc[3] > 0.0 {
                for k in 0..3 {
                    base[o + k] = (acc[k] / acc[3]).round() as u8;
                }
            }
            base[o + 3] = (acc[3] / n).round() as u8;
        }
    }
    bleed(&mut base, TEX_W, TEX_H);
    let alpha: Vec<u8> = base.chunks(4).map(|p| p[3]).collect();
    let glow = blurred(&alpha, TEX_W, TEX_H, TEX_H / 24);
    (Texture { levels: mipmaps(base, TEX_W, TEX_H, 4) }, Texture { levels: mipmaps(glow, TEX_W, TEX_H, 1) })
}

/// The colour of the texels with any alpha spread into the clear ones beside them, a ring at a time, so that linear
/// filtering at the image's edge mixes its own colour rather than black.
fn bleed(rgba: &mut [u8], w: usize, h: usize) {
    let mut set: Vec<bool> = rgba.chunks(4).map(|p| p[3] > 0).collect();
    for _ in 0..16 {
        let mut next = set.clone();
        let mut changed = false;
        for y in 0..h {
            for x in 0..w {
                if set[y * w + x] {
                    continue;
                }
                let (mut acc, mut n) = ([0u32; 3], 0);
                for (dx, dy) in [(-1i32, 0i32), (1, 0), (0, -1), (0, 1)] {
                    let (nx, ny) = (x as i32 + dx, y as i32 + dy);
                    if nx < 0 || ny < 0 || nx >= w as i32 || ny >= h as i32 || !set[ny as usize * w + nx as usize] {
                        continue;
                    }
                    let o = (ny as usize * w + nx as usize) * 4;
                    for k in 0..3 {
                        acc[k] += rgba[o + k] as u32;
                    }
                    n += 1;
                }
                if let Some(n) = std::num::NonZeroU32::new(n) {
                    let o = (y * w + x) * 4;
                    for k in 0..3 {
                        rgba[o + k] = (acc[k] / n) as u8;
                    }
                    next[y * w + x] = true;
                    changed = true;
                }
            }
        }
        set = next;
        if !changed {
            break;
        }
    }
}

/// A box blur of `radius`, three times over: close to a gaussian.
fn blurred(a: &[u8], w: usize, h: usize, radius: usize) -> Vec<u8> {
    let mut v: Vec<f32> = a.iter().map(|&x| x as f32).collect();
    let mut tmp = vec![0.0f32; v.len()];
    for _ in 0..3 {
        box_pass(&v, &mut tmp, w, h, radius, true);
        box_pass(&tmp, &mut v, w, h, radius, false);
    }
    v.iter().map(|&x| x.round().clamp(0.0, 255.0) as u8).collect()
}

/// One box blur of `radius` along x or y, the edges held.
fn box_pass(from: &[f32], to: &mut [f32], w: usize, h: usize, radius: usize, along_x: bool) {
    let (len, lines) = if along_x { (w, h) } else { (h, w) };
    let r = radius as isize;
    let last = len as isize - 1;
    for line in 0..lines {
        let at = |i: isize| {
            let i = i.clamp(0, last) as usize;
            if along_x { line * w + i } else { i * w + line }
        };
        let mut sum: f32 = (-r..=r).map(|i| from[at(i)]).sum();
        for i in 0..len as isize {
            to[at(i)] = sum / (2 * r + 1) as f32;
            sum += from[at(i + r + 1)] - from[at(i - r)];
        }
    }
}

/// `base` and its levels below it, each half the last by a 2 x 2 box, down to one texel; an RGBA level's colour
/// weighted by its alpha, so that the clear texels never darken the image's edge.
fn mipmaps(base: Vec<u8>, w: usize, h: usize, c: usize) -> Vec<Level> {
    let mut levels = vec![Level { width: w, height: h, channels: c, texels: base }];
    while let Some(last) = levels.last().filter(|l| l.width > 1 || l.height > 1) {
        let (lw, lh) = (last.width, last.height);
        let (nw, nh) = ((lw / 2).max(1), (lh / 2).max(1));
        let mut t = vec![0u8; nw * nh * c];
        for y in 0..nh {
            for x in 0..nw {
                let texels = [(0, 0), (1, 0), (0, 1), (1, 1)].map(|(dx, dy)| {
                    let (sx, sy) = ((2 * x + dx).min(lw - 1), (2 * y + dy).min(lh - 1));
                    &last.texels[(sy * lw + sx) * c..][..c]
                });
                let o = (y * nw + x) * c;
                if c == 4 {
                    let alpha: u32 = texels.iter().map(|p| p[3] as u32).sum();
                    for k in 0..3 {
                        let (sum, weight) = if alpha > 0 {
                            (texels.iter().map(|p| p[k] as u32 * p[3] as u32).sum::<u32>(), alpha)
                        } else {
                            (texels.iter().map(|p| p[k] as u32).sum::<u32>(), 4)
                        };
                        t[o + k] = ((sum + weight / 2) / weight) as u8;
                    }
                    t[o + 3] = ((alpha + 2) / 4) as u8;
                } else {
                    t[o] = ((texels.iter().map(|p| p[0] as u32).sum::<u32>() + 2) / 4) as u8;
                }
            }
        }
        levels.push(Level { width: nw, height: nh, channels: c, texels: t });
    }
    levels
}

/// The point (a, b) of a plane that the pixel at `ndc` (-1..1, y up) shows, if it shows one: the two equations of
/// x and y over w, solved. Its world point and texture coordinates follow, as the GPU's perspective-correct
/// interpolation takes them.
pub fn unproject(d: &Draw, ndc: [f32; 2]) -> Option<(f32, f32)> {
    let [o, a, b] = d.clip;
    let (x, y) = (ndc[0], ndc[1]);
    let (m00, m01, r0) = (a[0] - x * a[3], b[0] - x * b[3], x * o[3] - o[0]);
    let (m10, m11, r1) = (a[1] - y * a[3], b[1] - y * b[3], y * o[3] - o[1]);
    let det = m00 * m11 - m01 * m10;
    if det.abs() < 1e-12 {
        return None;
    }
    let (s, t) = ((r0 * m11 - m01 * r1) / det, (m00 * r1 - r0 * m10) / det);
    let w = o[3] + s * a[3] + t * b[3];
    ((0.0..=1.0).contains(&s) && (0.0..=1.0).contains(&t) && w > 0.0).then_some((s, t))
}

// ---------------------------------------------------------------------------------------------------------------------
// The little linear algebra the player needs: column vectors, matrices as rows.

type M4 = [[f32; 4]; 4];

fn v3(v: &[f32]) -> [f32; 3] {
    [v.first().copied().unwrap_or(0.0), v.get(1).copied().unwrap_or(0.0), v.get(2).copied().unwrap_or(0.0)]
}
fn add(a: [f32; 3], b: [f32; 3]) -> [f32; 3] {
    [a[0] + b[0], a[1] + b[1], a[2] + b[2]]
}
fn sub(a: [f32; 3], b: [f32; 3]) -> [f32; 3] {
    [a[0] - b[0], a[1] - b[1], a[2] - b[2]]
}
fn scale(a: [f32; 3], s: f32) -> [f32; 3] {
    [a[0] * s, a[1] * s, a[2] * s]
}
fn dot(a: [f32; 3], b: [f32; 3]) -> f32 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
}
fn cross(a: [f32; 3], b: [f32; 3]) -> [f32; 3] {
    [a[1] * b[2] - a[2] * b[1], a[2] * b[0] - a[0] * b[2], a[0] * b[1] - a[1] * b[0]]
}
fn normalize(a: [f32; 3]) -> [f32; 3] {
    let l = dot(a, a).sqrt();
    if l > 0.0 { scale(a, 1.0 / l) } else { a }
}
fn mul(a: &M4, b: &M4) -> M4 {
    let mut m = [[0.0; 4]; 4];
    for (i, row) in m.iter_mut().enumerate() {
        for (j, x) in row.iter_mut().enumerate() {
            *x = (0..4).map(|k| a[i][k] * b[k][j]).sum();
        }
    }
    m
}
fn transform(m: &M4, p: [f32; 3], w: f32) -> [f32; 3] {
    [0, 1, 2].map(|i| m[i][0] * p[0] + m[i][1] * p[1] + m[i][2] * p[2] + m[i][3] * w)
}
fn clip4(m: &M4, p: [f32; 3], w: f32) -> [f32; 4] {
    [0, 1, 2, 3].map(|i| m[i][0] * p[0] + m[i][1] * p[1] + m[i][2] * p[2] + m[i][3] * w)
}

/// Translation, then rotation about x, y and z in turn (applied x first), then scale: the actor's `_Model`. Only x's
/// rotation is seen in the boot logo, so the order of the three is the player's choice where it is not.
fn model_matrix(t: [f32; 3], r: [f32; 3], s: [f32; 3]) -> M4 {
    let (sx, cx, sy, cy, sz, cz) = (r[0].sin(), r[0].cos(), r[1].sin(), r[1].cos(), r[2].sin(), r[2].cos());
    let rx: M4 = [[1.0, 0.0, 0.0, 0.0], [0.0, cx, -sx, 0.0], [0.0, sx, cx, 0.0], [0.0, 0.0, 0.0, 1.0]];
    let ry: M4 = [[cy, 0.0, sy, 0.0], [0.0, 1.0, 0.0, 0.0], [-sy, 0.0, cy, 0.0], [0.0, 0.0, 0.0, 1.0]];
    let rz: M4 = [[cz, -sz, 0.0, 0.0], [sz, cz, 0.0, 0.0], [0.0, 0.0, 1.0, 0.0], [0.0, 0.0, 0.0, 1.0]];
    let sm: M4 = [[s[0], 0.0, 0.0, 0.0], [0.0, s[1], 0.0, 0.0], [0.0, 0.0, s[2], 0.0], [0.0, 0.0, 0.0, 1.0]];
    let mut m = mul(&mul(&mul(&rz, &ry), &rx), &sm);
    for (i, x) in t.iter().enumerate() {
        m[i][3] = *x;
    }
    m
}

fn look_at(eye: [f32; 3], at: [f32; 3], up: [f32; 3]) -> M4 {
    let f = normalize(sub(at, eye));
    let s = normalize(cross(f, up));
    let u = cross(s, f);
    [[s[0], s[1], s[2], -dot(s, eye)], [u[0], u[1], u[2], -dot(u, eye)], [-f[0], -f[1], -f[2], dot(f, eye)], [0.0, 0.0, 0.0, 1.0]]
}

fn perspective(yfov: f32, aspect: f32, near: f32, far: f32) -> M4 {
    let f = 1.0 / (yfov * 0.5).tan();
    [[f / aspect, 0.0, 0.0, 0.0], [0.0, f, 0.0, 0.0], [0.0, 0.0, (far + near) / (near - far), 2.0 * far * near / (near - far)], [0.0, 0.0, -1.0, 0.0]]
}

#[cfg(test)]
mod tests {
    use super::*;

    /// raf.sprx's curve, as the captures hold it: the logo's glow going out (1 - B with <0.1, 0, 0.1, 1>) beside the
    /// footer coming in linearly, both started on the same frame (three RSX captures of firmware 4.93's boot).
    #[test]
    fn bezier_as_captured() {
        for (footer, glow) in [(0.3333f32, 0.6914f32), (0.5903, 0.4179), (0.9452, 0.0550)] {
            let got = 1.0 - bezier(footer, [0.1, 0.0, 0.1, 1.0], false);
            assert!((got - glow).abs() < 2e-4, "{footer}: {got} against {glow}");
        }
        assert!(bezier(0.0, [0.8, 0.0, 0.8, 1.0], false).abs() < 1e-6);
        assert!((bezier(1.0, [0.8, 0.0, 0.8, 1.0], false) - 1.0).abs() < 1e-5);
    }

    /// As designed, the curve is the bezier its numbers describe: the glow half in at a tenth of its time (the
    /// console's is at 16%), and both ends where they belong.
    #[test]
    fn bezier_as_designed() {
        let glow = [0.1, 0.0, 0.1, 1.0];
        assert!((bezier(0.2, glow, true) - 0.5).abs() < 0.02, "{}", bezier(0.2, glow, true));
        assert!((bezier(0.2, glow, false) - 0.16).abs() < 0.02, "{}", bezier(0.2, glow, false));
        for d in [false, true] {
            assert!(bezier(0.0, glow, d).abs() < 1e-5 && (bezier(1.0, glow, d) - 1.0).abs() < 1e-5);
        }
    }

    /// A script that calls itself, loops, makes timers without end or asks for more than its stack holds fails as a
    /// script - the boot logo then does not play - rather than taking the player down with it.
    #[test]
    fn unruly_scripts_fail() {
        let fails = |code: Vec<(u32, u32)>, globals: &[&str], why: &str| {
            let camera = Camera { id: String::new(), position: [0.0, 0.0, 4.0], direction: [0.0, 0.0, -1.0], up: [0.0, 1.0, 0.0], yfov: 0.92729, znear: 0.01, zfar: 1000.0 };
            let script = Vsmx { code, text: Vec::new(), attrs: Vec::new(), globals: globals.iter().map(|g| g.to_string()).collect() };
            let raf = Raf { actors: Vec::new(), camera, lights: Vec::new(), textures: Vec::new(), script };
            let e = Player::new(Arc::new(raf), [1920.0, 1080.0], 16.0 / 9.0).err().unwrap_or_default();
            assert!(e.contains(why), "{e:?}, not {why:?}");
        };
        // PUSH_FUNC 2, CALL_FUNC: a function that calls itself.
        fails(vec![(0x2a, 2), (0x3c, 0), (0x2a, 2), (0x3c, 0)], &[], "nested deeper");
        // JUMP to itself.
        fails(vec![(0x39, 0)], &[], "does not end");
        // PUSH_VECTOR, and CALL_FUNC, of four billion.
        fails(vec![(0x49, u32::MAX)], &[], "numbers");
        fails(vec![(0x2a, 3), (0x3c, u32::MAX), (0x45, 0), (0x45, 0)], &[], "empty stack");
        // new OneShotTimer(0, a function), again and again.
        fails(vec![(0x2e, 0), (0x26, 0), (0x2a, 7), (0x3e, 2), (0x22, 0), (0x39, 0), (0x45, 0), (0x45, 0)], &["OneShotTimer"], "timers");
    }

    #[test]
    fn ramp() {
        assert_eq!(warp(0.0), 0.0);
        assert_eq!(warp(1.0), 1.0);
        // Halfway between texels 15 (60) and 16 (64) at a quarter.
        assert!((warp(0.25) - 62.0 / 255.0).abs() < 1e-6);
    }

    /// The user's own firmware, where this machine keeps it: `NAGARE_FIRMWARE`, if set. The boot logo's script run,
    /// against the live uniforms of firmware 4.93's frames: the light a quarter into its sweep (0x235118 of its colour)
    /// and the glow and footer crossing over.
    #[test]
    #[ignore]
    fn plays_the_boot_logo() {
        let Some(dir) = std::env::var_os("NAGARE_FIRMWARE") else { return };
        let dev_flash = crate::firmware::resolve(std::path::Path::new(&dir)).expect("a dev_flash");
        let raf = Arc::new(read(&std::fs::read(dev_flash.join("vsh/resource/coldboot.raf")).unwrap()).unwrap());
        assert_eq!(raf.actors.len(), 6);
        let mut p = Player::new(raf, [1920.0, 1080.0], 16.0 / 9.0).unwrap();
        // The light: colour 0.235118 is 1.5 s + 0.235118 x 1.3 s in.
        let f = p.frame(1.5 + 0.235118 * 1.3, 1920, 1080).unwrap();
        let near = |a: f32, b: f32| (a - b).abs() < 2e-4;
        assert!(near(f.colour[0], 0.235118), "{:?}", f.colour);
        assert!(near(f.light[0], -0.444646) && near(f.light[1], 0.5) && near(f.light[2], 0.0), "{:?}", f.light);
        assert!(near(f.atten[0], 0.023512) && near(f.atten[1], 0.788394) && near(f.atten[2], 3.08304), "{:?}", f.atten);
        // The crossover: the footer a third in, the glow at 0.6914.
        let f = p.frame(3.3 + 0.3333 * 0.5, 1920, 1080).unwrap();
        let alpha = |id: &str| f.draws.iter().find(|d| p.raf().actors[p.raf().actors.iter().position(|a| a.id == id).unwrap()].texture == d.texture).map(|d| d.alpha);
        assert!(near(alpha("footer").unwrap(), 0.3333));
        assert!(near(alpha("blur").unwrap(), 0.6914), "{:?}", alpha("blur"));
        assert_eq!(alpha("logo"), Some(1.0));
        // The HD actors alone draw, the SD ones at nothing.
        assert_eq!(f.draws.len(), 3);
        // At 1080 lines, the base level.
        assert!(f.draws.iter().all(|d| d.level == 0));
        assert!(!p.playing(5.6) && p.frame(5.6, 1920, 1080).unwrap().draws.is_empty());
    }

    /// The logo moved (`customised`): the script places the light by the logo, so its sweep moves with it; an image of
    /// the user's own takes the logo's planes, RGBA, its glow the blur's, and the footer draws nothing.
    #[test]
    #[ignore]
    fn customised_boot_logo() {
        let Some(dir) = std::env::var_os("NAGARE_FIRMWARE") else { return };
        let dev_flash = crate::firmware::resolve(std::path::Path::new(&dir)).expect("a dev_flash");
        let raf = read(&std::fs::read(dev_flash.join("vsh/resource/coldboot.raf")).unwrap()).unwrap();
        let t = 1.5 + 0.235118 * 1.3;
        let at = |r: Raf| Player::new(Arc::new(r), [1920.0, 1080.0], 16.0 / 9.0).unwrap().frame(t, 1920, 1080).unwrap();
        let right = at(customised(&raf, None, Align::Right));
        let logo_x = raf.actors.iter().find(|a| a.id.starts_with("logo")).unwrap().position[0];
        for (align, x) in [(Align::Centre, 0.0), (Align::Left, -logo_x)] {
            let f = at(customised(&raf, None, align));
            let moved = x - logo_x;
            assert!((f.light[0] - (right.light[0] + moved)).abs() < 1e-4, "{align:?}: {:?} against {:?}", f.light, right.light);
            assert!((f.light[1] - right.light[1]).abs() < 1e-5);
        }
        // A 2:1 image, red, opaque in a disc.
        let (w, h) = (200usize, 100usize);
        let rgba = (0..w * h).flat_map(|i| {
            let (x, y) = ((i % w) as f32 - 100.0, (i / w) as f32 - 50.0);
            [255, 0, 0, if x * x + y * y < 40.0 * 40.0 { 255 } else { 0 }]
        });
        let image = Image { width: w, height: h, rgba: rgba.collect() };
        let custom = customised(&raf, Some(&image), Align::Centre);
        let mut p = Player::new(Arc::new(custom), [1920.0, 1080.0], 16.0 / 9.0).unwrap();
        let f = p.frame(3.3 + 0.3333 * 0.5, 1920, 1080).unwrap();
        let r = p.raf();
        let by = |prefix: &str| f.draws.iter().find(|d| r.actors.iter().any(|a| a.id.starts_with(prefix) && a.texture == d.texture));
        let logo = by("logo").expect("the logo draws");
        assert!(logo.rgba && r.textures[logo.texture].levels[0].channels == 4);
        let glow = by("blur").expect("the glow draws");
        assert!(!glow.rgba);
        // The disc's middle, at the plane's centre: red, opaque; the footer's texture holds nothing.
        let lvl = &r.textures[logo.texture].levels[0];
        assert!((sample(lvl, 0.5, 0.5) - 1.0).abs() < 1e-3 && sample_colour(lvl, 0.5, 0.5) == [1.0, 0.0, 0.0]);
        // Just off the disc (its radius 40 of 100 rows, drawn 410 texels high in 512) the colour has bled out, so
        // filtering keeps its edge red.
        let off = 0.5 - (40.0 * 4.096 + 6.0) / 512.0;
        assert!(sample(lvl, 0.5, off) < 1e-3 && sample_colour(lvl, 0.5, off)[0] > 0.99, "{} {:?}", sample(lvl, 0.5, off), sample_colour(lvl, 0.5, off));
        if let Some(footer) = by("footer") {
            assert!(r.textures[footer.texture].levels.iter().all(|l| l.texels.iter().all(|&x| x == 0)));
        }
    }
}

