//! Build every discovered profile (and each of its worlds) and try to create a generator.
fn main() {
    let cache = std::env::temp_dir().join("mcap-profile-check");
    for p in mcap_profiles::discover() {
        let mut worlds: Vec<Option<&mcap_profiles::WorldInfo>> = vec![None];
        worlds.extend(p.worlds.iter().map(Some));
        for w in worlds {
            let label = format!("{} / {}", p.name, w.map(|w| w.name.as_str()).unwrap_or("(profile)"));
            let pack = match mcap_profiles::build_datapack(&p, w, &cache) {
                Ok(d) => std::sync::Arc::new(d),
                Err(e) => { println!("{label}: datapack error {e:#}"); continue; }
            };
            let t = std::time::Instant::now();
            match mcap_worldgen::create_generator(pack, w.and_then(|w| w.seed).unwrap_or(1), "minecraft:overworld") {
                Ok(g) => {
                    let mut h = [0f32; 1];
                    g.approx_heights(0, 0, 1, 1, 1, &mut h);
                    println!("{label}: OK {:?} in {:?}, h(0,0)={:.1}", g.info().dialect, t.elapsed(), h[0]);
                }
                Err(e) => println!("{label}: ERROR {e:#}"),
            }
        }
    }
}
