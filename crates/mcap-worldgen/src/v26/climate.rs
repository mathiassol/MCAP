//! `Climate` parameter lists, the R-tree search and the overworld preset
//! (`OverworldBiomeBuilder`, 26.3/26.4 variants).

use mcap_core::{biome, BiomeId};
use serde_json::Value;

#[inline]
pub fn quantize(v: f32) -> i64 {
    (v * 10000.0f32) as i64
}

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub struct Param {
    pub min: i64,
    pub max: i64,
}

impl Param {
    pub fn span(a: f32, b: f32) -> Param {
        Param { min: quantize(a), max: quantize(b) }
    }
    pub fn point(a: f32) -> Param {
        Param::span(a, a)
    }
    pub fn join(a: Param, b: Param) -> Param {
        Param { min: a.min, max: b.max }
    }
    #[inline]
    fn distance(&self, t: i64, plus_one: bool) -> i64 {
        let above = t - self.max + if plus_one { 1 } else { 0 };
        let below = self.min - t;
        if above > 0 { above } else { below.max(0) }
    }
    fn span_with(&self, o: Option<Param>) -> Param {
        match o {
            None => *self,
            Some(o) => Param { min: self.min.min(o.min), max: self.max.max(o.max) },
        }
    }
}

#[derive(Clone, Debug)]
pub struct Point {
    /// temperature, humidity, continentalness, erosion, depth, weirdness, offset(point)
    pub p: [Param; 7],
}

impl Point {
    pub fn new(t: Param, h: Param, c: Param, e: Param, d: Param, w: Param, offset: f32) -> Point {
        let o = quantize(offset);
        Point { p: [t, h, c, e, d, w, Param { min: o, max: o }] }
    }
}

enum Node {
    Leaf { space: [Param; 7], value: BiomeId },
    Sub { space: [Param; 7], children: Vec<Node> },
}

impl Node {
    fn space(&self) -> &[Param; 7] {
        match self {
            Node::Leaf { space, .. } | Node::Sub { space, .. } => space,
        }
    }
    #[inline]
    fn distance(&self, t: &[i64; 7], plus_one: bool) -> i64 {
        let s = self.space();
        let mut d = 0i64;
        for i in 0..7 {
            let v = s[i].distance(t[i], plus_one);
            d = d.wrapping_add(v.wrapping_mul(v));
        }
        d
    }
}

fn center(p: &Param) -> i64 {
    (p.min + p.max) / 2
}

fn build_space(children: &[Node]) -> [Param; 7] {
    let mut b: [Option<Param>; 7] = [None; 7];
    for c in children {
        for (d, slot) in b.iter_mut().enumerate() {
            *slot = Some(c.space()[d].span_with(*slot));
        }
    }
    b.map(|p| p.unwrap())
}

fn sort_nodes(nodes: &mut [Node], dim: usize, absolute: bool) {
    let key = |n: &Node, d: usize| {
        let c = center(&n.space()[d]);
        if absolute { c.abs() } else { c }
    };
    nodes.sort_by(|a, b| {
        for k in 0..7 {
            let d = (dim + k) % 7;
            let o = key(a, d).cmp(&key(b, d));
            if o != std::cmp::Ordering::Equal {
                return o;
            }
        }
        std::cmp::Ordering::Equal
    });
}

fn cost(s: &[Param; 7]) -> i64 {
    s.iter().map(|p| (p.max - p.min).abs()).sum()
}

fn bucketize(nodes: Vec<Node>, per: usize) -> Vec<Node> {
    let n = nodes.len();
    let expected = (per as f64).powf(((n as f64 - 0.01).ln() / (per as f64).ln()).floor()) as usize;
    let mut buckets = Vec::new();
    let mut cur: Vec<Node> = Vec::new();
    for c in nodes {
        cur.push(c);
        if cur.len() >= expected {
            let space = build_space(&cur);
            buckets.push(Node::Sub { space, children: std::mem::take(&mut cur) });
        }
    }
    if !cur.is_empty() {
        let space = build_space(&cur);
        buckets.push(Node::Sub { space, children: cur });
    }
    buckets
}

