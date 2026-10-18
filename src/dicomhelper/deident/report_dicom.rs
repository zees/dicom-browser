//! A Strict run's report as an Encapsulated PDF instance (plan-64).
//!
//! The loose PDF stays on the workstation when the data moves on by C-STORE,
//! TPS import or DICOMweb, which carry instances only. One report instance per
//! de-identified study makes the evidence travel with the data.
//!
//! Every patient and study attribute of the instance is **copied from a
//! written, de-identified instance** of its study ([`study_header`]), never
//! from the originals and never re-derived from the config: those values have
//! been through the engine already, so they cannot leak PHI and cannot disagree
//! with the data they describe.

use dicom_core::value::{DataSetSequence, PrimitiveValue, Value as DicomValue};
use dicom_core::{DataElement, Tag, VR};
use dicom_object::{DefaultDicomObject, FileMetaTableBuilder, InMemDicomObject};

const TAG_SPECIFIC_CHARACTER_SET: Tag = Tag(0x0008, 0x0005);
const TAG_INSTANCE_CREATION_DATE: Tag = Tag(0x0008, 0x0012);
const TAG_INSTANCE_CREATION_TIME: Tag = Tag(0x0008, 0x0013);
const TAG_SOP_CLASS_UID: Tag = Tag(0x0008, 0x0016);
const TAG_SOP_INSTANCE_UID: Tag = Tag(0x0008, 0x0018);
const TAG_STUDY_DATE: Tag = Tag(0x0008, 0x0020);
const TAG_CONTENT_DATE: Tag = Tag(0x0008, 0x0023);
const TAG_ACQUISITION_DATE_TIME: Tag = Tag(0x0008, 0x002A);
const TAG_STUDY_TIME: Tag = Tag(0x0008, 0x0030);
const TAG_CONTENT_TIME: Tag = Tag(0x0008, 0x0033);
const TAG_ACCESSION_NUMBER: Tag = Tag(0x0008, 0x0050);
const TAG_MODALITY: Tag = Tag(0x0008, 0x0060);
const TAG_CONVERSION_TYPE: Tag = Tag(0x0008, 0x0064);
const TAG_MANUFACTURER: Tag = Tag(0x0008, 0x0070);
const TAG_REFERRING_PHYSICIAN_NAME: Tag = Tag(0x0008, 0x0090);
const TAG_STUDY_DESCRIPTION: Tag = Tag(0x0008, 0x1030);
const TAG_SERIES_DESCRIPTION: Tag = Tag(0x0008, 0x103E);
const TAG_PATIENT_NAME: Tag = Tag(0x0010, 0x0010);
const TAG_PATIENT_ID: Tag = Tag(0x0010, 0x0020);
const TAG_ISSUER_OF_PATIENT_ID: Tag = Tag(0x0010, 0x0021);
const TAG_PATIENT_BIRTH_DATE: Tag = Tag(0x0010, 0x0030);
const TAG_PATIENT_BIRTH_TIME: Tag = Tag(0x0010, 0x0032);
const TAG_PATIENT_SEX: Tag = Tag(0x0010, 0x0040);
const TAG_QUALITY_CONTROL_SUBJECT: Tag = Tag(0x0010, 0x0200);
const TAG_OTHER_PATIENT_IDS_SEQUENCE: Tag = Tag(0x0010, 0x1002);
const TAG_OTHER_PATIENT_NAMES: Tag = Tag(0x0010, 0x1001);
const TAG_ETHNIC_GROUP: Tag = Tag(0x0010, 0x2160);
const TAG_PATIENT_SPECIES_DESCRIPTION: Tag = Tag(0x0010, 0x2201);
const TAG_PATIENT_SEX_NEUTERED: Tag = Tag(0x0010, 0x2203);
const TAG_PATIENT_BREED_DESCRIPTION: Tag = Tag(0x0010, 0x2292);
const TAG_PATIENT_COMMENTS: Tag = Tag(0x0010, 0x4000);
const TAG_PATIENT_IDENTITY_REMOVED: Tag = Tag(0x0012, 0x0062);
const TAG_DEIDENTIFICATION_METHOD: Tag = Tag(0x0012, 0x0063);
const TAG_DEIDENTIFICATION_METHOD_CODE_SEQUENCE: Tag = Tag(0x0012, 0x0064);
const TAG_SOFTWARE_VERSIONS: Tag = Tag(0x0018, 0x1020);
const TAG_STUDY_INSTANCE_UID: Tag = Tag(0x0020, 0x000D);
const TAG_SERIES_INSTANCE_UID: Tag = Tag(0x0020, 0x000E);
const TAG_STUDY_ID: Tag = Tag(0x0020, 0x0010);
const TAG_SERIES_NUMBER: Tag = Tag(0x0020, 0x0011);
const TAG_INSTANCE_NUMBER: Tag = Tag(0x0020, 0x0013);
const TAG_BURNED_IN_ANNOTATION: Tag = Tag(0x0028, 0x0301);
const TAG_RECOGNIZABLE_VISUAL_FEATURES: Tag = Tag(0x0028, 0x0302);
const TAG_REFERENCED_SOP_CLASS_UID: Tag = Tag(0x0008, 0x1150);
const TAG_REFERENCED_SOP_INSTANCE_UID: Tag = Tag(0x0008, 0x1155);
const TAG_REFERENCED_IMAGE_SEQUENCE: Tag = Tag(0x0008, 0x1140);
const TAG_REFERENCED_INSTANCE_SEQUENCE: Tag = Tag(0x0008, 0x114A);
const TAG_CONCEPT_NAME_CODE_SEQUENCE: Tag = Tag(0x0040, 0xA043);
const TAG_DOCUMENT_TITLE: Tag = Tag(0x0042, 0x0010);
const TAG_ENCAPSULATED_DOCUMENT: Tag = Tag(0x0042, 0x0011);
const TAG_MIME_TYPE_OF_ENCAPSULATED_DOCUMENT: Tag = Tag(0x0042, 0x0012);
const TAG_ENCAPSULATED_DOCUMENT_LENGTH: Tag = Tag(0x0042, 0x0015);

