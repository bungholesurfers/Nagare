//! The console's wave, built each frame the way the XMB builds it, into a 128 x 128 mesh in clip space: a port of
//! `wave-reverse.js`. `spline.rs` runs it and draws the mesh, which `particles_sim.rs` emits from.
//!
//! Storage keeps the page's types - its Float32Arrays are `f32` here, its Float64Arrays and plain numbers `f64` - so
//! the arithmetic rounds where the page's does.

use crate::settings::WaveSettings;

// ---------------------------------------------------------------------------------------------------------------------
// Verified: custom_render_plugin's lines, ffd_shader1's lattice, and spline.elf's deformation, matrix and surface.
// WAVE_REVERSE_ENGINEER.md indexes how each was read and checked.
// ---------------------------------------------------------------------------------------------------------------------
const N: usize = 19; // points on a line, and lines (the lines object's +0x2c and +0x30)
const COUNT: usize = N * N;
const STEP_HZ: f64 = 60.0; // the accumulator gains the frame's time x 60, and a step runs per whole unit (0x4f814)
const MAX_STEPS_PER_FRAME: f64 = 4.0; // not the console's: a long frame here would otherwise run its steps all at once
const FRAME_HZ: f64 = 60.0; // not the console's: what it does once each frame it draws, the page does 60 times a second
const CLOCK_RATE: f64 = 0.0001; // the clock gains TIMESTEP x 0.0001 a step (0x4bed0)...
const CLOCK_WRAP: f64 = 10.0; // ...and goes back to 0 past 10 (0x4b6a4)
const SMOOTHING: f64 = 0.1; // the smoothed clock moves a tenth of the way to the clock each step (0x4bce4)
const PULL: f64 = 0.02; // each free end is pulled along x by TIMESTEP x 0.02 a step (0x4bce4)
const END_Y_FREQ: f64 = 11.0; // the anchored ends swing as END Y (0.5 sin(11 (r / 19 + t)) + 0.5)...
const END_Z_FREQ: f64 = 15.0; // ...and END Z x 0.5 (cos(15 (r / 19 + t)) + 1)
const FAR_LENGTH: f64 = 2.0; // springs two points apart rest at twice LENGTH...
const FAR_TENSION: f64 = 10.0; // ...and pull ten times as hard (0x4bed0)
const SHAPE_REST: f64 = 1.3; // what the task receives has y and z scaled by 1.3 - cos((x - P) pi/2) (1 - S((x - P) / 5)),
const SHAPE_REACH: f64 = 5.0; // P being FFD PARAM 1 and S the smoothstep, and by 0.3 below P (0x4f814)
const SHAPE_BELOW: f64 = 0.3;

const LATTICE: [usize; 3] = [8, 4, 4]; // ffd_shader1's control points, at X = i/8, Y = j/4, Z = k/4 (0x493c4)
const LX: usize = 11; // and as the task receives them, each axis's ends repeated: 11 x 7 x 7 (0x47b1c)
const LYZ: usize = 7;
const LATTICE_TIME: f64 = 10.0; // _Time is ten times the lines' clock as the frame begins (0x4c4e4)
// As the clock goes back to 0 the lattice crosses over (0x47af0, 0x4a220): it is drawn at the new time and at the old
// one carried on, and ffd_alpha_blend.fpo mixes the two by the smoothstep of the old one's share, which starts at 1
// and loses 0.005 a frame.
const CROSS_STEP: f64 = 0.005;
const CELL_LIMIT: f64 = 0.999; // spline.elf keeps the normalised point inside the lattice (0x3f7fbe76)
// Not the console's: the most presses held at once (Wave::press, a poke's, which lasts about a second).
const PRESSES: usize = 16;
// The swell's (the native app's own, `Swell`): how hard its sheet pulls back to flat, per second squared; the longest
// step it is moved on by, in seconds; the height and speed under which it counts as still, and stops; and the most
// weights a frame.
const SWELL_SPRING: f32 = 6.0;
const SWELL_STEP: f64 = 1.0 / 120.0;
const SWELL_STILL: f32 = 1e-5;
const LOADS: usize = 32;

/// The camera the particles use too: eye at (0, 0, 2) looking down -z (_Modelview, _ModelviewProjection).
pub struct Camera {
    pub eye: [f64; 3],
    pub fovy: f64,
    pub near: f64,
    pub far: f64,
}
pub const CAMERA: Camera = Camera { eye: [0.0, 0.0, 2.0], fovy: 0.925025, near: 0.1, far: 1000.0 };

// The frame's sub-frames, as the native app's pokes and listening ask (main.rs): each how far the eye is drawn
// forward of CAMERA's - a bounce towards the scene - and the wave's brightness as drawn, over its setting. Only the
// drawing moves: the wave is built and the particles emitted under CAMERA, and the renderers move the eye after, the
// wave's by its clip coordinates (a move along -z is affine there) and the particles' by their view. One sub-frame of
// no move and a gain of 1, the default, leaves every frame as it was to the bit; more are each drawn and averaged, as
// a shutter open for the whole frame blurs what moves in it. Set once a frame by the main thread.
static SUBFRAMES: std::sync::Mutex<Vec<(f64, f64)>> = std::sync::Mutex::new(Vec::new());

/// The most sub-frames a frame is drawn in, for motion blur.
pub const MAX_SUBFRAMES: usize = 8;

/// How many sub-frames a frame of `dt` seconds is drawn in: with motion blur, as many as bring it to `hz`.
pub fn subframe_count(blur: bool, hz: f64, dt: f64) -> usize {
    if blur && dt > 0.0 { ((dt * hz).round() as usize).clamp(1, MAX_SUBFRAMES) } else { 1 }
}

pub fn set_subframes(subframes: &[(f64, f64)]) {
    if let Ok(mut s) = SUBFRAMES.lock() {
        s.clear();
        s.extend_from_slice(subframes);
    }
}

/// The frame's sub-frames, each its dolly and its brightness gain; one, unmoved, unless set.
pub fn subframes() -> Vec<(f64, f64)> {
    match SUBFRAMES.lock() {
        Ok(s) if !s.is_empty() => s.clone(),
        _ => vec![(0.0, 1.0)],
    }
}

/// The eye a sub-frame is drawn from: CAMERA's, moved forward by `dolly`.
pub fn view_eye(dolly: f64) -> [f64; 3] {
    let [x, y, z] = CAMERA.eye;
    [x, y, z - dolly]
}

/// The wave's clip coordinates under `dolly`: z gains the projection's p22 times it, and w loses it.
pub fn dolly_clip(dolly: f64) -> [f32; 2] {
    let p22 = (CAMERA.far + CAMERA.near) / (CAMERA.near - CAMERA.far);
    [(p22 * dolly) as f32, dolly as f32]
}

const SPANS: usize = 16; // the surface: 19 x 19 control points make 16 x 16 spans...
const SAMPLES: usize = 8; // ...each sampled 8 times along both axes, at t = j x 16/127
pub const MESH: usize = SPANS * SAMPLES;
pub const VERTICES: usize = MESH * MESH;
pub const RECORD: usize = 8; // floats per vertex, as spline.elf writes them: the position, then the normal
pub const RESTART: u16 = 0xffff;

