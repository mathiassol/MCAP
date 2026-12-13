//! Terrain fill: `NoiseBasedChunkGenerator.doFill` / `NoiseChunk`, `NoiseBasedAquifer`,
//! `OreVeinifier`, biome fill.

use super::eval::{Batch, Mode, Scratch, eval, eval_batch};
use super::mth::{self, floor_div};
use super::{Generator, Settings};
use crate::rng::Random;
use mcap_core::{BlockId, ChunkColumn, GenLevel, Section, block};
use std::collections::HashMap;

/// Block states produced by the noise stage.
#[derive(Clone, Debug)]
pub struct Blocks {
    pub air: BlockId,
    pub default_block: BlockId,
    pub default_fluid: BlockId,
    pub lava: BlockId,
    pub water: BlockId,
    pub copper_ore: BlockId,
    pub raw_copper: BlockId,
    pub granite: BlockId,
    pub iron_ore: BlockId,
    pub raw_iron: BlockId,
    pub tuff: BlockId,
}

impl Blocks {
    pub fn new(s: &Settings) -> Blocks {
        Blocks {
            air: block::AIR,
            default_block: s.default_block,
            default_fluid: s.default_fluid,
            lava: block::id("minecraft:lava[level=0]"),
            water: block::id("minecraft:water[level=0]"),
            copper_ore: block::id("minecraft:copper_ore"),
            raw_copper: block::id("minecraft:raw_copper_block"),
            granite: block::id("minecraft:granite"),
            iron_ore: block::id("minecraft:deepslate_iron_ore"),
            raw_iron: block::id("minecraft:raw_iron_block"),
            tuff: block::id("minecraft:tuff"),
        }
    }
}

/// `DimensionType.WAY_BELOW_MIN_Y`.
pub const WAY_BELOW_MIN_Y: i32 = -2032 << 4;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FluidStatus {
    pub level: i32,
    pub fluid: BlockId,
}

impl FluidStatus {
    #[inline(always)]
    pub fn at(&self, y: i32, air: BlockId) -> BlockId {
        if y < self.level { self.fluid } else { air }
    }
}

/// Per-chunk `NoiseChunk` state shared by noise fill, aquifer and surface.
pub struct NoiseChunk {
    pub min_x: i32,
    pub min_z: i32,
    prelim: HashMap<(i32, i32), i32>,
}

impl NoiseChunk {
    /// `NoiseChunk.preliminarySurfaceLevel` (Single mode, cached per quart column).
    pub fn preliminary_surface_level(&mut self, wg: &Generator, x: i32, z: i32, s: &mut Scratch) -> i32 {
        let qx = (x >> 2) << 2;
        let qz = (z >> 2) << 2;
        if wg.prelim_global {
            if let Some(&v) = s.prelim.get(&(qx, qz)) {
                return v;
            }
        } else if let Some(&v) = self.prelim.get(&(qx, qz)) {
            return v;
        }
        let prev = s.mode;
        s.mode = Mode::Single;
        s.begin_column();
        let mut out = i32::MAX;
        let min_y = wg.s.min_y;
        let mut y = min_y + wg.s.height;
        while y >= min_y {
            s.begin_point();
            if eval(&wg.g, wg.r.initial_density, qx, y, qz, s) > 0.390625 {
                out = y;
                break;
            }
            y -= wg.s.cell_height;
        }
        s.end_column();
        s.mode = prev;
        if wg.prelim_global {
            if s.prelim.len() > 1 << 18 {
                s.prelim.clear();
            }
            s.prelim.insert((qx, qz), out);
        } else {
            self.prelim.insert((qx, qz), out);
        }
        out
    }
}

/// Global fluid picker of `NoiseBasedChunkGenerator.createFluidPicker`.
#[inline]
fn global_fluid(wg: &Generator, y: i32) -> FluidStatus {
    let sea = wg.s.sea_level;
    let lava = wg.s.lava_level;
    if y < lava.min(sea) {
        FluidStatus { level: lava, fluid: wg.blocks.lava }
    } else {
        FluidStatus { level: sea, fluid: wg.blocks.default_fluid }
    }
}

