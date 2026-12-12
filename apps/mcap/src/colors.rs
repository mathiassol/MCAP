//! Map colour tables per biome.
//!
//! Row 0 ("Biomes" style) uses the long-established seed-map palette so the map reads
//! familiar at a glance; row 1 is an approximate natural ground colour used by the "Terrain"
//! style until exact block colours are available; row 2 is water colour from biome data.

use mcap_core::{BiomeId, DataPack, biome};

fn hex(v: u32) -> [u8; 4] {
    [(v >> 16) as u8, (v >> 8) as u8, v as u8, 255]
}

/// Classic seed-map biome colours.
pub fn biome_map_color(name: &str) -> [u8; 4] {
    let n = name.strip_prefix("minecraft:").unwrap_or(name);
    let c = match n {
        "ocean" => 0x000070,
        "deep_ocean" => 0x000030,
        "warm_ocean" => 0x0000AC,
        "lukewarm_ocean" => 0x000090,
        "deep_lukewarm_ocean" => 0x000040,
        "cold_ocean" => 0x202070,
        "deep_cold_ocean" => 0x202038,
        "frozen_ocean" => 0x7070D6,
        "deep_frozen_ocean" => 0x404090,
        "mushroom_fields" => 0xFF00FF,
        "plains" => 0x8DB360,
        "sunflower_plains" => 0xB5DB88,
        "snowy_plains" => 0xFFFFFF,
        "ice_spikes" => 0xB4DCDC,
        "desert" => 0xFA9418,
        "swamp" => 0x07F9B2,
        "mangrove_swamp" => 0x2CCC8E,
        "forest" => 0x056621,
        "flower_forest" => 0x2D8E49,
        "birch_forest" => 0x307444,
        "dark_forest" => 0x40511A,
        "old_growth_birch_forest" => 0x589C6C,
        "old_growth_pine_taiga" => 0x596651,
        "old_growth_spruce_taiga" => 0x818E79,
        "taiga" => 0x0B6659,
        "snowy_taiga" => 0x31554A,
        "savanna" => 0xBDB25F,
        "savanna_plateau" => 0xA79D64,
        "windswept_hills" => 0x606060,
        "windswept_gravelly_hills" => 0x888888,
        "windswept_forest" => 0x507050,
        "windswept_savanna" => 0xE5DA87,
        "jungle" => 0x537B09,
        "sparse_jungle" => 0x628B17,
        "bamboo_jungle" => 0x768E14,
        "badlands" => 0xD94515,
        "eroded_badlands" => 0xFF6D3D,
        "wooded_badlands" => 0xB09765,
        "meadow" => 0x60A445,
        "cherry_grove" => 0xFFA8D8,
        "grove" => 0x47726C,
        "snowy_slopes" => 0xC4C4C4,
        "frozen_peaks" => 0xA0A0E0,
        "jagged_peaks" => 0xDCDCC8,
        "stony_peaks" => 0x7B8F74,
        "river" => 0x0000FF,
        "frozen_river" => 0xA0A0FF,
        "beach" => 0xFADE55,
        "snowy_beach" => 0xFAF0C0,
        "stony_shore" => 0xA2A284,
        "dripstone_caves" => 0x4E3012,
        "lush_caves" => 0x283C00,
        "deep_dark" => 0x031F29,
        "pale_garden" => 0x696D68,
        "nether_wastes" => 0xBF3B3B,
        "warped_forest" => 0x49907B,
        "crimson_forest" => 0xDD0808,
        "soul_sand_valley" => 0x5E3830,
        "basalt_deltas" => 0x403636,
        "the_end" => 0x8080FF,
        "end_highlands" => 0xB5B536,
        "end_midlands" => 0xFFF5AB,
        "small_end_islands" => 0x4B4BAB,
        "end_barrens" => 0x7070CC,
        "the_void" => 0x000000,
        _ => return hashed(name, 0.42, 0.55),
    };
    hex(c)
}

