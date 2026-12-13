//! Reader for Minecraft Anvil region files (`r.X.Z.mca`), 1.18+ chunk format.

pub mod nbt;

use anyhow::{Context, Result, bail};
use mcap_core::{BiomeId, BlockId, ChunkColumn, GenLevel, Section, biome, block};
use nbt::Tag;
use std::io::Read;
use std::path::{Path, PathBuf};

/// A region file loaded into memory.
pub struct Region {
    data: Vec<u8>,
    path: PathBuf,
}

impl Region {
    pub fn open(path: &Path) -> Result<Region> {
        let data = std::fs::read(path).with_context(|| format!("read {}", path.display()))?;
        Ok(Region { data, path: path.to_path_buf() })
    }

    /// Chunk-local coordinates (0..32) that are present in this region.
    pub fn present(&self) -> Vec<(u32, u32)> {
        let mut v = Vec::new();
        if self.data.len() < 8192 {
            return v;
        }
        for i in 0..1024u32 {
            let o = &self.data[(i * 4) as usize..(i * 4 + 4) as usize];
            if o != [0, 0, 0, 0] {
                v.push((i % 32, i / 32));
            }
        }
        v
    }

    /// Raw decompressed NBT bytes of a chunk, or None if absent.
    pub fn chunk_nbt_bytes(&self, lx: u32, lz: u32) -> Result<Option<Vec<u8>>> {
        let i = ((lz & 31) * 32 + (lx & 31)) as usize * 4;
        if self.data.len() < 8192 {
            return Ok(None);
        }
        let off = u32::from_be_bytes([0, self.data[i], self.data[i + 1], self.data[i + 2]]) as usize * 4096;
        if off == 0 {
            return Ok(None);
        }
        if off + 5 > self.data.len() {
            bail!("chunk offset out of range in {}", self.path.display());
        }
        let len = u32::from_be_bytes(self.data[off..off + 4].try_into()?) as usize;
        let kind = self.data[off + 4];
        if kind & 0x80 != 0 {
            // External .mcc file
            let p = self.path.with_file_name(format!(
                "c.{}.{}.mcc",
                region_xz(&self.path).0 * 32 + lx as i32,
                region_xz(&self.path).1 * 32 + lz as i32
            ));
            let raw = std::fs::read(p)?;
            return decompress(kind & 0x7f, &raw).map(Some);
        }
        let end = (off + 4 + len).min(self.data.len());
        decompress(kind, &self.data[off + 5..end]).map(Some)
    }

    pub fn chunk_nbt(&self, lx: u32, lz: u32) -> Result<Option<Tag>> {
        match self.chunk_nbt_bytes(lx, lz)? {
            Some(b) => Ok(Some(nbt::parse(&b)?)),
            None => Ok(None),
        }
    }

    /// Decode a chunk into a [`ChunkColumn`]. Returns `(column, status)`.
    pub fn read_chunk(&self, lx: u32, lz: u32) -> Result<Option<(ChunkColumn, String)>> {
        match self.chunk_nbt(lx, lz)? {
            Some(t) => decode_chunk(&t).map(Some),
            None => Ok(None),
        }
    }
}

fn region_xz(p: &Path) -> (i32, i32) {
    let n = p.file_name().and_then(|s| s.to_str()).unwrap_or("");
    let parts: Vec<&str> = n.split('.').collect();
    if parts.len() >= 3 {
        (parts[1].parse().unwrap_or(0), parts[2].parse().unwrap_or(0))
    } else {
        (0, 0)
    }
}

fn decompress(kind: u8, raw: &[u8]) -> Result<Vec<u8>> {
    let mut out = Vec::new();
    match kind {
        1 => {
            flate2::read::GzDecoder::new(raw).read_to_end(&mut out)?;
        }
        2 => {
            flate2::read::ZlibDecoder::new(raw).read_to_end(&mut out)?;
        }
        3 => out.extend_from_slice(raw),
        4 => out = lz4_flex::block::decompress_size_prepended(raw).or_else(|_| lz4_java_block(raw))?,
        k => bail!("unsupported chunk compression {k}"),
    }
    Ok(out)
}

