//! Blockstate + block model JSON parsing, parent resolution and baking into quads.

use crate::texture::TextureStore;
use crate::{CORNER_UV, FACE_CORNERS, Face, FaceTex, Quad};
use serde_json::Value;
use std::collections::HashMap;

// ---------------------------------------------------------------- ids

/// `block/stone` -> `minecraft:block/stone`.
pub(crate) fn norm_id(s: &str) -> String {
    let s = s.trim();
    if s.contains(':') { s.to_string() } else { format!("minecraft:{s}") }
}

pub(crate) fn model_path(id: &str) -> String {
    let (ns, p) = id.split_once(':').unwrap_or(("minecraft", id));
    format!("assets/{ns}/models/{p}.json")
}

pub(crate) fn texture_path(id: &str) -> String {
    let (ns, p) = id.split_once(':').unwrap_or(("minecraft", id));
    let p = p.strip_suffix(".png").unwrap_or(p);
    format!("assets/{ns}/textures/{p}.png")
}

// ---------------------------------------------------------------- blockstates

#[derive(Clone, Debug)]
pub(crate) struct RawVariant {
    pub model: String,
    pub x: i32,
    pub y: i32,
    pub uvlock: bool,
}

#[derive(Clone, Debug)]
pub(crate) enum Cond {
    And(Vec<Cond>),
    Or(Vec<Cond>),
    /// property, accepted values, negated
    Prop(String, Vec<String>, bool),
}

#[derive(Default, Debug)]
pub(crate) struct RawBlockState {
    /// (required properties, chosen model)
    pub variants: Vec<(Vec<(String, String)>, RawVariant)>,
    pub multipart: Vec<(Option<Cond>, RawVariant)>,
}

fn json_str(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        Value::Bool(b) => b.to_string(),
        Value::Number(n) => n.to_string(),
        _ => String::new(),
    }
}

/// Parse one variant or a weighted list (pick highest weight, first on ties).
fn parse_variant(v: &Value) -> Option<RawVariant> {
    let one = |o: &Value| -> Option<(RawVariant, i64)> {
        let model = norm_id(o.get("model")?.as_str()?);
        let x = o.get("x").and_then(Value::as_i64).unwrap_or(0) as i32;
        let y = o.get("y").and_then(Value::as_i64).unwrap_or(0) as i32;
        let uvlock = o.get("uvlock").and_then(Value::as_bool).unwrap_or(false);
        let w = o.get("weight").and_then(Value::as_i64).unwrap_or(1);
        Some((RawVariant { model, x, y, uvlock }, w))
    };
    match v {
        Value::Array(a) => {
            let mut best: Option<(RawVariant, i64)> = None;
            for e in a {
                if let Some((rv, w)) = one(e) {
                    if best.as_ref().is_none_or(|b| w > b.1) {
                        best = Some((rv, w));
                    }
                }
            }
            best.map(|b| b.0)
        }
        o => one(o).map(|b| b.0),
    }
}

fn parse_cond(v: &Value) -> Option<Cond> {
    let o = v.as_object()?;
    if let Some(a) = o.get("OR").and_then(Value::as_array) {
        return Some(Cond::Or(a.iter().filter_map(parse_cond).collect()));
    }
    if let Some(a) = o.get("AND").and_then(Value::as_array) {
        return Some(Cond::And(a.iter().filter_map(parse_cond).collect()));
    }
    let mut parts = Vec::new();
    for (k, val) in o {
        let s = json_str(val);
        let (neg, s) = match s.strip_prefix('!') {
            Some(r) => (true, r.to_string()),
            None => (false, s),
        };
        parts.push(Cond::Prop(k.clone(), s.split('|').map(str::to_string).collect(), neg));
    }
    Some(Cond::And(parts))
}

pub(crate) fn parse_blockstate(bytes: &[u8]) -> Option<RawBlockState> {
    let v: Value = serde_json::from_slice(bytes).ok()?;
    let mut bs = RawBlockState::default();
    if let Some(vars) = v.get("variants").and_then(Value::as_object) {
        for (key, val) in vars {
            let Some(rv) = parse_variant(val) else { continue };
            let mut props = Vec::new();
            if !key.is_empty() && key != "normal" {
                for kv in key.split(',') {
                    if let Some((k, v)) = kv.split_once('=') {
                        props.push((k.trim().to_string(), v.trim().to_string()));
                    }
                }
            }
            bs.variants.push((props, rv));
        }
    }
    if let Some(parts) = v.get("multipart").and_then(Value::as_array) {
        for p in parts {
            let Some(rv) = p.get("apply").and_then(parse_variant) else { continue };
            let cond = p.get("when").and_then(parse_cond);
            bs.multipart.push((cond, rv));
        }
    }
    Some(bs)
}

