//! v1_21 dialect: bit-exact port of Minecraft Java 1.19.3 .. 1.21.x world generation
//! (`NoiseBasedChunkGenerator` noise + surface stages, multi-noise biomes).
//!
//! Layout:
//! * [`noise`], [`mth`] – noise primitives with exact Java double semantics.
//! * [`density`], [`eval`] – density function DAG and `NoiseChunk`-equivalent evaluation.
//! * [`climate`], [`overworld_biomes`] – biome parameter lists and the vanilla RTree search.
//! * [`chunk`] – terrain fill (`doFill`), aquifers, ore veins.
//! * [`surface`] – surface rules, `SurfaceSystem`, `BiomeManager` zoom.
//!
//! Verified block-for-block against vanilla 1.21.1 servers (overworld seeds 12345/42/7,
//! Nether, End) and 1.20.1 using "bare" reference worlds (carvers/features stripped), see
//! `examples/verify.rs`.
//!
//! # Integration notes
//! * [`create`] builds a generator for `minecraft:overworld`, `minecraft:the_nether`,
//!   `minecraft:the_end` or any datapack dimension using a `minecraft:noise` generator with
//!   `multi_noise` (preset or explicit `biomes` list), `the_end` or `fixed` biome sources.
//!   Dimension JSON comes from `dimension/*.json` or, if absent, `world_preset/normal.json`.
//! * `GenInfo.min_y/height` are the dimension type's build range; chunk columns cover it
//!   (the noise range may be smaller, e.g. the Nether fills y 0..128 of 0..256).
//! * Block states are interned as full canonical states (`minecraft:water[level=0]`,
//!   `minecraft:grass_block[snowy=false]`, `minecraft:deepslate[axis=y]`), exactly like
//!   `mcap_anvil` palettes.
//! * All methods are `&self` and thread-safe; per-thread scratch (memo tables, cross-chunk
//!   preliminary-surface and corner-column caches) lives in a thread-local keyed by generator.
//! * Generation corresponds to vanilla proto-chunks at `noise`/`surface` status for a world
//!   without structures: the beardifier (terrain adaptation around structures) and blending
//!   with pre-1.18 chunks are not modelled.

pub mod chunk;
pub mod climate;
pub mod density;
pub mod eval;
pub mod mods;
pub mod mth;
pub mod noise;
pub mod overworld_biomes;
pub mod surface;

use crate::rng::{AnyPositional, AnyRandom, LegacyRandom, XoroshiroRandom};
use crate::{GenInfo, WorldGenerator};
use anyhow::{Context, Result, bail};
use climate::RTree;
use density::{Builder, Graph, NodeId};
use eval::{Mode, Scratch, eval};
use mcap_core::{BiomeId, BlockId, ChunkColumn, DataPack, Dialect, GenLevel, biome, block};
use serde_json::Value;
use std::cell::RefCell;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

/// Entry points of the noise router.
#[derive(Clone, Copy, Debug)]
pub struct Router {
    pub barrier: NodeId,
    pub floodedness: NodeId,
    pub spread: NodeId,
    pub lava: NodeId,
    pub temperature: NodeId,
    pub vegetation: NodeId,
    pub continents: NodeId,
    pub erosion: NodeId,
    pub depth: NodeId,
    pub ridges: NodeId,
    pub initial_density: NodeId,
    pub final_density: NodeId,
    pub vein_toggle: NodeId,
    pub vein_ridged: NodeId,
    pub vein_gap: NodeId,
}

impl Router {
    fn all(&self) -> Vec<NodeId> {
        vec![
            self.barrier,
            self.floodedness,
            self.spread,
            self.lava,
            self.temperature,
            self.vegetation,
            self.continents,
            self.erosion,
            self.depth,
            self.ridges,
            self.initial_density,
            self.final_density,
            self.vein_toggle,
            self.vein_ridged,
            self.vein_gap,
        ]
    }
}

/// Noise generator settings relevant to generation.
#[derive(Clone, Debug)]
pub struct Settings {
    pub min_y: i32,
    pub height: i32,
    pub cell_width: i32,
    pub cell_height: i32,
    pub sea_level: i32,
    pub default_block: BlockId,
    pub default_fluid: BlockId,
    pub aquifers: bool,
    pub ore_veins: bool,
    pub legacy_random: bool,
    /// Global fluid picker lava level (vanilla -54; Tectonic: height-limit min_y + 10).
    pub lava_level: i32,
}

