//! `Aquifer.NoiseBasedAquifer` port.

use super::jmath::*;
use super::sampler::{Ctx, Sp};
use super::volume::Vol;
use crate::rng::{AnyPositional, Random};
use mcap_core::{block, BlockId};
use std::collections::HashMap;

/// What the noise stage puts at a position.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum Substance {
    Air,
    Solid,
    Fluid(BlockId),
}

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub struct FluidStatus {
    pub level: i32,
    pub fluid: BlockId, // AIR for "empty"
}

impl FluidStatus {
    #[inline]
    pub fn at(&self, y: i32) -> BlockId {
        if y < self.level { self.fluid } else { block::AIR }
    }
}

pub const WAY_BELOW_MIN_Y: i32 = -2032 << 4;

/// `NoiseBasedChunkGenerator.createFluidPicker`.
#[derive(Copy, Clone, Debug)]
pub struct FluidPicker {
    pub sea_level: i32,
    pub default_fluid: BlockId,
}

impl FluidPicker {
    #[inline]
    pub fn compute(&self, y: i32) -> FluidStatus {
        if y < (-54).min(self.sea_level) {
            FluidStatus { level: -54, fluid: block::LAVA }
        } else {
            FluidStatus { level: self.sea_level, fluid: self.default_fluid }
        }
    }
}

pub struct AquiferSamplers {
    pub barrier: Sp,
    pub floodedness: Sp,
    pub spread: Sp,
    pub lava: Sp,
    pub exclusion: Sp,
    pub surface_level: Sp,
}

pub struct Aquifer<'a> {
    s: &'a AquiferSamplers,
    random: AnyPositional,
    picker: FluidPicker,
    cache: Vec<Option<FluidStatus>>,
    loc_cache: Vec<i64>,
    skip_above_y: i32,
    min_gx: i32,
    min_gy: i32,
    min_gz: i32,
    gsx: i32,
    gsz: i32,
    surface_cache: HashMap<(i32, i32), i32>,
}

const OFFSETS: [[i32; 2]; 13] = [[0, 0], [-2, -1], [-1, -1], [0, -1], [1, -1], [-3, 0], [-2, 0], [-1, 0], [1, 0], [-2, 1], [-1, 1], [0, 1], [1, 1]];

#[inline]
fn grid_x(b: i32) -> i32 {
    b >> 4
}
#[inline]
fn from_grid_x(g: i32, o: i32) -> i32 {
    (g << 4) + o
}
#[inline]
fn grid_y(b: i32) -> i32 {
    floor_div(b, 12)
}
#[inline]
fn from_grid_y(g: i32, o: i32) -> i32 {
    g * 12 + o
}

#[inline]
fn similarity(d1: i32, d2: i32) -> f64 {
    1.0 - (d2 - d1) as f64 / 25.0
}

