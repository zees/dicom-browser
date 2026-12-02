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
    /// Pre-rendered RGBA — used for colour photometric interpretations. The
    /// geometry fields mean the same as on [`RawFrame::Gray`]: a colour stack
    /// (a fusion screenshot series, say) can be a volume too.
    Rgb {
        rgba: Vec<u8>,
        rows: u32,
        cols: u32,
        image_position: Option<[f32; 3]>,
        image_orientation: Option<[f32; 6]>,
        pixel_spacing_mm: Option<(f32, f32)>,
    },
}

impl RawFrame {
    /// A colour frame with no geometry yet — the caller stamps it (see
    /// [`Self::set_geometry`]).
    pub fn rgb(rgba: Vec<u8>, rows: u32, cols: u32) -> Self {
        RawFrame::Rgb {
            rgba,
            rows,
            cols,
            image_position: None,
            image_orientation: None,
            pixel_spacing_mm: None,
        }
    }

    pub fn dims(&self) -> (u32, u32) {
        match self {
            RawFrame::Gray { rows, cols, .. } => (*rows, *cols),
            RawFrame::Rgb { rows, cols, .. } => (*rows, *cols),
        }
    }

    pub fn is_rgb(&self) -> bool {
        matches!(self, RawFrame::Rgb { .. })
    }

    /// Stamp the patient-space geometry, whichever the variant.
    pub fn set_geometry(
        &mut self,
        ipp: Option<[f32; 3]>,
        iop: Option<[f32; 6]>,
        spacing: Option<(f32, f32)>,
    ) {
        let (RawFrame::Gray {
            image_position,
            image_orientation,
            pixel_spacing_mm,
            ..
        }
        | RawFrame::Rgb {
            image_position,
            image_orientation,
            pixel_spacing_mm,
            ..
        }) = self;
        *image_position = ipp;
        *image_orientation = iop;
        *pixel_spacing_mm = spacing;
    }

    /// ImagePositionPatient, or `None` when the instance carried no
    /// (0020,0032).
    pub fn image_position(&self) -> Option<[f32; 3]> {
        match self {
            RawFrame::Gray { image_position, .. } | RawFrame::Rgb { image_position, .. } => {
                *image_position
            }
        }
    }

    /// ImageOrientationPatient — see the field doc for why this is per frame.
    pub fn image_orientation(&self) -> Option<[f32; 6]> {
        match self {
            RawFrame::Gray {
                image_orientation, ..
            }
            | RawFrame::Rgb {
                image_orientation, ..
            } => *image_orientation,
        }
    }

    /// Rescaled (modality-LUT) value of the grey pixel at `(row, col)`, or
    /// `None` for a colour frame, an out-of-range position or an unsupported
    /// `BitsAllocated`.
    pub fn gray_value_at(&self, row: u32, col: u32) -> Option<f64> {
        let RawFrame::Gray {
            bytes,
            rows,
            cols,
            bits_allocated,
            pixel_repr,
            rescale_slope,
            rescale_intercept,
            ..
        } = self
        else {
            return None;
        };
        if row >= *rows || col >= *cols {
            return None;
        }
        let idx = (row as usize) * (*cols as usize) + col as usize;
        let signed = *pixel_repr == 1;
        let stored = match bits_allocated {
            8 => {
                let b = *bytes.get(idx)?;
                if signed { b as i8 as f64 } else { b as f64 }
            }
            16 => {
                let b = bytes.get(idx * 2..idx * 2 + 2)?;
                let b = [b[0], b[1]];
                if signed {
                    i16::from_le_bytes(b) as f64
                } else {
                    u16::from_le_bytes(b) as f64
                }
            }
            32 => {
                let b = bytes.get(idx * 4..idx * 4 + 4)?;
                let b = [b[0], b[1], b[2], b[3]];
                if signed {
                    i32::from_le_bytes(b) as f64
                } else {
                    u32::from_le_bytes(b) as f64
                }
            }
            _ => return None,
        };
        Some(stored * rescale_slope + rescale_intercept)
    }

    /// PixelSpacing as `(row, col)` millimetres.
    pub fn pixel_spacing_mm(&self) -> Option<(f32, f32)> {
        match self {
            RawFrame::Gray {
                pixel_spacing_mm, ..
            }
            | RawFrame::Rgb {
                pixel_spacing_mm, ..
            } => *pixel_spacing_mm,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn gray(bytes: Vec<u8>, bits_allocated: u16, pixel_repr: u16, slope: f64) -> RawFrame {
        RawFrame::Gray {
            bytes,
            rows: 1,
            cols: 2,
            bits_allocated,
            pixel_repr,
            rescale_slope: slope,
            rescale_intercept: 0.0,
            invert: false,
            image_position: None,
            image_orientation: None,
            pixel_spacing_mm: None,
        }
    }

    #[test]
    fn gray_value_at_decodes_32_bit_and_rescales() {
        let mut bytes = 7u32.to_le_bytes().to_vec();
        bytes.extend(100_000u32.to_le_bytes());
        let f = gray(bytes, 32, 0, 0.5);
        assert_eq!(f.gray_value_at(0, 0), Some(3.5));
        assert_eq!(f.gray_value_at(0, 1), Some(50_000.0));
        assert_eq!(f.gray_value_at(0, 2), None);
        assert_eq!(f.gray_value_at(1, 0), None);
    }

    #[test]
    fn gray_value_at_honours_pixel_representation() {
        let mut bytes = (-5i16).to_le_bytes().to_vec();
        bytes.extend(3i16.to_le_bytes());
        assert_eq!(
            gray(bytes.clone(), 16, 1, 1.0).gray_value_at(0, 0),
            Some(-5.0)
        );
        assert_eq!(gray(bytes, 16, 0, 1.0).gray_value_at(0, 0), Some(65531.0));
    }
}
