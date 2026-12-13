//! Compiled density samplers (`DensitySampler` implementations) with the scalar
//! (`sample_value`) and vectorised (`sample_volume`) paths, plus `SamplerContext`
//! cache semantics. Both paths are kept separate on purpose: the game's results depend on
//! which one produced a value (e.g. upscale's incremental-Y formula).

use super::df::{Metric, RoundOp, Spline, UnOp};
use super::jmath::*;
use super::noise::Noise;
use super::upscale::{plan, AxisPlan, Upscaler};
use super::volume::Vol;
use super::df::{round_to_integer, squeeze, Axis, UpAxis, UpMode};
use std::sync::Arc;

pub type Sp = Arc<S>;

#[derive(Debug)]
pub enum GradKind {
    Clamped { from: i32, min: i32, max: i32 },
    Repeat { from: i32, range: i32 },
    Mirror { from: i32, range: i32 },
}

#[derive(Debug)]
pub struct SplineS {
    pub root: SplineN,
    pub coords: Vec<Sp>,
}

#[derive(Debug)]
pub enum SplineN {
    Const(f32),
    Multi { coord: usize, locations: Vec<f32>, values: Vec<SplineN>, derivatives: Vec<f32> },
}

#[derive(Debug)]
pub struct UpscaleS {
    pub input: Sp,
    pub up: Arc<Upscaler>,
    pub x: UpAxis,
    pub y: UpAxis,
    pub z: UpAxis,
    pub cache: Arc<UpscalerCache>,
}

#[derive(Debug, Default)]
pub struct UpscalerCache {
    map: parking_lot_free::Map,
}

/// Tiny lock-free-on-read map for upscalers (populated at compile time, read-only later).
mod parking_lot_free {
    use super::super::df::UpMode;
    use super::super::upscale::Upscaler;
    use std::sync::{Arc, RwLock};
    type Key = (UpMode, UpMode, UpMode, i32, i32, i32);
    #[derive(Debug, Default)]
    pub struct Map(RwLock<Vec<(Key, Arc<Upscaler>)>>);
    impl Map {
        pub fn get(&self, k: Key) -> Arc<Upscaler> {
            if let Some(u) = self.0.read().unwrap().iter().find(|(kk, _)| *kk == k).map(|(_, u)| u.clone()) {
                return u;
            }
            let mut w = self.0.write().unwrap();
            if let Some(u) = w.iter().find(|(kk, _)| *kk == k).map(|(_, u)| u.clone()) {
                return u;
            }
            let u = Arc::new(Upscaler::new(k.0, k.1, k.2, k.3, k.4, k.5));
            w.push((k, u.clone()));
            u
        }
    }
}

impl UpscalerCache {
    pub fn get(&self, mx: UpMode, my: UpMode, mz: UpMode, cx: i32, cy: i32, cz: i32) -> Arc<Upscaler> {
        self.map.get((mx, my, mz, cx, cy, cz))
    }
}

#[derive(Debug)]
pub enum S {
    Const(f32),
    Noise { n: Arc<Noise>, xz: f64, y: f64 },
    ShiftedXz { sx: Sp, sz: Sp, n: Arc<Noise>, xz: f64, y: f64 },
    ShiftedXyz { sx: Sp, sy: Sp, sz: Sp, n: Arc<Noise>, xz: f64, y: f64 },
    ShiftB { n: Arc<Noise> },
    ConstAdd(Sp, f32),
    ConstSub(f32, Sp),
    ConstMul(Sp, f32),
    ConstDiv(f32, Sp),
    ConstMax(Sp, f32),
    ConstMin(Sp, f32),
    Add(Sp, Sp),
    Sub(Sp, Sp),
    Mul(Sp, Sp),
    Div(Sp, Sp),
    Max(Sp, Sp, f32),
    Min(Sp, Sp, f32),
    Unary(UnOp, Sp, f32),
    RoundInt(RoundOp, Sp),
    Round(RoundOp, Sp, Sp),
    PowConstBase(f64, Sp),
    PowConstExp(Sp, f64),
    Pow(Sp, Sp),
    Spline(Box<SplineS>),
    LerpConstFirst(Sp, f32, Sp),
    LerpConstSecond(Sp, Sp, f32),
    Lerp(Sp, Sp, Sp),
    Clamp(Sp, f32, f32),
    /// 26.3 `Mth.clamp` flavour.
    ClampMth(Sp, f32, f32),
    RangeChoiceConst(Sp, f32, f32, f32, f32),
    RangeChoice(Sp, f32, f32, Sp, Sp),
    IntervalSelect1(Sp, f32, Sp, Sp),
    IntervalSelect(Sp, Vec<f32>, Vec<Sp>),
    Cache(usize, Sp),
    UpscaleNN(Sp, i32, i32, i32),
    Upscale(Box<UpscaleS>),
    SliceX(Sp, i32),
    SliceY(Sp, i32),
    SliceZ(Sp, i32),
    SliceXz(Sp, i32, i32),
    FindTop(Sp, Sp, i32, i32),
    WarpConst(Sp, i32, i32, i32),
    WarpXz(Sp, Sp, Sp),
    Warp(Sp, Sp, Sp, Sp),
    Gradient { axis: Axis, kind: GradKind, from_value: f32, factor: f32 },
    Distance([i32; 3], Metric),
    EndIsland(Arc<super::noise::Gradient>),
    Interpolated { input: Sp, cxz: i32, cy: i32, inv_xz: f32, inv_y: f32 },
}

// ---------------------------------------------------------------------------------------
// SamplerContext

#[derive(Default)]
struct Cell {
    vol: Option<Vol>,
    buf: Vec<f32>,
    key: i64,
    value: f32,
}

/// Per-call scratch: cache cells + buffer pool. Never shared between threads.
pub struct Ctx {
    caching: bool,
    cells: Vec<Cell>,
    pool: Vec<Vec<f32>>,
}

