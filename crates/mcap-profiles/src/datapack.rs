//! Assemble the layered worldgen [`DataPack`] a profile (and optionally one of its worlds) uses.
//!
//! Order: vanilla jar → enabled mods (deterministic) → mod built-in packs → KubeJS / global packs
//! (profile `datapacks/`, Paxi, Open Loader, Global Packs) → world datapacks. When the world's
//! `level.dat` lists its enabled packs, that list defines the order exactly.
//!
//! Like the game, tag files from different packs are merged (unless `"replace": true`), pack
//! overlays (`overlays`, `neoforge:overlays`, `fabric:overlays`) are applied when their format
//! range / conditions match, and files whose load conditions (`neoforge:conditions`,
//! `forge:conditions`, `fabric:load_conditions`) fail are skipped.

use crate::util::{list_packs, parse_json_lenient};
use crate::{Loader, ModInfo, Profile, WorldInfo};
use anyhow::{Context, Result};
use mcap_core::DataPack;
use serde_json::Value;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::io::{Read, Seek};
use std::path::{Path, PathBuf};
use std::sync::Arc;

#[derive(Clone, Debug, Default)]
pub struct BuildReport {
    /// Layers applied, bottom first (same as `DataPack::layers`).
    pub layers: Vec<String>,
    /// Enabled pack ids from level.dat that could not be mapped to files (often runtime-generated
    /// packs such as `create:dynamic_data`).
    pub unresolved: Vec<String>,
    /// Packs added although not listed in level.dat (new mods / new world datapacks).
    pub auto_added: Vec<String>,
    /// Overlays applied, as `<layer>#<dir>`.
    pub overlays: Vec<String>,
    /// Files skipped because their load conditions failed.
    pub skipped_by_condition: Vec<String>,
    /// Condition types we could not evaluate (assumed true for files, false for overlays).
    pub unknown_conditions: Vec<String>,
    pub file_count: usize,
}

/// Folders whose datapacks are loaded globally for every world of a profile:
/// `datapacks/` (modpack convention), Paxi, Open Loader, Global Packs, KubeJS's `kubejs/data`.
pub fn global_pack_dirs(game_dir: &Path) -> Vec<PathBuf> {
    [
        "datapacks",
        "config/paxi/datapacks",
        "config/openloader/data",
        "config/openloader/packs",
        "openloader/data",
        "global_packs/required_data",
        "global_packs/optional_data",
        "globalpacks/data",
    ]
    .iter()
    .map(|d| game_dir.join(d))
    .filter(|p| p.is_dir())
    .collect()
}

/// Global packs of a profile in load order (Paxi's `datapack_load_order.json` honored).
pub fn global_packs(game_dir: &Path) -> Vec<PathBuf> {
    let mut out = Vec::new();
    for d in global_pack_dirs(game_dir) {
        let mut packs = list_packs(&d);
        if d.ends_with("config/paxi/datapacks") {
            if let Some(order) = crate::util::read_json(&game_dir.join("config/paxi/datapack_load_order.json"))
                .and_then(|v| v.get("loadOrder").cloned())
                .and_then(|v| v.as_array().cloned())
            {
                let names: Vec<String> = order.iter().filter_map(|x| x.as_str().map(str::to_string)).collect();
                packs.sort_by_key(|p| {
                    let n = p.file_name().unwrap_or_default().to_string_lossy().into_owned();
                    names.iter().position(|x| *x == n).unwrap_or(usize::MAX)
                });
            }
        }
        out.extend(packs);
    }
    if game_dir.join("kubejs").join("data").is_dir() {
        out.push(game_dir.join("kubejs"));
    }
    out
}

fn keep(path: &str) -> bool {
    path.starts_with("data/")
        && path.ends_with(".json")
        && (path.contains("/worldgen/")
            || path.contains("/dimension/")
            || path.contains("/dimension_type/")
            || path.contains("/neoforge/biome_modifier/")
            || path.contains("/forge/biome_modifier/")
            || path.contains("/neoforge/structure_modifier/")
            || path.contains("/forge/structure_modifier/")
            || path.contains("/lithostitched/worldgen_modifier/"))
}

fn is_tag(path: &str) -> bool {
    path.split('/').nth(2) == Some("tags")
}