// ---------------------------------------------------------------------------------------------------------------------
// Modelled: the lines' start. The console resets them to a state baked into its module (0x97c18), which is firmware
// data and stays out of the repository. That state is these lines, run: its anchored ends are where `step` puts them
// at a smoothed clock of 4.37234, and the time the reset hands over with it (0x4e624), 98.62, is that many seconds of
// steps at a TIMESTEP of 7.4 (inferred). This one is made the same way - a sheet at rest, settled under heavy
// damping, then run under LINE1.mnu's base values at that TIMESTEP until its smoothed clock is the console's - and
// finished as the console's is: its first and last lines averaged into one, and its mean place and velocity, over the
// 361 points, the console's.
// ---------------------------------------------------------------------------------------------------------------------
#[derive(Clone, Copy)]
struct LineParams {
    damping: f64,
    length: f64,
    tension: f64,
    timestep: f64,
    perturbation: f64,
    end_y: f64,
    end_z: f64,
}
const START: LineParams = LineParams {
    damping: 0.0001,
    length: 0.306001,
    tension: 0.25,
    timestep: 7.4,
    perturbation: 0.0998587,
    end_y: 0.4,
    end_z: 0.2,
};
const START_SETTLE_STEPS: usize = 600;
const START_SETTLE_DAMPING: f64 = 100.0; // times DAMPING
// Where the run's noise starts: of two dozen starts made this way, the one whose lines, run from the reset, come
// closest to the savestates'.
const START_NOISE: i32 = 2000006;
const START_CLOCK: f64 = 4.37234;
const START_MEAN_PLACE: [f64; 3] = [2.5976, 0.1683, 0.0947];
const START_MEAN_VELOCITY: [f64; 3] = [-0.512, -0.1, 0.198];

impl From<&WaveSettings> for LineParams {
    fn from(s: &WaveSettings) -> Self {
        LineParams {
            damping: s.damping,
            length: s.length,
            tension: s.tension,
            timestep: s.timestep,
            perturbation: s.perturbation,
            end_y: s.end_y,
            end_z: s.end_z,
        }
    }
}

/// The noise: the integer hash of a counter each point moves on by 3 (0x4ab04), in (-1, 1].
fn noise(n: i32) -> f64 {
    let x = n.wrapping_shl(13) ^ n;
    let y = x
        .wrapping_mul(x.wrapping_mul(x).wrapping_mul(15731).wrapping_add(789221))
        .wrapping_add(1376312589)
        & 0x7fffffff;
    1.0 - (y as f32) as f64 / 1073741824.0
}

/// The FFD object at +0x00: the time the lattice was last drawn at (+0xb4), the old time carried on (+0xb8) and the
/// old lattice's share (+0x14).
#[derive(Clone, Default)]
struct Ffd {
    time: f64,
    from: f64,
    share: f64,
}

#[derive(Clone)]
pub struct Lines {
    pub p: Vec<f32>,    // A3, the points
    pub prev: Vec<f32>, // A2, the points before the last step
    pub v: Vec<f32>,    // A6, their velocities
    pub clock: f64,
    pub smoothed: f64,
    pub counter: i32,
    pub acc: f64,
    ffd: Ffd,
}

impl Lines {
    fn new() -> Self {
        Lines {
            p: vec![0.0; COUNT * 4],
            prev: vec![0.0; COUNT * 4],
            v: vec![0.0; COUNT * 4],
            clock: 0.0,
            smoothed: 0.0,
            counter: 0,
            acc: 0.0,
            ffd: Ffd::default(),
        }
    }
}

/// Setting the clock (0x4b6a4) sets the lattice's time too, which starts its crossing over (0x47af0): the old time is
/// the one it was last drawn at.
fn set_clock(lines: &mut Lines, value: f64) {
    lines.clock = value;
    lines.ffd.from = lines.ffd.time;
    lines.ffd.time = value;
    lines.ffd.share = 1.0;
}

/// The lattice's frame (0x4a220): the old time moves on as far as the new one has, and while the old lattice has a
/// share, it goes into the mix through a smoothstep, then loses its step. Returns the old lattice's weight.
fn cross_frame(ffd: &mut Ffd, t: f64, dt_sec: f64) -> f64 {
    ffd.from += t - ffd.time;
    ffd.time = t;
    let a = ffd.share;
    if a <= 0.0 {
        return 0.0;
    }
    ffd.share = (a - CROSS_STEP * dt_sec.max(0.0) * FRAME_HZ).max(0.0);
    a * a * (3.0 - 2.0 * a)
}

/// Each spring pulls i towards j by its stretch, and j back.
fn spring(p: &[f32], v: &mut [f32], i: usize, j: usize, rest: f64, k: f64) {
    let dx = p[j] as f64 - p[i] as f64;
    let dy = p[j + 1] as f64 - p[i + 1] as f64;
    let dz = p[j + 2] as f64 - p[i + 2] as f64;
    let len = (dx * dx + dy * dy + dz * dz).sqrt();
    if len == 0.0 {
        return;
    }
    let f = (len - rest) * k / len;
    v[i] = (v[i] as f64 + dx * f) as f32;
    v[i + 1] = (v[i + 1] as f64 + dy * f) as f32;
    v[i + 2] = (v[i + 2] as f64 + dz * f) as f32;
    v[j] = (v[j] as f64 - dx * f) as f32;
    v[j + 1] = (v[j + 1] as f64 - dy * f) as f32;
    v[j + 2] = (v[j + 2] as f64 - dz * f) as f32;
}

/// One step (0x4bed0): springs and noise into the velocities, point by point and line by line, then the points move,
/// then the ends.
fn step(lines: &mut Lines, s: &LineParams) {
    lines.prev.copy_from_slice(&lines.p);
    let dt = s.timestep * CLOCK_RATE;
    lines.clock += dt;
    if lines.clock > CLOCK_WRAP {
        set_clock(lines, 0.0);
    }
    let near = s.length;
    let far = s.length * FAR_LENGTH;
    let k = s.tension;
    let k_far = s.tension * FAR_TENSION;
    let Lines { p, v, counter, .. } = lines;
    for r in 0..N {
        for c in 0..N {
            let i = 4 * (N * r + c);
            if c > 0 {
                spring(p, v, i, i - 4, near, k);
            }
            if c > 1 {
                spring(p, v, i, i - 8, far, k_far);
            }
            if r > 0 {
                spring(p, v, i, i - 4 * N, near, k);
            }
            if r > 1 {
                spring(p, v, i, i - 8 * N, far, k_far);
            }
            for a in 0..3 {
                *counter = counter.wrapping_add(1);
                v[i + a] = (v[i + a] as f64 + s.perturbation * noise(*counter)) as f32;
            }
        }
    }
    let damp = s.damping * s.timestep;
    for i in (0..4 * COUNT).step_by(4) {
        for a in 0..3 {
            p[i + a] = (p[i + a] as f64 + v[i + a] as f64 * dt) as f32;
            v[i + a] = (v[i + a] as f64 - v[i + a] as f64 * damp) as f32;
        }
    }
    lines.smoothed += (lines.clock - lines.smoothed) * SMOOTHING;
    let pull = s.timestep * PULL;
    let (p, v) = (&mut lines.p, &mut lines.v);
    for r in 0..N {
        let t = r as f64 / N as f64 + lines.smoothed;
        v[4 * N * r] = (v[4 * N * r] as f64 + pull) as f32;
        let e = 4 * (N * r + N - 1);
        p[e] = 0.0;
        p[e + 1] = (s.end_y * (0.5 * (END_Y_FREQ * t).sin() + 0.5)) as f32;
        p[e + 2] = (s.end_z * 0.5 * ((END_Z_FREQ * t).cos() + 1.0)) as f32;
        p[e + 3] = 1.0;
        v[e..e + 4].fill(0.0);
    }
}

