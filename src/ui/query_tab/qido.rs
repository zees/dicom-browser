//! The DICOMweb strip of the query tab (plan-83 phase 4): the web-only
//! options, and the QIDO-RS request the identifier becomes, editable as text.
//!
//! While the text is unedited it follows the key editor. Once edited it is
//! sent as typed and the key editor no longer drives it ("detached") until
//! the user resets it: DICOMweb's equivalent of a malformed identifier.

use dicom_object::InMemDicomObject;
use egui::RichText;

use super::{ERROR_COLOR, MUTED, WARNING_COLOR};
use crate::dicomhelper::qr_keys::{InfoModel, QidoOptions, QidoQuery, QrLevel, qido_query};

#[derive(Default)]
pub(super) struct QidoState {
    pub(super) options: QidoOptions,
    /// Values kept while their checkbox is off.
    limit: u32,
    offset: u32,
    /// The request as the user typed it; `None` follows the editor.
    pub(super) override_text: Option<String>,
}

impl QidoState {
    pub(super) fn new() -> Self {
        Self {
            limit: 100,
            ..Self::default()
        }
    }

    /// The editor's identifier as a QIDO-RS request.
    pub(super) fn translate(
        &self,
        model: InfoModel,
        level: QrLevel,
        identifier: &InMemDicomObject,
    ) -> Result<QidoQuery, String> {
        qido_query(model, level, identifier, &self.options)
    }

    /// What a run sends: the typed text, or the translation.
    pub(super) fn target(&self, translated: &Result<QidoQuery, String>) -> Option<String> {
        match &self.override_text {
            Some(text) => Some(text.trim().to_owned()).filter(|t| !t.is_empty()),
            None => translated.as_ref().ok().map(QidoQuery::target),
        }
    }

    pub(super) fn detached(&self) -> bool {
        self.override_text.is_some()
    }
}

pub(super) fn show(
    ui: &mut egui::Ui,
    state: &mut QidoState,
    translated: &Result<QidoQuery, String>,
    id: egui::Id,
) {
    ui.horizontal_wrapped(|ui| {
        ui.label(RichText::new("QIDO-RS").strong()).on_hover_text(
            "This connection is DICOMweb: the identifier is sent as a QIDO-RS query",
        );
        let opts = &mut state.options;
        let mut limit_on = opts.limit.is_some();
        if ui.checkbox(&mut limit_on, "limit").changed() && !limit_on {
            opts.limit = None;
        }
        if limit_on {
            ui.add(egui::DragValue::new(&mut state.limit).range(1..=1_000_000));
            opts.limit = Some(state.limit);
        }
        let mut offset_on = opts.offset.is_some();
        if ui.checkbox(&mut offset_on, "offset").changed() && !offset_on {
            opts.offset = None;
        }
        if offset_on {
            ui.add(egui::DragValue::new(&mut state.offset).range(0..=u32::MAX));
            opts.offset = Some(state.offset);
        }
        ui.checkbox(&mut opts.fuzzy, "fuzzymatching")
            .on_hover_text("Ask the server to match person names fuzzily; it may ignore this");
        ui.checkbox(&mut opts.include_all, "includefield=all")
            .on_hover_text("Return every attribute the server has, not only the requested keys");
    });

    let mut text = match &state.override_text {
        Some(t) => t.clone(),
        None => translated
            .as_ref()
            .map(QidoQuery::target)
            .unwrap_or_default(),
    };
    ui.horizontal(|ui| {
        ui.label("GET");
        let edit = egui::TextEdit::singleline(&mut text)
            .id(id.with("qido_target"))
            .code_editor()
            .desired_width(ui.available_width() - 70.0)
            .hint_text("studies?PatientName=…");
        if ui.add(edit).changed() {
            state.override_text = Some(text.clone());
        }
        if state.detached()
            && ui
                .button("Reset")
                .on_hover_text("Follow the key editor again")
                .clicked()
        {
            state.override_text = None;
        }
    });
    if state.detached() {
        ui.label(
            RichText::new(
                "Edited by hand: sent as typed. The key editor no longer changes it \
                 and the results are not compared with it.",
            )
            .color(WARNING_COLOR),
        );
    } else {
        match translated {
            Ok(q) => {
                for note in &q.notes {
                    ui.label(RichText::new(format!("ℹ {note}")).color(MUTED));
                }
            }
            Err(e) => {
                ui.label(RichText::new(format!("⚠ {e}")).color(ERROR_COLOR));
            }
        }
    }
}