fn build(mut children: Vec<Node>, per: usize) -> Node {
    if children.len() == 1 {
        return children.pop().unwrap();
    }
    if children.len() <= per {
        children.sort_by_key(|n| {
            let mut t = 0i64;
            for p in n.space() {
                t += center(p).abs();
            }
            t
        });
        let space = build_space(&children);
        return Node::Sub { space, children };
    }
    let mut best_cost = i64::MAX;
    let mut best_dim = 0;
    for d in 0..7 {
        sort_nodes(&mut children, d, false);
        // Cost of bucketizing in this order (computed without consuming the list).
        let n = children.len();
        let expected = (per as f64).powf(((n as f64 - 0.01).ln() / (per as f64).ln()).floor()) as usize;
        let mut total = 0i64;
        for chunk in children.chunks(expected) {
            total += cost(&build_space(chunk));
        }
        if best_cost > total {
            best_cost = total;
            best_dim = d;
        }
    }
    sort_nodes(&mut children, best_dim, false);
    let mut buckets = bucketize(children, per);
    sort_nodes(&mut buckets, best_dim, true);
    let built: Vec<Node> = buckets
        .into_iter()
        .map(|b| match b {
            Node::Sub { children, .. } => build(children, per),
            leaf => leaf,
        })
        .collect();
    let space = build_space(&built);
    Node::Sub { space, children: built }
}

/// Flattened R-tree node: children of a subtree are stored contiguously.
#[derive(Clone)]
struct Flat {
    min: [i32; 7],
    /// Max with the 26.4 "+1" folded in (above-distance = t - max_e).
    max_e: [i32; 7],
    first: u32,
    count: u32,
    value: BiomeId,
}

impl Flat {
    #[inline(always)]
    fn distance(&self, t: &[i64; 7]) -> i64 {
        let mut d = 0i64;
        for i in 0..7 {
            let ti = t[i];
            let above = ti - self.max_e[i] as i64;
            let v = if above > 0 { above } else { (self.min[i] as i64 - ti).max(0) };
            d += v * v;
        }
        d
    }
}

fn flatten(root: &Node, plus_one: bool) -> Vec<Flat> {
    fn mk(n: &Node, plus_one: bool) -> Flat {
        let s = n.space();
        let mut f = Flat { min: [0; 7], max_e: [0; 7], first: 0, count: 0, value: biome::UNKNOWN };
        for i in 0..7 {
            f.min[i] = s[i].min as i32;
            f.max_e[i] = (s[i].max - if plus_one { 1 } else { 0 }) as i32;
        }
        if let Node::Leaf { value, .. } = n {
            f.value = *value;
        }
        f
    }
    let mut out = vec![mk(root, plus_one)];
    let mut queue: Vec<(usize, &Node)> = vec![(0, root)];
    while let Some((idx, n)) = queue.pop() {
        if let Node::Sub { children, .. } = n {
            let first = out.len();
            for c in children {
                out.push(mk(c, plus_one));
            }
            out[idx].first = first as u32;
            out[idx].count = children.len() as u32;
            for (k, c) in children.iter().enumerate() {
                queue.push((first + k, c));
            }
        }
    }
    out
}

/// Opaque R-tree search candidate (index of the last leaf found).
pub type Cand = u32;

/// `Climate.ParameterList` with its R-tree.
pub struct ParameterList {
    nodes: Vec<Flat>,
    pub values: Vec<BiomeId>,
}

impl ParameterList {
    /// `RTree.SubTree.search` on the flat tree.
    fn search(&self, n: u32, t: &[i64; 7], cand: Option<u32>) -> u32 {
        let node = &self.nodes[n as usize];
        if node.count == 0 {
            return n;
        }
        let mut min_d = match cand {
            None => i64::MAX,
            Some(c) => self.nodes[c as usize].distance(t),
        };
        let mut closest = cand;
        for ci in node.first..node.first + node.count {
            let cd = self.nodes[ci as usize].distance(t);
            if min_d > cd {
                let leaf = self.search(ci, t, closest);
                let ld = if leaf == ci { cd } else { self.nodes[leaf as usize].distance(t) };
                if min_d > ld {
                    min_d = ld;
                    closest = Some(leaf);
                }
            }
        }
        closest.unwrap()
    }
}