/// Approximate natural top colour (grass/sand/snow/stone...) per biome.
pub fn natural_color(name: &str, pack: Option<&DataPack>) -> [u8; 4] {
    let n = name.strip_prefix("minecraft:").unwrap_or(name);
    let fixed = match n {
        "desert" | "beach" => Some(0xD9CB97),
        "snowy_beach" | "snowy_plains" | "ice_spikes" | "snowy_slopes" | "frozen_peaks" | "grove" | "snowy_taiga"
        | "frozen_river" | "frozen_ocean" | "deep_frozen_ocean" => Some(0xE8EEF2),
        "jagged_peaks" => Some(0xE3E7EA),
        "badlands" | "eroded_badlands" => Some(0xB5693A),
        "wooded_badlands" => Some(0x8E7A47),
        "stony_peaks" | "stony_shore" | "windswept_gravelly_hills" => Some(0x8A8A86),
        "mushroom_fields" => Some(0x8D7A8E),
        "nether_wastes" => Some(0x6E2A28),
        "crimson_forest" => Some(0x7A1A1A),
        "warped_forest" => Some(0x2B5E58),
        "soul_sand_valley" => Some(0x4F3D30),
        "basalt_deltas" => Some(0x4A4A4E),
        "the_end" | "end_highlands" | "end_midlands" | "small_end_islands" | "end_barrens" => Some(0xDCDEA0),
        "dripstone_caves" => Some(0x7A5C46),
        "deep_dark" => Some(0x1E2A30),
        _ => None,
    };
    if let Some(c) = fixed {
        return hex(c);
    }
    // Grass colour from the biome's climate (vanilla colormap approximation) or explicit override.
    if let Some(p) = pack {
        if let Some(b) = p.get("worldgen/biome", name) {
            if let Some(c) = b.pointer("/effects/grass_color").and_then(|v| v.as_u64()) {
                return hex(c as u32);
            }
            let t = b.get("temperature").and_then(|v| v.as_f64()).unwrap_or(0.8);
            let d = b.get("downfall").and_then(|v| v.as_f64()).unwrap_or(0.4);
            let mut c = grass_from_climate(t, d);
            if n.contains("swamp") {
                c = [0x6A, 0x70, 0x39, 255];
            }
            if n.contains("forest") || n.contains("jungle") || n.contains("taiga") {
                // Canopy reads darker from above.
                c = [(c[0] as f32 * 0.72) as u8, (c[1] as f32 * 0.78) as u8, (c[2] as f32 * 0.72) as u8, 255];
            }
            return c;
        }
    }
    hex(0x7DA35A)
}

/// Bilinear approximation of vanilla's grass colormap triangle.
pub fn grass_from_climate(temperature: f64, downfall: f64) -> [u8; 4] {
    let t = temperature.clamp(0.0, 1.0);
    let d = downfall.clamp(0.0, 1.0) * t;
    // Corners of the colormap: hot+dry, hot+wet, cold.
    let hot_dry = [0xBF, 0xB7, 0x55];
    let hot_wet = [0x47, 0xCD, 0x33];
    let cold = [0x80, 0xB4, 0x97];
    let mut out = [0u8; 4];
    for i in 0..3 {
        let hot = hot_dry[i] as f64 + (hot_wet[i] as f64 - hot_dry[i] as f64) * (d / t.max(1e-3));
        out[i] = (cold[i] as f64 + (hot - cold[i] as f64) * t) as u8;
    }
    out[3] = 255;
    out
}

pub fn water_color(name: &str, pack: Option<&DataPack>) -> [u8; 4] {
    if let Some(p) = pack {
        if let Some(b) = p.get("worldgen/biome", name) {
            if let Some(c) = b.pointer("/effects/water_color").and_then(|v| v.as_u64()) {
                let c = hex(c as u32);
                // Vanilla water colours are tints over a grey texture; darken to read as water.
                return [(c[0] as f32 * 0.55) as u8, (c[1] as f32 * 0.62) as u8, (c[2] as f32 * 0.85) as u8, 255];
            }
        }
    }
    hex(0x24427A)
}

fn hashed(name: &str, s: f32, l: f32) -> [u8; 4] {
    let h = mcap_core::java_string_hash(name) as u32;
    let hue = (h % 360) as f32;
    let c = (1.0 - (2.0 * l - 1.0).abs()) * s;
    let x = c * (1.0 - ((hue / 60.0) % 2.0 - 1.0).abs());
    let m = l - c / 2.0;
    let (r, g, b) = match (hue / 60.0) as u32 {
        0 => (c, x, 0.0),
        1 => (x, c, 0.0),
        2 => (0.0, c, x),
        3 => (0.0, x, c),
        4 => (x, 0.0, c),
        _ => (c, 0.0, x),
    };
    [((r + m) * 255.0) as u8, ((g + m) * 255.0) as u8, ((b + m) * 255.0) as u8, 255]
}

/// Build palette rows for every biome interned so far.
pub fn build_rows(pack: Option<&DataPack>) -> [Vec<[u8; 4]>; 3] {
    let n = biome::count().min(mcap_render::map::PALETTE_WIDTH as usize);
    let mut rows = [Vec::with_capacity(n), Vec::with_capacity(n), Vec::with_capacity(n)];
    for i in 0..n {
        let name = biome::name(BiomeId(i as u16));
        rows[0].push(biome_map_color(name));
        rows[1].push(natural_color(name, pack));
        rows[2].push(water_color(name, pack));
    }
    rows
}

pub fn pretty_biome(name: &str) -> String {
    let n = name.split(':').nth(1).unwrap_or(name);
    let mut s = String::with_capacity(n.len());
    for (i, w) in n.split('_').enumerate() {
        if i > 0 {
            s.push(' ');
        }
        let mut c = w.chars();
        if let Some(f) = c.next() {
            s.extend(f.to_uppercase());
            s.push_str(c.as_str());
        }
    }
    s
}

pub fn is_snowy(name: &str) -> bool {
    let n = name.strip_prefix("minecraft:").unwrap_or(name);
    matches!(n, "snowy_plains" | "ice_spikes" | "snowy_slopes" | "frozen_peaks" | "jagged_peaks" | "grove" | "snowy_taiga" | "snowy_beach")
}
