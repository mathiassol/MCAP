//! Density function evaluation with `NoiseChunk`-equivalent caching semantics.
//!
//! Modes (see `NoiseChunk.java`):
//! * `Global` – `RandomState` sampler semantics: every marker is transparent.
//! * `Single` – a `SinglePointContext` inside a chunk: `flat_cache` returns the chunk's cached
//!   value at the quart-aligned position (y = 0) when inside the chunk's noise grid.
//! * `Corner` – computing interpolator corner values (slice filling).
//! * `Block`  – block-level evaluation outside cell filling: `interpolated` returns the
//!   incrementally interpolated value (lerp order y, x, z).
//! * `Cell`   – block-level evaluation while filling a cell cache: `interpolated` returns
//!   `Mth.lerp3` (lerp order x, y, z).

use super::density::{Graph, MarkerKind, Memo, NodeId, Op, SplineVal, linear_extend};
use super::mth::{self, clampf, jmax, jmaxf, jmin};
use super::noise::SimplexNoise;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Mode {
    Global,
    Single,
    Corner,
    Block,
    Cell,
}

pub struct Scratch {
    pub mode: Mode,
    memo_key: Vec<u64>,
    memo_val: Vec<f64>,
    counter: u64,
    pkey: u64,
    ckey: u64,
    /// Chunk noise grid origin (quart coords) for flat caches.
    pub first_qx: i32,
    pub first_qz: i32,
    /// Whether flat cache tables are active (chunk modes).
    pub flat_on: bool,
    pub flat: Vec<[f64; 25]>,
    flat_ready: usize,
    /// Current cell corners per interpolator slot: [n000,n100,n010,n110,n001,n101,n011,n111].
    pub corners: Vec<[f64; 8]>,
    pub dx: f64,
    pub dy: f64,
    pub dz: f64,
    bufs: Vec<Vec<f64>>,
    /// Cross-chunk preliminary surface cache (only used when exact, see `Generator::prelim_global`).
    pub prelim: FastMap<(i32, i32), i32>,
    /// Cross-chunk interpolator corner columns (see `fill_noise`), FIFO-bounded.
    pub corner_cache: FastMap<(i32, i32), Box<[f64]>>,
    corner_fifo: std::collections::VecDeque<(i32, i32)>,
}

impl Scratch {
    pub fn new(g: &Graph) -> Self {
        Scratch {
            mode: Mode::Global,
            memo_key: vec![0; g.nodes.len()],
            memo_val: vec![0.0; g.nodes.len()],
            counter: 1,
            pkey: 1,
            ckey: 0,
            first_qx: 0,
            first_qz: 0,
            flat_on: false,
            flat: vec![[0.0; 25]; g.flat_nodes.len()],
            flat_ready: usize::MAX,
            corners: vec![[0.0; 8]; g.interp_nodes.len()],
            dx: 0.0,
            dy: 0.0,
            dz: 0.0,
            bufs: Vec::new(),
            prelim: FastMap::default(),
            corner_cache: FastMap::default(),
            corner_fifo: Default::default(),
        }
    }

    pub fn cache_corner_column(&mut self, key: (i32, i32), v: &[f64]) {
        const CAP: usize = 1024;
        if self.corner_cache.insert(key, v.into()).is_none() {
            self.corner_fifo.push_back(key);
            if self.corner_fifo.len() > CAP {
                if let Some(old) = self.corner_fifo.pop_front() {
                    self.corner_cache.remove(&old);
                }
            }
        }
    }

    /// Start a new sample point (invalidates point memos).
    #[inline(always)]
    pub fn begin_point(&mut self) {
        self.counter += 1;
        self.pkey = self.counter;
    }

    /// Start a new (x, z) column: y-independent subtrees are memoised until `end_column`.
    #[inline(always)]
    pub fn begin_column(&mut self) {
        self.counter += 1;
        self.ckey = self.counter;
    }

