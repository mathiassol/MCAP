//! `DensityFunctionCompiler` port: reference inlining, cache deduplication
//! (`PreparedCache`), the `SLICE_UNIFORM_AXES` rewrite and sampler compilation.

use super::df::*;
use super::interval::Interval;
use super::noise::{blended_fbm, NormalNoise, NormalParams};
use super::sampler::*;
use crate::rng::{AnyPositional, AnyRandom, LegacyRandom};
use mcap_core::DataPack;
use parking_lot::Mutex;
use std::collections::HashMap;
use std::sync::Arc;

/// Version differences inside the density-function pipeline.
#[derive(Copy, Clone, Debug)]
pub struct Flavor {
    /// 26.4+: clamp elision by range, `Math.clamp` instead of `Mth.clamp`.
    pub v26_4: bool,
}

pub struct NoiseRegistry {
    pack: Arc<DataPack>,
    seed: i64,
    random: AnyPositional,
    params: Mutex<HashMap<Arc<str>, Arc<NormalNoise>>>,
    instances: Mutex<HashMap<Arc<str>, Arc<super::noise::Noise>>>,
}

impl NoiseRegistry {
    pub fn new(pack: Arc<DataPack>, seed: i64, random: AnyPositional) -> NoiseRegistry {
        NoiseRegistry { pack, seed, random, params: Mutex::new(HashMap::new()), instances: Mutex::new(HashMap::new()) }
    }

    pub fn def(&self, name: &str) -> Arc<NormalNoise> {
        if let Some(n) = self.params.lock().get(name) {
            return n.clone();
        }
        let p = self
            .pack
            .get("worldgen/noise", name)
            .and_then(|v| NormalParams::parse(&v))
            .unwrap_or_else(|| {
                log_missing("noise", name);
                NormalParams {
                    base_amplitude: 1.0,
                    base_octave: 0,
                    octave_count: 1,
                    normalize: super::noise::Normalization::Enabled,
                    amplitude_modifiers: vec![],
                }
            });
        let n = Arc::new(NormalNoise::new(p));
        self.params.lock().insert(Arc::from(name), n.clone());
        n
    }

    /// `RandomState.getOrCreateNoise` (+ the legacy nether biome special cases).
    pub fn instance(&self, name: &str) -> Arc<super::noise::Noise> {
        if let Some(n) = self.instances.lock().get(name) {
            return n.clone();
        }
        let def = self.def(name);
        let noise = match name {
            "minecraft:nether/temperature" => {
                let mut r = AnyRandom::Legacy(LegacyRandom::new(self.seed));
                def.create_legacy_nether(&mut r)
            }
            "minecraft:nether/vegetation" => {
                let mut r = AnyRandom::Legacy(LegacyRandom::new(self.seed.wrapping_add(1)));
                def.create_legacy_nether(&mut r)
            }
            _ => {
                let mut r = self.random.from_hash_of(name);
                def.create(&mut r)
            }
        };
        let n = Arc::new(noise);
        self.instances.lock().insert(Arc::from(name), n.clone());
        n
    }
}

fn log_missing(kind: &str, name: &str) {
    eprintln!("[mcap-worldgen v26] missing {kind} '{name}', using a placeholder");
}

pub struct Compiler {
    pack: Arc<DataPack>,
    pub flavor: Flavor,
    pub noises: Arc<NoiseRegistry>,
    random: AnyPositional,
    legacy: bool,
    seed: i64,
    pub anchors: AnchorCtx,
    functions: Mutex<HashMap<Arc<str>, DfP>>,
    prepared: HashMap<DfP, Arc<Prepared>>,
    next_cache: usize,
    compiled: HashMap<DfP, Sp>,
    pub upscalers: Arc<UpscalerCache>,
}

impl Resolver for Compiler {
    fn resolve(&self, name: &str) -> DfP {
        self.function(name)
    }
    fn noise_range(&self, name: &str) -> Interval {
        self.noises.def(name).range
    }
    fn anchors(&self) -> AnchorCtx {
        self.anchors
    }
}

impl Compiler {
    pub fn new(
        pack: Arc<DataPack>,
        flavor: Flavor,
        noises: Arc<NoiseRegistry>,
        random: AnyPositional,
        legacy: bool,
        seed: i64,
        anchors: AnchorCtx,
    ) -> Compiler {
        Compiler {
            pack,
            flavor,
            noises,
            random,
            legacy,
            seed,
            anchors,
            functions: Mutex::new(HashMap::new()),
            prepared: HashMap::new(),
            next_cache: 0,
            compiled: HashMap::new(),
            upscalers: Arc::new(UpscalerCache::default()),
        }
    }