/// Merge tag JSON `new` over `old` as the game does (append unless `replace`).
fn merge_tag(old: &[u8], new: &[u8]) -> Option<Vec<u8>> {
    let mut o: Value = serde_json::from_slice(old).ok()?;
    let n: Value = parse_json_lenient(new)?;
    if n.get("replace").and_then(Value::as_bool).unwrap_or(false) {
        return None;
    }
    let add = n.get("values").and_then(Value::as_array).cloned().unwrap_or_default();
    let vals = o.as_object_mut()?.entry("values").or_insert_with(|| Value::Array(Vec::new()));
    let arr = vals.as_array_mut()?;
    for v in add {
        if !arr.contains(&v) {
            arr.push(v);
        }
    }
    serde_json::to_vec(&o).ok()
}

/// Parse a pack format spec (int, `[min,max]`, `{min_inclusive,max_inclusive}`, or `[major,minor]`
/// for min/max_format) into an inclusive range of `(major, minor)`.
fn format_bound(v: &Value) -> Option<(u32, u32)> {
    match v {
        Value::Number(n) => Some((n.as_u64()? as u32, 0)),
        Value::Array(a) if a.len() == 2 => Some((a[0].as_u64()? as u32, a[1].as_u64()? as u32)),
        Value::Array(a) if a.len() == 1 => Some((a[0].as_u64()? as u32, 0)),
        _ => None,
    }
}

fn format_matches(entry: &Value, fmt: (u32, u32)) -> bool {
    if let Some(f) = entry.get("formats") {
        let (lo, hi) = match f {
            Value::Number(n) => {
                let x = n.as_u64().unwrap_or(0) as u32;
                (x, x)
            }
            Value::Array(a) if a.len() == 2 => (a[0].as_u64().unwrap_or(0) as u32, a[1].as_u64().unwrap_or(u64::MAX) as u32),
            Value::Object(o) => (
                o.get("min_inclusive").and_then(Value::as_u64).unwrap_or(0) as u32,
                o.get("max_inclusive").and_then(Value::as_u64).unwrap_or(u32::MAX as u64) as u32,
            ),
            _ => (0, u32::MAX),
        };
        return fmt.0 >= lo && fmt.0 <= hi;
    }
    let lo = entry.get("min_format").and_then(format_bound).unwrap_or((0, 0));
    let hi = entry.get("max_format").and_then(format_bound).map(|(a, b)| if entry.get("max_format").is_some_and(Value::is_number) { (a, u32::MAX) } else { (a, b) }).unwrap_or((u32::MAX, u32::MAX));
    fmt >= lo && fmt <= hi
}

struct Builder<'a> {
    files: BTreeMap<String, Arc<[u8]>>,
    report: BuildReport,
    loaded: HashSet<String>,
    loader: Loader,
    data_format: (u32, u32),
    game_dir: &'a Path,
    config_cache: HashMap<String, Option<Value>>,
}

impl<'a> Builder<'a> {
    fn new(loader: Loader, game_dir: &'a Path) -> Self {
        Builder {
            files: BTreeMap::new(),
            report: BuildReport::default(),
            loaded: loader.provided_ids().iter().map(|s| s.to_string()).collect(),
            loader,
            data_format: (0, 0),
            game_dir,
            config_cache: HashMap::new(),
        }
    }

    // ---- config lookup for `<mod>:config` conditions ----

    fn config(&mut self, ns: &str) -> Option<Value> {
        if let Some(v) = self.config_cache.get(ns) {
            return v.clone();
        }
        let dir = self.game_dir.join("config");
        let mut found = None;
        for name in [format!("{ns}.json"), format!("{ns}.json5"), format!("{ns}.toml"), format!("{ns}-common.toml"), format!("{ns}/{ns}.json")] {
            let p = dir.join(&name);
            let Ok(b) = std::fs::read(&p) else { continue };
            found = if name.ends_with(".toml") {
                toml::from_str::<toml::Table>(&String::from_utf8_lossy(&b)).ok().and_then(|t| serde_json::to_value(t).ok())
            } else {
                parse_json_lenient(&b)
            };
            if found.is_some() {
                break;
            }
        }
        self.config_cache.insert(ns.to_string(), found.clone());
        found
    }

