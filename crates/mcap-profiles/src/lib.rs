//! Launcher profile discovery and profile-accurate datapack assembly.
//!
//! [`discover`] finds every Minecraft profile/instance on this machine across the vanilla
//! launcher (incl. the Microsoft Store build), Modrinth App, CurseForge, Prism/MultiMC/PolyMC,
//! ATLauncher and GDLauncher, and reads its game version, loader, mods and worlds.
//! [`build_datapack`] then layers vanilla data → mod data → global datapacks → world datapacks
//! into a [`DataPack`] that matches what that profile's server would load.

mod datapack;
mod launchers;
mod mods;
mod util;
mod vanilla;
mod worlds;

pub use datapack::{BuildReport, build_datapack, build_datapack_report, global_pack_dirs, global_packs};
pub use launchers::{
    atlauncher, curseforge, gdlauncher, modrinth, prism, vanilla_launcher,
};
pub use mcap_core::DataPack;
pub use mods::{BuiltinPack, ModCache, WorldgenSummary, scan_mods};
pub use vanilla::{expected_client_sha1, vanilla_jar};
pub use worlds::{read_world, scan_worlds};

use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::time::Instant;

#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum Launcher {
    /// Official launcher (`.minecraft`, including the Microsoft Store build).
    Vanilla,
    Modrinth,
    CurseForge,
    Prism,
    MultiMC,
    PolyMC,
    ATLauncher,
    GDLauncher,
}

impl Launcher {
    pub fn name(self) -> &'static str {
        match self {
            Launcher::Vanilla => "Minecraft Launcher",
            Launcher::Modrinth => "Modrinth App",
            Launcher::CurseForge => "CurseForge",
            Launcher::Prism => "Prism Launcher",
            Launcher::MultiMC => "MultiMC",
            Launcher::PolyMC => "PolyMC",
            Launcher::ATLauncher => "ATLauncher",
            Launcher::GDLauncher => "GDLauncher",
        }
    }
}

#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum Loader {
    Vanilla,
    Fabric,
    Quilt,
    Forge,
    NeoForge,
}

impl Loader {
    /// Parse loader names as used by launchers ("fabric", "neoforge", "Forge", "quilt-loader", ...).
    pub fn parse(s: &str) -> Option<Loader> {
        let s = s.trim().to_ascii_lowercase();
        Some(match s.as_str() {
            "" | "vanilla" | "minecraft" | "none" => Loader::Vanilla,
            "fabric" | "fabric-loader" | "fabricloader" | "net.fabricmc.fabric-loader" => Loader::Fabric,
            "quilt" | "quilt-loader" | "org.quiltmc.quilt-loader" => Loader::Quilt,
            "forge" | "minecraftforge" | "net.minecraftforge" => Loader::Forge,
            "neoforge" | "neoforged" | "net.neoforged" | "net.neoforged.neoforge" => Loader::NeoForge,
            _ => return None,
        })
    }
    pub fn name(self) -> &'static str {
        match self {
            Loader::Vanilla => "Vanilla",
            Loader::Fabric => "Fabric",
            Loader::Quilt => "Quilt",
            Loader::Forge => "Forge",
            Loader::NeoForge => "NeoForge",
        }
    }
    /// Mod ids the loader itself provides (for `mod_loaded` conditions).
    pub fn provided_ids(self) -> &'static [&'static str] {
        match self {
            Loader::Vanilla => &["minecraft"],
            Loader::Fabric => &["minecraft", "fabricloader", "java"],
            Loader::Quilt => &["minecraft", "quilt_loader", "fabricloader", "java"],
            Loader::Forge => &["minecraft", "forge"],
            Loader::NeoForge => &["minecraft", "neoforge"],
        }
    }
}