pub enum BiomeSource {
    MultiNoise(RTree),
    TheEnd { end: BiomeId, highlands: BiomeId, midlands: BiomeId, islands: BiomeId, barrens: BiomeId },
    Fixed(BiomeId),
}

pub struct Generator {
    pub id: u64,
    pub info: GenInfo,
    pub seed: i64,
    pub g: Graph,
    pub r: Router,
    pub s: Settings,
    pub biomes: BiomeSource,
    /// `RandomState.random` (positional).
    pub random: AnyPositional,
    pub aquifer_random: AnyPositional,
    pub ore_random: AnyPositional,
    pub surface: Option<surface::SurfaceSystem>,
    pub blocks: chunk::Blocks,
    /// Dimension type build range (chunk columns cover this).
    pub dim_min_y: i32,
    pub dim_height: i32,
    /// Interpolator slots needed at block level (final density, ore veins, barrier).
    pub block_interps: Vec<u32>,
    /// All flat caches are y-independent: chunk-mode preliminary surface levels at quart-aligned
    /// columns then equal global evaluation and may be cached across chunks.
    pub prelim_global: bool,
}

static NEXT_ID: AtomicU64 = AtomicU64::new(1);

thread_local! {
    static SCRATCH: RefCell<Vec<(u64, Box<Scratch>)>> = const { RefCell::new(Vec::new()) };
}

pub(crate) fn block_state(v: &Value) -> BlockId {
    let name = v.get("Name").and_then(Value::as_str).unwrap_or("minecraft:air");
    match v.get("Properties").and_then(Value::as_object) {
        Some(p) if !p.is_empty() => {
            let props: Vec<(&str, &str)> = p.iter().map(|(k, v)| (k.as_str(), v.as_str().unwrap_or(""))).collect();
            block::id(&block::state_string(name, &props))
        }
        _ => block::id(name),
    }
}

fn full_id(s: &str) -> String {
    if s.contains(':') { s.to_string() } else { format!("minecraft:{s}") }
}

/// Resolve the dimension JSON: explicit `dimension/*.json` or the `normal` world preset.
fn dimension_json(pack: &DataPack, dimension: &str) -> Result<Value> {
    let dim = full_id(dimension);
    if let Some(v) = pack.get("dimension", &dim) {
        return Ok(v);
    }
    let preset = pack.get("worldgen/world_preset", "minecraft:normal").context("no world_preset/normal.json and no dimension json")?;
    preset
        .get("dimensions")
        .and_then(|d| d.get(&dim))
        .cloned()
        .with_context(|| format!("dimension {dim} not in world preset"))
}

fn registry_or_inline(pack: &DataPack, registry: &str, v: &Value) -> Result<Value> {
    match v {
        Value::String(s) => pack.get(registry, &full_id(s)).with_context(|| format!("missing {registry} {s}")),
        _ => Ok(v.clone()),
    }
}

pub fn create(pack: Arc<DataPack>, seed: i64, dimension: &str) -> Result<Arc<dyn WorldGenerator>> {
    let dim = dimension_json(&pack, dimension)?;
    let gtype = dim.pointer("/generator/type").and_then(Value::as_str).unwrap_or("");
    if gtype == "minecraft:flat" || gtype == "flat" {
        return Ok(Arc::new(FlatGenerator::new(&pack, &dim)?));
    }
    Ok(Arc::new(Generator::new(&pack, seed, dimension)?))
}

/// FlatLevelSource: a fixed layer stack and a single biome (no features).
pub struct FlatGenerator {
    info: GenInfo,
    biome: BiomeId,
    /// block per y from min_y upward (only the layer stack; above it is air)
    layers: Vec<BlockId>,
}

