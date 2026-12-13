//! v26 dialect: Minecraft 26.3+ world generation (float noise, compiled density samplers
//! with vectorised volume evaluation, `upscale`, material rules, per-block biome zoom).
//!
//! 26.1 / 26.2 still use the 1.21-era pipeline and data format; [`create`] detects that and
//! delegates to [`crate::v1_21`].

mod aquifer;
mod biomes;
mod climate;
mod compile;
mod df;
mod interp26_3;
mod interval;
mod jmath;
mod material;
pub mod noise;
pub mod prof;
mod sampler;
mod terrain;
#[cfg(test)]
mod tests;
mod upscale;
mod volume;

use crate::rng::{AnyPositional, AnyRandom, LegacyRandom, XoroshiroRandom};
use crate::{GenInfo, WorldGenerator};
use anyhow::{anyhow, Result};
use biomes::{ChunkBiomes, ClimateSamplers, Source};
use climate::ParameterList;
use compile::{Compiler, Flavor, NoiseRegistry};
use df::{AnchorCtx, Df, DfP};
use material::{BiomeClimate, MaterialSystem};
use mcap_core::{biome, BiomeId, ChunkColumn, DataPack, Dialect, GenLevel};
use sampler::{Ctx, Sp};
use serde_json::Value;
use std::cell::RefCell;
use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use volume::Vol;

pub use biomes::obfuscate_seed;

struct Ids {
    eroded_badlands: BiomeId,
    frozen_ocean: BiomeId,
    deep_frozen_ocean: BiomeId,
}

/// Approximate-surface helper: the `find_top_surface` parts of the preliminary surface.
struct SurfaceProbe {
    density: Sp,
    upper: Sp,
    lower: i32,
    cell: i32,
}

pub struct Gen26 {
    uid: u64,
    info: GenInfo,
    pub(crate) min_y: i32,
    pub(crate) height: u32,
    /// Terrain volume: noise settings clamped to the level (`clampToHeightAccessor`).
    pub(crate) tmin: i32,
    pub(crate) theight: i32,
    final_density: Sp,
    climate: ClimateSamplers,
    climate_y_dep: [bool; 6],
    aquifer: Option<aquifer::AquiferSamplers>,
    aquifer_random: AnyPositional,
    picker: aquifer::FluidPicker,
    materials: MaterialSystem,
    chunk_surface: Sp,
    source: Source,
    zoom_seed: i64,
    biome_climate: HashMap<BiomeId, BiomeClimate>,
    ore_random: AnyPositional,
    ids: Ids,
    probe: Option<SurfaceProbe>,
    flavor: Flavor,
    default_block: mcap_core::BlockId,
}

static NEXT_UID: AtomicU64 = AtomicU64::new(1);

/// Per-thread scalar scratch for one generator: caching sampler context + R-tree warm start
/// (the game's `RTree.lastResult` is thread-local too).
struct Scratch {
    ctx: Ctx,
    last: Option<climate::Cand>,
}

thread_local! {
    static SCALAR_CTX: RefCell<Vec<(u64, Scratch)>> = const { RefCell::new(Vec::new()) };
}

impl Gen26 {
    /// Run `f` with this thread's caching scalar context for this generator.
    fn with_ctx<R>(&self, f: impl FnOnce(&mut Scratch) -> R) -> R {
        SCALAR_CTX.with(|cell| {
            let mut v = cell.borrow_mut();
            let pos = match v.iter().position(|(u, _)| *u == self.uid) {
                Some(p) => p,
                None => {
                    if v.len() >= 8 {
                        v.remove(0);
                    }
                    v.push((self.uid, Scratch { ctx: Ctx::new(true), last: None }));
                    v.len() - 1
                }
            };
            f(&mut v[pos].1)
        })
    }

    fn noise_biome(&self, s: &mut Scratch, qx: i32, qy: i32, qz: i32) -> BiomeId {
        self.source.at(&self.climate, &mut s.ctx, &mut s.last, qx, qy, qz)
    }