impl Ctx {
    pub fn new(caching: bool) -> Ctx {
        Ctx { caching, cells: Vec::new(), pool: Vec::new() }
    }
    /// A scratch buffer of length `n` with unspecified contents (like the game's pooled
    /// `ScopedDensityBuffer`): every consumer overwrites it completely.
    #[inline]
    pub fn take(&mut self, n: usize) -> Vec<f32> {
        let mut v = self.pool.pop().unwrap_or_default();
        if v.len() >= n {
            v.truncate(n);
        } else {
            v.resize(n, 0.0);
        }
        v
    }
    #[inline]
    pub fn give(&mut self, v: Vec<f32>) {
        self.pool.push(v);
    }
    /// `clearCaches()`.
    pub fn clear(&mut self) {
        for c in &mut self.cells {
            if c.vol.is_some() {
                let b = std::mem::take(&mut c.buf);
                self.pool.push(b);
            }
            c.vol = None;
            c.value = f32::NAN;
        }
    }
    fn cell(&mut self, id: usize) -> &mut Cell {
        if id >= self.cells.len() {
            let n = (id + 1).div_ceil(16) * 16;
            self.cells.resize_with(n, || Cell { vol: None, buf: Vec::new(), key: 0, value: f32::NAN });
        }
        &mut self.cells[id]
    }
}

#[inline]
fn axis_choose(a: Axis, x: i32, y: i32, z: i32) -> i32 {
    match a {
        Axis::X => x,
        Axis::Y => y,
        Axis::Z => z,
    }
}

fn grad_compute(kind: &GradKind, from_value: f32, factor: f32, c: i32) -> f32 {
    match *kind {
        GradKind::Clamped { from, min, max } => from_value + (c.clamp(min, max) - from) as f32 * factor,
        GradKind::Repeat { from, range } => from_value + floor_mod(c - from, range) as f32 * factor,
        GradKind::Mirror { from, range } => {
            let rel = c - from;
            let tile = floor_div(rel, range);
            let local = rel - tile * range;
            if tile & 1 == 0 {
                from_value + local as f32 * factor
            } else {
                from_value + (range - local) as f32 * factor
            }
        }
    }
}

#[inline]
fn unary(op: UnOp, k: f32, v: f32) -> f32 {
    match op {
        UnOp::Abs => v.abs(),
        UnOp::Square => v * v,
        UnOp::Cube => v * v * v,
        UnOp::Sqrt => (v as f64).sqrt() as f32,
        UnOp::HalfNeg | UnOp::QuarterNeg => {
            if v > 0.0 { v } else { v * k }
        }
        UnOp::Recip => 1.0 / v,
        UnOp::Negate => -v,
        UnOp::Squeeze => squeeze(v),
        UnOp::Log => (v as f64).ln() as f32,
        UnOp::Sign => jsignum(v),
    }
}

#[inline]
fn round_mult(op: RoundOp, input: f32, multiple: f32) -> f32 {
    if multiple == 0.0 { input } else { round_to_integer(input / multiple, op) * multiple }
}

fn distance(m: Metric, dx: f32, dy: f32, dz: f32) -> f32 {
    match m {
        Metric::Euclidean => ((dx * dx + dy * dy + dz * dz) as f64).sqrt() as f32,
        Metric::EuclideanSq => dx * dx + dy * dy + dz * dz,
        Metric::Manhattan => dx.abs() + dy.abs() + dz.abs(),
        Metric::Chebyshev => jmax(jmax(dx.abs(), dy.abs()), dz.abs()),
    }
}

fn end_height(n: &super::noise::Gradient, section_x: i32, section_z: i32) -> f32 {
    let chunk_x = section_x / 2;
    let chunk_z = section_z / 2;
    let sub_x = section_x % 2;
    let sub_z = section_z % 2;
    let mut doffs = -100.0f32;
    for xo in -12..=12 {
        for zo in -12..=12 {
            let tx = (chunk_x + xo) as i64;
            let tz = (chunk_z + zo) as i64;
            if tx * tx + tz * tz > 4096 && n.simplex2(tx as f64, tz as f64) < -0.9 {
                let size = ((tx as f32).abs() * 3439.0 + (tz as f32).abs() * 147.0) % 13.0 + 9.0;
                let xd = (sub_x - xo * 2) as f32;
                let zd = (sub_z - zo * 2) as f32;
                let mut nd = 100.0 - (((xd * xd + zd * zd) as f64).sqrt() as f32) * size;
                nd = jclamp(nd, -100.0, 80.0);
                doffs = jmax(doffs, nd);
            }
        }
    }
    doffs
}

fn spline_eval(n: &SplineN, input: &mut dyn FnMut(usize) -> f32) -> f32 {
    match n {
        SplineN::Const(v) => *v,
        SplineN::Multi { coord, locations, values, derivatives } => {
            let x = input(*coord);
            if x.is_nan() {
                return f32::NAN;
            }
            let last = locations.len() - 1;
            let ext = |x: f32, i: usize, v: f32| if derivatives[i] == 0.0 { v } else { v + derivatives[i] * (x - locations[i]) };
            if x <= locations[0] {
                let v = spline_eval(&values[0], input);
                return ext(x, 0, v);
            }
            if x >= locations[last] {
                let v = spline_eval(&values[last], input);
                return ext(x, last, v);
            }
            let mut i2 = 1;
            while i2 < locations.len() - 1 && !(x < locations[i2]) {
                i2 += 1;
            }
            let i1 = i2 - 1;
            let x1 = locations[i1];
            let x2 = locations[i2];
            let y1 = spline_eval(&values[i1], input);
            let y2 = spline_eval(&values[i2], input);
            let dx = x2 - x1;
            let dy = y2 - y1;
            let t = (x - x1) / dx;
            let a = derivatives[i1] * dx - dy;
            let b = -derivatives[i2] * dx + dy;
            lerp(t, y1, y2) + t * (1.0 - t) * lerp(t, a, b)
        }
    }
}