/// Common default property values, used when a state string omits a property.
fn defaults(prop: &str) -> &'static [&'static str] {
    match prop {
        "axis" => &["y"],
        "facing" => &["north", "down"],
        "half" => &["bottom", "lower"],
        "type" => &["bottom", "single"],
        "north" | "south" | "east" | "west" => &["false", "none"],
        "up" => &["true"],
        "down" => &["false"],
        "snowy" | "waterlogged" | "lit" | "powered" | "open" | "triggered" | "occupied" | "attached"
        | "hanging" | "in_wall" | "persistent" | "extended" | "short" | "enabled" | "inverted"
        | "drag" | "has_book" | "bottom" | "berries" | "disarmed" | "conditional" | "locked"
        | "unstable" | "eye" | "has_record" => &["false"],
        "shape" => &["straight", "north_south"],
        "layers" | "pickles" | "eggs" | "candles" | "bites" | "delay" | "flower_amount" => &["1", "0"],
        "age" | "level" | "power" | "moisture" | "stage" | "rotation" | "distance" | "note"
        | "charges" | "hatch" | "honey_level" | "dusted" => &["0", "1"],
        "face" => &["wall", "floor"],
        "part" => &["foot", "head"],
        "hinge" => &["left"],
        "attachment" => &["floor"],
        "leaves" => &["none"],
        "thickness" => &["tip"],
        "vertical_direction" => &["up"],
        "orientation" => &["north_up"],
        "mode" => &["compare", "save"],
        "tilt" => &["none"],
        _ => &[],
    }
}

fn prop_matches(state: &[(&str, &str)], k: &str, accept: &dyn Fn(&str) -> bool) -> bool {
    match state.iter().find(|(sk, _)| *sk == k) {
        Some((_, v)) => accept(v),
        None => defaults(k).iter().any(|d| accept(d)),
    }
}

impl Cond {
    pub fn eval(&self, state: &[(&str, &str)]) -> bool {
        match self {
            Cond::And(v) => v.iter().all(|c| c.eval(state)),
            Cond::Or(v) => v.iter().any(|c| c.eval(state)),
            Cond::Prop(k, vals, neg) => {
                prop_matches(state, k, &|v| vals.iter().any(|a| a == v) != *neg)
            }
        }
    }
}

/// Pick the variant matching `state`: exact match first, else the one best explained by defaults.
pub(crate) fn select_variant<'a, T>(vars: &'a [(Vec<(String, String)>, T)], state: &[(&str, &str)]) -> Option<&'a T> {
    let mut best: Option<(u32, &T)> = None;
    for (req, t) in vars {
        let mut penalty = 0u32;
        let mut ok = true;
        for (k, v) in req {
            match state.iter().find(|(sk, _)| sk == k) {
                Some((_, sv)) => {
                    if sv != v {
                        ok = false;
                        break;
                    }
                }
                None => {
                    let d = defaults(k);
                    penalty += match d.iter().position(|x| x == v) {
                        Some(i) => 1 + i as u32,
                        None => 10,
                    };
                }
            }
        }
        if ok && best.as_ref().is_none_or(|b| penalty < b.0) {
            best = Some((penalty, t));
            if penalty == 0 {
                break;
            }
        }
    }
    best.map(|b| b.1).or_else(|| vars.first().map(|v| &v.1))
}

// ---------------------------------------------------------------- models

#[derive(Clone, Debug)]
pub(crate) struct FaceDef {
    pub uv: Option<[f32; 4]>,
    pub texture: String,
    pub cull: Option<Face>,
    pub rotation: i32,
    pub tint: bool,
}

#[derive(Clone, Debug)]
pub(crate) struct ElemRot {
    pub origin: [f32; 3],
    /// (axis 0..3, degrees) applied in order
    pub rots: Vec<(usize, f32)>,
    pub rescale: bool,
}

