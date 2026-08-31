/// Raw decoded pixel data for a single DICOM frame — no egui dependency.
///
/// This is the handoff type between the decode pipeline (series_worker) and
/// both the legacy single-plane viewer and the MPR volume builder.
#[derive(Clone)]
pub enum RawFrame {
    Gray {
        bytes: Vec<u8>,
        rows: u32,
        cols: u32,
        bits_allocated: u16,
        /// 0 = unsigned, 1 = signed
        pixel_repr: u16,
        rescale_slope: f64,
        rescale_intercept: f64,
        /// true for MONOCHROME1 (inverted display)
        invert: bool,
        /// ImagePositionPatient (0020,0032) in mm `[x, y, z]`, if present.
        image_position: Option<[f32; 3]>,
        /// ImageOrientationPatient (0020,0037): six direction cosines, if present.
        ///
        /// Carried per frame rather than per series because a single
        /// `SeriesInstanceUID` may legitimately hold several differently
        /// oriented stacks (a 3-plane localizer is the common case) — DICOM
        /// makes IOP an image-level attribute. `series_stacks` partitions on
        /// it. Keeping it *inside* the frame means it survives the sort in
        /// `finalize_completed_mpr_builds` without a side-array to desync.
        image_orientation: Option<[f32; 6]>,
        /// PixelSpacing (0028,0030) in mm as `(row, col)`, if present. Also a
        /// per-stack property when a series is not geometrically homogeneous.
        pixel_spacing_mm: Option<(f32, f32)>,
    },
    /// Pre-rendered RGBA — used for colour photometric interpretations.
    Rgb { rgba: Vec<u8>, rows: u32, cols: u32 },
}

impl RawFrame {
    pub fn dims(&self) -> (u32, u32) {
        match self {
            RawFrame::Gray { rows, cols, .. } => (*rows, *cols),
            RawFrame::Rgb { rows, cols, .. } => (*rows, *cols),
        }
    }

    /// ImagePositionPatient, or `None` for a colour frame or one whose
    /// instance carried no (0020,0032).
    pub fn image_position(&self) -> Option<[f32; 3]> {
        match self {
            RawFrame::Gray { image_position, .. } => *image_position,
            RawFrame::Rgb { .. } => None,
        }
    }

    /// ImageOrientationPatient — see the field doc for why this is per frame.
    pub fn image_orientation(&self) -> Option<[f32; 6]> {
        match self {
            RawFrame::Gray {
                image_orientation, ..
            } => *image_orientation,
            RawFrame::Rgb { .. } => None,
        }
    }

    /// PixelSpacing as `(row, col)` millimetres.
    pub fn pixel_spacing_mm(&self) -> Option<(f32, f32)> {
        match self {
            RawFrame::Gray {
                pixel_spacing_mm, ..
            } => *pixel_spacing_mm,
            RawFrame::Rgb { .. } => None,
        }
    }
}
