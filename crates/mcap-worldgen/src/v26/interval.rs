//! Port of `net.minecraft.util.Interval`: float interval arithmetic used at compile time to
//! pick density-function samplers (min/max short-circuits, clamp elision). The choices change
//! which code path runs, so bounds must match the game exactly.

use super::jmath::{jmax, jmin};

#[derive(Copy, Clone, Debug, PartialEq)]
pub struct Interval {
    pub min: f32,
    pub max: f32,
    nai: bool,
}

pub const NAI: Interval = Interval { min: f32::NAN, max: f32::NAN, nai: true };
pub const INFINITE: Interval = Interval { min: f32::NEG_INFINITY, max: f32::INFINITY, nai: false };

impl Interval {
    pub fn of(min: f32, max: f32) -> Interval {
        // The game throws on invalid bounds; we degrade to NaI.
        if min.is_nan() || max.is_nan() || max < min {
            return NAI;
        }
        Interval { min, max, nai: false }
    }
    pub fn sym(r: f32) -> Interval {
        Interval::of(-r, r)
    }
    pub fn exact(v: f32) -> Interval {
        Interval::of(v, v)
    }
    pub fn is_nai(&self) -> bool {
        self.nai
    }
    pub fn contains(&self, v: f32) -> bool {
        v >= self.min && v <= self.max
    }

    pub fn encapsulating_list(list: &[Interval]) -> Interval {
        let mut min = f32::INFINITY;
        let mut max = f32::NEG_INFINITY;
        for i in list {
            if !i.is_nai() {
                min = jmin(i.min, min);
                max = jmax(i.max, max);
            }
        }
        if max < min { NAI } else { Interval::of(min, max) }
    }

    pub fn encapsulating2(a: f32, b: f32) -> Interval {
        if a.is_nan() && b.is_nan() {
            NAI
        } else if a.is_nan() {
            Interval::exact(b)
        } else if b.is_nan() {
            Interval::exact(a)
        } else {
            Interval::of(jmin(a, b), jmax(a, b))
        }
    }

    fn encapsulating_iv(first: Interval, second: f32) -> Interval {
        if second.is_nan() {
            first
        } else if first.is_nai() {
            Interval::exact(second)
        } else {
            Interval::of(jmin(first.min, second), jmax(first.max, second))
        }
    }

    pub fn add(l: Interval, r: Interval) -> Interval {
        let min = l.min + r.min;
        let max = l.max + r.max;
        if !min.is_nan() && !max.is_nan() { Interval::of(min, max) } else { NAI }
    }

    pub fn sub(l: Interval, r: Interval) -> Interval {
        let min = l.min - r.max;
        let max = l.max - r.min;
        if !min.is_nan() && !max.is_nan() { Interval::of(min, max) } else { NAI }
    }

    fn mul_bound(l: f32, r: f32) -> f32 {
        if l != 0.0 && r != 0.0 { l * r } else { 0.0 }
    }

    pub fn mul(l: Interval, r: Interval) -> Interval {
        if l.is_nai() || r.is_nai() {
            return NAI;
        }
        let a = Self::mul_bound(l.min, r.min);
        let b = Self::mul_bound(l.min, r.max);
        let c = Self::mul_bound(l.max, r.min);
        let d = Self::mul_bound(l.max, r.max);
        Interval::of(jmin(jmin(a, b), jmin(c, d)), jmax(jmax(a, b), jmax(c, d)))
    }

    pub fn reciprocal(i: Interval) -> Interval {
        if i.is_nai() || (i.min == 0.0 && i.max == 0.0) {
            return NAI;
        }
        if !i.contains(0.0) {
            Interval::of(1.0 / i.max, 1.0 / i.min)
        } else if i.max == 0.0 {
            Interval::of(f32::NEG_INFINITY, 1.0 / i.min)
        } else if i.min == 0.0 {
            Interval::of(1.0 / i.max, f32::INFINITY)
        } else {
            INFINITE
        }
    }