impl S {
    // -------------------------------------------------------------------------------- scalar
    pub fn value(&self, c: &mut Ctx, x: i32, y: i32, z: i32) -> f32 {
        use S::*;
        match self {
            Const(v) => *v,
            Noise { n, xz, y: ys } => n.get(x as f64 * xz, y as f64 * ys, z as f64 * xz),
            ShiftedXz { sx, sz, n, xz, y: ys } => {
                let nx = x as f64 * xz + sx.value(c, x, y, z) as f64;
                let ny = y as f64 * ys;
                let nz = z as f64 * xz + sz.value(c, x, y, z) as f64;
                n.get(nx, ny, nz)
            }
            ShiftedXyz { sx, sy, sz, n, xz, y: ys } => {
                let nx = x as f64 * xz + sx.value(c, x, y, z) as f64;
                let ny = y as f64 * ys + sy.value(c, x, y, z) as f64;
                let nz = z as f64 * xz + sz.value(c, x, y, z) as f64;
                n.get(nx, ny, nz)
            }
            ShiftB { n } => n.get(z as f64 * 0.25, x as f64 * 0.25, 0.0) * 4.0,
            ConstAdd(a, k) => a.value(c, x, y, z) + *k,
            ConstSub(k, a) => *k - a.value(c, x, y, z),
            ConstMul(a, k) => a.value(c, x, y, z) * *k,
            ConstDiv(k, a) => *k / a.value(c, x, y, z),
            ConstMax(a, k) => jmax(a.value(c, x, y, z), *k),
            ConstMin(a, k) => jmin(a.value(c, x, y, z), *k),
            Add(a, b) => a.value(c, x, y, z) + b.value(c, x, y, z),
            Sub(a, b) => a.value(c, x, y, z) - b.value(c, x, y, z),
            Mul(a, b) => {
                let l = a.value(c, x, y, z);
                if l == 0.0 { 0.0 } else { l * b.value(c, x, y, z) }
            }
            Div(a, b) => {
                let l = a.value(c, x, y, z);
                if l == 0.0 { 0.0 } else { l / b.value(c, x, y, z) }
            }
            Max(a, b, rmax) => {
                let l = a.value(c, x, y, z);
                if l >= *rmax { l } else { jmax(l, b.value(c, x, y, z)) }
            }
            Min(a, b, rmin) => {
                let l = a.value(c, x, y, z);
                if l <= *rmin { l } else { jmin(l, b.value(c, x, y, z)) }
            }
            Unary(op, a, k) => unary(*op, *k, a.value(c, x, y, z)),
            RoundInt(op, a) => round_to_integer(a.value(c, x, y, z), *op),
            Round(op, a, m) => {
                let i = a.value(c, x, y, z);
                let mm = m.value(c, x, y, z);
                round_mult(*op, i, mm)
            }
            PowConstBase(b, e) => b.powf(e.value(c, x, y, z) as f64) as f32,
            PowConstExp(b, e) => (b.value(c, x, y, z) as f64).powf(*e) as f32,
            Pow(b, e) => {
                let bv = b.value(c, x, y, z);
                let ev = e.value(c, x, y, z);
                (bv as f64).powf(ev as f64) as f32
            }
            Spline(s) => {
                let mut cache = [f32::NAN; 32];
                let mut big: Vec<f32> = Vec::new();
                if s.coords.len() > 32 {
                    big = vec![f32::NAN; s.coords.len()];
                }
                let coords = &s.coords;
                let mut input = |i: usize| -> f32 {
                    let slot = if coords.len() > 32 { &mut big[i] } else { &mut cache[i] };
                    if !slot.is_nan() {
                        return *slot;
                    }
                    let v = coords[i].value(c, x, y, z);
                    *slot = v;
                    v
                };
                spline_eval(&s.root, &mut input)
            }
            LerpConstFirst(a, f, s) => {
                let al = a.value(c, x, y, z);
                if al == 0.0 {
                    *f
                } else if al == 1.0 {
                    s.value(c, x, y, z)
                } else {
                    lerp(al, *f, s.value(c, x, y, z))
                }
            }
            LerpConstSecond(a, f, s) => {
                let al = a.value(c, x, y, z);
                if al == 0.0 {
                    f.value(c, x, y, z)
                } else if al == 1.0 {
                    *s
                } else {
                    lerp(al, f.value(c, x, y, z), *s)
                }
            }
            Lerp(a, f, s) => {
                let al = a.value(c, x, y, z);
                if al == 0.0 {
                    f.value(c, x, y, z)
                } else if al == 1.0 {
                    s.value(c, x, y, z)
                } else {
                    let fv = f.value(c, x, y, z);
                    lerp(al, fv, s.value(c, x, y, z))
                }
            }
            Clamp(a, mn, mx) => jclamp(a.value(c, x, y, z), *mn, *mx),
            ClampMth(a, mn, mx) => mth_clamp(a.value(c, x, y, z), *mn, *mx),
            RangeChoiceConst(a, mn, mx, i, o) => {
                let v = a.value(c, x, y, z);
                if v >= *mn && v < *mx { *i } else { *o }
            }
            RangeChoice(a, mn, mx, i, o) => {
                let v = a.value(c, x, y, z);
                if v >= *mn && v < *mx { i.value(c, x, y, z) } else { o.value(c, x, y, z) }
            }
            IntervalSelect1(a, t, lo, hi) => {
                let v = a.value(c, x, y, z);
                if v < *t { lo.value(c, x, y, z) } else { hi.value(c, x, y, z) }
            }
            IntervalSelect(a, ts, fs) => {
                let v = a.value(c, x, y, z);
                fs[select_index(ts, fs.len(), v)].value(c, x, y, z)
            }
            Cache(id, input) => {
                if !c.caching {
                    return input.value(c, x, y, z);
                }
                let key = block_pos_as_long(x, y, z);
                {
                    let cell = c.cell(*id);
                    if cell.key == key && !cell.value.is_nan() {
                        return cell.value;
                    }
                    if let Some(v) = cell.vol {
                        if let Some(i) = v.index_of_block(x, y, z) {
                            return cell.buf[i];
                        }
                    }
                }
                let v = input.value(c, x, y, z);
                let cell = c.cell(*id);
                cell.key = key;
                cell.value = v;
                v
            }
            UpscaleNN(a, cx, cy, cz) => {
                let gx = floor_div(x, *cx) * cx;
                let gy = floor_div(y, *cy) * cy;
                let gz = floor_div(z, *cz) * cz;
                a.value(c, gx, gy, gz)
            }
            Upscale(u) => u.value(c, x, y, z),
            SliceX(a, k) => a.value(c, *k, y, z),
            SliceY(a, k) => a.value(c, x, *k, z),
            SliceZ(a, k) => a.value(c, x, y, *k),
            SliceXz(a, kx, kz) => a.value(c, *kx, y, *kz),
            FindTop(d, u, lb, ch) => {
                let ub = u.value(c, x, y, z);
                find_surface(c, d, *lb, *ch, x, z, ub) as f32
            }
            WarpConst(a, ox, oy, oz) => a.value(c, x + ox, y + oy, z + oz),
            WarpXz(a, ox, oz) => {
                let dx = ox.value(c, x, y, z) as i32;
                let dz = oz.value(c, x, y, z) as i32;
                a.value(c, x + dx, 0, z + dz)
            }
            Warp(a, ox, oy, oz) => {
                let dx = ox.value(c, x, y, z) as i32;
                let dy = oy.value(c, x, y, z) as i32;
                let dz = oz.value(c, x, y, z) as i32;
                a.value(c, x + dx, y + dy, z + dz)
            }
            Gradient { axis, kind, from_value, factor } => grad_compute(kind, *from_value, *factor, axis_choose(*axis, x, y, z)),
            Distance(p, m) => distance(*m, (p[0] - x) as f32, (p[1] - y) as f32, (p[2] - z) as f32),
            EndIsland(n) => (end_height(n, x / 8, z / 8) - 8.0) / 128.0,
            Interpolated { input, cxz, cy, inv_xz, inv_y } => interp_value(c, input, *cxz, *cy, *inv_xz, *inv_y, x, y, z),
        }
    }

