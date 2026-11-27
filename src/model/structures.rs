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

/// Contour Geometric Type (3006,0042) of one RTSTRUCT contour.
///
/// Closed contours of an ROI on one plane are always combined by exclusive
/// disjunction (even-odd), whether flagged `CLOSEDPLANAR_XOR` or plain
/// `CLOSED_PLANAR`: most producers encode holes as nested polygons without
/// flagging it (see `src/doc/plan-48-contour-xor-holes.md`). The two closed
/// variants are therefore treated identically; only the open / point types
/// are kept out of the solid.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ContourGeometricType {
    #[default]
    ClosedPlanar,
    ClosedPlanarXor,
    OpenPlanar,
    OpenNonplanar,
    Point,
}

impl ContourGeometricType {
    /// Parse the DICOM code string; `None` for an unknown value.
    pub fn from_dicom(value: &str) -> Option<Self> {
        match value.trim() {
            "CLOSED_PLANAR" => Some(Self::ClosedPlanar),
            "CLOSEDPLANAR_XOR" => Some(Self::ClosedPlanarXor),
            "OPEN_PLANAR" => Some(Self::OpenPlanar),
            "OPEN_NONPLANAR" => Some(Self::OpenNonplanar),
            "POINT" => Some(Self::Point),
            _ => None,
        }
    }

    /// Whether the contour bounds an area (and so takes part in the solid).
    pub fn is_closed(self) -> bool {
        matches!(self, Self::ClosedPlanar | Self::ClosedPlanarXor)
    }
}

#[derive(Clone, Default)]
pub struct ContourSamplingMetadata {
    pub referenced_sop_instance_uid: Option<String>,
    pub sampling_geometry: Option<SamplingGeometry>,
    pub plane_offset_mm: Option<f32>,
    /// Contour Geometric Type (3006,0042); `ClosedPlanar` when absent.
    pub geometric_type: ContourGeometricType,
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
    /// Each entry is a 3-D polyline `[[x_mm, y_mm, z_mm], ...]`, closed unless
    /// its `contour_sampling[k].geometric_type` says otherwise.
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
        self.intersect_plane_basis(
            [0.0, 0.0, 1.0],
            [1.0, 0.0, 0.0],
            [0.0, 1.0, 0.0],
            z_mm,
            tolerance_mm,
        )
    }

    /// Find the intersection of this structure's contours with a coronal
    /// plane at `y_mm` (within `tolerance_mm`).
    ///
    /// Returns 2-D polylines in `(x_mm, z_mm)` coordinates.
    pub fn intersect_coronal(&self, y_mm: f32, tolerance_mm: f32) -> Vec<Vec<[f32; 2]>> {
        self.intersect_plane_basis(
            [0.0, 1.0, 0.0],
            [1.0, 0.0, 0.0],
            [0.0, 0.0, 1.0],
            y_mm,
            tolerance_mm,
        )
    }

    /// Find the intersection of this structure's contours with a sagittal
    /// plane at `x_mm` (within `tolerance_mm`).
    ///
    /// Returns 2-D polylines in `(y_mm, z_mm)` coordinates.
    pub fn intersect_sagittal(&self, x_mm: f32, tolerance_mm: f32) -> Vec<Vec<[f32; 2]>> {
        self.intersect_plane_basis(
            [1.0, 0.0, 0.0],
            [0.0, 1.0, 0.0],
            [0.0, 0.0, 1.0],
            x_mm,
            tolerance_mm,
        )
    }

    /// Find the intersection of this structure's contours with the plane
    /// `dot(p, fixed_axis) == plane_val` (within `tolerance_mm`), returning
    /// 2-D polylines projected onto `(u_axis, v_axis)`.
    ///
    /// With canonical patient axes this reproduces `intersect_axial` /
    /// `intersect_coronal` / `intersect_sagittal`; passing a basis derived
    /// from the image volume's `ImageOrientationPatient` projects the contours
    /// into the voxel-grid mm space the MPR viewports draw in (needed for
    /// non-HFS orientations such as FFS).
    pub fn intersect_plane_basis(
        &self,
        fixed_axis: [f32; 3],
        u_axis: [f32; 3],
        v_axis: [f32; 3],
        plane_val: f32,
        tolerance_mm: f32,
    ) -> Vec<Vec<[f32; 2]>> {
        plane_intersection(
            self.contours.iter(),
            fixed_axis,
            u_axis,
            v_axis,
            plane_val,
            tolerance_mm,
        )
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
/// A binary occupancy volume on a **patient-axis-aligned** regular grid: by
/// construction (`seg_worker` resamples each frame's pixels through its
/// `ImageOrientationPatient`), increasing voxel index means increasing patient
/// coordinate on every axis, with `origin_mm` at the minimum patient corner.
/// Voxel `(z, y, x)` is occupied iff `occupancy[z * ny * nx + y * nx + x]` is
/// true, and its centre in MPR-local millimetres is
/// `origin_mm + [x * dx, y * dy, z * dz]` (with `spacing = (dz, dy, dx)`).
///
/// The in-plane axes and their spacings are derived from the frame IOP, so any
/// axis-aligned orientation (HFS/FFS/HFP/FFP/decubitus) is placed exactly;
/// truly oblique SEG frames are resampled approximately (see the `is_axial`
/// guard in `seg_worker`).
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

/// Provenance of a [`Structure3D`]: which DICOM object/series it was decoded
/// from. Used by the ROI table to group structures per source when a viewer
/// composites more than one (e.g. a KOS referencing a SEG series plus an RT
/// Structure Set). Display-only — no consumer keys data off it.
#[derive(Clone, Default)]
pub struct StructureSource {
    /// Originating DICOM modality, e.g. "RTSTRUCT" or "SEG". Empty when unknown.
    pub modality: String,
    /// Human-readable name of the source object (RT Structure Set Label / SEG
    /// series description); shown as a tooltip to disambiguate sources sharing a
    /// modality. May be empty.
    pub label: String,
    /// Stable grouping key — structures sharing this key came from the same
    /// source object/series. RTSTRUCT → SOP Instance UID; SEG → Series Instance UID.
    pub key: String,
}

/// Distinct colours for structures whose source gives none (SEG segments
/// without Recommended Display CIELab, MetaImage labels), by index.
pub fn fallback_color(index: usize) -> Color32 {
    const PALETTE: [Color32; 8] = [
        Color32::from_rgb(255, 96, 96),
        Color32::from_rgb(96, 200, 96),
        Color32::from_rgb(96, 160, 255),
        Color32::from_rgb(255, 200, 64),
        Color32::from_rgb(200, 96, 255),
        Color32::from_rgb(64, 220, 220),
        Color32::from_rgb(255, 140, 64),
        Color32::from_rgb(180, 180, 180),
    ];
    PALETTE[index % PALETTE.len()]
}

/// A single source-agnostic 3D structure shown in the MPR viewer.
#[derive(Clone)]
pub struct Structure3D {
    pub name: String,
    pub interpreted_type: String,
    /// ROI Number (3006,0022) in the source RTSTRUCT — what an RT Plan's
    /// Referenced ROI Number (3006,0084) points at, together with
    /// `source.key`. `None` for SEG segments and unnumbered ROIs.
    pub roi_number: Option<i32>,
    pub color: Color32,
    pub visible: bool,
    pub geometry: StructureGeometry,
    pub source: StructureSource,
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

    pub fn roi_kind(&self) -> Option<RoiKind> {
        RoiKind::classify(&self.name, &self.interpreted_type)
    }
}

/// The ROI categories the viewer treats specially (display order, default
/// visibility). Everything else — organs, markers, rings — is `None`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RoiKind {
    Ptv,
    Gtv,
    Ctv,
    External,
    Support,
}