    /// Noise biomes for a chunk + 1-quart margin, then the zoom helper.
    fn chunk_biomes(&self, c: &mut Ctx, cx: i32, cz: i32) -> ChunkBiomes {
        let qmin = self.min_y >> 2;
        let qh = (self.height / 4) as i32;
        let mut grid = Vec::new();
        self.source.chunk_grid(&self.climate, c, cx, cz, qmin, qh, &mut grid);
        ChunkBiomes::new(self.zoom_seed, cx, cz, qmin, qh, &grid, false)
    }

    /// Per-block biomes of a chunk in section order (index `((y - min_y) * 16 + z) * 16 + x`),
    /// exactly as stored in 26.x chunks. Used for verification.
    pub fn block_biomes(&self, cx: i32, cz: i32) -> Vec<BiomeId> {
        let mut c = Ctx::new(true);
        let cb = self.chunk_biomes(&mut c, cx, cz);
        let mut out = Vec::with_capacity(self.height as usize * 256);
        for y in 0..self.height as i32 {
            for z in 0..16 {
                for x in 0..16 {
                    let (bx, by, bz) = ((cx << 4) + x, self.min_y + y, (cz << 4) + z);
                    out.push(if self.flavor.v26_4 { cb.get(bx, by, bz) } else { cb.quart(bx, by, bz) });
                }
            }
        }
        out
    }

    /// Debug: time the scalar climate samplers and the R-tree search separately.
    pub fn bench_biomes(&self, n: i32) -> String {
        let mut c = Ctx::new(true);
        let t0 = std::time::Instant::now();
        let mut targets = Vec::with_capacity(n as usize);
        for i in 0..n {
            targets.push(self.climate.target(&mut c, (i * 7 - 5000) << 2, 64, (i * 3 - 2000) << 2));
        }
        let t1 = t0.elapsed();
        let mut each = [0f64; 6];
        for (k, s) in self.climate.s.iter().enumerate() {
            let mut c = Ctx::new(true);
            let t = std::time::Instant::now();
            let mut acc = 0f32;
            for i in 0..n {
                acc += s.value(&mut c, (i * 7 - 5000) << 2, 64, (i * 3 - 2000) << 2);
            }
            each[k] = t.elapsed().as_secs_f64() * 1e9 / n as f64;
            std::hint::black_box(acc);
        }
        let t2 = std::time::Instant::now();
        let mut acc = 0u32;
        if let Source::MultiNoise(p) = &self.source {
            for t in &targets {
                acc = acc.wrapping_add(p.find(t).0 as u32);
            }
        }
        let t3 = t2.elapsed();
        std::hint::black_box(acc);
        format!(
            "climate {:.0} ns/sample (alone, uncached across fns: t {:.0} v {:.0} c {:.0} e {:.0} d {:.0} w {:.0}), rtree {:.0} ns/search",
            t1.as_secs_f64() * 1e9 / n as f64,
            each[0],
            each[1],
            each[2],
            each[3],
            each[4],
            each[5],
            t3.as_secs_f64() * 1e9 / n as f64
        )
    }

    /// Debug: climate target and the best-ranked parameter entries at a quart position.
    pub fn debug_biome(&self, qx: i32, qy: i32, qz: i32) -> String {
        let mut sc = Scratch { ctx: Ctx::new(false), last: None };
        let t = self.climate.target(&mut sc.ctx, qx << 2, qy << 2, qz << 2);
        let mut s = format!("target {t:?} -> {}\n", biome::name(self.noise_biome(&mut sc, qx, qy, qz)));
        if let Source::MultiNoise(p) = &self.source {
            for (d, b) in p.ranked(&t).iter().take(4) {
                s += &format!("  {d:>12} {}\n", biome::name(*b));
            }
        }
        s
    }

