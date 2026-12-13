//! Material rules / conditions (`worldgen/material_rule`, `worldgen/material_condition`),
//! the 26.x replacement for surface rules + ore veins + default block.

use super::compile::Compiler;
use super::df::{parse as parse_df, Anchor, AnchorCtx, DfP};
use super::jmath::*;
use super::noise::Noise;
use super::sampler::Sp;
use crate::rng::{AnyPositional, Random};
use mcap_core::{biome, block, BiomeId, BlockId, DataPack};
use serde_json::Value;
use std::sync::Arc;

pub enum Rule {
    Block(BlockId),
    Bandlands,
    Sequence(Vec<Rule>),
    Condition(Cond, Box<Rule>),
    OreVein(Box<OreVein>),
}

pub struct OreVein {
    pub ore: BlockId,
    pub raw: BlockId,
    pub filler: BlockId,
    pub chance: f32,
    /// Index into `MaterialSystem::getters`.
    pub density: usize,
    pub richness: usize,
    pub gap: usize,
}

pub enum Cond {
    Const(bool),
    /// (index into the per-chunk constant table, biome set)
    Biome(usize, Vec<BiomeId>),
    Noise { noise: Arc<Noise>, min: f64, max: f64, is3d: bool },
    VerticalGradient { random: AnyPositional, true_below: i32, false_above: i32 },
    YAbove { anchor: i32, mult: i32, add_stone: bool },
    Water { offset: i32, mult: i32, add_stone: bool },
    Temperature,
    Steep,
    Not(Box<Cond>),
    Hole,
    AbovePreliminary,
    StoneDepth { offset: i32, add_surface: bool, secondary: i32, ceiling: bool },
}

/// A density getter used by ore-vein rules (`PrefillableDensityGetter`).
pub struct Getter {
    pub df: DfP,
    pub sampler: Sp,
    pub is2d: bool,
    pub prefill: bool,
}

pub struct BiomeClimate {
    pub temperature: f32,
    pub frozen: bool,
}

/// Compiled, seed-bound material rule tree + shared resources.
pub struct MaterialSystem {
    pub rule: Rule,
    pub getters: Vec<Getter>,
    pub biome_cond_count: usize,
    pub sea_level: i32,
    pub clay_bands: [BlockId; 192],
    pub clay_offset: Arc<Noise>,
    pub surface_noise: Arc<Noise>,
    pub surface_secondary: Arc<Noise>,
    pub noise_random: AnyPositional,
    pub badlands_pillar: Arc<Noise>,
    pub badlands_pillar_roof: Arc<Noise>,
    pub badlands_surface: Arc<Noise>,
    pub iceberg_pillar: Arc<Noise>,
    pub iceberg_pillar_roof: Arc<Noise>,
    pub iceberg_surface: Arc<Noise>,
    pub temperature_noise: Noise,
    pub frozen_noise: Noise,
    pub biome_info_noise: Noise,
}

/// Default-state handling: 26.x stores default states as bare names. Drop properties whose
/// value is the well-known default so explicit `{Name, Properties}` forms intern identically.
pub fn block_state(v: &Value) -> BlockId {
    match v {
        Value::String(s) => block::id(s),
        Value::Object(o) => {
            let name = o.get("Name").or_else(|| o.get("id")).and_then(Value::as_str).unwrap_or("minecraft:air");
            let props = o.get("Properties").or_else(|| o.get("properties")).and_then(Value::as_object);
            match props {
                None => block::id(name),
                Some(p) => {
                    let kept: Vec<(&str, &str)> = p
                        .iter()
                        .filter_map(|(k, v)| v.as_str().map(|v| (k.as_str(), v)))
                        .filter(|(k, v)| !is_default_prop(k, v))
                        .collect();
                    block::id(&block::state_string(name, &kept))
                }
            }
        }
        _ => block::AIR,
    }
}

fn is_default_prop(k: &str, v: &str) -> bool {
    matches!(
        (k, v),
        ("snowy", "false")
            | ("axis", "y")
            | ("level", "0")
            | ("waterlogged", "false")
            | ("lit", "false")
            | ("powered", "false")
            | ("persistent", "false")
            | ("distance", "7")
            | ("layers", "1")
            | ("moisture", "0")
            | ("age", "0")
    )
}

