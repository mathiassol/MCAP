//! mcap-assets: turns the Minecraft client jar (+ mod jars) into render-ready block data.
//!
//! [`AssetPack::load`] indexes the jars, parses every blockstate and the models it references,
//! decodes all referenced block textures into a 16x16 RGBA texture array (+ mips) and pre-bakes
//! every (model, rotation) combination. Per-[`BlockId`] [`BlockRender`]s are then assembled
//! lazily on first use and cached lock-free, so meshing threads can call [`AssetPack::block`]
//! concurrently. The texture array is final once `load` returns.
//!
//! Coordinates: quads are in block space `0..=1`; UVs in `0..=1` texture space (v down).

mod biome;
mod model;
mod rules;
mod source;
mod texture;

pub use biome::BiomeColors;
pub use texture::AlphaKind;

use anyhow::Result;
use mcap_core::{BiomeId, BlockId, DataPack, block};
use model::{Baked, RawBlockState, RawModel};
use parking_lot::RwLock;
use rayon::prelude::*;
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::OnceLock;
use std::time::{Duration, Instant};
use texture::{Colormap, TextureStore};

/// Texture layer edge length.
pub const TEXTURE_SIZE: u32 = 16;
/// Layer reserved for the missing (magenta/black) texture.
pub const MISSING_LAYER: u16 = 0;

/// Block face / axis direction. The discriminant is the index into [`BlockRender::faces`].
#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash, Default)]
#[repr(u8)]
pub enum Face {
    /// west
    NegX = 0,
    /// east
    PosX = 1,
    /// down
    NegY = 2,
    /// up
    #[default]
    PosY = 3,
    /// north
    NegZ = 4,
    /// south
    PosZ = 5,
}

impl Face {
    pub const ALL: [Face; 6] = [Face::NegX, Face::PosX, Face::NegY, Face::PosY, Face::NegZ, Face::PosZ];

    pub fn normal(self) -> [i32; 3] {
        match self {
            Face::NegX => [-1, 0, 0],
            Face::PosX => [1, 0, 0],
            Face::NegY => [0, -1, 0],
            Face::PosY => [0, 1, 0],
            Face::NegZ => [0, 0, -1],
            Face::PosZ => [0, 0, 1],
        }
    }

    pub(crate) fn normal_f(self) -> [f32; 3] {
        self.normal().map(|v| v as f32)
    }

    pub fn opposite(self) -> Face {
        Face::ALL[self as usize ^ 1]
    }

    pub fn from_name(s: &str) -> Option<Face> {
        Some(match s {
            "west" => Face::NegX,
            "east" => Face::PosX,
            "down" | "bottom" => Face::NegY,
            "up" | "top" => Face::PosY,
            "north" => Face::NegZ,
            "south" => Face::PosZ,
            _ => return None,
        })
    }
}

/// Unit-cube corners per face, in Minecraft's vertex order (counter-clockwise seen from outside).
/// Triangulate as (0,1,2), (0,2,3).
pub const FACE_CORNERS: [[[f32; 3]; 4]; 6] = [
    [[0., 1., 0.], [0., 0., 0.], [0., 0., 1.], [0., 1., 1.]], // -X
    [[1., 1., 1.], [1., 0., 1.], [1., 0., 0.], [1., 1., 0.]], // +X
    [[0., 0., 1.], [0., 0., 0.], [1., 0., 0.], [1., 0., 1.]], // -Y
    [[0., 1., 0.], [0., 1., 1.], [1., 1., 1.], [1., 1., 0.]], // +Y
    [[1., 1., 0.], [1., 0., 0.], [0., 0., 0.], [0., 1., 0.]], // -Z
    [[0., 1., 1.], [0., 0., 1.], [1., 0., 1.], [1., 1., 1.]], // +Z
];

/// Texture corners; vertex `k` of a cube face uses `CORNER_UV[(k + rot) % 4]`.
pub const CORNER_UV: [[f32; 2]; 4] = [[0., 0.], [0., 1.], [1., 1.], [1., 0.]];

