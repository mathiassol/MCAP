//! In-memory chunk column representation shared by native worldgen, the region-file
//! reader and the renderer.

use crate::registry::{BiomeId, BlockId, block};

pub const SECTION_VOLUME: usize = 16 * 16 * 16;

/// How far a chunk has been generated. Ordered from cheapest to most complete.
#[derive(Copy, Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum GenLevel {
    /// Only biomes are known.
    Biomes = 0,
    /// Terrain shape: stone/fluids/air incl. noise caves, aquifers, ore veins (vanilla `noise` status).
    Noise = 1,
    /// Surface rules applied (grass, sand, terracotta bands, bedrock...) (vanilla `surface` status).
    Surface = 2,
    /// Exact output of the real game (`full` status): carvers, features, structures, trees.
    Full = 3,
}

/// A 16x16x16 block section. Index = `(y * 16 + z) * 16 + x`.
#[derive(Clone)]
pub enum Section {
    Uniform(BlockId),
    Blocks(Box<[BlockId; SECTION_VOLUME]>),
}

impl Section {
    #[inline]
    pub fn get(&self, x: usize, y: usize, z: usize) -> BlockId {
        match self {
            Section::Uniform(b) => *b,
            Section::Blocks(a) => a[(y << 8) | (z << 4) | x],
        }
    }

    pub fn set(&mut self, x: usize, y: usize, z: usize, b: BlockId) {
        if let Section::Uniform(u) = *self {
            if u == b {
                return;
            }
            *self = Section::Blocks(Box::new([u; SECTION_VOLUME]));
        }
        if let Section::Blocks(a) = self {
            a[(y << 8) | (z << 4) | x] = b;
        }
    }

    pub fn is_air(&self) -> bool {
        matches!(self, Section::Uniform(b) if block::is_air(*b))
    }

    /// Collapse to `Uniform` if every block is identical.
    pub fn compact(&mut self) {
        if let Section::Blocks(a) = self {
            let f = a[0];
            if a.iter().all(|&b| b == f) {
                *self = Section::Uniform(f);
            }
        }
    }
}

/// One chunk column (16 x height x 16).
#[derive(Clone)]
pub struct ChunkColumn {
    pub cx: i32,
    pub cz: i32,
    pub min_y: i32,
    /// Total height in blocks, multiple of 16.
    pub height: u32,
    pub level: GenLevel,
    /// `height / 16` sections, bottom to top.
    pub sections: Vec<Section>,
    /// Biomes at quart (4x4x4) resolution: index = `(qy * 4 + qz) * 4 + qx`, qy relative to min_y/4.
    pub biomes: Vec<BiomeId>,
    /// Per-column y of the highest non-air block + 1 (`WORLD_SURFACE`), index `z * 16 + x`.
    /// `i16::MIN` when the column is empty.
    pub heightmap: [i16; 256],
}

impl ChunkColumn {
    pub fn new(cx: i32, cz: i32, min_y: i32, height: u32, level: GenLevel) -> Self {
        let n = (height / 16) as usize;
        ChunkColumn {
            cx,
            cz,
            min_y,
            height,
            level,
            sections: vec![Section::Uniform(block::AIR); n],
            biomes: vec![BiomeId::default(); (height as usize / 4) * 16],
            heightmap: [i16::MIN; 256],
        }
    }

    /// Block at chunk-local x/z and absolute y.
    #[inline]
    pub fn get(&self, x: usize, y: i32, z: usize) -> BlockId {
        let ry = y - self.min_y;
        if ry < 0 || ry >= self.height as i32 {
            return block::AIR;
        }
        self.sections[(ry >> 4) as usize].get(x, (ry & 15) as usize, z)
    }

    #[inline]
    pub fn set(&mut self, x: usize, y: i32, z: usize, b: BlockId) {
        let ry = y - self.min_y;
        if ry < 0 || ry >= self.height as i32 {
            return;
        }
        self.sections[(ry >> 4) as usize].set(x, (ry & 15) as usize, z, b);
    }

    /// Biome at chunk-local quart coords (qx,qz in 0..4) and absolute quart y.
    #[inline]
    pub fn biome_at_quart(&self, qx: usize, qy: i32, qz: usize) -> BiomeId {
        let n = (self.height / 4) as i32;
        let ry = (qy - (self.min_y >> 2)).clamp(0, n - 1) as usize;
        self.biomes[(ry * 4 + qz) * 4 + qx]
    }

    pub fn set_biome_at_quart(&mut self, qx: usize, qy: i32, qz: usize, b: BiomeId) {
        let n = (self.height / 4) as i32;
        let ry = qy - (self.min_y >> 2);
        if ry >= 0 && ry < n {
            self.biomes[(ry as usize * 4 + qz) * 4 + qx] = b;
        }
    }

    /// Recompute `heightmap` from block data (highest non-air block + 1).
    pub fn recompute_heightmap(&mut self) {
        for z in 0..16 {
            for x in 0..16 {
                let mut h = i16::MIN;
                'col: for (si, s) in self.sections.iter().enumerate().rev() {
                    if s.is_air() {
                        continue;
                    }
                    for y in (0..16).rev() {
                        if !block::is_air(s.get(x, y, z)) {
                            h = (self.min_y + (si as i32) * 16 + y as i32 + 1) as i16;
                            break 'col;
                        }
                    }
                }
                self.heightmap[z * 16 + x] = h;
            }
        }
    }
}