const SURFACE_SAMPLING_OFFSETS: [(i32, i32); 13] =
    [(0, 0), (-2, -1), (-1, -1), (0, -1), (1, -1), (-3, 0), (-2, 0), (-1, 0), (1, 0), (-2, 1), (-1, 1), (0, 1), (1, 1)];

/// `Aquifer.NoiseBasedAquifer`.
pub struct Aquifer {
    min_gx: i32,
    min_gy: i32,
    min_gz: i32,
    size_x: i32,
    size_z: i32,
    loc: Vec<Option<(i32, i32, i32)>>,
    status: Vec<Option<FluidStatus>>,
    /// Per (gx0, gy0, gz0) group: the 12 candidate aquifer centres (vanilla iteration order).
    groups: Vec<Option<Box<Group>>>,
}

struct Group {
    x: [i32; 12],
    y: [i32; 12],
    z: [i32; 12],
    /// All 12 candidate statuses identical: the result is always status.at(y).
    uniform: Option<FluidStatus>,
    /// Max fluid level among the candidates: at y >= max_level + 5 the result is air.
    max_level: i32,
}

#[inline(always)]
fn similarity(a: i32, b: i32) -> f64 {
    1.0 - (b - a).abs() as f64 / 25.0
}

impl Aquifer {
    pub fn new(cx: i32, cz: i32, min_y: i32, height: i32) -> Aquifer {
        let min_gx = floor_div(cx * 16, 16) - 1;
        let max_gx = floor_div(cx * 16 + 15, 16) + 1;
        let size_x = max_gx - min_gx + 1;
        let min_gy = floor_div(min_y, 12) - 1;
        let max_gy = floor_div(min_y + height, 12) + 1;
        let size_y = max_gy - min_gy + 1;
        let min_gz = floor_div(cz * 16, 16) - 1;
        let max_gz = floor_div(cz * 16 + 15, 16) + 1;
        let size_z = max_gz - min_gz + 1;
        let n = (size_x * size_y * size_z) as usize;
        Aquifer {
            min_gx,
            min_gy,
            min_gz,
            size_x,
            size_z,
            loc: vec![None; n],
            status: vec![None; n],
            groups: (0..n).map(|_| None).collect(),
        }
    }

    #[inline(always)]
    fn index(&self, gx: i32, gy: i32, gz: i32) -> usize {
        (((gy - self.min_gy) * self.size_z + (gz - self.min_gz)) * self.size_x + (gx - self.min_gx)) as usize
    }

    fn location(&mut self, wg: &Generator, gx: i32, gy: i32, gz: i32) -> (i32, i32, i32) {
        let idx = self.index(gx, gy, gz);
        if let Some(p) = self.loc[idx] {
            return p;
        }
        let mut r = wg.aquifer_random.at(gx, gy, gz);
        let rx = r.next_int_bound(10);
        let ry = r.next_int_bound(9);
        let rz = r.next_int_bound(10);
        let p = (gx * 16 + rx, gy * 12 + ry, gz * 16 + rz);
        self.loc[idx] = Some(p);
        p
    }

    fn group(&mut self, wg: &Generator, nc: &mut NoiseChunk, s: &mut Scratch, gx0: i32, gy0: i32, gz0: i32) -> usize {
        let gi = self.index(gx0, gy0, gz0);
        if self.groups[gi].is_none() {
            let mut g = Group { x: [0; 12], y: [0; 12], z: [0; 12], uniform: None, max_level: i32::MIN };
            let mut i = 0;
            for ox in 0..=1 {
                for oy in -1..=1 {
                    for oz in 0..=1 {
                        let p = self.location(wg, gx0 + ox, gy0 + oy, gz0 + oz);
                        g.x[i] = p.0;
                        g.y[i] = p.1;
                        g.z[i] = p.2;
                        i += 1;
                    }
                }
            }
            // Statuses are pure per chunk; computing all 12 only adds work, never changes results.
            let first = self.status(wg, nc, s, (g.x[0], g.y[0], g.z[0]));
            let mut uniform = true;
            let mut max_level = first.level;
            for i in 1..12 {
                let st = self.status(wg, nc, s, (g.x[i], g.y[i], g.z[i]));
                uniform &= st == first;
                max_level = max_level.max(st.level);
            }
            g.uniform = if uniform { Some(first) } else { None };
            g.max_level = max_level;
            self.groups[gi] = Some(Box::new(g));
        }
        gi
    }

