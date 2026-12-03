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
    /// Who and what the report is about, for display and export:
    /// `(label, value)`, only the attributes that are present.
    pub header: Vec<(&'static str, String)>,
    /// The patient as one line (`Name (ID)`), for the PDF footer.
    pub patient_line: String,
    pub completion_flag: String,
    pub verification_flag: String,
    pub nodes: Vec<SrNode>,
}

impl SrDocument {
    pub fn to_markdown(&self) -> String {
        let mut out = String::new();
        if !self.title.is_empty() {
            out.push_str(&format!("# {}\n\n", md_escape(&self.title)));
        }
        let flags = [
            ("Completion", &self.completion_flag),
            ("Verification", &self.verification_flag),
        ];
        let header: Vec<(&str, &String)> = self
            .header
            .iter()
            .map(|(label, value)| (*label, value))
            .chain(flags.into_iter().filter(|(_, v)| !v.is_empty()))
            .collect();
        for (label, value) in &header {
            out.push_str(&format!("- **{label}:** {}\n", md_escape(value)));
        }
        if !header.is_empty() {
            out.push('\n');
        }
        out.push_str("---\n\n");
        for node in &self.nodes {
            node_to_markdown(node, 0, 0, &mut out);
        }
        out
    }

    /// The report as an A4 PDF, rendered from [`Self::to_markdown`]. Every
    /// page's footer names the report and the patient.
    pub fn to_pdf(&self) -> Vec<u8> {
        let title = if self.title.is_empty() {
            "Structured Report"
        } else {
            self.title.as_str()
        };
        let footer = if self.patient_line.is_empty() {
            title.to_owned()
        } else {
            format!("{title} — {}", self.patient_line)
        };
        crate::markdown_pdf::markdown_to_pdf(&self.to_markdown(), &footer, "")
    }
}

// ---------------------------------------------------------------------------
// Viewer
// ---------------------------------------------------------------------------

#[derive(Default)]
pub struct SrViewer {
    pub document: Option<SrDocument>,
    pub error: Option<String>,
    /// The outcome of the last *Save as…*: where it went, or why it failed.
    save_status: Option<Result<String, String>>,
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

