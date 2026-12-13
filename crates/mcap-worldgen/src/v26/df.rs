//! Density-function AST for the 26.x registry format (`worldgen/density_function`).
//!
//! Mirrors the game's record types closely: structural equality matters because the
//! game deduplicates caches and spline coordinates by `equals`.

use super::interval::{Interval, INFINITE};
use super::sampler::Sp;
use serde_json::Value;
use std::hash::{Hash, Hasher};
use std::sync::Arc;

/// f32 compared/hashed by bits (Java `Float.compare` semantics for record equality).
#[derive(Copy, Clone, Debug)]
pub struct F(pub f32);
impl PartialEq for F {
    fn eq(&self, o: &F) -> bool {
        self.0.to_bits() == o.0.to_bits() || (self.0.is_nan() && o.0.is_nan())
    }
}
impl Eq for F {}
impl Hash for F {
    fn hash<H: Hasher>(&self, h: &mut H) {
        if self.0.is_nan() { 0x7fc0_0000u32.hash(h) } else { self.0.to_bits().hash(h) }
    }
}

#[derive(Copy, Clone, Debug)]
pub struct D(pub f64);
impl PartialEq for D {
    fn eq(&self, o: &D) -> bool {
        self.0.to_bits() == o.0.to_bits() || (self.0.is_nan() && o.0.is_nan())
    }
}
impl Eq for D {}
impl Hash for D {
    fn hash<H: Hasher>(&self, h: &mut H) {
        self.0.to_bits().hash(h)
    }
}

pub type DfP = Arc<Df>;

pub const AX_X: u8 = 1;
pub const AX_Y: u8 = 2;
pub const AX_Z: u8 = 4;

#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash)]
pub enum Axis {
    X,
    Y,
    Z,
}
impl Axis {
    pub fn bit(self) -> u8 {
        match self {
            Axis::X => AX_X,
            Axis::Y => AX_Y,
            Axis::Z => AX_Z,
        }
    }
    fn parse(s: &str) -> Option<Axis> {
        match s {
            "x" => Some(Axis::X),
            "y" => Some(Axis::Y),
            "z" => Some(Axis::Z),
            _ => None,
        }
    }
}

#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash)]
pub enum Anchor {
    Absolute(i32),
    AboveBottom(i32),
    BelowTop(i32),
    RelSea(i32),
}

#[derive(Copy, Clone, Debug)]
pub struct AnchorCtx {
    pub min_y: i32,
    pub height: i32,
    pub sea_level: i32,
}

impl Anchor {
    pub fn parse(v: &Value) -> Option<Anchor> {
        let o = v.as_object()?;
        let (k, n) = o.iter().next()?;
        let n = n.as_i64()? as i32;
        Some(match k.as_str() {
            "absolute" => Anchor::Absolute(n),
            "above_bottom" => Anchor::AboveBottom(n),
            "below_top" => Anchor::BelowTop(n),
            "relative_to_sea_level" => Anchor::RelSea(n),
            _ => return None,
        })
    }
    pub fn resolve(self, c: &AnchorCtx) -> i32 {
        match self {
            Anchor::Absolute(n) => n,
            Anchor::AboveBottom(n) => c.min_y + n,
            Anchor::BelowTop(n) => c.min_y + c.height - 1 - n,
            Anchor::RelSea(n) => c.sea_level + n,
        }
    }
}

#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash)]
pub enum GCoord {
    Abs(i32),
    Anchor(Anchor),
}

#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash)]
pub enum Tiling {
    Clamp,
    Repeat,
    Mirror,
}

#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash)]
pub enum Metric {
    Euclidean,
    EuclideanSq,
    Manhattan,
    Chebyshev,
}

#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash)]
pub enum UnOp {
    Abs,
    Square,
    Cube,
    Sqrt,
    HalfNeg,
    QuarterNeg,
    Recip,
    Negate,
    Squeeze,
    Log,
    Sign,
}

#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash)]
pub enum RoundOp {
    Floor,
    Round,
    Ceil,
    Truncate,
}

#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash)]
pub enum BinOp {
    Add,
    Sub,
    Mul,
    Div,
    Min,
    Max,
}

