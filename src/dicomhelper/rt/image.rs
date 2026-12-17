//! RT Image header parsing (plan-87): the geometry, the labels the viewer sorts
//! and names an image by, and the Exposure Sequence with the field each
//! exposure was taken through.
//!
//! Pixel data is not read here: decoding needs the app's frame decoder, so
//! `app/rtimage_worker.rs` decodes and calls [`parse_rt_image_header`] for
//! the rest. Lenient throughout: an absent or malformed attribute leaves its
//! field `None` (logged at `debug!`), never an error.

use dicom_dictionary_std::tags;
use dicom_object::mem::InMemDicomObject;
use tracing::debug;

use super::plan::{item_float_values, parse_classic_mlc, sorted_pair};
use crate::dicomhelper::datetime::format_dicom_datetime;
use crate::dicomhelper::read::{float_at, floats_at, int_at, prim_str, sequence_items, str_at};
use crate::model::{
    RtImageBld, RtImageExposure, RtImageHeader, RtImageKind, RtImageMlc, RtImagePlane,
};

/// Everything of an RT Image but its pixels.
pub fn parse_rt_image_header(obj: &InMemDicomObject) -> RtImageHeader {
    let plane = match prim_str(obj, tags::RT_IMAGE_PLANE)
        .to_ascii_uppercase()
        .as_str()
    {
        "NON_NORMAL" => RtImagePlane::NonNormal,
        "NORMAL" | "" => RtImagePlane::Normal,
        other => {
            debug!(value = other, "unknown RT Image Plane, taken as NORMAL");
            RtImagePlane::Normal
        }
    };
    let image_type = prim_str(obj, tags::IMAGE_TYPE);
    let kind = RtImageKind::parse(image_type.split('\\').nth(2).unwrap_or(""));

    let acquired = {
        let date = prim_str(obj, tags::ACQUISITION_DATE);
        if date.is_empty() {
            format_dicom_datetime(
                &prim_str(obj, tags::CONTENT_DATE),
                &prim_str(obj, tags::CONTENT_TIME),
            )
        } else {
            format_dicom_datetime(&date, &prim_str(obj, tags::ACQUISITION_TIME))
        }
    };

    let referenced_plan_sop_uid = sequence_items(obj, tags::REFERENCED_RT_PLAN_SEQUENCE)
        .first()
        .and_then(|item| str_at(item, tags::REFERENCED_SOP_INSTANCE_UID));

    let exposures: Vec<RtImageExposure> = sequence_items(obj, tags::EXPOSURE_SEQUENCE)
        .iter()
        .map(parse_exposure)
        .collect();

    RtImageHeader {
        label: prim_str(obj, tags::RT_IMAGE_LABEL),
        description: prim_str(obj, tags::RT_IMAGE_DESCRIPTION),
        kind,
        plane,
        position_mm: pair_at(obj, tags::RT_IMAGE_POSITION),
        pixel_spacing_mm: pair_at(obj, tags::IMAGE_PLANE_PIXEL_SPACING),
        sid_mm: finite(float_at(obj, tags::RT_IMAGE_SID)),
        sad_mm: finite(float_at(obj, tags::RADIATION_MACHINE_SAD)),
        receptor_angle_deg: finite(float_at(obj, tags::X_RAY_IMAGE_RECEPTOR_ANGLE)).unwrap_or(0.0),
        gantry_angle_deg: finite(float_at(obj, tags::GANTRY_ANGLE)),
        collimator_angle_deg: finite(float_at(obj, tags::BEAM_LIMITING_DEVICE_ANGLE)),
        patient_support_angle_deg: finite(float_at(obj, tags::PATIENT_SUPPORT_ANGLE)),
        referenced_beam_number: int_i32(obj, tags::REFERENCED_BEAM_NUMBER),
        fraction_number: int_i32(obj, tags::FRACTION_NUMBER),
        instance_number: int_i32(obj, tags::INSTANCE_NUMBER),
        number_of_frames: int_at(obj, tags::NUMBER_OF_FRAMES)
            .and_then(|n| u32::try_from(n).ok())
            .unwrap_or(1)
            .max(1),
        acquired,
        isocenter_mm: floats_at(obj, tags::ISOCENTER_POSITION)
            .filter(|v| v.len() >= 3 && v.iter().all(|x| x.is_finite()))
            .map(|v| [v[0] as f32, v[1] as f32, v[2] as f32]),
        referenced_plan_sop_uid,
        exposures,
    }
}

