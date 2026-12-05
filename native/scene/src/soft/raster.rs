//! The software renderer's rasteriser: triangles in clip space, their varyings interpolated with perspective as a GPU
//! interpolates them, onto a buffer whose rows run from the bottom up, as GL's and the Vulkan renderer's images lie.
//! Vertices snap to 1/256 of a pixel and the top-left rule decides the pixels on an edge, as GPUs do, so that a mesh's
//! shared edges neither double nor drop a pixel. The canvas is cut into bands of `BAND` rows: each triangle is binned
//! into the bands it crosses, and the bands are drawn by whichever of the pool's threads is free.

use super::{par, slots, threads, Lanes, BAND, LANES};

// Sub-pixel precision: 1/256 of a pixel, as GPUs snap to.
const SUB: i64 = 256;

/// A vertex after its vertex program: its place on the screen in sub-pixels, one over its w, and its varyings over w.
#[derive(Clone, Copy)]
pub struct Vert<const N: usize> {
    x: i64,
    y: i64,
    rw: f32,
    v: [f32; N],
    ok: bool,
}

impl<const N: usize> Default for Vert<N> {
    fn default() -> Self {
        Vert { x: 0, y: 0, rw: 0.0, v: [0.0; N], ok: false }
    }
}

impl<const N: usize> Vert<N> {
    /// A vertex at clip-space `p` on a `w` x `h` buffer with `varyings`; behind the eye (w at or below 0) it draws no
    /// triangle, as GPUs clip it (none of the scene's triangles reach that far).
    pub fn new(p: [f32; 4], varyings: [f32; N], w: usize, h: usize) -> Self {
        if p[3] <= 1e-6 || !p.iter().all(|c| c.is_finite()) {
            return Vert::default();
        }
        let rw = 1.0 / p[3];
        let sx = (p[0] * rw * 0.5 + 0.5) * w as f32;
        let sy = (p[1] * rw * 0.5 + 0.5) * h as f32;
        // Far off the screen a triangle is dropped rather than drawn with numbers that overflow.
        if sx.abs() > 1e6 || sy.abs() > 1e6 {
            return Vert::default();
        }
        Vert { x: (sx * SUB as f32).round() as i64, y: (sy * SUB as f32).round() as i64, rw, v: varyings.map(|v| v * rw), ok: true }
    }
}

/// The pixel rows from `lo` to `hi` sub-pixels whose centres lie between them: the first and the last, or None.
fn rows(lo: i64, hi: i64, h: usize) -> Option<(usize, usize)> {
    // A centre at (p + 1/2) is in when lo <= centre: p >= ceil(lo / SUB - 1/2).
    let first = (lo - SUB / 2 + SUB - 1).div_euclid(SUB).max(0);
    let last = (hi - SUB / 2).div_euclid(SUB).min(h as i64 - 1);
    (first <= last).then_some((first as usize, last as usize))
}

/// Draws `tris`, by their corners in `verts`, onto `out` (`w` x `h`, rows bottom first): `frag` is called once a pixel
/// each triangle covers, with its varyings, the pixel, and its column and row.
pub fn draw<const N: usize, T: Send, F>(verts: &[Vert<N>], tris: &[[u32; 3]], w: usize, h: usize, out: &mut [T], frag: F)
where
    F: Fn(&[f32; N], &mut T, usize, usize) + Sync,
{
    spans(verts, tris, w, h, out, |s: Span<N>, row: &mut [T]| {
        let mut e = s.e;
        for (px, x) in row.iter_mut().zip(s.first..) {
            frag(&s.varyings(e), px, x, s.y);
            for i in 0..3 {
                e[i] += s.step[i];
            }
        }
    });
}

/// `draw`, with `frag` called for up to LANES pixels of a row at once: their varyings, one array of lanes each, how
/// many of the lanes are pixels (the rest hold the first's again), the pixels, and the first's column and the row.
/// Each pixel's varyings are worked out as `draw` works them out, to the bit.
pub fn draw_lanes<const N: usize, T: Send, F>(verts: &[Vert<N>], tris: &[[u32; 3]], w: usize, h: usize, out: &mut [T], frag: F)
where
    F: Fn(&[Lanes; N], usize, &mut [T], usize, usize) + Sync,
{
    spans(verts, tris, w, h, out, |s: Span<N>, row: &mut [T]| {
        let [a, b, c] = s.corners;
        let mut e = s.e;
        for (k, part) in row.chunks_mut(LANES).enumerate() {
            // The weights, as `Span::varyings` works them out, each lane's own; the lanes past the run repeat the first.
            let (mut la, mut lb, mut lc) = ([0.0f32; LANES], [0.0f32; LANES], [0.0f32; LANES]);
            for l in 0..LANES {
                let at = if l < part.len() { e } else { s.e };
                (la[l], lb[l], lc[l]) = (at[0] as f32 * s.inv_area, at[1] as f32 * s.inv_area, at[2] as f32 * s.inv_area);
                if l < part.len() {
                    for i in 0..3 {
                        e[i] += s.step[i];
                    }
                }
            }
            let mut ww = [0.0f32; LANES];
            for l in 0..LANES {
                ww[l] = 1.0 / (la[l] * a.rw + lb[l] * b.rw + lc[l] * c.rw);
            }
            let mut v = [[0.0f32; LANES]; N];
            for i in 0..N {
                for l in 0..LANES {
                    v[i][l] = (la[l] * a.v[i] + lb[l] * b.v[i] + lc[l] * c.v[i]) * ww[l];
                }
            }
            frag(&v, part.len(), part, s.first + k * LANES, s.y);
        }
    });
}

