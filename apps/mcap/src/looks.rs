//! Asset-backed block appearance for the mesher and the 2D map, with on-demand GPU texture
//! residency (big modpacks have more textures than one texture array can hold; a view only
//! ever needs a few hundred).

use crate::mesher::BlockLooks;
use mcap_assets::{AssetPack, BlockRender, Tint};
use mcap_core::{BiomeId, BlockId, DataPack};
use parking_lot::Mutex;
use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};

pub struct Resident {
    /// asset layer -> gpu slot + 1 (0 = not resident)
    map: Vec<AtomicU32>,
    next: AtomicU32,
    pub capacity: u32,
    pending: Mutex<Vec<(u16, u32)>>,
}

impl Resident {
    pub fn new(asset_layers: usize, capacity: u32) -> Self {
        let r = Resident {
            map: (0..asset_layers).map(|_| AtomicU32::new(0)).collect(),
            next: AtomicU32::new(0),
            capacity,
            pending: Mutex::new(Vec::new()),
        };
        // Slot 0 = missing texture (asset layer 0).
        r.slot(0);
        r
    }

    pub fn slot(&self, asset_layer: u16) -> u32 {
        let Some(e) = self.map.get(asset_layer as usize) else { return 0 };
        let v = e.load(Ordering::Acquire);
        if v != 0 {
            return v - 1;
        }
        let mut p = self.pending.lock();
        let v = e.load(Ordering::Acquire);
        if v != 0 {
            return v - 1;
        }
        let s = self.next.fetch_add(1, Ordering::Relaxed);
        if s >= self.capacity {
            return 0;
        }
        e.store(s + 1, Ordering::Release);
        p.push((asset_layer, s));
        s
    }

    pub fn take_pending(&self) -> Vec<(u16, u32)> {
        std::mem::take(&mut *self.pending.lock())
    }
}

pub struct AssetLooks {
    pub assets: Arc<AssetPack>,
    pub pack: Arc<DataPack>,
    pub resident: Arc<Resident>,
    water: u16,
}

impl AssetLooks {
    pub fn new(assets: Arc<AssetPack>, pack: Arc<DataPack>, capacity: u32) -> Self {
        let n = assets.texture_layers().1.len();
        let water = assets.texture_layer("minecraft:block/water_still").unwrap_or(0);
        AssetLooks { assets, pack, resident: Arc::new(Resident::new(n, capacity)), water }
    }

    /// Biome-tinted 2D map colour of a block.
    pub fn map_color(&self, b: BlockId, biome: BiomeId) -> [u8; 4] {
        let r = self.assets.block(b);
        let mut c = r.map_color;
        if c[3] == 0 {
            return [0; 4];
        }
        if r.map_tinted {
            let t = self.tint(r.tint, biome);
            c = [(c[0] as u16 * t[0] as u16 / 255) as u8, (c[1] as u16 * t[1] as u16 / 255) as u8, (c[2] as u16 * t[2] as u16 / 255) as u8, 255];
        }
        c[3] = 255;
        c
    }

    /// Mip chain for one asset layer: 5 levels (16..1 px) RGBA8.
    pub fn layer_mips(&self, layer: u16) -> Vec<Vec<u8>> {
        let mips = self.assets.mips();
        let mut out = Vec::with_capacity(mips.len());
        for (lvl, m) in mips.iter().enumerate() {
            let s = (16usize >> lvl).max(1);
            let bytes = s * s * 4;
            let off = layer as usize * bytes;
            out.push(m.get(off..off + bytes).map(|v| v.to_vec()).unwrap_or_else(|| vec![255; bytes]));
        }
        out
    }
}

impl BlockLooks for AssetLooks {
    fn render(&self, b: BlockId) -> &BlockRender {
        self.assets.block(b)
    }
    fn tint(&self, t: Tint, biome: BiomeId) -> [u8; 3] {
        match t {
            Tint::None => [255; 3],
            Tint::Fixed(c) => c,
            _ => {
                let bc = self.assets.biome_colors(&self.pack, biome);
                match t {
                    Tint::Grass => bc.grass,
                    Tint::Foliage => bc.foliage,
                    _ => bc.water,
                }
            }
        }
    }
    fn layer(&self, asset_layer: u16) -> u32 {
        self.resident.slot(asset_layer)
    }
    fn water_layer(&self) -> u16 {
        self.water
    }
}
