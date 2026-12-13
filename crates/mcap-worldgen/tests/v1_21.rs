//! v1_21 generator tests. Reference-world comparisons are skipped when the (gitignored) test
//! data is not present.

use mcap_core::{DataPack, GenLevel, biome, block};
use mcap_worldgen::v1_21::{self, climate, overworld_biomes};
use std::path::{Path, PathBuf};
use std::sync::Arc;

fn root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}

/// Vanilla 1.21.1 data: the client jar if available, else the extracted reference data.
fn pack() -> Option<DataPack> {
    let mut p = DataPack::new();
    let jar = Path::new(r"C:\Users\mathi\AppData\Roaming\ModrinthApp\meta\versions\1.21.1-0.20.1\1.21.1-0.20.1.jar");
    if jar.exists() {
        p.add_zip(jar).ok()?;
        return Some(p);
    }
    let data = root().join(".ref/data-1.21.1");
    if data.join("data").exists() {
        p.add_dir(&data).ok()?;
        p.set_version_json(br#"{"id":"1.21.1","world_version":3955}"#);
        return Some(p);
    }
    None
}

#[test]
fn overworld_preset_size_and_order() {
    let l = overworld_biomes::overworld(overworld_biomes::Features { cherry_grove: true, pale_garden: false });
    // 1.21.1 `reports/biome_parameters/minecraft/overworld.json` has 7593 entries (verified with check_preset).
    assert_eq!(l.len(), 7593);
    assert_eq!(l[0].1, "minecraft:mushroom_fields");
    assert_eq!(l.last().unwrap().1, "minecraft:deep_dark");
}

#[test]
fn rtree_matches_brute_force_distance() {
    let l = overworld_biomes::overworld(overworld_biomes::Features { cherry_grove: true, pale_garden: false });
    let entries: Vec<_> = l.iter().map(|(p, b)| (*p, biome::id(b))).collect();
    let tree = climate::RTree::new(entries.clone());
    // Pseudo-random targets; the tree result must have minimal fitness.
    let mut s = 0x1234_5678_9abc_def0u64;
    for _ in 0..20000 {
        let mut t = [0i64; 6];
        for v in t.iter_mut() {
            s = s.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            *v = ((s >> 33) % 24000) as i64 - 12000;
        }
        let (b, _) = tree.search(t, None);
        let fit = |p: &climate::ParamPoint| -> i64 {
            let sp = p.space();
            (0..7).map(|i| {
                let d = sp[i].dist(if i < 6 { t[i] } else { 0 });
                d * d
            }).sum()
        };
        let best = entries.iter().map(|(p, _)| fit(p)).min().unwrap();
        let got = entries.iter().filter(|(_, bb)| *bb == b).map(|(p, _)| fit(p)).min().unwrap();
        assert_eq!(got, best);
    }
}

#[test]
fn noise_regression_values() {
    // Values produced by this implementation after it was verified block-for-block against
    // vanilla 1.21.1 output (guards against accidental changes to the noise math).
    let Some(p) = pack() else { return };
    let g = v1_21::Generator::new(&p, 12345, "minecraft:overworld").unwrap();
    let mut s = v1_21::eval::Scratch::new(&g.g);
    let c = g.climate(10, 16, -20, &mut s);
    let c2 = g.climate(-1000, 0, 2500, &mut s);
    assert_eq!(c, [-329, 6881, -2544, -6807, -1237, 4318]);
    assert_eq!(c2, [-380, 522, 862, -1266, 5123, 2943]);
    // Climate is deterministic and stable across calls (memo state must not leak).
    assert_eq!(c, g.climate(10, 16, -20, &mut s));
}

#[test]
fn biomes_match_reference_world() {
    let Some(p) = pack() else { return };
    let region = root().join("testdata/worlds/1.21.1-12345/world/region");
    if !region.exists() {
        return;
    }
    let g = v1_21::create(Arc::new(p), 12345, "minecraft:overworld").unwrap();
    let r = mcap_anvil::Region::open(&region.join("r.0.0.mca")).unwrap();
    let mut n = 0;
    for (lx, lz) in r.present().into_iter().take(40) {
        let (c, status) = r.read_chunk(lx, lz).unwrap().unwrap();
        if status.ends_with("empty") || status.contains("structure") {
            continue;
        }
        let gc = g.generate_chunk(c.cx, c.cz, GenLevel::Biomes);
        assert_eq!(c.biomes, gc.biomes, "chunk {},{}", c.cx, c.cz);
        n += 1;
    }
    assert!(n > 0);
}

#[test]
fn blocks_match_bare_reference_world() {
    let Some(p) = pack() else { return };
    let region = root().join("testdata/worlds/bare-1.21.1-12345/world/region");
    if !region.exists() {
        return;
    }
    let g = v1_21::create(Arc::new(p), 12345, "minecraft:overworld").unwrap();
    let r = mcap_anvil::Region::open(&region.join("r.0.0.mca")).unwrap();
    let water0 = block::id("minecraft:water[level=0]");
    let mut checked = 0;
    for (lx, lz) in r.present() {
        let (c, status) = r.read_chunk(lx, lz).unwrap().unwrap();
        if status != "minecraft:full" || checked >= 6 {
            continue;
        }
        let gc = g.generate_chunk(c.cx, c.cz, GenLevel::Surface);
        let mut bad = 0;
        for y in c.min_y..c.min_y + c.height as i32 {
            for z in 0..16 {
                for x in 0..16 {
                    let a = c.get(x, y, z);
                    let b = gc.get(x, y, z);
                    let n = block::name(a);
                    let post = n.starts_with("minecraft:water[level=") && a != water0 || (a == water0 && block::is_air(b));
                    if a != b && !post {
                        bad += 1;
                    }
                }
            }
        }
        assert_eq!(bad, 0, "chunk {},{}", c.cx, c.cz);
        checked += 1;
    }
    assert!(checked > 0);
}

#[test]
fn biome_zoom_seed() {
    // BiomeManager.obfuscateSeed is SHA-256 of the little-endian seed; first 8 bytes LE.
    let v = v1_21::surface::obfuscate_seed(0);
    use sha2::Digest;
    let h = sha2::Sha256::digest([0u8; 8]);
    assert_eq!(v, i64::from_le_bytes(h[0..8].try_into().unwrap()));
}

#[test]
fn tectonic_config_semantics() {
    use mcap_worldgen::v1_21::mods::Tectonic;
    let d = Tectonic::default();
    assert_eq!((d.min_y, d.max_y, d.snow_start_offset), (-64, 320, 128));
    assert_eq!(d.value("underground_rivers"), -1.0);
    assert_eq!(d.value("alternate_erosion_scale"), 1.0);
    assert!(!d.test("disable_islands"));
    let v: serde_json::Value = serde_json::json!({
        "minor_version": 1,
        "general": {"mod_enabled": true, "snow_start_offset": 200},
        "global_terrain": {"min_y": -128, "max_y": 640, "vertical_scale": 1.75},
        "islands": {"enabled": false, "noise_scale": 0.2},
        "biomes": {"temperature_scale": 0.3, "temperature_multiplier": 1.0, "temperature_offset": 0.1}
    });
    let t = Tectonic::from_json(&v);
    assert_eq!((t.min_y, t.max_y, t.snow_start_offset), (-128, 640, 200));
    assert_eq!(t.value("vertical_scale"), 1.75);
    assert!(t.test("disable_islands") && t.test("increased_height"));
    // legacy noise codec needs all three fields; island noise falls back to the default
    assert_eq!(t.island_noise.scale, 0.11);
    assert_eq!(t.temperature.offset, 0.1);
    // invalid limits (not a multiple of 16) fall back to vanilla
    let t = Tectonic::from_json(&serde_json::json!({"general": {"mod_enabled": true}, "global_terrain": {"min_y": -100, "max_y": 640}}));
    assert!(t.vanilla_limits());
    // v2 format
    let t = Tectonic::from_json(&serde_json::json!({"enabled": true, "feature_toggles": {"increased_height": true}, "terrain_scales": {"ocean_depth": -0.2}}));
    assert_eq!((t.max_y, t.ocean_depth), (640, -0.2));
}
