//! `SurfaceSystem` + data-driven `SurfaceRules`, `BiomeManager` zoom and biome temperature.

use super::chunk::{NoiseChunk, WAY_BELOW_MIN_Y};
use super::density::Builder;
use super::eval::Scratch;
use super::mth;
use super::noise::{NormalNoise, PerlinSimplexNoise};
use super::{Generator, Settings, block_state};
use crate::rng::{AnyPositional, Random};
use anyhow::{Context, Result, bail};
use mcap_core::{BiomeId, BlockId, ChunkColumn, DataPack, biome, block};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::sync::OnceLock;

#[derive(Clone, Debug)]
enum Cond {
    Biome(Vec<BiomeId>),
    Noise { noise: usize, min: f64, max: f64 },
    /// VanillaBackport `SpatialNoiseThresholdConditionSource`: 3D noise at the block.
    Noise3D { noise: usize, min: f64, max: f64 },
    VerticalGradient { random: AnyPositional, true_at: i32, false_at: i32 },
    YAbove { anchor: i32, mul: i32, add_stone: bool },
    Water { offset: i32, mul: i32, add_stone: bool },
    Temperature,
    Steep,
    Not(usize),
    Hole,
    AbovePreliminary,
    StoneDepth { offset: i32, add_surface: bool, secondary: i32, ceiling: bool },
}

impl Cond {
    /// True if the condition only depends on the column (LazyXZCondition).
    fn is_xz(&self) -> bool {
        matches!(self, Cond::Noise { .. } | Cond::Steep | Cond::Hole)
    }
}

#[derive(Clone, Debug)]
enum Rule {
    Bandlands,
    Block(BlockId),
    Seq(Vec<Rule>),
    If(usize, Box<Rule>),
}

/// Biome climate settings needed by surface rules.
#[derive(Clone, Copy, Debug)]
struct BiomeClimate {
    temperature: f32,
    frozen: bool,
}

struct TempNoises {
    temperature: PerlinSimplexNoise,
    frozen: PerlinSimplexNoise,
    info: PerlinSimplexNoise,
}

fn temp_noises() -> &'static TempNoises {
    static T: OnceLock<TempNoises> = OnceLock::new();
    T.get_or_init(|| TempNoises {
        temperature: PerlinSimplexNoise::new_legacy(1234, &[0]),
        frozen: PerlinSimplexNoise::new_legacy(3456, &[-2, -1, 0]),
        info: PerlinSimplexNoise::new_legacy(2345, &[0]),
    })
}

impl BiomeClimate {
    /// `Biome.getHeightAdjustedTemperature` (= `getTemperature`, cache aside).
    fn temperature_at(&self, x: i32, y: i32, z: i32) -> f32 {
        let n = temp_noises();
        let mut t = self.temperature;
        if self.frozen {
            let a = n.frozen.get_value(x as f64 * 0.05, z as f64 * 0.05, false) * 7.0;
            let b = n.info.get_value(x as f64 * 0.2, z as f64 * 0.2, false);
            if a + b < 0.3 {
                let c = n.info.get_value(x as f64 * 0.09, z as f64 * 0.09, false);
                if c < 0.8 {
                    t = 0.2;
                }
            }
        }
        if y > 80 {
            let v = (n.temperature.get_value((x as f32 / 8.0) as f64, (z as f32 / 8.0) as f64, false) * 8.0) as f32;
            t - (v + y as f32 - 80.0) * 0.05 / 40.0
        } else {
            t
        }
    }
}

pub struct SurfaceSystem {
    conds: Vec<Cond>,
    rule: Rule,
    noises: Vec<NormalNoise>,
    random: AnyPositional,
    surface: NormalNoise,
    secondary: NormalNoise,
    clay_offset: NormalNoise,
    clay_bands: Vec<BlockId>,
    badlands_pillar: NormalNoise,
    badlands_roof: NormalNoise,
    badlands_surface: NormalNoise,
    iceberg_pillar: NormalNoise,
    iceberg_roof: NormalNoise,
    iceberg_surface: NormalNoise,
    climates: HashMap<BiomeId, BiomeClimate>,
    /// Tectonic BiomeMixin: temperatures are evaluated `snow_offset` blocks lower.
    snow_offset: i32,
    default_block: BlockId,
    sea_level: i32,
    zoom_seed: i64,
    eroded_badlands: BiomeId,
    frozen_ocean: BiomeId,
    deep_frozen_ocean: BiomeId,
    snow_block: BlockId,
    packed_ice: BlockId,
    water_base: &'static str,
}

struct Parser<'b, 'a> {
    b: &'b mut Builder<'a>,
    conds: Vec<Cond>,
    noises: Vec<NormalNoise>,
    noise_ids: HashMap<String, usize>,
    min_gen_y: i32,
    gen_depth: i32,
}

