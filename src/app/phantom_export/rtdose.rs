//! The RT Dose of a prescription-only plan (plan-61 §7.5): one multi-frame
//! grid, axial in patient space, on the internal grid, so with an aligned
//! export a frame lies on every CT slice centre. Each voxel holds the dose of
//! the last target (in structure order, the order that decides the label)
//! whose ROI holds its centre, or 0. Stored as u16 in 1 mGy steps.
//!
//! A tilted or sheared CT does not move it: dose frames are parallel and
//! stacked along their normal, which a sheared stack is not.

use dicom_core::{PrimitiveValue, VR};
use phantom::glam::DVec3;
use phantom::{Grid, RoiMask, StructureInfo};

use super::rtplan::{rounded_gy, targets};
use super::{
    Extra, Header, RT_DOSE_STORAGE, RT_PLAN_STORAGE, RTDOSE_SERIES_NUMBER, ds, finish, put,
    put_seq, sop_ref, strs, text,
};
use dicom_dictionary_std::tags;

/// Gy per stored step.
const DOSE_GRID_SCALING: f64 = 0.001;

/// The stored dose of every voxel of `grid`, `i` fastest: the dose of the
/// last target whose mask (on `grid`) holds it, or 0.
pub(super) fn dose_pixels(
    structures: &[StructureInfo],
    masks: &[RoiMask],
    grid: &Grid,
) -> Vec<u16> {
    let [nx, ny, _] = grid.dims.map(|n| n as usize);
    let mut pixels = vec![0u16; grid.dims.iter().map(|n| *n as usize).product()];
    // Targets in structure order: a later one overwrites an earlier one.
    for (info, gy) in targets(structures) {
        let Some(m) = masks.iter().find(|m| m.id == info.id) else {
            continue;
        };
        let stored = (rounded_gy(gy) / DOSE_GRID_SCALING).round() as u16;
        let [w, h, d] = m.dims;
        let [i0, j0, k0] = m.min;
        for k in 0..d {
            for j in 0..h {
                let row = (k * h + j) * w;
                let out = ((k0 + k) * ny + j0 + j) * nx + i0;
                for i in (0..w).filter(|i| m.occupancy[row + i]) {
                    pixels[out + i] = stored;
                }
            }
        }
    }
    pixels
}