    // -------------------------------------------------------------------------------- volume
    pub fn volume(&self, c: &mut Ctx, out: &mut [f32], v: &Vol) {
        use S::*;
        debug_assert_eq!(out.len(), v.size());
        match self {
            Const(k) => out.fill(*k),
            Noise { n, xz, y } => {
                out.fill(0.0);
                n.add_to_volume(out, v, *xz, *y, 1.0);
            }
            ShiftedXz { sx, sz, n, xz, y } => {
                sx.volume(c, out, v);
                let mut bz = c.take(v.size());
                sz.volume(c, &mut bz, v);
                let mut i = 0;
                for ix in 0..v.sx {
                    let bnx = v.bx(ix) as f64 * xz;
                    for iz in 0..v.sz {
                        let bnz = v.bz(iz) as f64 * xz;
                        for iy in 0..v.sy {
                            let nx = bnx + out[i] as f64;
                            let ny = v.by(iy) as f64 * y;
                            let nz = bnz + bz[i] as f64;
                            out[i] = n.get(nx, ny, nz);
                            i += 1;
                        }
                    }
                }
                c.give(bz);
            }
            ShiftedXyz { sx, sy, sz, n, xz, y } => {
                sx.volume(c, out, v);
                let mut by = c.take(v.size());
                sy.volume(c, &mut by, v);
                let mut bz = c.take(v.size());
                sz.volume(c, &mut bz, v);
                let mut i = 0;
                for ix in 0..v.sx {
                    let bnx = v.bx(ix) as f64 * xz;
                    for iz in 0..v.sz {
                        let bnz = v.bz(iz) as f64 * xz;
                        for iy in 0..v.sy {
                            let nx = bnx + out[i] as f64;
                            let ny = v.by(iy) as f64 * y + by[i] as f64;
                            let nz = bnz + bz[i] as f64;
                            out[i] = n.get(nx, ny, nz);
                            i += 1;
                        }
                    }
                }
                c.give(bz);
                c.give(by);
            }
            ShiftB { n } => {
                let tv = Vol::new(v.sz, v.sx, 1, v.mz, v.mx, 0, v.tz, v.tx, 1);
                let mut tb = c.take(tv.size());
                tb.fill(0.0);
                n.add_to_volume(&mut tb, &tv, 0.25, 0.25, 4.0);
                for ix in 0..v.sx {
                    for iz in 0..v.sz {
                        let val = tb[tv.idx(iz, ix, 0)];
                        let s = v.idx(ix, 0, iz);
                        out[s..s + v.sy as usize].fill(val);
                    }
                }
                c.give(tb);
            }
            ConstAdd(a, k) => {
                a.volume(c, out, v);
                for o in out.iter_mut() {
                    *o += *k;
                }
            }
            ConstSub(k, a) => {
                a.volume(c, out, v);
                for o in out.iter_mut() {
                    *o = *k - *o;
                }
            }
            ConstMul(a, k) => {
                a.volume(c, out, v);
                for o in out.iter_mut() {
                    *o *= *k;
                }
            }
            ConstDiv(k, a) => {
                a.volume(c, out, v);
                for o in out.iter_mut() {
                    *o = *k / *o;
                }
            }
            ConstMax(a, k) => {
                a.volume(c, out, v);
                for o in out.iter_mut() {
                    if *k > *o {
                        *o = *k;
                    }
                }
            }
            ConstMin(a, k) => {
                a.volume(c, out, v);
                for o in out.iter_mut() {
                    if *k < *o {
                        *o = *k;
                    }
                }
            }
            Add(a, b) => self.binary_volume(c, out, v, a, b, |l, r| l + r),
            Sub(a, b) => self.binary_volume(c, out, v, a, b, |l, r| l + -r),
            Mul(a, b) => self.binary_volume(c, out, v, a, b, |l, r| l * r),
            Div(a, b) => self.binary_volume(c, out, v, a, b, |l, r| l / r),
            Max(a, b, _) => self.binary_volume(c, out, v, a, b, |l, r| if r > l { r } else { l }),
            Min(a, b, _) => self.binary_volume(c, out, v, a, b, |l, r| if r < l { r } else { l }),
            Unary(op, a, k) => {
                a.volume(c, out, v);
                for o in out.iter_mut() {
                    *o = unary(*op, *k, *o);
                }
            }
            RoundInt(op, a) => {
                a.volume(c, out, v);
                for o in out.iter_mut() {
                    *o = round_to_integer(*o, *op);
                }
            }
            Round(op, a, m) => self.binary_volume(c, out, v, a, m, |i, mm| round_mult(*op, i, mm)),
            PowConstBase(b, e) => {
                e.volume(c, out, v);
                for o in out.iter_mut() {
                    *o = b.powf(*o as f64) as f32;
                }
            }
            PowConstExp(b, e) => {
                b.volume(c, out, v);
                for o in out.iter_mut() {
                    *o = (*o as f64).powf(*e) as f32;
                }
            }
            Pow(b, e) => self.binary_volume(c, out, v, b, e, |bb, ee| (bb as f64).powf(ee as f64) as f32),
            Spline(s) => {
                let n = v.size();
                let mut bufs: Vec<Option<Vec<f32>>> = (0..s.coords.len()).map(|_| None).collect();
                // The first coordinate buffer reuses the output buffer in the game; values are
                // read before being overwritten at each index, so a separate buffer is equivalent.
                for i in 0..n {
                    let mut input = |ci: usize| -> f32 {
                        if bufs[ci].is_none() {
                            let mut b = c.take(n);
                            s.coords[ci].volume(c, &mut b, v);
                            bufs[ci] = Some(b);
                        }
                        bufs[ci].as_ref().unwrap()[i]
                    };
                    out[i] = spline_eval(&s.root, &mut input);
                }
                for b in bufs.into_iter().flatten() {
                    c.give(b);
                }
            }
            LerpConstFirst(a, f, s) => {
                a.volume(c, out, v);
                let mut sb = c.take(v.size());
                s.volume(c, &mut sb, v);
                for (o, sv) in out.iter_mut().zip(sb.iter()) {
                    let al = *o;
                    *o = if al == 0.0 { *f } else if al == 1.0 { *sv } else { lerp(al, *f, *sv) };
                }
                c.give(sb);
            }
            LerpConstSecond(a, f, s) => {
                a.volume(c, out, v);
                let mut fb = c.take(v.size());
                f.volume(c, &mut fb, v);
                for (o, fv) in out.iter_mut().zip(fb.iter()) {
                    let al = *o;
                    *o = if al == 0.0 { *fv } else if al == 1.0 { *s } else { lerp(al, *fv, *s) };
                }
                c.give(fb);
            }
            Lerp(a, f, s) => {
                a.volume(c, out, v);
                let mut fb = c.take(v.size());
                f.volume(c, &mut fb, v);
                let mut sb = c.take(v.size());
                s.volume(c, &mut sb, v);
                for i in 0..out.len() {
                    let al = out[i];
                    out[i] = if al == 0.0 {
                        fb[i]
                    } else if al == 1.0 {
                        sb[i]
                    } else {
                        lerp(al, fb[i], sb[i])
                    };
                }
                c.give(sb);
                c.give(fb);
            }
            Clamp(a, mn, mx) => {
                a.volume(c, out, v);
                for o in out.iter_mut() {
                    *o = jclamp(*o, *mn, *mx);
                }
            }
            ClampMth(a, mn, mx) => {
                a.volume(c, out, v);
                for o in out.iter_mut() {
                    *o = mth_clamp(*o, *mn, *mx);
                }
            }
            RangeChoiceConst(a, mn, mx, iv, ov) => {
                a.volume(c, out, v);
                for o in out.iter_mut() {
                    *o = if *o >= *mn && *o < *mx { *iv } else { *ov };
                }
            }
            RangeChoice(a, mn, mx, iv, ov) => {
                let inr = |x: f32| x >= *mn && x < *mx;
                let mut ib = c.take(v.size());
                a.volume(c, &mut ib, v);
                let first = inr(ib[0]);
                if first { iv.volume(c, out, v) } else { ov.volume(c, out, v) }
                let mut i = 1;
                while i < ib.len() && first == inr(ib[i]) {
                    i += 1;
                }
                if i < ib.len() {
                    let mut other = c.take(v.size());
                    if first { ov.volume(c, &mut other, v) } else { iv.volume(c, &mut other, v) }
                    while i < ib.len() {
                        if first != inr(ib[i]) {
                            out[i] = other[i];
                        }
                        i += 1;
                    }
                    c.give(other);
                }
                c.give(ib);
            }
            IntervalSelect1(a, t, lo, hi) => {
                let below = |x: f32| x < *t;
                let mut ib = c.take(v.size());
                a.volume(c, &mut ib, v);
                let first = below(ib[0]);
                if first { lo.volume(c, out, v) } else { hi.volume(c, out, v) }
                let mut i = 1;
                while i < ib.len() && first == below(ib[i]) {
                    i += 1;
                }
                if i < ib.len() {
                    let mut other = c.take(v.size());
                    if first { hi.volume(c, &mut other, v) } else { lo.volume(c, &mut other, v) }
                    while i < ib.len() {
                        if first != below(ib[i]) {
                            out[i] = other[i];
                        }
                        i += 1;
                    }
                    c.give(other);
                }
                c.give(ib);
            }
            IntervalSelect(a, ts, fs) => {
                let mut ib = c.take(v.size());
                a.volume(c, &mut ib, v);
                let first = select_index(ts, fs.len(), ib[0]);
                fs[first].volume(c, out, v);
                let mut i = 1;
                while i < ib.len() && select_index(ts, fs.len(), ib[i]) == first {
                    i += 1;
                }
                if i < ib.len() {
                    let mut bufs: Vec<Option<Vec<f32>>> = (0..fs.len()).map(|_| None).collect();
                    while i < ib.len() {
                        let si = select_index(ts, fs.len(), ib[i]);
                        if si != first {
                            if bufs[si].is_none() {
                                let mut b = c.take(v.size());
                                fs[si].volume(c, &mut b, v);
                                bufs[si] = Some(b);
                            }
                            out[i] = bufs[si].as_ref().unwrap()[i];
                        }
                        i += 1;
                    }
                    for b in bufs.into_iter().flatten() {
                        c.give(b);
                    }
                }
                c.give(ib);
            }
            Cache(id, input) => {
                if !c.caching {
                    input.volume(c, out, v);
                    return;
                }
                let hit = {
                    let cell = c.cell(*id);
                    cell.vol == Some(*v)
                };
                if !hit {
                    let mut b = {
                        let cell = c.cell(*id);
                        cell.vol = None;
                        std::mem::take(&mut cell.buf)
                    };
                    b.clear();
                    b.resize(v.size(), 0.0);
                    input.volume(c, &mut b, v);
                    let cell = c.cell(*id);
                    cell.buf = b;
                    cell.vol = Some(*v);
                }
                let cell = &c.cells[*id];
                out.copy_from_slice(&cell.buf);
            }
            UpscaleNN(a, cx, cy, cz) => {
                if v.fits_on_grid(*cx, *cy, *cz) {
                    a.volume(c, out, v);
                } else {
                    let cv = Vol::new(
                        floor_div(v.max_bx(), *cx) - floor_div(v.mx, *cx) + 1,
                        floor_div(v.max_by(), *cy) - floor_div(v.my, *cy) + 1,
                        floor_div(v.max_bz(), *cz) - floor_div(v.mz, *cz) + 1,
                        floor_div(v.mx, *cx) * cx,
                        floor_div(v.my, *cy) * cy,
                        floor_div(v.mz, *cz) * cz,
                        *cx,
                        *cy,
                        *cz,
                    );
                    let mut cb = c.take(cv.size());
                    a.volume(c, &mut cb, &cv);
                    nn_upscale(out, v, &cv, &cb, *cx, *cy, *cz);
                    c.give(cb);
                }
            }
            Upscale(u) => u.volume(c, out, v),
            SliceX(a, k) => {
                if v.sx == 1 && v.mx == *k {
                    a.volume(c, out, v);
                } else {
                    let iv = Vol::new(1, v.sy, v.sz, *k, v.my, v.mz, v.tx, v.ty, v.tz);
                    let n = iv.size();
                    a.volume(c, &mut out[..n], &iv);
                    let mut i = n;
                    while i < v.size() {
                        out.copy_within(0..n, i);
                        i += n;
                    }
                }
            }
            SliceXz(a, kx, kz) => {
                if v.sx == 1 && v.sz == 1 && v.mx == *kx && v.mz == *kz {
                    a.volume(c, out, v);
                } else {
                    let iv = Vol::new(1, v.sy, 1, *kx, v.my, *kz, v.tx, v.ty, v.tz);
                    let n = v.sy as usize;
                    a.volume(c, &mut out[..n], &iv);
                    let mut i = n;
                    while i < v.size() {
                        out.copy_within(0..n, i);
                        i += n;
                    }
                }
            }
            SliceY(a, k) => {
                if v.sy == 1 && v.my == *k {
                    a.volume(c, out, v);
                } else {
                    let iv = Vol::new(v.sx, 1, v.sz, v.mx, *k, v.mz, v.tx, v.ty, v.tz);
                    let mut ib = c.take(iv.size());
                    a.volume(c, &mut ib, &iv);
                    let sy = v.sy as usize;
                    for (i, val) in ib.iter().enumerate() {
                        out[i * sy..(i + 1) * sy].fill(*val);
                    }
                    c.give(ib);
                }
            }
            SliceZ(a, k) => {
                if v.sz == 1 && v.mz == *k {
                    a.volume(c, out, v);
                } else {
                    let iv = Vol::new(v.sx, v.sy, 1, v.mx, v.my, *k, v.tx, v.ty, v.tz);
                    let mut ib = c.take(iv.size());
                    a.volume(c, &mut ib, &iv);
                    let sy = v.sy as usize;
                    let mut oi = 0;
                    for ix in 0..v.sx as usize {
                        let ii = ix * sy;
                        for _ in 0..v.sz {
                            out[oi..oi + sy].copy_from_slice(&ib[ii..ii + sy]);
                            oi += sy;
                        }
                    }
                    c.give(ib);
                }
            }
            FindTop(d, u, lb, ch) => {
                assert!(v.sy == 1, "find_top_surface sampled with sizeY != 1");
                u.volume(c, out, v);
                let mut i = 0;
                for ix in 0..v.sx {
                    let bx = v.bx(ix);
                    for iz in 0..v.sz {
                        let bz = v.bz(iz);
                        let ub = out[i];
                        out[i] = find_surface(c, d, *lb, *ch, bx, bz, ub) as f32;
                        i += 1;
                    }
                }
            }
            WarpConst(a, ox, oy, oz) => {
                let nv = Vol::new(v.sx, v.sy, v.sz, v.mx + ox, v.my + oy, v.mz + oz, v.tx, v.ty, v.tz);
                a.volume(c, out, &nv);
            }
            WarpXz(a, ox, oz) => warp_volume(c, out, v, a, ox, None, oz),
            Warp(a, ox, oy, oz) => warp_volume(c, out, v, a, ox, Some(oy), oz),
            Gradient { axis, kind, from_value, factor } => match axis {
                Axis::X => {
                    let st = v.stride_x();
                    for ix in 0..v.sx {
                        let val = grad_compute(kind, *from_value, *factor, v.bx(ix));
                        let s = v.idx(ix, 0, 0);
                        out[s..s + st].fill(val);
                    }
                }
                Axis::Y => {
                    for iy in 0..v.sy {
                        let val = grad_compute(kind, *from_value, *factor, v.by(iy));
                        for ix in 0..v.sx {
                            for iz in 0..v.sz {
                                out[v.idx(ix, iy, iz)] = val;
                            }
                        }
                    }
                }
                Axis::Z => {
                    for iz in 0..v.sz {
                        let val = grad_compute(kind, *from_value, *factor, v.bz(iz));
                        for ix in 0..v.sx {
                            let s = v.idx(ix, 0, iz);
                            out[s..s + v.sy as usize].fill(val);
                        }
                    }
                }
            },
            Distance(..) => self.naive_volume(c, out, v),
            EndIsland(_) => {
                for ix in 0..v.sx {
                    let bx = v.bx(ix);
                    for iz in 0..v.sz {
                        let bz = v.bz(iz);
                        let val = self.value(c, bx, 0, bz);
                        let s = v.idx(ix, 0, iz);
                        out[s..s + v.sy as usize].fill(val);
                    }
                }
            }
            Interpolated { input, cxz, cy, inv_xz, inv_y } => interp_volume(c, out, v, input, *cxz, *cy, *inv_xz, *inv_y),
        }
    }