    #[inline(always)]
    pub fn end_column(&mut self) {
        self.ckey = 0;
    }

    fn take_buf(&mut self, n: usize) -> Vec<f64> {
        let mut b = self.bufs.pop().unwrap_or_default();
        b.clear();
        b.resize(n, 0.0);
        b
    }

    fn give_buf(&mut self, b: Vec<f64>) {
        self.bufs.push(b);
    }

    /// Prepare chunk flat caches for the chunk whose min block is (min_x, min_z).
    pub fn setup_chunk(&mut self, g: &Graph, min_x: i32, min_z: i32) {
        self.first_qx = min_x >> 2;
        self.first_qz = min_z >> 2;
        self.flat_on = false;
        let prev = self.mode;
        self.mode = Mode::Single;
        self.end_column();
        // Children are created before parents, so nested flat caches are filled first.
        for slot in 0..g.flat_nodes.len() {
            let node = g.flat_nodes[slot];
            let Op::Marker(_, inner) = g.nodes[node as usize].op else { unreachable!() };
            let mut t = [0.0; 25];
            for ix in 0..5 {
                for iz in 0..5 {
                    let bx = (self.first_qx + ix) << 2;
                    let bz = (self.first_qz + iz) << 2;
                    self.begin_point();
                    self.flat_ready = slot;
                    self.flat_on = true;
                    t[(ix * 5 + iz) as usize] = eval(g, inner, bx, 0, bz, self);
                }
            }
            self.flat[slot] = t;
        }
        self.flat_ready = usize::MAX;
        self.flat_on = true;
        self.mode = prev;
    }
}

#[inline]
pub fn eval(g: &Graph, n: NodeId, x: i32, y: i32, z: i32, s: &mut Scratch) -> f64 {
    let nd = &g.nodes[n as usize];
    if nd.memo == Memo::None {
        return eval_op(g, n, x, y, z, s);
    }
    let key = if nd.memo == Memo::Column && s.ckey != 0 { s.ckey } else { s.pkey };
    let i = n as usize;
    if s.memo_key[i] == key {
        return s.memo_val[i];
    }
    let v = eval_op(g, n, x, y, z, s);
    s.memo_key[i] = key;
    s.memo_val[i] = v;
    v
}

#[inline(always)]
fn lerp_block(c: &[f64; 8], dx: f64, dy: f64, dz: f64) -> f64 {
    let xz00 = mth::lerp(dy, c[0], c[2]);
    let xz10 = mth::lerp(dy, c[1], c[3]);
    let xz01 = mth::lerp(dy, c[4], c[6]);
    let xz11 = mth::lerp(dy, c[5], c[7]);
    let z0 = mth::lerp(dx, xz00, xz10);
    let z1 = mth::lerp(dx, xz01, xz11);
    mth::lerp(dz, z0, z1)
}

#[inline(always)]
pub fn lerp_cell(c: &[f64; 8], dx: f64, dy: f64, dz: f64) -> f64 {
    mth::lerp3(dx, dy, dz, c[0], c[1], c[2], c[3], c[4], c[5], c[6], c[7])
}

