use bytes::Bytes;
use dicom_core::dicom_value;
use dicom_core::value::{DataSetSequence, PixelFragmentSequence, Value as DicomValue};
use dicom_core::{DataElement, PrimitiveValue, Tag, VR};
use dicom_dictionary_std::uids;
use dicom_object::meta::FileMetaTableBuilder;
use dicom_object::{DefaultDicomObject, InMemDicomObject};
use serde_json::{Value, json};

use super::super::json::multipart_parts;
use super::*;
use dicom_dictionary_std::tags;

// ── Bulk reference walk ───────────────────────────────────────────────

#[test]
fn bulk_references_are_found_top_level_and_nested() {
    let ds = json!({
        "00080018": {"vr": "UI", "Value": ["1.2.3"]},
        "00880200": {"vr": "SQ", "Value": [
            {"00280010": {"vr": "US", "Value": [64]}},
            {"7FE00010": {"vr": "OB", "BulkDataURI": "bulk/icon"}}
        ]},
        "7FE00010": {"vr": "OW", "BulkDataURI": "https://pacs/x/bulk/7fe00010"}
    });
    let prepared = prepare_metadata(ds).unwrap();
    assert_eq!(prepared.bulk.len(), 2);

    let icon = &prepared.bulk[0];
    assert_eq!(icon.uri, "bulk/icon");
    assert_eq!(icon.vr, VR::OB);
    assert_eq!(icon.path.top(), tags::ICON_IMAGE_SEQUENCE);
    assert_eq!(icon.path.items, vec![(tags::ICON_IMAGE_SEQUENCE, 1)]);
    assert!(
        !icon.is_pixel_data(),
        "nested pixel data is not the object's"
    );

    let px = &prepared.bulk[1];
    assert!(px.is_pixel_data());
    assert_eq!(px.vr, VR::OW);

    // Stripped JSON deserializes cleanly and the nested value lands in
    // its item; the pixel data past the stop tag is never asked for.
    let mut asked = Vec::new();
    let obj = assemble(prepared, Some(tags::PIXEL_DATA), |b| {
        asked.push(b.uri.clone());
        Ok(BulkValue::Native(Bytes::from_static(&[9, 9])))
    })
    .unwrap();
    assert_eq!(asked, vec!["bulk/icon"]);
    assert_eq!(
        obj.meta()
            .media_storage_sop_instance_uid()
            .trim_end_matches('\0'),
        "1.2.3"
    );
    let icon = obj
        .value_at((tags::ICON_IMAGE_SEQUENCE, 1, tags::PIXEL_DATA))
        .unwrap();
    assert_eq!(&icon.to_bytes().unwrap()[..], &[9, 9]);
}

#[test]
fn relative_bulk_uris_resolve_against_the_metadata_url() {
    let base = reqwest::Url::parse(
        "https://pacs.example.org/dicom-web/studies/1/series/2/instances/3/metadata",
    )
    .unwrap();
    assert_eq!(
        base.join("bulk/7fe00010").unwrap().as_str(),
        "https://pacs.example.org/dicom-web/studies/1/series/2/instances/3/bulk/7fe00010"
    );
    assert_eq!(
        base.join("https://other.example.org/b").unwrap().as_str(),
        "https://other.example.org/b"
    );
}

#[test]
fn stop_tag_skips_bulk_fetches_past_it() {
    let ds = json!({
        "00080018": {"vr": "UI", "Value": ["1.2.3"]},
        "30040002": {"vr": "CS", "Value": ["GY"]},
        "7FE00010": {"vr": "OW", "BulkDataURI": "bulk/px"}
    });
    let prepared = prepare_metadata(ds).unwrap();
    let mut fetched = 0;
    let obj = assemble(prepared, Some(tags::PIXEL_DATA), |_| {
        fetched += 1;
        Err("must not fetch".into())
    })
    .unwrap();
    assert_eq!(fetched, 0);
    assert!(obj.get(tags::PIXEL_DATA).is_none());
    assert!(obj.get(tags::DOSE_UNITS).is_some());
}

