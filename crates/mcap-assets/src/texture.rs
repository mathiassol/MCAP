//! Texture decoding into a 16x16 RGBA layer array (+ mips).

use serde_json::Value;
use std::collections::HashMap;

pub const SIZE: usize = 16;
pub const LAYER_BYTES: usize = SIZE * SIZE * 4;
pub type Layer = [u8; LAYER_BYTES];

/// How a texture uses alpha (measured at source resolution).
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum AlphaKind {
    Opaque,
    /// Has fully transparent pixels (alpha-test).
    Cutout,
    /// Substantial semi-transparent area (blend).
    Translucent,
}

pub(crate) struct Decoded {
    pub px: Layer,
    pub alpha: AlphaKind,
}

#[derive(Default)]
pub(crate) struct TextureStore {
    pub layers: Vec<Layer>,
    pub alpha: Vec<AlphaKind>,
    pub avg: Vec<[u8; 4]>,
    pub by_name: HashMap<String, u16>,
    composites: HashMap<(u16, u16), u16>,
}

fn missing_layer() -> Layer {
    let mut l = [0u8; LAYER_BYTES];
    for y in 0..SIZE {
        for x in 0..SIZE {
            let i = (y * SIZE + x) * 4;
            let magenta = (x < 8) != (y < 8);
            l[i..i + 4].copy_from_slice(if magenta { &[248, 0, 248, 255] } else { &[0, 0, 0, 255] });
        }
    }
    l
}

pub(crate) fn average(l: &Layer) -> [u8; 4] {
    let (mut r, mut g, mut b, mut a) = (0u64, 0u64, 0u64, 0u64);
    for p in l.chunks_exact(4) {
        let al = p[3] as u64;
        r += p[0] as u64 * al;
        g += p[1] as u64 * al;
        b += p[2] as u64 * al;
        a += al;
    }
    if a == 0 {
        return [0, 0, 0, 0];
    }
    [(r / a) as u8, (g / a) as u8, (b / a) as u8, (a / (SIZE * SIZE) as u64) as u8]
}

impl TextureStore {
    pub fn new() -> Self {
        let mut s = TextureStore::default();
        s.push(missing_layer(), AlphaKind::Opaque);
        s
    }

    fn push(&mut self, px: Layer, alpha: AlphaKind) -> u16 {
        let id = self.layers.len();
        assert!(id < u16::MAX as usize, "texture layer overflow");
        self.avg.push(average(&px));
        self.layers.push(px);
        self.alpha.push(alpha);
        id as u16
    }

    pub fn insert(&mut self, name: String, d: Decoded) -> u16 {
        if let Some(&i) = self.by_name.get(&name) {
            return i;
        }
        let i = self.push(d.px, d.alpha);
        self.by_name.insert(name, i);
        i
    }

    pub fn get(&self, name: &str) -> Option<u16> {
        self.by_name.get(name).copied()
    }

    /// Alpha-blend `over` on top of `base` into a new (cached) layer.
    pub fn composite(&mut self, base: u16, over: u16) -> u16 {
        if let Some(&c) = self.composites.get(&(base, over)) {
            return c;
        }
        let mut out = self.layers[base as usize];
        let o = &self.layers[over as usize];
        for i in (0..LAYER_BYTES).step_by(4) {
            let a = o[i + 3] as u32;
            for c in 0..3 {
                out[i + c] = ((o[i + c] as u32 * a + out[i + c] as u32 * (255 - a)) / 255) as u8;
            }
            out[i + 3] = out[i + 3].max(o[i + 3]);
        }
        let id = self.push(out, self.alpha[base as usize]);
        self.composites.insert((base, over), id);
        id
    }

    /// Mip chain: level 0 = 16x16 ... level 4 = 1x1, each level layer-major contiguous RGBA.
    pub fn build_mips(&self) -> Vec<Vec<u8>> {
        let mut levels: Vec<Vec<u8>> = Vec::with_capacity(5);
        levels.push(self.layers.iter().flat_map(|l| l.iter().copied()).collect());
        let mut size = SIZE;
        while size > 1 {
            let prev = levels.last().unwrap();
            let ns = size / 2;
            let mut out = vec![0u8; self.layers.len() * ns * ns * 4];
            for li in 0..self.layers.len() {
                let src = &prev[li * size * size * 4..(li + 1) * size * size * 4];
                let dst = &mut out[li * ns * ns * 4..(li + 1) * ns * ns * 4];
                for y in 0..ns {
                    for x in 0..ns {
                        let (mut r, mut g, mut b, mut a) = (0u32, 0u32, 0u32, 0u32);
                        for (dx, dy) in [(0, 0), (1, 0), (0, 1), (1, 1)] {
                            let i = ((y * 2 + dy) * size + x * 2 + dx) * 4;
                            let al = src[i + 3] as u32;
                            r += src[i] as u32 * al;
                            g += src[i + 1] as u32 * al;
                            b += src[i + 2] as u32 * al;
                            a += al;
                        }
                        let o = (y * ns + x) * 4;
                        if a > 0 {
                            dst[o] = (r / a) as u8;
                            dst[o + 1] = (g / a) as u8;
                            dst[o + 2] = (b / a) as u8;
                        }
                        dst[o + 3] = (a / 4) as u8;
                    }
                }
            }
            levels.push(out);
            size = ns;
        }
        levels
    }
}

