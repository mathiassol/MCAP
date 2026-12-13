//! 3D voxel world renderer.
//!
//! * Chunk meshes are built on worker threads by the app (see [`BlockVertex`]) and uploaded
//!   here; positions are chunk-local and each draw gets a camera-relative chunk offset through a
//!   dynamic uniform, so precision is perfect anywhere in a 30M-block world.
//! * Three passes: opaque + alpha-tested (leaves, plants) with depth write, then translucent
//!   water/glass with blending. Sky is a procedural gradient + sun drawn first.
//! * Rendered into a 4x MSAA target with depth, resolved, then composited into the UI pass.

use crate::wgpu;
use bytemuck::{Pod, Zeroable};
use glam::{DVec3, Mat4, Vec3};
use std::collections::HashMap;

pub const SAMPLES: u32 = 4;
const COLOR_FORMAT: wgpu::TextureFormat = wgpu::TextureFormat::Rgba16Float;
const DEPTH_FORMAT: wgpu::TextureFormat = wgpu::TextureFormat::Depth32Float;
const CHUNK_UNIFORM_STRIDE: u64 = 256;

/// 24-byte packed vertex.
#[repr(C)]
#[derive(Copy, Clone, Pod, Zeroable, Debug, Default)]
pub struct BlockVertex {
    /// Chunk-local position (x,z in 0..16, y absolute).
    pub pos: [f32; 3],
    /// UV in 1/16 texel units (0..=16 per face), packed u8.
    pub uv: [u8; 2],
    /// Face normal index 0..6 (-X,+X,-Y,+Y,-Z,+Z) | 0x80 for "no directional shading" (cross plants).
    pub normal: u8,
    /// Ambient occlusion 0 (dark) ..= 3 (open).
    pub ao: u8,
    pub layer: u32,
    /// Tint colour (sRGB) and per-vertex sky/light factor in alpha.
    pub tint: [u8; 4],
}

#[derive(Default)]
pub struct ChunkMeshData {
    pub opaque: Vec<BlockVertex>,
    /// Alpha-tested geometry (leaves, plants, glass panes...).
    pub cutout: Vec<BlockVertex>,
    pub translucent: Vec<BlockVertex>,
    pub min_y: f32,
    pub max_y: f32,
}

/// Vertex of the distant low-detail terrain heightfield.
#[repr(C)]
#[derive(Copy, Clone, Pod, Zeroable, Debug, Default)]
pub struct FarVertex {
    /// Position relative to the far grid origin.
    pub pos: [f32; 3],
    /// Pre-shaded sRGB colour.
    pub color: [u8; 4],
}

struct FarMesh {
    vb: wgpu::Buffer,
    ib: wgpu::Buffer,
    indices: u32,
    origin: (f64, f64),
}

struct GpuMesh {
    vb: wgpu::Buffer,
    /// Quad counts per pass (6 indices each): opaque, cutout, translucent; contiguous in `vb`.
    counts: [u32; 3],
    min_y: f32,
    max_y: f32,
}

#[repr(C)]
#[derive(Copy, Clone, Pod, Zeroable)]
struct Globals {
    view_proj: [[f32; 4]; 4],
    inv_view_proj: [[f32; 4]; 4],
    sun_dir: [f32; 4],
    sky_top: [f32; 4],
    sky_horizon: [f32; 4],
    fog: [f32; 4], // start, end, time, _
}

#[repr(C)]
#[derive(Copy, Clone, Pod, Zeroable)]
struct ChunkUniform {
    offset: [f32; 4],
    _pad: [f32; 60],
}

pub struct Camera {
    pub pos: DVec3,
    pub yaw: f32,
    pub pitch: f32,
    pub fov_y: f32,
}

impl Camera {
    pub fn forward(&self) -> Vec3 {
        Vec3::new(-self.yaw.sin() * self.pitch.cos(), self.pitch.sin(), -self.yaw.cos() * self.pitch.cos())
    }
}

pub struct SceneParams {
    /// Max distance (blocks) at which chunk meshes are drawn.
    pub chunk_dist: f32,
    /// Radius (blocks) around the camera where the far terrain is cut away for real chunks.
    pub far_hole: f32,
    pub sun_dir: Vec3,
    pub sky_top: [f32; 3],
    pub sky_horizon: [f32; 3],
    pub fog_start: f32,
    pub fog_end: f32,
    pub time: f32,
}