#[test]
fn what_dicom_json_rejects_is_smoothed_over() {
    let ds = json!({
        "00100010": {"vr": "PN", "Value": [{"Ideographic": "x"}, null, "Doe^Jane"]},
        "00280010": {"vr": "US", "Value": [null]},
        "00200013": {"Value": [5]},
        "00201041": {"vr": "DS", "Value": [1.5, null]},
        "00091001": {"vr": "UN", "Value": ["?"]},
        "00081030": {"vr": "LO", "Value": ["study"], "Private": true},
        "00020010": {"vr": "UI", "Value": ["1.2.840.10008.1.2.1"]},
        "nonsense": {}
    });
    let obj = assemble(prepare_metadata(ds).unwrap(), None, |_| unreachable!()).unwrap();
    assert_eq!(
        obj.get(tags::PATIENT_NAME).unwrap().value().multiplicity(),
        3
    );
    assert!(
        obj.get(tags::ROWS)
            .unwrap()
            .value()
            .primitive()
            .unwrap()
            .multiplicity()
            == 0
    );
    let inum = obj.get(tags::INSTANCE_NUMBER).unwrap();
    assert_eq!(inum.header().vr, VR::IS, "vr taken from the dictionary");
    assert_eq!(inum.to_int::<i32>().unwrap(), 5);
    assert!(obj.get(Tag(0x0009, 0x1001)).is_none());
    assert!(obj.get(tags::STUDY_DESCRIPTION).is_some());
}

#[test]
fn inline_binary_of_word_vrs_is_retyped() {
    // [1, 2] as little-endian u16.
    let ds = json!({"00283006": {"vr": "OW", "InlineBinary": "AQACAA=="}});
    let obj = assemble(prepare_metadata(ds).unwrap(), None, |_| unreachable!()).unwrap();
    let v = obj
        .get(tags::LUT_DATA)
        .unwrap()
        .value()
        .primitive()
        .unwrap();
    assert_eq!(v, &dicom_value!(U16, [1, 2]));
}

// ── Bulk responses ────────────────────────────────────────────────────

fn part(ct: &str, body: &[u8]) -> BulkPart {
    BulkPart {
        content_type: Some(ct.to_owned()),
        body: Bytes::copy_from_slice(body),
    }
}

#[test]
fn native_parts_concatenate_and_compressed_parts_become_frames() {
    let v = bulk_value_from_parts(
        vec![part(OCTET_STREAM, b"ab"), part(OCTET_STREAM, b"cd")],
        true,
    )
    .unwrap();
    assert!(matches!(v, BulkValue::Native(b) if &b[..] == b"abcd"));

    let v = bulk_value_from_parts(
        vec![
            part("image/jls; transfer-syntax=1.2.840.10008.1.2.4.81", b"f1"),
            part("image/jls; transfer-syntax=1.2.840.10008.1.2.4.81", b"f2"),
        ],
        true,
    )
    .unwrap();
    let BulkValue::Frames {
        transfer_syntax,
        frames,
    } = v
    else {
        panic!("expected frames")
    };
    assert_eq!(transfer_syntax, "1.2.840.10008.1.2.4.81");
    assert_eq!(frames.len(), 2);

    // Media type alone → its default syntax.
    let v = bulk_value_from_parts(vec![part("image/jp2", b"f")], true).unwrap();
    assert!(
        matches!(v, BulkValue::Frames { transfer_syntax, .. } if transfer_syntax == "1.2.840.10008.1.2.4.90")
    );
    // A native syntax on an octet stream is still native.
    let v = bulk_value_from_parts(
        vec![part(
            "application/octet-stream; transfer-syntax=1.2.840.10008.1.2.1",
            b"x",
        )],
        true,
    )
    .unwrap();
    assert!(matches!(v, BulkValue::Native(_)));
    // Only pixel data may be encapsulated.
    assert!(bulk_value_from_parts(vec![part("image/jls", b"f")], false).is_err());
    assert!(bulk_value_from_parts(vec![part("image/unknown", b"f")], true).is_err());
}

