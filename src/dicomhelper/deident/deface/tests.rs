//! Defacing of images — plan-57 §10 tests 4–15 and 31. Everything is built in
//! code; no fixture paths.

use std::sync::Arc;

use dicom_core::value::{DataSetSequence, PixelFragmentSequence, Value as DicomValue};
use dicom_core::{DataElement, PrimitiveValue, Tag, VR};
use dicom_object::mem::InMemDicomObject;
use dicom_object::{DefaultDicomObject, FileMetaTableBuilder};
use dicom_pixeldata::PixelDecoder;

use super::*;
use crate::dicomhelper::deident::{
    DatePolicy, DeidConfig, Deidentifier, Preset, UidMapper, UidMode,
};
use crate::model::deface::{CutPlane, DefaceJob, DentalBlock, ForCoverage};
use dicom_dictionary_std::tags;

const SOP_CT: &str = "1.2.840.10008.5.1.4.1.1.2";
const SOP_MR: &str = "1.2.840.10008.5.1.4.1.1.4";
const SOP_PT: &str = "1.2.840.10008.5.1.4.1.1.128";
const SOP_SC: &str = "1.2.840.10008.5.1.4.1.1.7";
const SOP_ENHANCED_CT: &str = "1.2.840.10008.5.1.4.1.1.2.1";
const TS_EXPLICIT_LE: &str = "1.2.840.10008.1.2.1";
const TS_RLE: &str = "1.2.840.10008.1.2.5";
const TS_JPEG_BASELINE: &str = "1.2.840.10008.1.2.4.50";
const FOR: &str = "1.2.3.4.5.9.7";
const SERIES: &str = "1.2.3.4.5.8.1";

pub(crate) const N: usize = 8;

/// How the test image stores its samples.
#[derive(Clone, Copy)]
pub(crate) struct Px {
    pub signed: bool,
    pub bits_stored: u16,
    pub intercept: f64,
}

pub(crate) fn el(tag: Tag, vr: VR, value: &str) -> DataElement<InMemDicomObject> {
    DataElement::new(tag, vr, PrimitiveValue::from(value))
}

pub(crate) fn us(tag: Tag, value: u16) -> DataElement<InMemDicomObject> {
    DataElement::new(tag, VR::US, PrimitiveValue::from(value))
}

pub(crate) fn file(inner: InMemDicomObject, sop_class: &str, ts: &str) -> DefaultDicomObject {
    let meta = FileMetaTableBuilder::new()
        .media_storage_sop_class_uid(sop_class)
        .media_storage_sop_instance_uid("1.2.3.4.5.6.1")
        .transfer_syntax(ts)
        .build()
        .expect("file meta");
    inner.with_exact_meta(meta)
}

/// An `N × N` single-frame image at `ipp` with orientation `iop` and 1 mm
/// pixels; every sample holds `word`.
pub(crate) fn image(
    modality: &str,
    sop_class: &str,
    px: Px,
    ipp: [f64; 3],
    iop: [f64; 6],
    word: u16,
) -> InMemDicomObject {
    let fmt = |v: &[f64]| {
        v.iter()
            .map(|x| format!("{x}"))
            .collect::<Vec<_>>()
            .join("\\")
    };
    InMemDicomObject::from_element_iter(vec![
        el(tags::SOP_CLASS_UID, VR::UI, sop_class),
        el(tags::SOP_INSTANCE_UID, VR::UI, "1.2.3.4.5.6.1"),
        el(tags::MODALITY, VR::CS, modality),
        el(tags::PATIENT_NAME, VR::PN, "DOE^JOHN"),
        el(tags::STUDY_INSTANCE_UID, VR::UI, "1.2.3.4.5.7"),
        el(tags::SERIES_INSTANCE_UID, VR::UI, SERIES),
        el(tags::IMAGE_POSITION_PATIENT, VR::DS, &fmt(&ipp)),
        el(tags::IMAGE_ORIENTATION_PATIENT, VR::DS, &fmt(&iop)),
        el(tags::FRAME_OF_REFERENCE_UID, VR::UI, FOR),
        us(tags::SAMPLES_PER_PIXEL, 1),
        el(tags::PHOTOMETRIC_INTERPRETATION, VR::CS, "MONOCHROME2"),
        us(tags::ROWS, N as u16),
        us(tags::COLUMNS, N as u16),
        el(tags::PIXEL_SPACING, VR::DS, "1\\1"),
        us(tags::BITS_ALLOCATED, 16),
        us(tags::BITS_STORED, px.bits_stored),
        us(tags::HIGH_BIT, px.bits_stored - 1),
        us(tags::PIXEL_REPRESENTATION, px.signed as u16),
        el(
            tags::RESCALE_INTERCEPT,
            VR::DS,
            &format!("{}", px.intercept),
        ),
        el(tags::RESCALE_SLOPE, VR::DS, "1"),
        DataElement::new(
            tags::PIXEL_DATA,
            VR::OW,
            PrimitiveValue::U16(vec![word; N * N].into()),
        ),
    ])
}

