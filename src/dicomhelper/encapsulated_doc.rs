//! Encapsulated documents: pulling the PDF out of an Encapsulated PDF instance
//! (plan-63 §2).
//!
//! Pure and egui-free. The bytes are taken as stored, minus the even-length pad
//! the `OB` value carries; nothing here parses the PDF itself — that is the
//! renderer's job (`model::pdf_doc`), and the system viewer's for anything the
//! preview cannot show.

use dicom_core::Tag;
use dicom_core::value::Value;
use dicom_object::InMemDicomObject;
use log::{debug, warn};

const TAG_SOP_CLASS_UID: Tag = Tag(0x0008, 0x0016);
const TAG_CODE_MEANING: Tag = Tag(0x0008, 0x0104);
const TAG_BURNED_IN_ANNOTATION: Tag = Tag(0x0028, 0x0301);
const TAG_CONCEPT_NAME_CODE_SEQUENCE: Tag = Tag(0x0040, 0xA043);
const TAG_DOCUMENT_TITLE: Tag = Tag(0x0042, 0x0010);
const TAG_ENCAPSULATED_DOCUMENT: Tag = Tag(0x0042, 0x0011);
const TAG_MIME_TYPE: Tag = Tag(0x0042, 0x0012);
const TAG_ENCAPSULATED_DOCUMENT_LENGTH: Tag = Tag(0x0042, 0x0015);

pub const ENCAPSULATED_PDF_STORAGE: &str = "1.2.840.10008.5.1.4.1.1.104.1";
pub const PDF_MIME: &str = "application/pdf";

/// How far into the document the `%PDF-` header may start. The PDF spec allows
/// junk before it, and readers look within the first KiB.
const HEADER_WINDOW: usize = 1024;

/// The PDF carried by an Encapsulated PDF instance, with the attributes the
/// preview shows around it.
#[derive(Clone, Debug)]
pub struct EncapsulatedPdf {
    pub bytes: std::sync::Arc<Vec<u8>>,
    /// *DocumentTitle*, trimmed; empty when the instance has none.
    pub title: String,
    /// Code meaning of the first *ConceptNameCodeSequence* item.
    pub concept: Option<String>,
    pub burned_in_annotation: Option<bool>,
    /// Oddities that did not stop extraction (wrong MIME type, no `%PDF-`
    /// header, a length attribute that does not fit), for the tab header.
    pub warnings: Vec<String>,
}

/// Whether an instance is an Encapsulated PDF: by SOP Class first, then by
/// MIME type. The modality is not consulted — `DOC` is typical, but `OT`, `SR`
/// and empty values occur.
pub fn is_encapsulated_pdf(sop_class_uid: &str, mime: Option<&str>) -> bool {
    sop_class_uid.trim_end_matches('\0').trim() == ENCAPSULATED_PDF_STORAGE
        || mime.is_some_and(|m| m.trim().eq_ignore_ascii_case(PDF_MIME))
}

/// [`is_encapsulated_pdf`] on a whole object.
pub fn object_is_encapsulated_pdf(obj: &InMemDicomObject) -> bool {
    let sop_class = prim_str(obj, TAG_SOP_CLASS_UID).unwrap_or_default();
    is_encapsulated_pdf(&sop_class, prim_str(obj, TAG_MIME_TYPE).as_deref())
}

