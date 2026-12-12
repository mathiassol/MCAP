//! `cargo run -p mcap-profiles --example vanilla_jar -- <mc version> [cache dir]`
//! Locates (or downloads + SHA-1 verifies) the vanilla client jar.

fn main() {
    let mut args = std::env::args().skip(1);
    let ver = args.next().unwrap_or_else(|| "1.21.1".into());
    let cache = args.next().map(std::path::PathBuf::from).unwrap_or_else(mcap_profiles::default_cache_dir);
    let t = std::time::Instant::now();
    match mcap_profiles::vanilla_jar(&ver, &cache) {
        Ok(p) => println!("{ver}: {} ({:?})", p.display(), t.elapsed()),
        Err(e) => println!("{ver}: error: {e:#}"),
    }
}
