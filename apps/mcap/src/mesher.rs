//! Chunk → GPU mesh using real block models from the game's assets.
//!
//! Face culling against neighbours (incl. adjacent chunks), smooth per-vertex ambient
//! occlusion with diagonal flipping, biome tints, cross plants, liquids with lowered surfaces
//! (incl. waterlogged blocks), and arbitrary model quads (slabs, stairs, fences...).

use mcap_assets::{BlockRender, FACE_CORNERS, Shape, Tint};
use mcap_core::{BiomeId, BlockId, ChunkColumn, block};
use mcap_render::world::{BlockVertex, ChunkMeshData};

/// Supplies block appearance, biome tints and GPU texture slots.
pub trait BlockLooks: Send + Sync {
    fn render(&self, b: BlockId) -> &BlockRender;
    fn tint(&self, t: Tint, biome: BiomeId) -> [u8; 3];
    /// GPU texture-array slot for an asset texture layer (assigned on demand).
    fn layer(&self, asset_layer: u16) -> u32;
    /// Asset layer of the still water texture.
    fn water_layer(&self) -> u16;
}

/// 3x3 neighbourhood of chunks; `center` is index 4.
pub struct Neighborhood<'a> {
    pub chunks: [Option<&'a ChunkColumn>; 9],
}

impl<'a> Neighborhood<'a> {
    #[inline]
    fn get(&self, x: i32, y: i32, z: i32) -> BlockId {
        let cx = (x >> 4) + 1;
        let cz = (z >> 4) + 1;
        match self.chunks[(cz * 3 + cx) as usize] {
            Some(c) => c.get((x & 15) as usize, y, (z & 15) as usize),
            None => block::STONE,
        }
    }
}

#[derive(Copy, Clone, PartialEq, Eq)]
enum Class {
    Air,
    /// Opaque full cube — occludes neighbours and casts AO.
    Solid,
    Other,
}

struct Info {
    class: Class,
    water: bool,
}

const DIRS: [[i32; 3]; 6] = [[-1, 0, 0], [1, 0, 0], [0, -1, 0], [0, 1, 0], [0, 0, -1], [0, 0, 1]];