#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash)]
pub enum UpMode {
    Nearest,
    Linear,
    Cosine,
    Cubic,
    BSpline,
}
impl UpMode {
    pub fn samples_before(self) -> i32 {
        match self {
            UpMode::Cubic | UpMode::BSpline => 1,
            _ => 0,
        }
    }
    pub fn samples_after(self) -> i32 {
        match self {
            UpMode::Nearest => 0,
            UpMode::Linear | UpMode::Cosine => 1,
            UpMode::Cubic | UpMode::BSpline => 2,
        }
    }
    pub fn exact_on_vertex(self) -> bool {
        !matches!(self, UpMode::BSpline)
    }
    pub fn sample_count(self) -> i32 {
        self.samples_before() + 1 + self.samples_after()
    }
}

#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash)]
pub struct UpAxis {
    pub mode: UpMode,
    pub cell: i32,
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum Spline {
    Const(F),
    Multi { coord: DfP, locations: Vec<F>, values: Vec<Spline>, derivatives: Vec<F> },
}

/// A deduplicated, compiled cache (`DensityFunctionCompiler.PreparedCache`).
#[derive(Debug)]
pub struct Prepared {
    pub id: usize,
    pub range: Interval,
    pub axes: u8,
    pub sampler: Sp,
}
impl PartialEq for Prepared {
    fn eq(&self, o: &Prepared) -> bool {
        self.id == o.id
    }
}
impl Eq for Prepared {}
impl Hash for Prepared {
    fn hash<H: Hasher>(&self, h: &mut H) {
        self.id.hash(h)
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum Df {
    Const(F),
    Ref(Arc<str>),
    BlendAlpha,
    BlendOffset,
    Beardifier,
    Noise { noise: Arc<str>, xz: D, y: D, sx: DfP, sy: DfP, sz: DfP },
    EndIslands,
    Distance { p: [i32; 3], metric: Metric },
    Gradient { axis: Axis, tiling: Tiling, from: GCoord, to: GCoord, fv: F, tv: F },
    ShiftA(Arc<str>),
    ShiftB(Arc<str>),
    Shift(Arc<str>),
    Unary(UnOp, DfP),
    Round(RoundOp, DfP, DfP),
    Binary(BinOp, DfP, DfP),
    Pow(DfP, DfP),
    Spline(Arc<Spline>),
    Lerp(DfP, DfP, DfP),
    Clamp(DfP, F, F),
    RangeChoice(DfP, F, F, DfP, DfP),
    IntervalSelect(DfP, Vec<F>, Vec<DfP>),
    Cache(DfP),
    BlendDensity(DfP),
    Upscale(DfP, UpAxis, UpAxis, UpAxis),
    Slice(Axis, i32, DfP),
    FindTop(DfP, DfP, i32, i32),
    Warp(DfP, DfP, DfP, DfP),
    OldBlended { xz_scale: D, y_scale: D, xz_factor: D, y_factor: D, smear: D },
    Prepared(Arc<Prepared>),
    /// 26.3 `interpolated` (cell_size_xz, cell_size_y).
    Interpolated(DfP, i32, i32),
}

pub fn konst(v: f32) -> DfP {
    Arc::new(Df::Const(F(v)))
}

pub fn ns(id: &str) -> Arc<str> {
    if id.contains(':') { Arc::from(id) } else { Arc::from(format!("minecraft:{id}").as_str()) }
}

fn f32_of(v: &Value) -> Option<f32> {
    v.as_f64().map(|x| x as f32)
}

fn field<'a>(o: &'a Value, k: &str) -> Result<&'a Value, String> {
    o.get(k).ok_or_else(|| format!("missing field '{k}' in {}", short(o)))
}

fn short(v: &Value) -> String {
    let s = v.to_string();
    if s.len() > 160 { format!("{}...", &s[..160]) } else { s }
}

/// Parse a density function (inline object, constant or reference string).
pub fn parse(v: &Value) -> Result<DfP, String> {
    match v {
        Value::Number(n) => Ok(konst(n.as_f64().unwrap_or(0.0) as f32)),
        Value::String(s) => Ok(Arc::new(Df::Ref(ns(s)))),
        Value::Object(_) => parse_obj(v),
        _ => Err(format!("bad density function {}", short(v))),
    }
}

fn opt_df(o: &Value, k: &str) -> Result<DfP, String> {
    match o.get(k) {
        Some(v) => parse(v),
        None => Ok(konst(0.0)),
    }
}

fn parse_obj(o: &Value) -> Result<DfP, String> {
    let ty = o.get("type").and_then(Value::as_str).ok_or_else(|| format!("no type: {}", short(o)))?;
    let ty = ty.strip_prefix("minecraft:").unwrap_or(ty);
    let f = |k: &str| -> Result<DfP, String> { parse(field(o, k)?) };
    let fl = |k: &str| -> Result<f32, String> { f32_of(field(o, k)?).ok_or_else(|| format!("bad float {k}")) };
    let fd = |k: &str| -> Result<f64, String> { field(o, k)?.as_f64().ok_or_else(|| format!("bad double {k}")) };
    let fi = |k: &str| -> Result<i32, String> { Ok(field(o, k)?.as_i64().ok_or_else(|| format!("bad int {k}"))? as i32) };
    let noise_name = |k: &str| -> Result<Arc<str>, String> {
        match field(o, k)? {
            Value::String(s) => Ok(ns(s)),
            other => Err(format!("inline noise definitions are not supported: {}", short(other))),
        }
    };
    let unary = |op: UnOp| -> Result<DfP, String> { Ok(Arc::new(Df::Unary(op, f("input")?))) };
    let binary = |op: BinOp| -> Result<DfP, String> { Ok(Arc::new(Df::Binary(op, f("left")?, f("right")?))) };
    let round = |op: RoundOp| -> Result<DfP, String> {
        let m = match o.get("multiple") {
            Some(v) => parse(v)?,
            None => konst(1.0),
        };
        Ok(Arc::new(Df::Round(op, f("input")?, m)))
    };
    let d = match ty {
        "constant" => Df::Const(F(fl("value")?)),
        "blend_alpha" => Df::BlendAlpha,
        "blend_offset" => Df::BlendOffset,
        "beardifier" => Df::Beardifier,
        "noise" => Df::Noise {
            noise: noise_name("noise")?,
            xz: D(fd("xz_scale")?),
            y: D(fd("y_scale")?),
            sx: opt_df(o, "shift_x")?,
            sy: opt_df(o, "shift_y")?,
            sz: opt_df(o, "shift_z")?,
        },
        "end_outer_islands" => Df::EndIslands,
        "distance_to_point" => {
            let p = field(o, "point")?.as_array().ok_or("bad point")?;
            let g = |i: usize| p.get(i).and_then(Value::as_i64).unwrap_or(0) as i32;
            let metric = match field(o, "metric")?.as_str().unwrap_or("") {
                "euclidean" => Metric::Euclidean,
                "euclidean_squared" => Metric::EuclideanSq,
                "manhattan" => Metric::Manhattan,
                "chebyshev" => Metric::Chebyshev,
                m => return Err(format!("bad metric {m}")),
            };
            Df::Distance { p: [g(0), g(1), g(2)], metric }
        }
        "gradient" => {
            let axis = Axis::parse(field(o, "axis")?.as_str().unwrap_or("")).ok_or("bad axis")?;
            let tiling = match o.get("tiling").and_then(Value::as_str).unwrap_or("clamp_to_edge") {
                "repeat" => Tiling::Repeat,
                "mirrored_repeat" => Tiling::Mirror,
                _ => Tiling::Clamp,
            };
            let coord = |k: &str| -> Result<GCoord, String> {
                let v = field(o, k)?;
                if let Some(n) = v.as_i64() {
                    Ok(GCoord::Abs(n as i32))
                } else {
                    Anchor::parse(v).map(GCoord::Anchor).ok_or_else(|| format!("bad coordinate {k}"))
                }
            };
            Df::Gradient { axis, tiling, from: coord("from_coordinate")?, to: coord("to_coordinate")?, fv: F(fl("from_value")?), tv: F(fl("to_value")?) }
        }
        "shift_a" => Df::ShiftA(noise_name("noise")?),
        "shift_b" => Df::ShiftB(noise_name("noise")?),
        "shift" => Df::Shift(noise_name("noise")?),
        "abs" => return unary(UnOp::Abs),
        "square" => return unary(UnOp::Square),
        "cube" => return unary(UnOp::Cube),
        "sqrt" => return unary(UnOp::Sqrt),
        "half_negative" => return unary(UnOp::HalfNeg),
        "quarter_negative" => return unary(UnOp::QuarterNeg),
        "reciprocal" => return unary(UnOp::Recip),
        "negate" => return unary(UnOp::Negate),
        "squeeze" => return unary(UnOp::Squeeze),
        "log" => return unary(UnOp::Log),
        "sign" => return unary(UnOp::Sign),
        "floor" => return round(RoundOp::Floor),
        "round" => return round(RoundOp::Round),
        "ceil" => return round(RoundOp::Ceil),
        "truncate" => return round(RoundOp::Truncate),
        "add" => return binary(BinOp::Add),
        "sub" => return binary(BinOp::Sub),
        "mul" => return binary(BinOp::Mul),
        "div" => return binary(BinOp::Div),
        "min" => return binary(BinOp::Min),
        "max" => return binary(BinOp::Max),
        "pow" => Df::Pow(f("base")?, f("exponent")?),
        "spline" => Df::Spline(Arc::new(parse_spline(field(o, "spline")?)?)),
        "lerp" => Df::Lerp(f("alpha")?, f("first")?, f("second")?),
        "clamp" => Df::Clamp(f("input")?, F(fl("min")?), F(fl("max")?)),
        "range_choice" => Df::RangeChoice(
            f("input")?,
            F(fl("min_inclusive")?),
            F(fl("max_exclusive")?),
            f("when_in_range")?,
            f("when_out_of_range")?,
        ),
        "interval_select" => {
            let th = field(o, "thresholds")?.as_array().ok_or("bad thresholds")?;
            let fs = field(o, "functions")?.as_array().ok_or("bad functions")?;
            Df::IntervalSelect(
                f("input")?,
                th.iter().map(|t| F(t.as_f64().unwrap_or(0.0) as f32)).collect(),
                fs.iter().map(parse).collect::<Result<_, _>>()?,
            )
        }
        "cache" => Df::Cache(f("input")?),
        "blend_density" => Df::BlendDensity(f("input")?),
        "upscale" => {
            let ax = |k: &str| -> Result<UpAxis, String> {
                let a = field(o, k)?;
                let mode = match a.get("mode").and_then(Value::as_str).unwrap_or("") {
                    "nearest_neighbor" => UpMode::Nearest,
                    "interpolate_linear" => UpMode::Linear,
                    "interpolate_cosine" => UpMode::Cosine,
                    "interpolate_cubic" => UpMode::Cubic,
                    "b_spline_cubic" => UpMode::BSpline,
                    m => return Err(format!("bad upscale mode {m}")),
                };
                Ok(UpAxis { mode, cell: a.get("cell_size").and_then(Value::as_i64).unwrap_or(1) as i32 })
            };
            Df::Upscale(f("input")?, ax("x")?, ax("y")?, ax("z")?)
        }
        "slice" => Df::Slice(
            Axis::parse(field(o, "axis")?.as_str().unwrap_or("")).ok_or("bad axis")?,
            fi("coordinate")?,
            f("input")?,
        ),
        "find_top_surface" => Df::FindTop(f("density")?, f("upper_bound")?, fi("lower_bound")?, fi("cell_height")?),
        "domain_warp" => Df::Warp(f("input")?, opt_df(o, "offset_x")?, opt_df(o, "offset_y")?, opt_df(o, "offset_z")?),
        "old_blended_noise" => Df::OldBlended {
            xz_scale: D(fd("xz_scale")?),
            y_scale: D(fd("y_scale")?),
            xz_factor: D(fd("xz_factor")?),
            y_factor: D(fd("y_factor")?),
            smear: D(fd("smear_scale_multiplier")?),
        },
        "interpolated" => Df::Interpolated(f("input")?, fi("cell_size_xz")?, fi("cell_size_y")?),
        other => return Err(format!("unsupported density function type '{other}'")),
    };
    Ok(Arc::new(d))
}

pub fn parse_spline(v: &Value) -> Result<Spline, String> {
    if let Some(n) = v.as_f64() {
        return Ok(Spline::Const(F(n as f32)));
    }
    let coord = parse(field(v, "coordinate")?)?;
    let pts = field(v, "points")?.as_array().ok_or("bad points")?;
    let mut locations = Vec::new();
    let mut values = Vec::new();
    let mut derivatives = Vec::new();
    for p in pts {
        locations.push(F(f32_of(field(p, "location")?).ok_or("bad location")?));
        values.push(parse_spline(field(p, "value")?)?);
        derivatives.push(F(f32_of(field(p, "derivative")?).ok_or("bad derivative")?));
    }
    if locations.is_empty() {
        return Err("empty spline".into());
    }
    Ok(Spline::Multi { coord, locations, values, derivatives })
}

// ---------------------------------------------------------------------------------------
// Ranges & domain axes (need access to the noise registry and referenced functions).

pub trait Resolver {
    fn resolve(&self, name: &str) -> DfP;
    fn noise_range(&self, name: &str) -> Interval;
    fn anchors(&self) -> AnchorCtx;
}

impl Df {
    pub fn domain_axes(&self, r: &dyn Resolver) -> u8 {
        use Df::*;
        match self {
            Const(_) => 0,
            Ref(n) => r.resolve(n).domain_axes(r),
            BlendAlpha | BlendOffset => 5,
            Beardifier => 7,
            Noise { xz, y, sx, sy, sz, .. } => {
                let mut a = 7u8;
                if y.0 == 0.0 {
                    a &= !AX_Y;
                }
                if xz.0 == 0.0 {
                    a &= !(AX_X | AX_Z);
                }
                a | sx.domain_axes(r) | sy.domain_axes(r) | sz.domain_axes(r)
            }
            EndIslands => 5,
            Distance { .. } => 7,
            Gradient { axis, .. } => axis.bit(),
            ShiftA(_) | ShiftB(_) => 5,
            Shift(_) => 7,
            Unary(_, i) | Clamp(i, ..) | Cache(i) | BlendDensity(i) | Upscale(i, ..) | Interpolated(i, ..) => i.domain_axes(r),
            Round(_, a, b) | Binary(_, a, b) | Pow(a, b) => a.domain_axes(r) | b.domain_axes(r),
            Spline(s) => {
                let mut a = 0u8;
                spline_for_each_coord(s, &mut |c| a |= c.domain_axes(r));
                a
            }
            Lerp(a, b, c) => a.domain_axes(r) | b.domain_axes(r) | c.domain_axes(r),
            RangeChoice(i, _, _, a, b) => i.domain_axes(r) | a.domain_axes(r) | b.domain_axes(r),
            IntervalSelect(i, _, fs) => fs.iter().fold(i.domain_axes(r), |a, f| a | f.domain_axes(r)),
            Slice(ax, _, i) => i.domain_axes(r) & !ax.bit(),
            FindTop(d, u, ..) => (d.domain_axes(r) | u.domain_axes(r)) & !AX_Y,
            Warp(i, x, y, z) => i.domain_axes(r) | x.domain_axes(r) | y.domain_axes(r) | z.domain_axes(r),
            OldBlended { .. } => 7,
            Prepared(p) => p.axes,
        }
    }