    /// Approximate surface height at a block column (preliminary surface, interpolated).
    fn approx_surface(&self, c: &mut Ctx, x: i32, z: i32) -> f32 {
        match &self.probe {
            Some(p) => {
                let ub = p.upper.value(c, x, 0, z);
                let top = jmath::floor_f32(ub / p.cell as f32) * p.cell;
                if top <= p.lower {
                    return p.lower as f32;
                }
                let mut y = top;
                let mut prev = f32::NAN;
                while y >= p.lower {
                    let d = p.density.value(c, x, y, z);
                    if d > 0.0 {
                        if prev.is_nan() {
                            return y as f32;
                        }
                        // Linear crossing between y (solid) and y + cell (air).
                        let t = d / (d - prev);
                        return y as f32 + t * p.cell as f32;
                    }
                    prev = d;
                    y -= p.cell;
                }
                p.lower as f32
            }
            None => {
                // No preliminary surface (nether/end): scan the final density top-down in
                // 8-block steps and interpolate the crossing.
                let top = self.tmin + self.theight - 1;
                let mut y = top - (top - self.tmin).rem_euclid(8);
                let mut prev = f32::NAN;
                while y >= self.tmin {
                    let d = self.final_density.value(c, x, y, z);
                    if d > 0.0 {
                        if prev.is_nan() {
                            return y as f32 + 1.0;
                        }
                        return y as f32 + 8.0 * d / (d - prev);
                    }
                    prev = d;
                    y -= 8;
                }
                self.tmin as f32
            }
        }
    }
}

impl WorldGenerator for Gen26 {
    fn info(&self) -> &GenInfo {
        &self.info
    }

    fn biome_at_quart(&self, qx: i32, qy: i32, qz: i32) -> BiomeId {
        self.with_ctx(|s| self.noise_biome(s, qx, qy, qz))
    }

    fn biomes_2d(&self, qx0: i32, qz0: i32, w: usize, h: usize, step: i32, qy: Option<i32>, out: &mut [BiomeId]) {
        if w == 0 || h == 0 {
            return;
        }
        self.with_ctx(|sc| match qy {
            Some(y) => {
                let mut grid = Vec::new();
                if step == 1 {
                    self.source.grid(&self.climate, &mut sc.ctx, qx0, y, qz0, w as i32, 1, h as i32, &mut grid);
                    let v = Vol::unit(w as i32, 1, h as i32, 0, 0, 0);
                    for j in 0..h {
                        for i in 0..w {
                            out[j * w + i] = grid[v.idx(i as i32, 0, j as i32)];
                        }
                    }
                } else {
                    for j in 0..h {
                        for i in 0..w {
                            out[j * w + i] = self.noise_biome(sc, qx0 + i as i32 * step, y, qz0 + j as i32 * step);
                        }
                    }
                }
            }
            None => {
                let qmin = self.min_y >> 2;
                let qmax = qmin + (self.height / 4) as i32 - 1;
                for j in 0..h {
                    for i in 0..w {
                        let qx = qx0 + i as i32 * step;
                        let qz = qz0 + j as i32 * step;
                        // Biomes independent of y (nether, end): no need to find the surface.
                        let qy = if self.climate_y_dep.iter().any(|d| *d) {
                            let s = self.approx_surface(&mut sc.ctx, qx << 2, qz << 2);
                            (jmath::floor_f32(s) >> 2).clamp(qmin, qmax)
                        } else {
                            qmin
                        };
                        out[j * w + i] = self.noise_biome(sc, qx, qy, qz);
                    }
                }
            }
        });
    }

    fn approx_heights(&self, x0: i32, z0: i32, w: usize, h: usize, step: i32, out: &mut [f32]) {
        self.with_ctx(|sc| {
            for j in 0..h {
                for i in 0..w {
                    out[j * w + i] = self.approx_surface(&mut sc.ctx, x0 + i as i32 * step, z0 + j as i32 * step);
                }
            }
        });
    }

    fn generate_chunk(&self, cx: i32, cz: i32, level: GenLevel) -> ChunkColumn {
        self.generate(cx, cz, level, false)
    }

    /// Exact WORLD_SURFACE heights: material rules never turn air/fluid into anything, so
    /// only the noise stage and the surface extensions (badlands pillars, icebergs) matter.
    fn chunk_heights(&self, cx: i32, cz: i32) -> [i16; 256] {
        self.generate(cx, cz, GenLevel::Surface, true).heightmap
    }
}

