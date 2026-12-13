//! 26.x float noise: `GradientNoise`, `PerlinNoise`, `SmearedPerlinNoise`, `SimplexNoise`,
//! `NoiseStack` and `NormalNoise` (new parameter format). Both the scalar `get` and the
//! vectorised `addToVolume` paths are ported; they differ in coordinate rounding.

use super::interval::Interval;
use super::jmath::{floor_f64, java_double_stream_sum, lerp3, smoothstep};
use super::volume::Vol;
use crate::rng::{AnyPositional, AnyRandom, Random};
use serde_json::Value;

const GRAD: [[i32; 3]; 16] = [
    [1, 1, 0],
    [-1, 1, 0],
    [1, -1, 0],
    [-1, -1, 0],
    [1, 0, 1],
    [-1, 0, 1],
    [1, 0, -1],
    [-1, 0, -1],
    [0, 1, 1],
    [0, -1, 1],
    [0, 1, -1],
    [0, -1, -1],
    [1, 1, 0],
    [0, -1, 1],
    [-1, 1, 0],
    [0, -1, -1],
];

/// Debug counters: [volume perlin points, scalar perlin calls].
pub static PCOUNT: [std::sync::atomic::AtomicU64; 2] = [const { std::sync::atomic::AtomicU64::new(0) }; 2];

const HALF_ROUND_OFF: f64 = 16777215.999999998; // Math.nextDown(1.6777216E7)

#[inline]
fn wrap(x: f64) -> f64 {
    if x >= -HALF_ROUND_OFF && x < HALF_ROUND_OFF { x } else { x - (x / 3.3554432E7 + 0.5).floor() * 3.3554432E7 }
}

#[inline]
fn grad_dot(hash: i32, x: f32, y: f32, z: f32) -> f32 {
    let g = &GRAD[(hash & 15) as usize];
    g[0] as f32 * x + g[1] as f32 * y + g[2] as f32 * z
}

#[inline]
fn dot_xz(g: &[i32; 3], x: f32, z: f32) -> f32 {
    g[0] as f32 * x + g[2] as f32 * z
}

/// Shared state of every gradient noise: permutation table + offsets.
#[derive(Clone, Debug)]
pub struct Gradient {
    perms: [u8; 256],
    pub ox: f64,
    pub oy: f64,
    pub oz: f64,
}

