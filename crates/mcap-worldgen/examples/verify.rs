//! Compare native generation against a vanilla reference world.
//!
//! Usage: verify <jar|data-dir> <seed> <region-dir> [options]
//!   --dim <id>        dimension (default minecraft:overworld)
//!   --level noise|surface   block comparison stage (default surface)
//!   --limit <n>       max chunks
//!   --chunk cx,cz     only this chunk; prints mismatching positions
//!   --no-blocks       biomes only
//!   --serial          single-threaded
//!
//! Biomes are compared for every stored chunk; blocks only for chunks at `full` status (in a
//! "bare" reference world, full = exactly the noise + surface stages).

use mcap_core::{BlockId, ChunkColumn, DataPack, GenLevel, biome, block};
use rayon::prelude::*;
use std::collections::HashMap;
use std::path::Path;
use std::sync::Mutex;
use std::time::Instant;

fn main() -> anyhow::Result<()> {
    let args: Vec<String> = std::env::args().collect();
    if args.len() < 4 {
        eprintln!("usage: verify <jar|data-dir> <seed> <region-dir> [--dim id] [--level noise|surface] [--limit n] [--chunk cx,cz] [--no-blocks] [--serial]");
        std::process::exit(2);
    }
    let data = &args[1];
    let seed: i64 = mcap_core::parse_seed(&args[2]).unwrap_or(0);
    let region = Path::new(&args[3]);
    let mut dim = "minecraft:overworld".to_string();
    let mut level = GenLevel::Surface;
    let mut limit = usize::MAX;
    let mut only: Option<(i32, i32)> = None;
    let mut blocks = true;
    let mut serial = false;
    let mut show = false;
    let mut i = 4;
    while i < args.len() {
        match args[i].as_str() {
            "--dim" => {
                dim = args[i + 1].clone();
                i += 1;
            }
            "--level" => {
                level = if args[i + 1] == "noise" { GenLevel::Noise } else { GenLevel::Surface };
                i += 1;
            }
            "--limit" => {
                limit = args[i + 1].parse()?;
                i += 1;
            }
            "--chunk" => {
                let (a, b) = args[i + 1].split_once(',').unwrap();
                only = Some((a.parse()?, b.parse()?));
                i += 1;
            }
            "--no-blocks" => blocks = false,
            "--serial" => serial = true,
            "--show" => show = true,
            o => anyhow::bail!("unknown option {o}"),
        }
        i += 1;
    }

    let mut pack = DataPack::new();
    let p = Path::new(data);
    if p.is_dir() {
        pack.add_dir(p)?;
    } else {
        pack.add_zip(p)?;
    }
    let t0 = Instant::now();
    let generator = mcap_worldgen::v1_21::create(std::sync::Arc::new(pack), seed, &dim)?;
    println!("generator built in {:.1} ms", t0.elapsed().as_secs_f64() * 1e3);

    let mut chunks: Vec<(ChunkColumn, String)> = Vec::new();
    mcap_anvil::for_each_chunk(region, |c, s| {
        if let Some((x, z)) = only {
            if c.cx != x || c.cz != z {
                return;
            }
        }
        chunks.push((c, s));
    })?;
    chunks.sort_by_key(|(c, _)| (c.cx, c.cz));
    chunks.truncate(limit);
    println!("{} chunks in reference", chunks.len());

    // ---------------------------------------------------------------- biomes
    let t = Instant::now();
    let bstats = Mutex::new((0usize, 0usize, HashMap::<(String, String), usize>::new()));
    let check_biomes = |(c, status): &(ChunkColumn, String)| {
        if status.ends_with("empty") || status.ends_with("structure_starts") || status.ends_with("structure_references") {
            return;
        }
        let g = generator.generate_chunk(c.cx, c.cz, GenLevel::Biomes);
        let mut ok = 0;
        let mut bad = 0;
        let mut pairs = Vec::new();
        for (k, (&a, &b)) in c.biomes.iter().zip(g.biomes.iter()).enumerate() {
            if a == b {
                ok += 1;
            } else {
                bad += 1;
                pairs.push((biome::name(a).to_string(), biome::name(b).to_string()));
                if only.is_some() {
                    let qy = (k / 16) as i32 + (c.min_y >> 2);
                    println!("  biome mismatch q=({},{},{}) exp {} got {}", c.cx * 4 + (k % 4) as i32, qy, c.cz * 4 + ((k / 4) % 4) as i32, biome::name(a), biome::name(b));
                }
            }
        }
        let mut st = bstats.lock().unwrap();
        st.0 += ok;
        st.1 += bad;
        for p in pairs {
            *st.2.entry(p).or_default() += 1;
        }
    };
    if serial {
        chunks.iter().for_each(check_biomes);
    } else {
        chunks.par_iter().for_each(check_biomes);
    }
    let (ok, bad, pairs) = bstats.into_inner().unwrap();
    println!(
        "BIOMES: {} / {} match = {:.4}%  ({:.1} ms)",
        ok,
        ok + bad,
        100.0 * ok as f64 / (ok + bad).max(1) as f64,
        t.elapsed().as_secs_f64() * 1e3
    );
    let mut pv: Vec<_> = pairs.into_iter().collect();
    pv.sort_by(|a, b| b.1.cmp(&a.1));
    for ((a, b), n) in pv.iter().take(15) {
        println!("  {n:7}  expected {a}  got {b}");
    }
    // Point queries (biome_at_quart) must equal chunk-stored biomes too (tie replay).
    let t = Instant::now();
    let pq = std::sync::atomic::AtomicUsize::new(0);
    let pq_bad = std::sync::atomic::AtomicUsize::new(0);
    chunks.par_iter().for_each(|(c, status)| {
        if status.ends_with("empty") || status.contains("structure") {
            return;
        }
        for (k, &a) in c.biomes.iter().enumerate() {
            let (qx, qy, qz) = (c.cx * 4 + (k % 4) as i32, (k / 16) as i32 + (c.min_y >> 2), c.cz * 4 + ((k / 4) % 4) as i32);
            pq.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            if generator.biome_at_quart(qx, qy, qz) != a {
                pq_bad.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            }
        }
    });
    println!(
        "biome_at_quart point queries: {} mismatches of {} ({:.1} ms)",
        pq_bad.into_inner(),
        pq.into_inner(),
        t.elapsed().as_secs_f64() * 1e3
    );
    if !blocks {
        return Ok(());
    }

    // ---------------------------------------------------------------- blocks
    let full: Vec<&(ChunkColumn, String)> = chunks.iter().filter(|(_, s)| s == "minecraft:full").collect();
    println!("{} full chunks for block comparison", full.len());
    let stats = Mutex::new((0usize, 0usize, 0usize, HashMap::<(BlockId, BlockId), usize>::new(), 0f64));
    let height_bad = std::sync::atomic::AtomicUsize::new(0);
    let water0 = block::id("minecraft:water[level=0]");
    let cmp = |(c, _): &&(ChunkColumn, String)| {
        let t = Instant::now();
        let g = generator.generate_chunk(c.cx, c.cz, level);
        let dt = t.elapsed().as_secs_f64();
        if level == GenLevel::Surface {
            let h = generator.chunk_heights(c.cx, c.cz);
            let n = h.iter().zip(g.heightmap.iter()).filter(|(a, b)| a != b).count();
            height_bad.fetch_add(n, std::sync::atomic::Ordering::Relaxed);
        }
        let mut ok = 0usize;
        let mut bad = 0usize;
        let mut fluid = 0usize;
        let mut pairs: HashMap<(BlockId, BlockId), usize> = HashMap::new();
        let y0 = c.min_y.max(g.min_y);
        let y1 = (c.min_y + c.height as i32).min(g.min_y + g.height as i32);
        let mut shown = 0;
        for y in y0..y1 {
            for z in 0..16 {
                for x in 0..16 {
                    let a = c.get(x, y, z);
                    let b = g.get(x, y, z);
                    if a == b {
                        ok += 1;
                    } else {
                        // Fluid ticks after generation (flowing water/lava, water <-> air spreading).
                        let an = block::name(a);
                        let fl = (an.starts_with("minecraft:water[") || an.starts_with("minecraft:lava[")) && !an.ends_with("level=0]")
                            || (block::is_air(a) && b == water0)
                            // infinite source formed next to flowing water
                            || (a == water0 && block::is_air(b) && flowing_neighbour(c, x, y, z))
                            || an == "minecraft:obsidian"
                            || an == "minecraft:cobblestone"
                            // sheep eat grass (mobs spawn during generation)
                            || (an == "minecraft:dirt" && block::name(b).starts_with("minecraft:grass_block"));
                        if fl {
                            fluid += 1;
                        } else {
                            bad += 1;
                            *pairs.entry((a, b)).or_default() += 1;
                            if (only.is_some() || show) && shown < 40 {
                                shown += 1;
                                println!("  mismatch ({},{},{}) exp {} got {}", c.cx * 16 + x as i32, y, c.cz * 16 + z as i32, block::name(a), block::name(b));
                            }
                        }
                    }
                }
            }
        }
        let mut st = stats.lock().unwrap();
        st.0 += ok;
        st.1 += bad;
        st.2 += fluid;
        for (k, v) in pairs {
            *st.3.entry(k).or_default() += v;
        }
        st.4 += dt;
    };
    let t = Instant::now();
    if serial {
        full.iter().for_each(cmp);
    } else {
        full.par_iter().for_each(cmp);
    }
    let wall = t.elapsed().as_secs_f64();
    let (ok, bad, fluid, pairs, cpu) = stats.into_inner().unwrap();
    let total = ok + bad + fluid;
    println!(
        "BLOCKS ({:?}): {} / {} match = {:.5}%  (excluding {} post-generation diffs (fluid ticks, grazing): {:.5}% of non-fluid)",
        level,
        ok,
        total,
        100.0 * ok as f64 / total.max(1) as f64,
        fluid,
        100.0 * ok as f64 / (ok + bad).max(1) as f64
    );
    println!(
        "timing: {:.2} ms/chunk (per-thread), wall {:.1} ms for {} chunks",
        1e3 * cpu / full.len().max(1) as f64,
        wall * 1e3,
        full.len()
    );
    println!("chunk_heights vs generated surface heightmap: {} column mismatches", height_bad.into_inner());
    let mut pv: Vec<_> = pairs.into_iter().collect();
    pv.sort_by(|a, b| b.1.cmp(&a.1));
    for ((a, b), n) in pv.iter().take(25) {
        println!("  {n:8}  expected {}  got {}", block::name(*a), block::name(*b));
    }
    Ok(())
}

fn flowing_neighbour(c: &ChunkColumn, x: usize, y: i32, z: usize) -> bool {
    let mut n = vec![c.get(x, y + 1, z), c.get(x, y - 1, z)];
    if x > 0 {
        n.push(c.get(x - 1, y, z));
    }
    if x < 15 {
        n.push(c.get(x + 1, y, z));
    }
    if z > 0 {
        n.push(c.get(x, y, z - 1));
    }
    if z < 15 {
        n.push(c.get(x, y, z + 1));
    }
    n.iter().any(|b| {
        let s = block::name(*b);
        (s.starts_with("minecraft:water[") || s.starts_with("minecraft:lava[")) && !s.ends_with("level=0]")
    })
}