#[derive(Clone, Debug)]
pub(crate) struct Element {
    pub from: [f32; 3],
    pub to: [f32; 3],
    pub rotation: Option<ElemRot>,
    pub shade: bool,
    pub faces: Vec<(Face, FaceDef)>,
}

#[derive(Clone, Debug, Default)]
pub(crate) struct RawModel {
    pub parent: Option<String>,
    pub textures: Vec<(String, String)>,
    pub elements: Option<Vec<Element>>,
    pub render_type: Option<String>,
}

fn arr3(v: Option<&Value>) -> Option<[f32; 3]> {
    let a = v?.as_array()?;
    Some([a.first()?.as_f64()? as f32, a.get(1)?.as_f64()? as f32, a.get(2)?.as_f64()? as f32])
}

fn axis_idx(s: &str) -> Option<usize> {
    match s {
        "x" => Some(0),
        "y" => Some(1),
        "z" => Some(2),
        _ => None,
    }
}

pub(crate) fn parse_model(bytes: &[u8]) -> Option<RawModel> {
    let v: Value = serde_json::from_slice(bytes).ok()?;
    let mut m = RawModel {
        parent: v.get("parent").and_then(Value::as_str).map(norm_id),
        ..Default::default()
    };
    m.render_type = v.get("render_type").and_then(Value::as_str).map(str::to_string);
    if let Some(t) = v.get("textures").and_then(Value::as_object) {
        for (k, val) in t {
            let s = match val {
                Value::String(s) => s.clone(),
                Value::Object(o) => o.get("sprite").and_then(Value::as_str).unwrap_or("").to_string(),
                _ => continue,
            };
            m.textures.push((k.clone(), s));
        }
    }
    if let Some(els) = v.get("elements").and_then(Value::as_array) {
        let mut out = Vec::with_capacity(els.len());
        for e in els {
            let (Some(from), Some(to)) = (arr3(e.get("from")), arr3(e.get("to"))) else { continue };
            let rotation = e.get("rotation").and_then(|r| {
                let origin = arr3(r.get("origin")).unwrap_or([8.0; 3]);
                let rescale = r.get("rescale").and_then(Value::as_bool).unwrap_or(false);
                let mut rots = Vec::new();
                if let (Some(ax), Some(an)) = (r.get("axis").and_then(Value::as_str), r.get("angle").and_then(Value::as_f64)) {
                    rots.push((axis_idx(ax)?, an as f32));
                } else {
                    for (i, k) in ["x", "y", "z"].iter().enumerate() {
                        if let Some(a) = r.get(*k).and_then(Value::as_f64) {
                            rots.push((i, a as f32));
                        }
                    }
                }
                Some(ElemRot { origin, rots, rescale })
            });
            let mut faces = Vec::new();
            if let Some(fs) = e.get("faces").and_then(Value::as_object) {
                for (fname, f) in fs {
                    let Some(dir) = Face::from_name(fname) else { continue };
                    let uv = f.get("uv").and_then(Value::as_array).and_then(|a| {
                        Some([a.first()?.as_f64()? as f32, a.get(1)?.as_f64()? as f32, a.get(2)?.as_f64()? as f32, a.get(3)?.as_f64()? as f32])
                    });
                    faces.push((
                        dir,
                        FaceDef {
                            uv,
                            texture: f.get("texture").and_then(Value::as_str).unwrap_or("#missing").to_string(),
                            cull: f.get("cullface").and_then(Value::as_str).and_then(Face::from_name),
                            rotation: f.get("rotation").and_then(Value::as_i64).unwrap_or(0) as i32,
                            tint: f.get("tintindex").and_then(Value::as_i64).is_some_and(|t| t >= 0),
                        },
                    ));
                }
            }
            out.push(Element {
                from,
                to,
                rotation,
                shade: e.get("shade").and_then(Value::as_bool).unwrap_or(true),
                faces,
            });
        }
        m.elements = Some(out);
    }
    Some(m)
}

/// A model with its parent chain flattened.
pub(crate) struct Resolved<'a> {
    pub textures: HashMap<&'a str, &'a str>,
    pub elements: &'a [Element],
    /// id of the model that provided the elements
    pub element_owner: Option<&'a str>,
    pub render_type: Option<&'a str>,
}

