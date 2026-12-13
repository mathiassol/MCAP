//! `upscale` density function machinery: axis planning and the polymorphic upscaler.
//! The vectorised path (`do_upscale`) and the scalar path (`upscale_value`) use different
//! float formulas (incremental vs. coefficient form); both are ported exactly.

use super::df::{UpAxis, UpMode};
use super::interval::Interval;
use super::jmath::{floor_div, is_multiple_of};
use super::volume::Vol;

#[derive(Copy, Clone, Debug)]
pub enum Coef {
    Nearest,
    Linear(f32, f32),
    Cubic(f32, f32, f32, f32),
}

impl Coef {
    #[inline]
    pub fn multiply(&self, s: &[f32], i: usize, stride: usize) -> f32 {
        match *self {
            Coef::Nearest => s[i],
            Coef::Linear(c1, c2) => c1 * s[i] + c2 * s[i + stride],
            Coef::Cubic(c1, c2, c3, c4) => c1 * s[i] + c2 * s[i + stride] + c3 * s[i + 2 * stride] + c4 * s[i + 3 * stride],
        }
    }
    fn as_vec(&self) -> Vec<f32> {
        match *self {
            Coef::Nearest => vec![1.0],
            Coef::Linear(a, b) => vec![a, b],
            Coef::Cubic(a, b, c, d) => vec![a, b, c, d],
        }
    }
    fn modify_range(&self, input: Interval) -> Interval {
        let mut sum = Interval::exact(0.0);
        for c in self.as_vec() {
            sum = Interval::add(sum, Interval::mul(Interval::exact(c), input));
        }
        sum
    }
}

fn cos_table(x: f32) -> f32 {
    // Mth.cos(double) via the 65536-entry sine table.
    let i = x as f64;
    let idx = if i >= 0.0 {
        ((i * 10430.378350470453 + 16384.0 + 0.5) as i64 & 65535) as i32
    } else {
        ((-i * 10430.378350470453 + 16384.0 + 0.5) as i64 & 65535) as i32
    };
    (idx as f64 * std::f64::consts::PI * 2.0 / 65536.0).sin() as f32
}

pub fn compute(mode: UpMode, a: f32) -> Coef {
    let cube = |x: f32| x * x * x;
    let sq = |x: f32| x * x;
    match mode {
        UpMode::Nearest => Coef::Nearest,
        UpMode::Linear => Coef::Linear(1.0 - a, a),
        UpMode::Cosine => {
            let e = -(cos_table(std::f32::consts::PI * a) - 1.0) / 2.0;
            Coef::Linear(1.0 - e, e)
        }
        UpMode::Cubic => Coef::Cubic(
            -0.5 * cube(a) + sq(a) - 0.5 * a,
            1.5 * cube(a) - 2.5 * sq(a) + 1.0,
            -1.5 * cube(a) + 2.0 * sq(a) + 0.5 * a,
            0.5 * cube(a) - 0.5 * sq(a),
        ),
        UpMode::BSpline => Coef::Cubic(
            cube(1.0 - a) / 6.0,
            (3.0 * cube(a) - 6.0 * sq(a) + 4.0) / 6.0,
            (-3.0 * cube(a) + 3.0 * sq(a) + 3.0 * a + 1.0) / 6.0,
            cube(a) / 6.0,
        ),
    }
}

pub fn table(cell: i32, mode: UpMode) -> Vec<Coef> {
    (0..cell).map(|i| compute(mode, i as f32 / cell as f32)).collect()
}

pub fn modify_range(input: Interval, cell: i32, mode: UpMode) -> Interval {
    let v: Vec<Interval> = table(cell, mode).iter().map(|c| c.modify_range(input)).collect();
    Interval::encapsulating_list(&v)
}

#[derive(Copy, Clone, Debug)]
pub struct AxisPlan {
    pub mode: UpMode,
    pub exactly_aligned: bool,
    pub cell_sample_count: i32,
    pub cell_sample_min_block: i32,
    pub cell_sample_step: i32,
    pub cell_output_count: i32,
    pub min_cell_output: i32,
    pub cell_size: i32,
}

