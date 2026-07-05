/// The 3-D crosshair position in voxel space (fractional, for sub-voxel pan).
///
/// This is the single source of truth shared across all three MPR viewports.
/// Each viewport derives its displayed slice index and image translation from
/// the relevant components:
///
/// | Viewport | In-plane | Out-of-plane (slice index) |
/// |----------|----------|---------------------------|
/// | Axial    | x, y     | z                         |
/// | Coronal  | x, z     | y                         |
/// | Sagittal | y, z     | x                         |
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Cursor3D {
    /// Column axis — out-of-plane for the sagittal viewport.
    pub x: f32,
    /// Row axis — out-of-plane for the coronal viewport.
    pub y: f32,
    /// Slice axis — out-of-plane for the axial viewport.
    pub z: f32,
}

impl Cursor3D {
    pub fn new(x: f32, y: f32, z: f32) -> Self {
        Self { x, y, z }
    }

    /// Centre the cursor in a volume of the given dimensions.
    pub fn centered(cols: u32, rows: u32, slices: usize) -> Self {
        Self {
            x: cols as f32 / 2.0,
            y: rows as f32 / 2.0,
            z: slices as f32 / 2.0,
        }
    }

    /// Clamp all components to valid voxel ranges.
    pub fn clamped(mut self, cols: u32, rows: u32, slices: usize) -> Self {
        self.x = self.x.clamp(0.0, (cols as f32 - 1.0).max(0.0));
        self.y = self.y.clamp(0.0, (rows as f32 - 1.0).max(0.0));
        self.z = self.z.clamp(0.0, (slices as f32 - 1.0).max(0.0));
        self
    }

    pub fn axial_index(&self) -> usize {
        self.z.round() as usize
    }
    pub fn coronal_index(&self) -> usize {
        self.y.round() as usize
    }
    pub fn sagittal_index(&self) -> usize {
        self.x.round() as usize
    }
}