/// Take the PDF out of an Encapsulated PDF instance (plan-63 §2).
///
/// The value is truncated to *EncapsulatedDocumentLength* when that fits;
/// otherwise a single trailing `0x00` pad byte is stripped. Nothing beyond
/// that is trimmed: a PDF may legitimately end in whitespace after `%%EOF`.
/// A missing or empty document is the only error.
pub fn extract_pdf(obj: &InMemDicomObject) -> Result<EncapsulatedPdf, String> {
    let mut warnings = Vec::new();

    match prim_str(obj, TAG_MIME_TYPE) {
        Some(m) if m.eq_ignore_ascii_case(PDF_MIME) => {}
        Some(m) => {
            warn!("[PDF] MIME type of encapsulated document is '{m}', not {PDF_MIME}");
            warnings.push(format!("MIME type is '{m}', not {PDF_MIME}."));
        }
        None => debug!("[PDF] no MIME type of encapsulated document"),
    }

    let elem = obj
        .get(TAG_ENCAPSULATED_DOCUMENT)
        .ok_or_else(|| "The instance carries no encapsulated document.".to_owned())?;
    let mut bytes = match elem.value() {
        Value::Primitive(pv) => pv.to_bytes().into_owned(),
        // Not valid for (0042,0011), but some writers do it; the fragments
        // concatenated are the document.
        Value::PixelSequence(seq) => {
            warnings.push("The document is stored as fragments.".to_owned());
            seq.fragments().concat()
        }
        Value::Sequence(_) => {
            return Err("The encapsulated document is a sequence, not bytes.".to_owned());
        }
    };
    if bytes.is_empty() {
        return Err("The encapsulated document is empty.".to_owned());
    }

    let length =
        prim_str(obj, TAG_ENCAPSULATED_DOCUMENT_LENGTH).and_then(|s| s.parse::<usize>().ok());
    match length {
        Some(n) if n > 0 && n <= bytes.len() => bytes.truncate(n),
        Some(n) => {
            warn!(
                "[PDF] EncapsulatedDocumentLength {n} does not fit the {}-byte value",
                bytes.len()
            );
            warnings.push(format!(
                "Encapsulated document length {n} does not match the {} stored bytes.",
                bytes.len()
            ));
            strip_pad(&mut bytes);
        }
        None => {
            debug!("[PDF] no EncapsulatedDocumentLength; stripping the pad byte only");
            strip_pad(&mut bytes);
        }
    }

    if !has_pdf_header(&bytes) {
        warn!("[PDF] no %PDF- header within the first {HEADER_WINDOW} bytes");
        warnings.push("The document has no %PDF- header.".to_owned());
    }

    let title = prim_str(obj, TAG_DOCUMENT_TITLE).unwrap_or_else(|| {
        debug!("[PDF] no DocumentTitle");
        String::new()
    });
    let concept = obj
        .get(TAG_CONCEPT_NAME_CODE_SEQUENCE)
        .and_then(|e| e.items())
        .and_then(|items| items.first())
        .and_then(|item| prim_str(item, TAG_CODE_MEANING));
    let burned_in_annotation = prim_str(obj, TAG_BURNED_IN_ANNOTATION).and_then(|s| {
        match s.to_ascii_uppercase().as_str() {
            "YES" => Some(true),
            "NO" => Some(false),
            _ => None,
        }
    });

    Ok(EncapsulatedPdf {
        bytes: std::sync::Arc::new(bytes),
        title,
        concept,
        burned_in_annotation,
        warnings,
    })
}

/// `<DocumentTitle>.pdf`, sanitised for the file system; the SOP Instance UID
/// when there is no usable title.
pub fn pdf_file_name(pdf: &EncapsulatedPdf, sop_uid: &str) -> String {
    let stem = sanitize_stem(&pdf.title);
    let stem = if stem.is_empty() {
        sanitize_stem(sop_uid)
    } else {
        stem
    };
    let stem = if stem.is_empty() {
        "document".to_owned()
    } else {
        stem
    };
    format!("{stem}.pdf")
}

/// The file-name extension for an encapsulated document's MIME type.
pub fn extension_for_mime(mime: &str) -> &'static str {
    match mime.to_ascii_lowercase().as_str() {
        "application/pdf" => "pdf",
        "text/xml" | "application/xml" => "xml",
        "model/stl" | "application/sla" => "stl",
        "model/obj" => "obj",
        "model/mtl" => "mtl",
        "text/plain" => "txt",
        "application/json" => "json",
        _ => "bin",
    }
}

/// Longest stem kept, in characters: well inside every file system's limit,
/// with room for the clash suffix and the directory.
const MAX_STEM_CHARS: usize = 100;

/// Make `raw` safe as a file-name stem on Windows and Unix: path separators,
/// the characters Windows forbids and control characters become `_`, trailing
/// dots and spaces go (Windows drops them silently), and a reserved device
/// name (`CON`, `COM1`, …) gets a leading `_`.
fn sanitize_stem(raw: &str) -> String {
    let mapped: String = raw
        .trim()
        .chars()
        .map(|c| match c {
            '/' | '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|' => '_',
            c if c.is_control() => '_',
            c => c,
        })
        .take(MAX_STEM_CHARS)
        .collect();
    let trimmed = mapped.trim_end_matches(['.', ' ']).trim_start();
    if trimmed.chars().all(|c| c == '_') && !trimmed.is_empty() && raw.trim() != trimmed {
        // Nothing but replaced characters: no information left worth a name.
        return String::new();
    }
    if is_reserved_windows_name(trimmed) {
        format!("_{trimmed}")
    } else {
        trimmed.to_owned()
    }
}

