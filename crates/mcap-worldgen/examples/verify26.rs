//! Verify the native 26.x generator against real server output.
//!
//! ```text
//! cargo run --release -p mcap-worldgen --example verify26 -- [--jar PATH] [--seed N]
//!     [--bare DIR] [--full DIR] [--max N] [--dump CX,CZ]
//! ```
//! `--bare`: region dir of a world generated with the "bare" datapack (no carvers/features,
//! no structures) -> block + biome comparison of every full chunk.
//! `--full`: region dir of a normal world -> biome comparison only.

use mcap_anvil::nbt::Tag;
use mcap_anvil::Region;
use mcap_core::{biome, block, BiomeId, BlockId, DataPack, GenLevel};
use mcap_worldgen::v26::Gen26;
use mcap_worldgen::WorldGenerator;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Instant;

const DEF_JAR: &str = r"C:\Users\mathi\AppData\Roaming\ModrinthApp\meta\versions\26.4-0.20.1\26.4-0.20.1.jar";
const DEF_BARE: &str = r"C:\Users\mathi\orca\projects\MCAP\testdata\worlds\bare-26.4-12345\world\dimensions\minecraft\overworld\region";
const DEF_FULL: &str = r"C:\Users\mathi\orca\projects\MCAP\testdata\worlds\26.4-12345\world\dimensions\minecraft\overworld\region";

/// A decoded 26.x chunk: blocks + per-block biomes, section order.
struct RefChunk {
    cx: i32,
    cz: i32,
    status: String,
    min_y: i32,
    blocks: Vec<BlockId>,
    biomes: Vec<BiomeId>,
}

fn palette_entry(t: &Tag) -> String {
    match t {
        Tag::String(s) => s.clone(),
        Tag::Compound(_) => {
            if let Some(s) = t.get("").and_then(Tag::as_str) {
                return s.to_string();
            }
            let name = t.get("id").or_else(|| t.get("Name")).and_then(Tag::as_str).unwrap_or("minecraft:air");
            let props = t.get("properties").or_else(|| t.get("Properties")).and_then(Tag::as_compound);
            match props {
                Some(p) if !p.is_empty() => {
                    let kv: Vec<(&str, &str)> = p.iter().map(|(k, v)| (k.as_str(), v.as_str().unwrap_or(""))).collect();
                    block::state_string(name, &kv)
                }
                _ => name.to_string(),
            }
        }
        _ => "minecraft:air".into(),
    }
}

fn unpack(data: &[i64], pal: usize, count: usize) -> Vec<usize> {
    if pal <= 1 || data.is_empty() {
        return vec![0; count];
    }
    let mut bits = 1usize;
    while bits <= 32 {
        let per = 64 / bits;
        if count.div_ceil(per) == data.len() {
            break;
        }
        bits += 1;
    }
    let per = 64 / bits;
    let mask = (1u64 << bits) - 1;
    (0..count).map(|i| ((data[i / per] as u64 >> ((i % per) * bits)) & mask) as usize).collect()
}

