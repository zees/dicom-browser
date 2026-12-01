use dicom_core::Tag;
use dicom_core::value::Value as DicomValue;
use dicom_dictionary_std::tags;
use dicom_object::{DefaultDicomObject, mem::InMemDicomObject};
use egui::{Color32, RichText, ScrollArea};

// ---------------------------------------------------------------------------
// DICOM SR tag constants
// ---------------------------------------------------------------------------

const CONCEPT_NAME_SEQ: Tag = tags::CONCEPT_NAME_CODE_SEQUENCE;
const VALUE_TYPE: Tag = tags::VALUE_TYPE;
const RELATIONSHIP_TYPE: Tag = tags::RELATIONSHIP_TYPE;
const CONTENT_SEQ: Tag = tags::CONTENT_SEQUENCE;
const TEXT_VALUE: Tag = tags::TEXT_VALUE;
const CONCEPT_CODE_SEQ: Tag = tags::CONCEPT_CODE_SEQUENCE;
const MEASURED_VALUE_SEQ: Tag = tags::MEASURED_VALUE_SEQUENCE;
const NUMERIC_VALUE: Tag = tags::NUMERIC_VALUE;
const MEASUREMENT_UNITS_SEQ: Tag = tags::MEASUREMENT_UNITS_CODE_SEQUENCE;
const DATE_VALUE: Tag = tags::DATE;
const TIME_VALUE: Tag = tags::TIME;
const DATETIME_VALUE: Tag = tags::DATE_TIME;
const UID_VALUE: Tag = tags::UID;
const PNAME_VALUE: Tag = tags::PERSON_NAME;
const REF_SOP_SEQ: Tag = tags::REFERENCED_SOP_SEQUENCE;
const REF_SOP_INSTANCE_UID: Tag = tags::REFERENCED_SOP_INSTANCE_UID;
const REF_SOP_CLASS_UID: Tag = tags::REFERENCED_SOP_CLASS_UID;
const CODE_MEANING: Tag = tags::CODE_MEANING;
const COMPLETION_FLAG: Tag = tags::COMPLETION_FLAG;
const VERIFICATION_FLAG: Tag = tags::VERIFICATION_FLAG;
const GRAPHIC_TYPE: Tag = tags::GRAPHIC_TYPE;
const GRAPHIC_TYPE_3D: Tag = Tag(0x0070, 0x0297);

// ---------------------------------------------------------------------------
// Data model
// ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub struct SrNode {
    pub concept_name: String,
    pub value_type: String,
    #[allow(dead_code)]
    pub relationship: String,
    pub value: String,
    pub children: Vec<SrNode>,
}

#[derive(Debug, Clone, Default)]
pub struct SrDocument {
    pub title: String,
    pub completion_flag: String,
    pub verification_flag: String,
    pub nodes: Vec<SrNode>,
}

impl SrDocument {
    pub fn to_markdown(&self) -> String {
        let mut out = String::new();
        if !self.title.is_empty() {
            out.push_str(&format!("# {}\n\n", self.title));
        }
        let mut meta = Vec::new();
        if !self.completion_flag.is_empty() {
            meta.push(format!("Completion: {}", self.completion_flag));
        }
        if !self.verification_flag.is_empty() {
            meta.push(format!("Verification: {}", self.verification_flag));
        }
        if !meta.is_empty() {
            out.push_str(&format!("*{}*\n\n", meta.join(" | ")));
        }
        out.push_str("---\n\n");
        for node in &self.nodes {
            node_to_markdown(node, 0, 0, &mut out);
        }
        out
    }
}

// ---------------------------------------------------------------------------
// Viewer
// ---------------------------------------------------------------------------

#[derive(Default)]
pub struct SrViewer {
    pub document: Option<SrDocument>,
    pub error: Option<String>,
}

impl SrViewer {
    /// Parse a DICOM SR object and store the result for rendering.
    pub fn parse_object(&mut self, obj: &DefaultDicomObject) {
        match parse_sr_document(obj) {
            Ok(doc) => {
                self.document = Some(doc);
                self.error = None;
            }
            Err(e) => {
                self.error = Some(e);
                self.document = None;
            }
        }
    }