fn shape(x: f64, p1: f64) -> f64 {
    if x < p1 {
        return SHAPE_BELOW;
    }
    let m = ((x - p1) / SHAPE_REACH).clamp(0.0, 1.0);
    SHAPE_REST - ((x - p1) * std::f64::consts::PI / 2.0).cos() * (1.0 - m * m * (3.0 - 2.0 * m))
}

/// What the task receives, A0 (0x4f814): the points interpolated from before the last step by what is left in the
/// accumulator, then shaped. `pressed` is the native app's own: how far a poke's presses push each point down just now
/// (`Wave::press`), before it is shaped; None, and it is the console's to the bit.
fn receive(lines: &Lines, p1: f64, pressed: Option<&[f32]>, out: &mut [f32]) {
    let (p, prev, a) = (&lines.p, &lines.prev, lines.acc);
    for i in (0..4 * COUNT).step_by(4) {
        let lerp = |k: usize| prev[i + k] as f64 + (p[i + k] as f64 - prev[i + k] as f64) * a;
        let x = lerp(0);
        let sc = shape(x, p1);
        let y = match pressed {
            Some(down) => lerp(1) - down[i / 4] as f64,
            None => lerp(1),
        };
        out[i] = x as f32;
        out[i + 1] = (y * sc) as f32;
        out[i + 2] = (lerp(2) * sc) as f32;
        out[i + 3] = 1.0;
    }
}

/// The lattice (ffd_shader1.fpo, then 0x4a848 and 0x47b1c): the program's displacement at each base point, scaled by
/// FFD SCALE1 and offset by FFD OFFSET, then laid out as the task reads it, each axis's ends repeated.
fn build_lattice(t: f64, s: &WaveSettings, ctrl: &mut [f64], out: &mut [f64]) {
    let [nx, ny, nz] = LATTICE;
    let wobble = 0.24 * ((2.0 * t).sin() + 3.0) * (-0.0001 * t).exp();
    let bump_at = 0.833333 * ((0.1 * t).sin() + 0.2);
    for k in 0..nz {
        let z = k as f64 / nz as f64;
        for j in 0..ny {
            for i in 0..nx {
                let x0 = i as f64 / nx as f64;
                let x = 1.3 * x0 * x0 + 0.2 * x0 - 0.15;
                let y = wobble * ((x0 - 0.5).tanh() + 1.0) * (7.85 * x0 - 2.5 * t - 1.25).sin()
                    + (0.25 * t).sin() / 2.0
                    + (-50.0 * (x0 - bump_at) * (x0 - bump_at)).exp()
                    + (t - 6.28 * z).sin() / 8.0;
                let c = 3 * (i + nx * (j + ny * k));
                ctrl[c] = x * s.ffd_scale1_x + s.ffd_offset_x;
                ctrl[c + 1] = y * s.ffd_scale1_y + s.ffd_offset_y;
                ctrl[c + 2] = s.ffd_offset_z; // the program writes z = 0
            }
        }
    }
    let clampi = |v: isize, hi: usize| v.clamp(0, hi as isize - 1) as usize;
    for kk in 0..LYZ {
        let k = clampi(kk as isize - 1, nz);
        for jj in 0..LYZ {
            let j = clampi(jj as isize - 1, ny);
            for ii in 0..LX {
                let i = clampi(ii as isize - 1, nx);
                let c = 3 * (i + nx * (j + ny * k));
                let o = 3 * (ii + LX * (jj + LYZ * kk));
                out[o..o + 3].copy_from_slice(&ctrl[c..c + 3]);
            }
        }
    }
}

/// The uniform cubic B-spline's four weights at t, and their derivatives.
fn basis(t: f64, out: &mut [f64]) {
    let u = 1.0 - t;
    out[0] = u * u * u / 6.0;
    out[1] = (3.0 * t * t * t - 6.0 * t * t + 4.0) / 6.0;
    out[2] = (-3.0 * t * t * t + 3.0 * t * t + 3.0 * t + 1.0) / 6.0;
    out[3] = t * t * t / 6.0;
}
fn basis_slope(t: f64, out: &mut [f64]) {
    out[0] = -(1.0 - t) * (1.0 - t) / 2.0;
    out[1] = (3.0 * t * t - 4.0 * t) / 2.0;
    out[2] = (-3.0 * t * t + 2.0 * t + 1.0) / 2.0;
    out[3] = t * t / 2.0;
}

/// FFD SCALE1, FFD OFFSET and FFD SCALE2, which the deformation reads.
#[derive(Clone, Copy, Default)]
pub struct FfdParams {
    pub scale1: [f64; 3],
    pub offset: [f64; 3],
    pub scale2: [f64; 3],
}

impl From<&WaveSettings> for FfdParams {
    fn from(s: &WaveSettings) -> Self {
        FfdParams {
            scale1: [s.ffd_scale1_x, s.ffd_scale1_y, s.ffd_scale1_z],
            offset: [s.ffd_offset_x, s.ffd_offset_y, s.ffd_offset_z],
            scale2: [s.ffd_scale2_x, s.ffd_scale2_y, s.ffd_scale2_z],
        }
    }
}

/// The deformation (FUN_00003c68) of point `n` of `src`: normalised by FFD OFFSET and FFD SCALE1, displaced by the
/// tricubic B-spline over the lattice, then scaled by FFD SCALE2. The console divides with the SPU's reciprocal
/// estimate, about 1e-4 off; that is left out.
fn deform_point(src: &[f32], n: usize, lattice: &[f64], f: &FfdParams, w: &mut [f64; 16]) -> [f32; 4] {
    let strides = [1, LX, LX * LYZ];
    let i = 4 * n;
    let mut base = 0;
    for a in 0..3 {
        let u = (src[i + a] as f64 - f.offset[a]) / f.scale1[a];
        let q = u.clamp(0.0, CELL_LIMIT) * LATTICE[a] as f64;
        let cell = q.floor();
        basis(q - cell, &mut w[4 * a..4 * a + 4]);
        w[12 + a] = u;
        base += cell as usize * strides[a];
    }
    let (mut dx, mut dy, mut dz) = (0.0, 0.0, 0.0);
    for c in 0..4 {
        for b in 0..4 {
            let wbc = w[4 + b] * w[8 + c];
            let row = 3 * (base + LX * (b + LYZ * c));
            for a in 0..4 {
                let wt = w[a] * wbc;
                let o = row + 3 * a;
                dx += wt * lattice[o];
                dy += wt * lattice[o + 1];
                dz += wt * lattice[o + 2];
            }
        }
    }
    [((w[12] + dx) * f.scale2[0]) as f32, ((w[13] + dy) * f.scale2[1]) as f32, ((w[14] + dz) * f.scale2[2]) as f32, 1.0]
}

