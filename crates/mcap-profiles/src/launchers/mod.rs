//! One module per launcher. Each exposes `roots()`, `discover()` and `discover_root(root)`.

pub mod atlauncher;
pub mod curseforge;
pub mod gdlauncher;
pub mod modrinth;
pub mod prism;
pub mod vanilla_launcher;

use crate::Loader;
use crate::util::mc_from_neoforge;
use serde_json::Value;
use std::path::PathBuf;

pub(crate) fn existing(v: impl IntoIterator<Item = Option<PathBuf>>) -> Vec<PathBuf> {
    let mut out: Vec<PathBuf> = Vec::new();
    for p in v.into_iter().flatten() {
        if p.is_dir() && !out.iter().any(|o| crate::util::norm_path(o) == crate::util::norm_path(&p)) {
            out.push(p);
        }
    }
    out
}

/// Parse a launcher version id such as `fabric-loader-0.16.5-1.21.1`, `1.20.1-forge-47.2.0`,
/// `neoforge-21.1.268`, `quilt-loader-0.26.0-1.21.1` or plain `1.21.1`.
/// Returns `(mc_version, loader, loader_version)`; `mc_version` may be empty if unknown.
pub fn parse_version_id(id: &str) -> (String, Loader, Option<String>) {
    let id = id.trim();
    for (prefix, loader) in [("fabric-loader-", Loader::Fabric), ("quilt-loader-", Loader::Quilt)] {
        if let Some(rest) = id.strip_prefix(prefix) {
            // <loader version>-<mc version>; loader versions never contain '-' except "+build"/"-beta.N"
            // forms, so split at the last '-' that is followed by a digit.
            if let Some(i) = rest.rfind('-') {
                return (rest[i + 1..].to_string(), loader, Some(rest[..i].to_string()));
            }
            return (String::new(), loader, Some(rest.to_string()));
        }
    }
    if let Some(v) = id.strip_prefix("neoforge-") {
        return (mc_from_neoforge(v).unwrap_or_default(), Loader::NeoForge, Some(v.to_string()));
    }
    if let Some((mc, rest)) = id.split_once("-forge") {
        let rest = rest.trim_start_matches('-');
        // Old style: 1.12.2-forge1.12.2-14.23.5.2860
        let lv = match rest.strip_prefix(mc) {
            Some(r) => r.trim_start_matches('-'),
            None => rest,
        };
        return (mc.to_string(), Loader::Forge, Some(lv.to_string()).filter(|s| !s.is_empty()));
    }
    if let Some(v) = id.strip_prefix("forge-") {
        // forge-<mc>-<ver> or forge-<ver>
        if let Some((mc, lv)) = v.split_once('-') {
            if mc.starts_with("1.") {
                return (mc.to_string(), Loader::Forge, Some(lv.to_string()));
            }
        }
        return (String::new(), Loader::Forge, Some(v.to_string()));
    }
    (id.to_string(), Loader::Vanilla, None)
}

/// Detect the loader from an installed version json (`versions/<id>/<id>.json`).
pub fn loader_from_version_json(v: &Value) -> Option<(Loader, String)> {
    // Program arguments carry the most reliable versions for (Neo)Forge.
    if let Some(args) = v.pointer("/arguments/game").and_then(Value::as_array) {
        let s: Vec<&str> = args.iter().filter_map(Value::as_str).collect();
        for w in s.windows(2) {
            match w[0] {
                "--fml.neoForgeVersion" => return Some((Loader::NeoForge, w[1].to_string())),
                "--fml.forgeVersion" => return Some((Loader::Forge, w[1].to_string())),
                _ => {}
            }
        }
    }
    if let Some(libs) = v.get("libraries").and_then(Value::as_array) {
        for l in libs {
            let Some(name) = l.get("name").and_then(Value::as_str) else { continue };
            let parts: Vec<&str> = name.split(':').collect();
            if parts.len() < 3 {
                continue;
            }
            let ver = parts[2].to_string();
            match (parts[0], parts[1]) {
                ("net.fabricmc", "fabric-loader") => return Some((Loader::Fabric, ver)),
                ("org.quiltmc", "quilt-loader") => return Some((Loader::Quilt, ver)),
                ("net.neoforged", "neoforge") => return Some((Loader::NeoForge, ver)),
                ("net.neoforged", "forge") => return Some((Loader::NeoForge, ver.rsplit('-').next().unwrap_or(&ver).to_string())),
                ("net.minecraftforge", "forge") | ("net.minecraftforge", "fmlloader") => {
                    return Some((Loader::Forge, ver.rsplit('-').next().unwrap_or(&ver).to_string()));
                }
                _ => {}
            }
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn version_ids() {
        assert_eq!(parse_version_id("fabric-loader-0.16.5-1.21.1"), ("1.21.1".into(), Loader::Fabric, Some("0.16.5".into())));
        assert_eq!(parse_version_id("quilt-loader-0.26.0-1.20.1"), ("1.20.1".into(), Loader::Quilt, Some("0.26.0".into())));
        assert_eq!(parse_version_id("1.20.1-forge-47.2.0"), ("1.20.1".into(), Loader::Forge, Some("47.2.0".into())));
        assert_eq!(parse_version_id("1.12.2-forge1.12.2-14.23.5.2860"), ("1.12.2".into(), Loader::Forge, Some("14.23.5.2860".into())));
        assert_eq!(parse_version_id("neoforge-21.1.268"), ("1.21.1".into(), Loader::NeoForge, Some("21.1.268".into())));
        assert_eq!(parse_version_id("1.21.4"), ("1.21.4".into(), Loader::Vanilla, None));
    }
    #[test]
    fn version_json() {
        let v: Value = serde_json::from_str(r#"{"id":"x","inheritsFrom":"1.21.1","arguments":{"game":["--fml.neoForgeVersion","21.1.268"]}}"#).unwrap();
        assert_eq!(loader_from_version_json(&v), Some((Loader::NeoForge, "21.1.268".into())));
        let v: Value = serde_json::from_str(r#"{"libraries":[{"name":"org.ow2.asm:asm:9.6"},{"name":"net.fabricmc:fabric-loader:0.16.5"}]}"#).unwrap();
        assert_eq!(loader_from_version_json(&v), Some((Loader::Fabric, "0.16.5".into())));
    }
}
