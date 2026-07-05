use egui::Color32;

// ---------------------------------------------------------------------------
// RT structures (contours)
// ---------------------------------------------------------------------------

#[derive(Clone)]
pub enum SamplingGeometrySource {
    ReferencedImage,
    SourcePixelPlanes,
}

#[derive(Clone)]
pub struct SamplingGeometry {
    pub source: SamplingGeometrySource,
    pub image_orientation: Option<[f32; 6]>,
    pub image_position: Option<[f32; 3]>,
    /// Pixel spacing in mm: (row_spacing, col_spacing)
    pub pixel_spacing: Option<(f32, f32)>,
    /// Slice spacing in mm.
    pub slice_spacing: Option<f32>,
}

#[derive(Clone, Default)]
pub struct ContourSamplingMetadata {
    pub referenced_sop_instance_uid: Option<String>,
    pub sampling_geometry: Option<SamplingGeometry>,
    pub plane_offset_mm: Option<f32>,
}

/// A single RT structure (region of interest) from a DICOM RT-Struct file.
///
/// Contours are stored in DICOM patient-space millimetres so they remain
/// independent of the image voxel grid.  At render time the MPR viewer
/// intersects each contour with the current plane and draws the resulting
/// 2-D polyline using egui's painter API.
#[derive(Clone)]
pub struct RtStructure {
    pub name: String,
    pub interpreted_type: String,
    pub color: Color32,
    pub visible: bool,
    /// Canonical base sampling geometry for this ROI, derived either from
    /// referenced images or from embedded Source Pixel Planes metadata.
    pub sampling_geometry: Option<SamplingGeometry>,
    /// One entry per DICOM ContourSequence item (typically one per slice).
    /// Each entry is a closed 3-D polyline: `[[x_mm, y_mm, z_mm], ...]`.
    pub contours: Vec<Vec<[f32; 3]>>,
    /// Per-contour sampling provenance and optional sampling-geometry override.
    pub contour_sampling: Vec<ContourSamplingMetadata>,
}

impl RtStructure {
    pub fn effective_sampling_geometry(&self, contour_index: usize) -> Option<&SamplingGeometry> {
        self.contour_sampling
            .get(contour_index)
            .and_then(|meta| meta.sampling_geometry.as_ref())
            .or(self.sampling_geometry.as_ref())
    }

    /// Find the intersection of this structure's contours with an axial plane
    /// at `z_mm` (within `tolerance_mm`).
    ///
    /// Returns a list of 2-D closed polylines in `(x_mm, y_mm)` image
    /// coordinates, ready to draw on the axial viewport.
    pub fn intersect_axial(&self, z_mm: f32, tolerance_mm: f32) -> Vec<Vec<[f32; 2]>> {
        plane_intersection(self.contours.iter(), 2, 0, 1, z_mm, tolerance_mm)
    }

    /// Find the intersection of this structure's contours with a coronal
    /// plane at `y_mm` (within `tolerance_mm`).
    ///
    /// Returns 2-D polylines in `(x_mm, z_mm)` coordinates.
    pub fn intersect_coronal(&self, y_mm: f32, tolerance_mm: f32) -> Vec<Vec<[f32; 2]>> {
        plane_intersection(self.contours.iter(), 1, 0, 2, y_mm, tolerance_mm)
    }

    /// Find the intersection of this structure's contours with a sagittal
    /// plane at `x_mm` (within `tolerance_mm`).
    ///
    /// Returns 2-D polylines in `(y_mm, z_mm)` coordinates.
    pub fn intersect_sagittal(&self, x_mm: f32, tolerance_mm: f32) -> Vec<Vec<[f32; 2]>> {
        plane_intersection(self.contours.iter(), 0, 1, 2, x_mm, tolerance_mm)
    }
}

// ---------------------------------------------------------------------------
// Internal helpers
// ---------------------------------------------------------------------------

/// Generic plane-intersection helper.
///
/// `axis` — the coordinate index (0=X, 1=Y, 2=Z) of the slicing axis.
/// `u`, `v` — the two in-plane axes to keep.
/// `plane_val` — the coordinate value of the plane.
fn plane_intersection<'a>(
    contours: impl Iterator<Item = &'a Vec<[f32; 3]>>,
    axis: usize,
    u: usize,
    v: usize,
    plane_val: f32,
    tolerance_mm: f32,
) -> Vec<Vec<[f32; 2]>> {
    let mut result = Vec::new();

    for contour in contours {
        if contour.len() < 2 {
            continue;
        }

        // Collect crossing points by iterating over each edge.
        let mut pts: Vec<[f32; 2]> = Vec::new();
        let n = contour.len();
        for i in 0..n {
            let a = contour[i];
            let b = contour[(i + 1) % n];
            let da = a[axis] - plane_val;
            let db = b[axis] - plane_val;

            if da.abs() <= tolerance_mm {
                pts.push([a[u], a[v]]);
                continue;
            }
            if (da < 0.0) != (db < 0.0) {
                // Edge crosses the plane — linearly interpolate.
                let t = da / (da - db);
                let pu = a[u] + t * (b[u] - a[u]);
                let pv = a[v] + t * (b[v] - a[v]);
                pts.push([pu, pv]);
            }
        }

        if !pts.is_empty() {
            result.push(pts);
        }
    }

    result
}