    #[inline]
    fn binary_volume(&self, c: &mut Ctx, out: &mut [f32], v: &Vol, a: &Sp, b: &Sp, f: impl Fn(f32, f32) -> f32) {
        a.volume(c, out, v);
        let mut rb = c.take(v.size());
        b.volume(c, &mut rb, v);
        for (o, r) in out.iter_mut().zip(rb.iter()) {
            *o = f(*o, *r);
        }
        c.give(rb);
    }

    fn naive_volume(&self, c: &mut Ctx, out: &mut [f32], v: &Vol) {
        let mut i = 0;
        for ix in 0..v.sx {
            let bx = v.bx(ix);
            for iz in 0..v.sz {
                let bz = v.bz(iz);
                for iy in 0..v.sy {
                    out[i] = self.value(c, bx, v.by(iy), bz);
                    i += 1;
                }
            }
        }
    }
}

/// 26.3 `Mth.clamp(float value, float min, float max)`.
#[inline]
pub fn mth_clamp(v: f32, min: f32, max: f32) -> f32 {
    if v < min { min } else { jmin(v, max) }
}

#[inline]
fn select_index(ts: &[f32], n: usize, v: f32) -> usize {
    for (i, t) in ts.iter().enumerate() {
        if v < *t {
            return i;
        }
    }
    n - 1
}