impl FlatGenerator {
    fn new(pack: &DataPack, dim: &Value) -> Result<FlatGenerator> {
        let dtype = registry_or_inline(pack, "dimension_type", dim.get("type").context("dimension type")?)?;
        let min_y = dtype.get("min_y").and_then(Value::as_i64).unwrap_or(0) as i32;
        let height = dtype.get("height").and_then(Value::as_i64).unwrap_or(256) as i32;
        let st = dim.pointer("/generator/settings").context("flat settings")?;
        let biome = biome::id(st.get("biome").and_then(Value::as_str).unwrap_or("minecraft:plains"));
        let mut layers = Vec::new();
        for l in st.get("layers").and_then(Value::as_array).cloned().unwrap_or_default() {
            let b = l.get("block").and_then(Value::as_str).unwrap_or("minecraft:air");
            let n = l.get("height").and_then(Value::as_i64).unwrap_or(1) as usize;
            let id = block::id(b);
            layers.extend(std::iter::repeat_n(id, n));
        }
        layers.truncate(height.max(0) as usize);
        Ok(FlatGenerator {
            info: GenInfo { min_y, height: height as u32, sea_level: 63, dialect: Dialect::V1_21, biomes: vec![biome] },
            biome,
            layers,
        })
    }
}

impl WorldGenerator for FlatGenerator {
    fn info(&self) -> &GenInfo {
        &self.info
    }
    fn biome_at_quart(&self, _: i32, _: i32, _: i32) -> BiomeId {
        self.biome
    }
    fn biomes_2d(&self, _: i32, _: i32, w: usize, h: usize, _: i32, _: Option<i32>, out: &mut [BiomeId]) {
        out[..w * h].fill(self.biome);
    }
    fn approx_heights(&self, _: i32, _: i32, w: usize, h: usize, _: i32, out: &mut [f32]) {
        let top = self.layers.iter().rposition(|b| !block::is_air(*b)).map(|i| i as i32 + 1).unwrap_or(0);
        out[..w * h].fill((self.info.min_y + top) as f32);
    }
    fn generate_chunk(&self, cx: i32, cz: i32, level: GenLevel) -> ChunkColumn {
        let mut col = ChunkColumn::new(cx, cz, self.info.min_y, self.info.height, level.min(GenLevel::Surface));
        col.biomes.fill(self.biome);
        if level >= GenLevel::Noise {
            for (i, &b) in self.layers.iter().enumerate() {
                if !block::is_air(b) {
                    for z in 0..16 {
                        for x in 0..16 {
                            col.set(x, self.info.min_y + i as i32, z, b);
                        }
                    }
                }
            }
            col.recompute_heightmap();
        }
        col
    }
}

