//! RTSTRUCT / SEG clipping — plan-57 §10 tests 20–28. Built in code; no
//! fixture paths.

use std::collections::HashMap;

use dicom_core::value::{DataSetSequence, Value as DicomValue};
use dicom_core::{DataElement, PrimitiveValue, Tag, VR};
use dicom_object::DefaultDicomObject;
use dicom_object::mem::InMemDicomObject;
use i_overlay::core::fill_rule::FillRule;
use i_overlay::core::overlay_rule::OverlayRule;
use i_overlay::float::single::SingleFloatOverlay;

use super::*;
use crate::dicomhelper::deident::deface::tests::{el, file, us};
use crate::model::deface::{CutPlane, DefaceSpec, DentalBlock, FillPolicy};
use dicom_dictionary_std::tags;

const FOR: &str = "1.2.3.4.5.9.7";
const TS_EXPLICIT_LE: &str = "1.2.840.10008.1.2.1";
const SOP_RTSTRUCT: &str = "1.2.840.10008.5.1.4.1.1.481.3";
const SOP_SEG: &str = "1.2.840.10008.5.1.4.1.1.66.4";
const IDENTITY: [[f64; 3]; 3] = [[1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]];

fn seq(tag: Tag, items: Vec<InMemDicomObject>) -> DataElement<InMemDicomObject> {
    DataElement::new(
        tag,
        VR::SQ,
        DicomValue::Sequence(DataSetSequence::from(items)),
    )
}

/// The plane `y < cut` is removed (normal −y).
fn below(cut: f64) -> DefaceSpec {
    DefaceSpec {
        frame_of_reference_uid: FOR.into(),
        plane: Some(CutPlane {
            point: [0.0, cut, 0.0],
            normal: [0.0, -1.0, 0.0],
        }),
        block: None,
        fill: FillPolicy::Air,
    }
}

fn block(center: [f64; 3], half: [f64; 3]) -> DefaceSpec {
    DefaceSpec {
        frame_of_reference_uid: FOR.into(),
        plane: None,
        block: Some(DentalBlock {
            center,
            axes: IDENTITY,
            half,
        }),
        fill: FillPolicy::Air,
    }
}

/// A contour item on z = 0 from 2-D points.
fn contour(kind: &str, number: i64, xy: &[[f64; 2]]) -> InMemDicomObject {
    let data: Vec<String> = xy
        .iter()
        .flat_map(|p| [p[0], p[1], 0.0])
        .map(|v| format!("{v}"))
        .collect();
    InMemDicomObject::from_element_iter(vec![
        seq(
            tags::CONTOUR_IMAGE_SEQUENCE,
            vec![InMemDicomObject::from_element_iter(vec![el(
                tags::REFERENCED_SOP_INSTANCE_UID,
                VR::UI,
                "1.2.3.4.5.6.1",
            )])],
        ),
        el(tags::CONTOUR_GEOMETRIC_TYPE, VR::CS, kind),
        el(
            tags::NUMBER_OF_CONTOUR_POINTS,
            VR::IS,
            &xy.len().to_string(),
        ),
        el(tags::CONTOUR_NUMBER, VR::IS, &number.to_string()),
        el(Tag(0x3006, 0x0049), VR::IS, "1"),
        DataElement::new(
            tags::CONTOUR_DATA,
            VR::DS,
            PrimitiveValue::Strs(data.into()),
        ),
    ])
}

fn square(x0: f64, y0: f64, x1: f64, y1: f64) -> Vec<[f64; 2]> {
    vec![[x0, y0], [x1, y0], [x1, y1], [x0, y1]]
}

