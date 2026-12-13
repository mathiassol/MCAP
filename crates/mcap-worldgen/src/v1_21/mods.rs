//! Code-side worldgen behaviour of supported mods (things a datapack alone cannot express).
//!
//! * **Tectonic** (`tectonic`): config-driven density function types (`tectonic:config_*`,
//!   `tectonic:invert`), mixins (noise seed names, snow start offset, overworld lava level),
//!   `tectonic:set_height_limits` modifier.
//! * **Lithostitched** (`lithostitched`): `wrap_density_function` and `replace_climate`
//!   worldgen modifiers, load predicates.
//!
//! Mod configs are read from the reserved datapack paths `mcap/config/<modid>.json` (written by
//! `mcap-profiles`), falling back to the mods' built-in defaults; loaded mod ids come from
//! `mcap/loaded_mods.json`.

use mcap_core::DataPack;
use serde_json::Value;
use std::collections::HashSet;

/// Tectonic `NoiseState`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct NoiseState {
    pub scale: f64,
    pub multiplier: f64,
    pub offset: f64,
    pub smoother: bool,
}

impl NoiseState {
    const fn new(scale: f64, multiplier: f64, offset: f64) -> Self {
        NoiseState { scale, multiplier, offset, smoother: false }
    }
}

/// Tectonic `ConfigState` (only the fields that affect generation).
#[derive(Clone, Debug)]
pub struct Tectonic {
    pub enabled: bool,
    pub snow_start_offset: i32,
    pub vertical_scale: f64,
    pub elevation_boost: f64,
    pub min_y: i32,
    pub max_y: i32,
    pub lava_tunnels: bool,
    pub ultrasmooth: bool,
    pub ocean_offset: f64,
    pub continents_scale: f64,
    pub erosion_scale: f64,
    pub ridge_scale: f64,
    pub underground_rivers: bool,
    pub river_lanterns: bool,
    pub river_ice: bool,
    pub flat_terrain_skew: f64,
    pub rolling_hills: bool,
    pub jungle_pillars: bool,
    pub islands_enabled: bool,
    pub island_noise: NoiseState,
    pub ocean_depth: f64,
    pub deep_ocean_depth: f64,
    pub remove_frozen_ocean_ice: bool,
    pub temperature: NoiseState,
    pub vegetation: NoiseState,
    pub depth_cutoff_start: f64,
    pub depth_cutoff_size: f64,
    pub cheese_enabled: bool,
    pub cheese_additive: f64,
    pub noodle_enabled: bool,
    pub noodle_additive: f64,
    pub carvers_enabled: bool,
    pub ore_fix: bool,
    pub alternate_erosion_scaling: bool,
    pub improved_jungle_pillars: bool,
}

impl Default for Tectonic {
    /// `ConfigState.DEFAULT_STATE`.
    fn default() -> Self {
        Tectonic {
            enabled: true,
            snow_start_offset: 128,
            vertical_scale: 1.125,
            elevation_boost: 0.0,
            min_y: -64,
            max_y: 320,
            lava_tunnels: true,
            ultrasmooth: false,
            ocean_offset: -0.8,
            continents_scale: 0.13,
            erosion_scale: 0.25,
            ridge_scale: 0.25,
            underground_rivers: true,
            river_lanterns: true,
            river_ice: false,
            flat_terrain_skew: 0.1,
            rolling_hills: true,
            jungle_pillars: true,
            islands_enabled: true,
            island_noise: NoiseState::new(0.11, 1.0, 0.0),
            ocean_depth: -0.22,
            deep_ocean_depth: -0.45,
            remove_frozen_ocean_ice: false,
            temperature: NoiseState::new(0.25, 1.0, 0.0),
            vegetation: NoiseState::new(0.25, 1.0, 0.0),
            depth_cutoff_start: 0.1,
            depth_cutoff_size: 0.1,
            cheese_enabled: true,
            cheese_additive: 0.27,
            noodle_enabled: true,
            noodle_additive: -0.075,
            carvers_enabled: true,
            ore_fix: false,
            alternate_erosion_scaling: false,
            improved_jungle_pillars: false,
        }
    }
}

fn f(v: &Value, k: &str, d: f64) -> f64 {
    v.get(k).and_then(Value::as_f64).unwrap_or(d)
}
fn b(v: &Value, k: &str, d: bool) -> bool {
    v.get(k).and_then(Value::as_bool).unwrap_or(d)
}
fn i(v: &Value, k: &str, d: i32) -> i32 {
    v.get(k).and_then(Value::as_i64).map(|x| x as i32).unwrap_or(d)
}