/// One Exposure Sequence item: meterset, kV, time, its own angles and the
/// beam limiting devices it was taken through.
fn parse_exposure(item: &InMemDicomObject) -> RtImageExposure {
    RtImageExposure {
        meterset: finite(float_at(item, tags::METERSET_EXPOSURE)),
        kvp: finite(float_at(item, tags::KVP)),
        exposure_time_ms: finite(float_at(item, tags::EXPOSURE_TIME)),
        gantry_angle_deg: finite(float_at(item, tags::GANTRY_ANGLE)),
        collimator_angle_deg: finite(float_at(item, tags::BEAM_LIMITING_DEVICE_ANGLE)),
        patient_support_angle_deg: finite(float_at(item, tags::PATIENT_SUPPORT_ANGLE)),
        bld: parse_exposure_bld(item),
    }
}

/// The Beam Limiting Device Sequence (300A,00B6) of an exposure.
///
/// Unlike a plan, an RT Image keeps a device's boundaries and its positions
/// in the same item. The MLC layers are read by the plan parser's own
/// [`parse_classic_mlc`] — the same layer list, order and dual-layer handling
/// (plan-28) — and the positions are joined to them by device type.
fn parse_exposure_bld(item: &InMemDicomObject) -> RtImageBld {
    let devices = sequence_items(item, tags::BEAM_LIMITING_DEVICE_SEQUENCE);
    let mut bld = RtImageBld::default();
    for device in devices {
        let device_type = prim_str(device, tags::RT_BEAM_LIMITING_DEVICE_TYPE).to_ascii_uppercase();
        let positions = item_float_values(device, tags::LEAF_JAW_POSITIONS);
        match device_type.as_str() {
            "X" | "ASYMX" if positions.len() >= 2 => {
                bld.jaws_x_mm = Some(sorted_pair(positions[0], positions[1]));
            }
            "Y" | "ASYMY" if positions.len() >= 2 => {
                bld.jaws_y_mm = Some(sorted_pair(positions[0], positions[1]));
            }
            "X" | "ASYMX" | "Y" | "ASYMY" => {
                debug!(
                    device = device_type,
                    "jaw pair without two positions, skipped"
                );
            }
            _ => {}
        }
    }
    if let Some((def, by_type)) = parse_classic_mlc(item, "RT Image exposure") {
        let mut positions_mm: Vec<Option<Vec<f32>>> = vec![None; def.layers.len()];
        for device in devices {
            let device_type = prim_str(device, tags::RT_BEAM_LIMITING_DEVICE_TYPE);
            if let Some(&l) = by_type.get(&device_type) {
                let positions = item_float_values(device, tags::LEAF_JAW_POSITIONS);
                if positions.is_empty() {
                    debug!(device = device_type, "MLC without leaf positions");
                } else {
                    positions_mm[l] = Some(positions);
                }
            }
        }
        bld.mlc = Some(RtImageMlc { def, positions_mm });
    }
    bld
}

/// Two numbers of a multi-valued attribute (a position, a spacing).
fn pair_at(obj: &InMemDicomObject, tag: dicom_core::Tag) -> Option<[f32; 2]> {
    let v = floats_at(obj, tag)?;
    (v.len() >= 2 && v[0].is_finite() && v[1].is_finite()).then(|| [v[0] as f32, v[1] as f32])
}

