//! Biome grass/foliage/water/sky colours, matching vanilla's colormap lookups.

use crate::texture::Colormap;
use mcap_core::{BiomeId, DataPack, biome};
use serde_json::Value;

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub struct BiomeColors {
    pub grass: [u8; 3],
    pub foliage: [u8; 3],
    pub water: [u8; 3],
    pub sky: [u8; 3],
}

const DEFAULT_GRASS: u32 = 0xFF00FF; // GrassColor.get out-of-range (-65281)
const DEFAULT_FOLIAGE: u32 = 0x48B518;

fn rgb(c: u32) -> [u8; 3] {
    [(c >> 16) as u8, (c >> 8) as u8, c as u8]
}

/// Colour value: int, "#rrggbb", or `{argument|value: ...}` (26.x environment attributes).
fn parse_color(v: &Value) -> Option<u32> {
    match v {
        Value::Number(n) => n.as_i64().map(|c| (c as u32) & 0xFFFFFF),
        Value::String(s) => {
            let s = s.trim();
            if let Some(h) = s.strip_prefix('#') {
                u32::from_str_radix(h, 16).ok().map(|c| c & 0xFFFFFF)
            } else {
                s.parse::<i64>().ok().map(|c| (c as u32) & 0xFFFFFF)
            }
        }
        Value::Object(o) => o.get("argument").or_else(|| o.get("value")).and_then(parse_color),
        _ => None,
    }
}

/// `GrassColor.get` / `FoliageColor.get`.
fn sample(map: Option<&Colormap>, temperature: f32, downfall: f32, default: u32) -> u32 {
    let Some(m) = map else { return default };
    let t = temperature.clamp(0.0, 1.0) as f64;
    let d = downfall.clamp(0.0, 1.0) as f64 * t;
    let i = ((1.0 - t) * 255.0) as usize;
    let j = ((1.0 - d) * 255.0) as usize;
    let k = (j << 8) | i;
    if k >= m.w * m.h {
        return default;
    }
    let p = m.rgb[k];
    ((p[0] as u32) << 16) | ((p[1] as u32) << 8) | p[2] as u32
}

pub(crate) fn compute(dp: &DataPack, id: BiomeId, grass_map: Option<&Colormap>, foliage_map: Option<&Colormap>) -> BiomeColors {
    let v = dp.get("worldgen/biome", biome::name(id)).unwrap_or(Value::Null);
    let temperature = v.get("temperature").and_then(Value::as_f64).unwrap_or(0.8) as f32;
    let downfall = v.get("downfall").and_then(Value::as_f64).unwrap_or(0.4) as f32;
    let eff = v.get("effects");
    let attrs = v.get("attributes");
    let get = |key: &str| -> Option<u32> {
        eff.and_then(|e| e.get(key)).and_then(parse_color).or_else(|| {
            attrs
                .and_then(|a| a.get(format!("minecraft:visual/{key}")).or_else(|| a.get(key)))
                .and_then(parse_color)
        })
    };

    let mut grass = get("grass_color").unwrap_or_else(|| sample(grass_map, temperature, downfall, DEFAULT_GRASS));
    match eff.and_then(|e| e.get("grass_color_modifier")).and_then(Value::as_str) {
        Some("dark_forest") => grass = ((grass & 0xFEFEFE) + 0x28340A) >> 1,
        // Real swamp colour depends on BIOME_INFO_NOISE; use the common (noise >= -0.1) value.
        Some("swamp") => grass = 0x6A7039,
        _ => {}
    }
    let foliage = get("foliage_color").unwrap_or_else(|| sample(foliage_map, temperature, downfall, DEFAULT_FOLIAGE));
    let water = get("water_color").unwrap_or(0x3F76E4);
    let sky = get("sky_color").unwrap_or(0x78A7FF);
    BiomeColors { grass: rgb(grass), foliage: rgb(foliage), water: rgb(water), sky: rgb(sky) }
}
