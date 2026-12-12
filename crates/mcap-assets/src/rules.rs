//! Per-block knowledge that lives in game code rather than assets: tints, light emission,
//! invisible blocks, entity-rendered blocks, and fallback colours.

use crate::Tint;

fn prop<'a>(props: &[(&'a str, &'a str)], k: &str) -> Option<&'a str> {
    props.iter().find(|(pk, _)| *pk == k).map(|(_, v)| *v)
}

fn prop_num(props: &[(&str, &str)], k: &str) -> u32 {
    prop(props, k).and_then(|v| v.parse().ok()).unwrap_or(0)
}

fn is_true(props: &[(&str, &str)], k: &str) -> bool {
    prop(props, k) == Some("true")
}

/// Split `ns:path` -> (ns, path).
pub(crate) fn split(base: &str) -> (&str, &str) {
    base.split_once(':').unwrap_or(("minecraft", base))
}

/// Biome/colour tint for a block (applies to faces with `tintindex`).
pub(crate) fn tint(base: &str, props: &[(&str, &str)]) -> Tint {
    let (ns, n) = split(base);
    if ns == "minecraft" {
        return match n {
            "grass_block" | "short_grass" | "grass" | "tall_grass" | "fern" | "large_fern" | "potted_fern"
            | "sugar_cane" | "pink_petals" | "bush" | "wildflowers" => Tint::Grass,
            "oak_leaves" | "jungle_leaves" | "acacia_leaves" | "dark_oak_leaves" | "mangrove_leaves" | "vine" => {
                Tint::Foliage
            }
            "birch_leaves" => Tint::Fixed([0x80, 0xA7, 0x55]),
            "spruce_leaves" => Tint::Fixed([0x61, 0x99, 0x61]),
            "water" | "bubble_column" | "water_cauldron" => Tint::Water,
            "lily_pad" => Tint::Fixed([0x20, 0x80, 0x30]),
            "attached_melon_stem" | "attached_pumpkin_stem" => Tint::Fixed([0xE0, 0xC7, 0x1C]),
            "melon_stem" | "pumpkin_stem" => {
                let a = prop_num(props, "age").min(7);
                Tint::Fixed([(a * 32) as u8, (255 - a * 8) as u8, (a * 4) as u8])
            }
            "redstone_wire" => {
                let f = prop_num(props, "power").min(15) as f32 / 15.0;
                let r = f * 0.6 + if f > 0.0 { 0.4 } else { 0.3 };
                let g = (f * f * 0.7 - 0.5).clamp(0.0, 1.0);
                let b = (f * f * 0.6 - 0.7).clamp(0.0, 1.0);
                Tint::Fixed([(r * 255.0) as u8, (g * 255.0) as u8, (b * 255.0) as u8])
            }
            _ => Tint::None,
        };
    }
    // Modded heuristics (only affects faces that declare a tintindex).
    if n.contains("leaves") || n.contains("leaf") || n.contains("vine") || n.contains("hedge") {
        Tint::Foliage
    } else if n.contains("grass") || n.contains("fern") || n.contains("bush") {
        Tint::Grass
    } else if n.contains("water") {
        Tint::Water
    } else {
        Tint::None
    }
}

/// Block light emission (0..15).
pub(crate) fn emissive(base: &str, props: &[(&str, &str)]) -> u8 {
    let (ns, n) = split(base);
    let lit = is_true(props, "lit");
    if ns != "minecraft" {
        if lit {
            return 12;
        }
        return if n.contains("lantern") || n.contains("glowstone") || n.contains("froglight") {
            14
        } else if n.contains("torch") {
            12
        } else {
            0
        };
    }
    let v = match n {
        "glowstone" | "sea_lantern" | "lava" | "beacon" | "conduit" | "end_gateway" | "end_portal" | "fire"
        | "jack_o_lantern" | "lantern" | "shroomlight" | "ochre_froglight" | "verdant_froglight"
        | "pearlescent_froglight" | "lava_cauldron" => 15,
        "torch" | "wall_torch" | "end_rod" => 14,
        "soul_fire" | "soul_lantern" | "soul_torch" | "soul_wall_torch" | "crying_obsidian" => 10,
        "nether_portal" => 11,
        "magma_block" => 3,
        "glow_lichen" => 7,
        "enchanting_table" | "ender_chest" => 7,
        "sculk_catalyst" => 6,
        "amethyst_cluster" => 5,
        "large_amethyst_bud" => 4,
        "medium_amethyst_bud" => 2,
        "small_amethyst_bud" | "brewing_stand" | "brown_mushroom" | "dragon_egg" | "end_portal_frame"
        | "sculk_sensor" | "calibrated_sculk_sensor" => 1,
        "campfire" if lit => 15,
        "soul_campfire" if lit => 10,
        "redstone_lamp" if lit => 15,
        "furnace" | "smoker" | "blast_furnace" if lit => 13,
        "redstone_torch" | "redstone_wall_torch" if lit => 7,
        "redstone_ore" | "deepslate_redstone_ore" if lit => 9,
        "candle_cake" if lit => 3,
        "vault" if prop(props, "vault_state").is_some_and(|s| s != "inactive") => 6,
        "trial_spawner" => {
            if prop(props, "trial_spawner_state").is_some_and(|s| s != "inactive") { 8 } else { 4 }
        }
        "cave_vines" | "cave_vines_plant" if is_true(props, "berries") => 14,
        "sea_pickle" if is_true(props, "waterlogged") => 3 + 3 * prop_num(props, "pickles").max(1),
        "respawn_anchor" => match prop_num(props, "charges") {
            0 => 0,
            c => (c * 4 - 1).min(15),
        },
        "light" => prop_num(props, "level").min(15),
        "firefly_bush" => 2,
        _ if n.ends_with("candle") && lit => 3 * prop_num(props, "candles").max(1),
        _ if n.contains("copper_bulb") && lit => {
            if n.contains("oxidized") {
                4
            } else if n.contains("weathered") {
                8
            } else if n.contains("exposed") {
                12
            } else {
                15
            }
        }
        _ => 0,
    };
    v.min(15) as u8
}

