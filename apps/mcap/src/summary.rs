//! Compact per-column summaries of generated chunks for the 2D map (~2 KB per chunk).

use mcap_core::{BiomeId, BlockId, ChunkColumn, GenLevel, block};
use mcap_worldgen::WorldGenerator;
use parking_lot::RwLock;
use std::collections::HashMap;
use std::sync::Arc;

#[derive(Copy, Clone, Default)]
pub struct ColumnSummary {
    /// y of the top non-fluid block + 1.
    pub ground: i16,
    /// y of the water surface + 1 (== ground when dry).
    pub water: i16,
    pub biome: BiomeId,
    pub top: BlockId,
    /// Top non-water block colour (biome tinted, sRGB).
    pub color: [u8; 4],
}

pub struct ChunkSummary {
    pub cols: Box<[ColumnSummary; 256]>,
}

impl ChunkSummary {
    #[inline]
    pub fn column(&self, x: usize, z: usize) -> &ColumnSummary {
        &self.cols[z * 16 + x]
    }
}

pub type Colorizer = dyn Fn(BlockId, BiomeId) -> [u8; 4] + Send + Sync;

fn is_waterish(name: &str) -> bool {
    matches!(
        name,
        "minecraft:water" | "minecraft:seagrass" | "minecraft:tall_seagrass" | "minecraft:kelp" | "minecraft:kelp_plant" | "minecraft:bubble_column"
    ) || name.contains("waterlogged=true")
}

fn is_see_through(name: &str) -> bool {
    matches!(name, "minecraft:short_grass" | "minecraft:grass" | "minecraft:tall_grass" | "minecraft:fern" | "minecraft:large_fern" | "minecraft:light" | "minecraft:barrier" | "minecraft:structure_void")
}

/// Summarise a chunk's columns. `scan_from`: for ceiling dimensions (Nether), start below the
/// roof, skip down to the first air and report the floor under it.
pub fn summarize(c: &ChunkColumn, colorize: &Colorizer, scan_from: Option<i32>) -> ChunkSummary {
    let mut cols = Box::new([ColumnSummary::default(); 256]);
    let top_y = c.min_y + c.height as i32 - 1;
    for z in 0..16 {
        for x in 0..16 {
            let mut y = (c.heightmap[z * 16 + x] as i32 - 1).min(top_y);
            if let Some(start) = scan_from {
                y = y.min(start);
                while y > c.min_y && !block::is_air(c.get(x, y, z)) {
                    y -= 1;
                }
            }
            if y < c.min_y {
                cols[z * 16 + x] = ColumnSummary { ground: c.min_y as i16, water: c.min_y as i16, ..Default::default() };
                continue;
            }
            let mut water = i16::MIN;
            let mut b = c.get(x, y, z);
            while y > c.min_y {
                if block::is_air(b) || is_see_through(block::base_name(b)) {
                    y -= 1;
                    b = c.get(x, y, z);
                    continue;
                }
                let full = block::name(b);
                if is_waterish(full) {
                    if water == i16::MIN {
                        water = (y + 1) as i16;
                    }
                    // A waterlogged solid block still counts as ground.
                    if !full.contains("waterlogged=true") {
                        y -= 1;
                        b = c.get(x, y, z);
                        continue;
                    }
                }
                break;
            }
            let ground = (y + 1) as i16;
            let biome = c.biome_at_quart(x >> 2, y >> 2, z >> 2);
            cols[z * 16 + x] = ColumnSummary {
                ground,
                water: if water == i16::MIN { ground } else { water },
                biome,
                top: b,
                color: colorize(b, biome),
            };
        }
    }
    ChunkSummary { cols }
}

/// Sharded summary cache shared by all tile workers.
pub struct SummaryCache {
    shards: Vec<RwLock<HashMap<(i32, i32), Arc<ChunkSummary>>>>,
    cap_per_shard: usize,
    pub colorize: Arc<Colorizer>,
    pub scan_from: Option<i32>,
}

impl SummaryCache {
    pub fn new(capacity: usize, colorize: Arc<Colorizer>, scan_from: Option<i32>) -> Self {
        let n = 64;
        SummaryCache { shards: (0..n).map(|_| RwLock::new(HashMap::new())).collect(), cap_per_shard: capacity / n + 1, colorize, scan_from }
    }

