//! CurseForge app: `<root>\Instances\<name>\minecraftinstance.json`.
//!
//! Relevant fields: `name`, `gameVersion`, `baseModLoader { name: "neoforge-21.1.268" |
//! "forge-47.2.0" | "fabric-0.16.5-1.21.1", forgeVersion, minecraftVersion, type }`,
//! `lastPlayed` (ISO-8601), `installPath`, `profileImagePath`, `guid`.

use super::existing;
use crate::util::{env_dir, home, json_time_ms, read_json};
use crate::{Launcher, Loader, ProfileStub};
use serde_json::Value;
use std::path::{Path, PathBuf};

/// Instance folders (the `Instances` directories).
pub fn roots() -> Vec<PathBuf> {
    existing([
        env_dir("MCAP_CURSEFORGE_INSTANCES"),
        home().map(|h| h.join("curseforge").join("minecraft").join("Instances")),
        home().map(|h| h.join("Documents").join("Curse").join("Minecraft").join("Instances")),
        home().map(|h| h.join("Twitch").join("Minecraft").join("Instances")),
    ])
}

/// CurseForge's shared install dir (holds `versions/<mc>/<mc>.jar`).
pub fn install_dirs() -> Vec<PathBuf> {
    roots().iter().filter_map(|r| r.parent().map(|p| p.join("Install"))).filter(|p| p.is_dir()).collect()
}

pub fn discover() -> Vec<ProfileStub> {
    roots().iter().flat_map(|r| discover_root(r)).collect()
}

/// Parse `baseModLoader` into `(loader, loader_version)`.
pub fn parse_base_loader(b: &Value) -> (Loader, Option<String>) {
    let name = b.get("name").and_then(Value::as_str).unwrap_or("");
    let (prefix, rest) = name.split_once('-').unwrap_or((name, ""));
    let by_type = match b.get("type").and_then(Value::as_i64) {
        Some(1) => Some(Loader::Forge),
        Some(4) => Some(Loader::Fabric),
        Some(5) => Some(Loader::Quilt),
        Some(6) => Some(Loader::NeoForge),
        _ => None,
    };
    let loader = Loader::parse(prefix).filter(|l| *l != Loader::Vanilla).or(by_type).unwrap_or(Loader::Vanilla);
    let mut lv = match loader {
        // fabric-<loader>-<mc>
        Loader::Fabric | Loader::Quilt => rest.rsplit_once('-').map(|(l, _)| l.to_string()).or(Some(rest.to_string())),
        Loader::Vanilla => None,
        _ => Some(rest.to_string()),
    };
    if let Some(fv) = b.get("forgeVersion").and_then(Value::as_str).filter(|s| !s.is_empty()) {
        if matches!(loader, Loader::Forge | Loader::NeoForge) || lv.as_deref().is_none_or(str::is_empty) {
            lv = Some(fv.to_string());
        }
    }
    (loader, lv.filter(|s| !s.is_empty()))
}

pub fn discover_root(root: &Path) -> Vec<ProfileStub> {
    let Ok(rd) = std::fs::read_dir(root) else { return Vec::new() };
    let mut out = Vec::new();
    for e in rd.flatten() {
        let dir = e.path();
        let Some(j) = read_json(&dir.join("minecraftinstance.json")) else { continue };
        let s = |k: &str| j.get(k).and_then(Value::as_str).filter(|s| !s.is_empty()).map(str::to_string);
        let (loader, lv) = j.get("baseModLoader").map(parse_base_loader).unwrap_or((Loader::Vanilla, None));
        let mc = s("gameVersion")
            .or_else(|| j.pointer("/baseModLoader/minecraftVersion").and_then(Value::as_str).map(str::to_string))
            .unwrap_or_default();
        let game_dir = s("installPath").map(PathBuf::from).filter(|p| p.is_dir()).unwrap_or_else(|| dir.clone());
        let icon = s("profileImagePath").map(PathBuf::from).filter(|p| p.is_file());
        out.push(ProfileStub {
            id: format!("curseforge:{}", s("guid").unwrap_or_else(|| dir.display().to_string())),
            name: s("name").unwrap_or_else(|| e.file_name().to_string_lossy().into_owned()),
            launcher: Launcher::CurseForge,
            game_dir,
            mc_version: mc,
            loader,
            loader_version: lv,
            icon,
            last_played: j.get("lastPlayed").and_then(json_time_ms).filter(|t| *t > 0),
        });
    }
    out
}
