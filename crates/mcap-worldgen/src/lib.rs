//! Native, bit-exact re-implementation of Minecraft Java Edition world generation.
//!
//! Data-driven: all worldgen JSON (noise settings, density functions, noises, biome
//! parameter lists, surface rules) is read from a [`DataPack`] built from the game jar plus
//! mod jars / datapacks, so datapack-based terrain mods work automatically.
//!
//! Two code paths ("dialects") exist because Mojang changed the math in 26.x:
//! * [`v1_21`] — 1.19.3 .. 1.21.x (double-precision noise). **Primary target.**
//! * [`v26`]   — 26.x (float noise, new density-function ops, material rule registries).

pub mod rng;
pub mod v1_21;
pub mod v26;

use anyhow::Result;
use mcap_core::{BiomeId, ChunkColumn, DataPack, Dialect, GenLevel};
use std::sync::Arc;

/// Static facts about a dimension's generator.
#[derive(Clone, Debug)]
pub struct GenInfo {
    pub min_y: i32,
    pub height: u32,
    pub sea_level: i32,
    pub dialect: Dialect,
    /// Every biome this generator can produce (for legends / colour tables).
    pub biomes: Vec<BiomeId>,
}

/// One dimension of one world (seed), ready to generate. Must be cheap to call from many
/// threads at once: all methods take `&self` and implementations keep per-call scratch
/// state local (thread-locals or stack), never behind a global lock.
pub trait WorldGenerator: Send + Sync {
    fn info(&self) -> &GenInfo;

    /// Noise biome at quart coordinates (block >> 2), exactly as `BiomeSource.getNoiseBiome`
    /// with the generator's climate sampler. This is what is stored in chunk biome palettes.
    fn biome_at_quart(&self, qx: i32, qy: i32, qz: i32) -> BiomeId;

    /// Fill `out` (row-major, `w * h`) with biomes on a 2D grid of quart coords
    /// `qx = qx0 + i * step`, `qz = qz0 + j * step`.
    /// `qy = Some(y)` samples at that quart y; `None` samples at the approximate terrain
    /// surface (quart y derived from the preliminary surface level), which is what a map shows.
    fn biomes_2d(&self, qx0: i32, qz0: i32, w: usize, h: usize, step: i32, qy: Option<i32>, out: &mut [BiomeId]);

    /// Fast approximate terrain surface height (block y, fractional ok) for shading the 2D map,
    /// on the block grid `x = x0 + i * step`, `z = z0 + j * step`. Should be ~10x cheaper than
    /// exact generation (e.g. from `preliminary_surface_level`/`initial_density_without_jaggedness`).
    fn approx_heights(&self, x0: i32, z0: i32, w: usize, h: usize, step: i32, out: &mut [f32]);

    /// Generate a chunk natively. `level` may be `Noise` or `Surface` (`Biomes` gives an
    /// empty column with biomes filled). Biomes are always filled.
    /// Output must match the vanilla proto-chunk at that status block-for-block.
    fn generate_chunk(&self, cx: i32, cz: i32, level: GenLevel) -> ChunkColumn;

    /// Exact surface heights (`WORLD_SURFACE_WG` semantics: top non-air block + 1, fluids count)
    /// for one chunk without materialising blocks where possible. Default: generate the chunk.
    fn chunk_heights(&self, cx: i32, cz: i32) -> [i16; 256] {
        self.generate_chunk(cx, cz, GenLevel::Noise).heightmap
    }
}

/// Build a generator for `dimension` (e.g. "minecraft:overworld") from a datapack view.
pub fn create_generator(pack: Arc<DataPack>, seed: i64, dimension: &str) -> Result<Arc<dyn WorldGenerator>> {
    match pack.dialect() {
        Dialect::V1_21 => v1_21::create(pack, seed, dimension),
        Dialect::V26 => v26::create(pack, seed, dimension),
    }
}
