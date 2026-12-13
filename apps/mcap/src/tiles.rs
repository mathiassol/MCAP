//! Background tile generation for the 2D map.
//!
//! Tiles are 256x256 samples (+1 border) at `lod` = log2(blocks per sample). Each tile goes
//! through quality levels: Sketch (quarter resolution) → Biomes (approximate surface) →
//! Terrain (exact native chunks, zoomed in) → Exact overlay (real-game chunks where they exist).
//! Every finished tile is persisted, so revisiting an area — even after a restart — loads it
//! from disk instead of generating it again. Requests that scroll out of view before they start
//! are dropped, and every world change bumps an epoch that invalidates in-flight work.

use crate::store::WorldStore;
use crate::summary::{ChunkSummary, SummaryCache};
use mcap_core::{BiomeId, GenLevel, biome};
use mcap_render::map::{FLAG_EXACT, FLAG_SNOW, TILE, TILE_TEX, TILE_TEXELS, TileData, encode_height};
use mcap_worldgen::WorldGenerator;
use parking_lot::{Condvar, Mutex};
use std::collections::{BinaryHeap, HashMap, HashSet};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::time::Instant;

pub const MAX_LOD: u8 = 12;

#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct TileKey {
    pub lod: u8,
    pub tx: i32,
    pub tz: i32,
}

impl TileKey {
    pub fn pack(self) -> u64 {
        ((self.lod as u64) << 58) | (((self.tx as u32) & 0x1FFF_FFFF) as u64) << 29 | ((self.tz as u32) & 0x1FFF_FFFF) as u64
    }
    pub fn unpack(v: u64) -> TileKey {
        let sx = |b: u64| (((b as u32) << 3) as i32) >> 3; // sign-extend 29 bits
        TileKey { lod: (v >> 58) as u8, tx: sx((v >> 29) & 0x1FFF_FFFF), tz: sx(v & 0x1FFF_FFFF) }
    }
    pub fn spacing(self) -> i64 {
        1i64 << self.lod
    }
    /// World block coordinate of sample (0,0).
    pub fn origin(self) -> (i64, i64) {
        let span = TILE as i64 * self.spacing();
        (self.tx as i64 * span, self.tz as i64 * span)
    }
    pub fn parent(self) -> TileKey {
        TileKey { lod: self.lod + 1, tx: self.tx.div_euclid(2), tz: self.tz.div_euclid(2) }
    }
    pub fn span(self) -> i64 {
        TILE as i64 * self.spacing()
    }
    /// Inclusive chunk rectangle covered by the tile's samples incl. the 1-sample border.
    pub fn chunk_rect(self) -> (i32, i32, i32, i32) {
        let s = self.spacing();
        let (ox, oz) = self.origin();
        let (x0, z0) = (ox - s, oz - s);
        let (x1, z1) = (x0 + (TILE_TEX as i64 - 1) * s, z0 + (TILE_TEX as i64 - 1) * s);
        (x0.div_euclid(16) as i32, z0.div_euclid(16) as i32, x1.div_euclid(16) as i32, z1.div_euclid(16) as i32)
    }
}

#[derive(Copy, Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Quality {
    /// Quarter-resolution first pass (16x cheaper) so the screen fills instantly.
    Sketch,
    Biomes,
    /// Exact native terrain + surface blocks.
    Terrain,
    /// Terrain with real-game chunks overlaid wherever they have been generated.
    Exact,
}

/// Finest lods that get block-level tiles (Terrain / Exact).
pub const DETAIL_MAX_LOD: u8 = 1;

/// What a tile is generated from. Swapped atomically when the world changes.
pub struct Source {
    pub epoch: u64,
    pub generator: Arc<dyn WorldGenerator>,
    pub sea_level: i32,
    pub summaries: Arc<SummaryCache>,
    pub store: Arc<WorldStore>,
    pub snowy: Vec<bool>,
    /// Ceiling dimensions (Nether): sample biomes at a fixed y instead of the "surface".
    pub fixed_biome_qy: Option<i32>,
}