/// A structure set with one ROI per entry of `rois` (numbered from 1).
fn rtstruct(rois: Vec<Vec<InMemDicomObject>>) -> DefaultDicomObject {
    let ss_rois = (1..=rois.len())
        .map(|n| {
            InMemDicomObject::from_element_iter(vec![
                el(tags::ROI_NUMBER, VR::IS, &n.to_string()),
                el(tags::REFERENCED_FRAME_OF_REFERENCE_UID, VR::UI, FOR),
                el(tags::ROI_NAME, VR::LO, &format!("ROI {n}")),
                el(tags::ROI_VOLUME, VR::DS, "123.4"),
            ])
        })
        .collect();
    let observations = (1..=rois.len())
        .map(|n| {
            InMemDicomObject::from_element_iter(vec![
                el(tags::OBSERVATION_NUMBER, VR::IS, &n.to_string()),
                el(tags::REFERENCED_ROI_NUMBER, VR::IS, &n.to_string()),
            ])
        })
        .collect();
    let roi_contours = rois
        .into_iter()
        .enumerate()
        .map(|(i, contours)| {
            InMemDicomObject::from_element_iter(vec![
                el(tags::REFERENCED_ROI_NUMBER, VR::IS, &(i + 1).to_string()),
                seq(tags::CONTOUR_SEQUENCE, contours),
            ])
        })
        .collect();
    file(
        InMemDicomObject::from_element_iter(vec![
            el(tags::SOP_CLASS_UID, VR::UI, SOP_RTSTRUCT),
            el(tags::SOP_INSTANCE_UID, VR::UI, "1.2.3.4.5.6.9"),
            seq(tags::STRUCTURE_SET_ROI_SEQUENCE, ss_rois),
            seq(tags::ROI_CONTOUR_SEQUENCE, roi_contours),
            seq(tags::RTROI_OBSERVATIONS_SEQUENCE, observations),
        ]),
        SOP_RTSTRUCT,
        TS_EXPLICIT_LE,
    )
}

fn clip(obj: &mut DefaultDicomObject, spec: &DefaceSpec, n_rois: i64) -> (usize, usize) {
    let rois: HashMap<i64, Option<(DefaceSpec, bool)>> = (1..=n_rois)
        .map(|n| (n, Some((spec.clone(), false))))
        .collect();
    clip_rtstruct(obj, &rois).expect("clip")
}

/// The contour items of ROI `n` (1-based).
fn contours_of(obj: &DefaultDicomObject, n: usize) -> Vec<InMemDicomObject> {
    let roi = &items(obj, tags::ROI_CONTOUR_SEQUENCE)[n - 1];
    items(roi, tags::CONTOUR_SEQUENCE).to_vec()
}

fn xy_of(item: &InMemDicomObject) -> Vec<[f64; 2]> {
    contour_points(item).iter().map(|p| [p[0], p[1]]).collect()
}

/// Element-by-element identity. `PartialEq` cannot say it: dicom-core's
/// undefined `Length` (every sequence here) never compares equal, not even
/// with itself.
fn same(a: &[InMemDicomObject], b: &[InMemDicomObject]) -> bool {
    format!("{a:?}") == format!("{b:?}")
}

fn area(poly: &[[f64; 2]]) -> f64 {
    signed_area(poly).abs()
}

/// The area the XOR convention gives a set of contours on one plane.
fn xor_area(contours: &[Vec<[f64; 2]>]) -> f64 {
    let empty: Vec<Vec<[f64; 2]>> = Vec::new();
    let shapes =
        contours
            .to_vec()
            .overlay_as::<i64>(&empty, OverlayRule::Subject, FillRule::EvenOdd);
    area_of(&shapes)
}

// ---------------------------------------------------------------------------

/// Test 20: a square crossing the plane is cut to the kept part, and the
/// point count matches the data.
#[test]
fn contour_half_plane() {
    let mut obj = rtstruct(vec![vec![contour(
        "CLOSED_PLANAR",
        1,
        &square(-10.0, -10.0, 10.0, 10.0),
    )]]);
    let (cut, removed) = clip(&mut obj, &below(-0.5), 1);
    assert_eq!((cut, removed), (1, 0));
    let items = contours_of(&obj, 1);
    assert_eq!(items.len(), 1);
    let xy = xy_of(&items[0]);
    assert_eq!(xy.len(), 4, "{xy:?}");
    assert_eq!(int(&items[0], tags::NUMBER_OF_CONTOUR_POINTS), Some(4));
    assert!((area(&xy) - 20.0 * 10.5).abs() < 1e-6, "{}", area(&xy));
    assert!(xy.iter().all(|p| p[1] >= -0.5 - 1e-9));
    assert!(contour_points(&items[0]).iter().all(|p| p[2] == 0.0));
    assert!(
        items[0].get(Tag(0x3006, 0x0049)).is_none(),
        "AttachedContours"
    );
    assert!(
        items[0].get(tags::CONTOUR_IMAGE_SEQUENCE).is_some(),
        "ContourImageSequence"
    );
}