struct Parser<'a> {
    pack: &'a DataPack,
    comp: &'a mut Compiler,
    random: AnyPositional,
    anchors: AnchorCtx,
    getters: Vec<Getter>,
    depth: usize,
    biome_conds: usize,
}

impl<'a> Parser<'a> {
    fn getter(&mut self, v: &Value, prefill: bool) -> usize {
        let df = parse_df(v).unwrap_or_else(|_| super::df::konst(0.0));
        // `densityGetterCache` is keyed by the function: reuse identical getters.
        if let Some(i) = self.getters.iter().position(|g| g.df == df) {
            if prefill {
                self.getters[i].prefill = true;
            }
            return i;
        }
        let sampler = self.comp.sampler(&df);
        let is2d = df.domain_axes(&*self.comp) & super::df::AX_Y == 0;
        self.getters.push(Getter { df, sampler, is2d, prefill });
        self.getters.len() - 1
    }

    fn rule(&mut self, v: &Value) -> Rule {
        if self.depth > 256 {
            return Rule::Sequence(vec![]);
        }
        if let Value::String(s) = v {
            let Some(j) = self.pack.get("worldgen/material_rule", s) else {
                eprintln!("[mcap-worldgen v26] missing material_rule '{s}'");
                return Rule::Sequence(vec![]);
            };
            self.depth += 1;
            let r = self.rule(&j);
            self.depth -= 1;
            return r;
        }
        let ty = v.get("type").and_then(Value::as_str).unwrap_or("");
        match ty.strip_prefix("minecraft:").unwrap_or(ty) {
            "block" => Rule::Block(block_state(v.get("result_state").unwrap_or(&Value::Null))),
            "bandlands" => Rule::Bandlands,
            "sequence" => Rule::Sequence(
                v.get("sequence").and_then(Value::as_array).map(|a| a.iter().map(|r| self.rule(r)).collect()).unwrap_or_default(),
            ),
            "condition" => {
                let c = self.cond(v.get("if_true").unwrap_or(&Value::Null));
                let r = self.rule(v.get("then_run").unwrap_or(&Value::Null));
                Rule::Condition(c, Box::new(r))
            }
            "ore_vein" => {
                let density = self.getter(v.get("density").unwrap_or(&Value::Null), true);
                let richness = self.getter(v.get("richness").unwrap_or(&Value::Null), true);
                let gap = self.getter(v.get("filler_gap").unwrap_or(&Value::Null), false);
                Rule::OreVein(Box::new(OreVein {
                    ore: block_state(v.get("ore_block").unwrap_or(&Value::Null)),
                    raw: block_state(v.get("raw_ore_block").unwrap_or(&Value::Null)),
                    filler: block_state(v.get("filler_block").unwrap_or(&Value::Null)),
                    chance: v.get("raw_ore_chance").and_then(Value::as_f64).unwrap_or(0.02) as f32,
                    density,
                    richness,
                    gap,
                }))
            }
            other => {
                eprintln!("[mcap-worldgen v26] unsupported material rule '{other}'");
                Rule::Sequence(vec![])
            }
        }
    }

    fn anchor(&self, v: Option<&Value>) -> i32 {
        v.and_then(Anchor::parse).map(|a| a.resolve(&self.anchors)).unwrap_or(0)
    }

