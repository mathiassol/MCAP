//! World tester: MCAP-owned test profiles (`%LOCALAPPDATA%\MCAP\testers\<name>\`) with their
//! own `mods/`, `config/` and `datapacks/`, built from scratch or imported from a launcher
//! profile, plus a Modrinth client to browse and install worldgen mods into them.
//!
//! A tester is an ordinary game directory, so it flows through the same pipeline as launcher
//! profiles (datapack building incl. mod configs, native generation, the real-game server).

use anyhow::{Context, Result, bail};
use mcap_profiles::{Loader, Profile};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashSet};
use std::io::Read;
use std::path::{Path, PathBuf};

const UA: &str = concat!("MCAP/", env!("CARGO_PKG_VERSION"), " (github.com/mathiassol/MCAP)");
const API: &str = "https://api.modrinth.com/v2";

#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct TesterMeta {
    pub name: String,
    pub mc_version: String,
    pub loader: String,
    #[serde(default)]
    pub loader_version: Option<String>,
    /// Bumped on every change so cached map tiles are never reused across edits.
    #[serde(default)]
    pub revision: u64,
    /// Modrinth project id -> installed file name.
    #[serde(default)]
    pub modrinth: BTreeMap<String, String>,
}

#[derive(Clone, Debug)]
pub struct Tester {
    pub dir: PathBuf,
    pub meta: TesterMeta,
}

pub fn root() -> PathBuf {
    let base = std::env::var_os("LOCALAPPDATA").map(PathBuf::from).unwrap_or_else(std::env::temp_dir);
    base.join("MCAP").join("testers")
}

pub fn loader_from(s: &str) -> Loader {
    Loader::parse(s).unwrap_or(Loader::Vanilla)
}

pub fn list() -> Vec<Tester> {
    let mut out = Vec::new();
    if let Ok(rd) = std::fs::read_dir(root()) {
        for e in rd.flatten() {
            let dir = e.path();
            if let Some(meta) = std::fs::read(dir.join("tester.json")).ok().and_then(|b| serde_json::from_slice(&b).ok()) {
                out.push(Tester { dir, meta });
            }
        }
    }
    out.sort_by(|a, b| a.meta.name.to_lowercase().cmp(&b.meta.name.to_lowercase()));
    out
}

fn unique_dir(name: &str) -> PathBuf {
    let base: String = name.chars().map(|c| if c.is_ascii_alphanumeric() || c == '-' || c == '_' { c } else { '_' }).collect();
    let base = if base.is_empty() { "tester".to_string() } else { base };
    let mut p = root().join(&base);
    let mut i = 2;
    while p.exists() {
        p = root().join(format!("{base}_{i}"));
        i += 1;
    }
    p
}

impl Tester {
    pub fn id(&self) -> String {
        format!("tester:{}", self.dir.file_name().unwrap_or_default().to_string_lossy())
    }

    pub fn create(name: &str, mc_version: &str, loader: Loader, loader_version: Option<String>) -> Result<Tester> {
        let dir = unique_dir(name);
        for d in ["mods", "config", "datapacks"] {
            std::fs::create_dir_all(dir.join(d))?;
        }
        let t = Tester {
            dir,
            meta: TesterMeta {
                name: name.trim().to_string(),
                mc_version: mc_version.trim().to_string(),
                loader: loader.name().to_lowercase(),
                loader_version,
                revision: 0,
                modrinth: BTreeMap::new(),
            },
        };
        t.save()?;
        Ok(t)
    }