fn strip(t: &str) -> &str {
    t.strip_prefix("minecraft:").unwrap_or(t)
}

impl Parser<'_, '_> {
    fn anchor(&self, v: &Value) -> Result<i32> {
        if let Some(a) = v.get("absolute").and_then(Value::as_i64) {
            return Ok(a as i32);
        }
        if let Some(a) = v.get("above_bottom").and_then(Value::as_i64) {
            return Ok(self.min_gen_y + a as i32);
        }
        if let Some(a) = v.get("below_top").and_then(Value::as_i64) {
            return Ok(self.gen_depth - 1 + self.min_gen_y - a as i32);
        }
        bail!("bad vertical anchor {v}")
    }

    fn cond(&mut self, v: &Value) -> Result<usize> {
        let t = strip(v.get("type").and_then(Value::as_str).context("condition type")?);
        let c = match t {
            "biome" => {
                let mut l: Vec<BiomeId> =
                    v.get("biome_is").and_then(Value::as_array).context("biome_is")?.iter().filter_map(|b| b.as_str()).map(biome::id).collect();
                l.sort();
                Cond::Biome(l)
            }
            "noise_threshold" | "mcap:noise_threshold_3d" => {
                let id = v.get("noise").and_then(Value::as_str).context("noise")?;
                let id = if id.contains(':') { id.to_string() } else { format!("minecraft:{id}") };
                let idx = match self.noise_ids.get(&id) {
                    Some(&i) => i,
                    None => {
                        let n = self.b.plain_noise(&id)?;
                        self.noises.push(n);
                        self.noise_ids.insert(id, self.noises.len() - 1);
                        self.noises.len() - 1
                    }
                };
                let min = v.get("min_threshold").and_then(Value::as_f64).context("min_threshold")?;
                let max = v.get("max_threshold").and_then(Value::as_f64).context("max_threshold")?;
                if t == "noise_threshold" { Cond::Noise { noise: idx, min, max } } else { Cond::Noise3D { noise: idx, min, max } }
            }
            "vertical_gradient" => {
                let name = v.get("random_name").and_then(Value::as_str).context("random_name")?;
                let name = if name.contains(':') { name.to_string() } else { format!("minecraft:{name}") };
                Cond::VerticalGradient {
                    random: self.b.random().from_hash_of(&name).fork_positional(),
                    true_at: self.anchor(v.get("true_at_and_below").context("true_at_and_below")?)?,
                    false_at: self.anchor(v.get("false_at_and_above").context("false_at_and_above")?)?,
                }
            }
            "y_above" => Cond::YAbove {
                anchor: self.anchor(v.get("anchor").context("anchor")?)?,
                mul: v.get("surface_depth_multiplier").and_then(Value::as_i64).unwrap_or(0) as i32,
                add_stone: v.get("add_stone_depth").and_then(Value::as_bool).unwrap_or(false),
            },
            "water" => Cond::Water {
                offset: v.get("offset").and_then(Value::as_i64).unwrap_or(0) as i32,
                mul: v.get("surface_depth_multiplier").and_then(Value::as_i64).unwrap_or(0) as i32,
                add_stone: v.get("add_stone_depth").and_then(Value::as_bool).unwrap_or(false),
            },
            "temperature" => Cond::Temperature,
            "steep" => Cond::Steep,
            "not" => {
                let i = self.cond(v.get("invert").context("invert")?)?;
                Cond::Not(i)
            }
            "hole" => Cond::Hole,
            "above_preliminary_surface" => Cond::AbovePreliminary,
            "stone_depth" => Cond::StoneDepth {
                offset: v.get("offset").and_then(Value::as_i64).unwrap_or(0) as i32,
                add_surface: v.get("add_surface_depth").and_then(Value::as_bool).unwrap_or(false),
                secondary: v.get("secondary_depth_range").and_then(Value::as_i64).unwrap_or(0) as i32,
                ceiling: v.get("surface_type").and_then(Value::as_str) == Some("ceiling"),
            },
            o => bail!("unsupported surface condition {o}"),
        };
        self.conds.push(c);
        Ok(self.conds.len() - 1)
    }

    fn rule(&mut self, v: &Value) -> Result<Rule> {
        let t = strip(v.get("type").and_then(Value::as_str).context("rule type")?);
        Ok(match t {
            "bandlands" => Rule::Bandlands,
            "block" => Rule::Block(block_state(v.get("result_state").context("result_state")?)),
            "sequence" => {
                let l = v.get("sequence").and_then(Value::as_array).context("sequence")?;
                let mut out = Vec::with_capacity(l.len());
                for r in l {
                    out.push(self.rule(r)?);
                }
                if out.len() == 1 { out.pop().unwrap() } else { Rule::Seq(out) }
            }
            "condition" => {
                let c = self.cond(v.get("if_true").context("if_true")?)?;
                let r = self.rule(v.get("then_run").context("then_run")?)?;
                Rule::If(c, Box::new(r))
            }
            o => bail!("unsupported surface rule {o}"),
        })
    }
}

