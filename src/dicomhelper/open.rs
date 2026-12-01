//! Lenient DICOM file opening for "dumped DICOM message" files.
//!
//! `dicom-object`'s `open_file`/`from_reader` always parse a File Meta
//! Information group (group 0002) before the data set, and — under the default
//! [`ReadPreamble::Auto`] — unconditionally skip 128 bytes whenever the "DICM"
//! magic is found at neither offset 0 nor offset 128 (see `detect_preamble` in
//! `dicom-object`). That makes two common dump shapes fail with *"Could not
//! parse meta group data set"*:
//!
//! * a file meta group written **without** the 128-byte preamble and "DICM"
//!   magic — `Auto` skips 128 bytes and reads garbage, but [`ReadPreamble::Never`]
//!   reads it correctly; and
//! * a **bare data set** with no file meta group at all — the transfer syntax
//!   must be supplied explicitly.
//!
//! These helpers try, in order: standard Part-10 (`Auto`), a preamble-less file
//! meta group (`Never`), and finally a headerless data set whose transfer syntax
//! is sniffed (Explicit vs Implicit VR Little Endian), with a minimal file meta
//! group synthesised so callers still receive a normal [`DefaultDicomObject`].
//!
//! The headerless tier is the one that sees non-DICOM files — a folder scan
//! offers it every file that failed the other two. dicom-rs allocates a value's
//! declared length before reading it, so a file read as a data set by mistake
//! can demand gigabytes: `SQLite format 3` read as Implicit VR declares a
//! 1.7 GB first element. [`plausible_first_element`] turns such files away
//! before dicom-rs sees them.

use std::fs::File;
use std::io::{BufReader, Read};
use std::path::Path;

use dicom_core::Tag;
use dicom_object::file::ReadPreamble;
use dicom_object::meta::FileMetaTableBuilder;
use dicom_object::{DefaultDicomObject, InMemDicomObject, OpenFileOptions};
use dicom_transfer_syntax_registry::entries::{
    EXPLICIT_VR_LITTLE_ENDIAN, IMPLICIT_VR_LITTLE_ENDIAN,
};
use log::{debug, warn};

/// Open a full DICOM object, tolerating dumped-message encodings. See the module
/// docs for the fallback tiers. On failure the returned message is the original
/// Part-10 parse error.
pub fn open_lenient(path: &Path) -> Result<DefaultDicomObject, String> {
    open_lenient_inner(path, None)
}

/// Like [`open_lenient`] but stops reading at `stop_tag` (exclusive, matching
/// `dicom-object`'s `read_until`) for the Part-10 and preamble-less tiers. The
/// headerless fallback always reads the whole data set (it decodes element by
/// element without the `read_until` machinery); headerless files are rare, so
/// the extra read depth is acceptable.
pub fn open_lenient_until(path: &Path, stop_tag: Tag) -> Result<DefaultDicomObject, String> {
    open_lenient_inner(path, Some(stop_tag))
}

fn open_lenient_inner(path: &Path, stop_tag: Option<Tag>) -> Result<DefaultDicomObject, String> {
    let with_preamble = |preamble: ReadPreamble| {
        let mut opts = OpenFileOptions::new().read_preamble(preamble);
        if let Some(tag) = stop_tag {
            opts = opts.read_until(tag);
        }
        opts.open_file(path)
    };

    // Tier 1: standard Part-10, auto-detecting the preamble.
    let part10_err = match with_preamble(ReadPreamble::Auto) {
        Ok(obj) => return Ok(obj),
        Err(e) => e.to_string(),
    };

    // Tier 2: file meta group present but written without the preamble/"DICM".
    if let Ok(obj) = with_preamble(ReadPreamble::Never) {
        debug!("[open] {}: parsed without a preamble", path.display());
        return Ok(obj);
    }

    // Tier 3: bare data set with no file meta group ("dumped DICOM message").
    match open_headerless(path) {
        Some(obj) => {
            warn!(
                "[open] {}: no file meta group; read as a headerless {} data set",
                path.display(),
                obj.meta().transfer_syntax(),
            );
            Ok(obj)
        }
        None => Err(part10_err),
    }
}

