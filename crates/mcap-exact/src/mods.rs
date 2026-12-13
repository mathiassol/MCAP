//! Mod metadata scanning, client-only filtering, crash-log culprit detection and
//! worldgen-datapack extraction (for the vanilla fallback).

use crate::Loader;
use anyhow::Result;
use regex::Regex;
use std::collections::{BTreeSet, HashMap, HashSet};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::LazyLock;

/// Well-known mods that only work on the client (or are pointless/harmful on a headless
/// generation server). Matched against every mod id a jar declares.
pub const CLIENT_ONLY_IDS: &[&str] = &[
    "sodium", "sodium_extra", "sodiumextra", "reeses_sodium_options", "reeses-sodium-options", "sodiumdynamiclights",
    "iris", "oculus", "embeddium", "rubidium", "magnesium", "indium", "immediatelyfast", "entityculling",
    "modmenu", "controlling", "searchables", "betterthirdperson", "chat_heads", "skinlayers3d", "continuity",
    "lambdynlights", "lambdynlights_runtime", "lambdynamiclights", "ryoamiclights", "entity_model_features",
    "entity_texture_features", "notenoughanimations", "firstperson", "firstpersonmod", "badoptimizations",
    "modelfix", "betterf3", "zoomify", "ok_zoomer", "logical_zoom", "fabricskyboxes", "nicer_skies",
    "cullleaves", "cull_leaves", "moreculling", "enhancedblockentities", "dynamic_fps", "dynamicfps",
    "fpsreducer", "betterclouds", "cit_resewn", "animatica", "polytone", "chunkanimator", "chunk_animator",
    "ears", "figura", "essential", "legendarytooltips", "equipmentcompare", "particle_rain", "visuality",
    "fallingleaves", "falling_leaves", "ambientsounds", "presencefootsteps", "sound_physics_remastered",
    "auditory", "extrasounds", "euphoria_patcher", "mousetweaks", "betterbiomereblend", "xaerominimap",
    "xaeroworldmap", "xaerominimapfair", "enhanced_attack_indicator", "tooltipfix", "spawnanimations",
    "blur", "seamless_loading_screen", "loadingscreentips", "smoothscrollingeverywhere", "smoothswapping",
    "itemborders", "borderlessmining", "fancymenu", "drippyloadingscreen", "konkrete", "watermedia",
    "resourcepackoverrides", "packmenu", "craftpresence", "simplediscordrpc", "mru", "satin", "flywheel_client",
    "distanthorizons", "voxy", "bobby", "nvidium", "c2me_client_uncapvd", "debugify", "exordium",
];

#[derive(Clone, Debug, Default)]
pub struct ModJar {
    pub path: PathBuf,
    pub file: String,
    pub ids: Vec<String>,
    pub names: Vec<String>,
    pub fabric_env: Option<String>,
    pub has_fabric: bool,
    pub has_quilt: bool,
    pub has_neoforge_toml: bool,
    pub has_forge_toml: bool,
    pub client_side_only: bool,
    pub depends: Vec<String>,
    /// Ids of jar-in-jar nested mods (satisfy dependencies; used for crash attribution).
    pub provides: Vec<String>,
    pub mixin_configs: Vec<String>,
    pub packages: Vec<String>,
    pub worldgen_data: bool,
}

impl ModJar {
    pub fn label(&self) -> String {
        match self.ids.first() {
            Some(id) => format!("{id} ({})", self.file),
            None => self.file.clone(),
        }
    }
}

/// Mod ids declared by a nested (jar-in-jar) archive.
fn nested_ids(bytes: Vec<u8>) -> Vec<String> {
    let mut out = Vec::new();
    let Ok(mut z) = zip::ZipArchive::new(std::io::Cursor::new(bytes)) else { return out };
    if let Some(j) = read_entry(&mut z, "fabric.mod.json").and_then(|s| lenient_json(&s)) {
        out.extend(j["id"].as_str().map(String::from));
        if let Some(p) = j["provides"].as_array() {
            out.extend(p.iter().filter_map(|x| x.as_str().map(String::from)));
        }
    }
    if let Some(j) = read_entry(&mut z, "quilt.mod.json").and_then(|s| lenient_json(&s)) {
        out.extend(j["quilt_loader"]["id"].as_str().map(String::from));
    }
    for t in ["META-INF/neoforge.mods.toml", "META-INF/mods.toml"] {
        if let Some(s) = read_entry(&mut z, t) {
            let mut m = ModJar::default();
            parse_mods_toml(&s, &mut m);
            out.extend(m.ids);
        }
    }
    out
}

