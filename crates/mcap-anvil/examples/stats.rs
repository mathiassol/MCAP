//! Print status histogram and block histogram (full chunks) of a world's region directory.
fn main() -> anyhow::Result<()> {
    let dir = std::env::args().nth(1).expect("region dir");
    let mut hist = std::collections::BTreeMap::<String, usize>::new();
    let mut blocks = std::collections::BTreeMap::<&'static str, usize>::new();
    mcap_anvil::for_each_chunk(std::path::Path::new(&dir), |c, s| {
        *hist.entry(s.clone()).or_default() += 1;
        if s == "minecraft:full" {
            for y in c.min_y..c.min_y + c.height as i32 {
                for z in 0..16 {
                    for x in 0..16 {
                        *blocks.entry(mcap_core::block::base_name(c.get(x, y, z))).or_default() += 1;
                    }
                }
            }
        }
    })?;
    println!("{hist:?}");
    let mut v: Vec<_> = blocks.into_iter().collect();
    v.sort_by(|a, b| b.1.cmp(&a.1));
    for (n, c) in v.iter().take(40) {
        print!("{n}={c} ");
    }
    println!();
    Ok(())
}