#[derive(PartialEq)]
struct Job {
    prio: f32,
    key: TileKey,
    quality: Quality,
    epoch: u64,
}
impl Eq for Job {}
impl PartialOrd for Job {
    fn partial_cmp(&self, o: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(o))
    }
}
impl Ord for Job {
    fn cmp(&self, o: &Self) -> std::cmp::Ordering {
        // BinaryHeap is a max-heap: lower prio value = more important.
        o.prio.total_cmp(&self.prio)
    }
}

pub struct TileResult {
    pub key: TileKey,
    pub quality: Quality,
    pub epoch: u64,
    pub data: TileData,
    pub millis: f32,
    pub from_disk: bool,
}

struct Shared {
    queue: Mutex<BinaryHeap<Job>>,
    cv: Condvar,
    source: Mutex<Option<Arc<Source>>>,
    in_flight: Mutex<HashSet<(TileKey, Quality)>>,
    /// Tiles known to have no exact chunks yet (skip until new exact data arrives).
    no_exact: Mutex<HashSet<TileKey>>,
    shutdown: AtomicBool,
    busy: AtomicUsize,
}

pub struct TileManager {
    shared: Arc<Shared>,
    rx: crossbeam_channel::Receiver<TileResult>,
    epoch: AtomicU64,
    /// Quality currently resident on the GPU per tile.
    pub have: HashMap<TileKey, Quality>,
    workers: Vec<std::thread::JoinHandle<()>>,
    pub last_tile_ms: f32,
    pub tiles_done: u64,
}

impl TileManager {
    pub fn new() -> Self {
        let shared = Arc::new(Shared {
            queue: Mutex::new(BinaryHeap::new()),
            cv: Condvar::new(),
            source: Mutex::new(None),
            in_flight: Mutex::new(HashSet::new()),
            no_exact: Mutex::new(HashSet::new()),
            shutdown: false.into(),
            busy: AtomicUsize::new(0),
        });
        let (tx, rx) = crossbeam_channel::unbounded();
        let n = std::thread::available_parallelism().map(|n| n.get()).unwrap_or(4).saturating_sub(1).clamp(2, 32);
        let workers = (0..n)
            .map(|i| {
                let shared = shared.clone();
                let tx = tx.clone();
                std::thread::Builder::new().name(format!("tile-{i}")).spawn(move || worker(shared, tx)).expect("spawn tile worker")
            })
            .collect();
        TileManager { shared, rx, epoch: AtomicU64::new(1), have: HashMap::new(), workers, last_tile_ms: 0.0, tiles_done: 0 }
    }

    pub fn epoch(&self) -> u64 {
        self.epoch.load(Ordering::Relaxed)
    }

    /// Replace the world source. Invalidates everything resident.
    pub fn set_source(&mut self, make: impl FnOnce(u64) -> Option<Source>) {
        let e = self.epoch.fetch_add(1, Ordering::Relaxed) + 1;
        let src = make(e).map(Arc::new);
        *self.shared.source.lock() = src;
        self.shared.queue.lock().clear();
        self.shared.no_exact.lock().clear();
        self.have.clear();
    }

    pub fn source(&self) -> Option<Arc<Source>> {
        self.shared.source.lock().clone()
    }

    /// A tile left the GPU cache; it will be reloaded (from disk) when needed again.
    pub fn forget(&mut self, packed: u64) {
        self.have.remove(&TileKey::unpack(packed));
    }

    /// The Exact overlay was switched on/off: tiles showing it must be redrawn.
    pub fn exact_toggled(&mut self, on: bool) {
        if !on {
            for q in self.have.values_mut() {
                if *q == Quality::Exact {
                    *q = Quality::Biomes;
                }
            }
        }
        self.shared.no_exact.lock().clear();
    }

