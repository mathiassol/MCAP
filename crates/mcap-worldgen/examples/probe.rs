//! Print reference vs generated blocks around a position.
//! Usage: probe <jar> <seed> <region-dir> x y z [dy]
use mcap_core::{DataPack, GenLevel, block};
use std::path::Path;

fn main() -> anyhow::Result<()> {
    let a: Vec<String> = std::env::args().collect();
    let seed: i64 = a[2].parse()?;
    let (x, y, z): (i32, i32, i32) = (a[4].parse()?, a[5].parse()?, a[6].parse()?);
    let dy: i32 = a.get(7).map(|s| s.parse().unwrap()).unwrap_or(3);
    let mut pack = DataPack::new();
    pack.add_zip(Path::new(&a[1]))?;
    let g = mcap_worldgen::v1_21::create(std::sync::Arc::new(pack), seed, "minecraft:overworld")?;
    let (cx, cz) = (x >> 4, z >> 4);
    let rx = cx.div_euclid(32);
    let rz = cz.div_euclid(32);
    let r = mcap_anvil::Region::open(&Path::new(&a[3]).join(format!("r.{rx}.{rz}.mca")))?;
    let (rc, st) = r.read_chunk(cx.rem_euclid(32) as u32, cz.rem_euclid(32) as u32)?.expect("chunk");
    let gc = g.generate_chunk(cx, cz, GenLevel::Surface);
    println!("status {st}");
    for yy in (y - dy..=y + dy).rev() {
        let mut line = format!("y={yy:4}: ");
        for (ox, oz) in [(0, 0), (1, 0), (-1, 0), (0, 1), (0, -1)] {
            let (lx, lz) = (x + ox, z + oz);
            if lx >> 4 != cx || lz >> 4 != cz {
                line += " | (other chunk)";
                continue;
            }
            let e = block::name(rc.get((lx & 15) as usize, yy, (lz & 15) as usize));
            let gg = block::name(gc.get((lx & 15) as usize, yy, (lz & 15) as usize));
            let short = |s: &str| s.trim_start_matches("minecraft:").to_string();
            if e == gg {
                line += &format!(" | {}", short(e));
            } else {
                line += &format!(" | {}≠{}", short(e), short(gg));
            }
        }
        println!("{line}");
    }
    Ok(())
}