/// Build the RT Dose of `pixels` on `grid`, an axial grid, for the plan of
/// this export.
pub(super) fn build(header: &Header, grid: &Grid, pixels: Vec<u16>, grid_name: &str) -> Extra {
    let uids = &header.uids;
    let description = header.series_description(&format!(" RTDOSE {grid_name}"));
    let mut obj = header.base(
        RT_DOSE_STORAGE,
        &uids.rtdose_sop,
        "RTDOSE",
        &uids.rtdose_series,
        RTDOSE_SERIES_NUMBER,
        &description,
    );
    let o = &mut obj;
    header.put_frame_of_reference(o);
    put(o, tags::INSTANCE_NUMBER, VR::IS, text("1"));
    put(o, tags::OPERATORS_NAME, VR::PN, text(""));

    // Image plane: frame k is plane k of the grid.
    let (row, col) = (grid.direction.x_axis, grid.direction.y_axis);
    let ipp = grid.voxel_to_world(DVec3::ZERO);
    put(
        o,
        tags::IMAGE_POSITION_PATIENT,
        VR::DS,
        strs(ipp.to_array().map(ds)),
    );
    put(
        o,
        tags::IMAGE_ORIENTATION_PATIENT,
        VR::DS,
        strs([row.x, row.y, row.z, col.x, col.y, col.z].map(ds)),
    );
    put(
        o,
        tags::PIXEL_SPACING,
        VR::DS,
        strs([ds(grid.spacing[1]), ds(grid.spacing[0])]),
    );
    put(o, tags::SLICE_THICKNESS, VR::DS, text(&ds(grid.spacing[2])));

    // Multi-frame, image pixel.
    put(
        o,
        tags::NUMBER_OF_FRAMES,
        VR::IS,
        text(&grid.nz().to_string()),
    );
    put(
        o,
        tags::FRAME_INCREMENT_POINTER,
        VR::AT,
        PrimitiveValue::Tags([tags::GRID_FRAME_OFFSET_VECTOR].into_iter().collect()),
    );
    put(
        o,
        tags::SAMPLES_PER_PIXEL,
        VR::US,
        PrimitiveValue::from(1u16),
    );
    put(
        o,
        tags::PHOTOMETRIC_INTERPRETATION,
        VR::CS,
        text("MONOCHROME2"),
    );
    put(
        o,
        tags::ROWS,
        VR::US,
        PrimitiveValue::from(grid.ny() as u16),
    );
    put(
        o,
        tags::COLUMNS,
        VR::US,
        PrimitiveValue::from(grid.nx() as u16),
    );
    put(o, tags::BITS_ALLOCATED, VR::US, PrimitiveValue::from(16u16));
    put(o, tags::BITS_STORED, VR::US, PrimitiveValue::from(16u16));
    put(o, tags::HIGH_BIT, VR::US, PrimitiveValue::from(15u16));
    put(
        o,
        tags::PIXEL_REPRESENTATION,
        VR::US,
        PrimitiveValue::from(0u16),
    );

    // RT Dose.
    put(o, tags::DOSE_UNITS, VR::CS, text("GY"));
    put(o, tags::DOSE_TYPE, VR::CS, text("PHYSICAL"));
    put(o, tags::DOSE_COMMENT, VR::LO, text(&description));
    put(o, tags::DOSE_SUMMATION_TYPE, VR::CS, text("PLAN"));
    put(
        o,
        tags::GRID_FRAME_OFFSET_VECTOR,
        VR::DS,
        strs((0..grid.nz()).map(|k| ds(k as f64 * grid.spacing[2]))),
    );
    put(
        o,
        tags::DOSE_GRID_SCALING,
        VR::DS,
        text(&ds(DOSE_GRID_SCALING)),
    );
    put_seq(
        o,
        tags::REFERENCED_RT_PLAN_SEQUENCE,
        vec![sop_ref(RT_PLAN_STORAGE, &uids.rtplan_sop)],
    );
    put(
        o,
        tags::PIXEL_DATA,
        VR::OW,
        PrimitiveValue::U16(pixels.into()),
    );

    Extra {
        dirs: header.dirs("RTDOSE", &description, &uids.rtdose_series),
        file_name: "RTDOSE.dcm".to_owned(),
        sop_class: RT_DOSE_STORAGE,
        object: finish(obj, RT_DOSE_STORAGE, &uids.rtdose_sop),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A test mask of `dims` at `min`, set where `f(i, j, k)` (grid indices).
    fn mask(
        id: u16,
        min: [usize; 3],
        dims: [usize; 3],
        f: impl Fn(usize, usize, usize) -> bool,
    ) -> RoiMask {
        let mut occupancy = Vec::new();
        for k in 0..dims[2] {
            for j in 0..dims[1] {
                for i in 0..dims[0] {
                    occupancy.push(f(min[0] + i, min[1] + j, min[2] + k));
                }
            }
        }
        RoiMask {
            id,
            min,
            dims,
            occupancy,
        }
    }

    #[test]
    fn the_last_target_wins_and_doseless_structures_paint_nothing() {
        let grid = Grid::axis_aligned([6, 5, 4], [1.0; 3], DVec3::ZERO);
        let info = |id: u16, dose_gy: Option<f32>| StructureInfo {
            id,
            key: format!("s{id}"),
            name: format!("S{id}"),
            roi: true,
            dose_gy,
            ..phantom::Template::EmptyBody.phantom().build().structures()[0].clone()
        };
        let structures = [info(1, Some(2.0)), info(2, Some(0.5)), info(3, None)];
        let masks = [
            mask(1, [0, 0, 0], [4, 5, 4], |_, _, _| true),
            mask(2, [2, 1, 1], [3, 2, 2], |i, _, _| i != 3),
            mask(3, [0, 0, 0], [6, 5, 4], |_, _, _| true),
        ];
        let px = dose_pixels(&structures, &masks, &grid);
        let at = |i: usize, j: usize, k: usize| px[(k * 5 + j) * 6 + i];
        assert_eq!(at(0, 0, 0), 2000);
        assert_eq!(at(2, 1, 1), 500, "the later target");
        assert_eq!(at(3, 1, 1), 2000, "not in the later mask");
        assert_eq!(at(4, 2, 2), 500);
        assert_eq!(at(5, 0, 0), 0, "a structure without a dose");
    }
}