impl Gradient {
    pub fn new(r: &mut impl Random, scale: f64) -> Gradient {
        let ox = r.next_double() * scale;
        let oy = r.next_double() * scale;
        let oz = r.next_double() * scale;
        let mut perms = [0u8; 256];
        for (i, p) in perms.iter_mut().enumerate() {
            *p = i as u8;
        }
        for i in 0..256usize {
            let off = r.next_int_bound(256 - i as i32) as usize;
            perms.swap(i, off + i);
        }
        Gradient { perms, ox, oy, oz }
    }
    #[inline]
    fn p(&self, x: i32) -> i32 {
        self.perms[(x & 0xFF) as usize] as i32
    }
    #[inline]
    fn grad(&self, x: i32) -> &'static [i32; 3] {
        &GRAD[(self.p(x) & 15) as usize]
    }

    #[allow(clippy::too_many_arguments)]
    #[inline]
    fn sample_and_lerp(&self, x: i32, y: i32, z: i32, rx: f32, ry: f32, rz: f32, ory: f32) -> f32 {
        let x0 = self.p(x);
        let x1 = self.p(x + 1);
        let xy00 = self.p(x0 + y);
        let xy01 = self.p(x0 + y + 1);
        let xy10 = self.p(x1 + y);
        let xy11 = self.p(x1 + y + 1);
        let d000 = grad_dot(self.p(xy00 + z), rx, ry, rz);
        let d100 = grad_dot(self.p(xy10 + z), rx - 1.0, ry, rz);
        let d010 = grad_dot(self.p(xy01 + z), rx, ry - 1.0, rz);
        let d110 = grad_dot(self.p(xy11 + z), rx - 1.0, ry - 1.0, rz);
        let d001 = grad_dot(self.p(xy00 + z + 1), rx, ry, rz - 1.0);
        let d101 = grad_dot(self.p(xy10 + z + 1), rx - 1.0, ry, rz - 1.0);
        let d011 = grad_dot(self.p(xy01 + z + 1), rx, ry - 1.0, rz - 1.0);
        let d111 = grad_dot(self.p(xy11 + z + 1), rx - 1.0, ry - 1.0, rz - 1.0);
        let xa = smoothstep(rx);
        let ya = smoothstep(ory);
        let za = smoothstep(rz);
        lerp3(xa, ya, za, d000, d100, d010, d110, d001, d101, d011, d111)
    }

    /// Perlin `get(x, y, z)`.
    #[inline]
    pub fn perlin(&self, x: f64, y: f64, z: f64) -> f32 {
        let x = wrap(x) + self.ox;
        let y = wrap(y) + self.oy;
        let z = wrap(z) + self.oz;
        let fx = floor_f64(x);
        let fy = floor_f64(y);
        let fz = floor_f64(z);
        let rx = (x - fx as f64) as f32;
        let ry = (y - fy as f64) as f32;
        let rz = (z - fz as f64) as f32;
        self.sample_and_lerp(fx, fy, fz, rx, ry, rz, ry)
    }

    /// SmearedPerlin `get(x, y, z)`.
    #[inline]
    pub fn smeared(&self, fudge: f64, x0: f64, y0: f64, z0: f64) -> f32 {
        let x = wrap(x0) + self.ox;
        let y = wrap(y0) + self.oy;
        let z = wrap(z0) + self.oz;
        let fx = floor_f64(x);
        let fy = floor_f64(y);
        let fz = floor_f64(z);
        let rx = (x - fx as f64) as f32;
        let ry = y - fy as f64;
        let rz = (z - fz as f64) as f32;
        let fry = (ry - compute_fudge_y(fudge, y0, ry)) as f32;
        self.sample_and_lerp(fx, fy, fz, rx, fry, rz, ry as f32)
    }

    fn corner3(&self, index: i32, x: f64, y: f64, z: f64, base: f64) -> f64 {
        let mut t0 = base - x * x - y * y - z * z;
        if t0 < 0.0 {
            0.0
        } else {
            t0 *= t0;
            let g = &GRAD[index as usize];
            t0 * t0 * (g[0] as f64 * x + g[1] as f64 * y + g[2] as f64 * z)
        }
    }

    /// Simplex `get(x, y)`.
    pub fn simplex2(&self, xin: f64, yin: f64) -> f32 {
        let sqrt3 = 3.0f64.sqrt();
        let f2 = 0.5 * (sqrt3 - 1.0);
        let g2 = (3.0 - sqrt3) / 6.0;
        let xin = xin + self.ox;
        let yin = yin + self.oy;
        let s = (xin + yin) * f2;
        let i = floor_f64(xin + s);
        let j = floor_f64(yin + s);
        let t = (i + j) as f64 * g2;
        let x0 = xin - (i as f64 - t);
        let y0 = yin - (j as f64 - t);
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
        let n0 = self.corner3(gi0, x0, y0, 0.0, 0.5);
        let n1 = self.corner3(gi1, x1, y1, 0.0, 0.5);
        let n2 = self.corner3(gi2, x2, y2, 0.0, 0.5);
        (70.0 * (n0 + n1 + n2)) as f32
    }

    /// Simplex `get(x, y, z)`.
    pub fn simplex3(&self, xin: f64, yin: f64, zin: f64) -> f32 {
        let xin = xin + self.ox;
        let yin = yin + self.oy;
        let zin = zin + self.oz;
        let s = (xin + yin + zin) * 0.3333333333333333;
        let i = floor_f64(xin + s);
        let j = floor_f64(yin + s);
        let k = floor_f64(zin + s);
        let t = (i + j + k) as f64 * 0.16666666666666666;
        let x0 = xin - (i as f64 - t);
        let y0 = yin - (j as f64 - t);
        let z0 = zin - (k as f64 - t);
        let (i1, j1, k1, i2, j2, k2) = if x0 >= y0 {
            if y0 >= z0 {
                (1, 0, 0, 1, 1, 0)
            } else if x0 >= z0 {
                (1, 0, 0, 1, 0, 1)
            } else {
                (0, 0, 1, 1, 0, 1)
            }
        } else if y0 < z0 {
            (0, 0, 1, 0, 1, 1)
        } else if x0 < z0 {
            (0, 1, 0, 0, 1, 1)
        } else {
            (0, 1, 0, 1, 1, 0)
        };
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
        let gi0 = self.p(ii + self.p(jj + self.p(kk))) % 12;
        let gi1 = self.p(ii + i1 + self.p(jj + j1 + self.p(kk + k1))) % 12;
        let gi2 = self.p(ii + i2 + self.p(jj + j2 + self.p(kk + k2))) % 12;
        let gi3 = self.p(ii + 1 + self.p(jj + 1 + self.p(kk + 1))) % 12;
        let n0 = self.corner3(gi0, x0, y0, z0, 0.6);
        let n1 = self.corner3(gi1, x1, y1, z1, 0.6);
        let n2 = self.corner3(gi2, x2, y2, z2, 0.6);
        let n3 = self.corner3(gi3, x3, y3, z3, 0.6);
        (32.0 * (n0 + n1 + n2 + n3)) as f32
    }

    /// `PerlinNoise.addToVolume` / `SmearedPerlinNoise.addToVolume` (fudge = None for plain).
    fn add_to_volume(&self, fudge: Option<f64>, buf: &mut [f32], vol: &Vol, xz: f64, ys: f64, amp: f32) {
        if super::prof::enabled() {
            PCOUNT[0].fetch_add(vol.size() as u64, std::sync::atomic::Ordering::Relaxed);
        }
        let mut idx = 0usize;
        let (mut d000, mut d100, mut d010, mut d110, mut d001, mut d101, mut d011, mut d111) =
            (0f32, 0f32, 0f32, 0f32, 0f32, 0f32, 0f32, 0f32);
        let (mut g000, mut g100, mut g010, mut g110, mut g001, mut g101, mut g011, mut g111) =
            (0f32, 0f32, 0f32, 0f32, 0f32, 0f32, 0f32, 0f32);
        for ix in 0..vol.sx {
            let x = wrap(vol.bx(ix) as f64 * xz) + self.ox;
            let fx = floor_f64(x);
            let rx = (x - fx as f64) as f32;
            let x0 = self.p(fx);
            let x1 = self.p(fx + 1);
            let ax = smoothstep(rx);
            for iz in 0..vol.sz {
                let z = wrap(vol.bz(iz) as f64 * xz) + self.oz;
                let fz = floor_f64(z);
                let rz = (z - fz as f64) as f32;
                let az = smoothstep(rz);
                let mut last_fy = i32::MIN;
                for iy in 0..vol.sy {
                    let oy = vol.by(iy) as f64 * ys;
                    let y = wrap(oy) + self.oy;
                    let fy = floor_f64(y);
                    let ryd = y - fy as f64;
                    let ry = ryd as f32;
                    let ay = smoothstep(ry);
                    if last_fy != fy {
                        let xy00 = self.p(x0 + fy);
                        let xy01 = self.p(x0 + fy + 1);
                        let xy10 = self.p(x1 + fy);
                        let xy11 = self.p(x1 + fy + 1);
                        let g = self.grad(xy00 + fz);
                        d000 = dot_xz(g, rx, rz);
                        g000 = g[1] as f32;
                        let g = self.grad(xy10 + fz);
                        d100 = dot_xz(g, rx - 1.0, rz);
                        g100 = g[1] as f32;
                        let g = self.grad(xy01 + fz);
                        d010 = dot_xz(g, rx, rz);
                        g010 = g[1] as f32;
                        let g = self.grad(xy11 + fz);
                        d110 = dot_xz(g, rx - 1.0, rz);
                        g110 = g[1] as f32;
                        let g = self.grad(xy00 + fz + 1);
                        d001 = dot_xz(g, rx, rz - 1.0);
                        g001 = g[1] as f32;
                        let g = self.grad(xy10 + fz + 1);
                        d101 = dot_xz(g, rx - 1.0, rz - 1.0);
                        g101 = g[1] as f32;
                        let g = self.grad(xy01 + fz + 1);
                        d011 = dot_xz(g, rx, rz - 1.0);
                        g011 = g[1] as f32;
                        let g = self.grad(xy11 + fz + 1);
                        d111 = dot_xz(g, rx - 1.0, rz - 1.0);
                        g111 = g[1] as f32;
                        last_fy = fy;
                    }
                    let ry = match fudge {
                        None => ry,
                        Some(f) => (ryd - compute_fudge_y(f, oy, ryd)) as f32,
                    };
                    let v = lerp3(
                        ax,
                        ay,
                        az,
                        d000 + g000 * ry,
                        d100 + g100 * ry,
                        d010 + g010 * (ry - 1.0),
                        d110 + g110 * (ry - 1.0),
                        d001 + g001 * ry,
                        d101 + g101 * ry,
                        d011 + g011 * (ry - 1.0),
                        d111 + g111 * (ry - 1.0),
                    );
                    buf[idx] += amp * v;
                    idx += 1;
                }
            }
        }
    }
}

