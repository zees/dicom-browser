//! RLE Lossless (PS3.5 Annex G) for a BINARY Segmentation, opt-in (`rt2seg
//! --rle`). PS3.5 §8.2.2 allows Bits Allocated 1 under RLE for exactly this
//! case. dicom-rs only decodes RLE, and only 8/16-bit, so the encoder is
//! here.
//!
//! Each frame becomes one fragment holding a single RLE segment: the
//! frame's bytes, bits LSB first as in the native encoding, but starting on
//! a byte boundary. Annex G encodes every row separately. A bit-packed row
//! is whole bytes only when Columns is a multiple of 8, so other widths are
//! refused rather than encoded in a way the standard does not pin down.

use dicom_core::value::{PixelFragmentSequence, Value};
use dicom_core::{DataElement, Tag, VR};
use dicom_object::DefaultDicomObject;
use dicom_object::meta::FileMetaTableBuilder;

pub(crate) const RLE_LOSSLESS: &str = "1.2.840.10008.1.2.5";

const TAG_NUMBER_OF_FRAMES: Tag = Tag(0x0028, 0x0008);
const TAG_ROWS: Tag = Tag(0x0028, 0x0010);
const TAG_COLUMNS: Tag = Tag(0x0028, 0x0011);
const TAG_BITS_ALLOCATED: Tag = Tag(0x0028, 0x0100);
const TAG_PIXEL_DATA: Tag = Tag(0x7FE0, 0x0010);

/// The RLE Lossless form of a native BINARY SEG: the same dataset, Pixel
/// Data encapsulated one fragment per frame with a Basic Offset Table.
pub(crate) fn encode_seg(native: &DefaultDicomObject) -> Result<DefaultDicomObject, String> {
    let int = |tag: Tag, name: &str| -> Result<usize, String> {
        native
            .element(tag)
            .ok()
            .and_then(|e| e.to_int::<u32>().ok())
            .map(|v| v as usize)
            .ok_or_else(|| format!("RLE: the SEG has no {name}"))
    };
    let (rows, cols, frames) = (
        int(TAG_ROWS, "Rows")?,
        int(TAG_COLUMNS, "Columns")?,
        int(TAG_NUMBER_OF_FRAMES, "Number of Frames")?,
    );
    if int(TAG_BITS_ALLOCATED, "Bits Allocated")? != 1 {
        return Err("RLE: only a BINARY SEG (Bits Allocated 1) is encoded".to_owned());
    }
    if !cols.is_multiple_of(8) {
        return Err(format!(
            "--rle needs a column count that is a multiple of 8; the images have {cols} \
             columns (write without --rle)"
        ));
    }
    let row_bytes = cols / 8;
    let frame_bytes = rows * row_bytes;
    let pixels = native
        .element(TAG_PIXEL_DATA)
        .ok()
        .and_then(|e| e.to_bytes().ok())
        .ok_or("RLE: the SEG has no native Pixel Data")?;
    if pixels.len() < frames * frame_bytes {
        return Err(format!(
            "RLE: Pixel Data has {} bytes, {frames} frames need {}",
            pixels.len(),
            frames * frame_bytes
        ));
    }
    let fragments: Vec<Vec<u8>> = pixels[..frames * frame_bytes]
        .chunks(frame_bytes)
        .map(|frame| encode_frame(frame, row_bytes))
        .collect();
    // Offsets from the first fragment's item tag: each item is an 8-byte
    // header plus its (even) length.
    let mut offsets = Vec::with_capacity(fragments.len());
    let mut at = 0u32;
    for f in &fragments {
        offsets.push(at);
        at += 8 + f.len() as u32;
    }

    let meta = native.meta();
    let class = meta
        .media_storage_sop_class_uid()
        .trim_end_matches('\0')
        .to_owned();
    let sop = meta
        .media_storage_sop_instance_uid()
        .trim_end_matches('\0')
        .to_owned();
    let mut obj = native.clone().into_inner();
    obj.put(DataElement::new(
        TAG_PIXEL_DATA,
        VR::OB,
        Value::PixelSequence(PixelFragmentSequence::new(offsets, fragments)),
    ));
    let meta = FileMetaTableBuilder::new()
        .media_storage_sop_class_uid(class)
        .media_storage_sop_instance_uid(sop)
        .transfer_syntax(RLE_LOSSLESS)
        .build()
        .map_err(|e| format!("RLE: file meta: {e}"))?;
    Ok(obj.with_exact_meta(meta))
}