fn read_entry<R: Read + std::io::Seek>(z: &mut zip::ZipArchive<R>, name: &str) -> Option<String> {
    let mut e = z.by_name(name).ok()?;
    let mut b = Vec::new();
    e.read_to_end(&mut b).ok()?;
    Some(String::from_utf8_lossy(&b).into_owned())
}

/// Lenient JSON parse (mod authors put raw newlines/tabs inside strings).
fn lenient_json(s: &str) -> Option<serde_json::Value> {
    let s = s.trim_start_matches('\u{feff}');
    serde_json::from_str(s).ok().or_else(|| {
        let cleaned: String = s.chars().map(|c| if c == '\n' || c == '\r' || c == '\t' { ' ' } else { c }).collect();
        serde_json::from_str(&cleaned).ok()
    })
}

const PLATFORM_IDS: &[&str] = &["minecraft", "java", "fabricloader", "fabric", "neoforge", "forge", "quilt_loader", "quilted_fabric_api"];

pub fn scan_jar(path: &Path) -> Result<ModJar> {
    let f = std::fs::File::open(path)?;
    let mut z = zip::ZipArchive::new(f)?;
    let mut m = ModJar { path: path.to_path_buf(), file: path.file_name().unwrap().to_string_lossy().into_owned(), ..Default::default() };
    let mut pkgs = BTreeSet::new();
    for i in 0..z.len() {
        let Ok(e) = z.by_index_raw(i) else { continue };
        let n = e.name();
        if let Some(rest) = n.strip_prefix("data/") {
            // data/<ns>/worldgen/... or data/minecraft/dimension...
            let mut it = rest.splitn(3, '/');
            let _ns = it.next();
            if let Some(kind) = it.next() {
                if kind == "worldgen" || kind == "dimension" || kind == "dimension_type" {
                    m.worldgen_data = true;
                }
            }
        }
        if n.ends_with(".class") && !n.starts_with("META-INF/") {
            let parts: Vec<&str> = n.split('/').collect();
            if parts.len() >= 2 {
                let depth = (parts.len() - 1).min(3);
                pkgs.insert(parts[..depth].join("."));
            }
        }
    }
    m.packages = pkgs.into_iter().collect();

    if let Some(s) = read_entry(&mut z, "fabric.mod.json") {
        m.has_fabric = true;
        if let Some(j) = lenient_json(&s) {
            if let Some(id) = j["id"].as_str() {
                m.ids.push(id.to_string());
            }
            if let Some(n) = j["name"].as_str() {
                m.names.push(n.to_string());
            }
            m.fabric_env = j["environment"].as_str().map(str::to_string);
            if let Some(d) = j["depends"].as_object() {
                m.depends.extend(d.keys().cloned());
            }
            if let Some(a) = j["mixins"].as_array() {
                for x in a {
                    if let Some(s) = x.as_str() {
                        m.mixin_configs.push(s.to_string());
                    } else if let Some(s) = x["config"].as_str() {
                        m.mixin_configs.push(s.to_string());
                    }
                }
            }
            if let Some(p) = j["provides"].as_array() {
                m.ids.extend(p.iter().filter_map(|x| x.as_str().map(String::from)));
            }
        }
    }
    if let Some(s) = read_entry(&mut z, "quilt.mod.json") {
        m.has_quilt = true;
        if let Some(j) = lenient_json(&s) {
            let ql = &j["quilt_loader"];
            if let Some(id) = ql["id"].as_str() {
                if !m.ids.iter().any(|x| x == id) {
                    m.ids.insert(0, id.to_string());
                }
            }
            if let Some(n) = ql["metadata"]["name"].as_str() {
                m.names.push(n.to_string());
            }
            if let Some(env) = j["minecraft"]["environment"].as_str() {
                m.fabric_env = Some(env.to_string());
            }
            if let Some(d) = ql["depends"].as_array() {
                for x in d {
                    if let Some(s) = x.as_str() {
                        m.depends.push(s.to_string());
                    } else if let Some(s) = x["id"].as_str() {
                        if !x["optional"].as_bool().unwrap_or(false) {
                            m.depends.push(s.to_string());
                        }
                    }
                }
            }
            match &j["mixin"] {
                serde_json::Value::String(s) => m.mixin_configs.push(s.clone()),
                serde_json::Value::Array(a) => m.mixin_configs.extend(a.iter().filter_map(|x| x.as_str().map(String::from))),
                _ => {}
            }
        }
    }
    for (name, neo) in [("META-INF/neoforge.mods.toml", true), ("META-INF/mods.toml", false)] {
        if let Some(s) = read_entry(&mut z, name) {
            if neo {
                m.has_neoforge_toml = true;
            } else {
                m.has_forge_toml = true;
            }
            parse_mods_toml(&s, &mut m);
        }
    }
    // Jar-in-jar: ids of nested mods (fabric `META-INF/jars`, NeoForge/Forge `META-INF/jarjar`).
    let nested: Vec<String> = z
        .file_names()
        .filter(|n| (n.starts_with("META-INF/jars/") || n.starts_with("META-INF/jarjar/")) && n.ends_with(".jar"))
        .map(String::from)
        .collect();
    for n in nested {
        let mut b = Vec::new();
        if let Ok(mut e) = z.by_name(&n) {
            if e.size() < 64 << 20 && e.read_to_end(&mut b).is_ok() {
                for id in nested_ids(b) {
                    if !m.ids.contains(&id) && !m.provides.contains(&id) {
                        m.provides.push(id);
                    }
                }
            }
        }
    }
    m.depends.retain(|d| !PLATFORM_IDS.contains(&d.as_str()) && !d.starts_with("fabric-") && !d.starts_with("fabric_"));
    m.depends.sort();
    m.depends.dedup();
    Ok(m)
}