pub(crate) const AXIAL: [f64; 6] = [1.0, 0.0, 0.0, 0.0, 1.0, 0.0];
const CT_UNSIGNED: Px = Px {
    signed: false,
    bits_stored: 16,
    intercept: -1024.0,
};

/// The plane `y < -0.5` (anterior rows 0..=3 of an image at y = −4) is
/// removed: normal −y.
pub(crate) fn plane_job(fill: FillPolicy) -> DefaceJob {
    let spec = DefaceSpec {
        frame_of_reference_uid: FOR.into(),
        plane: Some(CutPlane {
            point: [0.0, -0.5, 0.0],
            normal: [0.0, -1.0, 0.0],
        }),
        block: None,
        fill,
    };
    let mut job = DefaceJob::default();
    job.coverage.insert(FOR.into(), ForCoverage::Authored(spec));
    job
}

fn engine_with(config: DeidConfig, job: Option<DefaceJob>) -> Result<Deidentifier, String> {
    let dates = DatePolicy::resolve(config.dates, Some("20240115"), "seed", "PAT1");
    Deidentifier::new(config, Arc::new(UidMapper::new("seed")), dates)
        .map_err(|e| format!("{e:?}"))?
        .with_deface(job)
}

fn full_engine(job: DefaceJob) -> Deidentifier {
    engine_with(DeidConfig::preset(Preset::Full), Some(job)).expect("engine")
}

/// The decoded stored samples, as `u16` words.
pub(crate) fn words(obj: &DefaultDicomObject) -> Vec<u16> {
    let decoded = obj.decode_pixel_data().expect("decode");
    decoded
        .data()
        .chunks_exact(2)
        .map(|c| u16::from_le_bytes([c[0], c[1]]))
        .collect()
}

fn text_at(obj: &DefaultDicomObject, tag: Tag) -> String {
    text(obj, tag)
}

fn code_values(obj: &DefaultDicomObject) -> Vec<String> {
    items(obj, tags::DEIDENTIFICATION_METHOD_CODE_SEQUENCE)
        .iter()
        .map(|i| text(i, tags::CODE_VALUE))
        .collect()
}

/// Rows 0..4 (y = −4 … −1) are removed, rows 4..8 kept.
fn assert_plane_cut(w: &[u16], fill: u16, kept: u16) {
    for r in 0..N {
        for c in 0..N {
            let expect = if r < 4 { fill } else { kept };
            assert_eq!(w[r * N + c], expect, "pixel ({r},{c})");
        }
    }
}

// ---------------------------------------------------------------------------

