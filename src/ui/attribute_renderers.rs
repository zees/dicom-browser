use dicom_core::Tag;

// ---------------------------------------------------------------------------
// Trait
// ---------------------------------------------------------------------------

/// A renderer knows whether it applies to a DICOM attribute and draws an
/// adapted (human-readable) view of the raw value into an egui `Ui`.
///
/// # Extension points
///
/// Implement this trait and register an instance with [`RendererRegistry::register`]
/// to plug in a new adapted view.  Match criteria (in decreasing priority):
///
/// | Priority tier | Example use case |
/// |---------------|-----------------|
/// | 30            | Exact tag `(group, element)` |
/// | 20            | Keyword contains a substring (e.g. `"Point"` → x/y/z display) |
/// | 10            | VR-based (e.g. `"PN"`, `"DT"`) |
/// |  0            | Fallback / raw display |
pub trait AttributeRenderer: Send + Sync {
    /// Human-readable name for this renderer (shown in the detail dialog).
    #[allow(dead_code)]
    fn name(&self) -> &str;

    /// Priority — higher wins when multiple renderers match.
    fn priority(&self) -> u32;

    /// Returns `true` if this renderer can handle the given attribute.
    fn matches(&self, tag: &Tag, keyword: &str, vr: &str) -> bool;

    /// Draw the adapted view into `ui`.
    ///
    /// `value` is the full, untruncated raw DICOM string.
    /// `multiplicity` is the VM (value multiplicity) count.
    fn render(&self, ui: &mut egui::Ui, value: &str, multiplicity: u32);
}

// ---------------------------------------------------------------------------
// Registry
// ---------------------------------------------------------------------------

/// Holds all registered renderers, sorted by descending priority.
pub struct RendererRegistry {
    renderers: Vec<Box<dyn AttributeRenderer>>,
}

impl RendererRegistry {
    /// Build the default registry with all built-in renderers pre-registered.
    pub fn new() -> Self {
        let mut r = Self {
            renderers: Vec::new(),
        };
        r.register(Box::new(PnRenderer));
        r.register(Box::new(DtRenderer));
        r.register(Box::new(DaRenderer));
        r.register(Box::new(TmRenderer));
        r.register(Box::new(ImageOrientationPatientRenderer));
        r.register(Box::new(FrameOfReferenceTransformationMatrixRenderer));
        r.register(Box::new(PixelDataRenderer));
        r.register(Box::new(RawRenderer));
        r
    }

    /// Register an additional renderer.
    /// The registry re-sorts by priority after insertion.
    pub fn register(&mut self, renderer: Box<dyn AttributeRenderer>) {
        self.renderers.push(renderer);
        self.renderers
            .sort_by_key(|b| std::cmp::Reverse(b.priority()));
    }

    /// Find the highest-priority renderer that matches the attribute.
    ///
    /// When the registry was created via [`RendererRegistry::new`] this always
    /// returns `Some` (at minimum the `RawRenderer` fallback).
    pub fn find(&self, tag: &Tag, keyword: &str, vr: &str) -> Option<&dyn AttributeRenderer> {
        self.renderers
            .iter()
            .find(|r| r.matches(tag, keyword, vr))
            .map(|r| r.as_ref())
    }

    /// Whether a non-fallback (priority > 0) renderer exists for this attribute.
    pub fn has_adapted_renderer(&self, tag: &Tag, keyword: &str, vr: &str) -> bool {
        self.renderers
            .iter()
            .any(|r| r.priority() > 0 && r.matches(tag, keyword, vr))
    }
}

impl Default for RendererRegistry {
    fn default() -> Self {
        Self::new()
    }
}

// ---------------------------------------------------------------------------
// Internal helper
// ---------------------------------------------------------------------------

fn label_row(ui: &mut egui::Ui, label: &str, value: &str) {
    ui.strong(label);
    ui.label(value);
    ui.end_row();
}

