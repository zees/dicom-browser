//! Binary values: export to and import from files (plan-55 section 8.2).

use std::path::PathBuf;

use dicom_core::header::Header;
use dicom_core::value::{PrimitiveValue, Value};
use dicom_core::{DataElement, Tag, VR};
use dicom_object::InMemDicomObject;

use super::super::AttributeEditorDialog;
use super::tag_label;
use crate::dicomhelper::dicom_edit::{
    AttrPath, EditOp, dataset_at, dictionary_keyword, element_at,
};

const TAG_PIXEL_DATA: Tag = Tag(0x7FE0, 0x0010);
const TAG_ROWS: Tag = Tag(0x0028, 0x0010);
const TAG_COLUMNS: Tag = Tag(0x0028, 0x0011);
const TAG_SAMPLES_PER_PIXEL: Tag = Tag(0x0028, 0x0002);
const TAG_BITS_ALLOCATED: Tag = Tag(0x0028, 0x0100);
const TAG_NUMBER_OF_FRAMES: Tag = Tag(0x0028, 0x0008);
const TAG_ENCAPSULATED_DOCUMENT: Tag = Tag(0x0042, 0x0011);
const TAG_MIME_TYPE: Tag = Tag(0x0042, 0x0012);

impl AttributeEditorDialog {
    /// Write a value's raw bytes to a file (plan-55 §8.2). A read: available
    /// in read-only viewers too.
    pub(super) fn export_value(&mut self, path: &AttrPath) {
        let Some(f) = &self.file else { return };
        let Some(elem) = element_at(&f.obj, path) else {
            return;
        };
        let tag = elem.tag();
        let ext = if tag == TAG_ENCAPSULATED_DOCUMENT {
            let mime = dataset_at(&f.obj, &path.items)
                .and_then(|ds| ds.get(TAG_MIME_TYPE))
                .and_then(|e| e.value().to_str().ok().map(|s| s.trim().to_owned()))
                .unwrap_or_default();
            extension_for_mime(&mime)
        } else {
            "bin"
        };
        let keyword = dictionary_keyword(tag).unwrap_or("value");
        let Some(dest) = rfd::FileDialog::new()
            .set_title("Export value")
            .set_file_name(format!("{keyword}.{ext}"))
            .save_file()
        else {
            return;
        };
        let result: Result<String, String> = match elem.value() {
            Value::Primitive(pv) => std::fs::write(&dest, pv.to_bytes())
                .map(|_| {
                    format!(
                        "Exported {} bytes to {}.",
                        pv.calculate_byte_len(),
                        dest.display()
                    )
                })
                .map_err(|e| e.to_string()),
            Value::PixelSequence(seq) => {
                // One file per fragment: `<stem>_0001.<ext>`.
                let stem = dest
                    .file_stem()
                    .map(|s| s.to_string_lossy().into_owned())
                    .unwrap_or_default();
                let ext = dest
                    .extension()
                    .map(|s| s.to_string_lossy().into_owned())
                    .unwrap_or_else(|| "bin".into());
                let dir = dest.parent().map(PathBuf::from).unwrap_or_default();
                let mut written = 0usize;
                let mut error = None;
                for (i, frag) in seq.fragments().iter().enumerate() {
                    let p = dir.join(format!("{stem}_{:04}.{ext}", i + 1));
                    if let Err(e) = std::fs::write(&p, frag) {
                        error = Some(e.to_string());
                        break;
                    }
                    written += 1;
                }
                match error {
                    Some(e) => Err(e),
                    None => Ok(format!(
                        "Exported {written} fragment(s) next to {}.",
                        dest.display()
                    )),
                }
            }
            Value::Sequence(_) => Err("a sequence has no binary value".to_owned()),
        };
        match result {
            Ok(msg) => self.set_status(msg, false),
            Err(e) => self.set_status(format!("Export failed: {e}"), true),
        }
    }