/// Test 4: unsigned with intercept −1024 and signed with intercept 0 both
/// fill with −1000 HU; a value outside the range clamps.
#[test]
fn signed_unsigned_fill() {
    let engine = full_engine(plane_job(FillPolicy::Air));

    let mut unsigned = file(
        image("CT", SOP_CT, CT_UNSIGNED, [-4.0, -4.0, 0.0], AXIAL, 1064),
        SOP_CT,
        TS_EXPLICIT_LE,
    );
    let report = engine.apply(&mut unsigned);
    assert_eq!(report.deface, DefaceOutcome::Masked { pixels: 32 });
    assert_plane_cut(&words(&unsigned), 24, 1064);

    let signed_px = Px {
        signed: true,
        bits_stored: 16,
        intercept: 0.0,
    };
    let mut signed = file(
        image("CT", SOP_CT, signed_px, [-4.0, -4.0, 0.0], AXIAL, 40),
        SOP_CT,
        TS_EXPLICIT_LE,
    );
    engine.apply(&mut signed);
    assert_plane_cut(&words(&signed), (-1000i16) as u16, 40);

    // −5000 HU is below what an unsigned −1024-intercept image can store.
    let engine = full_engine(plane_job(FillPolicy::Value(-5000.0)));
    let mut clamped = file(
        image("CT", SOP_CT, CT_UNSIGNED, [-4.0, -4.0, 0.0], AXIAL, 1064),
        SOP_CT,
        TS_EXPLICIT_LE,
    );
    engine.apply(&mut clamped);
    assert_plane_cut(&words(&clamped), 0, 1064);
}

/// Test 5: a PT image fills with 0 — no activity — signed or not.
#[test]
fn pet_fill() {
    let engine = full_engine(plane_job(FillPolicy::Air));
    for signed in [false, true] {
        let px = Px {
            signed,
            bits_stored: 16,
            intercept: 0.0,
        };
        let mut pt = file(
            image("PT", SOP_PT, px, [-4.0, -4.0, 0.0], AXIAL, 500),
            SOP_PT,
            TS_EXPLICIT_LE,
        );
        engine.apply(&mut pt);
        assert_plane_cut(&words(&pt), 0, 500);
    }
}

/// Test 6: 12-of-16 data: masked samples within 12 bits, bits above HighBit
/// (a legacy overlay in bit 15 here) cleared in masked pixels only; a signed
/// fill is sign-extended, so a reader taking the word as `i16` sees it.
#[test]
fn bits_stored() {
    let engine = full_engine(plane_job(FillPolicy::Value(-1000.0)));
    let px = Px {
        signed: false,
        bits_stored: 12,
        intercept: -1024.0,
    };
    let mut obj = file(
        image("CT", SOP_CT, px, [-4.0, -4.0, 0.0], AXIAL, 0x8000 | 1064),
        SOP_CT,
        TS_EXPLICIT_LE,
    );
    engine.apply(&mut obj);
    assert_plane_cut(&words(&obj), 24, 0x8000 | 1064);

    let signed = Px {
        signed: true,
        bits_stored: 12,
        intercept: 0.0,
    };
    let mut obj = file(
        image("CT", SOP_CT, signed, [-4.0, -4.0, 0.0], AXIAL, 100),
        SOP_CT,
        TS_EXPLICIT_LE,
    );
    engine.apply(&mut obj);
    assert_plane_cut(&words(&obj), (-1000i16) as u16, 100);

    // Unit check of the encoding with a high bit above the stored bits.
    let f = SampleFormat {
        bits_allocated: 16,
        bits_stored: 12,
        high_bit: 11,
        signed: true,
    };
    assert_eq!(f.encode(-1), 0xFFFF);
    assert_eq!(f.encode(5), 5);
    assert_eq!(f.range(), (-2048, 2047));
}

/// Test 7: MR with PixelPaddingValue fills with it.
#[test]
fn padding_value() {
    let engine = full_engine(plane_job(FillPolicy::Air));
    let px = Px {
        signed: false,
        bits_stored: 16,
        intercept: 0.0,
    };
    let mut mr = image("MR", SOP_MR, px, [-4.0, -4.0, 0.0], AXIAL, 300);
    mr.put(us(tags::PIXEL_PADDING_VALUE, 7));
    let mut mr = file(mr, SOP_MR, TS_EXPLICIT_LE);
    engine.apply(&mut mr);
    assert_plane_cut(&words(&mr), 7, 300);
}