/// Fragments waiting to be shaded together (`draw_packed`): each one's corners and weights, where it lies in the band,
/// and its column and row.
struct Packed<'v, const N: usize> {
    corners: [[&'v Vert<N>; 3]; LANES],
    weights: [[f32; 3]; LANES],
    at: [usize; LANES],
    xs: [usize; LANES],
    ys: [usize; LANES],
    n: usize,
}

impl<'v, const N: usize> Packed<'v, N> {
    /// Shades what is waiting with `frag` and lays each result on its pixel with `put`; the lanes past the last
    /// fragment repeat the first, as `draw_lanes` pads a run.
    #[inline(always)]
    fn flush<T, R: Copy, F, P>(&mut self, band: &mut [T], frag: &F, put: &P)
    where
        F: Fn(&[Lanes; N], usize, &[usize; LANES], &[usize; LANES]) -> [R; LANES],
        P: Fn(R, &mut T),
    {
        let n = self.n;
        if n == 0 {
            return;
        }
        for l in n..LANES {
            (self.corners[l], self.weights[l], self.xs[l], self.ys[l]) = (self.corners[0], self.weights[0], self.xs[0], self.ys[0]);
        }
        let mut ww = [0.0f32; LANES];
        for l in 0..LANES {
            let ([a, b, c], [la, lb, lc]) = (self.corners[l], self.weights[l]);
            ww[l] = 1.0 / (la * a.rw + lb * b.rw + lc * c.rw);
        }
        let mut v = [[0.0f32; LANES]; N];
        for i in 0..N {
            for l in 0..LANES {
                let ([a, b, c], [la, lb, lc]) = (self.corners[l], self.weights[l]);
                v[i][l] = (la * a.v[i] + lb * b.v[i] + lc * c.v[i]) * ww[l];
            }
        }
        let r = frag(&v, n, &self.xs, &self.ys);
        for l in 0..n {
            put(r[l], &mut band[self.at[l]]);
        }
        self.n = 0;
    }
}

/// `draw_lanes` for a blending whose order does not matter (the wave's, added): each band's fragments are gathered,
/// whatever run or triangle they come from, and shaded LANES at a time, so that no lane is spent on padding but at the
/// band's end. `frag` is handed their varyings - each worked out as `draw_lanes` works it out, to the bit - how many
/// lanes are fragments, and each one's column and row, and returns each lane's result, which `put` lays on its pixel.
pub fn draw_packed<const N: usize, T: Send, R: Copy, F, P>(verts: &[Vert<N>], tris: &[[u32; 3]], w: usize, h: usize, out: &mut [T], frag: F, put: P)
where
    F: Fn(&[Lanes; N], usize, &[usize; LANES], &[usize; LANES]) -> [R; LANES] + Sync,
    P: Fn(R, &mut T) + Sync,
{
    let Some(first) = verts.first() else { return };
    let init = || Packed { corners: [[first; 3]; LANES], weights: [[0.0; 3]; LANES], at: [0; LANES], xs: [0; LANES], ys: [0; LANES], n: 0 };
    banded(
        verts,
        tris,
        w,
        h,
        out,
        init,
        |q: &mut Packed<N>, s: Span<N>, band: &mut [T], at: usize, len: usize| {
            let mut e = s.e;
            for k in 0..len {
                let l = q.n;
                q.corners[l] = s.corners;
                q.weights[l] = [e[0] as f32 * s.inv_area, e[1] as f32 * s.inv_area, e[2] as f32 * s.inv_area];
                (q.at[l], q.xs[l], q.ys[l]) = (at + k, s.first + k, s.y);
                q.n += 1;
                if q.n == LANES {
                    q.flush(band, &frag, &put);
                }
                for i in 0..3 {
                    e[i] += s.step[i];
                }
            }
        },
        |q: &mut Packed<N>, band: &mut [T]| q.flush(band, &frag, &put),
    );
}

/// `draw`, with each pixel's varyings' fine derivatives besides, as a GPU's dFdx and dFdy take them: the difference
/// across the pixel's 2 x 2 quad, from its even column to the odd one and from its even row to the odd one - each
/// varying worked out there from the triangle's planes, inside it or not, as a GPU's helper pixels do.
pub fn draw_derived<const N: usize, T: Send, F>(verts: &[Vert<N>], tris: &[[u32; 3]], w: usize, h: usize, out: &mut [T], frag: F)
where
    F: Fn(&[f32; N], &[f32; N], &[f32; N], &mut T, usize, usize) + Sync,
{
    spans(verts, tris, w, h, out, |s: Span<N>, row: &mut [T]| {
        let at = |x: usize, y: usize| {
            let (dx, dy) = (x as i64 - s.first as i64, y as i64 - s.y as i64);
            s.varyings(std::array::from_fn(|i| s.e[i] + s.step[i] * dx + s.step_y[i] * dy))
        };
        for (px, x) in row.iter_mut().zip(s.first..) {
            let v = at(x, s.y);
            let (xe, ye) = (x & !1, s.y & !1);
            let (x0, x1) = (at(xe, s.y), at(xe + 1, s.y));
            let (y0, y1) = (at(x, ye), at(x, ye + 1));
            let ddx = std::array::from_fn(|i| x1[i] - x0[i]);
            let ddy = std::array::from_fn(|i| y1[i] - y0[i]);
            frag(&v, &ddx, &ddy, px, x, s.y);
        }
    });
}

/// A run of a triangle's pixels along a row: its corners, the edge functions at the first pixel and their steps along
/// the row and up a row, one over twice its area, and where it lies.
struct Span<'a, const N: usize> {
    corners: [&'a Vert<N>; 3],
    e: [i64; 3],
    step: [i64; 3],
    step_y: [i64; 3],
    inv_area: f32,
    first: usize,
    y: usize,
}

impl<const N: usize> Span<'_, N> {
    /// The varyings where the edge functions are `e`, interpolated with perspective.
    #[inline(always)]
    fn varyings(&self, e: [i64; 3]) -> [f32; N] {
        let [a, b, c] = self.corners;
        let (la, lb, lc) = (e[0] as f32 * self.inv_area, e[1] as f32 * self.inv_area, e[2] as f32 * self.inv_area);
        let ww = 1.0 / (la * a.rw + lb * b.rw + lc * c.rw);
        std::array::from_fn(|i| (la * a.v[i] + lb * b.v[i] + lc * c.v[i]) * ww)
    }
}

