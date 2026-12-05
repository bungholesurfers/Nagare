//! The transcendental functions the passes run per pixel, as a GPU runs them: `pow(x, y)` as `exp2(y log2(x))`, each
//! from a short polynomial rather than the C library's exact routines, which cost ten times as much. Accurate to about
//! a ten-millionth, relatively - thousands of times finer than a step of the 8-bit screen. And rounding: on the
//! x86-64 baseline Rust's `round` and `floor` are calls into the C library, not instructions.

/// The nearest whole number (ties to even), for |x| below 2^22.
#[inline(always)]
pub fn round(x: f32) -> f32 {
    (x + 12_582_912.0) - 12_582_912.0
}

/// floor(x), for |x| below 2^31.
#[inline(always)]
pub fn floor(x: f32) -> f32 {
    let t = x as i32 as f32;
    if t > x {
        t - 1.0
    } else {
        t
    }
}

/// floor(x), for |x| below 2^22, in float operations alone - which a loop over lanes takes eight at a time, where
/// `floor`'s cast to a whole number, saturating as Rust's casts do, does not vectorize.
#[inline(always)]
pub fn floor_lanes(x: f32) -> f32 {
    let r = round(x);
    if r > x {
        r - 1.0
    } else {
        r
    }
}

/// A value of 0 to 1 as an 8-bit target holds it: clamped, and rounded to its nearest step.
#[inline(always)]
pub fn unorm8(x: f32) -> u8 {
    (x.clamp(0.0, 1.0) * 255.0 + 0.5) as u8
}

/// log2(x) for x > 0 (and -inf at 0, NaN below, as GLSL leaves them undefined): the exponent, and the mantissa's log
/// by atanh's series about the mantissa taken into [sqrt(1/2), sqrt(2)).
#[inline]
pub fn log2(x: f32) -> f32 {
    if x <= 0.0 || !x.is_finite() {
        return if x == 0.0 { f32::NEG_INFINITY } else if x == f32::INFINITY { f32::INFINITY } else { f32::NAN };
    }
    let bits = x.to_bits();
    // Below the normal range: scaled up first.
    let (bits, bias) = if bits < 0x0080_0000 { ((x * 8_388_608.0).to_bits(), 23) } else { (bits, 0) };
    let mut e = ((bits >> 23) as i32) - 127 - bias;
    let mut m = f32::from_bits((bits & 0x007f_ffff) | 0x3f80_0000);
    if m > std::f32::consts::SQRT_2 {
        m *= 0.5;
        e += 1;
    }
    let t = (m - 1.0) / (m + 1.0);
    let t2 = t * t;
    // 2 / ln 2 (t + t^3/3 + t^5/5 + t^7/7 + t^9/9)
    let s = t * (1.0 + t2 * (1.0 / 3.0 + t2 * (1.0 / 5.0 + t2 * (1.0 / 7.0 + t2 * (1.0 / 9.0)))));
    e as f32 + s * (2.0 * std::f32::consts::LOG2_E)
}

/// 2^x: the whole part into the exponent, the rest, within a half, by e^(f ln 2)'s series to its seventh power.
#[inline]
pub fn exp2(x: f32) -> f32 {
    if x.is_nan() {
        return x;
    }
    if x >= 128.0 {
        return f32::INFINITY;
    }
    if x < -126.0 {
        return 0.0;
    }
    let n = round(x);
    let f = (x - n) * std::f32::consts::LN_2;
    let p = 1.0 + f * (1.0 + f * (0.5 + f * (1.0 / 6.0 + f * (1.0 / 24.0 + f * (1.0 / 120.0 + f * (1.0 / 720.0 + f * (1.0 / 5040.0)))))));
    p * f32::from_bits(((n as i32 + 127) as u32) << 23)
}

/// e^x.
#[inline]
pub fn exp(x: f32) -> f32 {
    exp2(x * std::f32::consts::LOG2_E)
}

/// x^y as GLSL's pow: for x > 0; 0 at x = 0 for y > 0.
#[inline]
pub fn pow(x: f32, y: f32) -> f32 {
    if x <= 0.0 {
        return if x == 0.0 && y > 0.0 { 0.0 } else if x == 0.0 && y == 0.0 { 1.0 } else { f32::NAN };
    }
    exp2(y * log2(x))
}