#[test]
fn transfer_syntax_media_type_table() {
    assert_eq!(
        media_type_for_ts("1.2.840.10008.1.2.4.80"),
        Some("image/jls")
    );
    assert_eq!(
        media_type_for_ts("1.2.840.10008.1.2.4.50"),
        Some("image/jpeg")
    );
    assert_eq!(
        default_ts_for_media_type("image/jpeg"),
        Some("1.2.840.10008.1.2.4.70")
    );
    assert_eq!(
        default_ts_for_media_type("image/jphc"),
        Some("1.2.840.10008.1.2.4.201")
    );
    assert_eq!(media_type_for_ts("1.2.3.4.5"), None);
    // Every media type round-trips to a syntax that maps back to it.
    for (ts, mt) in TS_MEDIA_TYPES {
        assert_eq!(media_type_for_ts(ts), Some(*mt));
        assert_eq!(
            media_type_for_ts(default_ts_for_media_type(mt).unwrap()),
            Some(*mt)
        );
    }
}

// ── STOW body ⇄ retrieve assembler round trip ─────────────────────────

fn base_elements(frames: u32) -> Vec<DataElement<InMemDicomObject>> {
    vec![
        DataElement::new(tags::SOP_CLASS_UID, VR::UI, "1.2.840.10008.5.1.4.1.1.481.2"),
        DataElement::new(tags::SOP_INSTANCE_UID, VR::UI, "2.25.42"),
        DataElement::new(tags::PATIENT_NAME, VR::PN, "Doe^John"),
        DataElement::new(tags::NUMBER_OF_FRAMES, VR::IS, frames.to_string()),
        DataElement::new(tags::ROWS, VR::US, dicom_value!(U16, [2])),
        DataElement::new(tags::COLUMNS, VR::US, dicom_value!(U16, [2])),
        DataElement::new(
            tags::GRID_FRAME_OFFSET_VECTOR,
            VR::DS,
            dicom_value!(Strs, ["0".to_owned(), "2.5".to_owned()]),
        ),
        // A small binary value stays inline, a large one goes out as bulk.
        DataElement::new(Tag(0x0009, 0x0010), VR::LO, "PRIV"),
        DataElement::new(
            Tag(0x0009, 0x1001),
            VR::OB,
            PrimitiveValue::from(vec![7u8; 10]),
        ),
        DataElement::new(
            Tag(0x0009, 0x1002),
            VR::OW,
            PrimitiveValue::U16((0..5000u16).collect()),
        ),
        DataElement::new(
            tags::ICON_IMAGE_SEQUENCE,
            VR::SQ,
            DataSetSequence::from(vec![InMemDicomObject::from_element_iter([
                DataElement::new(tags::ROWS, VR::US, dicom_value!(U16, [64])),
                DataElement::new(
                    tags::PIXEL_DATA,
                    VR::OB,
                    PrimitiveValue::from(vec![3u8; 64 * 64]),
                ),
            ])]),
        ),
    ]
}

/// Feed a STOW body's parts back as the bulk source of the retrieve
/// assembler, as a server echoing its own `Content-Location`s would.
fn round_trip(obj: &DefaultDicomObject) -> DefaultDicomObject {
    let stow = encode_stow_json(obj).unwrap();
    let parts = multipart_parts(&stow.body, Some(&stow.content_type)).unwrap();
    let body = Bytes::from(stow.body.clone());
    let header = |p: &super::super::json::PartRange, n: &str| p.header(&body, n).map(str::to_owned);
    assert_eq!(
        header(&parts[0], "content-type").as_deref(),
        Some("application/dicom+json")
    );
    let metadata: Vec<Value> = serde_json::from_slice(&body[parts[0].body.clone()]).unwrap();
    let prepared = prepare_metadata(metadata.into_iter().next().unwrap()).unwrap();
    assemble(prepared, None, |bref| {
        let frames_prefix = format!("{}/frames/", bref.uri);
        let found: Vec<BulkPart> = parts[1..]
            .iter()
            .filter(|p| {
                header(p, "content-location")
                    .is_some_and(|l| l == bref.uri || l.starts_with(&frames_prefix))
            })
            .map(|p| BulkPart {
                content_type: header(p, "content-type"),
                body: body.slice(p.body.clone()),
            })
            .collect();
        bulk_value_from_parts(found, bref.is_pixel_data())
    })
    .unwrap()
}

