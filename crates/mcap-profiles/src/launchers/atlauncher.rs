//! ATLauncher: `<root>\instances\<inst>\instance.json`.
//!
//! `instance.json` is a Minecraft version json (`id` = game version) plus a `launcher` object:
//! `{ name, pack, version, loaderVersion: { type: "Fabric"|"Forge"|"NeoForge"|"Quilt", version }, lastPlayed }`.

use super::existing;
use crate::util::{appdata, env_dir, json_time_ms, local_appdata, read_json};
use crate::{Launcher, Loader, ProfileStub};
use serde_json::Value;
use std::path::{Path, PathBuf};

pub fn roots() -> Vec<PathBuf> {
    existing([
        env_dir("MCAP_ATLAUNCHER_DIR"),
        appdata().map(|a| a.join("ATLauncher")),
        local_appdata().map(|a| a.join("Programs").join("ATLauncher")),
    ])
}

pub fn discover() -> Vec<ProfileStub> {
    roots().iter().flat_map(|r| discover_root(r)).collect()
}

pub fn parse_instance(dir: &Path, j: &Value) -> ProfileStub {
    let l = j.get("launcher").unwrap_or(&Value::Null);
    let s = |v: &Value, k: &str| v.get(k).and_then(Value::as_str).filter(|s| !s.is_empty()).map(str::to_string);
    let lvj = l.get("loaderVersion").unwrap_or(&Value::Null);
    let loader = s(lvj, "type").and_then(|t| Loader::parse(&t)).unwrap_or(Loader::Vanilla);
    let lv = if loader == Loader::Vanilla { None } else { s(lvj, "version") };
    let mc = s(j, "id").or_else(|| s(j, "minecraftVersion")).or_else(|| s(l, "minecraftVersion")).unwrap_or_default();
    ProfileStub {
        id: format!("atlauncher:{}", dir.display()),
        name: s(l, "name").unwrap_or_else(|| dir.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default()),
        launcher: Launcher::ATLauncher,
        game_dir: dir.to_path_buf(),
        mc_version: mc,
        loader,
        loader_version: lv,
        icon: Some(dir.join("instance.png")).filter(|p| p.is_file()),
        last_played: l.get("lastPlayed").and_then(json_time_ms).filter(|t| *t > 0),
    }
}

pub fn discover_root(root: &Path) -> Vec<ProfileStub> {
    let Ok(rd) = std::fs::read_dir(root.join("instances")) else { return Vec::new() };
    rd.flatten()
        .filter_map(|e| {
            let dir = e.path();
            let j = read_json(&dir.join("instance.json"))?;
            Some(parse_instance(&dir, &j))
        })
        .collect()
}