    pub fn cache_count(&self) -> usize {
        self.next_cache
    }

    /// A registry density function by id (parsed once).
    pub fn function(&self, name: &str) -> DfP {
        if let Some(f) = self.functions.lock().get(name) {
            return f.clone();
        }
        let f = match self.pack.get("worldgen/density_function", name) {
            Some(v) => parse(&v).unwrap_or_else(|e| {
                eprintln!("[mcap-worldgen v26] density function '{name}': {e}");
                konst(0.0)
            }),
            None => {
                log_missing("density_function", name);
                konst(0.0)
            }
        };
        self.functions.lock().insert(Arc::from(name), f.clone());
        f
    }

    /// `getSampler(function)`: optimise and compile (memoised by structure).
    pub fn sampler(&mut self, f: &DfP) -> Sp {
        if let Some(s) = self.compiled.get(f) {
            return s.clone();
        }
        let opt = self.optimize(f);
        let s = self.compile(&opt);
        self.compiled.insert(f.clone(), s.clone());
        s
    }

    fn optimize(&mut self, f: &DfP) -> DfP {
        let a = self.inline_cache(f);
        self.slice_rule(7, &a)
    }

    fn inline_cache(&mut self, f: &DfP) -> DfP {
        let mut f = f.clone();
        while let Df::Ref(n) = &*f {
            f = self.function(n);
        }
        if let Df::Cache(input) = &*f {
            return self.reuse_or_prepare(input);
        }
        let mut rule = |c: &DfP| self.inline_cache(c);
        match f.map_children(&mut rule) {
            Some(n) => Arc::new(n),
            None => f,
        }
    }

    fn reuse_or_prepare(&mut self, input: &DfP) -> DfP {
        if let Some(p) = self.prepared.get(input) {
            return Arc::new(Df::Prepared(p.clone()));
        }
        let id = self.next_cache;
        self.next_cache += 1;
        let opt = self.optimize(input);
        let inner = self.compile(&opt);
        let p = Arc::new(Prepared {
            id,
            range: opt.range(self),
            axes: opt.domain_axes(self),
            sampler: Arc::new(S::Cache(id, inner)),
        });
        self.prepared.insert(input.clone(), p.clone());
        Arc::new(Df::Prepared(p))
    }

    fn slice_rule(&self, parent: u8, f: &DfP) -> DfP {
        if matches!(&**f, Df::Const(_)) {
            return f.clone();
        }
        let axes = f.domain_axes(self);
        if parent == axes {
            let mut r = |c: &DfP| self.slice_rule(parent, c);
            return match f.map_children(&mut r) {
                Some(n) => Arc::new(n),
                None => f.clone(),
            };
        }
        let mut r = |c: &DfP| self.slice_rule(axes, c);
        let nf = match f.map_children(&mut r) {
            Some(n) => Arc::new(n),
            None => f.clone(),
        };
        let removed = parent & !axes;
        remove_axes(nf, removed)
    }

    // ------------------------------------------------------------------------- compilation

