//! Descriptive tab titles for instance viewer tabs.
//!
//! A tab strip only has ~220px, so the label carries the one attribute that
//! actually identifies the object to a user (structure set label, plan label,
//! …) and everything else moves into the tooltip. What that attribute is
//! depends on the SOP Class, so the dispatch below is keyed by it, with the
//! Modality attribute filling in for classes we don't recognise.
//!
//! The tooltip's first line is [`InstanceTitle::detail`]; the SOP Instance UID
//! (or, for a directly-opened file, its name) follows on the next one — see
//! `tab_hover_text` in `crate::app::tabs::instance_tab_strip`.

use dicom_core::{Tag, value::Value as DicomValue};
use dicom_object::{DefaultDicomObject, mem::InMemDicomObject};

use crate::backend::{is_image_modality, is_rtimage, modality_from_sop_class_uid};
use crate::dicomhelper::datetime::format_dicom_datetime;
use crate::dicomhelper::read::prim_str;
use dicom_dictionary_std::tags;

pub(super) struct InstanceTitle {
    /// Tab strip label.
    pub label: String,
    /// First tooltip line, if the object carries anything worth showing.
    pub detail: Option<String>,
}

impl InstanceTitle {
    fn new(label: String, detail: String) -> Self {
        Self {
            label,
            detail: (!detail.is_empty()).then_some(detail),
        }
    }
}

/// Derive the tab label and tooltip detail line for an instance.
///
/// Every branch degrades to [`fallback_label`] when its identifying attribute
/// is missing, so a malformed object still gets a label that distinguishes it
/// from its siblings.
pub(super) fn instance_title(obj: &DefaultDicomObject) -> InstanceTitle {
    let sop_class_uid = prim_str(obj, tags::SOP_CLASS_UID);
    let modality_attr = prim_str(obj, tags::MODALITY);

    // The SOP Class decides how to read the object; the Modality attribute is
    // only consulted for classes the mapping doesn't cover (RT Ion Plan, …).
    let mapped = modality_from_sop_class_uid(&sop_class_uid);
    let kind = if mapped.is_empty() {
        modality_attr.as_str()
    } else {
        mapped
    };
    // What to show *as* the modality: prefer what the object says about itself.
    let shown_modality = if modality_attr.is_empty() {
        kind
    } else {
        modality_attr.as_str()
    };
    let fallback = || fallback_label(shown_modality, &prim_str(obj, tags::SOP_INSTANCE_UID));

    let title = match kind {
        // By SOP Class: an Encapsulated PDF's modality is not reliable.
        _ if crate::dicomhelper::encapsulated_doc::is_encapsulated_pdf(&sop_class_uid, None) => {
            InstanceTitle::new(
                first_non_empty(obj, &[tags::DOCUMENT_TITLE, tags::SERIES_DESCRIPTION]),
                content_datetime(obj),
            )
        }
        "RTSTRUCT" => InstanceTitle::new(
            first_non_empty(obj, &[tags::STRUCTURE_SET_LABEL, tags::STRUCTURE_SET_NAME]),
            format_dicom_datetime(
                &prim_str(obj, tags::STRUCTURE_SET_DATE),
                &prim_str(obj, tags::STRUCTURE_SET_TIME),
            ),
        ),
        "RTPLAN" => InstanceTitle::new(
            first_non_empty(obj, &[tags::RT_PLAN_LABEL, tags::RT_PLAN_NAME]),
            format_dicom_datetime(
                &prim_str(obj, tags::RT_PLAN_DATE),
                &prim_str(obj, tags::RT_PLAN_TIME),
            ),
        ),
        "RTDOSE" => InstanceTitle::new(
            first_non_empty(obj, &[tags::DOSE_COMMENT, tags::SERIES_DESCRIPTION]),
            prim_str(obj, tags::DOSE_TYPE),
        ),
        "REG" => InstanceTitle::new(
            prim_str(obj, tags::CONTENT_LABEL),
            join_detail(&[
                prim_str(obj, tags::CONTENT_DESCRIPTION),
                content_datetime(obj),
            ]),
        ),
        "SEG" => InstanceTitle::new(first_segment_label(obj), content_datetime(obj)),
        "SR" | "KO" => InstanceTitle::new(
            first_non_empty_of(&[document_title(obj), prim_str(obj, tags::SERIES_DESCRIPTION)]),
            content_datetime(obj),
        ),
        m if is_image_modality(m) || is_rtimage(m) => {
            let inst_num = prim_str(obj, tags::INSTANCE_NUMBER);
            let label = if inst_num.is_empty() {
                String::new()
            } else {
                format!("{shown_modality} #{inst_num}")
            };
            InstanceTitle::new(label, prim_str(obj, tags::SERIES_DESCRIPTION))
        }
        _ => InstanceTitle::new(String::new(), prim_str(obj, tags::SERIES_DESCRIPTION)),
    };

    if title.label.is_empty() {
        InstanceTitle {
            label: fallback(),
            detail: title.detail,
        }
    } else {
        title
    }
}

