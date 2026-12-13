//! Print entries of a profile's merged datapack.
//! Usage: dump_pack <profile-substring> <registry> [id-substring] [max-chars]
fn main() {
    let a: Vec<String> = std::env::args().collect();
    let cache = std::env::temp_dir().join("mcap-profile-check");
    let max: usize = a.get(4).and_then(|s| s.parse().ok()).unwrap_or(1500);
    for p in mcap_profiles::discover() {
        if !p.name.contains(&a[1]) {
            continue;
        }
        let pack = mcap_profiles::build_datapack(&p, None, &cache).unwrap();
        for id in pack.list(&a[2]) {
            if let Some(f) = a.get(3) {
                if !id.contains(f.as_str()) {
                    continue;
                }
            }
            let v = pack.get(&a[2], &id).unwrap();
            let s = v.to_string();
            println!("== {id}\n{}", &s[..s.len().min(max)]);
        }
        break;
    }
}