fn eval_op(g: &Graph, n: NodeId, x: i32, y: i32, z: i32, s: &mut Scratch) -> f64 {
    let nd = &g.nodes[n as usize];
    match nd.op {
        Op::Const(c) => c,
        Op::Add(a, b) => {
            let va = eval(g, a, x, y, z, s);
            va + eval(g, b, x, y, z, s)
        }
        Op::Mul(a, b) => {
            let va = eval(g, a, x, y, z, s);
            if va == 0.0 { 0.0 } else { va * eval(g, b, x, y, z, s) }
        }
        Op::Min(a, b) => {
            let va = eval(g, a, x, y, z, s);
            if va < g.nodes[b as usize].min { va } else { jmin(va, eval(g, b, x, y, z, s)) }
        }
        Op::Max(a, b) => {
            let va = eval(g, a, x, y, z, s);
            if va > g.nodes[b as usize].max { va } else { jmax(va, eval(g, b, x, y, z, s)) }
        }
        Op::AddC(a, c) => eval(g, a, x, y, z, s) + c,
        Op::MulC(a, c) => eval(g, a, x, y, z, s) * c,
        Op::Map(k, a) => k.apply(eval(g, a, x, y, z, s)),
        Op::Clamp(a, lo, hi) => mth::clamp(eval(g, a, x, y, z, s), lo, hi),
        Op::YGrad { from_y, to_y, from_v, to_v } => mth::clamped_map(y as f64, from_y as f64, to_y as f64, from_v, to_v),
        Op::Noise { noise, xz, y: ys } => g.noises[noise as usize].get_value(x as f64 * xz, y as f64 * ys, z as f64 * xz),
        Op::ShiftedNoise { sx, sy, sz, xz, y: ys, noise } => {
            let px = x as f64 * xz + eval(g, sx, x, y, z, s);
            let py = y as f64 * ys + eval(g, sy, x, y, z, s);
            let pz = z as f64 * xz + eval(g, sz, x, y, z, s);
            g.noises[noise as usize].get_value(px, py, pz)
        }
        Op::ShiftA(noise) => g.noises[noise as usize].get_value(x as f64 * 0.25, 0.0, z as f64 * 0.25) * 4.0,
        Op::ShiftB(noise) => g.noises[noise as usize].get_value(z as f64 * 0.25, x as f64 * 0.25, 0.0) * 4.0,
        Op::Shift(noise) => g.noises[noise as usize].get_value(x as f64 * 0.25, y as f64 * 0.25, z as f64 * 0.25) * 4.0,
        Op::Weird { input, noise, rarity } => {
            let r = rarity.map(eval(g, input, x, y, z, s));
            r * g.noises[noise as usize].get_value(x as f64 / r, y as f64 / r, z as f64 / r).abs()
        }
        Op::RangeChoice { input, lo, hi, in_range, out_range } => {
            let v = eval(g, input, x, y, z, s);
            if v >= lo && v < hi { eval(g, in_range, x, y, z, s) } else { eval(g, out_range, x, y, z, s) }
        }
        Op::Spline(i) => eval_spline(g, i, x, y, z, s) as f64,
        Op::Blended(i) => g.blended[i as usize].compute(x, y, z),
        Op::EndIslands => {
            let n = &g.end_islands.as_ref().unwrap().noise;
            (end_island_height(n, x / 8, z / 8) as f64 - 8.0) / 128.0
        }
        Op::BlendDensity(a) => eval(g, a, x, y, z, s),
        Op::Invert(a) => 1.0 / eval(g, a, x, y, z, s),
        Op::CraterField => crater_strongest(x, z),
        Op::ConfigNoise { sx, sz, scale, mul, off, noise } => {
            let px = (x as f64 + eval(g, sx, x, y, z, s)) * scale;
            let pz = (z as f64 + eval(g, sz, x, y, z, s)) * scale;
            g.noises[noise as usize].get_value(px, 0.0, pz) * mul + off
        }
        Op::Marker(k, a) => match k {
            MarkerKind::FlatCache => {
                if s.flat_on && s.mode != Mode::Global {
                    let slot = nd.slot as usize;
                    let ix = (x >> 2) - s.first_qx;
                    let iz = (z >> 2) - s.first_qz;
                    if (0..5).contains(&ix) && (0..5).contains(&iz) && slot < s.flat_ready {
                        return s.flat[slot][(ix * 5 + iz) as usize];
                    }
                }
                eval(g, a, x, y, z, s)
            }
            MarkerKind::Interpolated => match s.mode {
                Mode::Block => lerp_block(&s.corners[nd.slot as usize], s.dx, s.dy, s.dz),
                Mode::Cell => lerp_cell(&s.corners[nd.slot as usize], s.dx, s.dy, s.dz),
                _ => eval(g, a, x, y, z, s),
            },
            _ => eval(g, a, x, y, z, s),
        },
    }
}