/// `UpscaleFunction.Axis.planUpsample`.
pub fn plan(axis: UpAxis, out_min: i32, out_size: i32, mut out_step: i32) -> Option<AxisPlan> {
    if out_size == 1 {
        out_step = axis.cell;
    }
    let out_max = out_min + (out_size - 1) * out_step;
    let min_aligned = is_multiple_of(out_min, axis.cell);
    let max_aligned = is_multiple_of(out_max, axis.cell);
    let cell_divides_output = is_multiple_of(out_step, axis.cell);
    if cell_divides_output && min_aligned && axis.mode.exact_on_vertex() {
        return Some(AxisPlan {
            mode: UpMode::Nearest,
            exactly_aligned: true,
            cell_sample_count: out_size,
            cell_sample_min_block: out_min,
            cell_sample_step: out_step,
            cell_output_count: out_size,
            min_cell_output: 0,
            cell_size: 1,
        });
    }
    if !is_multiple_of(axis.cell, out_step) {
        return None;
    }
    let min_cell = floor_div(out_min, axis.cell);
    let max_cell = floor_div(out_max, axis.cell);
    let min_sample_cell = min_cell - axis.mode.samples_before();
    let max_sample_cell = max_cell
        + (axis.mode.samples_after() - if axis.mode.exact_on_vertex() && max_aligned { 1 } else { 0 }).max(0);
    let rel = min_cell * axis.cell - out_min;
    let (min_cell_output, cell_size_output) = if out_step != 1 && out_size != 1 {
        if !is_multiple_of(rel, out_step) {
            return None;
        }
        (rel / out_step, axis.cell / out_step)
    } else {
        (rel, axis.cell)
    };
    Some(AxisPlan {
        mode: axis.mode,
        exactly_aligned: false,
        cell_sample_count: max_sample_cell - min_sample_cell + 1,
        cell_sample_min_block: min_sample_cell * axis.cell,
        cell_sample_step: axis.cell,
        cell_output_count: max_cell - min_cell + 1,
        min_cell_output,
        cell_size: cell_size_output,
    })
}

/// `PolymorphicUpscaler`.
#[derive(Clone, Debug)]
pub struct Upscaler {
    pub mode: [UpMode; 3],
    pub count: [usize; 3],
    pub stride_y: usize,
    pub stride_z: usize,
    pub stride_x: usize,
    pub cell: [i32; 3],
    pub inv_y: f32,
    pub inv_z: f32,
    pub cx: Vec<Coef>,
    pub cy: Vec<Coef>,
    pub cz: Vec<Coef>,
}

impl Upscaler {
    pub fn new(mx: UpMode, my: UpMode, mz: UpMode, csx: i32, csy: i32, csz: i32) -> Upscaler {
        let nx = mx.sample_count() as usize;
        let ny = my.sample_count() as usize;
        let nz = mz.sample_count() as usize;
        Upscaler {
            mode: [mx, my, mz],
            count: [nx, ny, nz],
            stride_y: 1,
            stride_z: ny,
            stride_x: nz * ny,
            cell: [csx, csy, csz],
            inv_y: 1.0 / csy as f32,
            inv_z: 1.0 / csz as f32,
            cx: table(csx, mx),
            cy: table(csy, my),
            cz: table(csz, mz),
        }
    }

    /// Scalar `upscaleValue` over a `count_x * count_y * count_z` cell buffer.
    pub fn upscale_value(&self, xi: usize, yi: usize, zi: usize, cells: &[f32]) -> f32 {
        let mut sx = [0f32; 16];
        let cx = &self.cx[xi];
        for (i, v) in sx.iter_mut().enumerate().take(self.stride_x) {
            *v = cx.multiply(cells, i, self.stride_x);
        }
        let mut sz = [0f32; 4];
        let cz = &self.cz[zi];
        for (i, v) in sz.iter_mut().enumerate().take(self.stride_z) {
            *v = cz.multiply(&sx, i, self.stride_z);
        }
        self.cy[yi].multiply(&sz, 0, self.stride_y)
    }