/// Test 21: a U cut across both arms is two contours, not one bridged polygon.
#[test]
fn concave_split() {
    // U open towards +y: base y ∈ [0, 3], arms x ∈ [−10, −5] and [5, 10].
    let u = vec![
        [-10.0, 0.0],
        [10.0, 0.0],
        [10.0, 10.0],
        [5.0, 10.0],
        [5.0, 3.0],
        [-5.0, 3.0],
        [-5.0, 10.0],
        [-10.0, 10.0],
    ];
    let mut obj = rtstruct(vec![vec![contour("CLOSED_PLANAR", 4, &u)]]);
    clip(&mut obj, &below(5.0), 1);
    let items = contours_of(&obj, 1);
    assert_eq!(items.len(), 2);
    let mut areas: Vec<f64> = items.iter().map(|i| area(&xy_of(i))).collect();
    areas.sort_by(f64::total_cmp);
    assert!((areas[0] - 25.0).abs() < 1e-6 && (areas[1] - 25.0).abs() < 1e-6);
    // The first piece keeps the item's number; the second gets a new one.
    let numbers: Vec<i64> = items
        .iter()
        .map(|i| int(i, tags::CONTOUR_NUMBER).unwrap())
        .collect();
    assert_eq!(numbers, vec![4, 5]);
}

/// Test 22: a box wholly inside a contour leaves the outer contour plus a hole
/// contour on the same plane; the XOR area is outer − box.
#[test]
fn block_hole_xor() {
    let mut obj = rtstruct(vec![vec![contour(
        "CLOSED_PLANAR",
        1,
        &square(-10.0, -10.0, 10.0, 10.0),
    )]]);
    clip(&mut obj, &block([1.0, 2.0, 0.0], [3.0, 2.0, 5.0]), 1);
    let pieces: Vec<Vec<[f64; 2]>> = contours_of(&obj, 1).iter().map(xy_of).collect();
    assert_eq!(pieces.len(), 2);
    assert!((xor_area(&pieces) - (400.0 - 24.0)).abs() < 1e-6);
    // A slice above the box is untouched.
    let mut obj = rtstruct(vec![vec![contour(
        "CLOSED_PLANAR",
        1,
        &square(-10.0, -10.0, 10.0, 10.0),
    )]]);
    let before = contours_of(&obj, 1);
    clip(&mut obj, &block([1.0, 2.0, 20.0], [3.0, 2.0, 5.0]), 1);
    assert!(same(&contours_of(&obj, 1), &before));
}

/// Test 23: an ROI whose hole is a nested contour, clipped contour by contour,
/// has the XOR area of the composed region minus the removed part.
#[test]
fn xor_distributes() {
    let outer = square(-10.0, -10.0, 10.0, 10.0);
    let hole = square(-4.0, -4.0, 4.0, 4.0);
    let mut obj = rtstruct(vec![vec![
        contour("CLOSED_PLANAR", 1, &outer),
        contour("CLOSED_PLANAR", 2, &hole),
    ]]);
    clip(&mut obj, &below(1.0), 1);
    let pieces: Vec<Vec<[f64; 2]>> = contours_of(&obj, 1).iter().map(xy_of).collect();

    let composed = vec![outer, hole];
    let removed = vec![square(-50.0, -50.0, 50.0, 1.0)];
    let expected = composed.overlay_as::<i64>(&removed, OverlayRule::Difference, FillRule::EvenOdd);
    let expected_area = area_of(&expected);
    assert!((expected_area - (20.0 * 9.0 - 8.0 * 3.0)).abs() < 1e-6);
    assert!((xor_area(&pieces) - expected_area).abs() < 1e-6);
}