    pub fn show(&self, ui: &mut egui::Ui) {
        if let Some(err) = &self.error {
            ui.centered_and_justified(|ui| {
                ui.label(
                    RichText::new(err.as_str())
                        .color(Color32::from_rgb(200, 80, 80))
                        .italics(),
                );
            });
            return;
        }

        let Some(doc) = &self.document else {
            ui.centered_and_justified(|ui| {
                ui.label(
                    RichText::new("No SR document loaded")
                        .italics()
                        .color(Color32::GRAY),
                );
            });
            return;
        };

        ui.horizontal(|ui| {
            if ui.button("Save as Markdown").clicked() {
                save_as_markdown(doc);
            }
        });
        ui.separator();

        ScrollArea::vertical()
            .id_salt("sr_viewer_scroll")
            .show(ui, |ui| {
                ui.set_min_width(ui.available_width());

                // Title
                if !doc.title.is_empty() {
                    ui.heading(&doc.title);
                    ui.add_space(4.0);
                }

                // Status flags
                if !doc.completion_flag.is_empty() || !doc.verification_flag.is_empty() {
                    ui.horizontal(|ui| {
                        if !doc.completion_flag.is_empty() {
                            ui.label(
                                RichText::new(format!("Completion: {}", doc.completion_flag))
                                    .small()
                                    .color(Color32::GRAY),
                            );
                        }
                        if !doc.verification_flag.is_empty() {
                            let col = if doc.verification_flag == "VERIFIED" {
                                Color32::from_rgb(80, 180, 80)
                            } else {
                                Color32::GRAY
                            };
                            ui.label(
                                RichText::new(format!("Verification: {}", doc.verification_flag))
                                    .small()
                                    .color(col),
                            );
                        }
                    });
                }

                ui.separator();
                ui.add_space(4.0);

                for (i, node) in doc.nodes.iter().enumerate() {
                    show_node(ui, node, 0, i);
                }
            });
    }
}

// ---------------------------------------------------------------------------
// Recursive egui rendering
// ---------------------------------------------------------------------------

fn show_node(ui: &mut egui::Ui, node: &SrNode, depth: usize, sibling_idx: usize) {
    let label = if node.concept_name.is_empty() {
        node.value_type.clone()
    } else {
        node.concept_name.clone()
    };

    match node.value_type.as_str() {
        "CONTAINER" => {
            // Use a stable ID that incorporates label + depth + sibling position.
            let id = egui::Id::unique(("sr_container", depth, sibling_idx, &label));
            egui::CollapsingHeader::new(RichText::new(&label).strong())
                .id_salt(id)
                .default_open(true)
                .show(ui, |ui| {
                    for (i, child) in node.children.iter().enumerate() {
                        show_node(ui, child, depth + 1, i);
                    }
                });
        }
        "IMAGE" | "COMPOSITE" | "WAVEFORM" => {
            // Reference nodes: show label and the UID/ref value in monospace
            ui.horizontal_wrapped(|ui| {
                if !label.is_empty() {
                    ui.label(RichText::new(format!("{label}:")).strong());
                }
                if !node.value.is_empty() {
                    ui.label(RichText::new(&node.value).monospace().small());
                }
            });
        }
        "UIDREF" => {
            ui.horizontal_wrapped(|ui| {
                if !label.is_empty() {
                    ui.label(RichText::new(format!("{label}:")).strong());
                }
                if !node.value.is_empty() {
                    ui.label(RichText::new(&node.value).monospace().small());
                }
            });
        }
        "TEXT" => {
            // Larger text blocks get their own section
            if node.value.contains('\n') || node.value.len() > 120 {
                if !label.is_empty() {
                    ui.label(RichText::new(format!("{label}:")).strong());
                }
                egui::Frame::new()
                    .inner_margin(egui::Margin::symmetric(8, 4))
                    .corner_radius(4)
                    .fill(ui.visuals().faint_bg_color)
                    .show(ui, |ui| {
                        ui.set_min_width(ui.available_width());
                        ui.label(&node.value);
                    });
            } else {
                ui.horizontal_wrapped(|ui| {
                    if !label.is_empty() {
                        ui.label(RichText::new(format!("{label}:")).strong());
                    }
                    ui.label(&node.value);
                });
            }
        }
        _ => {
            ui.horizontal_wrapped(|ui| {
                if !label.is_empty() {
                    ui.label(RichText::new(format!("{label}:")).strong());
                }
                if !node.value.is_empty() {
                    ui.label(&node.value);
                }
            });
        }
    }

    // Render any children that exist on non-CONTAINER nodes (HAS_CONCEPT_MOD, etc.)
    if node.value_type != "CONTAINER" && !node.children.is_empty() {
        ui.indent(("sr_indent", depth, sibling_idx), |ui| {
            for (i, child) in node.children.iter().enumerate() {
                show_node(ui, child, depth + 1, i);
            }
        });
    }
}

