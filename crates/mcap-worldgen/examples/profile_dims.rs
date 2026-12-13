//! Try every dimension of a profile: create a generator and generate one chunk.
//! Usage: profile_dims [profile-substring]
use mcap_core::GenLevel;

fn main() {
    let want = std::env::args().nth(1).unwrap_or_else(|| "Create Infinity".into());
    let cache = std::env::temp_dir().join("mcap-profile-check");
    for p in mcap_profiles::discover() {
        if !p.name.contains(&want) {
            continue;
        }
        let pack = std::sync::Arc::new(mcap_profiles::build_datapack(&p, None, &cache).unwrap());
        let mut dims: Vec<String> = vec!["minecraft:overworld".into(), "minecraft:the_nether".into(), "minecraft:the_end".into()];
        for d in pack.list("dimension") {
            if !dims.contains(&d) {
                dims.push(d);
            }
        }
        for d in dims {
            let t = std::time::Instant::now();
            match mcap_worldgen::create_generator(pack.clone(), 12345, &d) {
                Ok(g) => {
                    let c = g.generate_chunk(0, 0, GenLevel::Surface);
                    let top = c.heightmap.iter().copied().max().unwrap_or(0);
                    println!("{d}: OK min_y={} height={} top(0,0 chunk)={top} biome={} ({:?})", g.info().min_y, g.info().height,
                        mcap_core::biome::name(g.biome_at_quart(2, 16, 2)), t.elapsed());
                }
                Err(e) => println!("{d}: ERROR {e:#}"),
            }
        }
        break;
    }
}
