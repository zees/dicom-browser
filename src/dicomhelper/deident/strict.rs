//! The checks behind [`Preset::Strict`](super::Preset::Strict) — the locked
//! preset that writes nothing it cannot vouch for.
//!
//! Each check answers one question about the object **as it arrived**
//! (pipeline step 1), because by the time the run decides, the profile has
//! already rewritten the attributes it would read. A check that fails makes
//! the engine refuse the object: Strict never writes a copy with
//! `PatientIdentityRemoved = NO` in place of a clean one.

use dicom_core::Tag;
use dicom_object::mem::InMemDicomObject;

use super::deface::text;

const TAG_SOP_CLASS_UID: Tag = Tag(0x0008, 0x0016);
const TAG_MODALITY: Tag = Tag(0x0008, 0x0060);
const TAG_BODY_PART_EXAMINED: Tag = Tag(0x0018, 0x0015);
const TAG_ROWS: Tag = Tag(0x0028, 0x0010);
const TAG_BURNED_IN_ANNOTATION: Tag = Tag(0x0028, 0x0301);
const TAG_PIXEL_DATA: Tag = Tag(0x7FE0, 0x0010);
const TAG_FLOAT_PIXEL_DATA: Tag = Tag(0x7FE0, 0x0008);
const TAG_DOUBLE_FLOAT_PIXEL_DATA: Tag = Tag(0x7FE0, 0x0009);
const TAG_ENCAPSULATED_DOCUMENT: Tag = Tag(0x0042, 0x0011);

/// Modalities whose images reconstruct a face in 3-D.
const VOLUMETRIC_MODALITIES: [&str; 3] = ["CT", "MR", "PT"];

/// BodyPartExamined values (PS3.16 CID 4031, plus the German terms sites
/// write) whose images may contain the face. Compared whole, never as a
/// substring: `EAR` must not match `FOREARM`.
const FACE_BODY_PARTS: &[&str] = &[
    "HEAD",
    "BRAIN",
    "SKULL",
    "FACE",
    "HEADNECK",
    "NECK",
    "CSPINE",
    "WHOLEBODY",
    "EAR",
    "IAC",
    "EYE",
    "ORBIT",
    "NOSE",
    "SINUS",
    "JAW",
    "MAXILLA",
    "MANDIBLE",
    "TMJ",
    "PAROTID",
    "PITUITARY",
    "LARYNX",
    "PHARYNX",
    "NASOPHARYNX",
    "OROPHARYNX",
    "TONGUE",
    "KOPF",
    "SCHAEDEL",
    "SCHÄDEL",
    "HALS",
    "GESICHT",
];

/// Modalities whose pixel data commonly carries burned-in text: screen
/// captures, photographs, projection images and ultrasound.
const BURNED_IN_MODALITIES: &[&str] = &[
    "US", "XA", "RF", "ES", "XC", "GM", "OP", "SM", "OT", "SC", "CR", "DX", "IO", "PX",
];

/// Secondary Capture and the Visible Light image classes share this root.
const SECONDARY_CAPTURE_ROOT: &str = "1.2.840.10008.5.1.4.1.1.7";

/// The Encapsulated Document classes: PDF, CDA, STL, OBJ, MTL.
const ENCAPSULATED_DOCUMENT_ROOT: &str = "1.2.840.10008.5.1.4.1.1.104.";

/// Whether the replacement Patient ID still carries the original one. Compared
/// case-insensitively and ignoring surrounding blanks; an empty original
/// cannot be leaked and never conflicts.
pub fn pseudonym_conflict(replacement: &str, original: &str) -> bool {
    let original = original.trim().to_uppercase();
    !original.is_empty() && replacement.trim().to_uppercase().contains(&original)
}

/// Whether an image may show the face. Ordered, so the risk of a series or a
/// frame of reference is the largest of its images'.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Default)]
pub enum FaceRisk {
    /// Not a CT, MR or PET image, or its BodyPartExamined names a region
    /// without the face.
    #[default]
    No,
    /// A CT, MR or PET image with no BodyPartExamined. Nothing in the header
    /// rules the face out, but nothing says it is there either: the operator
    /// may look and confirm there is none.
    Unknown,
    /// A CT, MR or PET image whose BodyPartExamined names the head or neck.
    Yes,
}