/// The matrix the task receives (b300): the camera's projection and view, times the wave's model matrix - a turn of
/// ANG ROT degrees about (ANG X, ANG Y, ANG Z), then a move to (POS X, POS Y, POS Z). Column-major, clip = M p.
fn build_matrix(s: &WaveSettings, aspect: f64, m: &mut [f64; 16]) {
    let (mut ax, mut ay, mut az) = (s.ang_x, s.ang_y, s.ang_z);
    let mut al = (ax * ax + ay * ay + az * az).sqrt();
    if al == 0.0 {
        al = 1.0;
    }
    ax /= al;
    ay /= al;
    az /= al;
    let th = s.ang_rot * std::f64::consts::PI / 180.0;
    let (c, sn) = (th.cos(), th.sin());
    let t = 1.0 - c;
    // Model: rotation (Rodrigues), then translation. r[col][row]
    let r = [
        [t * ax * ax + c, t * ax * ay + sn * az, t * ax * az - sn * ay],
        [t * ax * ay - sn * az, t * ay * ay + c, t * ay * az + sn * ax],
        [t * ax * az + sn * ay, t * ay * az - sn * ax, t * az * az + c],
    ];
    let tx = s.pos_x - CAMERA.eye[0];
    let ty = s.pos_y - CAMERA.eye[1];
    let tz = s.pos_z - CAMERA.eye[2];
    let f = 1.0 / (CAMERA.fovy / 2.0).tan();
    let (near, far) = (CAMERA.near, CAMERA.far);
    let p00 = f / aspect;
    let p11 = f;
    let p22 = (far + near) / (near - far);
    let p23 = 2.0 * far * near / (near - far);
    for col in 0..3 {
        m[4 * col] = p00 * r[col][0];
        m[4 * col + 1] = p11 * r[col][1];
        m[4 * col + 2] = p22 * r[col][2];
        m[4 * col + 3] = -r[col][2];
    }
    m[12] = p00 * tx;
    m[13] = p11 * ty;
    m[14] = p22 * tz + p23;
    m[15] = -tz;
}

fn transform_point(m: &[f64; 16], p: [f32; 4]) -> [f32; 4] {
    let (x, y, z, w) = (p[0] as f64, p[1] as f64, p[2] as f64, p[3] as f64);
    std::array::from_fn(|r| (m[r] * x + m[4 + r] * y + m[8 + r] * z + m[12 + r] * w) as f32)
}

/// The weights at each of a span's eight samples, t = j x 16/127, and their slopes.
struct SampleBasis {
    pos: [f64; SAMPLES * 4],
    slope: [f64; SAMPLES * 4],
}

impl SampleBasis {
    fn new() -> Self {
        let mut s = SampleBasis { pos: [0.0; SAMPLES * 4], slope: [0.0; SAMPLES * 4] };
        for j in 0..SAMPLES {
            let t = (j * SPANS) as f64 / (MESH - 1) as f64;
            basis(t, &mut s.pos[4 * j..4 * j + 4]);
            basis_slope(t, &mut s.slope[4 * j..4 * j + 4]);
        }
        s
    }
}

/// The surface (FUN_000045c0): the bicubic B-spline over the 19 x 19 control points, rows the lines. Vertex ix of line
/// iy sits in span (iy / 8, ix / 8); its normal is the cross product of the slope across the lines with the slope
/// along them, per span, in clip space, with w = 0. Evaluated along the lines first, then across.
fn evaluate_surface(sb: &SampleBasis, ctrl: &[f32], row_pos: &mut [f64], row_slope: &mut [f64], mesh: &mut [f32]) {
    for r in 0..N {
        for ix in 0..MESH {
            let span = ix >> 3;
            let wb = 4 * (ix & 7);
            let (mut px, mut py, mut pz, mut pw, mut sx, mut sy, mut sz) = (0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0);
            for b in 0..4 {
                let c = 4 * (N * r + span + b);
                let (w, d) = (sb.pos[wb + b], sb.slope[wb + b]);
                let (cx, cy, cz, cw) = (ctrl[c] as f64, ctrl[c + 1] as f64, ctrl[c + 2] as f64, ctrl[c + 3] as f64);
                px += w * cx;
                py += w * cy;
                pz += w * cz;
                pw += w * cw;
                sx += d * cx;
                sy += d * cy;
                sz += d * cz;
            }
            let o = 4 * (MESH * r + ix);
            row_pos[o..o + 4].copy_from_slice(&[px, py, pz, pw]);
            row_slope[o..o + 3].copy_from_slice(&[sx, sy, sz]);
        }
    }
    for iy in 0..MESH {
        let span = iy >> 3;
        let wa = 4 * (iy & 7);
        for ix in 0..MESH {
            let (mut px, mut py, mut pz, mut pw) = (0.0, 0.0, 0.0, 0.0);
            let (mut tx, mut ty, mut tz, mut sx, mut sy, mut sz) = (0.0, 0.0, 0.0, 0.0, 0.0, 0.0);
            for a in 0..4 {
                let o = 4 * (MESH * (span + a) + ix);
                let (w, d) = (sb.pos[wa + a], sb.slope[wa + a]);
                px += w * row_pos[o];
                py += w * row_pos[o + 1];
                pz += w * row_pos[o + 2];
                pw += w * row_pos[o + 3];
                tx += d * row_pos[o];
                ty += d * row_pos[o + 1];
                tz += d * row_pos[o + 2];
                sx += w * row_slope[o];
                sy += w * row_slope[o + 1];
                sz += w * row_slope[o + 2];
            }
            let v = RECORD * (MESH * iy + ix);
            mesh[v] = px as f32;
            mesh[v + 1] = py as f32;
            mesh[v + 2] = pz as f32;
            mesh[v + 3] = pw as f32;
            mesh[v + 4] = (ty * sz - tz * sy) as f32;
            mesh[v + 5] = (tz * sx - tx * sz) as f32;
            mesh[v + 6] = (tx * sy - ty * sx) as f32;
            mesh[v + 7] = 0.0;
        }
    }
}

/// The mesh's static parts: u is the line's index over 127, v fades the mesh out towards its edges.
fn edge(i: usize) -> f64 {
    (10.0 * i.min(MESH - 1 - i) as f64 / (MESH - 1) as f64).min(1.0)
}

pub fn texcoords() -> Vec<f32> {
    let mut uv = vec![0.0f32; VERTICES * 2];
    for iy in 0..MESH {
        for ix in 0..MESH {
            let o = 2 * (MESH * iy + ix);
            uv[o] = (iy as f64 / (MESH - 1) as f64) as f32;
            uv[o + 1] = (edge(ix) * edge(iy)) as f32;
        }
    }
    uv
}

/// The index buffer draws strips between neighbouring lines, 17 columns at a time, restarting after each.
pub fn indices() -> Vec<u16> {
    let mut out = Vec::new();
    for iy in 0..MESH - 1 {
        let mut first = 0;
        while first < MESH - 1 {
            let last = (first + SPANS).min(MESH - 1);
            for ix in first..=last {
                out.push((MESH * iy + ix) as u16);
                out.push((MESH * (iy + 1) + ix) as u16);
            }
            out.push(RESTART);
            first += SPANS;
        }
    }
    out
}

