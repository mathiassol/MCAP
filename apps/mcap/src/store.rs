//! Persistent on-disk cache of everything generated for a world, so nothing is ever generated
//! twice: map tiles per quality level and exact (real game) chunk summaries.
//!
//! Layout: `%LOCALAPPDATA%\MCAP\worlds\<world key>\<dimension>\`
//!   `tiles\<quality>\<lod>\<tx>_<tz>.t`   LZ4, biome ids stored by name
//!   `exact\r.<rx>.<rz>.e`                summaries of real-game chunks, 32x32 per file

use crate::summary::{ChunkSummary, ColumnSummary};
use crate::tiles::{Quality, TileKey};
use mcap_core::{BiomeId, BlockId, biome, block};
use mcap_render::map::{TILE_TEXELS, TileData};
use parking_lot::Mutex;
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;

/// Bump when generation output changes so stale caches are ignored.
pub const CACHE_VERSION: u32 = 2;

pub fn worlds_root() -> PathBuf {
    let base = std::env::var_os("LOCALAPPDATA").map(PathBuf::from).unwrap_or_else(std::env::temp_dir);
    base.join("MCAP").join("worlds")
}

/// Stable key for a world: profile, saved world, seed and the exact datapack layers.
pub fn world_key(parts: &[&str]) -> String {
    use sha2::{Digest, Sha256};
    let mut h = Sha256::new();
    h.update(CACHE_VERSION.to_le_bytes());
    for p in parts {
        h.update(p.as_bytes());
        h.update([0u8]);
    }
    h.finalize().iter().take(10).map(|b| format!("{b:02x}")).collect()
}

fn sanitize(dim: &str) -> String {
    dim.chars().map(|c| if c.is_ascii_alphanumeric() || c == '_' || c == '-' { c } else { '.' }).collect()
}

fn write_atomic(path: &Path, bytes: &[u8]) {
    if let Some(d) = path.parent() {
        let _ = std::fs::create_dir_all(d);
    }
    let tmp = path.with_extension(format!("tmp{}", std::process::id()));
    if std::fs::write(&tmp, bytes).is_ok() {
        let _ = std::fs::rename(&tmp, path);
    }
}

struct Writer(Vec<u8>);
impl Writer {
    fn u8(&mut self, v: u8) {
        self.0.push(v);
    }
    fn u16(&mut self, v: u16) {
        self.0.extend_from_slice(&v.to_le_bytes());
    }
    fn i16(&mut self, v: i16) {
        self.0.extend_from_slice(&v.to_le_bytes());
    }
    fn str(&mut self, s: &str) {
        self.u16(s.len() as u16);
        self.0.extend_from_slice(s.as_bytes());
    }
}

struct Reader<'a>(&'a [u8], usize);
impl<'a> Reader<'a> {
    fn take(&mut self, n: usize) -> Option<&'a [u8]> {
        let s = self.0.get(self.1..self.1 + n)?;
        self.1 += n;
        Some(s)
    }
    fn u8(&mut self) -> Option<u8> {
        Some(self.take(1)?[0])
    }
    fn u16(&mut self) -> Option<u16> {
        Some(u16::from_le_bytes(self.take(2)?.try_into().ok()?))
    }
    fn i16(&mut self) -> Option<i16> {
        Some(i16::from_le_bytes(self.take(2)?.try_into().ok()?))
    }
    fn str(&mut self) -> Option<&'a str> {
        let n = self.u16()? as usize;
        std::str::from_utf8(self.take(n)?).ok()
    }
}

/// Interning table used while encoding.
#[derive(Default)]
struct Names {
    list: Vec<&'static str>,
    map: HashMap<&'static str, u16>,
}
impl Names {
    fn idx(&mut self, n: &'static str) -> u16 {
        if let Some(&i) = self.map.get(n) {
            return i;
        }
        let i = self.list.len() as u16;
        self.list.push(n);
        self.map.insert(n, i);
        i
    }
}

pub struct WorldStore {
    dir: PathBuf,
    pub exact: ExactStore,
}

