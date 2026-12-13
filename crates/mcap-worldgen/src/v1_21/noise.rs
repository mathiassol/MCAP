//! Noise primitives (`ImprovedNoise`, `PerlinNoise`, `NormalNoise`, `BlendedNoise`,
//! `SimplexNoise`, `PerlinSimplexNoise`) with exact Java double semantics.

use super::mth;
use crate::rng::{AnyRandom, LegacyRandom, Random};

/// `SimplexNoise.GRADIENT` as doubles (int * double in Java converts the int exactly).
pub const GRADIENT: [[f64; 3]; 16] = [
    [1.0, 1.0, 0.0],
    [-1.0, 1.0, 0.0],
    [1.0, -1.0, 0.0],
    [-1.0, -1.0, 0.0],
    [1.0, 0.0, 1.0],
    [-1.0, 0.0, 1.0],
    [1.0, 0.0, -1.0],
    [-1.0, 0.0, -1.0],
    [0.0, 1.0, 1.0],
    [0.0, -1.0, 1.0],
    [0.0, 1.0, -1.0],
    [0.0, -1.0, -1.0],
    [1.0, 1.0, 0.0],
    [0.0, -1.0, 1.0],
    [-1.0, 1.0, 0.0],
    [0.0, -1.0, -1.0],
];

#[inline(always)]
fn grad_dot(h: i32, x: f64, y: f64, z: f64) -> f64 {
    let g = &GRADIENT[(h & 15) as usize];
    g[0] * x + g[1] * y + g[2] * z
}

#[derive(Clone)]
pub struct ImprovedNoise {
    p: [u8; 256],
    pub xo: f64,
    pub yo: f64,
    pub zo: f64,
}

impl ImprovedNoise {
    pub fn new<R: Random + ?Sized>(r: &mut R) -> Self {
        let xo = r.next_double() * 256.0;
        let yo = r.next_double() * 256.0;
        let zo = r.next_double() * 256.0;
        let mut p = [0u8; 256];
        for (i, v) in p.iter_mut().enumerate() {
            *v = i as u8;
        }
        for i in 0..256usize {
            let j = r.next_int_bound(256 - i as i32) as usize;
            p.swap(i, i + j);
        }
        ImprovedNoise { p, xo, yo, zo }
    }

    #[inline(always)]
    fn p(&self, i: i32) -> i32 {
        self.p[(i & 0xFF) as usize] as i32
    }

    #[inline]
    pub fn noise(&self, x: f64, y: f64, z: f64) -> f64 {
        let x = x + self.xo;
        let y = y + self.yo;
        let z = z + self.zo;
        let ix = mth::floor(x);
        let iy = mth::floor(y);
        let iz = mth::floor(z);
        let fx = x - ix as f64;
        let fy = y - iy as f64;
        let fz = z - iz as f64;
        self.sample_and_lerp(ix, iy, iz, fx, fy, fz, fy)
    }

    /// The deprecated 5-argument variant used by `BlendedNoise` (y "smearing").
    #[inline]
    pub fn noise_scaled(&self, x: f64, y: f64, z: f64, y_scale: f64, y_max: f64) -> f64 {
        let x = x + self.xo;
        let y = y + self.yo;
        let z = z + self.zo;
        let ix = mth::floor(x);
        let iy = mth::floor(y);
        let iz = mth::floor(z);
        let fx = x - ix as f64;
        let fy = y - iy as f64;
        let fz = z - iz as f64;
        let off = if y_scale != 0.0 {
            let t = if y_max >= 0.0 && y_max < fy { y_max } else { fy };
            mth::floor(t / y_scale + (1.0E-7f32 as f64)) as f64 * y_scale
        } else {
            0.0
        };
        self.sample_and_lerp(ix, iy, iz, fx, fy - off, fz, fy)
    }

