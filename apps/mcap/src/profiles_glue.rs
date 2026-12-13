//! Launcher profiles → selectable world targets.

use crate::app::Target;
use mcap_profiles::{Loader, Profile};
use std::sync::Arc;

pub fn cache_dir() -> std::path::PathBuf {
    let base = std::env::var_os("LOCALAPPDATA").map(std::path::PathBuf::from).unwrap_or_else(std::env::temp_dir);
    base.join("MCAP").join("cache")
}

pub fn discover_targets() -> Vec<Target> {
    let mut profiles = mcap_profiles::discover();
    // Most recently played first.
    profiles.sort_by(|a, b| b.last_played.unwrap_or(0).cmp(&a.last_played.unwrap_or(0)));
    let mut out: Vec<Target> = profiles.into_iter().map(|p| target_for(Arc::new(p))).collect();
    // Plain vanilla targets are always available (client jar is fetched from Mojang if needed).
    for v in ["1.21.1"] {
        if !out.iter().any(|t| t.mc_version == v && t.profile.as_ref().is_some_and(|p| p.loader == Loader::Vanilla && p.mods.is_empty())) {
            out.push(Target {
                id: format!("vanilla:{v}"),
                name: format!("Vanilla {v}"),
                detail: "Minecraft · no mods".into(),
                mc_version: v.into(),
                profile: None,
                worlds: vec![],
                rev: 0,
            });
        }
    }
    out
}

fn target_for(p: Arc<Profile>) -> Target {
    let enabled = p.mods.iter().filter(|m| m.enabled).count();
    let wg = p.mods.iter().filter(|m| m.enabled && m.affects_worldgen).count();
    let loader = match p.loader {
        Loader::Vanilla => String::new(),
        l => format!(" · {}", l.name()),
    };
    let mods = if enabled > 0 {
        if wg > 0 { format!(" · {enabled} mods ({wg} worldgen)") } else { format!(" · {enabled} mods") }
    } else {
        String::new()
    };
    let worlds = p.worlds.iter().filter_map(|w| w.seed.map(|s| (w.name.clone(), s))).collect();
    Target {
        id: p.id.clone(),
        name: p.name.clone(),
        detail: format!("{}{loader}{mods}", p.mc_version),
        mc_version: p.mc_version.clone(),
        worlds,
        profile: Some(p),
        rev: 0,
    }
}

pub fn tester_target(t: &crate::tester::Tester) -> Target {
    let p = Arc::new(t.profile());
    let mods = p.mods.iter().filter(|m| m.enabled).count();
    let loader = if t.meta.loader == "vanilla" { String::new() } else { format!(" · {}", t.meta.loader) };
    Target {
        id: t.id(),
        name: t.meta.name.clone(),
        detail: format!("{}{loader} · {mods} mods", t.meta.mc_version),
        mc_version: t.meta.mc_version.clone(),
        worlds: vec![],
        profile: Some(p),
        rev: t.meta.revision,
    }
}
