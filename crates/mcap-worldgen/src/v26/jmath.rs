//! Java arithmetic semantics needed for bit-exact ports (`Math.*`, `Mth.*`).
//!
//! Rust's `f32::max`/`min` ignore NaN and treat signed zeros loosely; Java's do not, so
//! the density-function code uses these helpers wherever the game calls `Math.max` etc.

/// `(int)Math.floor(v)`: saturating, NaN -> 0. Avoids the libm `floor` call on baseline
/// x86-64 (no SSE4.1 `roundsd`) while staying exact.
#[inline(always)]
pub fn floor_f64(v: f64) -> i32 {
    let i = v as i32; // truncation toward zero, saturating, NaN -> 0
    if (i as f64) > v && i != i32::MIN { i - 1 } else { i }
}

#[inline(always)]
pub fn floor_f32(v: f32) -> i32 {
    let i = v as i32;
    if (i as f32) > v && i != i32::MIN { i - 1 } else { i }
}

#[inline]
pub fn floor_div(a: i32, b: i32) -> i32 {
    let q = a.wrapping_div(b);
    if (a % b != 0) && ((a ^ b) < 0) { q - 1 } else { q }
}

#[inline]
pub fn floor_mod(a: i32, b: i32) -> i32 {
    let m = a % b;
    if m != 0 && ((m ^ b) < 0) { m + b } else { m }
}

#[inline]
pub fn is_multiple_of(dividend: i32, divisor: i32) -> bool {
    dividend % divisor == 0
}

#[inline]
pub fn lerp(a: f32, p0: f32, p1: f32) -> f32 {
    p0 + a * (p1 - p0)
}

#[inline]
pub fn lerp_d(a: f64, p0: f64, p1: f64) -> f64 {
    p0 + a * (p1 - p0)
}

#[inline]
pub fn lerp2(a1: f32, a2: f32, x00: f32, x10: f32, x01: f32, x11: f32) -> f32 {
    lerp(a2, lerp(a1, x00, x10), lerp(a1, x01, x11))
}

#[inline]
#[allow(clippy::too_many_arguments)]
pub fn lerp3(
    a1: f32,
    a2: f32,
    a3: f32,
    x000: f32,
    x100: f32,
    x010: f32,
    x110: f32,
    x001: f32,
    x101: f32,
    x011: f32,
    x111: f32,
) -> f32 {
    lerp(a3, lerp2(a1, a2, x000, x100, x010, x110), lerp2(a1, a2, x001, x101, x011, x111))
}

#[inline]
pub fn smoothstep(x: f32) -> f32 {
    x * x * x * (x * (x * 6.0 - 15.0) + 10.0)
}

#[inline]
pub fn cube(x: f32) -> f32 {
    x * x * x
}

/// `Math.max(float, float)`.
#[inline]
pub fn jmax(a: f32, b: f32) -> f32 {
    if a.is_nan() {
        return a;
    }
    if a == 0.0 && b == 0.0 && a.to_bits() == (-0.0f32).to_bits() {
        return b;
    }
    if a >= b { a } else { b }
}

/// `Math.min(float, float)`.
#[inline]
pub fn jmin(a: f32, b: f32) -> f32 {
    if a.is_nan() {
        return a;
    }
    if a == 0.0 && b == 0.0 && b.to_bits() == (-0.0f32).to_bits() {
        return b;
    }
    if a <= b { a } else { b }
}

/// `Math.clamp(float value, float min, float max)` (Java 21).
#[inline]
pub fn jclamp(v: f32, min: f32, max: f32) -> f32 {
    jmin(max, jmax(v, min))
}

/// `Math.clamp(double value, double min, double max)`.
#[inline]
pub fn jclamp_d(v: f64, min: f64, max: f64) -> f64 {
    let a = if v.is_nan() { v } else if v >= min { v } else { min };
    if a.is_nan() { a } else if a <= max { a } else { max }
}

/// `Math.round(float)` -> int.
#[inline]
pub fn jround_f32(x: f32) -> i32 {
    if x.is_nan() {
        return 0;
    }
    // x + 0.5 is exact in double for every float.
    (x as f64 + 0.5).floor() as i32
}

/// `Math.signum(float)`.
#[inline]
pub fn jsignum(x: f32) -> f32 {
    if x == 0.0 || x.is_nan() { x } else if x > 0.0 { 1.0 } else { -1.0 }
}

/// `Mth.map(double)` = lerp(inverseLerp(v, fromMin, fromMax), toMin, toMax).
#[inline]
pub fn map_d(v: f64, from_min: f64, from_max: f64, to_min: f64, to_max: f64) -> f64 {
    lerp_d((v - from_min) / (from_max - from_min), to_min, to_max)
}

#[inline]
pub fn clamped_map_d(v: f64, from_min: f64, from_max: f64, to_min: f64, to_max: f64) -> f64 {
    let f = (v - from_min) / (from_max - from_min);
    if f < 0.0 {
        to_min
    } else if f > 1.0 {
        to_max
    } else {
        lerp_d(f, to_min, to_max)
    }
}

/// Java's `DoubleStream.sum()` (Kahan-compensated summation as implemented by the JDK).
pub fn java_double_stream_sum(values: impl IntoIterator<Item = f64>) -> f64 {
    let mut sum = 0.0f64;
    let mut comp = 0.0f64;
    let mut simple = 0.0f64;
    for v in values {
        let tmp = v - comp;
        let velvel = sum + tmp;
        comp = (velvel - sum) - tmp;
        sum = velvel;
        simple += v;
    }
    let tmp = sum - comp;
    if tmp.is_nan() && simple.is_infinite() { simple } else { tmp }
}

/// `BlockPos.asLong` packing (used for cache keys / aquifer locations).
#[inline]
pub fn block_pos_as_long(x: i32, y: i32, z: i32) -> i64 {
    ((x as i64 & 0x3FF_FFFF) << 38) | ((z as i64 & 0x3FF_FFFF) << 12) | (y as i64 & 0xFFF)
}

#[inline]
pub fn block_pos_x(l: i64) -> i32 {
    (l >> 38) as i32
}
#[inline]
pub fn block_pos_y(l: i64) -> i32 {
    ((l << 52) >> 52) as i32
}
#[inline]
pub fn block_pos_z(l: i64) -> i32 {
    ((l << 26) >> 38) as i32
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn divs() {
        assert_eq!(floor_div(-1, 4), -1);
        assert_eq!(floor_div(-4, 4), -1);
        assert_eq!(floor_div(-5, 4), -2);
        assert_eq!(floor_mod(-1, 4), 3);
        assert_eq!(floor_mod(5, 4), 1);
        assert_eq!(jround_f32(-0.5), 0);
        assert_eq!(jround_f32(0.49999997), 0);
        assert_eq!(jround_f32(2.5), 3);
        let l = block_pos_as_long(-5, -60, 123456);
        assert_eq!((block_pos_x(l), block_pos_y(l), block_pos_z(l)), (-5, -60, 123456));
    }
}
