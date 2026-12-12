//! Mod jar scanning: metadata (fabric/quilt/neoforge/forge), worldgen content, built-in packs,
//! jar-in-jar, with a persistent cache keyed by (path, mtime, size).

use crate::util::parse_json_lenient;
use crate::{Loader, ModInfo, Side};
use parking_lot::Mutex;
use rayon::prelude::*;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::{BTreeSet, HashMap};
use std::io::{Read, Seek};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

/// Counts of worldgen-relevant files a pack/mod ships.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorldgenSummary {
    pub biomes: u32,
    pub dimensions: u32,
    pub dimension_types: u32,
    pub noise_settings: u32,
    pub density_functions: u32,
    pub noises: u32,
    /// NeoForge/Forge biome modifiers and Lithostitched worldgen modifiers.
    pub biome_modifiers: u32,
    pub structure_modifiers: u32,
    pub structures: u32,
    pub structure_sets: u32,
    pub template_pools: u32,
    /// Configured + placed features.
    pub features: u32,
    pub carvers: u32,
    /// `multi_noise_biome_source_parameter_list`.
    pub biome_sources: u32,
    pub world_presets: u32,
    /// `tags/worldgen/**` (not counted towards [`WorldgenSummary::affects`]).
    pub worldgen_tags: u32,
    /// Other worldgen registries (processor lists, material rules, flat presets, ...).
    pub other: u32,
    /// `minecraft:` worldgen registries this content overrides (e.g. "worldgen/noise_settings").
    pub overrides: Vec<String>,
}

impl WorldgenSummary {
    /// True if anything beyond tags is present.
    pub fn affects(&self) -> bool {
        self.total() > self.worldgen_tags
    }
    pub fn total(&self) -> u32 {
        self.biomes
            + self.dimensions
            + self.dimension_types
            + self.noise_settings
            + self.density_functions
            + self.noises
            + self.biome_modifiers
            + self.structure_modifiers
            + self.structures
            + self.structure_sets
            + self.template_pools
            + self.features
            + self.carvers
            + self.biome_sources
            + self.world_presets
            + self.worldgen_tags
            + self.other
    }
    pub fn is_empty(&self) -> bool {
        self.total() == 0
    }

    pub fn merge(&mut self, o: &WorldgenSummary) {
        self.biomes += o.biomes;
        self.dimensions += o.dimensions;
        self.dimension_types += o.dimension_types;
        self.noise_settings += o.noise_settings;
        self.density_functions += o.density_functions;
        self.noises += o.noises;
        self.biome_modifiers += o.biome_modifiers;
        self.structure_modifiers += o.structure_modifiers;
        self.structures += o.structures;
        self.structure_sets += o.structure_sets;
        self.template_pools += o.template_pools;
        self.features += o.features;
        self.carvers += o.carvers;
        self.biome_sources += o.biome_sources;
        self.world_presets += o.world_presets;
        self.worldgen_tags += o.worldgen_tags;
        self.other += o.other;
        let mut s: BTreeSet<String> = self.overrides.drain(..).collect();
        s.extend(o.overrides.iter().cloned());
        self.overrides = s.into_iter().collect();
    }