// ---------------------------------------------------------------------------
// PN – Person Name  (VR = "PN")
// ---------------------------------------------------------------------------
// DICOM PN component order:  FamilyName ^ GivenName ^ MiddleName ^ Prefix ^ Suffix
// Name groups separated by  '='  (alphabetic / ideographic / phonetic).
// Multiple person values (VM > 1) separated by '\'.

const PN_COMPONENT_LABELS: [&str; 5] = [
    "Family Name",
    "Given Name",
    "Middle Name",
    "Prefix",
    "Suffix",
];
const PN_GROUP_LABELS: [&str; 3] = ["Alphabetic", "Ideographic", "Phonetic"];

struct PnRenderer;

impl AttributeRenderer for PnRenderer {
    fn name(&self) -> &str {
        "Person Name"
    }
    fn priority(&self) -> u32 {
        10
    }
    fn matches(&self, _tag: &Tag, _keyword: &str, vr: &str) -> bool {
        vr == "PN"
    }

    fn render(&self, ui: &mut egui::Ui, value: &str, _multiplicity: u32) {
        let persons: Vec<&str> = value.split('\\').collect();
        for (person_idx, person_raw) in persons.iter().enumerate() {
            if persons.len() > 1 {
                ui.label(egui::RichText::new(format!("Person {}", person_idx + 1)).strong());
                ui.separator();
            }
            let groups: Vec<&str> = person_raw.split('=').collect();
            for (group_idx, group) in groups.iter().enumerate() {
                if groups.len() > 1 {
                    let glabel = PN_GROUP_LABELS.get(group_idx).copied().unwrap_or("Other");
                    ui.label(egui::RichText::new(glabel).italics().small());
                }
                let components: Vec<&str> = group.split('^').collect();
                egui::Grid::new(format!("pn_grid_{person_idx}_{group_idx}"))
                    .num_columns(2)
                    .spacing([16.0, 4.0])
                    .show(ui, |ui| {
                        for (i, &label) in PN_COMPONENT_LABELS.iter().enumerate() {
                            let component = components.get(i).copied().unwrap_or("");
                            label_row(ui, label, component);
                        }
                    });
                if group_idx + 1 < groups.len() {
                    ui.add_space(4.0);
                }
            }
            if person_idx + 1 < persons.len() {
                ui.separator();
            }
        }
    }
}

// ---------------------------------------------------------------------------
// DT – DateTime  (VR = "DT")
// ---------------------------------------------------------------------------
// Format: YYYYMMDDHHMMSS.FFFFFF&ZZZZ   (right-truncated; all after YYYY optional)
// Timezone: trailing +HHMM or -HHMM

struct DtRenderer;

impl AttributeRenderer for DtRenderer {
    fn name(&self) -> &str {
        "Date Time"
    }
    fn priority(&self) -> u32 {
        10
    }
    fn matches(&self, _tag: &Tag, _keyword: &str, vr: &str) -> bool {
        vr == "DT"
    }

    fn render(&self, ui: &mut egui::Ui, value: &str, _multiplicity: u32) {
        let values: Vec<&str> = value.split('\\').collect();
        for (i, v) in values.iter().enumerate() {
            if values.len() > 1 {
                ui.label(egui::RichText::new(format!("Value {}", i + 1)).strong());
            }
            egui::Grid::new(format!("dt_grid_{i}"))
                .num_columns(2)
                .spacing([16.0, 4.0])
                .show(ui, |ui| {
                    render_dt_grid(ui, v.trim());
                });
            if i + 1 < values.len() {
                ui.add_space(4.0);
            }
        }
    }
}

fn render_dt_grid(ui: &mut egui::Ui, v: &str) {
    let (dt, tz) = split_dt_timezone(v);
    label_row(ui, "Year", dt.get(0..4).unwrap_or(""));
    label_row(ui, "Month", dt.get(4..6).unwrap_or(""));
    label_row(ui, "Day", dt.get(6..8).unwrap_or(""));
    label_row(ui, "Hour", dt.get(8..10).unwrap_or(""));
    label_row(ui, "Minute", dt.get(10..12).unwrap_or(""));
    label_row(ui, "Second", dt.get(12..14).unwrap_or(""));
    if let Some(dot) = dt.find('.') {
        label_row(ui, "Fractional seconds", &dt[dot + 1..]);
    }
    if !tz.is_empty() {
        label_row(ui, "Timezone", tz);
    }
}

