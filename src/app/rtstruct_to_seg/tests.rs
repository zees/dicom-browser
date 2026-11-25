//! Plan-75 §5: phantom bit-exact round trips (axial and tilted), the
//! conversion's skipping, selection and Frame of Reference rules, and the
//! read-back through the viewer's SEG parser.

use dicom_core::{Tag, VR};
use dicom_object::{DefaultDicomObject, InMemDicomObject};
use phantom::{CtParams, CtRenderer, Grid, roi_masks};

use super::grid::tests::axial_stack;
use super::*;
use crate::app::phantom_export::rtstruct::{self as phantom_rtstruct, Planes};
use crate::app::phantom_export::seg as phantom_seg;
use crate::app::phantom_export::{CtSeries, ExportUids, Header, put_seq, strs as pstrs};
use crate::model::phantom::{
    ExportGeometry, ExportGrid, PhantomExportSettings, PhantomRecipe,
};

const TAG_NUMBER_OF_FRAMES: Tag = Tag(0x0028, 0x0008);
const TAG_PIXEL_DATA: Tag = Tag(0x7FE0, 0x0010);
const TAG_PER_FRAME_FG_SEQ: Tag = Tag(0x5200, 0x9230);
const TAG_FRAME_CONTENT_SEQ: Tag = Tag(0x0020, 0x9111);
const TAG_DIMENSION_INDEX_VALUES: Tag = Tag(0x0020, 0x9157);
const TAG_PLANE_POSITION_SEQ: Tag = Tag(0x0020, 0x9113);
const TAG_IMAGE_POSITION_PATIENT: Tag = Tag(0x0020, 0x0032);
const TAG_SEGMENT_SEQ: Tag = Tag(0x0062, 0x0002);
const TAG_SEGMENT_LABEL: Tag = Tag(0x0062, 0x0005);

fn now() -> chrono::NaiveDateTime {
    chrono::NaiveDate::from_ymd_opt(2026, 11, 24)
        .unwrap()
        .and_hms_opt(10, 0, 0)
        .unwrap()
}

fn settings() -> PhantomExportSettings {
    PhantomExportSettings {
        deterministic_uids: true,
        ..PhantomExportSettings::for_seed(3)
    }
}

/// A phantom export on `grid`: its CT headers, RTSTRUCT (BRTO) and SEG.
pub(crate) struct PhantomExport {
    pub ct: Vec<DefaultDicomObject>,
    pub rtstruct: DefaultDicomObject,
    pub seg: DefaultDicomObject,
}

pub(crate) fn phantom_export(
    settings: &PhantomExportSettings,
    grid_of: impl Fn(&PhantomRecipe, &phantom::Phantom) -> Grid,
) -> PhantomExport {
    let recipe = PhantomRecipe::from_seed(3);
    let anatomy = recipe.build();
    let grid = grid_of(&recipe, &anatomy);
    let out = CtRenderer::new(CtParams::default())
        .render(&anatomy, &grid, None)
        .unwrap();
    let header = Header::new(
        &recipe,
        settings,
        ExportUids::for_export(&recipe, settings),
        now(),
    );
    let ct = CtSeries::new(&out.hu, &header, &recipe);
    let masks = roi_masks(&out.labels, &out.structures);
    PhantomExport {
        ct: (0..ct.len()).map(|k| ct.slice(k)).collect(),
        rtstruct: phantom_rtstruct::build(&header, &ct, &Planes::Ct, &masks, &anatomy)
            .unwrap()
            .object,
        seg: phantom_seg::build(&header, &ct, &masks, &out.structures).object,
    }
}

pub(crate) fn coarse(_: &PhantomRecipe, a: &phantom::Phantom) -> Grid {
    Grid::iso(&a.bounds(), 4.0)
}

/// A 4 mm phantom export written under `dir`: the CT slices in `dir/CT`,
/// the RTSTRUCT at `dir/RS.dcm`. Returns the RTSTRUCT path and the CT folder.
pub(crate) fn coarse_phantom_export_on_disk(
    dir: &std::path::Path,
) -> (std::path::PathBuf, std::path::PathBuf) {
    phantom_export_on_disk(dir, coarse)
}

