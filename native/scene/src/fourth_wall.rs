//! The 4th Wall tab: a camera of one's own over the XMB's, and the wave's wireframe. Nothing here touches what is
//! simulated - the wave is built, the particles emitted and maru-chan placed under `wave::CAMERA`, the console's eye
//! at (0, 0, 2) with its 53° field of view - only what is drawn, as the poke's dolly moves only the drawing.
//!
//! The wave arrives in the renderers as clip coordinates, already projected by the console's camera (and the dolly's
//! move after). So another camera is one matrix on them: `View::clip_matrix` is P'V' (PV)⁻¹, the console's projection
//! and view undone and one's own applied, which the wave's vertex shaders multiply by (and skip while the camera is
//! the console's, so that the frame stays the same to the bit). The particles and the disco ball's lit wave are drawn
//! through the same camera - the particles by their own matrices, built from it - and maru-chan, which works in the
//! console's view space and projects on the CPU, takes its points into the new view (`View::to_view`) and projects
//! with the new field. The ball itself, its beams and its glints are drawn where they are on the screen, not through
//! the camera.
//!
//! The field of view also answers screens wider than 16:9, which the XMB's scene was never drawn on: at a fixed
//! vertical field the horizontal one widens with the aspect, 83° at 16:9, 99° at 21:9, until the wave's left end -
//! which the XMB never showed, and which looks nothing like what people remember - comes into the frame. Measured
//! on the mesh over a minute, its inner corner crosses the frame's edge between the aspects 2.06 and 2.3, so a 2:1
//! frame is the widest safe one: 90° across at the console's 53° vertical. `fourthWallWidestField` (90) caps the
//! horizontal field at that, narrowing the vertical one where a screen's own field would be wider: a 21:9 screen sees
//! a little more than 16:9 does, a 32:9 one no more than 2:1. It does nothing while the screen's own field is
//! narrower, so at 16:9 the frame is the console's.
//!
//! The wireframe is the wave's own mesh drawn as lines, over the frame or on its own: the grid's rows and columns,
//! and the strips' diagonals if asked, in one colour at an opacity, through the same camera.

use crate::settings::NativeSettings;
use crate::wave::{CAMERA, MESH};

/// The console's field of view in degrees, which the tab's slider rests on: at it, the console's own radians are used.
pub const CONSOLE_FOV_DEG: f64 = 53.0;

/// A camera other than the console's: its vertical field of view in radians, its eye (before the dolly), and its turn
/// to the right and its tilt up, in radians.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct View {
    pub fovy: f64,
    pub eye: [f64; 3],
    pub yaw: f64,
    pub pitch: f64,
}

/// The vertical field of view drawn at `aspect`: the tab's, narrowed where the horizontal field it would give is
/// wider than the widest allowed.
pub fn fovy(n: &NativeSettings, aspect: f64) -> f64 {
    let base = if (n.fourth_wall_fov - CONSOLE_FOV_DEG).abs() < 1e-9 { CAMERA.fovy } else { n.fourth_wall_fov.clamp(5.0, 170.0).to_radians() };
    let widest = n.fourth_wall_widest.clamp(30.0, 175.0).to_radians();
    let horizontal = 2.0 * ((base / 2.0).tan() * aspect).atan();
    if horizontal <= widest {
        base
    } else {
        2.0 * ((widest / 2.0).tan() / aspect).atan()
    }
}

/// The horizontal field of view `fovy` gives at `aspect`.
pub fn horizontal(fovy: f64, aspect: f64) -> f64 {
    2.0 * ((fovy / 2.0).tan() * aspect).atan()
}

/// The camera the tab asks for at `aspect`, or None while it is the console's exactly.
pub fn view(n: &NativeSettings, aspect: f64) -> Option<View> {
    let fovy = fovy(n, aspect);
    let offset = [n.fourth_wall_camera_x, n.fourth_wall_camera_y, n.fourth_wall_camera_z];
    let (yaw, pitch) = (n.fourth_wall_yaw.to_radians(), n.fourth_wall_pitch.to_radians());
    if fovy == CAMERA.fovy && offset == [0.0; 3] && yaw == 0.0 && pitch == 0.0 {
        return None;
    }
    let eye = [CAMERA.eye[0] + offset[0], CAMERA.eye[1] + offset[1], CAMERA.eye[2] + offset[2]];
    Some(View { fovy, eye, yaw, pitch })
}