fn int_i32(obj: &InMemDicomObject, tag: dicom_core::Tag) -> Option<i32> {
    int_at(obj, tag).and_then(|n| i32::try_from(n).ok())
}

/// A float as the geometry wants it: `f32`, and only when finite.
fn finite(v: Option<f64>) -> Option<f32> {
    v.map(|v| v as f32).filter(|v| v.is_finite())
}

#[cfg(test)]
mod tests {
    use super::*;
    use dicom_core::value::{DataSetSequence, PrimitiveValue};
    use dicom_core::{DataElement, Tag, VR};

    fn ds(tag: Tag, values: &[&str]) -> DataElement<InMemDicomObject> {
        let strs: Vec<String> = values.iter().map(|v| (*v).to_owned()).collect();
        DataElement::new(
            tag,
            VR::DS,
            PrimitiveValue::Strs(strs.into_iter().collect()),
        )
    }

    fn cs(tag: Tag, values: &[&str]) -> DataElement<InMemDicomObject> {
        let strs: Vec<String> = values.iter().map(|v| (*v).to_owned()).collect();
        DataElement::new(
            tag,
            VR::CS,
            PrimitiveValue::Strs(strs.into_iter().collect()),
        )
    }

    fn text(tag: Tag, vr: VR, value: &str) -> DataElement<InMemDicomObject> {
        DataElement::new(tag, vr, PrimitiveValue::from(value))
    }

    fn seq(tag: Tag, items: Vec<InMemDicomObject>) -> DataElement<InMemDicomObject> {
        DataElement::new(tag, VR::SQ, DataSetSequence::from(items))
    }

    fn obj(elements: Vec<DataElement<InMemDicomObject>>) -> InMemDicomObject {
        InMemDicomObject::from_element_iter(elements)
    }

    fn device(
        kind: &str,
        pairs: &str,
        boundaries: &[&str],
        positions: &[&str],
    ) -> InMemDicomObject {
        let mut e = vec![
            cs(tags::RT_BEAM_LIMITING_DEVICE_TYPE, &[kind]),
            text(tags::NUMBER_OF_LEAF_JAW_PAIRS, VR::IS, pairs),
            ds(tags::LEAF_JAW_POSITIONS, positions),
        ];
        if !boundaries.is_empty() {
            e.push(ds(tags::LEAF_POSITION_BOUNDARIES, boundaries));
        }
        obj(e)
    }

    /// An Eclipse DRR as dataset R carries it (no identifiers).
    fn eclipse_drr() -> InMemDicomObject {
        obj(vec![
            cs(tags::IMAGE_TYPE, &["DERIVED", "SECONDARY", "DRR"]),
            text(tags::INSTANCE_NUMBER, VR::IS, "2"),
            text(tags::RT_IMAGE_LABEL, VR::SH, "A3-DRR"),
            text(
                tags::RT_IMAGE_DESCRIPTION,
                VR::ST,
                "MultiWindow1.0 50 0 1 -450 150 0",
            ),
            cs(tags::RT_IMAGE_PLANE, &["NORMAL"]),
            ds(tags::IMAGE_PLANE_PIXEL_SPACING, &["0.9765625", "0.9765625"]),
            ds(tags::RT_IMAGE_POSITION, &["-249.51171875", "249.51171875"]),
            ds(tags::X_RAY_IMAGE_RECEPTOR_ANGLE, &["0"]),
            ds(tags::RT_IMAGE_SID, &["1513"]),
            ds(tags::RADIATION_MACHINE_SAD, &["1513"]),
            ds(tags::GANTRY_ANGLE, &["60"]),
            ds(tags::BEAM_LIMITING_DEVICE_ANGLE, &["0"]),
            ds(tags::PATIENT_SUPPORT_ANGLE, &["0"]),
            text(tags::REFERENCED_BEAM_NUMBER, VR::IS, "3"),
            text(tags::CONTENT_DATE, VR::DA, "20251010"),
            text(tags::CONTENT_TIME, VR::TM, "135217.24"),
            ds(tags::ISOCENTER_POSITION, &["1.5", "-2", "30"]),
            seq(
                tags::REFERENCED_RT_PLAN_SEQUENCE,
                vec![obj(vec![text(
                    tags::REFERENCED_SOP_INSTANCE_UID,
                    VR::UI,
                    "1.2.3.4",
                )])],
            ),
            seq(
                tags::EXPOSURE_SEQUENCE,
                vec![obj(vec![
                    ds(tags::METERSET_EXPOSURE, &["0"]),
                    ds(tags::GANTRY_ANGLE, &["60"]),
                    ds(tags::BEAM_LIMITING_DEVICE_ANGLE, &["0"]),
                    seq(
                        tags::BEAM_LIMITING_DEVICE_SEQUENCE,
                        vec![
                            device("X", "1", &[], &["-100", "100"]),
                            device("Y", "1", &[], &["120", "-120"]),
                        ],
                    ),
                ])],
            ),
        ])
    }