fn find_surface(c: &mut Ctx, d: &Sp, lb: i32, ch: i32, x: i32, z: i32, ub: f32) -> i32 {
    let top = floor_f32(ub / ch as f32) * ch;
    if top <= lb {
        return lb;
    }
    let mut y = top;
    while y >= lb {
        if d.value(c, x, y, z) > 0.0 {
            return y;
        }
        y -= ch;
    }
    lb
}

fn nn_upscale(out: &mut [f32], v: &Vol, cv: &Vol, cb: &[f32], csx: i32, csy: i32, csz: i32) {
    let fx = floor_mod(v.mx, csx);
    let fy = floor_mod(v.my, csy);
    let fz = floor_mod(v.mz, csz);
    let mut idx = 0;
    let mut cell_x = 0;
    let mut xin = fx;
    for _ in 0..v.sx {
        let mut cell_z = 0;
        let mut zin = fz;
        for _ in 0..v.sz {
            let mut yin = fy;
            let mut ci = cv.idx(cell_x, 0, cell_z);
            let mut cval = cb[ci];
            for _ in 0..v.sy {
                if yin >= csy {
                    let step = yin / csy;
                    ci += step as usize;
                    yin -= step * csy;
                    cval = cb[ci];
                }
                out[idx] = cval;
                idx += 1;
                yin += v.ty;
            }
            zin += v.tz;
            if zin >= csz {
                let step = zin / csz;
                cell_z += step;
                zin -= step * csz;
            }
        }
        xin += v.tx;
        if xin >= csx {
            let step = xin / csx;
            cell_x += step;
            xin -= step * csx;
        }
    }
}