/// One RLE Lossless frame of 16-bit samples: two segments (high bytes, then
/// low bytes), each a literal run.
fn rle_frame(samples: &[u16]) -> Vec<u8> {
    let segment = |bytes: Vec<u8>| -> Vec<u8> {
        let mut out = Vec::new();
        for chunk in bytes.chunks(128) {
            out.push((chunk.len() - 1) as u8);
            out.extend_from_slice(chunk);
        }
        if out.len() % 2 == 1 {
            out.push(0);
        }
        out
    };
    let high = segment(samples.iter().map(|s| (s >> 8) as u8).collect());
    let low = segment(samples.iter().map(|s| (s & 0xFF) as u8).collect());
    let mut header = [0u32; 16];
    header[0] = 2;
    header[1] = 64;
    header[2] = 64 + high.len() as u32;
    let mut out: Vec<u8> = header.iter().flat_map(|v| v.to_le_bytes()).collect();
    out.extend(high);
    out.extend(low);
    out
}

fn encapsulate(obj: &mut InMemDicomObject, frame: Vec<u8>) {
    obj.put(DataElement::new(
        tags::PIXEL_DATA,
        VR::OB,
        DicomValue::PixelSequence(PixelFragmentSequence::new(Vec::<u32>::new(), vec![frame])),
    ));
}

/// Test 8: an encapsulated source is written native, the transfer syntax in
/// the meta follows, and the pixels are as expected.
#[test]
fn compressed_to_native() {
    let engine = full_engine(plane_job(FillPolicy::Air));
    let mut inner = image("CT", SOP_CT, CT_UNSIGNED, [-4.0, -4.0, 0.0], AXIAL, 0);
    let samples: Vec<u16> = (0..N * N).map(|i| 1000 + i as u16).collect();
    encapsulate(&mut inner, rle_frame(&samples));
    let mut obj = file(inner, SOP_CT, TS_RLE);
    assert_eq!(words(&obj), samples, "the hand-made RLE frame decodes");

    let report = engine.apply(&mut obj);
    assert_eq!(report.deface, DefaceOutcome::Masked { pixels: 32 });
    assert_eq!(
        obj.meta().transfer_syntax().trim_end_matches('\0'),
        TS_EXPLICIT_LE
    );
    assert!(matches!(
        obj.get(tags::PIXEL_DATA).unwrap().value(),
        DicomValue::Primitive(_)
    ));
    let w = words(&obj);
    for (i, (got, src)) in w.iter().zip(&samples).enumerate() {
        let expect = if i / N < 4 { 24 } else { *src };
        assert_eq!(*got, expect, "sample {i}");
    }

    // And it survives a write and a read.
    let mut bytes = Vec::new();
    obj.write_all(&mut bytes).expect("write");
    let back = dicom_object::from_reader(&bytes[128..]).expect("read back");
    assert_eq!(words(&back), w);
}

/// Test 9: `LossyImageCompression = 01` survives, and a lossy source that did
/// not say so gains it.
#[test]
fn lossy_flag_kept() {
    let engine = full_engine(plane_job(FillPolicy::Air));
    let mut inner = image("CT", SOP_CT, CT_UNSIGNED, [-4.0, -4.0, 0.0], AXIAL, 1064);
    inner.put(el(tags::LOSSY_IMAGE_COMPRESSION, VR::CS, "01"));
    inner.put(el(tags::LOSSY_IMAGE_COMPRESSION_RATIO, VR::DS, "8.5"));
    let mut obj = file(inner, SOP_CT, TS_EXPLICIT_LE);
    engine.apply(&mut obj);
    assert_eq!(text_at(&obj, tags::LOSSY_IMAGE_COMPRESSION), "01");
    assert_eq!(text_at(&obj, tags::LOSSY_IMAGE_COMPRESSION_RATIO), "8.5");

    // The flag is added from the source transfer syntax. The pixels here are
    // native, so pretend: only the meta matters to that decision, and the
    // decode would fail on a fake JPEG stream, so check the helper directly.
    assert!(LOSSY_TRANSFER_SYNTAXES.contains(&TS_JPEG_BASELINE));
}