/// [`coarse`], widened to a column count that is a multiple of 8, as
/// `--rle` needs.
pub(crate) fn coarse_width8(r: &PhantomRecipe, a: &phantom::Phantom) -> Grid {
    let mut g = coarse(r, a);
    g.dims[0] = g.dims[0].div_ceil(8) * 8;
    g
}

/// A phantom export on `grid_of` written under `dir`, as
/// [`coarse_phantom_export_on_disk`].
pub(crate) fn phantom_export_on_disk(
    dir: &std::path::Path,
    grid_of: impl Fn(&PhantomRecipe, &phantom::Phantom) -> Grid,
) -> (std::path::PathBuf, std::path::PathBuf) {
    let export = phantom_export(&settings(), grid_of);
    let ct_dir = dir.join("CT");
    std::fs::create_dir_all(&ct_dir).unwrap();
    for (k, obj) in export.ct.iter().enumerate() {
        obj.write_to_file(ct_dir.join(format!("CT_{k:04}.dcm"))).unwrap();
    }
    let rs = dir.join("RS.dcm");
    export.rtstruct.write_to_file(&rs).unwrap();
    (rs, ct_dir)
}

fn tilted(recipe: &PhantomRecipe, a: &phantom::Phantom, s: &PhantomExportSettings) -> Grid {
    let bounds = a.bounds();
    ExportGrid::Internal.grid(
        &Grid::iso(&bounds, 4.0),
        &bounds,
        recipe.grid_layout(),
        s.turn().as_ref(),
    )
}

fn frames_of(seg: &InMemDicomObject) -> Vec<(Vec<u32>, String)> {
    seg.element(TAG_PER_FRAME_FG_SEQ)
        .unwrap()
        .items()
        .unwrap()
        .iter()
        .map(|f| {
            let content = &f.element(TAG_FRAME_CONTENT_SEQ).unwrap().items().unwrap()[0];
            let index = content
                .element(TAG_DIMENSION_INDEX_VALUES)
                .unwrap()
                .to_multi_int::<u32>()
                .unwrap();
            let pos = &f.element(TAG_PLANE_POSITION_SEQ).unwrap().items().unwrap()[0];
            let ipp = pos
                .element(TAG_IMAGE_POSITION_PATIENT)
                .unwrap()
                .to_multi_float64()
                .unwrap();
            (index, format!("{:.3?}", ipp))
        })
        .collect()
}

fn labels(seg: &InMemDicomObject) -> Vec<String> {
    seg.element(TAG_SEGMENT_SEQ)
        .unwrap()
        .items()
        .unwrap()
        .iter()
        .map(|s| s.element(TAG_SEGMENT_LABEL).unwrap().to_str().unwrap().trim().to_owned())
        .collect()
}

/// Per segment, its Definition Source Sequence item: (Referenced SOP Class
/// UID, Referenced SOP Instance UID, Referenced ROI Number).
fn definition_sources(seg: &InMemDicomObject) -> Vec<(String, String, String)> {
    let s = |o: &InMemDicomObject, tag: Tag| o.element(tag).unwrap().to_str().unwrap().trim().to_owned();
    seg.element(TAG_SEGMENT_SEQ)
        .unwrap()
        .items()
        .unwrap()
        .iter()
        .map(|segment| {
            let items = segment.element(Tag(0x0008, 0x1156)).unwrap().items().unwrap();
            assert_eq!(items.len(), 1, "only a single item is permitted");
            let r = &items[0];
            (
                s(r, Tag(0x0008, 0x1150)),
                s(r, Tag(0x0008, 0x1155)),
                s(r, Tag(0x3006, 0x0084)),
            )
        })
        .collect()
}

fn pixel_bytes(seg: &InMemDicomObject) -> Vec<u8> {
    seg.element(TAG_PIXEL_DATA).unwrap().to_bytes().unwrap().into_owned()
}

/// Through a file and back, as a reader of the written SEG gets it.
fn reread(obj: &DefaultDicomObject) -> DefaultDicomObject {
    let path = std::env::temp_dir().join(format!("dcmb-rt2seg-{}.dcm", uuid::Uuid::new_v4()));
    obj.write_to_file(&path).unwrap();
    let back = dicom_object::open_file(&path).unwrap();
    let _ = std::fs::remove_file(&path);
    back
}

