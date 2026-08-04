use super::AttributeEditorDialog;
use super::helpers::prim_val;
use crate::dicomhelper::dicom_file::{AttrNode, NodeValue};
use crate::ui::mpr_viewer::structure_preview::StructurePreview;
use egui::{Color32, RichText};
use egui_extras::{Column, TableBuilder};

#[derive(Default)]
pub(super) enum RtCache {
    #[default]
    NotComputed,
    NotRt,
    RtStruct(Vec<RoiRow>),
    RtPlan(Vec<BeamRow>),
}

#[derive(Default)]
pub(super) struct RoiRow {
    pub(super) roi_number: u32,
    pub(super) name: String,
    pub(super) volume: String,
    pub(super) gen_algo: String,
    pub(super) color: String,
    /// "Axial"/"Tilted"/"None" from the ROI's SourcePixelPlanesCharacteristicsSequence.
    pub(super) pixel_planes: String,
    pub(super) num_contours: usize,
    pub(super) geom_types: String,
    pub(super) interpreted_type: String,
    pub(super) segment_cat: String,
    pub(super) roi_id_code: String,
    pub(super) therapeutic_role_cat: String,
    pub(super) therapeutic_role_type: String,
}

#[derive(Default)]
pub(super) struct BeamRow {
    pub(super) beam_number: String,
    pub(super) beam_name: String,
    pub(super) treatment_delivery_type: String,
    pub(super) machine_name: String,
    pub(super) beam_type: String,
    pub(super) gantry_start: String,
    pub(super) gantry_stop: String,
    pub(super) patient_support_angle: String,
    pub(super) isocenter: String,
}

impl AttributeEditorDialog {
    pub(super) fn has_rt_content(&mut self) -> bool {
        if matches!(self.rt_cache, RtCache::NotComputed) {
            self.rt_cache = self.build_rt_cache();
        }
        !matches!(self.rt_cache, RtCache::NotRt | RtCache::NotComputed)
    }

    fn build_rt_cache(&self) -> RtCache {
        let tree: &[AttrNode] = if let Some(ref f) = self.file {
            &f.tree
        } else if let Some(ref vt) = self.view_tree {
            vt
        } else {
            return RtCache::NotRt;
        };
        let sop_class = prim_val(tree, 0x0008, 0x0016).unwrap_or_default();
        let modality = prim_val(tree, 0x0008, 0x0060).unwrap_or_default();
        let is_rtstruct = sop_class.starts_with("1.2.840.10008.5.1.2.3.2")
            || modality.eq_ignore_ascii_case("RTSTRUCT");
        let is_rtplan = sop_class.starts_with("1.2.840.10008.5.1.2.5")
            || modality.eq_ignore_ascii_case("RTPLAN");
        if is_rtstruct {
            RtCache::RtStruct(build_rtstruct_rows(tree))
        } else if is_rtplan {
            RtCache::RtPlan(build_rtplan_rows(tree))
        } else {
            RtCache::NotRt
        }
    }

    pub(super) fn show_rt_panel(&mut self, ui: &mut egui::Ui) {
        let mut double_clicked_roi: Option<String> = None;
        let mut double_clicked_beam: Option<(String, String)> = None;
        match &self.rt_cache {
            RtCache::NotRt | RtCache::NotComputed => {}
            RtCache::RtStruct(rows) => {
                egui::CollapsingHeader::new("RT Structure Set — ROI Overview")
                    .default_open(true)
                    .show(ui, |ui| {
                        double_clicked_roi = Self::show_rtstruct_table(ui, rows);
                    });
            }
            RtCache::RtPlan(beams) => {
                egui::CollapsingHeader::new("RT Plan — Beam Overview")
                    .default_open(true)
                    .show(ui, |ui| {
                        double_clicked_beam = Self::show_rtplan_table(ui, beams);
                    });
            }
        }
        if let Some(name) = double_clicked_roi {
            self.open_roi_preview(&name);
        }
        if let Some((number, name)) = double_clicked_beam {
            self.open_beam_mlc_preview(&number, &name);
        }
    }