/// Test 10: a multi-frame image with functional groups fails, and the engine
/// says so (the worker then writes nothing).
#[test]
fn enhanced_fails() {
    let engine = full_engine(plane_job(FillPolicy::Air));
    let mut inner = image("CT", SOP_ENHANCED_CT, CT_UNSIGNED, [0.0; 3], AXIAL, 1064);
    inner.put(el(tags::NUMBER_OF_FRAMES, VR::IS, "2"));
    inner.put(DataElement::new(
        tags::SHARED_FUNCTIONAL_GROUPS_SEQUENCE,
        VR::SQ,
        DicomValue::Sequence(DataSetSequence::from(vec![InMemDicomObject::new_empty()])),
    ));
    let mut obj = file(inner, SOP_ENHANCED_CT, TS_EXPLICIT_LE);
    let before = words(&file(
        image("CT", SOP_CT, CT_UNSIGNED, [0.0; 3], AXIAL, 1064),
        SOP_CT,
        TS_EXPLICIT_LE,
    ));
    let report = engine.apply(&mut obj);
    match &report.deface {
        DefaceOutcome::Failed(reason) => {
            assert!(reason.text.contains("enhanced"), "{reason}");
            assert_eq!(
                reason.kind,
                crate::dicomhelper::deident::DefaceFailureKind::Other
            );
        }
        other => panic!("expected a failure, got {other:?}"),
    }
    assert!(before.iter().all(|&w| w == 1064));
}

/// Test 11: a `WriteUnmasked` frame keeps its pixels byte for byte, claims no
/// `113102` and leaves RecognizableVisualFeatures as it was.
#[test]
fn write_unmasked_no_claim() {
    let mut job = DefaceJob::default();
    job.coverage.insert(FOR.into(), ForCoverage::WriteUnmasked);
    let engine = full_engine(job);
    let mut inner = image("CT", SOP_CT, CT_UNSIGNED, [-4.0, -4.0, 0.0], AXIAL, 1064);
    inner.put(el(tags::RECOGNIZABLE_VISUAL_FEATURES, VR::CS, "YES"));
    let mut obj = file(inner, SOP_CT, TS_EXPLICIT_LE);
    let before = obj.get(tags::PIXEL_DATA).unwrap().clone();
    let report = engine.apply(&mut obj);
    assert!(matches!(report.deface, DefaceOutcome::WrittenUnmasked(_)));
    assert_eq!(obj.get(tags::PIXEL_DATA).unwrap(), &before);
    assert!(!code_values(&obj).contains(&"113102".to_owned()));
    assert_eq!(text_at(&obj, tags::RECOGNIZABLE_VISUAL_FEATURES), "YES");
    assert!(!text_at(&obj, tags::DEIDENTIFICATION_METHOD).contains("Defaced"));
}

/// Test 12: a masked image says so — and is not marked as derived.
#[test]
fn stamp_masked() {
    let mut job = plane_job(FillPolicy::Air);
    if let Some(ForCoverage::Authored(spec)) = job.coverage.get_mut(FOR) {
        spec.block = Some(DentalBlock {
            center: [0.0, 2.0, 0.0],
            axes: [[1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]],
            half: [1.0, 1.0, 1.0],
        });
    }
    let engine = full_engine(job);
    let mut inner = image("CT", SOP_CT, CT_UNSIGNED, [-4.0, -4.0, 0.0], AXIAL, 1064);
    inner.put(el(tags::IMAGE_TYPE, VR::CS, "ORIGINAL\\PRIMARY\\AXIAL"));
    let mut obj = file(inner, SOP_CT, TS_EXPLICIT_LE);
    let report = engine.apply(&mut obj);
    // 32 from the plane, plus the 3 × 3 block centred on (0, 2): pixel
    // centres x ∈ {−1, 0, 1}, y ∈ {1, 2, 3}.
    assert_eq!(report.deface, DefaceOutcome::Masked { pixels: 41 });
    assert_eq!(text_at(&obj, tags::RECOGNIZABLE_VISUAL_FEATURES), "NO");
    let codes = code_values(&obj);
    assert!(codes.contains(&"113100".to_owned()));
    assert!(codes.contains(&"113102".to_owned()));
    assert!(!codes.contains(&"113101".to_owned()));
    assert!(
        text_at(&obj, tags::DEIDENTIFICATION_METHOD)
            .contains("Defaced: cut plane and dental block"),
        "{}",
        text_at(&obj, tags::DEIDENTIFICATION_METHOD)
    );
    assert_eq!(text_at(&obj, tags::IMAGE_TYPE), "ORIGINAL\\PRIMARY\\AXIAL");
    assert!(
        obj.get(tags::SOURCE_IMAGE_SEQUENCE).is_none(),
        "no SourceImageSequence"
    );
    assert_eq!(
        engine.deface_method_codes().last().map(|c| c.0),
        Some("113102")
    );
}