/// Read a data set that carries no file meta group by sniffing its transfer
/// syntax and synthesising a minimal meta group. Returns `None` when the file is
/// too short or neither Explicit nor Implicit VR Little Endian yields a non-empty
/// object.
fn open_headerless(path: &Path) -> Option<DefaultDicomObject> {
    let mut head = [0u8; 12];
    let n = read_fully(path, &mut head)?;
    if n < 8 {
        return None;
    }
    let head = &head[..n];
    let file_len = std::fs::metadata(path).ok()?.len();

    // In Explicit VR the first element's bytes [4..6] hold its VR; in Implicit VR
    // they hold the low half of a 32-bit length. Try the sniffed encoding first,
    // then the other as a safety net.
    let explicit_first = looks_like_vr(&head[4..6]);
    let candidates = if explicit_first {
        [
            EXPLICIT_VR_LITTLE_ENDIAN.erased(),
            IMPLICIT_VR_LITTLE_ENDIAN.erased(),
        ]
    } else {
        [
            IMPLICIT_VR_LITTLE_ENDIAN.erased(),
            EXPLICIT_VR_LITTLE_ENDIAN.erased(),
        ]
    };

    for ts in candidates {
        let explicit = ts.uid() == EXPLICIT_VR_LITTLE_ENDIAN.uid();
        if !plausible_first_element(head, explicit, file_len) {
            continue;
        }
        let Ok(file) = File::open(path) else {
            continue;
        };
        match InMemDicomObject::read_dataset_with_ts(BufReader::new(file), &ts) {
            // Require at least one element so garbage-that-happens-to-parse (most
            // likely under Implicit VR) is rejected rather than surfaced.
            Ok(obj) if obj.iter().next().is_some() => {
                let builder = FileMetaTableBuilder::new().transfer_syntax(ts.uid());
                if let Ok(obj) = obj.with_meta(builder) {
                    return Some(obj);
                }
            }
            _ => {}
        }
    }
    None
}

/// Whether the file's first bytes, read as the first element of a bare data set
/// in Little Endian (`explicit` VR or not), describe an element that can exist:
///
/// - its group is even and at most 0008. A stored data set carries SOP Class
///   UID (0008,0016), and elements are in tag order, so its first element sits
///   at or below group 0008 (group 0000 for a dumped command set);
/// - in Explicit VR, its VR is a real VR code;
/// - its declared length — unless undefined (FFFFFFFF) — fits in the file.
///
/// Only the first element is checked: enough to turn away files that are not
/// DICOM at all, whose first "element" is arbitrary bytes. `head` holds the
/// file's first 8 to 12 bytes.
fn plausible_first_element(head: &[u8], explicit: bool, file_len: u64) -> bool {
    let u16_at = |i: usize| u16::from_le_bytes([head[i], head[i + 1]]);
    let u32_at = |i: usize| u32::from_le_bytes([head[i], head[i + 1], head[i + 2], head[i + 3]]);
    let group = u16_at(0);
    if group % 2 != 0 || group > 0x0008 {
        return false;
    }
    let (header_len, len) = if explicit {
        let vr = &head[4..6];
        if !looks_like_vr(vr) {
            return false;
        }
        // PS3.5 7.1.2: these VRs carry two reserved bytes and a 32-bit length.
        const LONG: [&[u8; 2]; 13] = [
            b"OB", b"OD", b"OF", b"OL", b"OV", b"OW", b"SQ", b"SV", b"UC", b"UN", b"UR", b"UT",
            b"UV",
        ];
        if LONG.iter().any(|l| l.as_slice() == vr) {
            if head.len() < 12 {
                return false;
            }
            (12u64, u32_at(8))
        } else {
            (8u64, u32::from(u16_at(6)))
        }
    } else {
        (8u64, u32_at(4))
    };
    len == u32::MAX || header_len + u64::from(len) <= file_len
}

/// Read into `buf` until it is full or EOF; returns the number of bytes read, or
/// `None` if the file cannot be opened/read.
fn read_fully(path: &Path, buf: &mut [u8]) -> Option<usize> {
    let mut file = File::open(path).ok()?;
    let mut filled = 0;
    while filled < buf.len() {
        match file.read(&mut buf[filled..]) {
            Ok(0) => break,
            Ok(n) => filled += n,
            Err(_) => return None,
        }
    }
    Some(filled)
}

/// Whether `bytes` is a recognised two-letter DICOM VR code, used to distinguish
/// Explicit VR encoding from an Implicit VR length field.
fn looks_like_vr(bytes: &[u8]) -> bool {
    const VRS: [&[u8; 2]; 34] = [
        b"AE", b"AS", b"AT", b"CS", b"DA", b"DS", b"DT", b"FL", b"FD", b"IS", b"LO", b"LT", b"OB",
        b"OD", b"OF", b"OL", b"OV", b"OW", b"PN", b"SH", b"SL", b"SQ", b"SS", b"ST", b"SV", b"TM",
        b"UC", b"UI", b"UL", b"UN", b"UR", b"US", b"UT", b"UV",
    ];
    bytes.len() == 2 && VRS.iter().any(|vr| vr.as_slice() == bytes)
}