/// `NoiseState.legacyCodec(name)`: all three `<name>_scale/_multiplier/_offset` fields required.
fn legacy_noise(v: &Value, name: &str, d: NoiseState) -> NoiseState {
    let s = v.get(format!("{name}_scale")).and_then(Value::as_f64);
    let m = v.get(format!("{name}_multiplier")).and_then(Value::as_f64);
    let o = v.get(format!("{name}_offset")).and_then(Value::as_f64);
    match (s, m, o) {
        (Some(s), Some(m), Some(o)) => NoiseState::new(s, m, o),
        _ => d,
    }
}

/// `HeightLimits` constructor validation.
fn valid_limits(min_y: i32, max_y: i32) -> bool {
    min_y % 16 == 0 && min_y <= 0 && max_y % 16 == 0 && max_y >= 256
}

impl Tectonic {
    /// Decode `config/tectonic.json` like `ConfigState.CODEC` (current format, or the v2 format).
    pub fn from_json(v: &Value) -> Tectonic {
        let mut t = Tectonic::default();
        if let Some(g) = v.get("general").filter(|g| g.get("mod_enabled").and_then(Value::as_bool).is_some()) {
            let minor = i(v, "minor_version", 0);
            t.enabled = b(g, "mod_enabled", true);
            t.snow_start_offset = i(g, "snow_start_offset", 128);
            if let Some(gt) = v.get("global_terrain") {
                t.vertical_scale = f(gt, "vertical_scale", 1.125);
                t.elevation_boost = f(gt, "elevation_boost", 0.0);
                match (gt.get("min_y").and_then(Value::as_i64), gt.get("max_y").and_then(Value::as_i64)) {
                    (Some(a), Some(bb)) if valid_limits(a as i32, bb as i32) => {
                        t.min_y = a as i32;
                        t.max_y = bb as i32;
                    }
                    (Some(_), Some(_)) => {}
                    _ => {
                        if b(gt, "increased_height", false) {
                            t.max_y = 640;
                        }
                    }
                }
                t.lava_tunnels = b(gt, "lava_tunnels", true);
                t.ultrasmooth = b(gt, "ultrasmooth", false);
                if minor < 1 && t.ultrasmooth {
                    t.min_y = -64;
                    t.max_y = 640;
                }
            }
            if let Some(c) = v.get("continents") {
                t.ocean_offset = f(c, "ocean_offset", -0.8);
                t.continents_scale = f(c, "continents_scale", 0.13);
                t.erosion_scale = f(c, "erosion_scale", 0.25);
                t.ridge_scale = f(c, "ridge_scale", 0.25);
                t.underground_rivers = b(c, "underground_rivers", true);
                t.river_lanterns = b(c, "river_lanterns", true);
                t.river_ice = b(c, "river_ice", false);
                t.flat_terrain_skew = f(c, "flat_terrain_skew", 0.1);
                t.rolling_hills = b(c, "rolling_hills", true);
                t.jungle_pillars = b(c, "jungle_pillars", true);
            }
            if let Some(c) = v.get("islands") {
                t.islands_enabled = b(c, "enabled", true);
                t.island_noise = legacy_noise(c, "noise", NoiseState::new(0.11, 1.0, 0.0));
            }
            if let Some(c) = v.get("oceans") {
                t.ocean_depth = f(c, "ocean_depth", -0.22);
                t.deep_ocean_depth = f(c, "deep_ocean_depth", -0.45);
                t.remove_frozen_ocean_ice = b(c, "remove_frozen_ocean_ice", false);
            }
            if let Some(c) = v.get("biomes") {
                t.temperature = legacy_noise(c, "temperature", NoiseState::new(0.25, 1.0, 0.0));
                t.vegetation = legacy_noise(c, "vegetation", NoiseState::new(0.25, 1.0, 0.0));
            }
            if let Some(c) = v.get("caves") {
                t.depth_cutoff_start = f(c, "depth_cutoff_start", 0.1);
                t.depth_cutoff_size = f(c, "depth_cutoff_size", 0.1);
                t.cheese_enabled = b(c, "cheese_enabled", true);
                t.cheese_additive = f(c, "cheese_additive", 0.27);
                t.noodle_enabled = b(c, "noodle_enabled", true);
                t.noodle_additive = f(c, "noodle_additive", -0.075);
                t.carvers_enabled = b(c, "carvers_enabled", true);
                t.ore_fix = b(c, "ore_fix", false);
            }
            if let Some(c) = v.get("experimental") {
                t.alternate_erosion_scaling = b(c, "alternate_erosion_scaling", false);
                t.improved_jungle_pillars = b(c, "improved_jungle_pillars", false);
            }
        } else if let Some(en) = v.get("enabled").and_then(Value::as_bool) {
            // V2ConfigState.upgrade()
            t.enabled = en;
            t.snow_start_offset = i(v, "snow_start_offset", 128);
            let tg = v.get("feature_toggles").cloned().unwrap_or(Value::Null);
            let sc = v.get("terrain_scales").cloned().unwrap_or(Value::Null);
            t.vertical_scale = f(&sc, "vertical_multiplier", 1.125);
            if b(&tg, "increased_height", false) {
                t.max_y = 640;
            }
            t.lava_tunnels = b(&tg, "lava_rivers", true);
            t.erosion_scale = f(&sc, "erosion_scale", 0.25);
            t.underground_rivers = b(&tg, "underground_rivers", true);
            t.ocean_depth = f(&sc, "ocean_depth", -0.15);
            t.deep_ocean_depth = f(&sc, "deep_ocean_depth", -0.45);
        }
        t
    }