pub use crate::dicomhelper::encapsulated_doc::ENCAPSULATED_PDF_STORAGE;
const EXPLICIT_VR_LE: &str = "1.2.840.10008.1.2.1";

/// The report instance's series: a number no scanner is likely to use, so it
/// sorts after the data in a study.
pub const REPORT_SERIES_NUMBER: &str = "9901";
pub const REPORT_SERIES_DESCRIPTION: &str = "De-identification report";
const REPORT_DOCUMENT_TITLE: &str = "De-identification run report";

/// The attributes a report instance copies from its study (plan-64 §3): the
/// Patient and General Study modules, the character set they are encoded in,
/// and the identity-removed claim.
pub const STUDY_HEADER_TAGS: &[Tag] = &[
    TAG_SPECIFIC_CHARACTER_SET,
    // Patient
    TAG_PATIENT_NAME,
    TAG_PATIENT_ID,
    TAG_ISSUER_OF_PATIENT_ID,
    TAG_PATIENT_BIRTH_DATE,
    TAG_PATIENT_BIRTH_TIME,
    TAG_PATIENT_SEX,
    TAG_QUALITY_CONTROL_SUBJECT,
    TAG_OTHER_PATIENT_NAMES,
    TAG_OTHER_PATIENT_IDS_SEQUENCE,
    TAG_ETHNIC_GROUP,
    TAG_PATIENT_SPECIES_DESCRIPTION,
    TAG_PATIENT_SEX_NEUTERED,
    TAG_PATIENT_BREED_DESCRIPTION,
    TAG_PATIENT_COMMENTS,
    // General Study
    TAG_STUDY_INSTANCE_UID,
    TAG_STUDY_DATE,
    TAG_STUDY_TIME,
    TAG_STUDY_ID,
    TAG_ACCESSION_NUMBER,
    TAG_REFERRING_PHYSICIAN_NAME,
    TAG_STUDY_DESCRIPTION,
    // Patient identity
    TAG_PATIENT_IDENTITY_REMOVED,
    TAG_DEIDENTIFICATION_METHOD,
    TAG_DEIDENTIFICATION_METHOD_CODE_SEQUENCE,
];

/// Type-2 attributes of the copied modules: present in the instance, empty
/// when the header has none.
const TYPE_2: &[(Tag, VR)] = &[
    (TAG_PATIENT_NAME, VR::PN),
    (TAG_PATIENT_ID, VR::LO),
    (TAG_PATIENT_BIRTH_DATE, VR::DA),
    (TAG_PATIENT_SEX, VR::CS),
    (TAG_STUDY_DATE, VR::DA),
    (TAG_STUDY_TIME, VR::TM),
    (TAG_STUDY_ID, VR::SH),
    (TAG_ACCESSION_NUMBER, VR::SH),
    (TAG_REFERRING_PHYSICIAN_NAME, VR::PN),
];

