//! `NoiseChunk` + `ChunkTerrainBuilder` port: fills a chunk with noise terrain, fluids and
//! material rules in one pass (26.x merged the noise and surface stages).

use super::aquifer::{self, Aquifer, Substance, WAY_BELOW_MIN_Y};
use super::biomes::ChunkBiomes;
use super::jmath::*;
use super::material::{Cond, MaterialSystem, Rule};
use super::sampler::Ctx;
use super::volume::Vol;
use super::Gen26;
use crate::rng::Random;
use mcap_core::{block, BlockId, ChunkColumn, GenLevel};

/// One noise column (`NoiseColumn`): `None` = solid (material rules decide).
struct Column {
    blocks: Vec<Option<BlockId>>,
    top: i32,
    grad_x: i32,
    grad_z: i32,
}

const AIR: Option<BlockId> = Some(block::AIR);

impl Column {
    fn ceiling_below(&self, idx: i32) -> i32 {
        let mut p = idx - 1;
        while p >= 0 {
            if self.blocks[p as usize].is_some() {
                return p + 1;
            }
            p -= 1;
        }
        WAY_BELOW_MIN_Y
    }
}

/// Per-chunk material rule evaluation state (`MaterialRuleContext`).
struct RuleCtx<'a> {
    sys: &'a MaterialSystem,
    g: &'a Gen26,
    biomes: &'a ChunkBiomes,
    prefill: Vec<Option<(Vol, Vec<f32>)>>,
    exp2d: Vol,
    exp3d: Vol,
    prelim: Option<Vec<f32>>,
    x: i32,
    z: i32,
    grad_x: i32,
    grad_z: i32,
    surface_depth: i32,
    secondary: Option<f64>,
    min_surface: Option<i32>,
    y: i32,
    water_height: i32,
    stone_below: i32,
    stone_above: i32,
    biome: Option<mcap_core::BiomeId>,
    noise2d: Vec<(usize, f64)>,
}

impl<'a> RuleCtx<'a> {
    fn update_xz(&mut self, x: i32, z: i32, gx: i32, gz: i32) {
        self.x = x;
        self.z = z;
        self.grad_x = gx;
        self.grad_z = gz;
        self.surface_depth = self.sys.surface_depth(x, z);
        self.secondary = None;
        self.min_surface = None;
        self.noise2d.clear();
    }

    fn update_y(&mut self, above: i32, below: i32, water: i32, y: i32) {
        self.biome = None;
        self.y = y;
        self.water_height = water;
        self.stone_below = below;
        self.stone_above = above;
    }

    fn biome(&mut self) -> mcap_core::BiomeId {
        if let Some(b) = self.biome {
            return b;
        }
        let y = self.y.clamp(self.g.min_y, self.g.min_y + self.g.height as i32 - 1);
        let b = self.biomes.get(self.x, y, self.z);
        self.biome = Some(b);
        b
    }

    fn secondary(&mut self) -> f64 {
        if let Some(s) = self.secondary {
            return s;
        }
        let s = self.sys.surface_secondary.get(self.x as f64, 0.0, self.z as f64) as f64;
        self.secondary = Some(s);
        s
    }

    fn min_surface(&mut self, c: &mut Ctx) -> i32 {
        if let Some(m) = self.min_surface {
            return m;
        }
        let pl = match self.exp2d.index_of_block(self.x, 0, self.z) {
            Some(i) => {
                if self.prelim.is_none() {
                    let mut b = vec![0.0; self.exp2d.size()];
                    self.g.chunk_surface.volume(c, &mut b, &self.exp2d);
                    self.prelim = Some(b);
                }
                self.prelim.as_ref().unwrap()[i]
            }
            None => self.g.chunk_surface.value(c, self.x, 0, self.z),
        };
        let m = floor_f32(pl) + self.surface_depth - 8;
        self.min_surface = Some(m);
        m
    }

    fn getter(&mut self, c: &mut Ctx, i: usize) -> f32 {
        let g = &self.sys.getters[i];
        if let Some((v, buf)) = &self.prefill[i] {
            let y = if g.is2d { 0 } else { self.y };
            if let Some(ix) = v.index_of_block(self.x, y, self.z) {
                return buf[ix];
            }
        }
        g.sampler.value(c, self.x, self.y, self.z)
    }