    /// Account one pack-relative path (`data/<ns>/...`). Returns true if it was worldgen-relevant.
    pub fn add_path(&mut self, path: &str) -> bool {
        let Some(rest) = path.strip_prefix("data/") else { return false };
        if !rest.ends_with(".json") {
            return false;
        }
        let Some((ns, tail)) = rest.split_once('/') else { return false };
        let reg: &str;
        let field: &mut u32 = if let Some(t) = tail.strip_prefix("worldgen/") {
            let r = t.split('/').next().unwrap_or("");
            reg = r;
            match r {
                "biome" => &mut self.biomes,
                "noise_settings" => &mut self.noise_settings,
                "density_function" => &mut self.density_functions,
                "noise" => &mut self.noises,
                "configured_feature" | "placed_feature" | "feature" => &mut self.features,
                "configured_carver" | "carver" => &mut self.carvers,
                "structure" => &mut self.structures,
                "structure_set" => &mut self.structure_sets,
                "template_pool" => &mut self.template_pools,
                "multi_noise_biome_source_parameter_list" => &mut self.biome_sources,
                "world_preset" => &mut self.world_presets,
                _ => &mut self.other,
            }
        } else if tail.starts_with("dimension/") {
            reg = "dimension";
            &mut self.dimensions
        } else if tail.starts_with("dimension_type/") {
            reg = "dimension_type";
            &mut self.dimension_types
        } else if tail.starts_with("neoforge/biome_modifier/")
            || tail.starts_with("forge/biome_modifier/")
            || tail.starts_with("lithostitched/worldgen_modifier/")
        {
            reg = "biome_modifier";
            &mut self.biome_modifiers
        } else if tail.starts_with("neoforge/structure_modifier/") || tail.starts_with("forge/structure_modifier/") {
            reg = "structure_modifier";
            &mut self.structure_modifiers
        } else if tail.starts_with("tags/worldgen/") {
            reg = "";
            &mut self.worldgen_tags
        } else {
            return false;
        };
        *field += 1;
        if ns == "minecraft" && !reg.is_empty() && !reg.ends_with("_modifier") {
            let key = if tail.starts_with("worldgen/") { format!("worldgen/{reg}") } else { reg.to_string() };
            if !self.overrides.contains(&key) {
                self.overrides.push(key);
                self.overrides.sort();
            }
        }
        true
    }

    /// Short human-readable description for UI, e.g. "42 biomes, 3 structures; overrides noise_settings".
    pub fn describe(&self) -> String {
        let mut parts = Vec::new();
        let mut p = |n: u32, one: &str, many: &str| {
            if n > 0 {
                parts.push(format!("{n} {}", if n == 1 { one } else { many }));
            }
        };
        p(self.biomes, "biome", "biomes");
        p(self.dimensions, "dimension", "dimensions");
        p(self.dimension_types, "dimension type", "dimension types");
        p(self.noise_settings, "noise settings", "noise settings");
        p(self.density_functions, "density function", "density functions");
        p(self.noises, "noise", "noises");
        p(self.biome_sources, "biome source list", "biome source lists");
        p(self.biome_modifiers, "biome modifier", "biome modifiers");
        p(self.structure_modifiers, "structure modifier", "structure modifiers");
        p(self.structures, "structure", "structures");
        p(self.structure_sets, "structure set", "structure sets");
        p(self.features, "feature", "features");
        p(self.carvers, "carver", "carvers");
        p(self.world_presets, "world preset", "world presets");
        p(self.worldgen_tags, "worldgen tag", "worldgen tags");
        let mut s = parts.join(", ");
        if !self.overrides.is_empty() {
            let o: Vec<&str> = self.overrides.iter().map(|o| o.trim_start_matches("worldgen/")).collect();
            s.push_str(&format!("; overrides minecraft {}", o.join(", ")));
        }
        s
    }
}

/// A datapack bundled inside a mod jar (e.g. `resourcepacks/tectonic`, `resources/wwoo_main`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct BuiltinPack {
    /// Directory inside the jar that holds `pack.mcmeta` and `data/`.
    pub dir: String,
    /// Last path segment of `dir`.
    pub name: String,
    pub worldgen: WorldgenSummary,
}