    pub fn div(l: Interval, r: Interval) -> Interval {
        Self::mul(l, Self::reciprocal(r))
    }

    pub fn min_of(l: Interval, r: Interval) -> Interval {
        if l.is_nai() || r.is_nai() { NAI } else { Interval::of(jmin(l.min, r.min), jmin(l.max, r.max)) }
    }

    pub fn max_of(l: Interval, r: Interval) -> Interval {
        if l.is_nai() || r.is_nai() { NAI } else { Interval::of(jmax(l.min, r.min), jmax(l.max, r.max)) }
    }

    pub fn clamp(i: Interval, min: f32, max: f32) -> Interval {
        if i.is_nai() {
            NAI
        } else if i.min >= max {
            Interval::of(max, max)
        } else if i.max <= min {
            Interval::of(min, min)
        } else {
            Interval::of(jmax(i.min, min), jmin(i.max, max))
        }
    }

    pub fn abs(i: Interval) -> Interval {
        if i.is_nai() {
            return NAI;
        }
        let max = jmax(i.min.abs(), i.max.abs());
        if i.contains(0.0) { Interval::of(0.0, max) } else { Interval::of(jmin(i.min.abs(), i.max.abs()), max) }
    }

    pub fn square(i: Interval) -> Interval {
        if i.is_nai() {
            return NAI;
        }
        let a = i.min * i.min;
        let b = i.max * i.max;
        let max = jmax(a, b);
        if i.contains(0.0) { Interval::of(0.0, max) } else { Interval::of(jmin(a, b), max) }
    }

    pub fn map_monotonic(i: Interval, f: impl Fn(f32) -> f32) -> Interval {
        if i.is_nai() {
            return NAI;
        }
        let a = f(i.min);
        let b = f(i.max);
        if a.is_nan() || b.is_nan() {
            return NAI;
        }
        Interval::of(jmin(a, b), jmax(a, b))
    }

    pub fn log(i: Interval) -> Interval {
        if i.max < 0.0 {
            return NAI;
        }
        let c = Self::max_of(i, Interval::exact(0.0));
        Self::map_monotonic(c, |x| (x as f64).ln() as f32)
    }

    pub fn sign(i: Interval) -> Interval {
        if i.is_nai() {
            return NAI;
        }
        if i.min == i.max {
            return Interval::exact(super::jmath::jsignum(i.min));
        }
        if i.contains(0.0) {
            if i.min == 0.0 {
                Interval::of(0.0, 1.0)
            } else if i.max == 0.0 {
                Interval::of(-1.0, 0.0)
            } else {
                Interval::of(-1.0, 1.0)
            }
        } else {
            Interval::exact(if i.min > 0.0 { 1.0 } else { -1.0 })
        }
    }

    pub fn pow(base: Interval, exp: Interval) -> Interval {
        if base.is_nai() || exp.is_nai() {
            return NAI;
        }
        if base.min == base.max {
            return Self::pow_f(base.min, exp);
        }
        let mut r = Self::encapsulating_list(&[Self::pow_f(base.min, exp), Self::pow_f(base.max, exp)]);
        if base.contains(0.0) {
            if base.max > 0.0 {
                r = Self::encapsulating_list(&[r, Self::pow_f(0.0, exp)]);
            }
            if base.min < 0.0 {
                r = Self::encapsulating_list(&[r, Self::pow_f(-0.0, exp)]);
            }
        }
        r
    }

    fn pow_f(base: f32, exp: Interval) -> Interval {
        if base.is_nan() || exp.is_nai() {
            return NAI;
        }
        if exp.min == exp.max {
            let v = (base as f64).powf(exp.min as f64) as f32;
            return if v.is_nan() { NAI } else { Interval::exact(v) };
        }
        if base == 0.0 {
            return Self::mul(Self::pow_zero_base(exp), Interval::exact(1.0f32.copysign(base)));
        }
        if base == 1.0 {
            return Interval::exact(1.0);
        }
        if base > 0.0 {
            if exp.min.is_finite() && exp.max.is_finite() {
                Self::encapsulating2((base as f64).powf(exp.min as f64) as f32, (base as f64).powf(exp.max as f64) as f32)
            } else {
                Self::pow_infinite_exponent(base, exp)
            }
        } else {
            Self::pow_negative_base(base, exp)
        }
    }