impl ParameterList {
    /// `plus_one`: 26.4's `Parameter.distance` adds 1 to the "above" distance.
    pub fn new(entries: Vec<(Point, BiomeId)>, plus_one: bool) -> ParameterList {
        let mut values: Vec<BiomeId> = Vec::new();
        for (_, b) in &entries {
            if !values.contains(b) {
                values.push(*b);
            }
        }
        let leaves: Vec<Node> = entries.into_iter().map(|(p, v)| Node::Leaf { space: p.p, value: v }).collect();
        let root = build(leaves, 19);
        ParameterList { nodes: flatten(&root, plus_one), values }
    }

    #[inline]
    pub fn find(&self, t: &[i64; 6]) -> BiomeId {
        self.find_warm(t, &mut None)
    }

    /// Search with the game's warm-start candidate (`RTree.lastResult`): the previous
    /// result is tried first and wins exact distance ties.
    #[inline]
    pub fn find_warm(&self, t: &[i64; 6], last: &mut Option<Cand>) -> BiomeId {
        let tt = [t[0], t[1], t[2], t[3], t[4], t[5], 0];
        let leaf = self.search(0, &tt, *last);
        *last = Some(leaf);
        self.nodes[leaf as usize].value
    }

    /// All leaves ranked by distance (debugging ties).
    pub fn ranked(&self, t: &[i64; 6]) -> Vec<(i64, BiomeId)> {
        let tt = [t[0], t[1], t[2], t[3], t[4], t[5], 0];
        let mut out: Vec<(i64, BiomeId)> =
            self.nodes.iter().filter(|n| n.count == 0).map(|n| (n.distance(&tt), n.value)).collect();
        out.sort_by_key(|x| x.0);
        out
    }

    /// Parse an explicit `biomes` list (`[{biome, parameters:{...}}]`).
    pub fn parse_explicit(list: &[Value], plus_one: bool) -> ParameterList {
        let mut entries = Vec::new();
        for e in list {
            let Some(b) = e.get("biome").and_then(Value::as_str) else { continue };
            let Some(p) = e.get("parameters") else { continue };
            let param = |k: &str| -> Param {
                match p.get(k) {
                    Some(Value::Array(a)) if a.len() == 2 => {
                        Param::span(a[0].as_f64().unwrap_or(0.0) as f32, a[1].as_f64().unwrap_or(0.0) as f32)
                    }
                    Some(Value::Object(o)) => Param::span(
                        o.get("min").and_then(Value::as_f64).unwrap_or(0.0) as f32,
                        o.get("max").and_then(Value::as_f64).unwrap_or(0.0) as f32,
                    ),
                    Some(v) => Param::point(v.as_f64().unwrap_or(0.0) as f32),
                    None => Param::point(0.0),
                }
            };
            let off = p.get("offset").and_then(Value::as_f64).unwrap_or(0.0) as f32;
            entries.push((
                Point::new(
                    param("temperature"),
                    param("humidity"),
                    param("continentalness"),
                    param("erosion"),
                    param("depth"),
                    param("weirdness"),
                    off,
                ),
                biome::id(b),
            ));
        }
        ParameterList::new(entries, plus_one)
    }

    pub fn nether(plus_one: bool) -> ParameterList {
        let p = |t: f32, h: f32, o: f32, b: &str| {
            let z = Param::point(0.0);
            (Point::new(Param::point(t), Param::point(h), z, z, z, z, o), biome::id(b))
        };
        ParameterList::new(
            vec![
                p(0.0, 0.0, 0.0, "minecraft:nether_wastes"),
                p(0.0, -0.5, 0.0, "minecraft:soul_sand_valley"),
                p(0.4, 0.0, 0.0, "minecraft:crimson_forest"),
                p(0.0, 0.5, 0.375, "minecraft:warped_forest"),
                p(-0.5, 0.0, 0.175, "minecraft:basalt_deltas"),
            ],
            plus_one,
        )
    }

    pub fn overworld(v26_4: bool) -> ParameterList {
        let mut b = OverworldBuilder::new(v26_4);
        b.add_biomes();
        ParameterList::new(b.out, v26_4)
    }
}

// ---------------------------------------------------------------------------------------
// OverworldBiomeBuilder

type B = &'static str;

