//! FHIR resource viewer tab — shows a single FHIR resource (currently an
//! `ImagingStudy`) fetched from the server, as a short formatted header plus the
//! full pretty-printed JSON. Loaded asynchronously; see `TabContent::FhirResource`.

use egui::{Color32, Label, RichText, ScrollArea, Ui};
use serde_json::Value;

use crate::backend::fhir::updates::imaging_study_uid;

#[derive(Default)]
pub struct FhirResourceView {
    resource: Option<Value>,
    /// Pretty-printed JSON of `resource`, cached so it isn't re-serialized each frame.
    pretty: String,
    error: Option<String>,
}

impl FhirResourceView {
    pub fn set_resource(&mut self, resource: Value) {
        self.pretty =
            serde_json::to_string_pretty(&resource).unwrap_or_else(|_| resource.to_string());
        self.resource = Some(resource);
        self.error = None;
    }

    pub fn set_error(&mut self, msg: String) {
        self.error = Some(msg);
        self.resource = None;
        self.pretty.clear();
    }

    /// A short tab label derived from the resource, if available.
    pub fn tab_label(&self) -> Option<String> {
        let res = self.resource.as_ref()?;
        let id = res.get("id").and_then(Value::as_str).unwrap_or("");
        if id.is_empty() {
            Some("ImagingStudy".to_owned())
        } else {
            Some(format!("ImagingStudy {id}"))
        }
    }

    pub fn show(&mut self, ui: &mut Ui) {
        if let Some(err) = &self.error {
            ui.add_space(8.0);
            ui.label(
                RichText::new(err.as_str())
                    .color(Color32::from_rgb(200, 80, 80))
                    .italics(),
            );
            return;
        }
        let Some(resource) = self.resource.as_ref() else {
            ui.label("No resource loaded.");
            return;
        };

        // -- Formatted header ------------------------------------------------
        let resource_type = resource
            .get("resourceType")
            .and_then(Value::as_str)
            .unwrap_or("Resource");
        let id = resource.get("id").and_then(Value::as_str).unwrap_or("");
        ui.horizontal(|ui| {
            ui.heading(resource_type);
            if !id.is_empty() {
                ui.label(RichText::new(id).color(Color32::GRAY));
            }
        });
        if let Some(uid) = imaging_study_uid(resource) {
            ui.label(format!("Study Instance UID: {uid}"));
        }
        if let Some(desc) = resource
            .get("description")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
        {
            ui.label(format!("Description: {desc}"));
        }
        if let Some(started) = resource.get("started").and_then(Value::as_str) {
            ui.label(format!("Started: {started}"));
        }
        let series = resource
            .get("numberOfSeries")
            .and_then(Value::as_u64)
            .or_else(|| {
                resource
                    .get("series")
                    .and_then(Value::as_array)
                    .map(|a| a.len() as u64)
            });
        if let Some(n) = series {
            let inst = resource.get("numberOfInstances").and_then(Value::as_u64);
            ui.label(match inst {
                Some(i) => format!("Series: {n} — Instances: {i}"),
                None => format!("Series: {n}"),
            });
        }

        ui.add_space(6.0);
        ui.separator();
        ui.add_space(4.0);
        ui.label(RichText::new("Raw resource (FHIR JSON)").strong());
        ui.add_space(2.0);

        // -- Raw JSON (selectable / copyable, scrolls both axes) -------------
        ScrollArea::both()
            .id_salt("fhir_resource_json")
            .auto_shrink([false, false])
            .show(ui, |ui| {
                ui.add(
                    Label::new(RichText::new(&self.pretty).monospace())
                        .selectable(true)
                        .wrap_mode(egui::TextWrapMode::Extend),
                );
            });
    }
}