fn toml_value(v: &str) -> String {
    let v = v.trim();
    let v = if let Some(i) = find_unquoted_hash(v) { v[..i].trim() } else { v };
    v.trim_matches('"').trim_matches('\'').to_string()
}

fn find_unquoted_hash(s: &str) -> Option<usize> {
    let mut q: Option<char> = None;
    for (i, c) in s.char_indices() {
        match q {
            Some(x) if c == x => q = None,
            Some(_) => {}
            None if c == '"' || c == '\'' => q = Some(c),
            None if c == '#' => return Some(i),
            None => {}
        }
    }
    None
}

/// Line-based mods.toml reader (tolerant of the many slightly-broken files in the wild).
fn parse_mods_toml(s: &str, m: &mut ModJar) {
    #[derive(PartialEq)]
    enum Sec {
        Top,
        Mods,
        Dep,
        Mixins,
        Other,
    }
    struct Dep {
        id: String,
        required: bool,
        client: bool,
    }
    let mut sec = Sec::Top;
    let mut deps: Vec<Dep> = Vec::new();
    for raw in s.lines() {
        let line = raw.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        if line.starts_with('[') {
            sec = if line.starts_with("[[mods]]") {
                Sec::Mods
            } else if line.starts_with("[[dependencies.") {
                deps.push(Dep { id: String::new(), required: false, client: false });
                Sec::Dep
            } else if line.starts_with("[[mixins]]") {
                Sec::Mixins
            } else {
                Sec::Other
            };
            continue;
        }
        let Some((k, v)) = line.split_once('=') else { continue };
        let k = k.trim().trim_matches('"');
        let v = toml_value(v);
        match sec {
            Sec::Top if k == "clientSideOnly" && v == "true" => m.client_side_only = true,
            Sec::Mods if k == "modId" => {
                if !m.ids.contains(&v) {
                    m.ids.push(v)
                }
            }
            Sec::Mods if k == "displayName" => m.names.push(v),
            Sec::Dep => {
                let d = deps.last_mut().unwrap();
                match k {
                    "modId" => d.id = v,
                    "mandatory" => d.required = v == "true",
                    "type" => d.required = v.eq_ignore_ascii_case("required"),
                    "side" => d.client = v.eq_ignore_ascii_case("CLIENT"),
                    _ => {}
                }
            }
            Sec::Mixins if k == "config" => m.mixin_configs.push(v),
            _ => {}
        }
    }
    for d in deps {
        if d.required && !d.client && !d.id.is_empty() {
            m.depends.push(d.id);
        }
    }
}