    /// New real-game chunks arrived: refresh exact tiles covering them.
    pub fn exact_chunks_arrived(&mut self, chunks: &[(i32, i32)]) {
        let Some(src) = self.source() else { return };
        let mut keys = HashSet::new();
        for &(cx, cz) in chunks {
            for lod in 0..=DETAIL_MAX_LOD {
                let span = (TILE as i64) << lod;
                // A chunk can fall in the border of a neighbouring tile too.
                for dx in [-1i64, 0, 1] {
                    for dz in [-1i64, 0, 1] {
                        let bx = cx as i64 * 16 + dx * 16;
                        let bz = cz as i64 * 16 + dz * 16;
                        keys.insert(TileKey { lod, tx: bx.div_euclid(span) as i32, tz: bz.div_euclid(span) as i32 });
                    }
                }
            }
        }
        let mut no = self.shared.no_exact.lock();
        for k in keys {
            no.remove(&k);
            src.store.delete_tile(Quality::Exact, k);
            if let Some(q) = self.have.get_mut(&k) {
                if *q == Quality::Exact {
                    *q = Quality::Terrain;
                }
            }
        }
    }

    /// Replace the wanted set. `wanted` = (key, quality, priority); lower priority first.
    pub fn request(&self, wanted: &[(TileKey, Quality, f32)]) {
        let epoch = self.epoch();
        let inflight = self.shared.in_flight.lock();
        let no_exact = self.shared.no_exact.lock();
        let mut q = self.shared.queue.lock();
        q.clear();
        for &(key, quality, prio) in wanted {
            if self.have.get(&key).is_some_and(|&h| h >= quality) || inflight.contains(&(key, quality)) {
                continue;
            }
            if quality == Quality::Exact && no_exact.contains(&key) {
                continue;
            }
            q.push(Job { prio, key, quality, epoch });
        }
        drop(q);
        self.shared.cv.notify_all();
    }

    pub fn busy(&self) -> usize {
        self.shared.busy.load(Ordering::Relaxed) + self.shared.queue.lock().len()
    }

    /// Drain finished tiles of the current epoch.
    pub fn poll(&mut self, max: usize) -> Vec<TileResult> {
        let mut out = Vec::new();
        let e = self.epoch();
        while out.len() < max {
            match self.rx.try_recv() {
                Ok(r) if r.epoch == e => {
                    if self.have.get(&r.key).is_some_and(|&h| h > r.quality) {
                        continue;
                    }
                    self.have.insert(r.key, r.quality);
                    if !r.from_disk {
                        self.last_tile_ms = r.millis;
                    }
                    self.tiles_done += 1;
                    out.push(r);
                }
                Ok(_) => {}
                Err(_) => break,
            }
        }
        out
    }
}

impl Drop for TileManager {
    fn drop(&mut self) {
        self.shared.shutdown.store(true, Ordering::Relaxed);
        self.shared.cv.notify_all();
        for w in self.workers.drain(..) {
            let _ = w.join();
        }
    }
}

fn worker(shared: Arc<Shared>, tx: crossbeam_channel::Sender<TileResult>) {
    loop {
        let job = {
            let mut q = shared.queue.lock();
            loop {
                if shared.shutdown.load(Ordering::Relaxed) {
                    return;
                }
                if let Some(j) = q.pop() {
                    break j;
                }
                shared.cv.wait(&mut q);
            }
        };
        let Some(src) = shared.source.lock().clone() else { continue };
        if src.epoch != job.epoch {
            continue;
        }
        if !shared.in_flight.lock().insert((job.key, job.quality)) {
            continue;
        }
        shared.busy.fetch_add(1, Ordering::Relaxed);
        let t = Instant::now();
        let (out, from_disk) = run_job(&src, job.key, job.quality);
        shared.busy.fetch_sub(1, Ordering::Relaxed);
        shared.in_flight.lock().remove(&(job.key, job.quality));
        match out {
            Some((quality, data)) => {
                let _ = tx.send(TileResult {
                    key: job.key,
                    quality,
                    epoch: job.epoch,
                    data,
                    millis: t.elapsed().as_secs_f32() * 1000.0,
                    from_disk,
                });
            }
            None if job.quality == Quality::Exact => {
                shared.no_exact.lock().insert(job.key);
            }
            None => {}
        }
    }
}