pub struct WorldRenderer {
    opaque: wgpu::RenderPipeline,
    cutout: wgpu::RenderPipeline,
    translucent: wgpu::RenderPipeline,
    sky: wgpu::RenderPipeline,
    blit: wgpu::RenderPipeline,
    far_pipeline: wgpu::RenderPipeline,
    far: Option<FarMesh>,
    far_slot: Option<u32>,
    globals: wgpu::Buffer,
    chunk_uniforms: wgpu::Buffer,
    chunk_uniform_cap: u64,
    globals_bg: wgpu::BindGroup,
    chunk_bg: wgpu::BindGroup,
    chunk_bgl: wgpu::BindGroupLayout,
    tex_bgl: wgpu::BindGroupLayout,
    tex_bg: Option<wgpu::BindGroup>,
    block_tex: Option<wgpu::Texture>,
    blit_bgl: wgpu::BindGroupLayout,
    blit_bg: Option<wgpu::BindGroup>,
    sampler: wgpu::Sampler,
    blit_sampler: wgpu::Sampler,
    index_buffer: wgpu::Buffer,
    index_quads: u32,
    meshes: HashMap<(i32, i32), GpuMesh>,
    targets: Option<Targets>,
    /// Draw list built in `prepare_frame`: (chunk key, uniform slot)
    draws: Vec<((i32, i32), u32)>,
    pub stats: FrameStats,
}

#[derive(Default, Clone, Copy, Debug)]
pub struct FrameStats {
    pub chunks_drawn: u32,
    pub quads_drawn: u64,
    pub chunks_loaded: u32,
}

struct Targets {
    size: (u32, u32),
    msaa: wgpu::TextureView,
    depth: wgpu::TextureView,
    resolve: wgpu::TextureView,
}

fn vertex_layout() -> wgpu::VertexBufferLayout<'static> {
    const ATTRS: [wgpu::VertexAttribute; 5] = wgpu::vertex_attr_array![
        0 => Float32x3, 1 => Uint8x2, 2 => Uint8x2, 3 => Uint32, 4 => Unorm8x4
    ];
    wgpu::VertexBufferLayout {
        array_stride: std::mem::size_of::<BlockVertex>() as u64,
        step_mode: wgpu::VertexStepMode::Vertex,
        attributes: &ATTRS,
    }
}

