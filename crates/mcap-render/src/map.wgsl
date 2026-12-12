// MCAP 2D map shader. One instanced quad per tile.

struct Uniforms {
    viewport: vec2<f32>,
    px_per_block: f32,
    style: u32,
    sea_level: f32,
    relief: f32,
    flags: u32,
    min_h: f32,
    max_h: f32,
    hover_alpha: f32,
    _pad: vec2<f32>,
    bg: vec4<f32>,
};

@group(0) @binding(0) var data_tex: texture_2d_array<u32>;
@group(0) @binding(1) var color_tex: texture_2d_array<f32>;
@group(0) @binding(2) var palette: texture_2d<f32>;
@group(0) @binding(3) var<uniform> u: Uniforms;

struct VOut {
    @builtin(position) pos: vec4<f32>,
    @location(0) uv: vec2<f32>,
    @location(1) @interpolate(flat) layer: u32,
    @location(2) @interpolate(flat) spacing: f32,
    @location(3) origin_mod: vec2<f32>,
};

@vertex
fn vs(@builtin(vertex_index) vi: u32,
      @location(0) rect: vec4<f32>,
      @location(1) origin_mod: vec2<f32>,
      @location(2) spacing: f32,
      @location(3) layer: u32) -> VOut {
    let c = vec2<f32>(f32(vi & 1u), f32((vi >> 1u) & 1u));
    let p = mix(rect.xy, rect.zw, c);
    var o: VOut;
    o.pos = vec4<f32>(p.x / u.viewport.x * 2.0 - 1.0, 1.0 - p.y / u.viewport.y * 2.0, 0.0, 1.0);
    o.uv = c * 256.0;
    o.layer = layer;
    o.spacing = spacing;
    o.origin_mod = origin_mod;
    return o;
}

fn dec_h(v: u32) -> f32 {
    return f32(v) / 16.0 - 2048.0;
}

fn load(t: vec2<i32>, layer: u32) -> vec4<u32> {
    return textureLoad(data_tex, clamp(t, vec2<i32>(0), vec2<i32>(257)), layer, 0);
}

fn pal(row: i32, id: u32) -> vec3<f32> {
    return textureLoad(palette, vec2<i32>(i32(min(id, 4095u)), row), 0).rgb;
}

@fragment
fn fs(in: VOut) -> @location(0) vec4<f32> {
    let t = vec2<i32>(clamp(floor(in.uv), vec2<f32>(0.0), vec2<f32>(255.0))) + vec2<i32>(1);
    let d = load(t, in.layer);
    if (d.g == 0u) {
        return u.bg;
    }
    let biome = d.r;
    let h = dec_h(d.g);
    let has_water = d.b != 0u;
    let wh = select(-4096.0, dec_h(d.b), has_water);
    let water = has_water && wh > h;

    // Hillshade from neighbouring samples (borders included in the tile).
    let hl = dec_h(load(t + vec2<i32>(-1, 0), in.layer).g);
    let hr = dec_h(load(t + vec2<i32>(1, 0), in.layer).g);
    let hu = dec_h(load(t + vec2<i32>(0, -1), in.layer).g);
    let hd = dec_h(load(t + vec2<i32>(0, 1), in.layer).g);
    let s = 2.0 * in.spacing;
    let n = normalize(vec3<f32>(-(hr - hl) / s * u.relief, 1.0, -(hd - hu) / s * u.relief));
    let light = normalize(vec3<f32>(-0.6, 1.0, -0.8));
    let shade = clamp(dot(n, light) / dot(vec3<f32>(0.0, 1.0, 0.0), light), 0.25, 1.35);

    var col: vec3<f32>;
    let exact = textureLoad(color_tex, t, in.layer, 0);
    if (u.style == 2u) {
        // Mono: elevation ramp + relief.
        let k = clamp((h - u.min_h) / max(u.max_h - u.min_h, 1.0), 0.0, 1.0);
        col = vec3<f32>(0.16 + 0.70 * k) * shade;
        if (water) {
            let depth = wh - h;
            col = mix(vec3<f32>(0.11, 0.12, 0.13), vec3<f32>(0.045, 0.05, 0.055), smoothstep(0.0, 48.0, depth));
        }
    } else {
        var base: vec3<f32>;
        if (u.style == 0u) {
            base = pal(0, biome);
        } else if (exact.a > 0.0) {
            base = exact.rgb;
        } else {
            base = pal(1, biome);
            if ((d.a & 2u) != 0u) {
                base = vec3<f32>(0.93, 0.95, 0.97);
            }
        }
        col = base * shade;
        if (water) {
            let depth = wh - h;
            let wc = select(pal(2, biome), base, u.style == 0u);
            let deep = wc * 0.42;
            col = mix(mix(wc * 1.05, deep, smoothstep(0.0, 36.0, depth)), base * shade, 0.12 * (1.0 - smoothstep(0.0, 6.0, depth)));
        }
    }

    // Contour lines every 16 blocks.
    if ((u.flags & 2u) != 0u && !water) {
        let c0 = floor(h / 16.0);
        if (c0 != floor(hr / 16.0) || c0 != floor(hd / 16.0)) {
            col = col * 0.72;
        }
    }

    // Chunk / region grid.
    let world = in.origin_mod + in.uv * in.spacing;
    let fw = max(fwidth(world), vec2<f32>(1e-4));
    if ((u.flags & 1u) != 0u && u.px_per_block >= 1.5) {
        let g = abs(fract(world / 16.0 + 0.5) - 0.5) * 16.0 / fw;
        let line = 1.0 - clamp(min(g.x, g.y), 0.0, 1.0);
        col = mix(col, vec3<f32>(1.0), line * 0.16);
    }
    if ((u.flags & 4u) != 0u) {
        let g = abs(fract(world / 512.0 + 0.5) - 0.5) * 512.0 / fw;
        let line = 1.0 - clamp(min(g.x, g.y), 0.0, 1.0);
        col = mix(col, vec3<f32>(1.0), line * 0.30);
    }
    return vec4<f32>(clamp(col, vec3<f32>(0.0), vec3<f32>(1.0)), 1.0);
}