    fn cond(&mut self, v: &Value) -> Cond {
        if let Value::String(s) = v {
            let Some(j) = self.pack.get("worldgen/material_condition", s) else {
                eprintln!("[mcap-worldgen v26] missing material_condition '{s}'");
                return Cond::Const(false);
            };
            return self.cond(&j);
        }
        let ty = v.get("type").and_then(Value::as_str).unwrap_or("");
        let gi = |k: &str| v.get(k).and_then(Value::as_i64).unwrap_or(0) as i32;
        let gb = |k: &str| v.get(k).and_then(Value::as_bool).unwrap_or(false);
        match ty.strip_prefix("minecraft:").unwrap_or(ty) {
            "biome" => {
                let mut out = Vec::new();
                let add = |s: &str, out: &mut Vec<BiomeId>| {
                    if let Some(t) = s.strip_prefix('#') {
                        for b in self.pack.tag("worldgen/biome", t) {
                            out.push(biome::id(&b));
                        }
                    } else {
                        out.push(biome::id(s));
                    }
                };
                match v.get("biome_is") {
                    Some(Value::String(s)) => add(s, &mut out),
                    Some(Value::Array(a)) => {
                        for s in a.iter().filter_map(Value::as_str) {
                            add(s, &mut out);
                        }
                    }
                    _ => {}
                }
                self.biome_conds += 1;
                Cond::Biome(self.biome_conds - 1, out)
            }
            "noise_threshold" => {
                let name = v.get("noise").and_then(Value::as_str).unwrap_or("");
                let noise = self.comp.noises.instance(&super::df::ns(name));
                Cond::Noise {
                    noise,
                    min: v.get("min_threshold").and_then(Value::as_f64).unwrap_or(0.0),
                    max: v.get("max_threshold").and_then(Value::as_f64).unwrap_or(f64::MAX),
                    is3d: gb("is_3d"),
                }
            }
            "vertical_gradient" => {
                let name = v.get("random_name").and_then(Value::as_str).unwrap_or("");
                let name = super::df::ns(name);
                let random = self.random.from_hash_of(&name).fork_positional();
                Cond::VerticalGradient {
                    random,
                    true_below: self.anchor(v.get("true_at_and_below")),
                    false_above: self.anchor(v.get("false_at_and_above")),
                }
            }
            "y_above" => Cond::YAbove { anchor: self.anchor(v.get("anchor")), mult: gi("surface_depth_multiplier"), add_stone: gb("add_stone_depth") },
            "water" => Cond::Water { offset: gi("offset"), mult: gi("surface_depth_multiplier"), add_stone: gb("add_stone_depth") },
            "temperature" => Cond::Temperature,
            "steep" => Cond::Steep,
            "not" => Cond::Not(Box::new(self.cond(v.get("invert").unwrap_or(&Value::Null)))),
            "hole" => Cond::Hole,
            "above_preliminary_surface" => Cond::AbovePreliminary,
            "stone_depth" => Cond::StoneDepth {
                offset: gi("offset"),
                add_surface: gb("add_surface_depth"),
                secondary: gi("secondary_depth_range"),
                ceiling: v.get("surface_type").and_then(Value::as_str) == Some("ceiling"),
            },
            other => {
                eprintln!("[mcap-worldgen v26] unsupported material condition '{other}'");
                Cond::Const(false)
            }
        }
    }
}

impl MaterialSystem {
    pub fn new(
        pack: &DataPack,
        comp: &mut Compiler,
        rule: &Value,
        random: AnyPositional,
        anchors: AnchorCtx,
        sea_level: i32,
    ) -> MaterialSystem {
        let mut p = Parser { pack, comp, random, anchors, getters: Vec::new(), depth: 0, biome_conds: 0 };
        let r = p.rule(rule);
        let getters = std::mem::take(&mut p.getters);
        let biome_cond_count = p.biome_conds;
        let n = |name: &str| comp.noises.instance(name);
        let mut bands_rng = random.from_hash_of("minecraft:clay_bands");
        let clay_bands = generate_bands(&mut bands_rng);
        let mut legacy = |s: i64| crate::rng::LegacyRandom::new(s);
        let temperature_noise = Noise::Simplex(super::noise::Gradient::new(&mut legacy(1234), 0.0));
        let mut fr = legacy(3456);
        let f1 = super::noise::Gradient::new(&mut fr, 0.0);
        let f2 = super::noise::Gradient::new(&mut fr, 0.0);
        let f3 = super::noise::Gradient::new(&mut fr, 0.0);
        let frozen_noise = Noise::Stack(super::noise::Stack::new(vec![
            super::noise::Layer { noise: Noise::Simplex(f1), freq: 1.0, amp: 0.14285715 },
            super::noise::Layer { noise: Noise::Simplex(f2), freq: 0.5, amp: 0.2857143 },
            super::noise::Layer { noise: Noise::Simplex(f3), freq: 0.25, amp: 0.5714286 },
        ]));
        let biome_info_noise = Noise::Simplex(super::noise::Gradient::new(&mut legacy(2345), 0.0));
        MaterialSystem {
            rule: r,
            getters,
            biome_cond_count,
            sea_level,
            clay_bands,
            clay_offset: n("minecraft:clay_bands_offset"),
            surface_noise: n("minecraft:surface"),
            surface_secondary: n("minecraft:surface_secondary"),
            noise_random: random,
            badlands_pillar: n("minecraft:badlands_pillar"),
            badlands_pillar_roof: n("minecraft:badlands_pillar_roof"),
            badlands_surface: n("minecraft:badlands_surface"),
            iceberg_pillar: n("minecraft:iceberg_pillar"),
            iceberg_pillar_roof: n("minecraft:iceberg_pillar_roof"),
            iceberg_surface: n("minecraft:iceberg_surface"),
            temperature_noise,
            frozen_noise,
            biome_info_noise,
        }
    }