    fn pow_zero_base(exp: Interval) -> Interval {
        if exp.contains(0.0) {
            if exp.max == 0.0 {
                Interval::of(1.0, f32::INFINITY)
            } else if exp.min == 0.0 {
                Interval::of(0.0, 1.0)
            } else {
                Interval::of(0.0, f32::INFINITY)
            }
        } else if exp.max < 0.0 {
            Interval::exact(f32::INFINITY)
        } else {
            Interval::exact(0.0)
        }
    }

    fn pow_infinite_exponent(base: f32, exp: Interval) -> Interval {
        let p = |e: f32| (base as f64).powf(e as f64) as f32;
        if exp.min.is_infinite() && exp.max.is_infinite() {
            Interval::of(0.0, f32::INFINITY)
        } else if exp.min.is_infinite() {
            if base < 1.0 { Interval::of(p(exp.max), f32::INFINITY) } else { Interval::of(0.0, p(exp.max)) }
        } else if base < 1.0 {
            Interval::of(0.0, p(exp.min))
        } else {
            Interval::of(p(exp.min), f32::INFINITY)
        }
    }

    fn pow_negative_base(base: f32, exp: Interval) -> Interval {
        let p = |e: f32| (base as f64).powf(e as f64) as f32;
        let emin = (exp.min as f64).ceil() as f32;
        let emax = (exp.max as f64).floor() as f32;
        if emax < emin {
            return NAI;
        }
        let bmin = p(emin);
        let bmax = p(emax);
        let mut r = Self::encapsulating2(bmin, bmax);
        if emin.is_infinite() {
            r = Self::encapsulating_iv(r, -bmin);
        } else if emin + 1.0 < emax {
            r = Self::encapsulating_iv(r, p(emin + 1.0));
        }
        if emax.is_infinite() {
            r = Self::encapsulating_iv(r, -bmax);
        } else if emax - 1.0 > emin {
            r = Self::encapsulating_iv(r, p(emax - 1.0));
        }
        r
    }

    pub fn lerp(alpha: Interval, first: Interval, second: Interval) -> Interval {
        if alpha.is_nai() || first.is_nai() || second.is_nai() {
            return NAI;
        }
        Self::encapsulating_list(&[
            Self::lerp_f(alpha, first.min, second.min),
            Self::lerp_f(alpha, first.max, second.min),
            Self::lerp_f(alpha, first.min, second.max),
            Self::lerp_f(alpha, first.max, second.max),
        ])
    }

    fn lerp_f(alpha: Interval, first: f32, second: f32) -> Interval {
        if alpha.is_nai() || first.is_nan() || second.is_nan() {
            return NAI;
        }
        if first.is_finite() && second.is_finite() {
            let a = first + Self::mul_bound(alpha.min, second - first);
            let b = first + Self::mul_bound(alpha.max, second - first);
            Self::encapsulating2(a, b)
        } else {
            if first == second {
                return Interval::exact(first);
            }
            let a = Self::lerp_inf_bound(alpha.min, first, second);
            let b = Self::lerp_inf_bound(alpha.max, first, second);
            if a.is_nan() || b.is_nan() { NAI } else { Self::encapsulating2(a, b) }
        }
    }

    fn lerp_inf_bound(alpha: f32, first: f32, second: f32) -> f32 {
        let fp = Self::mul_bound(1.0 - alpha, first);
        let sp = Self::mul_bound(alpha, second);
        if !fp.is_infinite() || !sp.is_infinite() {
            fp + sp
        } else if alpha <= 0.0 {
            if second > first { f32::NEG_INFINITY } else { f32::INFINITY }
        } else if alpha >= 1.0 {
            if second > first { f32::INFINITY } else { f32::NEG_INFINITY }
        } else {
            f32::NAN
        }
    }
}