/// Split `"20231225183045.123456+0200"` into `("20231225183045.123456", "+0200")`.
fn split_dt_timezone(v: &str) -> (&str, &str) {
    if v.len() >= 5 {
        // Search from position 1 to avoid treating a leading '-' as timezone
        if let Some(pos) = v[1..].rfind(['+', '-']).map(|p| p + 1) {
            return (&v[..pos], &v[pos..]);
        }
    }
    (v, "")
}

// ---------------------------------------------------------------------------
// DA – Date  (VR = "DA")
// ---------------------------------------------------------------------------
// Format: YYYYMMDD

struct DaRenderer;

impl AttributeRenderer for DaRenderer {
    fn name(&self) -> &str {
        "Date"
    }
    fn priority(&self) -> u32 {
        10
    }
    fn matches(&self, _tag: &Tag, _keyword: &str, vr: &str) -> bool {
        vr == "DA"
    }

    fn render(&self, ui: &mut egui::Ui, value: &str, _multiplicity: u32) {
        let values: Vec<&str> = value.split('\\').collect();
        for (i, v) in values.iter().enumerate() {
            if values.len() > 1 {
                ui.label(egui::RichText::new(format!("Value {}", i + 1)).strong());
            }
            egui::Grid::new(format!("da_grid_{i}"))
                .num_columns(2)
                .spacing([16.0, 4.0])
                .show(ui, |ui| {
                    let s = v.trim();
                    label_row(ui, "Year", s.get(0..4).unwrap_or(""));
                    label_row(ui, "Month", s.get(4..6).unwrap_or(""));
                    label_row(ui, "Day", s.get(6..8).unwrap_or(""));
                });
            if i + 1 < values.len() {
                ui.add_space(4.0);
            }
        }
    }
}

// ---------------------------------------------------------------------------
// TM – Time  (VR = "TM")
// ---------------------------------------------------------------------------
// Format: HHMMSS.FFFFFF  (right-truncated)

struct TmRenderer;

impl AttributeRenderer for TmRenderer {
    fn name(&self) -> &str {
        "Time"
    }
    fn priority(&self) -> u32 {
        10
    }
    fn matches(&self, _tag: &Tag, _keyword: &str, vr: &str) -> bool {
        vr == "TM"
    }

    fn render(&self, ui: &mut egui::Ui, value: &str, _multiplicity: u32) {
        let values: Vec<&str> = value.split('\\').collect();
        for (i, v) in values.iter().enumerate() {
            if values.len() > 1 {
                ui.label(egui::RichText::new(format!("Value {}", i + 1)).strong());
            }
            egui::Grid::new(format!("tm_grid_{i}"))
                .num_columns(2)
                .spacing([16.0, 4.0])
                .show(ui, |ui| {
                    let s = v.trim();
                    label_row(ui, "Hour", s.get(0..2).unwrap_or(""));
                    label_row(ui, "Minute", s.get(2..4).unwrap_or(""));
                    label_row(ui, "Second", s.get(4..6).unwrap_or(""));
                    if let Some(dot) = s.find('.') {
                        label_row(ui, "Fractional seconds", &s[dot + 1..]);
                    }
                });
            if i + 1 < values.len() {
                ui.add_space(4.0);
            }
        }
    }
}

// ---------------------------------------------------------------------------
// ImageOrientationPatient  (0020,0037)
// ---------------------------------------------------------------------------
// VR = DS, VM = 6: F\F\F\F\F\F
// First triplet:  direction cosines of the image row    w.r.t. patient coords
// Second triplet: direction cosines of the image column w.r.t. patient coords
//
// DICOM patient coordinate system:
//   X: increases to the patient's left
//   Y: increases to the patient's posterior
//   Z: increases toward the patient's head
//
// The angle a vector makes with an axis equals arccos(direction cosine).

struct ImageOrientationPatientRenderer;