pub(crate) fn resolve<'a>(models: &'a HashMap<String, Option<RawModel>>, id: &'a str) -> Option<Resolved<'a>> {
    let mut r = Resolved { textures: HashMap::new(), elements: &[], element_owner: None, render_type: None };
    let mut cur: Option<&'a str> = Some(id);
    let mut depth = 0;
    let mut found = false;
    while let Some(c) = cur {
        depth += 1;
        if depth > 32 {
            break;
        }
        let Some(Some(m)) = models.get(c) else { break };
        found = true;
        for (k, v) in &m.textures {
            r.textures.entry(k.as_str()).or_insert(v.as_str());
        }
        if r.element_owner.is_none() {
            if let Some(e) = &m.elements {
                r.elements = e;
                r.element_owner = Some(c);
            }
        }
        if r.render_type.is_none() {
            r.render_type = m.render_type.as_deref();
        }
        cur = m.parent.as_deref();
    }
    found.then_some(r)
}

impl Resolved<'_> {
    /// Resolve `#var` / `var` / sprite id to a normalized sprite id.
    pub fn texture(&self, r: &str) -> Option<String> {
        let mut cur = r;
        for _ in 0..16 {
            match cur.strip_prefix('#') {
                Some(var) => cur = self.textures.get(var)?,
                None => {
                    if cur.is_empty() || cur.starts_with("missing") {
                        return None;
                    }
                    return Some(norm_id(cur));
                }
            }
        }
        None
    }

    /// Face `texture` fields are always variable names (`#all` and `all` are equivalent).
    pub fn face_texture(&self, r: &str) -> Option<String> {
        let var = r.trim_start_matches('#');
        let v = self.textures.get(var)?;
        self.texture(v)
    }

    pub fn is_cross(&self) -> bool {
        matches!(self.element_owner, Some("minecraft:block/cross" | "minecraft:block/tinted_cross"))
    }

    /// Every sprite this model can reference.
    pub fn all_textures(&self) -> Vec<String> {
        let mut out: Vec<String> = self
            .elements
            .iter()
            .flat_map(|e| e.faces.iter())
            .filter_map(|(_, f)| self.face_texture(&f.texture))
            .collect();
        if let Some(p) = self.texture("#particle") {
            out.push(p);
        }
        out
    }
}

// ---------------------------------------------------------------- baking

#[derive(Clone, Debug, Default)]
pub(crate) struct Baked {
    pub quads: Vec<Quad>,
    pub cube: Option<[FaceTex; 6]>,
    pub cross: Option<FaceTex>,
    pub particle: u16,
    pub particle_name: Option<String>,
    pub render_type: Option<String>,
}

type M3 = [[f32; 3]; 3];

fn mul(a: &M3, v: [f32; 3]) -> [f32; 3] {
    [
        a[0][0] * v[0] + a[0][1] * v[1] + a[0][2] * v[2],
        a[1][0] * v[0] + a[1][1] * v[1] + a[1][2] * v[2],
        a[2][0] * v[0] + a[2][1] * v[1] + a[2][2] * v[2],
    ]
}

fn mat_mul(a: &M3, b: &M3) -> M3 {
    let mut r = [[0.0; 3]; 3];
    for i in 0..3 {
        for j in 0..3 {
            r[i][j] = (0..3).map(|k| a[i][k] * b[k][j]).sum();
        }
    }
    r
}

fn rot(axis: usize, deg: f32) -> M3 {
    let d = deg.rem_euclid(360.0);
    let (s, c) = if d == 0.0 {
        (0.0, 1.0)
    } else if d == 90.0 {
        (1.0, 0.0)
    } else if d == 180.0 {
        (0.0, -1.0)
    } else if d == 270.0 {
        (-1.0, 0.0)
    } else {
        let r = deg.to_radians();
        (r.sin(), r.cos())
    };
    match axis {
        0 => [[1.0, 0.0, 0.0], [0.0, c, -s], [0.0, s, c]],
        1 => [[c, 0.0, s], [0.0, 1.0, 0.0], [-s, 0.0, c]],
        _ => [[c, -s, 0.0], [s, c, 0.0], [0.0, 0.0, 1.0]],
    }
}