pub fn eval_spline(g: &Graph, si: u32, x: i32, y: i32, z: i32, s: &mut Scratch) -> f32 {
    let sp = &g.splines[si as usize];
    let c = eval(g, sp.coord, x, y, z, s) as f32;
    let len = sp.locs.len() as i32;
    let i = mth::binary_search(0, len, |k| c < sp.locs[k as usize]) - 1;
    let last = (len - 1) as usize;
    if i < 0 {
        let v = sval(g, sp.vals[0], x, y, z, s);
        return linear_extend(c, &sp.locs, v, &sp.ders, 0);
    }
    let i = i as usize;
    if i == last {
        let v = sval(g, sp.vals[last], x, y, z, s);
        return linear_extend(c, &sp.locs, v, &sp.ders, last);
    }
    let l0 = sp.locs[i];
    let l1 = sp.locs[i + 1];
    let t = (c - l0) / (l1 - l0);
    let d0 = sp.ders[i];
    let d1 = sp.ders[i + 1];
    let v0 = sval(g, sp.vals[i], x, y, z, s);
    let v1 = sval(g, sp.vals[i + 1], x, y, z, s);
    let a = d0 * (l1 - l0) - (v1 - v0);
    let b = -d1 * (l1 - l0) + (v1 - v0);
    mth::lerp_f(t, v0, v1) + t * (1.0 - t) * mth::lerp_f(t, a, b)
}

#[inline(always)]
fn sval(g: &Graph, v: SplineVal, x: i32, y: i32, z: i32, s: &mut Scratch) -> f32 {
    match v {
        SplineVal::Const(c) => c,
        SplineVal::Spline(i) => eval_spline(g, i, x, y, z, s),
    }
}

/// `EndIslandDensityFunction.getHeightValue` (float arithmetic).
pub fn end_island_height(n: &SimplexNoise, x: i32, z: i32) -> f32 {
    let hx = x / 2;
    let hz = z / 2;
    let ox = x % 2;
    let oz = z % 2;
    let sq = x.wrapping_mul(x).wrapping_add(z.wrapping_mul(z)) as f32;
    let mut h = 100.0f32 - ((sq as f64).sqrt() as f32) * 8.0;
    h = clampf(h, -100.0, 80.0);
    for dx in -12..=12i32 {
        for dz in -12..=12i32 {
            let lx = (hx + dx) as i64;
            let lz = (hz + dz) as i64;
            if lx * lx + lz * lz > 4096 && n.get_value_2d(lx as f64, lz as f64) < (-0.9f32) as f64 {
                let f = ((lx as f32).abs() * 3439.0 + (lz as f32).abs() * 147.0) % 13.0 + 9.0;
                let gx = (ox - dx * 2) as f32;
                let gz = (oz - dz * 2) as f32;
                let mut h2 = 100.0 - (((gx * gx + gz * gz) as f64).sqrt() as f32) * f;
                h2 = clampf(h2, -100.0, 80.0);
                h = jmaxf(h, h2);
            }
        }
    }
    h
}

/// Block positions of one noise cell for batch (`fillingCell`) evaluation.
#[derive(Default)]
pub struct Batch {
    pub x: Vec<i32>,
    pub y: Vec<i32>,
    pub z: Vec<i32>,
    pub dx: Vec<f64>,
    pub dy: Vec<f64>,
    pub dz: Vec<f64>,
}

impl Batch {
    pub fn len(&self) -> usize {
        self.x.len()
    }
    pub fn is_empty(&self) -> bool {
        self.x.is_empty()
    }
}