#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum Side {
    Both,
    Client,
    Server,
    Unknown,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ModInfo {
    /// The jar on disk (for nested jar-in-jar mods: the outer jar).
    pub path: PathBuf,
    pub enabled: bool,
    pub id: String,
    pub name: String,
    pub version: String,
    pub side: Side,
    /// Ships `data/*/worldgen/**`, dimensions, dimension types or biome/structure modifiers
    /// (directly or in a bundled datapack).
    pub affects_worldgen: bool,
    /// For jar-in-jar mods: the entry path inside `path`, e.g. `META-INF/jars/foo.jar`.
    pub nested: Option<String>,
    /// What worldgen content the mod ships (its own `data/` only).
    pub worldgen: WorldgenSummary,
    /// Built-in datapacks inside the jar (e.g. `resourcepacks/tectonic`); check `worldgen` for content.
    pub builtin_packs: Vec<BuiltinPack>,
    /// Every mod id this jar provides, including nested jars (used for load conditions).
    pub provides: Vec<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct WorldInfo {
    /// `LevelName` from level.dat (falls back to the folder name).
    pub name: String,
    pub dir: PathBuf,
    pub seed: Option<i64>,
    /// Unix milliseconds.
    pub last_played: Option<i64>,
    /// Datapacks found in `<world>/datapacks` (folders and zips), sorted by name.
    pub datapacks: Vec<PathBuf>,
    /// `DataPacks.Enabled` from level.dat, in load order (bottom first). Empty if unknown.
    pub enabled_packs: Vec<String>,
    /// `DataPacks.Disabled` from level.dat.
    pub disabled_packs: Vec<String>,
    /// Chunk DataVersion the world was last saved with.
    pub data_version: Option<i32>,
    /// Game version name the world was last saved with (e.g. "1.21.1").
    pub version_name: Option<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Profile {
    /// Stable id, e.g. `modrinth:local:43b8…` or `prism:C:\…\instances\foo`.
    pub id: String,
    pub name: String,
    pub launcher: Launcher,
    /// The `.minecraft`-equivalent directory (contains mods/, config/, saves/).
    pub game_dir: PathBuf,
    pub mc_version: String,
    pub loader: Loader,
    pub loader_version: Option<String>,
    pub icon: Option<PathBuf>,
    /// Unix milliseconds.
    pub last_played: Option<i64>,
    pub mods: Vec<ModInfo>,
    /// Profile-wide datapacks (profile `datapacks/` plus Paxi / Open Loader / Global Packs folders).
    pub datapacks: Vec<PathBuf>,
    pub worlds: Vec<WorldInfo>,
}

impl Profile {
    pub fn enabled_mods(&self) -> impl Iterator<Item = &ModInfo> {
        self.mods.iter().filter(|m| m.enabled)
    }
    pub fn worldgen_mods(&self) -> impl Iterator<Item = &ModInfo> {
        self.mods.iter().filter(|m| m.enabled && m.affects_worldgen)
    }
}

/// Skeleton returned by each launcher reader; mods/worlds are filled in by [`discover`].
#[derive(Clone, Debug)]
pub struct ProfileStub {
    pub id: String,
    pub name: String,
    pub launcher: Launcher,
    pub game_dir: PathBuf,
    pub mc_version: String,
    pub loader: Loader,
    pub loader_version: Option<String>,
    pub icon: Option<PathBuf>,
    pub last_played: Option<i64>,
}

#[derive(Clone, Debug, Default)]
pub struct DiscoverOptions {
    /// Where the mod-metadata cache is persisted. `None` → [`default_cache_dir`].
    pub cache_dir: Option<PathBuf>,
    /// Skip mod jar scanning (profiles get empty `mods`).
    pub skip_mods: bool,
    /// Skip reading worlds.
    pub skip_worlds: bool,
}

/// `%LOCALAPPDATA%\MCAP\cache` (or the temp dir).
pub fn default_cache_dir() -> PathBuf {
    std::env::var_os("LOCALAPPDATA")
        .map(PathBuf::from)
        .unwrap_or_else(std::env::temp_dir)
        .join("MCAP")
        .join("cache")
}

/// Discover all profiles from all supported launchers, sorted by last played (newest first).
pub fn discover() -> Vec<Profile> {
    discover_with(&DiscoverOptions::default())
}

/// Only the launcher stubs (no jar/world IO beyond the launcher's own metadata).
pub fn discover_stubs() -> Vec<ProfileStub> {
    use rayon::prelude::*;
    let readers: [fn() -> Vec<ProfileStub>; 6] = [
        vanilla_launcher::discover,
        modrinth::discover,
        curseforge::discover,
        prism::discover,
        atlauncher::discover,
        gdlauncher::discover,
    ];
    let mut stubs: Vec<ProfileStub> = readers.par_iter().flat_map(|f| f()).collect();
    // Dedupe by game dir (e.g. a .minecraft referenced by two launcher roots).
    let mut seen = std::collections::HashSet::new();
    stubs.retain(|s| seen.insert((s.id.clone(), util::norm_path(&s.game_dir))));
    stubs
}

pub fn discover_with(opts: &DiscoverOptions) -> Vec<Profile> {
    let t = Instant::now();
    let stubs = discover_stubs();
    log::debug!("launcher stubs: {} in {:?}", stubs.len(), t.elapsed());
    let cache_dir = opts.cache_dir.clone().unwrap_or_else(default_cache_dir);
    let cache = ModCache::load(&cache_dir.join("mod-index.json"));
    let mut out = complete_profiles(stubs, &cache, opts);
    if cache.is_dirty() {
        let _ = cache.save();
    }
    out.sort_by(|a, b| b.last_played.unwrap_or(0).cmp(&a.last_played.unwrap_or(0)).then(a.name.cmp(&b.name)));
    out
}

/// Fill mods/worlds/datapacks of launcher stubs (parallel).
pub fn complete_profiles(stubs: Vec<ProfileStub>, cache: &ModCache, opts: &DiscoverOptions) -> Vec<Profile> {
    use rayon::prelude::*;
    stubs
        .into_par_iter()
        .map(|s| {
            let mods = if opts.skip_mods { Vec::new() } else { scan_mods(&s.game_dir.join("mods"), s.loader, cache) };
            let worlds = if opts.skip_worlds { Vec::new() } else { scan_worlds(&s.game_dir.join("saves")) };
            let datapacks = global_packs(&s.game_dir);
            Profile {
                id: s.id,
                name: s.name,
                launcher: s.launcher,
                game_dir: s.game_dir,
                mc_version: s.mc_version,
                loader: s.loader,
                loader_version: s.loader_version,
                icon: s.icon,
                last_played: s.last_played,
                mods,
                datapacks,
                worlds,
            }
        })
        .collect()
}

/// Build a full [`Profile`] for a single game directory with known version/loader
/// (useful for profiles from unsupported launchers or servers).
pub fn profile_from_dir(game_dir: &Path, mc_version: &str, loader: Loader, loader_version: Option<String>) -> Profile {
    let stub = ProfileStub {
        id: format!("dir:{}", game_dir.display()),
        name: game_dir.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default(),
        launcher: Launcher::Vanilla,
        game_dir: game_dir.to_path_buf(),
        mc_version: mc_version.to_string(),
        loader,
        loader_version,
        icon: None,
        last_played: None,
    };
    let cache = ModCache::load(&default_cache_dir().join("mod-index.json"));
    let p = complete_profiles(vec![stub], &cache, &DiscoverOptions::default()).pop().unwrap();
    if cache.is_dirty() {
        let _ = cache.save();
    }
    p
}

/// `(world name, seed)` for every world of the profile that has a readable seed.
pub fn list_seeds(profile: &Profile) -> Vec<(String, i64)> {
    profile.worlds.iter().filter_map(|w| w.seed.map(|s| (w.name.clone(), s))).collect()
}