    fn cond(&mut self, c: &mut Ctx, k: &Cond) -> bool {
        match k {
            Cond::Const(b) => *b,
            Cond::Biome(set) => {
                let b = self.biome();
                set.contains(&b)
            }
            Cond::Noise { noise, min, max, is3d } => {
                let v = if *is3d {
                    noise.get(self.x as f64, self.y as f64, self.z as f64) as f64
                } else {
                    let key = std::sync::Arc::as_ptr(noise) as usize;
                    match self.noise2d.iter().find(|(k, _)| *k == key) {
                        Some((_, v)) => *v,
                        None => {
                            let v = noise.get(self.x as f64, 0.0, self.z as f64) as f64;
                            self.noise2d.push((key, v));
                            v
                        }
                    }
                };
                v >= *min && v <= *max
            }
            Cond::VerticalGradient { random, true_below, false_above } => {
                let y = self.y;
                if y <= *true_below {
                    return true;
                }
                if y >= *false_above {
                    return false;
                }
                let p = map_d(y as f64, *true_below as f64, *false_above as f64, 1.0, 0.0);
                let mut r = random.at(self.x, y, self.z);
                (r.next_float() as f64) < p
            }
            Cond::YAbove { anchor, mult, add_stone } => {
                self.y + if *add_stone { self.stone_above } else { 0 } >= anchor + self.surface_depth * mult
            }
            Cond::Water { offset, mult, add_stone } => {
                self.water_height == i32::MIN
                    || self.y + if *add_stone { self.stone_above } else { 0 } >= self.water_height + offset + self.surface_depth * mult
            }
            Cond::Temperature => {
                let b = self.biome();
                match self.g.biome_climate.get(&b) {
                    Some(cl) => self.sys.temperature(cl, self.x, self.y, self.z) < 0.15,
                    None => false,
                }
            }
            Cond::Steep => self.grad_x <= -4 || self.grad_z >= 4,
            Cond::Not(i) => !self.cond(c, i),
            Cond::Hole => self.surface_depth <= 0,
            Cond::AbovePreliminary => self.y >= self.min_surface(c),
            Cond::StoneDepth { offset, add_surface, secondary, ceiling } => {
                let sd = if *ceiling { self.stone_below } else { self.stone_above };
                let surf = if *add_surface { self.surface_depth } else { 0 };
                let sec = if *secondary == 0 { 0 } else { map_d(self.secondary(), -1.0, 1.0, 0.0, *secondary as f64) as i32 };
                sd <= 1 + offset + surf + sec
            }
        }
    }

    fn apply(&mut self, c: &mut Ctx, r: &Rule) -> Option<BlockId> {
        match r {
            Rule::Block(b) => Some(*b),
            Rule::Bandlands => Some(self.sys.band(self.x, self.y, self.z)),
            Rule::Sequence(rs) => {
                for r in rs {
                    if let Some(b) = self.apply(c, r) {
                        return Some(b);
                    }
                }
                None
            }
            Rule::Condition(k, then) => {
                if self.cond(c, k) {
                    self.apply(c, then)
                } else {
                    None
                }
            }
            Rule::OreVein(o) => {
                let density = self.getter(c, o.density);
                if density <= 0.0 {
                    return None;
                }
                let mut r = self.g.ore_random.at(self.x, self.y, self.z);
                if r.next_float() > density {
                    return None;
                }
                let richness = self.getter(c, o.richness);
                if r.next_float() < richness && self.getter(c, o.gap) < 0.0 {
                    Some(if r.next_float() < o.chance { o.raw } else { o.ore })
                } else {
                    Some(o.filler)
                }
            }
        }
    }
}