    pub fn surface_depth(&self, x: i32, z: i32) -> i32 {
        let nv = self.surface_noise.get(x as f64, 0.0, z as f64) as f64;
        (nv * 2.75 + 3.0 + self.noise_random.at(x, 0, z).next_double() * 0.25) as i32
    }

    pub fn band(&self, x: i32, y: i32, z: i32) -> BlockId {
        let off = jround_f32(self.clay_offset.get(x as f64, 0.0, z as f64) * 4.0);
        let n = self.clay_bands.len() as i32;
        self.clay_bands[((y + off + n) % n).rem_euclid(n) as usize]
    }

    /// `Biome.getHeightAdjustedTemperature` (no cache needed: pure function).
    pub fn temperature(&self, c: &BiomeClimate, x: i32, y: i32, z: i32) -> f32 {
        let mut base = c.temperature;
        if c.frozen {
            let large = (self.frozen_noise.get2(x as f64 * 0.05, z as f64 * 0.05) * 7.0f32) as f64;
            let edge = self.biome_info_noise.get2(x as f64 * 0.2, z as f64 * 0.2) as f64;
            if large + edge < 0.3 {
                let small = self.biome_info_noise.get2(x as f64 * 0.09, z as f64 * 0.09) as f64;
                if small < 0.8 {
                    base = 0.2;
                }
            }
        }
        let snow = self.sea_level + 17;
        if y > snow {
            let v = self.temperature_noise.get2((x as f32 / 8.0) as f64, (z as f32 / 8.0) as f64) * 8.0;
            base - (v + y as f32 - snow as f32) * 0.05 / 40.0
        } else {
            base
        }
    }
}

fn generate_bands(r: &mut crate::rng::AnyRandom) -> [BlockId; 192] {
    let terracotta = block::id("minecraft:terracotta");
    let orange = block::id("minecraft:orange_terracotta");
    let yellow = block::id("minecraft:yellow_terracotta");
    let brown = block::id("minecraft:brown_terracotta");
    let red = block::id("minecraft:red_terracotta");
    let white = block::id("minecraft:white_terracotta");
    let light_gray = block::id("minecraft:light_gray_terracotta");
    let mut b = [terracotta; 192];
    let n = b.len() as i32;
    let mut i = 0i32;
    while i < n {
        i += r.next_int_bound(5) + 1;
        if i < n {
            b[i as usize] = orange;
        }
        i += 1;
    }
    let mut make = |r: &mut crate::rng::AnyRandom, base: i32, s: BlockId| {
        let count = r.next_int_between_inclusive(6, 15);
        for _ in 0..count {
            let w = base + r.next_int_bound(3);
            let start = r.next_int_bound(n);
            let mut p = 0;
            while start + p < n && p < w {
                b[(start + p) as usize] = s;
                p += 1;
            }
        }
    };
    make(r, 1, yellow);
    make(r, 2, brown);
    make(r, 1, red);
    let white_count = r.next_int_between_inclusive(9, 15);
    let mut k = 0;
    let mut start = 0i32;
    while k < white_count && start < n {
        b[start as usize] = white;
        if start - 1 > 0 && r.next_bool() {
            b[(start - 1) as usize] = light_gray;
        }
        if start + 1 < n && r.next_bool() {
            b[(start + 1) as usize] = light_gray;
        }
        k += 1;
        start += r.next_int_bound(16) + 4;
    }
    b
}
