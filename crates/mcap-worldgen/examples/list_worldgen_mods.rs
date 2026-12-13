//! List a profile's worldgen-affecting mods (per mcap-profiles).
//! Usage: list_worldgen_mods [profile-substring]
fn main() {
    let want = std::env::args().nth(1).unwrap_or_else(|| "Create Infinity".into());
    for p in mcap_profiles::discover() {
        if !p.name.contains(&want) {
            continue;
        }
        for m in p.worldgen_mods() {
            println!("{:28} {}", m.id, m.worldgen.describe());
        }
        break;
    }
}