/// Scan all jars (in parallel-ish order, errors become empty entries).
pub fn scan_all(paths: &[PathBuf]) -> Vec<ModJar> {
    let mut out: Vec<ModJar> = Vec::with_capacity(paths.len());
    let chunks: Vec<Vec<PathBuf>> = paths.chunks(paths.len().div_ceil(8).max(1)).map(|c| c.to_vec()).collect();
    let handles: Vec<_> = chunks
        .into_iter()
        .map(|c| {
            std::thread::spawn(move || {
                c.into_iter()
                    .map(|p| {
                        scan_jar(&p).unwrap_or_else(|_| ModJar {
                            file: p.file_name().unwrap_or_default().to_string_lossy().into_owned(),
                            path: p,
                            ..Default::default()
                        })
                    })
                    .collect::<Vec<_>>()
            })
        })
        .collect();
    for h in handles {
        out.extend(h.join().unwrap_or_default());
    }
    out
}

/// Static pre-filter. Returns `(index, reason)` for every jar to leave out.
pub fn prefilter(mods: &[ModJar], loader: Loader, mc: &str) -> Vec<(usize, String)> {
    let mut out = Vec::new();
    let neo_toml_required = loader == Loader::NeoForge && crate::mojang::at_least(mc, (1, 20, 5));
    for (i, m) in mods.iter().enumerate() {
        let reason = if matches!(loader, Loader::Fabric | Loader::Quilt) && !m.has_fabric && !m.has_quilt {
            if m.has_forge_toml || m.has_neoforge_toml { Some("not a Fabric/Quilt mod".to_string()) } else { None }
        } else if loader == Loader::Fabric && m.has_quilt && !m.has_fabric {
            Some("Quilt-only mod".into())
        } else if loader == Loader::NeoForge && !m.has_neoforge_toml && (!m.has_forge_toml || neo_toml_required) {
            if m.has_fabric || m.has_quilt || m.has_forge_toml { Some("not a NeoForge mod".into()) } else { None }
        } else if loader == Loader::Forge && !m.has_forge_toml {
            if m.has_fabric || m.has_quilt || m.has_neoforge_toml { Some("not a Forge mod".into()) } else { None }
        } else {
            None
        };
        let reason = reason.or_else(|| {
            if matches!(loader, Loader::Fabric | Loader::Quilt) && m.fabric_env.as_deref() == Some("client") {
                return Some("client-only (fabric.mod.json environment=client)".into());
            }
            if m.client_side_only {
                return Some("client-only (mods.toml clientSideOnly=true)".into());
            }
            if let Some(id) = m.ids.iter().find(|id| CLIENT_ONLY_IDS.contains(&id.as_str())) {
                return Some(if id == "distanthorizons" || id == "voxy" || id == "bobby" {
                    format!("not needed on a generation server ({id})")
                } else {
                    format!("known client-only mod ({id})")
                });
            }
            None
        });
        if let Some(r) = reason {
            out.push((i, r));
        }
    }
    out
}

/// Exclude every enabled mod that hard-depends on an id that is only provided by excluded mods.
/// Missing dependencies never pull anything in; they are only reported.
pub fn cascade(mods: &[ModJar], enabled: &[bool]) -> Vec<(usize, String)> {
    let mut enabled = enabled.to_vec();
    let mut out = Vec::new();
    loop {
        let mut provided: HashSet<&str> = HashSet::new();
        let mut excluded_ids: HashSet<&str> = HashSet::new();
        for (i, m) in mods.iter().enumerate() {
            for id in m.ids.iter().chain(&m.provides) {
                if enabled[i] {
                    provided.insert(id);
                } else {
                    excluded_ids.insert(id);
                }
            }
        }
        let mut changed = false;
        for (i, m) in mods.iter().enumerate() {
            if !enabled[i] {
                continue;
            }
            if let Some(d) = m.depends.iter().find(|d| excluded_ids.contains(d.as_str()) && !provided.contains(d.as_str())) {
                enabled[i] = false;
                out.push((i, format!("depends on excluded mod {d}")));
                changed = true;
            }
        }
        if !changed {
            return out;
        }
    }
}

/// Hard dependencies that no jar in the set provides (reported, never downloaded).
pub fn missing_deps(mods: &[ModJar], enabled: &[bool]) -> Vec<String> {
    let all: HashSet<&str> = mods.iter().flat_map(|m| m.ids.iter().chain(&m.provides).map(String::as_str)).collect();
    let mut out = BTreeSet::new();
    for (i, m) in mods.iter().enumerate() {
        if enabled[i] {
            for d in &m.depends {
                if !all.contains(d.as_str()) {
                    out.insert(format!("{} needs {d}", m.ids.first().unwrap_or(&m.file)));
                }
            }
        }
    }
    out.into_iter().collect()
}