    pub fn range(&self, r: &dyn Resolver) -> Interval {
        use Df::*;
        match self {
            Const(v) => Interval::exact(v.0),
            Ref(n) => r.resolve(n).range(r),
            BlendAlpha => Interval::of(0.0, 1.0),
            BlendOffset | Beardifier => INFINITE,
            Noise { noise, .. } => r.noise_range(noise),
            EndIslands => Interval::of(-0.84375, 0.5625),
            Distance { .. } => Interval::of(0.0, f32::INFINITY),
            Gradient { fv, tv, .. } => Interval::encapsulating2(fv.0, tv.0),
            ShiftA(n) | ShiftB(n) | Shift(n) => Interval::mul(r.noise_range(n), Interval::exact(4.0)),
            Unary(op, i) => {
                let ir = i.range(r);
                match op {
                    UnOp::Abs => Interval::abs(ir),
                    UnOp::Square => Interval::square(ir),
                    UnOp::Cube => Interval::map_monotonic(ir, |x| x * x * x),
                    UnOp::Sqrt => Interval::pow(ir, Interval::exact(0.5)),
                    UnOp::HalfNeg => Interval::map_monotonic(ir, |x| if x > 0.0 { x } else { x * 0.5 }),
                    UnOp::QuarterNeg => Interval::map_monotonic(ir, |x| if x > 0.0 { x } else { x * 0.25 }),
                    UnOp::Recip => Interval::reciprocal(ir),
                    UnOp::Negate => Interval::sub(Interval::exact(0.0), ir),
                    UnOp::Squeeze => Interval::map_monotonic(ir, squeeze),
                    UnOp::Log => Interval::log(ir),
                    UnOp::Sign => Interval::sign(ir),
                }
            }
            Round(op, i, m) => {
                let mr = m.range(r);
                let op = *op;
                Interval::mul(Interval::map_monotonic(Interval::div(i.range(r), mr), move |v| round_to_integer(v, op)), mr)
            }
            Binary(op, a, b) => {
                let (l, rr) = (a.range(r), b.range(r));
                match op {
                    BinOp::Add => Interval::add(l, rr),
                    BinOp::Sub => Interval::sub(l, rr),
                    BinOp::Mul => Interval::mul(l, rr),
                    BinOp::Div => Interval::div(l, rr),
                    BinOp::Min => Interval::min_of(l, rr),
                    BinOp::Max => Interval::max_of(l, rr),
                }
            }
            Pow(b, e) => Interval::pow(b.range(r), e.range(r)),
            Spline(s) => spline_range(s, r),
            Lerp(a, b, c) => Interval::lerp(a.range(r), b.range(r), c.range(r)),
            Clamp(i, mn, mx) => Interval::clamp(i.range(r), mn.0, mx.0),
            RangeChoice(_, _, _, a, b) => Interval::encapsulating_list(&[a.range(r), b.range(r)]),
            IntervalSelect(_, _, fs) => Interval::encapsulating_list(&fs.iter().map(|f| f.range(r)).collect::<Vec<_>>()),
            Cache(i) | BlendDensity(i) | Slice(_, _, i) | Warp(i, ..) | Interpolated(i, ..) => i.range(r),
            Upscale(i, x, y, z) => {
                let mut rg = i.range(r);
                rg = super::upscale::modify_range(rg, z.cell, z.mode);
                rg = super::upscale::modify_range(rg, x.cell, x.mode);
                super::upscale::modify_range(rg, y.cell, y.mode)
            }
            FindTop(_, u, lb, _) => {
                let lb = *lb as f32;
                Interval::of(lb, super::jmath::jmax(lb, u.range(r).max))
            }
            OldBlended { y_scale, smear, .. } => {
                super::noise::blended_fbm_range(-15, 684.412 * y_scale.0 * smear.0, 0.99998474f32 as f64)
            }
            Prepared(p) => p.range,
        }
    }