    #[inline(always)]
    #[allow(clippy::too_many_arguments)]
    fn sample_and_lerp(&self, x: i32, y: i32, z: i32, fx: f64, fy: f64, fz: f64, fy_orig: f64) -> f64 {
        let a = self.p(x);
        let b = self.p(x.wrapping_add(1));
        let aa = self.p(a.wrapping_add(y));
        let ab = self.p(a.wrapping_add(y).wrapping_add(1));
        let ba = self.p(b.wrapping_add(y));
        let bb = self.p(b.wrapping_add(y).wrapping_add(1));
        let d0 = grad_dot(self.p(aa.wrapping_add(z)), fx, fy, fz);
        let d1 = grad_dot(self.p(ba.wrapping_add(z)), fx - 1.0, fy, fz);
        let d2 = grad_dot(self.p(ab.wrapping_add(z)), fx, fy - 1.0, fz);
        let d3 = grad_dot(self.p(bb.wrapping_add(z)), fx - 1.0, fy - 1.0, fz);
        let d4 = grad_dot(self.p(aa.wrapping_add(z).wrapping_add(1)), fx, fy, fz - 1.0);
        let d5 = grad_dot(self.p(ba.wrapping_add(z).wrapping_add(1)), fx - 1.0, fy, fz - 1.0);
        let d6 = grad_dot(self.p(ab.wrapping_add(z).wrapping_add(1)), fx, fy - 1.0, fz - 1.0);
        let d7 = grad_dot(self.p(bb.wrapping_add(z).wrapping_add(1)), fx - 1.0, fy - 1.0, fz - 1.0);
        let sx = mth::smoothstep(fx);
        let sy = mth::smoothstep(fy_orig);
        let sz = mth::smoothstep(fz);
        mth::lerp3(sx, sy, sz, d0, d1, d2, d3, d4, d5, d6, d7)
    }
}

/// `PerlinNoise.wrap`.
#[inline(always)]
pub fn wrap(v: f64) -> f64 {
    // For |v| < 2^24, lfloor(v / 2^25 + 0.5) == 0 and  - 0.0 * 2^25 == v exactly (incl. -0.0).
    if v.abs() < 16777216.0 {
        return v;
    }
    v - mth::lfloor(v / 3.3554432E7 + 0.5) as f64 * 3.3554432E7
}

#[derive(Clone)]
struct Octave {
    noise: ImprovedNoise,
    amp: f64,
    in_f: f64,
    val_f: f64,
}

#[derive(Clone)]
pub struct PerlinNoise {
    /// Index = octave - first_octave (lowest frequency first). `None` for zero amplitudes.
    levels: Vec<Option<ImprovedNoise>>,
    amplitudes: Vec<f64>,
    octs: Vec<Octave>,
    max_value: f64,
}

fn pow2(k: i32) -> f64 {
    2f64.powi(k)
}

impl PerlinNoise {
    /// `PerlinNoise.create(random, firstOctave, amplitudes)` (`use_new == true`) or the legacy
    /// sequential initialisation (`use_new == false`).
    pub fn new(random: &mut AnyRandom, first_octave: i32, amplitudes: &[f64], use_new: bool) -> Self {
        let n = amplitudes.len();
        let neg_first = -first_octave;
        let mut levels: Vec<Option<ImprovedNoise>> = vec![None; n];
        if use_new {
            let pos = random.fork_positional();
            for (i, &a) in amplitudes.iter().enumerate() {
                if a != 0.0 {
                    let oct = first_octave + i as i32;
                    let mut r = pos.from_hash_of(&format!("octave_{oct}"));
                    levels[i] = Some(ImprovedNoise::new(&mut r));
                }
            }
        } else {
            let first = ImprovedNoise::new(random);
            if neg_first >= 0 && (neg_first as usize) < n && amplitudes[neg_first as usize] != 0.0 {
                levels[neg_first as usize] = Some(first);
            }
            let mut i = neg_first - 1;
            while i >= 0 {
                if (i as usize) < n {
                    if amplitudes[i as usize] != 0.0 {
                        levels[i as usize] = Some(ImprovedNoise::new(random));
                    } else {
                        random.consume_count(262);
                    }
                } else {
                    random.consume_count(262);
                }
                i -= 1;
            }
        }
        let lowest_in = pow2(-neg_first);
        let lowest_val = pow2(n as i32 - 1) / (pow2(n as i32) - 1.0);
        let mut octs = Vec::new();
        let mut in_f = lowest_in;
        let mut val_f = lowest_val;
        let mut max_value = 0.0;
        for i in 0..n {
            if let Some(l) = &levels[i] {
                octs.push(Octave { noise: l.clone(), amp: amplitudes[i], in_f, val_f });
                max_value += amplitudes[i] * 2.0 * val_f;
            }
            in_f *= 2.0;
            val_f /= 2.0;
        }
        PerlinNoise { levels, amplitudes: amplitudes.to_vec(), octs, max_value }
    }

    /// Legacy constructor from a sorted octave set (`createLegacyForBlendedNoise`).
    pub fn legacy_from_octaves(random: &mut AnyRandom, octaves: std::ops::RangeInclusive<i32>) -> Self {
        let first = *octaves.start();
        let last = *octaves.end();
        let neg_first = -first;
        let total = (neg_first + last + 1) as usize;
        let mut amps = vec![0.0; total];
        for o in octaves {
            amps[(o + neg_first) as usize] = 1.0;
        }
        PerlinNoise::new(random, first, &amps, false)
    }