#[inline]
fn compute_fudge_y(fudge: f64, original_y: f64, relative_y: f64) -> f64 {
    let lim = if original_y >= 0.0 && original_y < relative_y { original_y } else { relative_y };
    floor_f64(lim / fudge + (1.0E-7f32 as f64)) as f64 * fudge
}

/// Any `Noise` implementation.
#[derive(Clone, Debug)]
pub enum Noise {
    Perlin(Gradient),
    Smeared(Gradient, f64),
    Simplex(Gradient),
    Stack(Stack),
}

#[derive(Clone, Debug)]
pub struct Layer {
    pub noise: Noise,
    pub freq: f64,
    pub amp: f32,
}

#[derive(Clone, Debug)]
pub struct Stack {
    pub layers: Vec<Layer>,
    pub range: Interval,
}

impl Stack {
    pub fn new(layers: Vec<Layer>) -> Stack {
        let mut range = Interval::exact(0.0);
        for l in &layers {
            range = Interval::add(range, Interval::mul(l.noise.range(), Interval::exact(l.amp)));
        }
        Stack { layers, range }
    }
}

impl Noise {
    pub fn range(&self) -> Interval {
        match self {
            Noise::Perlin(_) | Noise::Simplex(_) => Interval::sym(2.0),
            Noise::Smeared(_, f) => Interval::sym((f.abs() + 2.0) as f32),
            Noise::Stack(s) => s.range,
        }
    }