impl Generator {
    pub fn new(pack: &DataPack, seed: i64, dimension: &str) -> Result<Generator> {
        let dim = dimension_json(pack, dimension)?;
        let dtype = registry_or_inline(pack, "dimension_type", dim.get("type").context("dimension type")?)?;
        let mut dim_min_y = dtype.get("min_y").and_then(Value::as_i64).unwrap_or(0) as i32;
        let mut dim_height = dtype.get("height").and_then(Value::as_i64).unwrap_or(256) as i32;
        let mods = mods::Mods::from_pack(pack);
        let type_id = dim.get("type").and_then(Value::as_str).map(full_id);
        let wg = dim.get("generator").context("generator")?;
        let gtype = wg.get("type").and_then(Value::as_str).unwrap_or("");
        if gtype != "minecraft:noise" && gtype != "noise" {
            bail!("unsupported chunk generator type {gtype}");
        }
        let ns = registry_or_inline(pack, "worldgen/noise_settings", wg.get("settings").context("settings")?)?;
        let noise = ns.get("noise").context("noise")?;
        let mut n_min_y = noise.get("min_y").and_then(Value::as_i64).context("min_y")? as i32;
        let mut n_height = noise.get("height").and_then(Value::as_i64).context("height")? as i32;
        let settings_id = wg.get("settings").and_then(Value::as_str).map(full_id);
        // Tectonic set_height_limits worldgen modifier (Lithostitched).
        if let Some(t) = mods.tectonic_enabled() {
            if !t.vanilla_limits() {
                for (_, m) in mods.modifiers(pack, "tectonic:set_height_limits") {
                    let mt = m.get("dimension_type").and_then(Value::as_str).map(full_id);
                    let ms = m.get("noise_settings").and_then(Value::as_str).map(full_id);
                    if mt.is_some() && mt == type_id {
                        dim_min_y = t.min_y;
                        dim_height = t.max_y - t.min_y;
                    }
                    if ms.is_some() && ms == settings_id {
                        n_min_y = t.min_y;
                        n_height = t.max_y - t.min_y;
                    }
                }
            }
        }
        // Tectonic NoiseBasedChunkGeneratorMixin: overworld lava level follows the height limits.
        let lava_level = match (mods.tectonic_enabled(), settings_id.as_deref()) {
            (Some(t), Some(id)) if id.ends_with(":overworld") => t.min_y + 10,
            _ => -54,
        };
        // NoiseSettings.clampToHeightAccessor
        let min_y = n_min_y.max(dim_min_y);
        let height = (n_min_y + n_height).min(dim_min_y + dim_height) - min_y;
        let legacy = ns.get("legacy_random_source").and_then(Value::as_bool).unwrap_or(false);
        let s = Settings {
            min_y,
            height,
            cell_width: noise.get("size_horizontal").and_then(Value::as_i64).unwrap_or(1) as i32 * 4,
            cell_height: noise.get("size_vertical").and_then(Value::as_i64).unwrap_or(2) as i32 * 4,
            sea_level: ns.get("sea_level").and_then(Value::as_i64).unwrap_or(63) as i32,
            default_block: block_state(ns.get("default_block").context("default_block")?),
            default_fluid: block_state(ns.get("default_fluid").context("default_fluid")?),
            aquifers: ns.get("aquifers_enabled").and_then(Value::as_bool).unwrap_or(false),
            ore_veins: ns.get("ore_veins_enabled").and_then(Value::as_bool).unwrap_or(false),
            legacy_random: legacy,
            lava_level,
        };
        let random = if legacy {
            AnyRandom::Legacy(LegacyRandom::new(seed)).fork_positional()
        } else {
            AnyRandom::Xoroshiro(XoroshiroRandom::new(seed)).fork_positional()
        };
        let aquifer_random = random.from_hash_of("minecraft:aquifer").fork_positional();
        let ore_random = random.from_hash_of("minecraft:ore").fork_positional();

        let mut b = Builder::new(pack, seed, legacy, random);
        let router = ns.get("noise_router").context("noise_router")?;
        let mut get = |k: &str| -> Result<NodeId> {
            match router.get(k) {
                Some(v) => b.parse(v).with_context(|| format!("noise_router.{k}")),
                None => Ok(b.constant(0.0)),
            }
        };
        let r = Router {
            barrier: get("barrier")?,
            floodedness: get("fluid_level_floodedness")?,
            spread: get("fluid_level_spread")?,
            lava: get("lava")?,
            temperature: get("temperature")?,
            vegetation: get("vegetation")?,
            continents: get("continents")?,
            erosion: get("erosion")?,
            depth: get("depth")?,
            ridges: get("ridges")?,
            initial_density: get("initial_density_without_jaggedness")?,
            final_density: get("final_density")?,
            vein_toggle: get("vein_toggle")?,
            vein_ridged: get("vein_ridged")?,
            vein_gap: get("vein_gap")?,
        };
        let surface = match ns.get("surface_rule") {
            Some(rule) => Some(surface::SurfaceSystem::new(pack, &mut b, rule, &s, seed, settings_id.as_deref()).context("surface_rule")?),
            None => None,
        };
        let g = b.finish(&r.all());
        let mut roots = vec![r.final_density, r.barrier];
        if s.ore_veins {
            roots.extend([r.vein_toggle, r.vein_ridged, r.vein_gap]);
        }
        let block_interps = block_level_interpolators(&g, &roots);
        let prelim_global = g.flat_nodes.iter().all(|&n| g.nodes[n as usize].yindep);

        let bs = wg.get("biome_source").context("biome_source")?;
        let biomes = Self::biome_source(pack, bs)?;
        let mut all: Vec<BiomeId> = match &biomes {
            BiomeSource::MultiNoise(t) => t.values.clone(),
            BiomeSource::TheEnd { end, highlands, midlands, islands, barrens } => vec![*end, *highlands, *midlands, *islands, *barrens],
            BiomeSource::Fixed(b) => vec![*b],
        };
        all.sort();
        all.dedup();
        let blocks = chunk::Blocks::new(&s);
        Ok(Generator {
            id: NEXT_ID.fetch_add(1, Ordering::Relaxed),
            info: GenInfo { min_y: dim_min_y, height: dim_height as u32, sea_level: s.sea_level, dialect: Dialect::V1_21, biomes: all },
            seed,
            g,
            r,
            s,
            biomes,
            random,
            aquifer_random,
            ore_random,
            surface,
            blocks,
            dim_min_y,
            dim_height,
            block_interps,
            prelim_global,
        })
    }