impl RoiKind {
    const KEYWORDS: [(&str, RoiKind); 5] = [
        ("PTV", RoiKind::Ptv),
        ("GTV", RoiKind::Gtv),
        ("CTV", RoiKind::Ctv),
        ("EXTERNAL", RoiKind::External),
        ("SUPPORT", RoiKind::Support),
    ];

    /// `RTROIInterpretedType` is the DICOM answer; the name's first word
    /// catches the structure sets that leave it empty, which is most of them —
    /// but a set that *did* fill the type in is believed over its own naming.
    pub fn classify(name: &str, interpreted_type: &str) -> Option<RoiKind> {
        let lookup = |word: &str| {
            Self::KEYWORDS
                .iter()
                .find(|(k, _)| word.eq_ignore_ascii_case(k))
                .map(|&(_, kind)| kind)
        };
        let ty = interpreted_type.trim();
        if !ty.is_empty() {
            return lookup(ty);
        }
        let first = name
            .split(|c: char| !c.is_alphabetic())
            .find(|t| !t.is_empty())
            .unwrap_or_default();
        lookup(first)
    }
}

// ---------------------------------------------------------------------------
// Internal helpers
// ---------------------------------------------------------------------------

#[inline]
fn dot3(a: [f32; 3], b: [f32; 3]) -> f32 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
}

/// Generic plane-intersection helper.
///
/// `fixed_axis` — the slicing axis; the plane is `dot(p, fixed_axis) == plane_val`.
/// `u_axis`, `v_axis` — the two in-plane axes to project onto.
fn plane_intersection<'a>(
    contours: impl Iterator<Item = &'a Vec<[f32; 3]>>,
    fixed_axis: [f32; 3],
    u_axis: [f32; 3],
    v_axis: [f32; 3],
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
            let da = dot3(a, fixed_axis) - plane_val;
            let db = dot3(b, fixed_axis) - plane_val;

            if da.abs() <= tolerance_mm {
                pts.push([dot3(a, u_axis), dot3(a, v_axis)]);
                continue;
            }
            if (da < 0.0) != (db < 0.0) {
                // Edge crosses the plane — linearly interpolate (projection is
                // linear, so interpolating the projected coordinates is exact).
                let t = da / (da - db);
                let au = dot3(a, u_axis);
                let av = dot3(a, v_axis);
                let pu = au + t * (dot3(b, u_axis) - au);
                let pv = av + t * (dot3(b, v_axis) - av);
                pts.push([pu, pv]);
            }
        }

        if !pts.is_empty() {
            result.push(pts);
        }
    }

    result
}

#[cfg(test)]
mod tests {
    use super::ContourGeometricType as T;

    #[test]
    fn contour_geometric_type_parses_and_defaults_to_closed() {
        assert_eq!(T::from_dicom("CLOSED_PLANAR"), Some(T::ClosedPlanar));
        assert_eq!(T::from_dicom("CLOSEDPLANAR_XOR "), Some(T::ClosedPlanarXor));
        assert_eq!(T::from_dicom("OPEN_PLANAR"), Some(T::OpenPlanar));
        assert_eq!(T::from_dicom("OPEN_NONPLANAR"), Some(T::OpenNonplanar));
        assert_eq!(T::from_dicom("POINT"), Some(T::Point));
        assert_eq!(T::from_dicom("BOGUS"), None);
        assert_eq!(T::default(), T::ClosedPlanar);
        assert!(T::ClosedPlanar.is_closed() && T::ClosedPlanarXor.is_closed());
        assert!(!T::OpenPlanar.is_closed() && !T::OpenNonplanar.is_closed());
        assert!(!T::Point.is_closed());
    }
}
