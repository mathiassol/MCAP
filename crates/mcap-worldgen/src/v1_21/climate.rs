//! `Climate`: quantized parameter points and the exact RTree used for biome lookup.

use mcap_core::BiomeId;

#[inline]
pub fn quantize(v: f32) -> i64 {
    (v * 10000.0f32) as i64
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Param {
    pub min: i64,
    pub max: i64,
}

impl Param {
    pub fn point(v: f32) -> Param {
        Param::span(v, v)
    }
    pub fn span(a: f32, b: f32) -> Param {
        assert!(a <= b, "min > max: {a} {b}");
        Param { min: quantize(a), max: quantize(b) }
    }
    pub fn join(a: Param, b: Param) -> Param {
        assert!(a.min <= b.max);
        Param { min: a.min, max: b.max }
    }
    #[inline(always)]
    pub fn dist(&self, v: i64) -> i64 {
        let a = v - self.max;
        let b = self.min - v;
        if a > 0 { a } else { b.max(0) }
    }
    fn union(&self, acc: Option<Param>) -> Param {
        match acc {
            None => *self,
            Some(o) => Param { min: self.min.min(o.min), max: self.max.max(o.max) },
        }
    }
}

/// temperature, humidity, continentalness, erosion, depth, weirdness + offset.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ParamPoint {
    pub p: [Param; 6],
    pub offset: i64,
}

impl ParamPoint {
    pub fn space(&self) -> [Param; 7] {
        [self.p[0], self.p[1], self.p[2], self.p[3], self.p[4], self.p[5], Param { min: self.offset, max: self.offset }]
    }
}

#[derive(Clone, Debug)]
struct RNode {
    space: [Param; 7],
    /// Leaf: index into values. Subtree: usize::MAX.
    leaf: usize,
    children: Vec<usize>,
    /// The single biome of all leaves below, if uniform (computed after build).
    uniform: Option<BiomeId>,
}

/// `Climate.RTree` (+ `ParameterList`).
#[derive(Clone, Debug)]
pub struct RTree {
    nodes: Vec<RNode>,
    root: usize,
    pub values: Vec<BiomeId>,
    pub points: Vec<ParamPoint>,
    f: Frozen,
}

/// Compact pre-order layout of the built tree used for searching.
#[derive(Clone, Debug, Default)]
struct Frozen {
    lo: Vec<[i64; 7]>,
    hi: Vec<[i64; 7]>,
    kid_start: Vec<u32>,
    kid_len: Vec<u32>,
    /// value index for leaves, u32::MAX for subtrees
    leaf: Vec<u32>,
    /// uniform biome id below the node, u16::MAX if mixed
    uniform: Vec<u16>,
    kids: Vec<u32>,
}

/// Squared distance of a target to a node box; identical to Parameter.distance summed:
///  > 0 ? v : max(w, 0) == max(v, w, 0) because min <= max.
#[inline(always)]
fn fdist(lo: &[i64; 7], hi: &[i64; 7], t: &[i64; 7]) -> i64 {
    let mut d = 0i64;
    for i in 0..7 {
        let v = (t[i] - hi[i]).max(lo[i] - t[i]).max(0);
        d += v * v;
    }
    d
}

#[inline(always)]
fn node_dist(space: &[Param; 7], t: &[i64; 7]) -> i64 {
    let mut d = 0i64;
    for i in 0..7 {
        let v = space[i].dist(t[i]);
        d = d.wrapping_add(v.wrapping_mul(v));
    }
    d
}

impl RTree {
    pub fn new(entries: Vec<(ParamPoint, BiomeId)>) -> RTree {
        assert!(!entries.is_empty(), "Need at least one value to build the search tree.");
        let mut t = RTree { nodes: Vec::new(), root: 0, values: Vec::new(), points: Vec::new(), f: Frozen::default() };
        let mut leaves = Vec::new();
        for (i, (p, b)) in entries.into_iter().enumerate() {
            t.nodes.push(RNode { space: p.space(), leaf: i, children: Vec::new(), uniform: Some(b) });
            t.values.push(b);
            t.points.push(p);
            leaves.push(t.nodes.len() - 1);
        }
        t.root = t.build(leaves);
        t.compute_uniform(t.root);
        t.freeze();
        t
    }