struct OverworldBuilder {
    v26_4: bool,
    out: Vec<(Point, BiomeId)>,
    full: Param,
    temps: [Param; 5],
    hums: [Param; 5],
    eros: [Param; 7],
    frozen: Param,
    unfrozen: Param,
    mushroom: Param,
    deep_ocean: Param,
    ocean: Param,
    coast: Param,
    inland: Param,
    near: Param,
    mid: Param,
    far: Param,
}

const OCEANS: [[B; 5]; 2] = [
    ["deep_frozen_ocean", "deep_cold_ocean", "deep_ocean", "deep_lukewarm_ocean", "warm_ocean"],
    ["frozen_ocean", "cold_ocean", "ocean", "lukewarm_ocean", "warm_ocean"],
];
const MIDDLE: [[B; 5]; 5] = [
    ["snowy_plains", "snowy_plains", "snowy_plains", "snowy_taiga", "taiga"],
    ["plains", "plains", "forest", "taiga", "old_growth_spruce_taiga"],
    ["flower_forest", "plains", "forest", "birch_forest", "dark_forest"],
    ["savanna", "savanna", "forest", "jungle", "jungle"],
    ["desert", "desert", "desert", "desert", "desert"],
];
const MIDDLE_VARIANT: [[Option<B>; 5]; 5] = [
    [Some("ice_spikes"), None, Some("snowy_taiga"), None, None],
    [Some("dappled_forest"), None, None, None, Some("old_growth_pine_taiga")],
    [Some("sunflower_plains"), None, None, Some("old_growth_birch_forest"), None],
    [None, None, Some("plains"), Some("sparse_jungle"), Some("bamboo_jungle")],
    [None, None, None, None, None],
];
const PLATEAU: [[B; 5]; 5] = [
    ["snowy_plains", "snowy_plains", "snowy_plains", "snowy_taiga", "snowy_taiga"],
    ["meadow", "meadow", "forest", "taiga", "old_growth_spruce_taiga"],
    ["meadow", "meadow", "meadow", "meadow", "pale_garden"],
    ["savanna_plateau", "savanna_plateau", "forest", "forest", "jungle"],
    ["badlands", "badlands", "badlands", "wooded_badlands", "wooded_badlands"],
];
const PLATEAU_VARIANT: [[Option<B>; 5]; 5] = [
    [Some("ice_spikes"), None, None, None, None],
    [Some("cherry_grove"), None, Some("meadow"), Some("meadow"), Some("old_growth_pine_taiga")],
    [Some("cherry_grove"), Some("cherry_grove"), Some("forest"), Some("birch_forest"), None],
    [None, None, None, None, None],
    [Some("eroded_badlands"), Some("eroded_badlands"), None, None, None],
];
const SHATTERED: [[Option<B>; 5]; 5] = [
    [
        Some("windswept_gravelly_hills"),
        Some("windswept_gravelly_hills"),
        Some("windswept_hills"),
        Some("windswept_forest"),
        Some("windswept_forest"),
    ],
    [
        Some("windswept_gravelly_hills"),
        Some("windswept_gravelly_hills"),
        Some("windswept_hills"),
        Some("windswept_forest"),
        Some("windswept_forest"),
    ],
    [Some("windswept_hills"), Some("windswept_hills"), Some("windswept_hills"), Some("windswept_forest"), Some("windswept_forest")],
    [None, None, None, None, None],
    [None, None, None, None, None],
];