fn is_reserved_windows_name(stem: &str) -> bool {
    // The reservation applies to the part before the first dot too
    // (`CON.txt` is as bad as `CON`).
    let base = stem.split('.').next().unwrap_or("").trim_end();
    let upper = base.to_ascii_uppercase();
    match upper.as_str() {
        "CON" | "PRN" | "AUX" | "NUL" => true,
        _ => {
            (upper.starts_with("COM") || upper.starts_with("LPT"))
                && upper.len() == 4
                && upper.as_bytes()[3].is_ascii_digit()
                && upper.as_bytes()[3] != b'0'
        }
    }
}

fn strip_pad(bytes: &mut Vec<u8>) {
    if bytes.len() > 1 && bytes.last() == Some(&0) {
        bytes.pop();
    }
}

fn has_pdf_header(bytes: &[u8]) -> bool {
    let window = &bytes[..bytes.len().min(HEADER_WINDOW)];
    window.windows(5).any(|w| w == b"%PDF-")
}

fn prim_str(obj: &InMemDicomObject, tag: Tag) -> Option<String> {
    let s = obj.get(tag)?.value().to_str().ok()?;
    let s = s.trim_end_matches('\0').trim();
    (!s.is_empty()).then(|| s.to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;
    use dicom_core::value::{DataSetSequence, PrimitiveValue};
    use dicom_core::{DataElement, VR};

    const PDF: &[u8] = b"%PDF-1.7\n%stub\n%%EOF\n";

    fn obj_with(doc: Option<&[u8]>, length: Option<&str>, mime: Option<&str>) -> InMemDicomObject {
        let mut obj = InMemDicomObject::new_empty();
        obj.put(DataElement::new(
            TAG_SOP_CLASS_UID,
            VR::UI,
            PrimitiveValue::from(ENCAPSULATED_PDF_STORAGE),
        ));
        if let Some(doc) = doc {
            obj.put(DataElement::new(
                TAG_ENCAPSULATED_DOCUMENT,
                VR::OB,
                PrimitiveValue::from(doc.to_vec()),
            ));
        }
        if let Some(len) = length {
            obj.put(DataElement::new(
                TAG_ENCAPSULATED_DOCUMENT_LENGTH,
                VR::UL,
                PrimitiveValue::from(len),
            ));
        }
        if let Some(mime) = mime {
            obj.put(DataElement::new(
                TAG_MIME_TYPE,
                VR::LO,
                PrimitiveValue::from(mime),
            ));
        }
        obj
    }

    fn padded(doc: &[u8]) -> Vec<u8> {
        let mut v = doc.to_vec();
        if v.len() % 2 == 1 {
            v.push(0);
        }
        v
    }

    fn pdf_named(title: &str) -> EncapsulatedPdf {
        EncapsulatedPdf {
            bytes: std::sync::Arc::new(Vec::new()),
            title: title.to_owned(),
            concept: None,
            burned_in_annotation: None,
            warnings: Vec::new(),
        }
    }

    #[test]
    fn detects_by_sop_class_then_mime() {
        assert!(is_encapsulated_pdf(ENCAPSULATED_PDF_STORAGE, None));
        assert!(is_encapsulated_pdf("1.2.840.10008.5.1.4.1.1.104.1\0", None));
        assert!(is_encapsulated_pdf("1.2.3", Some("Application/PDF ")));
        assert!(!is_encapsulated_pdf("1.2.840.10008.5.1.4.1.1.104.2", None));
        assert!(!is_encapsulated_pdf("1.2.3", Some("text/xml")));
    }

    #[test]
    fn odd_length_with_pad_and_length_attribute_truncates_exactly() {
        assert_eq!(PDF.len() % 2, 1);
        let len = PDF.len().to_string();
        let obj = obj_with(Some(&padded(PDF)), Some(&len), Some(PDF_MIME));
        let pdf = extract_pdf(&obj).unwrap();
        assert_eq!(pdf.bytes.as_slice(), PDF);
        assert!(pdf.warnings.is_empty(), "{:?}", pdf.warnings);
    }

    #[test]
    fn odd_length_without_length_attribute_strips_one_pad_byte() {
        let obj = obj_with(Some(&padded(PDF)), None, Some(PDF_MIME));
        assert_eq!(extract_pdf(&obj).unwrap().bytes.as_slice(), PDF);
    }

    #[test]
    fn even_length_keeps_trailing_whitespace() {
        let doc = b"%PDF-1.7\n%%EOF\n  \n";
        assert_eq!(doc.len() % 2, 0);
        let obj = obj_with(Some(doc), None, Some(PDF_MIME));
        assert_eq!(extract_pdf(&obj).unwrap().bytes.as_slice(), doc);
    }

    #[test]
    fn a_wrong_length_attribute_warns_and_falls_back_to_the_pad_rule() {
        let obj = obj_with(Some(&padded(PDF)), Some("99999"), Some(PDF_MIME));
        let pdf = extract_pdf(&obj).unwrap();
        assert_eq!(pdf.bytes.as_slice(), PDF);
        assert_eq!(pdf.warnings.len(), 1);
    }

    #[test]
    fn a_wrong_mime_type_warns_but_extracts() {
        let obj = obj_with(Some(&padded(PDF)), None, Some("text/plain"));
        let pdf = extract_pdf(&obj).unwrap();
        assert_eq!(pdf.bytes.as_slice(), PDF);
        assert!(pdf.warnings.iter().any(|w| w.contains("MIME")));
    }

    #[test]
    fn no_document_and_an_empty_document_are_errors() {
        assert!(extract_pdf(&obj_with(None, None, Some(PDF_MIME))).is_err());
        assert!(extract_pdf(&obj_with(Some(&[]), None, Some(PDF_MIME))).is_err());
    }

    #[test]
    fn a_missing_header_warns_but_extracts() {
        let obj = obj_with(Some(b"not a pdf at all"), None, Some(PDF_MIME));
        let pdf = extract_pdf(&obj).unwrap();
        assert!(pdf.warnings.iter().any(|w| w.contains("%PDF-")));
    }

    #[test]
    fn reads_title_concept_and_burned_in_annotation() {
        let mut obj = obj_with(Some(&padded(PDF)), None, Some(PDF_MIME));
        obj.put(DataElement::new(
            TAG_DOCUMENT_TITLE,
            VR::ST,
            PrimitiveValue::from("Treatment Summary "),
        ));
        obj.put(DataElement::new(
            TAG_BURNED_IN_ANNOTATION,
            VR::CS,
            PrimitiveValue::from("YES"),
        ));
        let mut item = InMemDicomObject::new_empty();
        item.put(DataElement::new(
            TAG_CODE_MEANING,
            VR::LO,
            PrimitiveValue::from("Radiotherapy report"),
        ));
        obj.put(DataElement::new(
            TAG_CONCEPT_NAME_CODE_SEQUENCE,
            VR::SQ,
            DataSetSequence::from(vec![item]),
        ));
        let pdf = extract_pdf(&obj).unwrap();
        assert_eq!(pdf.title, "Treatment Summary");
        assert_eq!(pdf.concept.as_deref(), Some("Radiotherapy report"));
        assert_eq!(pdf.burned_in_annotation, Some(true));
    }

    #[test]
    fn file_name_uses_the_title() {
        assert_eq!(
            pdf_file_name(&pdf_named("Treatment Summary"), "1.2.3"),
            "Treatment Summary.pdf"
        );
    }

    #[test]
    fn file_name_replaces_separators_and_forbidden_characters() {
        assert_eq!(
            pdf_file_name(&pdf_named("QA 2026/10: a\\b*?"), "1.2.3"),
            "QA 2026_10_ a_b__.pdf"
        );
        assert_eq!(
            pdf_file_name(&pdf_named("report. . "), "1.2.3"),
            "report.pdf"
        );
    }

    #[test]
    fn file_name_escapes_reserved_windows_names() {
        assert_eq!(pdf_file_name(&pdf_named("CON"), "1.2.3"), "_CON.pdf");
        assert_eq!(pdf_file_name(&pdf_named("com1"), "1.2.3"), "_com1.pdf");
        assert_eq!(
            pdf_file_name(&pdf_named("NUL.txt"), "1.2.3"),
            "_NUL.txt.pdf"
        );
        assert_eq!(pdf_file_name(&pdf_named("COM0"), "1.2.3"), "COM0.pdf");
        assert_eq!(pdf_file_name(&pdf_named("Console"), "1.2.3"), "Console.pdf");
    }

    #[test]
    fn file_name_falls_back_to_the_sop_uid() {
        assert_eq!(pdf_file_name(&pdf_named(""), "1.2.3"), "1.2.3.pdf");
        assert_eq!(pdf_file_name(&pdf_named("  "), "1.2.3"), "1.2.3.pdf");
        assert_eq!(pdf_file_name(&pdf_named("///"), "1.2.3"), "1.2.3.pdf");
        assert_eq!(pdf_file_name(&pdf_named(""), ""), "document.pdf");
    }

    #[test]
    fn file_name_is_capped() {
        let long = "x".repeat(500);
        let name = pdf_file_name(&pdf_named(&long), "1.2.3");
        assert_eq!(name.chars().count(), MAX_STEM_CHARS + 4);
    }
}