fn decode(root: &Tag) -> Option<RefChunk> {
    let cx = root.get("xPos")?.as_i64()? as i32;
    let cz = root.get("zPos")?.as_i64()? as i32;
    let status = root.get("status").or_else(|| root.get("Status")).and_then(Tag::as_str).unwrap_or("").to_string();
    let sections = root.get("sections")?.as_list()?;
    let mut ys: Vec<i32> = sections
        .iter()
        .filter(|s| s.get("block_states").is_some())
        .filter_map(|s| s.get("Y").and_then(Tag::as_i64).map(|y| y as i32))
        .collect();
    ys.sort();
    let min_sy = *ys.first()?;
    let max_sy = *ys.last()?;
    let n = ((max_sy - min_sy + 1) * 4096) as usize;
    let mut blocks = vec![block::AIR; n];
    let mut biomes = vec![biome::UNKNOWN; n];
    for s in sections {
        let Some(sy) = s.get("Y").and_then(Tag::as_i64) else { continue };
        let sy = sy as i32;
        if sy < min_sy || sy > max_sy {
            continue;
        }
        let base = ((sy - min_sy) * 4096) as usize;
        if let Some(bs) = s.get("block_states") {
            let pal: Vec<BlockId> = bs.get("palette").and_then(Tag::as_list).unwrap_or(&[]).iter().map(|e| block::id(&palette_entry(e))).collect();
            let data = bs.get("data").and_then(Tag::as_longs).unwrap_or(&[]);
            for (i, p) in unpack(data, pal.len(), 4096).into_iter().enumerate() {
                blocks[base + i] = pal.get(p).copied().unwrap_or(block::AIR);
            }
        }
        if let Some(bi) = s.get("biomes") {
            let pal: Vec<BiomeId> = bi.get("palette").and_then(Tag::as_list).unwrap_or(&[]).iter().map(|e| biome::id(&palette_entry(e))).collect();
            let data = bi.get("data").and_then(Tag::as_longs).unwrap_or(&[]);
            // 26.x stores per-block (4096) biomes; older versions 64 quart biomes.
            let count = if pal.len() <= 1 { 4096 } else if data.len() * 64 >= 4096 { 4096 } else { 64 };
            let idx = unpack(data, pal.len(), count);
            for i in 0..4096 {
                let p = if count == 4096 {
                    idx[i]
                } else {
                    let (x, y, z) = (i & 15, i >> 8, (i >> 4) & 15);
                    idx[((y >> 2) * 4 + (z >> 2)) * 4 + (x >> 2)]
                };
                biomes[base + i] = pal.get(p).copied().unwrap_or(biome::UNKNOWN);
            }
        }
    }
    Some(RefChunk { cx, cz, status, min_y: min_sy * 16, blocks, biomes })
}

fn load(dir: &Path, max: usize) -> Vec<RefChunk> {
    let mut out = Vec::new();
    let mut files: Vec<PathBuf> = std::fs::read_dir(dir).map(|r| r.flatten().map(|e| e.path()).collect()).unwrap_or_default();
    files.sort();
    for p in files {
        if p.extension().and_then(|s| s.to_str()) != Some("mca") {
            continue;
        }
        let Ok(r) = Region::open(&p) else { continue };
        for (lx, lz) in r.present() {
            if let Ok(Some(t)) = r.chunk_nbt(lx, lz) {
                if let Some(c) = decode(&t) {
                    if c.status.ends_with("full") {
                        out.push(c);
                    }
                }
            }
            if out.len() >= max {
                return out;
            }
        }
    }
    out
}

