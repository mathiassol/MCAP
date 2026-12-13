//! Biome sources (multi-noise preset / explicit list, fixed, the_end) and the 26.x
//! per-block biome zoom (`CachedChunkBiomeResolver`).

use super::climate::{quantize, ParameterList};
use super::sampler::{Ctx, Sp};
use super::volume::Vol;
use mcap_core::{biome, BiomeId};
use sha2::{Digest, Sha256};

pub enum Source {
    MultiNoise(ParameterList),
    Fixed(BiomeId),
    TheEnd { end: BiomeId, highlands: BiomeId, midlands: BiomeId, islands: BiomeId, barrens: BiomeId },
}

/// The six climate samplers (temperature, vegetation, continents, erosion, depth, ridges).
pub struct ClimateSamplers {
    pub s: [Sp; 6],
}

impl ClimateSamplers {
    #[inline]
    pub fn target(&self, c: &mut Ctx, bx: i32, by: i32, bz: i32) -> [i64; 6] {
        let mut t = [0i64; 6];
        for (i, s) in self.s.iter().enumerate() {
            t[i] = quantize(s.value(c, bx, by, bz));
        }
        t
    }
}

impl Source {
    pub fn possible(&self) -> Vec<BiomeId> {
        match self {
            Source::MultiNoise(p) => p.values.clone(),
            Source::Fixed(b) => vec![*b],
            Source::TheEnd { end, highlands, midlands, islands, barrens } => vec![*end, *highlands, *midlands, *islands, *barrens],
        }
    }

    /// Noise biome at quart coordinates via the scalar path.
    pub fn at(&self, cs: &ClimateSamplers, c: &mut Ctx, last: &mut Option<super::climate::Cand>, qx: i32, qy: i32, qz: i32) -> BiomeId {
        match self {
            Source::MultiNoise(p) => {
                let t = cs.target(c, qx << 2, qy << 2, qz << 2);
                p.find_warm(&t, last)
            }
            Source::Fixed(b) => *b,
            Source::TheEnd { end, highlands, midlands, islands, barrens } => {
                let bx = qx << 2;
                let by = qy << 2;
                let bz = qz << 2;
                let sx = bx >> 4;
                let sz = bz >> 4;
                if (sx as i64) * (sx as i64) + (sz as i64) * (sz as i64) <= 4096 {
                    return *end;
                }
                // TheEndBiomeSource: erosion slot holds the end islands density.
                let w = (((bx >> 4) * 2 + 1) * 8, ((bz >> 4) * 2 + 1) * 8);
                let h = cs.s[3].value(c, w.0, by, w.1);
                if h > 0.25 {
                    *highlands
                } else if h >= -0.0625 {
                    *midlands
                } else if h < -0.21875 {
                    *islands
                } else {
                    *barrens
                }
            }
        }
    }