static STRIP_FMT: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"§.|\x1b\[[0-9;]*m").unwrap());
static RE_FABRIC_REQ: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"Mod '[^']*' \(([\w\-.]+)\) \S+ (?:requires|is incompatible with|breaks|conflicts with)").unwrap());
static RE_REQUESTED_BY: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"Requested by: '?([\w\-.]+)'?").unwrap());
static RE_MOD_REQUIRES: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"Mod ([\w\-. ]+?) (?:requires|only supports)").unwrap());
static RE_FAILED_LOAD: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"\(([\w\-.]+)\) (?:has failed to load correctly|encountered an error)").unwrap());
static RE_MOD_SECTION: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"-- (?:MOD|Mod loading issue for:) ([\w\-.]+) --").unwrap());
static RE_MODID_KV: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?:Failed to create mod instance\. ModID: |ModID: |mod id |Mod ID: )'?([\w\-.]+)").unwrap());
static RE_MIXIN_MOD: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?:Mixin apply for mod|from mod|provided by) '?([\w\-.]+)'?").unwrap());
static RE_MIXIN_CFG: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"([\w\-.]+\.json):[\w$.]+").unwrap());
static RE_QUIET_LEVEL: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^\[[^\]]*\] \[[^\]]*/(?:WARN|INFO|DEBUG|TRACE)\]").unwrap());
static RE_SUSPECTED: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"Suspected Mods?: (.+)").unwrap());
static RE_PAREN_ID: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\(([\w\-.]+)\)").unwrap());
static RE_FRAME: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^\s*at (?:[\w\-. ]+/)?(?:([\w\-.]+)@[^/\s]+/)?([\w$.]+)\.[\w$<>]+\(").unwrap());
static RE_EXCEPTION: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?:^|Caused by: |Exception in thread .*? )([\w$.]+(?:Exception|Error|Throwable))\b").unwrap()
});

const LIB_PREFIXES: &[&str] = &[
    "java.", "javax.", "jdk.", "sun.", "com.sun.", "net.minecraft.", "com.mojang.", "net.neoforged.", "net.minecraftforge.",
    "cpw.mods.", "net.fabricmc.", "org.spongepowered.", "org.quiltmc.", "com.google.", "org.apache.", "it.unimi.",
    "io.netty.", "org.slf4j.", "com.llamalad7.", "kotlin.", "kotlinx.", "org.objectweb.", "org.jetbrains.", "joptsimple.",
    "oshi.", "org.lwjgl.", "com.electronwill.", "org.openjdk.", "MC-BOOTSTRAP", "TRANSFORMER",
];
const PLATFORM_FRAME_IDS: &[&str] = &["minecraft", "neoforge", "forge", "fml_loader", "fml", "java.base", "mixin", "loader"];