/// Texture of one cube face.
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq)]
pub struct FaceTex {
    /// Texture array layer.
    pub layer: u16,
    /// Multiply by [`BlockRender::tint`].
    pub tinted: bool,
    /// UV rotation in quarter turns: vertex `k` of [`FACE_CORNERS`] uses `CORNER_UV[(k + rot) % 4]`.
    pub rot: u8,
}

impl FaceTex {
    /// UVs for the 4 vertices of [`FACE_CORNERS`].
    pub fn uvs(&self) -> [[f32; 2]; 4] {
        std::array::from_fn(|k| CORNER_UV[(k + self.rot as usize) % 4])
    }
}

/// One textured quad of a non-cube model.
#[derive(Clone, Debug, PartialEq)]
pub struct Quad {
    /// Vertex positions in block space (0..1, may slightly exceed for some models).
    pub pos: [[f32; 3]; 4],
    pub uv: [[f32; 2]; 4],
    pub layer: u16,
    pub tinted: bool,
    /// Skip this quad when the neighbour in this direction is an opaque full cube.
    pub cull: Option<Face>,
    /// Nearest axis direction (for directional shading / grouping).
    pub face: Face,
    /// Exact (unit) normal.
    pub normal: [f32; 3],
    /// Apply directional shading (model `shade`).
    pub shade: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Shape {
    /// Air, barrier, light, entity-only blocks (signs, banners, heads...).
    None,
    /// Full opaque-geometry unit cube; textures in [`BlockRender::faces`].
    Cube,
    /// Two diagonal planes (flowers, grass, saplings); texture in `faces[0]`.
    Cross,
    /// Fluid; still texture in all `faces`. Height comes from the `level` property.
    Liquid,
    /// Arbitrary model geometry.
    Custom(Vec<Quad>),
}

#[derive(Copy, Clone, Debug, PartialEq, Eq, Default)]
pub enum Tint {
    #[default]
    None,
    Grass,
    Foliage,
    Water,
    Fixed([u8; 3]),
}

#[derive(Clone, Debug, PartialEq)]
pub struct BlockRender {
    pub shape: Shape,
    /// Cube faces in [`Face`] order (-X,+X,-Y,+Y,-Z,+Z). For Custom: a representative texture per
    /// direction (LOD use); for Cross/Liquid: the plant / still texture everywhere.
    pub faces: [FaceTex; 6],
    pub tint: Tint,
    /// Does not fully occlude neighbours (non-cube shapes, alpha-tested or blended textures).
    pub transparent: bool,
    /// Needs alpha blending (water, ice, stained glass...).
    pub translucent: bool,
    /// Light emission 0..15.
    pub emissive: u8,
    /// Alpha-weighted average of the top texture, untinted. `[0;4]` for invisible blocks.
    pub map_color: [u8; 4],
    /// `map_color` should be multiplied by the biome colour selected by `tint`.
    pub map_tinted: bool,
}

impl BlockRender {
    fn none() -> BlockRender {
        BlockRender {
            shape: Shape::None,
            faces: [FaceTex::default(); 6],
            tint: Tint::None,
            transparent: true,
            translucent: false,
            emissive: 0,
            map_color: [0; 4],
            map_tinted: false,
        }
    }
}

/// Load diagnostics.
#[derive(Clone, Debug, Default)]
pub struct LoadStats {
    pub jars: usize,
    pub indexed_files: usize,
    pub blockstates: usize,
    pub models: usize,
    pub missing_models: usize,
    pub textures: usize,
    pub missing_textures: usize,
    pub baked: usize,
    pub t_index: Duration,
    pub t_blockstates: Duration,
    pub t_models: Duration,
    pub t_textures: Duration,
    pub t_bake: Duration,
    pub t_total: Duration,
}

struct StateDef {
    variants: Vec<(Vec<(String, String)>, u32)>,
    multipart: Vec<(Option<model::Cond>, u32)>,
}

pub struct AssetPack {
    states: HashMap<String, StateDef>,
    baked: Vec<Baked>,
    tex: TextureStore,
    mips: Vec<Vec<u8>>,
    grass_map: Option<Colormap>,
    foliage_map: Option<Colormap>,
    renders: Box<[OnceLock<Box<BlockRender>>]>,
    biome_cache: RwLock<HashMap<BiomeId, BiomeColors>>,
    stats: LoadStats,
}

fn blockstate_name(path: &str) -> Option<String> {
    // assets/<ns>/blockstates/<name>.json
    let rest = path.strip_prefix("assets/")?;
    let (ns, rest) = rest.split_once('/')?;
    let name = rest.strip_prefix("blockstates/")?.strip_suffix(".json")?;
    Some(format!("{ns}:{name}"))
}

/// Split a canonical state string into base name and properties.
fn parse_state(s: &str) -> (&str, Vec<(&str, &str)>) {
    match s.find('[') {
        Some(i) => {
            let inner = s[i + 1..].trim_end_matches(']');
            let props = inner.split(',').filter_map(|kv| kv.split_once('=')).collect();
            (&s[..i], props)
        }
        None => (s, Vec::new()),
    }
}

impl AssetPack {
    /// Load and layer jars (later jars override earlier ones). Pass the vanilla client jar first.
    pub fn load(jars: &[PathBuf]) -> Result<AssetPack> {
        let t0 = Instant::now();
        let mut stats = LoadStats { jars: jars.len(), ..Default::default() };
        let src = source::Sources::open(jars)?;
        stats.indexed_files = src.files.len();
        stats.t_index = t0.elapsed();

        // Blockstates.
        let t = Instant::now();
        let mut bs_paths: Vec<(&String, String)> =
            src.files.keys().filter_map(|p| blockstate_name(p).map(|n| (p, n))).collect();
        bs_paths.sort_by(|a, b| a.1.cmp(&b.1));
        let raw_states: Vec<(String, RawBlockState)> = bs_paths
            .par_iter()
            .map_init(|| src.handles(), |arcs, (path, name)| {
                let bytes = src.read_with(arcs, path)?;
                Some((name.clone(), model::parse_blockstate(&bytes)?))
            })
            .flatten()
            .collect();
        stats.blockstates = raw_states.len();
        stats.t_blockstates = t.elapsed();

        // Models (parent chains loaded wave by wave).
        let t = Instant::now();
        let mut models: HashMap<String, Option<RawModel>> = HashMap::new();
        let mut wanted: HashSet<String> = HashSet::new();
        // Models of invisible blocks (barrier, light) are not baked, so their sprites aren't loaded.
        let mut tex_models: HashSet<String> = HashSet::new();
        for (name, bs) in &raw_states {
            let visible = !rules::invisible(name);
            let all = bs.variants.iter().map(|(_, v)| v).chain(bs.multipart.iter().map(|(_, v)| v));
            for v in all {
                if visible {
                    tex_models.insert(v.model.clone());
                }
                wanted.insert(v.model.clone());
            }
        }
        let mut frontier: Vec<String> = wanted.iter().cloned().collect();
        while !frontier.is_empty() {
            let loaded: Vec<(String, Option<RawModel>)> = frontier
                .par_iter()
                .map_init(|| src.handles(), |arcs, id| {
                    let m = src.read_with(arcs, &model::model_path(id)).and_then(|b| model::parse_model(&b));
                    (id.clone(), m)
                })
                .collect();
            let mut next = HashSet::new();
            for (id, m) in loaded {
                if let Some(p) = m.as_ref().and_then(|m| m.parent.as_ref()) {
                    if !models.contains_key(p) && !p.starts_with("minecraft:builtin/") {
                        next.insert(p.clone());
                    }
                }
                models.insert(id, m);
            }
            next.retain(|p| !models.contains_key(p));
            frontier = next.into_iter().collect();
        }
        stats.models = models.values().filter(|m| m.is_some()).count();
        stats.missing_models = models.len() - stats.models;
        stats.t_models = t.elapsed();

        // Textures referenced by any blockstate model, plus fluids and colormaps.
        let t = Instant::now();
        let mut tex_names: HashSet<String> = HashSet::new();
        for id in &tex_models {
            if let Some(r) = model::resolve(&models, id) {
                tex_names.extend(r.all_textures());
            }
        }
        for t in ["minecraft:block/water_still", "minecraft:block/lava_still"] {
            tex_names.insert(t.to_string());
        }
        let mut tex_list: Vec<String> = tex_names.into_iter().collect();
        tex_list.sort();
        let decoded: Vec<(String, Option<texture::Decoded>)> = tex_list
            .into_par_iter()
            .map_init(|| src.handles(), |arcs, name| {
                let p = model::texture_path(&name);
                let d = src.read_with(arcs, &p).and_then(|png| {
                    let meta = src.read_with(arcs, &format!("{p}.mcmeta"));
                    texture::decode(&png, meta.as_deref())
                });
                (name, d)
            })
            .collect();
        let mut tex = TextureStore::new();
        for (name, d) in decoded {
            match d {
                Some(d) => {
                    tex.insert(name, d);
                }
                None => stats.missing_textures += 1,
            }
        }
        stats.textures = tex.layers.len() - 1;
        let (grass_map, foliage_map) = {
            let mut arcs = src.handles();
            let g = src
                .read_with(&mut arcs, "assets/minecraft/textures/colormap/grass.png")
                .and_then(|b| texture::decode_colormap(&b));
            let f = src
                .read_with(&mut arcs, "assets/minecraft/textures/colormap/foliage.png")
                .and_then(|b| texture::decode_colormap(&b));
            (g, f)
        };
        stats.t_textures = t.elapsed();

        // Bake every distinct (model, x, y, uvlock).
        let t = Instant::now();
        let mut baked: Vec<Baked> = Vec::new();
        let mut bake_idx: HashMap<(String, i32, i32, bool), u32> = HashMap::new();
        let mut bake_one = |v: &model::RawVariant, tex: &mut TextureStore| -> u32 {
            let key = (v.model.clone(), v.x, v.y, v.uvlock);
            if let Some(&i) = bake_idx.get(&key) {
                return i;
            }
            let b = match model::resolve(&models, &v.model) {
                Some(r) => model::bake(&r, v.x, v.y, v.uvlock, tex),
                None => Baked::default(),
            };
            let i = baked.len() as u32;
            baked.push(b);
            bake_idx.insert(key, i);
            i
        };
        let mut states = HashMap::with_capacity(raw_states.len());
        for (name, bs) in raw_states {
            let variants = bs.variants.iter().map(|(p, v)| (p.clone(), bake_one(v, &mut tex))).collect();
            let multipart = bs.multipart.iter().map(|(c, v)| (c.clone(), bake_one(v, &mut tex))).collect();
            states.insert(name, StateDef { variants, multipart });
        }
        stats.baked = baked.len();
        let mips = tex.build_mips();
        stats.t_bake = t.elapsed();
        stats.t_total = t0.elapsed();

        let renders: Box<[OnceLock<Box<BlockRender>>]> = (0..=u16::MAX as usize).map(|_| OnceLock::new()).collect();
        Ok(AssetPack {
            states,
            baked,
            tex,
            mips,
            grass_map,
            foliage_map,
            renders,
            biome_cache: RwLock::new(HashMap::new()),
            stats,
        })
    }