impl Gen26 {
    fn generate(&self, cx: i32, cz: i32, level: GenLevel, heights_only: bool) -> ChunkColumn {
        let mut col = ChunkColumn::new(cx, cz, self.min_y, self.height, level.min(GenLevel::Surface));
        let mut c = Ctx::new(true);
        let mut tm = prof::start();
        let cb = {
            let mut bc = Ctx::new(true);
            self.chunk_biomes(&mut bc, cx, cz)
        };
        col.biomes.copy_from_slice(&cb.own);
        tm.lap(0);
        if level >= GenLevel::Noise {
            if self.flavor.v26_4 {
                self.build_terrain(&mut c, &mut col, &cb, level, heights_only);
            } else {
                self.build_terrain_263(&mut c, &mut col, &cb, level, heights_only);
            }
        }
        for s in &mut col.sections {
            s.compact();
        }
        col.recompute_heightmap();
        col
    }
}

// ---------------------------------------------------------------------------------------
// Construction

fn json_dim<'a>(pack: &'a DataPack, dimension: &str) -> Option<Value> {
    if let Some(v) = pack.get("dimension", dimension) {
        return Some(v);
    }
    let preset = pack.get("worldgen/world_preset", "minecraft:normal")?;
    preset.get("dimensions")?.get(dimension).cloned()
}

fn resolve<'a>(pack: &DataPack, registry: &str, v: &'a Value) -> Option<Value> {
    match v {
        Value::String(s) => pack.get(registry, s),
        other => Some(other.clone()),
    }
}

fn detect_flavor(pack: &DataPack) -> Flavor {
    if let Some(v) = pack.version() {
        let mut it = v.id.split(['.', '-', ' ']);
        let major = it.next().and_then(|s| s.parse::<u32>().ok()).unwrap_or(0);
        let minor = it.next().and_then(|s| s.parse::<u32>().ok()).unwrap_or(0);
        if major == 26 && minor <= 3 {
            return Flavor { v26_4: false };
        }
        if major >= 26 {
            return Flavor { v26_4: true };
        }
    }
    // Unknown version: 26.3 used `interpolated`, 26.4 `upscale`.
    let fd = pack.raw("data/minecraft/worldgen/density_function/overworld/final_density.json");
    let s = fd.map(String::from_utf8_lossy).unwrap_or_default();
    Flavor { v26_4: !s.contains("minecraft:interpolated") }
}

/// Is this a 26.3+ style data pack (material rules, new noise format)?
pub fn is_new_format(pack: &DataPack) -> bool {
    !pack.list("worldgen/material_rule").is_empty()
}

pub fn create(pack: Arc<DataPack>, seed: i64, dimension: &str) -> Result<Arc<dyn WorldGenerator>> {
    if !is_new_format(&pack) {
        // 26.1 / 26.2: the 1.21-era pipeline and data format.
        return crate::v1_21::create(pack, seed, dimension);
    }
    Ok(Arc::new(Gen26::new(pack, seed, dimension)?))
}