    /// `computeSubstance`: `None` = solid (keep density result), `Some(state)` otherwise.
    #[allow(clippy::too_many_arguments)]
    pub fn compute(&mut self, wg: &Generator, nc: &mut NoiseChunk, s: &mut Scratch, x: i32, y: i32, z: i32, density: f64) -> Option<BlockId> {
        let air = wg.blocks.air;
        if density > 0.0 {
            return None;
        }
        let gf = global_fluid(wg, y);
        if gf.at(y, air) == wg.blocks.lava {
            return Some(wg.blocks.lava);
        }
        let gi = self.group(wg, nc, s, floor_div(x - 5, 16), floor_div(y + 1, 12), floor_div(z - 5, 16));
        let g = self.groups[gi].as_ref().unwrap();
        if let Some(st) = g.uniform {
            return Some(st.at(y, air));
        }
        if y >= g.max_level.saturating_add(5) {
            return Some(air);
        }
        // Three nearest with vanilla tie order (`>=` insertion: later candidates win ties):
        // key = d * 16 + (15 - i), smallest first.
        let mut k1 = i64::MAX;
        let mut k2 = i64::MAX;
        let mut k3 = i64::MAX;
        for i in 0..12 {
            let dx = (g.x[i] - x) as i64;
            let dy = (g.y[i] - y) as i64;
            let dz = (g.z[i] - z) as i64;
            let k = ((dx * dx + dy * dy + dz * dz) << 4) | (15 - i as i64);
            let a = k1.min(k);
            let b = k1.max(k);
            k1 = a;
            let c = k2.min(b);
            let d = k2.max(b);
            k2 = c;
            k3 = k3.min(d);
        }
        let (i1, i2, i3) = ((15 - (k1 & 15)) as usize, (15 - (k2 & 15)) as usize, (15 - (k3 & 15)) as usize);
        let (d1, d2, d3) = ((k1 >> 4) as i32, (k2 >> 4) as i32, (k3 >> 4) as i32);
        let p1 = (g.x[i1], g.y[i1], g.z[i1]);
        let p2 = (g.x[i2], g.y[i2], g.z[i2]);
        let p3 = (g.x[i3], g.y[i3], g.z[i3]);
        let s1 = self.status(wg, nc, s, p1);
        let sim12 = similarity(d1, d2);
        let state = s1.at(y, air);
        if sim12 <= 0.0 {
            return Some(state);
        }
        if state == wg.blocks.water && global_fluid(wg, y - 1).at(y - 1, air) == wg.blocks.lava {
            return Some(state);
        }
        let mut barrier = f64::NAN;
        let s2 = self.status(wg, nc, s, p2);
        let pr = sim12 * pressure(wg, s, x, y, z, &mut barrier, s1, s2);
        if density + pr > 0.0 {
            return None;
        }
        let s3 = self.status(wg, nc, s, p3);
        let sim13 = similarity(d1, d3);
        if sim13 > 0.0 {
            let pr = sim12 * sim13 * pressure(wg, s, x, y, z, &mut barrier, s1, s3);
            if density + pr > 0.0 {
                return None;
            }
        }
        let sim23 = similarity(d2, d3);
        if sim23 > 0.0 {
            let pr = sim12 * sim23 * pressure(wg, s, x, y, z, &mut barrier, s2, s3);
            if density + pr > 0.0 {
                return None;
            }
        }
        Some(state)
    }

