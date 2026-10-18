//! What each ROI is, as codes: the same SNOMED CT anatomy in the SEG's
//! segments and in the RT Structure Set's RT ROI Observations, which may
//! carry the SEG's codes unchanged (PS3.3 C.8.8.8, notes 1 and 2).
//!
//! Metastases (plan 60) are "Neoplasm, Secondary" and their oedema "Edema"
//! (both CID 7159, under "Morphologically Abnormal Structure" in CID 7150).
//! In the RT Structure Set a metastasis is a target: category "RT Target"
//! with the GTV code (CID 9580 → CID 9534), and the same pair as its
//! therapeutic role (PS3.3 Table C.8.8.8.3.1-2). Checked against PS3.3 and
//! PS3.16 2026d.
//!
//! The parts of a geometric phantom (plan-61 §7.7) are "Physical object" /
//! "Phantom"; its body, an RT ROI of type EXTERNAL, is the External Body
//! Model like a head's.

use dicom_core::Tag;
use dicom_object::InMemDicomObject;
use phantom::StructureInfo;

use super::{code, put_seq};

const TAG_SEGMENTED_PROPERTY_TYPE_MODIFIER_CODE_SEQ: Tag = Tag(0x0062, 0x0011);

/// A category and a type, the type carrying its laterality as a modifier
/// (CID 244).
pub(super) struct Codes {
    pub category: InMemDicomObject,
    pub kind: InMemDicomObject,
    /// Therapeutic Role Category and Type (3010,0064/0065), for a target.
    pub role: Option<(InMemDicomObject, InMemDicomObject)>,
}

/// SCT "Morphologically Abnormal Structure" (CID 7150).
fn abnormal() -> InMemDicomObject {
    code("49755003", "SCT", "Morphologically Abnormal Structure")
}

/// DCM "RT Target" (CID 9580, CID 9503).
fn rt_target() -> InMemDicomObject {
    code("130041", "DCM", "RT Target")
}

/// SCT "GTV" (CID 9534).
fn gtv() -> InMemDicomObject {
    code("228791009", "SCT", "GTV")
}

/// SCT "Physical object" (CID 7150).
fn physical_object() -> InMemDicomObject {
    code("260787004", "SCT", "Physical object")
}

/// SCT "Phantom": the type of every part of a geometric phantom, body and
/// inserts. CID 7193 (via CID 7157) has no phantom; this is DICOM's own
/// code for one (CID 4052 "Dose Phantom Devices", PS3.16 2026d) and CID
/// 7193 is extensible.
fn phantom() -> InMemDicomObject {
    code("706342009", "SCT", "Phantom")
}

/// For a SEG segment: an anatomical structure (CID 7150), a lesion and its
/// oedema as morphologically abnormal structures, or a part of a geometric
/// phantom (`geometric`) as a physical object.
pub(super) fn segment(info: &StructureInfo, geometric: bool) -> Codes {
    if geometric {
        return Codes {
            category: physical_object(),
            kind: phantom(),
            role: None,
        };
    }
    if info.target {
        return Codes {
            category: abnormal(),
            kind: code("14799000", "SCT", "Neoplasm, Secondary"),
            role: None,
        };
    }
    if info.key == "edema" {
        return Codes {
            category: abnormal(),
            kind: code("79654002", "SCT", "Edema"),
            role: None,
        };
    }
    let (base, side) = match info.key.rsplit_once('_') {
        Some((base, "l")) => (base, Some(code("7771000", "SCT", "Left"))),
        Some((base, "r")) => (base, Some(code("24028007", "SCT", "Right"))),
        _ => (info.key.as_str(), None),
    };
    let (value, meaning) = property_type(base);
    let mut kind = code(value, "SCT", meaning);
    if let Some(side) = side {
        put_seq(
            &mut kind,
            TAG_SEGMENTED_PROPERTY_TYPE_MODIFIER_CODE_SEQ,
            vec![side],
        );
    }
    Codes {
        category: code("123037004", "SCT", "Anatomical Structure"),
        kind,
        role: None,
    }
}

/// For an RT ROI Observation. The category comes from CID 9580, the type
/// from the group it names (C.8.8.8.3): the body outline is an External
/// Body Model (CID 9507), a metastasis an RT Target (CID 9534) with the
/// matching therapeutic role, every other ROI coded as in the SEG.
pub(super) fn roi(info: &StructureInfo, geometric: bool) -> Codes {
    if info.key == "external" {
        return Codes {
            category: code("130047", "DCM", "External Body Model"),
            kind: code("130067", "DCM", "Patient Anatomy Model"),
            role: None,
        };
    }
    if info.target {
        return Codes {
            category: rt_target(),
            kind: gtv(),
            role: Some((rt_target(), gtv())),
        };
    }
    segment(info, geometric)
}

/// SNOMED CT code of a structure, by its key without laterality.
fn property_type(key: &str) -> (&'static str, &'static str) {
    match key {
        "external" => ("38266002", "Entire body"),
        "brain" => ("12738006", "Brain"),
        "eye" => ("81745001", "Eye"),
        "lens" => ("78076003", "Lens of eye"),
        "skull" => ("89546000", "Skull"),
        "ventricles_lat" => ("66720007", "Lateral ventricle"),
        "optic_nerve" => ("18234004", "Optic nerve"),
        "lacrimal" => ("13561001", "Lacrimal gland"),
        "mandible" => ("91609006", "Mandible"),
        "teeth" => ("38199008", "Tooth"),
        "oral_cavity" => ("74262004", "Oral cavity"),
        "hippocampus" => ("5300000", "Hippocampus"),
        "brainstem" => ("15926001", "Brainstem"),
        "cerebellum" => ("113305005", "Cerebellum"),
        "pituitary" => ("56329008", "Pituitary"),
        "spinal_cord" => ("2748008", "Spinal cord"),
        "esophagus" => ("32849002", "Esophagus"),
        "larynx" => ("4596009", "Larynx"),
        "trachea" => ("44567001", "Trachea"),
        "thyroid" => ("69748006", "Thyroid"),
        "parotid" => ("45289007", "Parotid gland"),
        "submandibular" => ("54019009", "Submandibular gland"),
        "hyoid" => ("21387005", "Hyoid bone"),
        "carotid" => ("69105007", "Carotid Artery"),
        "jugular" => ("12123001", "Internal jugular vein"),
        "vertebral_a" => ("85234005", "Vertebral artery"),
        "c1" => ("14806007", "C1 vertebra"),
        "c2" => ("39976000", "C2 vertebra"),
        "c3" => ("113205007", "C3 vertebra"),
        "c4" => ("5329002", "C4 vertebra"),
        "c5" => ("36978003", "C5 vertebra"),
        "c6" => ("36054005", "C6 vertebra"),
        "c7" => ("87391001", "C7 vertebra"),
        "t1" => ("64864005", "T1 vertebra"),
        "t2" => ("53733008", "T2 vertebra"),
        "t3" => ("1626008", "T3 vertebra"),
        _ => ("85756007", "Tissue"),
    }
}