/// Test 24: an ROI wholly removed keeps its StructureSetROI and Observations
/// entries and loses only its ContourSequence; a clipped ROI loses ROIVolume.
#[test]
fn roi_kept_when_empty() {
    let mut obj = rtstruct(vec![
        vec![contour(
            "CLOSED_PLANAR",
            1,
            &square(-10.0, -20.0, 10.0, -12.0),
        )],
        vec![contour(
            "CLOSED_PLANAR",
            1,
            &square(-10.0, 10.0, 10.0, 20.0),
        )],
    ]);
    let (cut, removed) = clip(&mut obj, &below(-0.5), 2);
    assert_eq!((cut, removed), (0, 1));
    let roi_contours = items(&obj, tags::ROI_CONTOUR_SEQUENCE);
    assert_eq!(roi_contours.len(), 2);
    assert!(roi_contours[0].get(tags::CONTOUR_SEQUENCE).is_none());
    assert_eq!(items(&obj, tags::RTROI_OBSERVATIONS_SEQUENCE).len(), 2);
    let ss = items(&obj, tags::STRUCTURE_SET_ROI_SEQUENCE);
    assert_eq!(ss.len(), 2);
    assert!(
        ss[0].get(tags::ROI_VOLUME).is_none(),
        "clipped ROI: volume removed"
    );
    assert!(
        ss[1].get(tags::ROI_VOLUME).is_some(),
        "untouched ROI keeps it"
    );
}

/// Test 25: a POINT in the region goes; an open polyline crossing the plane
/// twice becomes two runs.
#[test]
fn points_and_open() {
    let mut obj = rtstruct(vec![
        vec![
            contour("POINT", 1, &[[0.0, -5.0]]),
            contour("POINT", 2, &[[0.0, 5.0]]),
        ],
        vec![contour(
            "OPEN_PLANAR",
            1,
            &[[-10.0, 5.0], [0.0, -5.0], [10.0, 5.0]],
        )],
    ]);
    clip(&mut obj, &below(0.0), 2);
    let points = contours_of(&obj, 1);
    assert_eq!(points.len(), 1);
    assert_eq!(xy_of(&points[0]), vec![[0.0, 5.0]]);

    let runs: Vec<Vec<[f64; 2]>> = contours_of(&obj, 2).iter().map(xy_of).collect();
    assert_eq!(runs.len(), 2, "{runs:?}");
    assert_eq!(runs[0], vec![[-10.0, 5.0], [-5.0, 0.0]]);
    assert_eq!(runs[1], vec![[5.0, 0.0], [10.0, 5.0]]);
}

/// Test 26: a contour wholly in the kept region is byte-identical.
#[test]
fn untouched_contour_identical() {
    let mut obj = rtstruct(vec![vec![contour(
        "CLOSED_PLANAR",
        1,
        &square(-10.0, 10.0, 10.0, 20.0),
    )]]);
    let before = contours_of(&obj, 1);
    let (cut, removed) = clip(&mut obj, &below(-0.5), 1);
    assert_eq!((cut, removed), (0, 0));
    assert!(same(&contours_of(&obj, 1), &before));
    assert!(
        items(&obj, tags::STRUCTURE_SET_ROI_SEQUENCE)[0]
            .get(tags::ROI_VOLUME)
            .is_some()
    );
}

// ---------------------------------------------------------------------------
// SEG
// ---------------------------------------------------------------------------

const SEG_N: usize = 3;

