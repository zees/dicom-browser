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
    },
    /// Pre-rendered RGBA — used for colour photometric interpretations.
    Rgb {
        rgba: Vec<u8>,
        rows: u32,
        cols: u32,
    },
}

impl RawFrame {
    pub fn dims(&self) -> (u32, u32) {
        match self {
            RawFrame::Gray { rows, cols, .. } => (*rows, *cols),
            RawFrame::Rgb  { rows, cols, .. } => (*rows, *cols),
        }
    }
}