fn convert_export(export: &PhantomExport) -> Conversion {
    let headers = export.ct.iter().map(|o| ImageHeader::from_object(o)).collect();
    let (images, ignored) = select_series(&export.rtstruct, headers).unwrap();
    assert_eq!(ignored, 0);
    let grid = ImageGrid::from_headers(&images).unwrap();
    let rts = reread(&export.rtstruct);
    convert(&rts, &grid, ignored, &Options { now: now(), ..Default::default() }).unwrap()
}

fn assert_bit_exact(export: &PhantomExport) {
    let conv = convert_export(export);
    let ours = reread(&conv.instances[0].object);
    let theirs = &export.seg;
    assert_eq!(labels(&ours), labels(theirs));
    assert_eq!(
        ours.element(TAG_NUMBER_OF_FRAMES).unwrap().to_int::<u32>().unwrap(),
        theirs.element(TAG_NUMBER_OF_FRAMES).unwrap().to_int::<u32>().unwrap()
    );
    assert_eq!(frames_of(&ours), frames_of(theirs));
    assert!(pixel_bytes(&ours) == pixel_bytes(theirs), "pixel data differs");
    assert_eq!(conv.report.segments, labels(theirs).len());
}

/// Test 1: converting a phantom export's RTSTRUCT against its CT reproduces
/// its SEG bit for bit — the contours are built so that a pixel centre is
/// inside them exactly when the pixel is set.
#[test]
fn a_phantom_rtstruct_converts_to_its_seg_bit_for_bit() {
    assert_bit_exact(&phantom_export(&settings(), coarse));
}

#[test]
fn a_tilted_phantom_rtstruct_converts_to_its_seg_bit_for_bit() {
    let s = PhantomExportSettings {
        geometry: ExportGeometry::Tilted,
        tilt_deg: [15.0, -5.0, 10.0],
        ..settings()
    };
    let export = phantom_export(&s, |r, a| tilted(r, a, &s));
    assert_bit_exact(&export);
}

/// Test 7: the written SEG through the viewer's parser has, per segment,
/// the pixels the report counts.
#[test]
fn the_written_seg_reads_back_with_the_reported_voxels() {
    use crate::model::structures::{StructureGeometry, StructureSource};

    let export = phantom_export(&settings(), coarse);
    let conv = convert_export(&export);
    let parsed = crate::app::seg_worker::parse_seg_instance(&reread(&conv.instances[0].object)).unwrap();
    let segments = crate::app::seg_worker::materialize_segments(
        parsed.segments,
        [0.0; 3],
        &StructureSource::default(),
    );
    let converted: Vec<&report::RoiReport> = conv
        .report
        .rois
        .iter()
        .filter(|r| r.status == RoiStatus::Converted)
        .collect();
    assert_eq!(segments.len(), converted.len());
    for (s, r) in segments.iter().zip(converted) {
        assert_eq!(s.name, r.name);
        let StructureGeometry::VoxelMask(m) = &s.geometry else {
            panic!("voxel mask expected")
        };
        let (nz, ny, nx) = m.dims;
        let mut n = 0;
        for z in 0..nz {
            for y in 0..ny {
                for x in 0..nx {
                    n += usize::from(m.at(z, y, x));
                }
            }
        }
        assert_eq!(n, r.pixels, "{}", s.name);
    }
}

/// A segment as the viewer reads it: name, mask dims and occupancy.
type VoxelMask = (String, (usize, usize, usize), Vec<bool>);

/// Per segment, as the viewer reads it back from `obj` through a file.
fn voxel_masks(obj: &DefaultDicomObject) -> Vec<VoxelMask> {
    use crate::model::structures::{StructureGeometry, StructureSource};
    let parsed = crate::app::seg_worker::parse_seg_instance(&reread(obj)).unwrap();
    crate::app::seg_worker::materialize_segments(parsed.segments, [0.0; 3], &StructureSource::default())
        .into_iter()
        .map(|s| {
            let StructureGeometry::VoxelMask(m) = &s.geometry else {
                panic!("voxel mask expected")
            };
            let (nz, ny, nx) = m.dims;
            let mut bits = Vec::new();
            for z in 0..nz {
                for y in 0..ny {
                    for x in 0..nx {
                        bits.push(m.at(z, y, x));
                    }
                }
            }
            (s.name.clone(), m.dims, bits)
        })
        .collect()
}