/// A SEG of `nframes` axial `3 × 3` frames at z = 0, 1, 2, … with 1 mm pixels
/// centred on x, y ∈ {−1, 0, 1}.
fn seg(
    seg_type: &str,
    bits: u16,
    nframes: usize,
    pixel_data: PrimitiveValue,
) -> DefaultDicomObject {
    let frame = |z: usize| {
        InMemDicomObject::from_element_iter(vec![
            seq(
                tags::PLANE_POSITION_SEQUENCE,
                vec![InMemDicomObject::from_element_iter(vec![el(
                    tags::IMAGE_POSITION_PATIENT,
                    VR::DS,
                    &format!("-1\\-1\\{z}"),
                )])],
            ),
            seq(
                tags::SEGMENT_IDENTIFICATION_SEQUENCE,
                vec![InMemDicomObject::from_element_iter(vec![us(
                    tags::REFERENCED_SEGMENT_NUMBER,
                    1,
                )])],
            ),
        ])
    };
    let shared = InMemDicomObject::from_element_iter(vec![
        seq(
            tags::PLANE_ORIENTATION_SEQUENCE,
            vec![InMemDicomObject::from_element_iter(vec![el(
                tags::IMAGE_ORIENTATION_PATIENT,
                VR::DS,
                "1\\0\\0\\0\\1\\0",
            )])],
        ),
        seq(
            tags::PIXEL_MEASURES_SEQUENCE,
            vec![InMemDicomObject::from_element_iter(vec![el(
                tags::PIXEL_SPACING,
                VR::DS,
                "1\\1",
            )])],
        ),
    ]);
    let vr = if bits == 16 { VR::OW } else { VR::OB };
    file(
        InMemDicomObject::from_element_iter(vec![
            el(tags::SOP_CLASS_UID, VR::UI, SOP_SEG),
            el(tags::FRAME_OF_REFERENCE_UID, VR::UI, FOR),
            el(tags::NUMBER_OF_FRAMES, VR::IS, &nframes.to_string()),
            us(tags::ROWS, SEG_N as u16),
            us(tags::COLUMNS, SEG_N as u16),
            us(tags::BITS_ALLOCATED, bits),
            us(tags::BITS_STORED, bits),
            us(tags::HIGH_BIT, bits - 1),
            el(tags::SEGMENTATION_TYPE, VR::CS, seg_type),
            seq(tags::SHARED_FUNCTIONAL_GROUPS_SEQUENCE, vec![shared]),
            seq(
                tags::PER_FRAME_FUNCTIONAL_GROUPS_SEQUENCE,
                (0..nframes).map(frame).collect(),
            ),
            DataElement::new(tags::PIXEL_DATA, vr, pixel_data),
        ]),
        SOP_SEG,
        TS_EXPLICIT_LE,
    )
}

fn pixel_bytes(obj: &DefaultDicomObject) -> Vec<u8> {
    match obj.get(tags::PIXEL_DATA).unwrap().value() {
        DicomValue::Primitive(PrimitiveValue::U16(w)) => {
            w.iter().flat_map(|v| v.to_le_bytes()).collect()
        }
        DicomValue::Primitive(p) => p.to_bytes().into_owned(),
        _ => panic!("not native"),
    }
}

/// Test 27: BINARY frames of 9 bits do not start on byte boundaries; exactly
/// the masked bits are cleared, across frame borders.
#[test]
fn seg_binary_unaligned() {
    let nframes = 3;
    let total_bits = nframes * SEG_N * SEG_N;
    let all_set = vec![0xFFu8; total_bits.div_ceil(8)];
    let mut obj = seg("BINARY", 1, nframes, PrimitiveValue::U8(all_set.into()));
    // Row 0 (y = −1) of every frame is removed.
    let (frames, voxels) = clip_seg(&mut obj, &below(-0.5)).unwrap();
    assert_eq!((frames, voxels), (3, 9));
    let bytes = pixel_bytes(&obj);
    for bit in 0..total_bits {
        let in_frame = bit % (SEG_N * SEG_N);
        let row = in_frame / SEG_N;
        let set = (bytes[bit >> 3] >> (bit & 7)) & 1 == 1;
        assert_eq!(set, row != 0, "bit {bit}");
    }
    // Padding bits past the last frame are not ours to touch.
    assert_eq!(
        bytes[total_bits >> 3] >> (total_bits & 7),
        0xFF >> (total_bits & 7)
    );
}

