//! Attribute extraction helpers and debug-dump utilities.

use crate::backend::DicomAttribute;
use crate::dicomhelper::private_attributes::{lookup_private_name, private_creator_tag};
use dicom_core::header::Header;
use dicom_core::{DataDictionary, Tag};
use dicom_object::InMemDicomObject;
use dicom_ul::pdu::PresentationContextNegotiated;
use log::{debug, warn};

pub(super) fn get_str(obj: &InMemDicomObject, tag: Tag) -> String {
    obj.element(tag)
        .ok()
        .and_then(|e| e.value().to_str().ok())
        .map(|s| s.trim().to_owned())
        .unwrap_or_default()
}

pub(super) fn get_u16(obj: &InMemDicomObject, tag: Tag) -> u16 {
    obj.element(tag)
        .ok()
        .and_then(|e| e.value().to_int::<u16>().ok())
        .unwrap_or(0)
}

/// Convert all elements of a result dataset into `DicomAttribute` values.
pub(super) fn collect_attributes(obj: &InMemDicomObject) -> Vec<DicomAttribute> {
    obj.iter()
        .map(|elem| {
            let tag = elem.tag();
            let tag_str = format!("({:04X},{:04X})", tag.0, tag.1);
            let name = dicom_dictionary_std::StandardDataDictionary
                .by_tag(tag)
                .map(|e| e.alias.to_owned())
                .or_else(|| lookup_private_name(tag, &get_str(obj, private_creator_tag(tag))))
                .unwrap_or_else(|| tag_str.clone());
            let value = elem
                .value()
                .to_str()
                .map(|s| s.into_owned())
                .unwrap_or_default();
            DicomAttribute::new(&tag_str, &name, &value)
        })
        .collect()
}

/// Find the transfer syntax for a given presentation context ID.
pub(super) fn find_pc_ts(pcs: &[PresentationContextNegotiated], _pc_id: u8) -> Option<String> {
    let result = pcs
        .iter()
        .find(|pc| pc.id == _pc_id)
        .map(|pc| pc.transfer_syntax.clone());
    debug!("find_pc_ts: pc_id={_pc_id} → {result:?}");
    debug!(
        "find_pc_ts: all negotiated PCs: {:?}",
        pcs.iter()
            .map(|pc| (pc.id, &pc.transfer_syntax))
            .collect::<Vec<_>>()
    );
    result
}

/// Stream through a raw dataset byte buffer and log every parsed element until
/// the parser fails. Used to diagnose which attribute precedes a parse error.
pub(super) fn log_dataset_elements_until_error(bytes: &[u8], ts_uid: &str) {
    use dicom_encoding::TransferSyntaxIndex;
    use dicom_encoding::text::SpecificCharacterSet;
    use dicom_encoding::transfer_syntax::Codec;
    use dicom_parser::DataSetReader;
    use dicom_parser::dataset::DataToken;
    use dicom_parser::dataset::read::Error as ReadError;
    use dicom_transfer_syntax_registry::TransferSyntaxRegistry;
    use std::io::BufReader;
    use std::io::Cursor;

    let ts = match TransferSyntaxRegistry.get(ts_uid) {
        Some(t) => t,
        None => {
            warn!("log_dataset_elements: unknown TS {ts_uid}");
            return;
        }
    };

    fn drain<I: Iterator<Item = Result<DataToken, ReadError>>>(iter: I) {
        let mut depth: usize = 0;
        for token_result in iter {
            match token_result {
                Ok(DataToken::ElementHeader(hdr)) => {
                    debug!(
                        "{}({:04X},{:04X}) {:?} len={:?}",
                        "  ".repeat(depth),
                        hdr.tag.0,
                        hdr.tag.1,
                        hdr.vr,
                        hdr.len
                    );
                }
                Ok(DataToken::SequenceStart { tag, len }) => {
                    debug!(
                        "{}({:04X},{:04X}) SQ len={:?} {{",
                        "  ".repeat(depth),
                        tag.0,
                        tag.1,
                        len
                    );
                    depth += 1;
                }
                Ok(DataToken::SequenceEnd) => {
                    depth = depth.saturating_sub(1);
                    debug!("{}}}", "  ".repeat(depth));
                }
                Ok(DataToken::ItemStart { len }) => {
                    debug!("{}Item len={:?} {{", "  ".repeat(depth), len);
                    depth += 1;
                }
                Ok(DataToken::ItemEnd) => {
                    depth = depth.saturating_sub(1);
                    debug!("{}}} // ItemEnd", "  ".repeat(depth));
                }
                Ok(DataToken::PixelSequenceStart) => {
                    debug!(
                        "{}(7FE0,0010) PixelSequenceStart — stopping",
                        "  ".repeat(depth)
                    );
                    break;
                }
                Ok(_) => {} // PrimitiveValue, ItemValue, OffsetTable — skip
                Err(e) => {
                    warn!("log_dataset_elements: parse stopped: {e}");
                    break;
                }
            }
        }
    }

    match ts.codec() {
        Codec::Dataset(Some(adp)) => {
            let adapted = adp.adapt_reader(Box::new(BufReader::new(Cursor::new(bytes))));
            match DataSetReader::new_with_ts_cs(adapted, ts, SpecificCharacterSet::default()) {
                Ok(r) => drain(r),
                Err(e) => warn!("log_dataset_elements: could not create parser: {e}"),
            }
        }
        Codec::None | Codec::EncapsulatedPixelData(..) | Codec::Dataset(None) => {
            match DataSetReader::new_with_ts_cs(
                BufReader::new(Cursor::new(bytes)),
                ts,
                SpecificCharacterSet::default(),
            ) {
                Ok(r) => drain(r),
                Err(e) => warn!("log_dataset_elements: could not create parser: {e}"),
            }
        }
    }
}
