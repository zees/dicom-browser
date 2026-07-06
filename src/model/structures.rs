use egui::Color32;

// ---------------------------------------------------------------------------
// 3D structures — source-agnostic
//
// A `Structure3D` is one nameable, colored 3D object shown in the MPR viewer.
// Its geometry comes from one of several DICOM sources (RT Structure Set
// contours, DICOM Segmentation voxel masks, …) but everything downstream —
// mesh reconstruction, plane slicing, DVH, BEV, the 3D pane — operates on the
// reconstructed `StructureMesh`, so it is agnostic to which source produced it.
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

/// Contour-based geometry from a DICOM RT Structure Set.
///
/// Contours are stored in DICOM patient-space millimetres (already shifted to
/// MPR-local origin) so they remain independent of the image voxel grid.  At
/// render time the MPR viewer intersects each contour with the current plane
/// and draws the resulting 2-D polyline using egui's painter API.
#[derive(Clone)]
pub struct ContourGeometry {
    /// Canonical base sampling geometry for this ROI, derived either from
    /// referenced images or from embedded Source Pixel Planes metadata.
    pub sampling_geometry: Option<SamplingGeometry>,
    /// One entry per DICOM ContourSequence item (typically one per slice).
    /// Each entry is a closed 3-D polyline: `[[x_mm, y_mm, z_mm], ...]`.
    pub contours: Vec<Vec<[f32; 3]>>,
    /// Per-contour sampling provenance and optional sampling-geometry override.
    pub contour_sampling: Vec<ContourSamplingMetadata>,
}

impl ContourGeometry {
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

    /// Z-extent (in MPR-local mm) spanned by all contour points.
    pub fn z_range_mm(&self) -> Option<(f32, f32)> {
        let mut z_min = f32::INFINITY;
        let mut z_max = f32::NEG_INFINITY;
        for contour in &self.contours {
            for p in contour {
                z_min = z_min.min(p[2]);
                z_max = z_max.max(p[2]);
            }
        }
        (z_min.is_finite() && z_max.is_finite()).then_some((z_min, z_max))
    }
}

/// Voxel-mask geometry from a DICOM Segmentation (SEG) segment.
///
/// A binary occupancy volume on an axis-aligned regular grid.  Voxel `(z, y, x)`
/// is occupied iff `occupancy[z * ny * nx + y * nx + x]` is true, and its centre
/// in MPR-local millimetres is
/// `origin_mm + [x * dx, y * dy, z * dz]` (with `spacing = (dz, dy, dx)`).
///
/// Like the RTSTRUCT contour pipeline, the reconstruction assumes axial
/// (approximately identity `ImageOrientationPatient`) frames — the dominant
/// case for clinical SEG objects.
#[derive(Clone)]
pub struct SegMask {
    /// MPR-local mm position of the centre of voxel `(0, 0, 0)`.
    pub origin_mm: [f32; 3],
    /// (dz, dy, dx) grid spacing in mm.
    pub spacing: (f32, f32, f32),
    /// (nz, ny, nx) grid dimensions.
    pub dims: (usize, usize, usize),
    /// Row-major occupancy: index `z * ny * nx + y * nx + x`.
    pub occupancy: Vec<bool>,
}

impl SegMask {
    #[inline]
    pub fn at(&self, z: usize, y: usize, x: usize) -> bool {
        let (_, ny, nx) = self.dims;
        self.occupancy
            .get(z * ny * nx + y * nx + x)
            .copied()
            .unwrap_or(false)
    }

    /// Number of occupied voxels.
    pub fn occupied_voxels(&self) -> usize {
        self.occupancy.iter().filter(|&&v| v).count()
    }

    /// Z-extent (in MPR-local mm) spanned by occupied voxels.
    pub fn z_range_mm(&self) -> Option<(f32, f32)> {
        let (nz, ny, nx) = self.dims;
        let (dz, _, _) = self.spacing;
        let mut z_min = None;
        let mut z_max = None;
        for z in 0..nz {
            let plane_has = (0..ny * nx).any(|i| self.occupancy[z * ny * nx + i]);
            if plane_has {
                z_min.get_or_insert(z);
                z_max = Some(z);
            }
        }
        match (z_min, z_max) {
            (Some(a), Some(b)) => Some((
                self.origin_mm[2] + a as f32 * dz,
                self.origin_mm[2] + b as f32 * dz,
            )),
            _ => None,
        }
    }
}

/// How a `Structure3D`'s 3D shape is described. Both variants reconstruct into
/// the same `StructureMesh` at render time.
#[derive(Clone)]
pub enum StructureGeometry {
    /// RT Structure Set contour stack.
    Contours(ContourGeometry),
    /// DICOM Segmentation binary voxel mask.
    VoxelMask(SegMask),
}

/// A single source-agnostic 3D structure shown in the MPR viewer.
#[derive(Clone)]
pub struct Structure3D {
    pub name: String,
    pub interpreted_type: String,
    pub color: Color32,
    pub visible: bool,
    pub geometry: StructureGeometry,
}

impl Structure3D {
    pub fn contour_geometry(&self) -> Option<&ContourGeometry> {
        match &self.geometry {
            StructureGeometry::Contours(c) => Some(c),
            _ => None,
        }
    }

    pub fn seg_mask(&self) -> Option<&SegMask> {
        match &self.geometry {
            StructureGeometry::VoxelMask(m) => Some(m),
            _ => None,
        }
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