/// What spline.elf is handed in a frame, kept for the frame after too: the points the task received, the lattice, the
/// FFD's scales, the matrix - and the grid it makes of them, in clip space, as far as it has been worked out. With the
/// surface built on the CPU it is all worked out; with it built on the GPU, only the points the emitter asks for.
pub struct Frame {
    pub received: Vec<f32>,
    pub lattice: Vec<f64>,
    pub ffd: FfdParams,
    pub matrix: [f64; 16],
    control: Vec<f32>,
    done: Vec<bool>,
}

impl Frame {
    fn new() -> Self {
        Frame {
            received: vec![0.0; COUNT * 4],
            lattice: vec![0.0; LX * LYZ * LYZ * 3],
            ffd: FfdParams::default(),
            matrix: [0.0; 16],
            control: vec![0.0; COUNT * 4],
            done: vec![false; COUNT],
        }
    }

    /// Control point n of the grid, deformed and transformed, worked out if it was not.
    fn control(&mut self, n: usize, w: &mut [f64; 16]) -> [f32; 4] {
        if !self.done[n] {
            let p = transform_point(&self.matrix, deform_point(&self.received, n, &self.lattice, &self.ffd, w));
            self.control[4 * n..4 * n + 4].copy_from_slice(&p);
            self.done[n] = true;
        }
        self.control[4 * n..4 * n + 4].try_into().unwrap()
    }

    /// Vertex ix of line iy of the surface, as `evaluate_surface` works it out, in the same order: along the lines
    /// first, then across.
    fn vertex(&mut self, sb: &SampleBasis, ix: usize, iy: usize, w: &mut [f64; 16]) -> [f32; 4] {
        let (span_x, wb) = (ix >> 3, 4 * (ix & 7));
        let (span_y, wa) = (iy >> 3, 4 * (iy & 7));
        let (mut px, mut py, mut pz, mut pw) = (0.0, 0.0, 0.0, 0.0);
        for a in 0..4 {
            let r = span_y + a;
            let (mut rx, mut ry, mut rz, mut rw) = (0.0, 0.0, 0.0, 0.0);
            for b in 0..4 {
                let c = self.control(N * r + span_x + b, w);
                let wt = sb.pos[wb + b];
                rx += wt * c[0] as f64;
                ry += wt * c[1] as f64;
                rz += wt * c[2] as f64;
                rw += wt * c[3] as f64;
            }
            let wt = sb.pos[wa + a];
            px += wt * rx;
            py += wt * ry;
            pz += wt * rz;
            pw += wt * rw;
        }
        [px as f32, py as f32, pz as f32, pw as f32]
    }
}

/// A press on the wave - the native app's own, a poke's (`Wave::press`): the points it reaches, each with its share
/// of it, how deep it goes at its deepest, in the lines' units, the seconds it takes to go in and to be let go, and
/// how far along it is.
struct Press {
    shares: Vec<(usize, f32)>,
    depth: f64,
    press: f64,
    release: f64,
    age: f64,
}

impl Press {
    /// How far in it is, 0 to 1: eased in over `press`, then eased back out over `release`.
    fn level(&self) -> f64 {
        let ease = |t: f64| {
            let t = t.clamp(0.0, 1.0);
            t * t * (3.0 - 2.0 * t)
        };
        if self.age < self.press {
            ease(self.age / self.press)
        } else {
            1.0 - ease((self.age - self.press) / self.release)
        }
    }
}

/// A weight on the wave for the coming frame - the native app's own (`Wave::weigh`): where it rests among the lines'
/// points (its row and its column, fractions between them), how deep it presses the wave at rest, in the lines' units,
/// and over how many points round it.
#[derive(Clone, Copy)]
struct Load {
    row: f32,
    col: f32,
    depth: f32,
    radius: f32,
}

/// The swell - the native app's own, a simulation apart from the console's lines: a sheet of heights over the lines'
/// 19 x 19 points, flat at rest, which what floats on the wave presses down where it rests (`Wave::weigh`) and which
/// carries that on as a damped wave of its own - spreading at `speed` points a second, springing back, dying away by
/// `damping` a second. It is laid over the points the task receives, as the pokes' presses are (`receive`), and the
/// lines never know of it. Still, with nothing on it, it is not run at all.
struct Swell {
    h: Vec<f32>,
    v: Vec<f32>,
    force: Vec<f32>,
    loads: Vec<Load>,
    live: bool,
}

impl Swell {
    fn new() -> Self {
        Swell { h: vec![0.0; COUNT], v: vec![0.0; COUNT], force: vec![0.0; COUNT], loads: Vec::new(), live: false }
    }

    fn clear(&mut self) {
        self.h.fill(0.0);
        self.v.fill(0.0);
        self.loads.clear();
        self.live = false;
    }

    /// Moves it on by `dt` seconds under the frame's weights, which it takes.
    fn step(&mut self, dt: f64, speed: f64, damping: f64) {
        if !self.live && self.loads.is_empty() {
            return;
        }
        let c2 = (speed * speed).max(0.0) as f32;
        let damping = damping.max(0.0) as f32;
        // Each weight's push: a bell over the points round it, as hard as holds the sheet `depth` down at rest - its
        // pull back to flat and, by the bell's own curve, its neighbours' pull on it.
        self.force.fill(0.0);
        for l in &self.loads {
            let r = l.radius.max(0.3);
            let push = (4.0 * c2 / (r * r) + SWELL_SPRING) * l.depth;
            for row in 0..N {
                for col in 0..N {
                    let d2 = ((row as f32 - l.row).powi(2) + (col as f32 - l.col).powi(2)) / (r * r);
                    if d2 < 9.0 {
                        self.force[N * row + col] += push * (-d2).exp();
                    }
                }
            }
        }
        let loaded = !self.loads.is_empty();
        self.loads.clear();
        let steps = (dt.max(0.0) / SWELL_STEP).ceil().clamp(0.0, 16.0) as usize;
        let h = if steps > 0 { (dt / steps as f64) as f32 } else { 0.0 };
        for _ in 0..steps {
            for row in 0..N {
                for col in 0..N {
                    let i = N * row + col;
                    let at = |r: usize, c: usize| self.h[N * r + c];
                    let around = at(row.saturating_sub(1), col) + at((row + 1).min(N - 1), col) + at(row, col.saturating_sub(1)) + at(row, (col + 1).min(N - 1));
                    let pull = c2 * (around - 4.0 * self.h[i]) - SWELL_SPRING * self.h[i] - damping * self.v[i] - self.force[i];
                    self.v[i] += pull * h;
                }
            }
            for i in 0..COUNT {
                self.h[i] += self.v[i] * h;
            }
        }
        self.live = loaded || self.h.iter().chain(&self.v).any(|x| x.abs() > SWELL_STILL);
        if !self.live {
            self.h.fill(0.0);
            self.v.fill(0.0);
        }
    }
}

