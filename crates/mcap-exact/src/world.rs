//! Reading the server's region files while it is running.

use mcap_anvil::Region;
use mcap_core::{ChunkColumn, GenLevel};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime};

pub const OVERWORLD: &str = "minecraft:overworld";

/// Region directory of a dimension, for both the 1.21.x layout (`region/`, `DIM-1/`, `DIM1/`,
/// `dimensions/<ns>/<path>/`) and the 26.x layout (`dimensions/<ns>/<path>/region/`).
pub fn region_dir(world: &Path, dim: &str) -> Option<PathBuf> {
    let (ns, path) = dim.split_once(':').unwrap_or(("minecraft", dim));
    let modern = world.join("dimensions").join(ns).join(path).join("region");
    let legacy = match (ns, path) {
        ("minecraft", "overworld") => world.join("region"),
        ("minecraft", "the_nether") => world.join("DIM-1").join("region"),
        ("minecraft", "the_end") => world.join("DIM1").join("region"),
        _ => modern.clone(),
    };
    let cands = [modern, legacy];
    // Prefer a layout that already has region files, then any existing dir.
    for c in &cands {
        if std::fs::read_dir(c).map(|mut r| r.any(|e| e.is_ok_and(|e| e.path().extension().is_some_and(|x| x == "mca")))).unwrap_or(false) {
            return Some(c.clone());
        }
    }
    cands.into_iter().find(|c| c.is_dir())
}

struct Cached {
    mtime: Option<SystemTime>,
    len: u64,
    region: Arc<Region>,
}

pub struct WorldReader {
    pub world: PathBuf,
    cache: Mutex<HashMap<(String, i32, i32), Cached>>,
}

impl WorldReader {
    pub fn new(world: PathBuf) -> Self {
        WorldReader { world, cache: Mutex::new(HashMap::new()) }
    }

    fn region(&self, dim: &str, rx: i32, rz: i32, force: bool) -> Option<Arc<Region>> {
        let dir = region_dir(&self.world, dim)?;
        let path = dir.join(format!("r.{rx}.{rz}.mca"));
        let meta = std::fs::metadata(&path).ok()?;
        let (mtime, len) = (meta.modified().ok(), meta.len());
        let mut c = self.cache.lock().unwrap();
        if !force {
            if let Some(e) = c.get(&(dim.to_string(), rx, rz)) {
                if e.mtime == mtime && e.len == len {
                    return Some(e.region.clone());
                }
            }
        }
        let r = Arc::new(Region::open(&path).ok()?);
        if c.len() >= 24 {
            c.clear();
        }
        c.insert((dim.to_string(), rx, rz), Cached { mtime, len, region: r.clone() });
        Some(r)
    }

    /// Generation status string of a chunk on disk (`minecraft:full`, ...), retrying on torn reads.
    pub fn status(&self, cx: i32, cz: i32) -> Option<String> {
        self.status_in(OVERWORLD, cx, cz)
    }

    pub fn status_in(&self, dim: &str, cx: i32, cz: i32) -> Option<String> {
        self.with_chunk(dim, cx, cz, |r, lx, lz| {
            let t = r.chunk_nbt(lx, lz)?;
            Ok(t.and_then(|t| {
                let root = t.get("Level").unwrap_or(&t);
                root.get("Status").or_else(|| root.get("status")).and_then(|s| s.as_str()).map(|s| s.to_string())
            }))
        })
        .flatten()
    }

    pub fn is_full(&self, cx: i32, cz: i32) -> bool {
        self.is_full_in(OVERWORLD, cx, cz)
    }

    pub fn is_full_in(&self, dim: &str, cx: i32, cz: i32) -> bool {
        self.status_in(dim, cx, cz).is_some_and(|s| s.trim_start_matches("minecraft:") == "full")
    }

    /// Decode a chunk (any status present on disk).
    pub fn read_chunk(&self, cx: i32, cz: i32) -> Option<ChunkColumn> {
        self.read_chunk_in(OVERWORLD, cx, cz)
    }

    pub fn read_chunk_in(&self, dim: &str, cx: i32, cz: i32) -> Option<ChunkColumn> {
        self.with_chunk(dim, cx, cz, |r, lx, lz| Ok(r.read_chunk(lx, lz)?.map(|(c, _)| c))).flatten()
    }

    /// Decode a chunk only if it is fully generated.
    pub fn read_full_chunk(&self, cx: i32, cz: i32) -> Option<ChunkColumn> {
        self.read_full_chunk_in(OVERWORLD, cx, cz)
    }

    pub fn read_full_chunk_in(&self, dim: &str, cx: i32, cz: i32) -> Option<ChunkColumn> {
        self.read_chunk_in(dim, cx, cz).filter(|c| c.level == GenLevel::Full)
    }

    fn with_chunk<T>(&self, dim: &str, cx: i32, cz: i32, f: impl Fn(&Region, u32, u32) -> anyhow::Result<T>) -> Option<T> {
        let (rx, rz) = (cx.div_euclid(32), cz.div_euclid(32));
        let (lx, lz) = (cx.rem_euclid(32) as u32, cz.rem_euclid(32) as u32);
        for attempt in 0..6 {
            let r = self.region(dim, rx, rz, attempt > 0)?;
            match f(&r, lx, lz) {
                Ok(v) => return Some(v),
                Err(_) => std::thread::sleep(Duration::from_millis(30 * (attempt + 1))),
            }
        }
        None
    }
}
