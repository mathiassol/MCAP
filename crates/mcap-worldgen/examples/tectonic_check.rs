//! Verify Tectonic support against a real NeoForge 1.21.1 server (via mcap-exact).
//!
//! Builds a minimal game dir with Tectonic + Lithostitched, the user's `config/tectonic.json`
//! and a "bare" datapack (vanilla biomes without features/carvers), generates reference chunks
//! with the real server, then compares biomes and blocks with the native generator built from
//! the same directory through mcap-profiles.
//!
//! Usage: tectonic_check <work-dir> [--config <tectonic.json>] [--seed n] [--reuse]
use mcap_core::{BlockId, GenLevel, block};
use mcap_exact::*;
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

/// Feature-placed blocks ignored for the terrain height comparison.
const TERRAIN_SKIP: &[&str] = &["flower", "bush", "leaf_litter", "short_grass", "tall_grass", "fern", "dry_", "lichen", "lantern", "moss_carpet", "firefly"];

const MODS: &str = r"C:\Users\mathi\AppData\Roaming\ModrinthApp\profiles\Create Infinity\mods";

/// "Bare" datapack: every biome of the merged pack without features/carvers, every structure
/// set with placement frequency 0 (structures never generate).
fn bare_pack(dst: &Path, pack: &mcap_core::DataPack) {
    let _ = std::fs::remove_dir_all(dst);
    for id in pack.list("worldgen/biome") {
        let (ns, path) = id.split_once(':').unwrap();
        let mut v = pack.get("worldgen/biome", &id).unwrap();
        v["carvers"] = serde_json::json!({});
        v["features"] = serde_json::json!([]);
        let f = dst.join(format!("data/{ns}/worldgen/biome/{path}.json"));
        std::fs::create_dir_all(f.parent().unwrap()).unwrap();
        std::fs::write(f, serde_json::to_vec(&v).unwrap()).unwrap();
    }
    for id in pack.list("worldgen/structure_set") {
        let (ns, path) = id.split_once(':').unwrap();
        let mut v = pack.get("worldgen/structure_set", &id).unwrap();
        v["placement"]["frequency"] = serde_json::json!(0.0);
        let f = dst.join(format!("data/{ns}/worldgen/structure_set/{path}.json"));
        std::fs::create_dir_all(f.parent().unwrap()).unwrap();
        std::fs::write(f, serde_json::to_vec(&v).unwrap()).unwrap();
    }
    std::fs::write(
        dst.join("pack.mcmeta"),
        r#"{"pack":{"description":"mcap bare","pack_format":48,"supported_formats":[0,999]}}"#,
    )
    .unwrap();
}
fn main() {
    let a: Vec<String> = std::env::args().collect();
    let work = PathBuf::from(&a[1]);
    let flag = |n: &str| a.iter().position(|x| x == n).and_then(|i| a.get(i + 1)).cloned();
    let seed: i64 = flag("--seed").map(|s| s.parse().unwrap()).unwrap_or(12345);
    let config = flag("--config")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(r"C:\Users\mathi\AppData\Roaming\ModrinthApp\profiles\Create Infinity\config\tectonic.json"));

    // --- game dir
    let game = work.join("game");
    let _ = std::fs::remove_dir_all(&game);
    std::fs::create_dir_all(game.join("mods")).unwrap();
    std::fs::create_dir_all(game.join("config")).unwrap();
    let prefixes: Vec<String> = flag("--mods").unwrap_or_else(|| "tectonic-,lithostitched-".into()).split(',').map(str::to_string).collect();
    let mut jars = Vec::new();
    for e in std::fs::read_dir(MODS).unwrap().flatten() {
        let n = e.file_name().to_string_lossy().to_string();
        if prefixes.iter().any(|p| n.starts_with(p.as_str())) {
            let d = game.join("mods").join(&n);
            std::fs::copy(e.path(), &d).unwrap();
            jars.push(d);
        }
    }
    std::fs::copy(&config, game.join("config/tectonic.json")).unwrap();
    let vb = config.with_file_name("vanillabackport-common.toml");
    if vb.exists() {
        std::fs::copy(&vb, game.join("config/vanillabackport-common.toml")).unwrap();
    }
    let profile = mcap_profiles::profile_from_dir(&game, "1.21.1", mcap_profiles::Loader::NeoForge, Some("21.1.268".into()));
    let cache = std::env::temp_dir().join("mcap-profile-check");
    let pack0 = mcap_profiles::build_datapack(&profile, None, &cache).expect("datapack");
    let bare = game.join("datapacks/bare");
    bare_pack(&bare, &pack0);

    // --- native generator from the same directory
    let profile = mcap_profiles::profile_from_dir(&game, "1.21.1", mcap_profiles::Loader::NeoForge, Some("21.1.268".into()));
    let pack = mcap_profiles::build_datapack(&profile, None, &cache).expect("datapack");
    let generator = mcap_worldgen::create_generator(Arc::new(pack), seed, "minecraft:overworld").expect("generator");
    println!("native: min_y={} height={}", generator.info().min_y, generator.info().height);

    // --- reference server
    let spec = ServerSpec {
        mc_version: "1.21.1".into(),
        loader: Loader::NeoForge,
        loader_version: Some("21.1.268".into()),
        mod_jars: jars,
        datapacks: vec![bare.clone()],
        config_dir: Some(game.join("config")),
        java: None,
    };
    let t0 = Instant::now();
    let opts = ExactOptions {
        cache_root: work.join("exact"),
        allow_vanilla_fallback: false,
        on_event: Some(Arc::new(move |e: &ExactEvent| match e {
            ExactEvent::Generating { .. } | ExactEvent::ChunksReady(_) | ExactEvent::Downloading { .. } => {}
            o => println!("[{:6.1}s] {o:?}", t0.elapsed().as_secs_f32()),
        })),
        ..Default::default()
    };
    accept_eula(&opts.cache_root).ok();
    let s = ExactSession::start(spec, seed, opts).expect("start");
    loop {
        match s.recv_event(Duration::from_secs(3600)) {
            Some(ExactEvent::Ready) => break,
            Some(ExactEvent::Failed(m)) => panic!("server failed: {m}"),
            None => panic!("no events"),
            _ => {}
        }
    }
    let r = s.report();
    println!("server ready: mods {}/{} loaded, excluded {:?}", r.mods_loaded, r.mods_total, r.excluded_mods);
    let mut areas = vec![(-6, -6, 5, 5), (120, -190, 129, -181), (-260, 300, -251, 309), (400, 400, 407, 407)];
    // --find a,b,c: add an 8x8 area around the nearest chunk of each biome (searched at the
    // surface and at y = -32 for cave biomes).
    if let Some(list) = flag("--find") {
        let r = 400i32;
        let w = (2 * r + 1) as usize;
        for qy in [16, -8] {
            let mut out = vec![mcap_core::BiomeId::default(); w * w];
            generator.biomes_2d(-r * 4 + 2, -r * 4 + 2, w, w, 4, Some(qy), &mut out);
            for name in list.split(',') {
                let id = mcap_core::biome::id(name);
                let best = (0..w * w)
                    .filter(|&i| out[i] == id)
                    .map(|i| ((i % w) as i32 - r, (i / w) as i32 - r))
                    .min_by_key(|(x, z)| (*x as i64).pow(2) + (*z as i64).pow(2));
                if let Some((x, z)) = best {
                    if !areas.iter().any(|a| a.0 <= x && x <= a.2 && a.1 <= z && z <= a.3) {
                        println!("{name} near chunk {x},{z} (qy {qy})");
                        areas.push((x - 4, z - 4, x + 3, z + 3));
                    }
                }
            }
        }
    }
    let mut want = HashSet::new();
    for &(x0, z0, x1, z1) in &areas {
        s.request_area(x0, z0, x1, z1);
        for z in z0..=z1 {
            for x in x0..=x1 {
                want.insert((x, z));
            }
        }
    }
    let mut got = HashSet::new();
    while got.len() < want.len() {
        match s.recv_event(Duration::from_secs(1800)) {
            Some(ExactEvent::ChunksReady(v)) => got.extend(v.into_iter().filter(|c| want.contains(c))),
            Some(ExactEvent::Failed(m)) => panic!("{m}"),
            None => panic!("timeout {}/{}", got.len(), want.len()),
            _ => {}
        }
    }
    println!("reference: {} chunks in {:.0}s", got.len(), t0.elapsed().as_secs_f32());

    // --- compare
    let water0 = block::id("minecraft:water[level=0]");
    let (mut bok, mut bbad, mut ok, mut bad, mut post, mut hok, mut hbad) = (0usize, 0usize, 0usize, 0usize, 0usize, 0usize, 0usize);
    let mut pairs: HashMap<(BlockId, BlockId), usize> = HashMap::new();
    let mut shown = 0;
    let mut coords: Vec<_> = got.into_iter().collect();
    coords.sort();
    for (cx, cz) in coords {
        let Some(c) = s.read_chunk(cx, cz) else { continue };
        let g = generator.generate_chunk(cx, cz, GenLevel::Surface);
        for (x, y) in c.biomes.iter().zip(g.biomes.iter()) {
            if x == y { bok += 1 } else { bbad += 1 }
        }
        // Top terrain block per column (ignores plants etc. placed by features).
        let top = |col: &mcap_core::ChunkColumn, x: usize, z: usize| -> i32 {
            let mut y = col.min_y + col.height as i32 - 1;
            while y >= col.min_y {
                let b = col.get(x, y, z);
                let n = block::base_name(b).trim_start_matches("minecraft:");
                if !block::is_air(b) && n != "snow" && !TERRAIN_SKIP.iter().any(|s| n.contains(s)) {
                    return y;
                }
                y -= 1;
            }
            y
        };
        for z in 0..16 {
            for x in 0..16 {
                if top(&c, x, z) == top(&g, x, z) { hok += 1 } else { hbad += 1 }
            }
        }
        let y0 = c.min_y.max(g.min_y);
        let y1 = (c.min_y + c.height as i32).min(g.min_y + g.height as i32);
        for y in y0..y1 {
            for z in 0..16 {
                for x in 0..16 {
                    let e = c.get(x, y, z);
                    let o = g.get(x, y, z);
                    if e == o {
                        ok += 1;
                        continue;
                    }
                    let en = block::name(e);
                    let pg = (en.starts_with("minecraft:water[") || en.starts_with("minecraft:lava[")) && !en.ends_with("level=0]")
                        || (block::is_air(e) && o == water0)
                        || (e == water0 && block::is_air(o))
                        || matches!(block::base_name(e), "minecraft:glow_lichen" | "minecraft:lantern" | "minecraft:obsidian" | "minecraft:cobblestone")
                        || (en == "minecraft:dirt" && block::name(o).starts_with("minecraft:grass_block"));
                    // Features placed into air by biome modifiers the bare pack cannot strip
                    // (non-terrain blocks only).
                    let terrain = [
                        "stone", "deepslate", "dirt", "grass_block", "coarse_dirt", "podzol", "mycelium", "sand", "red_sand", "sandstone",
                        "red_sandstone", "gravel", "clay", "mud", "calcite", "snow_block", "powder_snow", "ice", "packed_ice", "bedrock",
                        "water", "lava", "terracotta", "tuff", "granite", "copper_ore", "deepslate_iron_ore", "raw_copper_block",
                        "raw_iron_block", "netherrack", "end_stone", "cinnabar", "sulfur",
                    ];
                    let base = block::base_name(e).trim_start_matches("minecraft:");
                    let feature = block::is_air(o) && !terrain.contains(&base) && !base.ends_with("_terracotta");
                    if pg || feature {
                        post += 1;
                    } else {
                        bad += 1;
                        *pairs.entry((e, o)).or_default() += 1;
                        if shown < 15 {
                            shown += 1;
                            println!("  mismatch ({},{},{}) exp {} got {}", cx * 16 + x as i32, y, cz * 16 + z as i32, en, block::name(o));
                        }
                    }
                }
            }
        }
    }
    s.stop();
    println!("BIOMES: {bok}/{} match ({:.4}%)", bok + bbad, 100.0 * bok as f64 / (bok + bbad).max(1) as f64);
    println!("HEIGHTMAP columns: {hok}/{} match", hok + hbad);
    println!(
        "BLOCKS: {ok}/{} match ({:.5}%), excluding {post} post-generation/feature cells: {:.5}% of the rest",
        ok + bad + post,
        100.0 * ok as f64 / (ok + bad + post).max(1) as f64,
        100.0 * ok as f64 / (ok + bad).max(1) as f64
    );
    let mut pv: Vec<_> = pairs.into_iter().collect();
    pv.sort_by(|a, b| b.1.cmp(&a.1));
    for ((e, o), n) in pv.iter().take(20) {
        println!("  {n:8}  expected {}  got {}", block::name(*e), block::name(*o));
    }
}