fn is_tick_artifact(expected: BlockId, got: BlockId) -> bool {
    let e = block::name(expected);
    let g = block::name(got);
    // Flowing fluids, obsidian, ice: fluid/random ticks after generation. Grass under flowed
    // water dies to dirt; two adjacent sources create a new water source in air.
    ((e.starts_with("minecraft:water[") || e.starts_with("minecraft:lava[") || e == "minecraft:obsidian" || e == "minecraft:ice")
        && (block::is_air(got) || g == "minecraft:water" || g == "minecraft:lava" || g.contains("stone") || g.contains("deepslate")))
        || (e == "minecraft:dirt" && g == "minecraft:grass_block")
        || (e.starts_with("minecraft:grass_block") && (g == "minecraft:dirt" || g == "minecraft:grass_block"))
        || (e == "minecraft:water" && block::is_air(got))
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let arg = |k: &str| args.iter().position(|a| a == k).and_then(|i| args.get(i + 1)).cloned();
    let jar = arg("--jar").unwrap_or_else(|| DEF_JAR.into());
    let seed: i64 = arg("--seed").and_then(|s| s.parse().ok()).unwrap_or(12345);
    let bare = arg("--bare").unwrap_or_else(|| DEF_BARE.into());
    let full = arg("--full").unwrap_or_else(|| DEF_FULL.into());
    let max: usize = arg("--max").and_then(|s| s.parse().ok()).unwrap_or(usize::MAX);
    let dump = arg("--dump");
    let dim = arg("--dim").unwrap_or_else(|| "minecraft:overworld".into());

    let mut pack = DataPack::new();
    pack.add_zip(Path::new(&jar)).expect("load jar");
    if let Some(mods) = arg("--mods") {
        for m in mods.split('|') {
            let n = pack.add_zip(Path::new(m)).expect("load mod");
            println!("mod {m}: {n} worldgen files");
        }
    }
    let pack = Arc::new(pack);
    let t0 = Instant::now();
    let g = Gen26::new(pack, seed, &dim).expect("create generator");
    println!("generator built in {:.1} ms", t0.elapsed().as_secs_f64() * 1e3);

    if let Some(list) = arg("--find") {
        // Nearest surface occurrence of each biome, sampled every 64 blocks within 12k blocks.
        let r = 188usize;
        let mut out = vec![biome::UNKNOWN; (2 * r + 1) * (2 * r + 1)];
        g.biomes_2d(-(r as i32) * 16, -(r as i32) * 16, 2 * r + 1, 2 * r + 1, 16, None, &mut out);
        for name in list.split(',') {
            let id = biome::id(name);
            let mut best: Option<(i64, i32, i32)> = None;
            for j in 0..2 * r + 1 {
                for i in 0..2 * r + 1 {
                    if out[j * (2 * r + 1) + i] == id {
                        let bx = (i as i32 - r as i32) * 64;
                        let bz = (j as i32 - r as i32) * 64;
                        let d = (bx as i64).pow(2) + (bz as i64).pow(2);
                        if best.is_none_or(|b| d < b.0) {
                            best = Some((d, bx, bz));
                        }
                    }
                }
            }
            match best {
                Some((_, bx, bz)) => println!("{name}: block ({bx}, {bz}) chunk ({}, {})", bx >> 4, bz >> 4),
                None => println!("{name}: not found"),
            }
        }
        return;
    }
    if let Some(q) = arg("--biome") {
        let v: Vec<i32> = q.split(',').map(|s| s.parse().unwrap()).collect();
        for dx in -1..=1 {
            for dy in -1..=1 {
                for dz in -1..=1 {
                    println!("quart ({}, {}, {}): {}", v[0] + dx, v[1] + dy, v[2] + dz, g.debug_biome(v[0] + dx, v[1] + dy, v[2] + dz));
                }
            }
        }
        return;
    }
    if let Some(d) = dump {
        let mut it = d.split(',');
        let cx: i32 = it.next().unwrap().parse().unwrap();
        let cz: i32 = it.next().unwrap().parse().unwrap();
        dump_chunk(&g, Path::new(&bare), cx, cz);
        return;
    }

    // ---------------------------------------------------------------- perf
    if args.iter().all(|a| a != "--noperf") {
        let n = 20000;
        let t = Instant::now();
        let mut acc = 0u32;
        for i in 0..n {
            acc = acc.wrapping_add(g.biome_at_quart(i * 7 - 5000, 16, i * 3 - 2000).0 as u32);
        }
        let dt = t.elapsed().as_secs_f64() * 1e6 / n as f64;
        println!("biome_at_quart: {dt:.2} us/sample (scalar) [{acc}]");
        println!("  {}", g.bench_biomes(20000));
        let mut out = vec![biome::UNKNOWN; 256 * 256];
        let t = Instant::now();
        g.biomes_2d(-128, -128, 256, 256, 1, Some(16), &mut out);
        println!("biomes_2d(step 1, fixed y): {:.3} us/sample", t.elapsed().as_secs_f64() * 1e6 / (256.0 * 256.0));
        let t = Instant::now();
        g.biomes_2d(-128, -128, 128, 128, 1, None, &mut out);
        println!("biomes_2d(surface): {:.3} us/sample", t.elapsed().as_secs_f64() * 1e6 / (128.0 * 128.0));
        mcap_worldgen::v26::prof::enable();
        let _ = mcap_worldgen::v26::prof::take();
        for i in 0..40 {
            std::hint::black_box(g.generate_chunk(i * 3 - 60, 7 - i, GenLevel::Surface));
        }
        let st = mcap_worldgen::v26::prof::take();
        let s: Vec<String> = st.iter().map(|(n, ns)| format!("{n} {:.2}", *ns as f64 / 40.0 / 1e6)).collect();
        println!("stages (ms/chunk): {}", s.join(", "));
        let pc = &mcap_worldgen::v26::noise::PCOUNT;
        println!(
            "perlin evals/chunk: volume {}",
            pc[0].swap(0, std::sync::atomic::Ordering::Relaxed) / 40
        );
        for lvl in [GenLevel::Biomes, GenLevel::Noise, GenLevel::Surface] {
            let t = Instant::now();
            for i in 0..40 {
                std::hint::black_box(g.generate_chunk(i * 3 - 60, 7 - i, lvl));
            }
            println!("generate_chunk({lvl:?}): {:.2} ms/chunk", t.elapsed().as_secs_f64() * 1e3 / 40.0);
        }
        let mut hs = vec![0f32; 128 * 128];
        let t = Instant::now();
        g.approx_heights(-1024, -1024, 128, 128, 16, &mut hs);
        println!("approx_heights: {:.3} us/sample", t.elapsed().as_secs_f64() * 1e6 / (128.0 * 128.0));
    }

    // ---------------------------------------------------------------- bare world
    let chunks = load(Path::new(&bare), max);
    println!("bare world: {} full chunks", chunks.len());
    let mut total = 0u64;
    let mut ok = 0u64;
    let mut ticks = 0u64;
    let mut bio_total = 0u64;
    let mut bio_ok = 0u64;
    let mut pairs: HashMap<(BlockId, BlockId), u64> = HashMap::new();
    let mut per_chunk: Vec<(i32, i32, u64)> = Vec::new();
    let mut gen_time = 0.0;
    let mut nonair_ref = 0u64;
    let (mut hm_checked, mut hm_bad, mut hm_time) = (0u32, 0u32, 0f64);
    let (mut h_err, mut h_n, mut h_max) = (0f64, 0u64, 0f64);
    let mut nonair_gen = 0u64;
    for rc in &chunks {
        let t = Instant::now();
        let col = g.generate_chunk(rc.cx, rc.cz, GenLevel::Surface);
        gen_time += t.elapsed().as_secs_f64();
        let bb = g.block_biomes(rc.cx, rc.cz);
        if hm_checked < 150 {
            let t = Instant::now();
            let hm = g.chunk_heights(rc.cx, rc.cz);
            hm_time += t.elapsed().as_secs_f64();
            hm_checked += 1;
            if hm != col.heightmap {
                hm_bad += 1;
            }
        }
        let mut bad = 0u64;
        nonair_ref += rc.blocks.iter().filter(|b| !block::is_air(**b)).count() as u64;
        for (i, &e) in rc.blocks.iter().enumerate() {
            if !block::is_air(col.get(i & 15, rc.min_y + (i >> 8) as i32, (i >> 4) & 15)) {
                nonair_gen += 1;
            }
            let y = rc.min_y + (i >> 8) as i32;
            let x = i & 15;
            let z = (i >> 4) & 15;
            let gb = col.get(x, y, z);
            total += 1;
            if gb == e {
                ok += 1;
            } else if is_tick_artifact(e, gb) {
                ticks += 1;
            } else {
                bad += 1;
                *pairs.entry((e, gb)).or_default() += 1;
            }
            let gi = ((y - g.info().min_y) as usize) * 256 + z * 16 + x;
            if gi < bb.len() {
                bio_total += 1;
                if bb[gi] == rc.biomes[i] {
                    bio_ok += 1;
                } else if bio_total - bio_ok <= 3 {
                    println!(
                        "biome mismatch at ({}, {}, {}): expected {} got {}",
                        (rc.cx << 4) + x as i32,
                        y,
                        (rc.cz << 4) + z as i32,
                        biome::name(rc.biomes[i]),
                        biome::name(bb[gi])
                    );
                }
            }
        }
        per_chunk.push((rc.cx, rc.cz, bad));
        // approx_heights vs the real top of the terrain (ignoring fluids).
        let mut hs = vec![0f32; 256];
        g.approx_heights(rc.cx << 4, rc.cz << 4, 16, 16, 1, &mut hs);
        for z in 0..16usize {
            for x in 0..16usize {
                let mut top = rc.min_y - 1;
                for y in (0..rc.blocks.len() / 256).rev() {
                    let b = rc.blocks[y * 256 + z * 16 + x];
                    if !block::is_air(b) && b != block::WATER && b != block::LAVA {
                        top = rc.min_y + y as i32;
                        break;
                    }
                }
                let e = (hs[z * 16 + x] - (top + 1) as f32).abs() as f64;
                h_err += e;
                h_n += 1;
                if e > h_max {
                    h_max = e;
                }
            }
        }
    }
    let n = chunks.len().max(1) as f64;
    println!(
        "blocks: {:.5}% match ({} / {}), {} post-generation tick artifacts excluded",
        100.0 * ok as f64 / (total - ticks).max(1) as f64,
        ok,
        total - ticks,
        ticks
    );
    println!("non-air blocks: reference {nonair_ref}, generated {nonair_gen}");
    println!("chunk_heights: {hm_bad}/{hm_checked} differ from generate_chunk heightmap, {:.2} ms/chunk", hm_time * 1e3 / hm_checked.max(1) as f64);
    println!("approx_heights vs real solid surface: mean abs error {:.2} blocks, max {:.0}", h_err / h_n.max(1) as f64, h_max);
    println!("block-biomes (bare): {:.5}% ({} / {})", 100.0 * bio_ok as f64 / bio_total.max(1) as f64, bio_ok, bio_total);
    println!("generate_chunk(Surface): {:.2} ms/chunk (single thread, incl. biomes)", gen_time * 1e3 / n);
    let mut pv: Vec<_> = pairs.into_iter().collect();
    pv.sort_by(|a, b| b.1.cmp(&a.1));
    println!("top mismatches (expected -> got):");
    for ((e, gb), c) in pv.iter().take(25) {
        println!("  {c:8}  {} -> {}", block::name(*e), block::name(*gb));
    }
    per_chunk.sort_by(|a, b| b.2.cmp(&a.2));
    println!("worst chunks: {:?}", &per_chunk[..per_chunk.len().min(10)]);

    // ---------------------------------------------------------------- full world biomes
    let fchunks = load(Path::new(&full), max);
    let mut ft = 0u64;
    let mut fo = 0u64;
    let mut fpairs: HashMap<(BiomeId, BiomeId), u64> = HashMap::new();
    for rc in &fchunks {
        let bb = g.block_biomes(rc.cx, rc.cz);
        for (i, &e) in rc.biomes.iter().enumerate() {
            let y = rc.min_y + (i >> 8) as i32;
            let gi = ((y - g.info().min_y) as usize) * 256 + (i & 255);
            if gi < bb.len() {
                ft += 1;
                if bb[gi] == e {
                    fo += 1;
                } else {
                    *fpairs.entry((e, bb[gi])).or_default() += 1;
                }
            }
        }
    }
    println!("block-biomes (full world, {} chunks): {:.5}% ({} / {})", fchunks.len(), 100.0 * fo as f64 / ft.max(1) as f64, fo, ft);
    let mut fv: Vec<_> = fpairs.into_iter().collect();
    fv.sort_by(|a, b| b.1.cmp(&a.1));
    for ((e, gb), c) in fv.iter().take(10) {
        println!("  {c:8}  {} -> {}", biome::name(*e), biome::name(*gb));
    }
}

fn dump_chunk(g: &Gen26, dir: &Path, cx: i32, cz: i32) {
    let chunks = load(dir, usize::MAX);
    let Some(rc) = chunks.iter().find(|c| c.cx == cx && c.cz == cz) else {
        println!("chunk not found");
        return;
    };
    let col = g.generate_chunk(cx, cz, GenLevel::Surface);
    for (i, &e) in rc.blocks.iter().enumerate() {
        let y = rc.min_y + (i >> 8) as i32;
        let x = i & 15;
        let z = (i >> 4) & 15;
        let gb = col.get(x, y, z);
        if gb != e && !is_tick_artifact(e, gb) {
            println!("({}, {}, {}) expected {} got {}", (cx << 4) + x as i32, y, (cz << 4) + z as i32, block::name(e), block::name(gb));
        }
    }
}
