//! Layered data (vanilla jar -> mod jars -> datapacks) resolved into one view.
//!
//! Files are keyed by their path inside a pack, e.g.
//! `data/minecraft/worldgen/noise_settings/overworld.json`. Later layers override earlier ones,
//! matching how Minecraft resolves datapacks. Only `data/**` JSON files relevant to world
//! generation are retained (plus `version.json`), keeping memory small.

use anyhow::{Context, Result};
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};
use std::io::Read;
use std::path::Path;
use std::sync::Arc;

/// Which generation code path a version uses.
#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash)]
pub enum Dialect {
    /// 1.19.3 .. 1.21.x: double-precision noise, surface rules inline in noise settings.
    V1_21,
    /// 26.x: float noise, new density function ops, `material_rule` registries.
    V26,
}

#[derive(Clone, Debug)]
pub struct McVersion {
    /// e.g. "1.21.1" or "26.4"
    pub id: String,
    /// `world_version` from version.json (the chunk DataVersion), 0 if unknown.
    pub data_version: i32,
}

#[derive(Clone, Default)]
pub struct DataPack {
    files: BTreeMap<String, Arc<[u8]>>,
    /// Human-readable list of the layers applied, bottom first.
    pub layers: Vec<String>,
    pub version: Option<McVersionOpt>,
}

/// Wrapper so `DataPack` can derive Default.
#[derive(Clone, Debug)]
pub struct McVersionOpt(pub McVersion);

fn keep(path: &str) -> bool {
    path == "version.json"
        || (path.starts_with("data/")
            && path.ends_with(".json")
            && (path.contains("/worldgen/")
                || path.contains("/dimension/")
                || path.contains("/dimension_type/")
                || path.contains("/neoforge/biome_modifier/")
                || path.contains("/forge/biome_modifier/")
                || path.contains("/tags/worldgen/")))
}

impl DataPack {
    pub fn new() -> Self {
        Self::default()
    }

    /// Overlay every relevant file from a zip/jar archive.
    pub fn add_zip(&mut self, path: &Path) -> Result<usize> {
        let f = std::fs::File::open(path).with_context(|| format!("open {}", path.display()))?;
        let mut z = zip::ZipArchive::new(std::io::BufReader::new(f))
            .with_context(|| format!("read zip {}", path.display()))?;
        let mut n = 0;
        for i in 0..z.len() {
            let mut e = z.by_index(i)?;
            if !e.is_file() {
                continue;
            }
            let name = e.name().replace('\\', "/");
            if !keep(&name) {
                continue;
            }
            let mut buf = Vec::with_capacity(e.size() as usize);
            e.read_to_end(&mut buf)?;
            if name == "version.json" {
                if self.version.is_none() {
                    self.set_version_json(&buf);
                }
                continue;
            }
            self.files.insert(name, buf.into());
            n += 1;
        }
        self.layers.push(path.display().to_string());
        Ok(n)
    }

    /// Overlay an unpacked datapack directory (containing `data/`).
    pub fn add_dir(&mut self, root: &Path) -> Result<usize> {
        let mut n = 0;
        let mut stack = vec![root.join("data")];
        while let Some(d) = stack.pop() {
            let Ok(rd) = std::fs::read_dir(&d) else { continue };
            for e in rd.flatten() {
                let p = e.path();
                if p.is_dir() {
                    stack.push(p);
                } else if let Ok(rel) = p.strip_prefix(root) {
                    let name = rel.to_string_lossy().replace('\\', "/");
                    if keep(&name) {
                        self.files.insert(name, std::fs::read(&p)?.into());
                        n += 1;
                    }
                }
            }
        }
        self.layers.push(root.display().to_string());
        Ok(n)
    }

    pub fn set_version_json(&mut self, bytes: &[u8]) {
        if let Ok(v) = serde_json::from_slice::<Value>(bytes) {
            let id = v.get("id").and_then(Value::as_str).unwrap_or("").to_string();
            let dv = v.get("world_version").and_then(Value::as_i64).unwrap_or(0) as i32;
            self.version = Some(McVersionOpt(McVersion { id, data_version: dv }));
        }
    }

    pub fn insert(&mut self, path: &str, bytes: Vec<u8>) {
        self.files.insert(path.to_string(), bytes.into());
    }

    pub fn version(&self) -> Option<&McVersion> {
        self.version.as_ref().map(|v| &v.0)
    }

    /// Detect which worldgen code path applies.
    pub fn dialect(&self) -> Dialect {
        if self.files.keys().any(|k| k.contains("/worldgen/material_rule/")) {
            return Dialect::V26;
        }
        if let Some(v) = self.version() {
            if let Some(major) = v.id.split('.').next().and_then(|s| s.parse::<u32>().ok()) {
                if major >= 26 {
                    return Dialect::V26;
                }
            }
        }
        Dialect::V1_21
    }

    pub fn raw(&self, path: &str) -> Option<&[u8]> {
        self.files.get(path).map(|a| &a[..])
    }

    fn path_of(registry: &str, id: &str) -> String {
        let (ns, p) = id.split_once(':').unwrap_or(("minecraft", id));
        format!("data/{ns}/{registry}/{p}.json")
    }

    /// Parse a registry entry, e.g. `get("worldgen/noise", "minecraft:temperature")`.
    pub fn get(&self, registry: &str, id: &str) -> Option<Value> {
        let b = self.files.get(&Self::path_of(registry, id))?;
        serde_json::from_slice(b).ok()
    }

    /// All ids in a registry (e.g. "worldgen/biome"), sorted.
    pub fn list(&self, registry: &str) -> Vec<String> {
        let mut out = BTreeSet::new();
        let needle = format!("/{registry}/");
        for k in self.files.keys() {
            let Some(rest) = k.strip_prefix("data/") else { continue };
            let Some((ns, tail)) = rest.split_once('/') else { continue };
            let tail = format!("/{tail}");
            if let Some(p) = tail.strip_prefix(&needle) {
                if let Some(p) = p.strip_suffix(".json") {
                    out.insert(format!("{ns}:{p}"));
                }
            }
        }
        out.into_iter().collect()
    }

    /// Resolve a tag (e.g. registry "worldgen/biome", tag "minecraft:is_ocean") to ids,
    /// following nested `#tag` references.
    pub fn tag(&self, registry: &str, tag: &str) -> Vec<String> {
        let mut out = Vec::new();
        let mut seen = BTreeSet::new();
        self.tag_into(registry, tag.trim_start_matches('#'), &mut out, &mut seen);
        out
    }

    fn tag_into(&self, registry: &str, tag: &str, out: &mut Vec<String>, seen: &mut BTreeSet<String>) {
        if !seen.insert(tag.to_string()) {
            return;
        }
        let Some(v) = self.get(&format!("tags/{registry}"), tag) else { return };
        let Some(vals) = v.get("values").and_then(Value::as_array) else { return };
        for e in vals {
            let s = match e {
                Value::String(s) => s.as_str(),
                Value::Object(o) => o.get("id").and_then(Value::as_str).unwrap_or(""),
                _ => "",
            };
            if let Some(t) = s.strip_prefix('#') {
                self.tag_into(registry, t, out, seen);
            } else if !s.is_empty() && !out.iter().any(|x| x == s) {
                out.push(s.to_string());
            }
        }
    }

    pub fn file_count(&self) -> usize {
        self.files.len()
    }
}