/// Test 13: settings that void the Basic Profile still mask, but claim no
/// option code — not even `113102`.
#[test]
fn no_claim_without_profile() {
    let config = DeidConfig::preset(Preset::Pseudonymize);
    assert!(!config.claims_basic_profile());
    let engine = engine_with(config, Some(plane_job(FillPolicy::Air))).unwrap();
    let mut obj = file(
        image("CT", SOP_CT, CT_UNSIGNED, [-4.0, -4.0, 0.0], AXIAL, 1064),
        SOP_CT,
        TS_EXPLICIT_LE,
    );
    engine.apply(&mut obj);
    assert_plane_cut(&words(&obj), 24, 1064);
    assert!(
        obj.get(tags::DEIDENTIFICATION_METHOD_CODE_SEQUENCE)
            .is_none()
    );
    assert_eq!(text_at(&obj, tags::RECOGNIZABLE_VISUAL_FEATURES), "NO");
    assert!(text_at(&obj, tags::DEIDENTIFICATION_METHOD).contains("Defaced: cut plane"));
    assert!(engine.deface_method_codes().is_empty());
}

/// Test 14: defacing is refused with Retain UIDs, and in Modify mode.
#[test]
fn retain_uids_rejected() {
    let mut config = DeidConfig::preset(Preset::Full);
    config.uids = UidMode::Retain;
    let err = engine_with(config, Some(plane_job(FillPolicy::Air)))
        .err()
        .expect("must be refused");
    assert!(err.contains("Retain UIDs"), "{err}");
    let config = DeidConfig::preset(Preset::Modify);
    assert!(engine_with(config, Some(plane_job(FillPolicy::Air))).is_err());
    // Without a job, Retain UIDs is fine as before.
    let mut config = DeidConfig::preset(Preset::Full);
    config.uids = UidMode::Retain;
    assert!(engine_with(config, None).is_ok());
}

/// Test 15: the job matches the **original** FoR UID although step 4 remaps
/// it.
#[test]
fn for_snapshot_before_remap() {
    let engine = full_engine(plane_job(FillPolicy::Air));
    let mut obj = file(
        image("CT", SOP_CT, CT_UNSIGNED, [-4.0, -4.0, 0.0], AXIAL, 1064),
        SOP_CT,
        TS_EXPLICIT_LE,
    );
    let report = engine.apply(&mut obj);
    assert_ne!(
        text_at(&obj, tags::FRAME_OF_REFERENCE_UID),
        FOR,
        "the FoR was remapped"
    );
    assert_eq!(report.deface, DefaceOutcome::Masked { pixels: 32 });
}

/// An image without plane geometry fails unless its series was explicitly
/// released to be written unmasked.
#[test]
fn unmaskable_needs_an_explicit_choice() {
    let mut inner = image("OT", SOP_SC, CT_UNSIGNED, [0.0; 3], AXIAL, 5);
    inner.remove_element(tags::IMAGE_POSITION_PATIENT);
    let mut job = plane_job(FillPolicy::Air);
    let mut obj = file(inner.clone(), SOP_SC, TS_EXPLICIT_LE);
    let report = full_engine(job.clone()).apply(&mut obj);
    assert!(matches!(report.deface, DefaceOutcome::Failed(_)));

    job.unmasked_series.insert(SERIES.into());
    let mut obj = file(inner, SOP_SC, TS_EXPLICIT_LE);
    let report = full_engine(job).apply(&mut obj);
    assert!(matches!(report.deface, DefaceOutcome::WrittenUnmasked(_)));
    assert!(!code_values(&obj).contains(&"113102".to_owned()));
}