/// Runs `f` compiled for AVX2 where the CPU runs it (`super::avx2`), so that what is inlined into it - the rasteriser's
/// band and the fragment programs handed to it - goes eight lanes at a time; elsewhere as it is. The same numbers either
/// way: Rust never fuses a multiply and an add on its own.
#[inline(always)]
fn simd<R>(f: impl FnOnce() -> R) -> R {
    #[cfg(target_arch = "x86_64")]
    {
        #[target_feature(enable = "avx2")]
        fn avx2<R>(f: impl FnOnce() -> R) -> R {
            f()
        }
        if super::avx2() {
            // SAFETY: the CPU was asked whether it runs AVX2.
            return unsafe { avx2(f) };
        }
    }
    f()
}

/// The rasteriser: each run of pixels a triangle covers along a row, handed to `span` with the row's pixels it covers.
fn spans<const N: usize, T: Send, S>(verts: &[Vert<N>], tris: &[[u32; 3]], w: usize, h: usize, out: &mut [T], span: S)
where
    S: for<'a> Fn(Span<'a, N>, &mut [T]) + Sync,
{
    banded(verts, tris, w, h, out, || (), |_, s, band, at, len| span(s, &mut band[at..at + len]), |_, _| {});
}

/// `spans`, each band with a state of its own made by `init`: `span` is handed it, the run, the band and where in the
/// band the run starts and how long it is; `finish` is handed it and the band once the band's last run is done.
#[allow(clippy::too_many_arguments)]
fn banded<'v, const N: usize, T: Send, St, I, S, E>(verts: &'v [Vert<N>], tris: &[[u32; 3]], w: usize, h: usize, out: &mut [T], init: I, span: S, finish: E)
where
    I: Fn() -> St + Sync,
    S: Fn(&mut St, Span<'v, N>, &mut [T], usize, usize) + Sync,
    E: Fn(&mut St, &mut [T]) + Sync,
{
    if tris.is_empty() || w == 0 || h == 0 {
        return;
    }
    let nbands = h.div_ceil(BAND);
    // Each task bins a share of the triangles into bins of its own; a band then draws its triangles from them all,
    // in their order. (The scene's blending adds, so the order is the GPU's only for good measure.)
    let tasks = (threads() * 2).min(tris.len().div_ceil(256)).max(1);
    let per = tris.len().div_ceil(tasks);
    let bins: Vec<std::sync::Mutex<Vec<Vec<u32>>>> = (0..tasks).map(|_| std::sync::Mutex::new(Vec::new())).collect();
    par(tasks, &|c| {
        let mut own: Vec<Vec<u32>> = vec![Vec::new(); nbands];
        for (k, tri) in tris.iter().enumerate().take(((c + 1) * per).min(tris.len())).skip(c * per) {
            let [a, b, cc] = tri.map(|i| &verts[i as usize]);
            if !(a.ok && b.ok && cc.ok) {
                continue;
            }
            let Some((lo, hi)) = rows(a.y.min(b.y).min(cc.y), a.y.max(b.y).max(cc.y), h) else { continue };
            for bin in &mut own[lo / BAND..=hi / BAND] {
                bin.push(k as u32);
            }
        }
        *bins[c].lock().unwrap() = own;
    });
    let bins: Vec<Vec<Vec<u32>>> = bins.into_iter().map(|b| b.into_inner().unwrap()).collect();
    let bands = slots(out, BAND * w);
    par(nbands, &|k| simd(|| {
        let band = bands[k].lock().unwrap().take().unwrap();
        let mut state = init();
        let (y0, y1) = (k * BAND, (k * BAND + BAND).min(h));
        for &t in bins.iter().flat_map(|b| &b[k]) {
            let [i0, i1, i2] = tris[t as usize];
            let (mut a, mut b, c) = (&verts[i0 as usize], &verts[i1 as usize], &verts[i2 as usize]);
            // Counter-clockwise, so that the inside is where the edge functions are positive.
            let area = (b.x - a.x) * (c.y - a.y) - (b.y - a.y) * (c.x - a.x);
            if area == 0 {
                continue;
            }
            if area < 0 {
                std::mem::swap(&mut a, &mut b);
            }
            let Some((ylo, yhi)) = rows(a.y.min(b.y).min(c.y), a.y.max(b.y).max(c.y), h) else { continue };
            let (ylo, yhi) = (ylo.max(y0), yhi.min(y1 - 1));
            if ylo > yhi {
                continue;
            }
            let Some((xlo, xhi)) = rows(a.x.min(b.x).min(c.x), a.x.max(b.x).max(c.x), w) else { continue };
            // Edge functions, each against the vertex opposite the weight it gives, with the top-left rule as a bias
            // of one on the edges that are neither.
            let edge = |p: &Vert<N>, q: &Vert<N>| {
                let (dx, dy) = (q.x - p.x, q.y - p.y);
                let top_left = dy < 0 || (dy == 0 && dx > 0);
                (dx, dy, p.x, p.y, if top_left { 0 } else { -1 })
            };
            let es = [edge(b, c), edge(c, a), edge(a, b)];
            let inv_area = 1.0 / area.abs() as f32;
            for py in ylo..=yhi {
                let sy = py as i64 * SUB + SUB / 2;
                // Each edge's function at the row's first pixel, then stepped along it.
                let sx0 = xlo as i64 * SUB + SUB / 2;
                let mut e = es.map(|(dx, dy, px, py, bias)| dx * (sy - py) - dy * (sx0 - px) + bias);
                let step = es.map(|(_, dy, ..)| -dy * SUB);
                // The pixels where every edge's function is at least 0, worked out from them rather than tried one by
                // one: an edge that rises along the row lets in from where it reaches 0, one that falls up to where it
                // leaves it - in whole numbers, so the very pixels the test would pass.
                let (mut from, mut to) = (0i64, (xhi - xlo) as i64);
                for i in 0..3 {
                    let (e0, s) = (e[i], step[i]);
                    if s > 0 {
                        from = from.max((-e0).div_euclid(s) + ((-e0).rem_euclid(s) != 0) as i64);
                    } else if s < 0 {
                        to = to.min(e0.div_euclid(-s));
                    } else if e0 < 0 {
                        to = -1;
                    }
                }
                if from > to {
                    continue;
                }
                for i in 0..3 {
                    e[i] += step[i] * from;
                }
                // Every pixel of the run passes the test: `from` and `to` are where it holds, exactly.
                let (first, last) = (xlo + from as usize, xlo + to as usize);
                let step_y = es.map(|(dx, ..)| dx * SUB);
                span(&mut state, Span { corners: [a, b, c], e, step, step_y, inv_area, first, y: py }, band, (py - y0) * w + first, last - first + 1);
            }
        }
        finish(&mut state, band);
    }));
}
