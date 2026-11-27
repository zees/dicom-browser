use dicom_object::DefaultDicomObject;
use egui::{Color32, RichText};

use crate::dicomhelper::dicom_file::{AttrNode, DicomFileState};
use crate::dicomhelper::raw_bytes::RawOrigin;
use crate::ui::attribute_renderers::RendererRegistry;

mod detail_dialog;
mod edit;
mod helpers;
mod hex_pane;
mod hex_view;
mod rt_panel;
mod search;
mod tree_view;
#[cfg(test)]
mod tree_view_tests;

use self::detail_dialog::AttributeDetailState;
pub use self::edit::{EditCapability, EditRequest};
pub use self::rt_panel::OpenMlcViewer;
use self::rt_panel::RtCache;

#[derive(Default)]
pub struct AttributeEditorDialog {
    pub open: bool,
    pub file: Option<DicomFileState>,
    view_tree: Option<Vec<AttrNode>>,
    view_title: Option<String>,
    /// The object behind `view_tree`, when there is one: pixel decoding
    /// needs its file meta (transfer syntax).
    view_file: Option<DefaultDicomObject>,
    read_only: bool,
    selected_tag: Option<dicom_core::Tag>,
    status_msg: Option<(String, bool)>,
    search_text: String,
    search_matches: Vec<usize>,
    search_cursor: usize,
    /// Visible tree row (0-based, header excluded) to scroll into view next frame.
    scroll_to_row: Option<usize>,
    rt_cache: RtCache,
    /// Open Attribute Detail dialogs, oldest first.
    detail_dialogs: Vec<AttributeDetailState>,
    /// Last id handed to a detail dialog.
    next_detail_id: u64,
    /// Structures reconstructed from the loaded RTSTRUCT for the ROI 3D preview,
    /// parsed lazily on first use and cleared when the file changes.
    roi_structures: Option<Vec<crate::model::Structure3D>>,
    /// Open ROI 3D preview dialog, if any.
    roi_preview: Option<crate::ui::mpr_viewer::structure_preview::StructurePreview>,
    renderer_registry: RendererRegistry,
    sel_anchor: Option<(usize, usize)>,
    sel_cursor: Option<(usize, usize)>,
    sel_drag_active: bool,
    /// Edit mode and its state (plan-55).
    edit: edit::EditState,
    /// The instance's bytes, below the tree (plan-74).
    hex_pane: hex_pane::HexPaneState,
    /// The tree's scroll offset after the last frame, for the tests.
    #[cfg(test)]
    last_tree_offset: Option<egui::Vec2>,
}

impl AttributeEditorDialog {
    pub fn open_file(&mut self, path: impl AsRef<std::path::Path>) {
        match DicomFileState::load(path) {
            Ok(state) => {
                self.hex_pane.set_file(
                    state.path.clone(),
                    RawOrigin::File,
                    state.obj.meta().transfer_syntax(),
                );
                self.file = Some(state);
                self.edit = edit::EditState::fresh(self.edit.review_before_save);
                self.view_tree = None;
                self.view_title = None;
                self.read_only = false;
                self.open = true;
                self.selected_tag = None;
                self.status_msg = None;
                self.search_text = String::new();
                self.search_matches.clear();
                self.search_cursor = 0;
                self.scroll_to_row = None;
                self.rt_cache = RtCache::default();
                self.detail_dialogs.clear();
                self.roi_structures = None;
                self.roi_preview = None;
            }
            Err(e) => {
                self.status_msg = Some((format!("Failed to open: {e}"), true));
                self.open = true;
            }
        }
    }

    pub fn open_object(&mut self, path: std::path::PathBuf, obj: DefaultDicomObject) {
        // A file opened from disk shows its own bytes; an object held in
        // memory gets them from whoever opened it (`set_raw`), if at all.
        if path.as_os_str().is_empty() {
            self.hex_pane.clear();
        } else {
            self.hex_pane
                .set_file(path.clone(), RawOrigin::File, obj.meta().transfer_syntax());
        }
        for d in &mut self.detail_dialogs {
            d.hex = Default::default();
        }
        let state = DicomFileState::from_object(path, obj);
        self.file = Some(state);
        // Whoever opened this decides afterwards whether it may be edited.
        self.edit = edit::EditState::fresh(self.edit.review_before_save);
        self.view_tree = None;
        self.view_title = None;
        self.read_only = false;
        self.open = true;
        self.selected_tag = None;
        self.status_msg = None;
        self.search_text = String::new();
        self.search_matches.clear();
        self.search_cursor = 0;
        self.scroll_to_row = None;
        self.rt_cache = RtCache::default();
        self.roi_structures = None;
        self.roi_preview = None;
    }