// ---------------------------------------------------------------------------
// Markdown export
// ---------------------------------------------------------------------------

fn node_to_markdown(node: &SrNode, container_depth: usize, bullet_indent: usize, out: &mut String) {
    let label = if node.concept_name.is_empty() {
        node.value_type.as_str()
    } else {
        node.concept_name.as_str()
    };
    let indent = "  ".repeat(bullet_indent);

    match node.value_type.as_str() {
        "CONTAINER" => {
            let hashes = "#".repeat((container_depth + 2).min(6));
            out.push_str(&format!("{} {}\n\n", hashes, label));
            for child in &node.children {
                node_to_markdown(child, container_depth + 1, 0, out);
            }
        }
        "IMAGE" | "COMPOSITE" | "WAVEFORM" | "UIDREF" => {
            if !node.value.is_empty() {
                out.push_str(&format!("{}- **{}**: `{}`\n", indent, label, node.value));
            } else {
                out.push_str(&format!("{}- **{}**\n", indent, label));
            }
        }
        "TEXT" if node.value.contains('\n') || node.value.len() > 120 => {
            out.push_str(&format!("{}- **{}**:\n\n", indent, label));
            for line in node.value.lines() {
                out.push_str(&format!("{}  > {}\n", indent, line));
            }
            out.push('\n');
        }
        _ => {
            if !node.value.is_empty() {
                out.push_str(&format!("{}- **{}**: {}\n", indent, label, node.value));
            } else {
                out.push_str(&format!("{}- **{}**\n", indent, label));
            }
        }
    }

    if node.value_type != "CONTAINER" && !node.children.is_empty() {
        for child in &node.children {
            node_to_markdown(child, container_depth, bullet_indent + 1, out);
        }
    }
}

fn save_as_markdown(doc: &SrDocument) {
    let Some(path) = rfd::FileDialog::new()
        .set_file_name("sr_report.md")
        .add_filter("Markdown", &["md"])
        .save_file()
    else {
        return;
    };
    let _ = std::fs::write(path, doc.to_markdown());
}

// ---------------------------------------------------------------------------
// Parsing
// ---------------------------------------------------------------------------

fn parse_sr_document(obj: &DefaultDicomObject) -> Result<SrDocument, String> {
    let title = get_code_meaning_root(obj, CONCEPT_NAME_SEQ);

    let completion_flag = obj
        .element_opt(COMPLETION_FLAG)
        .ok()
        .flatten()
        .and_then(|e| {
            let s = e.to_str().ok()?.trim().to_owned();
            if s.is_empty() { None } else { Some(s) }
        })
        .unwrap_or_default();

    let verification_flag = obj
        .element_opt(VERIFICATION_FLAG)
        .ok()
        .flatten()
        .and_then(|e| {
            let s = e.to_str().ok()?.trim().to_owned();
            if s.is_empty() { None } else { Some(s) }
        })
        .unwrap_or_default();

    // Content Sequence at root level.
    let nodes = obj
        .element(CONTENT_SEQ)
        .ok()
        .and_then(|elem| {
            if let DicomValue::Sequence(seq) = elem.value() {
                Some(parse_content_sequence(seq.items()))
            } else {
                None
            }
        })
        .unwrap_or_default();

    Ok(SrDocument {
        title,
        completion_flag,
        verification_flag,
        nodes,
    })
}

fn parse_content_sequence(items: &[InMemDicomObject]) -> Vec<SrNode> {
    items.iter().map(parse_sr_item).collect()
}

fn parse_sr_item(item: &InMemDicomObject) -> SrNode {
    let value_type = get_str(item, VALUE_TYPE);
    let relationship = get_str(item, RELATIONSHIP_TYPE);
    let concept_name = get_code_meaning(item, CONCEPT_NAME_SEQ);

    let value = match value_type.as_str() {
        "TEXT" => get_str(item, TEXT_VALUE),
        "CODE" => get_code_meaning(item, CONCEPT_CODE_SEQ),
        "NUM" => parse_numeric(item),
        "DATE" => get_str(item, DATE_VALUE),
        "TIME" => get_str(item, TIME_VALUE),
        "DATETIME" => get_str(item, DATETIME_VALUE),
        "UIDREF" => get_str(item, UID_VALUE),
        "PNAME" => get_str(item, PNAME_VALUE),
        "IMAGE" | "COMPOSITE" | "WAVEFORM" => parse_sop_ref(item),
        "SCOORD" => parse_scoord(item),
        "SCOORD3D" => parse_scoord3d(item),
        _ => String::new(),
    };

    let children = get_content_children(item);

    SrNode {
        concept_name,
        value_type,
        relationship,
        value,
        children,
    }
}