impl WorldRenderer {
    pub fn new(device: &wgpu::Device, target_format: wgpu::TextureFormat) -> Self {
        let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("world-shader"),
            source: wgpu::ShaderSource::Wgsl(include_str!("world.wgsl").into()),
        });
        let uniform_entry = |binding, dynamic| wgpu::BindGroupLayoutEntry {
            binding,
            visibility: wgpu::ShaderStages::VERTEX_FRAGMENT,
            ty: wgpu::BindingType::Buffer {
                ty: wgpu::BufferBindingType::Uniform,
                has_dynamic_offset: dynamic,
                min_binding_size: None,
            },
            count: None,
        };
        let globals_bgl = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("world-globals"),
            entries: &[uniform_entry(0, false)],
        });
        let chunk_bgl = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("world-chunk"),
            entries: &[uniform_entry(0, true)],
        });
        let tex_bgl = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("world-tex"),
            entries: &[
                wgpu::BindGroupLayoutEntry {
                    binding: 0,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Texture {
                        sample_type: wgpu::TextureSampleType::Float { filterable: true },
                        view_dimension: wgpu::TextureViewDimension::D2Array,
                        multisampled: false,
                    },
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 1,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering),
                    count: None,
                },
            ],
        });
        let blit_bgl = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("world-blit"),
            entries: &[
                wgpu::BindGroupLayoutEntry {
                    binding: 0,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Texture {
                        sample_type: wgpu::TextureSampleType::Float { filterable: true },
                        view_dimension: wgpu::TextureViewDimension::D2,
                        multisampled: false,
                    },
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 1,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering),
                    count: None,
                },
            ],
        });

        let world_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("world-layout"),
            bind_group_layouts: &[Some(&globals_bgl), Some(&chunk_bgl), Some(&tex_bgl)],
            immediate_size: 0,
        });
        let sky_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("sky-layout"),
            bind_group_layouts: &[Some(&globals_bgl)],
            immediate_size: 0,
        });
        let blit_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("blit-layout"),
            bind_group_layouts: &[Some(&blit_bgl)],
            immediate_size: 0,
        });

        let ms = wgpu::MultisampleState { count: SAMPLES, mask: !0, alpha_to_coverage_enabled: false };
        let mk = |label, fs: &str, blend: Option<wgpu::BlendState>, depth_write: bool, a2c: bool| {
            device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
                label: Some(label),
                layout: Some(&world_layout),
                vertex: wgpu::VertexState {
                    module: &shader,
                    entry_point: Some("vs_block"),
                    compilation_options: Default::default(),
                    buffers: &[Some(vertex_layout())],
                },
                fragment: Some(wgpu::FragmentState {
                    module: &shader,
                    entry_point: Some(fs),
                    compilation_options: Default::default(),
                    targets: &[Some(wgpu::ColorTargetState {
                        format: COLOR_FORMAT,
                        blend,
                        write_mask: wgpu::ColorWrites::ALL,
                    })],
                }),
                primitive: wgpu::PrimitiveState {
                    topology: wgpu::PrimitiveTopology::TriangleList,
                    cull_mode: if label == "world-opaque" { Some(wgpu::Face::Back) } else { None },
                    front_face: wgpu::FrontFace::Ccw,
                    ..Default::default()
                },
                depth_stencil: Some(wgpu::DepthStencilState {
                    format: DEPTH_FORMAT,
                    depth_write_enabled: Some(depth_write),
                    depth_compare: Some(wgpu::CompareFunction::Greater),
                    stencil: Default::default(),
                    bias: Default::default(),
                }),
                multisample: wgpu::MultisampleState { alpha_to_coverage_enabled: a2c, ..ms },
                multiview_mask: None,
                cache: None,
            })
        };
        let opaque = mk("world-opaque", "fs_opaque", None, true, false);
        let cutout = mk("world-cutout", "fs_cutout", None, true, true);
        let translucent = mk("world-translucent", "fs_translucent", Some(wgpu::BlendState::ALPHA_BLENDING), false, false);

        let sky = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("sky"),
            layout: Some(&sky_layout),
            vertex: wgpu::VertexState {
                module: &shader,
                entry_point: Some("vs_fullscreen"),
                compilation_options: Default::default(),
                buffers: &[],
            },
            fragment: Some(wgpu::FragmentState {
                module: &shader,
                entry_point: Some("fs_sky"),
                compilation_options: Default::default(),
                targets: &[Some(wgpu::ColorTargetState { format: COLOR_FORMAT, blend: None, write_mask: wgpu::ColorWrites::ALL })],
            }),
            primitive: Default::default(),
            depth_stencil: Some(wgpu::DepthStencilState {
                format: DEPTH_FORMAT,
                depth_write_enabled: Some(false),
                depth_compare: Some(wgpu::CompareFunction::Always),
                stencil: Default::default(),
                bias: Default::default(),
            }),
            multisample: ms,
            multiview_mask: None,
            cache: None,
        });
        let far_pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("world-far"),
            layout: Some(&world_layout),
            vertex: wgpu::VertexState {
                module: &shader,
                entry_point: Some("vs_far"),
                compilation_options: Default::default(),
                buffers: &[Some(wgpu::VertexBufferLayout {
                    array_stride: std::mem::size_of::<FarVertex>() as u64,
                    step_mode: wgpu::VertexStepMode::Vertex,
                    attributes: &wgpu::vertex_attr_array![0 => Float32x3, 1 => Unorm8x4],
                })],
            },
            fragment: Some(wgpu::FragmentState {
                module: &shader,
                entry_point: Some("fs_far"),
                compilation_options: Default::default(),
                targets: &[Some(wgpu::ColorTargetState { format: COLOR_FORMAT, blend: None, write_mask: wgpu::ColorWrites::ALL })],
            }),
            primitive: wgpu::PrimitiveState { topology: wgpu::PrimitiveTopology::TriangleList, ..Default::default() },
            depth_stencil: Some(wgpu::DepthStencilState {
                format: DEPTH_FORMAT,
                depth_write_enabled: Some(true),
                depth_compare: Some(wgpu::CompareFunction::Greater),
                stencil: Default::default(),
                bias: Default::default(),
            }),
            multisample: ms,
            multiview_mask: None,
            cache: None,
        });
        let blit = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("world-blit"),
            layout: Some(&blit_layout),
            vertex: wgpu::VertexState {
                module: &shader,
                entry_point: Some("vs_blit"),
                compilation_options: Default::default(),
                buffers: &[],
            },
            fragment: Some(wgpu::FragmentState {
                module: &shader,
                entry_point: Some("fs_blit"),
                compilation_options: Default::default(),
                targets: &[Some(wgpu::ColorTargetState { format: target_format, blend: None, write_mask: wgpu::ColorWrites::ALL })],
            }),
            primitive: Default::default(),
            depth_stencil: None,
            multisample: Default::default(),
            multiview_mask: None,
            cache: None,
        });

        let globals = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("world-globals"),
            size: std::mem::size_of::<Globals>() as u64,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let globals_bg = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("world-globals"),
            layout: &globals_bgl,
            entries: &[wgpu::BindGroupEntry { binding: 0, resource: globals.as_entire_binding() }],
        });
        let chunk_uniform_cap = 4096;
        let (chunk_uniforms, chunk_bg) = Self::make_chunk_uniforms(device, &chunk_bgl, chunk_uniform_cap);
        let sampler = device.create_sampler(&wgpu::SamplerDescriptor {
            label: Some("blocks"),
            address_mode_u: wgpu::AddressMode::Repeat,
            address_mode_v: wgpu::AddressMode::Repeat,
            mag_filter: wgpu::FilterMode::Nearest,
            min_filter: wgpu::FilterMode::Linear,
            mipmap_filter: wgpu::MipmapFilterMode::Linear,
            anisotropy_clamp: 1,
            ..Default::default()
        });
        let blit_sampler = device.create_sampler(&wgpu::SamplerDescriptor {
            label: Some("blit"),
            mag_filter: wgpu::FilterMode::Linear,
            min_filter: wgpu::FilterMode::Linear,
            ..Default::default()
        });
        let (index_buffer, index_quads) = Self::make_indices(device, 1 << 16);
        WorldRenderer {
            opaque,
            cutout,
            translucent,
            sky,
            blit,
            far_pipeline,
            far: None,
            far_slot: None,
            globals,
            chunk_uniforms,
            chunk_uniform_cap,
            globals_bg,
            chunk_bg,
            chunk_bgl,
            tex_bgl,
            tex_bg: None,
            block_tex: None,
            blit_bgl,
            blit_bg: None,
            sampler,
            blit_sampler,
            index_buffer,
            index_quads,
            meshes: HashMap::new(),
            targets: None,
            draws: Vec::new(),
            stats: FrameStats::default(),
        }
    }

    fn make_chunk_uniforms(device: &wgpu::Device, bgl: &wgpu::BindGroupLayout, cap: u64) -> (wgpu::Buffer, wgpu::BindGroup) {
        let buf = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("chunk-uniforms"),
            size: cap * CHUNK_UNIFORM_STRIDE,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let bg = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("chunk-uniforms"),
            layout: bgl,
            entries: &[wgpu::BindGroupEntry {
                binding: 0,
                resource: wgpu::BindingResource::Buffer(wgpu::BufferBinding {
                    buffer: &buf,
                    offset: 0,
                    size: wgpu::BufferSize::new(16),
                }),
            }],
        });
        (buf, bg)
    }

    fn make_indices(device: &wgpu::Device, quads: u32) -> (wgpu::Buffer, u32) {
        use wgpu::util::DeviceExt;
        let mut idx = Vec::with_capacity(quads as usize * 6);
        for q in 0..quads {
            let b = q * 4;
            idx.extend_from_slice(&[b, b + 1, b + 2, b, b + 2, b + 3]);
        }
        let buf = device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
            label: Some("quad-indices"),
            contents: bytemuck::cast_slice(&idx),
            usage: wgpu::BufferUsages::INDEX,
        });
        (buf, quads)
    }

    /// Allocate the block texture array (16x16, 5 mips) with `capacity` slots.
    /// Fill slots with [`Self::write_block_texture`] as the mesher assigns them.
    pub fn init_block_textures(&mut self, device: &wgpu::Device, capacity: u32) {
        let capacity = capacity.clamp(1, device.limits().max_texture_array_layers);
        let tex = device.create_texture(&wgpu::TextureDescriptor {
            label: Some("block-textures"),
            size: wgpu::Extent3d { width: 16, height: 16, depth_or_array_layers: capacity },
            mip_level_count: 5,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::Rgba8UnormSrgb,
            usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
            view_formats: &[],
        });
        self.bind_block_textures(device, &tex);
        self.block_tex = Some(tex);
    }

    /// Write one slot. `mips[level]` is `(16 >> level)^2` RGBA8 texels; missing levels are generated.
    pub fn write_block_texture(&self, queue: &wgpu::Queue, slot: u32, mips: &[Vec<u8>]) {
        let Some(tex) = &self.block_tex else { return };
        if slot >= tex.depth_or_array_layers() {
            return;
        }
        let mut cur = mips.first().cloned().unwrap_or_else(|| vec![255; 1024]);
        let mut s = 16u32;
        for level in 0..5u32 {
            if let Some(m) = mips.get(level as usize) {
                if m.len() == (s * s * 4) as usize {
                    cur = m.clone();
                }
            }
            queue.write_texture(
                wgpu::TexelCopyTextureInfo {
                    texture: tex,
                    mip_level: level,
                    origin: wgpu::Origin3d { x: 0, y: 0, z: slot },
                    aspect: wgpu::TextureAspect::All,
                },
                &cur,
                wgpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(s * 4), rows_per_image: None },
                wgpu::Extent3d { width: s, height: s, depth_or_array_layers: 1 },
            );
            if s > 1 {
                cur = downsample(&cur, s);
                s /= 2;
            }
        }
    }

    fn bind_block_textures(&mut self, device: &wgpu::Device, tex: &wgpu::Texture) {
        let view = tex.create_view(&wgpu::TextureViewDescriptor {
            dimension: Some(wgpu::TextureViewDimension::D2Array),
            ..Default::default()
        });
        self.tex_bg = Some(device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("block-textures"),
            layout: &self.tex_bgl,
            entries: &[
                wgpu::BindGroupEntry { binding: 0, resource: wgpu::BindingResource::TextureView(&view) },
                wgpu::BindGroupEntry { binding: 1, resource: wgpu::BindingResource::Sampler(&self.sampler) },
            ],
        }));
    }

    pub fn has_textures(&self) -> bool {
        self.tex_bg.is_some()
    }

    pub fn upload_chunk(&mut self, device: &wgpu::Device, queue: &wgpu::Queue, key: (i32, i32), mesh: &ChunkMeshData) {
        let total = mesh.opaque.len() + mesh.cutout.len() + mesh.translucent.len();
        if total == 0 {
            self.meshes.remove(&key);
            return;
        }
        let quads = (total / 4) as u32;
        if quads > self.index_quads {
            let (b, q) = Self::make_indices(device, quads.next_power_of_two());
            self.index_buffer = b;
            self.index_quads = q;
        }
        let size = (total * std::mem::size_of::<BlockVertex>()) as u64;
        let vb = device.create_buffer(&wgpu::BufferDescriptor {
            label: None,
            size,
            usage: wgpu::BufferUsages::VERTEX | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let mut off = 0u64;
        for part in [&mesh.opaque, &mesh.cutout, &mesh.translucent] {
            if !part.is_empty() {
                queue.write_buffer(&vb, off, bytemuck::cast_slice(part));
                off += (part.len() * std::mem::size_of::<BlockVertex>()) as u64;
            }
        }
        self.meshes.insert(
            key,
            GpuMesh {
                vb,
                counts: [(mesh.opaque.len() / 4) as u32, (mesh.cutout.len() / 4) as u32, (mesh.translucent.len() / 4) as u32],
                min_y: mesh.min_y,
                max_y: mesh.max_y,
            },
        );
    }

    /// Replace the distant terrain: an `n x n` grid with `spacing` blocks between samples whose
    /// first sample sits at world (`origin.0`, `origin.1`).
    pub fn set_far_terrain(&mut self, device: &wgpu::Device, origin: (f64, f64), n: u32, verts: &[FarVertex]) {
        use wgpu::util::DeviceExt;
        if n < 2 || verts.len() < (n * n) as usize {
            self.far = None;
            return;
        }
        let mut idx: Vec<u32> = Vec::with_capacity(((n - 1) * (n - 1) * 6) as usize);
        for j in 0..n - 1 {
            for i in 0..n - 1 {
                let a = j * n + i;
                let b = a + 1;
                let c = a + n;
                let d = c + 1;
                idx.extend_from_slice(&[a, c, b, b, c, d]);
            }
        }
        let vb = device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
            label: Some("far-vb"),
            contents: bytemuck::cast_slice(verts),
            usage: wgpu::BufferUsages::VERTEX,
        });
        let ib = device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
            label: Some("far-ib"),
            contents: bytemuck::cast_slice(&idx),
            usage: wgpu::BufferUsages::INDEX,
        });
        self.far = Some(FarMesh { vb, ib, indices: idx.len() as u32, origin });
    }

    pub fn clear_far_terrain(&mut self) {
        self.far = None;
    }

    pub fn remove_chunk(&mut self, key: (i32, i32)) {
        self.meshes.remove(&key);
    }

    pub fn clear_chunks(&mut self) {
        self.meshes.clear();
    }

    pub fn loaded_chunks(&self) -> impl Iterator<Item = &(i32, i32)> {
        self.meshes.keys()
    }

    pub fn projection(cam: &Camera, aspect: f32, far: f32) -> Mat4 {
        // Reversed-Z infinite-ish projection for precision.
        let _ = far;
        Mat4::perspective_infinite_reverse_rh(cam.fov_y, aspect, 0.05)
    }

    pub fn view_matrix(cam: &Camera) -> Mat4 {
        Mat4::look_to_rh(Vec3::ZERO, cam.forward(), Vec3::Y)
    }

    /// Per-frame CPU work: frustum culling, uniforms. Call from the app update loop.
    pub fn prepare_frame(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        size: (u32, u32),
        cam: &Camera,
        scene: &SceneParams,
    ) {
        let size = (size.0.max(1), size.1.max(1));
        if self.targets.as_ref().map(|t| t.size) != Some(size) {
            self.create_targets(device, size);
        }
        let aspect = size.0 as f32 / size.1 as f32;
        let proj = Self::projection(cam, aspect, scene.fog_end);
        let view = Self::view_matrix(cam);
        let vp = proj * view;
        let g = Globals {
            view_proj: vp.to_cols_array_2d(),
            inv_view_proj: vp.inverse().to_cols_array_2d(),
            sun_dir: [scene.sun_dir.x, scene.sun_dir.y, scene.sun_dir.z, 0.0],
            sky_top: [scene.sky_top[0], scene.sky_top[1], scene.sky_top[2], 1.0],
            sky_horizon: [scene.sky_horizon[0], scene.sky_horizon[1], scene.sky_horizon[2], 1.0],
            fog: [scene.fog_start, scene.fog_end, scene.time, 0.0],
        };
        queue.write_buffer(&self.globals, 0, bytemuck::bytes_of(&g));

        // Frustum planes from the view-projection (camera at origin).
        let m = vp.to_cols_array_2d();
        let row = |i: usize| glam::Vec4::new(m[0][i], m[1][i], m[2][i], m[3][i]);
        let (r0, r1, r3) = (row(0), row(1), row(3));
        let planes = [r3 + r0, r3 - r0, r3 + r1, r3 - r1, row(2)];
        let max_d = scene.chunk_dist + 24.0;

        let mut draws: Vec<((i32, i32), f32)> = Vec::with_capacity(self.meshes.len());
        for (&(cx, cz), m) in &self.meshes {
            let min = Vec3::new(
                (cx as f64 * 16.0 - cam.pos.x) as f32,
                (m.min_y as f64 - cam.pos.y) as f32,
                (cz as f64 * 16.0 - cam.pos.z) as f32,
            );
            let max = min + Vec3::new(16.0, m.max_y - m.min_y, 16.0);
            let center = (min + max) * 0.5;
            let d2 = center.x * center.x + center.z * center.z;
            if d2 > max_d * max_d {
                continue;
            }
            let visible = planes.iter().all(|p| {
                let px = if p.x >= 0.0 { max.x } else { min.x };
                let py = if p.y >= 0.0 { max.y } else { min.y };
                let pz = if p.z >= 0.0 { max.z } else { min.z };
                p.x * px + p.y * py + p.z * pz + p.w >= 0.0
            });
            if visible {
                draws.push(((cx, cz), d2));
            }
        }
        // Front-to-back for opaque early-z; translucent is drawn in reverse.
        draws.sort_by(|a, b| a.1.total_cmp(&b.1));
        let n = draws.len() as u64 + 1;
        if n > self.chunk_uniform_cap {
            self.chunk_uniform_cap = n.next_power_of_two();
            let (b, bg) = Self::make_chunk_uniforms(device, &self.chunk_bgl, self.chunk_uniform_cap);
            self.chunk_uniforms = b;
            self.chunk_bg = bg;
        }
        let mut data = vec![ChunkUniform::zeroed(); draws.len()];
        self.draws.clear();
        let mut quads = 0u64;
        for (i, ((cx, cz), _)) in draws.iter().enumerate() {
            data[i].offset = [
                (*cx as f64 * 16.0 - cam.pos.x) as f32,
                (-cam.pos.y) as f32,
                (*cz as f64 * 16.0 - cam.pos.z) as f32,
                0.0,
            ];
            self.draws.push(((*cx, *cz), i as u32));
            if let Some(m) = self.meshes.get(&(*cx, *cz)) {
                quads += (m.counts[0] + m.counts[1] + m.counts[2]) as u64;
            }
        }
        self.far_slot = None;
        if let Some(f) = &self.far {
            let mut u = ChunkUniform::zeroed();
            u.offset = [(f.origin.0 - cam.pos.x) as f32, (-cam.pos.y) as f32, (f.origin.1 - cam.pos.z) as f32, scene.far_hole];
            self.far_slot = Some(data.len() as u32);
            data.push(u);
        }
        if !data.is_empty() {
            queue.write_buffer(&self.chunk_uniforms, 0, bytemuck::cast_slice(&data));
        }
        self.stats = FrameStats { chunks_drawn: draws.len() as u32, quads_drawn: quads, chunks_loaded: self.meshes.len() as u32 };
    }

    fn create_targets(&mut self, device: &wgpu::Device, size: (u32, u32)) {
        let mk = |label, format, samples, usage| {
            device
                .create_texture(&wgpu::TextureDescriptor {
                    label: Some(label),
                    size: wgpu::Extent3d { width: size.0, height: size.1, depth_or_array_layers: 1 },
                    mip_level_count: 1,
                    sample_count: samples,
                    dimension: wgpu::TextureDimension::D2,
                    format,
                    usage,
                    view_formats: &[],
                })
                .create_view(&Default::default())
        };
        let msaa = mk("world-msaa", COLOR_FORMAT, SAMPLES, wgpu::TextureUsages::RENDER_ATTACHMENT);
        let depth = mk("world-depth", DEPTH_FORMAT, SAMPLES, wgpu::TextureUsages::RENDER_ATTACHMENT);
        let resolve = mk(
            "world-resolve",
            COLOR_FORMAT,
            1,
            wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::TEXTURE_BINDING,
        );
        self.blit_bg = Some(device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("world-blit"),
            layout: &self.blit_bgl,
            entries: &[
                wgpu::BindGroupEntry { binding: 0, resource: wgpu::BindingResource::TextureView(&resolve) },
                wgpu::BindGroupEntry { binding: 1, resource: wgpu::BindingResource::Sampler(&self.blit_sampler) },
            ],
        }));
        self.targets = Some(Targets { size, msaa, depth, resolve });
    }

    /// Record the offscreen scene render (called from the paint callback's `prepare`).
    pub fn render(&self, encoder: &mut wgpu::CommandEncoder) {
        let Some(t) = &self.targets else { return };
        let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
            label: Some("world"),
            color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                view: &t.msaa,
                depth_slice: None,
                resolve_target: Some(&t.resolve),
                ops: wgpu::Operations { load: wgpu::LoadOp::Clear(wgpu::Color::BLACK), store: wgpu::StoreOp::Discard },
            })],
            depth_stencil_attachment: Some(wgpu::RenderPassDepthStencilAttachment {
                view: &t.depth,
                depth_ops: Some(wgpu::Operations { load: wgpu::LoadOp::Clear(0.0), store: wgpu::StoreOp::Discard }),
                stencil_ops: None,
            }),
            timestamp_writes: None,
            occlusion_query_set: None,
            multiview_mask: None,
        });
        pass.set_bind_group(0, &self.globals_bg, &[]);
        pass.set_pipeline(&self.sky);
        pass.draw(0..3, 0..1);
        let Some(tex_bg) = &self.tex_bg else { return };
        pass.set_bind_group(2, tex_bg, &[]);
        if let (Some(f), Some(slot)) = (&self.far, self.far_slot) {
            pass.set_pipeline(&self.far_pipeline);
            pass.set_bind_group(1, &self.chunk_bg, &[slot * CHUNK_UNIFORM_STRIDE as u32]);
            pass.set_vertex_buffer(0, f.vb.slice(..));
            pass.set_index_buffer(f.ib.slice(..), wgpu::IndexFormat::Uint32);
            pass.draw_indexed(0..f.indices, 0, 0..1);
        }
        pass.set_index_buffer(self.index_buffer.slice(..), wgpu::IndexFormat::Uint32);
        let stride = std::mem::size_of::<BlockVertex>() as u64;
        for (pi, pipeline) in [&self.opaque, &self.cutout].into_iter().enumerate() {
            pass.set_pipeline(pipeline);
            for (key, slot) in &self.draws {
                let Some(m) = self.meshes.get(key) else { continue };
                let count = m.counts[pi];
                if count == 0 {
                    continue;
                }
                let first: u64 = m.counts[..pi].iter().map(|&c| c as u64 * 4).sum();
                pass.set_bind_group(1, &self.chunk_bg, &[*slot * CHUNK_UNIFORM_STRIDE as u32]);
                pass.set_vertex_buffer(0, m.vb.slice(first * stride..(first + count as u64 * 4) * stride));
                pass.draw_indexed(0..count * 6, 0, 0..1);
            }
        }
        pass.set_pipeline(&self.translucent);
        for (key, slot) in self.draws.iter().rev() {
            let Some(m) = self.meshes.get(key) else { continue };
            let count = m.counts[2];
            if count == 0 {
                continue;
            }
            let first = (m.counts[0] + m.counts[1]) as u64 * 4;
            pass.set_bind_group(1, &self.chunk_bg, &[*slot * CHUNK_UNIFORM_STRIDE as u32]);
            pass.set_vertex_buffer(0, m.vb.slice(first * stride..(first + count as u64 * 4) * stride));
            pass.draw_indexed(0..count * 6, 0, 0..1);
        }
    }

    pub fn paint(&self, pass: &mut wgpu::RenderPass<'static>) {
        if let Some(bg) = &self.blit_bg {
            pass.set_pipeline(&self.blit);
            pass.set_bind_group(0, bg, &[]);
            pass.draw(0..3, 0..1);
        }
    }
}