/// How likely an image is to show the face, from its header alone.
pub fn face_risk(obj: &InMemDicomObject) -> FaceRisk {
    if obj.get(TAG_ROWS).is_none() {
        return FaceRisk::No;
    }
    let modality = text(obj, TAG_MODALITY).to_uppercase();
    if !VOLUMETRIC_MODALITIES.contains(&modality.as_str()) {
        return FaceRisk::No;
    }
    let part = text(obj, TAG_BODY_PART_EXAMINED).to_uppercase();
    if part.is_empty() {
        FaceRisk::Unknown
    } else if FACE_BODY_PARTS.contains(&part.as_str()) {
        FaceRisk::Yes
    } else {
        FaceRisk::No
    }
}

/// Why an object's pixel data may carry burned-in text, or `None` when it has
/// no pixel data or says it carries none. Burned In Annotation (0028,0301)
/// `YES` is refused outright; a missing value is refused for the modalities
/// and SOP classes where burned-in text is common.
pub fn burned_in_risk(obj: &InMemDicomObject) -> Option<String> {
    let has_pixels = [
        TAG_PIXEL_DATA,
        TAG_FLOAT_PIXEL_DATA,
        TAG_DOUBLE_FLOAT_PIXEL_DATA,
    ]
    .into_iter()
    .any(|tag| obj.get(tag).is_some());
    if !has_pixels {
        return None;
    }
    match text(obj, TAG_BURNED_IN_ANNOTATION).to_uppercase().as_str() {
        "YES" => Some("Burned In Annotation is YES".to_owned()),
        "NO" => None,
        _ => {
            let modality = text(obj, TAG_MODALITY).to_uppercase();
            let secondary = text(obj, TAG_SOP_CLASS_UID).starts_with(SECONDARY_CAPTURE_ROOT);
            (secondary || BURNED_IN_MODALITIES.contains(&modality.as_str())).then(|| {
                let what = if secondary {
                    "a secondary capture".to_owned()
                } else {
                    format!("a {modality} image")
                };
                format!(
                    "{what} without Burned In Annotation (0028,0301) may carry \
                     burned-in text"
                )
            })
        }
    }
}

/// Whether the object carries an encapsulated document (a PDF, CDA, …).
/// Nothing reads inside the document, so Strict cannot vouch for it — and the
/// profile would blank (0042,0011) and write a hollow object claiming to be
/// one. Matched by SOP class or by the attribute itself, since a document can
/// arrive in a class that is not an Encapsulated Document one.
pub fn is_encapsulated_document(obj: &InMemDicomObject) -> bool {
    text(obj, TAG_SOP_CLASS_UID).starts_with(ENCAPSULATED_DOCUMENT_ROOT)
        || obj.get(TAG_ENCAPSULATED_DOCUMENT).is_some()
}

#[cfg(test)]
mod tests {
    use dicom_core::{DataElement, PrimitiveValue, VR};

    use super::*;

    fn obj(elements: &[(Tag, VR, &str)], pixels: bool) -> InMemDicomObject {
        let mut obj = InMemDicomObject::from_element_iter(
            elements
                .iter()
                .map(|(tag, vr, value)| DataElement::new(*tag, *vr, PrimitiveValue::from(*value))),
        );
        if pixels {
            obj.put(DataElement::new(
                TAG_ROWS,
                VR::US,
                PrimitiveValue::from(8u16),
            ));
            obj.put(DataElement::new(
                TAG_PIXEL_DATA,
                VR::OW,
                PrimitiveValue::U16(vec![0u16; 4].into()),
            ));
        }
        obj
    }

    #[test]
    fn pseudonym_must_not_contain_the_original() {
        assert!(pseudonym_conflict("PAT-4711", "PAT-4711"));
        assert!(pseudonym_conflict("study-pat-4711-a", " PAT-4711 "));
        assert!(!pseudonym_conflict("SUBJ-001", "PAT-4711"));
        // Nothing to leak.
        assert!(!pseudonym_conflict("SUBJ-001", "  "));
    }