    fn biome_source(pack: &DataPack, bs: &Value) -> Result<BiomeSource> {
        let ty = bs.get("type").and_then(Value::as_str).unwrap_or("");
        let ty = ty.strip_prefix("minecraft:").unwrap_or(ty);
        match ty {
            "multi_noise" => {
                let entries: Vec<(climate::ParamPoint, BiomeId)> = if let Some(list) = bs.get("biomes").and_then(Value::as_array) {
                    let mut v = Vec::new();
                    for e in list {
                        let b = e.get("biome").and_then(Value::as_str).context("biome")?;
                        let p = e.get("parameters").context("parameters")?;
                        v.push((parse_param_point(p)?, biome::id(b)));
                    }
                    v
                } else {
                    let preset_ref = bs.get("preset").context("multi_noise without biomes/preset")?;
                    let preset = match preset_ref {
                        Value::String(s) => match pack.get("worldgen/multi_noise_biome_source_parameter_list", &full_id(s)) {
                            Some(v) => v.get("preset").and_then(Value::as_str).map(str::to_string).unwrap_or_else(|| full_id(s)),
                            None => full_id(s),
                        },
                        Value::Object(o) => o.get("preset").and_then(Value::as_str).map(full_id).context("preset")?,
                        _ => bail!("bad preset"),
                    };
                    let raw = match preset.as_str() {
                        "minecraft:overworld" => {
                            let has = |b: &str| pack.get("worldgen/biome", b).is_some();
                            let mut l = overworld_biomes::overworld(overworld_biomes::Features {
                                cherry_grove: has("minecraft:cherry_grove"),
                                // Vanilla only places pale gardens from 1.21.4 (a pale_garden biome
                                // file alone may come from a backport mod).
                                pale_garden: version_at_least(pack, (1, 21, 4)) && has("minecraft:pale_garden"),
                            });
                            if let Some(vb) = mods::Mods::from_pack(pack).vanillabackport {
                                l.extend(overworld_biomes::vanillabackport(vb.pale_garden, vb.sulfur_caves, vb.dappled_forest));
                            }
                            l
                        }
                        "minecraft:nether" => overworld_biomes::nether(),
                        o => bail!("unknown multi-noise preset {o}"),
                    };
                    raw.into_iter().map(|(p, b)| (p, biome::id(b))).collect()
                };
                Ok(BiomeSource::MultiNoise(RTree::new(entries)))
            }
            "the_end" => Ok(BiomeSource::TheEnd {
                end: biome::id("minecraft:the_end"),
                highlands: biome::id("minecraft:end_highlands"),
                midlands: biome::id("minecraft:end_midlands"),
                islands: biome::id("minecraft:small_end_islands"),
                barrens: biome::id("minecraft:end_barrens"),
            }),
            "fixed" => {
                let b = bs.get("biome").and_then(Value::as_str).context("biome")?;
                Ok(BiomeSource::Fixed(biome::id(b)))
            }
            o => bail!("unsupported biome source {o}"),
        }
    }

    /// Run `f` with this thread's scratch for this generator.
    pub fn with_scratch<R>(&self, f: impl FnOnce(&mut Scratch) -> R) -> R {
        let taken = SCRATCH.with(|c| {
            let mut v = c.borrow_mut();
            v.iter().position(|(id, _)| *id == self.id).map(|i| v.swap_remove(i).1)
        });
        let mut s = taken.unwrap_or_else(|| Box::new(Scratch::new(&self.g)));
        let r = f(&mut s);
        SCRATCH.with(|c| {
            let mut v = c.borrow_mut();
            if v.len() > 4 {
                v.remove(0);
            }
            v.push((self.id, s));
        });
        r
    }