    /// `Noise.get(x, y, z)`.
    pub fn get(&self, x: f64, y: f64, z: f64) -> f32 {
        match self {
            Noise::Perlin(g) => g.perlin(x, y, z),
            Noise::Smeared(g, f) => g.smeared(*f, x, y, z),
            Noise::Simplex(g) => g.simplex3(x, y, z),
            Noise::Stack(s) => {
                let mut v = 0.0f32;
                for l in &s.layers {
                    let f = l.freq;
                    v += l.amp * l.noise.get(x * f, y * f, z * f);
                }
                v
            }
        }
    }

    /// `Noise.get(x, y)` (2D).
    pub fn get2(&self, x: f64, y: f64) -> f32 {
        match self {
            Noise::Perlin(g) | Noise::Smeared(g, _) => {
                // PerlinNoise.get(x, y) = get(wrap(x), 0, wrap(y)); smeared inherits it.
                let (a, b) = (wrap(x), wrap(y));
                match self {
                    Noise::Smeared(g2, f) => g2.smeared(*f, a, 0.0, b),
                    _ => g.perlin(a, 0.0, b),
                }
            }
            Noise::Simplex(g) => g.simplex2(x, y),
            Noise::Stack(s) => {
                let mut v = 0.0f32;
                for l in &s.layers {
                    let f = l.freq;
                    v += l.amp * l.noise.get2(x * f, y * f);
                }
                v
            }
        }
    }

    /// `Noise.addToVolume`.
    pub fn add_to_volume(&self, buf: &mut [f32], vol: &Vol, xz: f64, ys: f64, amp: f32) {
        match self {
            Noise::Perlin(g) => g.add_to_volume(None, buf, vol, xz, ys, amp),
            Noise::Smeared(g, f) => g.add_to_volume(Some(*f), buf, vol, xz, ys, amp),
            Noise::Simplex(_) => {
                // Default interface implementation.
                let mut idx = 0;
                for ix in 0..vol.sx {
                    let x = vol.bx(ix) as f64 * xz;
                    for iz in 0..vol.sz {
                        let z = vol.bz(iz) as f64 * xz;
                        for iy in 0..vol.sy {
                            let y = vol.by(iy) as f64 * ys;
                            buf[idx] += amp * self.get(x, y, z);
                            idx += 1;
                        }
                    }
                }
            }
            Noise::Stack(s) => {
                for l in &s.layers {
                    let f = l.freq;
                    l.noise.add_to_volume(buf, vol, xz * f, ys * f, amp * l.amp);
                }
            }
        }
    }
}

// ---------------------------------------------------------------------------------------
// NormalNoise

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum Normalization {
    Disabled,
    Enabled,
    Legacy,
}

#[derive(Clone, Debug, PartialEq)]
pub struct NormalParams {
    pub base_amplitude: f64,
    pub base_octave: i32,
    pub octave_count: i32,
    pub normalize: Normalization,
    pub amplitude_modifiers: Vec<f64>,
}

#[derive(Clone, Debug)]
struct OctaveInfo {
    index: i32,
    frequency: f64,
    amplitude: f64,
}