impl Gen26 {
    pub fn new(pack: Arc<DataPack>, seed: i64, dimension: &str) -> Result<Gen26> {
        let flavor = detect_flavor(&pack);
        let dim = json_dim(&pack, dimension).ok_or_else(|| anyhow!("unknown dimension {dimension}"))?;
        let generator = dim.get("generator").ok_or_else(|| anyhow!("dimension without generator"))?;
        let gtype = generator.get("type").and_then(Value::as_str).unwrap_or("");
        if gtype != "minecraft:noise" && gtype != "noise" {
            return Err(anyhow!("unsupported chunk generator type '{gtype}'"));
        }
        let settings = resolve(&pack, "worldgen/noise_settings", generator.get("settings").unwrap_or(&Value::Null))
            .ok_or_else(|| anyhow!("missing noise settings"))?;
        let dim_type = dim.get("type").and_then(|t| resolve(&pack, "dimension_type", t));

        let noise = settings.get("noise").cloned().unwrap_or(Value::Null);
        let noise_min_y = noise.get("min_y").and_then(Value::as_i64).unwrap_or(-64) as i32;
        let noise_height = noise.get("height").and_then(Value::as_i64).unwrap_or(384) as i32;
        let (lvl_min, lvl_h) = match &dim_type {
            Some(t) => (
                t.get("min_y").and_then(Value::as_i64).unwrap_or(noise_min_y as i64) as i32,
                t.get("height").and_then(Value::as_i64).unwrap_or(noise_height as i64) as i32,
            ),
            None => (noise_min_y, noise_height),
        };
        let sea_level = settings.get("sea_level").and_then(Value::as_i64).unwrap_or(63) as i32;
        let legacy = settings.get("legacy_random_source").and_then(Value::as_bool).unwrap_or(false);
        // VerticalAnchor.Context.from(generator, level)
        let anchors = AnchorCtx { min_y: lvl_min.max(noise_min_y), height: lvl_h.min(noise_height), sea_level };

        let random: AnyPositional = if legacy {
            AnyRandom::Legacy(LegacyRandom::new(seed)).fork_positional()
        } else {
            AnyRandom::Xoroshiro(XoroshiroRandom::new(seed)).fork_positional()
        };
        let noises = Arc::new(NoiseRegistry::new(pack.clone(), seed, random));
        let mut comp = Compiler::new(pack.clone(), flavor, noises.clone(), random, legacy, seed, anchors);

        let router = settings.get("noise_router").cloned().unwrap_or(Value::Null);
        let rf = |k: &str| -> DfP { router.get(k).and_then(|v| df::parse(v).ok()).unwrap_or_else(|| df::konst(0.0)) };
        let f_temp = rf("temperature");
        let f_veg = rf("vegetation");
        let f_cont = rf("continents");
        let f_ero = rf("erosion");
        let f_depth = rf("depth");
        let f_ridge = rf("ridges");
        let f_csl = rf("chunk_surface_level");
        let f_final = rf("final_density");

        // Same compile order as the game's first uses (cache ids only).
        let climate_dfs = [&f_temp, &f_veg, &f_cont, &f_ero, &f_depth, &f_ridge];
        let mut climate_y_dep = [false; 6];
        for (i, f) in climate_dfs.iter().enumerate() {
            climate_y_dep[i] = f.domain_axes(&comp) & df::AX_Y != 0;
        }
        let aquifer = match settings.get("aquifers") {
            Some(a) if a.is_object() => {
                let g = |k: &str| a.get(k).and_then(|v| df::parse(v).ok()).unwrap_or_else(|| df::konst(0.0));
                let (b, fl, sp, la, ex, sl) =
                    (g("barrier"), g("fluid_level_floodedness"), g("fluid_level_spread"), g("lava"), g("exclusion"), g("surface_level"));
                Some(aquifer::AquiferSamplers {
                    barrier: comp.sampler(&b),
                    floodedness: comp.sampler(&fl),
                    spread: comp.sampler(&sp),
                    lava: comp.sampler(&la),
                    exclusion: comp.sampler(&ex),
                    surface_level: comp.sampler(&sl),
                })
            }
            _ => None,
        };
        let final_density = comp.sampler(&f_final);
        let climate = ClimateSamplers {
            s: [
                comp.sampler(&f_temp),
                comp.sampler(&f_veg),
                comp.sampler(&f_cont),
                comp.sampler(&f_ero),
                comp.sampler(&f_depth),
                comp.sampler(&f_ridge),
            ],
        };
        let chunk_surface = comp.sampler(&f_csl);

        // Approximate surface: the aquifer's preliminary surface if it is a find_top_surface.
        let probe = {
            let prelim = settings
                .get("aquifers")
                .and_then(|a| a.get("surface_level"))
                .and_then(|v| df::parse(v).ok());
            let mut f = prelim;
            while let Some(Df::Ref(n)) = f.as_deref() {
                f = Some(comp.function(n));
            }
            match f.as_deref() {
                Some(Df::FindTop(d, u, lb, ch)) => {
                    let (d, u, lb, ch) = (d.clone(), u.clone(), *lb, *ch);
                    Some(SurfaceProbe { density: comp.sampler(&d), upper: comp.sampler(&u), lower: lb, cell: ch })
                }
                _ => None,
            }
        };

        let fluid = settings.get("default_fluid").map(material::block_state).unwrap_or(mcap_core::block::WATER);
        let picker = aquifer::FluidPicker { sea_level, default_fluid: fluid };
        let rule_json = settings.get("material_rule").cloned().unwrap_or(Value::Null);
        let materials = MaterialSystem::new(&pack, &mut comp, &rule_json, random, anchors, sea_level);

        let source = make_source(&pack, generator.get("biome_source"), flavor)?;
        let possible = source.possible();
        let mut biome_climate = HashMap::new();
        for b in &possible {
            let name = biome::name(*b);
            if let Some(j) = pack.get("worldgen/biome", name) {
                let t = j.get("temperature").and_then(Value::as_f64).unwrap_or(0.5) as f32;
                let frozen = j.get("temperature_modifier").and_then(Value::as_str).map(|s| s.ends_with("frozen")).unwrap_or(false);
                biome_climate.insert(*b, BiomeClimate { temperature: t, frozen });
            }
        }

        let aquifer_random = random.from_hash_of("minecraft:aquifer").fork_positional();
        let ore_random = random.from_hash_of("minecraft:ore").fork_positional();
        let info = GenInfo { min_y: lvl_min, height: lvl_h as u32, sea_level, dialect: Dialect::V26, biomes: possible };
        Ok(Gen26 {
            uid: NEXT_UID.fetch_add(1, Ordering::Relaxed),
            info,
            min_y: lvl_min,
            height: lvl_h as u32,
            tmin: noise_min_y.max(lvl_min),
            theight: (noise_min_y + noise_height).min(lvl_min + lvl_h) - noise_min_y.max(lvl_min),
            final_density,
            climate,
            climate_y_dep,
            aquifer,
            aquifer_random,
            picker,
            materials,
            chunk_surface,
            source,
            zoom_seed: obfuscate_seed(seed),
            biome_climate,
            ore_random,
            ids: Ids {
                eroded_badlands: biome::id("minecraft:eroded_badlands"),
                frozen_ocean: biome::id("minecraft:frozen_ocean"),
                deep_frozen_ocean: biome::id("minecraft:deep_frozen_ocean"),
            },
            probe,
            flavor,
            default_block: settings.get("default_block").map(material::block_state).unwrap_or(mcap_core::block::STONE),
        })
    }
}