/// `--rle`: the RLE Lossless SEG reads back to the same masks as the
/// native one, one fragment per frame; Columns not a multiple of 8 is
/// refused.
#[test]
fn the_rle_seg_reads_back_like_the_native_one() {
    for split in [false, true] {
        let o = Options {
            split,
            ..Default::default()
        };
        let conv = convert(&sample(), &grid(), 0, &o).unwrap();
        for inst in &conv.instances {
            let rle = rle::encode_seg(&inst.object).unwrap();
            assert_eq!(rle.meta().transfer_syntax().trim_end_matches('\0'), rle::RLE_LOSSLESS);
            let back = reread(&rle);
            let pixel = back.element(TAG_PIXEL_DATA).unwrap();
            assert_eq!(
                pixel.value().fragments().unwrap().len() as u32,
                back.element(TAG_NUMBER_OF_FRAMES).unwrap().to_int::<u32>().unwrap()
            );
            assert_eq!(pixel.value().offset_table().unwrap().len(), pixel.value().fragments().unwrap().len());
            let native = voxel_masks(&inst.object);
            assert!(native.iter().any(|(_, _, bits)| bits.contains(&true)));
            assert_eq!(voxel_masks(&rle), native);
        }
    }
    let six = ImageGrid::from_headers(&axial_stack(3, 2.0, 6)).unwrap();
    let conv = convert(&sample(), &six, 0, &Options::default()).unwrap();
    let err = rle::encode_seg(&conv.instances[0].object).err().unwrap();
    assert!(err.contains("multiple of 8"), "{err}");
}

// ── A hand-made structure set on an axial stack ─────────────────────────────

const TAG_SOP_INSTANCE_UID: Tag = Tag(0x0008, 0x0018);
const TAG_SERIES_INSTANCE_UID: Tag = Tag(0x0020, 0x000E);
const TAG_FOR_UID: Tag = Tag(0x0020, 0x0052);
const TAG_STRUCTURE_SET_LABEL: Tag = Tag(0x3006, 0x0002);
const TAG_REF_FOR_SEQ: Tag = Tag(0x3006, 0x0010);
const TAG_RT_REF_STUDY_SEQ: Tag = Tag(0x3006, 0x0012);
const TAG_RT_REF_SERIES_SEQ: Tag = Tag(0x3006, 0x0014);
const TAG_CONTOUR_IMAGE_SEQ: Tag = Tag(0x3006, 0x0016);
const TAG_SS_ROI_SEQ: Tag = Tag(0x3006, 0x0020);
const TAG_ROI_NUMBER: Tag = Tag(0x3006, 0x0022);
const TAG_ROI_NAME: Tag = Tag(0x3006, 0x0026);
const TAG_ROI_CONTOUR_SEQ: Tag = Tag(0x3006, 0x0039);
const TAG_CONTOUR_SEQ: Tag = Tag(0x3006, 0x0040);
const TAG_CONTOUR_GEOMETRIC_TYPE: Tag = Tag(0x3006, 0x0042);
const TAG_CONTOUR_DATA: Tag = Tag(0x3006, 0x0050);
const TAG_OBSERVATIONS_SEQ: Tag = Tag(0x3006, 0x0080);
const TAG_REF_ROI_NUMBER: Tag = Tag(0x3006, 0x0084);
const TAG_INTERPRETED_TYPE: Tag = Tag(0x3006, 0x00A4);