type Mat = [f64; 16]; // column-major, m[col * 4 + row]

fn identity() -> Mat {
    let mut m = [0.0; 16];
    for i in 0..4 {
        m[i * 5] = 1.0;
    }
    m
}

fn multiply(a: &Mat, b: &Mat) -> Mat {
    let mut m = [0.0; 16];
    for col in 0..4 {
        for row in 0..4 {
            m[col * 4 + row] = (0..4).map(|k| a[k * 4 + row] * b[col * 4 + k]).sum();
        }
    }
    m
}

/// The inverse, by Gauss-Jordan elimination with partial pivoting; the identity if the matrix is singular, which a
/// projection and a view never are.
fn inverse(m: &Mat) -> Mat {
    let mut a = *m;
    let mut inv = identity();
    for c in 0..4 {
        let pivot = (c..4).max_by(|&i, &j| a[c * 4 + i].abs().partial_cmp(&a[c * 4 + j].abs()).unwrap()).unwrap();
        if a[c * 4 + pivot].abs() < 1e-300 {
            return identity();
        }
        if pivot != c {
            for col in 0..4 {
                a.swap(col * 4 + c, col * 4 + pivot);
                inv.swap(col * 4 + c, col * 4 + pivot);
            }
        }
        let d = a[c * 4 + c];
        for col in 0..4 {
            a[col * 4 + c] /= d;
            inv[col * 4 + c] /= d;
        }
        for r in 0..4 {
            if r != c {
                let f = a[c * 4 + r];
                if f != 0.0 {
                    for col in 0..4 {
                        a[col * 4 + r] -= f * a[col * 4 + c];
                        inv[col * 4 + r] -= f * inv[col * 4 + c];
                    }
                }
            }
        }
    }
    inv
}

/// A perspective projection as the console's (`wave::build_matrix`, `particles::mvp`).
fn projection(fovy: f64, aspect: f64) -> Mat {
    let f = 1.0 / (fovy / 2.0).tan();
    let (near, far) = (CAMERA.near, CAMERA.far);
    let mut p = [0.0; 16];
    p[0] = f / aspect;
    p[5] = f;
    p[10] = (far + near) / (near - far);
    p[11] = -1.0;
    p[14] = 2.0 * far * near / (near - far);
    p
}

fn translation(t: [f64; 3]) -> Mat {
    let mut m = identity();
    m[12] = t[0];
    m[13] = t[1];
    m[14] = t[2];
    m
}

impl View {
    /// The camera's axes in the world, as rows of the world-to-camera rotation: turned right by `yaw` about the
    /// vertical, then tilted up by `pitch` about its own right-hand axis.
    fn rotation(&self) -> [[f64; 3]; 3] {
        let (cy, sy) = (self.yaw.cos(), self.yaw.sin());
        let (cp, sp) = (self.pitch.cos(), self.pitch.sin());
        // Camera axes in the world: right, up, back (the camera looks down its -z): a positive yaw swings the
        // forward axis towards +x, the right, and a positive pitch raises it.
        let right = [cy, 0.0, sy];
        let back = [-sy * cp, -sp, cy * cp];
        let up = [back[1] * right[2] - back[2] * right[1], back[2] * right[0] - back[0] * right[2], back[0] * right[1] - back[1] * right[0]];
        [right, up, back]
    }

    /// The view matrix with the eye drawn forward by `dolly`, as the console's is.
    fn view_matrix(&self, dolly: f64) -> Mat {
        let r = self.rotation();
        let mut rot = identity();
        for (row, axis) in r.iter().enumerate() {
            for col in 0..3 {
                rot[col * 4 + row] = axis[col];
            }
        }
        multiply(&rot, &translation([-self.eye[0], -self.eye[1], -(self.eye[2] - dolly)]))
    }

    /// P'V' (PV)⁻¹: what takes the wave's clip coordinates, projected by the console's camera drawn forward by
    /// `dolly`, to this camera's, drawn forward by the same.
    pub fn clip_matrix(&self, aspect: f64, dolly: f64) -> [f32; 16] {
        let console = multiply(&projection(CAMERA.fovy, aspect), &translation([-CAMERA.eye[0], -CAMERA.eye[1], -(CAMERA.eye[2] - dolly)]));
        let own = multiply(&projection(self.fovy, aspect), &self.view_matrix(dolly));
        multiply(&own, &inverse(&console)).map(|v| v as f32)
    }