/// Identify the mods responsible for a failed server start from log + crash report text.
/// Returns `(index, evidence)`; only enabled mods are returned.
pub fn find_culprits(text: &str, mods: &[ModJar], enabled: &[bool]) -> Vec<(usize, String)> {
    let text = STRIP_FMT.replace_all(text, "");
    let mut by_id: HashMap<String, usize> = HashMap::new();
    let mut by_name: HashMap<String, usize> = HashMap::new();
    let mut by_mixin: HashMap<String, usize> = HashMap::new();
    for (i, m) in mods.iter().enumerate() {
        if !enabled[i] {
            continue;
        }
        for id in &m.ids {
            by_id.entry(id.to_ascii_lowercase()).or_insert(i);
        }
        for n in &m.names {
            by_name.entry(n.to_ascii_lowercase()).or_insert(i);
        }
        for c in &m.mixin_configs {
            by_mixin.entry(c.clone()).or_insert(i);
        }
    }
    // Nested (jar-in-jar) ids map to their container, but never shadow a top-level id.
    for (i, m) in mods.iter().enumerate() {
        if enabled[i] {
            for id in &m.provides {
                by_id.entry(id.to_ascii_lowercase()).or_insert(i);
            }
        }
    }
    let lookup = |s: &str| -> Option<usize> {
        let k = s.trim().trim_matches(|c| c == '\'' || c == '"' || c == '`').to_ascii_lowercase();
        by_id.get(&k).or_else(|| by_name.get(&k)).copied()
    };
    let mut found: Vec<(usize, String)> = Vec::new();
    let add = |i: usize, why: String, found: &mut Vec<(usize, String)>| {
        if !found.iter().any(|(j, _)| *j == i) {
            found.push((i, why));
        }
    };
    for line in text.lines() {
        // Warnings (e.g. optional compat mixins whose target mod is absent) are not crash causes.
        if RE_QUIET_LEVEL.is_match(line) {
            continue;
        }
        for re in [&*RE_FABRIC_REQ, &*RE_REQUESTED_BY, &*RE_FAILED_LOAD, &*RE_MOD_SECTION, &*RE_MODID_KV, &*RE_MIXIN_MOD] {
            for c in re.captures_iter(line) {
                if let Some(i) = lookup(&c[1]) {
                    add(i, line.trim().chars().take(200).collect(), &mut found);
                }
            }
        }
        if let Some(c) = RE_MOD_REQUIRES.captures(line) {
            if let Some(i) = lookup(&c[1]) {
                add(i, line.trim().chars().take(200).collect(), &mut found);
            }
        }
        if line.contains("Mixin") || line.contains("mixin") || line.contains("@Mixin") {
            for c in RE_MIXIN_CFG.captures_iter(line) {
                if let Some(&i) = by_mixin.get(&c[1]) {
                    add(i, line.trim().chars().take(200).collect(), &mut found);
                }
            }
        }
        if let Some(c) = RE_SUSPECTED.captures(line) {
            for p in RE_PAREN_ID.captures_iter(&c[1]) {
                if let Some(i) = lookup(&p[1]) {
                    add(i, line.trim().chars().take(200).collect(), &mut found);
                }
            }
        }
    }
    if !found.is_empty() {
        return found;
    }
    // Fallback: stack frames of the exceptions. Prefer the first mod frame of each exception.
    let mut prefixes: Vec<(&str, usize)> = Vec::new();
    for (i, m) in mods.iter().enumerate() {
        if enabled[i] {
            for p in &m.packages {
                if !LIB_PREFIXES.iter().any(|l| p.starts_with(l.trim_end_matches('.'))) {
                    prefixes.push((p.as_str(), i));
                }
            }
        }
    }
    let owner = |class: &str| -> Option<usize> {
        if LIB_PREFIXES.iter().any(|l| class.starts_with(l)) {
            return None;
        }
        prefixes
            .iter()
            .filter(|(p, _)| class.starts_with(p) && class.as_bytes().get(p.len()) == Some(&b'.'))
            .max_by_key(|(p, _)| p.len())
            .map(|(_, i)| *i)
    };
    let mut scores: HashMap<usize, (u32, String)> = HashMap::new();
    let mut first_in_block = true;
    let mut cur_exc = String::new();
    for line in text.lines() {
        if let Some(c) = RE_EXCEPTION.captures(line) {
            first_in_block = true;
            cur_exc = c[1].to_string();
            continue;
        }
        let Some(c) = RE_FRAME.captures(line) else { continue };
        let modid = c.get(1).map(|m| m.as_str()).filter(|id| !PLATFORM_FRAME_IDS.contains(id));
        let idx = modid
            .and_then(|id| {
                let id = id.to_ascii_lowercase();
                by_id.get(&id).or_else(|| by_id.get(id.trim_end_matches("_service").trim_end_matches("-service"))).copied()
            })
            .or_else(|| owner(&c[2]));
        if let Some(i) = idx {
            let e = scores.entry(i).or_insert((0, String::new()));
            e.0 += if first_in_block { 10 } else { 1 };
            if e.1.is_empty() {
                e.1 = format!("{cur_exc} at {}", c[2].chars().take(160).collect::<String>());
            }
            first_in_block = false;
        }
    }
    let mut v: Vec<(usize, (u32, String))> = scores.into_iter().collect();
    v.sort_by(|a, b| b.1.0.cmp(&a.1.0));
    v.into_iter().take(1).map(|(i, (_, why))| (i, why)).collect()
}

