//! TEMPORARY development stand-in used only when the native generator for a version is not
//! available. Produces plausible-looking terrain so the UI/renderer can be exercised.
//! Not Minecraft-accurate; the UI flags it clearly when active.

use mcap_core::{BiomeId, ChunkColumn, Dialect, GenLevel, biome, block};
use mcap_worldgen::{GenInfo, WorldGenerator};

pub struct PreviewGenerator {
    info: GenInfo,
    seed: u64,
    biomes: Vec<BiomeId>,
}

impl PreviewGenerator {
    pub fn new(seed: i64) -> Self {
        let names = [
            "ocean", "deep_ocean", "plains", "forest", "desert", "taiga", "snowy_plains", "jungle", "savanna",
            "badlands", "swamp", "river", "beach", "jagged_peaks", "birch_forest", "dark_forest",
        ];
        let biomes: Vec<BiomeId> = names.iter().map(|n| biome::id(n)).collect();
        PreviewGenerator {
            info: GenInfo { min_y: -64, height: 384, sea_level: 63, dialect: Dialect::V1_21, biomes: biomes.clone() },
            seed: seed as u64,
            biomes,
        }
    }

    fn hash(&self, x: i64, z: i64, salt: u64) -> f64 {
        let mut h = (x as u64).wrapping_mul(0x9E3779B97F4A7C15) ^ (z as u64).wrapping_mul(0xC2B2AE3D27D4EB4F) ^ self.seed.wrapping_add(salt);
        h ^= h >> 31;
        h = h.wrapping_mul(0xBF58476D1CE4E5B9);
        h ^= h >> 29;
        (h >> 11) as f64 / (1u64 << 53) as f64
    }

    fn value(&self, x: f64, z: f64, salt: u64) -> f64 {
        let (x0, z0) = (x.floor(), z.floor());
        let (fx, fz) = (x - x0, z - z0);
        let s = |t: f64| t * t * (3.0 - 2.0 * t);
        let (sx, sz) = (s(fx), s(fz));
        let (xi, zi) = (x0 as i64, z0 as i64);
        let a = self.hash(xi, zi, salt);
        let b = self.hash(xi + 1, zi, salt);
        let c = self.hash(xi, zi + 1, salt);
        let d = self.hash(xi + 1, zi + 1, salt);
        let top = a + (b - a) * sx;
        let bot = c + (d - c) * sx;
        top + (bot - top) * sz
    }

    fn fbm(&self, x: f64, z: f64, scale: f64, oct: u32, salt: u64) -> f64 {
        let mut f = 1.0 / scale;
        let mut amp = 1.0;
        let mut sum = 0.0;
        let mut norm = 0.0;
        for o in 0..oct {
            sum += self.value(x * f, z * f, salt + o as u64 * 7919) * amp;
            norm += amp;
            amp *= 0.5;
            f *= 2.0;
        }
        sum / norm * 2.0 - 1.0
    }

    fn height(&self, x: f64, z: f64) -> f64 {
        let cont = self.fbm(x, z, 2400.0, 5, 1);
        let ridge = 1.0 - self.fbm(x, z, 600.0, 4, 2).abs();
        let base = 63.0 + cont * 70.0;
        base + ridge.powi(3) * 90.0 * (cont + 0.2).max(0.0)
    }

    fn biome_at(&self, x: f64, z: f64) -> BiomeId {
        let h = self.height(x, z);
        let t = self.fbm(x, z, 3000.0, 3, 3);
        let w = self.fbm(x, z, 2000.0, 3, 4);
        let b = &self.biomes;
        if h < 40.0 {
            return b[1];
        }
        if h < 62.0 {
            return b[0];
        }
        if h < 65.0 {
            return b[12];
        }
        if h > 150.0 {
            return b[13];
        }
        match (t, w) {
            (t, _) if t < -0.35 => b[6],
            (t, _) if t < -0.12 => b[5],
            (t, w) if t > 0.35 && w < 0.0 => b[4],
            (t, w) if t > 0.35 && w > 0.3 => b[7],
            (t, _) if t > 0.25 => b[8],
            (_, w) if w > 0.35 => b[15],
            (_, w) if w > 0.1 => b[3],
            (_, w) if w < -0.3 => b[14],
            _ => b[2],
        }
    }
}

impl WorldGenerator for PreviewGenerator {
    fn info(&self) -> &GenInfo {
        &self.info
    }
    fn biome_at_quart(&self, qx: i32, _qy: i32, qz: i32) -> BiomeId {
        self.biome_at(qx as f64 * 4.0, qz as f64 * 4.0)
    }
    fn biomes_2d(&self, qx0: i32, qz0: i32, w: usize, h: usize, step: i32, _qy: Option<i32>, out: &mut [BiomeId]) {
        for j in 0..h {
            for i in 0..w {
                out[j * w + i] =
                    self.biome_at((qx0 + i as i32 * step) as f64 * 4.0, (qz0 + j as i32 * step) as f64 * 4.0);
            }
        }
    }
    fn approx_heights(&self, x0: i32, z0: i32, w: usize, h: usize, step: i32, out: &mut [f32]) {
        for j in 0..h {
            for i in 0..w {
                out[j * w + i] = self.height((x0 + i as i32 * step) as f64, (z0 + j as i32 * step) as f64) as f32;
            }
        }
    }
    fn generate_chunk(&self, cx: i32, cz: i32, level: GenLevel) -> ChunkColumn {
        let mut c = ChunkColumn::new(cx, cz, -64, 384, level);
        let grass = block::id("minecraft:grass_block[snowy=false]");
        let dirt = block::id("minecraft:dirt");
        let sand = block::id("minecraft:sand");
        for z in 0..16 {
            for x in 0..16 {
                let wx = (cx * 16 + x as i32) as f64;
                let wz = (cz * 16 + z as i32) as f64;
                let h = self.height(wx, wz) as i32;
                let b = self.biome_at(wx, wz);
                for y in -64..h {
                    let id = if y == -64 {
                        block::BEDROCK
                    } else if y < 0 {
                        block::DEEPSLATE
                    } else if y < h - 4 {
                        block::STONE
                    } else if y == h - 1 && h > 63 && b != self.biomes[12] {
                        grass
                    } else if h <= 64 {
                        sand
                    } else {
                        dirt
                    };
                    c.set(x, y, z, id);
                }
                for y in h..63 {
                    c.set(x, y, z, block::WATER);
                }
                for qy in -16..80 {
                    c.set_biome_at_quart(x >> 2, qy, z >> 2, b);
                }
            }
        }
        c.recompute_heightmap();
        c
    }
}