/// Load from disk or generate (and persist). Returns the quality actually produced.
fn run_job(src: &Source, key: TileKey, q: Quality) -> (Option<(Quality, TileData)>, bool) {
    let store = &src.store;
    match q {
        Quality::Sketch => {
            // A full tile on disk beats a sketch.
            for better in [Quality::Terrain, Quality::Biomes] {
                if let Some(t) = store.load_tile(better, key) {
                    return (Some((better, t)), true);
                }
            }
            (Some((Quality::Sketch, sketch_tile(src, key))), false)
        }
        Quality::Biomes | Quality::Terrain => {
            if let Some(t) = store.load_tile(q, key) {
                return (Some((q, t)), true);
            }
            let t = if q == Quality::Biomes { biome_tile(src, key) } else { terrain_tile(src, key, false) };
            store.save_tile(q, key, &t);
            (Some((q, t)), false)
        }
        Quality::Exact => {
            let (cx0, cz0, cx1, cz1) = key.chunk_rect();
            if !store.exact.has_any_in(cx0, cz0, cx1, cz1) {
                return (None, false);
            }
            if let Some(t) = store.load_tile(Quality::Exact, key) {
                return (Some((q, t)), true);
            }
            let t = terrain_tile(src, key, true);
            store.save_tile(Quality::Exact, key, &t);
            (Some((q, t)), false)
        }
    }
}

/// Quarter-resolution preview of [`biome_tile`]: heights bilinearly upsampled, biomes nearest.
pub fn sketch_tile(src: &Source, key: TileKey) -> TileData {
    const F: usize = 4;
    let s = key.spacing();
    let (ox, oz) = key.origin();
    let x0 = ox - s;
    let z0 = oz - s;
    let n = TILE_TEX as usize;
    let m = (n - 1) / F + 2;
    let big = s * F as i64;
    let mut h = vec![0f32; m * m];
    src.generator.approx_heights(x0 as i32, z0 as i32, m, m, big as i32, &mut h);
    let mut b = vec![BiomeId::default(); m * m];
    src.generator.biomes_2d((x0 >> 2) as i32, (z0 >> 2) as i32, m, m, (big / 4) as i32, src.fixed_biome_qy, &mut b);
    let sea = src.sea_level as f32;
    let mut data = vec![[0u16; 4]; TILE_TEXELS];
    for j in 0..n {
        let fj = j as f32 / F as f32;
        let j0 = (fj as usize).min(m - 2);
        let tj = fj - j0 as f32;
        for i in 0..n {
            let fi = i as f32 / F as f32;
            let i0 = (fi as usize).min(m - 2);
            let ti = fi - i0 as f32;
            let a = h[j0 * m + i0] + (h[j0 * m + i0 + 1] - h[j0 * m + i0]) * ti;
            let c = h[(j0 + 1) * m + i0] + (h[(j0 + 1) * m + i0 + 1] - h[(j0 + 1) * m + i0]) * ti;
            let hh = a + (c - a) * tj;
            let bi = b[((fj + 0.5) as usize).min(m - 1) * m + ((fi + 0.5) as usize).min(m - 1)];
            // Ceiling dimensions: the approximate height is the roof; no sea to draw.
            let water = if src.fixed_biome_qy.is_none() && hh < sea { encode_height(sea) } else { 0 };
            let snow = src.snowy.get(bi.0 as usize).copied().unwrap_or(false);
            data[j * n + i] = [bi.0, encode_height(hh), water, if snow { FLAG_SNOW } else { 0 }];
        }
    }
    TileData { data, color: None }
}

