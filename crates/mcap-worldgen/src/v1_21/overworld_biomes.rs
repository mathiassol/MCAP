//! Port of `OverworldBiomeBuilder` (the `minecraft:overworld` multi-noise preset) and the
//! `minecraft:nether` preset. Entry order matters (RTree construction), so this follows the
//! original emission order exactly.

use super::climate::{Param, ParamPoint};

type Out = Vec<(ParamPoint, &'static str)>;

/// Version-dependent variations of the preset.
#[derive(Clone, Copy, Debug)]
pub struct Features {
    /// 1.20+: cherry grove in plateau variants.
    pub cherry_grove: bool,
    /// 1.21.4+: pale garden as the dark forest variant.
    pub pale_garden: bool,
}

struct B {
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
    oceans: [[&'static str; 5]; 2],
    middle: [[&'static str; 5]; 5],
    middle_var: [[Option<&'static str>; 5]; 5],
    plateau: [[&'static str; 5]; 5],
    plateau_var: [[Option<&'static str>; 5]; 5],
    shattered: [[Option<&'static str>; 5]; 5],
}

const fn s(x: &'static str) -> Option<&'static str> {
    Some(x)
}

fn span(a: f32, b: f32) -> Param {
    Param::span(a, b)
}
fn join(a: Param, b: Param) -> Param {
    Param::join(a, b)
}

impl B {
    fn new(f: Features) -> B {
        let temps = [span(-1.0, -0.45), span(-0.45, -0.15), span(-0.15, 0.2), span(0.2, 0.55), span(0.55, 1.0)];
        let cherry = if f.cherry_grove { s("minecraft:cherry_grove") } else { None };
        let pale = if f.pale_garden { s("minecraft:pale_garden") } else { None };
        B {
            full: span(-1.0, 1.0),
            temps,
            hums: [span(-1.0, -0.35), span(-0.35, -0.1), span(-0.1, 0.1), span(0.1, 0.3), span(0.3, 1.0)],
            eros: [
                span(-1.0, -0.78),
                span(-0.78, -0.375),
                span(-0.375, -0.2225),
                span(-0.2225, 0.05),
                span(0.05, 0.45),
                span(0.45, 0.55),
                span(0.55, 1.0),
            ],
            frozen: temps[0],
            unfrozen: join(temps[1], temps[4]),
            mushroom: span(-1.2, -1.05),
            deep_ocean: span(-1.05, -0.455),
            ocean: span(-0.455, -0.19),
            coast: span(-0.19, -0.11),
            inland: span(-0.11, 0.55),
            near: span(-0.11, 0.03),
            mid: span(0.03, 0.3),
            far: span(0.3, 1.0),
            oceans: [
                [
                    "minecraft:deep_frozen_ocean",
                    "minecraft:deep_cold_ocean",
                    "minecraft:deep_ocean",
                    "minecraft:deep_lukewarm_ocean",
                    "minecraft:warm_ocean",
                ],
                ["minecraft:frozen_ocean", "minecraft:cold_ocean", "minecraft:ocean", "minecraft:lukewarm_ocean", "minecraft:warm_ocean"],
            ],
            middle: [
                ["minecraft:snowy_plains", "minecraft:snowy_plains", "minecraft:snowy_plains", "minecraft:snowy_taiga", "minecraft:taiga"],
                ["minecraft:plains", "minecraft:plains", "minecraft:forest", "minecraft:taiga", "minecraft:old_growth_spruce_taiga"],
                ["minecraft:flower_forest", "minecraft:plains", "minecraft:forest", "minecraft:birch_forest", "minecraft:dark_forest"],
                ["minecraft:savanna", "minecraft:savanna", "minecraft:forest", "minecraft:jungle", "minecraft:jungle"],
                ["minecraft:desert", "minecraft:desert", "minecraft:desert", "minecraft:desert", "minecraft:desert"],
            ],
            middle_var: [
                [s("minecraft:ice_spikes"), None, s("minecraft:snowy_taiga"), None, None],
                [None, None, None, None, s("minecraft:old_growth_pine_taiga")],
                [s("minecraft:sunflower_plains"), None, None, s("minecraft:old_growth_birch_forest"), pale],
                [None, None, s("minecraft:plains"), s("minecraft:sparse_jungle"), s("minecraft:bamboo_jungle")],
                [None, None, None, None, None],
            ],
            plateau: [
                ["minecraft:snowy_plains", "minecraft:snowy_plains", "minecraft:snowy_plains", "minecraft:snowy_taiga", "minecraft:snowy_taiga"],
                ["minecraft:meadow", "minecraft:meadow", "minecraft:forest", "minecraft:taiga", "minecraft:old_growth_spruce_taiga"],
                ["minecraft:meadow", "minecraft:meadow", "minecraft:meadow", "minecraft:meadow", "minecraft:dark_forest"],
                ["minecraft:savanna_plateau", "minecraft:savanna_plateau", "minecraft:forest", "minecraft:forest", "minecraft:jungle"],
                ["minecraft:badlands", "minecraft:badlands", "minecraft:badlands", "minecraft:wooded_badlands", "minecraft:wooded_badlands"],
            ],
            plateau_var: [
                [s("minecraft:ice_spikes"), None, None, None, None],
                [cherry, None, s("minecraft:meadow"), s("minecraft:meadow"), s("minecraft:old_growth_pine_taiga")],
                [cherry, cherry, s("minecraft:forest"), s("minecraft:birch_forest"), None],
                [None, None, None, None, None],
                [s("minecraft:eroded_badlands"), s("minecraft:eroded_badlands"), None, None, None],
            ],
            shattered: [
                [
                    s("minecraft:windswept_gravelly_hills"),
                    s("minecraft:windswept_gravelly_hills"),
                    s("minecraft:windswept_hills"),
                    s("minecraft:windswept_forest"),
                    s("minecraft:windswept_forest"),
                ],
                [
                    s("minecraft:windswept_gravelly_hills"),
                    s("minecraft:windswept_gravelly_hills"),
                    s("minecraft:windswept_hills"),
                    s("minecraft:windswept_forest"),
                    s("minecraft:windswept_forest"),
                ],
                [
                    s("minecraft:windswept_hills"),
                    s("minecraft:windswept_hills"),
                    s("minecraft:windswept_hills"),
                    s("minecraft:windswept_forest"),
                    s("minecraft:windswept_forest"),
                ],
                [None, None, None, None, None],
                [None, None, None, None, None],
            ],
        }
    }

    fn surface(&self, o: &mut Out, t: Param, h: Param, c: Param, e: Param, w: Param, off: f32, b: &'static str) {
        let off = super::climate::quantize(off);
        o.push((ParamPoint { p: [t, h, c, e, Param::point(0.0), w], offset: off }, b));
        o.push((ParamPoint { p: [t, h, c, e, Param::point(1.0), w], offset: off }, b));
    }

    fn underground(&self, o: &mut Out, t: Param, h: Param, c: Param, e: Param, w: Param, off: f32, b: &'static str) {
        let off = super::climate::quantize(off);
        o.push((ParamPoint { p: [t, h, c, e, span(0.2, 0.9), w], offset: off }, b));
    }

    fn bottom(&self, o: &mut Out, t: Param, h: Param, c: Param, e: Param, w: Param, off: f32, b: &'static str) {
        let off = super::climate::quantize(off);
        o.push((ParamPoint { p: [t, h, c, e, Param::point(1.1), w], offset: off }, b));
    }

    fn pick_middle(&self, t: usize, h: usize, w: Param) -> &'static str {
        if w.max < 0 {
            self.middle[t][h]
        } else {
            self.middle_var[t][h].unwrap_or(self.middle[t][h])
        }
    }
    fn pick_middle_or_badlands_if_hot(&self, t: usize, h: usize, w: Param) -> &'static str {
        if t == 4 { self.pick_badlands(h, w) } else { self.pick_middle(t, h, w) }
    }
    fn pick_middle_or_badlands_if_hot_or_slope_if_cold(&self, t: usize, h: usize, w: Param) -> &'static str {
        if t == 0 { self.pick_slope(t, h, w) } else { self.pick_middle_or_badlands_if_hot(t, h, w) }
    }
    fn maybe_windswept_savanna(&self, t: usize, h: usize, w: Param, b: &'static str) -> &'static str {
        if t > 1 && h < 4 && w.max >= 0 { "minecraft:windswept_savanna" } else { b }
    }
    fn pick_shattered_coast(&self, t: usize, h: usize, w: Param) -> &'static str {
        let b = if w.max >= 0 { self.pick_middle(t, h, w) } else { self.pick_beach(t, h) };
        self.maybe_windswept_savanna(t, h, w, b)
    }
    fn pick_beach(&self, t: usize, _h: usize) -> &'static str {
        if t == 0 {
            "minecraft:snowy_beach"
        } else if t == 4 {
            "minecraft:desert"
        } else {
            "minecraft:beach"
        }
    }
    fn pick_badlands(&self, h: usize, w: Param) -> &'static str {
        if h < 2 {
            if w.max < 0 { "minecraft:badlands" } else { "minecraft:eroded_badlands" }
        } else if h < 3 {
            "minecraft:badlands"
        } else {
            "minecraft:wooded_badlands"
        }
    }
    fn pick_plateau(&self, t: usize, h: usize, w: Param) -> &'static str {
        if w.max >= 0 {
            if let Some(v) = self.plateau_var[t][h] {
                return v;
            }
        }
        self.plateau[t][h]
    }
    fn pick_peak(&self, t: usize, h: usize, w: Param) -> &'static str {
        if t <= 2 {
            if w.max < 0 { "minecraft:jagged_peaks" } else { "minecraft:frozen_peaks" }
        } else if t == 3 {
            "minecraft:stony_peaks"
        } else {
            self.pick_badlands(h, w)
        }
    }
    fn pick_slope(&self, t: usize, h: usize, w: Param) -> &'static str {
        if t >= 3 {
            self.pick_plateau(t, h, w)
        } else if h <= 1 {
            "minecraft:snowy_slopes"
        } else {
            "minecraft:grove"
        }
    }
    fn pick_shattered(&self, t: usize, h: usize, w: Param) -> &'static str {
        self.shattered[t][h].unwrap_or_else(|| self.pick_middle(t, h, w))
    }

    fn off_coast(&self, o: &mut Out) {
        self.surface(o, self.full, self.full, self.mushroom, self.full, self.full, 0.0, "minecraft:mushroom_fields");
        for i in 0..5 {
            let t = self.temps[i];
            self.surface(o, t, self.full, self.deep_ocean, self.full, self.full, 0.0, self.oceans[0][i]);
            self.surface(o, t, self.full, self.ocean, self.full, self.full, 0.0, self.oceans[1][i]);
        }
    }

    fn inland_biomes(&self, o: &mut Out) {
        self.mid_slice(o, span(-1.0, -0.93333334));
        self.high_slice(o, span(-0.93333334, -0.7666667));
        self.peaks(o, span(-0.7666667, -0.56666666));
        self.high_slice(o, span(-0.56666666, -0.4));
        self.mid_slice(o, span(-0.4, -0.26666668));
        self.low_slice(o, span(-0.26666668, -0.05));
        self.valleys(o, span(-0.05, 0.05));
        self.low_slice(o, span(0.05, 0.26666668));
        self.mid_slice(o, span(0.26666668, 0.4));
        self.high_slice(o, span(0.4, 0.56666666));
        self.peaks(o, span(0.56666666, 0.7666667));
        self.high_slice(o, span(0.7666667, 0.93333334));
        self.mid_slice(o, span(0.93333334, 1.0));
    }

    fn peaks(&self, o: &mut Out, w: Param) {
        let (coast, near, mid, far, e) = (self.coast, self.near, self.mid, self.far, &self.eros);
        for ti in 0..5 {
            let t = self.temps[ti];
            for hi in 0..5 {
                let h = self.hums[hi];
                let b6 = self.pick_middle(ti, hi, w);
                let b7 = self.pick_middle_or_badlands_if_hot(ti, hi, w);
                let b8 = self.pick_middle_or_badlands_if_hot_or_slope_if_cold(ti, hi, w);
                let b9 = self.pick_plateau(ti, hi, w);
                let b10 = self.pick_shattered(ti, hi, w);
                let b11 = self.maybe_windswept_savanna(ti, hi, w, b10);
                let b12 = self.pick_peak(ti, hi, w);
                self.surface(o, t, h, join(coast, far), e[0], w, 0.0, b12);
                self.surface(o, t, h, join(coast, near), e[1], w, 0.0, b8);
                self.surface(o, t, h, join(mid, far), e[1], w, 0.0, b12);
                self.surface(o, t, h, join(coast, near), join(e[2], e[3]), w, 0.0, b6);
                self.surface(o, t, h, join(mid, far), e[2], w, 0.0, b9);
                self.surface(o, t, h, mid, e[3], w, 0.0, b7);
                self.surface(o, t, h, far, e[3], w, 0.0, b9);
                self.surface(o, t, h, join(coast, far), e[4], w, 0.0, b6);
                self.surface(o, t, h, join(coast, near), e[5], w, 0.0, b11);
                self.surface(o, t, h, join(mid, far), e[5], w, 0.0, b10);
                self.surface(o, t, h, join(coast, far), e[6], w, 0.0, b6);
            }
        }
    }

    fn high_slice(&self, o: &mut Out, w: Param) {
        let (coast, near, mid, far, e) = (self.coast, self.near, self.mid, self.far, &self.eros);
        for ti in 0..5 {
            let t = self.temps[ti];
            for hi in 0..5 {
                let h = self.hums[hi];
                let b6 = self.pick_middle(ti, hi, w);
                let b7 = self.pick_middle_or_badlands_if_hot(ti, hi, w);
                let b8 = self.pick_middle_or_badlands_if_hot_or_slope_if_cold(ti, hi, w);
                let b9 = self.pick_plateau(ti, hi, w);
                let b10 = self.pick_shattered(ti, hi, w);
                let b11 = self.maybe_windswept_savanna(ti, hi, w, b6);
                let b12 = self.pick_slope(ti, hi, w);
                let b13 = self.pick_peak(ti, hi, w);
                self.surface(o, t, h, coast, join(e[0], e[1]), w, 0.0, b6);
                self.surface(o, t, h, near, e[0], w, 0.0, b12);
                self.surface(o, t, h, join(mid, far), e[0], w, 0.0, b13);
                self.surface(o, t, h, near, e[1], w, 0.0, b8);
                self.surface(o, t, h, join(mid, far), e[1], w, 0.0, b12);
                self.surface(o, t, h, join(coast, near), join(e[2], e[3]), w, 0.0, b6);
                self.surface(o, t, h, join(mid, far), e[2], w, 0.0, b9);
                self.surface(o, t, h, mid, e[3], w, 0.0, b7);
                self.surface(o, t, h, far, e[3], w, 0.0, b9);
                self.surface(o, t, h, join(coast, far), e[4], w, 0.0, b6);
                self.surface(o, t, h, join(coast, near), e[5], w, 0.0, b11);
                self.surface(o, t, h, join(mid, far), e[5], w, 0.0, b10);
                self.surface(o, t, h, join(coast, far), e[6], w, 0.0, b6);
            }
        }
    }

    fn mid_slice(&self, o: &mut Out, w: Param) {
        let (coast, near, mid, far, e) = (self.coast, self.near, self.mid, self.far, &self.eros);
        self.surface(o, self.full, self.full, coast, join(e[0], e[2]), w, 0.0, "minecraft:stony_shore");
        self.surface(o, join(self.temps[1], self.temps[2]), self.full, join(near, far), e[6], w, 0.0, "minecraft:swamp");
        self.surface(o, join(self.temps[3], self.temps[4]), self.full, join(near, far), e[6], w, 0.0, "minecraft:mangrove_swamp");
        for ti in 0..5 {
            let t = self.temps[ti];
            for hi in 0..5 {
                let h = self.hums[hi];
                let b6 = self.pick_middle(ti, hi, w);
                let b7 = self.pick_middle_or_badlands_if_hot(ti, hi, w);
                let b8 = self.pick_middle_or_badlands_if_hot_or_slope_if_cold(ti, hi, w);
                let b9 = self.pick_shattered(ti, hi, w);
                let b10 = self.pick_plateau(ti, hi, w);
                let b11 = self.pick_beach(ti, hi);
                let b12 = self.maybe_windswept_savanna(ti, hi, w, b6);
                let b13 = self.pick_shattered_coast(ti, hi, w);
                let b14 = self.pick_slope(ti, hi, w);
                self.surface(o, t, h, join(near, far), e[0], w, 0.0, b14);
                self.surface(o, t, h, join(near, mid), e[1], w, 0.0, b8);
                self.surface(o, t, h, far, e[1], w, 0.0, if ti == 0 { b14 } else { b10 });
                self.surface(o, t, h, near, e[2], w, 0.0, b6);
                self.surface(o, t, h, mid, e[2], w, 0.0, b7);
                self.surface(o, t, h, far, e[2], w, 0.0, b10);
                self.surface(o, t, h, join(coast, near), e[3], w, 0.0, b6);
                self.surface(o, t, h, join(mid, far), e[3], w, 0.0, b7);
                if w.max < 0 {
                    self.surface(o, t, h, coast, e[4], w, 0.0, b11);
                    self.surface(o, t, h, join(near, far), e[4], w, 0.0, b6);
                } else {
                    self.surface(o, t, h, join(coast, far), e[4], w, 0.0, b6);
                }
                self.surface(o, t, h, coast, e[5], w, 0.0, b13);
                self.surface(o, t, h, near, e[5], w, 0.0, b12);
                self.surface(o, t, h, join(mid, far), e[5], w, 0.0, b9);
                if w.max < 0 {
                    self.surface(o, t, h, coast, e[6], w, 0.0, b11);
                } else {
                    self.surface(o, t, h, coast, e[6], w, 0.0, b6);
                }
                if ti == 0 {
                    self.surface(o, t, h, join(near, far), e[6], w, 0.0, b6);
                }
            }
        }
    }

    fn low_slice(&self, o: &mut Out, w: Param) {
        let (coast, near, mid, far, e) = (self.coast, self.near, self.mid, self.far, &self.eros);
        self.surface(o, self.full, self.full, coast, join(e[0], e[2]), w, 0.0, "minecraft:stony_shore");
        self.surface(o, join(self.temps[1], self.temps[2]), self.full, join(near, far), e[6], w, 0.0, "minecraft:swamp");
        self.surface(o, join(self.temps[3], self.temps[4]), self.full, join(near, far), e[6], w, 0.0, "minecraft:mangrove_swamp");
        for ti in 0..5 {
            let t = self.temps[ti];
            for hi in 0..5 {
                let h = self.hums[hi];
                let b6 = self.pick_middle(ti, hi, w);
                let b7 = self.pick_middle_or_badlands_if_hot(ti, hi, w);
                let b8 = self.pick_middle_or_badlands_if_hot_or_slope_if_cold(ti, hi, w);
                let b9 = self.pick_beach(ti, hi);
                let b10 = self.maybe_windswept_savanna(ti, hi, w, b6);
                let b11 = self.pick_shattered_coast(ti, hi, w);
                self.surface(o, t, h, near, join(e[0], e[1]), w, 0.0, b7);
                self.surface(o, t, h, join(mid, far), join(e[0], e[1]), w, 0.0, b8);
                self.surface(o, t, h, near, join(e[2], e[3]), w, 0.0, b6);
                self.surface(o, t, h, join(mid, far), join(e[2], e[3]), w, 0.0, b7);
                self.surface(o, t, h, coast, join(e[3], e[4]), w, 0.0, b9);
                self.surface(o, t, h, join(near, far), e[4], w, 0.0, b6);
                self.surface(o, t, h, coast, e[5], w, 0.0, b11);
                self.surface(o, t, h, near, e[5], w, 0.0, b10);
                self.surface(o, t, h, join(mid, far), e[5], w, 0.0, b6);
                self.surface(o, t, h, coast, e[6], w, 0.0, b9);
                if ti == 0 {
                    self.surface(o, t, h, join(near, far), e[6], w, 0.0, b6);
                }
            }
        }
    }

    fn valleys(&self, o: &mut Out, w: Param) {
        let (coast, near, mid, far, e) = (self.coast, self.near, self.mid, self.far, &self.eros);
        let (fr, un, full) = (self.frozen, self.unfrozen, self.full);
        let neg = w.max < 0;
        self.surface(o, fr, full, coast, join(e[0], e[1]), w, 0.0, if neg { "minecraft:stony_shore" } else { "minecraft:frozen_river" });
        self.surface(o, un, full, coast, join(e[0], e[1]), w, 0.0, if neg { "minecraft:stony_shore" } else { "minecraft:river" });
        self.surface(o, fr, full, near, join(e[0], e[1]), w, 0.0, "minecraft:frozen_river");
        self.surface(o, un, full, near, join(e[0], e[1]), w, 0.0, "minecraft:river");
        self.surface(o, fr, full, join(coast, far), join(e[2], e[5]), w, 0.0, "minecraft:frozen_river");
        self.surface(o, un, full, join(coast, far), join(e[2], e[5]), w, 0.0, "minecraft:river");
        self.surface(o, fr, full, coast, e[6], w, 0.0, "minecraft:frozen_river");
        self.surface(o, un, full, coast, e[6], w, 0.0, "minecraft:river");
        self.surface(o, join(self.temps[1], self.temps[2]), full, join(self.inland, far), e[6], w, 0.0, "minecraft:swamp");
        self.surface(o, join(self.temps[3], self.temps[4]), full, join(self.inland, far), e[6], w, 0.0, "minecraft:mangrove_swamp");
        self.surface(o, fr, full, join(self.inland, far), e[6], w, 0.0, "minecraft:frozen_river");
        for ti in 0..5 {
            let t = self.temps[ti];
            for hi in 0..5 {
                let h = self.hums[hi];
                let b = self.pick_middle_or_badlands_if_hot(ti, hi, w);
                self.surface(o, t, h, join(mid, far), join(e[0], e[1]), w, 0.0, b);
            }
        }
    }

    fn underground_biomes(&self, o: &mut Out) {
        let full = self.full;
        self.underground(o, full, full, span(0.8, 1.0), full, full, 0.0, "minecraft:dripstone_caves");
        self.underground(o, full, span(0.7, 1.0), full, full, full, 0.0, "minecraft:lush_caves");
        self.bottom(o, full, full, full, join(self.eros[0], self.eros[1]), full, 0.0, "minecraft:deep_dark");
    }
}

/// `OverworldBiomeBuilder.addBiomes` in emission order.
pub fn overworld(f: Features) -> Vec<(ParamPoint, &'static str)> {
    let b = B::new(f);
    let mut o = Vec::with_capacity(8000);
    b.off_coast(&mut o);
    b.inland_biomes(&mut o);
    b.underground_biomes(&mut o);
    o
}

/// The `minecraft:nether` preset.
pub fn nether() -> Vec<(ParamPoint, &'static str)> {
    let p = |t: f32, h: f32, off: f32| ParamPoint {
        p: [Param::point(t), Param::point(h), Param::point(0.0), Param::point(0.0), Param::point(0.0), Param::point(0.0)],
        offset: super::climate::quantize(off),
    };
    vec![
        (p(0.0, 0.0, 0.0), "minecraft:nether_wastes"),
        (p(0.0, -0.5, 0.0), "minecraft:soul_sand_valley"),
        (p(0.4, 0.0, 0.0), "minecraft:crimson_forest"),
        (p(0.0, 0.5, 0.375), "minecraft:warped_forest"),
        (p(-0.5, 0.0, 0.175), "minecraft:basalt_deltas"),
    ]
}

/// `Parameter.span(unquantize(a.min), unquantize(b.max))` (float round trip, as Blackgear's
/// `Continentalness.span` etc. do).
fn requant_span(a: Param, b: Param) -> Param {
    let uq = |q: i64| q as f32 / 10000.0f32;
    span(uq(a.min), uq(b.max))
}

/// Entries VanillaBackport appends to the overworld preset (Blackgear Platform's
/// `OverworldBiomeBuilderMixin` at the tail of `addBiomes`), in listener order.
pub fn vanillabackport(pale_garden: bool, sulfur_caves: bool, dappled_forest: bool) -> Vec<(ParamPoint, &'static str)> {
    // Blackgear Platform parameter enums
    let mid_slice_variant = [span(0.26666668, 0.4), span(0.93333334, 1.0)];
    let high_slice_variant = [span(0.4, 0.56666666), span(0.7666667, 0.93333334)];
    let peak_variant = [span(0.56666666, 0.7666667)];
    let t_neutral = span(-0.15, 0.2);
    let t_cool = span(-0.45, -0.15);
    let h_humid = span(0.3, 1.0);
    let h_arid = span(-1.0, -0.35);
    let c_coast = span(-0.19, -0.11);
    let c_near = span(-0.11, 0.03);
    let c_mid = span(0.03, 0.3);
    let c_far = span(0.03, 1.0); // sic: Blackgear's FAR_INLAND
    let c_inland = span(-0.11, 0.55);
    let e = [
        span(-1.0, -0.78),
        span(-0.78, -0.375),
        span(-0.375, -0.2225),
        span(-0.2225, 0.05),
        span(0.05, 0.45),
        span(0.45, 0.55),
        span(0.55, 1.0),
    ];
    let surface = Param::point(0.0);
    let mut o: Out = Vec::new();
    let mut add = |o: &mut Out, b: &'static str, w: &[Param], t: Param, h: Param, c: Param, er: Param| {
        for &wv in w {
            o.push((ParamPoint { p: [t, h, c, er, surface, wv], offset: 0 }, b));
        }
    };
    if pale_garden {
        let b = "minecraft:pale_garden";
        add(&mut o, b, &mid_slice_variant, t_neutral, h_humid, c_far, e[1]);
        add(&mut o, b, &mid_slice_variant, t_neutral, h_humid, c_far, e[2]);
        add(&mut o, b, &high_slice_variant, t_neutral, h_humid, requant_span(c_mid, c_far), e[2]);
        add(&mut o, b, &high_slice_variant, t_neutral, h_humid, c_far, e[3]);
        add(&mut o, b, &peak_variant, t_neutral, h_humid, requant_span(c_mid, c_far), e[2]);
        add(&mut o, b, &peak_variant, t_neutral, h_humid, c_far, e[3]);
    }
    if sulfur_caves {
        o.push((
            ParamPoint {
                p: [span(-1.0, 1.0), span(-1.0, 1.0), requant_span(c_coast, c_inland), requant_span(e[5], e[6]), span(0.2, 0.9), span(-1.1, -0.85)],
                offset: 0,
            },
            "minecraft:sulfur_caves",
        ));
    }
    if dappled_forest {
        let b = "minecraft:dappled_forest";
        add(&mut o, b, &mid_slice_variant, t_cool, h_arid, requant_span(c_near, c_far), requant_span(e[2], e[4]));
        add(&mut o, b, &high_slice_variant, t_cool, h_arid, requant_span(c_coast, c_far), requant_span(e[2], e[4]));
    }
    o
}