fn make_source(pack: &DataPack, v: Option<&Value>, flavor: Flavor) -> Result<Source> {
    let v = v.ok_or_else(|| anyhow!("missing biome_source"))?;
    let ty = v.get("type").and_then(Value::as_str).unwrap_or("");
    match ty.strip_prefix("minecraft:").unwrap_or(ty) {
        "multi_noise" => {
            if let Some(list) = v.get("biomes").and_then(Value::as_array) {
                return Ok(Source::MultiNoise(ParameterList::parse_explicit(list, flavor.v26_4)));
            }
            let preset = v.get("preset").and_then(Value::as_str).unwrap_or("minecraft:overworld");
            // A preset may be a registry entry pointing at a built-in preset.
            let builtin = match pack.get("worldgen/multi_noise_biome_source_parameter_list", preset) {
                Some(j) => j.get("preset").and_then(Value::as_str).unwrap_or(preset).to_string(),
                None => preset.to_string(),
            };
            match builtin.strip_prefix("minecraft:").unwrap_or(&builtin) {
                "nether" => Ok(Source::MultiNoise(ParameterList::nether(flavor.v26_4))),
                _ => Ok(Source::MultiNoise(ParameterList::overworld(flavor.v26_4))),
            }
        }
        "fixed" => {
            let b = v.get("biome").and_then(Value::as_str).unwrap_or("minecraft:plains");
            Ok(Source::Fixed(biome::id(b)))
        }
        "the_end" => Ok(Source::TheEnd {
            end: biome::id("minecraft:the_end"),
            highlands: biome::id("minecraft:end_highlands"),
            midlands: biome::id("minecraft:end_midlands"),
            islands: biome::id("minecraft:small_end_islands"),
            barrens: biome::id("minecraft:end_barrens"),
        }),
        other => Err(anyhow!("unsupported biome source '{other}'")),
    }
}
