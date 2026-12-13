//! End-to-end check of exact mode against the real Minecraft server.
//!
//! ```text
//! cargo run -p mcap-exact --example exact_demo -- <vanilla|fabric|neoforge> [--accept-eula] [--big] [--warm]
//! ```
//! `--accept-eula` records the user's acceptance of the Minecraft EULA (https://aka.ms/MinecraftEULA).
//! `--big` additionally generates a 16x16 area for a throughput figure.
//! `--warm` starts a second session afterwards to measure warm start time.

use mcap_core::{GenLevel, biome, block};
use mcap_exact::*;
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

fn jars(dir: &Path) -> Vec<PathBuf> {
    let mut v: Vec<PathBuf> = std::fs::read_dir(dir)
        .map(|r| r.flatten().map(|e| e.path()).filter(|p| p.extension().is_some_and(|x| x == "jar")).collect())
        .unwrap_or_default();
    v.sort();
    v
}

fn spec_for(which: &str) -> ServerSpec {
    let profiles = PathBuf::from(std::env::var("APPDATA").unwrap()).join("ModrinthApp").join("profiles");
    match which {
        "vanilla" => ServerSpec::vanilla("1.21.1"),
        "fabric" => {
            let p = profiles.join("1.21.1 fabric");
            ServerSpec {
                mc_version: "1.21.1".into(),
                loader: Loader::Fabric,
                loader_version: Some("0.20.1".into()),
                mod_jars: jars(&p.join("mods")),
                datapacks: vec![],
                config_dir: Some(p.join("config")),
                java: None,
            }
        }
        "neoforge" => {
            let p = profiles.join("Create Infinity");
            ServerSpec {
                mc_version: "1.21.1".into(),
                loader: Loader::NeoForge,
                loader_version: Some("21.1.268".into()),
                mod_jars: jars(&p.join("mods")),
                datapacks: vec![],
                config_dir: Some(p.join("config")),
                java: None,
            }
        }
        o => panic!("unknown scenario {o}"),
    }
}

fn print_event(t0: Instant, e: &ExactEvent) {
    let ts = t0.elapsed().as_secs_f32();
    match e {
        ExactEvent::Downloading { what, pct } => {
            if (*pct as i32) % 25 == 0 {
                println!("[{ts:7.1}s] downloading {what} {pct:.0}%");
            }
        }
        ExactEvent::Generating { done, total } => println!("[{ts:7.1}s] generating {done}/{total}"),
        ExactEvent::ChunksReady(v) => println!("[{ts:7.1}s] chunks ready: {}", v.len()),
        ExactEvent::ModsExcluded(v) => {
            println!("[{ts:7.1}s] mods excluded ({}):", v.len());
            for m in v {
                println!("             - {m}");
            }
        }
        other => println!("[{ts:7.1}s] {other:?}"),
    }
}

/// Wait for Ready (or failure). Returns time to ready.
fn wait_ready(s: &ExactSession, t0: Instant) -> Result<Duration, String> {
    loop {
        match s.recv_event(Duration::from_secs(3600)) {
            Some(ExactEvent::Ready) => return Ok(t0.elapsed()),
            Some(ExactEvent::Failed(m)) => return Err(m),
            Some(_) => {}
            None => return Err("no events".into()),
        }
    }
}

/// Request an area and wait until every chunk was reported ready. Returns (elapsed, chunks).
fn gen_area(s: &ExactSession, x0: i32, z0: i32, x1: i32, z1: i32) -> Result<(Duration, usize), String> {
    let want: HashSet<(i32, i32)> = (z0..=z1).flat_map(|z| (x0..=x1).map(move |x| (x, z))).collect();
    let mut got = HashSet::new();
    let t = Instant::now();
    s.request_area(x0, z0, x1, z1);
    while got.len() < want.len() {
        match s.recv_event(Duration::from_secs(1800)) {
            Some(ExactEvent::ChunksReady(v)) => got.extend(v.into_iter().filter(|c| want.contains(c))),
            Some(ExactEvent::Failed(m)) => return Err(m),
            Some(ExactEvent::Generating { done, total }) if done == total && got.len() < want.len() => {}
            Some(_) => {}
            None => return Err(format!("timeout: {}/{} chunks", got.len(), want.len())),
        }
    }
    Ok((t.elapsed(), want.len()))
}