    /// Replace a binary value with a file's bytes (plan-55 §8.2).
    pub(super) fn import_value(&mut self, path: &AttrPath) {
        let Some(f) = &self.file else { return };
        let Some(elem) = element_at(&f.obj, path) else {
            return;
        };
        let tag = elem.tag();
        let vr = elem.vr();
        if matches!(elem.value(), Value::PixelSequence(_)) {
            self.set_status(
                "Replacing encapsulated (compressed) Pixel Data is not supported.",
                true,
            );
            return;
        }
        let Some(src) = rfd::FileDialog::new()
            .set_title("Replace value from file")
            .pick_file()
        else {
            return;
        };
        let mut bytes = match std::fs::read(&src) {
            Ok(b) => b,
            Err(e) => {
                self.set_status(format!("Reading {} failed: {e}", src.display()), true);
                return;
            }
        };
        let mut notes: Vec<String> = Vec::new();
        let value = match vr {
            VR::OB | VR::UN => {
                if bytes.len() % 2 == 1 {
                    bytes.push(0);
                    notes.push("padded to even length".to_owned());
                }
                PrimitiveValue::U8(bytes.into())
            }
            VR::OW | VR::OL | VR::OV | VR::OF | VR::OD => {
                let width = match vr {
                    VR::OW => 2,
                    VR::OL | VR::OF => 4,
                    _ => 8,
                };
                if bytes.len() % width != 0 {
                    self.set_status(
                        format!(
                            "{} bytes is not a whole number of {vr} words ({width} bytes).",
                            bytes.len()
                        ),
                        true,
                    );
                    return;
                }
                let chunks = bytes.chunks_exact(width);
                match vr {
                    VR::OW => PrimitiveValue::U16(
                        chunks.map(|c| u16::from_le_bytes([c[0], c[1]])).collect(),
                    ),
                    VR::OL => PrimitiveValue::U32(
                        chunks
                            .map(|c| u32::from_le_bytes(c.try_into().unwrap()))
                            .collect(),
                    ),
                    VR::OF => PrimitiveValue::F32(
                        chunks
                            .map(|c| f32::from_le_bytes(c.try_into().unwrap()))
                            .collect(),
                    ),
                    VR::OD => PrimitiveValue::F64(
                        chunks
                            .map(|c| f64::from_le_bytes(c.try_into().unwrap()))
                            .collect(),
                    ),
                    _ => PrimitiveValue::U64(
                        chunks
                            .map(|c| u64::from_le_bytes(c.try_into().unwrap()))
                            .collect(),
                    ),
                }
            }
            other => {
                self.set_status(format!("VR {other} is not a binary VR."), true);
                return;
            }
        };
        if tag == TAG_PIXEL_DATA
            && path.items.is_empty()
            && let Some(expected) = expected_pixel_bytes(&f.obj)
            && expected != value.calculate_byte_len()
        {
            notes.push(format!(
                "⚠ {} bytes, but Rows × Columns × Samples × Frames × BitsAllocated/8 = {expected}",
                value.calculate_byte_len()
            ));
        }
        if tag == TAG_ENCAPSULATED_DOCUMENT {
            let mime = dataset_at(&f.obj, &path.items)
                .and_then(|ds| ds.get(TAG_MIME_TYPE))
                .and_then(|e| e.value().to_str().ok().map(|s| s.trim().to_owned()))
                .unwrap_or_default();
            let file_ext = src
                .extension()
                .map(|e| e.to_string_lossy().to_lowercase())
                .unwrap_or_default();
            if !file_ext.is_empty() && extension_for_mime(&mime) != file_ext {
                notes.push(format!(
                    "⚠ the file is .{file_ext}, but MIMETypeOfEncapsulatedDocument is `{mime}` (left unchanged)"
                ));
            }
        }
        let len = value.calculate_byte_len();
        let element = DataElement::new(tag, vr, value);
        let note = if notes.is_empty() {
            String::new()
        } else {
            format!(" ({})", notes.join("; "))
        };
        self.do_edit(
            EditOp::Put {
                dataset: path.items.clone(),
                element,
            },
            &format!(
                "Replaced {} with {len} bytes from {}{note}.",
                tag_label(tag),
                src.display()
            ),
        );
    }
}

/// `Rows × Columns × SamplesPerPixel × NumberOfFrames × BitsAllocated / 8`.
fn expected_pixel_bytes(obj: &InMemDicomObject) -> Option<usize> {
    let int = |tag: Tag| -> Option<usize> {
        obj.get(tag)?
            .value()
            .to_str()
            .ok()?
            .trim()
            .parse::<usize>()
            .ok()
    };
    let frames = int(TAG_NUMBER_OF_FRAMES).unwrap_or(1).max(1);
    Some(
        int(TAG_ROWS)?
            * int(TAG_COLUMNS)?
            * int(TAG_SAMPLES_PER_PIXEL).unwrap_or(1)
            * frames
            * int(TAG_BITS_ALLOCATED)?
            / 8,
    )
}

fn extension_for_mime(mime: &str) -> &'static str {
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