    /// `Climate.Sampler.sample` in global (RandomState) mode.
    #[inline]
    pub fn climate(&self, qx: i32, qy: i32, qz: i32, s: &mut Scratch) -> [i64; 6] {
        s.mode = Mode::Global;
        s.begin_point();
        let (x, y, z) = (qx << 2, qy << 2, qz << 2);
        let g = &self.g;
        let r = &self.r;
        [
            climate::quantize(eval(g, r.temperature, x, y, z, s) as f32),
            climate::quantize(eval(g, r.vegetation, x, y, z, s) as f32),
            climate::quantize(eval(g, r.continents, x, y, z, s) as f32),
            climate::quantize(eval(g, r.erosion, x, y, z, s) as f32),
            climate::quantize(eval(g, r.depth, x, y, z, s) as f32),
            climate::quantize(eval(g, r.ridges, x, y, z, s) as f32),
        ]
    }

    /// Noise biome with an optional warm-start leaf (returned for chaining).
    pub fn noise_biome(&self, qx: i32, qy: i32, qz: i32, s: &mut Scratch, last: &mut Option<usize>) -> BiomeId {
        match &self.biomes {
            BiomeSource::MultiNoise(t) => {
                let c = self.climate(qx, qy, qz, s);
                let (b, leaf) = t.search(c, *last);
                *last = Some(leaf);
                b
            }
            BiomeSource::Fixed(b) => *b,
            BiomeSource::TheEnd { end, highlands, midlands, islands, barrens } => {
                // TheEndBiomeSource.getNoiseBiome
                let bx = qx << 2;
                let bz = qz << 2;
                let cx = bx >> 4;
                let cz = bz >> 4;
                if (cx as i64) * (cx as i64) + (cz as i64) * (cz as i64) <= 4096 {
                    return *end;
                }
                let x = ((bx >> 4) * 2 + 1) * 8;
                let z = ((bz >> 4) * 2 + 1) * 8;
                s.mode = Mode::Global;
                s.begin_point();
                let e = eval(&self.g, self.r.erosion, x, qy << 2, z, s);
                if e > 0.25 {
                    *highlands
                } else if e >= -0.0625 {
                    *midlands
                } else if e < -0.21875 {
                    *islands
                } else {
                    *barrens
                }
            }
        }
    }

    /// The biome vanilla stores in the chunk palette at a quart (y clamped to the chunk range).
    ///
    /// Vanilla fills chunk biomes with a warm-started RTree search chain, which only matters
    /// when several biomes are at exactly the same distance; in that (rare) case the owning
    /// chunk's chain is replayed.
    pub fn stored_biome(&self, qx: i32, qy: i32, qz: i32, s: &mut Scratch) -> BiomeId {
        self.stored_biome_hint(qx, qy, qz, s, &mut None)
    }

    /// [Self::stored_biome] with a search hint (any previous leaf; it only speeds up the search,
    /// since ties are detected and resolved independently of it).
    pub fn stored_biome_hint(&self, qx: i32, qy: i32, qz: i32, s: &mut Scratch, hint: &mut Option<usize>) -> BiomeId {
        let qmin = self.dim_min_y >> 2;
        let qmax = qmin + (self.dim_height >> 2) - 1;
        let qy = qy.clamp(qmin, qmax);
        match &self.biomes {
            BiomeSource::MultiNoise(t) => {
                let c = self.climate(qx, qy, qz, s);
                let (b, leaf) = t.search(c, *hint);
                *hint = Some(leaf);
                if !t.has_tie(c, leaf) {
                    return b;
                }
                self.replay_chain(t, qx, qy, qz, s)
            }
            _ => self.noise_biome(qx, qy, qz, s, &mut None),
        }
    }