fn generate_bands(r: &mut impl Random, t: &[BlockId; 7]) -> Vec<BlockId> {
    // t = [terracotta, orange, yellow, brown, red, white, light_gray]
    let mut b = vec![t[0]; 192];
    let mut i = 0usize;
    while i < b.len() {
        i += r.next_int_bound(5) as usize + 1;
        if i < b.len() {
            b[i] = t[1];
        }
        i += 1;
    }
    make_bands(r, &mut b, 1, t[2]);
    make_bands(r, &mut b, 2, t[3]);
    make_bands(r, &mut b, 1, t[4]);
    let n = r.next_int_between_inclusive(9, 15);
    let mut count = 0;
    let mut i = 0usize;
    while count < n && i < b.len() {
        b[i] = t[5];
        if i as i32 - 1 > 0 && r.next_bool() {
            b[i - 1] = t[6];
        }
        if i + 1 < b.len() && r.next_bool() {
            b[i + 1] = t[6];
        }
        count += 1;
        i += r.next_int_bound(16) as usize + 4;
    }
    b
}

fn make_bands(r: &mut impl Random, b: &mut [BlockId], base: i32, st: BlockId) {
    let n = r.next_int_between_inclusive(6, 15);
    for _ in 0..n {
        let len = base + r.next_int_bound(3);
        let start = r.next_int_bound(b.len() as i32);
        let mut k = 0;
        while start + k < b.len() as i32 && k < len {
            b[(start + k) as usize] = st;
            k += 1;
        }
    }
}

/// `BiomeManager.obfuscateSeed`: first 8 bytes (LE) of SHA-256 of the seed's LE bytes.
pub fn obfuscate_seed(seed: i64) -> i64 {
    let h = Sha256::digest(seed.to_le_bytes());
    i64::from_le_bytes(h[0..8].try_into().unwrap())
}

#[inline(always)]
fn lcg_next(s: i64, v: i64) -> i64 {
    let s = s.wrapping_mul(s.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407));
    s.wrapping_add(v)
}

#[inline(always)]
fn fiddle(s: i64) -> f64 {
    let d = (s >> 24).rem_euclid(1024) as f64 / 1024.0;
    (d - 0.5) * 0.9
}

fn fiddled_distance(seed: i64, x: i32, y: i32, z: i32, dx: f64, dy: f64, dz: f64) -> f64 {
    let mut s = seed;
    s = lcg_next(s, x as i64);
    s = lcg_next(s, y as i64);
    s = lcg_next(s, z as i64);
    s = lcg_next(s, x as i64);
    s = lcg_next(s, y as i64);
    s = lcg_next(s, z as i64);
    let fx = fiddle(s);
    s = lcg_next(s, seed);
    let fy = fiddle(s);
    s = lcg_next(s, seed);
    let fz = fiddle(s);
    (dz + fz) * (dz + fz) + (dy + fy) * (dy + fy) + (dx + fx) * (dx + fx)
}

/// `BiomeManager.getBiome` zoom: returns the quart coordinates to read.
pub fn zoom(seed: i64, x: i32, y: i32, z: i32) -> (i32, i32, i32) {
    let x = x - 2;
    let y = y - 2;
    let z = z - 2;
    let qx = x >> 2;
    let qy = y >> 2;
    let qz = z >> 2;
    let fx = (x & 3) as f64 / 4.0;
    let fy = (y & 3) as f64 / 4.0;
    let fz = (z & 3) as f64 / 4.0;
    let mut best = 0;
    let mut bd = f64::INFINITY;
    for i in 0..8 {
        let ux = i & 4 == 0;
        let uy = i & 2 == 0;
        let uz = i & 1 == 0;
        let d = fiddled_distance(
            seed,
            if ux { qx } else { qx + 1 },
            if uy { qy } else { qy + 1 },
            if uz { qz } else { qz + 1 },
            if ux { fx } else { fx - 1.0 },
            if uy { fy } else { fy - 1.0 },
            if uz { fz } else { fz - 1.0 },
        );
        if bd > d {
            best = i;
            bd = d;
        }
    }
    (if best & 4 == 0 { qx } else { qx + 1 }, if best & 2 == 0 { qy } else { qy + 1 }, if best & 1 == 0 { qz } else { qz + 1 })
}

