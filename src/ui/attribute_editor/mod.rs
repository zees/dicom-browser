use egui::{Color32, Context, RichText, Window};
use dicom_object::{DefaultDicomObject, InMemDicomObject};

use crate::dicomhelper::dicom_file::{AttrNode, DicomFileState, build_tree};
use crate::ui::attribute_renderers::RendererRegistry;

mod detail_dialog;
mod edit_state;
mod helpers;
mod rt_panel;
mod search;
mod tree_view;

use self::detail_dialog::AttributeDetailState;
use self::edit_state::{EditState, PendingOp, PRIMITIVE_VRS};
use self::rt_panel::RtCache;

#[derive(Default)]
pub struct AttributeEditorDialog {
    pub open: bool,
    pub file: Option<DicomFileState>,
    view_tree: Option<Vec<AttrNode>>,
    view_title: Option<String>,
    read_only: bool,
    selected_tag: Option<dicom_core::Tag>,
    editing: Option<EditState>,
    adding: bool,
    #[allow(dead_code)]
    confirm_close: bool,
    status_msg: Option<(String, bool)>,
    search_text: String,
    search_matches: Vec<usize>,
    search_cursor: usize,
    search_scroll_to: Option<f32>,
    rt_cache: RtCache,
    detail_dialog: Option<AttributeDetailState>,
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
                self.editing = None;
                self.adding = false;
                self.status_msg = None;
                self.search_text = String::new();
                self.search_matches.clear();
                self.search_cursor = 0;
                self.search_scroll_to = None;
                self.rt_cache = RtCache::default();
                self.detail_dialog = None;
            }
            Err(e) => {
                self.status_msg = Some((format!("Failed to open: {e}"), true));
                self.open = true;
            }
        }
    }

    pub(self) fn set_status(&mut self, msg: impl Into<String>, is_error: bool) {
        self.status_msg = Some((msg.into(), is_error));
    }

    #[allow(dead_code)]
    pub fn view_file(&mut self, path: impl AsRef<std::path::Path>) {
        self.open_file(path);
        self.read_only = true;
        self.editing = None;
        self.adding = false;
    }

    pub fn open_object(&mut self, path: std::path::PathBuf, obj: DefaultDicomObject) {
        let state = DicomFileState::from_object(path, obj);
        self.file = Some(state);
        self.view_tree = None;
        self.view_title = None;
        self.read_only = false;
        self.open = true;
        self.selected_tag = None;
        self.editing = None;
        self.adding = false;
        self.status_msg = None;
        self.search_text = String::new();
        self.search_matches.clear();
        self.search_cursor = 0;
        self.search_scroll_to = None;
        self.rt_cache = RtCache::default();
    }

    pub fn view_object(&mut self, obj: DefaultDicomObject) {
        self.open_object(std::path::PathBuf::new(), obj);
        self.read_only = true;
        self.editing = None;
        self.adding = false;
    }

    #[allow(dead_code)]
    pub fn view_dataset(&mut self, obj: InMemDicomObject) {
        self.view_tree = Some(build_tree(&obj));
        self.file = None;
        self.view_title = None;
        self.read_only = true;
        self.open = true;
        self.selected_tag = None;
        self.editing = None;
        self.adding = false;
        self.status_msg = None;
        self.search_text = String::new();
        self.search_matches.clear();
        self.search_cursor = 0;
        self.search_scroll_to = None;
        self.rt_cache = RtCache::default();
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
                .show_inside(ui, |ui| {
                    self.show_rt_panel(ui);
                });
        }
        self.show_tree(ui, ui.available_height());
        self.show_detail_dialog(ui.ctx());
    }

    #[allow(dead_code)]
    pub fn show(&mut self, ctx: &Context) {
        if !self.open {
            return;
        }

        let title = if self.read_only {
            self.view_title
                .clone()
                .unwrap_or_else(|| "DICOM Attribute Viewer".to_owned())
        } else if let Some(f) = &self.file {
            let dirty = if f.dirty { " *" } else { "" };
            format!(
                "DICOM Attribute Editor – {}{}",
                f.path.file_name().unwrap_or_default().to_string_lossy(),
                dirty
            )
        } else {
            "DICOM Attribute Editor".to_owned()
        };

        let viewport_id = egui::ViewportId::from_hash_of("attribute_editor");
        let viewport_builder = egui::ViewportBuilder::default()
            .with_title(&title)
            .with_inner_size([900.0, 650.0])
            .with_min_inner_size([600.0, 400.0]);

        ctx.show_viewport_immediate(viewport_id, viewport_builder, |ctx, _class| {
            let os_close = ctx.input(|i| i.viewport().close_requested());

            if self.confirm_close {
                if os_close {
                    ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
                }
                let mut still_open = true;
                Window::new("Unsaved Changes")
                    .collapsible(false)
                    .resizable(false)
                    .anchor(egui::Align2::CENTER_CENTER, [0.0, 0.0])
                    .open(&mut still_open)
                    .show(ctx, |ui| {
                        ui.label("There are unsaved changes. Close anyway?");
                        ui.add_space(8.0);
                        ui.horizontal(|ui| {
                            if ui.button("Close without saving").clicked() {
                                self.open = false;
                                self.confirm_close = false;
                                self.file = None;
                                self.view_tree = None;
                                self.read_only = false;
                                ctx.send_viewport_cmd(egui::ViewportCommand::Close);
                            }
                            if ui.button("Cancel").clicked() {
                                self.confirm_close = false;
                            }
                        });
                    });
                if !still_open {
                    self.confirm_close = false;
                }
                return;
            }

            if os_close {
                if self.file.as_ref().map(|f| f.dirty).unwrap_or(false) {
                    ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
                    self.confirm_close = true;
                } else {
                    self.open = false;
                    self.file = None;
                    self.view_tree = None;
                    self.read_only = false;
                }
                return;
            }

            let mut close_requested = false;
            let mut pending: Option<PendingOp> = None;

            #[allow(deprecated)]
            egui::CentralPanel::default().show(ctx, |ui| {
                egui::MenuBar::new().ui(ui, |ui| {
                    ui.menu_button("File", |ui| {
                        if !self.read_only {
                            let has_file = self.file.is_some();
                            if ui
                                .add_enabled(has_file, egui::Button::new("Save"))
                                .clicked()
                            {
                                pending = Some(PendingOp::Save);
                                ui.close();
                            }
                            if ui
                                .add_enabled(has_file, egui::Button::new("Save As…"))
                                .clicked()
                            {
                                pending = Some(PendingOp::SaveAs);
                                ui.close();
                            }
                            ui.separator();
                        }
                        if ui.button("Close").clicked() {
                            close_requested = true;
                            ui.close();
                        }
                    });
                });

                ui.separator();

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

                let has_content = self.file.is_some() || self.view_tree.is_some();
                if !has_content {
                    ui.centered_and_justified(|ui| {
                        ui.label(
                            RichText::new("No file loaded.")
                                .italics()
                                .color(Color32::GRAY),
                        );
                    });
                    return;
                }

                if !self.read_only {
                    ui.horizontal(|ui| {
                        if ui.button("➕ Add Attribute").clicked() {
                            self.adding = true;
                            self.editing = Some(EditState {
                                tag_str: "(0010,0010)".to_owned(),
                                vr_idx: PRIMITIVE_VRS
                                    .iter()
                                    .position(|&v| v == "LO")
                                    .unwrap_or(0),
                                value_str: String::new(),
                                error: None,
                            });
                        }
                        let can_delete = self.selected_tag.is_some();
                        if ui
                            .add_enabled(can_delete, egui::Button::new("🗑 Delete Selected"))
                            .clicked()
                        {
                            if let Some(tag) = self.selected_tag {
                                pending = Some(PendingOp::Delete(tag));
                            }
                        }
                    });
                    ui.separator();
                } else {
                    ui.label(
                        RichText::new("Read-only — opened from browser")
                            .small()
                            .color(Color32::GRAY),
                    );
                    ui.separator();
                }

                self.show_search_bar(ui);

                if self.editing.is_some() {
                    egui::Panel::right("attr_edit_panel")
                        .resizable(false)
                        .exact_size(320.0)
                        .show_inside(ui, |ui| {
                            if let Some(op) = self.show_edit_panel(ui) {
                                pending = Some(op);
                            }
                        });
                }

                if self.has_rt_content() {
                    egui::Panel::bottom("rt_summary_panel")
                        .resizable(true)
                        .min_height(80.0)
                        .default_height(220.0)
                        .show_inside(ui, |ui| {
                            self.show_rt_panel(ui);
                        });
                }
                self.show_tree(ui, ui.available_height());
            });

            self.show_detail_dialog(ctx);

            if let Some(op) = pending {
                match op {
                    PendingOp::Delete(tag) => {
                        if let Some(f) = &mut self.file {
                            f.delete_attribute(tag);
                            self.selected_tag = None;
                            self.editing = None;
                            self.set_status("Attribute deleted.", false);
                        }
                    }
                    PendingOp::Save => {
                        if let Some(f) = &mut self.file {
                            match f.save() {
                                Ok(()) => self.set_status("Saved.", false),
                                Err(e) => self.set_status(format!("Save failed: {e}"), true),
                            }
                        }
                    }
                    PendingOp::SaveAs => {
                        if let Some(path) = rfd::FileDialog::new()
                            .set_title("Save As")
                            .add_filter("DICOM", &["dcm", "DCM", "dicom"])
                            .add_filter("All files", &["*"])
                            .save_file()
                        {
                            if let Some(f) = &mut self.file {
                                match f.save_as(&path) {
                                    Ok(()) => self.set_status(
                                        format!("Saved to {}", path.display()),
                                        false,
                                    ),
                                    Err(e) => {
                                        self.set_status(format!("Save failed: {e}"), true)
                                    }
                                }
                            }
                        }
                    }
                }
            }

            if close_requested {
                if self.file.as_ref().map(|f| f.dirty).unwrap_or(false) {
                    self.confirm_close = true;
                } else {
                    self.open = false;
                    self.file = None;
                    self.view_tree = None;
                    self.read_only = false;
                    ctx.send_viewport_cmd(egui::ViewportCommand::Close);
                }
            }
        });
    }
}