    /// The particles' matrices under this camera (`particles::mvp`'s under the console's): the projection times the
    /// view, the view, and the eye, all with the dolly.
    pub fn matrices(&self, aspect: f64, dolly: f64) -> ([f32; 16], [f32; 16], [f32; 3]) {
        let view = self.view_matrix(dolly);
        let mvp = multiply(&projection(self.fovy, aspect), &view);
        (mvp.map(|v| v as f32), view.map(|v| v as f32), [self.eye[0] as f32, self.eye[1] as f32, (self.eye[2] - dolly) as f32])
    }

    /// The projection's scales across and up, for a point projected by hand (`maru.rs`).
    pub fn scales(&self, aspect: f32) -> (f32, f32) {
        let p11 = 1.0 / (self.fovy as f32 * 0.5).tan();
        (p11 / aspect, p11)
    }

    /// A point in the console's view space (relative to its eye, drawn forward or not, the same as this one's) taken
    /// into this camera's.
    pub fn to_view(&self, v: [f32; 3]) -> [f32; 3] {
        let d = [v[0] - (self.eye[0] - CAMERA.eye[0]) as f32, v[1] - (self.eye[1] - CAMERA.eye[1]) as f32, v[2] - (self.eye[2] - CAMERA.eye[2]) as f32];
        let r = self.rotation().map(|axis| axis.map(|c| c as f32));
        std::array::from_fn(|i| r[i][0] * d[0] + r[i][1] * d[1] + r[i][2] * d[2])
    }
}

/// The wireframe's lines over the wave's mesh (`wave::indices`' grid, `MESH` x `MESH`), every `step`th row and
/// column (and the last of each): the grid's lines first, each following the mesh vertex by vertex, then the
/// diagonals of the cells between them; and how many indices the grid's lines take, so that the diagonals can be
/// left out. At a step of 1 the diagonals are the strips' own: each strip's triangles are (a, b, a + 1) and
/// (b, a + 1, b + 1), a on the row above and b below, so the diagonal runs from b to a + 1.
pub fn wave_edges(step: usize) -> (Vec<u16>, usize) {
    let step = step.clamp(1, MESH - 1);
    let at = |ix: usize, iy: usize| (MESH * iy + ix) as u16;
    let lines: Vec<usize> = (0..MESH).step_by(step).chain([MESH - 1]).collect::<std::collections::BTreeSet<_>>().into_iter().collect();
    let mut out = Vec::with_capacity(2 * (2 * lines.len() * (MESH - 1) + (lines.len() - 1) * (lines.len() - 1)));
    for &iy in &lines {
        for ix in 0..MESH - 1 {
            out.extend_from_slice(&[at(ix, iy), at(ix + 1, iy)]);
        }
    }
    for &ix in &lines {
        for iy in 0..MESH - 1 {
            out.extend_from_slice(&[at(ix, iy), at(ix, iy + 1)]);
        }
    }
    let grid = out.len();
    for w in lines.windows(2) {
        for c in lines.windows(2) {
            out.extend_from_slice(&[at(c[0], w[1]), at(c[1], w[0])]);
        }
    }
    (out, grid)
}

/// The most indices `wave_edges` makes: at a step of 1.
pub const WAVE_EDGES_MOST: usize = 2 * (2 * MESH * (MESH - 1) + (MESH - 1) * (MESH - 1));

/// The wireframe's colour and opacity, whether it is drawn on its own (the frame cleared first), its diagonals and
/// its line step.
pub struct Wireframe {
    pub colour: [f32; 4],
    pub solo: bool,
    pub diagonals: bool,
    pub step: usize,
}