type TestContour = (&'static str, Vec<[f64; 3]>);

/// ROIs `(number, name, type, contours)` over the stack of
/// [`axial_stack`] (series 1.2.3.4, FoR 1.2.3.9).
fn rtstruct(rois: &[(i32, &str, &str, Vec<TestContour>)]) -> DefaultDicomObject {
    let mut o = InMemDicomObject::new_empty();
    put(&mut o, Tag(0x0008, 0x0016), VR::UI, text("1.2.840.10008.5.1.4.1.1.481.3"));
    put(&mut o, TAG_SOP_INSTANCE_UID, VR::UI, text("1.2.3.77"));
    put(&mut o, TAG_STRUCTURE_SET_LABEL, VR::SH, text("TEST"));
    let mut series = InMemDicomObject::new_empty();
    put(&mut series, TAG_SERIES_INSTANCE_UID, VR::UI, text("1.2.3.4"));
    put_seq(&mut series, TAG_CONTOUR_IMAGE_SEQ, vec![]);
    let mut study = InMemDicomObject::new_empty();
    put_seq(&mut study, TAG_RT_REF_SERIES_SEQ, vec![series]);
    let mut frame = InMemDicomObject::new_empty();
    put(&mut frame, TAG_FOR_UID, VR::UI, text("1.2.3.9"));
    put_seq(&mut frame, TAG_RT_REF_STUDY_SEQ, vec![study]);
    put_seq(&mut o, TAG_REF_FOR_SEQ, vec![frame]);

    let mut ss = Vec::new();
    let mut contours = Vec::new();
    let mut obs = Vec::new();
    for (number, name, kind, cs) in rois {
        let mut i = InMemDicomObject::new_empty();
        put(&mut i, TAG_ROI_NUMBER, VR::IS, text(&number.to_string()));
        put(&mut i, TAG_ROI_NAME, VR::LO, text(name));
        ss.push(i);
        let mut i = InMemDicomObject::new_empty();
        put(&mut i, TAG_REF_ROI_NUMBER, VR::IS, text(&number.to_string()));
        put(&mut i, TAG_INTERPRETED_TYPE, VR::CS, text(kind));
        obs.push(i);
        if cs.is_empty() {
            continue;
        }
        let mut i = InMemDicomObject::new_empty();
        put(&mut i, TAG_REF_ROI_NUMBER, VR::IS, text(&number.to_string()));
        put(&mut i, Tag(0x3006, 0x002A), VR::IS, pstrs(["255", "0", "0"].map(String::from)));
        put_seq(
            &mut i,
            TAG_CONTOUR_SEQ,
            cs.iter()
                .map(|(t, pts)| {
                    let mut c = InMemDicomObject::new_empty();
                    put(&mut c, TAG_CONTOUR_GEOMETRIC_TYPE, VR::CS, text(t));
                    put(
                        &mut c,
                        TAG_CONTOUR_DATA,
                        VR::DS,
                        pstrs(pts.iter().flatten().map(|v| format!("{v}"))),
                    );
                    c
                })
                .collect(),
        );
        contours.push(i);
    }
    put_seq(&mut o, TAG_SS_ROI_SEQ, ss);
    put_seq(&mut o, TAG_ROI_CONTOUR_SEQ, contours);
    put_seq(&mut o, TAG_OBSERVATIONS_SEQ, obs);
    finish(o, "1.2.840.10008.5.1.4.1.1.481.3", "1.2.3.77")
}

fn square(z: f64) -> TestContour {
    (
        "CLOSED_PLANAR",
        vec![[1.5, 1.5, z], [4.5, 1.5, z], [4.5, 3.5, z], [1.5, 3.5, z]],
    )
}

fn sample() -> DefaultDicomObject {
    rtstruct(&[
        (1, "PTV", "PTV", vec![square(0.0), square(2.0)]),
        (2, "Iso", "ISOCENTER", vec![("POINT", vec![[3.0, 3.0, 2.0]])]),
        (3, "Empty", "ORGAN", vec![]),
        (4, "Far", "ORGAN", vec![square(40.0)]),
        (5, "Couch", "SUPPORT", vec![square(4.0)]),
    ])
}

fn grid() -> ImageGrid {
    ImageGrid::from_headers(&axial_stack(3, 2.0, 8)).unwrap()
}

#[test]
fn markers_and_empty_rois_are_skipped_and_the_rest_converts() {
    let conv = convert(&sample(), &grid(), 0, &Options::default()).unwrap();
    let r = &conv.report;
    assert_eq!(r.segments, 2);
    assert_eq!(r.frames, 3);
    assert_eq!(r.tolerance_mm, 1.0);
    let status: Vec<_> = r.rois.iter().map(|x| (x.name.as_str(), x.status)).collect();
    assert_eq!(
        status,
        [
            ("PTV", RoiStatus::Converted),
            ("Iso", RoiStatus::Skipped),
            ("Empty", RoiStatus::Skipped),
            ("Far", RoiStatus::Skipped),
            ("Couch", RoiStatus::Converted),
        ]
    );
    assert_eq!(r.rois[0].pixels, 12);
    assert_eq!(r.rois[0].segment_number, Some(1));
    assert_eq!(r.rois[4].segment_number, Some(2));
    assert_eq!(r.rois[4].code_source, Some(codes::CodeSource::Fallback));
    assert!(r.rois[1].reason.as_deref().unwrap().contains("no closed contour"));
    assert_eq!(r.rois[2].reason.as_deref(), Some("no contours"));
    assert_eq!(r.rois[3].contours.dropped, 1);
    assert!(r.has_warnings());
    assert!(r.to_text().contains("SKIPPED"));
    let json: serde_json::Value = serde_json::from_str(&serde_json::to_string(r).unwrap()).unwrap();
    assert_eq!(json["rois"][0]["status"], "converted");
    assert_eq!(json["rois"][4]["code_source"], "fallback");
}

/// Every segment names its source ROI in a Definition Source Sequence
/// (PS3.3 Table C.8.20-4): the RTSTRUCT's SOP Class and Instance UID and
/// the ROI Number, in the combined and in the split SEG, also through a file.
#[test]
fn each_segment_references_its_source_roi() {
    let rs = |n: &str| {
        (
            RT_STRUCTURE_SET_STORAGE.to_owned(),
            "1.2.3.77".to_owned(),
            n.to_owned(),
        )
    };
    let one = convert(&sample(), &grid(), 0, &Options::default()).unwrap();
    assert_eq!(
        definition_sources(&reread(&one.instances[0].object)),
        [rs("1"), rs("5")]
    );
    let split = Options {
        split: true,
        ..Default::default()
    };
    let conv = convert(&sample(), &grid(), 0, &split).unwrap();
    let each: Vec<_> = conv
        .instances
        .iter()
        .map(|i| definition_sources(&i.object))
        .collect();
    assert_eq!(each, [vec![rs("1")], vec![rs("5")]]);
}

#[test]
fn rois_are_selected_by_name_or_number() {
    let o = Options {
        rois: vec!["ptv".to_owned(), "5".to_owned()],
        ..Default::default()
    };
    let conv = convert(&sample(), &grid(), 0, &o).unwrap();
    let status: Vec<_> = conv.report.rois.iter().map(|x| x.status).collect();
    assert_eq!(
        status,
        [
            RoiStatus::Converted,
            RoiStatus::NotSelected,
            RoiStatus::NotSelected,
            RoiStatus::NotSelected,
            RoiStatus::Converted,
        ]
    );

    let o = Options {
        rois: vec!["Liver".to_owned()],
        ..Default::default()
    };
    assert!(convert(&sample(), &grid(), 0, &o).err().unwrap().contains("Liver"));

    let o = Options {
        rois: vec!["Iso".to_owned()],
        ..Default::default()
    };
    assert!(convert(&sample(), &grid(), 0, &o).err().unwrap().contains("no ROI converted"));
}

#[test]
fn a_frame_of_reference_mismatch_is_refused_unless_ignored() {
    let mut headers = axial_stack(3, 2.0, 8);
    for h in &mut headers {
        h.frame_of_reference_uid = "9.9.9".to_owned();
    }
    let grid = ImageGrid::from_headers(&headers).unwrap();
    assert!(
        convert(&sample(), &grid, 0, &Options::default())
            .err().unwrap()
            .contains("Frame of Reference")
    );
    let o = Options {
        ignore_for: true,
        ..Default::default()
    };
    let conv = convert(&sample(), &grid, 0, &o).unwrap();
    assert!(conv.report.frame_of_reference_ignored);
    assert!(conv.report.has_warnings());
}

#[test]
fn only_the_referenced_series_is_used() {
    let mut headers = axial_stack(3, 2.0, 8);
    let mut other = axial_stack(2, 2.0, 8);
    for (n, h) in other.iter_mut().enumerate() {
        h.series_uid = "5.5.5".to_owned();
        h.sop_instance_uid = format!("5.5.5.{n}");
    }
    headers.extend(other);
    let (images, ignored) = select_series(&sample(), headers).unwrap();
    assert_eq!((images.len(), ignored), (3, 2));

    let wrong = axial_stack(3, 2.0, 8)
        .into_iter()
        .map(|mut h| {
            h.series_uid = "5.5.5".to_owned();
            h
        })
        .collect();
    assert!(select_series(&sample(), wrong).is_err());
}

#[test]
fn the_seg_joins_the_image_study() {
    let conv = convert(&sample(), &grid(), 0, &Options::default()).unwrap();
    assert_eq!(conv.instances.len(), 1);
    let o = &conv.instances[0].object;
    let s = |tag: Tag| o.element(tag).unwrap().to_str().unwrap().trim().to_owned();
    assert_eq!(s(Tag(0x0020, 0x000D)), "1.2.3");
    assert_eq!(s(TAG_FOR_UID), "1.2.3.9");
    assert_eq!(s(Tag(0x0008, 0x0060)), "SEG");
    assert_eq!(s(Tag(0x0020, 0x0011)), "900");
    assert_eq!(s(Tag(0x0008, 0x103E)), "SEG from TEST");
    assert_eq!(s(Tag(0x0070, 0x0080)), "RTSTRUCT_SEG");
    assert_eq!(s(Tag(0x0008, 0x0070)), "IHERO");
    assert!(s(Tag(0x0070, 0x0081)).contains("1.2.3.77"));
    assert_eq!(s(Tag(0x0020, 0x0013)), "1");
    assert_eq!(conv.report.seg_sop_instance_uids, [conv.instances[0].sop_instance_uid.clone()]);
    assert_ne!(conv.report.seg_sop_instance_uids[0], conv.report.seg_series_instance_uid);
}

#[test]
fn split_writes_one_instance_per_roi_in_one_series() {
    let o = Options {
        split: true,
        ..Default::default()
    };
    let conv = convert(&sample(), &grid(), 0, &o).unwrap();
    assert_eq!(conv.instances.len(), 2);
    assert_eq!(conv.report.seg_sop_instance_uids.len(), 2);
    let text = |o: &DefaultDicomObject, tag: Tag| o.element(tag).unwrap().to_str().unwrap().trim().to_owned();
    let (a, b) = (&conv.instances[0], &conv.instances[1]);
    assert_eq!((a.rois.as_slice(), b.rois.as_slice()), (&["PTV".to_owned()][..], &["Couch".to_owned()][..]));
    assert_eq!(text(&a.object, TAG_SERIES_INSTANCE_UID), text(&b.object, TAG_SERIES_INSTANCE_UID));
    assert_eq!(text(&a.object, TAG_SERIES_INSTANCE_UID), conv.report.seg_series_instance_uid);
    assert_ne!(a.sop_instance_uid, b.sop_instance_uid);
    assert_eq!(text(&a.object, TAG_SOP_INSTANCE_UID), a.sop_instance_uid);
    assert_eq!((text(&a.object, Tag(0x0020, 0x0013)), text(&b.object, Tag(0x0020, 0x0013))), ("1".to_owned(), "2".to_owned()));
    for inst in &conv.instances {
        assert_eq!(labels(&inst.object).len(), 1);
    }
    let ptv = &conv.report.rois[0];
    assert_eq!(ptv.segment_number, Some(1));
    assert_eq!(ptv.seg_sop_instance_uid.as_deref(), Some(a.sop_instance_uid.as_str()));
    assert_eq!(conv.report.rois[4].seg_sop_instance_uid.as_deref(), Some(b.sop_instance_uid.as_str()));
    assert_eq!(conv.report.rois[1].seg_sop_instance_uid, None);

    // The split frames hold the same pixels as the combined SEG's.
    let one = convert(&sample(), &grid(), 0, &Options::default()).unwrap();
    let parse = |o: &DefaultDicomObject| {
        crate::app::seg_worker::parse_seg_instance(&reread(o)).unwrap().segments.len()
    };
    assert_eq!(parse(&one.instances[0].object), 2);
    assert_eq!(parse(&a.object) + parse(&b.object), 2);
    assert_eq!(
        frames_of(&a.object).len() + frames_of(&b.object).len(),
        frames_of(&one.instances[0].object).len()
    );
}
