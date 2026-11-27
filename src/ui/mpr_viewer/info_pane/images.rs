//! The Images pane (plan-52): which image set fills the background behind the
//! fixed overlays. KOS tabs list the KOS's other image sets; RT bundle tabs
//! list the image sets registered to the bundle's CT in the Patient Overview's
//! registration tree. The sidebar's compact selector is the same drop-down.

use egui::{RichText, Ui};

use super::super::image_sets::{BaseSetState, BundleImageSetsStatus};
use super::super::types::PaneDirtyFlags;
use super::{MprViewer, TEXT_MUTED, TEXT_SECONDARY};

/// The pane is offered on any tab with alternates, and on every bundle tab so
/// it can say why there are none.
pub(super) fn images_pane_visible(viewer: &MprViewer) -> bool {
    !viewer.bases.sets.is_empty() || viewer.bases.bundle.is_some()
}

pub(super) fn render_images(
    viewer: &mut MprViewer,
    ui: &mut Ui,
    _vol_dims: Option<(usize, usize, usize)>,
    _geom: &crate::model::VolumeGeometry,
    _dirty: &mut PaneDirtyFlags,
) {
    if viewer.bases.sets.is_empty() {
        let msg = match viewer.bases.bundle.map(|b| b.status) {
            Some(BundleImageSetsStatus::NoOverview) => {
                "Open the Patient Overview to list the image sets registered to this one."
            }
            Some(BundleImageSetsStatus::Scanning) => "Reading the patient's registrations…",
            _ => "No registrations for this image set.",
        };
        ui.label(RichText::new(msg).small().italics().color(TEXT_MUTED));
        return;
    }

    show_base_image_selector(viewer, ui, "pane");
    ui.add_space(6.0);

    let Some(set) = viewer.displayed_base() else {
        ui.label(
            RichText::new("Native image set — the one the structures and dose belong to.")
                .small()
                .color(TEXT_SECONDARY),
        );
        return;
    };
    egui::Grid::new("mpr_images_details")
        .num_columns(2)
        .spacing([8.0, 2.0])
        .show(ui, |ui| {
            for (key, value) in &set.details {
                ui.label(RichText::new(key).small().color(TEXT_MUTED));
                ui.label(RichText::new(value).small().color(TEXT_SECONDARY));
                ui.end_row();
            }
        });
}

/// Drop-down to swap the background image set. Overlays stay fixed; only the
/// underlying images (and W/L) change. Sets that cannot be placed are shown
/// disabled with the reason; a set that is loading or failed says so.
pub(super) fn show_base_image_selector(viewer: &mut MprViewer, ui: &mut Ui, id_salt: &str) {
    let native_label = {
        let modality = viewer
            .volume
            .as_ref()
            .and_then(|v| v.modality.clone())
            .unwrap_or_else(|| "image".to_owned());
        format!("Native — {modality}")
    };
    let selected_text = viewer
        .displayed_base()
        .map(|b| b.label.clone())
        .unwrap_or_else(|| native_label.clone());

    let mut new_sel: Option<usize> = None;
    // `width()` is a *minimum*: without a truncating wrap mode a long label
    // grows the box past the sidebar, and — because egui's region expands to
    // include it — inflates `available_width()` for every widget placed below.
    egui::ComboBox::from_id_salt(("mpr_base_image", id_salt))
        .selected_text(selected_text)
        .width(ui.available_width())
        .truncate()
        .show_ui(ui, |ui| {
            if ui
                .selectable_label(viewer.bases.selected == 0, &native_label)
                .clicked()
            {
                new_sel = Some(0);
            }
            for (i, base) in viewer.bases.sets.iter().enumerate() {
                let idx = i + 1;
                let indent = "    ".repeat(base.depth);
                let marker = match &base.state {
                    BaseSetState::Loading => "  ⏳",
                    BaseSetState::Failed(_) => "  ⚠",
                    _ => "",
                };
                let text = format!("{indent}{}{marker}", base.label);
                if let Some(why) = &base.unplaceable {
                    ui.add_enabled(false, egui::Button::selectable(false, text))
                        .on_disabled_hover_text(why);
                    continue;
                }
                let resp = ui.selectable_label(viewer.bases.selected == idx, text);
                let resp = match &base.state {
                    BaseSetState::Failed(e) => resp.on_hover_text(format!("Loading failed: {e}")),
                    BaseSetState::Loading => resp.on_hover_text("Loading…"),
                    _ => resp,
                };
                if resp.clicked() {
                    new_sel = Some(idx);
                }
            }
        });

    if let Some(uid) = viewer.base_select_pending() {
        let label = viewer
            .bases
            .sets
            .iter()
            .find(|b| b.series_uid == uid)
            .map(|b| b.label.clone())
            .unwrap_or_default();
        ui.horizontal(|ui| {
            ui.spinner();
            ui.label(
                RichText::new(format!("Loading {label}…"))
                    .small()
                    .color(TEXT_MUTED),
            );
        });
    }

    if let Some(idx) = new_sel {
        viewer.select_base(idx);
    }
}