    #[inline]
    pub fn get_value(&self, x: f64, y: f64, z: f64) -> f64 {
        let mut total = 0.0;
        for o in &self.octs {
            let v = o.noise.noise(wrap(x * o.in_f), wrap(y * o.in_f), wrap(z * o.in_f));
            total += o.amp * v * o.val_f;
        }
        total
    }

    pub fn max_value(&self) -> f64 {
        self.max_value
    }

    /// `edgeValue(d)` = sum(amp * d * valueFactor_i).
    pub fn edge_value(&self, d: f64) -> f64 {
        let mut s = 0.0;
        for o in &self.octs {
            s += o.amp * d * o.val_f;
        }
        s
    }

    /// `getOctaveNoise(i)`: i = 0 is the highest-frequency (last) level.
    #[inline(always)]
    pub fn octave_noise(&self, i: usize) -> Option<&ImprovedNoise> {
        let n = self.levels.len();
        if i >= n { None } else { self.levels[n - 1 - i].as_ref() }
    }

    pub fn amplitudes(&self) -> &[f64] {
        &self.amplitudes
    }
}

#[derive(Clone)]
pub struct NormalNoise {
    first: PerlinNoise,
    second: PerlinNoise,
    value_factor: f64,
    max_value: f64,
}

impl NormalNoise {
    pub fn new(random: &mut AnyRandom, first_octave: i32, amplitudes: &[f64], use_new: bool) -> Self {
        let first = PerlinNoise::new(random, first_octave, amplitudes, use_new);
        let second = PerlinNoise::new(random, first_octave, amplitudes, use_new);
        let mut lo = i32::MAX;
        let mut hi = i32::MIN;
        for (i, &a) in amplitudes.iter().enumerate() {
            if a != 0.0 {
                lo = lo.min(i as i32);
                hi = hi.max(i as i32);
            }
        }
        let d = hi.wrapping_sub(lo);
        let expected = 0.1 * (1.0 + 1.0 / (d.wrapping_add(1)) as f64);
        let value_factor = 0.16666666666666666 / expected;
        let max_value = (first.max_value() + second.max_value()) * value_factor;
        NormalNoise { first, second, value_factor, max_value }
    }

    #[inline]
    pub fn get_value(&self, x: f64, y: f64, z: f64) -> f64 {
        let x2 = x * 1.0181268882175227;
        let y2 = y * 1.0181268882175227;
        let z2 = z * 1.0181268882175227;
        (self.first.get_value(x, y, z) + self.second.get_value(x2, y2, z2)) * self.value_factor
    }

    pub fn max_value(&self) -> f64 {
        self.max_value
    }
}

/// `old_blended_noise` (`BlendedNoise`).
#[derive(Clone)]
pub struct BlendedNoise {
    min_limit: PerlinNoise,
    max_limit: PerlinNoise,
    main: PerlinNoise,
    xz_mul: f64,
    y_mul: f64,
    xz_factor: f64,
    y_factor: f64,
    smear: f64,
    max_value: f64,
}

impl BlendedNoise {
    pub fn new(random: &mut AnyRandom, xz_scale: f64, y_scale: f64, xz_factor: f64, y_factor: f64, smear: f64) -> Self {
        let min_limit = PerlinNoise::legacy_from_octaves(random, -15..=0);
        let max_limit = PerlinNoise::legacy_from_octaves(random, -15..=0);
        let main = PerlinNoise::legacy_from_octaves(random, -7..=0);
        let xz_mul = 684.412 * xz_scale;
        let y_mul = 684.412 * y_scale;
        let max_value = min_limit.edge_value(y_mul + 2.0);
        BlendedNoise { min_limit, max_limit, main, xz_mul, y_mul, xz_factor, y_factor, smear, max_value }
    }

    pub fn max_value(&self) -> f64 {
        self.max_value
    }