    #[test]
    fn face_follows_modality_and_body_part() {
        let ct = |part: &str| {
            obj(
                &[
                    (TAG_MODALITY, VR::CS, "CT"),
                    (TAG_BODY_PART_EXAMINED, VR::CS, part),
                ],
                true,
            )
        };
        assert_eq!(face_risk(&ct("HEAD")), FaceRisk::Yes);
        assert_eq!(face_risk(&ct("headneck")), FaceRisk::Yes);
        assert_eq!(face_risk(&ct("KOPF")), FaceRisk::Yes);
        // Missing cannot rule the face out, but does not say it is there.
        assert_eq!(face_risk(&ct("")), FaceRisk::Unknown);
        assert_eq!(face_risk(&ct("PELVIS")), FaceRisk::No);
        // Whole-word only.
        assert_eq!(face_risk(&ct("FOREARM")), FaceRisk::No);
        assert!(FaceRisk::No < FaceRisk::Unknown && FaceRisk::Unknown < FaceRisk::Yes);
        // Not a volumetric modality.
        let us = obj(
            &[
                (TAG_MODALITY, VR::CS, "US"),
                (TAG_BODY_PART_EXAMINED, VR::CS, "HEAD"),
            ],
            true,
        );
        assert_eq!(face_risk(&us), FaceRisk::No);
        // No image at all (an RTSTRUCT).
        let rs = obj(&[(TAG_MODALITY, VR::CS, "CT")], false);
        assert_eq!(face_risk(&rs), FaceRisk::No);
    }

    #[test]
    fn burned_in_annotation_decides() {
        let with = |modality: &str, flag: Option<&str>| {
            let mut elements = vec![(TAG_MODALITY, VR::CS, modality)];
            if let Some(flag) = flag {
                elements.push((TAG_BURNED_IN_ANNOTATION, VR::CS, flag));
            }
            obj(&elements, true)
        };
        assert!(burned_in_risk(&with("CT", Some("YES"))).is_some());
        assert!(burned_in_risk(&with("US", Some("NO"))).is_none());
        // Missing: refused where burned-in text is common, accepted elsewhere.
        assert!(burned_in_risk(&with("US", None)).is_some());
        assert!(burned_in_risk(&with("CT", None)).is_none());
        // A secondary capture is refused whatever its modality says.
        let sc = obj(
            &[
                (TAG_MODALITY, VR::CS, "CT"),
                (TAG_SOP_CLASS_UID, VR::UI, "1.2.840.10008.5.1.4.1.1.7"),
            ],
            true,
        );
        assert!(burned_in_risk(&sc).is_some());
        // No pixel data, nothing to burn text into.
        let sr = obj(&[(TAG_MODALITY, VR::CS, "US")], false);
        assert!(burned_in_risk(&sr).is_none());
    }

    #[test]
    fn encapsulated_documents_by_class_or_attribute() {
        let pdf = obj(
            &[(TAG_SOP_CLASS_UID, VR::UI, "1.2.840.10008.5.1.4.1.1.104.1")],
            false,
        );
        assert!(is_encapsulated_document(&pdf));
        let stl = obj(
            &[(TAG_SOP_CLASS_UID, VR::UI, "1.2.840.10008.5.1.4.1.1.104.3")],
            false,
        );
        assert!(is_encapsulated_document(&stl));
        // The document itself, in a class that is not an Encapsulated one.
        let mut other = obj(&[(TAG_SOP_CLASS_UID, VR::UI, "1.2.3.4")], false);
        other.put(DataElement::new(
            TAG_ENCAPSULATED_DOCUMENT,
            VR::OB,
            PrimitiveValue::from(b"%PDF-".to_vec()),
        ));
        assert!(is_encapsulated_document(&other));
        // A CT is not; nor is a class that merely shares the digits.
        let ct = obj(
            &[(TAG_SOP_CLASS_UID, VR::UI, "1.2.840.10008.5.1.4.1.1.2")],
            true,
        );
        assert!(!is_encapsulated_document(&ct));
        let near = obj(
            &[(TAG_SOP_CLASS_UID, VR::UI, "1.2.840.10008.5.1.4.1.1.1041")],
            false,
        );
        assert!(!is_encapsulated_document(&near));
    }
}