    /// New tester with the worldgen mods of `p` (plus everything they require), its configs
    /// and global datapacks.
    pub fn import(p: &Profile, name: &str) -> Result<Tester> {
        let t = Tester::create(name, &p.mc_version, p.loader, p.loader_version.clone())?;
        let enabled: Vec<_> = p.mods.iter().filter(|m| m.enabled && m.nested.is_none()).collect();
        let mut by_id: BTreeMap<String, &mcap_profiles::ModInfo> = BTreeMap::new();
        for m in &enabled {
            by_id.insert(m.id.clone(), m);
            for pid in &m.provides {
                by_id.entry(pid.clone()).or_insert(m);
            }
        }
        // Worldgen mods + transitive required dependencies.
        let mut want: Vec<&mcap_profiles::ModInfo> = enabled.iter().filter(|m| m.affects_worldgen).copied().collect();
        let mut seen: HashSet<PathBuf> = want.iter().map(|m| m.path.clone()).collect();
        let mut i = 0;
        while i < want.len() {
            for dep in required_deps(&want[i].path) {
                if let Some(m) = by_id.get(&dep) {
                    if seen.insert(m.path.clone()) {
                        want.push(m);
                    }
                }
            }
            i += 1;
        }
        for m in want {
            if let Some(f) = m.path.file_name() {
                std::fs::copy(&m.path, t.dir.join("mods").join(f)).with_context(|| format!("copy {}", m.path.display()))?;
            }
        }
        copy_dir(&p.game_dir.join("config"), &t.dir.join("config"));
        copy_dir(&p.game_dir.join("defaultconfigs"), &t.dir.join("defaultconfigs"));
        copy_dir(&p.game_dir.join("datapacks"), &t.dir.join("datapacks"));
        Ok(t)
    }

    pub fn save(&self) -> Result<()> {
        std::fs::create_dir_all(&self.dir)?;
        std::fs::write(self.dir.join("tester.json"), serde_json::to_vec_pretty(&self.meta)?)?;
        Ok(())
    }

    pub fn bump(&mut self) {
        self.meta.revision += 1;
        let _ = self.save();
    }

    pub fn delete(&self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }

    pub fn loader(&self) -> Loader {
        loader_from(&self.meta.loader)
    }

    pub fn profile(&self) -> Profile {
        let mut p = mcap_profiles::profile_from_dir(&self.dir, &self.meta.mc_version, self.loader(), self.meta.loader_version.clone());
        p.name = self.meta.name.clone();
        p.id = self.id();
        p
    }

    /// `(path, enabled)` of every mod jar.
    pub fn mods(&self) -> Vec<(PathBuf, bool)> {
        let mut v: Vec<(PathBuf, bool)> = std::fs::read_dir(self.dir.join("mods"))
            .map(|rd| {
                rd.flatten()
                    .map(|e| e.path())
                    .filter_map(|p| {
                        let n = p.file_name()?.to_string_lossy().to_lowercase();
                        if n.ends_with(".jar") {
                            Some((p, true))
                        } else if n.ends_with(".jar.disabled") {
                            Some((p, false))
                        } else {
                            None
                        }
                    })
                    .collect()
            })
            .unwrap_or_default();
        v.sort_by_key(|(p, _)| p.file_name().map(|n| n.to_string_lossy().to_lowercase()));
        v
    }

    pub fn datapacks(&self) -> Vec<PathBuf> {
        std::fs::read_dir(self.dir.join("datapacks")).map(|rd| rd.flatten().map(|e| e.path()).collect()).unwrap_or_default()
    }

    pub fn set_enabled(&mut self, path: &Path, on: bool) -> Result<()> {
        let s = path.to_string_lossy();
        let to = if on { PathBuf::from(s.trim_end_matches(".disabled")) } else { PathBuf::from(format!("{s}.disabled")) };
        if to != path {
            std::fs::rename(path, to)?;
        }
        self.bump();
        Ok(())
    }

    pub fn remove(&mut self, path: &Path) -> Result<()> {
        if path.is_dir() { std::fs::remove_dir_all(path)? } else { std::fs::remove_file(path)? }
        let name = path.file_name().map(|n| n.to_string_lossy().trim_end_matches(".disabled").to_string()).unwrap_or_default();
        self.meta.modrinth.retain(|_, f| *f != name);
        self.bump();
        Ok(())
    }