    pub fn compute(&self, bx: i32, by: i32, bz: i32) -> f64 {
        let d1 = bx as f64 * self.xz_mul;
        let d2 = by as f64 * self.y_mul;
        let d3 = bz as f64 * self.xz_mul;
        let d4 = d1 / self.xz_factor;
        let d5 = d2 / self.y_factor;
        let d6 = d3 / self.xz_factor;
        let d7 = self.y_mul * self.smear;
        let d8 = d7 / self.y_factor;
        let mut min_v = 0.0;
        let mut max_v = 0.0;
        let mut main_v = 0.0;
        let mut m = 1.0;
        for i in 0..8 {
            if let Some(n) = self.main.octave_noise(i) {
                main_v += n.noise_scaled(wrap(d4 * m), wrap(d5 * m), wrap(d6 * m), d8 * m, d5 * m) / m;
            }
            m /= 2.0;
        }
        let t = (main_v / 10.0 + 1.0) / 2.0;
        let at_max = t >= 1.0;
        let at_min = t <= 0.0;
        m = 1.0;
        for i in 0..16 {
            let x = wrap(d1 * m);
            let y = wrap(d2 * m);
            let z = wrap(d3 * m);
            let ys = d7 * m;
            if !at_max {
                if let Some(n) = self.min_limit.octave_noise(i) {
                    min_v += n.noise_scaled(x, y, z, ys, d2 * m) / m;
                }
            }
            if !at_min {
                if let Some(n) = self.max_limit.octave_noise(i) {
                    max_v += n.noise_scaled(x, y, z, ys, d2 * m) / m;
                }
            }
            m /= 2.0;
        }
        mth::clamped_lerp(min_v / 512.0, max_v / 512.0, t) / 128.0
    }
}

/// 2D/3D simplex noise (`SimplexNoise`).
#[derive(Clone)]
pub struct SimplexNoise {
    p: [u8; 256],
    pub xo: f64,
    pub yo: f64,
    pub zo: f64,
}

const SQRT_3: f64 = 1.7320508075688772;

impl SimplexNoise {
    pub fn new<R: Random + ?Sized>(r: &mut R) -> Self {
        let xo = r.next_double() * 256.0;
        let yo = r.next_double() * 256.0;
        let zo = r.next_double() * 256.0;
        let mut p = [0u8; 256];
        for (i, v) in p.iter_mut().enumerate() {
            *v = i as u8;
        }
        for i in 0..256usize {
            let j = r.next_int_bound(256 - i as i32) as usize;
            p.swap(i, i + j);
        }
        SimplexNoise { p, xo, yo, zo }
    }

    #[inline(always)]
    fn p(&self, i: i32) -> i32 {
        self.p[(i & 0xFF) as usize] as i32
    }

    #[inline(always)]
    fn corner(idx: i32, x: f64, y: f64, z: f64, base: f64) -> f64 {
        let mut t = base - x * x - y * y - z * z;
        if t < 0.0 {
            0.0
        } else {
            t *= t;
            let g = &GRADIENT[idx as usize];
            t * t * (g[0] * x + g[1] * y + g[2] * z)
        }
    }

    pub fn get_value_2d(&self, x: f64, y: f64) -> f64 {
        let f2 = 0.5 * (SQRT_3 - 1.0);
        let g2 = (3.0 - SQRT_3) / 6.0;
        let s = (x + y) * f2;
        let i = mth::floor(x + s);
        let j = mth::floor(y + s);
        let t = (i.wrapping_add(j)) as f64 * g2;
        let x0 = x - (i as f64 - t);
        let y0 = y - (j as f64 - t);
        let (i1, j1) = if x0 > y0 { (1, 0) } else { (0, 1) };
        let x1 = x0 - i1 as f64 + g2;
        let y1 = y0 - j1 as f64 + g2;
        let x2 = x0 - 1.0 + 2.0 * g2;
        let y2 = y0 - 1.0 + 2.0 * g2;
        let ii = i & 0xFF;
        let jj = j & 0xFF;
        let gi0 = self.p(ii + self.p(jj)) % 12;
        let gi1 = self.p(ii + i1 + self.p(jj + j1)) % 12;
        let gi2 = self.p(ii + 1 + self.p(jj + 1)) % 12;
        let n0 = Self::corner(gi0, x0, y0, 0.0, 0.5);
        let n1 = Self::corner(gi1, x1, y1, 0.0, 0.5);
        let n2 = Self::corner(gi2, x2, y2, 0.0, 0.5);
        70.0 * (n0 + n1 + n2)
    }