impl SurfaceSystem {
    pub fn new(pack: &DataPack, b: &mut Builder, rule: &Value, s: &Settings, seed: i64, settings_id: Option<&str>) -> Result<SurfaceSystem> {
        let mut p = Parser {
            b,
            conds: Vec::new(),
            noises: Vec::new(),
            noise_ids: HashMap::new(),
            min_gen_y: s.min_y,
            gen_depth: s.height,
        };
        let mut rule = p.rule(rule)?;
        // VanillaBackport NoiseBasedChunkGeneratorMixin: overworld rules are prefixed.
        if settings_id == Some("minecraft:overworld") && p.b.mods.vanillabackport.is_some() {
            let vb = p.rule(&vanillabackport_rules())?;
            rule = Rule::Seq(vec![vb, rule]);
        }
        let random = p.b.random();
        let mut n = |id: &str| p.b.plain_noise(id);
        let surface = n("minecraft:surface")?;
        let secondary = n("minecraft:surface_secondary")?;
        let clay_offset = n("minecraft:clay_bands_offset")?;
        let badlands_pillar = n("minecraft:badlands_pillar")?;
        let badlands_roof = n("minecraft:badlands_pillar_roof")?;
        let badlands_surface = n("minecraft:badlands_surface")?;
        let iceberg_pillar = n("minecraft:iceberg_pillar")?;
        let iceberg_roof = n("minecraft:iceberg_pillar_roof")?;
        let iceberg_surface = n("minecraft:iceberg_surface")?;
        let terr = [
            block::id("minecraft:terracotta"),
            block::id("minecraft:orange_terracotta"),
            block::id("minecraft:yellow_terracotta"),
            block::id("minecraft:brown_terracotta"),
            block::id("minecraft:red_terracotta"),
            block::id("minecraft:white_terracotta"),
            block::id("minecraft:light_gray_terracotta"),
        ];
        let clay_bands = generate_bands(&mut random.from_hash_of("minecraft:clay_bands"), &terr);
        let mut climates = HashMap::new();
        for id in pack.list("worldgen/biome") {
            if let Some(v) = pack.get("worldgen/biome", &id) {
                let t = v.get("temperature").and_then(Value::as_f64).unwrap_or(0.5) as f32;
                let frozen = v.get("temperature_modifier").and_then(Value::as_str).map(strip) == Some("frozen");
                climates.insert(biome::id(&id), BiomeClimate { temperature: t, frozen });
            }
        }
        // Lithostitched eplace_climate modifiers.
        let mods = super::mods::Mods::from_pack(pack);
        for (_, m) in mods.modifiers(pack, "lithostitched:replace_climate") {
            let mut targets: Vec<String> = Vec::new();
            let mut add = |s: &str| {
                if let Some(tag) = s.strip_prefix('#') {
                    targets.extend(pack.tag("worldgen/biome", tag));
                } else {
                    targets.push(s.to_string());
                }
            };
            match m.get("biomes") {
                Some(Value::String(s)) => add(s),
                Some(Value::Array(a)) => a.iter().filter_map(Value::as_str).for_each(&mut add),
                _ => {}
            }
            let cl = m.get("climate").cloned().unwrap_or(Value::Null);
            for t in targets {
                let e = climates.entry(biome::id(&t)).or_insert(BiomeClimate { temperature: 0.5, frozen: false });
                if let Some(v) = cl.get("temperature").and_then(Value::as_f64) {
                    e.temperature = v as f32;
                }
                if let Some(v) = cl.get("temperature_modifier").and_then(Value::as_str) {
                    e.frozen = strip(v) == "frozen";
                }
            }
        }
        let snow_offset = mods.tectonic.as_ref().map(|t| t.snow_start_offset).unwrap_or(0);
        let conds = std::mem::take(&mut p.conds);
        let noises = std::mem::take(&mut p.noises);
        Ok(SurfaceSystem {
            conds,
            rule,
            noises,
            random,
            surface,
            secondary,
            clay_offset,
            clay_bands,
            badlands_pillar,
            badlands_roof,
            badlands_surface,
            iceberg_pillar,
            iceberg_roof,
            iceberg_surface,
            climates,
            snow_offset,
            default_block: s.default_block,
            sea_level: s.sea_level,
            zoom_seed: obfuscate_seed(seed),
            eroded_badlands: biome::id("minecraft:eroded_badlands"),
            frozen_ocean: biome::id("minecraft:frozen_ocean"),
            deep_frozen_ocean: biome::id("minecraft:deep_frozen_ocean"),
            snow_block: block::id("minecraft:snow_block"),
            packed_ice: block::id("minecraft:packed_ice"),
            water_base: "minecraft:water",
        })
    }

    /// True if no surface rule can produce air or a fluid, i.e. rules never change
    /// WORLD_SURFACE_WG heights or the inputs of the iceberg extension.
    pub fn rules_keep_heights(&self) -> bool {
        fn ok(r: &Rule) -> bool {
            match r {
                Rule::Bandlands => true,
                Rule::Block(b) => {
                    let n = block::name(*b);
                    let base = block::base_name(*b);
                    !block::is_air(*b) && base != "minecraft:water" && base != "minecraft:lava" && !n.contains("waterlogged=true")
                }
                Rule::Seq(l) => l.iter().all(ok),
                Rule::If(_, r) => ok(r),
            }
        }
        ok(&self.rule)
    }

