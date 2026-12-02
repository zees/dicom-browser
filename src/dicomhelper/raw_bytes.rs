//! The encoded bytes of one instance, as the file or the archive gave them
//! (plan-74 §1).
//!
//! The backend produces a [`RawInstance`]; the attribute viewer's hex pane
//! consumes it. A file on disk is memory-mapped, but only once the pane needs
//! it ([`RawInstance::prepare`]): a mapping on Windows locks the file, and an
//! open tab must not keep its instance from being deleted or rewritten.
//!
//! Bytes received from an archive have no file the viewer may keep, so they
//! are kept *sparse*: every value over [`CUT_ABOVE`] keeps only its first
//! [`KEEP`] bytes, the rest of the instance is kept whole. The layout is
//! scanned on the full bytes before cutting, so every header — and every
//! offset after a cut — stays exact.

use std::fmt;
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use bytes::Bytes;
use dicom_object::meta::FileMetaTable;

use super::raw_layout::{self, RawLayout};

/// Received values larger than this are cut.
pub const CUT_ABOVE: usize = 1 << 20;
/// How much of a cut value is kept.
pub const KEEP: usize = 64 << 10;

/// How received bytes arrived.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Transport {
    DimseCGet,
    DimseCMove,
    DicomwebPart10,
}

impl Transport {
    pub fn label(self) -> &'static str {
        match self {
            Self::DimseCGet => "DIMSE C-GET",
            Self::DimseCMove => "DIMSE C-MOVE",
            Self::DicomwebPart10 => "DICOMweb (Part-10)",
        }
    }

    /// DIMSE carries no file meta group: the one shown was built locally.
    pub fn has_local_meta(self) -> bool {
        matches!(self, Self::DimseCGet | Self::DimseCMove)
    }
}

/// Where the bytes come from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RawOrigin {
    /// A folder connection's file or a local file.
    File,
    /// Retrieved from an archive just now.
    Received { via: Transport },
    /// An instance cache blob; `as_received` is false for blobs written
    /// before plan-74, which re-encoded the parsed object.
    Cached { as_received: bool },
}

/// The bytes themselves.
pub enum RawBytes {
    /// A file on disk, not mapped yet.
    Unmapped(PathBuf),
    /// A file on disk, mapped read-only.
    Mapped { path: PathBuf, map: memmap2::Mmap },
    /// Received bytes, whole: only between the backend and the worker that
    /// hands them to a tab, which cuts them ([`RawInstance::into_kept`]).
    Full(Bytes),
    /// Received bytes with large values cut; segments sorted and disjoint.
    Sparse {
        len: usize,
        segments: Vec<(usize, Bytes)>,
    },
}

impl fmt::Debug for RawBytes {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Unmapped(p) => write!(f, "Unmapped({})", p.display()),
            Self::Mapped { path, map } => {
                write!(f, "Mapped({}, {} bytes)", path.display(), map.len())
            }
            Self::Full(b) => write!(f, "Full({} bytes)", b.len()),
            Self::Sparse { len, segments } => {
                write!(f, "Sparse({len} bytes, {} segments)", segments.len())
            }
        }
    }
}