impl Gen26 {
    /// Full terrain for one chunk (the 26.x `buildTerrain` step), into `col`.
    pub(super) fn build_terrain(&self, c: &mut Ctx, col: &mut ChunkColumn, biomes: &ChunkBiomes, level: GenLevel) {
        let min_y = self.min_y;
        let h = self.height as i32;
        let vol = Vol::unit(16, h, 16, col.cx << 4, min_y, col.cz << 4);
        let mut aq = self.aquifer.as_ref().map(|s| Aquifer::new(c, s, self.aquifer_random, &vol, self.picker));
        let mut density = c.take(vol.size());
        self.final_density.volume(c, &mut density, &vol);

        let mut substance = |c: &mut Ctx, aq: &mut Option<Aquifer>, bx: i32, by: i32, bz: i32, d: f32| -> Substance {
            match aq {
                Some(a) => a.compute(c, bx, by, bz, d as f64),
                None => aquifer::disabled(&self.picker, by, d as f64),
            }
        };

        // findColumnMaxYs
        let mut max_ys = [0i32; 256];
        for z in 0..16 {
            for x in 0..16 {
                let bx = vol.bx(x);
                let bz = vol.bz(z);
                let mut idx = vol.idx(x, h - 1, z) as isize;
                let mut found = -1;
                let mut y = h - 1;
                while y >= 0 {
                    let by = vol.by(y);
                    let d = density[idx as usize];
                    idx -= 1;
                    if substance(c, &mut aq, bx, by, bz, d) != Substance::Air {
                        found = y;
                        break;
                    }
                    y -= 1;
                }
                max_ys[(x + z * 16) as usize] = found;
            }
        }
        let col_max = |x: i32, z: i32| max_ys[(x + z * 16) as usize];

        // ChunkTerrainBuilder: expected volume = volumeWithBlocks().
        let max_idx = *max_ys.iter().max().unwrap();
        let max_block_y = vol.by(max_idx);
        let exp3d = Vol::unit(16, (max_block_y - min_y + 1).max(1), 16, vol.mx, min_y, vol.mz);
        let exp2d = Vol::new(16, 1, 16, vol.mx, 0, vol.mz, 1, 1, 1);
        let surface = level >= GenLevel::Surface;
        let mut rc = RuleCtx {
            sys: &self.materials,
            g: self,
            biomes,
            prefill: Vec::new(),
            exp2d,
            exp3d,
            prelim: None,
            x: 0,
            z: 0,
            grad_x: 0,
            grad_z: 0,
            surface_depth: 0,
            secondary: None,
            min_surface: None,
            y: 0,
            water_height: i32::MIN,
            stone_below: 0,
            stone_above: 0,
            biome: None,
            noise2d: Vec::new(),
        };
        if surface {
            // OreVeinRule.compile -> getDensitiesInChunk(..., prefill = true)
            for g in &self.materials.getters {
                if g.prefill {
                    let v = if g.is2d { rc.exp2d } else { rc.exp3d };
                    let mut b = vec![0.0; v.size()];
                    g.sampler.volume(c, &mut b, &v);
                    rc.prefill.push(Some((v, b)));
                } else {
                    rc.prefill.push(None);
                }
            }
        }

        let stone = block::STONE;
        let mut column = Column { blocks: vec![AIR; h as usize], top: -1, grad_x: 0, grad_z: 0 };
        for x in 0..16 {
            let bx = vol.bx(x);
            for z in 0..16 {
                let bz = vol.bz(z);
                // prepareColumn
                let max_y = col_max(x, z);
                column.blocks.iter_mut().for_each(|b| *b = AIR);
                column.top = max_y;
                column.grad_x = col_max((x + 1).min(15), z) - col_max((x - 1).max(0), z);
                column.grad_z = col_max(x, (z + 1).min(15)) - col_max(x, (z - 1).max(0));
                let mut di = vol.idx(x, 0, z);
                for y in 0..=max_y {
                    let by = vol.by(y);
                    let d = density[di];
                    di += 1;
                    match substance(c, &mut aq, bx, by, bz, d) {
                        Substance::Air => {}
                        Substance::Solid => column.blocks[y as usize] = None,
                        Substance::Fluid(f) => column.blocks[y as usize] = Some(f),
                    }
                }
                let lx = (bx & 15) as usize;
                let lz = (bz & 15) as usize;
                if !surface {
                    for y in 0..=column.top {
                        let b = match column.blocks[y as usize] {
                            None => stone,
                            Some(b) => b,
                        };
                        if !block::is_air(b) {
                            col.set(lx, min_y + y, lz, b);
                        }
                    }
                    continue;
                }
                let initial_height = min_y + column.top + 1;
                let surface_biome = biomes.get(bx, initial_height.clamp(min_y, min_y + h - 1), bz);
                if surface_biome == self.ids.eroded_badlands {
                    self.extend_eroded_badlands(&mut column, bx, bz);
                }
                self.fill_column(c, &mut rc, col, &column, bx, bz);
                if surface_biome == self.ids.frozen_ocean || surface_biome == self.ids.deep_frozen_ocean {
                    let ms = rc.min_surface(c);
                    self.extend_frozen_ocean(ms, surface_biome, col, bx, bz, initial_height);
                }
            }
        }
        c.give(density);
    }

