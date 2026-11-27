//! The right-hand edit panel: one value, a new attribute or a new sequence
//! (plan-55 sections 4-6).

use dicom_core::value::PrimitiveValue;
use dicom_core::{DataElement, Tag, VR};
use dicom_object::InMemDicomObject;
use egui::{Color32, RichText};

use super::super::AttributeEditorDialog;
use super::{ERROR_COLOR, EditPanel, PanelTarget, TextMode, WARNING_COLOR, tag_label};
use crate::dicomhelper::dicom_edit::{
    AttrPath, EditOp, ItemChain, NumberBase, charset_error, charset_warning, dataset_at,
    declared_charset, dictionary_keyword, dictionary_vr, is_binary_vr, is_text_vr, parse_tag,
    parse_value, sequence_element, value_text, value_warnings,
};
use dicom_dictionary_std::tags;

/// Attributes whose edit changes an instance's identity or place in the tree.
const IDENTITY_TAGS: &[Tag] = &[
    tags::SOP_CLASS_UID,          // SOPClassUID
    tags::SOP_INSTANCE_UID,       // SOPInstanceUID
    tags::STUDY_INSTANCE_UID,     // StudyInstanceUID
    tags::SERIES_INSTANCE_UID,    // SeriesInstanceUID
    tags::FRAME_OF_REFERENCE_UID, // FrameOfReferenceUID
    tags::PATIENT_ID,             // PatientID
];

/// The private creator element that owns `tag`'s block, for private data
/// elements `(gggg,xxee)` with odd group and `xx >= 0x10`.
fn private_creator_of(tag: Tag) -> Option<Tag> {
    let block = tag.element() >> 8;
    (tag.group() % 2 == 1 && block >= 0x10).then(|| Tag(tag.group(), block))
}

const EDITABLE_VRS: &[VR] = &[
    VR::AE,
    VR::AS,
    VR::AT,
    VR::CS,
    VR::DA,
    VR::DS,
    VR::DT,
    VR::FD,
    VR::FL,
    VR::IS,
    VR::LO,
    VR::LT,
    VR::OB,
    VR::OD,
    VR::OF,
    VR::OL,
    VR::OV,
    VR::OW,
    VR::PN,
    VR::SH,
    VR::SL,
    VR::SS,
    VR::ST,
    VR::SV,
    VR::TM,
    VR::UC,
    VR::UI,
    VR::UL,
    VR::UN,
    VR::UR,
    VR::US,
    VR::UT,
    VR::UV,
];