    #[test]
    fn an_eclipse_drr_reads_completely() {
        let h = parse_rt_image_header(&eclipse_drr());
        assert_eq!(h.label, "A3-DRR");
        assert_eq!(h.kind, RtImageKind::Drr);
        assert!(h.description.starts_with("MultiWindow"), "kept as written");
        assert_eq!(h.plane, RtImagePlane::Normal);
        assert_eq!(h.pixel_spacing_mm, Some([0.9765625, 0.9765625]));
        assert_eq!(h.position_mm, Some([-249.51172, 249.51172]));
        assert_eq!((h.sid_mm, h.sad_mm), (Some(1513.0), Some(1513.0)));
        assert_eq!(h.gantry_angle_deg, Some(60.0));
        assert_eq!(h.collimator_angle_deg, Some(0.0));
        assert_eq!(h.patient_support_angle_deg, Some(0.0));
        assert_eq!(h.referenced_beam_number, Some(3));
        assert_eq!(h.instance_number, Some(2));
        assert_eq!(h.number_of_frames, 1);
        assert_eq!(
            h.acquired, "10.10.2025 13:52:17",
            "content date as fallback"
        );
        assert_eq!(h.isocenter_mm, Some([1.5, -2.0, 30.0]));
        assert_eq!(h.referenced_plan_sop_uid.as_deref(), Some("1.2.3.4"));

        assert_eq!(h.exposures.len(), 1);
        let e = &h.exposures[0];
        assert_eq!(e.meterset, Some(0.0));
        assert_eq!(h.meterset(), None, "a zero meterset is no meterset");
        assert_eq!(e.gantry_angle_deg, Some(60.0));
        assert_eq!(e.bld.jaws_x_mm, Some([-100.0, 100.0]));
        assert_eq!(e.bld.jaws_y_mm, Some([-120.0, 120.0]), "sorted");
        assert!(e.bld.mlc.is_none(), "jaws only");
    }

    #[test]
    fn missing_attributes_give_nothing_not_a_panic() {
        let h = parse_rt_image_header(&InMemDicomObject::new_empty());
        assert_eq!(h.kind, RtImageKind::Unknown);
        assert_eq!(h.plane, RtImagePlane::Normal);
        assert_eq!(h.pixel_spacing_mm, None);
        assert_eq!(h.gantry_angle_deg, None);
        assert_eq!(h.referenced_beam_number, None);
        assert_eq!(h.number_of_frames, 1);
        assert_eq!(h.receptor_angle_deg, 0.0);
        assert!(h.exposures.is_empty());
        assert!(h.acquired.is_empty());
    }

