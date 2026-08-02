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
    let mut head = [0u8; 8];
    if read_fully(path, &mut head)? < head.len() {
        return None;
    }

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
