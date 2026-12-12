//! GDLauncher (best effort).
//!
//! * GDLauncher (Carbon, 2.x): `%APPDATA%\gdlauncher_carbon\data\instances\<inst>\instance.json`,
//!   game dir `<inst>\instance`. Version under `game_configuration.version` with a `release`
//!   string and `modloaders: [{ type_, version }]`.
//! * GDLauncher Classic: `%APPDATA%\gdlauncher_next\instances\<inst>\config.json` with
//!   `loader: { loaderType, mcVersion, loaderVersion }`.

use super::existing;
use crate::util::{appdata, env_dir, json_time_ms, read_json};
use crate::{Launcher, Loader, ProfileStub};
use serde_json::Value;
use std::path::{Path, PathBuf};

pub fn roots() -> Vec<PathBuf> {
    existing([
        env_dir("MCAP_GDLAUNCHER_DIR"),
        appdata().map(|a| a.join("gdlauncher_carbon").join("data").join("instances")),
        appdata().map(|a| a.join("gdlauncher_next").join("instances")),
    ])
}

pub fn discover() -> Vec<ProfileStub> {
    roots().iter().flat_map(|r| discover_root(r)).collect()
}

/// Depth-first search for the first value under `key`.
fn find<'a>(v: &'a Value, key: &str) -> Option<&'a Value> {
    match v {
        Value::Object(m) => m.get(key).or_else(|| m.values().find_map(|x| find(x, key))),
        Value::Array(a) => a.iter().find_map(|x| find(x, key)),
        _ => None,
    }
}

pub fn parse_carbon(dir: &Path, j: &Value) -> ProfileStub {
    let ver = j.pointer("/game_configuration/version").unwrap_or(j);
    let mc = find(ver, "release").and_then(Value::as_str).unwrap_or("").to_string();
    let ml = find(ver, "modloaders").and_then(Value::as_array).and_then(|a| a.first());
    let loader = ml
        .and_then(|m| m.get("type_").or_else(|| m.get("type")))
        .and_then(Value::as_str)
        .and_then(Loader::parse)
        .unwrap_or(Loader::Vanilla);
    let lv = ml.and_then(|m| m.get("version")).and_then(Value::as_str).map(str::to_string);
    let game_dir = dir.join("instance");
    let icon = j.get("icon").and_then(Value::as_str).map(|i| dir.join(i)).filter(|p| p.is_file());
    ProfileStub {
        id: format!("gdlauncher:{}", dir.display()),
        name: j.get("name").and_then(Value::as_str).map(str::to_string).unwrap_or_else(|| dir.file_name().unwrap_or_default().to_string_lossy().into_owned()),
        launcher: Launcher::GDLauncher,
        game_dir: if game_dir.is_dir() { game_dir } else { dir.to_path_buf() },
        mc_version: mc,
        loader,
        loader_version: lv,
        icon,
        last_played: j.get("last_played").or_else(|| j.get("lastPlayed")).and_then(json_time_ms),
    }
}

pub fn parse_classic(dir: &Path, j: &Value) -> ProfileStub {
    let l = j.get("loader").unwrap_or(&Value::Null);
    let s = |k: &str| l.get(k).and_then(Value::as_str).filter(|s| !s.is_empty()).map(str::to_string);
    let loader = s("loaderType").and_then(|t| Loader::parse(&t)).unwrap_or(Loader::Vanilla);
    ProfileStub {
        id: format!("gdlauncher:{}", dir.display()),
        name: dir.file_name().unwrap_or_default().to_string_lossy().into_owned(),
        launcher: Launcher::GDLauncher,
        game_dir: dir.to_path_buf(),
        mc_version: s("mcVersion").unwrap_or_default(),
        loader,
        loader_version: if loader == Loader::Vanilla { None } else { s("loaderVersion") },
        icon: j.get("background").and_then(Value::as_str).map(|i| dir.join(i)).filter(|p| p.is_file()),
        last_played: j.get("lastPlayed").and_then(json_time_ms),
    }
}

pub fn discover_root(root: &Path) -> Vec<ProfileStub> {
    let Ok(rd) = std::fs::read_dir(root) else { return Vec::new() };
    rd.flatten()
        .filter_map(|e| {
            let dir = e.path();
            if let Some(j) = read_json(&dir.join("instance.json")) {
                return Some(parse_carbon(&dir, &j));
            }
            read_json(&dir.join("config.json")).filter(|j| j.get("loader").is_some()).map(|j| parse_classic(&dir, &j))
        })
        .collect()
}