/// Evaluate `n` for every position of `b` in [`Mode::Cell`] (vanilla `fillArray` while filling a
/// cell cache: interpolators use `Mth.lerp3`).
pub fn eval_batch(g: &Graph, n: NodeId, b: &Batch, s: &mut Scratch, out: &mut [f64]) {
    let nd = &g.nodes[n as usize];
    let len = b.len();
    match nd.op {
        Op::Const(c) => out.fill(c),
        Op::Add(a, c2) => {
            eval_batch(g, a, b, s, out);
            let mut t = s.take_buf(len);
            eval_batch(g, c2, b, s, &mut t);
            for i in 0..len {
                out[i] += t[i];
            }
            s.give_buf(t);
        }
        Op::Mul(a, c2) => {
            eval_batch(g, a, b, s, out);
            if out.iter().any(|v| *v != 0.0) {
                let mut t = s.take_buf(len);
                eval_batch(g, c2, b, s, &mut t);
                for i in 0..len {
                    out[i] = if out[i] == 0.0 { 0.0 } else { out[i] * t[i] };
                }
                s.give_buf(t);
            } else {
                out.fill(0.0);
            }
        }
        Op::Min(a, c2) => {
            eval_batch(g, a, b, s, out);
            let bmin = g.nodes[c2 as usize].min;
            if out.iter().any(|v| !(*v < bmin)) {
                let mut t = s.take_buf(len);
                eval_batch(g, c2, b, s, &mut t);
                for i in 0..len {
                    if !(out[i] < bmin) {
                        out[i] = jmin(out[i], t[i]);
                    }
                }
                s.give_buf(t);
            }
        }
        Op::Max(a, c2) => {
            eval_batch(g, a, b, s, out);
            let bmax = g.nodes[c2 as usize].max;
            if out.iter().any(|v| !(*v > bmax)) {
                let mut t = s.take_buf(len);
                eval_batch(g, c2, b, s, &mut t);
                for i in 0..len {
                    if !(out[i] > bmax) {
                        out[i] = jmax(out[i], t[i]);
                    }
                }
                s.give_buf(t);
            }
        }
        Op::AddC(a, c) => {
            eval_batch(g, a, b, s, out);
            for v in out.iter_mut() {
                *v += c;
            }
        }
        Op::MulC(a, c) => {
            eval_batch(g, a, b, s, out);
            for v in out.iter_mut() {
                *v *= c;
            }
        }
        Op::Map(k, a) => {
            eval_batch(g, a, b, s, out);
            for v in out.iter_mut() {
                *v = k.apply(*v);
            }
        }
        Op::Clamp(a, lo, hi) => {
            eval_batch(g, a, b, s, out);
            for v in out.iter_mut() {
                *v = mth::clamp(*v, lo, hi);
            }
        }
        Op::RangeChoice { input, lo, hi, in_range, out_range } => {
            let mut inp = s.take_buf(len);
            eval_batch(g, input, b, s, &mut inp);
            let any_in = inp.iter().any(|v| *v >= lo && *v < hi);
            let any_out = inp.iter().any(|v| !(*v >= lo && *v < hi));
            if any_in && !any_out {
                eval_batch(g, in_range, b, s, out);
            } else if any_out && !any_in {
                eval_batch(g, out_range, b, s, out);
            } else {
                let mut t = s.take_buf(len);
                eval_batch(g, in_range, b, s, out);
                eval_batch(g, out_range, b, s, &mut t);
                for i in 0..len {
                    if !(inp[i] >= lo && inp[i] < hi) {
                        out[i] = t[i];
                    }
                }
                s.give_buf(t);
            }
            s.give_buf(inp);
        }
        Op::Marker(MarkerKind::Interpolated, _) => {
            let c = s.corners[nd.slot as usize];
            for i in 0..len {
                out[i] = lerp_cell(&c, b.dx[i], b.dy[i], b.dz[i]);
            }
        }
        Op::Marker(MarkerKind::Cache2D, a)
        | Op::Marker(MarkerKind::CacheOnce, a)
        | Op::Marker(MarkerKind::CacheAllInCell, a)
        | Op::BlendDensity(a) => eval_batch(g, a, b, s, out),
        _ => {
            let prev = s.mode;
            s.mode = Mode::Cell;
            for i in 0..len {
                s.dx = b.dx[i];
                s.dy = b.dy[i];
                s.dz = b.dz[i];
                s.begin_point();
                out[i] = eval(g, n, b.x[i], b.y[i], b.z[i], s);
            }
            s.mode = prev;
        }
    }
}