/// Label for an object whose identifying attribute is missing: the modality
/// plus the tail of the SOP Instance UID, which keeps sibling tabs apart. The
/// 8-character tail matches the diff-selection labels elsewhere in the app.
fn fallback_label(modality: &str, sop_uid: &str) -> String {
    let tail = &sop_uid[sop_uid.len().saturating_sub(8)..];
    match (modality.is_empty(), tail.is_empty()) {
        (true, true) => "DICOM".to_owned(),
        (false, true) => modality.to_owned(),
        (true, false) => format!("…{tail}"),
        (false, false) => format!("{modality} …{tail}"),
    }
}

/// Content Date/Time (0008,0023 / 0008,0033), formatted for display.
fn content_datetime(obj: &DefaultDicomObject) -> String {
    format_dicom_datetime(
        &prim_str(obj, tags::CONTENT_DATE),
        &prim_str(obj, tags::CONTENT_TIME),
    )
}

/// The Segment Label (0062,0005) of the first item of the Segment Sequence.
fn first_segment_label(obj: &DefaultDicomObject) -> String {
    let Ok(Some(elem)) = obj.element_opt(tags::SEGMENT_SEQUENCE) else {
        return String::new();
    };
    let DicomValue::Sequence(seq) = elem.value() else {
        return String::new();
    };
    seq.items()
        .first()
        .map(|item| item_str(item, tags::SEGMENT_LABEL))
        .unwrap_or_default()
}

/// The document title of an SR/KOS: the Code Meaning of the root Concept Name.
fn document_title(obj: &DefaultDicomObject) -> String {
    let Ok(Some(elem)) = obj.element_opt(tags::CONCEPT_NAME_CODE_SEQUENCE) else {
        return String::new();
    };
    let DicomValue::Sequence(seq) = elem.value() else {
        return String::new();
    };
    seq.items()
        .first()
        .map(|item| item_str(item, tags::CODE_MEANING))
        .unwrap_or_default()
}

fn first_non_empty(obj: &DefaultDicomObject, tags: &[Tag]) -> String {
    tags.iter()
        .map(|t| prim_str(obj, *t))
        .find(|s| !s.is_empty())
        .unwrap_or_default()
}

fn first_non_empty_of(values: &[String]) -> String {
    values
        .iter()
        .find(|s| !s.is_empty())
        .cloned()
        .unwrap_or_default()
}

/// Join the parts of a tooltip line, dropping the ones the object doesn't have.
fn join_detail(parts: &[String]) -> String {
    parts
        .iter()
        .filter(|s| !s.is_empty())
        .cloned()
        .collect::<Vec<_>>()
        .join(", ")
}