    /// Noise biomes for a chunk plus a 1-quart margin (6 x qh x 6, `Vol` layout), each
    /// quart searched in its owning chunk's fill order (section, x, y, z) with the previous
    /// result as R-tree warm-start candidate, as `NoiseBiomeChunk.fillSections` does.
    pub fn chunk_grid(&self, cs: &ClimateSamplers, c: &mut Ctx, cx: i32, cz: i32, qmin: i32, qh: i32, out: &mut Vec<BiomeId>) {
        let p = match self {
            Source::MultiNoise(p) => p,
            _ => return self.grid(cs, c, (cx << 2) - 1, qmin, (cz << 2) - 1, 6, qh, 6, out),
        };
        let wx0 = (cx << 2) - 1;
        let wz0 = (cz << 2) - 1;
        let v = Vol::new(6, qh, 6, wx0 << 2, qmin << 2, wz0 << 2, 4, 4, 4);
        let n = v.size();
        let mut bufs: Vec<Vec<f32>> = Vec::with_capacity(6);
        for s in &cs.s {
            let mut b = c.take(n);
            s.volume(c, &mut b, &v);
            bufs.push(b);
        }
        out.clear();
        out.resize(n, biome::UNKNOWN);
        for ncx in cx - 1..=cx + 1 {
            for ncz in cz - 1..=cz + 1 {
                let mut last = None;
                for sec in 0..qh / 4 {
                    for lx in 0..4 {
                        let wx = (ncx << 2) + lx - wx0;
                        if !(0..6).contains(&wx) {
                            continue;
                        }
                        for ly in 0..4 {
                            let wy = sec * 4 + ly;
                            for lz in 0..4 {
                                let wz = (ncz << 2) + lz - wz0;
                                if !(0..6).contains(&wz) {
                                    continue;
                                }
                                let i = v.idx(wx, wy, wz);
                                let t = [
                                    super::climate::quantize(bufs[0][i]),
                                    super::climate::quantize(bufs[1][i]),
                                    super::climate::quantize(bufs[2][i]),
                                    super::climate::quantize(bufs[3][i]),
                                    super::climate::quantize(bufs[4][i]),
                                    super::climate::quantize(bufs[5][i]),
                                ];
                                out[i] = p.find_warm(&t, &mut last);
                            }
                        }
                    }
                }
            }
        }
        for b in bufs {
            c.give(b);
        }
    }

    /// Noise biomes on a quart grid (`createResolverForChunk`: vectorised climate sampling).
    #[allow(clippy::too_many_arguments)]
    pub fn grid(&self, cs: &ClimateSamplers, c: &mut Ctx, qx0: i32, qy0: i32, qz0: i32, nx: i32, ny: i32, nz: i32, out: &mut Vec<BiomeId>) {
        out.clear();
        let v = Vol::new(nx, ny, nz, qx0 << 2, qy0 << 2, qz0 << 2, 4, 4, 4);
        match self {
            Source::MultiNoise(p) => {
                let n = v.size();
                let mut bufs: Vec<Vec<f32>> = Vec::with_capacity(6);
                for s in &cs.s {
                    let mut b = c.take(n);
                    s.volume(c, &mut b, &v);
                    bufs.push(b);
                }
                out.resize(n, biome::UNKNOWN);
                let mut cand = None;
                for i in 0..n {
                    let t = [
                        quantize(bufs[0][i]),
                        quantize(bufs[1][i]),
                        quantize(bufs[2][i]),
                        quantize(bufs[3][i]),
                        quantize(bufs[4][i]),
                        quantize(bufs[5][i]),
                    ];
                    out[i] = p.find_warm(&t, &mut cand);
                }
                for b in bufs {
                    c.give(b);
                }
            }
            _ => {
                out.resize(v.size(), biome::UNKNOWN);
                for x in 0..nx {
                    for z in 0..nz {
                        for y in 0..ny {
                            out[v.idx(x, y, z)] = self.at(cs, c, &mut None, qx0 + x, qy0 + y, qz0 + z);
                        }
                    }
                }
            }
        }
    }
}

// ---------------------------------------------------------------------------------------
// Zoom

/// `BiomeManager.obfuscateSeed` = first 8 bytes (LE) of SHA-256(seed as LE long).
pub fn obfuscate_seed(seed: i64) -> i64 {
    let h = Sha256::digest(seed.to_le_bytes());
    i64::from_le_bytes(h[0..8].try_into().unwrap())
}

#[inline]
fn lcg(seed: i64, salt: i64) -> i64 {
    seed.wrapping_mul(seed.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407)).wrapping_add(salt)
}

#[inline]
fn fiddle(r: i64) -> f64 {
    let u = (r >> 24).rem_euclid(1024) as f64 / 1024.0;
    (u - 0.5) * 0.9
}

pub fn fiddles(seed: i64, x: i32, y: i32, z: i32) -> [f64; 3] {
    let mut s = seed;
    s = lcg(s, x as i64);
    s = lcg(s, y as i64);
    s = lcg(s, z as i64);
    s = lcg(s, x as i64);
    s = lcg(s, y as i64);
    s = lcg(s, z as i64);
    let fx = fiddle(s);
    s = lcg(s, seed);
    let fy = fiddle(s);
    s = lcg(s, seed);
    let fz = fiddle(s);
    [fx, fy, fz]
}