    /// Renders the ROI Overview table. Returns the ROI **name** of a row that was
    /// double-clicked this frame, if any (used to open the 3D preview dialog).
    fn show_rtstruct_table(ui: &mut egui::Ui, rows: &[RoiRow]) -> Option<String> {
        if rows.is_empty() {
            ui.label(
                RichText::new("No ROI data found.")
                    .color(Color32::GRAY)
                    .small(),
            );
            return None;
        }
        let mut double_clicked: Option<String> = None;

        egui::ScrollArea::both()
            .id_salt("rtstruct_scroll")
            .show(ui, |ui| {
                TableBuilder::new(ui)
                    .id_salt("rtstruct_table")
                    .striped(true)
                    .resizable(true)
                    .vscroll(false)
                    .sense(egui::Sense::click())
                    .cell_layout(egui::Layout::left_to_right(egui::Align::Center))
                    .column(Column::initial(35.0).at_least(30.0))
                    .column(Column::initial(120.0).at_least(60.0))
                    .column(Column::initial(70.0).at_least(40.0))
                    .column(Column::initial(100.0).at_least(60.0))
                    .column(Column::initial(80.0).at_least(50.0))
                    .column(Column::initial(50.0).at_least(30.0))
                    .column(Column::initial(55.0).at_least(30.0))
                    .column(Column::initial(100.0).at_least(60.0))
                    .column(Column::initial(80.0).at_least(50.0))
                    .column(Column::initial(100.0).at_least(60.0))
                    .column(Column::initial(100.0).at_least(60.0))
                    .column(Column::initial(100.0).at_least(60.0))
                    .column(Column::remainder().at_least(60.0))
                    .header(22.0, |mut h| {
                        h.col(|ui| {
                            ui.strong("#");
                        });
                        h.col(|ui| {
                            ui.strong("Name");
                        });
                        h.col(|ui| {
                            ui.strong("Volume (cc)");
                        });
                        h.col(|ui| {
                            ui.strong("Gen. Algo");
                        });
                        h.col(|ui| {
                            ui.strong("Color (R/G/B)");
                        });
                        h.col(|ui| {
                            ui.strong("Pixel Planes");
                        });
                        h.col(|ui| {
                            ui.strong("# Contours");
                        });
                        h.col(|ui| {
                            ui.strong("Geom. Types");
                        });
                        h.col(|ui| {
                            ui.strong("Interpreted Type");
                        });
                        h.col(|ui| {
                            ui.strong("Seg. Category");
                        });
                        h.col(|ui| {
                            ui.strong("ROI ID Code");
                        });
                        h.col(|ui| {
                            ui.strong("Ther. Role Cat.");
                        });
                        h.col(|ui| {
                            ui.strong("Ther. Role Type");
                        });
                    })
                    .body(|mut body| {
                        for row in rows {
                            body.row(20.0, |mut r| {
                                r.col(|ui| {
                                    ui.label(RichText::new(row.roi_number.to_string()).small());
                                });
                                r.col(|ui| {
                                    ui.label(RichText::new(&row.name).small());
                                });
                                r.col(|ui| {
                                    ui.label(RichText::new(&row.volume).small());
                                });
                                r.col(|ui| {
                                    ui.label(RichText::new(&row.gen_algo).small());
                                });
                                r.col(|ui| {
                                    let parts: Vec<u8> = row
                                        .color
                                        .split('/')
                                        .filter_map(|s| s.trim().parse::<u8>().ok())
                                        .collect();
                                    if parts.len() == 3 {
                                        let c = Color32::from_rgb(parts[0], parts[1], parts[2]);
                                        let (rect, _) = ui.allocate_exact_size(
                                            egui::vec2(12.0, 12.0),
                                            egui::Sense::hover(),
                                        );
                                        ui.painter().rect_filled(rect, 2.0, c);
                                        ui.label(RichText::new(&row.color).small());
                                    } else {
                                        ui.label(RichText::new(&row.color).small());
                                    }
                                });
                                r.col(|ui| {
                                    ui.label(RichText::new(&row.pixel_planes).small());
                                });
                                r.col(|ui| {
                                    let s = if row.num_contours > 0 {
                                        row.num_contours.to_string()
                                    } else {
                                        String::new()
                                    };
                                    ui.label(RichText::new(s).small());
                                });
                                r.col(|ui| {
                                    ui.label(RichText::new(&row.geom_types).small());
                                });
                                r.col(|ui| {
                                    ui.label(RichText::new(&row.interpreted_type).small());
                                });
                                r.col(|ui| {
                                    ui.label(RichText::new(&row.segment_cat).small());
                                });
                                r.col(|ui| {
                                    ui.label(RichText::new(&row.roi_id_code).small());
                                });
                                r.col(|ui| {
                                    ui.label(RichText::new(&row.therapeutic_role_cat).small());
                                });
                                r.col(|ui| {
                                    ui.label(RichText::new(&row.therapeutic_role_type).small());
                                });
                                if r.response().double_clicked() {
                                    double_clicked = Some(row.name.clone());
                                }
                            });
                        }
                    });
            });

        double_clicked
    }

