//! Loading a world (profile + seed) in the background: datapack layers, assets, generator.

use crate::looks::AssetLooks;
use anyhow::{Context, Result};
use mcap_assets::AssetPack;
use mcap_core::DataPack;
use mcap_profiles::{Profile, WorldInfo};
use mcap_worldgen::WorldGenerator;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Instant;

/// Everything needed to build a world, independent of where it came from.
#[derive(Clone)]
pub struct WorldSpec {
    /// Stable id of the profile/world this came from (cache key for assets/datapack).
    pub profile_id: String,
    pub mc_version: String,
    /// Launcher profile (None = plain vanilla).
    pub profile: Option<Arc<Profile>>,
    /// Saved world whose datapacks should be applied.
    pub world: Option<WorldInfo>,
    pub seed: i64,
    pub dimension: String,
}

pub struct LoadedWorld {
    pub spec: WorldSpec,
    pub pack: Arc<DataPack>,
    pub assets: Arc<AssetPack>,
    pub looks: Arc<AssetLooks>,
    pub generator: Arc<dyn WorldGenerator>,
    pub load_ms: u128,
}

/// Assets and datapack for a profile are reused across seed changes.
pub struct ProfileData {
    pub profile_id: String,
    pub pack: Arc<DataPack>,
    pub assets: Arc<AssetPack>,
}

pub fn load_profile_data(spec: &WorldSpec, progress: &dyn Fn(&str)) -> Result<ProfileData> {
    let cache = crate::profiles_glue::cache_dir();
    progress(&format!("Locating Minecraft {}", spec.mc_version));
    let vanilla = mcap_profiles::vanilla_jar(&spec.mc_version, &cache.join("jars"))
        .with_context(|| format!("Minecraft {} client jar", spec.mc_version))?;
    progress("Reading worldgen data");
    let pack = match &spec.profile {
        Some(p) => mcap_profiles::build_datapack(p, spec.world.as_ref(), &cache)?,
        None => {
            let mut d = DataPack::new();
            d.add_zip(&vanilla)?;
            d
        }
    };
    let mut jars: Vec<PathBuf> = vec![vanilla];
    if let Some(p) = &spec.profile {
        jars.extend(p.mods.iter().filter(|m| m.enabled && m.nested.is_none()).map(|m| m.path.clone()));
    }
    progress("Loading block models and textures");
    let assets = AssetPack::load(&jars).context("loading assets")?;
    Ok(ProfileData { profile_id: spec.profile_id.clone(), pack: Arc::new(pack), assets: Arc::new(assets) })
}

/// Dimensions available in a datapack view: `(id, has_ceiling)`. Vanilla first, then modded.
pub fn dimensions(pack: &DataPack) -> Vec<(String, bool)> {
    let mut ids: Vec<String> = ["minecraft:overworld", "minecraft:the_nether", "minecraft:the_end"].iter().map(|s| s.to_string()).collect();
    for d in pack.list("dimension") {
        if !ids.contains(&d) {
            ids.push(d);
        }
    }
    ids.into_iter()
        .map(|id| {
            let ty = pack
                .get("dimension", &id)
                .and_then(|d| d.get("type").and_then(|t| t.as_str()).map(|s| s.to_string()))
                .unwrap_or_else(|| id.clone());
            let ceiling = pack
                .get("dimension_type", &ty)
                .and_then(|t| t.get("has_ceiling").and_then(|v| v.as_bool()))
                .unwrap_or(id == "minecraft:the_nether");
            (id, ceiling)
        })
        .collect()
}

pub fn pretty_dimension(id: &str) -> String {
    match id {
        "minecraft:overworld" => "Overworld".into(),
        "minecraft:the_nether" => "The Nether".into(),
        "minecraft:the_end" => "The End".into(),
        _ => {
            let (ns, p) = id.split_once(':').unwrap_or(("", id));
            let name = crate::colors::pretty_biome(&format!("x:{}", p.rsplit('/').next().unwrap_or(p)));
            if ns.is_empty() { name } else { format!("{name}  ·  {ns}") }
        }
    }
}

pub fn build_world(spec: WorldSpec, data: &ProfileData, texture_slots: u32) -> Result<LoadedWorld> {
    let t = Instant::now();
    let generator = mcap_worldgen::create_generator(data.pack.clone(), spec.seed, &spec.dimension)?;
    let looks = Arc::new(AssetLooks::new(data.assets.clone(), data.pack.clone(), texture_slots));
    Ok(LoadedWorld {
        spec,
        pack: data.pack.clone(),
        assets: data.assets.clone(),
        looks,
        generator,
        load_ms: t.elapsed().as_millis(),
    })
}
