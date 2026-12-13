//! Density functions: JSON -> compiled DAG.
//!
//! The graph is a flat arena of [`Node`]s (children before parents). Identical subtrees are
//! hash-consed into one node so shared work (e.g. `sloped_cheese`, used twice by the overworld
//! final density) can be memoised per sample point. Min/max bounds follow the vanilla formulas
//! *exactly* (including their quirks) because `min`/`max` short-circuit on them.

use super::mth::{self, jmax, jmaxf, jmin, jminf};
use super::noise::{BlendedNoise, NormalNoise, SimplexNoise};
use crate::rng::{AnyPositional, AnyRandom, LegacyRandom, Random};
use anyhow::{Context, Result, anyhow, bail};
use mcap_core::DataPack;
use serde_json::Value;
use std::collections::HashMap;

pub type NodeId = u32;

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Rarity {
    Type1,
    Type2,
}

impl Rarity {
    #[inline]
    pub fn map(self, v: f64) -> f64 {
        match self {
            Rarity::Type1 => {
                if v < -0.5 {
                    0.75
                } else if v < 0.0 {
                    1.0
                } else if v < 0.5 {
                    1.5
                } else {
                    2.0
                }
            }
            Rarity::Type2 => {
                if v < -0.75 {
                    0.5
                } else if v < -0.5 {
                    0.75
                } else if v < 0.5 {
                    1.0
                } else if v < 0.75 {
                    2.0
                } else {
                    3.0
                }
            }
        }
    }
    fn max(self) -> f64 {
        match self {
            Rarity::Type1 => 2.0,
            Rarity::Type2 => 3.0,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum MapKind {
    Abs,
    Square,
    Cube,
    HalfNegative,
    QuarterNegative,
    Squeeze,
}

impl MapKind {
    #[inline(always)]
    pub fn apply(self, v: f64) -> f64 {
        match self {
            MapKind::Abs => v.abs(),
            MapKind::Square => v * v,
            MapKind::Cube => v * v * v,
            MapKind::HalfNegative => {
                if v > 0.0 {
                    v
                } else {
                    v * 0.5
                }
            }
            MapKind::QuarterNegative => {
                if v > 0.0 {
                    v
                } else {
                    v * 0.25
                }
            }
            MapKind::Squeeze => {
                let c = mth::clamp(v, -1.0, 1.0);
                c / 2.0 - c * c * c / 24.0
            }
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum MarkerKind {
    Interpolated,
    FlatCache,
    Cache2D,
    CacheOnce,
    CacheAllInCell,
}

#[derive(Clone, Debug)]
pub enum Op {
    Const(f64),
    /// Ap2 ADD / MUL / MIN / MAX (MIN/MAX short-circuit on the bounds of argument 2).
    Add(NodeId, NodeId),
    Mul(NodeId, NodeId),
    Min(NodeId, NodeId),
    Max(NodeId, NodeId),
    /// MulOrAdd: `x + c` / `x * c`.
    AddC(NodeId, f64),
    MulC(NodeId, f64),
    Map(MapKind, NodeId),
    Clamp(NodeId, f64, f64),
    YGrad { from_y: i32, to_y: i32, from_v: f64, to_v: f64 },
    Noise { noise: u32, xz: f64, y: f64 },
    ShiftedNoise { sx: NodeId, sy: NodeId, sz: NodeId, xz: f64, y: f64, noise: u32 },
    ShiftA(u32),
    ShiftB(u32),
    Shift(u32),
    Weird { input: NodeId, noise: u32, rarity: Rarity },
    RangeChoice { input: NodeId, lo: f64, hi: f64, in_range: NodeId, out_range: NodeId },
    Spline(u32),
    Blended(u32),
    EndIslands,
    Marker(MarkerKind, NodeId),
    /// `blend_density` with an empty blender: identity, but unbounded.
    BlendDensity(NodeId),
    /// `tectonic:invert`: `1 / x`.
    Invert(NodeId),
    /// `tectonic:config_noise` with `smoother_scaling`: noise((x + sx) * scale, 0, (z + sz) * scale) * mul + off.
    ConfigNoise { sx: NodeId, sz: NodeId, scale: f64, mul: f64, off: f64, noise: u32 },
    /// `createastronautics:crater_field`.
    CraterField,
}

/// How a node's value may be memoised during evaluation.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Memo {
    None,
    /// Shared node: cache per sample point.
    Point,
    /// y-independent subtree root: cache per (x, z) column (only in column-aware modes).
    Column,
}

#[derive(Clone, Debug)]
pub struct Node {
    pub op: Op,
    pub min: f64,
    pub max: f64,
    /// Structurally independent of y.
    pub yindep: bool,
    pub memo: Memo,
    /// Slot index for flat_cache / interpolated markers (u32::MAX otherwise).
    pub slot: u32,
}

#[derive(Clone, Copy, Debug)]
pub enum SplineVal {
    Const(f32),
    Spline(u32),
}

#[derive(Clone, Debug)]
pub struct Spline {
    pub coord: NodeId,
    pub locs: Vec<f32>,
    pub vals: Vec<SplineVal>,
    pub ders: Vec<f32>,
    pub min: f32,
    pub max: f32,
}

pub struct EndIslands {
    pub noise: SimplexNoise,
}

/// Compiled density function DAG for one seed.
pub struct Graph {
    pub nodes: Vec<Node>,
    pub splines: Vec<Spline>,
    pub noises: Vec<NormalNoise>,
    pub blended: Vec<BlendedNoise>,
    pub end_islands: Option<EndIslands>,
    /// Node ids of flat_cache markers, by slot (in creation order = children first).
    pub flat_nodes: Vec<NodeId>,
    /// Node ids of interpolated markers, by slot.
    pub interp_nodes: Vec<NodeId>,
}

impl Graph {
    #[inline(always)]
    pub fn node(&self, n: NodeId) -> &Node {
        &self.nodes[n as usize]
    }
    pub fn is_const(&self, n: NodeId) -> Option<f64> {
        match self.nodes[n as usize].op {
            Op::Const(c) => Some(c),
            _ => None,
        }
    }
}

/// Builds a [`Graph`] from datapack JSON.
pub struct Builder<'a> {
    pack: &'a DataPack,
    seed: i64,
    legacy: bool,
    random: AnyPositional,
    pub g: Graph,
    intern: HashMap<String, NodeId>,
    spline_intern: HashMap<String, u32>,
    refs: HashMap<String, NodeId>,
    noise_ids: HashMap<String, u32>,
    blended_ids: HashMap<String, u32>,
    ref_stack: Vec<String>,
    pub mods: super::mods::Mods,
    /// Active `lithostitched:wrap_density_function` modifiers: (target id, wrapper json).
    wraps: Vec<(String, Value)>,
    /// Substitutions for `lithostitched:wrapped_marker` / `original_marker` while parsing a wrapper.
    marker_wrapped: Option<NodeId>,
    marker_original: Option<NodeId>,
}

fn strip_ns(s: &str) -> &str {
    s.strip_prefix("minecraft:").unwrap_or(s)
}

fn full_id(s: &str) -> String {
    if s.contains(':') { s.to_string() } else { format!("minecraft:{s}") }
}

fn f64_of(v: &Value, k: &str) -> Result<f64> {
    v.get(k).and_then(Value::as_f64).with_context(|| format!("missing number field '{k}'"))
}

impl<'a> Builder<'a> {
    pub fn new(pack: &'a DataPack, seed: i64, legacy: bool, random: AnyPositional) -> Self {
        let mods = super::mods::Mods::from_pack(pack);
        let wraps = mods
            .modifiers(pack, "lithostitched:wrap_density_function")
            .into_iter()
            .filter_map(|(_, v)| {
                let t = v.get("target_function")?.as_str()?.to_string();
                Some((full_id(&t), v.get("wrapper_function")?.clone()))
            })
            .collect();
        Builder {
            mods,
            wraps,
            marker_wrapped: None,
            marker_original: None,
            pack,
            seed,
            legacy,
            random,
            g: Graph {
                nodes: Vec::new(),
                splines: Vec::new(),
                noises: Vec::new(),
                blended: Vec::new(),
                end_islands: None,
                flat_nodes: Vec::new(),
                interp_nodes: Vec::new(),
            },
            intern: HashMap::new(),
            spline_intern: HashMap::new(),
            refs: HashMap::new(),
            noise_ids: HashMap::new(),
            blended_ids: HashMap::new(),
            ref_stack: Vec::new(),
        }
    }

    pub fn random(&self) -> AnyPositional {
        self.random
    }

    // ------------------------------------------------------------------ noises

    /// Instantiate (or reuse) the `NormalNoise` for a noise reference (id string or inline).
    pub fn noise(&mut self, v: &Value) -> Result<u32> {
        let (key, params) = match v {
            Value::String(s) => {
                let id = full_id(s);
                let p = self.pack.get("worldgen/noise", &id).with_context(|| format!("unknown noise {id}"))?;
                (id, p)
            }
            Value::Object(_) => (format!("inline:{v}"), v.clone()),
            _ => bail!("bad noise reference {v}"),
        };
        if let Some(&i) = self.noise_ids.get(&key) {
            return Ok(i);
        }
        let first = params.get("firstOctave").and_then(Value::as_i64).context("firstOctave")? as i32;
        let amps: Vec<f64> = params
            .get("amplitudes")
            .and_then(Value::as_array)
            .context("amplitudes")?
            .iter()
            .map(|a| a.as_f64().unwrap_or(0.0))
            .collect();
        let seed_name = self.mods.noise_seed_name(&key);
        let n = self.make_noise(&seed_name, first, &amps);
        let idx = self.g.noises.len() as u32;
        self.g.noises.push(n);
        self.noise_ids.insert(key, idx);
        Ok(idx)
    }

    fn make_noise(&self, key: &str, first: i32, amps: &[f64]) -> NormalNoise {
        if self.legacy {
            match key {
                "minecraft:temperature" => {
                    let mut r = AnyRandom::Legacy(LegacyRandom::new(self.seed));
                    return NormalNoise::new(&mut r, -7, &[1.0, 1.0], false);
                }
                "minecraft:vegetation" => {
                    let mut r = AnyRandom::Legacy(LegacyRandom::new(self.seed.wrapping_add(1)));
                    return NormalNoise::new(&mut r, -7, &[1.0, 1.0], false);
                }
                "minecraft:offset" => {
                    let mut r = self.random.from_hash_of(key);
                    return NormalNoise::new(&mut r, 0, &[0.0], true);
                }
                _ => {}
            }
        }
        let mut r = self.random.from_hash_of(key);
        NormalNoise::new(&mut r, first, amps, true)
    }

    /// A standalone noise as `RandomState.getOrCreateNoise` would create it (no legacy override).
    pub fn plain_noise(&mut self, id: &str) -> Result<NormalNoise> {
        let id = full_id(id);
        let p = self.pack.get("worldgen/noise", &id).with_context(|| format!("unknown noise {id}"))?;
        let first = p.get("firstOctave").and_then(Value::as_i64).context("firstOctave")? as i32;
        let amps: Vec<f64> =
            p.get("amplitudes").and_then(Value::as_array).context("amplitudes")?.iter().map(|a| a.as_f64().unwrap_or(0.0)).collect();
        let mut r = self.random.from_hash_of(&self.mods.noise_seed_name(&id));
        Ok(NormalNoise::new(&mut r, first, &amps, true))
    }

    // ------------------------------------------------------------------ node creation

    fn push(&mut self, op: Op, min: f64, max: f64) -> NodeId {
        let key = format!("{op:?}|{:x}|{:x}", min.to_bits(), max.to_bits());
        if let Some(&id) = self.intern.get(&key) {
            return id;
        }
        let yindep = self.compute_yindep(&op);
        let id = self.g.nodes.len() as NodeId;
        let mut slot = u32::MAX;
        if let Op::Marker(k, _) = op {
            match k {
                MarkerKind::FlatCache => {
                    slot = self.g.flat_nodes.len() as u32;
                    self.g.flat_nodes.push(id);
                }
                MarkerKind::Interpolated => {
                    slot = self.g.interp_nodes.len() as u32;
                    self.g.interp_nodes.push(id);
                }
                _ => {}
            }
        }
        self.g.nodes.push(Node { op, min, max, yindep, memo: Memo::None, slot });
        self.intern.insert(key, id);
        id
    }

    fn compute_yindep(&self, op: &Op) -> bool {
        let ind = |n: &NodeId| self.g.nodes[*n as usize].yindep;
        match op {
            Op::Const(_) => true,
            Op::Add(a, b) | Op::Mul(a, b) | Op::Min(a, b) | Op::Max(a, b) => ind(a) && ind(b),
            Op::AddC(a, _) | Op::MulC(a, _) | Op::Map(_, a) | Op::Clamp(a, _, _) => ind(a),
            Op::YGrad { .. } => false,
            Op::Noise { y, .. } => *y == 0.0,
            Op::ShiftedNoise { sx, sy, sz, y, .. } => *y == 0.0 && ind(sx) && ind(sy) && ind(sz),
            Op::ShiftA(_) | Op::ShiftB(_) => true,
            Op::Shift(_) => false,
            Op::Weird { .. } => false,
            Op::RangeChoice { input, in_range, out_range, .. } => ind(input) && ind(in_range) && ind(out_range),
            Op::Spline(s) => self.spline_yindep(*s),
            Op::Blended(_) => false,
            Op::EndIslands => true,
            Op::Marker(_, a) | Op::BlendDensity(a) | Op::Invert(a) => ind(a),
            Op::ConfigNoise { sx, sz, .. } => ind(sx) && ind(sz),
            Op::CraterField => true,
        }
    }

    fn spline_yindep(&self, s: u32) -> bool {
        let sp = &self.g.splines[s as usize];
        if !self.g.nodes[sp.coord as usize].yindep {
            return false;
        }
        sp.vals.iter().all(|v| match v {
            SplineVal::Const(_) => true,
            SplineVal::Spline(i) => self.spline_yindep(*i),
        })
    }

    fn bounds(&self, n: NodeId) -> (f64, f64) {
        let nd = &self.g.nodes[n as usize];
        (nd.min, nd.max)
    }

    pub fn constant(&mut self, c: f64) -> NodeId {
        self.push(Op::Const(c), c, c)
    }

    /// `TwoArgumentSimpleFunction.create` + MulOrAdd conversion + constant folding.
    fn two(&mut self, kind: &str, a: NodeId, b: NodeId) -> NodeId {
        let (amin, amax) = self.bounds(a);
        let (bmin, bmax) = self.bounds(b);
        let ca = self.g.is_const(a);
        let cb = self.g.is_const(b);
        match kind {
            "add" | "mul" => {
                let is_add = kind == "add";
                // MulOrAdd when either argument is a constant (vanilla: `instanceof Constant`).
                let conv = match (ca, cb) {
                    (Some(c), _) => Some((b, c)),
                    (None, Some(c)) => Some((a, c)),
                    _ => None,
                };
                if let Some((input, c)) = conv {
                    let (imin, imax) = self.bounds(input);
                    let (mn, mx) = if is_add {
                        (imin + c, imax + c)
                    } else if c >= 0.0 {
                        (imin * c, imax * c)
                    } else {
                        (imax * c, imin * c)
                    };
                    if let Some(x) = self.g.is_const(input) {
                        let v = if is_add { x + c } else { x * c };
                        return self.push(Op::Const(v), mn, mx);
                    }
                    let op = if is_add { Op::AddC(input, c) } else { Op::MulC(input, c) };
                    return self.push(op, mn, mx);
                }
                if is_add {
                    self.push(Op::Add(a, b), amin + bmin, amax + bmax)
                } else {
                    let mn = if amin > 0.0 && bmin > 0.0 {
                        amin * bmin
                    } else if amax < 0.0 && bmax < 0.0 {
                        amax * bmax
                    } else {
                        jmin(amin * bmax, amax * bmin)
                    };
                    let mx = if amin > 0.0 && bmin > 0.0 {
                        amax * bmax
                    } else if amax < 0.0 && bmax < 0.0 {
                        amin * bmin
                    } else {
                        jmax(amin * bmin, amax * bmax)
                    };
                    self.push(Op::Mul(a, b), mn, mx)
                }
            }
            "min" => {
                let (mn, mx) = (jmin(amin, bmin), jmin(amax, bmax));
                if let (Some(x), Some(y)) = (ca, cb) {
                    let v = if x < bmin { x } else { jmin(x, y) };
                    return self.push(Op::Const(v), mn, mx);
                }
                self.push(Op::Min(a, b), mn, mx)
            }
            _ => {
                let (mn, mx) = (jmax(amin, bmin), jmax(amax, bmax));
                if let (Some(x), Some(y)) = (ca, cb) {
                    let v = if x > bmax { x } else { jmax(x, y) };
                    return self.push(Op::Const(v), mn, mx);
                }
                self.push(Op::Max(a, b), mn, mx)
            }
        }
    }

    fn mapped(&mut self, k: MapKind, a: NodeId) -> NodeId {
        let (imin, imax) = self.bounds(a);
        let tmin = k.apply(imin);
        let tmax = k.apply(imax);
        let (mn, mx) = if k == MapKind::Abs || k == MapKind::Square { (jmax(0.0, imin), jmax(tmin, tmax)) } else { (tmin, tmax) };
        if let Some(c) = self.g.is_const(a) {
            return self.push(Op::Const(k.apply(c)), mn, mx);
        }
        self.push(Op::Map(k, a), mn, mx)
    }

    fn marker(&mut self, k: MarkerKind, a: NodeId) -> NodeId {
        let (mn, mx) = self.bounds(a);
        if self.g.is_const(a).is_some() {
            return a;
        }
        self.push(Op::Marker(k, a), mn, mx)
    }

    // ------------------------------------------------------------------ JSON parsing

    /// Parse a density function (number, registry reference, or inline object).
    pub fn parse(&mut self, v: &Value) -> Result<NodeId> {
        match v {
            Value::Number(n) => {
                let c = n.as_f64().context("number")?;
                Ok(self.constant(c))
            }
            Value::String(s) => self.reference(s),
            Value::Object(_) => self.parse_obj(v),
            _ => bail!("bad density function {v}"),
        }
    }

    pub fn reference(&mut self, id: &str) -> Result<NodeId> {
        let id = full_id(id);
        if let Some(&n) = self.refs.get(&id) {
            return Ok(n);
        }
        if self.ref_stack.contains(&id) {
            bail!("recursive density function reference {id}");
        }
        let v = self.pack.get("worldgen/density_function", &id).with_context(|| format!("unknown density function {id}"))?;
        self.ref_stack.push(id.clone());
        let r = self.parse(&v).with_context(|| format!("in density function {id}"));
        self.ref_stack.pop();
        let mut n = r?;
        // lithostitched:wrap_density_function (DensityFunctionInjectorHelper.wrap)
        let wraps: Vec<Value> = self.wraps.iter().filter(|(t, _)| *t == id).map(|(_, w)| w.clone()).collect();
        let original = n;
        for w in wraps {
            let saved = (self.marker_wrapped, self.marker_original);
            self.marker_wrapped = Some(n);
            self.marker_original = Some(original);
            let r = self.parse(&w).with_context(|| format!("wrapper of density function {id}"));
            (self.marker_wrapped, self.marker_original) = saved;
            n = r?;
        }
        self.refs.insert(id, n);
        Ok(n)
    }

    fn arg(&mut self, v: &Value, k: &str) -> Result<NodeId> {
        let a = v.get(k).with_context(|| format!("missing '{k}'"))?;
        self.parse(a)
    }

    fn parse_obj(&mut self, v: &Value) -> Result<NodeId> {
        let ty = v.get("type").and_then(Value::as_str).context("density function without type")?;
        let t = strip_ns(ty);
        Ok(match t {
            "constant" => {
                let c = f64_of(v, "argument")?;
                self.constant(c)
            }
            "add" | "mul" | "min" | "max" => {
                let a = self.arg(v, "argument1")?;
                let b = self.arg(v, "argument2")?;
                self.two(t, a, b)
            }
            "abs" | "square" | "cube" | "half_negative" | "quarter_negative" | "squeeze" => {
                let k = match t {
                    "abs" => MapKind::Abs,
                    "square" => MapKind::Square,
                    "cube" => MapKind::Cube,
                    "half_negative" => MapKind::HalfNegative,
                    "quarter_negative" => MapKind::QuarterNegative,
                    _ => MapKind::Squeeze,
                };
                let a = self.arg(v, "argument")?;
                self.mapped(k, a)
            }
            "interpolated" | "flat_cache" | "cache_2d" | "cache_once" | "cache_all_in_cell" => {
                let k = match t {
                    "interpolated" => MarkerKind::Interpolated,
                    "flat_cache" => MarkerKind::FlatCache,
                    "cache_2d" => MarkerKind::Cache2D,
                    "cache_once" => MarkerKind::CacheOnce,
                    _ => MarkerKind::CacheAllInCell,
                };
                let a = self.arg(v, "argument")?;
                self.marker(k, a)
            }
            "clamp" => {
                let a = self.arg(v, "input")?;
                let lo = f64_of(v, "min")?;
                let hi = f64_of(v, "max")?;
                if let Some(c) = self.g.is_const(a) {
                    self.push(Op::Const(mth::clamp(c, lo, hi)), lo, hi)
                } else {
                    self.push(Op::Clamp(a, lo, hi), lo, hi)
                }
            }
            "y_clamped_gradient" => {
                let from_y = v.get("from_y").and_then(Value::as_i64).context("from_y")? as i32;
                let to_y = v.get("to_y").and_then(Value::as_i64).context("to_y")? as i32;
                let from_v = f64_of(v, "from_value")?;
                let to_v = f64_of(v, "to_value")?;
                self.push(Op::YGrad { from_y, to_y, from_v, to_v }, jmin(from_v, to_v), jmax(from_v, to_v))
            }
            "noise" => {
                let n = self.noise(v.get("noise").context("noise")?)?;
                let xz = f64_of(v, "xz_scale")?;
                let y = f64_of(v, "y_scale")?;
                let m = self.g.noises[n as usize].max_value();
                self.push(Op::Noise { noise: n, xz, y }, -m, m)
            }
            "shifted_noise" => {
                let sx = self.arg(v, "shift_x")?;
                let sy = self.arg(v, "shift_y")?;
                let sz = self.arg(v, "shift_z")?;
                let xz = f64_of(v, "xz_scale")?;
                let y = f64_of(v, "y_scale")?;
                let n = self.noise(v.get("noise").context("noise")?)?;
                let m = self.g.noises[n as usize].max_value();
                self.push(Op::ShiftedNoise { sx, sy, sz, xz, y, noise: n }, -m, m)
            }
            "shift_a" | "shift_b" | "shift" => {
                let n = self.noise(v.get("argument").context("argument")?)?;
                let m = self.g.noises[n as usize].max_value() * 4.0;
                let op = match t {
                    "shift_a" => Op::ShiftA(n),
                    "shift_b" => Op::ShiftB(n),
                    _ => Op::Shift(n),
                };
                self.push(op, -m, m)
            }
            "weird_scaled_sampler" => {
                let input = self.arg(v, "input")?;
                let n = self.noise(v.get("noise").context("noise")?)?;
                let r = match v.get("rarity_value_mapper").and_then(Value::as_str).context("rarity_value_mapper")? {
                    "type_1" => Rarity::Type1,
                    "type_2" => Rarity::Type2,
                    o => bail!("unknown rarity mapper {o}"),
                };
                let m = r.max() * self.g.noises[n as usize].max_value();
                self.push(Op::Weird { input, noise: n, rarity: r }, 0.0, m)
            }
            "range_choice" => {
                let input = self.arg(v, "input")?;
                let lo = f64_of(v, "min_inclusive")?;
                let hi = f64_of(v, "max_exclusive")?;
                let a = self.arg(v, "when_in_range")?;
                let b = self.arg(v, "when_out_of_range")?;
                let (amin, amax) = self.bounds(a);
                let (bmin, bmax) = self.bounds(b);
                let (mn, mx) = (jmin(amin, bmin), jmax(amax, bmax));
                if let Some(c) = self.g.is_const(input) {
                    let pick = if c >= lo && c < hi { a } else { b };
                    if let Some(pc) = self.g.is_const(pick) {
                        return Ok(self.push(Op::Const(pc), mn, mx));
                    }
                }
                self.push(Op::RangeChoice { input, lo, hi, in_range: a, out_range: b }, mn, mx)
            }
            "spline" => {
                let s = self.spline(v.get("spline").context("spline")?)?;
                match s {
                    SplineVal::Const(c) => self.push(Op::Const(c as f64), c as f64, c as f64),
                    SplineVal::Spline(i) => {
                        let sp = &self.g.splines[i as usize];
                        let (mn, mx) = (sp.min as f64, sp.max as f64);
                        self.push(Op::Spline(i), mn, mx)
                    }
                }
            }
            "old_blended_noise" => {
                let xz_scale = f64_of(v, "xz_scale")?;
                let y_scale = f64_of(v, "y_scale")?;
                let xz_factor = f64_of(v, "xz_factor")?;
                let y_factor = f64_of(v, "y_factor")?;
                let smear = f64_of(v, "smear_scale_multiplier")?;
                let key = format!("{xz_scale:?}/{y_scale:?}/{xz_factor:?}/{y_factor:?}/{smear:?}");
                let idx = if let Some(&i) = self.blended_ids.get(&key) {
                    i
                } else {
                    let mut r = if self.legacy {
                        AnyRandom::Legacy(LegacyRandom::new(self.seed))
                    } else {
                        self.random.from_hash_of("minecraft:terrain")
                    };
                    let b = BlendedNoise::new(&mut r, xz_scale, y_scale, xz_factor, y_factor, smear);
                    let i = self.g.blended.len() as u32;
                    self.g.blended.push(b);
                    self.blended_ids.insert(key, i);
                    i
                };
                let m = self.g.blended[idx as usize].max_value();
                self.push(Op::Blended(idx), -m, m)
            }
            "end_islands" => {
                if self.g.end_islands.is_none() {
                    let mut r = LegacyRandom::new(self.seed);
                    r.consume_count(17292);
                    self.g.end_islands = Some(EndIslands { noise: SimplexNoise::new(&mut r) });
                }
                self.push(Op::EndIslands, -0.84375, 0.5625)
            }
            "tectonic:config_constant" => {
                let key = v.get("key").and_then(Value::as_str).context("key")?;
                let val = self.mods.tectonic.clone().unwrap_or_default().value(key);
                self.constant(val)
            }
            "tectonic:config_noise" => {
                let key = v.get("key").and_then(Value::as_str).context("key")?;
                let st = self.mods.tectonic.clone().unwrap_or_default().noise_state(key).with_context(|| format!("unknown tectonic noise state {key}"))?;
                let n = self.noise(v.get("noise").context("noise")?)?;
                let sx = self.arg(v, "shift_x")?;
                let sz = self.arg(v, "shift_z")?;
                let m = self.g.noises[n as usize].max_value();
                if st.smoother {
                    self.push(Op::ConfigNoise { sx, sz, scale: st.scale, mul: st.multiplier, off: st.offset, noise: n }, -m, m)
                } else {
                    // mapAll -> add(mul(shiftedNoise2d(sx, sz, scale, noise), multiplier), offset)
                    let zero = self.constant(0.0);
                    let sn = self.push(Op::ShiftedNoise { sx, sy: zero, sz, xz: st.scale, y: 0.0, noise: n }, -m, m);
                    let cm = self.constant(st.multiplier);
                    let mul = self.two("mul", sn, cm);
                    let co = self.constant(st.offset);
                    self.two("add", mul, co)
                }
            }
            "tectonic:config_clamp" => {
                // mapAll -> input.clamp(min.maxValue(), max.minValue())
                let input = self.arg(v, "input")?;
                let lo = self.arg(v, "min")?;
                let hi = self.arg(v, "max")?;
                let (lo, hi) = (self.bounds(lo).1, self.bounds(hi).0);
                if let Some(c) = self.g.is_const(input) {
                    self.push(Op::Const(mth::clamp(c, lo, hi)), lo, hi)
                } else {
                    self.push(Op::Clamp(input, lo, hi), lo, hi)
                }
            }
            "tectonic:invert" => {
                let a = self.arg(v, "argument")?;
                let (mn, mx) = self.bounds(a);
                // Invert.create keeps the *input* bounds unless they straddle zero.
                let (mn, mx) = if mn < 0.0 && mx > 0.0 { (f64::NEG_INFINITY, f64::INFINITY) } else { (mn, mx) };
                self.push(Op::Invert(a), mn, mx)
            }
            "createastronautics:crater_field" => self.push(Op::CraterField, -8.32, 3.12),
            "lithostitched:wrapped_marker" => self.marker_wrapped.context("lithostitched:wrapped_marker outside a wrapper")?,
            "lithostitched:original_marker" => self.marker_original.context("lithostitched:original_marker outside a wrapper")?,
            "blend_alpha" => self.constant(1.0),
            "blend_offset" | "beardifier" => self.constant(0.0),
            "blend_density" => {
                let a = self.arg(v, "argument")?;
                self.push(Op::BlendDensity(a), f64::NEG_INFINITY, f64::INFINITY)
            }
            o => bail!("unsupported density function type {o}"),
        })
    }

    /// Parse a cubic spline (number or multipoint object).
    fn spline(&mut self, v: &Value) -> Result<SplineVal> {
        if let Some(c) = v.as_f64() {
            return Ok(SplineVal::Const(c as f32));
        }
        let coord = self.parse(v.get("coordinate").context("spline coordinate")?)?;
        let pts = v.get("points").and_then(Value::as_array).context("spline points")?;
        if pts.is_empty() {
            bail!("spline without points");
        }
        let mut locs = Vec::new();
        let mut vals = Vec::new();
        let mut ders = Vec::new();
        for p in pts {
            locs.push(p.get("location").and_then(Value::as_f64).context("location")? as f32);
            ders.push(p.get("derivative").and_then(Value::as_f64).context("derivative")? as f32);
            vals.push(self.spline(p.get("value").context("value")?)?);
        }
        let (cmin, cmax) = self.bounds(coord);
        let (min, max) = self.spline_bounds(cmin as f32, cmax as f32, &locs, &vals, &ders);
        let sp = Spline { coord, locs, vals, ders, min, max };
        let key = format!("{sp:?}");
        if let Some(&i) = self.spline_intern.get(&key) {
            return Ok(SplineVal::Spline(i));
        }
        let i = self.g.splines.len() as u32;
        self.g.splines.push(sp);
        self.spline_intern.insert(key, i);
        Ok(SplineVal::Spline(i))
    }

    fn sval_bounds(&self, v: &SplineVal) -> (f32, f32) {
        match v {
            SplineVal::Const(c) => (*c, *c),
            SplineVal::Spline(i) => {
                let s = &self.g.splines[*i as usize];
                (s.min, s.max)
            }
        }
    }

    /// `CubicSpline.Multipoint.create` min/max computation (float arithmetic).
    fn spline_bounds(&self, cmin: f32, cmax: f32, locs: &[f32], vals: &[SplineVal], ders: &[f32]) -> (f32, f32) {
        let last = locs.len() - 1;
        let mut mn = f32::INFINITY;
        let mut mx = f32::NEG_INFINITY;
        if cmin < locs[0] {
            let (vmin, vmax) = self.sval_bounds(&vals[0]);
            let a = linear_extend(cmin, locs, vmin, ders, 0);
            let b = linear_extend(cmin, locs, vmax, ders, 0);
            mn = jminf(mn, jminf(a, b));
            mx = jmaxf(mx, jmaxf(a, b));
        }
        if cmax > locs[last] {
            let (vmin, vmax) = self.sval_bounds(&vals[last]);
            let a = linear_extend(cmax, locs, vmin, ders, last);
            let b = linear_extend(cmax, locs, vmax, ders, last);
            mn = jminf(mn, jminf(a, b));
            mx = jmaxf(mx, jmaxf(a, b));
        }
        for v in vals {
            let (vmin, vmax) = self.sval_bounds(v);
            mn = jminf(mn, vmin);
            mx = jmaxf(mx, vmax);
        }
        for i in 0..last {
            let l0 = locs[i];
            let l1 = locs[i + 1];
            let d = l1 - l0;
            let (amin, amax) = self.sval_bounds(&vals[i]);
            let (bmin, bmax) = self.sval_bounds(&vals[i + 1]);
            let d0 = ders[i];
            let d1 = ders[i + 1];
            if d0 != 0.0 || d1 != 0.0 {
                let p0 = d0 * d;
                let p1 = d1 * d;
                let lo = jminf(amin, bmin);
                let hi = jmaxf(amax, bmax);
                let e0 = p0 - bmax + amin;
                let e1 = p0 - bmin + amax;
                let e2 = -p1 + bmin - amax;
                let e3 = -p1 + bmax - amin;
                let e4 = jminf(e0, e2);
                let e5 = jmaxf(e1, e3);
                mn = jminf(mn, lo + 0.25 * e4);
                mx = jmaxf(mx, hi + 0.25 * e5);
            }
        }
        (mn, mx)
    }

    // ------------------------------------------------------------------ finalisation

    /// Assign memoisation kinds. `roots` are all entry points that will be evaluated.
    pub fn finish(mut self, roots: &[NodeId]) -> Graph {
        let n = self.g.nodes.len();
        let mut refc = vec![0u32; n];
        let mut dep_parent = vec![false; n];
        let mut seen = vec![false; n];
        let mut stack: Vec<NodeId> = roots.to_vec();
        for &r in roots {
            refc[r as usize] += 1;
            // Roots are evaluated per sample point: y-independent roots benefit from column memo.
            dep_parent[r as usize] = true;
        }
        while let Some(id) = stack.pop() {
            if std::mem::replace(&mut seen[id as usize], true) {
                continue;
            }
            stack.extend(children(&self.g, id));
        }
        // Children always have lower ids than parents, so a descending sweep sees final counts.
        for id in (0..n).rev() {
            if !seen[id] {
                continue;
            }
            let is_marker = matches!(self.g.nodes[id].op, Op::Marker(..));
            let parent_dep = if is_marker { dep_parent[id] } else { !self.g.nodes[id].yindep };
            for k in children(&self.g, id as NodeId) {
                debug_assert!((k as usize) < id);
                // Markers are transparent in some modes: a shared marker shares its argument.
                refc[k as usize] += if is_marker { refc[id].max(1) } else { 1 };
                if parent_dep {
                    dep_parent[k as usize] = true;
                }
            }
        }
        for i in 0..n {
            let nd = &self.g.nodes[i];
            let cheap = matches!(nd.op, Op::Const(_) | Op::YGrad { .. } | Op::Marker(..));
            if cheap || !seen[i] {
                continue;
            }
            let memo = if nd.yindep && dep_parent[i] {
                Memo::Column
            } else if refc[i] >= 2 {
                Memo::Point
            } else {
                Memo::None
            };
            self.g.nodes[i].memo = memo;
        }
        self.g
    }
}

#[inline(always)]
pub fn linear_extend(x: f32, locs: &[f32], v: f32, ders: &[f32], i: usize) -> f32 {
    let d = ders[i];
    if d == 0.0 { v } else { v + d * (x - locs[i]) }
}

/// Direct child nodes (spline coordinates included).
pub fn children(g: &Graph, id: NodeId) -> Vec<NodeId> {
    match &g.nodes[id as usize].op {
        Op::Const(_) | Op::YGrad { .. } | Op::Noise { .. } | Op::ShiftA(_) | Op::ShiftB(_) | Op::Shift(_) | Op::Blended(_) | Op::EndIslands | Op::CraterField => vec![],
        Op::Add(a, b) | Op::Mul(a, b) | Op::Min(a, b) | Op::Max(a, b) => vec![*a, *b],
        Op::AddC(a, _) | Op::MulC(a, _) | Op::Map(_, a) | Op::Clamp(a, _, _) | Op::Marker(_, a) | Op::BlendDensity(a) | Op::Invert(a) => vec![*a],
        Op::ConfigNoise { sx, sz, .. } => vec![*sx, *sz],
        Op::ShiftedNoise { sx, sy, sz, .. } => vec![*sx, *sy, *sz],
        Op::Weird { input, .. } => vec![*input],
        Op::RangeChoice { input, in_range, out_range, .. } => vec![*input, *in_range, *out_range],
        Op::Spline(s) => {
            let mut v = Vec::new();
            spline_coords(g, *s, &mut v);
            v
        }
    }
}

fn spline_coords(g: &Graph, s: u32, out: &mut Vec<NodeId>) {
    let sp = &g.splines[s as usize];
    out.push(sp.coord);
    for v in &sp.vals {
        if let SplineVal::Spline(i) = v {
            spline_coords(g, *i, out);
        }
    }
}

#[allow(dead_code)]
fn _unused() -> Result<()> {
    Err(anyhow!("x"))
}