    /// `rewriteChildren`: apply `f` to every direct child; returns `None` if nothing changed.
    pub fn map_children(&self, f: &mut dyn FnMut(&DfP) -> DfP) -> Option<Df> {
        use Df::*;
        let mut changed = false;
        let mut m = |c: &DfP| -> DfP {
            let n = f(c);
            if !Arc::ptr_eq(&n, c) {
                changed = true;
            }
            n
        };
        let out = match self {
            Const(_) | BlendAlpha | BlendOffset | Beardifier | EndIslands | Distance { .. } | Gradient { .. }
            | ShiftA(_) | ShiftB(_) | Shift(_) | OldBlended { .. } | Prepared(_) => return None,
            Ref(_) => return None,
            Noise { noise, xz, y, sx, sy, sz } => {
                Noise { noise: noise.clone(), xz: *xz, y: *y, sx: m(sx), sy: m(sy), sz: m(sz) }
            }
            Unary(op, i) => Unary(*op, m(i)),
            Round(op, i, mm) => Round(*op, m(i), m(mm)),
            Binary(op, a, b) => Binary(*op, m(a), m(b)),
            Pow(a, b) => Pow(m(a), m(b)),
            Spline(s) => Spline(Arc::new(spline_map(s, &mut m))),
            Lerp(a, b, c) => Lerp(m(a), m(b), m(c)),
            Clamp(i, a, b) => Clamp(m(i), *a, *b),
            RangeChoice(i, a, b, c, d) => RangeChoice(m(i), *a, *b, m(c), m(d)),
            IntervalSelect(i, t, fs) => {
                let i2 = m(i);
                IntervalSelect(i2, t.clone(), fs.iter().map(&mut m).collect())
            }
            Cache(i) => Cache(m(i)),
            BlendDensity(i) => BlendDensity(m(i)),
            Upscale(i, x, y, z) => Upscale(m(i), *x, *y, *z),
            Slice(a, c, i) => Slice(*a, *c, m(i)),
            FindTop(d, u, l, c) => FindTop(m(d), m(u), *l, *c),
            Warp(i, x, y, z) => Warp(m(i), m(x), m(y), m(z)),
            Interpolated(i, a, b) => Interpolated(m(i), *a, *b),
        };
        if changed { Some(out) } else { None }
    }
}

pub fn spline_for_each_coord(s: &Spline, f: &mut dyn FnMut(&DfP)) {
    if let Spline::Multi { coord, values, .. } = s {
        f(coord);
        for v in values {
            spline_for_each_coord(v, f);
        }
    }
}

fn spline_map(s: &Spline, f: &mut dyn FnMut(&DfP) -> DfP) -> Spline {
    match s {
        Spline::Const(v) => Spline::Const(*v),
        Spline::Multi { coord, locations, values, derivatives } => Spline::Multi {
            coord: f(coord),
            locations: locations.clone(),
            values: values.iter().map(|v| spline_map(v, f)).collect(),
            derivatives: derivatives.clone(),
        },
    }
}

pub fn squeeze(x: f32) -> f32 {
    let c = super::jmath::jclamp(x, -1.0, 1.0);
    c / 2.0 - c * c * c / 24.0
}

pub fn round_to_integer(v: f32, op: RoundOp) -> f32 {
    match op {
        RoundOp::Floor => (v as f64).floor() as f32,
        RoundOp::Round => super::jmath::jround_f32(v) as f32,
        RoundOp::Ceil => (v as f64).ceil() as f32,
        RoundOp::Truncate => {
            if v > 0.0 { (v as f64).floor() as f32 } else { (v as f64).ceil() as f32 }
        }
    }
}

fn linear_extend(input: f32, loc: f32, value: f32, der: f32) -> f32 {
    if der == 0.0 { value } else { value + der * (input - loc) }
}

fn spline_range(s: &Spline, r: &dyn Resolver) -> Interval {
    match s {
        Spline::Const(v) => Interval::exact(v.0),
        Spline::Multi { coord, locations, values, derivatives } => {
            let last = locations.len() - 1;
            let mut min_v = f32::INFINITY;
            let mut max_v = f32::NEG_INFINITY;
            let input = coord.range(r);
            if input.is_nai() {
                return input;
            }
            use super::jmath::{jmax, jmin};
            if input.min < locations[0].0 {
                let fr = spline_range(&values[0], r);
                let e1 = linear_extend(input.min, locations[0].0, fr.min, derivatives[0].0);
                let e2 = linear_extend(input.min, locations[0].0, fr.max, derivatives[0].0);
                min_v = jmin(min_v, jmin(e1, e2));
                max_v = jmax(max_v, jmax(e1, e2));
            }
            if input.max > locations[last].0 {
                let lr = spline_range(&values[last], r);
                let e1 = linear_extend(input.max, locations[last].0, lr.min, derivatives[last].0);
                let e2 = linear_extend(input.max, locations[last].0, lr.max, derivatives[last].0);
                min_v = jmin(min_v, jmin(e1, e2));
                max_v = jmax(max_v, jmax(e1, e2));
            }
            let vr: Vec<Interval> = values.iter().map(|v| spline_range(v, r)).collect();
            for rg in &vr {
                min_v = jmin(min_v, rg.min);
                max_v = jmax(max_v, rg.max);
            }
            for i in 0..last {
                let x1 = locations[i].0;
                let x2 = locations[i + 1].0;
                let xd = x2 - x1;
                let (r1, r2) = (vr[i], vr[i + 1]);
                let d1 = derivatives[i].0;
                let d2 = derivatives[i + 1].0;
                if d1 != 0.0 || d2 != 0.0 {
                    let p1 = d1 * xd;
                    let p2 = d2 * xd;
                    let min_l1 = jmin(r1.min, r2.min);
                    let max_l1 = jmax(r1.max, r2.max);
                    let min_a = p1 - r2.max + r1.min;
                    let max_a = p1 - r2.min + r1.max;
                    let min_b = -p2 + r2.min - r1.max;
                    let max_b = -p2 + r2.max - r1.min;
                    let min_l2 = jmin(min_a, min_b);
                    let max_l2 = jmax(max_a, max_b);
                    min_v = jmin(min_v, min_l1 + 0.25 * min_l2);
                    max_v = jmax(max_v, max_l1 + 0.25 * max_l2);
                }
            }
            Interval::of(min_v, max_v)
        }
    }
}