/// Copy a mod's worldgen-related data (`data/*/worldgen`, structures, worldgen tags, dimensions)
/// into a standalone datapack directory. Returns false when the jar has nothing to offer.
pub fn extract_worldgen_pack(m: &ModJar, dest: &Path, pack_format: u32) -> Result<bool> {
    let f = std::fs::File::open(&m.path)?;
    let mut z = zip::ZipArchive::new(f)?;
    let mut n = 0;
    for i in 0..z.len() {
        let mut e = z.by_index(i)?;
        let name = e.name().to_string();
        let Some(rest) = name.strip_prefix("data/") else { continue };
        let parts: Vec<&str> = rest.split('/').collect();
        if parts.len() < 3 || e.is_dir() {
            continue;
        }
        let keep = matches!(parts[1], "worldgen" | "structure" | "structures" | "dimension" | "dimension_type")
            || (parts[1] == "tags" && matches!(parts[2], "worldgen" | "block" | "blocks" | "fluid" | "fluids"));
        if !keep {
            continue;
        }
        let Some(rel) = e.enclosed_name() else { continue };
        let out = dest.join(rel);
        if let Some(p) = out.parent() {
            std::fs::create_dir_all(p)?;
        }
        let mut w = std::fs::File::create(&out)?;
        std::io::copy(&mut e, &mut w)?;
        n += 1;
    }
    if n == 0 {
        return Ok(false);
    }
    std::fs::write(dest.join("pack.mcmeta"), pack_mcmeta(pack_format, &format!("MCAP: worldgen data from {}", m.file)))?;
    Ok(true)
}

static RE_FROM_PACK: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"from pack (?:file/)?([\w\-.]+)").unwrap());
static RE_UNBOUND: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"Unbound values in registry [^:]*:[^\]]*\]: \[([^\]]*)\]").unwrap());
static RE_KEY_NS: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"([a-z0-9_.\-]+):[a-z0-9_./\-]+").unwrap());

/// Extracted datapacks (`pack dir name -> namespaces it defines`) that a vanilla server's
/// registry/datapack errors point at.
pub fn bad_datapacks(text: &str, pack_namespaces: &HashMap<String, Vec<String>>) -> Vec<String> {
    let mut bad = BTreeSet::new();
    for c in RE_FROM_PACK.captures_iter(text) {
        if pack_namespaces.contains_key(&c[1]) {
            bad.insert(c[1].to_string());
        }
    }
    let mut namespaces = HashSet::new();
    for c in RE_UNBOUND.captures_iter(text) {
        for k in RE_KEY_NS.captures_iter(&c[1]) {
            if &k[1] != "minecraft" {
                namespaces.insert(k[1].to_string());
            }
        }
    }
    for line in text.lines().filter(|l| l.contains("Unknown registry key") || l.contains("Failed to get element")) {
        for k in RE_KEY_NS.captures_iter(line) {
            if &k[1] != "minecraft" {
                namespaces.insert(k[1].to_string());
            }
        }
    }
    for (pack, nss) in pack_namespaces {
        if nss.iter().any(|n| namespaces.contains(n)) {
            bad.insert(pack.clone());
        }
    }
    bad.into_iter().collect()
}

/// Namespaces under `data/` of an extracted pack directory.
pub fn pack_namespaces(pack_dir: &Path) -> Vec<String> {
    std::fs::read_dir(pack_dir.join("data"))
        .map(|r| r.flatten().map(|e| e.file_name().to_string_lossy().into_owned()).collect())
        .unwrap_or_default()
}