    fn compile(&mut self, f: &DfP) -> Sp {
        use Df::*;
        let s = match &**f {
            Const(v) => S::Const(v.0),
            Ref(n) => {
                let g = self.function(n);
                return self.compile(&g);
            }
            BlendAlpha => S::Const(1.0),
            BlendOffset | Beardifier => S::Const(0.0),
            Noise { noise, xz, y, sx, sy, sz } => {
                let n = self.noises.instance(noise);
                let zero = |d: &DfP| matches!(&**d, Const(F(v)) if v.to_bits() == 0);
                if zero(sx) && zero(sy) && zero(sz) {
                    S::Noise { n, xz: xz.0, y: y.0 }
                } else {
                    let csx = self.compile(sx);
                    let csz = self.compile(sz);
                    if zero(sy) {
                        S::ShiftedXz { sx: csx, sz: csz, n, xz: xz.0, y: y.0 }
                    } else {
                        let csy = self.compile(sy);
                        S::ShiftedXyz { sx: csx, sy: csy, sz: csz, n, xz: xz.0, y: y.0 }
                    }
                }
            }
            EndIslands => {
                let mut r = LegacyRandom::new(self.seed);
                crate::rng::Random::consume_count(&mut r, 17292);
                S::EndIsland(Arc::new(super::noise::Gradient::new(&mut r, 0.0)))
            }
            Distance { p, metric } => S::Distance(*p, *metric),
            Gradient { axis, tiling, from, to, fv, tv } => {
                let res = |c: &GCoord| match c {
                    GCoord::Abs(v) => *v,
                    GCoord::Anchor(a) => a.resolve(&self.anchors),
                };
                let fc = res(from);
                let mut tc = res(to);
                if fc == tc {
                    tc = fc + 1;
                }
                let range = tc - fc;
                let factor = (tv.0 - fv.0) / range as f32;
                let kind = match tiling {
                    Tiling::Clamp => GradKind::Clamped { from: fc, min: fc.min(tc), max: fc.max(tc) },
                    Tiling::Repeat => GradKind::Repeat { from: fc, range },
                    Tiling::Mirror => GradKind::Mirror { from: fc, range },
                };
                S::Gradient { axis: *axis, kind, from_value: fv.0, factor }
            }
            ShiftA(n) => {
                let n = self.noises.instance(n);
                S::ConstMul(Arc::new(S::Noise { n, xz: 0.25, y: 0.0 }), 4.0)
            }
            Shift(n) => {
                let n = self.noises.instance(n);
                S::ConstMul(Arc::new(S::Noise { n, xz: 0.25, y: 0.25 }), 4.0)
            }
            ShiftB(n) => S::ShiftB { n: self.noises.instance(n) },
            Unary(op, i) => {
                let ci = self.compile(i);
                let k = match op {
                    UnOp::HalfNeg => 0.5,
                    UnOp::QuarterNeg => 0.25,
                    _ => 0.0,
                };
                S::Unary(*op, ci, k)
            }
            Round(op, i, m) => {
                let ci = self.compile(i);
                if matches!(&**m, Const(F(v)) if *v == 1.0) {
                    S::RoundInt(*op, ci)
                } else {
                    let cm = self.compile(m);
                    S::Round(*op, ci, cm)
                }
            }
            // `x + beardifier`: our beardifier is always empty (0); `x + 0` differs from `x`
            // only for -0, which no consumer (density sign tests, aquifer barriers) can see.
            Binary(BinOp::Add, l, r) if matches!(&**r, Beardifier) => return self.compile(l),
            Binary(BinOp::Add, l, r) if matches!(&**l, Beardifier) => return self.compile(r),
            Binary(op, l, r) => {
                let cl = self.compile(l);
                let cr = self.compile(r);
                let lc = if let Const(F(v)) = &**l { Some(*v) } else { None };
                let rc = if let Const(F(v)) = &**r { Some(*v) } else { None };
                match op {
                    BinOp::Add => match (lc, rc) {
                        (Some(k), _) => S::ConstAdd(cr, k),
                        (None, Some(k)) => S::ConstAdd(cl, k),
                        _ => S::Add(cl, cr),
                    },
                    BinOp::Sub => match (lc, rc) {
                        (Some(k), _) => S::ConstSub(k, cr),
                        (None, Some(k)) => S::ConstAdd(cl, -k),
                        _ => S::Sub(cl, cr),
                    },
                    BinOp::Mul => match (lc, rc) {
                        (Some(k), _) => S::ConstMul(cr, k),
                        (None, Some(k)) => S::ConstMul(cl, k),
                        _ => S::Mul(cl, cr),
                    },
                    BinOp::Div => match (lc, rc) {
                        (Some(k), _) => S::ConstDiv(k, cr),
                        (None, Some(k)) => S::ConstMul(cl, 1.0 / k),
                        _ => S::Div(cl, cr),
                    },
                    BinOp::Min => {
                        let (lr, rr) = (l.range(self), r.range(self));
                        if lr.max < rr.min {
                            return cl;
                        } else if rr.max < lr.min {
                            return cr;
                        } else if let Some(k) = lc {
                            S::ConstMin(cr, k)
                        } else if let Some(k) = rc {
                            S::ConstMin(cl, k)
                        } else {
                            S::Min(cl, cr, rr.min)
                        }
                    }
                    BinOp::Max => {
                        let (lr, rr) = (l.range(self), r.range(self));
                        if lr.min > rr.max {
                            return cl;
                        } else if rr.min > lr.max {
                            return cr;
                        } else if let Some(k) = lc {
                            S::ConstMax(cr, k)
                        } else if let Some(k) = rc {
                            S::ConstMax(cl, k)
                        } else {
                            S::Max(cl, cr, rr.max)
                        }
                    }
                }
            }
            Pow(b, e) => {
                let cb = self.compile(b);
                let ce = self.compile(e);
                if let Const(F(bv)) = &**b {
                    S::PowConstBase(*bv as f64, ce)
                } else if let Const(F(ev)) = &**e {
                    let a = ev.abs();
                    let special = if a == 0.5 {
                        Some(Arc::new(S::Unary(UnOp::Sqrt, cb.clone(), 0.0)))
                    } else if a == 1.0 {
                        Some(cb.clone())
                    } else if a == 2.0 {
                        Some(Arc::new(S::Unary(UnOp::Square, cb.clone(), 0.0)))
                    } else if a == 3.0 {
                        Some(Arc::new(S::Unary(UnOp::Cube, cb.clone(), 0.0)))
                    } else {
                        None
                    };
                    match special {
                        None => S::PowConstExp(cb, *ev as f64),
                        Some(sp) if *ev >= 0.0 => return sp,
                        Some(sp) => S::Unary(UnOp::Recip, sp, 0.0),
                    }
                } else {
                    S::Pow(cb, ce)
                }
            }
            Spline(sp) => match &**sp {
                super::df::Spline::Const(v) => S::Const(v.0),
                m => {
                    let mut coords: Vec<Sp> = Vec::new();
                    let mut index: HashMap<DfP, usize> = HashMap::new();
                    let root = self.compile_spline(m, &mut coords, &mut index);
                    S::Spline(Box::new(SplineS { root, coords }))
                }
            },
            Lerp(a, fst, snd) => {
                let ca = self.compile(a);
                let cf = self.compile(fst);
                let cs = self.compile(snd);
                if let Const(F(v)) = &**fst {
                    S::LerpConstFirst(ca, *v, cs)
                } else if let Const(F(v)) = &**snd {
                    S::LerpConstSecond(ca, cf, *v)
                } else {
                    S::Lerp(ca, cf, cs)
                }
            }
            Clamp(i, mn, mx) => {
                let ci = self.compile(i);
                if !self.flavor.v26_4 {
                    S::ClampMth(ci, mn.0, mx.0)
                } else {
                    let ir = i.range(self);
                    if mn.0 <= ir.min && mx.0 >= ir.max {
                        return ci;
                    } else if mx.0 >= ir.max {
                        S::ConstMax(ci, mn.0)
                    } else if mn.0 <= ir.min {
                        S::ConstMin(ci, mx.0)
                    } else {
                        S::Clamp(ci, mn.0, mx.0)
                    }
                }
            }
            RangeChoice(i, mn, mx, a, b) => {
                let ci = self.compile(i);
                if let (Const(F(av)), Const(F(bv))) = (&**a, &**b) {
                    S::RangeChoiceConst(ci, mn.0, mx.0, *av, *bv)
                } else {
                    let ca = self.compile(a);
                    let cb = self.compile(b);
                    S::RangeChoice(ci, mn.0, mx.0, ca, cb)
                }
            }
            IntervalSelect(i, ts, fs) => {
                let ci = self.compile(i);
                if ts.len() == 1 {
                    let lo = self.compile(&fs[0]);
                    let hi = self.compile(fs.last().unwrap());
                    S::IntervalSelect1(ci, ts[0].0, lo, hi)
                } else {
                    let cfs = fs.iter().map(|f| self.compile(f)).collect();
                    S::IntervalSelect(ci, ts.iter().map(|t| t.0).collect(), cfs)
                }
            }
            Cache(_) => panic!("cache must be prepared before compilation"),
            BlendDensity(i) => return self.compile(i),
            Upscale(i, x, y, z) => {
                let ci = self.compile(i);
                if x.mode == UpMode::Nearest && y.mode == UpMode::Nearest && z.mode == UpMode::Nearest {
                    S::UpscaleNN(ci, x.cell, y.cell, z.cell)
                } else {
                    let up = self.upscalers.get(x.mode, y.mode, z.mode, x.cell, y.cell, z.cell);
                    S::Upscale(Box::new(UpscaleS { input: ci, up, x: *x, y: *y, z: *z, cache: self.upscalers.clone() }))
                }
            }
            Slice(ax, k, i) => {
                if let Slice(iax, ik, ii) = &**i {
                    if (*ax == Axis::X && *iax == Axis::Z) || (*ax == Axis::Z && *iax == Axis::X) {
                        let (x, z) = if *ax == Axis::X { (*k, *ik) } else { (*ik, *k) };
                        let c = self.compile(ii);
                        return Arc::new(S::SliceXz(c, x, z));
                    }
                }
                let ci = self.compile(i);
                match ax {
                    Axis::X => S::SliceX(ci, *k),
                    Axis::Y => S::SliceY(ci, *k),
                    Axis::Z => S::SliceZ(ci, *k),
                }
            }
            FindTop(d, u, lb, ch) => {
                let cd = self.compile(d);
                let cu = self.compile(u);
                S::SliceY(Arc::new(S::FindTop(cd, cu, *lb, *ch)), 0)
            }
            Warp(i, ox, oy, oz) => {
                let ci = self.compile(i);
                if let (Const(F(a)), Const(F(b)), Const(F(c))) = (&**ox, &**oy, &**oz) {
                    S::WarpConst(ci, *a as i32, *b as i32, *c as i32)
                } else {
                    let cx = self.compile(ox);
                    let cz = self.compile(oz);
                    if i.domain_axes(self) & AX_Y == 0 {
                        S::WarpXz(ci, cx, cz)
                    } else {
                        let cy = self.compile(oy);
                        S::Warp(ci, cx, cy, cz)
                    }
                }
            }
            OldBlended { xz_scale, y_scale, xz_factor, y_factor, smear } => {
                let mut r = if self.legacy {
                    AnyRandom::Legacy(LegacyRandom::new(self.seed))
                } else {
                    self.random.from_hash_of("minecraft:terrain")
                };
                let y_mul = 684.412 * y_scale.0;
                let xz_mul = 684.412 * xz_scale.0;
                let limit_smear = y_mul * smear.0;
                let main_smear = limit_smear / y_factor.0;
                let min = blended_fbm(&mut r, -15, limit_smear, 0.99998474f32 as f64);
                let max = blended_fbm(&mut r, -15, limit_smear, 0.99998474f32 as f64);
                let main = blended_fbm(&mut r, -7, main_smear, 12.75);
                let n = |s| Arc::new(super::noise::Noise::Stack(s));
                let min_s = Arc::new(S::Noise { n: n(min), xz: xz_mul, y: y_mul });
                let max_s = Arc::new(S::Noise { n: n(max), xz: xz_mul, y: y_mul });
                let main_s = Arc::new(S::Noise { n: n(main), xz: xz_mul / xz_factor.0, y: y_mul / y_factor.0 });
                let choice = Arc::new(S::Clamp(Arc::new(S::ConstAdd(main_s, 0.5)), 0.0, 1.0));
                S::Lerp(choice, min_s, max_s)
            }
            Prepared(p) => return p.sampler.clone(),
            Interpolated(i, cxz, cy) => {
                let ci = self.compile(i);
                S::Interpolated { input: ci, cxz: *cxz, cy: *cy, inv_xz: 1.0 / *cxz as f32, inv_y: 1.0 / *cy as f32 }
            }
        };
        Arc::new(s)
    }