    /// Resolve a tie like vanilla's chunk biome fill: the search is warm-started with the
    /// previous quart of the chunk's fill order (sections bottom-up, then x, y, z). Walk back to
    /// the nearest quart whose minimal leaf is unique (its result is independent of history),
    /// then replay forward.
    fn replay_chain(&self, t: &RTree, qx: i32, qy: i32, qz: i32, s: &mut Scratch) -> BiomeId {
        let qmin = self.dim_min_y >> 2;
        let (cqx, cqz) = (qx & !3, qz & !3);
        // index in fill order
        let rel = qy - qmin;
        let k = (rel >> 2) * 64 + (qx & 3) * 16 + (rel & 3) * 4 + (qz & 3);
        let pos = |i: i32| -> (i32, i32, i32) {
            let sec = i / 64;
            let r = i % 64;
            (cqx + r / 16, qmin + sec * 4 + (r / 4) % 4, cqz + r % 4)
        };
        let mut j = k - 1;
        let mut last: Option<usize> = None;
        while j >= 0 {
            let (x, y, z) = pos(j);
            let c = self.climate(x, y, z, s);
            let (_, leaf) = t.search(c, None);
            if !t.has_any_tie(c, leaf) {
                last = Some(leaf);
                break;
            }
            j -= 1;
        }
        let mut b = BiomeId::default();
        for i in (j + 1).max(0)..=k {
            let (x, y, z) = pos(i);
            let c = self.climate(x, y, z, s);
            let (bb, leaf) = t.search(c, last);
            last = Some(leaf);
            b = bb;
        }
        b
    }

    /// `NoiseChunk.computePreliminarySurfaceLevel` in global mode (exact for vanilla data).
    pub fn preliminary_surface(&self, x: i32, z: i32, s: &mut Scratch) -> i32 {
        let x = (x >> 2) << 2;
        let z = (z >> 2) << 2;
        s.begin_column();
        let out = self.preliminary_surface_in_column(x, z, s);
        s.end_column();
        out
    }

    /// Like [Self::preliminary_surface] but within a column the caller opened.
    pub fn preliminary_surface_in_column(&self, x: i32, z: i32, s: &mut Scratch) -> i32 {
        let x = (x >> 2) << 2;
        let z = (z >> 2) << 2;
        s.mode = Mode::Global;
        let mut y = self.s.min_y + self.s.height;
        while y >= self.s.min_y {
            s.begin_point();
            if eval(&self.g, self.r.initial_density, x, y, z, s) > 0.390625 {
                return y;
            }
            y -= self.s.cell_height;
        }
        i32::MAX
    }
}

fn parse_param(v: &Value) -> Result<climate::Param> {
    match v {
        Value::Number(n) => Ok(climate::Param::point(n.as_f64().context("num")? as f32)),
        Value::Array(a) if a.len() == 2 => {
            let lo = a[0].as_f64().context("min")? as f32;
            let hi = a[1].as_f64().context("max")? as f32;
            if lo > hi {
                bail!("min > max");
            }
            Ok(climate::Param { min: climate::quantize(lo), max: climate::quantize(hi) })
        }
        Value::Object(o) => {
            let lo = o.get("min").and_then(Value::as_f64).context("min")? as f32;
            let hi = o.get("max").and_then(Value::as_f64).context("max")? as f32;
            Ok(climate::Param { min: climate::quantize(lo), max: climate::quantize(hi) })
        }
        _ => bail!("bad climate parameter {v}"),
    }
}

fn parse_param_point(v: &Value) -> Result<climate::ParamPoint> {
    let g = |k: &str| -> Result<climate::Param> { parse_param(v.get(k).with_context(|| format!("parameter {k}"))?) };
    Ok(climate::ParamPoint {
        p: [g("temperature")?, g("humidity")?, g("continentalness")?, g("erosion")?, g("depth")?, g("weirdness")?],
        offset: climate::quantize(v.get("offset").and_then(Value::as_f64).unwrap_or(0.0) as f32),
    })
}

impl WorldGenerator for Generator {
    fn info(&self) -> &GenInfo {
        &self.info
    }

    fn biome_at_quart(&self, qx: i32, qy: i32, qz: i32) -> BiomeId {
        self.with_scratch(|s| {
            let qmin = self.dim_min_y >> 2;
            if qy >= qmin && qy < qmin + (self.dim_height >> 2) {
                self.stored_biome(qx, qy, qz, s)
            } else {
                self.noise_biome(qx, qy, qz, s, &mut None)
            }
        })
    }