fn default_uv(dir: Face, f: [f32; 3], t: [f32; 3]) -> [f32; 4] {
    match dir {
        Face::NegY => [f[0], 16.0 - t[2], t[0], 16.0 - f[2]],
        Face::PosY => [f[0], f[2], t[0], t[2]],
        Face::NegZ => [16.0 - t[0], 16.0 - t[1], 16.0 - f[0], 16.0 - f[1]],
        Face::PosZ => [f[0], 16.0 - t[1], t[0], 16.0 - f[1]],
        Face::NegX => [f[2], 16.0 - t[1], t[2], 16.0 - f[1]],
        Face::PosX => [16.0 - t[2], 16.0 - t[1], 16.0 - f[2], 16.0 - f[1]],
    }
}

/// uvlock projection of a (0..16) position onto a face's texture plane.
fn project_uv(dir: Face, p: [f32; 3]) -> [f32; 2] {
    match dir {
        Face::NegY => [p[0], 16.0 - p[2]],
        Face::PosY => [p[0], p[2]],
        Face::NegZ => [16.0 - p[0], 16.0 - p[1]],
        Face::PosZ => [p[0], 16.0 - p[1]],
        Face::NegX => [p[2], 16.0 - p[1]],
        Face::PosX => [16.0 - p[2], 16.0 - p[1]],
    }
}

fn nearest_face(n: [f32; 3]) -> (Face, bool) {
    let (mut best, mut bv) = (0usize, 0.0f32);
    for (i, v) in n.iter().enumerate() {
        if v.abs() > bv {
            bv = v.abs();
            best = i;
        }
    }
    let f = Face::ALL[best * 2 + (n[best] > 0.0) as usize];
    (f, bv > 0.999)
}

fn snap(v: f32) -> f32 {
    let r = (v * 1e4).round() / 1e4;
    if r == 0.0 { 0.0 } else { r }
}

pub(crate) fn bake(
    m: &Resolved,
    x: i32,
    y: i32,
    uvlock: bool,
    tex: &mut TextureStore,
) -> Baked {
    let layer_of = |tex: &TextureStore, r: &str| -> u16 { m.face_texture(r).and_then(|n| tex.get(&n)).unwrap_or(0) };
    let particle_name = m.texture("#particle");
    let mut b = Baked {
        particle: particle_name.as_deref().and_then(|n| tex.get(n)).unwrap_or(0),
        particle_name,
        render_type: m.render_type.map(str::to_string),
        ..Default::default()
    };
    let rotated = x.rem_euclid(360) != 0 || y.rem_euclid(360) != 0;
    let state_rot = mat_mul(&rot(1, -(y as f32)), &rot(0, -(x as f32)));

    for el in m.elements {
        let (ermat, escale) = match &el.rotation {
            Some(r) if !r.rots.is_empty() => {
                let mut mtx = rot(0, 0.0);
                for &(ax, an) in &r.rots {
                    mtx = mat_mul(&rot(ax, an), &mtx);
                }
                let mut scale = [1.0f32; 3];
                if r.rescale && r.rots.len() == 1 {
                    let (ax, an) = r.rots[0];
                    let s = 1.0 / an.to_radians().cos().abs().max(1e-3);
                    for (i, sc) in scale.iter_mut().enumerate() {
                        if i != ax {
                            *sc = s;
                        }
                    }
                }
                (Some((mtx, r.origin)), scale)
            }
            _ => (None, [1.0; 3]),
        };
        for (dir, f) in &el.faces {
            let di = *dir as usize;
            let mut pos = [[0.0f32; 3]; 4];
            for k in 0..4 {
                for a in 0..3 {
                    pos[k][a] = if FACE_CORNERS[di][k][a] == 0.0 { el.from[a] } else { el.to[a] };
                }
            }
            let r = f.uv.unwrap_or_else(|| default_uv(*dir, el.from, el.to));
            let mut uv = [[0.0f32; 2]; 4];
            let shift = (f.rotation / 90).rem_euclid(4) as usize;
            for (k, u) in uv.iter_mut().enumerate() {
                *u = match (k + shift) % 4 {
                    0 => [r[0], r[1]],
                    1 => [r[0], r[3]],
                    2 => [r[2], r[3]],
                    _ => [r[2], r[1]],
                };
            }
            let mut normal = dir.normal_f();
            if let Some((mtx, o)) = &ermat {
                for p in pos.iter_mut() {
                    let v = mul(mtx, [p[0] - o[0], p[1] - o[1], p[2] - o[2]]);
                    *p = [v[0] * escale[0] + o[0], v[1] * escale[1] + o[1], v[2] * escale[2] + o[2]];
                }
                normal = mul(mtx, normal);
            }
            let mut cull = f.cull;
            if rotated {
                for p in pos.iter_mut() {
                    let v = mul(&state_rot, [p[0] - 8.0, p[1] - 8.0, p[2] - 8.0]);
                    *p = [v[0] + 8.0, v[1] + 8.0, v[2] + 8.0];
                }
                normal = mul(&state_rot, normal);
                cull = cull.map(|c| nearest_face(mul(&state_rot, c.normal_f())).0);
            }
            for p in pos.iter_mut() {
                for c in p.iter_mut() {
                    *c = snap(*c);
                }
            }
            let (fdir, aligned) = nearest_face(normal);
            if uvlock && rotated && aligned {
                for k in 0..4 {
                    uv[k] = project_uv(fdir, pos[k]);
                }
            }
            b.quads.push(Quad {
                pos: pos.map(|p| p.map(|c| c / 16.0)),
                uv: uv.map(|u| u.map(|c| c / 16.0)),
                layer: layer_of(tex, &f.texture),
                tinted: f.tint,
                cull,
                face: fdir,
                normal,
                shade: el.shade,
            });
        }
    }

    if m.is_cross() && !rotated {
        if let Some(q) = b.quads.first() {
            b.cross = Some(FaceTex { layer: q.layer, tinted: q.tinted, rot: 0 });
        }
    }
    if b.cross.is_none() {
        b.cube = classify_cube(&b.quads, tex);
    }
    b
}