    pub fn stats(&self) -> &LoadStats {
        &self.stats
    }

    /// Render description for a block state (resolved once, then cached; thread-safe).
    pub fn block(&self, id: BlockId) -> &BlockRender {
        self.renders[id.0 as usize].get_or_init(|| Box::new(self.resolve_state(block::name(id))))
    }

    /// Resolve a canonical state string without interning or caching it (tools / previews).
    pub fn resolve_uncached(&self, state: &str) -> BlockRender {
        self.resolve_state(state)
    }

    /// 2D map colour (untinted; multiply by the biome colour when `block(id).map_tinted`).
    pub fn map_color(&self, id: BlockId) -> [u8; 4] {
        self.block(id).map_color
    }

    /// `(layer size, layers)`; layer 0 is the missing texture. Final after `load`.
    pub fn texture_layers(&self) -> (u32, &[[u8; 16 * 16 * 4]]) {
        (TEXTURE_SIZE, &self.tex.layers)
    }

    /// Mip chain: `mips()[level]` holds every layer at `16 >> level` px (level 0..=4),
    /// layer-major RGBA8, alpha-weighted box filtered.
    pub fn mips(&self) -> &[Vec<u8>] {
        &self.mips
    }

    /// Alpha classification of a texture layer.
    pub fn layer_alpha(&self, layer: u16) -> AlphaKind {
        self.tex.alpha.get(layer as usize).copied().unwrap_or(AlphaKind::Opaque)
    }