    pub fn view_object(&mut self, obj: DefaultDicomObject) {
        self.open_object(std::path::PathBuf::new(), obj);
        self.read_only = true;
    }

    /// Shows a bare dataset (no file meta) read-only, e.g. a captured DIMSE
    /// command set (plan-65). `title` replaces the file name line.
    pub fn view_dataset(&mut self, title: String, obj: &dicom_object::InMemDicomObject) {
        *self = Self {
            renderer_registry: std::mem::take(&mut self.renderer_registry),
            ..Default::default()
        };
        self.view_tree = Some(crate::dicomhelper::dicom_file::build_tree(obj));
        self.view_title = Some(title);
        self.read_only = true;
        self.open = true;
    }

    /// Like [`Self::view_dataset`], for a dataset that has a file meta group
    /// (shown without it): *Pixel Data* can then be rendered.
    pub fn view_file_object(&mut self, title: String, obj: DefaultDicomObject) {
        self.view_dataset(title, &obj);
        self.view_file = Some(obj);
    }

    pub fn has_content(&self) -> bool {
        self.file.is_some() || self.view_tree.is_some()
    }

    /// Returns [`OpenMlcViewer`] when the user double-clicked a beam row of an
    /// RT Plan's Beam Overview: the editor has no tabs of its own, so opening
    /// the MLC viewer is the caller's job.
    pub fn show_inline(&mut self, ui: &mut egui::Ui) -> Option<OpenMlcViewer> {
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
            return None;
        }

        if let Some(c) = crate::ui::text_colors::resolved().attribute_default {
            ui.style_mut().visuals.override_text_color = Some(c);
        }

        // One header row: search, Edit / Hex, edit actions, file name.
        self.show_search_bar(ui);
        if self.edit_panel_open() {
            egui::Panel::right("attr_edit_panel")
                .resizable(true)
                .min_size(260.0)
                .default_size(360.0)
                .show(ui, |ui| {
                    egui::ScrollArea::vertical()
                        .id_salt("attr_edit_panel_scroll")
                        .show(ui, |ui| self.show_edit_panel(ui));
                });
        }

        // The hex pane is the bottom-most panel: added first, it is outermost.
        self.show_hex_pane(ui);
        let mut open_mlc = None;
        // The Beam / ROI Overview gives way to the hex pane: both below the
        // tree would leave it too little room.
        if !self.hex_pane_visible() && self.has_rt_content() {
            egui::Panel::bottom("rt_summary_inline")
                .resizable(true)
                .min_size(80.0)
                .default_size(220.0)
                .show(ui, |ui| {
                    open_mlc = self.show_rt_panel(ui);
                });
        }
        self.show_tree(ui, ui.available_height());
        if self.hex_pane_needs_sync() {
            ui.ctx().request_repaint();
        }
        self.show_detail_dialogs(ui.ctx());
        self.show_roi_preview_dialog(ui.ctx());
        self.show_save_review(ui.ctx());
        self.show_edit_dialogs(ui.ctx());
        open_mlc
    }

    /// The file name (or view title), right-aligned at the end of the search
    /// row and truncated when space is short. Nothing for viewers without one.
    fn show_source_name(&self, ui: &mut egui::Ui) {
        let (text, hover) = if let Some(f) = &self.file {
            (
                f.path
                    .file_name()
                    .unwrap_or_default()
                    .to_string_lossy()
                    .into_owned(),
                f.path.display().to_string(),
            )
        } else if let Some(title) = &self.view_title {
            (title.clone(), title.clone())
        } else {
            return;
        };
        if text.is_empty() {
            return;
        }
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            ui.add(
                egui::Label::new(RichText::new(text).small().color(Color32::from_gray(160)))
                    .truncate(),
            )
            .on_hover_text(hover);
        });
    }
}