fn close(a: f32, b: f32) -> bool {
    (a - b).abs() < 1e-3
}

/// If the quads form a full unit cube (possibly with stacked full-cube overlays), return per-face textures.
fn classify_cube(quads: &[Quad], tex: &mut TextureStore) -> Option<[FaceTex; 6]> {
    if quads.len() < 6 {
        return None;
    }
    let mut per: [Vec<FaceTex>; 6] = Default::default();
    for q in quads {
        let (d, aligned) = nearest_face(q.normal);
        if !aligned {
            return None;
        }
        let di = d as usize;
        let mut ks = [0usize; 4];
        for (i, p) in q.pos.iter().enumerate() {
            let k = FACE_CORNERS[di].iter().position(|c| (0..3).all(|a| close(c[a], p[a])))?;
            ks[i] = k;
        }
        // all four corners distinct
        let mut seen = [false; 4];
        for k in ks {
            if seen[k] {
                return None;
            }
            seen[k] = true;
        }
        let r = (0..4).find(|&r| (0..2).all(|c| close(q.uv[0][c], CORNER_UV[(ks[0] + r) % 4][c])))?;
        for i in 1..4 {
            let want = CORNER_UV[(ks[i] + r) % 4];
            if !close(q.uv[i][0], want[0]) || !close(q.uv[i][1], want[1]) {
                return None;
            }
        }
        per[di].push(FaceTex { layer: q.layer, tinted: q.tinted, rot: r as u8 });
    }
    if per.iter().any(Vec::is_empty) {
        return None;
    }
    let mut out = [FaceTex::default(); 6];
    for (di, list) in per.iter().enumerate() {
        let mut base = list[0];
        for over in &list[1..] {
            // Tinted overlays (grass side) can't be baked; untinted ones (ore overlays) are composited.
            if over.tinted || base.tinted || over.rot != base.rot {
                continue;
            }
            base.layer = tex.composite(base.layer, over.layer);
        }
        out[di] = base;
    }
    Some(out)
}

/// Area of a quad (any units).
pub(crate) fn quad_area(q: &Quad) -> f32 {
    let a = [q.pos[1][0] - q.pos[0][0], q.pos[1][1] - q.pos[0][1], q.pos[1][2] - q.pos[0][2]];
    let b = [q.pos[3][0] - q.pos[0][0], q.pos[3][1] - q.pos[0][1], q.pos[3][2] - q.pos[0][2]];
    let c = [a[1] * b[2] - a[2] * b[1], a[2] * b[0] - a[0] * b[2], a[0] * b[1] - a[1] * b[0]];
    (c[0] * c[0] + c[1] * c[1] + c[2] * c[2]).sqrt()
}