    fn config_bool(&mut self, ns: &str, key: &str) -> Option<bool> {
        fn find(v: &Value, key: &str) -> Option<bool> {
            match v {
                Value::Object(m) => {
                    if let Some(b) = m.get(key).and_then(Value::as_bool) {
                        return Some(b);
                    }
                    m.values().find_map(|x| find(x, key))
                }
                _ => None,
            }
        }
        // `apollib:config` style keys carry the owning mod: "lithostitched:breaks_seed_parity".
        let (ns, key) = key.split_once(':').unwrap_or((ns, key));
        let cfg = self.config(ns)?;
        find(&cfg, key)
            .or_else(|| find(&cfg, &format!("enable_{key}")))
            .or_else(|| find(&cfg, &format!("{key}_enabled")))
            .or_else(|| {
                // `no_carvers` ↔ `carvers_enabled = false`
                let rest = key.strip_prefix("no_")?;
                find(&cfg, &format!("{rest}_enabled")).or_else(|| find(&cfg, rest)).map(|b| !b)
            })
    }

    // ---- load conditions ----

    fn eval(&mut self, c: &Value, unknown_default: bool) -> bool {
        match c {
            Value::Array(a) => a.iter().all(|x| self.eval(x, unknown_default)),
            Value::Object(o) => {
                let invert = o.get("invert").and_then(Value::as_bool).unwrap_or(false);
                let r = self.eval_one(o, unknown_default);
                r != invert
            }
            _ => unknown_default,
        }
    }

    fn eval_one(&mut self, o: &serde_json::Map<String, Value>, unknown_default: bool) -> bool {
        {
            {
                let ty = o.get("type").or_else(|| o.get("condition")).and_then(Value::as_str).unwrap_or("");
                let (_, name) = ty.split_once(':').unwrap_or(("", ty));
                let list = |k: &str| -> Vec<Value> { o.get(k).and_then(Value::as_array).cloned().unwrap_or_default() };
                match name {
                    "true" => true,
                    "false" => false,
                    "mod_loaded" => o.get("modid").and_then(Value::as_str).is_some_and(|m| self.loaded.contains(m)),
                    "all_mods_loaded" => list("values").iter().all(|m| m.as_str().is_some_and(|m| self.loaded.contains(m))),
                    "any_mods_loaded" => list("values").iter().any(|m| m.as_str().is_some_and(|m| self.loaded.contains(m))),
                    "not" => {
                        let v = o.get("value").cloned().unwrap_or(Value::Null);
                        !self.eval(&v, unknown_default)
                    }
                    "and" => list("values").iter().all(|x| self.eval(x, unknown_default)),
                    "or" => list("values").iter().any(|x| self.eval(x, unknown_default)),
                    "item_exists" | "block_exists" => o
                        .get("item")
                        .or_else(|| o.get("block"))
                        .and_then(Value::as_str)
                        .map(|id| id.split_once(':').map(|(ns, _)| ns).unwrap_or("minecraft"))
                        .is_some_and(|ns| self.loaded.contains(ns)),
                    "registry_contains" | "registered" => list("values").iter().all(|v| {
                        v.as_str().map(|id| id.split_once(':').map(|(ns, _)| ns).unwrap_or("minecraft")).is_some_and(|ns| self.loaded.contains(ns))
                    }),
                    "config" => {
                        let ns = ty.split_once(':').map(|(n, _)| n).unwrap_or("");
                        let key = o.get("key").and_then(Value::as_str).unwrap_or("");
                        match self.config_bool(ns, key) {
                            Some(b) => b,
                            None => {
                                self.note_unknown(&format!("{ty}[{key}]"));
                                unknown_default
                            }
                        }
                    }
                    _ => {
                        self.note_unknown(ty);
                        unknown_default
                    }
                }
            }
        }
    }

    fn note_unknown(&mut self, t: &str) {
        if !self.report.unknown_conditions.iter().any(|x| x == t) {
            self.report.unknown_conditions.push(t.to_string());
        }
    }