    /// Renders the Beam Overview table. Returns the (beam number, beam name) of
    /// a row that was double-clicked this frame, if any (used to open the MLC
    /// viewer dialog on that beam).
    fn show_rtplan_table(ui: &mut egui::Ui, beams: &[BeamRow]) -> Option<(String, String)> {
        if beams.is_empty() {
            ui.label(
                RichText::new("No beams found.")
                    .color(Color32::GRAY)
                    .small(),
            );
            return None;
        }
        let mut double_clicked: Option<(String, String)> = None;

        egui::ScrollArea::both()
            .id_salt("rtplan_scroll")
            .show(ui, |ui| {
                TableBuilder::new(ui)
                    .id_salt("rtplan_table")
                    .striped(true)
                    .resizable(true)
                    .vscroll(false)
                    .sense(egui::Sense::click())
                    .cell_layout(egui::Layout::left_to_right(egui::Align::Center))
                    .column(Column::initial(40.0).at_least(30.0))
                    .column(Column::initial(120.0).at_least(60.0))
                    .column(Column::initial(150.0).at_least(80.0))
                    .column(Column::initial(130.0).at_least(80.0))
                    .column(Column::initial(80.0).at_least(50.0))
                    .column(Column::initial(80.0).at_least(50.0))
                    .column(Column::initial(80.0).at_least(50.0))
                    .column(Column::initial(80.0).at_least(50.0))
                    .column(Column::remainder().at_least(120.0))
                    .header(22.0, |mut h| {
                        h.col(|ui| {
                            ui.strong("#");
                        });
                        h.col(|ui| {
                            ui.strong("Beam Name");
                        });
                        h.col(|ui| {
                            ui.strong("Delivery Type");
                        });
                        h.col(|ui| {
                            ui.strong("Machine");
                        });
                        h.col(|ui| {
                            ui.strong("Beam Type");
                        });
                        h.col(|ui| {
                            ui.strong("Gantry Start°");
                        });
                        h.col(|ui| {
                            ui.strong("Gantry Stop°");
                        });
                        h.col(|ui| {
                            ui.strong("PSA°");
                        });
                        h.col(|ui| {
                            ui.strong("Isocenter (x/y/z mm)");
                        });
                    })
                    .body(|mut body| {
                        for b in beams {
                            body.row(20.0, |mut r| {
                                r.col(|ui| {
                                    ui.label(RichText::new(&b.beam_number).small());
                                });
                                r.col(|ui| {
                                    ui.label(RichText::new(&b.beam_name).small());
                                });
                                r.col(|ui| {
                                    ui.label(RichText::new(&b.treatment_delivery_type).small());
                                });
                                r.col(|ui| {
                                    ui.label(RichText::new(&b.machine_name).small());
                                });
                                r.col(|ui| {
                                    ui.label(RichText::new(&b.beam_type).small());
                                });
                                r.col(|ui| {
                                    ui.label(RichText::new(&b.gantry_start).small());
                                });
                                r.col(|ui| {
                                    ui.label(RichText::new(&b.gantry_stop).small());
                                });
                                r.col(|ui| {
                                    ui.label(RichText::new(&b.patient_support_angle).small());
                                });
                                r.col(|ui| {
                                    ui.label(RichText::new(&b.isocenter).small());
                                });
                                if r.response().double_clicked() {
                                    double_clicked =
                                        Some((b.beam_number.clone(), b.beam_name.clone()));
                                }
                            });
                        }
                    });
            });

        double_clicked
    }

