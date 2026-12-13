// MCAP 3D world shader (camera-relative, reversed-Z, linear HDR target).

struct Globals {
    view_proj: mat4x4<f32>,
    inv_view_proj: mat4x4<f32>,
    sun_dir: vec4<f32>,
    sky_top: vec4<f32>,
    sky_horizon: vec4<f32>,
    fog: vec4<f32>, // start, end, time, _
};
struct Chunk {
    offset: vec4<f32>,
};

@group(0) @binding(0) var<uniform> g: Globals;
@group(1) @binding(0) var<uniform> chunk: Chunk;
@group(2) @binding(0) var blocks: texture_2d_array<f32>;
@group(2) @binding(1) var samp: sampler;

fn srgb_to_linear(c: vec3<f32>) -> vec3<f32> {
    return select(pow((c + 0.055) / 1.055, vec3<f32>(2.4)), c / 12.92, c <= vec3<f32>(0.04045));
}
fn linear_to_srgb(c: vec3<f32>) -> vec3<f32> {
    return select(1.055 * pow(c, vec3<f32>(1.0 / 2.4)) - 0.055, c * 12.92, c <= vec3<f32>(0.0031308));
}

fn sky_color(dir: vec3<f32>) -> vec3<f32> {
    let top = srgb_to_linear(g.sky_top.rgb);
    let hor = srgb_to_linear(g.sky_horizon.rgb);
    let y = dir.y;
    var c = mix(hor, top, pow(clamp(y, 0.0, 1.0), 0.55));
    if (y < 0.0) {
        c = mix(hor, hor * 0.55, clamp(-y * 3.0, 0.0, 1.0));
    }
    let s = max(dot(dir, normalize(g.sun_dir.xyz)), 0.0);
    c += vec3<f32>(1.0, 0.95, 0.85) * (pow(s, 900.0) * 12.0 + pow(s, 12.0) * 0.12);
    return c;
}

struct BlockOut {
    @builtin(position) pos: vec4<f32>,
    @location(0) uv: vec2<f32>,
    @location(1) @interpolate(flat) layer: u32,
    @location(2) tint: vec3<f32>,
    @location(3) light: f32,
    @location(4) rel: vec3<f32>,
};

@vertex
fn vs_block(@location(0) pos: vec3<f32>,
            @location(1) uv: vec2<u32>,
            @location(2) nao: vec2<u32>,
            @location(3) layer: u32,
            @location(4) tint: vec4<f32>) -> BlockOut {
    var o: BlockOut;
    let rel = pos + chunk.offset.xyz;
    o.pos = g.view_proj * vec4<f32>(rel, 1.0);
    o.uv = vec2<f32>(uv) / 16.0;
    o.layer = layer;
    o.tint = srgb_to_linear(tint.rgb);
    o.rel = rel;

    let n = nao.x & 7u;
    var normal = vec3<f32>(0.0, 1.0, 0.0);
    var face = 1.0;
    switch n {
        case 0u: { normal = vec3<f32>(-1.0, 0.0, 0.0); face = 0.6; }
        case 1u: { normal = vec3<f32>(1.0, 0.0, 0.0); face = 0.6; }
        case 2u: { normal = vec3<f32>(0.0, -1.0, 0.0); face = 0.5; }
        case 3u: { normal = vec3<f32>(0.0, 1.0, 0.0); face = 1.0; }
        case 4u: { normal = vec3<f32>(0.0, 0.0, -1.0); face = 0.8; }
        default: { normal = vec3<f32>(0.0, 0.0, 1.0); face = 0.8; }
    }
    let ao_table = array<f32, 4>(0.42, 0.62, 0.81, 1.0);
    let ao = ao_table[nao.y & 3u];
    let sun = normalize(g.sun_dir.xyz);
    var l = face;
    if ((nao.x & 0x80u) == 0u) {
        l = face * (0.72 + 0.38 * max(dot(normal, sun), 0.0));
    } else {
        l = 0.9;
    }
    o.light = l * ao * tint.a;
    return o;
}

fn fog_mix(c: vec3<f32>, rel: vec3<f32>) -> vec3<f32> {
    let d = length(rel.xz);
    let f = smoothstep(g.fog.x, g.fog.y, d);
    return mix(c, sky_color(normalize(rel)), f);
}