    fn shard(&self, cx: i32, cz: i32) -> &RwLock<HashMap<(i32, i32), Arc<ChunkSummary>>> {
        let h = (cx as u32).wrapping_mul(0x9E37_79B1) ^ (cz as u32).wrapping_mul(0x85EB_CA77);
        &self.shards[(h >> 26) as usize % self.shards.len()]
    }

    pub fn get(&self, cx: i32, cz: i32) -> Option<Arc<ChunkSummary>> {
        self.shard(cx, cz).read().get(&(cx, cz)).cloned()
    }

    pub fn insert(&self, cx: i32, cz: i32, s: Arc<ChunkSummary>) {
        let mut m = self.shard(cx, cz).write();
        if m.len() >= self.cap_per_shard {
            // Cheap eviction: drop an arbitrary half.
            let keys: Vec<_> = m.keys().take(m.len() / 2).copied().collect();
            for k in keys {
                m.remove(&k);
            }
        }
        m.insert((cx, cz), s);
    }

    pub fn get_or_generate(&self, g: &dyn WorldGenerator, cx: i32, cz: i32, level: GenLevel) -> Arc<ChunkSummary> {
        if let Some(s) = self.get(cx, cz) {
            return s;
        }
        let col = g.generate_chunk(cx, cz, level);
        let s = Arc::new(summarize(&col, &*self.colorize, self.scan_from));
        self.insert(cx, cz, s.clone());
        s
    }
}

/// Built-in block colours used until the asset pack (real textures) is loaded.
pub fn builtin_color(b: BlockId, grass: [u8; 3]) -> [u8; 4] {
    let n = block::base_name(b).strip_prefix("minecraft:").unwrap_or("");
    let rgb = |v: u32| [(v >> 16) as u8, (v >> 8) as u8, v as u8, 255];
    match n {
        "grass_block" => [grass[0], grass[1], grass[2], 255],
        "stone" | "andesite" | "cobblestone" => rgb(0x7D7D7D),
        "deepslate" | "cobbled_deepslate" => rgb(0x4D4D52),
        "dirt" | "coarse_dirt" | "rooted_dirt" => rgb(0x866043),
        "podzol" => rgb(0x5A3F1C),
        "mycelium" => rgb(0x6F6366),
        "mud" => rgb(0x3C393C),
        "sand" => rgb(0xDBCFA3),
        "red_sand" => rgb(0xBE6621),
        "sandstone" => rgb(0xD8CB9B),
        "red_sandstone" => rgb(0xB5621F),
        "gravel" => rgb(0x857F7E),
        "clay" => rgb(0xA0A6B3),
        "snow" | "snow_block" | "powder_snow" => rgb(0xF0F4F5),
        "ice" => rgb(0x91B7FD),
        "packed_ice" => rgb(0x8DB4FA),
        "blue_ice" => rgb(0x74A7FD),
        "calcite" => rgb(0xDFE0DC),
        "tuff" => rgb(0x6C6D66),
        "granite" => rgb(0x956756),
        "diorite" => rgb(0xBDBDBD),
        "dripstone_block" => rgb(0x866B5C),
        "moss_block" => rgb(0x596E2D),
        "terracotta" => rgb(0x985E43),
        "white_terracotta" => rgb(0xD1B2A1),
        "orange_terracotta" => rgb(0xA15325),
        "yellow_terracotta" => rgb(0xBA8523),
        "brown_terracotta" => rgb(0x4D3323),
        "red_terracotta" => rgb(0x8F3D2E),
        "light_gray_terracotta" => rgb(0x876A61),
        "lava" => rgb(0xD4570E),
        "water" => rgb(0x3F76E4),
        "bedrock" => rgb(0x555555),
        "obsidian" => rgb(0x14121D),
        "netherrack" => rgb(0x6F3634),
        "end_stone" => rgb(0xDBDE9E),
        _ if n.ends_with("_leaves") => [(grass[0] as u16 * 3 / 4) as u8, (grass[1] as u16 * 3 / 4) as u8, (grass[2] as u16 * 3 / 4) as u8, 255],
        _ if n.ends_with("_log") || n.ends_with("_wood") => rgb(0x6B5433),
        _ if n.contains("ore") => rgb(0x7A7A7A),
        _ => rgb(0x8A8A8A),
    }
}