fn warp_volume(c: &mut Ctx, out: &mut [f32], v: &Vol, a: &Sp, ox: &Sp, oy: Option<&Sp>, oz: &Sp) {
    let n = v.size();
    let mut cx = vec![0i32; n];
    let mut cy = vec![0i32; n];
    let mut cz = vec![0i32; n];
    let (mut minx, mut miny, mut minz) = (i32::MAX, i32::MAX, i32::MAX);
    let (mut maxx, mut maxy, mut maxz) = (i32::MIN, i32::MIN, i32::MIN);
    ox.volume(c, out, v);
    let mut i = 0;
    for ix in 0..v.sx {
        let bx = v.bx(ix);
        for _ in 0..v.stride_x() {
            let ix2 = bx + out[i] as i32;
            minx = minx.min(ix2);
            maxx = maxx.max(ix2);
            cx[i] = ix2;
            i += 1;
        }
    }
    if let Some(oy) = oy {
        oy.volume(c, out, v);
        let mut i = 0;
        for _ in 0..(v.sx * v.sz) {
            for iy in 0..v.sy {
                let iy2 = v.by(iy) + out[i] as i32;
                miny = miny.min(iy2);
                maxy = maxy.max(iy2);
                cy[i] = iy2;
                i += 1;
            }
        }
    } else {
        miny = 0;
        maxy = 0;
    }
    oz.volume(c, out, v);
    let mut i = 0;
    for _ in 0..v.sx {
        for iz in 0..v.sz {
            let bz = v.bz(iz);
            for _ in 0..v.sy {
                let iz2 = bz + out[i] as i32;
                minz = minz.min(iz2);
                maxz = maxz.max(iz2);
                cz[i] = iz2;
                i += 1;
            }
        }
    }
    let sx = maxx as i64 - minx as i64 + 1;
    let sy = maxy as i64 - miny as i64 + 1;
    let sz = maxz as i64 - minz as i64 + 1;
    let naive = match sx.checked_mul(sy).and_then(|p| p.checked_mul(sz)) {
        Some(cnt) => cnt > i32::MAX as i64 || cnt > n as i64 * 16,
        None => false,
    };
    if naive {
        for i in 0..n {
            out[i] = a.value(c, cx[i], if oy.is_some() { cy[i] } else { 0 }, cz[i]);
        }
    } else {
        let iv = Vol::unit(sx as i32, sy as i32, sz as i32, minx, miny, minz);
        let mut ib = c.take(iv.size());
        a.volume(c, &mut ib, &iv);
        for i in 0..n {
            let yy = if oy.is_some() { cy[i] - miny } else { 0 };
            out[i] = ib[iv.idx(cx[i] - minx, yy, cz[i] - minz)];
        }
        c.give(ib);
    }
}

impl UpscaleS {
    fn value(&self, c: &mut Ctx, x: i32, y: i32, z: i32) -> f32 {
        let xi = floor_mod(x, self.x.cell);
        let yi = floor_mod(y, self.y.cell);
        let zi = floor_mod(z, self.z.cell);
        if xi == 0
            && self.x.mode.exact_on_vertex()
            && yi == 0
            && self.y.mode.exact_on_vertex()
            && zi == 0
            && self.z.mode.exact_on_vertex()
        {
            return self.input.value(c, x, y, z);
        }
        let v = Vol::new(
            self.x.mode.sample_count(),
            self.y.mode.sample_count(),
            self.z.mode.sample_count(),
            x - xi - self.x.mode.samples_before() * self.x.cell,
            y - yi - self.y.mode.samples_before() * self.y.cell,
            z - zi - self.z.mode.samples_before() * self.z.cell,
            self.x.cell,
            self.y.cell,
            self.z.cell,
        );
        let mut b = c.take(v.size());
        self.input.volume(c, &mut b, &v);
        let r = self.up.upscale_value(xi as usize, yi as usize, zi as usize, &b);
        c.give(b);
        r
    }

    fn volume(&self, c: &mut Ctx, out: &mut [f32], v: &Vol) {
        let px = plan(self.x, v.mx, v.sx, v.tx);
        let py = plan(self.y, v.my, v.sy, v.ty);
        let pz = plan(self.z, v.mz, v.sz, v.tz);
        if let (Some(px), Some(py), Some(pz)) = (px, py, pz) {
            self.sample_and_upscale(c, out, v, &px, &py, &pz);
        } else {
            let bv = Vol::unit((v.sx - 1) * v.tx + 1, (v.sy - 1) * v.ty + 1, (v.sz - 1) * v.tz + 1, v.mx, v.my, v.mz);
            let mut bb = c.take(bv.size());
            let px = plan(self.x, bv.mx, bv.sx, 1).expect("plan");
            let py = plan(self.y, bv.my, bv.sy, 1).expect("plan");
            let pz = plan(self.z, bv.mz, bv.sz, 1).expect("plan");
            self.sample_and_upscale(c, &mut bb, &bv, &px, &py, &pz);
            for ix in 0..v.sx {
                for iz in 0..v.sz {
                    for iy in 0..v.sy {
                        out[v.idx(ix, iy, iz)] = bb[bv.idx(ix * v.tx, iy * v.ty, iz * v.tz)];
                    }
                }
            }
            c.give(bb);
        }
    }

    fn sample_and_upscale(&self, c: &mut Ctx, out: &mut [f32], v: &Vol, x: &AxisPlan, y: &AxisPlan, z: &AxisPlan) {
        if x.exactly_aligned && y.exactly_aligned && z.exactly_aligned {
            self.input.volume(c, out, v);
            return;
        }
        let cv = Vol::new(
            x.cell_sample_count,
            y.cell_sample_count,
            z.cell_sample_count,
            x.cell_sample_min_block,
            y.cell_sample_min_block,
            z.cell_sample_min_block,
            x.cell_sample_step,
            y.cell_sample_step,
            z.cell_sample_step,
        );
        let mut cb = c.take(cv.size());
        self.input.volume(c, &mut cb, &cv);
        let up = self.cache.get(x.mode, y.mode, z.mode, x.cell_size, y.cell_size, z.cell_size);
        let mut tm = super::prof::start();
        up.do_upscale(x, y, z, out, v, &cb, &cv);
        tm.lap(7);
        c.give(cb);
    }
}