fn downsample(src: &[u8], s: u32) -> Vec<u8> {
    let h = s / 2;
    let mut out = vec![0u8; (h * h * 4) as usize];
    for y in 0..h {
        for x in 0..h {
            let mut acc = [0u32; 4];
            let mut wsum = 0u32;
            for (dx, dy) in [(0, 0), (1, 0), (0, 1), (1, 1)] {
                let i = (((y * 2 + dy) * s + x * 2 + dx) * 4) as usize;
                let a = src[i + 3] as u32;
                for c in 0..3 {
                    acc[c] += src[i + c] as u32 * a;
                }
                acc[3] += a;
                wsum += a;
            }
            let o = ((y * h + x) * 4) as usize;
            for c in 0..3 {
                out[o + c] = if wsum > 0 { (acc[c] / wsum) as u8 } else { 0 };
            }
            // Keep cutout coverage stable across mips (max-ish alpha).
            out[o + 3] = ((acc[3] / 4) as f32 * 1.25).min(255.0) as u8;
        }
    }
    out
}

/// Paint callback: renders the world offscreen in `prepare`, composites in `paint`.
pub struct WorldPaint;

impl egui_wgpu::CallbackTrait for WorldPaint {
    fn prepare(
        &self,
        _device: &wgpu::Device,
        _queue: &wgpu::Queue,
        _screen: &egui_wgpu::ScreenDescriptor,
        encoder: &mut wgpu::CommandEncoder,
        resources: &mut egui_wgpu::CallbackResources,
    ) -> Vec<wgpu::CommandBuffer> {
        if let Some(r) = resources.get::<WorldRenderer>() {
            r.render(encoder);
        }
        Vec::new()
    }

    fn paint(&self, _info: egui::PaintCallbackInfo, pass: &mut wgpu::RenderPass<'static>, resources: &egui_wgpu::CallbackResources) {
        if let Some(r) = resources.get::<WorldRenderer>() {
            r.paint(pass);
        }
    }
}