    fn freeze(&mut self) {
        // pre-order numbering; children of a node are stored contiguously
        let mut order = Vec::new();
        let mut stack = vec![self.root];
        while let Some(n) = stack.pop() {
            order.push(n);
            for &k in self.nodes[n].children.iter().rev() {
                stack.push(k);
            }
        }
        let mut id = vec![u32::MAX; self.nodes.len()];
        for (i, &n) in order.iter().enumerate() {
            id[n] = i as u32;
        }
        let mut f = Frozen::default();
        for &n in &order {
            let nd = &self.nodes[n];
            f.lo.push(nd.space.map(|p| p.min));
            f.hi.push(nd.space.map(|p| p.max));
            f.kid_start.push(f.kids.len() as u32);
            f.kid_len.push(nd.children.len() as u32);
            for &k in &nd.children {
                f.kids.push(id[k]);
            }
            f.leaf.push(if nd.leaf == usize::MAX { u32::MAX } else { nd.leaf as u32 });
            f.uniform.push(nd.uniform.map(|b| b.0).unwrap_or(u16::MAX));
        }
        self.f = f;
    }

    fn fsearch(&self, n: u32, t: &[i64; 7], last: Option<u32>) -> u32 {
        let f = &self.f;
        let ni = n as usize;
        if f.leaf[ni] != u32::MAX {
            return n;
        }
        let mut best_d = match last {
            Some(l) => fdist(&f.lo[l as usize], &f.hi[l as usize], t),
            None => i64::MAX,
        };
        let mut best = last;
        let s = f.kid_start[ni] as usize;
        for &c in &f.kids[s..s + f.kid_len[ni] as usize] {
            let ci = c as usize;
            let d = fdist(&f.lo[ci], &f.hi[ci], t);
            if best_d > d {
                let leaf = self.fsearch(c, t, best);
                let ld = if leaf == c { d } else { fdist(&f.lo[leaf as usize], &f.hi[leaf as usize], t) };
                if best_d > ld {
                    best_d = ld;
                    best = Some(leaf);
                }
            }
        }
        best.unwrap()
    }

    fn compute_uniform(&mut self, n: usize) -> Option<BiomeId> {
        if self.nodes[n].leaf != usize::MAX {
            return self.nodes[n].uniform;
        }
        let kids = self.nodes[n].children.clone();
        let mut u: Option<Option<BiomeId>> = None;
        for k in kids {
            let ku = self.compute_uniform(k);
            u = Some(match u {
                None => ku,
                Some(prev) => if prev.is_some() && prev == ku { prev } else { None },
            });
        }
        let u = u.flatten();
        self.nodes[n].uniform = u;
        u
    }

    fn subtree(&mut self, children: Vec<usize>) -> usize {
        let mut sp: [Option<Param>; 7] = [None; 7];
        for &c in &children {
            for (d, acc) in sp.iter_mut().enumerate() {
                *acc = Some(self.nodes[c].space[d].union(*acc));
            }
        }
        let space = sp.map(|p| p.unwrap());
        self.nodes.push(RNode { space, leaf: usize::MAX, children, uniform: None });
        self.nodes.len() - 1
    }

    fn key(&self, n: usize, dim: usize, abs: bool) -> i64 {
        let p = self.nodes[n].space[dim];
        let k = (p.min + p.max) / 2;
        if abs { k.abs() } else { k }
    }

    fn sort(&self, list: &mut [usize], dim: usize, abs: bool) {
        list.sort_by(|&a, &b| {
            for i in 0..7 {
                let d = (dim + i) % 7;
                let c = self.key(a, d, abs).cmp(&self.key(b, d, abs));
                if c != std::cmp::Ordering::Equal {
                    return c;
                }
            }
            std::cmp::Ordering::Equal
        });
    }

    fn bucketize(&mut self, list: &[usize]) -> Vec<usize> {
        let per = 6f64.powf(((list.len() as f64 - 0.01).ln() / 6f64.ln()).floor()) as usize;
        let mut out = Vec::new();
        let mut cur = Vec::new();
        for &n in list {
            cur.push(n);
            if cur.len() >= per {
                out.push(self.subtree(std::mem::take(&mut cur)));
            }
        }
        if !cur.is_empty() {
            out.push(self.subtree(cur));
        }
        out
    }