/// LZ4 as written by Minecraft (lz4-java `LZ4BlockOutputStream` framing).
fn lz4_java_block(raw: &[u8]) -> Result<Vec<u8>> {
    let mut out = Vec::new();
    let mut p = 0usize;
    while p + 21 <= raw.len() {
        if &raw[p..p + 8] != b"LZ4Block" {
            bail!("bad lz4 block magic");
        }
        let token = raw[p + 8];
        let clen = u32::from_le_bytes(raw[p + 9..p + 13].try_into()?) as usize;
        let dlen = u32::from_le_bytes(raw[p + 13..p + 17].try_into()?) as usize;
        p += 21;
        if dlen == 0 {
            break;
        }
        let data = &raw[p..p + clen];
        if token & 0xF0 == 0x10 {
            out.extend_from_slice(data);
        } else {
            out.extend_from_slice(&lz4_flex::block::decompress(data, dlen)?);
        }
        p += clen;
    }
    Ok(out)
}

fn status_level(s: &str) -> GenLevel {
    let s = s.trim_start_matches("minecraft:");
    match s {
        "empty" | "structure_starts" | "structure_references" | "biomes" | "noise_biomes" => GenLevel::Biomes,
        "noise" | "terrain" => GenLevel::Noise,
        "surface" => GenLevel::Surface,
        _ => GenLevel::Full, // carvers, features, initialize_light, light, spawn, full
    }
}

/// Canonical state string from a palette entry: `{Name, Properties}` (1.18–1.21),
/// a plain string, `{id, properties}` or `{"": ...}` (26.x).
pub fn palette_state(e: &Tag) -> BlockId {
    if let Tag::String(s) = e {
        return block::id(s);
    }
    if let Some(s) = e.get("").and_then(Tag::as_str) {
        return block::id(s);
    }
    let name = e.get("Name").or_else(|| e.get("id")).and_then(Tag::as_str).unwrap_or("minecraft:air");
    match e.get("Properties").or_else(|| e.get("properties")).and_then(Tag::as_compound) {
        Some(props) if !props.is_empty() => {
            let p: Vec<(&str, &str)> = props.iter().map(|(k, v)| (k.as_str(), v.as_str().unwrap_or(""))).collect();
            block::id(&block::state_string(name, &p))
        }
        _ => block::id(name),
    }
}

/// Unpack a 1.16+ packed long array (entries do not straddle longs).
fn unpack(data: &[i64], bits: u32, count: usize, out: &mut Vec<u32>) {
    out.clear();
    if bits == 0 {
        out.resize(count, 0);
        return;
    }
    let per = (64 / bits) as usize;
    let mask = (1u64 << bits) - 1;
    for i in 0..count {
        let l = data.get(i / per).copied().unwrap_or(0) as u64;
        let sh = (i % per) as u32 * bits;
        out.push(((l >> sh) & mask) as u32);
    }
}

/// Infer bits per entry from the packed array length (entries never straddle longs).
fn bits_from_len(len: usize, count: usize) -> Option<u32> {
    if len == 0 {
        return None;
    }
    (1..=32u32).find(|&b| count.div_ceil((64 / b) as usize) == len)
}

fn bits_for(n: usize, min: u32) -> u32 {
    if n <= 1 {
        return 0;
    }
    let b = usize::BITS - (n - 1).leading_zeros();
    b.max(min)
}