    fn surface_depth(&self, x: i32, z: i32) -> i32 {
        let v = self.surface.get_value(x as f64, 0.0, z as f64);
        (v * 2.75 + 3.0 + self.random.at(x, 0, z).next_double() * 0.25) as i32
    }

    fn band(&self, x: i32, y: i32, z: i32) -> BlockId {
        let off = mth::jround(self.clay_offset.get_value(x as f64, 0.0, z as f64) * 4.0) as i32;
        let n = self.clay_bands.len() as i32;
        self.clay_bands[((y + off + n) % n) as usize]
    }

    fn climate(&self, b: BiomeId) -> BiomeClimate {
        self.climates.get(&b).copied().unwrap_or(BiomeClimate { temperature: 0.5, frozen: false })
    }

    /// `SurfaceSystem.buildSurface`. With `rules == false` only the height-changing parts run
    /// (eroded badlands pillars, icebergs); exact for heights when [`Self::rules_keep_heights`].
    pub fn build(&self, wg: &Generator, col: &mut ChunkColumn, nc: &mut NoiseChunk, s: &mut Scratch, rules: bool) {
        let mut st = Ctx::new(self, wg, col);
        let min_x = col.cx * 16;
        let min_z = col.cz * 16;
        let min_y = col.min_y;
        let legacy = wg.s.legacy_random;
        for lx in 0..16 {
            for lz in 0..16 {
                let bx = min_x + lx;
                let bz = min_z + lz;
                let h1 = st.height(lx, lz) + 1;
                let b = st.biome(wg, col, s, bx, if legacy { 0 } else { h1 }, bz);
                if b == self.eroded_badlands {
                    self.eroded_badlands_ext(&mut st, col, bx, bz, h1);
                }
                let h2 = st.height(lx, lz) + 1;
                st.update_xz(self, bx, bz);
                let h2 = if rules { h2 } else { min_y - 1 };
                let mut stone_above = 0;
                let mut water_height = i32::MIN;
                let mut next_ceiling = i32::MAX;
                let mut y = h2;
                while y >= min_y {
                    let state = st.get(col, lx, y, lz);
                    if block::is_air(state) {
                        stone_above = 0;
                        water_height = i32::MIN;
                    } else if st.is_fluid(state) {
                        if water_height == i32::MIN {
                            water_height = y + 1;
                        }
                    } else {
                        if next_ceiling >= y {
                            next_ceiling = WAY_BELOW_MIN_Y;
                            let mut yy = y - 1;
                            while yy >= min_y - 1 {
                                let b2 = st.get(col, lx, yy, lz);
                                if block::is_air(b2) || st.is_fluid(b2) {
                                    next_ceiling = yy + 1;
                                    break;
                                }
                                yy -= 1;
                            }
                        }
                        stone_above += 1;
                        let stone_below = y - next_ceiling + 1;
                        st.update_y(stone_above, stone_below, water_height, y);
                        if state == self.default_block {
                            if let Some(r) = self.apply(&self.rule, &mut st, wg, col, nc, s) {
                                st.set(col, lx, y, lz, r);
                            }
                        }
                    }
                    y -= 1;
                }
                if b == self.frozen_ocean || b == self.deep_frozen_ocean {
                    let msl = st.min_surface_level(wg, nc, s);
                    self.frozen_ocean_ext(&mut st, col, msl, b, bx, bz, h1);
                }
            }
        }
    }

    fn apply(&self, r: &Rule, st: &mut Ctx, wg: &Generator, col: &ChunkColumn, nc: &mut NoiseChunk, s: &mut Scratch) -> Option<BlockId> {
        match r {
            Rule::Block(b) => Some(*b),
            Rule::Bandlands => Some(self.band(st.x, st.y, st.z)),
            Rule::Seq(l) => {
                for r in l {
                    if let Some(b) = self.apply(r, st, wg, col, nc, s) {
                        return Some(b);
                    }
                }
                None
            }
            Rule::If(c, r) => {
                if self.test(*c, st, wg, col, nc, s) {
                    self.apply(r, st, wg, col, nc, s)
                } else {
                    None
                }
            }
        }
    }