impl AttributeRenderer for ImageOrientationPatientRenderer {
    fn name(&self) -> &str {
        "Image Orientation (Patient)"
    }
    fn priority(&self) -> u32 {
        20
    }

    fn matches(&self, _tag: &Tag, keyword: &str, _vr: &str) -> bool {
        keyword == "ImageOrientationPatient"
    }

    fn render(&self, ui: &mut egui::Ui, value: &str, _multiplicity: u32) {
        // Parse the six decimal strings
        let parts: Vec<f64> = value
            .split('\\')
            .filter_map(|s| s.trim().parse().ok())
            .collect();

        if parts.len() < 6 {
            ui.label(
                egui::RichText::new(format!("Cannot parse: {value}"))
                    .color(egui::Color32::from_rgb(200, 60, 60)),
            );
            return;
        }

        let row = [parts[0], parts[1], parts[2]];
        let col = [parts[3], parts[4], parts[5]];

        // arccos(direction cosine) clamped to [-1, 1] for robustness
        let angle_deg = |cos: f64| cos.clamp(-1.0, 1.0).acos().to_degrees();

        // Column headers match the patient coordinate axes
        const AXES: [&str; 3] = ["X (-> left)", "Y (-> posterior)", "Z (-> head)"];

        egui::Grid::new("iop_grid")
            .num_columns(4)
            .spacing([16.0, 4.0])
            .striped(true)
            .show(ui, |ui| {
                // Header row
                ui.label("");
                for ax in &AXES {
                    ui.strong(*ax);
                }
                ui.end_row();

                // Row direction cosines
                ui.strong("Row cosines");
                for &c in &row {
                    ui.label(egui::RichText::new(format!("{c:+.6}")).monospace());
                }
                ui.end_row();

                // Row angles
                ui.strong("Row angles");
                for &c in &row {
                    ui.label(egui::RichText::new(format!("{:.2}°", angle_deg(c))).monospace());
                }
                ui.end_row();

                // Column direction cosines
                ui.strong("Col cosines");
                for &c in &col {
                    ui.label(egui::RichText::new(format!("{c:+.6}")).monospace());
                }
                ui.end_row();

                // Column angles
                ui.strong("Col angles");
                for &c in &col {
                    ui.label(egui::RichText::new(format!("{:.2}°", angle_deg(c))).monospace());
                }
                ui.end_row();
            });
    }
}

// ---------------------------------------------------------------------------
// FrameOfReferenceTransformationMatrix  (300A,06C6)
// ---------------------------------------------------------------------------
// VR = DS, VM = 16: row-major 4×4 homogeneous transformation matrix.
//
// Layout:
//   | R00 R01 R02 Tx |
//   | R10 R11 R12 Ty |
//   | R20 R21 R22 Tz |
//   |  0   0   0   1 |
//
// Rotation is extracted as ZYX Euler angles (yaw → pitch → roll).

struct FrameOfReferenceTransformationMatrixRenderer;

impl AttributeRenderer for FrameOfReferenceTransformationMatrixRenderer {
    fn name(&self) -> &str {
        "Frame of Reference Transformation Matrix"
    }
    fn priority(&self) -> u32 {
        30
    }

    fn matches(&self, _tag: &Tag, keyword: &str, _vr: &str) -> bool {
        keyword == "FrameOfReferenceTransformationMatrix"
    }