    /// Alpha-weighted average colour of a layer.
    pub fn layer_average(&self, layer: u16) -> [u8; 4] {
        self.tex.avg.get(layer as usize).copied().unwrap_or([0; 4])
    }

    /// Layer of a sprite id like `minecraft:block/stone`, if loaded.
    pub fn texture_layer(&self, sprite: &str) -> Option<u16> {
        self.tex.get(&model::norm_id(sprite))
    }

    /// All block names with a blockstate file (e.g. `minecraft:stone`), sorted.
    pub fn block_names(&self) -> Vec<&str> {
        let mut v: Vec<&str> = self.states.keys().map(String::as_str).collect();
        v.sort();
        v
    }

    /// Representative canonical states for a block: one per `variants` key, plus the bare
    /// name for multipart blocks. (Full property domains live in game code, not assets.)
    pub fn sample_states(&self, name: &str) -> Vec<String> {
        let Some(def) = self.states.get(name) else { return vec![] };
        let mut out: Vec<String> = def
            .variants
            .iter()
            .map(|(props, _)| {
                let p: Vec<(&str, &str)> = props.iter().map(|(k, v)| (k.as_str(), v.as_str())).collect();
                block::state_string(name, &p)
            })
            .collect();
        if !def.multipart.is_empty() || out.is_empty() {
            out.push(name.to_string());
        }
        out.sort();
        out.dedup();
        out
    }