pub fn mesh_chunk(n: &Neighborhood, looks: &dyn BlockLooks) -> ChunkMeshData {
    let c = n.chunks[4].expect("center chunk");
    let mut out = ChunkMeshData { min_y: f32::MAX, max_y: f32::MIN, ..Default::default() };
    let mut info_cache: Vec<Option<Info>> = (0..block::count() + 256).map(|_| None).collect();
    let mut info = |b: BlockId| -> (Class, bool) {
        let i = b.0 as usize;
        let compute = || {
            if block::is_air(b) {
                return Info { class: Class::Air, water: false };
            }
            let r = looks.render(b);
            let name = block::name(b);
            let water = matches!(r.shape, Shape::Liquid) && name.starts_with("minecraft:water")
                || name.contains("waterlogged=true")
                || matches!(block::base_name(b), "minecraft:seagrass" | "minecraft:tall_seagrass" | "minecraft:kelp" | "minecraft:kelp_plant" | "minecraft:bubble_column");
            let class = match r.shape {
                Shape::None => {
                    if water {
                        Class::Other
                    } else {
                        Class::Air
                    }
                }
                Shape::Cube if !r.transparent => Class::Solid,
                _ => Class::Other,
            };
            Info { class, water }
        };
        if i < info_cache.len() {
            let v = info_cache[i].get_or_insert_with(compute);
            (v.class, v.water)
        } else {
            let v = compute();
            (v.class, v.water)
        }
    };
    let mut tints: std::collections::HashMap<(u8, u16), [u8; 3]> = Default::default();
    let mut tint_of = |t: Tint, biome: BiomeId| -> [u8; 3] {
        let k = match t {
            Tint::None => return [255; 3],
            Tint::Fixed(c) => return c,
            Tint::Grass => 1,
            Tint::Foliage => 2,
            Tint::Water => 3,
        };
        *tints.entry((k, biome.0)).or_insert_with(|| looks.tint(t, biome))
    };
    let water_layer = looks.layer(looks.water_layer());

    for (si, sec) in c.sections.iter().enumerate() {
        if sec.is_air() {
            continue;
        }
        let base_y = c.min_y + si as i32 * 16;
        for ly in 0..16 {
            let y = base_y + ly;
            for z in 0..16i32 {
                for x in 0..16i32 {
                    let b = sec.get(x as usize, ly as usize, z as usize);
                    let (class, is_water) = info(b);
                    if class == Class::Air {
                        continue;
                    }
                    let r = looks.render(b);
                    let biome = c.biome_at_quart((x >> 2) as usize, y >> 2, (z >> 2) as usize);
                    let mut touched = false;

                    // Water (incl. waterlogged): faces against non-water, non-solid neighbours.
                    if is_water {
                        let wt = tint_of(Tint::Water, biome);
                        let (ac, aw) = info(n.get(x, y + 1, z));
                        let lowered = !aw && ac != Class::Solid;
                        for f in 0..6 {
                            let d = DIRS[f];
                            let (nc, nw) = info(n.get(x + d[0], y + d[1], z + d[2]));
                            if nw || nc == Class::Solid {
                                continue;
                            }
                            emit_cube_face(&mut out.translucent, n, &mut info, x, y, z, f, water_layer, 0, wt, false, lowered);
                            touched = true;
                        }
                    }

                    let tint = tint_of(r.tint, biome);
                    match &r.shape {
                        Shape::None => {}
                        Shape::Liquid => {
                            if !is_water {
                                // Lava and modded fluids.
                                let (ac, _) = info(n.get(x, y + 1, z));
                                let lowered = ac == Class::Air;
                                for f in 0..6 {
                                    let d = DIRS[f];
                                    let nb = n.get(x + d[0], y + d[1], z + d[2]);
                                    let (nc, _) = info(nb);
                                    if nc == Class::Solid || nb == b {
                                        continue;
                                    }
                                    let ft = r.faces[f];
                                    let target = if r.translucent { &mut out.translucent } else { &mut out.opaque };
                                    emit_cube_face(target, n, &mut info, x, y, z, f, looks.layer(ft.layer), ft.rot, [255; 3], false, lowered);
                                    touched = true;
                                }
                            }
                        }
                        Shape::Cube => {
                            for f in 0..6 {
                                let d = DIRS[f];
                                let nb = n.get(x + d[0], y + d[1], z + d[2]);
                                let (nc, _) = info(nb);
                                if nc == Class::Solid || (r.transparent && nb == b) {
                                    continue;
                                }
                                let ft = r.faces[f];
                                let col = if ft.tinted { tint } else { [255; 3] };
                                let target = if r.translucent {
                                    &mut out.translucent
                                } else if r.transparent {
                                    &mut out.cutout
                                } else {
                                    &mut out.opaque
                                };
                                emit_cube_face(target, n, &mut info, x, y, z, f, looks.layer(ft.layer), ft.rot, col, true, false);
                                touched = true;
                            }
                        }
                        Shape::Cross => {
                            let ft = r.faces[0];
                            let col = if ft.tinted || r.tint != Tint::None { tint } else { [255; 3] };
                            emit_cross(&mut out.cutout, x, y, z, looks.layer(ft.layer), col);
                            touched = true;
                        }
                        Shape::Custom(quads) => {
                            let target = if r.translucent { &mut out.translucent } else { &mut out.cutout };
                            for q in quads {
                                if let Some(cf) = q.cull {
                                    let d = DIRS[cf as usize];
                                    if info(n.get(x + d[0], y + d[1], z + d[2])).0 == Class::Solid {
                                        continue;
                                    }
                                }
                                let col = if q.tinted { tint } else { [255; 3] };
                                let layer = looks.layer(q.layer);
                                let normal = if q.shade { q.face as u8 } else { 3 | 0x80 };
                                let lx = (x & 15) as f32;
                                let lz = (z & 15) as f32;
                                for i in 0..4 {
                                    target.push(BlockVertex {
                                        pos: [lx + q.pos[i][0], y as f32 + q.pos[i][1], lz + q.pos[i][2]],
                                        uv: [uv8(q.uv[i][0]), uv8(q.uv[i][1])],
                                        normal,
                                        ao: 3,
                                        layer,
                                        tint: [col[0], col[1], col[2], 255],
                                    });
                                }
                                touched = true;
                            }
                        }
                    }
                    if touched {
                        out.min_y = out.min_y.min(y as f32);
                        out.max_y = out.max_y.max(y as f32 + 1.0);
                    }
                }
            }
        }
    }
    if out.min_y > out.max_y {
        out.min_y = 0.0;
        out.max_y = 0.0;
    }
    out
}