pub struct Wave {
    lines: Lines,
    start: Lines,
    /// This frame's, and the last one's.
    pub frame: Frame,
    prev: Frame,
    deformed: Vec<f32>,
    lattice_ctrl: Vec<f64>,
    lattice_old: Vec<f64>,
    weights: [f64; 16],
    row_pos: Vec<f64>,
    row_slope: Vec<f64>,
    sample_basis: SampleBasis,
    /// The native app's pokes' presses under way (`press`), and what they come to at each point this frame.
    presses: Vec<Press>,
    pressed: Vec<f32>,
    /// The swell under what floats on the wave (`weigh`), and how fast it spreads, in the lines' points a second, and
    /// how soon it dies, a second.
    swell: Swell,
    pub swell_speed: f64,
    pub swell_damping: f64,
    /// 16384 records of 8 floats, as spline.elf writes them: position (clip space), then normal. Built only while the
    /// surface is built on the CPU.
    pub mesh: Vec<f32>,
    pub lattice_time: f64,
    pub steps: u64,
    pub frames: u64,
}

impl Wave {
    pub fn new() -> Self {
        let mut wave = Wave {
            lines: Lines::new(),
            start: make_start(),
            frame: Frame::new(),
            prev: Frame::new(),
            deformed: vec![0.0; COUNT * 4],
            lattice_ctrl: vec![0.0; LATTICE[0] * LATTICE[1] * LATTICE[2] * 3],
            lattice_old: vec![0.0; LX * LYZ * LYZ * 3],
            weights: [0.0; 16],
            row_pos: vec![0.0; N * MESH * 4],
            row_slope: vec![0.0; N * MESH * 4],
            sample_basis: SampleBasis::new(),
            presses: Vec::new(),
            pressed: vec![0.0; COUNT],
            swell: Swell::new(),
            swell_speed: 1.2,
            swell_damping: 1.5,
            mesh: vec![0.0; VERTICES * RECORD],
            lattice_time: 0.0,
            steps: 0,
            frames: 0,
        };
        wave.reset();
        wave
    }

    /// The reset (0x4e624): the points and velocities from the start, the clocks, the accumulator and the noise to 0,
    /// and the lattice's crossing over, which setting the clock starts, called off, its times at 0.
    pub fn reset(&mut self) {
        self.presses.clear();
        self.swell.clear();
        let l = &mut self.lines;
        l.p.copy_from_slice(&self.start.p);
        l.prev.copy_from_slice(&self.start.p);
        l.v.copy_from_slice(&self.start.v);
        l.clock = 0.0;
        l.smoothed = 0.0;
        l.counter = 0;
        l.acc = 0.0;
        l.ffd = Ffd::default();
    }

    /// One frame: the lines step, the lattice is drawn at the clock the frame began with - crossing over from the old
    /// one while it has a share - and the task's work follows: on the CPU, with `surface`, or left to the GPU, which
    /// builds the surface from `frame` (`gpu_wave.rs`).
    pub fn update(&mut self, settings: &WaveSettings, dt_sec: f64, aspect: f64, surface: bool) {
        std::mem::swap(&mut self.frame, &mut self.prev);
        let t = LATTICE_TIME * self.lines.clock;
        let old = cross_frame(&mut self.lines.ffd, t, dt_sec);
        self.lines.acc = (self.lines.acc + dt_sec.max(0.0) * STEP_HZ).min(crate::sim::frame_steps(MAX_STEPS_PER_FRAME) + 1.0);
        let params = LineParams::from(settings);
        while self.lines.acc > 1.0 {
            step(&mut self.lines, &params);
            self.lines.acc -= 1.0;
            self.steps += 1;
        }
        let pressed = self.settle_presses(dt_sec).then_some(&self.pressed[..]);
        let f = &mut self.frame;
        receive(&self.lines, settings.ffd_param1, pressed, &mut f.received);
        build_lattice(t, settings, &mut self.lattice_ctrl, &mut f.lattice);
        if old > 0.0 {
            build_lattice(self.lines.ffd.from, settings, &mut self.lattice_ctrl, &mut self.lattice_old);
            for (l, o) in f.lattice.iter_mut().zip(&self.lattice_old) {
                *l += (o - *l) * old;
            }
        }
        f.ffd = FfdParams::from(settings);
        build_matrix(settings, aspect, &mut f.matrix);
        if surface {
            for n in 0..COUNT {
                let p = deform_point(&f.received, n, &f.lattice, &f.ffd, &mut self.weights);
                self.deformed[4 * n..4 * n + 4].copy_from_slice(&p);
            }
            for n in 0..COUNT {
                let p = transform_point(&f.matrix, self.deformed[4 * n..4 * n + 4].try_into().unwrap());
                f.control[4 * n..4 * n + 4].copy_from_slice(&p);
            }
            f.done.fill(true);
            evaluate_surface(&self.sample_basis, &f.control, &mut self.row_pos, &mut self.row_slope, &mut self.mesh);
        } else {
            f.done.fill(false);
        }
        self.lattice_time = t;
        self.frames += 1;
    }

    /// Vertex ix of line iy of this frame's surface, in clip space: x, y, z and w, as the mesh holds them.
    pub fn vertex(&mut self, ix: usize, iy: usize) -> [f32; 4] {
        self.frame.vertex(&self.sample_basis, ix, iy, &mut self.weights)
    }

    /// A poke's press (the native app's, pokePress): a dent `depth` deep, in the lines' units, at the point nearest
    /// `at` on the screen (-1 to 1) and, falling off, over `radius` points around it, going in over `press_sec`
    /// seconds and let go over `release_sec`. It is laid over the points the task receives (`receive`), frame by
    /// frame, and never written into the lines, whose simulation runs on untouched - so what is taken from a point is
    /// given back exactly, and once the press is over the wave is as it would have been. `project` takes a vertex of
    /// the surface in clip space to the screen under the camera the scene is seen through (the 4th Wall's, if any).
    /// The surface is read at each span's first sample, where the B-spline lies nearest the span's second point:
    /// 16 x 16 vertices rather than all of them.
    pub fn press(&mut self, at: [f32; 2], depth: f64, radius: f64, press_sec: f64, release_sec: f64, project: &dyn Fn([f32; 4]) -> Option<[f32; 2]>) {
        if depth.is_nan() || depth <= 0.0 {
            return;
        }
        let mut best: Option<(f32, usize, usize)> = None;
        for iy in (0..MESH).step_by(SAMPLES) {
            for ix in (0..MESH).step_by(SAMPLES) {
                let Some(p) = project(self.vertex(ix, iy)) else { continue };
                let d = (p[0] - at[0]).powi(2) + (p[1] - at[1]).powi(2);
                if best.is_none_or(|b| d < b.0) {
                    best = Some((d, iy / SAMPLES + 1, ix / SAMPLES + 1));
                }
            }
        }
        let Some((_, r0, c0)) = best else { return };
        let reach = radius.max(1e-3);
        let mut shares = Vec::new();
        for r in 0..N {
            for c in 0..N {
                let d = ((r as f64 - r0 as f64).powi(2) + (c as f64 - c0 as f64).powi(2)).sqrt() / reach;
                if d <= 3.0 {
                    shares.push((N * r + c, (-d * d).exp() as f32));
                }
            }
        }
        if self.presses.len() == PRESSES {
            self.presses.remove(0);
        }
        self.presses.push(Press { shares, depth, press: press_sec.max(1e-3), release: release_sec.max(1e-3), age: 0.0 });
    }

