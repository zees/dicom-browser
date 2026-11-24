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
use dicom_dictionary_std::tags;
use dicom_object::{DefaultDicomObject, FileMetaTableBuilder, InMemDicomObject};

const TAG_ETHNIC_GROUP: Tag = Tag(0x0010, 0x2160);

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
    tags::SPECIFIC_CHARACTER_SET,
    // Patient
    tags::PATIENT_NAME,
    tags::PATIENT_ID,
    tags::ISSUER_OF_PATIENT_ID,
    tags::PATIENT_BIRTH_DATE,
    tags::PATIENT_BIRTH_TIME,
    tags::PATIENT_SEX,
    tags::QUALITY_CONTROL_SUBJECT,
    tags::OTHER_PATIENT_NAMES,
    tags::OTHER_PATIENT_I_DS_SEQUENCE,
    TAG_ETHNIC_GROUP,
    tags::PATIENT_SPECIES_DESCRIPTION,
    tags::PATIENT_SEX_NEUTERED,
    tags::PATIENT_BREED_DESCRIPTION,
    tags::PATIENT_COMMENTS,
    // General Study
    tags::STUDY_INSTANCE_UID,
    tags::STUDY_DATE,
    tags::STUDY_TIME,
    tags::STUDY_ID,
    tags::ACCESSION_NUMBER,
    tags::REFERRING_PHYSICIAN_NAME,
    tags::STUDY_DESCRIPTION,
    // Patient identity
    tags::PATIENT_IDENTITY_REMOVED,
    tags::DEIDENTIFICATION_METHOD,
    tags::DEIDENTIFICATION_METHOD_CODE_SEQUENCE,
];