    /// Vectorised `doUpscale`.
    pub fn do_upscale(&self, x: &AxisPlan, y: &AxisPlan, z: &AxisPlan, out: &mut [f32], ov: &Vol, cells: &[f32], cv: &Vol) {
        let mut samples = [0f32; 64];
        let mut scratch_x = [0f32; 16];
        let mut scratch_z = [0f32; 4];
        let (nx, ny, nz) = (self.count[0] as i32, self.count[1] as i32, self.count[2] as i32);
        for cell_z in 0..z.cell_output_count {
            let co_z = z.min_cell_output + cell_z * self.cell[2];
            for cell_x in 0..x.cell_output_count {
                let co_x = x.min_cell_output + cell_x * self.cell[0];
                for ox in 0..nx {
                    let sxi = (cell_x + ox).min(cv.sx - 1);
                    for oz in 0..nz {
                        let szi = (cell_z + oz).min(cv.sz - 1);
                        for oy in 0..ny {
                            let syi = oy.min(cv.sy - 1);
                            let si = ox as usize * self.stride_x + oy as usize * self.stride_y + oz as usize * self.stride_z;
                            samples[si] = cells[cv.idx(sxi, syi, szi)];
                        }
                    }
                }
                self.fill_cell(out, ov, co_x, y.min_cell_output, co_z, &samples, &mut scratch_x, &mut scratch_z);
                for cell_y in 1..y.cell_output_count {
                    let co_y = y.min_cell_output + cell_y * self.cell[1];
                    let new_oy = ny - 1;
                    let new_sy = (cell_y + new_oy).min(cv.sy - 1);
                    for ox in 0..nx {
                        let sxi = (cell_x + ox).min(cv.sx - 1);
                        for oz in 0..nz {
                            let szi = (cell_z + oz).min(cv.sz - 1);
                            let col = ox as usize * self.stride_x + oz as usize * self.stride_z;
                            for oy in 1..ny {
                                let si = col + oy as usize * self.stride_y;
                                samples[si - self.stride_y] = samples[si];
                            }
                            samples[col + new_oy as usize * self.stride_y] = cells[cv.idx(sxi, new_sy, szi)];
                        }
                    }
                    self.fill_cell(out, ov, co_x, co_y, co_z, &samples, &mut scratch_x, &mut scratch_z);
                }
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn fill_cell(
        &self,
        out: &mut [f32],
        ov: &Vol,
        co_x: i32,
        co_y: i32,
        co_z: i32,
        samples: &[f32],
        scratch_x: &mut [f32],
        scratch_z: &mut [f32],
    ) {
        let x0 = if self.cell[0] == 1 { 0 } else { (-co_x).max(0) };
        let y0 = if self.cell[1] == 1 { 0 } else { (-co_y).max(0) };
        let z0 = if self.cell[2] == 1 { 0 } else { (-co_z).max(0) };
        let x1 = if self.cell[0] == 1 { 0 } else { self.cell[0].min(ov.sx - co_x) - 1 };
        let y1 = if self.cell[1] == 1 { 0 } else { self.cell[1].min(ov.sy - co_y) - 1 };
        let z1 = if self.cell[2] == 1 { 0 } else { self.cell[2].min(ov.sz - co_z) - 1 };
        let stride_x = ov.stride_x() as isize;
        let stride_z = ov.stride_z() as isize;
        let mut oi = ov.idx(co_x + x0, co_y + y0, co_z + z0) as isize;
        for xx in x0..=x1 {
            let cx = &self.cx[xx as usize];
            for (i, v) in scratch_x.iter_mut().enumerate().take(self.stride_x) {
                *v = cx.multiply(samples, i, self.stride_x);
            }
            self.fill_zy(out, scratch_x, scratch_z, z0, z1, y0, y1, oi, stride_z);
            oi += stride_x;
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn fill_zy(
        &self,
        out: &mut [f32],
        samples: &[f32],
        scratch_z: &mut [f32],
        z0: i32,
        z1: i32,
        y0: i32,
        y1: i32,
        mut oi: isize,
        stride_z: isize,
    ) {
        if self.mode[2] == UpMode::Linear && self.mode[1] == UpMode::Nearest {
            let v0 = samples[0];
            let v1 = samples[1];
            let step = (v1 - v0) * self.inv_z;
            for zz in z0..=z1 {
                scratch_z[0] = v0 + step * zz as f32;
                self.fill_y(out, scratch_z, y0, y1, oi);
                oi += stride_z;
            }
        } else {
            for zz in z0..=z1 {
                let cz = &self.cz[zz as usize];
                for (i, v) in scratch_z.iter_mut().enumerate().take(self.stride_z) {
                    *v = cz.multiply(samples, i, self.stride_z);
                }
                self.fill_y(out, scratch_z, y0, y1, oi);
                oi += stride_z;
            }
        }
    }

    #[inline]
    fn fill_y(&self, out: &mut [f32], s: &[f32], y0: i32, y1: i32, oi: isize) {
        let mut oi = oi as usize;
        match self.mode[1] {
            UpMode::Nearest => {
                let v = s[0];
                for _ in y0..=y1 {
                    out[oi] = v;
                    oi += 1;
                }
            }
            UpMode::Linear => {
                let v0 = s[0];
                let v1 = s[self.stride_y];
                let step = (v1 - v0) * self.inv_y;
                for yy in y0..=y1 {
                    out[oi] = v0 + step * yy as f32;
                    oi += 1;
                }
            }
            _ => {
                for yy in y0..=y1 {
                    out[oi] = self.cy[yy as usize].multiply(s, 0, self.stride_y);
                    oi += 1;
                }
            }
        }
    }
}