    /// A weight resting on the wave through the coming frame (the native app's: what floats on it): at `row` and `col`
    /// among the lines' points (fractions between them; a vertex of the surface lies at its index over 8, plus 1),
    /// pressing the swell `depth` down at rest, in the lines' units, over `radius` points round it. Handed in again
    /// each frame while it rests there.
    pub fn weigh(&mut self, row: f32, col: f32, depth: f32, radius: f32) {
        if depth.is_finite() && row.is_finite() && col.is_finite() && depth != 0.0 && self.swell.loads.len() < LOADS {
            self.swell.loads.push(Load { row, col, depth, radius });
        }
    }

    /// Moves the presses and the swell on by `dt` seconds - the presses that are over dropped - and works out how far
    /// down they push each point: the deepest of the presses there, so that presses that overlap do not add up, and
    /// the swell besides. Whether anything pushes at all.
    fn settle_presses(&mut self, dt: f64) -> bool {
        for p in &mut self.presses {
            p.age += dt.max(0.0);
        }
        self.presses.retain(|p| p.age < p.press + p.release);
        self.swell.step(dt, self.swell_speed, self.swell_damping);
        if self.presses.is_empty() && !self.swell.live {
            return false;
        }
        self.pressed.fill(0.0);
        for p in &self.presses {
            let depth = (p.depth * p.level()) as f32;
            for &(i, share) in &p.shares {
                self.pressed[i] = self.pressed[i].max(depth * share);
            }
        }
        if self.swell.live {
            for (down, h) in self.pressed.iter_mut().zip(&self.swell.h) {
                *down -= h;
            }
        }
        true
    }

    /// The surface on a grid, every `step`-th vertex each way (and never past the last): each place in clip space,
    /// as `vertex` gives it, into `places`, and the surface's normal there, as spline.elf writes it beside a vertex
    /// (the cross product of the slope across the lines with the slope along them, in clip space), into `normals`,
    /// a row of the grid after a row. How many there are a row. Worked out as the surface itself is - along the
    /// lines first, then across - so a whole grid costs far less than its vertices asked for one by one, and the
    /// normals are the surface's own rather than read off its neighbours.
    pub fn grid(&mut self, step: usize, places: &mut Vec<[f32; 4]>, normals: &mut Vec<[f32; 3]>) -> usize {
        let step = step.max(1);
        let n = (MESH - 1) / step + 1;
        let at = |i: usize| (i * step).min(MESH - 1);
        let (sb, weights) = (&self.sample_basis, &mut self.weights);
        // Every control point, worked out if it was not: the sweep takes them all.
        for point in 0..COUNT {
            self.frame.control(point, weights);
        }
        let control = &self.frame.control[..];
        let (row_pos, row_slope) = (&mut self.row_pos, &mut self.row_slope);
        // Along the lines: each control row at the grid's columns.
        for r in 0..N {
            for i in 0..n {
                let ix = at(i);
                let (span, wb) = (ix >> 3, 4 * (ix & 7));
                let c = &control[4 * (N * r + span)..4 * (N * r + span) + 16];
                let (w, d) = (&sb.pos[wb..wb + 4], &sb.slope[wb..wb + 4]);
                let (mut p, mut s) = ([0.0f64; 4], [0.0f64; 3]);
                for b in 0..4 {
                    for k in 0..4 {
                        p[k] += w[b] * c[4 * b + k] as f64;
                    }
                    for k in 0..3 {
                        s[k] += d[b] * c[4 * b + k] as f64;
                    }
                }
                let o = 4 * (MESH * r + ix);
                row_pos[o..o + 4].copy_from_slice(&p);
                row_slope[o..o + 3].copy_from_slice(&s);
            }
        }
        // Across them: each of the grid's rows.
        places.clear();
        normals.clear();
        for j in 0..n {
            let iy = at(j);
            let (span, wa) = (iy >> 3, 4 * (iy & 7));
            for i in 0..n {
                let ix = at(i);
                let (mut p, mut t, mut s) = ([0.0f64; 4], [0.0f64; 3], [0.0f64; 3]);
                for a in 0..4 {
                    let o = 4 * (MESH * (span + a) + ix);
                    let (w, d) = (sb.pos[wa + a], sb.slope[wa + a]);
                    for k in 0..4 {
                        p[k] += w * row_pos[o + k];
                    }
                    for k in 0..3 {
                        t[k] += d * row_pos[o + k];
                        s[k] += w * row_slope[o + k];
                    }
                }
                places.push(p.map(|v| v as f32));
                normals.push([(t[1] * s[2] - t[2] * s[1]) as f32, (t[2] * s[0] - t[0] * s[2]) as f32, (t[0] * s[1] - t[1] * s[0]) as f32]);
            }
        }
        n
    }

    /// The weights at a span's eight samples, t = j x 16/127, four each, and their slopes, for the GPU's surface.
    pub fn sample_weights(&self) -> (&[f64], &[f64]) {
        (&self.sample_basis.pos, &self.sample_basis.slope)
    }

    /// The same vertex as it was the frame before.
    pub fn prev_vertex(&mut self, ix: usize, iy: usize) -> [f32; 4] {
        self.prev.vertex(&self.sample_basis, ix, iy, &mut self.weights)
    }
}