// ---------------------------------------------------------------------------
// Helpers for InMemDicomObject
// ---------------------------------------------------------------------------

fn get_str(obj: &InMemDicomObject, tag: Tag) -> String {
    obj.element(tag)
        .ok()
        .and_then(|e| {
            let s = e.to_str().ok()?.trim().to_owned();
            if s.is_empty() { None } else { Some(s) }
        })
        .unwrap_or_default()
}

/// Extract Code Meaning (0008,0104) from the first item of `seq_tag`.
fn get_code_meaning(obj: &InMemDicomObject, seq_tag: Tag) -> String {
    obj.element(seq_tag)
        .ok()
        .and_then(|elem| {
            if let DicomValue::Sequence(seq) = elem.value() {
                let first = seq.items().first()?;
                Some(get_str(first, CODE_MEANING))
            } else {
                None
            }
        })
        .unwrap_or_default()
}

/// Same but for the root DefaultDicomObject (uses element_opt).
fn get_code_meaning_root(obj: &DefaultDicomObject, seq_tag: Tag) -> String {
    obj.element(seq_tag)
        .ok()
        .and_then(|elem| {
            if let DicomValue::Sequence(seq) = elem.value() {
                let first = seq.items().first()?;
                Some(get_str(first, CODE_MEANING))
            } else {
                None
            }
        })
        .unwrap_or_default()
}

/// Parse Measured Value Sequence → "value unit".
fn parse_numeric(item: &InMemDicomObject) -> String {
    item.element(MEASURED_VALUE_SEQ)
        .ok()
        .and_then(|elem| {
            if let DicomValue::Sequence(seq) = elem.value() {
                let mv = seq.items().first()?;
                let num = get_str(mv, NUMERIC_VALUE);
                let unit = get_code_meaning(mv, MEASUREMENT_UNITS_SEQ);
                if unit.is_empty() {
                    Some(num)
                } else {
                    Some(format!("{num} {unit}"))
                }
            } else {
                None
            }
        })
        .unwrap_or_default()
}

/// Parse Referenced SOP Sequence → "SOP Instance UID (SOP Class UID – class name)".
fn parse_sop_ref(item: &InMemDicomObject) -> String {
    item.element(REF_SOP_SEQ)
        .ok()
        .and_then(|elem| {
            if let DicomValue::Sequence(seq) = elem.value() {
                let first = seq.items().first()?;
                Some(format_sop_ref(
                    &get_str(first, REF_SOP_INSTANCE_UID),
                    &get_str(first, REF_SOP_CLASS_UID),
                ))
            } else {
                None
            }
        })
        .unwrap_or_default()
}

fn format_sop_ref(instance_uid: &str, class_uid: &str) -> String {
    if class_uid.is_empty() {
        return instance_uid.to_owned();
    }
    match crate::config::resolve_uid_label(class_uid) {
        Some(name) => format!("{instance_uid} ({class_uid} – {name})"),
        None => format!("{instance_uid} ({class_uid})"),
    }
}

fn parse_scoord(item: &InMemDicomObject) -> String {
    let t = get_str(item, GRAPHIC_TYPE);
    if t.is_empty() {
        "Spatial Coordinates".to_owned()
    } else {
        format!("Spatial Coordinates ({t})")
    }
}

fn parse_scoord3d(item: &InMemDicomObject) -> String {
    let t = get_str(item, GRAPHIC_TYPE_3D);
    if t.is_empty() {
        "3D Spatial Coordinates".to_owned()
    } else {
        format!("3D Spatial Coordinates ({t})")
    }
}

/// Recursively collect nested Content Sequence children.
fn get_content_children(item: &InMemDicomObject) -> Vec<SrNode> {
    item.element(CONTENT_SEQ)
        .ok()
        .and_then(|elem| {
            if let DicomValue::Sequence(seq) = elem.value() {
                Some(parse_content_sequence(seq.items()))
            } else {
                None
            }
        })
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::format_sop_ref;

    #[test]
    fn sop_ref_includes_class_uid_and_name() {
        assert_eq!(
            format_sop_ref("1.2.3", "1.2.840.10008.5.1.4.1.1.2"),
            "1.2.3 (1.2.840.10008.5.1.4.1.1.2 – CT Image Storage)"
        );
        assert_eq!(format_sop_ref("1.2.3", ""), "1.2.3");
    }
}
