//! 26.3 `interpolated` density function cell filling (replaced by `upscale` in 26.4).

use super::jmath::lerp;
use super::volume::Vol;

#[allow(clippy::too_many_arguments)]
pub fn fill_cell(
    out: &mut [f32],
    ov: &Vol,
    cv: &Vol,
    cxz: i32,
    cy: i32,
    inv_xz: f32,
    inv_y: f32,
    cell_x: i32,
    cell_y: i32,
    cell_z: i32,
    v000: f32,
    v100: f32,
    v010: f32,
    v110: f32,
    v001: f32,
    v101: f32,
    v011: f32,
    v111: f32,
) {
    let cox = cv.bx(cell_x) - ov.mx;
    let coy = cv.by(cell_y) - ov.my;
    let coz = cv.bz(cell_z) - ov.mz;
    let x0 = (-cox).max(0);
    let y0 = (-coy).max(0);
    let z0 = (-coz).max(0);
    let x1 = cxz.min(ov.sx - cox) - 1;
    let y1 = cy.min(ov.sy - coy) - 1;
    let z1 = cxz.min(ov.sz - coz) - 1;
    for z in z0..=z1 {
        let oz = coz + z;
        let az = z as f32 * inv_xz;
        let v00 = lerp(az, v000, v001);
        let v01 = lerp(az, v010, v011);
        let v10 = lerp(az, v100, v101);
        let v11 = lerp(az, v110, v111);
        for x in x0..=x1 {
            let ox = cox + x;
            let ax = x as f32 * inv_xz;
            let a0 = lerp(ax, v00, v10);
            let a1 = lerp(ax, v01, v11);
            let step = (a1 - a0) * inv_y;
            let mut value = a0 + step * y0 as f32;
            for y in y0..=y1 {
                out[ov.idx(ox, coy + y, oz)] = value;
                value += step;
            }
        }
    }
}