/// Noise biomes + fiddles for one chunk with a 1-quart margin (`CachedChunkBiomeResolver`).
pub struct ChunkBiomes {
    pub min_qx: i32,
    pub min_qy: i32,
    pub min_qz: i32,
    pub ysize: i32,
    pub noise: Vec<BiomeId>,
    fid: Vec<[f64; 3]>,
    zoom_seed: i64,
    /// Noise biomes of the chunk itself (`4 x qh x 4`, index `(qy*4+qz)*4+qx`).
    pub own: Vec<BiomeId>,
    /// `possibleBiomes` for biome-condition short-circuits.
    pub possible: Vec<BiomeId>,
    uniform: Vec<bool>,
}

impl ChunkBiomes {
    /// `grid` holds noise biomes for quarts `[min_qx..min_qx+6) x [chunk_min_qy..+qh) x [..6)`
    /// in `Vol` layout (6 x qh x 6).
    pub fn new(zoom_seed: i64, cx: i32, cz: i32, chunk_min_qy: i32, qh: i32, grid: &[BiomeId], own_only: bool) -> ChunkBiomes {
        let min_qx = (cx << 2) - 1;
        let min_qz = (cz << 2) - 1;
        let min_qy = chunk_min_qy - 1;
        let ysize = qh + 2;
        let gv = Vol::unit(6, qh, 6, 0, 0, 0);
        let n = (6 * ysize * 6) as usize;
        let mut noise = vec![biome::UNKNOWN; n];
        let mut fid = vec![[0.0; 3]; n];
        for x in 0..6 {
            for z in 0..6 {
                for y in 0..ysize {
                    let idx = ((x * 6 + z) * ysize + y) as usize;
                    let gy = (y - 1).clamp(0, qh - 1);
                    noise[idx] = grid[gv.idx(x, gy, z)];
                    fid[idx] = fiddles(zoom_seed, min_qx + x, min_qy + y, min_qz + z);
                }
            }
        }
        let mut own = vec![biome::UNKNOWN; (qh * 16) as usize];
        for qy in 0..qh {
            for qz in 0..4 {
                for qx in 0..4 {
                    own[((qy * 4 + qz) * 4 + qx) as usize] = grid[gv.idx(qx + 1, qy, qz + 1)];
                }
            }
        }
        let mut possible: Vec<BiomeId> = Vec::new();
        for b in if own_only { &own } else { &noise } {
            if !possible.contains(b) {
                possible.push(*b);
            }
        }
        // Uniform 2x2x2 neighbourhoods (zoom result independent of fiddles).
        let mut uniform = vec![false; n];
        for x in 0..5 {
            for z in 0..5 {
                for y in 0..ysize - 1 {
                    let i = |x: i32, y: i32, z: i32| ((x * 6 + z) * ysize + y) as usize;
                    let b0 = noise[i(x, y, z)];
                    uniform[i(x, y, z)] = b0 == noise[i(x, y, z + 1)]
                        && b0 == noise[i(x, y + 1, z)]
                        && b0 == noise[i(x, y + 1, z + 1)]
                        && b0 == noise[i(x + 1, y, z)]
                        && b0 == noise[i(x + 1, y, z + 1)]
                        && b0 == noise[i(x + 1, y + 1, z)]
                        && b0 == noise[i(x + 1, y + 1, z + 1)];
                }
            }
        }
        ChunkBiomes { min_qx, min_qy, min_qz, ysize, noise, fid, zoom_seed, own, possible, uniform }
    }

    #[inline]
    fn index(&self, x: i32, y: i32, z: i32) -> usize {
        ((x * 6 + z) * self.ysize + y) as usize
    }