impl RawBytes {
    /// Size of the whole instance (cut bytes included); 0 while unmapped.
    pub fn len(&self) -> usize {
        match self {
            Self::Unmapped(_) => 0,
            Self::Mapped { map, .. } => map.len(),
            Self::Full(b) => b.len(),
            Self::Sparse { len, .. } => *len,
        }
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// The file behind the bytes, if any.
    pub fn path(&self) -> Option<&Path> {
        match self {
            Self::Unmapped(p) | Self::Mapped { path: p, .. } => Some(p),
            Self::Full(_) | Self::Sparse { .. } => None,
        }
    }

    /// All bytes, when nothing is cut out.
    fn contiguous(&self) -> Option<&[u8]> {
        match self {
            Self::Mapped { map, .. } => Some(map),
            Self::Full(b) => Some(b),
            Self::Unmapped(_) | Self::Sparse { .. } => None,
        }
    }

    /// The kept piece holding `off`, as (its start offset, its bytes).
    fn segment_at(&self, off: usize) -> Option<(usize, &[u8])> {
        match self {
            Self::Sparse { segments, .. } => {
                let i = segments.partition_point(|(start, _)| *start <= off);
                let (start, seg) = segments.get(i.checked_sub(1)?)?;
                (off < start + seg.len()).then_some((*start, &seg[..]))
            }
            other => {
                let all = other.contiguous()?;
                (off < all.len()).then_some((0, all))
            }
        }
    }

    pub fn byte(&self, off: usize) -> Option<u8> {
        let (start, seg) = self.segment_at(off)?;
        Some(seg[off - start])
    }

    /// The bytes of `range`, when all of them are kept.
    pub fn slice(&self, range: Range<usize>) -> Option<&[u8]> {
        if range.is_empty() {
            return Some(&[]);
        }
        let (start, seg) = self.segment_at(range.start)?;
        seg.get(range.start - start..range.end - start)
    }

    /// The kept pieces of `range`, in order, as (offset, bytes).
    pub fn kept(&self, range: Range<usize>) -> Vec<(usize, &[u8])> {
        let pieces: Vec<(usize, &[u8])> = match self {
            Self::Sparse { segments, .. } => segments.iter().map(|(s, b)| (*s, &b[..])).collect(),
            other => other.contiguous().map(|b| vec![(0, b)]).unwrap_or_default(),
        };
        pieces
            .into_iter()
            .filter_map(|(start, seg)| {
                let lo = range.start.max(start);
                let hi = range.end.min(start + seg.len());
                (lo < hi).then(|| (lo, &seg[lo - start..hi - start]))
            })
            .collect()
    }

    /// The ranges that were cut out, in order.
    pub fn gaps(&self) -> Vec<Range<usize>> {
        let Self::Sparse { len, segments } = self else {
            return Vec::new();
        };
        let mut gaps = Vec::new();
        let mut pos = 0;
        for (start, seg) in segments {
            if *start > pos {
                gaps.push(pos..*start);
            }
            pos = start + seg.len();
        }
        if pos < *len {
            gaps.push(pos..*len);
        }
        gaps
    }

    /// `full` with every leaf value of `layout` over [`CUT_ABOVE`] cut down
    /// to its first [`KEEP`] bytes. Nothing to cut: the buffer is shared, not
    /// copied. Otherwise the kept pieces are copied, so `full` can be freed.
    pub fn sparse_from(full: &Bytes, layout: &RawLayout) -> RawBytes {
        let len = full.len();
        let cuts: Vec<Range<usize>> = layout
            .leaf_values()
            .iter()
            .filter(|v| v.end <= len && v.len() > CUT_ABOVE)
            .map(|v| v.start + KEEP..v.end)
            .collect();
        if cuts.is_empty() {
            return RawBytes::Sparse {
                len,
                segments: vec![(0, full.clone())],
            };
        }
        let mut segments = Vec::with_capacity(cuts.len() + 1);
        let mut pos = 0;
        for cut in cuts {
            if cut.start > pos {
                segments.push((pos, Bytes::copy_from_slice(&full[pos..cut.start])));
            }
            pos = pos.max(cut.end);
        }
        if pos < len {
            segments.push((pos, Bytes::copy_from_slice(&full[pos..])));
        }
        RawBytes::Sparse { len, segments }
    }
}

/// One instance's bytes, where they came from, and (once scanned) their
/// layout.
#[derive(Debug)]
pub struct RawInstance {
    pub bytes: RawBytes,
    pub origin: RawOrigin,
    /// Set once scanned: by [`into_kept`](Self::into_kept) for received
    /// bytes, by [`prepare`](Self::prepare) for files.
    pub layout: Option<Arc<RawLayout>>,
    /// The transfer syntax the data set is encoded in.
    pub transfer_syntax: String,
}

impl RawInstance {
    /// A file on disk, mapped later by [`prepare`](Self::prepare).
    pub fn file(path: PathBuf, origin: RawOrigin, transfer_syntax: &str) -> Self {
        Self {
            bytes: RawBytes::Unmapped(path),
            origin,
            layout: None,
            transfer_syntax: transfer_syntax.to_owned(),
        }
    }

    /// Bytes an archive delivered, whole.
    pub fn received(bytes: Bytes, via: Transport, transfer_syntax: &str) -> Self {
        Self {
            bytes: RawBytes::Full(bytes),
            origin: RawOrigin::Received { via },
            layout: None,
            transfer_syntax: transfer_syntax.to_owned(),
        }
    }

    /// The whole received bytes, while this still holds them.
    pub fn full_bytes(&self) -> Option<&Bytes> {
        match &self.bytes {
            RawBytes::Full(b) => Some(b),
            _ => None,
        }
    }

    /// Scan whole received bytes and cut them for keeping; anything else is
    /// returned as is. Runs on a worker: the scan walks every header.
    pub fn into_kept(self) -> Self {
        let RawBytes::Full(full) = &self.bytes else {
            return self;
        };
        let layout = raw_layout::scan(full, &self.transfer_syntax);
        let bytes = RawBytes::sparse_from(full, &layout);
        Self {
            bytes,
            layout: Some(Arc::new(layout)),
            ..self
        }
    }