@fragment
fn fs_opaque(in: BlockOut) -> @location(0) vec4<f32> {
    let t = textureSample(blocks, samp, in.uv, in.layer);
    let c = t.rgb * in.tint * in.light;
    return vec4<f32>(fog_mix(c, in.rel), 1.0);
}

@fragment
fn fs_cutout(in: BlockOut) -> @location(0) vec4<f32> {
    let t = textureSample(blocks, samp, in.uv, in.layer);
    if (t.a < 0.35) {
        discard;
    }
    let c = t.rgb * in.tint * in.light;
    return vec4<f32>(fog_mix(c, in.rel), 1.0);
}

@fragment
fn fs_translucent(in: BlockOut) -> @location(0) vec4<f32> {
    let t = textureSample(blocks, samp, in.uv, in.layer);
    let view = normalize(in.rel);
    let fres = pow(1.0 - clamp(abs(view.y), 0.0, 1.0), 4.0);
    var c = t.rgb * in.tint * in.light;
    c = mix(c, sky_color(reflect(view, vec3<f32>(0.0, 1.0, 0.0))), fres * 0.5);
    let a = clamp(max(t.a, 0.62) + fres * 0.25, 0.0, 0.95);
    return vec4<f32>(fog_mix(c, in.rel), a);
}

struct FarOut {
    @builtin(position) pos: vec4<f32>,
    @location(0) color: vec3<f32>,
    @location(1) rel: vec3<f32>,
};

@vertex
fn vs_far(@location(0) pos: vec3<f32>, @location(1) color: vec4<f32>) -> FarOut {
    var o: FarOut;
    let rel = pos + chunk.offset.xyz;
    o.pos = g.view_proj * vec4<f32>(rel, 1.0);
    o.color = srgb_to_linear(color.rgb);
    o.rel = rel;
    return o;
}

@fragment
fn fs_far(in: FarOut) -> @location(0) vec4<f32> {
    // Real chunks cover the area near the camera.
    if (length(in.rel.xz) < chunk.offset.w) {
        discard;
    }
    return vec4<f32>(fog_mix(in.color, in.rel), 1.0);
}

struct FsOut {
    @builtin(position) pos: vec4<f32>,
    @location(0) ndc: vec2<f32>,
};

@vertex
fn vs_fullscreen(@builtin(vertex_index) vi: u32) -> FsOut {
    let p = vec2<f32>(f32((vi << 1u) & 2u), f32(vi & 2u)) * 2.0 - 1.0;
    var o: FsOut;
    o.pos = vec4<f32>(p, 0.0, 1.0);
    o.ndc = p;
    return o;
}

@fragment
fn fs_sky(in: FsOut) -> @location(0) vec4<f32> {
    let p = g.inv_view_proj * vec4<f32>(in.ndc, 1.0, 1.0);
    let dir = normalize(p.xyz / p.w);
    return vec4<f32>(sky_color(dir), 1.0);
}

struct BlitOut {
    @builtin(position) pos: vec4<f32>,
    @location(0) uv: vec2<f32>,
};

@group(0) @binding(0) var scene: texture_2d<f32>;
@group(0) @binding(1) var scene_samp: sampler;

@vertex
fn vs_blit(@builtin(vertex_index) vi: u32) -> BlitOut {
    let p = vec2<f32>(f32((vi << 1u) & 2u), f32(vi & 2u));
    var o: BlitOut;
    o.pos = vec4<f32>(p * 2.0 - 1.0, 0.0, 1.0);
    o.uv = vec2<f32>(p.x, 1.0 - p.y);
    return o;
}

@fragment
fn fs_blit(in: BlitOut) -> @location(0) vec4<f32> {
    let c = textureSample(scene, scene_samp, in.uv).rgb;
    // Gentle filmic shoulder so the sun and bright snow don't clip harshly.
    let mapped = c / (1.0 + max(c - vec3<f32>(0.8), vec3<f32>(0.0)));
    return vec4<f32>(linear_to_srgb(clamp(mapped, vec3<f32>(0.0), vec3<f32>(1.0))), 1.0);
}