/// Decode a PNG (+ optional `.mcmeta`) into a 16x16 layer: first animation frame, box-filtered.
pub(crate) fn decode(png: &[u8], mcmeta: Option<&[u8]>) -> Option<Decoded> {
    let img = image::load_from_memory_with_format(png, image::ImageFormat::Png).ok()?.to_rgba8();
    let (w, h) = (img.width() as usize, img.height() as usize);
    if w == 0 || h == 0 {
        return None;
    }
    let raw = img.as_raw();

    // Frame geometry.
    let anim = mcmeta
        .and_then(|m| serde_json::from_slice::<Value>(m).ok())
        .and_then(|v| v.get("animation").cloned());
    let (mut fw, mut fh) = (w.min(h), w.min(h));
    let mut frame = 0usize;
    if let Some(a) = &anim {
        let gw = a.get("width").and_then(Value::as_u64).map(|v| v as usize);
        let gh = a.get("height").and_then(Value::as_u64).map(|v| v as usize);
        if gw.is_some() || gh.is_some() {
            fw = gw.unwrap_or(w).clamp(1, w);
            fh = gh.unwrap_or(h).clamp(1, h);
        }
        if let Some(f0) = a.get("frames").and_then(Value::as_array).and_then(|f| f.first()) {
            frame = f0
                .as_u64()
                .or_else(|| f0.get("index").and_then(Value::as_u64))
                .unwrap_or(0) as usize;
        }
    }
    let per_row = (w / fw).max(1);
    let count = per_row * (h / fh).max(1);
    if frame >= count {
        frame = 0;
    }
    let ox = (frame % per_row) * fw;
    let oy = (frame / per_row) * fh;

    // Alpha statistics at source resolution.
    let (mut clear, mut partial) = (0usize, 0usize);
    for y in 0..fh {
        for x in 0..fw {
            let a = raw[((oy + y) * w + ox + x) * 4 + 3];
            if a < 16 {
                clear += 1;
            } else if a < 240 {
                partial += 1;
            }
        }
    }
    let total = fw * fh;
    let alpha = if partial * 4 > total {
        AlphaKind::Translucent
    } else if clear + partial > 0 {
        AlphaKind::Cutout
    } else {
        AlphaKind::Opaque
    };

    // Resample to 16x16 (box filter down, nearest up), premultiplied.
    let mut px = [0u8; LAYER_BYTES];
    for y in 0..SIZE {
        let y0 = y * fh / SIZE;
        let y1 = ((y + 1) * fh).div_ceil(SIZE).max(y0 + 1).min(fh);
        for x in 0..SIZE {
            let x0 = x * fw / SIZE;
            let x1 = ((x + 1) * fw).div_ceil(SIZE).max(x0 + 1).min(fw);
            let (mut r, mut g, mut b, mut a, mut n) = (0u32, 0u32, 0u32, 0u32, 0u32);
            for sy in y0..y1 {
                for sx in x0..x1 {
                    let i = ((oy + sy) * w + ox + sx) * 4;
                    let al = raw[i + 3] as u32;
                    r += raw[i] as u32 * al;
                    g += raw[i + 1] as u32 * al;
                    b += raw[i + 2] as u32 * al;
                    a += al;
                    n += 1;
                }
            }
            let o = (y * SIZE + x) * 4;
            if a > 0 {
                px[o] = (r / a) as u8;
                px[o + 1] = (g / a) as u8;
                px[o + 2] = (b / a) as u8;
            }
            px[o + 3] = (a / n.max(1)) as u8;
        }
    }
    Some(Decoded { px, alpha })
}

/// A full-resolution colormap (grass.png / foliage.png).
pub(crate) struct Colormap {
    pub w: usize,
    pub h: usize,
    pub rgb: Vec<[u8; 3]>,
}

pub(crate) fn decode_colormap(png: &[u8]) -> Option<Colormap> {
    let img = image::load_from_memory_with_format(png, image::ImageFormat::Png).ok()?.to_rgba8();
    let (w, h) = (img.width() as usize, img.height() as usize);
    let rgb = img.as_raw().chunks_exact(4).map(|p| [p[0], p[1], p[2]]).collect();
    Some(Colormap { w, h, rgb })
}
