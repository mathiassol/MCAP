//! Singleplayer world discovery (`saves/*/level.dat`).

use crate::WorldInfo;
use crate::util::list_packs;
use anyhow::{Context, Result};
use mcap_anvil::nbt::{self, Tag};
use rayon::prelude::*;
use std::io::Read;
use std::path::Path;

fn read_gz_nbt(path: &Path) -> Result<Tag> {
    let raw = std::fs::read(path).with_context(|| format!("read {}", path.display()))?;
    let bytes = if raw.starts_with(&[0x1f, 0x8b]) {
        let mut out = Vec::with_capacity(raw.len() * 4);
        flate2::read::GzDecoder::new(&raw[..]).read_to_end(&mut out)?;
        out
    } else if raw.first() == Some(&0x78) {
        let mut out = Vec::new();
        flate2::read::ZlibDecoder::new(&raw[..]).read_to_end(&mut out)?;
        out
    } else {
        raw
    };
    nbt::parse(&bytes)
}

fn str_list(t: Option<&Tag>) -> Vec<String> {
    t.and_then(Tag::as_list)
        .map(|l| l.iter().filter_map(|x| x.as_str().map(str::to_string)).collect())
        .unwrap_or_default()
}

/// Read one world folder. Returns `None` if there is no readable `level.dat`.
pub fn read_world(dir: &Path) -> Option<WorldInfo> {
    let root = read_gz_nbt(&dir.join("level.dat")).or_else(|_| read_gz_nbt(&dir.join("level.dat_old"))).ok()?;
    let data = root.get("Data").unwrap_or(&root);
    let folder = dir.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    let name = data.get("LevelName").and_then(Tag::as_str).filter(|s| !s.trim().is_empty()).map(str::to_string).unwrap_or(folder);

    // 1.16+: Data.WorldGenSettings.seed; <1.16: Data.RandomSeed;
    // 26.x: data/minecraft/world_gen_settings.dat → data.seed.
    let mut seed = data
        .get("WorldGenSettings")
        .and_then(|w| w.get("seed"))
        .and_then(Tag::as_i64)
        .or_else(|| data.get("RandomSeed").and_then(Tag::as_i64));
    if seed.is_none() {
        for f in ["data/minecraft/world_gen_settings.dat", "data/world_gen_settings.dat"] {
            if let Ok(t) = read_gz_nbt(&dir.join(f)) {
                let d = t.get("data").unwrap_or(&t);
                seed = d.get("seed").and_then(Tag::as_i64).or_else(|| d.get("WorldGenSettings").and_then(|w| w.get("seed")).and_then(Tag::as_i64));
                if seed.is_some() {
                    break;
                }
            }
        }
    }
    let packs = data.get("DataPacks");
    Some(WorldInfo {
        name,
        dir: dir.to_path_buf(),
        seed,
        last_played: data.get("LastPlayed").and_then(Tag::as_i64).filter(|v| *v > 0),
        datapacks: list_packs(&dir.join("datapacks")),
        enabled_packs: str_list(packs.and_then(|p| p.get("Enabled"))),
        disabled_packs: str_list(packs.and_then(|p| p.get("Disabled"))),
        data_version: data.get("DataVersion").and_then(Tag::as_i64).map(|v| v as i32),
        version_name: data.get("Version").and_then(|v| v.get("Name")).and_then(Tag::as_str).map(str::to_string),
    })
}

/// All worlds in a `saves/` folder, newest first.
pub fn scan_worlds(saves: &Path) -> Vec<WorldInfo> {
    let Ok(rd) = std::fs::read_dir(saves) else { return Vec::new() };
    let dirs: Vec<_> = rd.flatten().map(|e| e.path()).filter(|p| p.join("level.dat").is_file()).collect();
    let mut v: Vec<WorldInfo> = dirs.par_iter().filter_map(|d| read_world(d)).collect();
    v.sort_by(|a, b| b.last_played.unwrap_or(0).cmp(&a.last_played.unwrap_or(0)).then(a.name.cmp(&b.name)));
    v
}
