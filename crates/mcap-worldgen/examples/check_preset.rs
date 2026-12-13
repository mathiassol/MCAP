//! Compare the ported multi-noise presets with vanilla's data generator report
//! (`java -DbundlerMainClass=net.minecraft.data.Main -jar server.jar --reports`).
//! Usage: check_preset <reports/biome_parameters/minecraft> [cherry(1/0)]
use mcap_worldgen::v1_21::climate::{Param, ParamPoint, quantize};
use mcap_worldgen::v1_21::overworld_biomes;
use serde_json::Value;

fn param(v: &Value) -> Param {
    match v {
        Value::Array(a) => Param { min: quantize(a[0].as_f64().unwrap() as f32), max: quantize(a[1].as_f64().unwrap() as f32) },
        _ => Param::point(v.as_f64().unwrap() as f32),
    }
}

fn load(path: &std::path::Path) -> Vec<(ParamPoint, String)> {
    let v: Value = serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap();
    v["biomes"]
        .as_array()
        .unwrap()
        .iter()
        .map(|e| {
            let p = &e["parameters"];
            let pp = ParamPoint {
                p: [
                    param(&p["temperature"]),
                    param(&p["humidity"]),
                    param(&p["continentalness"]),
                    param(&p["erosion"]),
                    param(&p["depth"]),
                    param(&p["weirdness"]),
                ],
                offset: quantize(p["offset"].as_f64().unwrap() as f32),
            };
            (pp, e["biome"].as_str().unwrap().to_string())
        })
        .collect()
}

fn main() {
    let a: Vec<String> = std::env::args().collect();
    let dir = std::path::Path::new(&a[1]);
    let cherry = a.get(2).map(|s| s == "1").unwrap_or(true);
    for (name, mine) in [
        ("overworld", overworld_biomes::overworld(overworld_biomes::Features { cherry_grove: cherry, pale_garden: false })),
        ("nether", overworld_biomes::nether()),
    ] {
        let theirs = load(&dir.join(format!("{name}.json")));
        let mut diff = 0;
        for (i, ((pa, ba), (pb, bb))) in mine.iter().zip(theirs.iter()).enumerate() {
            if pa != pb || ba != bb {
                if diff < 10 {
                    println!("{name}[{i}]: mine {ba} {pa:?}\n          vanilla {bb} {pb:?}");
                }
                diff += 1;
            }
        }
        println!("{name}: mine {} entries, vanilla {} entries, {} differences", mine.len(), theirs.len(), diff);
    }
}