    fn status(&mut self, wg: &Generator, nc: &mut NoiseChunk, s: &mut Scratch, p: (i32, i32, i32)) -> FluidStatus {
        let idx = self.index(floor_div(p.0, 16), floor_div(p.1, 12), floor_div(p.2, 16));
        if let Some(st) = self.status[idx] {
            return st;
        }
        let st = compute_fluid(wg, nc, s, p.0, p.1, p.2);
        self.status[idx] = Some(st);
        st
    }
}
#[allow(clippy::too_many_arguments)]
fn pressure(wg: &Generator, s: &mut Scratch, x: i32, y: i32, z: i32, barrier: &mut f64, a: FluidStatus, b: FluidStatus) -> f64 {
    let air = wg.blocks.air;
    let (lava, water) = (wg.blocks.lava, wg.blocks.water);
    let sa = a.at(y, air);
    let sb = b.at(y, air);
    if (sa == lava && sb == water) || (sa == water && sb == lava) {
        return 2.0;
    }
    let diff = (a.level - b.level).abs();
    if diff == 0 {
        return 0.0;
    }
    let mid = 0.5 * (a.level + b.level) as f64;
    let rel = y as f64 + 0.5 - mid;
    let half = diff as f64 / 2.0;
    let q = half - rel.abs();
    let v = if rel > 0.0 {
        let t = 0.0 + q;
        if t > 0.0 { t / 1.5 } else { t / 2.5 }
    } else {
        let t = 3.0 + q;
        if t > 0.0 { t / 3.0 } else { t / 10.0 }
    };
    let bn = if !(v < -2.0) && !(v > 2.0) {
        if barrier.is_nan() {
            let prev = s.mode;
            s.mode = Mode::Block;
            s.begin_point();
            *barrier = eval(&wg.g, wg.r.barrier, x, y, z, s);
            s.mode = prev;
        }
        *barrier
    } else {
        0.0
    };
    2.0 * (bn + v)
}

fn single(wg: &Generator, s: &mut Scratch, n: super::density::NodeId, x: i32, y: i32, z: i32) -> f64 {
    let prev = s.mode;
    s.mode = Mode::Single;
    s.begin_point();
    let v = eval(&wg.g, n, x, y, z, s);
    s.mode = prev;
    v
}

fn compute_fluid(wg: &Generator, nc: &mut NoiseChunk, s: &mut Scratch, x: i32, y: i32, z: i32) -> FluidStatus {
    let air = wg.blocks.air;
    let global = global_fluid(wg, y);
    let mut min_surface = i32::MAX;
    let top = y + 12;
    let bottom = y - 12;
    let mut flag = false;
    for (ox, oz) in SURFACE_SAMPLING_OFFSETS {
        let sx = x + (ox << 4);
        let sz = z + (oz << 4);
        let ps = nc.preliminary_surface_level(wg, sx, sz, s);
        let h = ps.wrapping_add(8);
        let center = ox == 0 && oz == 0;
        if center && bottom > h {
            return global;
        }
        let above = top > h;
        if above || center {
            let st = global_fluid(wg, h);
            if st.at(h, air) != air {
                if center {
                    flag = true;
                }
                if above {
                    return st;
                }
            }
        }
        min_surface = min_surface.min(ps);
    }
    // computeSurfaceLevel
    let deep_dark = single(wg, s, wg.r.erosion, x, y, z) < (-0.225f32) as f64 && single(wg, s, wg.r.depth, x, y, z) > (0.9f32) as f64;
    let (a, b) = if deep_dark {
        (-1.0, -1.0)
    } else {
        let d = min_surface.wrapping_add(8).wrapping_sub(y);
        let f = if flag { mth::clamped_map(d as f64, 0.0, 64.0, 1.0, 0.0) } else { 0.0 };
        let flood = mth::clamp(single(wg, s, wg.r.floodedness, x, y, z), -1.0, 1.0);
        let t1 = mth::map(f, 1.0, 0.0, -0.3, 0.8);
        let t2 = mth::map(f, 1.0, 0.0, -0.8, 0.4);
        (flood - t2, flood - t1)
    };
    let level = if b > 0.0 {
        global.level
    } else if a > 0.0 {
        let gx = floor_div(x, 16);
        let gy = floor_div(y, 40);
        let gz = floor_div(z, 16);
        let base = gy * 40 + 20;
        let v = single(wg, s, wg.r.spread, gx, gy, gz) * 10.0;
        let q = mth::quantize(v, 3);
        min_surface.min(base + q)
    } else {
        WAY_BELOW_MIN_Y
    };
    // computeFluidType
    let mut fluid = global.fluid;
    if level <= -10 && level != WAY_BELOW_MIN_Y && global.fluid != wg.blocks.lava {
        let l = single(wg, s, wg.r.lava, floor_div(x, 64), floor_div(y, 40), floor_div(z, 64));
        if l.abs() > 0.3 {
            fluid = wg.blocks.lava;
        }
    }
    FluidStatus { level, fluid }
}