    /// `ConfigState.getValue`.
    pub fn value(&self, key: &str) -> f64 {
        let bf = |x: bool| if x { 1.0 } else { 0.0 };
        match key {
            "vertical_scale" => self.vertical_scale,
            "elevation_boost" => self.elevation_boost,
            "min_y" => self.min_y as f64,
            "max_y" => self.max_y as f64,
            "lava_tunnels" => bf(self.lava_tunnels),
            "ocean_offset" => self.ocean_offset,
            "alternate_erosion_scale" => self.erosion_scale * 4.0,
            "underground_rivers" => {
                if self.underground_rivers {
                    -1.0
                } else {
                    0.0
                }
            }
            "flat_terrain_skew" => self.flat_terrain_skew,
            "rolling_hills" => bf(self.rolling_hills),
            "jungle_pillars" => bf(self.jungle_pillars),
            "ocean_depth" => self.ocean_depth,
            "deep_ocean_depth" => self.deep_ocean_depth,
            "depth_cutoff_start" => self.depth_cutoff_start,
            "depth_cutoff_size" => self.depth_cutoff_size,
            "cheese_enabled" => bf(self.cheese_enabled),
            "cheese_additive" => self.cheese_additive,
            "noodle_enabled" => bf(self.noodle_enabled),
            "noodle_additive" => self.noodle_additive,
            _ => 0.0,
        }
    }

    /// `ConfigState.getNoiseState`.
    pub fn noise_state(&self, key: &str) -> Option<NoiseState> {
        Some(match key {
            "continents" => NoiseState { scale: self.continents_scale, multiplier: 1.0, offset: 0.0, smoother: self.alternate_erosion_scaling },
            "island" => self.island_noise,
            "erosion" => NoiseState { scale: self.erosion_scale, multiplier: 1.0, offset: 0.0, smoother: self.alternate_erosion_scaling },
            "ridge" => NoiseState::new(self.ridge_scale, 1.0, 0.0),
            "temperature" => self.temperature,
            "vegetation" => self.vegetation,
            _ => return None,
        })
    }

    /// `ConfigState.test`.
    pub fn test(&self, key: &str) -> bool {
        match key {
            "disable_islands" => !self.islands_enabled && self.ocean_offset < -0.49,
            "increased_height" => self.max_y > 320,
            "ultrasmooth" => self.ultrasmooth,
            "remove_frozen_ocean_ice" => self.remove_frozen_ocean_ice,
            "river_lanterns" => self.river_lanterns,
            "river_ice" => self.river_ice,
            "ore_fix" => self.ore_fix,
            "no_carvers" => !self.carvers_enabled,
            "improved_jungle_pillars" => self.improved_jungle_pillars,
            _ => false,
        }
    }

    pub fn vanilla_limits(&self) -> bool {
        self.min_y == -64 && self.max_y == 320
    }
}

/// VanillaBackport (Blackgear) biome toggles (anillabackport-common.toml).
#[derive(Clone, Copy, Debug)]
pub struct VanillaBackport {
    pub pale_garden: bool,
    pub sulfur_caves: bool,
    pub dappled_forest: bool,
}

fn find_bool(v: &Value, key: &str) -> Option<bool> {
    match v {
        Value::Object(o) => {
            if let Some(b) = o.get(key).and_then(Value::as_bool) {
                return Some(b);
            }
            o.values().find_map(|x| find_bool(x, key))
        }
        _ => None,
    }
}

/// Mod environment of a datapack view.
#[derive(Clone, Debug, Default)]
pub struct Mods {
    pub loaded: HashSet<String>,
    /// Present when Tectonic is loaded (its config or defaults).
    pub tectonic: Option<Tectonic>,
    /// Present when VanillaBackport is loaded.
    pub vanillabackport: Option<VanillaBackport>,
}