    /// Config files (`config/**`), most relevant first: files named after installed mods.
    pub fn config_files(&self) -> Vec<PathBuf> {
        let mut out = Vec::new();
        let mut stack = vec![self.dir.join("config")];
        while let Some(d) = stack.pop() {
            let Ok(rd) = std::fs::read_dir(&d) else { continue };
            for e in rd.flatten() {
                let p = e.path();
                if p.is_dir() {
                    stack.push(p);
                } else if matches!(p.extension().and_then(|x| x.to_str()), Some("json" | "json5" | "toml" | "cfg" | "properties" | "txt")) {
                    out.push(p);
                }
            }
        }
        let mod_names: Vec<String> = self
            .mods()
            .iter()
            .filter_map(|(p, _)| p.file_name().map(|n| n.to_string_lossy().to_lowercase()))
            .map(|n| n.split(['-', '_', '.']).next().unwrap_or("").to_string())
            .filter(|n| n.len() > 2)
            .collect();
        let rank = |p: &PathBuf| {
            let n = p.file_name().map(|n| n.to_string_lossy().to_lowercase()).unwrap_or_default();
            !mod_names.iter().any(|m| n.contains(m.as_str()))
        };
        out.sort_by_key(|p| (rank(p), p.to_string_lossy().to_lowercase()));
        out
    }
}

fn copy_dir(from: &Path, to: &Path) {
    let Ok(rd) = std::fs::read_dir(from) else { return };
    let _ = std::fs::create_dir_all(to);
    for e in rd.flatten() {
        let p = e.path();
        let dst = to.join(e.file_name());
        if p.is_dir() {
            copy_dir(&p, &dst);
        } else {
            let _ = std::fs::copy(&p, &dst);
        }
    }
}

/// Required mod ids declared by a jar (fabric.mod.json `depends`, (neo)forge mods.toml
/// mandatory/required dependencies). Loader / platform ids are skipped.
fn required_deps(jar: &Path) -> Vec<String> {
    let skip = ["minecraft", "java", "fabricloader", "fabric", "fabric-api", "forge", "neoforge", "quilt_loader"];
    let mut out = Vec::new();
    let Ok(f) = std::fs::File::open(jar) else { return out };
    let Ok(mut z) = zip::ZipArchive::new(std::io::BufReader::new(f)) else { return out };
    let mut read = |name: &str| -> Option<String> {
        let mut e = z.by_name(name).ok()?;
        let mut s = String::new();
        e.read_to_string(&mut s).ok()?;
        Some(s)
    };
    if let Some(s) = read("fabric.mod.json").or_else(|| read("quilt.mod.json")) {
        if let Ok(v) = serde_json::from_str::<serde_json::Value>(&s) {
            if let Some(d) = v.get("depends").and_then(|d| d.as_object()) {
                out.extend(d.keys().cloned());
            }
        }
    }
    for toml_name in ["META-INF/neoforge.mods.toml", "META-INF/mods.toml"] {
        if let Some(s) = read(toml_name) {
            if let Ok(v) = s.parse::<toml::Table>() {
                if let Some(deps) = v.get("dependencies").and_then(|d| d.as_table()) {
                    for list in deps.values().filter_map(|l| l.as_array()) {
                        for d in list.iter().filter_map(|d| d.as_table()) {
                            let required = d.get("mandatory").and_then(|m| m.as_bool()).unwrap_or(false)
                                || d.get("type").and_then(|t| t.as_str()).is_some_and(|t| t.eq_ignore_ascii_case("required"));
                            if required {
                                if let Some(id) = d.get("modId").and_then(|m| m.as_str()) {
                                    out.push(id.to_string());
                                }
                            }
                        }
                    }
                }
            }
        }
    }
    out.retain(|d| !skip.contains(&d.as_str()));
    out
}

// ------------------------------------------------------------------------------- Modrinth

#[derive(Deserialize, Clone, Debug)]
pub struct Hit {
    pub project_id: String,
    pub title: String,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub downloads: u64,
    #[serde(default)]
    pub project_type: String,
    #[serde(default)]
    pub categories: Vec<String>,
}

#[derive(Deserialize)]
struct SearchResp {
    hits: Vec<Hit>,
}

