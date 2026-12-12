//! Launcher readers against small fixture files (`tests/fixtures`).

use mcap_profiles::*;
use std::path::{Path, PathBuf};

fn fx(p: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests").join("fixtures").join(p)
}

fn by_name<'a>(v: &'a [ProfileStub], n: &str) -> &'a ProfileStub {
    v.iter().find(|p| p.name == n).unwrap_or_else(|| panic!("no profile {n}: {:?}", v.iter().map(|p| &p.name).collect::<Vec<_>>()))
}

#[test]
fn vanilla_launcher_profiles() {
    let root = fx("vanilla/.minecraft");
    let v = vanilla_launcher::discover_root(&root);
    assert_eq!(v.len(), 3);
    let latest = by_name(&v, "Latest release");
    assert_eq!(latest.mc_version, "1.21.4"); // resolved from local versions/ by releaseTime
    assert_eq!(latest.loader, Loader::Vanilla);
    assert_eq!(latest.game_dir, root);
    assert_eq!(latest.last_played, Some(1714557600000));
    let fab = by_name(&v, "Fabric 1.21.1");
    assert_eq!((fab.mc_version.as_str(), fab.loader, fab.loader_version.as_deref()), ("1.21.1", Loader::Fabric, Some("0.16.5")));
    assert_eq!(fab.game_dir, PathBuf::from("C:\\Games\\fabric"));
    assert!(fab.icon.is_none());
    let forge = by_name(&v, "Forge");
    assert_eq!((forge.mc_version.as_str(), forge.loader, forge.loader_version.as_deref()), ("1.21.1", Loader::Forge, Some("52.0.20")));
    assert!(v.iter().all(|p| p.launcher == Launcher::Vanilla && p.id.starts_with("vanilla:")));
}

#[test]
fn curseforge_instances() {
    let v = curseforge::discover_root(&fx("curseforge/Instances"));
    assert_eq!(v.len(), 1);
    let p = &v[0];
    assert_eq!(p.name, "All the Mods 10");
    assert_eq!(p.id, "curseforge:7f1c-guid");
    assert_eq!((p.mc_version.as_str(), p.loader, p.loader_version.as_deref()), ("1.21.1", Loader::NeoForge, Some("21.1.172")));
    assert_eq!(p.last_played, Some(1723752000000));
    assert!(p.game_dir.ends_with("All the Mods 10"));

    let fab = serde_json::json!({"name": "fabric-0.16.5-1.21.1", "type": 4});
    assert_eq!(curseforge::parse_base_loader(&fab), (Loader::Fabric, Some("0.16.5".into())));
    let forge = serde_json::json!({"name": "forge-47.2.0", "forgeVersion": "47.2.0", "type": 1});
    assert_eq!(curseforge::parse_base_loader(&forge), (Loader::Forge, Some("47.2.0".into())));
}

#[test]
fn prism_instances() {
    let root = fx("prism");
    let v = prism::discover_root(&root, Launcher::Prism);
    assert_eq!(v.len(), 2);
    let fo = by_name(&v, "Fabulously Optimized");
    assert_eq!((fo.mc_version.as_str(), fo.loader, fo.loader_version.as_deref()), ("1.21.1", Loader::Fabric, Some("0.16.5")));
    assert!(fo.game_dir.ends_with(".minecraft"));
    assert_eq!(fo.last_played, Some(1718000000000));
    assert_eq!(fo.icon.as_deref(), Some(root.join("icons").join("fo.png").as_path()));
    let neo = by_name(&v, "NeoPack");
    assert_eq!((neo.mc_version.as_str(), neo.loader, neo.loader_version.as_deref()), ("1.21.1", Loader::NeoForge, Some("21.1.268")));
    assert!(neo.game_dir.ends_with("minecraft"));
    assert!(neo.icon.is_none());
}

#[test]
fn atlauncher_instances() {
    let v = atlauncher::discover_root(&fx("atlauncher"));
    assert_eq!(v.len(), 1);
    let p = &v[0];
    assert_eq!(p.name, "NeoForge Test");
    assert_eq!((p.mc_version.as_str(), p.loader, p.loader_version.as_deref()), ("1.21.1", Loader::NeoForge, Some("21.1.268")));
    assert_eq!(p.last_played, Some(1725177600000));
}

#[test]
fn gdlauncher_instances() {
    let c = gdlauncher::discover_root(&fx("gdlauncher/carbon"));
    assert_eq!(c.len(), 1);
    assert_eq!((c[0].name.as_str(), c[0].mc_version.as_str(), c[0].loader), ("Carbon Quilt", "1.20.1", Loader::Quilt));
    assert!(c[0].game_dir.ends_with("instance"));
    let o = gdlauncher::discover_root(&fx("gdlauncher/classic"));
    assert_eq!(o.len(), 1);
    assert_eq!((o[0].name.as_str(), o[0].mc_version.as_str(), o[0].loader), ("Old Pack", "1.16.5", Loader::Forge));
    assert_eq!(o[0].last_played, Some(1600000000000));
}