impl NormalParams {
    pub fn parse(v: &Value) -> Option<NormalParams> {
        let base_octave = v.get("base_octave")?.as_i64()? as i32;
        let base_amplitude = v.get("base_amplitude").and_then(Value::as_f64).unwrap_or(1.0);
        let octave_count = v.get("octave_count").and_then(Value::as_i64).unwrap_or(1) as i32;
        let normalize = match v.get("normalize") {
            None => Normalization::Enabled,
            Some(Value::Bool(true)) => Normalization::Enabled,
            Some(Value::Bool(false)) => Normalization::Disabled,
            Some(Value::String(s)) if s == "legacy" => Normalization::Legacy,
            _ => Normalization::Enabled,
        };
        let amplitude_modifiers = v
            .get("amplitude_modifiers")
            .and_then(Value::as_array)
            .map(|a| a.iter().filter_map(Value::as_f64).collect())
            .unwrap_or_default();
        Some(NormalParams { base_amplitude, base_octave, octave_count, normalize, amplitude_modifiers })
    }

    fn modifier(mods: &[f64], i: i32) -> f64 {
        if mods.is_empty() { 1.0 } else { mods[i as usize] }
    }

    fn build_octaves(base_octave: i32, base_amp: f64, count: i32, normalize: bool, mods: &[f64]) -> Vec<OctaveInfo> {
        let mut frequency = 2.0f64.powi(base_octave);
        let mut amplitude = base_amp;
        if normalize {
            amplitude *= 0.5f64.powf(-(count - 1) as f64) / (0.5f64.powf(-count as f64) - 1.0);
        }
        let mut out = Vec::new();
        for i in 0..count {
            let m = Self::modifier(mods, i);
            if m != 0.0 {
                out.push(OctaveInfo { index: base_octave + i, frequency, amplitude: amplitude * m });
            }
            frequency *= 2.0;
            amplitude *= 0.5;
        }
        out
    }

    fn estimate_deviation(oct: &[OctaveInfo]) -> f64 {
        let mut variance = 0.0;
        for o in oct {
            let d = 0.2702247831245211 * o.amplitude.abs();
            variance += d * d;
        }
        variance.sqrt()
    }

    fn normalization_factor(target_amplitude: f64, oct: &[OctaveInfo]) -> f64 {
        let dev = Self::estimate_deviation(oct);
        if dev == 0.0 {
            return 0.0;
        }
        let input_sum_dev = dev * 2.0f64.sqrt();
        (target_amplitude * 0.3333333333333333) / input_sum_dev
    }

    fn parity_normalization_factor(base_amp: f64, count: i32, mods: &[f64]) -> f64 {
        let mut mn = i32::MAX;
        let mut mx = i32::MIN;
        for i in 0..count {
            if Self::modifier(mods, i) != 0.0 {
                mn = mn.min(i);
                mx = mx.max(i);
            }
        }
        let span = mx.wrapping_sub(mn);
        base_amp * 0.5 * 0.3333333333333333 / (0.1 * (1.0 + 1.0 / (span + 1) as f64))
    }
}

/// A `NormalNoise` definition with derived octave layout (not yet seeded).
#[derive(Clone, Debug)]
pub struct NormalNoise {
    pub params: NormalParams,
    octaves: Vec<OctaveInfo>,
    normalization_factor: f64,
    pub range: Interval,
}

impl NormalNoise {
    pub fn new(params: NormalParams) -> NormalNoise {
        let octaves = NormalParams::build_octaves(
            params.base_octave,
            params.base_amplitude,
            params.octave_count,
            params.normalize != Normalization::Disabled,
            &params.amplitude_modifiers,
        );
        let mut target = java_double_stream_sum(octaves.iter().map(|o| o.amplitude.abs()));
        let mut nf = NormalParams::normalization_factor(target, &octaves);
        if params.normalize == Normalization::Legacy && nf != 0.0 {
            let parity =
                NormalParams::parity_normalization_factor(params.base_amplitude, params.octave_count, &params.amplitude_modifiers);
            target *= parity / nf;
            nf = parity;
        }
        let range = Interval::sym((target * 0.3333333333333333 * 6.0) as f32);
        NormalNoise { params, octaves, normalization_factor: nf, range }
    }