#[derive(Deserialize)]
struct Version {
    files: Vec<VFile>,
    #[serde(default)]
    dependencies: Vec<Dep>,
}
#[derive(Deserialize)]
struct VFile {
    url: String,
    filename: String,
    #[serde(default)]
    primary: bool,
}
#[derive(Deserialize)]
struct Dep {
    project_id: Option<String>,
    dependency_type: String,
}

fn modrinth_loader(t: &TesterMeta) -> Option<String> {
    match loader_from(&t.loader) {
        Loader::Vanilla => None,
        l => Some(l.name().to_lowercase()),
    }
}

/// Search Modrinth for mods (or datapacks) compatible with the tester.
pub fn search(query: &str, t: &TesterMeta, worldgen_only: bool, datapacks: bool) -> Result<Vec<Hit>> {
    let mut facets: Vec<Vec<String>> = vec![vec![format!("versions:{}", t.mc_version)]];
    if datapacks || modrinth_loader(t).is_none() {
        facets.push(vec!["project_type:datapack".into()]);
    } else {
        facets.push(vec!["project_type:mod".into()]);
        facets.push(vec![format!("categories:{}", modrinth_loader(t).unwrap())]);
    }
    if worldgen_only {
        facets.push(vec!["categories:worldgen".into()]);
    }
    let facets = serde_json::to_string(&facets)?;
    let mut resp = ureq::get(&format!("{API}/search"))
        .header("User-Agent", UA)
        .query("query", query)
        .query("facets", &facets)
        .query("limit", "40")
        .query("index", if query.trim().is_empty() { "downloads" } else { "relevance" })
        .call()
        .context("Modrinth search")?;
    Ok(resp.body_mut().read_json::<SearchResp>()?.hits)
}

/// Install the newest compatible version of a project (and its required dependencies).
/// Returns the names of installed files.
pub fn install(t: &mut Tester, project_id: &str, datapack: bool) -> Result<Vec<String>> {
    let mut installed = Vec::new();
    install_rec(t, project_id, datapack, 0, &mut installed)?;
    t.bump();
    Ok(installed)
}

fn install_rec(t: &mut Tester, project_id: &str, datapack: bool, depth: u32, out: &mut Vec<String>) -> Result<()> {
    if depth > 4 || t.meta.modrinth.contains_key(project_id) {
        return Ok(());
    }
    let loaders = match (datapack, modrinth_loader(&t.meta)) {
        (true, _) | (_, None) => "[\"datapack\"]".to_string(),
        (false, Some(l)) => format!("[\"{l}\"]"),
    };
    let mut resp = ureq::get(&format!("{API}/project/{project_id}/version"))
        .header("User-Agent", UA)
        .query("loaders", &loaders)
        .query("game_versions", &format!("[\"{}\"]", t.meta.mc_version))
        .call()
        .context("Modrinth versions")?;
    let versions: Vec<Version> = resp.body_mut().read_json()?;
    let Some(v) = versions.into_iter().next() else {
        bail!("no version for Minecraft {} / {}", t.meta.mc_version, loaders.trim_matches(|c| c == '[' || c == ']' || c == '"'));
    };
    let Some(file) = v.files.iter().find(|f| f.primary).or(v.files.first()) else { bail!("version has no files") };
    let dir = t.dir.join(if datapack || modrinth_loader(&t.meta).is_none() { "datapacks" } else { "mods" });
    std::fs::create_dir_all(&dir)?;
    let mut body = ureq::get(&file.url).header("User-Agent", UA).call().context("download")?;
    let mut bytes = Vec::new();
    body.body_mut().as_reader().read_to_end(&mut bytes)?;
    std::fs::write(dir.join(&file.filename), bytes)?;
    t.meta.modrinth.insert(project_id.to_string(), file.filename.clone());
    out.push(file.filename.clone());
    for d in v.dependencies.iter().filter(|d| d.dependency_type == "required") {
        if let Some(pid) = &d.project_id {
            // Dependencies are mods even when installing a datapack-flavoured project.
            let _ = install_rec(t, pid, false, depth + 1, out);
        }
    }
    Ok(())
}
