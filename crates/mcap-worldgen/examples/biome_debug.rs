//! Debug the zoomed biome at a block position: zoom target, climate, nearest RTree leaves.
//! Usage: biome_debug <jar> <seed> x y z [region-dir]
use mcap_core::{DataPack, biome};
use mcap_worldgen::v1_21::{BiomeSource, Generator, eval::Scratch, surface};
use std::path::Path;

fn main() -> anyhow::Result<()> {
    let a: Vec<String> = std::env::args().collect();
    let seed: i64 = a[2].parse()?;
    let (x, y, z): (i32, i32, i32) = (a[3].parse()?, a[4].parse()?, a[5].parse()?);
    let mut pack = DataPack::new();
    pack.add_zip(Path::new(&a[1]))?;
    let g = Generator::new(&pack, seed, "minecraft:overworld")?;
    let mut s = Scratch::new(&g.g);
    let zs = surface::obfuscate_seed(seed);
    let (qx, qy, qz) = surface::zoom(zs, x, y, z);
    println!("zoom ({x},{y},{z}) -> quart ({qx},{qy},{qz}) chunk ({},{})", qx >> 2, qz >> 2);
    for dqx in -1..=1 {
        for dqz in -1..=1 {
            let (bx, bz) = (qx + dqx, qz + dqz);
            let c = g.climate(bx, qy, bz, &mut s);
            let BiomeSource::MultiNoise(t) = &g.biomes else { return Ok(()) };
            // two best distinct leaves
            let tt = [c[0], c[1], c[2], c[3], c[4], c[5], 0];
            let mut ds: Vec<(i64, String)> = t
                .points
                .iter()
                .zip(t.values.iter())
                .map(|(p, b)| {
                    let sp = p.space();
                    let d: i64 = (0..7).map(|i| sp[i].dist(tt[i]).pow(2)).sum();
                    (d, biome::name(*b).to_string())
                })
                .collect();
            ds.sort();
            ds.dedup_by(|a, b| a.1 == b.1);
            let (b, _) = t.search(c, None);
            println!(
                "  q({bx},{qy},{bz}) tree={} best: {} d={} | 2nd {} d={}",
                biome::name(b),
                ds[0].1,
                ds[0].0,
                ds[1].1,
                ds[1].0
            );
        }
    }
    if let Some(r) = a.get(6) {
        let (cx, cz) = (qx >> 2, qz >> 2);
        let reg = mcap_anvil::Region::open(&Path::new(r).join(format!("r.{}.{}.mca", cx >> 5, cz >> 5)))?;
        match reg.read_chunk((cx & 31) as u32, (cz & 31) as u32)? {
            Some((c, st)) => println!(
                "reference chunk ({cx},{cz}) status {st}: biome at quart = {}",
                biome::name(c.biome_at_quart((qx & 3) as usize, qy, (qz & 3) as usize))
            ),
            None => println!("reference chunk ({cx},{cz}) not stored"),
        }
    }
    Ok(())
}
