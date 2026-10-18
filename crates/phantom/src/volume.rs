//! Voxel data on a [`Grid`].

use crate::grid::Grid;

/// Voxel values on a grid, `i` fastest, then `j`, then `k` (slice-major, the
/// DICOM frame order).
#[derive(Clone, Debug, PartialEq)]
pub struct Volume<T> {
    pub grid: Grid,
    pub data: Vec<T>,
}

impl<T: Copy> Volume<T> {
    pub fn filled(grid: Grid, value: T) -> Self {
        let data = vec![value; grid.len()];
        Self { grid, data }
    }

    pub fn get(&self, i: usize, j: usize, k: usize) -> T {
        self.data[self.grid.index(i, j, k)]
    }

    /// Slice `k` as one contiguous `nx × ny` image.
    pub fn slice_z(&self, k: usize) -> &[T] {
        let n = self.grid.nx() * self.grid.ny();
        &self.data[k * n..(k + 1) * n]
    }

    pub fn slice_z_mut(&mut self, k: usize) -> &mut [T] {
        let n = self.grid.nx() * self.grid.ny();
        &mut self.data[k * n..(k + 1) * n]
    }
}