    /// `NormalNoise.create(random)`.
    pub fn create(&self, random: &mut AnyRandom) -> Noise {
        let first: AnyPositional = random.fork_positional();
        let second: AnyPositional = random.fork_positional();
        let mut layers = Vec::with_capacity(self.octaves.len() * 2);
        for o in &self.octaves {
            let seed = format!("octave_{}", o.index);
            let mut r1 = first.from_hash_of(&seed);
            let mut r2 = second.from_hash_of(&seed);
            let n1 = Gradient::new(&mut r1, 256.0);
            let n2 = Gradient::new(&mut r2, 256.0);
            let vf = (self.normalization_factor * o.amplitude) as f32;
            layers.push(Layer { noise: Noise::Perlin(n1), freq: o.frequency, amp: vf });
            layers.push(Layer { noise: Noise::Perlin(n2), freq: o.frequency * 1.0181268882175227, amp: vf });
        }
        Noise::Stack(Stack::new(layers))
    }

    /// `NormalNoise.createForLegacyNetherBiome(random)`.
    pub fn create_legacy_nether(&self, random: &mut AnyRandom) -> Noise {
        let amps: Vec<f64> = if self.params.amplitude_modifiers.is_empty() {
            vec![1.0; self.params.octave_count as usize]
        } else {
            self.params.amplitude_modifiers.clone()
        };
        let first = legacy_fbm(random, self.params.base_octave, &amps);
        let second = legacy_fbm(random, self.params.base_octave, &amps);
        let vf = (self.normalization_factor * self.params.base_amplitude) as f32;
        let mut layers = Vec::new();
        for l in first.layers {
            layers.push(Layer { noise: l.noise, freq: l.freq * 1.0, amp: l.amp * vf });
        }
        for l in second.layers {
            layers.push(Layer { noise: l.noise, freq: l.freq * 1.0181268882175227, amp: l.amp * vf });
        }
        Noise::Stack(Stack::new(layers))
    }
}

/// `LegacyFbmInitializer.createForLegacyNetherBiome`.
fn legacy_fbm(random: &mut AnyRandom, first_octave: i32, amps: &[f64]) -> Stack {
    let octaves = amps.len() as i32;
    let zero_idx = -first_octave;
    let mut levels: Vec<Option<Gradient>> = vec![None; octaves as usize];
    let zero = Gradient::new(random, 256.0);
    if zero_idx >= 0 && zero_idx < octaves && amps[zero_idx as usize] != 0.0 {
        levels[zero_idx as usize] = Some(zero);
    }
    let mut i = zero_idx - 1;
    while i >= 0 {
        if i < octaves {
            if amps[i as usize] != 0.0 {
                levels[i as usize] = Some(Gradient::new(random, 256.0));
            } else {
                random.consume_count(262);
            }
        } else {
            random.consume_count(262);
        }
        i -= 1;
    }
    let mut factor = 2.0f64.powi(-zero_idx);
    let mut value_factor = 2.0f64.powi(octaves - 1) / (2.0f64.powi(octaves) - 1.0);
    let mut layers = Vec::new();
    for (i, n) in levels.into_iter().enumerate() {
        if let Some(n) = n {
            layers.push(Layer { noise: Noise::Perlin(n), freq: factor, amp: (value_factor * amps[i]) as f32 });
        }
        factor *= 2.0;
        value_factor /= 2.0;
    }
    Stack::new(layers)
}

/// `BlendedNoise.createFbm`.
pub fn blended_fbm(random: &mut AnyRandom, first_octave: i32, smear_scale_y: f64, value_factor: f64) -> Stack {
    let octaves = -first_octave + 1;
    let mut factor = 1.0f64;
    let mut vf = value_factor / (2.0f64.powi(octaves) - 1.0);
    let mut layers = Vec::new();
    for _ in (0..octaves).rev() {
        let g = Gradient::new(random, 256.0);
        layers.push(Layer { noise: Noise::Smeared(g, smear_scale_y * factor), freq: factor, amp: vf as f32 });
        factor /= 2.0;
        vf *= 2.0;
    }
    Stack::new(layers)
}

/// `BlendedNoise.computeFbmRange`.
pub fn blended_fbm_range(first_octave: i32, smear_scale_y: f64, value_factor: f64) -> Interval {
    let octaves = -first_octave + 1;
    let mut factor = 1.0f64;
    let mut vf = value_factor / (2.0f64.powi(octaves) - 1.0);
    let mut range = Interval::exact(0.0);
    for _ in (0..octaves).rev() {
        let lr = Interval::mul(Interval::sym(((smear_scale_y * factor).abs() + 2.0) as f32), Interval::exact(vf as f32));
        range = Interval::add(range, lr);
        factor /= 2.0;
        vf *= 2.0;
    }
    range
}
