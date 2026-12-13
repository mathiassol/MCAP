//! 2D map renderer.
//!
//! A tile is 256x256 samples (+1 sample border on every side for hillshading) stored as a layer
//! of two texture arrays:
//! * `data`  (Rgba16Uint): r = biome id, g = terrain height, b = water surface height
//!   (0 = no water), a = flags. Heights are encoded as `(y + 2048) * 16`.
//! * `color` (Rgba8Unorm): exact top-block colour when known (alpha 0 = unknown).
//!
//! Everything visual (style, hillshade, water depth, contours, grid) is computed in the
//! fragment shader so switching styles never regenerates tiles.

use crate::wgpu;
use bytemuck::{Pod, Zeroable};
use std::collections::HashMap;

pub const TILE: u32 = 256;
pub const TILE_TEX: u32 = TILE + 2;
pub const TILE_TEXELS: usize = (TILE_TEX * TILE_TEX) as usize;
pub const MAX_LAYERS: u32 = 256;
pub const PALETTE_WIDTH: u32 = 4096;
/// Palette rows: 0 = biome map colour, 1 = natural ground colour, 2 = water colour, 3 = foliage.
pub const PALETTE_ROWS: u32 = 4;

pub const FLAG_EXACT: u16 = 1;
pub const FLAG_SNOW: u16 = 2;

#[inline]
pub fn encode_height(y: f32) -> u16 {
    ((y + 2048.0) * 16.0).clamp(1.0, 65535.0) as u16
}

/// CPU-side tile payload ready for upload.
pub struct TileData {
    /// `[biome, height, water, flags]` per texel, `TILE_TEX * TILE_TEX` entries.
    pub data: Vec<[u16; 4]>,
    /// Optional exact surface colour per texel.
    pub color: Option<Vec<[u8; 4]>>,
}

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
#[repr(u32)]
pub enum MapStyle {
    Biomes = 0,
    Terrain = 1,
    Mono = 2,
}

#[repr(C)]
#[derive(Copy, Clone, Pod, Zeroable)]
struct Uniforms {
    viewport: [f32; 2],
    px_per_block: f32,
    style: u32,
    sea_level: f32,
    relief: f32,
    flags: u32,
    min_h: f32,
    max_h: f32,
    hover_alpha: f32,
    _pad: [f32; 2],
    bg: [f32; 4],
}

#[repr(C)]
#[derive(Copy, Clone, Pod, Zeroable)]
pub struct TileInstance {
    /// Screen rect in physical pixels relative to the viewport: x0, y0, x1, y1.
    pub rect: [f32; 4],
    /// World block coordinate of the tile's first sample modulo 512 (for grid lines).
    pub origin_mod: [f32; 2],
    /// Blocks per sample.
    pub spacing: f32,
    pub layer: u32,
}

pub const MAPFLAG_CHUNK_GRID: u32 = 1;
pub const MAPFLAG_CONTOURS: u32 = 2;
pub const MAPFLAG_REGION_GRID: u32 = 4;

pub struct MapView {
    pub viewport_px: [f32; 2],
    pub px_per_block: f32,
    pub style: MapStyle,
    pub sea_level: f32,
    pub relief: f32,
    pub flags: u32,
    pub min_h: f32,
    pub max_h: f32,
    pub background: [f32; 4],
}

struct Slot {
    key: u64,
    last_used: u64,
}

pub struct MapRenderer {
    pipeline: wgpu::RenderPipeline,
    bind_group: wgpu::BindGroup,
    uniforms: wgpu::Buffer,
    instances: wgpu::Buffer,
    instance_cap: usize,
    instance_count: u32,
    data_tex: wgpu::Texture,
    color_tex: wgpu::Texture,
    palette_tex: wgpu::Texture,
    slots: Vec<Option<Slot>>,
    by_key: HashMap<u64, u32>,
    frame: u64,
    blank_color: Vec<[u8; 4]>,
}