/// The start, made once: a sheet at rest, each line straight out from its anchor, settled, then run from a clock of 0
/// until its smoothed clock is the console's; its first and last lines averaged, then every point but the anchors
/// moved alike so that the mean place and velocity are the console's.
fn make_start() -> Lines {
    let mut start = Lines::new();
    for r in 0..N {
        let t = r as f64 / N as f64;
        let y = START.end_y * (0.5 * (END_Y_FREQ * t).sin() + 0.5);
        let z = START.end_z * 0.5 * ((END_Z_FREQ * t).cos() + 1.0);
        for c in 0..N {
            let i = 4 * (N * r + c);
            start.p[i] = ((N - 1 - c) as f64 * START.length) as f32;
            start.p[i + 1] = y as f32;
            start.p[i + 2] = z as f32;
            start.p[i + 3] = 1.0;
        }
    }
    let settle = LineParams { damping: START.damping * START_SETTLE_DAMPING, ..START };
    start.counter = START_NOISE;
    for _ in 0..START_SETTLE_STEPS {
        step(&mut start, &settle);
    }
    start.clock = 0.0;
    start.smoothed = 0.0;
    while start.smoothed < START_CLOCK {
        step(&mut start, &START);
    }
    let last = 4 * N * (N - 1);
    for i in 0..4 * N {
        let p = ((start.p[i] as f64 + start.p[last + i] as f64) / 2.0) as f32;
        start.p[i] = p;
        start.p[last + i] = p;
        let v = ((start.v[i] as f64 + start.v[last + i] as f64) / 2.0) as f32;
        start.v[i] = v;
        start.v[last + i] = v;
    }
    for k in 0..3 {
        let (mut p, mut v) = (0.0, 0.0);
        for i in 0..COUNT {
            p += start.p[4 * i + k] as f64;
            v += start.v[4 * i + k] as f64;
        }
        let dp = (START_MEAN_PLACE[k] * COUNT as f64 - p) / (COUNT - N) as f64;
        let dv = (START_MEAN_VELOCITY[k] * COUNT as f64 - v) / (COUNT - N) as f64;
        for r in 0..N {
            for c in 0..N - 1 {
                let o = 4 * (N * r + c) + k;
                start.p[o] = (start.p[o] as f64 + dp) as f32;
                start.v[o] = (start.v[o] as f64 + dv) as f32;
            }
        }
    }
    start
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::settings::WaveSettings;

    const DT: f64 = 1.0 / 60.0;
    const ASPECT: f64 = 16.0 / 9.0;

    fn project(v: [f32; 4]) -> Option<[f32; 2]> {
        (v[3] > 1e-4).then(|| [v[0] / v[3], v[1] / v[3]])
    }

    /// Two waves alike, run in for a second.
    fn pair(s: &WaveSettings) -> (Wave, Wave) {
        let (mut quiet, mut poked) = (Wave::new(), Wave::new());
        for _ in 0..60 {
            quiet.update(s, DT, ASPECT, true);
            poked.update(s, DT, ASPECT, true);
        }
        (quiet, poked)
    }

    /// How far down the screen the pressed wave's vertex lies below the quiet one's.
    fn dent(quiet: &mut Wave, poked: &mut Wave, (ix, iy): (usize, usize)) -> f32 {
        project(quiet.vertex(ix, iy)).unwrap()[1] - project(poked.vertex(ix, iy)).unwrap()[1]
    }

    /// A poke's press goes in gradually under the pointer, and little anywhere far from it; it comes back out
    /// gradually; the lines never know of it; and once it is over the wave is the quiet one's to the bit.
    #[test]
    fn press_goes_in_and_is_given_back() {
        let s = WaveSettings::default();
        let (mut quiet, mut poked) = pair(&s);
        let (near, far) = ((64, 64), (8, 120));
        let at = project(quiet.vertex(near.0, near.1)).unwrap();
        poked.press(at, 0.3, 1.5, 0.25, 0.75, &project);
        let mut dents = Vec::new();
        let mut elsewhere = 0.0;
        for frame in 1..=66 {
            quiet.update(&s, DT, ASPECT, true);
            poked.update(&s, DT, ASPECT, true);
            dents.push(dent(&mut quiet, &mut poked, near));
            if frame == 15 {
                elsewhere = dent(&mut quiet, &mut poked, far).abs();
            }
            assert!(quiet.lines.p == poked.lines.p && quiet.lines.v == poked.lines.v, "the lines are untouched, frame {frame}");
        }
        // A quarter of a second in, at 60 frames a second: its deepest.
        let deepest = dents[14];
        assert!(deepest > 0.02, "pressed down on the screen at its deepest: {deepest}");
        assert!(elsewhere < deepest * 0.05, "far from it the surface is as it was: {elsewhere} against {deepest}");
        assert!(dents[0] < deepest * 0.05, "it goes in gradually, not at once: {} of {deepest}", dents[0]);
        assert!(dents[..15].windows(2).all(|w| w[1] >= w[0] - 1e-6), "deeper all the way in: {:?}", &dents[..15]);
        assert!(dents[14..].windows(2).all(|w| w[1] <= w[0] + 1e-6), "and shallower all the way out: {:?}", &dents[14..]);
        let half = dents[14 + 22];
        assert!(half > deepest * 0.3 && half < deepest * 0.7, "about half way back out half way through: {half} of {deepest}");
        assert!(quiet.frame.received == poked.frame.received, "given back exactly");
        assert!(poked.presses.is_empty(), "and over");
    }

    /// The grid is the surface: its places are the vertices', and its normals the mesh's own.
    #[test]
    fn grid_is_the_surface() {
        let s = WaveSettings::default();
        let mut wave = Wave::new();
        for _ in 0..60 {
            wave.update(&s, DT, ASPECT, true);
        }
        let (mut places, mut normals) = (Vec::new(), Vec::new());
        let n = wave.grid(3, &mut places, &mut normals);
        assert_eq!((n, places.len(), normals.len()), (43, 43 * 43, 43 * 43));
        for (j, i) in [(0, 0), (5, 9), (21, 30), (42, 42), (17, 42)] {
            let (ix, iy) = ((i * 3).min(MESH - 1), (j * 3).min(MESH - 1));
            assert_eq!(places[n * j + i], wave.vertex(ix, iy), "the vertex ({ix}, {iy})");
            let v = RECORD * (MESH * iy + ix);
            assert_eq!(normals[n * j + i], [wave.mesh[v + 4], wave.mesh[v + 5], wave.mesh[v + 6]], "its normal");
        }
    }

    /// A weight resting on the wave presses its swell down under it, about as deep as asked, the lines untouched;
    /// taken off, the swell rings out and dies, and the wave is the quiet one's to the bit again.
    #[test]
    fn swell_bears_a_weight_and_dies_away() {
        let s = WaveSettings::default();
        let (mut quiet, mut loaded) = pair(&s);
        // The surface's vertex (64, 64) lies at the lines' point (9, 9).
        let near = (64, 64);
        let mut press = Wave::new();
        for _ in 0..60 {
            press.update(&s, DT, ASPECT, true);
        }
        let at = project(press.vertex(near.0, near.1)).unwrap();
        press.press(at, 0.1, 1.5, 0.25, 0.75, &project);
        for _ in 0..15 {
            press.update(&s, DT, ASPECT, true);
        }
        for frame in 0..240 {
            loaded.weigh(9.0, 9.0, 0.1, 1.5);
            quiet.update(&s, DT, ASPECT, true);
            loaded.update(&s, DT, ASPECT, true);
            assert!(quiet.lines.p == loaded.lines.p && quiet.lines.v == loaded.lines.v, "the lines are untouched, frame {frame}");
        }
        // Against a poke's press as deep and as wide at its deepest, a quarter of a second in.
        let mut still = Wave::new();
        for _ in 0..75 {
            still.update(&s, DT, ASPECT, true);
        }
        let pressed = dent(&mut still, &mut press, near);
        let borne = dent(&mut quiet, &mut loaded, near);
        assert!(borne > pressed * 0.6 && borne < pressed * 1.4, "about as deep as asked: {borne} against a press's {pressed}");
        for _ in 0..1800 {
            quiet.update(&s, DT, ASPECT, true);
            loaded.update(&s, DT, ASPECT, true);
        }
        assert!(!loaded.swell.live, "died away");
        assert!(quiet.frame.received == loaded.frame.received, "and the wave is as it would have been");
    }

    /// Presses that overlap do not add up: poked again while pressed, the wave goes no deeper than one press takes it.
    #[test]
    fn presses_do_not_add_up() {
        let s = WaveSettings::default();
        let near = (64, 64);
        let mut deepest = [0.0f32; 2];
        for (which, again) in [false, true].into_iter().enumerate() {
            let (mut quiet, mut poked) = pair(&s);
            let at = project(quiet.vertex(near.0, near.1)).unwrap();
            poked.press(at, 0.3, 1.5, 0.25, 0.75, &project);
            for frame in 1..=40 {
                if again && frame == 10 {
                    poked.press(at, 0.3, 1.5, 0.25, 0.75, &project);
                }
                quiet.update(&s, DT, ASPECT, true);
                poked.update(&s, DT, ASPECT, true);
                deepest[which] = deepest[which].max(dent(&mut quiet, &mut poked, near));
            }
        }
        assert!(deepest[1] < deepest[0] * 1.05, "no deeper for a second poke: {} against {}", deepest[1], deepest[0]);
        assert!(deepest[1] > deepest[0] * 0.95, "nor shallower: {} against {}", deepest[1], deepest[0]);
    }
}