    fn test(&self, c: usize, st: &mut Ctx, wg: &Generator, col: &ChunkColumn, nc: &mut NoiseChunk, s: &mut Scratch) -> bool {
        let cond = &self.conds[c];
        let epoch = if cond.is_xz() { st.xz_epoch } else { st.y_epoch };
        if st.memo[c].0 == epoch {
            return st.memo[c].1;
        }
        let v = match cond {
            Cond::Biome(list) => {
                let b = st.block_biome(wg, col, s);
                list.binary_search(&b).is_ok()
            }
            Cond::Noise { noise, min, max } => {
                let v = self.noises[*noise].get_value(st.x as f64, 0.0, st.z as f64);
                v >= *min && v <= *max
            }
            Cond::Noise3D { noise, min, max } => {
                let v = self.noises[*noise].get_value(st.x as f64, st.y as f64, st.z as f64);
                v >= *min && v <= *max
            }
            Cond::VerticalGradient { random, true_at, false_at } => {
                let y = st.y;
                if y <= *true_at {
                    true
                } else if y >= *false_at {
                    false
                } else {
                    let p = mth::map(y as f64, *true_at as f64, *false_at as f64, 1.0, 0.0);
                    let mut r = random.at(st.x, y, st.z);
                    (r.next_float() as f64) < p
                }
            }
            Cond::YAbove { anchor, mul, add_stone } => {
                st.y + if *add_stone { st.stone_above } else { 0 } >= anchor + st.surface_depth * mul
            }
            Cond::Water { offset, mul, add_stone } => {
                st.water_height == i32::MIN
                    || st.y + if *add_stone { st.stone_above } else { 0 } >= st.water_height + offset + st.surface_depth * mul
            }
            Cond::Temperature => {
                let b = st.block_biome(wg, col, s);
                self.climate(b).temperature_at(st.x, st.y - self.snow_offset, st.z) < 0.15
            }
            Cond::Steep => {
                let lx = st.x & 15;
                let lz = st.z & 15;
                let z0 = (lz - 1).max(0);
                let z1 = (lz + 1).min(15);
                let a = st.height(lx, z0);
                let b = st.height(lx, z1);
                if b >= a + 4 {
                    true
                } else {
                    let x0 = (lx - 1).max(0);
                    let x1 = (lx + 1).min(15);
                    st.height(x0, lz) >= st.height(x1, lz) + 4
                }
            }
            Cond::Not(i) => !self.test(*i, st, wg, col, nc, s),
            Cond::Hole => st.surface_depth <= 0,
            Cond::AbovePreliminary => st.y >= st.min_surface_level(wg, nc, s),
            Cond::StoneDepth { offset, add_surface, secondary, ceiling } => {
                let depth = if *ceiling { st.stone_below } else { st.stone_above };
                let sd = if *add_surface { st.surface_depth } else { 0 };
                let sec = if *secondary == 0 {
                    0
                } else {
                    mth::map(st.secondary(self), -1.0, 1.0, 0.0, *secondary as f64) as i32
                };
                depth <= 1 + offset + sd + sec
            }
        };
        st.memo[c] = (epoch, v);
        v
    }