/// `OreVeinifier` (Block mode).
fn ore_vein(wg: &Generator, s: &mut Scratch, x: i32, y: i32, z: i32) -> Option<BlockId> {
    let b = &wg.blocks;
    let g = &wg.g;
    let prev = s.mode;
    s.mode = Mode::Block;
    s.begin_point();
    let toggle = eval(g, wg.r.vein_toggle, x, y, z, s);
    let copper = toggle > 0.0;
    let (ore, raw, filler, min_y, max_y) = if copper { (b.copper_ore, b.raw_copper, b.granite, 0, 50) } else { (b.iron_ore, b.raw_iron, b.tuff, -60, -8) };
    let abs = toggle.abs();
    let top = max_y - y;
    let bot = y - min_y;
    let mut result = None;
    if bot >= 0 && top >= 0 {
        let d = top.min(bot);
        let edge = mth::clamped_map(d as f64, 0.0, 20.0, -0.2, 0.0);
        if !(abs + edge < 0.4f32 as f64) {
            let mut r = wg.ore_random.at(x, y, z);
            if !(r.next_float() > 0.7f32) && !(eval(g, wg.r.vein_ridged, x, y, z, s) >= 0.0) {
                let rich = mth::clamped_map(abs, 0.4f32 as f64, 0.6f32 as f64, 0.1f32 as f64, 0.3f32 as f64);
                if (r.next_float() as f64) < rich && eval(g, wg.r.vein_gap, x, y, z, s) > (-0.3f32) as f64 {
                    result = Some(if r.next_float() < 0.02f32 { raw } else { ore });
                } else {
                    result = Some(filler);
                }
            }
        }
    }
    s.mode = prev;
    result
}

/// Fill chunk biomes exactly like `ChunkAccess.fillBiomesFromNoise` (section by section,
/// x/y/z quart order, warm-starting the RTree search with the previous result).
pub fn fill_biomes(wg: &Generator, col: &mut ChunkColumn, s: &mut Scratch) {
    let qx0 = col.cx * 4;
    let qz0 = col.cz * 4;
    let sections = (col.height / 16) as i32;
    let min_sec = col.min_y >> 4;
    let nqy = (sections * 4) as usize;
    let qy0 = min_sec * 4;
    match &wg.biomes {
        super::BiomeSource::MultiNoise(tree) => {
            // Climate per quart column (y-independent parts memoised), then RTree searches in
            // vanilla order so the warm start chain matches.
            let mut targets = vec![[0i64; 6]; 16 * nqy];
            for x in 0..4 {
                for z in 0..4 {
                    s.begin_column();
                    for y in 0..nqy {
                        targets[(x * 4 + z) * nqy + y] = wg.climate(qx0 + x as i32, qy0 + y as i32, qz0 + z as i32, s);
                    }
                    s.end_column();
                }
            }
            let mut last = None;
            for sec in 0..sections as usize {
                for x in 0..4 {
                    for y in 0..4 {
                        for z in 0..4 {
                            let qy = sec * 4 + y;
                            let (b, leaf) = tree.search(targets[(x * 4 + z) * nqy + qy], last);
                            last = Some(leaf);
                            col.set_biome_at_quart(x, qy0 + qy as i32, z, b);
                        }
                    }
                }
            }
        }
        _ => {
            let mut last = None;
            for sec in 0..sections {
                let sy = (min_sec + sec) * 4;
                for x in 0..4 {
                    for y in 0..4 {
                        for z in 0..4 {
                            let b = wg.noise_biome(qx0 + x, sy + y, qz0 + z, s, &mut last);
                            col.set_biome_at_quart(x as usize, sy + y, z as usize, b);
                        }
                    }
                }
            }
        }
    }
}
/// Exact WORLD_SURFACE_WG heights after the surface stage, skipping surface rules when they
/// cannot change heights.
pub fn heights(wg: &Generator, cx: i32, cz: i32, s: &mut Scratch) -> [i16; 256] {
    let fast = wg.surface.as_ref().map(|x| x.rules_keep_heights()).unwrap_or(true);
    if !fast {
        return generate(wg, cx, cz, GenLevel::Surface, s).heightmap;
    }
    let mut col = ChunkColumn::new(cx, cz, wg.dim_min_y, wg.dim_height as u32, GenLevel::Noise);
    fill_biomes(wg, &mut col, s);
    let mut nc = NoiseChunk { min_x: cx * 16, min_z: cz * 16, prelim: HashMap::new() };
    s.setup_chunk(&wg.g, nc.min_x, nc.min_z);
    fill_noise(wg, &mut col, &mut nc, s);
    col.recompute_heightmap();
    if let Some(sys) = &wg.surface {
        sys.build(wg, &mut col, &mut nc, s, false);
        col.recompute_heightmap();
    }
    s.flat_on = false;
    col.heightmap
}