    /// Biome colours (cached per biome; assumes one DataPack per AssetPack).
    pub fn biome_colors(&self, datapack: &DataPack, biome: BiomeId) -> BiomeColors {
        if let Some(c) = self.biome_cache.read().get(&biome) {
            return *c;
        }
        let c = biome::compute(datapack, biome, self.grass_map.as_ref(), self.foliage_map.as_ref());
        self.biome_cache.write().insert(biome, c);
        c
    }

    // ------------------------------------------------------------ resolution

    fn resolve_state(&self, state: &str) -> BlockRender {
        let (base, props) = parse_state(state);
        if rules::invisible(base) {
            let mut r = BlockRender::none();
            r.emissive = rules::emissive(base, &props);
            return r;
        }
        let Some(def) = self.states.get(base) else {
            return self.unknown_block(base, &props);
        };
        let mut parts: Vec<u32> = Vec::new();
        if let Some(&i) = model::select_variant(&def.variants, &props) {
            parts.push(i);
        }
        for (cond, i) in &def.multipart {
            if cond.as_ref().is_none_or(|c| c.eval(&props)) {
                parts.push(*i);
            }
        }
        let tint = rules::tint(base, &props);
        let mut r = self.assemble(base, &parts, tint);
        r.emissive = rules::emissive(base, &props);
        r
    }

