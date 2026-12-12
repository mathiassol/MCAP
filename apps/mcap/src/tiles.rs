//! Background tile generation for the 2D map.
//!
//! Tiles are 256x256 samples (+1 border) at `lod` = log2(blocks per sample). Workers pull the
//! most important missing tile (coarse levels and the view centre first), generate it, and
//! hand the result to the UI thread for GPU upload. Requests that scroll out of view before
//! they start are dropped, and every seed/profile change bumps an epoch that invalidates all
//! in-flight work.

use crate::summary::{ChunkSummary, SummaryCache};
use mcap_core::{BiomeId, GenLevel, biome};
use mcap_render::map::{FLAG_EXACT, FLAG_SNOW, TILE, TILE_TEX, TILE_TEXELS, TileData, encode_height};
use mcap_worldgen::WorldGenerator;
use parking_lot::{Condvar, Mutex};
use std::collections::{BinaryHeap, HashMap, HashSet};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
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
}

#[derive(Copy, Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Quality {
    Biomes = 0,
    Terrain = 1,
    Exact = 2,
}

impl Quality {
    /// Finest lod at which this quality is generated; coarser tiles fall back to Biomes.
    pub fn max_lod(self) -> u8 {
        match self {
            Quality::Biomes => MAX_LOD,
            Quality::Terrain | Quality::Exact => 1,
        }
    }
}

/// What a tile is generated from. Swapped atomically when the world changes.
pub struct Source {
    pub epoch: u64,
    pub generator: Arc<dyn WorldGenerator>,
    pub sea_level: i32,
    pub summaries: Arc<SummaryCache>,
    /// Exact (real game) chunk summaries, when exact mode is running.
    pub exact: Option<Arc<dyn ExactProvider>>,
    pub snowy: Vec<bool>,
}

/// Supplies exact chunk summaries (from the real server) — `None` while not generated yet.
pub trait ExactProvider: Send + Sync {
    fn summary(&self, cx: i32, cz: i32) -> Option<Arc<ChunkSummary>>;
    /// Ask for a chunk rectangle to be generated (non-blocking).
    fn request(&self, cx0: i32, cz0: i32, cx1: i32, cz1: i32);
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
}

struct Shared {
    queue: Mutex<BinaryHeap<Job>>,
    cv: Condvar,
    source: Mutex<Option<Arc<Source>>>,
    in_flight: Mutex<HashSet<(TileKey, Quality)>>,
    shutdown: std::sync::atomic::AtomicBool,
    busy: AtomicUsize,
}

pub struct TileManager {
    shared: Arc<Shared>,
    rx: crossbeam_channel::Receiver<TileResult>,
    epoch: AtomicU64,
    /// Best quality uploaded per tile.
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
            shutdown: false.into(),
            busy: AtomicUsize::new(0),
        });
        let (tx, rx) = crossbeam_channel::unbounded();
        let n = std::thread::available_parallelism().map(|n| n.get()).unwrap_or(4).saturating_sub(1).clamp(2, 32);
        let workers = (0..n)
            .map(|i| {
                let shared = shared.clone();
                let tx = tx.clone();
                std::thread::Builder::new()
                    .name(format!("tile-{i}"))
                    .spawn(move || worker(shared, tx))
                    .expect("spawn tile worker")
            })
            .collect();
        TileManager { shared, rx, epoch: AtomicU64::new(1), have: HashMap::new(), workers, last_tile_ms: 0.0, tiles_done: 0 }
    }

    pub fn epoch(&self) -> u64 {
        self.epoch.load(Ordering::Relaxed)
    }

    /// Replace the world source. Invalidates everything.
    pub fn set_source(&mut self, make: impl FnOnce(u64) -> Option<Source>) {
        let e = self.epoch.fetch_add(1, Ordering::Relaxed) + 1;
        let src = make(e).map(Arc::new);
        *self.shared.source.lock() = src;
        self.shared.queue.lock().clear();
        self.have.clear();
    }

    /// Soft refresh (e.g. exact chunks arrived): keep tiles visible but regenerate.
    pub fn invalidate_quality(&mut self, min: Quality) {
        self.have.retain(|_, q| *q < min);
    }

    pub fn source(&self) -> Option<Arc<Source>> {
        self.shared.source.lock().clone()
    }

    /// Replace the wanted set. `wanted` = (key, quality, priority); lower priority first.
    pub fn request(&self, wanted: &[(TileKey, Quality, f32)]) {
        let epoch = self.epoch();
        let inflight = self.shared.in_flight.lock();
        let mut q = self.shared.queue.lock();
        q.clear();
        for &(key, quality, prio) in wanted {
            if self.have.get(&key).is_some_and(|&h| h >= quality) || inflight.contains(&(key, quality)) {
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
                    self.last_tile_ms = r.millis;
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
        let data = match job.quality {
            Quality::Biomes => Some(biome_tile(&src, job.key)),
            Quality::Terrain => Some(terrain_tile(&src, job.key, false)),
            Quality::Exact => exact_tile(&src, job.key),
        };
        shared.busy.fetch_sub(1, Ordering::Relaxed);
        shared.in_flight.lock().remove(&(job.key, job.quality));
        if let Some(data) = data {
            let _ = tx.send(TileResult {
                key: job.key,
                quality: job.quality,
                epoch: job.epoch,
                data,
                millis: t.elapsed().as_secs_f32() * 1000.0,
            });
        }
    }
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
        src.generator.biomes_2d((x0 >> 2) as i32, (z0 >> 2) as i32, n, n, (s / 4) as i32, None, &mut biomes);
    } else {
        // Sub-quart spacing: sample quarts once and expand.
        let qx0 = x0 >> 2;
        let qz0 = z0 >> 2;
        let qn = (((n as i64 - 1) * s) >> 2) as usize + 2;
        let mut q = vec![BiomeId::default(); qn * qn];
        src.generator.biomes_2d(qx0 as i32, qz0 as i32, qn, qn, 1, None, &mut q);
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
        let water = if h < sea { encode_height(sea) } else { 0 };
        let snow = src.snowy.get(b.0 as usize).copied().unwrap_or(false);
        data[i] = [b.0, encode_height(h), water, if snow { FLAG_SNOW } else { 0 }];
    }
    TileData { data, color: None }
}

