//! Print status histogram of a world's region directory.
fn main() -> anyhow::Result<()> {
    let dir = std::env::args().nth(1).expect("region dir");
    let mut hist = std::collections::BTreeMap::<String, usize>::new();
    mcap_anvil::for_each_chunk(std::path::Path::new(&dir), |c, s| {
        *hist.entry(s).or_default() += 1;
        if c.cx == 0 && c.cz == 0 {
            println!("chunk 0,0 min_y={} h={} hm[0]={} biome={}", c.min_y, c.height, c.heightmap[0], mcap_core::biome::name(c.biome_at_quart(0, 16, 0)));
        }
    })?;
    println!("{hist:?}");
    Ok(())
}