/// Small fast hasher for integer keys (FxHash-style).
#[derive(Default, Clone, Copy)]
pub struct FxHasher(u64);

impl std::hash::Hasher for FxHasher {
    #[inline]
    fn finish(&self) -> u64 {
        self.0
    }
    #[inline]
    fn write(&mut self, bytes: &[u8]) {
        for &b in bytes {
            self.write_u64(b as u64);
        }
    }
    #[inline]
    fn write_i32(&mut self, i: i32) {
        self.write_u64(i as u32 as u64);
    }
    #[inline]
    fn write_u64(&mut self, i: u64) {
        self.0 = (self.0.rotate_left(5) ^ i).wrapping_mul(0x51_7c_c1_b7_27_22_0a_95);
    }
}

pub type FastMap<K, V> = std::collections::HashMap<K, V, std::hash::BuildHasherDefault<FxHasher>>;
/// `CraterField.strongestContribution` (createastronautics).
pub fn crater_strongest(x: i32, z: i32) -> f64 {
    let cx = mth::floor_div(x, 40);
    let cz = mth::floor_div(z, 40);
    let mut strongest = 0.0f64;
    for dcx in -1..=1 {
        for dcz in -1..=1 {
            let c = crater_at(cx + dcx, cz + dcz, x, z);
            if c.abs() > strongest.abs() {
                strongest = c;
            }
        }
    }
    strongest
}

fn crater_at(cell_x: i32, cell_z: i32, x: i32, z: i32) -> f64 {
    use crate::rng::{LegacyRandom, Random};
    let mut h = 374761393i64
        .wrapping_add((cell_x as i64).wrapping_mul(668265263))
        .wrapping_add((cell_z as i64).wrapping_mul(2246822519));
    h = (h ^ ((h as u64) >> 13) as i64).wrapping_mul(1274126177);
    let h = h ^ ((h as u64) >> 16) as i64;
    let mut r = LegacyRandom::new(h);
    if r.next_double() >= 0.3 {
        return 0.0;
    }
    let center_x = (cell_x as f64 + 0.2 + r.next_double() * 0.6) * 40.0;
    let center_z = (cell_z as f64 + 0.2 + r.next_double() * 0.6) * 40.0;
    let radius = 7 + r.next_int_bound(20);
    let max_depth = radius as f64 * 0.32;
    let rim_height = radius as f64 * 0.12;
    let p1 = r.next_double() * std::f64::consts::PI * 2.0;
    let p2 = r.next_double() * std::f64::consts::PI * 2.0;
    let p3 = r.next_double() * std::f64::consts::PI * 2.0;
    let dx = x as f64 - center_x;
    let dz = z as f64 - center_z;
    let dist = (dx * dx + dz * dz).sqrt();
    let theta = dz.atan2(dx);
    let wobble = 0.12 * (3.0 * theta + p1).cos() + 0.08 * (5.0 * theta + p2).cos() + 0.06 * (2.0 * theta + p3).cos();
    let eff = radius as f64 * (1.0 + wobble);
    let rim = jmax(2.0, eff * 0.3);
    if dist <= eff {
        let t = dist / eff;
        -max_depth * (1.0 - t * t)
    } else if dist <= eff + rim {
        let t = (dist - eff) / rim;
        rim_height * (std::f64::consts::PI * (1.0 - t)).sin()
    } else {
        0.0
    }
}