/// Decode 1.18+ chunk NBT.
pub fn decode_chunk(root: &Tag) -> Result<(ChunkColumn, String)> {
    // 1.18+ chunks are flat; older had a "Level" wrapper which we don't support.
    let root = root.get("Level").unwrap_or(root);
    let cx = root.get("xPos").and_then(Tag::as_i64).context("xPos")? as i32;
    let cz = root.get("zPos").and_then(Tag::as_i64).context("zPos")? as i32;
    let status = root.get("Status").or_else(|| root.get("status")).and_then(Tag::as_str).unwrap_or("minecraft:full").to_string();
    let sections = root.get("sections").and_then(Tag::as_list).unwrap_or(&[]);
    let mut min_sy = i32::MAX;
    let mut max_sy = i32::MIN;
    for s in sections {
        let y = s.get("Y").and_then(Tag::as_i64).unwrap_or(0) as i32;
        // Lighting-only sections (outside the build height) have no block_states.
        if s.get("block_states").is_some() || s.get("biomes").is_some() {
            min_sy = min_sy.min(y);
            max_sy = max_sy.max(y);
        }
    }
    if min_sy == i32::MAX {
        min_sy = -4;
        max_sy = 19;
    }
    let min_y = min_sy * 16;
    let height = ((max_sy - min_sy + 1) * 16) as u32;
    let mut col = ChunkColumn::new(cx, cz, min_y, height, status_level(&status));
    let mut idx = Vec::with_capacity(4096);
    for s in sections {
        let sy = s.get("Y").and_then(Tag::as_i64).unwrap_or(0) as i32;
        if sy < min_sy || sy > max_sy {
            continue;
        }
        let si = (sy - min_sy) as usize;
        if let Some(bs) = s.get("block_states") {
            let pal: Vec<BlockId> =
                bs.get("palette").and_then(Tag::as_list).unwrap_or(&[]).iter().map(palette_state).collect();
            if pal.len() == 1 {
                col.sections[si] = Section::Uniform(pal[0]);
            } else if pal.len() > 1 {
                let data = bs.get("data").and_then(Tag::as_longs).unwrap_or(&[]);
                unpack(data, bits_from_len(data.len(), 4096).unwrap_or(bits_for(pal.len(), 4)), 4096, &mut idx);
                let mut arr = Box::new([block::AIR; 4096]);
                for (i, &p) in idx.iter().enumerate() {
                    arr[i] = pal.get(p as usize).copied().unwrap_or(block::AIR);
                }
                col.sections[si] = Section::Blocks(arr);
            }
        }
        if let Some(bi) = s.get("biomes") {
            let pal: Vec<BiomeId> = bi
                .get("palette")
                .and_then(Tag::as_list)
                .unwrap_or(&[])
                .iter()
                .map(|t| {
                    let name = match t {
                        Tag::String(s) => s.as_str(),
                        _ => t.get("").or_else(|| t.get("id")).and_then(Tag::as_str).unwrap_or("mcap:unknown"),
                    };
                    biome::id(name)
                })
                .collect();
            if !pal.is_empty() {
                let data = bi.get("data").and_then(Tag::as_longs).unwrap_or(&[]);
                // 1.18–1.21: 64 quart biomes; 26.4+: 4096 per-block biomes.
                let per_block = pal.len() > 1 && data.len() * 64 >= 4096 * bits_for(pal.len(), 1) as usize;
                if per_block {
                    unpack(data, bits_from_len(data.len(), 4096).unwrap_or(bits_for(pal.len(), 1)), 4096, &mut idx);
                    for q in 0..64usize {
                        let (qx, qz, qy) = (q & 3, (q >> 2) & 3, q >> 4);
                        let i = ((qy * 4) << 8) | ((qz * 4) << 4) | (qx * 4);
                        col.biomes[si * 64 + q] = pal.get(idx[i] as usize).copied().unwrap_or_default();
                    }
                } else {
                    unpack(data, bits_from_len(data.len(), 64).unwrap_or(bits_for(pal.len(), 0)), 64, &mut idx);
                    for (i, &p) in idx.iter().enumerate() {
                        col.biomes[si * 64 + i] = pal.get(p as usize).copied().unwrap_or_default();
                    }
                }
            }
        }
    }
    col.recompute_heightmap();
    Ok((col, status))
}

/// Iterate over every chunk in a `region/` directory.
pub fn for_each_chunk(region_dir: &Path, mut f: impl FnMut(ChunkColumn, String)) -> Result<()> {
    for e in std::fs::read_dir(region_dir)? {
        let p = e?.path();
        if p.extension().and_then(|s| s.to_str()) != Some("mca") {
            continue;
        }
        let r = Region::open(&p)?;
        for (lx, lz) in r.present() {
            if let Some((c, s)) = r.read_chunk(lx, lz)? {
                f(c, s);
            }
        }
    }
    Ok(())
}