    fn assemble(&self, base: &str, parts: &[u32], tint: Tint) -> BlockRender {
        let tinted_ok = tint != Tint::None;
        let fix = |f: FaceTex| FaceTex { tinted: f.tinted && tinted_ok, ..f };
        let baked: Vec<&Baked> = parts.iter().map(|&i| &self.baked[i as usize]).collect();
        let render_type = baked.iter().find_map(|b| b.render_type.as_deref());
        let rt_translucent = render_type.is_some_and(|r| r.contains("translucent"));
        let rt_cutout = render_type.is_some_and(|r| r.contains("cutout"));
        let mut r = BlockRender { tint, ..BlockRender::none() };

        if baked.len() == 1 && baked[0].cube.is_some() {
            let faces = baked[0].cube.unwrap().map(fix);
            let kinds = faces.map(|f| self.layer_alpha(f.layer));
            r.shape = Shape::Cube;
            r.faces = faces;
            r.translucent = rt_translucent || kinds.contains(&AlphaKind::Translucent);
            r.transparent = r.translucent || rt_cutout || kinds.iter().any(|k| *k != AlphaKind::Opaque);
            let top = faces[Face::PosY as usize];
            self.set_map_color(&mut r, base, top.layer, top.tinted);
            return r;
        }
        if baked.len() == 1 && baked[0].cross.is_some() {
            let f = fix(baked[0].cross.unwrap());
            r.shape = Shape::Cross;
            r.faces = [f; 6];
            r.translucent = rt_translucent || self.layer_alpha(f.layer) == AlphaKind::Translucent;
            self.set_map_color(&mut r, base, f.layer, f.tinted);
            return r;
        }

        let quads: Vec<Quad> = baked
            .iter()
            .flat_map(|b| b.quads.iter())
            .map(|q| Quad { tinted: q.tinted && tinted_ok, ..q.clone() })
            .collect();
        let particle = baked.iter().find(|b| b.particle != 0);

        if quads.is_empty() {
            // Element-less model: fluid, block-entity, or code-rendered.
            let pname = particle.and_then(|b| b.particle_name.as_deref()).unwrap_or("");
            let player = particle.map_or(0, |b| b.particle);
            let (_, n) = rules::split(base);
            let fluid = matches!(base, "minecraft:water" | "minecraft:lava" | "minecraft:bubble_column")
                || (!pname.is_empty() && (pname.contains("_still") || pname.contains("_flow") || pname.contains("fluid/")));
            if fluid {
                let still = match base {
                    "minecraft:water" | "minecraft:bubble_column" => self.tex.get("minecraft:block/water_still").unwrap_or(player),
                    "minecraft:lava" => self.tex.get("minecraft:block/lava_still").unwrap_or(player),
                    _ => player,
                };
                let f = FaceTex { layer: still, tinted: tint == Tint::Water, rot: 0 };
                r.shape = Shape::Liquid;
                r.faces = [f; 6];
                r.translucent = base != "minecraft:lava" && !n.contains("lava");
                self.set_map_color(&mut r, base, still, f.tinted);
                return r;
            }
            if let Some((from, to)) = rules::entity_box(base) {
                let f = FaceTex { layer: player, tinted: false, rot: 0 };
                r.faces = [f; 6];
                r.shape = Shape::Custom(box_quads(from, to, player));
                self.set_map_color(&mut r, base, player, false);
                return r;
            }
            if !base.starts_with("minecraft:") && player != 0 {
                // Modded code-rendered block: approximate with a particle-textured cube.
                let f = FaceTex { layer: player, tinted: false, rot: 0 };
                r.shape = Shape::Cube;
                r.faces = [f; 6];
                r.transparent = self.layer_alpha(player) != AlphaKind::Opaque;
                r.translucent = self.layer_alpha(player) == AlphaKind::Translucent;
                self.set_map_color(&mut r, base, player, false);
                return r;
            }
            return r; // None
        }

        // Custom geometry.
        let mut faces = [FaceTex { layer: particle.map_or(0, |b| b.particle), tinted: false, rot: 0 }; 6];
        let mut have = [false; 6];
        for q in &quads {
            let i = q.face as usize;
            if !have[i] {
                have[i] = true;
                faces[i] = FaceTex { layer: q.layer, tinted: q.tinted, rot: 0 };
            }
        }
        // Map colour: area-weighted average of up-facing quads (all quads if none face up).
        let up: Vec<&Quad> = quads.iter().filter(|q| q.normal[1] > 0.5).collect();
        let set: Vec<&Quad> = if up.is_empty() { quads.iter().collect() } else { up };
        let (mut acc, mut wsum, mut tinted_area) = ([0f32; 4], 0f32, 0f32);
        for q in &set {
            let a = model::quad_area(q).max(1e-6);
            let c = self.layer_average(q.layer);
            for k in 0..4 {
                acc[k] += c[k] as f32 * a;
            }
            wsum += a;
            if q.tinted {
                tinted_area += a;
            }
        }
        r.faces = faces;
        r.translucent = rt_translucent || quads.iter().any(|q| self.layer_alpha(q.layer) == AlphaKind::Translucent);
        if set.iter().all(|q| q.layer == 0) {
            r.map_color = rules::name_color(base);
        } else {
            r.map_color = acc.map(|v| (v / wsum).round() as u8);
            r.map_tinted = tinted_area * 2.0 > wsum;
        }
        r.shape = Shape::Custom(quads);
        r
    }