/// The attributes of `obj` that a report instance copies. A few dozen
/// elements at most, so the worker can keep one per study for the whole run.
pub fn study_header(obj: &InMemDicomObject) -> InMemDicomObject {
    InMemDicomObject::from_element_iter(
        STUDY_HEADER_TAGS
            .iter()
            .filter_map(|tag| obj.element_opt(*tag).ok().flatten().cloned()),
    )
}

/// What one report instance is made of.
pub struct ReportInstance<'a> {
    /// The rendered report, as [`RunReport::to_pdf_embedded`] makes it.
    ///
    /// [`RunReport::to_pdf_embedded`]: super::RunReport::to_pdf_embedded
    pub pdf: &'a [u8],
    /// A [`study_header`] of a written instance of the study.
    pub header: &'a InMemDicomObject,
    /// When the run finished: the content date and time.
    pub finished: chrono::DateTime<chrono::Local>,
    /// `(SOP Class UID, SOP Instance UID)` of the image instances of the
    /// study the run wrote, as written — the de-identified UIDs, never the
    /// originals.
    pub referenced_images: &'a [(String, String)],
    /// The same for its non-image instances (RT Structure Set, RT Plan, SR,
    /// …).
    pub referenced_instances: &'a [(String, String)],
}

/// The Encapsulated PDF instance (PS3.3 A.45.1), with its file meta.
///
/// Fails only when the header has no StudyInstanceUID, since the instance
/// would then belong to no study. Every other gap degrades to an empty type-2
/// attribute with a warning.
pub fn build_report_instance(r: &ReportInstance) -> Result<DefaultDicomObject, String> {
    let study_uid = r
        .header
        .element_opt(TAG_STUDY_INSTANCE_UID)
        .ok()
        .flatten()
        .and_then(|e| e.to_str().ok())
        .map(|s| s.trim_end_matches(['\0', ' ']).to_owned())
        .filter(|s| !s.is_empty())
        .ok_or_else(|| "the study header has no StudyInstanceUID".to_owned())?;

    let mut obj = r.header.clone();
    for (tag, vr) in TYPE_2 {
        if obj.element_opt(*tag).ok().flatten().is_none() {
            log::warn!(
                "de-identification report instance: study {study_uid} has no \
                 ({:04X},{:04X}); written empty",
                tag.group(),
                tag.element()
            );
            obj.put(DataElement::new(*tag, *vr, PrimitiveValue::Empty));
        }
    }
    if obj
        .element_opt(TAG_SPECIFIC_CHARACTER_SET)
        .ok()
        .flatten()
        .is_none()
    {
        put(&mut obj, TAG_SPECIFIC_CHARACTER_SET, VR::CS, "ISO_IR 192");
    }

    let sop_uid = new_uid();
    let now = chrono::Local::now();
    let f = &r.finished;

    // SOP Common
    put(
        &mut obj,
        TAG_SOP_CLASS_UID,
        VR::UI,
        ENCAPSULATED_PDF_STORAGE,
    );
    put(&mut obj, TAG_SOP_INSTANCE_UID, VR::UI, &sop_uid);
    put(
        &mut obj,
        TAG_INSTANCE_CREATION_DATE,
        VR::DA,
        &now.format("%Y%m%d").to_string(),
    );
    put(
        &mut obj,
        TAG_INSTANCE_CREATION_TIME,
        VR::TM,
        &now.format("%H%M%S").to_string(),
    );
    // Encapsulated Document Series
    put(&mut obj, TAG_MODALITY, VR::CS, "DOC");
    put(&mut obj, TAG_SERIES_INSTANCE_UID, VR::UI, &new_uid());
    put(&mut obj, TAG_SERIES_NUMBER, VR::IS, REPORT_SERIES_NUMBER);
    put(
        &mut obj,
        TAG_SERIES_DESCRIPTION,
        VR::LO,
        REPORT_SERIES_DESCRIPTION,
    );
    // General Equipment, SC Equipment
    put(&mut obj, TAG_MANUFACTURER, VR::LO, "dicom-browser");
    put(
        &mut obj,
        TAG_SOFTWARE_VERSIONS,
        VR::LO,
        env!("CARGO_PKG_VERSION"),
    );
    put(&mut obj, TAG_CONVERSION_TYPE, VR::CS, "WSD");
    // Encapsulated Document. The content date is the real run time, not
    // shifted: it is not a patient date (plan-64 §3).
    put(&mut obj, TAG_INSTANCE_NUMBER, VR::IS, "1");
    put(
        &mut obj,
        TAG_CONTENT_DATE,
        VR::DA,
        &f.format("%Y%m%d").to_string(),
    );
    put(
        &mut obj,
        TAG_CONTENT_TIME,
        VR::TM,
        &f.format("%H%M%S").to_string(),
    );
    put(
        &mut obj,
        TAG_ACQUISITION_DATE_TIME,
        VR::DT,
        &f.format("%Y%m%d%H%M%S%z").to_string(),
    );
    // True only because the embedded report names no patient; the test
    // `embedded_report_names_no_patient` keeps it true.
    put(&mut obj, TAG_BURNED_IN_ANNOTATION, VR::CS, "NO");
    // A text document: no face, nothing else to recognise anyone by.
    put(&mut obj, TAG_RECOGNIZABLE_VISUAL_FEATURES, VR::CS, "NO");
    put(&mut obj, TAG_DOCUMENT_TITLE, VR::ST, REPORT_DOCUMENT_TITLE);
    // Type 2, and no standard code fits: empty rather than made up.
    obj.put(DataElement::new(
        TAG_CONCEPT_NAME_CODE_SEQUENCE,
        VR::SQ,
        DicomValue::Sequence(DataSetSequence::from(Vec::<InMemDicomObject>::new())),
    ));
    put(
        &mut obj,
        TAG_MIME_TYPE_OF_ENCAPSULATED_DOCUMENT,
        VR::LO,
        "application/pdf",
    );
    // The instances the report is about: images in Referenced Image
    // Sequence, everything else in Referenced Instance Sequence — never one
    // instance in both.
    for (tag, referenced) in [
        (TAG_REFERENCED_IMAGE_SEQUENCE, r.referenced_images),
        (TAG_REFERENCED_INSTANCE_SEQUENCE, r.referenced_instances),
    ] {
        if !referenced.is_empty() {
            obj.put(DataElement::new(
                tag,
                VR::SQ,
                DicomValue::Sequence(DataSetSequence::from(reference_items(referenced))),
            ));
        }
    }
    let mut bytes = r.pdf.to_vec();
    if bytes.len() % 2 == 1 {
        bytes.push(0);
    }
    obj.put(DataElement::new(
        TAG_ENCAPSULATED_DOCUMENT,
        VR::OB,
        PrimitiveValue::U8(bytes.into()),
    ));
    obj.put(DataElement::new(
        TAG_ENCAPSULATED_DOCUMENT_LENGTH,
        VR::UL,
        PrimitiveValue::from(r.pdf.len() as u32),
    ));

    let meta = FileMetaTableBuilder::new()
        .media_storage_sop_class_uid(ENCAPSULATED_PDF_STORAGE)
        .media_storage_sop_instance_uid(&sop_uid)
        .transfer_syntax(EXPLICIT_VR_LE)
        .build()
        .map_err(|e| format!("file meta: {e}"))?;
    Ok(obj.with_exact_meta(meta))
}