    pub fn get_value_3d(&self, x: f64, y: f64, z: f64) -> f64 {
        let s = (x + y + z) * 0.3333333333333333;
        let i = mth::floor(x + s);
        let j = mth::floor(y + s);
        let k = mth::floor(z + s);
        let t = (i.wrapping_add(j).wrapping_add(k)) as f64 * 0.16666666666666666;
        let x0 = x - (i as f64 - t);
        let y0 = y - (j as f64 - t);
        let z0 = z - (k as f64 - t);
        let (i1, j1, k1, i2, j2, k2);
        if x0 >= y0 {
            if y0 >= z0 {
                (i1, j1, k1, i2, j2, k2) = (1, 0, 0, 1, 1, 0);
            } else if x0 >= z0 {
                (i1, j1, k1, i2, j2, k2) = (1, 0, 0, 1, 0, 1);
            } else {
                (i1, j1, k1, i2, j2, k2) = (0, 0, 1, 1, 0, 1);
            }
        } else if y0 < z0 {
            (i1, j1, k1, i2, j2, k2) = (0, 0, 1, 0, 1, 1);
        } else if x0 < z0 {
            (i1, j1, k1, i2, j2, k2) = (0, 1, 0, 0, 1, 1);
        } else {
            (i1, j1, k1, i2, j2, k2) = (0, 1, 0, 1, 1, 0);
        }
        let x1 = x0 - i1 as f64 + 0.16666666666666666;
        let y1 = y0 - j1 as f64 + 0.16666666666666666;
        let z1 = z0 - k1 as f64 + 0.16666666666666666;
        let x2 = x0 - i2 as f64 + 0.3333333333333333;
        let y2 = y0 - j2 as f64 + 0.3333333333333333;
        let z2 = z0 - k2 as f64 + 0.3333333333333333;
        let x3 = x0 - 1.0 + 0.5;
        let y3 = y0 - 1.0 + 0.5;
        let z3 = z0 - 1.0 + 0.5;
        let ii = i & 0xFF;
        let jj = j & 0xFF;
        let kk = k & 0xFF;
        let g0 = self.p(ii + self.p(jj + self.p(kk))) % 12;
        let g1 = self.p(ii + i1 + self.p(jj + j1 + self.p(kk + k1))) % 12;
        let g2 = self.p(ii + i2 + self.p(jj + j2 + self.p(kk + k2))) % 12;
        let g3 = self.p(ii + 1 + self.p(jj + 1 + self.p(kk + 1))) % 12;
        let n0 = Self::corner(g0, x0, y0, z0, 0.6);
        let n1 = Self::corner(g1, x1, y1, z1, 0.6);
        let n2 = Self::corner(g2, x2, y2, z2, 0.6);
        let n3 = Self::corner(g3, x3, y3, z3, 0.6);
        32.0 * (n0 + n1 + n2 + n3)
    }
}

/// `PerlinSimplexNoise` (used for biome temperature noise).
#[derive(Clone)]
pub struct PerlinSimplexNoise {
    levels: Vec<Option<SimplexNoise>>,
    highest_in: f64,
    highest_val: f64,
}

impl PerlinSimplexNoise {
    /// `new PerlinSimplexNoise(new WorldgenRandom(new LegacyRandomSource(seed)), octaves)`.
    pub fn new_legacy(seed: i64, octaves: &[i32]) -> Self {
        let mut r = LegacyRandom::new(seed);
        let mut set: Vec<i32> = octaves.to_vec();
        set.sort();
        set.dedup();
        let neg_first = -set[0];
        let last = *set.last().unwrap();
        let total = neg_first + last + 1;
        let first = SimplexNoise::new(&mut r);
        let mut levels: Vec<Option<SimplexNoise>> = vec![None; total as usize];
        let idx0 = last;
        if idx0 >= 0 && idx0 < total && set.contains(&0) {
            levels[idx0 as usize] = Some(first.clone());
        }
        for i in (idx0 + 1)..total {
            if i >= 0 && set.contains(&(idx0 - i)) {
                levels[i as usize] = Some(SimplexNoise::new(&mut r));
            } else {
                r.consume_count(262);
            }
        }
        if last > 0 {
            let s = (first.get_value_3d(first.xo, first.yo, first.zo) * 9.223372E18f32 as f64) as i64;
            let mut r2 = LegacyRandom::new(s);
            let mut i = idx0 - 1;
            while i >= 0 {
                if i < total && set.contains(&(idx0 - i)) {
                    levels[i as usize] = Some(SimplexNoise::new(&mut r2));
                } else {
                    r2.consume_count(262);
                }
                i -= 1;
            }
        }
        PerlinSimplexNoise { levels, highest_in: pow2(last), highest_val: 1.0 / (pow2(total) - 1.0) }
    }

    pub fn get_value(&self, x: f64, y: f64, use_offset: bool) -> f64 {
        let mut total = 0.0;
        let mut inf = self.highest_in;
        let mut valf = self.highest_val;
        for l in &self.levels {
            if let Some(n) = l {
                let (ox, oy) = if use_offset { (n.xo, n.yo) } else { (0.0, 0.0) };
                total += n.get_value_2d(x * inf + ox, y * inf + oy) * valf;
            }
            inf /= 2.0;
            valf *= 2.0;
        }
        total
    }
}