pub fn pack_mcmeta(fmt: u32, desc: &str) -> String {
    serde_json::json!({"pack": {"description": desc, "pack_format": fmt,
        "supported_formats": [0, 999], "min_format": 0, "max_format": 999}})
    .to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn jar(id: &str, deps: &[&str]) -> ModJar {
        ModJar {
            file: format!("{id}.jar"),
            ids: vec![id.into()],
            depends: deps.iter().map(|s| s.to_string()).collect(),
            packages: vec![format!("com.example.{id}")],
            ..Default::default()
        }
    }

    #[test]
    fn culprits_fabric_missing_dep() {
        let mods = vec![jar("controlling", &["searchables"]), jar("lithium", &[])];
        let log = "\t - Mod 'Controlling' (controlling) 19.0.7 requires any version of searchables, which is missing!";
        let c = find_culprits(log, &mods, &[true, true]);
        assert_eq!(c.len(), 1);
        assert_eq!(c[0].0, 0);
    }

    #[test]
    fn culprits_neoforge_frames() {
        let mods = vec![jar("create", &[]), jar("chat_heads", &[])];
        let log = "java.lang.RuntimeException: Attempted to load class net/minecraft/client/gui/Font for invalid dist DEDICATED_SERVER\n\
                   \tat MC-BOOTSTRAP/fml_loader@4.0.45/net.neoforged.fml.loading.RuntimeDistCleaner.processClassWithFlags(RuntimeDistCleaner.java:57)\n\
                   \tat TRANSFORMER/chat_heads@0.15.7/dzwdz.chat_heads.ChatHeads.<init>(ChatHeads.java:10)\n";
        let c = find_culprits(log, &mods, &[true, true]);
        assert_eq!(c[0].0, 1);
    }

    #[test]
    fn culprits_layer_service_frames() {
        let mut sodium = jar("sodium", &[]);
        sodium.packages = vec!["net.caffeinemc.mods".into()];
        let mods = vec![jar("create", &[]), sodium];
        let log = "Exception in thread \"main\" java.lang.NoClassDefFoundError: org/lwjgl/Version\n\
                   \tat LAYER SERVICE/sodium_service@0.8.13+mc1.21.1/net.caffeinemc.mods.sodium.client.Checks.run(Checks.java:136)\n\
                   \tat MC-BOOTSTRAP/fml_loader@4.0.45/net.neoforged.fml.loading.ImmediateWindowHandler.load(ImmediateWindowHandler.java:45)\n";
        assert_eq!(find_culprits(log, &mods, &[true, true])[0].0, 1);
    }

    #[test]
    fn culprits_ignore_warnings() {
        let mut a = jar("exposure", &[]);
        a.mixin_configs = vec!["exposure-common.mixins.json".into()];
        let mods = vec![a, jar("polytone", &[])];
        let log = "[00:45:16.353] [main/WARN] [mixin/]: @Mixin target fuzs.X was not found exposure-common.mixins.json:compat.Y from mod exposure\n\
                   -- Mod loading issue for: polytone --\n\tFailure message: Polytone (polytone) has failed to load correctly\n";
        let c = find_culprits(log, &mods, &[true, true]);
        assert_eq!(c.len(), 1);
        assert_eq!(c[0].0, 1);
    }

    #[test]
    fn bad_packs() {
        let mut ns = HashMap::new();
        ns.insert("mcap_mod_enderscape".to_string(), vec!["enderscape".to_string()]);
        ns.insert("mcap_mod_mvs".to_string(), vec!["mvs".to_string()]);
        ns.insert("mcap_mod_wwoo".to_string(), vec!["wwoo".to_string()]);
        let log = "java.lang.IllegalStateException: Unbound values in registry ResourceKey[minecraft:root / minecraft:worldgen/structure]: [mvs:barn, minecraft:x]\n\
                   java.lang.IllegalStateException: Failed to parse enderscape:worldgen/biome/a.json from pack file/mcap_mod_enderscape\n";
        let mut b = bad_datapacks(log, &ns);
        b.sort();
        assert_eq!(b, vec!["mcap_mod_enderscape", "mcap_mod_mvs"]);
    }

    #[test]
    fn culprits_package_frames() {
        let mods = vec![jar("create", &[]), jar("foo", &[])];
        let log = "java.lang.NoClassDefFoundError: net/minecraft/class_310\n\tat com.example.foo.Client.init(Client.java:5)\n";
        assert_eq!(find_culprits(log, &mods, &[true, true])[0].0, 1);
    }

    #[test]
    fn cascade_deps() {
        let mods = vec![jar("sodium", &[]), jar("iris", &["sodium"]), jar("x", &["iris"]), jar("y", &[])];
        let c = cascade(&mods, &[false, true, true, true]);
        let ids: Vec<usize> = c.iter().map(|x| x.0).collect();
        assert_eq!(ids, vec![1, 2]);
    }

    #[test]
    fn toml_parse() {
        let mut m = ModJar::default();
        parse_mods_toml(
            "modLoader=\"javafml\"\n[[mods]]\nmodId=\"foo\" # c\ndisplayName='Foo'\n[[dependencies.foo]]\nmodId=\"bar\"\ntype=\"required\"\nside=\"BOTH\"\n[[dependencies.foo]]\nmodId=\"baz\"\ntype=\"required\"\nside=\"CLIENT\"\n[[mixins]]\nconfig=\"foo.mixins.json\"\n",
            &mut m,
        );
        assert_eq!(m.ids, vec!["foo"]);
        assert_eq!(m.depends, vec!["bar"]);
        assert_eq!(m.mixin_configs, vec!["foo.mixins.json"]);
    }
}