    pub fn show(&mut self, ui: &mut egui::Ui) {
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

        let save_status = &mut self.save_status;
        ui.horizontal(|ui| {
            if ui
                .button("Save as…")
                .on_hover_text("Save the report as a PDF or Markdown file")
                .clicked()
                && let Some(outcome) = save_as(doc)
            {
                *save_status = Some(outcome);
            }
            match save_status {
                Some(Ok(msg)) => {
                    ui.label(RichText::new(msg.as_str()).weak());
                }
                Some(Err(msg)) => {
                    ui.label(RichText::new(msg.as_str()).color(Color32::from_rgb(200, 80, 80)));
                }
                None => {}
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

                if !doc.header.is_empty() {
                    egui::Grid::new("sr_header_grid")
                        .num_columns(2)
                        .spacing([12.0, 2.0])
                        .show(ui, |ui| {
                            for (label, value) in &doc.header {
                                ui.label(RichText::new(*label).small().color(Color32::GRAY));
                                ui.label(RichText::new(value.as_str()).small());
                                ui.end_row();
                            }
                        });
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
    let label = md_escape(label);
    let indent = "  ".repeat(bullet_indent);

    match node.value_type.as_str() {
        "CONTAINER" => {
            // A list above ends before the heading.
            if out.ends_with('\n') && !out.ends_with("\n\n") {
                out.push('\n');
            }
            let hashes = "#".repeat((container_depth + 2).min(6));
            out.push_str(&format!("{hashes} {label}\n\n"));
            for child in &node.children {
                node_to_markdown(child, container_depth + 1, 0, out);
            }
        }
        "IMAGE" | "COMPOSITE" | "WAVEFORM" | "UIDREF" => {
            if !node.value.is_empty() {
                // A code span takes no escapes; a backtick would end it.
                let value = node.value.replace('`', "'");
                out.push_str(&format!("{indent}- **{label}**: `{value}`\n"));
            } else {
                out.push_str(&format!("{indent}- **{label}**\n"));
            }
        }
        "TEXT" if node.value.contains('\n') || node.value.len() > 120 => {
            // A quote inside the list item, one line per line of the text;
            // the two trailing spaces keep the break in Markdown viewers.
            out.push_str(&format!("{indent}- **{label}**:\n"));
            for line in node.value.lines() {
                let line = line.trim_end();
                if line.is_empty() {
                    out.push_str(&format!("{indent}  >\n"));
                } else {
                    out.push_str(&format!("{indent}  > {}  \n", md_escape(line)));
                }
            }
        }
        _ => {
            if !node.value.is_empty() {
                out.push_str(&format!(
                    "{indent}- **{label}**: {}\n",
                    md_escape(&node.value)
                ));
            } else {
                out.push_str(&format!("{indent}- **{label}**\n"));
            }
        }
    }

    if node.value_type != "CONTAINER" && !node.children.is_empty() {
        for child in &node.children {
            node_to_markdown(child, container_depth, bullet_indent + 1, out);
        }
    }
}

/// Escape what Markdown (and [`crate::markdown_pdf`]) would read as markup
/// in a value: emphasis and code markers, HTML brackets, and the characters
/// that start a heading or a table.
fn md_escape(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        if crate::markdown_pdf::ESCAPABLE.contains(c) {
            out.push('\\');
        }
        out.push(c);
    }
    out
}

/// Ask where to save `doc` and write it there: as a PDF when the chosen name
/// ends in `.pdf`, as Markdown otherwise. `None` when the dialog was
/// cancelled, else what to tell the user.
fn save_as(doc: &SrDocument) -> Option<Result<String, String>> {
    let stem = crate::dicomhelper::store_layout::sanitize_or(&doc.title, "sr_report");
    let path = rfd::FileDialog::new()
        .set_file_name(format!("{stem}.pdf"))
        .add_filter("PDF", &["pdf"])
        .add_filter("Markdown", &["md"])
        .save_file()?;
    let is_pdf = path
        .extension()
        .is_some_and(|ext| ext.eq_ignore_ascii_case("pdf"));
    let bytes = if is_pdf {
        doc.to_pdf()
    } else {
        doc.to_markdown().into_bytes()
    };
    Some(match std::fs::write(&path, bytes) {
        Ok(()) => Ok(format!("Saved to {}", path.display())),
        Err(e) => {
            log::warn!("SR export to {} failed: {e}", path.display());
            Err(format!("Could not save {}: {e}", path.display()))
        }
    })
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

    let (header, patient_line) = parse_header(obj);

    Ok(SrDocument {
        title,
        header,
        patient_line,
        completion_flag,
        verification_flag,
        nodes,
    })
}

/// Who and what the report is about: patient, study, content date and the
/// verifying observer, each only when present. Also the patient as one line.
fn parse_header(obj: &InMemDicomObject) -> (Vec<(&'static str, String)>, String) {
    use crate::dicomhelper::datetime::format_dicom_datetime;
    use crate::dicomhelper::read::{prim_str, sequence_items, str_at};
    use crate::ui::tree_view::format_person_name;

    let mut header = Vec::new();
    let name = str_at(obj, tags::PATIENT_NAME).map(|pn| format_person_name(&pn));
    let id = str_at(obj, tags::PATIENT_ID);
    if let Some(name) = &name {
        header.push(("Patient", name.clone()));
    }
    if let Some(id) = &id {
        header.push(("Patient ID", id.clone()));
    }
    let birth = format_dicom_datetime(&prim_str(obj, tags::PATIENT_BIRTH_DATE), "");
    if !birth.is_empty() {
        header.push(("Birth date", birth));
    }
    if let Some(sex) = str_at(obj, tags::PATIENT_SEX) {
        header.push(("Sex", sex));
    }
    let study_date = format_dicom_datetime(&prim_str(obj, tags::STUDY_DATE), "");
    let study = [study_date, prim_str(obj, tags::STUDY_DESCRIPTION)]
        .into_iter()
        .filter(|s| !s.is_empty())
        .collect::<Vec<_>>()
        .join(" — ");
    if !study.is_empty() {
        header.push(("Study", study));
    }
    if let Some(accession) = str_at(obj, tags::ACCESSION_NUMBER) {
        header.push(("Accession", accession));
    }
    let content = format_dicom_datetime(
        &prim_str(obj, tags::CONTENT_DATE),
        &prim_str(obj, tags::CONTENT_TIME),
    );
    if !content.is_empty() {
        header.push(("Content date", content));
    }
    // The first verifier, with when they verified (DT: date, then time).
    if let Some(observer) = sequence_items(obj, tags::VERIFYING_OBSERVER_SEQUENCE).first() {
        let who = str_at(observer, tags::VERIFYING_OBSERVER_NAME)
            .map(|pn| format_person_name(&pn))
            .unwrap_or_default();
        let dt = prim_str(observer, tags::VERIFICATION_DATE_TIME);
        let cut = dt.char_indices().nth(8).map_or(dt.len(), |(i, _)| i);
        let (date, time) = dt.split_at(cut);
        let when = format_dicom_datetime(date, time);
        let verified = [who, when]
            .into_iter()
            .filter(|s| !s.is_empty())
            .collect::<Vec<_>>()
            .join(", ");
        if !verified.is_empty() {
            header.push(("Verified by", verified));
        }
    }

    let patient_line = match (name, id) {
        (Some(name), Some(id)) => format!("{name} ({id})"),
        (Some(only), None) | (None, Some(only)) => only,
        (None, None) => String::new(),
    };
    (header, patient_line)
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
    use super::{SrDocument, SrNode, format_sop_ref};

    fn node(value_type: &str, name: &str, value: &str, children: Vec<SrNode>) -> SrNode {
        SrNode {
            concept_name: name.into(),
            value_type: value_type.into(),
            relationship: String::new(),
            value: value.into(),
            children,
        }
    }

    fn sample() -> SrDocument {
        SrDocument {
            title: "Imaging Report".into(),
            header: vec![
                ("Patient", "Doe, Jane".into()),
                ("Patient ID", "P_1".into()),
            ],
            patient_line: "Doe, Jane (P_1)".into(),
            completion_flag: "COMPLETE".into(),
            verification_flag: String::new(),
            nodes: vec![node(
                "CONTAINER",
                "Findings",
                "",
                vec![
                    node("TEXT", "Impression", "Lesion *A* > 5 mm", vec![]),
                    node(
                        "TEXT",
                        "Details",
                        "# first line\n\n| second line",
                        vec![node("CODE", "Site", "Liver", vec![])],
                    ),
                    node("UIDREF", "Ref", "1.2`3", vec![]),
                    node(
                        "CONTAINER",
                        "Sub",
                        "",
                        vec![node("CONTAINER", "Deep", "", vec![])],
                    ),
                ],
            )],
        }
    }

    /// The header comes first, values are escaped, a long text is a quote
    /// inside its list item with its children after it, and nested
    /// containers go down the heading levels.
    #[test]
    fn markdown_has_header_escapes_and_quotes() {
        let md = sample().to_markdown();
        let expected = "# Imaging Report\n\n\
            - **Patient:** Doe, Jane\n\
            - **Patient ID:** P\\_1\n\
            - **Completion:** COMPLETE\n\n\
            ---\n\n\
            ## Findings\n\n\
            - **Impression**: Lesion \\*A\\* \\> 5 mm\n\
            - **Details**:\n  \
              > \\# first line  \n  \
              >\n  \
              > \\| second line  \n  \
              - **Site**: Liver\n\
            - **Ref**: `1.2'3`\n\n\
            ### Sub\n\n\
            #### Deep\n\n";
        assert_eq!(md, expected);
    }

    #[test]
    fn pdf_renders_from_the_markdown() {
        let pdf = sample().to_pdf();
        assert!(pdf.starts_with(b"%PDF-"));
        // The footer names the report and the patient. It holds a non-ASCII
        // byte (WinAnsi 0x97 is —), so the PDF carries it as a hex string.
        let footer: String = b"Imaging Report \x97 Doe, Jane (P_1)"
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect();
        let text = String::from_utf8_lossy(&pdf).to_lowercase();
        assert!(text.contains(&format!("<{footer}>")), "footer missing");
        // Escapes are resolved, not printed.
        let line: &[u8] = b"Impression: Lesion *A* > 5 mm";
        assert!(pdf.windows(line.len()).any(|w| w == line));
    }

    #[test]
    fn sop_ref_includes_class_uid_and_name() {
        assert_eq!(
            format_sop_ref("1.2.3", "1.2.840.10008.5.1.4.1.1.2"),
            "1.2.3 (1.2.840.10008.5.1.4.1.1.2 – CT Image Storage)"
        );
        assert_eq!(format_sop_ref("1.2.3", ""), "1.2.3");
    }
}