    fn eroded_badlands_ext(&self, st: &mut Ctx, col: &mut ChunkColumn, x: i32, z: i32, h1: i32) {
        let d = mth::jmin(
            (self.badlands_surface.get_value(x as f64, 0.0, z as f64) * 8.25).abs(),
            self.badlands_pillar.get_value(x as f64 * 0.2, 0.0, z as f64 * 0.2) * 15.0,
        );
        if d <= 0.0 {
            return;
        }
        let roof = (self.badlands_roof.get_value(x as f64 * 0.75, 0.0, z as f64 * 0.75) * 1.5).abs();
        let top = 64.0 + mth::jmin(d * d * 2.5, (roof * 50.0).ceil() + 24.0);
        let t = mth::floor(top);
        if h1 > t {
            return;
        }
        let (lx, lz) = (x & 15, z & 15);
        let mut y = t;
        while y >= col.min_y {
            let b = st.get(col, lx, y, lz);
            if block::base_name(b) == block::base_name(self.default_block) {
                break;
            }
            if block::base_name(b) == self.water_base {
                return;
            }
            y -= 1;
        }
        let mut y = t;
        while y >= col.min_y && block::is_air(st.get(col, lx, y, lz)) {
            st.set(col, lx, y, lz, self.default_block);
            y -= 1;
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn frozen_ocean_ext(&self, st: &mut Ctx, col: &mut ChunkColumn, min_surface: i32, b: BiomeId, x: i32, z: i32, h1: i32) {
        let d = mth::jmin(
            (self.iceberg_surface.get_value(x as f64, 0.0, z as f64) * 8.25).abs(),
            self.iceberg_pillar.get_value(x as f64 * 1.28, 0.0, z as f64 * 1.28) * 15.0,
        );
        if d <= 1.8 {
            return;
        }
        let roof = (self.iceberg_roof.get_value(x as f64 * 1.17, 0.0, z as f64 * 1.17) * 1.5).abs();
        let mut top = mth::jmin(d * d * 1.2, (roof * 40.0).ceil() + 14.0);
        if self.climate(b).temperature_at(x, 63 - self.snow_offset, z) > 0.1 {
            top -= 2.0;
        }
        let bottom;
        if top > 2.0 {
            bottom = self.sea_level as f64 - top - 7.0;
            top += self.sea_level as f64;
        } else {
            top = 0.0;
            bottom = 0.0;
        }
        let mut r = self.random.at(x, 0, z);
        let max_snow = 2 + r.next_int_bound(4);
        let snow_y = self.sea_level + 18 + r.next_int_bound(10);
        let mut count = 0;
        let (lx, lz) = (x & 15, z & 15);
        let top_i = top as i32;
        let bottom_i = bottom as i32;
        let mut y = h1.max(top_i + 1);
        while y >= min_surface {
            let cur = st.get(col, lx, y, lz);
            let place = (block::is_air(cur) && y < top_i && r.next_double() > 0.01)
                || (block::base_name(cur) == self.water_base && y > bottom_i && y < self.sea_level && bottom != 0.0 && r.next_double() > 0.15);
            if place {
                if count <= max_snow && y > snow_y {
                    st.set(col, lx, y, lz, self.snow_block);
                    count += 1;
                } else {
                    st.set(col, lx, y, lz, self.packed_ice);
                }
            }
            y -= 1;
        }
    }
}

/// `SurfaceRules.Context` + chunk access (`BlockColumn`, live WORLD_SURFACE_WG heightmap).
struct Ctx<'a> {
    sys: &'a SurfaceSystem,
    min_y: i32,
    max_y: i32,
    /// first available y (top non-air + 1) per column, index z*16+x
    hm: [i32; 256],
    /// per block id: 0 unknown, 1 not fluid, 2 fluid
    fluid_cache: Vec<u8>,
    memo: Vec<(u64, bool)>,
    xz_epoch: u64,
    y_epoch: u64,
    x: i32,
    z: i32,
    y: i32,
    surface_depth: i32,
    secondary: Option<f64>,
    min_surface: Option<i32>,
    water_height: i32,
    stone_above: i32,
    stone_below: i32,
    biome: Option<BiomeId>,
    /// noise biome cache (quart coords) for the zoom
    qcache: super::eval::FastMap<(i32, i32, i32), BiomeId>,
    bhint: Option<usize>,
}

impl<'a> Ctx<'a> {
    fn new(sys: &'a SurfaceSystem, _gen: &Generator, col: &ChunkColumn) -> Self {
        let mut hm = [col.min_y; 256];
        for i in 0..256 {
            let h = col.heightmap[i];
            hm[i] = if h == i16::MIN { col.min_y } else { h as i32 };
        }
        Ctx {
            sys,
            min_y: col.min_y,
            max_y: col.min_y + col.height as i32,
            hm,
            fluid_cache: Vec::new(),
            memo: vec![(0, false); sys.conds.len()],
            xz_epoch: 1,
            y_epoch: 1,
            x: 0,
            z: 0,
            y: 0,
            surface_depth: 0,
            secondary: None,
            min_surface: None,
            water_height: 0,
            stone_above: 0,
            stone_below: 0,
            biome: None,
            qcache: Default::default(),
            bhint: None,
        }
    }

    /// `chunk.getHeight(WORLD_SURFACE_WG, x, z)` (top block y, or min_y - 1).
    fn height(&self, lx: i32, lz: i32) -> i32 {
        self.hm[(lz * 16 + lx) as usize] - 1
    }

    fn get(&self, col: &ChunkColumn, lx: i32, y: i32, lz: i32) -> BlockId {
        if y < self.min_y || y >= self.max_y {
            return block::VOID_AIR;
        }
        col.get(lx as usize, y, lz as usize)
    }

    fn set(&mut self, col: &mut ChunkColumn, lx: i32, y: i32, lz: i32, b: BlockId) {
        if y < self.min_y || y >= self.max_y {
            return;
        }
        col.set(lx as usize, y, lz as usize, b);
        let i = (lz * 16 + lx) as usize;
        if !block::is_air(b) && y >= self.hm[i] {
            self.hm[i] = y + 1;
        }
    }

    #[inline]
    fn is_fluid(&mut self, b: BlockId) -> bool {
        let i = b.0 as usize;
        if i >= self.fluid_cache.len() {
            self.fluid_cache.resize(i + 1, 0);
        }
        if self.fluid_cache[i] == 0 {
            let n = block::base_name(b);
            self.fluid_cache[i] = if n == "minecraft:water" || n == "minecraft:lava" { 2 } else { 1 };
        }
        self.fluid_cache[i] == 2
    }

    fn update_xz(&mut self, sys: &SurfaceSystem, x: i32, z: i32) {
        self.xz_epoch += 1;
        self.y_epoch += 1;
        self.x = x;
        self.z = z;
        self.surface_depth = sys.surface_depth(x, z);
        self.secondary = None;
        self.min_surface = None;
    }

    fn update_y(&mut self, stone_above: i32, stone_below: i32, water: i32, y: i32) {
        self.y_epoch += 1;
        self.biome = None;
        self.y = y;
        self.water_height = water;
        self.stone_below = stone_below;
        self.stone_above = stone_above;
    }

