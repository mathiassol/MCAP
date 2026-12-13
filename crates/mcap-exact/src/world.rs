//! Reading the server's region files while it is running.

use mcap_anvil::Region;
use mcap_core::{ChunkColumn, GenLevel};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime};

/// Overworld region directory for a world, for both 1.21.x (`region/`) and 26.x
/// (`dimensions/minecraft/overworld/region/`) layouts.
pub fn region_dir(world: &Path) -> Option<PathBuf> {
    let cands = [world.join("dimensions").join("minecraft").join("overworld").join("region"), world.join("region")];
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
    cache: Mutex<HashMap<(i32, i32), Cached>>,
}

impl WorldReader {
    pub fn new(world: PathBuf) -> Self {
        WorldReader { world, cache: Mutex::new(HashMap::new()) }
    }

    fn region(&self, rx: i32, rz: i32, force: bool) -> Option<Arc<Region>> {
        let dir = region_dir(&self.world)?;
        let path = dir.join(format!("r.{rx}.{rz}.mca"));
        let meta = std::fs::metadata(&path).ok()?;
        let (mtime, len) = (meta.modified().ok(), meta.len());
        let mut c = self.cache.lock().unwrap();
        if !force {
            if let Some(e) = c.get(&(rx, rz)) {
                if e.mtime == mtime && e.len == len {
                    return Some(e.region.clone());
                }
            }
        }
        let r = Arc::new(Region::open(&path).ok()?);
        if c.len() >= 24 {
            c.clear();
        }
        c.insert((rx, rz), Cached { mtime, len, region: r.clone() });
        Some(r)
    }

    /// Generation status string of a chunk on disk (`minecraft:full`, ...), retrying on torn reads.
    pub fn status(&self, cx: i32, cz: i32) -> Option<String> {
        self.with_chunk(cx, cz, |r, lx, lz| {
            let t = r.chunk_nbt(lx, lz)?;
            Ok(t.and_then(|t| {
                let root = t.get("Level").unwrap_or(&t);
                root.get("Status").and_then(|s| s.as_str()).map(|s| s.to_string())
            }))
        })
        .flatten()
    }

    pub fn is_full(&self, cx: i32, cz: i32) -> bool {
        self.status(cx, cz).is_some_and(|s| s.trim_start_matches("minecraft:") == "full")
    }

    /// Decode a chunk (any status present on disk).
    pub fn read_chunk(&self, cx: i32, cz: i32) -> Option<ChunkColumn> {
        self.with_chunk(cx, cz, |r, lx, lz| Ok(r.read_chunk(lx, lz)?.map(|(c, _)| c))).flatten()
    }

    /// Decode a chunk only if it is fully generated.
    pub fn read_full_chunk(&self, cx: i32, cz: i32) -> Option<ChunkColumn> {
        self.read_chunk(cx, cz).filter(|c| c.level == GenLevel::Full)
    }

    fn with_chunk<T>(&self, cx: i32, cz: i32, f: impl Fn(&Region, u32, u32) -> anyhow::Result<T>) -> Option<T> {
        let (rx, rz) = (cx.div_euclid(32), cz.div_euclid(32));
        let (lx, lz) = (cx.rem_euclid(32) as u32, cz.rem_euclid(32) as u32);
        for attempt in 0..6 {
            let r = self.region(rx, rz, attempt > 0)?;
            match f(&r, lx, lz) {
                Ok(v) => return Some(v),
                Err(_) => std::thread::sleep(Duration::from_millis(30 * (attempt + 1))),
            }
        }
        None
    }
}