/// Type-2 attributes of the copied modules: present in the instance, empty
/// when the header has none.
const TYPE_2: &[(Tag, VR)] = &[
    (tags::PATIENT_NAME, VR::PN),
    (tags::PATIENT_ID, VR::LO),
    (tags::PATIENT_BIRTH_DATE, VR::DA),
    (tags::PATIENT_SEX, VR::CS),
    (tags::STUDY_DATE, VR::DA),
    (tags::STUDY_TIME, VR::TM),
    (tags::STUDY_ID, VR::SH),
    (tags::ACCESSION_NUMBER, VR::SH),
    (tags::REFERRING_PHYSICIAN_NAME, VR::PN),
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
        .element_opt(tags::STUDY_INSTANCE_UID)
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
        .element_opt(tags::SPECIFIC_CHARACTER_SET)
        .ok()
        .flatten()
        .is_none()
    {
        put(&mut obj, tags::SPECIFIC_CHARACTER_SET, VR::CS, "ISO_IR 192");
    }

    let sop_uid = new_uid();
    let now = chrono::Local::now();
    let f = &r.finished;

    // SOP Common
    put(
        &mut obj,
        tags::SOP_CLASS_UID,
        VR::UI,
        ENCAPSULATED_PDF_STORAGE,
    );
    put(&mut obj, tags::SOP_INSTANCE_UID, VR::UI, &sop_uid);
    put(
        &mut obj,
        tags::INSTANCE_CREATION_DATE,
        VR::DA,
        &now.format("%Y%m%d").to_string(),
    );
    put(
        &mut obj,
        tags::INSTANCE_CREATION_TIME,
        VR::TM,
        &now.format("%H%M%S").to_string(),
    );
    // Encapsulated Document Series
    put(&mut obj, tags::MODALITY, VR::CS, "DOC");
    put(&mut obj, tags::SERIES_INSTANCE_UID, VR::UI, &new_uid());
    put(&mut obj, tags::SERIES_NUMBER, VR::IS, REPORT_SERIES_NUMBER);
    put(
        &mut obj,
        tags::SERIES_DESCRIPTION,
        VR::LO,
        REPORT_SERIES_DESCRIPTION,
    );
    // General Equipment, SC Equipment
    put(&mut obj, tags::MANUFACTURER, VR::LO, "dicom-browser");
    put(
        &mut obj,
        tags::SOFTWARE_VERSIONS,
        VR::LO,
        env!("CARGO_PKG_VERSION"),
    );
    put(&mut obj, tags::CONVERSION_TYPE, VR::CS, "WSD");
    // Encapsulated Document. The content date is the real run time, not
    // shifted: it is not a patient date (plan-64 §3).
    put(&mut obj, tags::INSTANCE_NUMBER, VR::IS, "1");
    put(
        &mut obj,
        tags::CONTENT_DATE,
        VR::DA,
        &f.format("%Y%m%d").to_string(),
    );
    put(
        &mut obj,
        tags::CONTENT_TIME,
        VR::TM,
        &f.format("%H%M%S").to_string(),
    );
    put(
        &mut obj,
        tags::ACQUISITION_DATE_TIME,
        VR::DT,
        &f.format("%Y%m%d%H%M%S%z").to_string(),
    );
    // True only because the embedded report names no patient; the test
    // `embedded_report_names_no_patient` keeps it true.
    put(&mut obj, tags::BURNED_IN_ANNOTATION, VR::CS, "NO");
    // A text document: no face, nothing else to recognise anyone by.
    put(&mut obj, tags::RECOGNIZABLE_VISUAL_FEATURES, VR::CS, "NO");
    put(
        &mut obj,
        tags::DOCUMENT_TITLE,
        VR::ST,
        REPORT_DOCUMENT_TITLE,
    );
    // Type 2, and no standard code fits: empty rather than made up.
    obj.put(DataElement::new(
        tags::CONCEPT_NAME_CODE_SEQUENCE,
        VR::SQ,
        DicomValue::Sequence(DataSetSequence::from(Vec::<InMemDicomObject>::new())),
    ));
    put(
        &mut obj,
        tags::MIME_TYPE_OF_ENCAPSULATED_DOCUMENT,
        VR::LO,
        "application/pdf",
    );
    // The instances the report is about: images in Referenced Image
    // Sequence, everything else in Referenced Instance Sequence — never one
    // instance in both.
    for (tag, referenced) in [
        (tags::REFERENCED_IMAGE_SEQUENCE, r.referenced_images),
        (tags::REFERENCED_INSTANCE_SEQUENCE, r.referenced_instances),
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
        tags::ENCAPSULATED_DOCUMENT,
        VR::OB,
        PrimitiveValue::U8(bytes.into()),
    ));
    obj.put(DataElement::new(
        tags::ENCAPSULATED_DOCUMENT_LENGTH,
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
                    tags::REFERENCED_SOP_CLASS_UID,
                    VR::UI,
                    PrimitiveValue::from(class.as_str()),
                ),
                DataElement::new(
                    tags::REFERENCED_SOP_INSTANCE_UID,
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
            DataElement::new(tags::PATIENT_NAME, VR::PN, PrimitiveValue::from("SUBJ-001")),
            DataElement::new(tags::PATIENT_ID, VR::LO, PrimitiveValue::from("SUBJ-001")),
            DataElement::new(
                tags::STUDY_INSTANCE_UID,
                VR::UI,
                PrimitiveValue::from("2.25.42"),
            ),
            DataElement::new(tags::STUDY_DATE, VR::DA, PrimitiveValue::from("19000101")),
            DataElement::new(
                tags::PATIENT_IDENTITY_REMOVED,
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

        assert_eq!(text(&back, tags::SOP_CLASS_UID), ENCAPSULATED_PDF_STORAGE);
        assert_eq!(text(&back, tags::MODALITY), "DOC");
        assert_eq!(
            text(&back, tags::MIME_TYPE_OF_ENCAPSULATED_DOCUMENT),
            "application/pdf"
        );
        assert_eq!(text(&back, tags::BURNED_IN_ANNOTATION), "NO");
        assert_eq!(text(&back, tags::RECOGNIZABLE_VISUAL_FEATURES), "NO");
        assert!(
            back.element(tags::REFERENCED_IMAGE_SEQUENCE).is_err()
                && back.element(tags::REFERENCED_INSTANCE_SEQUENCE).is_err(),
            "nothing referenced, no sequence"
        );
        let length = back
            .element(tags::ENCAPSULATED_DOCUMENT_LENGTH)
            .unwrap()
            .to_int::<u32>()
            .unwrap();
        assert_eq!(length as usize, pdf.len());
        let doc = back
            .element(tags::ENCAPSULATED_DOCUMENT)
            .unwrap()
            .to_bytes()
            .unwrap();
        assert_eq!(doc.len(), pdf.len() + 1, "padded to even length");
        assert_eq!(&doc[..pdf.len()], &pdf[..]);
        assert_eq!(doc[pdf.len()], 0);

        let meta = back.meta();
        assert_eq!(
            meta.media_storage_sop_class_uid(),
            text(&back, tags::SOP_CLASS_UID)
        );
        assert_eq!(
            meta.media_storage_sop_instance_uid(),
            text(&back, tags::SOP_INSTANCE_UID)
        );
        assert!(text(&back, tags::SOP_INSTANCE_UID).starts_with("2.25."));
        assert_ne!(
            text(&back, tags::SERIES_INSTANCE_UID),
            text(&back, tags::SOP_INSTANCE_UID)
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
        assert_eq!(text(&obj, tags::PATIENT_NAME), "SUBJ-001");
        assert_eq!(text(&obj, tags::PATIENT_ID), "SUBJ-001");
        assert_eq!(text(&obj, tags::STUDY_INSTANCE_UID), "2.25.42");
        assert_eq!(text(&obj, tags::STUDY_DATE), "19000101");
        assert_eq!(text(&obj, tags::PATIENT_IDENTITY_REMOVED), "YES");
        // Type 2, absent from the header: present and empty.
        for (tag, _) in TYPE_2 {
            assert!(obj.element(*tag).is_ok(), "{tag} present");
        }
        assert_eq!(text(&obj, tags::ACCESSION_NUMBER), "");
        assert_eq!(text(&obj, tags::SPECIFIC_CHARACTER_SET), "ISO_IR 192");
    }

    #[test]
    fn a_header_without_a_study_is_refused() {
        let header = InMemDicomObject::from_element_iter(vec![DataElement::new(
            tags::PATIENT_ID,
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
                tags::SOP_CLASS_UID,
                VR::UI,
                PrimitiveValue::from("1.2.840.10008.5.1.4.1.1.2"),
            ),
            DataElement::new(
                tags::SOP_INSTANCE_UID,
                VR::UI,
                PrimitiveValue::from("2.25.1"),
            ),
            DataElement::new(tags::MODALITY, VR::CS, PrimitiveValue::from("CT")),
            DataElement::new(
                tags::INSTITUTION_NAME,
                VR::LO,
                PrimitiveValue::from("Clinic"),
            ),
            DataElement::new(
                tags::SERIES_INSTANCE_UID,
                VR::UI,
                PrimitiveValue::from("2.25.2"),
            ),
            DataElement::new(tags::ROWS, VR::US, PrimitiveValue::from(2_u16)),
            DataElement::new(
                tags::PIXEL_DATA,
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
                        text(item, tags::REFERENCED_SOP_CLASS_UID),
                        text(item, tags::REFERENCED_SOP_INSTANCE_UID),
                    )
                })
                .collect()
        };
        assert_eq!(refs(tags::REFERENCED_IMAGE_SEQUENCE), images);
        assert_eq!(refs(tags::REFERENCED_INSTANCE_SEQUENCE), instances);
    }
}