    fn render(&self, ui: &mut egui::Ui, value: &str, _multiplicity: u32) {
        let parts: Vec<f64> = value
            .split('\\')
            .filter_map(|s| s.trim().parse().ok())
            .collect();

        if parts.len() < 16 {
            ui.label(
                egui::RichText::new(format!(
                    "Expected 16 values, found {}: {value}",
                    parts.len()
                ))
                .color(egui::Color32::from_rgb(200, 60, 60)),
            );
            return;
        }

        let m = &parts[..16];

        // 4×4 matrix display
        ui.label(egui::RichText::new("Matrix (row-major)").strong());
        egui::Grid::new("fortm_matrix")
            .num_columns(4)
            .spacing([8.0, 4.0])
            .striped(true)
            .show(ui, |ui| {
                for row in 0..4 {
                    for col in 0..4 {
                        let v = m[row * 4 + col];
                        ui.label(egui::RichText::new(format!("{v:+.6}")).monospace());
                    }
                    ui.end_row();
                }
            });

        ui.add_space(8.0);

        // Translation
        let tx = m[3];
        let ty = m[7];
        let tz = m[11];

        ui.label(egui::RichText::new("Translation").strong());
        egui::Grid::new("fortm_translation")
            .num_columns(2)
            .spacing([16.0, 4.0])
            .show(ui, |ui| {
                label_row(ui, "X", &format!("{tx:.4}"));
                label_row(ui, "Y", &format!("{ty:.4}"));
                label_row(ui, "Z", &format!("{tz:.4}"));
            });

        ui.add_space(8.0);

        // Euler angles from the upper-left 3×3 rotation submatrix (ZYX convention)
        // R = | m[0] m[1] m[2] |
        //     | m[4] m[5] m[6] |
        //     | m[8] m[9] m[10]|
        let r20 = m[8];
        let pitch_rad = (-r20).clamp(-1.0, 1.0).asin();
        let cos_pitch = pitch_rad.cos();

        let (yaw_rad, roll_rad) = if cos_pitch.abs() > 1e-6 {
            let yaw = m[4].atan2(m[0]);
            let roll = m[9].atan2(m[10]);
            (yaw, roll)
        } else {
            // Gimbal lock: pitch ≈ ±90°
            let yaw = (-m[6]).atan2(m[5]);
            (yaw, 0.0)
        };

        let to_deg = |r: f64| r.to_degrees();

        ui.label(egui::RichText::new("Rotation (ZYX Euler angles)").strong());
        egui::Grid::new("fortm_rotation")
            .num_columns(2)
            .spacing([16.0, 4.0])
            .show(ui, |ui| {
                label_row(ui, "Yaw   (Z)", &format!("{:.4}°", to_deg(yaw_rad)));
                label_row(ui, "Pitch (Y)", &format!("{:.4}°", to_deg(pitch_rad)));
                label_row(ui, "Roll  (X)", &format!("{:.4}°", to_deg(roll_rad)));
            });
    }
}

// ---------------------------------------------------------------------------
// PixelData  (7FE0,0010)
// ---------------------------------------------------------------------------
// The actual image rendering is handled directly by `show_detail_dialog` in
// `attribute_editor.rs` (it needs an egui TextureHandle, which cannot be
// threaded through the `&str` value parameter).  This renderer's sole job is
// to appear in the registry so that `has_adapted_renderer()` returns `true`,
// enabling the "Adapted" tab for pixel-data attributes.

struct PixelDataRenderer;

impl AttributeRenderer for PixelDataRenderer {
    fn name(&self) -> &str {
        "Pixel Data"
    }
    fn priority(&self) -> u32 {
        20
    }
    fn matches(&self, _tag: &Tag, keyword: &str, _vr: &str) -> bool {
        keyword == "PixelData"
    }
    fn render(&self, ui: &mut egui::Ui, _value: &str, _multiplicity: u32) {
        // Should not normally be reached — show_detail_dialog intercepts first.
        ui.label(egui::RichText::new("Image rendered in adapted view.").italics());
    }
}

// ---------------------------------------------------------------------------
// Raw renderer – always matches, priority 0 (fallback)
// ---------------------------------------------------------------------------

pub struct RawRenderer;

impl AttributeRenderer for RawRenderer {
    fn name(&self) -> &str {
        "Raw"
    }
    fn priority(&self) -> u32 {
        0
    }
    fn matches(&self, _tag: &Tag, _keyword: &str, _vr: &str) -> bool {
        true
    }

    fn render(&self, ui: &mut egui::Ui, value: &str, _multiplicity: u32) {
        let mut v = value.to_owned();
        ui.add(
            egui::TextEdit::multiline(&mut v)
                .desired_width(f32::INFINITY)
                .font(egui::TextStyle::Monospace),
        );
    }
}