    fn file_condition_key(&self) -> &'static [&'static str] {
        match self.loader {
            Loader::NeoForge => &["neoforge:conditions"],
            Loader::Forge => &["forge:conditions", "conditions"],
            Loader::Fabric | Loader::Quilt => &["fabric:load_conditions"],
            Loader::Vanilla => &[],
        }
    }

    fn put(&mut self, rel: &str, bytes: Vec<u8>, merge_tags: bool) {
        let keys = self.file_condition_key();
        if !keys.is_empty() && bytes.windows(10).any(|w| w == b"conditions") {
            if let Some(v) = parse_json_lenient(&bytes) {
                let cond = keys.iter().find_map(|k| v.get(*k)).cloned();
                if let Some(c) = cond {
                    if !self.eval(&c, true) {
                        self.report.skipped_by_condition.push(rel.to_string());
                        return;
                    }
                }
            }
        }
        if merge_tags && is_tag(rel) {
            if let Some(old) = self.files.get(rel) {
                if let Some(m) = merge_tag(old, &bytes) {
                    self.files.insert(rel.to_string(), m.into());
                    return;
                }
            }
        }
        self.files.insert(rel.to_string(), bytes.into());
    }

    fn overlays_from_meta(&mut self, meta: &Value) -> Vec<String> {
        let mut out = Vec::new();
        let vanilla = meta.pointer("/overlays/entries").and_then(Value::as_array).cloned().unwrap_or_default();
        let neo = meta.pointer("/neoforge:overlays/entries").and_then(Value::as_array).cloned();
        let fabric = meta.pointer("/fabric:overlays/entries").and_then(Value::as_array).cloned().unwrap_or_default();
        let entries: Vec<(Value, &str)> = match self.loader {
            Loader::NeoForge | Loader::Forge => match neo {
                Some(n) => n.into_iter().map(|e| (e, "neoforge:conditions")).collect(),
                None => vanilla.into_iter().map(|e| (e, "")).collect(),
            },
            Loader::Fabric | Loader::Quilt => {
                vanilla.into_iter().map(|e| (e, "")).chain(fabric.into_iter().map(|e| (e, "condition"))).collect()
            }
            Loader::Vanilla => vanilla.into_iter().map(|e| (e, "")).collect(),
        };
        for (e, cond_key) in entries {
            let Some(dir) = e.get("directory").and_then(Value::as_str) else { continue };
            if (e.get("formats").is_some() || e.get("min_format").is_some()) && !format_matches(&e, self.data_format) {
                continue;
            }
            if !cond_key.is_empty() {
                if let Some(c) = e.get(cond_key).cloned() {
                    if !self.eval(&c, false) {
                        continue;
                    }
                }
            }
            out.push(dir.trim_matches('/').to_string());
        }
        out
    }

    /// Apply a pack located at `prefix` inside an archive (prefix "" = archive root).
    fn apply_zip<R: Read + Seek>(&mut self, z: &mut zip::ZipArchive<R>, prefix: &str, label: &str) -> usize {
        let overlays = {
            let meta = z.by_name(&format!("{prefix}pack.mcmeta")).ok().and_then(|mut e| {
                let mut b = Vec::new();
                e.read_to_end(&mut b).ok()?;
                parse_json_lenient(&b)
            });
            meta.map(|m| self.overlays_from_meta(&m)).unwrap_or_default()
        };
        // (index, rel path, overlay slot: 0 = base, i+1 = overlays[i])
        let mut hits: Vec<(usize, String, usize)> = Vec::new();
        for i in 0..z.len() {
            let Some(name) = z.name_for_index(i) else { continue };
            let Some(rest) = name.strip_prefix(prefix) else { continue };
            if rest.starts_with("data/") {
                if keep(rest) {
                    hits.push((i, rest.to_string(), 0));
                }
            } else if !overlays.is_empty() {
                if let Some((ov, r)) = rest.split_once('/') {
                    if let Some(slot) = overlays.iter().position(|o| o == ov) {
                        if keep(r) {
                            hits.push((i, r.to_string(), slot + 1));
                        }
                    }
                }
            }
        }
        hits.sort_by_key(|h| h.2);
        let n = hits.len();
        let mut used = vec![false; overlays.len()];
        for (i, rel, slot) in hits {
            let Ok(mut e) = z.by_index(i) else { continue };
            let mut b = Vec::with_capacity(e.size() as usize);
            if e.read_to_end(&mut b).is_err() {
                continue;
            }
            drop(e);
            if slot > 0 {
                used[slot - 1] = true;
            }
            self.put(&rel, b, slot == 0);
        }
        for (o, u) in overlays.iter().zip(used) {
            if u {
                self.report.overlays.push(format!("{label}#{o}"));
            }
        }
        self.report.layers.push(label.to_string());
        n
    }

    fn apply_dir(&mut self, root: &Path, label: &str) -> usize {
        let overlays = crate::util::read_json(&root.join("pack.mcmeta")).map(|m| self.overlays_from_meta(&m)).unwrap_or_default();
        let mut n = 0;
        let mut bases = vec![(root.to_path_buf(), true)];
        for o in &overlays {
            if root.join(o).join("data").is_dir() {
                bases.push((root.join(o), false));
                self.report.overlays.push(format!("{label}#{o}"));
            }
        }
        for (base, is_base) in bases {
            let mut files = Vec::new();
            let mut stack = vec![base.join("data")];
            while let Some(d) = stack.pop() {
                let Ok(rd) = std::fs::read_dir(&d) else { continue };
                for e in rd.flatten() {
                    let p = e.path();
                    if p.is_dir() {
                        stack.push(p);
                    } else if let Ok(rel) = p.strip_prefix(&base) {
                        let rel = rel.to_string_lossy().replace('\\', "/");
                        if keep(&rel) {
                            files.push((rel, p));
                        }
                    }
                }
            }
            files.sort();
            for (rel, p) in files {
                if let Ok(b) = std::fs::read(&p) {
                    self.put(&rel, b, is_base);
                    n += 1;
                }
            }
        }
        self.report.layers.push(label.to_string());
        n
    }

    /// Apply a pack on disk: folder, zip, or jar.
    fn apply_path(&mut self, p: &Path, label: &str) -> Result<usize> {
        if p.is_dir() {
            return Ok(self.apply_dir(p, label));
        }
        let f = std::fs::File::open(p).with_context(|| format!("open {}", p.display()))?;
        let mut z = zip::ZipArchive::new(std::io::BufReader::new(f)).with_context(|| format!("read zip {}", p.display()))?;
        // Zipped packs sometimes wrap everything in one top-level folder.
        let prefix = if z.index_for_name("pack.mcmeta").is_some() || z.file_names().any(|n| n.starts_with("data/")) {
            String::new()
        } else {
            z.file_names()
                .find_map(|n| n.strip_suffix("pack.mcmeta").filter(|d| d.matches('/').count() == 1).map(str::to_string))
                .unwrap_or_default()
        };
        Ok(self.apply_zip(&mut z, &prefix, label))
    }

    /// Apply a mod jar's own `data/` (or a built-in pack `dir` inside it, or a nested jar).
    fn apply_mod(&mut self, m: &ModInfo, builtin: Option<&str>) -> Result<usize> {
        let f = std::fs::File::open(&m.path).with_context(|| format!("open {}", m.path.display()))?;
        let mut z = zip::ZipArchive::new(std::io::BufReader::new(f))?;
        let fname = m.path.file_name().unwrap_or_default().to_string_lossy().into_owned();
        if let Some(entry) = &m.nested {
            let mut b = Vec::new();
            z.by_name(entry)?.read_to_end(&mut b)?;
            let mut nz = zip::ZipArchive::new(std::io::Cursor::new(b))?;
            let label = format!("mod {} ({fname}!/{entry})", m.id);
            return Ok(self.apply_zip(&mut nz, "", &label));
        }
        match builtin {
            Some(dir) => {
                let label = format!("mod {} pack {dir} ({fname})", m.id);
                Ok(self.apply_zip(&mut z, &format!("{}/", dir.trim_end_matches('/')), &label))
            }
            None => {
                let label = format!("mod {} ({fname})", m.id);
                Ok(self.apply_zip(&mut z, "", &label))
            }
        }
    }
}