    fn compile_spline(&mut self, s: &super::df::Spline, coords: &mut Vec<Sp>, index: &mut HashMap<DfP, usize>) -> SplineN {
        match s {
            super::df::Spline::Const(v) => SplineN::Const(v.0),
            super::df::Spline::Multi { coord, locations, values, derivatives } => {
                let ci = match index.get(coord) {
                    Some(i) => *i,
                    None => {
                        let c = self.compile(coord);
                        coords.push(c);
                        index.insert(coord.clone(), coords.len() - 1);
                        coords.len() - 1
                    }
                };
                SplineN::Multi {
                    coord: ci,
                    locations: locations.iter().map(|f| f.0).collect(),
                    values: values.iter().map(|v| self.compile_spline(v, coords, index)).collect(),
                    derivatives: derivatives.iter().map(|f| f.0).collect(),
                }
            }
        }
    }
}

fn existing_removed(f: &DfP) -> u8 {
    let mut a = 0;
    let mut cur = f.clone();
    while let Df::Slice(ax, _, i) = &*cur {
        a |= ax.bit();
        let n = i.clone();
        cur = n;
    }
    a
}

fn remove_axes(mut f: DfP, axes: u8) -> DfP {
    let filtered = axes & !existing_removed(&f);
    if filtered & AX_X != 0 {
        f = Arc::new(Df::Slice(Axis::X, 0, f));
    }
    if filtered & AX_Z != 0 {
        f = Arc::new(Df::Slice(Axis::Z, 0, f));
    }
    if filtered & AX_Y != 0 {
        f = Arc::new(Df::Slice(Axis::Y, 0, f));
    }
    f
}