impl WorldStore {
    pub fn open(world_key: &str, dim: &str) -> Arc<WorldStore> {
        let dir = worlds_root().join(world_key).join(sanitize(dim));
        let exact = ExactStore { dir: dir.join("exact"), regions: Mutex::new(HashMap::new()) };
        Arc::new(WorldStore { dir, exact })
    }

    fn tile_path(&self, q: Quality, k: TileKey) -> PathBuf {
        self.dir.join("tiles").join(format!("{q:?}").to_lowercase()).join(k.lod.to_string()).join(format!("{}_{}.t", k.tx, k.tz))
    }

    pub fn has_tile(&self, q: Quality, k: TileKey) -> bool {
        self.tile_path(q, k).exists()
    }

    pub fn delete_tile(&self, q: Quality, k: TileKey) {
        let _ = std::fs::remove_file(self.tile_path(q, k));
    }

    pub fn save_tile(&self, q: Quality, k: TileKey, t: &TileData) {
        let mut names = Names::default();
        let mut w = Writer(Vec::with_capacity(TILE_TEXELS * 12));
        let idx: Vec<u16> = t.data.iter().map(|d| names.idx(biome::name(BiomeId(d[0])))).collect();
        w.u8(1);
        w.u8(t.color.is_some() as u8);
        w.u16(names.list.len() as u16);
        for n in &names.list {
            w.str(n);
        }
        for (d, i) in t.data.iter().zip(&idx) {
            w.u16(*i);
            w.u16(d[1]);
            w.u16(d[2]);
            w.u16(d[3]);
        }
        if let Some(c) = &t.color {
            for px in c {
                w.0.extend_from_slice(px);
            }
        }
        write_atomic(&self.tile_path(q, k), &lz4_flex::compress_prepend_size(&w.0));
    }

    pub fn load_tile(&self, q: Quality, k: TileKey) -> Option<TileData> {
        let raw = std::fs::read(self.tile_path(q, k)).ok()?;
        let b = lz4_flex::decompress_size_prepended(&raw).ok()?;
        let mut r = Reader(&b, 0);
        if r.u8()? != 1 {
            return None;
        }
        let has_color = r.u8()? != 0;
        let n = r.u16()? as usize;
        let pal: Vec<BiomeId> = (0..n).map(|_| r.str().map(biome::id)).collect::<Option<_>>()?;
        let mut data = Vec::with_capacity(TILE_TEXELS);
        for _ in 0..TILE_TEXELS {
            let b = *pal.get(r.u16()? as usize)?;
            data.push([b.0, r.u16()?, r.u16()?, r.u16()?]);
        }
        let color = if has_color {
            let px = r.take(TILE_TEXELS * 4)?;
            Some(px.chunks_exact(4).map(|c| [c[0], c[1], c[2], c[3]]).collect())
        } else {
            None
        };
        Some(TileData { data, color })
    }
}

#[derive(Default)]
struct ExactRegion {
    chunks: HashMap<(u8, u8), Arc<ChunkSummary>>,
}

/// Summaries of real-game chunks; persisted per 32x32-chunk region.
pub struct ExactStore {
    dir: PathBuf,
    regions: Mutex<HashMap<(i32, i32), Arc<Mutex<ExactRegion>>>>,
}

impl ExactStore {
    fn region(&self, rx: i32, rz: i32) -> Arc<Mutex<ExactRegion>> {
        if let Some(r) = self.regions.lock().get(&(rx, rz)) {
            return r.clone();
        }
        let loaded = self.load_region(rx, rz).unwrap_or_default();
        self.regions.lock().entry((rx, rz)).or_insert_with(|| Arc::new(Mutex::new(loaded))).clone()
    }

    fn path(&self, rx: i32, rz: i32) -> PathBuf {
        self.dir.join(format!("r.{rx}.{rz}.e"))
    }