/// What the tab asks the wireframe to be, or None while it is off.
pub fn wireframe(n: &NativeSettings) -> Option<Wireframe> {
    let mode = n.fourth_wall_wireframe.round() as i32;
    if mode == 0 {
        return None;
    }
    let a = n.fourth_wall_wire_opacity.clamp(0.0, 1.0) as f32;
    let step = (n.fourth_wall_wire_step.round() as usize).clamp(1, MESH - 1);
    Some(Wireframe { colour: [1.0, 1.0, 1.0, a], solo: mode == 2, diagonals: n.fourth_wall_wire_diagonals != 0.0, step })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn close(a: &[f32], b: &[f32], tol: f32) -> bool {
        a.iter().zip(b).all(|(x, y)| (x - y).abs() <= tol)
    }

    #[test]
    fn the_console_camera_is_the_identity() {
        let v = View { fovy: CAMERA.fovy, eye: CAMERA.eye, yaw: 0.0, pitch: 0.0 };
        let m = v.clip_matrix(16.0 / 9.0, 0.0);
        let mut id = [0.0f32; 16];
        for i in 0..4 {
            id[i * 5] = 1.0;
        }
        assert!(close(&m, &id, 1e-6), "{m:?}");
        let m = v.clip_matrix(16.0 / 9.0, 0.3);
        assert!(close(&m, &id, 1e-6), "{m:?}");
    }

    #[test]
    fn the_particles_matrices_match_the_consoles() {
        let v = View { fovy: CAMERA.fovy, eye: CAMERA.eye, yaw: 0.0, pitch: 0.0 };
        let (mvp, view, eye) = v.matrices(1.5, 0.2);
        let (mvp0, view0) = crate::particles::mvp(1.5, 0.2);
        assert!(close(&mvp, &mvp0, 1e-4), "{mvp:?} vs {mvp0:?}");
        assert!(close(&view, &view0, 1e-6));
        assert!(close(&eye, &[0.0, 0.0, 1.8], 1e-6));
    }

    #[test]
    fn a_wider_screen_is_capped_at_the_widest_field() {
        let n = NativeSettings::default();
        assert_eq!(fovy(&n, 16.0 / 9.0), CAMERA.fovy);
        assert_eq!(fovy(&n, 4.0 / 3.0), CAMERA.fovy);
        assert_eq!(fovy(&n, 2.0), CAMERA.fovy, "a 2:1 frame is just within 90 degrees");
        assert!((horizontal(CAMERA.fovy, 16.0 / 9.0).to_degrees() - 83.0).abs() < 0.2);
        let at = fovy(&n, 21.0 / 9.0);
        assert!((horizontal(at, 21.0 / 9.0).to_degrees() - 90.0).abs() < 1e-9);
        assert!(at < CAMERA.fovy && at > fovy(&n, 32.0 / 9.0));
        // A 21:9 screen sees more than a 16:9 one, not less.
        assert!(horizontal(at, 21.0 / 9.0) > horizontal(CAMERA.fovy, 16.0 / 9.0));
    }

    #[test]
    fn the_default_settings_are_the_consoles_camera() {
        let n = NativeSettings::default();
        assert!(view(&n, 16.0 / 9.0).is_none());
        // The cap acts on wide screens by default: there the field narrows, and the view is drawn.
        assert!(view(&n, 32.0 / 9.0).is_some());
    }

    #[test]
    fn yaw_turns_right_and_pitch_tilts_up() {
        let v = View { fovy: CAMERA.fovy, eye: CAMERA.eye, yaw: 0.1, pitch: 0.0 };
        // A point ahead and to the right of the console's eye ends up nearer the middle after a turn to the right.
        let p = v.to_view([0.5, 0.0, -2.0]);
        assert!(p[0] < 0.5 && p[0] > 0.0 && p[2] < -1.9, "{p:?}");
        let v = View { fovy: CAMERA.fovy, eye: CAMERA.eye, yaw: 0.0, pitch: 0.3 };
        let p = v.to_view([0.0, 0.5, -2.0]);
        assert!(p[1] < 0.5, "{p:?}");
    }

    #[test]
    fn the_edges_cover_the_grid() {
        let (edges, grid) = wave_edges(1);
        assert_eq!(grid, 2 * 2 * MESH * (MESH - 1));
        assert_eq!(edges.len(), WAVE_EDGES_MOST);
        assert!(edges.iter().all(|&i| (i as usize) < MESH * MESH));
        // Every 8th line and the last: 17 rows and 17 columns, each MESH - 1 segments, then 16 x 16 diagonals.
        let (edges, grid) = wave_edges(8);
        assert_eq!(grid, 2 * 2 * 17 * (MESH - 1));
        assert_eq!(edges.len() - grid, 2 * 16 * 16);
        assert!(edges.len() <= WAVE_EDGES_MOST);
    }
}
