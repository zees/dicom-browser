use dicom_core::Tag;

use super::{AttributeRenderer, label_row};

// ---------------------------------------------------------------------------
// DT – DateTime  (VR = "DT")
// ---------------------------------------------------------------------------
// Format: YYYYMMDDHHMMSS.FFFFFF&ZZZZ   (right-truncated; all after YYYY optional)
// Timezone: trailing +HHMM or -HHMM

pub(super) struct DtRenderer;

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

    fn render(
        &self,
        ui: &mut egui::Ui,
        value: &str,
        _multiplicity: u32,
        _ctx: &super::RenderContext,
    ) {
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

pub(super) struct DaRenderer;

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

    fn render(
        &self,
        ui: &mut egui::Ui,
        value: &str,
        _multiplicity: u32,
        _ctx: &super::RenderContext,
    ) {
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

pub(super) struct TmRenderer;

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

    fn render(
        &self,
        ui: &mut egui::Ui,
        value: &str,
        _multiplicity: u32,
        _ctx: &super::RenderContext,
    ) {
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