fn assert_same_dataset(a: &InMemDicomObject, b: &InMemDicomObject) {
    let tags_a: Vec<Tag> = a.iter().map(|e| e.header().tag).collect();
    let tags_b: Vec<Tag> = b.iter().map(|e| e.header().tag).collect();
    assert_eq!(tags_a, tags_b);
    for (ea, eb) in a.iter().zip(b.iter()) {
        let tag = ea.header().tag;
        match (ea.value(), eb.value()) {
            (DicomValue::Sequence(sa), DicomValue::Sequence(sb)) => {
                assert_eq!(sa.items().len(), sb.items().len(), "{tag}");
                for (ia, ib) in sa.items().iter().zip(sb.items()) {
                    assert_same_dataset(ia, ib);
                }
            }
            (DicomValue::PixelSequence(pa), DicomValue::PixelSequence(pb)) => {
                assert_eq!(pa.fragments(), pb.fragments(), "{tag}");
            }
            (DicomValue::Primitive(pa), DicomValue::Primitive(pb)) => {
                assert_eq!(ea.header().vr, eb.header().vr, "{tag}");
                assert_eq!(pa.to_bytes(), pb.to_bytes(), "{tag}");
            }
            _ => panic!("{tag}: value kinds differ"),
        }
    }
}

#[test]
fn a_native_multi_frame_object_round_trips() {
    let mut elements = base_elements(3);
    elements.push(DataElement::new(
        tags::PIXEL_DATA,
        VR::OW,
        PrimitiveValue::U16((0..12u16).collect()),
    ));
    let obj = InMemDicomObject::from_element_iter(elements)
        .with_meta(FileMetaTableBuilder::new().transfer_syntax(uids::EXPLICIT_VR_LITTLE_ENDIAN))
        .unwrap();

    let back = round_trip(&obj);
    assert_eq!(
        back.meta().transfer_syntax().trim_end_matches('\0'),
        uids::EXPLICIT_VR_LITTLE_ENDIAN
    );
    assert_same_dataset(&obj, &back);
    // Word-sized bulk comes back as words, as the Part-10 reader gives it.
    assert!(matches!(
        back.get(tags::PIXEL_DATA).unwrap().value().primitive(),
        Some(PrimitiveValue::U16(_))
    ));
}

#[test]
fn an_encapsulated_multi_frame_object_round_trips() {
    let mut elements = base_elements(2);
    elements.push(DataElement::new(
        tags::PIXEL_DATA,
        VR::OB,
        PixelFragmentSequence::new(Vec::<u32>::new(), vec![vec![1u8, 2, 3, 4], vec![5u8, 6]]),
    ));
    let obj = InMemDicomObject::from_element_iter(elements)
        .with_meta(FileMetaTableBuilder::new().transfer_syntax("1.2.840.10008.1.2.4.80"))
        .unwrap();

    let back = round_trip(&obj);
    assert_eq!(
        back.meta().transfer_syntax().trim_end_matches('\0'),
        "1.2.840.10008.1.2.4.80"
    );
    assert_same_dataset(&obj, &back);
}