impl<'a> Aquifer<'a> {
    pub fn new(c: &mut Ctx, s: &'a AquiferSamplers, random: AnyPositional, vol: &Vol, picker: FluidPicker) -> Aquifer<'a> {
        let min_gx = grid_x(vol.mx - 5);
        let max_gx = grid_x(vol.max_bx() - 5) + 1;
        let gsx = max_gx - min_gx + 1;
        let min_gy = grid_y(vol.my + 1) - 1;
        let max_gy = grid_y(vol.max_by() + 1) + 1;
        let gsy = max_gy - min_gy + 1;
        let min_gz = grid_x(vol.mz - 5);
        let max_gz = grid_x(vol.max_bz() - 5) + 1;
        let gsz = max_gz - min_gz + 1;
        let total = (gsx * gsy * gsz) as usize;
        let mut a = Aquifer {
            s,
            random,
            picker,
            cache: vec![None; total],
            loc_cache: vec![i64::MAX; total],
            skip_above_y: 0,
            min_gx,
            min_gy,
            min_gz,
            gsx,
            gsz,
            surface_cache: HashMap::new(),
        };
        let max_surface = a.max_surface_level(c, from_grid_x(min_gx, 0), from_grid_x(min_gz, 0), from_grid_x(max_gx, 9), from_grid_x(max_gz, 9));
        let adjusted = max_surface + 8;
        let skip_gy = grid_y(adjusted + 12) + 1;
        a.skip_above_y = from_grid_y(skip_gy, 11) - 1;
        a
    }

    fn surface_level(&mut self, c: &mut Ctx, bx: i32, bz: i32) -> i32 {
        let qx = (bx >> 2) << 2;
        let qz = (bz >> 2) << 2;
        if let Some(v) = self.surface_cache.get(&(qx, qz)) {
            return *v;
        }
        let v = floor_f32(self.s.surface_level.value(c, qx, 0, qz));
        self.surface_cache.insert((qx, qz), v);
        v
    }

    fn max_surface_level(&mut self, c: &mut Ctx, min_bx: i32, min_bz: i32, max_bx: i32, max_bz: i32) -> i32 {
        let (minqx, maxqx, minqz, maxqz) = (min_bx >> 2, max_bx >> 2, min_bz >> 2, max_bz >> 2);
        let v = Vol::new(maxqx - minqx + 1, 1, maxqz - minqz + 1, minqx << 2, 0, minqz << 2, 4, 1, 4);
        let mut b = c.take(v.size());
        self.s.surface_level.volume(c, &mut b, &v);
        let mut max_y = i32::MIN;
        for x in 0..v.sx {
            for z in 0..v.sz {
                let sl = floor_f32(b[v.idx(x, 0, z)]);
                self.surface_cache.insert((v.bx(x), v.bz(z)), sl);
                if sl > max_y {
                    max_y = sl;
                }
            }
        }
        c.give(b);
        max_y
    }

    #[inline]
    fn index(&self, gx: i32, gy: i32, gz: i32) -> usize {
        let x = gx - self.min_gx;
        let y = gy - self.min_gy;
        let z = gz - self.min_gz;
        ((y * self.gsz + z) * self.gsx + x) as usize
    }

    pub fn compute(&mut self, c: &mut Ctx, bx: i32, by: i32, bz: i32, density: f64) -> Substance {
        if density > 0.0 {
            return Substance::Solid;
        }
        let global = self.picker.compute(by);
        if by > self.skip_above_y {
            return sub_of(global.at(by));
        }
        if global.at(by) == block::LAVA {
            return Substance::Fluid(block::LAVA);
        }
        let xa = grid_x(bx - 5);
        let ya = grid_y(by + 1);
        let za = grid_x(bz - 5);
        let (mut d1, mut d2, mut d3, mut d4) = (i32::MAX, i32::MAX, i32::MAX, i32::MAX);
        let (mut i1, mut i2, mut i3, mut i4) = (0usize, 0usize, 0usize, 0usize);
        for x1 in 0..=1 {
            for y1 in -1..=1 {
                for z1 in 0..=1 {
                    let gx = xa + x1;
                    let gy = ya + y1;
                    let gz = za + z1;
                    let idx = self.index(gx, gy, gz);
                    let existing = self.loc_cache[idx];
                    let loc = if existing != i64::MAX {
                        existing
                    } else {
                        let mut r = self.random.at(gx, gy, gz);
                        let lx = from_grid_x(gx, r.next_int_bound(10));
                        let ly = from_grid_y(gy, r.next_int_bound(9));
                        let lz = from_grid_x(gz, r.next_int_bound(10));
                        let l = block_pos_as_long(lx, ly, lz);
                        self.loc_cache[idx] = l;
                        l
                    };
                    let dx = block_pos_x(loc) - bx;
                    let dy = block_pos_y(loc) - by;
                    let dz = block_pos_z(loc) - bz;
                    let nd = dx * dx + dy * dy + dz * dz;
                    if d1 >= nd {
                        i4 = i3;
                        i3 = i2;
                        i2 = i1;
                        i1 = idx;
                        d4 = d3;
                        d3 = d2;
                        d2 = d1;
                        d1 = nd;
                    } else if d2 >= nd {
                        i4 = i3;
                        i3 = i2;
                        i2 = idx;
                        d4 = d3;
                        d3 = d2;
                        d2 = nd;
                    } else if d3 >= nd {
                        i4 = i3;
                        i3 = idx;
                        d4 = d3;
                        d3 = nd;
                    } else if d4 >= nd {
                        i4 = idx;
                        d4 = nd;
                    }
                }
            }
        }
        let _ = (i4, d4);
        let s1 = self.status(c, i1);
        let sim12 = similarity(d1, d2);
        let fluid = s1.at(by);
        if sim12 <= 0.0 {
            return sub_of(fluid);
        }
        if fluid == block::WATER && self.picker.compute(by - 1).at(by - 1) == block::LAVA {
            return sub_of(fluid);
        }
        let mut barrier = f64::NAN;
        let s2 = self.status(c, i2);
        let b12 = sim12 * self.pressure(c, bx, by, bz, &mut barrier, s1, s2);
        if density + b12 > 0.0 {
            return Substance::Solid;
        }
        let s3 = self.status(c, i3);
        let sim13 = similarity(d1, d3);
        if sim13 > 0.0 {
            let b13 = sim12 * sim13 * self.pressure(c, bx, by, bz, &mut barrier, s1, s3);
            if density + b13 > 0.0 {
                return Substance::Solid;
            }
        }
        let sim23 = similarity(d2, d3);
        if sim23 > 0.0 {
            let b23 = sim12 * sim23 * self.pressure(c, bx, by, bz, &mut barrier, s2, s3);
            if density + b23 > 0.0 {
                return Substance::Solid;
            }
        }
        sub_of(fluid)
    }

    #[allow(clippy::too_many_arguments)]
    fn pressure(&mut self, c: &mut Ctx, bx: i32, by: i32, bz: i32, barrier: &mut f64, s1: FluidStatus, s2: FluidStatus) -> f64 {
        let t1 = s1.at(by);
        let t2 = s2.at(by);
        if (t1 == block::LAVA && t2 == block::WATER) || (t1 == block::WATER && t2 == block::LAVA) {
            return 2.0;
        }
        let diff = (s1.level - s2.level).abs();
        if diff == 0 {
            return 0.0;
        }
        let avg = 0.5 * (s1.level + s2.level) as f64;
        let above = by as f64 + 0.5 - avg;
        let base = diff as f64 / 2.0;
        let edge = base - above.abs();
        let gradient = if above > 0.0 {
            let cp = 0.0 + edge;
            if cp > 0.0 { cp / 1.5 } else { cp / 2.5 }
        } else {
            let cp = 3.0 + edge;
            if cp > 0.0 { cp / 3.0 } else { cp / 10.0 }
        };
        let noise = if !(gradient < -2.0) && !(gradient > 2.0) {
            if barrier.is_nan() {
                let v = self.s.barrier.value(c, bx, by, bz) as f64;
                *barrier = v;
                v
            } else {
                *barrier
            }
        } else {
            0.0
        };
        2.0 * (noise + gradient)
    }

    fn status(&mut self, c: &mut Ctx, idx: usize) -> FluidStatus {
        if let Some(s) = self.cache[idx] {
            return s;
        }
        let l = self.loc_cache[idx];
        let s = self.compute_fluid(c, block_pos_x(l), block_pos_y(l), block_pos_z(l));
        self.cache[idx] = Some(s);
        s
    }

    fn compute_fluid(&mut self, c: &mut Ctx, x: i32, y: i32, z: i32) -> FluidStatus {
        let global = self.picker.compute(y);
        let mut lowest = i32::MAX;
        let top = y + 12;
        let bottom = y - 12;
        let mut center_under = false;
        for off in OFFSETS {
            let sx = x + (off[0] << 4);
            let sz = z + (off[1] << 4);
            let sl = self.surface_level(c, sx, sz);
            let adj = sl + 8;
            let start = off[0] == 0 && off[1] == 0;
            if start && bottom > adj {
                return global;
            }
            let pokes = top > adj;
            if pokes || start {
                let gs = self.picker.compute(adj);
                if !block::is_air(gs.at(adj)) {
                    if start {
                        center_under = true;
                    }
                    if pokes {
                        return gs;
                    }
                }
            }
            lowest = lowest.min(sl);
        }
        let level = self.surface_fluid_level(c, x, y, z, global, lowest, center_under);
        FluidStatus { level, fluid: self.fluid_type(c, x, y, z, global, level) }
    }

    #[allow(clippy::too_many_arguments)]
    fn surface_fluid_level(&mut self, c: &mut Ctx, x: i32, y: i32, z: i32, global: FluidStatus, lowest: i32, center_under: bool) -> i32 {
        let (partial, full);
        if self.s.exclusion.value(c, x, y, z) > 0.0 {
            partial = -1.0;
            full = -1.0;
        } else {
            let below = lowest + 8 - y;
            let factor = if center_under { clamped_map_d(below as f64, 0.0, 64.0, 1.0, 0.0) } else { 0.0 };
            let flood = jclamp_d(self.s.floodedness.value(c, x, y, z) as f64, -1.0, 1.0);
            let full_t = map_d(factor, 1.0, 0.0, -0.3, 0.8);
            let part_t = map_d(factor, 1.0, 0.0, -0.8, 0.4);
            partial = flood - part_t;
            full = flood - full_t;
        }
        if full > 0.0 {
            global.level
        } else if partial > 0.0 {
            self.randomized_level(c, x, y, z, lowest)
        } else {
            WAY_BELOW_MIN_Y
        }
    }

    fn randomized_level(&mut self, c: &mut Ctx, x: i32, y: i32, z: i32, lowest: i32) -> i32 {
        let cx = floor_div(x, 16);
        let cy = floor_div(y, 40);
        let cz = floor_div(z, 16);
        let mid = cy * 40 + 20;
        let spread = (self.s.spread.value(c, cx, cy, cz) * 10.0f32) as f64;
        let q = floor_f64(spread / 3.0) * 3;
        lowest.min(mid + q)
    }

    fn fluid_type(&mut self, c: &mut Ctx, x: i32, y: i32, z: i32, global: FluidStatus, level: i32) -> BlockId {
        let mut t = global.fluid;
        if level <= -10 && level != WAY_BELOW_MIN_Y && global.fluid != block::LAVA {
            let lx = floor_div(x, 64);
            let ly = floor_div(y, 40);
            let lz = floor_div(z, 64);
            let v = self.s.lava.value(c, lx, ly, lz);
            if v.abs() > 0.3 {
                t = block::LAVA;
            }
        }
        t
    }
}

#[inline]
fn sub_of(b: BlockId) -> Substance {
    if block::is_air(b) { Substance::Air } else { Substance::Fluid(b) }
}

/// `Aquifer.createDisabled`.
#[inline]
pub fn disabled(picker: &FluidPicker, by: i32, density: f64) -> Substance {
    if density > 0.0 { Substance::Solid } else { sub_of(picker.compute(by).at(by)) }
}
