//! Inventory the worldgen type ids used by a profile's merged datapack.
//! Usage: scan_types [profile-name-substring]
use serde_json::Value;
use std::collections::BTreeMap;

fn walk(v: &Value, ctx: &str, out: &mut BTreeMap<String, usize>) {
    match v {
        Value::Object(o) => {
            if let Some(Value::String(t)) = o.get("type") {
                *out.entry(format!("{ctx}: {t}")).or_default() += 1;
            }
            for (k, x) in o {
                let c = match k.as_str() {
                    "surface_rule" => "surface",
                    "biome_source" => "biome_source",
                    "noise_router" => "density",
                    _ => ctx,
                };
                walk(x, c, out);
            }
        }
        Value::Array(a) => a.iter().for_each(|x| walk(x, ctx, out)),
        _ => {}
    }
}

fn main() {
    let want = std::env::args().nth(1).unwrap_or_else(|| "Create Infinity".into());
    let cache = std::env::temp_dir().join("mcap-profile-check");
    for p in mcap_profiles::discover() {
        if !p.name.contains(&want) {
            continue;
        }
        let (pack, rep) = mcap_profiles::build_datapack_report(&p, None, &cache).unwrap();
        println!("profile {} files={} overlays={:?}", p.name, pack.file_count(), rep.overlays);
        let mut out = BTreeMap::new();
        for (reg, ctx) in [
            ("worldgen/density_function", "density"),
            ("worldgen/noise_settings", "noise_settings"),
            ("dimension", "dimension"),
            ("worldgen/world_preset", "world_preset"),
            ("worldgen/multi_noise_biome_source_parameter_list", "param_list"),
            ("lithostitched/worldgen_modifier", "lithostitched_modifier"),
        ] {
            for id in pack.list(reg) {
                if let Some(v) = pack.get(reg, &id) {
                    walk(&v, ctx, &mut out);
                }
            }
        }
        for (k, n) in out {
            if !k.contains(": minecraft:") || k.starts_with("dimension") || k.starts_with("world_preset") || k.starts_with("lithostitched") {
                println!("  {n:5}  {k}");
            }
        }
        if let Some(b) = pack.raw("mcap/config/tectonic.json") {
            println!("tectonic config: {} bytes", b.len());
        }
        break;
    }
}