    #[test]
    fn unknown_image_types_and_planes_are_kept_or_defaulted() {
        let h = parse_rt_image_header(&obj(vec![
            cs(tags::IMAGE_TYPE, &["ORIGINAL", "PRIMARY", "Vendor X"]),
            cs(tags::RT_IMAGE_PLANE, &["NON_NORMAL"]),
            text(tags::NUMBER_OF_FRAMES, VR::IS, "12"),
            ds(tags::GANTRY_ANGLE, &["abc"]),
        ]));
        assert_eq!(h.kind, RtImageKind::Other("Vendor X".into()));
        assert_eq!(h.plane, RtImagePlane::NonNormal);
        assert_eq!(h.number_of_frames, 12);
        assert_eq!(h.gantry_angle_deg, None, "not a number");
    }

    fn exposure_with(devices: Vec<InMemDicomObject>) -> RtImageExposure {
        let h = parse_rt_image_header(&obj(vec![seq(
            tags::EXPOSURE_SEQUENCE,
            vec![obj(vec![
                ds(tags::METERSET_EXPOSURE, &["12.5"]),
                seq(tags::BEAM_LIMITING_DEVICE_SEQUENCE, devices),
            ])],
        )]));
        h.exposures.into_iter().next().unwrap()
    }

    #[test]
    fn a_single_layer_mlc_joins_boundaries_and_positions() {
        let e = exposure_with(vec![
            device("ASYMX", "1", &[], &["-50", "60"]),
            device("ASYMY", "1", &[], &["-40", "40"]),
            device("MLCX", "2", &["-10", "0", "10"], &["-5", "-6", "7", "8"]),
        ]);
        assert_eq!(e.meterset, Some(12.5));
        assert_eq!(e.bld.jaws_x_mm, Some([-50.0, 60.0]));
        let mlc = e.bld.mlc.expect("MLC");
        assert_eq!(mlc.def.layers.len(), 1);
        assert_eq!(mlc.def.layers[0].leaf_boundaries_mm, vec![-10.0, 0.0, 10.0]);
        assert_eq!(mlc.positions_mm, vec![Some(vec![-5.0, -6.0, 7.0, 8.0])]);
    }

    #[test]
    fn an_mlcy_travels_along_y() {
        let e = exposure_with(vec![device("MLCY", "1", &["-5", "5"], &["-3", "3"])]);
        assert!(e.bld.mlc.unwrap().def.layers[0].travel_is_y());
    }

    /// The plan parser's layer order: by suffix, so `MLCX1` is layer 0
    /// whichever item comes first.
    #[test]
    fn a_dual_layer_mlc_keeps_both_layers_in_the_parsers_order() {
        let e = exposure_with(vec![
            device("MLCX2", "1", &["-5", "5"], &["-2", "2"]),
            device("MLCX1", "1", &["-5", "5"], &["-1", "1"]),
        ]);
        let mlc = e.bld.mlc.unwrap();
        let labels: Vec<&str> = mlc.def.layers.iter().map(|l| l.label.as_str()).collect();
        assert_eq!(labels, ["X1", "X2"]);
        assert_eq!(
            mlc.positions_mm,
            vec![Some(vec![-1.0, 1.0]), Some(vec![-2.0, 2.0])],
            "positions follow their layer"
        );
    }

    #[test]
    fn an_mlc_whose_boundaries_do_not_fit_its_pairs_is_dropped() {
        let e = exposure_with(vec![device("MLCX", "4", &["-10", "0", "10"], &["0"; 8])]);
        assert!(e.bld.mlc.is_none());
    }

    #[test]
    fn two_exposures_stay_two() {
        let h = parse_rt_image_header(&obj(vec![seq(
            tags::EXPOSURE_SEQUENCE,
            vec![
                obj(vec![ds(tags::METERSET_EXPOSURE, &["2"])]),
                obj(vec![
                    ds(tags::METERSET_EXPOSURE, &["10"]),
                    ds(tags::BEAM_LIMITING_DEVICE_ANGLE, &["90"]),
                ]),
            ],
        )]));
        assert_eq!(h.exposures.len(), 2);
        assert_eq!(h.exposures[1].collimator_angle_deg, Some(90.0));
        assert_eq!(h.meterset(), Some(12.0));
    }
}