/// One SOP Instance Reference Macro item per referenced instance.
fn reference_items(referenced: &[(String, String)]) -> Vec<InMemDicomObject> {
    referenced
        .iter()
        .map(|(class, sop)| {
            InMemDicomObject::from_element_iter([
                DataElement::new(
                    TAG_REFERENCED_SOP_CLASS_UID,
                    VR::UI,
                    PrimitiveValue::from(class.as_str()),
                ),
                DataElement::new(
                    TAG_REFERENCED_SOP_INSTANCE_UID,
                    VR::UI,
                    PrimitiveValue::from(sop.as_str()),
                ),
            ])
        })
        .collect()
}

fn put(obj: &mut InMemDicomObject, tag: Tag, vr: VR, value: &str) {
    obj.put(DataElement::new(tag, vr, PrimitiveValue::from(value)));
}

/// A random `2.25.` UID. Not derived from the run's `UidMapper`: there is no
/// original UID to map, and a seeded remap would give the same report UID on
/// every re-run of the same scope.
fn new_uid() -> String {
    format!("2.25.{}", uuid::Uuid::new_v4().as_u128())
}

#[cfg(test)]
mod tests {
    use super::*;
    use dicom_core::header::Header;
    use std::collections::HashSet;

    fn text(obj: &InMemDicomObject, tag: Tag) -> String {
        obj.element(tag)
            .ok()
            .and_then(|e| {
                e.to_str()
                    .ok()
                    .map(|s| s.trim_end_matches(['\0', ' ']).to_owned())
            })
            .unwrap_or_default()
    }