/// Blocks that never render geometry.
pub(crate) fn invisible(base: &str) -> bool {
    matches!(
        base,
        "minecraft:air"
            | "minecraft:cave_air"
            | "minecraft:void_air"
            | "minecraft:barrier"
            | "minecraft:light"
            | "minecraft:structure_void"
            | "minecraft:moving_piston"
    )
}

/// Approximate geometry for block-entity-rendered blocks whose models have no elements.
/// Returns box (from, to) in 0..16 units, or None to render nothing.
pub(crate) fn entity_box(base: &str) -> Option<([f32; 3], [f32; 3])> {
    let (_, n) = split(base);
    if n == "chest" || n == "trapped_chest" || n == "ender_chest" || n.ends_with("_chest") {
        Some(([1.0, 0.0, 1.0], [15.0, 14.0, 15.0]))
    } else if n.ends_with("shulker_box") {
        Some(([0.0; 3], [16.0; 3]))
    } else if n.ends_with("_bed") {
        Some(([0.0; 3], [16.0, 9.0, 16.0]))
    } else if n == "decorated_pot" {
        Some(([1.0, 0.0, 1.0], [15.0, 16.0, 15.0]))
    } else {
        None
    }
}

/// Fallback map colour from a block name (for blocks without usable assets).
pub(crate) fn name_color(base: &str) -> [u8; 4] {
    let (_, n) = split(base);
    let table: &[(&str, [u8; 4])] = &[
        ("water", [63, 118, 228, 180]),
        ("lava", [207, 92, 20, 255]),
        ("glass", [200, 220, 230, 100]),
        ("leaves", [60, 120, 40, 255]),
        ("leaf", [60, 120, 40, 255]),
        ("grass", [110, 160, 70, 255]),
        ("log", [110, 85, 50, 255]),
        ("wood", [140, 105, 65, 255]),
        ("plank", [160, 125, 80, 255]),
        ("sand", [219, 207, 163, 255]),
        ("snow", [240, 245, 250, 255]),
        ("ice", [160, 190, 240, 255]),
        ("dirt", [134, 96, 67, 255]),
        ("mud", [70, 60, 55, 255]),
        ("clay", [160, 165, 180, 255]),
        ("copper", [190, 110, 80, 255]),
        ("gold", [240, 200, 60, 255]),
        ("iron", [190, 190, 190, 255]),
        ("steel", [150, 155, 160, 255]),
        ("brass", [200, 160, 70, 255]),
        ("andesite", [135, 135, 135, 255]),
        ("deepslate", [80, 80, 85, 255]),
        ("stone", [125, 125, 125, 255]),
        ("cobble", [115, 115, 115, 255]),
        ("brick", [150, 95, 80, 255]),
        ("ore", [125, 125, 125, 255]),
    ];
    for (k, c) in table {
        if n.contains(k) {
            return *c;
        }
    }
    // Stable hash -> muted colour.
    let mut h: u32 = 2166136261;
    for b in base.bytes() {
        h = (h ^ b as u32).wrapping_mul(16777619);
    }
    [96 + (h & 63) as u8, 96 + ((h >> 8) & 63) as u8, 96 + ((h >> 16) & 63) as u8, 255]
}