#[test]
fn unsupported_sources_fail_with_a_hint_at_the_binary_encoding() {
    let mut elements = base_elements(1);
    elements.push(DataElement::new(
        tags::PIXEL_DATA,
        VR::OB,
        PixelFragmentSequence::new(Vec::<u32>::new(), vec![vec![1u8, 2]]),
    ));
    let unmapped = InMemDicomObject::from_element_iter(elements)
        .with_meta(FileMetaTableBuilder::new().transfer_syntax("1.2.3.4.5.6"))
        .unwrap();
    let err = encode_stow_json(&unmapped).err().unwrap();
    assert!(
        err.contains("1.2.3.4.5.6") && err.contains("binary"),
        "{err}"
    );

    let big_endian = InMemDicomObject::from_element_iter(base_elements(1))
        .with_meta(FileMetaTableBuilder::new().transfer_syntax(EXPLICIT_VR_BIG_ENDIAN))
        .unwrap();
    let err = encode_stow_json(&big_endian).err().unwrap();
    assert!(err.contains("Big Endian"), "{err}");
}

// ── Query answers (plan-57) ───────────────────────────────────────────

/// Nested sequences come through as items; a bare `{"vr":"SQ"}` and an empty
/// `Value` are both kept as present, empty sequences — "answered, absent".
#[test]
fn a_query_answer_keeps_nested_and_empty_sequences() {
    let ds = json!({
        "00080018": {"vr": "UI", "Value": ["1.2.3"]},
        "300C0002": {"vr": "SQ", "Value": [
            {
                "00081155": {"vr": "UI", "Value": ["P1"]},
                "300C0020": {"vr": "SQ", "Value": [
                    {"300C0004": {"vr": "SQ", "Value": [
                        {"300C0006": {"vr": "IS", "Value": [2]}}
                    ]}}
                ]}
            }
        ]},
        "300C0060": {"vr": "SQ"},
        "300C0116": {"vr": "SQ", "Value": []},
        "30040006": {"vr": "LO"}
    });
    let obj = query_answer_object(ds).unwrap();

    let plan = obj.element(tags::REFERENCED_RT_PLAN_SEQUENCE).unwrap();
    let DicomValue::Sequence(items) = plan.value() else {
        panic!("not a sequence");
    };
    let item = &items.items()[0];
    assert_eq!(
        item.element(tags::REFERENCED_SOP_INSTANCE_UID)
            .unwrap()
            .to_str()
            .unwrap(),
        "P1"
    );
    let first = |o: &InMemDicomObject, tag: Tag| -> InMemDicomObject {
        match o.element(tag).unwrap().value() {
            DicomValue::Sequence(s) => s.items()[0].clone(),
            _ => panic!("{tag} is not a sequence"),
        }
    };
    let beam = first(
        &first(item, tags::REFERENCED_FRACTION_GROUP_SEQUENCE),
        tags::REFERENCED_BEAM_SEQUENCE,
    );
    assert_eq!(
        beam.element(tags::REFERENCED_BEAM_NUMBER)
            .unwrap()
            .to_str()
            .unwrap()
            .trim(),
        "2"
    );

    for tag in [
        tags::REFERENCED_STRUCTURE_SET_SEQUENCE,
        tags::PLAN_OVERVIEW_SEQUENCE,
    ] {
        let elem = obj.element(tag).expect("an empty sequence is present");
        let empty = match elem.value() {
            DicomValue::Sequence(s) => s.items().is_empty(),
            DicomValue::Primitive(p) => p.to_str().is_empty(),
            DicomValue::PixelSequence(_) => false,
        };
        assert!(empty, "{tag} should be empty");
    }
    assert!(
        obj.element(tags::DOSE_COMMENT).is_ok(),
        "an empty value is present"
    );
    assert!(
        obj.element(tags::DOSE_TYPE).is_err(),
        "a key left out stays absent"
    );
}

/// A query answer is never completed by fetching bulk data.
#[test]
fn a_query_answer_leaves_bulk_data_empty() {
    let ds = json!({
        "00080018": {"vr": "UI", "Value": ["1.2.3"]},
        "7FE00010": {"vr": "OW", "BulkDataURI": "https://pacs/bulk"}
    });
    let obj = query_answer_object(ds).unwrap();
    assert_eq!(
        obj.element(tags::SOP_INSTANCE_UID)
            .unwrap()
            .to_str()
            .unwrap(),
        "1.2.3"
    );
}