// ---------------------------------------------------------------------------------------
// 26.3 `interpolated`

#[allow(clippy::too_many_arguments)]
fn interp_value(c: &mut Ctx, input: &Sp, cxz: i32, cy: i32, _inv_xz: f32, _inv_y: f32, x: i32, y: i32, z: i32) -> f32 {
    let xi = floor_mod(x, cxz);
    let yi = floor_mod(y, cy);
    let zi = floor_mod(z, cxz);
    if xi == 0 && yi == 0 && zi == 0 {
        return input.value(c, x, y, z);
    }
    let v = Vol::new(2, 2, 2, x - xi, y - yi, z - zi, cxz, cy, cxz);
    let mut b = c.take(8);
    input.volume(c, &mut b, &v);
    let r = lerp3(
        xi as f32 / cxz as f32,
        yi as f32 / cy as f32,
        zi as f32 / cxz as f32,
        b[v.idx(0, 0, 0)],
        b[v.idx(1, 0, 0)],
        b[v.idx(0, 1, 0)],
        b[v.idx(1, 1, 0)],
        b[v.idx(0, 0, 1)],
        b[v.idx(1, 0, 1)],
        b[v.idx(0, 1, 1)],
        b[v.idx(1, 1, 1)],
    );
    c.give(b);
    r
}

#[allow(clippy::too_many_arguments)]
fn interp_volume(c: &mut Ctx, out: &mut [f32], v: &Vol, input: &Sp, cxz: i32, cy: i32, inv_xz: f32, inv_y: f32) {
    let aligned = (v.tx == cxz || v.sx == 1)
        && (v.ty == cy || v.sy == 1)
        && (v.tz == cxz || v.sz == 1)
        && floor_mod(v.mx, cxz) == 0
        && floor_mod(v.my, cy) == 0
        && floor_mod(v.mz, cxz) == 0;
    if aligned {
        input.volume(c, out, v);
    } else if v.tx == 1 && v.ty == 1 && v.tz == 1 {
        interp_block_step(c, out, v, input, cxz, cy, inv_xz, inv_y);
    } else {
        let bv = Vol::unit(v.sx * v.tx, v.sy * v.ty, v.sz * v.tz, v.mx, v.my, v.mz);
        let mut bb = c.take(bv.size());
        interp_block_step(c, &mut bb, &bv, input, cxz, cy, inv_xz, inv_y);
        for iz in 0..v.sz {
            for ix in 0..v.sx {
                for iy in 0..v.sy {
                    out[v.idx(ix, iy, iz)] = bb[bv.idx(ix * v.tx, iy * v.ty, iz * v.tz)];
                }
            }
        }
        c.give(bb);
    }
}

#[allow(clippy::too_many_arguments)]
fn interp_block_step(c: &mut Ctx, out: &mut [f32], v: &Vol, input: &Sp, cxz: i32, cy: i32, inv_xz: f32, inv_y: f32) {
    // 26.3 maxBlock = min + size*step - 1.
    let max_bx = v.mx + v.sx * v.tx - 1;
    let max_by = v.my + v.sy * v.ty - 1;
    let max_bz = v.mz + v.sz * v.tz - 1;
    let min_cx = floor_div(v.mx, cxz);
    let min_cy = floor_div(v.my, cy);
    let min_cz = floor_div(v.mz, cxz);
    let ccx = floor_div(max_bx, cxz) - min_cx + 1;
    let ccy = floor_div(max_by, cy) - min_cy + 1;
    let ccz = floor_div(max_bz, cxz) - min_cz + 1;
    let cv = Vol::new(
        if floor_mod(max_bx, cxz) == 0 { ccx } else { ccx + 1 },
        if floor_mod(max_by, cy) == 0 { ccy } else { ccy + 1 },
        if floor_mod(max_bz, cxz) == 0 { ccz } else { ccz + 1 },
        min_cx * cxz,
        min_cy * cy,
        min_cz * cxz,
        cxz,
        cy,
        cxz,
    );
    let mut cb = c.take(cv.size());
    input.volume(c, &mut cb, &cv);
    for cell_z in 0..ccz {
        let ncz = (cell_z + 1).min(cv.sz - 1);
        for cell_x in 0..ccx {
            let ncx = (cell_x + 1).min(cv.sx - 1);
            let mut v000 = cb[cv.idx(cell_x, 0, cell_z)];
            let mut v100 = cb[cv.idx(ncx, 0, cell_z)];
            let mut v001 = cb[cv.idx(cell_x, 0, ncz)];
            let mut v101 = cb[cv.idx(ncx, 0, ncz)];
            for cell_y in 0..ccy {
                let ncy = (cell_y + 1).min(cv.sy - 1);
                let v010 = cb[cv.idx(cell_x, ncy, cell_z)];
                let v110 = cb[cv.idx(ncx, ncy, cell_z)];
                let v011 = cb[cv.idx(cell_x, ncy, ncz)];
                let v111 = cb[cv.idx(ncx, ncy, ncz)];
                interp_fill_cell(
                    out, v, &cv, cxz, cy, inv_xz, inv_y, cell_x, cell_y, cell_z, v000, v100, v010, v110, v001, v101, v011, v111,
                );
                v000 = v010;
                v100 = v110;
                v001 = v011;
                v101 = v111;
            }
        }
    }
    c.give(cb);
}

#[allow(clippy::too_many_arguments)]
fn interp_fill_cell(
    out: &mut [f32],
    v: &Vol,
    cv: &Vol,
    cxz: i32,
    cy: i32,
    inv_xz: f32,
    inv_y: f32,
    cell_x: i32,
    cell_y: i32,
    cell_z: i32,
    v000: f32,
    v100: f32,
    v010: f32,
    v110: f32,
    v001: f32,
    v101: f32,
    v011: f32,
    v111: f32,
) {
    super::interp26_3::fill_cell(
        out, v, cv, cxz, cy, inv_xz, inv_y, cell_x, cell_y, cell_z, v000, v100, v010, v110, v001, v101, v011, v111,
    );
}