impl OverworldBuilder {
    fn new(v26_4: bool) -> Self {
        let s = Param::span;
        let temps = [s(-1.0, -0.45), s(-0.45, -0.15), s(-0.15, 0.2), s(0.2, 0.55), s(0.55, 1.0)];
        let hums = [s(-1.0, -0.35), s(-0.35, -0.1), s(-0.1, 0.1), s(0.1, 0.3), s(0.3, 1.0)];
        let eros = [s(-1.0, -0.78), s(-0.78, -0.375), s(-0.375, -0.2225), s(-0.2225, 0.05), s(0.05, 0.45), s(0.45, 0.55), s(0.55, 1.0)];
        OverworldBuilder {
            v26_4,
            out: Vec::with_capacity(8000),
            full: s(-1.0, 1.0),
            temps,
            hums,
            eros,
            frozen: temps[0],
            unfrozen: Param::join(temps[1], temps[4]),
            mushroom: s(-1.2, -1.05),
            deep_ocean: s(-1.05, -0.455),
            ocean: s(-0.455, -0.19),
            coast: s(-0.19, -0.11),
            inland: s(-0.11, 0.55),
            near: s(-0.11, 0.03),
            mid: s(0.03, 0.3),
            far: s(0.3, 1.0),
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn surface(&mut self, t: Param, h: Param, c: Param, e: Param, w: Param, offset: f32, b: B) {
        let id = biome::id(b);
        self.out.push((Point::new(t, h, c, e, Param::point(0.0), w, offset), id));
        self.out.push((Point::new(t, h, c, e, Param::point(1.0), w, offset), id));
    }

    #[allow(clippy::too_many_arguments)]
    fn underground(&mut self, t: Param, h: Param, c: Param, e: Param, w: Param, offset: f32, b: B) {
        self.out.push((Point::new(t, h, c, e, Param::span(0.2, 0.9), w, offset), biome::id(b)));
    }

    #[allow(clippy::too_many_arguments)]
    fn bottom(&mut self, t: Param, h: Param, c: Param, e: Param, w: Param, offset: f32, b: B) {
        self.out.push((Point::new(t, h, c, e, Param::point(1.1), w, offset), biome::id(b)));
    }

    fn add_biomes(&mut self) {
        self.off_coast();
        self.inland_biomes();
        self.underground_biomes();
    }

    fn off_coast(&mut self) {
        let f = self.full;
        self.surface(f, f, self.mushroom, f, f, 0.0, "mushroom_fields");
        for ti in 0..5 {
            let t = self.temps[ti];
            self.surface(t, f, self.deep_ocean, f, f, 0.0, OCEANS[0][ti]);
            self.surface(t, f, self.ocean, f, f, 0.0, OCEANS[1][ti]);
        }
    }

    fn inland_biomes(&mut self) {
        let s = Param::span;
        self.mid_slice(s(-1.0, -0.93333334));
        self.high_slice(s(-0.93333334, -0.7666667));
        self.peaks(s(-0.7666667, -0.56666666));
        self.high_slice(s(-0.56666666, -0.4));
        self.mid_slice(s(-0.4, -0.26666668));
        self.low_slice(s(-0.26666668, -0.05));
        self.valleys(s(-0.05, 0.05));
        self.low_slice(s(0.05, 0.26666668));
        self.mid_slice(s(0.26666668, 0.4));
        self.high_slice(s(0.4, 0.56666666));
        self.peaks(s(0.56666666, 0.7666667));
        self.high_slice(s(0.7666667, 0.93333334));
        self.mid_slice(s(0.93333334, 1.0));
    }

    fn peaks(&mut self, w: Param) {
        let j = Param::join;
        for ti in 0..5 {
            let t = self.temps[ti];
            for hi in 0..5 {
                let h = self.hums[hi];
                let middle = self.pick_middle(ti, hi, w);
                let middle_bad = self.pick_middle_or_badlands_if_hot(ti, hi, w);
                let middle_bad_slope = self.pick_middle_or_badlands_if_hot_or_slope_if_cold(ti, hi, w);
                let plateau = self.pick_plateau(ti, hi, w);
                let shattered = self.pick_shattered(ti, hi, w);
                let shattered_sav = self.maybe_windswept_savanna(ti, hi, w, shattered);
                let peak = self.pick_peak(ti, hi, w);
                let (coast, near, mid, far, e) = (self.coast, self.near, self.mid, self.far, self.eros);
                self.surface(t, h, j(coast, far), e[0], w, 0.0, peak);
                self.surface(t, h, j(coast, near), e[1], w, 0.0, middle_bad_slope);
                self.surface(t, h, j(mid, far), e[1], w, 0.0, peak);
                self.surface(t, h, j(coast, near), j(e[2], e[3]), w, 0.0, middle);
                self.surface(t, h, j(mid, far), e[2], w, 0.0, plateau);
                self.surface(t, h, mid, e[3], w, 0.0, middle_bad);
                self.surface(t, h, far, e[3], w, 0.0, plateau);
                self.surface(t, h, j(coast, far), e[4], w, 0.0, middle);
                self.surface(t, h, j(coast, near), e[5], w, 0.0, shattered_sav);
                self.surface(t, h, j(mid, far), e[5], w, 0.0, shattered);
                self.surface(t, h, j(coast, far), e[6], w, 0.0, middle);
            }
        }
    }

    fn high_slice(&mut self, w: Param) {
        let j = Param::join;
        for ti in 0..5 {
            let t = self.temps[ti];
            for hi in 0..5 {
                let h = self.hums[hi];
                let middle = self.pick_middle(ti, hi, w);
                let middle_bad = self.pick_middle_or_badlands_if_hot(ti, hi, w);
                let middle_bad_slope = self.pick_middle_or_badlands_if_hot_or_slope_if_cold(ti, hi, w);
                let plateau = self.pick_plateau(ti, hi, w);
                let shattered = self.pick_shattered(ti, hi, w);
                let middle_sav = self.maybe_windswept_savanna(ti, hi, w, middle);
                let slope = self.pick_slope(ti, hi, w);
                let peak = self.pick_peak(ti, hi, w);
                let (coast, near, mid, far, e) = (self.coast, self.near, self.mid, self.far, self.eros);
                self.surface(t, h, coast, j(e[0], e[1]), w, 0.0, middle);
                self.surface(t, h, near, e[0], w, 0.0, slope);
                self.surface(t, h, j(mid, far), e[0], w, 0.0, peak);
                self.surface(t, h, near, e[1], w, 0.0, middle_bad_slope);
                self.surface(t, h, j(mid, far), e[1], w, 0.0, slope);
                self.surface(t, h, j(coast, near), j(e[2], e[3]), w, 0.0, middle);
                self.surface(t, h, j(mid, far), e[2], w, 0.0, plateau);
                self.surface(t, h, mid, e[3], w, 0.0, middle_bad);
                self.surface(t, h, far, e[3], w, 0.0, plateau);
                self.surface(t, h, j(coast, far), e[4], w, 0.0, middle);
                self.surface(t, h, j(coast, near), e[5], w, 0.0, middle_sav);
                self.surface(t, h, j(mid, far), e[5], w, 0.0, shattered);
                self.surface(t, h, j(coast, far), e[6], w, 0.0, middle);
            }
        }
    }

    fn mid_slice(&mut self, w: Param) {
        let j = Param::join;
        let (f, coast, near, mid, far, e, temps) = (self.full, self.coast, self.near, self.mid, self.far, self.eros, self.temps);
        self.surface(f, f, coast, j(e[0], e[2]), w, 0.0, "stony_shore");
        self.surface(j(temps[1], temps[2]), f, j(near, far), e[6], w, 0.0, "swamp");
        self.surface(j(temps[3], temps[4]), f, j(near, far), e[6], w, 0.0, "mangrove_swamp");
        for ti in 0..5 {
            let t = self.temps[ti];
            for hi in 0..5 {
                let h = self.hums[hi];
                let middle = self.pick_middle(ti, hi, w);
                let middle_bad = self.pick_middle_or_badlands_if_hot(ti, hi, w);
                let middle_bad_slope = self.pick_middle_or_badlands_if_hot_or_slope_if_cold(ti, hi, w);
                let shattered = self.pick_shattered(ti, hi, w);
                let plateau = self.pick_plateau(ti, hi, w);
                let beach = self.pick_beach(ti, hi);
                let middle_sav = self.maybe_windswept_savanna(ti, hi, w, middle);
                let shattered_coast = self.pick_shattered_coast(ti, hi, w);
                let slope = self.pick_slope(ti, hi, w);
                self.surface(t, h, j(near, far), e[0], w, 0.0, slope);
                self.surface(t, h, j(near, mid), e[1], w, 0.0, middle_bad_slope);
                self.surface(t, h, far, e[1], w, 0.0, if ti == 0 { slope } else { plateau });
                self.surface(t, h, near, e[2], w, 0.0, middle);
                self.surface(t, h, mid, e[2], w, 0.0, middle_bad);
                self.surface(t, h, far, e[2], w, 0.0, plateau);
                self.surface(t, h, j(coast, near), e[3], w, 0.0, middle);
                self.surface(t, h, j(mid, far), e[3], w, 0.0, middle_bad);
                if w.max < 0 {
                    self.surface(t, h, coast, e[4], w, 0.0, beach);
                    self.surface(t, h, j(near, far), e[4], w, 0.0, middle);
                } else {
                    self.surface(t, h, j(coast, far), e[4], w, 0.0, middle);
                }
                self.surface(t, h, coast, e[5], w, 0.0, shattered_coast);
                self.surface(t, h, near, e[5], w, 0.0, middle_sav);
                self.surface(t, h, j(mid, far), e[5], w, 0.0, shattered);
                if w.max < 0 {
                    self.surface(t, h, coast, e[6], w, 0.0, beach);
                } else {
                    self.surface(t, h, coast, e[6], w, 0.0, middle);
                }
                if ti == 0 {
                    self.surface(t, h, j(near, far), e[6], w, 0.0, middle);
                }
            }
        }
    }

    fn low_slice(&mut self, w: Param) {
        let j = Param::join;
        let (f, coast, near, mid, far, e, temps) = (self.full, self.coast, self.near, self.mid, self.far, self.eros, self.temps);
        self.surface(f, f, coast, j(e[0], e[2]), w, 0.0, "stony_shore");
        self.surface(j(temps[1], temps[2]), f, j(near, far), e[6], w, 0.0, "swamp");
        self.surface(j(temps[3], temps[4]), f, j(near, far), e[6], w, 0.0, "mangrove_swamp");
        for ti in 0..5 {
            let t = self.temps[ti];
            for hi in 0..5 {
                let h = self.hums[hi];
                let middle = self.pick_middle(ti, hi, w);
                let middle_bad = self.pick_middle_or_badlands_if_hot(ti, hi, w);
                let middle_bad_slope = self.pick_middle_or_badlands_if_hot_or_slope_if_cold(ti, hi, w);
                let beach = self.pick_beach(ti, hi);
                let middle_sav = self.maybe_windswept_savanna(ti, hi, w, middle);
                let shattered_coast = self.pick_shattered_coast(ti, hi, w);
                self.surface(t, h, near, j(e[0], e[1]), w, 0.0, middle_bad);
                self.surface(t, h, j(mid, far), j(e[0], e[1]), w, 0.0, middle_bad_slope);
                self.surface(t, h, near, j(e[2], e[3]), w, 0.0, middle);
                self.surface(t, h, j(mid, far), j(e[2], e[3]), w, 0.0, middle_bad);
                self.surface(t, h, coast, j(e[3], e[4]), w, 0.0, beach);
                self.surface(t, h, j(near, far), e[4], w, 0.0, middle);
                self.surface(t, h, coast, e[5], w, 0.0, shattered_coast);
                self.surface(t, h, near, e[5], w, 0.0, middle_sav);
                self.surface(t, h, j(mid, far), e[5], w, 0.0, middle);
                self.surface(t, h, coast, e[6], w, 0.0, beach);
                if ti == 0 {
                    self.surface(t, h, j(near, far), e[6], w, 0.0, middle);
                }
            }
        }
    }

    fn valleys(&mut self, w: Param) {
        let j = Param::join;
        let (f, fr, un, coast, near, far, inland, e, temps) =
            (self.full, self.frozen, self.unfrozen, self.coast, self.near, self.far, self.inland, self.eros, self.temps);
        self.surface(fr, f, coast, j(e[0], e[1]), w, 0.0, if w.max < 0 { "stony_shore" } else { "frozen_river" });
        self.surface(un, f, coast, j(e[0], e[1]), w, 0.0, if w.max < 0 { "stony_shore" } else { "river" });
        self.surface(fr, f, near, j(e[0], e[1]), w, 0.0, "frozen_river");
        self.surface(un, f, near, j(e[0], e[1]), w, 0.0, "river");
        self.surface(fr, f, j(coast, far), j(e[2], e[5]), w, 0.0, "frozen_river");
        self.surface(un, f, j(coast, far), j(e[2], e[5]), w, 0.0, "river");
        self.surface(fr, f, coast, e[6], w, 0.0, "frozen_river");
        self.surface(un, f, coast, e[6], w, 0.0, "river");
        self.surface(j(temps[1], temps[2]), f, j(inland, far), e[6], w, 0.0, "swamp");
        self.surface(j(temps[3], temps[4]), f, j(inland, far), e[6], w, 0.0, "mangrove_swamp");
        self.surface(fr, f, j(inland, far), e[6], w, 0.0, "frozen_river");
        for ti in 0..5 {
            let t = self.temps[ti];
            for hi in 0..5 {
                let h = self.hums[hi];
                let mb = self.pick_middle_or_badlands_if_hot(ti, hi, w);
                let (mid, far) = (self.mid, self.far);
                self.surface(t, h, j(mid, far), j(e[0], e[1]), w, 0.0, mb);
            }
        }
    }

    fn underground_biomes(&mut self) {
        let s = Param::span;
        let j = Param::join;
        let (f, coast, inland, e) = (self.full, self.coast, self.inland, self.eros);
        let dry = if self.v26_4 { s(-1.0, 0.7) } else { f };
        self.underground(f, dry, s(0.8, 1.0), f, f, 0.0, "dripstone_caves");
        self.underground(f, s(0.7, 1.0), f, f, f, 0.0, "lush_caves");
        self.underground(f, dry, j(coast, inland), j(e[5], e[6]), s(-1.1, -0.85), 0.0, "sulfur_caves");
        self.bottom(f, f, f, j(e[0], e[1]), f, 0.0, "deep_dark");
        if self.v26_4 {
            let (deep, ocean) = (self.deep_ocean, self.ocean);
            self.underground(s(-1.0, -0.8), s(-1.0, 0.7), j(deep, ocean), f, s(0.5, 1.1), 0.0, "ice_caves");
        }
    }

    fn pick_middle(&self, ti: usize, hi: usize, w: Param) -> B {
        if w.max < 0 {
            return MIDDLE[ti][hi];
        }
        MIDDLE_VARIANT[ti][hi].unwrap_or(MIDDLE[ti][hi])
    }
    fn pick_middle_or_badlands_if_hot(&self, ti: usize, hi: usize, w: Param) -> B {
        if ti == 4 { self.pick_badlands(hi, w) } else { self.pick_middle(ti, hi, w) }
    }
    fn pick_middle_or_badlands_if_hot_or_slope_if_cold(&self, ti: usize, hi: usize, w: Param) -> B {
        if ti == 0 { self.pick_slope(ti, hi, w) } else { self.pick_middle_or_badlands_if_hot(ti, hi, w) }
    }
    fn maybe_windswept_savanna(&self, ti: usize, hi: usize, w: Param, under: B) -> B {
        if ti > 1 && hi < 4 && w.max >= 0 { "windswept_savanna" } else { under }
    }
    fn pick_shattered_coast(&self, ti: usize, hi: usize, w: Param) -> B {
        let b = if w.max >= 0 { self.pick_middle(ti, hi, w) } else { self.pick_beach(ti, hi) };
        self.maybe_windswept_savanna(ti, hi, w, b)
    }
    fn pick_beach(&self, ti: usize, _hi: usize) -> B {
        if ti == 0 {
            "snowy_beach"
        } else if ti == 4 {
            "desert"
        } else {
            "beach"
        }
    }
    fn pick_badlands(&self, hi: usize, w: Param) -> B {
        if hi < 2 {
            if w.max < 0 { "badlands" } else { "eroded_badlands" }
        } else if hi < 3 {
            "badlands"
        } else {
            "wooded_badlands"
        }
    }
    fn pick_plateau(&self, ti: usize, hi: usize, w: Param) -> B {
        if w.max >= 0 {
            if let Some(v) = PLATEAU_VARIANT[ti][hi] {
                return v;
            }
        }
        PLATEAU[ti][hi]
    }
    fn pick_peak(&self, ti: usize, hi: usize, w: Param) -> B {
        if ti <= 2 {
            if w.max < 0 { "jagged_peaks" } else { "frozen_peaks" }
        } else if ti == 3 {
            "stony_peaks"
        } else {
            self.pick_badlands(hi, w)
        }
    }
    fn pick_slope(&self, ti: usize, hi: usize, w: Param) -> B {
        if ti >= 3 {
            self.pick_plateau(ti, hi, w)
        } else if hi <= 1 {
            "snowy_slopes"
        } else {
            "grove"
        }
    }
    fn pick_shattered(&self, ti: usize, hi: usize, w: Param) -> B {
        SHATTERED[ti][hi].unwrap_or_else(|| self.pick_middle(ti, hi, w))
    }
}
