//! Single-threaded timing of the v1_21 generator.
//! Usage: bench <jar> <seed> [chunks] [reps]
use mcap_core::{BiomeId, DataPack, GenLevel};
use std::path::Path;
use std::time::Instant;

fn best<F: FnMut()>(reps: usize, mut f: F) -> f64 {
    let mut b = f64::MAX;
    for _ in 0..reps {
        let t = Instant::now();
        f();
        b = b.min(t.elapsed().as_secs_f64());
    }
    b
}

fn main() -> anyhow::Result<()> {
    let a: Vec<String> = std::env::args().collect();
    let seed: i64 = a[2].parse()?;
    let n: i32 = a.get(3).map(|s| s.parse().unwrap()).unwrap_or(64);
    let reps: usize = a.get(4).map(|s| s.parse().unwrap()).unwrap_or(5);
    let mut pack = DataPack::new();
    pack.add_zip(Path::new(&a[1]))?;
    let pack = std::sync::Arc::new(pack);
    let t = Instant::now();
    let g = mcap_worldgen::v1_21::Generator::new(&pack, seed, "minecraft:overworld")?;
    println!("create: {:.1} ms", t.elapsed().as_secs_f64() * 1e3);
    use mcap_worldgen::WorldGenerator;

    let mut s = mcap_worldgen::v1_21::eval::Scratch::new(&g.g);
    let mut acc = 0i64;
    let dt = best(reps, || {
        for i in 0..10000 {
            let c = g.climate(i * 7, 16, i * 3, &mut s);
            acc += c[0];
        }
    });
    println!("climate sample: {:.3} us", dt * 1e6 / 10000.0);
    if let mcap_worldgen::v1_21::BiomeSource::MultiNoise(tr) = &g.biomes {
        let targets: Vec<[i64; 6]> = (0..2000).map(|i| g.climate(i * 7, 16, i * 3, &mut s)).collect();
        let dt = best(reps, || {
            for t in &targets {
                acc += tr.search(*t, None).1 as i64;
            }
        });
        println!("rtree cold search: {:.3} us", dt * 1e6 / 2000.0);
        let leaves: Vec<usize> = targets.iter().map(|t| tr.search(*t, None).1).collect();
        let mut ties = 0;
        let dt = best(reps, || {
            ties = 0;
            for (t, l) in targets.iter().zip(&leaves) {
                ties += tr.has_tie(*t, *l) as usize;
            }
        });
        println!("rtree has_tie: {:.3} us ({ties} ties / 2000)", dt * 1e6 / 2000.0);
        // grid neighbours (like biomes_2d)
        let grid: Vec<[i64; 6]> = (0..4096).map(|i| g.climate(i % 64, 16, i / 64, &mut s)).collect();
        let mut hint = None;
        let dt = best(reps, || {
            for t in &grid {
                let (_, l) = tr.search(*t, hint);
                hint = Some(l);
            }
        });
        println!("rtree warm search on grid: {:.3} us", dt * 1e6 / 4096.0);
        let gl: Vec<usize> = grid.iter().map(|t| tr.search(*t, None).1).collect();
        let dt = best(reps, || {
            for (t, l) in grid.iter().zip(&gl) {
                acc += tr.has_tie(*t, *l) as i64;
            }
        });
        println!("rtree has_tie on grid: {:.3} us", dt * 1e6 / 4096.0);
        let dt = best(reps, || {
            for i in 0..4096 {
                acc += g.climate(i % 64, 16, i / 64, &mut s)[0];
            }
        });
        println!("climate on grid: {:.3} us", dt * 1e6 / 4096.0);
    }
    let dt = best(reps, || {
        for i in 0..10000 {
            acc += g.biome_at_quart(i * 7, 16, i * 3).0 as i64;
        }
    });
    println!("biome_at_quart: {:.3} us", dt * 1e6 / 10000.0);
    let mut out = vec![BiomeId::default(); 256 * 256];
    let dt = best(reps, || g.biomes_2d(0, 0, 256, 256, 1, Some(16), &mut out));
    println!("biomes_2d fixed y: {:.3} us/sample", dt * 1e6 / 65536.0);
    let dt = best(reps, || g.biomes_2d(1000, 0, 128, 128, 1, None, &mut out));
    println!("biomes_2d surface y: {:.3} us/sample", dt * 1e6 / 16384.0);
    let mut hs = vec![0f32; 128 * 128];
    let dt = best(reps, || g.approx_heights(0, 3000, 128, 128, 4, &mut hs));
    println!("approx_heights: {:.3} us/sample", dt * 1e6 / 16384.0);
    std::hint::black_box(acc);
    let dt = best(reps, || {
        for i in 0..200 {
            s.setup_chunk(&g.g, i * 16, 3200);
        }
    });
    println!("setup_chunk (flat caches): {:.3} ms/chunk", dt * 1e3 / 200.0);
    let side = (n as f64).sqrt().ceil() as i32;
    for level in [GenLevel::Biomes, GenLevel::Noise, GenLevel::Surface] {

        // fresh chunks every repetition (no reuse of cross-chunk caches between reps)
        let mut rep = 0;
        let dt = best(reps, || {
            rep += 1;
            for i in 0..n {
                let c = g.generate_chunk(i % side - side / 2 + rep * 1000, i / side - side / 2, level);
                std::hint::black_box(&c);
            }
        });
        let mut rep2 = 0;
        let dt1 = best(reps, || {
            rep2 += 1;
            for i in 0..n {
                // isolated chunks: no neighbour reuse at all
                let c = g.generate_chunk((i % side) * 3 + rep2 * 5000, (i / side) * 3 + 7000, level);
                std::hint::black_box(&c);
            }
        });
        println!("generate_chunk({level:?}): {:.3} ms/chunk in a contiguous batch, {:.3} ms/chunk isolated", dt * 1e3 / n as f64, dt1 * 1e3 / n as f64);
    }

    {
        // same chunks for each variant (caches warmed by an initial pass)
        let coords: Vec<(i32, i32)> = (0..n).map(|i| (i % side + 300, i / side + 300)).collect();
        for &(x, z) in &coords {
            g.generate_chunk(x, z, GenLevel::Noise);
        }
        let dn = best(reps, || coords.iter().for_each(|&(x, z)| { std::hint::black_box(g.generate_chunk(x, z, GenLevel::Noise)); }));
        let dh = best(reps, || coords.iter().for_each(|&(x, z)| { std::hint::black_box(g.chunk_heights(x, z)); }));
        let ds = best(reps, || coords.iter().for_each(|&(x, z)| { std::hint::black_box(g.generate_chunk(x, z, GenLevel::Surface)); }));
        println!("warm same chunks: noise {:.3} ms, chunk_heights {:.3} ms, surface {:.3} ms", dn * 1e3 / n as f64, dh * 1e3 / n as f64, ds * 1e3 / n as f64);
    }
    Ok(())
}