#[inline]
fn uv8(v: f32) -> u8 {
    (v * 16.0).round().clamp(0.0, 255.0) as u8
}

const CORNER_UV: [[f32; 2]; 4] = mcap_assets::CORNER_UV;

#[allow(clippy::too_many_arguments)]
fn emit_cube_face(
    out: &mut Vec<BlockVertex>,
    n: &Neighborhood,
    info: &mut impl FnMut(BlockId) -> (Class, bool),
    x: i32,
    y: i32,
    z: i32,
    f: usize,
    layer: u32,
    rot: u8,
    col: [u8; 3],
    ao_enabled: bool,
    lowered: bool,
) {
    let d = DIRS[f];
    let mut solid = |dx: i32, dy: i32, dz: i32| -> bool { info(n.get(x + dx, y + dy, z + dz)).0 == Class::Solid };
    let mut verts = [BlockVertex::default(); 4];
    let mut aos = [3u8; 4];
    for (i, corner) in FACE_CORNERS[f].iter().enumerate() {
        let mut py = y as f32 + corner[1];
        if lowered && corner[1] > 0.5 {
            py -= 0.125;
        }
        let ao = if ao_enabled {
            let sx = if corner[0] > 0.5 { 1 } else { -1 };
            let sy = if corner[1] > 0.5 { 1 } else { -1 };
            let sz = if corner[2] > 0.5 { 1 } else { -1 };
            let (a, b, cc) = match f {
                0 | 1 => (solid(d[0], sy, 0), solid(d[0], 0, sz), solid(d[0], sy, sz)),
                2 | 3 => (solid(sx, d[1], 0), solid(0, d[1], sz), solid(sx, d[1], sz)),
                _ => (solid(sx, 0, d[2]), solid(0, sy, d[2]), solid(sx, sy, d[2])),
            };
            if a && b { 0 } else { 3 - (a as u8 + b as u8 + cc as u8) }
        } else {
            3
        };
        aos[i] = ao;
        let uv = CORNER_UV[(i + rot as usize) % 4];
        verts[i] = BlockVertex {
            pos: [(x & 15) as f32 + corner[0], py, (z & 15) as f32 + corner[2]],
            uv: [uv8(uv[0]), uv8(uv[1])],
            normal: f as u8,
            ao,
            layer,
            tint: [col[0], col[1], col[2], 255],
        };
    }
    // Flip the quad diagonal to avoid AO anisotropy artefacts (keeps winding).
    if aos[0] as u16 + aos[2] as u16 >= aos[1] as u16 + aos[3] as u16 {
        out.extend_from_slice(&verts);
    } else {
        out.extend_from_slice(&[verts[1], verts[2], verts[3], verts[0]]);
    }
}

fn emit_cross(out: &mut Vec<BlockVertex>, x: i32, y: i32, z: i32, layer: u32, col: [u8; 3]) {
    let lx = (x & 15) as f32;
    let lz = (z & 15) as f32;
    let yf = y as f32;
    let a = 0.146;
    let b = 0.854;
    let quads = [
        [[a, 1.0, a], [a, 0.0, a], [b, 0.0, b], [b, 1.0, b]],
        [[b, 1.0, a], [b, 0.0, a], [a, 0.0, b], [a, 1.0, b]],
    ];
    for q in quads {
        for i in 0..4 {
            out.push(BlockVertex {
                pos: [lx + q[i][0], yf + q[i][1], lz + q[i][2]],
                uv: [uv8(CORNER_UV[i][0]), uv8(CORNER_UV[i][1])],
                normal: 3 | 0x80,
                ao: 3,
                layer,
                tint: [col[0], col[1], col[2], 255],
            });
        }
    }
}