/// One frame as a one-segment RLE fragment: the 64-byte header (segment
/// count 1, its offset 64), then the PackBits rows, padded to even length.
pub(crate) fn encode_frame(frame: &[u8], row_bytes: usize) -> Vec<u8> {
    let mut out = Vec::with_capacity(64 + frame.len() / 16);
    out.extend_from_slice(&1u32.to_le_bytes());
    out.extend_from_slice(&64u32.to_le_bytes());
    out.resize(64, 0);
    for row in frame.chunks(row_bytes.max(1)) {
        pack_row(row, &mut out);
    }
    if out.len() % 2 == 1 {
        out.push(0);
    }
    out
}

/// PackBits (PS3.5 G.3.1) of one row: replicate runs of 2–128 equal bytes
/// (header 1 − n), literals of 1–128 bytes (header n − 1) that end where a
/// run of three begins. The header −128 is never written.
fn pack_row(row: &[u8], out: &mut Vec<u8>) {
    let mut i = 0;
    while i < row.len() {
        let mut run = 1;
        while i + run < row.len() && run < 128 && row[i + run] == row[i] {
            run += 1;
        }
        if run >= 2 {
            out.push((1 - run as i32) as i8 as u8);
            out.push(row[i]);
            i += run;
            continue;
        }
        let start = i;
        while i < row.len() && i - start < 128 {
            if i + 2 < row.len() && row[i] == row[i + 1] && row[i] == row[i + 2] {
                break;
            }
            i += 1;
        }
        out.push((i - start - 1) as u8);
        out.extend_from_slice(&row[start..i]);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dicomhelper::rt::seg::decode_rle_frame;

    /// The (start, end) byte span every PackBits run of `frag` decodes to.
    fn runs(frag: &[u8]) -> Vec<(usize, usize)> {
        let mut spans = Vec::new();
        let (mut i, mut at) = (64, 0);
        while i < frag.len() {
            let n = frag[i] as i8;
            i += 1;
            let len = match n {
                0..=127 => {
                    i += n as usize + 1;
                    n as usize + 1
                }
                -128 => panic!("header -128 written"),
                _ => {
                    i += 1;
                    (1 - n as isize) as usize
                }
            };
            spans.push((at, at + len));
            at += len;
        }
        spans
    }

    fn check(frame: &[u8], row_bytes: usize) {
        let frag = encode_frame(frame, row_bytes);
        assert_eq!(frag.len() % 2, 0);
        assert_eq!(&frag[..8], [1, 0, 0, 0, 64, 0, 0, 0]);
        assert_eq!(decode_rle_frame(&frag, frame.len()).unwrap(), frame);
        let spans = runs(&frag);
        // A trailing pad byte reads as one more literal header, past the end.
        let total: usize = spans.iter().map(|(a, b)| b - a).sum();
        assert!(total >= frame.len());
        for (a, b) in spans.into_iter().filter(|(a, _)| *a < frame.len()) {
            assert_eq!(
                a / row_bytes,
                (b - 1) / row_bytes,
                "run {a}..{b} crosses a row"
            );
        }
    }

    #[test]
    fn frames_round_trip_and_runs_stay_in_their_row() {
        check(&[0; 64 * 8], 64);
        check(&[0xFF; 64 * 8], 64);
        let mixed: Vec<u8> = (0..64 * 16)
            .map(|i: usize| match (i / 64) % 4 {
                0 => 0,
                1 => (i * 37 % 251) as u8,
                2 => [0, 0xF0, 0xF0, 0x0F][i % 4],
                _ => {
                    if i % 64 < 20 {
                        0
                    } else {
                        0xFF
                    }
                }
            })
            .collect();
        check(&mixed, 64);
        // Literals longer than 128 bytes and runs longer than 128 bytes.
        let long: Vec<u8> = (0..300usize)
            .map(|i| (i % 255) as u8 + 1)
            .chain([7; 300])
            .collect();
        check(&long, 600);
        check(&[1, 2, 2, 3, 3, 3, 4], 7);
        check(&[5], 1);
    }

    #[test]
    fn an_empty_512_wide_frame_shrinks_to_two_bytes_a_row() {
        let frag = encode_frame(&[0; 64 * 512], 64);
        assert_eq!(frag.len(), 64 + 2 * 512);
    }
}