#[derive(Copy, Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum MetaKind {
    Fabric,
    Quilt,
    NeoForge,
    Forge,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct RawMeta {
    pub kind: MetaKind,
    pub id: String,
    pub name: String,
    pub version: String,
    pub side: Side,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct JarScan {
    pub metas: Vec<RawMeta>,
    pub worldgen: WorldgenSummary,
    pub packs: Vec<BuiltinPack>,
    /// `(entry path, scan)` for `META-INF/jars/*.jar` and `META-INF/jarjar/*.jar`.
    pub nested: Vec<(String, JarScan)>,
}

impl JarScan {
    /// Metadata matching the loader best.
    pub fn meta_for(&self, loader: Loader) -> Option<&RawMeta> {
        let order: &[MetaKind] = match loader {
            Loader::NeoForge => &[MetaKind::NeoForge, MetaKind::Forge, MetaKind::Fabric, MetaKind::Quilt],
            Loader::Forge => &[MetaKind::Forge, MetaKind::NeoForge, MetaKind::Fabric, MetaKind::Quilt],
            Loader::Quilt => &[MetaKind::Quilt, MetaKind::Fabric, MetaKind::NeoForge, MetaKind::Forge],
            Loader::Fabric | Loader::Vanilla => &[MetaKind::Fabric, MetaKind::Quilt, MetaKind::NeoForge, MetaKind::Forge],
        };
        order.iter().find_map(|k| self.metas.iter().find(|m| m.kind == *k))
    }

    /// Nested jars the given loader would actually load.
    pub fn nested_for(&self, loader: Loader) -> impl Iterator<Item = &(String, JarScan)> {
        self.nested.iter().filter(move |(e, _)| nested_loaded_by(e, loader))
    }

    /// All mod ids (for the loader) this jar provides including nested jars.
    pub fn provides(&self, loader: Loader, out: &mut Vec<String>) {
        if let Some(m) = self.meta_for(loader) {
            let kind = m.kind;
            for m in self.metas.iter().filter(|m| m.kind == kind) {
                if !out.contains(&m.id) {
                    out.push(m.id.clone());
                }
            }
        }
        for (_, n) in self.nested_for(loader) {
            n.provides(loader, out);
        }
    }

    pub fn affects_worldgen(&self) -> bool {
        self.worldgen.affects() || self.packs.iter().any(|p| p.worldgen.affects())
    }
}

pub fn nested_loaded_by(entry: &str, loader: Loader) -> bool {
    match loader {
        Loader::NeoForge | Loader::Forge => entry.starts_with("META-INF/jarjar/"),
        _ => entry.starts_with("META-INF/jars/"),
    }
}

fn is_nested_jar(name: &str) -> bool {
    (name.starts_with("META-INF/jars/") || name.starts_with("META-INF/jarjar/")) && name.ends_with(".jar")
}

/// Scan an archive (jar bytes or file).
pub fn scan_archive<R: Read + Seek>(z: &mut zip::ZipArchive<R>, depth: u32) -> JarScan {
    let mut scan = JarScan::default();
    let names: Vec<String> = z.file_names().map(|s| s.replace('\\', "/")).collect();

    // Built-in packs: any non-root pack.mcmeta whose parent dir isn't itself a pack (overlays).
    let mut pack_dirs: BTreeSet<String> = names
        .iter()
        .filter_map(|n| n.strip_suffix("/pack.mcmeta"))
        .filter(|d| !d.is_empty() && !d.starts_with("assets/") && !d.starts_with("META-INF"))
        .map(|d| d.to_string())
        .collect();
    let all = pack_dirs.clone();
    pack_dirs.retain(|d| !all.iter().any(|p| d.starts_with(&format!("{p}/"))));
    let mut packs: Vec<BuiltinPack> = pack_dirs
        .into_iter()
        .map(|d| BuiltinPack { name: d.rsplit('/').next().unwrap_or(&d).to_string(), dir: d, worldgen: Default::default() })
        .collect();

    // Count each pack-relative path once even if overlays redefine it.
    let mut seen: Vec<std::collections::HashSet<&str>> = vec![Default::default(); packs.len()];
    for n in &names {
        if n.starts_with("data/") {
            scan.worldgen.add_path(n);
        }
        for (p, seen) in packs.iter_mut().zip(seen.iter_mut()) {
            if let Some(rest) = n.strip_prefix(p.dir.as_str()).and_then(|r| r.strip_prefix('/')) {
                // Either `data/...` or `<overlay>/data/...`.
                let rel = if rest.starts_with("data/") {
                    rest
                } else {
                    match rest.split_once('/') {
                        Some((_, r)) if r.starts_with("data/") => r,
                        _ => continue,
                    }
                };
                if seen.insert(rel) {
                    p.worldgen.add_path(rel);
                }
            }
        }
    }
    // Keep every pack (even without worldgen) so pack ids from level.dat can be resolved.
    scan.packs = packs;

    let read_small = |z: &mut zip::ZipArchive<R>, name: &str| -> Option<Vec<u8>> {
        let mut e = z.by_name(name).ok()?;
        if e.size() > 4 << 20 {
            return None;
        }
        let mut b = Vec::with_capacity(e.size() as usize);
        e.read_to_end(&mut b).ok()?;
        Some(b)
    };

    let mut manifest: Option<Option<String>> = None;

    if let Some(b) = read_small(z, "fabric.mod.json") {
        if let Some(m) = parse_fabric(&b) {
            scan.metas.push(m);
        }
    }
    if let Some(b) = read_small(z, "quilt.mod.json") {
        if let Some(m) = parse_quilt(&b) {
            scan.metas.push(m);
        }
    }
    for (file, kind) in [("META-INF/neoforge.mods.toml", MetaKind::NeoForge), ("META-INF/mods.toml", MetaKind::Forge)] {
        if let Some(b) = read_small(z, file) {
            let mut ms = parse_mods_toml(&b, kind);
            if ms.iter().any(|m| m.version.contains("${")) {
                let mv = manifest.get_or_insert_with(|| {
                    read_small(z, "META-INF/MANIFEST.MF").and_then(|b| manifest_impl_version(&b))
                });
                for m in ms.iter_mut() {
                    if m.version.contains("${") {
                        m.version = mv.clone().unwrap_or_default();
                    }
                }
            }
            scan.metas.extend(ms);
        }
    }

    if depth < 3 {
        for n in names.iter().filter(|n| is_nested_jar(n)) {
            let Some(bytes) = (|| {
                let mut e = z.by_name(n).ok()?;
                if e.size() > 256 << 20 {
                    return None;
                }
                let mut b = Vec::with_capacity(e.size() as usize);
                e.read_to_end(&mut b).ok()?;
                Some(b)
            })() else {
                continue;
            };
            if let Ok(mut nz) = zip::ZipArchive::new(std::io::Cursor::new(bytes)) {
                let ns = scan_archive(&mut nz, depth + 1);
                scan.nested.push((n.clone(), ns));
            }
        }
    }
    scan
}

pub fn scan_jar(path: &Path) -> anyhow::Result<JarScan> {
    let f = std::fs::File::open(path)?;
    let mut z = zip::ZipArchive::new(std::io::BufReader::new(f))?;
    Ok(scan_archive(&mut z, 0))
}

fn manifest_impl_version(b: &[u8]) -> Option<String> {
    let s = String::from_utf8_lossy(b);
    s.lines().find_map(|l| l.strip_prefix("Implementation-Version:").map(|v| v.trim().to_string()))
}

fn side_from_env(env: Option<&Value>) -> Side {
    match env {
        None => Side::Both,
        Some(Value::String(s)) => match s.as_str() {
            "*" | "" => Side::Both,
            "client" => Side::Client,
            "server" | "dedicated_server" => Side::Server,
            _ => Side::Unknown,
        },
        Some(Value::Array(a)) => {
            let c = a.iter().any(|v| v == "client");
            let s = a.iter().any(|v| v == "server" || v == "dedicated_server");
            match (c, s) {
                (true, true) => Side::Both,
                (true, false) => Side::Client,
                (false, true) => Side::Server,
                _ => Side::Both,
            }
        }
        _ => Side::Unknown,
    }
}

fn parse_fabric(b: &[u8]) -> Option<RawMeta> {
    let v = parse_json_lenient(b)?;
    let id = v.get("id")?.as_str()?.to_string();
    Some(RawMeta {
        kind: MetaKind::Fabric,
        name: v.get("name").and_then(Value::as_str).unwrap_or(&id).to_string(),
        version: v.get("version").and_then(Value::as_str).unwrap_or("").to_string(),
        side: side_from_env(v.get("environment")),
        id,
    })
}

fn parse_quilt(b: &[u8]) -> Option<RawMeta> {
    let v = parse_json_lenient(b)?;
    let ql = v.get("quilt_loader")?;
    let id = ql.get("id")?.as_str()?.to_string();
    let name = ql.pointer("/metadata/name").and_then(Value::as_str).unwrap_or(&id).to_string();
    Some(RawMeta {
        kind: MetaKind::Quilt,
        name,
        version: ql.get("version").and_then(Value::as_str).unwrap_or("").to_string(),
        side: side_from_env(v.pointer("/minecraft/environment")),
        id,
    })
}

fn parse_mods_toml(b: &[u8], kind: MetaKind) -> Vec<RawMeta> {
    let s = String::from_utf8_lossy(b);
    let s = s.trim_start_matches('\u{feff}');
    match toml::from_str::<toml::Table>(s) {
        Ok(t) => {
            let client_only = t.get("clientSideOnly").and_then(|v| v.as_bool()).unwrap_or(false);
            let mut out = Vec::new();
            if let Some(mods) = t.get("mods").and_then(|m| m.as_array()) {
                for m in mods {
                    let Some(id) = m.get("modId").and_then(|v| v.as_str()) else { continue };
                    let display_test = m.get("displayTest").and_then(|v| v.as_str()).unwrap_or("");
                    let side = if client_only {
                        Side::Client
                    } else if display_test == "IGNORE_ALL_VERSION" {
                        // Typically used by client-only or server-only optional mods.
                        Side::Unknown
                    } else {
                        Side::Both
                    };
                    out.push(RawMeta {
                        kind,
                        id: id.to_string(),
                        name: m.get("displayName").and_then(|v| v.as_str()).unwrap_or(id).to_string(),
                        version: m.get("version").and_then(|v| v.as_str()).unwrap_or("").to_string(),
                        side,
                    });
                }
            }
            out
        }
        Err(_) => {
            // Invalid TOML happens; fall back to a line scan.
            let mut out = Vec::new();
            for line in s.lines() {
                let l = line.trim();
                if let Some(v) = l.strip_prefix("modId") {
                    let id = v.trim_start().trim_start_matches('=').trim().trim_matches('"').to_string();
                    if !id.is_empty() {
                        out.push(RawMeta { kind, name: id.clone(), id, version: String::new(), side: Side::Unknown });
                    }
                }
            }
            out
        }
    }
}

#[derive(Clone, Serialize, Deserialize)]
struct CacheEntry {
    mtime: i64,
    size: u64,
    scan: JarScan,
}

#[derive(Default, Serialize, Deserialize)]
struct CacheFile {
    version: u32,
    entries: HashMap<String, CacheEntry>,
}

const CACHE_VERSION: u32 = 5;

/// Jar scan cache keyed by (path, mtime, size). Thread-safe; persisted as JSON.
pub struct ModCache {
    file: Option<PathBuf>,
    map: Mutex<HashMap<String, CacheEntry>>,
    dirty: AtomicBool,
}

impl ModCache {
    /// In-memory only.
    pub fn memory() -> ModCache {
        ModCache { file: None, map: Mutex::new(HashMap::new()), dirty: AtomicBool::new(false) }
    }

    /// Load from disk (missing/corrupt → empty).
    pub fn load(file: &Path) -> ModCache {
        let map = std::fs::read(file)
            .ok()
            .and_then(|b| serde_json::from_slice::<CacheFile>(&b).ok())
            .filter(|c| c.version == CACHE_VERSION)
            .map(|c| c.entries)
            .unwrap_or_default();
        ModCache { file: Some(file.to_path_buf()), map: Mutex::new(map), dirty: AtomicBool::new(false) }
    }

    pub fn is_dirty(&self) -> bool {
        self.dirty.load(Ordering::Relaxed)
    }

    pub fn save(&self) -> anyhow::Result<()> {
        let Some(file) = &self.file else { return Ok(()) };
        let mut entries = self.map.lock().clone();
        entries.retain(|k, _| Path::new(k).exists());
        let cf = CacheFile { version: CACHE_VERSION, entries };
        if let Some(d) = file.parent() {
            std::fs::create_dir_all(d)?;
        }
        let tmp = file.with_extension("json.tmp");
        std::fs::write(&tmp, serde_json::to_vec(&cf)?)?;
        std::fs::rename(&tmp, file)?;
        self.dirty.store(false, Ordering::Relaxed);
        Ok(())
    }

    /// Scan (or fetch cached scan of) a jar.
    pub fn scan(&self, path: &Path) -> Option<JarScan> {
        let md = std::fs::metadata(path).ok()?;
        let mtime = md
            .modified()
            .ok()
            .and_then(|m| m.duration_since(std::time::UNIX_EPOCH).ok())
            .map(|d| d.as_millis() as i64)
            .unwrap_or(0);
        let size = md.len();
        let key = path.to_string_lossy().into_owned();
        if let Some(e) = self.map.lock().get(&key) {
            if e.mtime == mtime && e.size == size {
                return Some(e.scan.clone());
            }
        }
        let scan = scan_jar(path).ok()?;
        self.map.lock().insert(key, CacheEntry { mtime, size, scan: scan.clone() });
        self.dirty.store(true, Ordering::Relaxed);
        Some(scan)
    }
}

/// Is this file in `mods/` a mod jar? Returns `(enabled)`.
pub fn mod_file_state(p: &Path) -> Option<bool> {
    let n = p.file_name()?.to_string_lossy().to_ascii_lowercase();
    if n.ends_with(".jar") || n.ends_with(".zip") {
        Some(true)
    } else if n.ends_with(".jar.disabled") || n.ends_with(".zip.disabled") {
        Some(false)
    } else {
        None
    }
}

/// Scan a `mods/` folder. Returns top-level mods (sorted by file name) followed by nested
/// jar-in-jar mods that carry worldgen data.
pub fn scan_mods(dir: &Path, loader: Loader, cache: &ModCache) -> Vec<ModInfo> {
    let Ok(rd) = std::fs::read_dir(dir) else { return Vec::new() };
    let mut files: Vec<(PathBuf, bool)> = rd
        .flatten()
        .filter(|e| e.file_type().map(|t| t.is_file()).unwrap_or(false))
        .filter_map(|e| {
            let p = e.path();
            mod_file_state(&p).map(|en| (p, en))
        })
        .collect();
    files.sort_by_key(|(p, _)| p.file_name().map(|n| n.to_string_lossy().to_lowercase()));
    let scanned: Vec<(PathBuf, bool, Option<JarScan>)> =
        files.into_par_iter().map(|(p, en)| { let s = cache.scan(&p); (p, en, s) }).collect();

    let mut top = Vec::new();
    let mut nested = Vec::new();
    for (path, enabled, scan) in scanned {
        let scan = scan.unwrap_or_default();
        top.push(mod_info(&path, enabled, None, &scan, loader));
        collect_nested(&path, enabled, &scan, loader, &mut nested);
    }
    top.extend(nested);
    top
}

fn collect_nested(path: &Path, enabled: bool, scan: &JarScan, loader: Loader, out: &mut Vec<ModInfo>) {
    for (entry, ns) in scan.nested_for(loader) {
        if ns.affects_worldgen() {
            out.push(mod_info(path, enabled, Some(entry.clone()), ns, loader));
        }
        collect_nested(path, enabled, ns, loader, out);
    }
}

pub(crate) fn mod_info(path: &Path, enabled: bool, nested: Option<String>, scan: &JarScan, loader: Loader) -> ModInfo {
    let stem = || {
        let src = nested.as_deref().map(|e| e.rsplit('/').next().unwrap_or(e).to_string())
            .unwrap_or_else(|| path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default());
        src.trim_end_matches(".disabled").trim_end_matches(".jar").trim_end_matches(".zip").to_string()
    };
    let meta = scan.meta_for(loader);
    let mut provides = Vec::new();
    scan.provides(loader, &mut provides);
    ModInfo {
        path: path.to_path_buf(),
        enabled,
        id: meta.map(|m| m.id.clone()).unwrap_or_else(stem),
        name: meta.map(|m| m.name.clone()).unwrap_or_else(stem),
        version: meta.map(|m| m.version.clone()).unwrap_or_default(),
        side: meta.map(|m| m.side).unwrap_or(Side::Unknown),
        affects_worldgen: scan.affects_worldgen(),
        nested,
        worldgen: scan.worldgen.clone(),
        builtin_packs: scan.packs.clone(),
        provides,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn classify() {
        let mut s = WorldgenSummary::default();
        assert!(s.add_path("data/terralith/worldgen/biome/alpha.json"));
        assert!(s.add_path("data/minecraft/worldgen/noise_settings/overworld.json"));
        assert!(s.add_path("data/minecraft/dimension/overworld.json"));
        assert!(s.add_path("data/x/neoforge/biome_modifier/add.json"));
        assert!(s.add_path("data/minecraft/tags/worldgen/biome/is_ocean.json"));
        assert!(!s.add_path("data/x/recipe/a.json"));
        assert!(!s.add_path("data/x/worldgen/biome/a.nbt"));
        assert_eq!((s.biomes, s.noise_settings, s.dimensions, s.biome_modifiers, s.worldgen_tags), (1, 1, 1, 1, 1));
        assert_eq!(s.overrides, vec!["dimension".to_string(), "worldgen/noise_settings".to_string()]);
        assert!(s.affects());
        let mut t = WorldgenSummary::default();
        t.add_path("data/c/tags/worldgen/biome/x.json");
        assert!(!t.affects());
    }

    #[test]
    fn mods_toml() {
        let t = br#"
modLoader="javafml"
loaderVersion="[4,)"
[[mods]]
modId="examplemod"
version="${file.jarVersion}"
displayName="Example Mod"
"#;
        let m = parse_mods_toml(t, MetaKind::NeoForge);
        assert_eq!(m.len(), 1);
        assert_eq!(m[0].id, "examplemod");
        assert_eq!(m[0].name, "Example Mod");
        let bad = b"[[mods]]\nmodId=\"broken\"\nversion=1.0.0 oops\n";
        assert_eq!(parse_mods_toml(bad, MetaKind::Forge)[0].id, "broken");
    }

    #[test]
    fn fabric_quilt() {
        let f = parse_fabric(br#"{"schemaVersion":1,"id":"terralith","version":"2.5","name":"Terralith","environment":"*"}"#).unwrap();
        assert_eq!((f.id.as_str(), f.side), ("terralith", Side::Both));
        let f = parse_fabric(b"{\"id\":\"x\",\"description\":\"multi\nline\",\"environment\":\"client\"}").unwrap();
        assert_eq!(f.side, Side::Client);
        let q = parse_quilt(br#"{"quilt_loader":{"id":"q","version":"1","metadata":{"name":"Q"}},"minecraft":{"environment":"dedicated_server"}}"#).unwrap();
        assert_eq!((q.name.as_str(), q.side), ("Q", Side::Server));
    }
}