    fn cost(space: &[Param; 7]) -> i64 {
        space.iter().map(|p| (p.max - p.min).abs()).sum()
    }

    fn build(&mut self, mut list: Vec<usize>) -> usize {
        if list.len() == 1 {
            return list[0];
        }
        if list.len() <= 6 {
            list.sort_by_key(|&n| {
                let mut s = 0i64;
                for d in 0..7 {
                    let p = self.nodes[n].space[d];
                    s += ((p.min + p.max) / 2).abs();
                }
                s
            });
            return self.subtree(list);
        }
        let mut best_cost = i64::MAX;
        let mut best_dim = usize::MAX;
        let mut best: Vec<usize> = Vec::new();
        for dim in 0..7 {
            self.sort(&mut list, dim, false);
            let buckets = self.bucketize(&list);
            let cost: i64 = buckets.iter().map(|&b| Self::cost(&self.nodes[b].space)).sum();
            if best_cost > cost {
                best_cost = cost;
                best_dim = dim;
                best = buckets;
            }
        }
        self.sort(&mut best, best_dim, true);
        let mut kids = Vec::with_capacity(best.len());
        for b in best {
            let ch = self.nodes[b].children.clone();
            kids.push(self.build(ch));
        }
        self.subtree(kids)
    }

    /// Search; `last` is the warm-start leaf (vanilla keeps the previous result per thread).
    /// Returns (biome, leaf id) — pass the leaf id back as `last` to chain searches.
    pub fn search(&self, target: [i64; 6], last: Option<usize>) -> (BiomeId, usize) {
        let t = [target[0], target[1], target[2], target[3], target[4], target[5], 0];
        let leaf = self.fsearch(0, &t, last.map(|l| l as u32));
        (self.values[self.f.leaf[leaf as usize] as usize], leaf as usize)
    }

    /// True if another leaf with a *different* biome has the same (minimal) distance as `leaf`.
    /// Only then does the vanilla warm-start state influence the result.
    pub fn has_tie(&self, target: [i64; 6], leaf: usize) -> bool {
        let f = &self.f;
        let t = [target[0], target[1], target[2], target[3], target[4], target[5], 0];
        let d = fdist(&f.lo[leaf], &f.hi[leaf], &t);
        let b = self.values[f.leaf[leaf] as usize].0;
        let mut stack = [0u32; 256];
        let mut sp = 1;
        while sp > 0 {
            sp -= 1;
            let n = stack[sp] as usize;
            if f.uniform[n] == b || fdist(&f.lo[n], &f.hi[n], &t) > d {
                continue;
            }
            if f.leaf[n] != u32::MAX {
                return true; // distance <= min and biome differs (uniform check above)
            }
            let s = f.kid_start[n] as usize;
            for &k in &f.kids[s..s + f.kid_len[n] as usize] {
                if sp < stack.len() {
                    stack[sp] = k;
                    sp += 1;
                }
            }
        }
        false
    }
    /// True if any other leaf (any biome) has the same minimal distance as leaf, i.e. the
    /// leaf a warm-started search returns could depend on its warm start.
    pub fn has_any_tie(&self, target: [i64; 6], leaf: usize) -> bool {
        let f = &self.f;
        let t = [target[0], target[1], target[2], target[3], target[4], target[5], 0];
        let d = fdist(&f.lo[leaf], &f.hi[leaf], &t);
        let mut stack = vec![0u32];
        while let Some(n) = stack.pop() {
            let n = n as usize;
            if fdist(&f.lo[n], &f.hi[n], &t) > d {
                continue;
            }
            if f.leaf[n] != u32::MAX {
                if n != leaf {
                    return true;
                }
                continue;
            }
            let s = f.kid_start[n] as usize;
            stack.extend_from_slice(&f.kids[s..s + f.kid_len[n] as usize]);
        }
        false
    }

    /// Brute force (`findValueBruteForce`), for tests.
    pub fn search_brute(&self, target: [i64; 6]) -> BiomeId {
        let t = [target[0], target[1], target[2], target[3], target[4], target[5], 0];
        let mut best = i64::MAX;
        let mut v = self.values[0];
        for (i, p) in self.points.iter().enumerate() {
            let d = node_dist(&p.space(), &t);
            if d < best {
                best = d;
                v = self.values[i];
            }
        }
        v
    }
}