/// Test 28: FRACTIONAL and LABELMAP samples are zeroed; empty frames are kept
/// and the frame count is unchanged.
#[test]
fn seg_fractional_labelmap() {
    // The block covers frame 1 only, all nine pixels: that frame ends empty.
    let spec = block([0.0, 0.0, 1.0], [2.0, 2.0, 0.4]);

    let mut fractional = seg(
        "FRACTIONAL",
        8,
        3,
        PrimitiveValue::U8(vec![200u8; 27].into()),
    );
    let (frames, voxels) = clip_seg(&mut fractional, &spec).unwrap();
    assert_eq!((frames, voxels), (1, 9));
    let bytes = pixel_bytes(&fractional);
    assert_eq!(bytes.len(), 27);
    for (i, b) in bytes.iter().enumerate() {
        assert_eq!(*b, if (9..18).contains(&i) { 0 } else { 200 }, "sample {i}");
    }
    assert_eq!(int(&fractional, tags::NUMBER_OF_FRAMES), Some(3));
    assert_eq!(
        items(&fractional, tags::PER_FRAME_FUNCTIONAL_GROUPS_SEQUENCE).len(),
        3
    );

    let mut labelmap = seg(
        "LABELMAP",
        16,
        3,
        PrimitiveValue::U16(vec![300u16; 27].into()),
    );
    let (frames, voxels) = clip_seg(&mut labelmap, &spec).unwrap();
    assert_eq!((frames, voxels), (1, 9));
    let words: Vec<u16> = pixel_bytes(&labelmap)
        .chunks_exact(2)
        .map(|c| u16::from_le_bytes([c[0], c[1]]))
        .collect();
    for (i, w) in words.iter().enumerate() {
        assert_eq!(*w, if (9..18).contains(&i) { 0 } else { 300 }, "sample {i}");
    }
}

/// A clipped RTSTRUCT claims `113102` but has no General Image module, so no
/// RecognizableVisualFeatures.
#[test]
fn rtstruct_claim_through_the_engine() {
    use std::sync::Arc;

    use crate::dicomhelper::deident::{
        DatePolicy, DefaceOutcome, DeidConfig, Deidentifier, Preset, UidMapper,
    };
    use crate::model::deface::{DefaceJob, ForCoverage};

    let mut job = DefaceJob::default();
    job.coverage
        .insert(FOR.into(), ForCoverage::Authored(below(-0.5)));
    let config = DeidConfig::preset(Preset::Full);
    let dates = DatePolicy::resolve(config.dates, None, "seed", "PAT1");
    let engine = Deidentifier::new(config, Arc::new(UidMapper::new("seed")), dates)
        .unwrap()
        .with_deface(Some(job))
        .unwrap();
    let mut obj = rtstruct(vec![vec![contour(
        "CLOSED_PLANAR",
        1,
        &square(-10.0, -10.0, 10.0, 10.0),
    )]]);
    let report = engine.apply(&mut obj);
    assert_eq!(
        report.deface,
        DefaceOutcome::Clipped {
            contours_cut: 1,
            contours_removed: 0
        }
    );
    assert!(obj.get(tags::RECOGNIZABLE_VISUAL_FEATURES).is_none());
    let codes: Vec<String> = items(&obj, tags::DEIDENTIFICATION_METHOD_CODE_SEQUENCE)
        .iter()
        .map(|i| text(i, tags::CODE_VALUE))
        .collect();
    assert!(codes.contains(&"113102".to_owned()));
}

/// Contours of an ROI the structure set does not define cannot be cut in any
/// frame, so the object fails rather than passing them through.
#[test]
fn undefined_roi_fails() {
    let mut obj = rtstruct(vec![vec![contour(
        "CLOSED_PLANAR",
        1,
        &square(-10.0, -10.0, 10.0, 10.0),
    )]]);
    let rois: HashMap<i64, Option<(DefaceSpec, bool)>> = HashMap::new();
    assert!(clip_rtstruct(&mut obj, &rois).is_err());
}