    pub fn get(&self, cx: i32, cz: i32) -> Option<Arc<ChunkSummary>> {
        let r = self.region(cx.div_euclid(32), cz.div_euclid(32));
        let g = r.lock();
        g.chunks.get(&((cx.rem_euclid(32)) as u8, (cz.rem_euclid(32)) as u8)).cloned()
    }

    /// Any exact chunk inside the inclusive chunk rectangle?
    pub fn has_any_in(&self, cx0: i32, cz0: i32, cx1: i32, cz1: i32) -> bool {
        for rz in cz0.div_euclid(32)..=cz1.div_euclid(32) {
            for rx in cx0.div_euclid(32)..=cx1.div_euclid(32) {
                let r = self.region(rx, rz);
                let g = r.lock();
                if g.chunks.keys().any(|&(lx, lz)| {
                    let (x, z) = (rx * 32 + lx as i32, rz * 32 + lz as i32);
                    x >= cx0 && x <= cx1 && z >= cz0 && z <= cz1
                }) {
                    return true;
                }
            }
        }
        false
    }

    /// Insert summaries and persist the touched regions.
    pub fn put_many(&self, items: Vec<((i32, i32), Arc<ChunkSummary>)>) {
        let mut touched = HashSet::new();
        for ((cx, cz), s) in items {
            let (rx, rz) = (cx.div_euclid(32), cz.div_euclid(32));
            self.region(rx, rz).lock().chunks.insert((cx.rem_euclid(32) as u8, cz.rem_euclid(32) as u8), s);
            touched.insert((rx, rz));
        }
        for (rx, rz) in touched {
            let r = self.region(rx, rz);
            let bytes = encode_region(&r.lock());
            write_atomic(&self.path(rx, rz), &bytes);
        }
    }

    fn load_region(&self, rx: i32, rz: i32) -> Option<ExactRegion> {
        let raw = std::fs::read(self.path(rx, rz)).ok()?;
        let b = lz4_flex::decompress_size_prepended(&raw).ok()?;
        let mut r = Reader(&b, 0);
        if r.u8()? != 1 {
            return None;
        }
        let nb = r.u16()? as usize;
        let biomes: Vec<BiomeId> = (0..nb).map(|_| r.str().map(biome::id)).collect::<Option<_>>()?;
        let nk = r.u16()? as usize;
        let blocks: Vec<BlockId> = (0..nk).map(|_| r.str().map(block::id)).collect::<Option<_>>()?;
        let count = r.u16()? as usize;
        let mut out = ExactRegion::default();
        for _ in 0..count {
            let (lx, lz) = (r.u8()?, r.u8()?);
            let mut cols = Box::new([ColumnSummary::default(); 256]);
            for c in cols.iter_mut() {
                c.ground = r.i16()?;
                c.water = r.i16()?;
                c.biome = *biomes.get(r.u16()? as usize)?;
                c.top = *blocks.get(r.u16()? as usize)?;
                let px = r.take(4)?;
                c.color = [px[0], px[1], px[2], px[3]];
            }
            out.chunks.insert((lx, lz), Arc::new(ChunkSummary { cols }));
        }
        Some(out)
    }
}

fn encode_region(r: &ExactRegion) -> Vec<u8> {
    let mut bn = Names::default();
    let mut kn = Names::default();
    let mut body = Writer(Vec::new());
    for (&(lx, lz), s) in &r.chunks {
        body.u8(lx);
        body.u8(lz);
        for c in s.cols.iter() {
            body.i16(c.ground);
            body.i16(c.water);
            body.u16(bn.idx(biome::name(c.biome)));
            body.u16(kn.idx(block::name(c.top)));
            body.0.extend_from_slice(&c.color);
        }
    }
    let mut w = Writer(Vec::with_capacity(body.0.len() + 4096));
    w.u8(1);
    w.u16(bn.list.len() as u16);
    for n in &bn.list {
        w.str(n);
    }
    w.u16(kn.list.len() as u16);
    for n in &kn.list {
        w.str(n);
    }
    w.u16(r.chunks.len() as u16);
    w.0.extend_from_slice(&body.0);
    lz4_flex::compress_prepend_size(&w.0)
}