    fn set_map_color(&self, r: &mut BlockRender, base: &str, layer: u16, tinted: bool) {
        if layer == MISSING_LAYER {
            r.map_color = rules::name_color(base);
            r.map_tinted = false;
        } else {
            r.map_color = self.layer_average(layer);
            r.map_tinted = tinted;
        }
    }

    /// Block without a blockstate file: guess textures by name, else a missing-texture cube
    /// with a name-derived map colour.
    fn unknown_block(&self, base: &str, props: &[(&str, &str)]) -> BlockRender {
        let (ns, n) = rules::split(base);
        let find = |suffix: &str| {
            ["block", "blocks"].iter().find_map(|dir| self.tex.get(&format!("{ns}:{dir}/{n}{suffix}")))
        };
        let side = find("").or_else(|| find("_side"));
        let top = find("_top").or(side);
        let mut r = BlockRender { shape: Shape::Cube, transparent: false, ..BlockRender::none() };
        r.emissive = rules::emissive(base, props);
        match (side, top) {
            (Some(s), Some(t)) => {
                let fs = FaceTex { layer: s, tinted: false, rot: 0 };
                r.faces = [fs; 6];
                r.faces[Face::PosY as usize].layer = t;
                r.faces[Face::NegY as usize].layer = find("_bottom").unwrap_or(t);
                r.transparent = r.faces.iter().any(|f| self.layer_alpha(f.layer) != AlphaKind::Opaque);
                self.set_map_color(&mut r, base, t, false);
            }
            _ => {
                r.map_color = rules::name_color(base);
                r.transparent = r.map_color[3] < 255;
            }
        }
        r
    }
}

/// Six quads of an axis-aligned box (0..16 units) with one texture.
fn box_quads(from: [f32; 3], to: [f32; 3], layer: u16) -> Vec<Quad> {
    Face::ALL
        .iter()
        .map(|&f| {
            let c = FACE_CORNERS[f as usize];
            let pos: [[f32; 3]; 4] =
                std::array::from_fn(|k| std::array::from_fn(|a| if c[k][a] == 0.0 { from[a] } else { to[a] } / 16.0));
            let full = (0..3).all(|a| from[a] == 0.0 && to[a] == 16.0);
            Quad {
                pos,
                uv: CORNER_UV,
                layer,
                tinted: false,
                cull: full.then_some(f),
                face: f,
                normal: f.normal_f(),
                shade: true,
            }
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn state_parsing() {
        let (b, p) = parse_state("minecraft:oak_log[axis=y]");
        assert_eq!(b, "minecraft:oak_log");
        assert_eq!(p, vec![("axis", "y")]);
    }

    #[test]
    fn face_tex_uvs() {
        let f = FaceTex { layer: 1, tinted: false, rot: 1 };
        assert_eq!(f.uvs()[0], CORNER_UV[1]);
    }
}