    fn secondary(&mut self, sys: &SurfaceSystem) -> f64 {
        if let Some(v) = self.secondary {
            return v;
        }
        let v = sys.secondary.get_value(self.x as f64, 0.0, self.z as f64);
        self.secondary = Some(v);
        v
    }

    fn min_surface_level(&mut self, wg: &Generator, nc: &mut NoiseChunk, s: &mut Scratch) -> i32 {
        if let Some(v) = self.min_surface {
            return v;
        }
        let cx = self.x >> 4;
        let cz = self.z >> 4;
        let p0 = nc.preliminary_surface_level(wg, cx << 4, cz << 4, s);
        let p1 = nc.preliminary_surface_level(wg, (cx + 1) << 4, cz << 4, s);
        let p2 = nc.preliminary_surface_level(wg, cx << 4, (cz + 1) << 4, s);
        let p3 = nc.preliminary_surface_level(wg, (cx + 1) << 4, (cz + 1) << 4, s);
        let fx = ((self.x & 15) as f32 / 16.0) as f64;
        let fz = ((self.z & 15) as f32 / 16.0) as f64;
        let l = mth::floor(mth::lerp2(fx, fz, p0 as f64, p1 as f64, p2 as f64, p3 as f64));
        let v = l.wrapping_add(self.surface_depth).wrapping_sub(8);
        self.min_surface = Some(v);
        v
    }

    /// Noise biome as stored in chunks (quart y clamped to the chunk range).
    fn noise_biome(&mut self, wg: &Generator, col: &ChunkColumn, s: &mut Scratch, qx: i32, qy: i32, qz: i32) -> BiomeId {
        let qmin = col.min_y >> 2;
        let qmax = qmin + (col.height as i32 >> 2) - 1;
        let qy = qy.clamp(qmin, qmax);
        if qx >> 2 == col.cx && qz >> 2 == col.cz {
            return col.biome_at_quart((qx & 3) as usize, qy, (qz & 3) as usize);
        }
        if let Some(&b) = self.qcache.get(&(qx, qy, qz)) {
            return b;
        }
        let b = wg.stored_biome_hint(qx, qy, qz, s, &mut self.bhint);
        self.qcache.insert((qx, qy, qz), b);
        b
    }

    fn biome(&mut self, wg: &Generator, col: &ChunkColumn, s: &mut Scratch, x: i32, y: i32, z: i32) -> BiomeId {
        let (qx, qy, qz) = zoom(self.sys.zoom_seed, x, y, z);
        self.noise_biome(wg, col, s, qx, qy, qz)
    }

    fn block_biome(&mut self, wg: &Generator, col: &ChunkColumn, s: &mut Scratch) -> BiomeId {
        if let Some(b) = self.biome {
            return b;
        }
        let b = self.biome(wg, col, s, self.x, self.y, self.z);
        self.biome = Some(b);
        b
    }
}


/// `ModSurfaceRuleData.makeRules()` of VanillaBackport, as JSON (float literals widened like Java).
fn vanillabackport_rules() -> Value {
    let f = |x: f32| x as f64;
    let st = |n: &str| serde_json::json!({"type": "minecraft:block", "result_state": {"Name": n}});
    let n3 = |min: f64, max: f64, then: Value| {
        serde_json::json!({"type": "minecraft:condition",
            "if_true": {"type": "mcap:noise_threshold_3d", "noise": "minecraft:sulfur_cave_gradient", "min_threshold": min, "max_threshold": max},
            "then_run": then})
    };
    serde_json::json!({"type": "minecraft:sequence", "sequence": [
        {"type": "minecraft:condition", "if_true": {"type": "minecraft:biome", "biome_is": ["minecraft:dappled_forest"]},
         "then_run": {"type": "minecraft:condition",
            "if_true": {"type": "minecraft:noise_threshold", "noise": "minecraft:small_patch", "min_threshold": f(1.2), "max_threshold": f64::MAX},
            "then_run": st("minecraft:coarse_dirt")}},
        {"type": "minecraft:condition", "if_true": {"type": "minecraft:biome", "biome_is": ["minecraft:sulfur_caves"]},
         "then_run": {"type": "minecraft:sequence", "sequence": [
            {"type": "minecraft:condition",
             "if_true": {"type": "minecraft:vertical_gradient", "random_name": "minecraft:bedrock",
                         "true_at_and_below": {"above_bottom": 0}, "false_at_and_above": {"above_bottom": 5}},
             "then_run": st("minecraft:bedrock")},
            n3(f(-0.4), f(-0.1), st("minecraft:cinnabar")),
            n3(0.0, f(0.4), st("minecraft:sulfur")),
            n3(f(0.4), f64::MAX, st("minecraft:cinnabar")),
            {"type": "minecraft:condition", "if_true": {"type": "minecraft:above_preliminary_surface"}, "then_run": st("minecraft:stone")}
         ]}}
    ]})
}