impl Mods {
    pub fn from_pack(pack: &DataPack) -> Mods {
        let mut loaded: HashSet<String> = pack
            .raw("mcap/loaded_mods.json")
            .and_then(|b| serde_json::from_slice::<Vec<String>>(b).ok())
            .unwrap_or_default()
            .into_iter()
            .collect();
        // Without a mod list (plain datapack directories), infer from data namespaces.
        if loaded.is_empty() {
            for ns in ["tectonic", "lithostitched"] {
                if pack.list("worldgen/density_function").iter().any(|id| id.starts_with(&format!("{ns}:")))
                    || !pack.list("lithostitched/worldgen_modifier").iter().filter(|id| id.starts_with(&format!("{ns}:"))).collect::<Vec<_>>().is_empty()
                {
                    loaded.insert(ns.to_string());
                }
            }
        }
        let tectonic = loaded.contains("tectonic").then(|| {
            pack.raw("mcap/config/tectonic.json")
                .and_then(|b| serde_json::from_slice::<Value>(b).ok())
                .map(|v| Tectonic::from_json(&v))
                .unwrap_or_default()
        });
        let vanillabackport = loaded.contains("vanillabackport").then(|| {
            let cfg = pack.raw("mcap/config/vanillabackport.json").and_then(|b| serde_json::from_slice::<Value>(b).ok()).unwrap_or(Value::Null);
            VanillaBackport {
                pale_garden: find_bool(&cfg, "pale_garden").unwrap_or(true),
                sulfur_caves: find_bool(&cfg, "has_sulfur_caves").unwrap_or(true),
                dappled_forest: find_bool(&cfg, "has_dappled_forest").unwrap_or(true),
            }
        });
        Mods { loaded, tectonic, vanillabackport }
    }

    pub fn tectonic_enabled(&self) -> Option<&Tectonic> {
        self.tectonic.as_ref().filter(|t| t.enabled)
    }

    /// Lithostitched `LoadPredicate` (absent predicate = true).
    pub fn predicate(&self, p: Option<&Value>) -> bool {
        let Some(p) = p else { return true };
        let t = p.get("type").and_then(Value::as_str).unwrap_or("");
        match t {
            "tectonic:config" => {
                let key = p.get("key").and_then(Value::as_str).unwrap_or("");
                self.tectonic.as_ref().map(|c| c.test(key)).unwrap_or(false)
            }
            "lithostitched:mod_loaded" => p.get("mod_id").and_then(Value::as_str).map(|m| self.loaded.contains(m)).unwrap_or(false),
            "lithostitched:all_of" => p.get("predicates").and_then(Value::as_array).map(|l| l.iter().all(|x| self.predicate(Some(x)))).unwrap_or(true),
            "lithostitched:any_of" => p.get("predicates").and_then(Value::as_array).map(|l| l.iter().any(|x| self.predicate(Some(x)))).unwrap_or(false),
            "lithostitched:not" => !self.predicate(p.get("predicate")),
            "lithostitched:loader" => p.get("loader").and_then(Value::as_str) == Some("neoforge"),
            "lithostitched:true" => true,
            _ => true,
        }
    }

    /// Active Lithostitched modifiers of a type, sorted by (priority, id).
    pub fn modifiers(&self, pack: &DataPack, ty: &str) -> Vec<(String, Value)> {
        if !self.loaded.contains("lithostitched") && !self.loaded.contains("tectonic") {
            return Vec::new();
        }
        let mut out: Vec<(i64, String, Value)> = Vec::new();
        for id in pack.list("lithostitched/worldgen_modifier") {
            let Some(v) = pack.get("lithostitched/worldgen_modifier", &id) else { continue };
            if v.get("type").and_then(Value::as_str) != Some(ty) || !self.predicate(v.get("predicate")) {
                continue;
            }
            let pr = v.get("priority").and_then(Value::as_i64).unwrap_or(1000);
            out.push((pr, id, v));
        }
        out.sort_by(|a, b| (a.0, &a.1).cmp(&(b.0, &b.1)));
        out.into_iter().map(|(_, id, v)| (id, v)).collect()
    }

    /// Tectonic's `NoisesMixin`: `tectonic:parameter/<x>` noises are seeded as `minecraft:<x>`.
    pub fn noise_seed_name(&self, id: &str) -> String {
        if self.loaded.contains("tectonic") {
            if let Some(p) = id.strip_prefix("tectonic:parameter/") {
                return format!("minecraft:{p}");
            }
        }
        id.to_string()
    }
}
