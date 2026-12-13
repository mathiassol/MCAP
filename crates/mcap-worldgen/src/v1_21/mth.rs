//! Java `Mth` / `Math` semantics needed for bit-exact worldgen.
//!
//! Every function here mirrors the exact floating point operation order of the Java original;
//! do not "simplify" expressions (e.g. `a + t * (b - a)` is not the same as `a * (1 - t) + b * t`).

#[inline(always)]
pub fn floor(d: f64) -> i32 {
    let i = d as i32; // saturating like Java's (int) cast
    if d < i as f64 { i.wrapping_sub(1) } else { i }
}

#[inline(always)]
pub fn lfloor(d: f64) -> i64 {
    let i = d as i64;
    if d < i as f64 { i.wrapping_sub(1) } else { i }
}

#[inline(always)]
pub fn ceil(d: f64) -> i32 {
    let i = d as i32;
    if d > i as f64 { i.wrapping_add(1) } else { i }
}

#[inline(always)]
pub fn lerp(t: f64, a: f64, b: f64) -> f64 {
    a + t * (b - a)
}

#[inline(always)]
pub fn lerp_f(t: f32, a: f32, b: f32) -> f32 {
    a + t * (b - a)
}

#[inline(always)]
pub fn lerp2(dx: f64, dy: f64, a: f64, b: f64, c: f64, d: f64) -> f64 {
    lerp(dy, lerp(dx, a, b), lerp(dx, c, d))
}

#[inline(always)]
#[allow(clippy::too_many_arguments)]
pub fn lerp3(dx: f64, dy: f64, dz: f64, a: f64, b: f64, c: f64, d: f64, e: f64, f: f64, g: f64, h: f64) -> f64 {
    lerp(dz, lerp2(dx, dy, a, b, c, d), lerp2(dx, dy, e, f, g, h))
}

#[inline(always)]
pub fn smoothstep(d: f64) -> f64 {
    d * d * d * (d * (d * 6.0 - 15.0) + 10.0)
}

#[inline(always)]
pub fn smoothstep_derivative(d: f64) -> f64 {
    30.0 * d * d * (d - 1.0) * (d - 1.0)
}

#[inline(always)]
pub fn clamped_lerp(a: f64, b: f64, t: f64) -> f64 {
    if t < 0.0 {
        a
    } else if t > 1.0 {
        b
    } else {
        lerp(t, a, b)
    }
}

#[inline(always)]
pub fn inverse_lerp(v: f64, a: f64, b: f64) -> f64 {
    (v - a) / (b - a)
}

#[inline(always)]
pub fn clamped_map(v: f64, a: f64, b: f64, c: f64, d: f64) -> f64 {
    clamped_lerp(c, d, inverse_lerp(v, a, b))
}

#[inline(always)]
pub fn map(v: f64, a: f64, b: f64, c: f64, d: f64) -> f64 {
    lerp(inverse_lerp(v, a, b), c, d)
}

/// Java `Math.min(double, double)` (NaN-propagating, -0.0 < 0.0).
#[inline(always)]
pub fn jmin(a: f64, b: f64) -> f64 {
    if a.is_nan() {
        return a;
    }
    if a == 0.0 && b == 0.0 && b.to_bits() == (-0.0f64).to_bits() {
        return b;
    }
    if a <= b { a } else { b }
}

/// Java `Math.max(double, double)`.
#[inline(always)]
pub fn jmax(a: f64, b: f64) -> f64 {
    if a.is_nan() {
        return a;
    }
    if a == 0.0 && b == 0.0 && a.to_bits() == (-0.0f64).to_bits() {
        return b;
    }
    if a >= b { a } else { b }
}

#[inline(always)]
pub fn jminf(a: f32, b: f32) -> f32 {
    if a.is_nan() {
        return a;
    }
    if a == 0.0 && b == 0.0 && b.to_bits() == (-0.0f32).to_bits() {
        return b;
    }
    if a <= b { a } else { b }
}

#[inline(always)]
pub fn jmaxf(a: f32, b: f32) -> f32 {
    if a.is_nan() {
        return a;
    }
    if a == 0.0 && b == 0.0 && a.to_bits() == (-0.0f32).to_bits() {
        return b;
    }
    if a >= b { a } else { b }
}

/// `Mth.clamp(double, min, max)` = `v < min ? min : Math.min(v, max)`.
#[inline(always)]
pub fn clamp(v: f64, min: f64, max: f64) -> f64 {
    if v < min { min } else { jmin(v, max) }
}

#[inline(always)]
pub fn clampf(v: f32, min: f32, max: f32) -> f32 {
    if v < min { min } else { jminf(v, max) }
}

/// `Mth.binarySearch(from, to, pred)`: first index in [from,to) where pred is true, else `to`.
#[inline]
pub fn binary_search(mut from: i32, to: i32, pred: impl Fn(i32) -> bool) -> i32 {
    let mut len = to - from;
    while len > 0 {
        let half = len / 2;
        let mid = from + half;
        if pred(mid) {
            len = half;
        } else {
            from = mid + 1;
            len -= half + 1;
        }
    }
    from
}

/// `Mth.quantize(double, int)`.
#[inline]
pub fn quantize(v: f64, q: i32) -> i32 {
    floor(v / q as f64).wrapping_mul(q)
}

/// Java `Math.round(double)` -> long.
#[inline]
pub fn jround(v: f64) -> i64 {
    lfloor(v + 0.5)
}

/// Java `Math.floorDiv(int, int)`.
#[inline(always)]
pub fn floor_div(a: i32, b: i32) -> i32 {
    let q = a / b;
    if a % b != 0 && ((a < 0) != (b < 0)) { q - 1 } else { q }
}

/// Java `Math.floorMod(int, int)`.
#[inline(always)]
pub fn floor_mod(a: i32, b: i32) -> i32 {
    a - floor_div(a, b) * b
}

/// Java `Math.floorMod(long, long)` for positive divisors.
#[inline(always)]
pub fn floor_mod_l(a: i64, b: i64) -> i64 {
    a.rem_euclid(b)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn floors() {
        assert_eq!(floor(-0.5), -1);
        assert_eq!(floor(-1.0), -1);
        assert_eq!(floor(1e20), i32::MAX);
        assert_eq!(floor_div(-5, 16), -1);
        assert_eq!(floor_div(-16, 16), -1);
        assert_eq!(floor_div(-17, 16), -2);
        assert_eq!(floor_div(5, 16), 0);
        assert_eq!(floor_mod(-5, 16), 11);
        assert_eq!(jround(-2.5), -2);
        assert_eq!(jround(2.5), 3);
        assert_eq!(binary_search(0, 4, |i| 1.5 < [0.0, 1.0, 2.0, 3.0][i as usize]), 2);
    }
}