    /// Open (or replace) the ROI 3D preview dialog for the ROI named `name`.
    /// Reconstructs the RTSTRUCT's structures on first use and caches them.
    fn open_roi_preview(&mut self, name: &str) {
        if self.roi_structures.is_none() {
            let Some(file) = &self.file else {
                return;
            };
            self.roi_structures = Some(crate::app::structures_from_rtstruct_standalone(&file.obj));
        }

        let needle = name.trim();
        let preview = self
            .roi_structures
            .as_ref()
            .and_then(|structures| structures.iter().find(|s| s.name.trim() == needle))
            .map(StructurePreview::new);
        if preview.is_some() {
            self.roi_preview = preview;
        }
    }

    /// Render the ROI 3D preview dialog window, if one is open.
    pub(super) fn show_roi_preview_dialog(&mut self, ctx: &egui::Context) {
        let Some(preview) = &mut self.roi_preview else {
            return;
        };
        let mut open = true;
        let title = format!("ROI 3D — {}", preview.name());
        egui::Window::new(title)
            .id(egui::Id::new("roi_3d_preview_dialog"))
            .open(&mut open)
            .resizable(true)
            .default_width(480.0)
            .default_height(480.0)
            .min_width(240.0)
            .min_height(240.0)
            .show(ctx, |ui| {
                preview.ui(ui);
            });
        if !open {
            self.roi_preview = None;
        }
    }

    /// Open (or re-target) the MLC viewer dialog on the beam identified by
    /// `number`/`name`. The plan is parsed from the loaded file on first use and
    /// then kept in the viewer; a later double-click only moves the selection.
    ///
    /// The Beam Overview rows are sorted by beam number while the viewer indexes
    /// the plan's Beam Sequence order, so the beam is looked up by its number
    /// (falling back to its name for plans without a usable Beam Number).
    fn open_beam_mlc_preview(&mut self, number: &str, name: &str) {
        if self.mlc_preview.is_none() {
            let Some(file) = &self.file else {
                return;
            };
            let Some(plan) = crate::app::parse_rtplan(&file.obj) else {
                return;
            };
            let mut view = Box::new(crate::ui::mlc_view::MlcView::default());
            view.set_plan(plan);
            self.mlc_preview = Some(view);
        }

        let Some(view) = self.mlc_preview.as_mut() else {
            return;
        };
        let Some(plan) = view.plan.as_ref() else {
            return;
        };
        let wanted_number = number.trim().parse::<i32>().ok();
        let wanted_name = name.trim();
        let idx = plan
            .beams
            .iter()
            .position(|b| wanted_number.is_some_and(|n| b.number == n))
            .or_else(|| {
                plan.beams
                    .iter()
                    .position(|b| !wanted_name.is_empty() && b.name.trim() == wanted_name)
            });
        if let Some(idx) = idx {
            view.select_beam(idx);
        }
    }

    /// Render the MLC viewer dialog window, if one is open.
    pub(super) fn show_mlc_preview_dialog(&mut self, ctx: &egui::Context) {
        let Some(view) = &mut self.mlc_preview else {
            return;
        };
        let mut open = true;
        let title = match view.plan.as_ref() {
            Some(plan) => format!("MLC — {}", plan.label),
            None => "MLC".to_owned(),
        };
        egui::Window::new(title)
            .id(egui::Id::new("mlc_viewer_dialog"))
            .open(&mut open)
            .resizable(true)
            .default_width(900.0)
            .default_height(600.0)
            .min_width(400.0)
            .min_height(300.0)
            .show(ctx, |ui| {
                view.show(ui);
            });
        if !open {
            self.mlc_preview = None;
        }
    }
}

