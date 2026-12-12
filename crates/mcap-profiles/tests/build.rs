//! End-to-end: synthetic game dir (mod jars, worlds, datapacks, fake vanilla jar) → mods,
//! worlds and the layered DataPack; plus the Modrinth SQLite reader.

use mcap_profiles::*;
use serde_json::{Value, json};
use std::io::Write;
use std::path::{Path, PathBuf};

fn tmp(name: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("mcap-profiles-test-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    d
}

fn zip_bytes(files: &[(&str, Vec<u8>)]) -> Vec<u8> {
    let mut w = zip::ZipWriter::new(std::io::Cursor::new(Vec::new()));
    let opt = zip::write::SimpleFileOptions::default().compression_method(zip::CompressionMethod::Stored);
    for (n, b) in files {
        w.start_file(*n, opt).unwrap();
        w.write_all(b).unwrap();
    }
    w.finish().unwrap().into_inner()
}

fn j(v: Value) -> Vec<u8> {
    serde_json::to_vec(&v).unwrap()
}

// --- tiny NBT writer ---
enum N {
    L(i64),
    I(i32),
    S(&'static str),
    StrList(Vec<&'static str>),
    C(Vec<(&'static str, N)>),
}
fn nbt_payload(out: &mut Vec<u8>, n: &N) {
    let s = |out: &mut Vec<u8>, t: &str| {
        out.extend((t.len() as u16).to_be_bytes());
        out.extend(t.as_bytes());
    };
    match n {
        N::L(v) => out.extend(v.to_be_bytes()),
        N::I(v) => out.extend(v.to_be_bytes()),
        N::S(t) => s(out, t),
        N::StrList(v) => {
            out.push(8);
            out.extend((v.len() as i32).to_be_bytes());
            for t in v {
                s(out, t);
            }
        }
        N::C(kv) => {
            for (k, v) in kv {
                out.push(match v {
                    N::L(_) => 4,
                    N::I(_) => 3,
                    N::S(_) => 8,
                    N::StrList(_) => 9,
                    N::C(_) => 10,
                });
                s(out, k);
                nbt_payload(out, v);
            }
            out.push(0);
        }
    }
}
fn write_nbt_gz(path: &Path, root: N) {
    let mut raw = vec![10u8, 0, 0];
    nbt_payload(&mut raw, &root);
    let mut gz = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
    gz.write_all(&raw).unwrap();
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, gz.finish().unwrap()).unwrap();
}

fn write(path: &Path, b: &[u8]) {
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, b).unwrap();
}

/// Builds the synthetic setup; returns (game dir, cache dir).
fn setup() -> (PathBuf, PathBuf) {
    let root = tmp("build");
    let game = root.join("game");
    let cache = root.join("cache");

    // Fake vanilla jar + cache index so vanilla_jar() resolves it offline.
    let vjar = root.join("vanilla-1.21.1.jar");
    write(
        &vjar,
        &zip_bytes(&[
            ("version.json", j(json!({"id":"1.21.1","world_version":3955,"pack_version":{"resource":34,"data":48}}))),
            ("data/minecraft/worldgen/biome/plains.json", j(json!({"v":"vanilla"}))),
            ("data/minecraft/worldgen/noise_settings/overworld.json", j(json!({"sea_level":63}))),
            ("data/minecraft/tags/worldgen/biome/is_overworld.json", j(json!({"values":["minecraft:plains"]}))),
            ("data/minecraft/recipe/ignored.json", j(json!({}))),
            ("data/minecraft/datapacks/bundle/pack.mcmeta", j(json!({"pack":{"pack_format":48}}))),
            ("data/minecraft/datapacks/bundle/data/minecraft/worldgen/biome/plains.json", j(json!({"v":"bundle"}))),
        ]),
    );
    let md = std::fs::metadata(&vjar).unwrap();
    let mtime = md.modified().unwrap().duration_since(std::time::UNIX_EPOCH).unwrap().as_millis() as i64;
    write(
        &cache.join("vanilla/index.json"),
        &j(json!({"entries":{"1.21.1":{"path":vjar,"size":md.len(),"mtime":mtime,"sha1":"fake"}}})),
    );

    // A Fabric mod with worldgen, a conditional file, a built-in pack with an overlay and a nested mod.
    let inner = zip_bytes(&[
        ("fabric.mod.json", j(json!({"schemaVersion":1,"id":"inner","version":"0.1","name":"Inner Lib"}))),
        ("data/inner/worldgen/structure/tower.json", j(json!({"type":"jigsaw"}))),
    ]);
    write(
        &game.join("mods/worldmod-1.0.jar"),
        &zip_bytes(&[
            (
                "fabric.mod.json",
                j(json!({"schemaVersion":1,"id":"worldmod","version":"1.0","name":"World Mod","environment":"*","jars":[{"file":"META-INF/jars/inner.jar"}]})),
            ),
            ("data/worldmod/worldgen/biome/red.json", j(json!({"v":"red"}))),
            ("data/minecraft/tags/worldgen/biome/is_overworld.json", j(json!({"values":["worldmod:red"]}))),
            (
                "data/worldmod/worldgen/biome/needs_missing.json",
                j(json!({"fabric:load_conditions":[{"condition":"fabric:all_mods_loaded","values":["missingmod"]}]})),
            ),
            (
                "data/worldmod/worldgen/biome/needs_inner.json",
                j(json!({"fabric:load_conditions":[{"condition":"fabric:all_mods_loaded","values":["inner"]}]})),
            ),
            ("data/worldmod/recipe/x.json", j(json!({}))),
            (
                "resourcepacks/worldmod/pack.mcmeta",
                j(json!({"pack":{"pack_format":48},"overlays":{"entries":[{"directory":"ov_new","formats":[49,999]},{"directory":"ov_ok","formats":[1,999]}]}})),
            ),
            ("resourcepacks/worldmod/data/worldmod/worldgen/noise/n.json", j(json!({"v":"base"}))),
            ("resourcepacks/worldmod/ov_ok/data/worldmod/worldgen/noise/n.json", j(json!({"v":"overlay"}))),
            ("resourcepacks/worldmod/ov_new/data/worldmod/worldgen/noise/n.json", j(json!({"v":"too new"}))),
            ("resourcepacks/optional/pack.mcmeta", j(json!({"pack":{"pack_format":48}}))),
            ("resourcepacks/optional/data/worldmod/worldgen/biome/opt.json", j(json!({}))),
            ("META-INF/jars/inner.jar", inner),
        ]),
    );
    write(
        &game.join("mods/oldmod.jar.disabled"),
        &zip_bytes(&[
            ("fabric.mod.json", j(json!({"id":"oldmod","version":"2"}))),
            ("data/oldmod/worldgen/biome/x.json", j(json!({}))),
        ]),
    );
    write(&game.join("mods/client-only.jar"), &zip_bytes(&[("fabric.mod.json", j(json!({"id":"zoom","environment":"client"})))]));

    // Profile-wide datapack folder.
    write(&game.join("datapacks/global_pack/pack.mcmeta"), &j(json!({"pack":{"pack_format":48}})));
    write(&game.join("datapacks/global_pack/data/gp/worldgen/biome/g.json"), &j(json!({})));

    // 1.21-style world.
    let w1 = game.join("saves/World1");
    write_nbt_gz(
        &w1.join("level.dat"),
        N::C(vec![(
            "Data",
            N::C(vec![
                ("LevelName", N::S("World One")),
                ("LastPlayed", N::L(1_700_000_000_000)),
                ("DataVersion", N::I(3955)),
                ("WorldGenSettings", N::C(vec![("seed", N::L(-42))])),
                ("DataPacks", N::C(vec![("Enabled", N::StrList(vec!["vanilla", "bundle", "worldmod", "worldmod:worldmod", "file/wp", "runtime:gen"])), ("Disabled", N::StrList(vec![]))])),
                ("Version", N::C(vec![("Name", N::S("1.21.1")), ("Id", N::I(3955))])),
            ]),
        )]),
    );
    write(&w1.join("datapacks/wp/pack.mcmeta"), &j(json!({"pack":{"pack_format":48}})));
    write(&w1.join("datapacks/wp/data/minecraft/worldgen/biome/plains.json"), &j(json!({"v":"world"})));
    write(&w1.join("datapacks/wp/data/minecraft/tags/worldgen/biome/is_overworld.json"), &j(json!({"values":["wp:x"]})));

    // 26.x-style world: seed in data/minecraft/world_gen_settings.dat.
    let w2 = game.join("saves/New World");
    write_nbt_gz(
        &w2.join("level.dat"),
        N::C(vec![("Data", N::C(vec![("LevelName", N::S("")), ("LastPlayed", N::L(1_600_000_000_000)), ("DataVersion", N::I(5023))]))]),
    );
    write_nbt_gz(&w2.join("data/minecraft/world_gen_settings.dat"), N::C(vec![("DataVersion", N::I(5023)), ("data", N::C(vec![("seed", N::L(5550896881947161609))]))]));
    (game, cache)
}

fn profile(game: &Path) -> Profile {
    let stub = ProfileStub {
        id: "test".into(),
        name: "Test".into(),
        launcher: Launcher::Prism,
        game_dir: game.to_path_buf(),
        mc_version: "1.21.1".into(),
        loader: Loader::Fabric,
        loader_version: Some("0.16.5".into()),
        icon: None,
        last_played: None,
    };
    complete_profiles(vec![stub], &ModCache::memory(), &DiscoverOptions::default()).pop().unwrap()
}

fn biome(dp: &DataPack, id: &str) -> Option<String> {
    dp.get("worldgen/biome", id).and_then(|v| v.get("v").and_then(Value::as_str).map(str::to_string))
}

#[test]
fn mods_worlds_and_datapacks() {
    let (game, cache) = setup();
    let p = profile(&game);

    // Mods
    let wm = p.mods.iter().find(|m| m.id == "worldmod").unwrap();
    assert!(wm.enabled && wm.affects_worldgen && wm.nested.is_none());
    assert_eq!((wm.name.as_str(), wm.version.as_str(), wm.side), ("World Mod", "1.0", Side::Both));
    assert_eq!(wm.worldgen.biomes, 3);
    assert!(wm.provides.contains(&"inner".to_string()));
    assert!(wm.builtin_packs.iter().any(|b| b.dir == "resourcepacks/worldmod" && b.worldgen.noises == 1));
    let old = p.mods.iter().find(|m| m.id == "oldmod").unwrap();
    assert!(!old.enabled);
    let zoom = p.mods.iter().find(|m| m.id == "zoom").unwrap();
    assert_eq!(zoom.side, Side::Client);
    assert!(!zoom.affects_worldgen);
    let inner = p.mods.iter().find(|m| m.id == "inner").unwrap();
    assert_eq!(inner.nested.as_deref(), Some("META-INF/jars/inner.jar"));
    assert_eq!(inner.worldgen.structures, 1);

    // Worlds & seeds (newest first)
    assert_eq!(p.worlds.len(), 2);
    assert_eq!(p.worlds[0].name, "World One");
    assert_eq!(p.worlds[0].seed, Some(-42));
    assert_eq!(p.worlds[0].datapacks.len(), 1);
    assert_eq!(p.worlds[1].name, "New World"); // empty LevelName → folder name
    assert_eq!(p.worlds[1].seed, Some(5550896881947161609));
    assert_eq!(list_seeds(&p), vec![("World One".to_string(), -42), ("New World".to_string(), 5550896881947161609)]);
    assert_eq!(p.datapacks.len(), 1);

    // Profile-default datapack.
    let (dp, rep) = build_datapack_report(&p, None, &cache).unwrap();
    assert_eq!(dp.version().unwrap().id, "1.21.1");
    assert_eq!(biome(&dp, "minecraft:plains").as_deref(), Some("vanilla"));
    assert!(dp.get("worldgen/biome", "worldmod:red").is_some());
    assert!(dp.get("worldgen/biome", "worldmod:needs_missing").is_none());
    assert!(dp.get("worldgen/biome", "worldmod:needs_inner").is_some());
    assert!(dp.get("worldgen/structure", "inner:tower").is_some());
    assert!(dp.get("worldgen/biome", "oldmod:x").is_none());
    assert!(dp.get("worldgen/biome", "gp:g").is_some());
    assert!(dp.get("worldgen/biome", "worldmod:opt").is_none(), "optional built-in packs are off by default");
    assert_eq!(dp.get("worldgen/noise", "worldmod:n").unwrap()["v"], "overlay");
    assert!(dp.raw("data/minecraft/recipe/ignored.json").is_none());
    assert_eq!(dp.tag("worldgen/biome", "minecraft:is_overworld"), vec!["minecraft:plains", "worldmod:red"]);
    assert_eq!(rep.skipped_by_condition, vec!["data/worldmod/worldgen/biome/needs_missing.json".to_string()]);
    assert!(rep.overlays.iter().any(|o| o.ends_with("#ov_ok")) && !rep.overlays.iter().any(|o| o.ends_with("#ov_new")));

    // World-specific: level.dat pack order, feature pack, world datapack, unresolved runtime pack.
    let w = &p.worlds[0];
    let (dp, rep) = build_datapack_report(&p, Some(w), &cache).unwrap();
    assert_eq!(biome(&dp, "minecraft:plains").as_deref(), Some("world"));
    assert_eq!(dp.tag("worldgen/biome", "minecraft:is_overworld"), vec!["minecraft:plains", "worldmod:red", "wp:x"]);
    assert!(dp.layers.iter().any(|l| l.starts_with("vanilla feature pack bundle")));
    assert!(dp.get("worldgen/structure", "inner:tower").is_some());
    assert_eq!(rep.unresolved, vec!["runtime:gen".to_string()]);
    assert!(rep.auto_added.iter().any(|a| a == "mod inner"));
    assert!(rep.auto_added.iter().any(|a| a == "global global_pack"));
    assert_eq!(dp.dialect(), mcap_core::Dialect::V1_21);

    let _ = std::fs::remove_dir_all(game.parent().unwrap());
}

#[test]
fn modrinth_sqlite() {
    let root = tmp("modrinth");
    let c = rusqlite_conn(&root.join("app.db"));
    drop(c);
    std::fs::create_dir_all(root.join("profiles/My Pack/mods")).unwrap();
    let v = modrinth::discover_root(&root);
    assert_eq!(v.len(), 1);
    let p = &v[0];
    assert_eq!(p.id, "modrinth:local:abc");
    assert_eq!(p.name, "My Pack");
    assert_eq!((p.mc_version.as_str(), p.loader, p.loader_version.as_deref()), ("1.21.1", Loader::NeoForge, Some("21.1.268")));
    assert_eq!(p.last_played, Some(1_796_417_598_000));
    assert_eq!(p.game_dir, root.join("profiles").join("My Pack"));
    let _ = std::fs::remove_dir_all(&root);
}

fn rusqlite_conn(path: &Path) -> rusqlite::Connection {
    let c = rusqlite::Connection::open(path).unwrap();
    c.execute_batch(
        "CREATE TABLE settings (id INTEGER, custom_dir TEXT NULL);
         INSERT INTO settings VALUES (0, NULL);
         CREATE TABLE instances (id TEXT, path TEXT, applied_content_set_id TEXT, name TEXT, icon_path TEXT, last_played INTEGER, modified INTEGER);
         CREATE TABLE instance_content_sets (id TEXT, instance_id TEXT, game_version TEXT, loader TEXT, loader_version TEXT, modified INTEGER);
         INSERT INTO instances VALUES ('local:abc', 'My Pack', 'cs:2', 'My Pack', NULL, 1796417598, 0);
         INSERT INTO instance_content_sets VALUES ('cs:1', 'local:abc', '1.20.1', 'forge', '47.0.0', 5);
         INSERT INTO instance_content_sets VALUES ('cs:2', 'local:abc', '1.21.1', 'neoforge', '21.1.268', 1);",
    )
    .unwrap();
    c
}