    fn biomes_2d(&self, qx0: i32, qz0: i32, w: usize, h: usize, step: i32, qy: Option<i32>, out: &mut [BiomeId]) {
        self.with_scratch(|s| {
            let mut hint = None;
            for j in 0..h {
                for i in 0..w {
                    let qx = qx0 + i as i32 * step;
                    let qz = qz0 + j as i32 * step;
                    let y = match qy {
                        Some(y) => y,
                        None => {
                            s.begin_column();
                            let ps = self.preliminary_surface_in_column(qx << 2, qz << 2, s);
                            let top = if ps == i32::MAX { self.s.sea_level } else { ps.max(self.s.sea_level) };
                            top >> 2
                        }
                    };
                    out[j * w + i] = self.stored_biome_hint(qx, y, qz, s, &mut hint);
                    s.end_column();
                }
            }
        })
    }

    fn approx_heights(&self, x0: i32, z0: i32, w: usize, h: usize, step: i32, out: &mut [f32]) {
        self.with_scratch(|s| {
            for j in 0..h {
                for i in 0..w {
                    let x = x0 + i as i32 * step;
                    let z = z0 + j as i32 * step;
                    // Unclamped: callers (maps) need the sea floor to draw water depth.
                    out[j * w + i] = self.approx_terrain_height(x, z, s);
                }
            }
        })
    }

    fn generate_chunk(&self, cx: i32, cz: i32, level: GenLevel) -> ChunkColumn {
        self.with_scratch(|s| chunk::generate(self, cx, cz, level, s))
    }

    fn chunk_heights(&self, cx: i32, cz: i32) -> [i16; 256] {
        self.with_scratch(|s| chunk::heights(self, cx, cz, s))
    }
}

impl Generator {
    /// Approximate terrain height: zero crossing of `initial_density_without_jaggedness`
    /// (threshold 0.390625 as in `preliminarySurfaceLevel`), linearly interpolated between
    /// cell-height samples; never below sea level.
    pub fn approx_height(&self, x: i32, z: i32, s: &mut Scratch) -> f32 {
        self.approx_terrain_height(x, z, s).max(self.s.sea_level as f32)
    }

    /// Like [`Self::approx_height`] but without the sea-level clamp (ocean floor stays visible).
    pub fn approx_terrain_height(&self, x: i32, z: i32, s: &mut Scratch) -> f32 {
        let thr = 0.390625;
        s.mode = Mode::Global;
        s.begin_column();
        let step = self.s.cell_height;
        let mut y = self.s.min_y + self.s.height;
        let mut prev_v = f64::NAN;
        let mut out = self.s.min_y as f32;
        while y >= self.s.min_y {
            s.begin_point();
            let v = eval(&self.g, self.r.initial_density, x, y, z, s);
            if v > thr {
                out = if prev_v.is_nan() {
                    y as f32
                } else {
                    let t = (thr - v) / (prev_v - v);
                    (y as f64 + t * step as f64) as f32
                };
                break;
            }
            prev_v = v;
            y -= step;
        }
        s.end_column();
        out
    }
}

/// Interpolated markers reachable from `roots` without passing through another interpolator.
fn block_level_interpolators(g: &Graph, roots: &[NodeId]) -> Vec<u32> {
    let mut seen = vec![false; g.nodes.len()];
    let mut out = Vec::new();
    let mut stack: Vec<NodeId> = roots.to_vec();
    while let Some(n) = stack.pop() {
        if std::mem::replace(&mut seen[n as usize], true) {
            continue;
        }
        if let density::Op::Marker(density::MarkerKind::Interpolated, _) = g.nodes[n as usize].op {
            out.push(g.nodes[n as usize].slot);
            continue;
        }
        stack.extend(density::children(g, n));
    }
    out.sort();
    out
}
/// Game version of the pack is at least `v` (unknown versions count as 1.21.1).
fn version_at_least(pack: &DataPack, v: (u32, u32, u32)) -> bool {
    let id = pack.version().map(|v| v.id.clone()).unwrap_or_else(|| "1.21.1".into());
    let mut it = id.split(|c: char| !c.is_ascii_digit()).filter(|s| !s.is_empty()).map(|s| s.parse::<u32>().unwrap_or(0));
    let got = (it.next().unwrap_or(0), it.next().unwrap_or(0), it.next().unwrap_or(0));
    got >= v
}