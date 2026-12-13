//! `DensityVolume`: a regular 3D grid of block positions sampled in one go.
//! Layout (26.4): `index = y + (z + x * size_z) * size_y` (y fastest, then z, then x).

use super::jmath::{floor_div, floor_mod, is_multiple_of};

#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash)]
pub struct Vol {
    pub sx: i32,
    pub sy: i32,
    pub sz: i32,
    pub mx: i32,
    pub my: i32,
    pub mz: i32,
    pub tx: i32,
    pub ty: i32,
    pub tz: i32,
}

impl Vol {
    #[inline]
    #[allow(clippy::too_many_arguments)]
    pub fn new(sx: i32, sy: i32, sz: i32, mx: i32, my: i32, mz: i32, tx: i32, ty: i32, tz: i32) -> Vol {
        debug_assert!(sx > 0 && sy > 0 && sz > 0 && tx > 0 && ty > 0 && tz > 0);
        Vol { sx, sy, sz, mx, my, mz, tx, ty, tz }
    }
    #[inline]
    pub fn unit(sx: i32, sy: i32, sz: i32, mx: i32, my: i32, mz: i32) -> Vol {
        Vol::new(sx, sy, sz, mx, my, mz, 1, 1, 1)
    }
    #[inline]
    pub fn size(&self) -> usize {
        (self.sx * self.sy * self.sz) as usize
    }
    #[inline]
    pub fn idx(&self, x: i32, y: i32, z: i32) -> usize {
        (y + (z + x * self.sz) * self.sy) as usize
    }
    #[inline]
    pub fn bx(&self, x: i32) -> i32 {
        self.mx + x * self.tx
    }
    #[inline]
    pub fn by(&self, y: i32) -> i32 {
        self.my + y * self.ty
    }
    #[inline]
    pub fn bz(&self, z: i32) -> i32 {
        self.mz + z * self.tz
    }
    pub fn max_bx(&self) -> i32 {
        self.bx(self.sx - 1)
    }
    pub fn max_by(&self) -> i32 {
        self.by(self.sy - 1)
    }
    pub fn max_bz(&self) -> i32 {
        self.bz(self.sz - 1)
    }
    #[inline]
    pub fn stride_x(&self) -> usize {
        (self.sz * self.sy) as usize
    }
    #[inline]
    pub fn stride_z(&self) -> usize {
        self.sy as usize
    }

    pub fn fits_on_grid(&self, cx: i32, cy: i32, cz: i32) -> bool {
        (self.sx == 1 || is_multiple_of(self.tx, cx))
            && (self.sy == 1 || is_multiple_of(self.ty, cy))
            && (self.sz == 1 || is_multiple_of(self.tz, cz))
            && floor_mod(self.mx, cx) == 0
            && floor_mod(self.my, cy) == 0
            && floor_mod(self.mz, cz) == 0
    }

    /// `indexOfBlock`, or `None` when the block is not a grid point of this volume.
    pub fn index_of_block(&self, bx: i32, by: i32, bz: i32) -> Option<usize> {
        let rx = bx.wrapping_sub(self.mx);
        let ry = by.wrapping_sub(self.my);
        let rz = bz.wrapping_sub(self.mz);
        if self.tx == 1 && self.ty == 1 && self.tz == 1 {
            if rx >= 0 && ry >= 0 && rz >= 0 && rx < self.sx && ry < self.sy && rz < self.sz {
                return Some(self.idx(rx, ry, rz));
            }
        } else if rx >= 0
            && ry >= 0
            && rz >= 0
            && rx < self.sx * self.tx
            && ry < self.sy * self.ty
            && rz < self.sz * self.tz
            && floor_mod(rx, self.tx) == 0
            && floor_mod(ry, self.ty) == 0
            && floor_mod(rz, self.tz) == 0
        {
            return Some(self.idx(floor_div(rx, self.tx), floor_div(ry, self.ty), floor_div(rz, self.tz)));
        }
        None
    }
}