/// Fast tile: biomes at the approximate surface + approximate heights.
pub fn biome_tile(src: &Source, key: TileKey) -> TileData {
    let s = key.spacing();
    let (ox, oz) = key.origin();
    let x0 = ox - s;
    let z0 = oz - s;
    let n = TILE_TEX as usize;
    let mut heights = vec![0f32; TILE_TEXELS];
    src.generator.approx_heights(x0 as i32, z0 as i32, n, n, s as i32, &mut heights);
    let mut biomes = vec![BiomeId::default(); TILE_TEXELS];
    if s >= 4 {
        src.generator.biomes_2d((x0 >> 2) as i32, (z0 >> 2) as i32, n, n, (s / 4) as i32, src.fixed_biome_qy, &mut biomes);
    } else {
        // Sub-quart spacing: sample quarts once and expand.
        let qx0 = x0 >> 2;
        let qz0 = z0 >> 2;
        let qn = (((n as i64 - 1) * s) >> 2) as usize + 2;
        let mut q = vec![BiomeId::default(); qn * qn];
        src.generator.biomes_2d(qx0 as i32, qz0 as i32, qn, qn, 1, src.fixed_biome_qy, &mut q);
        for j in 0..n {
            for i in 0..n {
                let qi = (((x0 + i as i64 * s) >> 2) - qx0) as usize;
                let qj = (((z0 + j as i64 * s) >> 2) - qz0) as usize;
                biomes[j * n + i] = q[qj.min(qn - 1) * qn + qi.min(qn - 1)];
            }
        }
    }
    let sea = src.sea_level as f32;
    let mut data = vec![[0u16; 4]; TILE_TEXELS];
    for i in 0..TILE_TEXELS {
        let h = heights[i];
        let b = biomes[i];
        let water = if src.fixed_biome_qy.is_none() && h < sea { encode_height(sea) } else { 0 };
        let snow = src.snowy.get(b.0 as usize).copied().unwrap_or(false);
        data[i] = [b.0, encode_height(h), water, if snow { FLAG_SNOW } else { 0 }];
    }
    TileData { data, color: None }
}

/// Block-level tile from chunk summaries: native chunks, or real-game chunks where present.
pub fn terrain_tile(src: &Source, key: TileKey, with_exact: bool) -> TileData {
    let s = key.spacing();
    let (ox, oz) = key.origin();
    let n = TILE_TEX as i64;
    let x0 = ox - s;
    let z0 = oz - s;
    let (cx0, cz0, cx1, cz1) = key.chunk_rect();
    let cw = (cx1 - cx0 + 1) as usize;
    let coords: Vec<(i32, i32)> = (cz0..=cz1).flat_map(|cz| (cx0..=cx1).map(move |cx| (cx, cz))).collect();
    use rayon::prelude::*;
    let sums: Vec<Arc<ChunkSummary>> = coords
        .par_iter()
        .map(|&(cx, cz)| {
            if with_exact {
                if let Some(s) = src.store.exact.get(cx, cz) {
                    return s;
                }
            }
            src.summaries.get_or_generate(&*src.generator, cx, cz, GenLevel::Surface)
        })
        .collect();
    let mut data = vec![[0u16; 4]; TILE_TEXELS];
    let mut color = vec![[0u8; 4]; TILE_TEXELS];
    for j in 0..n {
        for i in 0..n {
            let x = x0 + i * s;
            let z = z0 + j * s;
            let ci = ((z.div_euclid(16) - cz0 as i64) as usize) * cw + (x.div_euclid(16) - cx0 as i64) as usize;
            let idx = (j * n + i) as usize;
            let c = sums[ci].column(x.rem_euclid(16) as usize, z.rem_euclid(16) as usize);
            data[idx] = [
                c.biome.0,
                encode_height(c.ground as f32),
                if c.water > c.ground { encode_height(c.water as f32) } else { 0 },
                FLAG_EXACT,
            ];
            color[idx] = c.color;
        }
    }
    TileData { data, color: Some(color) }
}

/// Snowy flags per interned biome id (for the natural palette).
pub fn snowy_table() -> Vec<bool> {
    (0..biome::count()).map(|i| crate::colors::is_snowy(biome::name(BiomeId(i as u16)))).collect()
}
