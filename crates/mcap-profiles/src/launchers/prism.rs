//! Prism Launcher / PolyMC / MultiMC: `<root>\<InstanceDir>\<inst>\instance.cfg` + `mmc-pack.json`.

use super::existing;
use crate::util::{appdata, env_dir, home, local_appdata, parse_ini, read_json, to_ms};
use crate::{Launcher, Loader, ProfileStub};
use serde_json::Value;
use std::path::{Path, PathBuf};

/// `(root, launcher)` for every installed MultiMC-family launcher found.
pub fn roots() -> Vec<(PathBuf, Launcher)> {
    let mut out = Vec::new();
    let cands: [(Option<PathBuf>, Launcher); 10] = [
        (env_dir("MCAP_PRISM_DIR"), Launcher::Prism),
        (appdata().map(|a| a.join("PrismLauncher")), Launcher::Prism),
        (local_appdata().map(|a| a.join("Programs").join("PrismLauncher")), Launcher::Prism),
        (home().map(|h| h.join("scoop").join("persist").join("prismlauncher")), Launcher::Prism),
        (appdata().map(|a| a.join("PolyMC")), Launcher::PolyMC),
        (env_dir("MCAP_MULTIMC_DIR"), Launcher::MultiMC),
        (appdata().map(|a| a.join("MultiMC")), Launcher::MultiMC),
        (local_appdata().map(|a| a.join("MultiMC")), Launcher::MultiMC),
        (home().map(|h| h.join("MultiMC")), Launcher::MultiMC),
        (Some(PathBuf::from("C:\\MultiMC")), Launcher::MultiMC),
    ];
    for (p, l) in cands {
        for r in existing([p]) {
            if !out.iter().any(|(o, _): &(PathBuf, Launcher)| crate::util::norm_path(o) == crate::util::norm_path(&r)) {
                out.push((r, l));
            }
        }
    }
    out
}

pub fn discover() -> Vec<ProfileStub> {
    roots().iter().flat_map(|(r, l)| discover_root(r, *l)).collect()
}

fn instances_dir(root: &Path) -> PathBuf {
    for cfg in ["prismlauncher.cfg", "polymc.cfg", "multimc.cfg"] {
        if let Ok(t) = std::fs::read_to_string(root.join(cfg)) {
            if let Some(d) = parse_ini(&t).get("InstanceDir").filter(|s| !s.is_empty()) {
                let p = PathBuf::from(d);
                return if p.is_absolute() { p } else { root.join(p) };
            }
        }
    }
    root.join("instances")
}

/// `(mc_version, loader, loader_version)` from `mmc-pack.json`.
pub fn parse_mmc_pack(v: &Value) -> (String, Loader, Option<String>) {
    let mut mc = String::new();
    let mut loader = Loader::Vanilla;
    let mut lv = None;
    for c in v.get("components").and_then(Value::as_array).into_iter().flatten() {
        let uid = c.get("uid").and_then(Value::as_str).unwrap_or("");
        let ver = c
            .get("version")
            .or_else(|| c.get("cachedVersion"))
            .and_then(Value::as_str)
            .map(str::to_string);
        match uid {
            "net.minecraft" => mc = ver.unwrap_or_default(),
            "net.fabricmc.fabric-loader" => (loader, lv) = (Loader::Fabric, ver),
            "org.quiltmc.quilt-loader" => (loader, lv) = (Loader::Quilt, ver),
            "net.minecraftforge" => (loader, lv) = (Loader::Forge, ver),
            "net.neoforged" | "net.neoforged.neoforge" => (loader, lv) = (Loader::NeoForge, ver),
            _ => {}
        }
    }
    (mc, loader, lv)
}

pub fn discover_root(root: &Path, launcher: Launcher) -> Vec<ProfileStub> {
    let inst_root = instances_dir(root);
    let Ok(rd) = std::fs::read_dir(&inst_root) else { return Vec::new() };
    let tag = match launcher {
        Launcher::MultiMC => "multimc",
        Launcher::PolyMC => "polymc",
        _ => "prism",
    };
    let mut out = Vec::new();
    for e in rd.flatten() {
        let dir = e.path();
        let Ok(cfg) = std::fs::read_to_string(dir.join("instance.cfg")) else { continue };
        let cfg = parse_ini(&cfg);
        let (mut mc, loader, lv) = read_json(&dir.join("mmc-pack.json")).map(|v| parse_mmc_pack(&v)).unwrap_or((String::new(), Loader::Vanilla, None));
        if mc.is_empty() {
            // Legacy MultiMC instances store IntendedVersion in instance.cfg.
            mc = cfg.get("IntendedVersion").cloned().unwrap_or_default();
        }
        let game_dir = [".minecraft", "minecraft"].iter().map(|d| dir.join(d)).find(|p| p.is_dir()).unwrap_or_else(|| dir.join(".minecraft"));
        let icon = cfg.get("iconKey").and_then(|k| {
            ["png", "jpg", "jpeg", "gif", "ico", "svg"]
                .iter()
                .flat_map(|ext| [root.join("icons").join(format!("{k}.{ext}")), dir.join(format!("{k}.{ext}"))])
                .find(|p| p.is_file())
        });
        out.push(ProfileStub {
            id: format!("{tag}:{}", dir.display()),
            name: cfg.get("name").cloned().unwrap_or_else(|| e.file_name().to_string_lossy().into_owned()),
            launcher,
            game_dir,
            mc_version: mc,
            loader,
            loader_version: lv,
            icon,
            last_played: cfg.get("lastLaunchTime").and_then(|t| t.parse::<i64>().ok()).and_then(to_ms),
        });
    }
    out
}