#[cfg(test)]
mod tests {
    use super::*;
    use dicom_core::{DataElement, VR};
    use dicom_dictionary_std::tags;
    use dicom_transfer_syntax_registry::TransferSyntaxIndex;
    use dicom_transfer_syntax_registry::TransferSyntaxRegistry;

    fn temp_file(tag: &str, bytes: &[u8]) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!("dcmb-open-{tag}-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("file");
        std::fs::write(&path, bytes).unwrap();
        path
    }

    /// A bare data set, as a dump without a file meta group writes it.
    fn bare_dataset(ts_uid: &str) -> Vec<u8> {
        let obj = InMemDicomObject::from_element_iter([
            DataElement::new(tags::SOP_CLASS_UID, VR::UI, "1.2.840.10008.5.1.4.1.1.2"),
            DataElement::new(tags::SOP_INSTANCE_UID, VR::UI, "1.2.3.4"),
            DataElement::new(tags::PATIENT_ID, VR::LO, "PAT001"),
        ]);
        let ts = TransferSyntaxRegistry.get(ts_uid).unwrap();
        let mut out = Vec::new();
        obj.write_dataset_with_ts(&mut out, ts).unwrap();
        out
    }

    #[test]
    fn a_bare_data_set_is_read_in_either_vr_encoding() {
        for ts in [
            EXPLICIT_VR_LITTLE_ENDIAN.uid(),
            IMPLICIT_VR_LITTLE_ENDIAN.uid(),
        ] {
            let path = temp_file("bare", &bare_dataset(ts));
            let obj = open_lenient(&path).expect("headerless data set");
            assert_eq!(obj.meta().transfer_syntax(), ts);
            assert_eq!(
                obj.element(tags::PATIENT_ID).unwrap().to_str().unwrap(),
                "PAT001"
            );
            let _ = std::fs::remove_dir_all(path.parent().unwrap());
        }
    }

    /// The regression: a SQLite database read as Implicit VR declares a
    /// 1.7 GB first element, which dicom-rs would allocate before reading.
    /// It must be turned away up front.
    #[test]
    fn a_sqlite_file_is_rejected_before_any_allocation() {
        let mut bytes = b"SQLite format 3\0".to_vec();
        bytes.resize(4096, 0);
        assert!(!plausible_first_element(&bytes[..12], false, 4096));
        assert!(!plausible_first_element(&bytes[..12], true, 4096));
        let path = temp_file("sqlite", &bytes);
        assert!(open_headerless(&path).is_none());
        assert!(open_lenient(&path).is_err());
        let _ = std::fs::remove_dir_all(path.parent().unwrap());
    }

    #[test]
    fn the_first_element_must_fit_in_the_file_and_sit_low() {
        // (0008,0016) Implicit VR, length 26, in a file long enough for it.
        let mut ok = vec![0x08, 0x00, 0x16, 0x00, 26, 0, 0, 0];
        ok.resize(8 + 26, b'1');
        assert!(plausible_first_element(&ok, false, ok.len() as u64));
        // The same element claiming more than the file holds.
        assert!(!plausible_first_element(&ok, false, 20));
        // An undefined length is always allowed: its end is found by delimiter.
        let undefined = [0x08, 0x00, 0x16, 0x00, 0xFF, 0xFF, 0xFF, 0xFF];
        assert!(plausible_first_element(&undefined, false, 8));
        // A first element above group 0008, or in an odd group, is not a
        // stored data set.
        let high = [0x10, 0x00, 0x10, 0x00, 4, 0, 0, 0];
        assert!(!plausible_first_element(&high, false, 100));
        let odd = [0x07, 0x00, 0x10, 0x00, 4, 0, 0, 0];
        assert!(!plausible_first_element(&odd, false, 100));
        // Explicit VR: a 16-bit length for UI, a 32-bit one after OB's
        // reserved bytes, and no VR at all is no element.
        let ui = [0x08, 0x00, 0x16, 0x00, b'U', b'I', 26, 0];
        assert!(plausible_first_element(&ui, true, 34));
        assert!(!plausible_first_element(&ui, true, 33));
        let ob = [
            0x08, 0x00, 0x01, 0x00, b'O', b'B', 0, 0, 0x00, 0x00, 0x00, 0x40,
        ];
        assert!(!plausible_first_element(&ob, true, 4096));
        let no_vr = [0x08, 0x00, 0x16, 0x00, b'x', b'y', 26, 0];
        assert!(!plausible_first_element(&no_vr, true, 100));
    }
}
