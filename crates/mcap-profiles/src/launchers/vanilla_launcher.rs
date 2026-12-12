//! Official Minecraft Launcher (`launcher_profiles.json`), incl. the Microsoft Store build.

use super::{existing, loader_from_version_json, parse_version_id};
use crate::util::{appdata, env_dir, json_time_ms, local_appdata, read_json};
use crate::{Launcher, Loader, ProfileStub};
use serde_json::Value;
use std::path::{Path, PathBuf};

pub const MS_STORE_PACKAGE: &str = "Microsoft.4297127D64EC6_8wekyb3d8bbwe";

pub fn roots() -> Vec<PathBuf> {
    existing([
        env_dir("MCAP_MINECRAFT_DIR"),
        appdata().map(|a| a.join(".minecraft")),
        local_appdata().map(|l| l.join("Packages").join(MS_STORE_PACKAGE).join("LocalCache").join("Roaming").join(".minecraft")),
    ])
}

pub fn discover() -> Vec<ProfileStub> {
    roots().iter().flat_map(|r| discover_root(r)).collect()
}

/// Resolve `latest-release` / `latest-snapshot` using locally installed version jsons.
fn latest_local(root: &Path, snapshot: bool) -> Option<String> {
    let want = if snapshot { "snapshot" } else { "release" };
    // A cached manifest, if any launcher left one.
    for f in ["versions/version_manifest_v2.json", "versions/version_manifest.json"] {
        if let Some(v) = read_json(&root.join(f)) {
            if let Some(id) = v.pointer(&format!("/latest/{want}")).and_then(Value::as_str) {
                return Some(id.to_string());
            }
        }
    }
    let rd = std::fs::read_dir(root.join("versions")).ok()?;
    let mut best: Option<(String, String)> = None;
    for e in rd.flatten() {
        let id = e.file_name().to_string_lossy().into_owned();
        let Some(v) = read_json(&e.path().join(format!("{id}.json"))) else { continue };
        if v.get("inheritsFrom").is_some() || v.get("type").and_then(Value::as_str) != Some(want) {
            continue;
        }
        let t = v.get("releaseTime").and_then(Value::as_str).unwrap_or("").to_string();
        if best.as_ref().is_none_or(|(bt, _)| t > *bt) {
            best = Some((t, id));
        }
    }
    best.map(|(_, id)| id)
}

/// `(mc_version, loader, loader_version)` for a version id installed under `root/versions`.
pub fn resolve_version(root: &Path, id: &str) -> (String, Loader, Option<String>) {
    let (mut mc, mut loader, mut lv) = parse_version_id(id);
    if let Some(v) = read_json(&root.join("versions").join(id).join(format!("{id}.json"))) {
        if let Some(parent) = v.get("inheritsFrom").and_then(Value::as_str) {
            mc = parent.to_string();
        } else if loader == Loader::Vanilla {
            mc = v.get("id").and_then(Value::as_str).unwrap_or(id).to_string();
        }
        if let Some((l, ver)) = loader_from_version_json(&v) {
            loader = l;
            lv = Some(ver);
        }
    }
    (mc, loader, lv)
}

pub fn discover_root(root: &Path) -> Vec<ProfileStub> {
    let mut out = Vec::new();
    let ms_store = root.to_string_lossy().contains(MS_STORE_PACKAGE);
    for file in ["launcher_profiles.json", "launcher_profiles_microsoft_store.json"] {
        let Some(j) = read_json(&root.join(file)) else { continue };
        let Some(profiles) = j.get("profiles").and_then(Value::as_object) else { continue };
        for (key, p) in profiles {
            if out.iter().any(|s: &ProfileStub| s.id.ends_with(&format!(":{key}"))) {
                continue;
            }
            let ty = p.get("type").and_then(Value::as_str).unwrap_or("custom");
            let mut vid = p.get("lastVersionId").and_then(Value::as_str).unwrap_or("").to_string();
            if vid.is_empty() || vid == "latest-release" || ty == "latest-release" {
                vid = latest_local(root, false).unwrap_or_else(|| "latest-release".into());
            } else if vid == "latest-snapshot" || ty == "latest-snapshot" {
                vid = latest_local(root, true).unwrap_or_else(|| "latest-snapshot".into());
            }
            let (mc, loader, lv) = resolve_version(root, &vid);
            let name = match p.get("name").and_then(Value::as_str).filter(|s| !s.is_empty()) {
                Some(n) => n.to_string(),
                None => match ty {
                    "latest-release" => "Latest release".into(),
                    "latest-snapshot" => "Latest snapshot".into(),
                    _ => vid.clone(),
                },
            };
            let game_dir = p
                .get("gameDir")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
                .map(|g| {
                    let g = PathBuf::from(g);
                    if g.is_absolute() { g } else { root.join(g) }
                })
                .unwrap_or_else(|| root.to_path_buf());
            out.push(ProfileStub {
                id: format!("{}:{}:{key}", if ms_store { "msstore" } else { "vanilla" }, root.display()),
                name,
                launcher: Launcher::Vanilla,
                game_dir,
                mc_version: mc,
                loader,
                loader_version: lv,
                // Icons are built-in names or inline base64 PNGs, not files.
                icon: None,
                last_played: p.get("lastUsed").and_then(json_time_ms),
            });
        }
    }
    out
}