fn check_chunks(s: &ExactSession, x0: i32, z0: i32, x1: i32, z1: i32) {
    let mut full = 0;
    let mut total = 0;
    let mut blocks: HashSet<String> = HashSet::new();
    let mut modded: HashSet<String> = HashSet::new();
    let mut biomes: HashSet<String> = HashSet::new();
    let t = Instant::now();
    for z in z0..=z1 {
        for x in x0..=x1 {
            total += 1;
            if let Some(c) = s.read_chunk(x, z) {
                if c.level == GenLevel::Full {
                    full += 1;
                }
                for zz in 0..16 {
                    for xx in 0..16 {
                        let h = c.heightmap[zz * 16 + xx];
                        if h != i16::MIN {
                            blocks.insert(block::base_name(c.get(xx, h as i32 - 1, zz)).to_string());
                        }
                    }
                }
                for s in &c.sections {
                    if let mcap_core::Section::Blocks(a) = s {
                        for &b in a.iter().step_by(7) {
                            let n = block::base_name(b);
                            if !n.starts_with("minecraft:") {
                                modded.insert(n.to_string());
                            }
                        }
                    } else if let mcap_core::Section::Uniform(b) = s {
                        let n = block::base_name(*b);
                        if !n.starts_with("minecraft:") {
                            modded.insert(n.to_string());
                        }
                    }
                }
                for qx in 0..4 {
                    for qz in 0..4 {
                        biomes.insert(biome::name(c.biome_at_quart(qx, 64 >> 2, qz)).to_string());
                    }
                }
            }
        }
    }
    let mut b: Vec<_> = blocks.into_iter().collect();
    b.sort();
    let mut bi: Vec<_> = biomes.into_iter().collect();
    bi.sort();
    println!("  read_chunk: {full}/{total} chunks GenLevel::Full (read in {:?})", t.elapsed());
    println!("  surface blocks ({}): {}", b.len(), b.iter().take(25).cloned().collect::<Vec<_>>().join(", "));
    println!("  biomes: {}", bi.join(", "));
    if !modded.is_empty() {
        let mut m: Vec<_> = modded.into_iter().collect();
        m.sort();
        println!("  non-vanilla blocks ({}): {}", m.len(), m.iter().take(20).cloned().collect::<Vec<_>>().join(", "));
    }
}