impl AttributeEditorDialog {
    /// The right-hand edit panel, while one is open.
    pub(in crate::ui::attribute_editor) fn show_edit_panel(&mut self, ui: &mut egui::Ui) {
        if self.edit.saving {
            // The save hands back the file as written; an edit applied now
            // would be lost.
            ui.label(RichText::new("Saving…").italics());
            return;
        }
        let Some(panel) = &mut self.edit.panel else {
            return;
        };
        let Some(f) = &self.file else { return };
        let charset = declared_charset(&f.obj);

        let heading = match &panel.target {
            PanelTarget::Value(_) => "Edit value",
            PanelTarget::NewAttribute(_) => "Insert attribute",
            PanelTarget::NewSequence(_) => "Add sequence",
        };
        ui.heading(heading);
        let location = match &panel.target {
            PanelTarget::Value(p) => location_label(&p.items),
            PanelTarget::NewAttribute(c) | PanelTarget::NewSequence(c) => location_label(c),
        };
        ui.label(RichText::new(location).small().color(Color32::GRAY));
        ui.separator();

        // --- Tag ---------------------------------------------------------
        let mut errors: Vec<String> = Vec::new();
        let mut submitted = false;
        let mut warnings: Vec<String> = Vec::new();
        let tag: Option<Tag> = match &panel.target {
            PanelTarget::Value(p) => {
                ui.label(RichText::new(&panel.tag_text).monospace());
                p.leaf
            }
            PanelTarget::NewAttribute(_) | PanelTarget::NewSequence(_) => {
                ui.label("Tag or keyword:");
                let resp = ui.add(
                    egui::TextEdit::singleline(&mut panel.tag_text)
                        .hint_text("(0010,1030) or PatientWeight")
                        .desired_width(f32::INFINITY),
                );
                match parse_tag(&panel.tag_text) {
                    Ok(tag) => {
                        ui.label(RichText::new(tag_label(tag)).small().monospace());
                        if resp.changed()
                            && let Some(vr) = dictionary_vr(tag)
                            && matches!(panel.target, PanelTarget::NewAttribute(_))
                        {
                            panel.vr = vr;
                        }
                        submitted |= matches!(panel.target, PanelTarget::NewSequence(_))
                            && resp.lost_focus()
                            && ui.input(|i| i.key_pressed(egui::Key::Enter));
                        Some(tag)
                    }
                    Err(e) => {
                        if !panel.tag_text.trim().is_empty() {
                            errors.push(e);
                        }
                        None
                    }
                }
            }
        };

        let dataset_chain: ItemChain = match &panel.target {
            PanelTarget::Value(p) => p.items.clone(),
            PanelTarget::NewAttribute(c) | PanelTarget::NewSequence(c) => c.clone(),
        };
        if let Some(tag) = tag {
            if tag.group() == 0x0002 {
                errors.push("File meta (group 0002) is not edited here.".to_owned());
            } else if tag.element() == 0x0000 {
                errors.push("Group lengths are not edited.".to_owned());
            } else if tag.group() == 0xFFFE {
                errors.push("Item and delimiter tags are not attributes.".to_owned());
            }
            if !matches!(panel.target, PanelTarget::Value(_))
                && dataset_at(&f.obj, &dataset_chain).is_some_and(|ds| ds.get(tag).is_some())
            {
                warnings.push(
                    "This data set already has this attribute — it will be replaced.".to_owned(),
                );
            }
            if let Some(creator) = private_creator_of(tag)
                && dataset_at(&f.obj, &dataset_chain).is_some_and(|ds| ds.get(creator).is_none())
            {
                warnings.push(format!(
                    "No Private Creator ({:04X},{:04X}) in this data set.",
                    creator.group(),
                    creator.element()
                ));
            }
            if IDENTITY_TAGS.contains(&tag) && dataset_chain.is_empty() {
                warnings.push(
                    "Not regenerated or propagated: references in other objects keep the old \
                     value, and the instance moves in the tree after saving."
                        .to_owned(),
                );
            }
        }

        // --- Sequence ----------------------------------------------------
        if let PanelTarget::NewSequence(_) = panel.target {
            if let Some(tag) = tag {
                match dictionary_vr(tag) {
                    Some(VR::SQ) | None => {}
                    Some(other) => {
                        errors.push(format!("{} is {other}, not a sequence.", tag_label(tag)))
                    }
                }
            }
            ui.checkbox(&mut panel.with_empty_item, "Start with one empty item");
        } else {
            // --- VR ------------------------------------------------------
            let vr_free = tag.is_some_and(|t| t.group() % 2 == 1 || dictionary_vr(t).is_none())
                || panel.vr == VR::UN;
            ui.horizontal(|ui| {
                ui.label("VR:");
                if vr_free {
                    egui::ComboBox::from_id_salt("attr_edit_vr")
                        .selected_text(panel.vr.to_string())
                        .show_ui(ui, |ui| {
                            for vr in EDITABLE_VRS {
                                ui.selectable_value(&mut panel.vr, *vr, vr.to_string());
                            }
                        });
                } else {
                    ui.label(RichText::new(panel.vr.to_string()).monospace());
                }
                if is_binary_vr(panel.vr) {
                    ui.separator();
                    for (mode, label) in [
                        (TextMode::Number(NumberBase::Dec), "Dec"),
                        (TextMode::Number(NumberBase::Hex), "Hex"),
                    ] {
                        if ui.selectable_label(panel.mode == mode, label).clicked()
                            && panel.mode != mode
                        {
                            // Re-render the current value in the new base when it parses.
                            if let TextMode::Number(old) = panel.mode
                                && let TextMode::Number(new) = mode
                                && let Ok(v) = parse_value(panel.vr, &panel.value, old)
                            {
                                panel.value = value_text(panel.vr, &v, new);
                            }
                            panel.mode = mode;
                        }
                    }
                    if matches!(panel.vr, VR::OB | VR::UN)
                        && ui
                            .selectable_label(panel.mode == TextMode::Utf8, "Text")
                            .clicked()
                    {
                        if let TextMode::Number(old) = panel.mode
                            && let Ok(v) = parse_value(panel.vr, &panel.value, old)
                        {
                            panel.value = String::from_utf8_lossy(&v.to_bytes())
                                .trim_end_matches(['\0', ' '])
                                .to_owned();
                        }
                        panel.mode = TextMode::Utf8;
                    }
                }
            });

            // --- Value ---------------------------------------------------
            ui.label("Value:");
            let multiline = matches!(
                panel.vr,
                VR::LT | VR::ST | VR::UT | VR::UC | VR::OB | VR::UN
            ) || panel.embedded
                || panel.value.len() > 80;
            let edit = if multiline {
                egui::TextEdit::multiline(&mut panel.value).desired_rows(8)
            } else {
                egui::TextEdit::singleline(&mut panel.value)
            };
            let resp = ui.add(edit.desired_width(f32::INFINITY).code_editor());
            // Enter applies from a single-line value field only — never from
            // another field (the search bar) while the panel is open.
            submitted |=
                !multiline && resp.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
            if !is_text_vr(panel.vr) && !is_binary_vr(panel.vr) {
                ui.label(
                    RichText::new("Separate values with \\")
                        .small()
                        .color(Color32::GRAY),
                );
            }

            match parsed_value(panel) {
                Err(e) => errors.push(e),
                Ok(v) => {
                    if panel.embedded
                        && !decodes_as_document(tag.unwrap_or(Tag(0, 0)), panel.vr, &v)
                    {
                        errors.push("No longer a valid XML / JSON / YAML document.".to_owned());
                    }
                    if v.calculate_byte_len() % 2 == 1 && matches!(panel.vr, VR::OB | VR::UN) {
                        warnings.push("Odd length — padded with 0x00 on apply.".to_owned());
                    }
                }
            }
            if let Some(e) = charset_error(panel.vr, &panel.value, charset.as_deref()) {
                errors.push(e);
            }
            if let Some(w) = charset_warning(panel.vr, &panel.value, charset.as_deref()) {
                warnings.push(w);
            }
            if is_text_vr(panel.vr) {
                warnings.extend(value_warnings(panel.vr, &panel.value));
            }
        }

        for e in &errors {
            ui.label(RichText::new(e).color(ERROR_COLOR).small());
        }
        for w in &warnings {
            ui.label(RichText::new(format!("⚠ {w}")).color(WARNING_COLOR).small());
        }

        ui.add_space(6.0);
        let mut apply = false;
        let mut cancel = false;
        ui.horizontal(|ui| {
            let label = match panel.target {
                PanelTarget::Value(_) => "Apply",
                _ => "Add",
            };
            apply = ui
                .add_enabled(errors.is_empty() && tag.is_some(), egui::Button::new(label))
                .clicked();
            cancel = ui.button("Cancel").clicked();
        });
        let enter = submitted && errors.is_empty() && tag.is_some();
        if cancel {
            self.edit.panel = None;
            return;
        }
        if !(apply || enter) {
            return;
        }
        let Some(tag) = tag else { return };
        let panel = self.edit.panel.clone().expect("panel open");
        let (op, done) = match &panel.target {
            PanelTarget::NewSequence(chain) => {
                let items = if panel.with_empty_item {
                    vec![InMemDicomObject::new_empty()]
                } else {
                    Vec::new()
                };
                (
                    EditOp::Put {
                        dataset: chain.clone(),
                        element: sequence_element(tag, items),
                    },
                    format!("Added sequence {}.", tag_label(tag)),
                )
            }
            PanelTarget::Value(_) | PanelTarget::NewAttribute(_) => {
                let mut value = match parsed_value(&panel) {
                    Ok(v) => v,
                    Err(_) => return,
                };
                if let PrimitiveValue::U8(bytes) = &value
                    && bytes.len() % 2 == 1
                {
                    let mut b = bytes.to_vec();
                    b.push(0);
                    value = PrimitiveValue::U8(b.into());
                }
                let element = DataElement::new(tag, panel.vr, value);
                let verb = if matches!(panel.target, PanelTarget::Value(_)) {
                    "Changed"
                } else {
                    "Added"
                };
                (
                    EditOp::Put {
                        dataset: dataset_chain.clone(),
                        element,
                    },
                    format!("{verb} {}.", tag_label(tag)),
                )
            }
        };
        if self.do_edit(op, &done) {
            // A new attribute: keep editing it in place.
            let path = AttrPath::element(&dataset_chain, tag);
            if let Some(p) = &mut self.edit.panel {
                if matches!(p.target, PanelTarget::NewSequence(_)) {
                    self.edit.panel = None;
                } else {
                    p.target = PanelTarget::Value(path);
                    p.tag_text = tag_label(tag);
                }
            }
        }
    }