fn seq_item_refs(nodes: &[AttrNode], group: u16, element: u16) -> &[AttrNode] {
    let tag = dicom_core::Tag(group, element);
    nodes
        .iter()
        .find(|n| n.tag == tag && matches!(n.value, NodeValue::Sequence { .. }))
        .map(|n| n.children.as_slice())
        .unwrap_or(&[])
}

/// Code Meaning, falling back to Code Value, from a Code Sequence Macro item's children.
fn code_meaning_or_value(children: &[AttrNode]) -> Option<String> {
    prim_val(children, 0x0008, 0x0104).or_else(|| prim_val(children, 0x0008, 0x0100))
}

/// Image Orientation (Patient) of a pure axial plane: row (1,0,0), column (0,1,0).
const AXIAL_IOP: [f32; 6] = [1.0, 0.0, 0.0, 0.0, 1.0, 0.0];

/// Classify the "Pixel Planes" column from an ROI Contour Sequence item's
/// SourcePixelPlanesCharacteristicsSequence (3006,004A):
/// - sequence absent           → "None"
/// - present, pure-axial IOP   → "Axial"  (Image Orientation (Patient) == 1\0\0\0\1\0)
/// - present, any other IOP    → "Tilted" (including a missing/unparseable orientation)
fn classify_pixel_planes(roi_contour_attrs: &[AttrNode]) -> String {
    let Some(sppc_item) = seq_item_refs(roi_contour_attrs, 0x3006, 0x004a).first() else {
        return "None".to_owned();
    };
    let is_axial = prim_val(&sppc_item.children, 0x0020, 0x0037)
        .and_then(|s| parse_iop(&s))
        .is_some_and(|iop| {
            iop.iter()
                .zip(AXIAL_IOP.iter())
                .all(|(a, b)| (a - b).abs() <= 1e-4)
        });
    if is_axial { "Axial" } else { "Tilted" }.to_owned()
}

/// Parse a backslash-separated DICOM DS multi-value into exactly 6 floats.
fn parse_iop(s: &str) -> Option<[f32; 6]> {
    let vals: Vec<f32> = s
        .split('\\')
        .filter_map(|p| p.trim().parse::<f32>().ok())
        .collect();
    <[f32; 6]>::try_from(vals).ok()
}