/// Native terrain tile: exact heights and top blocks from generated chunks.
pub fn terrain_tile(src: &Source, key: TileKey, exact_only: bool) -> TileData {
    let s = key.spacing();
    let (ox, oz) = key.origin();
    let n = TILE_TEX as i64;
    let x0 = ox - s;
    let z0 = oz - s;
    let x1 = x0 + (n - 1) * s;
    let z1 = z0 + (n - 1) * s;
    let (cx0, cz0, cx1, cz1) = (x0.div_euclid(16), z0.div_euclid(16), x1.div_euclid(16), z1.div_euclid(16));
    let cw = (cx1 - cx0 + 1) as usize;
    let coords: Vec<(i32, i32)> =
        (cz0..=cz1).flat_map(|cz| (cx0..=cx1).map(move |cx| (cx as i32, cz as i32))).collect();
    use rayon::prelude::*;
    let sums: Vec<Option<Arc<ChunkSummary>>> = coords
        .par_iter()
        .map(|&(cx, cz)| {
            if let Some(ex) = &src.exact {
                if let Some(s) = ex.summary(cx, cz) {
                    return Some(s);
                }
            }
            if exact_only {
                return None;
            }
            Some(src.summaries.get_or_generate(&*src.generator, cx, cz, GenLevel::Surface))
        })
        .collect();
    let mut data = vec![[0u16; 4]; TILE_TEXELS];
    let mut color = vec![[0u8; 4]; TILE_TEXELS];
    for j in 0..n {
        for i in 0..n {
            let x = x0 + i * s;
            let z = z0 + j * s;
            let ci = ((z.div_euclid(16) - cz0) as usize) * cw + (x.div_euclid(16) - cx0) as usize;
            let idx = (j * n + i) as usize;
            let Some(sum) = &sums[ci] else { continue };
            let c = sum.column(x.rem_euclid(16) as usize, z.rem_euclid(16) as usize);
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

fn exact_tile(src: &Source, key: TileKey) -> Option<TileData> {
    let ex = src.exact.as_ref()?;
    let (ox, oz) = key.origin();
    let span = key.span();
    let (cx0, cz0) = (ox.div_euclid(16) as i32, oz.div_euclid(16) as i32);
    let (cx1, cz1) = ((ox + span - 1).div_euclid(16) as i32, (oz + span - 1).div_euclid(16) as i32);
    // Only produce the tile once every chunk exists; otherwise ask for them.
    let mut missing = false;
    for cz in cz0..=cz1 {
        for cx in cx0..=cx1 {
            if ex.summary(cx, cz).is_none() {
                missing = true;
                break;
            }
        }
        if missing {
            break;
        }
    }
    if missing {
        ex.request(cx0, cz0, cx1, cz1);
        return None;
    }
    Some(terrain_tile(src, key, false))
}

/// Snowy flags per interned biome id (for the natural palette).
pub fn snowy_table() -> Vec<bool> {
    (0..biome::count()).map(|i| crate::colors::is_snowy(biome::name(BiomeId(i as u16)))).collect()
}