    /// Whether the bytes are readable and scanned.
    pub fn is_ready(&self) -> bool {
        self.layout.is_some() && !matches!(self.bytes, RawBytes::Unmapped(_) | RawBytes::Full(_))
    }

    /// Map an unmapped file and scan whatever is not scanned yet. Runs on a
    /// worker. On failure the instance comes back unchanged with the reason
    /// (boxed: the instance is large).
    pub fn prepare(self) -> Result<Self, Box<(Self, String)>> {
        let this = match self.bytes {
            RawBytes::Unmapped(path) => match map_file(&path) {
                Ok(map) => Self {
                    bytes: RawBytes::Mapped { path, map },
                    layout: None,
                    ..self
                },
                Err(e) => {
                    let msg = format!("Could not read {}: {e}", path.display());
                    return Err(Box::new((
                        Self {
                            bytes: RawBytes::Unmapped(path),
                            ..self
                        },
                        msg,
                    )));
                }
            },
            RawBytes::Full(_) => return Ok(self.into_kept()),
            _ => self,
        };
        if this.layout.is_some() {
            return Ok(this);
        }
        let layout = match this.bytes.contiguous() {
            Some(all) => raw_layout::scan(all, &this.transfer_syntax),
            None => RawLayout::default(),
        };
        Ok(Self {
            layout: Some(Arc::new(layout)),
            ..this
        })
    }
}

/// Map `path` read-only.
fn map_file(path: &Path) -> std::io::Result<memmap2::Mmap> {
    let file = std::fs::File::open(path)?;
    // SAFETY: the mapping is read-only and only ever read through `&[u8]`.
    // Undefined behaviour would need the file to change underneath it: a
    // rename-replace (the attribute editor's save, most tools) leaves the
    // mapped inode alone, and the viewer drops its mapping before its own
    // save. Truncation by another process raises SIGBUS on Unix — an
    // accepted, documented risk of the hex pane (plan-74 §Mapping risks).
    unsafe { memmap2::Mmap::map(&file) }
}

/// A Part-10 file for a data set that arrived without one (DIMSE): zero
/// preamble, `DICM`, `meta`, then `dataset` exactly as received.
pub fn part10_with_meta(meta: &FileMetaTable, dataset: &[u8]) -> Result<Vec<u8>, String> {
    let mut out = vec![0u8; 128];
    out.extend_from_slice(b"DICM");
    meta.write(&mut out)
        .map_err(|e| format!("encode file meta: {e}"))?;
    out.reserve_exact(dataset.len());
    out.extend_from_slice(dataset);
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dicomhelper::dicom_edit::AttrPath;
    use dicom_core::{DataElement, PrimitiveValue, Tag, VR};
    use dicom_dictionary_std::tags;
    use dicom_object::InMemDicomObject;

    const TS: &str = "1.2.840.10008.1.2.1";
    const PIXEL_DATA: Tag = tags::PIXEL_DATA;
    const TRAILER: Tag = tags::DIGITAL_SIGNATURES_SEQUENCE;

    /// A Part-10 file with a small header, a value over the cut limit, and a
    /// small element after it.
    fn file_with_large_value(big: usize) -> Vec<u8> {
        let obj = InMemDicomObject::from_element_iter([
            DataElement::new(tags::PATIENT_ID, VR::LO, "PAT001"),
            DataElement::new(PIXEL_DATA, VR::OB, PrimitiveValue::from(vec![7u8; big])),
            DataElement::new(
                TRAILER,
                VR::SQ,
                dicom_core::value::Value::from(dicom_core::value::DataSetSequence::from(vec![
                    InMemDicomObject::from_element_iter([DataElement::new(
                        tags::CODE_VALUE,
                        VR::SH,
                        "CODE",
                    )]),
                ])),
            ),
        ]);
        let obj = obj
            .with_meta(
                dicom_object::meta::FileMetaTableBuilder::new()
                    .transfer_syntax(TS)
                    .media_storage_sop_class_uid("1.2.840.10008.5.1.4.1.1.2")
                    .media_storage_sop_instance_uid("1.2.3"),
            )
            .unwrap();
        let mut out = Vec::new();
        obj.write_all(&mut out).unwrap();
        out
    }

    #[test]
    fn only_values_over_the_limit_are_cut_and_offsets_stay() {
        let full = Bytes::from(file_with_large_value(3 * CUT_ABOVE));
        let raw = RawInstance::received(full.clone(), Transport::DimseCGet, TS).into_kept();
        let layout = raw.layout.clone().unwrap();
        assert!(layout.error.is_none());
        assert_eq!(raw.bytes.len(), full.len());

        let pixel = layout.span(&AttrPath::element(&[], PIXEL_DATA)).unwrap();
        let value = pixel.offset + pixel.header_len;
        assert_eq!(raw.bytes.gaps(), vec![value + KEEP..pixel.end]);
        // Headers and the kept start of the value are exact.
        assert_eq!(
            raw.bytes.slice(0..value + KEEP),
            Some(&full[..value + KEEP])
        );
        assert_eq!(raw.bytes.byte(value + KEEP), None);
        assert_eq!(raw.bytes.byte(pixel.end - 1), None);
        // What follows the cut sits at its original offset.
        assert_eq!(
            raw.bytes.slice(pixel.end..full.len()),
            Some(&full[pixel.end..])
        );
        let code = layout
            .span(&AttrPath::element(&[(TRAILER, 0)], tags::CODE_VALUE))
            .unwrap();
        assert_eq!(
            raw.bytes.slice(code.offset + code.header_len..code.end),
            Some(&b"CODE"[..])
        );
    }

    #[test]
    fn small_instances_are_kept_whole_without_a_copy() {
        let full = Bytes::from(file_with_large_value(CUT_ABOVE));
        let raw = RawInstance::received(full.clone(), Transport::DicomwebPart10, TS).into_kept();
        assert!(raw.bytes.gaps().is_empty());
        let RawBytes::Sparse { segments, .. } = &raw.bytes else {
            panic!("not sparse");
        };
        assert_eq!(segments.len(), 1);
        assert_eq!(segments[0].1.as_ptr(), full.as_ptr(), "shared, not copied");
    }

    #[test]
    fn reads_across_segment_edges_and_gaps() {
        let bytes = RawBytes::Sparse {
            len: 30,
            segments: vec![
                (0, Bytes::from_static(b"0123456789")),
                (20, Bytes::from_static(b"abcdefghij")),
            ],
        };
        assert_eq!(bytes.byte(9), Some(b'9'));
        assert_eq!(bytes.byte(10), None);
        assert_eq!(bytes.byte(20), Some(b'a'));
        assert_eq!(bytes.byte(30), None);
        assert_eq!(bytes.slice(8..10), Some(&b"89"[..]));
        assert_eq!(bytes.slice(8..11), None, "runs into the gap");
        assert_eq!(bytes.slice(9..21), None);
        assert_eq!(bytes.gaps(), vec![10..20]);
        let kept = bytes.kept(5..25);
        assert_eq!(kept, vec![(5, &b"56789"[..]), (20, &b"abcde"[..])]);
    }

    #[test]
    fn a_file_is_mapped_and_scanned_when_prepared() {
        let dir = std::env::temp_dir().join(format!("raw-bytes-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("a.dcm");
        let content = file_with_large_value(16);
        std::fs::write(&path, &content).unwrap();
        let raw = RawInstance::file(path.clone(), RawOrigin::File, TS);
        assert!(!raw.is_ready());
        let raw = raw.prepare().unwrap();
        assert!(raw.is_ready());
        assert_eq!(raw.bytes.slice(0..content.len()), Some(&content[..]));
        assert!(raw.layout.as_ref().unwrap().error.is_none());

        let missing = RawInstance::file(dir.join("gone.dcm"), RawOrigin::File, TS);
        let (back, msg) = *missing.prepare().unwrap_err();
        assert!(matches!(back.bytes, RawBytes::Unmapped(_)));
        assert!(msg.contains("gone.dcm"), "{msg}");
        drop(raw);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_local_meta_group_precedes_the_data_set_as_received() {
        let meta = dicom_object::meta::FileMetaTableBuilder::new()
            .transfer_syntax(TS)
            .media_storage_sop_class_uid("1.2.840.10008.5.1.4.1.1.2")
            .media_storage_sop_instance_uid("1.2.3")
            .build()
            .unwrap();
        let dataset = [0x10u8, 0x00, 0x20, 0x00, b'L', b'O', 2, 0, b'P', b'1'];
        let file = part10_with_meta(&meta, &dataset).unwrap();
        assert_eq!(&file[128..132], b"DICM");
        assert!(file.ends_with(&dataset));
        let layout = raw_layout::scan(&file, TS);
        assert!(layout.error.is_none(), "{:?}", layout.error);
        assert_eq!(layout.dataset_offset, file.len() - dataset.len());
    }
}