fn build_rtstruct_rows(tree: &[AttrNode]) -> Vec<RoiRow> {
    let mut rois: std::collections::BTreeMap<u32, RoiRow> = std::collections::BTreeMap::new();

    for item_node in seq_item_refs(tree, 0x3006, 0x0020) {
        let attrs = &item_node.children;
        let num = prim_val(attrs, 0x3006, 0x0022)
            .and_then(|s| s.trim().parse::<u32>().ok())
            .unwrap_or(0);
        let entry = rois.entry(num).or_default();
        entry.roi_number = num;
        entry.name = prim_val(attrs, 0x3006, 0x0026).unwrap_or_default();
        entry.volume = prim_val(attrs, 0x3006, 0x002c).unwrap_or_default();
        entry.gen_algo = prim_val(attrs, 0x3006, 0x0036).unwrap_or_default();
    }

    for item_node in seq_item_refs(tree, 0x3006, 0x0039) {
        let attrs = &item_node.children;
        let num = prim_val(attrs, 0x3006, 0x0084)
            .and_then(|s| s.trim().parse::<u32>().ok())
            .unwrap_or(0);
        let entry = rois.entry(num).or_default();
        entry.roi_number = num;
        entry.color = prim_val(attrs, 0x3006, 0x002a)
            .map(|s| s.trim().replace('\\', "/"))
            .unwrap_or_default();
        let contour_nodes = seq_item_refs(attrs, 0x3006, 0x0040);
        entry.num_contours = contour_nodes.len();
        entry.pixel_planes = classify_pixel_planes(attrs);
        let mut geom_types: std::collections::BTreeSet<String> = std::collections::BTreeSet::new();
        for ci in contour_nodes {
            if let Some(gt) = prim_val(&ci.children, 0x3006, 0x0042) {
                geom_types.insert(gt);
            }
        }
        entry.geom_types = geom_types.into_iter().collect::<Vec<_>>().join(", ");
    }

    for item_node in seq_item_refs(tree, 0x3006, 0x0080) {
        let attrs = &item_node.children;
        let num = prim_val(attrs, 0x3006, 0x0084)
            .and_then(|s| s.trim().parse::<u32>().ok())
            .unwrap_or(0);
        let entry = rois.entry(num).or_default();
        entry.roi_number = num;
        entry.interpreted_type = prim_val(attrs, 0x3006, 0x00a4).unwrap_or_default();
        entry.segment_cat = seq_item_refs(attrs, 0x0062, 0x0003)
            .first()
            .and_then(|si| code_meaning_or_value(&si.children))
            .unwrap_or_default();
        entry.therapeutic_role_cat = seq_item_refs(attrs, 0x3006, 0x00a8)
            .first()
            .and_then(|si| code_meaning_or_value(&si.children))
            .unwrap_or_default();
        entry.therapeutic_role_type = seq_item_refs(attrs, 0x3006, 0x00aa)
            .first()
            .and_then(|si| code_meaning_or_value(&si.children))
            .unwrap_or_default();
        entry.roi_id_code = seq_item_refs(attrs, 0x3006, 0x0086)
            .first()
            .map(|si| {
                let base = code_meaning_or_value(&si.children);
                let modifier = seq_item_refs(&si.children, 0x0062, 0x0011)
                    .first()
                    .and_then(|mi| code_meaning_or_value(&mi.children));
                match (base, modifier) {
                    (Some(base), Some(modifier)) => format!("{base}, {modifier}"),
                    (Some(base), None) => base,
                    (None, Some(modifier)) => modifier,
                    (None, None) => String::new(),
                }
            })
            .unwrap_or_default();
    }

    rois.into_values().collect()
}

#[allow(clippy::field_reassign_with_default)]
fn build_rtplan_rows(tree: &[AttrNode]) -> Vec<BeamRow> {
    let mut beams: Vec<BeamRow> = Vec::new();
    for item_node in seq_item_refs(tree, 0x300a, 0x00b0) {
        let attrs = &item_node.children;
        let mut b = BeamRow::default();
        b.beam_number = prim_val(attrs, 0x300a, 0x00c0).unwrap_or_default();
        b.beam_name = prim_val(attrs, 0x300a, 0x00c2).unwrap_or_default();
        b.treatment_delivery_type = prim_val(attrs, 0x300a, 0x00ce).unwrap_or_default();
        b.machine_name = prim_val(attrs, 0x300a, 0x00b2).unwrap_or_default();
        b.beam_type = prim_val(attrs, 0x300a, 0x00c4).unwrap_or_default();
        let cp_nodes = seq_item_refs(attrs, 0x300a, 0x0111);
        if let Some(first_cp) = cp_nodes.first() {
            let cp = &first_cp.children;
            b.gantry_start = prim_val(cp, 0x300a, 0x011e).unwrap_or_default();
            b.patient_support_angle = prim_val(cp, 0x300a, 0x0122).unwrap_or_default();
            b.isocenter = prim_val(cp, 0x300a, 0x012c)
                .map(|s| s.replace('\\', " / "))
                .unwrap_or_default();
        }
        if cp_nodes.len() > 1
            && let Some(last_cp) = cp_nodes.last()
        {
            b.gantry_stop = prim_val(&last_cp.children, 0x300a, 0x011e).unwrap_or_default();
        }
        beams.push(b);
    }
    beams.sort_by(|a, b| {
        a.beam_number
            .trim()
            .parse::<i64>()
            .unwrap_or(i64::MAX)
            .cmp(&b.beam_number.trim().parse::<i64>().unwrap_or(i64::MAX))
    });
    beams
}
