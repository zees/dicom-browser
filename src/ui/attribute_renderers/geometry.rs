use dicom_core::Tag;

use super::{AttributeRenderer, label_row};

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

pub(super) struct ImageOrientationPatientRenderer;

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

    fn render(
        &self,
        ui: &mut egui::Ui,
        value: &str,
        _multiplicity: u32,
        _ctx: &super::RenderContext,
    ) {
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

pub(super) struct FrameOfReferenceTransformationMatrixRenderer;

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

    fn render(
        &self,
        ui: &mut egui::Ui,
        value: &str,
        _multiplicity: u32,
        _ctx: &super::RenderContext,
    ) {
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
