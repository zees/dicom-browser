use egui::{Color32, Context, RichText, Window};
use crate::backend::{Instance, Series, Patient, Study};

pub struct ViewerDialog {
    pub open: bool,
    pub patient_name: String,
    pub study_description: String,
    pub series_description: String,
    pub modality: String,
    pub instance_number: String,
    pub sop_instance_uid: String,
    pub sop_class_uid: String,
    // Simulated window/level
    pub window_center: f32,
    pub window_width: f32,
    // Simulated current slice within series
    pub current_slice: usize,
    pub total_slices: usize,
}

impl Default for ViewerDialog {
    fn default() -> Self {
        Self {
            open: false,
            patient_name: String::new(),
            study_description: String::new(),
            series_description: String::new(),
            modality: String::new(),
            instance_number: String::new(),
            sop_instance_uid: String::new(),
            sop_class_uid: String::new(),
            window_center: 40.0,
            window_width: 400.0,
            current_slice: 1,
            total_slices: 1,
        }
    }
}

impl ViewerDialog {
    pub fn open_for(
        &mut self,
        patient: &Patient,
        study: &Study,
        series: &Series,
        instance: &Instance,
    ) {
        self.open = true;
        self.patient_name = patient.patient_name.clone();
        self.study_description = study.study_description.clone();
        self.series_description = series.series_description.clone();
        self.modality = series.modality.clone();
        self.instance_number = instance.instance_number.clone();
        self.sop_instance_uid = instance.sop_instance_uid.clone();
        self.sop_class_uid = instance.sop_class_uid.clone();
        self.current_slice = instance.instance_number.parse().unwrap_or(1);
        self.total_slices = series.instances.len();
        // Default window/level from instance attributes if present
        self.window_center = instance.attributes.iter()
            .find(|a| a.tag == "(0028,1050)")
            .and_then(|a| a.value.parse().ok())
            .unwrap_or(40.0);
        self.window_width = instance.attributes.iter()
            .find(|a| a.tag == "(0028,1051)")
            .and_then(|a| a.value.parse().ok())
            .unwrap_or(400.0);
    }

    pub fn show(&mut self, ctx: &Context) {
        if !self.open {
            return;
        }

        let mut open = self.open;
        Window::new("DICOM Viewer")
            .open(&mut open)
            .resizable(true)
            .default_size([640.0, 560.0])
            .min_size([480.0, 400.0])
            .show(ctx, |ui| {
                // Top info bar
                ui.horizontal(|ui| {
                    ui.label(RichText::new(&self.patient_name).strong());
                    ui.separator();
                    ui.label(&self.study_description);
                    ui.separator();
                    ui.label(RichText::new(&self.modality).color(Color32::from_rgb(0x18, 0x5f, 0xa5)).strong());
                    ui.label(&self.series_description);
                });
                ui.separator();

                // Fake image area
                let available = ui.available_size();
                let image_height = (available.y - 140.0).max(200.0);
                let image_width = available.x;

                let (rect, _resp) = ui.allocate_exact_size(
                    egui::vec2(image_width, image_height),
                    egui::Sense::hover(),
                );

                // Draw placeholder "image"
                ui.painter().rect_filled(rect, 4.0, Color32::from_gray(10));

                // Simulated grayscale gradient representing CT slice
                let steps = 32_usize;
                for i in 0..steps {
                    let x = rect.left() + (i as f32 / steps as f32) * rect.width();
                    let w = rect.width() / steps as f32;
                    let gray = map_gray(i as f32 / steps as f32, self.window_center, self.window_width);
                    ui.painter().rect_filled(
                        egui::Rect::from_min_size(
                            egui::pos2(x, rect.top()),
                            egui::vec2(w, rect.height()),
                        ),
                        0.0,
                        Color32::from_gray(gray),
                    );
                }

                // Overlay text on image
                let overlay_font = egui::FontId::monospace(12.0);
                let overlay_color = Color32::from_rgb(255, 230, 50);
                ui.painter().text(
                    rect.left_top() + egui::vec2(8.0, 8.0),
                    egui::Align2::LEFT_TOP,
                    format!("WC: {:.0}  WW: {:.0}", self.window_center, self.window_width),
                    overlay_font.clone(),
                    overlay_color,
                );
                ui.painter().text(
                    rect.right_top() + egui::vec2(-8.0, 8.0),
                    egui::Align2::RIGHT_TOP,
                    format!("{} / {}", self.current_slice, self.total_slices),
                    overlay_font.clone(),
                    overlay_color,
                );
                ui.painter().text(
                    rect.left_bottom() + egui::vec2(8.0, -8.0),
                    egui::Align2::LEFT_BOTTOM,
                    &self.patient_name,
                    overlay_font.clone(),
                    overlay_color,
                );
                ui.painter().text(
                    rect.right_bottom() + egui::vec2(-8.0, -8.0),
                    egui::Align2::RIGHT_BOTTOM,
                    format!("Inst #{}", self.instance_number),
                    overlay_font,
                    overlay_color,
                );

                // Placeholder watermark
                ui.painter().text(
                    rect.center(),
                    egui::Align2::CENTER_CENTER,
                    "[ DICOM Viewer Placeholder ]\nKein Pixel-Daten im Dummy-Backend",
                    egui::FontId::proportional(18.0),
                    Color32::from_rgba_unmultiplied(180, 180, 180, 80),
                );

                ui.add_space(8.0);

                // Controls
                ui.separator();
                ui.horizontal(|ui| {
                    ui.label("Slice:");
                    if ui.button("◀").clicked() && self.current_slice > 1 {
                        self.current_slice -= 1;
                    }
                    ui.add(
                        egui::Slider::new(&mut self.current_slice, 1..=self.total_slices.max(1))
                            .show_value(true),
                    );
                    if ui.button("▶").clicked() && self.current_slice < self.total_slices {
                        self.current_slice += 1;
                    }
                });

                ui.horizontal(|ui| {
                    ui.label("Window Center:");
                    ui.add(egui::Slider::new(&mut self.window_center, -1000.0..=3000.0).show_value(true));
                });
                ui.horizontal(|ui| {
                    ui.label("Window Width: ");
                    ui.add(egui::Slider::new(&mut self.window_width, 1.0..=4000.0).show_value(true));
                });

                ui.separator();
                ui.label(
                    RichText::new(format!("SOP Instance UID: {}", self.sop_instance_uid))
                        .monospace()
                        .small()
                        .color(Color32::GRAY),
                );
            });

        self.open = open;
    }
}

/// Maps a 0..1 gradient value through the window/level transform to 0..255 gray.
fn map_gray(t: f32, wc: f32, ww: f32) -> u8 {
    // Normalize HU-style: value range is [-ww/2+wc .. ww/2+wc]
    let lo = wc - ww / 2.0;
    let hi = wc + ww / 2.0;
    // t represents an imaginary HU value scaled from -1000 to 3000
    let hu = -1000.0 + t * 4000.0;
    let norm = ((hu - lo) / (hi - lo)).clamp(0.0, 1.0);
    (norm * 255.0) as u8
}
