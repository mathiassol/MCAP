//! Locate the nearest chunk of interesting biomes (for picking reference areas).
//! Usage: find_biomes <jar> <seed> [radius_chunks] [qy]
use mcap_core::{BiomeId, DataPack, biome};
use std::path::Path;

fn main() -> anyhow::Result<()> {
    let a: Vec<String> = std::env::args().collect();
    let seed: i64 = mcap_core::parse_seed(&a[2]).unwrap();
    let r: i32 = a.get(3).map(|s| s.parse().unwrap()).unwrap_or(256);
    let qy: Option<i32> = a.get(4).map(|s| s.parse().unwrap());
    let mut pack = DataPack::new();
    pack.add_zip(Path::new(&a[1]))?;
    let g = mcap_worldgen::v1_21::create(std::sync::Arc::new(pack), seed, "minecraft:overworld")?;
    let w = (2 * r + 1) as usize;
    let mut out = vec![BiomeId::default(); w * w];
    // one sample per chunk (quart 2,2 of the chunk)
    g.biomes_2d(-r * 4 + 2, -r * 4 + 2, w, w, 4, qy, &mut out);
    let mut best: std::collections::BTreeMap<String, (i64, i32, i32, usize)> = Default::default();
    for j in 0..w {
        for i in 0..w {
            let b = out[j * w + i];
            let (cx, cz) = (i as i32 - r, j as i32 - r);
            let d = (cx as i64).pow(2) + (cz as i64).pow(2);
            let e = best.entry(biome::name(b).to_string()).or_insert((i64::MAX, 0, 0, 0));
            e.3 += 1;
            if d < e.0 {
                *e = (d, cx, cz, e.3);
            }
        }
    }
    for (b, (_, cx, cz, n)) in best {
        println!("{b:40} nearest chunk {cx:5},{cz:5}  ({n} chunks)");
    }
    Ok(())
}