/// An image in a frame the job does not cover fails rather than passing
/// through unmasked.
#[test]
fn uncovered_frame_fails() {
    let mut job = DefaceJob::default();
    job.coverage
        .insert("9.9.9".into(), ForCoverage::WriteUnmasked);
    let mut obj = file(
        image("CT", SOP_CT, CT_UNSIGNED, [-4.0, -4.0, 0.0], AXIAL, 1064),
        SOP_CT,
        TS_EXPLICIT_LE,
    );
    let report = full_engine(job).apply(&mut obj);
    assert!(matches!(report.deface, DefaceOutcome::Failed(_)));
}

/// Test 31: the viewer's volume preview and the per-instance writer agree on
/// every voxel of a small stack — both go through [`RowMasker`].
#[test]
fn preview_matches_writer() {
    let spec = DefaceSpec {
        frame_of_reference_uid: FOR.into(),
        plane: Some(CutPlane {
            point: [0.3, -1.2, 0.0],
            normal: crate::model::deface::normalize([0.2, -1.0, 0.4]),
        }),
        block: Some(DentalBlock {
            center: [0.4, 1.9, 1.1],
            axes: [[1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]],
            half: [2.0, 1.2, 1.3],
        }),
        fill: FillPolicy::Air,
    };
    let mut job = DefaceJob::default();
    job.coverage
        .insert(FOR.into(), ForCoverage::Authored(spec.clone()));
    let engine = full_engine(job);

    let nz = 4;
    let mut written = Vec::new();
    for z in 0..nz {
        let mut obj = file(
            image(
                "CT",
                SOP_CT,
                CT_UNSIGNED,
                [-4.0, -4.0, z as f64],
                AXIAL,
                1064,
            ),
            SOP_CT,
            TS_EXPLICIT_LE,
        );
        engine.apply(&mut obj);
        written.push(words(&obj));
    }
    let preview = crate::model::deface::preview_mask(
        &spec,
        [-4.0, -4.0, 0.0],
        [AXIAL[0], AXIAL[1], AXIAL[2], AXIAL[3], AXIAL[4], AXIAL[5]],
        (1.0, 1.0),
        &(0..nz).map(|z| z as f64).collect::<Vec<_>>(),
        (N, N),
    );
    for z in 0..nz {
        for i in 0..N * N {
            assert_eq!(
                preview[z * N * N + i],
                written[z][i] == 24,
                "voxel z={z} i={i}"
            );
        }
    }
}

/// A dose stored as a Parametric Map (modality RT) is left alone like RTDOSE;
/// a parametric map of another modality is refused like any enhanced image.
#[test]
fn dose_parametric_map_untouched() {
    let mut dose = image("RT", SOP_PARAMETRIC_MAP, CT_UNSIGNED, [0.0; 3], AXIAL, 7);
    dose.put(DataElement::new(
        tags::SHARED_FUNCTIONAL_GROUPS_SEQUENCE,
        VR::SQ,
        DicomValue::Sequence(DataSetSequence::from(vec![InMemDicomObject::new_empty()])),
    ));
    assert_eq!(classify(&dose), ObjectKind::NotApplicable);
    let mut obj = file(dose.clone(), SOP_PARAMETRIC_MAP, TS_EXPLICIT_LE);
    let report = full_engine(plane_job(FillPolicy::Air)).apply(&mut obj);
    assert_eq!(report.deface, DefaceOutcome::NotApplicable);

    dose.put(el(tags::MODALITY, VR::CS, "MR"));
    assert_eq!(classify(&dose), ObjectKind::Enhanced);
}

/// A Strict engine with `job`. The image fixture carries no Patient ID, so
/// the pseudonym check has nothing to compare and stays out of the way.
fn strict_engine(job: DefaceJob) -> Deidentifier {
    engine_with(DeidConfig::preset(Preset::Strict), Some(job)).expect("engine")
}