    pub(in crate::ui::attribute_editor) fn edit_panel_open(&self) -> bool {
        self.edit.panel.is_some()
    }
}

fn parsed_value(panel: &EditPanel) -> Result<PrimitiveValue, String> {
    match panel.mode {
        TextMode::Utf8 => Ok(if panel.value.is_empty() {
            PrimitiveValue::Empty
        } else {
            PrimitiveValue::U8(panel.value.as_bytes().to_vec().into())
        }),
        TextMode::Number(base) => parse_value(panel.vr, &panel.value, base),
    }
}

/// Whether a new value still decodes as an embedded document (plan-55 §8.3),
/// through the same decoder the tree uses.
fn decodes_as_document(tag: Tag, vr: VR, value: &PrimitiveValue) -> bool {
    let elem: dicom_object::mem::InMemElement = DataElement::new(tag, vr, value.clone());
    let display = value.to_str();
    // `VR::to_string` is the inherent `&'static str` name.
    crate::dicomhelper::embedded_decode::decode_embedded(
        &elem,
        vr.to_string(),
        value.multiplicity(),
        &display,
    )
    .is_some()
}

/// "Root data set" / "SequenceKeyword › Item 2 › …".
fn location_label(chain: &[(Tag, usize)]) -> String {
    if chain.is_empty() {
        return "in the root data set".to_owned();
    }
    let parts: Vec<String> = chain
        .iter()
        .map(|(tag, i)| {
            let name = dictionary_keyword(*tag)
                .map(str::to_owned)
                .unwrap_or_else(|| format!("({:04X},{:04X})", tag.group(), tag.element()));
            format!("{name} › Item {}", i + 1)
        })
        .collect();
    format!("in {}", parts.join(" › "))
}