enum Source<'p> {
    Vanilla,
    VanillaFeature(String),
    AllMods,
    Mod(&'p ModInfo),
    Builtin(&'p ModInfo, String),
    Path(PathBuf),
    /// Known but carries no worldgen data (skip silently).
    Nothing,
    Unresolved,
}

/// Build the layered worldgen datapack for a profile (and optionally a specific world).
pub fn build_datapack(profile: &Profile, world: Option<&WorldInfo>, cache: &Path) -> Result<DataPack> {
    Ok(build_datapack_report(profile, world, cache)?.0)
}

pub fn build_datapack_report(profile: &Profile, world: Option<&WorldInfo>, cache: &Path) -> Result<(DataPack, BuildReport)> {
    let vjar = crate::vanilla::vanilla_jar(&profile.mc_version, cache)?;
    let mut b = Builder::new(profile.loader, &profile.game_dir);

    // Enabled top-level mods, deterministic order (mod id, then file name).
    let mut mods: Vec<&ModInfo> = profile.mods.iter().filter(|m| m.enabled).collect();
    mods.sort_by(|a, c| (a.nested.is_some(), &a.id, &a.path, &a.nested).cmp(&(c.nested.is_some(), &c.id, &c.path, &c.nested)));
    for m in &mods {
        b.loaded.insert(m.id.clone());
        b.loaded.extend(m.provides.iter().cloned());
    }
    let mods_with_data: Vec<&ModInfo> = mods.iter().copied().filter(|m| !m.worldgen.is_empty()).collect();

    // Vanilla.
    let vf = std::fs::File::open(&vjar).with_context(|| format!("open {}", vjar.display()))?;
    let mut vz = zip::ZipArchive::new(std::io::BufReader::new(vf))?;
    let version_json = vz.by_name("version.json").ok().and_then(|mut e| {
        let mut v = Vec::new();
        e.read_to_end(&mut v).ok()?;
        Some(v)
    });
    if let Some(v) = version_json.as_deref().and_then(|v| serde_json::from_slice::<Value>(v).ok()) {
        let pv = v.get("pack_version");
        b.data_format = match pv {
            Some(Value::Number(n)) => (n.as_u64().unwrap_or(0) as u32, 0),
            Some(p) => (
                p.get("data").or_else(|| p.get("data_major")).and_then(Value::as_u64).unwrap_or(0) as u32,
                p.get("data_minor").and_then(Value::as_u64).unwrap_or(0) as u32,
            ),
            None => (0, 0),
        };
    }
    let feature_packs: HashSet<String> = vz
        .file_names()
        .filter_map(|n| n.strip_prefix("data/minecraft/datapacks/").and_then(|r| r.strip_suffix("/pack.mcmeta")))
        .map(str::to_string)
        .collect();

    let globals = global_packs(&profile.game_dir);
    let pack_name = |p: &Path| p.file_name().unwrap_or_default().to_string_lossy().into_owned();
    let world_packs: Vec<PathBuf> = world.map(|w| w.datapacks.clone()).unwrap_or_default();

    let find_mod = |id: &str| -> Option<&ModInfo> {
        mods.iter().copied().find(|m| m.id == id).or_else(|| mods.iter().copied().find(|m| m.nested.is_none() && m.provides.iter().any(|p| p == id)))
    };
    let resolve = |id: &str| -> Source {
        if id == "vanilla" {
            return Source::Vanilla;
        }
        if feature_packs.contains(id) {
            return Source::VanillaFeature(id.to_string());
        }
        if let Some(name) = id.strip_prefix("file/") {
            if let Some(p) = world_packs.iter().find(|p| pack_name(p) == name) {
                return Source::Path(p.clone());
            }
            if let Some(p) = globals.iter().find(|p| pack_name(p) == name) {
                return Source::Path(p.clone());
            }
            return Source::Unresolved;
        }
        if matches!(id, "mod_data" | "mod_resources" | "fabric" | "Fabric Mods" | "quilt") {
            return Source::AllMods;
        }
        let builtin = |_m: &ModInfo, bp: &crate::BuiltinPack| -> bool { !bp.worldgen.is_empty() };
        let id2 = id.strip_prefix("mod/").unwrap_or(id);
        if let Some((ns, path)) = id2.split_once(':') {
            let p = path.trim_matches('/');
            let candidates = find_mod(ns).into_iter().chain(mods.iter().copied());
            for m in candidates {
                if let Some(bp) = m.builtin_packs.iter().find(|bp| bp.dir == p || bp.name == p || bp.dir.ends_with(&format!("/{p}"))) {
                    return if builtin(m, bp) { Source::Builtin(m, bp.dir.clone()) } else { Source::Nothing };
                }
            }
            // e.g. `create:dynamic_data`, `cristellib:runtime_pack`: generated at runtime.
            return Source::Unresolved;
        }
        if let Some(m) = find_mod(id2) {
            if let Some(bp) = m.builtin_packs.iter().find(|bp| bp.name == id2) {
                return if builtin(m, bp) { Source::Builtin(m, bp.dir.clone()) } else { Source::Nothing };
            }
            return if m.worldgen.is_empty() { Source::Nothing } else { Source::Mod(m) };
        }
        for m in &mods {
            if let Some(bp) = m.builtin_packs.iter().find(|bp| bp.name == id2) {
                return if builtin(m, bp) { Source::Builtin(m, bp.dir.clone()) } else { Source::Nothing };
            }
        }
        let last = id2.rsplit('/').next().unwrap_or(id2);
        if let Some(p) = globals.iter().find(|p| pack_name(p) == last || pack_name(p).trim_end_matches(".zip") == last) {
            return Source::Path(p.clone());
        }
        Source::Unresolved
    };

    let mut applied_mods: HashSet<*const ModInfo> = HashSet::new();
    let mut applied_paths: HashSet<PathBuf> = HashSet::new();
    let vlabel = format!("vanilla {} ({})", profile.mc_version, vjar.display());

    let apply_all_mods = |b: &mut Builder, applied: &mut HashSet<*const ModInfo>| {
        for m in &mods_with_data {
            if applied.insert(*m as *const _) {
                if let Err(e) = b.apply_mod(m, None) {
                    log::warn!("{e:#}");
                }
            }
        }
    };

    let listed: Vec<String> = world.map(|w| w.enabled_packs.clone()).unwrap_or_default();
    let disabled: HashSet<String> = world.map(|w| w.disabled_packs.iter().cloned().collect()).unwrap_or_default();

    if listed.is_empty() {
        // Default order.
        b.apply_zip(&mut vz, "", &vlabel);
        apply_all_mods(&mut b, &mut applied_mods);
        // Built-in packs named after their mod are conventionally always-on (e.g. tectonic/tectonic).
        for m in &mods {
            for bp in m.builtin_packs.iter().filter(|bp| bp.name == m.id && !bp.worldgen.is_empty()) {
                if let Err(e) = b.apply_mod(m, Some(&bp.dir)) {
                    log::warn!("{e:#}");
                }
            }
        }
        for g in &globals {
            if let Err(e) = b.apply_path(g, &format!("global {}", g.display())) {
                log::warn!("{e:#}");
            }
        }
        for p in &world_packs {
            if let Err(e) = b.apply_path(p, &format!("world {}", p.display())) {
                log::warn!("{e:#}");
            }
        }
    } else {
        // Exactly the world's pack list; mods not referenced by any id are added after vanilla.
        let referenced_mods: HashSet<*const ModInfo> = listed
            .iter()
            .filter_map(|id| match resolve(id) {
                Source::Mod(m) => Some(m as *const _),
                _ => None,
            })
            .collect();
        let has_all = listed.iter().any(|id| matches!(resolve(id), Source::AllMods));
        for id in &listed {
            match resolve(id) {
                Source::Vanilla => {
                    b.apply_zip(&mut vz, "", &vlabel);
                    if !has_all {
                        for m in &mods_with_data {
                            if !referenced_mods.contains(&(*m as *const _)) && !disabled.contains(&m.id) && applied_mods.insert(*m as *const _) {
                                b.report.auto_added.push(format!("mod {}", m.id));
                                if let Err(e) = b.apply_mod(m, None) {
                                    log::warn!("{e:#}");
                                }
                            }
                        }
                    }
                }
                Source::VanillaFeature(name) => {
                    let label = format!("vanilla feature pack {name}");
                    b.apply_zip(&mut vz, &format!("data/minecraft/datapacks/{name}/"), &label);
                }
                Source::AllMods => apply_all_mods(&mut b, &mut applied_mods),
                Source::Mod(m) => {
                    if applied_mods.insert(m as *const _) {
                        if let Err(e) = b.apply_mod(m, None) {
                            log::warn!("{e:#}");
                        }
                    }
                }
                Source::Builtin(m, dir) => {
                    if let Err(e) = b.apply_mod(m, Some(&dir)) {
                        log::warn!("{e:#}");
                    }
                }
                Source::Path(p) => {
                    if applied_paths.insert(p.clone()) {
                        let label = format!("pack {id} ({})", p.display());
                        if let Err(e) = b.apply_path(&p, &label) {
                            log::warn!("{e:#}");
                        }
                    }
                }
                Source::Nothing => {}
                Source::Unresolved => b.report.unresolved.push(id.clone()),
            }
        }
        if b.report.layers.is_empty() {
            // List without "vanilla" (shouldn't happen) — still need the base.
            b.apply_zip(&mut vz, "", &vlabel);
        }
        // Global packs (force-loaded by Paxi/Open Loader/Global Packs/KubeJS) not in the list.
        for g in &globals {
            if !applied_paths.contains(g) {
                b.report.auto_added.push(format!("global {}", pack_name(g)));
                if let Err(e) = b.apply_path(g, &format!("global {}", g.display())) {
                    log::warn!("{e:#}");
                }
            }
        }
        // New world datapacks are auto-enabled by the game unless explicitly disabled.
        for p in &world_packs {
            let id = format!("file/{}", pack_name(p));
            if !applied_paths.contains(p) && !disabled.contains(&id) && !listed.contains(&id) {
                b.report.auto_added.push(id.clone());
                if let Err(e) = b.apply_path(p, &format!("world {}", p.display())) {
                    log::warn!("{e:#}");
                }
            }
        }
    }

    let mut dp = DataPack::new();
    if let Some(v) = &version_json {
        dp.set_version_json(v);
    }
    let files = std::mem::take(&mut b.files);
    for (k, v) in files {
        dp.insert(&k, v.to_vec());
    }
    // Reserved `mcap/` paths for the generator: loaded mod ids (code-side worldgen changes such
    // as mixins depend on them) and resolved configs of mods whose code reads config at worldgen.
    let mut loaded: Vec<&String> = b.loaded.iter().collect();
    loaded.sort();
    if let Ok(v) = serde_json::to_vec(&loaded) {
        dp.insert("mcap/loaded_mods.json", v);
    }
    for ns in ["tectonic", "lithostitched", "terralith", "vanillabackport"] {
        if b.loaded.contains(ns) {
            if let Some(cfg) = b.config(ns) {
                if let Ok(v) = serde_json::to_vec(&cfg) {
                    dp.insert(&format!("mcap/config/{ns}.json"), v);
                }
            }
        }
    }
    dp.layers = b.report.layers.clone();
    b.report.file_count = dp.file_count();
    Ok((dp, b.report))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn tag_merge() {
        let a = br#"{"values":["a","b"]}"#;
        let m = merge_tag(a, br#"{"values":["b","c"]}"#).unwrap();
        let v: Value = serde_json::from_slice(&m).unwrap();
        assert_eq!(v["values"], json!(["a", "b", "c"]));
        assert!(merge_tag(a, br#"{"replace":true,"values":["z"]}"#).is_none());
    }

    #[test]
    fn formats() {
        assert!(format_matches(&json!({"formats":[82,999]}), (121, 0)));
        assert!(!format_matches(&json!({"formats":[82,999]}), (48, 0)));
        assert!(format_matches(&json!({"formats":{"min_inclusive":22,"max_inclusive":1000}}), (48, 0)));
        assert!(format_matches(&json!({"min_format":[121,0],"max_format":121}), (121, 3)));
        assert!(!format_matches(&json!({"min_format":[121,1]}), (121, 0)));
    }

    #[test]
    fn conditions() {
        let dir = std::env::temp_dir().join(format!("mcap-cond-{}", std::process::id()));
        std::fs::create_dir_all(dir.join("config")).unwrap();
        std::fs::write(dir.join("config/tectonic.json"), "{ // c\n \"caves\": {\"carvers_enabled\": false, \"ore_fix\": true}}").unwrap();
        let mut b = Builder::new(Loader::NeoForge, &dir);
        b.loaded.insert("terralith".into());
        assert!(b.eval(&json!([{"type":"neoforge:mod_loaded","modid":"terralith"}]), false));
        assert!(!b.eval(&json!({"type":"neoforge:not","value":{"type":"neoforge:mod_loaded","modid":"terralith"}}), false));
        assert!(b.eval(&json!({"type":"tectonic:config","key":"ore_fix"}), false));
        assert!(b.eval(&json!({"type":"tectonic:config","key":"no_carvers"}), false));
        assert!(!b.eval(&json!({"type":"tectonic:config","key":"ultrasmooth"}), false));
        assert!(b.eval(&json!({"condition":"fabric:all_mods_loaded","values":["minecraft","terralith"]}), false));
        assert!(!b.eval(&json!({"type":"tectonic:config","key":"ore_fix","invert":true}), false));
        std::fs::write(dir.join("config/lithostitched.json"), "{\"breaks_seed_parity\": false, \"enable_debug_suite\": true}").unwrap();
        assert!(!b.eval(&json!({"type":"apollib:config","key":"lithostitched:breaks_seed_parity"}), false));
        assert!(b.eval(&json!({"type":"apollib:config","key":"lithostitched:debug_suite"}), false));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