    fn fill_column(&self, c: &mut Ctx, rc: &mut RuleCtx, col: &mut ChunkColumn, column: &Column, bx: i32, bz: i32) {
        let lx = (bx & 15) as usize;
        let lz = (bz & 15) as usize;
        let min_y = self.min_y;
        let max_gen_y = min_y + self.height as i32 - 1;
        rc.update_xz(bx, bz, column.grad_x, column.grad_z);
        let mut solid_above = 0;
        let mut fluid_height = i32::MIN;
        let mut next_ceiling = i32::MAX;
        let mut y = column.top;
        while y >= 0 {
            let by = min_y + y;
            let in_range = by >= min_y && by <= max_gen_y;
            match column.blocks[y as usize] {
                Some(b) if block::is_air(b) => {
                    solid_above = 0;
                    fluid_height = i32::MIN;
                }
                Some(fluid) => {
                    if fluid_height == i32::MIN {
                        fluid_height = by + 1;
                    }
                    if in_range {
                        col.set(lx, by, lz, fluid);
                    }
                }
                None => {
                    if y <= next_ceiling {
                        next_ceiling = column.ceiling_below(y);
                    }
                    solid_above += 1;
                    if in_range {
                        let below = y - next_ceiling + 1;
                        rc.update_y(solid_above, below, fluid_height, by);
                        if let Some(b) = rc.apply(c, &self.materials.rule) {
                            col.set(lx, by, lz, b);
                        }
                    }
                }
            }
            y -= 1;
        }
    }

    fn extend_eroded_badlands(&self, column: &mut Column, bx: i32, bz: i32) {
        let m = &self.materials;
        let buffer = (m.badlands_surface.get(bx as f64, 0.0, bz as f64) as f64 * 8.25)
            .abs()
            .min((m.badlands_pillar.get(bx as f64 * 0.2, 0.0, bz as f64 * 0.2) * 15.0f32) as f64);
        if buffer <= 0.0 {
            return;
        }
        let floor = (m.badlands_pillar_roof.get(bx as f64 * 0.75, 0.0, bz as f64 * 0.75) as f64 * 1.5).abs();
        let top = 64.0 + (buffer * buffer * 2.5).min((floor * 50.0).ceil() + 24.0);
        let max_block_y = self.min_y + column.blocks.len() as i32 - 1;
        let start = floor_f64(top).min(max_block_y);
        if self.min_y + column.top + 1 <= start {
            let get = |col: &Column, y: i32| -> Option<BlockId> {
                let i = y - self.min_y;
                if i >= 0 && (i as usize) < col.blocks.len() { col.blocks[i as usize] } else { AIR }
            };
            let mut y = start;
            while y >= self.min_y {
                match get(column, y) {
                    None => break,
                    Some(b) if b == block::WATER => return,
                    _ => {}
                }
                y -= 1;
            }
            let mut y = start;
            while y >= self.min_y && get(column, y) == AIR {
                let i = (y - self.min_y) as usize;
                column.blocks[i] = None;
                column.top = column.top.max(i as i32);
                y -= 1;
            }
        }
    }

    fn extend_frozen_ocean(&self, min_surface: i32, biome: mcap_core::BiomeId, col: &mut ChunkColumn, bx: i32, bz: i32, height: i32) {
        let m = &self.materials;
        let sea = m.sea_level;
        let iceberg = (m.iceberg_surface.get(bx as f64, 0.0, bz as f64) as f64 * 8.25)
            .abs()
            .min((m.iceberg_pillar.get(bx as f64 * 1.28, 0.0, bz as f64 * 1.28) * 15.0f32) as f64);
        if iceberg <= 1.8 {
            return;
        }
        let roof = (m.iceberg_pillar_roof.get(bx as f64 * 1.17, 0.0, bz as f64 * 1.17) as f64 * 1.5).abs();
        let mut top = (iceberg * iceberg * 1.2).min((roof * 40.0).ceil() + 14.0);
        let melts = match self.biome_climate.get(&biome) {
            Some(cl) => m.temperature(cl, bx, sea, bz) > 0.1,
            None => false,
        };
        if melts {
            top -= 2.0;
        }
        if top <= 2.0 {
            return;
        }
        let bottom = sea as f64 - top - 7.0;
        top += sea as f64;
        let mut r = m.noise_random.at(bx, 0, bz);
        let max_snow = 2 + r.next_int_bound(4);
        let min_snow_h = sea + 18 + r.next_int_bound(10);
        let mut snow_depth = 0;
        let lx = (bx & 15) as usize;
        let lz = (bz & 15) as usize;
        let snow = block::id("minecraft:snow_block");
        let ice = block::id("minecraft:packed_ice");
        let mut y = height.max(top as i32 + 1);
        while y >= min_surface {
            let b = col.get(lx, y, lz);
            let cond = (block::is_air(b) && y < top as i32 && r.next_double() > 0.01)
                || (b == block::WATER && y > bottom as i32 && y < sea && r.next_double() > 0.15);
            if cond {
                let in_build = y >= self.min_y && y < self.min_y + self.height as i32;
                if in_build {
                    if snow_depth <= max_snow && y > min_snow_h {
                        col.set(lx, y, lz, snow);
                        snow_depth += 1;
                    } else {
                        col.set(lx, y, lz, ice);
                    }
                }
            }
            y -= 1;
        }
    }
}