/// `pow` across lanes, `y` the same for each: the same numbers, worked out without a branch - which the compiler takes
/// eight at a time - while every `x` is a positive normal number; otherwise a lane at a time.
#[inline(always)]
pub fn pow_lanes(x: super::Lanes, y: f32) -> super::Lanes {
    let mut normal = true;
    for &x in &x {
        // From the smallest normal number up to, not including, infinity.
        normal &= x.to_bits().wrapping_sub(0x0080_0000) < 0x7f00_0000;
    }
    if !normal {
        return x.map(|x| pow(x, y));
    }
    let mut out = [0.0f32; super::LANES];
    for l in 0..super::LANES {
        // `log2`, its normal case.
        let bits = x[l].to_bits();
        let m = f32::from_bits((bits & 0x007f_ffff) | 0x3f80_0000);
        let big = m > std::f32::consts::SQRT_2;
        let m = if big { m * 0.5 } else { m };
        let e = ((bits >> 23) as i32) - 127 + big as i32;
        let t = (m - 1.0) / (m + 1.0);
        let t2 = t * t;
        let s = t * (1.0 + t2 * (1.0 / 3.0 + t2 * (1.0 / 5.0 + t2 * (1.0 / 7.0 + t2 * (1.0 / 9.0)))));
        let z = y * (e as f32 + s * (2.0 * std::f32::consts::LOG2_E));
        // `exp2`, worked out within its range and its ends chosen after.
        let zc = z.clamp(-127.0, 128.0);
        let n = round(zc);
        let f = (zc - n) * std::f32::consts::LN_2;
        let p = 1.0 + f * (1.0 + f * (0.5 + f * (1.0 / 6.0 + f * (1.0 / 24.0 + f * (1.0 / 120.0 + f * (1.0 / 720.0 + f * (1.0 / 5040.0)))))));
        let v = p * f32::from_bits(((n as i32 + 127) as u32) << 23);
        out[l] = if z >= 128.0 { f32::INFINITY } else if z < -126.0 { 0.0 } else { v };
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pow_lanes_agrees() {
        let mut seed = 0x1234_5678u32;
        let mut next = || {
            seed ^= seed << 13;
            seed ^= seed >> 17;
            seed ^= seed << 5;
            seed
        };
        for round in 0..20_000 {
            let y = [0.4545, 2.2, 6.0, 40.0, 300.0, 1.0 / 2.2][round % 6];
            let x: super::super::Lanes = std::array::from_fn(|_| match next() % 8 {
                0 => 0.0,
                1 => f32::from_bits(next() % 0x0080_0000),
                _ => f32::from_bits(next() % 0x4000_0000 + 0x0080_0000),
            });
            let (a, b) = (pow_lanes(x, y), x.map(|x| pow(x, y)));
            for l in 0..super::super::LANES {
                assert_eq!(a[l].to_bits(), b[l].to_bits(), "pow({}, {y})", x[l]);
            }
        }
    }

    #[test]
    fn floors_agree() {
        for i in -200_000..200_000 {
            let x = i as f32 * 0.013_7;
            assert_eq!(floor_lanes(x), x.floor(), "{x}");
            assert_eq!(floor(x), x.floor(), "{x}");
        }
        for x in [0.0f32, -0.0, 0.5, -0.5, 1.0, -1.0, 4_194_303.5, -4_194_303.5] {
            assert_eq!(floor_lanes(x), x.floor(), "{x}");
        }
    }

    #[test]
    fn close_to_the_library() {
        let mut worst = 0.0f64;
        for i in 1..200_000 {
            let x = i as f32 * 0.0007;
            for y in [0.4545, 2.2, 0.8, 1.35, 7.0, 40.0] {
                let (a, b) = (pow(x, y) as f64, (x as f64).powf(y as f64));
                if b > 1e-30 && b < 1e30 {
                    worst = worst.max(((a - b) / b).abs());
                }
            }
            let (a, b) = (exp(-x * 3.0) as f64, (-(x as f64) * 3.0).exp());
            if b > 1e-30 {
                worst = worst.max(((a - b) / b).abs());
            }
        }
        // Relative, near f32's own rounding at the exponents the passes use.
        assert!(worst < 2e-5, "worst relative error {worst}");
    }
}