    /// Noise biome of the quart containing a block of this chunk (26.3 storage).
    pub fn quart(&self, x: i32, y: i32, z: i32) -> BiomeId {
        let qy = ((y >> 2) - self.min_qy).clamp(1, self.ysize - 2);
        self.noise[self.index((x >> 2) - self.min_qx, qy, (z >> 2) - self.min_qz)]
    }

    /// `BiomeManager.getBiome` (26.3): same zoom, fiddled distance summed z + y + x.
    pub fn get_manager(&self, x: i32, y: i32, z: i32) -> BiomeId {
        let ax = x - 2;
        let ay = y - 2;
        let az = z - 2;
        let px = (ax >> 2) - self.min_qx;
        let py = (ay >> 2) - self.min_qy;
        let pz = (az >> 2) - self.min_qz;
        let fx = (ax & 3) as f64 / 4.0;
        let fy = (ay & 3) as f64 / 4.0;
        let fz = (az & 3) as f64 / 4.0;
        let mut min_i = 0;
        let mut min_d = f64::INFINITY;
        for i in 0..8 {
            let xe = i & 4 == 0;
            let ye = i & 2 == 0;
            let ze = i & 1 == 0;
            let cx = if xe { px } else { px + 1 };
            let cy = if ye { py } else { py + 1 };
            let cz = if ze { pz } else { pz + 1 };
            let dx = if xe { fx } else { fx - 1.0 };
            let dy = if ye { fy } else { fy - 1.0 };
            let dz = if ze { fz } else { fz - 1.0 };
            // Fiddles use the unclamped corner; the biome lookup clamps y.
            let f = fiddles(self.zoom_seed, self.min_qx + cx, self.min_qy + cy, self.min_qz + cz);
            let a = dx + f[0];
            let b = dy + f[1];
            let c = dz + f[2];
            let d = c * c + b * b + a * a;
            if min_d > d {
                min_i = i;
                min_d = d;
            }
        }
        let bx = if min_i & 4 == 0 { px } else { px + 1 };
        let by = (if min_i & 2 == 0 { py } else { py + 1 }).clamp(1, self.ysize - 2);
        let bz = if min_i & 1 == 0 { pz } else { pz + 1 };
        self.noise[self.index(bx, by, bz)]
    }

    /// Per-block biome (world coordinates), `CachedChunkBiomeResolver.getBiome`.
    pub fn get(&self, x: i32, y: i32, z: i32) -> BiomeId {
        let ax = x - 2;
        let ay = y - 2;
        let az = z - 2;
        let px = (ax >> 2) - self.min_qx;
        let py = (ay >> 2) - self.min_qy;
        let pz = (az >> 2) - self.min_qz;
        // Uniform 2x2x2 neighbourhood: no need for fiddles.
        let i0 = self.index(px, py, pz);
        if self.uniform[i0] {
            return self.noise[i0];
        }
        let fx = (ax & 3) as f64 / 4.0;
        let fy = (ay & 3) as f64 / 4.0;
        let fz = (az & 3) as f64 / 4.0;
        let mut min_i = 0;
        let mut min_d = f64::INFINITY;
        for i in 0..8 {
            let xe = i & 4 == 0;
            let ye = i & 2 == 0;
            let ze = i & 1 == 0;
            let cx = if xe { px } else { px + 1 };
            let cy = if ye { py } else { py + 1 };
            let cz = if ze { pz } else { pz + 1 };
            let dx = if xe { fx } else { fx - 1.0 };
            let dy = if ye { fy } else { fy - 1.0 };
            let dz = if ze { fz } else { fz - 1.0 };
            let f = &self.fid[self.index(cx, cy, cz)];
            let a = dx + f[0];
            let b = dy + f[1];
            let c = dz + f[2];
            let d = a * a + b * b + c * c;
            if min_d > d {
                min_i = i;
                min_d = d;
            }
        }
        let bx = if min_i & 4 == 0 { px } else { px + 1 };
        let by = if min_i & 2 == 0 { py } else { py + 1 };
        let bz = if min_i & 1 == 0 { pz } else { pz + 1 };
        self.noise[self.index(bx, by, bz)]
    }
}
