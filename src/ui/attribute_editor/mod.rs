use dicom_object::DefaultDicomObject;
use egui::{Color32, RichText};

use crate::dicomhelper::dicom_file::{AttrNode, DicomFileState};
use crate::ui::attribute_renderers::RendererRegistry;

mod detail_dialog;
mod helpers;
mod rt_panel;
mod search;
mod tree_view;

use self::detail_dialog::AttributeDetailState;
use self::rt_panel::RtCache;

#[derive(Default)]
pub struct AttributeEditorDialog {
    pub open: bool,
    pub file: Option<DicomFileState>,
    view_tree: Option<Vec<AttrNode>>,
    view_title: Option<String>,
    read_only: bool,
    selected_tag: Option<dicom_core::Tag>,
    status_msg: Option<(String, bool)>,
    search_text: String,
    search_matches: Vec<usize>,
    search_cursor: usize,
    search_scroll_to: Option<f32>,
    rt_cache: RtCache,
    detail_dialog: Option<AttributeDetailState>,
    /// Structures reconstructed from the loaded RTSTRUCT for the ROI 3D preview,
    /// parsed lazily on first use and cleared when the file changes.
    roi_structures: Option<Vec<crate::model::Structure3D>>,
    /// Open ROI 3D preview dialog, if any.
    roi_preview: Option<crate::ui::mpr_viewer::structure_preview::StructurePreview>,
    /// Open MLC viewer dialog for the loaded RT plan, if any. Holds the plan it
    /// was parsed from, so re-opening it only moves the beam selection.
    mlc_preview: Option<Box<crate::ui::mlc_view::MlcView>>,
    renderer_registry: RendererRegistry,
    sel_anchor: Option<(usize, usize)>,
    sel_cursor: Option<(usize, usize)>,
    sel_drag_active: bool,
}

impl AttributeEditorDialog {
    pub fn open_file(&mut self, path: impl AsRef<std::path::Path>) {
        match DicomFileState::load(path) {
            Ok(state) => {
                self.file = Some(state);
                self.view_tree = None;
                self.view_title = None;
                self.read_only = false;
                self.open = true;
                self.selected_tag = None;
                self.status_msg = None;
                self.search_text = String::new();
                self.search_matches.clear();
                self.search_cursor = 0;
                self.search_scroll_to = None;
                self.rt_cache = RtCache::default();
                self.detail_dialog = None;
                self.roi_structures = None;
                self.roi_preview = None;
                self.mlc_preview = None;
            }
            Err(e) => {
                self.status_msg = Some((format!("Failed to open: {e}"), true));
                self.open = true;
            }
        }
    }

    pub fn open_object(&mut self, path: std::path::PathBuf, obj: DefaultDicomObject) {
        let state = DicomFileState::from_object(path, obj);
        self.file = Some(state);
        self.view_tree = None;
        self.view_title = None;
        self.read_only = false;
        self.open = true;
        self.selected_tag = None;
        self.status_msg = None;
        self.search_text = String::new();
        self.search_matches.clear();
        self.search_cursor = 0;
        self.search_scroll_to = None;
        self.rt_cache = RtCache::default();
        self.roi_structures = None;
        self.roi_preview = None;
        self.mlc_preview = None;
    }

    pub fn view_object(&mut self, obj: DefaultDicomObject) {
        self.open_object(std::path::PathBuf::new(), obj);
        self.read_only = true;
    }

    pub fn has_content(&self) -> bool {
        self.file.is_some() || self.view_tree.is_some()
    }

    pub fn show_inline(&mut self, ui: &mut egui::Ui) {
        if let Some((msg, is_err)) = self.status_msg.clone() {
            let color = if is_err {
                Color32::from_rgb(200, 60, 60)
            } else {
                Color32::from_rgb(60, 160, 60)
            };
            let mut clear = false;
            ui.horizontal(|ui| {
                ui.label(RichText::new(&msg).color(color).small());
                if ui.small_button("✕").clicked() {
                    clear = true;
                }
            });
            if clear {
                self.status_msg = None;
            }
            ui.separator();
        }

        if !self.has_content() {
            ui.centered_and_justified(|ui| {
                ui.label(
                    RichText::new("Double-click an instance in the tree to view it here.")
                        .italics()
                        .color(Color32::GRAY),
                );
            });
            return;
        }

        if let Some(c) = crate::ui::text_colors::resolved().attribute_default {
            ui.style_mut().visuals.override_text_color = Some(c);
        }

        if let Some(f) = &self.file {
            ui.label(
                RichText::new(
                    f.path
                        .file_name()
                        .unwrap_or_default()
                        .to_string_lossy()
                        .as_ref(),
                )
                .small()
                .color(Color32::from_gray(160)),
            );
            ui.separator();
        }

        self.show_search_bar(ui);
        if self.has_rt_content() {
            egui::Panel::bottom("rt_summary_inline")
                .resizable(true)
                .min_size(80.0)
                .default_size(220.0)
                .show(ui, |ui| {
                    self.show_rt_panel(ui);
                });
        }
        self.show_tree(ui, ui.available_height());
        self.show_detail_dialog(ui.ctx());
        self.show_roi_preview_dialog(ui.ctx());
        self.show_mlc_preview_dialog(ui.ctx());
    }
}