fn item_str(item: &InMemDicomObject, tag: Tag) -> String {
    item.element_opt(tag)
        .ok()
        .flatten()
        .and_then(|e| e.to_str().ok())
        .map(|s| s.trim().to_owned())
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;
    use dicom_core::value::DataSetSequence;
    use dicom_core::{DataElement, PrimitiveValue, VR};
    use dicom_object::{FileMetaTableBuilder, InMemDicomObject};

    fn object(sop_class: &str, elems: &[(Tag, VR, &str)]) -> DefaultDicomObject {
        let mut obj = InMemDicomObject::new_empty();
        obj.put(DataElement::new(
            tags::SOP_CLASS_UID,
            VR::UI,
            PrimitiveValue::from(sop_class),
        ));
        obj.put(DataElement::new(
            tags::SOP_INSTANCE_UID,
            VR::UI,
            PrimitiveValue::from("1.2.3.4.5.98765432"),
        ));
        for (tag, vr, value) in elems {
            obj.put(DataElement::new(*tag, *vr, PrimitiveValue::from(*value)));
        }
        obj.with_meta(
            FileMetaTableBuilder::new()
                .media_storage_sop_class_uid(sop_class)
                .media_storage_sop_instance_uid("1.2.3.4.5.98765432")
                .transfer_syntax("1.2.840.10008.1.2.1"),
        )
        .expect("meta table should build")
    }

    #[test]
    fn an_image_is_labelled_by_modality_and_instance_number() {
        let obj = object(
            "1.2.840.10008.5.1.4.1.1.2",
            &[
                (tags::MODALITY, VR::CS, "CT"),
                (tags::INSTANCE_NUMBER, VR::IS, "42"),
                (tags::SERIES_DESCRIPTION, VR::LO, "Planning CT"),
            ],
        );
        let title = instance_title(&obj);
        assert_eq!(title.label, "CT #42");
        assert_eq!(title.detail.as_deref(), Some("Planning CT"));
    }

    #[test]
    fn a_structure_set_is_labelled_by_its_label_and_dated_in_the_tooltip() {
        let obj = object(
            "1.2.840.10008.5.1.4.1.1.481.3",
            &[
                (tags::MODALITY, VR::CS, "RTSTRUCT"),
                (tags::STRUCTURE_SET_LABEL, VR::SH, "BODY+OARs"),
                (tags::STRUCTURE_SET_DATE, VR::DA, "20240503"),
                (tags::STRUCTURE_SET_TIME, VR::TM, "142233"),
            ],
        );
        let title = instance_title(&obj);
        assert_eq!(title.label, "BODY+OARs");
        assert_eq!(title.detail.as_deref(), Some("03.05.2024 14:22:33"));
    }

    #[test]
    fn a_plan_falls_back_to_rt_plan_name() {
        let obj = object(
            "1.2.840.10008.5.1.4.1.1.481.5",
            &[
                (tags::MODALITY, VR::CS, "RTPLAN"),
                (tags::RT_PLAN_NAME, VR::LO, "Prostate 78Gy"),
            ],
        );
        assert_eq!(instance_title(&obj).label, "Prostate 78Gy");
    }

    #[test]
    fn an_rt_ion_plan_is_recognised_through_its_modality_attribute() {
        let obj = object(
            "1.2.840.10008.5.1.4.1.1.481.8",
            &[
                (tags::MODALITY, VR::CS, "RTPLAN"),
                (tags::RT_PLAN_LABEL, VR::SH, "IonPlan1"),
            ],
        );
        assert_eq!(instance_title(&obj).label, "IonPlan1");
    }

    #[test]
    fn a_dose_prefers_its_comment_over_the_series_description() {
        let obj = object(
            "1.2.840.10008.5.1.4.1.1.481.2",
            &[
                (tags::MODALITY, VR::CS, "RTDOSE"),
                (tags::DOSE_COMMENT, VR::LO, "Boost plan sum"),
                (tags::SERIES_DESCRIPTION, VR::LO, "RTDOSE series"),
                (tags::DOSE_TYPE, VR::CS, "PHYSICAL"),
            ],
        );
        let title = instance_title(&obj);
        assert_eq!(title.label, "Boost plan sum");
        assert_eq!(title.detail.as_deref(), Some("PHYSICAL"));
    }

    #[test]
    fn a_dose_without_a_comment_uses_the_series_description() {
        let obj = object(
            "1.2.840.10008.5.1.4.1.1.481.2",
            &[
                (tags::MODALITY, VR::CS, "RTDOSE"),
                (tags::SERIES_DESCRIPTION, VR::LO, "RTDOSE series"),
            ],
        );
        assert_eq!(instance_title(&obj).label, "RTDOSE series");
    }

    #[test]
    fn a_registration_moves_its_description_into_the_tooltip() {
        let obj = object(
            "1.2.840.10008.5.1.4.1.1.66.1",
            &[
                (tags::MODALITY, VR::CS, "REG"),
                (tags::CONTENT_LABEL, VR::CS, "REG_CT_MR"),
                (tags::CONTENT_DESCRIPTION, VR::LO, "CT to MR fusion"),
                (tags::CONTENT_DATE, VR::DA, "20240503"),
                (tags::CONTENT_TIME, VR::TM, "0930"),
            ],
        );
        let title = instance_title(&obj);
        assert_eq!(title.label, "REG_CT_MR");
        assert_eq!(
            title.detail.as_deref(),
            Some("CT to MR fusion, 03.05.2024 09:30")
        );
    }

    #[test]
    fn a_segmentation_is_labelled_by_its_first_segment() {
        let mut obj = object(
            "1.2.840.10008.5.1.4.1.1.66.4",
            &[
                (tags::MODALITY, VR::CS, "SEG"),
                (tags::CONTENT_DATE, VR::DA, "20240503"),
            ],
        );
        let segment = |label: &str| {
            let mut item = InMemDicomObject::new_empty();
            item.put(DataElement::new(
                tags::SEGMENT_LABEL,
                VR::LO,
                PrimitiveValue::from(label),
            ));
            item
        };
        obj.put(DataElement::new(
            tags::SEGMENT_SEQUENCE,
            VR::SQ,
            DicomValue::Sequence(DataSetSequence::from(vec![
                segment("Liver"),
                segment("Spleen"),
            ])),
        ));
        let title = instance_title(&obj);
        assert_eq!(title.label, "Liver");
        assert_eq!(title.detail.as_deref(), Some("03.05.2024"));
    }

    #[test]
    fn a_missing_identifier_degrades_to_modality_plus_uid_tail() {
        let obj = object(
            "1.2.840.10008.5.1.4.1.1.481.3",
            &[(tags::MODALITY, VR::CS, "RTSTRUCT")],
        );
        let title = instance_title(&obj);
        assert_eq!(title.label, "RTSTRUCT …98765432");
        assert_eq!(title.detail, None);
    }

    #[test]
    fn an_unknown_sop_class_still_gets_a_distinguishable_label() {
        let obj = object("1.2.840.10008.5.1.4.1.1.9.9.9", &[]);
        assert_eq!(instance_title(&obj).label, "…98765432");
    }
}