impl MapRenderer {
    pub fn new(device: &wgpu::Device, target_format: wgpu::TextureFormat) -> Self {
        let mk_array = |label, format| {
            device.create_texture(&wgpu::TextureDescriptor {
                label: Some(label),
                size: wgpu::Extent3d { width: TILE_TEX, height: TILE_TEX, depth_or_array_layers: MAX_LAYERS },
                mip_level_count: 1,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                format,
                usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
                view_formats: &[],
            })
        };
        let data_tex = mk_array("map-data", wgpu::TextureFormat::Rgba16Uint);
        let color_tex = mk_array("map-color", wgpu::TextureFormat::Rgba8Unorm);
        let palette_tex = device.create_texture(&wgpu::TextureDescriptor {
            label: Some("map-palette"),
            size: wgpu::Extent3d { width: PALETTE_WIDTH, height: PALETTE_ROWS, depth_or_array_layers: 1 },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::Rgba8Unorm,
            usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
            view_formats: &[],
        });
        let uniforms = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("map-uniforms"),
            size: std::mem::size_of::<Uniforms>() as u64,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let instance_cap = 512;
        let instances = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("map-instances"),
            size: (instance_cap * std::mem::size_of::<TileInstance>()) as u64,
            usage: wgpu::BufferUsages::VERTEX | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });

        let tex_entry = |binding, sample_type| wgpu::BindGroupLayoutEntry {
            binding,
            visibility: wgpu::ShaderStages::FRAGMENT,
            ty: wgpu::BindingType::Texture {
                sample_type,
                view_dimension: if binding == 2 { wgpu::TextureViewDimension::D2 } else { wgpu::TextureViewDimension::D2Array },
                multisampled: false,
            },
            count: None,
        };
        let bgl = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("map-bgl"),
            entries: &[
                tex_entry(0, wgpu::TextureSampleType::Uint),
                tex_entry(1, wgpu::TextureSampleType::Float { filterable: false }),
                tex_entry(2, wgpu::TextureSampleType::Float { filterable: false }),
                wgpu::BindGroupLayoutEntry {
                    binding: 3,
                    visibility: wgpu::ShaderStages::VERTEX_FRAGMENT,
                    ty: wgpu::BindingType::Buffer {
                        ty: wgpu::BufferBindingType::Uniform,
                        has_dynamic_offset: false,
                        min_binding_size: None,
                    },
                    count: None,
                },
            ],
        });
        let view_arr = |t: &wgpu::Texture| {
            t.create_view(&wgpu::TextureViewDescriptor {
                dimension: Some(wgpu::TextureViewDimension::D2Array),
                ..Default::default()
            })
        };
        let bind_group = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("map-bg"),
            layout: &bgl,
            entries: &[
                wgpu::BindGroupEntry { binding: 0, resource: wgpu::BindingResource::TextureView(&view_arr(&data_tex)) },
                wgpu::BindGroupEntry { binding: 1, resource: wgpu::BindingResource::TextureView(&view_arr(&color_tex)) },
                wgpu::BindGroupEntry {
                    binding: 2,
                    resource: wgpu::BindingResource::TextureView(&palette_tex.create_view(&Default::default())),
                },
                wgpu::BindGroupEntry { binding: 3, resource: uniforms.as_entire_binding() },
            ],
        });
        let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("map-shader"),
            source: wgpu::ShaderSource::Wgsl(include_str!("map.wgsl").into()),
        });
        let layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("map-layout"),
            bind_group_layouts: &[Some(&bgl)],
            immediate_size: 0,
        });
        let pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("map-pipeline"),
            layout: Some(&layout),
            vertex: wgpu::VertexState {
                module: &shader,
                entry_point: Some("vs"),
                compilation_options: Default::default(),
                buffers: &[Some(wgpu::VertexBufferLayout {
                    array_stride: std::mem::size_of::<TileInstance>() as u64,
                    step_mode: wgpu::VertexStepMode::Instance,
                    attributes: &wgpu::vertex_attr_array![0 => Float32x4, 1 => Float32x2, 2 => Float32, 3 => Uint32],
                })],
            },
            fragment: Some(wgpu::FragmentState {
                module: &shader,
                entry_point: Some("fs"),
                compilation_options: Default::default(),
                targets: &[Some(wgpu::ColorTargetState {
                    format: target_format,
                    blend: None,
                    write_mask: wgpu::ColorWrites::ALL,
                })],
            }),
            primitive: wgpu::PrimitiveState { topology: wgpu::PrimitiveTopology::TriangleStrip, ..Default::default() },
            depth_stencil: None,
            multisample: wgpu::MultisampleState::default(),
            multiview_mask: None,
            cache: None,
        });
        MapRenderer {
            pipeline,
            bind_group,
            uniforms,
            instances,
            instance_cap,
            instance_count: 0,
            data_tex,
            color_tex,
            palette_tex,
            slots: (0..MAX_LAYERS).map(|_| None).collect(),
            by_key: HashMap::new(),
            frame: 0,
            blank_color: vec![[0, 0, 0, 0]; TILE_TEXELS],
        }
    }

    /// Replace palette row `row` (see [`PALETTE_ROWS`]) starting at biome id 0.
    pub fn set_palette_row(&self, queue: &wgpu::Queue, row: u32, colors: &[[u8; 4]]) {
        let n = colors.len().min(PALETTE_WIDTH as usize);
        if n == 0 {
            return;
        }
        queue.write_texture(
            wgpu::TexelCopyTextureInfo {
                texture: &self.palette_tex,
                mip_level: 0,
                origin: wgpu::Origin3d { x: 0, y: row, z: 0 },
                aspect: wgpu::TextureAspect::All,
            },
            bytemuck::cast_slice(&colors[..n]),
            wgpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(n as u32 * 4), rows_per_image: None },
            wgpu::Extent3d { width: n as u32, height: 1, depth_or_array_layers: 1 },
        );
    }

    pub fn has(&self, key: u64) -> bool {
        self.by_key.contains_key(&key)
    }

    /// Number of free layers (for upload throttling decisions).
    pub fn capacity(&self) -> u32 {
        MAX_LAYERS
    }

    /// Upload (or replace) a tile. Evicts the least recently drawn tile if full and returns
    /// the evicted tile's key.
    pub fn upload(&mut self, queue: &wgpu::Queue, key: u64, tile: &TileData) -> Option<u64> {
        let mut evicted = None;
        let layer = if let Some(&l) = self.by_key.get(&key) {
            l
        } else {
            let l = match self.slots.iter().position(Option::is_none) {
                Some(i) => i as u32,
                None => {
                    let (i, _) = self
                        .slots
                        .iter()
                        .enumerate()
                        .min_by_key(|(_, s)| s.as_ref().map(|s| s.last_used).unwrap_or(0))
                        .unwrap();
                    if let Some(old) = self.slots[i].take() {
                        self.by_key.remove(&old.key);
                        evicted = Some(old.key);
                    }
                    i as u32
                }
            };
            self.by_key.insert(key, l);
            l
        };
        self.slots[layer as usize] = Some(Slot { key, last_used: self.frame });
        let ext = wgpu::Extent3d { width: TILE_TEX, height: TILE_TEX, depth_or_array_layers: 1 };
        let origin = wgpu::Origin3d { x: 0, y: 0, z: layer };
        queue.write_texture(
            wgpu::TexelCopyTextureInfo { texture: &self.data_tex, mip_level: 0, origin, aspect: wgpu::TextureAspect::All },
            bytemuck::cast_slice(&tile.data),
            wgpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(TILE_TEX * 8), rows_per_image: None },
            ext,
        );
        let color = tile.color.as_deref().unwrap_or(&self.blank_color);
        queue.write_texture(
            wgpu::TexelCopyTextureInfo { texture: &self.color_tex, mip_level: 0, origin, aspect: wgpu::TextureAspect::All },
            bytemuck::cast_slice(color),
            wgpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(TILE_TEX * 4), rows_per_image: None },
            ext,
        );
        evicted
    }

    pub fn evict_all(&mut self) {
        self.slots.iter_mut().for_each(|s| *s = None);
        self.by_key.clear();
    }

    /// Layer of an uploaded tile; marks it as used this frame.
    pub fn touch(&mut self, key: u64) -> Option<u32> {
        let l = *self.by_key.get(&key)?;
        if let Some(s) = self.slots[l as usize].as_mut() {
            s.last_used = self.frame;
        }
        Some(l)
    }

    /// Set per-frame state. `tiles` must be ordered back-to-front (coarse fallbacks first).
    pub fn prepare(&mut self, device: &wgpu::Device, queue: &wgpu::Queue, view: &MapView, tiles: &[TileInstance]) {
        self.frame += 1;
        let u = Uniforms {
            viewport: view.viewport_px,
            px_per_block: view.px_per_block,
            style: view.style as u32,
            sea_level: view.sea_level,
            relief: view.relief,
            flags: view.flags,
            min_h: view.min_h,
            max_h: view.max_h,
            hover_alpha: 0.0,
            _pad: [0.0; 2],
            bg: view.background,
        };
        queue.write_buffer(&self.uniforms, 0, bytemuck::bytes_of(&u));
        if tiles.len() > self.instance_cap {
            self.instance_cap = tiles.len().next_power_of_two();
            self.instances = device.create_buffer(&wgpu::BufferDescriptor {
                label: Some("map-instances"),
                size: (self.instance_cap * std::mem::size_of::<TileInstance>()) as u64,
                usage: wgpu::BufferUsages::VERTEX | wgpu::BufferUsages::COPY_DST,
                mapped_at_creation: false,
            });
        }
        if !tiles.is_empty() {
            queue.write_buffer(&self.instances, 0, bytemuck::cast_slice(tiles));
        }
        self.instance_count = tiles.len() as u32;
    }

    pub fn paint(&self, pass: &mut wgpu::RenderPass<'static>) {
        if self.instance_count == 0 {
            return;
        }
        pass.set_pipeline(&self.pipeline);
        pass.set_bind_group(0, &self.bind_group, &[]);
        pass.set_vertex_buffer(0, self.instances.slice(..));
        pass.draw(0..4, 0..self.instance_count);
    }
}

/// Paint callback that draws whatever was prepared on the shared [`MapRenderer`].
pub struct MapPaint;

impl egui_wgpu::CallbackTrait for MapPaint {
    fn paint(
        &self,
        _info: egui::PaintCallbackInfo,
        pass: &mut wgpu::RenderPass<'static>,
        resources: &egui_wgpu::CallbackResources,
    ) {
        if let Some(r) = resources.get::<MapRenderer>() {
            r.paint(pass);
        }
    }
}