fn flag_val(args: &[String], name: &str) -> Option<i32> {
    args.iter().position(|a| a == name).and_then(|i| args.get(i + 1)).and_then(|v| v.parse().ok())
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let which = args.first().map(String::as_str).unwrap_or("vanilla").to_string();
    let big = args.iter().any(|a| a == "--big");
    let warm = args.iter().any(|a| a == "--warm");
    let no_prefilter = args.iter().any(|a| a == "--no-prefilter");
    // The crash-loop test uses its own cache so remembered exclusions don't leak into normal runs.
    let cache = if no_prefilter { default_cache_root().with_file_name("exact-crashtest") } else { default_cache_root() };
    if args.iter().any(|a| a == "--accept-eula") {
        accept_eula(&cache).unwrap();
    }
    if !eula_accepted(&cache) {
        eprintln!("EULA not accepted; rerun with --accept-eula to accept https://aka.ms/MinecraftEULA");
        std::process::exit(2);
    }
    let seed = 12345;
    let spec = spec_for(&which);
    println!("== {which}: MC {} {:?} {:?}, {} mod jars, seed {seed}", spec.mc_version, spec.loader, spec.loader_version, spec.mod_jars.len());

    let t0 = Instant::now();
    let opts = ExactOptions {
        cache_root: cache.clone(),
        static_filter: !no_prefilter,
        // --force-fallback: one modded attempt only, to exercise the vanilla + datapack fallback.
        parallel_batches: flag_val(&args, "--parallel").unwrap_or(2) as usize,
        max_attempts: if args.iter().any(|a| a == "--force-fallback") { 1 } else { 8 },
        on_event: Some(Arc::new(move |e: &ExactEvent| print_event(t0, e))),
        ..Default::default()
    };
    let s = ExactSession::start(spec.clone(), seed, opts.clone()).expect("start");
    let ready = match wait_ready(&s, t0) {
        Ok(d) => d,
        Err(e) => {
            println!("FAILED: {e}");
            println!("report: {:#?}", s.report());
            std::process::exit(1);
        }
    };
    let r = s.report();
    println!("ready after {:.1}s (launch {:.1}s, prepare {:.1}s)", ready.as_secs_f32(),
        r.launch_time.unwrap_or_default().as_secs_f32(), r.prepare_time.unwrap_or_default().as_secs_f32());

    match gen_area(&s, -4, -4, 3, 3) {
        Ok((d, n)) => println!("area 8x8: {n} chunks in {:.1}s ({:.1} chunks/s)", d.as_secs_f32(), n as f32 / d.as_secs_f32()),
        Err(e) => println!("area 8x8 FAILED: {e}"),
    }
    check_chunks(&s, -4, -4, 3, 3);
    if big {
        match gen_area(&s, 8, 8, 23, 23) {
            Ok((d, n)) => println!("area 16x16: {n} chunks in {:.1}s ({:.1} chunks/s)", d.as_secs_f32(), n as f32 / d.as_secs_f32()),
            Err(e) => println!("area 16x16 FAILED: {e}"),
        }
        check_chunks(&s, 8, 8, 23, 23);
    }
    if let Some(o) = flag_val(&args, "--bench") {
        // 32x32 = 1024 chunks at (o, o): throughput figure.
        match gen_area(&s, o, o, o + 31, o + 31) {
            Ok((d, n)) => println!("bench 32x32 @{o}: {n} chunks in {:.1}s ({:.1} chunks/s)", d.as_secs_f32(), n as f32 / d.as_secs_f32()),
            Err(e) => println!("bench FAILED: {e}"),
        }
    }
    let ts = Instant::now();
    s.stop();
    println!("stopped in {:.1}s", ts.elapsed().as_secs_f32());
    let r = s.report();
    println!("report: server={:?} java={:?}", r.server, r.java);
    println!("        mods {}/{} loaded, attempts {}, fallback {:?}, xmx {}M", r.mods_loaded, r.mods_total, r.attempts, r.fallback, r.xmx_mb);
    println!("        excluded ({}):", r.excluded_mods.len());
    for m in &r.excluded_mods {
        println!("          - {m}");
    }
    if !r.missing_dependencies.is_empty() {
        println!("        missing deps: {:?}", r.missing_dependencies);
    }
    println!("        log: {:?}", r.log_path);
    drop(s);

    if warm {
        let t1 = Instant::now();
        let opts = ExactOptions { on_event: Some(Arc::new(move |e: &ExactEvent| print_event(t1, e))), ..Default::default() };
        let s = ExactSession::start(spec, seed, opts).expect("start");
        match wait_ready(&s, t1) {
            Ok(d) => println!("WARM ready after {:.1}s (launch {:.1}s)", d.as_secs_f32(), s.report().launch_time.unwrap_or_default().as_secs_f32()),
            Err(e) => println!("WARM FAILED: {e}"),
        }
        match gen_area(&s, -4, -4, 3, 3) {
            Ok((d, n)) => println!("warm re-request 8x8: {n} chunks in {:.2}s (from disk)", d.as_secs_f32()),
            Err(e) => println!("warm area FAILED: {e}"),
        }
        let ts = Instant::now();
        s.stop();
        println!("stopped in {:.1}s", ts.elapsed().as_secs_f32());
    }
    // Orphan check: no java child should survive.
    std::thread::sleep(Duration::from_secs(1));
}
