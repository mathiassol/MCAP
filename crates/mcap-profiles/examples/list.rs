//! List every discovered launcher profile.
//!
//! `cargo run -p mcap-profiles --example list [-- --build] [--verbose]`
//! `--build` also assembles the worldgen DataPack per profile (and per profile's newest world).

use mcap_profiles::{DiscoverOptions, build_datapack_report, default_cache_dir, discover_with, list_seeds};
use std::time::Instant;

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let build = args.iter().any(|a| a == "--build");
    let verbose = args.iter().any(|a| a == "--verbose");

    let t = Instant::now();
    let profiles = discover_with(&DiscoverOptions::default());
    let first = t.elapsed();
    let t = Instant::now();
    let again = discover_with(&DiscoverOptions::default());
    let warm = t.elapsed();
    assert_eq!(profiles.len(), again.len());

    for p in &profiles {
        let enabled = p.mods.iter().filter(|m| m.enabled && m.nested.is_none()).count();
        let disabled = p.mods.iter().filter(|m| !m.enabled && m.nested.is_none()).count();
        let nested = p.mods.iter().filter(|m| m.nested.is_some()).count();
        println!(
            "\n== {} [{}] {} {}{}  ({})",
            p.name,
            p.launcher.name(),
            p.mc_version,
            p.loader.name(),
            p.loader_version.as_deref().map(|v| format!(" {v}")).unwrap_or_default(),
            p.id
        );
        println!("   dir: {}", p.game_dir.display());
        println!(
            "   mods: {enabled} enabled, {disabled} disabled, {nested} nested-with-worldgen; global datapacks: {}",
            p.datapacks.len()
        );
        let wg: Vec<_> = p.worldgen_mods().collect();
        println!("   worldgen mods ({}):", wg.len());
        for m in &wg {
            let mut desc = m.worldgen.describe();
            for bp in m.builtin_packs.iter().filter(|bp| !bp.worldgen.is_empty()) {
                desc.push_str(&format!(" | pack {}: {}", bp.dir, bp.worldgen.describe()));
            }
            let nested = m.nested.as_deref().map(|n| format!(" (in {})", n)).unwrap_or_default();
            if verbose || wg.len() <= 40 {
                println!("     - {} {} [{}]{}: {}", m.id, m.version, format!("{:?}", m.side), nested, desc);
            }
        }
        for w in &p.worlds {
            println!(
                "   world '{}' seed={} version={} packs={} ({})",
                w.name,
                w.seed.map(|s| s.to_string()).unwrap_or("?".into()),
                w.version_name.as_deref().unwrap_or("?"),
                w.enabled_packs.len(),
                w.dir.file_name().unwrap_or_default().to_string_lossy()
            );
        }
        let _ = list_seeds(p);
    }
    println!("\n{} profiles; discover(): first {:?}, warm {:?}", profiles.len(), first, warm);

    if build {
        let cache = default_cache_dir();
        for p in &profiles {
            let targets: Vec<Option<&mcap_profiles::WorldInfo>> = std::iter::once(None).chain(p.worlds.first().map(Some)).collect();
            for w in targets {
                let t = Instant::now();
                match build_datapack_report(p, w, &cache) {
                    Ok((dp, r)) => {
                        println!(
                            "\n## {} / {}: {} files, {} layers, dialect {:?}, version {:?} in {:?}",
                            p.name,
                            w.map(|w| w.name.as_str()).unwrap_or("<profile default>"),
                            dp.file_count(),
                            dp.layers.len(),
                            dp.dialect(),
                            dp.version().map(|v| (&v.id, v.data_version)),
                            t.elapsed()
                        );
                        let show = if verbose { dp.layers.len() } else { 6 };
                        for l in dp.layers.iter().take(show) {
                            println!("   layer: {l}");
                        }
                        if dp.layers.len() > show {
                            println!("   … {} more layers, last: {}", dp.layers.len() - show, dp.layers.last().unwrap());
                        }
                        println!(
                            "   biomes {}, noise_settings {}, dimensions {}, biome modifiers {}",
                            dp.list("worldgen/biome").len(),
                            dp.list("worldgen/noise_settings").len(),
                            dp.list("dimension").len(),
                            dp.list("neoforge/biome_modifier").len()
                        );
                        if !r.overlays.is_empty() {
                            println!("   overlays: {:?}", r.overlays);
                        }
                        if !r.unresolved.is_empty() {
                            println!("   unresolved packs: {:?}", r.unresolved);
                        }
                        if !r.auto_added.is_empty() {
                            println!("   auto-added: {:?}", r.auto_added);
                        }
                        if !r.skipped_by_condition.is_empty() {
                            println!("   skipped by condition: {} files", r.skipped_by_condition.len());
                        }
                        if !r.unknown_conditions.is_empty() {
                            println!("   unknown conditions: {:?}", r.unknown_conditions);
                        }
                    }
                    Err(e) => println!("\n## {}: build failed: {e:#}", p.name),
                }
            }
        }
    }
}