    /// Only de-identified values, as a written Strict instance carries them.
    fn header() -> InMemDicomObject {
        InMemDicomObject::from_element_iter(vec![
            DataElement::new(TAG_PATIENT_NAME, VR::PN, PrimitiveValue::from("SUBJ-001")),
            DataElement::new(TAG_PATIENT_ID, VR::LO, PrimitiveValue::from("SUBJ-001")),
            DataElement::new(
                TAG_STUDY_INSTANCE_UID,
                VR::UI,
                PrimitiveValue::from("2.25.42"),
            ),
            DataElement::new(TAG_STUDY_DATE, VR::DA, PrimitiveValue::from("19000101")),
            DataElement::new(
                TAG_PATIENT_IDENTITY_REMOVED,
                VR::CS,
                PrimitiveValue::from("YES"),
            ),
        ])
    }

    fn finished() -> chrono::DateTime<chrono::Local> {
        chrono::Local::now()
    }

    #[test]
    fn builds_a_valid_encapsulated_pdf() {
        let pdf = b"%PDF-1.4 odd!".to_vec();
        assert_eq!(pdf.len() % 2, 1);
        let header = header();
        let obj = build_report_instance(&ReportInstance {
            pdf: &pdf,
            header: &header,
            finished: finished(),
            referenced_images: &[],
            referenced_instances: &[],
        })
        .unwrap();

        let dir = std::env::temp_dir().join(format!("dcmb-report-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("report.dcm");
        crate::dicomhelper::write::write_atomic(&obj, &path).unwrap();
        let back = dicom_object::open_file(&path).unwrap();
        let _ = std::fs::remove_dir_all(&dir);

        assert_eq!(text(&back, TAG_SOP_CLASS_UID), ENCAPSULATED_PDF_STORAGE);
        assert_eq!(text(&back, TAG_MODALITY), "DOC");
        assert_eq!(
            text(&back, TAG_MIME_TYPE_OF_ENCAPSULATED_DOCUMENT),
            "application/pdf"
        );
        assert_eq!(text(&back, TAG_BURNED_IN_ANNOTATION), "NO");
        assert_eq!(text(&back, TAG_RECOGNIZABLE_VISUAL_FEATURES), "NO");
        assert!(
            back.element(TAG_REFERENCED_IMAGE_SEQUENCE).is_err()
                && back.element(TAG_REFERENCED_INSTANCE_SEQUENCE).is_err(),
            "nothing referenced, no sequence"
        );
        let length = back
            .element(TAG_ENCAPSULATED_DOCUMENT_LENGTH)
            .unwrap()
            .to_int::<u32>()
            .unwrap();
        assert_eq!(length as usize, pdf.len());
        let doc = back
            .element(TAG_ENCAPSULATED_DOCUMENT)
            .unwrap()
            .to_bytes()
            .unwrap();
        assert_eq!(doc.len(), pdf.len() + 1, "padded to even length");
        assert_eq!(&doc[..pdf.len()], &pdf[..]);
        assert_eq!(doc[pdf.len()], 0);

        let meta = back.meta();
        assert_eq!(
            meta.media_storage_sop_class_uid(),
            text(&back, TAG_SOP_CLASS_UID)
        );
        assert_eq!(
            meta.media_storage_sop_instance_uid(),
            text(&back, TAG_SOP_INSTANCE_UID)
        );
        assert!(text(&back, TAG_SOP_INSTANCE_UID).starts_with("2.25."));
        assert_ne!(
            text(&back, TAG_SERIES_INSTANCE_UID),
            text(&back, TAG_SOP_INSTANCE_UID)
        );
    }

    #[test]
    fn copies_identity_from_the_header() {
        let header = header();
        let obj = build_report_instance(&ReportInstance {
            pdf: b"%PDF",
            header: &header,
            finished: finished(),
            referenced_images: &[],
            referenced_instances: &[],
        })
        .unwrap();
        assert_eq!(text(&obj, TAG_PATIENT_NAME), "SUBJ-001");
        assert_eq!(text(&obj, TAG_PATIENT_ID), "SUBJ-001");
        assert_eq!(text(&obj, TAG_STUDY_INSTANCE_UID), "2.25.42");
        assert_eq!(text(&obj, TAG_STUDY_DATE), "19000101");
        assert_eq!(text(&obj, TAG_PATIENT_IDENTITY_REMOVED), "YES");
        // Type 2, absent from the header: present and empty.
        for (tag, _) in TYPE_2 {
            assert!(obj.element(*tag).is_ok(), "{tag} present");
        }
        assert_eq!(text(&obj, TAG_ACCESSION_NUMBER), "");
        assert_eq!(text(&obj, TAG_SPECIFIC_CHARACTER_SET), "ISO_IR 192");
    }

    #[test]
    fn a_header_without_a_study_is_refused() {
        let header = InMemDicomObject::from_element_iter(vec![DataElement::new(
            TAG_PATIENT_ID,
            VR::LO,
            PrimitiveValue::from("SUBJ-001"),
        )]);
        let err = build_report_instance(&ReportInstance {
            pdf: b"%PDF",
            header: &header,
            finished: finished(),
            referenced_images: &[],
            referenced_instances: &[],
        })
        .unwrap_err();
        assert!(err.contains("StudyInstanceUID"), "{err}");
    }

    #[test]
    fn header_takes_only_listed_tags() {
        let full = InMemDicomObject::from_element_iter(vec![
            DataElement::new(
                TAG_SOP_CLASS_UID,
                VR::UI,
                PrimitiveValue::from("1.2.840.10008.5.1.4.1.1.2"),
            ),
            DataElement::new(TAG_SOP_INSTANCE_UID, VR::UI, PrimitiveValue::from("2.25.1")),
            DataElement::new(TAG_MODALITY, VR::CS, PrimitiveValue::from("CT")),
            DataElement::new(Tag(0x0008, 0x0080), VR::LO, PrimitiveValue::from("Clinic")),
            DataElement::new(
                TAG_SERIES_INSTANCE_UID,
                VR::UI,
                PrimitiveValue::from("2.25.2"),
            ),
            DataElement::new(Tag(0x0028, 0x0010), VR::US, PrimitiveValue::from(2_u16)),
            DataElement::new(
                Tag(0x7FE0, 0x0010),
                VR::OW,
                PrimitiveValue::U8(vec![0u8; 8].into()),
            ),
        ])
        .into_iter()
        .chain(header())
        .collect::<Vec<_>>();
        let full = InMemDicomObject::from_element_iter(full);
        let listed: HashSet<Tag> = STUDY_HEADER_TAGS.iter().copied().collect();
        let picked = study_header(&full);
        for element in picked.iter() {
            assert!(listed.contains(&element.tag()), "{}", element.tag());
        }
        assert_eq!(picked.iter().count(), header().iter().count());
    }

    /// Images and other instances each go into their own sequence.
    #[test]
    fn references_images_and_instances_apart() {
        let header = header();
        let ct = "1.2.840.10008.5.1.4.1.1.2";
        let rs = "1.2.840.10008.5.1.4.1.1.481.3";
        let images = vec![
            (ct.to_owned(), "2.25.11".to_owned()),
            (ct.to_owned(), "2.25.12".to_owned()),
        ];
        let instances = vec![(rs.to_owned(), "2.25.13".to_owned())];
        let obj = build_report_instance(&ReportInstance {
            pdf: b"%PDF",
            header: &header,
            finished: finished(),
            referenced_images: &images,
            referenced_instances: &instances,
        })
        .unwrap();
        let refs = |tag: Tag| -> Vec<(String, String)> {
            obj.element(tag)
                .unwrap()
                .items()
                .unwrap()
                .iter()
                .map(|item| {
                    (
                        text(item, TAG_REFERENCED_SOP_CLASS_UID),
                        text(item, TAG_REFERENCED_SOP_INSTANCE_UID),
                    )
                })
                .collect()
        };
        assert_eq!(refs(TAG_REFERENCED_IMAGE_SEQUENCE), images);
        assert_eq!(refs(TAG_REFERENCED_INSTANCE_SEQUENCE), instances);
    }
}
