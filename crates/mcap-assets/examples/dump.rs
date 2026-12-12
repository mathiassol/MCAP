//! Load a client jar (optionally + mod jars), resolve every blockstate, report stats, and write
//! a texture contact sheet and a map-colour sample to `target/assets/`.
//!
//! cargo run -p mcap-assets --example dump --release -- [--modded] [--tag NAME] [jar ...]

use mcap_assets::{AssetPack, Shape};
use mcap_core::{DataPack, biome, block};
use std::collections::BTreeMap;
use std::path::PathBuf;
use std::time::Instant;

const VANILLA: &str = r"C:\Users\mathi\AppData\Roaming\ModrinthApp\meta\versions\1.21.1-0.20.1\1.21.1-0.20.1.jar";
const MODS: &str = r"C:\Users\mathi\AppData\Roaming\ModrinthApp\profiles\Create Infinity\mods";

fn main() -> anyhow::Result<()> {
    let mut args: Vec<String> = std::env::args().skip(1).collect();
    let modded = args.iter().any(|a| a == "--modded");
    args.retain(|a| a != "--modded");
    let mut tag = if modded { "modded".to_string() } else { "vanilla".to_string() };
    if let Some(i) = args.iter().position(|a| a == "--tag") {
        tag = args.get(i + 1).cloned().unwrap_or(tag);
        args.drain(i..(i + 2).min(args.len()));
    }
    let mut jars: Vec<PathBuf> = args.iter().map(PathBuf::from).collect();
    if jars.is_empty() {
        jars.push(VANILLA.into());
    }
    if modded {
        let mut m: Vec<PathBuf> = std::fs::read_dir(MODS)?
            .flatten()
            .map(|e| e.path())
            .filter(|p| p.extension().is_some_and(|e| e == "jar"))
            .collect();
        m.sort();
        jars.extend(m);
    }

    let t = Instant::now();
    let pack = AssetPack::load(&jars)?;
    let load = t.elapsed();
    let s = pack.stats();
    println!("loaded {} jars in {:.1} ms", s.jars, load.as_secs_f64() * 1e3);
    println!(
        "  index {:.1} ms | blockstates {} in {:.1} ms | models {} (+{} missing) in {:.1} ms | textures {} (+{} missing) in {:.1} ms | baked {} in {:.1} ms",
        s.t_index.as_secs_f64() * 1e3,
        s.blockstates,
        s.t_blockstates.as_secs_f64() * 1e3,
        s.models,
        s.missing_models,
        s.t_models.as_secs_f64() * 1e3,
        s.textures,
        s.missing_textures,
        s.t_textures.as_secs_f64() * 1e3,
        s.baked,
        s.t_bake.as_secs_f64() * 1e3,
    );

    // Resolve every sample state.
    let t = Instant::now();
    let names = pack.block_names();
    let mut states = Vec::new();
    for n in &names {
        states.extend(pack.sample_states(n));
    }
    let mut shapes: BTreeMap<&str, usize> = BTreeMap::new();
    let mut quads = 0usize;
    let mut missing_tex_blocks = Vec::new();
    for st in &states {
        let r = pack.resolve_uncached(st);
        let k = match &r.shape {
            Shape::None => "None",
            Shape::Cube => "Cube",
            Shape::Cross => "Cross",
            Shape::Liquid => "Liquid",
            Shape::Custom(q) => {
                quads += q.len();
                "Custom"
            }
        };
        *shapes.entry(k).or_default() += 1;
        let uses_missing = match &r.shape {
            Shape::None => false,
            Shape::Custom(q) => q.iter().any(|q| q.layer == 0),
            _ => r.faces.iter().any(|f| f.layer == 0),
        };
        if uses_missing {
            missing_tex_blocks.push(st.as_str());
        }
    }
    let res = t.elapsed();
    println!(
        "resolved {} states of {} blocks in {:.1} ms: {:?} ({} custom quads)",
        states.len(),
        names.len(),
        res.as_secs_f64() * 1e3,
        shapes,
        quads
    );
    println!("states using the missing texture: {}", missing_tex_blocks.len());
    for n in missing_tex_blocks.iter().take(15) {
        println!("  {n}");
    }

    let (size, layers) = pack.texture_layers();
    println!("texture layers: {} ({}x{}), mip levels {}", layers.len(), size, size, pack.mips().len());

    // Per-namespace (modded) report.
    let mut per_ns: BTreeMap<&str, (usize, usize, usize)> = BTreeMap::new(); // blocks, rendered, missing-tex
    for n in &names {
        let ns = n.split(':').next().unwrap();
        let e = per_ns.entry(ns).or_default();
        e.0 += 1;
        let r = pack.block(block::id(n));
        if r.shape != Shape::None {
            e.1 += 1;
        }
    }
    for n in &missing_tex_blocks {
        let ns = n.split(':').next().unwrap();
        per_ns.entry(ns).or_default().2 += 1;
    }
    let modded_blocks: usize = per_ns.iter().filter(|(k, _)| **k != "minecraft").map(|(_, v)| v.0).sum();
    let modded_rendered: usize = per_ns.iter().filter(|(k, _)| **k != "minecraft").map(|(_, v)| v.1).sum();
    println!("namespaces: {} | modded blocks {} ({} with geometry)", per_ns.len(), modded_blocks, modded_rendered);
    let mut top: Vec<_> = per_ns.iter().collect();
    top.sort_by_key(|(_, v)| std::cmp::Reverse(v.0));
    for (ns, (b, r, m)) in top.iter().take(12) {
        println!("  {ns:<24} blocks {b:>5}  rendered {r:>5}  states-with-missing-tex {m:>4}");
    }

    // Spot checks.
    for st in [
        "minecraft:grass_block[snowy=false]",
        "minecraft:stone",
        "minecraft:oak_log[axis=x]",
        "minecraft:oak_leaves[distance=1,persistent=false,waterlogged=false]",
        "minecraft:water[level=0]",
        "minecraft:sand",
        "minecraft:short_grass",
        "minecraft:oak_stairs[facing=east,half=bottom,shape=straight,waterlogged=false]",
        "minecraft:snow[layers=1]",
        "minecraft:glass",
        "minecraft:ice",
        "minecraft:diamond_ore",
        "minecraft:glowstone",
        "minecraft:chest[facing=north,type=single,waterlogged=false]",
        "minecraft:oak_fence[east=true,north=false,south=false,waterlogged=false,west=true]",
        "minecraft:birch_leaves",
        "mcap:not_a_block",
    ] {
        let r = pack.block(block::id(st));
        let shape = match &r.shape {
            Shape::Custom(q) => format!("Custom({})", q.len()),
            s => format!("{s:?}"),
        };
        println!(
            "  {st:<84} {shape:<11} tint={:?} transp={} transl={} emit={} map={:?}{} faces={:?}",
            r.tint,
            r.transparent,
            r.translucent,
            r.emissive,
            r.map_color,
            if r.map_tinted { "*tint" } else { "" },
            r.faces.map(|f| (f.layer, f.rot))
        );
    }

    // Biome colours.
    let mut dp = DataPack::new();
    dp.add_zip(&jars[0])?;
    for b in ["plains", "swamp", "dark_forest", "desert", "birch_forest", "jungle", "badlands", "snowy_plains", "mangrove_swamp", "cherry_grove"] {
        let c = pack.biome_colors(&dp, biome::id(b));
        println!("  biome {b:<14} grass {:02x?} foliage {:02x?} water {:02x?} sky {:02x?}", c.grass, c.foliage, c.water, c.sky);
    }

    // Contact sheet: first 1024 layers, 32 per row, 2x scale.
    let out_dir = PathBuf::from("target/assets");
    std::fs::create_dir_all(&out_dir)?;
    let n = layers.len().min(1024);
    let cols = 32usize;
    let rows = n.div_ceil(cols);
    let sc = 2usize;
    let (w, h) = (cols * 16 * sc, rows * 16 * sc);
    let mut img = image::RgbaImage::from_pixel(w as u32, h as u32, image::Rgba([40, 40, 48, 255]));
    for (li, l) in layers.iter().take(n).enumerate() {
        let (cx, cy) = ((li % cols) * 16 * sc, (li / cols) * 16 * sc);
        for y in 0..16 * sc {
            for x in 0..16 * sc {
                let i = ((y / sc) * 16 + x / sc) * 4;
                let a = l[i + 3] as u32;
                let bg = 40u32;
                let px = [0, 1, 2].map(|c| ((l[i + c] as u32 * a + bg * (255 - a)) / 255) as u8);
                img.put_pixel((cx + x) as u32, (cy + y) as u32, image::Rgba([px[0], px[1], px[2], 255]));
            }
        }
    }
    let sheet = out_dir.join(format!("contact_{tag}.png"));
    img.save(&sheet)?;

    // Map colour sample: every block (default state) as an 8x8 swatch, tinted with plains colours.
    let plains = pack.biome_colors(&dp, biome::id("plains"));
    let cols = 48usize;
    let nb = names.len().min(cols * 64);
    let rows = nb.div_ceil(cols);
    let mut sw = image::RgbaImage::from_pixel((cols * 8) as u32, (rows * 8) as u32, image::Rgba([255, 255, 255, 255]));
    for (bi, name) in names.iter().take(nb).enumerate() {
        let r = pack.block(block::id(name));
        let mut c = r.map_color;
        if r.map_tinted {
            let t = match r.tint {
                mcap_assets::Tint::Grass => plains.grass,
                mcap_assets::Tint::Foliage => plains.foliage,
                mcap_assets::Tint::Water => plains.water,
                mcap_assets::Tint::Fixed(f) => f,
                mcap_assets::Tint::None => [255; 3],
            };
            for k in 0..3 {
                c[k] = (c[k] as u32 * t[k] as u32 / 255) as u8;
            }
        }
        let a = c[3] as u32;
        let px = [0, 1, 2].map(|k| ((c[k] as u32 * a + 255 * (255 - a)) / 255) as u8);
        let (cx, cy) = ((bi % cols) * 8, (bi / cols) * 8);
        for y in 0..7 {
            for x in 0..7 {
                sw.put_pixel((cx + x) as u32, (cy + y) as u32, image::Rgba([px[0], px[1], px[2], 255]));
            }
        }
    }
    let swp = out_dir.join(format!("mapcolors_{tag}.png"));
    sw.save(&swp)?;
    println!("wrote {} and {}", sheet.display(), swp.display());
    Ok(())
}