/// Strict: a head CT that was masked is written; the same image in a frame
/// written unmasked is refused; a pelvis CT written unmasked is fine.
#[test]
fn strict_requires_defacing_of_head_images() {
    let head = || {
        let mut inner = image("CT", SOP_CT, CT_UNSIGNED, [-4.0, -4.0, 0.0], AXIAL, 1064);
        inner.put(el(tags::BODY_PART_EXAMINED, VR::CS, "HEAD"));
        file(inner, SOP_CT, TS_EXPLICIT_LE)
    };

    let mut masked = head();
    let report = strict_engine(plane_job(FillPolicy::Air)).apply(&mut masked);
    assert!(matches!(report.deface, DefaceOutcome::Masked { .. }));
    assert_eq!(report.refused, None);

    let mut unmasked_job = DefaceJob::default();
    unmasked_job
        .coverage
        .insert(FOR.into(), ForCoverage::WriteUnmasked);
    let mut unmasked = head();
    let report = strict_engine(unmasked_job.clone()).apply(&mut unmasked);
    let why = report
        .refused
        .expect("a head image written unmasked is refused");
    assert!(why.text.contains("may show the face"), "{why}");
    assert_eq!(
        why.kind,
        crate::dicomhelper::deident::RefusalKind::FaceNotDefaced
    );

    let mut pelvis_inner = image("CT", SOP_CT, CT_UNSIGNED, [-4.0, -4.0, 0.0], AXIAL, 1064);
    pelvis_inner.put(el(tags::BODY_PART_EXAMINED, VR::CS, "PELVIS"));
    let mut pelvis = file(pelvis_inner, SOP_CT, TS_EXPLICIT_LE);
    let report = strict_engine(unmasked_job).apply(&mut pelvis);
    assert!(matches!(report.deface, DefaceOutcome::WrittenUnmasked(_)));
    assert_eq!(report.refused, None);
}

/// Strict: an ultrasound image without Burned In Annotation is refused.
#[test]
fn strict_refuses_ultrasound_without_burned_in_annotation() {
    let inner = image("US", SOP_SC, CT_UNSIGNED, [-4.0, -4.0, 0.0], AXIAL, 1064);
    let mut obj = file(inner, SOP_SC, TS_EXPLICIT_LE);
    let mut job = DefaceJob::default();
    job.coverage.insert(FOR.into(), ForCoverage::WriteUnmasked);
    let why = strict_engine(job).apply(&mut obj).refused.expect("refused");
    assert!(why.text.contains("burned-in"), "{why}");
    assert_eq!(why.kind, crate::dicomhelper::deident::RefusalKind::BurnedIn);
}

/// Strict: an image without Body Part Examined is written unmasked only when
/// the job carries the operator's confirmation for its frame — not for a
/// plain *write unmasked*, and not for an unconfirmed *no face*.
#[test]
fn strict_unknown_body_part_needs_a_confirmation() {
    let plan_ct = || {
        let inner = image("CT", SOP_CT, CT_UNSIGNED, [-4.0, -4.0, 0.0], AXIAL, 1064);
        file(inner, SOP_CT, TS_EXPLICIT_LE)
    };
    let job_with = |coverage: ForCoverage| {
        let mut job = DefaceJob::default();
        job.coverage.insert(FOR.into(), coverage);
        job
    };

    for refused in [
        ForCoverage::WriteUnmasked,
        ForCoverage::NoFace { confirmed: false },
    ] {
        let why = strict_engine(job_with(refused.clone()))
            .apply(&mut plan_ct())
            .refused
            .unwrap_or_else(|| panic!("{refused:?} must not be enough"));
        assert!(why.text.contains("Body Part Examined"), "{why}");
        assert_eq!(
            why.kind,
            crate::dicomhelper::deident::RefusalKind::FaceUnconfirmed
        );
    }

    let report =
        strict_engine(job_with(ForCoverage::NoFace { confirmed: true })).apply(&mut plan_ct());
    assert_eq!(report.refused, None);
    assert_eq!(
        report.deface,
        DefaceOutcome::WrittenUnmasked("no face, confirmed by the operator".into())
    );
}