pub fn generate(wg: &Generator, cx: i32, cz: i32, level: GenLevel, s: &mut Scratch) -> ChunkColumn {
    let mut col = ChunkColumn::new(cx, cz, wg.dim_min_y, wg.dim_height as u32, level.min(GenLevel::Surface));
    fill_biomes(wg, &mut col, s);
    if level == GenLevel::Biomes {
        return col;
    }
    let mut nc = NoiseChunk { min_x: cx * 16, min_z: cz * 16, prelim: HashMap::new() };
    s.setup_chunk(&wg.g, nc.min_x, nc.min_z);
    fill_noise(wg, &mut col, &mut nc, s);
    col.recompute_heightmap();
    if level >= GenLevel::Surface {
        if let Some(sys) = &wg.surface {
            sys.build(wg, &mut col, &mut nc, s, true);
        }
        for sec in col.sections.iter_mut() {
            sec.compact();
        }
        col.recompute_heightmap();
    }
    s.flat_on = false;
    col
}

/// `doFill`.
pub fn fill_noise(wg: &Generator, col: &mut ChunkColumn, nc: &mut NoiseChunk, s: &mut Scratch) {
    let st = &wg.s;
    let cw = st.cell_width;
    let ch = st.cell_height;
    let cells_xz = 16 / cw;
    let cell_min_y = floor_div(st.min_y, ch);
    let cells_y = floor_div(st.height, ch);
    if cells_y <= 0 {
        return;
    }
    let g = &wg.g;
    let interps = &wg.block_interps;
    let ni = interps.len();
    let ncol = (cells_xz + 1) as usize;
    let ny = (cells_y + 1) as usize;
    // corner values: [col_x][col_z][interp][y]; one column is contiguous (ni * ny values)
    let csz = ni * ny;
    let mut corners = vec![0.0f64; ncol * ncol * csz];
    let cidx = |k: usize, ix: usize, iz: usize, iy: usize| ((ix * ncol + iz) * ni + k) * ny + iy;
    s.mode = Mode::Corner;
    for ix in 0..ncol {
        for iz in 0..ncol {
            let x = nc.min_x + ix as i32 * cw;
            let z = nc.min_z + iz as i32 * cw;
            let dst = (ix * ncol + iz) * csz;
            // Corner columns are chunk-independent when every flat cache is y-independent
            // (columns are quart-aligned and inside the flat-cache grid), so neighbouring chunks
            // generated on this thread can share them.
            if wg.prelim_global {
                if let Some(v) = s.corner_cache.get(&(x, z)) {
                    if v.len() == csz {
                        corners[dst..dst + csz].copy_from_slice(v);
                        continue;
                    }
                }
            }
            s.begin_column();
            for iy in 0..ny {
                let y = (cell_min_y + iy as i32) * ch;
                s.begin_point();
                for (k, &slot) in interps.iter().enumerate() {
                    let node = g.interp_nodes[slot as usize];
                    let super::density::Op::Marker(_, inner) = g.nodes[node as usize].op else { unreachable!() };
                    corners[cidx(k, ix, iz, iy)] = eval(g, inner, x, y, z, s);
                }
            }
            s.end_column();
            if wg.prelim_global {
                s.cache_corner_column((x, z), &corners[dst..dst + csz]);
            }
        }
    }    let mut aquifer = if st.aquifers { Some(Aquifer::new(col.cx, col.cz, st.min_y, st.height)) } else { None };
    let b = &wg.blocks;
    let vol = (cw * cw * ch) as usize;
    let mut batch = Batch::default();
    batch.x.resize(vol, 0);
    batch.y.resize(vol, 0);
    batch.z.resize(vol, 0);
    batch.dx.resize(vol, 0.0);
    batch.dy.resize(vol, 0.0);
    batch.dz.resize(vol, 0.0);
    let mut dens = vec![0.0; vol];
    let min_sec = col.min_y >> 4;
    for cxi in 0..cells_xz {
        for czi in 0..cells_xz {
            for cyi in (0..cells_y).rev() {
                for (k, &slot) in interps.iter().enumerate() {
                    let (x0, z0, y0) = (cxi as usize, czi as usize, cyi as usize);
                    s.corners[slot as usize] = [
                        corners[cidx(k, x0, z0, y0)],
                        corners[cidx(k, x0 + 1, z0, y0)],
                        corners[cidx(k, x0, z0, y0 + 1)],
                        corners[cidx(k, x0 + 1, z0, y0 + 1)],
                        corners[cidx(k, x0, z0 + 1, y0)],
                        corners[cidx(k, x0 + 1, z0 + 1, y0)],
                        corners[cidx(k, x0, z0 + 1, y0 + 1)],
                        corners[cidx(k, x0 + 1, z0 + 1, y0 + 1)],
                    ];
                }
                let bx0 = nc.min_x + cxi * cw;
                let bz0 = nc.min_z + czi * cw;
                let by0 = (cell_min_y + cyi) * ch;
                let mut e = 0;
                for ly in 0..ch {
                    for lx in 0..cw {
                        for lz in 0..cw {
                            batch.x[e] = bx0 + lx;
                            batch.y[e] = by0 + ly;
                            batch.z[e] = bz0 + lz;
                            batch.dx[e] = lx as f64 / cw as f64;
                            batch.dy[e] = ly as f64 / ch as f64;
                            batch.dz[e] = lz as f64 / cw as f64;
                            e += 1;
                        }
                    }
                }
                eval_batch(g, wg.r.final_density, &batch, s, &mut dens);
                for e in (0..vol).rev() {
                    let (x, y, z) = (batch.x[e], batch.y[e], batch.z[e]);
                    // cacheAllInCell(add(finalDensity, beardifier))
                    let d = dens[e] + 0.0;
                    s.dx = batch.dx[e];
                    s.dy = batch.dy[e];
                    s.dz = batch.dz[e];
                    let state = match &mut aquifer {
                        Some(a) => a.compute(wg, nc, s, x, y, z, d),
                        None => {
                            if d > 0.0 {
                                None
                            } else {
                                Some(global_fluid(wg, y).at(y, b.air))
                            }
                        }
                    };
                    let state = match state {
                        Some(v) => v,
                        None => {
                            let v = if st.ore_veins { ore_vein(wg, s, x, y, z) } else { None };
                            v.unwrap_or(b.default_block)
                        }
                    };
                    if state != b.air {
                        let ry = y - col.min_y;
                        if ry >= 0 && ry < col.height as i32 {
                            let sec = &mut col.sections[(ry >> 4) as usize];
                            if let Section::Uniform(u) = sec {
                                if *u == state {
                                    continue;
                                }
                            }
                            sec.set((x & 15) as usize, (ry & 15) as usize, (z & 15) as usize, state);
                        }
                    }
                }
            }
        }
    }
    let _ = min_sec;
}


